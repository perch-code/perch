//! The drawer on the left, which is the whole navigation.
//!
//! Top to bottom: the title strip with Inbox / Worktrees / Browse, search
//! and filters, then the tab's list.

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use floem::event::EventPropagation;
use floem::prelude::*;
use floem::reactive::{Memo, SignalGet, SignalUpdate, SignalWith};
use floem::views::{
    dyn_container, dyn_stack, virtual_stack, Button, Container, Decorators, Empty, Label,
    ScrollExt, Stack, TextInput, VirtualVector,
};

use crate::backend::Backend;
use crate::icons::SidebarIcon;
use crate::items::{
    BrowseView, Direction, InboxView, ItemFilters, ItemSort, Order, SidebarTab, StateFilter,
    WorktreeView,
};
use crate::keymap::Action;
use crate::review::model::ReviewState;
use crate::state::AppState;
use crate::theme;
use crate::ui::items::{item_row, OpenItem};
use crate::ui::menu::{Menu, MenuExt};
use crate::ui::nav_row::AgentActivity;
use crate::ui::titlebar::title_bar;
use crate::ui::widgets::{
    shortcut_overhang, shortcut_width, sidebar_glyph, with_shortcut_hint, with_shortcut_in_place,
    without_shortcuts, ShortcutHint,
};
use crate::update::UpdateStatus;
use perch_core::{Item, RepoKey};

/// The drawer, open.
pub fn sidebar(state: AppState, backend: Rc<Backend>, on_open: OpenItem) -> impl IntoView {
    Stack::vertical((
        lights_strip(state, backend.clone()),
        items_nav(state, backend.clone(), on_open)
            .style(|s| s.width_full().flex_grow(1.0_f32).min_height(0.0).flex_col()),
        footer(state, backend.clone()),
    ))
    .style(move |s| {
        s.width(state.sidebar_width.get())
            .height_full()
            .flex_shrink(0.0_f32)
            .flex_col()
            .background(theme::nav_canvas())
            .border_right(1.0)
            .border_color(theme::nav_divider())
    })
}

const TAB_PADDING: f64 = 9.0;
const TOGGLE_WIDTH: f64 = 26.0;

/// The drawer moves left this far, and its lights lane moves back by as much.
pub(super) fn hidden_width(state: AppState) -> f64 {
    state.sidebar_width.get() - state.sidebar_shown_width()
}

/// The two bars must agree on whether the toggle shows a shortcut while
/// the drawer's edge runs through it.
#[derive(Clone, Copy, PartialEq)]
struct StripHints {
    tabs: bool,
    toggle: bool,
    new_work: bool,
}

fn strip_hints(state: AppState) -> Memo<StripHints> {
    // Measure only when the keymap changes. As the strip narrows, keep the
    // tab names and controls in place, giving their hints the spare room.
    let widths = Memo::new(move |_| {
        let mut tabs = 0.0;
        let mut tab_keys = 0.0;
        for tab in SidebarTab::ALL {
            tabs += theme::text_width(tab.label(), theme::TEXT_META).ceil() + 2.0 * TAB_PADDING;
            tab_keys += shortcut_width(tab_action(tab));
        }
        // Two 26pt icon buttons, two 2pt tab gaps, the tab inset, right
        // padding, and the drawer border. A binding takes its icon's place,
        // so it adds only what it outgrows the icon by.
        let base = tabs + 52.0 + 4.0 + 4.0 + 6.0 + 1.0;
        (
            base,
            tab_keys,
            shortcut_overhang(Action::ToggleSidebar),
            shortcut_overhang(Action::NewWork),
        )
    });
    Memo::new(move |_| {
        let (base, tabs, toggle, new_work) = widths.get();
        let room = state.sidebar_width.get()
            - theme::lights_lane_width_for(state.full_screen.get())
            - base;
        let tabs_fit = room >= tabs;
        let available = room - if tabs_fit { tabs } else { 0.0 };
        // If only one binding fits, prefer the smaller one, then the toggle.
        let (toggle, new_work) = if toggle + new_work <= available {
            (true, true)
        } else if toggle <= new_work {
            (toggle <= available, false)
        } else {
            (false, new_work <= available)
        };
        StripHints {
            tabs: tabs_fit,
            toggle,
            new_work,
        }
    })
}

/// The strip the traffic lights sit over, followed by the drawer control,
/// the three tabs, and `+` for new work.
fn lights_strip(state: AppState, backend: Rc<Backend>) -> impl IntoView {
    let hints = strip_hints(state);
    title_bar(
        Stack::horizontal((
            // Native lights stay put. Keep the toggle beside them and let
            // the tabs slide behind the lane, out of reach of the pointer.
            title_bar(lights_lane(state, 0.0)).style(move |s| {
                let hidden = hidden_width(state);
                s.apply_if(!hints.get().toggle, without_shortcuts)
                    .apply_if(hidden > 0.0, |s| {
                        s.inset_left(hidden)
                            .height_full()
                            .z_index(1)
                            .background(theme::nav_canvas())
                            .pointer_events_auto()
                    })
            }),
            scope_tabs(state).style(move |s| {
                s.margin_left(4.0)
                    .apply_if(!hints.get().tabs, |s| s.class(ShortcutHint, |s| s.hide()))
            }),
            Empty::new().style(|s| s.flex_grow(1.0_f32).pointer_events_none()),
            new_work_button(state, backend)
                .style(move |s| s.apply_if(!hints.get().new_work, without_shortcuts)),
        ))
        .debug_name("drawer strip")
        .style(|s| s.items_center().width_full().padding_right(6.0)),
    )
    .style(|s| {
        s.height(theme::TITLEBAR_HEIGHT)
            .width_full()
            .flex_shrink(0.0_f32)
            .items_center()
    })
}

/// The lane the native traffic lights occupy, then the drawer control right
/// after them, as Codex has it. Off macOS there are no lights in the
/// window's content, and the lane is only padding before the control.
///
/// The drawer's strip starts with this while the drawer is open. While it is
/// shut there is no drawer, and the bar over the main pane starts with it
/// instead, so the lights and the way back are always at the top left.
///
/// The lane is measured from the window's edge; `inset` is how far in the
/// bar's own padding has already put its first child.
///
/// The lane is part of whichever bar it is in, and lets a press through to
/// it, so the window drags from beside the lights; the control alone
/// takes the pointer.
fn lights_lane(state: AppState, inset: f64) -> impl IntoView {
    Stack::horizontal((
        Empty::new()
            .style(move |s| s.width(theme::lights_lane_width_for(state.full_screen.get()) - inset)),
        toggle_button(state),
    ))
    .style(|s| s.items_center().flex_shrink(0.0_f32).pointer_events_none())
}

/// Keep the two toggles aligned as the drawer's edge crosses the button.
/// The drawer covers the part of this one that is still in its strip.
pub fn pane_lights_lane(state: AppState) -> impl IntoView {
    let inset = theme::REVIEW_HEADER_PADDING;
    let hints = strip_hints(state);
    // Once the toggle and the 8pt gap before Back fit to the left
    // of the bar's padding, Back follows the drawer's edge.
    let room = Memo::new(move |_| {
        let mut width = TOGGLE_WIDTH;
        if hints.get().toggle && state.shortcut_hints.get() == crate::state::ShortcutHints::Visible
        {
            width += shortcut_overhang(Action::ToggleSidebar);
        }
        theme::lights_lane_width_for(state.full_screen.get()) + width + 8.0 - inset
    });
    lights_lane(state, inset).style(move |s| {
        let shown = state.sidebar_shown_width();
        s.margin_left(-shown)
            .apply_if(shown > 0.0 && !hints.get().toggle, without_shortcuts)
            .apply_if(shown > room.get(), |s| s.hide())
    })
}

/// `+`: the new-work view, as `Cmd-N` opens it.
fn new_work_button(state: AppState, backend: Rc<Backend>) -> impl IntoView {
    Container::new(with_shortcut_in_place(
        Action::NewWork,
        sidebar_glyph(SidebarIcon::Plus, theme::nav_muted).style(|s| s.size(16.0, 16.0)),
    ))
    .on_event_stop(el::Click, move |_, _| {
        crate::ui::new_work::open(state, &backend)
    })
    .debug_name("new work")
    .style(move |s| {
        let open = state.new_work.open.get();
        crate::ui::widgets::clickable(s)
            .height(26.0)
            .padding_horiz(5.0)
            .min_width(26.0)
            .items_center()
            .justify_center()
            .border_radius(8.0)
            .pointer_events_auto()
            .apply_if(open, |s| s.background(theme::nav_selected()))
            .hover(|s| s.background(theme::nav_hover()))
    })
}

/// Show or hide the drawer. The same glyph either way, as the system's
/// sidebar toggle is: it names the drawer, not the direction.
fn toggle_button(state: AppState) -> impl IntoView {
    Container::new(with_shortcut_in_place(
        Action::ToggleSidebar,
        sidebar_glyph(SidebarIcon::Drawer, theme::nav_muted).style(|s| s.size(16.0, 16.0)),
    ))
    .on_event_stop(el::Click, move |_, _| state.toggle_sidebar())
    .debug_name("drawer toggle")
    .style(|s| {
        crate::ui::widgets::clickable(s)
            .height(26.0)
            .padding_horiz(5.0)
            .min_width(TOGGLE_WIDTH)
            .items_center()
            .justify_center()
            .border_radius(8.0)
            .pointer_events_auto()
            .hover(|s| s.background(theme::nav_hover()))
    })
}

/// Leave room for the four footer buttons beside the environment switch.
pub(super) fn compact_footer(state: AppState) -> bool {
    state.sidebar_width.get() < 380.0
}

/// The footer holds the environment switch, any pending update, bug reports,
/// plan usage, Agents and settings.
fn footer(state: AppState, backend: Rc<Backend>) -> impl IntoView {
    let controls = match state.review.get_untracked() {
        Some(review) => Stack::horizontal((
            crate::ui::feedback::button(state, review, backend.clone()),
            crate::ui::usage::button(state, review, backend.clone()),
            crate::ui::agents::button(state, review),
        ))
        .style(|s| s.items_center().gap(4.0))
        .into_any(),
        None => Empty::new().style(|s| s.hide()).into_any(),
    };
    // An update waiting for a restart takes the login's place.
    let updating = Memo::new(move |_| state.update.with(|u| *u != UpdateStatus::Current));
    let connecting =
        Memo::new(move |_| super::link::placement(state) == Some(super::link::Placement::Footer));
    let update = dyn_container(
        move || updating.get(),
        move |updating| {
            if updating {
                crate::ui::update::button(state, backend.clone()).into_any()
            } else {
                Empty::new().into_any()
            }
        },
    )
    .style(move |s| {
        s.items_center()
            .min_width(0.0)
            .margin_left(4.0)
            .apply_if(!updating.get(), |s| s.hide())
    });
    Stack::horizontal((
        environment_switch(state, updating, connecting),
        dyn_container(
            move || connecting.get(),
            move |show| {
                if show {
                    super::link::button(state, updating).into_any()
                } else {
                    Empty::new().into_any()
                }
            },
        )
        .style(move |s| {
            s.flex_shrink(0.0_f32)
                .apply_if(!connecting.get(), |s| s.hide())
        }),
        update,
        Empty::new().style(|s| s.flex_grow(1.0_f32).min_width(8.0)),
        Stack::horizontal((controls, settings_button(state)))
            .style(|s| s.items_center().gap(4.0).flex_shrink(0.0_f32)),
    ))
    .debug_name("drawer footer")
    .style(|s| {
        s.items_center()
            .width_full()
            .height(theme::BOTTOM_BAR_HEIGHT)
            // The switch's own padding brings its face to the gutter.
            .padding_left(theme::NAV_GUTTER - SWITCH_PADDING)
            .padding_right(theme::NAV_GUTTER)
            .flex_shrink(0.0_f32)
            .border_top(theme::BOTTOM_BAR_BORDER)
            .border_color(theme::nav_divider())
    })
}

/// How far the environment switch's lit ground reaches past its face.
const SWITCH_PADDING: f64 = 4.0;

/// Who is signed in to GitHub in the window's environment, with the
/// host tag beside the login: the face and login are the environment's,
/// so the three are one button, and its menu moves the window to another
/// environment. While an update waits, only the face is left of it.
fn environment_switch(
    state: AppState,
    updating: Memo<bool>,
    connecting: Memo<bool>,
) -> impl IntoView {
    let login = floem::reactive::Memo::new(move |_| {
        state.current_viewer().map(|v| v.0).unwrap_or_default()
    });
    let viewer_face = floem::reactive::Memo::new(move |_| {
        let entry = state
            .current_viewer()
            .and_then(|(_, url)| state.current_viewer_avatar(&url));
        let radius = crate::ui::widgets::avatar_radius(
            22.0,
            entry.as_ref().is_some_and(|avatar| avatar.is_app_avatar),
        );
        (
            radius,
            entry.map(|avatar| crate::ui::widgets::AvatarBytes(avatar.bytes)),
        )
    });
    // The face is built once, and the viewer can arrive after it: the
    // initial follows the login.
    let face = dyn_container(
        move || login.get(),
        move |login| crate::ui::widgets::avatar_from_memo(viewer_face, 22.0, login).into_any(),
    )
    .style(|s| s.flex_shrink(0.0_f32));
    let environment = move || {
        state
            .place
            .with(|place| place.host())
            .map(|host| crate::windows::host_tag(&host))
            .unwrap_or_else(|| perch_engine::host::HERE_FIRST.into())
    };
    let names = Stack::horizontal((
        Label::derived(move || login.get())
            .debug_name("window-login")
            .style(move |s| {
                s.font_size(theme::TEXT_BODY)
                    .color(theme::nav_fg())
                    .text_ellipsis()
                    .min_width(0.0)
                    .max_width_full()
                    // Keep the host legible when space is tight. The avatar
                    // and switch menu still identify the account.
                    .apply_if(
                        login.with(String::is_empty) || connecting.get() || compact_footer(state),
                        |s| s.hide(),
                    )
            }),
        Label::derived(environment)
            .debug_name("window-environment-name")
            .style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .font_family(theme::CODE_FONT_STACK.to_string())
                    .color(theme::nav_fg())
                    .background(theme::badge_bg())
                    .padding_horiz(5.0)
                    .padding_vert(2.0)
                    .border_radius(4.0)
                    .text_ellipsis()
                    .min_width(0.0)
                    .max_width_full()
            }),
    ))
    .style(move |s| {
        s.items_center()
            .gap(6.0)
            .min_width(0.0)
            .flex_shrink(1.0_f32)
            .apply_if(updating.get(), |s| s.hide())
    });
    let switch = Stack::horizontal((
        face,
        names,
        sidebar_glyph(SidebarIcon::ChevronDown, theme::nav_muted)
            .style(|s| s.size(12.0, 12.0).flex_shrink(0.0_f32)),
    ));
    let id = switch.view_id();
    let switch = switch
        .dropdown(move || environment_menu(state, Some(id)))
        .debug_name("window-environment")
        .style(|s| {
            crate::ui::widgets::clickable(s)
                .items_center()
                .gap(8.0)
                .min_width(0.0)
                .flex_shrink(1.0_f32)
                .padding(SWITCH_PADDING)
                .padding_right(6.0)
                .border_radius(8.0)
                .pointer_events_auto()
                .keyboard_navigable()
                .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
                .hover(|s| s.background(theme::nav_hover()))
        });
    crate::review::cards::tip(switch, "Switch environment".to_string())
        .style(|s| s.min_width(0.0).flex_shrink(1.0_f32))
}

/// The environments the window can be in, the one it is in checked and
/// who is signed in to GitHub at the end of each whose engine runs, then
/// the way to a host not yet connected to: Settings, where one is typed.
/// A host no window has open can be taken out of the list. The File
/// menu lists them too. `opener` gets the keyboard back when Settings,
/// opened from here, shuts.
pub(crate) fn environment_menu(state: AppState, opener: Option<floem::ViewId>) -> Menu {
    let mut menu = Menu::new();
    for choice in crate::windows::environments(state) {
        let label = choice
            .host
            .clone()
            .unwrap_or_else(|| perch_engine::host::HERE_FIRST.into());
        menu = menu.item(label, |item| {
            let host = choice.host.clone();
            let item = item
                .checked(choice.current)
                .action(move || crate::windows::switch_environment(state, host.clone()));
            let item = match choice.login {
                Some(login) => item.detail(login),
                None => item,
            };
            match choice.host.filter(|_| choice.forgettable) {
                Some(host) => item.removable(move || crate::windows::forget_host(&host)),
                None => item,
            }
        });
    }
    menu.separator().item("Connect to SSH host…", |item| {
        item.action(move || {
            crate::ui::settings::show_section(state, crate::ui::settings::Section::Environment);
            crate::ui::settings::show(state, opener);
        })
    })
}

/// The gear at the footer's end: Settings, as the Perch menu's
/// Settings… and Cmd-, open it.
fn settings_button(state: AppState) -> impl IntoView {
    let button = Container::new(
        sidebar_glyph(SidebarIcon::Gear, theme::nav_muted).style(|s| s.pointer_events_none()),
    );
    let id = button.view_id();
    let button = button
        .on_event_stop(el::Click, move |_, _| {
            crate::ui::settings::show(state, Some(id))
        })
        .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
            if matches!(key.code, Code::Enter | Code::Space) {
                crate::ui::settings::show(state, Some(id));
                EventPropagation::Stop
            } else {
                EventPropagation::Continue
            }
        })
        .style(move |s| footer_button(s, state.settings.open.get()))
        .debug_name("settings-button");
    crate::review::cards::tip(button, "Settings".to_string())
}

const FOOTER_BUTTON: f64 = 26.0;

/// A button in the footer, in the drawer's own look, as the drawer
/// control and `+` are, lit while what it opens is up.
pub(crate) fn footer_button(s: floem::style::Style, open: bool) -> floem::style::Style {
    crate::ui::widgets::clickable(s)
        .size(FOOTER_BUTTON, FOOTER_BUTTON)
        .items_center()
        .justify_center()
        .border_radius(8.0)
        .keyboard_navigable()
        .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
        .hover(|s| s.background(theme::nav_hover()))
        .apply_if(open, |s| s.background(theme::nav_selected()))
}

/// Where a footer button's popover hangs: six points over the footer's
/// line, left edges aligned, out over the main pane. The bar's dropdowns
/// hang the same way upside down, under their buttons, right edges
/// aligned.
pub(crate) fn footer_popover(s: floem::style::Style) -> floem::style::Style {
    // The button is centered in the space below the divider.
    let below = (theme::BOTTOM_BAR_HEIGHT - theme::BOTTOM_BAR_BORDER - FOOTER_BUTTON) / 2.0;
    s.position(floem::style::Position::Absolute)
        .inset_bottom(theme::BOTTOM_BAR_HEIGHT - below + 6.0)
        .inset_left(0.0)
        .z_index(100)
}

/// How tall a footer popover can stand, `most` at the tallest: from just
/// over the footer up to the bar's line, so a short window never pushes
/// it over the traffic lights.
pub(crate) fn footer_popover_room(state: AppState, most: f64) -> f64 {
    let height = state.window_height.get();
    if height <= 0.0 {
        return most;
    }
    // Leave six points clear of both the title bar and the footer.
    most.min(height - theme::TITLEBAR_HEIGHT - theme::BOTTOM_BAR_HEIGHT - 12.0)
        .max(160.0)
}

// ---------------------------------------------------------------------
// The item navigation
// ---------------------------------------------------------------------

fn items_nav(state: AppState, backend: Rc<Backend>, on_open: OpenItem) -> impl IntoView {
    Stack::vertical((
        search_row(state, backend.clone()),
        item_list(state, backend, on_open),
    ))
    .style(|s| s.size_full().flex_col())
}

pub(crate) fn tab_action(tab: SidebarTab) -> Action {
    match tab {
        SidebarTab::Inbox => Action::Inbox,
        SidebarTab::Worktrees => Action::Worktrees,
        SidebarTab::Browse => Action::Browse,
    }
}

/// Inbox, Worktrees and Browse. Selection uses the same persistence path
/// as the filter menu, so changing tabs leaves the other filters intact.
/// Clicking the tab that is already shown slides the drawer shut.
fn scope_tabs(state: AppState) -> impl IntoView {
    dyn_stack(
        || SidebarTab::ALL,
        |tab| tab.label(),
        move |tab| {
            Button::new(with_shortcut_hint(tab_action(tab), Label::new(tab.label())))
                .action(move || show_tab(state, tab))
                .debug_name(format!("tab:{}", tab.label()))
                .style(move |s| {
                    let selected = state.item_filters.with(|f| f.tab == tab);
                    crate::ui::widgets::clickable(s)
                        .height(31.0)
                        .padding_horiz(TAB_PADDING)
                        .padding_vert(0.0)
                        .border(0.0)
                        .border_radius(10.0)
                        .font_size(theme::TEXT_META)
                        .color(if selected {
                            theme::nav_fg()
                        } else {
                            theme::nav_muted()
                        })
                        .background(if selected {
                            theme::nav_selected()
                        } else {
                            theme::nav_canvas()
                        })
                        .flex_shrink(0.0_f32)
                        .hover(|s| s.background(theme::nav_hover()))
                        .focus_visible(|s| {
                            s.outline(2.0).outline_color(theme::nav_control_border())
                        })
                })
        },
    )
    .style(|s| s.flex_row().items_center().gap(2.0).flex_shrink(0.0_f32))
}

pub(crate) fn set_filters(state: AppState, edit: impl FnOnce(&mut crate::items::ItemFilters)) {
    state.item_filters.update(edit);
    state.pending_meta.set(Some((
        "item_filters".into(),
        state.item_filters.get_untracked().to_meta(),
    )));
}

/// Show `tab` in the drawer, opening the drawer when it is shut. When the
/// drawer is already open on `tab`, slide it shut instead.
pub(crate) fn show_tab(state: AppState, tab: SidebarTab) {
    if state.item_filters.with_untracked(|f| f.tab) == tab {
        state.toggle_sidebar();
        return;
    }
    set_filters(state, move |f| f.tab = tab);
    if !state.sidebar_open.get_untracked() {
        state.show_sidebar(true);
    }
}

/// A sidebar destination, including the notification that led to it.
#[derive(Clone)]
pub(crate) enum Row {
    Thread(Box<perch_core::Thread>),
    Item(Box<Item>),
    Hit(perch_core::SubjectKey),
}

impl Row {
    pub(super) fn new_window_entry(
        self,
        state: AppState,
        entry: super::menu::Item,
    ) -> super::menu::Item {
        entry
            .icon(SidebarIcon::NewWindow)
            .action(move || crate::windows::open_row(state, self.clone()))
    }

    pub(super) fn new_window_menu(self, state: AppState, menu: Menu) -> Menu {
        menu.item("Open in New Window", |entry| {
            self.new_window_entry(state, entry)
        })
    }

    /// A new window always opens the requested item here, even when
    /// another window already shows it.
    pub(crate) fn open(
        &self,
        state: AppState,
        review: ReviewState,
        backend: &Backend,
        source: super::ItemOpen,
    ) {
        match self {
            Row::Thread(thread) => super::notifications::open_thread(state, backend, thread),
            Row::Item(item) => super::open_item(state, review, backend, item, source),
            Row::Hit(hit) => super::browse::open_hit(
                state,
                backend,
                &hit.repo,
                hit.kind,
                hit.number,
                super::OpenIn::Here,
            ),
        }
    }

    fn key(&self) -> String {
        match self {
            Row::Thread(thread) => format!("thread:{}", thread.id),
            Row::Item(item) => format!("item:{}", item.id),
            Row::Hit(hit) => format!(
                "hit:{}:{}:{}",
                hit.repo.canonical(),
                hit.kind.column(),
                hit.number
            ),
        }
    }

    /// Whether the main pane has the row open, or is opening it.
    fn is_open(&self, state: AppState, review: ReviewState) -> bool {
        match self {
            Row::Thread(thread) => state.is_viewing_thread(thread),
            Row::Item(item) => state
                .open_item
                .with_untracked(|open| open.as_deref() == Some(item.id.as_str())),
            Row::Hit(hit) => review.item.with_untracked(|open| {
                open.as_ref()
                    .and_then(|item| item.subject.as_ref())
                    .is_some_and(|subject| {
                        subject.repo() == &hit.repo
                            && subject.kind() == hit.kind
                            && subject.number() == hit.number
                    })
            }),
        }
    }
}

/// Open the row after the open one in the list the drawer shows, or the
/// one before it, as a click on it does; the first row while none is
/// open. A notification that opens in the browser is passed over, as
/// there would be no open row to go on from. False at either end, or
/// with the drawer shut and no row to click.
pub(crate) fn step(
    state: AppState,
    review: ReviewState,
    backend: &Rc<Backend>,
    forward: bool,
) -> bool {
    if !state.sidebar_open.get_untracked() {
        return false;
    }
    let tab = state.item_filters.with_untracked(|f| f.tab);
    let rows: Vec<Row> = floem::reactive::Effect::untrack(|| match tab {
        SidebarTab::Inbox => state
            .visible_inbox()
            .into_iter()
            .filter_map(|row| match row {
                crate::inbox::InboxRow::Thread(thread) => {
                    crate::ui::notifications::opens_inside(state, &thread)
                        .then(|| Row::Thread(Box::new(thread)))
                }
                crate::inbox::InboxRow::Local { item, .. } => Some(Row::Item(Box::new(item))),
            })
            .collect(),
        SidebarTab::Worktrees => state
            .visible_items()
            .into_iter()
            .map(|item| Row::Item(Box::new(item)))
            .collect(),
        SidebarTab::Browse => crate::ui::browse::visible_hits(state)
            .into_iter()
            .map(|hit| Row::Hit(perch_core::SubjectKey::new(hit.repo, hit.kind, hit.number)))
            .collect(),
    });
    // While a notification opens the pane has no item yet: the row it
    // is for is the one last stepped to.
    let at = rows
        .iter()
        .position(|row| row.is_open(state, review))
        .or_else(|| {
            let stepped = state.stepped_to.get_untracked()?;
            let opening =
                review.opening.get_untracked() && review.item.with_untracked(Option::is_none);
            opening
                .then(|| rows.iter().position(|row| row.key() == stepped))
                .flatten()
        });
    let next = match at {
        Some(at) if forward => Some(at + 1),
        Some(at) => at.checked_sub(1),
        None => Some(0),
    };
    let Some(row) = next.and_then(|next| rows.get(next)) else {
        return false;
    };
    state.stepped_to.set(Some(row.key()));
    row.open(state, review, backend, super::ItemOpen::Row);
    true
}

/// The search box and the filter button. On Browse, Enter opens what the
/// box holds when Open… would read it.
fn search_row(state: AppState, backend: Rc<Backend>) -> impl IntoView {
    use floem::style::Position;

    let menu_backend = backend.clone();
    let input = TextInput::new(state.item_query)
        .debug_name("sidebar search")
        .on_event_cont(el::FocusGained, move |_, _| state.search_focused.set(true))
        .on_event_cont(el::FocusLost, move |_, _| state.search_focused.set(false))
        .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
            let enter =
                matches!(key.code, Code::Enter | Code::NumpadEnter) && key.modifiers.is_empty();
            let browsing = state
                .item_filters
                .with_untracked(|f| f.tab == SidebarTab::Browse);
            let text = state.item_query.get_untracked();
            let hosts = state.configured_forge_hosts();
            if enter && browsing && crate::reference::parse(&text, &hosts).is_some() {
                crate::ui::open_box::open_from_search(state, &backend, &text, super::OpenIn::Here);
                return EventPropagation::Stop;
            }
            EventPropagation::Continue
        })
        .style(|s| {
            s.width_full()
                .min_width(0.0)
                .height(theme::NAV_CONTROL_HEIGHT)
                .font_size(theme::TEXT_BODY)
                // The glyph takes the left padding, and the text starts at
                // the same optical inset as the item titles below it.
                .padding_left(34.0)
                // Room for the clear button, so text never runs under it.
                .padding_right(32.0)
                .background(theme::nav_canvas())
                .border(1.0)
                .border_color(theme::nav_control_border())
                .border_radius(theme::NAV_CONTROL_RADIUS)
                .focus(|s| s.border_color(theme::nav_muted()))
        });
    let id = input.view_id();
    state.search_box.set(Some(id));
    // Cmd-1 with the drawer shut asked for the keyboard before this box
    // existed; it is taken once the box is in the tree.
    let input = input.on_event_cont(el::UpdatePhaseLayout, move |_, _| {
        if state.focus_search.get_untracked() {
            state.focus_search.set(false);
            id.request_focus();
        }
    });
    // The glyph is laid over the box rather than beside the text, the way
    // the filter button's is, and lets the pointer through: a click on it
    // is a click in the box.
    let glyph = sidebar_glyph(SidebarIcon::Search, theme::nav_subtle).style(|s| {
        s.size(15.0, 15.0)
            .position(Position::Absolute)
            .inset_left(10.0)
            .pointer_events_none()
    });
    // Shown once there is something to clear. Emptying the box leaves the
    // keyboard in it, ready for the next query.
    let clear = Container::new(
        sidebar_glyph(SidebarIcon::Clear, theme::nav_subtle)
            .style(|s| s.size(15.0, 15.0).pointer_events_none()),
    )
    .on_event_stop(el::Click, move |_, _| {
        state.item_query.set(String::new());
        id.request_focus();
    })
    .debug_name("sidebar search clear")
    .style(move |s| {
        crate::ui::widgets::clickable(s)
            .size(22.0, 22.0)
            .items_center()
            .justify_center()
            .border_radius(11.0)
            .position(Position::Absolute)
            .inset_right(6.0)
            .hover(|s| s.background(theme::nav_hover()))
            .apply_if(state.item_query.with(String::is_empty), |s| s.hide())
    });
    // The placeholder names the list the box searches, which the filter
    // menu picks. The input's own is fixed once it is built, so this one
    // is laid over the box as the glyph is, at the text's inset: the
    // border and the padding.
    let placeholder = Label::derived(move || {
        format!("Search {}", state.effective_sidebar_filters().view_label())
    })
    .debug_name("sidebar search placeholder")
    .style(move |s| {
        s.position(Position::Absolute)
            .inset_left(35.0)
            .inset_right(32.0)
            .font_size(theme::TEXT_BODY)
            .color(theme::nav_subtle())
            .text_ellipsis()
            .min_width(0.0)
            .selectable(false)
            .pointer_events_none()
            .apply_if(state.item_query.with(|q| !q.is_empty()), |s| s.hide())
    });
    let search_box = Stack::horizontal((input, placeholder, glyph, clear))
        .style(|s| s.items_center().flex_grow(1.0_f32).min_width(0.0));

    Stack::horizontal((search_box, filter_button(state, menu_backend))).style(|s| {
        s.items_center()
            .width_full()
            .gap(8.0)
            .padding_horiz(theme::NAV_GUTTER)
            .padding_top(16.0)
    })
}

/// The filter menu, in the shape of a settings menu, on every tab: View,
/// then what the list is narrowed to, then Sort By, then what is shown and
/// done. A section is left out only where it cannot apply.
fn filter_button(state: AppState, backend: Rc<Backend>) -> impl IntoView {
    // Anything the current list is narrowed or ordered by lights the
    // button.
    let narrowed =
        floem::reactive::Memo::new(move |_| state.effective_sidebar_filters().narrowed());
    // The menu is on the button, and a click lands on the deepest view
    // under the pointer, so the glyph lets the click through.
    Container::new(
        sidebar_glyph(SidebarIcon::Filter, move || {
            if narrowed.get() {
                theme::accent()
            } else {
                theme::nav_muted()
            }
        })
        .style(|s| s.size(14.0, 14.0).pointer_events_none()),
    )
    .dropdown(move || match state.item_filters.with_untracked(|f| f.tab) {
        SidebarTab::Inbox => inbox_menu(state, backend.clone()),
        SidebarTab::Worktrees => worktree_menu(state),
        SidebarTab::Browse => browse_menu(state),
    })
    .debug_name("sidebar filter")
    .style(move |s| {
        crate::ui::widgets::clickable(s)
            .size(32.0, 32.0)
            .items_center()
            .justify_center()
            .background(if narrowed.get() {
                theme::nav_selected_pressed()
            } else {
                theme::nav_selected()
            })
            .border(0.0)
            .border_radius(16.0)
            .hover(|s| s.background(theme::nav_selected_pressed()))
    })
}

/// One writer, so every change lands in the meta table the same way.
type SetFilters = Rc<dyn Fn(Box<dyn FnOnce(&mut ItemFilters)>)>;

fn setter(state: AppState) -> SetFilters {
    Rc::new(move |edit: Box<dyn FnOnce(&mut ItemFilters)>| set_filters(state, edit))
}

/// View: the lists the tab can show, the current one checked.
fn view_submenu<V: Copy + PartialEq + std::fmt::Display + 'static>(
    menu: Menu,
    icon: SidebarIcon,
    views: &[V],
    current: V,
    set: SetFilters,
    pick: fn(&mut ItemFilters, V),
) -> Menu {
    let views = views.to_vec();
    menu.submenu("View", move |sub| {
        view_items(sub.icon(icon), &views, current, set, pick)
    })
}

/// One group of View's choices, the current one checked.
fn view_items<V: Copy + PartialEq + std::fmt::Display + 'static>(
    mut sub: Menu,
    views: &[V],
    current: V,
    set: SetFilters,
    pick: fn(&mut ItemFilters, V),
) -> Menu {
    for &view in views {
        let set = set.clone();
        sub = sub.item(view.to_string(), move |item| {
            item.checked(view == current)
                .action(move || set(Box::new(move |f| pick(f, view))))
        });
    }
    sub
}

/// Repository, shared by the tabs: every one the tab can show, and the
/// one picked even when nothing of it is left, so it can be cleared.
fn repository_submenu(
    menu: Menu,
    current: Option<RepoKey>,
    repositories: Vec<RepoKey>,
    set: SetFilters,
) -> Menu {
    let mut seen = std::collections::HashSet::new();
    let mut choices: Vec<_> = repositories
        .into_iter()
        .chain(current.clone())
        .filter(|key| seen.insert(key.clone()))
        .collect();
    choices.sort_by_cached_key(|r| r.display_name().to_lowercase());
    menu.submenu("Repository", move |mut sub| {
        sub = sub.icon(SidebarIcon::Repository);
        let all = set.clone();
        let all_selected = current.is_none();
        sub = sub.item("All repositories", move |item| {
            item.checked(all_selected)
                .action(move || all(Box::new(|f| f.repository = None)))
        });
        sub = sub.separator();
        for repo in &choices {
            let set = set.clone();
            let selected = current.as_ref() == Some(repo);
            let label = repo.display_name().to_owned();
            let repo = repo.clone();
            sub = sub.item(label, move |item| {
                item.checked(selected).action(move || {
                    let repo = repo.clone();
                    set(Box::new(move |f| f.repository = Some(repo)))
                })
            });
        }
        sub
    })
}

/// State: Any, Open, or Merged or Closed.
fn state_submenu(
    menu: Menu,
    current: StateFilter,
    set: SetFilters,
    pick: fn(&mut ItemFilters, StateFilter),
) -> Menu {
    menu.submenu("State", move |mut sub| {
        sub = sub.icon(SidebarIcon::Issue);
        for value in StateFilter::ALL {
            let set = set.clone();
            sub = sub.item(value.label(), move |item| {
                item.checked(value == current)
                    .action(move || set(Box::new(move |f| pick(f, value))))
            });
        }
        sub
    })
}

/// Sort By: the orders the list can take, then the direction under them.
/// With one order there is nothing to pick but the direction.
fn sort_submenu(
    menu: Menu,
    sorts: &'static [ItemSort],
    current: Order,
    set: SetFilters,
    pick: fn(&mut ItemFilters, Order),
) -> Menu {
    menu.submenu("Sort By", move |mut sub| {
        sub = sub.icon(SidebarIcon::Sort);
        if sorts.len() > 1 {
            for &sort in sorts {
                let set = set.clone();
                sub = sub.item(sort.label(), move |item| {
                    item.checked(sort == current.sort)
                        .action(move || set(Box::new(move |f| pick(f, Order { sort, ..current }))))
                });
            }
            sub = sub.separator();
        }
        for direction in Direction::ALL {
            let set = set.clone();
            sub = sub.item(direction.label(), move |item| {
                item.checked(direction == current.direction)
                    .action(move || {
                        set(Box::new(move |f| {
                            pick(
                                f,
                                Order {
                                    direction,
                                    ..current
                                },
                            )
                        }))
                    })
            });
        }
        sub
    })
}

/// A setting that is on or off, checked when on.
fn toggle(
    menu: Menu,
    label: &str,
    icon: SidebarIcon,
    on: bool,
    set: SetFilters,
    flip: fn(&mut ItemFilters),
) -> Menu {
    menu.item(label, move |item| {
        item.icon(icon)
            .checked(on)
            .action(move || set(Box::new(flip)))
    })
}

/// Inbox's menu.
fn inbox_menu(state: AppState, backend: Rc<Backend>) -> Menu {
    let f = state.item_filters.get_untracked();
    let set = setter(state);

    // View is two choices, as Sort By is: the list, then whose threads
    // in it, as Browse's View offers.
    let (view, whose, views) = (f.inbox.view, f.inbox.whose, set.clone());
    let mut menu = Menu::new().submenu("View", move |sub| {
        let sub = view_items(
            sub.icon(SidebarIcon::Inbox),
            &InboxView::ALL,
            view,
            views.clone(),
            |f, view| f.inbox.view = view,
        );
        view_items(
            sub.separator(),
            &BrowseView::ALL,
            whose,
            views,
            |f, whose| f.inbox.whose = whose,
        )
    });
    menu = menu.separator();
    let repositories = floem::reactive::Effect::untrack(|| {
        crate::inbox::row_repository_options(&state.inbox_rows(f.inbox.view))
    });
    menu = repository_submenu(menu, f.repository.clone(), repositories, set.clone());

    let kinds = set.clone();
    let current = f.inbox.kind;
    let change_plural = match &f.repository {
        Some(repo) => state
            .forge_kind_for_repo(repo)
            .map(perch_core::ForgeKind::change_request_plural_title)
            .unwrap_or("Pull Requests"),
        None => state.forges.with_untracked(|forges| {
            let mut connected = forges
                .iter()
                .filter(|forge| {
                    !forge.kind.is_local()
                        && matches!(
                            forge.auth_status,
                            perch_forge::ForgeAuthStatus::Connected { .. }
                        )
                })
                .map(|forge| forge.kind.change_request_plural_title());
            let Some(first) = connected.next() else {
                return "Pull Requests";
            };
            if connected.all(|label| label == first) {
                first
            } else {
                "Pull Requests"
            }
        }),
    };
    menu = menu.submenu("Type", move |mut sub| {
        use perch_core::ItemKind;
        sub = sub.icon(SidebarIcon::Filter);
        for (label, kind) in [
            ("Any", None),
            (change_plural, Some(ItemKind::PullRequest)),
            ("Issues", Some(ItemKind::Issue)),
        ] {
            let set = kinds.clone();
            sub = sub.item(label, move |item| {
                item.checked(kind == current)
                    .action(move || set(Box::new(move |f| f.inbox.kind = kind)))
            });
        }
        sub
    });
    menu = state_submenu(menu, f.inbox.state, set.clone(), |f, value| {
        f.inbox.state = value
    });
    menu = menu.separator();
    let order = Order {
        sort: ItemSort::LastActivity,
        direction: f.inbox.direction,
    };
    menu = sort_submenu(menu, &[], order, set.clone(), |f, order| {
        f.inbox.direction = order.direction
    });
    if state.inbox_has_read_state(f.repository.as_ref()) {
        menu = toggle(
            menu.separator(),
            "Unread Only",
            SidebarIcon::Unread,
            f.inbox.unread_only,
            set,
            |f| f.inbox.unread_only = !f.inbox.unread_only,
        );
    }
    menu = menu.separator();
    bulk_item(menu, state, backend, f.inbox.view)
}

/// Mark N Done over the rows the inbox is showing, or on Done and Snoozed
/// Move N to Inbox, as each row's own action does there.
fn bulk_item(menu: Menu, state: AppState, backend: Rc<Backend>, view: InboxView) -> Menu {
    let mut shown = state.visible_inbox();
    if !view.is_put_away() {
        shown.retain(|row| {
            row.thread().is_none_or(|thread| {
                state.repo_supports(
                    &thread.repository.key,
                    perch_forge::ForgeCapabilities::NOTIFICATIONS,
                )
            })
        });
    }
    let n = shown.len();
    let label = if view.is_put_away() {
        format!("Move {n} to Inbox")
    } else {
        format!("Mark {n} Done")
    };
    menu.item(label, move |item| {
        item.icon(if view.is_put_away() {
            SidebarIcon::Undo
        } else {
            SidebarIcon::Check
        })
        .enabled(n > 0)
        .action(move || {
            if view.is_put_away() {
                for thread in shown.iter().filter_map(crate::inbox::InboxRow::thread) {
                    backend.restore_notification(&thread.id);
                }
            } else {
                crate::ui::notifications::done_all(state, &backend, &shown);
            }
        })
    })
}

/// Worktrees' menu. Each view keeps its own Sort By.
fn worktree_menu(state: AppState) -> Menu {
    let f = state.item_filters.get_untracked();
    let set = setter(state);
    let mut menu = view_submenu(
        Menu::new(),
        SidebarIcon::Branch,
        &WorktreeView::ALL,
        f.worktrees.view,
        set.clone(),
        |f, view| f.worktrees.view = view,
    );
    menu = menu.separator();
    let repositories = state.repos.with_untracked(|repos| {
        state
            .items
            .with_untracked(|items| crate::items::repository_options(repos, items))
    });
    menu = repository_submenu(menu, f.repository.clone(), repositories, set.clone());
    menu = state_submenu(menu, f.worktrees.state, set.clone(), |f, value| {
        f.worktrees.state = value
    });
    menu = menu.separator();
    menu = sort_submenu(
        menu,
        &ItemSort::ALL,
        f.worktrees.order(),
        set.clone(),
        |f, order| *f.worktrees.order_mut() = order,
    );
    menu = menu.separator();
    toggle(
        menu,
        "Unread Only",
        SidebarIcon::Unread,
        f.worktrees.unread_only,
        set,
        |f| f.worktrees.unread_only = !f.worktrees.unread_only,
    )
}

/// Browse's menu. Its Repository offers every repository on remote forges
/// Perch knows of; All searches the declared ones.
fn browse_menu(state: AppState) -> Menu {
    use perch_forge::ForgeCapabilities as Cap;
    let f = state.item_filters.get_untracked();
    let set = setter(state);
    let routing = state.forge_routing();
    let shown_view = state.effective_browse_view(&f);
    let view_choices: Vec<_> = BrowseView::ALL
        .into_iter()
        .filter(|&view| {
            view == shown_view || state.supports_browse_view(f.repository.as_ref(), view)
        })
        .collect();
    let mut menu = view_submenu(
        Menu::new(),
        SidebarIcon::Search,
        &view_choices,
        shown_view,
        set.clone(),
        |f, view| f.browse.view = view,
    );
    menu = menu.separator();
    let inbox: Vec<RepoKey> = InboxView::ALL
        .iter()
        .flat_map(|&view| {
            state
                .inbox_source(view)
                .with_untracked(|threads| crate::inbox::repository_options(threads))
        })
        .collect();
    let (repositories, declared_remote) = state.repos.with_untracked(|repos| {
        let declared = !crate::items::github_repositories(repos).is_empty();
        let options = state
            .items
            .with_untracked(|items| crate::items::browse_repository_options(repos, items, &inbox));
        (options, declared)
    });
    // An explicit list of declared repositories is also a valid search scope.
    let allow_all_repos = routing.any_forge_supports(Cap::BROWSE_ALL_REPOS) || declared_remote;
    menu = browse_repository_submenu(
        state,
        menu,
        f.repository.clone(),
        repositories,
        allow_all_repos,
        set.clone(),
    );
    menu = state_submenu(menu, f.browse.state, set.clone(), |f, value| {
        f.browse.state = value
    });
    menu = menu.separator();
    sort_submenu(menu, &ItemSort::BROWSE, f.browse.order, set, |f, order| {
        f.browse.order = order
    })
}

fn browse_repository_submenu(
    state: AppState,
    menu: Menu,
    current: Option<RepoKey>,
    repositories: Vec<RepoKey>,
    allow_all_repos: bool,
    set: SetFilters,
) -> Menu {
    let mut seen = std::collections::HashSet::new();
    let mut choices: Vec<_> = repositories
        .into_iter()
        .chain(current.clone())
        .filter(|key| seen.insert(key.clone()))
        .collect();
    choices.sort_by_cached_key(|r| r.display_name().to_lowercase());
    menu.submenu("Repository", move |mut sub| {
        sub = sub.icon(SidebarIcon::Repository);
        let all = set.clone();
        let all_selected = current.is_none();
        sub = sub.item("All repositories", move |item| {
            item.enabled(allow_all_repos)
                .checked(all_selected)
                .action(move || {
                    all(Box::new(move |f| {
                        f.repository = None;
                    }))
                })
        });
        if state
            .repos
            .with_untracked(|repos| repos.iter().all(|r| r.identity.is_local()))
        {
            sub = sub
                .separator()
                .item("Add a repository in Settings", move |item| {
                    item.icon(SidebarIcon::Plus)
                        .action(move || super::browse::open_repository_settings(state))
                });
        }
        if choices.is_empty() {
            return sub;
        }
        sub = sub.separator();
        for repo in &choices {
            let set = set.clone();
            let selected = current.as_ref() == Some(repo);
            let label = repo.display_name().to_owned();
            let repo = repo.clone();
            sub = sub.item(label, move |item| {
                item.checked(selected).action(move || {
                    let repo = repo.clone();
                    set(Box::new(move |f| {
                        f.repository = Some(repo);
                    }))
                })
            });
        }
        sub
    })
}

/// Inbox is GitHub's ordered thread list. Worktrees' views are over
/// Perch's local items; Browse's are GitHub's searches.
///
/// A poll that would move the rows is held back, and the pill over the
/// list says so until the reader asks for it.
fn item_list(state: AppState, backend: Rc<Backend>, on_open: OpenItem) -> impl IntoView {
    // A memo: every filter change writes the filters, and a container
    // keyed on the signal would build its list again on each.
    let tab = floem::reactive::Memo::new(move |_| state.item_filters.with(|filters| filters.tab));
    let news = floem::reactive::Memo::new(move |_| state.held_back_news());
    Stack::vertical((
        dyn_container(
            move || tab.get(),
            move |tab| match tab {
                SidebarTab::Inbox => crate::ui::notifications::notification_list(
                    state,
                    backend.clone(),
                    on_open.clone(),
                )
                .into_any(),
                SidebarTab::Worktrees => {
                    local_item_list(state, backend.clone(), on_open.clone()).into_any()
                }
                SidebarTab::Browse => crate::ui::browse::browse(state, backend.clone()).into_any(),
            },
        )
        .style(|s| s.width_full().flex_grow(1.0_f32).min_height(0.0)),
        crate::ui::widgets::news_pill(
            move || news.get().unwrap_or_default(),
            move || news.with(Option::is_some),
            move || state.show_held_back(),
        ),
    ))
    .style(|s| {
        s.flex_col()
            .width_full()
            .flex_grow(1.0_f32)
            .min_height(0.0)
            .position(floem::style::Position::Relative)
    })
}

/// Worktrees' scrolling list, for either view. Pinned rows come first,
/// with a rule between them and the rest, and no heading.
fn local_item_list(state: AppState, backend: Rc<Backend>, on_open: OpenItem) -> impl IntoView {
    let agents = AgentActivity::new(state);
    // One list for the empty message and the rows. A memo, so a write
    // that leaves the view's rows as they were diffs nothing. The rows
    // are keyed on the whole item: a row draws most of it. Both views
    // put every pinned row first, so the two groups share one `Arc<Vec<Item>>`
    // via slices without cloning the entire item list per memo.
    let visible: Memo<Arc<Vec<Item>>> = Memo::new(move |_| Arc::new(state.visible_items()));
    let pinned: Memo<ItemSlice> = Memo::new(move |_| {
        let items = visible.get();
        let split = items.iter().take_while(|i| i.is_pinned()).count();
        ItemSlice {
            items,
            range: 0..split,
        }
    });
    let unpinned: Memo<ItemSlice> = Memo::new(move |_| {
        let items = visible.get();
        let split = items.iter().take_while(|i| i.is_pinned()).count();
        let len = items.len();
        ItemSlice {
            items,
            range: split..len,
        }
    });
    let virtualize_unpinned = Memo::new(move |_| {
        unpinned.with(|items| items.len() > 24)
            && state.confirm_delete.with(Option::is_none)
            && state.confirm_loss.with(Option::is_none)
    });
    let empty_message = floem::reactive::Memo::new(move |_| {
        let view = state.item_filters.with(|f| f.worktrees.view);
        if !visible.with(|items| items.is_empty()) {
            None
        } else if state.item_query.with(|q| !q.trim().is_empty()) || has_rows_unnarrowed(state) {
            Some("No matching items")
        } else {
            Some(match view {
                WorktreeView::Worktrees => "No worktrees",
                WorktreeView::Recent => "Nothing opened yet",
            })
        }
    });
    Stack::vertical((
        dyn_container(
            move || empty_message.get(),
            |message| {
                if let Some(message) = message {
                    Label::new(message)
                        .style(|s| {
                            s.font_size(theme::TEXT_META)
                                .color(theme::nav_subtle())
                                .padding(24.0)
                        })
                        .into_any()
                } else {
                    Empty::new().into_any()
                }
            },
        ),
        item_rows(state, backend.clone(), on_open.clone(), pinned, agents),
        crate::ui::nav_row::pin_divider(move || {
            visible.with(|items| {
                items.first().is_some_and(Item::is_pinned)
                    && items.last().is_some_and(|item| !item.is_pinned())
            })
        }),
        dyn_container(
            move || virtualize_unpinned.get(),
            move |use_virtual| {
                if use_virtual {
                    virtual_item_rows(state, backend.clone(), on_open.clone(), unpinned, agents)
                        .into_any()
                } else {
                    item_rows(state, backend.clone(), on_open.clone(), unpinned, agents).into_any()
                }
            },
        )
        .style(|s| s.width_full()),
    ))
    .style(move |s| {
        // When virtualized, each row carries its 1px trailing gap inside
        // ROW_PITCH, so subtract that 1px from bottom padding to keep exact
        // total scrollable height.
        let bottom = if virtualize_unpinned.get() {
            16.0 - (ITEM_ROW_PITCH - theme::ROW_HEIGHT)
        } else {
            16.0
        };
        s.flex_col()
            .width_full()
            .padding_top(18.0)
            .padding_bottom(bottom)
    })
    .scroll()
    .style(|s| s.width_full().flex_grow(1.0_f32).min_height(0.0))
}

const ITEM_ROW_PITCH: f64 = theme::ROW_HEIGHT + 1.0;

#[derive(Clone)]
struct ItemSlice {
    items: Arc<Vec<Item>>,
    range: Range<usize>,
}

impl ItemSlice {
    fn len(&self) -> usize {
        self.range.len()
    }
}

impl PartialEq for ItemSlice {
    fn eq(&self, other: &Self) -> bool {
        (Arc::ptr_eq(&self.items, &other.items) && self.range == other.range)
            || self.items[self.range.clone()] == other.items[other.range.clone()]
    }
}

impl IntoIterator for ItemSlice {
    type Item = Item;
    type IntoIter = ItemSliceIter;

    fn into_iter(self) -> Self::IntoIter {
        ItemSliceIter {
            items: self.items,
            range: self.range,
        }
    }
}

struct ItemSliceIter {
    items: Arc<Vec<Item>>,
    range: Range<usize>,
}

impl Iterator for ItemSliceIter {
    type Item = Item;

    fn next(&mut self) -> Option<Self::Item> {
        let idx = self.range.next()?;
        Some(self.items[idx].clone())
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.range.size_hint()
    }
}

impl ExactSizeIterator for ItemSliceIter {}

impl VirtualVector<Item> for ItemSlice {
    fn total_len(&self) -> usize {
        self.range.len()
    }

    fn slice(&self, range: Range<usize>) -> impl Iterator<Item = Item> {
        let items = Arc::clone(&self.items);
        let start = self.range.start + range.start;
        let end = self.range.start + range.end;
        (start..end).map(move |i| items[i].clone())
    }
}

fn virtual_item_rows(
    state: AppState,
    backend: Rc<Backend>,
    on_open: OpenItem,
    items: Memo<ItemSlice>,
    agents: AgentActivity,
) -> impl IntoView {
    virtual_stack(
        move || items.get(),
        |item: &Item| item.clone(),
        move |item| {
            let row = item_row(state, backend.clone(), item, on_open.clone(), agents);
            Container::new(row).style(|s| {
                s.width_full()
                    .height(ITEM_ROW_PITCH)
                    .padding_bottom(ITEM_ROW_PITCH - theme::ROW_HEIGHT)
                    .flex_shrink(0.0_f32)
            })
        },
    )
    .item_size_fixed(|| ITEM_ROW_PITCH)
    .style(|s| s.flex_col().width_full())
}

/// One group of Worktrees' rows, keyed on the whole item.
fn item_rows(
    state: AppState,
    backend: Rc<Backend>,
    on_open: OpenItem,
    items: floem::reactive::Memo<ItemSlice>,
    agents: AgentActivity,
) -> impl IntoView {
    dyn_stack(
        move || items.get(),
        |item: &Item| item.clone(),
        move |item| item_row(state, backend.clone(), item, on_open.clone(), agents),
    )
    .style(|s| s.flex_col().width_full().gap(1.0))
}

/// Whether the view would list anything with the menu's narrowing taken
/// off: whether an empty list is the menu's doing.
fn has_rows_unnarrowed(state: AppState) -> bool {
    let mut filters = state.item_filters.get();
    filters.repository = None;
    filters.worktrees.state = StateFilter::Any;
    filters.worktrees.unread_only = false;
    filters.query.clear();
    state.items.with(|items| {
        !crate::items::local_items(items, &filters, &|_| false, &|repo| {
            state.forge_kind_for_repo(repo)
        })
        .is_empty()
    })
}

/// The strip along the panel's right edge that drags it wider or narrower.
///
/// Sits over the panel's border rather than beside it, so the layout does
/// not gain a gap. The new width is the pointer's distance from the panel's
/// left edge, which is the window's left edge: the lights lane is part of
/// the open drawer, not a rail beside it. No delta bookkeeping, so a fast
/// drag cannot drift.
pub fn resize_handle(state: AppState) -> impl IntoView {
    use floem::event::DragConfig;
    use floem::style::{CursorStyle, Position};

    Empty::new()
        .on_event_stop(el::PointerDown, |cx, e: &PointerButtonEvent| {
            if let Some(pointer) = e.pointer.pointer_id {
                if pointer.is_primary_pointer() {
                    cx.request_pointer_capture(pointer);
                }
            }
        })
        .on_event_stop(el::GainedPointerCapture, |cx, token| {
            // No ghost and no snap-back animation: this is a divider, not
            // a card being carried somewhere.
            cx.start_drag(
                *token,
                DragConfig {
                    threshold: 1.0,
                    animation_duration: std::time::Duration::ZERO,
                    easing: std::rc::Rc::new(floem::easing::Linear),
                    custom_data: None,
                    track_targets: false,
                },
                false,
            );
        })
        .on_event_stop(el::DragStart, move |_, _: &floem::event::DragStartEvent| {
            state.sidebar_resizing.set(true);
        })
        .on_event_stop(el::DragMove, move |cx, e: &floem::event::DragMoveEvent| {
            // The event arrives in the handle's own coordinates, and the
            // handle moves with the edge it drags, so measured from there
            // the pointer never gets far. Map it back to the window first.
            let point = cx.world_transform.inverse() * e.current_state.logical_point();
            let width = point
                .x
                .clamp(theme::SIDEBAR_MIN_WIDTH, theme::SIDEBAR_MAX_WIDTH);
            state.sidebar_width.set(width);
        })
        .on_event_stop(el::DragEnd, move |_, _: &floem::event::DragEndEvent| {
            state.sidebar_resizing.set(false);
        })
        .on_event_stop(
            el::DragCancel,
            move |_, _: &floem::event::DragCancelEvent| {
                state.sidebar_resizing.set(false);
            },
        )
        .debug_name("sidebar resize handle")
        .style(|s| {
            s.position(Position::Absolute)
                .inset_top(0.0)
                .inset_bottom(0.0)
                .inset_right(-3.0)
                .width(7.0)
                .z_index(10)
                .hover(|s| s.cursor(CursorStyle::ColResize))
        })
}

/// A sheet over the whole window while the handle is being dragged, so the
/// cursor stays the column-resize one.
///
/// The cursor belongs to whatever is under the pointer, and the handle is
/// only there once layout has caught up with the last move. On a fast drag,
/// or past either width limit, the pointer is over a row instead, and the
/// cursor becomes the row's. Pointer events still go to the handle, which
/// holds capture; the sheet only takes the hover.
pub fn resize_cursor_sheet(state: AppState) -> impl IntoView {
    use floem::style::{CursorStyle, Position};

    Empty::new().style(move |s| {
        s.position(Position::Absolute)
            .inset(0.0)
            .z_index(100)
            .cursor(CursorStyle::ColResize)
            .apply_if(!state.sidebar_resizing.get(), |s| s.hide())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use floem::headless::{HeadlessHarness, TestRoot};
    use perch_core::{
        Issue, ItemSubject, Reason, Repository, Subject, SubjectKind, SubjectSnapshot,
        SubjectState, Thread,
    };

    fn issue(id: &str, repo: &str, author: &str) -> Item {
        let now = "2026-09-19T12:00:00Z".parse().unwrap();
        let mut item = Item::new(&repo.parse().unwrap(), now);
        item.id = id.into();
        item.subject = Some(ItemSubject::Issue(Issue {
            viewer_can_update: false,
            remote_id: None,
            handle: None,
            reactions: Default::default(),
            number: 1,
            title: format!("Issue {id}"),
            body: String::new(),
            state: "open".into(),
            state_reason: None,
            author_login: author.into(),
            author_avatar_url: String::new(),
            labels: vec![],
            assignees: vec![],
            repo: repo.parse().unwrap(),
            html_url: None,
            comments: 0,
            created_at: Some(now),
            updated_at: now,
        }));
        item
    }

    /// A pull request of the reader's own, checked out, with its churn
    /// measured.
    fn pull_request(id: &str, repo: &str, author: &str) -> Item {
        let now = "2026-09-19T12:00:00Z".parse().unwrap();
        let mut item = Item::new(&repo.parse().unwrap(), now);
        item.id = id.into();
        item.subject = Some(ItemSubject::PullRequest(perch_core::PullRequest {
            number: 57,
            title: format!("Pull {id}"),
            html_url: String::new(),
            author_account: None,
            author_login: author.into(),
            author_avatar_url: String::new(),
            head_sha: "h".into(),
            head_ref: "fence".into(),
            base_sha: "b".into(),
            base_ref: "main".into(),
            draft: false,
            merged: false,
            state: "open".into(),
            additions: 10,
            deletions: 2,
            changed_files: 1,
            repo: repo.parse().unwrap(),
            diff_refs: None,
            head_repo: None,
            updated_at: Some(now),
            review_requested: false,
            checks: None,
            review_decision: None,
            merged_at: None,
            merged_by: None,
            closed_at: None,
            requested_reviewers: vec![],
            milestone: None,
            labels: vec![],
            assignees: vec![],
        }));
        item.checkout = Some(perch_core::ItemCheckout {
            branch: "fence".into(),
            base_ref: "main".into(),
            head_sha: "h".into(),
            path: "/x".into(),
            owned: true,
            on_disk: true,
            churn: Some((1192, 36)),
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        item
    }

    /// A worktree of the reader's own, checked out, with no pull request.
    fn branch(id: &str, repo: &str) -> Item {
        let mut item = Item::new(
            &repo.parse().unwrap(),
            "2026-09-19T12:00:00Z".parse().unwrap(),
        );
        item.id = id.into();
        item.name = Some(format!("Branch {id}"));
        item.checkout = Some(perch_core::ItemCheckout {
            branch: id.into(),
            base_ref: "main".into(),
            head_sha: "h".into(),
            path: format!("/x/{id}").into(),
            owned: true,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        item
    }

    fn notification(id: &str, repo: &str, title: &str, kind: SubjectKind, unread: bool) -> Thread {
        Thread {
            id: id.into(),
            forge: None,
            unread,
            local_unread: false,
            local_read: false,
            restored_at: None,
            pinned_at: None,
            reason: Reason::Mention,
            updated_at: "2026-09-19T12:00:00Z".parse().unwrap(),
            last_read_at: (!unread).then(|| "2026-09-19T11:00:00Z".parse().unwrap()),
            subject: Subject {
                title: title.into(),
                kind,
                url: Some(format!("https://api.github.com/repos/{repo}/issues/{id}")),
                latest_comment_url: None,
            },
            repository: Repository {
                key: repo.parse().unwrap(),
                owner_avatar_url: String::new(),
            },
            subject_snapshot: None,
            run_snapshot: None,
            snoozed_until: None,
            check_verdict: None,
        }
    }

    /// The list of items, all of it dark once the system is.
    #[test]
    fn the_list_goes_dark_with_the_system() {
        let mut harness = harness().0;
        let left = crate::theme::dark_check::light_left(&mut harness);
        assert!(
            left.is_empty(),
            "light colours left in dark:\n{}",
            left.join("\n")
        );
    }

    fn harness() -> (HeadlessHarness, AppState) {
        let root = TestRoot::new();
        let state = AppState::new();
        state.sidebar_width.set(theme::SIDEBAR_MIN_WIDTH);
        state.viewer.set(Some(("me".into(), String::new())));
        // The clock the ages are read against: a day after the rows.
        state.now.set("2026-09-20T12:00:00Z".parse().unwrap());
        state.items.set(vec![
            issue("mine", "org/one", "me"),
            issue("notification", "org/one", "someone"),
            issue("elsewhere", "org/two", "me"),
            pull_request("pr", "org/one", "me"),
            branch("quiet", "org/one"),
        ]);
        // The pull request has been looked at: someone opened it, it
        // changes a few lines, and a review is still wanted.
        let mut looked = notification(
            "11",
            "org/one",
            "Unread pull request",
            SubjectKind::PullRequest,
            true,
        );
        looked.subject_snapshot = Some(SubjectSnapshot {
            closed_at: None,
            closed_by: None,
            author_account: None,
            author_login: "someone".into(),
            author_avatar_url: String::new(),
            state: SubjectState::PrMerged,
            churn: Some((3, 1)),
            review_requested: true,
            participants: None,
            at: looked.updated_at,
        });
        state.apply(crate::backend::Event::Notifications(vec![
            notification(
                "12",
                "org/one",
                "Read discussion",
                SubjectKind::Discussion,
                false,
            ),
            looked,
            notification(
                "10",
                "org/two",
                "Other repository",
                SubjectKind::Issue,
                true,
            ),
        ]));
        state.item_filters.update(|f| {
            f.repository = Some("org/one".parse().unwrap());
            f.tab = SidebarTab::Worktrees;
        });
        let view = sidebar(state, Rc::new(Backend::detached()), Rc::new(|_| {}));
        let mut harness =
            HeadlessHarness::new_with_size(root, view, theme::SIDEBAR_MIN_WIDTH, 600.0);
        harness.rebuild();
        harness.paint();
        (harness, state)
    }

    fn find(id: floem::ViewId, text: &str) -> Option<floem::ViewId> {
        if id.debug_name().contains(text) {
            return Some(id);
        }
        id.children()
            .into_iter()
            .find_map(|child| find(child, text))
    }

    fn click_tab(harness: &mut HeadlessHarness, tab: SidebarTab) {
        let id = find(harness.root_id(), &format!("tab:{}", tab.label())).unwrap();
        let rect = id.get_visual_rect_no_clip();
        assert!(rect.width() > 0.0 && rect.height() > 0.0);
        assert!(
            rect.x0 >= 0.0 && rect.x1 <= theme::SIDEBAR_MIN_WIDTH,
            "{} must fit at minimum sidebar width: {rect:?}",
            tab.label()
        );
        let center = rect.center();
        harness.click(center.x, center.y);
        harness.rebuild();
        harness.paint();
    }

    #[test]
    fn tabs_filter_rendered_rows_and_persist_without_clearing_repository() {
        let (mut harness, state) = harness();
        // Worktrees: what is on disk, in the filtered repository.
        assert!(find(harness.root_id(), "Pull pr").is_some());
        assert!(find(harness.root_id(), "item row:quiet").is_some());
        assert!(
            find(harness.root_id(), "Issue mine").is_none(),
            "an issue has no worktree"
        );

        click_tab(&mut harness, SidebarTab::Inbox);
        assert_eq!(state.item_filters.get().tab, SidebarTab::Inbox);
        assert!(find(harness.root_id(), "Pull pr").is_none());
        assert!(
            find(harness.root_id(), "Read discussion").is_some(),
            "read and unsupported subjects stay listed"
        );
        assert!(find(harness.root_id(), "Unread pull request").is_some());
        assert!(find(harness.root_id(), "Other repository").is_none());
        let (key, value) = state.pending_meta.get().unwrap();
        assert_eq!(key, "item_filters");
        let restored = crate::items::ItemFilters::parse(&value).unwrap();
        assert_eq!(restored.tab, SidebarTab::Inbox);
        assert_eq!(restored.repository, Some("org/one".parse().unwrap()));

        // Worktrees › Recent: everything opened, worktree or not, in the
        // repository the tabs share.
        click_tab(&mut harness, SidebarTab::Worktrees);
        set_filters(state, |f| f.worktrees.view = WorktreeView::Recent);
        repaint(&mut harness);
        assert!(find(harness.root_id(), "Issue mine").is_some());
        assert!(find(harness.root_id(), "Issue notification").is_some());
        assert!(
            find(harness.root_id(), "Pull pr").is_some(),
            "a worktree is in both"
        );
        assert!(
            find(harness.root_id(), "Issue elsewhere").is_none(),
            "another repository"
        );
        assert!(find(harness.root_id(), "Read discussion").is_none());
        set_filters(state, |f| f.repository = None);
        repaint(&mut harness);
        assert!(find(harness.root_id(), "Issue elsewhere").is_some());

        // Browse lists GitHub's searches, none of the local items.
        click_tab(&mut harness, SidebarTab::Browse);
        assert!(find(harness.root_id(), "Pull pr").is_none());
        click_tab(&mut harness, SidebarTab::Worktrees);
        assert!(find(harness.root_id(), "Pull pr").is_some());
    }

    #[test]
    fn cached_check_chip_tracks_the_forge_while_the_sidebar_row_is_open() {
        let root = TestRoot::new();
        let state = AppState::new();
        let mut item = pull_request("pr", "org/one", "me");
        let Some(ItemSubject::PullRequest(pr)) = &mut item.subject else {
            unreachable!()
        };
        pr.checks = Some(perch_core::CheckStatus::Success);
        pr.review_decision = Some(perch_core::ReviewDecision::Approved);
        let row = item_row(
            state,
            Rc::new(Backend::detached()),
            item,
            Rc::new(|_| {}),
            AgentActivity::new(state),
        );
        let mut window = HeadlessHarness::new_with_size(root, row, 400.0, 100.0);
        repaint(&mut window);
        assert!(find(window.root_id(), "checks passed").is_some());
        state.apply(crate::backend::Event::Forges(
            perch_forge::ForgeSnapshot::empty(),
        ));
        repaint(&mut window);
        assert!(find(window.root_id(), "checks passed").is_none());
        assert!(find(window.root_id(), "approved").is_some());
    }

    fn repaint(harness: &mut HeadlessHarness) {
        harness.rebuild();
        harness.paint();
    }

    #[test]
    fn sparkles_and_shine_stay_with_the_item_until_its_last_agent_finishes() {
        use crate::ui::agents::test_support::{add, record, review};
        use perch_core::{ReviewGroupStatus, RunStatus};

        let (mut harness, state) = harness();
        let row = find(harness.root_id(), "item row:pr").unwrap();
        let other = find(harness.root_id(), "item row:quiet").unwrap();
        let byline = find(row, "row byline").unwrap();
        let before = byline.get_visual_rect_no_clip();
        let glyph = find(row, "item glyph").unwrap().get_visual_rect_no_clip();
        let shine = find(row, "working shine").unwrap();
        assert!(find(row, "working sparkles").is_none());
        assert!(!harness.paint_and_get_order().contains(&shine));

        state.begin_review_launch("pr");
        repaint(&mut harness);
        let mark = find(row, "working sparkles").unwrap();
        let rect = mark.get_visual_rect_no_clip();
        assert_eq!(rect.center(), glyph.center(), "the icon stays centred");
        assert!(rect.x1 < before.x0);
        assert_eq!(byline.get_visual_rect_no_clip(), before);
        assert!(find(other, "working sparkles").is_none());
        assert_eq!(
            shine.get_visual_rect_no_clip(),
            row.get_visual_rect_no_clip()
        );
        let order = harness.paint_and_get_order();
        let position = |id| order.iter().position(|view| *view == id).unwrap();
        assert!(position(row) < position(shine));
        assert!(position(shine) < position(mark));
        assert!(position(shine) < position(byline));
        assert!(!order.contains(&find(other, "working shine").unwrap()));

        let mut group = review(1, &[]);
        group.group.status = ReviewGroupStatus::Preparing;
        state.update_review_group("pr".into(), group.clone());
        repaint(&mut harness);
        assert!(find(row, "working sparkles").is_some());

        add(state, &[record("question", "pr", RunStatus::Running, 1)]);
        group.group.status = ReviewGroupStatus::Completed;
        state.update_review_group("pr".into(), group);
        harness.pointer_move(rect.center().x, rect.center().y);
        repaint(&mut harness);
        assert!(find(row, "row pin").is_some());
        let mark = find(row, "working sparkles").unwrap();
        let mut question = record("question", "pr", RunStatus::Running, 1);
        question.last_event_sequence = 2;
        state.update_agent_run(&question);
        repaint(&mut harness);
        assert_eq!(find(row, "working sparkles"), Some(mark));
        assert!(harness.paint_and_get_order().contains(&shine));

        question.status = RunStatus::Stopped;
        state.update_agent_run(&question);
        repaint(&mut harness);
        assert!(find(row, "working sparkles").is_none());
        assert!(!harness.paint_and_get_order().contains(&shine));
        assert_eq!(byline.get_visual_rect_no_clip(), before);
    }

    #[test]
    fn inbox_sparkles_match_the_subject_or_local_item_independently_of_unread() {
        use crate::backend::{DescriptionRewrite, Event};
        use crate::ui::agents::test_support::{add, record};

        let (mut harness, state) = harness();
        state.notifications.set(vec![
            notification("57", "org/one", "Pull", SubjectKind::PullRequest, true),
            notification("1", "org/one", "Issue", SubjectKind::Issue, false),
        ]);
        state.item_activity.update(|all| {
            all.insert("quiet".into(), ran("quiet", "2026-09-20T11:00:00Z"));
        });
        add(
            state,
            &[record("q", "quiet", perch_core::RunStatus::Running, 0)],
        );
        click_tab(&mut harness, SidebarTab::Inbox);
        let local = find(harness.root_id(), "notification row:item:quiet").unwrap();
        let pr = find(harness.root_id(), "notification row:57").unwrap();
        let issue = find(harness.root_id(), "notification row:1").unwrap();
        assert!(find(local, "working sparkles").is_some());
        assert!(find(pr, "working sparkles").is_none());

        state.apply(Event::DescriptionRewrite {
            item_id: "pr".into(),
            state: DescriptionRewrite::Running {
                model: "model".into(),
                effort: String::new(),
            },
        });
        state.begin_review_launch("elsewhere");
        repaint(&mut harness);
        assert!(find(pr, "working sparkles").is_some());
        let order = harness.paint_and_get_order();
        assert!(order.contains(&find(local, "working shine").unwrap()));
        assert!(order.contains(&find(pr, "working shine").unwrap()));
        assert!(!order.contains(&find(issue, "working shine").unwrap()));
        assert!(!find(pr, "unread dot")
            .unwrap()
            .get_visual_rect_no_clip()
            .is_zero_area());
        assert!(
            find(issue, "working sparkles").is_none(),
            "same number in another repo"
        );

        state.apply(Event::DescriptionRewrite {
            item_id: "pr".into(),
            state: DescriptionRewrite::Failed {
                message: "cancelled".into(),
            },
        });
        repaint(&mut harness);
        assert!(find(pr, "working sparkles").is_none());
        assert!(find(local, "working sparkles").is_some());

        // An unopened inbox notification without an Item row still sparkles via
        // its canonical subject summary key while background auto-summarizing.
        let unopened_key = perch_core::SubjectKey::new(
            perch_core::RepoKey::github("org/one").unwrap(),
            perch_core::ItemKind::Issue,
            1,
        )
        .summary_id();
        state.apply(Event::DescriptionRewrite {
            item_id: unopened_key.clone(),
            state: DescriptionRewrite::Running {
                model: "model".into(),
                effort: String::new(),
            },
        });
        repaint(&mut harness);
        assert!(find(issue, "working sparkles").is_some());
        state.apply(Event::DescriptionRewrite {
            item_id: unopened_key,
            state: DescriptionRewrite::Ready {
                model: "model".into(),
                effort: String::new(),
                body: "Summary".into(),
                fresh: true,
            },
        });
        repaint(&mut harness);
        assert!(find(issue, "working sparkles").is_none());
    }

    fn ran(item_id: &str, at: &str) -> perch_core::ItemActivity {
        perch_core::ItemActivity {
            item_id: item_id.into(),
            at: at.parse().unwrap(),
            event: perch_core::ActivityEvent::Run {
                run_id: "r".into(),
                backend: "claude-code".into(),
                mode: perch_core::RunMode::Work,
                outcome: perch_core::ActivityOutcome::Completed,
                files: Some(3),
            },
            read_at: None,
            done_at: None,
            local_unread: false,
        }
    }

    /// A run that ends on a worktree with no pull request or issue is a row
    /// of its own, newest first among GitHub's, and bolds the worktree's
    /// row until it is read. A pull request's or issue's runs never make
    /// one: GitHub's notifications are their signal.
    #[test]
    fn a_run_that_ends_on_a_branch_is_an_inbox_row_and_a_pull_request_s_is_not() {
        use floem::style::FontWeight;

        let (mut harness, state) = harness();
        state.item_activity.update(|all| {
            all.insert("quiet".into(), ran("quiet", "2026-09-20T11:00:00Z"));
            all.insert("pr".into(), ran("pr", "2026-09-20T11:30:00Z"));
            all.insert("mine".into(), ran("mine", "2026-09-20T11:45:00Z"));
        });
        repaint(&mut harness);
        let worktree = find(harness.root_id(), "item row:quiet").unwrap();
        assert_eq!(
            harness
                .get_computed_style(find(worktree, "Branch quiet").unwrap())
                .get(FontWeight),
            Some(theme::weight_emphasis()),
            "its worktree's row is unread too"
        );

        click_tab(&mut harness, SidebarTab::Inbox);
        let local = find(harness.root_id(), "notification row:item:quiet").expect("a row");
        assert!(find(local, "Branch quiet").is_some());
        assert!(find(local, "row note").is_some(), "it says what happened");
        assert_eq!(
            find(local, "unread dot")
                .unwrap()
                .get_visual_rect_no_clip()
                .width(),
            7.0
        );
        assert!(
            find(harness.root_id(), "notification row:item:pr").is_none(),
            "a pull request's run makes no row"
        );
        assert!(
            find(harness.root_id(), "notification row:item:mine").is_none(),
            "an issue's run makes no row"
        );
        let thread = find(harness.root_id(), "notification row:12").unwrap();
        assert!(local.get_visual_rect_no_clip().y0 < thread.get_visual_rect_no_clip().y0);

        // Under Mentioned, which is GitHub's word, it isn't.
        set_filters(state, |f| f.inbox.whose = BrowseView::Mentioned);
        repaint(&mut harness);
        assert!(find(harness.root_id(), "notification row:item:quiet").is_none());
        set_filters(state, |f| f.inbox.whose = BrowseView::All);

        // Done: the row goes, the item stays.
        state.item_activity.update(|all| {
            let a = all.get_mut("quiet").unwrap();
            a.done_at = Some(a.at);
        });
        repaint(&mut harness);
        assert!(find(harness.root_id(), "notification row:item:quiet").is_none());
        assert!(state.item("quiet").is_some());
    }

    /// A run that ends while the inbox is up waits behind the pill, as a
    /// poll's notifications do; reading it only changes the row, so that
    /// goes straight in.
    #[test]
    fn a_run_that_ends_while_the_inbox_is_up_waits_behind_the_pill() {
        let (mut harness, state) = harness();
        click_tab(&mut harness, SidebarTab::Inbox);
        state.apply(crate::backend::Event::ItemActivityPolled(vec![ran(
            "quiet",
            "2026-09-20T11:00:00Z",
        )]));
        repaint(&mut harness);
        assert!(find(harness.root_id(), "notification row:item:quiet").is_none());
        assert_eq!(
            state.held_back_news().as_deref(),
            Some("1 new notification")
        );

        state.show_held_back();
        repaint(&mut harness);
        assert!(find(harness.root_id(), "notification row:item:quiet").is_some());
        assert!(state.pending_item_activity.get().is_none());

        let mut read = ran("quiet", "2026-09-20T11:00:00Z");
        read.read_at = Some(read.at);
        state.apply(crate::backend::Event::ItemActivityPolled(vec![read]));
        assert!(state.pending_item_activity.get().is_none());
        assert!(!state.item_activity.with(|all| all["quiet"].is_unread()));
    }

    /// Inbox's Unread Only leaves the read threads out.
    #[test]
    fn inbox_can_show_only_the_unread() {
        let (mut harness, state) = harness();
        click_tab(&mut harness, SidebarTab::Inbox);
        assert!(find(harness.root_id(), "Read discussion").is_some());
        set_filters(state, |f| f.inbox.unread_only = true);
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "Read discussion").is_none());
        assert!(find(harness.root_id(), "Unread pull request").is_some());
    }

    #[test]
    fn saved_filters_survive_startup_and_a_temporarily_unreachable_forge() {
        use perch_forge::{ForgeAuthStatus, ForgeCapabilities, ForgeSnapshot, ForgeSummary};
        let (_ui, state) = harness();
        let repo = RepoKey::new("ghe.example", "org/service").unwrap();
        set_filters(state, |f| {
            f.repository = Some(repo.clone());
            f.browse.view = BrowseView::Mentioned;
            f.inbox.unread_only = true;
            f.tab = SidebarTab::Browse;
        });
        let check_filters = || {
            let filters = state.effective_sidebar_filters();
            assert_eq!(filters.browse.view, BrowseView::Mentioned);
            assert!(filters.inbox.unread_only);
            assert!(state.browse_query().unwrap().contains("mentions:@me"));
            assert!(browse_menu(state)
                .submenu_named("View")
                .unwrap()
                .outline()
                .iter()
                .any(|entry| entry == "✓ Mentioned"));
        };
        check_filters();
        let forge = ForgeSummary {
            id: perch_core::ForgeId::new("work").unwrap(),
            host: repo.host().into(),
            kind: perch_core::ForgeKind::GitHub,
            capabilities: ForgeCapabilities::github_defaults(),
            experimental: false,
            plain_http: false,
            web_base_path: None,
            viewer_identity: None,
            auth_status: ForgeAuthStatus::Error {
                message: "offline".into(),
            },
        };
        state.apply(crate::backend::Event::Forges(
            ForgeSnapshot::from_summaries(vec![forge.clone()]),
        ));
        check_filters();
        set_filters(state, |f| f.repository = None);
        check_filters();
        let mut pending = forge.clone();
        pending.auth_status = ForgeAuthStatus::Unconfigured;
        state.apply(crate::backend::Event::Forges(
            ForgeSnapshot::from_summaries(vec![pending.clone()]),
        ));
        check_filters();
        pending.capabilities = ForgeCapabilities::empty();
        state.apply(crate::backend::Event::Forges(
            ForgeSnapshot::from_summaries(vec![pending]),
        ));
        assert_eq!(
            state.effective_sidebar_filters().browse.view,
            BrowseView::All
        );
        state.apply(crate::backend::Event::Forges(
            ForgeSnapshot::from_summaries(vec![ForgeSummary {
                auth_status: ForgeAuthStatus::Connected { viewer: None },
                ..forge
            }]),
        ));
        check_filters();
    }

    #[test]
    fn gitlab_todos_ignore_a_hidden_unread_filter_and_bitbucket_shows_local_activity() {
        use perch_forge::{ForgeAuthStatus, ForgeCapabilities as Cap, ForgeSnapshot, ForgeSummary};
        let (mut ui, state) = harness();
        let backend = Rc::new(Backend::detached());
        let gitlab = ForgeSummary {
            id: perch_core::ForgeId::new("lab").unwrap(),
            host: "gitlab.example".into(),
            kind: perch_core::ForgeKind::GitLab,
            capabilities: Cap::NOTIFICATIONS,
            experimental: false,
            plain_http: false,
            web_base_path: None,
            viewer_identity: None,
            auth_status: ForgeAuthStatus::Connected { viewer: None },
        };
        let github = ForgeSummary {
            id: perch_core::ForgeId::new("github").unwrap(),
            host: "github.com".into(),
            kind: perch_core::ForgeKind::GitHub,
            capabilities: Cap::empty(),
            auth_status: ForgeAuthStatus::Unconfigured,
            ..gitlab.clone()
        };
        state.apply(crate::backend::Event::Forges(
            ForgeSnapshot::from_summaries(vec![github.clone(), gitlab.clone()]),
        ));
        let mut todo = notification(
            "12",
            "org/one",
            "Review on GitLab",
            SubjectKind::PullRequest,
            false,
        );
        todo.repository.key = RepoKey::new("gitlab.example", "org/one").unwrap();
        state.notifications.set(vec![todo.clone()]);
        set_filters(state, |f| {
            f.tab = SidebarTab::Inbox;
            f.repository = None;
            f.inbox.unread_only = true;
        });
        let menu = || inbox_menu(state, backend.clone()).outline();
        let types = || {
            inbox_menu(state, backend.clone())
                .submenu_named("Type")
                .unwrap()
                .outline()
        };
        assert!(types().contains(&"Merge Requests".into()));
        assert!(menu().iter().all(|s| !s.contains("Unread Only")));
        assert_eq!(state.visible_inbox().len(), 1);

        state.apply(crate::backend::Event::Forges(
            ForgeSnapshot::from_summaries(vec![
                ForgeSummary {
                    auth_status: ForgeAuthStatus::Connected { viewer: None },
                    capabilities: Cap::github_defaults(),
                    ..github.clone()
                },
                gitlab.clone(),
            ]),
        ));
        assert!(menu().iter().any(|s| s.contains("Unread Only")));
        set_filters(state, |f| f.repository = Some(todo.repository.key.clone()));
        assert!(menu().iter().all(|s| !s.contains("Unread Only")));
        assert_eq!(state.visible_inbox().len(), 1);

        let bb = ForgeSummary {
            id: perch_core::ForgeId::new("bb").unwrap(),
            host: "bitbucket.org".into(),
            kind: perch_core::ForgeKind::BitbucketCloud,
            capabilities: Cap::empty(),
            ..gitlab.clone()
        };
        set_filters(state, |f| f.repository = None);
        state.apply(crate::backend::Event::Forges(
            ForgeSnapshot::from_summaries(vec![gitlab, bb.clone()]),
        ));
        assert!(types().contains(&"Pull Requests".into()));
        state.apply(crate::backend::Event::Forges(
            ForgeSnapshot::from_summaries(vec![github, bb]),
        ));
        state.notifications.set(vec![]);
        set_filters(state, |f| f.repository = None);
        state.items.set(vec![
            pull_request("unread-bb", "bitbucket.org/workspace/project", "me"),
            pull_request("read-bb", "bitbucket.org/workspace/project", "me"),
        ]);
        state.item_activity.update(|rows| {
            rows.insert("unread-bb".into(), ran("unread-bb", "2026-09-20T11:00:00Z"));
            let mut read = ran("read-bb", "2026-09-20T10:00:00Z");
            read.read_at = Some(read.at);
            rows.insert("read-bb".into(), read);
        });
        assert!(menu().iter().any(|s| s.contains("Unread Only")));
        repaint(&mut ui);
        assert!(find(ui.root_id(), "notification row:item:unread-bb").is_some());
        assert!(find(ui.root_id(), "notification row:item:read-bb").is_none());
        set_filters(state, |f| f.inbox.unread_only = false);
        repaint(&mut ui);
        assert!(find(ui.root_id(), "notification row:item:read-bb").is_some());
        assert!(find(ui.root_id(), "Bitbucket has no remote notifications").is_some());

        set_filters(state, |f| f.tab = SidebarTab::Browse);
        let repos = browse_menu(state);
        repos
            .submenu_named("Repository")
            .unwrap()
            .choose("Add a repository in Settings");
        assert!(state.settings.open.get());
        assert_eq!(
            state.settings.section.get(),
            crate::ui::settings::Section::Repositories
        );
    }

    /// A long inbox builds only the rows in view, a pixel apart as ever,
    /// and builds the rest as they scroll in.
    #[test]
    fn a_long_inbox_builds_only_the_rows_in_view() {
        fn rows(id: floem::ViewId, out: &mut Vec<floem::ViewId>) {
            if id.debug_name().contains("notification row:") {
                out.push(id);
            }
            for child in id.children() {
                rows(child, out);
            }
        }
        let (mut harness, state) = harness();
        state.notifications.set(
            (0..1000)
                .map(|n| {
                    notification(
                        &format!("{}", 1000 + n),
                        "org/one",
                        &format!("Thread {n}"),
                        SubjectKind::Issue,
                        false,
                    )
                })
                .collect(),
        );
        click_tab(&mut harness, SidebarTab::Inbox);
        let mut built = Vec::new();
        rows(harness.root_id(), &mut built);
        assert!(
            (2..30).contains(&built.len()),
            "{} rows built for a 600px sidebar",
            built.len()
        );
        let first = find(harness.root_id(), "notification row:1000").unwrap();
        let second = find(harness.root_id(), "notification row:1001").unwrap();
        assert_eq!(
            second.get_visual_rect_no_clip().y0 - first.get_visual_rect_no_clip().y0,
            theme::ROW_HEIGHT + 1.0
        );
        assert!(find(harness.root_id(), "notification row:1999").is_none());

        let rect = first.get_visual_rect_no_clip();
        for _ in 0..20 {
            harness.scroll_down(rect.center().x, rect.center().y, 10_000.0);
            repaint(&mut harness);
        }
        assert!(find(harness.root_id(), "notification row:1999").is_some());
        assert!(find(harness.root_id(), "notification row:1000").is_none());
    }

    /// View › Done lists the threads marked Done instead of the inbox's,
    /// and a row's action there moves it back rather than marking it Done.
    #[test]
    fn inbox_can_show_the_done_and_offers_to_move_them_back() {
        let (mut harness, state) = harness();
        click_tab(&mut harness, SidebarTab::Inbox);
        state.done_notifications.set(vec![notification(
            "20",
            "org/one",
            "Finished thread",
            SubjectKind::Issue,
            false,
        )]);
        harness.rebuild();
        harness.paint();
        assert!(
            find(harness.root_id(), "Finished thread").is_none(),
            "not in the inbox"
        );

        set_filters(state, |f| f.inbox.view = InboxView::Done);
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "Read discussion").is_none());
        let row = find(harness.root_id(), "notification row:20").expect("no Done row");
        let rect = row.get_visual_rect_no_clip();
        harness.pointer_move(rect.center().x, rect.center().y);
        harness.rebuild();
        harness.paint();
        let row = find(harness.root_id(), "notification row:20").unwrap();
        assert!(find(row, "move to inbox").is_some(), "no way back on hover");
        assert!(find(row, "mark done").is_none());

        state.done_notifications.set(Vec::new());
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "No notifications marked Done").is_some());
    }

    /// An inbox row offers Snooze on hover, and View › Snoozed lists the
    /// snoozed with when each comes back and a way to move it back.
    #[test]
    fn inbox_rows_snooze_and_show_snoozed_lists_them() {
        let (mut harness, state) = harness();
        click_tab(&mut harness, SidebarTab::Inbox);
        let row = find(harness.root_id(), "notification row:").expect("no inbox row");
        let rect = row.get_visual_rect_no_clip();
        harness.pointer_move(rect.center().x, rect.center().y);
        harness.rebuild();
        harness.paint();
        let row = find(harness.root_id(), "notification row:").unwrap();
        assert!(find(row, "snooze button").is_some(), "no Snooze on hover");
        harness.pointer_move(0.0, 0.0);

        let mut snoozed =
            notification("30", "org/one", "Put off thread", SubjectKind::Issue, false);
        snoozed.snoozed_until = Some(jiff::Timestamp::now() + jiff::SignedDuration::from_hours(20));
        state.snoozed_notifications.set(vec![snoozed]);
        set_filters(state, |f| f.inbox.view = InboxView::Snoozed);
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "Read discussion").is_none());
        let row = find(harness.root_id(), "notification row:30").expect("no snoozed row");
        assert!(find(row, "snoozed until").is_some());
        let rect = row.get_visual_rect_no_clip();
        harness.pointer_move(rect.center().x, rect.center().y);
        harness.rebuild();
        harness.paint();
        let row = find(harness.root_id(), "notification row:30").unwrap();
        assert!(find(row, "move to inbox").is_some());
        assert!(find(row, "snooze button").is_none());

        state.snoozed_notifications.set(Vec::new());
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "No snoozed notifications").is_some());
    }

    /// A worktree whose directory goes leaves Worktrees and stays in
    /// Recent.
    #[test]
    fn a_worktree_that_goes_stays_in_recent() {
        let (mut harness, state) = harness();
        assert!(find(harness.root_id(), "item row:quiet").is_some());
        state.items.update(|items| {
            let quiet = items.iter_mut().find(|i| i.id == "quiet").unwrap();
            quiet.archived_at = Some("2026-09-20T12:00:00Z".parse().unwrap());
        });
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "item row:quiet").is_none());
        set_filters(state, |f| f.worktrees.view = WorktreeView::Recent);
        repaint(&mut harness);
        assert!(find(harness.root_id(), "item row:quiet").is_some());
    }

    #[test]
    fn a_saved_qualified_repository_checks_its_one_menu_row_on_every_tab() {
        let (_harness, state) = harness();
        set_filters(state, |filters| {
            filters.repository = Some("GITHUB.COM/ORG/ONE".parse().unwrap())
        });
        let backend = Rc::new(Backend::detached());
        for menu in [
            inbox_menu(state, backend),
            worktree_menu(state),
            browse_menu(state),
        ] {
            let repos = menu.submenu_named("Repository").unwrap().outline();
            assert!(repos.iter().any(|r| r == "✓ org/one"), "{repos:?}");
            assert!(
                !repos
                    .iter()
                    .any(|r| r.to_lowercase().contains("github.com/")),
                "{repos:?}"
            );
        }
    }

    /// Every tab's menu has the same shape: View, then the narrowing,
    /// then Sort By, then what is shown and done.
    #[test]
    fn each_tab_s_menu_has_the_same_shape() {
        let (_harness, state) = harness();
        let backend = Rc::new(Backend::detached());
        set_filters(state, |f| f.tab = SidebarTab::Inbox);
        assert_eq!(
            inbox_menu(state, backend.clone()).outline(),
            [
                "View ▸",
                "—",
                "Repository ▸",
                "Type ▸",
                "State ▸",
                "—",
                "Sort By ▸",
                "—",
                "Unread Only",
                "—",
                "Mark 2 Done",
            ]
        );
        let menu = inbox_menu(state, backend.clone());
        assert_eq!(
            menu.submenu_named("View").unwrap().outline(),
            [
                "✓ Inbox",
                "Snoozed",
                "Done",
                "—",
                "Review requested",
                "Yours",
                "Assigned",
                "Mentioned",
                "✓ All"
            ]
        );
        set_filters(state, |f| f.repository = None);
        for (label, expected) in [("Pull Requests", vec!["11"]), ("Issues", vec!["10"])] {
            inbox_menu(state, backend.clone())
                .submenu_named("Type")
                .unwrap()
                .choose(label);
            let rows = state.visible_inbox();
            let ids: Vec<_> = rows
                .iter()
                .map(|row| row.thread().unwrap().id.as_str())
                .collect();
            assert_eq!(ids, expected);
        }
        inbox_menu(state, backend.clone())
            .submenu_named("Type")
            .unwrap()
            .choose("Any");
        set_filters(state, |f| f.repository = Some("org/one".parse().unwrap()));
        // The two groups are picked apart.
        menu.submenu_named("View").unwrap().choose("Mentioned");
        assert_eq!(
            inbox_menu(state, backend.clone())
                .submenu_named("View")
                .unwrap()
                .outline(),
            [
                "✓ Inbox",
                "Snoozed",
                "Done",
                "—",
                "Review requested",
                "Yours",
                "Assigned",
                "✓ Mentioned",
                "All"
            ]
        );
        set_filters(state, |f| f.inbox.whose = BrowseView::All);
        let menu = inbox_menu(state, backend.clone());
        assert_eq!(
            menu.submenu_named("State").unwrap().outline(),
            ["✓ Any", "Open", "Merged or Closed"]
        );
        assert_eq!(
            menu.submenu_named("Sort By").unwrap().outline(),
            ["✓ Newest first", "Oldest first"]
        );
        assert_eq!(
            menu.submenu_named("Repository").unwrap().outline(),
            ["All repositories", "—", "✓ org/one", "org/two"]
        );

        set_filters(state, |f| f.tab = SidebarTab::Worktrees);
        let menu = worktree_menu(state);
        assert_eq!(
            menu.outline(),
            [
                "View ▸",
                "—",
                "Repository ▸",
                "State ▸",
                "—",
                "Sort By ▸",
                "—",
                "Unread Only"
            ]
        );
        assert_eq!(
            menu.submenu_named("View").unwrap().outline(),
            ["✓ Worktrees", "Recent"]
        );
        assert_eq!(
            menu.submenu_named("Sort By").unwrap().outline(),
            [
                "✓ Last activity",
                "Last opened",
                "Created",
                "—",
                "✓ Newest first",
                "Oldest first"
            ]
        );
        // Recent keeps its own order.
        menu.submenu_named("View").unwrap().choose("Recent");
        assert_eq!(
            worktree_menu(state)
                .submenu_named("Sort By")
                .unwrap()
                .outline(),
            [
                "Last activity",
                "✓ Last opened",
                "Created",
                "—",
                "✓ Newest first",
                "Oldest first"
            ]
        );
        worktree_menu(state)
            .submenu_named("Sort By")
            .unwrap()
            .choose("Created");
        assert_eq!(
            state.item_filters.get().worktrees.recent.sort,
            ItemSort::Created
        );
        assert_eq!(
            state.item_filters.get().worktrees.worktrees.sort,
            ItemSort::LastActivity
        );

        set_filters(state, |f| f.tab = SidebarTab::Browse);
        let menu = browse_menu(state);
        assert_eq!(
            menu.outline(),
            ["View ▸", "—", "Repository ▸", "State ▸", "—", "Sort By ▸"]
        );
        assert_eq!(
            menu.submenu_named("View").unwrap().outline(),
            [
                "Review requested",
                "Yours",
                "Assigned",
                "Mentioned",
                "✓ All"
            ]
        );
        assert_eq!(
            menu.submenu_named("State").unwrap().outline(),
            ["Any", "✓ Open", "Merged or Closed"]
        );
        assert_eq!(
            menu.submenu_named("Sort By").unwrap().outline(),
            [
                "✓ Last activity",
                "Created",
                "—",
                "✓ Newest first",
                "Oldest first"
            ]
        );
    }

    /// State › Merged or Closed narrows the inbox to what a look found
    /// finished, and Mark N Done puts all of those away in one request,
    /// closing the one the main pane may have open.
    #[test]
    fn inbox_narrows_to_merged_and_marks_them_all_done() {
        let (mut harness, state) = harness();
        let (backend, mut commands) = Backend::recording();
        let backend = Rc::new(backend);
        click_tab(&mut harness, SidebarTab::Inbox);
        inbox_menu(state, backend.clone())
            .submenu_named("State")
            .unwrap()
            .choose("Merged or Closed");
        repaint(&mut harness);
        assert!(
            find(harness.root_id(), "Unread pull request").is_some(),
            "merged"
        );
        assert!(
            find(harness.root_id(), "Read discussion").is_none(),
            "not looked at, so open"
        );
        assert!(state.item_filters.get().narrowed());
        assert_eq!(state.item_filters.get().inbox.state, StateFilter::Closed);

        // A poll held behind the pill has moved 11 on. The menu sends
        // the revision on screen, for the backend to compare with its own.
        let shown_at: jiff::Timestamp = "2026-09-19T12:00:00Z".parse().unwrap();
        let mut held = state.notifications.get_untracked();
        let moved = held.iter_mut().find(|thread| thread.id == "11").unwrap();
        assert_eq!(moved.updated_at, shown_at);
        moved.updated_at = "2026-09-19T13:00:00Z".parse().unwrap();
        state.pending_notifications.set(Some(held));

        while commands.try_recv().is_ok() {}
        inbox_menu(state, backend.clone()).choose("Mark 1 Done");
        let mut done = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let crate::backend::Command::DoneNotifications { shown } = command {
                done.push(shown);
            }
        }
        assert_eq!(done, [vec![("11".to_string(), shown_at)]]);

        // On Done, the same place moves them back instead.
        state.done_notifications.set(vec![notification(
            "20",
            "org/one",
            "Finished",
            SubjectKind::Issue,
            false,
        )]);
        set_filters(state, |f| {
            f.inbox.view = InboxView::Done;
            f.inbox.state = StateFilter::Any;
        });
        let menu = inbox_menu(state, backend.clone());
        assert_eq!(
            menu.outline().last().map(String::as_str),
            Some("Move 1 to Inbox")
        );

        // With nothing shown there is nothing to mark.
        state.done_notifications.set(Vec::new());
        assert_eq!(
            inbox_menu(state, backend)
                .outline()
                .last()
                .map(String::as_str),
            Some("(Move 0 to Inbox)")
        );
    }

    /// The search box names the list it searches, until there is a
    /// search.
    #[test]
    fn the_search_box_names_the_view() {
        let (mut harness, state) = harness();
        click_tab(&mut harness, SidebarTab::Inbox);
        assert_eq!(state.item_filters.get().view_label(), "Inbox");
        set_filters(state, |f| f.inbox.view = InboxView::Done);
        assert_eq!(state.item_filters.get().view_label(), "Done");
        set_filters(state, |f| f.tab = SidebarTab::Browse);
        assert_eq!(state.item_filters.get().view_label(), "All");
        repaint(&mut harness);
        let shown = find(harness.root_id(), "sidebar search placeholder").unwrap();
        let rect = shown.get_visual_rect_no_clip();
        let input = find(harness.root_id(), "sidebar search")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(!rect.is_zero_area());
        assert_eq!(
            rect.x0,
            input.x0 + 35.0,
            "where the typed text starts: the border and the padding"
        );
        assert!(
            (rect.center().y - input.center().y).abs() < 1.0,
            "centred in the box: {rect:?} {input:?}"
        );
        assert!(rect.x1 <= input.x1 - 32.0, "clear of the clear button");
        state.item_query.set("fence".into());
        repaint(&mut harness);
        let shown = find(harness.root_id(), "sidebar search placeholder").unwrap();
        assert!(
            shown.get_visual_rect_no_clip().is_zero_area(),
            "gone once there is a search"
        );
    }

    #[test]
    fn a_press_beside_the_lights_is_the_strips_and_the_drawer_control_keeps_its_click() {
        let (mut harness, state) = harness();
        let strip = find(harness.root_id(), "drawer strip").unwrap();
        let y = theme::TITLEBAR_HEIGHT / 2.0;

        // The lane the lights sit in is the strip's own surface: what the
        // window drags from.
        let hit = harness
            .element_id_at(theme::ACTIVITY_RAIL_WIDTH / 2.0, y)
            .expect("nothing under the lane");
        assert_eq!(hit.owning_id(), strip, "the lane took the press");

        let toggle = find(harness.root_id(), "drawer toggle")
            .unwrap()
            .get_visual_rect_no_clip();
        assert_eq!(
            toggle.x0,
            theme::ACTIVITY_RAIL_WIDTH,
            "right after the lights"
        );
        assert!(state.sidebar_open.get());
        harness.click(toggle.center().x, toggle.center().y);
        assert!(
            !state.sidebar_open.get(),
            "the control did not shut the drawer"
        );
    }

    #[test]
    fn full_screen_collapses_the_lights_lane_to_bar_padding() {
        let (mut harness, state) = harness();

        state.full_screen.set(true);
        repaint(&mut harness);
        let toggle = find(harness.root_id(), "drawer toggle")
            .unwrap()
            .get_visual_rect_no_clip();
        assert_eq!(
            toggle.x0,
            theme::REVIEW_HEADER_PADDING,
            "full screen drops the traffic-light spacer"
        );

        state.full_screen.set(false);
        repaint(&mut harness);
        let toggle = find(harness.root_id(), "drawer toggle")
            .unwrap()
            .get_visual_rect_no_clip();
        assert_eq!(
            toggle.x0,
            theme::ACTIVITY_RAIL_WIDTH,
            "leaving full screen restores the traffic-light lane"
        );
    }

    #[test]
    fn clicking_the_selected_tab_shuts_the_drawer() {
        let (mut harness, state) = harness();

        // Switching to Inbox keeps the drawer open.
        click_tab(&mut harness, SidebarTab::Inbox);
        assert_eq!(state.item_filters.get().tab, SidebarTab::Inbox);
        assert!(state.sidebar_open.get());

        // Clicking Inbox again while it is already selected shuts the drawer.
        click_tab(&mut harness, SidebarTab::Inbox);
        assert_eq!(state.item_filters.get().tab, SidebarTab::Inbox);
        assert!(
            !state.sidebar_open.get(),
            "clicking the already-selected tab should shut the drawer"
        );

        // Showing the same tab while the drawer is shut opens it again.
        show_tab(state, SidebarTab::Inbox);
        assert!(state.sidebar_open.get());
        assert_eq!(state.item_filters.get().tab, SidebarTab::Inbox);

        // Showing a different tab while shut switches and opens the drawer.
        show_tab(state, SidebarTab::Inbox);
        assert!(!state.sidebar_open.get());
        show_tab(state, SidebarTab::Browse);
        assert!(state.sidebar_open.get());
        assert_eq!(state.item_filters.get().tab, SidebarTab::Browse);
    }

    #[test]
    fn codex_dock_geometry_holds_at_the_minimum_width() {
        let (mut harness, _) = harness();

        let all = find(harness.root_id(), "tab:Inbox")
            .unwrap()
            .get_visual_rect_no_clip();
        assert_eq!(all.height(), 31.0);
        assert!(
            all.y0 >= 0.0 && all.y1 <= theme::TITLEBAR_HEIGHT,
            "scope leaves title strip: {all:?}"
        );

        let search = find(harness.root_id(), "sidebar search")
            .unwrap()
            .get_visual_rect_no_clip();
        assert_eq!(search.height(), theme::NAV_CONTROL_HEIGHT);
        assert_eq!(search.x0, theme::NAV_GUTTER);

        let filter = find(harness.root_id(), "sidebar filter")
            .unwrap()
            .get_visual_rect_no_clip();
        assert_eq!((filter.width(), filter.height()), (32.0, 32.0));
        assert!(filter.x1 <= theme::SIDEBAR_MIN_WIDTH - theme::NAV_GUTTER);

        let row = find(harness.root_id(), "item row:quiet")
            .unwrap()
            .get_visual_rect_no_clip();
        assert_eq!(row.height(), theme::ROW_HEIGHT);
        assert!(
            row.x0 >= theme::NAV_GUTTER && row.x1 <= theme::SIDEBAR_MIN_WIDTH - theme::NAV_GUTTER,
            "row leaves gutter: {row:?}"
        );

        // A real paint exercises the rounded backgrounds and SVG glyphs in
        // addition to the style and layout passes above.
        harness.paint();
    }

    #[test]
    fn the_clear_button_shows_with_a_query_and_empties_the_box() {
        let (mut harness, state) = harness();
        let clear = find(harness.root_id(), "sidebar search clear").unwrap();
        assert!(
            clear.get_visual_rect_no_clip().is_zero_area(),
            "shown with nothing to clear"
        );

        state.item_query.set("wal".into());
        harness.rebuild();
        harness.paint();
        let search = find(harness.root_id(), "sidebar search")
            .unwrap()
            .get_visual_rect_no_clip();
        let rect = clear.get_visual_rect_no_clip();
        assert_eq!((rect.width(), rect.height()), (22.0, 22.0));
        assert!(
            rect.x1 < search.x1 && rect.x0 > search.center().x,
            "not at the box's right: {rect:?}"
        );
        assert_eq!(rect.center().y, search.center().y);

        harness.click(rect.center().x, rect.center().y);
        assert_eq!(state.item_query.get(), "");
    }

    /// An empty list says what it is; one emptied by the search says so.
    #[test]
    fn empty_lists_say_why() {
        let (mut harness, state) = harness();
        state.item_query.set("no such item".into());
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "No matching items").is_some());
        assert!(find(harness.root_id(), "Pull pr").is_none());

        state.item_query.set(String::new());
        state.items.set(Vec::new());
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "No worktrees").is_some());
        set_filters(state, |f| f.worktrees.view = WorktreeView::Recent);
        repaint(&mut harness);
        assert!(find(harness.root_id(), "Nothing opened yet").is_some());

        // Emptied by the menu rather than by having nothing.
        state.items.set(vec![issue("elsewhere", "org/two", "me")]);
        repaint(&mut harness);
        assert!(
            find(harness.root_id(), "No matching items").is_some(),
            "another repository's"
        );
    }

    /// A rule sets the pinned rows off from the rest, and only when there
    /// are both.
    #[test]
    fn a_rule_sits_between_the_pinned_rows_and_the_rest() {
        let (mut harness, state) = harness();
        let shown = |harness: &HeadlessHarness| {
            let rule = find(harness.root_id(), "pin divider").unwrap();
            !rule.get_visual_rect_no_clip().is_zero_area()
        };
        assert!(!shown(&harness), "nothing pinned");

        let pin = |id: &str| {
            state.items.update(|items| {
                let item = items.iter_mut().find(|item| item.id == id).unwrap();
                item.pinned_at = Some("2026-09-20T00:00:00Z".parse().unwrap());
            });
        };
        pin("quiet");
        repaint(&mut harness);
        assert!(shown(&harness), "a pin over the rest");
        let rule = find(harness.root_id(), "pin divider")
            .unwrap()
            .get_visual_rect_no_clip();
        let pinned = find(harness.root_id(), "item row:quiet")
            .unwrap()
            .get_visual_rect_no_clip();
        let rest = find(harness.root_id(), "item row:pr")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(
            pinned.y1 <= rule.y0 && rule.y1 <= rest.y0,
            "the rule is between: {pinned:?} {rule:?} {rest:?}"
        );

        pin("pr");
        repaint(&mut harness);
        assert!(!shown(&harness), "everything pinned");
    }

    /// Over a row, Pin takes the place of the age; Save is gone.
    #[test]
    fn a_hovered_row_offers_pin() {
        let (mut harness, state) = harness();
        let row = find(harness.root_id(), "item row:quiet").unwrap();
        assert!(find(row, "row pin").is_none());
        state.hovered_item.set(Some("quiet".into()));
        harness.rebuild();
        harness.paint();
        let row = find(harness.root_id(), "item row:quiet").unwrap();
        let pin = find(row, "row pin").expect("no pin on hover");
        assert!(pin.get_visual_rect_no_clip().width() > 0.0);
    }

    /// A right-click on a row opens its menu at the pointer, drawn by
    /// Perch, and a row's letter works while it is up, as the native
    /// menu's accelerators did.
    #[test]
    fn a_right_click_opens_the_rows_menu_and_its_letters_work() {
        let (mut harness, state) = harness();
        let row = find(harness.root_id(), "item row:pr")
            .unwrap()
            .get_visual_rect_no_clip();
        let at = row.center();
        harness.secondary_pointer_down(at.x, at.y);
        harness.rebuild();
        harness.paint();
        assert!(crate::ui::menu::is_open());
        let panel = find(harness.root_id(), "menu-panel:0")
            .unwrap()
            .get_visual_rect_no_clip();
        // At the pointer's height, and inside the narrow drawer's window.
        assert_eq!(panel.y0, at.y);
        assert!(
            panel.x0 >= 0.0 && panel.x1 <= theme::SIDEBAR_MIN_WIDTH,
            "{panel:?}"
        );
        for name in [
            "menu-row:Open in",
            "menu-row:Pin",
            "menu-row:Rename",
            "menu-row:Delete",
        ] {
            assert!(find(harness.root_id(), name).is_some(), "no {name}");
        }

        harness.dispatch_event(floem::event::Event::Key(KeyboardEvent {
            state: KeyState::Down,
            key: Key::Character("r".into()),
            code: Code::KeyR,
            location: Default::default(),
            modifiers: Modifiers::empty(),
            repeat: false,
            is_composing: false,
        }));
        harness.rebuild();
        harness.paint();
        assert!(!crate::ui::menu::is_open());
        assert_eq!(state.renaming.get().as_deref(), Some("pr"));
    }

    /// The rename box goes, as Enter and Escape take it down, while it
    /// has the keyboard, and the keys it stood down are back.
    #[test]
    fn a_rename_put_away_gives_the_keys_back() {
        let (mut harness, state) = harness();
        state.renaming.set(Some("pr".into()));
        harness.rebuild();
        harness.paint();
        harness.rebuild();
        assert!(state.search_focused.get(), "the box has the keyboard");

        state.renaming.set(None);
        harness.rebuild();
        harness.paint();
        assert!(!state.search_focused.get());
    }

    /// The `...` on a hovered row opens the same menu, under it.
    #[test]
    fn a_rows_more_button_opens_its_menu_under_it() {
        let (mut harness, state) = harness();
        state.hovered_item.set(Some("quiet".into()));
        harness.rebuild();
        harness.paint();
        let row = find(harness.root_id(), "item row:quiet").unwrap();
        let more = find(row, "row more").unwrap().get_visual_rect_no_clip();
        harness.pointer_down(more.center().x, more.center().y);
        harness.rebuild();
        harness.paint();
        let panel = find(harness.root_id(), "menu-panel:0")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(panel.y0 >= more.y1, "{panel:?} under {more:?}");
        crate::ui::menu::close();
    }

    /// The pointer crossing rows rebuilds only the two rows it crosses,
    /// as it does all the time while the list scrolls under it.
    #[test]
    fn hovering_one_row_leaves_the_others_alone() {
        let (mut harness, state) = harness();
        let age = |harness: &HeadlessHarness| {
            find(find(harness.root_id(), "item row:pr").unwrap(), "row age").unwrap()
        };
        let before = age(&harness);
        state.hovered_item.set(Some("quiet".into()));
        harness.rebuild();
        state.hovered_item.set(None);
        harness.rebuild();
        assert_eq!(age(&harness), before);
    }

    /// A poll with a new row floats a pill over the list and moves
    /// nothing; a click anywhere on the pill, not only on Refresh, puts
    /// the row in.
    #[test]
    fn a_held_back_poll_floats_a_pill_and_refresh_shows_it() {
        let (mut harness, state) = harness();
        let row = find(harness.root_id(), "item row:quiet").unwrap();
        let before = row.get_visual_rect_no_clip();
        let pill = find(harness.root_id(), "news pill").unwrap();
        assert!(
            pill.get_visual_rect_no_clip().is_zero_area(),
            "hidden with nothing held"
        );

        let mut polled = state.items.get();
        polled.push(branch("fresh", "org/one"));
        state.apply(crate::backend::Event::ItemsPolled(polled));
        harness.rebuild();
        harness.paint();

        assert!(find(harness.root_id(), "item row:fresh").is_none());
        assert_eq!(row.get_visual_rect_no_clip(), before, "the rows stay put");
        let shown = pill.get_visual_rect_no_clip();
        assert!(shown.width() > 0.0 && shown.height() > 0.0);
        assert!(
            shown.y1 < before.y1 + 40.0,
            "the pill is at the top of the list: {shown:?}"
        );

        let refresh = find(harness.root_id(), "news refresh")
            .unwrap()
            .get_visual_rect_no_clip();
        let oval = find(harness.root_id(), "news pill oval")
            .unwrap()
            .get_visual_rect_no_clip();
        let (x, y) = (oval.x0 + 20.0, oval.center().y);
        assert!(
            x < refresh.x0,
            "the click lands on the words, left of Refresh"
        );
        harness.click(x, y);
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "item row:fresh").is_some());
        assert!(state.pending_items.get().is_none());
    }

    /// Every row of the drawer has Codex's shape: the title with the age
    /// at its right end, then the avatar, the repository, the number,
    /// and the churn under the age. Item rows and notification rows are
    /// the same shape at the same inset, and say the same things.
    #[test]
    fn every_row_is_the_title_and_age_over_the_byline() {
        let (mut harness, _) = harness();
        let row = find(harness.root_id(), "item row:pr").unwrap();
        let rect = row.get_visual_rect_no_clip();
        let title = find(row, "Pull pr").unwrap().get_visual_rect_no_clip();
        let age = find(row, "row age").unwrap().get_visual_rect_no_clip();
        let byline = find(row, "row byline").unwrap().get_visual_rect_no_clip();
        let avatar = find(row, "row avatar").unwrap().get_visual_rect_no_clip();
        let figures = find(row, "row figures").unwrap().get_visual_rect_no_clip();

        assert!(find(row, "1d").is_some(), "the age is a day, short");
        assert!(title.y1 <= byline.y0, "the title is over the byline");
        assert!(title.x1 <= age.x0, "the age is at the title's right end");
        // Right-aligned text's edges are within float noise of where they
        // go: its width is fractional, and the layout sums it back out.
        let near = |a: f64, b: f64| (a - b).abs() < 0.01;
        assert!(
            near(age.x1, rect.x1 - 13.0),
            "the age ends at the row's inset: {age:?}"
        );
        assert!(
            near(figures.x1, age.x1),
            "the figures end under the age: {figures:?}"
        );
        assert_eq!(avatar.x0, title.x0, "the avatar starts under the title");
        assert_eq!(
            avatar.width(),
            crate::ui::nav_row::AVATAR,
            "the author's, until a look finds who acted"
        );
        assert!(find(row, "org/one").is_some(), "the repository");
        assert!(find(row, "#57").is_some(), "then the number");
        assert!(find(row, "fence").is_none(), "never the branch");
        assert!(
            find(row, "+1,192").is_some() && find(row, "-36").is_some(),
            "then the churn"
        );

        // A notification row has the same bones at the same inset, and
        // says the same things of its pull request once it has been
        // looked at.
        click_tab(&mut harness, SidebarTab::Inbox);
        let thread = find(harness.root_id(), "notification row:11").unwrap();
        let thread_rect = thread.get_visual_rect_no_clip();
        assert_eq!((thread_rect.x0, thread_rect.x1), (rect.x0, rect.x1));
        assert_eq!(thread_rect.height(), rect.height());
        let thread_age = find(thread, "row age").unwrap().get_visual_rect_no_clip();
        assert!(
            near(thread_age.x1, age.x1),
            "the ages line up: {thread_age:?}"
        );
        let thread_figures = find(thread, "row figures")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(
            near(thread_figures.x1, age.x1),
            "and the figures: {thread_figures:?}"
        );
        assert!(find(thread, "#11").is_some(), "the number");
        assert!(
            find(thread, "review requested").is_some(),
            "then the review's eye"
        );
        assert!(
            find(thread, "+3").is_some() && find(thread, "-1").is_some(),
            "then the churn"
        );
        assert!(
            find(thread, "mention").is_none(),
            "the reason is the filter menu's, not the row's"
        );

        // One not looked at yet, and not a pull request, says only where
        // it is: no kind where the number goes, nothing where the churn
        // goes.
        let discussion = find(harness.root_id(), "notification row:12").unwrap();
        assert!(find(discussion, "#12").is_some());
        assert!(
            find(discussion, SubjectKind::Discussion.wire()).is_none(),
            "not the kind"
        );
        let figures = find(discussion, "row figures")
            .unwrap()
            .get_visual_rect_no_clip();
        assert_eq!(figures.width(), 0.0, "nothing at the right end");
        assert!(find(discussion, "mention").is_none());
    }

    /// An item row is bold and full black with the dot while the inbox
    /// has an unread notification about its pull request or issue, as the
    /// Notifications row for the same thread is, and steps back to the
    /// read title's lighter weight and grey the moment the thread is
    /// read, without being rebuilt; Mark Unread puts all three back. A row
    /// with nothing in the inbox about it is never bold.
    #[test]
    fn an_item_row_is_bold_and_dotted_while_its_notification_is_unread() {
        use floem::style::{FontWeight, TextColor};

        let (mut harness, state) = harness();
        let mut about_pr = notification(
            "57",
            "ORG/ONE",
            "About the pull",
            SubjectKind::PullRequest,
            true,
        );
        about_pr.subject.url = Some("https://api.github.com/repos/org/one/pulls/57".into());
        state
            .notifications
            .update(|threads| threads.push(about_pr.clone()));
        harness.rebuild();
        harness.paint();

        let row = find(harness.root_id(), "item row:pr").unwrap();
        let title = find(row, "Pull pr").unwrap();
        let dot = find(row, "unread dot").unwrap();
        assert_eq!(
            harness.get_computed_style(title).get(FontWeight),
            Some(theme::weight_emphasis()),
            "bold while unread"
        );
        assert_eq!(
            harness.get_computed_style(title).get(TextColor),
            Some(theme::nav_fg()),
            "and the full foreground"
        );
        let dot_rect = dot.get_visual_rect_no_clip();
        assert_eq!(dot_rect.width(), 7.0, "the dot is drawn");
        let age = find(row, "row age").unwrap().get_visual_rect_no_clip();
        assert!(dot_rect.x1 <= age.x0, "before the age");

        let other = find(harness.root_id(), "item row:quiet").unwrap();
        let other_title = find(other, "Branch quiet").unwrap();
        assert_eq!(
            harness.get_computed_style(other_title).get(FontWeight),
            Some(theme::weight_read()),
            "nothing in the inbox about it"
        );
        assert_eq!(
            harness.get_computed_style(other_title).get(TextColor),
            Some(theme::nav_read()),
            "so it is grey too"
        );
        assert_eq!(
            find(other, "unread dot")
                .unwrap()
                .get_visual_rect_no_clip()
                .width(),
            0.0
        );

        // Viewing the pull request reads the thread; the row follows.
        state.notifications.update(|threads| {
            threads
                .iter_mut()
                .find(|thread| thread.id == "57")
                .unwrap()
                .unread = false;
        });
        harness.rebuild();
        harness.paint();
        assert_eq!(
            find(harness.root_id(), "item row:pr").unwrap(),
            row,
            "the same row, restyled rather than rebuilt"
        );
        assert_eq!(
            harness.get_computed_style(title).get(FontWeight),
            Some(theme::weight_read()),
            "the read title's weight once read"
        );
        assert_eq!(
            harness.get_computed_style(title).get(TextColor),
            Some(theme::nav_read()),
            "and its grey"
        );
        assert_eq!(
            dot.get_visual_rect_no_clip().width(),
            0.0,
            "the dot is gone"
        );

        // Mark Unread puts the reminder back, and the row with it.
        state.notifications.update(|threads| {
            let thread = threads.iter_mut().find(|thread| thread.id == "57").unwrap();
            thread.unread = true;
            thread.local_unread = true;
        });
        harness.rebuild();
        harness.paint();
        assert_eq!(
            harness.get_computed_style(title).get(FontWeight),
            Some(theme::weight_emphasis())
        );
        assert_eq!(
            harness.get_computed_style(title).get(TextColor),
            Some(theme::nav_fg())
        );
        assert_eq!(dot.get_visual_rect_no_clip().width(), 7.0);
    }

    /// A notification row is bold and full black with the dot while
    /// GitHub has it unread, and steps back to the read title's lighter
    /// weight and grey once the thread is read.
    #[test]
    fn a_notification_row_unbolds_once_its_thread_is_read() {
        use floem::style::{FontWeight, TextColor};

        let (mut harness, state) = harness();
        click_tab(&mut harness, SidebarTab::Inbox);
        let row = find(harness.root_id(), "notification row:11").unwrap();
        let title = find(row, "Unread pull request").unwrap();
        assert_eq!(
            harness.get_computed_style(title).get(FontWeight),
            Some(theme::weight_emphasis())
        );
        assert_eq!(
            harness.get_computed_style(title).get(TextColor),
            Some(theme::nav_fg())
        );
        assert_eq!(
            find(row, "unread dot")
                .unwrap()
                .get_visual_rect_no_clip()
                .width(),
            7.0
        );

        state.notifications.update(|threads| {
            threads
                .iter_mut()
                .find(|thread| thread.id == "11")
                .unwrap()
                .unread = false;
        });
        harness.rebuild();
        harness.paint();
        let row = find(harness.root_id(), "notification row:11").unwrap();
        let title = find(row, "Unread pull request").unwrap();
        assert_eq!(
            harness.get_computed_style(title).get(FontWeight),
            Some(theme::weight_read())
        );
        assert_eq!(
            harness.get_computed_style(title).get(TextColor),
            Some(theme::nav_read())
        );
        assert_eq!(
            find(row, "unread dot")
                .unwrap()
                .get_visual_rect_no_clip()
                .width(),
            0.0
        );
    }

    #[test]
    fn a_notifications_face_is_whoever_opened_it_and_the_repositorys_until_known() {
        let (mut harness, state) = harness();
        click_tab(&mut harness, SidebarTab::Inbox);

        // No picture has arrived, so each face is its seed's initial.
        let looked = find(harness.root_id(), "notification row:11").unwrap();
        let avatar = find(looked, "row avatar").unwrap();
        assert!(
            find(avatar, "S").is_some(),
            "someone's, who opened the pull request"
        );

        let unlooked = find(harness.root_id(), "notification row:12").unwrap();
        let avatar = find(unlooked, "row avatar").unwrap();
        assert!(find(avatar, "O").is_some(), "org's, which nobody opened");

        // Once a look has found who acted there, they are the faces.
        state.notifications.update(|threads| {
            let snapshot = threads
                .iter_mut()
                .find(|t| t.id == "11")
                .unwrap()
                .subject_snapshot
                .as_mut()
                .unwrap();
            snapshot.participants = Some(vec![
                perch_core::Participant {
                    login: "zed".into(),
                    avatar_url: String::new(),
                },
                perch_core::Participant {
                    login: "someone".into(),
                    avatar_url: String::new(),
                },
            ]);
        });
        harness.rebuild();
        harness.paint();
        let looked = find(harness.root_id(), "notification row:11").unwrap();
        assert!(
            find(find(looked, "row face:0").unwrap(), "S").is_some(),
            "the earlier behind"
        );
        assert!(
            find(find(looked, "row face:1").unwrap(), "Z").is_some(),
            "the most recent in front"
        );
    }

    /// Once a look has found who acted last, a row stacks them as
    /// GitHub's inbox does: the most recent at the right and in front,
    /// each face ringed in the row's own colour, which follows the row's
    /// hover.
    #[test]
    fn a_rows_faces_are_who_acted_last_the_most_recent_in_front() {
        use floem::peniko::Brush;
        use floem::style::Background;
        use perch_core::Participant;

        let (mut harness, state) = harness();
        let who = |login: &str| Participant {
            login: login.into(),
            avatar_url: String::new(),
        };
        state.apply(crate::backend::Event::Participants(vec![(
            (
                "org/one".parse().unwrap(),
                perch_core::ItemKind::PullRequest,
                57,
            ),
            vec![who("recent"), who("middle"), who("earliest")],
        )]));
        harness.rebuild();
        harness.paint();

        let row = find(harness.root_id(), "item row:pr").unwrap();
        let faces: Vec<_> = (0..3)
            .map(|i| find(row, &format!("row face:{i}")).unwrap())
            .collect();
        assert!(find(faces[0], "E").is_some(), "the earliest at the left");
        assert!(find(faces[1], "M").is_some());
        assert!(
            find(faces[2], "R").is_some(),
            "the most recent at the right"
        );
        let rects: Vec<_> = faces.iter().map(|f| f.get_visual_rect_no_clip()).collect();
        for pair in rects.windows(2) {
            assert!(
                pair[0].x0 < pair[1].x0 && pair[1].x0 < pair[0].x1,
                "the faces overlap: {pair:?}"
            );
        }
        let avatar = find(row, "row avatar").unwrap().get_visual_rect_no_clip();
        let step = crate::ui::nav_row::FACE_STEP;
        assert_eq!(avatar.width(), crate::ui::nav_row::AVATAR + 2.0 * step);

        let ring = |harness: &HeadlessHarness| {
            let row = find(harness.root_id(), "item row:pr").unwrap();
            harness
                .get_computed_style(find(row, "row face:2").unwrap())
                .get(Background)
        };
        assert_eq!(ring(&harness), Some(Brush::Solid(theme::nav_canvas())));
        let rect = row.get_visual_rect_no_clip();
        harness.pointer_move(rect.center().x, rect.center().y);
        harness.rebuild();
        harness.paint();
        assert_eq!(
            ring(&harness),
            Some(Brush::Solid(theme::nav_hover())),
            "the ring follows the row's wash"
        );
    }

    /// The window with no item open, all of it dark once the system is.
    #[test]
    fn goes_dark_with_the_system() {
        let mut harness = window().0;
        let left = crate::theme::dark_check::light_left(&mut harness);
        assert!(
            left.is_empty(),
            "light colours left in dark:\n{}",
            left.join("\n")
        );
    }

    /// A downloaded update puts its restart in the login's place, inside
    /// the drawer at its narrowest and beside the footer's buttons, and a
    /// press asks the backend to install it.
    #[test]
    fn a_waiting_update_is_restarted_from_the_footer() {
        let root = TestRoot::new();
        let state = AppState::new();
        state.sidebar_width.set(theme::SIDEBAR_MIN_WIDTH);
        state.viewer.set(Some(("me".into(), String::new())));
        let review = crate::review::model::ReviewState::new();
        let (backend, mut commands) = Backend::recording();
        let view = crate::ui::app_view(state, review, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1200.0, 760.0);
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "update-button").is_none());

        state.update.set(UpdateStatus::Ready {
            version: "0.2.0".into(),
        });
        harness.rebuild();
        harness.paint();
        let button = find(harness.root_id(), "update-button")
            .unwrap()
            .get_visual_rect_no_clip();
        let footer = find(harness.root_id(), "drawer footer")
            .unwrap()
            .get_visual_rect_no_clip();
        let feedback = find(harness.root_id(), "feedback-button")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(button.width() > 60.0, "{button:?}");
        assert!(
            button.y0 >= footer.y0 && button.y1 <= footer.y1,
            "{button:?} in {footer:?}"
        );
        assert!(
            button.x1 <= feedback.x0,
            "{button:?} runs into {feedback:?}"
        );
        assert!(feedback.x1 <= theme::SIDEBAR_MIN_WIDTH, "{feedback:?}");

        harness.click(button.center().x, button.center().y);
        assert_eq!(
            state.update.get(),
            UpdateStatus::Installing {
                version: "0.2.0".into()
            }
        );
        match commands.try_recv() {
            Ok(crate::backend::Command::InstallUpdate { version }) => assert_eq!(version, "0.2.0"),
            other => panic!("expected InstallUpdate, got {other:?}"),
        }
    }

    /// The face, the login and the inline host tag are one button
    /// in the footer, whose menu lists the environments with the window's
    /// own checked, who is signed in there beside it, and the way to
    /// Settings for a host not yet connected to.
    #[test]
    fn the_login_at_the_drawer_s_foot_is_the_menu_of_environments() {
        let (mut harness, state) = window();
        state.viewer.set(Some(("me".into(), String::new())));
        harness.rebuild();
        harness.paint();
        let rect = |harness: &HeadlessHarness, name: &str| {
            find(harness.root_id(), name)
                .unwrap_or_else(|| panic!("no {name}"))
                .get_visual_rect_no_clip()
        };
        let footer = rect(&harness, "drawer footer");
        let switch = rect(&harness, "window-environment");
        assert_eq!(switch.x0 + SWITCH_PADDING, theme::NAV_GUTTER, "{switch:?}");
        assert!(
            switch.y0 >= footer.y0 && switch.y1 <= footer.y1,
            "{switch:?} in {footer:?}"
        );
        let name = rect(&harness, "window-environment-name");
        let login = rect(&harness, "window-login");
        assert!(name.x0 > login.x1 && (name.center().y - login.center().y).abs() < 1.0);
        assert!(
            name.x0 > switch.x0 && name.x1 < switch.x1,
            "{name:?} in {switch:?}"
        );

        let here = perch_engine::host::HERE_FIRST;
        let opener = find(harness.root_id(), "window-environment").unwrap();
        assert_eq!(
            environment_menu(state, Some(opener)).outline(),
            [&format!("✓ {here}"), "—", "Connect to SSH host…"]
        );
        state.place.set(crate::remote::Place::Host {
            host: "me@devbox:2222".into(),
            home: Default::default(),
            data_root: Default::default(),
        });
        harness.rebuild();
        assert!(find(opener, "devbox").is_some());
        let menu = environment_menu(state, Some(opener));
        assert_eq!(
            menu.outline(),
            [here, "✓ me@devbox:2222", "—", "Connect to SSH host…"]
        );
        menu.choose("Connect to SSH host…");
        assert!(state.settings.open.get_untracked());
        assert_eq!(
            state.settings.section.get_untracked(),
            crate::ui::settings::Section::Environment
        );
        crate::ui::settings::close(state, false);

        // A press opens it, over the footer: there is no room under.
        harness.rebuild();
        harness.paint();
        assert!(!crate::ui::menu::is_open());
        harness.pointer_down(switch.center().x, switch.center().y);
        harness.pointer_up(switch.center().x, switch.center().y);
        assert!(crate::ui::menu::is_open());
        crate::ui::menu::close();
        state.place.set(crate::remote::Place::ThisMac);
    }

    /// The whole window, so the drawer sits where it does in the app: at
    /// the left edge, with the lights lane inside it.
    fn window() -> (HeadlessHarness, AppState) {
        let root = TestRoot::new();
        let state = AppState::new();
        let review = crate::review::model::ReviewState::new();
        let view = crate::ui::app_view(state, review, Rc::new(Backend::detached()));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1200.0, 760.0);
        harness.rebuild();
        harness.paint();
        (harness, state)
    }

    fn drawer_right_edge(harness: &HeadlessHarness) -> f64 {
        find(harness.root_id(), "sidebar resize handle")
            .unwrap()
            .get_visual_rect_no_clip()
            .x1
            - 3.0
    }

    #[test]
    fn the_drawer_edge_follows_the_pointer_while_resizing() {
        let (mut harness, state) = window();
        assert_eq!(state.sidebar_width.get(), theme::SIDEBAR_WIDTH);
        assert_eq!(drawer_right_edge(&harness), theme::SIDEBAR_WIDTH);

        // Grab the edge and nudge it one pixel: the drawer must not jump.
        let y = 300.0;
        let grab = theme::SIDEBAR_WIDTH - 1.0;
        harness.pointer_down(grab, y);
        harness.pointer_move(grab + 1.0, y);
        assert!(state.sidebar_resizing.get());
        assert_eq!(state.sidebar_width.get(), grab + 1.0);

        // Then the edge tracks the pointer, in both directions.
        harness.pointer_move(480.0, y);
        assert_eq!(state.sidebar_width.get(), 480.0);
        harness.rebuild();
        harness.paint();
        assert_eq!(drawer_right_edge(&harness), 480.0);
        harness.pointer_move(400.0, y);
        assert_eq!(state.sidebar_width.get(), 400.0);

        // Past either limit the width stops at the limit.
        harness.pointer_move(900.0, y);
        assert_eq!(state.sidebar_width.get(), theme::SIDEBAR_MAX_WIDTH);
        harness.pointer_move(100.0, y);
        assert_eq!(state.sidebar_width.get(), theme::SIDEBAR_MIN_WIDTH);

        harness.pointer_up(100.0, y);
        assert!(!state.sidebar_resizing.get());
        assert_eq!(state.sidebar_width.get(), theme::SIDEBAR_MIN_WIDTH);
    }

    #[test]
    fn browse_menu_and_query_respect_forge_browse_capabilities() {
        let (_harness, state) = harness();
        state.apply(crate::backend::Event::Forges(
            perch_forge::ForgeSnapshot::from_summaries(vec![perch_forge::ForgeSummary {
                id: perch_core::ForgeId::new("bb").unwrap(),
                kind: perch_core::ForgeKind::BitbucketCloud,
                host: "bitbucket.org".into(),
                web_base_path: None,
                plain_http: false,
                capabilities: perch_forge::ForgeCapabilities::CI_CHECKS,
                experimental: false,
                auth_status: perch_forge::ForgeAuthStatus::Connected { viewer: None },
                viewer_identity: None,
            }]),
        ));
        state.repos.set(Vec::new());
        set_filters(state, |f| {
            f.tab = SidebarTab::Browse;
            f.repository = None;
            f.browse.view = BrowseView::Yours;
        });
        assert_eq!(
            state.browse_query(),
            None,
            "involvement browse query is suppressed when no forge supports BROWSE_INVOLVEMENT"
        );
        let menu = browse_menu(state);
        assert_eq!(menu.submenu_named("View").unwrap().outline(), ["✓ All"]);
        let repos = menu.submenu_named("Repository").unwrap().outline();
        assert!(
            repos.iter().any(|r| r.contains("(All repositories)")),
            "All repositories should be disabled without BROWSE_ALL_REPOS or declared repos: {repos:?}"
        );

        // Switching to a Bitbucket repo while `BrowseView::Yours` is selected from another tab
        // must degrade both the query and the View submenu cleanly to `All`.
        set_filters(state, |f| {
            f.repository = Some("bitbucket.org/ws/repo".parse().unwrap());
            f.browse.view = BrowseView::Yours;
        });
        assert!(
            state
                .browse_query()
                .is_some_and(|q| !q.contains("involves:")),
            "expected degraded All query for Bitbucket repo, got {:?}",
            state.browse_query()
        );
        let menu = browse_menu(state);
        assert_eq!(menu.submenu_named("View").unwrap().outline(), ["✓ All"]);

        // Both Bitbucket dialects can filter by authors and reviewers only.
        state.forges.update(|forges| {
            forges[0].capabilities |= perch_forge::ForgeCapabilities::BROWSE_INVOLVEMENT
        });
        set_filters(state, |f| f.browse.view = BrowseView::Mentioned);
        let menu = browse_menu(state);
        assert_eq!(
            menu.submenu_named("View").unwrap().outline(),
            ["Review requested", "Yours", "✓ All"]
        );

        // An unconfigured ambient GitHub account must not lend its filters
        // to Bitbucket's cross-repository search.
        state.forges.update(|forges| {
            let mut github = forges[0].clone();
            github.kind = perch_core::ForgeKind::GitHub;
            github.id = perch_core::ForgeId::new("github").unwrap();
            github.host = "github.com".into();
            github.auth_status = perch_forge::ForgeAuthStatus::Unconfigured;
            github.capabilities = perch_forge::ForgeCapabilities::empty();
            forges.push(github);
        });
        state.repos.set(vec![perch_core::DeclaredRepo {
            identity: "bitbucket.org/ws/repo".parse().unwrap(),
            name: "repo".into(),
        }]);
        set_filters(state, |f| f.repository = None);
        let menu = browse_menu(state);
        assert_eq!(
            menu.submenu_named("View").unwrap().outline(),
            ["Review requested", "Yours", "✓ All"]
        );
        assert!(menu
            .submenu_named("Repository")
            .unwrap()
            .outline()
            .contains(&"✓ All repositories".into()));
    }

    #[test]
    fn large_unpinned_worktree_list_virtualizes_and_falls_back_on_confirm() {
        let (mut harness, state) = harness();
        let items: Vec<Item> = (0..40)
            .map(|i| {
                let mut item = pull_request(&format!("wt-{i:02}"), "org/one", "alice");
                item.checkout = Some(perch_core::ItemCheckout {
                    branch: format!("feat-{i:02}"),
                    base_ref: "main".into(),
                    head_sha: format!("sha{i:02}"),
                    path: std::path::PathBuf::from(format!("/tmp/wt-{i:02}")),
                    owned: true,
                    on_disk: true,
                    churn: None,
                    last_seen_head: None,
                    divergence: None,
                    source: None,
                });
                item
            })
            .collect();
        state.items.set(items);
        set_filters(state, |f| f.tab = SidebarTab::Worktrees);
        repaint(&mut harness);

        fn count_rows(id: floem::ViewId) -> usize {
            let self_hit = usize::from(id.debug_name().starts_with("item row:"));
            self_hit + id.children().into_iter().map(count_rows).sum::<usize>()
        }

        let mounted = count_rows(harness.root_id());
        assert!(
            mounted > 0 && mounted < 40,
            "expected virtual_stack to mount a bounded visible window (< 40 rows), got {mounted}"
        );

        // Requesting delete confirmation switches to the non-virtualized list so
        // variable-height inline confirmation rows render cleanly.
        state.confirm_delete.set(Some("wt-00".into()));
        repaint(&mut harness);
        assert_eq!(
            count_rows(harness.root_id()),
            40,
            "confirm_delete should fall back to mounting all rows"
        );
    }
}
