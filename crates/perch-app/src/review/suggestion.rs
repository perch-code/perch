//! Suggested changes, as github.com has them on a review comment: a
//! fence named `suggestion` holds what the commented lines should read,
//! and the comment shows it as a diff of those lines against it.
//!
//! The composer's Suggest button starts one with the lines as they are,
//! to edit; the preview and the thread draw it against the lines it
//! replaces. Those come from the file as it is loaded, where the thread's
//! numbers count there, and otherwise from the hunk GitHub sent with the
//! comment. With neither, the suggestion is drawn on its own. Against
//! them, on an open pull request, it has Apply suggestion, which commits
//! it on the head branch as github.com does.

use perch_core::{Anchor, CommentThread, Side};

pub use perch_engine::review::suggestion::{Commit, Original};

use crate::review::cards::{hunk_tail, Tint};
use crate::review::model::{LoadedFile, ReviewState};

/// A plain suggestion replaces the selection. GitLab's explicit offsets
/// count lines before and after the line the note is attached to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuggestionRange {
    /// The editor's full selection when composing a new suggestion.
    Selection,
    /// A bare fence received from the forge.
    Bare,
    Around {
        before: u32,
        after: u32,
    },
}

impl SuggestionRange {
    pub fn parse(info: &str) -> Option<Self> {
        if info == "suggestion" {
            return Some(Self::Bare);
        }
        let offsets = info.strip_prefix("suggestion:")?;
        let number = |s: &str| {
            (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .then(|| s.parse::<u32>().ok())
                .flatten()
        };
        let (before, after) = if let Some(s) = offsets.strip_prefix('-') {
            match s.split_once('+') {
                Some((before, after)) => (number(before)?, number(after)?),
                None => (number(s)?, 0),
            }
        } else {
            (0, number(offsets.strip_prefix('+')?)?)
        };
        Some(Self::Around { before, after })
    }

    pub(super) fn supported_on(self, kind: Option<perch_core::ForgeKind>) -> bool {
        !matches!(self, Self::Around { .. })
            || kind.is_some_and(perch_core::ForgeKind::supports_offset_suggestions)
    }

    fn anchor(self, anchor: &Anchor, kind: Option<perch_core::ForgeKind>) -> Option<Anchor> {
        if !self.supported_on(kind) {
            return None;
        }
        let mut result = anchor.clone();
        if self == Self::Bare
            && kind.is_some_and(perch_core::ForgeKind::supports_offset_suggestions)
        {
            result.start_line = anchor.line;
        } else if let Self::Around { before, after } = self {
            result.start_line = anchor.line.checked_sub(before).filter(|n| *n > 0)?;
            result.line = anchor.line.checked_add(after)?;
        }
        Some(result)
    }
}

pub type OriginalAt = std::rc::Rc<dyn Fn(SuggestionRange) -> Option<Original>>;

/// The commit message github.com starts Apply suggestion with.
pub fn headline_for(path: &str) -> String {
    format!("Update {path}")
}

/// Whether `text` has a suggestion in it, so a body without one is drawn
/// as it always was.
pub fn has_suggestion(text: &str, kind: Option<perch_core::ForgeKind>) -> bool {
    text.contains("suggestion") && pulldown_cmark::Parser::new(text).any(|event| {
        matches!(event, pulldown_cmark::Event::Start(pulldown_cmark::Tag::CodeBlock(pulldown_cmark::CodeBlockKind::Fenced(info)))
            if info.split_whitespace().next().and_then(SuggestionRange::parse).is_some_and(|r| r.supported_on(kind)))
    })
}

/// The head lines `anchor` is on, read from the loaded file.
pub fn from_file(file: &LoadedFile, anchor: &Anchor) -> Option<Original> {
    if anchor.side != Side::Right {
        return None;
    }
    let first = anchor.start_line.min(anchor.line);
    let last = anchor.start_line.max(anchor.line);
    let text: Vec<&str> = file.buffer.text.lines().collect();
    let lines = (first..=last)
        .map(|n| {
            let display = file.buffer.display_line(n.checked_sub(1)? as usize)?;
            Some(text.get(display).copied().unwrap_or_default().to_string())
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Original { first, lines })
}

/// The head lines `anchor` is on, read from the end of the hunk GitHub
/// sent with its comment, which runs down to the commented line. `None`
/// when the hunk does not have them all.
pub fn from_hunk(hunk: &str, anchor: &Anchor) -> Option<Original> {
    if anchor.side != Side::Right {
        return None;
    }
    let first = anchor.start_line.min(anchor.line);
    let last = anchor.start_line.max(anchor.line);
    let wanted = first as usize..=last as usize;
    let lines: Vec<String> = hunk_tail(hunk, usize::MAX)
        .into_iter()
        .filter(|l| l.tint != Tint::Removed && l.number.is_some_and(|n| wanted.contains(&n)))
        .map(|l| l.text)
        .collect();
    let count = wanted.end() - wanted.start() + 1;
    (lines.len() == count).then_some(Original { first, lines })
}

/// The lines a suggestion on `anchor` replaces: the loaded file's where
/// the anchor's numbers count in it, else the hunk's. Tracked, so a view
/// built on it follows the file as it loads.
pub fn original(
    state: ReviewState,
    anchor: &Anchor,
    range: SuggestionRange,
    outdated: bool,
    hunk: Option<&str>,
) -> Option<Original> {
    let anchor = range.anchor(anchor, state.forge_kind())?;
    let from_loaded = || {
        let file = state.file(&anchor.path)?;
        // Under a commit's scope the file is that commit's, where the
        // numbers of a comment from GitHub may not count.
        if hunk.is_some() && file.scope != perch_git::Scope::Branch {
            return None;
        }
        from_file(&file, &anchor)
    };
    let loaded = if outdated { None } else { from_loaded() };
    loaded.or_else(|| from_hunk(hunk?, &anchor))
}

/// [`original`] for a thread: its anchor, and the hunk its first comment
/// from GitHub came with.
pub fn original_of(
    state: ReviewState,
    thread: &CommentThread,
    range: SuggestionRange,
) -> Option<Original> {
    let anchor = thread.anchor.as_ref()?;
    let hunk = thread
        .messages
        .first()
        .filter(|m| m.from_github())
        .and_then(|m| m.diff_hunk.as_deref());
    original(state, anchor, range, thread.outdated, hunk)
}

/// A suggestion of `lines` as they are, put in at the caret in `text`
/// with the fences on lines of their own, and where the caret goes
/// after: at the end of the last line, to edit from there, as github.com
/// leaves it.
pub fn insert(
    text: &str,
    (start, end): (usize, usize),
    lines: &[String],
    kind: Option<perch_core::ForgeKind>,
) -> (String, usize) {
    let (start, end) = (start.min(end), start.max(end).min(text.len()));
    let before = if start == 0 || text[..start].ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let after = if end == text.len() || text[end..].starts_with('\n') {
        ""
    } else {
        "\n"
    };
    let body = lines.join("\n");
    let fence = perch_knowledge::sanitize::fence_around(&body);
    let open = if kind.is_some_and(perch_core::ForgeKind::supports_offset_suggestions)
        && lines.len() > 1
    {
        format!("{before}{fence}suggestion:-{}+0\n", lines.len() - 1)
    } else {
        format!("{before}{fence}suggestion\n")
    };
    let mut out = String::with_capacity(text.len() + open.len() + body.len() + 8);
    out.push_str(&text[..start]);
    out.push_str(&open);
    out.push_str(&body);
    out.push('\n');
    out.push_str(&fence);
    out.push_str(after);
    out.push_str(&text[end..]);
    (out, start + open.len() + body.len())
}

/// The lines a message suggests when it is one suggestion and nothing
/// else, as the Suggest button leaves it. An empty fence suggests none,
/// taking the lines out; a fence holding one blank line suggests that.
pub fn single_suggestion(text: &str) -> Option<(SuggestionRange, Vec<String>)> {
    use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
    let mut events = Parser::new(text);
    let range = match events.next()? {
        Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
            SuggestionRange::parse(info.split_whitespace().next()?)?
        }
        _ => return None,
    };
    let mut body = String::new();
    for event in events.by_ref() {
        match event {
            Event::Text(t) => body.push_str(&t),
            Event::End(TagEnd::CodeBlock) => break,
            _ => return None,
        }
    }
    if events.next().is_some() {
        return None;
    }
    if body.is_empty() {
        return Some((range, Vec::new()));
    }
    let body = body.strip_suffix('\n').unwrap_or(&body);
    Some((range, body.split('\n').map(str::to_string).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only_suggestion(text: &str) -> Option<Vec<String>> {
        single_suggestion(text).map(|(_, lines)| lines)
    }

    #[test]
    fn gitlab_offsets_replace_the_range_relative_to_the_note_line() {
        let (range, lines) = single_suggestion("```suggestion:-2+1\nreplacement\n```").unwrap();
        let (out, _) = insert(
            "",
            (0, 0),
            &["first".into(), "last".into()],
            Some(perch_core::ForgeKind::GitLab),
        );
        assert_eq!(
            single_suggestion(&out).unwrap().0,
            SuggestionRange::Around {
                before: 1,
                after: 0
            }
        );
        let gl = Some(perch_core::ForgeKind::GitLab);
        assert_eq!(
            SuggestionRange::parse("suggestion")
                .unwrap()
                .anchor(&anchor(2, 5), gl),
            Some(anchor(5, 5))
        );
        assert_eq!(
            SuggestionRange::Bare.anchor(&anchor(2, 5), None),
            Some(anchor(2, 5))
        );
        assert_eq!(
            SuggestionRange::parse("suggestion:-2")
                .unwrap()
                .anchor(&anchor(2, 5), gl),
            Some(anchor(3, 5))
        );
        assert_eq!(
            SuggestionRange::parse("suggestion:+3")
                .unwrap()
                .anchor(&anchor(2, 5), gl),
            Some(anchor(5, 8))
        );
        assert_eq!(lines, ["replacement"]);
        assert_eq!(range.anchor(&anchor(4, 5), gl), Some(anchor(3, 6)));
        assert_eq!(
            range.anchor(&anchor(4, 5), Some(perch_core::ForgeKind::GitHub)),
            None
        );
        assert!(range.anchor(&anchor(1, 2), None).is_none());
        assert!(single_suggestion("```suggestion:-2+oops\nx\n```").is_none());
    }

    fn anchor(start: u32, line: u32) -> Anchor {
        Anchor {
            path: "src/x.rs".into(),
            start_line: start,
            line,
            side: Side::Right,
            commit_sha: "h".into(),
        }
    }

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_file_gives_the_head_lines_and_skips_the_removed_ones() {
        let file = crate::backend::build_loaded_file(
            "src/x.rs".into(),
            "a\nb2\nc\nd\n".into(),
            "a\nb\nc\nd\n".into(),
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            String::new(),
        );
        assert_eq!(
            from_file(&file, &anchor(1, 3)),
            Some(Original {
                first: 1,
                lines: lines(&["a", "b2", "c"])
            })
        );
        assert_eq!(
            from_file(&file, &anchor(4, 4)),
            Some(Original {
                first: 4,
                lines: lines(&["d"])
            })
        );
        assert_eq!(from_file(&file, &anchor(9, 9)), None, "past the end");
    }

    #[test]
    fn the_hunk_gives_the_commented_lines_from_its_end() {
        let hunk = "@@ -10,4 +10,5 @@ fn f() {\n a\n-b\n+b2\n+b3\n c";
        assert_eq!(
            from_hunk(hunk, &anchor(11, 13)),
            Some(Original {
                first: 11,
                lines: lines(&["b2", "b3", "c"])
            })
        );
        assert_eq!(
            from_hunk(hunk, &anchor(13, 13)),
            Some(Original {
                first: 13,
                lines: lines(&["c"])
            })
        );
        assert_eq!(from_hunk(hunk, &anchor(8, 13)), None, "not all in the hunk");
    }

    #[test]
    fn a_suggestion_goes_in_on_lines_of_its_own_with_the_caret_after_the_code() {
        let code = lines(&["    mut manifest,"]);
        let (out, at) = insert("", (0, 0), &code, None);
        assert_eq!(out, "```suggestion\n    mut manifest,\n```");
        assert_eq!(&out[..at], "```suggestion\n    mut manifest,");

        let (out, at) = insert("see this", (8, 8), &code, None);
        assert_eq!(out, "see this\n```suggestion\n    mut manifest,\n```");
        assert_eq!(&out[at..], "\n```");

        let (out, _) = insert("above\nbelow", (6, 6), &code, None);
        assert_eq!(out, "above\n```suggestion\n    mut manifest,\n```\nbelow");
    }

    #[test]
    fn a_suggestion_can_replace_lines_containing_a_markdown_fence() {
        let code = lines(&["```rust", "fn example() {}", "```", "More text"]);
        let (body, at) = insert("", (0, 0), &code, None);
        assert_eq!(only_suggestion(&body), Some(code));
        assert!(has_suggestion(&body, Some(perch_core::ForgeKind::GitHub)));
        assert!(body[..at].ends_with("More text"));
    }

    #[test]
    fn an_empty_line_is_suggested_as_an_empty_line() {
        let (out, _) = insert("", (0, 0), &lines(&[""]), None);
        assert_eq!(out, "```suggestion\n\n```");
    }

    #[test]
    fn a_message_of_one_suggestion_gives_its_lines() {
        assert_eq!(
            only_suggestion("```suggestion\n    a,\n    b,\n```"),
            Some(lines(&["    a,", "    b,"]))
        );
        assert_eq!(
            only_suggestion("```suggestion\n```"),
            Some(vec![]),
            "taken out"
        );
        assert_eq!(
            only_suggestion("```suggestion\n\n```"),
            Some(lines(&[""])),
            "one blank line"
        );
        assert_eq!(
            only_suggestion("\n```suggestion\nx\n```\n\n"),
            Some(lines(&["x"]))
        );
        assert_eq!(
            only_suggestion("why:\n```suggestion\nx\n```"),
            None,
            "words beside it"
        );
        assert_eq!(only_suggestion("```suggestion\nx\n```\nsee?"), None);
        assert_eq!(only_suggestion("```rust\nx\n```"), None);
        assert_eq!(
            only_suggestion("```suggestion\nx\n```\n```suggestion\ny\n```"),
            None
        );
    }
}
