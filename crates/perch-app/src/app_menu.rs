//! The menu bar: Perch's menu, then File, Edit, View, Go, Item, Window
//! and Help. Perch's is winit's, with Check for Updates… and Settings…
//! added; File through Item and Help are built from the window that last
//! had the keyboard each time one opens (see `bar`), and Window is
//! AppKit's own. The items' target is Perch's, not a window's, so they
//! still work with no window left.
//!
//! The menus show each action's key but leave it to the window, which
//! has always heard it and knows what it means where the keyboard is:
//! picking the item sends the window the action instead. Only New
//! Window, Open… and Settings… hold a key from the keymap, which the menu
//! hears before any window does, so that they work with none open; New
//! Window and Open… hold theirs on hidden items of Perch's menu. The
//! window hears their other keys. Window's Minimize and full screen hold
//! the keys macOS gives them, but for one the keymap gives an action, and
//! the items AppKit adds to the others, Emoji & Symbols say, hold theirs.
//! While a shortcut in Settings waits for keys the menus hold none, so
//! the key pressed reaches it.

use std::cell::Cell;

#[cfg(target_os = "macos")]
use floem::ui_events::keyboard::Modifiers;
use floem::ui_events::keyboard::{Code, KeyboardEvent};

use crate::keymap::{self, Action};
use crate::ui::menu::Shortcut;

#[cfg(any(target_os = "macos", test))]
mod bar;
mod chosen;

pub use chosen::{chosen, Command};

/// The actions with an item of their own in the Perch menu.
const ITEMS: [Action; 3] = [Action::NewWindow, Action::Open, Action::Settings];

thread_local! {
    /// How many [`KeysLetThrough`] guards are alive.
    static LETTING_THROUGH: Cell<usize> = const { Cell::new(0) };
}

/// While it lives the Perch menu holds no key, and its items have their
/// keys back once the last one goes. On the main thread, as the menu is.
#[must_use]
pub struct KeysLetThrough(());

impl Drop for KeysLetThrough {
    fn drop(&mut self) {
        // A window's views can go as the thread does, when there is no
        // menu left to give keys to.
        let last = LETTING_THROUGH
            .try_with(|n| {
                n.set(n.get() - 1);
                n.get() == 0
            })
            .unwrap_or(false);
        if last {
            take_up_keys();
        }
    }
}

/// Take the Perch menu's keys off its items until the guard goes, for a
/// shortcut waiting for keys to hear Cmd-O rather than the menu opening
/// Open….
pub fn let_keys_through() -> KeysLetThrough {
    let first = LETTING_THROUGH.with(|n| {
        n.set(n.get() + 1);
        n.get() == 1
    });
    if first {
        take_up_keys();
    }
    KeysLetThrough(())
}

/// The key the Perch menu's item for `action` holds: on macOS, the first
/// of the action's keys, unless it types, as a menu item would take it
/// from a box being typed in, or is a key a menu can't show. None off
/// macOS, where there is no such menu, and while the menu lets keys
/// through.
pub fn held(action: Action) -> Option<Shortcut> {
    if !cfg!(target_os = "macos") || !ITEMS.contains(&action) {
        return None;
    }
    if LETTING_THROUGH.with(Cell::get) > 0 {
        return None;
    }
    keymap::current()
        .keys(action)
        .first()
        .copied()
        .and_then(shown_key)
}

/// `key`, where a menu item can show it: not one that types, which a box
/// being typed in has, nor one AppKit has no character for.
fn shown_key(key: Shortcut) -> Option<Shortcut> {
    (!key.is_bare() && key_equivalent(key.code).is_some()).then_some(key)
}

/// Whether `key` runs `action` from the window: one of its keys that the
/// Perch menu doesn't hold.
pub fn pressed_in_window(action: Action, key: &KeyboardEvent, typing: bool) -> bool {
    keymap::pressed(action, key, typing) && held(action).is_none_or(|held| !held.matches(key))
}

/// What AppKit calls a key in a menu item: the character on it, or for a
/// key that writes none, the private-use character AppKit gives it. None
/// for a key it has no character for.
fn key_equivalent(code: Code) -> Option<String> {
    let function = |n: u32| char::from_u32(n).map(String::from);
    match code {
        Code::Enter => Some("\r".to_string()),
        Code::Escape => Some("\u{1b}".to_string()),
        Code::Tab => Some("\t".to_string()),
        Code::Space => Some(" ".to_string()),
        Code::Backspace => Some("\u{8}".to_string()),
        Code::ArrowUp => function(0xF700),
        Code::ArrowDown => function(0xF701),
        Code::ArrowLeft => function(0xF702),
        Code::ArrowRight => function(0xF703),
        Code::Delete => function(0xF728),
        Code::Home => function(0xF729),
        Code::End => function(0xF72B),
        Code::PageUp => function(0xF72C),
        Code::PageDown => function(0xF72D),
        _ => {
            // A letter, a digit or punctuation is written as itself.
            let written = Shortcut::key(code).to_config();
            if written.chars().count() == 1 {
                return Some(written);
            }
            let n = written.strip_prefix('f')?.parse::<u32>().ok()?;
            (1..=20).contains(&n).then(|| function(0xF704 + n - 1))?
        }
    }
}

/// The modifiers as a menu item's mask has them.
#[cfg(target_os = "macos")]
fn mask(modifiers: Modifiers) -> objc2_app_kit::NSEventModifierFlags {
    use objc2_app_kit::NSEventModifierFlags as Flags;
    let mut mask = Flags::empty();
    for (modifier, flag) in [
        (Modifiers::META, Flags::Command),
        (Modifiers::SHIFT, Flags::Shift),
        (Modifiers::ALT, Flags::Option),
        (Modifiers::CONTROL, Flags::Control),
    ] {
        if modifiers.contains(modifier) {
            mask |= flag;
        }
    }
    mask
}

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use floem::ext_event::ExtSendTrigger;
    use objc2::encode::{Encode, Encoding};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject, ProtocolObject, Sel};
    use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSApplication, NSControlStateValueOff, NSControlStateValueOn, NSEvent,
        NSEventModifierFlags, NSMenu, NSMenuDelegate, NSMenuItem, NSWindowStyleMask,
    };
    use objc2_foundation::{ns_string, NSInteger, NSObjectProtocol, NSString};

    use super::bar::{self, Title};
    use crate::keymap::Action;
    use crate::ui::menu::{Menu, Row, Shortcut};

    /// What marks an item of a menu as Perch's, among those AppKit adds
    /// to it: Search in Help, Emoji & Symbols in Edit. Below it in the
    /// tag, the menu's place in `Title::ALL`, and below that the place
    /// of what the item runs, plus one.
    const OURS: NSInteger = 1 << 40;

    /// What marks the items of Perch's kept from one build of their menu
    /// to the next: View's Enter Full Screen and the line over it, after
    /// what AppKit puts before them.
    const KEPT: NSInteger = 1 << 41;

    /// The modifiers a menu's key is told apart by, as AppKit compares
    /// them.
    const CHORD: NSEventModifierFlags = NSEventModifierFlags::Command
        .union(NSEventModifierFlags::Option)
        .union(NSEventModifierFlags::Control)
        .union(NSEventModifierFlags::Shift)
        .union(NSEventModifierFlags::Function);

    /// What the items of a menu run, by place.
    type Picks = Vec<Rc<dyn Fn()>>;

    thread_local! {
        /// The items that hold a key, for the keymap to set again.
        static KEYED: RefCell<Vec<(Action, Retained<NSMenuItem>)>> = const { RefCell::new(Vec::new()) };
        /// Window's items that hold the key macOS apps give them,
        /// Minimize's and full screen's, and the key.
        static MACOS_KEYED: RefCell<Vec<(Shortcut, Retained<NSMenuItem>)>> = const { RefCell::new(Vec::new()) };
        /// The menu bar's menus that are built as they open.
        static MENUS: RefCell<Vec<(Title, Retained<NSMenu>)>> = const { RefCell::new(Vec::new()) };
        /// What each of those menus' items run, as it was last built.
        static PICKS: RefCell<[Picks; Title::ALL.len()]> = RefCell::new(Default::default());
        /// Wakes floem, for what an item did to be drawn.
        static WAKE: Cell<Option<ExtSendTrigger>> = const { Cell::new(None) };
    }

    /// Give each item that holds a key the keymap's, or none.
    pub fn take_up_keys() {
        let _ = KEYED.try_with(|keyed| {
            for (action, item) in keyed.borrow().iter() {
                let (equivalent, mask) = match super::held(*action) {
                    Some(key) => (
                        super::key_equivalent(key.code).unwrap_or_default(),
                        super::mask(key.modifiers),
                    ),
                    None => (String::new(), NSEventModifierFlags::empty()),
                };
                item.setKeyEquivalent(&NSString::from_str(&equivalent));
                item.setKeyEquivalentModifierMask(mask);
            }
        });
        // Window's hold theirs but for a key the keymap gives an action,
        // which the window runs, and while a shortcut waits for keys.
        let _ = MACOS_KEYED.try_with(|keyed| {
            for (key, item) in keyed.borrow().iter() {
                let held = (!letting_through() && !bound(*key))
                    .then(|| super::key_equivalent(key.code))
                    .flatten();
                let (equivalent, mask) = match held {
                    Some(equivalent) => (equivalent, super::mask(key.modifiers)),
                    None => (String::new(), NSEventModifierFlags::empty()),
                };
                item.setKeyEquivalent(&NSString::from_str(&equivalent));
                item.setKeyEquivalentModifierMask(mask);
            }
        });
    }

    /// Whether a shortcut in Settings waits for keys, which the menus
    /// leave to it.
    fn letting_through() -> bool {
        super::LETTING_THROUGH.try_with(Cell::get).unwrap_or(0) > 0
    }

    /// Whether the keymap gives `key` to an action.
    fn bound(key: Shortcut) -> bool {
        let keymap = crate::keymap::current();
        Action::ALL
            .iter()
            .any(|action| keymap.keys(*action).contains(&key))
    }

    /// A menu's key, `equivalent` with `mask`, in the form keys are
    /// compared in: lower case, with Shift for upper case, and without
    /// Function for a function key's character, which always has it.
    fn chord(equivalent: &str, mask: NSEventModifierFlags) -> (String, NSEventModifierFlags) {
        let mut mask = mask & CHORD;
        if equivalent.chars().any(char::is_uppercase) {
            mask |= NSEventModifierFlags::Shift;
        }
        if equivalent
            .chars()
            .any(|c| ('\u{F700}'..='\u{F8FF}').contains(&c))
        {
            mask.remove(NSEventModifierFlags::Function);
        }
        (equivalent.to_lowercase(), mask)
    }

    /// The item AppKit added to `menu` whose key `event` is, Emoji &
    /// Symbols' in Edit say, for the menu to hold it as AppKit would: one
    /// with Command, Control or Function, as other keys type. None while
    /// a shortcut waits for keys, and none for a key the keymap gives an
    /// action, which the window hears.
    fn claimed(menu: &NSMenu, event: &NSEvent) -> Option<Retained<NSMenuItem>> {
        if letting_through() {
            return None;
        }
        let pressed = chord(
            &event.charactersIgnoringModifiers()?.to_string(),
            event.modifierFlags(),
        );
        let item = (0..menu.numberOfItems())
            .filter_map(|n| menu.itemAtIndex(n))
            .filter(|item| item.tag() & (OURS | KEPT) == 0 && !item.hasSubmenu())
            .find(|item| {
                let held = chord(
                    &item.keyEquivalent().to_string(),
                    item.keyEquivalentModifierMask(),
                );
                !held.0.is_empty()
                    && held.1.intersects(
                        NSEventModifierFlags::Command
                            | NSEventModifierFlags::Control
                            | NSEventModifierFlags::Function,
                    )
                    && held == pressed
            })?;
        let keymap = crate::keymap::current();
        let given = Action::ALL.iter().any(|action| {
            keymap.keys(*action).iter().any(|key| {
                super::key_equivalent(key.code).is_some_and(|equivalent| {
                    chord(&equivalent, super::mask(key.modifiers)) == pressed
                })
            })
        });
        (!given).then_some(item)
    }

    /// `SEL *`, where AppKit has a menu's delegate write the action of an
    /// item whose key was pressed.
    #[repr(transparent)]
    struct ActionOut(*mut Sel);

    // SAFETY: a pointer to a selector, as `SEL *` is.
    unsafe impl Encode for ActionOut {
        const ENCODING: Encoding = Encoding::Pointer(&Encoding::Sel);
    }

    /// Write where AppKit asks the target and action of `item`, the item
    /// whose key was pressed, if there is one with an action.
    ///
    /// # Safety
    ///
    /// `target` and `action` are null or valid to write.
    unsafe fn give(
        item: Option<Retained<NSMenuItem>>,
        target: *mut *mut AnyObject,
        action: ActionOut,
    ) -> bool {
        let Some((sent, item)) = item.and_then(|item| Some((item.action()?, item))) else {
            return false;
        };
        if !target.is_null() {
            let to = item
                .target()
                .map_or(std::ptr::null_mut(), |to| Retained::as_ptr(&to).cast_mut());
            // SAFETY: the caller's.
            unsafe { *target = to };
        }
        if !action.0.is_null() {
            // SAFETY: the caller's.
            unsafe { *action.0 = sent };
        }
        true
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "PerchMenuTarget"]
        struct Target;

        unsafe impl NSObjectProtocol for Target {}

        unsafe impl NSMenuDelegate for Target {
            /// A menu of the bar's is opening, or being searched: build
            /// it again for the window with the keyboard now. Its
            /// submenus were built with it.
            #[unsafe(method(menuNeedsUpdate:))]
            fn menu_needs_update(&self, menu: &NSMenu) {
                let title = MENUS.with(|menus| {
                    menus
                        .borrow()
                        .iter()
                        .find(|(_, each)| std::ptr::eq(&**each, menu))
                        .map(|(title, _)| *title)
                });
                if let Some(title) = title {
                    fill(self, menu, title);
                }
            }
        }

        impl Target {
            /// Whether a key pressed is one of the menu's: never one of
            /// Perch's items', as the window hears the keys they show, so
            /// AppKit neither builds the menu to look nor takes the key
            /// from the window; but one of an item AppKit added, as
            /// `claimed` says, whose target and action it is given.
            #[unsafe(method(menuHasKeyEquivalent:forEvent:target:action:))]
            fn menu_has_key_equivalent(
                &self,
                menu: &NSMenu,
                event: &NSEvent,
                target: *mut *mut AnyObject,
                action: ActionOut,
            ) -> bool {
                // SAFETY: AppKit passes somewhere to write each, or null.
                // A menu item's target is held elsewhere, as the item
                // doesn't hold it.
                unsafe { give(claimed(menu, event), target, action) }
            }

            /// An item of a menu `fill` built was picked: run what it
            /// runs.
            #[unsafe(method(pick:))]
            fn pick(&self, sender: Option<&NSMenuItem>) {
                let Some((menu, place)) = sender.and_then(|item| untag(item.tag())) else {
                    return;
                };
                // Out of the list before it runs, as it may build menus.
                let run = PICKS.with(|picks| {
                    picks
                        .borrow()
                        .get(menu)
                        .and_then(|picks| picks.get(place))
                        .cloned()
                });
                if let Some(run) = run {
                    run();
                }
                if let Some(wake) = WAKE.get() {
                    floem::ext_event::register_ext_trigger(wake);
                }
            }

            #[unsafe(method(newWindow:))]
            fn new_window(&self, _sender: Option<&AnyObject>) {
                crate::windows::open_new();
            }

            #[unsafe(method(openReference:))]
            fn open_reference(&self, _sender: Option<&AnyObject>) {
                crate::windows::show_open_box();
            }

            #[unsafe(method(checkForUpdate:))]
            fn check_for_update(&self, _sender: Option<&AnyObject>) {
                crate::windows::check_for_update();
            }

            #[unsafe(method(openSettings:))]
            fn open_settings(&self, _sender: Option<&AnyObject>) {
                crate::windows::show_settings();
            }
        }
    );

    /// The tag of an item of menu `menu` (its place in `Title::ALL`),
    /// running what is at `place` in its picks.
    fn tag(menu: usize, place: Option<usize>) -> NSInteger {
        OURS | ((menu as NSInteger) << 24) | place.map_or(0, |place| place as NSInteger + 1)
    }

    /// The menu and the place of what an item runs, from its tag: none
    /// for an item that isn't Perch's or runs nothing.
    fn untag(tag: NSInteger) -> Option<(usize, usize)> {
        if tag & OURS == 0 {
            return None;
        }
        let place = (tag & 0xFF_FFFF) as usize;
        Some((((tag >> 24) & 0xFF) as usize, place.checked_sub(1)?))
    }

    /// The key an item shows for `key`: none for one that types, as the
    /// box being typed in has it then and the menu would be wrong to
    /// claim it, and none for a key AppKit can't write.
    fn shown(key: Shortcut) -> Option<(Retained<NSString>, NSEventModifierFlags)> {
        let key = super::shown_key(key)?;
        let equivalent = super::key_equivalent(key.code)?;
        Some((NSString::from_str(&equivalent), super::mask(key.modifiers)))
    }

    /// Build `title`'s menu in `menu` again, where its items were among
    /// any AppKit has added.
    fn fill(target: &Target, menu: &NSMenu, title: Title) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(index) = Title::ALL.iter().position(|each| *each == title) else {
            return;
        };
        let mut at = None;
        for n in (0..menu.numberOfItems()).rev() {
            if menu
                .itemAtIndex(n)
                .is_some_and(|item| item.tag() & OURS != 0)
            {
                menu.removeItemAtIndex(n);
                at = Some(n);
            }
        }
        // Perch's items lead the menu, before any AppKit adds.
        let at = at.unwrap_or(0);
        let built = bar::menu(title, crate::windows::focused_window().as_ref());
        let mut picks = Vec::new();
        let items = items(mtm, target, &built, index, &mut picks);
        if title == Title::View {
            refresh_full_screen(mtm, menu);
        }
        for (n, item) in items.iter().enumerate() {
            menu.insertItem_atIndex(item, at + n as NSInteger);
        }
        PICKS.with(|all| all.borrow_mut()[index] = picks);
    }

    /// AppKit's items for `menu`'s rows, which run what they run from
    /// `picks`, where they are put.
    fn items(
        mtm: MainThreadMarker,
        target: &Target,
        menu: &Menu,
        index: usize,
        picks: &mut Picks,
    ) -> Vec<Retained<NSMenuItem>> {
        let mut built = Vec::new();
        for row in menu.rows() {
            let item = match row {
                Row::Separator => NSMenuItem::separatorItem(mtm),
                Row::Submenu { label, menu: rows } => {
                    let item = labeled(mtm, label);
                    let submenu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(label));
                    submenu.setAutoenablesItems(false);
                    // Its keys are the window's too.
                    submenu.setDelegate(Some(ProtocolObject::from_ref(target)));
                    for child in items(mtm, target, rows, index, picks) {
                        submenu.addItem(&child);
                    }
                    item.setSubmenu(Some(&submenu));
                    item.setEnabled(rows.can_open());
                    item
                }
                Row::Item(row) => {
                    let item = labeled(mtm, row.label());
                    let run = row.pick().filter(|_| row.can_pick());
                    item.setEnabled(run.is_some());
                    if let Some(run) = run {
                        item.setTag(tag(index, Some(picks.len())));
                        picks.push(run);
                        unsafe {
                            item.setAction(Some(sel!(pick:)));
                            item.setTarget(Some(target));
                        }
                    }
                    item.setState(if row.check_state() == Some(true) {
                        NSControlStateValueOn
                    } else {
                        NSControlStateValueOff
                    });
                    if let Some((equivalent, mask)) = row.shortcut().and_then(shown) {
                        item.setKeyEquivalent(&equivalent);
                        item.setKeyEquivalentModifierMask(mask);
                    }
                    // A detail, such as when a snooze ends, where macOS
                    // can show one (14.4 on).
                    if let Some(detail) = row.detail_text() {
                        if item.respondsToSelector(sel!(setSubtitle:)) {
                            item.setSubtitle(Some(&NSString::from_str(detail)));
                        }
                    }
                    item
                }
            };
            if item.tag() == 0 {
                item.setTag(tag(index, None));
            }
            built.push(item);
        }
        built
    }

    fn labeled(mtm: MainThreadMarker, label: &str) -> Retained<NSMenuItem> {
        unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &NSString::from_str(label),
                None,
                ns_string!(""),
            )
        }
    }

    /// An item of Perch's own that runs `action` on the target.
    fn targeted(
        mtm: MainThreadMarker,
        label: &NSString,
        action: Sel,
        target: &Target,
    ) -> Retained<NSMenuItem> {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                label,
                Some(action),
                ns_string!(""),
            )
        };
        unsafe { item.setTarget(Some(target)) };
        item
    }

    /// `item`, hidden but for its key.
    fn hidden(item: Retained<NSMenuItem>) -> Retained<NSMenuItem> {
        item.setHidden(true);
        item.setAllowsKeyEquivalentWhenHidden(true);
        item
    }

    /// Enter Full Screen and the line over it, for the foot of View,
    /// where they are kept. Its key is held by a hidden twin in Window,
    /// as View's keys are the window's.
    fn full_screen(mtm: MainThreadMarker) -> [Retained<NSMenuItem>; 2] {
        let item = full_screen_item(mtm, ns_string!("Enter Full Screen"));
        item.setTag(KEPT);
        let separator = NSMenuItem::separatorItem(mtm);
        separator.setTag(KEPT);
        [separator, item]
    }

    /// View's Enter Full Screen for the window with the keyboard: Exit
    /// Full Screen with it full screen, and greyed with none.
    fn refresh_full_screen(mtm: MainThreadMarker, view: &NSMenu) {
        let Some(item) = (0..view.numberOfItems())
            .filter_map(|n| view.itemAtIndex(n))
            .find(|item| item.tag() == KEPT && !item.isSeparatorItem())
        else {
            return;
        };
        let window = NSApplication::sharedApplication(mtm).keyWindow();
        let full = window
            .as_ref()
            .is_some_and(|window| window.styleMask().contains(NSWindowStyleMask::FullScreen));
        item.setTitle(if full {
            ns_string!("Exit Full Screen")
        } else {
            ns_string!("Enter Full Screen")
        });
        item.setEnabled(window.is_some());
    }

    /// An item for the window with the keyboard to go full screen or
    /// back, at Control-Command-F.
    fn full_screen_item(mtm: MainThreadMarker, label: &NSString) -> Retained<NSMenuItem> {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                label,
                Some(sel!(toggleFullScreen:)),
                ns_string!("f"),
            )
        };
        item.setKeyEquivalentModifierMask(
            NSEventModifierFlags::Control | NSEventModifierFlags::Command,
        );
        item
    }

    /// An item of the bar for `menu`, titled `title`.
    fn add_to_bar(mtm: MainThreadMarker, bar: &NSMenu, title: &NSString, menu: &NSMenu) {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), title, None, ns_string!(""))
        };
        item.setSubmenu(Some(menu));
        bar.addItem(&item);
    }

    /// Window: Minimize, Zoom and Bring All to Front, to which AppKit adds
    /// its own and the windows open. Minimize and a hidden twin of View's
    /// Enter Full Screen hold their keys as `take_up_keys` gives them.
    fn window_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
        let menu = NSMenu::initWithTitle(mtm.alloc(), ns_string!("Window"));
        let item = |label: &NSString, action: Sel| unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                label,
                Some(action),
                ns_string!(""),
            )
        };
        let minimize = item(ns_string!("Minimize"), sel!(performMiniaturize:));
        menu.addItem(&minimize);
        menu.addItem(&item(ns_string!("Zoom"), sel!(performZoom:)));
        let full_screen = hidden(full_screen_item(mtm, ns_string!("Enter Full Screen")));
        menu.addItem(&full_screen);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&item(
            ns_string!("Bring All to Front"),
            sel!(arrangeInFront:),
        ));
        MACOS_KEYED.with(|keyed| {
            *keyed.borrow_mut() = [("super+m", minimize), ("ctrl+super+f", full_screen)]
                .into_iter()
                .filter_map(|(key, item)| Some((Shortcut::parse(key)?, item)))
                .collect();
        });
        menu
    }

    pub fn install() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        let Some(bar) = app.mainMenu() else {
            return;
        };
        let Some(perch) = bar.itemAtIndex(0).and_then(|item| item.submenu()) else {
            return;
        };
        let target: Retained<Target> = unsafe { msg_send![super(mtm.alloc().set_ivars(())), init] };
        // Of no window's views, as they go with their window.
        WAKE.set(Some(
            floem::reactive::Scope::new().enter(ExtSendTrigger::new),
        ));

        // About and Check for Updates…, a separator, Settings… and a
        // separator, then Services and a separator of its own before
        // Hide, as macOS apps have it.
        let updates = targeted(
            mtm,
            ns_string!("Check for Updates…"),
            sel!(checkForUpdate:),
            &target,
        );
        perch.insertItem_atIndex(&updates, perch.numberOfItems().min(1));
        let settings = targeted(mtm, ns_string!("Settings…"), sel!(openSettings:), &target);
        let at = perch.numberOfItems().min(3);
        perch.insertItem_atIndex(&settings, at);
        perch.insertItem_atIndex(&NSMenuItem::separatorItem(mtm), at + 1);
        let services = at + 2;
        let alone = perch
            .itemAtIndex(services)
            .is_some_and(|item| item.hasSubmenu())
            && perch
                .itemAtIndex(services + 1)
                .is_some_and(|item| !item.isSeparatorItem());
        if alone {
            perch.insertItem_atIndex(&NSMenuItem::separatorItem(mtm), services + 1);
        }
        // New Window and Open… are File's, which shows their keys; these
        // hold them, with no window open as well.
        let new_window = hidden(targeted(
            mtm,
            ns_string!("New Window"),
            sel!(newWindow:),
            &target,
        ));
        let open = hidden(targeted(
            mtm,
            ns_string!("Open…"),
            sel!(openReference:),
            &target,
        ));
        perch.addItem(&new_window);
        perch.addItem(&open);

        let mut built = Vec::new();
        for title in Title::ALL {
            let menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(title.name()));
            menu.setAutoenablesItems(false);
            menu.setDelegate(Some(ProtocolObject::from_ref(&*target)));
            if title == Title::Help {
                let window = window_menu(mtm);
                add_to_bar(mtm, &bar, ns_string!("Window"), &window);
                app.setWindowsMenu(Some(&window));
                app.setHelpMenu(Some(&menu));
            }
            add_to_bar(mtm, &bar, &NSString::from_str(title.name()), &menu);
            built.push((title, menu));
        }
        MENUS.with(|menus| *menus.borrow_mut() = built.clone());
        for (title, menu) in &built {
            fill(&target, menu, *title);
            if *title == Title::View {
                for item in full_screen(mtm) {
                    menu.addItem(&item);
                }
            }
        }

        KEYED.with(|keyed| {
            *keyed.borrow_mut() = vec![
                (Action::NewWindow, new_window),
                (Action::Open, open),
                (Action::Settings, settings),
            ];
        });
        take_up_keys();
        // A menu item holds its target weakly, as a menu does its
        // delegate, and this one is for the app's life.
        std::mem::forget(target);
    }
}

#[cfg(target_os = "macos")]
pub use mac::{install, take_up_keys};

#[cfg(not(target_os = "macos"))]
pub fn install() {}

/// Give the Perch menu's items the keymap's keys. Off macOS there is no
/// such menu.
#[cfg(not(target_os = "macos"))]
pub fn take_up_keys() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_holds_the_first_key_of_new_window_open_and_settings() {
        let held_now = || ITEMS.map(held);
        if !cfg!(target_os = "macos") {
            assert_eq!(held_now(), [None; 3]);
            return;
        }
        assert_eq!(
            held_now(),
            [
                Shortcut::parse("super+shift+n"),
                Shortcut::parse("super+o"),
                Shortcut::parse("super+,"),
            ]
        );
        assert_eq!(held(Action::GoToFile), None);
        assert_eq!(key_equivalent(Code::KeyN).as_deref(), Some("n"));
        assert_eq!(key_equivalent(Code::Comma).as_deref(), Some(","));
        assert_eq!(key_equivalent(Code::F12).as_deref(), Some("\u{F70F}"));
        assert_eq!(key_equivalent(Code::PageDown).as_deref(), Some("\u{F72D}"));
        assert_eq!(key_equivalent(Code::NumpadEnter), None);
    }

    /// While a shortcut waits for keys the menu holds none, so Cmd-O
    /// reaches it, and the menu has them back when the last wait is over.
    #[test]
    fn the_menu_lets_its_keys_through_while_a_shortcut_waits() {
        let first = let_keys_through();
        let second = let_keys_through();
        assert_eq!(held(Action::Open), None);
        drop(first);
        assert_eq!(held(Action::Open), None, "the other still waits");
        drop(second);
        assert_eq!(
            held(Action::Open),
            Shortcut::parse("super+o").filter(|_| cfg!(target_os = "macos"))
        );
    }

    /// A key that types stays with the window, which gives it to a box
    /// being typed in; the menu holds none then, and the window hears all
    /// of the action's keys.
    #[test]
    fn a_key_that_types_or_a_second_key_is_the_windows() {
        let _keymap = keymap::install(keymap::with_bindings(
            "settings = [\"s\", \"super+,\"]\nopen = [\"super+o\", \"f2\"]",
        ));
        let press = |keys: &str| {
            let key = Shortcut::parse(keys).unwrap();
            KeyboardEvent {
                state: floem::ui_events::keyboard::KeyState::Down,
                key: floem::ui_events::keyboard::Key::Character(String::new()),
                code: key.code,
                location: Default::default(),
                modifiers: key.modifiers,
                repeat: false,
                is_composing: false,
            }
        };
        assert_eq!(held(Action::Settings), None);
        assert!(pressed_in_window(Action::Settings, &press("s"), false));
        assert!(!pressed_in_window(Action::Settings, &press("s"), true));
        assert!(pressed_in_window(
            Action::Settings,
            &press("super+,"),
            false
        ));
        assert!(pressed_in_window(Action::Open, &press("f2"), false));
        assert_eq!(
            pressed_in_window(Action::Open, &press("super+o"), false),
            !cfg!(target_os = "macos"),
            "the menu has Cmd-O"
        );
    }
}
