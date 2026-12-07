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
use perch_core::{AgentBackend, AgentConfig, Setting};

use super::controls::{dropdown, list_line, select, setting_text, split_list, toggle};
use super::{Group, Page, Row};
use crate::review::threads::{model_groups, model_label};
use crate::ui::menu::Menu;

/// The limits on runs at once offered, besides the file's own.
const MOST_RUNS: usize = 8;

pub(super) fn groups(page: &Page) -> Vec<Group> {
    let defaults = vec![
        model(page),
        summary_provider(page),
        summary_model(page),
        summary_effort(page),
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

/// What Perch found for a backend: where its executable is and which
/// version, or that it isn't there. Discovery turns a name it finds into
/// the full path; one it doesn't find keeps the name as typed.
pub(super) fn found(page: &Page, backend: AgentBackend) -> String {
    let typed = page.with_config(|c| parts(&c.agent, backend).0.to_string());
    page.state.agent.with(|agent| {
        // The agent config before discovery has said anything.
        if *agent == AgentConfig::default() {
            return "Looking for it…".to_string();
        }
        let (binary, version, _) = parts(agent, backend);
        let path = Path::new(binary);
        // A full path typed is kept as it is, found or not. Whether it is
        // there is the engine's machine's to say: with the engine on a
        // host, by the version it got from running it.
        let there = if page.state.place.get().host().is_some() {
            version.is_some()
        } else {
            path.is_file()
        };
        if path.is_absolute() && (binary != typed || there) {
            match version {
                Some(version) => {
                    format!("Found {}, {version}.", page.state.place.get().tilde(path))
                }
                None => format!("Found {}.", page.state.place.get().tilde(path)),
            }
        } else {
            format!("Not found as {binary}. Give its full path if it isn't on PATH.")
        }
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
    model.is_empty() || model.eq_ignore_ascii_case("off") || model.eq_ignore_ascii_case("none")
}

fn summary_provider(page: &Page) -> Row {
    let page = page.clone();
    Row::new(
        "agent-summary-provider",
        "Summary provider",
        || "Choose the installed CLI that rewrites pull request, merge request, and issue descriptions.".into(),
        move || {
            let label = page.clone();
            let menu = page.clone();
            let enabled = page.clone();
            select(
                move || summary_provider_label(&label),
                move || summary_provider_menu(&menu),
                move || enabled.writable(),
                "settings-agent-summary-provider",
            )
            .into_any()
        },
    )
    .keywords(&[
        "summary",
        "rewrite",
        "description",
        "provider",
        "cli",
        "claude",
        "codex",
        "gemini",
        "opencode",
        "agent.summary_provider",
    ])
    .reset_with("agent.summary_provider", select_automatic_summary_provider)
}

fn summary_provider_label(page: &Page) -> String {
    page.with_config(|c| {
        let Some(id) = &c.agent.summary_provider else {
            return "Automatic".to_owned();
        };
        match AgentBackend::parse(id) {
            Some(backend)
                if page
                    .state
                    .agent
                    .with(|agent| !agent.models_for(backend.name()).is_empty()) =>
            {
                title(backend).to_owned()
            }
            Some(backend) => format!("{} (unavailable)", title(backend)),
            None => format!("{id} (unavailable)"),
        }
    })
}

fn select_automatic_summary_provider(page: &Page) {
    let (previous_raw, model) = page.with_config(|cfg| {
        (
            cfg.agent.summary_provider.clone(),
            cfg.agent.summary_model.clone(),
        )
    });
    let mut settings = vec![Setting::AgentSummaryProvider(None)];
    if let Some(previous_raw) = previous_raw {
        if let Some(model) = model.as_deref().map(str::trim) {
            if !is_summary_off(model) {
                let previous = AgentBackend::parse(&previous_raw);
                let keeps_meaning = page.state.agent.with(|agent| {
                    let routed = AgentBackend::parse(agent.backend_of(model));
                    previous.is_some()
                        && routed == previous
                        && routed.is_some_and(|backend| {
                            agent
                                .models_for(backend.name())
                                .iter()
                                .any(|offered| offered == model)
                        })
                });
                if !keeps_meaning {
                    settings.push(Setting::AgentSummaryModel(None));
                }
            }
        }
    }
    page.write_settings(settings);
}

fn select_summary_provider(page: &Page, backend: AgentBackend) {
    let (selected, model) = page.with_config(|cfg| {
        (
            cfg.agent
                .summary_provider
                .as_deref()
                .and_then(AgentBackend::parse),
            cfg.agent.summary_model.clone(),
        )
    });
    let mut settings = vec![Setting::AgentSummaryProvider(Some(
        backend.name().to_owned(),
    ))];
    if selected != Some(backend) {
        if let Some(model) = model.as_deref().map(str::trim) {
            if !is_summary_off(model)
                && !page.state.agent.with(|agent| {
                    agent
                        .models_for(backend.name())
                        .iter()
                        .any(|offered| offered == model)
                })
            {
                settings.push(Setting::AgentSummaryModel(None));
            }
        }
    }
    page.write_settings(settings);
}

fn summary_provider_menu(page: &Page) -> Menu {
    let current = page.with_config(|cfg| cfg.agent.summary_provider.clone());
    let automatic = current.is_none();
    let write = page.clone();
    let mut menu = Menu::new().item("Automatic", move |item| {
        item.checked(automatic)
            .action(move || select_automatic_summary_provider(&write))
    });
    for backend in AgentBackend::ALL {
        let name = backend.name();
        let selected = current.as_deref().and_then(AgentBackend::parse) == Some(backend);
        let available = page
            .state
            .agent
            .with(|agent| !agent.models_for(name).is_empty());
        let write = page.clone();
        menu = menu.item(title(backend), move |item| {
            let item = item.checked(selected).enabled(available);
            if available {
                item.action(move || select_summary_provider(&write, backend))
            } else {
                item.note("Unavailable on this host")
            }
        });
    }
    if let Some(id) = current.filter(|id| AgentBackend::parse(id).is_none()) {
        menu = menu.item(id, |item| {
            item.checked(true)
                .enabled(false)
                .note("Choose an installed CLI")
        });
    }
    menu
}

fn summary_model(page: &Page) -> Row {
    let control = {
        let page = page.clone();
        move || {
            let (label_page, menu_page, enabled) = (page.clone(), page.clone(), page.clone());
            select(
                move || {
                    let configured = label_page.with_config(|c| c.agent.summary_model.clone());
                    match configured.as_deref().map(str::trim) {
                        None => label_page.state.agent.with(|agent| {
                            let mut auto = agent.clone();
                            auto.summary_model = None;
                            auto.summary_provider =
                                label_page.with_config(|c| c.agent.summary_provider.clone());
                            match perch_engine::backend::resolve_summary_model(&auto) {
                                Some((_, model, _)) => format!("Auto ({})", model_label(&model)),
                                None => "Auto".to_string(),
                            }
                        }),
                        Some(m) if is_summary_off(m) => "Off".to_string(),
                        Some(m) => model_label(m),
                    }
                },
                move || summary_model_menu(&menu_page),
                move || enabled.writable(),
                "settings-agent-summary-model",
            )
            .into_any()
        }
    };
    Row::new(
        "agent-summary-model",
        "Summary model",
        || "Select a model for automatic pull request, merge request, and issue description rewrites.".into(),
        control,
    )
    .keywords(&[
        "summary",
        "rewrite",
        "description",
        "model",
        "neon",
        "opus",
        "astra",
        "agent.summary_model",
    ])
    .reset("agent.summary_model", Setting::AgentSummaryModel(None))
}

fn summary_model_menu(page: &Page) -> Menu {
    let (current, provider) = page.with_config(|c| {
        (
            c.agent.summary_model.clone(),
            c.agent.summary_provider.clone(),
        )
    });
    let current_trimmed = current.as_deref().map(str::trim);
    let is_auto = current_trimmed.is_none();
    let is_off = current_trimmed.is_some_and(is_summary_off);
    let offered = page.state.agent.with(|agent| match &provider {
        None => model_groups(agent),
        Some(id) => perch_agent::Backend::parse(id)
            .map(|backend| {
                agent
                    .models_for(backend.name())
                    .iter()
                    .map(|model| (backend, model.clone()))
                    .collect()
            })
            .into_iter()
            .collect(),
    });
    let mut listed = is_auto || is_off;

    let write_auto = page.clone();
    let write_off = page.clone();
    let mut menu = Menu::new()
        .item("Auto", move |item| {
            item.checked(is_auto)
                .detail(if provider.is_some() {
                    "Provider default"
                } else {
                    "Neon → Opus → Astra"
                })
                .action(move || write_auto.write(Setting::AgentSummaryModel(None)))
        })
        .item("Off", move |item| {
            item.checked(is_off)
                .detail("Keep original")
                .action(move || write_off.write(Setting::AgentSummaryModel(Some("off".into()))))
        });

    for group in offered {
        menu = menu.separator();
        for (backend, model) in group {
            let checked = current_trimmed == Some(model.as_str());
            listed |= checked;
            let write = page.clone();
            menu = menu.item(model_label(&model), move |item| {
                item.checked(checked)
                    .detail(backend.label())
                    .action(move || write.write(Setting::AgentSummaryModel(Some(model.clone()))))
            });
        }
    }
    if !listed {
        if let Some(current) = current_trimmed {
            menu = menu.separator().item(model_label(current), |item| {
                item.checked(true)
                    .enabled(false)
                    .note("Outside the available model catalog")
            });
        }
    }
    menu
}

fn summary_effort(page: &Page) -> Row {
    let control = {
        let page = page.clone();
        move || {
            dropdown(
                &page,
                move |page| {
                    let current = page.with_config(|c| {
                        c.agent
                            .summary_effort
                            .clone()
                            .unwrap_or_else(|| "medium".to_string())
                    });
                    let mut offered: Vec<(String, String)> = perch_agent::Effort::ALL
                        .into_iter()
                        .map(|e| (e.label().to_string(), e.name().to_string()))
                        .collect();
                    match perch_agent::Effort::parse(&current) {
                        Some(e) => (offered, e.name().to_string()),
                        None => {
                            offered.push((current.clone(), current.clone()));
                            (offered, current)
                        }
                    }
                },
                move |name| Setting::AgentSummaryEffort(Some(name)),
                "settings-agent-summary-effort".to_string(),
            )
        }
    };
    Row::new(
        "agent-summary-effort",
        "Summary effort",
        || "How hard the summary model thinks when rewriting descriptions.".to_string(),
        control,
    )
    .keywords(&[
        "summary",
        "effort",
        "rewrite",
        "description",
        "agent.summary_effort",
    ])
    .reset("agent.summary_effort", Setting::AgentSummaryEffort(None))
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
    let description = match backend {
        AgentBackend::Gemini => {
            "How many Gemini runs go at the same time. Defaults to 1 so Perch does not run agy \
             in parallel unless you raise it."
                .to_string()
        }
        _ => format!(
            "How many {} runs go at the same time. The rest wait their turn.",
            title(backend)
        ),
    };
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

    #[test]
    fn summary_picker_selects_installed_clis_and_uses_their_discovered_models() {
        let (mut ui, state, mut commands) = window(
            1300.,
            2400.,
            "[agent]\nsummary_provider = 'codex'\nsummary_effort = 'high'\n",
        );
        let mut agent = discovered();
        agent.models = vec!["claude-only".into(), "shared".into()];
        agent.codex.models.push("shared".into());
        agent.opencode.models = vec!["local-model".into()];
        state.agent.set(agent);
        open_on(&mut ui, state, Section::Agents);
        assert!(shown(&ui, "settings-agent-summary-effort"));
        assert!(!shown(&ui, "settings-agent-provider-add-edit"));
        let page = Page::new(state, std::rc::Rc::new(crate::backend::Backend::detached()));
        let menu = summary_model_menu(&page).outline();
        assert!(menu.iter().any(|row| row.contains("Shared")), "{menu:?}");
        assert!(menu.iter().any(|row| row.contains("Sol 6.1")), "{menu:?}");
        assert!(!menu.iter().any(|row| row.contains("Claude")), "{menu:?}");
        let options = summary_provider_menu(&page).outline();
        assert!(
            options
                .iter()
                .any(|row| row.contains("(Gemini (Antigravity))")),
            "{options:?}"
        );
        for (label, id) in [("Claude Code", "claude-code"), ("OpenCode", "opencode")] {
            pick(&mut ui, "settings-agent-summary-provider", label);
            assert_eq!(
                written(&mut commands),
                [Setting::AgentSummaryProvider(Some(id.into()))]
            );
        }
        pick(&mut ui, "settings-agent-summary-model", "Sol 6.1");
        assert_eq!(
            written(&mut commands),
            [Setting::AgentSummaryModel(Some("gpt-6.1-sol".into()))]
        );
        pick(&mut ui, "settings-agent-summary-effort", "High");
        assert_eq!(
            written(&mut commands),
            [Setting::AgentSummaryEffort(Some("high".into()))]
        );
        pick(&mut ui, "settings-agent-summary-provider", "Automatic");
        assert_eq!(
            written(&mut commands),
            [Setting::AgentSummaryProvider(None)]
        );
    }

    #[test]
    fn switching_summary_cli_resets_only_an_incompatible_model_in_the_same_write() {
        use super::super::tests::{file, sent};
        use crate::backend::Command;
        let (mut ui, state, mut commands) = window(1200., 2300., "");
        let page = Page::new(state, std::rc::Rc::new(crate::backend::Backend::detached()));
        let mut agent = discovered();
        agent.codex.models.push("shared".into());
        agent.models = vec!["claude-only".into(), "shared".into()];
        state.agent.set(agent);
        open_on(&mut ui, state, Section::Agents);
        for (current, model, reset) in [
            ("claude-code", "claude-only", true),
            ("codex", "private-model", false),
            ("claude-code", "shared", false),
            ("claude-code", "off", false),
        ] {
            let text = format!("[agent]\nsummary_provider = '{current}'\nsummary_model = '{model}'\nsummary_effort = 'high'\n");
            state.settings_file.set(Some(file(&text)));
            settle(&mut ui);
            pick(&mut ui, "settings-agent-summary-provider", "Codex");
            let writes: Vec<_> = sent(&mut commands)
                .into_iter()
                .filter_map(|cmd| match cmd {
                    Command::WriteSettings(changes) => Some(changes),
                    _ => None,
                })
                .collect();
            let mut expected = vec![Setting::AgentSummaryProvider(Some("codex".into()))];
            if reset {
                expected.push(Setting::AgentSummaryModel(None));
            }
            assert_eq!(writes, [expected]);
        }
        state
            .settings_file
            .set(Some(file("[agent]\nsummary_provider='gemini'")));
        assert_eq!(
            summary_provider_label(&page),
            "Gemini (Antigravity) (unavailable)"
        );
    }

    #[test]
    fn switching_summary_cli_to_automatic_or_resetting_clears_ambiguous_or_unlisted_models() {
        use super::super::tests::{click, file, sent};
        use crate::backend::Command;
        let (mut ui, state, mut commands) = window(1200., 2300., "");
        let page = Page::new(state, std::rc::Rc::new(crate::backend::Backend::detached()));
        let mut agent = discovered();
        agent.codex.models.push("shared".into());
        agent.models = vec!["claude-only".into(), "shared".into()];
        state.agent.set(agent);
        open_on(&mut ui, state, Section::Agents);

        for (provider, model, clears_model) in [
            ("codex", "shared", true),
            ("opencode", "company/review-model", true),
            ("legacy-account", "custom", true),
            ("codex", "gpt-6.1-sol", false),
            ("codex", "off", false),
        ] {
            let text =
                format!("[agent]\nsummary_provider = '{provider}'\nsummary_model = '{model}'\n");
            state.settings_file.set(Some(file(&text)));
            settle(&mut ui);

            let mut expected = vec![Setting::AgentSummaryProvider(None)];
            if clears_model {
                expected.push(Setting::AgentSummaryModel(None));
            }

            pick(&mut ui, "settings-agent-summary-provider", "Automatic");
            let writes: Vec<_> = sent(&mut commands)
                .into_iter()
                .filter_map(|cmd| match cmd {
                    Command::WriteSettings(changes) => Some(changes),
                    _ => None,
                })
                .collect();
            assert_eq!(writes, [expected.clone()], "{provider} / {model}");

            click(&mut ui, "settings-reset:agent-summary-provider");
            let reset_writes: Vec<_> = sent(&mut commands)
                .into_iter()
                .filter_map(|cmd| match cmd {
                    Command::WriteSettings(changes) => Some(changes),
                    _ => None,
                })
                .collect();
            assert_eq!(reset_writes, [expected], "reset {provider} / {model}");
        }

        state.settings_file.set(Some(file("")));
        settle(&mut ui);
        let menu = summary_model_menu(&page).outline();
        let shared_rows: Vec<_> = menu.iter().filter(|row| row.contains("Shared")).collect();
        assert_eq!(shared_rows.len(), 1, "{menu:?}");

        let matched: Vec<_> =
            super::super::found(&page, &super::super::words("agent.summary_provider"))
                .into_iter()
                .flat_map(|(_, groups)| groups.into_iter().flat_map(|g| g.rows))
                .map(|row| row.name)
                .collect();
        assert_eq!(matched, ["agent-summary-provider"]);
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
    fn agents_go_dark_with_the_system() {
        let (mut harness, state, _commands) = window(1400.0, 1400.0, FILE);
        state.agent.set(discovered());
        open_on(&mut harness, state, Section::Agents);
        goes_dark(&mut harness);
    }
}
