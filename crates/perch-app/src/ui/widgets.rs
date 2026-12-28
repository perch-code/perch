//! Small building blocks shared by the panels.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Weak};

use floem::event::EventPropagation;
use floem::kurbo::{Rect, Size};
use floem::peniko::{
    Blob, Brush, Color, ImageAlphaType, ImageBrush, ImageData, ImageFormat, ImageQuality,
};
use floem::prelude::*;
use floem::reactive::{Effect, Memo};
use floem::style::Style;
use floem::views::{dyn_container, Container, Decorators, Empty, Label, Stack, SvgClass, SvgColor};
use floem::{Renderer, View, ViewId};
use perch_core::SubjectState;

use crate::icons::{self, CachedSvg, SidebarIcon};
use crate::state::{AppState, Checked};

use crate::theme::{self, Ink};

floem::style_class!(
    /// Inline shortcut text can yield its space to the control on a narrow toolbar.
    pub ShortcutHint
);

floem::style_class!(
    /// The glyph of an icon-only control. Its binding takes the glyph's
    /// place while the hints show.
    pub ShortcutIcon
);

const SHORTCUT_SIZE: f32 = 11.0;
const SHORTCUT_GAP: f64 = 6.0;
const GLYPH_SIZE: f32 = 16.0;

/// The extra room an inline binding needs, including its leading space.
pub(crate) fn shortcut_width(action: crate::keymap::Action) -> f64 {
    crate::keymap::label(action).map_or(0.0, |text| {
        theme::text_width(&text, SHORTCUT_SIZE).ceil() + SHORTCUT_GAP
    })
}

/// How far a binding stands out of the glyph whose place it takes.
pub(crate) fn shortcut_overhang(action: crate::keymap::Action) -> f64 {
    crate::keymap::label(action).map_or(0.0, |text| {
        (theme::text_width(&text, SHORTCUT_SIZE).ceil() - f64::from(GLYPH_SIZE)).max(0.0)
    })
}

/// Give a narrow toolbar's hints up: the text beside a label goes, and a
/// glyph keeps its place rather than yielding it to its binding.
pub(crate) fn without_shortcuts(s: Style) -> Style {
    s.class(ShortcutHint, |s| s.hide())
        .class(ShortcutIcon, |s| s.flex())
}

fn shortcut_label(action: crate::keymap::Action, gap: f64) -> Label {
    let binding = move || crate::keymap::label(action);
    Label::derived(move || binding().unwrap_or_default())
        .debug_name("shortcut hint")
        .class(ShortcutHint)
        .style(move |s| {
            s.margin_left(gap)
                .color(theme::fg_muted())
                .font_size(SHORTCUT_SIZE)
                .selectable(false)
                .apply_if(binding().is_none(), |s| s.hide())
        })
}

/// Show the current binding as secondary text beside the toolbar label.
pub(crate) fn with_shortcut_hint(
    action: crate::keymap::Action,
    content: impl IntoView + 'static,
) -> impl IntoView {
    Stack::horizontal((content, shortcut_label(action, SHORTCUT_GAP)))
        .style(|s| s.items_center().pointer_events_none())
}

/// Show the current binding in the place of an icon-only control's glyph
/// while the hints show. A control with no binding keeps its glyph.
pub(crate) fn with_shortcut_in_place(
    action: crate::keymap::Action,
    glyph: impl IntoView + 'static,
) -> impl IntoView {
    let glyph = glyph
        .into_view()
        .class(ShortcutIcon)
        .style(move |s| s.apply_if(crate::keymap::label(action).is_none(), |s| s.flex()));
    Stack::horizontal((glyph, shortcut_label(action, 0.0)))
        .style(|s| s.items_center().pointer_events_none())
}

/// Open an HTTP(S) link supplied by GitHub in the user's default browser.
///
/// Spawned and forgotten: waiting on `open` would block the UI thread for as
/// long as the browser takes to come to the front. Restricting the scheme keeps
/// local files and application URLs out while allowing GitHub Enterprise and
/// check providers to use their own hosts.
pub fn open_in_browser(url: &str) {
    if !is_browser_url(url) {
        tracing::warn!(url, "refusing to open a non-HTTP(S) link");
        return;
    }
    #[cfg(test)]
    OPENED.with(|opened| opened.borrow_mut().push(url.to_string()));
    #[cfg(not(test))]
    if let Err(e) = spawn_detached(std::process::Command::new(OPENER).arg(url)) {
        tracing::warn!(url, error = %e, "could not open link");
    }
}

/// Start a program that runs on its own, such as the opener or a terminal,
/// without waiting for it. A thread waits instead, so that when it exits it
/// is reaped rather than left a zombie until Perch quits. Gives the child's
/// pid.
pub(crate) fn spawn_detached(command: &mut std::process::Command) -> std::io::Result<u32> {
    let mut child = command.spawn()?;
    let pid = child.id();
    // The child has started whatever happens to the thread: a failure here
    // costs one zombie, not a second window from the next terminal tried.
    let _ = std::thread::Builder::new()
        .name("reap-child".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(pid)
}

/// What hands a link or a folder to the app the desktop picks for it.
const OPENER: &str = if cfg!(target_os = "macos") {
    "open"
} else {
    "xdg-open"
};

/// The app that shows a folder, by the name a menu gives it.
pub const FILE_MANAGER: &str = if cfg!(target_os = "macos") {
    "Finder"
} else {
    "File Manager"
};

/// Follow a link out of GitHub's or an agent's text: a pull request or
/// an issue opens in Perch, and anything else in the browser. Open on
/// GitHub buttons use `open_in_browser`, since going there is their point.
pub fn follow_link(url: &str, open_in: super::OpenIn, source: Option<floem::window::WindowId>) {
    if !crate::windows::open_link(url, open_in, source) {
        open_in_browser(url);
    }
}

#[cfg(test)]
thread_local! {
    /// The links opened, in order, so a test can see where a click led
    /// without a browser coming to the front.
    static OPENED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The links opened since the last call, and none of them again: a test
/// takes them before it clicks, so nothing an earlier test on the thread
/// opened is counted as its own.
#[cfg(test)]
pub(crate) fn opened() -> Vec<String> {
    OPENED.with(|opened| std::mem::take(&mut *opened.borrow_mut()))
}

/// The browser boundary is deliberately scheme-only: URLs passed here come
/// from GitHub, whose check details may live on another host.
fn is_browser_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// Where a login's page is on github.com: the profile of a person or an
/// organisation, and the app's page for a bot, whose login ends in
/// `[bot]` and whose profile path is a 404. Copilot signs as plain
/// `Copilot`, which has no page under that name either; the API sends
/// that login for its reviewer and for its coding agent alike, and Perch
/// keeps only the login, so the reviewer's page is assumed. `None` for the
/// empty login Perch keeps when GitHub sends no user at all.
pub fn profile_url(login: &str) -> Option<String> {
    if login.is_empty() {
        return None;
    }
    if login == "Copilot" {
        return Some("https://github.com/apps/copilot-pull-request-reviewer".into());
    }
    Some(match login.strip_suffix("[bot]") {
        Some(app) => format!("https://github.com/apps/{app}"),
        None => format!("https://github.com/{login}"),
    })
}

/// Profile links on a repository row use that provider's web mount.
pub(crate) fn profile_url_for(
    app: Option<AppState>,
    repo: Option<&perch_core::RepoKey>,
    login: &str,
) -> Option<String> {
    if login.is_empty() || login.contains('/') {
        return None;
    }
    let Some((app, repo)) = app.zip(repo) else {
        return profile_url(login);
    };
    app.forge_target_web_url(repo, &perch_forge::WebUrlTarget::User(login.to_owned()))
}

/// What a row calls someone: a login, which leads to their page on
/// GitHub, or a name that leads nowhere, an agent's model or "You"
/// before GitHub has said who the reader is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Name {
    Login(String),
    Plain(String),
}

impl Name {
    fn text(&self) -> &str {
        match self {
            Name::Login(text) | Name::Plain(text) => text,
        }
    }

    #[cfg(test)]
    fn profile_url(&self) -> Option<String> {
        match self {
            Name::Login(login) => profile_url(login),
            Name::Plain(_) => None,
        }
    }
}

/// A name as GitHub draws one: a login is a link, and a click on it opens
/// the person's page in the browser. `style` is the label's own, since a
/// byline and the strip set a name differently; the pointer and the
/// underline under it come with the link. A name that leads nowhere is
/// the same label, plain. A login the pointer rests on shows who it is
/// (`profile_card`).
///
/// The underline is the label's bottom border, kept transparent until the
/// pointer is over it, so a name is the same height whether or not it is
/// a link, and the row does not shift when the reader's login arrives.
/// The border comes out of the label's height, so a pixel of padding at
/// the top balances it and the text sits level with the words beside it.
pub fn name_label(
    name: impl Fn() -> Name + 'static,
    style: impl Fn(Style) -> Style + 'static,
) -> impl IntoView {
    let app: Option<AppState> = floem::reactive::Context::get();
    name_label_for(app, app.and_then(|s| s.current_repo()), name, style)
}

pub(crate) fn name_label_for(
    app: Option<AppState>,
    repo: Option<perch_core::RepoKey>,
    name: impl Fn() -> Name + 'static,
    style: impl Fn(Style) -> Style + 'static,
) -> impl IntoView {
    let name = std::rc::Rc::new(name);
    let text = {
        let name = name.clone();
        move || name().text().to_string()
    };
    let url = {
        let name = name.clone();
        let repo = repo.clone();
        std::rc::Rc::new(move || match name() {
            Name::Login(login) => profile_url_for(app, repo.as_ref(), &login),
            Name::Plain(_) => None,
        })
    };
    let click_url = url.clone();
    let login = {
        let name = name.clone();
        move || match name() {
            Name::Login(login) => Some(login),
            Name::Plain(_) => None,
        }
    };
    let label = Label::derived(text)
        .on_event(el::Click, move |_, _| match click_url() {
            Some(url) => {
                open_in_browser(&url);
                EventPropagation::Stop
            }
            None => EventPropagation::Continue,
        })
        .style(move |s| {
            let s = style(s)
                .padding_top(1.0)
                .border_bottom(1.0)
                .border_color(Color::TRANSPARENT);
            if url().is_some() {
                clickable(s).hover(|s| s.border_color(theme::fg_muted()))
            } else {
                s
            }
        })
        .debug_name("name label");
    super::profile_card::with_profile_card_for(label, repo, login)
}

/// What a menu calls showing one of the engine's paths: the file manager
/// for this machine's, an editor that reaches the host for a host's.
pub fn reveal_label(state: AppState) -> String {
    match state.place.get_untracked().host() {
        Some(_) => "Open in Editor".to_string(),
        None => format!("Reveal in {FILE_MANAGER}"),
    }
}

/// [`reveal_label`] in a list headed Open in: the app alone.
pub fn reveal_app_label(state: AppState) -> &'static str {
    match state.place.get_untracked().host() {
        Some(_) => "Editor",
        None => FILE_MANAGER,
    }
}

/// Show one of the engine's paths: on this machine, in the file manager;
/// on a host, in an editor that reaches it (see `remote::open_editor_on`).
pub fn reveal_in_file_manager(state: AppState, path: &std::path::Path) {
    match state.place.get_untracked().host() {
        Some(host) => crate::remote::open_editor_on(&host, path),
        None => reveal_here(path),
    }
}

/// Show a directory in the Finder, selected in its parent. Elsewhere there
/// is no common way to select a file, so the directory itself opens in
/// the file manager.
pub fn reveal_here(path: &std::path::Path) {
    let mut command = std::process::Command::new(OPENER);
    if cfg!(target_os = "macos") {
        command.arg("-R");
    }
    if let Err(e) = spawn_detached(command.arg(path)) {
        tracing::warn!(path = %path.display(), error = %e, "could not show folder");
    }
}

/// Open one of the engine's text files in the reader's editor: on a host,
/// one that reaches it.
pub fn open_in_editor(state: AppState, path: &std::path::Path) {
    match state.place.get_untracked().host() {
        Some(host) => crate::remote::open_editor_on(&host, path),
        None => open_in_editor_here(path),
    }
}

/// Open a text file on this machine in the reader's editor: on macOS the
/// app set for plain text (`open -t`), since a `.toml` may belong to
/// nothing; elsewhere the desktop's choice for the file.
pub fn open_in_editor_here(path: &std::path::Path) {
    let mut command = std::process::Command::new(OPENER);
    if cfg!(target_os = "macos") {
        command.arg("-t");
    }
    #[cfg(test)]
    {
        let _ = command;
        OPENED.with(|opened| opened.borrow_mut().push(path.display().to_string()));
    }
    #[cfg(not(test))]
    if let Err(e) = spawn_detached(command.arg(path)) {
        tracing::warn!(path = %path.display(), error = %e, "could not open in an editor");
    }
}

/// Open a terminal window in one of the engine's directories: on a host,
/// a shell there by ssh.
pub fn open_in_terminal(state: AppState, path: &std::path::Path) {
    match state.place.get_untracked().host() {
        Some(host) => crate::remote::open_terminal_on(&host, path),
        None => open_terminal_here(path),
    }
}

/// Open a terminal window in a directory: Terminal on macOS. Elsewhere
/// `$TERMINAL`, as the reader set it, then the common ones in turn; each
/// starts in the directory it is spawned in.
fn open_terminal_here(path: &std::path::Path) {
    if cfg!(target_os = "macos") {
        let _ = spawn_detached(
            std::process::Command::new("open")
                .arg("-a")
                .arg("Terminal")
                .arg(path),
        );
        return;
    }
    let chosen = std::env::var("TERMINAL")
        .ok()
        .filter(|t| !t.trim().is_empty());
    let candidates = chosen.iter().map(String::as_str).chain([
        "x-terminal-emulator",
        "xdg-terminal-exec",
        "xfce4-terminal",
        "gnome-terminal",
        "konsole",
        "kitty",
        "alacritty",
        "foot",
        "wezterm",
        "xterm",
    ]);
    for candidate in candidates {
        let mut words = candidate.split_whitespace();
        let Some(program) = words.next() else {
            continue;
        };
        let spawned = spawn_detached(
            std::process::Command::new(program)
                .args(words)
                .current_dir(path),
        );
        if spawned.is_ok() {
            return;
        }
    }
    tracing::warn!(path = %path.display(), "no terminal found; set $TERMINAL");
}

pub fn copy_to_clipboard(text: String) {
    #[cfg(test)]
    COPIED.with(|copied| copied.borrow_mut().push(text.clone()));
    if let Err(e) = floem::Clipboard::set_contents(text) {
        tracing::warn!(error = ?e, "could not write to the clipboard");
    }
}

pub fn paste_from_clipboard() -> Option<String> {
    #[cfg(test)]
    if let Some(text) = PASTED.with(|pasted| pasted.borrow().clone()) {
        return Some(text);
    }
    floem::Clipboard::get_contents().ok()
}

#[cfg(test)]
thread_local! {
    /// What was copied, in order: the headless window has no clipboard
    /// to read back.
    static COPIED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// What [`paste_from_clipboard`] returns in tests when set.
    static PASTED: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// What was copied since the last call, and none of it again.
#[cfg(test)]
pub(crate) fn copied() -> Vec<String> {
    COPIED.with(|copied| std::mem::take(&mut *copied.borrow_mut()))
}

/// Override what [`paste_from_clipboard`] returns in tests; `None` clears it.
#[cfg(test)]
pub(crate) fn set_test_clipboard(text: Option<String>) {
    PASTED.with(|pasted| *pasted.borrow_mut() = text);
}

/// A row the worktree menu starts with, about trusting the code: its
/// name, its icon and what it does.
pub type TrustRow = (String, SidebarIcon, std::rc::Rc<dyn Fn()>);

/// The menu every worktree offers: where it is, and how to get there.
///
/// The `trust` rows go first, such as Trust and Start while a server
/// waits for the reader to trust the code: they are still there once the
/// toast that asked has gone. The item's details add what can be done
/// with the worktree after these: see `review::summary`.
pub fn worktree_menu(
    state: AppState,
    path: std::path::PathBuf,
    trust: Vec<TrustRow>,
) -> crate::ui::menu::Menu {
    use crate::ui::menu::Menu;

    let (reveal, terminal, copy) = (path.clone(), path.clone(), path);
    let mut menu = Menu::new();
    for (label, icon, action) in trust {
        menu = menu.item(label, move |item| item.icon(icon).action(move || action()));
    }
    menu.separator()
        .item(reveal_label(state), move |item| {
            item.icon(SidebarIcon::Folder)
                .action(move || reveal_in_file_manager(state, &reveal))
        })
        .item("Open in Terminal", move |item| {
            item.icon(SidebarIcon::Terminal)
                .action(move || open_in_terminal(state, &terminal))
        })
        .item("Copy Path", move |item| {
            item.icon(SidebarIcon::Copy)
                .action(move || copy_to_clipboard(copy.to_string_lossy().into_owned()))
        })
}

/// A text editor in its box: the room around the lines, the surface and,
/// on the canvas, a border that takes the accent while the lines have the
/// keyboard. A box on a card's subtle surface has no border.
///
/// `height` gives the shortest and the tallest the box is: it starts at
/// the first, grows with what is typed, and scrolls its lines once it
/// reaches the second. It is asked on every style pass, so a box the
/// reader drags to a height of their own follows the drag.
///
/// The room is padding on a container around the editor, not on the
/// editor: floem lays the lines out in a layer that fills the editor's
/// padding box, so padding on the editor itself would put the wrap edge,
/// and the last word of a line, in the padding. The keyboard is the inner
/// editor view's, not the box's, so the border follows `focus_within`.
pub fn editor_box(
    editor: impl IntoView + 'static,
    height: impl Fn() -> (f64, f64) + 'static,
    bordered: bool,
) -> Container {
    Container::new(editor)
        .style(move |s| {
            let (shortest, tallest) = height();
            let s = s
                .width_full()
                .min_height(shortest)
                .max_height(tallest)
                .padding(theme::EDITOR_BOX_PADDING)
                .background(theme::canvas())
                .border_radius(theme::RADIUS_LG);
            if bordered {
                s.border(1.0)
                    .border_color(theme::border())
                    .focus_within(|s| s.border_color(theme::accent()))
            } else {
                s.border(0.0)
            }
        })
        .debug_name("editor-box")
}

/// Keeps every line of a box's text laid out, so the rows a wrapped line
/// takes are counted rather than guessed.
///
/// floem lays out only the lines on screen, counts a line it has not laid
/// out as a single row, and drops every layout on each edit and each new
/// wrap width. In a box scrolled down a text that wraps, the rows above
/// the view shrank under it with every key, and the caret was put on its
/// line's first row until the line was laid out again, so the box jumped
/// to the top and back as it was typed into. A question or a review is
/// short enough to lay out whole.
///
/// The lines are laid out again whenever the document marks its layouts
/// stale, in a memo rather than an effect: floem runs memos first, so
/// they are all there before the editor's own effect places the rows on
/// screen. floem drops them for a new width in an effect of its own; the
/// effect here, made after the editor's, runs after that one and marks
/// the layouts stale, so they are laid out again at the new width.
fn lay_out_every_line(editor: &floem::views::editor::Editor) {
    use floem::reactive::{Effect, Memo};

    let ed = editor.clone();
    Memo::new(move |_| {
        let rev = ed.doc().cache_rev().get();
        Effect::untrack(|| {
            ed.lines()
                .init_all(rev, ed.config_id(), ed.text_prov(), false)
        });
        rev
    });

    let ed = editor.clone();
    let width = std::cell::Cell::new(None);
    Effect::new(move |_| {
        let now = ed.viewport.with(|v| v.width());
        if width.replace(Some(now)).is_some_and(|was| was != now) {
            ed.doc().cache_rev().update(|rev| *rev += 1);
        }
    });
}

/// An editor for prose, as a description or a review is typed: the
/// placeholder while it is empty, no gutter, every line laid out
/// (`lay_out_every_line`), and lines as wide as the editor. Given a token
/// from `ReviewState::next_token`, it styles Markdown as it is typed.
///
/// floem makes the lines as wide as the widest of them, and a wrapped
/// line's width counts the space it breaks on, which hangs past the wrap
/// edge. The lines came out a few points wider than the editor, which
/// then scrolled sideways and drew a bar over the last line. They are
/// held to the width of the scroll they sit in, as wide as they are
/// when no line overhangs. A percentage would leave out the room taffy
/// keeps there for a scrollbar, and with it the clicks along the right
/// edge.
pub(crate) fn prose_editor(
    text: impl Into<String>,
    placeholder: impl Into<String>,
    markdown: Option<u64>,
) -> TextEditor {
    let editor = text_editor(text.into())
        .placeholder(placeholder)
        .editor_style(|s| {
            s.hide_gutter(true)
                .placeholder_color(theme::fg_muted())
                .selection_color(theme::selection_bg())
        });
    let editor = match markdown {
        Some(id) => {
            let doc = editor.editor().doc();
            editor.styling(crate::review::composer_styling::ComposerStyling::new(
                doc, id,
            ))
        }
        None => editor,
    };
    lay_out_every_line(editor.editor());
    let menu_ed = editor.editor().clone();
    let editor_id = editor.id();
    let editor = editor.on_event_with_config(
        floem::event::listener::PointerDown,
        floem::context::EventCallbackConfig {
            phases: floem::context::Phases::CAPTURE,
        },
        move |cx, press: &floem::ui_events::pointer::PointerButtonEvent| {
            use floem::ui_events::pointer::PointerButton;
            if press.button != Some(PointerButton::Secondary) {
                return EventPropagation::Continue;
            }
            menu_ed.end_drag();
            let at = cx.world_transform.inverse() * press.state.logical_point();
            let selected = selected_editor_text(&menu_ed);
            if selected.is_none() {
                if let Some(content) = menu_ed.editor_view_id.get_untracked() {
                    let local = at - content.get_visual_rect_no_clip().origin().to_vec2();
                    let mode = menu_ed.cursor.with_untracked(|c| c.get_mode());
                    let (offset, _, affinity) = menu_ed.offset_of_point(mode, local);
                    menu_ed
                        .cursor
                        .set(floem::views::editor::core::cursor::Cursor::new(
                            floem::views::editor::core::cursor::CursorMode::Insert(
                                floem::views::editor::core::selection::Selection::caret(
                                    offset, affinity,
                                ),
                            ),
                            None,
                            None,
                        ));
                }
            }
            let menu = prose_editor_menu(&menu_ed, selected);
            crate::ui::menu::open_at(cx, editor_id, at, menu);
            EventPropagation::Stop
        },
    );
    let parent = editor.editor().parent_size;
    let room = floem::reactive::Memo::new(move |_| parent.with(|r| r.width()));
    editor.style(move |s| {
        let width = room.get();
        s.class(floem::views::editor::view::EditorViewClass, move |s| {
            s.width(width)
        })
    })
}

/// The non-empty selected text in `ed`, if any, with multiple regions joined
/// by line breaks.
fn selected_editor_text(ed: &floem::views::editor::Editor) -> Option<String> {
    let text = ed.doc().text().to_string();
    let out = ed.cursor.with_untracked(|c| {
        let mut out = String::new();
        for (a, b, _) in c.mode.regions_iter() {
            let (lo, hi) = (a.min(b).min(text.len()), a.max(b).min(text.len()));
            if lo == hi {
                continue;
            }
            if !out.is_empty() {
                out.push('\n');
            }
            if let Some(slice) = text.get(lo..hi) {
                out.push_str(slice);
            }
        }
        out
    });
    (!out.is_empty()).then_some(out)
}

/// Right-click menu for a prose composer: Cut, Copy, Paste and Select All
/// (Copy and Select All alone while read-only).
fn prose_editor_menu(
    ed: &floem::views::editor::Editor,
    selected: Option<String>,
) -> crate::ui::menu::Menu {
    use crate::ui::menu::{Menu, Shortcut};
    use floem::views::editor::command::Command;
    use floem::views::editor::core::command::{EditCommand, MultiSelectionCommand};

    let read_only = ed.read_only.get_untracked();
    let has_selection = selected.is_some();
    let has_text = !ed.doc().text().is_empty();
    let focus = {
        let ed = ed.clone();
        move || {
            if let Some(id) = ed.editor_view_id.get_untracked() {
                id.request_focus();
            }
        }
    };
    let mut menu = Menu::new().return_focus(ed.editor_view_id.get_untracked());
    if !read_only {
        let cut_text = selected.clone();
        let cut_ed = ed.clone();
        menu = menu.item("Cut", |item| {
            let item = item.icon(SidebarIcon::Cut).enabled(has_selection);
            let item = match Shortcut::parse("super+KeyX") {
                Some(shortcut) => item.accelerator(shortcut),
                None => item,
            };
            item.action(move || {
                if let Some(text) = &cut_text {
                    copy_to_clipboard(text.clone());
                    cut_ed.doc().run_command(
                        &cut_ed,
                        &Command::Edit(EditCommand::DeleteSelection),
                        None,
                        Modifiers::empty(),
                    );
                }
                focus();
            })
        });
    }
    {
        let copy_text = selected;
        menu = menu.item("Copy", |item| {
            let item = item.icon(SidebarIcon::Copy).enabled(has_selection);
            let item = match Shortcut::parse("super+KeyC") {
                Some(shortcut) => item.accelerator(shortcut),
                None => item,
            };
            item.action(move || {
                if let Some(text) = &copy_text {
                    copy_to_clipboard(text.clone());
                }
                focus();
            })
        });
    }
    if !read_only {
        let paste_ed = ed.clone();
        menu = menu.item("Paste", |item| {
            let item = item.icon(SidebarIcon::Paste);
            let item = match Shortcut::parse("super+KeyV") {
                Some(shortcut) => item.accelerator(shortcut),
                None => item,
            };
            item.action(move || {
                if let Some(text) = paste_from_clipboard() {
                    let normalized = text.replace("\r\n", "\n");
                    if !normalized.is_empty() {
                        paste_ed.receive_char(&normalized);
                    }
                }
                focus();
            })
        });
    }
    let select_ed = ed.clone();
    menu.separator().item("Select All", |item| {
        let item = item.icon(SidebarIcon::SelectAll).enabled(has_text);
        let item = match Shortcut::parse("super+KeyA") {
            Some(shortcut) => item.accelerator(shortcut),
            None => item,
        };
        item.action(move || {
            select_ed.doc().run_command(
                &select_ed,
                &Command::MultiSelection(MultiSelectionCommand::SelectAll),
                None,
                Modifiers::empty(),
            );
            focus();
        })
    })
}

/// Cycle through the controls of a page or popover without tabbing into
/// the content underneath it.
pub(crate) fn cycle_focus(cx: &mut floem::context::EventCx<'_>, root: ViewId, backwards: bool) {
    cx.prevent_default();
    let mut stops = Vec::new();
    tab_stops(root, &mut stops);
    if stops.is_empty() {
        return;
    }
    let at = stops.iter().position(|id| cx.window_state.is_focused(*id));
    let last = stops.len() - 1;
    let next = match (at, backwards) {
        (None, false) => 0,
        (None, true) => last,
        (Some(at), false) if at == last => 0,
        (Some(at), false) => at + 1,
        (Some(0), true) => last,
        (Some(at), true) => at - 1,
    };
    stops[next].request_focus();
}

/// The views under `id` that Tab stops at, in the order they are built.
fn tab_stops(id: ViewId, stops: &mut Vec<ViewId>) {
    if id.is_hidden() {
        return;
    }
    let stop = id
        .focus_nav_meta_for_element(id.get_element_id())
        .is_some_and(|meta| meta.is_keyboard_navigable() && meta.enabled);
    if stop && !id.is_disabled() {
        stops.push(id);
    }
    for child in id.children() {
        tab_stops(child, stops);
    }
}

/// Activate a custom control once per click or key press. Floem also
/// synthesizes a click on key release, which would undo a toggle.
pub(crate) fn on_press(
    view: impl IntoView + 'static,
    action: impl Fn() + 'static,
) -> impl IntoView {
    on_link_press(view, move |_| action())
}

/// As `on_press`, with the destination window for a link.
pub(crate) fn on_link_press(
    view: impl IntoView + 'static,
    action: impl Fn(super::OpenIn) + 'static,
) -> impl IntoView {
    let action = std::rc::Rc::new(action);
    let click = action.clone();
    view.on_event_stop(el::Click, move |cx, _| {
        if !cx.triggered_by.is_some_and(|e| e.is_keyboard_trigger()) {
            click(super::OpenIn::for_click(cx));
        }
    })
    .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
        if matches!(key.code, Code::Enter | Code::NumpadEnter | Code::Space)
            && key.modifiers.is_empty()
            && !key.repeat
        {
            action(super::OpenIn::Here);
            EventPropagation::Stop
        } else {
            EventPropagation::Continue
        }
    })
    .style(|s| {
        clickable(s)
            .keyboard_navigable()
            .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
    })
}

pub fn clickable(style: floem::style::Style) -> floem::style::Style {
    style
        .selectable(false)
        .hover(|s| s.cursor(floem::style::CursorStyle::Pointer))
}

/// Names as a sentence lists them: "A", "A and B", "A, B and C".
pub(crate) fn listed(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// A link in a line of words: the pointer over it, and an underline, the
/// label's bottom border, that shows under the pointer. The pixel of
/// padding on top balances the border, so the text sits level with the
/// words beside it, as a name's does.
pub(crate) fn underlined_link(s: floem::style::Style) -> floem::style::Style {
    clickable(
        s.padding_top(1.0)
            .border_bottom(1.0)
            .border_color(Color::TRANSPARENT),
    )
    .hover(|s| s.border_color(theme::fg_muted()))
}

floem::prop_extractor! {
    CachedSvgStyle {
        svg_color: SvgColor,
        text_color: floem::style::TextColor,
    }
}

struct CachedSvgView {
    id: ViewId,
    svg: Option<Arc<CachedSvg>>,
    svg_style: CachedSvgStyle,
    aspect_ratio: f32,
}

impl CachedSvgView {
    fn from_cached(svg: Option<Arc<CachedSvg>>) -> Self {
        let aspect_ratio = match svg.as_ref() {
            Some(s) if s.height != 0.0 => s.width / s.height,
            Some(_) => f32::NAN,
            None => 1.0,
        };
        Self {
            id: ViewId::new(),
            svg,
            svg_style: Default::default(),
            aspect_ratio,
        }
    }
}

impl View for CachedSvgView {
    fn id(&self) -> ViewId {
        self.id
    }

    fn debug_name(&self) -> Cow<'static, str> {
        "Svg".into()
    }

    fn view_style(&self) -> Option<Style> {
        if !self.aspect_ratio.is_nan() {
            Some(Style::new().aspect_ratio(self.aspect_ratio))
        } else {
            None
        }
    }

    fn style_pass(&mut self, cx: &mut floem::context::StyleCx<'_>) {
        let style = cx.style();
        self.svg_style.read_style(cx, &style);
        if let Some(svg) = &self.svg {
            let aspect_ratio = svg.width / svg.height;
            if self.aspect_ratio != aspect_ratio {
                self.aspect_ratio = aspect_ratio;
            }
        }
    }

    fn update(&mut self, _cx: &mut floem::context::UpdateCx, state: Box<dyn std::any::Any>) {
        if let Ok(next) = state.downcast::<Option<Arc<CachedSvg>>>() {
            let next = *next;
            let same = match (&self.svg, &next) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if same {
                return;
            }
            let old_size = self.svg.as_ref().map(|s| (s.width, s.height));
            let new_size = next.as_ref().map(|s| (s.width, s.height));
            self.aspect_ratio = next.as_ref().map_or(f32::NAN, |s| {
                if s.height == 0.0 {
                    f32::NAN
                } else {
                    s.width / s.height
                }
            });
            self.svg = next;
            if old_size != new_size {
                self.id.request_layout();
            }
            self.id.request_paint();
        }
    }

    fn paint(&mut self, cx: &mut floem::context::PaintCx) {
        if let Some(svg) = self.svg.as_ref() {
            let layout = self.id.get_layout().unwrap_or_default();
            let rect = floem::kurbo::Size::new(
                f64::from(layout.size.width),
                f64::from(layout.size.height),
            )
            .to_rect();
            let color = self
                .svg_style
                .svg_color()
                .or_else(|| self.svg_style.text_color().map(Brush::Solid));
            cx.draw_svg(
                floem_renderer::Svg {
                    tree: &svg.tree,
                    hash: &svg.hash,
                },
                rect,
                color.as_ref(),
            );
        }
    }
}

fn static_cached_icon(
    svg: Option<Arc<CachedSvg>>,
    color: impl Fn() -> Color + 'static,
) -> impl IntoView {
    CachedSvgView::from_cached(svg)
        .class(SvgClass)
        .style(move |s| s.size(16.0, 16.0).color(color()))
}

fn reactive_cached_icon(
    source: impl Fn() -> Option<Arc<CachedSvg>> + 'static,
    color: impl Fn() -> Color + 'static,
) -> impl IntoView {
    let view = CachedSvgView::from_cached(None);
    let id = view.id;
    Effect::new(move |_| {
        id.update_state(source());
    });
    view.class(SvgClass)
        .style(move |s| s.size(16.0, 16.0).color(color()))
}

/// A 16px icon in a colour of its own.
///
/// floem draws an SVG in the view's text colour rather than the markup's
/// fills, so the colour has to be set on the view or every icon comes out
/// the same near-black as the body text.
pub fn icon_in(
    source: impl Fn() -> String + 'static,
    color: impl Fn() -> Color + 'static,
) -> impl IntoView {
    reactive_cached_icon(
        move || {
            let markup = source();
            icons::cached_svg_from_str(&markup)
        },
        color,
    )
}

pub fn sidebar_glyph(name: SidebarIcon, color: impl Ink) -> impl IntoView {
    static_cached_icon(Some(icons::cached_sidebar_svg(name)), color)
}

pub fn dynamic_sidebar_glyph(
    name: impl Fn() -> SidebarIcon + 'static,
    color: impl Fn() -> Color + 'static,
) -> impl IntoView {
    reactive_cached_icon(move || Some(icons::cached_sidebar_svg(name())), color)
}

/// The pull request or issue state glyph GitHub draws, in `color`: the
/// state's own colour on a live row, or a grey on an archived one.
pub fn state_glyph(state: SubjectState, color: impl Ink) -> impl IntoView {
    static_cached_icon(Some(icons::cached_state_svg(state)), color)
}

pub(crate) fn agent_logo_glyph(
    backend: perch_agent::Backend,
    color: impl Fn() -> Color + 'static,
) -> impl IntoView {
    static_cached_icon(icons::cached_agent_logo_svg(backend), color)
}

pub(crate) fn agent_avatar_glyph(
    backend: Option<perch_agent::Backend>,
    color: impl Fn() -> Color + 'static,
) -> impl IntoView {
    static_cached_icon(Some(icons::cached_agent_avatar_svg(backend)), color)
}

/// A checkbox.
///
/// Toggling happens on pointer-down, and the click is swallowed, so checking
/// a box inside a row-shaped button does not also open the row.
pub fn checkbox(
    checked: impl Fn() -> Checked + 'static,
    on_toggle: impl Fn() + 'static,
) -> impl IntoView {
    // Two readers, one closure: the container picks the glyph and the style
    // picks the fill, and a closure that captures a thread id is not Copy.
    let checked = std::rc::Rc::new(checked);
    let for_glyph = checked.clone();
    let checked_memo = floem::reactive::Memo::new(move |_| for_glyph());

    let box_ = Container::new(
        dyn_container(
            move || checked_memo.get(),
            |checked| match checked {
                Checked::Empty => Empty::new().into_any(),
                Checked::Full => sidebar_glyph(SidebarIcon::Check, theme::canvas)
                    .style(|s| s.size_full())
                    .into_any(),
            },
        )
        .style(|s| s.size(12.0, 12.0).items_center().justify_center()),
    )
    .style(move |s| {
        let base = s
            .size(16.0, 16.0)
            .items_center()
            .justify_center()
            .border_radius(4.0)
            .border(1.5);
        if checked() == Checked::Empty {
            base.background(theme::canvas())
                .border_color(theme::border())
        } else {
            base.background(theme::accent())
                .border_color(theme::accent())
        }
    });

    // The listeners sit on a box half again as wide as the one that is drawn.
    // A click is the view that both the press and the release land in, so a
    // press on a 16px target that drifts a few pixels before release counts
    // as a click on the row, which opens the file.
    Container::new(box_)
        .on_event_stop(floem::event::listener::PointerDown, move |_, _| on_toggle())
        // Belt and braces: the row around this one is itself a button.
        .on_event_stop(floem::event::listener::Click, |_, _| {})
        .style(|s| {
            clickable(s)
                .size(26.0, 26.0)
                .items_center()
                .justify_center()
                .hover(|s| s.background(theme::badge_bg()))
                .border_radius(6.0)
        })
}

/// A small bordered text button, as under a Delete confirmation.
pub fn text_button(
    label: impl Fn() -> String + 'static,
    glyph: SidebarIcon,
    on_click: impl Fn() + 'static,
) -> impl IntoView {
    Container::new(
        Stack::horizontal((
            sidebar_glyph(glyph, theme::fg_muted).style(|s| s.margin_right(6.0)),
            Label::derived(label).style(|s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg())
                    .selectable(false)
            }),
        ))
        .style(|s| s.items_center()),
    )
    .on_event_stop(floem::event::listener::Click, move |_, _| on_click())
    .style(|s| {
        clickable(s)
            .height(28.0)
            .items_center()
            .padding_horiz(10.0)
            .background(theme::canvas())
            .border(1.0)
            .border_color(theme::border())
            .border_radius(theme::RADIUS)
            .hover(|s| s.background(theme::canvas_hover()))
    })
}

/// A confirmation's question and the detail the reader needs to check.
/// Both lines can wrap, including long repository and branch names.
pub(crate) fn confirmation_heading(
    glyph: impl IntoView + 'static,
    tint: impl Ink,
    title: &str,
    detail: &str,
) -> impl IntoView {
    let icon = Container::new(glyph).style(move |s| {
        s.size(32.0, 32.0)
            .flex_shrink(0.0_f32)
            .items_center()
            .justify_center()
            .border_radius(16.0)
            .background(tint().with_alpha(0.09))
    });
    let text = Stack::vertical((
        Label::new(title).style(|s| {
            s.font_size(theme::TEXT_TITLE)
                .font_weight(theme::weight_strong())
                .color(theme::fg())
                .text_wrap()
        }),
        Label::new(detail).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_muted())
                .text_wrap()
        }),
    ))
    .style(|s| s.flex_col().gap(3.0).min_width(0.0));
    Stack::horizontal((icon, text)).style(|s| s.items_center().gap(10.0).selectable(false))
}

/// Keep Cancel and the action together when they wrap under the question.
pub(crate) fn confirmation_actions(
    cancel: impl IntoView + 'static,
    confirm: impl IntoView + 'static,
) -> impl IntoView {
    Stack::horizontal((cancel, confirm)).style(|s| {
        s.gap(8.0)
            .justify_end()
            .flex_wrap(floem::style::FlexWrap::Wrap)
    })
}

/// A question before a delete, on the notice colours: `question`, what
/// goes in `what` under it, then `go`, with the trash glyph, and Cancel.
/// A click inside goes no further. It is named `{name}-confirmation`, its
/// buttons `confirm-{name}` and `cancel-{name}`; the caller places it.
pub(crate) fn confirmation(
    name: &'static str,
    question: String,
    what: String,
    go: &'static str,
    on_go: impl Fn() + 'static,
    on_cancel: impl Fn() + 'static,
) -> impl IntoView {
    Stack::vertical((
        Label::new(question).style(|s| {
            s.font_size(theme::TEXT_META)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .selectable(false)
        }),
        Label::new(what).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_muted())
                .text_wrap()
                .width_full()
                .margin_top(2.0)
        }),
        Stack::horizontal((
            text_button(move || go.to_string(), SidebarIcon::Trash, on_go)
                .debug_name(format!("confirm-{name}")),
            text_button(|| "Cancel".to_string(), SidebarIcon::Close, on_cancel)
                .debug_name(format!("cancel-{name}")),
        ))
        .style(|s| s.gap(6.0).margin_top(8.0)),
    ))
    .debug_name(format!("{name}-confirmation"))
    .on_event_stop(floem::event::listener::Click, |_, _| {})
    .style(|s| {
        s.flex_col()
            .width_full()
            .padding(10.0)
            .background(theme::notice_bg())
            .border(1.0)
            .border_color(theme::notice_border())
            .border_radius(theme::RADIUS)
    })
}

pub(crate) fn progress_bar(
    percent: impl Fn() -> u8 + 'static,
    fill: &'static str,
) -> impl IntoView {
    Container::new(Empty::new().debug_name(fill).style(move |s| {
        s.height_full()
            .width_pct(f64::from(percent()))
            .background(theme::running())
            .border_radius(3.0)
    }))
    .style(move |s| {
        s.width_full()
            .height(4.0)
            .background(theme::running().with_alpha(0.14))
            .border_radius(2.0)
    })
}

/// Keep the spinner's size and track when a transfer gets a byte count,
/// but only repaint the measured ring when progress changes.
pub(crate) fn progress_ring(percent: Memo<Option<u8>>, debug: &'static str) -> impl IntoView {
    use floem::kurbo::{Arc, Circle, Stroke, Vec2};
    use std::f64::consts::TAU;

    let measured = Memo::new(move |_| percent.get().is_some());
    dyn_container(
        move || measured.get(),
        move |measured| {
            if !measured {
                return crate::review::run_view::spinner(theme::running)
                    .style(|s| s.size_full())
                    .into_any();
            }
            floem::views::canvas(move |cx, size| {
                let radius = size.width.min(size.height) / 2.0 - 1.0;
                if radius <= 0.0 {
                    return;
                }
                let center = size.to_rect().center();
                let stroke = Stroke::new(1.75);
                cx.stroke(&Circle::new(center, radius), theme::border(), &stroke);
                let arc = Arc {
                    center,
                    radii: Vec2::new(radius, radius),
                    start_angle: -TAU / 4.0,
                    sweep_angle: TAU * f64::from(percent.get().unwrap_or(0)) / 100.0,
                    x_rotation: 0.0,
                };
                cx.stroke(&arc, theme::running(), &stroke);
            })
            .debug_name(debug)
            .style(|s| s.size_full())
            .into_any()
        },
    )
    .style(|s| {
        s.size(15.0, 15.0)
            .flex_shrink(0.0_f32)
            .pointer_events_none()
    })
}

pub(crate) const POPOVER_EDGE: f64 = 8.0;

/// Where a popover `size` big goes under `trigger`, its right edge at
/// the trigger's, in a window `window` big: above it without room below.
pub(crate) fn popover_position(trigger: Rect, size: Size, window: Size) -> (f64, f64) {
    const GAP: f64 = 4.0;
    let x = (trigger.x1 - size.width)
        .min(window.width - POPOVER_EDGE - size.width)
        .max(POPOVER_EDGE);
    let below = trigger.y1 + GAP;
    let above = trigger.y0 - GAP - size.height;
    let y = if below + size.height <= window.height - POPOVER_EDGE {
        below
    } else if above >= POPOVER_EDGE {
        above
    } else {
        // Without room on either side, cover the trigger to keep the controls in view.
        (window.height - POPOVER_EDGE - size.height).max(POPOVER_EDGE)
    };
    (x, y)
}

/// A small round icon button, as sits at the end of an item row.
///
/// Its own hover background, so it reads as a target inside a row that is
/// itself a button.
pub fn icon_button(
    glyph: impl Fn() -> SidebarIcon + 'static + Copy,
    color: impl Fn() -> Color + 'static + Copy,
    on_click: impl Fn() + 'static,
) -> impl IntoView {
    Container::new(dynamic_sidebar_glyph(glyph, color))
        .on_event_stop(floem::event::listener::Click, move |_, _| on_click())
        .style(|s| {
            clickable(s)
                .size(26.0, 26.0)
                .items_center()
                .justify_center()
                .border_radius(13.0)
                .hover(|s| s.background(theme::badge_bg()))
        })
}

/// How far a disabled form button fades.
pub(crate) const DISABLED_ALPHA: f32 = 0.45;

/// A form's button, filled when `prominent`: Cancel, Submit, Merge. A
/// click presses it, and so do Enter and Space once it has the keyboard;
/// while `enabled` says no it is faded and nothing presses it.
///
/// The fade is in the colours, not `opacity`: vger fades each paint on
/// its own rather than the button as one layer, so a filled button's
/// white label would grey over its faded fill.
pub(crate) fn action_button(
    label: impl Fn() -> String + 'static,
    debug: impl Into<String>,
    prominent: bool,
    enabled: impl Fn() -> bool + 'static,
    action: impl Fn() + 'static,
) -> impl View {
    action_button_inner(
        None::<fn() -> SidebarIcon>,
        label,
        debug,
        prominent,
        enabled,
        action,
    )
}

/// An `action_button` whose leading glyph can change with its label.
pub(crate) fn action_button_with_icon(
    icon: impl Fn() -> SidebarIcon + 'static,
    label: impl Fn() -> String + 'static,
    debug: impl Into<String>,
    prominent: bool,
    enabled: impl Fn() -> bool + 'static,
    action: impl Fn() + 'static,
) -> impl View {
    action_button_inner(Some(icon), label, debug, prominent, enabled, action)
}

fn action_button_inner(
    icon: Option<impl Fn() -> SidebarIcon + 'static>,
    label: impl Fn() -> String + 'static,
    debug: impl Into<String>,
    prominent: bool,
    enabled: impl Fn() -> bool + 'static,
    action: impl Fn() + 'static,
) -> impl View {
    let enabled: std::rc::Rc<dyn Fn() -> bool> = std::rc::Rc::new(enabled);
    let event_enabled = enabled.clone();
    let style_enabled = enabled.clone();
    let label_enabled = enabled.clone();
    let action: std::rc::Rc<dyn Fn()> = std::rc::Rc::new(action);
    let click = action.clone();
    let text = Label::derived(label).style(move |s| {
        let color = if prominent {
            theme::canvas()
        } else {
            theme::fg_muted()
        };
        s.font_size(theme::TEXT_BADGE)
            .font_weight(theme::weight_emphasis())
            .color(if label_enabled() || prominent {
                color
            } else {
                color.with_alpha(DISABLED_ALPHA)
            })
            .selectable(false)
            .pointer_events_none()
    });
    let content = match icon {
        Some(icon) => {
            let source_enabled = enabled.clone();
            let color_enabled = enabled.clone();
            let glyph_color = move |available: bool| {
                let color = if prominent {
                    theme::canvas()
                } else {
                    theme::fg_muted()
                };
                if available || prominent {
                    color
                } else {
                    color.with_alpha(DISABLED_ALPHA)
                }
            };
            Stack::horizontal((
                icon_in(
                    move || icons::sidebar_icon(icon(), glyph_color(source_enabled())),
                    move || glyph_color(color_enabled()),
                )
                .style(|s| {
                    s.size(13.0, 13.0)
                        .margin_right(5.0)
                        .flex_shrink(0.0_f32)
                        .pointer_events_none()
                }),
                text,
            ))
            .style(|s| s.items_center().pointer_events_none())
            .into_any()
        }
        None => text.into_any(),
    };
    Container::new(content)
        // floem sends a Click as well when Enter or Space comes up on a
        // button with the keyboard, and as the key repeats: the key going
        // down is the press, heard once.
        .on_event_stop(el::Click, move |cx, _| {
            let by_keyboard = cx.triggered_by.is_some_and(|e| e.is_keyboard_trigger());
            if event_enabled() && !by_keyboard {
                click();
            }
        })
        .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
            let pressed = matches!(key.code, Code::Enter | Code::NumpadEnter | Code::Space)
                && key.modifiers.is_empty()
                && !key.repeat;
            if pressed && enabled() {
                action();
                EventPropagation::Stop
            } else {
                EventPropagation::Continue
            }
        })
        .style(move |s| {
            let available = style_enabled();
            // A filled button fades its fill to grey; an outlined one, its
            // label. Its white label stays white on the grey.
            let fill = if !prominent {
                theme::canvas()
            } else if available {
                theme::fg()
            } else {
                theme::fg().with_alpha(DISABLED_ALPHA)
            };
            clickable(s)
                .height(30.0)
                .padding_horiz(11.0)
                .items_center()
                .justify_center()
                .flex_shrink(0.0_f32)
                .background(fill)
                .border(1.0)
                .border_color(if prominent { fill } else { theme::border() })
                .border_radius(theme::RADIUS)
                .keyboard_navigable()
                .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
                .set_disabled(!available)
                .apply_if(!available, |s| s.cursor(floem::style::CursorStyle::Default))
                .apply_if(available, |s| {
                    s.hover(move |s| {
                        s.background(if prominent {
                            theme::action_hover()
                        } else {
                            theme::canvas_hover()
                        })
                    })
                })
        })
        .debug_name(debug)
        .into_view()
}

/// A glyph as a button, as closes a popover. Pressed as `action_button`
/// is, and as faded while `enabled` says no.
pub(crate) fn icon_action(
    icon: SidebarIcon,
    debug: impl Into<String>,
    enabled: impl Fn() -> bool + 'static,
    action: impl Fn() + 'static,
) -> impl View {
    let enabled: std::rc::Rc<dyn Fn() -> bool> = std::rc::Rc::new(enabled);
    let event_enabled = enabled.clone();
    let style_enabled = enabled.clone();
    let action: std::rc::Rc<dyn Fn()> = std::rc::Rc::new(action);
    let click = action.clone();
    Container::new(
        sidebar_glyph(icon, theme::fg_muted).style(|s| s.size(14.0, 14.0).pointer_events_none()),
    )
    // floem sends a Click as well when Enter or Space comes up on a
    // button with the keyboard, and as the key repeats: the key going
    // down is the press, heard once.
    .on_event_stop(el::Click, move |cx, _| {
        let by_keyboard = cx.triggered_by.is_some_and(|e| e.is_keyboard_trigger());
        if event_enabled() && !by_keyboard {
            click();
        }
    })
    .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
        let pressed = matches!(key.code, Code::Enter | Code::NumpadEnter | Code::Space)
            && key.modifiers.is_empty()
            && !key.repeat;
        if pressed && enabled() {
            action();
            EventPropagation::Stop
        } else {
            EventPropagation::Continue
        }
    })
    .style(move |s| {
        let available = style_enabled();
        clickable(s)
            .size(28.0, 28.0)
            .items_center()
            .justify_center()
            .border_radius(theme::RADIUS)
            .keyboard_navigable()
            .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
            .set_disabled(!available)
            .apply_if(!available, |s| {
                s.opacity(0.45_f32)
                    .cursor(floem::style::CursorStyle::Default)
            })
            .apply_if(available, |s| {
                s.hover(|s| s.background(theme::canvas_hover()))
            })
    })
    .debug_name(debug)
    .into_view()
}

/// Why a form's last try failed: a warning glyph and the message, in
/// the closed colour. Nothing without a message.
pub(crate) fn error_line(message: Option<String>, debug: &'static str) -> floem::AnyView {
    // Hidden, not just empty, so a column's gap skips the line it isn't.
    let Some(message) = message else {
        return Empty::new().style(|s| s.hide()).into_any();
    };
    Stack::horizontal((
        sidebar_glyph(SidebarIcon::Warning, theme::closed)
            .style(|s| s.size(14.0, 14.0).margin_right(7.0).flex_shrink(0.0_f32)),
        Label::new(message).debug_name(debug).style(|s| {
            s.min_width(0.0)
                .flex_grow(1.0_f32)
                .flex_basis(0.0)
                .text_wrap()
                .font_size(theme::TEXT_META)
                .color(theme::closed())
        }),
    ))
    .style(|s| s.width_full().items_start())
    .into_any()
}

/// How round a face of `size` is: a circle, or for an app's face the
/// rounded square GitHub draws a bot with.
pub fn avatar_radius(size: f64, is_app_avatar: bool) -> f64 {
    if is_app_avatar {
        size * theme::APP_AVATAR_CORNER
    } else {
        size / 2.0
    }
}

/// An avatar view that starts as a tinted circular initial (keeping fixed
/// dimensions so a row never reflows) and adopts the forge-reported shape
/// once the image loads.
pub fn avatar(
    state: AppState,
    url: impl Fn() -> String + 'static,
    size: f64,
    seed: String,
) -> impl IntoView {
    avatar_for_repo(state, url, size, seed, None)
}

/// Arc-wrapped avatar PNG bytes with O(1) pointer-identity fast path in
/// `PartialEq`, so unchanged avatars in memoized views don't memcmp kilobytes
/// of PNG data whenever an unrelated avatar arrives.
#[derive(Clone, Debug)]
pub(crate) struct AvatarBytes(pub Arc<[u8]>);

impl PartialEq for AvatarBytes {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || *self.0 == *other.0
    }
}

struct DecodedAvatar {
    brush: ImageBrush,
    hash: [u8; 8],
}

const AVATAR_DECODE_CACHE_LIMIT: usize = 512;

type AvatarPtrEntry = (Weak<[u8]>, Arc<DecodedAvatar>);
type AvatarContentKey = (u64, u64, usize);

thread_local! {
    static AVATAR_PTR_CACHE: RefCell<HashMap<usize, AvatarPtrEntry>> =
        RefCell::new(HashMap::new());
    static AVATAR_CONTENT_CACHE: RefCell<HashMap<AvatarContentKey, Arc<DecodedAvatar>>> =
        RefCell::new(HashMap::new());
}

fn avatar_content_key(bytes: &[u8]) -> AvatarContentKey {
    let mut h1 = DefaultHasher::new();
    bytes.hash(&mut h1);
    let mut h2 = DefaultHasher::new();
    0x9e37_79b9_7f4a_7c15_u64.hash(&mut h2);
    bytes.len().hash(&mut h2);
    for chunk in bytes.chunks(16) {
        chunk.hash(&mut h2);
    }
    (h1.finish(), h2.finish(), bytes.len())
}

fn decode_cached_avatar(bytes: &Arc<[u8]>) -> Arc<DecodedAvatar> {
    let ptr = Arc::as_ptr(bytes) as *const u8 as usize;
    if let Some(hit) = AVATAR_PTR_CACHE.with(|cache| {
        cache.borrow().get(&ptr).and_then(|(weak, decoded)| {
            weak.upgrade()
                .is_some_and(|w| Arc::ptr_eq(&w, bytes))
                .then(|| Arc::clone(decoded))
        })
    }) {
        return hit;
    }

    let content_key = avatar_content_key(bytes);
    let decoded = AVATAR_CONTENT_CACHE.with(|cache| {
        if let Some(hit) = cache.borrow().get(&content_key) {
            return Arc::clone(hit);
        }
        let image = image::load_from_memory(bytes).ok();
        let width = image.as_ref().map_or(0, |img| img.width());
        let height = image.as_ref().map_or(0, |img| img.height());
        let rgba = image.map_or_else(Vec::new, |img| img.into_rgba8().into_vec());
        let mut h = DefaultHasher::new();
        b"perch-avatar-img".hash(&mut h);
        content_key.hash(&mut h);
        let brush = ImageBrush::new(ImageData {
            data: Blob::new(Arc::new(rgba)),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::Alpha,
            width,
            height,
        })
        .with_quality(ImageQuality::High);
        let decoded = Arc::new(DecodedAvatar {
            brush,
            hash: h.finish().to_be_bytes(),
        });
        let mut map = cache.borrow_mut();
        if map.len() >= AVATAR_DECODE_CACHE_LIMIT {
            map.clear();
        }
        map.insert(content_key, Arc::clone(&decoded));
        decoded
    });

    AVATAR_PTR_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if map.len() >= AVATAR_DECODE_CACHE_LIMIT {
            map.retain(|_, (weak, _)| weak.strong_count() > 0);
            if map.len() >= AVATAR_DECODE_CACHE_LIMIT {
                map.clear();
            }
        }
        map.insert(ptr, (Arc::downgrade(bytes), Arc::clone(&decoded)));
    });
    decoded
}

struct CachedAvatarImg {
    id: ViewId,
    decoded: Arc<DecodedAvatar>,
}

impl CachedAvatarImg {
    fn new(bytes: &Arc<[u8]>) -> Self {
        Self {
            id: ViewId::new(),
            decoded: decode_cached_avatar(bytes),
        }
    }
}

impl View for CachedAvatarImg {
    fn id(&self) -> ViewId {
        self.id
    }

    fn debug_name(&self) -> Cow<'static, str> {
        "Img".into()
    }

    fn paint(&mut self, cx: &mut floem::context::PaintCx) {
        let content_rect = self.id.get_content_rect_local();
        cx.draw_img(
            floem_renderer::Img {
                img: self.decoded.brush.clone(),
                hash: &self.decoded.hash,
            },
            content_rect,
        );
    }
}

pub(crate) fn avatar_memo(
    state: AppState,
    url: impl Fn() -> String + 'static,
    size: f64,
    repo: Option<String>,
) -> floem::reactive::Memo<(f64, Option<AvatarBytes>)> {
    // Every face reads the one map of avatars, and a dyn_container rebuilds
    // on every write to what it reads. Keyed on the map itself, each face
    // arriving rebuilt every face on screen, decoding its picture again: at
    // launch, with a full inbox, that held the main thread for seconds. The
    // memo lets a face through only when its own picture changes.
    floem::reactive::Memo::new(move |_| {
        let url = url();
        let entry = match &repo {
            Some(repo) => state.avatar_for_repo(Some(repo), &url),
            None => state.avatar_for(&url),
        };
        let is_app = entry.as_ref().is_some_and(|entry| entry.is_app_avatar);
        (
            avatar_radius(size, is_app),
            entry.map(|entry| AvatarBytes(entry.bytes)),
        )
    })
}

pub(crate) fn avatar_from_memo(
    face: floem::reactive::Memo<(f64, Option<AvatarBytes>)>,
    size: f64,
    seed: String,
) -> impl IntoView {
    dyn_container(
        move || face.get(),
        move |(radius, bytes)| match bytes {
            // The picture comes cut to its shape (`backend::avatar`) and is
            // drawn as it is, filling its square. A clip would round it with
            // a hard edge, and not at all half under the top of a list.
            Some(bytes) => CachedAvatarImg::new(&bytes.0)
                .style(move |s| s.size(size, size))
                .into_any(),
            None => {
                let initial = seed
                    .chars()
                    .next()
                    .map(|c| c.to_uppercase().to_string())
                    .unwrap_or_else(|| "?".into());
                let seed = seed.clone();
                Container::new(Label::new(initial).style(move |s| {
                    s.font_size((size * 0.44) as f32)
                        .font_weight(theme::weight_strong())
                        .color(theme::fg_muted())
                }))
                .style(move |s| {
                    s.size(size, size)
                        .border_radius(radius)
                        .background(theme::tint_for(&seed))
                        .items_center()
                        .justify_center()
                })
                .into_any()
            }
        },
    )
    .style(move |s| s.size(size, size))
}

pub fn avatar_for_repo(
    state: AppState,
    url: impl Fn() -> String + 'static,
    size: f64,
    seed: String,
    repo: Option<String>,
) -> impl IntoView {
    let face = avatar_memo(state, url, size, repo);
    avatar_from_memo(face, size, seed)
}

/// A centred message for empty and error states.
pub fn centered_message(
    glyph: SidebarIcon,
    title: impl Fn() -> String + 'static,
    body: impl Fn() -> String + 'static,
) -> impl IntoView {
    centered_message_with(glyph, title, body, Empty::new())
}

/// `centered_message` with something under the words, such as a button.
pub fn centered_message_with(
    glyph: SidebarIcon,
    title: impl Fn() -> String + 'static,
    body: impl Fn() -> String + 'static,
    under: impl IntoView + 'static,
) -> impl IntoView {
    Container::new(
        Stack::vertical((
            Container::new(sidebar_glyph(glyph, theme::fg_subtle)).style(|s| {
                s.size(48.0, 48.0)
                    .border_radius(24.0)
                    .background(theme::canvas_subtle())
                    .items_center()
                    .justify_center()
                    .margin_bottom(14.0)
            }),
            Label::derived(title).style(|s| {
                s.font_size(theme::TEXT_TITLE)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::fg())
                    .margin_bottom(6.0)
            }),
            Label::derived(body).style(|s| {
                s.font_size(theme::TEXT_BODY)
                    .color(theme::fg_muted())
                    .max_width(420.0)
            }),
            under,
        ))
        .style(|s| s.items_center()),
    )
    .style(|s| s.size_full().items_center().justify_center().padding(40.0))
}

/// A badge's box: `CHIP_HEIGHT` tall, fully round, filled with `fill`
/// and ruled round with `rule` when there is one. A rule is drawn inside
/// the box, so a ruled badge is as tall as a filled one.
pub fn badge_box(s: Style, fill: Color, rule: Option<Color>) -> Style {
    let s = s
        .height(theme::CHIP_HEIGHT)
        .padding_horiz(theme::CHIP_PADDING)
        .items_center()
        .justify_center()
        .background(fill)
        .border_radius(theme::CHIP_HEIGHT / 2.0)
        .flex_shrink(0.0_f32);
    match rule {
        Some(rule) => s.border(1.0).border_color(rule),
        None => s,
    }
}

/// A badge's text. floem centres a label on its capitals, so the box
/// centres it.
pub fn badge_text(s: Style, ink: Color) -> Style {
    s.font_size(theme::TEXT_BADGE)
        .font_weight(theme::weight_emphasis())
        .color(ink)
        .selectable(false)
}

/// A badge of text that goes nowhere: Author, Outdated, Local.
pub fn badge(
    text: impl Fn() -> String + 'static,
    ink: impl Ink,
    fill: impl Ink,
    rule: Option<fn() -> Color>,
) -> Container {
    Container::new(Label::derived(text).style(move |s| badge_text(s, ink())))
        .style(move |s| badge_box(s, fill(), rule.map(|rule| rule())).selectable(false))
}

/// A pill over the top of a list or a pane, saying GitHub has something
/// newer than what is on screen, with Refresh to show it. The whole pill
/// is the button; Refresh lights up while the pointer is anywhere on it.
/// It floats, so nothing moves until the reader asks; the parent is its
/// positioning box.
pub fn news_pill(
    label: impl Fn() -> String + 'static,
    shown: impl Fn() -> bool + 'static,
    on_refresh: impl Fn() + 'static,
) -> impl IntoView {
    use floem::event::listener as el;
    let hovered = RwSignal::new(false);
    Container::new(
        Stack::horizontal((
            Label::derived(label).style(|s| s.font_size(theme::TEXT_META).color(theme::news_fg())),
            Label::new("Refresh")
                .debug_name("news refresh")
                .style(move |s| {
                    s.height(22.0)
                        .items_center()
                        .padding_horiz(9.0)
                        .font_size(theme::TEXT_META)
                        .font_weight(theme::weight_emphasis())
                        .color(theme::news_fg())
                        .background(if hovered.get() {
                            theme::news_button_hover()
                        } else {
                            theme::canvas()
                        })
                        .border_radius(11.0)
                }),
        ))
        .debug_name("news pill oval")
        .on_event_stop(el::Click, move |_, _| {
            // The pill hides under the pointer, so no leave comes.
            hovered.set(false);
            on_refresh()
        })
        .on_event_cont(el::PointerEnter, move |_, _| hovered.set(true))
        .on_event_cont(el::PointerLeave, move |_, _| hovered.set(false))
        .style(|s| {
            clickable(s)
                .items_center()
                .gap(10.0)
                .height(30.0)
                .padding_left(13.0)
                .padding_right(4.0)
                .background(theme::news_bg())
                .border(1.0)
                .border_color(theme::news_border())
                .border_radius(15.0)
                .box_shadow_blur(18.0)
                .box_shadow_v_offset(5.0)
                .box_shadow_color(theme::shadow())
                .pointer_events_auto()
        }),
    )
    .debug_name("news pill")
    .style(move |s| {
        s.position(floem::style::Position::Absolute)
            .inset_top(10.0)
            .inset_left(0.0)
            .inset_right(0.0)
            .justify_center()
            .pointer_events_none()
            .z_index(50)
            .apply_if(!shown(), |s| s.hide())
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        is_browser_url, popover_position, profile_url, spawn_detached, Name, Rect, Size,
        POPOVER_EDGE,
    };

    #[test]
    fn the_popover_hangs_under_the_button_from_its_right_edge() {
        let window = Size::new(1000.0, 800.0);
        let size = Size::new(400.0, 240.0);
        let button = Rect::new(700.0, 100.0, 820.0, 130.0);
        assert_eq!(popover_position(button, size, window), (420.0, 134.0));
        let near_left = Rect::new(20.0, 100.0, 140.0, 130.0);
        assert_eq!(
            popover_position(near_left, size, window).0,
            POPOVER_EDGE,
            "kept in the window"
        );
        let low = Rect::new(700.0, 700.0, 820.0, 730.0);
        assert_eq!(
            popover_position(low, size, window),
            (420.0, 456.0),
            "above without room below"
        );
        let middle = Rect::new(700.0, 370.0, 820.0, 400.0);
        let grown = Size::new(400.0, 420.0);
        assert_eq!(
            popover_position(middle, grown, window).1 + grown.height,
            window.height - POPOVER_EDGE
        );
    }

    /// A program handed off and forgotten is still reaped when it exits,
    /// not left in the process table as a zombie.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_detached_child_is_reaped_when_it_exits() {
        let pid = spawn_detached(&mut std::process::Command::new("true")).unwrap();
        let stat = format!("/proc/{pid}/stat");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            // Gone from /proc once reaped; a zombie stays there in state Z.
            let Ok(line) = std::fs::read_to_string(&stat) else {
                return;
            };
            let state = line
                .rsplit(')')
                .next()
                .and_then(|rest| rest.split_whitespace().next());
            assert!(
                std::time::Instant::now() < deadline,
                "child {pid} was not reaped (state {state:?})"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn a_login_leads_to_its_page_on_github() {
        for (login, url) in [
            ("criccomini", "https://github.com/criccomini"),
            // An organisation's page is at the same path as a person's.
            ("slatedb", "https://github.com/slatedb"),
            // github.com finds a profile whatever the case; the login is
            // passed through as GitHub spelt it.
            ("CRICCOMINI", "https://github.com/CRICCOMINI"),
            ("a-b-c", "https://github.com/a-b-c"),
            // GitHub's stand-in for a deleted account is a login like any
            // other.
            ("ghost", "https://github.com/ghost"),
            // An enterprise-managed user's suffix, and an imported
            // mannequin's UUID, are plain path characters.
            ("mona-cat_octo", "https://github.com/mona-cat_octo"),
            (
                "ebd80758-eb43-4a34-86bb-a2b2a2196e69",
                "https://github.com/ebd80758-eb43-4a34-86bb-a2b2a2196e69",
            ),
        ] {
            assert_eq!(profile_url(login).as_deref(), Some(url), "{login}");
        }
        assert_eq!(
            Name::Login("rohan".into()).profile_url().as_deref(),
            Some("https://github.com/rohan")
        );
    }

    #[test]
    fn a_bot_leads_to_its_app_page() {
        for (login, url) in [
            ("dependabot[bot]", "https://github.com/apps/dependabot"),
            (
                "github-actions[bot]",
                "https://github.com/apps/github-actions",
            ),
            ("renovate[bot]", "https://github.com/apps/renovate"),
            (
                "copilot-pull-request-reviewer[bot]",
                "https://github.com/apps/copilot-pull-request-reviewer",
            ),
            (
                "Copilot",
                "https://github.com/apps/copilot-pull-request-reviewer",
            ),
        ] {
            assert_eq!(profile_url(login).as_deref(), Some(url), "{login}");
        }
        // The match is exact: `copilot` falls through to the profile path.
        assert_eq!(
            profile_url("copilot").as_deref(),
            Some("https://github.com/copilot")
        );
    }

    #[test]
    fn nobody_has_no_page() {
        // Not github.com's front page.
        assert_eq!(profile_url(""), None);
        assert_eq!(Name::Login(String::new()).profile_url(), None);
        assert_eq!(Name::Plain("You".into()).profile_url(), None);
        assert_eq!(Name::Plain("Sonnet".into()).profile_url(), None);
    }

    #[test]
    fn browser_links_accept_explicit_http_schemes_only() {
        for url in [
            "https://github.example.com/acme/widgets/pull/7",
            "https://checks.example.net/runs/42",
            "http://github.enterprise.test/acme/widgets/pull/7",
        ] {
            assert!(is_browser_url(url), "rejected {url}");
        }

        for url in [
            "//github.com/acme/widgets/pull/7",
            "file:///tmp/report.html",
            "javascript:alert(1)",
            "https:github.com/acme/widgets/pull/7",
            " HTTPS://github.com/acme/widgets/pull/7",
        ] {
            assert!(!is_browser_url(url), "accepted {url}");
        }
    }

    /// A face is drawn as the backend cut it, at its size, with nothing
    /// clipping it: under vger a clip drew faces square, and still would
    /// half under the top of a list.
    #[test]
    fn a_face_is_drawn_whole_with_no_clip() {
        use floem::headless::{HeadlessHarness, TestRoot};
        use image::{ImageFormat, Rgba, RgbaImage};

        let root = TestRoot::new();
        let app = crate::state::AppState::new();
        let mut png = Vec::new();
        RgbaImage::from_pixel(64, 64, Rgba([10, 20, 30, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        app.apply(crate::backend::Event::Avatar {
            account: None,
            repo: None,
            is_app_avatar: false,
            url: "face".into(),
            bytes: Arc::from(png),
        });
        let view = super::avatar(app, || "face".to_string(), 22.0, "chris".into());
        let mut harness = HeadlessHarness::new_with_size(root, view, 100.0, 100.0);
        harness.rebuild();
        harness.paint();

        fn all(id: floem::ViewId, out: &mut Vec<floem::ViewId>) {
            out.push(id);
            for child in id.children() {
                all(child, out);
            }
        }
        let mut views = Vec::new();
        all(harness.root_id(), &mut views);
        let picture = views
            .iter()
            .find(|id| id.debug_name().contains("Img"))
            .expect("the picture is drawn");
        let drawn = picture.get_visual_rect_no_clip();
        assert_eq!((drawn.width(), drawn.height()), (22.0, 22.0));
        assert!(
            !views.iter().any(|id| id.debug_name().contains("Clip")),
            "the face is clipped"
        );
    }

    #[test]
    fn private_avatars_with_one_url_are_scoped_to_the_displayed_repository() {
        let _root = floem::headless::TestRoot::new();
        let app = crate::state::AppState::new();
        for (repo, byte) in [("team/app", 1), ("other/app", 2)] {
            app.apply(crate::backend::Event::Avatar {
                account: None,
                repo: Some(repo.into()),
                is_app_avatar: false,
                url: "same".into(),
                bytes: Arc::from([byte]),
            });
        }
        assert_eq!(
            app.avatar_for_repo(Some("github.com/Team/App"), "same")
                .unwrap()
                .bytes
                .as_ref(),
            &[1]
        );
        assert_eq!(
            app.avatar_for_repo(Some("other/app"), "same")
                .unwrap()
                .bytes
                .as_ref(),
            &[2]
        );
        assert!(app.avatar_for_repo(None, "same").is_none());
    }

    /// A face is built again only when its own picture arrives. Rebuilt on
    /// every arrival, a launch with a few hundred rows decoded thousands of
    /// pictures on the main thread and showed the spinner (issue #6).
    #[test]
    fn a_face_is_rebuilt_only_for_its_own_picture() {
        use floem::headless::{HeadlessHarness, TestRoot};
        use floem::{IntoView, View};
        use image::{ImageFormat, Rgba, RgbaImage};

        fn png() -> Vec<u8> {
            let mut png = Vec::new();
            RgbaImage::from_pixel(8, 8, Rgba([10, 20, 30, 255]))
                .write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png)
                .unwrap();
            png
        }

        let root = TestRoot::new();
        let app = crate::state::AppState::new();
        let view = super::avatar(app, || "face".to_string(), 22.0, "chris".into()).into_view();
        let face = view.id();
        let shown = move || face.children()[0];
        let mut harness = HeadlessHarness::new_with_size(root, view, 100.0, 100.0);
        harness.rebuild();
        let initial = shown();
        assert!(
            !initial.debug_name().contains("Img"),
            "{}",
            initial.debug_name()
        );

        // Someone else's face changes nothing here.
        app.apply(crate::backend::Event::Avatar {
            account: None,
            repo: None,
            is_app_avatar: false,
            url: "someone-else".into(),
            bytes: Arc::from(png()),
        });
        harness.rebuild();
        assert_eq!(shown(), initial);

        // Its own swaps the initial for the picture.
        app.apply(crate::backend::Event::Avatar {
            account: None,
            repo: None,
            is_app_avatar: false,
            url: "face".into(),
            bytes: Arc::from(png()),
        });
        harness.rebuild();
        let picture = shown();
        assert!(
            picture.debug_name().contains("Img"),
            "{}",
            picture.debug_name()
        );

        // And the picture stays put while others keep arriving.
        for n in 0..3 {
            app.apply(crate::backend::Event::Avatar {
                account: None,
                repo: None,
                is_app_avatar: false,
                url: format!("other-{n}"),
                bytes: Arc::from(png()),
            });
            harness.rebuild();
            assert_eq!(shown(), picture);
        }
    }

    /// A box's wrapped lines are no wider than the box, so it never
    /// scrolls sideways: a line's width counts the space it wraps on, and
    /// a bar for a few points of it lay over the last line.
    #[test]
    fn a_box_of_wrapped_lines_does_not_scroll_sideways() {
        use floem::headless::{HeadlessHarness, TestRoot};
        use floem::views::Decorators;

        let root = TestRoot::new();
        let text = "Some benefits: It removes a dependency on the old loader, and it means \
                    we wouldn't need to ingest one file at a time when the index is rebuilt \
                    from scratch.\n\nOTOH it is slower to start, and the start is where \
                    people notice it most of all.";
        let editor = super::prose_editor(text, "", None)
            .style(|s| s.size_full().font_size(crate::theme::TEXT_BODY));
        let view = super::editor_box(editor, || (120.0, 120.0), true);
        let mut harness = HeadlessHarness::new_with_size(root, view, 300.0, 400.0);
        for _ in 0..3 {
            harness.rebuild();
            harness.paint();
        }

        fn find(id: floem::ViewId, name: &str) -> Option<floem::ViewId> {
            if id.debug_name() == name {
                return Some(id);
            }
            id.children()
                .into_iter()
                .find_map(|child| find(child, name))
        }
        let lines = find(harness.root_id(), "Editor View").expect("the lines are drawn");
        let scroll = lines.parent().expect("the lines scroll");
        let (wide, room) = (
            lines.get_layout_rect_local().width(),
            scroll.get_content_rect_local().width(),
        );
        assert!(room > 0.0 && wide <= room, "lines {wide} wide in {room}");
    }

    /// A key ends a drag. A trackpad's tap-drag and three-finger drag
    /// hold the button for a moment after the fingers lift, so Delete
    /// comes before the release, and the pointer's next move must not
    /// select from the caret the key left.
    #[test]
    fn a_key_pressed_during_a_drag_ends_the_drag() {
        use floem::headless::{HeadlessHarness, TestRoot};
        use floem::reactive::SignalWith;
        use floem::ui_events::keyboard::{Code, Key, KeyState, KeyboardEvent, Modifiers, NamedKey};
        use floem::ui_events::pointer::{
            PointerButton, PointerButtonEvent, PointerEvent, PointerId, PointerInfo, PointerState,
            PointerType,
        };
        use floem::views::Decorators;

        fn button(x: f64, y: f64, down: bool) -> floem::event::Event {
            let mut state = PointerState::default();
            state.position.x = x;
            state.position.y = y;
            state.count = 1;
            let event = PointerButtonEvent {
                state,
                button: Some(PointerButton::Primary),
                pointer: PointerInfo {
                    pointer_id: Some(PointerId::PRIMARY),
                    persistent_device_id: None,
                    pointer_type: PointerType::Mouse,
                },
            };
            floem::event::Event::Pointer(if down {
                PointerEvent::Down(event)
            } else {
                PointerEvent::Up(event)
            })
        }
        fn key(code: Code, key: Key) -> floem::event::Event {
            floem::event::Event::Key(KeyboardEvent {
                state: KeyState::Down,
                key,
                code,
                location: Default::default(),
                modifiers: Modifiers::empty(),
                repeat: false,
                is_composing: false,
            })
        }

        let root = TestRoot::new();
        let text = "one two three\nfour five six\nseven eight nine";
        let editor = super::prose_editor(text, "", None)
            .style(|s| s.size_full().font_size(crate::theme::TEXT_BODY));
        let ed = editor.editor().clone();
        let view = super::editor_box(editor, || (120.0, 120.0), true);
        let mut harness = HeadlessHarness::new_with_size(root, view, 300.0, 400.0);
        for _ in 0..3 {
            harness.rebuild();
            harness.paint();
        }
        let selection = || {
            let (anchor, head) = ed.cursor.with_untracked(|c| (c.start_offset(), c.offset()));
            (anchor.min(head), anchor.max(head))
        };
        let line_height = f64::from(ed.line_height(0));
        let pad = crate::theme::EDITOR_BOX_PADDING;
        let y = |line: f64| pad + (line + 0.5) * line_height;

        // A drag along the last line selects in it.
        harness.dispatch_event(button(pad + 10.0, y(2.0), true));
        harness.pointer_move(120.0, y(2.0));
        let (start, end) = selection();
        assert!(start < end, "the drag selected nothing: {start}..{end}");
        assert!(start >= text.find("seven").unwrap(), "{start}..{end}");

        // Backspace, the button still held as far as the system says.
        harness.dispatch_event(key(Code::Backspace, Key::Named(NamedKey::Backspace)));
        assert_eq!(selection(), (start, start));
        let left = ed.doc().text().to_string();
        assert_eq!(left.len(), text.len() - (end - start));

        // The pointer goes up the box and the caret stays where it is.
        harness.pointer_move(60.0, y(0.0));
        assert_eq!(selection(), (start, start), "the drag went on");
        harness.dispatch_event(button(60.0, y(0.0), false));
        assert_eq!(selection(), (start, start));

        // A typed letter ends a drag as Backspace does.
        harness.dispatch_event(button(pad + 10.0, y(1.0), true));
        harness.pointer_move(80.0, y(1.0));
        let (start, end) = selection();
        assert!(start < end, "the drag selected nothing: {start}..{end}");
        harness.dispatch_event(key(Code::KeyX, Key::Character("x".into())));
        assert_eq!(selection(), (start + 1, start + 1));
        harness.pointer_move(60.0, y(0.0));
        assert_eq!(selection(), (start + 1, start + 1), "the drag went on");
        harness.dispatch_event(button(60.0, y(0.0), false));

        // And the next press drags as ever.
        harness.dispatch_event(button(pad + 10.0, y(0.0), true));
        harness.pointer_move(80.0, y(0.0));
        let (start, end) = selection();
        assert!(start < end, "the next drag selected nothing");
        harness.dispatch_event(button(80.0, y(0.0), false));
    }

    /// Dragging upward to a visible line in a scrolled composer box (as when
    /// editing a multi-line agent review item, which opens scrolled to its
    /// end) must not scroll the text down out from under the pointer so that
    /// the next move or macOS's mouse-up move jumps onto the line above.
    #[test]
    fn dragging_up_in_a_scrolled_box_keeps_the_line_under_the_pointer() {
        use floem::headless::{HeadlessHarness, TestRoot};
        use floem::reactive::{SignalUpdate, SignalWith};
        use floem::ui_events::pointer::{
            PointerButton, PointerButtonEvent, PointerEvent, PointerId, PointerInfo, PointerState,
            PointerType,
        };
        use floem::views::editor::core::cursor::{Cursor, CursorAffinity, CursorMode};
        use floem::views::editor::core::selection::Selection;
        use floem::views::Decorators;

        fn button(x: f64, y: f64, down: bool) -> floem::event::Event {
            let mut state = PointerState::default();
            state.position.x = x;
            state.position.y = y;
            state.count = 1;
            let event = PointerButtonEvent {
                state,
                button: Some(PointerButton::Primary),
                pointer: PointerInfo {
                    pointer_id: Some(PointerId::PRIMARY),
                    persistent_device_id: None,
                    pointer_type: PointerType::Mouse,
                },
            };
            floem::event::Event::Pointer(if down {
                PointerEvent::Down(event)
            } else {
                PointerEvent::Up(event)
            })
        }

        let root = TestRoot::new();
        let text = (0..10)
            .map(|i| format!("line {i} some text here to select"))
            .collect::<Vec<_>>()
            .join("\n");
        let editor = super::prose_editor(text, "", Some(1))
            .style(|s| s.size_full().font_size(crate::theme::TEXT_BODY));
        let ed = editor.editor().clone();
        // Match composer_view: caret starts at the end so the box opens scrolled down.
        let end = ed.doc().text().len();
        ed.cursor.set(Cursor::new(
            CursorMode::Insert(Selection::caret(end, CursorAffinity::Backward)),
            None,
            None,
        ));
        let h = crate::theme::COMPOSER_HEIGHT;
        let view = super::editor_box(
            editor,
            move || (h, crate::theme::COMPOSER_GROWN_HEIGHT),
            true,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 500.0, 400.0);
        for _ in 0..3 {
            harness.rebuild();
            harness.paint();
        }

        let initial_y0 = ed.viewport.with_untracked(|v| v.y0);
        assert!(initial_y0 > 0.0, "the box opens scrolled down");
        let lh = f64::from(ed.line_height(0));
        let pad = crate::theme::EDITOR_BOX_PADDING + 1.0;
        let head_line = || ed.line_of_offset(ed.cursor.with_untracked(|c| c.offset()));

        // Drag from the bottom upward onto line 1 (the first fully visible line).
        let target_y = pad + 0.5 * lh;
        harness.dispatch_event(button(pad + 120.0, pad + 4.5 * lh, true));
        harness.rebuild();
        harness.paint();

        harness.pointer_move(pad + 80.0, target_y);
        harness.rebuild();
        harness.paint();
        assert_eq!(head_line(), 1);
        assert_eq!(
            ed.viewport.with_untracked(|v| v.y0),
            initial_y0,
            "dragging onto a visible line must not scroll the box"
        );

        // A subsequent move at the same screen coordinate (as winit-appkit
        // emits on mouseUp:) must stay on line 1 instead of jumping to line 0.
        harness.pointer_move(pad + 80.0, target_y);
        harness.dispatch_event(button(pad + 80.0, target_y, false));
        harness.rebuild();
        harness.paint();
        assert_eq!(head_line(), 1, "release must not jump to the line above");
    }

    #[test]
    fn avatar_radius_uses_explicit_flag_not_url_sniffing() {
        let _root = floem::headless::TestRoot::new();
        assert_eq!(
            super::avatar_radius(22.0, true),
            22.0 * crate::theme::APP_AVATAR_CORNER
        );
        assert_eq!(super::avatar_radius(22.0, false), 11.0);

        let app = crate::state::AppState::new();
        // A non-GitHub URL flagged as an app avatar preserves the app flag in cache.
        app.apply(crate::backend::Event::Avatar {
            account: None,
            repo: None,
            is_app_avatar: true,
            url: "https://gitlab.example/uploads/bot.png".into(),
            bytes: Arc::from([1u8, 2, 3]),
        });
        assert!(
            app.avatar_for("https://gitlab.example/uploads/bot.png")
                .unwrap()
                .is_app_avatar
        );

        // A URL containing GitHub's /in/ path is NOT flagged when is_app_avatar is false.
        app.apply(crate::backend::Event::Avatar {
            account: None,
            repo: None,
            is_app_avatar: false,
            url: "https://avatars.githubusercontent.com/in/15368?v=4".into(),
            bytes: Arc::from([4u8, 5, 6]),
        });
        assert!(
            !app.avatar_for("https://avatars.githubusercontent.com/in/15368?v=4")
                .unwrap()
                .is_app_avatar
        );
    }

    #[test]
    fn prose_editor_right_click_menu_cuts_copies_pastes_and_selects_all() {
        use floem::headless::{HeadlessHarness, TestRoot};
        use floem::reactive::{SignalUpdate, SignalWith};
        use floem::views::editor::core::cursor::{Cursor, CursorAffinity, CursorMode};
        use floem::views::editor::core::selection::Selection;
        use floem::views::Decorators;

        fn menu_rows(h: &HeadlessHarness) -> Vec<String> {
            fn collect(id: floem::ViewId, out: &mut Vec<String>) {
                if let Some((_, label)) = id.debug_name().split_once("menu-row:") {
                    let label = label.rsplit_once(" - ").map_or(label, |(name, _)| name);
                    out.push(label.to_string());
                }
                for child in id.children() {
                    collect(child, out);
                }
            }
            let mut out = Vec::new();
            collect(h.root_id(), &mut out);
            out
        }

        fn settle(h: &mut HeadlessHarness) {
            for _ in 0..3 {
                h.rebuild();
                h.paint();
            }
        }

        fn pick(h: &mut HeadlessHarness, label: &str) {
            fn find_row(id: floem::ViewId, want: &str) -> Option<floem::ViewId> {
                if let Some((_, name)) = id.debug_name().split_once("menu-row:") {
                    let name = name.rsplit_once(" - ").map_or(name, |(n, _)| n);
                    if name == want {
                        return Some(id);
                    }
                }
                id.children()
                    .into_iter()
                    .find_map(|child| find_row(child, want))
            }
            let row = find_row(h.root_id(), label)
                .unwrap_or_else(|| panic!("no {label:?} in menu: {:?}", menu_rows(h)));
            let c = row.get_visual_rect_no_clip().center();
            h.click(c.x, c.y);
            settle(h);
        }

        let root = TestRoot::new();
        let editor = super::prose_editor("hello world", "", None)
            .style(|s| s.size_full().font_size(crate::theme::TEXT_BODY));
        let ed = editor.editor().clone();
        let view = super::editor_box(editor, || (120.0, 120.0), true);
        let mut h = HeadlessHarness::new_with_size(root, view, 300.0, 200.0);
        settle(&mut h);
        super::copied();
        super::set_test_clipboard(None);

        let pad = crate::theme::EDITOR_BOX_PADDING;
        let at = floem::kurbo::Point::new(pad + 12.0, pad + 10.0);

        // Right-clicking with no selection offers Cut/Copy/Paste/Select All,
        // with Cut and Copy disabled.
        h.secondary_pointer_down(at.x, at.y);
        settle(&mut h);
        assert_eq!(menu_rows(&h), vec!["Cut", "Copy", "Paste", "Select All"]);
        // Clicking disabled Copy leaves the menu up and copies nothing.
        pick(&mut h, "Copy");
        assert!(crate::ui::menu::is_open());
        assert_eq!(super::copied(), Vec::<String>::new());

        // Select All selects the entire buffer.
        pick(&mut h, "Select All");
        assert!(!crate::ui::menu::is_open());
        assert_eq!(
            super::selected_editor_text(&ed).as_deref(),
            Some("hello world")
        );

        // Copy copies the selection without altering the text.
        h.secondary_pointer_down(at.x, at.y);
        settle(&mut h);
        pick(&mut h, "Copy");
        assert_eq!(super::copied(), vec!["hello world".to_string()]);
        assert_eq!(ed.doc().text().to_string(), "hello world");

        // Cut copies the selected range and deletes it.
        ed.cursor.set(Cursor::new(
            CursorMode::Insert(Selection::region(6, 11, CursorAffinity::Backward)),
            None,
            None,
        ));
        h.secondary_pointer_down(at.x, at.y);
        settle(&mut h);
        pick(&mut h, "Cut");
        assert_eq!(super::copied(), vec!["world".to_string()]);
        assert_eq!(ed.doc().text().to_string(), "hello ");

        // Paste inserts clipboard text at the caret (moving caret to the end first).
        ed.cursor.set(Cursor::new(
            CursorMode::Insert(Selection::caret(6, CursorAffinity::Backward)),
            None,
            None,
        ));
        super::set_test_clipboard(Some("perch".into()));
        // Right-clicking to the right of the text keeps the caret at the end of the line.
        h.secondary_pointer_down(pad + 150.0, pad + 10.0);
        settle(&mut h);
        pick(&mut h, "Paste");
        assert_eq!(ed.doc().text().to_string(), "hello perch");
        super::set_test_clipboard(None);

        // While read-only, Cut and Paste are omitted.
        ed.read_only.set(true);
        h.secondary_pointer_down(at.x, at.y);
        settle(&mut h);
        assert_eq!(menu_rows(&h), vec!["Copy", "Select All"]);
        crate::ui::menu::close();
        settle(&mut h);
        assert!(ed
            .cursor
            .with_untracked(|c| c.offset() <= ed.doc().text().len()));
    }
}
