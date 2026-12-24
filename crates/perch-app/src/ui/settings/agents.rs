//! Agents: the default model, then a card for each CLI with its
//! executable, models, default effort, concurrent run limit, and (where the
//! CLI has an OS sandbox) its sandbox toggle.
//!
//! Two configs meet here. What the file says (`Page::with_config`) is what
//! the boxes hold, binaries as typed. What Perch found on this machine
//! (`AppState::agent`) is what the descriptions report and what the model
//! dropdown offers, as the composer's picker does.

use std::path::Path;

use floem::prelude::*;
use floem::reactive::Memo;
use perch_agent::{Backend, Effort};
use perch_core::{AgentBackend, AgentConfig, Setting};

use super::controls::{dropdown, list_line, select, setting_text, split_list, toggle};
use super::{Group, Page, Row};
use crate::icons::SidebarIcon;
use crate::review::threads::{effort_menu, model_groups, model_label, picker_model, speed_menu};
use crate::ui::menu::{Item, Menu};

/// The limits on runs at once offered, besides the file's own.
const MOST_RUNS: usize = 8;
/// Leave room for the provider and effort beside the model.
const MODEL_WIDTH: f64 = 284.0;

pub(super) fn groups(page: &Page) -> Vec<Group> {
    let defaults = vec![
        model(page),
        aux_model(page, AuxKind::Summary),
        auto_summarize_inbox(page),
        aux_model(page, AuxKind::ReviewConsolidation),
    ];
    let mut groups = vec![Group::new("Defaults", defaults)];
    groups.extend(AgentBackend::ALL.into_iter().map(|backend| {
        let mut rows = vec![
            binary(page, backend),
            models(page, backend),
            effort(page, backend),
            concurrent_runs(page, backend),
        ];
        if backend != AgentBackend::OpenCode {
            rows.push(sandbox(page, backend));
        }
        Group::new(title(backend), rows)
    }));
    groups
}

fn title(backend: AgentBackend) -> &'static str {
    match backend {
        AgentBackend::Claude => "Claude Code",
        AgentBackend::Codex => "Codex",
        AgentBackend::Gemini => "Gemini (Antigravity)",
        AgentBackend::OpenCode => "OpenCode",
    }
}

/// The word a row's name and its control's debug name use for a backend.
fn slug(backend: AgentBackend) -> &'static str {
    match backend {
        AgentBackend::Claude => "claude",
        AgentBackend::Codex => "codex",
        AgentBackend::Gemini => "gemini",
        AgentBackend::OpenCode => "opencode",
    }
}

/// Where the file keeps a backend's keys, as `present_keys` names them.
fn table(backend: AgentBackend) -> &'static str {
    match backend {
        AgentBackend::Claude => "agent",
        AgentBackend::Codex => "agent.codex",
        AgentBackend::Gemini => "agent.gemini",
        AgentBackend::OpenCode => "agent.opencode",
    }
}

/// A backend's executable and models in `agent`.
fn parts(agent: &AgentConfig, backend: AgentBackend) -> (&str, Option<&str>, &[String]) {
    match backend {
        AgentBackend::Claude => (
            &agent.binary,
            agent.binary_version.as_deref(),
            &agent.models,
        ),
        AgentBackend::Codex => (
            &agent.codex.binary,
            agent.codex.binary_version.as_deref(),
            &agent.codex.models,
        ),
        AgentBackend::OpenCode => (
            &agent.opencode.binary,
            agent.opencode.binary_version.as_deref(),
            &agent.opencode.models,
        ),
        AgentBackend::Gemini => (
            &agent.gemini.binary,
            agent.gemini.binary_version.as_deref(),
            &agent.gemini.models,
        ),
    }
}

/// Whether `backend`'s executable was found on the engine's host.
///
/// A full path typed in `config.toml` stays as typed whether it exists or not;
/// on a remote host, discovery records `binary_version` when running it
/// succeeded.
fn cli_found(
    place: &crate::remote::Place,
    file: &AgentConfig,
    discovered: &AgentConfig,
    backend: AgentBackend,
) -> bool {
    let typed = parts(file, backend).0;
    let (binary, version, _) = parts(discovered, backend);
    let path = Path::new(binary);
    let there = if place.host().is_some() {
        version.is_some()
    } else {
        path.is_file()
    };
    path.is_absolute() && (binary != typed || there)
}

fn opencode_version_supported(discovered: &AgentConfig) -> bool {
    discovered
        .opencode
        .binary_version
        .as_deref()
        .and_then(perch_agent::CliVersion::parse)
        .is_some_and(|v| v >= perch_agent::MIN_OPENCODE_VERSION)
}

/// What Perch found for a backend: where its executable is and which
/// version, or that it isn't there. Discovery turns a name it finds into
/// the full path; one it doesn't find keeps the name as typed.
pub(super) fn found(page: &Page, backend: AgentBackend) -> String {
    let place = page.state.place.get();
    page.with_config(|file| {
        page.state.agent.with(|agent| {
            // The agent config before discovery has said anything.
            if *agent == AgentConfig::default() {
                return "Looking for it…".to_string();
            }
            let (binary, version, _) = parts(agent, backend);
            if cli_found(&place, &file.agent, agent, backend) {
                let path = Path::new(binary);
                match version {
                    Some(version) => format!("Found {}, {version}.", place.tilde(path)),
                    None => format!("Found {}.", place.tilde(path)),
                }
            } else {
                format!("Not found as {binary}. Give its full path if it isn't on PATH.")
            }
        })
    })
}

fn model(page: &Page) -> Row {
    let control = {
        let page = page.clone();
        move || {
            let (label_page, menu_page, enabled) = (page.clone(), page.clone(), page.clone());
            select(
                move || label_page.with_config(|c| model_label(&c.agent.model)),
                move || model_menu(&menu_page),
                move || enabled.writable(),
                "settings-agent-model",
            )
            .style(|s| s.width(MODEL_WIDTH))
            .into_any()
        }
    };
    Row::new(
        "agent-model",
        "Default model",
        || "What a new conversation or run starts on.".to_string(),
        control,
    )
    .keywords(&[
        "model",
        "claude",
        "codex",
        "gemini",
        "opencode",
        "agent.model",
    ])
    .reset("agent.model", Setting::AgentModel(None))
}

/// The models Perch found, a section for each agent as the composer's
/// picker has them, and the file's own model at the end when none of them
/// is it.
fn model_menu(page: &Page) -> Menu {
    let current = page.with_config(|c| c.agent.model.clone());
    let offered = page.state.agent.with(model_groups);
    let mut listed = false;
    let mut menu = Menu::new();
    for group in offered {
        menu = menu.separator();
        for (backend, model) in group {
            let checked = model == current;
            listed |= checked;
            let write = page.clone();
            menu = menu.item(model_label(&model), move |item| {
                item.checked(checked)
                    .detail(backend.label())
                    .action(move || write.write(Setting::AgentModel(Some(model.clone()))))
            });
        }
    }
    if !listed {
        menu = menu.separator().item(model_label(&current), |item| {
            item.checked(true)
                .enabled(false)
                .note("Not offered: its agent wasn't found")
        });
    }
    menu
}

fn is_summary_off(model: &str) -> bool {
    let model = model.trim();
    model.is_empty() || model.eq_ignore_ascii_case("off") || model.eq_ignore_ascii_case("none")
}

/// Why an empty-catalog CLI cannot offer choices in the summary menu, and
/// whether it can still run an explicitly configured summary model.
fn summary_empty_catalog_reason(
    place: &crate::remote::Place,
    file: &AgentConfig,
    discovered: &AgentConfig,
    backend: AgentBackend,
) -> (&'static str, bool) {
    if !cli_found(place, file, discovered, backend) {
        ("Unavailable on this host", false)
    } else if backend == AgentBackend::OpenCode && !opencode_version_supported(discovered) {
        ("Requires OpenCode 2.3.0+", false)
    } else {
        ("No models found", true)
    }
}

/// Which background helper model setting a control edits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AuxKind {
    Summary,
    ReviewConsolidation,
}

impl AuxKind {
    fn fields(self, agent: &AgentConfig) -> (Option<&str>, Option<&str>, Option<&str>) {
        match self {
            Self::Summary => (
                agent.summary_provider.as_deref(),
                agent.summary_model.as_deref(),
                agent.summary_effort.as_deref(),
            ),
            Self::ReviewConsolidation => (
                agent.review_consolidation_provider.as_deref(),
                agent.review_consolidation_model.as_deref(),
                agent.review_consolidation_effort.as_deref(),
            ),
        }
    }

    fn model_settings(self, provider: Option<&str>, model: Option<&str>) -> Vec<Setting> {
        match self {
            Self::Summary => vec![
                Setting::AgentSummaryProvider(provider.map(str::to_owned)),
                Setting::AgentSummaryModel(model.map(str::to_owned)),
            ],
            Self::ReviewConsolidation => vec![
                Setting::AgentReviewConsolidationProvider(provider.map(str::to_owned)),
                Setting::AgentReviewConsolidationModel(model.map(str::to_owned)),
            ],
        }
    }

    fn effort_setting(self, effort: Option<String>) -> Setting {
        match self {
            Self::Summary => Setting::AgentSummaryEffort(effort),
            Self::ReviewConsolidation => Setting::AgentReviewConsolidationEffort(effort),
        }
    }

    fn off_detail(self) -> &'static str {
        match self {
            Self::Summary => "Keep original",
            Self::ReviewConsolidation => "Heuristic only",
        }
    }
}

/// The single choice shown for a background helper's provider/model keys.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AuxChoice<'a> {
    Auto,
    Off,
    Cli {
        provider: &'a str,
        model: Option<&'a str>,
    },
}

impl<'a> AuxChoice<'a> {
    fn configured(kind: AuxKind, file: &'a AgentConfig, discovered: &AgentConfig) -> Self {
        let (raw_provider, raw_model, _) = kind.fields(file);
        let model = raw_model.map(str::trim);
        if model.is_some_and(is_summary_off) {
            return Self::Off;
        }
        let provider = match raw_provider.map(str::trim) {
            Some(id) => AgentBackend::parse(id).map_or(id, |backend| backend.name()),
            // Older files can name just the model. Follow the engine's routing.
            None => match model {
                Some(model) => discovered.backend_of(model),
                None => return Self::Auto,
            },
        };
        Self::Cli { provider, model }
    }

    fn keys(self) -> (Option<&'a str>, Option<&'a str>) {
        match self {
            Self::Auto => (None, None),
            Self::Off => (None, Some("off")),
            Self::Cli { provider, model } => (Some(provider), model),
        }
    }

    /// Use the file's choices with the catalog from the engine. On a remote
    /// host only discovery can tell us whether an explicit CLI is installed.
    fn resolve(
        self,
        kind: AuxKind,
        place: &crate::remote::Place,
        file: &AgentConfig,
        discovered: &AgentConfig,
    ) -> Option<(Backend, String, Effort)> {
        let (provider, _, effort) = kind.fields(file);
        match self {
            Self::Off => return None,
            Self::Cli {
                provider: id,
                model: Some(model),
            } => {
                let backend = Backend::parse(id)?;
                if discovered.models_for(id).is_empty() {
                    let (_, usable) = summary_empty_catalog_reason(
                        place,
                        file,
                        discovered,
                        AgentBackend::parse(id)?,
                    );
                    if provider.is_none() || !usable {
                        return None;
                    }
                }
                let effort = effort
                    .and_then(Effort::parse)
                    .unwrap_or_default()
                    .nearest_for(discovered, backend, model);
                return Some((backend, model.to_owned(), effort));
            }
            _ => {}
        }
        // Both global and per-CLI Auto follow the same resolver as the run.
        let mut auto = discovered.clone();
        match kind {
            AuxKind::Summary => {
                auto.summary_provider = provider.map(str::to_owned);
                auto.summary_model = None;
                auto.summary_effort = effort.map(str::to_owned);
                perch_engine::backend::resolve_summary_model(&auto)
            }
            AuxKind::ReviewConsolidation => {
                auto.review_consolidation_provider = provider.map(str::to_owned);
                auto.review_consolidation_model = None;
                auto.review_consolidation_effort = effort.map(str::to_owned);
                perch_engine::backend::resolve_review_consolidation_model(&auto)
            }
        }
    }

    fn label(self, resolved_model: Option<&str>) -> String {
        if self == Self::Off {
            return "Off".into();
        }
        let (provider, model) = self.keys();
        let label = match model {
            Some(model) => model_label(model),
            None => resolved_model
                .map(|model| format!("Auto ({})", model_label(model)))
                .unwrap_or_else(|| "Auto".into()),
        };
        let Some(id) = provider else { return label };
        let cli = match AgentBackend::parse(id) {
            Some(backend) => title(backend),
            None => id,
        };
        if cli.is_empty() {
            format!("{label} · (unavailable)")
        } else if resolved_model.is_none() {
            format!("{label} · {cli} (unavailable)")
        } else {
            format!("{label} · {cli}")
        }
    }

    fn settings(self, kind: AuxKind) -> Vec<Setting> {
        let (provider, model) = self.keys();
        kind.model_settings(provider, model)
    }
}

fn aux_model(page: &Page, kind: AuxKind) -> Row {
    let (name, title, description, keys) = match kind {
        AuxKind::Summary => (
            "agent-summary-model",
            "Summary model",
            "Model and effort for summarizing PRs, merge requests, and issues.",
            [
                "agent.summary_provider",
                "agent.summary_model",
                "agent.summary_effort",
            ],
        ),
        AuxKind::ReviewConsolidation => (
            "agent-review-consolidation-model",
            "Review consolidation model",
            "Model and effort for grouping and ranking duplicate findings.",
            [
                "agent.review_consolidation_provider",
                "agent.review_consolidation_model",
                "agent.review_consolidation_effort",
            ],
        ),
    };
    let page = page.clone();
    let row = Row::new(
        name,
        title,
        move || description.into(),
        move || {
            let (label_page, menu_page, enabled) = (page.clone(), page.clone(), page.clone());
            let face = Memo::new(move |_| aux_model_label(&label_page, kind));
            let effort = Memo::new(move |_| face.with(|(_, effort)| effort.clone()));
            super::controls::select_with_detail(
                move || face.with(|(model, _)| model.clone()),
                Some(effort),
                move || aux_model_menu(&menu_page, kind),
                move || enabled.writable(),
                format!("settings-{name}"),
            )
            .style(|s| s.width(MODEL_WIDTH))
            .into_any()
        },
    )
    .keywords(&keys)
    .keywords(&[
        "model",
        "provider",
        "cli",
        "claude",
        "codex",
        "gemini",
        "opencode",
        "astra",
        "neon",
        "opus",
        "speed",
        "fast",
        "effort",
        "reasoning",
    ])
    .reset_with(
        move |page| keys.iter().any(|key| page.present(key)),
        move |page| {
            let mut settings = AuxChoice::Auto.settings(kind);
            settings.push(kind.effort_setting(None));
            page.write_settings(settings);
        },
    );
    match kind {
        AuxKind::Summary => row.keywords(&["rewrite", "description", "pull request"]),
        AuxKind::ReviewConsolidation => {
            row.keywords(&["dedup", "dedupe", "duplicate", "rank", "merge"])
        }
    }
}

/// `[agent] auto_summarize_inbox`: off unless the file says `true`. Turned back
/// off, the key comes out of the file.
fn auto_summarize_inbox(page: &Page) -> Row {
    let desc_page = page.clone();
    let control = {
        let page = page.clone();
        move || {
            let (on_page, enabled, write) = (page.clone(), page.clone(), page.clone());
            toggle(
                move || on_page.with_config(|c| c.agent.auto_summarize_inbox),
                move || enabled.writable(),
                move |on| write.write(Setting::AgentAutoSummarizeInbox(on.then_some(true))),
                "settings-agent-auto-summarize-inbox",
            )
            .into_any()
        }
    };
    Row::new(
        "agent-auto-summarize-inbox",
        "Auto-summarize inbox",
        move || {
            let off = desc_page
                .with_config(|c| c.agent.summary_model.as_deref().is_some_and(is_summary_off));
            if off {
                "Automatically summarize open unread inbox items, and re-summarize read open PRs \
                 when the forge reports a diff size change (at most once every 5 minutes per \
                 item). Uses your summary model in the background and creates bare clones for PR \
                 repositories you haven't opened yet. No effect while Summary model is Off."
                    .to_string()
            } else {
                "Automatically summarize open unread inbox items, and re-summarize read open PRs \
                 when the forge reports a diff size change (at most once every 5 minutes per \
                 item). Uses your summary model in the background and creates bare clones for PR \
                 repositories you haven't opened yet."
                    .to_string()
            }
        },
        control,
    )
    .keywords(&[
        "auto",
        "summarize",
        "resummarize",
        "re-summarize",
        "summary",
        "inbox",
        "background",
        "poll",
        "refresh",
        "agent.auto_summarize_inbox",
    ])
    .reset(
        "agent.auto_summarize_inbox",
        Setting::AgentAutoSummarizeInbox(None),
    )
}

fn aux_model_label(page: &Page, kind: AuxKind) -> (String, String) {
    let place = page.state.place.get();
    page.with_config(|file| {
        page.state.agent.with(|agent| {
            let choice = AuxChoice::configured(kind, &file.agent, agent);
            let resolved = choice.resolve(kind, &place, &file.agent, agent);
            let model = resolved.as_ref().map(|(_, model, _)| model.as_str());
            let label = choice.label(model);
            let effort = resolved
                .filter(|(backend, model, _)| agent.has_efforts_for(backend.name(), model))
                .map(|(_, _, effort)| effort.label().to_string())
                .unwrap_or_default();
            (label, effort)
        })
    })
}

fn aux_model_menu(page: &Page, kind: AuxKind) -> Menu {
    let place = page.state.place.get();
    page.with_config(|file| {
        page.state.agent.with(|agent| {
            aux_choices(
                page,
                kind,
                &place,
                &file.agent,
                agent,
                AuxChoice::configured(kind, &file.agent, agent),
            )
        })
    })
}

fn aux_choices(
    page: &Page,
    kind: AuxKind,
    place: &crate::remote::Place,
    file: &AgentConfig,
    agent: &AgentConfig,
    current: AuxChoice<'_>,
) -> Menu {
    let option = |item: Item, choice: AuxChoice<'_>| {
        let write = page.clone();
        let settings = choice.settings(kind);
        item.checked(current == choice)
            .action(move || write.write_settings(settings.clone()))
    };
    let mut menu = Menu::new()
        .item("Auto", |item| {
            let order = perch_engine::backend::AUX_MODEL_ORDER.map(|(_, name)| name);
            option(item, AuxChoice::Auto).detail(order.join(" → "))
        })
        .item("Off", |item| {
            option(item, AuxChoice::Off).detail(kind.off_detail())
        })
        .separator();

    let (selected_provider, selected_model) = current.keys();
    let mut unlisted_reason = selected_provider.map(|_| "Unknown CLI");
    for backend in AgentBackend::ALL {
        let provider = backend.name();
        let maker = Backend::parse(provider).expect("built-in agent backend");
        let models = agent.models_for(provider);
        menu = menu.submenu(title(backend), |sub| {
            let sub = sub.icon(SidebarIcon::Agent(maker));
            if models.is_empty() {
                let (reason, _) = summary_empty_catalog_reason(place, file, agent, backend);
                if selected_provider == Some(provider) {
                    unlisted_reason = Some(reason);
                }
                return sub.enabled(false).detail(reason);
            }
            let choice = |model| AuxChoice::Cli { provider, model };
            let selected = selected_model.filter(|m| {
                selected_provider == Some(provider) && models.iter().any(|offered| offered == m)
            });
            let base = selected.map(|model| picker_model(agent, maker, model));
            let mut sub = sub
                .item("Auto", |item| {
                    option(item, choice(None)).detail("CLI default")
                })
                .separator();
            for model in models {
                if is_summary_off(model) || picker_model(agent, maker, model) != model {
                    continue;
                }
                // Reselecting the checked row keeps its speed.
                let value = selected.filter(|_| base == Some(model)).unwrap_or(model);
                sub = sub.item(model_label(model), |item| option(item, choice(Some(value))));
            }
            if selected_provider == Some(provider) {
                unlisted_reason = None;
                if let Some(model) = selected_model.filter(|_| selected.is_none()) {
                    sub = sub.separator().item(model_label(model), |item| {
                        item.checked(true)
                            .enabled(false)
                            .note("Outside the available model catalog")
                    });
                }
                sub = sub.detail(
                    base.or(selected_model)
                        .map(model_label)
                        .unwrap_or_else(|| "Auto".into()),
                );
            }
            sub
        });
    }
    let resolved = current.resolve(kind, place, file, agent);
    if let Some(reason) = unlisted_reason {
        let model = resolved.as_ref().map(|(_, model, _)| model.as_str());
        menu = menu.separator().item(current.label(model), |item| {
            item.checked(true).enabled(false).note(reason)
        });
    }
    let Some((backend, model, effort)) = resolved else {
        return menu;
    };
    // Speed lives in the model ID. Offering it for Auto would silently pin
    // today's model. Effort has its own key, so Auto can use it too.
    let speed = selected_model.and_then(|_| {
        let write = page.clone();
        speed_menu(agent, backend, &model, move |choice| {
            write.write_settings(kind.model_settings(Some(backend.name()), Some(&choice)));
        })
    });
    let write = page.clone();
    let set_effort = move |level: Option<Effort>| {
        if write.writable()
            && write.with_config(|c| !kind.fields(&c.agent).1.is_some_and(is_summary_off))
        {
            write.write(kind.effort_setting(level.map(|e| e.name().into())));
        }
    };
    let set_level = set_effort.clone();
    let levels = effort_menu(agent, backend, &model, effort, move |level| {
        set_level(Some(level));
    });
    if speed.is_some() || levels.is_some() {
        menu = menu.separator();
    }
    if let Some(speed) = speed {
        menu = menu.submenu("Speed", |_| speed);
    }
    if let Some(mut levels) = levels {
        if kind.fields(file).2.is_some() {
            let default = Effort::Medium.nearest_for(agent, backend, &model);
            levels = levels.separator().item("Reset effort", |item| {
                item.detail(default.label())
                    .action(move || set_effort(None))
            });
        }
        menu = menu.submenu("Effort", |_| levels);
    }
    menu
}

fn effort(page: &Page, backend: AgentBackend) -> Row {
    let key = format!("{}.effort", table(backend));
    let control = {
        let page = page.clone();
        move || {
            dropdown(
                &page,
                move |page| {
                    let current =
                        page.with_config(|c| c.agent.effort_for(backend.name()).to_string());
                    let mut offered: Vec<(String, String)> = perch_agent::Effort::ALL
                        .into_iter()
                        .map(|e| (e.label().to_string(), e.name().to_string()))
                        .collect();
                    match perch_agent::Effort::parse(&current) {
                        Some(e) => (offered, e.name().to_string()),
                        // A word Perch doesn't know, as the file has it.
                        None => {
                            offered.push((current.clone(), current.clone()));
                            (offered, current)
                        }
                    }
                },
                move |name| Setting::AgentEffort {
                    backend,
                    effort: Some(name),
                },
                format!("settings-{}-effort", slug(backend)),
            )
        }
    };
    Row::new(
        format!("{}-effort", slug(backend)),
        "Default effort",
        move || {
            format!(
                "How hard {} thinks, unless you pick otherwise.",
                title(backend)
            )
        },
        control,
    )
    .keywords(&[
        "effort",
        "thinking",
        "reasoning",
        slug(backend),
        "agent.effort",
    ])
    .reset(
        key,
        Setting::AgentEffort {
            backend,
            effort: None,
        },
    )
}

fn concurrent_runs(page: &Page, backend: AgentBackend) -> Row {
    let key = format!("{}.max_concurrent_runs", table(backend));
    let control = {
        let page = page.clone();
        move || {
            dropdown(
                &page,
                move |page| {
                    let current =
                        page.with_config(|c| c.agent.max_concurrent_runs_for(backend.name()));
                    let mut offered: Vec<usize> = (1..=MOST_RUNS).collect();
                    if !offered.contains(&current) {
                        offered.push(current);
                        offered.sort_unstable();
                    }
                    let offered = offered.into_iter().map(|n| (n.to_string(), n)).collect();
                    (offered, current)
                },
                move |n| Setting::AgentMaxConcurrentRuns {
                    backend,
                    runs: Some(n),
                },
                format!("settings-{}-runs", slug(backend)),
            )
        }
    };
    let description = format!(
        "How many {} runs go at the same time. The rest wait their turn.",
        title(backend)
    );
    Row::new(
        format!("{}-runs", slug(backend)),
        "Runs at once",
        move || description.clone(),
        control,
    )
    .keywords(&[
        "concurrent",
        "parallel",
        "queue",
        slug(backend),
        "max_concurrent_runs",
    ])
    .reset(
        key,
        Setting::AgentMaxConcurrentRuns {
            backend,
            runs: None,
        },
    )
}

fn binary(page: &Page, backend: AgentBackend) -> Row {
    let key = format!("{}.binary", table(backend));
    let control = {
        let page = page.clone();
        let key = key.clone();
        move || {
            let (value_page, write) = (page.clone(), page.clone());
            let key = key.clone();
            // Blank while the file doesn't name one: the placeholder says
            // what is looked for instead.
            setting_text(
                &page,
                move || {
                    if value_page.present(&key) {
                        value_page.with_config(|c| parts(&c.agent, backend).0.to_string())
                    } else {
                        String::new()
                    }
                },
                default_binary(backend),
                move |typed| {
                    let binary = typed.trim();
                    write.write(Setting::AgentBinary {
                        backend,
                        binary: (!binary.is_empty()).then(|| binary.to_string()),
                    })
                },
                format!("settings-{}-binary", slug(backend)),
            )
            .into_any()
        }
    };
    let described = page.clone();
    Row::new(
        format!("{}-binary", slug(backend)),
        "Executable",
        move || found(&described, backend),
        control,
    )
    .keywords(&["binary", "path", "cli", "install", "executable"])
    .reset(
        key,
        Setting::AgentBinary {
            backend,
            binary: None,
        },
    )
}

/// Per-agent `sandbox`: on unless the file says `false`. Turned back on, the
/// key comes out of the file.
fn sandbox(page: &Page, backend: AgentBackend) -> Row {
    let key = format!("{}.sandbox", table(backend));
    let control = {
        let page = page.clone();
        move || {
            let (on_page, enabled, write) = (page.clone(), page.clone(), page.clone());
            toggle(
                move || on_page.with_config(|c| c.agent.sandbox_for(backend.name())),
                move || enabled.writable(),
                move |on| {
                    write.write(Setting::AgentSandbox {
                        backend,
                        sandbox: (!on).then_some(false),
                    })
                },
                format!("settings-{}-sandbox", slug(backend)),
            )
            .into_any()
        }
    };
    let description = match backend {
        AgentBackend::Claude => {
            "Run Claude Code's commands in its sandbox (bubblewrap and socat on Linux). Turn \
             it off only where the machine is itself the boundary, such as a throwaway VM or \
             container. Off, Work asks before every command, and questions and reviews run \
             their read-only commands without that backstop."
        }
        AgentBackend::Codex => {
            "Run Codex's commands in its sandbox. Turn it off only where the machine is itself \
             the boundary, such as a throwaway VM or container. Off, Work asks before untrusted \
             commands, and questions and reviews run with full shell access (Codex has no \
             read-only command allowlist)."
        }
        AgentBackend::Gemini => {
            "Run Gemini's (agy) read-only commands in its terminal sandbox. Turn it off only \
             where the machine is itself the boundary, such as a container whose seccomp \
             filter blocks sethostname. Off, questions and reviews run their allowed read-only \
             commands without that backstop; Work always asks before each command."
        }
        AgentBackend::OpenCode => "",
    };
    Row::new(
        format!("{}-sandbox", slug(backend)),
        "Sandbox",
        move || description.to_string(),
        control,
    )
    .keywords(&[
        "sandbox",
        "bubblewrap",
        "bwrap",
        "socat",
        "sethostname",
        "container",
        "vm",
        slug(backend),
    ])
    .reset(
        key,
        Setting::AgentSandbox {
            backend,
            sandbox: None,
        },
    )
}

fn default_binary(backend: AgentBackend) -> &'static str {
    match backend {
        AgentBackend::Claude => "claude",
        AgentBackend::Codex => "codex",
        AgentBackend::Gemini => "agy",
        AgentBackend::OpenCode => "opencode",
    }
}

fn models(page: &Page, backend: AgentBackend) -> Row {
    let key = format!("{}.models", table(backend));
    let control = {
        let page = page.clone();
        let key = key.clone();
        move || {
            let (value_page, write) = (page.clone(), page.clone());
            let key = key.clone();
            setting_text(
                &page,
                move || {
                    if value_page.present(&key) {
                        value_page.with_config(|c| list_line(parts(&c.agent, backend).2))
                    } else {
                        String::new()
                    }
                },
                match backend {
                    AgentBackend::Claude => "fable, opus, sonnet, haiku",
                    AgentBackend::Codex => "Codex's catalog",
                    AgentBackend::Gemini => "agy's catalog",
                    AgentBackend::OpenCode => "OpenCode's catalog",
                },
                move |typed| {
                    let models = split_list(&typed);
                    write.write(Setting::AgentModels {
                        backend,
                        models: (!models.is_empty()).then_some(models),
                    })
                },
                format!("settings-{}-models", slug(backend)),
            )
            .into_any()
        }
    };
    let description = match backend {
        AgentBackend::Claude => "The models the picker offers, between commas.",
        AgentBackend::Codex => {
            "The models the picker offers, between commas. Left empty, Codex's own catalog."
        }
        AgentBackend::OpenCode => {
            "Provider/model IDs, between commas. Left empty, OpenCode's own catalog."
        }
        AgentBackend::Gemini => {
            "The models the picker offers, between commas. Left empty, agy's own catalog."
        }
    };
    Row::new(
        format!("{}-models", slug(backend)),
        "Models",
        move || description.to_string(),
        control,
    )
    .keywords(&["model", "list", "picker", "catalog"])
    .reset(
        key,
        Setting::AgentModels {
            backend,
            models: None,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::super::tests::{
        click, enter_in, goes_dark, open_on, pick, settle, shown, window, written,
    };
    use super::super::Section;
    use super::*;
    use floem::reactive::SignalUpdate;

    /// The agent config as discovery leaves it: Claude Code found by name,
    /// Codex with its catalog, agy nowhere.
    fn discovered() -> AgentConfig {
        let mut agent = AgentConfig {
            binary: "/usr/local/bin/claude".into(),
            binary_version: Some("2.1.3 (Claude Code)".into()),
            ..AgentConfig::default()
        };
        agent.codex.binary = "/opt/perch-test/codex".into();
        agent.codex.models = vec!["gpt-6.1-sol".into(), "gpt-5.5".into()];
        agent.gemini.models.clear();
        agent
    }

    const FILE: &str = "[agent]\nmodel = \"sonnet\"\neffort = \"max\"\n\n\
                        [agent.codex]\nbinary = \"/opt/perch-test/codex\"\n";

    fn summary_model_label(page: &Page) -> String {
        aux_model_label(page, AuxKind::Summary).0
    }

    fn summary_model_menu(page: &Page) -> Menu {
        aux_model_menu(page, AuxKind::Summary)
    }

    fn assert_summary_write(
        commands: &mut tokio::sync::mpsc::UnboundedReceiver<crate::backend::Command>,
        provider: Option<&str>,
        model: Option<&str>,
    ) {
        let batches: Vec<_> = super::super::tests::sent(commands)
            .into_iter()
            .filter_map(|command| match command {
                crate::backend::Command::WriteSettings(changes)
                | crate::backend::Command::WriteSettingsTracked { changes, .. } => Some(changes),
                _ => None,
            })
            .collect();
        assert_eq!(
            batches,
            [vec![
                Setting::AgentSummaryProvider(provider.map(str::to_owned)),
                Setting::AgentSummaryModel(model.map(str::to_owned)),
            ]],
        );
    }

    #[test]
    fn summary_model_submenus_keep_the_cli_with_each_model() {
        use super::super::tests::named;
        let (mut ui, state, mut commands) = window(
            1300.,
            2400.,
            "[agent]\nsummary_provider = 'codex'\nsummary_model = 'shared'\n",
        );
        let mut agent = discovered();
        agent.models.push("shared".into());
        agent.codex.models.push("shared".into());
        state.agent.set(agent);
        open_on(&mut ui, state, Section::Agents);
        assert!(shown(&ui, "settings-agent-summary-model"));
        assert!(!shown(&ui, "settings-row:agent-summary-provider"));

        let page = Page::new(state, std::rc::Rc::new(crate::backend::Backend::detached()));
        let menu = summary_model_menu(&page);
        assert!(menu
            .submenu_named("Claude Code")
            .unwrap()
            .outline()
            .contains(&"Shared".into()));
        assert!(menu
            .submenu_named("Codex")
            .unwrap()
            .outline()
            .contains(&"✓ Shared".into()));
        assert!(menu
            .outline()
            .iter()
            .any(|row| row.starts_with("(Gemini (Antigravity)")));
        assert_eq!(summary_model_label(&page), "Shared · Codex");

        for (cli, row, provider, model) in [
            ("Claude Code", "Shared", "claude-code", Some("shared")),
            ("Codex", "Shared", "codex", Some("shared")),
            ("Codex", "Auto", "codex", None),
        ] {
            pick(&mut ui, "settings-agent-summary-model", cli);
            // Both levels have an Auto row. Pick the one in this CLI's panel.
            let panel = named(ui.root_id(), "menu-panel:1").unwrap();
            let at = named(panel, &format!("menu-row:{row}"))
                .unwrap()
                .get_visual_rect_no_clip()
                .center();
            ui.click(at.x, at.y);
            settle(&mut ui);
            assert_summary_write(&mut commands, Some(provider), model);
        }
        for (row, model) in [("Auto", None), ("Off", Some("off"))] {
            pick(&mut ui, "settings-agent-summary-model", row);
            assert_summary_write(&mut commands, None, model);
        }
    }

    #[test]
    fn summary_reset_and_search_cover_provider_model_and_effort() {
        use super::super::tests::file;
        let (mut ui, state, mut commands) = window(1200., 2300., "");
        state.agent.set(discovered());
        open_on(&mut ui, state, Section::Agents);
        assert!(!shown(&ui, "settings-reset:agent-summary-model"));
        for settings in [
            "summary_provider = 'codex'",
            "summary_model = 'gpt-6.1-sol'",
            "summary_effort = 'high'",
            "summary_provider = 'legacy-account'\nsummary_model = 'custom'",
        ] {
            state
                .settings_file
                .set(Some(file(&format!("[agent]\n{settings}"))));
            settle(&mut ui);
            assert!(
                shown(&ui, "settings-reset:agent-summary-model"),
                "{settings}"
            );
            click(&mut ui, "settings-reset:agent-summary-model");
            assert_eq!(
                written(&mut commands),
                [
                    Setting::AgentSummaryProvider(None),
                    Setting::AgentSummaryModel(None),
                    Setting::AgentSummaryEffort(None),
                ]
            );
        }

        let page = Page::new(state, std::rc::Rc::new(crate::backend::Backend::detached()));
        for key in [
            "agent.summary_provider",
            "agent.summary_model",
            "agent.summary_effort",
        ] {
            let matched: Vec<_> = super::super::found(&page, &super::super::words(key))
                .into_iter()
                .flat_map(|(_, groups)| groups.into_iter().flat_map(|g| g.rows))
                .map(|row| row.name)
                .collect();
            assert_eq!(matched, ["agent-summary-model"]);
        }
    }

    #[test]
    fn summary_model_reflects_existing_config() {
        use super::super::tests::file;
        let (_ui, state, _commands) = window(800., 600., "");
        let mut agent = discovered();
        agent.models.push("shared".into());
        agent.codex.models.push("shared".into());
        agent.opencode.models.push("other-model".into());
        state.agent.set(agent);
        let page = Page::new(state, std::rc::Rc::new(crate::backend::Backend::detached()));
        assert!(summary_model_menu(&page)
            .outline()
            .contains(&"✓ Auto".into()));

        state
            .settings_file
            .set(Some(file("[agent]\nsummary_provider = 'codex'")));
        let menu = summary_model_menu(&page);
        assert!(menu.outline().contains(&"Auto".into()));
        assert!(menu
            .submenu_named("Codex")
            .unwrap()
            .outline()
            .contains(&"✓ Auto".into()));
        assert!(summary_model_label(&page).contains("Codex"));

        // Older configs with just a model still route the same way as the engine.
        state
            .settings_file
            .set(Some(file("[agent]\nsummary_model = 'shared'")));
        assert_eq!(summary_model_label(&page), "Shared · Claude Code");
        let menu = summary_model_menu(&page);
        assert!(menu
            .submenu_named("Claude Code")
            .unwrap()
            .outline()
            .contains(&"✓ Shared".into()));
        assert!(menu
            .submenu_named("Codex")
            .unwrap()
            .outline()
            .contains(&"Shared".into()));

        state.settings_file.set(Some(file(
            "[agent]\nsummary_provider = 'opencode'\nsummary_model = 'company/review-model'",
        )));
        assert_eq!(
            summary_model_label(&page),
            "company/review-model · OpenCode"
        );
        assert!(summary_model_menu(&page)
            .submenu_named("OpenCode")
            .unwrap()
            .outline()
            .contains(&"✓ (company/review-model)".into()));

        // An installed gateway can run its configured model with an empty catalog.
        state.agent.update(|agent| {
            agent.opencode.binary = "/opt/opencode".into();
            agent.opencode.binary_version = Some("2.3.0".into());
            agent.opencode.models.clear();
        });
        assert_eq!(
            summary_model_label(&page),
            "company/review-model · OpenCode"
        );
        assert!(summary_model_menu(&page)
            .outline()
            .contains(&"✓ (company/review-model · OpenCode)".into()));

        // OpenCode older than 2.3.0 cannot run summaries, even with an explicit model.
        state.agent.update(|agent| {
            agent.opencode.binary_version = Some("2.2.0".into());
        });
        assert_eq!(
            summary_model_label(&page),
            "company/review-model · OpenCode (unavailable)"
        );
        assert!(summary_model_menu(&page)
            .outline()
            .contains(&"✓ (company/review-model · OpenCode (unavailable))".into()));

        // A missing explicit absolute binary path is unavailable on this host.
        state.settings_file.set(Some(file(
            "[agent]\nsummary_provider = 'codex'\nsummary_model = 'custom-model'\n\
             [agent.codex]\nbinary = '/opt/perch-test/codex'\n",
        )));
        state.agent.update(|agent| {
            agent.codex.binary = "/opt/perch-test/codex".into();
            agent.codex.binary_version = None;
            agent.codex.models.clear();
        });
        assert_eq!(
            summary_model_label(&page),
            "Custom Model · Codex (unavailable)"
        );
        assert!(summary_model_menu(&page).submenu_named("Effort").is_none());

        // On a remote host, a discovered binary_version marks the explicit path available.
        state.place.set(crate::remote::Place::Host {
            host: "halo".into(),
            home: std::path::PathBuf::new(),
            data_root: std::path::PathBuf::new(),
        });
        state.agent.update(|agent| {
            agent.codex.binary_version = Some("codex 9".into());
        });
        assert_eq!(
            aux_model_label(&page, AuxKind::Summary),
            ("Custom Model · Codex".into(), "Medium".into())
        );
        assert!(summary_model_menu(&page).submenu_named("Effort").is_some());
        state.place.set(crate::remote::Place::ThisMac);

        // Model-only config without summary_provider is unavailable when the routed
        // CLI has an empty catalog, matching description_rewrite::summary_choice.
        state
            .settings_file
            .set(Some(file("[agent]\nsummary_model = 'mystery'\n")));
        state.agent.update(|agent| {
            agent.binary = "/usr/local/bin/claude".into();
            agent.models.clear();
        });
        assert_eq!(
            summary_model_label(&page),
            "Mystery · Claude Code (unavailable)"
        );

        state
            .settings_file
            .set(Some(file("[agent]\nsummary_provider = 'gemini'")));
        assert_eq!(
            summary_model_label(&page),
            "Auto · Gemini (Antigravity) (unavailable)"
        );

        state
            .settings_file
            .set(Some(file("[agent]\nsummary_provider = 'legacy-account'")));
        assert!(summary_model_label(&page).contains("legacy-account"));

        state.settings_file.set(Some(file(
            "[agent]\nsummary_provider = 'codex'\nsummary_model = ' NONE '",
        )));
        assert_eq!(summary_model_label(&page), "Off");
        assert!(summary_model_menu(&page)
            .outline()
            .contains(&"✓ Off".into()));
    }

    #[test]
    fn the_agents_say_what_was_found_and_offer_what_was_found() {
        let (mut harness, state, mut commands) = window(1400.0, 2600.0, FILE);
        let page = Page::new(state, std::rc::Rc::new(crate::backend::Backend::detached()));
        assert_eq!(found(&page, AgentBackend::Claude), "Looking for it…");

        state.agent.set(discovered());
        open_on(&mut harness, state, Section::Agents);
        for row in [
            "agent-model",
            "claude-binary",
            "claude-models",
            "claude-effort",
            "claude-runs",
            "claude-sandbox",
            "codex-binary",
            "codex-models",
            "codex-effort",
            "codex-runs",
            "codex-sandbox",
            "gemini-binary",
            "gemini-models",
            "gemini-effort",
            "gemini-runs",
            "gemini-sandbox",
            "opencode-binary",
            "opencode-models",
            "opencode-effort",
            "opencode-runs",
        ] {
            assert!(shown(&harness, &format!("settings-row:{row}")), "{row}");
        }
        assert!(
            !shown(&harness, "settings-row:opencode-sandbox"),
            "OpenCode has no OS sandbox"
        );
        assert!(shown(&harness, "settings-group:Gemini (Antigravity)"));
        assert_eq!(
            found(&page, AgentBackend::Claude),
            "Found /usr/local/bin/claude, 2.1.3 (Claude Code)."
        );
        // Named in the file as a path that isn't there.
        assert_eq!(
            found(&page, AgentBackend::Codex),
            "Not found as /opt/perch-test/codex. Give its full path if it isn't on PATH."
        );
        assert!(found(&page, AgentBackend::Gemini).starts_with("Not found as agy."));
        // With the engine on a host, a full path is the host's: whether it
        // is there is what the engine got from running it, not this Mac's
        // files.
        state.place.set(crate::remote::Place::Host {
            host: "halo".into(),
            home: std::path::PathBuf::new(),
            data_root: std::path::PathBuf::new(),
        });
        state
            .agent
            .update(|agent| agent.codex.binary_version = Some("codex 9".into()));
        assert_eq!(
            found(&page, AgentBackend::Codex),
            "Found /opt/perch-test/codex, codex 9."
        );
        state
            .agent
            .update(|agent| agent.codex.binary_version = None);
        state.place.set(crate::remote::Place::ThisMac);

        // The file's choices, with resets where it makes them.
        assert!(shown(&harness, "settings-reset:agent-model"));
        assert!(shown(&harness, "settings-reset:claude-effort"));
        assert!(shown(&harness, "settings-reset:codex-binary"));
        assert!(!shown(&harness, "settings-reset:claude-binary"));
        assert!(!shown(&harness, "settings-reset:claude-runs"));
        assert!(!shown(&harness, "settings-reset:gemini-effort"));

        // The model dropdown offers what was found, Codex's after Claude's.
        pick(&mut harness, "settings-agent-model", "Sol 6.1");
        assert_eq!(
            written(&mut commands),
            vec![Setting::AgentModel(Some("gpt-6.1-sol".into()))]
        );
        pick(&mut harness, "settings-claude-effort", "Low");
        assert_eq!(
            written(&mut commands),
            vec![Setting::AgentEffort {
                backend: AgentBackend::Claude,
                effort: Some("low".into()),
            }]
        );
        pick(&mut harness, "settings-gemini-effort", "Medium");
        assert_eq!(
            written(&mut commands),
            vec![Setting::AgentEffort {
                backend: AgentBackend::Gemini,
                effort: Some("medium".into()),
            }]
        );
        pick(&mut harness, "settings-claude-runs", "6");
        assert_eq!(
            written(&mut commands),
            vec![Setting::AgentMaxConcurrentRuns {
                backend: AgentBackend::Claude,
                runs: Some(6),
            }]
        );
        pick(&mut harness, "settings-gemini-runs", "3");
        assert_eq!(
            written(&mut commands),
            vec![Setting::AgentMaxConcurrentRuns {
                backend: AgentBackend::Gemini,
                runs: Some(3),
            }]
        );

        // Each agent's sandbox toggles independently.
        assert!(!shown(&harness, "settings-reset:claude-sandbox"));
        assert!(!shown(&harness, "settings-reset:gemini-sandbox"));
        assert!(!shown(&harness, "settings-reset:codex-sandbox"));
        click(&mut harness, "settings-gemini-sandbox");
        assert_eq!(
            written(&mut commands),
            vec![Setting::AgentSandbox {
                backend: AgentBackend::Gemini,
                sandbox: Some(false),
            }]
        );
        click(&mut harness, "settings-codex-sandbox");
        assert_eq!(
            written(&mut commands),
            vec![Setting::AgentSandbox {
                backend: AgentBackend::Codex,
                sandbox: Some(false),
            }]
        );
        click(&mut harness, "settings-claude-sandbox");
        assert_eq!(
            written(&mut commands),
            vec![Setting::AgentSandbox {
                backend: AgentBackend::Claude,
                sandbox: Some(false),
            }]
        );

        // An executable box is blank while the file names none.
        enter_in(&mut harness, "settings-claude-binary", "claudex");
        assert_eq!(
            written(&mut commands),
            vec![Setting::AgentBinary {
                backend: AgentBackend::Claude,
                binary: Some("claudex".into()),
            }]
        );
        enter_in(&mut harness, "settings-gemini-models", "flash");
        assert_eq!(
            written(&mut commands),
            vec![Setting::AgentModels {
                backend: AgentBackend::Gemini,
                models: Some(vec!["flash".into()]),
            }]
        );

        click(&mut harness, "settings-reset:codex-binary");
        assert_eq!(
            written(&mut commands),
            vec![Setting::AgentBinary {
                backend: AgentBackend::Codex,
                binary: None,
            }]
        );
        settle(&mut harness);
    }

    /// A model the file names that no agent found stays in the menu,
    /// checked and greyed.
    #[test]
    fn a_model_nothing_offers_is_kept_in_the_menu() {
        let (_harness, state, _commands) = window(800.0, 600.0, "[agent]\nmodel = \"mystery\"\n");
        state.agent.set(discovered());
        let page = Page::new(state, std::rc::Rc::new(crate::backend::Backend::detached()));
        let outline = model_menu(&page).outline();
        assert_eq!(outline.last().map(String::as_str), Some("✓ (Mystery)"));
        assert!(outline.iter().any(|row| row.contains("Sol 6.1")));
    }

    /// Off in the file, each backend's switch is independently off with a
    /// reset, and turning it back on takes only its key out.
    #[test]
    fn a_sandbox_turned_off_is_turned_on_by_taking_the_key_out() {
        let (mut harness, state, mut commands) = window(
            1400.0,
            2400.0,
            "[agent]\nsandbox = false\n\n[agent.gemini]\nsandbox = false\n",
        );
        state.agent.set(discovered());
        open_on(&mut harness, state, Section::Agents);
        assert!(shown(&harness, "settings-reset:claude-sandbox"));
        assert!(shown(&harness, "settings-reset:gemini-sandbox"));
        assert!(!shown(&harness, "settings-reset:codex-sandbox"));
        click(&mut harness, "settings-gemini-sandbox");
        assert_eq!(
            written(&mut commands),
            vec![Setting::AgentSandbox {
                backend: AgentBackend::Gemini,
                sandbox: None,
            }]
        );
        click(&mut harness, "settings-claude-sandbox");
        assert_eq!(
            written(&mut commands),
            vec![Setting::AgentSandbox {
                backend: AgentBackend::Claude,
                sandbox: None,
            }]
        );
        settle(&mut harness);
    }

    #[test]
    fn summary_picker_separates_speed_from_effort_and_checks_the_effective_level() {
        use super::super::tests::file;
        const CONTROL: &str = "settings-agent-summary-model";
        let on = "[agent]\nsummary_provider = 'codex'\nsummary_model = 'gpt-6.3-astra (Fast)'\n";
        let (mut ui, state, mut commands) = window(1200., 850., on);
        let mut agent = discovered();
        agent.codex.models = [
            "gpt-6.3-astra",
            "gpt-6.3-astra (Fast)",
            "gpt-6.2-astra",
            "gpt-6.2-astra (Fast)",
            "gpt-6.2-astra (Ultrafast)",
            "gpt-6.1-sol",
        ]
        .map(String::from)
        .to_vec();
        agent
            .codex
            .efforts
            .insert("gpt-6.3-astra".into(), vec!["high".into(), "xhigh".into()]);
        agent.gemini.models = vec!["gemini-4-neon".into()];
        state.agent.set(agent);
        open_on(&mut ui, state, Section::Agents);

        let page = Page::new(state, std::rc::Rc::new(crate::backend::Backend::detached()));
        assert_eq!(
            aux_model_label(&page, AuxKind::Summary),
            ("Astra 6.3 (Fast) · Codex".into(), "High".into())
        );
        let menu = summary_model_menu(&page);
        assert_eq!(
            menu.submenu_named("Codex").unwrap().outline(),
            ["Auto", "—", "✓ Astra 6.3", "Astra 6.2", "Sol 6.1"]
        );
        assert_eq!(
            menu.submenu_named("Speed").unwrap().outline(),
            ["Default", "✓ Fast"]
        );
        assert_eq!(
            menu.submenu_named("Effort").unwrap().outline(),
            ["✓ High", "XHigh"]
        );
        pick(&mut ui, CONTROL, "Effort");
        click(&mut ui, "menu-row:XHigh");
        assert_eq!(
            written(&mut commands),
            [Setting::AgentSummaryEffort(Some("xhigh".into()))]
        );

        state
            .settings_file
            .set(Some(file(&format!("{on}summary_effort = 'xhigh'"))));
        settle(&mut ui);
        assert_eq!(aux_model_label(&page, AuxKind::Summary).1, "XHigh");
        pick(&mut ui, CONTROL, "Speed");
        click(&mut ui, "menu-row:Default");
        assert_summary_write(&mut commands, Some("codex"), Some("gpt-6.3-astra"));
        pick(&mut ui, CONTROL, "Codex");
        click(&mut ui, "menu-row:Astra 6.3");
        assert_summary_write(&mut commands, Some("codex"), Some("gpt-6.3-astra (Fast)"));
        pick(&mut ui, CONTROL, "Effort");
        click(&mut ui, "menu-row:Reset effort");
        assert_eq!(written(&mut commands), [Setting::AgentSummaryEffort(None)]);

        // Switching to Auto keeps the effort independent of the model.
        pick(&mut ui, CONTROL, "Auto");
        assert_summary_write(&mut commands, None, None);
        state
            .settings_file
            .set(Some(file("[agent]\nsummary_effort = 'xhigh'")));
        settle(&mut ui);
        assert_eq!(
            aux_model_label(&page, AuxKind::Summary),
            ("Auto (Astra 6.3)".into(), "XHigh".into())
        );
        let menu = summary_model_menu(&page);
        assert!(menu.submenu_named("Speed").is_none());
        assert!(
            matches!(menu.rows().next(), Some(crate::ui::menu::Row::Item(item))
            if item.detail_text() == Some("Astra → Neon → Opus"))
        );
        pick(&mut ui, CONTROL, "Effort");
        click(&mut ui, "menu-row:High");
        assert_eq!(
            written(&mut commands),
            [Setting::AgentSummaryEffort(Some("high".into()))]
        );
    }

    #[test]
    fn summary_effort_follows_the_cli_and_is_hidden_when_off_or_unsupported() {
        use super::super::tests::file;
        let (mut ui, state, mut commands) = window(1100., 750., "");
        let mut agent = discovered();
        agent.models.push("shared".into());
        agent.codex.models = vec!["shared".into()];
        agent.codex.efforts.insert("shared".into(), Vec::new());
        state.agent.set(agent);
        open_on(&mut ui, state, Section::Agents);
        let page = Page::new(state, std::rc::Rc::new(crate::backend::Backend::detached()));
        for off in ["off", " NONE ", ""] {
            state.settings_file.set(Some(file(&format!(
                "[agent]\nsummary_effort = 'high'\nsummary_model = '{off}'"
            ))));
            settle(&mut ui);
            assert_eq!(
                aux_model_label(&page, AuxKind::Summary),
                ("Off".into(), String::new())
            );
            assert!(summary_model_menu(&page).submenu_named("Effort").is_none());
        }
        state.settings_file.set(Some(file(
            "[agent]\nsummary_provider = 'codex'\nsummary_effort = 'high'",
        )));
        settle(&mut ui);
        assert!(summary_model_menu(&page).submenu_named("Effort").is_none());
        assert!(aux_model_label(&page, AuxKind::Summary).1.is_empty());

        state.settings_file.set(Some(file(
            "[agent]\nsummary_model = 'shared'\nsummary_effort = 'high'",
        )));
        settle(&mut ui);
        assert_eq!(aux_model_label(&page, AuxKind::Summary).1, "High");
        pick(&mut ui, "settings-agent-summary-model", "Off");
        assert_summary_write(&mut commands, None, Some("off"));
    }

    #[test]
    fn review_consolidation_settings_write_and_follow_off_state() {
        use super::super::tests::file;
        const CONTROL: &str = "settings-agent-review-consolidation-model";
        let on = "[agent]\nreview_consolidation_provider = 'gemini'\nreview_consolidation_effort = 'ultra'\n";
        let (mut ui, state, mut commands) = window(1300., 1200., on);
        let mut agent = discovered();
        agent.gemini.models = vec!["gemini-4-neon".into()];
        agent
            .gemini
            .efforts
            .insert("gemini-4-neon".into(), vec!["low".into(), "high".into()]);
        state.agent.set(agent);
        open_on(&mut ui, state, Section::Agents);
        let page = Page::new(state, std::rc::Rc::new(crate::backend::Backend::detached()));
        let kind = AuxKind::ReviewConsolidation;
        assert_eq!(aux_model_label(&page, kind).1, "High");
        let menu = aux_model_menu(&page, kind);
        assert_eq!(
            menu.submenu_named("Effort").unwrap().outline(),
            ["Low", "✓ High", "—", "Reset effort"]
        );
        pick(&mut ui, CONTROL, "Effort");
        click(&mut ui, "menu-row:Low");
        assert_eq!(
            written(&mut commands),
            [Setting::AgentReviewConsolidationEffort(Some("low".into()))]
        );

        state.settings_file.set(Some(file(
            "[agent]\nreview_consolidation_model = 'off'\nreview_consolidation_effort = 'high'\n",
        )));
        settle(&mut ui);
        assert_eq!(aux_model_label(&page, kind), ("Off".into(), String::new()));
        assert!(aux_model_menu(&page, kind)
            .submenu_named("Effort")
            .is_none());
        click(&mut ui, "settings-reset:agent-review-consolidation-model");
        assert_eq!(
            written(&mut commands),
            [
                Setting::AgentReviewConsolidationProvider(None),
                Setting::AgentReviewConsolidationModel(None),
                Setting::AgentReviewConsolidationEffort(None),
            ]
        );
    }

    #[test]
    fn auto_summarize_inbox_defaults_off_toggles_and_resets() {
        use super::super::tests::file;
        let (mut ui, state, mut commands) = window(1300., 1400., "");
        state.agent.set(discovered());
        open_on(&mut ui, state, Section::Agents);
        assert!(shown(&ui, "settings-row:agent-auto-summarize-inbox"));
        assert!(!shown(&ui, "settings-reset:agent-auto-summarize-inbox"));

        click(&mut ui, "settings-agent-auto-summarize-inbox");
        assert_eq!(
            written(&mut commands),
            [Setting::AgentAutoSummarizeInbox(Some(true))]
        );

        state
            .settings_file
            .set(Some(file("[agent]\nauto_summarize_inbox = true\n")));
        settle(&mut ui);
        assert!(shown(&ui, "settings-reset:agent-auto-summarize-inbox"));

        click(&mut ui, "settings-agent-auto-summarize-inbox");
        assert_eq!(
            written(&mut commands),
            [Setting::AgentAutoSummarizeInbox(None)]
        );

        click(&mut ui, "settings-reset:agent-auto-summarize-inbox");
        assert_eq!(
            written(&mut commands),
            [Setting::AgentAutoSummarizeInbox(None)]
        );

        let page = Page::new(state, std::rc::Rc::new(crate::backend::Backend::detached()));
        let matched: Vec<_> =
            super::super::found(&page, &super::super::words("agent.auto_summarize_inbox"))
                .into_iter()
                .flat_map(|(_, groups)| groups.into_iter().flat_map(|g| g.rows))
                .map(|row| row.name)
                .collect();
        assert_eq!(matched, ["agent-auto-summarize-inbox"]);
    }

    #[test]
    fn agents_go_dark_with_the_system() {
        let (mut harness, state, _commands) = window(1400.0, 1400.0, FILE);
        state.agent.set(discovered());
        open_on(&mut harness, state, Section::Agents);
        goes_dark(&mut harness);
    }
}
