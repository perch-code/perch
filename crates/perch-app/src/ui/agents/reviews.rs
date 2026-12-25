//! A review in the Agents panel. Findings go to the corresponding
//! comment. Reviewer activity and full logs open in this same panel.

use std::rc::Rc;

use floem::prelude::*;
use floem::reactive::{Memo, SignalGet, SignalWith};
use floem::views::{dyn_container, Container, Decorators, Empty, Label, ScrollExt, Stack};
use perch_core::stored_severity_label as finding_severity_label;

use crate::backend::Backend;
use crate::review::cards::{severity_inks, tip_on_overflow};
use crate::review::code_refs::CodeLink;
use crate::review::model::{ReviewFindingSummary, ReviewGroupSummary, ReviewState};
use crate::review::{comment_filter, review_launch};
use crate::state::AppState;
use crate::theme;
use crate::ui::widgets::{badge, on_link_press, on_press};
use crate::ui::OpenIn;

use super::model::{
    duration_label, elapsed_label, seconds_between, AgentReviewRunGroup, AgentRunStatus,
    AgentRunSummary,
};
use super::{live_dot, monitor, status_color};

/// Whether any finished attempt in `summary` had unread/incomplete output.
pub(crate) fn has_incomplete_ingestion(summary: &ReviewGroupSummary) -> bool {
    summary
        .attempts
        .iter()
        .any(perch_core::ReviewerAttempt::has_incomplete_output)
}

/// A run can exit successfully with an incomplete review. Match just its
/// own attempt, even when other reviewers or retries share the group.
pub(super) fn run_incomplete(summary: &ReviewGroupSummary, run: &AgentRunSummary) -> bool {
    summary.attempts.iter().any(|attempt| {
        (attempt.run_id.as_deref() == Some(run.id.as_str())
            || run.review_attempt_id.as_deref() == Some(attempt.id.as_str()))
            && attempt.has_incomplete_output()
    })
}

/// The status dot colour for a review group: amber when a completed review left
/// output unread so an incomplete review never looks all-clear green.
pub(crate) fn group_dot_color(group: &AgentReviewRunGroup) -> fn() -> floem::peniko::Color {
    let status = group_status(group);
    if status == AgentRunStatus::Completed
        && group.summary.as_ref().is_some_and(has_incomplete_ingestion)
    {
        theme::notice_fg
    } else {
        status_color(status)
    }
}

/// How a review stands, as a run's would: working until every reviewer
/// is done, then done, failed or stopped as it ended.
pub(crate) fn group_status(group: &AgentReviewRunGroup) -> AgentRunStatus {
    use perch_core::ReviewGroupStatus as G;
    match group.summary.as_ref().map(|summary| summary.group.status) {
        None => group
            .runs
            .first()
            .map_or(AgentRunStatus::Running, |run| run.status),
        Some(G::Preparing | G::Reviewing | G::Reconciling) => AgentRunStatus::Running,
        Some(G::Stopping) => AgentRunStatus::Stopping,
        Some(G::Empty | G::Completed) => AgentRunStatus::Completed,
        Some(G::Failed) => AgentRunStatus::Failed,
        Some(G::Stopped) => AgentRunStatus::Stopped,
        Some(G::Interrupted) => AgentRunStatus::Interrupted,
    }
}

pub(super) fn summary_title(summary: &ReviewGroupSummary) -> String {
    let mut names = Vec::new();
    for attempt in &summary.attempts {
        let name = review_launch::backend_label_from_name(&attempt.backend);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let title = format!("Review #{}", summary.group.number);
    if names.is_empty() {
        title
    } else {
        format!("{title} · {}", names.join(", "))
    }
}

pub(super) fn title(group: &AgentReviewRunGroup) -> String {
    group.summary.as_ref().map_or_else(
        || {
            group.runs.first().map_or_else(
                || "Review".into(),
                |r| format!("Review · {}", r.backend_label()),
            )
        },
        summary_title,
    )
}

/// What a finished review found, in the counts' own words, each kind it
/// has: `3 new · 1 still present`. An incomplete ingestion never reads as
/// `nothing found`.
fn found_label(summary: &ReviewGroupSummary) -> String {
    let g = &summary.group;
    let found = [
        (
            g.new_findings,
            if g.new_findings == 1 {
                "new finding"
            } else {
                "new findings"
            },
        ),
        (g.still_present, "still present"),
        (g.verified_fixed, "verified fixed"),
        (g.not_verified, "not verified"),
    ]
    .iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, words)| format!("{count} {words}"))
    .collect::<Vec<_>>();
    let incomplete = has_incomplete_ingestion(summary);
    if found.is_empty() {
        if incomplete {
            "Incomplete".to_string()
        } else {
            "No findings".to_string()
        }
    } else if incomplete {
        format!("{} \u{b7} incomplete", found.join(" \u{b7} "))
    } else {
        found.join(" \u{b7} ")
    }
}

pub(super) fn status_label(group: &AgentReviewRunGroup) -> String {
    use perch_core::ReviewGroupStatus as G;
    let Some(summary) = &group.summary else {
        return group_status(group).label().to_string();
    };
    match summary.group.status {
        G::Failed => "Failed".into(),
        G::Stopped => "Stopped".into(),
        G::Interrupted => "Interrupted".into(),
        G::Empty => "No reviewer admitted".into(),
        G::Completed => found_label(summary),
        _ => review_launch::progress_label(summary),
    }
}

/// The attempts Retry runs again: each reviewer that failed, stopped, was
/// interrupted, or completed with unreadable/incomplete output, once the
/// review is over.
pub(crate) fn retryable_attempts(group: &AgentReviewRunGroup) -> Vec<String> {
    use perch_core::ReviewerPhase as P;
    match &group.summary {
        Some(summary) if summary.group.status.is_active() => Vec::new(),
        Some(summary) => summary
            .attempts
            .iter()
            .filter(|attempt| {
                matches!(attempt.phase, P::Failed | P::Stopped | P::Interrupted)
                    || attempt.has_incomplete_output()
            })
            .map(|attempt| attempt.id.clone())
            .collect(),
        None => group
            .runs
            .iter()
            .filter(|run| run.status.may_retry())
            .filter_map(|run| run.review_attempt_id.clone())
            .collect(),
    }
}

/// The review's id while it runs, for Stop.
pub(crate) fn stoppable(group: &AgentReviewRunGroup) -> Option<String> {
    group
        .summary
        .as_ref()
        .filter(|summary| summary.group.status.is_active())
        .map(|summary| summary.group.id.clone())
}

/// Streaming tool output updates the individual reviewer rows. Keep the
/// scroll view and the other controls in place while that happens.
#[derive(Clone, PartialEq)]
struct Selection {
    summary: Option<ReviewGroupSummary>,
    runs: Vec<(String, AgentRunStatus)>,
    newer_changes: bool,
}

fn selected(app: AppState, review: ReviewState, key: &str) -> Option<Selection> {
    let item_id = review
        .item
        .with(|item| item.as_ref().map(|i| i.id.clone()))?;
    let groups = app.review_groups_for(&item_id);
    let summary = groups.iter().find(|s| s.group.id == key);
    let runs = app.agent_runs.with(|all| {
        // Keep each reviewer in place when another one finishes.
        let mut runs = all
            .iter()
            .filter(|r| {
                if r.item_id.as_deref() != Some(&item_id) {
                    return false;
                }
                let Some(attempt) = r.review_attempt_id.as_deref() else {
                    return false;
                };
                match summary {
                    Some(s) => s.attempts.iter().any(|a| a.id == attempt),
                    None => key.strip_prefix("attempt:") == Some(attempt),
                }
            })
            .collect::<Vec<_>>();
        runs.sort_by_key(|r| r.queued_at);
        runs.into_iter()
            .map(|r| (r.id.clone(), r.status))
            .collect::<Vec<_>>()
    });
    (summary.is_some() || !runs.is_empty()).then(|| Selection {
        summary: summary.cloned(),
        runs,
        newer_changes: summary.is_some_and(|s| review_launch::newer_changes(review, s)),
    })
}

pub(super) fn page(
    app: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    key: String,
) -> impl IntoView {
    let selection = Memo::new({
        let key = key.clone();
        move |_| selected(app, review, &key)
    });
    dyn_container(
        move || selection.get(),
        move |selected| {
            let Some(selected) = selected else {
                return Stack::vertical((
                    monitor::heading(monitor::back(review, None)),
                    Label::new("Review unavailable").style(|s| {
                        s.padding(14.0)
                            .font_size(theme::TEXT_META)
                            .color(theme::fg_muted())
                    }),
                ))
                .style(|s| s.size_full().flex_col())
                .into_any();
            };
            let group = AgentReviewRunGroup {
                key: key.clone(),
                summary: selected.summary,
                runs: selected
                    .runs
                    .iter()
                    .filter_map(|(id, _)| app.agent_run(id))
                    .collect(),
            };
            let header = heading(app, review, backend.clone(), &group);
            let body = body(app, review, backend.clone(), group, selected.newer_changes);
            Stack::vertical((
                header,
                body.scroll().style(|s| {
                    s.width_full()
                        .flex_grow(1.0_f32)
                        .flex_basis(0.0)
                        .min_height(0.0)
                        .scrollbar_width(crate::ui::menu::GUTTER)
                }),
            ))
            .debug_name(format!("agent-review:{key}"))
            .style(|s| s.size_full().flex_col().min_height(0.0))
            .into_any()
        },
    )
    .style(|s| s.size_full().min_height(0.0))
}

fn heading(
    app: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    group: &AgentReviewRunGroup,
) -> impl IntoView {
    let active = group_status(group).is_active();
    let color = group_dot_color(group);
    let mark = if active {
        crate::review::run_view::spinner(theme::running)
            .style(|s| s.size(12.0, 12.0).flex_shrink(0.0_f32))
            .into_any()
    } else {
        Empty::new()
            .style(move |s| {
                s.size(7.0, 7.0)
                    .border_radius(3.5)
                    .background(color())
                    .flex_shrink(0.0_f32)
            })
            .into_any()
    };
    let retry = retryable_attempts(group);
    let action = if let Some(id) = stoppable(group) {
        super::text_action(
            || "Stop review".into(),
            false,
            move || backend.stop_review_group(&id),
        )
        .debug_name("agent-review stop")
        .into_any()
    } else if !retry.is_empty() {
        super::text_action(
            || "Retry".into(),
            false,
            move || {
                for attempt in &retry {
                    backend.retry_review_attempt(attempt);
                }
            },
        )
        .debug_name("agent-review retry")
        .into_any()
    } else {
        Empty::new().style(|s| s.hide()).into_any()
    };
    let started = group.ran_at().filter(|_| active);
    let title = group.summary.as_ref().map_or_else(
        || "Review".to_string(),
        |s| format!("Review #{}", s.group.number),
    );
    monitor::heading(
        Stack::horizontal((
            monitor::back(review, None),
            mark,
            Label::new(title)
                .debug_name("agent-review-text")
                .style(|s| {
                    s.font_size(theme::TEXT_META)
                        .font_weight(theme::weight_emphasis())
                        .color(theme::fg())
                        .flex_shrink(0.0_f32)
                        .selectable(false)
                }),
            Label::new(status_label(group)).style(|s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg_muted())
                    .flex_grow(1.0_f32)
                    .flex_basis(0.0)
                    .min_width(0.0)
                    .text_ellipsis()
                    .selectable(false)
            }),
            Label::derived(move || {
                started
                    .map(|start| duration_label(seconds_between(start, app.agent_now.get())))
                    .unwrap_or_default()
            })
            .style(move |s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::fg_muted())
                    .flex_shrink(0.0_f32)
                    .apply_if(started.is_none(), |s| s.hide())
            }),
            action,
        ))
        .style(|s| s.items_center().gap(10.0)),
    )
}

/// What an open review holds: what it was asked to focus on and what of a
/// reviewer's output Perch could not read, its findings, its reviewers,
/// and Open snapshot once the review is over (or the code has moved on).
fn body(
    app: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    group: AgentReviewRunGroup,
    has_newer_changes: bool,
) -> impl IntoView {
    let mut parts: Vec<floem::AnyView> = Vec::new();
    parts.push(reviewers(app, review, backend.clone(), &group).into_any());
    if let Some(summary) = &group.summary {
        if let Some(instructions) = summary.group.instructions.clone() {
            parts.push(
                Label::derived(move || instructions.clone())
                    .debug_name("agent-review-instructions")
                    .style(|s| {
                        s.font_size(theme::TEXT_META)
                            .color(theme::fg_muted())
                            .text_wrap()
                            .width_full()
                            .padding_left(8.0)
                            .border_left(2.0)
                            .border_color(theme::border())
                    })
                    .into_any(),
            );
        }
        let notes = [
            review_launch::incomplete_summary(summary),
            has_newer_changes.then(|| "The code has changed since this review.".to_string()),
        ];
        for note in notes.into_iter().flatten() {
            parts.push(
                Label::derived(move || note.clone())
                    .debug_name("agent-review-note")
                    .style(|s| {
                        s.font_size(theme::TEXT_META)
                            .color(theme::notice_fg())
                            .text_wrap()
                            .width_full()
                    })
                    .into_any(),
            );
        }
        parts.push(findings(app, review, summary).into_any());
    }
    // While a review is actively running on the current checkout, its
    // snapshot is what the reader already has open; hide Open snapshot
    // until the review finishes or the code changes underneath it.
    let active_on_current = group_status(&group).is_active() && !has_newer_changes;
    let already_viewing = group.summary.as_ref().is_some_and(|summary| {
        review.historical_review.with(|shown| {
            shown.as_ref().map(|h| h.group.id.as_str()) == Some(summary.group.id.as_str())
        })
    });
    let open: Option<Rc<dyn Fn(OpenIn)>> = if active_on_current || already_viewing {
        None
    } else {
        match group.summary.clone() {
            Some(summary) => {
                let openable = (summary.snapshot.manifest_path.is_some()
                    && summary.snapshot.diff_path.is_some())
                    || summary.group.status == perch_core::ReviewGroupStatus::Empty;
                openable.then(|| -> Rc<dyn Fn(OpenIn)> {
                    let backend = backend.clone();
                    Rc::new(move |open_in| {
                        if open_in == OpenIn::NewWindow {
                            return crate::windows::open_snapshot(app, summary.clone());
                        }
                        let request_id =
                            backend.open_review_snapshot(&summary.group.item_id, &summary.group.id);
                        app.begin_historical_review(review, summary.clone(), request_id);
                    })
                })
            }
            None => group
                .runs
                .first()
                .and_then(|run| Some((run.item_id.clone()?, run.review_attempt_id.clone()?)))
                .map(|(item_id, attempt_id)| -> Rc<dyn Fn(OpenIn)> {
                    let backend = backend.clone();
                    Rc::new(move |open_in| {
                        if open_in == OpenIn::NewWindow {
                            return crate::windows::open_agent(
                                app,
                                crate::windows::AgentOpen::ReviewAttempt {
                                    item_id: item_id.clone(),
                                    attempt_id: attempt_id.clone(),
                                },
                            );
                        }
                        let navigation_id =
                            backend.view_review_attempt_owner(&item_id, &attempt_id);
                        app.begin_agent_review_navigation(
                            review,
                            item_id.clone(),
                            attempt_id.clone(),
                            navigation_id,
                        );
                    })
                }),
        }
    };

    if let Some(open) = open {
        parts.push(open_snapshot_action(review, open).into_any());
    }
    Stack::vertical_from_iter(parts)
        .debug_name("agent-review-body")
        .style(|s| {
            s.flex_col()
                .width_full()
                .gap(8.0)
                .max_width_full()
                .padding_vert(10.0)
                .padding_horiz(14.0)
        })
}

fn open_snapshot_action(review: ReviewState, open: Rc<dyn Fn(OpenIn)>) -> impl IntoView {
    super::link_text_action(
        || "Open snapshot".to_string(),
        false,
        move |open_in| {
            if open_in == OpenIn::Here {
                super::close(review, false);
            }
            open(open_in);
        },
    )
    .debug_name("agent-review open snapshot")
}

#[derive(Debug, Clone, PartialEq)]
struct FindingRow {
    thread_id: String,
    severity: perch_core::FindingSeverity,
    line: String,
    /// The lines its comment is on, and how the row names them.
    at: Option<perch_core::Anchor>,
    place: Option<String>,
    /// Fixed or Dismissed, once it is either.
    settled: Option<&'static str>,
    /// Whether its thread has anything in it to show.
    shown: bool,
    /// Whether the finding's anchored lines sit in test code.
    test_code: bool,
}

/// What the review found, worst first: each finding's severity, its first
/// line, and where it is, which the row goes to. Read live, so a finding
/// verified or dismissed elsewhere says so here.
fn findings(app: AppState, review: ReviewState, summary: &ReviewGroupSummary) -> impl IntoView {
    let group_id = summary.group.id.clone();
    let item_id = summary.group.item_id.clone();
    let rows = Memo::new(move |_| {
        let mut found: Vec<ReviewFindingSummary> = app
            .review_findings_for(&item_id)
            .iter()
            .filter(|f| f.finding.created_group_id.as_deref() == Some(group_id.as_str()))
            .cloned()
            .collect();
        found.sort_by_key(|f| std::cmp::Reverse(severity_rank(f.severity)));
        review.comment_threads.with(|threads| {
            found
                .into_iter()
                .map(|f| {
                    let thread = threads.iter().find(|t| t.id == f.finding.thread_id);
                    // A finding dismissed with its draft keeps a thread with
                    // nothing in it, which is not drawn: its line is the
                    // title it was reported under.
                    let first = thread.and_then(|t| t.messages.first());
                    let line = finding_line(first.map_or(f.title.as_str(), |m| m.body.as_str()));
                    let anchor = thread.and_then(|t| t.anchor.as_ref());
                    FindingRow {
                        thread_id: f.finding.thread_id.clone(),
                        severity: f.severity,
                        line,
                        at: anchor.cloned(),
                        place: anchor.map(|a| {
                            let file = a.path.rsplit('/').next().unwrap_or(&a.path);
                            format!("{file}:{}", a.line)
                        }),
                        settled: settled_word(&f.finding),
                        shown: first.is_some(),
                        test_code: review.is_test_thread(&f.finding.thread_id),
                    }
                })
                .collect::<Vec<_>>()
        })
    });
    let counts = Memo::new(move |_| {
        rows.with(|rows| comment_filter::Counts::new(rows.iter().map(|r| r.test_code)))
    });
    let list = dyn_container(
        move || (rows.get(), review.comment_filter.get()),
        move |(mut rows, filter)| {
            rows.retain(|row| filter.matches(row.test_code));
            if rows.is_empty() {
                return Label::new("No findings match this filter.")
                    .style(|s| s.font_size(theme::TEXT_META).color(theme::fg_muted()))
                    .into_any();
            }
            Container::new(
                Stack::vertical_from_iter(
                    rows.into_iter()
                        .enumerate()
                        .map(|(i, row)| finding_row(review, row, i == 0).into_any()),
                )
                .style(|s| s.flex_col().width_full().max_width_full()),
            )
            .style(|s| s.min_width_full().max_width_full())
            .debug_name("agent-review-findings")
            .style(|s| {
                s.width_full()
                    .border(1.0)
                    .border_color(theme::border_muted())
                    .border_radius(theme::RADIUS)
            })
            .into_any()
        },
    )
    .style(|s| s.width_full());
    Stack::vertical((comment_filter::bar(review, "Findings", counts), list))
        // The header already explains an empty, pending, or incomplete result.
        .style(move |s| {
            s.flex_col()
                .width_full()
                .gap(6.0)
                .apply_if(rows.with(Vec::is_empty), |s| s.hide())
        })
}

/// A finding: its severity, its first line and where it is. A press goes
/// to its comment in Code and folds the panel. A finding with no line, as on a
/// thread about the whole change, goes to its thread on Conversation. So
/// does a fixed or dismissed one, whose thread Code leaves out, and which
/// opens on Conversation, where it is folded.
fn finding_row(review: ReviewState, row: FindingRow, first: bool) -> impl IntoView {
    let (ink, fill) = severity_inks(row.severity);
    let severity = finding_severity_label(row.severity);
    let FindingRow {
        thread_id,
        line,
        at,
        place,
        settled,
        shown,
        test_code,
        ..
    } = row;
    let faded = settled.is_some();
    let linked = at.is_some() || shown;
    let go = move |open_in| {
        let folded_away = shown
            && review.comment_threads.with_untracked(|threads| {
                threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .is_some_and(|t| !review.thread_visible(t))
            });
        if open_in == OpenIn::Here {
            super::close(review, false);
        }
        CodeLink::Thread {
            id: thread_id.clone(),
            anchor: if folded_away { None } else { at.clone() },
        }
        .open(review, open_in);
    };
    // Where it is, and whether it is settled, under its line, which has
    // the row's width to itself.
    let meta = [place, settled.map(str::to_string)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
    let has_meta = !meta.is_empty();
    let row = Stack::horizontal((
        badge(move || severity.to_string(), ink, fill, None)
            .style(|s| s.flex_shrink(0.0_f32).margin_top(1.0)),
        Stack::vertical((
            Label::derived(move || line.clone()).style(move |s| {
                s.font_size(theme::TEXT_META)
                    .color(if faded {
                        theme::fg_subtle()
                    } else {
                        theme::fg()
                    })
                    .text_ellipsis()
                    .width_full()
                    .min_width(0.0)
                    .selectable(false)
            }),
            Label::derived(move || meta.clone())
                .debug_name("agent-review-place")
                .style(move |s| {
                    s.font_size(theme::TEXT_BADGE)
                        .font_family(theme::CODE_FONT_STACK.to_string())
                        .color(theme::fg_subtle())
                        .text_ellipsis()
                        .width_full()
                        .min_width(0.0)
                        .selectable(false)
                        .apply_if(!has_meta, |s| s.hide())
                }),
        ))
        .style(|s| {
            s.flex_col()
                .gap(2.0)
                .min_width(0.0)
                .flex_grow(1.0_f32)
                .flex_basis(0.0)
        }),
        if test_code {
            crate::review::threads::test_code_badge(Some(review.comment_filter))
                .style(|s| s.flex_shrink(0.0_f32).margin_top(1.0))
                .into_any()
        } else {
            Empty::new().style(|s| s.hide()).into_any()
        },
    ))
    .debug_name("agent-review-finding-row")
    .style(move |s| {
        s.items_start()
            .width_full()
            .gap(8.0)
            .min_height(30.0)
            .padding_horiz(8.0)
            .padding_vert(6.0)
            .apply_if(!first, |s| {
                s.border_top(1.0).border_color(theme::border_muted())
            })
    });
    if linked {
        on_link_press(row, go)
            .style(|s| s.hover(|s| s.background(theme::canvas_hover())))
            .into_any()
    } else {
        row.into_any()
    }
}

/// A reviewer opens its grouped activity. Full log is also available
/// directly, and either view has a way back to this review.
fn reviewers(
    app: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    group: &AgentReviewRunGroup,
) -> impl IntoView {
    let mut rows = Vec::new();
    for run in &group.runs {
        let incomplete = group
            .summary
            .as_ref()
            .is_some_and(|s| run_incomplete(s, run));
        rows.push(reviewer(app, review, backend.clone(), run.clone(), incomplete).into_any());
    }
    if let Some(summary) = &group.summary {
        // A review can start, or a second reviewer can queue, before
        // there is a corresponding run in the local history page.
        for attempt in &summary.attempts {
            if group
                .runs
                .iter()
                .any(|r| r.review_attempt_id.as_deref() == Some(&attempt.id))
            {
                continue;
            }
            let name = crate::review::threads::agent_name(
                &attempt.backend,
                &attempt.model,
                &attempt.effort,
            );
            let label = format!("{name} · {}", review_launch::phase_label(attempt.phase));
            let label = Label::new(label)
                .debug_name("agent-review-attempts")
                .style(|s| {
                    s.font_size(theme::TEXT_META)
                        .color(theme::fg_muted())
                        .padding(8.0)
                        .min_width(0.0)
                        .text_ellipsis()
                        .flex_grow(1.0_f32)
                });
            let log = if let Some(id) = attempt.run_id.clone() {
                log_action(app, review, backend.clone(), id).into_any()
            } else {
                Empty::new().style(|s| s.hide()).into_any()
            };
            rows.push(
                Stack::horizontal((label, log))
                    .style(|s| s.items_center().width_full())
                    .into_any(),
            );
        }
        if rows.is_empty() && !summary.group.status.is_active() {
            rows.push(
                Label::new("No reviewer attempts were admitted")
                    .debug_name("agent-review-attempts")
                    .style(|s| s.font_size(theme::TEXT_META).color(theme::fg_muted()))
                    .into_any(),
            );
        }
    }
    let empty = rows.is_empty();
    Stack::vertical_from_iter(rows)
        .debug_name("agent-review-reviewers")
        .style(move |s| {
            s.flex_col()
                .width_full()
                .gap(2.0)
                .apply_if(empty, |s| s.hide())
        })
}

fn reviewer(
    app: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    initial: AgentRunSummary,
    incomplete: bool,
) -> impl IntoView {
    let id = initial.id.clone();
    let name =
        crate::review::threads::agent_name(&initial.backend, &initial.model, &initial.effort);
    let status = initial.status;
    let color = if status == AgentRunStatus::Completed && incomplete {
        theme::notice_fg
    } else {
        status_color(status)
    };
    let dot = if status.may_stop() {
        live_dot(app, 7.0).into_any()
    } else {
        Empty::new()
            .style(move |s| s.size(7.0, 7.0).border_radius(3.5).background(color()))
            .into_any()
    };
    let run = {
        let id = id.clone();
        Memo::new(move |_| app.agent_run(&id).unwrap_or_else(|| initial.clone()))
    };
    let label = Memo::new(move |_| {
        run.with(|r| {
            if status.is_queued() {
                return super::queue_position(app, &r.id)
                    .map(|n| format!("Queue #{n}"))
                    .unwrap_or_else(|| "Queued".into());
            }
            if status.may_stop() {
                if let Some(action) = super::detail::latest_action(r) {
                    return action;
                }
            }
            if incomplete && status == AgentRunStatus::Completed {
                "Incomplete".into()
            } else {
                status.label().to_string()
            }
        })
    });
    let name = Label::new(name).style(|s| {
        s.font_size(theme::TEXT_META)
            .font_weight(theme::weight_emphasis())
            .color(theme::fg())
            .min_width(0.0)
            .text_ellipsis()
            .selectable(false)
    });
    let step = tip_on_overflow(
        Label::derived(move || label.get())
            .debug_name("agent-review-reviewer-status")
            .style(move |s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(if incomplete || status.may_retry() {
                        color()
                    } else {
                        theme::fg_muted()
                    })
                    .min_width(0.0)
                    .width_full()
                    .text_ellipsis()
                    .selectable(false)
            }),
        move || label.get(),
    );
    // Give live commands their own line. Finished reviewers take one
    // compact row each so the findings are visible below them.
    let live = status.may_stop();
    let info = if live {
        Stack::vertical((name, step.style(|s| s.width_full())))
            .style(|s| s.flex_col().gap(3.0))
            .into_any()
    } else {
        Stack::horizontal((
            name,
            step.style(|s| s.min_width(0.0).flex_basis(0.0).flex_grow(1.0_f32)),
        ))
        .style(|s| s.items_center().gap(10.0))
        .into_any()
    };
    let activity_name = format!("agent-review activity:{id}");
    let activity = {
        let backend = backend.clone();
        let id = id.clone();
        on_press(
            Stack::horizontal((
                dot.style(|s| s.flex_shrink(0.0_f32)),
                info.style(|s| s.flex_grow(1.0_f32).flex_basis(0.0).min_width(0.0)),
                Label::derived(move || {
                    run.with(|r| {
                        if status.is_queued() {
                            duration_label(seconds_between(r.queued_at, app.agent_now.get()))
                        } else {
                            elapsed_label(r, || app.agent_now.get())
                        }
                    })
                })
                .style(|s| {
                    s.font_size(theme::TEXT_BADGE)
                        .color(theme::fg_muted())
                        .selectable(false)
                        .flex_shrink(0.0_f32)
                }),
                Label::new("Activity").style(|s| {
                    s.font_size(theme::TEXT_BADGE)
                        .font_weight(theme::weight_emphasis())
                        .color(theme::fg_muted())
                        .margin_left(6.0)
                        .flex_shrink(0.0_f32)
                        .selectable(false)
                }),
            )),
            move || super::expand(app, review, &backend, &id, false),
        )
        .debug_name(activity_name)
        .style(move |s| {
            s.items_center()
                .gap(10.0)
                .min_width(0.0)
                .flex_grow(1.0_f32)
                .flex_basis(0.0)
                .height(if live { 48.0 } else { 32.0 })
                .padding_horiz(8.0)
                .border_radius(theme::RADIUS)
                .hover(|s| s.background(theme::canvas_hover()))
        })
    };
    let row_name = format!("agent-review-reviewer:{id}");
    Stack::horizontal((activity, log_action(app, review, backend, id)))
        .debug_name(row_name)
        .style(|s| s.items_center().width_full().gap(4.0))
}

fn log_action(
    app: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    id: String,
) -> impl IntoView {
    super::text_action(
        || "Full log".to_string(),
        false,
        move || super::show_output(app, review, &backend, &id),
    )
    .debug_name("agent-review raw output")
}

/// A finding's first line as a list shows it, as plain words: without the
/// bold its comment opens with, the severity the chip beside it says, or
/// the backticks round its code.
fn finding_line(body: &str) -> String {
    let line = crate::review::timeline::first_line(body).replace('`', "");
    let line = line.trim_matches(['*', '_']).trim();
    for word in ["Critical", "High", "Medium", "Low", "Note", "Ungraded"] {
        if let Some(rest) = line.strip_prefix(word) {
            let rest = rest.trim_start_matches(['*', '_']).trim_start();
            if let Some(rest) = rest.strip_prefix('\u{b7}') {
                return rest.trim().trim_matches(['*', '_']).trim().to_string();
            }
        }
    }
    line.to_string()
}

/// What a finding that is done with says beside its line.
fn settled_word(finding: &perch_core::Finding) -> Option<&'static str> {
    use perch_core::{FindingDisposition, FindingVerification};
    if finding.disposition == FindingDisposition::Dismissed {
        Some("Dismissed")
    } else if finding.disposition == FindingDisposition::VerifiedFixed
        || finding.verification == FindingVerification::Fixed
    {
        Some("\u{2713} Fixed")
    } else {
        None
    }
}

fn severity_rank(severity: perch_core::FindingSeverity) -> u8 {
    use perch_core::FindingSeverity;
    match severity {
        FindingSeverity::Critical => 5,
        FindingSeverity::High => 4,
        FindingSeverity::Medium => 3,
        FindingSeverity::Low => 2,
        FindingSeverity::Note => 1,
        FindingSeverity::Unknown => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::finding_line;

    use std::sync::Arc;

    use floem::headless::HeadlessHarness;
    use floem::reactive::{SignalGet, SignalUpdate};
    use perch_core::RunStatus;

    use crate::backend::Command;
    use crate::review::model::{AgentPanel, ItemTab, ReviewState};
    use crate::state::AppState;
    use crate::ui::agents::test_support::{
        add, at, click, named, rect, review, reviewer, sent, set_reviews, settle, shown, thread,
        window,
    };

    #[test]
    fn a_findings_line_drops_the_severity_and_bold_its_comment_opens_with() {
        assert_eq!(
            finding_line("**Medium · Parsing scheduler_options repeats the parse.**\n\nMore."),
            "Parsing scheduler_options repeats the parse."
        );
        assert_eq!(finding_line("Plain words."), "Plain words.");
        assert_eq!(
            finding_line("**Ungraded · Cleanup stops too early.**\n\nMore."),
            "Cleanup stops too early."
        );
        assert_eq!(
            finding_line("Why does `fence` take it?"),
            "Why does fence take it?"
        );
    }

    /// A finding of review `group`, in thread `thread`.
    fn finding(
        id: &str,
        thread: &str,
        group: &str,
        severity: perch_core::FindingSeverity,
    ) -> crate::review::model::ReviewFindingSummary {
        let when = crate::ui::agents::test_support::at("2026-09-19T10:00:00Z");
        crate::review::model::ReviewFindingSummary {
            finding: perch_core::Finding {
                id: id.into(),
                item_id: "pr".into(),
                stable_key: id.into(),
                thread_id: thread.into(),
                created_group_id: Some(group.into()),
                disposition: perch_core::FindingDisposition::Open,
                verification: perch_core::FindingVerification::Present,
                dismissal_reason: None,
                possible_duplicate_of: None,
                duplicate_of: None,
                primary_observation_id: None,
                last_verified_snapshot_id: None,
                last_verified_head_sha: None,
                last_checked_snapshot_id: None,
                last_checked_head_sha: None,
                created_at: when,
                updated_at: when,
            },
            severity,
            primary_attempt_id: None,
            attributions: Vec::new(),
            seen_in_reviews: vec![3],
            backend: None,
            model: None,
            original_review_number: Some(3),
            title: format!("{id} as reported"),
            other_reviews: Vec::new(),
        }
    }

    /// Three reviews of the pull request, #3 by the reviewer `claude-run`
    /// with two findings, with Agents open.
    fn review_list() -> (HeadlessHarness, AppState, ReviewState) {
        let (mut harness, app, state, _) = window();
        add(
            app,
            &[reviewer(
                "claude-run",
                "attempt-claude",
                RunStatus::Completed,
                5,
            )],
        );
        let mut latest = review(3, &["attempt-claude"]);
        latest.group.new_findings = 2;
        set_reviews(app, vec![review(1, &[]), review(2, &[]), latest]);
        state.set_comment_threads(Arc::new(vec![
            thread("t-low", "**Low · A comment is stale.**", 3),
            thread("t-high", "**High · The lock is held across an await.**", 7),
        ]));
        for (id, thread, severity) in [
            ("f-low", "t-low", perch_core::FindingSeverity::Low),
            ("f-high", "t-high", perch_core::FindingSeverity::High),
        ] {
            app.update_review_finding("pr".into(), finding(id, thread, "group-3", severity));
        }
        settle(&mut harness);
        click(&mut harness, "agents-button");
        assert!(state.agents_open());
        (harness, app, state)
    }

    #[test]
    fn reviews_are_listed_once_in_reverse_order_and_return_to_the_selected_scope() {
        let (mut harness, _, state) = review_list();
        click(&mut harness, "agents-this-item");
        let line_y = |id| rect(&harness, &format!("agents-list-review:group-{id}")).y0;
        assert!(line_y(3) < line_y(2) && line_y(2) < line_y(1));
        assert!(shown(&harness, "2 new findings"));
        click(&mut harness, "agents-list-review:group-2");
        assert_eq!(
            state.agent_panel.get(),
            AgentPanel::Review("group-2".into())
        );
        assert!(!shown(&harness, "agents-list"));
        click(&mut harness, "agents back");
        assert!(harness.is_focused(named(harness.root_id(), "agents-list-review:group-2").unwrap()));
    }

    #[test]
    fn two_reviewers_are_one_job_from_launch_through_their_logs_and_results() {
        let (mut harness, app, state, _) = window();
        app.begin_review_launch("pr");
        settle(&mut harness);
        assert_eq!(app.active_agent_count.get(), 1);
        click(&mut harness, "agents-button");
        assert!(shown(&harness, "agents-list-starting"));

        let mut group = review(1, &["a", "b"]);
        group.group.status = perch_core::ReviewGroupStatus::Reviewing;
        for attempt in &mut group.attempts {
            attempt.phase = perch_core::ReviewerPhase::Reviewing;
        }
        app.update_review_group("pr".into(), group.clone());
        let mut first = reviewer("first", "a", RunStatus::Running, 0);
        let mut second = reviewer("second", "b", RunStatus::Running, 1);
        second.backend = "gemini".into();
        add(app, &[first.clone(), second.clone()]);
        settle(&mut harness);
        assert!(!shown(&harness, "agents-list-starting"));
        assert_eq!(app.active_agent_count.get(), 1);
        assert!(!shown(&harness, "agents-list-run:first"));
        assert!(!shown(&harness, "agents-list-run:second"));
        click(&mut harness, "agents-list-review:group-1");
        assert!(shown(&harness, "agent-review-reviewer:second"));
        click(&mut harness, "agent-review activity:first");
        assert_eq!(state.agent_output().as_deref(), Some("first"));
        assert!(!state.agent_full_log.get());
        click(&mut harness, "agent tab Full log");

        first.status = RunStatus::Completed;
        second.status = RunStatus::Completed;
        for attempt in &mut group.attempts {
            attempt.phase = perch_core::ReviewerPhase::Completed;
        }
        add(app, &[first, second]);
        group.group.status = perch_core::ReviewGroupStatus::Reconciling;
        app.update_review_group("pr".into(), group.clone());
        settle(&mut harness);
        assert_eq!(app.active_agent_count.get(), 1);
        assert!(!shown(&harness, "agents unread"));
        group.group.status = perch_core::ReviewGroupStatus::Completed;
        app.update_review_group("pr".into(), group);
        settle(&mut harness);
        assert!(shown(&harness, "agent log filter"));
        assert_eq!(app.active_agent_count.get(), 0);
        assert!(shown(&harness, "agents unread"));
        click(&mut harness, "agents back");
        assert!(shown(&harness, "No findings"));
        assert!(!shown(&harness, "agents unread"));
        assert!(shown(&harness, "agent-review-reviewer:second"));
        click(&mut harness, "agents back");
        assert!(shown(&harness, "agents-list-review:group-1"));
    }

    fn finding_rows(list: floem::ViewId) -> Vec<floem::ViewId> {
        fn collect(id: floem::ViewId, rows: &mut Vec<floem::ViewId>) {
            if id.debug_name().contains("agent-review-finding-row") {
                rows.push(id);
            } else {
                for child in id.children() {
                    collect(child, rows);
                }
            }
        }
        let mut rows = Vec::new();
        collect(list, &mut rows);
        rows
    }

    #[test]
    fn a_review_lists_its_reviewers_and_findings_worst_first() {
        let (mut harness, _, state) = review_list();
        click(&mut harness, "agents-list-review:group-3");
        assert!(shown(&harness, "agent-review-reviewer:claude-run"));
        assert!(!state.review_open.get());
        let findings = named(harness.root_id(), "agent-review-findings").expect("no findings");
        let rows = finding_rows(findings);
        assert_eq!(rows.len(), 2);
        assert!(
            named(rows[0], "\"The lock is held across an await.\"").is_some(),
            "worst first"
        );
        assert!(named(rows[0], "\"a.rs:7\"").is_some());

        click(&mut harness, "review-control");
        assert!(shown(&harness, "submit-review"));
        assert!(shown(&harness, "agent-review-findings"));
    }

    #[test]
    fn a_finding_goes_to_its_line() {
        let (mut harness, _app, state) = review_list();
        click(&mut harness, "agents-list-review:group-3");
        settle(&mut harness);
        let findings = named(harness.root_id(), "agent-review-findings").unwrap();
        let high = named(findings, "\"The lock is held across an await.\"")
            .unwrap()
            .get_visual_rect_no_clip();
        harness.click(high.center().x, high.center().y);
        settle(&mut harness);
        assert!(!state.agents_open(), "the panel stayed");
        assert_eq!(state.tab.get(), ItemTab::Code);
        assert_eq!(
            state.pending_jump.get(),
            Some(("src/a.rs".to_string(), 6, 0)),
            "not at the finding's line"
        );
    }

    #[test]
    fn enter_on_a_finding_opens_its_line() {
        use floem::prelude::{Code, Key, Modifiers, NamedKey};
        let (mut harness, _, state) = review_list();
        click(&mut harness, "agents-list-review:group-3");
        let list = named(harness.root_id(), "agent-review-findings").unwrap();
        let row = named(list, "agent-review-finding-row").unwrap();
        row.request_focus();
        settle(&mut harness);
        assert!(harness.is_focused(row));
        harness.dispatch_event(crate::ui::tests::key(
            Code::Enter,
            Key::Named(NamedKey::Enter),
            Modifiers::empty(),
        ));
        settle(&mut harness);
        assert!(!state.agents_open());
        assert_eq!(
            state.pending_jump.get(),
            Some(("src/a.rs".to_string(), 6, 0))
        );
    }

    /// The finding spans R75–R79, but deletions put R79 more than a
    /// screen below R75 in the split. The file arrives after the click.
    #[test]
    fn a_finding_centers_its_inline_comment_across_a_large_deletion() {
        let (mut harness, app, state) = crate::review::header::tests::pull_request_harness();
        state.layout.set(crate::review::model::Layout::Split);
        let mut comment = thread("t", "**Medium · Skip obsolete versions.**", 79);
        comment.anchor.as_mut().unwrap().start_line = 75;
        state.set_comment_threads(Arc::new(vec![comment]));
        set_reviews(app, vec![review(3, &[])]);
        app.update_review_finding(
            "pr".into(),
            finding("f", "t", "group-3", perch_core::FindingSeverity::Medium),
        );
        super::super::open_review(state, "group-3".into());
        settle(&mut harness);
        click(&mut harness, "\"Skip obsolete versions.\"");
        assert_eq!(state.active.get().as_deref(), Some("src/a.rs"));

        let head: String = (1..=160).map(|i| format!("line {i}\n")).collect();
        let base = head.replace("line 79\n", &format!("{}line 79\n", "removed\n".repeat(60)));
        let file = crate::backend::build_loaded_file(
            "src/a.rs".into(),
            head,
            base,
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            String::new(),
        );
        state.toggle_whole();
        state.finish_load("src/a.rs", Arc::new(file));
        settle(&mut harness);
        let pane = rect(&harness, "tinted editor");
        let card = rect(&harness, "inline-card:t");
        assert!(
            (card.y0 - pane.center().y).abs() <= crate::theme::code_line_height() as f64,
            "the comment should start midway down the code pane: {card:?} in {pane:?}"
        );

        // A regular jump to the start of the same range still shows R75.
        state.go_to_file("src/a.rs", Some((74, 0)));
        settle(&mut harness);
        assert!(rect(&harness, "inline-card:t").y0 > pane.y1);
    }

    /// A dismissed finding's row goes to its thread on Conversation and
    /// opens it there, not to its line, where Code leaves the thread out.
    #[test]
    fn a_dismissed_finding_goes_to_its_thread() {
        let (mut harness, _app, state) = review_list();
        state
            .settled_findings
            .set(std::iter::once("t-high".to_string()).collect());
        click(&mut harness, "agents-list-review:group-3");
        settle(&mut harness);
        assert!(state.is_folded("t-high"));
        let findings = named(harness.root_id(), "agent-review-findings").unwrap();
        let high = named(findings, "\"The lock is held across an await.\"")
            .unwrap()
            .get_visual_rect_no_clip();
        harness.click(high.center().x, high.center().y);
        settle(&mut harness);
        assert!(!state.agents_open(), "the panel stayed");
        assert_eq!(state.tab.get(), ItemTab::Conversation);
        assert_eq!(state.pending_jump.get(), None, "it went to the line");
        assert!(!state.is_folded("t-high"), "the thread is still folded");
        assert!(
            [state.pending_focus_card.get(), state.focus_card.get()]
                .contains(&Some(crate::review::doc::CardId::Thread("t-high".into()))),
            "the thread was not asked for"
        );
    }

    #[test]
    fn a_saved_log_opens_without_paging_back_through_run_history() {
        let (mut harness, app, state, mut commands) = window();
        let mut old = review(1, &["old-attempt"]);
        old.attempts[0].run_id = Some("old-run".into());
        set_reviews(app, vec![old]);
        click(&mut harness, "agents-button");
        click(&mut harness, "agents-list-review:group-1");
        click(&mut harness, "agent-review raw output");
        assert!(sent(&mut commands).iter().any(|c| matches!(c,
            Command::LoadAgentRunDetail { run_id } if run_id == "old-run")));
        assert!(shown(&harness, "Loading run"));
        assert!(shown(&harness, "Review #1"));
        let run = reviewer("old-run", "old-attempt", RunStatus::Completed, 1);
        app.set_agent_run_detail(&run, vec![], false);
        settle(&mut harness);
        assert!(shown(&harness, "agent log filter"));
        click(&mut harness, "agents back");
        assert_eq!(
            state.agent_panel.get(),
            AgentPanel::Review("group-1".into())
        );
        assert!(shown(&harness, "agent-review-reviewer:old-run"));
    }

    #[test]
    fn raw_output_opens_the_log_below_the_document() {
        let (mut harness, _app, state) = review_list();
        click(&mut harness, "agents-list-review:group-3");
        settle(&mut harness);
        let reviewer = named(harness.root_id(), "agent-review-reviewer:claude-run").unwrap();
        let raw = named(reviewer, "agent-review raw output")
            .unwrap()
            .get_visual_rect_no_clip();
        harness.click(raw.center().x, raw.center().y);
        settle(&mut harness);
        assert_eq!(state.agent_output().as_deref(), Some("claude-run"));
        let panel = rect(&harness, "agent-output-panel");
        assert!(panel.height() > 100.0);
        assert!(!state.review_open.get());
        assert!(state.agent_full_log.get());
        assert!(panel.y0 >= rect(&harness, "pane-body").y1);
        assert!(shown(&harness, "agent log filter"));
        assert!(shown(&harness, "agent-run-inline"));

        click(&mut harness, "agents back");
        assert!(shown(&harness, "agent-review-findings"));
        assert_eq!(
            state.agent_panel.get(),
            AgentPanel::Review("group-3".into())
        );
        click(&mut harness, "close Agents tab");
        assert_eq!(state.agent_output(), None);
        assert!(!shown(&harness, "agent-output-panel"));
        assert!(!state.review_open.get());
    }

    /// An open review and a reviewer's raw output over it go dark with the
    /// system.
    #[test]
    fn goes_dark_with_the_system() {
        let (mut harness, _app, _state) = review_list();
        click(&mut harness, "agents-list-review:group-3");
        click(&mut harness, "agent-review raw output");
        settle(&mut harness);
        assert!(shown(&harness, "agent-output-panel"));
        let left = crate::theme::dark_check::light_left(&mut harness);
        assert!(
            left.is_empty(),
            "light colours left in dark:\n{}",
            left.join("\n")
        );
    }

    /// Press `action` on the line of review `key`.
    fn press(harness: &mut HeadlessHarness, key: &str, action: &str) {
        let line = named(harness.root_id(), &format!("agent-review:{key}")).expect("no line");
        let at = named(line, action)
            .unwrap_or_else(|| panic!("no {action} on {key}"))
            .get_visual_rect_no_clip()
            .center();
        harness.click(at.x, at.y);
        settle(harness);
    }

    /// A review no reviewer was admitted to is listed all the same, says
    /// so, and opens to what it was asked to focus on and its attempts.
    #[test]
    fn a_review_without_runs_says_what_it_was_asked() {
        let (mut harness, app, state, _) = window();
        let mut empty = review(4, &[]);
        empty.group.status = perch_core::ReviewGroupStatus::Empty;
        empty.group.instructions = Some("Look at the locking.".into());
        set_reviews(app, vec![empty]);
        settle(&mut harness);
        click(&mut harness, "agents-button");
        assert!(shown(&harness, "No reviewer admitted"));
        click(&mut harness, "agents-list-review:group-4");
        assert_eq!(
            state.agent_panel.get(),
            AgentPanel::Review("group-4".into())
        );
        let instructions =
            named(harness.root_id(), "agent-review-instructions").expect("no instructions");
        assert!(instructions.get_visual_rect_no_clip().height() > 0.0);
        assert!(named(instructions, "Look at the locking.").is_some());
        let attempts = named(harness.root_id(), "agent-review-attempts").expect("no attempts");
        assert!(named(attempts, "No reviewer attempts were admitted").is_some());
    }

    #[test]
    fn a_running_review_stops_and_a_failed_one_retries() {
        let (mut harness, app, state, mut commands) = window();
        let mut gem = reviewer("gemini-run", "attempt-claude", RunStatus::Running, 4);
        gem.backend = "gemini".into();
        gem.model = "gemini-neon-4".into();
        gem.effort = "xhigh".into();
        gem.latest_activity = Some("Ran git status".into());
        add(app, &[gem]);
        let mut running = review(3, &["attempt-claude"]);
        running.group.status = perch_core::ReviewGroupStatus::Reviewing;
        running.attempts[0].backend = "gemini".into();
        running.attempts[0].run_id = Some("gemini-run".into());
        running.attempts[0].phase = perch_core::ReviewerPhase::Reviewing;
        running.snapshot.manifest_path = Some("/tmp/manifest".into());
        running.snapshot.diff_path = Some("/tmp/diff".into());
        set_reviews(app, vec![running]);
        app.agent_now.set(at("2026-09-19T11:04:00Z"));
        settle(&mut harness);
        click(&mut harness, "review-control");
        assert!(state.review_open.get());
        let agents_tab = named(harness.root_id(), "review-popover-tab:agents").unwrap();
        assert!(named(agents_tab, "spinner").is_none());
        click(&mut harness, "review-popover-tab:agents");
        assert!(!shown(&harness, "agent-review:group-3"));
        assert!(!shown(&harness, "run-review"));
        click(&mut harness, "review-view-agents");
        assert!(!state.review_open.get());
        assert!(shown(&harness, "4m 00s"));
        let line = named(harness.root_id(), "agent-review:group-3").unwrap();
        assert!(named(line, "spinner").is_some());
        assert!(named(line, "agent-review retry").is_none());
        let reviewer_row = named(harness.root_id(), "agent-review-reviewer:gemini-run").unwrap();
        assert!(named(reviewer_row, "\"Gemini Neon 4 (xhigh)\"").is_some());
        assert!(named(reviewer_row, "Ran git status").is_some());
        assert!(named(line, "agent-review open snapshot").is_none());

        sent(&mut commands);
        press(&mut harness, "group-3", "agent-review stop");
        assert!(
            sent(&mut commands).iter().any(|c| matches!(
                c,
                Command::StopReviewGroup { group_id } if group_id == "group-3"
            )),
            "Stop did not stop the review"
        );

        let mut failed = review(3, &["attempt-claude"]);
        failed.group.status = perch_core::ReviewGroupStatus::Failed;
        failed.attempts[0].phase = perch_core::ReviewerPhase::Failed;
        failed.snapshot.manifest_path = Some("/tmp/manifest".into());
        failed.snapshot.diff_path = Some("/tmp/diff".into());
        set_reviews(app, vec![failed]);
        settle(&mut harness);
        assert!(shown(&harness, "\"Failed\""));
        let line = named(harness.root_id(), "agent-review:group-3").unwrap();
        assert!(named(line, "agent-review stop").is_none());
        assert!(
            named(line, "agent-review open snapshot").is_some(),
            "Open snapshot returns once the review is no longer running"
        );
        press(&mut harness, "group-3", "agent-review retry");
        assert!(
            sent(&mut commands).iter().any(|c| matches!(
                c,
                Command::RetryReviewAttempt { attempt_id } if attempt_id == "attempt-claude"
            )),
            "Retry did not run the reviewer again"
        );
        assert!(state.agents_open(), "an action shut the panel");
    }

    #[test]
    fn a_review_revealed_before_its_record_opens_once_it_comes() {
        let (mut harness, app, state, _) = window();
        add(
            app,
            &[reviewer(
                "claude-run",
                "attempt-claude",
                RunStatus::Completed,
                5,
            )],
        );
        settle(&mut harness);
        state.pending_run_reveal.set(Some("claude-run".into()));
        settle(&mut harness);
        assert_eq!(
            state.agent_panel.get(),
            AgentPanel::Review("attempt:attempt-claude".into())
        );
        assert!(!state.review_open.get());

        set_reviews(app, vec![review(2, &[]), review(3, &["attempt-claude"])]);
        settle(&mut harness);
        assert_eq!(
            state.agent_panel.get(),
            AgentPanel::Review("group-3".into())
        );
        assert!(shown(&harness, "agent-review-reviewer:claude-run"));
        assert!(!shown(&harness, "review-popover-tab:your-review"));
    }

    #[test]
    fn the_launcher_keeps_its_settings_and_never_embeds_history() {
        let (mut harness, app, state, _) = window();
        click(&mut harness, "review-control");
        click(&mut harness, "review-popover-tab:agents");
        assert!(shown(&harness, "review-instructions"));
        set_reviews(app, vec![review(1, &[])]);
        settle(&mut harness);
        assert!(shown(&harness, "review-instructions"));
        assert!(shown(&harness, "run-review"));
        assert!(!shown(&harness, "agent-review:group-1"));
        assert!(!state.agents_open());
    }

    #[test]
    fn long_reviews_scroll_under_the_agents_header() {
        let (mut harness, app, state, _) = window();
        let mut summary = review(2, &[]);
        summary.group.instructions = Some("Look at the locking. ".repeat(400));
        set_reviews(app, vec![summary]);
        super::super::open_review(state, "group-2".into());
        settle(&mut harness);
        let screen = harness.root_id().get_visual_rect_no_clip();
        let panel = rect(&harness, "bottom drawer");
        assert!(panel.y1 <= screen.y1);
        let heading = rect(&harness, "agents heading");
        let body = rect(&harness, "agent-review-body");
        assert!(body.y0 >= heading.y1 && body.height() > panel.height());
        harness.scroll_down(body.center().x, panel.center().y, 100.0);
        settle(&mut harness);
        assert_eq!(heading, rect(&harness, "agents heading"));
        assert!(rect(&harness, "agent-review-body").y0 < body.y0);
    }

    /// An incomplete ingestion never presents as a clean "nothing found"
    /// review: its header says `incomplete`, `Nothing found.` is hidden, the
    /// reviewer row reads `Incomplete`, and Retry is offered.
    #[test]
    fn an_incomplete_review_does_not_say_nothing_found_and_offers_retry() {
        let (mut harness, app, state, mut commands) = window();
        add(
            app,
            &[reviewer(
                "gemini-run",
                "attempt-gemini",
                RunStatus::Completed,
                5,
            )],
        );
        let mut incomplete = review(5, &["attempt-gemini"]);
        incomplete.attempts[0].backend = "gemini".into();
        incomplete.attempts[0].run_id = Some("gemini-run".into());
        incomplete.attempts[0].ingestion_state = perch_core::ReviewIngestionState::Incomplete;
        incomplete.attempts[0].diagnostics = Some("the reviewer ended without an answer".into());
        set_reviews(app, vec![incomplete]);
        settle(&mut harness);
        click(&mut harness, "agents-button");
        assert!(shown(&harness, "Incomplete"));
        click(&mut harness, "agents-list-review:group-5");
        assert_eq!(
            state.agent_panel.get(),
            AgentPanel::Review("group-5".into())
        );
        assert!(!shown(&harness, "No findings"));
        assert!(!shown(&harness, "Nothing found."));
        let note = named(harness.root_id(), "agent-review-note").expect("missing unread note");
        assert!(named(
            note,
            "Gemini review incomplete · the reviewer ended without an answer"
        )
        .is_some());
        let status = named(harness.root_id(), "agent-review-reviewer-status")
            .expect("missing reviewer status");
        assert!(
            named(status, "Incomplete").is_some(),
            "incomplete reviewer row should show Incomplete, not Completed"
        );
        sent(&mut commands);
        press(&mut harness, "group-5", "agent-review retry");
        assert!(
            sent(&mut commands).iter().any(|c| matches!(
                c,
                Command::RetryReviewAttempt { attempt_id } if attempt_id == "attempt-gemini"
            )),
            "Retry did not retry the incomplete attempt"
        );
    }

    #[test]
    fn comment_filter_in_an_agent_review_uses_its_own_counts_and_the_shared_selection() {
        use crate::review::model::CommentFilter;

        let (mut harness, _, state) = review_list();
        state.set_test_threads(Arc::new(["t-low".into()].into()));
        state.comment_filter.set(CommentFilter::Tests);
        click(&mut harness, "agents-list-review:group-3");
        let body = named(harness.root_id(), "agent-review-body").unwrap();
        assert!(named(body, "Tests  1").is_some());
        assert!(named(body, "A comment is stale.").is_some());
        assert!(named(body, "The lock is held").is_none());
        let pick = |h: &mut HeadlessHarness, name| {
            let at = named(body, name)
                .unwrap()
                .get_visual_rect_no_clip()
                .center();
            h.click(at.x, at.y);
            settle(h);
        };
        pick(&mut harness, "comment-filter:Non-test");
        assert_eq!(state.comment_filter.get(), CommentFilter::NonTest);
        assert!(named(body, "The lock is held").is_some());
        assert!(named(body, "A comment is stale.").is_none());
        state.set_test_threads(Arc::new(["t-low".into(), "t-high".into()].into()));
        settle(&mut harness);
        assert!(named(body, "No findings match this filter.").is_some());
        assert!(named(body, "Nothing found.").is_none());
        pick(&mut harness, "comment-filter:All");
        assert!(named(body, "The lock is held").is_some());
        assert!(named(body, "A comment is stale.").is_some());
        pick(&mut harness, "test-code-pill");
        assert_eq!(state.comment_filter.get(), CommentFilter::Tests);
        assert!(state.agents_open(), "the badge did not navigate");
    }

    #[test]
    fn findings_list_marks_test_code_findings_and_updates_live() {
        use std::collections::BTreeSet;

        let (mut harness, _, state) = review_list();
        click(&mut harness, "agents-list-review:group-3");
        let list = named(harness.root_id(), "agent-review-findings").expect("findings list");
        assert!(named(list, "test-code-pill").is_none());

        state.set_test_threads(Arc::new(BTreeSet::from(["t-low".into()])));
        settle(&mut harness);
        let list = named(harness.root_id(), "agent-review-findings").expect("findings list");
        let rows = finding_rows(list);
        assert_eq!(rows.len(), 2);
        // Sorted worst-first: High (prod) first, Low (test) second.
        assert!(named(rows[0], "test-code-pill").is_none());
        let pill = named(rows[1], "test-code-pill").expect("test finding shows Test pill");
        assert!(harness.get_layout_rect(pill).width() > 0.0);

        let left = crate::theme::dark_check::light_left(&mut harness);
        assert!(
            left.is_empty(),
            "light colours left in dark:\n{}",
            left.join("\n")
        );
    }
}
