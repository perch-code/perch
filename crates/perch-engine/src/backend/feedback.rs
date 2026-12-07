//! Send Feedback's background half: what Perch knows about itself, the
//! agent's look into it, the issues that look like it, and the send.
//! Nothing here reaches GitHub but `file` and `plus_one`, and each only
//! when its button is pressed.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use jiff::Timestamp;

use super::{Ctx, Event};
use crate::feedback::{
    self, FeedbackContext, FeedbackKind, Notes, PrepareRequest, Prepared, Problem, Secrets,
    Section, SendError, Sent, SimilarIssue, Step, Subscribed, Subscription, REPO, REPO_KEY,
};

/// A command Diagnostics runs is given this long.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

/// The agent's look is given this long.
const DIAGNOSIS_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The run looking into a report, for Stop. One at a time: the draft is
/// one for the app.
static DIAGNOSIS: LazyLock<Mutex<Option<Arc<perch_agent::Run>>>> =
    LazyLock::new(|| Mutex::new(None));

/// Collect, look into it, search, and put the preview together.
pub(super) async fn prepare(ctx: &Ctx, mut request: PrepareRequest) {
    let attempt = request.attempt;
    let step = |step| {
        let _ = ctx.events.send(Event::FeedbackStep { attempt, step });
    };
    step(Step::Collecting);
    let mut context = collect(ctx, &request).await;
    let private = secrets(ctx);
    let mut redacted = context.redact_credentials(&private.exact);
    // The title supplies search terms for a request to the public issue tracker.
    (request.title, _) = feedback::redact(&request.title, &private);
    let (body, found) = feedback::redact_credentials_and_emails(&request.body, &private.exact);
    request.body = body;
    redacted += found;

    let (mut notes, mut notes_error) = match (&request.choice, request.diagnose) {
        (Some(choice), true) => {
            step(Step::Diagnosing);
            match diagnose(ctx, &request, &context, choice.clone()).await {
                Ok(notes) => (Some(notes), None),
                Err(why) => (None, Some(why)),
            }
        }
        _ => (None, None),
    };

    step(Step::Searching);
    let similar = similar_issues(ctx, &request.title).await;

    let text = feedback::render(
        request.kind,
        &request.body,
        request.diagnose,
        &context,
        notes.as_ref(),
    );
    let secrets = secrets(ctx);
    let (preview, found) = feedback::redact(&text, &secrets);
    redacted += found;
    if let Some(notes) = &mut notes {
        notes.text = feedback::redact_credentials_and_emails(&notes.text, &secrets.exact).0;
    }
    if let Some(error) = &mut notes_error {
        *error = feedback::redact_credentials_and_emails(error, &secrets.exact).0;
    }
    let _ = ctx.events.send(Event::FeedbackReady(Box::new(Prepared {
        attempt,
        context,
        notes,
        notes_error,
        preview,
        redacted,
        similar,
    })));
}

/// Stop the agent looking into the report, if one is.
pub(super) fn stop_diagnosis() {
    let run = DIAGNOSIS.lock().ok().and_then(|mut slot| slot.take());
    if let Some(run) = run {
        run.cancel();
    }
}

/// File the issue, or comment on one, with exactly the text given, after
/// one more redaction pass. A pass that changes anything sends nothing
/// and hands the redacted text back for the reader to check.
pub(super) async fn file(
    ctx: &Ctx,
    title: &str,
    body: &str,
    kind: FeedbackKind,
    comment_on: Option<u64>,
) {
    let failed = |error: SendError| {
        let _ = ctx.events.send(Event::FeedbackFailed(error));
    };
    let secrets = secrets(ctx);
    let (clean_title, title_caught) = feedback::redact(title, &secrets);
    let (clean_body, body_caught) = feedback::redact(body, &secrets);
    if title_caught + body_caught > 0 {
        let _ = ctx.events.send(Event::FeedbackCaught {
            title: clean_title,
            preview: clean_body,
            count: title_caught + body_caught,
        });
        return;
    }
    // The pattern pass can't know every token's shape; the ones Perch holds
    // never go, whatever.
    if perch_http::recent_auth_secrets()
        .iter()
        .filter(|secret| secret.expose().len() >= 20)
        .any(|secret| {
            feedback::holds(title, secret.expose()) || feedback::holds(body, secret.expose())
        })
    {
        failed(SendError {
            message: "The text still contains a forge access token.".into(),
            forbidden: false,
        });
        return;
    }
    let Some((forge, repo)) = ctx.forge_for_repo(&REPO_KEY) else {
        failed(offline());
        return;
    };
    let result = match comment_on {
        Some(number) => forge
            .create_conversation_comment(
                &perch_core::SubjectKey::new(repo, perch_core::ItemKind::Issue, number),
                body,
            )
            .await
            .map(|_| (number, Sent::Commented)),
        None => match forge.issues() {
            Some(issues) => issues
                .create_issue(perch_forge::CreateIssueRequest {
                    repo,
                    title: title.trim().into(),
                    body: body.into(),
                    labels: vec![kind.issue_label().into()],
                })
                .await
                .map(|issue| (issue.number, Sent::Filed)),
            None => Err(perch_forge::ForgeError::Unsupported("file feedback")),
        },
    };
    match result {
        Ok((number, outcome)) => {
            let _ = ctx.events.send(Event::FeedbackSent { number, outcome });
        }
        Err(e) => failed(send_error(&e, "open issues on")),
    }
}

/// +1 a similar issue: the 👍 when `react`, then a subscription unless
/// the reader ignores it. A refused 👍 stops there; a refused subscribe
/// keeps the 👍 and says so.
pub(super) async fn plus_one(
    ctx: &Ctx,
    number: u64,
    target: &perch_core::RemoteId,
    handle: &perch_core::RemoteHandle,
    react: bool,
) {
    let Some((forge, repo)) = ctx.forge_for_repo(&REPO_KEY) else {
        let _ = ctx.events.send(Event::FeedbackFailed(offline()));
        return;
    };
    let key = perch_core::SubjectKey::new(repo.clone(), perch_core::ItemKind::Issue, number);
    let Some(issues) = forge.issues() else {
        let _ = ctx.events.send(Event::FeedbackFailed(offline()));
        return;
    };
    if react {
        let target = perch_core::CommentRef {
            subject: key.clone(),
            kind: perch_core::CommentKind::IssueBody,
            id: target.clone(),
            handle: handle.clone(),
            thread: None,
        };
        let result = match forge.reactions() {
            Some(r) => r
                .set_reaction(&target, perch_core::ReactionKind::ThumbsUp, true)
                .await
                .map(|_| ()),
            None => Err(perch_forge::ForgeError::Unsupported("issue reactions")),
        };
        if let Err(e) = result {
            let _ = ctx
                .events
                .send(Event::FeedbackFailed(send_error(&e, "react to issues on")));
            return;
        }
    }
    let sent = |subscription| {
        let _ = ctx.events.send(Event::FeedbackSent {
            number,
            outcome: Sent::PlusOned {
                reacted: react,
                subscription,
            },
        });
    };
    let Some(engagement) = issues.engagement() else {
        tracing::warn!("subscribing to {REPO}#{number}: its forge has no subscriptions");
        sent(Subscribed::Failed);
        return;
    };
    let now = engagement
        .issue_engagement(&repo, &[number])
        .await
        .ok()
        .and_then(|states| states.into_iter().find(|s| s.number == number))
        .map(|s| Subscription::parse(&s.viewer_subscription));
    let subscription = match now {
        Some(Subscription::Ignored) => Subscribed::Ignored,
        Some(Subscription::Subscribed) => Subscribed::Yes,
        _ => match engagement.subscribe(&key, handle).await {
            Ok(true) => Subscribed::Yes,
            Ok(false) => Subscribed::Failed,
            Err(e) => {
                tracing::warn!("subscribing to {REPO}#{number}: {e}");
                Subscribed::Failed
            }
        },
    };
    sent(subscription);
}

fn offline() -> SendError {
    SendError {
        message: "Offline.".into(),
        forbidden: false,
    }
}

fn send_error(e: &perch_forge::ForgeError, verb: &str) -> SendError {
    match e {
        perch_forge::ForgeError::Forbidden(_) | perch_forge::ForgeError::NotFound(_) => SendError {
            message: format!("Your token can't {verb} {REPO}."),
            forbidden: true,
        },
        perch_forge::ForgeError::Network(_) | perch_forge::ForgeError::Unconfigured { .. } => {
            offline()
        }
        perch_forge::ForgeError::Unauthorized { .. } => SendError {
            message: "GitHub didn't accept your token.".into(),
            forbidden: false,
        },
        perch_forge::ForgeError::RateLimited { .. } => SendError {
            message: "GitHub's rate limit is in force. Try again in a few minutes.".into(),
            forbidden: false,
        },
        other => SendError {
            message: other.to_string(),
            forbidden: false,
        },
    }
}

/// Up to three open issues whose titles look like the report's, with
/// whether the reader gave each a 👍 and hears about it. Nothing on any
/// failure.
async fn similar_issues(ctx: &Ctx, title: &str) -> Vec<SimilarIssue> {
    let (Some((forge, repo)), Some(words)) =
        (ctx.forge_for_repo(&REPO_KEY), feedback::search_words(title))
    else {
        return Vec::new();
    };
    let Some(engagement) = forge.issues().and_then(|issues| issues.engagement()) else {
        return Vec::new();
    };
    let hits = match engagement.search_open_titles(&repo, &words, 3).await {
        Ok(hits) => hits,
        Err(e) => {
            tracing::warn!("searching for similar issues: {e}");
            return Vec::new();
        }
    };
    let hits: Vec<_> = hits
        .into_iter()
        .filter(|hit| hit.is_open())
        .take(3)
        .collect();
    let numbers: Vec<u64> = hits.iter().map(|hit| hit.number).collect();
    let states = engagement
        .issue_engagement(&repo, &numbers)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("reading similar issues' reactions: {e}");
            Vec::new()
        });
    hits.into_iter()
        .filter_map(|hit| {
            let state = states.iter().find(|s| s.number == hit.number)?;
            Some(SimilarIssue {
                number: hit.number,
                title: hit.title,
                updated_at: Some(hit.updated_at),
                remote_id: state.remote_id.clone(),
                handle: state.handle.clone(),
                thumbs_up: state.thumbs_up,
                viewer_thumbs_up: state.viewer_thumbs_up,
                viewer_subscription: Subscription::parse(&state.viewer_subscription),
            })
        })
        .collect()
}

/// Ask the model menu's pick, under Ask's rules, why it happened.
async fn diagnose(
    ctx: &Ctx,
    request: &PrepareRequest,
    context: &FeedbackContext,
    (backend, model, effort): (perch_agent::Backend, String, perch_agent::Effort),
) -> Result<Notes, String> {
    let by = backend.label();
    let checkout = request
        .item_id
        .as_deref()
        .and_then(|id| ctx.item(id))
        .and_then(|item| item.checkout)
        .filter(|checkout| checkout.on_disk && checkout.path.is_dir())
        .map(|checkout| checkout.path);
    let home = perch_core::config::perch_home();
    let worktree = checkout.unwrap_or_else(|| home.clone());
    let prompt = crate::ask::Prompt {
        system: None,
        user: feedback::prompt(
            request.kind,
            &request.title,
            &request.body,
            context,
            &crate::log_file::dir().display().to_string(),
        ),
    };
    let mut spec = crate::ask::run_spec(
        &ctx.config().agent,
        backend,
        &model,
        effort,
        worktree,
        &prompt,
        None,
        perch_agent::Mode::Ask,
    );
    // agy's sandbox reads only what it is given; the logs are the point.
    spec.read_dirs.push(crate::log_file::dir());
    let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
    let env_cfg = crate::providers::agent_env_config(&ctx.config(), spec.backend)
        .resolve_async()
        .await?;
    let run = match perch_agent::Run::spawn_with_env(spec, &env_cfg, events) {
        Ok(run) => Arc::new(run),
        Err(e) => return Err(crate::ask::spawn_failure(&e, backend)),
    };
    if let Ok(mut slot) = DIAGNOSIS.lock() {
        if let Some(old) = slot.replace(run.clone()) {
            old.cancel();
        }
    }
    let mut said = String::new();
    let read = async {
        while let Some(event) = received.recv().await {
            if let perch_agent::RunEvent::Text(text) = event {
                if !text.trim().is_empty() {
                    said = text;
                }
            }
        }
    };
    let timed_out = tokio::time::timeout(DIAGNOSIS_TIMEOUT, read).await.is_err();
    if timed_out {
        run.cancel_and_wait().await;
    }
    let outcome = run.wait().await;
    if let Ok(mut slot) = DIAGNOSIS.lock() {
        if slot.as_ref().is_some_and(|r| Arc::ptr_eq(r, &run)) {
            slot.take();
        }
    }
    if timed_out {
        return Err(format!(
            "{by} took more than ten minutes, so it was stopped."
        ));
    }
    match outcome {
        perch_agent::RunOutcome::Finished { .. } if !said.trim().is_empty() => Ok(Notes {
            by: by.to_string(),
            text: said.trim().to_string(),
        }),
        perch_agent::RunOutcome::Finished { .. } => Err(format!("{by} wrote nothing.")),
        perch_agent::RunOutcome::Failed { message, .. } => Err(format!("{by} failed: {message}")),
        perch_agent::RunOutcome::Stopped { .. } => Err(format!("You stopped {by}.")),
    }
}

/// What redaction takes out on this machine.
fn secrets(ctx: &Ctx) -> Secrets {
    let config = ctx.config();
    let mut exact = configured_secrets(&config, std::env::vars_os());
    exact.extend(perch_agent::recent_env_command_secrets());
    exact.extend(
        perch_http::recent_auth_secrets()
            .iter()
            .map(|secret| secret.expose().to_owned()),
    );
    let home = home();
    let user = std::env::var("USER")
        .ok()
        .filter(|u| !u.is_empty())
        .or_else(|| {
            home.as_ref()
                .and_then(|h| h.file_name())
                .map(|n| n.to_string_lossy().into_owned())
        });
    let mut repos = Vec::new();
    let mut repo_paths = Vec::new();
    let mut metadata = Vec::new();
    let mut identifiers = Vec::new();
    let add_host = |values: &mut Vec<String>, ids: &mut Vec<String>, authority: &str| {
        let parsed = perch_forge::web::browser_url(&format!("https://{authority}"));
        for host in std::iter::once(authority).chain(parsed.as_ref().and_then(|u| u.host_str())) {
            if host.is_empty() || perch_forge::web::is_unconfigured_public_host(host) {
                continue;
            }
            if host.contains('.') || host.contains(':') {
                values.push(host.to_owned());
            } else {
                ids.push(host.to_owned());
            }
        }
    };
    let add_path = |paths: &mut Vec<String>, ids: &mut Vec<String>, raw: String| {
        if std::path::Path::new(&raw).components().count() > 1 {
            paths.push(raw);
        } else {
            ids.push(raw);
        }
    };
    let add_username = |values: &mut Vec<String>, ids: &mut Vec<String>, username: &str| {
        if username.contains('@') || username.contains('.') || username.contains('/') {
            values.push(username.to_owned());
        } else {
            ids.push(username.to_owned());
        }
    };
    for (id, host) in config.forge.skipped_providers() {
        identifiers.push(id.clone());
        add_host(&mut metadata, &mut identifiers, host);
    }
    for username in config.forge.rejected_usernames() {
        add_username(&mut metadata, &mut identifiers, username);
    }
    for endpoint in config.forge.rejected_endpoints() {
        metadata.push(endpoint.clone());
        if let Some(parsed) = perch_forge::web::browser_url(endpoint) {
            if let Some(host) = parsed.host_str() {
                add_host(&mut metadata, &mut identifiers, host);
            }
        }
    }
    for path in config.forge.rejected_paths() {
        add_path(
            &mut repo_paths,
            &mut identifiers,
            path.to_string_lossy().into_owned(),
        );
    }
    for key in config.forge.unavailable_repositories() {
        add_repo_spellings(&mut repos, key);
    }
    for (id, provider) in &config.forge.providers {
        identifiers.push(id.clone());
        let c = &provider.connection;
        add_host(&mut metadata, &mut identifiers, &c.host);
        identifiers.extend(provider.routing.owners.iter().cloned());
        if let Some(username) = c.auth.basic_username.as_deref() {
            add_username(&mut metadata, &mut identifiers, username);
        }
        for endpoint in c.api_url.iter().chain(&c.graphql_url) {
            metadata.push(endpoint.clone());
            if let Some(parsed) = perch_forge::web::browser_url(endpoint) {
                if let Some(host) = parsed.host_str() {
                    add_host(&mut metadata, &mut identifiers, host);
                }
            }
        }
        if let Some(tls) = &c.tls {
            for path in tls
                .ca_cert
                .iter()
                .chain(&tls.client_cert)
                .chain(&tls.client_key)
            {
                add_path(
                    &mut repo_paths,
                    &mut identifiers,
                    path.to_string_lossy().into_owned(),
                );
            }
        }
    }
    if let Some(host) = &config.github_host {
        add_host(&mut metadata, &mut identifiers, host);
    }
    for knowledge in &config.knowledge {
        add_path(
            &mut repo_paths,
            &mut identifiers,
            knowledge.dir.to_string_lossy().into_owned(),
        );
        for key in knowledge.repos.iter().flatten() {
            add_repo_spellings(&mut repos, key);
        }
    }
    for entry in &config.repo {
        if let Some(key) = entry.repo_key(&config) {
            if key == *feedback::REPO_KEY {
                continue;
            }
            add_repo_spellings(&mut repos, &key);
        }
        if let Some(root) = &entry.root {
            add_path(&mut repo_paths, &mut identifiers, root.clone());
            add_path(
                &mut repo_paths,
                &mut identifiers,
                expand(root, home.as_deref()),
            );
        }
    }
    if let Some(items) = ctx.with_cache(|cache| cache.load_items().unwrap_or_default()) {
        for item in items {
            for key in [
                Some(&item.repo),
                Some(item.subject_repo()),
                item.pull_request().and_then(|pr| pr.head_repo.as_ref()),
            ]
            .into_iter()
            .flatten()
            {
                add_repo_spellings(&mut repos, key);
            }
            if let Some(checkout) = item.checkout {
                repo_paths.push(checkout.path.display().to_string());
            }
        }
    }
    repos.sort();
    repos.dedup();
    repo_paths.sort();
    repo_paths.dedup();
    metadata.sort();
    metadata.dedup();
    identifiers.sort();
    identifiers.dedup();
    Secrets {
        exact,
        home: home.map(|h| h.display().to_string()),
        user,
        repos,
        repo_paths,
        metadata,
        identifiers,
    }
}

fn configured_secrets(
    config: &perch_core::Config,
    environ: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<String> {
    let names = config
        .forge_token_env()
        .into_iter()
        .chain(
            config
                .agent
                .providers
                .values()
                .flat_map(|provider| provider.token_env.iter().cloned()),
        )
        .collect::<Vec<_>>();
    let mut exact = Vec::new();
    for (name, value) in environ {
        let (Some(name), Some(value)) = (name.to_str(), value.to_str()) else {
            continue;
        };
        if names
            .iter()
            .any(|reserved| reserved.eq_ignore_ascii_case(name))
            || perch_agent::is_sensitive_env(name)
        {
            exact.extend(
                perch_agent::credential_values(value, true)
                    .into_iter()
                    .map(str::to_owned),
            );
        }
    }
    for forge in config.resolved_forges() {
        let auth = forge.connection.auth;
        exact.extend(auth.token);
        if let Some(saved) = auth.saved_token {
            exact.push(saved.expose().to_owned());
        }
    }
    exact.extend(
        config
            .forge
            .rejected_tokens()
            .iter()
            .map(|token| token.expose().to_owned()),
    );
    exact.extend(config.token.iter().cloned());
    for backend in perch_agent::Backend::ALL {
        let env = crate::providers::agent_env_config(config, backend);
        for (name, value) in &env.env {
            if perch_agent::is_sensitive_env(name) {
                exact.extend(
                    perch_agent::credential_values(value, true)
                        .into_iter()
                        .map(str::to_owned),
                );
            }
        }
    }
    exact
}

fn add_repo_spellings(repos: &mut Vec<String>, key: &perch_core::RepoKey) {
    if key == &*feedback::REPO_KEY {
        return;
    }
    repos.push(key.as_str().to_owned());
    if !key.is_local() {
        repos.push(key.path().to_owned());
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

fn expand(path: &str, home: Option<&Path>) -> String {
    match (path.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest).display().to_string(),
        _ => path.to_string(),
    }
}

/// Everything Diagnostics says, before redaction.
async fn collect(ctx: &Ctx, request: &PrepareRequest) -> FeedbackContext {
    let config = ctx.config();
    let commit = env!("PERCH_COMMIT");
    let version = env!("CARGO_PKG_VERSION");

    let mut perch = vec![format!("Version: {version} ({commit})")];
    perch.push(format!(
        "Build: {}",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
    ));
    perch.push(format!("Launched from: {}", launched_from()));

    let os = os_facts().await;
    let arch = std::env::consts::ARCH;
    let mut system = os.lines;
    system.push(format!("Architecture: {arch}"));
    system.extend(request.facts.display.iter().cloned());

    let agent = &config.agent;
    let claude = cli_line(
        "Claude Code",
        &agent.binary,
        agent.binary_version.as_deref(),
        !agent.models.is_empty(),
    );
    let codex = cli_line(
        "Codex",
        &agent.codex.binary,
        agent.codex.binary_version.as_deref(),
        !agent.codex.models.is_empty(),
    );
    let gemini = cli_line(
        "Antigravity",
        &agent.gemini.binary,
        agent.gemini.binary_version.as_deref(),
        !agent.gemini.models.is_empty(),
    );
    let opencode = cli_line(
        "OpenCode",
        &agent.opencode.binary,
        agent.opencode.binary_version.as_deref(),
        !agent.opencode.models.is_empty(),
    );
    let agents = vec![claude.0, codex.0, gemini.0, opencode.0];

    let servers = language_servers(ctx, request).await;

    let connections = ctx.forge_connections();
    let mut accounts = Vec::new();
    for (index, summary) in connections.registry.summaries().iter().enumerate() {
        let account = connections.registry.by_id(&summary.id);
        let source = account.as_ref().and_then(|f| f.credential_source());
        let rate_limit = account
            .as_ref()
            .and_then(|f| f.rate_limited_until())
            .map_or_else(
                || "not in force".to_owned(),
                |until| format!("in force until {}", clock(Some(until))),
            );
        accounts.push(format!(
            "Account {} ({}): credentials {}; rate limit {rate_limit}",
            index + 1,
            summary.kind.display_name(),
            if source.is_some() {
                "found"
            } else {
                "unavailable"
            }
        ));
    }
    if let Some(poll) = &request.facts.last_poll {
        accounts.push(format!("Last poll: {poll}"));
    }

    let config_lines = config_summary(&perch_core::config::perch_home().join("config.toml"));

    let mut item = Vec::new();
    match request.item_id.as_deref().and_then(|id| ctx.item(id)) {
        Some(open) => {
            let kind = match open.subject.as_ref().map(|s| s.kind()) {
                Some(perch_core::ItemKind::PullRequest) => {
                    ctx.change_request_name(open.subject_repo())
                }
                Some(perch_core::ItemKind::Issue) => "issue",
                None => "branch",
            };
            item.push(format!("Kind: {kind}"));
            item.push(format!(
                "Checkout: {}",
                match &open.checkout {
                    None => "none",
                    Some(c) if !c.on_disk => "removed",
                    Some(c) if c.owned => "Perch's own",
                    Some(_) => "under a root",
                }
            ));
            if let Some(status) = &request.facts.language_server {
                item.push(format!("Language server: {status}"));
            }
        }
        None => item.push("Nothing open".to_string()),
    }

    let problems = request
        .problems
        .iter()
        .map(|p| problem_line(p, request.seed.as_ref()))
        .collect();

    let log = crate::log_file::recent(&crate::log_file::dir(), feedback::LOG_LINES);

    let mut summary = format!("Perch {version} ({commit}) · {} {arch}", os.short);
    if let Some(v) = claude.1 {
        summary.push_str(&format!(" · Claude Code {v}"));
    }
    if let Some(v) = codex.1 {
        summary.push_str(&format!(" · Codex {v}"));
    }
    if let Some(v) = gemini.1 {
        summary.push_str(&format!(" · Antigravity {v}"));
    }

    if let Some(v) = opencode.1 {
        summary.push_str(&format!(" · OpenCode {v}"));
    }
    FeedbackContext {
        summary,
        sections: vec![
            Section {
                heading: "Perch".into(),
                lines: perch,
            },
            Section {
                heading: "System".into(),
                lines: system,
            },
            Section {
                heading: "Agents".into(),
                lines: agents,
            },
            Section {
                heading: "Language servers".into(),
                lines: servers,
            },
            Section {
                heading: "Source forges".into(),
                lines: accounts,
            },
            Section {
                heading: "Config".into(),
                lines: config_lines,
            },
            Section {
                heading: "The open item".into(),
                lines: item,
            },
            Section {
                heading: "Recent problems".into(),
                lines: problems,
            },
        ],
        log,
    }
}

/// What Diagnostics says of the operating system: its lines under
/// System, and the few words the summary gives it.
struct OsFacts {
    lines: Vec<String>,
    short: String,
}

/// Where Perch was started from. A Finder or Dock launch on macOS is
/// launchd's child; elsewhere a launch from the desktop has no terminal.
fn launched_from() -> &'static str {
    if cfg!(target_os = "macos") {
        if std::os::unix::process::parent_id() == 1 {
            "Finder"
        } else {
            "a terminal"
        }
    } else {
        use std::io::IsTerminal;
        if std::io::stdin().is_terminal() {
            "a terminal"
        } else {
            "the desktop"
        }
    }
}

/// macOS's version and build: `macOS: 15.6 (24G84)`.
#[cfg(target_os = "macos")]
async fn os_facts() -> OsFacts {
    let product = run(Path::new("sw_vers"), &["-productVersion"]).await;
    let build = run(Path::new("sw_vers"), &["-buildVersion"]).await;
    let version = match (product, build) {
        (Ok(product), Ok(build)) => Ok(format!("{product} ({build})")),
        (Ok(product), Err(_)) => Ok(product),
        (Err(why), _) => Err(why),
    };
    OsFacts {
        lines: vec![format!(
            "macOS: {}",
            version.as_ref().unwrap_or_else(|why| why)
        )],
        short: format!("macOS {}", version.as_deref().unwrap_or("unknown")),
    }
}

/// The distribution, the kernel, and the session it draws in, which is
/// where a window's or a key's trouble on Linux usually lies.
#[cfg(not(target_os = "macos"))]
async fn os_facts() -> OsFacts {
    let release = std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
        .unwrap_or_default();
    let name = os_name(&release);
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|k| k.trim().to_string())
        .unwrap_or_else(|_| "unknown".to_string());
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let session = session(
        var("XDG_SESSION_TYPE").as_deref(),
        var("WAYLAND_DISPLAY").is_some(),
        var("DISPLAY").is_some(),
        var("XDG_CURRENT_DESKTOP").as_deref(),
    );
    OsFacts {
        lines: vec![
            format!("OS: {name}"),
            format!("Kernel: {kernel}"),
            format!("Session: {session}"),
        ],
        short: name,
    }
}

/// The distribution as os-release names it: its pretty name, else its
/// name and version, else plain Linux.
#[cfg(not(target_os = "macos"))]
fn os_name(release: &str) -> String {
    let field = |key: &str| {
        release.lines().find_map(|line| {
            let value = line.strip_prefix(key)?.strip_prefix('=')?.trim();
            let value = value.trim_matches(|c| c == '"' || c == '\'');
            (!value.is_empty()).then(|| value.to_string())
        })
    };
    field("PRETTY_NAME")
        .or_else(|| {
            let name = field("NAME")?;
            Some(match field("VERSION_ID") {
                Some(version) => format!("{name} {version}"),
                None => name,
            })
        })
        .unwrap_or_else(|| "Linux".to_string())
}

/// `X11, XFCE` or `Wayland, GNOME`: the display server, from the session
/// type or else the sockets the session gives, then the desktop.
#[cfg(not(target_os = "macos"))]
fn session(kind: Option<&str>, wayland: bool, x11: bool, desktop: Option<&str>) -> String {
    let server = match kind.map(str::to_ascii_lowercase).as_deref() {
        Some("wayland") => "Wayland".to_string(),
        Some("x11") => "X11".to_string(),
        Some("tty") | None if wayland => "Wayland".to_string(),
        Some("tty") | None if x11 => "X11".to_string(),
        Some(other) => other.to_string(),
        None => "unknown".to_string(),
    };
    match desktop {
        Some(desktop) => format!("{server}, {}", desktop.replace(':', "/")),
        None => server,
    }
}

fn problem_line(problem: &Problem, seed: Option<&Problem>) -> String {
    let tone = match problem.tone {
        crate::feedback::Tone::Error => "error",
        crate::feedback::Tone::Warning => "warning",
        crate::feedback::Tone::Success => "done",
    };
    let marked = if seed == Some(problem) {
        " (reported)"
    } else {
        ""
    };
    format!(
        "{} {tone}: {}{marked}",
        clock(Some(problem.at)),
        perch_lsp::summary_line(&problem.text)
    )
}

fn clock(at: Option<Timestamp>) -> String {
    at.map(|at| {
        at.to_zoned(jiff::tz::TimeZone::system())
            .strftime("%H:%M:%S")
            .to_string()
    })
    .unwrap_or_else(|| "?".to_string())
}

/// `Claude Code: /opt/homebrew/bin/claude, 2.1.230`, and the bare version
/// for the summary line.
fn cli_line(
    name: &str,
    binary: &str,
    version: Option<&str>,
    found: bool,
) -> (String, Option<String>) {
    if !found && version.is_none() {
        return (format!("{name}: not found"), None);
    }
    let short = version.and_then(version_number);
    let line = match version {
        Some(v) => format!("{name}: {binary}, {}", v.trim()),
        None => format!("{name}: {binary}"),
    };
    (line, short)
}

/// The first `1.2` or `1.2.3` in a `--version` line.
fn version_number(text: &str) -> Option<String> {
    text.split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .find(|part| part.contains('.') && part.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .map(|part| part.trim_end_matches('.').to_string())
}

/// The servers Perch runs, and every other one of their kinds on the
/// machine.
async fn language_servers(ctx: &Ctx, request: &PrepareRequest) -> Vec<String> {
    let mut clients: Vec<(&str, Arc<perch_lsp::Client>)> = Vec::new();
    let mut open: Vec<_> = ctx
        .language_servers
        .lock()
        .await
        .values()
        .cloned()
        .collect();
    open.sort_by_key(|client| client.kind());
    for client in open {
        clients.push(("Open checkout", client));
    }
    for client in ctx.kept_servers.clients() {
        clients.push(("Kept from an earlier item", client));
    }
    let processes = processes().await;
    let mut lines = Vec::new();
    if clients.is_empty() {
        lines.push(match &request.facts.language_server {
            Some(status) => format!("None running ({status})"),
            None => "None running".to_string(),
        });
    }
    let mut ours = Vec::new();
    for (role, client) in clients {
        let binary = client.binary();
        let kind = client.kind();
        lines.push(format!("{role}: {}", client.status().describe(kind)));
        lines.push(format!(
            "  Binary: {} (from {})",
            binary.display(),
            binary_source(binary)
        ));
        let version = run(binary, kind.version_args())
            .await
            .unwrap_or_else(|why| why);
        lines.push(format!("  Version: {version}"));
        if kind == perch_lsp::ServerKind::RustAnalyzer {
            lines.push(format!("  Toolchain pin: {}", toolchain_pin(client.root())));
        }
        if let Some(pid) = client.pid() {
            ours.push(pid);
            let memory = processes
                .iter()
                .find(|p| p.pid == pid)
                .map(|p| megabytes(p.rss_kb))
                .unwrap_or_else(|| "gone".to_string());
            lines.push(format!(
                "  Process: pid {pid}, {memory}, up {}",
                duration(client.age())
            ));
        }
    }
    let mut others = Vec::new();
    for kind in perch_lsp::ServerKind::ALL {
        let found: Vec<&Process> = processes
            .iter()
            .filter(|p| p.command.ends_with(kind.name()) && !ours.contains(&p.pid))
            .collect();
        if !found.is_empty() {
            let total: u64 = found.iter().map(|p| p.rss_kb).sum();
            others.push(format!(
                "{} {}, {}",
                found.len(),
                kind.name(),
                megabytes(total)
            ));
        }
    }
    lines.push(if others.is_empty() {
        "Other language server processes: none".to_string()
    } else {
        format!("Other language server processes: {}", others.join("; "))
    });
    lines.push(format!(
        "Memory budget: {} (lsp.max_memory_mb)",
        megabytes(ctx.config().lsp.max_memory_mb.saturating_mul(1024))
    ));
    lines
}

fn binary_source(binary: &Path) -> &'static str {
    let text = binary.display().to_string();
    if text.contains("/.rustup/toolchains/") {
        "the checkout's toolchain"
    } else if text.contains("/.cargo/bin/") {
        "cargo's bin directory"
    } else {
        "PATH"
    }
}

/// The checkout's `rust-toolchain.toml` channel, or the file's word.
fn toolchain_pin(root: &Path) -> String {
    for name in ["rust-toolchain.toml", "rust-toolchain"] {
        let Ok(text) = std::fs::read_to_string(root.join(name)) else {
            continue;
        };
        let channel = text
            .lines()
            .map(str::trim)
            .find_map(|line| {
                line.strip_prefix("channel").map(|rest| {
                    rest.trim_start_matches([' ', '='])
                        .trim_matches('"')
                        .to_string()
                })
            })
            .or_else(|| (!text.contains('[')).then(|| text.trim().to_string()));
        return match channel {
            Some(channel) if !channel.is_empty() => format!("{channel} ({name})"),
            _ => format!("{name}, no channel"),
        };
    }
    "none".to_string()
}

struct Process {
    pid: u32,
    rss_kb: u64,
    command: String,
}

async fn processes() -> Vec<Process> {
    let args = super::kept_servers::every_process(std::env::consts::OS, "pid=,rss=,comm=");
    let Ok(out) = run(Path::new("ps"), &args).await else {
        return Vec::new();
    };
    out.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let pid = parts.next()?.parse().ok()?;
            let rss_kb = parts.next()?.parse().ok()?;
            let command = parts.collect::<Vec<_>>().join(" ");
            Some(Process {
                pid,
                rss_kb,
                command,
            })
        })
        .collect()
}

fn megabytes(kb: u64) -> String {
    if kb >= 1024 * 1024 {
        format!("{:.1} GB", kb as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} MB", kb / 1024)
    }
}

fn duration(d: Duration) -> String {
    let secs = d.as_secs();
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        _ => format!("{}h {}m", secs / 3600, (secs % 3600) / 60),
    }
}

/// A command's first line of output, or why there isn't one.
async fn run(program: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = tokio::process::Command::new(program);
    command.args(args).kill_on_drop(true);
    match tokio::time::timeout(COMMAND_TIMEOUT, command.output()).await {
        Err(_) => Err("timed out".to_string()),
        Ok(Err(e)) => Err(format!("couldn't run: {e}")),
        Ok(Ok(out)) if !out.status.success() => Err(format!("failed ({})", out.status)),
        Ok(Ok(out)) => {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            Ok(text)
        }
    }
}

/// The config file as Diagnostics lines: every key but `token`, flat,
/// and the `[[repo]]` list as what it holds rather than what it names.
fn config_summary(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return vec!["No config file".to_string()];
    };
    let table: toml::Table = match text.parse() {
        Ok(table) => table,
        Err(_) => return vec!["Unreadable TOML".into()],
    };
    let mut lines = Vec::new();
    for (key, value) in &table {
        match key.as_str() {
            "token" => lines.push("token: set (not shown)".to_string()),
            "repo" => lines.push(repo_summary(value)),
            "forge" => {
                for (i, provider) in value
                    .get("providers")
                    .and_then(toml::Value::as_table)
                    .into_iter()
                    .flat_map(|p| p.values())
                    .enumerate()
                {
                    let kind = provider
                        .get("kind")
                        .and_then(toml::Value::as_str)
                        .filter(|s| {
                            matches!(
                                *s,
                                "github"
                                    | "gitlab"
                                    | "bitbucket_cloud"
                                    | "bitbucket_data_center"
                                    | "local"
                            )
                        })
                        .unwrap_or("unknown");
                    lines.push(format!(
                        "forge account {}: {kind}, auth {}, access {}, TLS {}",
                        i + 1,
                        provider.get("auth").is_some(),
                        provider.get("access").is_some(),
                        provider.get("tls").is_some()
                    ));
                }
            }
            "github_host" => lines.push("Enterprise host configured".into()),
            "knowledge" => lines.push(format!(
                "knowledge: {} sources",
                value.as_array().map_or(0, Vec::len)
            )),
            _ => flatten(key, value, &mut lines),
        }
    }
    lines
}

fn flatten(prefix: &str, value: &toml::Value, lines: &mut Vec<String>) {
    match value {
        _ if prefix.split('.').any(|part| {
            matches!(
                part,
                "token"
                    | "token_command"
                    | "header_command"
                    | "headers_json_command"
                    | "env"
                    | "env_commands"
            )
        }) =>
        {
            lines.push(format!("{prefix}: set (not shown)"));
        }
        toml::Value::Table(table) => {
            for (key, value) in table {
                flatten(&format!("{prefix}.{key}"), value, lines);
            }
        }
        other => lines.push(format!("`{prefix} = {other}`")),
    }
}

fn repo_summary(value: &toml::Value) -> String {
    let Some(repos) = value.as_array() else {
        return "repo: not a list".to_string();
    };
    let tables: Vec<&toml::Table> = repos.iter().filter_map(|r| r.as_table()).collect();
    let hosted = tables
        .iter()
        .filter(|t| t.contains_key("github") || (t.contains_key("forge") && t.contains_key("path")))
        .count();
    let rooted = tables
        .iter()
        .filter(|t| {
            t.contains_key("root")
                || t.get("roots")
                    .and_then(|r| r.as_array())
                    .is_some_and(|r| !r.is_empty())
        })
        .count();
    let trusted = tables
        .iter()
        .filter(|t| t.get("trust").and_then(|v| v.as_bool()) == Some(true))
        .count();
    let work = tables.iter().filter(|t| t.contains_key("work")).count();
    format!(
        "repo: {} entries, {hosted} on a forge, {rooted} with a root, {trusted} with trust, {work} with [repo.work]",
        tables.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn a_distribution_is_named_as_os_release_names_it() {
        assert_eq!(
            os_name("NAME=\"Manjaro Linux\"\nPRETTY_NAME=\"Manjaro Linux\"\nBUILD_ID=rolling\n"),
            "Manjaro Linux"
        );
        assert_eq!(
            os_name("NAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\n"),
            "Ubuntu 24.04.1 LTS"
        );
        assert_eq!(
            os_name("NAME=Fedora\nVERSION_ID=42\n"),
            "Fedora 42",
            "no pretty name"
        );
        assert_eq!(os_name("NAME=Alpine\nPRETTY_NAME=\n"), "Alpine");
        assert_eq!(os_name(""), "Linux");
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn a_session_is_its_display_server_and_desktop() {
        assert_eq!(session(Some("x11"), false, true, Some("XFCE")), "X11, XFCE");
        assert_eq!(
            session(Some("wayland"), true, true, Some("ubuntu:GNOME")),
            "Wayland, ubuntu/GNOME"
        );
        assert_eq!(
            session(None, true, true, None),
            "Wayland",
            "the socket says so"
        );
        assert_eq!(session(Some("tty"), false, true, Some("KDE")), "X11, KDE");
        assert_eq!(session(None, false, false, None), "unknown");
    }

    #[test]
    fn feedback_redacts_qualified_and_bare_private_repo_paths() {
        let mut secrets = Secrets::default();
        for key in [
            "github.com/Acme/Private",
            "gitlab.example/team/subgroup/service",
            "github.com/example/secret-",
        ] {
            add_repo_spellings(&mut secrets.repos, &key.parse().unwrap());
        }
        let (text, count) = feedback::redact(
            "github.com/acme/private /repos/Acme/Private/issues gitlab.example/team/subgroup/service team/subgroup/service example/secret-.",
            &secrets,
        );
        assert_eq!(text, "‹repo› /repos/‹repo›/issues ‹repo› ‹repo› ‹repo›.");
        assert_eq!(count, 5);
    }

    #[test]
    fn versions_come_out_of_version_lines() {
        assert_eq!(
            version_number("2.1.230 (Claude Code)").as_deref(),
            Some("2.1.230")
        );
        assert_eq!(
            version_number("codex-cli 0.160.0").as_deref(),
            Some("0.160.0")
        );
        assert_eq!(
            version_number("rust-analyzer 1.97.0 (abc 2026-08-01)").as_deref(),
            Some("1.97.0")
        );
        assert_eq!(version_number("none"), None);
    }

    #[test]
    fn configured_gateway_credentials_are_scrubbed_without_corrupting_the_report() {
        let config = perch_core::Config::parse(
            r#"
            [agent]
            env_passthrough = ["CORP_HEADERS"]
            [agent.env]
            ANTHROPIC_CUSTOM_HEADERS = "Authorization: Bearer static-opaque\nX-Other: other-opaque"
            NO_COLOR = "1"
        "#,
        )
        .unwrap();
        let environ = [
            ("OPENAI_API_KEY".into(), "ambient-opaque".into()),
            ("AnThRoPiC_Auth_ToKeN".into(), "claude-opaque".into()),
            (
                "corp_headers".into(),
                "Authorization: Basic passthrough-opaque".into(),
            ),
        ];
        let secrets = Secrets {
            exact: configured_secrets(&config, environ.into_iter()),
            home: Some("/home/fixture".into()),
            ..Default::default()
        };
        let (clean, count) = feedback::redact("HTTP 401: exit 1 /home/fixture/log dev on: ambient-opaque claude-opaque static-opaque other-opaque passthrough-opaque", &secrets);
        assert_eq!(count, 5);
        assert_eq!(
            clean,
            "HTTP 401: exit 1 ~/log dev on: ‹redacted› ‹redacted› ‹redacted› ‹redacted› ‹redacted›"
        );
        assert_eq!(feedback::redact(&clean, &secrets), (clean, 0));
    }

    #[tokio::test]
    async fn feedback_scrubs_custom_forge_and_gateway_secrets_and_omits_helper_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let text = r#"
            [forge.providers.lab]
            kind = "gitlab"
            host = "internal.example"
            api_url = "https://api.corporate.example/api/v4"
            graphql_url = "https://queries.corporate.example/api/graphql"
            owners = ["team","private-department"]
            [forge.providers.lab.tls]
            ca_cert = "/private/certs/forge-ca.pem"
            [forge.providers.lab.auth]
            token = "private-static-value"
            token_command = ["my-login", "private-helper-argument"]
            token_env = ["PERCH_FEEDBACK_TEST_CUSTOM_NAME"]
            [forge.providers.rejected-office]
            kind = "gitlab"
            host = "discarded.example:8443"
            api_url = "invalid"
            [[repo]]
            forge = "rejected-office"
            path = "discarded-team/project"
            [forge.providers.bucket]
            kind = "bitbucket_cloud"
            host = "bitbucket.org"
            [forge.providers.bucket.auth]
            basic_username = "repo"
            [forge.providers.corp]
            kind = "bitbucket_data_center"
            host = "bitbucket:7990"
            [[knowledge]]
            dir = "corporate-handbook"
            repos = ["internal.example/team/private", "undisclosed.example/private/rejected"]
            [[repo]]
            forge = "lab"
            path = "team/private"
            [agent.env_commands]
            GATEWAY = ["printf", "private-dynamic-value"]
        "#;
        let path = dir.path().join("config.toml");
        std::fs::write(&path, text).unwrap();
        std::fs::write(
            dir.path().join("credentials.toml"),
            "[forge.lab]\ntoken = 'private-saved-value'",
        )
        .unwrap();
        let (_, loaded) = super::super::settings::read(&path).unwrap();
        let knowledge_warning = loaded
            .warnings
            .iter()
            .find(|warning| warning.contains("skipped repo"))
            .expect("rejected knowledge repository warning")
            .clone();
        let config = loaded.config;
        let named = [(
            "PERCH_FEEDBACK_TEST_CUSTOM_NAME".into(),
            "rotating-opaque-value".into(),
        )];
        let exact = configured_secrets(&config, named.into_iter());
        assert!(exact.iter().any(|value| value == "rotating-opaque-value"));
        assert!(exact.iter().any(|value| value == "private-saved-value"));
        let summary = config_summary(&path).join("\n");
        for value in [
            "private-saved-value",
            "private-helper-argument",
            "private-static-value",
            "private-dynamic-value",
            "team/private",
        ] {
            assert!(!summary.contains(value));
        }
        let (ctx, _) = super::super::tests::ctx(dir.path(), "http://127.0.0.1:1", &[]);
        ctx.replace_config(config);
        let private = secrets(&ctx);
        let fixture = "Bitbucket at https://bitbucket.org. Its host=bitbucket:7990 and username=repo do not name every repo.";
        let expected = "Bitbucket at https://bitbucket.org. Its host=‹repo› and username=‹repo› do not name every repo.";
        assert_eq!(feedback::redact(fixture, &private), (expected.into(), 2));
        assert_eq!(feedback::redact(expected, &private), (expected.into(), 0));
        let (clean, count) = feedback::redact(&knowledge_warning, &private);
        assert_eq!(count, 1);
        assert_eq!(clean, "config.toml: configuration entry omitted");
        assert_eq!(feedback::redact(&clean, &private), (clean, 0));

        for value in [
            "internal.example",
            "private-department",
            "api.corporate.example",
            "queries.corporate.example",
            "/private/certs/forge-ca.pem",
            "corporate-handbook",
        ] {
            assert!(
                !summary.contains(value),
                "{value} appeared in the structural summary"
            );
            let context = format!("directory={value}");
            let (redacted, count) = feedback::redact(&context, &private);
            assert!(
                count > 0 && redacted == "directory=‹repo›",
                "diagnostics retained {value}"
            );
        }
        for value in [
            "discarded.example",
            "discarded.example:8443",
            "discarded-team/project",
            "[forge.providers.rejected-office]",
        ] {
            assert!(!feedback::redact(value, &private).0.contains(value));
        }
        assert_eq!(
            feedback::redact("GitHub to GitLab migration", &private).1,
            0
        );
        let env =
            crate::providers::agent_env_config(&ctx.config(), perch_agent::Backend::ClaudeCode);
        env.resolve_async().await.unwrap();
        let (clean, _) = feedback::redact(
            "private-static-value private-saved-value private-dynamic-value internal.example/team/private",
            &secrets(&ctx),
        );
        assert!(!clean.contains("private"));
    }

    #[test]
    fn the_config_loses_its_token_and_its_repositories_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
token = "ghp_secret"
[agent]
model = "sonnet"
[[repo]]
github = "acme/rocket"
root = "~/Code/rocket"
trust = true
[[repo]]
forge = "lab"
path = "acme/private-side"
roots = ["~/Code/side"]
[repo.work]
paths = ["/tmp"]
"#,
        )
        .unwrap();
        let lines = config_summary(&path).join("\n");
        assert!(!lines.contains("ghp_secret"), "{lines}");
        assert!(!lines.contains("acme"), "{lines}");
        assert!(!lines.contains("rocket"), "{lines}");
        assert!(lines.contains("token: set (not shown)"), "{lines}");
        assert!(lines.contains("`agent.model = \"sonnet\"`"), "{lines}");
        assert!(
            lines.contains(
                "repo: 2 entries, 2 on a forge, 2 with a root, 1 with trust, 1 with [repo.work]"
            ),
            "{lines}"
        );
    }

    #[test]
    fn a_toolchain_pin_names_its_channel() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(toolchain_pin(dir.path()), "none");
        std::fs::write(
            dir.path().join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"1.97.0\"\n",
        )
        .unwrap();
        assert_eq!(toolchain_pin(dir.path()), "1.97.0 (rust-toolchain.toml)");
    }

    #[test]
    fn binaries_say_where_they_came_from() {
        assert_eq!(
            binary_source(Path::new(
                "/Users/a/.rustup/toolchains/1.97.0-aarch64-apple-darwin/bin/rust-analyzer"
            )),
            "the checkout's toolchain"
        );
        assert_eq!(
            binary_source(Path::new("/Users/a/.cargo/bin/rust-analyzer")),
            "cargo's bin directory"
        );
        assert_eq!(
            binary_source(Path::new("/opt/homebrew/bin/rust-analyzer")),
            "PATH"
        );
    }

    #[test]
    fn problem_line_keeps_colon_detail_and_marks_seed() {
        let problem = Problem {
            at: "2026-11-23T17:42:42Z".parse().unwrap(),
            tone: crate::feedback::Tone::Warning,
            text:
                "rust-analyzer: invalid config value:\ncheck/overrideCommand: unexpected field\n;"
                    .into(),
        };
        let line = problem_line(&problem, Some(&problem));
        assert!(
            line.ends_with(
                "warning: rust-analyzer: invalid config value: check/overrideCommand: unexpected field (reported)"
            ),
            "{line}"
        );
    }

    #[tokio::test]
    async fn a_command_that_hangs_times_out() {
        let started = std::time::Instant::now();
        let result = run(Path::new("sleep"), &["30"]).await;
        assert_eq!(result, Err("timed out".to_string()));
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
