//! Wrapped rich text whose links can be followed, one click at a time,
//! whose struck spans are ruled through, and whose words can be dragged
//! over and copied.
//!
//! The text comes from an agent or from GitHub, so a link's words say
//! nothing reliable about where it goes. Nothing happens on hover but an
//! underline and a tooltip with the whole destination, and a click opens
//! a pull request or an issue on GitHub in Perch, another address in the
//! browser, HTTP(S) only, or a place in the worktree in Files. A
//! right-click offers a text menu: Open Link and Copy Link when over a
//! link (copying the address the text wrote, even for one a click follows
//! in Perch), Copy while text in the passage is selected, Quote Reply
//! inside a quotable card, and Select All. floem's rich text view keeps
//! its layout to itself, so this wraps one and lays the same text out
//! again for hit-testing, at the width the wrapped view was given.
//!
//! floem's text attributes have no strikethrough either, and the rich
//! text view draws only glyphs. So the same second layout says where a
//! struck range's glyphs sit, and a rule is drawn through them where the
//! font puts its strikeout, in the glyphs' colour. The rule goes down
//! before the child's glyphs, since floem reaches no `post_paint`
//! through a boxed view, and a rule under glyphs of its own colour reads
//! the same as one over them.
//!
//! Nor does the rich text view select, where a label does. So the second
//! layout also says which glyph the primary button went down on and
//! which the pointer has been dragged to, and a selection runs between
//! them while the button is held, then stays until a click or the focus
//! leaving clears it, for Cmd-C to copy. A double click takes the word
//! under the pointer and a triple the whole run; a drag on from a word
//! grows by words, and from a whole run by whole runs, into the rest of
//! a passage too. The selection is painted from the shadow, under the
//! glyphs as a browser paints one. In a quotable card, finishing a
//! selection puts a Quote Reply button just above it.
//!
//! The views of one [`passage`], a comment's body, select together as a
//! browser's paragraphs do: a drag that leaves the view it began in for
//! another takes the rest of its own text, all of each view between, and
//! the other's up to the pointer. Copy and Cmd-C use the passage's
//! Markdown when available. Quote Reply takes the visible words. The
//! view the drag began in keeps the focus and owns the selection. Each
//! view paints what the focused view has taken of it.
//!
//! Cmd-F on Conversation looks through the linked text shown on the page,
//! which is its prose, and each view tints what was found in it, under
//! the selection, as the code's editor tints its matches.
//!
//! A [`linked_line`] is the same view kept to one line, as a label with
//! an ellipsis is: what does not fit is cut short with "...". The shadow
//! is then the line as it is drawn, cut, and a byte of it past the cut,
//! the ellipsis, stands for the rest of the text, so a selection that
//! runs into the ellipsis copies the whole rest of the line.
//!
//! A formula in the text is an [`Inline`]: an inline box in the
//! attributes holds its place in the line, and this view draws it there
//! from the shadow layout, before the glyphs as the rules are. It has no
//! bytes of the text, so a selection takes it when it takes the place
//! the box sits at, and a copy puts it back as `$TeX$`.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::{Rc, Weak};

use floem::action::{add_overlay, exec_after, remove_overlay, TimerToken};
use floem::context::{EventCx, PaintCx, UpdateCx};
use floem::event::{listener as el, Event, EventPropagation, FocusEvent, Phase};
use floem::kurbo::{Point, Rect};
use floem::peniko::Color;
use floem::reactive::{Effect, RwSignal, Scope, SignalGet, SignalTrack, SignalUpdate};
use floem::style::{CursorStyle, NoWrapOverflow, Selectable, TextOverflow};
use floem::text::{
    Attrs, AttrsList, Cursor, OverflowWrap, Selection, TextLayout, TextSelection, TextWrapMode,
};
use floem::ui_events::keyboard::{Code, KeyState, KeyboardEvent};
use floem::ui_events::pointer::{PointerButton, PointerButtonEvent, PointerEvent, PointerId};
use floem::views::{rich_text, Decorators, Label, Stack};
use floem::{IntoView, Renderer, View, ViewId};

use crate::icons::SidebarIcon;
use crate::review::cards::{tip_body, within_window};
use crate::review::math::Formula;
use crate::state::AppState;
use crate::theme;
use crate::ui::link_preview::{self, Preview};
use crate::ui::menu::{self, open_at, Menu, Shortcut};
use crate::ui::widgets::{copy_to_clipboard, follow_link, on_press, sidebar_glyph};
use crate::ui::{OpenIn, OS_MOD};

/// How long the pointer rests on a link before its destination or preview
/// card shows.
const TIP_DELAY: std::time::Duration = link_preview::REST;

/// Timer message sent to [`LinkedText::update`].
enum TipTimer {
    Prefetch(TimerToken),
    Open(TimerToken),
}

/// How far the pointer moves with the button down before that is a drag
/// and not a click, in logical pixels.
const DRAG_SLOP: f64 = 2.0;

struct Link {
    range: Range<usize>,
    target: Target,
}

/// High bit marking an `InlineBox` id as a citation pill rather than a
/// math formula, so both can share one layout pass in any order.
const CITATION_BIT: u64 = 1 << 63;

/// The `InlineBox::id` for the `index`-th citation in a view's list.
pub const fn citation_box_id(index: usize) -> u64 {
    CITATION_BIT | (index as u64)
}

/// A formula in the line: the byte of the text it sits before, the
/// formula, the size of its em, and its colour. Its inline box in the
/// attributes has its index in the view's list as its id.
#[derive(Clone)]
pub struct Inline {
    pub index: usize,
    pub formula: Rc<Formula>,
    pub em: f64,
    pub ink: fn() -> Color,
}

/// A citation mark in the line: its number in a pill, sitting before
/// `index` in the text, with where a click goes. Its inline box in the
/// attributes has [`citation_box_id`] of its index in the view's list.
#[derive(Clone)]
pub struct Citation {
    pub index: usize,
    pub number: usize,
    pub target: Target,
    /// Leading space before the pill inside the inline box, in logical pixels.
    pub gap: f64,
    pub width: f64,
    pub height: f64,
    pub font_size: f32,
}

/// What the pointer is over in a [`LinkedText`]: a text link or a citation pill.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Link(usize),
    Citation(usize),
}

/// The tooltip text for a link target: its destination URL (or a refusal
/// note for non-HTTP(S) schemes) or local path tip.
pub fn target_tip(target: &Target) -> String {
    match target {
        Target::Url(url) if opens(url) => url.clone(),
        Target::Url(url) => format!("{url} (not opened: only http and https links open)"),
        Target::Local { tip, .. } => tip.clone(),
    }
}

/// Where a link goes.
#[derive(Clone)]
pub enum Target {
    /// An address: a pull request or an issue on GitHub, opened in Perch,
    /// or another opened in the browser when it is HTTP(S).
    Url(String),
    /// A file, a line of one, or a symbol's definitions in the worktree,
    /// which `open` goes to in Files. `tip` says where, `link` is the
    /// address the text wrote, for a link Perch follows here in place of
    /// the address: what Copy Link copies, and `preview` carries the
    /// structured info for its hover preview card.
    Local {
        tip: String,
        open: Rc<dyn Fn(OpenIn)>,
        link: Option<String>,
        preview: Option<Preview>,
    },
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Target::Url(url) => f.debug_tuple("Url").field(url).finish(),
            Target::Local {
                tip, link, preview, ..
            } => f
                .debug_struct("Local")
                .field("tip", tip)
                .field("link", link)
                .field("preview", preview)
                .finish(),
        }
    }
}

impl Target {
    pub(crate) fn click(&self, cx: &EventCx<'_>) {
        self.follow(OpenIn::for_click(cx), cx.target.owning_id().window_id());
    }

    fn follow(&self, open_in: OpenIn, source: Option<floem::window::WindowId>) {
        match self {
            Target::Url(url) => follow_link(url, open_in, source),
            Target::Local { open, .. } => open(open_in),
        }
    }

    /// The same place, written in the text as `url`: what Copy Link
    /// copies for a link Perch follows here in place of the address.
    pub fn written_as(self, url: String) -> Target {
        match self {
            Target::Local {
                tip, open, preview, ..
            } => Target::Local {
                tip,
                open,
                link: Some(url),
                preview,
            },
            target => target,
        }
    }

    /// Add the link's rows (`Open Link`, `Open in New Window` when Perch
    /// handles the link, `Copy Link`) to `menu`. Returns the menu and whether
    /// any row was added. A link with no written address adds nothing, since
    /// its only row would do what a click does.
    fn add_menu_items(
        &self,
        mut menu: Menu,
        source: Option<floem::window::WindowId>,
    ) -> (Menu, bool) {
        let (address, can_open, opens_in_perch) = match self {
            Target::Url(url) if url.is_empty() => return (menu, false),
            Target::Url(url) => {
                let in_perch = crate::windows::opens_link_in(url, source);
                (url, opens(url) || in_perch, in_perch)
            }
            Target::Local {
                link: Some(link), ..
            } => (link, true, false),
            Target::Local { link: None, .. } => return (menu, false),
        };
        if can_open {
            let target = self.clone();
            menu = menu.item("Open Link", |item| {
                item.icon(SidebarIcon::External)
                    .action(move || target.follow(OpenIn::Here, source))
            });
            if opens_in_perch {
                let target = self.clone();
                menu = menu.item("Open in New Window", |item| {
                    item.icon(SidebarIcon::NewWindow)
                        .action(move || target.follow(OpenIn::NewWindow, source))
                });
            }
        }
        let copy = address.to_string();
        menu = menu.item("Copy Link", |item| {
            item.icon(SidebarIcon::Link)
                .action(move || copy_to_clipboard(copy.clone()))
        });
        (menu, true)
    }

    /// What a right-click on the link offers: Open Link, which goes where
    /// a click goes, while a click goes anywhere, and Copy Link, the
    /// address the text wrote. None for a link with no address, whose
    /// only row would do what a click does.
    #[cfg(test)]
    fn menu(&self) -> Option<Menu> {
        self.menu_in(None)
    }

    #[cfg(test)]
    pub(crate) fn menu_in(&self, source: Option<floem::window::WindowId>) -> Option<Menu> {
        let (menu, added) = self.add_menu_items(Menu::new(), source);
        added.then_some(menu)
    }
}

/// Whether a click on an address opens it: a pull request or an issue
/// in Perch, another HTTP(S) address in the browser.
fn opens(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://") || crate::windows::opens_link(url)
}

/// Two links are the same when they go to the same address, or say they
/// go to the same place.
impl PartialEq for Target {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Target::Url(a), Target::Url(b)) => a == b,
            (Target::Local { tip: a, .. }, Target::Local { tip: b, .. }) => a == b,
            _ => false,
        }
    }
}

/// A byte range to strike through, and the colour of its text.
pub type Strike = (Range<usize>, Color);

/// Where a rule sits on the glyphs it runs under: through them, for a
/// strike, or under them, for the link the pointer is over.
#[derive(Clone, Copy)]
enum Rule {
    Strike,
    Underline,
}

floem::prop_extractor! {
    SelectProps {
        selectable: Selectable,
    }
}

/// A selection, from the primary button going down to the focus leaving.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Selecting {
    None,
    /// The button went down at `origin`, off any link, by the glyph edge
    /// `from`. A drag past the slop starts a selection there; a release
    /// first was a click.
    Armed {
        origin: Point,
        from: Cursor,
    },
    /// The button is down and the selection's far end follows the pointer.
    Dragging(TextSelection),
    /// The button is up and the selection stays.
    Done(TextSelection),
}

/// What a drag grows by, as in a browser: glyphs from a press, words
/// from a double click, and whole texts from a triple.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Unit {
    Glyph,
    Word,
    Whole,
}

/// The bytes selected in one run, possibly part of a longer passage.
pub(super) struct SelectedRun<'a> {
    pub text: &'a str,
    pub range: Range<usize>,
    pub across_runs: bool,
}

/// Append the selected range, including any Markdown separating it from
/// the preceding run.
type CopyRange = Box<dyn Fn(&mut String, SelectedRun<'_>)>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectionFor {
    Clipboard,
    Quote,
}

/// What a view shares with the rest of its passage: its text, the layout
/// of it for hit-testing, and what a drag begun in another view has
/// taken of it.
struct Leaf {
    id: ViewId,
    text: String,
    copy_range: OnceCell<CopyRange>,
    /// The text's attributes and its strikes, as the appearance has them.
    attrs: RefCell<AttrsList>,
    strikes: RefCell<Vec<Strike>>,
    /// The layout used for hit-testing and for the rules, and the width
    /// it was made for.
    shadow: RefCell<Option<(f32, TextLayout)>>,
    /// The byte range a drag has taken, and the view it began in.
    taken: RefCell<Option<(ViewId, Range<usize>)>>,
    /// The floating button for a selection owned by this view.
    quote_button: Cell<Option<ViewId>>,
    /// Whether the text may be selected, as the view last styled it.
    selectable: Cell<bool>,
    /// The byte ranges the find bar found in the text, in order, and
    /// which of them it is on.
    found: RefCell<(Vec<Range<usize>>, Option<usize>)>,
    /// The formulas in the text.
    formulas: Vec<Inline>,
    /// The citation pills in the text.
    citations: Vec<Citation>,
    /// Whether the text keeps to one line, cut short with an ellipsis.
    one_line: bool,
    /// Where the shadow cut a line too long for its width: the bytes of
    /// the text it keeps, before the ellipsis. `None` when it is whole.
    cut: Cell<Option<usize>>,
    /// The width at which `cut` was last computed (`NaN` before first paint
    /// or after restyle), so `one_line` leaves don't retain a full shadow
    /// `TextLayout` just to remember `cut`.
    cut_width: Cell<f32>,
}

/// What a card registers so its text can offer Quote Reply on selection
/// and in the context menu.
#[derive(Clone)]
struct QuoteHook {
    scope: ViewId,
    may: Rc<dyn Fn() -> bool>,
    quote: Rc<dyn Fn(Option<String>)>,
}

thread_local! {
    /// Every linked text view there is, by id.
    static LEAVES: RefCell<HashMap<ViewId, Weak<Leaf>>> = RefCell::new(HashMap::new());
    /// The views whose linked text selects together.
    static PASSAGES: RefCell<HashSet<ViewId>> = RefCell::new(HashSet::new());
    /// Scopes whose text can be quoted in a reply, registered while their card lives.
    static QUOTES: RefCell<HashMap<ViewId, QuoteHook>> = RefCell::new(HashMap::new());
    /// The selection there is, if any: the view that owns it and its text.
    static SELECTED: RefCell<Option<(ViewId, String)>> = const { RefCell::new(None) };
    /// The view whose selection outlasts its focus: see [`hold_under`].
    static HELD: Cell<Option<ViewId>> = const { Cell::new(None) };
}

/// Register Quote Reply for linked text views under `scope`.
pub(crate) fn register_quote(
    scope: ViewId,
    may: Rc<dyn Fn() -> bool>,
    quote: Rc<dyn Fn(Option<String>)>,
) {
    QUOTES.with_borrow_mut(|quotes| {
        quotes.insert(scope, QuoteHook { scope, may, quote });
    });
}

/// Remove the Quote Reply registration for `scope` when its card cleans up.
pub(crate) fn unregister_quote(scope: ViewId) {
    QUOTES.with_borrow_mut(|quotes| {
        quotes.remove(&scope);
    });
}

/// The nearest quotable scope containing `id`, if it can take a reply now.
fn quote_of(id: ViewId) -> Option<QuoteHook> {
    QUOTES
        .with_borrow(|quotes| {
            std::iter::successors(Some(id), |view| view.parent())
                .find_map(|view| quotes.get(&view).cloned())
        })
        .filter(|hook| Effect::untrack(|| (hook.may)()))
}

/// Float over the selected words without taking focus from Copy. The
/// button is in the window overlay so a card or scroll pane can't clip it.
fn quote_button(owner: ViewId, selection: Rect, hook: QuoteHook) -> ViewId {
    let scope = Scope::new();
    scope.enter(|| {
        let at = RwSignal::new(Point::ZERO);
        let content = Stack::horizontal((
            sidebar_glyph(SidebarIcon::Reply, theme::fg_muted).style(|s| s.pointer_events_none()),
            Label::new("Quote Reply").style(|s| s.pointer_events_none()),
        ));
        let button = on_press(content, move || {
            if let Some(text) = selected_under(owner) {
                (hook.quote)(Some(text));
                clear(owner);
            }
        })
        .into_view();
        let id = button.id();
        let anchor = owner.get_visual_rect_no_clip();
        let button = button
            .debug_name("selection-quote-reply")
            .on_event_cont(el::FocusLost, move |_, _| owner.update_state(Released))
            .on_event_cont(el::UpdatePhaseBoxTreeCommit, move |_, _| {
                let Some(leaf) = leaf(owner) else { return };
                // Dismiss on scroll or reflow, ignoring subpixel rounding
                // when the pointer leaves the card for the button.
                let now = owner.get_visual_rect_no_clip();
                if owner.is_hidden()
                    || now.origin().distance(anchor.origin()) > 0.5
                    || (now.width() - anchor.width()).abs() > 0.5
                    || (now.height() - anchor.height()).abs() > 0.5
                {
                    leaf.dismiss_quote_button();
                    return;
                }
                let window = owner.root().get_size().unwrap_or_default();
                let size = id.get_layout_rect().size();
                let gap = 6.0;
                let x = selection.center().x - size.width / 2.0;
                let above = selection.y0 - gap - size.height;
                let y = if above >= gap {
                    above
                } else {
                    selection.y1 + gap
                };
                let point = Point::new(
                    x.min(window.width - size.width - gap).max(gap),
                    y.min(window.height - size.height - gap).max(gap),
                )
                .round();
                if at.get_untracked() != point {
                    at.set(point);
                }
            })
            .on_cleanup(move || scope.dispose())
            .style(move |s| {
                let at = at.get();
                menu::surface(s)
                    .z_index(1)
                    .items_center()
                    .gap(6.0)
                    .padding_horiz(12.0)
                    .height(36.0)
                    .font_size(theme::TEXT_META)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::fg())
                    .border_radius(8.0)
                    .hover(|s| s.background(theme::canvas_hover()))
                    .inset_left(0.0)
                    .inset_top(0.0)
                    .translate_x(at.x)
                    .translate_y(at.y)
                    .apply_if(!(hook.may)(), |s| s.hide())
            });
        let overlay = add_overlay(button);
        overlay.set_style_parent(owner);
        overlay
    })
}

/// The selection, when the view that owns it is under `scope`: that view
/// and its text.
fn selection_under(scope: ViewId) -> Option<(ViewId, String)> {
    let (owner, text) = SELECTED.with_borrow(|selected| selected.clone())?;
    std::iter::successors(Some(owner), |view| view.parent())
        .any(|view| view == scope)
        .then_some((owner, text))
}

/// The selected text, when the view that owns the selection is under
/// `scope`: what a Quote reply on a comment quotes in place of the whole.
pub fn selected_under(scope: ViewId) -> Option<String> {
    selection_under(scope).map(|(_, text)| text)
}

/// Keep the selection under `scope`, if there is one, through its view
/// losing the focus, drawn as it was: a menu takes the keyboard while it
/// is up, and what it offers may be about the selected words. The view
/// that owns it, to hand to [`release`].
pub fn hold_under(scope: ViewId) -> Option<ViewId> {
    let (owner, _) = selection_under(scope)?;
    if let Some(other) = HELD.replace(Some(owner)).filter(|held| *held != owner) {
        other.update_state(Released);
    }
    Some(owner)
}

/// Let go of a selection [`hold_under`] kept: it lasts while its view has
/// the focus again, and goes at once where the view has not.
pub fn release(owner: ViewId) {
    if HELD.get() == Some(owner) {
        HELD.set(None);
    }
    owner.update_state(Released);
}

/// Let go of the selection `owner` has, held or not, focused or not: it
/// has been quoted.
pub fn clear(owner: ViewId) {
    if HELD.get() == Some(owner) {
        HELD.set(None);
    }
    owner.update_state(Cleared);
}

fn held(id: ViewId) -> bool {
    HELD.get() == Some(id)
}

/// Pressing the floating button moves focus to it before the click.
/// Keep the selection drawn and available through that handoff.
fn selection_active(owner: ViewId, window: &floem::window::WindowState) -> bool {
    window.is_focused(owner)
        || held(owner)
        || leaf(owner)
            .and_then(|leaf| leaf.quote_button.get())
            .is_some_and(|button| window.is_focused(button))
}

/// Told to a view whose selection was held and no longer is.
struct Released;

/// Told to a view whose selection is to go: see [`clear`].
struct Cleared;

/// The menu can open on any paragraph. Ask the selection owner to copy it.
struct CopySelection;

/// Told to a view to select all text in its passage (or itself).
struct SelectAll;

/// `view`, whose linked text views select as one: a drag runs on from
/// one into the next, as across a browser's paragraphs.
pub fn passage<V: IntoView>(view: V) -> impl IntoView {
    let view = view.into_view();
    let id = view.id();
    PASSAGES.with_borrow_mut(|passages| passages.insert(id));
    view.on_event(el::PointerDown, move |cx, press: &PointerButtonEvent| {
        if press.button != Some(PointerButton::Secondary) {
            return EventPropagation::Continue;
        }
        let mut leaves = Vec::new();
        leaves_under(id, &mut leaves);
        let first = leaves
            .iter()
            .find(|leaf| !leaf.text.is_empty())
            .map(|leaf| leaf.id);
        let Some(menu) = text_menu(id, None, !leaves.is_empty(), first.is_some(), first) else {
            return EventPropagation::Continue;
        };
        let at = cx.world_transform.inverse() * press.state.logical_point();
        open_at(cx, id, at, menu);
        EventPropagation::Stop
    })
    .on_cleanup(move || {
        PASSAGES.with_borrow_mut(|passages| passages.remove(&id));
    })
}

fn is_passage(id: ViewId) -> bool {
    PASSAGES.with_borrow(|passages| passages.contains(&id))
}

/// Build the right-click context menu for linked text (or the gap between
/// paragraphs in a passage): link actions when over a link, `Copy` when text
/// in this passage/view is selected, `Quote Reply` inside a quotable card, and
/// `Select All` while selectable text exists.
fn text_menu(
    anchor: ViewId,
    target: Option<&Target>,
    selectable: bool,
    has_text: bool,
    select_target: Option<ViewId>,
) -> Option<Menu> {
    let mut menu = Menu::new();
    if let Some(target) = target {
        let (built, _) = target.add_menu_items(menu, anchor.window_id());
        menu = built;
    }
    if selectable {
        menu = menu.separator();
        let scope = if is_passage(anchor) {
            anchor
        } else {
            passage_of(anchor).unwrap_or(anchor)
        };
        if let Some((owner, _)) = selection_under(scope) {
            menu = menu.item("Copy", |item| {
                let item = item.icon(SidebarIcon::Copy);
                let item = match Shortcut::parse("super+KeyC") {
                    Some(shortcut) => item.accelerator(shortcut),
                    None => item,
                };
                item.action(move || owner.update_state(CopySelection))
            });
        }
        if let Some(hook) = quote_of(anchor) {
            let quoted = selection_under(hook.scope);
            menu = menu.item("Quote Reply", |item| {
                item.icon(SidebarIcon::Reply).action(move || {
                    (hook.quote)(quoted.as_ref().map(|(_, text)| text.clone()));
                    if let Some((owner, _)) = &quoted {
                        clear(*owner);
                    }
                })
            });
        }
        if has_text {
            if let Some(target_id) = select_target {
                let prev_owner = SELECTED.with_borrow(|s| s.as_ref().map(|(owner, _)| *owner));
                menu = menu.separator().item("Select All", |item| {
                    let item = item.icon(SidebarIcon::SelectAll);
                    let item = match Shortcut::parse("super+KeyA") {
                        Some(shortcut) => item.accelerator(shortcut),
                        None => item,
                    };
                    item.action(move || {
                        if let Some(prev) = prev_owner.filter(|prev| *prev != target_id) {
                            clear(prev);
                        }
                        target_id.request_focus();
                        target_id.update_state(SelectAll);
                    })
                });
            }
        }
    }
    if menu.is_empty() {
        return None;
    }
    // The menu takes the keyboard while it is up; what was selected stays
    // through that, and the text that had it has the focus back once it
    // goes.
    let held = hold_under(anchor.root());
    Some(menu.on_close(move || {
        if let Some(owner) = held {
            owner.request_focus();
            release(owner);
        }
    }))
}

fn leaf(id: ViewId) -> Option<Rc<Leaf>> {
    LEAVES.with_borrow(|leaves| leaves.get(&id)?.upgrade())
}

/// The passage `id` is in: its nearest ancestor that is one.
fn passage_of(id: ViewId) -> Option<ViewId> {
    let mut at = id.parent();
    while let Some(view) = at {
        if PASSAGES.with_borrow(|passages| passages.contains(&view)) {
            return Some(view);
        }
        at = view.parent();
    }
    None
}

/// The selectable views shown under `id`, in the order they read.
fn leaves_under(id: ViewId, out: &mut Vec<Rc<Leaf>>) {
    for child in id.children() {
        if child.is_hidden() {
            continue;
        }
        match leaf(child) {
            Some(leaf) if leaf.selectable.get() => out.push(leaf),
            Some(_) => {}
            None => leaves_under(child, out),
        }
    }
}

/// The linked text views shown under `id`, in the order they read,
/// whether or not they may be selected: what the find bar looks through.
pub fn shown_under(id: ViewId) -> Vec<ViewId> {
    fn walk(id: ViewId, out: &mut Vec<ViewId>) {
        for child in id.children() {
            if child.is_hidden() {
                continue;
            }
            match leaf(child) {
                Some(_) => out.push(child),
                None => walk(child, out),
            }
        }
    }
    let mut out = Vec::new();
    walk(id, &mut out);
    out
}

/// `with` run on the text of the linked text view `id`, if it is one.
pub fn with_text<T>(id: ViewId, with: impl FnOnce(&str) -> T) -> Option<T> {
    leaf(id).map(|leaf| with(&leaf.text))
}

/// Tint `ranges` of the linked text view `id`'s text as found, the one
/// at `current` as the one the find bar is on; none clears them.
pub fn mark_found(id: ViewId, ranges: Vec<Range<usize>>, current: Option<usize>) {
    let Some(leaf) = leaf(id) else { return };
    let cleared = ranges.is_empty();
    let found = (ranges, current);
    if *leaf.found.borrow() != found {
        *leaf.found.borrow_mut() = found;
        if cleared {
            leaf.release_shadow_if_idle(false);
        }
        id.request_paint();
    }
}

/// Where `range` of the linked text view `id`'s text is drawn, in the
/// view's own coordinates: the box around every line of it. `None`
/// before the view is laid out.
pub fn range_rect(id: ViewId, range: Range<usize>) -> Option<Rect> {
    let leaf = leaf(id)?;
    leaf.with_shadow(|layout, origin| {
        let range = leaf.shadow_range(range);
        let selection = layout.selection_from_byte_range(range.start, range.end);
        let mut bounds: Option<Rect> = None;
        layout.selection_geometry_with_line_metrics(&selection, |x0, y0, x1, y1| {
            let rect = Rect::new(x0, y0, x1, y1) + origin.to_vec2();
            bounds = Some(bounds.map_or(rect, |b| b.union(rect)));
        });
        bounds
    })
    .flatten()
}

/// What the find bar tinted in the linked text view `id`: the ranges,
/// and which is the one it is on.
#[cfg(test)]
pub(crate) fn found_in(id: ViewId) -> (Vec<Range<usize>>, Option<usize>) {
    leaf(id)
        .map(|leaf| leaf.found.borrow().clone())
        .unwrap_or_default()
}

/// The citation pills drawn in the linked text view `id`, in the view's
/// own coordinates, as `(citation_number, rect)`.
#[cfg(test)]
pub(crate) fn citation_rects_of(id: ViewId) -> Vec<(usize, Rect)> {
    leaf(id)
        .map(|leaf| {
            leaf.citation_rects()
                .into_iter()
                .map(|(i, rect)| (leaf.citations[i].number, rect))
                .collect()
        })
        .unwrap_or_default()
}

/// A rich text view with links, see the module.
pub struct LinkedText {
    id: ViewId,
    leaf: Rc<Leaf>,
    links: Vec<Link>,
    /// The link or citation under the pointer. A signal so the cursor
    /// style can follow it.
    hovered: RwSignal<Option<Hit>>,
    /// The citation number hovered anywhere in the same markdown body,
    /// shared with the reference rows underneath so pill and row light
    /// up together.
    shared_citation: Option<RwSignal<Option<usize>>>,
    /// The link or citation the primary button went down on, until it comes up.
    pressed: Option<Hit>,
    /// A timer that will prefetch a local code snippet for the hovered hit.
    pending_prefetch: Option<(Hit, TimerToken)>,
    /// A timer that will show the tooltip or preview card for the hit it
    /// names, unless the pointer moves first, and where the pointer was.
    pending_tip: Option<(Hit, Point, TimerToken)>,
    tip: Rc<RefCell<Option<ViewId>>>,
    /// The window's app state, captured when built, for GitHub link previews.
    /// `None` when the view has no links or citations.
    app_state: Option<Rc<AppState>>,
    selecting: Selecting,
    /// The bytes the press took: the glyph edge it went down by, or the
    /// word or the whole text a double or triple click took. A drag into
    /// another view keeps them.
    origin: Range<usize>,
    /// What the press has the drag grow by.
    unit: Unit,
    /// The views a drag from here into others of the passage has taken
    /// from, this one among them, in the order they read. Empty while
    /// the selection, if any, is this view's alone.
    spread: Vec<ViewId>,
    /// Whether the text may be selected: inherited, and off inside a row
    /// that is a button.
    props: SelectProps,
    /// Where the last paint drew the formulas. The renderer grows its
    /// atlas only as a frame begins, so the first paint of a formula at a
    /// size the atlas cannot hold draws nothing; a paint that drew them
    /// anywhere new asks for one more.
    painted: Vec<Rect>,
}

/// `text`, where each of `links` is a byte range of the text and where it
/// goes, with what `styled` gives: the attributes, and the byte ranges to
/// rule through in their colour. `styled` runs again when the appearance
/// changes, since the colours are in what it gives.
pub fn linked_text(
    text: String,
    links: Vec<(Range<usize>, Target)>,
    styled: impl Fn() -> (AttrsList, Vec<Strike>) + 'static,
) -> LinkedText {
    linked_text_with(text, links, Vec::new(), styled)
}

/// [`linked_text`] with formulas in the line, each held a place by an
/// inline box that `styled`'s attributes carry.
pub fn linked_text_with(
    text: String,
    links: Vec<(Range<usize>, Target)>,
    formulas: Vec<Inline>,
    styled: impl Fn() -> (AttrsList, Vec<Strike>) + 'static,
) -> LinkedText {
    linked(text, links, formulas, Vec::new(), None, false, styled)
}

/// [`linked_text_with`] with inline citation pills too, sharing
/// `shared_citation` with the reference rows underneath so hovering
/// either lights up both.
pub fn linked_text_citing(
    text: String,
    links: Vec<(Range<usize>, Target)>,
    formulas: Vec<Inline>,
    citations: Vec<Citation>,
    shared_citation: Option<RwSignal<Option<usize>>>,
    styled: impl Fn() -> (AttrsList, Vec<Strike>) + 'static,
) -> LinkedText {
    linked(
        text,
        links,
        formulas,
        citations,
        shared_citation,
        false,
        styled,
    )
}

/// [`linked_text`] on one line, cut short with an ellipsis where it runs
/// out of room, as a label's text is: see the module.
pub fn linked_line(
    text: String,
    links: Vec<(Range<usize>, Target)>,
    styled: impl Fn() -> (AttrsList, Vec<Strike>) + 'static,
) -> impl IntoView {
    linked(text, links, Vec::new(), Vec::new(), None, true, styled)
}

fn linked(
    text: String,
    links: Vec<(Range<usize>, Target)>,
    formulas: Vec<Inline>,
    citations: Vec<Citation>,
    shared_citation: Option<RwSignal<Option<usize>>>,
    one_line: bool,
    styled: impl Fn() -> (AttrsList, Vec<Strike>) + 'static,
) -> LinkedText {
    let id = ViewId::new();
    let (attrs, strikes) = if one_line {
        (AttrsList::new(Attrs::new()), Vec::new())
    } else {
        styled()
    };
    let hovered = RwSignal::new(None);
    let tip = Rc::new(RefCell::new(None));
    let has_citations = !citations.is_empty();
    let has_interactive = !links.is_empty() || has_citations;
    let leaf = Rc::new(Leaf {
        id,
        text,
        copy_range: OnceCell::new(),
        attrs: RefCell::new(attrs),
        strikes: RefCell::new(strikes),
        shadow: RefCell::new(None),
        taken: RefCell::new(None),
        quote_button: Cell::new(None),
        selectable: Cell::new(true),
        found: RefCell::new((Vec::new(), None)),
        formulas,
        citations,
        one_line,
        cut: Cell::new(None),
        cut_width: Cell::new(f32::NAN),
    });
    LEAVES.with_borrow_mut(|leaves| {
        leaves.insert(id, Rc::downgrade(&leaf));
    });
    if has_citations {
        if let Some(shared) = shared_citation {
            Effect::new(move |_| {
                shared.track();
                id.request_paint();
            });
        }
    }
    // The first run has what was just built for multi-line prose; single-
    // line views subscribe on mount too so reactive hover ink updates them.
    let restyle = {
        let leaf = leaf.clone();
        let built = Cell::new(!one_line);
        move || {
            theme::current_palette();
            if !built.replace(false) {
                let (attrs, strikes) = styled();
                *leaf.attrs.borrow_mut() = attrs;
                *leaf.strikes.borrow_mut() = strikes;
                *leaf.shadow.borrow_mut() = None;
                leaf.cut_width.set(f32::NAN);
            }
            (leaf.text.clone(), leaf.attrs.borrow().clone())
        }
    };
    // `rich_text` immediately evaluates `restyle` via `UpdaterEffect::new`
    // and ignores its initial `_text`/`_attrs_list` arguments, so pass empty
    // placeholders to avoid extra String/AttrsList clones on mount.
    let child = rich_text(String::new(), AttrsList::new(Attrs::new()), restyle);
    let child = if one_line {
        child.text_overflow(TextOverflow::NoWrap(NoWrapOverflow::Ellipsis))
    } else {
        child
    }
    .style(|s| s.width_full());
    id.set_children([child]);
    let app_state = if has_interactive {
        floem::reactive::Context::get::<Rc<AppState>>()
            .or_else(|| floem::reactive::Context::get::<AppState>().map(Rc::new))
    } else {
        None
    };
    let view = LinkedText {
        id,
        leaf: leaf.clone(),
        links: links
            .into_iter()
            .map(|(range, target)| Link { range, target })
            .collect(),
        hovered,
        shared_citation,
        pressed: None,
        pending_prefetch: None,
        pending_tip: None,
        tip: tip.clone(),
        app_state,
        selecting: Selecting::None,
        origin: 0..0,
        unit: Unit::Glyph,
        spread: Vec::new(),
        props: SelectProps::default(),
        painted: Vec::new(),
    };
    view.style(move |s| {
        // Focusable, so a drag can take the focus and keep its selection
        // until the focus goes, and so Cmd-C reaches it. Under the
        // pointer the text cursor, as over a label, unless the text is
        // not selectable or a link is under it.
        let s = s.focusable().with::<Selectable>(|s, selectable| {
            s.set_context_opt(
                floem::style::Cursor,
                selectable.def(|selectable| selectable.then_some(CursorStyle::Text)),
            )
        });
        if hovered.get().is_some() {
            s.cursor(CursorStyle::Pointer)
        } else {
            s
        }
    })
    .on_cleanup(move || {
        leaf.dismiss_quote_button();
        if let Some(overlay) = tip.borrow_mut().take() {
            remove_overlay(overlay);
        }
        link_preview::close_if_owner(id);
        if let (Some(shared), Some(Hit::Citation(i))) = (shared_citation, hovered.get_untracked()) {
            if let Some(cite) = leaf.citations.get(i) {
                if shared.get_untracked() == Some(cite.number) {
                    shared.set(None);
                }
            }
        }
        SELECTED.with_borrow_mut(|selected| {
            if selected.as_ref().is_some_and(|(owner, _)| *owner == id) {
                *selected = None;
            }
        });
        LEAVES.with_borrow_mut(|leaves| {
            leaves.remove(&id);
        });
    })
}

impl Leaf {
    fn dismiss_quote_button(&self) {
        if let Some(button) = self.quote_button.take() {
            remove_overlay(button);
        }
    }

    /// The shadow layout at the width the wrapped view's text has now,
    /// built or rebuilt when that width is new, run through `with`.
    fn with_shadow<T>(&self, with: impl FnOnce(&TextLayout, Point) -> T) -> Option<T> {
        let child = *self.id.children().first()?;
        let width = text_width(child)?;
        if width <= 0.0 || width.is_nan() {
            return None;
        }
        let mut shadow = self.shadow.borrow_mut();
        let stale = shadow.as_ref().is_none_or(|(w, _)| *w != width);
        if stale {
            let (layout, cut) = self.layout_for(width);
            self.cut.set(cut);
            self.cut_width.set(width);
            *shadow = Some((width, layout));
        }
        let (_, layout) = shadow.as_ref().expect("just built");
        // The wrapped view fills this one, so its text starts at the
        // child's own origin.
        let origin = child.get_layout_rect().origin();
        Some(with(layout, origin))
    }

    /// Update `cut` for a single-line ellipsized leaf when its layout width
    /// changes, without retaining a duplicate shadow `TextLayout` in memory.
    fn refresh_cut(&self) {
        let Some(child) = self.id.children().first().copied() else {
            return;
        };
        let Some(width) = text_width(child) else {
            return;
        };
        if width <= 0.0 || width.is_nan() || self.cut_width.get() == width {
            return;
        }
        let (_layout, cut) = self.layout_for(width);
        self.cut.set(cut);
        self.cut_width.set(width);
    }

    /// Release the cached shadow `TextLayout` once nothing active needs it on
    /// paint (hover, selection, find highlights, strikes, formulas, citations).
    fn release_shadow_if_idle(&self, has_local_selection: bool) {
        if !has_local_selection
            && self.taken.borrow().is_none()
            && self.found.borrow().0.is_empty()
            && self.strikes.borrow().is_empty()
            && self.formulas.is_empty()
            && self.citations.is_empty()
        {
            *self.shadow.borrow_mut() = None;
        }
    }

    /// The text laid out as the wrapped view lays it out at `width`, and
    /// where a line too long for it was cut.
    fn layout_for(&self, width: f32) -> (TextLayout, Option<usize>) {
        let attrs = self.attrs.borrow().clone();
        if self.one_line {
            line_at(&self.text, attrs, width)
        } else {
            (layout_at(&self.text, attrs, width), None)
        }
    }

    /// The byte of the text a byte of the shadow stands for: the same
    /// one, before a cut, and the end of the text, in the ellipsis.
    fn text_byte(&self, byte: usize) -> usize {
        match self.cut.get() {
            Some(cut) if byte > cut => self.text.len(),
            _ => byte,
        }
    }

    /// The bytes of the text `range` of the shadow stands for.
    fn text_range(&self, range: Range<usize>) -> Range<usize> {
        self.text_byte(range.start)..self.text_byte(range.end)
    }

    /// Where `range` of the text is in the shadow: what of it is past a
    /// cut is the ellipsis.
    fn shadow_range(&self, range: Range<usize>) -> Range<usize> {
        let Some(cut) = self.cut.get() else {
            return range;
        };
        // A line cut before its first byte is drawn empty, without dots.
        let dots = if cut == 0 { 0 } else { ELLIPSIS.len() };
        let end = if range.end > cut {
            cut + dots
        } else {
            range.end
        };
        range.start.min(cut)..end
    }

    /// Whether a selection of `range` of the text takes the formula at
    /// `index`: it takes the place the formula sits at, before the byte
    /// at `index`, or reaches the end the formula sits at.
    fn takes(&self, range: &Range<usize>, index: usize) -> bool {
        !range.is_empty()
            && range.start <= index
            && (index < range.end || index == self.text.len())
            && index <= range.end
    }

    /// `range` of the text as it copies: with the formulas it takes put
    /// back as their TeX.
    fn copied(&self, range: Range<usize>) -> String {
        let mut out = String::new();
        let mut at = range.start;
        for inline in self
            .formulas
            .iter()
            .filter(|inline| self.takes(&range, inline.index))
        {
            out.push_str(&self.text[at..inline.index]);
            out.push('$');
            out.push_str(&inline.formula.source);
            out.push('$');
            at = inline.index;
        }
        out.push_str(&self.text[at..range.end]);
        out
    }

    /// Where the formulas are drawn, in the view's coordinates: each
    /// one's whole box, from its top to the bottom of its depth, by its
    /// index in the list.
    fn formula_rects(&self) -> Vec<(usize, Rect)> {
        if self.formulas.is_empty() {
            return Vec::new();
        }
        self.with_shadow(|layout, origin| {
            layout
                .inline_boxes()
                .into_iter()
                .filter_map(|placed| {
                    if placed.id & CITATION_BIT != 0 {
                        return None;
                    }
                    let i = placed.id as usize;
                    let inline = self.formulas.get(i)?;
                    let (width, height, depth) = inline.formula.size_at(inline.em);
                    let (x, top) = (
                        f64::from(placed.x),
                        f64::from(placed.y + placed.height) - height,
                    );
                    let rect =
                        Rect::new(x, top, x + width, top + height + depth) + origin.to_vec2();
                    Some((i, rect))
                })
                .collect()
        })
        .unwrap_or_default()
    }

    /// Where the citation pills are drawn, in the view's coordinates, by
    /// each citation's index in `citations`.
    fn citation_rects(&self) -> Vec<(usize, Rect)> {
        if self.citations.is_empty() {
            return Vec::new();
        }
        self.with_shadow(|layout, origin| {
            layout
                .inline_boxes()
                .into_iter()
                .filter_map(|placed| {
                    if placed.id & CITATION_BIT == 0 {
                        return None;
                    }
                    let i = (placed.id & !CITATION_BIT) as usize;
                    let cite = self.citations.get(i)?;
                    let x0 = f64::from(placed.x) + cite.gap;
                    // `placed.y + placed.height` sits on the line's baseline;
                    // raise the pill slightly above it so it reads as a
                    // citation mark without stretching the line box.
                    let y1 = f64::from(placed.y + placed.height) - 0.5;
                    let y0 = y1 - cite.height;
                    let rect = Rect::new(x0, y0, x0 + cite.width, y1) + origin.to_vec2();
                    Some((i, rect))
                })
                .collect()
        })
        .unwrap_or_default()
    }

    /// The byte of the text a drag from another view reaches with the
    /// pointer at `at`, a point in the window, growing by `unit` the way
    /// it runs: the start above the text, the end below, and otherwise
    /// the nearest glyph edge, the far side of the word there, or the
    /// far end of the whole.
    fn reached(&self, at: Point, unit: Unit, forward: bool) -> Option<usize> {
        let len = self.text.len();
        if unit == Unit::Whole {
            return Some(if forward { len } else { 0 });
        }
        let local = self.id.get_visual_transform().inverse() * at;
        self.with_shadow(|layout, child| {
            let at = local - child.to_vec2();
            if at.y < 0.0 {
                return Some(0);
            }
            if at.y >= layout.size().height {
                return Some(len);
            }
            let index = self.text_byte(byte_of(layout, layout.hit_test(at)?));
            if unit == Unit::Glyph {
                return Some(index);
            }
            let word = Selection::word_from_point(layout.parley_layout(), at.x as f32, at.y as f32);
            let word = self.text_range(layout.selection_text_range(&wrap(layout, word)));
            Some(if forward {
                word.end.max(index)
            } else {
                word.start.min(index)
            })
        })
        .flatten()
    }
}

/// The byte of the source text `cursor` sits at.
fn byte_of(layout: &TextLayout, cursor: Cursor) -> usize {
    layout
        .selection_text_range(&layout.collapsed_selection(cursor))
        .start
}

impl LinkedText {
    /// Supply the Markdown for a selection without changing the displayed
    /// text used for finding, highlighting and quoting.
    pub(super) fn with_copy(self, copy: impl Fn(&mut String, SelectedRun<'_>) + 'static) -> Self {
        assert!(self.leaf.copy_range.set(Box::new(copy)).is_ok());
        self
    }

    fn with_shadow<T>(&self, with: impl FnOnce(&TextLayout, Point) -> T) -> Option<T> {
        self.leaf.with_shadow(with)
    }

    /// The link or citation pill under `point`, in this view's coordinates.
    fn hit_at(&self, point: Point) -> Option<Hit> {
        if let Some((i, _)) = self
            .leaf
            .citation_rects()
            .into_iter()
            .find(|(_, rect)| rect.contains(point))
        {
            return Some(Hit::Citation(i));
        }
        self.with_shadow(|layout, origin| {
            link_under(layout, &self.links, point - origin.to_vec2(), |range| {
                self.leaf.shadow_range(range.clone())
            })
        })
        .flatten()
        .map(Hit::Link)
    }

    fn target_of(&self, hit: Hit) -> Option<&Target> {
        match hit {
            Hit::Link(i) => self.links.get(i).map(|l| &l.target),
            Hit::Citation(i) => self.leaf.citations.get(i).map(|c| &c.target),
        }
    }

    /// Bounding rectangle of `hit` in window coordinates, for anchoring a
    /// hover preview card directly under the link or citation pill.
    fn hit_rect(&self, hit: Hit, fallback_point: Point) -> Rect {
        let view_origin = self.id.get_visual_origin().to_vec2();
        let local = match hit {
            Hit::Citation(i) => self
                .leaf
                .citation_rects()
                .into_iter()
                .find(|(idx, _)| *idx == i)
                .map(|(_, rect)| rect),
            Hit::Link(i) => self.links.get(i).and_then(|link| {
                self.with_shadow(|layout, origin| {
                    let range = self.leaf.shadow_range(link.range.clone());
                    let selection = layout.selection_from_byte_range(range.start, range.end);
                    let mut first: Option<Rect> = None;
                    let mut containing: Option<Rect> = None;
                    layout.selection_geometry_with_line_metrics(&selection, |x0, y0, x1, y1| {
                        let rect = Rect::new(x0, y0, x1, y1) + origin.to_vec2();
                        if first.is_none() {
                            first = Some(rect);
                        }
                        if rect.contains(fallback_point) {
                            containing = Some(rect);
                        }
                    });
                    containing.or(first)
                })
                .flatten()
            }),
        };
        match local {
            Some(rect) => rect + view_origin,
            None => {
                let p = fallback_point + view_origin;
                Rect::new(p.x, p.y, p.x, p.y + 14.0)
            }
        }
    }
}

/// The width the rich text view laid its text out for: that of the leaf
/// taffy node it measures the text in, which is narrower than the view
/// when a single word is wider than the column, since a flex item's
/// minimum is its content. The painted lines break at this width, so
/// this is the width the shadow must break at.
fn text_width(rich_text: ViewId) -> Option<f32> {
    let taffy = rich_text.taffy();
    let taffy = taffy.borrow();
    let leaf = *taffy.children(rich_text.taffy_node()).ok()?.first()?;
    Some(taffy.layout(leaf).ok()?.content_box_width())
}

/// `text` wrapped at `width` the way the rich text view wraps it: only
/// when it does not fit.
fn layout_at(text: &str, attrs: AttrsList, width: f32) -> TextLayout {
    let mut layout = TextLayout::new();
    layout.set_text_wrap_mode(TextWrapMode::Wrap);
    layout.set_overflow_wrap(OverflowWrap::Normal);
    layout.set_text(text, attrs, None);
    if layout.size().width as f32 > width {
        layout.set_size(width, f32::MAX);
    }
    layout
}

/// What a line cut short ends with, as floem draws it.
const ELLIPSIS: &str = "...";

/// `text` on one line at `width` the way the rich text view lays it out
/// with an ellipsis, and the bytes of it kept when it does not fit: the
/// glyphs up to the width less the ellipsis's, then the ellipsis.
fn line_at(text: &str, attrs: AttrsList, width: f32) -> (TextLayout, Option<usize>) {
    let line = |text: &str| {
        let mut layout = TextLayout::new();
        layout.set_text_wrap_mode(TextWrapMode::NoWrap);
        layout.set_text(text, attrs.clone(), None);
        layout
    };
    let whole = line(text);
    if whole.size().width as f32 <= width {
        return (whole, None);
    }
    let room = width - line(ELLIPSIS).size().width as f32;
    let cut = whole
        .hit_test(Point::new(f64::from(room), 0.0))
        .map_or(0, |cursor| byte_of(&whole, cursor));
    let shown = if cut == 0 {
        String::new()
    } else {
        format!("{}{ELLIPSIS}", &text[..cut])
    };
    (line(&shown), Some(cut))
}

/// Which of `links` is drawn under `point`, in the layout's coordinates.
/// A link that wraps is several rectangles; the point must be inside one,
/// not merely nearest to it.
/// `shadow` says where a link's bytes are in the layout.
fn link_under(
    layout: &TextLayout,
    links: &[Link],
    point: Point,
    shadow: impl Fn(&Range<usize>) -> Range<usize>,
) -> Option<usize> {
    links.iter().position(|link| {
        let range = shadow(&link.range);
        let selection = layout.selection_from_byte_range(range.start, range.end);
        let mut hit = false;
        layout.selection_geometry_with_line_metrics(&selection, |x0, y0, x1, y1| {
            hit |= Rect::new(x0, y0, x1, y1).contains(point);
        });
        hit
    })
}

/// floem's selection around a parley one. floem makes its own from a
/// pair of cursors alone, which forgets that a selection began as a word
/// and grows by words; a collapsed one is made and the parley selection
/// put in it.
fn wrap(layout: &TextLayout, selection: Selection) -> TextSelection {
    let mut wrapped = layout.collapsed_selection(selection.anchor());
    *wrapped = selection;
    wrapped
}

/// Whether `key` is the copy shortcut.
fn is_copy(key: &KeyboardEvent) -> bool {
    key.state == KeyState::Down && key.modifiers == OS_MOD && key.code == Code::KeyC
}

/// Whether `key` is the select-all shortcut.
fn is_select_all(key: &KeyboardEvent) -> bool {
    key.state == KeyState::Down && key.modifiers == OS_MOD && key.code == Code::KeyA
}

impl LinkedText {
    fn set_hovered(&mut self, hit: Option<Hit>) {
        let prev = self.hovered.get_untracked();
        if prev != hit {
            self.hovered.set(hit);
            if let Some(shared) = self.shared_citation {
                match hit {
                    Some(Hit::Citation(i)) => {
                        if let Some(cite) = self.leaf.citations.get(i) {
                            shared.set(Some(cite.number));
                        }
                    }
                    _ => {
                        if let Some(Hit::Citation(prev_i)) = prev {
                            if let Some(cite) = self.leaf.citations.get(prev_i) {
                                if shared.get_untracked() == Some(cite.number) {
                                    shared.set(None);
                                }
                            }
                        }
                    }
                }
            }
            self.id.request_paint();
        }
    }

    /// Cancel pending tip timers and close any plain tip or rich preview
    /// card owned by this view immediately.
    fn dismiss_tip(&mut self) {
        self.pending_prefetch = None;
        self.pending_tip = None;
        if let Some(overlay) = self.tip.borrow_mut().take() {
            remove_overlay(overlay);
        }
        link_preview::close_if_owner(self.id);
    }

    /// Cancel pending tip timers and plain tip, and start the grace period
    /// on any open rich preview card so the pointer can cross into it.
    fn leave_tip(&mut self) {
        self.pending_prefetch = None;
        self.pending_tip = None;
        if let Some(overlay) = self.tip.borrow_mut().take() {
            remove_overlay(overlay);
        }
        link_preview::trigger_left(self.id);
    }

    /// The selection, while there is one with something in it and it is
    /// this view's alone.
    fn selection(&self) -> Option<TextSelection> {
        if !self.spread.is_empty() {
            return None;
        }
        match self.selecting {
            Selecting::Dragging(selection) | Selecting::Done(selection)
                if !selection.is_collapsed() =>
            {
                Some(selection)
            }
            _ => None,
        }
    }

    fn selected_range(&self) -> Option<Range<usize>> {
        let selection = self.selection()?;
        let range = self.with_shadow(|layout, _| layout.selection_text_range(&selection))?;
        Some(self.leaf.text_range(range))
    }

    /// The visible part of the selection in window coordinates, including
    /// the other paragraphs of a drag in either direction.
    fn selection_rect(&self) -> Option<Rect> {
        let visible = |id: ViewId, range: Range<usize>| {
            let clip = id.get_visual_rect();
            if range.is_empty() || clip.is_zero_area() {
                return None;
            }
            let local = range_rect(id, range)?;
            let rect = id
                .get_visual_transform()
                .transform_rect_bbox(local)
                .intersect(clip);
            (!rect.is_zero_area()).then_some(rect)
        };
        if self.spread.is_empty() {
            return visible(self.id, self.selected_range()?);
        }
        self.spread
            .iter()
            .filter_map(|&id| {
                let (owner, range) = leaf(id)?.taken.borrow().clone()?;
                (owner == self.id).then(|| visible(id, range))?
            })
            .reduce(|a, b| a.union(b))
    }

    /// Copy lets Markdown runs supply their own formatting. For quoting
    /// and plain text infer tabs and line breaks from the layout.
    fn selected_text(&self, purpose: SelectionFor) -> Option<String> {
        let mut out = String::new();
        let mut above: Option<Rect> = None;
        let mut append = |leaf: &Leaf, range: Range<usize>| {
            if let (SelectionFor::Clipboard, Some(copy)) = (purpose, leaf.copy_range.get()) {
                copy(
                    &mut out,
                    SelectedRun {
                        text: &leaf.text,
                        range,
                        across_runs: !self.spread.is_empty(),
                    },
                );
                return;
            }
            let rect = leaf.id.get_visual_rect_no_clip();
            if let Some(above) = above {
                out.push_str(if rect.y0 < above.y1 && rect.x0 >= above.x1 {
                    "\t"
                } else if rect.y0 - above.y1 > 1.0 {
                    "\n\n"
                } else {
                    "\n"
                });
            }
            out.push_str(&leaf.copied(range));
            above = Some(rect);
        };
        if self.spread.is_empty() {
            append(&self.leaf, self.selected_range()?);
        } else {
            for leaf in self.spread.iter().filter_map(|id| leaf(*id)) {
                if let Some((owner, range)) = leaf.taken.borrow().as_ref() {
                    // Empty table cells still contribute column separators.
                    if *owner == self.id
                        && (!range.is_empty()
                            || (purpose == SelectionFor::Clipboard && leaf.text.is_empty()))
                    {
                        append(&leaf, range.clone());
                    }
                }
            }
        }
        (!out.is_empty()).then_some(out)
    }

    fn copy_selection(&self) -> bool {
        let Some(text) = self.selected_text(SelectionFor::Clipboard) else {
            return false;
        };
        copy_to_clipboard(text);
        true
    }

    /// Tells [`selected_under`] what this view has selected now: its text,
    /// or nothing where the selection it had is gone.
    fn publish(&self) {
        self.leaf.dismiss_quote_button();
        let text = self.selected_text(SelectionFor::Quote);
        let button = text
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .and_then(|_| quote_of(self.id))
            .and_then(|hook| {
                self.selection_rect()
                    .map(|rect| quote_button(self.id, rect, hook))
            });
        self.leaf.quote_button.set(button);
        SELECTED.with_borrow_mut(|selected| match text {
            Some(text) => *selected = Some((self.id, text)),
            None if selected
                .as_ref()
                .is_some_and(|(owner, _)| *owner == self.id) =>
            {
                *selected = None
            }
            None => {}
        });
    }

    /// Lets the selection go, if there is one; whether there was.
    fn drop_selection(&mut self) -> bool {
        if self.selecting == Selecting::None && self.spread.is_empty() {
            return false;
        }
        self.selecting = Selecting::None;
        self.release();
        self.publish();
        self.leaf.release_shadow_if_idle(false);
        true
    }

    /// Takes back what a drag from here took of the passage.
    fn release(&mut self) {
        for leaf in self.spread.drain(..).filter_map(leaf) {
            let mut taken = leaf.taken.borrow_mut();
            if taken.as_ref().is_some_and(|(owner, _)| *owner == self.id) {
                *taken = None;
                drop(taken);
                leaf.release_shadow_if_idle(false);
            }
        }
    }

    /// What a drag from here takes of the passage with the pointer at
    /// `point`, in this view's coordinates: each view from this one to
    /// the one the pointer is over, or the last one above it, with the
    /// bytes taken of it. None when that view is this one.
    fn reach(&self, point: Point) -> Option<Vec<(Rc<Leaf>, Range<usize>)>> {
        let mut leaves = Vec::new();
        leaves_under(passage_of(self.id)?, &mut leaves);
        let me = leaves.iter().position(|leaf| leaf.id == self.id)?;
        let at = self.id.get_visual_transform() * point;
        let rects: Vec<Rect> = leaves
            .iter()
            .map(|leaf| leaf.id.get_visual_rect_no_clip())
            .collect();
        // The view in the pointer's row nearest it, or the last above.
        let beside = |rect: &Rect| {
            if at.x < rect.x0 {
                rect.x0 - at.x
            } else {
                (at.x - rect.x1).max(0.0)
            }
        };
        let target = rects
            .iter()
            .enumerate()
            .filter(|(_, rect)| rect.y0 <= at.y && at.y <= rect.y1)
            .min_by(|(_, a), (_, b)| beside(a).total_cmp(&beside(b)))
            .map(|(i, _)| i)
            .or_else(|| rects.iter().rposition(|rect| rect.y0 <= at.y))
            .unwrap_or(0);
        if target == me {
            return None;
        }
        let forward = target > me;
        let index = leaves[target].reached(at, self.unit, forward)?;
        let (lo, hi) = (me.min(target), me.max(target));
        Some(
            leaves
                .drain(lo..=hi)
                .enumerate()
                .map(|(i, leaf)| {
                    let len = leaf.text.len();
                    let range = match (lo + i, forward) {
                        (i, true) if i == me => self.origin.start..len,
                        (i, false) if i == me => 0..self.origin.end,
                        (i, true) if i == target => 0..index,
                        (i, false) if i == target => index..len,
                        _ => 0..len,
                    };
                    (leaf, range)
                })
                .collect(),
        )
    }

    /// Select all selectable text in this view's passage, or all of this
    /// view's own text when it is not in one. Returns whether anything was
    /// selected.
    fn select_all(&mut self) -> bool {
        if !self.props.selectable() {
            return false;
        }
        if let Some(passage) = passage_of(self.id) {
            let mut leaves = Vec::new();
            leaves_under(passage, &mut leaves);
            if leaves.len() > 1 {
                let reach: Vec<(Rc<Leaf>, Range<usize>)> = leaves
                    .into_iter()
                    .map(|leaf| {
                        let len = leaf.text.len();
                        (leaf, 0..len)
                    })
                    .collect();
                if !reach.iter().any(|(_, range)| !range.is_empty()) {
                    return false;
                }
                self.selecting = Selecting::None;
                self.spread_over(reach);
                self.publish();
                return true;
            }
        }
        let len = self.leaf.text.len();
        if len == 0 {
            return false;
        }
        let Some(all) = self.with_shadow(|layout, _| {
            let shown = self.leaf.shadow_range(0..len);
            layout.selection_from_byte_range(shown.start, shown.end)
        }) else {
            return false;
        };
        self.release();
        self.selecting = Selecting::Done(all);
        self.publish();
        true
    }

    /// Takes `reach` for a drag from here, handing back what the last
    /// move took.
    fn spread_over(&mut self, reach: Vec<(Rc<Leaf>, Range<usize>)>) {
        self.release();
        for (leaf, range) in reach {
            *leaf.taken.borrow_mut() = Some((self.id, range));
            self.spread.push(leaf.id);
        }
    }

    /// Whether the primary button is down for a selection, armed or drawn.
    fn dragging(&self) -> bool {
        matches!(
            self.selecting,
            Selecting::Armed { .. } | Selecting::Dragging(_)
        )
    }

    /// The primary button down at `point`, off any link, for the `count`th
    /// click in a row: one arms a drag from the nearest glyph edge, two
    /// takes the word there, and three or more the whole text, and a drag
    /// on grows by glyphs, words or whole texts to match. Whatever
    /// it begins, the pointer is captured so the drag and the release
    /// reach here wherever they land.
    fn press(&mut self, point: Point, count: u8, pointer: Option<PointerId>) {
        let len = self.leaf.text.len();
        let leaf = &self.leaf;
        let next = self
            .with_shadow(|layout, child| {
                let at = point - child.to_vec2();
                match count {
                    0 | 1 => layout.hit_test(at).map(|from| {
                        let byte = leaf.text_byte(byte_of(layout, from));
                        let armed = Selecting::Armed {
                            origin: point,
                            from,
                        };
                        (armed, byte..byte, Unit::Glyph)
                    }),
                    2 => {
                        TextLayout::clear_selection_geometry_cache();
                        let word = wrap(
                            layout,
                            Selection::word_from_point(
                                layout.parley_layout(),
                                at.x as f32,
                                at.y as f32,
                            ),
                        );
                        let bytes = leaf.text_range(layout.selection_text_range(&word));
                        Some((Selecting::Dragging(word), bytes, Unit::Word))
                    }
                    _ => {
                        TextLayout::clear_selection_geometry_cache();
                        let shown = leaf.shadow_range(0..len);
                        let all = layout.selection_from_byte_range(shown.start, shown.end);
                        Some((Selecting::Dragging(all), 0..len, Unit::Whole))
                    }
                }
            })
            .flatten();
        let Some((next, origin, unit)) = next else {
            return;
        };
        self.selecting = next;
        self.origin = origin;
        self.unit = unit;
        if let Some(pointer) = pointer {
            self.id.set_pointer_capture(pointer);
        }
        if self.selection().is_some() {
            self.id.request_focus();
        }
    }

    /// The pointer at `point` with the button down: from armed, past the
    /// slop, a selection from the pressed glyph edge to the one under the
    /// pointer; from there on, the far end follows, into the other views
    /// of the passage when the pointer goes over them.
    fn drag_to(&mut self, point: Point) -> bool {
        if let Selecting::Armed { origin, from } = self.selecting {
            if origin.distance(point) <= DRAG_SLOP {
                return false;
            }
            if let Some(reach) = self.reach(point) {
                // Collapsed at the press, so a drag back into this view
                // runs from there.
                let Some(collapsed) =
                    self.with_shadow(|layout, _| layout.collapsed_selection(from))
                else {
                    return false;
                };
                self.selecting = Selecting::Dragging(collapsed);
                self.spread_over(reach);
                return true;
            }
        }
        if let Selecting::Dragging(_) = self.selecting {
            if let Some(reach) = self.reach(point) {
                self.spread_over(reach);
                return true;
            }
            self.release();
        }
        let next = match self.selecting {
            Selecting::Armed { origin, from } => {
                if origin.distance(point) <= DRAG_SLOP {
                    return false;
                }
                self.with_shadow(|layout, child| {
                    let to = layout.hit_test(point - child.to_vec2())?;
                    Some(layout.begin_selection(from, to))
                })
                .flatten()
            }
            // The whole text stays whole wherever in it the pointer goes.
            Selecting::Dragging(selection) if self.unit == Unit::Whole => Some(selection),
            Selecting::Dragging(selection) => self.with_shadow(|layout, child| {
                let at = point - child.to_vec2();
                wrap(
                    layout,
                    selection.extend_to_point(layout.parley_layout(), at.x as f32, at.y as f32),
                )
            }),
            Selecting::None | Selecting::Done(_) => None,
        };
        let Some(next) = next else {
            return false;
        };
        self.selecting = Selecting::Dragging(next);
        true
    }

    fn handle_pointer(&mut self, event: &PointerEvent, cx: &mut EventCx) -> EventPropagation {
        match event {
            PointerEvent::Move(update) => {
                let point = update.current.logical_point();
                if self.dragging() {
                    // A drag is a selection, not a hover: no link lights
                    // up or offers its tip under it.
                    let began = matches!(self.selecting, Selecting::Armed { .. });
                    if self.drag_to(point) {
                        if began {
                            self.id.request_focus();
                        }
                        cx.window_state.request_paint(self.id);
                    }
                    return EventPropagation::Continue;
                }
                let hit = if self.links.is_empty() && self.leaf.citations.is_empty() {
                    None
                } else {
                    self.hit_at(point)
                };
                let prev = self.hovered.get();
                if hit != prev {
                    match hit {
                        None => self.leave_tip(),
                        Some(h) => {
                            let kept = self
                                .target_of(h)
                                .is_some_and(|t| link_preview::trigger_entered(self.id, t));
                            if !kept {
                                self.dismiss_tip();
                            }
                        }
                    }
                    self.set_hovered(hit);
                    cx.window_state.request_paint(self.id);
                }
                if let Some(hit) = hit {
                    let already_open = self
                        .target_of(hit)
                        .is_some_and(|t| link_preview::trigger_entered(self.id, t));
                    if !already_open && self.tip.borrow().is_none() {
                        // Prefetch local code snippets slightly ahead of
                        // opening so disk reads finish before the card shows.
                        if self.pending_prefetch.is_none_or(|(h, _)| h != hit) {
                            let id = self.id;
                            let token = exec_after(link_preview::CODE_PREFETCH, move |token| {
                                id.update_state(TipTimer::Prefetch(token));
                            });
                            self.pending_prefetch = Some((hit, token));
                        }
                        // The tip or preview card appears once the pointer
                        // has rested on the link; every move resets the wait.
                        if let Some((_, _, old_token)) = self.pending_tip.take() {
                            old_token.cancel();
                        }
                        let id = self.id;
                        let token = exec_after(TIP_DELAY, move |token| {
                            id.update_state(TipTimer::Open(token));
                        });
                        self.pending_tip = Some((hit, point, token));
                    }
                }
                EventPropagation::Continue
            }
            PointerEvent::Down(PointerButtonEvent {
                button,
                state,
                pointer,
            }) => {
                self.dismiss_tip();
                if *button == Some(PointerButton::Secondary) {
                    let point = state.logical_point();
                    let target = self.hit_at(point).and_then(|hit| self.target_of(hit));
                    let selectable = self.props.selectable();
                    let has_text = selectable
                        && (!self.leaf.text.is_empty()
                            || passage_of(self.id).is_some_and(|passage| {
                                let mut leaves = Vec::new();
                                leaves_under(passage, &mut leaves);
                                leaves.iter().any(|leaf| !leaf.text.is_empty())
                            }));
                    let Some(menu) =
                        text_menu(self.id, target, selectable, has_text, Some(self.id))
                    else {
                        return EventPropagation::Continue;
                    };
                    self.set_hovered(None);
                    let at = cx.world_transform.inverse() * point;
                    open_at(cx, self.id, at, menu);
                    return EventPropagation::Stop;
                }
                if *button != Some(PointerButton::Primary) {
                    return EventPropagation::Continue;
                }
                // Any press clears what was selected, as in a browser.
                self.selecting = Selecting::None;
                self.release();
                self.publish();
                cx.window_state.request_paint(self.id);
                let point = state.logical_point();
                self.pressed = self.hit_at(point);
                if self.pressed.is_some() {
                    return EventPropagation::Stop;
                }
                if self.props.selectable() {
                    self.press(point, state.count, pointer.pointer_id);
                }
                EventPropagation::Continue
            }
            PointerEvent::Up(PointerButtonEvent { button, state, .. }) => {
                let pressed = self.pressed.take();
                if *button != Some(PointerButton::Primary) {
                    return EventPropagation::Continue;
                }
                self.selecting = match self.selecting {
                    Selecting::Dragging(selection) if !selection.is_collapsed() => {
                        Selecting::Done(selection)
                    }
                    Selecting::Done(selection) => Selecting::Done(selection),
                    Selecting::None | Selecting::Armed { .. } | Selecting::Dragging(_) => {
                        Selecting::None
                    }
                };
                if !self.spread.is_empty() {
                    // What the drag took stands on its own.
                    self.selecting = Selecting::None;
                }
                self.publish();
                cx.window_state.request_paint(self.id);
                match pressed {
                    Some(hit) if self.hit_at(state.logical_point()) == Some(hit) => {
                        if let Some(target) = self.target_of(hit) {
                            target.click(cx);
                        }
                        EventPropagation::Stop
                    }
                    _ => EventPropagation::Continue,
                }
            }
            PointerEvent::Leave(_) => {
                self.leave_tip();
                self.pressed = None;
                self.set_hovered(None);
                self.leaf.release_shadow_if_idle(
                    self.selecting != Selecting::None || !self.spread.is_empty(),
                );
                EventPropagation::Continue
            }
            PointerEvent::Cancel(_) => {
                self.dismiss_tip();
                self.pressed = None;
                self.set_hovered(None);
                if self.dragging() {
                    self.selecting = Selecting::None;
                    self.release();
                    self.publish();
                    cx.window_state.request_paint(self.id);
                }
                self.leaf.release_shadow_if_idle(
                    self.selecting != Selecting::None || !self.spread.is_empty(),
                );
                EventPropagation::Continue
            }
            PointerEvent::Scroll(_) | PointerEvent::Gesture(_) => {
                self.dismiss_tip();
                EventPropagation::Continue
            }
            PointerEvent::Enter(_) => EventPropagation::Continue,
        }
    }
}

impl View for LinkedText {
    fn id(&self) -> ViewId {
        self.id
    }

    fn debug_name(&self) -> std::borrow::Cow<'static, str> {
        "LinkedText".into()
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        // What the find bar found goes down first, then the selection,
        // under the rules and the glyphs. Skip building the shadow layout
        // completely when there are no active find hits in this leaf.
        let has_found = !self.leaf.found.borrow().0.is_empty();
        if has_found {
            let found = self
                .with_shadow(|layout, origin| {
                    let (ranges, current) = &*self.leaf.found.borrow();
                    let mut rects = Vec::new();
                    for (i, range) in ranges.iter().enumerate() {
                        let range = self.leaf.shadow_range(range.clone());
                        let color = if Some(i) == *current {
                            theme::find_current_bg()
                        } else {
                            theme::find_match_bg()
                        };
                        let selection = layout.selection_from_byte_range(range.start, range.end);
                        layout.selection_geometry_with_line_metrics(
                            &selection,
                            |x0, y0, x1, y1| {
                                rects.push((Rect::new(x0, y0, x1, y1) + origin.to_vec2(), color));
                            },
                        );
                    }
                    rects
                })
                .unwrap_or_default();
            for (rect, color) in found {
                cx.fill(&rect, color, 0.0);
            }
        } else if self.leaf.one_line {
            // Single-line ellipsized text keeps its cut point current for
            // ellipsis selection and copy semantics without pinning a full
            // duplicate shadow TextLayout.
            self.leaf.refresh_cut();
        }
        // The selection: this view's own, or what a drag from another
        // took of it.
        let taken = self.leaf.taken.borrow().clone();
        let taken = taken.and_then(|(owner, range)| {
            (!range.is_empty() && selection_active(owner, cx.window_state)).then_some(range)
        });
        let selection = match taken {
            Some(range) => self.with_shadow(|layout, _| {
                let range = self.leaf.shadow_range(range);
                layout.selection_from_byte_range(range.start, range.end)
            }),
            None => self
                .selection()
                .filter(|_| selection_active(self.id, cx.window_state)),
        };
        let formulas = self.leaf.formula_rects();
        let citations = self.leaf.citation_rects();
        if let Some(selection) = selection {
            let (mut rects, range) = self
                .with_shadow(|layout, origin| {
                    let mut rects = Vec::new();
                    layout.selection_geometry_with_line_metrics(&selection, |x0, y0, x1, y1| {
                        rects.push(Rect::new(x0, y0, x1, y1) + origin.to_vec2());
                    });
                    (
                        rects,
                        self.leaf
                            .text_range(layout.selection_text_range(&selection)),
                    )
                })
                .unwrap_or_default();
            // A formula or citation pill has no glyphs to be selected; it is
            // shaded whole when the selection takes it.
            rects.extend(
                formulas
                    .iter()
                    .filter(|(i, _)| self.leaf.takes(&range, self.leaf.formulas[*i].index))
                    .map(|(_, rect)| *rect),
            );
            rects.extend(
                citations
                    .iter()
                    .filter(|(i, _)| self.leaf.takes(&range, self.leaf.citations[*i].index))
                    .map(|(_, rect)| *rect),
            );
            for rect in rects {
                cx.fill(&rect, theme::selection_bg(), 0.0);
            }
        }
        for (i, rect) in &formulas {
            let inline = &self.leaf.formulas[*i];
            inline.formula.draw(cx, *rect, (inline.ink)());
        }
        let active_citation = self
            .hovered
            .get_untracked()
            .and_then(|hit| match hit {
                Hit::Citation(i) => self.leaf.citations.get(i).map(|c| c.number),
                Hit::Link(_) => None,
            })
            .or_else(|| self.shared_citation.and_then(|s| s.get_untracked()));
        for (i, rect) in &citations {
            let cite = &self.leaf.citations[*i];
            let on = active_citation == Some(cite.number);
            draw_citation_pill(cx, *rect, cite.number, cite.font_size, on);
        }
        let drawn: Vec<Rect> = formulas.into_iter().map(|(_, rect)| rect).collect();
        if drawn != self.painted {
            self.painted = drawn;
            self.id.request_paint();
        }
        // The link under the pointer is underlined in its own colour, as
        // a browser underlines one on hover.
        let underline: Vec<Strike> = self
            .hovered
            .get_untracked()
            .and_then(|hit| match hit {
                Hit::Link(i) => self.links.get(i),
                Hit::Citation(_) => None,
            })
            .map(|link| {
                let ink = self
                    .leaf
                    .attrs
                    .borrow()
                    .get_span(link.range.start)
                    .get_color();
                vec![(
                    self.leaf.shadow_range(link.range.clone()),
                    ink.unwrap_or(theme::link()),
                )]
            })
            .unwrap_or_default();
        let strikes: Vec<Strike> = self
            .leaf
            .strikes
            .borrow()
            .iter()
            .map(|(range, color)| (self.leaf.shadow_range(range.clone()), *color))
            .collect();
        if strikes.is_empty() && underline.is_empty() {
            return;
        }
        let len = self.leaf.shadow_range(0..self.leaf.text.len()).end;
        let rules = self
            .with_shadow(|layout, origin| {
                let mut out = rules(layout, len, &strikes, Rule::Strike);
                out.extend(rules(layout, len, &underline, Rule::Underline));
                out.into_iter()
                    .map(|(rule, color)| (rule + origin.to_vec2(), color))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for (rule, color) in rules {
            cx.fill(&rule, color, 0.0);
        }
    }

    fn update(&mut self, cx: &mut UpdateCx, state: Box<dyn std::any::Any>) {
        if state.is::<Cleared>() {
            if self.drop_selection() {
                cx.window_state.request_paint(self.id);
            }
            return;
        }
        if state.is::<CopySelection>() {
            self.copy_selection();
            return;
        }
        if state.is::<SelectAll>() {
            if self.select_all() {
                cx.window_state.request_paint(self.id);
                for &id in &self.spread {
                    cx.window_state.request_paint(id);
                }
            }
            return;
        }
        if state.is::<Released>() {
            if !selection_active(self.id, cx.window_state) {
                self.drop_selection();
                cx.window_state.request_paint(self.id);
            }
            return;
        }
        let Ok(timer) = state.downcast::<TipTimer>() else {
            return;
        };
        match *timer {
            TipTimer::Prefetch(token) => {
                let Some((hit, pending)) = self.pending_prefetch else {
                    return;
                };
                if pending != token {
                    return;
                }
                self.pending_prefetch = None;
                if let Some(target) = self.target_of(hit) {
                    link_preview::prefetch_if_local(target);
                }
            }
            TipTimer::Open(token) => {
                let Some((hit, point, pending)) = self.pending_tip else {
                    return;
                };
                if pending != token {
                    return;
                }
                self.pending_tip = None;
                let Some(target) = self.target_of(hit).cloned() else {
                    return;
                };
                let rect = self.hit_rect(hit, point);
                if link_preview::open_for_target(
                    self.id,
                    rect,
                    &target,
                    self.app_state.as_deref().copied(),
                ) {
                    return;
                }
                let text = target_tip(&target);
                let at = self.id.get_visual_origin() + point.to_vec2() + (0.0, 14.0);
                let overlay = add_overlay(
                    within_window(tip_body(move || text.clone()))
                        .style(move |s| s.inset_left(at.x).inset_top(at.y)),
                );
                overlay.set_style_parent(self.id);
                *self.tip.borrow_mut() = Some(overlay);
            }
        }
    }

    fn style_pass(&mut self, cx: &mut floem::context::StyleCx<'_>) {
        if self.props.read(cx) {
            self.leaf.selectable.set(self.props.selectable());
        }
        if !self.props.selectable()
            && (self.selecting != Selecting::None || !self.spread.is_empty())
        {
            self.selecting = Selecting::None;
            self.release();
            self.publish();
            cx.window_state.request_paint(self.id);
        }
        if self.id.is_hidden() {
            self.dismiss_tip();
            self.leaf.dismiss_quote_button();
        }
    }

    /// Pointer events are for the wrapped text; they are read here on the
    /// way down so the text itself need know nothing about links.
    fn event_capture(&mut self, cx: &mut EventCx) -> EventPropagation {
        match &cx.event {
            Event::Pointer(pointer) => {
                let pointer = pointer.clone();
                self.handle_pointer(&pointer, cx)
            }
            Event::Key(_) => {
                self.dismiss_tip();
                EventPropagation::Continue
            }
            _ => EventPropagation::Continue,
        }
    }

    /// Leaving is told to each view the pointer was over, this one
    /// included, and only to it: there is no capture pass for it. The
    /// same goes for a pointer over this view's own padding or border,
    /// where it is the target, so a move off the text onto a quote's
    /// gutter is seen too, and for the pointer while this view holds it
    /// for a drag. The focus and the keys come here as well: a selection
    /// lasts while this view has the focus, and Cmd-C copies it.
    fn event(&mut self, cx: &mut EventCx) -> EventPropagation {
        match &cx.event {
            Event::Pointer(pointer) => {
                let own = cx.phase == Phase::Target;
                if own || matches!(pointer, PointerEvent::Leave(_) | PointerEvent::Cancel(_)) {
                    let pointer = pointer.clone();
                    return self.handle_pointer(&pointer, cx);
                }
            }
            Event::Focus(FocusEvent::Lost) => {
                if held(self.id) {
                    self.leaf.dismiss_quote_button();
                } else if !selection_active(self.id, cx.window_state) && self.drop_selection() {
                    cx.window_state.request_paint(self.id);
                }
            }
            Event::Key(key)
                if key.state == KeyState::Down
                    && key.code == Code::Escape
                    && self.leaf.quote_button.get().is_some() =>
            {
                self.leaf.dismiss_quote_button();
                return EventPropagation::Stop;
            }
            Event::Key(key) if cx.phase == Phase::Target && is_copy(key) => {
                if self.copy_selection() {
                    return EventPropagation::Stop;
                }
            }
            Event::Key(key)
                if cx.phase == Phase::Target
                    && is_select_all(key)
                    && self.props.selectable()
                    && self.select_all() =>
            {
                cx.window_state.request_paint(self.id);
                for &id in &self.spread {
                    cx.window_state.request_paint(id);
                }
                return EventPropagation::Stop;
            }
            _ => {}
        }
        EventPropagation::Continue
    }
}

/// Paint a citation's rounded pill and its centred number: quiet grey at
/// rest, filled blue with light/dark canvas ink while the pill or its
/// reference row is under the pointer.
fn draw_citation_pill(cx: &mut PaintCx, rect: Rect, number: usize, font_size: f32, on: bool) {
    if rect.is_zero_area() {
        return;
    }
    let bg = if on {
        theme::link()
    } else {
        theme::fg().with_alpha(0.11)
    };
    let fg = if on {
        theme::canvas()
    } else {
        theme::fg_muted()
    };
    cx.fill(&rect.to_rounded_rect(rect.height() / 2.0), bg, 0.0);
    type PillLayoutKey = (usize, u32, [u8; 4]);
    thread_local! {
        static PILL_LAYOUTS: RefCell<HashMap<PillLayoutKey, TextLayout>> =
            RefCell::new(HashMap::new());
    }
    let key = (number, font_size.to_bits(), fg.to_rgba8().to_u8_array());
    PILL_LAYOUTS.with_borrow_mut(|cache| {
        if !cache.contains_key(&key) {
            if cache.len() >= 128 {
                cache.clear();
            }
            let attrs = AttrsList::new(
                Attrs::new()
                    .color(fg)
                    .font_size(font_size)
                    .weight(theme::weight_strong())
                    .family(theme::font_families()),
            );
            let mut layout = TextLayout::new();
            layout.set_text(&number.to_string(), attrs, None);
            cache.insert(key, layout);
        }
        let layout = cache.get(&key).expect("pill layout cached");
        let size = layout.size();
        let pos = Point::new(
            rect.x0 + (rect.width() - size.width) / 2.0,
            rect.y0 + (rect.height() - size.height) / 2.0,
        );
        layout.draw(cx, pos);
    });
}

/// One rule per run of glyphs a strike crosses, at that run's strikeout
/// or underline position and thickness, as `rule` says, so a code span
/// keeps its own rule and a line that wraps gets one rule per visual
/// line. A break's own cluster and the whitespace hanging off a line's
/// end carry no rule.
fn rules(layout: &TextLayout, len: usize, strikes: &[Strike], rule: Rule) -> Vec<(Rect, Color)> {
    let mut out = Vec::new();
    for line in layout.parley_layout().lines() {
        let baseline = line.metrics().baseline;
        // Runs sit one after another along the line from its alignment
        // offset; nothing here lays out an inline box between them.
        let mut next = line.metrics().offset;
        for run in line.runs() {
            let start = next;
            next += run.advance();
            let covered = run.text_range();
            let metrics = run.metrics();
            let (offset, size) = match rule {
                Rule::Strike => (metrics.strikethrough_offset, metrics.strikethrough_size),
                Rule::Underline => (metrics.underline_offset, metrics.underline_size),
            };
            let top = baseline - offset;
            let thickness = size.max(1.0) as f64;
            for (range, color) in strikes {
                let lo = range.start.max(covered.start);
                let hi = range.end.min(covered.end).min(len);
                if lo >= hi {
                    continue;
                }
                // The clusters of this run inside the strike, by their
                // drawn positions.
                let mut x = start;
                let mut extent: Option<(f32, f32)> = None;
                for cluster in run.visual_clusters() {
                    let advance = cluster.advance();
                    let text = cluster.text_range();
                    let inside = text.start < hi && text.end > lo;
                    let hanging = cluster.is_hard_line_break()
                        || (cluster.is_space_or_nbsp() && cluster.is_end_of_line());
                    if inside && !hanging && advance > 0.0 {
                        extent = Some(match extent {
                            Some((x0, x1)) => (x0.min(x), x1.max(x + advance)),
                            None => (x, x + advance),
                        });
                    }
                    x += advance;
                }
                if let Some((x0, x1)) = extent {
                    out.push((
                        Rect::new(x0 as f64, top as f64, x1 as f64, top as f64 + thickness),
                        *color,
                    ));
                }
            }
        }
    }
    out
}

/// A point on each link of the linked text `id`, left to right along its
/// first line, found as a reader finds one: where the pointer turns into
/// a hand. The pointer is left off the text.
#[cfg(test)]
pub(crate) fn links_on_first_line(
    harness: &mut floem::headless::HeadlessHarness,
    id: ViewId,
) -> Vec<Point> {
    use floem::style::Cursor as CursorProp;
    let run = id.get_visual_rect();
    let y = run.y0 + 8.0;
    let mut out = Vec::new();
    let mut on = false;
    let mut x = run.x0 + 1.0;
    while x < run.x1 {
        harness.pointer_move(x, y);
        harness.recompute_styles();
        let hand = harness.get_computed_style(id).get(CursorProp) == Some(CursorStyle::Pointer);
        if hand && !on {
            out.push(Point::new(x + 3.0, y));
        }
        on = hand;
        x += 2.0;
    }
    harness.pointer_move(run.x1 + 10.0, run.y1 + 10.0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use floem::text::{Attrs, FamilyOwned, LineHeightValue};

    /// The link under `point` in a layout of the whole text.
    fn link_under_whole(layout: &TextLayout, links: &[Link], point: Point) -> Option<usize> {
        link_under(layout, links, point, Range::clone)
    }

    fn links(text: &str, needle: &str, url: &str) -> Vec<Link> {
        let start = text.find(needle).unwrap();
        vec![Link {
            range: start..start + needle.len(),
            target: Target::Url(url.into()),
        }]
    }

    fn line_rects(layout: &TextLayout, link: &Link) -> Vec<Rect> {
        let selection = layout.selection_from_byte_range(link.range.start, link.range.end);
        let mut rects = Vec::new();
        layout.selection_geometry_with_line_metrics(&selection, |x0, y0, x1, y1| {
            rects.push(Rect::new(x0, y0, x1, y1));
        });
        rects
    }

    #[test]
    fn only_a_point_on_the_link_hits_it() {
        let text = "Read the docs at example before deciding.";
        let links = links(text, "docs", "https://example.com/docs");
        let attrs = AttrsList::new(Attrs::new().font_size(14.0));
        let layout = layout_at(text, attrs, 1000.0);
        let rects = line_rects(&layout, &links[0]);
        assert_eq!(rects.len(), 1, "{rects:?}");
        let rect = rects[0];
        assert!(rect.x0 > 0.0 && rect.width() > 0.0, "{rect:?}");
        assert_eq!(link_under_whole(&layout, &links, rect.center()), Some(0));
        // Just left of the link is the word before it, and past the end
        // of the line is nothing, however near the link's last glyph.
        assert_eq!(
            link_under_whole(&layout, &links, Point::new(rect.x0 - 3.0, rect.center().y)),
            None
        );
        assert_eq!(
            link_under_whole(&layout, &links, Point::new(rect.x1 + 3.0, rect.center().y)),
            None
        );
        assert_eq!(
            link_under_whole(&layout, &links, Point::new(900.0, rect.center().y)),
            None
        );
        assert_eq!(
            link_under_whole(&layout, &links, Point::new(rect.center().x, rect.y1 + 40.0)),
            None
        );
    }

    #[test]
    fn a_link_that_wraps_is_hit_on_both_lines() {
        let text = "A sentence that ends in a fairly long link to the documentation site indeed.";
        let links = links(
            text,
            "fairly long link to the documentation site",
            "https://example.com",
        );
        let attrs = AttrsList::new(Attrs::new().font_size(14.0));
        let narrow = layout_at(text, attrs.clone(), 220.0);
        assert!(narrow.visual_line_count() > 1, "the text wraps at 220px");
        let rects = line_rects(&narrow, &links[0]);
        assert!(rects.len() >= 2, "the link spans lines: {rects:?}");
        for rect in &rects {
            assert_eq!(
                link_under_whole(&narrow, &links, rect.center()),
                Some(0),
                "{rect:?}"
            );
        }
        let wide = layout_at(text, attrs, 5000.0);
        assert_eq!(wide.visual_line_count(), 1, "and not when there is room");
    }

    const BLACK: Color = Color::from_rgb8(0, 0, 0);
    const RED: Color = Color::from_rgb8(0xff, 0, 0);

    fn family(stack: &str) -> Vec<FamilyOwned> {
        FamilyOwned::parse_list(stack).collect()
    }

    fn prose(size: f32) -> AttrsList {
        let family = family(crate::theme::FONT_STACK);
        AttrsList::new(
            Attrs::new()
                .font_size(size)
                .weight(crate::theme::weight_body())
                .family(&family)
                .line_height(LineHeightValue::Normal(crate::theme::PROSE_LINE_HEIGHT)),
        )
    }

    fn one(range: Range<usize>) -> Vec<Strike> {
        vec![(range, BLACK)]
    }

    fn strike_lines(
        text: &str,
        attrs: &AttrsList,
        width: f32,
        strikes: &[Strike],
    ) -> Vec<(Rect, Color)> {
        rules(
            &layout_at(text, attrs.clone(), width),
            text.len(),
            strikes,
            Rule::Strike,
        )
    }

    fn natural_width(text: &str) -> f32 {
        layout_at(text, prose(15.0), 10_000.0).size().width as f32
    }

    #[test]
    fn a_strike_runs_along_its_span_and_sits_inside_the_line() {
        let text = "keep gone keep";
        let lines = strike_lines(text, &prose(15.0), 1000.0, &one(5..9));
        assert_eq!(lines.len(), 1, "{lines:?}");
        let (line, color) = lines[0];
        assert_eq!(color, BLACK);
        // Starts after "keep " and ends before " keep": the words either
        // side are the same width, so the rule is centred in the run.
        let width = natural_width(text) as f64;
        assert!(line.x0 > 0.0 && line.x1 < width, "{line:?} in {width}");
        assert!(
            (line.x0 - (width - line.x1)).abs() < 1.0,
            "{line:?} in {width}"
        );
        // Somewhere in the line's 21px, not on its edge.
        assert!(line.y0 > 0.0 && line.y1 < 21.0, "{line:?}");
        assert!(line.height() >= 1.0, "{line:?}");
    }

    #[test]
    fn an_underline_runs_below_the_strike_and_inside_the_line() {
        let text = "keep link keep";
        let layout = layout_at(text, prose(15.0), 1000.0);
        let strike = rules(&layout, text.len(), &one(5..9), Rule::Strike);
        let under = rules(&layout, text.len(), &one(5..9), Rule::Underline);
        assert_eq!((strike.len(), under.len()), (1, 1), "{strike:?} {under:?}");
        let (strike, under) = (strike[0].0, under[0].0);
        assert_eq!((under.x0, under.x1), (strike.x0, strike.x1));
        assert!(under.y0 > strike.y1, "{under:?} under {strike:?}");
        let height = layout.size().height;
        assert!(
            under.y1 < height && under.height() >= 1.0,
            "{under:?} in {height}"
        );
    }

    #[test]
    fn a_strike_that_wraps_is_one_rule_per_visual_line() {
        let text = "one two three four five six seven eight nine ten";
        let all = 0..text.len();
        let wide = strike_lines(text, &prose(15.0), 10_000.0, &one(all.clone()));
        assert_eq!(wide.len(), 1, "{wide:?}");
        let narrow = strike_lines(text, &prose(15.0), 120.0, &one(all));
        assert!(narrow.len() > 1, "{narrow:?}");
        // Each rule sits lower than the one before, and none hangs into
        // the margin past the words.
        for pair in narrow.windows(2) {
            assert!(pair[1].0.y0 > pair[0].0.y0, "{narrow:?}");
        }
        for (rule, _) in &narrow {
            assert!(rule.x1 <= 120.0, "{narrow:?}");
        }
    }

    #[test]
    fn a_strike_across_a_line_break_stops_at_the_last_letter() {
        // The break is a character of its own; the rule must not run on
        // past "alpha" to where the newline would be.
        let alone = strike_lines("alpha", &prose(15.0), 1000.0, &one(0..5));
        let broken = strike_lines("alpha\nbeta", &prose(15.0), 1000.0, &one(0..10));
        assert_eq!(broken.len(), 2, "{broken:?}");
        assert!(
            (broken[0].0.x1 - alone[0].0.x1).abs() < 0.01,
            "{broken:?} vs {alone:?}"
        );
    }

    #[test]
    fn a_code_span_in_a_struck_run_keeps_its_own_rule_and_colour() {
        let text = "before code after";
        let mut list = prose(15.0);
        let code = family(crate::theme::CODE_FONT_STACK);
        list.add_span(7..11, Attrs::new().font_size(14.0).family(&code).color(RED));
        let strikes = vec![(0..7, BLACK), (7..11, RED), (11..17, BLACK)];
        let lines = strike_lines(text, &list, 1000.0, &strikes);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(lines[1].1, RED);
        // The three rules abut along the line, and the code font's sits
        // at its own height.
        assert!((lines[0].0.x1 - lines[1].0.x0).abs() < 0.01, "{lines:?}");
        assert!((lines[1].0.x1 - lines[2].0.x0).abs() < 0.01, "{lines:?}");
        assert_eq!(lines[0].0.y0, lines[2].0.y0, "{lines:?}");
        assert_ne!(lines[0].0.y0, lines[1].0.y0, "{lines:?}");
    }

    #[test]
    fn a_word_too_wide_for_the_column_is_laid_out_at_its_own_width() {
        // As the rich text view does: the text node grows to the word,
        // so the rules follow the lines the word forces, not the column.
        let word = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let text = format!("{word} bbbbbbbb cccccccc");
        let all = 0..text.len();
        let column = strike_lines(&text, &prose(15.0), 120.0, &one(all.clone()));
        let node = strike_lines(&text, &prose(15.0), natural_width(word) + 1.0, &one(all));
        assert!(column.len() > node.len(), "{column:?} vs {node:?}");
        assert_eq!(node.len(), 2, "{node:?}");
    }

    #[test]
    fn an_empty_strike_draws_nothing_and_one_past_the_end_stops_at_it() {
        let text = "short";
        assert!(strike_lines(text, &prose(15.0), 1000.0, &one(2..2)).is_empty());
        let over = strike_lines(text, &prose(15.0), 1000.0, &one(0..99));
        let whole = strike_lines(text, &prose(15.0), 1000.0, &one(0..5));
        assert_eq!(over, whole);
    }

    mod selecting {
        use super::*;
        use crate::ui::widgets::{copied, opened};
        use crate::ui::OS_MOD;
        use floem::headless::{HeadlessHarness, TestRoot};
        use floem::style::{Cursor as CursorProp, CursorStyle};
        use floem::ui_events::keyboard::{Key, KeyState, KeyboardEvent};
        use floem::ui_events::pointer::{PointerId, PointerInfo, PointerState, PointerType};
        use floem::views::Container;

        const WIDTH: f64 = 1000.0;
        const TEXT: &str = "The quick brown fox jumps over the lazy dog.";

        /// `TEXT` on one line in a column `WIDTH` wide, at the window's
        /// top left, with `links` in it, and the view that carries it.
        /// The column is a button when `selectable` is off.
        fn harness(
            links: Vec<(Range<usize>, Target)>,
            selectable: bool,
        ) -> (HeadlessHarness, ViewId) {
            let root = TestRoot::new();
            let view = Container::new(linked_text(TEXT.into(), links, || {
                (prose(15.0), Vec::new())
            }))
            .style(move |s| s.width(WIDTH).padding(0.0).selectable(selectable));
            let mut harness = HeadlessHarness::new_with_size(root, view, WIDTH, 400.0);
            harness.rebuild();
            harness.paint();
            let id = find(harness.root_id(), "LinkedText").expect("no linked text");
            assert_eq!(id.get_visual_rect().origin(), Point::ZERO);
            copied();
            opened();
            (harness, id)
        }

        fn find(id: ViewId, name: &str) -> Option<ViewId> {
            if id.debug_name() == name {
                return Some(id);
            }
            id.children()
                .into_iter()
                .find_map(|child| find(child, name))
        }

        /// Where the glyphs of `needle` sit, as the shadow lays them out
        /// and so as the window shows them.
        fn glyphs(needle: &str) -> Rect {
            let start = TEXT.find(needle).unwrap();
            let layout = layout_at(TEXT, prose(15.0), WIDTH as f32);
            let link = Link {
                range: start..start + needle.len(),
                target: Target::Url(String::new()),
            };
            let rects = line_rects(&layout, &link);
            assert_eq!(rects.len(), 1, "{needle:?} on one line: {rects:?}");
            rects[0]
        }

        /// The primary button going down or up at a point, for the
        /// `count`th click in a row.
        fn button(harness: &mut HeadlessHarness, down: bool, x: f64, y: f64, count: u8) {
            let mut state = PointerState {
                count,
                ..PointerState::default()
            };
            state.position.x = x;
            state.position.y = y;
            let event = PointerButtonEvent {
                state,
                button: Some(PointerButton::Primary),
                pointer: PointerInfo {
                    pointer_id: Some(PointerId::PRIMARY),
                    persistent_device_id: None,
                    pointer_type: PointerType::Mouse,
                },
            };
            harness.dispatch_event(Event::Pointer(if down {
                PointerEvent::Down(event)
            } else {
                PointerEvent::Up(event)
            }));
        }

        /// A drag with the primary button from one point to another: down,
        /// a first move past the slop, the move to the end, and up.
        fn drag(harness: &mut HeadlessHarness, from: Point, to: Point) {
            harness.pointer_down(from.x, from.y);
            harness.pointer_move(from.x + DRAG_SLOP + 1.0, from.y);
            harness.pointer_move(to.x, to.y);
            harness.pointer_up(to.x, to.y);
        }

        /// Cmd-C pressed, and what it copied.
        fn copy(harness: &mut HeadlessHarness) -> Vec<String> {
            harness.dispatch_event(Event::Key(KeyboardEvent {
                state: KeyState::Down,
                key: Key::Character("c".into()),
                code: Code::KeyC,
                location: Default::default(),
                modifiers: OS_MOD,
                repeat: false,
                is_composing: false,
            }));
            copied()
        }

        fn cursor(harness: &mut HeadlessHarness, id: ViewId, at: Point) -> Option<CursorStyle> {
            harness.pointer_move(at.x, at.y);
            harness.recompute_styles();
            harness.get_computed_style(id).get(CursorProp)
        }

        #[test]
        fn a_drag_selects_between_its_ends_and_cmd_c_copies_it() {
            let (mut h, id) = harness(Vec::new(), true);
            let (quick, fox) = (glyphs("quick"), glyphs("fox"));
            let y = quick.center().y;
            drag(
                &mut h,
                Point::new(quick.x0 + 2.0, y),
                Point::new(fox.x1 - 2.0, y),
            );
            assert!(h.is_focused(id), "the drag took the focus");
            assert_eq!(copy(&mut h), vec!["quick brown fox".to_string()]);
            // The selection stays for a second copy.
            assert_eq!(copy(&mut h), vec!["quick brown fox".to_string()]);
            // Backwards is the same words.
            drag(
                &mut h,
                Point::new(fox.x1 - 2.0, y),
                Point::new(quick.x0 + 2.0, y),
            );
            assert_eq!(copy(&mut h), vec!["quick brown fox".to_string()]);
        }

        #[test]
        fn quote_reply_only_appears_for_quotable_text_and_leaves_copy_alone() {
            let (mut h, id) = harness(Vec::new(), true);
            let root = h.root_id();
            let popup = || find_named(root, "selection-quote-reply");
            let word = glyphs("The");
            let at = word.center();
            h.double_click(at.x, at.y);
            assert!(popup().is_none());

            let may = RwSignal::new(false);
            register_quote(id, Rc::new(move || may.get()), Rc::new(|_| panic!()));
            h.double_click(at.x, at.y);
            assert!(popup().is_none());
            may.set(true);
            h.click(at.x, at.y);
            assert!(popup().is_none());
            h.double_click(at.x, at.y);
            h.rebuild();
            let rect = popup().unwrap().get_visual_rect_no_clip();
            assert!(
                rect.x0 >= 0.0 && rect.y0 > word.y1,
                "{rect:?} below {word:?}"
            );
            assert_eq!(copy(&mut h), vec!["The".to_string()]);
            h.click(at.x, at.y);
            h.rebuild();
            assert!(popup().is_none());
            unregister_quote(id);
        }

        #[test]
        fn a_click_selects_nothing_and_clears_what_was_selected() {
            let (mut h, id) = harness(Vec::new(), true);
            let (quick, fox) = (glyphs("quick"), glyphs("fox"));
            let y = quick.center().y;
            h.click(quick.center().x, y);
            assert!(h.is_focused(id));
            assert_eq!(copy(&mut h), Vec::<String>::new());
            drag(
                &mut h,
                Point::new(quick.x0 + 2.0, y),
                Point::new(fox.x1 - 2.0, y),
            );
            assert_eq!(copy(&mut h), vec!["quick brown fox".to_string()]);
            h.click(fox.center().x, y);
            assert_eq!(copy(&mut h), Vec::<String>::new());
        }

        /// macOS sends a pointer move between a double click's press and
        /// its release, without the pointer having moved: the sequence
        /// here is the window's, and the word stays whole through it.
        #[test]
        fn a_double_click_takes_the_word_and_a_triple_the_whole_text() {
            let (mut h, _) = harness(Vec::new(), true);
            let brown = glyphs("brown");
            let at = brown.center();
            button(&mut h, true, at.x, at.y, 2);
            h.pointer_move(at.x, at.y);
            button(&mut h, false, at.x, at.y, 2);
            assert_eq!(copy(&mut h), vec!["brown".to_string()]);
            // Dragging on from the word grows the selection by words.
            let quick = glyphs("quick");
            button(&mut h, true, at.x, at.y, 2);
            h.pointer_move(quick.center().x, at.y);
            h.pointer_up(quick.center().x, at.y);
            assert_eq!(copy(&mut h), vec!["quick brown".to_string()]);
            button(&mut h, true, at.x, at.y, 3);
            h.pointer_move(at.x, at.y);
            button(&mut h, false, at.x, at.y, 3);
            assert_eq!(copy(&mut h), vec![TEXT.to_string()]);
        }

        #[test]
        fn a_drag_that_leaves_the_text_still_reaches_its_end() {
            let (mut h, _) = harness(Vec::new(), true);
            let quick = glyphs("quick");
            let y = quick.center().y;
            // Well below and to the right of the text, inside the window.
            drag(
                &mut h,
                Point::new(quick.x0 + 2.0, y),
                Point::new(WIDTH - 1.0, y + 300.0),
            );
            assert_eq!(
                copy(&mut h),
                vec!["quick brown fox jumps over the lazy dog.".to_string()]
            );
            let dog = glyphs("dog.");
            drag(
                &mut h,
                Point::new(dog.x1 - 2.0, y),
                Point::new(0.0, y - 100.0),
            );
            assert_eq!(copy(&mut h), vec![TEXT.to_string()]);
        }

        #[test]
        fn a_press_on_a_link_is_the_links_and_selects_nothing() {
            let start = TEXT.find("fox").unwrap();
            let link = (
                start..start + 3,
                Target::Url("https://example.com/fox".into()),
            );
            let (mut h, id) = harness(vec![link], true);
            let (fox, lazy) = (glyphs("fox"), glyphs("lazy"));
            let y = fox.center().y;
            drag(&mut h, fox.center(), lazy.center());
            assert_eq!(
                opened(),
                Vec::<String>::new(),
                "a drag off the link opened it"
            );
            assert_eq!(copy(&mut h), Vec::<String>::new());
            h.click(fox.center().x, y);
            assert_eq!(opened(), vec!["https://example.com/fox".to_string()]);
            // And a drag from beside it into it is a selection.
            let quick = glyphs("quick");
            drag(
                &mut h,
                Point::new(quick.x0 + 2.0, y),
                Point::new(fox.x1 - 2.0, y),
            );
            assert_eq!(copy(&mut h), vec!["quick brown fox".to_string()]);
            assert_eq!(opened(), Vec::<String>::new());
            assert_eq!(cursor(&mut h, id, quick.center()), Some(CursorStyle::Text));
            assert_eq!(cursor(&mut h, id, fox.center()), Some(CursorStyle::Pointer));
        }

        /// The row of the menu that is up named `label`, clicked.
        fn pick(h: &mut HeadlessHarness, label: &str) {
            fn find_row(id: ViewId, want: &str) -> Option<ViewId> {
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
                .unwrap_or_else(|| panic!("the menu offers {label}: {:?}", menu_rows(h)));
            let c = row.get_visual_rect_no_clip().center();
            h.click(c.x, c.y);
            h.rebuild();
            h.paint();
        }

        fn find_named(id: ViewId, name: &str) -> Option<ViewId> {
            if id.debug_name().contains(name) {
                return Some(id);
            }
            id.children()
                .into_iter()
                .find_map(|child| find_named(child, name))
        }

        fn right_click(h: &mut HeadlessHarness, at: Point) {
            h.secondary_pointer_down(at.x, at.y);
            h.rebuild();
            h.paint();
        }

        fn menu_rows(h: &HeadlessHarness) -> Vec<String> {
            fn collect(id: ViewId, out: &mut Vec<String>) {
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

        fn select_all_key(harness: &mut HeadlessHarness) {
            harness.dispatch_event(Event::Key(KeyboardEvent {
                state: KeyState::Down,
                key: Key::Character("a".into()),
                code: Code::KeyA,
                location: Default::default(),
                modifiers: OS_MOD,
                repeat: false,
                is_composing: false,
            }));
        }

        #[test]
        fn a_right_click_on_a_link_offers_to_copy_its_address() {
            let start = TEXT.find("fox").unwrap();
            let link = (
                start..start + 3,
                Target::Url("https://example.com/fox".into()),
            );
            let (mut h, _) = harness(vec![link], true);
            let (fox, quick) = (glyphs("fox"), glyphs("quick"));
            // Off the link with nothing selected, only the text menu shows (no link items).
            right_click(&mut h, quick.center());
            assert!(crate::ui::menu::is_open());
            assert_eq!(menu_rows(&h), vec!["Select All"]);
            crate::ui::menu::close();
            h.rebuild();
            h.paint();
            right_click(&mut h, fox.center());
            assert!(crate::ui::menu::is_open(), "the link's menu is up");
            assert_eq!(menu_rows(&h), vec!["Open Link", "Copy Link", "Select All"]);
            let panel = find_named(h.root_id(), "menu-panel:0")
                .unwrap()
                .get_visual_rect_no_clip();
            assert_eq!(
                (panel.x0, panel.y0),
                (fox.center().x, fox.center().y),
                "at the pointer"
            );
            pick(&mut h, "Copy Link");
            assert_eq!(copied(), vec!["https://example.com/fox".to_string()]);
            assert_eq!(opened(), Vec::<String>::new(), "copying opened nothing");
            assert!(!crate::ui::menu::is_open());
            right_click(&mut h, fox.center());
            pick(&mut h, "Open Link");
            assert_eq!(opened(), vec!["https://example.com/fox".to_string()]);
        }

        #[test]
        fn right_click_on_text_copies_selection_and_selects_all() {
            let start = TEXT.find("fox").unwrap();
            let link = (
                start..start + 3,
                Target::Url("https://example.com/fox".into()),
            );
            let (mut h, id) = harness(vec![link], true);
            let (quick, brown, fox) = (glyphs("quick"), glyphs("brown"), glyphs("fox"));
            let y = quick.center().y;
            drag(
                &mut h,
                Point::new(quick.x0 + 2.0, y),
                Point::new(brown.x1 - 2.0, y),
            );
            // Right-clicking plain text with a selection offers Copy and Select All.
            right_click(&mut h, quick.center());
            assert_eq!(menu_rows(&h), vec!["Copy", "Select All"]);
            pick(&mut h, "Copy");
            assert_eq!(copied(), vec!["quick brown".to_string()]);
            assert!(h.is_focused(id), "selection stays focused after Copy");

            // Right-clicking a link while text is selected offers link items and Copy.
            right_click(&mut h, fox.center());
            assert_eq!(
                menu_rows(&h),
                vec!["Open Link", "Copy Link", "Copy", "Select All"]
            );
            pick(&mut h, "Copy");
            assert_eq!(copied(), vec!["quick brown".to_string()]);

            // Select All from the menu selects the whole text.
            right_click(&mut h, quick.center());
            pick(&mut h, "Select All");
            assert!(h.is_focused(id));
            assert_eq!(copy(&mut h), vec![TEXT.to_string()]);

            // Cmd/Ctrl+A also selects the whole text when focused.
            h.click(quick.center().x, y);
            assert_eq!(copy(&mut h), Vec::<String>::new());
            select_all_key(&mut h);
            assert_eq!(copy(&mut h), vec![TEXT.to_string()]);

            // Non-selectable text has no text context menu off a link.
            let (mut h, _) = harness(Vec::new(), false);
            right_click(&mut h, quick.center());
            assert!(!crate::ui::menu::is_open());
        }

        #[test]
        fn select_all_and_right_click_copy_span_a_whole_passage() {
            let root = TestRoot::new();
            let view = Container::new(passage(
                floem::views::Stack::vertical((
                    linked_text("First paragraph.".into(), Vec::new(), || {
                        (prose(15.0), Vec::new())
                    }),
                    linked_text("Second paragraph.".into(), Vec::new(), || {
                        (prose(15.0), Vec::new())
                    }),
                ))
                .style(|s| s.flex_col().gap(12.0).width_full()),
            ))
            .style(|s| s.width(WIDTH).padding(0.0));
            let mut h = HeadlessHarness::new_with_size(root, view, WIDTH, 400.0);
            h.rebuild();
            h.paint();
            copied();

            let leaves = shown_under(h.root_id());
            assert_eq!(leaves.len(), 2);
            let r1 = leaves[0].get_visual_rect_no_clip();
            let r2 = leaves[1].get_visual_rect_no_clip();
            assert!(r2.y0 - r1.y1 > 4.0, "gap between paragraphs: {r1:?} {r2:?}");

            // Select All from the second paragraph selects both paragraphs.
            right_click(&mut h, r2.center());
            assert_eq!(menu_rows(&h), vec!["Select All"]);
            pick(&mut h, "Select All");
            let both = "First paragraph.\n\nSecond paragraph.".to_string();
            assert_eq!(copy(&mut h), vec![both.clone()]);

            // Right-clicking the first paragraph (not the selection owner) still offers Copy.
            right_click(&mut h, r1.center());
            assert_eq!(menu_rows(&h), vec!["Copy", "Select All"]);
            pick(&mut h, "Copy");
            assert_eq!(copied(), vec![both.clone()]);

            // Right-clicking the gap between paragraphs also offers Copy and Select All.
            let gap = Point::new(r1.center().x, (r1.y1 + r2.y0) / 2.0);
            right_click(&mut h, gap);
            assert_eq!(menu_rows(&h), vec!["Copy", "Select All"]);
            pick(&mut h, "Copy");
            assert_eq!(copied(), vec![both]);
        }

        #[test]
        fn what_was_selected_stays_through_a_links_menu() {
            let start = TEXT.find("fox").unwrap();
            let link = (
                start..start + 3,
                Target::Url("https://example.com/fox".into()),
            );
            let (mut h, id) = harness(vec![link], true);
            let (quick, brown, fox) = (glyphs("quick"), glyphs("brown"), glyphs("fox"));
            let y = quick.center().y;
            drag(
                &mut h,
                Point::new(quick.x0 + 2.0, y),
                Point::new(brown.x1 - 2.0, y),
            );
            right_click(&mut h, fox.center());
            assert!(crate::ui::menu::is_open());
            assert!(!h.is_focused(id), "the menu has the keyboard");
            crate::ui::menu::close();
            h.rebuild();
            h.paint();
            assert!(h.is_focused(id), "the text has it back");
            assert_eq!(copy(&mut h), vec!["quick brown".to_string()]);
            // And after a row is picked.
            right_click(&mut h, fox.center());
            pick(&mut h, "Copy Link");
            assert_eq!(copied(), vec!["https://example.com/fox".to_string()]);
            assert_eq!(copy(&mut h), vec!["quick brown".to_string()]);
        }

        #[test]
        fn a_links_menu_copies_the_address_the_text_wrote() {
            let went = Rc::new(Cell::new(0));
            let counted = went.clone();
            let local = |link: Option<&str>| {
                let counted = counted.clone();
                Target::Local {
                    tip: "Fix the fox".into(),
                    open: Rc::new(move |_| counted.set(counted.get() + 1)),
                    link: link.map(str::to_string),
                    preview: None,
                }
            };
            let url = "https://github.com/o/r/commit/abc123";
            let menu = local(Some(url)).menu().expect("a menu for a written link");
            assert_eq!(menu.outline(), vec!["Open Link", "Copy Link"]);
            menu.choose("Copy Link");
            assert_eq!(copied(), vec![url.to_string()]);
            menu.choose("Open Link");
            assert_eq!(went.get(), 1, "Open Link goes where a click goes");
            assert_eq!(opened(), Vec::<String>::new());
            // `written_as` gives a place found from an address that address.
            let found = local(None).written_as("README.md#L3".into());
            found.menu().unwrap().choose("Copy Link");
            assert_eq!(copied(), vec!["README.md#L3".to_string()]);
            // A place the text named without an address has nothing to copy.
            assert!(local(None).menu().is_none());
            // An address a click does not open can still be copied.
            let mail = Target::Url("mailto:fox@example.com".into()).menu().unwrap();
            assert_eq!(mail.outline(), vec!["Copy Link"]);
            assert!(Target::Url(String::new()).menu().is_none());
        }

        #[test]
        fn a_click_on_a_local_link_goes_there_and_not_to_the_browser() {
            let start = TEXT.find("fox").unwrap();
            let went = Rc::new(std::cell::Cell::new(0));
            let counted = went.clone();
            let target = Target::Local {
                tip: "src/fox.rs:3".into(),
                open: Rc::new(move |_| counted.set(counted.get() + 1)),
                link: None,
                preview: None,
            };
            let (mut h, id) = harness(vec![(start..start + 3, target)], true);
            let (fox, lazy) = (glyphs("fox"), glyphs("lazy"));
            assert_eq!(cursor(&mut h, id, fox.center()), Some(CursorStyle::Pointer));
            h.click(fox.center().x, fox.center().y);
            assert_eq!(went.get(), 1);
            assert_eq!(opened(), Vec::<String>::new());
            // A drag off it goes nowhere, as off any link.
            drag(&mut h, fox.center(), lazy.center());
            assert_eq!(went.get(), 1);
        }

        #[test]
        fn the_selection_goes_with_the_focus() {
            let (mut h, id) = harness(Vec::new(), true);
            let (quick, fox) = (glyphs("quick"), glyphs("fox"));
            let y = quick.center().y;
            drag(
                &mut h,
                Point::new(quick.x0 + 2.0, y),
                Point::new(fox.x1 - 2.0, y),
            );
            assert_eq!(copy(&mut h), vec!["quick brown fox".to_string()]);
            h.root_id().request_focus();
            h.rebuild();
            assert!(!h.is_focused(id));
            id.request_focus();
            h.rebuild();
            assert!(h.is_focused(id));
            assert_eq!(copy(&mut h), Vec::<String>::new());
        }

        #[test]
        fn text_that_is_not_selectable_is_left_alone() {
            let (mut h, id) = harness(Vec::new(), false);
            let (quick, fox) = (glyphs("quick"), glyphs("fox"));
            let y = quick.center().y;
            assert_eq!(cursor(&mut h, id, quick.center()), None);
            drag(
                &mut h,
                Point::new(quick.x0 + 2.0, y),
                Point::new(fox.x1 - 2.0, y),
            );
            assert_eq!(copy(&mut h), Vec::<String>::new());
        }

        /// How wide a column `linked_line` gets: too narrow for `TEXT`.
        const NARROW: f64 = 200.0;

        /// `TEXT` as a `linked_line` in a column `NARROW` wide, with
        /// `links` in it, and the view that carries it.
        fn line_harness(links: Vec<(Range<usize>, Target)>) -> (HeadlessHarness, ViewId) {
            let root = TestRoot::new();
            let view = Container::new(
                linked_line(TEXT.into(), links, || (prose(15.0), Vec::new()))
                    .style(|s| s.min_width(0.0)),
            )
            .style(|s| s.width(NARROW).padding(0.0).flex_row().items_start());
            let mut harness = HeadlessHarness::new_with_size(root, view, WIDTH, 400.0);
            harness.rebuild();
            harness.paint();
            let id = find(harness.root_id(), "LinkedText").expect("no linked text");
            copied();
            opened();
            (harness, id)
        }

        /// A line too long for its column keeps to one line, cut short,
        /// and a drag into the ellipsis takes the rest of the text, as a
        /// browser copies all of a line it drew with an ellipsis.
        #[test]
        fn a_line_cut_short_copies_its_whole_rest_from_the_ellipsis() {
            let (mut h, id) = line_harness(Vec::new());
            let rect = id.get_visual_rect();
            let one = layout_at(TEXT, prose(15.0), WIDTH as f32).size().height;
            assert!(rect.width() <= NARROW, "{rect:?}");
            assert!(
                (rect.height() - one).abs() < 0.5,
                "{rect:?} for a line {one} high"
            );
            let cut = leaf(id).and_then(|leaf| leaf.cut.get());
            assert!(
                cut.is_some_and(|cut| cut > 0 && cut < TEXT.len()),
                "{cut:?}"
            );

            let y = glyphs("quick").center().y;
            drag(
                &mut h,
                Point::new(glyphs("quick").x0 + 2.0, y),
                Point::new(rect.x1 - 2.0, y),
            );
            assert_eq!(copy(&mut h), vec![TEXT["The ".len()..].to_string()]);
            // Up to a word before the cut is that word and no more.
            drag(
                &mut h,
                Point::new(glyphs("quick").x0 + 2.0, y),
                Point::new(glyphs("brown").x1 - 1.0, y),
            );
            assert_eq!(copy(&mut h), vec!["quick brown".to_string()]);
        }

        /// A link the cut hides is still under the ellipsis it ends with.
        #[test]
        fn a_link_cut_short_is_followed_from_its_ellipsis() {
            let followed = Rc::new(Cell::new(false));
            let went = followed.clone();
            let dog = TEXT.find("lazy dog").unwrap();
            let (mut h, id) = line_harness(vec![(
                dog..TEXT.len(),
                Target::Local {
                    tip: "dog".into(),
                    open: Rc::new(move |_| went.set(true)),
                    link: None,
                    preview: None,
                },
            )]);
            let rect = id.get_visual_rect();
            let y = glyphs("quick").center().y;
            h.click(glyphs("quick").center().x, y);
            assert!(!followed.get());
            h.click(rect.x1 - 4.0, y);
            assert!(followed.get(), "the ellipsis is the link's");
        }
    }

    mod formulas {
        use super::*;
        use crate::review::math;
        use crate::ui::widgets::copied;
        use floem::headless::{HeadlessHarness, TestRoot};
        use floem::text::InlineBox;
        use floem::views::Container;

        const WIDTH: f64 = 1000.0;
        /// "I pay $O(n)$ in time", the formula a box before " in".
        const TEXT: &str = "I pay  in time";
        const AT: usize = 6;
        const EM: f64 = 15.0 * 1.1;

        fn inline() -> Inline {
            Inline {
                index: AT,
                formula: math::typeset("O(n)", false).unwrap(),
                em: EM,
                ink: theme::fg,
            }
        }

        fn attrs() -> AttrsList {
            let (width, height, _) = inline().formula.size_at(EM);
            let mut attrs = prose(15.0);
            attrs.add_inline_box(InlineBox {
                id: 0,
                index: AT,
                width: width as f32,
                height: height as f32,
            });
            attrs
        }

        fn harness() -> (HeadlessHarness, ViewId) {
            let root = TestRoot::new();
            let view = Container::new(linked_text_with(
                TEXT.into(),
                Vec::new(),
                vec![inline()],
                || (attrs(), Vec::new()),
            ))
            .style(|s| s.width(WIDTH).padding(0.0));
            let mut harness = HeadlessHarness::new_with_size(root, view, WIDTH, 400.0);
            harness.rebuild();
            harness.paint();
            let id = find(harness.root_id()).expect("no linked text");
            copied();
            (harness, id)
        }

        fn find(id: ViewId) -> Option<ViewId> {
            if id.debug_name() == "LinkedText" {
                return Some(id);
            }
            id.children().into_iter().find_map(find)
        }

        fn copy(harness: &mut HeadlessHarness) -> Vec<String> {
            harness.dispatch_event(Event::Key(KeyboardEvent {
                state: KeyState::Down,
                key: floem::ui_events::keyboard::Key::Character("c".into()),
                code: Code::KeyC,
                location: Default::default(),
                modifiers: OS_MOD,
                repeat: false,
                is_composing: false,
            }));
            copied()
        }

        /// Where the glyphs of `needle` sit.
        fn glyphs(needle: &str) -> Rect {
            let start = TEXT.find(needle).unwrap();
            let layout = layout_at(TEXT, attrs(), WIDTH as f32);
            let link = Link {
                range: start..start + needle.len(),
                target: Target::Url(String::new()),
            };
            line_rects(&layout, &link)[0]
        }

        #[test]
        fn a_formula_is_drawn_in_its_place_on_the_baseline() {
            let (_h, id) = harness();
            let rects = leaf(id).unwrap().formula_rects();
            assert_eq!(rects.len(), 1);
            let (i, rect) = rects[0];
            assert_eq!(i, 0);
            let (width, height, depth) = inline().formula.size_at(EM);
            assert!((rect.width() - width).abs() < 0.01, "{rect:?}");
            assert!((rect.height() - height - depth).abs() < 0.01, "{rect:?}");
            // After "I pay ", and "in" after it.
            let layout = layout_at(TEXT, prose(15.0), WIDTH as f32);
            let pay_end = layout.cursor_point(AT, floem::text::Affinity::Downstream).x;
            assert!((rect.x0 - pay_end).abs() < 0.5, "{rect:?} {pay_end}");
            assert!(glyphs("in").x0 >= rect.x1, "{rect:?} {:?}", glyphs("in"));
            // Its baseline is the line's: the depth hangs below it.
            let shadow = layout_at(TEXT, attrs(), WIDTH as f32);
            let baseline = f64::from(
                shadow
                    .parley_layout()
                    .lines()
                    .next()
                    .unwrap()
                    .metrics()
                    .baseline,
            );
            assert!(
                (rect.y0 + height - baseline).abs() < 0.01,
                "{rect:?} {baseline}"
            );
        }

        #[test]
        fn a_selection_that_takes_a_formula_copies_its_tex() {
            let (mut h, _) = harness();
            let (pay, time) = (glyphs("pay"), glyphs("time"));
            let y = pay.center().y;
            h.pointer_down(pay.x0 + 1.0, y);
            h.pointer_move(pay.x0 + DRAG_SLOP + 2.0, y);
            h.pointer_move(time.x1 - 1.0, y);
            h.pointer_up(time.x1 - 1.0, y);
            assert_eq!(copy(&mut h), vec!["pay $O(n)$ in time".to_string()]);
            // Only the words after it: no formula.
            let into = glyphs("in");
            h.pointer_down(into.x0 + 1.0, y);
            h.pointer_move(into.x0 + DRAG_SLOP + 2.0, y);
            h.pointer_move(time.x1 - 1.0, y);
            h.pointer_up(time.x1 - 1.0, y);
            assert_eq!(copy(&mut h), vec!["in time".to_string()]);
        }

        #[test]
        fn a_formula_at_the_end_is_taken_by_a_selection_to_the_end() {
            let leaf = Leaf {
                id: ViewId::new(),
                text: "x is ".into(),
                copy_range: OnceCell::new(),
                attrs: RefCell::new(prose(15.0)),
                strikes: RefCell::new(Vec::new()),
                shadow: RefCell::new(None),
                taken: RefCell::new(None),
                quote_button: Cell::new(None),
                selectable: Cell::new(true),
                found: RefCell::new((Vec::new(), None)),
                formulas: vec![Inline {
                    index: 5,
                    ..inline()
                }],
                citations: Vec::new(),
                one_line: false,
                cut: Cell::new(None),
                cut_width: Cell::new(f32::NAN),
            };
            assert_eq!(leaf.copied(0..5), "x is $O(n)$");
            assert_eq!(leaf.copied(0..4), "x is");
            assert_eq!(leaf.copied(5..5), "");
        }
    }
}
