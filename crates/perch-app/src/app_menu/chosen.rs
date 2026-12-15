//! How an item in the menu bar does what its key does. It sends the
//! window a press no keyboard makes, naming the item's command: to the
//! root of the window's views for one of the window's actions, or to
//! whatever has the keyboard for one of a box's own. A handler asking
//! whether a key is an action's (`keymap::pressed`) hears that press as
//! the command's action: so the item does what the key would there,
//! whatever keys the action has now, or none, and what each action does
//! stays said in one place, the handlers.

use std::cell::Cell;
use std::time::{Duration, Instant};

use floem::ui_events::keyboard::{Code, Key, KeyboardEvent, NamedKey};

use crate::keymap::Action;

/// What an item asks the window for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// What `Action`'s key does.
    Action(Action),
    /// A heading in the box being written in, which no key makes.
    Heading,
}

/// How long a press sent is heard as its command: well past the next
/// update, when the window hears it, and short of any real press of a
/// key the keyboard can't name coming to be taken for it.
const HEARD_FOR: Duration = Duration::from_secs(2);

thread_local! {
    /// The command the last press sent was for, and when it was sent.
    static SENT: Cell<Option<(Command, Instant)>> = const { Cell::new(None) };
}

/// The press the menu sends: a key no keyboard names.
#[cfg(any(target_os = "macos", test))]
fn press() -> KeyboardEvent {
    KeyboardEvent {
        state: floem::ui_events::keyboard::KeyState::Down,
        key: Key::Named(NamedKey::Unidentified),
        code: Code::Unidentified,
        location: Default::default(),
        modifiers: Default::default(),
        repeat: false,
        is_composing: false,
    }
}

/// Where a command's press goes.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum To {
    /// The root of the window's views, whose handlers hear the window's
    /// keys: there wherever the keyboard is, past a box that keeps every
    /// key it is sent, as the code editor does, and past a menu laid
    /// over the window with the keyboard in it.
    Root,
    /// Whatever has the keyboard, down from the window and back up, as a
    /// key goes: for a box's own commands, as the styles of the one being
    /// written in.
    Keyboard,
}

/// Have the window whose views `root` is the root of do `command`, at
/// its next update.
#[cfg(any(target_os = "macos", test))]
pub fn send(root: floem::ViewId, command: Command, to: To) {
    SENT.set(Some((command, Instant::now())));
    let route = match to {
        To::Root => floem::event::RouteKind::Directed {
            target: root.into(),
            phases: floem::context::Phases::STANDARD,
        },
        To::Keyboard => floem::event::RouteKind::Focused {
            phases: floem::context::Phases::STANDARD,
        },
    };
    root.route_event(floem::event::Event::Key(press()), route);
}

/// Press `key`, writing `character`, in the window whose views `root`
/// is the root of, as the keyboard would: for Cut, Copy, Paste and the
/// rest of the Edit menu, which are the box with the keyboard's own
/// keys.
#[cfg(any(target_os = "macos", test))]
pub fn send_key(root: floem::ViewId, key: crate::ui::menu::Shortcut, character: &str) {
    let press = KeyboardEvent {
        key: Key::Character(character.into()),
        code: key.code,
        modifiers: key.modifiers,
        ..press()
    };
    root.route_event(
        floem::event::Event::Key(press),
        floem::event::RouteKind::Focused {
            phases: floem::context::Phases::STANDARD,
        },
    );
}

/// The command `key` was sent for, when it is the menu's press.
pub fn chosen(key: &KeyboardEvent) -> Option<Command> {
    if key.code != Code::Unidentified || key.key != Key::Named(NamedKey::Unidentified) {
        return None;
    }
    SENT.get()
        .filter(|(_, at)| at.elapsed() < HEARD_FOR)
        .map(|(command, _)| command)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A press the keyboard makes is never the menu's, even one of a key
    /// it can't name; the menu's is its command's while it is fresh.
    #[test]
    fn only_the_menus_press_is_heard_as_a_command() {
        SENT.set(Some((Command::Heading, Instant::now())));
        assert_eq!(chosen(&press()), Some(Command::Heading));
        let typed = KeyboardEvent {
            key: Key::Character("a".into()),
            code: Code::KeyA,
            ..press()
        };
        assert_eq!(chosen(&typed), None);
        let unnamed = KeyboardEvent {
            key: Key::Named(NamedKey::Unidentified),
            code: Code::KeyA,
            ..press()
        };
        assert_eq!(chosen(&unnamed), None);
        if let Some(long_ago) = Instant::now().checked_sub(HEARD_FOR) {
            SENT.set(Some((Command::Heading, long_ago)));
            assert_eq!(chosen(&press()), None, "stale");
        }
        SENT.set(None);
    }

    /// The menu's press is its action's, wherever the keyboard is and
    /// whatever keys the action has, and no other action's.
    #[test]
    fn the_menus_press_is_its_actions_and_no_others() {
        let _keymap =
            crate::keymap::install(crate::keymap::with_bindings("refresh = []\nclose = []"));
        SENT.set(Some((Command::Action(Action::Refresh), Instant::now())));
        assert!(crate::keymap::pressed(Action::Refresh, &press(), true));
        assert!(!crate::keymap::pressed(Action::Close, &press(), false));
        SENT.set(None);
        assert!(!crate::keymap::pressed(Action::Refresh, &press(), false));
    }
}
