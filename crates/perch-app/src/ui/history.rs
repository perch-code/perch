//! Back and Forward, as VS Code has them: through the places the window
//! has shown, across items, Conversation and Code, the files and lines in
//! them, and the new-work view. Click an arrow to move one step or hold
//! it to pick a destination. The review keeps the history. Opening a
//! different item needs the window's backend.

use std::rc::Rc;

use floem::action::TimerToken;
use floem::prelude::*;
use floem::ui_events::pointer::PointerButton;
use floem::views::{Container, Decorators, Stack};

use crate::backend::Backend;
use crate::icons::{self, SidebarIcon};
use crate::keymap::{self, Action};
use crate::review::model::{Place, ReviewState, Spot, HISTORY_CAP};
use crate::state::AppState;
use crate::theme;
use crate::ui::menu::{self, Menu};

const MENU_LIMIT: usize = 10;

/// Go back, or forward, one place. A place on an item that is gone from
/// the sidebar is passed over for the one beyond it.
pub fn travel(state: AppState, review: ReviewState, backend: &Rc<Backend>, back: bool) {
    for _ in 0..=HISTORY_CAP {
        let Some(place) = review.travel(back) else {
            return;
        };
        if open(state, review, backend, place) {
            return;
        }
    }
}

/// Finish a move outside the open item. A deleted item is no longer a stop.
fn open(state: AppState, review: ReviewState, backend: &Backend, place: Place) -> bool {
    if place.spot == Spot::NewWork {
        review.travel_to_new_work(|| super::new_work::open(state, backend));
        return true;
    }
    let Some(item) = place.item.as_deref().and_then(|id| state.item(id)) else {
        return false;
    };
    review.travel_to(place, |_| {
        super::open_item(state, review, backend, &item, super::ItemOpen::History);
    });
    true
}

fn label(state: AppState, review: ReviewState, place: &Place) -> Option<(SidebarIcon, String)> {
    if place.spot == Spot::NewWork {
        return Some((SidebarIcon::Branch, "New worktree".into()));
    }
    let id = place.item.as_deref()?;
    let open = review.item.get_untracked();
    state.items.with_untracked(|items| {
        let item = items
            .iter()
            .find(|i| i.id == id)
            .or_else(|| open.as_deref().filter(|i| i.id == id))?;
        let title = item.title().trim();
        let Some(subject) = &item.subject else {
            return Some((SidebarIcon::Branch, title.to_owned()));
        };
        let icon = match subject.kind() {
            perch_core::ItemKind::PullRequest => SidebarIcon::PullRequest,
            perch_core::ItemKind::Issue => SidebarIcon::Issue,
        };
        let reference = subject
            .kind()
            .reference(state.forge_kind_for_repo(subject.repo()), subject.number());
        let label = if title.is_empty() {
            reference
        } else {
            format!("{reference} · {title}")
        };
        Some((icon, label))
    })
}

fn history_menu(state: AppState, review: ReviewState, backend: &Rc<Backend>, back: bool) -> Menu {
    let current = review.current_place();
    let history = review.history.get_untracked();
    // Count before dropping missing items so each row keeps its position
    // in the stack, even on a second visit to the same place.
    let rows = history
        .places(back, current.as_ref())
        .enumerate()
        .filter_map(|(skip, place)| Some((skip, place, label(state, review, place)?)))
        .take(MENU_LIMIT);
    let mut menu = Menu::new();
    for (skip, place, (icon, title)) in rows {
        let backend = backend.clone();
        let place = place.clone();
        menu = menu.item(title, |row| {
            let row = row.icon(icon).icon_tint(theme::fg_muted);
            let row = match &place.spot {
                Spot::Line { path, line } => {
                    // Keep the file and its parent in view even for deep paths.
                    let start = path.rmatch_indices('/').nth(1).map_or(0, |(i, _)| i + 1);
                    row.detail(format!("{}:{}", &path[start..], line + 1))
                }
                Spot::Code => row.detail("Code"),
                Spot::Conversation => row.detail("Conversation"),
                Spot::Opening | Spot::NewWork => row,
            };
            row.action(move || jump(state, review, &backend, back, skip, &place))
        });
    }
    if back && menu.is_empty() && review.new_work_open.get_untracked() && !review.is_showing() {
        let backend = backend.clone();
        return menu.item("Back to sidebar", |row| {
            row.icon(SidebarIcon::Drawer)
                .action(move || travel(state, review, &backend, true))
        });
    }
    menu
}

fn jump(
    state: AppState,
    review: ReviewState,
    backend: &Backend,
    back: bool,
    skip: usize,
    target: &Place,
) {
    // Loading or removing an item can change the list while the menu is up.
    let current = review.current_place();
    let matches = review
        .history
        .with_untracked(|h| h.places(back, current.as_ref()).nth(skip) == Some(target));
    if !matches || label(state, review, target).is_none() {
        return;
    }
    if let Some(place) = review.travel_past(back, skip) {
        open(state, review, backend, place);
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

/// The headless harness has no timer loop. Let tests fire the same callback.
fn after_hold(fire: impl FnOnce(TimerToken) + 'static) -> TimerToken {
    #[cfg(not(test))]
    return floem::action::exec_after(std::time::Duration::from_millis(400), fire);
    #[cfg(test)]
    {
        let token = TimerToken::next();
        tests::HOLDS.with(|holds| holds.borrow_mut().push(Box::new(move || fire(token))));
        token
    }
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
    let button = Container::new(crate::ui::widgets::with_shortcut_in_place(action, icon));
    let id = button.id();
    let pending = RwSignal::new(None::<TimerToken>);
    let showing = RwSignal::new(false);
    let cancel = move || {
        if let Some(token) = pending.try_get_untracked().flatten() {
            pending.set(None);
            token.cancel();
        }
    };
    let held_backend = backend.clone();
    let button = button
        .on_event_cont(el::PointerDown, move |_, press: &PointerButtonEvent| {
            if press.button != Some(PointerButton::Primary) || !can() {
                return;
            }
            cancel();
            let backend = held_backend.clone();
            let restore = state.keyboard.get_untracked();
            pending.set(Some(after_hold(move |token| {
                if pending.try_get_untracked() != Some(Some(token)) {
                    return;
                }
                pending.set(None);
                if !id.is_valid() || id.is_hidden() || menu::is_open() {
                    return;
                }
                let menu = history_menu(state, review, &backend, back);
                if !menu.is_empty() {
                    showing.set(true);
                    menu::open_held(
                        id,
                        menu.return_focus(restore)
                            .on_close(move || showing.set(false)),
                    );
                }
            })));
        })
        .on_event_cont(el::PointerLeave, move |_, _| cancel())
        .on_event_cont(el::PointerCancel, move |_, _| cancel())
        .on_event_cont(el::WindowLostFocus, move |_, _| cancel())
        .on_cleanup(cancel)
        // Only a release while the timer is still pending is a single step,
        // even if Escape dismissed the menu before the button came up.
        .on_event_stop(el::PointerUp, move |_, up: &PointerButtonEvent| {
            if up.button == Some(PointerButton::Primary) && pending.get_untracked().is_some() {
                cancel();
                if can() {
                    travel(state, review, &backend, back);
                }
            }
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
                crate::ui::widgets::clickable(s)
                    .hover(|s| s.background(theme::nav_hover()))
                    .apply_if(showing.get(), |s| s.background(theme::nav_hover()))
            } else {
                s.selectable(false)
            }
        });
    // The tip takes the pointer as the button does: the arrows sit in a
    // bar that lets the pointer through, floem passes pointer events by
    // a view that inherits that, and a deaf tip never opens.
    crate::review::cards::tip_with(button, move || {
        let tip = keymap::tip(action.title(), action);
        if can() {
            format!("{tip} · Hold for history")
        } else {
            tip
        }
    })
    .debug_name(if back { "back tip" } else { "forward tip" })
    .style(|s| s.pointer_events_auto())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::header::tests::{pull_request_harness, rect};
    use crate::review::model::ItemTab;
    use floem::headless::HeadlessHarness;
    use perch_core::{Item, ItemSubject};
    use perch_engine::test_support::{issue, pull_request};
    use std::cell::RefCell;

    thread_local! {
        pub(super) static HOLDS: RefCell<Vec<Box<dyn FnOnce()>>> = RefCell::default();
    }

    fn settle(harness: &mut HeadlessHarness) {
        for _ in 0..3 {
            harness.rebuild();
            harness.paint();
        }
    }

    fn wait(harness: &mut HeadlessHarness) {
        for fire in HOLDS.take() {
            fire();
        }
        settle(harness);
    }

    fn hold(harness: &mut HeadlessHarness, name: &str) {
        let at = rect(harness, name).center();
        harness.pointer_move(at.x, at.y);
        harness.pointer_down(at.x, at.y);
        wait(harness);
        harness.pointer_up(at.x, at.y);
        settle(harness);
    }

    fn place(id: &str, spot: Spot) -> Place {
        Place {
            item: Some(id.to_string()),
            spot,
        }
    }

    #[test]
    fn holding_either_arrow_lists_places_and_jumps_past_items_in_one_move() {
        let (mut harness, app, review) = pull_request_harness();
        let mut other = (*review.item.get().unwrap()).clone();
        other.id = "issue".into();
        other.subject = Some(ItemSubject::Issue(issue("")));
        app.items.set(vec![other]);
        review.history.update(|h| {
            h.push(place("pr", Spot::Code));
            h.push(place("deleted", Spot::Conversation));
            h.push(place("issue", Spot::Conversation));
            h.push(place("pr", Spot::Conversation));
        });
        settle(&mut harness);

        for (arrow, before, after) in [
            ("back tip", ItemTab::Conversation, ItemTab::Code),
            ("forward tip", ItemTab::Code, ItemTab::Conversation),
        ] {
            let old = review.history.get();
            hold(&mut harness, arrow);
            assert!(menu::is_open());
            assert_eq!(review.history.get(), old, "release took a step");
            assert_eq!(review.tab.get(), before);
            let panel = rect(&harness, "menu-panel:0");
            let trigger = rect(&harness, arrow);
            assert!(panel.y0 >= trigger.y1 && (panel.x0 - trigger.x0).abs() < 1.0);
            let first = rect(&harness, "menu-row:#7 · Fence the manifest");
            let second = rect(&harness, "menu-row:#812 · pull 812");
            assert!(first.y1 <= second.y0);
            harness.click(second.center().x, second.center().y);
            settle(&mut harness);
            assert!(!menu::is_open());
            assert_eq!(review.tab.get(), after);
            assert!(review.is_item("pr"));
        }
        // A short press still goes one item back.
        let at = rect(&harness, "back tip").center();
        harness.click(at.x, at.y);
        wait(&mut harness);
        assert!(!menu::is_open());
        assert_eq!(app.open_item.get().as_deref(), Some("issue"));
    }

    #[test]
    fn leaving_the_arrow_cancels_the_hold_and_disabled_arrows_do_nothing() {
        let (mut harness, _, review) = pull_request_harness();
        review.history.update(|h| h.push(place("pr", Spot::Code)));
        settle(&mut harness);
        hold(&mut harness, "forward tip");
        assert!(!menu::is_open());
        let at = rect(&harness, "back tip").center();
        harness.pointer_move(at.x, at.y);
        harness.pointer_down(at.x, at.y);
        harness.pointer_move(at.x, at.y + 60.0);
        wait(&mut harness);
        harness.pointer_up(at.x, at.y + 60.0);
        assert!(!menu::is_open());
        assert_eq!(review.tab.get(), ItemTab::Conversation);
    }

    #[test]
    fn a_held_press_can_drag_to_a_row_or_escape_before_release() {
        let (mut harness, _, review) = pull_request_harness();
        review.history.update(|h| h.push(place("pr", Spot::Code)));
        settle(&mut harness);
        let at = rect(&harness, "back tip").center();
        harness.pointer_move(at.x, at.y);
        harness.pointer_down(at.x, at.y);
        wait(&mut harness);
        assert!(menu::is_open());
        harness.dispatch_event(crate::ui::tests::key(
            Code::Escape,
            Key::Named(NamedKey::Escape),
            Modifiers::empty(),
        ));
        settle(&mut harness);
        assert!(!menu::is_open());
        harness.pointer_up(at.x, at.y);
        assert_eq!(review.tab.get(), ItemTab::Conversation);

        harness.pointer_down(at.x, at.y);
        wait(&mut harness);
        let row = rect(&harness, "menu-row:#812 · pull 812").center();
        harness.pointer_move(row.x, row.y);
        harness.pointer_up(row.x, row.y);
        settle(&mut harness);
        assert!(!menu::is_open());
        assert_eq!(review.tab.get(), ItemTab::Code);
    }

    #[test]
    fn history_lists_the_nearest_reachable_places_with_native_numbers_and_lines() {
        let app = AppState::new();
        let review = ReviewState::new();
        let backend = Rc::new(Backend::detached());
        let mut pr = pull_request(42);
        pr.repo = "gitlab.com/group/project".parse().unwrap();
        let mut item = Item::new(&pr.repo, "2026-09-18T10:00:00Z".parse().unwrap());
        item.id = "mr".into();
        item.subject = Some(ItemSubject::PullRequest(pr));
        app.items.set(vec![item]);
        review.history.update(|h| {
            for line in 0..20 {
                h.push(place(
                    "mr",
                    Spot::Line {
                        path: "crates/slatedb/src/db.rs".into(),
                        line,
                    },
                ));
            }
            h.push(place("gone", Spot::Opening));
            h.push(Place {
                item: None,
                spot: Spot::NewWork,
            });
        });
        let menu = history_menu(app, review, &backend, true);
        let rows: Vec<_> = menu
            .rows()
            .map(|row| match row {
                menu::Row::Item(i) => (i.label(), i.detail_text()),
                _ => panic!("expected a destination"),
            })
            .collect();
        assert_eq!(rows.len(), MENU_LIMIT);
        assert_eq!(rows[0], ("New worktree", None));
        assert_eq!(rows[1], ("!42 · pull 42", Some("src/db.rs:20")));
        assert_eq!(rows[9], ("!42 · pull 42", Some("src/db.rs:12")));

        // Losing the selected item while the menu is up must not land on another.
        let before = review.history.get();
        app.items.set(Vec::new());
        menu.choose("!42 · pull 42");
        assert_eq!(review.history.get(), before);
    }
}
