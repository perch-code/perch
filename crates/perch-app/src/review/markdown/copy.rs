//! Markdown for a selection. Use the same spans and byte offsets as layout,
//! so a partial selection can close its own markup and never includes hidden
//! text, collapsed details or the reference rows below an answer.

use std::ops::Range;
use std::rc::Rc;

use super::{shown, Align, Span};
use crate::review::linked_text::SelectedRun;

/// The first line can have a heading or list marker. Later lines keep
/// the indentation of the list and any enclosing block quotes.
#[derive(Clone, Default)]
pub(super) struct Prefix {
    first: String,
    rest: String,
    gap: Gap,
}

#[derive(Clone, Default)]
enum Gap {
    #[default]
    Paragraph,
    Quoted(String),
    Line,
    Cell {
        column: usize,
        head: bool,
        align: Rc<[Align]>,
    },
}

impl Prefix {
    pub fn next_block(&mut self) {
        self.first.clone_from(&self.rest);
        // The blank line belongs to the enclosing block, before the
        // next paragraph adds its own list or quote marker.
        self.gap = match self.rest.trim_end() {
            "" => Gap::Paragraph,
            quote => Gap::Quoted(quote.to_owned()),
        };
    }

    pub fn heading(mut self, level: u8) -> Self {
        self.first.push_str(&"#".repeat(level.into()));
        self.first.push(' ');
        self
    }

    pub fn quote(mut self) -> Self {
        self.first.push_str("> ");
        self.rest.push_str("> ");
        self
    }

    pub fn alert(mut self, title: &str) -> Self {
        self = self.quote();
        self.first
            .push_str(&format!("[!{}]\n{}", title.to_uppercase(), self.rest));
        self
    }

    pub fn item(&mut self, number: Option<u64>, checked: Option<bool>, tight: bool) {
        if tight {
            self.gap = Gap::Line;
        }
        let marker = number.map_or_else(|| "- ".to_owned(), |n| format!("{n}. "));
        self.first.push_str(&marker);
        self.rest.push_str(&" ".repeat(marker.len()));
        if let Some(checked) = checked {
            self.first.push_str(if checked { "[x] " } else { "[ ] " });
        }
    }

    pub fn cell(&mut self, column: usize, head: bool, align: Rc<[Align]>) {
        self.gap = Gap::Cell {
            column,
            head,
            align,
        };
    }

    fn append(&self, out: &mut String, body: &str) {
        if !out.is_empty() {
            match self.gap {
                Gap::Paragraph => out.push_str("\n\n"),
                Gap::Quoted(ref quote) => {
                    out.push('\n');
                    out.push_str(quote);
                    out.push('\n');
                }
                Gap::Line => out.push('\n'),
                Gap::Cell { .. } => unreachable!(),
            }
        }
        out.push_str(&self.first);
        if self.rest.is_empty() {
            out.push_str(body);
        } else {
            out.push_str(&body.replace('\n', &format!("\n{}", self.rest)));
        }
    }

    pub fn code(&self, out: &mut String, run: SelectedRun<'_>, lang: Option<&str>) {
        let code = &run.text[run.range];
        if !run.across_runs && code.len() != run.text.len() {
            out.push_str(code);
            return;
        }
        let fence = perch_knowledge::sanitize::fence_around(code);
        let lang = lang.unwrap_or_default();
        self.append(out, &format!("{fence}{lang}\n{code}\n{fence}"));
    }

    pub fn prose(&self, out: &mut String, run: SelectedRun<'_>, spans: &[Span]) {
        let whole = run.range.len() == run.text.len();
        let body = inlines(spans, run.range, run.text.len());
        if !run.across_runs && (!whole || matches!(self.gap, Gap::Cell { .. })) {
            out.push_str(&body);
            return;
        }
        let Gap::Cell {
            column,
            head,
            align,
        } = &self.gap
        else {
            self.append(out, &body);
            return;
        };
        if *column == 0 || out.is_empty() {
            if !out.is_empty() {
                out.push_str(if *head { "\n\n" } else { "\n" });
            }
            out.push_str(if *head { &self.first } else { &self.rest });
            out.push_str("| ");
        } else {
            out.push_str(" | ");
        }
        out.push_str(&body.replace('|', "\\|").replace('\n', "<br>"));
        if column + 1 == align.len() {
            out.push_str(" |");
            if *head {
                out.push('\n');
                out.push_str(&self.rest);
                out.push('|');
                for col in align.iter() {
                    out.push_str(match col {
                        Align::Left => " --- |",
                        Align::Center => " :---: |",
                        Align::Right => " ---: |",
                    });
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark<'a> {
    Style(&'static str),
    Link(&'a str),
}

fn marks(span: &Span) -> impl Iterator<Item = Mark<'_>> {
    [
        span.bold.then_some(Mark::Style("**")),
        span.italic.then_some(Mark::Style("_")),
        span.strike.then_some(Mark::Style("~~")),
        span.link
            .as_deref()
            .filter(|_| !span.inferred)
            .map(Mark::Link),
    ]
    .into_iter()
    .flatten()
}

fn inlines(spans: &[Span], range: Range<usize>, len: usize) -> String {
    let mut selected = Vec::new();
    let mut at = 0;
    for span in spans {
        let start = at;
        at += shown(span).len();
        let part = start.max(range.start)..at.min(range.end);
        if span.math.is_some() {
            if range.contains(&start) || (start == len && range.end == len) {
                selected.push((span, ""));
            }
        } else if !part.is_empty() {
            selected.push((span, &span.text[part.start - start..part.end - start]));
        }
    }
    formatted(&selected, &mut Vec::new())
}

/// The longest common style is the outermost one. This keeps both
/// `**[a](url) b**` and `[**a** b](url)` intact. Each level takes one
/// of the four marks out of consideration.
fn formatted<'a>(mut pieces: &[(&'a Span, &str)], outer: &mut Vec<Mark<'a>>) -> String {
    let mut out = String::new();
    while let Some(&(span, text)) = pieces.first() {
        let group = marks(span)
            .filter(|mark| !outer.contains(mark))
            .map(|mark| {
                let n = pieces
                    .iter()
                    .take_while(|(next, _)| marks(next).any(|m| m == mark))
                    .count();
                (mark, n)
            })
            .max_by_key(|&(_, n)| n);
        if let Some((mark, n)) = group {
            outer.push(mark);
            let inner = formatted(&pieces[..n], outer);
            outer.pop();
            match mark {
                Mark::Link(url) => {
                    out.push('[');
                    out.push_str(&inner);
                    out.push_str("](");
                    if url.contains([' ', '(', ')']) {
                        out.push('<');
                        out.push_str(url);
                        out.push('>');
                    } else {
                        out.push_str(url);
                    }
                    out.push(')');
                }
                Mark::Style(marker) => {
                    // A selection can cut into a style at whitespace.
                    // Markdown needs the markers against the words.
                    let words = inner.trim();
                    if words.is_empty() {
                        out.push_str(&inner);
                    } else {
                        out.push_str(&inner[..inner.len() - inner.trim_start().len()]);
                        out.push_str(marker);
                        out.push_str(words);
                        out.push_str(marker);
                        out.push_str(&inner[inner.trim_end().len()..]);
                    }
                }
            }
            pieces = &pieces[n..];
            continue;
        }
        if let Some(math) = &span.math {
            out.push('$');
            out.push_str(&math.source);
            out.push('$');
        } else if span.inferred {
            out.push_str(text);
        } else if span.code {
            inline_code(&mut out, text);
        } else {
            for c in text.chars() {
                if matches!(c, '\\' | '`' | '*' | '[' | ']') {
                    out.push('\\');
                }
                out.push(c);
            }
        }
        pieces = &pieces[1..];
    }
    out
}

fn inline_code(out: &mut String, code: &str) {
    let longest = code.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let ticks = "`".repeat(longest + 1);
    let pad = code.starts_with('`')
        || code.ends_with('`')
        || (code.starts_with(' ') && code.ends_with(' ') && !code.trim().is_empty());
    out.push_str(&ticks);
    if pad {
        out.push(' ');
    }
    out.push_str(code);
    if pad {
        out.push(' ');
    }
    out.push_str(&ticks);
}

#[cfg(test)]
mod tests {
    use super::super::{parse_in, Block};
    use super::*;

    fn select(markdown: &str, words: &str) -> String {
        let blocks = parse_in(markdown, Some("org/repo"));
        let Block::Paragraph(spans) = &blocks[0] else {
            panic!()
        };
        let text: String = spans.iter().map(shown).collect();
        let start = text.find(words).unwrap();
        inlines(spans, start..start + words.len(), text.len())
    }

    #[test]
    fn partial_spans_keep_balanced_markup_and_only_the_selected_words() {
        let md = "Use **café crème** and [the _new_ docs](guide.md) today.";
        assert_eq!(
            select(md, "crème and the new do"),
            "**crème** and [the _new_ do](guide.md)"
        );
        assert_eq!(select("Use `read_at` here.", "read"), "`read`");
        assert_eq!(select("~~abc~~", "b"), "~~b~~");
    }

    #[test]
    fn nested_styles_and_literal_markers_survive_pasting() {
        for md in ["**[a](url) b**", "[**a** b](url)"] {
            assert_eq!(select(md, "a b"), md);
        }
        assert_eq!(select("**two words**", " words"), " **words**");
        assert_eq!(select(r"Try \*this\*.", "*this*"), r"\*this\*");
    }

    #[test]
    fn inferred_links_stay_bare_and_explicit_links_keep_their_destination() {
        let md = "See @alice, #123 and [the **docs**](guide.md).";
        assert_eq!(select(md, "See @alice, #123 and the docs."), md);
        let md = "See www.example.org and [example.org](http://example.org).";
        assert_eq!(select(md, "See www.example.org and example.org."), md);
    }

    #[test]
    fn formulas_and_code_with_backticks_copy_as_markdown() {
        let md = "Pay $O(n)$ for ``a`b``.";
        assert_eq!(select(md, "Pay  for a`b."), md);
        assert_eq!(select(md, "for a`b"), "for ``a`b``");
        assert_eq!(select(md, "`b"), "`` `b ``");
    }
}
