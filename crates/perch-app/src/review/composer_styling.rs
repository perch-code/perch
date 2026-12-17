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
            if spans.is_empty() {
                return;
            }
            let palette = theme::current_palette();
            let accent = theme::accent();
            let fg_subtle = theme::fg_subtle();
            let weight_strong = theme::weight_strong();
            let code_families = theme::code_font_families();
            for span in spans {
                if span.start >= span.end {
                    continue;
                }
                let mut a = default.clone();
                match capture_name(span.capture_usize()) {
                    "text.strong" | "text.title" => a = a.weight(weight_strong),
                    "text.emphasis" => a = a.font_style(FontStyle::Italic),
                    "text.literal" => {
                        a = a
                            .family(code_families)
                            .color(theme::syntax_color_for(palette, span.capture_usize()))
                    }
                    "text.uri" | "text.reference" => a = a.color(accent),
                    "punctuation.special" | "punctuation.delimiter" => a = a.color(fg_subtle),
                    _ => continue,
                }
                attrs.add_span(span.range(), a);
            }
        });
    }
}
