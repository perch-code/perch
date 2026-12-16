//! The switch in the middle of the bar: Conversation and Code, as Codex
//! has Summary and Code. Drawn only while the item has files, since
//! without them there is no code to switch to: an issue's are the default
//! branch, once the repository's home checkout is there.
//!
//! Drawn as the quiet segmented switch in Codex's toolbar: this one picks
//! what the item view is about, while Code's tabs pick a file.

use floem::prelude::*;
use floem::reactive::SignalGet;
use floem::style::CursorStyle;
use floem::views::{Container, Decorators, Label, Stack};

use crate::keymap::Action;
use crate::review::model::{ItemTab, ReviewState};
use crate::state::AppState;
use crate::theme;
use crate::ui::widgets::with_shortcut_hint;

/// Pane width below which the `Code` pill drops its diff churn to keep the
/// title bar clear. Below this width Conversation's byline shows it instead.
pub(crate) const CHURN_MIN_PANE: f64 = theme::MAIN_MIN_WIDTH + 120.0;

pub fn switch(app: AppState, state: ReviewState) -> impl IntoView {
    Stack::horizontal((
        segment(app, state, ItemTab::Conversation, "Conversation"),
        segment(app, state, ItemTab::Code, "Code"),
    ))
    .debug_name("item switch")
    // The bar it sits in is the window's title bar, and lets the pointer
    // through everywhere but its controls; this is one.
    .style(move |s| {
        s.items_center()
            .gap(2.0)
            .flex_shrink(0.0_f32)
            .pointer_events_auto()
            .apply_if(!state.has_files(), |s| s.hide())
    })
}

/// One segment of the switch. Selection is a soft neutral fill, not an
/// accent line, so the control stays out of the document's way.
fn segment(app: AppState, state: ReviewState, which: ItemTab, name: &'static str) -> impl IntoView {
    let active = move || state.tab.get() == which;
    let label = Label::derived(move || name.to_string()).style(move |s| {
        s.font_size(theme::TEXT_META)
            .font_weight(if active() {
                theme::weight_emphasis()
            } else {
                theme::weight_body()
            })
            .color(if active() {
                theme::fg()
            } else {
                theme::fg_muted()
            })
            .selectable(false)
    });
    let action = match which {
        ItemTab::Conversation => Action::ShowConversation,
        ItemTab::Code => Action::ShowCode,
    };
    let content = with_shortcut_hint(action, label);
    let content = match which {
        ItemTab::Conversation => content.into_any(),
        ItemTab::Code => Stack::horizontal((
            content,
            crate::review::summary::churn(state)
                .debug_name("code churn")
                .style(move |s| {
                    let width = app.window_width.get() - app.sidebar_shown_width();
                    s.pointer_events_none()
                        .apply_if(width < CHURN_MIN_PANE, |s| s.hide())
                }),
        ))
        .style(|s| s.items_center().gap(7.0))
        .into_any(),
    };
    Container::new(content)
        .debug_name(format!("{name} pill"))
        .on_event_stop(el::Click, move |_, _| state.show_tab(which))
        .style(move |s| {
            let base = s
                .items_center()
                .height(30.0)
                .padding_horiz(12.0)
                .flex_shrink(0.0_f32)
                .border_radius(9.0)
                .hover(|s| s.cursor(CursorStyle::Pointer));
            if active() {
                base.background(theme::canvas_subtle())
            } else {
                base.hover(|s| s.background(theme::canvas_hover()))
            }
        })
}
