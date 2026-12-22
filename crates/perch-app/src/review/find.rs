//! Cmd-F: finding text in the open file.
//!
//! A floating bar at the top right of the code holds a box for the
//! query, three toggles for how it is read, how many matches there are
//! and which this is, the arrows that walk them, and Close. Enter walks
//! forward, Shift-Enter back, and Escape puts the bar away and gives the
//! keyboard back to the code. Every match is tinted in the editor, the
//! current one darker and selected, and the editor scrolls to it.
//!
//! The query is matched against the file's display buffer line by line:
//! the head with its removed lines spliced in, whether or not a line is
//! folded away. A match is a display line and two byte columns, which is
//! what the styling paints a row from and what a fold leaves alone; the
//! rows only come into it when a match is walked to, and a match inside
//! a fold reveals the fold first, as a jump does.
//!
//! The bar is one view for the pane, outside the container that swaps
//! editors, so it stays up from one file to the next with its text and
//! its keyboard; `wire` follows the file and the query from the review
//! state, and the actions reach whichever editor is up through the live
//! documents it registers.
//!
//! Conversation has the same bar over its page, with the same query and
//! toggles; what it finds there, and how it walks it, is
//! [`conversation_find`]'s. Each [`Pane`] has its bar up or down on its
//! own.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use floem::context::PaintCx;
use floem::event::{Event, EventPropagation, RouteKind};
use floem::kurbo::Rect;
use floem::peniko::{Brush, Color};
use floem::prelude::*;
use floem::reactive::{Effect, Memo, RwSignal, SignalGet, SignalTrack, SignalUpdate, SignalWith};
use floem::style::Style;
use floem::views::editor::core::cursor::CursorAffinity;
use floem::views::editor::core::selection::Selection;
use floem::views::editor::SelectionColor;
use floem::views::{
    dyn_container, Container, Decorators, Empty, Label, PlaceholderTextClass, Stack, TextInput,
};
use floem::{Renderer, ViewId};

use crate::icons::SidebarIcon;
use crate::review::cards::{tip, tip_on_overflow, tip_with};
use crate::review::conversation_find;
use crate::review::doc::Doc;
use crate::review::editor::Side;
use crate::review::model::{Layout, LiveDoc, LiveFile, LiveLayout, LoadedFile, ReviewState};
use crate::review::references;
use crate::theme;
use crate::ui::widgets::{clickable, sidebar_glyph};
use crate::ui::{menu, OS_MOD};

/// One match: the display line it is on, and its byte columns in that
/// line, the end exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Match {
    pub display: usize,
    pub start: usize,
    pub end: usize,
}

/// Which bar: the one over the code, or the one over Conversation's page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Code,
    Conversation,
}

impl Pane {
    /// Whether this pane's bar is up.
    fn open_signal(self, state: ReviewState) -> floem::reactive::RwSignal<bool> {
        match self {
            Pane::Code => state.find_open,
            Pane::Conversation => state.conversation_find_open,
        }
    }

    /// How many matches there are, tracked.
    fn found(self, state: ReviewState) -> usize {
        match self {
            Pane::Code => state.find_matches.with(|m| m.len()),
            Pane::Conversation => state.conversation_find_hits.with(|h| h.len()),
        }
    }

    /// Which match the bar is on, tracked.
    fn current(self, state: ReviewState) -> Option<usize> {
        match self {
            Pane::Code => state.find_current.get(),
            Pane::Conversation => state.conversation_find_current.get(),
        }
    }

    /// Why the pattern matched nothing, tracked.
    fn error(self, state: ReviewState) -> Option<String> {
        match self {
            Pane::Code => state.find_error.get(),
            Pane::Conversation => state.conversation_find_error.get(),
        }
    }
}

pub use perch_git::search::{line_matches, pattern, SearchOptions as Options};

// ---------------------------------------------------------------------
// Matching
// ---------------------------------------------------------------------

/// Every match of `query` in `text`, in order down the lines and along
/// each, as `options` reads it. A query that is nothing matches nothing,
/// and one that is a regular expression that does not parse is the
/// error, in a line, for the bar to show. A match of no length, which a
/// pattern like `a*` has at every column, is no match: there is nothing
/// to tint or select.
pub fn matches(text: &str, query: &str, options: Options) -> Result<Vec<Match>, String> {
    let Some(regex) = pattern(query, options)? else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    // The lines as the document has them: without a carriage return, and
    // without an empty last one after the final newline.
    for (display, line) in text.lines().enumerate() {
        for (start, end) in line_matches(&regex, line, options.whole_word) {
            found.push(Match {
                display,
                start,
                end,
            });
        }
    }
    Ok(found)
}

/// The match to go to from a place in the file, a display line and a
/// byte column: forward, the first at or after it, so that a query typed
/// on stays on the match it is on while the match still holds and moves
/// on when it does not; back, the last before it. Either wraps at the
/// end of the file. `None` when there are none.
pub fn nearest(matches: &[Match], from: (usize, usize), forward: bool) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    let idx = matches.partition_point(|m| (m.display, m.start) < from);
    Some(if forward {
        if idx < matches.len() {
            idx
        } else {
            0
        }
    } else if idx > 0 {
        idx - 1
    } else {
        matches.len() - 1
    })
}

// ---------------------------------------------------------------------
// Following the file and the query
// ---------------------------------------------------------------------

/// What the matches were last made from, for telling a change of query
/// from a change of file. The file is known by its path and the editor's
/// epoch, which a load of it into a new editor bumps, and by whether
/// there is an editor over it at all, which a picture flipped to its
/// markup changes without an epoch. `loaded` is the load itself, which
/// changes alone when a reload is edited into the editor in place.
#[derive(Clone, PartialEq, Eq)]
struct Made {
    open: bool,
    query: String,
    options: Options,
    layout: Layout,
    epoch: u64,
    path: Option<String>,
    code: bool,
    loaded: usize,
}

/// What the last run left behind besides the matches: what they were
/// made from, and where a typed query looks from, as a display line and
/// a byte column. That is where the caret was when the bar opened, or
/// wherever the reader has since put it: the bar's own moves, to the
/// match a typed query found or to the one Enter walked to, do not move
/// it, so a query typed on looks from the same place as the last, as VS
/// Code's does.
struct Run {
    made: Made,
    anchor: Option<(usize, usize)>,
}

/// Keeps the matches to the file and the query: made again when either
/// changes, or the bar opens or closes, and empty while it is closed.
/// When the query changes under the same editor, or how it is read, the
/// bar goes to the first match from its anchor, as the reader types;
/// when the bar opens, the match the caret is on is the current one, if
/// it is on one; another file, or the same one reloaded, starts with no
/// current match and no jump.
pub fn wire(state: ReviewState) {
    Effect::new(move |before: Option<Run>| {
        // Everything read first: a write below runs the editor's effects
        // in the middle of this one, and a read after that would not be
        // tracked.
        let open = state.find_open.get();
        if !open
            && before.as_ref().is_none_or(|b| !b.made.open)
            && state.find_matches.with_untracked(|m| m.is_empty())
            && state.find_current.get_untracked().is_none()
            && state.find_error.with_untracked(Option::is_none)
        {
            return Run {
                made: Made {
                    open: false,
                    query: String::new(),
                    options: Default::default(),
                    layout: state.layout.get_untracked(),
                    epoch: state.editor_epoch.get_untracked(),
                    path: None,
                    code: false,
                    loaded: 0,
                },
                anchor: None,
            };
        }
        let query = state.find_query.get();
        let options = state.find_options.get();
        let layout = state.layout.get();
        let epoch = state.editor_epoch.get();
        // A picture has no editor to find anything in, unless its markup
        // is shown.
        let file = state.active_file().filter(|_| !state.drawn());
        let made = Made {
            open,
            query: query.clone(),
            options,
            layout,
            epoch,
            path: state.active.get(),
            code: file.is_some(),
            loaded: file.as_ref().map_or(0, |f| Arc::as_ptr(f) as usize),
        };
        if before.as_ref().is_some_and(|b| b.made == made) {
            return Run {
                made,
                anchor: before.and_then(|b| b.anchor),
            };
        }
        let same_editor = before.as_ref().is_some_and(|b| {
            let b = &b.made;
            b.epoch == epoch && b.layout == layout && b.path == made.path && b.code == made.code
        });
        let was_open = before.as_ref().is_some_and(|b| b.made.open);
        // The same editor with new text edited in: the matches are made
        // again, the one the bar was on kept where it still is, and the
        // view stays where the reader has it.
        let reloaded = before.as_ref().is_some_and(|b| {
            Made {
                loaded: made.loaded,
                ..b.made.clone()
            } == made
        });
        // The same file and layout rebuilt in a new editor (for example, a
        // live code font size change): keep the matches, current index and
        // anchor without jumping.
        let same_file_rebuilt = before.as_ref().is_some_and(|b| {
            b.made.code
                && made.code
                && b.made.loaded == made.loaded
                && Made {
                    epoch: made.epoch,
                    ..b.made.clone()
                } == made
        });
        // The anchor stands while the caret is where the bar put it, on
        // the match it is on; anywhere else, the reader moved it there.
        let caret = caret(state, false);
        let placed = state.find_current.get_untracked().and_then(|i| {
            state
                .find_matches
                .with_untracked(|m| m.get(i).map(|m| (m.display, m.start)))
        });
        let anchor = match before.as_ref().and_then(|b| b.anchor) {
            Some(anchor) if same_file_rebuilt => Some(anchor),
            Some(anchor) if same_editor && was_open && placed.is_some() && placed == caret => {
                Some(anchor)
            }
            _ => caret,
        };

        let reuse_matches = before.as_ref().is_some_and(|b| {
            b.made.open == open
                && b.made.query == made.query
                && b.made.options == made.options
                && b.made.code == made.code
                && b.made.loaded == made.loaded
        });
        let (found, error) = if reuse_matches {
            (
                state.find_matches.get_untracked(),
                state.find_error.get_untracked(),
            )
        } else {
            match &file {
                Some(file) if open => match matches(&file.buffer.text, &query, options) {
                    Ok(found) => (Arc::new(found), None),
                    Err(error) => (Arc::new(Vec::new()), Some(error)),
                },
                _ => (Arc::new(Vec::new()), None),
            }
        };

        // Written only when they change: the editor lays its rows out
        // again on either of the first two, and neither changes for a
        // file opened while the bar is down.
        if !reuse_matches {
            if state.find_error.with_untracked(|e| *e != error) {
                state.find_error.set(error);
            }
            if state.find_matches.with_untracked(|m| **m != *found) {
                state.find_matches.set(found.clone());
            }
        }
        let current = if reloaded || same_file_rebuilt {
            placed.and_then(|from| found.iter().position(|m| (m.display, m.start) == from))
        } else if same_editor && was_open && open {
            let index = anchor.and_then(|from| nearest(&found, from, true));
            if let Some(i) = index {
                go_to(state, found[i]);
            }
            index
        } else if same_editor && open {
            anchor.and_then(|from| found.iter().position(|m| (m.display, m.start) == from))
        } else {
            None
        };
        if state.find_current.get_untracked() != current {
            state.find_current.set(current);
        }
        Run { made, anchor }
    });
}

// ---------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------

/// Cmd-F: the bar up over the code, with the keyboard when asked for,
/// or, when it is up, the keyboard again with its text selected, to be
/// typed over. What is selected in the editor, when it is on one line,
/// or else the word the caret is on, becomes the query, as VS Code's
/// does; read as a pattern, it is made to stand for itself.
///
/// Over Conversation's page, the query is what it was.
pub fn open(state: ReviewState, pane: Pane, keyboard: bool) {
    let open = pane.open_signal(state);
    if !open.get_untracked() {
        open.set(true);
    }
    let seed = match pane {
        Pane::Code => seed(state),
        Pane::Conversation => None,
    };
    if let Some(text) = seed {
        let text = if state.find_options.get_untracked().regex {
            regex::escape(&text)
        } else {
            text
        };
        if state.find_query.with_untracked(|q| *q != text) {
            state.find_query.set(text);
        }
    }
    if !keyboard {
        return;
    }
    // After the query: the box selects what it has laid out, and it lays
    // the new text out in the same pass, on the message the write queued.
    // A box not built yet takes the keyboard once it is in the tree.
    match state.find_box.get_untracked() {
        Some(id) => take_keyboard(id),
        None => state.find_focus.set(true),
    }
}

/// Escape, or Close: the bar away, its tints with it, and the keyboard
/// back to the code, or the page. The match the bar was on over the
/// code stays selected.
pub fn close(state: ReviewState, pane: Pane) {
    if pane == Pane::Conversation {
        conversation_find::close(state);
        return;
    }
    let text_box = state.find_box.get_untracked();
    state.find_open.set(false);
    // The box goes with the bar, and a view taken down is told nothing;
    // said here so the code's keys are back before the next press.
    state.find_focused.set(false);
    match active_live(state).and_then(|live| live.content) {
        Some(content) => content.request_focus(),
        // No editor, while the file loads: the keyboard is nobody's
        // rather than the gone box's.
        None => {
            if let Some(id) = text_box {
                id.clear_focus();
            }
        }
    }
}

/// Enter, Shift-Enter and the arrows: the next match from the end of
/// the selection, or the one before its start, wrapping at either end,
/// as VS Code walks them. From a match the bar selected, that is the
/// next or the one before; from wherever the reader has since clicked,
/// it is the nearest from there. Over the page, see
/// [`conversation_find::walk`].
pub fn walk(state: ReviewState, pane: Pane, forward: bool) {
    if pane == Pane::Conversation {
        conversation_find::walk(state, forward);
        return;
    }
    let found = state.find_matches.get_untracked();
    let Some(from) = caret(state, forward) else {
        return;
    };
    let index = nearest(&found, from, forward);
    state.find_current.set(index);
    if let Some(i) = index {
        go_to(state, found[i]);
    }
}

/// Give the box the keyboard with its text selected whole, to be typed
/// over. floem's box selects its text on a focus that came by Tab, and
/// not on one asked for, so Select All is sent after the focus: both are
/// messages, taken in order, and the key finds the box focused.
pub(super) fn take_keyboard(id: floem::ViewId) {
    id.request_focus();
    id.route_event(
        Event::Key(KeyboardEvent {
            state: KeyState::Down,
            key: Key::Character("a".into()),
            code: Code::KeyA,
            location: Default::default(),
            modifiers: OS_MOD,
            repeat: false,
            is_composing: false,
        }),
        RouteKind::target(id.get_element_id()),
    );
}

/// The keyboard back to the box after a click on one of the bar's
/// tiles, which took it from the box as a click on anything does, so
/// Enter and the next letters go on working.
pub(crate) fn keep_keyboard(state: ReviewState) {
    if let Some(id) = state.find_box.get_untracked() {
        id.request_focus();
    }
}

/// The open editors of the current epoch, or `None` while none is up or
/// while the entry is an editor's since rebuilt.
fn live_layout(state: ReviewState) -> Option<LiveLayout> {
    let docs = state.docs.get_untracked()?;
    (docs.epoch == state.editor_epoch.get_untracked()).then_some(docs.layout)
}

/// The editor whose cursor is currently the pane's.
fn active_live(state: ReviewState) -> Option<LiveDoc> {
    Some(live_layout(state)?.active()?.clone())
}

/// The editor's selection as byte offsets in its text, the two the same
/// for a caret.
fn selection(live: &LiveDoc) -> Option<(usize, usize)> {
    live.cursor.try_with_untracked(|c| {
        c.map(|c| {
            c.regions_iter()
                .fold((usize::MAX, 0usize), |(lo, hi), (a, b, _)| {
                    (lo.min(a.min(b)), hi.max(a.max(b)))
                })
        })
    })
}

/// Where the caret is, as a unified display line and a byte column: the
/// start of the selection, or its end when `end`. On a split's base side
/// the row's base line is mapped into the unified buffer; a caret on a
/// row that is no line is at the start of the nearest line.
fn caret(state: ReviewState, end: bool) -> Option<(usize, usize)> {
    let layout = live_layout(state)?;
    match layout {
        LiveLayout::Stacked(live) => caret_in_head(&live, end),
        LiveLayout::Split {
            left,
            right,
            active,
        } => match active.try_get_untracked()? {
            Side::Head => caret_in_head(&right, end),
            Side::Base => {
                let file = Effect::untrack(|| state.active_file())?;
                let (lo, hi) = selection(&left)?;
                let offset = if end { hi } else { lo };
                left.doc.try_with_untracked(|d| {
                    let d = d?;
                    let (row, column) = d.locate(offset);
                    if let Some(base_line) = d.display_line(row) {
                        return Some((file.display_of_base(base_line)?, column));
                    }
                    let on_right = right
                        .doc
                        .try_with_untracked(|r| r.and_then(|r| r.display_line(row)));
                    let nearest = on_right.or_else(|| {
                        d.nearest(row, |r| {
                            d.display_line(r).and_then(|b| file.display_of_base(b))
                        })
                    })?;
                    Some((nearest, 0))
                })
            }
        },
    }
}

fn caret_in_head(live: &LiveDoc, end: bool) -> Option<(usize, usize)> {
    let (lo, hi) = selection(live)?;
    let offset = if end { hi } else { lo };
    live.doc.try_with_untracked(|d| {
        let d = d?;
        let (row, column) = d.locate(offset);
        match d.display_line(row) {
            Some(display) => Some((display, column)),
            None => Some((d.nearest_display_line(row)?, 0)),
        }
    })
}

/// What Cmd-F looks for: the active editor's selection, when there is one
/// and it is on one line, or else the word the caret is on.
pub(super) fn seed(state: ReviewState) -> Option<String> {
    let live = active_live(state)?;
    let (lo, hi) = selection(&live)?;
    live.doc.try_with_untracked(|d| {
        let d = d?;
        if lo < hi {
            let text = d.copy(lo, hi);
            return (!text.contains('\n')).then_some(text);
        }
        let (row, column) = d.locate(lo);
        let source = d.source_line(row);
        let (_, word) = references::identifier_at(&source, column)?;
        Some(word.to_string())
    })
}

/// Select a match in the editor, which scrolls to its caret, and reveal
/// the fold it is in first: the reveal reaches the editor before this
/// goes on, since the effect that rebuilds the document runs on the
/// write. In a split, a removed line's match selects on the base side and
/// a head line's on the head side, switching the active side first so the
/// other side's deselection does not cancel the scroll.
fn go_to(state: ReviewState, m: Match) {
    let Some(layout) = live_layout(state) else {
        return;
    };
    let Some(file) = Effect::untrack(|| state.active_file()) else {
        return;
    };
    let (live, row) = match layout {
        LiveLayout::Stacked(live) => {
            let row_of = |d: Option<&Arc<Doc>>| d.and_then(|d| d.row_of_display(m.display));
            let mut row = live.doc.try_with_untracked(row_of);
            if row.is_none() {
                if let Some(head) = file.buffer.head_line(m.display) {
                    state.reveal_around(&file, head);
                    row = live.doc.try_with_untracked(row_of);
                }
            }
            let Some(row) = row else { return };
            (live, row)
        }
        LiveLayout::Split {
            left,
            right,
            active,
        } => match file.buffer.row(m.display) {
            Some(perch_git::Row::Deleted { base_line }) => {
                let Some(row) = left
                    .doc
                    .try_with_untracked(|d| d.and_then(|d| d.row_of_display(base_line)))
                else {
                    return;
                };
                let Some(current) = active.try_get_untracked() else {
                    return;
                };
                if current != Side::Base {
                    active.try_update(|side| *side = Side::Base);
                }
                (left, row)
            }
            Some(perch_git::Row::Head { head_line, .. }) => {
                let row_of = |d: Option<&Arc<Doc>>| d.and_then(|d| d.row_of_display(m.display));
                let mut row = right.doc.try_with_untracked(row_of);
                if row.is_none() {
                    state.reveal_around(&file, head_line);
                    row = right.doc.try_with_untracked(row_of);
                }
                let Some(row) = row else { return };
                let Some(current) = active.try_get_untracked() else {
                    return;
                };
                if current != Side::Head {
                    active.try_update(|side| *side = Side::Head);
                }
                (right, row)
            }
            None => return,
        },
    };
    let Some((start, end)) = live.doc.try_with_untracked(|d| {
        let d = d?;
        Some((d.offset_at(row, m.start), d.end_offset_at(row, m.end)))
    }) else {
        return;
    };
    live.cursor
        .try_update(|c| c.set_insert(Selection::region(start, end, CursorAffinity::Backward)));
}

// ---------------------------------------------------------------------
// The bar
// ---------------------------------------------------------------------

/// A single bar stays open across file changes, keeping its text and
/// keyboard focus. It hides while there is no file or a picture is up.
pub fn bar(state: ReviewState, pane: Pane) -> impl IntoView {
    let shown = Memo::new(move |_| match pane {
        Pane::Code => state.find_open.get() && state.active.with(Option::is_some) && !state.drawn(),
        Pane::Conversation => state.conversation_find_open.get(),
    });
    dyn_container(
        move || shown.get(),
        move |shown| {
            if shown {
                body(state, pane).into_any()
            } else {
                Empty::new().into_any()
            }
        },
    )
    .style(|s| {
        s.absolute()
            .inset_top(8.0)
            .inset_right(theme::FIND_BAR_INSET)
            .width(theme::FIND_BAR_WIDTH)
            .max_width_pct(94.0)
            .z_index(100)
    })
}

fn body(state: ReviewState, pane: Pane) -> impl IntoView {
    let input = TextInput::new(state.find_query)
        .placeholder(match pane {
            Pane::Code => "Find in file",
            Pane::Conversation => "Find in conversation",
        })
        .debug_name("find-box");
    let id = input.view_id();
    state.find_box.set(Some(id));
    let input = input.on_cleanup(move || {
        // A view taken down is told nothing of the keyboard it had.
        if state.find_box.get_untracked() == Some(id) {
            state.find_focused.set(false);
            state.find_box.set(None);
        }
    });
    let query = field(
        input,
        state.find_focused,
        state.find_focus,
        state.find_options,
        count(state, pane),
    );
    let controls = Stack::horizontal((
        query.style(|s| s.flex_grow(1.0_f32).flex_basis(0.0).height_full()),
        Empty::new().style(|s| {
            s.size(1.0, 18.0)
                .margin_horiz(6.0)
                .background(theme::border())
        }),
        arrow(state, pane, false),
        arrow(state, pane, true),
        tip(
            bar_button(SidebarIcon::Close, "find-close", move || close(state, pane)),
            "Close (Escape)".into(),
        ),
    ))
    .style(|s| {
        s.height(theme::FIND_FIELD_HEIGHT)
            .width_full()
            .items_center()
            .padding_right(6.0)
    });
    // Keep the query and its caret in place as the pattern becomes
    // invalid and valid again. The explanation gets its own line.
    let error = dyn_container(
        move || pane.error(state),
        |message| {
            crate::ui::widgets::error_line(message, "find-error")
                .style(|s| s.padding_horiz(12.0).padding_bottom(10.0))
        },
    )
    .style(|s| s.width_full());
    Stack::vertical((controls, error))
        // The keys of the bar, caught on the way down to the box: the box
        // keeps every key once it has the keyboard, and would take Enter for
        // its own and drop the keyboard on Escape.
        .on_event_with_config(
            el::KeyDown,
            floem::context::EventCallbackConfig {
                phases: floem::context::Phases::CAPTURE,
            },
            move |_, key: &KeyboardEvent| {
                let plain = key.modifiers.is_empty();
                match key.code {
                    Code::Enter if plain || key.modifiers == Modifiers::SHIFT => {
                        walk(state, pane, plain);
                        EventPropagation::Stop
                    }
                    Code::Escape if plain => {
                        close(state, pane);
                        EventPropagation::Stop
                    }
                    _ => EventPropagation::Continue,
                }
            },
        )
        .debug_name("find-bar")
        .style(|s| field_frame(menu::surface(s)).width_full())
}

/// The frame surrounds the entire control, including the buttons.
pub(super) fn field_frame(s: Style) -> Style {
    s.items_center()
        .background(theme::menu_bg())
        .border(1.0)
        .border_color(theme::border())
        .border_radius(menu::ROW_RADIUS)
        .focus_within(|s| {
            s.border_color(theme::match_fg().with_alpha(0.55))
                .outline(2.0)
                .outline_color(theme::match_fg().with_alpha(0.1))
        })
}

/// Both find surfaces give the input the space left by the count and
/// options. Only the magnifier sits over the input, in its left padding.
pub(super) fn field(
    input: TextInput,
    focused: RwSignal<bool>,
    wants_focus: RwSignal<bool>,
    options: RwSignal<Options>,
    count: impl IntoView + 'static,
) -> impl IntoView {
    let id = input.view_id();
    let input = input
        .on_event_cont(el::FocusGained, move |_, _| focused.set(true))
        .on_event_cont(el::FocusLost, move |_, _| focused.set(false))
        // A shortcut can request the keyboard before the input exists.
        // Wait until it is mounted so the focus request can find it.
        .on_event_cont(el::UpdatePhaseLayout, move |_, _| {
            if wants_focus.get_untracked() {
                wants_focus.set(false);
                take_keyboard(id);
            }
        })
        .style(|s| {
            s.flex_grow(1.0_f32)
                .flex_basis(0.0)
                .min_width(0.0)
                .height_full()
                .padding(0.0)
                .padding_left(34.0)
                .padding_right(6.0)
                .font_size(theme::TEXT_BODY)
                .color(theme::fg())
                .background(Color::TRANSPARENT)
                .hover(|s| s.background(Color::TRANSPARENT))
                .border(0.0)
                .focus_visible(|s| s.outline(0.0))
                .cursor_color(theme::match_fg())
                .set(SelectionColor, Brush::Solid(theme::selection_bg()))
                .class(PlaceholderTextClass, |s| s.color(theme::fg_subtle()))
        });
    let glyph = sidebar_glyph(SidebarIcon::Search, move || {
        if focused.get() {
            theme::match_fg()
        } else {
            theme::fg_muted()
        }
    })
    .style(|s| s.absolute().inset_left(10.0).pointer_events_none());
    Stack::horizontal((input, glyph, count, option_tiles(options)))
        // Clicking a toggle or the space reserved for the count leaves
        // the keyboard in this field, even when both finds are open.
        .on_event_stop(el::Click, move |_, _| id.request_focus())
        .style(|s| s.items_center().min_width(0.0))
}

/// Both find boxes use the same options and shortcuts.
pub(crate) fn toggle_option(
    options: floem::reactive::RwSignal<Options>,
    key: &KeyboardEvent,
    in_box: bool,
) -> bool {
    use crate::keymap::{pressed, Action};
    type Flag = fn(&mut Options) -> &mut bool;
    let toggles: [(Action, Flag); 3] = [
        (Action::FindMatchCase, |o| &mut o.match_case),
        (Action::FindWholeWord, |o| &mut o.whole_word),
        (Action::FindRegex, |o| &mut o.regex),
    ];
    for (action, flag) in toggles {
        if pressed(action, key, in_box) {
            options.update(|o| {
                let flag = flag(o);
                *flag = !*flag;
            });
            return true;
        }
    }
    false
}

fn option_tiles(options: RwSignal<Options>) -> impl IntoView {
    use crate::keymap::Action;
    Stack::horizontal((
        toggle_tile(
            options,
            SidebarIcon::MatchCase,
            "Match case",
            Action::FindMatchCase,
            "find-match-case",
            |o| &mut o.match_case,
        ),
        toggle_tile(
            options,
            SidebarIcon::WholeWord,
            "Match whole word",
            Action::FindWholeWord,
            "find-whole-word",
            |o| &mut o.whole_word,
        ),
        toggle_tile(
            options,
            SidebarIcon::Regex,
            "Use regular expression",
            Action::FindRegex,
            "find-regex",
            |o| &mut o.regex,
        ),
    ))
    .style(|s| s.items_center().gap(1.0).flex_shrink(0.0_f32))
}

fn toggle_tile(
    options: RwSignal<Options>,
    glyph: SidebarIcon,
    tip_text: &'static str,
    action: crate::keymap::Action,
    name: &'static str,
    flag: fn(&mut Options) -> &mut bool,
) -> impl IntoView {
    let on = move || *flag(&mut options.get());
    let ink = move || {
        if on() {
            theme::match_fg()
        } else {
            theme::fg_muted()
        }
    };
    let tile = Container::new(sidebar_glyph(glyph, ink))
        .on_event_cont(el::Click, move |_, _| {
            options.update(|o| {
                let flag = flag(o);
                *flag = !*flag;
            });
        })
        .debug_name(name)
        .style(move |s| {
            let s = clickable(s)
                .size(26.0, 26.0)
                .items_center()
                .justify_center()
                .border_radius(7.0);
            if on() {
                s.background(theme::match_fg().with_alpha(0.12))
                    .hover(|s| s.background(theme::match_fg().with_alpha(0.2)))
            } else {
                s.hover(|s| s.background(theme::canvas_hover()))
            }
        });
    tip_with(tile, move || crate::keymap::tip(tip_text, action))
}

/// Leave room for "No results" so typing doesn't shift the input or
/// buttons as the number of matches changes.
fn count(state: ReviewState, pane: Pane) -> impl IntoView {
    let text = move || count_text(state, pane);
    let label = Label::derived(text).debug_name("find-count").style(|s| {
        s.font_size(theme::TEXT_BADGE)
            .color(theme::fg_muted())
            .selectable(false)
            .text_ellipsis()
            .min_width(0.0)
    });
    tip_on_overflow(label, text).style(|s| {
        s.min_width(64.0)
            .max_width_pct(42.0)
            .justify_end()
            .margin_right(10.0)
            .flex_shrink(0.0_f32)
    })
}

fn count_text(state: ReviewState, pane: Pane) -> String {
    if state.find_query.with(String::is_empty)
        || pane.error(state).is_some()
        || (pane == Pane::Code && state.active_file().is_none())
    {
        return String::new();
    }
    match (pane.found(state), pane.current(state)) {
        (0, _) => "No results".into(),
        (n, Some(i)) => format!("{} of {n}", i + 1),
        (1, None) => "1 match".into(),
        (n, None) => format!("{n} matches"),
    }
}

fn bar_button(glyph: SidebarIcon, name: &'static str, click: impl Fn() + 'static) -> impl IntoView {
    Container::new(sidebar_glyph(glyph, theme::fg_muted))
        .on_event_stop(el::Click, move |_, _| click())
        .debug_name(name)
        .style(|s| {
            clickable(s)
                .size(28.0, 28.0)
                .items_center()
                .justify_center()
                .border_radius(8.0)
                .hover(|s| s.background(theme::canvas_hover()))
        })
}

fn arrow(state: ReviewState, pane: Pane, forward: bool) -> impl IntoView {
    let (glyph, name, text) = if forward {
        (SidebarIcon::ChevronDown, "find-next", "Next match (Enter)")
    } else {
        (
            SidebarIcon::ChevronUp,
            "find-previous",
            "Previous match (⇧Enter)",
        )
    };
    let tile = bar_button(glyph, name, move || {
        walk(state, pane, forward);
        keep_keyboard(state);
    })
    .style(move |s| {
        s.apply_if(pane.found(state) == 0, |s| {
            s.opacity(0.35_f32).pointer_events_none()
        })
    });
    tip(tile, text.into())
}

// ---------------------------------------------------------------------
// Match ticks along the right edge
// ---------------------------------------------------------------------

/// The vertical positions of find matches along a scrollable pane, as
/// fractions of its scrollable height in `0.0..=1.0`, with the current
/// match kept apart so it can be painted bolder on top.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct TickPositions {
    pub others: Vec<f64>,
    pub current: Option<f64>,
}

/// Merged vertical pixel spans `(y0, y1)` for the non-current ticks and
/// the span for the current match if any.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct TickLayout {
    pub others: Vec<(f64, f64)>,
    pub current: Option<(f64, f64)>,
}

/// Maps normalized match positions into pixel spans along a strip `height`
/// tall, coalescing touching or overlapping non-current ticks so dense
/// clusters paint cleanly without alpha stacking.
pub(crate) fn layout_ticks(positions: &TickPositions, height: f64) -> TickLayout {
    if height <= 0.0 || (positions.others.is_empty() && positions.current.is_none()) {
        return TickLayout::default();
    }
    let span = |fraction: f64, tick_h: f64| -> (f64, f64) {
        let tick_h = tick_h.min(height);
        let pad = ((height - tick_h) / 2.0).clamp(0.0, theme::FIND_TICK_INSET_Y);
        let min_y = pad;
        let max_y = (height - pad - tick_h).max(min_y);
        let raw = (fraction.clamp(0.0, 1.0) * height - tick_h / 2.0).clamp(min_y, max_y);
        let y0 = raw.round().clamp(0.0, (height - tick_h).max(0.0));
        (y0, y0 + tick_h)
    };

    let mut raw: Vec<(f64, f64)> = positions
        .others
        .iter()
        .copied()
        .filter(|f| f.is_finite())
        .map(|f| span(f, theme::FIND_TICK_HEIGHT))
        .collect();
    if !raw.windows(2).all(|w| {
        w[0].0
            .total_cmp(&w[1].0)
            .then_with(|| w[0].1.total_cmp(&w[1].1))
            .is_le()
    }) {
        raw.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    }
    let mut others: Vec<(f64, f64)> = Vec::with_capacity(raw.len());
    for (y0, y1) in raw {
        if let Some(last) = others.last_mut() {
            if y0 <= last.1 {
                last.1 = last.1.max(y1);
                continue;
            }
        }
        others.push((y0, y1));
    }

    let current = positions
        .current
        .filter(|f| f.is_finite())
        .map(|f| span(f, theme::FIND_CURRENT_TICK_HEIGHT));

    TickLayout { others, current }
}

/// Match positions in a code document as fractions of `total_height`,
/// placing each match at the vertical center returned by `row_center` (in
/// row units).
pub(crate) fn row_tick_positions(
    matches: &[Match],
    current: Option<usize>,
    line_height: f64,
    total_height: f64,
    row_center: impl Fn(Match) -> Option<f64>,
) -> TickPositions {
    if matches.is_empty() || line_height <= 0.0 || total_height <= 0.0 {
        return TickPositions::default();
    }
    let mut others = Vec::with_capacity(matches.len());
    let mut current_pos = None;
    for (i, &m) in matches.iter().enumerate() {
        let Some(center) = row_center(m) else {
            continue;
        };
        let fraction = (center * line_height / total_height).clamp(0.0, 1.0);
        if Some(i) == current {
            current_pos = Some(fraction);
        } else {
            others.push(fraction);
        }
    }
    TickPositions {
        others,
        current: current_pos,
    }
}

/// Where a match sits in a stacked document, in row units: its wrapped row
/// when visible, or the center of the divider hiding it when folded.
fn stacked_row_center(doc: &Doc, m: Match) -> Option<f64> {
    doc.row_of_display(m.display)
        .map(|lead| doc.row_at(lead, m.start) as f64 + 0.5)
        .or_else(|| {
            doc.divider_span_of_display(m.display)
                .map(|span| (span.start + span.end) as f64 * 0.5)
        })
}

/// Where a match sits in a split view, in row units: a deleted line on the
/// base document, a head line on the head document (or its fold divider).
/// Both documents are row-aligned, so both share the right scrollbar's
/// coordinate space.
fn split_row_center(file: &LoadedFile, left: &Doc, right: &Doc, m: Match) -> Option<f64> {
    match file.buffer.row(m.display)? {
        perch_git::Row::Deleted { base_line } => left
            .row_of_display(base_line)
            .map(|lead| left.row_at(lead, m.start) as f64 + 0.5),
        perch_git::Row::Head { .. } => right
            .row_of_display(m.display)
            .map(|lead| right.row_at(lead, m.start) as f64 + 0.5)
            .or_else(|| {
                right
                    .divider_span_of_display(m.display)
                    .map(|span| (span.start + span.end) as f64 * 0.5)
            }),
    }
}

/// Handle allowing a parent layout listener (such as Conversation's) to
/// mark the tick strip dirty when cards resize without changing the hit list.
#[derive(Clone)]
pub(crate) struct TicksInvalidator {
    id: ViewId,
    dirty: Rc<Cell<bool>>,
}

impl TicksInvalidator {
    pub(crate) fn invalidate(&self) {
        self.dirty.set(true);
        if self.id.is_valid() {
            self.id.request_paint();
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PaintedTick {
    pub rect: Rect,
    pub color: floem::peniko::Color,
    pub current: bool,
}

#[cfg(test)]
thread_local! {
    /// The ticks last painted by each `Ticks` view, keyed by its `ViewId`.
    static PAINTED_TICKS: std::cell::RefCell<std::collections::HashMap<ViewId, Vec<PaintedTick>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

#[cfg(test)]
pub(crate) fn painted_ticks(id: ViewId) -> Vec<PaintedTick> {
    PAINTED_TICKS.with(|t| t.borrow().get(&id).cloned().unwrap_or_default())
}

/// Overlay view that paints find match ticks along the right edge without
/// touching the scrollbar's own styling or pointer hit-testing.
struct Ticks {
    id: ViewId,
    content_height: Box<dyn Fn() -> f64>,
    positions: Box<dyn Fn(f64, f64) -> TickPositions>,
    dirty: Rc<Cell<bool>>,
    cached_height: f64,
    cached_content: f64,
    cached: TickLayout,
}

impl View for Ticks {
    fn id(&self) -> ViewId {
        self.id
    }

    fn debug_name(&self) -> Cow<'static, str> {
        "find-ticks".into()
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let Some(layout) = self.id.get_layout() else {
            return;
        };
        let width = f64::from(layout.size.width);
        let height = f64::from(layout.size.height);
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let content = (self.content_height)();
        if self.dirty.replace(false)
            || self.cached_height != height
            || self.cached_content != content
        {
            self.cached_height = height;
            self.cached_content = content;
            let positions = (self.positions)(height, content);
            self.cached = layout_ticks(&positions, height);
        }
        if self.cached.others.is_empty() && self.cached.current.is_none() {
            #[cfg(test)]
            PAINTED_TICKS.with(|t| {
                t.borrow_mut().insert(self.id, Vec::new());
            });
            return;
        }

        let other_color = theme::find_tick();
        let other_w = theme::FIND_TICK_WIDTH.min(width);
        let other_x0 = ((width - other_w) / 2.0).floor();
        let other_x1 = other_x0 + other_w;

        #[cfg(test)]
        let mut drawn = Vec::with_capacity(self.cached.others.len() + 1);

        for &(y0, y1) in &self.cached.others {
            let rect = Rect::new(other_x0, y0, other_x1, y1);
            cx.fill(&rect, other_color, 0.0);
            #[cfg(test)]
            drawn.push(PaintedTick {
                rect,
                color: other_color,
                current: false,
            });
        }
        if let Some((y0, y1)) = self.cached.current {
            let current_color = theme::find_current_tick();
            let cur_w = theme::FIND_CURRENT_TICK_WIDTH.min(width);
            let cur_x0 = ((width - cur_w) / 2.0).floor();
            let cur_x1 = cur_x0 + cur_w;
            let rect = Rect::new(cur_x0, y0, cur_x1, y1);
            cx.fill(&rect, current_color, 0.0);
            #[cfg(test)]
            drawn.push(PaintedTick {
                rect,
                color: current_color,
                current: true,
            });
        }

        #[cfg(test)]
        PAINTED_TICKS.with(|t| {
            t.borrow_mut().insert(self.id, drawn);
        });
    }
}

/// Builds a right-edge tick strip view that stays clear of pointer events
/// and repaints whenever `track` or the theme palette changes.
pub(crate) fn ticks_view(
    track: impl Fn() + 'static,
    content_height: impl Fn() -> f64 + 'static,
    positions: impl Fn(f64, f64) -> TickPositions + 'static,
) -> (impl IntoView, TicksInvalidator) {
    let id = ViewId::new();
    let dirty = Rc::new(Cell::new(true));
    let invalidator = TicksInvalidator {
        id,
        dirty: dirty.clone(),
    };
    let dirty_for_effect = dirty.clone();
    Effect::new(move |before: Option<()>| {
        track();
        theme::current_palette();
        dirty_for_effect.set(true);
        if before.is_some() && id.is_valid() {
            id.request_paint();
        }
    });
    let view = Ticks {
        id,
        content_height: Box::new(content_height),
        positions: Box::new(positions),
        dirty,
        cached_height: -1.0,
        cached_content: -1.0,
        cached: TickLayout::default(),
    }
    .on_cleanup(move || {
        #[cfg(test)]
        PAINTED_TICKS.with(|t| {
            t.borrow_mut().remove(&id);
        });
    })
    .style(|s| {
        s.absolute()
            .inset_top(0.0)
            .inset_bottom(0.0)
            .inset_right(0.0)
            .width(theme::FIND_TICKS_WIDTH)
            .pointer_events_none()
    });
    (view, invalidator)
}

/// The editor's scrollable content height: the laid-out height of its
/// content view, or the document's line count times `line_height` before
/// the first layout pass finishes.
fn editor_content_height(
    content: Option<ViewId>,
    doc: RwSignal<Arc<Doc>>,
    line_height: f64,
) -> f64 {
    let measured = content
        .filter(|id| id.is_valid())
        .map_or(0.0, |id| id.get_layout_rect_local().height());
    if measured > 0.0 {
        measured
    } else {
        doc.try_with_untracked(|d| {
            d.map_or(0.0, |d| {
                let lines = d.len() + usize::from(!d.text.is_empty());
                lines as f64 * line_height
            })
        })
    }
}

/// Find ticks over a stacked code editor's right edge.
pub(crate) fn stacked_ticks(
    state: ReviewState,
    doc: RwSignal<Arc<Doc>>,
    content: Option<ViewId>,
) -> impl IntoView {
    let line_height = theme::code_line_height() as f64;
    let (view, _) = ticks_view(
        move || {
            state.find_open.track();
            state.find_matches.track();
            state.find_current.track();
            doc.track();
        },
        move || editor_content_height(content, doc, line_height),
        move |track_height, content_height| {
            if !state.find_open.get_untracked() {
                return TickPositions::default();
            }
            let total = content_height.max(track_height);
            let current = state.find_current.get_untracked();
            state.find_matches.with_untracked(|matches| {
                doc.try_with_untracked(|d| {
                    let Some(d) = d else {
                        return TickPositions::default();
                    };
                    row_tick_positions(matches, current, line_height, total, |m| {
                        stacked_row_center(d, m)
                    })
                })
            })
        },
    );
    view
}

/// Find ticks over a split diff's shared right edge, combining matches on
/// both the base and head documents along their aligned rows.
pub(crate) fn split_ticks(
    state: ReviewState,
    live_file: LiveFile,
    left_doc: RwSignal<Arc<Doc>>,
    right_doc: RwSignal<Arc<Doc>>,
    content: Option<ViewId>,
) -> impl IntoView {
    let line_height = theme::code_line_height() as f64;
    let (view, _) = ticks_view(
        move || {
            state.find_open.track();
            state.find_matches.track();
            state.find_current.track();
            live_file.track();
            left_doc.track();
            right_doc.track();
        },
        move || editor_content_height(content, right_doc, line_height),
        move |track_height, content_height| {
            if !state.find_open.get_untracked() {
                return TickPositions::default();
            }
            let total = content_height.max(track_height);
            let current = state.find_current.get_untracked();
            state.find_matches.with_untracked(|matches| {
                live_file.try_with_untracked(|file| {
                    let Some(file) = file else {
                        return TickPositions::default();
                    };
                    left_doc.try_with_untracked(|left| {
                        let Some(left) = left else {
                            return TickPositions::default();
                        };
                        right_doc.try_with_untracked(|right| {
                            let Some(right) = right else {
                                return TickPositions::default();
                            };
                            row_tick_positions(matches, current, line_height, total, |m| {
                                split_row_center(file, left, right, m)
                            })
                        })
                    })
                })
            })
        },
    );
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(display: usize, start: usize, end: usize) -> Match {
        Match {
            display,
            start,
            end,
        }
    }

    #[test]
    fn a_plain_query_is_found_on_every_line_without_regard_to_case() {
        let text = "let path = 1;\nlet a = Path;\nPATHpath\n";
        let found = matches(text, "path", Options::default()).unwrap();
        assert_eq!(found, vec![m(0, 4, 8), m(1, 8, 12), m(2, 0, 4), m(2, 4, 8)]);

        let cased = matches(
            text,
            "path",
            Options {
                match_case: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cased, vec![m(0, 4, 8), m(2, 4, 8)]);
    }

    #[test]
    fn nothing_is_found_for_nothing() {
        assert!(matches("a\nb\n", "", Options::default())
            .unwrap()
            .is_empty());
        assert!(matches("", "a", Options::default()).unwrap().is_empty());
    }

    #[test]
    fn a_plain_query_is_taken_as_itself_and_a_regex_as_a_pattern() {
        let text = "a.c\nabc\n";
        let plain = matches(text, "a.c", Options::default()).unwrap();
        assert_eq!(plain, vec![m(0, 0, 3)], "the dot is a dot");
        let pattern = matches(
            text,
            "a.c",
            Options {
                regex: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(pattern, vec![m(0, 0, 3), m(1, 0, 3)]);
    }

    #[test]
    fn a_pattern_that_does_not_parse_is_the_reason_in_a_line() {
        let err = matches(
            "a\n",
            "(",
            Options {
                regex: true,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.lines().count(), 1, "one line: {err:?}");
        assert!(err.starts_with(|c: char| c.is_uppercase()), "{err:?}");
        assert!(
            !err.contains("regex parse error"),
            "the reason, not the heading: {err:?}"
        );
    }

    #[test]
    fn a_match_of_no_length_is_no_match() {
        let found = matches(
            "aab\n",
            "a*",
            Options {
                regex: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(found, vec![m(0, 0, 2)]);
        assert!(matches(
            "ab\n",
            "^",
            Options {
                regex: true,
                ..Default::default()
            }
        )
        .unwrap()
        .is_empty());
        // Anchors still work at the line's ends.
        let found = matches(
            "ab\nba\n",
            "^a",
            Options {
                regex: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(found, vec![m(0, 0, 1)]);
        let found = matches(
            "ab\nba\n",
            "a$",
            Options {
                regex: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(found, vec![m(1, 1, 2)]);
    }

    #[test]
    fn whole_word_wants_no_word_on_either_side() {
        let text = "path pathname my_path (path) path.x\n";
        let whole = Options {
            whole_word: true,
            ..Default::default()
        };
        let found = matches(text, "path", whole).unwrap();
        assert_eq!(found, vec![m(0, 0, 4), m(0, 23, 27), m(0, 29, 33)]);

        // Punctuation in the query is its own boundary, as in VS Code.
        let found = matches("a.b xa.b a.bx\n", ".b", whole).unwrap();
        assert_eq!(found, vec![m(0, 1, 3), m(0, 6, 8)]);
        let found = matches("x=1 y==2\n", "=", whole).unwrap();
        assert_eq!(found, vec![m(0, 1, 2), m(0, 5, 6), m(0, 6, 7)]);

        // A match ruled out does not hide the one a character on.
        let found = matches("aba ba\n", "ba", whole).unwrap();
        assert_eq!(found, vec![m(0, 4, 6)]);
        assert!(matches("xaa\n", "aa", whole).unwrap().is_empty());
    }

    #[test]
    fn columns_are_bytes_and_a_multibyte_character_is_stepped_over() {
        let text = "é path\n";
        let found = matches(text, "path", Options::default()).unwrap();
        assert_eq!(found, vec![m(0, 3, 7)]);
        // Rejected on a multibyte first character: the step over it lands
        // on a character boundary rather than inside one.
        let whole = Options {
            whole_word: true,
            ..Default::default()
        };
        let found = matches("éé é\n", "é", whole).unwrap();
        assert_eq!(found, vec![m(0, 5, 7)]);
    }

    #[test]
    fn the_nearest_match_is_the_first_at_or_after_the_caret_or_the_last_before_it() {
        let found = vec![m(1, 4, 8), m(3, 0, 4), m(3, 8, 12)];
        assert_eq!(nearest(&found, (0, 0), true), Some(0));
        assert_eq!(
            nearest(&found, (1, 4), true),
            Some(0),
            "at the match is on it"
        );
        assert_eq!(nearest(&found, (1, 5), true), Some(1));
        assert_eq!(nearest(&found, (3, 8), true), Some(2));
        assert_eq!(
            nearest(&found, (3, 9), true),
            Some(0),
            "past the last wraps to the first"
        );
        assert_eq!(nearest(&[], (0, 0), true), None);

        assert_eq!(nearest(&found, (3, 9), false), Some(2));
        assert_eq!(
            nearest(&found, (3, 8), false),
            Some(1),
            "at the match is past it, going back"
        );
        assert_eq!(
            nearest(&found, (1, 4), false),
            Some(2),
            "before the first wraps to the last"
        );
        assert_eq!(nearest(&[], (0, 0), false), None);
    }

    #[test]
    fn layout_ticks_maps_positions_and_coalesces_dense_or_unsorted_matches() {
        assert_eq!(
            layout_ticks(&TickPositions::default(), 500.0),
            TickLayout::default()
        );
        assert_eq!(
            layout_ticks(
                &TickPositions {
                    others: vec![0.5],
                    current: Some(0.25),
                },
                0.0
            ),
            TickLayout::default()
        );

        // Well-separated matches stay distinct, clamped inside vertical inset.
        let laid = layout_ticks(
            &TickPositions {
                others: vec![0.99, 0.0, 0.5],
                current: Some(0.25),
            },
            400.0,
        );
        assert_eq!(laid.others.len(), 3, "sorted and separated");
        assert!(laid.others[0].0 >= theme::FIND_TICK_INSET_Y);
        assert!(laid.others[2].1 <= 400.0 - theme::FIND_TICK_INSET_Y);
        assert!(laid.others[0].1 < laid.others[1].0);
        assert!(laid.others[1].1 < laid.others[2].0);
        let cur = laid.current.expect("current tick");
        assert_eq!(cur.1 - cur.0, theme::FIND_CURRENT_TICK_HEIGHT);
        assert!((cur.0 - 98.5).abs() <= 1.0);

        // Dense overlapping matches coalesce into one clean contiguous band.
        let dense = TickPositions {
            others: (0..200).map(|i| 0.2 + i as f64 * 0.0005).collect(),
            current: Some(0.25),
        };
        let laid = layout_ticks(&dense, 400.0);
        assert_eq!(
            laid.others.len(),
            1,
            "overlapping cluster merges into one band: {:?}",
            laid.others
        );
        assert!(laid.others[0].1 - laid.others[0].0 > theme::FIND_TICK_HEIGHT);
        assert!(laid.current.is_some());

        // Tiny strip height never panics or exceeds bounds.
        let tiny = layout_ticks(
            &TickPositions {
                others: vec![0.0, 0.5, 1.0],
                current: Some(1.0),
            },
            1.5,
        );
        for (y0, y1) in tiny.others.into_iter().chain(tiny.current) {
            assert!(y0 >= 0.0 && y1 <= 1.5 && y0 <= y1, "{y0}..{y1}");
        }
    }

    #[test]
    fn row_tick_positions_separates_current_and_scales_to_total_height() {
        let found = vec![m(0, 0, 3), m(5, 0, 3), m(9, 0, 3)];
        let pos = row_tick_positions(&found, Some(1), 20.0, 200.0, |m| {
            Some(m.display as f64 + 0.5)
        });
        assert_eq!(pos.others.len(), 2);
        assert!((pos.others[0] - 0.05).abs() < 1e-6);
        assert!((pos.others[1] - 0.95).abs() < 1e-6);
        assert!((pos.current.unwrap() - 0.55).abs() < 1e-6);
    }
}

/// The bar in a headless window.
#[cfg(test)]
mod window {
    use std::rc::Rc;
    use std::sync::Arc;

    use floem::headless::{HeadlessHarness, TestRoot};
    use floem::prelude::*;
    use floem::reactive::{SignalGet, SignalUpdate, SignalWith};
    use perch_core::{Item, ItemCheckout};

    use super::Match;
    use crate::review::model::{ItemTab, Layout, LiveDoc, Phase, ReviewState};
    use crate::state::AppState;

    /// The whole window on Code with one changed file open: `head`
    /// against `base`, as `src/x.rs`.
    fn harness_with(head: &str, base: &str) -> (HeadlessHarness, ReviewState) {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let now = "2026-09-21T09:00:00Z".parse().unwrap();
        let mut item = Item::new(&"slatedb/slatedb".parse().unwrap(), now);
        item.id = "wt".into();
        item.checkout = Some(ItemCheckout {
            branch: "perch/pr-812".into(),
            base_ref: "main".into(),
            head_sha: "h".into(),
            path: std::path::PathBuf::from("/tmp/wt"),
            owned: true,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        state.item.set(Some(Arc::new(item)));
        state.ready.set(true);
        state.set_phase(Phase::Ready);
        state.tab.set(ItemTab::Code);
        state.composer_autofocus.set(false);
        state.open_tab("src/x.rs");
        state.finish_load("src/x.rs", Arc::new(file("src/x.rs", head, base)));

        let backend = crate::backend::Backend::detached();
        let view = crate::ui::app_view(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        harness.rebuild();
        harness.paint();
        (harness, state)
    }

    fn file(path: &str, head: &str, base: &str) -> crate::review::model::LoadedFile {
        crate::backend::build_loaded_file(
            path.into(),
            head.into(),
            base.into(),
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            String::new(),
        )
    }

    /// Four lines, the second rewritten from `path` to `Path`, so the
    /// unified buffer is the first, the ghost, the rewrite, a line
    /// without a match, and the last: nothing folds, and a row is its
    /// display line.
    /// The find bar over the code, all of it dark once the system is.
    #[test]
    fn goes_dark_with_the_system() {
        let mut harness = harness().0;
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        let left = crate::theme::dark_check::light_left(&mut harness);
        assert!(
            left.is_empty(),
            "light colours left in dark:\n{}",
            left.join("\n")
        );
    }

    fn harness() -> (HeadlessHarness, ReviewState) {
        harness_with(
            "let path = 1;\nlet a = Path;\nlet b = 2;\nlet c = path;\n",
            "let path = 1;\nlet a = path;\nlet b = 2;\nlet c = path;\n",
        )
    }

    fn named(id: floem::ViewId, name: &str) -> Option<floem::ViewId> {
        if id.debug_name().split_whitespace().any(|part| part == name) {
            return Some(id);
        }
        id.children()
            .into_iter()
            .find_map(|child| named(child, name))
    }

    fn key(code: Code, key: Key, modifiers: Modifiers) -> floem::event::Event {
        floem::event::Event::Key(KeyboardEvent {
            state: KeyState::Down,
            key,
            code,
            location: Default::default(),
            modifiers,
            repeat: false,
            is_composing: false,
        })
    }

    fn cmd(code: Code, ch: &str) -> floem::event::Event {
        key(code, Key::Character(ch.into()), crate::ui::OS_MOD)
    }

    fn typed(harness: &mut HeadlessHarness, text: &str) {
        for ch in text.chars() {
            harness.dispatch_event(key(
                Code::Unidentified,
                Key::Character(ch.to_string()),
                Modifiers::empty(),
            ));
        }
        harness.rebuild();
    }

    fn enter(modifiers: Modifiers) -> floem::event::Event {
        key(Code::Enter, Key::Named(NamedKey::Enter), modifiers)
    }

    fn escape() -> floem::event::Event {
        key(
            Code::Escape,
            Key::Named(NamedKey::Escape),
            Modifiers::empty(),
        )
    }

    fn m(display: usize, start: usize, end: usize) -> Match {
        Match {
            display,
            start,
            end,
        }
    }

    /// The editor that has the file, whichever layout is up.
    fn live(state: ReviewState) -> LiveDoc {
        state
            .docs
            .get()
            .expect("an editor is open")
            .layout
            .head()
            .clone()
    }

    /// The editor's selection, as byte offsets in its text.
    fn selection(state: ReviewState) -> (usize, usize) {
        live(state).cursor.with(|c| {
            c.regions_iter()
                .fold((usize::MAX, 0), |(lo, hi), (a, b, _)| {
                    (lo.min(a.min(b)), hi.max(a.max(b)))
                })
        })
    }

    /// The count's words, from the label's name, which quotes its text.
    fn count(harness: &HeadlessHarness) -> String {
        let id = named(harness.root_id(), "find-count").expect("the bar is up");
        let name = id.debug_name();
        let open = name.find('"').expect("the label quotes its text");
        let close = name.rfind('"').unwrap();
        name[open + 1..close].to_string()
    }

    /// Click a view where it is on the window.
    fn click(harness: &mut HeadlessHarness, name: &str) {
        let id = named(harness.root_id(), name).unwrap_or_else(|| panic!("{name} is there"));
        let center = id.get_visual_rect_no_clip().center();
        harness.click(center.x, center.y);
        harness.rebuild();
        harness.paint();
    }

    #[test]
    fn cmd_f_puts_the_bar_up_with_the_keyboard_and_escape_gives_it_back() {
        let (mut harness, state) = harness();
        assert!(named(harness.root_id(), "find-bar").is_none());
        let content = live(state).content.expect("the editor has a content view");

        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        harness.paint();
        assert!(state.find_open.get());
        let text_box = named(harness.root_id(), "find-box").expect("the bar is up");
        assert_eq!(state.find_box.get(), Some(text_box));
        assert!(harness.is_focused(text_box), "the box took the keyboard");
        assert!(state.find_focused.get());
        // The word the caret is on, at the top of the file, is the query,
        // and the caret is on its first match.
        assert_eq!(state.find_query.get(), "let");
        assert_eq!(state.find_current.get(), Some(0));
        assert_eq!(count(&harness), "1 of 5");

        // `a` is the composer's key from the code; in the box it is a
        // letter, and the query was selected whole to be typed over.
        typed(&mut harness, "pa");
        assert_eq!(state.find_query.get(), "pa");
        assert!(state.composer.get().is_none(), "the box kept its letters");
        assert_eq!(
            *state.find_matches.get(),
            vec![m(0, 4, 6), m(1, 8, 10), m(2, 8, 10), m(4, 8, 10)],
            "found on the head lines and on the ghost, without regard to case"
        );
        assert_eq!(
            state.find_current.get(),
            Some(0),
            "the first from the caret at the top"
        );
        assert_eq!(selection(state), (4, 6), "and selected");
        assert!(state.find_error.get().is_none());

        harness.dispatch_event(escape());
        harness.rebuild();
        harness.paint();
        assert!(!state.find_open.get());
        assert!(!state.find_focused.get());
        assert!(
            named(harness.root_id(), "find-bar").is_none(),
            "the bar is down"
        );
        assert!(state.find_box.get().is_none());
        assert!(
            harness.is_focused(content),
            "the code has the keyboard back"
        );
        assert!(state.find_matches.get().is_empty(), "no tints");
        assert_eq!(
            state.find_query.get(),
            "pa",
            "the query is kept for next time"
        );
        assert_eq!(selection(state), (4, 6), "the match stays selected");
    }

    #[test]
    fn empty_query_and_pattern_errors_keep_the_field_and_controls_in_place() {
        let (mut harness, state) = harness();
        state.find_options.update(|o| o.regex = true);
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        let root = harness.root_id();
        let rect = |name| named(root, name).unwrap().get_visual_rect_no_clip();
        let field = rect("find-box");
        let next = rect("find-next");

        state.find_query.set(String::new());
        harness.rebuild();
        assert_eq!(count(&harness), "");
        assert_eq!(rect("find-box"), field);

        typed(&mut harness, "let[");
        assert!(rect("find-error").y0 >= field.y1);
        assert_eq!(rect("find-box"), field);
        assert_eq!(rect("find-next"), next);

        typed(&mut harness, " ]");
        assert!(named(root, "find-error").is_none());
        assert_eq!(count(&harness), "1 of 5");
        assert_eq!(rect("find-box"), field);
        assert_eq!(rect("find-next"), next);
    }

    #[test]
    fn enter_walks_forward_and_shift_enter_back_wrapping_at_the_ends() {
        let (mut harness, state) = harness();
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        typed(&mut harness, "path");
        assert_eq!(state.find_matches.with(|m| m.len()), 4);
        assert_eq!(state.find_current.get(), Some(0));
        assert_eq!(count(&harness), "1 of 4");

        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        assert_eq!(state.find_current.get(), Some(1));
        let text = live(state).doc.get().text.clone();
        let (lo, hi) = selection(state);
        assert_eq!(&text[lo..hi], "path", "the ghost line's, dimmed but there");
        assert_eq!(lo, text.find("let a = path").unwrap() + 8);
        assert_eq!(count(&harness), "2 of 4");

        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        assert_eq!(state.find_current.get(), Some(2));
        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        assert_eq!(state.find_current.get(), Some(3));
        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        assert_eq!(
            state.find_current.get(),
            Some(0),
            "past the last is the first"
        );

        harness.dispatch_event(enter(Modifiers::SHIFT));
        harness.rebuild();
        assert_eq!(
            state.find_current.get(),
            Some(3),
            "before the first is the last"
        );
        assert!(
            state.find_focused.get(),
            "the box keeps the keyboard through it all"
        );

        // Cmd-G and Cmd-Shift-G do the same, from the code or the box.
        harness.dispatch_event(cmd(Code::KeyG, "g"));
        harness.rebuild();
        assert_eq!(state.find_current.get(), Some(0));
        harness.dispatch_event(key(
            Code::KeyG,
            Key::Character("G".into()),
            crate::ui::OS_MOD | Modifiers::SHIFT,
        ));
        harness.rebuild();
        assert_eq!(state.find_current.get(), Some(3));

        // And the arrows.
        click(&mut harness, "find-next");
        assert_eq!(state.find_current.get(), Some(0));
        click(&mut harness, "find-previous");
        assert_eq!(state.find_current.get(), Some(3));
    }

    #[test]
    fn a_query_typed_on_looks_from_where_the_bar_opened_until_the_reader_moves() {
        let (mut harness, state) = harness();
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        typed(&mut harness, "l");
        // Every line starts with `let`: on the first.
        assert_eq!(state.find_current.get(), Some(0));
        assert_eq!(selection(state), (0, 1));

        // `le` still holds there.
        typed(&mut harness, "e");
        assert_eq!(state.find_query.get(), "le");
        assert_eq!(state.find_current.get(), Some(0));
        assert_eq!(selection(state), (0, 2));

        // Enter walks on; a letter more looks from where the bar opened
        // again, not from where Enter went, as in VS Code.
        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        assert_eq!(state.find_current.get(), Some(1), "on the ghost's");
        typed(&mut harness, "t");
        assert_eq!(state.find_current.get(), Some(0));
        assert_eq!(selection(state), (0, 3));

        // The reader clicks at the front of the last line: from there,
        // `let c` is that line's, and `let` typed back is too.
        let text = live(state).doc.get().text.clone();
        let last = text.find("let c").unwrap();
        live(state).cursor.update(|c| {
            c.set_insert(floem::views::editor::core::selection::Selection::caret(
                last,
                floem::views::editor::core::cursor::CursorAffinity::Backward,
            ))
        });
        typed(&mut harness, " c");
        assert_eq!(state.find_query.get(), "let c");
        assert_eq!(state.find_current.get(), Some(0), "the one `let c`");
        assert_eq!(selection(state), (last, last + 5));
        harness.dispatch_event(key(
            Code::Backspace,
            Key::Named(NamedKey::Backspace),
            Modifiers::empty(),
        ));
        harness.dispatch_event(key(
            Code::Backspace,
            Key::Named(NamedKey::Backspace),
            Modifiers::empty(),
        ));
        harness.rebuild();
        assert_eq!(state.find_query.get(), "let");
        let (lo, _) = selection(state);
        assert_eq!(lo, last, "from the click, not from the top");
    }

    #[test]
    fn the_toggles_read_the_query_another_way_and_have_keys_from_the_code() {
        let (mut harness, state) = harness();
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        typed(&mut harness, "path");
        assert_eq!(state.find_matches.with(|m| m.len()), 4);

        let alt_cmd = |code: Code, ch: &str| {
            key(
                code,
                Key::Character(ch.into()),
                crate::ui::OS_MOD | Modifiers::ALT,
            )
        };
        harness.dispatch_event(alt_cmd(Code::KeyC, "c"));
        harness.rebuild();
        assert!(state.find_options.get().match_case);
        assert_eq!(
            state.find_matches.with(|m| m.len()),
            3,
            "not the rewrite's Path"
        );

        // The tiles do the same as the keys.
        click(&mut harness, "find-match-case");
        assert!(!state.find_options.get().match_case, "off again");
        assert_eq!(state.find_matches.with(|m| m.len()), 4);

        harness.dispatch_event(alt_cmd(Code::KeyR, "r"));
        harness.rebuild();
        assert!(state.find_options.get().regex);
        state.find_query.set("pa(".into());
        harness.rebuild();
        assert!(state.find_matches.get().is_empty());
        let why = state
            .find_error
            .get()
            .expect("a pattern that does not parse says why");
        let error = named(harness.root_id(), "find-error").unwrap();
        assert!(error.debug_name().contains(&why));
        assert_eq!(count(&harness), "");

        state.find_query.set("p.th".into());
        harness.rebuild();
        assert!(state.find_error.get().is_none());
        assert_eq!(state.find_matches.with(|m| m.len()), 4);
        click(&mut harness, "find-regex");
        assert!(!state.find_options.get().regex);
        assert!(state.find_matches.get().is_empty(), "the dot is a dot");

        harness.dispatch_event(alt_cmd(Code::KeyW, "w"));
        harness.rebuild();
        assert!(state.find_options.get().whole_word);
        state.find_query.set("pat".into());
        harness.rebuild();
        assert!(state.find_matches.get().is_empty(), "no word is `pat`");
        assert_eq!(count(&harness), "No results");
        click(&mut harness, "find-whole-word");
        assert!(!state.find_options.get().whole_word);
        assert_eq!(state.find_matches.with(|m| m.len()), 4);
    }

    #[test]
    fn the_bar_stays_up_from_one_file_to_the_next_and_starts_that_one_over() {
        let (mut harness, state) = harness();
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        typed(&mut harness, "path");
        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        assert_eq!(state.find_current.get(), Some(1));

        state.open_tab("src/y.rs");
        state.finish_load(
            "src/y.rs",
            Arc::new(file(
                "src/y.rs",
                "no match here\nbut a path\n",
                "no match here\n",
            )),
        );
        harness.rebuild();
        harness.paint();
        assert!(state.find_open.get(), "still up");
        assert_eq!(
            *state.find_matches.get(),
            vec![m(1, 6, 10)],
            "the new file's"
        );
        assert_eq!(state.find_current.get(), None, "and on none of them yet");
        assert_eq!(count(&harness), "1 match");
        let text = live(state).doc.get().text.clone();
        let (lo, hi) = selection(state);
        assert_eq!(lo, hi, "nothing selected until the bar is asked");

        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        assert_eq!(state.find_current.get(), Some(0));
        let (lo, hi) = selection(state);
        assert_eq!(&text[lo..hi], "path");
        assert_eq!(count(&harness), "1 of 1");

        // Back to the first file: its matches again, from the top.
        state.open_tab("src/x.rs");
        harness.rebuild();
        harness.paint();
        assert_eq!(state.find_matches.with(|m| m.len()), 4);
        assert_eq!(state.find_current.get(), None);
    }

    #[test]
    fn cmd_f_again_takes_the_selection_for_the_query() {
        let (mut harness, state) = harness();
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        typed(&mut harness, "zzz");
        assert_eq!(count(&harness), "No results");

        // The reader selects `let b` in the code, then asks again.
        let text = live(state).doc.get().text.clone();
        let at = text.find("let b").unwrap();
        live(state).cursor.update(|c| {
            c.set_insert(floem::views::editor::core::selection::Selection::region(
                at,
                at + 5,
                floem::views::editor::core::cursor::CursorAffinity::Backward,
            ))
        });
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        assert_eq!(state.find_query.get(), "let b");
        assert_eq!(state.find_current.get(), Some(0), "on the selection itself");
        assert_eq!(selection(state), (at, at + 5));
        assert!(harness.is_focused(state.find_box.get().unwrap()));

        // Selected whole, so what is typed next replaces it.
        typed(&mut harness, "c");
        assert_eq!(state.find_query.get(), "c");

        // A selection over more than one line is not a query.
        live(state).cursor.update(|c| {
            c.set_insert(floem::views::editor::core::selection::Selection::region(
                0,
                at + 5,
                floem::views::editor::core::cursor::CursorAffinity::Backward,
            ))
        });
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        assert_eq!(state.find_query.get(), "c");
    }

    #[test]
    fn a_click_on_a_tile_leaves_the_keyboard_with_the_box() {
        let (mut harness, state) = harness();
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        typed(&mut harness, "path");
        let text_box = state.find_box.get().unwrap();

        click(&mut harness, "find-next");
        assert_eq!(state.find_current.get(), Some(1));
        assert!(
            harness.is_focused(text_box),
            "the arrow gave the keyboard back"
        );
        assert!(state.find_focused.get());
        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        assert_eq!(state.find_current.get(), Some(2), "and Enter still walks");

        click(&mut harness, "find-match-case");
        assert!(harness.is_focused(text_box), "so did the toggle");
        typed(&mut harness, "x");
        assert_eq!(
            state.find_query.get(),
            "pathx",
            "and letters still land in the box"
        );
        assert!(state.composer.get().is_none());
    }

    /// Conversation's composer had the keyboard when the page went for
    /// Code: the box went with it, never told it lost focus, and Cmd-F
    /// still finds in the code.
    #[test]
    fn cmd_f_finds_in_the_code_after_a_composer_left_with_its_page() {
        let (mut harness, state) = harness();
        state.show_tab(ItemTab::Conversation);
        harness.rebuild();
        harness.paint();
        harness.dispatch_event(key(
            Code::KeyA,
            Key::Character("a".into()),
            Modifiers::empty(),
        ));
        harness.rebuild();
        harness.paint();
        let text_box = state.composer_box.get().expect("`a` opened a composer");
        text_box.request_focus();
        harness.rebuild();
        assert!(
            state.composer_focused.get(),
            "the composer has the keyboard"
        );

        state.show_tab(ItemTab::Code);
        harness.rebuild();
        harness.paint();
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        harness.paint();
        assert!(state.find_open.get(), "the bar is up");
        let text_box = named(harness.root_id(), "find-box").expect("the bar is up");
        assert!(harness.is_focused(text_box), "the box took the keyboard");
    }

    #[test]
    fn a_selection_taken_for_a_pattern_stands_for_itself() {
        let (mut harness, state) =
            harness_with("fn f(x) { x }\nfn g(x) { f(x) }\n", "fn f(x) { x }\n");
        state.find_options.update(|o| o.regex = true);
        let text = live(state).doc.get().text.clone();
        let at = text.find("f(x)").unwrap();
        live(state).cursor.update(|c| {
            c.set_insert(floem::views::editor::core::selection::Selection::region(
                at,
                at + 4,
                floem::views::editor::core::cursor::CursorAffinity::Backward,
            ))
        });
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        assert_eq!(state.find_query.get(), "f\\(x\\)");
        assert_eq!(
            state.find_matches.with(|m| m.len()),
            2,
            "the brackets are brackets"
        );
        assert_eq!(state.find_current.get(), Some(0));
    }

    #[test]
    fn escape_on_conversation_leaves_the_bar_alone() {
        let (mut harness, state) = harness();
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        state.show_tab(ItemTab::Conversation);
        harness.rebuild();
        harness.paint();
        let control = named(harness.root_id(), "agents-button").unwrap();
        control.request_focus();
        harness.rebuild();
        harness.dispatch_event(escape());
        harness.rebuild();
        assert!(
            state.find_open.get(),
            "Escape is not about a bar out of sight"
        );
        assert!(harness.is_focused(control), "and the keyboard stayed put");
    }

    #[test]
    fn escape_from_the_code_puts_the_bar_away_and_the_close_glyph_does_too() {
        let (mut harness, state) = harness();
        let content = live(state).content.unwrap();
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        harness.paint();
        typed(&mut harness, "path");

        // Back to the code, with the bar still up and its tints on.
        content.request_focus();
        harness.rebuild();
        assert!(harness.is_focused(content));
        assert!(!state.find_focused.get());
        assert!(state.find_open.get());
        harness.dispatch_event(escape());
        harness.rebuild();
        harness.paint();
        assert!(!state.find_open.get(), "Escape from the code");

        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        harness.paint();
        assert!(state.find_open.get());
        assert_eq!(
            state.find_current.get(),
            Some(0),
            "the caret is still on the first match"
        );
        assert_eq!(count(&harness), "1 of 4");
        click(&mut harness, "find-close");
        assert!(!state.find_open.get(), "Close");
        assert!(harness.is_focused(content));
    }

    #[test]
    fn a_match_inside_a_fold_is_revealed_on_the_way_to_it() {
        let context = |from: usize, n: usize| {
            (from..from + n)
                .map(|i| format!("line {i}\n"))
                .collect::<String>()
        };
        let head = format!("new top\n{}new bottom\n", context(0, 60));
        let base = format!("old top\n{}old bottom\n", context(0, 60));
        let (mut harness, state) = harness_with(&head, &base);
        assert!(state.folded("src/x.rs"));
        let live = live(state);
        // The new top, the old top's ghost, then line 0: line 30 is display
        // line 32, behind the divider.
        assert!(
            live.doc.get().row_of_display(32).is_none(),
            "line 30 is behind the divider"
        );

        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        typed(&mut harness, "line 30");
        assert_eq!(
            *state.find_matches.get(),
            vec![m(32, 0, 7)],
            "found though folded"
        );
        assert_eq!(state.find_current.get(), Some(0));
        let row = live
            .doc
            .get()
            .row_of_display(32)
            .expect("the fold was revealed around it");
        let at = live.doc.get().offset_of_row(row);
        assert_eq!(selection(state), (at, at + 7));
        assert_eq!(&live.doc.get().text[at..at + 7], "line 30");
    }

    #[test]
    fn in_a_split_both_sides_are_searched_and_each_match_lands_on_its_side() {
        let (mut harness, state) = harness();
        state.layout.set(Layout::Split);
        harness.rebuild();
        harness.paint();
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        typed(&mut harness, "path");
        assert_eq!(
            *state.find_matches.get(),
            vec![m(0, 4, 8), m(1, 8, 12), m(2, 8, 12), m(4, 8, 12)],
            "both the base ghost and the head lines are found"
        );
        let crate::review::model::LiveLayout::Split {
            left,
            right,
            active,
        } = state.docs.get().unwrap().layout
        else {
            panic!("split layout");
        };
        assert_eq!(state.find_current.get(), Some(0));

        // Enter steps onto the deleted match on the left (base) side.
        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        assert_eq!(state.find_current.get(), Some(1));
        assert_eq!(active.get(), crate::review::editor::Side::Base);
        let (lo, hi) = left.cursor.with(|c| {
            c.regions_iter()
                .fold((usize::MAX, 0), |(lo, hi), (a, b, _)| {
                    (lo.min(a.min(b)), hi.max(a.max(b)))
                })
        });
        assert_eq!(&left.doc.get().text[lo..hi], "path");
        let left_row = left.doc.get().row_of_display(1).unwrap();
        assert_eq!(lo, left.doc.get().offset_of_row(left_row) + 8);

        // Next Enter steps onto the added match on the right (head) side.
        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        assert_eq!(state.find_current.get(), Some(2));
        assert_eq!(active.get(), crate::review::editor::Side::Head);
        let (lo, hi) = selection(state);
        assert_eq!(&right.doc.get().text[lo..hi], "Path");
        let row = right.doc.get().row_of_display(2).unwrap();
        assert_eq!(lo, right.doc.get().offset_of_row(row) + 8);

        // Escape while on the left match focuses the left editor, and Cmd-F
        // from a word on the left seeds the query from the left side.
        harness.dispatch_event(enter(Modifiers::SHIFT));
        harness.rebuild();
        assert_eq!(active.get(), crate::review::editor::Side::Base);
        harness.dispatch_event(escape());
        harness.rebuild();
        assert!(harness.is_focused(left.content.unwrap()));
        left.cursor.update(|c| {
            c.set_insert(floem::views::editor::core::selection::Selection::caret(
                left.doc.get().offset_of_row(left_row),
                floem::views::editor::core::cursor::CursorAffinity::Backward,
            ))
        });
        harness.rebuild();
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        assert_eq!(state.find_query.get(), "let");
        assert_eq!(state.find_current.get(), Some(1));

        // Back to stacked: all five `let` matches stay, and the bar starts over.
        state.layout.set(Layout::Stacked);
        harness.rebuild();
        harness.paint();
        assert_eq!(state.find_matches.with(|m| m.len()), 5);
        assert_eq!(state.find_current.get(), None);
    }

    #[test]
    fn leaving_the_item_puts_the_bar_away_and_keeps_the_query() {
        let (mut harness, state) = harness();
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        typed(&mut harness, "path");
        state.find_options.update(|o| o.match_case = true);
        harness.rebuild();
        state.close();
        harness.rebuild();
        harness.paint();
        assert!(!state.find_open.get());
        assert!(!state.find_focused.get());
        assert!(state.find_matches.get().is_empty());
        assert_eq!(state.find_current.get(), None);
        assert_eq!(state.find_query.get(), "path");
        assert!(state.find_options.get().match_case);
    }

    #[test]
    fn back_from_conversation_the_bar_is_up_again_but_the_keyboard_stays_put() {
        let (mut harness, state) = harness();
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        typed(&mut harness, "path");
        assert!(state.find_focused.get());

        state.show_tab(ItemTab::Conversation);
        harness.rebuild();
        harness.paint();
        assert!(state.find_box.get().is_none(), "the box went with the pane");
        assert!(
            !state.find_focused.get(),
            "and the code's keys are back, though the box was never told"
        );
        // `a` on Conversation opens the composer, as with no bar.
        let control = named(harness.root_id(), "agents-button").unwrap();
        control.request_focus();
        harness.rebuild();
        harness.dispatch_event(key(
            Code::KeyA,
            Key::Character("a".into()),
            Modifiers::empty(),
        ));
        harness.rebuild();
        assert!(
            state.composer.get().is_some(),
            "`a` reached the code's keys"
        );
        state.close_composer();

        state.show_tab(ItemTab::Code);
        harness.rebuild();
        harness.paint();
        assert!(state.find_open.get(), "still up");
        let text_box = named(harness.root_id(), "find-box").expect("built again");
        assert!(
            !harness.is_focused(text_box),
            "but not asked for the keyboard this time"
        );
        assert!(!state.find_focused.get());
        assert_eq!(state.find_query.get(), "path");
        assert_eq!(state.find_matches.with(|m| m.len()), 4);

        // Cmd-F asks.
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        assert!(harness.is_focused(text_box));
    }

    #[test]
    fn cmd_f_does_nothing_over_conversation_or_a_picture() {
        let (mut harness, state) = harness();
        state.tab.set(ItemTab::Conversation);
        harness.rebuild();
        harness.paint();
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        assert!(!state.find_open.get());

        state.tab.set(ItemTab::Code);
        state.open_tab("a.svg");
        state.finish_load(
            "a.svg",
            Arc::new(file(
                "a.svg",
                "<svg xmlns=\"http://www.w3.org/2000/svg\"/>\n",
                "",
            )),
        );
        harness.rebuild();
        harness.paint();
        assert!(state.drawn(), "the file draws");
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        assert!(!state.find_open.get());
    }

    #[test]
    fn back_from_conversation_in_a_split_rebuilds_cleanly() {
        let (mut harness, state) = harness();
        state.layout.set(Layout::Split);
        harness.rebuild();
        harness.paint();
        assert!(state.docs.get().is_some());

        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        typed(&mut harness, "path");
        assert_eq!(state.find_matches.with(|m| m.len()), 4);

        // Leaving Code tears down the split editor and clears its live docs.
        state.show_tab(ItemTab::Conversation);
        harness.rebuild();
        harness.paint();
        assert!(
            state.docs.get().is_none(),
            "the split editor went with the pane"
        );

        // Returning to Code runs `find::wire` before the new split editor is
        // built, and must not touch the disposed split's `active` signal.
        state.show_tab(ItemTab::Code);
        harness.rebuild();
        harness.paint();
        assert!(
            state.docs.get().is_some(),
            "the new split editor registered"
        );
        assert!(state.find_open.get());
        assert_eq!(state.find_matches.with(|m| m.len()), 4);
    }

    #[test]
    fn a_disposed_split_active_signal_does_not_panic_find() {
        let (mut harness, state) = harness();
        state.layout.set(Layout::Split);
        harness.rebuild();
        harness.paint();

        let crate::review::model::LiveLayout::Split { left, right, .. } =
            state.docs.get().unwrap().layout
        else {
            panic!("split layout");
        };
        let scope = floem::reactive::Scope::new();
        let active =
            scope.enter(|| floem::reactive::RwSignal::new(crate::review::editor::Side::Head));
        let epoch = state.editor_epoch.get();
        state.docs.set(Some(crate::review::model::LiveDocs {
            epoch,
            layout: crate::review::model::LiveLayout::Split {
                left,
                right,
                active,
            },
        }));
        scope.dispose();

        assert_eq!(super::caret(state, false), None);
        assert!(super::active_live(state).is_none());
        super::go_to(state, m(0, 4, 8));
        super::go_to(state, m(1, 8, 12));
    }

    fn ticks(harness: &HeadlessHarness) -> (floem::ViewId, Vec<super::PaintedTick>) {
        let id = named(harness.root_id(), "find-ticks").expect("find-ticks view exists");
        (id, super::painted_ticks(id))
    }

    #[test]
    fn ticks_mark_matches_along_the_right_edge_without_changing_the_scrollbar() {
        use floem::style::{ScrollbarWidth, StyleProp};
        use floem::views::scroll::{Handle, Rounded, ShowBarsWhenIdle};

        let mut lines = Vec::new();
        for i in 0..120 {
            if matches!(i, 2 | 60 | 115) {
                lines.push(format!("let target_{i} = needle;\n"));
            } else {
                lines.push(format!("let line_{i} = {i};\n"));
            }
        }
        let text: String = lines.concat();
        let (mut harness, state) = harness_with(&text, &text);
        let (ticks_id, initial) = ticks(&harness);
        assert!(initial.is_empty(), "no ticks while find is closed");

        // Open Cmd-F and search for `needle`: 3 matches spread top, middle, bottom.
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        harness.paint();
        typed(&mut harness, "needle");
        harness.paint();

        let (_, drawn) = ticks(&harness);
        assert_eq!(drawn.len(), 3, "one tick per separated match: {drawn:?}");
        let cur: Vec<_> = drawn.iter().filter(|t| t.current).collect();
        let others: Vec<_> = drawn.iter().filter(|t| !t.current).collect();
        assert_eq!(cur.len(), 1, "one current tick");
        assert_eq!(others.len(), 2, "two other ticks");
        assert_eq!(cur[0].color, crate::theme::find_current_tick());
        assert_eq!(cur[0].rect.width(), crate::theme::FIND_CURRENT_TICK_WIDTH);
        assert_eq!(cur[0].rect.height(), crate::theme::FIND_CURRENT_TICK_HEIGHT);
        assert_eq!(others[0].color, crate::theme::find_tick());
        assert_eq!(others[0].rect.width(), crate::theme::FIND_TICK_WIDTH);
        assert_eq!(others[0].rect.height(), crate::theme::FIND_TICK_HEIGHT);
        assert!(
            cur[0].rect.y0 < others[0].rect.y0 && others[0].rect.y0 < others[1].rect.y0,
            "top < middle < bottom: {drawn:?}"
        );

        // The ticks sit along the right edge and leave the scrollbar styling
        // and pointer hit-testing completely untouched.
        let editor = named(harness.root_id(), "tinted").unwrap();
        let editor_box = editor.get_visual_rect_no_clip();
        let ticks_box = ticks_id.get_visual_rect_no_clip();
        assert_eq!(ticks_box.x1, editor_box.x1, "flush against right edge");
        assert_eq!(ticks_box.width(), crate::theme::FIND_TICKS_WIDTH);

        let scroll = named(editor, "Scroll").unwrap();
        let bar = ScrollbarWidth::default_value().0;
        let style = harness.get_computed_style(scroll);
        assert_eq!(style.get(ScrollbarWidth).0, bar);
        assert_eq!(style.get(ShowBarsWhenIdle), !crate::scrollers::overlaid());
        assert!(style.apply_class(Handle).get(Rounded));
        let hit = harness
            .element_id_at(editor_box.x1 - 1.0, ticks_box.y0 + cur[0].rect.y0 + 1.0)
            .expect("scrollbar receives pointer events through the tick overlay");
        assert_eq!(hit.owning_id(), scroll);
        assert!(!hit.is_view());

        // Enter walks to the middle match and moves the current tick there.
        let mid_y = others[0].rect.center().y;
        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        harness.paint();
        assert_eq!(state.find_current.get(), Some(1));
        let (_, walked) = ticks(&harness);
        let walked_cur = walked.iter().find(|t| t.current).unwrap();
        assert!(
            (walked_cur.rect.center().y - mid_y).abs() <= 1.0,
            "current tick moved to middle match"
        );

        // Dark mode updates the tick colors on repaint.
        crate::theme::set_appearance(crate::theme::Appearance::Dark);
        harness.rebuild();
        harness.paint();
        let (_, dark) = ticks(&harness);
        let dark_cur = dark.iter().find(|t| t.current).unwrap();
        let dark_other = dark.iter().find(|t| !t.current).unwrap();
        assert_eq!(dark_cur.color, crate::theme::find_current_tick());
        assert_eq!(dark_other.color, crate::theme::find_tick());
        crate::theme::set_appearance(crate::theme::Appearance::Light);

        // Escape clears all ticks.
        harness.dispatch_event(escape());
        harness.rebuild();
        harness.paint();
        let (_, after) = ticks(&harness);
        assert!(after.is_empty(), "ticks cleared on close");
    }

    #[test]
    fn dense_matches_coalesce_and_folded_matches_show_at_their_divider() {
        let context = |from: usize, n: usize| {
            (from..from + n)
                .map(|i| format!("line {i} match_token\n"))
                .collect::<String>()
        };
        let head = format!("new top\n{}new bottom\n", context(0, 80));
        let base = format!("old top\n{}old bottom\n", context(0, 80));
        let (mut harness, state) = harness_with(&head, &base);
        assert!(state.folded("src/x.rs"));

        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        typed(&mut harness, "line 40");
        harness.paint();
        // `line 40` was inside the fold; typing jumped to it and revealed it.
        let (_, revealed) = ticks(&harness);
        assert_eq!(revealed.len(), 1);
        assert!(revealed[0].current);

        // Now test a folded match without jumping to it (switch files back so
        // `find_current` is None and the fold stays shut).
        let head2 = format!("new top\n{}new bottom\n", context(0, 80));
        let base2 = format!("old top\n{}old bottom\n", context(0, 80));
        state.open_tab("src/folded.rs");
        state.finish_load(
            "src/folded.rs",
            Arc::new(file("src/folded.rs", &head2, &base2)),
        );
        harness.rebuild();
        harness.paint();
        assert!(state.folded("src/folded.rs"));
        assert_eq!(state.find_matches.with(|m| m.len()), 1);
        assert_eq!(state.find_current.get(), None);
        let (_, folded_ticks) = ticks(&harness);
        assert_eq!(
            folded_ticks.len(),
            1,
            "match hidden behind a divider still gets a tick at the divider"
        );
        assert!(!folded_ticks[0].current);

        // Dense matches across a long unfolded file coalesce cleanly.
        let dense: String = (0..600)
            .map(|i| format!("let match_token_{i} = match_token;\n"))
            .collect();
        state.open_tab("src/dense.rs");
        state.finish_load(
            "src/dense.rs",
            Arc::new(file("src/dense.rs", &dense, &dense)),
        );
        harness.rebuild();
        state.find_query.set("match_token".into());
        harness.rebuild();
        harness.paint();
        assert_eq!(state.find_matches.with(|m| m.len()), 1200);
        let (_, dense_ticks) = ticks(&harness);
        assert!(!dense_ticks.is_empty());
        assert!(
            dense_ticks.len() < 100,
            "1200 dense matches coalesce into far fewer painted bands, got {}",
            dense_ticks.len()
        );
    }

    #[test]
    fn split_view_ticks_include_deleted_base_and_added_head_matches() {
        let mut base_lines = Vec::new();
        let mut head_lines = Vec::new();
        for i in 0..80 {
            if i == 5 {
                base_lines.push("let deleted_only_needle = 1;\n".to_string());
                // Removed from head.
            } else if i == 70 {
                base_lines.push(format!("let keep_{i} = {i};\n"));
                head_lines.push(format!("let keep_{i} = {i};\n"));
                head_lines.push("let added_only_needle = 2;\n".to_string());
            } else {
                let line = format!("let keep_{i} = {i};\n");
                base_lines.push(line.clone());
                head_lines.push(line);
            }
        }
        let (mut harness, state) = harness_with(&head_lines.concat(), &base_lines.concat());
        state.layout.set(Layout::Split);
        harness.rebuild();
        harness.paint();

        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        typed(&mut harness, "needle");
        harness.paint();

        assert_eq!(state.find_matches.with(|m| m.len()), 2);
        let (_, drawn) = ticks(&harness);
        assert_eq!(
            drawn.len(),
            2,
            "both base-only deleted and head-only added matches get ticks: {drawn:?}"
        );
        let cur = drawn.iter().find(|t| t.current).unwrap();
        let other = drawn.iter().find(|t| !t.current).unwrap();
        assert!(
            cur.rect.y0 < other.rect.y0,
            "deleted match near top is current, added match near bottom is below it"
        );
    }

    #[test]
    fn live_code_font_size_change_keeps_find_matches_and_current() {
        struct Reset(f32);
        impl Drop for Reset {
            fn drop(&mut self) {
                crate::theme::set_code_font_size(self.0);
            }
        }
        let _reset = Reset(crate::theme::code_font_size());
        crate::theme::set_code_font_size(12.0);

        let (mut harness, state) = harness();
        harness.dispatch_event(cmd(Code::KeyF, "f"));
        harness.rebuild();
        typed(&mut harness, "pat");
        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        assert_eq!(state.find_matches.with(|m| m.len()), 4);
        assert_eq!(state.find_current.get(), Some(1));
        let sel_before = selection(state);
        assert_eq!(sel_before.1 - sel_before.0, 3, "match selected");

        crate::theme::set_code_font_size(18.0);
        harness.rebuild();
        harness.paint();
        assert!(state.find_open.get());
        assert_eq!(state.find_matches.with(|m| m.len()), 4);
        assert_eq!(state.find_current.get(), Some(1));
        assert_eq!(
            selection(state),
            sel_before,
            "match selection preserved across size change"
        );

        // Shift-Enter steps backward to match 0 rather than sticking on 1.
        harness.dispatch_event(enter(Modifiers::SHIFT));
        harness.rebuild();
        assert_eq!(state.find_current.get(), Some(0));

        // Step back to 1, change size again, and extend the query `pat` ->
        // `path`: the anchor stays on match 0 rather than jumping ahead.
        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        assert_eq!(state.find_current.get(), Some(1));
        crate::theme::set_code_font_size(14.0);
        harness.rebuild();
        harness.paint();
        typed(&mut harness, "h");
        assert_eq!(state.find_query.get(), "path");
        assert_eq!(state.find_current.get(), Some(0));
    }
}
