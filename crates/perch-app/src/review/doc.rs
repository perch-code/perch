//! The document the code pane draws.
//!
//! The editor draws a text. This is that text and a table with one entry per
//! line of it saying what the line is: a display line of the buffer, a
//! filler where the other side of a split has a line and this one does not,
//! a divider standing for a run of unchanged lines hidden behind it, one row
//! for each of its expanders, or a spacer reserved under a line for a
//! thread's card. The gutter, the styling, the cursor and the jumps all
//! speak the document's rows and translate through it, so folding and
//! cards are one transform over the buffer here and nothing else in the
//! pane learns about them.
//!
//! A document is over one `DisplayBuffer`: the unified buffer for the
//! stacked layout and the head side of a split, and the base buffer for the
//! base side, whose display lines are its own lines. Every builder is pure.
//!
//! Word wrap is the same kind of transform: a line longer than the editor
//! is wide goes on as many rows as it needs, each a piece of the line, so a
//! row is still one row of the editor and the gutter, the tints and the
//! cards place themselves as they do without it. A row's text is then not
//! the whole of its line, so whatever reads a column of a line rather than
//! a row goes through `locate` and `offset_at`, which put the pieces
//! together again.

use std::collections::BTreeSet;

use perch_core::{CommentThread, Side};
use perch_git::{DisplayBuffer, LineStatus, Row};

use crate::review::wrap;

/// How many lines of context stay in view on each side of a change or an
/// anchor. A run that is not longer than twice this is shown whole: a
/// divider hiding two lines is worse than the two lines.
pub const CONTEXT_LINES: usize = 3;

/// How many lines a divider's Up or Down reveals at one end of its run,
/// as github.com's expanders do. A run between two changes of this many
/// lines or fewer offers All instead, since one click of either would
/// open it whole anyway.
pub const REVEAL_STEP: usize = 20;

/// A collapsed card is two rows: the first author, the first line, and
/// how many messages follow, in a box with room round it, as github.com
/// folds a thread.
pub const COLLAPSED_ROWS: usize = 2;

/// How many rows the composer's card is given before it has been laid
/// out: its bar, Write and Preview with the text styles, the box at the height it opens at, the pickers and Send, and
/// the room around them, which is a little over ten rows, so eleven. The card's
/// laid-out height corrects it, and grows it as the question is typed
/// or the box dragged taller.
pub const COMPOSER_ROWS: usize = 11;

/// The column a message body is taken to wrap at for the estimate. The
/// card is wider or narrower than this, and the estimate only has to be
/// near enough that the first paint is not a jump.
const ESTIMATE_COLUMNS: usize = 80;

/// The rows a message takes besides its lines: the byline above and the
/// gap below.
const ROWS_PER_MESSAGE: usize = 2;

/// The rows a card takes besides its messages: the header, "Comment on
/// line R12" with the chevron and the menu, the Follow up box under the
/// comments, and the foot with Resolve, each a little over a row.
const CARD_CHROME_ROWS: usize = 5;

/// How a line is painted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tint {
    Plain,
    Added,
    Modified,
    Deleted,
}

/// Which card is meant: a thread's, the composer, or one only
/// Conversation has.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CardId {
    /// A thread, the reader's own or one of GitHub's, by thread id.
    Thread(String),
    /// The one being written.
    Composer,
    /// Another card on Conversation, a comment, a review or an event,
    /// by `cards::card_id`. It has no place in the code.
    Entry(String),
}

/// How many rows a thread's card is given before it has been laid out:
/// one per line of every message body, wrapped at eighty columns, plus
/// the byline and the gap for each message, the header, the Follow up
/// box and the foot. Collapsed, it is
/// two rows whatever the thread holds. The estimate can be wrong by a few
/// rows; it only has to be near enough that the first paint is not a
/// jump, and the card's laid-out height corrects it.
pub fn estimate_rows(thread: &CommentThread, collapsed: bool) -> usize {
    estimate_rows_of(thread.messages.iter().map(|m| m.body.as_str()), collapsed)
}

/// The estimate over the bodies of a card's messages.
fn estimate_rows_of<'a>(bodies: impl Iterator<Item = &'a str>, collapsed: bool) -> usize {
    if collapsed {
        return COLLAPSED_ROWS;
    }
    let lines: usize = bodies
        .map(|body| {
            body.lines()
                .map(|l| l.chars().count().div_ceil(ESTIMATE_COLUMNS).max(1))
                .sum::<usize>()
                + ROWS_PER_MESSAGE
        })
        .sum();
    lines + CARD_CHROME_ROWS
}

/// A card's place in the document: the display line it sits under, how
/// many rows it takes there, and which side of a split it is drawn on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub id: CardId,
    /// The display line the card is under. A card under a line whose last
    /// ghost is spliced under it goes after the ghosts, so this is the last
    /// of those.
    pub after_display_line: usize,
    pub rows: usize,
    /// The side its anchor is on. A split draws the card on that side
    /// alone; the stacked layout has one side, and draws it across.
    pub side: Side,
}

/// One of a divider's expanders, as github.com draws them in its hunk
/// rows: Down grows the code above the divider down into the run's first
/// lines, Up grows the code below it up into the run's last, and All opens
/// the whole run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Expand {
    Down,
    Up,
    All,
}

/// One row of the document. Hashed, because the gutter keys its rows on
/// what they are as well as where, so a row that is the same thing after
/// an edit keeps its view and one that is not is rebuilt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DocRow {
    /// A display line of the buffer the document is over.
    Line { display: usize, tint: Tint },
    /// While lines wrap: the rest of the line on the row above, carried
    /// onto a row of its own after the line's indent. On a split, also a
    /// blank row under a line, so that it is as tall as the line beside it.
    Wrap { display: usize, tint: Tint },
    /// Split only: the other side has a line here and this one does not.
    Filler,
    /// A run of unchanged lines hidden behind this row, by index into the
    /// folds the document was built with, and the expander this row of the
    /// divider holds: a divider that opens both ways is two rows, Down's
    /// over Up's, as github.com stacks them.
    Divider { run: usize, expand: Expand },
    /// One of the rows reserved under a line for a card; `card` indexes into
    /// `Doc::cards`, and `row` is which of the card's this is.
    Spacer { card: u32, row: u32 },
}

/// Compact internal storage for a row's `Piece` when any row wraps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CompactPiece {
    from: u32,
    len: u32,
    indent: u32,
}

impl From<Piece> for CompactPiece {
    fn from(p: Piece) -> Self {
        Self {
            from: p.from as u32,
            len: p.len as u32,
            indent: p.indent as u32,
        }
    }
}

impl From<CompactPiece> for Piece {
    fn from(p: CompactPiece) -> Self {
        Self {
            from: p.from as usize,
            len: p.len as usize,
            indent: p.indent as usize,
        }
    }
}

const NONE_U32: u32 = u32::MAX;

#[inline]
fn encode_opt(v: Option<usize>) -> u32 {
    v.and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n != NONE_U32)
        .unwrap_or(NONE_U32)
}

#[inline]
fn decode_opt(v: u32) -> Option<usize> {
    (v != NONE_U32).then_some(v as usize)
}

/// The part of its line a row shows: `len` bytes from byte `from` of the
/// line, after `indent` bytes of the line's own indent that the row
/// repeats, which a row carrying on a wrapped line does. A row that is no
/// line shows nothing of one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Piece {
    pub from: usize,
    pub len: usize,
    pub indent: usize,
}

impl Piece {
    /// A range of the line's bytes as bytes of the row: the part of it
    /// this row shows, or `None` when it shows none of it.
    pub fn clip(&self, start: usize, end: usize) -> Option<(usize, usize)> {
        let (start, end) = (start.max(self.from), end.min(self.from + self.len));
        (start < end).then(|| {
            (
                start - self.from + self.indent,
                end - self.from + self.indent,
            )
        })
    }
}

/// The text the editor lays out and what each line of it is.
///
/// The tables from a display line and a head line to a row are built once,
/// here, so a lookup is not a scan of the rows: a jump on a twelve thousand
/// line file asks for one, and the gutter asks per visible row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Doc {
    pub text: String,
    pub rows: Vec<DocRow>,
    /// The folds the document was built with, which a divider row indexes.
    pub folds: Vec<Run>,
    /// The head line each row is, for the rows that are one (`NONE_U32` for
    /// a ghost, a filler, a divider or a spacer).
    heads: Vec<u32>,
    /// The base line each row is, when the row shows one: a ghost in the
    /// stacked layout, or any line of the base side in a split (`NONE_U32` otherwise).
    bases: Vec<u32>,
    /// The byte offset each row's text starts at.
    starts: Vec<u32>,
    /// The piece of its line each row shows when at least one row wraps.
    /// Empty when no row wraps (each `DocRow::Line` shows `0..line.len()`
    /// with zero indent; non-line rows show `Piece::default()`).
    pieces: Vec<CompactPiece>,
    /// The row each display line of the buffer is on, by display line;
    /// `NONE_U32` inside a fold.
    display_rows: Vec<u32>,
    /// The row each head line is on, by head line; `NONE_U32` inside a fold,
    /// and for every line of a base side, which has no head lines.
    head_rows: Vec<u32>,
    /// Each card the document has rows for, with the row its first
    /// spacer is on, in the order they appear. Built once, so the layer
    /// that draws the cards is not scanning the rows every frame.
    cards: Vec<(CardId, usize)>,
    /// The first divider row for each fold in `folds`, by fold index.
    fold_rows: Vec<u32>,
}

impl Doc {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// The cards the document has rows for, each with the row its first
    /// spacer is on, in order down the document.
    pub fn cards(&self) -> &[(CardId, usize)] {
        &self.cards
    }

    /// The card id for a `DocRow::Spacer { card, .. }` index.
    pub fn card_id(&self, idx: u32) -> Option<&CardId> {
        self.cards.get(idx as usize).map(|(id, _)| id)
    }

    /// The row a card's first spacer is on, if the document has rows for
    /// it. A card under a folded line has none.
    pub fn first_spacer_row(&self, card: &CardId) -> Option<usize> {
        self.cards
            .iter()
            .find(|(c, _)| c == card)
            .map(|(_, row)| *row)
    }

    /// The rows a card has, from its first spacer to past its last.
    pub fn card_span(&self, card: &CardId) -> Option<std::ops::Range<usize>> {
        let (idx, &(_, first)) = self
            .cards
            .iter()
            .enumerate()
            .find(|(_, (c, _))| c == card)?;
        let idx = idx as u32;
        let count = self.rows[first..]
            .iter()
            .take_while(|r| matches!(r, DocRow::Spacer { card: c, .. } if *c == idx))
            .count();
        Some(first..first + count)
    }

    /// The row whose colour is behind `row`: the row itself, or for one of
    /// a card's the line the card is under, past any card stacked over
    /// it. A changed line's tint then carries on behind its cards, and
    /// they do not cut a band of the plain background across the change.
    pub fn behind(&self, row: usize) -> &DocRow {
        self.rows[..=row]
            .iter()
            .rev()
            .find(|r| !matches!(r, DocRow::Spacer { .. }))
            .unwrap_or(&self.rows[row])
    }

    /// The text of one row, without its newline.
    pub fn line(&self, row: usize) -> &str {
        let start = self.offset_of_row(row);
        let end = self.offset_of_row(row + 1);
        self.text[start..end].trim_end_matches('\n')
    }

    /// The byte offset a row's text starts at; the text's length for the
    /// row past the last, so a row's bytes are from its start to the next.
    pub fn offset_of_row(&self, row: usize) -> usize {
        self.starts
            .get(row)
            .map_or(self.text.len(), |&s| s as usize)
    }

    /// The run a divider row stands for, if the row is one.
    pub fn run_of(&self, row: usize) -> Option<Run> {
        match self.rows.get(row)? {
            DocRow::Divider { run, .. } => self.folds.get(*run).copied(),
            _ => None,
        }
    }

    /// The rows of the divider a row is one of: one, or two for a divider
    /// that opens both ways. `None` for a row that is no divider.
    pub fn divider_span(&self, row: usize) -> Option<std::ops::Range<usize>> {
        let DocRow::Divider { run, .. } = self.rows.get(row)? else {
            return None;
        };
        let same = |r: &DocRow| matches!(r, DocRow::Divider { run: other, .. } if other == run);
        let first = row
            - self.rows[..row]
                .iter()
                .rev()
                .take_while(|r| same(r))
                .count();
        let end = row + self.rows[row..].iter().take_while(|r| same(r)).count();
        Some(first..end)
    }

    /// How many lines the dividers hide between them.
    pub fn hidden_lines(&self) -> usize {
        self.folds.iter().map(Run::len).sum()
    }

    /// Whether a row is the same thing, with the same text, as a row of
    /// another document. A divider is the same when the run behind it is,
    /// wherever it sits in either document's folds.
    fn same_row(&self, row: usize, other: &Doc, other_row: usize) -> bool {
        if self.line(row) != other.line(other_row) {
            return false;
        }
        match (&self.rows[row], &other.rows[other_row]) {
            (DocRow::Divider { run: a, expand: x }, DocRow::Divider { run: b, expand: y }) => {
                x == y && self.folds.get(*a) == other.folds.get(*b)
            }
            (DocRow::Spacer { card: a, row: ra }, DocRow::Spacer { card: b, row: rb }) => {
                ra == rb && self.card_id(*a) == other.card_id(*b)
            }
            (a, b) => a == b,
        }
    }

    /// Whether a row reads and is as another does, in a document over
    /// another buffer, whose lines are numbered afresh: a line by its tint,
    /// a divider by how many lines it hides.
    fn same_row_renumbered(&self, row: usize, other: &Doc, other_row: usize) -> bool {
        if self.line(row) != other.line(other_row) {
            return false;
        }
        match (&self.rows[row], &other.rows[other_row]) {
            (DocRow::Line { tint: a, .. }, DocRow::Line { tint: b, .. })
            | (DocRow::Wrap { tint: a, .. }, DocRow::Wrap { tint: b, .. }) => a == b,
            (DocRow::Divider { run: a, expand: x }, DocRow::Divider { run: b, expand: y }) => {
                let hidden = |doc: &Doc, run: usize| doc.folds.get(run).map(|r| r.last - r.first);
                x == y && hidden(self, *a) == hidden(other, *b)
            }
            (DocRow::Spacer { card: a, row: ra }, DocRow::Spacer { card: b, row: rb }) => {
                ra == rb && self.card_id(*a) == other.card_id(*b)
            }
            (a, b) => a == b,
        }
    }

    /// The display line a row is, or is a piece of. `None` for a filler, a
    /// divider or a spacer, which is no line of anything.
    pub fn display_line(&self, row: usize) -> Option<usize> {
        match self.rows.get(row)? {
            DocRow::Line { display, .. } | DocRow::Wrap { display, .. } => Some(*display),
            _ => None,
        }
    }

    /// The part of its line a row shows; see `Piece`.
    pub fn piece(&self, row: usize) -> Piece {
        if self.pieces.is_empty() {
            return match self.rows.get(row) {
                Some(DocRow::Line { .. }) => Piece {
                    from: 0,
                    len: self.line(row).len(),
                    indent: 0,
                },
                _ => Piece::default(),
            };
        }
        self.pieces
            .get(row)
            .copied()
            .map(Piece::from)
            .unwrap_or_default()
    }

    /// The row a line starts on, for any of its rows: the row itself but
    /// for a row that carries on a wrapped line.
    pub fn lead(&self, mut row: usize) -> usize {
        while row > 0 && matches!(self.rows.get(row), Some(DocRow::Wrap { .. })) {
            row -= 1;
        }
        row
    }

    /// Every row of the line on `row`: one, unless it wraps.
    pub fn line_rows(&self, row: usize) -> std::ops::Range<usize> {
        let lead = self.lead(row);
        let wraps = self.rows.get(lead + 1..).map_or(0, |rest| {
            rest.iter()
                .take_while(|r| matches!(r, DocRow::Wrap { .. }))
                .count()
        });
        lead..lead + 1 + wraps
    }

    /// The row a byte offset in the text is on.
    fn row_of_offset(&self, offset: usize) -> usize {
        let off = offset.min(u32::MAX as usize) as u32;
        self.starts
            .partition_point(|&start| start <= off)
            .saturating_sub(1)
    }

    /// Where a byte offset in the text is, as the row its line starts on
    /// and a byte column of the whole line: what a column of the file is,
    /// wrapped or not. Columns are bytes, which is what the protocol's
    /// UTF-8 position encoding wants and what the highlight spans already
    /// use. An offset in the indent a wrapped row repeats is at the start
    /// of the row's piece.
    pub fn locate(&self, offset: usize) -> (usize, usize) {
        let offset = offset.min(self.text.len());
        let row = self.row_of_offset(offset);
        let piece = self.piece(row);
        let into = offset - self.offset_of_row(row);
        (
            self.lead(row),
            piece.from + into.saturating_sub(piece.indent),
        )
    }

    /// Which row of the line on `row` shows byte `column`: `row` itself on
    /// an unwrapped line, or the continuation row holding `column` when the
    /// line wraps. A column past the line lands on its last non-blank row.
    pub fn row_at(&self, row: usize, column: usize) -> usize {
        let rows = self.line_rows(row);
        rows.clone()
            .find(|&r| {
                let piece = self.piece(r);
                column < piece.from + piece.len
            })
            .unwrap_or_else(|| {
                // Past the end: the last row with any of the line on it,
                // and not the blank rows a split pads it out with.
                rows.clone()
                    .rev()
                    .find(|&r| self.piece(r).len > 0)
                    .unwrap_or(rows.start)
            })
    }

    /// The byte offset in the text of a byte column of the line on `row`,
    /// on whichever of the line's rows shows it. A column past the line is
    /// its end, and one inside a character is the character's start.
    pub fn offset_at(&self, row: usize, column: usize) -> usize {
        let at = self.row_at(row, column);
        let piece = self.piece(at);
        let text = self.line(at);
        let mut into =
            (piece.indent + column.saturating_sub(piece.from).min(piece.len)).min(text.len());
        while !text.is_char_boundary(into) {
            into -= 1;
        }
        self.offset_of_row(at) + into
    }

    /// As `offset_at`, but a column where the line breaks is the end of
    /// the row before rather than the start of the next: where a range
    /// that ends there ends.
    pub fn end_offset_at(&self, row: usize, column: usize) -> usize {
        let Some(before) = column.checked_sub(1) else {
            return self.offset_at(row, column);
        };
        let at = self.line_rows(row).find(|&r| {
            let piece = self.piece(r);
            before < piece.from + piece.len
        });
        match at {
            Some(at) => {
                let piece = self.piece(at);
                self.offset_of_row(at) + piece.indent + (column - piece.from)
            }
            None => self.offset_at(row, column),
        }
    }

    /// The whole of the line on `row`, its pieces put back together.
    pub fn source_line(&self, row: usize) -> std::borrow::Cow<'_, str> {
        let rows = self.line_rows(row);
        if rows.len() == 1 {
            return std::borrow::Cow::Borrowed(self.line(rows.start));
        }
        let mut line = String::new();
        for r in rows {
            line.push_str(&self.line(r)[self.piece(r).indent..]);
        }
        std::borrow::Cow::Owned(line)
    }

    /// The text between two byte offsets as the file has it: a wrapped
    /// line is one line again, without the breaks and the indents its
    /// rows carry, so a copy of it pastes as the line.
    pub fn copy(&self, start: usize, end: usize) -> String {
        let (start, end) = (start.min(self.text.len()), end.min(self.text.len()));
        if start >= end {
            return String::new();
        }
        let (first, last) = (self.row_of_offset(start), self.row_of_offset(end));
        let mut out = String::new();
        for row in first..=last {
            let from = self.offset_of_row(row);
            let to = from + self.line(row).len();
            let lo = start.max(from + self.piece(row).indent);
            let hi = end.min(to);
            if lo < hi {
                out.push_str(&self.text[lo..hi]);
            }
            // The newline after the row, when the range takes it and it
            // is the line's own rather than a break wrapping put in.
            let carries_on = matches!(self.rows.get(row + 1), Some(DocRow::Wrap { .. }));
            if end > to && !carries_on {
                out.push('\n');
            }
        }
        out
    }

    /// The row a display line is on. `None` when the line is folded away.
    pub fn row_of_display(&self, display: usize) -> Option<usize> {
        self.display_rows.get(display).copied().and_then(decode_opt)
    }

    /// The divider rows standing for the fold that hides `display`, when
    /// `display` is folded away.
    pub fn divider_span_of_display(&self, display: usize) -> Option<std::ops::Range<usize>> {
        let i = self.folds.partition_point(|r| r.last < display);
        let run = self.folds.get(i)?;
        if display < run.first || display > run.last {
            return None;
        }
        let first = self.fold_rows.get(i).copied().and_then(decode_opt)?;
        self.divider_span(first)
    }

    /// The row of a display line, or of the first line after it that has
    /// one: a ghost on a split's head side, which has no row, is on the
    /// row of the head line after it, and a line folded away is past its
    /// divider. `None` past the last line shown.
    pub fn row_at_or_after_display(&self, display: usize) -> Option<usize> {
        self.display_rows
            .get(display..)?
            .iter()
            .find_map(|&row| decode_opt(row))
    }

    /// The head line a row is. `None` for a ghost, and for every row that
    /// is no line.
    pub fn head_line(&self, row: usize) -> Option<usize> {
        self.heads.get(row).copied().and_then(decode_opt)
    }

    /// The row a head line is on. `None` when the line is folded away.
    pub fn row_of_head(&self, head_line: usize) -> Option<usize> {
        self.head_rows.get(head_line).copied().and_then(decode_opt)
    }

    /// Where a byte offset in the text lands in the head file, as line and
    /// column, if it lands in it at all: a ghost, a filler, a divider or a
    /// spacer is nowhere.
    pub fn head_position(&self, offset: usize) -> Option<(usize, usize)> {
        let (row, column) = self.locate(offset);
        Some((self.head_line(row)?, column))
    }

    /// The base line a row is, when it shows one: a ghost in the stacked
    /// layout, or a line of the base side in a split.
    pub fn base_line(&self, row: usize) -> Option<usize> {
        self.bases.get(row).copied().and_then(decode_opt)
    }

    /// Where a byte offset in the text lands in the base file, as line and
    /// column, when it lands on a base row.
    pub fn base_position(&self, offset: usize) -> Option<(usize, usize)> {
        let (row, column) = self.locate(offset);
        Some((self.base_line(row)?, column))
    }

    /// The display line nearest a row, looking down the file first, for a
    /// cursor that lands on a row that is no line.
    pub fn nearest_display_line(&self, row: usize) -> Option<usize> {
        self.nearest(row, |r| self.display_line(r))
    }

    /// What `line` makes of the row nearest `row` that it makes anything
    /// of, looking down the file first.
    pub fn nearest<T>(&self, row: usize, line: impl Fn(usize) -> Option<T>) -> Option<T> {
        (row..self.len())
            .find_map(&line)
            .or_else(|| (0..row.min(self.len())).rev().find_map(&line))
    }
}

/// What one side of a split has on a row: its line, as its display line,
/// tint, text, head line and base line, or nothing, for a filler.
type SideLine<'a> = Option<(usize, Tint, &'a str, Option<usize>, Option<usize>)>;

/// A document under construction: the lines joined as the editor wants
/// them, with the head and base lines of each row noted for the tables.
struct Builder {
    text: String,
    rows: Vec<DocRow>,
    folds: Vec<Run>,
    heads: Vec<u32>,
    bases: Vec<u32>,
    starts: Vec<u32>,
    pieces: Vec<CompactPiece>,
    cards: Vec<(CardId, usize)>,
    has_wraps: bool,
}

impl Builder {
    fn with_capacity(rows: usize, text_bytes: usize, folds: &[Run]) -> Self {
        Self {
            text: String::with_capacity(text_bytes),
            rows: Vec::with_capacity(rows),
            folds: folds.to_vec(),
            heads: Vec::with_capacity(rows),
            bases: Vec::with_capacity(rows),
            starts: Vec::with_capacity(rows),
            pieces: Vec::new(),
            cards: Vec::new(),
            has_wraps: false,
        }
    }

    /// Populate `self.pieces` for all rows already pushed once the first
    /// wrapped (or split-leveled) row arrives.
    fn enable_pieces(&mut self) {
        if self.has_wraps {
            return;
        }
        self.has_wraps = true;
        let len = self.rows.len();
        self.pieces.reserve(len);
        for r in 0..len {
            let piece = match self.rows[r] {
                DocRow::Line { .. } => {
                    let start = self.starts[r] as usize;
                    let end = if r + 1 < len {
                        (self.starts[r + 1] as usize) - 1
                    } else {
                        self.text.len()
                    };
                    CompactPiece {
                        from: 0,
                        len: (end - start) as u32,
                        indent: 0,
                    }
                }
                _ => CompactPiece::default(),
            };
            self.pieces.push(piece);
        }
    }

    /// A row that is no line, with no text.
    fn push(&mut self, row: DocRow) {
        self.push_piece(row, "", "", None, None, Piece::default());
    }

    fn push_piece(
        &mut self,
        row: DocRow,
        indent: &str,
        text: &str,
        head: Option<usize>,
        base: Option<usize>,
        piece: Piece,
    ) {
        if !self.rows.is_empty() {
            self.text.push('\n');
        }
        self.starts.push(self.text.len() as u32);
        self.text.push_str(indent);
        self.text.push_str(text);
        self.rows.push(row);
        self.heads.push(encode_opt(head));
        self.bases.push(encode_opt(base));
        if self.has_wraps {
            self.pieces.push(piece.into());
        }
    }

    /// A line, on as many rows as `columns` wide rows take, or on one when
    /// there is no width to wrap at; how many rows.
    fn push_line(
        &mut self,
        display: usize,
        tint: Tint,
        line: &str,
        head: Option<usize>,
        base: Option<usize>,
        columns: Option<usize>,
    ) -> usize {
        let (breaks, indent) = match columns {
            Some(columns) => wrap::breaks(line, columns),
            None => (Vec::new(), 0),
        };
        if !breaks.is_empty() {
            self.enable_pieces();
        }
        let mut from = 0;
        for (i, to) in breaks.iter().copied().chain([line.len()]).enumerate() {
            let (row, indent) = if i == 0 {
                (DocRow::Line { display, tint }, "")
            } else {
                (DocRow::Wrap { display, tint }, &line[..indent])
            };
            let piece = Piece {
                from,
                len: to - from,
                indent: indent.len(),
            };
            self.push_piece(row, indent, &line[from..to], head, base, piece);
            from = to;
        }
        breaks.len() + 1
    }

    /// One side's part of a row of a split: its line, on as many rows as
    /// it wraps to, or a filler; how many rows.
    fn push_side(&mut self, line: SideLine, columns: Option<usize>) -> usize {
        match line {
            Some((display, tint, text, head, base)) => {
                self.push_line(display, tint, text, head, base, columns)
            }
            None => {
                self.push(DocRow::Filler);
                1
            }
        }
    }

    /// One side made as tall as the other, `rows` rows past `from`, its
    /// length before the row was pushed: a line with blank rows of its
    /// own under it, and a filler with fillers.
    fn level(&mut self, line: SideLine, from: usize, rows: usize) {
        let Some((display, tint, text, head, base)) = line else {
            return self.fill_to(from, rows);
        };
        if self.rows.len() < from + rows {
            self.enable_pieces();
        }
        let piece = Piece {
            from: text.len(),
            len: 0,
            indent: 0,
        };
        while self.rows.len() < from + rows {
            self.push_piece(DocRow::Wrap { display, tint }, "", "", head, base, piece);
        }
    }

    /// The rows each card takes, one card after another; how many in all.
    fn push_spacers<'a>(&mut self, cards: impl Iterator<Item = &'a Card>) -> usize {
        let mut pushed = 0;
        for card in cards {
            if card.rows == 0 {
                continue;
            }
            let card_idx = self.cards.len() as u32;
            let first_row = self.rows.len();
            self.cards.push((card.id.clone(), first_row));
            for row in 0..card.rows {
                self.push(DocRow::Spacer {
                    card: card_idx,
                    row: row as u32,
                });
            }
            pushed += card.rows;
        }
        pushed
    }

    /// Fillers until the side has `rows` rows past `from`, its length
    /// before the cards were pushed, so both sides end level.
    fn fill_to(&mut self, from: usize, rows: usize) {
        while self.rows.len() < from + rows {
            self.push(DocRow::Filler);
        }
    }

    /// Ends the text in a newline, as the buffer's does, and builds the
    /// tables.
    fn finish(mut self) -> Doc {
        if !self.rows.is_empty() {
            self.text.push('\n');
        }
        let max_display = self
            .rows
            .iter()
            .filter_map(|entry| match entry {
                DocRow::Line { display, .. } => Some(*display),
                _ => None,
            })
            .max();
        let mut display_rows = match max_display {
            Some(max) => vec![NONE_U32; max + 1],
            None => Vec::new(),
        };
        for (row, entry) in self.rows.iter().enumerate() {
            if let DocRow::Line { display, .. } = entry {
                display_rows[*display] = row as u32;
            }
        }
        // A wrapped line is on the row it starts on.
        let max_head = self.heads.iter().filter_map(|&h| decode_opt(h)).max();
        let mut head_rows = match max_head {
            Some(max) => vec![NONE_U32; max + 1],
            None => Vec::new(),
        };
        for (row, &head) in self.heads.iter().enumerate() {
            if let Some(head) = decode_opt(head) {
                if head_rows[head] == NONE_U32 {
                    head_rows[head] = row as u32;
                }
            }
        }
        let mut fold_rows = vec![NONE_U32; self.folds.len()];
        for (row, entry) in self.rows.iter().enumerate() {
            if let DocRow::Divider { run, .. } = entry {
                if let Some(slot) = fold_rows.get_mut(*run) {
                    if *slot == NONE_U32 {
                        *slot = row as u32;
                    }
                }
            }
        }
        Doc {
            text: self.text,
            rows: self.rows,
            folds: self.folds,
            heads: self.heads,
            bases: self.bases,
            starts: self.starts,
            pieces: self.pieces,
            display_rows,
            head_rows,
            cards: self.cards,
            fold_rows,
        }
    }
}

/// The tint of a row of the unified buffer.
fn tint_of(row: Row) -> Tint {
    match row {
        Row::Deleted { .. } => Tint::Deleted,
        Row::Head {
            status: LineStatus::Added,
            ..
        } => Tint::Added,
        Row::Head {
            status: LineStatus::Modified,
            ..
        } => Tint::Modified,
        Row::Head {
            status: LineStatus::Unchanged,
            ..
        } => Tint::Plain,
    }
}

/// The display line of each head line, by head line. The buffer keeps the
/// head's lines in order, so the table is the head rows' positions.
fn display_of_heads(buffer: &DisplayBuffer) -> Vec<usize> {
    buffer
        .iter_rows()
        .enumerate()
        .filter_map(|(display, row)| row.head_line().map(|_| display))
        .collect()
}

/// The document of the stacked layout: the unified buffer with each fold
/// in `folds` replaced by a divider, a row for each of its expanders, and
/// each card's rows reserved under its line. The folds are in display
/// lines, in order and apart; a card under a folded line is not placed,
/// since its line is not shown. With `columns`, a line longer than that
/// goes on rows of its own under it, before the cards under it.
pub fn build(buffer: &DisplayBuffer, folds: &[Run], cards: &[Card], columns: Option<usize>) -> Doc {
    let lines: Vec<&str> = buffer.text.lines().collect();
    let reserved: usize = cards.iter().map(|c| c.rows).sum();
    let cards_by_line: Option<std::collections::HashMap<usize, Vec<&Card>>> = if cards.is_empty() {
        None
    } else {
        let mut map: std::collections::HashMap<usize, Vec<&Card>> =
            std::collections::HashMap::with_capacity(cards.len());
        for card in cards {
            map.entry(card.after_display_line).or_default().push(card);
        }
        Some(map)
    };
    let mut out =
        Builder::with_capacity(buffer.len() + reserved, buffer.text.len() + reserved, folds);
    let mut next_fold = 0;

    let mut display = 0;
    while display < buffer.len() {
        if let Some(run) = folds.get(next_fold).filter(|r| r.first == display) {
            for &expand in run.expanders(buffer.len()) {
                out.push(DocRow::Divider {
                    run: next_fold,
                    expand,
                });
            }
            next_fold += 1;
            display = run.last + 1;
            continue;
        }
        let row = buffer.row(display).expect("display row in bounds");
        let base = match row {
            Row::Deleted { base_line } => Some(base_line),
            Row::Head { .. } => None,
        };
        out.push_line(
            display,
            tint_of(row),
            lines.get(display).copied().unwrap_or(""),
            row.head_line(),
            base,
            columns,
        );
        if let Some(list) = cards_by_line.as_ref().and_then(|m| m.get(&display)) {
            out.push_spacers(list.iter().copied());
        }
        display += 1;
    }
    out.finish()
}

/// The two documents of a split, laid out row for row along `alignment`,
/// whose rows are one-based base and head lines with `None` where a side
/// has nothing. A divider goes into both at the same row, so the two stay
/// the same height. A card's rows go into the side its anchor is on, and
/// the other side has fillers beside them, as it has beside a line it has
/// not; cards under one row on both sides sit beside each other, and the
/// shorter side is filled to the taller.
///
/// The left is the old file, so a line of it that the head replaced or
/// dropped is tinted as removed, whichever it was; the right carries the
/// head's own status, so a rewritten line and a new one keep the colours
/// the stacked layout gives them. The head's text and statuses are read
/// off the unified buffer, which also says where each head line is
/// displayed: the folds and the cards are in the buffer's display lines,
/// and so is the right side's `display`.
///
/// With `columns`, each side's lines longer than that go on rows of their
/// own, and the line beside a wrapped one has blank rows under it to
/// match, so a row on one side is still the row beside it on the other.
pub trait AlignmentLine: Copy {
    fn zero_based(self) -> Option<usize>;
}

impl AlignmentLine for usize {
    fn zero_based(self) -> Option<usize> {
        self.checked_sub(1)
    }
}

impl AlignmentLine for std::num::NonZeroU32 {
    fn zero_based(self) -> Option<usize> {
        Some(self.get() as usize - 1)
    }
}

pub fn build_split<L: AlignmentLine>(
    alignment: &[(Option<L>, Option<L>)],
    base: &str,
    buffer: &DisplayBuffer,
    folds: &[Run],
    cards: &[Card],
    columns: Option<usize>,
) -> (Doc, Doc) {
    let base_lines: Vec<&str> = base.lines().collect();
    let head_lines: Vec<&str> = buffer.text.lines().collect();
    let display_of_head = display_of_heads(buffer);
    // The display line of each ghost, by base line, so a card under a ghost
    // finds the row the ghost's base line is on.
    let mut display_of_ghost = std::collections::HashMap::new();
    for (display, row) in buffer.iter_rows().enumerate() {
        if let Row::Deleted { base_line } = row {
            display_of_ghost.insert(base_line, display);
        }
    }

    let reserved: usize = cards.iter().map(|c| c.rows).sum();
    let cards_by_line: Option<std::collections::HashMap<usize, Vec<&Card>>> = if cards.is_empty() {
        None
    } else {
        let mut map: std::collections::HashMap<usize, Vec<&Card>> =
            std::collections::HashMap::with_capacity(cards.len());
        for card in cards {
            map.entry(card.after_display_line).or_default().push(card);
        }
        Some(map)
    };
    let mut left = Builder::with_capacity(alignment.len() + reserved, base.len() + reserved, folds);
    let mut right = Builder::with_capacity(
        alignment.len() + reserved,
        buffer.text.len() + reserved,
        folds,
    );
    let mut next_fold = 0;
    // The last display line of the fold being skipped, while one is.
    let mut skip_to: Option<usize> = None;

    for &(base_line, head_line) in alignment {
        let base_line = base_line.and_then(AlignmentLine::zero_based);
        let head_line = head_line.and_then(AlignmentLine::zero_based);
        let display = head_line.and_then(|h| display_of_head.get(h).copied());

        if let Some(display) = display {
            if skip_to.is_some_and(|last| display <= last) {
                continue;
            }
            if let Some(run) = folds.get(next_fold).filter(|r| r.first == display) {
                for &expand in run.expanders(buffer.len()) {
                    left.push(DocRow::Divider {
                        run: next_fold,
                        expand,
                    });
                    right.push(DocRow::Divider {
                        run: next_fold,
                        expand,
                    });
                }
                next_fold += 1;
                skip_to = Some(run.last);
                continue;
            }
        }

        let head_status = display.and_then(|d| buffer.row(d)).and_then(|r| r.status());
        let left_line: SideLine = base_line.map(|b| {
            let tint = match head_status {
                None | Some(LineStatus::Modified) => Tint::Deleted,
                Some(_) => Tint::Plain,
            };
            (
                b,
                tint,
                base_lines.get(b).copied().unwrap_or(""),
                None,
                Some(b),
            )
        });
        let right_line: SideLine = match (display, head_status) {
            (Some(d), Some(status)) => {
                let tint = match status {
                    LineStatus::Added => Tint::Added,
                    LineStatus::Modified => Tint::Modified,
                    LineStatus::Unchanged => Tint::Plain,
                };
                Some((
                    d,
                    tint,
                    head_lines.get(d).copied().unwrap_or(""),
                    head_line,
                    None,
                ))
            }
            _ => None,
        };
        let (from_left, from_right) = (left.rows.len(), right.rows.len());
        let rows = left
            .push_side(left_line, columns)
            .max(right.push_side(right_line, columns));
        left.level(left_line, from_left, rows);
        right.level(right_line, from_right, rows);

        // A card under this row's head line, or under the ghost this row's
        // base line is in the unified buffer, takes its rows on its own
        // side. A rewritten line pairs its ghost with the line, so a row
        // can have both; the ghost's cards come first, as the stacked
        // layout has them, since the ghost is spliced above the line.
        if let Some(cards_by_line) = cards_by_line.as_ref() {
            let ghost = base_line.and_then(|b| display_of_ghost.get(&b).copied());
            let mut under: Vec<&Card> = Vec::new();
            if let Some(g) = ghost {
                if let Some(list) = cards_by_line.get(&g) {
                    under.extend(list.iter().copied());
                }
            }
            if let Some(d) = display {
                if let Some(list) = cards_by_line.get(&d) {
                    under.extend(list.iter().copied());
                }
            }
            if !under.is_empty() {
                let (from_left, from_right) = (left.rows.len(), right.rows.len());
                let on = |side| under.iter().copied().filter(move |c| c.side == side);
                let rows = left
                    .push_spacers(on(Side::Left))
                    .max(right.push_spacers(on(Side::Right)));
                left.fill_to(from_left, rows);
                right.fill_to(from_right, rows);
            }
        }
    }

    (left.finish(), right.finish())
}

// ---------------------------------------------------------------------------
// Folds
// ---------------------------------------------------------------------------

/// A run of unchanged display lines a divider stands for. The run has no
/// ghost in it, so its head lines are as consecutive as its display lines,
/// and `first_head` places it in the head file for the reveals, which are
/// in head lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Run {
    /// First and last display line hidden, inclusive.
    pub first: usize,
    pub last: usize,
    /// The head line `first` is.
    pub first_head: usize,
    /// The head lines of the run as the folds have it by default, which
    /// this is a piece of once the reveals have cut it: what Reset folds
    /// back to, and what a reveal has to overlap for Reset to be offered,
    /// so that the divider above a run revealed in the middle offers it.
    pub default_heads: (usize, usize),
}

impl Run {
    /// A run of the default folds, which is its own default.
    pub fn new(first: usize, last: usize, first_head: usize) -> Self {
        let last_head = first_head + (last - first);
        Self {
            first,
            last,
            first_head,
            default_heads: (first_head, last_head),
        }
    }

    /// The head line `last` is.
    pub fn last_head(&self) -> usize {
        self.first_head + (self.last - self.first)
    }

    /// How many lines the run hides.
    pub fn len(&self) -> usize {
        self.last - self.first + 1
    }

    /// The expanders the run's divider holds, top to bottom, a row each,
    /// as github.com chooses them: Up alone for a run that starts the file,
    /// which has no code above it to grow down, and Down alone for one
    /// that ends it; between two changes, All for a run one step opens
    /// whole, and Down over Up for a longer one. `len` is the length of
    /// the buffer the run is in.
    pub fn expanders(&self, len: usize) -> &'static [Expand] {
        if self.first == 0 {
            &[Expand::Up]
        } else if self.last + 1 >= len {
            &[Expand::Down]
        } else if self.len() <= REVEAL_STEP {
            &[Expand::All]
        } else {
            &[Expand::Down, Expand::Up]
        }
    }

    /// The head lines an expander reveals.
    pub fn reveals(&self, expand: Expand) -> (usize, usize) {
        match expand {
            Expand::Down => self.top(),
            Expand::Up => self.bottom(),
            Expand::All => self.whole(),
        }
    }

    /// The head lines Down reveals: the first `REVEAL_STEP` of the run,
    /// which follow the code above the divider.
    pub fn top(&self) -> (usize, usize) {
        (
            self.first_head,
            (self.first_head + REVEAL_STEP - 1).min(self.last_head()),
        )
    }

    /// The head lines Up reveals: the last `REVEAL_STEP` of the run,
    /// which lead into the code below the divider.
    pub fn bottom(&self) -> (usize, usize) {
        (
            (self.last_head() + 1)
                .saturating_sub(REVEAL_STEP)
                .max(self.first_head),
            self.last_head(),
        )
    }

    /// The head lines All reveals: every one.
    pub fn whole(&self) -> (usize, usize) {
        (self.first_head, self.last_head())
    }
}

/// A hunk as a git header counts it: how many lines of each file come
/// before it, and how many of each it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HunkRange {
    pub old_before: usize,
    pub old_count: usize,
    pub new_before: usize,
    pub new_count: usize,
}

impl HunkRange {
    /// The header's ranges, as git writes them: `@@ -12,7 +12,8 @@`, a
    /// count of one left off, and an empty side numbered by the line
    /// before it.
    pub fn header(&self) -> String {
        let side = |before: usize, count: usize| match count {
            0 => format!("{before},0"),
            1 => format!("{}", before + 1),
            n => format!("{},{n}", before + 1),
        };
        format!(
            "@@ -{} +{} @@",
            side(self.old_before, self.old_count),
            side(self.new_before, self.new_count)
        )
    }
}

/// The hunk shown below each divider, by fold: the display lines from the
/// one after its run up to the next run, or to the end of the buffer.
/// `None` for a run that ends the buffer, which has nothing below it and,
/// as on github.com, no header. Every ghost and every unchanged line is a
/// line of the base, in order, and every line that is not a ghost is one
/// of the head, so one pass counts both.
///
/// `None` too for a fold past the end of `buffer`. The divider layer's
/// labels read the file and the doc's folds, and when a reload shortens
/// the file they run once with the new buffer and the old folds, before
/// the doc is rebuilt and the folds catch up.
pub fn hunks_below(buffer: &DisplayBuffer, folds: &[Run]) -> Vec<Option<HunkRange>> {
    // The base and head lines before each display line, and past the last.
    let mut before = Vec::with_capacity(buffer.len() + 1);
    let (mut old, mut new) = (0, 0);
    before.push((old, new));
    for row in buffer.iter_rows() {
        match row {
            Row::Deleted { .. } => old += 1,
            Row::Head {
                status: LineStatus::Unchanged,
                ..
            } => {
                old += 1;
                new += 1;
            }
            Row::Head { .. } => new += 1,
        }
        before.push((old, new));
    }
    folds
        .iter()
        .enumerate()
        .map(|(i, run)| {
            let start = run.last + 1;
            if start >= buffer.len() {
                return None;
            }
            let end = folds.get(i + 1).map_or(buffer.len(), |next| next.first);
            if end > buffer.len() || start > end {
                return None;
            }
            let ((old_before, new_before), (old_end, new_end)) = (before[start], before[end]);
            Some(HunkRange {
                old_before,
                old_count: old_end - old_before,
                new_before,
                new_count: new_end - new_before,
            })
        })
        .collect()
}

/// What each divider's row says, by fold: the header of the hunk below
/// it, `@@ -1473,6 +1509,7 @@ impl Manifest {`, with the context git
/// would give it from `base`, the base file's text, when there is one.
/// `None` where `hunks_below` has no hunk.
pub fn hunk_labels(
    buffer: &DisplayBuffer,
    base: Option<&str>,
    folds: &[Run],
) -> Vec<Option<String>> {
    let base: Option<Vec<&str>> = base.map(|base| base.lines().collect());
    hunks_below(buffer, folds)
        .into_iter()
        .map(|hunk| {
            let hunk = hunk?;
            let context = base
                .as_deref()
                .and_then(|base| perch_git::hunk_context(base, hunk.old_before));
            Some(match context {
                Some(context) => format!("{} {context}", hunk.header()),
                None => hunk.header(),
            })
        })
        .collect()
}

/// The default folds of a buffer: every run of unchanged display lines,
/// less the context at each end that touches something, where what is
/// left to hide is more than six lines. A divider over six lines or fewer
/// is worse than the lines, so such a run is shown whole; the same rule
/// governs the pieces a reveal leaves. The run at the top of the file
/// keeps its context before the first change and folds from line one; the
/// run at the bottom keeps its context after the last and folds to the
/// end. A buffer that is one run has nothing to fold around and gives none.
///
/// What a run is folded around is a change, a ghost, or a line in
/// `anchors`, which are inclusive head line ranges, zero based: the
/// reader's threads from their first line to their last, and GitHub's
/// review comments. A line an anchor sits on is never folded.
pub fn runs(buffer: &DisplayBuffer, anchors: &[(usize, usize)]) -> Vec<Run> {
    let len = buffer.len();
    let display_of_head = display_of_heads(buffer);
    let mut anchored = vec![false; len];
    for &(first, last) in anchors {
        for head in first..=last.max(first) {
            if let Some(&display) = display_of_head.get(head) {
                anchored[display] = true;
            }
        }
    }
    let foldable = |display: usize| {
        buffer.row(display).and_then(Row::status) == Some(LineStatus::Unchanged)
            && !anchored[display]
    };

    let mut out = Vec::new();
    let mut display = 0;
    while display < len {
        if !foldable(display) {
            display += 1;
            continue;
        }
        let start = display;
        while display < len && foldable(display) {
            display += 1;
        }
        let end = display - 1;

        let at_top = start == 0;
        let at_bottom = end + 1 == len;
        if at_top && at_bottom {
            continue;
        }
        // A run no longer than its context at both ends has nothing left
        // to hide.
        if end - start < 2 * CONTEXT_LINES {
            continue;
        }
        let first = if at_top { start } else { start + CONTEXT_LINES };
        let last = if at_bottom { end } else { end - CONTEXT_LINES };
        // Six lines or fewer left to hide: shown whole, as a reveal's piece
        // of that size is.
        if first > last || last - first < 2 * CONTEXT_LINES {
            continue;
        }
        let Some(first_head) = buffer.head_line(first) else {
            continue;
        };
        out.push(Run::new(first, last, first_head));
    }
    out
}

/// The head line ranges the reader asked to see, inclusive and zero based.
/// Kept as they were added rather than merged, so the set here is the set
/// the store has, and a reset removes the same rows from both.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reveals(BTreeSet<(usize, usize)>);

impl Reveals {
    pub fn add(&mut self, first: usize, last: usize) {
        self.0.insert((first.min(last), first.max(last)));
    }

    /// Forget every reveal that overlaps a range: a divider's Reset.
    pub fn remove_overlapping(&mut self, first: usize, last: usize) {
        self.0.retain(|&(a, b)| b < first || a > last);
    }

    /// Whether any reveal overlaps a range: whether a divider offers Reset.
    pub fn overlaps(&self, first: usize, last: usize) -> bool {
        self.0.iter().any(|&(a, b)| a <= last && b >= first)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The ranges, first line first.
    pub fn iter(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.0.iter().copied()
    }

    /// The runs with the reveals cut out of them: a run a reveal overlaps
    /// is cut back to what the reveal leaves, on either side of it, and a
    /// run a reveal covers is gone. A piece cut down to twice the context
    /// or less is shown whole, as a run that short is by default: a
    /// divider hiding two lines is worse than the two lines. A run no
    /// reveal touched is as the folds gave it.
    pub fn apply(&self, runs: &[Run]) -> Vec<Run> {
        let mut out = Vec::with_capacity(runs.len());
        for run in runs {
            let whole = (run.first_head, run.last_head());
            let mut pieces = vec![whole];
            for &(a, b) in &self.0 {
                pieces = pieces
                    .into_iter()
                    .flat_map(|(p0, p1)| {
                        if b < p0 || a > p1 {
                            return vec![(p0, p1)];
                        }
                        let mut left = Vec::with_capacity(2);
                        if a > p0 {
                            left.push((p0, a - 1));
                        }
                        if b < p1 {
                            left.push((b + 1, p1));
                        }
                        left
                    })
                    .collect();
            }
            for (p0, p1) in pieces {
                if (p0, p1) != whole && p1 - p0 < 2 * CONTEXT_LINES {
                    continue;
                }
                out.push(Run {
                    first: run.first + (p0 - run.first_head),
                    last: run.first + (p1 - run.first_head),
                    first_head: p0,
                    default_heads: run.default_heads,
                });
            }
        }
        out
    }
}

/// The runs a divider's Reset folds back, as the head ranges of their
/// defaults: the run the divider is a piece of, and every run of
/// `defaults` that the reveals took whole, divider and all, which this
/// divider is the nearest one above, or the nearest below when none is
/// above it. Reset is offered when a reveal overlaps any of them, and folds
/// them all back. `folds` are the runs as the document has them, in order.
/// With no divider left in the file nothing carries a run's Reset.
pub fn reset_ranges(folds: &[Run], defaults: &[Run], divider: Run) -> Vec<(usize, usize)> {
    let mut out = vec![divider.default_heads];
    for run in defaults {
        if folds.iter().any(|f| f.default_heads == run.default_heads) {
            continue;
        }
        let carrier = folds
            .iter()
            .rfind(|f| f.last < run.first)
            .or_else(|| folds.first());
        if carrier == Some(&divider) {
            out.push(run.default_heads);
        }
    }
    out
}

/// The set the store holds for a file, as it was loaded.
impl FromIterator<(usize, usize)> for Reveals {
    fn from_iter<I: IntoIterator<Item = (usize, usize)>>(ranges: I) -> Self {
        let mut out = Self::default();
        for (first, last) in ranges {
            out.add(first, last);
        }
        out
    }
}

// ---------------------------------------------------------------------------
// The edit from one document to the next
// ---------------------------------------------------------------------------

/// What changes between one document and the next, as one region: the
/// rows after the longest common prefix and before the longest common
/// suffix, in both, and the same as bytes of each text, whole rows with
/// their newlines. Replacing the old bytes with the new is the one edit
/// that turns the old text into the new.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region {
    pub old_rows: std::ops::Range<usize>,
    pub new_rows: std::ops::Range<usize>,
    pub old_bytes: std::ops::Range<usize>,
    pub new_bytes: std::ops::Range<usize>,
}

impl Region {
    /// How many rows the edit adds, negative when it takes some away.
    pub fn row_delta(&self) -> isize {
        self.new_rows.len() as isize - self.old_rows.len() as isize
    }

    /// How many bytes the edit adds, negative when it takes some away.
    pub fn byte_delta(&self) -> isize {
        self.new_bytes.len() as isize - self.old_bytes.len() as isize
    }
}

/// The region that turns `old` into `new`, or `None` when the two read the
/// same. Rows are compared as what they are and what they say, so a
/// divider that moved is not taken for the line now in its place, and a
/// divider whose run is the same is the same row wherever the run sits
/// in the folds.
pub fn changed_region(old: &Doc, new: &Doc) -> Option<Region> {
    region_by(old, new, Doc::same_row)
}

/// [`changed_region`] between documents over two buffers of a file, one
/// reloaded after the other was written to: a line after an added one is
/// the same line under another number.
pub fn changed_region_renumbered(old: &Doc, new: &Doc) -> Option<Region> {
    region_by(old, new, Doc::same_row_renumbered)
}

fn region_by(
    old: &Doc,
    new: &Doc,
    same: impl Fn(&Doc, usize, &Doc, usize) -> bool,
) -> Option<Region> {
    let shorter = old.len().min(new.len());
    let mut prefix = 0;
    while prefix < shorter && same(old, prefix, new, prefix) {
        prefix += 1;
    }
    if prefix == old.len() && prefix == new.len() {
        return None;
    }
    let mut suffix = 0;
    while suffix < shorter - prefix
        && same(old, old.len() - 1 - suffix, new, new.len() - 1 - suffix)
    {
        suffix += 1;
    }
    let (old_end, new_end) = (old.len() - suffix, new.len() - suffix);
    Some(Region {
        old_rows: prefix..old_end,
        new_rows: prefix..new_end,
        old_bytes: old.offset_of_row(prefix)..old.offset_of_row(old_end),
        new_bytes: new.offset_of_row(prefix)..new.offset_of_row(new_end),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use perch_git::file_diff;

    fn line(display: usize, tint: Tint) -> DocRow {
        DocRow::Line { display, tint }
    }

    /// The unified buffer for a base and a head.
    fn buffer(base: &str, head: &str) -> DisplayBuffer {
        DisplayBuffer::unified(head, base, &file_diff(base, head))
    }

    /// Both sides of a split for a base and a head, as the view builds them.
    fn split(base: &str, head: &str) -> (Doc, Doc) {
        let diff = file_diff(base, head);
        let alignment = perch_git::alignment(&diff, base, head);
        let buffer = DisplayBuffer::unified(head, base, &diff);
        build_split(&alignment, base, &buffer, &[], &[], None)
    }

    fn lines(doc: &Doc) -> Vec<&str> {
        doc.text.lines().collect()
    }

    /// `n` lines of context, numbered from `from`.
    fn context(from: usize, n: usize) -> String {
        (from..from + n).map(|i| format!("line {i}\n")).collect()
    }

    /// A head of `before` unchanged lines, then a changed one, then `after`
    /// unchanged lines, with the base the same but for the changed line.
    fn one_change(before: usize, after: usize) -> DisplayBuffer {
        let base = format!("{}old\n{}", context(0, before), context(before, after));
        let head = format!("{}new\n{}", context(0, before), context(before, after));
        buffer(&base, &head)
    }

    /// A changed first line, `between` unchanged lines, and a changed last
    /// line, so the only run is the one between the two.
    fn two_changes(between: usize) -> DisplayBuffer {
        let context = context(0, between);
        let base = format!("old top\n{context}old bottom\n");
        let head = format!("new top\n{context}new bottom\n");
        buffer(&base, &head)
    }

    // The stacked document over the buffer as it is.

    #[test]
    fn the_stacked_document_is_the_buffer_with_a_tint_per_row() {
        // a, ghost(b), B, c, ghost(d).
        let b = buffer("a\nb\nc\nd\n", "a\nB\nc\n");
        let doc = build(&b, &[], &[], None);
        assert_eq!(doc.text, &*b.text);
        assert_eq!(
            doc.rows,
            vec![
                line(0, Tint::Plain),
                line(1, Tint::Deleted),
                line(2, Tint::Modified),
                line(3, Tint::Plain),
                line(4, Tint::Deleted)
            ]
        );
        for display in 0..b.len() {
            assert_eq!(doc.display_line(display), Some(display));
            assert_eq!(doc.row_of_display(display), Some(display));
            assert_eq!(doc.head_line(display), b.head_line(display));
        }
        for head in 0..3 {
            assert_eq!(
                doc.row_of_head(head),
                b.display_line(head),
                "head line {head}"
            );
        }
        assert_eq!(doc.row_of_head(3), None, "no fourth head line");
    }

    #[test]
    fn a_click_on_a_real_line_maps_to_the_head_file_and_a_ghost_to_nothing() {
        // Display: a, ghost(b), B, c. Offset 0 is the first head line; the
        // ghost is nowhere; the line after the ghost is head line 1, not
        // display line 2.
        let doc = build(&buffer("a\nb\nc\n", "a\nB\nc\n"), &[], &[], None);
        assert_eq!(doc.head_position(0), Some((0, 0)));
        let ghost: usize = doc.text.lines().take(1).map(|l| l.len() + 1).sum();
        assert_eq!(
            doc.head_position(ghost),
            None,
            "a deleted line has no position in the head file"
        );
        let after: usize = doc.text.lines().take(2).map(|l| l.len() + 1).sum();
        assert_eq!(doc.head_position(after), Some((1, 0)));
        assert_eq!(
            doc.head_position(after + 1),
            Some((1, 1)),
            "columns are byte offsets within the line"
        );
    }

    #[test]
    fn an_empty_buffer_is_an_empty_document() {
        let doc = build(&DisplayBuffer::plain(""), &[], &[], None);
        assert_eq!(doc.len(), 0);
        assert_eq!(doc.text, "");
        assert_eq!(doc.nearest_display_line(0), None);
        assert_eq!(doc.head_position(0), None);
    }

    // The split.

    #[test]
    fn the_two_sides_have_the_same_rows_and_an_unchanged_file_is_untinted() {
        let (left, right) = split("a\nb\nc\n", "a\nb\nc\n");
        assert_eq!(lines(&left), lines(&right));
        assert_eq!(
            left.rows,
            vec![
                line(0, Tint::Plain),
                line(1, Tint::Plain),
                line(2, Tint::Plain)
            ]
        );
        assert_eq!(right.rows, left.rows);
    }

    #[test]
    fn an_added_line_leaves_a_filler_on_the_left() {
        let (left, right) = split("a\nb\n", "a\nx\nb\n");
        assert_eq!(lines(&left), vec!["a", "", "b"]);
        assert_eq!(lines(&right), vec!["a", "x", "b"]);
        assert_eq!(
            left.rows,
            vec![line(0, Tint::Plain), DocRow::Filler, line(1, Tint::Plain)]
        );
        assert_eq!(
            right.rows,
            vec![
                line(0, Tint::Plain),
                line(1, Tint::Added),
                line(2, Tint::Plain)
            ]
        );
        assert_eq!(
            left.display_line(1),
            None,
            "a filler is no line of the base"
        );
        assert_eq!(
            left.display_line(2),
            Some(1),
            "the base's second line is on the third row"
        );
    }

    #[test]
    fn a_removed_line_leaves_a_filler_on_the_right() {
        let (left, right) = split("a\nb\nc\n", "a\nc\n");
        assert_eq!(lines(&left), vec!["a", "b", "c"]);
        assert_eq!(lines(&right), vec!["a", "", "c"]);
        assert_eq!(
            left.rows,
            vec![
                line(0, Tint::Plain),
                line(1, Tint::Deleted),
                line(2, Tint::Plain)
            ]
        );
        // The right's lines are the unified buffer's display lines, which
        // has the ghost of b at display line 1: c is display line 2.
        assert_eq!(
            right.rows,
            vec![line(0, Tint::Plain), DocRow::Filler, line(2, Tint::Plain)]
        );
        assert_eq!(right.head_line(2), Some(1));
        assert_eq!(right.row_of_head(1), Some(2));
    }

    #[test]
    fn a_rewritten_line_is_old_on_the_left_and_new_on_the_right() {
        let (left, right) = split("a\nb\nc\n", "a\nB\nc\n");
        assert_eq!(lines(&left), vec!["a", "b", "c"]);
        assert_eq!(lines(&right), vec!["a", "B", "c"]);
        assert_eq!(left.rows[1], line(1, Tint::Deleted));
        assert_eq!(right.rows[1], line(2, Tint::Modified));
    }

    #[test]
    fn a_modification_that_grew_pairs_what_it_can_and_fills_the_rest() {
        // One line became three: the first is beside the old one, the other
        // two sit against fillers.
        let (left, right) = split("a\nb\nc\n", "a\nB\nB2\nB3\nc\n");
        assert_eq!(lines(&left), vec!["a", "b", "", "", "c"]);
        assert_eq!(lines(&right), vec!["a", "B", "B2", "B3", "c"]);
        assert_eq!(
            left.rows,
            vec![
                line(0, Tint::Plain),
                line(1, Tint::Deleted),
                DocRow::Filler,
                DocRow::Filler,
                line(2, Tint::Plain)
            ]
        );
        assert_eq!(
            right.rows,
            vec![
                line(0, Tint::Plain),
                line(2, Tint::Modified),
                line(3, Tint::Modified),
                line(4, Tint::Modified),
                line(5, Tint::Plain)
            ]
        );
    }

    #[test]
    fn every_line_of_each_side_appears_once_in_order() {
        let base = "one\ntwo\nthree\nfour\nfive\n";
        let head = "one\n2\nthree\nfour and a half\nfive\nsix\n";
        let (left, right) = split(base, head);
        let left_text: Vec<&str> = lines(&left).into_iter().filter(|l| !l.is_empty()).collect();
        let right_text: Vec<&str> = lines(&right)
            .into_iter()
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(left_text, base.lines().collect::<Vec<_>>());
        assert_eq!(right_text, head.lines().collect::<Vec<_>>());
        let base_lines: Vec<usize> = (0..left.len())
            .filter_map(|r| left.display_line(r))
            .collect();
        assert_eq!(base_lines, (0..5).collect::<Vec<_>>());
        let head_lines: Vec<usize> = (0..right.len())
            .filter_map(|r| right.head_line(r))
            .collect();
        assert_eq!(head_lines, (0..6).collect::<Vec<_>>());
    }

    #[test]
    fn the_documents_end_with_a_newline_like_the_unified_buffer() {
        let (left, right) = split("a\n", "a\nb\n");
        assert_eq!(left.text, "a\n\n");
        assert_eq!(right.text, "a\nb\n");
        assert_eq!(left.text.lines().count(), left.len());
        assert_eq!(right.text.lines().count(), right.len());
    }

    #[test]
    fn the_head_side_maps_rows_back_to_display_lines() {
        // base a b c d; head a B c: b rewritten, d removed. The unified
        // buffer is a, ghost(b), B, c, ghost(d): head line 1 is display
        // line 2, and the split's fourth row is a filler.
        let (_, right) = split("a\nb\nc\nd\n", "a\nB\nc\n");
        assert_eq!(right.display_line(1), Some(2));
        assert_eq!(right.display_line(3), None);
        assert_eq!(
            right.nearest_display_line(3),
            Some(3),
            "the row above, c, when nothing follows"
        );
        assert_eq!(right.row_of_head(2), Some(2));
        assert_eq!(right.row_of_display(2), Some(1));
        assert_eq!(
            right.row_of_display(1),
            None,
            "the ghost is on no row of the head side"
        );
        // A click on the filler row is nowhere; on B it is head line 1.
        let filler: usize = right.text.lines().take(3).map(|l| l.len() + 1).sum();
        assert_eq!(right.head_position(filler), None);
        assert_eq!(right.head_position(2), Some((1, 0)));
    }

    // Dividers and spacers in the built documents.

    #[test]
    fn a_fold_is_one_divider_row_and_its_lines_are_on_no_row() {
        let b = two_changes(20);
        // Hide display lines 5 to 10.
        let fold = Run::new(5, 10, 4);
        let doc = build(&b, &[fold], &[], None);
        assert_eq!(doc.len(), b.len() - 6 + 1);
        assert_eq!(
            doc.rows[5],
            DocRow::Divider {
                run: 0,
                expand: Expand::All
            }
        );
        assert_eq!(
            doc.text.lines().nth(5),
            Some(""),
            "the divider's row is blank text"
        );
        assert_eq!(doc.rows[6], line(11, Tint::Plain));
        assert_eq!(doc.row_of_display(7), None);
        assert_eq!(doc.row_of_display(11), Some(6));
        assert_eq!(
            doc.row_of_head(10),
            Some(6),
            "head line 10 is display line 11"
        );
        assert_eq!(doc.display_line(5), None);
        assert_eq!(doc.nearest_display_line(5), Some(11));
        assert_eq!(doc.head_line(5), None);
    }

    #[test]
    fn a_card_reserves_its_rows_under_its_line() {
        let b = two_changes(4);
        let card = Card {
            id: CardId::Thread("t1".into()),
            after_display_line: 2,
            rows: 3,
            side: Side::Right,
        };
        let doc = build(&b, &[], std::slice::from_ref(&card), None);
        assert_eq!(doc.len(), b.len() + 3);
        assert_eq!(doc.rows[2], line(2, Tint::Plain));
        for row in 0..3 {
            assert_eq!(
                doc.rows[3 + row],
                DocRow::Spacer {
                    card: 0,
                    row: row as u32
                }
            );
            assert_eq!(doc.card_id(0), Some(&card.id));
            assert_eq!(doc.text.lines().nth(3 + row), Some(""));
        }
        assert_eq!(doc.rows[6], line(3, Tint::Plain));
        assert_eq!(doc.row_of_display(3), Some(6));
        assert_eq!(doc.nearest_display_line(4), Some(3));
        assert_eq!(doc.cards(), &[(card.id.clone(), 3)]);
        assert_eq!(doc.first_spacer_row(&card.id), Some(3));
        assert_eq!(doc.card_span(&card.id), Some(3..6));
        assert_eq!(doc.first_spacer_row(&CardId::Thread("t2".into())), None);
        assert_eq!(doc.card_span(&CardId::Thread("t2".into())), None);
    }

    #[test]
    fn a_cards_rows_have_the_line_they_are_under_behind_them() {
        let b = buffer("a\nc\n", "a\nb\nc\n");
        let card = |id: &str, rows| Card {
            id: CardId::Thread(id.into()),
            after_display_line: 1,
            rows,
            side: Side::Right,
        };
        let doc = build(&b, &[], &[card("t1", 2), card("t2", 1)], None);
        assert_eq!(doc.rows[1], line(1, Tint::Added));
        for row in 1..5 {
            assert_eq!(doc.behind(row), &line(1, Tint::Added), "row {row}");
        }
        assert_eq!(doc.behind(0), &line(0, Tint::Plain));
        assert_eq!(doc.behind(5), &line(2, Tint::Plain));
    }

    #[test]
    fn two_cards_under_one_line_stack_in_the_order_they_were_given() {
        let b = two_changes(4);
        let first = Card {
            id: CardId::Thread("t1".into()),
            after_display_line: 2,
            rows: 2,
            side: Side::Right,
        };
        let second = Card {
            id: CardId::Thread("t2".into()),
            after_display_line: 2,
            rows: 1,
            side: Side::Right,
        };
        let doc = build(&b, &[], &[first.clone(), second.clone()], None);
        assert_eq!(doc.len(), b.len() + 3);
        assert_eq!(doc.rows[2], line(2, Tint::Plain));
        assert_eq!(doc.rows[3], DocRow::Spacer { card: 0, row: 0 });
        assert_eq!(doc.rows[4], DocRow::Spacer { card: 0, row: 1 });
        assert_eq!(doc.rows[5], DocRow::Spacer { card: 1, row: 0 });
        assert_eq!(doc.card_id(0), Some(&first.id));
        assert_eq!(doc.card_id(1), Some(&second.id));
        assert_eq!(doc.rows[6], line(3, Tint::Plain));
        assert_eq!(
            doc.cards(),
            &[(first.id.clone(), 3), (second.id.clone(), 5)]
        );
        // Given the other way round, they stack the other way round.
        let doc = build(&b, &[], &[second.clone(), first.clone()], None);
        assert_eq!(doc.cards(), &[(second.id, 3), (first.id, 4)]);
        // A card under a folded line is not placed, and is not a card of
        // the document.
        let folded = Card {
            id: CardId::Thread("t3".into()),
            after_display_line: 7,
            rows: 2,
            side: Side::Right,
        };
        let doc = build(
            &two_changes(20),
            &[Run::new(5, 10, 4)],
            std::slice::from_ref(&folded),
            None,
        );
        assert!(doc.cards().is_empty());
        assert_eq!(doc.first_spacer_row(&folded.id), None);
    }

    #[test]
    fn a_readers_card_a_github_card_and_the_composer_under_one_line_stack_in_that_order() {
        let b = two_changes(4);
        let cards = [
            Card {
                id: CardId::Thread("t1".into()),
                after_display_line: 2,
                rows: 2,
                side: Side::Right,
            },
            Card {
                id: CardId::Thread("gh-7".into()),
                after_display_line: 2,
                rows: 3,
                side: Side::Right,
            },
            Card {
                id: CardId::Composer,
                after_display_line: 2,
                rows: 1,
                side: Side::Right,
            },
        ];
        let doc = build(&b, &[], &cards, None);
        assert_eq!(doc.len(), b.len() + 6);
        assert_eq!(doc.rows[2], line(2, Tint::Plain));
        assert_eq!(
            doc.cards(),
            &[
                (CardId::Thread("t1".into()), 3),
                (CardId::Thread("gh-7".into()), 5),
                (CardId::Composer, 8)
            ]
        );
        assert_eq!(doc.card_span(&CardId::Thread("t1".into())), Some(3..5));
        assert_eq!(doc.card_span(&CardId::Thread("gh-7".into())), Some(5..8));
        assert_eq!(doc.card_span(&CardId::Composer), Some(8..9));
        for row in 3..9 {
            assert!(
                matches!(doc.rows[row], DocRow::Spacer { .. }),
                "row {row} is a spacer"
            );
            assert_eq!(doc.line(row), "");
        }
        assert_eq!(doc.rows[9], line(3, Tint::Plain));
        assert_eq!(doc.row_of_display(3), Some(9));
        // The split has the same three on the head side, whose lines they
        // are on, and fillers beside them on the base side.
        let base = format!("old top\n{}old bottom\n", context(0, 4));
        let head = format!("new top\n{}new bottom\n", context(0, 4));
        let diff = file_diff(&base, &head);
        let alignment = perch_git::alignment(&diff, &base, &head);
        let (left, right) = build_split(&alignment, &base, &b, &[], &cards, None);
        assert_eq!(left.len(), right.len());
        assert_eq!(
            right.cards(),
            &[
                (CardId::Thread("t1".into()), 2),
                (CardId::Thread("gh-7".into()), 4),
                (CardId::Composer, 7)
            ]
        );
        assert!(left.cards().is_empty());
        assert!(left.rows[2..8].iter().all(|r| *r == DocRow::Filler));
    }

    // Word wrap.

    fn wrap(display: usize, tint: Tint) -> DocRow {
        DocRow::Wrap { display, tint }
    }

    /// A head with one long line between two short ones, its long line
    /// indented and changed from the base's.
    fn long_line() -> DisplayBuffer {
        let base = "fn f() {\n    short();\n}\n";
        let head = "fn f() {\n    call(first_argument, second_argument, third_argument);\n}\n";
        buffer(base, head)
    }

    #[test]
    fn a_long_line_goes_on_rows_of_its_own_under_it_after_its_indent() {
        let b = long_line();
        let doc = build(&b, &[], &[], Some(30));
        // fn f() {, ghost(short), the call on three rows, }.
        assert_eq!(
            doc.rows,
            vec![
                line(0, Tint::Plain),
                line(1, Tint::Deleted),
                line(2, Tint::Modified),
                wrap(2, Tint::Modified),
                wrap(2, Tint::Modified),
                line(3, Tint::Plain),
            ]
        );
        assert_eq!(
            lines(&doc)[2..5],
            [
                "    call(first_argument, ",
                "    second_argument, ",
                "    third_argument);"
            ]
        );
        // The line is on the row it starts on, and each of its rows is it.
        assert_eq!(doc.row_of_display(2), Some(2));
        assert_eq!(doc.row_of_head(1), Some(2));
        assert_eq!(doc.row_of_display(3), Some(5));
        for row in 2..5 {
            assert_eq!(doc.display_line(row), Some(2));
            assert_eq!(doc.head_line(row), Some(1));
            assert_eq!(doc.lead(row), 2);
            assert_eq!(doc.line_rows(row), 2..5);
        }
        assert_eq!(
            doc.source_line(3),
            "    call(first_argument, second_argument, third_argument);"
        );
        // Unwrapped, the same buffer is the buffer.
        assert_eq!(build(&b, &[], &[], None).text, &*b.text);
        assert_eq!(build(&b, &[], &[], Some(80)).text, &*b.text);
    }

    #[test]
    fn every_column_of_a_wrapped_line_is_found_again_from_its_offset() {
        let b = long_line();
        let doc = build(&b, &[], &[], Some(30));
        let source = doc.source_line(2).into_owned();
        for column in 0..=source.len() {
            let offset = doc.offset_at(2, column);
            assert_eq!(doc.locate(offset), (2, column), "column {column}");
            assert_eq!(doc.head_position(offset), Some((1, column)));
        }
        // A column where the line breaks is the start of the next row, or
        // for the end of a range, the end of the row before.
        let second = source.find("second").unwrap();
        assert_eq!(doc.offset_at(2, second), doc.offset_of_row(3) + 4);
        assert_eq!(
            doc.end_offset_at(2, second),
            doc.offset_of_row(2) + doc.line(2).len()
        );
        // The indent a row repeats is no part of the line: an offset in
        // it is at the start of the row's piece.
        assert_eq!(doc.locate(doc.offset_of_row(3) + 1), (2, second));
        // Past the line, its end.
        assert_eq!(
            doc.offset_at(2, 999),
            doc.offset_of_row(4) + doc.line(4).len()
        );
    }

    #[test]
    fn a_copy_across_a_wrapped_line_is_the_line_as_the_file_has_it() {
        let b = long_line();
        let doc = build(&b, &[], &[], Some(30));
        let whole = doc.copy(0, doc.text.len());
        assert_eq!(whole, &*b.text, "the ghost and all, one line each");
        let call = doc.copy(doc.offset_of_row(2), doc.offset_of_row(5));
        assert_eq!(
            call,
            "    call(first_argument, second_argument, third_argument);\n"
        );
        // From inside one row's piece to inside the next's.
        let from = doc.offset_at(2, 9);
        let to = doc.offset_at(2, 31);
        assert_eq!(doc.copy(from, to), "first_argument, second");
    }

    #[test]
    fn a_card_under_a_wrapped_line_is_under_its_last_row() {
        let b = long_line();
        let card = Card {
            id: CardId::Thread("t1".into()),
            after_display_line: 2,
            rows: 2,
            side: Side::Right,
        };
        let doc = build(&b, &[], std::slice::from_ref(&card), Some(30));
        assert_eq!(doc.first_spacer_row(&card.id), Some(5));
        assert_eq!(
            doc.line_rows(2),
            2..5,
            "the spacers are no part of the line"
        );
    }

    #[test]
    fn a_split_gives_the_line_beside_a_wrapped_one_blank_rows_to_match() {
        let base = "fn f() {\n    short();\n}\n";
        let head = "fn f() {\n    call(first_argument, second_argument, third_argument);\n    added();\n}\n";
        let diff = file_diff(base, head);
        let alignment = perch_git::alignment(&diff, base, head);
        let b = DisplayBuffer::unified(head, base, &diff);
        let (left, right) = build_split(&alignment, base, &b, &[], &[], Some(30));
        assert_eq!(left.len(), right.len(), "the sides stay level");
        // The rewritten line: three rows on the right, the old line and
        // two blank rows of it on the left, tinted as it is.
        let row = right.row_of_head(1).unwrap();
        assert_eq!(right.line_rows(row), row..row + 3);
        assert_eq!(left.line_rows(row), row..row + 3);
        assert_eq!(left.rows[row + 1], wrap(1, Tint::Deleted));
        assert_eq!(left.line(row + 1), "");
        assert_eq!(left.source_line(row), "    short();");
        // The blank rows are the line's end: a caret past it lands on the
        // row the line is on, not on a blank one.
        assert_eq!(left.offset_at(row, 999), left.offset_of_row(row) + 12);
        // The added line has a filler beside it, as without wrapping.
        let added = right.row_of_head(2).unwrap();
        assert_eq!(left.rows[added], DocRow::Filler);
        // Unwrapped, as it was.
        let (plain_left, plain_right) = build_split(&alignment, base, &b, &[], &[], None);
        assert!(plain_left
            .rows
            .iter()
            .all(|r| !matches!(r, DocRow::Wrap { .. })));
        assert!(plain_right
            .rows
            .iter()
            .all(|r| !matches!(r, DocRow::Wrap { .. })));
    }

    #[test]
    fn rewrapping_at_another_width_is_one_region() {
        let b = long_line();
        let narrow = build(&b, &[], &[], Some(30));
        let wide = build(&b, &[], &[], None);
        let region = changed_region(&wide, &narrow).unwrap();
        assert_eq!(region.old_rows, 2..3);
        assert_eq!(region.new_rows, 2..5);
    }

    // The estimate.

    /// A thread of the given message bodies, with nothing else about it
    /// mattering to the estimate.
    fn thread_of(bodies: &[&str]) -> CommentThread {
        use perch_core::{Author, CommentMessage, ThreadOrigin};
        let at = "2026-09-18T09:59:00Z".parse().unwrap();
        CommentThread {
            id: "t1".into(),
            worktree_id: "wt".into(),
            origin: ThreadOrigin::Local,
            remote: None,
            anchor: None,
            outdated: false,
            resolved: false,
            can_resolve: false,
            created_at: at,
            messages: bodies
                .iter()
                .enumerate()
                .map(|(i, body)| CommentMessage {
                    id: format!("m{i}"),
                    thread_id: "t1".into(),
                    origin: ThreadOrigin::Local,
                    author: if i % 2 == 0 {
                        Author::User
                    } else {
                        Author::Agent {
                            backend: "claude-code".into(),
                            model: "sonnet".into(),
                        }
                    },
                    body: body.to_string(),
                    created_at: at,
                    run: None,
                    remote_id: None,
                    handle: None,
                    html_url: None,
                    diff_hunk: None,
                    reactions: Default::default(),
                })
                .collect(),
        }
    }

    #[test]
    fn a_short_thread_is_its_lines_plus_the_chrome() {
        // One line, its byline and gap, and the header, the Follow up box
        // and the foot.
        let (message, chrome) = (ROWS_PER_MESSAGE, CARD_CHROME_ROWS);
        assert_eq!(
            estimate_rows(&thread_of(&["why?"]), false),
            1 + message + chrome
        );
        // A question and a three-line answer with a blank line in it:
        // every line counts, blank ones too, since they are gaps.
        assert_eq!(
            estimate_rows(&thread_of(&["why?", "because\n\nof this"]), false),
            (1 + message) + (3 + message) + chrome
        );
        // A line wraps at eighty columns: 200 characters are three rows.
        let long_line = "x".repeat(200);
        assert_eq!(
            estimate_rows(&thread_of(&[&long_line]), false),
            3 + message + chrome
        );
        assert_eq!(
            estimate_rows(&thread_of(&[&"y".repeat(80)]), false),
            1 + message + chrome,
            "eighty fit on one"
        );
        // A thread with no messages yet is the chrome alone.
        assert_eq!(estimate_rows(&thread_of(&[]), false), CARD_CHROME_ROWS);
    }

    #[test]
    fn a_long_thread_is_all_its_lines() {
        let hundred_lines = (0..100)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            estimate_rows(&thread_of(&["why?", &hundred_lines]), false),
            (1 + ROWS_PER_MESSAGE) + (100 + ROWS_PER_MESSAGE) + CARD_CHROME_ROWS,
        );
    }

    #[test]
    fn a_collapsed_thread_is_the_same_rows_whatever_it_holds() {
        let hundred_lines = (0..100)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            estimate_rows(&thread_of(&["why?", &hundred_lines]), true),
            COLLAPSED_ROWS
        );
        assert_eq!(estimate_rows(&thread_of(&["why?"]), true), COLLAPSED_ROWS);
        assert_eq!(estimate_rows(&thread_of(&[]), true), COLLAPSED_ROWS);
    }

    #[test]
    fn a_github_thread_is_estimated_as_a_readers_thread_of_the_same_messages_is() {
        use perch_core::{Author, ThreadOrigin};
        let mut thread = thread_of(&["nit", "done\n\nthanks"]);
        thread.origin = ThreadOrigin::Remote;
        thread.remote = Some(perch_core::RemoteThread {
            id: perch_core::RemoteId::new("gh:rc:100"),
            root_comment_id: perch_core::RemoteId::new("gh:rc:100"),
            reply_handle: Some(perch_core::RemoteHandle::new("gh:rc:100")),
            remote_state: None,
        });
        for (i, m) in thread.messages.iter_mut().enumerate() {
            m.origin = ThreadOrigin::Remote;
            m.author = Author::RemoteUser("octocat".into());
            m.remote_id = Some(perch_core::RemoteId::new(format!(
                "gh:rc:{}",
                100 + i as u64
            )));
        }
        assert_eq!(
            estimate_rows(&thread, false),
            (1 + ROWS_PER_MESSAGE) + (3 + ROWS_PER_MESSAGE) + CARD_CHROME_ROWS
        );
        assert_eq!(
            estimate_rows(&thread, false),
            estimate_rows(&thread_of(&["nit", "done\n\nthanks"]), false),
            "the same messages are the same rows whoever wrote them"
        );
        assert_eq!(estimate_rows(&thread, true), COLLAPSED_ROWS);
    }

    #[test]
    fn the_split_puts_a_divider_on_both_sides_and_a_card_on_its_own() {
        let base = "old\nl1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\nold end\n";
        let head = "new\nl1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\nnew end\n";
        let diff = file_diff(base, head);
        let alignment = perch_git::alignment(&diff, base, head);
        let b = DisplayBuffer::unified(head, base, &diff);
        // Display: ghost(old), new, l1..l10, ghost(old end), new end. Fold
        // l4 to l7, and put a card under l2.
        let fold = Run::new(5, 8, 4);
        let card = Card {
            id: CardId::Thread("gh-7".into()),
            after_display_line: 3,
            rows: 2,
            side: Side::Right,
        };
        let (left, right) = build_split(&alignment, base, &b, &[fold], &[card], None);
        assert_eq!(left.len(), right.len());
        let divider = right
            .rows
            .iter()
            .position(|r| matches!(r, DocRow::Divider { .. }))
            .unwrap();
        assert_eq!(
            left.rows[divider],
            DocRow::Divider {
                run: 0,
                expand: Expand::All
            }
        );
        let spacer = right
            .rows
            .iter()
            .position(|r| matches!(r, DocRow::Spacer { .. }))
            .unwrap();
        assert_eq!(right.rows[spacer + 1], DocRow::Spacer { card: 0, row: 1 });
        assert_eq!(right.card_id(0), Some(&CardId::Thread("gh-7".into())));
        assert_eq!(
            left.rows[spacer..spacer + 2],
            [DocRow::Filler, DocRow::Filler],
            "the base side is filled beside a head card"
        );
        assert_eq!(left.card_span(&CardId::Thread("gh-7".into())), None);
        assert_eq!(
            right.rows[spacer - 1],
            line(3, Tint::Plain),
            "the card is under l2"
        );
        // The folded lines are on no row, and the ones around them are.
        assert_eq!(right.row_of_head(5), None);
        assert_eq!(right.row_of_head(2), Some(spacer - 1));
        assert_eq!(right.row_of_head(3), Some(divider - 1));
        assert_eq!(right.row_of_head(8), Some(divider + 1));
        assert_eq!(left.display_line(divider + 1), Some(8));
    }

    #[test]
    fn a_card_under_a_ghost_goes_after_the_ghost_on_its_side() {
        // base a b c; head a: b and c removed under a. The card is under
        // the last ghost, display line 2.
        let base = "a\nb\nc\n";
        let head = "a\n";
        let diff = file_diff(base, head);
        let alignment = perch_git::alignment(&diff, base, head);
        let b = DisplayBuffer::unified(head, base, &diff);
        let card = |side| Card {
            id: CardId::Composer,
            after_display_line: 2,
            rows: 1,
            side,
        };
        let spacer = DocRow::Spacer { card: 0, row: 0 };
        let lines = [
            line(0, Tint::Plain),
            line(1, Tint::Deleted),
            line(2, Tint::Deleted),
        ];
        let fillers = [line(0, Tint::Plain), DocRow::Filler, DocRow::Filler];

        // On a's lines, the head's: its rows are on the right.
        let (left, right) = build_split(&alignment, base, &b, &[], &[card(Side::Right)], None);
        assert_eq!(left.rows[..3], lines);
        assert_eq!(left.rows[3], DocRow::Filler);
        assert_eq!(right.rows[..3], fillers);
        assert_eq!(right.rows[3], spacer);
        assert_eq!(right.card_id(0), Some(&CardId::Composer));

        // On c, the base's: its rows are on the left.
        let (left, right) = build_split(&alignment, base, &b, &[], &[card(Side::Left)], None);
        assert_eq!(left.rows[..3], lines);
        assert_eq!(left.rows[3], spacer);
        assert_eq!(left.card_id(0), Some(&CardId::Composer));
        assert_eq!(right.rows[..3], fillers);
        assert_eq!(right.rows[3], DocRow::Filler);
        let stacked = build(
            &b,
            &[],
            &[Card {
                id: CardId::Composer,
                after_display_line: 2,
                rows: 1,
                side: Side::Right,
            }],
            None,
        );
        assert_eq!(stacked.rows[3], DocRow::Spacer { card: 0, row: 0 });
        assert_eq!(stacked.card_id(0), Some(&CardId::Composer));
    }

    #[test]
    fn cards_under_both_sides_of_a_rewritten_line_sit_beside_each_other() {
        // base a b c; head a B c: the split pairs b with B on one row. A
        // card on b, under its ghost, display line 1, and one on B, under
        // display line 2, are both under that row, each on its own side,
        // and the shorter side is filled to the taller. The stacked layout
        // has the ghost's first.
        let base = "a\nb\nc\n";
        let head = "a\nB\nc\n";
        let diff = file_diff(base, head);
        let alignment = perch_git::alignment(&diff, base, head);
        let b = DisplayBuffer::unified(head, base, &diff);
        let under_ghost = Card {
            id: CardId::Thread("t1".into()),
            after_display_line: 1,
            rows: 2,
            side: Side::Left,
        };
        let under_line = Card {
            id: CardId::Thread("gh-9".into()),
            after_display_line: 2,
            rows: 1,
            side: Side::Right,
        };
        let (left, right) = build_split(
            &alignment,
            base,
            &b,
            &[],
            &[under_ghost.clone(), under_line.clone()],
            None,
        );
        assert_eq!(
            left.rows[..2],
            [line(0, Tint::Plain), line(1, Tint::Deleted)]
        );
        assert_eq!(
            left.rows[2..4],
            [
                DocRow::Spacer { card: 0, row: 0 },
                DocRow::Spacer { card: 0, row: 1 },
            ]
        );
        assert_eq!(left.rows[4], line(2, Tint::Plain));
        assert_eq!(
            right.rows[..2],
            [line(0, Tint::Plain), line(2, Tint::Modified)]
        );
        assert_eq!(
            right.rows[2..4],
            [DocRow::Spacer { card: 0, row: 0 }, DocRow::Filler]
        );
        assert_eq!(right.rows[4], line(3, Tint::Plain));
        assert_eq!(left.len(), right.len());
        assert_eq!(left.cards(), &[(CardId::Thread("t1".into()), 2)]);
        assert_eq!(right.cards(), &[(CardId::Thread("gh-9".into()), 2)]);
        let stacked = build(&b, &[], &[under_ghost, under_line], None);
        assert_eq!(
            stacked.rows[2..4],
            [
                DocRow::Spacer { card: 0, row: 0 },
                DocRow::Spacer { card: 0, row: 1 },
            ]
        );
        assert_eq!(stacked.rows[4], line(2, Tint::Modified));
        assert_eq!(stacked.rows[5], DocRow::Spacer { card: 1, row: 0 });
        assert_eq!(
            stacked.cards(),
            &[
                (CardId::Thread("t1".into()), 2),
                (CardId::Thread("gh-9".into()), 5),
            ]
        );
    }

    // Runs.

    #[test]
    fn two_hunks_forty_lines_apart_leave_one_run_with_three_lines_off_each_end() {
        let b = two_changes(40);
        // Display: ghost, new top, line 0..39 at display 2 to 41, ghost,
        // new bottom.
        let runs = runs(&b, &[]);
        assert_eq!(runs, vec![Run::new(5, 38, 4)]);
        assert_eq!(runs[0].last_head(), 37);
    }

    #[test]
    fn a_run_that_would_hide_six_lines_or_fewer_is_shown_whole_and_one_that_hides_seven_folds() {
        assert!(
            runs(&two_changes(6), &[]).is_empty(),
            "nothing left past the context"
        );
        assert!(
            runs(&two_changes(7), &[]).is_empty(),
            "one hidden line is worse than the line"
        );
        assert!(
            runs(&two_changes(12), &[]).is_empty(),
            "six hidden lines are still shown"
        );
        let thirteen = runs(&two_changes(13), &[]);
        assert_eq!(
            thirteen,
            vec![Run::new(5, 11, 4)],
            "seven hidden lines fold"
        );
    }

    #[test]
    fn a_run_an_anchor_sits_in_is_two_runs_each_with_context_on_the_anchors_side() {
        let b = two_changes(40);
        // Head line 20 is "line 19", display line 21.
        let runs = runs(&b, &[(20, 20)]);
        assert_eq!(runs.len(), 2);
        assert_eq!(
            runs[0],
            Run::new(5, 17, 4),
            "18, 19 and 20 stay before the anchor"
        );
        assert_eq!(runs[1], Run::new(25, 38, 24), "22, 23 and 24 stay after it");
    }

    #[test]
    fn an_anchor_over_several_lines_keeps_them_all() {
        let b = two_changes(40);
        // Three lines would be left to hide on either side of the anchor,
        // which is fewer than a divider is worth, so both sides show whole.
        assert!(runs(&b, &[(10, 30)]).is_empty());
        // A narrower anchor leaves eight on each side, and those fold.
        let runs = runs(&b, &[(15, 25)]);
        assert_eq!(runs, vec![Run::new(5, 12, 4), Run::new(30, 38, 29)]);
    }

    #[test]
    fn the_first_and_last_runs_keep_three_lines_toward_the_change_and_fold_from_line_one_or_to_the_end(
    ) {
        // Display: line 0..19 at 0 to 19, ghost(old) at 20, new at 21,
        // line 20..39 at 22 to 41.
        let b = one_change(20, 20);
        let runs = runs(&b, &[]);
        assert_eq!(runs, vec![Run::new(0, 16, 0), Run::new(25, 41, 24)]);
    }

    #[test]
    fn a_short_run_at_either_end_is_shown_whole() {
        // An edge run keeps its three lines of context toward the change and
        // folds the rest, when the rest is more than six lines.
        assert!(runs(&one_change(6, 6), &[]).is_empty());
        assert!(
            runs(&one_change(9, 9), &[]).is_empty(),
            "six left at each end are shown"
        );
        assert_eq!(
            runs(&one_change(10, 10), &[]).len(),
            2,
            "seven left at each end fold"
        );
    }

    #[test]
    fn a_buffer_that_is_one_run_has_nothing_to_fold_around() {
        let b = buffer(
            "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n",
            "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n",
        );
        assert!(runs(&b, &[]).is_empty());
        assert!(runs(&DisplayBuffer::plain("a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n"), &[]).is_empty());
    }

    #[test]
    fn an_anchor_on_a_changed_line_changes_nothing() {
        let b = two_changes(40);
        assert_eq!(runs(&b, &[(0, 0), (41, 41)]), runs(&b, &[]));
    }

    // Reveals.

    fn two_runs() -> Vec<Run> {
        vec![Run::new(5, 38, 4), Run::new(45, 60, 43)]
    }

    /// A piece of the first of `two_runs`, which folds back to head lines
    /// 4 to 37.
    fn piece(first: usize, last: usize, first_head: usize) -> Run {
        Run {
            first,
            last,
            first_head,
            default_heads: (4, 37),
        }
    }

    #[test]
    fn a_reveal_cuts_a_run_back_to_what_it_leaves() {
        let mut reveals = Reveals::default();
        // Up on the first run: its first twenty head lines, 4 to 23.
        reveals.add(4, 23);
        assert_eq!(
            reveals.apply(&two_runs()),
            vec![piece(25, 38, 24), Run::new(45, 60, 43)]
        );
        // Down on the second, its last twenty, is more than it has: it
        // is gone.
        reveals.add(39, 58);
        assert_eq!(reveals.apply(&two_runs()), vec![piece(25, 38, 24)]);
    }

    #[test]
    fn a_reveal_inside_a_run_leaves_a_piece_on_each_side_and_both_fold_back_to_the_whole() {
        let mut reveals = Reveals::default();
        reveals.add(11, 12);
        let pieces = reveals.apply(&two_runs()[..1]);
        assert_eq!(pieces, vec![piece(5, 11, 4), piece(14, 38, 13)]);
        // Either piece's Reset undoes the reveal between them.
        for p in &pieces {
            assert!(reveals.overlaps(p.default_heads.0, p.default_heads.1));
            let mut after = reveals.clone();
            after.remove_overlapping(p.default_heads.0, p.default_heads.1);
            assert!(after.is_empty());
        }
    }

    #[test]
    fn a_piece_a_reveal_leaves_of_six_lines_or_fewer_is_shown_whole() {
        // Down on a run of twenty-six leaves six: shown, no divider. On a
        // run of twenty-seven, seven stay behind the divider.
        let run = Run::new(5, 30, 4);
        assert_eq!(run.len(), 26);
        let mut reveals = Reveals::default();
        let (a, z) = run.bottom();
        reveals.add(a, z);
        assert!(reveals.apply(&[run]).is_empty());
        let run = Run::new(5, 31, 4);
        let mut reveals = Reveals::default();
        let (a, z) = run.bottom();
        reveals.add(a, z);
        assert_eq!(
            reveals.apply(&[run]),
            vec![Run {
                first: 5,
                last: 11,
                first_head: 4,
                default_heads: (4, 30)
            }]
        );
        // A jump's worth near the top of a run leaves a short piece above
        // it, which is shown, and the rest below, which is not.
        let mut reveals = Reveals::default();
        reveals.add(10, 12);
        assert_eq!(reveals.apply(&two_runs()[..1]), vec![piece(14, 38, 13)]);
        // A run no reveal touched is as the folds gave it, however short.
        let short = Run::new(5, 5, 4);
        assert_eq!(Reveals::default().apply(&[short]), vec![short]);
    }

    #[test]
    fn a_reveal_that_covers_a_run_removes_it() {
        let mut reveals = Reveals::default();
        reveals.add(0, 100);
        assert!(reveals.apply(&two_runs()).is_empty());
        let mut exact = Reveals::default();
        exact.add(4, 37);
        assert_eq!(exact.apply(&two_runs()), vec![Run::new(45, 60, 43)]);
    }

    #[test]
    fn a_reveal_that_straddles_two_runs_cuts_both() {
        let mut reveals = Reveals::default();
        reveals.add(30, 50);
        assert_eq!(
            reveals.apply(&two_runs()),
            vec![
                piece(5, 30, 4),
                Run {
                    first: 53,
                    last: 60,
                    first_head: 51,
                    default_heads: (43, 58)
                }
            ]
        );
    }

    #[test]
    fn no_reveals_leave_the_runs_as_they_were() {
        let reveals = Reveals::default();
        assert!(reveals.is_empty());
        assert_eq!(reveals.apply(&two_runs()), two_runs());
    }

    #[test]
    fn a_runs_reveal_ranges_are_its_ends_and_the_whole_of_it() {
        let run = Run::new(5, 45, 4);
        assert_eq!(run.len(), 41);
        assert_eq!(run.top(), (4, 23));
        assert_eq!(run.bottom(), (25, 44));
        assert_eq!(run.whole(), (4, 44));
        assert_eq!(run.reveals(Expand::Down), run.top());
        assert_eq!(run.reveals(Expand::Up), run.bottom());
        assert_eq!(run.reveals(Expand::All), run.whole());
        let tiny = Run::new(5, 9, 4);
        assert_eq!(tiny.top(), (4, 8), "a step never reaches past the run");
        assert_eq!(tiny.bottom(), (4, 8));
    }

    #[test]
    fn a_divider_holds_githubs_expanders_for_where_its_run_is_and_how_long() {
        let len = 100;
        // Between two changes: Down over Up past one step, All within it.
        assert_eq!(
            Run::new(5, 25, 4).expanders(len),
            &[Expand::Down, Expand::Up],
            "twenty-one lines"
        );
        assert_eq!(
            Run::new(5, 24, 4).expanders(len),
            &[Expand::All],
            "twenty lines"
        );
        // At the top of the file there is no code above to grow down, and
        // at the bottom none below to grow up, however long the run.
        assert_eq!(Run::new(0, 60, 0).expanders(len), &[Expand::Up]);
        assert_eq!(Run::new(0, 5, 0).expanders(len), &[Expand::Up]);
        assert_eq!(Run::new(40, 99, 38).expanders(len), &[Expand::Down]);
        assert_eq!(Run::new(95, 99, 93).expanders(len), &[Expand::Down]);
    }

    #[test]
    fn a_divider_that_opens_both_ways_is_two_rows_down_over_up_on_both_sides() {
        // Display: ghost, new top, line 0..39 at 2 to 41, ghost, new
        // bottom. The run of thirty-four between the changes is two rows.
        let b = two_changes(40);
        let run = runs(&b, &[])[0];
        let doc = build(&b, &[run], &[], None);
        assert_eq!(doc.len(), 44 - 34 + 2);
        assert_eq!(
            doc.rows[5],
            DocRow::Divider {
                run: 0,
                expand: Expand::Down
            }
        );
        assert_eq!(
            doc.rows[6],
            DocRow::Divider {
                run: 0,
                expand: Expand::Up
            }
        );
        assert_eq!((doc.run_of(5), doc.run_of(6)), (Some(run), Some(run)));
        assert_eq!(doc.divider_span(5), Some(5..7));
        assert_eq!(doc.divider_span(6), Some(5..7));
        assert_eq!(doc.divider_span(4), None);
        assert_eq!(doc.divider_span(7), None);
        assert_eq!(
            (doc.line(5), doc.line(6)),
            ("", ""),
            "the divider's rows are blank text"
        );
        assert_eq!(
            doc.row_of_head(38),
            Some(7),
            "the line after the run follows both rows"
        );
        assert_eq!(doc.hidden_lines(), 34, "two rows hide the run once");

        // The split has the same two rows at the same rows on both sides.
        let base = format!("old top\n{}old bottom\n", context(0, 40));
        let head = format!("new top\n{}new bottom\n", context(0, 40));
        let diff = file_diff(&base, &head);
        let alignment = perch_git::alignment(&diff, &base, &head);
        let (left, right) = build_split(&alignment, &base, &b, &[run], &[], None);
        assert_eq!(left.len(), right.len());
        let row = right
            .rows
            .iter()
            .position(|r| matches!(r, DocRow::Divider { .. }))
            .unwrap();
        for side in [&left, &right] {
            assert_eq!(
                side.rows[row],
                DocRow::Divider {
                    run: 0,
                    expand: Expand::Down
                }
            );
            assert_eq!(
                side.rows[row + 1],
                DocRow::Divider {
                    run: 0,
                    expand: Expand::Up
                }
            );
            assert_eq!(side.divider_span(row + 1), Some(row..row + 2));
        }
    }

    #[test]
    fn two_dividers_side_by_side_are_two_spans() {
        // Two runs whose rows touch are still two dividers: a span is one
        // run's rows.
        let b = two_changes(40);
        let doc = build(&b, &[Run::new(5, 10, 4), Run::new(11, 16, 10)], &[], None);
        assert_eq!(doc.divider_span(5), Some(5..6));
        assert_eq!(doc.divider_span(6), Some(6..7));
    }

    // Hunk headers.

    #[test]
    fn a_dividers_header_counts_the_hunk_below_it_as_git_would() {
        // Display: ghost(old top), new top, line 0..39 at 2 to 41,
        // ghost(old bottom), new bottom. One run, display lines 5 to 38;
        // below it, lines 37 to 39 and the rewritten last line: base lines
        // 39 to 42, the ghost among them, and head lines 39 to 42.
        let b = two_changes(40);
        let folds = runs(&b, &[]);
        let hunks = hunks_below(&b, &folds);
        assert_eq!(
            hunks,
            vec![Some(HunkRange {
                old_before: 38,
                old_count: 4,
                new_before: 38,
                new_count: 4
            })]
        );
        assert_eq!(hunks[0].unwrap().header(), "@@ -39,4 +39,4 @@");

        // A run that ends the file has nothing below it, and no header.
        let b = one_change(20, 20);
        let folds = runs(&b, &[]);
        assert_eq!(folds.len(), 2);
        let hunks = hunks_below(&b, &folds);
        assert!(hunks[0].is_some());
        assert_eq!(hunks[1], None, "nothing below the last run");
        // The top run folds lines one to seventeen; below it are lines 18
        // to 20, the old line and the new, and lines 21 to 23.
        assert_eq!(hunks[0].unwrap().header(), "@@ -18,7 +18,7 @@");
    }

    #[test]
    fn a_hunk_header_leaves_off_a_count_of_one_and_numbers_an_empty_side_by_the_line_before() {
        let hunk = |old_before, old_count, new_before, new_count| HunkRange {
            old_before,
            old_count,
            new_before,
            new_count,
        };
        assert_eq!(hunk(9, 1, 9, 2).header(), "@@ -10 +10,2 @@");
        assert_eq!(hunk(4, 0, 4, 3).header(), "@@ -4,0 +5,3 @@");
        assert_eq!(hunk(0, 0, 0, 1).header(), "@@ -0,0 +1 @@");
    }

    #[test]
    fn a_dividers_label_is_the_header_and_the_context_git_finds_in_the_base() {
        // A function whose middle line changed, far enough down its body
        // that the top of it folds.
        let body: String = (0..30).map(|i| format!("    let x{i} = {i};\n")).collect();
        let base = format!("use std::fmt;\n\nimpl Manifest {{\n{body}    old();\n{body}}}\n");
        let head = format!("use std::fmt;\n\nimpl Manifest {{\n{body}    new();\n{body}}}\n");
        let b = buffer(&base, &head);
        let folds = runs(&b, &[]);
        assert_eq!(folds.len(), 2);
        let labels = hunk_labels(&b, Some(&base), &folds);
        // Lines 31 to 33 of the body, the change, and three more: the hunk
        // starts at base line 31, and the nearest line above that starts an
        // identifier is the impl's.
        assert_eq!(
            labels[0].as_deref(),
            Some("@@ -31,7 +31,7 @@ impl Manifest {")
        );
        assert_eq!(labels[1], None);
        // With no base there is no context, only the header.
        assert_eq!(
            hunk_labels(&b, None, &folds)[0].as_deref(),
            Some("@@ -31,7 +31,7 @@")
        );
    }

    #[test]
    fn the_hunk_below_a_divider_runs_to_the_next_divider_and_grows_with_a_reveal() {
        // Three changes twenty lines apart: two runs, and the hunk below
        // the first ends where the second begins.
        let base = format!(
            "old top\n{}old mid\n{}old bottom\n",
            context(0, 20),
            context(20, 20)
        );
        let head = format!(
            "new top\n{}new mid\n{}new bottom\n",
            context(0, 20),
            context(20, 20)
        );
        let b = buffer(&base, &head);
        let all = runs(&b, &[]);
        assert_eq!(all.len(), 2);
        let hunks = hunks_below(&b, &all);
        // Three lines, the rewritten middle, three lines: seven of each.
        assert_eq!(
            (hunks[0].unwrap().old_count, hunks[0].unwrap().new_count),
            (7, 7)
        );
        // With the second run open, the first's hunk runs to the end.
        let hunks = hunks_below(&b, &all[..1]);
        assert_eq!(
            (hunks[0].unwrap().old_count, hunks[0].unwrap().new_count),
            (3 + 1 + 20 + 1, 3 + 1 + 20 + 1)
        );
    }

    #[test]
    fn a_fold_past_the_end_of_a_shorter_buffer_has_no_hunk() {
        // The folds of a longer file, read once against the shorter one a
        // reload brought, before the doc catches up.
        let long = format!(
            "old top\n{}old mid\n{}old bottom\n",
            context(0, 20),
            context(20, 20)
        );
        let folds = runs(&buffer(&long, &long.replace("old", "new")), &[]);
        assert_eq!(folds.len(), 2);
        let short = format!("old top\n{}old mid\n", context(0, 20));
        let b = buffer(&short, &short.replace("old", "new"));
        assert!(folds[1].first > b.len());
        let hunks = hunks_below(&b, &folds);
        assert_eq!(hunks, vec![None, None]);
    }

    #[test]
    fn reset_forgets_the_reveals_overlapping_a_run_and_no_other() {
        let mut reveals = Reveals::default();
        reveals.add(4, 23);
        reveals.add(43, 62);
        reveals.add(23, 4);
        assert_eq!(
            reveals.iter().collect::<Vec<_>>(),
            vec![(4, 23), (43, 62)],
            "a range is one however it was given"
        );
        assert!(reveals.overlaps(4, 37));
        assert!(!reveals.overlaps(24, 42));
        reveals.remove_overlapping(4, 37);
        assert_eq!(reveals.iter().collect::<Vec<_>>(), vec![(43, 62)]);
        assert!(!reveals.overlaps(4, 37));
    }

    #[test]
    fn a_run_revealed_whole_has_its_reset_on_the_nearest_divider_above_or_else_the_first() {
        let defaults = vec![
            Run::new(5, 38, 4),
            Run::new(45, 60, 43),
            Run::new(70, 90, 68),
        ];
        // Nothing revealed: each divider stands for its own run alone.
        for run in &defaults {
            assert_eq!(
                reset_ranges(&defaults, &defaults, *run),
                vec![run.default_heads]
            );
        }
        // All on the second run: the first run's divider carries it, and
        // the third's does not.
        let mut reveals = Reveals::default();
        let (a, z) = defaults[1].whole();
        reveals.add(a, z);
        let folds = reveals.apply(&defaults);
        assert_eq!(folds, vec![defaults[0], defaults[2]]);
        assert_eq!(
            reset_ranges(&folds, &defaults, folds[0]),
            vec![(4, 37), (43, 58)]
        );
        assert_eq!(reset_ranges(&folds, &defaults, folds[1]), vec![(68, 88)]);
        // All on the first run: nothing is above it, so the divider below
        // carries it.
        let mut reveals = Reveals::default();
        let (a, z) = defaults[0].whole();
        reveals.add(a, z);
        let folds = reveals.apply(&defaults);
        assert_eq!(
            reset_ranges(&folds, &defaults, folds[0]),
            vec![(43, 58), (4, 37)]
        );
        assert_eq!(reset_ranges(&folds, &defaults, folds[1]), vec![(68, 88)]);
        // The first run cut in two by a jump, and the second taken whole:
        // the lower piece is the nearest divider above the second.
        let mut reveals = Reveals::default();
        let (a, z) = defaults[1].whole();
        reveals.add(a, z);
        reveals.add(15, 21);
        let folds = reveals.apply(&defaults);
        assert_eq!(folds.len(), 3);
        assert_eq!(folds[0].default_heads, (4, 37));
        assert_eq!(folds[1].default_heads, (4, 37));
        assert_eq!(reset_ranges(&folds, &defaults, folds[0]), vec![(4, 37)]);
        assert_eq!(
            reset_ranges(&folds, &defaults, folds[1]),
            vec![(4, 37), (43, 58)]
        );
        // Every run revealed: no divider, and nothing to carry a Reset.
        assert!(Reveals::from_iter([(0, 100)]).apply(&defaults).is_empty());
    }

    // The builder over the folds the reveals leave.

    /// The stacked document of a buffer folded around its changes, less
    /// the reveals.
    fn folded(b: &DisplayBuffer, reveals: &Reveals) -> Doc {
        build(b, &reveals.apply(&runs(b, &[])), &[], None)
    }

    #[test]
    fn the_builder_hides_the_runs_and_shows_what_a_reveal_asks_for() {
        // Display: ghost, new top, line 0..39 at 2 to 41, ghost, new
        // bottom: 44 rows, and one run of 34 behind a divider of two rows
        // at row 5, Down and Up.
        let b = two_changes(40);
        let run = runs(&b, &[])[0];
        let doc = folded(&b, &Reveals::default());
        assert_eq!(doc.len(), 44 - 34 + 2);
        assert_eq!(doc.run_of(5), Some(run));
        assert_eq!(doc.run_of(6), Some(run));
        assert_eq!(doc.run_of(4), None);
        assert_eq!(doc.hidden_lines(), 34);
        assert_eq!(doc.line(5), "", "the divider's text is blank");
        assert_eq!(
            doc.line(7),
            "line 37",
            "display line 39 follows the divider"
        );
        assert_eq!(
            doc.offset_of_row(7),
            doc.offset_of_row(5) + 2,
            "the divider is two newlines"
        );
        assert_eq!(doc.offset_of_row(doc.len()), doc.text.len());

        // Up: the last twenty head lines of the run, 18 to 37, come back,
        // and the divider hides fourteen, which All opens from one row.
        let mut reveals = Reveals::default();
        let (a, z) = run.bottom();
        reveals.add(a, z);
        let doc = folded(&b, &reveals);
        assert_eq!(doc.len(), 11 + 20);
        assert_eq!(
            doc.run_of(5),
            Some(Run {
                first: 5,
                last: 18,
                first_head: 4,
                default_heads: (4, 37)
            })
        );
        assert_eq!(
            doc.rows[5],
            DocRow::Divider {
                run: 0,
                expand: Expand::All
            }
        );
        assert_eq!(doc.hidden_lines(), 14);
        assert_eq!(doc.row_of_head(18), Some(6));
        assert_eq!(doc.row_of_head(17), None);

        // All: no divider, and the document is the buffer.
        let (a, z) = run.whole();
        reveals.add(a, z);
        let doc = folded(&b, &reveals);
        assert_eq!(doc.hidden_lines(), 0);
        assert_eq!(doc.text, &*b.text);
        assert_eq!(doc.len(), b.len());

        // Reset: back to the default.
        reveals.remove_overlapping(run.first_head, run.last_head());
        assert_eq!(folded(&b, &reveals), folded(&b, &Reveals::default()));
    }

    #[test]
    fn the_split_stays_the_same_height_through_three_runs_and_two_reveals() {
        // Three changes, each fifty unchanged lines apart, and the middle
        // one grown from one line to three so the two sides do not pair
        // row for row: three runs, the last to the end of the file.
        let base = format!(
            "old top\n{}old mid\n{}old bottom\n{}",
            context(0, 50),
            context(50, 50),
            context(100, 50)
        );
        let head = format!(
            "new top\n{}new mid\nnew mid 2\nnew mid 3\n{}new bottom\n{}",
            context(0, 50),
            context(50, 50),
            context(100, 50)
        );
        let diff = file_diff(&base, &head);
        let alignment = perch_git::alignment(&diff, &base, &head);
        let b = DisplayBuffer::unified(&head, &base, &diff);
        let all = runs(&b, &[]);
        assert_eq!(all.len(), 3);

        // Down on the first run, and a jump's worth in the middle of the
        // second, which leaves it two pieces: four dividers.
        let mut reveals = Reveals::default();
        let (a, z) = all[0].bottom();
        reveals.add(a, z);
        let middle = all[1].first_head + all[1].len() / 2;
        reveals.add(middle - CONTEXT_LINES, middle + CONTEXT_LINES);
        let folds = reveals.apply(&all);
        assert_eq!(folds.len(), 4);

        let (left, right) = build_split(&alignment, &base, &b, &folds, &[], None);
        assert_eq!(left.len(), right.len());
        let rows: Vec<usize> = (0..right.len())
            .filter(|r| right.run_of(*r).is_some())
            .collect();
        let dividers = rows
            .iter()
            .filter(|r| right.divider_span(**r).is_some_and(|s| s.start == **r))
            .count();
        assert_eq!(dividers, 4);
        // The first run's lower piece is still longer than a step, so its
        // divider is two rows; the second's two pieces and the last run
        // are one each.
        assert_eq!(rows.len(), 5);
        for row in &rows {
            assert_eq!(
                left.rows[*row], right.rows[*row],
                "the divider is on both sides at row {row}"
            );
        }
        assert_eq!(left.hidden_lines(), right.hidden_lines());
        // The same folds hide the same lines in the stacked document; the
        // heights differ only by the ghosts the split pairs away.
        let stacked = build(&b, &folds, &[], None);
        assert_eq!(stacked.hidden_lines(), right.hidden_lines());
        assert_eq!(stacked.len(), right.len() + 3);
        // Every revealed head line is on a row of the head side, and the
        // base line beside it is on the same row of the base side.
        for head in a..=z {
            let row = right.row_of_head(head).expect("a revealed line is shown");
            assert_eq!(
                left.display_line(row),
                Some(head),
                "unchanged lines pair with their own number"
            );
        }
        for head in (middle - CONTEXT_LINES)..=(middle + CONTEXT_LINES) {
            let row = right.row_of_head(head).expect("a revealed line is shown");
            assert_eq!(
                left.display_line(row),
                Some(head - 2),
                "after the grown change the base is two lines behind"
            );
        }
    }

    #[test]
    fn a_line_an_anchor_sits_on_stays_in_view_with_its_context() {
        let b = two_changes(40);
        let doc = build(&b, &runs(&b, &[(20, 20)]), &[], None);
        // Two dividers, with head lines 17 to 23 between them.
        let dividers: Vec<usize> = (0..doc.len())
            .filter(|r| doc.run_of(*r).is_some())
            .collect();
        assert_eq!(dividers.len(), 2);
        for head in 17..=23 {
            assert!(doc.row_of_head(head).is_some(), "head line {head} is shown");
        }
        assert_eq!(doc.row_of_head(16), None);
        assert_eq!(doc.row_of_head(24), None);
    }

    // The region an edit replaces.

    /// The text after replacing the region's old bytes with the new.
    fn edited(old: &Doc, new: &Doc, region: &Region) -> String {
        let mut text = old.text.clone();
        text.replace_range(
            region.old_bytes.clone(),
            &new.text[region.new_bytes.clone()],
        );
        text
    }

    #[test]
    fn an_up_reveal_is_the_dividers_two_rows_replaced_by_a_one_row_divider_and_twenty_lines() {
        let b = two_changes(40);
        let run = runs(&b, &[])[0];
        let old = folded(&b, &Reveals::default());
        let mut reveals = Reveals::default();
        let (a, z) = run.bottom();
        reveals.add(a, z);
        let new = folded(&b, &reveals);

        // The fourteen left behind are one step or fewer: All, one row.
        let region = changed_region(&old, &new).expect("the documents differ");
        assert_eq!(region.old_rows, 5..7);
        assert_eq!(region.new_rows, 5..26);
        assert_eq!(region.row_delta(), 19);
        assert_eq!(
            new.rows[5],
            DocRow::Divider {
                run: 0,
                expand: Expand::All
            }
        );
        assert_eq!(new.rows[6], line(19, Tint::Plain));
        assert_eq!(new.rows[25], line(38, Tint::Plain));
        assert_eq!(
            region.old_bytes.len(),
            2,
            "the divider's two blank lines and their newlines"
        );
        assert_eq!(region.byte_delta() as usize, region.new_bytes.len() - 2);
        assert_eq!(edited(&old, &new, &region), new.text);
    }

    #[test]
    fn a_reset_is_the_same_region_the_other_way_round() {
        let b = two_changes(40);
        let run = runs(&b, &[])[0];
        let mut reveals = Reveals::default();
        let (a, z) = run.bottom();
        reveals.add(a, z);
        let old = folded(&b, &reveals);
        let new = folded(&b, &Reveals::default());

        let region = changed_region(&old, &new).expect("the documents differ");
        assert_eq!(region.old_rows, 5..26);
        assert_eq!(region.new_rows, 5..7);
        assert_eq!(region.row_delta(), -19);
        assert_eq!(region.new_bytes.len(), 2);
        assert_eq!(edited(&old, &new, &region), new.text);
    }

    #[test]
    fn the_same_document_twice_has_no_region() {
        let b = two_changes(40);
        let doc = folded(&b, &Reveals::default());
        assert_eq!(changed_region(&doc, &doc.clone()), None);
        let empty = build(&DisplayBuffer::plain(""), &[], &[], None);
        assert_eq!(changed_region(&empty, &empty.clone()), None);
        // From nothing to something is everything.
        let region = changed_region(&empty, &doc).unwrap();
        assert_eq!(region.old_rows, 0..0);
        assert_eq!(region.new_rows, 0..doc.len());
        assert_eq!(edited(&empty, &doc, &region), doc.text);
    }

    #[test]
    fn a_divider_whose_run_moved_in_the_folds_is_still_the_same_row() {
        // Three changes, two runs. Revealing the whole of the first run
        // takes its divider out of the folds, so the second run becomes
        // run 0; the divider standing for it is the same divider.
        let base = format!(
            "old top\n{}old mid\n{}old bottom\n",
            context(0, 20),
            context(20, 20)
        );
        let head = format!(
            "new top\n{}new mid\n{}new bottom\n",
            context(0, 20),
            context(20, 20)
        );
        let b = buffer(&base, &head);
        let all = runs(&b, &[]);
        assert_eq!(all.len(), 2);
        let old = build(&b, &all, &[], None);
        let mut reveals = Reveals::default();
        let (a, z) = all[0].whole();
        reveals.add(a, z);
        let new = build(&b, &reveals.apply(&all), &[], None);
        assert_eq!(new.folds, vec![all[1]]);

        let region = changed_region(&old, &new).unwrap();
        assert_eq!(region.old_rows, 5..6, "the first divider alone");
        assert_eq!(region.new_rows, 5..(5 + all[0].len()));
        assert_eq!(edited(&old, &new, &region), new.text);
        let second = (0..new.len()).find(|r| new.run_of(*r).is_some()).unwrap();
        assert_eq!(
            new.rows[second],
            DocRow::Divider {
                run: 0,
                expand: Expand::All
            }
        );
        assert!(
            second >= region.new_rows.end,
            "the second divider is in the common suffix"
        );
    }

    #[test]
    fn divider_span_of_display_maps_folded_lines_to_their_divider_and_visible_lines_to_none() {
        let b = two_changes(40);
        let doc = folded(&b, &Reveals::default());
        assert_eq!(doc.folds.len(), 1);
        let run = doc.folds[0];
        let first_divider = (0..doc.len()).find(|r| doc.run_of(*r).is_some()).unwrap();
        let expected = doc.divider_span(first_divider).unwrap();
        assert_eq!(expected.len(), 2, "a 40-line middle run opens both ways");

        // Lines inside the fold map to the divider span; lines outside map to None.
        assert_eq!(
            doc.divider_span_of_display(run.first),
            Some(expected.clone())
        );
        assert_eq!(
            doc.divider_span_of_display((run.first + run.last) / 2),
            Some(expected.clone())
        );
        assert_eq!(doc.divider_span_of_display(run.last), Some(expected));
        assert_eq!(doc.divider_span_of_display(run.first - 1), None);
        assert_eq!(doc.divider_span_of_display(run.last + 1), None);
    }

    #[test]
    fn row_at_finds_the_wrapped_row_holding_a_column() {
        let text = "    call(first_argument, second_argument);\n";
        let doc = build(&DisplayBuffer::plain(text), &[], &[], Some(30));
        assert_eq!(doc.len(), 2);
        assert_eq!(doc.row_at(0, 0), 0);
        assert_eq!(doc.row_at(0, 9), 0);
        assert_eq!(doc.row_at(0, 25), 1, "second_argument wraps onto row 1");
        assert_eq!(doc.row_at(0, 100), 1, "past the line lands on its last row");
    }
}
