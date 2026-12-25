//! One Agents panel under the document. The list, a review with its
//! findings, and an individual run share the same space and navigation.
//! Opening a thread or a finding still goes to its source in the document.

mod detail;
mod list;
pub(crate) use list::scope_switch;
pub mod model;
pub(crate) mod monitor;
mod reviews;

use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use floem::peniko::Color;
use floem::prelude::*;
use floem::reactive::{Effect, Memo, SignalGet, SignalUpdate, SignalWith};
use floem::style::Position;
use floem::views::{dyn_container, Container, Decorators, Empty, Label, Stack};

use crate::backend::Backend;
use crate::icons::SidebarIcon;
use crate::review::doc::CardId;
use crate::review::model::{AgentPanel, BottomTab, ReviewState};
use crate::state::{AgentTarget, AppState};
use crate::theme;
use crate::ui::widgets::{icon_action, on_press, sidebar_glyph};

use model::{AgentRetryTarget, AgentRunStatus, AgentRunSummary};

/// Track work even while the sidebar and panel are both hidden.
pub fn wire(state: AppState, review: ReviewState, backend: Rc<Backend>) {
    Effect::new(move |previous| {
        let active = track_activity(state, previous.unwrap_or_default());
        let count = active.len() + state.review_launching.with(|launching| launching.len());
        if count != state.active_agent_count.get_untracked() {
            state.active_agent_count.set(count);
        }
        if !active.is_empty() && !state.agents_clock_armed.get_untracked() {
            arm_clock(state);
        }
        active
    });
    // A log or review the reader left open is already in view when it
    // finishes. Looking through the index alone leaves the results unread.
    Effect::new(move |_| {
        if !review.agents_visible() {
            return;
        }
        let target = match review.agent_panel.get() {
            AgentPanel::Run(id) => AgentTarget::Run(id),
            AgentPanel::Review(key) => AgentTarget::Review(key),
            _ => return,
        };
        if state
            .unread_agent_results
            .with(|unread| unread.contains(&target))
        {
            state.read_agent_result(&target);
        }
    });
    // Asked for by the list, a toast, or a navigation that opened the
    // run's item: watched until the run is loaded and its item is the one
    // open, as after a navigation the run may land after the item.
    Effect::new(move |_| {
        let Some(run_id) = review.pending_run_reveal.get() else {
            return;
        };
        let Some(item_id) = review
            .item
            .with(|item| item.as_ref().map(|item| item.id.clone()))
        else {
            return;
        };
        let Some(run) = state.agent_run(&run_id) else {
            return;
        };
        if run.item_id.as_deref() != Some(item_id.as_str()) {
            return;
        }
        review.pending_run_reveal.set(None);
        reveal(state, review, &backend, &run);
    });
    // A reviewer's run can arrive before the review it belongs to.
    Effect::new(move |_| {
        let AgentPanel::Review(key) = review.agent_panel.get() else {
            return;
        };
        let Some(attempt) = key.strip_prefix("attempt:") else {
            return;
        };
        let Some(item_id) = review
            .item
            .with(|item| item.as_ref().map(|item| item.id.clone()))
        else {
            return;
        };
        let groups = state.review_groups_for(&item_id);
        if let Some(summary) = model::review_group_for_attempt(&groups, attempt) {
            review
                .agent_panel
                .set(AgentPanel::Review(summary.group.id.clone()));
        }
    });
}

/// A completion notice goes to the result. Questions have a thread and
/// reviews have a findings page. A run without a thread has its log.
pub(crate) fn reveal(app: AppState, review: ReviewState, backend: &Backend, run: &AgentRunSummary) {
    if let Some(key) = review_key(app, run) {
        open_review(review, key);
        return;
    }
    match (&run.item_id, &run.thread_id) {
        (Some(_), Some(thread_id)) => {
            app.read_agent_result(&AgentTarget::Run(run.id.clone()));
            if review.new_work_open.get_untracked() {
                review.one_move(|| {
                    review.leave_new_work();
                    show_thread(review, thread_id);
                });
            } else {
                show_thread(review, thread_id);
            }
        }
        _ => show_output(app, review, backend, &run.id),
    }
}

fn review_key(app: AppState, run: &AgentRunSummary) -> Option<String> {
    let attempt = run.review_attempt_id.as_deref()?;
    let groups = app.review_groups_for(run.item_id.as_deref()?);
    Some(
        model::review_group_for_attempt(&groups, attempt)
            .map(|summary| summary.group.id.clone())
            .unwrap_or_else(|| format!("attempt:{attempt}")),
    )
}

/// The footer is the single entry point for active work and history.
pub fn button(app: AppState, review: ReviewState) -> impl IntoView {
    let count = app.active_agent_count;
    let active = Memo::new(move |_| count.get() > 0);
    let waiting = Memo::new(move |_| review.approvals.with(|pending| !pending.is_empty()));
    let unread = Memo::new(move |_| app.unread_agent_results.with(|results| !results.is_empty()));
    let button = Stack::new((
        dyn_container(
            move || active.get(),
            |active| {
                if active {
                    crate::review::run_view::working_sparkles().into_any()
                } else {
                    sidebar_glyph(SidebarIcon::Agents, theme::nav_muted).into_any()
                }
            },
        )
        .style(|s| s.size(16.0, 16.0).pointer_events_none()),
        Label::derived(move || count.get().to_string())
            .debug_name("agents count")
            .style(move |s| {
                s.position(Position::Absolute)
                    .inset_top(-3.0)
                    .inset_right(-4.0)
                    .font_size(10.0)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::running())
                    .height(15.0)
                    .min_width(15.0)
                    .padding_horiz(3.0)
                    .border(1.5)
                    .border_color(theme::nav_canvas())
                    .border_radius(7.5)
                    .background(theme::github_bg())
                    .items_center()
                    .justify_center()
                    .selectable(false)
                    .pointer_events_none()
                    .apply_if(count.get() == 0, |s| s.hide())
            }),
        // A request for input takes precedence over unread results.
        Empty::new().debug_name("agents waiting").style(move |s| {
            badge_dot(s, theme::draft_yellow()).apply_if(!waiting.get(), |s| s.hide())
        }),
        Empty::new().debug_name("agents unread").style(move |s| {
            badge_dot(s, theme::unread()).apply_if(waiting.get() || !unread.get(), |s| s.hide())
        }),
    ));
    let button_id = button.view_id();
    let button = on_press(button, move || toggle(review, Some(button_id)))
        .style(move |s| crate::ui::sidebar::footer_button(s, review.agents_visible()))
        .debug_name("agents-button");

    crate::review::cards::tip_with(button, move || {
        let label = if review.agents_visible() {
            "Hide Agents"
        } else if waiting.get() {
            "Agents · Waiting on you"
        } else if unread.get() {
            "Agents · Unread results"
        } else if count.get() == 0 {
            "Agent history"
        } else {
            "Show Agents"
        };
        crate::keymap::tip(label, crate::keymap::Action::ToggleAgents)
    })
}

fn badge_dot(s: floem::style::Style, color: Color) -> floem::style::Style {
    s.position(Position::Absolute)
        .inset_bottom(1.0)
        .inset_right(1.0)
        .size(9.0, 9.0)
        .border(1.5)
        .border_color(theme::nav_canvas())
        .border_radius(5.0)
        .background(color)
        .pointer_events_none()
}

pub(crate) fn toggle(review: ReviewState, opener: Option<floem::ViewId>) {
    if review.agents_visible() {
        close(review, true);
    } else if review.agents_open() {
        review.agents_opener.set(opener);
        review.select_bottom_tab(BottomTab::Agents);
    } else {
        open_list(review, opener);
    }
}

fn show_page(review: ReviewState, page: AgentPanel) {
    Effect::batch(|| {
        review.agent_panel.set(page);
        review.select_bottom_tab(BottomTab::Agents);
    });
}

pub(crate) fn open_list(review: ReviewState, opener: Option<floem::ViewId>) {
    crate::review::header::close_details(review, false);
    crate::review::review_menu::cancel(review, false);
    crate::review::merge_button::close(review);
    crate::ui::usage::close(review, false);
    crate::ui::feedback::close(review, false);
    review.agents_opener.set(opener);
    show_page(review, AgentPanel::List);
}

pub(crate) fn close(review: ReviewState, restore_focus: bool) {
    if !review.agents_open() {
        return;
    }
    let opener = review.agents_opener.get_untracked();
    review.agents_opener.set(None);
    review.agent_panel.set(AgentPanel::Closed);
    if restore_focus && review.bottom_tab().is_none() {
        if let Some(opener) = opener.filter(|id| id.is_valid()) {
            opener.request_focus();
        }
    }
}

pub(crate) fn open_review(review: ReviewState, key: String) {
    review.leave_new_work();
    crate::review::review_menu::cancel(review, false);
    show_page(review, AgentPanel::Review(key));
}

/// Bring a thread into view on Conversation, open and flashing, even a
/// dismissed or fixed finding's, which is folded there.
pub(crate) fn show_thread(review: ReviewState, thread_id: &str) {
    crate::review::notified::go_to(review, CardId::Thread(thread_id.to_string()));
}

/// Open the log directly from a review or an orphaned thread.
pub(crate) fn show_output(app: AppState, review: ReviewState, backend: &Backend, run_id: &str) {
    review.leave_new_work();
    crate::review::review_menu::cancel(review, false);
    expand(app, review, backend, run_id, true);
}

fn expand(app: AppState, review: ReviewState, backend: &Backend, run_id: &str, full: bool) {
    app.touch_agent_run_events(run_id);
    let latest_seq = app
        .agent_runs
        .with_untracked(|runs| {
            runs.iter()
                .find(|run| run.id == run_id)
                .map(|run| run.last_event_sequence)
        })
        .unwrap_or(0);
    let needs_load = app
        .agent_run_events
        .with_untracked(|all| match all.get(run_id) {
            None => true,
            Some(events) => latest_seq > events.last().map_or(0, |event| event.sequence),
        });
    if needs_load
        && !app
            .agent_run_events_pages
            .with_untracked(|pages| pages.get(run_id).is_some_and(|page| page.loading))
    {
        app.set_agent_run_events_loading(run_id);
        backend.load_agent_run_detail(run_id);
    }
    Effect::batch(|| {
        review.agent_full_log.set(full);
        show_page(review, AgentPanel::Run(run_id.to_string()));
    });
}

/// Ask for an item's runs, the first page, the first time they are
/// wanted: when opening the list or a review directly.
pub(crate) fn load_item_runs(app: AppState, backend: &Backend, item_id: &str) {
    if !app
        .item_runs
        .with_untracked(|pages| pages.contains_key(item_id))
    {
        app.load_item_runs(backend, item_id, false);
    }
}

/// Cancel, Stop or Retry as the run allows: a glyph, shown while its row
/// is under the pointer.
pub(super) fn run_actions(
    hovered: RwSignal<bool>,
    backend: Rc<Backend>,
    run: &AgentRunSummary,
) -> impl IntoView {
    use crate::review::cards::hover_action;
    let id = run.id.clone();
    match run.status {
        AgentRunStatus::Queued => hover_action(
            hovered,
            SidebarIcon::Close,
            "Cancel",
            "agent-run cancel",
            Rc::new(move || backend.cancel_run(&id)),
        )
        .into_any(),
        status if status.may_stop() => hover_action(
            hovered,
            SidebarIcon::Stop,
            "Stop",
            "agent-run stop",
            Rc::new(move || backend.cancel_run(&id)),
        )
        .into_any(),
        status if status.may_retry() => {
            let retry: Rc<dyn Fn()> = match run.retry_target() {
                AgentRetryTarget::ReviewAttempt(attempt_id) => {
                    Rc::new(move || backend.retry_review_attempt(&attempt_id))
                }
                AgentRetryTarget::Run(id) => Rc::new(move || backend.retry_run(&id)),
            };
            hover_action(
                hovered,
                SidebarIcon::Refresh,
                "Retry",
                "agent-run retry",
                retry,
            )
            .into_any()
        }
        _ => Empty::new().into_any(),
    }
}

pub(crate) fn text_action(
    text: impl Fn() -> String + 'static,
    prominent: bool,
    action: impl Fn() + 'static,
) -> impl IntoView {
    link_text_action(text, prominent, move |_| action())
}

pub(crate) fn link_text_action(
    text: impl Fn() -> String + 'static,
    prominent: bool,
    action: impl Fn(crate::ui::OpenIn) + 'static,
) -> impl IntoView {
    crate::ui::widgets::on_link_press(
        Container::new(Label::derived(text).style(move |s| {
            s.font_size(theme::TEXT_BADGE)
                .font_weight(theme::weight_emphasis())
                .color(if prominent {
                    theme::accent()
                } else {
                    theme::fg_muted()
                })
                .selectable(false)
                .pointer_events_none()
        })),
        action,
    )
    .style(move |s| {
        let base = s
            .height(27.0)
            .items_center()
            .padding_horiz(8.0)
            .border_radius(theme::RADIUS);
        if prominent {
            base.background(theme::accent_subtle())
                .hover(|s| s.background(theme::badge_bg()))
        } else {
            base.hover(|s| s.background(theme::canvas_hover()))
        }
    })
}

pub(super) fn status_color(status: AgentRunStatus) -> fn() -> Color {
    match status {
        AgentRunStatus::Starting | AgentRunStatus::Running => theme::running,
        AgentRunStatus::Completed => theme::open,
        AgentRunStatus::Failed => theme::closed,
        AgentRunStatus::Stopped => theme::fg_subtle,
        AgentRunStatus::Queued | AgentRunStatus::Stopping | AgentRunStatus::Interrupted => {
            theme::draft_yellow
        }
    }
}

/// A dot that beats with the agents' clock while there is work: full on
/// even seconds, faded on odd, easing between. It holds still once the
/// clock stops.
pub(super) fn live_dot(app: AppState, size: f64) -> impl IntoView {
    floem::views::Empty::new().style(move |s| {
        let faded = app.agents_clock_armed.get() && app.agent_now.get().as_second() % 2 != 0;
        let color = theme::running();
        s.size(size, size)
            .border_radius(size / 2.0)
            .flex_shrink(0.0_f32)
            .background(if faded { color.with_alpha(0.35) } else { color })
            .transition_background(floem::style::Transition::ease_in_out(
                Duration::from_millis(900),
            ))
    })
}

/// Where a queued run is in the queue, from one.
pub(super) fn queue_position(state: AppState, id: &str) -> Option<usize> {
    state.agent_runs.with(|runs| {
        let mut queued: Vec<_> = runs
            .iter()
            .filter(|run| run.status == AgentRunStatus::Queued)
            .collect();
        queued.sort_by_key(|run| run.queued_at);
        queued
            .iter()
            .position(|run| run.id == id)
            .map(|position| position + 1)
    })
}

/// Compare active work across updates, including history refreshes. A
/// terminal record on its own is history, not a newly finished result.
/// An attempt belongs to its review through reconciliation, even if its
/// individual run has finished.
fn track_activity(app: AppState, previous: HashSet<AgentTarget>) -> HashSet<AgentTarget> {
    let mut active = HashSet::new();
    app.review_groups.with(|all| {
        for group in all.values().flat_map(|groups| groups.iter()) {
            if group.group.status.is_active() {
                active.insert(AgentTarget::Review(group.group.id.clone()));
            }
        }
        app.agent_runs.with(|runs| {
            for run in runs.iter().filter(|r| r.status.is_active()) {
                if let Some(attempt) = &run.review_attempt_id {
                    let group = run
                        .item_id
                        .as_ref()
                        .and_then(|id| all.get(id))
                        .and_then(|groups| model::review_group_for_attempt(groups, attempt));
                    if group.is_none() {
                        active.insert(AgentTarget::Review(format!("attempt:{attempt}")));
                    }
                } else {
                    active.insert(AgentTarget::Run(run.id.clone()));
                }
            }
        });
    });
    if active != previous {
        let mut unread = app.unread_agent_results.get_untracked();
        unread.retain(|key| !active.contains(key));
        for key in previous.difference(&active) {
            let finished = match key {
                AgentTarget::Run(id) => app.agent_runs.with_untracked(|runs| {
                    runs.iter().any(|r| {
                        r.id == *id
                            && r.source_available
                            && !r.status.is_active()
                            && r.status != AgentRunStatus::Stopped
                    })
                }),
                AgentTarget::Review(id) => app.review_groups.with_untracked(|all| {
                    all.values().any(|groups| {
                        groups.iter().any(|g| {
                            g.group.id == *id
                                && g.group.status.is_terminal()
                                && g.group.status != perch_core::ReviewGroupStatus::Stopped
                        })
                    })
                }),
            };
            if finished {
                unread.insert(key.clone());
            }
        }
        if app
            .unread_agent_results
            .with_untracked(|old| old != &unread)
        {
            app.unread_agent_results.set(unread);
        }
    }
    active
}

/// Whether any run or review group is active, or `None` once the window's
/// signals have been disposed.
fn has_active_work_untracked(state: AppState) -> Option<bool> {
    let runs = state.agent_runs.try_with_untracked(|runs| {
        runs.map(|runs| runs.iter().any(|run| run.status.is_active()))
    })?;
    let groups = state.review_groups.try_with_untracked(|all| {
        all.map(|all| {
            all.values()
                .any(|groups| groups.iter().any(|g| g.group.status.is_active()))
        })
    })?;
    Some(runs || groups)
}

fn arm_clock(state: AppState) {
    if state.agents_clock_armed.get_untracked() {
        return;
    }
    state.agents_clock_armed.set(true);
    tick_clock(state);
}

/// Advance the agents clock once while work is active, or disarm it once all
/// active runs and reviews have finished. Returns whether another tick is due.
fn step_clock(state: AppState) -> bool {
    match has_active_work_untracked(state) {
        Some(true) => {
            state.agent_now.set(jiff::Timestamp::now());
            true
        }
        Some(false) => {
            state.agents_clock_armed.set(false);
            false
        }
        None => false,
    }
}

fn tick_clock(state: AppState) {
    if step_clock(state) {
        floem::action::exec_after(Duration::from_secs(1), move |_| tick_clock(state));
    }
}

/// A terminal transition stays lightweight in the popup: enough context to
/// identify it, and the action that goes to the durable detail, which the
/// whole card runs when clicked.
pub(crate) fn completion_toast(
    state: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    token: u64,
    run: AgentRunSummary,
) -> (impl IntoView, Rc<dyn Fn(crate::ui::OpenIn)>) {
    let color = status_color(run.status);
    let title = format!(
        "{} {}",
        run.backend_label(),
        run.status.label().to_lowercase()
    );
    let context = {
        let group = run.group_label();
        if group.is_empty() {
            run.purpose.label().to_string()
        } else {
            format!("{} · {group}", run.purpose.label())
        }
    };
    let open: Rc<dyn Fn(crate::ui::OpenIn)> = Rc::new(move |open_in| {
        state.dismiss_toast(token);
        list::go_to_run(state, review, &backend, &run, open_in);
    });
    let dismiss = icon_action(
        SidebarIcon::Close,
        "Dismiss agent completion",
        || true,
        move || state.dismiss_toast(token),
    );
    let body = Stack::horizontal((
        crate::ui::toast::dot(color),
        Stack::vertical((
            Label::derived(move || title.clone()).style(|s| {
                s.font_size(theme::TEXT_BODY)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::fg())
                    .selectable(false)
            }),
            Label::derived(move || context.clone()).style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::fg_subtle())
                    .text_ellipsis()
                    .min_width(0.0)
                    .selectable(false)
            }),
        ))
        .style(|s| s.flex_col().gap(3.0).min_width(0.0).flex_grow(1.0_f32)),
        dismiss,
    ))
    .style(|s| s.items_center().width_full().gap(9.0));
    (body, open)
}

#[cfg(test)]
mod tests {
    use super::*;
    use floem::headless::{HeadlessHarness, TestRoot};

    fn running_record() -> perch_core::RunRecord {
        perch_core::RunRecord {
            id: "stream".into(),
            owner: perch_core::RunOwner::Unavailable {
                legacy_thread_id: None,
            },
            backend: "claude-code".into(),
            requested_model: "sonnet".into(),
            model: "sonnet".into(),
            requested_effort: "high".into(),
            effort: "high".into(),
            original_request: "Explain the scheduler".into(),
            status: perch_core::RunStatus::Running,
            queued_at: "2026-09-19T10:00:00Z".parse().unwrap(),
            started_at: Some("2026-09-19T10:00:01Z".parse().unwrap()),
            latest_activity: Some("Reading the queue".into()),
            last_event_sequence: 1,
            ..perch_core::RunRecord::default()
        }
    }

    /// The clock that moves the elapsed times starts when work arrives,
    /// wherever the runs are on screen.
    #[test]
    fn the_clock_arms_when_work_arrives() {
        let root = TestRoot::new();
        let app = AppState::new();
        let review = ReviewState::new();
        let backend = Rc::new(Backend::detached());
        let view = crate::ui::app_view(app, review, backend);
        let mut harness = HeadlessHarness::new_with_size(root, view, 900.0, 700.0);
        harness.rebuild();
        assert!(!app.agents_clock_armed.get());

        app.merge_agent_runs([perch_core::RunSummary::from(&running_record())]);
        harness.rebuild();
        assert!(app.agents_clock_armed.get());
    }

    #[test]
    fn background_run_progress_does_not_request_a_window_paint() {
        let (mut harness, app, review, _commands) = test_support::window();
        let mut run = running_record();
        app.update_agent_run(&run);
        test_support::settle(&mut harness);
        harness.clear_paint_request();

        let polled = app.now.get_untracked();
        assert!(step_clock(app));
        run.last_event_sequence += 1;
        run.latest_activity = Some("Reading the next file".into());
        app.apply_with_review(
            crate::backend::Event::AgentRunUpdated { run: Box::new(run) },
            review,
        );
        harness.rebuild();
        assert_eq!(app.now.get_untracked(), polled);
        assert!(!harness.paint_requested());
    }

    #[test]
    fn the_clock_arms_and_ticks_for_active_reviews_without_runs() {
        let root = TestRoot::new();
        let app = AppState::new();
        let review = ReviewState::new();
        let backend = Rc::new(Backend::detached());
        let view = crate::ui::app_view(app, review, backend);
        let mut harness = HeadlessHarness::new_with_size(root, view, 900.0, 700.0);
        harness.rebuild();
        assert!(!app.agents_clock_armed.get());

        let mut preparing = test_support::review(1, &[]);
        preparing.group.status = perch_core::ReviewGroupStatus::Preparing;
        test_support::set_reviews(app, vec![preparing.clone()]);
        harness.rebuild();
        assert!(app.agents_clock_armed.get());
        assert!(step_clock(app));

        let mut reconciling = preparing.clone();
        reconciling.group.status = perch_core::ReviewGroupStatus::Reconciling;
        test_support::set_reviews(app, vec![reconciling]);
        harness.rebuild();
        assert!(step_clock(app));
        assert!(app.agents_clock_armed.get());

        let mut done = preparing;
        done.group.status = perch_core::ReviewGroupStatus::Completed;
        test_support::set_reviews(app, vec![done]);
        harness.rebuild();
        assert!(!step_clock(app));
        assert!(!app.agents_clock_armed.get());
    }

    #[test]
    fn review_group_updates_do_not_repaint_unchanged_header_or_finding_controls() {
        let (mut harness, app, review, _commands) = test_support::window();
        let done_group = test_support::review(1, &["a1"]);
        let mut active_group = test_support::review(2, &["a2", "a3"]);
        active_group.group.status = perch_core::ReviewGroupStatus::Reviewing;
        active_group.attempts[0].phase = perch_core::ReviewerPhase::Queued;
        active_group.attempts[1].phase = perch_core::ReviewerPhase::Reviewing;

        let thread = test_support::thread("t-finding", "Null dereference", 12);
        let when = test_support::at("2026-09-19T10:00:00Z");
        let finding = crate::review::model::ReviewFindingSummary {
            finding: perch_core::Finding {
                id: "f-1".into(),
                item_id: "pr".into(),
                stable_key: "f-1".into(),
                thread_id: "t-finding".into(),
                created_group_id: Some("group-1".into()),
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
            severity: perch_core::FindingSeverity::High,
            primary_attempt_id: None,
            attributions: Vec::new(),
            seen_in_reviews: vec![1],
            backend: Some("claude-code".into()),
            model: Some("sonnet".into()),
            original_review_number: Some(1),
            title: "Null dereference".into(),
            other_reviews: Vec::new(),
        };
        test_support::set_reviews(app, vec![active_group.clone(), done_group]);
        app.update_review_finding("pr".into(), finding);
        review.set_comment_threads(std::sync::Arc::new(vec![thread]));
        test_support::settle(&mut harness);
        let dismiss_before = test_support::named(harness.root_id(), "\"Dismiss\"")
            .expect("finding controls rendered");
        harness.clear_paint_request();

        // Update on another item leaves the open PR untouched.
        let mut other = test_support::review(1, &["o1"]);
        other.group.id = "other-group".into();
        other.group.item_id = "other-pr".into();
        other.group.status = perch_core::ReviewGroupStatus::Reviewing;
        app.apply_with_review(
            crate::backend::Event::ReviewGroupUpdated {
                item_id: "other-pr".into(),
                summary: Box::new(other),
            },
            review,
        );
        // Update on the open PR whose progress and
        // original finding group (`group-1`) did not change.
        active_group.attempts[0].phase = perch_core::ReviewerPhase::Reviewing;
        app.apply_with_review(
            crate::backend::Event::ReviewGroupUpdated {
                item_id: "pr".into(),
                summary: Box::new(active_group),
            },
            review,
        );
        harness.rebuild();

        assert!(!harness.paint_requested());
        let dismiss_after = test_support::named(harness.root_id(), "\"Dismiss\"")
            .expect("finding controls still present");
        assert_eq!(dismiss_before, dismiss_after);
    }
}

/// Fixtures for the Agents panel: the pull request
/// window, with a backend whose commands the test can read, and runs,
/// reviews and threads to put on it.
#[cfg(test)]
pub(crate) mod test_support {
    use std::rc::Rc;
    use std::sync::Arc;

    use floem::headless::{HeadlessHarness, TestRoot};
    use floem::reactive::SignalUpdate;

    use crate::backend::{Backend, Command};
    use crate::review::model::{Phase, ReviewState};
    use crate::state::AppState;

    pub(crate) use crate::review::header::tests::{named, rect};

    pub(crate) fn at(s: &str) -> jiff::Timestamp {
        s.parse().unwrap()
    }

    /// A question on `item` asked at `minute` past ten, in thread `t-{id}`.
    pub(crate) fn record(
        id: &str,
        item: &str,
        status: perch_core::RunStatus,
        minute: u32,
    ) -> perch_core::RunRecord {
        let when = at(&format!("2026-09-19T10:{minute:02}:00Z"));
        perch_core::RunRecord {
            id: id.into(),
            owner: perch_core::RunOwner::Discussion {
                item_id: item.into(),
                thread_id: format!("t-{id}"),
                request_id: format!("r-{id}"),
            },
            backend: "claude-code".into(),
            model: "sonnet".into(),
            effort: "high".into(),
            original_request: format!("Question {id}"),
            status,
            queued_at: when,
            started_at: Some(when),
            ended_at: (!matches!(
                status,
                perch_core::RunStatus::Running | perch_core::RunStatus::Queued
            ))
            .then_some(when),
            ..perch_core::RunRecord::default()
        }
    }

    /// A reviewer's run on `pr` for attempt `attempt`.
    pub(crate) fn reviewer(
        run: &str,
        attempt: &str,
        status: perch_core::RunStatus,
        minute: u32,
    ) -> perch_core::RunRecord {
        perch_core::RunRecord {
            owner: perch_core::RunOwner::Review {
                item_id: "pr".into(),
                reviewer_run_id: attempt.into(),
            },
            purpose: perch_core::comments::RunPurpose::WorktreeReview,
            ..record(run, "pr", status, minute)
        }
    }

    pub(crate) fn add(app: AppState, records: &[perch_core::RunRecord]) {
        app.merge_agent_runs(records.iter().map(perch_core::RunSummary::from));
    }

    /// Review `number` of `pr`, `group-{number}`, with an attempt for each
    /// of `attempts`, later the higher its number.
    pub(crate) fn review(
        number: u64,
        attempts: &[&str],
    ) -> crate::review::model::ReviewGroupSummary {
        let mut summary = super::model::tests::review_summary(&format!("group-{number}"), attempts);
        summary.group.number = number;
        let when = at(&format!("2026-09-19T{:02}:00:00Z", 8 + number));
        summary.group.created_at = when;
        summary.group.started_at = Some(when);
        summary
    }

    pub(crate) fn set_reviews(
        app: AppState,
        reviews: Vec<crate::review::model::ReviewGroupSummary>,
    ) {
        app.review_groups.update(|all| {
            all.insert("pr".into(), Arc::new(reviews));
        });
    }

    /// A thread on `src/a.rs` at `line` saying `body`.
    pub(crate) fn thread(id: &str, body: &str, line: u32) -> perch_core::CommentThread {
        let when = at("2026-09-19T10:00:00Z");
        perch_core::CommentThread {
            id: id.into(),
            worktree_id: "pr".into(),
            origin: perch_core::ThreadOrigin::Local,
            remote: None,
            anchor: Some(perch_core::Anchor {
                path: "src/a.rs".into(),
                start_line: line,
                line,
                side: perch_core::Side::Right,
                commit_sha: "head".into(),
            }),
            outdated: false,
            resolved: false,
            can_resolve: false,
            created_at: when,
            messages: vec![perch_core::CommentMessage {
                id: format!("{id}-m"),
                thread_id: id.into(),
                origin: perch_core::ThreadOrigin::Local,
                author: perch_core::Author::User,
                body: body.into(),
                created_at: when,
                run: None,
                remote_id: None,
                handle: None,
                html_url: None,
                diff_hunk: None,
                reactions: Default::default(),
            }],
        }
    }

    pub(crate) fn settle(harness: &mut HeadlessHarness) {
        for _ in 0..3 {
            harness.rebuild();
            harness.paint();
        }
    }

    pub(crate) fn click(harness: &mut HeadlessHarness, name: &str) {
        let at = rect(harness, name).center();
        harness.click(at.x, at.y);
        settle(harness);
    }

    pub(crate) fn shown(harness: &HeadlessHarness, name: &str) -> bool {
        named(harness.root_id(), name).is_some_and(|id| id.get_visual_rect_no_clip().height() > 0.0)
    }

    /// The window on an open pull request, `pr`, with a backend that
    /// records what it is asked.
    pub(crate) fn window() -> (
        HeadlessHarness,
        AppState,
        ReviewState,
        tokio::sync::mpsc::UnboundedReceiver<Command>,
    ) {
        let app = AppState::new();
        let state = ReviewState::new();
        let pull = crate::review::header::tests::pull_request(812);
        let mut item = perch_core::Item::new(
            &"slatedb/slatedb".parse().unwrap(),
            at("2026-09-20T12:00:00Z"),
        );
        item.id = "pr".into();
        item.subject = Some(perch_core::ItemSubject::PullRequest(pull.clone()));
        app.items.set(vec![item.clone()]);
        app.open_item.set(Some("pr".into()));
        state.item.set(Some(Arc::new(item)));
        state.pull_request.set(Some(Arc::new(pull)));
        state.ready.set(true);
        state.phase.set(Phase::Ready);
        state.composer_autofocus.set(false);
        state.submit_review_autofocus.set(false);
        let root = TestRoot::new();
        let (backend, commands) = Backend::recording();
        let view = crate::ui::app_view(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        settle(&mut harness);
        (harness, app, state, commands)
    }

    /// Everything the window has asked the backend for since last asked.
    pub(crate) fn sent(
        commands: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    ) -> Vec<Command> {
        let mut sent = Vec::new();
        while let Ok(command) = commands.try_recv() {
            sent.push(command);
        }
        sent
    }
}
