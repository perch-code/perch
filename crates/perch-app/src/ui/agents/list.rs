//! The Agents panel lists active work, unread results, and then history.
//! Within each section, the open item's runs come first. Reviews
//! get one row each, including while preparing or reconciling findings.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use floem::event::EventPropagation;
use floem::prelude::*;
use floem::reactive::{Memo, RwSignal, SignalGet, SignalTrack, SignalUpdate, SignalWith};
use floem::views::{dyn_container, Container, Decorators, Empty, Label, ScrollExt, Stack};

use crate::backend::Backend;
use crate::icons::SidebarIcon;
use crate::review::cards::{hover_action, tip_on_overflow, track_hover};
use crate::review::model::ReviewState;
use crate::review::{header, run_view, threads};
use crate::state::{AgentTarget, AppState};
use crate::ui::widgets::{clickable, on_press, sidebar_glyph};
use crate::ui::OpenIn;
use crate::{theme, timefmt};

use super::model::{
    active_groups_with_reviews, duration_label, elapsed_label, group_review_runs,
    history_runs_with_reviews, item_runs, seconds_between, with_every_review, AgentReviewRunGroup,
    AgentRunEntry, AgentRunPurpose, AgentRunStatus, AgentRunSummary,
};
use super::{close, detail, queue_position, reviews, run_actions};

/// Finished runs from other items. The open item also has pagination.
const RECENT_RUNS: usize = 15;
const ROW_HEIGHT: f64 = 48.0;

/// Go to a run where it is read: see `super::reveal`. A run on the item
/// open is brought into view in place; another item is opened first, and
/// the run brought into view once its discussion has landed.
pub(super) fn go_to_run(
    app: AppState,
    review: ReviewState,
    backend: &Backend,
    run: &AgentRunSummary,
    open_in: OpenIn,
) {
    if open_in == OpenIn::Here {
        close(review, false);
    }
    let Some(item_id) = run
        .item_id
        .clone()
        .filter(|item_id| run.source_available && app.item(item_id).is_some())
    else {
        app.complain("The source for this run is no longer available");
        return;
    };
    if open_in == OpenIn::NewWindow {
        return crate::windows::open_agent(
            app,
            crate::windows::AgentOpen::Owner {
                item_id,
                target: AgentTarget::Run(run.id.clone()),
            },
        );
    }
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
    app.begin_agent_run_navigation(item_id, AgentTarget::Run(run.id.clone()), navigation_id);
    app.begin_review(review, "Reading the discussion");
}

/// Compare runs on the fields a list row displays or acts on, ignoring
/// streaming progress (`latest_activity`, `last_event_sequence`, `steps`,
/// `response`, usage) so live output does not rebuild the whole list.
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

/// The open item's runs, active work elsewhere, and recent completions.
#[derive(Clone)]
struct Listing {
    starting: Vec<String>,
    this: Option<ThisItem>,
    working: Vec<AgentRunEntry>,
    finished: Vec<AgentRunEntry>,
}

impl PartialEq for Listing {
    fn eq(&self, other: &Self) -> bool {
        self.starting == other.starting
            && self.this == other.this
            && self.working.len() == other.working.len()
            && self
                .working
                .iter()
                .zip(&other.working)
                .all(|(a, b)| entry_eq(a, b))
            && self.finished.len() == other.finished.len()
            && self
                .finished
                .iter()
                .zip(&other.finished)
                .all(|(a, b)| entry_eq(a, b))
    }
}

fn listing(app: AppState, review: ReviewState, this_only: bool) -> Listing {
    let this_id = review
        .item
        .with(|item| item.as_ref().map(|item| item.id.clone()));
    // Launch precedes the first group record. Keep the panel in step
    // with the footer badge during that interval.
    let starting = app.review_launching.with(|launches| {
        let mut ids = launches
            .keys()
            .filter(|id| !this_only || this_id.as_ref().is_none_or(|here| here == *id))
            .cloned()
            .collect::<Vec<_>>();
        ids.sort();
        ids
    });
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
                starting,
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
        let active = active_groups_with_reviews(runs, None, &review_groups)
            .into_iter()
            .flat_map(|group| group.runs)
            .filter(elsewhere)
            .collect::<Vec<_>>();
        let active_reviews = review_groups
            .iter()
            .filter(|s| s.group.status.is_active() && Some(&s.group.item_id) != this_id.as_ref())
            .cloned()
            .collect::<Vec<_>>();
        let working =
            with_every_review(group_review_runs(&active, &review_groups), &active_reviews);
        // An unread result must stay reachable even if a newer page of
        // history has pushed it out, or no reviewer run was admitted.
        let finished = app.unread_agent_results.with(|unread| {
            let recent = history_runs_with_reviews(runs, &review_groups)
                .into_iter()
                .filter(elsewhere)
                .enumerate()
                .filter_map(|(i, run)| {
                    (i < RECENT_RUNS || unread.contains(&AgentTarget::Run(run.id.clone())))
                        .then_some(run)
                })
                .collect::<Vec<_>>();
            let unread_reviews = review_groups
                .iter()
                .filter(|s| {
                    Some(&s.group.item_id) != this_id.as_ref()
                        && unread.contains(&AgentTarget::Review(s.group.id.clone()))
                })
                .cloned()
                .collect::<Vec<_>>();
            with_every_review(group_review_runs(&recent, &review_groups), &unread_reviews)
        });
        Listing {
            starting,
            this,
            working,
            finished,
        }
    })
}

/// Keep a reference to another item short enough to read alongside the
/// agent and duration, even when the item's title is a whole sentence.
pub(super) fn item_label(app: AppState, item: &perch_core::Item) -> String {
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
    /// so a click that opens the list doesn't light a row it isn't on.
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

/// Keep the scope and position when returning from a review or a log.
#[derive(Clone, Copy)]
pub(super) struct Selection {
    pub this_only: RwSignal<bool>,
    pub row: RwSignal<Option<String>>,
}

pub(super) fn page(
    app: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    selection: Selection,
) -> impl IntoView {
    backend.load_agent_runs(RECENT_RUNS);
    let rows = Rows {
        ids: Rc::new(RefCell::new(Vec::new())),
        selected: selection.row,
        keyed: RwSignal::new(false),
    };
    let this_only = selection.this_only;
    let listing = Memo::new(move |_| {
        let current = this_only.get();
        (
            listing(app, review, current),
            current,
            app.unread_agent_results.get(),
        )
    });
    let build_rows = rows.clone();
    let body = dyn_container(
        move || listing.get(),
        move |(listing, current, unread)| {
            build_rows.ids.borrow_mut().clear();
            let rows = &build_rows;
            let this_empty = listing.this.as_ref().is_none_or(|this| {
                this.entries.is_empty() && this.page.is_none_or(|(more, _)| !more)
            });
            if this_empty
                && listing.starting.is_empty()
                && listing.working.is_empty()
                && listing.finished.is_empty()
            {
                let loading = listing
                    .this
                    .is_some_and(|this| this.page.is_some_and(|(_, loading)| loading));
                return empty_state(loading, current).into_any();
            }
            let mut sections = Vec::new();
            for item_id in listing.starting {
                let label = app.item(&item_id).map_or_else(
                    || "Starting review…".to_string(),
                    |item| format!("Starting review… · {}", item_label(app, &item)),
                );
                sections.push(
                    Stack::horizontal((
                        run_view::spinner(theme::running)
                            .style(|s| s.size(14.0, 14.0).flex_shrink(0.0_f32)),
                        Label::new(label).style(|s| {
                            s.font_size(theme::TEXT_META)
                                .color(theme::fg())
                                .min_width(0.0)
                                .text_ellipsis()
                        }),
                    ))
                    .debug_name("agents-list-starting")
                    .style(|s| {
                        s.height(ROW_HEIGHT)
                            .width_full()
                            .items_center()
                            .padding_horiz(17.0)
                            .gap(17.0)
                    })
                    .into_any(),
                );
            }
            let (id, page, (this_working, this_finished)) = match listing.this {
                Some(this) => (
                    Some(this.id),
                    this.page,
                    this.entries.into_iter().partition(is_working),
                ),
                None => (None, None, (Vec::new(), Vec::new())),
            };
            let entry = |entry, current, unread| match entry {
                AgentRunEntry::Run(run) => {
                    row(app, review, backend.clone(), rows, run, current, unread).into_any()
                }
                AgentRunEntry::ReviewGroup(group) => {
                    review_row(app, review, backend.clone(), rows, group, current, unread)
                        .into_any()
                }
            };
            let is_unread = |entry: &AgentRunEntry| match entry {
                AgentRunEntry::Run(r) => unread.contains(&AgentTarget::Run(r.id.clone())),
                AgentRunEntry::ReviewGroup(g) => {
                    unread.contains(&AgentTarget::Review(g.key.clone()))
                }
            };
            let (new_here, history): (Vec<_>, Vec<_>) =
                this_finished.into_iter().partition(is_unread);
            let (new_elsewhere, recent): (Vec<_>, Vec<_>) =
                listing.finished.into_iter().partition(is_unread);
            sections.extend(this_working.into_iter().map(|r| entry(r, true, false)));
            sections.extend(listing.working.into_iter().map(|r| entry(r, false, false)));
            sections.extend(new_here.into_iter().map(|r| entry(r, true, true)));
            sections.extend(new_elsewhere.into_iter().map(|r| entry(r, false, true)));
            sections.extend(history.into_iter().map(|r| entry(r, true, false)));
            if let (Some(id), Some((true, loading))) = (id, page) {
                sections.push(older(app, backend.clone(), rows, id, loading).into_any());
            }
            sections.extend(recent.into_iter().map(|r| entry(r, false, false)));
            Stack::vertical_from_iter(sections)
                .style(|s| {
                    s.flex_col()
                        .width_full()
                        .padding_horiz(6.0)
                        .padding_vert(4.0)
                        .gap(2.0)
                })
                .into_any()
        },
    )
    .style(|s| s.width_full().max_width_full());

    let panel = Stack::vertical((body
        .scroll()
        .scroll_to(move || {
            this_only.track();
            Some(floem::kurbo::Point::ZERO)
        })
        .style(move |s| {
            s.width_full()
                .flex_grow(1.0_f32)
                .flex_basis(0.0)
                .min_height(0.0)
                .scrollbar_width(crate::ui::menu::GUTTER)
        }),));
    // Start at the top when opening or changing scope. When a run ends
    // and the rows move, keep the keyboard on the same run. An empty
    // scope keeps focus on the panel so Left can switch back.
    let panel_id = panel.view_id();
    let previous = Cell::new(None);
    let keys = rows.clone();
    panel
        .on_event_cont(el::UpdatePhaseLayout, move |cx, _| {
            if !review.agents_visible() {
                return;
            }
            let scope = this_only.get_untracked();
            let ids = rows.ids.borrow();
            let first = ids.first().map_or(panel_id, |(_, id)| *id);
            let last = previous.replace(Some((scope, first)));
            if last == Some((scope, first)) {
                return;
            }
            if last.is_some_and(|(old, _)| old == scope)
                && !cx.window_state.is_focus_within(panel_id)
                && cx.window_state.is_focus_within(panel_id.root())
            {
                // A background update must not take focus from the document.
                return;
            }
            if last.is_none_or(|(old, _)| old == scope) {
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
        .style(|s| s.size_full().min_height(0.0).focusable().flex_col())
        .debug_name("agents-list")
}

/// Whether one of the open item's rows is working: its run, or any of a
/// review's reviewers.
fn is_working(entry: &AgentRunEntry) -> bool {
    match entry {
        AgentRunEntry::Run(run) => run.status.is_active(),
        AgentRunEntry::ReviewGroup(group) => reviews::group_status(group).is_active(),
    }
}

pub(crate) fn scope_switch(review: ReviewState, this_only: RwSignal<bool>) -> impl IntoView {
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
    Stack::horizontal((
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
    unread: bool,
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
        let unread = Empty::new()
            .debug_name("agent result unread")
            .style(move |s| {
                s.absolute()
                    .inset_right(-1.0)
                    .inset_top(-1.0)
                    .size(10.0, 10.0)
                    .border_radius(5.0)
                    .border(1.5)
                    .border_color(theme::canvas())
                    .background(theme::unread())
                    .apply_if(!self.unread, |s| s.hide())
            });
        Stack::new((icon, ring, unread)).style(move |s| {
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
    go: Rc<dyn Fn(OpenIn)>,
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
    .on_event_stop(el::Click, move |cx, _| {
        if available {
            click(OpenIn::for_click(cx))
        }
    })
    .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
        if available && key.code == Code::Enter {
            go(OpenIn::Here);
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
    unread: bool,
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
        name: format!("agents-list-run:{}", run.id),
        subject: run.subject(),
        mark: Mark {
            icon,
            status,
            waiting,
            unread,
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
        Rc::new(move |open_in| {
            if open_in == OpenIn::NewWindow {
                go_to_run(app, review, &backend, &go_run, OpenIn::NewWindow);
            } else if waiting.get_untracked() && go_run.thread_id.is_some() {
                go_to_run(app, review, &backend, &go_run, OpenIn::Here);
            } else {
                super::expand(
                    app,
                    review,
                    &backend,
                    &go_run.id,
                    !go_run.status.is_active(),
                );
            }
        }),
    )
}

/// A review opens its reviewers and findings on the same panel.
fn review_row(
    app: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    rows: &Rows,
    group: AgentReviewRunGroup,
    current: bool,
    unread: bool,
) -> impl IntoView {
    let status = reviews::group_status(&group);
    let subject = reviews::title(&group);
    let mut detail = reviews::status_label(&group);
    let item_id = group
        .summary
        .as_ref()
        .map(|s| s.group.item_id.clone())
        .or_else(|| group.runs.first()?.item_id.clone());
    let owner = item_id.as_deref().and_then(|id| app.item(id));
    if let Some(owner) = owner.as_ref().filter(|_| !current) {
        detail.push_str(&format!(" · {}", item_label(app, owner)));
    }
    let ids = group.runs.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
    let waiting = Memo::new(move |_| {
        status.is_active()
            && review
                .approvals
                .with(|pending| pending.iter().any(|p| ids.contains(&p.run_id)))
    });
    let summary = group.summary.as_ref();
    let row = Row {
        name: format!("agents-list-review:{}", group.key),
        subject,
        mark: Mark {
            icon: SidebarIcon::TaskList,
            status,
            waiting,
            unread,
            incomplete: status == AgentRunStatus::Completed
                && summary.is_some_and(reviews::has_incomplete_ingestion),
        },
        when: summary
            .and_then(|s| s.group.ended_at)
            .or_else(|| group.ran_at()),
        available: current || owner.is_some(),
    };
    let go_backend = backend.clone();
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
    let go: Rc<dyn Fn(OpenIn)> = Rc::new(move |open_in| {
        if open_in == OpenIn::NewWindow {
            if let Some(id) = &item_id {
                crate::windows::open_agent(
                    app,
                    crate::windows::AgentOpen::Owner {
                        item_id: id.clone(),
                        target: AgentTarget::Review(key.clone()),
                    },
                );
            }
        } else if current {
            super::open_review(review, key.clone());
        } else if let Some(id) = &item_id {
            close(review, false);
            let navigation_id = go_backend.view_agent_owner(id);
            app.begin_agent_run_navigation(
                id.clone(),
                AgentTarget::Review(key.clone()),
                navigation_id,
            );
            app.begin_review(review, "Reading the discussion");
        }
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
    rows.add("agents-list-older".into(), view)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::review::model::AgentPanel;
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
        crate::ui::tests::key(code, name, Modifiers::empty())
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
    /// on the reader. The panel lists active runs,
    /// the open pull request's first, then what finished, the pull
    /// request's first and a review's reviewers as one row for the
    /// review. A working run's row turns a spinner.
    #[test]
    fn the_panel_lists_working_runs_first_and_this_items_before_the_others() {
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
        assert!(review.agents_open());
        let list = rect(&harness, "agents-list");
        let document = rect(&harness, "pane-body");
        assert_eq!(list.x1, document.x1);
        assert!(list.y0 >= document.y1);
        for text in [
            "\"Agents\"",
            "other-branch · Running",
            "Claude · 0s · other-branch",
            "Waiting on you",
        ] {
            assert!(
                named(harness.root_id(), text).is_some(),
                "the list has no {text}"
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
                "the list still has {text}"
            );
        }
        for (row, spins) in [
            ("agents-list-run:a", true),
            ("agents-list-run:c", true),
            ("agents-list-run:d", false),
            ("agents-list-run:e", false),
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
            "agents-list-run:c",
            "agents-list-run:a",
            "agents-list-review:group-3",
            "agents-list-run:d",
            "agents-list-run:e",
        ];
        for pair in this.windows(2) {
            assert!(
                y(&harness, pair[0]) < y(&harness, pair[1]),
                "{} is not over {}",
                pair[0],
                pair[1]
            );
        }
        assert!(named(harness.root_id(), "agents-list-run:claude-run").is_none());
        assert!(named(harness.root_id(), "Review #3 · Claude").is_some());
        assert!(named(harness.root_id(), "\"No findings\"").is_some());
        // The pull request's run is not listed again with the others'.
        let mut rows = Vec::new();
        fn all(id: floem::ViewId, rows: &mut Vec<String>) {
            if id.debug_name().contains("agents-list-run:d") {
                rows.push(id.debug_name().to_string());
            }
            for child in id.children() {
                all(child, rows);
            }
        }
        all(rect_id(&harness, "agents-list"), &mut rows);
        assert_eq!(rows.len(), 1, "the pull request's run is listed twice");
        assert!(named(harness.root_id(), "Claude · 0s · slatedb/slatedb #812").is_none());
    }

    fn rect_id(harness: &HeadlessHarness, name: &str) -> floem::ViewId {
        named(harness.root_id(), name).unwrap()
    }

    #[test]
    fn with_nothing_open_the_list_shows_all_items_without_a_scope_switch() {
        let (mut harness, _app, review, _) = window();
        click(&mut harness, "close button");
        assert!(review.item.get().is_none());
        open(&mut harness);
        assert!(!shown(&harness, "agents-this-item"));
        assert!(!shown(&harness, "agents-all-items"));
        for text in ["\"Agents\"", "Claude · 0s · slatedb/slatedb #812"] {
            assert!(
                named(harness.root_id(), text).is_some(),
                "the list has no {text}"
            );
        }
        for text in ["\"THIS PULL REQUEST\"", "\"ACTIVE\"", "\"RECENT\""] {
            assert!(
                named(harness.root_id(), text).is_none(),
                "the list still has {text}"
            );
        }
        let rows = ["c", "a", "d", "e"].map(|run| format!("agents-list-run:{run}"));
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
        for name in ["agents-list-run:a", "agents-list-run:e"] {
            assert!(!shown(&harness, name));
        }
        assert!(shown(&harness, "agents-list-review:group-2"));
        assert!(harness.is_focused(rect_id(&harness, "agents-list-run:c")));
        harness.dispatch_event(key(Code::ArrowDown, Key::Named(NamedKey::ArrowDown)));
        settle(&mut harness);
        assert!(harness.is_focused(rect_id(&harness, "agents-list-run:d")));
        harness.dispatch_event(key(Code::ArrowLeft, Key::Named(NamedKey::ArrowLeft)));
        settle(&mut harness);
        assert!(shown(&harness, "agents-list-run:a"));
        assert!(shown(&harness, "agents-list-run:e"));
        assert!(harness.is_focused(rect_id(&harness, "agents-list-run:c")));
        harness.dispatch_event(key(Code::ArrowRight, Key::Named(NamedKey::ArrowRight)));
        settle(&mut harness);
        assert!(!shown(&harness, "agents-list-run:a"));
        harness.dispatch_event(key(Code::Escape, Key::Named(NamedKey::Escape)));
        settle(&mut harness);
        assert!(!review.agents_open());
        open(&mut harness);
        assert!(shown(&harness, "agents-list-run:a"));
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
        assert!(harness.is_focused(rect_id(&harness, "agents-list-run:a")));
    }

    #[test]
    fn a_run_finishing_does_not_move_the_keyboard_to_another_run() {
        let (mut harness, app, _, _) = window();
        open(&mut harness);
        harness.dispatch_event(key(Code::ArrowDown, Key::Named(NamedKey::ArrowDown)));
        settle(&mut harness);
        assert!(harness.is_focused(rect_id(&harness, "agents-list-run:a")));
        app.update_agent_run(&record("c", "pr", RunStatus::Completed, 2));
        settle(&mut harness);
        assert!(harness.is_focused(rect_id(&harness, "agents-list-run:a")));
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
        press(&mut harness, "agents-list-run:c", "agent-run stop");
        assert!(
            sent(&mut commands)
                .iter()
                .any(|c| matches!(c, Command::CancelRun { run_id } if run_id == "c")),
            "Stop did not cancel the run"
        );
        press(&mut harness, "agents-list-run:f", "agent-run retry");
        assert!(
            sent(&mut commands)
                .iter()
                .any(|c| matches!(c, Command::RetryRun { run_id } if run_id == "f")),
            "Retry did not run it again"
        );
        press(
            &mut harness,
            "agents-list-review:group-3",
            "agent-review retry",
        );
        assert!(
            sent(&mut commands).iter().any(|c| matches!(
                c,
                Command::RetryReviewAttempt { attempt_id } if attempt_id == "attempt-claude"
            )),
            "Retry did not run the review's reviewer again"
        );
        assert!(_review.agents_open(), "an action went to the run");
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
        click(&mut harness, "agents-list-run:q");
        settle(&mut harness);
        assert!(review.agents_open());
        assert_eq!(review.agent_output().as_deref(), Some("q"));
        assert!(shown(&harness, "agent-output-panel"));
        assert_eq!(review.focus_card.get(), None);
        let popover = review.review_open.get();

        harness.dispatch_event(key(Code::Escape, Key::Named(NamedKey::Escape)));
        settle(&mut harness);
        assert_eq!(review.agent_output(), None);
        assert!(!shown(&harness, "agent-output-panel"));
        assert_eq!(review.review_open.get(), popover, "Escape reached under it");

        // Inspecting a log alone should leave the New work form in place.
        review.leave_for_new_work();
        app.new_work.open.set(true);
        settle(&mut harness);
        open(&mut harness);
        click(&mut harness, "agents-list-run:q");
        settle(&mut harness);
        assert!(app.new_work.open.get());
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
        click(&mut harness, "agents-list-run:d");
        assert_eq!(review.tab.get(), ItemTab::Code);
        assert!(shown(&harness, "agent log filter"));
        click(&mut harness, "agent open thread");
        assert!(!review.agents_open());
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

    #[test]
    fn a_review_on_another_item_opens_before_its_reviewers_start() {
        let (mut harness, app, review, _) = window();
        let mut group = review_summary(3, &[]);
        group.group.item_id = "other".into();
        group.group.status = perch_core::ReviewGroupStatus::Preparing;
        app.update_review_group("other".into(), group);
        open(&mut harness);
        assert!(shown(&harness, "Preparing review… · other-branch"));
        click(&mut harness, "agents-this-item");
        assert!(!shown(&harness, "agents-list-review:group-3"));
        click(&mut harness, "agents-all-items");
        click(&mut harness, "agents-list-review:group-3");
        let pending = app.pending_agent_navigation.get().unwrap();
        assert_eq!(pending.item_id, "other");
        assert_eq!(pending.reveal, Some(AgentTarget::Review("group-3".into())));
        assert!(!review.agents_open());
    }

    /// The same review opens from history or a reviewer's completion notice.
    #[test]
    fn a_review_opens_in_the_agents_panel() {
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
        click(&mut harness, "agents-list-review:group-2");
        assert!(review.agents_open());
        assert!(!review.review_open.get());
        assert_eq!(
            review.agent_panel.get(),
            AgentPanel::Review("group-2".into())
        );
        assert!(shown(&harness, "agent-review-body"));
        click(&mut harness, "agents back");
        assert!(shown(&harness, "agents-list-review:group-2"));
        review.pending_run_reveal.set(Some("claude-run".into()));
        settle(&mut harness);
        assert!(!review.review_open.get());
        assert_eq!(
            review.agent_panel.get(),
            AgentPanel::Review("group-3".into())
        );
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

        // Opening the covered item’s thread leaves one step back to New work.
        crate::ui::new_work::open(app, &Backend::detached());
        settle(&mut harness);
        assert!(app.new_work.open.get());
        open(&mut harness);
        click(&mut harness, "agents-list-run:d");
        click(&mut harness, "agent open thread");
        assert!(!app.new_work.open.get(), "new work stayed over the thread");
        assert_eq!(review.tab.get(), ItemTab::Conversation);
        assert_eq!(review.focus_card.get(), Some(CardId::Thread("t-d".into())));
        assert_eq!(
            review.travel(true).map(|p| p.spot),
            Some(Spot::NewWork),
            "Back did not return straight to new work"
        );

        // Review row on the covered item: shuts new work and opens the
        // review details with new work one step back.
        review.travel_to_new_work(|| crate::ui::new_work::open(app, &Backend::detached()));
        settle(&mut harness);
        assert!(app.new_work.open.get());
        open(&mut harness);
        click(&mut harness, "agents-list-review:group-2");
        settle(&mut harness);
        assert!(!app.new_work.open.get(), "new work stayed over the review");
        assert!(review.agents_open());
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
        click(&mut harness, "agents-list-older");
        assert!(app.item_runs.with(|pages| pages["pr"].loading));
        assert!(named(harness.root_id(), "\"Loading…\"").is_some());
    }

    /// The keyboard is on the first row as the list opens; the arrows
    /// move it and Enter goes to the run.
    #[test]
    fn the_arrows_move_through_the_runs_and_enter_goes_to_one() {
        let (mut harness, _app, review, _) = window();
        open(&mut harness);
        let row = |id: &str| named(harness.root_id(), &format!("agents-list-run:{id}")).unwrap();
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
        assert_eq!(review.agent_output().as_deref(), Some("a"));
        assert!(shown(&harness, "agent activity"));
        click(&mut harness, "agents back");
        assert!(harness.is_focused(rect_id(&harness, "agents-list-run:a")));
    }

    #[test]
    fn review_can_be_drafted_with_the_agents_panel_open() {
        let (mut harness, _app, review, _) = window();
        open(&mut harness);
        click(&mut harness, "review-control");
        assert!(review.review_open.get());
        assert!(review.agents_open());
        assert!(shown(&harness, "submit-review"));
        assert!(shown(&harness, "agents-list"));
        click(&mut harness, "close Agents tab");
        assert!(!review.agents_open());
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
        assert!(!shown(&harness, "agents unread"));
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
        assert!(shown(&harness, "agents unread"));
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
        click(&mut harness, "agents-list-run:a");
        assert!(review.agents_open(), "the click went somewhere");
        assert_eq!(app.open_item.get().as_deref(), Some("pr"));
    }

    /// Streaming steps on a running agent do not tear down and rebuild the
    /// rows of an open list.
    #[test]
    fn streaming_progress_keeps_open_list_rows_in_place() {
        let (mut harness, app, _review, _) = window();
        open(&mut harness);
        let row_c = named(harness.root_id(), "agents-list-run:c").expect("run c");
        let row_a = named(harness.root_id(), "agents-list-run:a").expect("run a");

        let mut updated = record("c", "pr", RunStatus::Running, 2);
        updated.last_event_sequence = 7;
        updated.latest_activity = Some("Reading src/main.rs".into());
        app.update_agent_run(&updated);
        harness.rebuild();

        assert_eq!(named(harness.root_id(), "agents-list-run:c"), Some(row_c));
        assert_eq!(named(harness.root_id(), "agents-list-run:a"), Some(row_a));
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
        let row = rect_id(&harness, "agents-list-run:long");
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
            rect(&harness, "agents-list-run:d").height()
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
        let bounds = rect(&harness, "agents-list");
        let header = rect(&harness, "agents-this-item");
        assert!(bounds.y1 <= 420.0);
        for _ in 0..12 {
            harness.dispatch_event(key(Code::ArrowDown, Key::Named(NamedKey::ArrowDown)));
            settle(&mut harness);
        }
        assert_eq!(header, rect(&harness, "agents-this-item"));
        let selected = rect_id(&harness, "agents-list-run:old-19");
        assert!(harness.is_focused(selected));
        let row = selected.get_visual_rect_no_clip();
        assert!(
            row.y0 >= header.y1 && row.y1 <= bounds.y1,
            "{row:?} outside {bounds:?}"
        );
        click(&mut harness, "agents-this-item");
        let first = rect(&harness, "agents-list-run:c");
        assert!(first.y0 >= header.y1 && first.y1 <= bounds.y1);
    }

    #[test]
    fn a_visible_answer_in_the_discussion_counts_as_read() {
        let (mut h, app, review) = crate::review::header::tests::pull_request_harness();
        review.show_tab(ItemTab::Code);
        add(app, &[record("question", "pr", RunStatus::Running, 1)]);
        let finished = record("question", "pr", RunStatus::Completed, 1);
        add(app, std::slice::from_ref(&finished));
        let mut discussion = thread("t-question", "Why is this locked?", 4);
        let mut answer = discussion.messages[0].clone();
        answer.id = "answer".into();
        answer.author = perch_core::Author::Agent {
            backend: "claude-code".into(),
            model: "sonnet".into(),
        };
        answer.body = "The lock guards the checkpoint.".into();
        answer.run = Some(Box::new(finished));
        discussion.messages.push(answer);
        review.set_comment_threads(std::sync::Arc::new(vec![discussion]));
        settle(&mut h);
        assert!(!shown(&h, "The lock guards the checkpoint"));
        assert!(shown(&h, "agents unread"));
        super::super::show_thread(review, "t-question");
        settle(&mut h);
        assert_eq!(review.tab.get(), ItemTab::Conversation);
        assert!(shown(&h, "The lock guards the checkpoint"));
        assert!(!shown(&h, "agents unread"));
    }

    #[test]
    fn unseen_results_stay_ahead_of_history_until_each_one_is_opened() {
        let (mut h, app, _, _) = recording_window();
        add(app, &[record("old", "pr", RunStatus::Completed, 12)]);
        settle(&mut h);
        assert!(!shown(&h, "agents unread"));
        for status in [RunStatus::Running, RunStatus::Completed] {
            add(
                app,
                &[
                    record("first", "pr", status, 3),
                    record("second", "pr", status, 4),
                ],
            );
            settle(&mut h);
        }
        assert!(shown(&h, "agents unread"));
        open(&mut h);
        assert!(y(&h, "agents-list-run:first") < y(&h, "agents-list-run:old"));
        for id in ["first", "second"] {
            let row = rect_id(&h, &format!("agents-list-run:{id}"));
            let dot = named(row, "agent result unread").unwrap();
            assert!(dot.get_visual_rect_no_clip().height() > 0.0);
        }
        click(&mut h, "agents-list-run:first");
        assert!(shown(&h, "agents unread"));
        click(&mut h, "agents back");
        click(&mut h, "agents-list-run:second");
        assert!(!shown(&h, "agents unread"));
        click(&mut h, "close Agents tab");
        // A duplicate history page must not resurrect the dot.
        add(app, &[record("first", "pr", RunStatus::Completed, 3)]);
        settle(&mut h);
        assert!(!shown(&h, "agents unread"));
    }

    #[test]
    fn an_unread_result_elsewhere_survives_paging_until_its_item_is_removed() {
        let (mut h, app, review, _) = window();
        add(app, &[record("a", "other", RunStatus::Completed, 1)]);
        let newer = (6..26)
            .map(|minute| {
                record(
                    &format!("old-{minute}"),
                    "other",
                    RunStatus::Completed,
                    minute,
                )
            })
            .collect::<Vec<_>>();
        add(app, &newer);
        settle(&mut h);
        open(&mut h);
        assert!(shown(&h, "agents unread"));
        assert!(y(&h, "agents-list-run:a") < y(&h, "agents-list-run:d"));
        let pr = (*review.item.get().unwrap()).clone();
        app.apply_with_review(crate::backend::Event::Items(vec![pr]), review);
        settle(&mut h);
        assert!(!shown(&h, "agents unread"));
        assert!(!shown(&h, "agents-list-run:a"));
    }

    #[test]
    fn approvals_take_precedence_and_a_result_open_on_completion_is_read() {
        let (mut h, app, review, _) = recording_window();
        add(
            app,
            &[
                record("wait", "pr", RunStatus::Running, 1),
                record("new", "pr", RunStatus::Running, 2),
            ],
        );
        add(app, &[record("new", "pr", RunStatus::Failed, 2)]);
        review.approvals.set(vec![crate::backend::ApprovalView {
            run_id: "wait".into(),
            id: "1".into(),
            item_id: "pr".into(),
            thread_id: "t-wait".into(),
            title: "Run tests".into(),
            command: None,
            detail: None,
            always: String::new(),
        }]);
        settle(&mut h);
        assert!(shown(&h, "agents waiting"));
        assert!(!shown(&h, "agents unread"));
        review.approvals.set(Vec::new());
        settle(&mut h);
        assert!(!shown(&h, "agents waiting"));
        assert!(shown(&h, "agents unread"));
        open(&mut h);
        click(&mut h, "agents-list-run:new");
        assert!(!shown(&h, "agents unread"));
        click(&mut h, "agents back");
        click(&mut h, "agents-list-run:wait");
        add(app, &[record("wait", "pr", RunStatus::Completed, 1)]);
        settle(&mut h);
        assert!(shown(&h, "agent-output-panel"));
        assert!(!shown(&h, "agents unread"));
    }

    #[test]
    fn idle_history_opens_from_the_footer_without_reserving_document_space() {
        use floem::peniko::Brush;
        use floem::style::Background;

        let (mut harness, app, review, _) = recording_window();
        let button = rect_id(&harness, "agents-button");
        let bounds = rect(&harness, "agents-button");
        let footer = rect(&harness, "drawer footer");
        let doc = rect(&harness, "pane-body");
        assert!(footer.contains(bounds.center()));
        assert_eq!(bounds.size(), rect(&harness, "settings-button").size());
        assert_eq!(doc.y1, footer.y1);
        add(app, &[record("done", "pr", RunStatus::Running, 4)]);
        settle(&mut harness);
        assert_eq!(rect(&harness, "pane-body"), doc);
        assert!(shown(&harness, "agents count"));
        add(app, &[record("done", "pr", RunStatus::Completed, 4)]);
        settle(&mut harness);
        assert_eq!(rect(&harness, "pane-body"), doc);
        assert!(!shown(&harness, "bottom drawer"));
        assert!(shown(&harness, "agents unread"));
        assert!(!shown(&harness, "agents count"));

        harness.pointer_move(bounds.center().x, bounds.center().y);
        settle(&mut harness);
        assert_eq!(
            harness.get_computed_style(button).get(Background),
            Some(Brush::Solid(theme::nav_hover()))
        );

        open(&mut harness);
        harness.pointer_move(0.0, 0.0);
        settle(&mut harness);
        assert_eq!(
            harness.get_computed_style(button).get(Background),
            Some(Brush::Solid(theme::nav_selected()))
        );
        assert!(shown(&harness, "agents-list-run:done"));
        assert!(shown(&harness, "agents unread"));
        assert!(rect(&harness, "pane-body").y1 < doc.y1);
        click(&mut harness, "agents-list-run:done");
        assert_eq!(review.agent_output().as_deref(), Some("done"));
        assert!(!shown(&harness, "agents unread"));
        click(&mut harness, "agents-button");
        assert!(!review.agents_open());
        assert!(harness.is_focused(button));
        assert_eq!(rect(&harness, "pane-body"), doc);
    }
}
