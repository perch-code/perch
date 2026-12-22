//! What an approval request is called, what "Always" keeps for it, and
//! whether a kept grant answers it.
//!
//! A grant is Perch's, not the CLI's: it lives in the database keyed by
//! repository and by what it allows, and Perch answers a request it
//! covers the moment the request arrives. The key is a string so the
//! database needs no idea of kinds: `network:<host>`, `command:<text>`,
//! `tool:<name>:<what>`, and `commit`.

use std::time::Duration;

use perch_agent::{ApprovalKind, ApprovalRequest};
use perch_cache::WorkGrantRecord;

use crate::backend::Lifetime;

/// How long a request waits for the reader before it is denied, in the
/// app: the reader is at the window that started the run.
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The same under `perchd`, where nobody may be connected when a run
/// asks: a night, so a run started before bed is still waiting in the
/// morning.
pub const SERVICE_APPROVAL_TIMEOUT: Duration = Duration::from_secs(8 * 60 * 60);

/// How long a request waits: `[work] approval_timeout_mins` when it is
/// set, else what suits how the engine lives.
pub fn timeout(minutes: Option<u32>, lifetime: Lifetime) -> Duration {
    match (minutes, lifetime) {
        (Some(minutes), _) => Duration::from_secs(u64::from(minutes) * 60),
        (None, Lifetime::WhileConnected) => APPROVAL_TIMEOUT,
        (None, Lifetime::Service) => SERVICE_APPROVAL_TIMEOUT,
    }
}

/// A wait as the denial says it: "15 minutes", "8 hours", "90 minutes".
pub fn wait_words(wait: Duration) -> String {
    let minutes = wait.as_secs() / 60;
    let (count, unit) = if minutes >= 60 && minutes.is_multiple_of(60) {
        (minutes / 60, "hour")
    } else {
        (minutes, "minute")
    };
    if count == 1 {
        format!("1 {unit}")
    } else {
        format!("{count} {unit}s")
    }
}

/// What the agent is told when the reader says no.
pub const DENIED: &str = "The reader said no.";

/// The card's heading for a request.
pub fn title(request: &ApprovalRequest) -> String {
    match &request.kind {
        ApprovalKind::Host => format!("Connect to {}?", request.subject),
        ApprovalKind::Command => "Run this command outside the sandbox?".to_string(),
        ApprovalKind::Edit => format!("Edit {}?", request.subject),
        ApprovalKind::Tool { name } => format!("Use {name}?"),
    }
}

/// Maximum length of an approval's one-line summary or grant label.
const MAX_LINE: usize = 200;

/// Collapse `text` to its first non-empty line, bounded to `max`
/// characters, with `…` when later lines or trailing characters are cut.
fn collapse_line(text: &str, max: usize) -> String {
    let mut lines = text
        .split([
            '\n', '\r', '\u{000B}', '\u{000C}', '\u{0085}', '\u{2028}', '\u{2029}',
        ])
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let Some(first) = lines.next() else {
        return String::new();
    };
    let more = lines.next().is_some();
    let count = first.chars().count();
    if count > max {
        let cut: String = first.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    } else if more && !first.ends_with('…') {
        if count >= max {
            let cut: String = first.chars().take(max.saturating_sub(1)).collect();
            format!("{cut}…")
        } else {
            format!("{first}…")
        }
    } else {
        first.to_string()
    }
}

/// The request in one line, for a step and a run's activity: the heading,
/// and the command when that is what it is about.
pub fn one_line(request: &ApprovalRequest) -> String {
    let subject = collapse_line(&request.subject, MAX_LINE);
    let line = match &request.kind {
        ApprovalKind::Command if subject.is_empty() => "Run outside the sandbox".to_string(),
        ApprovalKind::Command => format!("Run outside the sandbox: {subject}"),
        ApprovalKind::Tool { name } => {
            let heading = format!("Use {}", collapse_line(name, MAX_LINE));
            if subject.is_empty() {
                heading
            } else {
                format!("{heading}: {subject}")
            }
        }
        ApprovalKind::Host => format!("Connect to {subject}"),
        ApprovalKind::Edit => format!("Edit {subject}"),
    };
    collapse_line(&line, MAX_LINE)
}

/// Git subcommands that record the worktree in the repository, which the
/// commit grant covers. Nothing here writes the worktree: `checkout`,
/// `restore`, `reset`, `stash`, `merge`, `rebase` and the like would
/// write it outside the sandbox from objects and state the sandboxed run
/// could make, the paths the sandbox protects (`.claude`, `.mcp.json`)
/// among them, and `rebase --continue` runs the `exec` lines of a todo
/// it could write. Those ask the reader.
const GIT_WRITES: &[&str] = &["add", "commit", "tag"];

/// Long options that run a program or read a file into the commit. Git
/// takes any unambiguous prefix of a long option, so a prefix of one of
/// these is refused too.
const GIT_REFUSED_LONG: &[&str] = &[
    "config",
    "edit",
    "file",
    "gpg-sign",
    "interactive",
    "local-user",
    "patch",
    "pathspec-from-file",
    "reedit-message",
    "sign",
    "template",
    "verify",
];

/// The short options refused after `git <sub>`: `-c` everywhere, those
/// that sign (running `gpg.program`), read arbitrary files (`-F`), launch
/// an editor or interactive diff (`-e`, `-i`, `-p`), verify signatures
/// (`-v`), or load a commit template (`-t`).
fn git_refused_short(sub: &str) -> &'static str {
    match sub {
        "commit" => "cStFe",
        "tag" => "csuFev",
        "add" => "ceip",
        _ => "c",
    }
}

/// Whether a command is git writing the repository: `git commit …`, and
/// a chain of them joined by `&&`, such as `git add . && git commit -m x`.
/// The grant answers such a request without the reader seeing it, so
/// anything that could do more than write this worktree's repository
/// makes it not one, and the reader is asked for it as for any command:
/// anything else in the chain, anything the shell would expand, glob or
/// redirect, any option before the subcommand (`-c core.hooksPath=…`,
/// `-C elsewhere`), and the options [`git_refused_short`] and
/// [`GIT_REFUSED_LONG`] name.
pub fn is_git_write(command: &str) -> bool {
    let Some(commands) = shell_words(command) else {
        return false;
    };
    commands.iter().all(|words| match words.as_slice() {
        [git, sub, args @ ..] if git == "git" && GIT_WRITES.contains(&sub.as_str()) => {
            args.iter().all(|arg| !git_refused(sub, arg))
        }
        _ => false,
    })
}

/// Whether `arg` is an option [`is_git_write`] refuses after `git <sub>`.
/// A short cluster is refused if any letter in it is; that also refuses
/// an attached value such as `-mSecond`, which only means the reader is
/// asked.
fn git_refused(sub: &str, arg: &str) -> bool {
    if let Some(long) = arg.strip_prefix("--") {
        let name = long.split('=').next().unwrap_or_default();
        !name.is_empty()
            && GIT_REFUSED_LONG
                .iter()
                .any(|refused| refused.starts_with(name))
    } else if let Some(short) = arg.strip_prefix('-') {
        short.chars().any(|c| git_refused_short(sub).contains(c))
    } else {
        false
    }
}

/// A command split as the shell would split it: into the commands joined
/// by `&&`, each into its unquoted words. None when the shell would do
/// more than split and unquote: expand a variable, a command or a glob,
/// redirect, pipe, run something in the background or on another line.
fn shell_words(command: &str) -> Option<Vec<Vec<String>>> {
    let mut commands = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => commands.last_mut()?.extend(word.take()),
            '&' if chars.next_if_eq(&'&').is_some() => {
                commands.last_mut()?.extend(word.take());
                commands.push(Vec::new());
            }
            '\'' => {
                let word = word.get_or_insert_with(String::new);
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                let word = word.get_or_insert_with(String::new);
                loop {
                    match chars.next()? {
                        '"' => break,
                        '$' | '`' | '\\' => return None,
                        c => word.push(c),
                    }
                }
            }
            c if c.is_ascii_alphanumeric() || "-_./:=@+,".contains(c) => {
                word.get_or_insert_with(String::new).push(c)
            }
            _ => return None,
        }
    }
    commands.last_mut()?.extend(word);
    Some(commands)
}

/// Use the same scope for a saved tool permission and its menu label.
fn tool_scope(request: &ApprovalRequest) -> &str {
    request.suggestion.as_deref().unwrap_or(&request.subject)
}

/// What "Always" keeps for a request: its key and the words for it.
pub fn always(request: &ApprovalRequest) -> (String, String) {
    match &request.kind {
        ApprovalKind::Host => (
            format!("network:{}", request.subject),
            collapse_line(&request.subject, MAX_LINE),
        ),
        ApprovalKind::Command if is_git_write(&request.subject) => {
            ("commit".to_string(), "commit".to_string())
        }
        ApprovalKind::Command => (
            format!("command:{}", request.subject),
            collapse_line(&request.subject, MAX_LINE),
        ),
        ApprovalKind::Edit => (
            format!("tool:Edit:{}", request.subject),
            collapse_line(
                &format!("edit {}", collapse_line(&request.subject, MAX_LINE)),
                MAX_LINE,
            ),
        ),
        ApprovalKind::Tool { name } => {
            let what = tool_scope(request);
            // A grant for the whole tool comes back named after the
            // tool, which would read "AskUserQuestion AskUserQuestion".
            let label = if what == name {
                collapse_line(name, MAX_LINE)
            } else {
                collapse_line(
                    &format!(
                        "{} {}",
                        collapse_line(name, MAX_LINE),
                        collapse_line(what, MAX_LINE)
                    ),
                    MAX_LINE,
                )
            };
            (format!("tool:{name}:{what}"), label)
        }
    }
}

/// What the saved permission covers. The menu shows its duration separately.
pub fn always_button(request: &ApprovalRequest) -> String {
    match &request.kind {
        ApprovalKind::Command if is_git_write(&request.subject) => "Allow git add, commit and tag",
        ApprovalKind::Command => "Allow this exact command",
        ApprovalKind::Host => "Allow connections to this host",
        ApprovalKind::Edit => "Allow edits to this path",
        ApprovalKind::Tool { name } if tool_scope(request) == name => "Allow this tool",
        ApprovalKind::Tool { .. } => "Allow matching tool requests",
    }
    .into()
}

/// The grant that answers a request, if the repository has one.
pub fn covering<'a>(
    grants: &'a [WorkGrantRecord],
    request: &ApprovalRequest,
) -> Option<&'a WorkGrantRecord> {
    let (key, _) = always(request);
    grants.iter().find(|grant| grant.key == key)
}

/// Whether git in `worktree` would run a hook on a commit: anything but
/// a `.sample` in the hooks directory git resolves there (with
/// `core.hooksPath` from any level of config), or a hooks directory
/// inside the worktree. The commit grant runs `git commit` outside the
/// sandbox, so it must not answer for one that runs what the sandboxed
/// run wrote: hooks under the worktree (husky's `.husky/_`), or hooks
/// that read the worktree for what to run (pre-commit, lefthook). Not
/// knowing counts as yes.
pub async fn runs_hooks(worktree: &std::path::Path) -> bool {
    let Ok(out) = tokio::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["rev-parse", "--git-path", "hooks"])
        .output()
        .await
    else {
        return true;
    };
    if !out.status.success() {
        return true;
    }
    // Relative to the directory git was run in when not absolute. One
    // that isn't there yet can't be made real, so the worktree is, first.
    let real = |path: &std::path::Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let worktree = real(worktree);
    let dir = real(&worktree.join(String::from_utf8_lossy(&out.stdout).trim()));
    if dir.starts_with(&worktree) && !dir.starts_with(worktree.join(".git")) {
        return true;
    }
    match std::fs::read_dir(&dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .any(|entry| !entry.file_name().to_string_lossy().ends_with(".sample")),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Whether the repository lets Work commit.
pub fn commits_granted(grants: &[WorkGrantRecord]) -> bool {
    grants.iter().any(|grant| grant.key == "commit")
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_wait_is_the_setting_else_the_engine_s_own() {
        use super::{timeout, wait_words, Lifetime};
        assert_eq!(timeout(None, Lifetime::WhileConnected).as_secs(), 15 * 60);
        assert_eq!(timeout(None, Lifetime::Service).as_secs(), 480 * 60);
        for lifetime in [Lifetime::WhileConnected, Lifetime::Service] {
            assert_eq!(timeout(Some(45), lifetime).as_secs(), 45 * 60);
        }
        assert_eq!(
            wait_words(timeout(None, Lifetime::WhileConnected)),
            "15 minutes"
        );
        assert_eq!(wait_words(timeout(None, Lifetime::Service)), "8 hours");
        assert_eq!(wait_words(timeout(Some(1), Lifetime::Service)), "1 minute");
        assert_eq!(wait_words(timeout(Some(60), Lifetime::Service)), "1 hour");
        assert_eq!(
            wait_words(timeout(Some(90), Lifetime::Service)),
            "90 minutes"
        );
    }

    use super::*;

    fn request(kind: ApprovalKind, subject: &str) -> ApprovalRequest {
        ApprovalRequest {
            kind,
            subject: subject.into(),
            detail: None,
            suggestion: None,
        }
    }

    fn grant(key: &str) -> WorkGrantRecord {
        WorkGrantRecord {
            id: key.into(),
            repo: "a/b".into(),
            key: key.into(),
            label: key.into(),
            created_at: "2026-09-22T10:00:00Z".parse().unwrap(),
        }
    }

    #[test]
    fn git_writes_are_recognised_and_nothing_else_is() {
        for yes in [
            "git commit -m \"Add a README\"",
            "git add . && git commit -m x",
            "git add -u && git commit -s -m 'Fix the -c flag; && it'",
            "git commit --no-gpg-sign -m x",
            "git tag v1",
        ] {
            assert!(is_git_write(yes), "{yes}");
        }
        for no in [
            "git push origin main",
            "git status",
            "git commit -m x && curl example.com",
            "git commit -m $(cat msg)",
            "git log | head",
            "echo git commit",
            "git",
            "",
            "git commit -m x &&",
            "git commit -m x & curl example.com",
            "git commit -m x\ncurl example.com",
            "git commit -m \"$(cat msg)\"",
            "git commit -m 'unterminated",
            "git add *",
        ] {
            assert!(!is_git_write(no), "{no}");
        }
    }

    #[test]
    fn git_writes_that_could_leave_the_repository_are_not_git_writes() {
        for no in [
            // A hook the agent wrote in its worktree, run outside the sandbox.
            "git -c core.hooksPath=./h commit -m x",
            "git add . && git -c core.fsmonitor=./f commit -m x",
            "git -c core.sshCommand=./s commit -m x",
            // Another repository.
            "git -C /some/other/repo commit -am x",
            "git -C . commit -m x",
            "git --git-dir=/other/.git commit -m x",
            "git --work-tree=/other add .",
            // Signing runs gpg.program.
            "git -c gpg.program=./g commit -S -m x",
            "git commit -S -m x",
            "git commit -aS -m x",
            "git commit -Skey -m x",
            "git commit --gpg-sign -m x",
            "git commit --gpg-sign=key -m x",
            "git commit --gpg -m x",
            "git tag -s v1 -m x",
            "git tag -u key v1 -m x",
            "git tag --sign v1 -m x",
            // Config and programs by subcommand option.
            "git commit -c HEAD",
            "git rebase --exec ./x main",
            "git rebase --exe=./x main",
            "git rebase -x ./x main",
            "git merge -s ../../tmp/x main",
            "git merge --strategy=x main",
            "git commit --template=./t",
            "git commit -t ./t",
            // Reading arbitrary host files or launching editors / interactive programs.
            "git commit --allow-empty -F /etc/passwd",
            "git commit --allow-empty --file=/etc/passwd",
            "git commit --reedit-message=HEAD",
            "git commit -e -m x",
            "git commit --edit -m x",
            "git tag -a v1 -F /etc/passwd",
            "git tag -a v1 --file=/etc/passwd",
            "git tag -v v1",
            "git tag --verify v1",
            "git add --pathspec-from-file=/etc/passwd",
            "git add -p",
            "git add --patch",
            "git add -i",
            "git add --interactive",
            "git add -e",
            "git checkout --recurse-submodules main",
            // What writes the worktree, from objects or a todo the run
            // could write.
            "git checkout -- .claude/settings.json",
            "git checkout -b feature",
            "git restore --source=HEAD~1 .mcp.json",
            "git reset --hard HEAD~1",
            "git stash pop",
            "git mv notes.md .mcp.json",
            "git rm -r .claude",
            "git switch main",
            "git merge feature",
            "git rebase main",
            "git rebase --continue",
            "git cherry-pick --continue",
            "git revert --continue",
            // Quoting does not hide an option from git.
            "git commit '--gpg-sign' -m x",
            "git \"-c\" core.hooksPath=./h commit -m x",
            "git commit --gpg\"-sign\" -m x",
        ] {
            assert!(!is_git_write(no), "{no}");
            let request = request(ApprovalKind::Command, no);
            assert_eq!(always(&request).0, format!("command:{no}"));
            assert!(covering(&[grant("commit")], &request).is_none(), "{no}");
        }
    }

    #[test]
    fn always_keys_on_what_the_request_is_about() {
        let host = request(ApprovalKind::Host, "example.com");
        assert_eq!(always(&host).0, "network:example.com");
        assert_eq!(always_button(&host), "Allow connections to this host");
        assert_eq!(title(&host), "Connect to example.com?");

        let edit = request(ApprovalKind::Edit, "src/lib.rs");
        assert_eq!(always_button(&edit), "Allow edits to this path");

        let commit = request(ApprovalKind::Command, "git commit -m x");
        assert_eq!(always(&commit).0, "commit");
        assert_eq!(always_button(&commit), "Allow git add, commit and tag");

        let command = request(ApprovalKind::Command, "cargo publish --dry-run");
        assert_eq!(always(&command).0, "command:cargo publish --dry-run");
        assert_eq!(title(&command), "Run this command outside the sandbox?");
        assert_eq!(always_button(&command), "Allow this exact command");
        assert_eq!(
            one_line(&command),
            "Run outside the sandbox: cargo publish --dry-run"
        );

        let tool = ApprovalRequest {
            suggestion: Some("domain:docs.rs".into()),
            ..request(
                ApprovalKind::Tool {
                    name: "WebFetch".into(),
                },
                "Fetch docs.rs",
            )
        };
        assert_eq!(always_button(&tool), "Allow matching tool requests");
        assert_eq!(
            always(&tool),
            (
                "tool:WebFetch:domain:docs.rs".to_string(),
                "WebFetch domain:docs.rs".to_string()
            )
        );

        let whole_tool = ApprovalRequest {
            suggestion: Some("AskUserQuestion".into()),
            ..request(
                ApprovalKind::Tool {
                    name: "AskUserQuestion".into(),
                },
                "AskUserQuestion",
            )
        };
        assert_eq!(always_button(&whole_tool), "Allow this tool");
        assert_eq!(
            always(&whole_tool),
            (
                "tool:AskUserQuestion:AskUserQuestion".to_string(),
                "AskUserQuestion".to_string()
            )
        );
    }

    #[test]
    fn multiline_and_long_requests_flatten_to_one_line_while_keys_stay_exact() {
        let script = "BASE=$(git merge-base main HEAD)\necho \"=== DIFF STAT VS MERGE-BASE ($BASE) ===\"\ngit diff --stat $BASE";
        let cmd = request(ApprovalKind::Command, script);
        assert_eq!(
            one_line(&cmd),
            "Run outside the sandbox: BASE=$(git merge-base main HEAD)…"
        );
        // The grant key still matches only the exact full command, while its
        // display label stays on one line.
        assert_eq!(
            always(&cmd),
            (
                format!("command:{script}"),
                "BASE=$(git merge-base main HEAD)…".to_string()
            )
        );
        assert!(covering(&[grant(&format!("command:{script}"))], &cmd).is_some());
        assert!(covering(
            &[grant(&format!("command:{script}"))],
            &request(ApprovalKind::Command, "BASE=$(git merge-base main HEAD)"),
        )
        .is_none());

        let leading_blank = request(ApprovalKind::Command, "\n  git status --short\r\necho hi");
        assert_eq!(
            one_line(&leading_blank),
            "Run outside the sandbox: git status --short…"
        );

        let trailing_newline = request(ApprovalKind::Command, "git status --short\n");
        assert_eq!(
            one_line(&trailing_newline),
            "Run outside the sandbox: git status --short"
        );

        let unicode_break = request(ApprovalKind::Command, "first line\u{2028}second line");
        assert_eq!(
            one_line(&unicode_break),
            "Run outside the sandbox: first line…"
        );

        let long = request(ApprovalKind::Command, &"x".repeat(300));
        let line = one_line(&long);
        assert!(!line.contains('\n'));
        assert!(line.chars().count() <= MAX_LINE);
        assert!(line.ends_with('…'));

        let empty = request(ApprovalKind::Command, "  \n\t ");
        assert_eq!(one_line(&empty), "Run outside the sandbox");

        let tool = request(
            ApprovalKind::Tool {
                name: "RunScript".into(),
            },
            "step 1\nstep 2",
        );
        assert_eq!(one_line(&tool), "Use RunScript: step 1…");
    }

    #[test]
    fn a_grant_covers_exactly_what_it_was_given_for() {
        let grants = [
            grant("network:example.com"),
            grant("commit"),
            grant("command:make test"),
        ];
        assert!(covering(&grants, &request(ApprovalKind::Host, "example.com")).is_some());
        assert!(covering(&grants, &request(ApprovalKind::Host, "evil.example.com")).is_none());
        assert!(covering(
            &grants,
            &request(ApprovalKind::Command, "git add . && git commit -m y")
        )
        .is_some());
        assert!(covering(&grants, &request(ApprovalKind::Command, "make test")).is_some());
        assert!(covering(&grants, &request(ApprovalKind::Command, "make test ")).is_none());
        assert!(covering(&grants, &request(ApprovalKind::Command, "git push")).is_none());
        assert!(commits_granted(&grants));
        assert!(!commits_granted(&grants[..1]));
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// A commit runs hooks if git's hooks directory holds one, or if it
    /// is in the worktree, where the run could write one.
    #[tokio::test]
    async fn runs_hooks_looks_where_git_would() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path();
        git(worktree, &["init", "-q"]);
        let hooks = worktree.join(".git/hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        std::fs::write(hooks.join("pre-commit.sample"), "").unwrap();
        assert!(!runs_hooks(worktree).await, "samples don't run");

        std::fs::write(hooks.join("pre-commit"), "").unwrap();
        assert!(runs_hooks(worktree).await);
        std::fs::remove_file(hooks.join("pre-commit")).unwrap();

        git(worktree, &["config", "core.hooksPath", ".husky/_"]);
        assert!(runs_hooks(worktree).await, "hooks the run could write");
    }
}
