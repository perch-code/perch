//! Back and Forward, as VS Code has them: through the places the window
//! has shown, across items, Conversation and Code, the files and lines in
//! them, and the new-work view. `Ctrl--` and `Ctrl-Shift--`, the mouse's back and
//! forward buttons, and the arrows in the bar. The history itself is the
//! review's (`review::model::History`); what is here is the part that
//! opens another item, which takes the backend.

use std::rc::Rc;

use floem::prelude::*;
use floem::views::{Container, Decorators, Stack};

use crate::backend::Backend;
use crate::icons::{self, SidebarIcon};
use crate::keymap::{self, Action};
use crate::review::model::{ReviewState, Spot, HISTORY_CAP};
use crate::state::AppState;
use crate::theme;

/// Go back, or forward, one place. A place on an item that is gone from
/// the sidebar is passed over for the one beyond it.
pub fn travel(state: AppState, review: ReviewState, backend: &Rc<Backend>, back: bool) {
    for _ in 0..=HISTORY_CAP {
        let Some(place) = review.travel(back) else {
            return;
        };
        if place.spot == Spot::NewWork {
            review.travel_to_new_work(|| super::new_work::open(state, backend));
            return;
        }
        let Some(item) = place.item.as_deref().and_then(|id| state.item(id)) else {
            continue;
        };
        review.travel_to(place, |_| {
            super::open_item_in_window(state, review, backend, &item);
        });
        return;
    }
}

/// The arrows: Back, then Forward, each faded while there is nowhere to
/// go that way.
pub fn buttons(state: AppState, review: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    Stack::horizontal((
        arrow(state, review, backend.clone(), true),
        arrow(state, review, backend, false),
    ))
    .debug_name("history arrows")
    .style(|s| s.items_center().flex_shrink(0.0_f32))
}

fn arrow(state: AppState, review: ReviewState, backend: Rc<Backend>, back: bool) -> impl IntoView {
    let can = move || {
        if back {
            review.can_go_back()
        } else {
            review.history.with(|h| h.can_go_forward())
        }
    };
    let (glyph, action) = if back {
        (SidebarIcon::Back, Action::HistoryBack)
    } else {
        (SidebarIcon::Forward, Action::HistoryForward)
    };
    let color = move || {
        if can() {
            theme::fg_muted()
        } else {
            theme::fg_subtle()
        }
    };
    let icon = crate::ui::widgets::icon_in(move || icons::sidebar_icon(glyph, color()), color);
    let button = Container::new(crate::ui::widgets::with_shortcut_in_place(action, icon))
        .on_event_stop(floem::event::listener::Click, move |_, _| {
            travel(state, review, &backend, back)
        })
        .debug_name(if back { "back" } else { "forward" })
        .style(move |s| {
            let s = s
                .height(26.0)
                .padding_horiz(5.0)
                .min_width(26.0)
                .items_center()
                .justify_center()
                .border_radius(8.0)
                .pointer_events_auto();
            if can() {
                crate::ui::widgets::clickable(s).hover(|s| s.background(theme::nav_hover()))
            } else {
                s.selectable(false)
            }
        });
    // The tip takes the pointer as the button does: the arrows sit in a
    // bar that lets the pointer through, floem passes pointer events by
    // a view that inherits that, and a deaf tip never opens.
    crate::review::cards::tip_with(button, move || keymap::tip(action.title(), action))
        .debug_name(if back { "back tip" } else { "forward tip" })
        .style(|s| s.pointer_events_auto())
}
