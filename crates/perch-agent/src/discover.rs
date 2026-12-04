//! What is installed, found without being told: where each binary is, and
//! which models Codex and agy will run. Claude Code has stable aliases, so its list
//! is fixed; Codex has only slugs that change with each release, so its
//! own catalog is the list.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Where the CLIs and what they need get installed: the native installers'
/// bin directories, Homebrew, MacPorts, Nix and Cargo. A Finder launch gets
/// only `/usr/bin:/bin:/usr/sbin:/sbin` on `PATH`, which holds none of them.
pub fn install_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let cargo_home = std::env::var_os("CARGO_HOME").map(PathBuf::from);
    install_dirs_in(home.as_deref(), cargo_home.as_deref())
}

fn install_dirs_in(home: Option<&Path>, cargo_home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = home {
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".opencode/bin"));
    }
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"].map(PathBuf::from));
    if let Some(home) = home {
        dirs.push(home.join(".nix-profile/bin"));
    }
    if let Some(root) = cargo_home.filter(|p| p.is_absolute()) {
        dirs.push(root.join("bin"));
    } else if let Some(home) = home.filter(|p| p.is_absolute()) {
        dirs.push(home.join(".cargo/bin"));
    }
    dirs
}

/// `path` with each of `extra` that exists and is not already on it added
/// at the end, so what the user put first still wins. An npm-installed
/// CLI is a `#!/usr/bin/env node` script, and without this a Finder launch
/// finds the script but not `node`. `None` when there is nothing to change.
///
/// Its relative entries go, an empty one included, which means the
/// current directory. What Perch starts runs in a checkout, a pull
/// request's among them, where `.` or `node_modules/.bin` would find
/// whatever program the pull request put there.
pub fn path_with_install_dirs(path: Option<&OsStr>, extra: &[PathBuf]) -> Option<OsString> {
    let given = path
        .into_iter()
        .flat_map(std::env::split_paths)
        .collect::<Vec<_>>();
    let mut dirs = given
        .iter()
        .filter(|dir| dir.is_absolute())
        .cloned()
        .collect::<Vec<_>>();
    for dir in extra {
        if dir.is_dir() && !dirs.contains(dir) {
            dirs.push(dir.clone());
        }
    }
    (dirs != given)
        .then(|| std::env::join_paths(dirs).ok())
        .flatten()
}

/// Where a binary is. A name is looked up on `PATH`, then in the
/// directories the two CLIs install into, so an app launched from the
/// Finder with a bare `PATH` still finds them. A path is taken as given,
/// with a leading `~` expanded. `None` means it is not there.
pub fn find_binary(binary: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    find_binary_in(
        binary,
        std::env::var_os("PATH").as_deref(),
        &install_dirs(),
        home.as_deref(),
    )
}

/// `find_binary` with its environment passed in, so it can be tested.
pub fn find_binary_in(
    binary: &str,
    path: Option<&OsStr>,
    extra: &[PathBuf],
    home: Option<&Path>,
) -> Option<PathBuf> {
    if binary.contains('/') {
        let expanded = match (binary.strip_prefix("~/"), home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(binary),
        };
        return expanded.is_file().then_some(expanded);
    }
    let on_path = path
        .into_iter()
        .flat_map(std::env::split_paths)
        .collect::<Vec<_>>();
    on_path
        .iter()
        .chain(extra.iter())
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(binary))
        .find(|candidate| candidate.is_file())
}

/// Perch keeps a speed choice with the model selection in saved runs and
/// defaults. Only the base model name goes to the provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelSpeed {
    Fast,
    Ultrafast,
}

impl ModelSpeed {
    pub fn selection(self, model: &str) -> String {
        format!("{model} ({})", self.label())
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Fast => "Fast",
            Self::Ultrafast => "Ultrafast",
        }
    }

    pub(crate) fn codex_tier(self) -> &'static str {
        match self {
            Self::Fast => "priority",
            Self::Ultrafast => "ultrafast",
        }
    }

    pub fn split(selection: &str) -> (&str, Option<Self>) {
        if let Some(model) = selection.strip_suffix(" (Fast)") {
            (model, Some(Self::Fast))
        } else if let Some(model) = selection.strip_suffix(" (Ultrafast)") {
            (model, Some(Self::Ultrafast))
        } else {
            (selection, None)
        }
    }
}

/// One model Codex or Gemini offers, from its catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexModel {
    pub slug: String,
    pub display_name: String,
    /// The effort names it takes, as the catalog spells them. `None` when
    /// the catalog did not advertise effort levels; `Some([])` when the
    /// model offers no configurable effort. Codex silently runs a level
    /// it lacks at the nearest one it has, so the picker uses this to
    /// say so.
    pub efforts: Option<Vec<String>>,
    pub speeds: Vec<ModelSpeed>,
}

/// The models Codex lists, in its order. Hidden ones, internal models
/// like its reviewer, are left out. Anything unparseable is skipped, not
/// fatal: the catalog is `codex debug models`, a tool for looking rather
/// than a promise, and a changed shape should cost entries, not the run.
pub fn parse_codex_catalog(json: &str) -> Vec<CodexModel> {
    let Ok(v) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let models = match v.get("models").or(Some(&v)) {
        Some(Value::Array(models)) => models.clone(),
        _ => return Vec::new(),
    };
    models
        .iter()
        .filter(|m| {
            m.get("visibility")
                .and_then(Value::as_str)
                .unwrap_or("list")
                == "list"
        })
        .filter_map(|m| {
            let slug = m.get("slug").and_then(Value::as_str)?.to_string();
            let display_name = m
                .get("display_name")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| slug.clone());
            let efforts = m
                .get("supported_reasoning_levels")
                .and_then(Value::as_array)
                .map(|levels| {
                    levels
                        .iter()
                        .filter_map(|l| l.get("effort").and_then(Value::as_str))
                        .map(str::to_string)
                        .collect()
                });
            let speeds = [ModelSpeed::Fast, ModelSpeed::Ultrafast]
                .into_iter()
                .filter(
                    |speed| match m.get("service_tiers").and_then(Value::as_array) {
                        Some(tiers) if !tiers.is_empty() => tiers
                            .iter()
                            .any(|t| t["id"].as_str() == Some(speed.codex_tier())),
                        _ => m["additional_speed_tiers"].as_array().is_some_and(|tiers| {
                            tiers.iter().any(|t| {
                                t.as_str()
                                    .is_some_and(|name| name.eq_ignore_ascii_case(speed.label()))
                            })
                        }),
                    },
                )
                .collect();
            Some(CodexModel {
                speeds,
                slug,
                display_name,
                efforts,
            })
        })
        .collect()
}

/// Ask Claude Code for its model capabilities without sending a user turn.
/// Selecting the Fable alias makes the catalog identify its resolved model too.
pub async fn claude_fast_models(binary: &Path) -> Vec<String> {
    claude_fast_models_with_env(binary, &crate::ResolvedAgentEnv::default()).await
}

pub async fn claude_fast_models_with_env(
    binary: &Path,
    env: &crate::ResolvedAgentEnv,
) -> Vec<String> {
    use tokio::io::AsyncWriteExt;
    let probe = async {
        let mut command = tokio::process::Command::new(binary);
        command
            .args([
                "--safe-mode",
                "--setting-sources",
                "user",
                "--strict-mcp-config",
                "--no-session-persistence",
                "--model",
                "fable",
                "-p",
                "--verbose",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ])
            .current_dir(std::env::temp_dir())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        env.apply_for(crate::Backend::ClaudeCode, &mut command);
        let mut child = command.spawn().ok()?;
        let initialize =
            br#"{"type":"control_request","request_id":"models","request":{"subtype":"initialize"}}
"#;
        child.stdin.take()?.write_all(initialize).await.ok()?;
        let output = child.wait_with_output().await.ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8(output.stdout)
            .ok()?
            .lines()
            .find_map(|line| {
                let event: Value = serde_json::from_str(line).ok()?;
                let models = event.pointer("/response/response/models")?.as_array()?;
                Some(
                    models
                        .iter()
                        .filter(|m| m["supportsFastMode"] == true)
                        .flat_map(|m| {
                            ["value", "resolvedModel"]
                                .into_iter()
                                .filter_map(|key| m[key].as_str().map(str::to_owned))
                        })
                        .collect(),
                )
            })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), probe)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Ask the binary for its catalog. Half a second on a warm cache, and
/// bounded so a stuck CLI cannot hold the window's startup.
pub async fn codex_catalog(binary: &Path) -> Result<Vec<CodexModel>, String> {
    codex_catalog_with_env(binary, &crate::ResolvedAgentEnv::default()).await
}

pub async fn codex_catalog_with_env(
    binary: &Path,
    env: &crate::ResolvedAgentEnv,
) -> Result<Vec<CodexModel>, String> {
    let mut cmd = tokio::process::Command::new(binary);
    cmd.args(["debug", "models"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    env.apply_for(crate::Backend::Codex, &mut cmd);
    let output = tokio::time::timeout(std::time::Duration::from_secs(10), cmd.output())
        .await
        .map_err(|_| "codex debug models took more than ten seconds".to_string())?
        .map_err(|e| format!("could not run codex debug models: {e}"))?;
    if !output.status.success() {
        let tail = String::from_utf8_lossy(&output.stderr)
            .lines()
            .last()
            .unwrap_or("")
            .to_string();
        return Err(format!(
            "codex debug models exited with {}: {tail}",
            output.status
        ));
    }
    let models = parse_codex_catalog(&String::from_utf8_lossy(&output.stdout));
    if models.is_empty() {
        return Err("codex debug models listed no models".into());
    }
    Ok(models)
}

/// The effort suffixes `agy models` puts on a model's id, one id per
/// level: `gemini-4-carbon-high`.
const GEMINI_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// The Gemini models `agy models` lists, one line each, `id<TAB>name`,
/// folded into one entry per model with the levels it lists. agy takes
/// the bare model with `--effort`. Only Gemini's own: agy also offers
/// other providers' models, which Perch runs through their own CLIs.
pub fn parse_gemini_catalog(text: &str) -> Vec<CodexModel> {
    let mut models: Vec<CodexModel> = Vec::new();
    for line in text.lines() {
        let mut parts = line.splitn(2, '\t');
        let id = parts.next().unwrap_or("").trim();
        if !id.starts_with("gemini-") || id.contains(char::is_whitespace) {
            continue;
        }
        let name = parts.next().unwrap_or(id).trim();
        let (slug, effort) = GEMINI_EFFORTS
            .iter()
            .find_map(|effort| {
                id.strip_suffix(effort)
                    .and_then(|rest| rest.strip_suffix('-'))
                    .map(|rest| (rest, Some(*effort)))
            })
            .unwrap_or((id, None));
        // "Gemini 4 Carbon (High)" names the model at one level.
        let display_name = match name.rsplit_once(" (") {
            Some((base, _)) if effort.is_some() => base.to_string(),
            _ => name.to_string(),
        };
        let at = match models.iter().position(|m| m.slug == slug) {
            Some(at) => at,
            None => {
                models.push(CodexModel {
                    slug: slug.to_string(),
                    display_name,
                    efforts: Some(Vec::new()),
                    speeds: Vec::new(),
                });
                models.len() - 1
            }
        };
        if let Some(effort) = effort {
            let efforts = models[at].efforts.get_or_insert_with(Vec::new);
            if !efforts.iter().any(|e| e == effort) {
                efforts.push(effort.to_string());
            }
        }
    }
    for model in &mut models {
        if let Some(efforts) = &mut model.efforts {
            efforts.sort_by_key(|e| GEMINI_EFFORTS.iter().position(|g| g == e));
        }
    }
    models
}

/// Ask agy for its models: `agy models`, which asks the account's
/// service, so it is bounded like Codex's.
pub async fn gemini_catalog(binary: &Path) -> Result<Vec<CodexModel>, String> {
    gemini_catalog_with_env(binary, &crate::ResolvedAgentEnv::default()).await
}

pub async fn gemini_catalog_with_env(
    binary: &Path,
    env: &crate::ResolvedAgentEnv,
) -> Result<Vec<CodexModel>, String> {
    let mut cmd = tokio::process::Command::new(binary);
    cmd.arg("models")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    env.apply_for(crate::Backend::Gemini, &mut cmd);
    let output = tokio::time::timeout(std::time::Duration::from_secs(10), cmd.output())
        .await
        .map_err(|_| "agy models took more than ten seconds".to_string())?
        .map_err(|e| format!("could not run agy models: {e}"))?;
    if !output.status.success() {
        let tail = String::from_utf8_lossy(&output.stderr)
            .lines()
            .last()
            .unwrap_or("")
            .to_string();
        return Err(format!("agy models exited with {}: {tail}", output.status));
    }
    let models = parse_gemini_catalog(&String::from_utf8_lossy(&output.stdout));
    if models.is_empty() {
        return Err("agy models listed no Gemini models".into());
    }
    Ok(models)
}

/// The model Codex itself would run, from its own `config.toml`. The
/// fallback when the catalog cannot be read: one entry the CLI is known
/// to accept.
pub fn codex_default_model() -> Option<String> {
    let home = crate::ResolvedAgentEnv::default().codex_home()?;
    codex_default_model_in(&home)
}

pub fn codex_default_model_in(home: &Path) -> Option<String> {
    let text = std::fs::read_to_string(home.join("config.toml")).ok()?;
    let table = text.parse::<toml::Table>().ok()?;
    table
        .get("model")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CATALOG: &str = r#"{"models":[
      {"slug":"gpt-6-astra","display_name":"GPT-6-Astra","visibility":"list","supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"high"},{"effort":"xhigh"},{"effort":"max"},{"effort":"ultra"}]},
      {"slug":"gpt-reserve","display_name":"GPT-Reserve","visibility":"hide","supported_reasoning_levels":[{"effort":"low"}]},
      {"slug":"gpt-5.5","display_name":"GPT-5.5","visibility":"list","supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"high"},{"effort":"xhigh"}]},
      {"display_name":"no slug","visibility":"list"}
    ]}"#;

    #[test]
    fn speeds_follow_catalog_capabilities() {
        let models = parse_codex_catalog(
            r#"[{"slug":"a","service_tiers":[{"id":"priority"},{"id":"ultrafast"},{"id":"other"}]},
            {"slug":"b","additional_speed_tiers":["fast"]},
            {"slug":"c","service_tiers":[],"additional_speed_tiers":["fast","ultrafast"]},
            {"slug":"d"}]"#,
        );
        assert_eq!(models[0].speeds, [ModelSpeed::Fast, ModelSpeed::Ultrafast]);
        assert_eq!(models[1].speeds, [ModelSpeed::Fast]);
        assert_eq!(models[2].speeds, [ModelSpeed::Fast, ModelSpeed::Ultrafast]);
        assert!(models[3].speeds.is_empty());
    }

    /// Writes a fake CLI script at `dir/name`, and returns once it can be run.
    ///
    /// On Linux a file open for writing can't be executed ("Text file busy"),
    /// and a process another test forks while the script is being written
    /// holds the write handle until it execs. So the script is run once with
    /// `PERCH_FAKE_PROBE` set, which ends it at once, until that works.
    fn fake_binary(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!("#!/bin/sh\n[ -n \"$PERCH_FAKE_PROBE\" ] && exit 0\n{body}\n"),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        for _ in 0..200 {
            match std::process::Command::new(&path)
                .env("PERCH_FAKE_PROBE", "1")
                .status()
            {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                result => {
                    assert!(result.unwrap().success());
                    return path;
                }
            }
        }
        panic!("{} stayed busy", path.display());
    }

    #[tokio::test]
    async fn claude_fast_models_reads_supported_aliases_and_scrubs_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let good = fake_binary(
            dir.path(),
            "claude-good",
            r#"if [ -n "$GITHUB_TOKEN" ]; then exit 2; fi
read -r req
echo '{"type":"control_response","response":{"response":{"models":[{"value":"opus","resolvedModel":"claude-opus-5-5","supportsFastMode":true},{"value":"fable","resolvedModel":"claude-fable-5-2","supportsFastMode":true},{"value":"sonnet","resolvedModel":"claude-sonnet-5-5","supportsFastMode":false},{"value":"haiku"}]}}}'"#,
        );
        let bad = fake_binary(dir.path(), "claude-bad", "exit 1");

        // SAFETY: test checks scrub_env removes GITHUB_TOKEN in child process.
        unsafe { std::env::set_var("GITHUB_TOKEN", "ghp_secret_should_be_scrubbed") };
        let fast = claude_fast_models(&good).await;
        unsafe { std::env::remove_var("GITHUB_TOKEN") };
        assert_eq!(
            fast,
            ["opus", "claude-opus-5-5", "fable", "claude-fable-5-2"]
        );
        assert!(claude_fast_models(&bad).await.is_empty());
        assert!(claude_fast_models(&dir.path().join("missing"))
            .await
            .is_empty());
    }

    #[test]
    fn the_catalog_lists_visible_models_in_order_with_their_efforts() {
        let models = parse_codex_catalog(CATALOG);
        assert_eq!(
            models.iter().map(|m| m.slug.as_str()).collect::<Vec<_>>(),
            ["gpt-6-astra", "gpt-5.5"]
        );
        assert_eq!(models[0].display_name, "GPT-6-Astra");
        assert!(models[0]
            .efforts
            .as_ref()
            .is_some_and(|e| e.iter().any(|l| l == "ultra")));
        assert!(!models[1]
            .efforts
            .as_ref()
            .is_some_and(|e| e.iter().any(|l| l == "ultra")));

        let no_levels = parse_codex_catalog(
            r#"[{"slug":"unlisted-levels"},{"slug":"no-levels","supported_reasoning_levels":[]}]"#,
        );
        assert_eq!(no_levels[0].efforts, None);
        assert_eq!(no_levels[1].efforts, Some(Vec::new()));
    }

    #[test]
    fn agy_s_models_fold_into_one_entry_per_model_with_its_levels() {
        let listed = "Fetching available models...\n\
gemini-4-carbon-medium\tGemini 4 Carbon (Medium)\n\
gemini-4-carbon-high\tGemini 4 Carbon (High)\n\
gemini-4-carbon-low\tGemini 4 Carbon (Low)\n\
gemini-pro-orchestrator-neon\tOrchestrator (Neon)\n\
gemini-pro-orchestrator\tOrchestrator (Carbon)\n\
gemini-3.8-flash-high\tGemini 3.8 Flash (High)\n\
claude-opus-5-5-low\tClaude Opus 5.5 (Low)\n\
gpt-oss-120b-medium\tGPT-OSS 120B (Medium)\n";
        let models = parse_gemini_catalog(listed);
        assert_eq!(
            models.iter().map(|m| m.slug.as_str()).collect::<Vec<_>>(),
            [
                "gemini-4-carbon",
                "gemini-pro-orchestrator-neon",
                "gemini-pro-orchestrator",
                "gemini-3.8-flash"
            ]
        );
        assert_eq!(models[0].display_name, "Gemini 4 Carbon");
        assert_eq!(
            models[0].efforts.as_deref(),
            Some(["low", "medium", "high"].map(String::from).as_slice())
        );
        assert_eq!(models[1].display_name, "Orchestrator (Neon)");
        assert_eq!(models[1].efforts.as_deref(), Some([].as_slice()));
        assert_eq!(models[2].display_name, "Orchestrator (Carbon)");
        assert_eq!(models[2].efforts.as_deref(), Some([].as_slice()));
        assert_eq!(
            models[3].efforts.as_deref(),
            Some(["high".to_string()].as_slice())
        );
        assert!(parse_gemini_catalog("").is_empty());
    }

    #[test]
    fn a_broken_or_strange_catalog_yields_nothing_rather_than_failing() {
        assert!(parse_codex_catalog("not json").is_empty());
        assert!(parse_codex_catalog(r#"{"models": 3}"#).is_empty());
        assert!(parse_codex_catalog(r#"{"other": []}"#).is_empty());
        // A bare list, should the wrapper go.
        assert_eq!(parse_codex_catalog(r#"[{"slug":"x"}]"#)[0].slug, "x");
    }

    #[test]
    fn a_name_is_found_on_path_then_in_the_install_directories() {
        let dir = tempfile::tempdir().unwrap();
        let on_path = dir.path().join("bin");
        let extra = dir.path().join("local");
        std::fs::create_dir_all(&on_path).unwrap();
        std::fs::create_dir_all(&extra).unwrap();
        std::fs::write(on_path.join("claude"), "").unwrap();
        std::fs::write(extra.join("codex"), "").unwrap();
        let path = std::env::join_paths([&on_path]).unwrap();
        let extras = [extra.clone()];

        assert_eq!(
            find_binary_in("claude", Some(&path), &extras, None),
            Some(on_path.join("claude"))
        );
        assert_eq!(
            find_binary_in("codex", Some(&path), &extras, None),
            Some(extra.join("codex"))
        );
        assert_eq!(find_binary_in("gemini", Some(&path), &extras, None), None);
        assert_eq!(
            find_binary_in("claude", None, &[], None),
            None,
            "no PATH, no extras, nothing"
        );
    }

    #[test]
    fn cargo_bin_uses_an_absolute_cargo_home_or_the_rustup_default() {
        let home = Path::new("/home/reader");
        let default_bin = home.join(".cargo/bin");
        for cargo_home in [None, Some(Path::new("")), Some(Path::new("relative"))] {
            // Last, so a Homebrew or Nix cargo already listed wins.
            assert_eq!(
                install_dirs_in(Some(home), cargo_home).last(),
                Some(&default_bin)
            );
        }
        let custom = Path::new("/tools/cargo");
        let dirs = install_dirs_in(Some(home), Some(custom));
        assert_eq!(dirs.last(), Some(&custom.join("bin")));
        assert!(!dirs.contains(&default_bin));
        assert!(install_dirs_in(None, None)
            .iter()
            .all(|dir| !dir.ends_with(".cargo/bin")));
    }

    #[test]
    fn install_dirs_go_after_the_path_once_each_and_only_if_they_exist() {
        let dir = tempfile::tempdir().unwrap();
        let on_path = dir.path().join("bin");
        let brew = dir.path().join("brew");
        std::fs::create_dir_all(&on_path).unwrap();
        std::fs::create_dir_all(&brew).unwrap();
        let missing = dir.path().join("missing");
        let path = std::env::join_paths([&on_path]).unwrap();
        let extra = [on_path.clone(), missing, brew.clone()];

        let joined = path_with_install_dirs(Some(&path), &extra).unwrap();
        assert_eq!(
            std::env::split_paths(&joined).collect::<Vec<_>>(),
            [on_path.clone(), brew.clone()]
        );
        assert_eq!(
            path_with_install_dirs(Some(&joined), &extra),
            None,
            "nothing new to add"
        );
        assert_eq!(
            path_with_install_dirs(None, std::slice::from_ref(&brew)),
            Some(brew.into_os_string())
        );
    }

    #[test]
    fn relative_path_entries_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let on_path = dir.path().join("bin");
        std::fs::create_dir_all(&on_path).unwrap();
        // `::` is an empty entry, the current directory.
        let path = format!(".:node_modules/.bin:{}::", on_path.display());
        let kept = path_with_install_dirs(Some(OsStr::new(&path)), &[]).unwrap();
        assert_eq!(std::env::split_paths(&kept).collect::<Vec<_>>(), [on_path]);
        assert_eq!(
            path_with_install_dirs(Some(&kept), &[]),
            None,
            "nothing left to drop"
        );
    }

    #[test]
    fn a_path_is_taken_as_given_with_the_home_expanded() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("tools").join("codex");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(&bin, "").unwrap();

        assert_eq!(
            find_binary_in(bin.to_str().unwrap(), None, &[], None),
            Some(bin.clone())
        );
        assert_eq!(
            find_binary_in("~/tools/codex", None, &[], Some(dir.path())),
            Some(bin.clone())
        );
        assert_eq!(
            find_binary_in("~/tools/nope", None, &[], Some(dir.path())),
            None
        );
        assert_eq!(
            find_binary_in(dir.path().to_str().unwrap(), None, &[], None),
            None,
            "a directory is not a binary"
        );
    }

    #[test]
    fn codex_s_own_default_model_is_read_from_its_config() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(codex_default_model_in(home.path()), None);
        std::fs::write(home.path().join("config.toml"), "model = \"gpt-6-astra\"\nmodel_reasoning_effort = \"low\"\n[projects]\nmodel = \"other\"\n").unwrap();
        assert_eq!(
            codex_default_model_in(home.path()).as_deref(),
            Some("gpt-6-astra")
        );
        std::fs::write(
            home.path().join("config.toml"),
            "[agent]\nmodel = \"only-in-a-table\"\n",
        )
        .unwrap();
        assert_eq!(codex_default_model_in(home.path()), None);

        std::fs::write(
            home.path().join("config.toml"),
            "model = \"gpt-5.4\" # preferred\n",
        )
        .unwrap();
        assert_eq!(
            codex_default_model_in(home.path()).as_deref(),
            Some("gpt-5.4")
        );

        std::fs::write(home.path().join("config.toml"), "model = 'gpt-5.4-lit'\n").unwrap();
        assert_eq!(
            codex_default_model_in(home.path()).as_deref(),
            Some("gpt-5.4-lit")
        );
    }

    #[tokio::test]
    async fn the_catalog_comes_from_the_binary_and_a_failure_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let good = fake_binary(dir.path(), "codex", &format!("cat <<'EOF'\n{CATALOG}\nEOF"));
        let bad = fake_binary(
            dir.path(),
            "codex-bad",
            "echo 'no such command' >&2\nexit 2",
        );

        let models = codex_catalog(&good).await.unwrap();
        assert_eq!(models.len(), 2);
        let err = codex_catalog(&bad).await.unwrap_err();
        assert!(
            err.contains("exited") && err.contains("no such command"),
            "{err}"
        );
        let err = codex_catalog(&dir.path().join("missing"))
            .await
            .unwrap_err();
        assert!(err.contains("could not run"), "{err}");

        // AG-3: catalog probes scrub secret env vars like GITHUB_TOKEN.
        let env_check = fake_binary(
            dir.path(),
            "codex-env",
            &format!(
                "if [ -n \"$GITHUB_TOKEN\" ]; then echo \"leaked=$GITHUB_TOKEN\" >&2; exit 1; fi\ncat <<'EOF'\n{CATALOG}\nEOF"
            ),
        );
        // SAFETY: test checks scrub_env removes GITHUB_TOKEN in child process.
        unsafe { std::env::set_var("GITHUB_TOKEN", "ghp_secret_should_be_scrubbed") };
        let res = codex_catalog(&env_check).await;
        unsafe { std::env::remove_var("GITHUB_TOKEN") };
        assert!(res.is_ok(), "GITHUB_TOKEN was not scrubbed: {res:?}");
    }
}
