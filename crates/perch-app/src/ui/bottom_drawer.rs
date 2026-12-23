//! One drawer below the document. Its tabs share the same resize handle
//! and height. Keep inactive pages mounted for their scroll and input state.

use std::rc::Rc;
use std::time::Duration;

use floem::event::{DragConfig, EventPropagation};
use floem::prelude::*;
use floem::reactive::{Effect, Memo, RwSignal, SignalGet, SignalUpdate, SignalWith};
use floem::style::{CursorStyle, Position};
use floem::views::{dyn_container, Container, Decorators, Empty, Label, Stack};

use crate::backend::Backend;
use crate::icons::SidebarIcon;
use crate::review::{
    self, cards, hierarchy,
    model::{AgentPanel, BottomTab, ReviewState},
    references,
};
use crate::state::AppState;
use crate::theme;
use crate::ui::agents;
use crate::ui::widgets::{on_press, sidebar_glyph};

pub(crate) fn view(app: AppState, review: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let active = Memo::new(move |_| review.bottom_tab());
    let expanded = Memo::new(move |_| active.get().is_some());
    let this_only = RwSignal::new(false);
    let open_file = review::open_file(review, backend.clone());
    let page = move |tab| {
        move |s: floem::style::Style| {
            s.size_full()
                .min_height(0.0)
                .apply_if(active.get() != Some(tab), |s| s.hide())
        }
    };
    Stack::vertical((
        resize_handle(app, backend.clone(), expanded),
        header(review, active, this_only),
        Stack::vertical((
            agents::monitor::content(app, review, backend.clone(), this_only)
                .style(page(BottomTab::Agents)),
            references::panel(review, open_file).style(page(BottomTab::References)),
            hierarchy::panel(review, backend).style(page(BottomTab::CallHierarchy)),
        ))
        .style(move |s| {
            s.width_full().height(panel_height(
                app.window_height.get(),
                app.bottom_drawer_height.get(),
            ))
        }),
    ))
    .debug_name("bottom drawer")
    .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
        // Without an item, Escape reaches the drawer from its focused controls.
        if key.code == Code::Escape && key.modifiers.is_empty() {
            if let Some(tab) = active.get() {
                close(review, tab);
                return EventPropagation::Stop;
            }
        }
        EventPropagation::Continue
    })
    .style(move |s| {
        s.width_full()
            .flex_col()
            .flex_shrink(0.0_f32)
            .position(Position::Relative)
            .border_top(theme::BOTTOM_BAR_BORDER)
            .border_color(theme::border_muted())
            .background(theme::canvas())
            .apply_if(!expanded.get(), |s| s.hide())
    })
}

pub(crate) fn close(review: ReviewState, tab: BottomTab) {
    match tab {
        BottomTab::Agents => agents::close(review, true),
        BottomTab::References => review.references.set(None),
        BottomTab::CallHierarchy => review.close_hierarchy(),
    }
}

fn header(
    review: ReviewState,
    active: Memo<Option<BottomTab>>,
    this_only: RwSignal<bool>,
) -> impl IntoView {
    let tools = Memo::new(move |_| match active.get() {
        Some(BottomTab::Agents) if !review.agent_panel.with(|p| matches!(p, AgentPanel::List)) => {
            None
        }
        tab => tab,
    });
    Stack::horizontal((
        tab(review, active, BottomTab::Agents, "Agents"),
        tab(review, active, BottomTab::References, "References"),
        tab(review, active, BottomTab::CallHierarchy, "Call Hierarchy"),
        dyn_container(
            move || tools.get(),
            move |tab| match tab {
                Some(BottomTab::Agents) => agents::scope_switch(review, this_only).into_any(),
                Some(BottomTab::References) => references::toolbar(review).into_any(),
                Some(BottomTab::CallHierarchy) => hierarchy::toolbar(review).into_any(),
                None => Empty::new().into_any(),
            },
        )
        .style(|s| {
            s.items_center()
                .justify_end()
                .flex_grow(1.0_f32)
                .flex_basis(0.0)
                .min_width(0.0)
        }),
    ))
    .debug_name("drawer tabs")
    .style(|s| {
        s.width_full()
            .height(theme::BOTTOM_BAR_HEIGHT - theme::BOTTOM_BAR_BORDER)
            .flex_shrink(0.0_f32)
            .items_center()
            .gap(4.0)
            .padding_horiz(8.0)
            .border_bottom(1.0)
            .border_color(theme::border_muted())
    })
}

fn tab(
    review: ReviewState,
    active: Memo<Option<BottomTab>>,
    tab: BottomTab,
    name: &'static str,
) -> impl IntoView {
    let title = move || match tab {
        BottomTab::References => review
            .references
            .with(|r| r.as_ref().map_or(name, |r| r.kind.label())),
        _ => name,
    };
    let label = Label::derived(move || title().to_string()).style(move |s| {
        s.font_size(theme::TEXT_META)
            .font_weight(theme::weight_emphasis())
            .color(if active.get() == Some(tab) {
                theme::fg()
            } else {
                theme::fg_muted()
            })
            .text_ellipsis()
            .min_width(0.0)
            .pointer_events_none()
    });
    let select = on_press(Container::new(label), move || review.select_bottom_tab(tab))
        .debug_name(format!("drawer tab {name}"))
        .style(|s| {
            s.height_full()
                .min_width(0.0)
                .padding_left(9.0)
                .padding_right(3.0)
                .items_center()
                .border_radius(5.0)
        });
    // Separate press targets keep the current page in place when closing a neighbor.
    let dismiss = on_press(
        Container::new(
            sidebar_glyph(SidebarIcon::Close, theme::fg_muted)
                .style(|s| s.size(15.0, 15.0).pointer_events_none()),
        ),
        move || close(review, tab),
    )
    .debug_name(format!("close {name} tab"))
    .style(|s| {
        s.size(22.0, 22.0)
            .flex_shrink(0.0_f32)
            .items_center()
            .justify_center()
            .border_radius(4.0)
            .hover(|s| s.background(theme::border_muted()))
    });
    Stack::horizontal((
        select,
        cards::tip_with(dismiss, move || format!("Close {}", title()))
            .style(|s| s.flex_shrink(0.0_f32)),
    ))
    .style(move |s| {
        s.items_center()
            .height(27.0)
            .min_width(0.0)
            .padding_right(3.0)
            .border_radius(6.0)
            .apply_if(active.get() == Some(tab), |s| {
                s.background(theme::badge_bg())
            })
            .apply_if(active.get() != Some(tab), |s| {
                s.hover(|s| s.background(theme::canvas_subtle()))
            })
            .apply_if(!review.bottom_tab_open(tab), |s| s.hide())
    })
}

/// The tallest the expanded panel can be in a window of `window_height`,
/// leaving room for the item bar, Code's tabs, the panel header,
/// and a readable slice of the document above it.
pub(crate) fn max_height(window_height: f64) -> f64 {
    let overhead = theme::REVIEW_HEADER_HEIGHT
        + theme::TAB_HEIGHT
        + theme::BOTTOM_BAR_HEIGHT
        + theme::BOTTOM_DRAWER_MIN_DOCUMENT_HEIGHT;
    (window_height - overhead).max(theme::BOTTOM_DRAWER_MIN_HEIGHT)
}

/// The height the expanded panel draws at: the reader's dragged height
/// when set, or a window-scaled default, always clamped to what fits.
pub(crate) fn panel_height(window_height: f64, preferred: Option<f64>) -> f64 {
    let default = (window_height * 0.30).clamp(
        theme::BOTTOM_DRAWER_MIN_HEIGHT,
        theme::BOTTOM_DRAWER_DEFAULT_MAX_HEIGHT,
    );
    preferred
        .unwrap_or(default)
        .clamp(theme::BOTTOM_DRAWER_MIN_HEIGHT, max_height(window_height))
}

/// The strip along the expanded drawer's top edge that drags it taller or
/// shorter. Sits over the top border so the layout does not gain a gap.
fn resize_handle(app: AppState, backend: Rc<Backend>, expanded: Memo<bool>) -> impl IntoView {
    let start_height = RwSignal::new(theme::BOTTOM_DRAWER_MIN_HEIGHT);
    let dragged = RwSignal::new(false);
    Effect::new(move |_| {
        if !expanded.get() && app.bottom_drawer_resizing.get_untracked() {
            app.bottom_drawer_resizing.set(false);
        }
    });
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
            if !expanded.get_untracked() {
                return;
            }
            start_height.set(panel_height(
                app.window_height.get_untracked(),
                app.bottom_drawer_height.get_untracked(),
            ));
            dragged.set(false);
            app.bottom_drawer_resizing.set(true);
        })
        .on_event_stop(
            el::DragMove,
            move |cx, event: &floem::event::DragMoveEvent| {
                if !expanded.get_untracked() {
                    return;
                }
                let inverse = cx.world_transform.inverse();
                let start = inverse * event.start_state.logical_point();
                let current = inverse * event.current_state.logical_point();
                let height = (start_height.get_untracked() + start.y - current.y).clamp(
                    theme::BOTTOM_DRAWER_MIN_HEIGHT,
                    max_height(app.window_height.get_untracked()),
                );
                dragged.set(true);
                app.bottom_drawer_height.set(Some(height));
            },
        )
        .on_event_stop(el::DragEnd, move |_, _: &floem::event::DragEndEvent| {
            app.bottom_drawer_resizing.set(false);
            if dragged.get_untracked() {
                if let Some(height) = app.bottom_drawer_height.get_untracked() {
                    backend.set_meta(
                        crate::backend::AGENT_MONITOR_HEIGHT_META_KEY,
                        &height.round().to_string(),
                    );
                }
            }
        })
        .on_event_stop(
            el::DragCancel,
            move |_, _: &floem::event::DragCancelEvent| {
                app.bottom_drawer_resizing.set(false);
            },
        )
        .on_cleanup(move || {
            if app.bottom_drawer_resizing.get_untracked() {
                app.bottom_drawer_resizing.set(false);
            }
        })
        .debug_name("bottom drawer resize handle")
        .style(move |s| {
            s.position(Position::Absolute)
                .inset_left(0.0)
                .inset_right(0.0)
                .inset_top(-4.0)
                .height(8.0)
                .z_index(10)
                .hover(|s| s.cursor(CursorStyle::RowResize))
                .apply_if(!expanded.get(), |s| s.hide())
        })
}

/// Keep the row-resize cursor while capture carries the pointer over the window.
pub fn resize_cursor_sheet(state: AppState) -> impl IntoView {
    Empty::new()
        .debug_name("bottom drawer resize cursor sheet")
        .style(move |s| {
            s.position(Position::Absolute)
                .inset(0.0)
                .z_index(102)
                .cursor(CursorStyle::RowResize)
                .apply_if(!state.bottom_drawer_resizing.get(), |s| s.hide())
        })
}
