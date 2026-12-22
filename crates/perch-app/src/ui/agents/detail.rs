//! Compact activity and a searchable transcript for the expanded agent panel.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use floem::event::EventPropagation;
use floem::peniko::kurbo::Point;
use floem::prelude::*;
use floem::reactive::{Memo, RwSignal, SignalGet, SignalUpdate, SignalWith};
use floem::style::{Position, TextOverflow};
use floem::text::{OverflowWrap, WordBreakStrength};
use floem::views::scroll::ScrollChanged;
use floem::views::{
    dyn_container, dyn_stack, Container, Decorators, Empty, Label, ScrollExt, Stack, TextInput,
};
use perch_core::comments::{RunEvent, RunEventRecord};

use crate::backend::Backend;
use crate::icons::SidebarIcon;
use crate::review::model::ReviewState;
use crate::review::run_view::{icon_of, single_line, step_line, StepKind};
use crate::state::AppState;
use crate::theme;
use crate::ui::widgets::{on_press, sidebar_glyph};

use super::model::{AgentRunPurpose, AgentRunStatus, AgentRunSummary};
use super::{status_color, text_action};

pub fn close(review: ReviewState) {
    if review.agent_output.with_untracked(Option::is_some) {
        review.agent_output.set(None);
    }
}

pub(super) fn inline(
    state: AppState,
    backend: Rc<Backend>,
    initial: AgentRunSummary,
    on_close: impl Fn() + 'static,
) -> impl IntoView {
    let query = RwSignal::new(String::new());
    let id = Arc::new(initial.id.clone());
    let pin_id = id.clone();
    state.pin_agent_run_events(&pin_id);
    let name =
        crate::review::threads::agent_name(&initial.backend, &initial.model, &initial.effort);
    let filter = TextInput::new(query)
        .placeholder("Filter commands, files, and narration")
        .debug_name("agent log filter")
        .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
            if key.code == Code::Escape && key.modifiers.is_empty() {
                if !query.with_untracked(String::is_empty) {
                    query.set(String::new());
                } else {
                    on_close();
                }
                EventPropagation::Stop
            } else {
                EventPropagation::Continue
            }
        })
        .style(|s| {
            s.font_size(theme::TEXT_META)
                .height(28.0)
                .padding_horiz(8.0)
                .min_width(0.0)
                .flex_grow(1.0_f32)
                .color(theme::fg())
                .background(theme::canvas())
                .border(1.0)
                .border_color(theme::border())
                .border_radius(theme::RADIUS)
                .focus(|s| s.border_color(theme::accent_ring()))
        });
    Stack::vertical((
        Stack::horizontal((
            filter,
            Label::derived(move || name.clone()).style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::fg_muted())
                    .text_ellipsis()
                    .min_width(0.0)
            }),
        ))
        .style(|s| {
            s.items_center()
                .width_full()
                .gap(10.0)
                .padding_horiz(12.0)
                .padding_bottom(6.0)
                .flex_shrink(0.0_f32)
        }),
        detail_body(state, backend, id, Arc::new(initial), query),
    ))
    .debug_name("agent-run-inline")
    .on_cleanup(move || state.unpin_agent_run_events(&pin_id))
    .style(|s| s.size_full().flex_col().min_height(0.0))
}

fn current_run(state: AppState, id: &str, initial: &AgentRunSummary) -> AgentRunSummary {
    state.agent_run(id).unwrap_or_else(|| initial.clone())
}

fn current_events(state: AppState, id: &str) -> Arc<Vec<RunEventRecord>> {
    state
        .agent_run_events
        .with(|all| all.get(id).cloned())
        .unwrap_or_else(|| Arc::new(Vec::new()))
}

/// Follow new events until the reader scrolls up or filters the log.
fn detail_body(
    state: AppState,
    backend: Rc<Backend>,
    id: Arc<String>,
    initial: Arc<AgentRunSummary>,
    query: RwSignal<String>,
) -> impl IntoView {
    let activity_id = id.clone();
    let activity_initial = initial.clone();
    let result_id = id.clone();
    let result_initial = initial.clone();
    let usage_id = id.clone();
    let usage_initial = initial.clone();
    let request_empty = initial.request.trim().is_empty();
    let content = Stack::vertical((
        request_section(initial.request.clone()).style(move |s| {
            s.apply_if(request_empty || !query.with(String::is_empty), |s| s.hide())
        }),
        activity_section(state, backend, activity_id, activity_initial, query),
        result_section(state, result_id, result_initial, query),
        usage_section(state, usage_id, usage_initial, query),
    ))
    .debug_name("agent-log-content")
    .style(|s| s.flex_col().width_full().gap(22.0).padding(16.0));
    let content_id = content.view_id();
    let follow = RwSignal::new(true);
    let revision_id = id.clone();
    let revision_initial = initial.clone();
    let scroller = Container::new(content)
        .style(|s| s.width_full())
        .scroll()
        .scroll_to(move || {
            let run = current_run(state, &revision_id, &revision_initial);
            let event_count = current_events(state, &revision_id).len();
            let _revision = (
                run.last_event_sequence,
                run.status,
                run.response.len(),
                event_count,
            );
            (follow.get() && query.with(String::is_empty)).then_some(Point::new(0.0, f64::MAX))
        });
    let scroll_id = scroller.view_id();
    let scroller = scroller
        .on_event_stop(
            ScrollChanged::listener(),
            move |_, event: &ScrollChanged| {
                let viewport = scroll_id.get_content_rect_local().height();
                let content = content_id.get_layout_rect_local().height();
                let at_bottom = event.offset.y + viewport >= content - 12.0;
                if follow.get_untracked() != at_bottom {
                    follow.set(at_bottom);
                }
            },
        )
        .debug_name("agent-log-scroll")
        .style(move |s| {
            s.size_full()
                .min_height(0.0)
                .border_top(1.0)
                .border_color(theme::border_muted())
                .background(theme::canvas_subtle())
        });
    let jump = dyn_container(
        move || !follow.get() && query.with(String::is_empty),
        move |show| {
            if show {
                text_action(
                    || "Jump to latest".to_string(),
                    true,
                    move || follow.set(true),
                )
                .into_any()
            } else {
                Empty::new().into_any()
            }
        },
    )
    .style(|s| {
        s.position(Position::Absolute)
            .inset_right(14.0)
            .inset_bottom(12.0)
            .z_index(3)
    });
    Stack::new((scroller, jump)).style(|s| {
        s.flex_col()
            .width_full()
            .flex_grow(1.0_f32)
            .flex_basis(0.0)
            .min_height(0.0)
            .position(Position::Relative)
    })
}

fn heading(text: &'static str) -> impl IntoView {
    Label::derived(move || text.to_string()).style(|s| {
        s.font_size(theme::TEXT_SECTION)
            .font_weight(theme::weight_emphasis())
            .color(theme::fg_subtle())
            .selectable(false)
    })
}

fn request_section(request: String) -> impl IntoView {
    Stack::vertical((
        heading("REQUEST"),
        Container::new(Label::derived(move || request.clone()).style(|s| {
            s.font_size(theme::TEXT_BODY)
                .color(theme::fg())
                .line_height(theme::PROSE_LINE_HEIGHT)
                .text_wrap()
                .width_full()
        }))
        .style(move |s| {
            s.width_full()
                .padding_left(12.0)
                .padding_vert(3.0)
                .border_left(2.0)
                .border_color(theme::accent())
        }),
    ))
    .style(|s| s.flex_col().width_full().gap(9.0))
}

fn activity_section(
    state: AppState,
    backend: Rc<Backend>,
    id: Arc<String>,
    initial: Arc<AgentRunSummary>,
    query: RwSignal<String>,
) -> impl IntoView {
    let rows_id = id.clone();
    let rows = Memo::new(move |_| {
        let run = current_run(state, &rows_id, &initial);
        full_log_rows(
            &run,
            &current_events(state, &rows_id),
            !query.with(String::is_empty),
        )
    });
    let filtered = Memo::new(move |_| {
        let needle = query.get().trim().to_lowercase();
        rows.with(|rows| {
            rows.iter()
                .filter(|row| needle.is_empty() || row.text.to_lowercase().contains(&needle))
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let has_more_id = id.clone();
    let has_more = Memo::new(move |_| state.agent_run_events_page_state(&has_more_id).has_more);
    let page_state_id = id.clone();
    let page_action_id = id.clone();
    let empty_id = id;
    Stack::vertical((
        heading("ACTIVITY"),
        dyn_container(
            move || {
                let page = state.agent_run_events_page_state(&page_state_id);
                let before = current_events(state, &page_state_id)
                    .first()
                    .map(|event| event.sequence);
                (page.has_more, page.loading, before)
            },
            move |(has_more, loading, before)| {
                if !has_more {
                    return Empty::new().into_any();
                }
                let load_backend = backend.clone();
                let run_id = page_action_id.clone();
                text_action(
                    move || {
                        if loading {
                            "Loading earlier activity…".to_string()
                        } else {
                            "Load earlier activity".to_string()
                        }
                    },
                    false,
                    move || {
                        if !loading {
                            if let Some(before) = before {
                                state.set_agent_run_events_loading(&run_id);
                                load_backend.load_agent_run_events(&run_id, before);
                            }
                        }
                    },
                )
                .into_any()
            },
        )
        .style(move |s| s.apply_if(!has_more.get(), |s| s.hide())),
        dyn_stack(
            move || filtered.get(),
            |row| row.clone(),
            |row| {
                Stack::horizontal((
                    Empty::new().style(move |s| {
                        s.size(6.0, 6.0)
                            .border_radius(3.0)
                            .background(if row.ok {
                                theme::fg_subtle()
                            } else {
                                theme::closed()
                            })
                            .margin_top(6.0)
                            .flex_shrink(0.0_f32)
                            .apply_if(row.prose, |s| s.hide())
                    }),
                    Label::derived(move || row.text.clone()).style(move |s| {
                        s.apply_if(row.prose, |s| {
                            s.font_size(theme::TEXT_META)
                                .color(theme::fg())
                                .padding_vert(3.0)
                        })
                        .apply_if(!row.prose, |s| {
                            s.font_size(theme::TEXT_BADGE)
                                .font_family(theme::CODE_FONT_STACK.to_string())
                                .color(if row.ok {
                                    theme::fg_muted()
                                } else {
                                    theme::closed()
                                })
                        })
                        .line_height(theme::PROSE_LINE_HEIGHT)
                        // A hash or a path in a command breaks at the
                        // column's edge rather than running past it.
                        .text_overflow(TextOverflow::Wrap {
                            overflow_wrap: OverflowWrap::Anywhere,
                            word_break: WordBreakStrength::Normal,
                        })
                        .min_width(0.0)
                        .flex_grow(1.0_f32)
                    }),
                ))
                .style(|s| s.items_start().width_full().gap(9.0).padding_vert(2.0))
            },
        )
        .style(move |s| {
            s.flex_col()
                .width_full()
                .apply_if(filtered.with(Vec::is_empty), |s| s.hide())
        }),
        dyn_container(
            move || {
                let empty = filtered.with(Vec::is_empty);
                let loading = state.agent_run_events_page_state(&empty_id).loading;
                (empty, loading)
            },
            move |(empty, loading)| {
                if empty {
                    Label::derived(move || {
                        if loading {
                            "Loading activity…".to_string()
                        } else if !query.with(String::is_empty) {
                            "No matching activity.".to_string()
                        } else {
                            "No tool activity reported.".to_string()
                        }
                    })
                    .style(|s| s.font_size(theme::TEXT_META).color(theme::fg_subtle()))
                    .into_any()
                } else {
                    Empty::new().into_any()
                }
            },
        )
        .style(move |s| s.apply_if(!filtered.with(Vec::is_empty), |s| s.hide())),
    ))
    .style(|s| s.flex_col().width_full().gap(9.0))
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ActivityRow {
    sequence: u64,
    text: String,
    ok: bool,
    prose: bool,
}

/// Narration precedes the last tool or steer. While the run is live,
/// every message stays where it was spoken. The prior-finding verifier
/// has its own structured answer, separate from the reviewer's prose.
fn split_messages<'a>(
    run: &AgentRunSummary,
    events: &'a [RunEventRecord],
) -> (&'a [RunEventRecord], &'a [RunEventRecord]) {
    let mut messages = events;
    let mut reply_at = 0;
    let mut started = false;
    for (index, record) in events.iter().enumerate() {
        // Saved events identify the pass. Live events have temporary IDs,
        // but each process sends exactly one Started event.
        if run.purpose == AgentRunPurpose::Review
            && (record.event_id.starts_with("verify-")
                || (started && matches!(record.event, RunEvent::Started { .. })))
        {
            messages = &events[..index];
            break;
        }
        match record.event {
            RunEvent::Started { .. } => started = true,
            RunEvent::ToolCall { .. } | RunEvent::SteerLanded { .. } => reply_at = index + 1,
            _ => {}
        }
    }
    if run.status.is_active() {
        reply_at = messages.len();
    }
    messages.split_at(reply_at)
}

fn full_log_rows(
    run: &AgentRunSummary,
    events: &[RunEventRecord],
    filtering: bool,
) -> Vec<ActivityRow> {
    let (notes, reply) = split_messages(run, events);
    let show_text = notes.len() + if filtering { reply.len() } else { 0 };
    let mut rows = log_rows(run, events, Some(show_text));
    // In a buffered review even "init" can arrive after the tools. Show
    // session metadata at the beginning, and replayed narration alongside
    // the calls it preceded. Keep sequence numbers intact for paging.
    let mut positions = HashMap::new();
    let mut calls = HashMap::new();
    let mut started = false;
    for record in events {
        match &record.event {
            RunEvent::Started { .. } if !started => {
                started = true;
                if !calls.is_empty() && !record.event_id.starts_with("verify-") {
                    if let Some(first) = events
                        .iter()
                        .find(|r| !matches!(r.event, RunEvent::State { .. }))
                    {
                        positions.insert(record.sequence, first.sequence);
                    }
                }
            }
            RunEvent::ToolCall { id, .. } => {
                calls.insert(id, record.sequence);
            }
            RunEvent::Progress {
                before_tool_id: Some(id),
                ..
            } => {
                if let Some(target) = calls.get(id) {
                    positions.insert(record.sequence, *target);
                }
            }
            _ => {}
        }
    }
    if !positions.is_empty() {
        rows.sort_by_key(|row| {
            let target = positions.get(&row.sequence);
            (target.copied().unwrap_or(row.sequence), target.is_none())
        });
    }
    rows
}

fn activity_rows(run: &AgentRunSummary, events: &[RunEventRecord]) -> Vec<ActivityRow> {
    log_rows(run, events, None)
}

fn log_rows(
    run: &AgentRunSummary,
    events: &[RunEventRecord],
    show_text_before: Option<usize>,
) -> Vec<ActivityRow> {
    if events.is_empty() {
        return run
            .steps
            .iter()
            .filter(|step| {
                !step.ok
                    || (!step.summary.trim().is_empty() && step.summary != "Tool call completed")
            })
            .map(|step| ActivityRow {
                sequence: step.sequence,
                text: step.summary.clone(),
                ok: step.ok,
                prose: false,
            })
            .collect();
    }
    events
        .iter()
        .enumerate()
        .filter_map(|(index, record)| {
            let (text, ok) = match &record.event {
                RunEvent::State { status } => (status.name().to_string(), true),
                RunEvent::ApprovalsChanged { approvals } => (
                    perch_core::RunStep::approvals_changed(*approvals).summary,
                    true,
                ),
                RunEvent::Started { model, .. } => (
                    model
                        .as_ref()
                        .map(|model| format!("Started {model}"))
                        .unwrap_or_else(|| "Started".into()),
                    true,
                ),
                RunEvent::ToolCall {
                    summary, parent_id, ..
                } => (
                    // The code font has no `↳`: it drew a blank.
                    if parent_id.is_some() {
                        format!("└ {summary}")
                    } else {
                        summary.clone()
                    },
                    true,
                ),
                RunEvent::ToolResult {
                    ok: false, summary, ..
                } => (
                    if summary.is_empty() {
                        "Tool call was not allowed".into()
                    } else {
                        summary.clone()
                    },
                    false,
                ),
                RunEvent::ToolResult {
                    ok: true, summary, ..
                } => {
                    if summary.trim().is_empty() {
                        return None;
                    }
                    (summary.clone(), true)
                }
                RunEvent::PermissionDenied { tool, message } => (
                    tool.as_deref()
                        .map(|tool| format!("{tool}: {message}"))
                        .unwrap_or_else(|| message.clone()),
                    false,
                ),
                RunEvent::Steer { text } => (
                    format!("You: {}", text.lines().next().unwrap_or_default()),
                    true,
                ),
                RunEvent::Completed { .. } => ("Completed".into(), true),
                RunEvent::Terminated { message, .. } => (message.clone(), false),
                RunEvent::LegacyStep { summary, ok } => (summary.clone(), *ok),
                RunEvent::Progress { text, .. } | RunEvent::Text { text } => {
                    let limit = show_text_before?;
                    if text.trim().is_empty()
                        || (index >= limit && matches!(record.event, RunEvent::Text { .. }))
                    {
                        return None;
                    }
                    return Some(ActivityRow {
                        sequence: record.sequence,
                        text: text.clone(),
                        ok: true,
                        prose: true,
                    });
                }
                RunEvent::SteerLanded { .. } | RunEvent::Usage { .. } => return None,
            };
            Some(ActivityRow {
                sequence: record.sequence,
                text,
                ok,
                prose: false,
            })
        })
        .collect()
}

/// The most recent useful step, for the monitor and the Agents list.
pub(super) fn latest_action(run: &AgentRunSummary) -> Option<String> {
    run.latest_activity
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "Tool call completed")
        .or_else(|| run.steps.last().map(|step| step.summary.as_str()))
        .map(brief_action)
        .filter(|s| !s.is_empty())
}

/// A review snapshot path can fill the entire status line. Omit that
/// prefix for simple git invocations. The log keeps the command verbatim.
pub(super) fn brief_action(text: &str) -> String {
    let line = single_line(text);
    if let Some((directory, command)) = line
        .strip_prefix("Ran git -C ")
        .and_then(|s| s.split_once(' '))
    {
        if directory.starts_with('/') && !command.is_empty() {
            return format!("Ran git {command}");
        }
    }
    line
}

fn activity_kind(row: &ActivityRow) -> StepKind {
    if !row.ok {
        return StepKind::Other;
    }
    let line = brief_action(row.text.strip_prefix("└ ").unwrap_or(&row.text));
    if ["Ran rg ", "Ran grep ", "Ran git grep "]
        .iter()
        .any(|prefix| line.starts_with(prefix))
    {
        return StepKind::Search;
    }
    step_line(&line).kind
}

/// Only combine adjacent reads or searches. An error always gets a row of
/// its own, even if the command text looks like another successful call.
#[derive(Clone, PartialEq, Eq)]
struct Group {
    kind: StepKind,
    rows: Vec<ActivityRow>,
}

fn groups(rows: Vec<ActivityRow>) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for row in rows {
        let kind = activity_kind(&row);
        if let Some(group) = groups
            .last_mut()
            .filter(|g| matches!(kind, StepKind::Read | StepKind::Search) && g.kind == kind)
        {
            group.rows.push(row);
        } else {
            groups.push(Group {
                kind,
                rows: vec![row],
            });
        }
    }
    groups.reverse();
    groups
}

pub(super) fn activity(app: AppState, initial: AgentRunSummary) -> impl IntoView {
    let run_id = initial.id.clone();
    let terminal_initial = initial.clone();
    let terminal = Memo::new(move |_| {
        let run = current_run(app, &run_id, &terminal_initial);
        let error = (!matches!(run.status, AgentRunStatus::Completed))
            .then(|| run.terminal_display())
            .flatten();
        (run.status, error)
    });
    let groups = Memo::new(move |_| {
        let run = current_run(app, &initial.id, &initial);
        groups(activity_rows(&run, &current_events(app, &initial.id)))
    });
    let open = RwSignal::new(None::<u64>);
    let error_banner = dyn_container(
        move || terminal.get(),
        move |(status, error)| {
            let Some(error) = error else {
                return Empty::new().into_any();
            };
            let outcome_color = status_color(status);
            Container::new(Label::derived(move || error.clone()).style(move |s| {
                s.font_size(theme::TEXT_META)
                    .color(outcome_color())
                    .line_height(theme::PROSE_LINE_HEIGHT)
                    .text_wrap()
                    .width_full()
            }))
            .debug_name("agent activity error")
            .style(move |s| {
                s.width_full()
                    .margin_bottom(6.0)
                    .padding(9.0)
                    .background(outcome_color().with_alpha(0.07))
                    .border(1.0)
                    .border_color(outcome_color().with_alpha(0.30))
                    .border_radius(theme::RADIUS)
            })
            .into_any()
        },
    )
    .style(move |s| {
        s.width_full()
            .apply_if(terminal.with(|(_, err)| err.is_none()), |s| s.hide())
    });
    Stack::vertical((
        error_banner,
        Label::derived(move || {
            if terminal.with(|(status, _)| status.is_active()) {
                "Waiting for activity…".to_string()
            } else {
                "No tool activity reported.".to_string()
            }
        })
        .style(move |s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg_muted())
                .apply_if(
                    !groups.with(Vec::is_empty) || terminal.with(|(_, err)| err.is_some()),
                    |s| s.hide(),
                )
        }),
        dyn_stack(
            move || groups.get(),
            |group| (group.rows[0].sequence, group.rows.len() > 1),
            move |group| {
                let first = &group.rows[0];
                let initial_count = group.rows.len();
                if initial_count == 1 {
                    return activity_line(first.clone()).into_any();
                }
                let id = first.sequence;
                let kind = group.kind;
                Stack::vertical((
                    on_press(
                        Stack::horizontal((
                            sidebar_glyph(icon_of(kind), theme::fg_muted)
                                .style(|s| s.size(14.0, 14.0).pointer_events_none()),
                            Label::derived(move || {
                                let count = groups.with(|all| {
                                    all.iter()
                                        .find(|g| g.rows[0].sequence == id)
                                        .map_or(initial_count, |g| g.rows.len())
                                });
                                match kind {
                                    StepKind::Read => format!("Read {count} files"),
                                    _ => format!("{count} searches"),
                                }
                            })
                            .style(|s| {
                                s.font_size(theme::TEXT_META)
                                    .color(theme::fg())
                                    .pointer_events_none()
                            }),
                            dyn_container(
                                move || open.get() == Some(id),
                                |expanded| {
                                    sidebar_glyph(
                                        if expanded {
                                            SidebarIcon::ChevronDown
                                        } else {
                                            SidebarIcon::ChevronRight
                                        },
                                        theme::fg_subtle,
                                    )
                                    .style(|s| s.size(10.0, 10.0))
                                },
                            )
                            .style(|s| s.pointer_events_none()),
                        )),
                        move || open.update(|open| *open = (*open != Some(id)).then_some(id)),
                    )
                    .style(|s| {
                        s.height(28.0)
                            .padding_horiz(6.0)
                            .gap(8.0)
                            .items_center()
                            .border_radius(theme::RADIUS)
                            .hover(|s| s.background(theme::canvas_hover()))
                    })
                    .debug_name("agent activity group"),
                    dyn_container(
                        move || open.get() == Some(id),
                        move |show| {
                            if show {
                                dyn_stack(
                                    move || {
                                        groups.with(|all| {
                                            all.iter()
                                                .find(|g| g.rows[0].sequence == id)
                                                .map(|g| g.rows.clone())
                                                .unwrap_or_default()
                                        })
                                    },
                                    |row| (row.sequence, row.text.clone(), row.ok),
                                    activity_line,
                                )
                                .style(|s| s.flex_col().width_full().padding_left(16.0))
                                .into_any()
                            } else {
                                Empty::new().into_any()
                            }
                        },
                    )
                    .style(|s| s.width_full()),
                ))
                .style(|s| s.flex_col().width_full())
                .into_any()
            },
        )
        .style(|s| s.flex_col().width_full()),
    ))
    .style(|s| {
        s.flex_col()
            .width_full()
            .padding_horiz(14.0)
            .padding_bottom(10.0)
    })
    .scroll()
    .debug_name("agent activity")
    .style(|s| s.size_full().min_height(0.0))
}

fn activity_line(row: ActivityRow) -> impl IntoView {
    let icon = if row.ok {
        icon_of(activity_kind(&row))
    } else {
        SidebarIcon::Warning
    };
    let color = if row.ok {
        theme::fg_muted
    } else {
        theme::closed
    };
    let text = brief_action(&row.text);
    let line = Stack::horizontal((
        sidebar_glyph(icon, color).style(|s| s.size(14.0, 14.0).flex_shrink(0.0_f32)),
        Label::derived(move || text.clone()).style(move |s| {
            s.min_width(0.0)
                .font_size(theme::TEXT_META)
                .text_ellipsis()
                .color(color())
        }),
    ))
    .style(|s| {
        s.width_full()
            .items_center()
            .height(28.0)
            .gap(8.0)
            .padding_horiz(6.0)
    });
    crate::review::cards::tip(line, row.text).style(|s| s.width_full().min_width(0.0))
}

fn result_section(
    state: AppState,
    id: Arc<String>,
    initial: Arc<AgentRunSummary>,
    query: RwSignal<String>,
) -> impl IntoView {
    let events_id = id.clone();
    let page_state_id = id.clone();
    let snapshot = Memo::new(move |_| {
        let run = current_run(state, &id, &initial);
        let events = current_events(state, &events_id);
        let has_more = state.agent_run_events_page_state(&page_state_id).has_more;
        let (result, incomplete) = response_text(&run, &events, has_more);
        let error = (!matches!(run.status, AgentRunStatus::Completed))
            .then(|| run.terminal_display())
            .flatten();
        (result, incomplete, run.repository, error, run.status)
    });
    dyn_container(
        move || snapshot.get(),
        move |(result, incomplete, repository, error, status)| {
            if error.is_none() && result.trim().is_empty() && incomplete.is_none() {
                return Empty::new().into_any();
            }
            result_content(state, result, incomplete, repository, error, status).into_any()
        },
    )
    .style(move |s| {
        let hidden = !query.with(String::is_empty)
            || snapshot.with(|(result, incomplete, _, error, _)| {
                error.is_none() && result.trim().is_empty() && incomplete.is_none()
            });
        s.width_full().apply_if(hidden, |s| s.hide())
    })
}

/// The stored response as it is read. A review keeps the findings it filed
/// and their verification after its prose, as data for extraction.
fn answer(run: &AgentRunSummary) -> &str {
    if run.purpose == AgentRunPurpose::Review {
        crate::backend::reviews::reviewer_prose(&run.response)
    } else {
        &run.response
    }
}

fn response_text(
    run: &AgentRunSummary,
    events: &[RunEventRecord],
    has_more: bool,
) -> (String, Option<&'static str>) {
    let response = answer(run);
    // The live projection collects all messages so far. They are already
    // shown at their positions in the log, including while verifying.
    if run.status.is_active() && !events.is_empty() {
        return (String::new(), None);
    }
    let (notes, reply) = split_messages(run, events);
    let text = |events: &[RunEventRecord]| {
        events
            .iter()
            .filter_map(|record| match &record.event {
                RunEvent::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    let streamed = text(reply);
    let notes = text(notes);
    if run.response_truncated {
        if streamed.is_empty() && !notes.is_empty() {
            return (
                String::new(),
                has_more.then_some("Load earlier activity to see the beginning of the response."),
            );
        }
        if streamed.trim().is_empty() {
            return (
                response.to_string(),
                Some("The stored response is truncated; response activity has not been fully loaded."),
            );
        }
        if has_more {
            return (
                streamed,
                Some("This response is incomplete. Load earlier activity to reconstruct the missing beginning."),
            );
        }
        if reply
            .iter()
            .any(|record| record.truncated && matches!(&record.event, RunEvent::Text { .. }))
        {
            return (
                streamed,
                Some("Some response activity was truncated in storage."),
            );
        }
        return (streamed, None);
    }
    if response.trim().is_empty() {
        (streamed, None)
    } else {
        // A native review or interrupted run can include every
        // earlier message. Only remove whole messages, never a prefix
        // that happens to match the first words of a different answer.
        let includes_notes = !notes.is_empty()
            && (response == notes
                || response
                    .strip_suffix(&streamed)
                    .and_then(|s| s.strip_suffix("\n\n"))
                    .is_some_and(|prefix| {
                        prefix == notes || (has_more && prefix.ends_with(&notes))
                    }));
        if includes_notes {
            (streamed, None)
        } else {
            (response.to_string(), None)
        }
    }
}

fn result_content(
    app: AppState,
    result: String,
    incomplete: Option<&'static str>,
    repository: String,
    error: Option<String>,
    status: AgentRunStatus,
) -> impl IntoView {
    let outcome_color = status_color(status);
    let result_is_empty = result.trim().is_empty();
    let content = match (
        error.filter(|_| status != AgentRunStatus::Completed),
        result_is_empty,
    ) {
        (Some(error), false) => Stack::vertical((
            Container::new(Label::new(error).style(move |s| {
                s.font_size(theme::TEXT_BODY)
                    .color(outcome_color())
                    .line_height(theme::PROSE_LINE_HEIGHT)
                    .text_wrap()
                    .width_full()
            }))
            .style(move |s| {
                s.width_full()
                    .padding(11.0)
                    .background(outcome_color().with_alpha(0.07))
                    .border(1.0)
                    .border_color(outcome_color().with_alpha(0.30))
                    .border_radius(theme::RADIUS)
            }),
            crate::review::markdown::render_agent_in(&result, &repository, app.forge_routing()),
        ))
        .style(|s| s.flex_col().width_full().gap(12.0))
        .into_any(),
        (Some(error), true) => Container::new(Label::new(error).style(move |s| {
            s.font_size(theme::TEXT_BODY)
                .color(outcome_color())
                .line_height(theme::PROSE_LINE_HEIGHT)
                .text_wrap()
                .width_full()
        }))
        .style(move |s| {
            s.width_full()
                .padding(11.0)
                .background(outcome_color().with_alpha(0.07))
                .border(1.0)
                .border_color(outcome_color().with_alpha(0.30))
                .border_radius(theme::RADIUS)
        })
        .into_any(),
        (None, true) => Empty::new().into_any(),
        (None, false) => {
            crate::review::markdown::render_agent_in(&result, &repository, app.forge_routing())
                .into_any()
        }
    };
    let content = if let Some(message) = incomplete {
        Stack::vertical((
            Container::new(Label::new(message).style(|s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg_subtle())
                    .line_height(theme::PROSE_LINE_HEIGHT)
                    .text_wrap()
                    .width_full()
            }))
            .style(|s| {
                s.width_full()
                    .padding(9.0)
                    .background(theme::badge_bg())
                    .border_radius(theme::RADIUS)
            }),
            content,
        ))
        .style(|s| s.flex_col().width_full().gap(10.0))
        .into_any()
    } else {
        content
    };
    Stack::vertical((
        heading(if status == AgentRunStatus::Failed {
            "ERROR"
        } else {
            "RESPONSE"
        }),
        content,
    ))
    .style(|s| s.flex_col().width_full().gap(9.0))
}

fn usage_section(
    state: AppState,
    id: Arc<String>,
    initial: Arc<AgentRunSummary>,
    query: RwSignal<String>,
) -> impl IntoView {
    let usage = Memo::new(move |_| usage_label(&current_run(state, &id, &initial)));
    dyn_container(
        move || usage.get(),
        |usage| {
            if usage.is_empty() {
                Empty::new().into_any()
            } else {
                usage_content(usage).into_any()
            }
        },
    )
    .style(move |s| {
        let hidden = !query.with(String::is_empty) || usage.with(String::is_empty);
        s.width_full().apply_if(hidden, |s| s.hide())
    })
}

fn usage_content(usage: String) -> impl IntoView {
    Stack::vertical((
        heading("USAGE"),
        Label::new(usage).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_subtle())
                .text_wrap()
                .width_full()
        }),
    ))
    .style(|s| {
        s.flex_col()
            .width_full()
            .gap(7.0)
            .padding_top(14.0)
            .border_top(1.0)
            .border_color(theme::border_muted())
    })
}

fn usage_label(run: &AgentRunSummary) -> String {
    if run.input_tokens.is_none()
        && run.output_tokens.is_none()
        && run.cached_input_tokens.is_none()
        && run.cost_usd.is_none()
    {
        return String::new();
    }
    // Claude Code bills work it did somewhere the parent's counters do not
    // see, such as a subagent, as a cost against zero tokens. Zero tokens
    // with a real cost is that, not a free run: show the cost alone.
    let counted = [run.input_tokens, run.output_tokens, run.cached_input_tokens]
        .iter()
        .flatten()
        .any(|tokens| *tokens > 0);
    if let (false, Some(cost)) = (counted, run.cost_usd) {
        if cost > 0.0 {
            return format!("${cost:.2} · token counts unavailable");
        }
    }
    [
        run.input_tokens
            .map(|tokens| format!("{tokens} input tokens"))
            .unwrap_or_else(|| "Input tokens unavailable".into()),
        run.output_tokens
            .map(|tokens| format!("{tokens} output tokens"))
            .unwrap_or_else(|| "Output tokens unavailable".into()),
        run.cached_input_tokens
            .map(|tokens| format!("{tokens} cached input tokens"))
            .unwrap_or_else(|| "Cached input tokens unavailable".into()),
        run.cost_usd
            .map(|cost| format!("${cost:.2}"))
            .unwrap_or_else(|| "Cost unavailable".into()),
    ]
    .join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary() -> AgentRunSummary {
        let run = perch_core::RunRecord {
            id: "run".into(),
            backend: "codex".into(),
            model: "gpt".into(),
            effort: "medium".into(),
            queued_at: jiff::Timestamp::UNIX_EPOCH,
            ..perch_core::RunRecord::default()
        };
        AgentRunSummary::from_record(&run)
    }

    fn event(sequence: u64, event: RunEvent) -> RunEventRecord {
        RunEventRecord {
            run_id: "run".into(),
            sequence,
            event_id: format!("event-{sequence}"),
            occurred_at: jiff::Timestamp::UNIX_EPOCH,
            event,
            truncated: false,
        }
    }

    #[test]
    fn the_activity_groups_only_adjacent_successes_and_keeps_failures_visible() {
        let events = [
            event(
                1,
                RunEvent::LegacyStep {
                    summary: "Read one".into(),
                    ok: true,
                },
            ),
            event(
                2,
                RunEvent::ToolResult {
                    id: "one".into(),
                    ok: true,
                    summary: String::new(),
                },
            ),
            event(
                3,
                RunEvent::LegacyStep {
                    summary: "Read two".into(),
                    ok: true,
                },
            ),
            event(
                4,
                RunEvent::LegacyStep {
                    summary: "Read three".into(),
                    ok: false,
                },
            ),
            event(
                5,
                RunEvent::LegacyStep {
                    summary: "Read four".into(),
                    ok: true,
                },
            ),
            event(
                6,
                RunEvent::LegacyStep {
                    summary: "Ran git -C /tmp/snapshot grep -n main".into(),
                    ok: true,
                },
            ),
            event(
                7,
                RunEvent::LegacyStep {
                    summary: "Searched for test".into(),
                    ok: true,
                },
            ),
        ];
        let rows = activity_rows(&summary(), &events);
        assert_eq!(rows.len(), 6);
        let recent = groups(rows);
        assert_eq!(recent.len(), 4);
        assert_eq!(recent[0].kind, StepKind::Search);
        assert_eq!(recent[0].rows.len(), 2);
        assert_eq!(
            brief_action(&recent[0].rows[0].text),
            "Ran git grep -n main"
        );
        assert_eq!(recent[1].rows[0].sequence, 5);
        assert!(!recent[2].rows[0].ok);
        assert_eq!(recent[3].rows.len(), 2);
    }

    #[test]
    fn activity_keeps_nested_successes_and_permission_denials() {
        let rows = activity_rows(
            &summary(),
            &[
                event(
                    1,
                    RunEvent::ToolCall {
                        id: "child".into(),
                        name: "Task".into(),
                        summary: "Inspect parser".into(),
                        parent_id: Some("parent".into()),
                    },
                ),
                event(
                    2,
                    RunEvent::ToolResult {
                        id: "child".into(),
                        ok: true,
                        summary: "Parser inspected".into(),
                    },
                ),
                event(
                    3,
                    RunEvent::PermissionDenied {
                        tool: Some("Read".into()),
                        message: "outside the checkout".into(),
                    },
                ),
            ],
        );
        assert_eq!(rows[0].text, "└ Inspect parser");
        assert_eq!(rows[1].text, "Parser inspected");
        assert!(rows[1].ok);
        assert_eq!(rows[2].text, "Read: outside the checkout");
        assert!(!rows[2].ok);
    }

    #[test]
    fn a_cost_against_zero_tokens_shows_the_cost_alone() {
        let mut run = summary();
        run.input_tokens = Some(0);
        run.output_tokens = Some(0);
        run.cached_input_tokens = Some(0);
        run.cost_usd = Some(0.791728);
        assert_eq!(usage_label(&run), "$0.79 · token counts unavailable");

        // A zero cost against zero tokens is a run that did nothing, and
        // says so with its numbers.
        run.cost_usd = Some(0.0);
        assert!(usage_label(&run).starts_with("0 input tokens"));
    }

    #[test]
    fn partial_usage_names_every_unavailable_field() {
        let mut run = summary();
        run.input_tokens = Some(12);
        let label = usage_label(&run);
        assert!(label.contains("12 input tokens"));
        assert!(label.contains("Output tokens unavailable"));
        assert!(label.contains("Cached input tokens unavailable"));
        assert!(label.contains("Cost unavailable"));
    }

    /// A finished run's detail at `width`, with `events` and `response`.
    fn detail_at(
        width: f64,
        events: Vec<RunEventRecord>,
        response: &str,
    ) -> floem::headless::HeadlessHarness {
        let root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let record = perch_core::RunRecord {
            id: "run".into(),
            backend: "claude-code".into(),
            model: "claude-opus-5".into(),
            effort: "high".into(),
            status: perch_core::RunStatus::Completed,
            final_result: Some(response.to_string()),
            queued_at: jiff::Timestamp::UNIX_EPOCH,
            ..perch_core::RunRecord::default()
        };
        app.merge_agent_runs([perch_core::RunSummary::from(&record)]);
        app.set_agent_run_detail(&record, events, false);
        let run = app.agent_run("run").unwrap();
        let view = inline(app, Rc::new(Backend::detached()), run, || {});
        let mut harness = floem::headless::HeadlessHarness::new_with_size(root, view, width, 800.0);
        harness.rebuild();
        harness.paint();
        harness
    }

    /// The text view whose text holds `needle`.
    fn text_holding(id: floem::ViewId, needle: &str) -> Option<floem::ViewId> {
        if id.debug_name().contains(needle) {
            return Some(id);
        }
        id.children()
            .into_iter()
            .find_map(|child| text_holding(child, needle))
    }

    /// How tall `text` is in the code font, wrapped at `width`.
    fn code_height(text: &str, size: f32, leading: f32, wrap: OverflowWrap, width: f64) -> f64 {
        use floem::text::{Attrs, AttrsList, LineHeightValue, TextLayout, TextWrapMode};
        let attrs = Attrs::new()
            .font_size(size)
            .family(theme::code_font_families())
            .line_height(LineHeightValue::Normal(leading));
        let mut layout = TextLayout::new();
        layout.set_text_wrap_mode(TextWrapMode::Wrap);
        layout.set_overflow_wrap(wrap);
        layout.set_text(text, AttrsList::new(attrs), None);
        layout.set_size(width as f32, f32::MAX);
        layout.size().height
    }

    #[test]
    fn the_full_log_interleaves_narration_and_keeps_the_answer_once() {
        let mut run = summary();
        run.status = AgentRunStatus::Running;
        run.response = "Checking the parser.".into();
        let mut events = vec![
            event(
                1,
                RunEvent::Text {
                    text: run.response.clone(),
                },
            ),
            event(
                2,
                RunEvent::ToolCall {
                    id: "read".into(),
                    name: "Read".into(),
                    summary: "Read parser.rs".into(),
                    parent_id: None,
                },
            ),
            event(
                3,
                RunEvent::Progress {
                    text: "Looking up callers.".into(),
                    before_tool_id: None,
                },
            ),
        ];
        let rows = full_log_rows(&run, &events, false);
        assert_eq!(
            rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
            [
                "Checking the parser.",
                "Read parser.rs",
                "Looking up callers."
            ]
        );
        assert_eq!(activity_rows(&run, &events).len(), 1);
        assert_eq!(response_text(&run, &events, false), (String::new(), None));

        run.status = AgentRunStatus::Completed;
        let answer = "Checking the parser. All clear.";
        events.push(event(
            4,
            RunEvent::Text {
                text: answer.into(),
            },
        ));
        // A question stores only its closing words. Reviews can include
        // every top-level message, including earlier pages.
        for response in [
            answer.to_owned(),
            format!("Checking the parser.\n\n{answer}"),
            format!("Earlier.\n\nChecking the parser.\n\n{answer}"),
        ] {
            run.response = response;
            assert_eq!(response_text(&run, &events, true).0, answer);
            assert_eq!(full_log_rows(&run, &events, false).len(), 3);
            assert_eq!(
                full_log_rows(&run, &events, true).last().unwrap().text,
                answer
            );
        }
    }

    #[test]
    fn replayed_narration_moves_beside_its_call_when_the_earlier_page_loads() {
        let mut run = summary();
        run.purpose = AgentRunPurpose::Review;
        run.status = AgentRunStatus::Completed;
        let events = [
            event(
                1,
                RunEvent::ToolCall {
                    id: "read".into(),
                    name: "Read".into(),
                    summary: "Read lib.rs".into(),
                    parent_id: Some("reviewer".into()),
                },
            ),
            event(
                2,
                RunEvent::ToolCall {
                    id: "diff".into(),
                    name: "Bash".into(),
                    summary: "Ran git diff".into(),
                    parent_id: Some("reviewer".into()),
                },
            ),
            event(
                3,
                RunEvent::Started {
                    session_id: "s".into(),
                    model: Some("opus".into()),
                },
            ),
            event(
                4,
                RunEvent::Progress {
                    text: "Checking the change.".into(),
                    before_tool_id: Some("diff".into()),
                },
            ),
            event(
                5,
                RunEvent::Text {
                    text: "No findings.".into(),
                },
            ),
        ];
        assert_eq!(
            full_log_rows(&run, &events[2..], false)[1].text,
            "Checking the change."
        );
        let rows = full_log_rows(&run, &events, false);
        assert_eq!(
            rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
            [
                "Started opus",
                "└ Read lib.rs",
                "Checking the change.",
                "└ Ran git diff"
            ]
        );
        assert_eq!(response_text(&run, &events, false).0, "No findings.");
    }

    #[test]
    fn filtering_the_full_log_finds_paths_and_clears_without_losing_the_result() {
        use crate::ui::agents::test_support::{click, named, settle};
        let events = vec![
            event(
                1,
                RunEvent::LegacyStep {
                    summary: "Read src/db_reader.rs".into(),
                    ok: true,
                },
            ),
            event(
                2,
                RunEvent::LegacyStep {
                    summary: "Ran cargo test".into(),
                    ok: true,
                },
            ),
            event(
                3,
                RunEvent::Progress {
                    text: "Checking the reader's callers.".into(),
                    before_tool_id: None,
                },
            ),
        ];
        let mut h = detail_at(650.0, events, "All tests completed");
        click(&mut h, "agent log filter");
        let key = |code, key| {
            floem::event::Event::Key(KeyboardEvent {
                state: KeyState::Down,
                key,
                code,
                location: Default::default(),
                modifiers: Modifiers::empty(),
                repeat: false,
                is_composing: false,
            })
        };
        h.dispatch_event(key(Code::KeyR, Key::Character("READER".into())));
        settle(&mut h);
        assert!(named(h.root_id(), "Read src/db_reader.rs").is_some());
        assert!(named(h.root_id(), "Checking the reader's callers.").is_some());
        assert!(named(h.root_id(), "Ran cargo test").is_none());
        h.dispatch_event(key(Code::KeyX, Key::Character("x".into())));
        settle(&mut h);
        assert!(named(h.root_id(), "No matching activity").is_some());
        h.dispatch_event(key(Code::Escape, Key::Named(NamedKey::Escape)));
        settle(&mut h);
        assert!(named(h.root_id(), "Ran cargo test").is_some());
        assert!(named(h.root_id(), "All tests completed").is_some());
    }

    /// A command with a hash and a path in it is wider than the drawer at
    /// its narrowest. It breaks at the column's edge and its row is as tall
    /// as its lines. Its text used to stay as wide as the path, running
    /// past the edge, and the row could take the height of the command
    /// broken after every word: a dozen empty lines under three.
    #[test]
    fn a_long_command_breaks_at_the_column_and_its_row_fits_its_lines() {
        let command = "Ran git show 629af7af4a76c2ba32eb0c68a7262f9799c6deeb:slatedb/src/format/sst.rs | sed -n '520,600p'";
        let call = RunEvent::ToolCall {
            id: "call".into(),
            name: "Bash".into(),
            summary: command.into(),
            parent_id: Some("task".into()),
        };
        let harness = detail_at(theme::DRAWER_MIN_WIDTH, vec![event(1, call)], "Done.");
        let row = text_holding(harness.root_id(), "629af7af").expect("the row is drawn");
        let content = harness.get_content_rect(row);
        let taffy = row.taffy();
        let text = taffy
            .borrow()
            .layout(taffy.borrow().children(row.taffy_node()).unwrap()[0])
            .unwrap()
            .size;
        assert!(
            f64::from(text.width) <= content.width() + 0.5,
            "the text stays in its column: {text:?} in {content:?}"
        );
        let want = code_height(
            &format!("└ {command}"),
            theme::TEXT_BADGE,
            theme::PROSE_LINE_HEIGHT,
            OverflowWrap::Anywhere,
            content.width(),
        );
        assert!(
            (content.height() - want).abs() < 0.5,
            "the row is as tall as its lines ({want}), not {}",
            content.height()
        );
    }

    /// A fenced block in the answer with a word wider than its column is as
    /// tall as its lines. It was once as tall as the block broken after
    /// every word, 42,000px for a review's findings, most of it an empty
    /// box under the code.
    #[test]
    fn a_code_block_with_a_long_word_is_as_tall_as_its_lines() {
        let word = "test_alignment_larger_than_block_size_gives_each_block_a_unit";
        let code = format!(
            "{{\n  \"failure_scenario\": \"{word} records it as correct, and it wastes the difference in every block\"\n}}"
        );
        let response = format!("Here are the findings.\n\n```json\n{code}\n```\n\nDone.");
        let harness = detail_at(theme::DRAWER_MIN_WIDTH, Vec::new(), &response);
        let block = text_holding(harness.root_id(), word).expect("the block is drawn");
        let content = harness.get_content_rect(block);
        let want = code_height(
            &code,
            theme::PROSE_CODE_FONT_SIZE,
            theme::PROSE_CODE_LINE_HEIGHT,
            OverflowWrap::Normal,
            content.width(),
        );
        assert!(
            (content.height() - want).abs() < 0.5,
            "the block is as tall as its lines ({want}), not {}",
            content.height()
        );
    }

    #[test]
    fn a_review_reads_as_its_prose_without_the_findings_it_filed() {
        let report = serde_json::json!({ "findings": [{ "file": "src/lib.rs", "line": 4 }] });
        let mut run = summary();
        run.purpose = AgentRunPurpose::Review;
        run.response = perch_agent::preserve_native_response("Reported 1 finding.", Some(&report));
        assert_eq!(response_text(&run, &[], false).0, "Reported 1 finding.");

        // Only a review files one: an answer that quotes the marker keeps it.
        run.purpose = AgentRunPurpose::Question;
        assert!(response_text(&run, &[], false).0.contains("\"findings\""));
    }

    #[test]
    fn the_verification_pass_shows_its_tools_without_adding_json_to_the_review() {
        let mut run = summary();
        run.purpose = AgentRunPurpose::Review;
        run.status = AgentRunStatus::Running;
        let start = |id: &str| RunEvent::Started {
            session_id: id.into(),
            model: None,
        };
        let mut events = [
            event(1, start("review")),
            event(
                2,
                RunEvent::Text {
                    text: "All clear.".into(),
                },
            ),
            event(3, start("verify")),
            event(
                4,
                RunEvent::ToolCall {
                    id: "a".into(),
                    name: "Read".into(),
                    summary: "Read main.rs".into(),
                    parent_id: None,
                },
            ),
            event(
                5,
                RunEvent::Text {
                    text: r#"{"verifications":[]}"#.into(),
                },
            ),
        ];
        run.response = "All clear.\n\n{\"verifications\":[]}".into();
        assert_eq!(response_text(&run, &events, false).0, "");
        let labels = |run: &AgentRunSummary, events: &[RunEventRecord]| {
            full_log_rows(run, events, false)
                .into_iter()
                .map(|row| row.text)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(&run, &events),
            ["Started", "All clear.", "Started", "Read main.rs"]
        );
        run.status = AgentRunStatus::Completed;
        run.response = "All clear.".into();
        assert_eq!(
            labels(&run, &events),
            ["Started", "Started", "Read main.rs"]
        );
        assert_eq!(response_text(&run, &events, false).0, "All clear.");
        events[2].event_id = "verify-1".into();
        assert_eq!(labels(&run, &events[1..]), ["Started", "Read main.rs"]);
    }

    #[test]
    fn truncated_final_result_uses_loaded_text_and_marks_missing_pages() {
        let mut run = summary();
        run.status = AgentRunStatus::Completed;
        run.response = "bounded prefix".into();
        run.response_truncated = true;
        let events = [event(
            1,
            RunEvent::Text {
                text: "loaded stream".into(),
            },
        )];

        let (partial, notice) = response_text(&run, &events, true);
        assert_eq!(partial, "loaded stream");
        assert!(notice.is_some());

        let (complete, notice) = response_text(&run, &events, false);
        assert_eq!(complete, "loaded stream");
        assert!(notice.is_none());
    }

    #[test]
    fn activity_shows_terminal_errors_and_keeps_expanded_group_focus_while_streaming() {
        use crate::ui::agents::test_support::{click, named, settle};

        let root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let record = perch_core::RunRecord {
            id: "run-fail".into(),
            backend: "gemini".into(),
            model: "model".into(),
            effort: "low".into(),
            status: perch_core::RunStatus::Failed,
            error: Some("Sandbox failed to start".into()),
            queued_at: jiff::Timestamp::UNIX_EPOCH,
            ..perch_core::RunRecord::default()
        };
        app.merge_agent_runs([perch_core::RunSummary::from(&record)]);
        let run = app.agent_run("run-fail").unwrap();
        let mut h =
            floem::headless::HeadlessHarness::new_with_size(root, activity(app, run), 650.0, 400.0);
        settle(&mut h);
        assert!(named(h.root_id(), "agent activity error").is_some());
        assert!(named(h.root_id(), "Sandbox failed to start").is_some());
        assert!(named(h.root_id(), "Waiting for activity…").is_none());

        // Expanding a read group keeps it open and focused while more reads arrive.
        let root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let live = perch_core::RunRecord {
            id: "run-live".into(),
            backend: "gemini".into(),
            model: "model".into(),
            effort: "low".into(),
            status: perch_core::RunStatus::Running,
            queued_at: jiff::Timestamp::UNIX_EPOCH,
            ..perch_core::RunRecord::default()
        };
        app.merge_agent_runs([perch_core::RunSummary::from(&live)]);
        app.set_agent_run_detail(
            &live,
            vec![
                event(
                    1,
                    RunEvent::LegacyStep {
                        summary: "Read a.rs".into(),
                        ok: true,
                    },
                ),
                event(
                    2,
                    RunEvent::LegacyStep {
                        summary: "Read b.rs".into(),
                        ok: true,
                    },
                ),
            ],
            false,
        );
        let run = app.agent_run("run-live").unwrap();
        let mut h =
            floem::headless::HeadlessHarness::new_with_size(root, activity(app, run), 650.0, 400.0);
        settle(&mut h);
        click(&mut h, "agent activity group");
        let group_btn = named(h.root_id(), "agent activity group").unwrap();
        group_btn.request_focus();
        settle(&mut h);
        assert!(h.is_focused(group_btn));
        assert!(named(h.root_id(), "Read b.rs").is_some());

        app.set_agent_run_detail(
            &live,
            vec![
                event(
                    1,
                    RunEvent::LegacyStep {
                        summary: "Read a.rs".into(),
                        ok: true,
                    },
                ),
                event(
                    2,
                    RunEvent::LegacyStep {
                        summary: "Read b.rs".into(),
                        ok: true,
                    },
                ),
                event(
                    3,
                    RunEvent::LegacyStep {
                        summary: "Read c.rs".into(),
                        ok: true,
                    },
                ),
            ],
            false,
        );
        settle(&mut h);
        assert!(named(h.root_id(), "Read 3 files").is_some());
        assert!(named(h.root_id(), "Read c.rs").is_some());
        assert!(
            h.is_focused(group_btn),
            "streaming into an open group rebuilt the group button and lost focus"
        );
    }

    #[test]
    fn full_log_omits_phantom_gaps_for_empty_sections_and_keeps_short_request_unclipped() {
        use crate::ui::agents::test_support::{named, settle};

        let root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let record = perch_core::RunRecord {
            id: "run-review".into(),
            purpose: perch_core::RunPurpose::WorktreeReview,
            backend: "claude-code".into(),
            model: "claude-opus-5".into(),
            effort: "high".into(),
            original_request: "Review feat against main".into(),
            status: perch_core::RunStatus::Running,
            last_event_sequence: 3,
            queued_at: jiff::Timestamp::UNIX_EPOCH,
            ..perch_core::RunRecord::default()
        };
        app.merge_agent_runs([perch_core::RunSummary::from(&record)]);
        app.set_agent_run_detail(
            &record,
            vec![
                event(
                    1,
                    RunEvent::State {
                        status: perch_core::RunStatus::Queued,
                    },
                ),
                event(
                    2,
                    RunEvent::State {
                        status: perch_core::RunStatus::Starting,
                    },
                ),
                event(
                    3,
                    RunEvent::State {
                        status: perch_core::RunStatus::Running,
                    },
                ),
            ],
            false,
        );
        let run = app.agent_run("run-review").unwrap();
        // Default expanded drawer body height (~250px -> ~216px scroller viewport).
        let mut h = floem::headless::HeadlessHarness::new_with_size(
            root,
            inline(app, Rc::new(Backend::detached()), run, || {}),
            900.0,
            250.0,
        );
        settle(&mut h);

        let scroll = named(h.root_id(), "agent-log-scroll").unwrap();
        let content = named(h.root_id(), "agent-log-content").unwrap();
        let request_heading = text_holding(h.root_id(), "REQUEST").unwrap();
        let request_text = text_holding(h.root_id(), "Review feat against main").unwrap();
        let activity_heading = text_holding(h.root_id(), "ACTIVITY").unwrap();
        let queued = text_holding(h.root_id(), "queued").unwrap();
        let running = text_holding(h.root_id(), "running").unwrap();

        let scroll_rect = scroll.get_visual_rect_no_clip();
        let content_rect = content.get_visual_rect_no_clip();
        let req_head_rect = request_heading.get_visual_rect_no_clip();
        let req_text_rect = request_text.get_visual_rect_no_clip();
        let act_head_rect = activity_heading.get_visual_rect_no_clip();
        let queued_rect = queued.get_visual_rect_no_clip();
        let running_rect = running.get_visual_rect_no_clip();

        assert!(
            req_head_rect.y0 >= scroll_rect.y0 && req_text_rect.y0 >= scroll_rect.y0,
            "short request should fit unclipped inside the viewport: req_head={req_head_rect:?}, req_text={req_text_rect:?}, scroll={scroll_rect:?}"
        );
        assert!(
            queued_rect.y0 - act_head_rect.y1 < 14.0,
            "ACTIVITY heading should have a single gap before the first row, got {}",
            queued_rect.y0 - act_head_rect.y1
        );
        assert!(
            content_rect.y1 - running_rect.y1 <= 22.0,
            "hidden empty/result/usage sections must not add phantom bottom gaps: tail={}",
            content_rect.y1 - running_rect.y1
        );
    }
}
