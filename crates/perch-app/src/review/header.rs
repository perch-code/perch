//! The item title opens its details on either tab. The right drawer belongs to Code.

use std::rc::Rc;

use floem::prelude::*;
use floem::reactive::{SignalGet, SignalUpdate, SignalWith};
use floem::views::{dyn_container, Container, Decorators, Empty, Label, ScrollExt, Stack};

use crate::backend::Backend;
use crate::icons::{self, SidebarIcon};
use crate::keymap::Action;
use crate::review::cards::tip_with;
use crate::review::model::{Phase, ReviewState};
use crate::review::summary::subject_state;
use crate::state::AppState;
use crate::theme;
use crate::ui::items::web_url;
use crate::ui::titlebar::title_bar;
use crate::ui::widgets::{
    icon_button, shortcut_overhang, shortcut_width, sidebar_glyph, without_shortcuts, ShortcutHint,
};

/// The bar, the same for every kind of item: a pull request, an issue, or
/// a worktree of the reader's own.
pub fn header(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    // The bar is the window's title bar, so a press on anything in it that
    // is not a control drags the window. Its three parts let the pointer
    // through, and each control in them takes it back.
    let key_widths = floem::reactive::Memo::new(move |_| {
        let tabs = shortcut_width(Action::ShowConversation) + shortcut_width(Action::ShowCode);
        let arrows =
            shortcut_overhang(Action::HistoryBack) + shortcut_overhang(Action::HistoryForward);
        (tabs, arrows, shortcut_overhang(Action::ToggleSidebar))
    });
    let spare = move || app.window_width.get() - app.sidebar_shown_width() - theme::MAIN_MIN_WIDTH;
    title_bar(
        Stack::horizontal((
            leading(app, state, backend.clone()).style(move |s| {
                let (tabs, arrows, toggle) = key_widths.get();
                let lane = if app.sidebar_present() { 0.0 } else { toggle };
                let available = spare();
                let tab_space = if available >= tabs { tabs } else { 0.0 };
                s.apply_if(available - tab_space < arrows + lane, without_shortcuts)
            }),
            crate::review::switch::switch(state).style(move |s| {
                s.apply_if(spare() < key_widths.get().0, |s| {
                    s.class(ShortcutHint, |s| s.hide())
                })
            }),
            trailing(app, state, backend),
        ))
        .debug_name("item bar"),
    )
    // Floem bounds z-index to sibling stacking contexts. Review and the
    // Agents dropdown open from this bar, so the bar sits above the item.
    .style(move |s| {
        bar_style(s)
            .z_index(2)
            .apply_if(compact(app), |s| s.gap(4.0))
    })
}

/// At minimum width leave room for the native reference and both actions
/// even with a merge method picker and the history arrows visible.
fn compact(app: AppState) -> bool {
    app.window_width.get() - app.sidebar_shown_width() < theme::MAIN_MIN_WIDTH + 120.0
}

pub(crate) fn bar_style(s: floem::style::Style) -> floem::style::Style {
    // The bottom border comes out of the bar's height, so a pixel of
    // padding at the top balances it: the bar's contents then centre on
    // the same line as the drawer's strip, which has no border, and the
    // drawer control stays put when the drawer shuts.
    s.height(theme::REVIEW_HEADER_HEIGHT)
        .width_full()
        .flex_shrink(0.0_f32)
        .items_center()
        .padding_top(1.0)
        .padding_horiz(theme::REVIEW_HEADER_PADDING)
        .gap(12.0)
        .background(theme::canvas())
        .border_bottom(1.0)
        .border_color(theme::border_muted())
}

/// Either side of the switch. Both let the pointer through, so a press
/// between the controls drags the window. While the switch shows, the two
/// take the bar's room in equal shares, so it sits at the bar's centre
/// whatever is on either side of it; the title on the left gives way
/// first, since the controls on the right hold their size. Without it,
/// the title takes the room the controls leave.
fn side(s: floem::style::Style) -> floem::style::Style {
    s.items_center().pointer_events_none()
}

/// What is open: the lights and the drawer control while the drawer is
/// shut, Back and Forward, then the item's state as a glyph, and its
/// title.
fn leading(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    Stack::horizontal((
        crate::ui::sidebar::pane_lights_lane(app),
        crate::ui::history::buttons(app, state, backend.clone()),
        item_title(app, state, backend),
    ))
    .style(move |s| {
        side(s)
            .flex_grow(1.0_f32)
            .flex_basis(0.0)
            .min_width(0.0)
            .gap(if compact(app) { 4.0 } else { 8.0 })
    })
}

pub(crate) fn close_details(state: ReviewState, restore_focus: bool) {
    if !state.details_open.get_untracked() {
        return;
    }
    crate::ui::menu::close();
    state.details_open.set(false);
    if restore_focus {
        if let Some(id) = state.details_opener.get_untracked() {
            id.request_focus();
        }
    }
    state.details_opener.set(None);
}

/// The repository gives way before the number. A local worktree keeps its
/// own title. The full title stays in the tooltip.
fn item_title(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let name = Label::derived(move || {
        if subject_reference(state).is_some() {
            state
                .item
                .with(|item| {
                    item.as_ref()
                        .map(|i| i.subject_repo().display_name().to_owned())
                })
                .unwrap_or_default()
        } else {
            title(state)
        }
    })
    .debug_name("item title")
    .style(move |s| {
        s.font_size(theme::TEXT_META)
            .font_weight(theme::weight_emphasis())
            .color(theme::fg())
            .text_ellipsis()
            .min_width(0.0)
            .selectable(false)
            .apply_if(
                compact(app) && state.has_files() && subject_reference(state).is_some(),
                |s| s.hide(),
            )
    });
    let reference = Label::derived(move || subject_reference(state).unwrap_or_default())
        .debug_name("item reference")
        .style(move |s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg_muted())
                .flex_shrink(0.0_f32)
                .selectable(false)
                .apply_if(subject_reference(state).is_none(), |s| s.hide())
        });
    let button = Container::new(
        Stack::horizontal((
            state_glyph(state),
            name,
            reference,
            sidebar_glyph(SidebarIcon::ChevronDown, theme::fg_subtle)
                .style(|s| s.size(10.0, 10.0).flex_shrink(0.0_f32)),
        ))
        .style(move |s| {
            s.items_center()
                .gap(if compact(app) { 3.0 } else { 5.0 })
                .min_width(0.0)
                .pointer_events_none()
        }),
    );
    let id = button.view_id();
    let toggle = move || {
        if state.details_open.get_untracked() {
            close_details(state, true);
        } else if state.item.with_untracked(Option::is_some) {
            crate::ui::agents::dropdown::close(state, false);
            crate::review::review_menu::close(state, false);
            crate::ui::usage::close(state, false);
            crate::ui::feedback::close(state, false);
            state.details_opener.set(Some(id));
            state.details_open.set(true);
        }
    };
    let button =
        crate::ui::widgets::on_press(button.debug_name("details-button"), toggle).style(move |s| {
            s.height(30.0)
                .min_width(0.0)
                .padding_horiz(if compact(app) { 3.0 } else { 6.0 })
                .items_center()
                .border_radius(7.0)
                .hover(|s| s.background(theme::canvas_hover()))
                .apply_if(state.details_open.get(), |s| {
                    s.background(theme::badge_bg())
                })
        });
    let stack = Stack::new((
        tip_with(button, move || title_tip(state))
            .debug_name("title tip")
            .style(|s| s.min_width(0.0)),
        dyn_container(
            move || state.details_open.get(),
            move |open| {
                if !open {
                    return Empty::new().into_any();
                }
                let contents = crate::review::summary::details(app, state, backend.clone())
                    .scroll()
                    .style(move |s| {
                        s.width_full().max_height(
                            (app.window_height.get() - theme::REVIEW_HEADER_HEIGHT - 12.0)
                                .clamp(100.0, 560.0),
                        )
                    });
                Container::new(contents)
                    .debug_name("details-popover")
                    .style(|s| crate::ui::menu::panel_surface(s).width(364.0).flex_col())
                    .into_any()
            },
        )
        .style(|s| s.absolute().inset_top(34.0).inset_left(0.0).z_index(100)),
    ));
    let anchor = stack.view_id();
    floem::reactive::Effect::new(move |_| {
        if state.details_open.get() {
            state.details_anchor.set(Some(anchor))
        }
    });
    stack.style(|s| {
        s.min_width(0.0)
            .position(floem::style::Position::Relative)
            .pointer_events_auto()
    })
}

/// The pull request's or the issue's title. A worktree of the reader's own
/// has no title but its name.
fn title(state: ReviewState) -> String {
    state
        .pull_request
        .with(|p| p.as_ref().map(|p| p.title.clone()))
        .or_else(|| state.issue.with(|i| i.as_ref().map(|i| i.title.clone())))
        .or_else(|| {
            state
                .item
                .with(|i| i.as_ref().map(|i| i.title().to_string()))
        })
        .unwrap_or_default()
}

/// The pull request's or the issue's native reference (`#812`, `!812`), or
/// `None` for a worktree of the reader's own.
pub(crate) fn subject_reference(state: ReviewState) -> Option<String> {
    let (kind, number) = state
        .pull_request
        .with(|p| {
            p.as_ref()
                .map(|p| (perch_core::ItemKind::PullRequest, p.number))
        })
        .or_else(|| {
            state
                .issue
                .with(|i| i.as_ref().map(|i| (perch_core::ItemKind::Issue, i.number)))
        })
        .or_else(|| {
            state.item.with(|i| {
                i.as_ref()
                    .and_then(|i| i.subject.as_ref())
                    .map(|s| (s.kind(), s.number()))
            })
        })?;
    Some(kind.reference(state.forge_kind(), number))
}

/// What the bar's title shows on hover: the pull request's or issue's
/// reference and full title, or the full title alone for a local branch.
fn title_tip(state: ReviewState) -> String {
    let text = title(state);
    match subject_reference(state) {
        Some(reference) if text.is_empty() => reference,
        Some(reference) => format!("{reference} \u{b7} {text}"),
        None => text,
    }
}

/// The item's state as the sidebar's rows draw it: the pull request or
/// issue glyph in the state's colour. A branch has no state, and keeps its
/// own glyph.
fn state_glyph(state: ReviewState) -> impl IntoView {
    let subject = floem::reactive::Memo::new(move |_| subject_state(state));
    dyn_container(
        move || subject.get(),
        move |s| match s {
            Some(state) => {
                crate::ui::widgets::state_glyph(state, move || icons::state_color(state))
                    .style(|s| s.size(16.0, 16.0))
                    .into_any()
            }
            None => sidebar_glyph(SidebarIcon::Branch, theme::fg_muted)
                .style(|s| s.size(16.0, 16.0))
                .into_any(),
        },
    )
    .style(|s| s.flex_shrink(0.0_f32))
}

/// The global agent list, Merge, Review and Close stay on the right.
/// Bug reports and plan usage are the app's, and sit in the drawer's
/// footer.
fn trailing(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    Stack::horizontal((
        crate::ui::agents::dropdown::button(app, state, backend.clone()),
        crate::review::merge_button::control(app, state, backend.clone()),
        review_control(app, state, backend.clone()),
        close_button(app, state, backend),
    ))
    .style(move |s| {
        side(s)
            .flex_shrink(0.0_f32)
            .gap(if compact(app) { 4.0 } else { 8.0 })
            .justify_end()
            .apply_if(state.has_files(), |s| s.flex_grow(1.0_f32).flex_basis(0.0))
    })
}

/// The open item's page on github.com, as the details open and copy it.
/// None for a worktree of the reader's own.
pub(crate) fn page(app: AppState, state: ReviewState) -> Option<String> {
    state
        .item
        .with_untracked(|item| item.as_deref().and_then(|i| web_url(app, i)))
}

/// The name Copy Branch Name copies: the pull request's head, or the
/// checkout's branch.
fn branch_name(item: &perch_core::Item) -> Option<String> {
    item.pull_request()
        .map(|pull| pull.head_ref.clone())
        .or_else(|| item.checkout.as_ref().map(|c| c.branch.clone()))
        .filter(|branch| !branch.is_empty())
}

/// The open item's branch, as the details' Branch row copies it.
pub(crate) fn open_branch_name(state: ReviewState) -> Option<String> {
    state
        .item
        .with_untracked(|item| item.as_deref().and_then(branch_name))
}

/// Start work on the open item, as the details' Worktree row does. False
/// where the row has no Start Work.
pub(crate) fn start_work(app: AppState, state: ReviewState) -> bool {
    let Some(id) = state.item.with_untracked(|item| {
        item.as_deref()
            .filter(|item| crate::review::start_work::can_start_work(item))
            .map(|item| item.id.clone())
    }) else {
        return false;
    };
    crate::review::start_work::ask(app, crate::review::start_work::Pending::Item(id));
    true
}

/// Whether the bar shows Review: for anything with files, not an issue.
pub(crate) fn offers_review(state: ReviewState) -> bool {
    state.item.with_untracked(Option::is_some) && state.phase.get_untracked() != Phase::Issue
}

/// Review for anything with files: a pull request, or a worktree of the
/// reader's own. An issue has none until work starts on it.
fn review_control(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let is_issue = move || state.phase.get() == Phase::Issue;
    dyn_container(is_issue, move |is_issue| {
        if is_issue {
            Empty::new().into_any()
        } else {
            crate::review::review_menu::control(app, state, backend.clone()).into_any()
        }
    })
    .style(move |s| control(s).apply_if(is_issue(), |s| s.hide()))
}

/// Close the item, as Cmd-[ does, and leave the main area empty.
fn close_button(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    tip_with(
        icon_button(
            || SidebarIcon::Close,
            theme::fg_muted,
            move || {
                let navigation_id = backend.close_review();
                app.begin_close(state, navigation_id);
            },
        ),
        || crate::keymap::tip("Close", Action::Back),
    )
    .debug_name("close button")
    .style(control)
}

/// A control in the bar. The bar's sides let the pointer through so a
/// press on them drags the window; a control takes it back.
fn control(s: floem::style::Style) -> floem::style::Style {
    s.flex_shrink(0.0_f32).pointer_events_auto()
}

/// Shown while a checkout is being prepared.
pub fn preparing_card(
    message: impl Fn() -> String + 'static,
    percent: impl Fn() -> Option<u8> + 'static,
) -> impl IntoView {
    Container::new(
        Stack::vertical((
            Container::new(sidebar_glyph(SidebarIcon::Refresh, theme::accent)).style(|s| {
                s.size(44.0, 44.0)
                    .border_radius(22.0)
                    .background(theme::accent_subtle())
                    .items_center()
                    .justify_center()
                    .margin_bottom(14.0)
            }),
            Label::derived(|| "Preparing the checkout".to_string()).style(|s| {
                s.font_size(theme::TEXT_SECTION_TITLE)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::fg())
                    .margin_bottom(6.0)
            }),
            Label::derived(message).style(|s| {
                s.font_size(theme::TEXT_BODY)
                    .color(theme::fg_muted())
                    .margin_bottom(14.0)
            }),
            progress_bar(percent),
        ))
        .style(|s| s.items_center().width(340.0)),
    )
    .style(|s| s.size_full().items_center().justify_center())
}

fn progress_bar(percent: impl Fn() -> Option<u8> + 'static) -> impl IntoView {
    Container::new(Empty::new().style(move |s| {
        // Without a percentage the bar sits at a third, which still reads as
        // motion rather than as a stalled zero.
        let fraction = percent().map(|p| p as f64 / 100.0).unwrap_or(0.33);
        s.height_full()
            .width_pct(fraction * 100.0)
            .background(theme::accent())
            .border_radius(3.0)
    }))
    .style(|s| {
        s.width_full()
            .height(5.0)
            .background(theme::badge_bg())
            .border_radius(3.0)
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use floem::reactive::SignalUpdate;

    use std::sync::Arc;

    use floem::headless::{HeadlessHarness, TestRoot};
    use floem::kurbo::Rect;
    use perch_core::{CheckState, Item, ItemSubject};

    use crate::review::model::ItemTab;

    /// The first view whose debug name has `name` in it, depth first.
    pub(crate) fn named(id: floem::ViewId, name: &str) -> Option<floem::ViewId> {
        if id.debug_name().contains(name) {
            return Some(id);
        }
        id.children()
            .into_iter()
            .find_map(|child| named(child, name))
    }

    pub(crate) fn rect(harness: &HeadlessHarness, name: &str) -> Rect {
        named(harness.root_id(), name)
            .unwrap_or_else(|| panic!("no view named {name}"))
            .get_visual_rect_no_clip()
    }

    fn checkout() -> perch_core::ItemCheckout {
        perch_core::ItemCheckout {
            branch: "perch/pr-812".into(),
            base_ref: "main".into(),
            head_sha: "h".into(),
            path: "/tmp/slatedb__slatedb__perch-pr-812".into(),
            owned: true,
            on_disk: true,
            churn: Some((504, 135)),
            last_seen_head: None,
            divergence: None,
            source: None,
        }
    }

    /// The whole window, 1400 by 900 with the drawer open, on an open
    /// pull request with a checkout and passing checks.
    /// A pull request's bar and summary, all of it dark once the system is.
    #[test]
    fn goes_dark_with_the_system() {
        let mut harness = pull_request_harness().0;
        let left = crate::theme::dark_check::light_left(&mut harness);
        assert!(
            left.is_empty(),
            "light colours left in dark:\n{}",
            left.join("\n")
        );
    }

    pub(crate) fn pull_request_harness() -> (HeadlessHarness, AppState, ReviewState) {
        pull_request_harness_with(pull_request(812))
    }

    pub(crate) fn pull_request_harness_with(
        pull: perch_core::PullRequest,
    ) -> (HeadlessHarness, AppState, ReviewState) {
        let app = AppState::new();
        let (harness, state) = pull_request_window(app, pull, Backend::detached());
        (harness, app, state)
    }

    /// The same window for `app` over `backend`, so a test can set the
    /// app up first and see what the window asks for.
    pub(crate) fn pull_request_window(
        app: AppState,
        pull: perch_core::PullRequest,
        backend: Backend,
    ) -> (HeadlessHarness, ReviewState) {
        let state = ReviewState::new();
        let now = "2026-09-20T12:00:00Z".parse().unwrap();
        let mut item = Item::new(&"slatedb/slatedb".parse().unwrap(), now);
        item.id = "pr".into();
        item.subject = Some(ItemSubject::PullRequest(pull.clone()));
        item.checkout = Some(checkout());
        state.item.set(Some(Arc::new(item)));
        state.pull_request.set(Some(Arc::new(pull)));
        state.checks.set(Some(Arc::new(perch_core::Checks {
            state: CheckState::Passing,
            url: None,
            runs: Vec::new(),
        })));
        state.ready.set(true);
        state.phase.set(Phase::Ready);
        // The keys are driven through the window; no text box takes them.
        state.composer_autofocus.set(false);
        state.submit_review_autofocus.set(false);
        let root = TestRoot::new();
        let view = crate::ui::app_view(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        harness.rebuild();
        harness.paint();
        (harness, state)
    }

    /// The same window on an open issue with nothing on it: no labels, no
    /// assignees, nothing started from it.
    pub(crate) fn issue_harness() -> (HeadlessHarness, AppState, ReviewState) {
        let app = AppState::new();
        let state = ReviewState::new();
        let now = "2026-09-20T12:00:00Z".parse().unwrap();
        let issue = perch_core::Issue {
            viewer_can_update: false,
            remote_id: None,
            handle: None,
            reactions: Default::default(),
            number: 400,
            title: "Trace reads".into(),
            body: String::new(),
            state: "open".into(),
            state_reason: None,
            author_login: "u".into(),
            author_avatar_url: String::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
            comments: 0,
            created_at: None,
            updated_at: now,
            repo: "slatedb/slatedb".parse().unwrap(),
            html_url: None,
        };
        let mut item = Item::new(&"slatedb/slatedb".parse().unwrap(), now);
        item.id = "issue".into();
        item.subject = Some(ItemSubject::Issue(issue.clone()));
        state.item.set(Some(Arc::new(item)));
        state.issue.set(Some(Arc::new(issue)));
        state.ready.set(true);
        state.phase.set(Phase::Issue);
        state.composer_autofocus.set(false);
        let root = TestRoot::new();
        let view = crate::ui::app_view(app, state, Rc::new(Backend::detached()));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        harness.rebuild();
        harness.paint();
        (harness, app, state)
    }

    /// Open the bar's details, as a press on their button does.
    pub(crate) fn open_details(harness: &mut HeadlessHarness, state: ReviewState) {
        state.details_open.set(true);
        harness.rebuild();
        harness.paint();
    }

    pub(crate) fn within(inner: Rect, outer: Rect) -> bool {
        inner.x0 >= outer.x0 && inner.x1 <= outer.x1 && inner.y0 >= outer.y0 && inner.y1 <= outer.y1
    }

    /// The drawer control moves from the drawer's strip to the item bar
    /// when the drawer shuts. The bar has a border along its bottom and
    /// the strip has none, and the control must not move up a pixel with
    /// the room the border takes.
    #[test]
    fn the_drawer_control_keeps_its_line_when_the_drawer_shuts() {
        let (mut harness, app, _) = pull_request_harness();
        let in_strip = rect(&harness, "drawer toggle");

        app.sidebar_open.set(false);
        harness.rebuild();
        harness.paint();
        let in_bar = rect(&harness, "drawer toggle");
        assert_eq!(
            (in_bar.y0, in_bar.y1),
            (in_strip.y0, in_strip.y1),
            "the control at {in_bar:?} is not on the strip's line {in_strip:?}"
        );
    }

    #[test]
    fn the_bar_is_the_title_the_switch_and_its_controls_in_a_row() {
        let (mut harness, app, _) = pull_request_harness();
        let bar = rect(&harness, "item bar");
        assert_eq!(bar.height(), theme::REVIEW_HEADER_HEIGHT);
        assert_eq!(
            bar.x0,
            theme::SIDEBAR_WIDTH,
            "the bar starts at the drawer's edge"
        );
        assert_eq!(bar.y0, 0.0, "and at the window's top: it is the title bar");

        // Left to right: Back and Forward, the title, the switch, then
        // the details, Review, and close against the right edge. What
        // can be done with the item is in the details, not a menu of its
        // own.
        assert!(named(harness.root_id(), "more button").is_none());
        let title = rect(&harness, "item title");
        let switch = rect(&harness, "item switch");
        let agents = rect(&harness, "agents-button");
        let review = rect(&harness, "review-control");
        let close = rect(&harness, "close button");
        for (name, r) in [
            ("title", title),
            ("switch", switch),
            ("details", agents),
            ("review", review),
            ("close", close),
        ] {
            assert!(within(r, bar), "{name} at {r:?} is not in the bar {bar:?}");
            assert!(r.width() > 0.0, "{name} has no width");
        }
        assert!(title.x1 <= switch.x0);
        assert!(switch.x1 <= agents.x0);
        assert!(agents.x1 <= review.x0);
        assert!(review.x1 <= close.x0);
        assert_eq!(
            close.x1,
            bar.x1 - theme::REVIEW_HEADER_PADDING,
            "close sits against the bar's padding"
        );
        // With the drawer open there is no lane before the title: Back
        // and Forward, the state glyph and their gaps are all that is.
        let arrows = rect(&harness, "history arrows");
        assert_eq!(arrows.x0, bar.x0 + theme::REVIEW_HEADER_PADDING);
        assert!(
            (arrows.width() - 2.0 * 26.0).abs() < 0.5,
            "the arrows keep their size until the keys take the icons' place"
        );
        let trigger = rect(&harness, "details-button");
        assert_eq!(trigger.x0, arrows.x1 + 8.0);
        assert!(within(title, trigger) && within(rect(&harness, "item reference"), trigger));
        // The switch is at the bar's centre, with the drawer open and
        // with it shut.
        for open in [true, false] {
            app.sidebar_open.set(open);
            harness.rebuild();
            harness.paint();
            let (bar, switch) = (rect(&harness, "item bar"), rect(&harness, "item switch"));
            assert!(
                (switch.center().x - bar.center().x).abs() <= 1.0,
                "the switch at {switch:?} is not at the bar's centre {bar:?}"
            );
        }
    }

    #[test]
    fn a_long_title_gives_way_to_the_controls() {
        let mut pull = pull_request(812);
        pull.title = "Add tracing spans to every read path, ".repeat(8);
        let (mut harness, app, _) = pull_request_harness_with(pull);
        app.sidebar_open.set(false);
        harness.rebuild();
        harness.paint();
        let bar = rect(&harness, "item bar");
        let title = rect(&harness, "item title");
        let switch = rect(&harness, "item switch");
        assert!(
            title.x1 <= switch.x0,
            "the title at {title:?} did not give way to {switch:?}"
        );
        assert!(
            (switch.center().x - bar.center().x).abs() <= 1.0,
            "the title pushed the switch off the centre"
        );
        assert_eq!(
            rect(&harness, "close button").x1,
            bar.x1 - theme::REVIEW_HEADER_PADDING
        );
    }

    /// A bare local worktree with no pull request or issue.
    fn worktree_harness(worktree_title: &str) -> (HeadlessHarness, AppState, ReviewState) {
        let app = AppState::new();
        let state = ReviewState::new();
        let now = "2026-09-20T12:00:00Z".parse().unwrap();
        let mut item = Item::new(&"slatedb/slatedb".parse().unwrap(), now);
        item.id = "worktree".into();
        item.worktree_title = Some(worktree_title.into());
        item.checkout = Some(checkout());
        state.item.set(Some(Arc::new(item)));
        state.ready.set(true);
        state.phase.set(Phase::Ready);
        state.composer_autofocus.set(false);
        state.submit_review_autofocus.set(false);
        let root = TestRoot::new();
        let view = crate::ui::app_view(app, state, Rc::new(Backend::detached()));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        harness.rebuild();
        harness.paint();
        (harness, app, state)
    }

    #[test]
    fn the_item_title_opens_details_for_every_kind_of_item() {
        fn check((mut harness, _, state): (HeadlessHarness, AppState, ReviewState)) {
            let title = rect(&harness, "item title").center();
            harness.click(title.x, title.y);
            harness.rebuild();
            harness.paint();
            assert!(state.details_open.get());
            assert!(!state.agents_dropdown_open.get());
            assert!(!named(harness.root_id(), "title tip")
                .unwrap()
                .pointer_events_none());
            assert!(rect(&harness, "details-popover").height() > 0.0);
        }
        check(worktree_harness("Short branch"));
        check(worktree_harness(&"Long branch name ".repeat(20)));
        check(pull_request_harness());
        check(issue_harness());
    }

    #[test]
    fn title_tip_includes_the_pull_request_or_issue_number() {
        let (_, _, state) = pull_request_harness();
        assert_eq!(title_tip(state), "#812 \u{b7} pull 812");

        let mut mr = pull_request(42);
        mr.repo = "gitlab.com/group/project".parse().unwrap();
        mr.title = "Add Linux io_uring backend".into();
        let (_, _, state) = pull_request_harness_with(mr);
        assert_eq!(title_tip(state), "!42 \u{b7} Add Linux io_uring backend");

        let (_, _, state) = issue_harness();
        assert_eq!(title_tip(state), "#400 \u{b7} Trace reads");

        let mut gl_issue = (*state.issue.get_untracked().unwrap()).clone();
        gl_issue.repo = "gitlab.com/group/project".parse().unwrap();
        gl_issue.number = 19;
        gl_issue.title = "Track flushes".into();
        state.issue.set(Some(Arc::new(gl_issue)));
        assert_eq!(title_tip(state), "#19 \u{b7} Track flushes");

        // Before the full PR detail lands, the item's subject still supplies the number.
        let pending = ReviewState::new();
        let now = "2026-09-20T12:00:00Z".parse().unwrap();
        let mut item = Item::new(&"slatedb/slatedb".parse().unwrap(), now);
        item.id = "pr".into();
        item.subject = Some(ItemSubject::PullRequest(pull_request(99)));
        pending.item.set(Some(Arc::new(item)));
        assert_eq!(title_tip(pending), "#99 \u{b7} pull 99");

        // Empty title still renders the reference cleanly.
        let mut untitled = pull_request(7);
        untitled.title.clear();
        let (_, _, state) = pull_request_harness_with(untitled);
        assert_eq!(title_tip(state), "#7");

        // A bare local worktree has no number.
        let (_, _, state) = worktree_harness("Refactor manifest reader");
        assert_eq!(title_tip(state), "Refactor manifest reader");
    }

    /// Back and Forward sit in the side of the bar that lets the pointer
    /// through. Their tips take it back, or they never hear it rest.
    #[test]
    fn the_arrows_tips_hear_the_pointer() {
        let (harness, _, _) = pull_request_harness();
        for name in ["back tip", "forward tip"] {
            let tip = named(harness.root_id(), name).unwrap();
            assert!(!tip.pointer_events_none(), "the {name} is deaf");
        }
    }

    /// Whether `id` is `ancestor` or under it.
    fn descends_from(mut id: floem::ViewId, ancestor: floem::ViewId) -> bool {
        loop {
            if id == ancestor {
                return true;
            }
            match id.parent() {
                Some(parent) => id = parent,
                None => return false,
            }
        }
    }

    /// The bar's popovers hang from it over the item, and nothing in the
    /// item paints over them.
    fn popover_covers_the_item(harness: &HeadlessHarness, popover: floem::ViewId) {
        let bounds = popover.get_visual_rect_no_clip();
        let x = bounds.x0 + 2.0;
        let first_y = theme::REVIEW_HEADER_HEIGHT + theme::CONVERSATION_PADDING + 10.0;
        let second_y = first_y + theme::SUMMARY_ROW;
        assert!(
            bounds.y0 < first_y && bounds.y1 > second_y,
            "popover at {bounds:?} does not reach the summary"
        );
        for (layer, y) in [("summary's first row", first_y), ("its second", second_y)] {
            let target = harness
                .element_id_at(x, y)
                .unwrap_or_else(|| panic!("nothing under the {layer}"))
                .owning_id();
            assert!(
                descends_from(target, popover),
                "the {layer} painted over the popover"
            );
        }
    }

    /// Review opens on `Your review`. With no agent reviews yet, the
    /// Agents tab opens on settings and Done folds them.
    #[test]
    fn review_opens_from_the_bar_over_the_item() {
        use crate::ui::agents::test_support::click;

        let (mut harness, _, state) = pull_request_harness();
        click(&mut harness, "review-control");
        assert!(state.review_open.get(), "the click did not open it");
        let popover = named(harness.root_id(), "review-popover").unwrap();
        popover_covers_the_item(&harness, popover);
        let tabs = rect(&harness, "review-popover-tabs");
        let submit = rect(&harness, "submit-review");
        assert!(tabs.y1 <= submit.y0, "the tabs are not over the review");
        assert!(named(harness.root_id(), "submit-review-editor").is_some());

        click(&mut harness, "review-popover-tab:agents");
        assert!(rect(&harness, "review-instructions").height() > 0.0);
        assert_eq!(rect(&harness, "review-agents-summary").height(), 0.0);
        assert!(named(harness.root_id(), "\"Done\"").is_some());
        assert!(named(harness.root_id(), "submit-review-editor").is_none());

        click(&mut harness, "review-agents-toggle");
        assert_eq!(rect(&harness, "review-instructions").height(), 0.0);
        assert!(rect(&harness, "review-agents-summary").width() > 0.0);
        assert!(named(harness.root_id(), "\"Settings\"").is_some());

        click(&mut harness, "review-popover-tab:your-review");
        assert!(named(harness.root_id(), "submit-review-editor").is_some());
        click(&mut harness, "review-popover-tab:agents");
        assert_eq!(rect(&harness, "review-instructions").height(), 0.0);
        click(&mut harness, "review-close");
        assert!(!state.review_open.get());

        click(&mut harness, "review-control");
        click(&mut harness, "review-popover-tab:agents");
        assert!(rect(&harness, "review-instructions").height() > 0.0);
    }

    /// Conversation starts under the bar, with no tabs between; Code's
    /// tabs start under the bar.
    #[test]
    fn conversation_is_under_the_bar_and_codes_tabs_are_under_it_too() {
        let (mut harness, _, state) = pull_request_harness();
        let bar = rect(&harness, "item bar");
        let column = rect(&harness, "conversation column");
        assert!(
            named(harness.root_id(), "tab strip").is_none(),
            "Conversation has no tabs"
        );
        assert_eq!(
            column.y0,
            bar.y1 + theme::CONVERSATION_PADDING,
            "the page starts under the bar with the column's own padding"
        );

        let code = rect(&harness, "Code pill").center();
        harness.click(code.x, code.y);
        harness.rebuild();
        harness.paint();
        assert_eq!(state.tab.get(), ItemTab::Code);
        let strip = rect(&harness, "tab strip");
        assert_eq!(strip.y0, bar.y1, "the tabs start under the bar");
        assert_eq!(strip.height(), theme::TAB_HEIGHT);
        assert!(named(harness.root_id(), "conversation column").is_none());

        let conversation = rect(&harness, "Conversation pill").center();
        harness.click(conversation.x, conversation.y);
        harness.rebuild();
        harness.paint();
        assert_eq!(state.tab.get(), ItemTab::Conversation);
        assert!(named(harness.root_id(), "tab strip").is_none());
    }

    /// An issue with no checkout has no switch, and its title takes the
    /// room the controls leave. Start work gives it a checkout, and the
    /// switch comes.
    #[test]
    fn an_issue_has_no_switch_until_it_has_a_checkout() {
        let (mut harness, _, state) = issue_harness();
        let bar = rect(&harness, "item bar");
        assert_eq!(rect(&harness, "item switch").width(), 0.0);
        assert!(named(harness.root_id(), "tab strip").is_none());
        let title = rect(&harness, "item title");
        let details = rect(&harness, "agents-button");
        assert!(title.x1 <= details.x0);

        let mut item = (*state.item.get().unwrap()).clone();
        item.checkout = Some(checkout());
        state.item.set(Some(Arc::new(item)));
        harness.rebuild();
        harness.paint();
        let switch = rect(&harness, "item switch");
        assert!(switch.width() > 0.0, "no switch with a checkout");
        assert!((switch.center().x - bar.center().x).abs() <= 1.0);
    }

    /// An issue reading the default branch has Code: the switch comes
    /// with the home, and Code's rail names the branch, its commit and a
    /// refresh in place of a scope.
    #[test]
    fn an_issue_with_its_home_has_code_on_the_default_branch() {
        let (mut harness, app, state) = issue_harness();
        assert_eq!(rect(&harness, "item switch").width(), 0.0);

        state.home.set(Some(Arc::new(crate::backend::HomeCode {
            path: "/tmp/home".into(),
            branch: "main".into(),
            head_sha: "0123456789abcdef0123456789abcdef01234567".into(),
            fetched_at: Some(app.now.get_untracked()),
        })));
        state.tree.set(Arc::new(vec![perch_git::TreeEntry::new(
            "README.md",
            false,
        )]));
        harness.rebuild();
        harness.paint();
        assert!(rect(&harness, "item switch").width() > 0.0, "no switch");

        state.show_tab(ItemTab::Code);
        app.drawer_open.set(true);
        harness.rebuild();
        harness.paint();
        assert!(named(harness.root_id(), "home-row").is_some());
        assert!(named(harness.root_id(), "Label: \"main\"").is_some());
        assert!(named(harness.root_id(), "Label: \"0123456\"").is_some());
        assert!(named(harness.root_id(), "Label: \"fetched just now\"").is_some());
    }

    #[test]
    fn the_bar_drags_beside_the_title_and_its_controls_keep_their_clicks() {
        let (mut harness, app, _) = pull_request_harness();
        let bar = named(harness.root_id(), "item bar").unwrap();
        let title = rect(&harness, "item title");

        // The room between the title and the switch is the bar's own, so
        // a press there is a drag and not a click on anything.
        let x = (title.x1 + rect(&harness, "item switch").x0) / 2.0;
        let y = rect(&harness, "item bar").center().y;
        let hit = harness.element_id_at(x, y).expect("nothing under the bar");
        assert_eq!(hit.owning_id(), bar, "the bar's side took the press");

        // With the drawer shut the bar runs from the window's edge, with
        // the lights lane and the drawer control before the title, and the
        // control brings the drawer back.
        app.sidebar_open.set(false);
        harness.rebuild();
        harness.paint();
        assert!(!app.sidebar_open.get());
        let bar = rect(&harness, "item bar");
        assert_eq!(bar.x0, 0.0);
        let toggle = rect(&harness, "drawer toggle");
        assert!(
            within(toggle, bar),
            "the drawer toggle at {toggle:?} is not in the bar"
        );
        assert_eq!(toggle.x0, theme::ACTIVITY_RAIL_WIDTH, "after the lights");
        assert!(toggle.x1 <= rect(&harness, "item title").x0);
        // In full screen the lights live in macOS's sliding title bar, so the
        // collapsed-drawer toggle shifts back to the header's normal padding.
        app.full_screen.set(true);
        harness.rebuild();
        harness.paint();
        assert_eq!(
            rect(&harness, "drawer toggle").x0,
            theme::REVIEW_HEADER_PADDING,
            "full screen collapses the header lights lane"
        );
        app.full_screen.set(false);
        harness.rebuild();
        harness.paint();
        let toggle = rect(&harness, "drawer toggle");
        assert_eq!(
            toggle.x0,
            theme::ACTIVITY_RAIL_WIDTH,
            "restored after full screen"
        );
        // Beside the lights is the bar's own surface too.
        let hit = harness
            .element_id_at(theme::ACTIVITY_RAIL_WIDTH / 2.0, bar.center().y)
            .expect("nothing under the lane");
        assert_eq!(
            hit.owning_id(),
            named(harness.root_id(), "item bar").unwrap(),
            "the lane took the press"
        );
        harness.click(toggle.center().x, toggle.center().y);
        harness.rebuild();
        harness.paint();
        assert!(app.sidebar_open.get());
        assert_eq!(rect(&harness, "item bar").x0, theme::SIDEBAR_WIDTH);
    }

    #[test]
    fn an_issue_has_its_details_and_no_review() {
        let (harness, _, _) = issue_harness();
        let bar = rect(&harness, "item bar");
        // An issue has no files to review.
        assert!(named(harness.root_id(), "review-control").is_none());
        let details = rect(&harness, "agents-button");
        let close = rect(&harness, "close button");
        for (name, r) in [("details", details), ("close", close)] {
            assert!(within(r, bar), "{name} at {r:?} is not in the bar {bar:?}");
            assert!(r.width() > 0.0, "{name} has no width");
        }
        assert!(details.x1 <= close.x0);
    }

    #[test]
    fn the_details_open_under_their_button_on_both_tabs() {
        let (mut harness, _, state) = pull_request_harness();
        for tab in [
            crate::review::model::ItemTab::Conversation,
            crate::review::model::ItemTab::Code,
        ] {
            state.show_tab(tab);
            harness.rebuild();
            harness.paint();
            assert!(named(harness.root_id(), "item details").is_none());
            let button = rect(&harness, "details-button");
            harness.click(button.center().x, button.center().y);
            harness.rebuild();
            harness.paint();
            assert!(state.details_open.get());
            assert!(!state.agents_dropdown_open.get());
            let popover = rect(&harness, "details-popover");
            assert!((popover.x0 - button.x0).abs() < 1.0 && popover.y0 >= button.y1);
            let details = rect(&harness, "item details");
            assert!(details.height() > 0.0);
            assert!(
                within(details, popover),
                "the details at {details:?} are not in {popover:?}"
            );
            assert_eq!(
                details.y0,
                popover.y0 + 1.0,
                "the details are not on top, under the border"
            );
            let branch = rect(&harness, "summary row Branch");
            let worktree = rect(&harness, "worktree menu");
            assert!(within(branch, details));
            assert!(
                within(worktree, rect(&harness, "summary row Worktree")),
                "the worktree at {worktree:?} is not on its row"
            );
            assert!(
                worktree.x1 <= details.x1,
                "{worktree:?} runs past {details:?}"
            );

            let title = rect(&harness, "item title").center();
            harness.click(title.x, title.y);
            harness.rebuild();
            harness.paint();
            assert!(!state.details_open.get());
            assert!(named(harness.root_id(), "item details").is_none());
        }
    }

    /// The X closes the item, as Cmd-[ does.
    #[test]
    fn the_close_button_closes_the_item() {
        let (mut harness, app, state) = pull_request_harness();
        app.open_item.set(Some("pr".into()));
        let close = rect(&harness, "close button").center();
        harness.click(close.x, close.y);
        harness.rebuild();
        harness.paint();
        assert_eq!(app.open_item.get(), None);
        assert!(!state.is_showing(), "the item is still showing");
    }

    pub(crate) use perch_engine::test_support::pull_request;
}
