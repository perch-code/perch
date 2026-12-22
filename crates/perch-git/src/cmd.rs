//! Running the `git` binary.
//!
//! Network and store-mutating operations shell out rather than going through
//! a library: `git` handles every transport and authentication edge case
//! already, and it is the binary the user has configured and trusts.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::Error;

/// Environment variable the credential helper reads the token from.
///
/// The token travels in the child's environment, never in argv (visible to
/// `ps`) and never written to a config file.
const TOKEN_ENV: &str = "PERCH_GIT_TOKEN";

/// The legacy host-scoped helper. User and token are data supplied through the
/// environment. Managed forge operations use the exact repository transport.
fn credential_args_for(host: &str) -> Vec<String> {
    let Ok(host) = perch_core::RepoKey::normalize_host(host) else {
        return vec!["-c".into(), "credential.helper=".into()];
    };
    vec![
        "-c".into(),
        "credential.helper=".into(),
        "-c".into(),
        format!("credential.https://{host}.helper="),
        "-c".into(),
        format!(
            "credential.https://{host}.helper=!f() {{ [ \"$1\" = get ] && [ -n \"$PERCH_GIT_TOKEN\" ] || return 0; printf 'username=%s\\npassword=%s\\n' \"$PERCH_GIT_USER\" \"${TOKEN_ENV}\"; }}; f"
        ),
    ]
}

#[cfg(test)]
fn credential_args() -> Vec<String> {
    credential_args_for("github.com")
}

/// Keep fetches out of submodules and add `--ignore-submodules=dirty` to `status` or
/// `diff` subcommand. For a submodule whose directory holds a `.git`,
/// either one otherwise runs `git status` in there, under that
/// repository's config: its `core.fsmonitor` and its filters run as
/// Perch. A Work run can put a `.git` there, by moving in a directory
/// that holds one, which no sandbox rule catches. With the flag git only
/// compares the submodule's `HEAD` with the commit recorded for it, so a
/// submodule with edits and no new commit no longer shows as changed.
/// `-c diff.ignoreSubmodules=dirty` would not do: a `.gitmodules` in the
/// worktree outranks it.
fn guard_submodules<I, S>(args: I) -> Vec<std::ffi::OsString>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut args: Vec<std::ffi::OsString> =
        args.into_iter().map(|a| a.as_ref().to_owned()).collect();
    // Past git's own options, some of which take the next argument.
    let mut i = 0;
    while let Some(arg) = args
        .get(i)
        .and_then(|a| a.to_str())
        .filter(|a| a.starts_with('-'))
    {
        i += if matches!(
            arg,
            "-c" | "-C" | "--git-dir" | "--work-tree" | "--namespace"
        ) {
            2
        } else {
            1
        };
    }
    match args.get(i).and_then(|arg| arg.to_str()) {
        Some("fetch") => args.insert(i + 1, "--recurse-submodules=no".into()),
        Some("status" | "diff") => args.insert(i + 1, "--ignore-submodules=dirty".into()),
        _ => {}
    }
    args
}

#[derive(Clone)]
pub struct Git {
    pub(crate) endpoint: Option<Arc<crate::transport::Endpoint>>,
    /// Shared by every clone, so a token taken up after launch reaches
    /// the git commands already in flight from the same `Preparer`.
    token: Arc<RwLock<Option<String>>>,
    /// Host and username used for the scoped HTTPS credential helper.
    credential_host: String,
    credential_username: String,
    /// The reader's own git, for a command in one of their clones: their
    /// credential helpers and none of Perch's token.
    plain: bool,
}

impl std::fmt::Debug for Git {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Git")
            .field("plain", &self.plain)
            .finish_non_exhaustive()
    }
}

impl Git {
    pub fn new(token: Option<String>) -> Self {
        Self::for_host("github.com", "x-access-token", token)
    }

    /// Git configured with an HTTPS credential helper scoped strictly to
    /// `https://<host>` with the forge's expected username (`x-access-token`
    /// for GitHub, `oauth2` for GitLab, `x-token-auth` for Bitbucket).
    pub fn for_host(
        host: impl Into<String>,
        username: impl Into<String>,
        token: Option<String>,
    ) -> Self {
        Self {
            endpoint: None,
            token: Arc::new(RwLock::new(token)),
            credential_host: host.into().to_ascii_lowercase(),
            credential_username: username.into(),
            plain: false,
        }
    }

    /// Git as the reader has it set up, for a fetch in one of their own
    /// clones: whatever credential helper and SSH key their remotes use,
    /// never Perch's token. It still cannot prompt: git's terminal prompt
    /// is off, and stdin is empty, so an SSH key that wants a passphrase
    /// fails the command rather than hanging it. Callers that start SSH
    /// add `BatchMode` to it, see `Preparer::fetch_branch`.
    pub fn plain() -> Self {
        Self {
            endpoint: None,
            token: Arc::new(RwLock::new(None)),
            credential_host: "github.com".into(),
            credential_username: "x-access-token".into(),
            plain: true,
        }
    }

    /// Use this token from the next command on. The one GitHub rotated
    /// under the app is no good to git either.
    pub fn set_token(&self, token: Option<String>) {
        if let Ok(mut current) = self.token.write() {
            *current = token;
        }
    }

    fn token(&self) -> Option<String> {
        self.token.read().ok().and_then(|token| token.clone())
    }

    /// Run git and return stdout, failing on a non-zero exit.
    pub async fn run<I, S>(
        &self,
        cwd: Option<&Path>,
        args: I,
        timeout: Duration,
    ) -> Result<String, Error>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_env(cwd, args, &[], timeout).await
    }

    /// [`run`](Self::run) with variables added to git's environment, such
    /// as `GIT_INDEX_FILE` for work on an index of Perch's own.
    pub async fn run_env<I, S>(
        &self,
        cwd: Option<&Path>,
        args: I,
        env: &[(&str, &OsStr)],
        timeout: Duration,
    ) -> Result<String, Error>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = self.command_for_run(cwd, args).await;
        for (name, value) in env {
            command.env(name, value);
        }
        let stdout = stdout(command, timeout).await?;
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    /// Run git and preserve stdout byte-for-byte. Review snapshot diffs and
    /// blobs may be binary and must not pass through lossy UTF-8 conversion.
    pub async fn run_bytes<I, S>(
        &self,
        cwd: Option<&Path>,
        args: I,
        timeout: Duration,
    ) -> Result<Vec<u8>, Error>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_env_bytes(cwd, args, &[], timeout).await
    }

    /// [`run_bytes`](Self::run_bytes) with variables added to git's environment.
    pub async fn run_env_bytes<I, S>(
        &self,
        cwd: Option<&Path>,
        args: I,
        env: &[(&str, &OsStr)],
        timeout: Duration,
    ) -> Result<Vec<u8>, Error>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = self.command_for_run(cwd, args).await;
        for (name, value) in env {
            command.env(name, value);
        }
        stdout(command, timeout).await
    }

    /// Read many revision/path pairs without starting a git process per file.
    pub fn blob_reader(&self, cwd: &Path) -> BlobReader {
        BlobReader {
            git: self.clone(),
            cwd: cwd.to_owned(),
            process: None,
        }
    }

    /// Read the start of a potentially large textual result. Stop and reap git
    /// as soon as the byte budget is exhausted, even for a single long line.
    pub async fn run_preview<I, S>(
        &self,
        cwd: &Path,
        args: I,
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<String, Error>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = self.command_for_run(Some(cwd), args).await;
        command.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = command.spawn().map_err(|e| Error::Spawn(e.to_string()))?;
        tokio::time::timeout(timeout, async {
            let stdout = child.stdout.take().expect("git stdout piped");
            let mut bytes = Vec::new();
            stdout
                .take(max_bytes.saturating_add(1) as u64)
                .read_to_end(&mut bytes)
                .await
                .map_err(|e| Error::Spawn(e.to_string()))?;
            if bytes.len() > max_bytes {
                let _ = child.kill().await;
                return Ok(format!(
                    "{}\n… (truncated)",
                    String::from_utf8_lossy(&bytes[..max_bytes])
                ));
            }
            let status = child
                .wait()
                .await
                .map_err(|e| Error::Spawn(e.to_string()))?;
            if !status.success() {
                return Err(Error::Git {
                    status: status.code().unwrap_or(-1),
                    stderr: "could not read repository history".into(),
                });
            }
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        })
        .await
        .map_err(|_| Error::Timeout)?
    }

    /// Run git with a bounded stdin payload. This is used by `pack-objects`
    /// so an exact set of already-resolved commits can be retained without
    /// creating or moving any ref in the reader's repository.
    pub async fn run_with_input<I, S>(
        &self,
        cwd: Option<&Path>,
        args: I,
        input: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, Error>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_env_with_input(cwd, args, &[], input, timeout)
            .await
    }

    /// [`run_with_input`](Self::run_with_input) with variables added to git's
    /// environment.
    pub async fn run_env_with_input<I, S>(
        &self,
        cwd: Option<&Path>,
        args: I,
        env: &[(&str, &OsStr)],
        input: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, Error>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = self.command_for_run(cwd, args).await;
        for (name, value) in env {
            command.env(name, value);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|e| Error::Spawn(e.to_string()))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| Error::Spawn("git stdin was not piped".into()))?;
        let input = input.to_vec();

        let output = tokio::time::timeout(timeout, async move {
            stdin
                .write_all(&input)
                .await
                .map_err(|e| Error::Spawn(e.to_string()))?;
            stdin
                .shutdown()
                .await
                .map_err(|e| Error::Spawn(e.to_string()))?;
            // `pack-objects --revs` does not start producing output until it
            // observes EOF. Keep no live ChildStdin handle while awaiting the
            // child: on macOS, `shutdown` alone does not reliably deliver
            // that EOF before the handle is dropped.
            drop(stdin);
            child
                .wait_with_output()
                .await
                .map_err(|e| Error::Spawn(e.to_string()))
        })
        .await
        .map_err(|_| Error::Timeout)??;
        stdout_of(output)
    }

    /// Run git, forwarding `--progress` output as it arrives.
    ///
    /// git writes progress to stderr with carriage returns rather than
    /// newlines, so the stream is split on both.
    ///
    /// `idle` is how long git may go without a word before it is taken
    /// for stuck and killed. There is no limit on the whole run: a large
    /// repository clones for as long as it keeps moving.
    pub async fn run_with_progress<I, S>(
        &self,
        cwd: Option<&Path>,
        args: I,
        idle: Duration,
        on_progress: impl FnMut(Progress) + Send,
    ) -> Result<(), Error>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_with_progress_input(cwd, args, None, idle, on_progress)
            .await
    }

    /// `run_with_progress`, with `input` written to git's stdin.
    pub async fn run_with_progress_input<I, S>(
        &self,
        cwd: Option<&Path>,
        args: I,
        input: Option<Vec<u8>>,
        idle: Duration,
        mut on_progress: impl FnMut(Progress) + Send,
    ) -> Result<(), Error>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = self.command_for_run(cwd, args).await;
        command.stdout(Stdio::null()).stderr(Stdio::piped());
        if input.is_some() {
            command.stdin(Stdio::piped());
        }

        let mut child = command.spawn().map_err(|e| Error::Spawn(e.to_string()))?;
        let stderr = child.stderr.take().expect("stderr piped");
        // Written beside the reading, so a large input cannot fill the pipe
        // while git waits for its stderr to be read.
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            tokio::spawn(async move {
                let _ = stdin.write_all(&input).await;
                let _ = stdin.shutdown().await;
            });
        }

        let mut reader = BufReader::new(stderr);
        let mut buf = Vec::new();
        let mut tail = String::new();
        loop {
            buf.clear();
            // Progress lines end in \r; the final summary ends in \n.
            let read = match tokio::time::timeout(idle, reader.read_until(b'\r', &mut buf)).await {
                Ok(read) => read.unwrap_or(0),
                Err(_) => {
                    let _ = child.start_kill();
                    return Err(Error::Timeout);
                }
            };
            if read == 0 {
                break;
            }
            let chunk = String::from_utf8_lossy(&buf);
            for line in chunk.split(['\r', '\n']) {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                tail = line.to_string();
                on_progress(parse_progress(line));
            }
        }

        let status = match tokio::time::timeout(idle, child.wait()).await {
            Ok(status) => status.map_err(|e| Error::Spawn(e.to_string()))?,
            Err(_) => {
                let _ = child.start_kill();
                return Err(Error::Timeout);
            }
        };
        if !status.success() {
            return Err(Error::Git {
                status: status.code().unwrap_or(-1),
                stderr: tail,
            });
        }
        Ok(())
    }

    async fn command_for_run<I, S>(&self, cwd: Option<&Path>, args: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = self.command(cwd, args);
        // Respect per-clone and global SSH identities before forcing batch
        // mode. The config query is local and carries no account credentials.
        // Skip `ls-remote --get-url`, which only queries local config.
        let needs_ssh_config = {
            let mut has_net_cmd = false;
            let mut is_get_url = false;
            for arg in command.as_std().get_args() {
                match arg.to_str() {
                    Some("push" | "fetch" | "clone" | "ls-remote") => has_net_cmd = true,
                    Some("--get-url") => is_get_url = true,
                    _ => {}
                }
            }
            has_net_cmd && !is_get_url
        };
        if !self.endpoint.as_ref().is_some_and(|e| e.is_http())
            && std::env::var("GIT_SSH_COMMAND")
                .ok()
                .is_none_or(|cmd| cmd.trim().is_empty())
            && needs_ssh_config
        {
            let lookup = Git::plain().command(cwd, ["config", "--get", "core.sshCommand"]);
            if let Ok(bytes) = stdout(lookup, Duration::from_secs(5)).await {
                let value = String::from_utf8_lossy(&bytes);
                let value = value.trim();
                if !value.is_empty() {
                    command.env(
                        "GIT_SSH_COMMAND",
                        crate::prepare::batch_ssh_command(Some(value.to_owned()), None),
                    );
                }
            }
        }
        command
    }

    fn command<I, S>(&self, cwd: Option<&Path>, args: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = Command::new("git");
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        if !self.plain && self.endpoint.is_none() {
            command.args(credential_args_for(&self.credential_host));
        }
        command.args(guard_submodules(args));
        // Never let git block on an interactive prompt inside a GUI app.
        command.env("GIT_TERMINAL_PROMPT", "0");
        command.stdin(Stdio::null());
        // The system config is where Apple's git keeps the keychain
        // helper, which the reader's own fetches need and Perch's do not.
        if !self.plain {
            command.env("GIT_CONFIG_NOSYSTEM", "1");
            // Asked about a host the token's helper skips, such as one a
            // pull request's `.lfsconfig` names, git and git-lfs fall back
            // to askpass: `GIT_ASKPASS`, `core.askPass`, then
            // `SSH_ASKPASS`. That pops a dialog whose answer goes to the
            // host. Set but empty, `GIT_ASKPASS` wins and runs nothing, so
            // the request fails instead.
            command.env("GIT_ASKPASS", "");
        }
        // Some of git's messages are read back as text; a translated git
        // would say them differently.
        command.env("LC_ALL", "C");
        command
            .env("SSH_ASKPASS", "")
            .env("SSH_ASKPASS_REQUIRE", "never");
        let ssh = crate::prepare::batch_ssh_command(
            std::env::var("GIT_SSH_COMMAND").ok(),
            std::env::var("GIT_SSH").ok(),
        );
        command.env("GIT_SSH_COMMAND", ssh);
        command.env_remove(TOKEN_ENV).env_remove("PERCH_GIT_USER");
        if let Some(endpoint) = &self.endpoint {
            endpoint.apply(&mut command);
        } else if let Some(token) = self.token().filter(|token| {
            !self.plain
                && !token.is_empty()
                && !token.contains(['\r', '\n', '\0'])
                && !self.credential_username.contains(['\r', '\n', '\0'])
                && perch_core::RepoKey::normalize_host(&self.credential_host).is_ok()
        }) {
            command
                .env(TOKEN_ENV, token)
                .env("PERCH_GIT_USER", &self.credential_username);
        }
        command.kill_on_drop(true);
        command
    }
}

/// A reusable `cat-file --batch` stream. Dropping the reader (including on
/// cancellation) kills the child. Only one bounded blob is buffered at a time.
pub struct BlobReader {
    git: Git,
    cwd: std::path::PathBuf,
    process: Option<(
        tokio::process::Child,
        BufReader<tokio::process::ChildStdout>,
    )>,
}

impl BlobReader {
    /// The raw bytes of `spec` (e.g. `:0:<path>` for the index), or None if
    /// it is missing, exceeds the limit or names something other than a blob.
    pub async fn read(&mut self, spec: &str, max_bytes: usize) -> Result<Option<Vec<u8>>, Error> {
        // Batch records use newlines on every supported git version. Resolve a
        // path containing one separately so it can be passed as an object id.
        let resolved;
        let spec = if spec.contains('\n') || spec.ends_with('\r') {
            resolved = match self
                .git
                .run(
                    Some(&self.cwd),
                    ["rev-parse", "--verify", "--quiet", "--end-of-options", spec],
                    Duration::from_secs(30),
                )
                .await
            {
                Ok(id) => id,
                Err(Error::Git { status: 1, .. }) => return Ok(None),
                Err(error) => return Err(error),
            };
            resolved.trim_end()
        } else {
            spec
        };
        let (mut child, mut stdout) = match self.process.take() {
            Some(process) => process,
            None => {
                let mut command = self.git.command(
                    Some(&self.cwd),
                    ["cat-file", "--batch=%(objecttype) %(objectsize)"],
                );
                let mut child = command
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .map_err(|e| Error::Spawn(e.to_string()))?;
                let stdout = BufReader::new(child.stdout.take().expect("piped git stdout"));
                (child, stdout)
            }
        };
        let read = async {
            let stdin = child.stdin.as_mut().expect("piped git stdin");
            stdin.write_all(spec.as_bytes()).await?;
            stdin.write_all(b"\n").await?;
            let mut header = String::new();
            if stdout.read_line(&mut header).await? == 0 {
                return Err(std::io::Error::other(
                    "git cat-file stopped before answering",
                ));
            }
            let Some(size) = header
                .strip_prefix("blob ")
                .and_then(|size| size.trim_end().parse::<usize>().ok())
                .filter(|size| *size <= max_bytes)
            else {
                // `missing` and `ambiguous` responses have no body bytes, so
                // the batch stream remains cleanly synchronized and reusable.
                // Oversized or non-blob records drop the child instead of
                // draining their body.
                let keep_stream =
                    header.ends_with(" missing\n") || header.ends_with(" ambiguous\n");
                return Ok((None, keep_stream));
            };
            let mut bytes = vec![0; size];
            stdout.read_exact(&mut bytes).await?;
            if stdout.read_u8().await? != b'\n' {
                return Err(std::io::Error::other("invalid git cat-file record"));
            }
            Ok((Some(bytes), true))
        };
        let (result, keep_stream) = tokio::time::timeout(Duration::from_secs(30), read)
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Io(e.to_string()))?;
        if keep_stream {
            self.process = Some((child, stdout));
        }
        Ok(result)
    }
}

/// Run `command` to its end and return its stdout, failing on a timeout
/// or a non-zero exit.
async fn stdout(mut command: Command, timeout: Duration) -> Result<Vec<u8>, Error> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = tokio::time::timeout(timeout, command.output())
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|e| Error::Spawn(e.to_string()))?;
    stdout_of(output)
}

/// The stdout of a git that exited zero, or its status and stderr.
fn stdout_of(output: std::process::Output) -> Result<Vec<u8>, Error> {
    if !output.status.success() {
        return Err(Error::Git {
            status: output.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(output.stdout)
}

/// A parsed line of git's progress output.
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    /// The phase git named, such as "Receiving objects".
    pub phase: String,
    pub percent: Option<u8>,
}

fn parse_progress(line: &str) -> Progress {
    // "Receiving objects:  42% (123/456), 1.2 MiB | 3.4 MiB/s"
    let (phase, rest) = match line.split_once(':') {
        Some((p, r)) => (p.trim().to_string(), r),
        None => {
            return Progress {
                phase: line.to_string(),
                percent: None,
            }
        }
    };

    let percent = rest
        .split('%')
        .next()
        .and_then(|s| s.trim().rsplit(|c: char| !c.is_ascii_digit()).next())
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u8>().ok())
        .filter(|_| rest.contains('%'))
        .map(|p| p.min(100));

    Progress { phase, percent }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn batch_blob_reads_recover_after_skipped_objects() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path();
        let git = Git::plain();
        let wait = Duration::from_secs(5);
        git.run(Some(cwd), ["init", "-q"], wait).await.unwrap();
        std::fs::write(cwd.join("small"), b"abcd").unwrap();
        git.run(Some(cwd), ["add", "small"], wait).await.unwrap();
        #[cfg(unix)]
        let unusual_paths = ["two\nlines", "trailing\r", "1:notes.txt"];
        #[cfg(unix)]
        for path in unusual_paths {
            std::fs::write(cwd.join(path), b"multi").unwrap();
            git.run(Some(cwd), ["add", "--", path], wait).await.unwrap();
        }
        let mut reader = git.blob_reader(cwd);
        assert_eq!(reader.read(":small", 3).await.unwrap(), None);
        assert_eq!(reader.read(":missing", 4).await.unwrap(), None);
        for _ in 0..2 {
            assert_eq!(
                reader.read(":small", 4).await.unwrap().as_deref(),
                Some(b"abcd".as_slice())
            );
        }
        #[cfg(unix)]
        {
            for path in unusual_paths {
                let spec = crate::Rev::Index.blob_spec(path).unwrap();
                assert_eq!(
                    reader.read(&spec, 5).await.unwrap().as_deref(),
                    Some(b"multi".as_slice()),
                    "{path:?}"
                );
                assert_eq!(
                    crate::read_side(&git, cwd, &crate::Rev::Index, path)
                        .await
                        .unwrap()
                        .as_deref(),
                    Some("multi"),
                    "{path:?}"
                );
            }
        }
    }

    #[test]
    fn status_diff_and_fetch_leave_the_inside_of_submodules_alone() {
        let guarded = |args: &[&str]| -> Vec<String> {
            guard_submodules(args)
                .into_iter()
                .map(|a| a.into_string().unwrap())
                .collect()
        };
        assert_eq!(
            guarded(&["status", "--porcelain"]),
            ["status", "--ignore-submodules=dirty", "--porcelain"]
        );
        assert_eq!(
            guarded(&["diff", "HEAD"]),
            ["diff", "--ignore-submodules=dirty", "HEAD"]
        );
        assert_eq!(
            guarded(&["--no-optional-locks", "status"]),
            ["--no-optional-locks", "status", "--ignore-submodules=dirty"]
        );
        assert_eq!(
            guarded(&["-c", "diff.foo=status", "-C", "diff", "diff"]),
            [
                "-c",
                "diff.foo=status",
                "-C",
                "diff",
                "diff",
                "--ignore-submodules=dirty"
            ]
        );
        assert_eq!(guarded(&["log", "--", "status"]), ["log", "--", "status"]);
        assert_eq!(
            guarded(&["-c", "fetch.negotiationAlgorithm=noop", "fetch", "--stdin"]),
            [
                "-c",
                "fetch.negotiationAlgorithm=noop",
                "fetch",
                "--recurse-submodules=no",
                "--stdin"
            ]
        );
        assert_eq!(guarded(&["show", "diff"]), ["show", "diff"]);
        assert!(guarded(&[]).is_empty());
    }

    #[test]
    fn progress_lines_yield_a_phase_and_percentage() {
        let p = parse_progress("Receiving objects:  42% (123/456), 1.2 MiB | 3.4 MiB/s");
        assert_eq!(p.phase, "Receiving objects");
        assert_eq!(p.percent, Some(42));
    }

    #[test]
    fn progress_at_completion_reads_as_one_hundred() {
        let p = parse_progress("Resolving deltas: 100% (789/789), done.");
        assert_eq!(p.phase, "Resolving deltas");
        assert_eq!(p.percent, Some(100));
    }

    #[test]
    fn lines_without_a_percentage_still_name_their_phase() {
        let p = parse_progress("remote: Enumerating objects");
        assert_eq!(p.percent, None);
        assert!(p.phase.contains("Enumerating") || p.phase.contains("remote"));
    }

    #[test]
    fn a_line_with_no_colon_is_kept_whole() {
        let p = parse_progress("Cloning into bare repository");
        assert_eq!(p.phase, "Cloning into bare repository");
        assert_eq!(p.percent, None);
    }

    #[test]
    fn the_credential_helper_reads_the_token_from_the_environment() {
        let args = credential_args();
        // The first helpers are empty, which clears inherited ones.
        assert_eq!(args[1], "credential.helper=");
        assert_eq!(args[3], "credential.https://github.com.helper=");
        assert!(args[5].starts_with("credential.https://github.com.helper=!"));
        assert!(args[5].contains(TOKEN_ENV));
        // The token itself must never appear in a command line.
        assert!(!args[5].contains("ghp_"));
    }

    #[test]
    fn no_token_or_invalid_host_drops_inherited_secrets_and_ssh_prompts() {
        for git in [
            Git::new(None),
            Git::plain(),
            Git::for_host("bad/host", "unused", Some("token".into())),
        ] {
            let command = git.command(None, ["version"]);
            let values: std::collections::HashMap<_, _> = command.as_std().get_envs().collect();
            assert_eq!(values.get(OsStr::new(TOKEN_ENV)), Some(&None));
            assert_eq!(
                values.get(OsStr::new("SSH_ASKPASS")),
                Some(&Some(OsStr::new("")))
            );
            assert_eq!(
                values.get(OsStr::new("SSH_ASKPASS_REQUIRE")),
                Some(&Some(OsStr::new("never")))
            );
            assert!(!command
                .as_std()
                .get_args()
                .any(|a| a.to_string_lossy().contains("bad/host")));
        }
    }

    #[tokio::test]
    async fn scoped_credentials_require_the_exact_url_and_keep_header_values_out_of_argv() {
        let repo = perch_core::RepoKey::new("ghe.example:8443", "t/r").unwrap();
        let t = crate::RemoteTransport {
            clone_url: "https://ghe.example:8443/service/t/r.git".into(),
            https_auth: Some(crate::HttpsCredentials::Basic {
                username: "work account".into(),
                token: "private-token".into(),
            }),
            tls: None,
            extra_headers: vec![("X-Auth".into(), "private-header".into())],
        };
        let mut git = Git::new(None);
        git.endpoint = Some(Arc::new(crate::transport::Endpoint::new(&repo, t).unwrap()));
        let command = git.command(None, ["version"]);
        for arg in command.as_std().get_args() {
            assert!(!["work account", "private-token", "private-header"]
                .iter()
                .any(|value| arg.to_string_lossy().contains(value)));
        }
        let query = |url: &str| format!("url={url}\n\n").into_bytes();
        let fill = |url: &str| {
            let input = query(url);
            let git = &git;
            async move {
                git.run_with_input(None, ["credential", "fill"], &input, Duration::from_secs(5))
                    .await
            }
        };
        let good = fill("https://ghe.example:8443/service/t/r.git")
            .await
            .unwrap();
        let good = String::from_utf8(good).unwrap();
        assert!(
            good.contains("username=work account\n") && good.contains("password=private-token\n")
        );
        for url in [
            "https://ghe.example:8443/service/t/s.git",
            "https://ghe.example:8443/service/t/r.git/lfs",
            "http://ghe.example:8443/service/t/r.git",
            "https://ghe.example/service/t/r.git",
        ] {
            assert!(fill(url).await.is_err(), "{url} received credentials");
        }
    }

    const TOKEN: &str = "perch-test-token";

    /// What askpass answers in the tests, so the output shows whether git
    /// fell back to asking the reader.
    const ASKED: &str = "askpass-ran";

    /// What Perch's git says to `git credential fill` for `request`, on a
    /// machine whose only global config is `config`. `core.askPass` and
    /// `SSH_ASKPASS` both name a program that answers [`ASKED`].
    async fn credential_fill(config: &str, request: &str) -> String {
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        let askpass = home.path().join("askpass");
        std::fs::write(&askpass, format!("#!/bin/sh\necho {ASKED}\n")).unwrap();
        std::fs::set_permissions(&askpass, std::fs::Permissions::from_mode(0o755)).unwrap();
        let global = home.path().join("gitconfig");
        std::fs::write(
            &global,
            format!("[core]\n\taskPass = \"{}\"\n{config}", askpass.display()),
        )
        .unwrap();

        let mut command =
            Git::new(Some(TOKEN.into())).command(Some(home.path()), ["credential", "fill"]);
        // Whatever GIT_ASKPASS Perch was started with, git gets an empty one.
        assert!(command
            .as_std()
            .get_envs()
            .any(|(name, value)| name == "GIT_ASKPASS" && value == Some(OsStr::new(""))));
        command
            .env("GIT_CONFIG_GLOBAL", &global)
            .env("HOME", home.path())
            .env("SSH_ASKPASS", &askpass)
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_CONFIG_COUNT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("git runs");
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(request.as_bytes()).await.unwrap();
        drop(stdin);
        let output = child.wait_with_output().await.unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    }

    #[tokio::test]
    async fn the_token_goes_to_github_com_and_nowhere_else() {
        let said = credential_fill("", "protocol=https\nhost=github.com\n\n").await;
        assert!(said.contains(&format!("password={TOKEN}")), "{said}");
        assert!(!said.contains(ASKED), "{said}");

        for request in [
            // A pull request's .lfsconfig naming its own server.
            "protocol=https\nhost=attacker.example\n\n",
            "protocol=http\nhost=github.com\n\n",
            "protocol=https\nhost=github.com.attacker.example\n\n",
            "protocol=https\nhost=github.com:8443\n\n",
        ] {
            let said = credential_fill("", request).await;
            assert!(!said.contains(TOKEN), "{request:?} got the token: {said}");
            // Nor does the reader get asked for that host's password.
            assert!(!said.contains(ASKED), "{request:?} ran askpass: {said}");
        }
    }

    #[tokio::test]
    async fn inherited_helpers_answer_for_no_host() {
        // A helper with a whole answer, so git would ask no later one.
        let helper = "\"!f() { echo username=inherited; echo password=inherited; }; f\"";
        let config = format!("[credential]\n\thelper = {helper}\n[credential \"https://github.com\"]\n\thelper = {helper}\n");

        let said = credential_fill(&config, "protocol=https\nhost=github.com\n\n").await;
        assert!(said.contains(&format!("password={TOKEN}")), "{said}");
        assert!(!said.contains("inherited"), "{said}");

        let said = credential_fill(&config, "protocol=https\nhost=attacker.example\n\n").await;
        assert!(!said.contains(TOKEN), "{said}");
        assert!(!said.contains("inherited"), "{said}");
        assert!(!said.contains(ASKED), "{said}");
    }

    /// git as a shell alias, so a test can say when it speaks.
    fn alias(script: &str) -> [String; 3] {
        [
            "-c".to_string(),
            format!("alias.talk=!{script}"),
            "talk".to_string(),
        ]
    }

    #[tokio::test]
    async fn progress_keeps_a_long_run_alive() {
        let mut seen = 0;
        let result = Git::plain()
            .run_with_progress(
                None,
                alias("for i in 1 2 3 4 5 6; do printf 'Receiving objects: %d%%\\r' $i >&2; sleep 0.2; done"),
                Duration::from_millis(600),
                |_| seen += 1,
            )
            .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(seen, 6);
    }

    #[tokio::test]
    async fn a_silent_run_is_stopped() {
        let started = std::time::Instant::now();
        let result = Git::plain()
            .run_with_progress(
                None,
                alias("printf 'Receiving objects: 1%%\\r' >&2; sleep 5"),
                Duration::from_millis(300),
                |_| {},
            )
            .await;
        assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}
