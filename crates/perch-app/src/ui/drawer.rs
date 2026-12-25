//! The right drawer on Code shows the file tree or Find in Files.
//!
//! It is part of the main pane, under Code's tabs and beside the file,
//! so opening it moves the body over rather than covering what is being
//! read; only when the window has no room for both does it lie over the
//! body's edge instead. The body is keyed elsewhere, so the open file,
//! its scroll and a composer survive the drawer opening and shutting.
//!
//! The folder and search buttons sit at the right of Code's file tabs.
//! The drawer hides on Conversation and returns with Code.

use std::rc::Rc;
use std::time::Duration;

use floem::event::DragConfig;
use floem::prelude::*;
use floem::reactive::{Effect, Memo, RwSignal, SignalGet, SignalUpdate};
use floem::style::{CursorStyle, Position, Style};
use floem::taffy::Overflow;
use floem::views::{dyn_container, Container, Decorators, Empty, Label, Stack};

use crate::backend::Backend;
use crate::icons::SidebarIcon;
use crate::review::model::ReviewState;
use crate::state::AppState;
use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawerView {
    Files,
    Search,
}

impl DrawerView {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "files" => Some(Self::Files),
            "search" => Some(Self::Search),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Search => "search",
        }
    }
}

/// Where the drawer goes, and how wide.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Placement {
    /// Beside the main pane, taking its room from it.
    Docked(f64),
    /// Over the pane's right edge, at the width the reader set.
    Overlay(f64),
}

impl Placement {
    pub fn is_docked(self) -> bool {
        matches!(self, Placement::Docked(_))
    }

    pub fn width(self) -> f64 {
        match self {
            Placement::Docked(width) | Placement::Overlay(width) => width,
        }
    }
}

/// The room the window has for the drawer once the drawer on the left,
/// open `sidebar` wide or shut, and the main pane's minimum have theirs.
fn room(window_width: f64, sidebar: Option<f64>) -> f64 {
    window_width - sidebar.unwrap_or(0.0) - theme::MAIN_MIN_WIDTH
}

/// The drawer is docked while the room is at least its minimum, narrower
/// than the reader set it if that is what fits. With less room than that
/// it lies over the pane at the reader's width, since a pane squeezed
/// under its minimum has no room for its controls.
pub fn placement(window_width: f64, sidebar: Option<f64>, preferred: f64) -> Placement {
    let room = room(window_width, sidebar);
    if room >= theme::DRAWER_MIN_WIDTH {
        Placement::Docked(preferred.min(room))
    } else {
        Placement::Overlay(preferred)
    }
}

/// The placement as the window and the drawers are now.
fn current_placement(state: AppState) -> Placement {
    placement(
        state.window_width.get(),
        state.sidebar_open.get().then(|| state.sidebar_width.get()),
        state.drawer_width.get(),
    )
}

/// Remember which drawer to restore on launch, and where Escape returns focus.
pub fn show(state: AppState, backend: &Backend, view: DrawerView, opener: Option<floem::ViewId>) {
    if let Some(opener) = opener {
        state.drawer_opener.set(Some(opener));
    }
    if state.drawer_open.get_untracked() && state.drawer_view.get_untracked() == view {
        return;
    }
    if view != DrawerView::Search {
        if let Some(review) = state.review.get_untracked() {
            review.search.release_keyboard();
        }
    }
    Effect::batch(|| {
        state.drawer_view.set(view);
        state.show_drawer(true);
    });
    backend.set_meta("drawer.view", view.name());
}

pub fn toggle_files(state: AppState, backend: &Backend, opener: Option<floem::ViewId>) {
    if Effect::untrack(|| state.drawer_shows(DrawerView::Files)) {
        close(state, backend, true);
    } else {
        show(state, backend, DrawerView::Files, opener);
    }
}

/// From Conversation the shortcut takes the reader straight to the search box on Code.
pub fn find_in_files(
    state: AppState,
    review: ReviewState,
    backend: &Backend,
    opener: Option<floem::ViewId>,
) {
    Effect::batch(|| {
        review.show_tab(crate::review::model::ItemTab::Code);
        review.tree_wanted.set(false);
        show(state, backend, DrawerView::Search, opener);
    });
    // The text input must receive the new query before its Select All event.
    crate::review::search::focus(review);
}

/// Shut the drawer.
pub fn close(state: AppState, backend: &Backend, restore_focus: bool) {
    if let Some(review) = state.review.get_untracked() {
        review.search.release_keyboard();
    }
    state.show_drawer(false);
    backend.set_meta("drawer.view", "closed");
    if restore_focus {
        restore_opener(state);
    } else {
        state.drawer_opener.set(None);
    }
}

fn restore_opener(state: AppState) {
    let opener = state.drawer_opener.get_untracked();
    state.drawer_opener.set(None);
    if let Some(opener) = opener.filter(|id| id.is_valid() && !id.is_hidden()) {
        opener.request_focus();
    }
}

/// Both drawers need a finite clip while sliding. With only horizontal
/// overflow hidden, Floem extends the clip to infinity vertically and
/// vger drops everything outside the list's own clip, including the header.
pub(super) fn clip_slide(s: Style) -> Style {
    s.overflow_x(Overflow::Hidden).overflow_y(Overflow::Hidden)
}

/// The drawer, in the main pane's row after its body. Shut, it takes no
/// room at all. The tree is built as it comes and dropped as it goes, and
/// no more: a memo, since the signals under it are written more often
/// than they change, and a slide writes one every frame.
///
/// Asked for or shut, it slides for 200ms as the drawer on the left does:
/// its box widens from the window's right edge frame by frame and clips,
/// the tree keeps its width with the rest off the box's right, and the
/// body follows the box's left edge.
pub fn panel(state: AppState, review: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    // An item's first visit to Code always opens the file tree beside it,
    // open files or not, replacing Find in Files if it was left open. Only
    // then, so a drawer the reader shuts on the item stays shut.
    let tree_backend = backend.clone();
    Effect::new(move |_| {
        if state.drawer_available() && review.tree_wanted.get() {
            review.tree_wanted.set(false);
            show(state, &tree_backend, DrawerView::Files, None);
        }
    });

    let present = Memo::new(move |_| state.drawer_present());
    let placement = Memo::new(move |_| current_placement(state));

    let contents = Memo::new(move |_| present.get().then(|| state.drawer_view.get()));
    let content_backend = backend.clone();
    let content = dyn_container(
        move || contents.get(),
        move |view| match view {
            Some(DrawerView::Files) => {
                crate::review::rail::drawer_view(state, review, content_backend.clone()).into_any()
            }
            Some(DrawerView::Search) => {
                crate::review::search::drawer_view(state, review, content_backend.clone())
                    .into_any()
            }
            None => Empty::new().into_any(),
        },
    )
    .style(|s| s.size_full().flex_col().min_width(0.0));

    Container::new(
        Stack::horizontal((resize_handle(state, backend), content)).style(move |s| {
            // Sliding, the width it has at rest: the box less its border.
            match state.drawer_slide.get() {
                Some(_) => s
                    .height_full()
                    .flex_shrink(0.0_f32)
                    .width((placement.get().width() - 1.0).max(0.0)),
                None => s.size_full(),
            }
        }),
    )
    .style(move |s| {
        if !present.get() {
            return s.hide();
        }
        // Only mid-slide is the box narrower than the tree, and only
        // then does it clip: the resize handle hangs out of it at rest.
        let sliding = state.drawer_slide.get().is_some();
        let placement = placement.get();
        let width = placement.width() * state.drawer_slid();
        let s = s
            .height_full()
            .flex_shrink(0.0_f32)
            .width(width)
            .background(theme::canvas())
            .border_left(1.0)
            .border_color(theme::border_muted())
            .position(Position::Relative)
            .apply_if(sliding, clip_slide);
        match placement {
            Placement::Docked(_) => s,
            // Over the body's right edge, from under the tabs to the
            // window's bottom, with a shadow to say so.
            Placement::Overlay(_) => s
                .max_width_full()
                .position(Position::Absolute)
                .inset_top(0.0)
                .inset_right(0.0)
                .inset_bottom(0.0)
                .z_index(60)
                .box_shadow_blur(18.0)
                // Floem halves this offset. Keep the first one-pixel
                // frame of the slide on whole pixels for tiny-skia.
                .box_shadow_h_offset(-4.0)
                .box_shadow_color(theme::shadow()),
        }
    })
    .debug_name("right-drawer")
}

/// The bar at the top of the drawer: what the drawer holds, and the way
/// to shut it.
pub fn header_bar(
    leading: impl IntoView + 'static,
    title: impl Fn() -> String + 'static,
    trailing: impl IntoView + 'static,
    close: impl IntoView + 'static,
) -> impl IntoView {
    Stack::horizontal((
        leading,
        Label::derived(title).style(|s| {
            s.font_size(theme::TEXT_TITLE)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .selectable(false)
                .pointer_events_none()
        }),
        trailing,
        Empty::new().style(|s| s.flex_grow(1.0_f32).pointer_events_none()),
        close,
    ))
    .style(|s| {
        s.height(theme::DRAWER_HEADER_HEIGHT)
            .width_full()
            .flex_shrink(0.0_f32)
            .items_center()
            .gap(8.0)
            .padding_left(12.0)
            .padding_right(8.0)
            .background(theme::canvas())
            .border_bottom(theme::DIVIDER_WIDTH)
            .border_color(theme::border_muted())
    })
}

/// The control at the bar's right end that shuts the drawer.
pub fn close_button(state: AppState, backend: Rc<Backend>, debug: &'static str) -> impl View {
    crate::ui::widgets::icon_action(
        SidebarIcon::Close,
        debug,
        || true,
        move || close(state, &backend, true),
    )
}

/// The strip along the drawer's left edge that drags it wider or narrower.
///
/// Docked, the drag stops where the main pane would go under its minimum:
/// the width the reader sets is one the window can show.
fn resize_handle(state: AppState, backend: Rc<Backend>) -> impl IntoView {
    let start_width = RwSignal::new(theme::DRAWER_WIDTH);
    Empty::new()
        .on_event_stop(el::PointerDown, |cx, event: &PointerButtonEvent| {
            if let Some(pointer) = event
                .pointer
                .pointer_id
                .filter(|pointer| pointer.is_primary_pointer())
            {
                cx.request_pointer_capture(pointer);
            }
        })
        .on_event_stop(el::GainedPointerCapture, |cx, token| {
            cx.start_drag(
                *token,
                DragConfig {
                    threshold: 1.0,
                    animation_duration: Duration::ZERO,
                    easing: Rc::new(floem::easing::Linear),
                    custom_data: None,
                    track_targets: false,
                },
                false,
            );
        })
        .on_event_stop(el::DragStart, move |_, _: &floem::event::DragStartEvent| {
            start_width.set(state.drawer_width.get_untracked());
            state.drawer_resizing.set(true);
        })
        .on_event_stop(
            el::DragMove,
            move |cx, event: &floem::event::DragMoveEvent| {
                let inverse = cx.world_transform.inverse();
                let start = inverse * event.start_state.logical_point();
                let current = inverse * event.current_state.logical_point();
                let placement = floem::reactive::Effect::untrack(|| current_placement(state));
                let most = if placement.is_docked() {
                    let sidebar = state
                        .sidebar_open
                        .get_untracked()
                        .then(|| state.sidebar_width.get_untracked());
                    room(state.window_width.get_untracked(), sidebar).min(theme::DRAWER_MAX_WIDTH)
                } else {
                    theme::DRAWER_MAX_WIDTH
                };
                let width = (start_width.get_untracked() + start.x - current.x)
                    .clamp(theme::DRAWER_MIN_WIDTH, most);
                state.drawer_width.set(width);
            },
        )
        .on_event_stop(el::DragEnd, move |_, _: &floem::event::DragEndEvent| {
            state.drawer_resizing.set(false);
            backend.set_meta(
                "drawer.width",
                &state.drawer_width.get_untracked().round().to_string(),
            );
        })
        .on_event_stop(
            el::DragCancel,
            move |_, _: &floem::event::DragCancelEvent| {
                state.drawer_resizing.set(false);
            },
        )
        .debug_name("drawer resize handle")
        .style(|s| {
            s.position(Position::Absolute)
                .inset_top(0.0)
                .inset_bottom(0.0)
                .inset_left(-4.0)
                .width(8.0)
                .z_index(3)
                .hover(|s| s.cursor(CursorStyle::ColResize))
        })
}

/// Keep the resize cursor while capture carries the pointer over the pane.
pub fn resize_cursor_sheet(state: AppState) -> impl IntoView {
    Empty::new().style(move |s| {
        s.position(Position::Absolute)
            .inset(0.0)
            .z_index(101)
            .cursor(CursorStyle::ColResize)
            .apply_if(!state.drawer_resizing.get(), |s| s.hide())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The drawer docks while the main pane keeps its minimum beside it,
    /// as wide as the reader set it or as wide as fits; with less room
    /// than its own minimum it lies over the pane instead.
    #[test]
    fn the_drawer_docks_while_the_pane_keeps_its_minimum() {
        let preferred = theme::DRAWER_WIDTH;
        // The default window with the sidebar shut: room to spare.
        assert_eq!(
            placement(1280.0, None, preferred),
            Placement::Docked(preferred)
        );
        // With the sidebar open at its default there is not: over the pane.
        assert_eq!(
            placement(1280.0, Some(theme::SIDEBAR_WIDTH), preferred),
            Placement::Overlay(preferred)
        );
        // A wider window with the sidebar open: docked, but narrower than
        // set, so the pane keeps its minimum.
        let window = theme::SIDEBAR_WIDTH + theme::MAIN_MIN_WIDTH + theme::DRAWER_MIN_WIDTH + 20.0;
        assert_eq!(
            placement(window, Some(theme::SIDEBAR_WIDTH), preferred),
            Placement::Docked(theme::DRAWER_MIN_WIDTH + 20.0)
        );
        // A pixel less room than the minimum, and it is over the pane.
        let window = theme::SIDEBAR_WIDTH + theme::MAIN_MIN_WIDTH + theme::DRAWER_MIN_WIDTH - 1.0;
        assert_eq!(
            placement(window, Some(theme::SIDEBAR_WIDTH), preferred),
            Placement::Overlay(preferred)
        );
        // Before the first layout the window has no width to speak of.
        assert_eq!(
            placement(0.0, None, preferred),
            Placement::Overlay(preferred)
        );
    }

    #[test]
    fn saved_drawer_views_round_trip_and_old_views_stay_closed() {
        for view in [DrawerView::Files, DrawerView::Search] {
            assert_eq!(DrawerView::parse(view.name()), Some(view));
        }
        for closed in ["closed", "agents", "walkthrough", ""] {
            assert_eq!(DrawerView::parse(closed), None);
        }
    }
}
