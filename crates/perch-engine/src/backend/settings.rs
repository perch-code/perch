//! Engine settings as edited from the Settings page. Each turn applies config
//! and credential changes together, reloads the engine and publishes a redacted
//! snapshot. External edits use the same reload path.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use perch_core::{AgentConfig, ClientConfig, Config, LoadedConfig};
use perch_git::cmd::Git;

use super::{
    cli_hosts, detect_review_capabilities, hold_untrusted_servers, scan_roots,
    start_held_servers_everywhere, Ctx, Event,
};

/// What the app checks in a config as it is read, beyond what the engine
/// knows: the keys `[keybindings]` names are the window's. What it finds
/// goes in the warnings and is said as the file's others are.
/// Given to [`spawn`](super::spawn), so no way of starting the engine
/// can leave it out.
pub type CheckConfig = fn(&Config, &mut Vec<String>);

/// config.toml as the Settings page shows it, sent at startup, after every
/// write and after an edit made outside Perch.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SettingsFile {
    pub path: PathBuf,
    /// Redacted file settings as written: the agents' binaries as typed, not
    /// as discovery found them. Each `[[repo]]` carries the identity its
    /// root resolved to, which is how a setting names it. `None` when the
    /// file doesn't parse.
    pub config: Option<Arc<ClientConfig>>,
    /// Why the file can't be read or doesn't parse. Perch goes on with the
    /// settings it read last.
    pub error: Option<String>,
    /// The keys the file sets, in dotted form, such as `display.zoom` or
    /// `repo.owner/name.work.trust`: the ones a reset can take out.
    pub present: BTreeSet<String>,
    /// Everything loading the file had to say.
    pub warnings: Vec<String>,
    /// Why each `[[knowledge]]` directory that runs are not given isn't,
    /// by its `dir`: missing, a symlink or an agent's instructions file in
    /// it, or too many files to check. Checked on the engine's machine.
    #[serde(default)]
    pub knowledge_problems: BTreeMap<PathBuf, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub editable_providers: perch_core::config_edit::EditableProviders,
    /// Self-managed accounts available in the engine host's CLI configs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detected_cli_hosts: Vec<super::DetectedCliHost>,
    /// The client synthesized `config` from local UI settings before a
    /// readable engine config arrived. It contains no engine routing state.
    #[serde(skip)]
    pub client_overlay_only: bool,
}

impl SettingsFile {
    pub fn engine_config(&self) -> Option<&ClientConfig> {
        self.config.as_deref().filter(|_| !self.client_overlay_only)
    }

    pub(super) fn read(path: &Path, text: &str, config: &Config, warnings: &[String]) -> Self {
        SettingsFile {
            path: path.to_path_buf(),
            present: perch_core::present_keys(text, &config.repo),
            warnings: warnings.to_vec(),
            config: Some(Arc::new(config.to_client_config())),
            error: None,
            knowledge_problems: BTreeMap::new(),
            detected_cli_hosts: cli_hosts::discover(config, &cli_hosts::paths()),
            client_overlay_only: false,
            editable_providers: perch_core::config_edit::editable_providers(text),
        }
    }

    pub(super) fn broken(path: &Path, error: String) -> Self {
        SettingsFile {
            path: path.to_path_buf(),
            config: None,
            error: Some(error),
            present: BTreeSet::new(),
            warnings: Vec::new(),
            knowledge_problems: BTreeMap::new(),
            client_overlay_only: false,
            editable_providers: Default::default(),
            detected_cli_hosts: Vec::new(),
        }
    }
}

/// Poll interval for engine settings, credentials and CLI account files.
pub(super) const CONFIG_CHECK: Duration = Duration::from_secs(2);

/// When the file last changed, as far as a cheap look can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
}

fn stamp(meta: std::fs::Metadata) -> Stamp {
    Stamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Stamps {
    config: Option<Stamp>,
    credentials: Option<Stamp>,
    cli: [Option<Stamp>; 2],
}

pub(super) fn stamps(path: &Path) -> Stamps {
    stamps_with_cli(path, &cli_hosts::paths())
}

fn stamps_with_cli(path: &Path, cli_paths: &[Option<PathBuf>; 2]) -> Stamps {
    Stamps {
        cli: cli_paths
            .each_ref()
            .map(|path| path.as_ref()?.metadata().ok().map(stamp)),
        config: std::fs::metadata(path).ok().map(stamp),
        credentials: std::fs::symlink_metadata(perch_core::config::credentials_path(path))
            .ok()
            .map(stamp),
    }
}

/// The file's text, empty when there is no file, and the config it loads
/// as with its warnings, or why it can't be read or loaded.
pub(super) fn read_with(
    path: &Path,
    rules: &dyn perch_core::ForgeValidationRules,
) -> Result<(String, LoadedConfig), String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("can't read {}: {e}", path.display())),
    };
    let loaded = Config::parse_text_with_credentials(&text, path, rules)?;
    for provider in loaded.config.forge.providers.values() {
        if let Some(token) = &provider.connection.auth.saved_token {
            perch_http::remember_auth_secret(token.expose()).map_err(|err| err.to_string())?;
        }
    }
    Ok((text, loaded))
}

#[cfg(test)]
pub(super) fn read(path: &Path) -> Result<(String, LoadedConfig), String> {
    read_with(path, &perch_core::BuiltinForgeValidationRules)
}

/// What the backend keeps of config.toml between reads.
pub(super) struct Held {
    /// Taken for each take-up and each write, so a write and the poll that
    /// notices it never interleave.
    turn: tokio::sync::Mutex<()>,
    /// The file as it was when last read. A take-up records it, so the
    /// poll doesn't take up Perch's own write a second time.
    stamp: std::sync::Mutex<Stamps>,
    /// `[agent]` as the file had it when last read, before discovery
    /// turned names into paths and asked the CLIs for their models. A
    /// change to a binary or a model list here is what runs discovery
    /// again.
    file_agent: std::sync::RwLock<AgentConfig>,
    /// The warnings the last read gave, so a take-up shows only new ones.
    warnings: std::sync::Mutex<HashSet<String>>,
    /// The last redacted Settings sent, sent again when a write is refused.
    last: std::sync::Mutex<Option<SettingsFile>>,
    /// The last unredacted pre-discovery file config, so secret-only edits
    /// are detected rather than treated as unchanged explicit touches.
    last_file_config: std::sync::Mutex<Option<Config>>,
    /// Counts the discoveries started, so a slow one doesn't land over one
    /// started after it.
    discovery: AtomicU64,
    pub(super) usage: std::sync::OnceLock<perch_agent::usage::UsagePoller>,
    /// Wake the command loop when an account or the polling interval changes.
    poll_schedule: tokio::sync::Notify,
    /// The app's check of each read, as startup ran it.
    check: CheckConfig,
}

impl Default for Held {
    fn default() -> Self {
        Held::new(
            Stamps::default(),
            AgentConfig::default(),
            &[],
            None,
            None,
            |_, _| {},
        )
    }
}

impl Held {
    /// What startup read: the file's stamp from before the read, its
    /// `[agent]`, the warnings already shown, the Settings sent, and the
    /// unredacted pre-discovery file config; and the app's check.
    pub(super) fn new(
        stamp: Stamps,
        file_agent: AgentConfig,
        warnings: &[String],
        sent: Option<SettingsFile>,
        file_config: Option<Config>,
        check: CheckConfig,
    ) -> Self {
        Held {
            turn: tokio::sync::Mutex::new(()),
            stamp: std::sync::Mutex::new(stamp),
            file_agent: std::sync::RwLock::new(file_agent),
            warnings: std::sync::Mutex::new(warnings.iter().cloned().collect()),
            last: std::sync::Mutex::new(sent),
            last_file_config: std::sync::Mutex::new(file_config),
            discovery: AtomicU64::new(0),
            usage: Default::default(),
            poll_schedule: tokio::sync::Notify::new(),
            check,
        }
    }

    /// Ready when the current account schedules need a new deadline.
    pub(super) fn poll_schedule_changed(&self) -> tokio::sync::futures::Notified<'_> {
        self.poll_schedule.notified()
    }

    fn refresh_usage(&self, config: &Config, data_root: &Path) {
        if let Some(usage) = self.usage.get() {
            usage.reconfigure(super::usage_poll(config, data_root));
        }
    }

    fn stamp(&self) -> Stamps {
        *self
            .stamp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set_stamp(&self, stamp: Stamps) {
        *self
            .stamp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = stamp;
    }

    fn file_agent(&self) -> AgentConfig {
        self.file_agent
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replace the source settings, retaining the binary names the last discovery used.
    fn swap_file_agent(&self, agent: &AgentConfig) -> AgentConfig {
        let mut held = self
            .file_agent
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::replace(&mut *held, agent.clone())
    }

    /// The warnings in `all` the last read didn't give. They become the
    /// ones seen, so a warning fixed and then made again is shown again.
    fn new_warnings(&self, all: &[String]) -> Vec<String> {
        let mut seen = self
            .warnings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fresh = all.iter().filter(|w| !seen.contains(*w)).cloned().collect();
        *seen = all.iter().cloned().collect();
        fresh
    }

    /// Held while the Settings go, so a client's resync never sends an
    /// older file after this one.
    fn send(&self, ctx: &Ctx, mut file: SettingsFile) {
        let mut last = self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Until the sources are checked again, what was found last stands.
        if let Some(previous) = last.as_ref() {
            file.knowledge_problems = previous.knowledge_problems.clone();
        }
        *last = Some(file.clone());
        let _ = ctx.events.send(Event::Settings(Box::new(file)));
    }

    /// Put the knowledge sources' problems on the Settings last sent, and
    /// send them again when that changes what they say.
    pub(super) fn set_knowledge_problems(&self, ctx: &Ctx, problems: BTreeMap<PathBuf, String>) {
        let mut last = self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(file) = last.as_mut() else {
            return;
        };
        if file.knowledge_problems != problems {
            file.knowledge_problems = problems;
            let _ = ctx.events.send(Event::Settings(Box::new(file.clone())));
        }
    }

    /// Run `send` with the Settings last sent, for a client that asks for
    /// them again, and no write's Settings sent meanwhile.
    pub(super) fn with_last<T>(&self, send: impl FnOnce(Option<SettingsFile>) -> T) -> T {
        let last = self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        send(last.clone())
    }

    fn send_again(&self, ctx: &Ctx) {
        let last = self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(file) = last {
            let _ = ctx.events.send(Event::Settings(Box::new(file)));
        }
    }
}

/// Whether discovery has to run again between two of the file's `[agent]`
/// tables: a binary or a model list changed. The model, effort, run
/// limit and sandbox are patched onto what discovery found instead.
fn needs_discovery(before: &AgentConfig, after: &AgentConfig) -> bool {
    let env_changed = perch_agent::Backend::ALL.into_iter().any(|backend| {
        crate::providers::agent_env_with_scrub(before, backend, &[])
            != crate::providers::agent_env_with_scrub(after, backend, &[])
    });
    env_changed
        || before.binary != after.binary
        || before.models != after.models
        || before.codex.binary != after.codex.binary
        || before.codex.models != after.codex.models
        || before.gemini.binary != after.gemini.binary
        || before.gemini.models != after.gemini.models
        || before.opencode.binary != after.opencode.binary
        || before.opencode.models != after.opencode.models
}

/// What discovery found, with the file's own model, per-agent effort, run
/// limits and sandbox switches.
fn patched(discovered: &AgentConfig, file: &AgentConfig, previous: &AgentConfig) -> AgentConfig {
    let mut agent = file.clone();
    // Discovery may have resolved a command name to an absolute path. Keep
    // that result only as long as the file still requests the same binary.
    // A replacement may have different credentials, models and capabilities.
    if file.binary == previous.binary {
        agent.binary.clone_from(&discovered.binary);
        agent.binary_version.clone_from(&discovered.binary_version);
        agent.models.clone_from(&discovered.models);
    } else {
        agent.binary_version = None;
        agent.models.clear();
    }
    if file.codex.binary == previous.codex.binary {
        agent.codex.binary.clone_from(&discovered.codex.binary);
        agent
            .codex
            .binary_version
            .clone_from(&discovered.codex.binary_version);
        agent.codex.models.clone_from(&discovered.codex.models);
        agent.codex.efforts.clone_from(&discovered.codex.efforts);
    } else {
        agent.codex.binary_version = None;
        agent.codex.models.clear();
        agent.codex.efforts.clear();
    }
    if file.gemini.binary == previous.gemini.binary {
        agent.gemini.binary.clone_from(&discovered.gemini.binary);
        agent
            .gemini
            .binary_version
            .clone_from(&discovered.gemini.binary_version);
        agent.gemini.models.clone_from(&discovered.gemini.models);
        agent.gemini.efforts.clone_from(&discovered.gemini.efforts);
    } else {
        agent.gemini.binary_version = None;
        agent.gemini.models.clear();
        agent.gemini.efforts.clear();
    }
    if file.opencode.binary == previous.opencode.binary {
        agent
            .opencode
            .binary
            .clone_from(&discovered.opencode.binary);
        agent
            .opencode
            .binary_version
            .clone_from(&discovered.opencode.binary_version);
        agent
            .opencode
            .models
            .clone_from(&discovered.opencode.models);
    } else {
        agent.opencode.binary_version = None;
        agent.opencode.models.clear();
    }
    crate::ask::settle_model(&mut agent);
    agent
}

pub(super) fn write_in_background(
    ctx: Ctx,
    changes: Vec<perch_core::Setting>,
    request: Option<u64>,
) {
    ctx.clear_notice();
    tokio::spawn(async move {
        let Some(path) = perch_core::config::config_path() else {
            ctx.notice("There is no place for config.toml");
            return;
        };
        if write(&ctx, &path, changes).await {
            if let Some(request) = request {
                let _ = ctx.events.send(Event::SettingsWritten(request));
            }
        }
    });
}

/// Make `changes` to the file at `path` and take the result up. A refused
/// write is said, and the page is sent the file as it was, so a control
/// that showed the new value goes back.
pub(super) async fn write(ctx: &Ctx, path: &Path, changes: Vec<perch_core::Setting>) -> bool {
    let _turn = ctx.settings.turn.lock().await;
    let known = ctx.config().repo.clone();
    let written = perch_core::write_settings(path, &changes, &known);
    match written {
        Ok(_) => take_up_locked(ctx, path).await.is_ok(),
        Err(message) => {
            ctx.notice(message);
            ctx.settings.send_again(ctx);
            false
        }
    }
}

/// Reload changes to either file, including credential deletion. Ignore a
/// missing config alone while an editor replaces it.
#[cfg(test)]
pub(super) async fn look_again(ctx: &Ctx, path: &Path) -> bool {
    poll_files(ctx, path, &cli_hosts::paths()).await
}

async fn poll_files(ctx: &Ctx, path: &Path, cli_paths: &[Option<PathBuf>; 2]) -> bool {
    let held = &ctx.settings;
    let _turn = held.turn.lock().await;
    let now = stamps_with_cli(path, cli_paths);
    let last = held.stamp();
    if now.credentials != last.credentials || (now.config.is_some() && now.config != last.config) {
        let _ = take_up_locked(ctx, path).await;
        return true;
    }
    if now.cli == last.cli {
        return false;
    }

    // A CLI login can create the first host even before Perch has a config.
    // Keep the running clients and probes, and publish only a changed suggestion list.
    held.set_stamp(Stamps {
        cli: now.cli,
        ..last
    });
    let Some(mut file) = held
        .with_last(|file| file)
        .filter(|file| file.config.is_some())
    else {
        return false;
    };
    let hosts = cli_hosts::discover(&ctx.config(), cli_paths);
    if file.detected_cli_hosts == hosts {
        return false;
    }
    file.detected_cli_hosts = hosts;
    held.send(ctx, file);
    true
}

/// Look at the file every [`CONFIG_CHECK`] for as long as Perch runs.
pub(super) fn watch(ctx: Ctx, path: PathBuf) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(CONFIG_CHECK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick is now, and startup has just read the file.
        tick.tick().await;
        let cli_paths = cli_hosts::paths();
        loop {
            tick.tick().await;
            poll_files(&ctx, &path, &cli_paths).await;
        }
    });
}

/// Read the whole file again and put it in place of the running config.
///
/// A file that doesn't parse changes nothing: the page is told why, and
/// Perch goes on with what it read last. Otherwise the repositories are
/// resolved as at startup and the new config swapped in whole, except for
/// what discovery found about the agents: their paths, versions and
/// catalog models stay while the file's binaries and model lists stay the
/// same, and discovery runs again when they don't. Every window then hears
/// the new repositories, approvals, defaults, hosts and agents, and a
/// warning not seen before goes up as a notice. A root added, moved or
/// given another base is scanned straight away rather than at the next
/// poll.
///
/// Returns the running config the file now gives and all collected warnings.
pub(super) async fn take_up_whole_config(ctx: &Ctx, path: &Path) -> Result<LoadedConfig, String> {
    let _turn = ctx.settings.turn.lock().await;
    take_up_locked(ctx, path).await
}

/// The caller holds the settings turn across the disk writes, read and publication.
async fn take_up_locked(ctx: &Ctx, path: &Path) -> Result<LoadedConfig, String> {
    let held = &ctx.settings;
    // Before the read, so an edit landing during it is looked at again.
    held.set_stamp(stamps(path));
    let (text, mut loaded) = match read_with(path, ctx.drivers.as_ref()) {
        Ok(read) => read,
        Err(error) => {
            held.send(ctx, SettingsFile::broken(path, error.clone()));
            return Err(error);
        }
    };
    crate::repos::resolve(
        &mut loaded.config,
        &mut loaded.warnings,
        &Git::new(None),
        ctx.drivers.as_ref(),
    )
    .await;
    (held.check)(&loaded.config, &mut loaded.warnings);
    let file = loaded.config;
    let warnings = loaded.warnings;

    let before = ctx.config();
    let previous_agent = held.swap_file_agent(&file.agent);
    let rediscover = needs_discovery(&previous_agent, &file.agent)
        || before.forge_token_env() != file.forge_token_env();
    let mut running = file.clone();
    running.agent = patched(&before.agent, &file.agent, &previous_agent);
    // Compare the unredacted pre-discovery file config, independent of agent
    // binaries and models discovered since launch. A touch reloads externals;
    // changing only a token or `[agent.env]` secret does not look unchanged.
    let explicit_reload = {
        let mut last_file = held
            .last_file_config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let unchanged = last_file
            .as_ref()
            .map(|previous| *previous == file)
            .unwrap_or(*before == running);
        *last_file = Some(file.clone());
        unchanged
    };
    if explicit_reload {
        perch_agent::AgentEnvConfig::clear_command_cache();
        if let Some(usage) = held.usage.get() {
            usage.refresh();
        }
    }
    held.refresh_usage(&running, ctx.preparer.store().root());
    let forges_changed = ctx.take_up_config(running.clone(), explicit_reload);
    if explicit_reload && !forges_changed {
        // TLS and credential-command inputs can change in place.
        ctx.refresh_forges();
    }

    if forges_changed || explicit_reload || running.poll_interval_secs != before.poll_interval_secs
    {
        held.poll_schedule.notify_one();
    }
    let new_limits = super::runs::BackendLimits::from_agent(&running.agent);
    if new_limits != super::runs::BackendLimits::from_agent(&before.agent) {
        ctx.runs.set_limits(new_limits);
    }
    let _ = ctx.events.send(Event::Repos(running.declared_repos()));
    ctx.send_work_approvals();
    let _ = ctx.events.send(Event::WorkDefaults(running.work.clone()));
    let _ = ctx.events.send(Event::GithubHosts(running.github_hosts()));
    if running.agent != before.agent {
        let _ = ctx.events.send(Event::AgentConfig(Box::new(
            running.agent.redacted_for_wire(),
        )));
    }
    for warning in held.new_warnings(&warnings) {
        ctx.notice(warning);
    }
    held.send(ctx, SettingsFile::read(path, &text, &file, &warnings));
    tokio::spawn(super::knowledge::refresh_knowledge_status(ctx.clone()));

    // Servers held for code a repository now trusts may start; ones on
    // show for code a repository no longer trusts go back to asking.
    let untrusted = before.repo.iter().any(|r| {
        r.lsp.trust
            && r.identity()
                .is_some_and(|identity| !running.lsp_trusted(&identity))
    });
    // A root's identity is read off its remotes on the hosts, and its
    // branches with it; a root added, moved or given another base has
    // branches and worktrees no scan has listed yet.
    let rescan = before.github_host != running.github_host
        || before.forge != running.forge
        || scanned(&before) != scanned(&running);
    {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            start_held_servers_everywhere(&ctx).await;
            if untrusted {
                for kind in perch_lsp::ServerKind::ALL {
                    hold_untrusted_servers(&ctx, kind).await;
                }
            }
            if rescan && scan_roots(&ctx).await {
                ctx.send_items();
            }
        });
    }
    if rediscover || explicit_reload {
        discover_again(ctx, file.agent.clone(), file.forge_token_env());
    } else {
        ctx.look_at_host();
    }
    Ok(LoadedConfig {
        config: running,
        warnings,
    })
}

/// What a scan of the roots reads off the config: each repository's
/// identity, root and base.
fn scanned(
    config: &Config,
) -> BTreeSet<(Option<perch_core::RepoKey>, Option<PathBuf>, Option<String>)> {
    config
        .repo
        .iter()
        .map(|r| (r.identity(), r.root_path(), r.base.clone()))
        .collect()
}

/// Find the agents the file now names, as startup does, and put what is
/// found in place unless a newer discovery has started meanwhile. The
/// file's model, effort and run limit are read when it lands, since they
/// may have changed while it ran.
fn discover_again(ctx: &Ctx, mut agent: AgentConfig, hard_scrub: Vec<String>) {
    let generation = ctx.settings.discovery.fetch_add(1, Ordering::SeqCst) + 1;
    let ctx = ctx.clone();
    tokio::spawn(async move {
        for problem in crate::ask::discover_with_scrub(&mut agent, &hard_scrub).await {
            tracing::warn!(%problem, "agent discovery");
        }
        let capabilities = detect_review_capabilities(&agent, &hard_scrub).await;
        let held = ctx.settings.clone();
        let _turn = held.turn.lock().await;
        if held.discovery.load(Ordering::SeqCst) != generation {
            return;
        }
        let file_agent = held.file_agent();
        let agent = patched(&agent, &file_agent, &file_agent);
        tracing::info!(
            claude = %agent.binary,
            codex = ?agent.codex.models,
            gemini = ?agent.gemini.models,
            opencode = ?agent.opencode.models,
            "agents found again"
        );
        if agent.models.is_empty()
            && agent.codex.models.is_empty()
            && agent.gemini.models.is_empty()
            && agent.opencode.models.is_empty()
        {
            ctx.notice(
                "No coding agent found. Install Claude Code, Codex, agy (Gemini) or OpenCode, or set agent.binary in config.toml.",
            );
        }
        ctx.replace_agent(agent.clone());
        held.refresh_usage(&ctx.config(), ctx.preparer.store().root());
        ctx.set_review_capabilities(capabilities);
        let _ = ctx
            .events
            .send(Event::AgentConfig(Box::new(agent.redacted_for_wire())));
        ctx.look_at_host();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn write_settings_applies_routes_and_the_summary_cli_to_running_config() {
        use perch_core::config_edit::{ProviderEdit, ProviderFields, ProviderScope, ProviderValue};
        use perch_core::Setting;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let (ctx, _) = super::super::tests::ctx(dir.path(), "http://127.0.0.1:1", &[]);
        let create = |scope, id: &str, fields| Setting::Provider {
            scope,
            id: id.into(),
            edit: ProviderEdit::Add(fields),
        };
        let text = |v: &str| Some(ProviderValue::Text(v.into()));
        write(
            &ctx,
            &path,
            vec![
                create(
                    ProviderScope::Forge,
                    "lab",
                    ProviderFields::from([
                        ("kind".into(), text("gitlab")),
                        ("host".into(), text("lab.example")),
                        (
                            "owners".into(),
                            Some(ProviderValue::List(vec!["group".into()])),
                        ),
                    ]),
                ),
                Setting::AgentSummaryProvider(Some("codex".into())),
                Setting::AgentSummaryModel(Some("team-model".into())),
                Setting::AgentSummaryEffort(Some("high".into())),
            ],
        )
        .await;
        let cfg = ctx.config();
        let repo = perch_core::RepoKey::new("lab.example", "group/repo").unwrap();
        assert_eq!(cfg.forge_for_repo(&repo).unwrap().id.as_str(), "lab");
        assert_eq!(cfg.agent.summary_provider.as_deref(), Some("codex"));
        assert_eq!(cfg.agent.summary_model.as_deref(), Some("team-model"));
        assert_eq!(cfg.agent.summary_effort.as_deref(), Some("high"));
        let ui = SettingsFile::read(&path, &std::fs::read_to_string(&path).unwrap(), &cfg, &[]);
        assert_eq!(
            ui.editable_providers[&ProviderScope::Forge]["lab"]["owners"][0],
            "group"
        );
    }

    #[tokio::test]
    async fn a_cli_login_updates_only_suggestions_without_a_perch_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let gh = dir.path().join("hosts.yml");
        let paths = [Some(gh.clone()), None];
        let (ctx, events) = super::super::tests::ctx(dir.path(), "http://127.0.0.1:1", &[]);
        let original_config = ctx.config();
        let mut file = SettingsFile::read(&path, "", &original_config, &[]);
        file.detected_cli_hosts.clear();
        file.warnings.push("existing warning".into());
        ctx.settings.send(&ctx, file);
        assert!(matches!(events.try_recv(), Ok(Event::Settings(_))));
        std::fs::write(&gh, "office.example: {user: alice}").unwrap();
        assert!(poll_files(&ctx, &path, &paths).await);
        let Event::Settings(file) = events.try_recv().unwrap() else {
            panic!("expected Settings")
        };
        assert_eq!(file.warnings, ["existing warning"]);
        assert_eq!(file.detected_cli_hosts[0].host, "office.example");
        assert!(events.try_recv().is_err());
        assert!(!poll_files(&ctx, &path, &paths).await);

        // Changing only the ignored token field must not publish a duplicate snapshot.
        std::fs::write(&gh, "office.example: {user: alice, oauth_token: fixture}").unwrap();
        assert!(!poll_files(&ctx, &path, &paths).await);
        assert!(events.try_recv().is_err());
        std::fs::remove_file(&gh).unwrap();
        assert!(poll_files(&ctx, &path, &paths).await);
        assert!(
            matches!(events.try_recv(), Ok(Event::Settings(file)) if file.detected_cli_hosts.is_empty())
        );
        assert!(events.try_recv().is_err());
        assert!(Arc::ptr_eq(&original_config, &ctx.config()));
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn account_and_saved_token_take_effect_together_and_reload_on_rotation_or_deletion() {
        use perch_core::config_edit::{ProviderEdit, ProviderScope, ProviderValue};
        use perch_core::{ForgeId, Setting, WriteOnlyToken};
        use perch_forge::ForgeAuthStatus;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let creds = dir.path().join("credentials.toml");
        let (ctx, events) = super::super::tests::ctx(dir.path(), "http://127.0.0.1:1", &[]);
        let (base, _) = super::super::tests::serve_by_request(|path, headers| {
            if path == "/api/v4/user" {
                for user in ["original", "rotated"] {
                    if headers
                        .iter()
                        .any(|h| h.ends_with(&format!(" {user}-saved-fixture")))
                    {
                        return ("200 OK", format!(r#"{{"id":1,"username":"{user}"}}"#));
                    }
                }
                return ("401 Unauthorized", "{}".into());
            }
            ("200 OK", "{}".into())
        });
        let id = ForgeId::new("lab").unwrap();
        let token = |secret| Setting::ForgeToken {
            id: id.clone(),
            token: Some(WriteOnlyToken::new(secret)),
        };
        let add = |host: &str| Setting::Provider {
            scope: ProviderScope::Forge,
            id: id.to_string(),
            edit: ProviderEdit::Add(
                [
                    ("kind".into(), Some(ProviderValue::Text("gitlab".into()))),
                    ("host".into(), Some(ProviderValue::Text(host.into()))),
                    (
                        "api_url".into(),
                        Some(ProviderValue::Text(format!("{base}/api/v4"))),
                    ),
                ]
                .into(),
            ),
        };
        write(
            &ctx,
            &path,
            vec![add("invalid/path"), token("never-written")],
        )
        .await;
        assert!(!creds.exists());
        let wait_for_viewer = |expected: &'static str| {
            let id = id.clone();
            let events = &events;
            async move {
                tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        for event in events.try_iter() {
                            if let Event::Forges(snapshot) = event {
                                if let Some(s) = snapshot.summaries.iter().find(|s| s.id == id) {
                                    assert_ne!(s.auth_status, ForgeAuthStatus::Unconfigured);
                                    if matches!(&s.auth_status, ForgeAuthStatus::Connected { viewer: Some(user) } if user == expected) {
                                        return;
                                    }
                                }
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                }).await.unwrap();
            }
        };
        write(
            &ctx,
            &path,
            vec![
                add(base.strip_prefix("http://").unwrap()),
                token("original-saved-fixture"),
            ],
        )
        .await;
        wait_for_viewer("original").await;
        assert!(!std::fs::read_to_string(&path)
            .unwrap()
            .contains("original-saved-fixture"));
        let sent = ctx.settings.with_last(|file| file.unwrap());
        assert!(sent
            .config
            .as_ref()
            .unwrap()
            .forge
            .saved_token_accounts
            .contains(&id));
        assert!(!serde_json::to_string(&sent)
            .unwrap()
            .contains("original-saved-fixture"));
        assert!(!look_again(&ctx, &path).await);

        std::fs::write(&creds, "[forge.lab]\ntoken = 'rotated-saved-fixture'").unwrap();
        assert!(look_again(&ctx, &path).await);
        wait_for_viewer("rotated").await;
        std::fs::remove_file(&creds).unwrap();
        assert!(look_again(&ctx, &path).await);
        assert!(!ctx
            .config()
            .to_client_config()
            .forge
            .saved_token_accounts
            .contains(&id));
        let history = perch_http::recent_auth_secrets();
        for secret in ["original-saved-fixture", "rotated-saved-fixture"] {
            assert!(history.iter().any(|s| s.expose() == secret));
        }
        write(&ctx, &path, vec![token("to-be-removed")]).await;
        write(
            &ctx,
            &path,
            vec![Setting::Provider {
                scope: ProviderScope::Forge,
                id: id.to_string(),
                edit: ProviderEdit::Remove,
            }],
        )
        .await;
        assert!(!std::fs::read_to_string(creds)
            .unwrap_or_default()
            .contains("to-be-removed"));
        assert!(!ctx.config().forge.providers.contains_key("lab"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reloading_unchanged_settings_recovers_an_agent_after_gateway_login() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (ctx, events) = super::super::tests::ctx(dir.path(), "http://127.0.0.1:1", &[]);
        let binary = dir.path().join("claude");
        let login = dir.path().join("login");
        std::fs::write(
            &binary,
            r#"#!/bin/sh
echo "$GATEWAY"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let file = dir.path().join("config.toml");
        std::fs::write(
            &file,
            format!(
                r#"
            [agent]
            binary = {binary:?}
            models = ["summary"]
            [agent.env_commands]
            GATEWAY = ["cat", {login:?}]
            [agent.codex]
            binary = "/missing-codex"
            [agent.opencode]
            binary = "/missing-opencode"
            [agent.gemini]
            binary = "/missing-agy"
        "#
            ),
        )
        .unwrap();
        for expected in [None, Some("first"), Some("rotated")] {
            if let Some(token) = expected {
                std::fs::write(&login, token).unwrap();
            }
            take_up_whole_config(&ctx, &file).await.unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let discovered = events.try_iter().any(|event| match event {
                        Event::AgentConfig(agent) => {
                            agent.binary_version.as_deref() == expected
                                && agent.models.is_empty() == expected.is_none()
                        }
                        _ => false,
                    });
                    if discovered {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn usage_reload_replaces_the_running_cli_and_its_gateway() {
        use std::os::unix::fs::PermissionsExt;

        // Usage and saved plan names are process-wide, as they are in the daemon.
        // Isolate this daemon's board from other backend tests polling their fakes.
        const FIXTURE: &str = "PERCH_TEST_ISOLATED_USAGE_RELOAD";
        if std::env::var_os(FIXTURE).is_none() {
            let test = std::thread::current().name().unwrap().to_owned();
            let output = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &test])
                .env(FIXTURE, "1")
                .output()
                .await
                .unwrap();
            assert!(String::from_utf8_lossy(&output.stdout).contains("running 1 test"));
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let config = |account: &str| {
            let binary = root.join(account);
            let script = r#"#!/bin/sh
if test "$1" = auth; then
    echo '{}'
    exit
fi
if test "$2" != /usage; then
    touch run-started
    while ! test -f release; do sleep 0.02; done
    echo '{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"utilization":0.11}}}}'
    echo '{"type":"result","subtype":"success","result":"done"}'
    exit
fi
printf '%s %s\n' "$GATEWAY_ENDPOINT" "$GATEWAY_ACCOUNT" >> "${0}.seen"
if test "${0##*/}" = old; then
    while ! test -f release; do sleep 0.02; done
    percent=11
else
    while ! test -f release-new; do sleep 0.02; done
    percent=88
fi
printf '{"usage_report":{"rate_limits":{"limits":[{"kind":"session","percent":%s}]}}}\n' "$percent"
"#;
            std::fs::write(&binary, script).unwrap();
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
            let mut cfg = Config::default();
            cfg.agent.binary = binary.to_str().unwrap().to_owned();
            cfg.agent.models = vec!["model".into()];
            cfg.agent.codex.models.clear();
            cfg.agent.gemini.models.clear();
            cfg.agent
                .env
                .insert("GATEWAY_ENDPOINT".into(), format!("{account}.example"));
            cfg.agent.env_commands.insert(
                "GATEWAY_ACCOUNT".into(),
                vec!["printf".into(), account.into()],
            );
            cfg
        };
        let old = config("old");
        let new = config("new");
        let held = Held::new(
            Stamps::default(),
            old.agent.clone(),
            &[],
            None,
            None,
            |_, _| {},
        );
        let (events, mut reports) = tokio::sync::mpsc::unbounded_channel();
        let sender = super::super::EventSender::to_sink(move |_, event| {
            if let Event::Usage(board) = event {
                let _ = events.send(board);
            }
        });
        super::super::watch_usage(&old, root, &sender, &held);
        let backend = perch_agent::Backend::ClaudeCode;
        let env = crate::providers::agent_env_config(&old, backend)
            .resolve_async()
            .await
            .unwrap();
        let (run_events, _run_events) = tokio::sync::mpsc::unbounded_channel();
        let old_run = perch_agent::Run::spawn_with_env(
            perch_agent::RunSpec {
                backend,
                binary: old.agent.binary.clone().into(),
                model: "model".into(),
                effort: None,
                cwd: root.into(),
                prompt: "fixture".into(),
                system: None,
                resume: None,
                mode: perch_agent::Mode::Ask,
                read_dirs: vec![],
                sandbox: true,
            },
            &env,
            run_events,
        )
        .unwrap();
        let started = root.join("old.seen");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !started.exists() || !root.join("run-started").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let mut old_usage = perch_agent::usage::from_claude_report(&serde_json::json!({
            "usage_report": {"rate_limits": {"limits": []}}
        }))
        .unwrap();
        old_usage.plan = Some("Old".into());
        perch_agent::usage::record(perch_agent::Backend::ClaudeCode, old_usage, true);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !reports
                .recv()
                .await
                .unwrap()
                .claude
                .usage
                .as_ref()
                .is_some_and(|usage| usage.plan.as_deref() == Some("Old"))
            {}
        })
        .await
        .unwrap();
        let mut pending = new.clone();
        pending.agent = patched(&old.agent, &new.agent, &held.swap_file_agent(&new.agent));
        assert_eq!(pending.agent.binary, new.agent.binary);
        assert!(pending.agent.models.is_empty());
        held.refresh_usage(&pending, root);
        held.refresh_usage(&new, root);
        tokio::time::timeout(Duration::from_secs(5), async {
            while reports.recv().await.unwrap().claude != Default::default() {}
        })
        .await
        .unwrap();
        let plans: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join("agent-plans.json")).unwrap()).unwrap();
        assert!(plans["claude"].is_null());
        std::fs::write(root.join("release-new"), "").unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let board = reports.recv().await.unwrap();
                if let Some(usage) = board.claude.usage {
                    assert_eq!(usage.plan, None);
                    assert_eq!(usage.windows[0].used_percent, 88.0);
                    break;
                }
            }
        })
        .await
        .unwrap();
        std::fs::write(root.join("release"), "").unwrap();
        tokio::time::timeout(Duration::from_secs(5), old_run.wait())
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(150), reports.recv())
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(started).unwrap(),
            "old.example old\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("new.seen")).unwrap(),
            "new.example new\n"
        );
    }

    #[test]
    fn reload_keeps_discovery_and_applies_provider_and_gateway_settings() {
        let mut discovered = AgentConfig::default();
        discovered.codex.binary = "/opt/bin/codex".into();
        discovered.codex.models = vec!["local-model".into()];
        let mut file: AgentConfig = toml::from_str(
            r#"
            summary_provider = "codex"
            summary_model = "local-model"
            summary_effort = "high"
            [env]
            BASE_URL = "gateway"
            [codex]
            env_passthrough = ["CORP_AUTH"]
            [gemini.env_commands]
            HEADER = ["get-header"]
            [opencode]
            respect_user_config = true
            env = { BASE_URL = "gateway" }
            env_commands = { HEADER = ["get-header"] }
            env_passthrough = ["CORP_AUTH"]
        "#,
        )
        .unwrap();
        for option in [
            "respect_user_config = true",
            "env = { BASE_URL = 'gateway' }",
            "env_commands = { HEADER = ['get-header'] }",
            "env_passthrough = ['CORP_AUTH']",
        ] {
            let changed = toml::from_str(&format!("[opencode]\n{option}")).unwrap();
            assert!(
                needs_discovery(&AgentConfig::default(), &changed),
                "{option}"
            );
        }
        let actual = patched(&discovered, &file, &file);
        file.codex.binary = discovered.codex.binary;
        file.codex.models = discovered.codex.models;
        assert_eq!(actual, file);
    }

    #[tokio::test]
    async fn secret_only_config_reload_is_not_treated_as_an_unchanged_touch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let render = |token: &str, env_secret: &str| {
            format!(
                r#"
                token = "{token}"
                [agent.env]
                GATEWAY_KEY = "{env_secret}"
                "#
            )
        };
        std::fs::write(&path, render("ghp_first", "env_first")).unwrap();
        let (ctx, _) = super::super::tests::ctx(dir.path(), "http://127.0.0.1:1", &[]);
        let first = take_up_whole_config(&ctx, &path).await.unwrap();
        assert_eq!(first.config.token.as_deref(), Some("ghp_first"));

        // Changing only top-level `token` and `[agent.env]` produces the same redacted
        // `ClientConfig`, yet Held's unredacted `last_file_config` must see the change.
        std::fs::write(&path, render("ghp_second", "env_second")).unwrap();
        let (_, second_file) = read(&path).unwrap();
        assert_eq!(
            first.config.to_client_config(),
            second_file.config.to_client_config()
        );
        assert_ne!(
            *ctx.settings.last_file_config.lock().unwrap(),
            Some(second_file.config.clone())
        );

        let second = take_up_whole_config(&ctx, &path).await.unwrap();
        assert_eq!(second.config.token.as_deref(), Some("ghp_second"));
        assert_eq!(
            second
                .config
                .agent
                .env
                .get("GATEWAY_KEY")
                .map(String::as_str),
            Some("env_second")
        );
        assert_eq!(
            *ctx.settings.last_file_config.lock().unwrap(),
            Some(second_file.config)
        );
    }
}
