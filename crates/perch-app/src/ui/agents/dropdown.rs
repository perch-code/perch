//! Global agent history. Working runs lead the list, then finished ones.
//! Within each, the open item's come first. The scope switch can narrow
//! the list to just that item.
//!
//! A question's run goes to its thread on Conversation, where its answer
//! is; a reviewer's run, or a review's row, to the review in the Review
//! popover, where its findings are. Under the pointer a row offers Stop
//! while its run works and Retry once it failed.
//!
//! The button sits before the item's one action, where Review opens its
//! popover, and on the pane with nothing open, so the runs can be reached
//! from anywhere. Its count is every item's running and queued work, and a
//! dot says a run is waiting on the reader.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use floem::event::EventPropagation;
use floem::prelude::*;
use floem::reactive::{Effect, Memo, RwSignal, SignalGet, SignalTrack, SignalUpdate, SignalWith};
use floem::style::Position;
use floem::views::{dyn_container, Container, Decorators, Empty, Label, ScrollExt, Stack};

use crate::backend::Backend;
use crate::icons::SidebarIcon;
use crate::review::cards::{hover_action, tip_on_overflow, tip_with, track_hover};
use crate::review::model::ReviewState;
use crate::review::{header, review_launch, run_view, threads};
use crate::state::AppState;
use crate::ui::widgets::{clickable, on_press, sidebar_glyph};
use crate::{theme, timefmt};

use super::model::{
    active_groups_with_reviews, duration_label, elapsed_label, group_review_runs,
    history_runs_with_reviews, item_runs, seconds_between, with_every_review, AgentReviewRunGroup,
    AgentRunEntry, AgentRunPurpose, AgentRunStatus, AgentRunSummary,
};
use super::{detail, queue_position, reviews, run_actions};

/// How many finished runs the dropdown lists.
pub const RECENT_RUNS: usize = 15;
const HEADER_HEIGHT: f64 = 48.0;
const ROW_HEIGHT: f64 = 54.0;
const ROW_GAP: f64 = 2.0;
const LIST_PADDING: f64 = 5.0;

/// Leave room below the bar and open on whole rows.
fn list_height(window_height: f64) -> f64 {
    let room = (window_height - theme::REVIEW_HEADER_HEIGHT - 12.0)
        .min(theme::AGENTS_DROPDOWN_MAX_HEIGHT)
        - HEADER_HEIGHT;
    let padding = 2.0 * LIST_PADDING - ROW_GAP;
    let stride = ROW_HEIGHT + ROW_GAP;
    let count = ((room - padding) / stride).floor().max(1.0);
    count * stride + padding
}

/// The button, and the dropdown under it while it is open.
pub fn button(app: AppState, review: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let count = Memo::new(move |_| {
        let (running, queued) = app.active_agent_counts();
        running + queued
    });
    let waiting = move || review.approvals.with(|pending| !pending.is_empty());
    // The glyph alone, with the count and the dot pinned to its corners.
    let button = Stack::new((
        sidebar_glyph(SidebarIcon::Agents, theme::fg_muted).style(|s| s.pointer_events_none()),
        Label::derived(move || count.get().to_string())
            .debug_name("agents count")
            .style(move |s| {
                s.position(Position::Absolute)
                    .inset_top(-1.0)
                    .inset_right(-3.0)
                    .font_size(10.0)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::running())
                    .height(15.0)
                    .min_width(15.0)
                    .padding_horiz(3.0)
                    .border(1.5)
                    .border_color(theme::canvas())
                    .border_radius(7.5)
                    .background(theme::github_bg())
                    .items_center()
                    .justify_center()
                    .selectable(false)
                    .pointer_events_none()
                    .apply_if(count.get() == 0, |s| s.hide())
            }),
        Empty::new().debug_name("agents waiting").style(move |s| {
            s.position(Position::Absolute)
                .inset_bottom(3.0)
                .inset_right(3.0)
                .size(8.0, 8.0)
                .border(1.5)
                .border_color(theme::canvas())
                .border_radius(4.0)
                .background(theme::draft_yellow())
                .pointer_events_none()
                .apply_if(!waiting(), |s| s.hide())
        }),
    ));
    let button_id = button.view_id();
    let click_backend = backend.clone();
    let key_backend = backend.clone();
    let button = button
        .on_event_stop(el::Click, move |_, _| {
            toggle(review, &click_backend, Some(button_id))
        })
        .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
            if matches!(key.code, Code::Enter | Code::Space) {
                toggle(review, &key_backend, Some(button_id));
                EventPropagation::Stop
            } else {
                EventPropagation::Continue
            }
        })
        .style(move |s| {
            clickable(s)
                .size(30.0, 30.0)
                .items_center()
                .justify_center()
                .border_radius(9.0)
                .keyboard_navigable()
                .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
                .hover(|s| s.background(theme::canvas_hover()))
                .apply_if(review.agents_dropdown_open.get(), |s| {
                    s.background(theme::canvas_hover())
                })
        })
        .debug_name("agents-button");

    let stack = Stack::new((
        tip_with(button, || {
            crate::keymap::tip("Agents", crate::keymap::Action::ToggleAgents)
        }),
        dyn_container(
            move || review.agents_dropdown_open.get(),
            move |open| {
                if open {
                    popover(app, review, backend.clone()).into_any()
                } else {
                    Empty::new().into_any()
                }
            },
        )
        .style(|s| {
            s.position(Position::Absolute)
                .inset_top(34.0)
                .inset_right(0.0)
                .z_index(100)
        }),
    ));
    // A press outside the button and what hangs from it shuts it: see
    // `ui::dismiss_popovers`.
    let anchor = stack.view_id();
    Effect::new(move |_| {
        if review.agents_dropdown_open.get() {
            review.agents_dropdown_anchor.set(Some(anchor));
        }
    });
    stack
        .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
            if key.code == Code::Escape
                && key.modifiers.is_empty()
                && review.agents_dropdown_open.get_untracked()
            {
                close(review, true);
                EventPropagation::Stop
            } else {
                EventPropagation::Continue
            }
        })
        // The bar it sits in lets the pointer through everywhere but its
        // controls; this is one.
        .style(|s| {
            s.position(Position::Relative)
                .flex_shrink(0.0_f32)
                .pointer_events_auto()
        })
}

/// Open the dropdown, or shut it when it is open. `opener` gets the
/// keyboard back when it shuts.
pub fn toggle(review: ReviewState, backend: &Backend, opener: Option<floem::ViewId>) {
    if review.agents_dropdown_open.get_untracked() {
        close(review, true);
    } else {
        open(review, backend, opener);
    }
}

/// Open the dropdown over whatever else hangs from the bar, and ask for
/// the runs it lists.
pub fn open(review: ReviewState, backend: &Backend, opener: Option<floem::ViewId>) {
    crate::review::header::close_details(review, false);
    crate::review::review_menu::close(review, false);
    crate::ui::usage::close(review, false);
    crate::ui::feedback::close(review, false);
    review.agents_dropdown_opener.set(opener);
    review.agents_dropdown_open.set(true);
    backend.load_agent_runs(RECENT_RUNS);
}

/// Shut the dropdown, giving the keyboard back to what had it when it
/// opened when `restore_focus`.
pub fn close(review: ReviewState, restore_focus: bool) {
    if !review.agents_dropdown_open.get_untracked() {
        return;
    }
    review.agents_dropdown_open.set(false);
    let opener = review.agents_dropdown_opener.get_untracked();
    review.agents_dropdown_opener.set(None);
    if restore_focus {
        if let Some(opener) = opener {
            opener.request_focus();
        }
    }
}

/// Go to a run where it is read: see `super::reveal`. A run on the item
/// open is brought into view in place; another item is opened first, and
/// the run brought into view once its discussion has landed.
pub fn go_to_run(app: AppState, review: ReviewState, backend: &Backend, run: &AgentRunSummary) {
    close(review, false);
    let Some(item_id) = run
        .item_id
        .clone()
        .filter(|item_id| run.source_available && app.item(item_id).is_some())
    else {
        app.complain("The source for this run is no longer available");
        return;
    };
    let same_item = app
        .open_item
        .with_untracked(|open| open.as_deref() == Some(item_id.as_str()))
        && review.is_showing();
    // A retained snapshot of the item is not where its threads are: the
    // item is opened again, as it is.
    if same_item && review.historical_review.with_untracked(Option::is_none) {
        if review.new_work_open.get_untracked() && review.item.with_untracked(Option::is_none) {
            review.leave_new_work();
        }
        review.pending_run_reveal.set(Some(run.id.clone()));
        return;
    }
    let navigation_id = backend.view_agent_owner(&item_id);
    app.begin_agent_run_navigation(item_id, run.id.clone(), navigation_id);
    app.begin_review(review, "Reading the discussion");
}

/// Compare runs on the fields a dropdown row displays or acts on, ignoring
/// streaming progress (`latest_activity`, `last_event_sequence`, `steps`,
/// `response`, usage) so live output does not rebuild the whole dropdown.
fn run_row_eq(a: &AgentRunSummary, b: &AgentRunSummary) -> bool {
    a.id == b.id
        && a.item_id == b.item_id
        && a.thread_id == b.thread_id
        && a.review_attempt_id == b.review_attempt_id
        && a.repository == b.repository
        && a.worktree == b.worktree
        && a.purpose == b.purpose
        && a.request == b.request
        && a.backend == b.backend
        && a.model == b.model
        && a.mode == b.mode
        && a.status == b.status
        && a.queue_position == b.queue_position
        && a.queued_at == b.queued_at
        && a.started_at == b.started_at
        && a.ended_at == b.ended_at
        && a.source_available == b.source_available
}

fn entry_eq(a: &AgentRunEntry, b: &AgentRunEntry) -> bool {
    match (a, b) {
        (AgentRunEntry::Run(a), AgentRunEntry::Run(b)) => run_row_eq(a, b),
        (AgentRunEntry::ReviewGroup(a), AgentRunEntry::ReviewGroup(b)) => {
            a.key == b.key
                && a.summary == b.summary
                && a.runs.len() == b.runs.len()
                && a.runs.iter().zip(&b.runs).all(|(x, y)| run_row_eq(x, y))
        }
        _ => false,
    }
}

/// The open item's runs.
#[derive(Clone)]
struct ThisItem {
    id: String,
    entries: Vec<AgentRunEntry>,
    /// Whether older runs are left to load, and whether a page is on its
    /// way.
    page: Option<(bool, bool)>,
}

impl PartialEq for ThisItem {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.page == other.page
            && self.entries.len() == other.entries.len()
            && self
                .entries
                .iter()
                .zip(&other.entries)
                .all(|(a, b)| entry_eq(a, b))
    }
}

/// What the dropdown lists: the open item's runs, what is working on
/// the other items, and the runs that finished last on them.
#[derive(Clone)]
struct Listing {
    this: Option<ThisItem>,
    working: Vec<AgentRunSummary>,
    finished: Vec<AgentRunSummary>,
}

impl PartialEq for Listing {
    fn eq(&self, other: &Self) -> bool {
        self.this == other.this
            && self.working.len() == other.working.len()
            && self
                .working
                .iter()
                .zip(&other.working)
                .all(|(a, b)| run_row_eq(a, b))
            && self.finished.len() == other.finished.len()
            && self
                .finished
                .iter()
                .zip(&other.finished)
                .all(|(a, b)| run_row_eq(a, b))
    }
}

fn listing(app: AppState, review: ReviewState, this_only: bool) -> Listing {
    let this_id = review
        .item
        .with(|item| item.as_ref().map(|item| item.id.clone()));
    let elsewhere = |run: &AgentRunSummary| this_id.is_none() || run.item_id != this_id;
    app.agent_runs.with(|runs| {
        let this = this_id.clone().map(|id| {
            let groups = app.review_groups_for(&id);
            let entries = with_every_review(
                group_review_runs(&item_runs(runs, &id, &groups), &groups),
                &groups,
            );
            let page = app
                .item_runs
                .with(|pages| pages.get(&id).map(|page| (page.has_more, page.loading)));
            ThisItem { id, entries, page }
        });
        if this_only && this.is_some() {
            return Listing {
                this,
                working: Vec::new(),
                finished: Vec::new(),
            };
        }
        let review_groups = app.review_groups.with(|all| {
            all.values()
                .flat_map(|groups| groups.iter().cloned())
                .collect::<Vec<_>>()
        });
        let working = active_groups_with_reviews(runs, None, &review_groups)
            .into_iter()
            .flat_map(|group| group.runs)
            .filter(|run| elsewhere(run))
            .collect();
        let finished = history_runs_with_reviews(runs, &review_groups)
            .into_iter()
            .filter(|run| elsewhere(run))
            .take(RECENT_RUNS)
            .collect();
        Listing {
            this,
            working,
            finished,
        }
    })
}

/// Keep a reference to another item short enough to read alongside the
/// agent and duration, even when the item's title is a whole sentence.
fn item_label(app: AppState, item: &perch_core::Item) -> String {
    if let Some(subject) = &item.subject {
        let repo = subject.repo();
        let reference = subject
            .kind()
            .reference(app.forge_kind_for_repo(repo), subject.number());
        format!("{} {reference}", repo.display_name())
    } else {
        item.title().to_string()
    }
}

/// The rows in the order they are drawn, for the arrow keys to move
/// through, and which one has the keyboard.
#[derive(Clone)]
struct Rows {
    ids: Rc<RefCell<Vec<(String, floem::ViewId)>>>,
    selected: RwSignal<Option<String>>,
    /// Whether the arrows have been used. The first row has the keyboard
    /// from the start, but is lit for it only once the keys are in use,
    /// so a click that opens the dropdown doesn't light a row it isn't on.
    keyed: RwSignal<bool>,
}

impl Rows {
    /// Note a row as the next in order, and follow it taking the keyboard.
    fn add<V: IntoView + 'static>(&self, name: String, view: V) -> impl IntoView {
        let view = view.into_intermediate();
        self.ids.borrow_mut().push((name.clone(), view.view_id()));
        let (selected, keyed) = (self.selected, self.keyed);
        view.debug_name(name.clone())
            .on_event_cont(el::FocusGained, move |_, _| {
                selected.set(Some(name.clone()))
            })
            .style(move |s| {
                s.apply_if(keyed.get(), |s| {
                    s.focus(|s| s.background(theme::menu_hover()))
                })
            })
    }

    fn index(&self) -> Option<usize> {
        self.selected.with_untracked(|selected| {
            let selected = selected.as_ref()?;
            self.ids
                .borrow()
                .iter()
                .position(|(key, _)| key == selected)
        })
    }
}

fn popover(app: AppState, review: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let rows = Rows {
        ids: Rc::new(RefCell::new(Vec::new())),
        selected: RwSignal::new(None),
        keyed: RwSignal::new(false),
    };
    // The open item's runs, the first page, the first time it is listed.
    if let Some(id) = review
        .item
        .with_untracked(|item| item.as_ref().map(|item| item.id.clone()))
    {
        super::load_item_runs(app, &backend, &id);
    }
    let this_only = RwSignal::new(false);
    let listing = Memo::new(move |_| {
        let current = this_only.get();
        (listing(app, review, current), current)
    });
    let build_rows = rows.clone();
    let body = dyn_container(
        move || listing.get(),
        move |(listing, current)| {
            build_rows.ids.borrow_mut().clear();
            let rows = &build_rows;
            let this_empty = listing.this.as_ref().is_none_or(|this| {
                this.entries.is_empty() && this.page.is_none_or(|(more, _)| !more)
            });
            if this_empty && listing.working.is_empty() && listing.finished.is_empty() {
                let loading = listing
                    .this
                    .is_some_and(|this| this.page.is_some_and(|(_, loading)| loading));
                return empty_state(loading, current).into_any();
            }
            let mut sections = Vec::new();
            let other = |run: AgentRunSummary| {
                row(app, review, backend.clone(), rows, run, false).into_any()
            };
            // What is working, the open item's first; then what finished,
            // its own again first.
            let (id, page, (this_working, this_finished)) = match listing.this {
                Some(this) => (
                    Some(this.id),
                    this.page,
                    this.entries.into_iter().partition(is_working),
                ),
                None => (None, None, (Vec::new(), Vec::new())),
            };
            let mine = |entries: Vec<AgentRunEntry>, sections: &mut Vec<floem::AnyView>| {
                for entry in entries {
                    sections.push(match entry {
                        AgentRunEntry::Run(run) => {
                            row(app, review, backend.clone(), rows, run, true).into_any()
                        }
                        AgentRunEntry::ReviewGroup(group) => {
                            review_row(app, review, backend.clone(), rows, group).into_any()
                        }
                    });
                }
            };
            mine(this_working, &mut sections);
            sections.extend(listing.working.into_iter().map(other));
            mine(this_finished, &mut sections);
            if let (Some(id), Some((true, loading))) = (id, page) {
                sections.push(older(app, backend.clone(), rows, id, loading).into_any());
            }
            sections.extend(listing.finished.into_iter().map(other));
            Stack::vertical_from_iter(sections)
                .style(|s| s.flex_col().width_full().padding(LIST_PADDING).gap(ROW_GAP))
                .into_any()
        },
    )
    .style(|s| s.width_full().max_width_full());

    let panel = Stack::vertical((
        heading(review, this_only),
        body.scroll()
            .scroll_to(move || {
                this_only.track();
                Some(floem::kurbo::Point::ZERO)
            })
            .style(move |s| {
                s.width_full()
                    .scrollbar_width(crate::ui::menu::GUTTER)
                    .max_height(list_height(app.window_height.get()))
            }),
    ));
    // Start at the top when opening or changing scope. When a run ends
    // and the rows move, keep the keyboard on the same run. An empty
    // scope keeps focus on the panel so Left can switch back.
    let panel_id = panel.view_id();
    let previous = Cell::new(None);
    let keys = rows.clone();
    panel
        .on_event_cont(el::UpdatePhaseLayout, move |_, _| {
            let scope = this_only.get_untracked();
            let ids = rows.ids.borrow();
            let first = ids.first().map_or(panel_id, |(_, id)| *id);
            let last = previous.replace(Some((scope, first)));
            if last == Some((scope, first)) {
                return;
            }
            if last.is_some_and(|(old, _)| old == scope) && rows.keyed.get_untracked() {
                if let Some(i) = rows.index() {
                    ids[i].1.request_focus();
                    ids[i].1.scroll_to(None);
                    return;
                }
            }
            first.request_focus();
        })
        .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
            let step: isize = match key.code {
                Code::ArrowDown => 1,
                Code::ArrowUp => -1,
                Code::ArrowLeft | Code::ArrowRight
                    if key.modifiers.is_empty() && review.item.with_untracked(Option::is_some) =>
                {
                    this_only.set(key.code == Code::ArrowRight);
                    return EventPropagation::Stop;
                }
                _ => return EventPropagation::Continue,
            };
            if !keys.keyed.get_untracked() {
                keys.keyed.set(true);
            }
            let rows = keys.ids.borrow();
            if rows.is_empty() {
                return EventPropagation::Stop;
            }
            let next = match keys.index() {
                Some(i) => (i as isize + step).clamp(0, rows.len() as isize - 1) as usize,
                None if step > 0 => 0,
                None => rows.len() - 1,
            };
            rows[next].1.request_focus();
            rows[next].1.scroll_to(None);
            EventPropagation::Stop
        })
        .style(|s| {
            s.width(theme::AGENTS_DROPDOWN_WIDTH)
                .focusable()
                .flex_col()
                .apply(crate::ui::menu::panel_surface(floem::style::Style::new()))
        })
        .debug_name("agents-dropdown")
}

/// Whether one of the open item's rows is working: its run, or any of a
/// review's reviewers.
fn is_working(entry: &AgentRunEntry) -> bool {
    match entry {
        AgentRunEntry::Run(run) => run.status.is_active(),
        AgentRunEntry::ReviewGroup(group) => reviews::group_status(group).is_active(),
    }
}

fn heading(review: ReviewState, this_only: RwSignal<bool>) -> impl IntoView {
    let segment = move |current: bool, label: floem::AnyView| {
        on_press(Container::new(label), move || this_only.set(current))
            .debug_name(if current {
                "agents-this-item"
            } else {
                "agents-all-items"
            })
            .style(move |s| {
                let on = current == this_only.get();
                s.height(24.0)
                    .padding_horiz(10.0)
                    .items_center()
                    .border_radius(6.0)
                    .font_size(theme::TEXT_BADGE)
                    .font_weight(theme::weight_emphasis())
                    .color(if on { theme::fg() } else { theme::fg_muted() })
                    .apply_if(on, |s| {
                        s.background(theme::menu_bg())
                            .box_shadow_blur(2.0)
                            .box_shadow_v_offset(1.0)
                            .box_shadow_color(theme::shadow())
                    })
                    .apply_if(!on, |s| s.hover(|s| s.color(theme::fg())))
            })
    };
    let current = Stack::horizontal((
        dyn_container(
            move || {
                review
                    .item
                    .with(|item| item.as_ref()?.subject.as_ref().map(|s| s.kind()))
            },
            move |kind| {
                let glyph = match kind {
                    Some(perch_core::ItemKind::PullRequest) => SidebarIcon::PullRequest,
                    Some(perch_core::ItemKind::Issue) => SidebarIcon::Issue,
                    None => SidebarIcon::Branch,
                };
                sidebar_glyph(glyph, move || {
                    if this_only.get() {
                        theme::fg()
                    } else {
                        theme::fg_muted()
                    }
                })
                .style(|s| s.size(13.0, 13.0))
            },
        ),
        Label::derived(move || {
            header::subject_reference(review).unwrap_or_else(|| "This worktree".into())
        }),
    ))
    .style(|s| s.gap(4.0).items_center().pointer_events_none());
    let switch = Stack::horizontal((
        segment(
            false,
            Label::new("All items")
                .style(|s| s.pointer_events_none())
                .into_any(),
        ),
        segment(true, current.into_any()),
    ))
    .style(move |s| {
        s.items_center()
            .padding(2.0)
            .gap(2.0)
            .background(theme::badge_bg())
            .border_radius(8.0)
            .apply_if(review.item.with(Option::is_none), |s| s.hide())
    });
    Stack::horizontal((
        Label::new("Agents").style(|s| {
            s.font_size(theme::TEXT_SECTION_TITLE)
                .font_weight(theme::weight_strong())
                .color(theme::fg())
                .selectable(false)
        }),
        switch,
    ))
    .style(|s| {
        s.width_full()
            .height(HEADER_HEIGHT)
            .padding_left(16.0)
            .padding_right(12.0)
            .items_center()
            .justify_between()
            .border_bottom(1.0)
            .border_color(theme::menu_separator())
    })
}

fn empty_state(loading: bool, this_only: bool) -> impl IntoView {
    let message = if loading {
        "Loading runs…"
    } else if this_only {
        "No runs on this item yet"
    } else {
        "No agent runs yet"
    };
    Stack::horizontal((
        sidebar_glyph(SidebarIcon::Agents, theme::fg_subtle),
        Label::new(message),
    ))
    .style(|s| {
        s.width_full()
            .height(80.0)
            .gap(8.0)
            .items_center()
            .justify_center()
            .font_size(theme::TEXT_META)
            .color(theme::fg_muted())
            .selectable(false)
    })
}

/// A working agent keeps its identity inside the spinner. Finished runs
/// keep the agent mark, except when an outcome needs attention.
#[derive(Clone, Copy)]
struct Mark {
    icon: SidebarIcon,
    status: AgentRunStatus,
    waiting: Memo<bool>,
    incomplete: bool,
}

impl Mark {
    fn color(self) -> floem::peniko::Color {
        if self.waiting.get() || self.incomplete {
            return theme::notice_fg();
        }
        match self.status {
            AgentRunStatus::Interrupted => theme::notice_fg(),
            AgentRunStatus::Failed => theme::closed(),
            AgentRunStatus::Starting | AgentRunStatus::Running | AgentRunStatus::Stopping => {
                theme::running()
            }
            AgentRunStatus::Completed if self.icon == SidebarIcon::TaskList => {
                theme::alert_important()
            }
            AgentRunStatus::Completed | AgentRunStatus::Stopped | AgentRunStatus::Queued => {
                theme::fg_muted()
            }
        }
    }

    fn view(self) -> impl IntoView {
        let icon = dyn_container(
            move || self.waiting.get(),
            move |waiting| {
                let icon = match self.status {
                    _ if waiting => SidebarIcon::Important,
                    _ if self.incomplete => SidebarIcon::Warning,
                    AgentRunStatus::Queued => SidebarIcon::Clock,
                    AgentRunStatus::Failed | AgentRunStatus::Interrupted => SidebarIcon::Warning,
                    AgentRunStatus::Stopped => SidebarIcon::Skip,
                    _ => self.icon,
                };
                sidebar_glyph(icon, move || self.color()).debug_name(format!("agent mark {icon:?}"))
            },
        );
        let ring = if self.status.may_stop() {
            run_view::spinner(theme::running)
                .style(move |s| {
                    s.absolute()
                        .inset(0.0)
                        .apply_if(self.waiting.get(), |s| s.hide())
                })
                .into_any()
        } else {
            Empty::new().into_any()
        };
        Stack::new((icon, ring)).style(move |s| {
            s.size(28.0, 28.0)
                .border_radius(14.0)
                .flex_shrink(0.0_f32)
                .items_center()
                .justify_center()
                .background(self.color().with_alpha(0.10))
                .pointer_events_none()
        })
    }
}

/// The right edge always has room for a clock. Live work counts up from
/// the start, while history says how recently the run finished.
fn clock(app: AppState, mark: Mark, when: Option<jiff::Timestamp>) -> impl IntoView {
    let active = mark.status.is_active();
    Label::derived(move || {
        let Some(at) = when else { return String::new() };
        if active {
            return duration_label(seconds_between(at, app.agent_now.get()));
        }
        let age = timefmt::short(at, app.now.get());
        if age == "now" {
            age
        } else {
            format!("{age} ago")
        }
    })
    .debug_name("agent time")
    .style(move |s| {
        s.font_size(theme::TEXT_BADGE)
            .color(if active {
                mark.color()
            } else {
                theme::fg_muted()
            })
            .flex_shrink(0.0_f32)
            .selectable(false)
    })
}

struct Row {
    name: String,
    subject: String,
    mark: Mark,
    when: Option<jiff::Timestamp>,
    available: bool,
}

/// The prompt gets the full line. Keep the time separate from the detail
/// so a long path, title or step can never push it out of view.
fn frame(
    app: AppState,
    rows: &Rows,
    row: Row,
    detail: impl Fn() -> String + 'static,
    actions: impl FnOnce(RwSignal<bool>) -> floem::AnyView,
    go: Rc<dyn Fn()>,
) -> impl IntoView {
    let Row {
        name,
        subject,
        mark,
        when,
        available,
    } = row;
    let hovered = RwSignal::new(false);
    let click = go.clone();
    let active = mark.status.is_active() && !mark.status.is_queued();
    let title = Label::new(subject.clone()).style(move |s| {
        s.font_size(theme::TEXT_META)
            .font_weight(theme::weight_emphasis())
            .color(theme::fg())
            .text_ellipsis()
            .min_width(0.0)
            .width_full()
            .selectable(false)
    });
    let detail = Memo::new(move |_| {
        if !available {
            "Source unavailable".to_string()
        } else if mark.waiting.get() {
            format!("Waiting on you · {}", detail())
        } else {
            detail()
        }
    });
    let byline = Label::derived(move || detail.get()).style(move |s| {
        let highlight = mark.waiting.get() || mark.incomplete || mark.status.may_retry();
        s.font_size(theme::TEXT_BADGE)
            .color(if highlight {
                mark.color()
            } else {
                theme::fg_muted()
            })
            .text_ellipsis()
            .min_width(0.0)
            .width_full()
            .selectable(false)
    });
    let view = Stack::horizontal((
        mark.view(),
        Stack::vertical((
            tip_on_overflow(title, move || subject.clone()).style(|s| s.width_full()),
            Stack::horizontal((
                tip_on_overflow(byline, move || detail.get())
                    .style(|s| s.flex_grow(1.0_f32).flex_basis(0.0)),
                clock(app, mark, when),
            ))
            .style(|s| s.width_full().items_center().gap(8.0)),
        ))
        .style(|s| {
            s.flex_col()
                .gap(3.0)
                .min_width(0.0)
                .flex_grow(1.0_f32)
                .flex_basis(0.0)
                .margin_left(10.0)
        }),
        Container::new(actions(hovered)).style(|s| s.flex_shrink(0.0_f32).items_center()),
    ))
    .on_event_stop(el::Click, move |_, _| {
        if available {
            click()
        }
    })
    .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
        if available && key.code == Code::Enter {
            go();
            EventPropagation::Stop
        } else {
            EventPropagation::Continue
        }
    })
    .style(move |s| {
        let base = s
            .width_full()
            .height(ROW_HEIGHT)
            .items_center()
            .padding_horiz(10.0)
            .border_radius(crate::ui::menu::ROW_RADIUS)
            .keyboard_navigable()
            .apply_if(active, |s| s.background(mark.color().with_alpha(0.07)));
        if available {
            clickable(base).hover(|s| {
                s.background(if active {
                    mark.color().with_alpha(0.13)
                } else {
                    theme::menu_hover()
                })
            })
        } else {
            base.opacity(0.6_f32)
        }
    });
    track_hover(rows.add(name, view), hovered)
}

/// Each row follows just its own step, so streaming output changes only
/// that line and leaves the keyboard and scroll position alone.
fn row(
    app: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    rows: &Rows,
    run: AgentRunSummary,
    current: bool,
) -> impl IntoView {
    let owner = run.item_id.as_deref().and_then(|id| app.item(id));
    let available = run.source_available && owner.is_some();
    let elsewhere = owner
        .filter(|_| !current)
        .map(|item| item_label(app, &item));
    let status = run.status;
    let waiting_id = run.id.clone();
    let waiting = Memo::new(move |_| {
        available
            && status.is_active()
            && review
                .approvals
                .with(|pending| pending.iter().any(|p| p.run_id == waiting_id))
    });
    let icon = if run.purpose == AgentRunPurpose::Review {
        SidebarIcon::TaskList
    } else {
        threads::agent_backend(&run.backend, &run.model)
            .map_or(SidebarIcon::Agents, SidebarIcon::Agent)
    };
    let row = Row {
        name: format!("agents-dropdown-run:{}", run.id),
        subject: run.subject(),
        mark: Mark {
            icon,
            status,
            waiting,
            incomplete: false,
        },
        when: Some(run.ended_at.unwrap_or_else(|| run.ran_at())),
        available,
    };
    let who = match run.mode {
        perch_core::RunMode::Work => format!("{} · Work", run.backend_label()),
        perch_core::RunMode::Ask => run.backend_label().to_owned(),
    };
    let id = run.id.clone();
    let thread = run.thread_id.clone();
    let elapsed = (!status.is_active()).then(|| elapsed_label(&run, || app.agent_now.get()));
    let detail = move || {
        let mut parts = vec![who.clone()];
        if !waiting.get() {
            match status {
                AgentRunStatus::Queued => parts.push(
                    queue_position(app, &id)
                        .map_or_else(|| "Queued".into(), |n| format!("Queue #{n}")),
                ),
                AgentRunStatus::Running | AgentRunStatus::Completed => {}
                _ => parts.push(status.label().to_string()),
            }
        }
        if let Some(elapsed) = &elapsed {
            parts.push(elapsed.clone());
        }
        if let Some(item) = &elsewhere {
            parts.push(item.clone());
        } else if let Some(thread) = &thread {
            if let Some(anchor) = review.comment_threads.with(|threads| {
                threads
                    .iter()
                    .find(|t| &t.id == thread)?
                    .anchor
                    .as_ref()
                    .map(|a| a.label())
            }) {
                parts.push(anchor);
            }
        }
        if status == AgentRunStatus::Running && !waiting.get() {
            let step = app.agent_runs.with(|runs| {
                runs.iter()
                    .find(|r| r.id == id)
                    .and_then(detail::latest_action)
            });
            parts.push(step.unwrap_or_else(|| "Running".to_string()));
        }
        parts.join(" · ")
    };
    let actions_backend = backend.clone();
    let go_run = run.clone();
    frame(
        app,
        rows,
        row,
        detail,
        move |hovered| run_actions(hovered, actions_backend, &run).into_any(),
        Rc::new(move || go_to_run(app, review, &backend, &go_run)),
    )
}

/// One of the open item's reviews, as one row for its reviewers: which
/// review it was, and who ran it and what it found or how it runs. It goes
/// to the review in the Review popover.
fn review_row(
    app: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    rows: &Rows,
    group: AgentReviewRunGroup,
) -> impl IntoView {
    let status = reviews::group_status(&group);
    // Which review and who ran it, over how it stands: a commit's hash
    // says nothing a reader goes by.
    let subject = [
        group.summary.as_ref().map_or_else(
            || "Review".to_string(),
            |summary| format!("Review #{}", summary.group.number),
        ),
        reviews::reviewers_label(&group),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(" \u{b7} ");
    let detail = match &group.summary {
        Some(summary) if status.is_active() => review_launch::progress_label(summary),
        None if status.is_active() => status.label().to_owned(),
        _ => reviews::how_label(&group, || app.agent_now.get()),
    };
    let ids = group.runs.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
    let waiting = Memo::new(move |_| {
        status.is_active()
            && review
                .approvals
                .with(|pending| pending.iter().any(|p| ids.contains(&p.run_id)))
    });
    let summary = group.summary.as_ref();
    let row = Row {
        name: format!("agents-dropdown-review:{}", group.key),
        subject,
        mark: Mark {
            icon: SidebarIcon::TaskList,
            status,
            waiting,
            incomplete: status == AgentRunStatus::Completed
                && summary.is_some_and(reviews::has_incomplete_ingestion),
        },
        when: summary
            .and_then(|s| s.group.ended_at)
            .or_else(|| group.ran_at()),
        available: true,
    };
    let retry = reviews::retryable_attempts(&group);
    let stop = reviews::stoppable(&group);
    let actions = move |hovered: RwSignal<bool>| -> floem::AnyView {
        if let Some(group_id) = stop {
            hover_action(
                hovered,
                SidebarIcon::Stop,
                "Stop review",
                "agent-review stop",
                Rc::new(move || backend.stop_review_group(&group_id)),
            )
            .into_any()
        } else if !retry.is_empty() {
            hover_action(
                hovered,
                SidebarIcon::Refresh,
                "Retry",
                "agent-review retry",
                Rc::new(move || {
                    for attempt in &retry {
                        backend.retry_review_attempt(attempt);
                    }
                }),
            )
            .into_any()
        } else {
            Empty::new().into_any()
        }
    };
    let key = group.key.clone();
    let go: Rc<dyn Fn()> = Rc::new(move || {
        close(review, false);
        super::open_review(review, key.clone());
    });
    frame(app, rows, row, move || detail.clone(), actions, go)
}

/// Load older runs of the open item, while it has more.
fn older(
    app: AppState,
    backend: Rc<Backend>,
    rows: &Rows,
    item_id: String,
    loading: bool,
) -> impl IntoView {
    let go = Rc::new(move || {
        if !loading {
            app.load_item_runs(&backend, &item_id, true);
        }
    });
    let key_go = go.clone();
    let view = Label::derived(move || {
        if loading {
            "Loading…".to_string()
        } else {
            "Load older runs".to_string()
        }
    })
    .on_event_stop(el::Click, move |_, _| go())
    .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
        if key.code == Code::Enter {
            key_go();
            EventPropagation::Stop
        } else {
            EventPropagation::Continue
        }
    })
    .style(|s| {
        clickable(s)
            .width_full()
            .padding_horiz(48.0)
            .border_radius(crate::ui::menu::ROW_RADIUS)
            .padding_vert(7.0)
            .font_size(theme::TEXT_BADGE)
            .color(theme::fg_muted())
            .selectable(false)
            .keyboard_navigable()
            .hover(|s| s.background(theme::canvas_hover()))
    });
    rows.add("agents-dropdown-older".into(), view)
}

#[cfg(test)]
mod tests {
    use super::*;

    use floem::headless::HeadlessHarness;
    use perch_core::RunStatus;

    use crate::backend::Command;
    use crate::review::doc::CardId;
    use crate::review::model::ItemTab;
    use crate::ui::agents::test_support::{
        add, click, named, record, rect, review as review_summary, reviewer, sent, set_reviews,
        settle, shown, thread, window as recording_window,
    };

    fn key(code: Code, name: Key) -> floem::event::Event {
        floem::event::Event::Key(KeyboardEvent {
            state: KeyState::Down,
            key: name,
            code,
            location: Default::default(),
            modifiers: Modifiers::empty(),
            repeat: false,
            is_composing: false,
        })
    }

    /// The pull request open, `pr`, and another item, `other`, in the
    /// sidebar: a run working on each, one finished on `pr` and one
    /// finished on `other`.
    fn window() -> (
        HeadlessHarness,
        AppState,
        ReviewState,
        tokio::sync::mpsc::UnboundedReceiver<Command>,
    ) {
        let (mut harness, app, review, commands) = recording_window();
        let pr = (*review.item.get().unwrap()).clone();
        let mut other = perch_core::Item::new(
            &"slatedb/slatedb".parse().unwrap(),
            "2026-09-20T12:00:00Z".parse().unwrap(),
        );
        other.id = "other".into();
        other.name = Some("other-branch".into());
        app.items.set(vec![pr, other]);
        add(
            app,
            &[
                record("a", "other", RunStatus::Running, 1),
                record("c", "pr", RunStatus::Running, 2),
                record("d", "pr", RunStatus::Completed, 3),
                record("e", "other", RunStatus::Completed, 4),
            ],
        );
        settle(&mut harness);
        (harness, app, review, commands)
    }

    fn open(harness: &mut HeadlessHarness) {
        click(harness, "agents-button");
    }

    fn y(harness: &HeadlessHarness, name: &str) -> f64 {
        rect(harness, name).y0
    }

    /// The button counts every item's working runs and marks one waiting
    /// on the reader. Its dropdown is one list under Agents: what works,
    /// the open pull request's first, then what finished, the pull
    /// request's first and a review's reviewers as one row for the
    /// review. A working run's row turns a spinner.
    #[test]
    fn the_dropdown_is_one_list_working_first_and_this_items_before_the_others() {
        let (mut harness, app, review, _) = window();
        add(
            app,
            &[
                reviewer("claude-run", "attempt-claude", RunStatus::Completed, 5),
                reviewer("codex-run", "attempt-codex", RunStatus::Completed, 6),
            ],
        );
        set_reviews(
            app,
            vec![review_summary(3, &["attempt-claude", "attempt-codex"])],
        );
        settle(&mut harness);
        let count = named(harness.root_id(), "agents count").unwrap();
        assert!(
            count.debug_name().contains("\"2\""),
            "{}",
            count.debug_name()
        );
        assert_eq!(rect(&harness, "agents waiting").width(), 0.0);
        review.approvals.set(vec![crate::backend::ApprovalView {
            run_id: "c".into(),
            id: "1".into(),
            item_id: "pr".into(),
            thread_id: "t-c".into(),
            title: "Connect to example.com".into(),
            command: None,
            detail: None,
            always: String::new(),
        }]);
        settle(&mut harness);
        assert!(
            rect(&harness, "agents waiting").width() > 0.0,
            "no dot for a run waiting"
        );

        open(&mut harness);
        assert!(review.agents_dropdown_open.get());
        let dropdown = rect(&harness, "agents-dropdown");
        let button = rect(&harness, "agents-button");
        assert_eq!(
            dropdown.x1, button.x1,
            "under the button, at its right edge"
        );
        assert!(dropdown.y0 >= button.y1);
        for text in [
            "\"Agents\"",
            "other-branch · Running",
            "Claude · 0s · other-branch",
            "Waiting on you",
        ] {
            assert!(
                named(harness.root_id(), text).is_some(),
                "the dropdown has no {text}"
            );
        }
        for text in [
            "\"THIS PULL REQUEST\"",
            "\"RUNNING ELSEWHERE\"",
            "\"ACTIVE\"",
            "\"RECENT\"",
        ] {
            assert!(
                named(harness.root_id(), text).is_none(),
                "the dropdown still has {text}"
            );
        }
        for (row, spins) in [
            ("agents-dropdown-run:a", true),
            ("agents-dropdown-run:c", true),
            ("agents-dropdown-run:d", false),
            ("agents-dropdown-run:e", false),
        ] {
            assert_eq!(
                named(rect_id(&harness, row), "spinner").is_some(),
                spins,
                "{row}'s mark"
            );
        }
        // Working, the pull request's first; then finished, the pull
        // request's newest first with the review one row for its two
        // reviewers, then the other item's.
        let this = [
            "agents-dropdown-run:c",
            "agents-dropdown-run:a",
            "agents-dropdown-review:group-3",
            "agents-dropdown-run:d",
            "agents-dropdown-run:e",
        ];
        for pair in this.windows(2) {
            assert!(
                y(&harness, pair[0]) < y(&harness, pair[1]),
                "{} is not over {}",
                pair[0],
                pair[1]
            );
        }
        assert!(named(harness.root_id(), "agents-dropdown-run:claude-run").is_none());
        assert!(named(harness.root_id(), "Review #3 · Claude").is_some());
        assert!(named(harness.root_id(), "\"nothing found\"").is_some());
        // The pull request's run is not listed again with the others'.
        let mut rows = Vec::new();
        fn all(id: floem::ViewId, rows: &mut Vec<String>) {
            if id.debug_name().contains("agents-dropdown-run:d") {
                rows.push(id.debug_name().to_string());
            }
            for child in id.children() {
                all(child, rows);
            }
        }
        all(rect_id(&harness, "agents-dropdown"), &mut rows);
        assert_eq!(rows.len(), 1, "the pull request's run is listed twice");
        assert!(named(harness.root_id(), "Claude · 0s · slatedb/slatedb #812").is_none());
    }

    fn rect_id(harness: &HeadlessHarness, name: &str) -> floem::ViewId {
        named(harness.root_id(), name).unwrap()
    }

    /// With no item open the dropdown is the one list: what works, then
    /// what finished.
    #[test]
    fn with_nothing_open_the_dropdown_is_one_list() {
        let (mut harness, _app, review, _) = window();
        click(&mut harness, "close button");
        assert!(review.item.get().is_none());
        open(&mut harness);
        assert!(!shown(&harness, "agents-this-item"));
        assert!(!shown(&harness, "agents-all-items"));
        for text in ["\"Agents\"", "Claude · 0s · slatedb/slatedb #812"] {
            assert!(
                named(harness.root_id(), text).is_some(),
                "the dropdown has no {text}"
            );
        }
        for text in ["\"THIS PULL REQUEST\"", "\"ACTIVE\"", "\"RECENT\""] {
            assert!(
                named(harness.root_id(), text).is_none(),
                "the dropdown still has {text}"
            );
        }
        let rows = ["c", "a", "d", "e"].map(|run| format!("agents-dropdown-run:{run}"));
        assert!(y(&harness, &rows[0]).max(y(&harness, &rows[1])) < y(&harness, &rows[2]));
        assert!(y(&harness, &rows[0]).max(y(&harness, &rows[1])) < y(&harness, &rows[3]));
    }

    #[test]
    fn the_scope_switch_keeps_just_the_open_items_runs_and_reviews() {
        let (mut harness, app, review, _) = window();
        set_reviews(app, vec![review_summary(2, &[])]);
        open(&mut harness);
        assert!(named(rect_id(&harness, "agents-this-item"), "#812").is_some());
        click(&mut harness, "agents-this-item");
        for name in ["agents-dropdown-run:a", "agents-dropdown-run:e"] {
            assert!(!shown(&harness, name));
        }
        assert!(shown(&harness, "agents-dropdown-review:group-2"));
        assert!(harness.is_focused(rect_id(&harness, "agents-dropdown-run:c")));
        harness.dispatch_event(key(Code::ArrowDown, Key::Named(NamedKey::ArrowDown)));
        settle(&mut harness);
        assert!(harness.is_focused(rect_id(&harness, "agents-dropdown-run:d")));
        harness.dispatch_event(key(Code::ArrowLeft, Key::Named(NamedKey::ArrowLeft)));
        settle(&mut harness);
        assert!(shown(&harness, "agents-dropdown-run:a"));
        assert!(shown(&harness, "agents-dropdown-run:e"));
        assert!(harness.is_focused(rect_id(&harness, "agents-dropdown-run:c")));
        harness.dispatch_event(key(Code::ArrowRight, Key::Named(NamedKey::ArrowRight)));
        settle(&mut harness);
        assert!(!shown(&harness, "agents-dropdown-run:a"));
        harness.dispatch_event(key(Code::Escape, Key::Named(NamedKey::Escape)));
        settle(&mut harness);
        assert!(!review.agents_dropdown_open.get());
        open(&mut harness);
        assert!(shown(&harness, "agents-dropdown-run:a"));
    }

    #[test]
    fn an_empty_scope_can_be_left_with_the_keyboard() {
        let (mut harness, app, _, _) = window();
        app.agent_runs.update(|runs| {
            std::sync::Arc::make_mut(runs).retain(|r| r.item_id.as_deref() != Some("pr"));
        });
        app.item_runs.update(|pages| {
            pages.insert("pr".into(), crate::state::HistoryPage::default());
        });
        open(&mut harness);
        harness.dispatch_event(key(Code::ArrowRight, Key::Named(NamedKey::ArrowRight)));
        settle(&mut harness);
        assert!(shown(&harness, "No runs on this item yet"));
        harness.dispatch_event(key(Code::ArrowLeft, Key::Named(NamedKey::ArrowLeft)));
        settle(&mut harness);
        assert!(harness.is_focused(rect_id(&harness, "agents-dropdown-run:a")));
    }

    #[test]
    fn a_run_finishing_does_not_move_the_keyboard_to_another_run() {
        let (mut harness, app, _, _) = window();
        open(&mut harness);
        harness.dispatch_event(key(Code::ArrowDown, Key::Named(NamedKey::ArrowDown)));
        settle(&mut harness);
        assert!(harness.is_focused(rect_id(&harness, "agents-dropdown-run:a")));
        app.update_agent_run(&record("c", "pr", RunStatus::Completed, 2));
        settle(&mut harness);
        assert!(harness.is_focused(rect_id(&harness, "agents-dropdown-run:a")));
    }

    /// Under the pointer, a working run's row stops it and a failed
    /// one's runs it again; a review's row stops or retries the review.
    #[test]
    fn stop_and_retry_under_the_pointer_go_to_the_backend() {
        let (mut harness, app, _review, mut commands) = window();
        add(
            app,
            &[
                record("f", "pr", RunStatus::Failed, 5),
                reviewer("claude-run", "attempt-claude", RunStatus::Failed, 6),
            ],
        );
        let mut failed = review_summary(3, &["attempt-claude"]);
        failed.group.status = perch_core::ReviewGroupStatus::Failed;
        failed.attempts[0].phase = perch_core::ReviewerPhase::Failed;
        set_reviews(app, vec![failed]);
        open(&mut harness);
        sent(&mut commands);

        let press = |harness: &mut HeadlessHarness, row: &str, action: &str| {
            let at = rect(harness, row);
            harness.pointer_move(at.x0 + 40.0, at.center().y);
            settle(harness);
            let action = named(rect_id(harness, row), action)
                .unwrap_or_else(|| panic!("{row} has no {action}"))
                .get_visual_rect_no_clip();
            assert!(action.height() > 0.0, "{row}'s action is not drawn");
            harness.click(action.center().x, action.center().y);
            settle(harness);
        };
        press(&mut harness, "agents-dropdown-run:c", "agent-run stop");
        assert!(
            sent(&mut commands)
                .iter()
                .any(|c| matches!(c, Command::CancelRun { run_id } if run_id == "c")),
            "Stop did not cancel the run"
        );
        press(&mut harness, "agents-dropdown-run:f", "agent-run retry");
        assert!(
            sent(&mut commands)
                .iter()
                .any(|c| matches!(c, Command::RetryRun { run_id } if run_id == "f")),
            "Retry did not run it again"
        );
        press(
            &mut harness,
            "agents-dropdown-review:group-3",
            "agent-review retry",
        );
        assert!(
            sent(&mut commands).iter().any(|c| matches!(
                c,
                Command::RetryReviewAttempt { attempt_id } if attempt_id == "attempt-claude"
            )),
            "Retry did not run the review's reviewer again"
        );
        assert!(
            _review.agents_dropdown_open.get(),
            "an action went to the run"
        );
    }

    /// A run with no thread opens its log. Escape folds the monitor.
    #[test]
    fn a_question_without_a_thread_opens_its_output() {
        let (mut harness, app, review, _) = window();
        let mut run = AgentRunSummary::from_summary(&perch_core::RunSummary::from(&record(
            "q",
            "pr",
            RunStatus::Completed,
            7,
        )));
        run.thread_id = None;
        app.agent_runs.update(|runs| {
            let mut all = (**runs).clone();
            all.push(run);
            *runs = std::sync::Arc::new(all);
        });
        settle(&mut harness);
        open(&mut harness);
        click(&mut harness, "agents-dropdown-run:q");
        settle(&mut harness);
        assert!(!review.agents_dropdown_open.get());
        assert_eq!(review.agent_output.get().as_deref(), Some("q"));
        assert!(shown(&harness, "agent-output-panel"));
        assert_eq!(review.focus_card.get(), None);
        let popover = review.review_open.get();

        harness.dispatch_event(key(Code::Escape, Key::Named(NamedKey::Escape)));
        settle(&mut harness);
        assert_eq!(review.agent_output.get(), None);
        assert!(!shown(&harness, "agent-output-panel"));
        assert_eq!(review.review_open.get(), popover, "Escape reached under it");

        // The monitor now belongs to the item, which New work can cover.
        review.leave_for_new_work();
        app.new_work.open.set(true);
        settle(&mut harness);
        open(&mut harness);
        click(&mut harness, "agents-dropdown-run:q");
        settle(&mut harness);
        assert!(!app.new_work.open.get());
        assert!(shown(&harness, "agent-output-panel"));
    }

    /// A question's run on the open item goes to its thread on
    /// Conversation, which comes into view.
    #[test]
    fn a_question_goes_to_its_thread() {
        let (mut harness, _app, review, _) = window();
        review.set_comment_threads(std::sync::Arc::new(vec![thread(
            "t-d",
            "Why the fence?",
            4,
        )]));
        review.show_tab(ItemTab::Code);
        settle(&mut harness);
        open(&mut harness);
        click(&mut harness, "agents-dropdown-run:d");
        settle(&mut harness);
        assert!(!review.agents_dropdown_open.get());
        assert_eq!(review.tab.get(), ItemTab::Conversation);
        assert_eq!(review.pending_run_reveal.get(), None);
        assert_eq!(
            review.pending_focus_card.get(),
            None,
            "the card never took it"
        );
        assert_eq!(review.focus_card.get(), Some(CardId::Thread("t-d".into())));
        let card = named(harness.root_id(), "Why the fence?")
            .expect("the thread is not on the page")
            .get_visual_rect_no_clip();
        let page = rect(&harness, "conversation column");
        assert!(
            card.height() > 0.0 && card.y0 < page.y1,
            "the thread is not in view"
        );
    }

    /// A review's row, or a reviewer's run, goes to the review in the
    /// Review popover: open there, and the reader's own review folded.
    #[test]
    fn a_review_opens_the_review_popover_at_it() {
        let (mut harness, app, review, _) = window();
        add(
            app,
            &[reviewer(
                "claude-run",
                "attempt-claude",
                RunStatus::Completed,
                5,
            )],
        );
        set_reviews(
            app,
            vec![
                review_summary(2, &[]),
                review_summary(3, &["attempt-claude"]),
            ],
        );
        settle(&mut harness);
        open(&mut harness);
        click(&mut harness, "agents-dropdown-review:group-2");
        assert!(!review.agents_dropdown_open.get());
        assert!(review.review_open.get());
        assert_eq!(
            review.review_tab.get(),
            crate::review::model::ReviewPopoverTab::Agents
        );
        assert_eq!(review.review_expanded.get().as_deref(), Some("group-2"));
        assert!(
            shown(&harness, "review-popover-tab:your-review"),
            "your review tab is missing"
        );
        let body = named(
            rect_id(&harness, "agent-review:group-2"),
            "agent-review-body",
        );
        assert!(
            body.is_some_and(|body| body.get_visual_rect_no_clip().height() > 0.0),
            "the review is not open"
        );
        assert!(review.review_older_shown.get(), "an older review is hidden");

        // A reviewer's run, from wherever it is asked for.
        crate::review::review_menu::close(review, false);
        settle(&mut harness);
        review.pending_run_reveal.set(Some("claude-run".into()));
        settle(&mut harness);
        assert!(review.review_open.get());
        assert_eq!(review.review_expanded.get().as_deref(), Some("group-3"));
    }

    /// Picking a run or review for the covered item from Agents while new
    /// work is up shuts new work and leaves it one step back.
    #[test]
    fn picking_covered_item_from_agents_closes_new_work_as_one_step() {
        use crate::review::model::Spot;
        let (mut harness, app, _, _) = window();
        let review = app.review.get_untracked().expect("window review");
        review.set_comment_threads(std::sync::Arc::new(vec![thread(
            "t-d",
            "Why the fence?",
            4,
        )]));
        set_reviews(app, vec![review_summary(2, &[])]);
        review.show_tab(ItemTab::Code);
        settle(&mut harness);

        // Thread run on the covered item: shuts new work and switches to
        // Conversation in one history step back to new work.
        crate::ui::new_work::open(app, &Backend::detached());
        settle(&mut harness);
        assert!(app.new_work.open.get());
        open(&mut harness);
        click(&mut harness, "agents-dropdown-run:d");
        settle(&mut harness);
        assert!(!app.new_work.open.get(), "new work stayed over the thread");
        assert_eq!(review.tab.get(), ItemTab::Conversation);
        assert_eq!(review.focus_card.get(), Some(CardId::Thread("t-d".into())));
        assert_eq!(
            review.travel(true).map(|p| p.spot),
            Some(Spot::NewWork),
            "Back did not return straight to new work"
        );

        // Review row on the covered item: shuts new work and opens the
        // Review popover with new work one step back.
        review.travel_to_new_work(|| crate::ui::new_work::open(app, &Backend::detached()));
        settle(&mut harness);
        assert!(app.new_work.open.get());
        open(&mut harness);
        click(&mut harness, "agents-dropdown-review:group-2");
        settle(&mut harness);
        assert!(!app.new_work.open.get(), "new work stayed over the review");
        assert!(review.review_open.get());
        assert_eq!(
            review.travel(true).map(|p| p.spot),
            Some(Spot::NewWork),
            "Back did not return to new work"
        );
    }

    /// Older runs of the open item load a page at a time while it has more.
    #[test]
    fn older_runs_load_while_the_item_has_more() {
        let (mut harness, app, _review, _) = window();
        app.item_runs.update(|pages| {
            pages.insert(
                "pr".into(),
                crate::state::HistoryPage {
                    has_more: true,
                    loading: false,
                },
            );
        });
        open(&mut harness);
        assert!(named(harness.root_id(), "\"Load older runs\"").is_some());
        click(&mut harness, "agents-dropdown-older");
        assert!(app.item_runs.with(|pages| pages["pr"].loading));
        assert!(named(harness.root_id(), "\"Loading…\"").is_some());
    }

    /// The keyboard is on the first row as the dropdown opens; the arrows
    /// move it and Enter goes to the run.
    #[test]
    fn the_arrows_move_through_the_runs_and_enter_goes_to_one() {
        let (mut harness, _app, review, _) = window();
        open(&mut harness);
        let row =
            |id: &str| named(harness.root_id(), &format!("agents-dropdown-run:{id}")).unwrap();
        let (a, c, d) = (row("a"), row("c"), row("d"));
        let order = {
            let mut rows = [("a", a), ("c", c), ("d", d)];
            rows.sort_by(|x, y| {
                x.1.get_visual_rect_no_clip()
                    .y0
                    .total_cmp(&y.1.get_visual_rect_no_clip().y0)
            });
            rows
        };
        assert!(
            harness.is_focused(order[0].1),
            "the first row does not have the keyboard"
        );
        harness.dispatch_event(key(Code::ArrowDown, Key::Named(NamedKey::ArrowDown)));
        settle(&mut harness);
        assert!(harness.is_focused(order[1].1));
        harness.dispatch_event(key(Code::ArrowDown, Key::Named(NamedKey::ArrowDown)));
        settle(&mut harness);
        assert!(harness.is_focused(order[2].1));
        harness.dispatch_event(key(Code::ArrowUp, Key::Named(NamedKey::ArrowUp)));
        settle(&mut harness);
        assert!(harness.is_focused(order[1].1));
        harness.dispatch_event(key(Code::Enter, Key::Named(NamedKey::Enter)));
        settle(&mut harness);
        assert!(!review.agents_dropdown_open.get());
    }

    /// The dropdown and Review shut each other.
    #[test]
    fn the_dropdown_and_review_shut_each_other() {
        let (mut harness, _app, review, _) = window();
        open(&mut harness);
        click(&mut harness, "review-control");
        assert!(review.review_open.get());
        assert!(!review.agents_dropdown_open.get());

        open(&mut harness);
        assert!(review.agents_dropdown_open.get());
        assert!(!review.review_open.get());
    }

    /// The toast a run leaves as it finishes goes to it as a row does,
    /// from a click anywhere on the card but its close button.
    #[test]
    fn a_finished_runs_toast_goes_to_it() {
        let (mut harness, app, review, _) = window();
        review.set_comment_threads(std::sync::Arc::new(vec![thread("t-c", "Why the lock?", 4)]));
        review.show_tab(ItemTab::Code);
        app.update_agent_run(&record("c", "pr", RunStatus::Completed, 2));
        settle(&mut harness);
        let toast = named(harness.root_id(), "toast").expect("no toast");
        assert!(named(toast, "\"View\"").is_none(), "a View button");
        let close = named(toast, "Dismiss agent completion").expect("no close button");
        let card = toast.get_visual_rect_no_clip();
        let close = close.get_visual_rect_no_clip();
        // The blank strip between the text and the close button.
        harness.click(close.x0 - 6.0, card.center().y);
        settle(&mut harness);
        assert_eq!(review.tab.get(), ItemTab::Conversation);
        assert_eq!(review.focus_card.get(), Some(CardId::Thread("t-c".into())));
        assert!(app.current_toast().is_none());
    }

    /// Closing a run's toast takes it down and goes nowhere.
    #[test]
    fn closing_a_finished_runs_toast_stays_put() {
        let (mut harness, app, review, _) = window();
        review.show_tab(ItemTab::Code);
        app.update_agent_run(&record("c", "pr", RunStatus::Completed, 2));
        settle(&mut harness);
        let toast = named(harness.root_id(), "toast").expect("no toast");
        let close = named(toast, "Dismiss agent completion").expect("no close button");
        let at = close.get_visual_rect_no_clip().center();
        harness.click(at.x, at.y);
        settle(&mut harness);
        assert!(app.current_toast().is_none());
        assert_eq!(review.tab.get(), ItemTab::Code);
    }

    /// A run whose item is gone says so and goes nowhere.
    #[test]
    fn a_run_with_no_source_goes_nowhere() {
        let (mut harness, app, review, _) = window();
        app.items
            .update(|items| items.retain(|item| item.id != "other"));
        open(&mut harness);
        assert!(named(harness.root_id(), "Source unavailable").is_some());
        click(&mut harness, "agents-dropdown-run:a");
        assert!(
            review.agents_dropdown_open.get(),
            "the click went somewhere"
        );
        assert_eq!(app.open_item.get().as_deref(), Some("pr"));
    }

    /// Streaming steps on a running agent do not tear down and rebuild the
    /// rows of an open dropdown.
    #[test]
    fn streaming_progress_keeps_open_dropdown_rows_in_place() {
        let (mut harness, app, _review, _) = window();
        open(&mut harness);
        let row_c = named(harness.root_id(), "agents-dropdown-run:c").expect("run c");
        let row_a = named(harness.root_id(), "agents-dropdown-run:a").expect("run a");

        let mut updated = record("c", "pr", RunStatus::Running, 2);
        updated.last_event_sequence = 7;
        updated.latest_activity = Some("Reading src/main.rs".into());
        app.update_agent_run(&updated);
        harness.rebuild();

        assert_eq!(
            named(harness.root_id(), "agents-dropdown-run:c"),
            Some(row_c)
        );
        assert_eq!(
            named(harness.root_id(), "agents-dropdown-run:a"),
            Some(row_a)
        );
        assert!(named(row_c, "Reading src/main.rs").is_some());
    }

    #[test]
    fn long_prompts_and_locations_leave_the_clock_inside_the_row() {
        use crate::ui::agents::test_support::at;
        let (mut harness, app, review, _) = window();
        let mut run = record("long", "pr", RunStatus::Running, 10);
        run.original_request = format!("> A quoted answer\n\nWhy is {} missing?", "x".repeat(200));
        let mut note = thread("t-long", "question", 42);
        note.anchor.as_mut().unwrap().path = format!("src/{}/wal.rs", "a".repeat(180));
        review.set_comment_threads(std::sync::Arc::new(vec![note]));
        add(app, &[run]);
        open(&mut harness);
        app.agent_now.set(at("2026-09-19T10:11:25Z"));
        settle(&mut harness);
        let row = rect_id(&harness, "agents-dropdown-run:long");
        let bounds = row.get_visual_rect_no_clip();
        let clock = named(row, "agent time").unwrap().get_visual_rect_no_clip();
        let prompt = named(row, "Why is").unwrap().get_visual_rect_no_clip();
        let detail = named(row, "src/").unwrap().get_visual_rect_no_clip();
        assert!(named(row, "1m 25s").is_some());
        assert!(clock.width() > 0.0 && clock.x1 < bounds.x1);
        assert!(detail.width() > 0.0 && detail.x1 < clock.x0);
        assert!(prompt.x1 <= bounds.x1 && prompt.y1 <= detail.y0);
        assert_eq!(
            bounds.height(),
            rect(&harness, "agents-dropdown-run:d").height()
        );
    }

    #[test]
    fn a_short_window_keeps_the_switch_and_keyboard_selection_in_view() {
        let (mut harness, app, _, _) = window();
        let runs = (10..30)
            .map(|n| record(&format!("old-{n}"), "pr", RunStatus::Completed, n))
            .collect::<Vec<_>>();
        add(app, &runs);
        harness.set_size(1200.0, 420.0);
        settle(&mut harness);
        open(&mut harness);
        let bounds = rect(&harness, "agents-dropdown");
        let header = rect(&harness, "agents-this-item");
        assert!(bounds.y1 <= 420.0);
        for _ in 0..12 {
            harness.dispatch_event(key(Code::ArrowDown, Key::Named(NamedKey::ArrowDown)));
            settle(&mut harness);
        }
        assert_eq!(header, rect(&harness, "agents-this-item"));
        let selected = rect_id(&harness, "agents-dropdown-run:old-19");
        assert!(harness.is_focused(selected));
        let row = selected.get_visual_rect_no_clip();
        assert!(
            row.y0 >= header.y1 && row.y1 <= bounds.y1,
            "{row:?} outside {bounds:?}"
        );
        click(&mut harness, "agents-this-item");
        let first = rect(&harness, "agents-dropdown-run:c");
        assert!(first.y0 >= header.y1 && first.y1 <= bounds.y1);
    }

    /// The bar's button matches the switch pills in height, corner radius,
    /// and hover fill rather than drawing a circular halo.
    #[test]
    fn the_button_matches_the_bars_rounded_rectangle_pills() {
        use floem::peniko::Brush;
        use floem::style::{Background, BorderTopLeftRadius};
        use floem::unit::Length;

        let (mut harness, _app, _review) = crate::review::header::tests::pull_request_harness();
        let button_id = rect_id(&harness, "agents-button");
        let switch_id = rect_id(&harness, "Conversation pill");
        let button = rect(&harness, "agents-button");
        let switch = rect(&harness, "Conversation pill");

        assert_eq!(button.height(), switch.height());
        assert_eq!(button.width(), 30.0);
        assert_eq!(
            harness
                .get_computed_style(button_id)
                .get(BorderTopLeftRadius),
            harness
                .get_computed_style(switch_id)
                .get(BorderTopLeftRadius)
        );
        assert_eq!(
            harness
                .get_computed_style(button_id)
                .get(BorderTopLeftRadius),
            Length::Pt(9.0)
        );

        harness.pointer_move(button.center().x, button.center().y);
        settle(&mut harness);
        assert_eq!(
            harness.get_computed_style(button_id).get(Background),
            Some(Brush::Solid(theme::canvas_hover()))
        );

        harness.pointer_move(0.0, 0.0);
        settle(&mut harness);
        open(&mut harness);
        assert_eq!(
            harness.get_computed_style(button_id).get(Background),
            Some(Brush::Solid(theme::canvas_hover()))
        );
    }
}
