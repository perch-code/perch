//! Markdown styling for the composer while it is being typed into.
//!
//! The editor asks for a line's attributes on every layout, so the whole
//! text is re-highlighted whenever it changes and cached until it does,
//! keyed on the document's revision, which every edit bumps. A question
//! is a few lines; tree-sitter does it in microseconds.

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use floem::reactive::SignalGet;
use floem::text::{Attrs, AttrsList, FamilyOwned, FontStyle};
use floem::views::editor::id::EditorId;
use floem::views::editor::text::{Document, Styling};
use floem::views::editor::EditorStyle;
use perch_syntax::{capture_name, highlight_markdown, LineSpans};

use crate::theme;

pub struct ComposerStyling {
    doc: Rc<dyn Document>,
    /// The spans, and the revision of the document they were made from.
    cache: RefCell<(Option<u64>, LineSpans)>,
    id: u64,
}

impl ComposerStyling {
    pub fn new(doc: Rc<dyn Document>, id: u64) -> Self {
        Self {
            doc,
            cache: RefCell::new((None, LineSpans::default())),
            id,
        }
    }

    fn spans_for(&self, line: usize, f: impl FnOnce(&[perch_syntax::Span])) {
        let rev = self.doc.cache_rev().get_untracked();
        let mut cache = self.cache.borrow_mut();
        if cache.0 != Some(rev) {
            let text = self.doc.text().to_string();
            let spans = highlight_markdown(&text);
            *cache = (Some(rev), LineSpans::new(&text, &spans));
        }
        f(cache.1.line(line));
    }
}

impl Styling for ComposerStyling {
    fn id(&self) -> u64 {
        theme::styling_id(self.id)
    }

    fn font_size(&self, _edid: EditorId, _line: usize) -> usize {
        theme::TEXT_BODY as usize
    }

    fn line_height(&self, _edid: EditorId, _line: usize) -> f32 {
        theme::COMPOSER_LINE_HEIGHT
    }

    fn font_family(&self, _edid: EditorId, _line: usize) -> Cow<'_, [FamilyOwned]> {
        Cow::Borrowed(theme::font_families())
    }

    fn tab_width(&self, _edid: EditorId, _line: usize) -> usize {
        4
    }

    fn apply_attr_styles(
        &self,
        _edid: EditorId,
        _style: &EditorStyle,
        line: usize,
        default: Attrs,
        attrs: &mut AttrsList,
    ) {
        self.spans_for(line, |spans| {
            apply_spans(spans, &default, attrs);
        });
    }
}

fn is_styled_capture(capture: usize) -> bool {
    matches!(
        capture_name(capture),
        "text.strong"
            | "text.title"
            | "text.emphasis"
            | "text.literal"
            | "text.uri"
            | "text.reference"
            | "punctuation.special"
            | "punctuation.delimiter"
    )
}

fn apply_spans<'a>(spans: &[perch_syntax::Span], default: &Attrs<'a>, attrs: &mut AttrsList) {
    if spans.is_empty() {
        return;
    }
    let palette = theme::current_palette();
    let accent = theme::accent();
    let fg_subtle = theme::fg_subtle();
    let weight_strong = theme::weight_strong();
    let code_families = theme::code_font_families();

    let layer = |a: &mut Attrs<'a>, span: perch_syntax::Span| -> bool {
        match capture_name(span.capture_usize()) {
            "text.strong" | "text.title" => *a = a.clone().weight(weight_strong),
            "text.emphasis" => *a = a.clone().font_style(FontStyle::Italic),
            "text.literal" => {
                *a = a
                    .clone()
                    .family(code_families)
                    .color(theme::syntax_color_for(palette, span.capture_usize()));
            }
            "text.uri" | "text.reference" => *a = a.clone().color(accent),
            // Markdown syntax delimiters (`###`, `---`, `` ` ``, `*`, `[`, `]`)
            // stay quiet regular-weight markers even inside headings or bold.
            "punctuation.special" | "punctuation.delimiter" => {
                *a = default.clone().color(fg_subtle);
            }
            _ => return false,
        }
        true
    };

    // Fast path: when spans are strictly ordered and non-overlapping (the
    // common case), add them directly without splitting.
    let disjoint =
        spans.iter().all(|s| s.start < s.end) && spans.windows(2).all(|w| w[0].end <= w[1].start);
    if disjoint {
        for &span in spans {
            let mut a = default.clone();
            if layer(&mut a, span) {
                attrs.add_span(span.range(), a);
            }
        }
        return;
    }

    // Floem's `AttrsList::add_span` drops any previously added span that
    // overlaps the new range. Partition the line at every styled span boundary
    // and layer every covering span (outermost first) onto each disjoint piece.
    let mut cuts: Vec<usize> = Vec::with_capacity(spans.len() * 2);
    for span in spans {
        if span.start < span.end && is_styled_capture(span.capture_usize()) {
            cuts.push(span.start_usize());
            cuts.push(span.end_usize());
        }
    }
    cuts.sort_unstable();
    cuts.dedup();

    for pair in cuts.windows(2) {
        let (lo, hi) = (pair[0], pair[1]);
        let mut a = default.clone();
        let mut styled = false;
        for &span in spans {
            if span.start_usize() <= lo && hi <= span.end_usize() && layer(&mut a, span) {
                styled = true;
            }
        }
        if styled {
            attrs.add_span(lo..hi, a);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styled_line(source: &str, line: usize) -> AttrsList {
        let spans = highlight_markdown(source);
        let by_line = LineSpans::new(source, &spans);
        let default = Attrs::new().family(theme::font_families());
        let mut attrs = AttrsList::new(default.clone());
        apply_spans(by_line.line(line), &default, &mut attrs);
        attrs
    }

    #[test]
    fn heading_with_inline_code_keeps_heading_bold_around_and_inside_code() {
        let line = "### Why a `RetentionIterator` fix alone is not enough";
        let src = format!("Some brainstorming from Neon\n---\n{line}\n");
        let attrs = styled_line(&src, 2);

        let hash = attrs.get_span(0);
        assert_eq!(hash.get_color(), Some(theme::fg_subtle()));
        assert_eq!(hash.get_weight(), None);

        let before = line.find("Why").unwrap();
        assert_eq!(
            attrs.get_span(before).get_weight(),
            Some(theme::weight_strong())
        );

        let open_tick = line.find('`').unwrap();
        assert_eq!(
            attrs.get_span(open_tick).get_color(),
            Some(theme::fg_subtle())
        );
        assert_eq!(attrs.get_span(open_tick).get_weight(), None);

        let code = line.find("RetentionIterator").unwrap();
        let code_attrs = attrs.get_span(code);
        assert_eq!(code_attrs.get_weight(), Some(theme::weight_strong()));
        assert_eq!(code_attrs.get_family(), Some(theme::code_font_families()));

        let close_tick = line.rfind('`').unwrap();
        assert_eq!(
            attrs.get_span(close_tick).get_color(),
            Some(theme::fg_subtle())
        );
        assert_eq!(attrs.get_span(close_tick).get_weight(), None);

        let after = line.find("fix alone").unwrap();
        assert_eq!(
            attrs.get_span(after).get_weight(),
            Some(theme::weight_strong())
        );
    }

    #[test]
    fn heading_starting_with_inline_code_keeps_delimiter_subtle_and_code_bold() {
        let line = "### `RetentionIterator` alone";
        let src = format!("{line}\n");
        let attrs = styled_line(&src, 0);

        let open_tick = line.find('`').unwrap();
        assert_eq!(
            attrs.get_span(open_tick).get_color(),
            Some(theme::fg_subtle())
        );
        assert_eq!(attrs.get_span(open_tick).get_weight(), None);

        let code = line.find("RetentionIterator").unwrap();
        let code_attrs = attrs.get_span(code);
        assert_eq!(code_attrs.get_weight(), Some(theme::weight_strong()));
        assert_eq!(code_attrs.get_family(), Some(theme::code_font_families()));

        let after = line.find("alone").unwrap();
        assert_eq!(
            attrs.get_span(after).get_weight(),
            Some(theme::weight_strong())
        );
    }

    #[test]
    fn heading_with_emphasis_and_link_composes_styles() {
        let line = "### Why *em* and [docs](https://example.com) matter";
        let src = format!("{line}\n");
        let attrs = styled_line(&src, 0);

        let em = attrs.get_span(line.find("em").unwrap());
        assert_eq!(em.get_weight(), Some(theme::weight_strong()));
        assert_eq!(em.get_font_style(), Some(FontStyle::Italic));

        let star = attrs.get_span(line.find('*').unwrap());
        assert_eq!(star.get_color(), Some(theme::fg_subtle()));
        assert_eq!(star.get_weight(), None);
        assert_eq!(star.get_font_style(), None);

        let docs = attrs.get_span(line.find("docs").unwrap());
        assert_eq!(docs.get_weight(), Some(theme::weight_strong()));
        assert_eq!(docs.get_color(), Some(theme::accent()));

        let url = attrs.get_span(line.find("https://").unwrap());
        assert_eq!(url.get_weight(), Some(theme::weight_strong()));
        assert_eq!(url.get_color(), Some(theme::accent()));

        let tail = attrs.get_span(line.find("matter").unwrap());
        assert_eq!(tail.get_weight(), Some(theme::weight_strong()));
    }

    #[test]
    fn nested_inline_bold_italic_and_code_compose_styles() {
        let line = "plain **bold *em* and `code` bold** and ***both***";
        let src = format!("{line}\n");
        let attrs = styled_line(&src, 0);

        let em = attrs.get_span(line.find("em").unwrap());
        assert_eq!(em.get_weight(), Some(theme::weight_strong()));
        assert_eq!(em.get_font_style(), Some(FontStyle::Italic));

        let code = attrs.get_span(line.find("code").unwrap());
        assert_eq!(code.get_weight(), Some(theme::weight_strong()));
        assert_eq!(code.get_family(), Some(theme::code_font_families()));

        let both = attrs.get_span(line.find("both").unwrap());
        assert_eq!(both.get_weight(), Some(theme::weight_strong()));
        assert_eq!(both.get_font_style(), Some(FontStyle::Italic));
    }

    #[test]
    fn setext_heading_with_inline_code_keeps_bold_around_code() {
        let line = "Some `code` heading";
        let src = format!("{line}\n---\n");
        let attrs = styled_line(&src, 0);

        assert_eq!(attrs.get_span(0).get_weight(), Some(theme::weight_strong()));
        let code = attrs.get_span(line.find("code").unwrap());
        assert_eq!(code.get_weight(), Some(theme::weight_strong()));
        assert_eq!(code.get_family(), Some(theme::code_font_families()));
        assert_eq!(
            attrs.get_span(line.find("heading").unwrap()).get_weight(),
            Some(theme::weight_strong())
        );
    }
}
