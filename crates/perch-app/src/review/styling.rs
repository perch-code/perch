//! Telling the editor how to draw a file.
//!
//! Two hooks do all the work. `apply_attr_styles` colours the text from
//! tree-sitter spans, and `apply_layout_styles` paints the tint behind
//! every other use of the symbol the caret rests on, and behind every
//! match of the find bar's query, on the range rather than the line.
//! Both are handed a row of the editor, so anything that needs a real
//! file position goes through the document's rows first, and from there
//! through the buffer's row table.
//!
//! The diff tint behind a whole line is not painted here. The editor
//! paints a line's extra styles after the selection, so a tint among them
//! would cover the selection on every changed line; the tint is a layer
//! under the editor instead, in `editor`.

use std::borrow::Cow;
use std::sync::Arc;

use floem::reactive::{RwSignal, SignalGet, SignalWith};
use floem::text::{Affinity, Attrs, AttrsList, FamilyOwned, FontWeight};
use floem::views::editor::id::EditorId;
use floem::views::editor::layout::{LineExtraStyle, TextLayoutLine};
use floem::views::editor::text::Styling;
use floem::views::editor::EditorStyle;

use crate::review::doc::{Doc, DocRow, Tint};
use crate::review::editor::Side;
use crate::review::find::Match;
use crate::review::model::{Highlights, LiveFile};
use crate::theme;

pub struct PerchStyling {
    /// Read live, as the document is: a reload is edited in place under
    /// the editor, and its spans come with it.
    file: LiveFile,
    /// The document the editor is laying out. Read live, never copied:
    /// the document is edited in place under the editor, and a row asked
    /// about after an edit is the edited one.
    doc: RwSignal<Arc<Doc>>,
    /// Set for one half of a split: the base side's document is over the
    /// base file, and its spans are that file's.
    side: Option<Side>,
    /// Which side of a split owns the cursor, so an unchanged line's
    /// current find match is marked on the active side alone.
    active_side: Option<RwSignal<Side>>,
    /// The uses of the caret's symbol, on each side of the diff. Read
    /// live: the editor's layouts are dropped when they change, and
    /// rebuilt through this.
    highlights: RwSignal<Arc<Highlights>>,
    /// The find bar's matches, as display lines, and which of them the
    /// bar is on. Read live the same way.
    find: RwSignal<Arc<Vec<Match>>>,
    find_current: RwSignal<Option<usize>>,
    /// Cache key. Bumped per loaded file so the editor drops layouts from the
    /// file before; without this a second file reuses the first one's colours.
    id: u64,
}

impl PerchStyling {
    /// The stacked view: the document over the unified buffer.
    pub fn new(
        file: LiveFile,
        doc: RwSignal<Arc<Doc>>,
        highlights: RwSignal<Arc<Highlights>>,
        find: RwSignal<Arc<Vec<Match>>>,
        find_current: RwSignal<Option<usize>>,
        id: u64,
    ) -> Self {
        Self {
            file,
            doc,
            side: None,
            active_side: None,
            highlights,
            find,
            find_current,
            id,
        }
    }

    /// One half of a split.
    #[allow(clippy::too_many_arguments)]
    pub fn side(
        file: LiveFile,
        side: Side,
        active_side: RwSignal<Side>,
        doc: RwSignal<Arc<Doc>>,
        highlights: RwSignal<Arc<Highlights>>,
        find: RwSignal<Arc<Vec<Match>>>,
        find_current: RwSignal<Option<usize>>,
        id: u64,
    ) -> Self {
        Self {
            side: Some(side),
            active_side: Some(active_side),
            ..Self::new(file, doc, highlights, find, find_current, id)
        }
    }

    /// Push extra background styles for the caret's symbol's uses on `row`,
    /// skipping work immediately when there are no active highlights.
    fn push_highlights(&self, row: usize, line_height: f64, layout_line: &mut TextLayoutLine) {
        if self.highlights.with_untracked(|h| h.is_empty()) {
            return;
        }
        let (head, base, piece) = self
            .doc
            .with_untracked(|d| (d.head_line(row), d.base_line(row), d.piece(row)));
        let color = theme::symbol_highlight_bg();
        self.highlights.with_untracked(|h| {
            let (ranges, target) = if let Some(head) = head {
                (&h.head, head)
            } else if let Some(base) = base {
                (&h.base, base)
            } else {
                return;
            };
            // `finish_highlights` keeps ranges sorted by line, so for larger
            // lists we jump straight to `target` in O(log H); for small lists
            // (or unsorted test inputs), scan linearly.
            let use_binary = ranges.len() > 8 && ranges.windows(2).all(|w| w[0].0 <= w[1].0);
            if use_binary {
                let first = ranges.partition_point(|(line, _, _)| *line < target);
                for &(line, start, end) in &ranges[first..] {
                    if line != target {
                        break;
                    }
                    if let Some((start, end)) = piece.clip(start, end) {
                        push_range_bg(layout_line, start, end, line_height, color);
                    }
                }
            } else {
                for &(line, start, end) in ranges {
                    if line == target {
                        if let Some((start, end)) = piece.clip(start, end) {
                            push_range_bg(layout_line, start, end, line_height, color);
                        }
                    }
                }
            }
        });
    }

    /// Push extra background styles for the find bar's matches on `row`,
    /// skipping work immediately when the find match list is empty.
    fn push_matches(&self, row: usize, line_height: f64, layout_line: &mut TextLayoutLine) {
        if self.find.with_untracked(|m| m.is_empty()) {
            return;
        }
        let Some((display, tint, piece)) = self.doc.with_untracked(|d| match d.rows.get(row) {
            Some(DocRow::Line { display, tint } | DocRow::Wrap { display, tint }) => {
                Some((*display, *tint, d.piece(row)))
            }
            _ => None,
        }) else {
            return;
        };
        let display = match self.side {
            Some(Side::Base) => match self.file.with_untracked(|f| f.display_of_base(display)) {
                Some(d) => d,
                None => return,
            },
            _ => display,
        };
        let mark_current = match (self.side, tint) {
            (Some(Side::Base), Tint::Plain) => self
                .active_side
                .is_some_and(|a| a.get_untracked() == Side::Base),
            (Some(Side::Head), Tint::Plain) => self
                .active_side
                .is_none_or(|a| a.get_untracked() == Side::Head),
            _ => true,
        };
        let current = self.find_current.get_untracked();
        self.find.with_untracked(|matches| {
            let first = matches.partition_point(|m| m.display < display);
            if matches.get(first).is_none_or(|m| m.display != display) {
                return;
            }
            let match_bg = theme::find_match_bg();
            let mut current_bg = None;
            for (i, m) in matches[first..]
                .iter()
                .take_while(|m| m.display == display)
                .enumerate()
            {
                if let Some((start, end)) = piece.clip(m.start, m.end) {
                    let color = if mark_current && current == Some(first + i) {
                        *current_bg.get_or_insert_with(theme::find_current_bg)
                    } else {
                        match_bg
                    };
                    push_range_bg(layout_line, start, end, line_height, color);
                }
            }
        });
    }

    #[cfg(test)]
    fn highlights_for(&self, row: usize) -> Vec<(usize, usize)> {
        let (head, base, piece) = self
            .doc
            .with_untracked(|d| (d.head_line(row), d.base_line(row), d.piece(row)));
        self.highlights.with_untracked(|h| {
            let (ranges, target) = if let Some(head) = head {
                (&h.head, head)
            } else if let Some(base) = base {
                (&h.base, base)
            } else {
                return Vec::new();
            };
            ranges
                .iter()
                .filter(|(line, _, _)| *line == target)
                .filter_map(|(_, start, end)| piece.clip(*start, *end))
                .collect()
        })
    }

    #[cfg(test)]
    fn matches_for(&self, row: usize) -> Vec<(usize, usize, bool)> {
        let Some((display, tint, piece)) = self.doc.with_untracked(|d| match d.rows.get(row) {
            Some(DocRow::Line { display, tint } | DocRow::Wrap { display, tint }) => {
                Some((*display, *tint, d.piece(row)))
            }
            _ => None,
        }) else {
            return Vec::new();
        };
        let display = match self.side {
            Some(Side::Base) => match self.file.with_untracked(|f| f.display_of_base(display)) {
                Some(d) => d,
                None => return Vec::new(),
            },
            _ => display,
        };
        let mark_current = match (self.side, tint) {
            (Some(Side::Base), Tint::Plain) => self
                .active_side
                .is_some_and(|a| a.get_untracked() == Side::Base),
            (Some(Side::Head), Tint::Plain) => self
                .active_side
                .is_none_or(|a| a.get_untracked() == Side::Head),
            _ => true,
        };
        let current = self.find_current.get_untracked();
        self.find.with_untracked(|matches| {
            let first = matches.partition_point(|m| m.display < display);
            matches[first..]
                .iter()
                .take_while(|m| m.display == display)
                .enumerate()
                .filter_map(|(i, m)| {
                    let (start, end) = piece.clip(m.start, m.end)?;
                    Some((start, end, mark_current && current == Some(first + i)))
                })
                .collect()
        })
    }

    #[cfg(test)]
    fn spans_for(&self, row: usize) -> Vec<perch_syntax::Span> {
        let Some((display, piece)) = self.doc.with_untracked(|d| match d.rows.get(row) {
            Some(DocRow::Line { display, .. } | DocRow::Wrap { display, .. }) => {
                Some((*display, d.piece(row)))
            }
            _ => None,
        }) else {
            return Vec::new();
        };
        self.file.with_untracked(|file| {
            let spans = match self.side {
                Some(Side::Base) => file.base_spans.line(display),
                Some(Side::Head) | None => match file.buffer.row(display) {
                    Some(perch_git::Row::Head { head_line, .. }) => file.head_spans.line(head_line),
                    Some(perch_git::Row::Deleted { base_line }) => file.base_spans.line(base_line),
                    None => &[],
                },
            };
            spans
                .iter()
                .filter_map(|span| {
                    let (start, end) = piece.clip(span.start_usize(), span.end_usize())?;
                    Some(perch_syntax::Span {
                        start: start as u32,
                        end: end as u32,
                        ..*span
                    })
                })
                .collect()
        })
    }
}

fn push_range_bg(
    layout_line: &mut TextLayoutLine,
    start: usize,
    end: usize,
    height: f64,
    color: floem::peniko::Color,
) {
    let x0 = layout_line.text.cursor_point(start, Affinity::Downstream).x;
    let x1 = layout_line.text.cursor_point(end, Affinity::Upstream).x;
    if x1 <= x0 {
        return;
    }
    layout_line.extra_style.push(LineExtraStyle {
        x: x0,
        y: 0.0,
        width: Some(x1 - x0),
        height,
        bg_color: Some(color),
        under_line: None,
        wave_line: None,
    });
}

impl Styling for PerchStyling {
    fn id(&self) -> u64 {
        theme::code_styling_id(self.id)
    }

    fn font_size(&self, _edid: EditorId, _line: usize) -> usize {
        theme::code_font_size() as usize
    }

    fn line_height(&self, _edid: EditorId, _line: usize) -> f32 {
        // Fixed, because the gutter places its numbers by multiplying this.
        theme::code_line_height()
    }

    fn font_family(&self, _edid: EditorId, _line: usize) -> Cow<'_, [FamilyOwned]> {
        Cow::Borrowed(theme::code_font_families())
    }

    fn tab_width(&self, _edid: EditorId, _line: usize) -> usize {
        4
    }

    /// Nothing can be typed, so a blinking caret would only be noise.
    fn paint_caret(&self, _edid: EditorId, _line: usize) -> bool {
        false
    }

    fn apply_attr_styles(
        &self,
        _edid: EditorId,
        _style: &EditorStyle,
        line: usize,
        default: Attrs,
        attrs: &mut AttrsList,
    ) {
        let Some((display, tint, piece, line_len)) =
            self.doc.with_untracked(|d| match d.rows.get(line) {
                Some(DocRow::Line { display, tint } | DocRow::Wrap { display, tint }) => {
                    Some((*display, *tint, d.piece(line), d.line(line).len()))
                }
                _ => None,
            })
        else {
            return;
        };

        // Removed code in the stacked view is context, not the thing under
        // review, so it is dimmed rather than fully coloured.
        if self.side.is_none() && tint == Tint::Deleted {
            if line_len > 0 {
                attrs.add_span(0..line_len, default.clone().color(theme::diff_deleted_fg()));
            }
            return;
        }

        let palette = theme::current_palette();
        self.file.with_untracked(|file| {
            let spans = match self.side {
                // The base side's document is over the base file, whose
                // display lines are its own.
                Some(Side::Base) => file.base_spans.line(display),
                Some(Side::Head) | None => match file.buffer.row(display) {
                    Some(perch_git::Row::Head { head_line, .. }) => file.head_spans.line(head_line),
                    Some(perch_git::Row::Deleted { base_line }) => file.base_spans.line(base_line),
                    None => &[],
                },
            };
            for span in spans {
                let Some((start, end)) = piece.clip(span.start_usize(), span.end_usize()) else {
                    continue;
                };
                if start < end {
                    attrs.add_span(
                        start..end,
                        default
                            .clone()
                            .color(theme::syntax_color_for(palette, span.capture_usize())),
                    );
                }
            }
        });
    }

    fn apply_layout_styles(
        &self,
        _edid: EditorId,
        _style: &EditorStyle,
        line: usize,
        layout_line: &mut TextLayoutLine,
    ) {
        // The symbol's uses, then the find bar's matches over them: the
        // range's columns as the layout places them.
        if self.highlights.with_untracked(|h| h.is_empty())
            && self.find.with_untracked(|m| m.is_empty())
        {
            return;
        }
        let line_height = theme::code_line_height() as f64;
        self.push_highlights(line, line_height, layout_line);
        self.push_matches(line, line_height, layout_line);
    }

    fn weight(&self, _edid: EditorId, _line: usize) -> FontWeight {
        theme::weight_body()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::doc::{self, Run};
    use floem::reactive::SignalUpdate;
    use perch_git::DisplayBuffer;

    fn styling(text: &str, folds: Vec<Run>) -> PerchStyling {
        let file = Arc::new(crate::backend::build_loaded_file(
            "src/x.rs".into(),
            text.into(),
            String::new(),
            None,
            false,
            perch_git::Scope::Branch,
            String::new(),
        ));
        let doc = RwSignal::new(Arc::new(doc::build(
            &DisplayBuffer::plain(text),
            &folds,
            &[],
            None,
        )));
        PerchStyling::new(
            RwSignal::new(file),
            doc,
            RwSignal::new(Arc::new(Highlights::default())),
            RwSignal::new(Arc::new(Vec::new())),
            RwSignal::new(None),
            1,
        )
    }

    #[test]
    fn the_uses_on_a_row_are_its_head_lines_and_a_folded_one_is_on_no_row() {
        let text = "let path = 1;\nlet a = path;\nlet b = path;\nlet c = path;\nlet d = path;\nlet e = path;\nlet f = 2;\n";
        // Display lines 2 to 4 folded away: rows are lines 0, 1, a
        // divider, then 5 and 6.
        let styling = styling(text, vec![Run::new(2, 4, 2)]);
        styling.highlights.set(Arc::new(Highlights {
            head: vec![(0, 4, 8), (1, 8, 12), (3, 8, 12), (5, 8, 12), (5, 40, 44)],
            base: Vec::new(),
        }));

        assert_eq!(styling.highlights_for(0), vec![(4, 8)]);
        assert_eq!(styling.highlights_for(1), vec![(8, 12)]);
        assert!(
            styling.highlights_for(2).is_empty(),
            "the divider is no head line"
        );
        assert_eq!(
            styling.highlights_for(3),
            vec![(8, 12)],
            "row 3 is head line 5, past the fold"
        );
        assert!(styling.highlights_for(4).is_empty());
        // Head line 3's use is inside the fold: on no row, so not drawn.
        assert!(
            !(0..5).any(|row| styling.highlights_for(row).contains(&(8, 12))
                && styling.doc.with_untracked(|d| d.head_line(row)) == Some(3))
        );

        // Revealed, the fold's lines have rows, and the use is drawn.
        let whole = doc::build(&DisplayBuffer::plain(text), &[], &[], None);
        styling.doc.set(Arc::new(whole));
        assert_eq!(styling.highlights_for(3), vec![(8, 12)]);
        assert_eq!(styling.doc.with_untracked(|d| d.head_line(3)), Some(3));

        // A range past the line is clamped to it, and one on nothing is
        // dropped.
        assert_eq!(styling.highlights_for(5), vec![(8, 12)]);
    }

    #[test]
    fn a_wrapped_rows_uses_and_matches_are_the_lines_columns_on_that_row() {
        let m = |display, start, end| Match {
            display,
            start,
            end,
        };
        let text = "    call(first_argument, second_argument);\n";
        let styling = styling(text, vec![]);
        styling.doc.set(Arc::new(doc::build(
            &DisplayBuffer::plain(text),
            &[],
            &[],
            Some(30),
        )));
        // Row 0 is `    call(first_argument, `, row 1 `    second_argument);`.
        assert_eq!(
            styling.doc.with_untracked(|d| d.line(1).to_string()),
            "    second_argument);"
        );
        // A use across the break is drawn on both rows, each its part.
        styling.highlights.set(Arc::new(Highlights {
            head: vec![(0, 9, 23), (0, 23, 31)],
            base: Vec::new(),
        }));
        assert_eq!(styling.highlights_for(0), vec![(9, 23), (23, 25)]);
        assert_eq!(styling.highlights_for(1), vec![(4, 10)]);
        styling.find.set(Arc::new(vec![m(0, 25, 40)]));
        assert!(styling.matches_for(0).is_empty());
        assert_eq!(styling.matches_for(1), vec![(4, 19, false)]);

        // Syntax spans on wrapped row 0 must also clip to row 0's length.
        let row0_len = styling.doc.with_untracked(|d| d.line(0).len());
        let row1_len = styling.doc.with_untracked(|d| d.line(1).len());
        assert!(!styling.spans_for(0).is_empty());
        for span in styling.spans_for(0) {
            assert!(
                span.start < span.end && span.end_usize() <= row0_len,
                "row 0 span {span:?} exceeds row len {row0_len}"
            );
        }
        for span in styling.spans_for(1) {
            assert!(
                span.start < span.end && span.end_usize() <= row1_len,
                "row 1 span {span:?} exceeds row len {row1_len}"
            );
        }
    }

    #[test]
    fn the_matches_on_a_row_are_its_display_lines_and_the_current_one_is_marked() {
        let m = |display, start, end| Match {
            display,
            start,
            end,
        };
        let text = "let path = 1;\nlet a = path;\nlet b = path;\nlet c = path;\nlet d = path;\nlet e = path;\nlet f = 2;\n";
        // Display lines 2 to 4 folded away, as above.
        let styling = styling(text, vec![Run::new(2, 4, 2)]);
        styling.find.set(Arc::new(vec![
            m(0, 4, 8),
            m(1, 8, 12),
            m(3, 8, 12),
            m(5, 8, 12),
            m(5, 40, 44),
        ]));
        styling.find_current.set(Some(3));

        assert_eq!(styling.matches_for(0), vec![(4, 8, false)]);
        assert_eq!(styling.matches_for(1), vec![(8, 12, false)]);
        assert!(styling.matches_for(2).is_empty(), "the divider is no line");
        assert_eq!(
            styling.matches_for(3),
            vec![(8, 12, true)],
            "row 3 is line 5, the current match; the range past the line is dropped"
        );
        assert!(styling.matches_for(4).is_empty(), "line 6 has none");
        assert!(
            styling.matches_for(9).is_empty(),
            "a row the document does not have"
        );

        // Revealed, line 3's match has a row, and is not the current one.
        let whole = doc::build(&DisplayBuffer::plain(text), &[], &[], None);
        styling.doc.set(Arc::new(whole));
        assert_eq!(styling.matches_for(3), vec![(8, 12, false)]);
        assert_eq!(styling.matches_for(5), vec![(8, 12, true)]);
        styling.find_current.set(None);
        assert_eq!(styling.matches_for(5), vec![(8, 12, false)]);
    }

    #[test]
    fn base_uses_and_split_matches_draw_on_removed_and_unchanged_rows() {
        let m = |display, start, end| Match {
            display,
            start,
            end,
        };
        let base_text = "let path = 1;\nlet old = path;\n";
        let head_text = "let path = 1;\nlet now = path + 1;\n";
        let file = Arc::new(crate::backend::build_loaded_file(
            "src/x.rs".into(),
            head_text.into(),
            base_text.into(),
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            String::new(),
        ));
        let live_file = RwSignal::new(file.clone());
        let highlights = RwSignal::new(Arc::new(Highlights {
            head: vec![(0, 4, 8), (1, 10, 14)],
            base: vec![(0, 4, 8), (1, 10, 14)],
        }));
        // Unified display rows: 0 unchanged, 1 ghost (`old = path`), 2 modified (`now = path + 1`).
        let find = RwSignal::new(Arc::new(vec![m(0, 4, 8), m(1, 10, 14), m(2, 10, 14)]));
        let find_current = RwSignal::new(Some(0));

        // Stacked: row 1 is the ghost, which draws its base highlight.
        let stacked_doc = RwSignal::new(Arc::new(doc::build(&file.buffer, &[], &[], None)));
        let stacked = PerchStyling::new(live_file, stacked_doc, highlights, find, find_current, 1);
        assert_eq!(stacked.highlights_for(0), vec![(4, 8)]);
        assert_eq!(stacked.highlights_for(1), vec![(10, 14)], "the ghost's use");
        assert_eq!(stacked.highlights_for(2), vec![(10, 14)]);

        // Split: both sides draw highlights and matches; on an unchanged
        // row only the active side marks the current match.
        let (left_doc, right_doc) =
            doc::build_split(&file.alignment, base_text, &file.buffer, &[], &[], None);
        let active = RwSignal::new(Side::Head);
        let left = PerchStyling::side(
            live_file,
            Side::Base,
            active,
            RwSignal::new(Arc::new(left_doc)),
            highlights,
            find,
            find_current,
            2,
        );
        let right = PerchStyling::side(
            live_file,
            Side::Head,
            active,
            RwSignal::new(Arc::new(right_doc)),
            highlights,
            find,
            find_current,
            3,
        );
        assert_eq!(left.highlights_for(1), vec![(10, 14)]);
        assert_eq!(right.highlights_for(1), vec![(10, 14)]);
        assert_eq!(left.matches_for(0), vec![(4, 8, false)]);
        assert_eq!(right.matches_for(0), vec![(4, 8, true)]);
        active.set(Side::Base);
        assert_eq!(left.matches_for(0), vec![(4, 8, true)]);
        assert_eq!(right.matches_for(0), vec![(4, 8, false)]);
        find_current.set(Some(1));
        assert_eq!(
            left.matches_for(1),
            vec![(10, 14, true)],
            "ghost match on left"
        );
    }
}
