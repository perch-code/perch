//! How an item in the menu bar does what its key does. It sends the
//! window a press no keyboard makes, naming the item's command, to
//! whatever has the keyboard, down from the window and back up as floem
//! sends a key. A handler asking whether a key is an action's
//! (`keymap::pressed`) hears that press as the command's action: so the
//! item runs where the key would and does what the key would there,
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

/// Have the window `view` is in do `command`, at its next update.
#[cfg(any(target_os = "macos", test))]
pub fn send(view: floem::ViewId, command: Command) {
    SENT.set(Some((command, Instant::now())));
    route(view, press());
}

/// Press `key`, writing `character`, in the window `view` is in, as the
/// keyboard would: for Cut, Copy, Paste and the rest of the Edit menu,
/// which are the box with the keyboard's own keys.
#[cfg(any(target_os = "macos", test))]
pub fn send_key(view: floem::ViewId, key: crate::ui::menu::Shortcut, character: &str) {
    route(
        view,
        KeyboardEvent {
            key: Key::Character(character.into()),
            code: key.code,
            modifiers: key.modifiers,
            ..press()
        },
    );
}

#[cfg(any(target_os = "macos", test))]
fn route(view: floem::ViewId, key: KeyboardEvent) {
    view.route_event(
        floem::event::Event::Key(key),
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
