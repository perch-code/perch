//! The card under an agent's name or mark in a thread, as a login has
//! one: the model the run used, at what effort, what it was allowed to
//! do, and what it used. Everything in it is Perch's own, so it opens on
//! the rest with nothing to wait on, and follows the run while it goes.

use floem::prelude::*;
use floem::reactive::Memo;
use floem::views::{dyn_container, Decorators, Empty, Label, Stack};
use floem::AnyView;
use perch_core::{RunMode, RunUsage};

use crate::icons::SidebarIcon;
use crate::review::model::ReviewFindingSummary;
use crate::review::threads::{
    agent_avatar, agent_backend, model_name, reported_or_requested, run_permission, LiveRun,
    RunPermission,
};
use crate::state::AppState;
use crate::theme;
use crate::ui::agents::model::AgentRunSummary;
use crate::ui::profile_card::{card_line, card_names, card_text, with_card};

const FACE: f64 = 40.0;

/// `view` with the card of the agent `run` that wrote the message.
pub fn with_agent_card<V: IntoView + 'static>(view: V, run: LiveRun) -> impl IntoView {
    with_card(view, move || body(run.clone()))
}

#[derive(Default, PartialEq)]
struct Details {
    permission: Option<RunPermission>,
    usage: Option<String>,
}

fn body(run: LiveRun) -> AnyView {
    let live = run.clone();
    let details = Memo::new(move |_| {
        live.with(|run| Details {
            permission: run_permission(run),
            usage: usage_text(run.usage.as_ref(), run.cost_usd),
        })
    });
    run.with_untracked(|run| {
        card(
            &run.backend,
            reported_or_requested(&run.model, &run.requested_model),
            reported_or_requested(&run.effort, &run.requested_effort),
            details,
        )
    })
}

/// A finding's message has no run of its own. Read the reviewer's run
/// only while the card is open, and only for the report being shown.
pub(super) fn reviewer(
    app: AppState,
    backend: String,
    model: String,
    summary: Memo<Option<ReviewFindingSummary>>,
) -> impl Fn() -> AnyView + Clone {
    move || {
        let (author_backend, author_model) = (backend.clone(), model.clone());
        let attribution = Memo::new(move |_| {
            summary.with(|summary| {
                let summary = summary.as_ref()?;
                let index = summary.reviewer_index(&author_backend, &author_model)?;
                let (_, model, effort) = &summary.attributions[index];
                let attempt = summary.primary_attempt_id.clone().filter(|_| index == 0);
                Some((model.clone(), effort.clone(), attempt))
            })
        });
        let (backend, model) = (backend.clone(), model.clone());
        dyn_container(
            move || attribution.get(),
            move |attribution| {
                let (model, effort, attempt) =
                    attribution.unwrap_or_else(|| (model.clone(), String::new(), None));
                let details = Memo::new(move |_| {
                    let Some(id) = attempt.as_deref() else {
                        return Details::default();
                    };
                    app.agent_runs.with(|runs| review_details(runs, id))
                });
                card(&backend, &model, &effort, details)
            },
        )
        .into_any()
    }
}

fn review_details(runs: &[AgentRunSummary], attempt: &str) -> Details {
    let Some(run) = runs
        .iter()
        .find(|r| r.review_attempt_id.as_deref() == Some(attempt))
    else {
        return Details::default();
    };
    let usage = RunUsage {
        input_tokens: run.input_tokens,
        output_tokens: run.output_tokens,
        cached_input_tokens: run.cached_input_tokens,
    };
    Details {
        permission: (run.mode == RunMode::Ask).then_some(RunPermission::ReadOnly),
        usage: usage_text(Some(&usage), run.cost_usd),
    }
}

fn card(backend: &str, model: &str, effort: &str, details: Memo<Details>) -> AnyView {
    let model = model.trim();
    let name = model_name(backend, model);
    // The model's own id beside its name, unless the name is all it is.
    let names = if model.is_empty() || model == name {
        card_names(None, name)
    } else {
        card_names(Some(name), model.to_string())
    };
    let effort = match effort_label(effort) {
        Some(effort) => card_line(
            SidebarIcon::Gauge,
            card_text(move || effort.clone(), false),
            "agent-effort",
        ),
        None => Empty::new().into_any(),
    };
    let permission = move || details.with(|d| d.permission);
    let allow_all = move || permission() == Some(RunPermission::Work(perch_core::Approvals::Never));
    let permission_line = card_line(
        SidebarIcon::Shield,
        Label::derived(move || {
            permission()
                .map(|p| p.label())
                .unwrap_or_default()
                .to_string()
        })
        .style(move |s| {
            s.font_size(theme::TEXT_META)
                .text_ellipsis()
                .min_width(0.0)
                .color(if allow_all() {
                    theme::alert_caution()
                } else {
                    theme::fg_muted()
                })
        }),
        "agent-permission",
    )
    .style(move |s| s.apply_if(permission().is_none(), |s| s.hide()));
    let usage_line = card_line(
        SidebarIcon::Coins,
        card_text(
            move || details.with(|d| d.usage.clone().unwrap_or_default()),
            false,
        ),
        "agent-usage",
    )
    .style(move |s| s.apply_if(details.with(|d| d.usage.is_none()), |s| s.hide()));
    Stack::vertical((
        agent_avatar(agent_backend(backend, model), FACE),
        names,
        effort,
        permission_line,
        usage_line,
    ))
    .into_any()
}

/// "High effort"; nothing for a run that names none.
fn effort_label(effort: &str) -> Option<String> {
    let effort = effort.trim();
    if effort.is_empty() {
        return None;
    }
    let label = match perch_agent::Effort::parse(effort) {
        Some(effort) => effort.label().to_string(),
        None => {
            let mut chars = effort.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
    };
    Some(format!("{label} effort"))
}

/// "18.2k in · 2.1k out · 12.0k cached · $0.42": what the CLI has
/// reported so far, nothing until it reports any.
fn usage_text(usage: Option<&RunUsage>, cost_usd: Option<f64>) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(usage) = usage {
        for (tokens, what) in [
            (usage.input_tokens, "in"),
            (usage.output_tokens, "out"),
            (usage.cached_input_tokens, "cached"),
        ] {
            if let Some(tokens) = tokens.filter(|t| *t > 0) {
                parts.push(format!("{} {what}", count(tokens)));
            }
        }
    }
    if let Some(cost) = cost_usd.filter(|c| *c > 0.0) {
        parts.push(format!("${cost:.2}"));
    }
    (!parts.is_empty()).then(|| parts.join(" \u{00b7} "))
}

/// "950", "18.2k", "1.4M".
fn count(tokens: u64) -> String {
    match tokens {
        0..1_000 => tokens.to_string(),
        1_000..1_000_000 => format!("{:.1}k", tokens as f64 / 1_000.0),
        _ => format!("{:.1}M", tokens as f64 / 1_000_000.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use perch_core::RunRecord;

    #[test]
    fn effort_reads_as_the_picker_names_it() {
        assert_eq!(effort_label("xhigh").as_deref(), Some("XHigh effort"));
        assert_eq!(effort_label("high").as_deref(), Some("High effort"));
        assert_eq!(effort_label("turbo").as_deref(), Some("Turbo effort"));
        assert_eq!(effort_label(" "), None);
    }

    #[test]
    fn usage_says_only_what_was_reported() {
        assert_eq!(usage_text(None, None), None);
        let mut usage = RunUsage {
            input_tokens: Some(18_234),
            output_tokens: Some(950),
            cached_input_tokens: Some(0),
        };
        assert_eq!(
            usage_text(Some(&usage), None).as_deref(),
            Some("18.2k in \u{00b7} 950 out")
        );
        usage.cached_input_tokens = Some(1_400_000);
        assert_eq!(
            usage_text(Some(&usage), Some(0.4213)).as_deref(),
            Some("18.2k in \u{00b7} 950 out \u{00b7} 1.4M cached \u{00b7} $0.42")
        );
    }

    #[test]
    fn hover_card_avatar_uses_the_runs_provider_mark() {
        use floem::headless::{HeadlessHarness, TestRoot};

        use crate::review::header::tests::named;

        for (backend, model, expected_logo) in [
            ("claude-code", "claude-opus-5-5", "agent-logo:claude-code"),
            ("codex", "gpt-5.5", "agent-logo:codex"),
            ("gemini", "gemini-4-neon", "agent-logo:gemini"),
            ("opencode", "provider/model", "agent-logo:generic"),
        ] {
            let root = TestRoot::new();
            let run = RunRecord {
                backend: backend.into(),
                model: model.into(),
                ..RunRecord::default()
            };
            let live = LiveRun::Fixed(std::sync::Arc::new(run));
            let view = body(live);
            let mut harness = HeadlessHarness::new_with_size(root, view, 300.0, 200.0);
            harness.rebuild();
            harness.paint();
            assert!(
                named(harness.root_id(), expected_logo).is_some(),
                "{backend}/{model}: expected {expected_logo}"
            );
        }
    }
}
