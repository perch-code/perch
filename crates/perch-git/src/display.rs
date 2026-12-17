//! The unified diff as a buffer the editor can render directly.
//!
//! Floem's editor cannot attach background colour to phantom text, and
//! injecting ghost lines needs a custom `Document` implementation. Splicing
//! the removed lines into one synthetic buffer sidesteps both: the editor
//! renders plain text, and a side table says what each display line really
//! is. Everything that needs a real file position, above all the language
//! server, translates through that table first.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::diff::{FileDiff, LineStatus};

const ROW_TAG_SHIFT: u32 = 30;
const ROW_LINE_MASK: u32 = (1u32 << ROW_TAG_SHIFT) - 1;
const ROW_TAG_UNCHANGED: u32 = 0 << ROW_TAG_SHIFT;
const ROW_TAG_ADDED: u32 = 1 << ROW_TAG_SHIFT;
const ROW_TAG_MODIFIED: u32 = 2 << ROW_TAG_SHIFT;
const ROW_TAG_DELETED: u32 = 3 << ROW_TAG_SHIFT;

#[inline]
fn pack_row(row: Row) -> u32 {
    match row {
        Row::Head { head_line, status } => {
            let tag = match status {
                LineStatus::Unchanged => ROW_TAG_UNCHANGED,
                LineStatus::Added => ROW_TAG_ADDED,
                LineStatus::Modified => ROW_TAG_MODIFIED,
            };
            tag | ((head_line as u32) & ROW_LINE_MASK)
        }
        Row::Deleted { base_line } => ROW_TAG_DELETED | ((base_line as u32) & ROW_LINE_MASK),
    }
}

#[inline]
fn unpack_row(bits: u32) -> Row {
    let line = (bits & ROW_LINE_MASK) as usize;
    match bits & !ROW_LINE_MASK {
        ROW_TAG_UNCHANGED => Row::Head {
            head_line: line,
            status: LineStatus::Unchanged,
        },
        ROW_TAG_ADDED => Row::Head {
            head_line: line,
            status: LineStatus::Added,
        },
        ROW_TAG_MODIFIED => Row::Head {
            head_line: line,
            status: LineStatus::Modified,
        },
        _ => Row::Deleted { base_line: line },
    }
}

/// What a single rendered line actually is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Row {
    /// A line of the head file, at `head_line` (zero based).
    Head {
        head_line: usize,
        status: LineStatus,
    },
    /// A line the pull request removed, at `base_line` in the base file.
    Deleted { base_line: usize },
}

impl Row {
    pub fn head_line(self) -> Option<usize> {
        match self {
            Row::Head { head_line, .. } => Some(head_line),
            Row::Deleted { .. } => None,
        }
    }

    pub fn is_deleted(self) -> bool {
        matches!(self, Row::Deleted { .. })
    }

    pub fn status(self) -> Option<LineStatus> {
        match self {
            Row::Head { status, .. } => Some(status),
            Row::Deleted { .. } => None,
        }
    }
}

/// A file laid out for display, with the mapping back to real positions.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DisplayBuffer {
    /// The text handed to the editor (shared so callers avoid duplicating the file).
    pub text: Arc<str>,
    /// Packed 4-byte rows (`2-bit tag | 30-bit line number`). Empty for plain
    /// buffers, where row `i` is implicitly `Row::Head { head_line: i, status: Unchanged }`.
    packed_rows: Vec<u32>,
    /// Number of lines when `packed_rows` is empty (plain buffer).
    plain_lines: u32,
    /// Display lines that begin a change, for next and previous change.
    pub change_starts: Vec<usize>,
    /// O(1) index from zero-based `head_line` to its display line.
    /// Empty for plain/identity buffers (where display line == head line) or
    /// buffers deserialized from JSON (which fall back cleanly).
    #[serde(skip)]
    head_to_display: Vec<u32>,
}

impl Default for DisplayBuffer {
    fn default() -> Self {
        Self {
            text: Arc::from(""),
            packed_rows: Vec::new(),
            plain_lines: 0,
            change_starts: Vec::new(),
            head_to_display: Vec::new(),
        }
    }
}

/// Iterator over [`Row`]s in a [`DisplayBuffer`].
pub struct RowIter<'a> {
    buffer: &'a DisplayBuffer,
    front: usize,
    back: usize,
}

impl Iterator for RowIter<'_> {
    type Item = Row;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.front >= self.back {
            return None;
        }
        let i = self.front;
        self.front += 1;
        self.buffer.row(i)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.back - self.front;
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for RowIter<'_> {}

impl DoubleEndedIterator for RowIter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.front >= self.back {
            return None;
        }
        self.back -= 1;
        self.buffer.row(self.back)
    }
}

impl DisplayBuffer {
    /// A file with no diff: every line is itself.
    pub fn plain(text: &str) -> Self {
        Self::plain_arc(Arc::from(text))
    }

    /// A file with no diff, reusing an already-allocated `Arc<str>`.
    pub fn plain_arc(text: Arc<str>) -> Self {
        let plain_lines = line_count(&text) as u32;
        Self {
            text,
            packed_rows: Vec::new(),
            plain_lines,
            change_starts: Vec::new(),
            head_to_display: Vec::new(),
        }
    }

    /// Splice the removed lines of `diff` into `head`.
    ///
    /// `diff` carries the removed lines and where they were; `base` is kept in
    /// the signature for callers, while exact capacity comes from `diff.deleted`.
    pub fn unified(head: &str, _base: &str, diff: &FileDiff) -> Self {
        let deleted_lines: usize = diff.deleted.iter().map(|r| r.lines.len()).sum();
        let deleted_bytes: usize = diff
            .deleted
            .iter()
            .flat_map(|r| r.lines.iter())
            .map(|l| l.len() + 1)
            .sum();
        let head_count_est = diff.line_status.len();
        let mut text = String::with_capacity(head.len() + deleted_bytes + 1);
        let mut packed_rows = Vec::with_capacity(head_count_est + deleted_lines);
        let mut head_to_display = Vec::with_capacity(head_count_est);
        let mut change_starts = Vec::new();
        let mut previous_changed = false;

        let push = |text: &mut String, rows: &mut Vec<u32>, line: &str, row: Row| {
            if !rows.is_empty() {
                text.push('\n');
            }
            text.push_str(line);
            rows.push(pack_row(row));
        };

        let sorted_deleted = diff
            .deleted
            .windows(2)
            .all(|w| w[0].before_line <= w[1].before_line);

        if sorted_deleted {
            let mut del_idx = 0usize;
            for (head_line, line) in head.lines().enumerate() {
                while del_idx < diff.deleted.len() && diff.deleted[del_idx].before_line <= head_line
                {
                    let run = &diff.deleted[del_idx];
                    for (offset, ghost) in run.lines.iter().enumerate() {
                        if !previous_changed {
                            change_starts.push(packed_rows.len());
                        }
                        previous_changed = true;
                        push(
                            &mut text,
                            &mut packed_rows,
                            ghost,
                            Row::Deleted {
                                base_line: run.base_line + offset,
                            },
                        );
                    }
                    del_idx += 1;
                }

                let status = diff.status_at(head_line);
                let changed = status != LineStatus::Unchanged;
                if changed && !previous_changed {
                    change_starts.push(packed_rows.len());
                }
                previous_changed = changed;
                head_to_display.push(packed_rows.len() as u32);
                push(
                    &mut text,
                    &mut packed_rows,
                    line,
                    Row::Head { head_line, status },
                );
            }

            // Anything removed from the end of the file.
            while del_idx < diff.deleted.len() {
                let run = &diff.deleted[del_idx];
                for (offset, ghost) in run.lines.iter().enumerate() {
                    if !previous_changed {
                        change_starts.push(packed_rows.len());
                    }
                    previous_changed = true;
                    push(
                        &mut text,
                        &mut packed_rows,
                        ghost,
                        Row::Deleted {
                            base_line: run.base_line + offset,
                        },
                    );
                }
                del_idx += 1;
            }
        } else {
            let head_lines: Vec<&str> = head.lines().collect();
            let mut deletions_at: Vec<Vec<(usize, &str)>> = vec![Vec::new(); head_lines.len() + 1];
            for run in &diff.deleted {
                let anchor = run.before_line.min(head_lines.len());
                for (offset, line) in run.lines.iter().enumerate() {
                    deletions_at[anchor].push((run.base_line + offset, line.as_str()));
                }
            }

            for (head_line, line) in head_lines.iter().enumerate() {
                for (base_line, ghost) in &deletions_at[head_line] {
                    if !previous_changed {
                        change_starts.push(packed_rows.len());
                    }
                    previous_changed = true;
                    push(
                        &mut text,
                        &mut packed_rows,
                        ghost,
                        Row::Deleted {
                            base_line: *base_line,
                        },
                    );
                }

                let status = diff.status_at(head_line);
                let changed = status != LineStatus::Unchanged;
                if changed && !previous_changed {
                    change_starts.push(packed_rows.len());
                }
                previous_changed = changed;
                head_to_display.push(packed_rows.len() as u32);
                push(
                    &mut text,
                    &mut packed_rows,
                    line,
                    Row::Head { head_line, status },
                );
            }

            for (base_line, ghost) in &deletions_at[head_lines.len()] {
                if !previous_changed {
                    change_starts.push(packed_rows.len());
                }
                previous_changed = true;
                push(
                    &mut text,
                    &mut packed_rows,
                    ghost,
                    Row::Deleted {
                        base_line: *base_line,
                    },
                );
            }
        }

        if !packed_rows.is_empty() {
            text.push('\n');
        }

        Self {
            text: Arc::from(text),
            packed_rows,
            plain_lines: 0,
            change_starts,
            head_to_display,
        }
    }

    #[inline]
    pub fn row(&self, display_line: usize) -> Option<Row> {
        if self.packed_rows.is_empty() {
            (display_line < self.plain_lines as usize).then_some(Row::Head {
                head_line: display_line,
                status: LineStatus::Unchanged,
            })
        } else {
            self.packed_rows.get(display_line).copied().map(unpack_row)
        }
    }

    /// Iterate over every row in display order without allocating.
    #[inline]
    pub fn iter_rows(&self) -> RowIter<'_> {
        RowIter {
            buffer: self,
            front: 0,
            back: self.len(),
        }
    }

    /// Translate a display line to a head-file line.
    ///
    /// `None` for a ghost line, which has no position in the head file. Every
    /// language server request must go through this.
    pub fn head_line(&self, display_line: usize) -> Option<usize> {
        self.row(display_line)?.head_line()
    }

    /// Translate a head-file line back to where it is displayed.
    pub fn display_line(&self, head_line: usize) -> Option<usize> {
        if self.packed_rows.is_empty() {
            return (head_line < self.plain_lines as usize).then_some(head_line);
        }
        if !self.head_to_display.is_empty() {
            return self.head_to_display.get(head_line).map(|&d| d as usize);
        }
        if self.row(head_line).and_then(|r| r.head_line()) == Some(head_line) {
            return Some(head_line);
        }
        self.iter_rows()
            .position(|r| r.head_line() == Some(head_line))
    }

    #[inline]
    pub fn len(&self) -> usize {
        if self.packed_rows.is_empty() {
            self.plain_lines as usize
        } else {
            self.packed_rows.len()
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn next_change(&self, from: usize) -> Option<usize> {
        let idx = self.change_starts.partition_point(|&s| s <= from);
        self.change_starts.get(idx).copied()
    }

    pub fn previous_change(&self, from: usize) -> Option<usize> {
        let idx = self.change_starts.partition_point(|&s| s < from);
        idx.checked_sub(1).map(|i| self.change_starts[i])
    }
}

fn line_count(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.lines().count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::file_diff;

    #[test]
    fn a_plain_file_maps_every_line_to_itself() {
        let b = DisplayBuffer::plain("a\nb\nc\n");
        assert_eq!(b.len(), 3);
        assert_eq!(b.head_line(0), Some(0));
        assert_eq!(b.head_line(2), Some(2));
        assert!(b.change_starts.is_empty());
    }

    #[test]
    fn an_unchanged_file_renders_exactly_its_own_text() {
        let head = "a\nb\nc\n";
        let d = file_diff(head, head);
        let b = DisplayBuffer::unified(head, head, &d);
        assert_eq!(&*b.text, head);
        assert!(b.iter_rows().all(|r| !r.is_deleted()));
    }

    #[test]
    fn removed_lines_appear_above_the_line_that_replaced_them() {
        let base = "a\nb\nc\n";
        let head = "a\nB\nc\n";
        let d = file_diff(base, head);
        let b = DisplayBuffer::unified(head, base, &d);

        // a, ghost(b), B, c
        assert_eq!(b.len(), 4);
        assert_eq!(
            b.row(0),
            Some(Row::Head {
                head_line: 0,
                status: LineStatus::Unchanged
            })
        );
        assert!(b.row(1).unwrap().is_deleted());
        assert_eq!(b.row(2).unwrap().head_line(), Some(1));
        assert_eq!(
            b.text.lines().nth(1),
            Some("b"),
            "the ghost carries the old text"
        );
        assert_eq!(b.text.lines().nth(2), Some("B"));
    }

    #[test]
    fn a_removed_line_keeps_its_own_base_line_when_its_text_repeats() {
        let base = "fn a() {\n    x\n}\nfn b() {\n    y\n}\n";
        let head = "fn a() {\n    x\n}\nfn b() {\n    y\n";
        let d = file_diff(base, head);
        let b = DisplayBuffer::unified(head, base, &d);

        let ghost = b.iter_rows().position(|r| r.is_deleted()).unwrap();
        assert_eq!(b.row(ghost), Some(Row::Deleted { base_line: 5 }));
    }

    #[test]
    fn a_ghost_line_has_no_head_position() {
        let base = "a\nb\nc\n";
        let head = "a\nc\n";
        let d = file_diff(base, head);
        let b = DisplayBuffer::unified(head, base, &d);

        let ghost = b.iter_rows().position(|r| r.is_deleted()).unwrap();
        assert_eq!(
            b.head_line(ghost),
            None,
            "a language server must never be asked about a deleted line"
        );
    }

    #[test]
    fn ghost_lines_carry_their_base_line_number() {
        let base = "a\nb\nc\nd\n";
        let head = "a\nd\n";
        let d = file_diff(base, head);
        let b = DisplayBuffer::unified(head, base, &d);

        let ghosts: Vec<Row> = b.iter_rows().filter(|r| r.is_deleted()).collect();
        assert_eq!(ghosts.len(), 2);
        assert_eq!(ghosts[0], Row::Deleted { base_line: 1 });
        assert_eq!(ghosts[1], Row::Deleted { base_line: 2 });
    }

    #[test]
    fn head_lines_round_trip_through_the_display_mapping() {
        let base = "a\nb\nc\nd\ne\n";
        let head = "a\nX\nc\nY\ne\n";
        let d = file_diff(base, head);
        let b = DisplayBuffer::unified(head, base, &d);

        for head_line in 0..head.lines().count() {
            let display = b
                .display_line(head_line)
                .expect("every head line is displayed");
            assert_eq!(b.head_line(display), Some(head_line));
        }
    }

    #[test]
    fn every_head_line_survives_the_splice() {
        let base = "one\ntwo\nthree\n";
        let head = "one\ntwo prime\nthree\nfour\n";
        let d = file_diff(base, head);
        let b = DisplayBuffer::unified(head, base, &d);

        let rendered: Vec<&str> = b.text.lines().collect();
        for line in head.lines() {
            assert!(
                rendered.contains(&line),
                "{line:?} vanished from the buffer"
            );
        }
    }

    #[test]
    fn the_row_table_matches_the_rendered_line_count() {
        let base = "a\nb\nc\n";
        let head = "a\nX\nY\n";
        let d = file_diff(base, head);
        let b = DisplayBuffer::unified(head, base, &d);
        assert_eq!(b.len(), b.text.lines().count());
    }

    #[test]
    fn a_new_file_is_all_additions_with_no_ghosts() {
        let head = "a\nb\n";
        let d = file_diff("", head);
        let b = DisplayBuffer::unified(head, "", &d);
        assert!(b.iter_rows().all(|r| r.status() == Some(LineStatus::Added)));
        assert!(!b.iter_rows().any(|r| r.is_deleted()));
    }

    #[test]
    fn a_deleted_file_is_all_ghosts() {
        let base = "a\nb\n";
        let d = file_diff(base, "");
        let b = DisplayBuffer::unified("", base, &d);
        assert_eq!(b.len(), 2);
        assert!(b.iter_rows().all(|r| r.is_deleted()));
        assert_eq!(&*b.text, "a\nb\n");
    }

    #[test]
    fn changes_are_navigable_forward_and_back() {
        let base = "a\nb\nc\nd\ne\n";
        let head = "a\nB\nc\nD\ne\n";
        let d = file_diff(base, head);
        let b = DisplayBuffer::unified(head, base, &d);

        assert_eq!(b.change_starts.len(), 2, "two separate changed regions");
        let first = b.change_starts[0];
        let second = b.change_starts[1];
        assert_eq!(
            b.next_change(0),
            Some(first).filter(|f| *f > 0).or(Some(second))
        );
        assert_eq!(b.next_change(first), Some(second));
        assert_eq!(b.next_change(second), None);
        assert_eq!(b.previous_change(second), Some(first));
        assert_eq!(b.previous_change(0), None);
    }

    #[test]
    fn a_removal_at_end_of_file_still_renders() {
        let base = "a\nb\nc\n";
        let head = "a\n";
        let d = file_diff(base, head);
        let b = DisplayBuffer::unified(head, base, &d);
        assert_eq!(b.len(), 3);
        assert!(b.row(1).unwrap().is_deleted());
        assert!(b.row(2).unwrap().is_deleted());
    }

    #[test]
    fn an_empty_file_produces_an_empty_buffer() {
        let b = DisplayBuffer::plain("");
        assert!(b.is_empty());
        assert_eq!(b.head_line(0), None);
    }
}
