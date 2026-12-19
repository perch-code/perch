//! An insertion belongs to the selection where recording began. Other
//! changes to the draft, including a paste over that selection, must survive.
use std::ops::Range;

pub struct Draft {
    pub text: String,
    pub selection: Range<usize>,
}

fn common(a: &str, b: &str, reverse: bool) -> usize {
    let chars = |(a, b): &(char, char)| a == b;
    if reverse {
        a.chars()
            .rev()
            .zip(b.chars().rev())
            .take_while(chars)
            .map(|(a, _)| a.len_utf8())
            .sum()
    } else {
        a.chars()
            .zip(b.chars())
            .take_while(chars)
            .map(|(a, _)| a.len_utf8())
            .sum()
    }
}

impl Draft {
    fn map_end(&self, current: &str, suffix_first: bool) -> usize {
        let old = self.text.as_str();
        let tail = if suffix_first {
            common(old, current, true)
        } else {
            0
        };
        let head = common(
            &old[..old.len() - tail],
            &current[..current.len() - tail],
            false,
        );
        let tail = common(&old[head..], &current[head..], true);
        let end = self.selection.end;
        if end < head {
            end
        } else {
            current.len() - (old.len() - end).min(tail)
        }
    }

    /// The returned range is in the *current* document, in UTF-8 bytes.
    pub fn insertion(&self, current: &str, spoken: &str) -> Option<(Range<usize>, String)> {
        let words = spoken.trim();
        if words.is_empty() {
            return None;
        }
        let range = if current == self.text {
            self.selection.clone()
        } else {
            // Repeated words admit two alignments. Keep all new text to
            // the left of the insertion in ambiguous cases.
            let at = self
                .map_end(current, false)
                .max(self.map_end(current, true));
            at..at
        };
        let mut insert = words.to_owned();
        if range.is_empty() {
            let left = current[..range.start].chars().next_back();
            let right = current[range.end..].chars().next();
            if left.is_some_and(|c| c.is_alphanumeric() || ".,!?;:)]}’”".contains(c))
                && !words.starts_with(['.', ',', '!', '?', ';', ':', ')', ']', '}'])
            {
                insert.insert(0, ' ');
            }
            if right.is_some_and(|c| c.is_alphanumeric() || "([{‘“".contains(c))
                && !words.ends_with(['(', '[', '{'])
            {
                insert.push(' ');
            }
        }
        Some((range, insert))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn apply(before: &str, selection: Range<usize>, now: &str, spoken: &str) -> String {
        let mut out = now.to_owned();
        let d = Draft {
            text: before.into(),
            selection,
        };
        if let Some((range, insert)) = d.insertion(now, spoken) {
            assert!(now.get(range.clone()).is_some());
            out.replace_range(range, &insert);
        }
        out
    }

    #[test]
    fn words_and_selection() {
        assert_eq!(
            apply("hi all", 3..6, "hi all", " everyone. "),
            "hi everyone."
        );
        assert_eq!(apply("hi, all", 3..3, "hi, all", "there"), "hi, there all");
        assert_eq!(apply("all!", 0..0, "all!", "hello"), "hello all!");
        assert_eq!(apply("hi", 2..2, "hi", " . "), "hi.");
        assert_eq!(apply("old", 0..3, "old", "  "), "old");
    }

    #[test]
    fn concurrent_changes_are_never_replaced() {
        assert_eq!(
            apply("hi now", 2..2, "oh hi now", "there"),
            "oh hi there now"
        );
        assert_eq!(apply("hi now", 2..2, "hi now!", "there"), "hi there now!");
        assert_eq!(
            apply("hi now", 3..6, "hi friend", "there"),
            "hi friend there"
        );
        assert_eq!(apply("aa", 1..1, "aaa", "x"), "aa x a");
        assert_eq!(apply("🐦一 二", 7..7, "🐧一 二", "hi"), "🐧一 hi 二");
        assert_eq!(apply("x", 1..1, "", "hi"), "hi");
    }
}
