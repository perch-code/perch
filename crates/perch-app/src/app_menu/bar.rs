//! The menu bar's menus after Perch's own: File, Edit, View, Go, Item
//! and Help. Each is built as Perch builds its own menus, for the window
//! that last had the keyboard, as the menu opens, so what it offers,
//! greys and checks is that window's as it is then.
//!
//! A row for one of the keymap's actions shows the action's first key
//! and does what the key does: it sends the window the action (see
//! `chosen`), heard where the key is heard. The keys stay the window's:
//! the menus show them without taking them (see the macOS half in
//! `app_menu`). A row with no action does what the control it stands
//! for does, often from the window's own menu for the same thing.

use std::rc::Rc;

use floem::reactive::{SignalGet, SignalWith};
use perch_core::config::{Appearance, Theme};
use perch_core::Setting;

use crate::items::SidebarTab;
use crate::keymap::{Action, Context};
use crate::review::find::Pane;
use crate::review::model::{ItemTab, Layout};
use crate::ui::menu::{Menu, Row, Shortcut};
use crate::ui::settings::{Page, Section};
use crate::windows::Focused;

use super::chosen::{self, Command, To};

/// The Field Guide, for Help.
const GUIDE_URL: &str = "https://perch.chat/guide/";

/// The menus, in the bar's order after Perch's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Title {
    File,
    Edit,
    View,
    Go,
    Item,
    Help,
}

impl Title {
    pub const ALL: [Title; 6] = [
        Title::File,
        Title::Edit,
        Title::View,
        Title::Go,
        Title::Item,
        Title::Help,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Title::File => "File",
            Title::Edit => "Edit",
            Title::View => "View",
            Title::Go => "Go",
            Title::Item => "Item",
            Title::Help => "Help",
        }
    }
}

/// `title`'s menu for `window`. With no window open, greyed but for what
/// opens one.
pub fn menu(title: Title, window: Option<&Focused>) -> Menu {
    match title {
        Title::File => file(window),
        Title::Edit => edit(window),
        Title::View => view(window),
        Title::Go => go(window),
        Title::Item => item(window),
        Title::Help => help(),
    }
    .tidy()
}

/// Whether nothing modal is up over the window, taking its keys: Settings,
/// Open…, Go to File's palette, or Start Work's confirmation.
fn free(w: &Focused) -> bool {
    !w.state.settings.open.get_untracked()
        && !w.state.open_box.open.get_untracked()
        && !w.review.go_to.open.get_untracked()
        && w.state.start_work_confirm.with_untracked(Option::is_none)
}

/// Whether the window shows an item, with nothing over it.
fn shows_item(w: &Focused) -> bool {
    free(w) && w.review.is_open() && !w.state.new_work.open.get_untracked()
}

/// Whether a shortcut in Settings waits for keys: whatever is pressed is
/// the shortcut's, a press from the menu too.
fn recording(w: &Focused) -> bool {
    w.state.settings.capturing.with_untracked(Option::is_some)
}

/// Whether Cmd-W closes something: not under Open…, Go to File or Start
/// Work's confirmation, which keep the window's keys, nor while a
/// shortcut waits for keys.
fn closable(w: &Focused) -> bool {
    !recording(w)
        && !w.state.open_box.open.get_untracked()
        && !w.review.go_to.open.get_untracked()
        && w.state.start_work_confirm.with_untracked(Option::is_none)
}

/// Whether a box is being typed in, which keeps the code's keys and the
/// item's single letters from the window: one the window marks as typed
/// in, or any other one-line box or editor but the code's.
fn typing(w: &Focused) -> bool {
    w.state.search_focused.get_untracked()
        || w.review.composer_focused.get_untracked()
        || w.review.review_open.get_untracked()
        || w.review.find_focused.get_untracked()
        || w.review.search.focused.get_untracked()
        || w.state
            .keyboard
            .get_untracked()
            .is_some_and(crate::ui::is_text_box)
}

/// Whether the window shows an item's Code, with the keyboard on it.
fn on_code(w: &Focused) -> bool {
    shows_item(w) && !typing(w) && w.review.tab.get_untracked() == ItemTab::Code
}

/// Whether the window shows a file of an item's, with the keyboard on it.
fn on_file(w: &Focused) -> bool {
    on_code(w) && w.review.active.with_untracked(Option::is_some)
}

/// A row for `action`: its key at the end, and picking it does in the
/// window what the key does there. Greyed unless `can`.
fn act(menu: Menu, label: &str, action: Action, window: Option<&Focused>, can: bool) -> Menu {
    act_checked(menu, label, action, window, can, None)
}

/// As `act`, checked or not when `checked` says.
fn act_checked(
    menu: Menu,
    label: &str,
    action: Action,
    window: Option<&Focused>,
    can: bool,
    checked: Option<bool>,
) -> Menu {
    send_row(menu, label, Command::Action(action), window, can, checked)
}

fn send_row(
    menu: Menu,
    label: &str,
    command: Command,
    window: Option<&Focused>,
    can: bool,
    checked: Option<bool>,
) -> Menu {
    let to = window.filter(|_| can).map(|w| (w.root, route(w, command)));
    menu.item(label, move |item| {
        let item = match command {
            Command::Action(action) => item.accelerator_for(action),
            Command::Heading => item,
        };
        let item = match checked {
            Some(checked) => item.checked(checked),
            None => item,
        };
        match to {
            Some((root, to)) => item.action(move || chosen::send(root, command, to)),
            None => item.enabled(false),
        }
    })
}

/// Where `command`'s press goes: a box's own command to the box with the
/// keyboard, the window's to its root, wherever the keyboard is.
fn route(w: &Focused, command: Command) -> To {
    match command {
        Command::Heading => To::Keyboard,
        Command::Action(action) if action.context() == Context::Composer => To::Keyboard,
        // Find in Files' box has Match Case and the rest of its own.
        Command::Action(Action::FindMatchCase | Action::FindWholeWord | Action::FindRegex)
            if w.review.search.focused.get_untracked() =>
        {
            To::Keyboard
        }
        Command::Action(_) => To::Root,
    }
}

/// A row that runs `run`, greyed while it is none.
fn run(menu: Menu, label: &str, run: Option<impl Fn() + 'static>) -> Menu {
    menu.item(label, move |item| match run {
        Some(run) => item.action(run),
        None => item.enabled(false),
    })
}

/// What the row named `label` in `from` runs, where it can be picked.
fn borrowed(from: &Menu, label: &str) -> Option<Rc<dyn Fn()>> {
    from.rows().find_map(|row| match row {
        Row::Item(item) if item.label() == label && item.can_pick() => item.pick(),
        _ => None,
    })
}

/// The open item's checkout, where it is on disk.
fn checkout_path(w: &Focused) -> Option<std::path::PathBuf> {
    w.review.item.with_untracked(|item| {
        item.as_ref()
            .and_then(|item| item.checkout.as_ref())
            .filter(|checkout| checkout.on_disk)
            .map(|checkout| checkout.path.clone())
    })
}

fn file(w: Option<&Focused>) -> Menu {
    let free = w.is_some_and(free);
    let mut menu = act(Menu::new(), "New Work…", Action::NewWork, w, free);
    menu = menu.item("New Window", |item| {
        item.accelerator_for(Action::NewWindow)
            .action(crate::windows::open_new)
    });
    menu = menu
        .separator()
        .item("Open…", |item| {
            item.accelerator_for(Action::Open)
                .action(crate::windows::show_open_box)
        })
        .item("Add Repository…", |item| {
            item.action(|| crate::windows::show_settings_at(Some(Section::Repositories)))
        });
    menu = match w {
        Some(w) => {
            let state = w.state;
            menu.submenu("Environment", move |_| {
                crate::ui::sidebar::environment_menu(state, None)
            })
        }
        None => menu.submenu("Environment", |sub| sub.enabled(false)),
    };
    menu = menu.separator().submenu("Open In", |_| open_in(w));
    menu = act(
        menu.separator(),
        "Close",
        Action::Close,
        w,
        w.is_some_and(closable),
    );
    let window = w.and_then(|w| w.root.window_id());
    run(
        menu,
        "Close Window",
        window.map(|window| move || crate::windows::close_window(window)),
    )
}

/// The open item's page, its checkout in the file manager (or an editor,
/// with the engine on a host) and in a terminal.
fn open_in(w: Option<&Focused>) -> Menu {
    let shown = w.filter(|w| shows_item(w));
    let page = shown.and_then(|w| crate::review::header::page(w.state, w.review));
    let path = shown.and_then(checkout_path);
    let state = w.map(|w| w.state);
    let reveal = match state {
        Some(state) => crate::ui::widgets::reveal_app_label(state),
        None => crate::ui::widgets::FILE_MANAGER,
    };
    let menu = Menu::new().item("Browser", |item| {
        let item = item.accelerator_for(Action::OpenInBrowser);
        match page {
            Some(url) => item.action(move || crate::ui::widgets::open_in_browser(&url)),
            None => item.enabled(false),
        }
    });
    let on_disk = state.zip(path);
    let menu = run(
        menu,
        reveal,
        on_disk
            .clone()
            .map(|(state, path)| move || crate::ui::widgets::reveal_in_file_manager(state, &path)),
    );
    run(
        menu,
        "Terminal",
        on_disk.map(|(state, path)| move || crate::ui::widgets::open_in_terminal(state, &path)),
    )
}

/// Cut, Copy, Paste and the rest, for the box with the keyboard: each
/// presses its key there.
const EDITS: [Option<(&str, &str, &str)>; 7] = [
    Some(("Undo", "super+z", "z")),
    Some(("Redo", "super+shift+z", "z")),
    None,
    Some(("Cut", "super+x", "x")),
    Some(("Copy", "super+c", "c")),
    Some(("Paste", "super+v", "v")),
    Some(("Select All", "super+a", "a")),
];

fn edit(w: Option<&Focused>) -> Menu {
    let view = w.filter(|w| !recording(w)).map(|w| w.root);
    let mut menu = Menu::new();
    for edit in EDITS {
        let Some((label, keys, character)) = edit else {
            menu = menu.separator();
            continue;
        };
        let Some(key) = Shortcut::parse(keys) else {
            continue;
        };
        menu = menu.item(label, move |item| {
            let item = item.accelerator(key);
            match view {
                Some(view) => item.action(move || chosen::send_key(view, key, character)),
                None => item.enabled(false),
            }
        });
    }
    let shown = w.filter(|w| shows_item(w));
    menu = menu.separator();
    menu = act(
        menu,
        "Copy Link",
        Action::CopyLink,
        w,
        shown.is_some_and(|w| crate::review::header::page(w.state, w.review).is_some()),
    );
    menu = act(
        menu,
        "Copy Branch Name",
        Action::CopyBranchName,
        w,
        shown.is_some_and(|w| crate::review::header::open_branch_name(w.review).is_some()),
    );
    menu = run(
        menu,
        "Copy Path",
        shown.and_then(checkout_path).map(|path| {
            move || crate::ui::widgets::copy_to_clipboard(path.to_string_lossy().into_owned())
        }),
    );
    menu.separator()
        .submenu("Find", |_| find(w))
        .submenu("Format", |_| format(w))
}

/// Where the window's find keys look: the open file's code, or
/// Conversation's page. None where they would do nothing, as with a box
/// other than a find bar being typed in; Find in Files' box keeps the
/// rest of them, but not Find itself (`find`).
fn find_pane(w: &Focused, find: bool) -> Option<Pane> {
    let typing = w.state.search_focused.get_untracked()
        || (w.review.search.focused.get_untracked() && !find)
        || w.review.composer_focused.get_untracked()
        || w.review.review_open.get_untracked();
    if !shows_item(w) || typing {
        return None;
    }
    match w.review.tab.get_untracked() {
        ItemTab::Code => (w.review.active.with_untracked(Option::is_some) && !w.review.drawn())
            .then_some(Pane::Code),
        ItemTab::Conversation => Some(Pane::Conversation),
    }
}

fn find(w: Option<&Focused>) -> Menu {
    let pane = w.and_then(|w| find_pane(w, false));
    let bar_up = match (w, pane) {
        (Some(w), Some(Pane::Code)) => w.review.find_open.get_untracked(),
        (Some(w), Some(Pane::Conversation)) => w.review.conversation_find_open.get_untracked(),
        _ => false,
    };
    // Find in Files' box toggles its own, with the keyboard in it.
    let in_files = w.filter(|w| shows_item(w) && w.review.search.focused.get_untracked());
    let options = match in_files {
        Some(w) => Some(w.review.search.options.get_untracked()),
        None => w.map(|w| w.review.find_options.get_untracked()),
    };
    let mut menu = act(
        Menu::new(),
        "Find…",
        Action::Find,
        w,
        w.is_some_and(|w| find_pane(w, true).is_some()),
    );
    menu = act(
        menu,
        "Find in Files…",
        Action::FindInFiles,
        w,
        w.is_some_and(|w| shows_item(w) && w.review.has_files()),
    );
    menu = act(menu, "Find Next", Action::FindNext, w, pane.is_some());
    menu = act(
        menu,
        "Find Previous",
        Action::FindPrevious,
        w,
        pane.is_some(),
    );
    menu = menu.separator();
    let toggles = bar_up || in_files.is_some();
    for (label, action, on) in [
        (
            "Match Case",
            Action::FindMatchCase,
            options.is_some_and(|o| o.match_case),
        ),
        (
            "Match Whole Word",
            Action::FindWholeWord,
            options.is_some_and(|o| o.whole_word),
        ),
        (
            "Regular Expression",
            Action::FindRegex,
            options.is_some_and(|o| o.regex),
        ),
    ] {
        menu = act_checked(menu, label, action, w, toggles, Some(on && toggles));
    }
    act(
        menu.separator(),
        "Search Sidebar",
        Action::FocusSearch,
        w,
        w.is_some_and(free),
    )
}

/// The styles of the box being written in, as its bar has them: only
/// with the keyboard in a box with a bar of styles, and not while it
/// shows Preview, where they do nothing.
fn format(w: Option<&Focused>) -> Menu {
    let writing = w
        .filter(|w| free(w))
        .and_then(|w| w.root.window_id())
        .and_then(crate::review::markdown_toolbar::writing_in);
    let styles = writing.is_some_and(|writing| !writing.previewing);
    let mut menu = send_row(Menu::new(), "Heading", Command::Heading, w, styles, None);
    for row in [
        Some(("Bold", Action::Bold)),
        Some(("Italic", Action::Italic)),
        Some(("Code", Action::Code)),
        Some(("Link", Action::Link)),
        None,
        Some(("Quote", Action::Quote)),
        Some(("Numbered List", Action::NumberedList)),
        Some(("Unordered List", Action::BulletList)),
        Some(("Task List", Action::TaskList)),
    ] {
        menu = match row {
            Some((label, action)) => act(menu, label, action, w, styles),
            None => menu.separator(),
        };
    }
    menu = act(
        menu.separator(),
        "Suggest a Change",
        Action::Suggest,
        w,
        writing.is_some_and(|writing| writing.suggests && !writing.previewing),
    );
    act_checked(
        menu,
        "Show Preview",
        Action::TogglePreview,
        w,
        writing.is_some(),
        Some(writing.is_some_and(|writing| writing.previewing)),
    )
}

fn view(w: Option<&Focused>) -> Menu {
    let free = w.is_some_and(free);
    let sidebar_open = w.is_some_and(|w| w.state.sidebar_open.get_untracked());
    let sidebar = if sidebar_open {
        "Hide Sidebar"
    } else {
        "Show Sidebar"
    };
    let mut menu = act(Menu::new(), sidebar, Action::ToggleSidebar, w, free).separator();
    let tab = w.map(|w| w.state.item_filters.with_untracked(|f| f.tab));
    for each in SidebarTab::ALL {
        let action = crate::ui::sidebar::tab_action(each);
        let on = sidebar_open && tab == Some(each);
        menu = act_checked(menu, each.label(), action, w, free, Some(on));
    }
    menu = menu.separator();
    let shown = w.filter(|w| shows_item(w));
    let item_tab = shown.map(|w| w.review.tab.get_untracked());
    let has_files = shown.is_some_and(|w| w.review.has_files());
    menu = act_checked(
        menu,
        "Conversation",
        Action::ShowConversation,
        w,
        shown.is_some(),
        Some(item_tab == Some(ItemTab::Conversation)),
    );
    menu = act_checked(
        menu,
        "Code",
        Action::ShowCode,
        w,
        has_files,
        Some(item_tab == Some(ItemTab::Code)),
    );
    menu = menu.separator();
    let files_shown = shown.is_some_and(|w| {
        item_tab == Some(ItemTab::Code)
            && w.state.drawer_shows(crate::ui::drawer::DrawerView::Files)
    });
    let files = if files_shown {
        "Hide Files"
    } else {
        "Show Files"
    };
    menu = act(menu, files, Action::ToggleFiles, w, has_files);
    let agents = if w.is_some_and(|w| w.review.agents_dropdown_open.get_untracked()) {
        "Hide Agents"
    } else {
        "Show Agents"
    };
    menu = act(menu, agents, Action::ToggleAgents, w, free);
    let usage = if w.is_some_and(|w| w.review.usage_open.get_untracked()) {
        "Hide Plan Usage"
    } else {
        "Show Plan Usage"
    };
    menu = run(
        menu,
        usage,
        w.filter(|_| free).cloned().map(|w| {
            move || {
                // The popover hangs from the button at the sidebar's foot.
                if !w.state.sidebar_open.get_untracked() {
                    w.state.show_sidebar(true);
                }
                crate::ui::usage::toggle(w.review, &w.backend, None);
            }
        }),
    );
    menu = menu.separator();
    // What the file tabs' view menu has, for a change: an issue's branch
    // has nothing to set beside its base or fold to.
    let change = shown.filter(|w| w.review.issue.with_untracked(Option::is_none));
    let layout = change.map(|w| w.review.layout.get_untracked());
    let diff = change.cloned();
    menu = menu.submenu("Diff Layout", move |mut sub| {
        for (label, each) in [("Stacked", Layout::Stacked), ("Split", Layout::Split)] {
            let diff = diff.clone();
            sub = sub.item(label, move |item| {
                let item = item.checked(layout == Some(each));
                match diff {
                    Some(w) => item
                        .action(move || crate::review::tabs::set_layout(w.state, w.review, each)),
                    None => item.enabled(false),
                }
            });
        }
        sub
    });
    let on_files = has_files && item_tab == Some(ItemTab::Code);
    menu = act_checked(
        menu,
        "Word Wrap",
        Action::ToggleWrap,
        w,
        on_files,
        Some(shown.is_some_and(|w| w.review.wrap.get_untracked())),
    );
    let fold = change.filter(|w| {
        w.review.tab.get_untracked() == ItemTab::Code
            && w.review.active.with_untracked(Option::is_some)
    });
    let folded = fold.is_some_and(|w| {
        w.review
            .active
            .with_untracked(|a| a.as_deref().is_none_or(|path| w.review.folded(path)))
    });
    let review = fold.map(|w| w.review);
    menu = menu.item("Fold to Changes", move |item| {
        let item = item.checked(folded);
        match review {
            Some(review) => item.action(move || review.toggle_whole()),
            None => item.enabled(false),
        }
    });
    menu = menu.separator();
    let page = w.map(|w| Page::new(w.state, w.backend.clone()).here());
    let writable = page.as_ref().is_some_and(Page::writable);
    let page = page.filter(|_| writable);
    let colors = page
        .as_ref()
        .map(|page| page.with_config(|c| (c.ui.appearance, c.ui.theme)));
    let appearance_page = page.clone();
    menu = menu.submenu("Appearance", move |mut sub| {
        for each in Appearance::ALL {
            let page = appearance_page.clone();
            sub = sub.item(crate::ui::settings::appearance_label(each), move |item| {
                let item = item.checked(colors.is_some_and(|(now, _)| now == each));
                match page {
                    Some(page) => item.action(move || page.write(Setting::Appearance(Some(each)))),
                    None => item.enabled(false),
                }
            });
        }
        sub
    });
    menu.submenu("Theme", move |mut sub| {
        for each in Theme::ALL {
            let page = page.clone();
            sub = sub.item(each.label(), move |item| {
                let item = item.checked(colors.is_some_and(|(_, now)| now == each));
                match page {
                    Some(page) => item.action(move || page.write(Setting::Theme(Some(each)))),
                    None => item.enabled(false),
                }
            });
        }
        sub
    })
}

fn go(w: Option<&Focused>) -> Menu {
    let free = w.is_some_and(free);
    let mut menu = act(
        Menu::new(),
        "Back",
        Action::HistoryBack,
        w,
        free && w.is_some_and(|w| w.review.can_go_back()),
    );
    menu = act(
        menu,
        "Forward",
        Action::HistoryForward,
        w,
        free && w.is_some_and(|w| w.review.history.with_untracked(|h| h.can_go_forward())),
    );
    menu = menu.separator();
    // The sidebar's rows, while it shows them.
    let rows = free && w.is_some_and(|w| w.state.sidebar_open.get_untracked());
    menu = act(menu, "Next Item", Action::NextItem, w, rows);
    menu = act(menu, "Previous Item", Action::PreviousItem, w, rows);
    // The file tabs, from Conversation too, which goes to the first or
    // the last.
    let tabs = w.is_some_and(|w| {
        shows_item(w) && w.review.has_files() && w.review.tabs.with_untracked(|t| !t.is_empty())
    });
    menu = act(menu, "Next Tab", Action::NextTab, w, tabs);
    menu = act(menu, "Previous Tab", Action::PreviousTab, w, tabs);
    menu = menu.separator();
    let palette = w.is_some_and(|w| {
        free && !w.state.new_work.open.get_untracked() && crate::review::go_to::available(w.review)
    });
    for (label, action) in [
        ("Go to File…", Action::GoToFile),
        ("Go to Symbol in Workspace…", Action::GoToWorkspaceSymbol),
        ("Go to Symbol in File…", Action::GoToSymbol),
    ] {
        menu = act(menu, label, action, w, palette);
    }
    menu = menu.separator();
    let on_file = w.is_some_and(on_file);
    for (label, action) in [
        ("Go to Definition", Action::GoToDefinition),
        ("Go to Type Definition", Action::GoToTypeDefinition),
        ("Go to Implementations", Action::GoToImplementations),
        ("Find References", Action::FindReferences),
        ("Show Call Hierarchy", Action::CallHierarchy),
    ] {
        menu = act(menu, label, action, w, on_file);
    }
    menu = menu.separator();
    menu = act(menu, "Next Change", Action::NextChange, w, on_file);
    menu = act(menu, "Previous Change", Action::PreviousChange, w, on_file);
    let unviewed = w.is_some_and(|w| on_code(w) && w.review.has_files());
    menu = act(
        menu,
        "Next Unviewed File",
        Action::NextUnviewed,
        w,
        unviewed,
    );
    act(
        menu,
        "Previous Unviewed File",
        Action::PreviousUnviewed,
        w,
        unviewed,
    )
}

fn item(w: Option<&Focused>) -> Menu {
    let shown = w.filter(|w| shows_item(w));
    let open = shown.and_then(|w| w.review.item.get_untracked());
    let mut menu = act(Menu::new(), "Refresh", Action::Refresh, w, shown.is_some()).separator();
    let page_free = shown.is_some_and(|w| !typing(w));
    menu = act(menu, "Comment…", Action::Comment, w, page_free);
    // Not over a composer already open, whose words it would throw away:
    // the page's own box to ask in is hidden then too.
    menu = run(
        menu,
        "Ask About This…",
        shown
            .filter(|w| w.review.composer.with_untracked(Option::is_none))
            .cloned()
            .map(|w| {
                move || {
                    w.review.show_tab(ItemTab::Conversation);
                    w.review
                        .ask_on_page(crate::review::threads::defaults(w.state));
                }
            }),
    );
    menu = act(
        menu,
        "Review…",
        Action::ToggleReview,
        w,
        shown.is_some_and(|w| crate::review::header::offers_review(w.review)),
    );
    menu = act(
        menu,
        "Merge…",
        Action::ToggleMerge,
        w,
        shown.is_some_and(|w| w.review.merge_offered.get_untracked()),
    );
    let file = shown.filter(|w| on_file(w)).and_then(|w| {
        let path = w.review.active.get_untracked()?;
        w.review
            .changed_files
            .with_untracked(|f| f.iter().find(|f| f.path == path).cloned())
            .filter(|f| f.viewed_key().is_some())
            .map(|f| w.review.is_viewed(&f))
    });
    let viewed = if file == Some(true) {
        "Mark File Not Viewed"
    } else {
        "Mark File Viewed"
    };
    menu = act(menu, viewed, Action::ToggleViewed, w, file.is_some());
    menu = menu.separator();
    menu = act(
        menu,
        "Start Work",
        Action::StartWork,
        w,
        open.as_deref()
            .is_some_and(crate::review::start_work::can_start_work),
    );
    let pull = shown.filter(|w| w.review.pull_step.with_untracked(Option::is_none));
    let pull_item = pull.and_then(|w| crate::review::open_pull::shown_item(w.state, w.review));
    let pull_name = match pull {
        Some(w) => w.review.presentation().change_request_name(),
        None => "pull request",
    };
    menu = run(
        menu,
        &format!("Open {}…", title_case(pull_name)),
        pull.cloned().zip(pull_item).map(|(w, id)| {
            move || crate::review::open_pull::open_and_reveal(w.state, w.review, &w.backend, &id)
        }),
    );
    menu = menu.submenu("Branch", |_| branch(shown));
    menu = menu.separator();
    menu = inbox_rows(menu, shown, open.as_deref());
    let put_away = open
        .as_deref()
        .and_then(|item| match item.checkout.as_ref() {
            Some(checkout) if checkout.owned => Some("Remove Worktree"),
            Some(_) if !item.is_archived() => Some("Hide"),
            _ => None,
        });
    let archive = shown
        .cloned()
        .zip(open.as_ref().map(|item| item.id.clone()))
        .filter(|_| put_away.is_some())
        .map(|(w, id)| {
            move || {
                w.backend.archive_item(&id);
            }
        });
    run(
        menu.separator(),
        put_away.unwrap_or("Remove Worktree"),
        archive,
    )
}

/// "pull request" as a menu writes it: "Pull Request".
fn title_case(words: &str) -> String {
    words
        .split(' ')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        })
        .collect::<Vec<String>>()
        .join(" ")
}

/// Push, Update Branch and Rebase, as the worktree's Branch row has them.
fn branch(shown: Option<&Focused>) -> Menu {
    use crate::review::summary;
    let menu = run(
        Menu::new(),
        "Push",
        shown
            .filter(|w| {
                !w.review.push_pending.get_untracked() && summary::can_push(w.state, w.review)
            })
            .cloned()
            .map(|w| move || summary::push(w.review, &w.backend)),
    );
    let menu = run(
        menu,
        "Update Branch",
        shown
            .filter(|w| !w.review.update_pending.get_untracked() && summary::can_update(w.review))
            .cloned()
            .map(|w| move || summary::update(w.review, &w.backend)),
    );
    run(
        menu,
        "Rebase",
        shown
            .filter(|w| !w.review.rebase_pending.get_untracked() && summary::can_rebase(w.review))
            .cloned()
            .map(|w| move || summary::rebase(w.review, &w.backend)),
    )
}

/// What the inbox has to do with the open item: Done, Mark Unread,
/// Snooze, Move to Inbox, Unsubscribe, and Pin, each as its row in the
/// inbox does it, and greyed where the row has none.
fn inbox_rows(menu: Menu, shown: Option<&Focused>, open: Option<&perch_core::Item>) -> Menu {
    use crate::ui::notifications::{self, InboxStanding};
    let here = shown.zip(open);
    let standing = here.and_then(|(w, item)| notifications::standing(w.state, item));
    let done = here
        .filter(|_| matches!(standing, Some(InboxStanding::Here { .. })))
        .map(|(w, item)| (w.clone(), item.clone()))
        .map(|(w, item)| {
            move || {
                notifications::done_item(w.state, &w.backend, &item);
            }
        });
    let menu = run(menu, "Mark Done", done);
    let more = here.map(|(w, item)| notifications::more_menu_of(w.state, w.backend.clone(), item));
    let unread = more.as_ref().and_then(|more| borrowed(more, "Mark Unread"));
    let menu = run(menu, "Mark Unread", unread.map(|unread| move || unread()));
    let snooze =
        here.map(|(w, item)| notifications::snooze_menu_of(w.state, w.backend.clone(), item));
    let menu = menu.submenu("Snooze", |sub| snooze.unwrap_or(sub));
    let restore = here
        .filter(|_| {
            matches!(
                standing,
                Some(InboxStanding::Done | InboxStanding::Snoozed(_))
            )
        })
        .map(|(w, item)| (w.clone(), item.clone()))
        .map(|(w, item)| {
            move || {
                notifications::move_to_inbox(w.state, &w.backend, &item);
            }
        });
    let menu = run(menu, "Move to Inbox", restore);
    let unsubscribe = more.as_ref().and_then(|more| borrowed(more, "Unsubscribe"));
    let menu = run(
        menu,
        "Unsubscribe",
        unsubscribe.map(|unsubscribe| move || unsubscribe()),
    );
    let pinned = open.is_some_and(perch_core::Item::is_pinned);
    let pin = here
        .map(|(w, item)| (w.backend.clone(), item.id.clone()))
        .map(|(backend, id)| move || backend.pin_item(&id, !pinned));
    menu.item(if pinned { "Unpin" } else { "Pin" }, move |item| {
        let item = item.accelerator_for(Action::Pin);
        match pin {
            Some(pin) => item.action(pin),
            None => item.enabled(false),
        }
    })
}

fn help() -> Menu {
    Menu::new()
        .item("Perch Field Guide", |item| {
            item.action(|| crate::ui::widgets::open_in_browser(GUIDE_URL))
        })
        .item("Keyboard Shortcuts", |item| {
            item.action(|| crate::windows::show_settings_at(Some(Section::KeyboardShortcuts)))
        })
        .separator()
        .item("Send Feedback…", |item| {
            item.accelerator_for(Action::SendFeedback)
                .action(crate::windows::show_feedback)
        })
        .item("Star Perch on GitHub", |item| {
            item.action(crate::windows::star_on_github)
        })
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use floem::headless::{HeadlessHarness, TestRoot};
    use floem::reactive::SignalUpdate;

    use super::*;
    use crate::backend::Backend;
    use crate::review::model::ReviewState;
    use crate::state::AppState;

    /// `menu` as the bar shows it but for the keys, which `key_of` has:
    /// each row with ✓ when checked and in brackets when greyed; a
    /// submenu's rows under it, indented.
    fn rows(menu: &Menu) -> Vec<String> {
        let mut lines = Vec::new();
        for row in menu.rows() {
            match row {
                Row::Separator => lines.push("—".to_string()),
                Row::Submenu { label, menu } => {
                    lines.push(if menu.can_open() {
                        format!("{label} ▸")
                    } else {
                        format!("({label} ▸)")
                    });
                    lines.extend(rows(menu).into_iter().map(|line| format!("  {line}")));
                }
                Row::Item(item) => {
                    let mark = if item.check_state() == Some(true) {
                        "✓ "
                    } else {
                        ""
                    };
                    let detail = item
                        .detail_text()
                        .map(|detail| format!(" [{detail}]"))
                        .unwrap_or_default();
                    let text = format!("{mark}{}{detail}", item.label());
                    lines.push(if item.can_pick() {
                        text
                    } else {
                        format!("({text})")
                    });
                }
            }
        }
        lines
    }

    /// The key the bar shows on the row named `label`, in `menu` or a
    /// submenu of it.
    fn key_of(menu: &Menu, label: &str) -> Option<Shortcut> {
        menu.rows().find_map(|row| match row {
            Row::Item(item) if item.label() == label => {
                Some(item.shortcut().and_then(super::super::shown_key))
            }
            Row::Submenu { menu, .. } => key_of(menu, label).map(Some),
            _ => None,
        })?
    }

    /// The row named `label`, in `menu` or a submenu of it.
    fn row<'a>(menu: &'a Menu, label: &str) -> &'a crate::ui::menu::Item {
        fn find<'a>(menu: &'a Menu, label: &str) -> Option<&'a crate::ui::menu::Item> {
            menu.rows().find_map(|row| match row {
                Row::Item(item) if item.label() == label => Some(item),
                Row::Submenu { menu, .. } => find(menu, label),
                _ => None,
            })
        }
        find(menu, label).unwrap_or_else(|| panic!("no {label:?} in {:?}", rows(menu)))
    }

    /// Pick the row named `label`, as a click on it in the bar would.
    fn pick(menu: &Menu, label: &str) {
        let item = row(menu, label);
        assert!(item.can_pick(), "{label:?} is greyed");
        (item.pick().expect("it runs nothing"))();
    }

    /// With no window open, File opens one, Open… and Settings, and Help
    /// has all it has; the rest is greyed until there is a window.
    #[test]
    fn with_no_window_only_what_needs_none_can_be_picked() {
        assert_eq!(
            rows(&menu(Title::File, None)),
            [
                "(New Work…)",
                "New Window",
                "—",
                "Open…",
                "Add Repository…",
                "(Environment ▸)",
                "—",
                "Open In ▸",
                "  (Browser)",
                &format!("  ({})", crate::ui::widgets::FILE_MANAGER),
                "  (Terminal)",
                "—",
                "(Close)",
                "(Close Window)",
            ]
        );
        assert_eq!(
            rows(&menu(Title::Help, None)),
            [
                "Perch Field Guide",
                "Keyboard Shortcuts",
                "—",
                "Send Feedback…",
                "Star Perch on GitHub",
            ]
        );
        assert_eq!(
            Title::ALL.map(Title::name),
            ["File", "Edit", "View", "Go", "Item", "Help"]
        );
        for title in Title::ALL {
            if matches!(title, Title::File | Title::Help) {
                continue;
            }
            let greyed = |line: &String| {
                let line = line.trim_start();
                line == "—" || line.starts_with('(') || line.ends_with('▸')
            };
            let rows = rows(&menu(title, None));
            assert!(rows.iter().all(greyed), "{title:?}: {rows:?}");
        }
    }

    /// A menu's footer has its line over it in the bar too.
    #[test]
    fn a_footer_has_its_line() {
        let menu = Menu::new()
            .item("Local", |item| item.action(|| {}))
            .footer()
            .item("Connect to SSH Host…", |item| item.action(|| {}))
            .tidy();
        assert_eq!(rows(&menu), ["Local", "—", "Connect to SSH Host…"]);
    }

    /// A row shows its action's first key, as the keymap has it, but not
    /// one that types, which a box being typed in has.
    #[test]
    fn a_row_shows_its_actions_key_unless_it_types() {
        let go = menu(Title::Go, None);
        assert_eq!(key_of(&go, "Back"), Shortcut::parse("super+["));
        assert_eq!(key_of(&go, "Go to Definition"), Shortcut::parse("f12"));
        assert_eq!(key_of(&go, "Next Item"), None, "j types");
        let edit = menu(Title::Edit, None);
        assert_eq!(key_of(&edit, "Paste"), Shortcut::parse("super+v"));
        assert_eq!(key_of(&edit, "Find…"), Shortcut::parse("super+f"));
        assert_eq!(key_of(&edit, "Search Sidebar"), None, "/ types");

        let _keymap = crate::keymap::install(crate::keymap::with_bindings(
            "history_back = ['super+alt+left', 'super+[']",
        ));
        assert_eq!(
            key_of(&menu(Title::Go, None), "Back"),
            Shortcut::parse("super+alt+left")
        );
    }

    fn named(id: floem::ViewId, name: &str) -> Option<floem::ViewId> {
        if id.debug_name().contains(name) {
            return Some(id);
        }
        id.children()
            .into_iter()
            .find_map(|child| named(child, name))
    }

    /// A window with nothing open, and the keyboard in it.
    fn window() -> (HeadlessHarness, Focused) {
        let state = AppState::new();
        let review = ReviewState::new();
        let backend = Rc::new(Backend::detached());
        // The root first, for the window's views to be made under it.
        let root = TestRoot::new();
        let view = crate::ui::app_view(state, review, backend.clone());
        let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        harness.rebuild();
        harness.paint();
        // A click in the window, for the keyboard to be in it.
        let pane = named(harness.root_id(), "pane-body")
            .expect("no empty pane")
            .get_visual_rect_no_clip()
            .center();
        harness.click(pane.x, pane.y);
        harness.rebuild();
        harness.paint();
        let focused = Focused {
            state,
            review,
            backend,
            root: state.root.get_untracked().expect("no root"),
        };
        (harness, focused)
    }

    /// A window with a file of an item's open on Code, the keyboard not
    /// yet in it.
    fn window_with_a_file_open() -> (HeadlessHarness, Focused) {
        let backend = Rc::new(Backend::detached());
        let (harness, state, review) =
            crate::ui::tests::window_with_a_file_open_on(backend.clone());
        let focused = Focused {
            state,
            review,
            backend,
            root: state.root.get_untracked().expect("no root"),
        };
        (harness, focused)
    }

    /// Put the keyboard in the open file's code.
    fn into_the_code(harness: &mut HeadlessHarness, w: &Focused) {
        let doc = w.review.docs.get_untracked().expect("no file shown");
        let code = doc.layout.head().content.expect("no code");
        code.request_focus();
        harness.rebuild();
        harness.paint();
        assert!(
            harness.is_focused(code),
            "the code didn't take the keyboard"
        );
    }

    /// A row does in the window what its key does there: Hide Sidebar
    /// hides it and Worktrees shows it on Worktrees, whatever keys they
    /// have, and the menu says so when it opens again.
    #[test]
    fn a_row_does_in_the_window_what_its_key_does() {
        let (mut harness, w) = window();
        let _keymap = crate::keymap::install(crate::keymap::with_bindings("toggle_sidebar = []"));
        assert!(w.state.sidebar_open.get_untracked());

        pick(&menu(Title::View, Some(&w)), "Hide Sidebar");
        harness.rebuild();
        assert!(!w.state.sidebar_open.get_untracked(), "the sidebar stayed");

        let view = menu(Title::View, Some(&w));
        assert_eq!(
            row(&view, "Inbox").check_state(),
            Some(false),
            "no tab shows"
        );
        pick(&view, "Worktrees");
        harness.rebuild();
        assert!(w.state.sidebar_open.get_untracked());
        assert_eq!(
            w.state.item_filters.with_untracked(|f| f.tab),
            SidebarTab::Worktrees
        );
        let view = menu(Title::View, Some(&w));
        assert_eq!(row(&view, "Worktrees").check_state(), Some(true));
        assert!(row(&view, "Hide Sidebar").can_pick());
    }

    /// Edit's rows are the keys of the box with the keyboard: Select All
    /// there, then what is typed replaces all of it.
    #[test]
    fn edit_presses_its_keys_in_the_box_with_the_keyboard() {
        let (mut harness, w) = window();
        pick(&menu(Title::Edit, Some(&w)), "Search Sidebar");
        harness.rebuild();
        harness.paint();
        assert!(w.state.search_focused.get_untracked(), "not in the search");
        for typed in ["a", "b"] {
            let key = Shortcut::parse(typed).unwrap();
            chosen::send_key(w.root, key, typed);
            harness.rebuild();
        }
        assert_eq!(w.state.item_query.get_untracked(), "ab");

        pick(&menu(Title::Edit, Some(&w)), "Select All");
        harness.rebuild();
        chosen::send_key(w.root, Shortcut::parse("c").unwrap(), "c");
        harness.rebuild();
        assert_eq!(w.state.item_query.get_untracked(), "c");
    }

    /// The window's own rows work wherever the keyboard is: in the code,
    /// whose editor keeps every key it hears, and nowhere at all.
    #[test]
    fn window_rows_work_with_the_keyboard_in_the_code_or_nowhere() {
        let (mut harness, w) = window_with_a_file_open();
        into_the_code(&mut harness, &w);
        assert!(w.state.sidebar_open.get_untracked());
        pick(&menu(Title::View, Some(&w)), "Hide Sidebar");
        harness.rebuild();
        assert!(!w.state.sidebar_open.get_untracked(), "the code kept it");

        harness.root_id().clear_focus();
        harness.rebuild();
        pick(&menu(Title::View, Some(&w)), "Show Sidebar");
        harness.rebuild();
        assert!(w.state.sidebar_open.get_untracked());
    }

    /// Close is greyed under a box over the window that keeps its keys,
    /// and Close and Edit's rows while a shortcut waits for keys, which
    /// would take the press as the shortcut.
    #[test]
    fn close_and_edit_wait_for_a_box_over_the_window_or_a_shortcut_being_set() {
        let (_harness, w) = window();
        let can_close = || row(&menu(Title::File, Some(&w)), "Close").can_pick();
        assert!(can_close());
        w.state.open_box.open.set(true);
        assert!(!can_close(), "under Open…");
        w.state.open_box.open.set(false);
        w.review.go_to.open.set(true);
        assert!(!can_close(), "under Go to File");
        w.review.go_to.open.set(false);

        assert!(row(&menu(Title::Edit, Some(&w)), "Paste").can_pick());
        w.state.settings.capturing.set(Some(w.root));
        assert!(!can_close(), "while a shortcut is set");
        assert!(!row(&menu(Title::Edit, Some(&w)), "Paste").can_pick());
    }

    /// Next and Previous Item walk the sidebar's rows, so they wait for
    /// it to show.
    #[test]
    fn next_item_waits_for_the_sidebar() {
        let (_harness, w) = window();
        assert!(row(&menu(Title::Go, Some(&w)), "Next Item").can_pick());
        w.state.sidebar_open.set(false);
        let go = menu(Title::Go, Some(&w));
        assert!(!row(&go, "Next Item").can_pick());
        assert!(!row(&go, "Previous Item").can_pick());
    }

    /// Ask About This… opens the page's box to ask in, and is greyed
    /// while a box is open, whose words it would throw away.
    #[test]
    fn ask_about_this_spares_an_open_composer() {
        let (mut harness, w) = window_with_a_file_open();
        pick(&menu(Title::Item, Some(&w)), "Ask About This…");
        harness.rebuild();
        assert!(w.review.composer.with_untracked(Option::is_some));
        assert!(!row(&menu(Title::Item, Some(&w)), "Ask About This…").can_pick());
    }

    /// With the keyboard in the code's find bar, Find Next and the
    /// toggles are the bar's; Find in Files' box toggles its own.
    #[test]
    fn find_rows_work_from_the_find_bar_and_find_in_files() {
        let (mut harness, w) = window_with_a_file_open();
        into_the_code(&mut harness, &w);
        pick(&menu(Title::Edit, Some(&w)), "Find…");
        harness.rebuild();
        harness.paint();
        assert!(w.review.find_open.get_untracked(), "no find bar");
        assert!(w.review.find_focused.get_untracked(), "not in the bar");
        let edit = menu(Title::Edit, Some(&w));
        assert!(row(&edit, "Find Next").can_pick());
        assert_eq!(row(&edit, "Match Case").check_state(), Some(false));
        pick(&edit, "Match Case");
        harness.rebuild();
        assert!(w.review.find_options.get_untracked().match_case);
        assert_eq!(
            row(&menu(Title::Edit, Some(&w)), "Match Case").check_state(),
            Some(true)
        );

        pick(&menu(Title::Edit, Some(&w)), "Find in Files…");
        harness.rebuild();
        harness.paint();
        assert!(
            w.review.search.focused.get_untracked(),
            "not in Find in Files"
        );
        let edit = menu(Title::Edit, Some(&w));
        assert_eq!(row(&edit, "Match Case").check_state(), Some(false));
        pick(&edit, "Regular Expression");
        harness.rebuild();
        assert!(w.review.search.options.get_untracked().regex);
        assert!(!w.review.find_options.get_untracked().regex);
    }
}
