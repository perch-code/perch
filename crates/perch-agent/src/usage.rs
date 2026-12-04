//! How much of their plan's limits the reader has used, per CLI.
//!
//! One board across CLIs. `claude -p /usage` and `agy usage --json` print
//! Claude Code's and Gemini's limits as data without calling a model;
//! `codex app-server` answers `account/rateLimits/read` without starting a
//! thread. All are asked on a timer. And every run Perch starts for Claude
//! or Codex says the same as it goes: Claude's stream carries a
//! `rate_limit_event`, Codex's app-server an `account/rateLimits/updated`.
//! The parser hands each of those lines here, so the board is as fresh as
//! the last run or the last poll, whichever came later.
//!
//! The board is the process's, not a run's: the limits are the account's,
//! and every run of one CLI reports the same account.
//!
//! Each CLI names its plan its own way. Codex puts it in every snapshot;
//! Claude Code says it in `claude auth status`, asked beside `/usage`;
//! Antigravity only as a session starts, in the `_meta` of `session/new`,
//! so Gemini's plan is the one its last Work run named (ask and review
//! runs print, and start no session). The plans are kept beside the
//! board, and on disk when the poll says where, so a report that does
//! not name one, and an engine that has not run Gemini yet, still has
//! it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{watch, Notify};

use crate::Backend;

/// One CLI's limits as it last reported them.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Usage {
    /// "Pro Max", "Max 20x", "Google AI Ultra": the plan as the screen
    /// names it. Filled from the last plan the CLI named when the report
    /// itself does not say (see `remember_plan`).
    pub plan: Option<String>,
    pub windows: Vec<Window>,
    /// The CLI says work is refused until a window resets.
    pub limited: bool,
    /// Claude is billing work past the plan's limits as extra usage.
    pub overage: bool,
    /// Codex's free rate-limit resets the account holds.
    pub free_resets: Option<u64>,
    /// When Perch heard it.
    pub observed_at: Timestamp,
}

/// One rolling limit.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Window {
    /// The same window whichever source reported it: `session`, `weekly`,
    /// `weekly:Fable`.
    pub key: String,
    /// "5-hour", "Weekly", "Weekly · Fable".
    pub label: String,
    /// 0 to 100, and past 100 when a CLI says so.
    pub used_percent: f64,
    pub resets_at: Option<Timestamp>,
}

/// What is known of one CLI's limits.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct Account {
    pub usage: Option<Usage>,
    /// Why the last poll found nothing, until one succeeds. `usage`, if
    /// there is any, is older than that poll.
    pub error: Option<String>,
}

/// Every CLI's limits.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct Board {
    pub claude: Account,
    pub codex: Account,
    pub gemini: Account,
    #[serde(default)]
    pub opencode: Account,
}

impl Board {
    pub fn account(&self, backend: Backend) -> &Account {
        match backend {
            Backend::ClaudeCode => &self.claude,
            Backend::Codex => &self.codex,
            Backend::Gemini => &self.gemini,
            Backend::OpenCode => &self.opencode,
        }
    }

    fn account_mut(&mut self, backend: Backend) -> &mut Account {
        match backend {
            Backend::ClaudeCode => &mut self.claude,
            Backend::Codex => &mut self.codex,
            Backend::Gemini => &mut self.gemini,
            Backend::OpenCode => &mut self.opencode,
        }
    }
}

fn board() -> &'static watch::Sender<Board> {
    static BOARD: OnceLock<watch::Sender<Board>> = OnceLock::new();
    BOARD.get_or_init(|| watch::channel(Board::default()).0)
}

/// The board as it is now, and every change to it after.
pub fn subscribe() -> watch::Receiver<Board> {
    board().subscribe()
}

/// Put what a CLI reported on the board. A poll is the whole picture and
/// replaces what was there; a run's event may name only some windows, and
/// the others stand. The plan is the one it names, or else the last one
/// it named.
pub fn record(backend: Backend, mut usage: Usage, whole: bool) {
    // Under the board's lock, so a run naming a new plan and a poll
    // naming none cannot cross and put the old one back.
    board().send_modify(|board| {
        usage.plan = remember_plan(backend, usage.plan.take());
        let account = board.account_mut(backend);
        account.usage = Some(match account.usage.take() {
            Some(old) if !whole => merge(old, usage),
            _ => usage,
        });
        if whole {
            account.error = None;
        }
    });
}

fn record_error(backend: Backend, error: String) {
    board().send_modify(|board| board.account_mut(backend).error = Some(error));
}

/// Put a plan a CLI named outside its limits on the board, as a run
/// starting names Gemini's.
fn record_plan(backend: Backend, plan: String) {
    board().send_if_modified(|board| {
        let plan = remember_plan(backend, Some(plan));
        match &mut board.account_mut(backend).usage {
            Some(usage) if usage.plan != plan => {
                usage.plan = plan;
                true
            }
            _ => false,
        }
    });
}

/// The plan each CLI last named, as the screen names it.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Plans {
    claude: Option<String>,
    codex: Option<String>,
    gemini: Option<String>,
    opencode: Option<String>,
}

impl Plans {
    fn slot(&mut self, backend: Backend) -> &mut Option<String> {
        match backend {
            Backend::ClaudeCode => &mut self.claude,
            Backend::Codex => &mut self.codex,
            Backend::Gemini => &mut self.gemini,
            Backend::OpenCode => &mut self.opencode,
        }
    }
}

fn plans() -> &'static Mutex<Plans> {
    static PLANS: OnceLock<Mutex<Plans>> = OnceLock::new();
    PLANS.get_or_init(Mutex::default)
}

/// Where the plans are kept between engines, once `keep_fresh` says.
fn plans_file() -> &'static OnceLock<PathBuf> {
    static FILE: OnceLock<PathBuf> = OnceLock::new();
    &FILE
}

/// `named` when a report names the plan, which is then the one kept for
/// `backend`; otherwise the one kept.
fn remember_plan(backend: Backend, named: Option<String>) -> Option<String> {
    let mut plans = plans().lock().unwrap_or_else(|p| p.into_inner());
    let slot = plans.slot(backend);
    match named {
        Some(plan) if slot.as_ref() != Some(&plan) => {
            *slot = Some(plan.clone());
            if let Some(path) = plans_file().get() {
                save_plans(path, &plans);
            }
            Some(plan)
        }
        Some(plan) => Some(plan),
        None => slot.clone(),
    }
}

fn save_plans(path: &Path, plans: &Plans) {
    let saved = serde_json::to_vec_pretty(plans)
        .map_err(std::io::Error::other)
        .and_then(|json| {
            let partial = path.with_extension("json.partial");
            std::fs::write(&partial, json)?;
            std::fs::rename(&partial, path)
        });
    if let Err(error) = saved {
        tracing::warn!(path = %path.display(), %error, "could not keep the agents' plans");
    }
}

/// The plans kept at `path`, or none when there is no file or it does
/// not read.
fn read_plans(path: &Path) -> Plans {
    std::fs::read(path)
        .ok()
        .and_then(|json| serde_json::from_slice::<Plans>(&json).ok())
        .unwrap_or_default()
}

/// Take up the plans kept at `path`, under any named since this process
/// started, and keep them there from now on.
fn load_plans(path: &Path) {
    let kept = read_plans(path);
    let mut plans = plans().lock().unwrap_or_else(|p| p.into_inner());
    let mut taken = kept.clone();
    for backend in Backend::ALL {
        let slot = plans.slot(backend);
        if slot.is_none() {
            *slot = taken.slot(backend).take();
        }
    }
    if plans_file().set(path.to_path_buf()).is_ok() && *plans != kept {
        save_plans(path, &plans);
    }
}

/// `new` over `old`: its windows replace theirs by key, and what it does
/// not say, the plan and the free resets, is kept.
fn merge(old: Usage, new: Usage) -> Usage {
    let mut windows = old.windows;
    for window in new.windows {
        match windows.iter_mut().find(|w| w.key == window.key) {
            Some(slot) => *slot = window,
            None => windows.push(window),
        }
    }
    Usage {
        plan: new.plan.or(old.plan),
        windows,
        limited: new.limited,
        overage: new.overage,
        free_resets: new.free_resets.or(old.free_resets),
        observed_at: new.observed_at,
    }
}

/// A line of a run's output, in case it reports limits or names the plan.
fn observe(backend: Backend, line: &Value) {
    if backend == Backend::Gemini {
        if let Some(plan) = gemini_plan(line) {
            record_plan(backend, plan);
        }
    }
    let usage = match backend {
        Backend::ClaudeCode => from_claude_event(line),
        Backend::Codex => (line.get("method").and_then(Value::as_str)
            == Some("account/rateLimits/updated"))
        .then(|| line.pointer("/params/rateLimits"))
        .flatten()
        .and_then(from_codex_snapshot),
        Backend::Gemini | Backend::OpenCode => None,
    };
    if let Some(usage) = usage {
        record(backend, usage, false);
    }
}

/// Claude's `rate_limit_event`: each unified window's utilization, 0 to 1,
/// and when it resets.
pub fn from_claude_event(line: &Value) -> Option<Usage> {
    if line.get("type").and_then(Value::as_str) != Some("rate_limit_event") {
        return None;
    }
    let info = line.get("rate_limit_info")?;
    let mut windows: Vec<Window> = info
        .get("unifiedWindows")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(kind, w)| {
            let used = w.get("utilization").and_then(Value::as_f64)?;
            let (key, label) = claude_event_window(kind);
            Some(Window {
                key,
                label,
                used_percent: used * 100.0,
                resets_at: w.get("resetsAt").and_then(Value::as_i64).and_then(epoch),
            })
        })
        .collect();
    // An older event names only the window it is about.
    if windows.is_empty() {
        let kind = info.get("rateLimitType").and_then(Value::as_str)?;
        let used = info.get("utilization").and_then(Value::as_f64)?;
        let (key, label) = claude_event_window(kind);
        windows.push(Window {
            key,
            label,
            used_percent: used * 100.0,
            resets_at: info.get("resetsAt").and_then(Value::as_i64).and_then(epoch),
        });
    }
    order(&mut windows);
    Some(Usage {
        plan: None,
        windows,
        limited: info.get("status").and_then(Value::as_str) == Some("rejected"),
        overage: info.get("isUsingOverage").and_then(Value::as_bool) == Some(true),
        free_resets: None,
        observed_at: Timestamp::now(),
    })
}

/// `five_hour`, `seven_day` and `seven_day_<model>` in an event's words.
fn claude_event_window(kind: &str) -> (String, String) {
    match kind {
        "five_hour" => ("session".into(), "5-hour".into()),
        "seven_day" => ("weekly".into(), "Weekly".into()),
        other => match other.strip_prefix("seven_day_") {
            Some(model) => scoped(&capitalize(model)),
            None => (other.into(), capitalize(&other.replace('_', " "))),
        },
    }
}

fn scoped(model: &str) -> (String, String) {
    (format!("weekly:{model}"), format!("Weekly · {model}"))
}

/// `claude auth status`: the subscription a claude.ai sign-in carries,
/// "Max 20x" by its tier where that says more than its type does.
pub fn from_claude_auth(status: &Value) -> Option<String> {
    if status.get("loggedIn").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let named = |key: &str| {
        status
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let kind = named("subscriptionType")?;
    match named("planTier") {
        Some(tier) if tier.starts_with(kind) => Some(words(tier)),
        _ => Some(words(kind)),
    }
}

/// The plan agy names as an ACP session starts:
/// `result._meta.antigravity.tier.name` of `session/new` or
/// `session/resume`.
pub fn gemini_plan(line: &Value) -> Option<String> {
    line.pointer("/result/_meta/antigravity/tier/name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

/// The `/usage` command's report, on the line of `claude -p /usage
/// --output-format stream-json` that carries `usage_report`.
pub fn from_claude_report(line: &Value) -> Option<Usage> {
    let limits = line
        .pointer("/usage_report/rate_limits/limits")?
        .as_array()?;
    let mut windows: Vec<Window> = limits
        .iter()
        .filter_map(|limit| {
            let used = limit.get("percent").and_then(Value::as_f64)?;
            let kind = limit.get("kind").and_then(Value::as_str).unwrap_or("");
            let (key, label) = match kind {
                "session" => ("session".into(), "5-hour".into()),
                "weekly_all" => ("weekly".into(), "Weekly".into()),
                _ => match limit
                    .pointer("/scope/model/display_name")
                    .and_then(Value::as_str)
                {
                    Some(model) => scoped(model),
                    None => (kind.into(), capitalize(&kind.replace('_', " "))),
                },
            };
            Some(Window {
                key,
                label,
                used_percent: used,
                resets_at: limit
                    .get("resets_at")
                    .and_then(Value::as_str)
                    .and_then(|at| at.parse().ok()),
            })
        })
        .collect();
    order(&mut windows);
    Some(Usage {
        plan: None,
        limited: windows.iter().any(|w| w.used_percent >= 100.0),
        windows,
        overage: false,
        free_resets: None,
        observed_at: Timestamp::now(),
    })
}

/// A Codex `RateLimitSnapshot`, as `account/rateLimits/read` and
/// `account/rateLimits/updated` carry it. Only the `codex` limit: a
/// model with its own quota reports under another id.
pub fn from_codex_snapshot(snapshot: &Value) -> Option<Usage> {
    match snapshot.get("limitId").and_then(Value::as_str) {
        None | Some("codex") => {}
        Some(_) => return None,
    }
    let mut windows: Vec<Window> = ["primary", "secondary"]
        .iter()
        .filter_map(|slot| {
            let w = snapshot.get(*slot)?;
            let used = w.get("usedPercent").and_then(Value::as_f64)?;
            let (key, label) = codex_window(w.get("windowDurationMins").and_then(Value::as_u64));
            Some(Window {
                key,
                label,
                used_percent: used,
                resets_at: w.get("resetsAt").and_then(Value::as_i64).and_then(epoch),
            })
        })
        .collect();
    order(&mut windows);
    Some(Usage {
        plan: snapshot
            .get("planType")
            .and_then(Value::as_str)
            .and_then(codex_plan),
        windows,
        limited: snapshot
            .get("rateLimitReachedType")
            .is_some_and(|reached| !reached.is_null()),
        overage: false,
        free_resets: None,
        observed_at: Timestamp::now(),
    })
}

/// The whole answer to `account/rateLimits/read`: the snapshot, and the
/// free resets beside it.
pub fn from_codex_read(result: &Value) -> Option<Usage> {
    let snapshot = result
        .pointer("/rateLimitsByLimitId/codex")
        .or_else(|| result.get("rateLimits"))?;
    let mut usage = from_codex_snapshot(snapshot)?;
    usage.free_resets = result
        .pointer("/rateLimitResetCredits/availableCount")
        .and_then(Value::as_u64);
    if result.get("ordinaryUsageAllowed").and_then(Value::as_bool) == Some(false) {
        usage.limited = true;
    }
    Some(usage)
}

/// A Codex `planType` as the screen names it. Most are one word, but the
/// newer ones run words together, `promax`, or join them, `edu_plus`.
fn codex_plan(plan: &str) -> Option<String> {
    let named = match plan {
        "" | "unknown" => return None,
        "prolite" => "Pro Lite",
        "promax" => "Pro Max",
        "self_serve_business_usage_based" => "Business",
        "ent26" | "enterprise_cbp_usage_based" | "enterprise_cbp_automation" => "Enterprise",
        other => return Some(words(other)),
    };
    Some(named.to_string())
}

/// `max_20x` as "Max 20x": each word capitalized, but a multiplier.
fn words(snake: &str) -> String {
    snake
        .split('_')
        .filter(|word| !word.is_empty())
        .map(|word| {
            let multiplier = word
                .strip_suffix('x')
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            if multiplier {
                word.to_string()
            } else {
                capitalize(word)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A window named by its length, which is all Codex says of it.
fn codex_window(minutes: Option<u64>) -> (String, String) {
    match minutes {
        Some(300) => ("session".into(), "5-hour".into()),
        Some(10080) => ("weekly".into(), "Weekly".into()),
        Some(m) if m % 1440 == 0 => (format!("{m}m"), format!("{}-day", m / 1440)),
        Some(m) if m % 60 == 0 => (format!("{m}m"), format!("{}-hour", m / 60)),
        Some(m) => (format!("{m}m"), format!("{m}-minute")),
        None => ("window".into(), "Limit".into()),
    }
}

/// Read the Gemini Models group from the `agy usage --json` report.
pub fn from_gemini_report(line: &Value) -> Option<Usage> {
    if line
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|status| !status.eq_ignore_ascii_case("SUCCESS"))
    {
        return None;
    }
    if line.pointer("/command/name").and_then(Value::as_str) != Some("usage") {
        return None;
    }
    let groups = line.pointer("/command/data/groups")?.as_array()?;
    let mut windows: Vec<Window> = groups
        .iter()
        .filter(|group| is_gemini_group(group))
        .filter_map(|group| group.get("buckets").and_then(Value::as_array))
        .flatten()
        .filter_map(|bucket| {
            let remaining = bucket.get("remaining_fraction").and_then(Value::as_f64)?;
            let used_percent = ((1.0 - remaining) * 100.0).clamp(0.0, 100.0);
            let kind = bucket.get("window").and_then(Value::as_str).unwrap_or("");
            let (key, label) = match kind {
                "5h" => ("session".into(), "5-hour".into()),
                "weekly" => ("weekly".into(), "Weekly".into()),
                other if !other.is_empty() => (other.into(), capitalize(&other.replace('_', " "))),
                _ => {
                    let id = bucket.get("id").and_then(Value::as_str).unwrap_or("window");
                    let name = bucket
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("Limit");
                    (id.into(), name.into())
                }
            };
            Some(Window {
                key,
                label,
                used_percent,
                resets_at: bucket
                    .get("reset_time")
                    .and_then(Value::as_str)
                    .and_then(|at| at.parse::<Timestamp>().ok())
                    // Antigravity emits the Unix epoch when a bucket is untouched.
                    .filter(|at| at.as_second() > 0),
            })
        })
        .collect();
    if windows.is_empty() {
        return None;
    }
    order(&mut windows);
    Some(Usage {
        plan: None,
        limited: windows.iter().any(|w| w.used_percent >= 100.0),
        windows,
        overage: false,
        free_resets: None,
        observed_at: Timestamp::now(),
    })
}

fn is_gemini_group(group: &Value) -> bool {
    group
        .get("name")
        .and_then(Value::as_str)
        .is_some_and(|name| name.to_ascii_lowercase().starts_with("gemini"))
        || group
            .get("buckets")
            .and_then(Value::as_array)
            .is_some_and(|buckets| {
                buckets.iter().any(|b| {
                    b.get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| id.starts_with("gemini-"))
                })
            })
}

/// Shortest window first, a model's own after the ones for every model.
fn order(windows: &mut [Window]) {
    let rank = |w: &Window| match w.key.as_str() {
        "session" => 0,
        "weekly" => 2,
        k if k.starts_with("weekly:") => 3,
        _ => 1,
    };
    windows.sort_by_key(rank);
}

fn epoch(seconds: i64) -> Option<Timestamp> {
    Timestamp::from_second(seconds).ok()
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// How long a poll may take before it is given up on.
const POLL_TIMEOUT: Duration = Duration::from_secs(30);

/// Ask Claude Code for `/usage`, and beside it for the plan it is signed
/// in with, which the report leaves out.
pub async fn read_claude(binary: &Path, cwd: &Path) -> Result<Usage, String> {
    read_claude_with_env(binary, cwd, &crate::ResolvedAgentEnv::default()).await
}

async fn read_claude_with_env(
    binary: &Path,
    cwd: &Path,
    env: &crate::ResolvedAgentEnv,
) -> Result<Usage, String> {
    let (usage, plan) = tokio::join!(
        read_claude_usage(binary, cwd, env),
        read_claude_plan(binary, cwd, env)
    );
    let mut usage = usage?;
    usage.plan = plan;
    Ok(usage)
}

/// `/usage`. A local command: no model is called and nothing is billed.
/// Run with no settings, hooks or MCP servers, since none of them bear
/// on the answer and some would slow it down.
async fn read_claude_usage(
    binary: &Path,
    cwd: &Path,
    env: &crate::ResolvedAgentEnv,
) -> Result<Usage, String> {
    let mut command = Command::new(binary);
    command
        .args([
            "-p",
            "/usage",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--setting-sources",
            "",
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
        ])
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    env.apply_for(Backend::ClaudeCode, &mut command);
    let output = tokio::time::timeout(POLL_TIMEOUT, command.output())
        .await
        .map_err(|_| "Claude Code took too long to report usage".to_string())?
        .map_err(|e| format!("could not run {}: {e}", binary.display()))?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|line| from_claude_report(&line))
        .ok_or_else(|| "Claude Code reported no plan usage".to_string())
}

/// `claude auth status`: the subscription, which bills nothing either.
/// Nothing when it cannot say, as an older Claude Code or an API key
/// cannot; the usage stands without it.
async fn read_claude_plan(
    binary: &Path,
    cwd: &Path,
    env: &crate::ResolvedAgentEnv,
) -> Option<String> {
    let mut command = Command::new(binary);
    command
        .args(["auth", "status", "--json"])
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    env.apply_for(Backend::ClaudeCode, &mut command);
    let output = tokio::time::timeout(POLL_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    serde_json::from_slice::<Value>(&output.stdout)
        .ok()
        .as_ref()
        .and_then(from_claude_auth)
}

/// Ask Codex's app-server for the account's limits: initialize, one
/// read, and close stdin, which ends the server.
pub async fn read_codex(binary: &Path, cwd: &Path) -> Result<Usage, String> {
    read_codex_with_env(binary, cwd, &crate::ResolvedAgentEnv::default()).await
}

async fn read_codex_with_env(
    binary: &Path,
    cwd: &Path,
    env: &crate::ResolvedAgentEnv,
) -> Result<Usage, String> {
    let mut command = Command::new(binary);
    command
        .arg("app-server")
        .current_dir(cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    env.apply_for(Backend::Codex, &mut command);
    let mut child = command
        .spawn()
        .map_err(|e| format!("could not run {}: {e}", binary.display()))?;
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err("Codex's app-server has no pipes".into());
    };
    let exchange = async move {
        let mut lines = BufReader::new(stdout).lines();
        let send = |message: Value| {
            let mut line = message.to_string();
            line.push('\n');
            line
        };
        let initialize = send(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"clientInfo": {"name": "perch", "version": env!("CARGO_PKG_VERSION")}},
        }));
        stdin
            .write_all(initialize.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        while let Some(line) = lines.next_line().await.map_err(|e| e.to_string())? {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if v.get("method").is_some() {
                continue;
            }
            if let Some(error) = v.pointer("/error/message").and_then(Value::as_str) {
                return Err(error.to_string());
            }
            match v.get("id").and_then(Value::as_u64) {
                Some(1) => {
                    let ask = send(json!({"jsonrpc": "2.0", "method": "initialized"}))
                        + &send(json!({
                            "jsonrpc": "2.0",
                            "id": 2,
                            "method": "account/rateLimits/read",
                        }));
                    stdin
                        .write_all(ask.as_bytes())
                        .await
                        .map_err(|e| e.to_string())?;
                }
                Some(2) => {
                    return v
                        .get("result")
                        .and_then(from_codex_read)
                        .ok_or_else(|| "Codex reported no plan usage".to_string());
                }
                _ => {}
            }
        }
        Err("Codex's app-server ended without an answer".to_string())
    };
    let answer = tokio::time::timeout(POLL_TIMEOUT, exchange)
        .await
        .unwrap_or_else(|_| Err("Codex took too long to report usage".to_string()));
    let _ = child.kill().await;
    answer
}

/// Read Antigravity's plan limits with `agy usage --json`.
pub async fn read_gemini(binary: &Path, cwd: &Path) -> Result<Usage, String> {
    read_gemini_with_env(binary, cwd, &crate::ResolvedAgentEnv::default()).await
}

async fn read_gemini_with_env(
    binary: &Path,
    cwd: &Path,
    env: &crate::ResolvedAgentEnv,
) -> Result<Usage, String> {
    let mut command = Command::new(binary);
    command
        .args(["usage", "--json"])
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    env.apply_for(Backend::Gemini, &mut command);
    let output = tokio::time::timeout(POLL_TIMEOUT, command.output())
        .await
        .map_err(|_| "Gemini took too long to report usage".to_string())?
        .map_err(|e| format!("could not run {}: {e}", binary.display()))?;
    if !output.status.success() {
        return Err(gemini_usage_failure(output.status, &output.stderr));
    }
    parse_gemini_output(&output.stdout)
}

fn gemini_usage_failure(status: std::process::ExitStatus, stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let detail = text
        .lines()
        .map(str::trim)
        .find_map(|line| {
            line.strip_prefix("Error:")
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            text.lines()
                .rev()
                .map(str::trim)
                .find(|line| !line.is_empty())
        });
    match detail {
        Some(detail) => format!("agy usage --json failed: {detail}"),
        None => format!("agy usage --json failed with {status}"),
    }
}

fn parse_gemini_output(stdout: &[u8]) -> Result<Usage, String> {
    if stdout.trim_ascii().is_empty() {
        return Err("Gemini reported no plan usage".to_string());
    }
    match serde_json::from_slice::<Value>(stdout) {
        Ok(report) => {
            from_gemini_report(&report).ok_or_else(|| "Gemini reported no plan usage".to_string())
        }
        Err(err) => {
            let mut saw_json = false;
            for line in String::from_utf8_lossy(stdout).lines() {
                let Ok(value) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                saw_json = true;
                if let Some(usage) = from_gemini_report(&value) {
                    return Ok(usage);
                }
            }
            if saw_json {
                Err("Gemini reported no plan usage".to_string())
            } else {
                Err(format!("could not parse agy usage --json output: {err}"))
            }
        }
    }
}

// A run can outlive its gateway configuration. Each backend's watch version
// stays valid until that backend's executable or environment changes.
#[derive(Clone, Default, PartialEq, Eq)]
enum AccountSource {
    #[default]
    Standalone,
    Monitored(Option<(PathBuf, crate::AgentEnvConfig)>),
}

fn account_source(backend: Backend) -> &'static watch::Sender<AccountSource> {
    static SOURCES: OnceLock<[watch::Sender<AccountSource>; 4]> = OnceLock::new();
    &SOURCES.get_or_init(|| std::array::from_fn(|_| watch::channel(AccountSource::Standalone).0))
        [backend as usize]
}

pub(crate) struct RunAccount {
    backend: Backend,
    revision: watch::Receiver<AccountSource>,
    matches: bool,
}

impl RunAccount {
    pub(crate) fn new(backend: Backend, binary: &Path, env: &crate::AgentEnvConfig) -> Self {
        let revision = account_source(backend).subscribe();
        let matches = match &*revision.borrow() {
            AccountSource::Standalone => true,
            AccountSource::Monitored(target) => target
                .as_ref()
                .is_some_and(|(path, configured)| path == binary && configured == env),
        };
        Self {
            backend,
            revision,
            matches,
        }
    }

    pub(crate) fn observe(&self, line: &Value) {
        let current = self.revision.borrow();
        if self.matches && !current.has_changed() {
            observe(self.backend, line);
        }
    }
}

/// The CLIs to poll, and where to run them.
#[derive(Clone, PartialEq, Eq)]
pub struct Poll {
    pub claude: Option<(PathBuf, crate::AgentEnvConfig)>,
    pub codex: Option<(PathBuf, crate::AgentEnvConfig)>,
    pub gemini: Option<(PathBuf, crate::AgentEnvConfig)>,
    pub cwd: PathBuf,
    pub every: Duration,
    /// Where the plans the CLIs name are kept from one engine to the
    /// next, if anywhere.
    pub plans: Option<PathBuf>,
}

/// How soon after one poll `refresh_soon` may start another.
const REFRESH_SPACING: Duration = Duration::from_secs(60);

fn wake() -> &'static Arc<Notify> {
    static WAKE: OnceLock<Arc<Notify>> = OnceLock::new();
    WAKE.get_or_init(|| Arc::new(Notify::new()))
}

/// The daemon's polling configuration. Publishing the account change here
/// also binds runs launched immediately after a Settings update.
pub struct UsagePoller(watch::Sender<Poll>);

impl UsagePoller {
    pub fn refresh(&self) {
        self.0.send_modify(|_| {});
    }

    pub fn reconfigure(&self, next: Poll) {
        self.0.send_if_modified(|current| {
            if *current == next {
                return false;
            }
            next.publish_sources();
            *current = next;
            true
        });
    }
}

/// Poll every CLI in `poll` now and then every `poll.every`, until the
/// runtime ends. Must be called on a tokio runtime.
pub fn keep_fresh(poll: Poll) -> UsagePoller {
    if let Some(path) = &poll.plans {
        load_plans(path);
    }
    poll.publish_sources();
    let (configure, mut settings) = watch::channel(poll);
    tokio::spawn(async move {
        loop {
            let poll = settings.borrow_and_update().clone();
            let started = Instant::now();
            let revision = settings.clone();
            tokio::select! {
                biased;
                changed = settings.changed() => {
                    if changed.is_err() { return; }
                    continue;
                }
                _ = poll.read_accounts(&revision) => {}
            }
            loop {
                tokio::select! {
                    changed = settings.changed() => {
                        if changed.is_err() { return; }
                        break;
                    }
                    _ = tokio::time::sleep_until((started + poll.every).into()) => break,
                    _ = wake().notified() => {
                        if started.elapsed() >= REFRESH_SPACING { break; }
                    }
                }
            }
        }
    });
    UsagePoller(configure)
}

impl Poll {
    fn publish_sources(&self) {
        for (backend, target) in [
            (Backend::ClaudeCode, &self.claude),
            (Backend::Codex, &self.codex),
            (Backend::Gemini, &self.gemini),
        ] {
            let next = AccountSource::Monitored(target.clone());
            account_source(backend).send_if_modified(|source| {
                if *source == next {
                    return false;
                }
                if *source != AccountSource::Standalone {
                    board().send_if_modified(|board| {
                        let mut plans = plans().lock().unwrap_or_else(|p| p.into_inner());
                        if plans.slot(backend).take().is_some() {
                            if let Some(path) = plans_file().get() {
                                save_plans(path, &plans);
                            }
                        }
                        std::mem::take(board.account_mut(backend)) != Account::default()
                    });
                }
                *source = next;
                true
            });
        }
    }

    async fn read_accounts(&self, revision: &watch::Receiver<Poll>) {
        tokio::join!(
            self.read(Backend::ClaudeCode, &self.claude, revision),
            self.read(Backend::Codex, &self.codex, revision),
            self.read(Backend::Gemini, &self.gemini, revision),
        );
    }

    async fn read(
        &self,
        backend: Backend,
        target: &Option<(PathBuf, crate::AgentEnvConfig)>,
        revision: &watch::Receiver<Poll>,
    ) {
        let Some((binary, config)) = target else {
            return;
        };
        let result = match config.resolve_async().await {
            Err(error) => Err(error),
            Ok(env) => match backend {
                Backend::ClaudeCode => read_claude_with_env(binary, &self.cwd, &env).await,
                Backend::Codex => read_codex_with_env(binary, &self.cwd, &env).await,
                Backend::Gemini => read_gemini_with_env(binary, &self.cwd, &env).await,
                Backend::OpenCode => return,
            },
        };
        // A config change can race the final process read on another runtime
        // worker. Hold this watch version through publication so an earlier
        // account cannot land a result after the settings change, even on ABA.
        let current = revision.borrow();
        if !current.has_changed() {
            report(backend, result);
        }
    }
}

/// Poll again now, unless a poll started in the last minute.
pub fn refresh_soon() {
    wake().notify_one();
}

fn report(backend: Backend, read: Result<Usage, String>) {
    match read {
        Ok(usage) => record(backend, usage, true),
        Err(error) => {
            tracing::warn!(backend = backend.name(), %error, "could not read plan usage");
            record_error(backend, error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE_EVENT: &str = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","resetsAt":1790553600,"rateLimitType":"seven_day","utilization":0.95,"isUsingOverage":false,"surpassedThreshold":0.75,"unifiedWindows":{"five_hour":{"utilization":0.02,"resetsAt":1790546400},"seven_day":{"utilization":0.95,"resetsAt":1790553600}}},"uuid":"7ba9cd85","session_id":"c5e62aac"}"#;

    const CLAUDE_REPORT: &str = r#"{"type":"assistant","usage_report":{"rate_limits":{"limits":[{"kind":"session","group":"session","percent":3,"resets_at":"2026-09-27T22:00:00.081948+00:00","scope":null,"severity":"normal","is_active":false},{"kind":"weekly_all","group":"weekly","percent":95,"resets_at":"2026-09-28T00:00:00.081970+00:00","scope":null,"severity":"critical","is_active":true},{"kind":"weekly_scoped","group":"weekly","percent":16,"resets_at":"2026-09-28T00:00:00.082141+00:00","scope":{"model":{"display_name":"Fable"},"surface":null},"severity":"normal","is_active":false}],"extra_usage":{"is_enabled":false}}}}"#;

    const CODEX_READ: &str = r#"{"ordinaryUsageAllowed":false,"rateLimits":{"limitId":"codex","primary":{"usedPercent":100,"windowDurationMins":10080,"resetsAt":1791046709},"secondary":null,"planType":"pro","rateLimitReachedType":"rate_limit_reached"},"rateLimitsByLimitId":{"codex":{"limitId":"codex","primary":{"usedPercent":100,"windowDurationMins":10080,"resetsAt":1791046709},"secondary":null,"planType":"pro","rateLimitReachedType":"rate_limit_reached"}},"rateLimitResetCredits":{"availableCount":1,"credits":[]}}"#;

    const GEMINI_REPORT: &str = r#"{"conversation_id":"","status":"SUCCESS","num_turns":0,"command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.8417,"reset_time":"2026-11-24T23:28:19Z"},{"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.9662,"reset_time":"2026-11-21T04:35:23Z"}]},{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.5,"reset_time":"2026-11-28T01:53:42Z"},{"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.25,"reset_time":"2026-11-21T06:53:42Z"}]}]}}}"#;

    fn v(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    fn keys(usage: &Usage) -> Vec<(&str, &str, f64)> {
        usage
            .windows
            .iter()
            .map(|w| (w.key.as_str(), w.label.as_str(), w.used_percent.round()))
            .collect()
    }

    #[test]
    fn a_claude_event_names_its_unified_windows() {
        let usage = from_claude_event(&v(CLAUDE_EVENT)).unwrap();
        assert_eq!(
            keys(&usage),
            [("session", "5-hour", 2.0), ("weekly", "Weekly", 95.0)]
        );
        assert_eq!(
            usage.windows[0].resets_at,
            Some(Timestamp::from_second(1790546400).unwrap())
        );
        assert!(!usage.limited);
        assert!(from_claude_event(&v(r#"{"type":"assistant"}"#)).is_none());
    }

    #[test]
    fn a_rejected_claude_event_is_limited_and_an_old_one_names_one_window() {
        let usage = from_claude_event(&v(
            r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"five_hour","utilization":1.0,"resetsAt":1790546400,"isUsingOverage":true}}"#,
        ))
        .unwrap();
        assert_eq!(keys(&usage), [("session", "5-hour", 100.0)]);
        assert!(usage.limited);
        assert!(usage.overage);
    }

    #[test]
    fn claudes_usage_report_has_the_models_own_window() {
        let usage = from_claude_report(&v(CLAUDE_REPORT)).unwrap();
        assert_eq!(
            keys(&usage),
            [
                ("session", "5-hour", 3.0),
                ("weekly", "Weekly", 95.0),
                ("weekly:Fable", "Weekly · Fable", 16.0),
            ]
        );
        assert_eq!(
            usage.windows[1].resets_at.unwrap().as_second(),
            "2026-09-28T00:00:00Z"
                .parse::<Timestamp>()
                .unwrap()
                .as_second()
        );
    }

    #[test]
    fn codexs_read_has_the_plan_the_limit_and_the_free_resets() {
        let usage = from_codex_read(&v(CODEX_READ)).unwrap();
        assert_eq!(keys(&usage), [("weekly", "Weekly", 100.0)]);
        assert_eq!(usage.plan.as_deref(), Some("Pro"));
        assert!(usage.limited);
        assert_eq!(usage.free_resets, Some(1));
    }

    #[test]
    fn another_models_codex_limit_is_not_the_accounts() {
        let spark = v(
            r#"{"limitId":"codex_bengalfox","primary":{"usedPercent":0,"windowDurationMins":300,"resetsAt":1788956614}}"#,
        );
        assert!(from_codex_snapshot(&spark).is_none());
        let both = v(
            r#"{"limitId":"codex","primary":{"usedPercent":40,"windowDurationMins":300},"secondary":{"usedPercent":12.5,"windowDurationMins":10080},"rateLimitReachedType":null}"#,
        );
        let usage = from_codex_snapshot(&both).unwrap();
        assert_eq!(
            keys(&usage),
            [("session", "5-hour", 40.0), ("weekly", "Weekly", 13.0)]
        );
        assert!(!usage.limited);
    }

    #[test]
    fn a_runs_event_updates_its_windows_and_keeps_the_rest() {
        let report = from_claude_report(&v(CLAUDE_REPORT)).unwrap();
        let event = from_claude_event(&v(CLAUDE_EVENT)).unwrap();
        let merged = merge(report, event);
        assert_eq!(
            keys(&merged),
            [
                ("session", "5-hour", 2.0),
                ("weekly", "Weekly", 95.0),
                ("weekly:Fable", "Weekly · Fable", 16.0),
            ]
        );
        let codex = from_codex_read(&v(CODEX_READ)).unwrap();
        let update = from_codex_snapshot(&v(
            r#"{"limitId":"codex","primary":{"usedPercent":100,"windowDurationMins":10080},"planType":null,"rateLimitReachedType":"rate_limit_reached"}"#,
        ))
        .unwrap();
        let merged = merge(codex, update);
        assert_eq!(
            merged.plan.as_deref(),
            Some("Pro"),
            "a sparse update keeps the plan"
        );
        assert_eq!(merged.free_resets, Some(1));
    }

    #[test]
    fn codexs_plans_are_named_as_the_screen_says_them() {
        let plan = |raw: &str| codex_plan(raw);
        assert_eq!(plan("promax").as_deref(), Some("Pro Max"));
        assert_eq!(plan("prolite").as_deref(), Some("Pro Lite"));
        assert_eq!(plan("pro").as_deref(), Some("Pro"));
        assert_eq!(plan("edu_plus").as_deref(), Some("Edu Plus"));
        assert_eq!(
            plan("self_serve_business_usage_based").as_deref(),
            Some("Business")
        );
        assert_eq!(plan("ent26").as_deref(), Some("Enterprise"));
        assert_eq!(plan("unknown"), None);
        let snapshot = from_codex_snapshot(&v(
            r#"{"limitId":"codex","primary":{"usedPercent":53,"windowDurationMins":10080},"planType":"promax"}"#,
        ))
        .unwrap();
        assert_eq!(snapshot.plan.as_deref(), Some("Pro Max"));
    }

    #[test]
    fn claudes_plan_is_its_tier_or_its_subscription() {
        let max = v(
            r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max","planTier":"max_20x"}"#,
        );
        assert_eq!(from_claude_auth(&max).as_deref(), Some("Max 20x"));
        let pro = v(r#"{"loggedIn":true,"subscriptionType":"pro","planTier":null}"#);
        assert_eq!(from_claude_auth(&pro).as_deref(), Some("Pro"));
        // A tier that is not the subscription's says less than it does.
        let odd = v(r#"{"loggedIn":true,"subscriptionType":"team","planTier":"default"}"#);
        assert_eq!(from_claude_auth(&odd).as_deref(), Some("Team"));
        let api_key = v(r#"{"loggedIn":true,"authMethod":"api_key","subscriptionType":null}"#);
        assert_eq!(from_claude_auth(&api_key), None);
        let out = v(r#"{"loggedIn":false,"subscriptionType":"max"}"#);
        assert_eq!(from_claude_auth(&out), None);
    }

    #[test]
    fn geminis_plan_comes_with_a_session() {
        let started = v(
            r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s","_meta":{"antigravity":{"tier":{"name":"Google AI Ultra","id":"g1-ultra-tier","upgradeUri":""}}}}}"#,
        );
        assert_eq!(gemini_plan(&started).as_deref(), Some("Google AI Ultra"));
        assert_eq!(
            gemini_plan(&v(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s"}}"#)),
            None
        );
        assert_eq!(
            gemini_plan(&v(r#"{"result":{"_meta":{"antigravity":{"tier":true}}}}"#)),
            None
        );
    }

    /// OpenCode's slot, which no CLI fills, so the board and the plans
    /// other tests share are not touched.
    #[test]
    fn a_report_that_names_no_plan_keeps_the_last_one_named() {
        let backend = Backend::OpenCode;
        let report = |plan: Option<&str>| Usage {
            plan: plan.map(str::to_string),
            windows: vec![],
            limited: false,
            overage: false,
            free_resets: None,
            observed_at: Timestamp::now(),
        };
        let plan = || {
            subscribe()
                .borrow()
                .account(backend)
                .usage
                .as_ref()
                .and_then(|u| u.plan.clone())
        };
        // Named before any limits are: kept for them.
        record_plan(backend, "First".into());
        assert!(subscribe().borrow().account(backend).usage.is_none());
        record(backend, report(None), true);
        assert_eq!(plan().as_deref(), Some("First"));
        record(backend, report(Some("Second")), true);
        assert_eq!(plan().as_deref(), Some("Second"));
        record(backend, report(None), false);
        assert_eq!(plan().as_deref(), Some("Second"));
        record_plan(backend, "Third".into());
        assert_eq!(plan().as_deref(), Some("Third"));
    }

    #[test]
    fn plans_are_kept_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-plans.json");
        assert_eq!(read_plans(&path), Plans::default());
        let plans = Plans {
            gemini: Some("Google AI Ultra".into()),
            ..Plans::default()
        };
        save_plans(&path, &plans);
        assert_eq!(read_plans(&path), plans);
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(read_plans(&path), Plans::default());
    }

    #[test]
    fn geminis_usage_report_takes_only_the_gemini_group() {
        let usage = from_gemini_report(&v(GEMINI_REPORT)).unwrap();
        assert_eq!(
            keys(&usage),
            [("session", "5-hour", 3.0), ("weekly", "Weekly", 16.0)]
        );
        assert_eq!(
            usage.windows[0].resets_at.unwrap().as_second(),
            "2026-11-21T04:35:23Z"
                .parse::<Timestamp>()
                .unwrap()
                .as_second()
        );
        assert_eq!(
            usage.windows[1].resets_at.unwrap().as_second(),
            "2026-11-24T23:28:19Z"
                .parse::<Timestamp>()
                .unwrap()
                .as_second()
        );
        assert!(!usage.limited);

        let exhausted = from_gemini_report(&v(
            r#"{"command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-5h","window":"5h","remaining_fraction":0.0}]}]}}}"#,
        ))
        .unwrap();
        assert_eq!(keys(&exhausted), [("session", "5-hour", 100.0)]);
        assert!(exhausted.limited);

        let third_party_only = v(
            r#"{"command":{"name":"usage","data":{"groups":[{"name":"Claude and GPT models","buckets":[{"id":"3p-5h","window":"5h","remaining_fraction":0.5}]}]}}}"#,
        );
        assert!(from_gemini_report(&third_party_only).is_none());
        assert!(from_gemini_report(&v(r#"{"command":{"name":"credits","data":{}}}"#)).is_none());

        // Antigravity reports the Unix epoch when a bucket has not been used yet.
        let untouched = from_gemini_report(&v(
            r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-5h","window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}]}]}}}"#,
        ))
        .unwrap();
        assert_eq!(keys(&untouched), [("session", "5-hour", 0.0)]);
        assert_eq!(untouched.windows[0].resets_at, None);

        let failed_status = v(
            r#"{"status":"ERROR","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-5h","window":"5h","remaining_fraction":0.5}]}]}}}"#,
        );
        assert!(from_gemini_report(&failed_status).is_none());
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
            format!("#!/bin/sh\nif [ -n \"$PERCH_FAKE_PROBE\" ]; then exit 0; fi\n{body}\n"),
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
    async fn read_gemini_runs_agy_usage_json_and_handles_output_and_errors() {
        let dir = tempfile::tempdir().unwrap();

        let good = fake_binary(
            dir.path(),
            "agy-good",
            &format!(
                r#"if [ "$#" -ne 2 ] || [ "$1" != "usage" ] || [ "$2" != "--json" ]; then
    echo "wrong args: $*" >&2
    exit 9
fi
cat <<'EOF'
{GEMINI_REPORT}
EOF"#
            ),
        );
        let usage = read_gemini(&good, dir.path()).await.unwrap();
        assert_eq!(
            keys(&usage),
            [("session", "5-hour", 3.0), ("weekly", "Weekly", 16.0)]
        );

        let pretty = serde_json::to_string_pretty(&v(GEMINI_REPORT)).unwrap();
        let pretty_bin = fake_binary(
            dir.path(),
            "agy-pretty",
            &format!("cat <<'EOF'\n{pretty}\nEOF"),
        );
        let usage = read_gemini(&pretty_bin, dir.path()).await.unwrap();
        assert_eq!(
            keys(&usage),
            [("session", "5-hour", 3.0), ("weekly", "Weekly", 16.0)]
        );

        let noisy = fake_binary(
            dir.path(),
            "agy-noisy",
            &format!("echo 'Checking quota...'\ncat <<'EOF'\n{GEMINI_REPORT}\nEOF"),
        );
        let usage = read_gemini(&noisy, dir.path()).await.unwrap();
        assert_eq!(
            keys(&usage),
            [("session", "5-hour", 3.0), ("weekly", "Weekly", 16.0)]
        );

        let env_bin = fake_binary(
            dir.path(),
            "agy-env",
            &format!(
                r#"if [ "$PERCH_TEST_USAGE_ENV" != "present" ]; then
    echo "Error: missing env" >&2
    exit 1
fi
cat <<'EOF'
{GEMINI_REPORT}
EOF"#
            ),
        );
        let mut env_cfg = crate::AgentEnvConfig::default();
        env_cfg
            .env
            .insert("PERCH_TEST_USAGE_ENV".into(), "present".into());
        let env = env_cfg.resolve_async().await.unwrap();
        let usage = read_gemini_with_env(&env_bin, dir.path(), &env)
            .await
            .unwrap();
        assert_eq!(
            keys(&usage),
            [("session", "5-hour", 3.0), ("weekly", "Weekly", 16.0)]
        );

        let signed_out = fake_binary(
            dir.path(),
            "agy-signed-out",
            r#"echo 'Error: Please sign in to view account usage.' >&2
echo 'Extra help line' >&2
exit 1"#,
        );
        let err = read_gemini(&signed_out, dir.path()).await.unwrap_err();
        assert_eq!(
            err,
            "agy usage --json failed: Please sign in to view account usage."
        );

        let plain_fail = fake_binary(
            dir.path(),
            "agy-plain-fail",
            "echo 'unknown command usage' >&2\nexit 2",
        );
        let err = read_gemini(&plain_fail, dir.path()).await.unwrap_err();
        assert_eq!(err, "agy usage --json failed: unknown command usage");

        let silent_fail = fake_binary(dir.path(), "agy-silent-fail", "exit 2");
        let err = read_gemini(&silent_fail, dir.path()).await.unwrap_err();
        assert!(err.starts_with("agy usage --json failed with "), "{err}");

        let empty = fake_binary(dir.path(), "agy-empty", "");
        let err = read_gemini(&empty, dir.path()).await.unwrap_err();
        assert_eq!(err, "Gemini reported no plan usage");

        let noisy_other_json = fake_binary(
            dir.path(),
            "agy-noisy-other",
            r#"echo 'Checking quota...'
echo '{"command":{"name":"credits","data":{}}}'"#,
        );
        let err = read_gemini(&noisy_other_json, dir.path())
            .await
            .unwrap_err();
        assert_eq!(err, "Gemini reported no plan usage");

        let garbage = fake_binary(dir.path(), "agy-garbage", "echo 'not json'");
        let err = read_gemini(&garbage, dir.path()).await.unwrap_err();
        assert!(
            err.starts_with("could not parse agy usage --json output: "),
            "{err}"
        );
    }
}
