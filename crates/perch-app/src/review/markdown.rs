//! Renders review Markdown with inline styles, nested task lists, quotes,
//! alerts, tables, fenced code and footnotes. Issue, change-request, commit
//! and user references link through the repository’s configured forge.
//! GitLab supports merge-request references such as `group/project!12`,
//! and GitHub supports team references such as `@org/team`.
//!
//! pulldown-cmark does the parsing, with the extensions GitHub turns on.
//! Its events become a tree of blocks, which the column then draws.
//! Inline styles become spans on a rich text view, so bold, italics, code
//! and links show as such and still wrap; a link is followed, a struck
//! span ruled through and the words dragged over and copied by
//! [`linked_text`], since the text stack has none of those of its own.
//! The blocks of one body are a [`passage`], so a drag runs on from one
//! into the next, and a fenced block is linked text too, to be part of it.
//!
//! Drawn for a review, with [`render_linked`], the code in it is linked
//! too: a code span, a word of a fenced block or a link's destination
//! that names a file, a line or a symbol of the worktree goes there in
//! Files. [`code_refs`] finds what is named and looks it up; a fenced
//! block that names something is drawn as linked text rather than a
//! label, in the same font, to carry the links.
//!
//! A SHA links to a commit known to the review. Clicking it opens the
//! commit’s changes in Files when the checkout contains the commit, or
//! opens the commit page on the repository’s forge.
//!
//! A `<details>` block folds as GitHub folds one: its summary with a
//! chevron, shut until clicked.
//!
//! A picture, written `![alt](https://…)` or as the `<img>` GitHub's
//! editor pastes a screenshot as, loads when the reader clicks or has
//! already approved its site. Once loaded, it is drawn on a line of its own, as wide
//! as it is or as the column, whichever is narrower (see
//! [`crate::review::images`]). Until it has come, and if it cannot, it is
//! its alt text. Either opens the enclosing link, or the image itself.
//!
//! Math is typeset, as GitHub's MathJax sets it (see
//! [`crate::review::math`]): `$…$` in the line, as the TeX would have it
//! there, and `$$…$$` or a fence named `math` on a line of its own,
//! centred. GitHub's `` $`…`$ `` is the same as `$…$`. A formula that
//! cannot be set is its TeX, as code.
//!
//! A fence named `mermaid` is drawn as its diagram (see
//! [`crate::review::diagram`]); one that cannot be laid out is its code.
//!
//! What GitHub does that this does not: a picture in a table cell or a
//! heading, or at an address relative to the repository, is shown by its
//! alt text or file name, other raw HTML by its text, code in a fence is
//! not coloured, and a cell's wrapped lines all start at the left.

mod copy;
mod links;
pub(super) use links::Links;
use perch_forge::WebUrlTarget;

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::rc::Rc;

use floem::context::LayoutChanged;
use floem::peniko::Color;
use floem::prelude::*;
use floem::reactive::Memo;
use floem::taffy::prelude::auto;
use floem::taffy::GridTemplateComponent;
use floem::text::{Attrs, AttrsList, FontStyle, FontWeight, InlineBox, LineHeightValue};
use floem::views::{Container, Decorators, Empty, Label, Stack};
use floem::AnyView;
use pulldown_cmark::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, OffsetIter, Options, Parser,
    Tag, TagEnd,
};

use crate::icons::SidebarIcon;
use crate::review::code_refs::{self, linked_run, Plan, Refs};
use crate::review::emoji::emojify;
use crate::review::images;
use crate::review::linked_text::{
    citation_box_id, follow_target, linked_line, linked_text, linked_text_citing, passage,
    Citation, Inline, Strike, Target,
};
use crate::review::math::{self, Formula};
use crate::review::model::ReviewState;
use crate::review::suggestion::{Original, OriginalAt, SuggestionRange};
use crate::theme;
use crate::ui::settings::Page;
use crate::ui::widgets::{action_button, clickable, follow_link, on_press, sidebar_glyph};

/// The extensions GitHub renders. Not `Options::all()`: smart punctuation,
/// wikilinks, definition lists, heading attributes and metadata blocks
/// would each rewrite text GitHub leaves alone.
const OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS)
    .union(Options::ENABLE_FOOTNOTES)
    .union(Options::ENABLE_GFM)
    .union(Options::ENABLE_MATH);

/// Comments and descriptions follow the forge's line breaks. Agents often
/// wrap the Markdown source to a column limit, including long link targets.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BodyKind {
    Comment,
    Document,
    Agent,
}

/// A run of text with the styles that apply to it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Span {
    pub text: String,
    /// A soft break in agent prose. Keep the newline for recognising
    /// final lines of references, then draw it as a space.
    pub soft_break: bool,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    /// The destination, when the run is a link.
    pub link: Option<String>,
    /// A bare address, issue, mention or SHA that needs no link markup.
    pub inferred: bool,
    pub strike: bool,
    /// A footnote's mark: its number, raised.
    pub footnote: bool,
    /// A citation's mark: its number in a pill, matching a numbered row
    /// in [`Block::References`]. Its `link` holds the destination.
    pub citation: Option<usize>,
    /// The picture the run names, when it is one: its text is the alt,
    /// shown where the picture cannot be.
    pub image: Option<Box<Image>>,
    /// The formula the run is, typeset, when it is one: its text is the
    /// TeX, which takes no room in the line, where the formula does.
    pub math: Option<Rc<Formula>>,
}

/// A picture to draw.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub src: String,
    /// Its alt text, or its file name when it has none.
    pub alt: String,
    /// The link it sits in, where a click on it goes; with none, a click
    /// opens the picture itself.
    pub link: Option<String>,
    /// The size its tag asks for, in points.
    pub width: Option<f64>,
    pub height: Option<f64>,
}

impl Image {
    fn target(&self) -> &str {
        self.link.as_deref().unwrap_or(&self.src)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Paragraph(Vec<Span>),
    /// A picture, on a line of its own.
    Image(Image),
    /// A formula, on a line of its own, centred.
    Math(Rc<Formula>),
    Heading {
        level: u8,
        spans: Vec<Span>,
    },
    /// A quote, or one of GitHub's alerts when `alert` is set.
    Quote {
        alert: Option<Alert>,
        blocks: Vec<Block>,
    },
    /// A list, numbered from `start` or bulleted. Tight when no item has
    /// a paragraph of its own, which is how a list of short lines reads.
    List {
        start: Option<u64>,
        tight: bool,
        items: Vec<Item>,
    },
    /// Fenced or indented code, with the fence's language if it named one.
    /// A `suggestion` fence keeps its text as written, trailing blank
    /// lines, spaces and the newline that ends the fence all, since the
    /// lines it suggests are exactly those.
    Code {
        lang: Option<String>,
        text: String,
    },
    /// A review comment's suggested change: a fence named `suggestion`,
    /// with the lines it replaces where they are known. Only
    /// [`render_suggesting`] makes one, from a fence under a line.
    /// `lines` are the ones it puts in, none when it takes them out.
    Suggestion {
        lines: Vec<String>,
        original: Option<Original>,
    },
    Table {
        align: Vec<Align>,
        head: Vec<Vec<Span>>,
        rows: Vec<Vec<Vec<Span>>>,
    },
    Rule,
    /// A `<details>` block: its summary, and what it folds away until
    /// opened.
    Details {
        summary: Vec<Span>,
        blocks: Vec<Block>,
    },
    /// The footnotes, in the order they were first referenced, drawn after
    /// everything else as GitHub draws them.
    Footnotes(Vec<Vec<Block>>),
    /// Reference links gathered under a hairline: link-only footnotes
    /// (numbered, paired with inline citation pills) and uncited trailing
    /// links (unnumbered).
    References(Vec<Reference>),
}

/// One reference row drawn under the prose: a cited footnote whose
/// definition was a single link, or an uncited trailing link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    /// The citation number, when referenced inline by a pill.
    pub number: Option<usize>,
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// A task list item's box, when it has one.
    pub checked: Option<bool>,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alert {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// Parse markdown into the blocks the column draws.
pub fn parse(text: &str) -> Vec<Block> {
    parse_in(text, None)
}

/// Parse markdown written in `repo`, `owner/name`, so that a bare `#12`
/// links to that repository's issue or pull request. With no repository,
/// or a local one, only `owner/repo#12` is linked.
pub fn parse_in(text: &str, repo: Option<&str>) -> Vec<Block> {
    parse_naming(text, repo, &[])
}

/// [`parse_in`], with a bare SHA linked to the commit of `repo`'s it
/// names among `commits`, written in full.
pub(crate) fn parse_naming(text: &str, repo: Option<&str>, commits: &[String]) -> Vec<Block> {
    parse_sourced(text, repo, commits)
        .into_iter()
        .map(|(block, _)| block)
        .collect()
}

/// [`parse_naming`], with where in `text` each block at the top was
/// written: the byte ranges it was built from. The footnotes are built
/// from their definitions, wherever those were, so theirs are several.
pub fn parse_sourced(
    text: &str,
    repo: Option<&str>,
    commits: &[String],
) -> Vec<(Block, Vec<Range<usize>>)> {
    parse_sourced_with(
        text,
        &Links::new(repo.and_then(|r| r.parse().ok()), None),
        commits,
    )
}

pub(super) fn parse_sourced_with(
    text: &str,
    links: &Links,
    commits: &[String],
) -> Vec<(Block, Vec<Range<usize>>)> {
    parse_sourced_as(text, links, commits, BodyKind::Comment)
}

fn parse_sourced_as(
    text: &str,
    links: &Links,
    commits: &[String],
    kind: BodyKind,
) -> Vec<(Block, Vec<Range<usize>>)> {
    let mut builder = Builder {
        links,
        commits,
        reflow: kind == BodyKind::Agent,
        events: Events::new(text),
        numbers: Vec::new(),
        definitions: HashMap::new(),
        task: None,
        loose: false,
        text: String::new(),
        pending: VecDeque::new(),
        sources: Vec::new(),
        from: 0,
        pending_from: 0,
        note_sources: HashMap::new(),
    };
    let blocks = builder.blocks(Closer::Document);
    let mut sourced: Vec<(Block, Vec<Range<usize>>)> = blocks
        .into_iter()
        .zip(std::mem::take(&mut builder.sources))
        .map(|(block, range)| (block, vec![range]))
        .collect();
    // GitHub numbers footnotes by first reference and drops a definition
    // nothing refers to. A reference with no definition never reaches
    // here: the parser leaves it as text. A footnote whose definition is
    // a single link becomes a numbered citation and reference row; any
    // other stays an ordinary footnote.
    let mut cited = Vec::new();
    let mut ref_ranges = Vec::new();
    let mut notes = Vec::new();
    let mut note_ranges = Vec::new();
    let mut remap: HashMap<usize, FootnoteKind> = HashMap::new();
    for (idx, label) in builder.numbers.iter().enumerate() {
        let raw_num = idx + 1;
        let Some(def_blocks) = builder.definitions.remove(label) else {
            continue;
        };
        if let Some((title, url)) = single_reference(&def_blocks) {
            let num = cited.len() + 1;
            remap.insert(raw_num, FootnoteKind::Citation(num, url.clone()));
            cited.push(Reference {
                number: Some(num),
                title,
                url,
            });
            ref_ranges.extend(builder.note_sources.remove(label));
        } else {
            let num = notes.len() + 1;
            remap.insert(raw_num, FootnoteKind::Note(num));
            notes.push(def_blocks);
            note_ranges.extend(builder.note_sources.remove(label));
        }
    }
    if !cited.is_empty() {
        for (block, _) in &mut sourced {
            rewrite_footnotes(block, &remap);
        }
        for note in &mut notes {
            for block in note {
                rewrite_footnotes(block, &remap);
            }
        }
    }
    let (trailing, trailing_ranges) = lift_trailing_references(&mut sourced, links);
    for (title, url) in trailing {
        if !cited.iter().any(|r| r.url == url) {
            cited.push(Reference {
                number: None,
                title,
                url,
            });
        }
    }
    ref_ranges.extend(trailing_ranges);
    if !notes.is_empty() {
        sourced.push((Block::Footnotes(notes), note_ranges));
    }
    if !cited.is_empty() {
        sourced.push((Block::References(cited), ref_ranges));
    }
    sourced
}

/// The parser's events, one looked ahead at as [`std::iter::Peekable`]
/// would, keeping how far into the text those taken reach.
struct Events<'a> {
    inner: OffsetIter<'a>,
    peeked: Option<Option<(Event<'a>, Range<usize>)>>,
    /// The end of the furthest-reaching event taken.
    reach: usize,
}

impl<'a> Events<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            inner: Parser::new_ext(text, OPTIONS).into_offset_iter(),
            peeked: None,
            reach: 0,
        }
    }

    fn look(&mut self) -> Option<&(Event<'a>, Range<usize>)> {
        let inner = &mut self.inner;
        self.peeked.get_or_insert_with(|| inner.next()).as_ref()
    }

    fn peek(&mut self) -> Option<&Event<'a>> {
        self.look().map(|(event, _)| event)
    }

    /// Where the next event starts, or the reach when there is none.
    fn next_start(&mut self) -> usize {
        let reach = self.reach;
        self.look().map_or(reach, |(_, range)| range.start)
    }
}

impl<'a> Iterator for Events<'a> {
    type Item = Event<'a>;

    fn next(&mut self) -> Option<Event<'a>> {
        let (event, range) = match self.peeked.take() {
            Some(taken) => taken,
            None => self.inner.next(),
        }?;
        self.reach = self.reach.max(range.end);
        Some(event)
    }
}

struct Builder<'a> {
    events: Events<'a>,
    reflow: bool,
    /// The repository a bare `#12` is an issue of.
    links: &'a Links,
    /// The commits a bare SHA may name, in full.
    commits: &'a [String],
    /// Footnote labels in the order they were first referenced; a label's
    /// number is its index plus one.
    numbers: Vec<String>,
    definitions: HashMap<String, Vec<Block>>,
    /// A task marker seen inside the item being built, taken when the
    /// item closes. It sits at the head of the item's text, whether or
    /// not that text is wrapped in a paragraph.
    task: Option<bool>,
    /// Whether the list being built has seen a paragraph of its own.
    loose: bool,
    /// Text read since the last inline event, run together: the parser
    /// splits text at every `_` and `*` that opened nothing, and a bare
    /// address has to be seen whole to be linked.
    text: String,
    /// What an HTML block read ahead held and has not been built yet: a
    /// `<details>` opens a run of blocks that the rest of its HTML block,
    /// or a later one, closes.
    pending: VecDeque<Piece>,
    /// Where each block at the top so far was written, in the text.
    sources: Vec<Range<usize>>,
    /// Where the block at the top being built began.
    from: usize,
    /// Where the HTML block that left `pending` began.
    pending_from: usize,
    /// Where each footnote was defined, by label.
    note_sources: HashMap<String, Range<usize>>,
}

/// A piece of an HTML block, cut where a `<details>` opens or closes.
#[derive(Debug, PartialEq)]
enum Piece {
    /// The text of the HTML between.
    Html(String),
    Open,
    Summary(Vec<Span>),
    Close,
    Image(Image),
}

/// What ends a run of blocks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Closer {
    Document,
    Quote,
    Item,
    Footnote,
    Details,
}

/// What ends a run of inlines. `Bare` is text sitting directly in a
/// container, as a tight list item's is: it ends at the next block.
#[derive(Clone, Copy, PartialEq, Eq)]
enum InlineCloser {
    Paragraph,
    Heading,
    Cell,
    Image,
    Bare,
}

impl Closer {
    fn closes(self, event: &Event) -> bool {
        matches!(
            (self, event),
            (Closer::Quote, Event::End(TagEnd::BlockQuote(_)))
                | (Closer::Item, Event::End(TagEnd::Item))
                | (Closer::Footnote, Event::End(TagEnd::FootnoteDefinition))
        )
    }
}

impl InlineCloser {
    fn closes(self, event: &Event) -> bool {
        match self {
            InlineCloser::Paragraph => matches!(event, Event::End(TagEnd::Paragraph)),
            InlineCloser::Heading => matches!(event, Event::End(TagEnd::Heading(_))),
            InlineCloser::Cell => matches!(event, Event::End(TagEnd::TableCell)),
            InlineCloser::Image => matches!(event, Event::End(TagEnd::Image)),
            InlineCloser::Bare => !is_inline(event),
        }
    }
}

/// An event that belongs inside a paragraph.
fn is_inline(event: &Event) -> bool {
    match event {
        Event::Text(_)
        | Event::Code(_)
        | Event::InlineHtml(_)
        | Event::InlineMath(_)
        | Event::DisplayMath(_)
        | Event::FootnoteReference(_)
        | Event::SoftBreak
        | Event::HardBreak
        | Event::TaskListMarker(_) => true,
        Event::Start(tag) => matches!(
            tag,
            Tag::Emphasis
                | Tag::Strong
                | Tag::Strikethrough
                | Tag::Superscript
                | Tag::Subscript
                | Tag::Link { .. }
                | Tag::Image { .. }
        ),
        Event::End(tag) => matches!(
            tag,
            TagEnd::Emphasis
                | TagEnd::Strong
                | TagEnd::Strikethrough
                | TagEnd::Superscript
                | TagEnd::Subscript
                | TagEnd::Link
                | TagEnd::Image
        ),
        Event::Html(_) | Event::Rule => false,
    }
}

/// The styles in force while inlines are read. Counts rather than flags,
/// so `**a **b** c**` closes bold once for the inner and once for the
/// outer, and the links open, innermost last.
#[derive(Default)]
struct Marks {
    bold: u32,
    italic: u32,
    strike: u32,
    links: Vec<String>,
}

impl Marks {
    fn span(&self) -> Span {
        Span {
            bold: self.bold > 0,
            italic: self.italic > 0,
            strike: self.strike > 0,
            link: self.links.last().cloned(),
            ..Span::default()
        }
    }
}

fn push_text(spans: &mut Vec<Span>, style: &Span, text: &str) {
    if text.is_empty() {
        return;
    }
    match spans.last_mut() {
        // Two footnote numbers side by side stay two, not "12". Keep
        // soft breaks separate so only the newline becomes a space.
        Some(last)
            if !last.soft_break
                && !style.soft_break
                && !style.footnote
                && style.citation.is_none()
                && last.citation.is_none()
                && style.image.is_none()
                && last.image.is_none()
                && style.math.is_none()
                && last.math.is_none()
                && last.bold == style.bold
                && last.italic == style.italic
                && last.code == style.code
                && last.link == style.link
                && last.inferred == style.inferred
                && last.strike == style.strike
                && last.footnote == style.footnote =>
        {
            last.text.push_str(text);
        }
        _ => spans.push(Span {
            text: text.to_string(),
            ..style.clone()
        }),
    }
}

impl<'a> Builder<'a> {
    fn blocks(&mut self, closer: Closer) -> Vec<Block> {
        let mut out = Vec::new();
        let top = closer == Closer::Document;
        loop {
            // The blocks the last turn made were written from where it
            // began to as far as it read.
            if top {
                self.settle(out.len());
            }
            if let Some(piece) = self.pending.pop_front() {
                if top {
                    self.from = self.pending_from;
                }
                match piece {
                    Piece::Html(text) => out.push(Block::Paragraph(vec![Span {
                        text,
                        ..Span::default()
                    }])),
                    Piece::Open => out.push(self.details()),
                    Piece::Summary(spans) => out.push(Block::Paragraph(spans)),
                    Piece::Image(image) => out.push(Block::Image(image)),
                    Piece::Close if closer == Closer::Details => break,
                    // A close with nothing open, or one inside a list or
                    // quote in the details: dropped.
                    Piece::Close => {}
                }
                continue;
            }
            if top {
                self.from = self.events.next_start();
            }
            let Some(event) = self.events.peek() else {
                break;
            };
            if closer.closes(event) {
                self.events.next();
                break;
            }
            // Details left open inside a list item, a quote or a footnote
            // end with it, as the browser ends them.
            if closer == Closer::Details
                && matches!(
                    event,
                    Event::End(TagEnd::Item | TagEnd::BlockQuote(_) | TagEnd::FootnoteDefinition)
                )
            {
                break;
            }
            let Some(event) = self.events.next() else {
                break;
            };
            // Text sitting directly in the container, as a tight list
            // item's does, styled or not.
            if is_inline(&event) {
                let spans = self.inlines_from(event);
                out.extend(paragraphs(spans));
                continue;
            }
            match event {
                Event::Start(Tag::Paragraph) => {
                    // A paragraph of the item's own makes its list loose;
                    // one inside a quote in the item does not.
                    if closer == Closer::Item {
                        self.loose = true;
                    }
                    let spans = self.inlines(InlineCloser::Paragraph);
                    out.extend(paragraphs(spans));
                }
                Event::Start(Tag::Heading { level, .. }) => {
                    let spans = self.inlines(InlineCloser::Heading);
                    out.push(Block::Heading {
                        level: heading_level(level),
                        spans,
                    });
                }
                Event::Start(Tag::BlockQuote(kind)) => {
                    let blocks = self.blocks(Closer::Quote);
                    out.push(Block::Quote {
                        alert: kind.map(Alert::from),
                        blocks,
                    });
                }
                Event::Start(Tag::List(start)) => out.push(self.list(start)),
                Event::Start(Tag::CodeBlock(kind)) => out.push(self.code(kind)),
                Event::Start(Tag::Table(aligns)) => out.push(self.table(aligns)),
                Event::Start(Tag::FootnoteDefinition(label)) => {
                    let blocks = self.blocks(Closer::Footnote);
                    if top {
                        let range = self.from..self.events.reach;
                        self.note_sources.insert(label.to_string(), range);
                    }
                    self.definitions.insert(label.to_string(), blocks);
                }
                Event::Start(Tag::HtmlBlock) => {
                    if top {
                        self.pending_from = self.from;
                    }
                    let pieces = html_pieces(&self.html_block());
                    self.pending.extend(pieces);
                }
                Event::Start(Tag::MetadataBlock(_)) => self.skip_until(TagEnd::MetadataBlock(
                    pulldown_cmark::MetadataBlockKind::YamlStyle,
                )),
                Event::Rule => out.push(Block::Rule),
                // A container closing that is not ours, an item or row
                // outside its list or table, or an inline already taken
                // above: nothing to draw.
                _ => {}
            }
        }
        if top {
            self.settle(out.len());
        }
        out
    }

    /// Give each block at the top made since the last call its source:
    /// from where the turn that made it began to as far as it read.
    fn settle(&mut self, made: usize) {
        while self.sources.len() < made {
            self.sources.push(self.from..self.events.reach);
        }
    }

    fn inlines(&mut self, closer: InlineCloser) -> Vec<Span> {
        let mut spans = Vec::new();
        let mut style = Marks::default();
        self.read_inlines(&mut spans, &mut style, closer);
        spans
    }

    /// Inlines starting from an event already taken, running to the next
    /// block.
    fn inlines_from(&mut self, first: Event<'a>) -> Vec<Span> {
        let mut spans = Vec::new();
        let mut style = Marks::default();
        self.take(first, &mut spans, &mut style);
        self.read_inlines(&mut spans, &mut style, InlineCloser::Bare);
        spans
    }

    fn read_inlines(&mut self, spans: &mut Vec<Span>, style: &mut Marks, closer: InlineCloser) {
        while let Some(event) = self.events.peek() {
            if closer.closes(event) {
                if closer != InlineCloser::Bare {
                    self.events.next();
                }
                break;
            }
            let Some(event) = self.events.next() else {
                break;
            };
            self.take(event, spans, style);
        }
        self.flush_text(spans, style);
    }

    /// Text gathers until something else comes; everything else is
    /// handled as it comes.
    fn take(&mut self, event: Event<'a>, spans: &mut Vec<Span>, style: &mut Marks) {
        if let Event::Text(t) = event {
            self.text.push_str(&t);
            return;
        }
        self.flush_text(spans, style);
        self.inline(event, spans, style);
    }

    /// The gathered text, with any bare address, issue reference,
    /// mention or commit in it linked, as GitHub links one and the parser
    /// does not. Inside a link they are the link's own text. A
    /// `:shortcode:` outside an address is its emoji.
    fn flush_text(&mut self, spans: &mut Vec<Span>, style: &Marks) {
        if self.text.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.text);
        if let Some(link) = style.links.last() {
            // `<address>`, or a link written out as its own address,
            // shortens as a bare one does.
            let short = (text == *link).then(|| self.links.address(&text)).flatten();
            let text = match short {
                Some(short) => short,
                None => emojify(&text).into_owned(),
            };
            push_text(spans, &style.span(), &text);
            return;
        }
        for (run, address) in autolink_for(&text, self.links) {
            if !address {
                let run = emojify(run);
                for (piece, link) in issue_refs_for(&run, self.links) {
                    let Some(repo) = self.links.repo.as_ref().filter(|_| link.is_none()) else {
                        push_text(
                            spans,
                            &Span {
                                inferred: link.is_some(),
                                link,
                                ..style.span()
                            },
                            piece,
                        );
                        continue;
                    };
                    for (piece, link) in mentions_for(piece, self.links) {
                        if link.is_some() {
                            push_text(
                                spans,
                                &Span {
                                    inferred: true,
                                    link,
                                    ..style.span()
                                },
                                piece,
                            );
                            continue;
                        }
                        // A commit is drawn as GitHub draws one: its
                        // SHA cut to seven, in the code font.
                        for (piece, sha) in commit_refs(piece, self.commits) {
                            let s = match sha {
                                Some(sha) => Span {
                                    inferred: true,
                                    code: true,
                                    link: self.links.target(WebUrlTarget::Commit {
                                        repo: repo.clone(),
                                        sha: sha.to_owned(),
                                    }),
                                    ..style.span()
                                },
                                None => style.span(),
                            };
                            push_text(spans, &s, sha.map_or(piece, |sha| &sha[..SHORT_SHA]));
                        }
                    }
                }
                continue;
            }
            // A `www.` address opens over http, as GitHub opens one.
            let link = match run.strip_prefix("www.") {
                Some(_) => format!("http://{run}"),
                None => run.to_string(),
            };
            let short = self.links.address(run);
            let s = Span {
                link: Some(link),
                inferred: short.is_none(),
                ..style.span()
            };
            push_text(spans, &s, short.as_deref().unwrap_or(run));
        }
    }

    fn inline(&mut self, event: Event<'a>, spans: &mut Vec<Span>, style: &mut Marks) {
        match event {
            Event::Text(t) => push_text(spans, &style.span(), &t),
            Event::Code(t) => {
                let s = Span {
                    code: true,
                    ..style.span()
                };
                push_text(spans, &s, &t);
            }
            Event::InlineMath(t) => push_math(spans, style, &t, false),
            Event::DisplayMath(t) => push_math(spans, style, &t, true),
            Event::Start(Tag::Strong) => style.bold += 1,
            Event::End(TagEnd::Strong) => style.bold = style.bold.saturating_sub(1),
            Event::Start(Tag::Emphasis) => style.italic += 1,
            Event::End(TagEnd::Emphasis) => style.italic = style.italic.saturating_sub(1),
            Event::Start(Tag::Strikethrough) => style.strike += 1,
            Event::End(TagEnd::Strikethrough) => style.strike = style.strike.saturating_sub(1),
            Event::Start(Tag::Link { dest_url, .. }) => style.links.push(dest_url.to_string()),
            Event::End(TagEnd::Link) => {
                style.links.pop();
            }
            // An image is a picture to draw, and where it cannot be, its
            // alt text as a link to it; with no alt, the file name, so the
            // reader knows something was there. One at an address
            // relative to the repository is only ever the text.
            Event::Start(Tag::Image { dest_url, .. }) => {
                let link = style.links.last().cloned();
                style.links.push(dest_url.to_string());
                let mut alt = Vec::new();
                self.read_inlines(&mut alt, style, InlineCloser::Image);
                let blank = alt.iter().all(|s| s.text.trim().is_empty());
                if images::fetchable(&dest_url) {
                    let alt = match blank {
                        true => file_name(&dest_url),
                        false => alt
                            .iter()
                            .map(|s| s.text.as_str())
                            .collect::<String>()
                            .trim()
                            .to_string(),
                    };
                    let image = Image {
                        src: dest_url.to_string(),
                        alt,
                        link,
                        width: None,
                        height: None,
                    };
                    push_image(spans, style, image);
                } else if blank {
                    push_text(spans, &style.span(), &file_name(&dest_url));
                } else {
                    for s in alt {
                        push_text(spans, &s, &s.text.clone());
                    }
                }
                style.links.pop();
            }
            Event::End(TagEnd::Image) => {}
            // An agent wraps its Markdown source to a column, so a newline
            // there is a space. One straight after a `<br>` adds nothing
            // to the break already made.
            Event::SoftBreak if self.reflow => {
                let broken = spans
                    .last()
                    .is_some_and(|last| !last.soft_break && last.text.ends_with('\n'));
                if !broken {
                    spans.push(Span {
                        text: "\n".into(),
                        soft_break: true,
                        ..style.span()
                    });
                }
            }
            // A newline in an issue or a comment is a line break on
            // GitHub, not a space: people write "**Steps**\n1. do this"
            // and mean it.
            Event::SoftBreak | Event::HardBreak => push_text(spans, &style.span(), "\n"),
            Event::TaskListMarker(checked) => self.task = Some(checked),
            // Raised as GitHub raises it, in the digits the font has
            // for that: "v2¹", not "v21".
            Event::FootnoteReference(label) => {
                let number = self.number(&label);
                let s = Span {
                    footnote: true,
                    ..style.span()
                };
                push_text(spans, &s, &superscript(number));
            }
            Event::InlineHtml(html) => match inline_html(&html) {
                InlineHtml::Break => push_text(spans, &style.span(), "\n"),
                InlineHtml::Image(mut image) => {
                    image.link = style.links.last().cloned();
                    push_image(spans, style, image);
                }
                // An image, by its alt text or file name, as a markdown
                // image reads, and a link to it.
                InlineHtml::Picture(name, src) => {
                    let s = Span {
                        link: src,
                        ..style.span()
                    };
                    push_text(spans, &s, &name);
                }
                InlineHtml::Nothing => {}
            },
            // Sub- and superscript are not GitHub syntax and are off;
            // block events cannot reach here.
            _ => {}
        }
    }

    fn skip_until(&mut self, end: TagEnd) {
        for event in self.events.by_ref() {
            if matches!(event, Event::End(e) if std::mem::discriminant(&e) == std::mem::discriminant(&end))
            {
                break;
            }
        }
    }

    fn number(&mut self, label: &str) -> usize {
        match self.numbers.iter().position(|l| l == label) {
            Some(i) => i + 1,
            None => {
                self.numbers.push(label.to_string());
                self.numbers.len()
            }
        }
    }

    fn list(&mut self, start: Option<u64>) -> Block {
        let outer = std::mem::replace(&mut self.loose, false);
        // The item this list sits in has read its own marker already;
        // keep it for that item rather than the first item here.
        let task = self.task.take();
        let mut items = Vec::new();
        // Not a `for` over the events: the body reads more of them for
        // each item, which a `for` would hold the borrow against.
        #[allow(clippy::while_let_on_iterator)]
        while let Some(event) = self.events.next() {
            match event {
                Event::Start(Tag::Item) => {
                    let blocks = self.blocks(Closer::Item);
                    let checked = self.task.take();
                    items.push(Item { checked, blocks });
                }
                Event::End(TagEnd::List(_)) => break,
                _ => {}
            }
        }
        let tight = !self.loose;
        self.loose = outer;
        self.task = task;
        Block::List {
            start,
            tight,
            items,
        }
    }

    fn code(&mut self, kind: CodeBlockKind) -> Block {
        let lang = match kind {
            CodeBlockKind::Fenced(info) => info
                .split_whitespace()
                .next()
                .map(str::to_string)
                .filter(|s| !s.is_empty()),
            CodeBlockKind::Indented => None,
        };
        let mut text = String::new();
        for event in self.events.by_ref() {
            match event {
                Event::Text(t) => text.push_str(&t),
                Event::End(TagEnd::CodeBlock) => break,
                _ => {}
            }
        }
        if lang.as_deref().and_then(SuggestionRange::parse).is_some() {
            return Block::Code { lang, text };
        }
        let text = text.trim_end().to_string();
        if lang.as_deref() == Some("math") {
            if let Some(formula) = math::typeset(text.trim(), true) {
                return Block::Math(formula);
            }
        }
        Block::Code { lang, text }
    }

    fn table(&mut self, aligns: Vec<Alignment>) -> Block {
        let align = aligns.into_iter().map(Align::from).collect();
        let mut head = Vec::new();
        let mut rows = Vec::new();
        // As in `list`: each row reads on.
        #[allow(clippy::while_let_on_iterator)]
        while let Some(event) = self.events.next() {
            match event {
                Event::Start(Tag::TableHead) => head = self.row(TagEnd::TableHead),
                Event::Start(Tag::TableRow) => rows.push(self.row(TagEnd::TableRow)),
                Event::End(TagEnd::Table) => break,
                _ => {}
            }
        }
        Block::Table { align, head, rows }
    }

    fn row(&mut self, end: TagEnd) -> Vec<Vec<Span>> {
        let mut cells = Vec::new();
        // As in `list`: each cell reads on.
        #[allow(clippy::while_let_on_iterator)]
        while let Some(event) = self.events.next() {
            match event {
                Event::Start(Tag::TableCell) => cells.push(self.inlines(InlineCloser::Cell)),
                Event::End(e) if e == end => break,
                _ => {}
            }
        }
        cells
    }

    /// The raw HTML of the block just opened.
    fn html_block(&mut self) -> String {
        let mut raw = String::new();
        for event in self.events.by_ref() {
            match event {
                Event::Html(h) => raw.push_str(&h),
                Event::End(TagEnd::HtmlBlock) => break,
                _ => {}
            }
        }
        raw
    }

    /// A `<details>` just opened: its summary, which may be in the next
    /// HTML block when a blank line comes between, and the blocks up to
    /// its close. GitHub calls one with no summary "Details".
    fn details(&mut self) -> Block {
        if self.pending.is_empty()
            && matches!(self.events.peek(), Some(Event::Start(Tag::HtmlBlock)))
        {
            self.events.next();
            let pieces = html_pieces(&self.html_block());
            self.pending.extend(pieces);
        }
        let summary = match self
            .pending
            .pop_front_if(|piece| matches!(piece, Piece::Summary(_)))
        {
            Some(Piece::Summary(spans)) if !spans.is_empty() => spans,
            _ => vec![Span {
                text: "Details".into(),
                ..Span::default()
            }],
        };
        let blocks = self.blocks(Closer::Details);
        Block::Details { summary, blocks }
    }
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

impl From<BlockQuoteKind> for Alert {
    fn from(kind: BlockQuoteKind) -> Self {
        match kind {
            BlockQuoteKind::Note => Alert::Note,
            BlockQuoteKind::Tip => Alert::Tip,
            BlockQuoteKind::Important => Alert::Important,
            BlockQuoteKind::Warning => Alert::Warning,
            BlockQuoteKind::Caution => Alert::Caution,
        }
    }
}

impl From<Alignment> for Align {
    fn from(alignment: Alignment) -> Self {
        match alignment {
            Alignment::None | Alignment::Left => Align::Left,
            Alignment::Center => Align::Center,
            Alignment::Right => Align::Right,
        }
    }
}

/// A picture as a run of linked alt text that a paragraph takes out to draw.
fn push_image(spans: &mut Vec<Span>, style: &Marks, image: Image) {
    let s = Span {
        link: Some(image.target().to_owned()),
        image: Some(Box::new(image.clone())),
        ..style.span()
    };
    push_text(spans, &s, &image.alt);
}

/// A formula, typeset: in the line, or, `display`, as a paragraph takes
/// it out to draw on a line of its own. GitHub's `` $`…`$ `` comes as
/// the code span between the dollars. One that cannot be set is its
/// TeX, as code.
fn push_math(spans: &mut Vec<Span>, style: &Marks, tex: &str, display: bool) {
    let tex = match tex.strip_prefix('`').and_then(|t| t.strip_suffix('`')) {
        Some(inner) if !display => inner,
        _ => tex,
    };
    let tex = tex.trim();
    match math::typeset(tex, display) {
        Some(formula) => spans.push(Span {
            text: tex.to_string(),
            math: Some(formula),
            ..style.span()
        }),
        None => push_text(
            spans,
            &Span {
                code: true,
                ..style.span()
            },
            tex,
        ),
    }
}

/// Whether a run is a formula on a line of its own.
fn is_display(span: &Span) -> bool {
    span.math.as_ref().is_some_and(|formula| formula.display)
}

/// The text a run puts in the line: none for a formula or citation pill,
/// which is a box there.
fn shown(span: &Span) -> &str {
    if span.math.is_some() || span.citation.is_some() {
        ""
    } else if span.soft_break {
        " "
    } else {
        &span.text
    }
}

/// The last part of an address's path: what a picture with no alt text
/// is called.
fn file_name(src: &str) -> String {
    src.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(src)
        .to_string()
}

/// A paragraph with its pictures and display math taken out to be drawn,
/// each on a line of its own: the text before, between and after them is
/// a paragraph of its own, with the white space at its ends left off.
fn paragraphs(spans: Vec<Span>) -> Vec<Block> {
    let mut out = Vec::new();
    let mut text: Vec<Span> = Vec::new();
    let flush = |text: &mut Vec<Span>, out: &mut Vec<Block>| {
        let mut run = std::mem::take(text);
        if let Some(first) = run.first_mut().filter(|span| span.math.is_none()) {
            first.text = first.text.trim_start().to_string();
        }
        if let Some(last) = run.last_mut().filter(|span| span.math.is_none()) {
            last.text = last.text.trim_end().to_string();
        }
        run.retain(|span| !span.text.is_empty());
        if !run.is_empty() {
            out.push(Block::Paragraph(run));
        }
    };
    if spans
        .iter()
        .all(|span| span.image.is_none() && !is_display(span))
    {
        if !spans.is_empty() {
            out.push(Block::Paragraph(spans));
        }
        return out;
    }
    for span in spans {
        if let Some(formula) = span.math.clone().filter(|formula| formula.display) {
            flush(&mut text, &mut out);
            out.push(Block::Math(formula));
            continue;
        }
        match span.image {
            Some(image) => {
                flush(&mut text, &mut out);
                out.push(Block::Image(*image));
            }
            None => text.push(span),
        }
    }
    flush(&mut text, &mut out);
    out
}

/// What an inline tag contributes to the text.
enum InlineHtml {
    /// A `<br>`: a line break.
    Break,
    /// An `<img>` at an address to download it from.
    Image(Image),
    /// An `<img>` or `<video>`: its alt text or its file's name, and
    /// where it is.
    Picture(String, Option<String>),
    /// Any other tag is dropped, leaving the text between it and its
    /// close, as a `<kbd>` or a `<sub>` reads without its markup.
    Nothing,
}

fn inline_html(html: &str) -> InlineHtml {
    let inner = html.trim_start_matches('<').trim_end_matches('>');
    let name = tag_name(inner);
    if name == "br" {
        return InlineHtml::Break;
    }
    if let Some(image) = image_tag(&name, inner) {
        return InlineHtml::Image(image);
    }
    match picture(&name, inner) {
        Some((name, src)) => InlineHtml::Picture(name, src),
        None => InlineHtml::Nothing,
    }
}

/// A tag's name, lower-cased, without its `/` or attributes.
fn tag_name(inner: &str) -> String {
    inner
        .trim_start()
        .trim_start_matches('/')
        .split(|c: char| c.is_whitespace() || c == '/' || c == '>')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// What to show for a picture tag, and its address: GitHub's editor
/// pastes a screenshot as `<img alt="Screenshot ..." src="...">`, and a
/// reader should at least know one was there.
fn picture(name: &str, inner: &str) -> Option<(String, Option<String>)> {
    if !matches!(name, "img" | "video" | "source") {
        return None;
    }
    let alt = attribute(inner, "alt").filter(|a| !a.trim().is_empty());
    let src = attribute(inner, "src").map(|src| decode_entities(&src));
    let file = src.as_deref().and_then(|src| {
        let name = src.trim_end_matches('/').rsplit('/').next()?.to_string();
        (!name.is_empty()).then_some(name)
    });
    alt.or(file).map(|text| (decode_entities(&text), src))
}

/// An `<img>` to draw: one with an address to download it from. Its
/// `width` and `height` are kept when they are in pixels, as GitHub's
/// editor writes them.
fn image_tag(name: &str, inner: &str) -> Option<Image> {
    if name != "img" {
        return None;
    }
    let src = decode_entities(&attribute(inner, "src")?);
    if !images::fetchable(&src) {
        return None;
    }
    let (alt, _) = picture(name, inner)?;
    let size = |name| {
        attribute(inner, name)
            .and_then(|v| v.trim().trim_end_matches("px").parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
    };
    Some(Image {
        src,
        alt,
        link: None,
        width: size("width"),
        height: size("height"),
    })
}

/// The value of `name="..."` (or `name='...'`, or bare) in a tag.
fn attribute(inner: &str, name: &str) -> Option<String> {
    let lower = inner.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find(name) {
        let at = from + at;
        from = at + name.len();
        let before = lower[..at].chars().next_back();
        let boundary = before.is_none_or(|c| c.is_whitespace() || c == '"' || c == '\'');
        let rest = inner[at + name.len()..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        if !boundary {
            continue;
        }
        let rest = rest.trim_start();
        let value = match rest.chars().next() {
            Some(quote @ ('"' | '\'')) => rest[1..].split(quote).next().unwrap_or(""),
            _ => rest
                .split(|c: char| c.is_whitespace() || c == '>')
                .next()
                .unwrap_or(""),
        };
        return Some(value.to_string());
    }
    None
}

/// A block of HTML cut into its `<details>` opening and closing tags,
/// each opening's `<summary>` taken with it, and the text of the HTML
/// between. Blank text is left out.
fn html_pieces(html: &str) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut between = 0;
    let mut at = 0;
    let push_text = |pieces: &mut Vec<Piece>, raw: &str| html_runs(raw, pieces);
    while let Some(lt) = html[at..].find('<').map(|i| at + i) {
        let after = &html[lt + 1..];
        if after.starts_with("!--") {
            at = after
                .find("-->")
                .map(|i| lt + 1 + i + 3)
                .unwrap_or(html.len());
            continue;
        }
        let Some(gt) = after.find('>') else { break };
        let inner = &after[..gt];
        let end = lt + 1 + gt + 1;
        let closing = inner.trim_start().starts_with('/');
        match (tag_name(inner).as_str(), closing) {
            ("details", true) => {
                push_text(&mut pieces, &html[between..lt]);
                pieces.push(Piece::Close);
                between = end;
            }
            ("details", false) => {
                push_text(&mut pieces, &html[between..lt]);
                pieces.push(Piece::Open);
                between = end;
            }
            ("summary", false) => {
                let lower = html[end..].to_ascii_lowercase();
                let close = lower.find("</summary").map(|i| end + i);
                let stop = close.unwrap_or(html.len());
                push_text(&mut pieces, &html[between..lt]);
                pieces.push(Piece::Summary(html_spans(&html[end..stop])));
                between = close
                    .and_then(|c| html[c..].find('>').map(|i| c + i + 1))
                    .unwrap_or(html.len());
                at = between;
                continue;
            }
            _ => {}
        }
        at = end;
    }
    push_text(&mut pieces, &html[between..]);
    pieces
}

/// The text of a stretch of HTML as pieces, cut where an `<img>` to draw
/// stands, with the picture between: GitHub's editor pastes a screenshot
/// as a tag on a line of its own, and a README centres one in a `<p>`,
/// in an `<a>` it links to.
fn html_runs(html: &str, pieces: &mut Vec<Piece>) {
    let push_text = |pieces: &mut Vec<Piece>, raw: &str| {
        let text = html_text(raw);
        if !text.is_empty() {
            pieces.push(Piece::Html(text));
        }
    };
    let mut link: Option<String> = None;
    let mut from = 0;
    let mut at = 0;
    while let Some(lt) = html[at..].find('<').map(|i| at + i) {
        let after = &html[lt + 1..];
        if after.starts_with("!--") {
            at = after
                .find("-->")
                .map(|i| lt + 1 + i + 3)
                .unwrap_or(html.len());
            continue;
        }
        let Some(gt) = after.find('>') else { break };
        let inner = &after[..gt];
        let end = lt + 1 + gt + 1;
        let name = tag_name(inner);
        match (name.as_str(), inner.trim_start().starts_with('/')) {
            ("a", false) => link = attribute(inner, "href").map(|href| decode_entities(&href)),
            ("a", true) => link = None,
            (_, false) => {
                if let Some(mut image) = image_tag(&name, inner) {
                    image.link = link.clone();
                    push_text(pieces, &html[from..lt]);
                    pieces.push(Piece::Image(image));
                    from = end;
                }
            }
            _ => {}
        }
        at = end;
    }
    push_text(pieces, &html[from..]);
}

/// A line of inline HTML, a summary's, as styled runs: `<b>` and
/// `<strong>` bold, `<i>` and `<em>` italic, `<code>` code, `<s>` and
/// `<del>` struck, other tags dropped and white space run together.
fn html_spans(html: &str) -> Vec<Span> {
    let (mut bold, mut italic, mut code, mut strike) = (0u32, 0u32, 0u32, 0u32);
    let mut spans: Vec<Span> = Vec::new();
    let mut rest = html;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.split_once("-->").map(|(_, r)| r).unwrap_or("");
            continue;
        }
        if let Some(after) = rest.strip_prefix('<') {
            let opens = after
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '/');
            if let Some((inner, r)) = after.split_once('>').filter(|_| opens) {
                let count = match tag_name(inner).as_str() {
                    "b" | "strong" => Some(&mut bold),
                    "i" | "em" => Some(&mut italic),
                    "code" => Some(&mut code),
                    "s" | "del" | "strike" => Some(&mut strike),
                    _ => None,
                };
                if let Some(count) = count {
                    *count = if inner.trim_start().starts_with('/') {
                        count.saturating_sub(1)
                    } else {
                        *count + 1
                    };
                }
                rest = r;
                continue;
            }
        }
        // A `<` that opened no tag is text.
        let skip = usize::from(rest.starts_with('<'));
        let end = rest[skip..]
            .find('<')
            .map(|i| i + skip)
            .unwrap_or(rest.len());
        let mut squeezed = String::new();
        for c in decode_entities(&rest[..end]).chars() {
            let c = if c.is_ascii_whitespace() { ' ' } else { c };
            if !(c == ' ' && squeezed.ends_with(' ')) {
                squeezed.push(c);
            }
        }
        let style = Span {
            bold: bold > 0,
            italic: italic > 0,
            code: code > 0,
            strike: strike > 0,
            ..Span::default()
        };
        // A space already ending the line stands for this one too.
        let squeezed = match spans.last() {
            Some(last) if last.text.ends_with(' ') => squeezed.trim_start_matches(' ').to_string(),
            _ => squeezed,
        };
        push_text(&mut spans, &style, &squeezed);
        rest = &rest[end..];
    }
    if let Some(first) = spans.first_mut() {
        first.text = first.text.trim_start().to_string();
    }
    if let Some(last) = spans.last_mut() {
        last.text = last.text.trim_end().to_string();
    }
    spans.retain(|span| !span.text.is_empty());
    spans
}

/// The text of a block of HTML: comments gone, tags gone, entities
/// decoded, a picture named, and a `<br>` or a closed block a line
/// break. GitHub renders the HTML; this reads what it says.
fn html_text(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.split_once("-->").map(|(_, r)| r).unwrap_or("");
            continue;
        }
        if let Some(after) = rest.strip_prefix('<') {
            // A `<` with no tag behind it is a less-than sign.
            let opens = after
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?'));
            let Some((inner, r)) = after.split_once('>').filter(|_| opens) else {
                out.push('<');
                rest = after;
                continue;
            };
            let name = tag_name(inner);
            match name.as_str() {
                "br" | "p" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                | "summary" | "details" | "blockquote" | "pre" | "table" | "dt" | "dd" => {
                    out.push('\n');
                }
                // Cells across a row, with a gap between.
                "td" | "th" => out.push(' '),
                _ => {}
            }
            if let Some((shown, _)) = picture(&name, inner) {
                out.push_str(&shown);
            }
            rest = r;
            continue;
        }
        let end = rest.find('<').unwrap_or(rest.len());
        out.push_str(&decode_entities(&rest[..end]));
        rest = &rest[end..];
    }
    // Lines trimmed, blank ones dropped: the HTML's own indentation and
    // the breaks its tags left mean nothing to the reader.
    let lines: Vec<String> = out
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect();
    lines.join("\n")
}

fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|&e| e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            "copy" => Some('\u{a9}'),
            "reg" => Some('\u{ae}'),
            "trade" => Some('\u{2122}'),
            "ndash" => Some('\u{2013}'),
            "mdash" => Some('\u{2014}'),
            "hellip" => Some('\u{2026}'),
            "lsquo" => Some('\u{2018}'),
            "rsquo" => Some('\u{2019}'),
            "ldquo" => Some('\u{201c}'),
            "rdquo" => Some('\u{201d}'),
            "laquo" => Some('\u{ab}'),
            "raquo" => Some('\u{bb}'),
            "bull" => Some('\u{2022}'),
            "middot" => Some('\u{b7}'),
            "times" => Some('\u{d7}'),
            "deg" => Some('\u{b0}'),
            "larr" => Some('\u{2190}'),
            "rarr" => Some('\u{2192}'),
            "uarr" => Some('\u{2191}'),
            "darr" => Some('\u{2193}'),
            "check" => Some('\u{2713}'),
            _ => entity
                .strip_prefix('#')
                .and_then(|n| match n.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => n.parse().ok(),
                })
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// A number in superscript digits, as a footnote's mark.
fn superscript(number: usize) -> String {
    const DIGITS: [char; 10] = [
        '\u{2070}', '\u{b9}', '\u{b2}', '\u{b3}', '\u{2074}', '\u{2075}', '\u{2076}', '\u{2077}',
        '\u{2078}', '\u{2079}',
    ];
    number
        .to_string()
        .chars()
        .map(|c| DIGITS[c.to_digit(10).unwrap_or(0) as usize])
        .collect()
}

/// The inverse of [`superscript`], for rewriting footnote marks once all
/// definitions have been classified as citations or prose footnotes.
fn from_superscript(text: &str) -> Option<usize> {
    if text.is_empty() {
        return None;
    }
    let mut n: usize = 0;
    for c in text.chars() {
        let d = match c {
            '\u{2070}' => 0,
            '\u{b9}' => 1,
            '\u{b2}' => 2,
            '\u{b3}' => 3,
            '\u{2074}' => 4,
            '\u{2075}' => 5,
            '\u{2076}' => 6,
            '\u{2077}' => 7,
            '\u{2078}' => 8,
            '\u{2079}' => 9,
            _ => return None,
        };
        n = n.checked_mul(10)?.checked_add(d)?;
    }
    (n > 0).then_some(n)
}

enum FootnoteKind {
    Citation(usize, String),
    Note(usize),
}

/// Whether `blocks` is just a single text link with no prose around it
/// (e.g. a link-only footnote definition or list item): `(title, url)`.
fn single_reference(blocks: &[Block]) -> Option<(String, String)> {
    let [Block::Paragraph(spans)] = blocks else {
        return None;
    };
    single_link_spans(spans)
}

fn single_link_spans(spans: &[Span]) -> Option<(String, String)> {
    let trimmed: Vec<&Span> = spans
        .iter()
        .filter(|s| {
            !(s.link.is_none()
                && s.image.is_none()
                && s.math.is_none()
                && s.citation.is_none()
                && !s.footnote
                && s.text.trim().is_empty())
        })
        .collect();
    let first = trimmed.first()?;
    let url = first.link.as_deref()?;
    if url.is_empty() {
        return None;
    }
    let mut title = String::new();
    for s in &trimmed {
        if !is_ref_link_span(s) || s.link.as_deref() != Some(url) {
            return None;
        }
        title.push_str(&s.text);
    }
    let title = title.trim().to_string();
    (!title.is_empty()).then_some((title, url.to_string()))
}

fn is_ref_link_span(span: &Span) -> bool {
    span.link.is_some()
        && span.image.is_none()
        && span.math.is_none()
        && span.citation.is_none()
        && !span.footnote
}

fn is_plain_text_span(span: &Span) -> bool {
    span.link.is_none()
        && span.image.is_none()
        && span.math.is_none()
        && span.citation.is_none()
        && !span.footnote
        && !span.code
        && !span.strike
}

fn is_link_separator(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_whitespace() || matches!(c, '\u{b7}' | '\u{2022}' | '|' | ',' | ';'))
}

fn is_sources_label(text: &str) -> bool {
    let trimmed = text.trim();
    let core = trimmed.strip_suffix(':').unwrap_or(trimmed).trim();
    core.eq_ignore_ascii_case("sources") || core.eq_ignore_ascii_case("references")
}

fn is_sources_block(block: &Block) -> bool {
    let spans = match block {
        Block::Heading { spans, .. } | Block::Paragraph(spans) => spans,
        _ => return false,
    };
    if spans.is_empty() || !spans.iter().all(is_plain_text_span) {
        return false;
    }
    let text: String = spans.iter().map(|s| s.text.as_str()).collect();
    is_sources_label(&text)
}

fn rewrite_footnotes(block: &mut Block, remap: &HashMap<usize, FootnoteKind>) {
    match block {
        Block::Paragraph(spans) | Block::Heading { spans, .. } => {
            rewrite_footnote_spans(spans, remap);
        }
        Block::Quote { blocks, .. } => {
            for b in blocks {
                rewrite_footnotes(b, remap);
            }
        }
        Block::List { items, .. } => {
            for item in items {
                for b in &mut item.blocks {
                    rewrite_footnotes(b, remap);
                }
            }
        }
        Block::Details { summary, blocks } => {
            rewrite_footnote_spans(summary, remap);
            for b in blocks {
                rewrite_footnotes(b, remap);
            }
        }
        Block::Table { head, rows, .. } => {
            for cell in head {
                rewrite_footnote_spans(cell, remap);
            }
            for row in rows {
                for cell in row {
                    rewrite_footnote_spans(cell, remap);
                }
            }
        }
        Block::Image(_)
        | Block::Math(_)
        | Block::Code { .. }
        | Block::Suggestion { .. }
        | Block::Rule
        | Block::Footnotes(_)
        | Block::References(_) => {}
    }
}

fn rewrite_footnote_spans(spans: &mut [Span], remap: &HashMap<usize, FootnoteKind>) {
    for span in spans {
        if !span.footnote {
            continue;
        }
        let Some(raw) = from_superscript(&span.text) else {
            continue;
        };
        match remap.get(&raw) {
            Some(FootnoteKind::Citation(num, url)) => {
                span.footnote = false;
                span.citation = Some(*num);
                span.text = num.to_string();
                span.link = Some(url.clone());
                span.bold = false;
                span.italic = false;
                span.code = false;
                span.strike = false;
            }
            Some(FootnoteKind::Note(num)) => {
                span.text = superscript(*num);
            }
            None => {}
        }
    }
}

/// Whether `block` is a legacy finding's trailing `_Reported by <agent>._` byline.
fn is_reported_by_block(block: &Block) -> bool {
    let Block::Paragraph(spans) = block else {
        return false;
    };
    if spans.is_empty()
        || !spans
            .iter()
            .all(|s| is_plain_text_span(s) && s.italic && !s.bold)
    {
        return false;
    }
    let text: String = spans.iter().map(|s| s.text.as_str()).collect();
    let trimmed = text.trim();
    !trimmed.contains('\n')
        && trimmed
            .strip_prefix("Reported by ")
            .and_then(|rest| rest.strip_suffix('.'))
            .is_some_and(|who| !who.trim().is_empty())
}

/// Whether `block` is a reported finding's trailing `Category: ... · Verdict: ...` line.
fn is_finding_provenance_block(block: &Block) -> bool {
    let Block::Paragraph(spans) = block else {
        return false;
    };
    if spans.is_empty()
        || !spans
            .iter()
            .all(|s| is_plain_text_span(s) && !s.italic && !s.bold)
    {
        return false;
    }
    let text: String = spans.iter().map(|s| s.text.as_str()).collect();
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.contains('\n') {
        return false;
    }
    let parts: Vec<&str> = trimmed.split(" \u{b7} ").collect();
    (1..=2).contains(&parts.len())
        && parts.iter().all(|part| {
            part.strip_prefix("Category: ")
                .or_else(|| part.strip_prefix("Verdict: "))
                .is_some_and(|value| !value.trim().is_empty())
        })
}

/// Lift an uncited trailing run of reference links from the end of
/// `sourced`, leaving any prose before it intact.
///
/// Recognises:
/// - a trailing list of link-only items (no task boxes),
/// - a trailing paragraph of only links (optionally prefixed `Sources:`
///   or `References:`), or
/// - a trailing run of links at the end of the last paragraph (after a
///   line break, a `Sources:` / `References:` label, or a sentence ending
///   followed by two or more separator-delimited links).
fn lift_trailing_references(
    sourced: &mut Vec<(Block, Vec<Range<usize>>)>,
    links: &Links,
) -> (Vec<(String, String)>, Vec<Range<usize>>) {
    // Older finding messages appended `_Reported by <agent>._` (and findings
    // sometimes end with `Category: ... · Verdict: ...`); peel those footers
    // temporarily so trailing source links before them still lift.
    let mut footers = Vec::new();
    if sourced
        .last()
        .is_some_and(|(block, _)| is_reported_by_block(block))
    {
        if let Some(footer) = sourced.pop() {
            footers.push(footer);
        }
    }
    if sourced
        .last()
        .is_some_and(|(block, _)| is_finding_provenance_block(block))
    {
        if let Some(footer) = sourced.pop() {
            footers.push(footer);
        }
    }
    let result = lift_trailing_references_at_end(sourced, links);
    while let Some(footer) = footers.pop() {
        sourced.push(footer);
    }
    result
}

fn lift_trailing_references_at_end(
    sourced: &mut Vec<(Block, Vec<Range<usize>>)>,
    context: &Links,
) -> (Vec<(String, String)>, Vec<Range<usize>>) {
    let Some((last_block, _)) = sourced.last() else {
        return (Vec::new(), Vec::new());
    };

    // Case 1: trailing list of link-only items.
    if let Block::List { items, .. } = last_block {
        if !items.is_empty() && items.iter().all(|item| item.checked.is_none()) {
            let links: Option<Vec<(String, String)>> = items
                .iter()
                .map(|item| {
                    let (title, url) = single_reference(&item.blocks)?;
                    (!context.is_mention(&title, &url)).then_some((title, url))
                })
                .collect();
            if let Some(links) = links {
                if let Some(ranges) = pop_trailing_block(sourced) {
                    return (links, ranges);
                }
            }
        }
        return (Vec::new(), Vec::new());
    }

    // Case 2: trailing paragraph containing only links or ending in a link run.
    let Block::Paragraph(spans) = last_block else {
        return (Vec::new(), Vec::new());
    };
    let Some((start, links)) = trailing_link_run(spans, context) else {
        return (Vec::new(), Vec::new());
    };

    // Subcase 2a: whole paragraph is links (optionally prefixed `Sources:` / `References:`).
    if is_empty_or_sources_prefix(&spans[..start]) {
        if let Some(ranges) = pop_trailing_block(sourced) {
            return (links, ranges);
        }
        return (Vec::new(), Vec::new());
    }

    // Subcase 2b: paragraph has prose followed by a trailing run of links.
    let mut prefix = spans[..start].to_vec();
    if !strip_trailing_link_boundary(&mut prefix, links.len()) {
        return (Vec::new(), Vec::new());
    }
    let has_content = prefix.iter().any(|s| {
        s.math.is_some() || s.citation.is_some() || s.image.is_some() || !s.text.trim().is_empty()
    });
    if !has_content {
        return (Vec::new(), Vec::new());
    }
    let ranges = if let Some((Block::Paragraph(p), ranges)) = sourced.last_mut() {
        *p = prefix;
        ranges.clone()
    } else {
        Vec::new()
    };
    (links, ranges)
}

/// Pop the last block (and an immediately preceding `Sources:` /
/// `References:` heading or label, if present), only when at least one
/// content block remains above it and we are not emptying an unrelated
/// heading.
fn pop_trailing_block(sourced: &mut Vec<(Block, Vec<Range<usize>>)>) -> Option<Vec<Range<usize>>> {
    let len = sourced.len();
    if len < 2 {
        return None;
    }
    let prev = &sourced[len - 2].0;
    if is_sources_block(prev) {
        if len < 3 {
            return None;
        }
        let (_, mut ranges) = sourced.pop()?;
        let (_, prev_ranges) = sourced.pop()?;
        ranges.extend(prev_ranges);
        Some(ranges)
    } else if matches!(prev, Block::Heading { .. }) {
        None
    } else {
        let (_, ranges) = sourced.pop()?;
        Some(ranges)
    }
}

/// Find a contiguous run of one or more reference links (separated only by
/// whitespace / `·` / `•` / `|` / `,` / `;`) at the end of `spans`.
/// Returns `(start_index, links)`.
fn trailing_link_run(spans: &[Span], context: &Links) -> Option<(usize, Vec<(String, String)>)> {
    let mut i = spans.len();
    // Skip trailing whitespace-only plain spans.
    while i > 0 && is_plain_text_span(&spans[i - 1]) && spans[i - 1].text.trim().is_empty() {
        i -= 1;
    }
    let mut links_rev: Vec<(String, String)> = Vec::new();
    let mut run_start = i;
    while i > 0 {
        if !is_ref_link_span(&spans[i - 1]) {
            break;
        }
        let url = spans[i - 1].link.as_deref()?;
        if url.is_empty() {
            break;
        }
        let link_end = i;
        while i > 0 && is_ref_link_span(&spans[i - 1]) && spans[i - 1].link.as_deref() == Some(url)
        {
            i -= 1;
        }
        let title: String = spans[i..link_end].iter().map(|s| s.text.as_str()).collect();
        let title = title.trim().to_string();
        if title.is_empty() || context.is_mention(&title, url) {
            break;
        }
        links_rev.push((title, url.to_string()));
        run_start = i;

        // Look past any separator spans to see if another link precedes this one.
        let mut sep = i;
        while sep > 0
            && is_plain_text_span(&spans[sep - 1])
            && is_link_separator(&spans[sep - 1].text)
        {
            sep -= 1;
        }
        if sep > 0 && is_ref_link_span(&spans[sep - 1]) {
            i = sep;
        } else {
            break;
        }
    }
    if links_rev.is_empty() {
        return None;
    }
    links_rev.reverse();
    Some((run_start, links_rev))
}

fn is_empty_or_sources_prefix(spans: &[Span]) -> bool {
    if !spans.iter().all(is_plain_text_span) {
        return false;
    }
    let text: String = spans.iter().map(|s| s.text.as_str()).collect();
    let trimmed = text.trim();
    trimmed.is_empty() || is_sources_label(trimmed)
}

fn ends_with_sentence_boundary(text: &str) -> bool {
    matches!(
        text.trim_end().chars().next_back(),
        Some('.' | '!' | '?' | ')')
    )
}

fn trim_end_whitespace(spans: &mut Vec<Span>) {
    while let Some(last) = spans.last_mut() {
        if !is_plain_text_span(last) {
            break;
        }
        let trimmed = last.text.trim_end();
        if trimmed.is_empty() {
            spans.pop();
        } else {
            last.text = trimmed.to_string();
            break;
        }
    }
}

/// Check whether `prefix` ends on a valid boundary before `link_count`
/// trailing links, and if so trim the boundary (whitespace, line break, or
/// `Sources:` / `References:` label) off the end of `prefix`.
fn strip_trailing_link_boundary(prefix: &mut Vec<Span>, link_count: usize) -> bool {
    // 1. Check for a standalone `Sources:` / `References:` span (e.g. `**Sources:** `).
    let mut probe = prefix.clone();
    while probe
        .last()
        .is_some_and(|s| is_plain_text_span(s) && s.text.trim().is_empty())
    {
        probe.pop();
    }
    if probe
        .last()
        .is_some_and(|s| is_plain_text_span(s) && is_sources_label(&s.text))
    {
        probe.pop();
        let after_boundary = match probe.last() {
            Some(s) if s.citation.is_some() => true,
            Some(s) if is_plain_text_span(s) => {
                s.text.ends_with('\n')
                    || s.text.trim_end_matches([' ', '\t']).ends_with('\n')
                    || ends_with_sentence_boundary(&s.text)
            }
            _ => false,
        };
        if after_boundary {
            trim_end_whitespace(&mut probe);
            *prefix = probe;
            return true;
        }
    }

    // 2. Check for a `Sources:` / `References:` suffix inside the last plain text span.
    if let Some(last) = prefix.last() {
        if is_plain_text_span(last) {
            let after_citation = prefix.len() >= 2 && prefix[prefix.len() - 2].citation.is_some();
            if let Some(rest) = strip_sources_suffix(&last.text, after_citation) {
                let mut candidate = prefix.clone();
                if rest.is_empty() {
                    candidate.pop();
                } else if let Some(l) = candidate.last_mut() {
                    l.text = rest.to_string();
                }
                trim_end_whitespace(&mut candidate);
                *prefix = candidate;
                return true;
            }
        }
    }

    // 3. Check for a line break (`\n`) right before the trailing link run.
    let has_newline = prefix
        .iter()
        .rev()
        .take_while(|s| is_plain_text_span(s))
        .any(|s| {
            if s.text.trim().is_empty() {
                s.text.contains('\n')
            } else {
                s.text.trim_end_matches([' ', '\t']).ends_with('\n')
            }
        });
    if has_newline {
        // Verify nothing non-whitespace sits after the last newline.
        let mut after_nl_empty = true;
        for s in prefix.iter().rev() {
            if !is_plain_text_span(s) {
                after_nl_empty = false;
                break;
            }
            if let Some(pos) = s.text.rfind('\n') {
                after_nl_empty = s.text[pos + 1..].trim().is_empty();
                break;
            }
            if !s.text.trim().is_empty() {
                after_nl_empty = false;
                break;
            }
        }
        // A soft break in agent prose is only where the source wrapped:
        // "Defined in\n[builder.rs](..)" is one sentence. It sets links
        // apart only after a finished sentence or a citation.
        let wrapped = prefix
            .iter()
            .rev()
            .find(|s| s.text.contains('\n'))
            .is_some_and(|s| s.soft_break);
        let mut probe = prefix.clone();
        trim_end_whitespace(&mut probe);
        let mid_sentence = wrapped
            && !probe.last().is_some_and(|s| {
                s.citation.is_some()
                    || (is_plain_text_span(s) && ends_with_sentence_boundary(&s.text))
            });
        if after_nl_empty && !mid_sentence {
            *prefix = probe;
            return true;
        }
    }

    // 4. Two or more links on the same line after sentence-ending punctuation
    //    or a citation pill, separated by whitespace.
    if link_count >= 2 {
        let mut probe = prefix.clone();
        let had_ws = probe.last().is_some_and(|s| {
            is_plain_text_span(s) && s.text.chars().next_back().is_some_and(char::is_whitespace)
        });
        trim_end_whitespace(&mut probe);
        let at_boundary = match probe.last() {
            Some(s) if s.citation.is_some() => true,
            Some(s) if is_plain_text_span(s) => had_ws && ends_with_sentence_boundary(&s.text),
            _ => false,
        };
        if at_boundary {
            *prefix = probe;
            return true;
        }
    }

    false
}

/// If `text` ends with `Sources:` or `References:` (preceded by a newline,
/// sentence-ending punctuation + whitespace, or a citation pill), return
/// the prefix before it.
fn strip_sources_suffix(text: &str, after_citation: bool) -> Option<&str> {
    let trimmed = text.trim_end_matches([' ', '\t']);
    let without_colon = trimmed.strip_suffix(':')?.trim_end_matches([' ', '\t']);
    let word_len = if without_colon
        .get(without_colon.len().saturating_sub(7)..)
        .is_some_and(|w| w.eq_ignore_ascii_case("sources"))
    {
        7
    } else if without_colon
        .get(without_colon.len().saturating_sub(10)..)
        .is_some_and(|w| w.eq_ignore_ascii_case("references"))
    {
        10
    } else {
        return None;
    };
    let before = &without_colon[..without_colon.len() - word_len];
    if before.trim().is_empty() {
        return after_citation.then_some("");
    }
    if before.trim_end_matches([' ', '\t']).ends_with('\n')
        || (before.chars().next_back().is_some_and(char::is_whitespace)
            && ends_with_sentence_boundary(before))
    {
        Some(before.trim_end())
    } else {
        None
    }
}

/// Split `text` into runs, marking the ones GitHub would link: a bare
/// `http://`, `https://` or `www.` address, as the GFM autolink
/// extension reads it. An address runs to whitespace or `<`, sheds
/// trailing punctuation and a `)` with no `(` to match, and needs a
/// dotted host or a configured forge's authority.
fn autolink_for<'t>(text: &'t str, links: &Links) -> Vec<(&'t str, bool)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some((at, len)) = next_address(rest, links) {
        if at > 0 {
            out.push((&rest[..at], false));
        }
        out.push((&rest[at..at + len], true));
        rest = &rest[at + len..];
    }
    if !rest.is_empty() {
        out.push((rest, false));
    }
    out
}

#[cfg(test)]
fn autolink(text: &str) -> Vec<(&str, bool)> {
    autolink_for(text, &Links::new(None, None))
}

/// Where the next address starts in `text`, and how long it runs.
fn next_address(text: &str, links: &Links) -> Option<(usize, usize)> {
    let mut from = 0;
    while from < text.len() {
        let (i, prefix) = ["https://", "http://", "www."]
            .iter()
            .filter_map(|p| text[from..].find(p).map(|i| (i, *p)))
            .min_by_key(|(i, _)| *i)?;
        let start = from + i;
        from = start + prefix.len();
        // Only at a word's start: after whitespace or one of the
        // delimiters GFM allows.
        let opens = text[..start].chars().next_back().is_none_or(|c| {
            c.is_whitespace() || matches!(c, '*' | '_' | '~' | '(' | '[' | '"' | '\'' | '<')
        });
        if !opens {
            continue;
        }
        let after = &text[start..];
        let mut end = after
            .find(|c: char| c.is_whitespace() || c == '<')
            .unwrap_or(after.len());
        // Trailing punctuation is prose, not address. A `)` closes only
        // a `(` inside the address, and an entity at the end is dropped
        // whole.
        loop {
            let run = &after[..end];
            let Some(last) = run.chars().next_back() else {
                break;
            };
            let cut = match last {
                '?' | '!' | '.' | ',' | ':' | '*' | '_' | '~' | '"' | '\'' => last.len_utf8(),
                ')' if run.matches('(').count() < run.matches(')').count() => 1,
                ';' => match run.rfind('&') {
                    Some(amp)
                        if end > amp + 2
                            && run[amp + 1..end - 1]
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric()) =>
                    {
                        end - amp
                    }
                    _ => 0,
                },
                _ => 0,
            };
            if cut == 0 {
                break;
            }
            end -= cut;
        }
        // `www.` sheds its own dot when nothing follows it.
        if end <= prefix.len() {
            continue;
        }
        let host_end = after[prefix.len()..end]
            .find(['/', '?', '#'])
            .map_or(end, |h| prefix.len() + h);
        let host = &after[prefix.len()..host_end];
        let dotted = host.contains('.') && !host.starts_with('.') && !host.ends_with('.');
        if dotted
            || url::Url::parse(&after[..end])
                .ok()
                .is_some_and(|url| links.hosts.endpoint(&url).is_some())
        {
            return Some((start, end));
        }
    }
    None
}

/// Split standalone issue and change-request references such as `#12`,
/// `owner/repo#12` and GitLab's `group/subgroup/repo!12` from surrounding text.
fn issue_refs_for<'t>(text: &'t str, links: &Links) -> Vec<(&'t str, Option<String>)> {
    let mut out = Vec::new();
    let mut from = 0;
    for (hash, sigil) in text.match_indices(['#', '!']) {
        let digits = text[hash + 1..]
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(text.len() - hash - 1);
        let end = hash + 1 + digits;
        if digits == 0 || text[hash + 1..].starts_with('0') {
            continue;
        }
        if text[end..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let named = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '/' | ':');
        let mut start = text[..hash]
            .char_indices()
            .rfind(|&(_, c)| !named(c))
            .map_or(0, |(i, c)| i + c.len_utf8());
        if let Some(colon) = text[start..hash].rmatch_indices(':').find_map(|(i, _)| {
            let after = &text[start + i + 1..hash];
            let is_port = after.split_once('/').is_some_and(|(port, _)| {
                !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
            });
            (!is_port).then_some(i)
        }) {
            start += colon + 1;
        }
        if start < from {
            continue;
        }
        let sigil_char = sigil.chars().next().unwrap();
        // Not glued to a word, an entity or the same sigil.
        if text[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == sigil_char || matches!(c, '&' | '@'))
        {
            continue;
        }
        let number = &text[hash + 1..end];
        let Some(url) = links.subject(&text[start..hash], sigil_char, number) else {
            continue;
        };
        if start > from {
            out.push((&text[from..start], None));
        }
        out.push((&text[start..end], Some(url)));
        from = end;
    }
    if from < text.len() {
        out.push((&text[from..], None));
    }
    out
}

/// Split standalone `@login` mentions and GitHub's `@org/team` from prose.
/// A trailing full stop belongs to the sentence.
fn mentions_for<'a>(text: &'a str, links: &Links) -> Vec<(&'a str, Option<String>)> {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let name = |s: &str, extra: &[char]| {
        let mut chars = s.char_indices();
        match chars.next() {
            Some((_, c)) if c.is_ascii_alphanumeric() => {}
            _ => return 0,
        }
        chars
            .find(|&(_, c)| !(c.is_ascii_alphanumeric() || c == '-' || extra.contains(&c)))
            .map_or(s.len(), |(i, _)| i)
    };
    // What may come after a mention: nothing, a character no name holds,
    // or dots with no word character after them.
    let ends = |rest: &str| {
        let after_dots = rest.trim_start_matches('.');
        match after_dots.chars().next() {
            None => true,
            Some(c) => !word(c) && !matches!(c, '/' | '@'),
        }
    };
    let mut out = Vec::new();
    let mut from = 0;
    for (at, _) in text.match_indices('@') {
        if at < from
            || text[..at]
                .chars()
                .next_back()
                .is_some_and(|c| word(c) || matches!(c, '+' | '%' | '-' | '.'))
        {
            continue;
        }
        let syntax = links.kind.mention_syntax();
        let extra: &[char] = syntax.prose_extra_chars;
        let rest = &text[at + 1..];
        let account = syntax
            .uses_account_id_braces
            .then(|| rest.strip_prefix('{')?.split_once('}'))
            .flatten()
            .filter(|(id, tail)| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_'))
                    && ends(tail)
            });
        let (end, url) = if let Some((id, _)) = account {
            let Some(url) = links.target(WebUrlTarget::User(id.to_owned())) else {
                continue;
            };
            (at + id.len() + 3, url)
        } else {
            let login = at + 1 + rest[..name(rest, extra)].trim_end_matches('.').len();
            if login == at + 1 {
                continue;
            }
            match text[login..].strip_prefix('/') {
                Some(rest) if syntax.supports_org_team => {
                    let team = login + 1 + name(rest, &['_']);
                    if team == login + 1 || !ends(&text[team..]) {
                        continue;
                    }
                    let Some(url) = links.team(&text[at + 1..login], &text[login + 1..team]) else {
                        continue;
                    };
                    (team, url)
                }
                Some(_) if syntax.supports_group_paths => {
                    let mut end = login;
                    while let Some(part) = text[end..].strip_prefix('/') {
                        let len = part[..name(part, extra)].trim_end_matches('.').len();
                        if len == 0 {
                            break;
                        }
                        end += len + 1;
                    }
                    // A dotted subgroup is valid; a source filename at the end
                    // of the path belongs to a worktree reference.
                    let filename = text[at + 1..end].rsplit('/').next().unwrap_or_default();
                    let file_like = filename
                        .rsplit_once('.')
                        .is_some_and(|(_, ext)| code_refs::is_extension(ext));
                    if end == login || !ends(&text[end..]) || file_like {
                        continue;
                    }
                    let Some(user) = links.target(WebUrlTarget::User(text[at + 1..login].into()))
                    else {
                        continue;
                    };
                    (end, format!("{user}{}", &text[login..end]))
                }
                None if ends(&text[login..]) => {
                    let Some(url) =
                        links.target(WebUrlTarget::User(text[at + 1..login].to_owned()))
                    else {
                        continue;
                    };
                    (login, url)
                }
                _ => continue,
            }
        };
        if at > from {
            out.push((&text[from..at], None));
        }
        out.push((&text[at..end], Some(url)));
        from = end;
    }
    if from < text.len() {
        out.push((&text[from..], None));
    }
    out
}

/// How much of a commit's SHA GitHub shows, and the least it links.
const SHORT_SHA: usize = 7;

/// The words of `text` that could be a commit's SHA, as GitHub reads
/// one: 7 to 40 lowercase hex digits standing alone. One glued to a word,
/// or after `#`, `@`, `/`, `&`, `.` or `-`, is part of something else: a
/// colour, a path, a branch, a version.
fn sha_words(text: &str) -> Vec<Range<usize>> {
    let hex = |c: char| matches!(c, '0'..='9' | 'a'..='f');
    let glue = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(start) = text[at..].find(hex).map(|i| at + i) {
        let end = text[start..]
            .find(|c| !hex(c))
            .map_or(text.len(), |i| start + i);
        at = end;
        let before = text[..start].chars().next_back();
        if (SHORT_SHA..=40).contains(&(end - start))
            && !before.is_some_and(|c| glue(c) || matches!(c, '#' | '@' | '/' | '&' | '.'))
            && !text[end..].chars().next().is_some_and(glue)
        {
            out.push(start..end);
        }
    }
    out
}

/// Split `text` into runs, with the SHAs that name one of `commits`,
/// written in full, and that commit. A SHA that two of them start with
/// names neither.
fn commit_refs<'t, 'c>(text: &'t str, commits: &'c [String]) -> Vec<(&'t str, Option<&'c str>)> {
    let mut out = Vec::new();
    let mut from = 0;
    for word in sha_words(text) {
        let Some(sha) = named_commit(&text[word.clone()], commits) else {
            continue;
        };
        if word.start > from {
            out.push((&text[from..word.start], None));
        }
        out.push((&text[word.clone()], Some(sha)));
        from = word.end;
    }
    if from < text.len() {
        out.push((&text[from..], None));
    }
    out
}

/// The one of `commits`, written in full, that `written` starts.
fn named_commit<'c>(written: &str, commits: &'c [String]) -> Option<&'c str> {
    let mut named = commits.iter().filter(|sha| sha.starts_with(written));
    match (named.next(), named.next()) {
        (Some(sha), None) => Some(sha),
        _ => None,
    }
}

/// An issue or pull request's address, written as GitHub writes it:
/// `#12` in `repo`, `owner/repo#12` elsewhere, and `(comment)` after it
/// when the address is to one of its comments.
#[cfg(test)]
fn issue_address(url: &str, repo: Option<&perch_core::RepoKey>) -> Option<String> {
    Links::new(repo.cloned(), None).address(url)
}

#[cfg(test)]
fn issue_refs<'t>(
    text: &'t str,
    repo: Option<&perch_core::RepoKey>,
) -> Vec<(&'t str, Option<String>)> {
    issue_refs_for(text, &Links::new(repo.cloned(), None))
}

#[cfg(test)]
fn mentions<'t>(text: &'t str, host: &str) -> Vec<(&'t str, Option<String>)> {
    mentions_for(
        text,
        &Links::new(perch_core::RepoKey::new(host, "org/repo").ok(), None),
    )
}

fn parse_body(text: &str, links: &Links, commits: &[String], kind: BodyKind) -> Vec<Block> {
    parse_sourced_as(text, links, commits, kind)
        .into_iter()
        .map(|(block, _)| block)
        .collect()
}

/// An agent's response in the Agents tab, with `#12` linked to `repo`'s
/// issue or pull request.
pub fn render_agent_in(
    text: &str,
    repo: &str,
    routing: crate::state::ForgeRouting,
) -> impl IntoView {
    let repo: Option<perch_core::RepoKey> = repo.parse().ok();
    let text: std::sync::Arc<str> = std::sync::Arc::from(text);
    let links = Memo::new(move |_| Links::new(repo.clone(), Some(routing)));
    floem::views::dyn_container(
        move || links.get(),
        move |links| {
            let blocks = parse_body(&text, &links, &[], BodyKind::Agent);
            render_blocks_for(blocks, theme::TEXT_BODY, Some(routing))
        },
    )
    .style(|s| s.width_full())
}

/// The blocks, stacked, at the body size, with the files, lines and
/// symbols of the review's worktree they name linked to Code.
///
/// Text drawn before the files are known, as an issue's is before the
/// default branch it reads is here, is drawn again once they are, so the
/// paths in it link then.
pub fn render_linked(text: &str, state: ReviewState) -> AnyView {
    render_linked_as(text, state, BodyKind::Comment)
}

/// The same, as a document: a description's text, under the item's own
/// title. Its headings step up from the prose by a pixel or a few rather
/// than by Codex's scale, so the title stays the one loud line, and its
/// tables are rows ruled by hairlines with no box round them.
pub fn render_document(text: &str, state: ReviewState) -> AnyView {
    render_linked_as(text, state, BodyKind::Document)
}

pub(super) fn render_linked_as(text: &str, state: ReviewState, kind: BodyKind) -> AnyView {
    let linkable = move || state.files_root().is_some() && state.tree.with(|t| !t.is_empty());
    if floem::reactive::Effect::untrack(linkable) {
        return linked_body(text, state, kind);
    }
    let text = text.to_string();
    let known = Memo::new(move |_| linkable());
    floem::views::dyn_container(
        move || known.get(),
        move |_| linked_body(&text, state, kind),
    )
    .style(|s| s.width_full())
    .into_any()
}

fn linked_body(text: &str, state: ReviewState, kind: BodyKind) -> AnyView {
    let ctx = Ctx {
        size: theme::TEXT_BODY,
        color: theme::fg,
        depth: 0,
        prefix: copy::Prefix::default(),
        refs: Refs::of(state),
        routing: state.forge_routing,
        foot: None,
        quiet: kind == BodyKind::Document,
        hovered_citation: Some(RwSignal::new(None)),
    };
    passage(review_body(text, state, kind, move |blocks| {
        stack(blocks, ctx.clone())
    }))
    .into_any()
}

/// `text` parsed in the review's repository and drawn by `draw`, with
/// each commit it names by SHA that the review knows linked. Text that
/// has no SHA in it is drawn once; text that does is drawn again when
/// the commits it names change, as the pull request's and the checkout's
/// land.
fn review_body(
    text: &str,
    state: ReviewState,
    kind: BodyKind,
    draw: impl Fn(Vec<Block>) -> AnyView + 'static,
) -> AnyView {
    let named = linked_commits(text, state);
    let text: std::sync::Arc<str> = std::sync::Arc::from(text);
    let key = Memo::new(move |_| {
        let links = Links::new(state.subject_repo(), state.forge_routing);
        let commits = named.map_or_else(Vec::new, |m| m.get());
        (links, commits)
    });
    floem::views::dyn_container(
        move || key.get(),
        move |(links, commits)| {
            let blocks = parse_body(&text, &links, &commits, kind);
            draw(blocks)
        },
    )
    .style(|s| s.width_full())
    .into_any()
}

fn linked_commits(text: &str, state: ReviewState) -> Option<Memo<Vec<String>>> {
    let written: Vec<String> = sha_words(text)
        .into_iter()
        .map(|w| text[w].to_owned())
        .collect();
    if written.is_empty() {
        return None;
    }
    Some(Memo::new(move |_| {
        let known = state.known_commits();
        let mut named: Vec<_> = written
            .iter()
            .filter_map(|w| named_commit(w, &known).map(str::to_owned))
            .collect();
        named.sort_unstable();
        named.dedup();
        named
    }))
}

/// How a block of a markdown file's preview stands against the base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Same,
    /// Written new: every line of it was added.
    Added,
    /// Edited: some of it was added, changed or taken out.
    Changed,
    /// Taken out, drawn from the base's lines.
    Removed,
}

/// A markdown file's preview: the blocks `build` makes, each with how it
/// changed, stacked with a bar beside the changed ones, as GitHub's rich
/// diff marks them. `text` is all the markdown `build` reads, for the
/// commits it names by SHA, which link once the review knows them.
pub fn render_marked(
    text: &str,
    state: ReviewState,
    build: impl Fn(&Links, &[String]) -> Vec<(Block, Mark)> + 'static,
) -> AnyView {
    let ctx = Ctx {
        size: theme::TEXT_BODY,
        color: theme::fg,
        depth: 0,
        prefix: copy::Prefix::default(),
        refs: Refs::of(state),
        routing: state.forge_routing,
        foot: None,
        quiet: false,
        hovered_citation: Some(RwSignal::new(None)),
    };
    let named = linked_commits(text, state);
    let key = Memo::new(move |_| {
        let links = Links::new(state.subject_repo(), state.forge_routing);
        let commits = named.map_or_else(Vec::new, |m| m.get());
        (links, commits)
    });
    let body = floem::views::dyn_container(
        move || key.get(),
        move |(links, commits)| marked_stack(build(&links, &commits), ctx.clone()),
    )
    .style(|s| s.width_full())
    .into_any();
    passage(body).into_any()
}

/// How far a marked block's text sits in from its bar.
const MARK_INSET: f64 = 12.0;

/// [`stack`], each block in a band: plain for one that is the same, and
/// tinted with a bar on its left for one that changed, in the editor's
/// colours for an addition, an edit and a removal. A removed block's
/// text is dimmed, as a removed line's is.
fn marked_stack(blocks: Vec<(Block, Mark)>, ctx: Ctx) -> AnyView {
    let unit = space(ctx.size);
    let gaps: Vec<f64> = std::iter::once(0.0)
        .chain(
            blocks
                .windows(2)
                .map(|pair| gap_before(&pair[0].0, &pair[1].0, ctx.quiet) * unit),
        )
        .collect();
    let children: Vec<AnyView> = blocks
        .into_iter()
        .zip(gaps)
        .map(|((block, mark), gap)| {
            let ctx = match mark {
                Mark::Removed => Ctx {
                    color: theme::diff_deleted_fg,
                    ..ctx.clone()
                },
                _ => ctx.clone(),
            };
            Container::new(block_view(block, ctx))
                .debug_name(match mark {
                    Mark::Same => "preview block",
                    Mark::Added => "preview block:added",
                    Mark::Changed => "preview block:changed",
                    Mark::Removed => "preview block:removed",
                })
                .style(move |s| {
                    let s = s
                        .width_full()
                        .margin_top(gap)
                        .padding_left(MARK_INSET)
                        .padding_right(MARK_INSET)
                        .padding_vert(2.0)
                        .border_left(3.0)
                        .border_color(Color::TRANSPARENT);
                    match mark {
                        Mark::Same => s,
                        Mark::Added => s
                            .border_color(theme::diff_added_bar())
                            .background(theme::diff_added_bg()),
                        Mark::Changed => s
                            .border_color(theme::diff_modified_bar())
                            .background(theme::diff_modified_bg()),
                        Mark::Removed => s
                            .border_color(theme::diff_deleted_bar())
                            .background(theme::diff_deleted_bg()),
                    }
                })
                .into_any()
        })
        .collect();
    Stack::vertical_from_iter(children)
        .style(|s| s.flex_col().width_full())
        .into_any()
}

type SuggestionFooter = Rc<dyn Fn(Original, Vec<String>) -> AnyView>;

/// Builds the controls below a suggested change from the original and replacement lines.
#[derive(Clone, Copy)]
pub struct Foot(RwSignal<SuggestionFooter>);

impl Foot {
    pub fn new(build: impl Fn(Original, Vec<String>) -> AnyView + 'static) -> Self {
        Self(RwSignal::new(Rc::new(build)))
    }

    fn build(&self, original: Original, lines: Vec<String>) -> AnyView {
        self.0.get_untracked()(original, lines)
    }
}

/// [`render_linked`] for a comment on lines, where a `suggestion` fence
/// is a suggested change to them, drawn against `original`, the lines
/// as they are, when those are known, with `foot` under each.
pub(super) fn render_suggesting(
    text: &str,
    state: ReviewState,
    body_kind: BodyKind,
    original: OriginalAt,
    foot: Option<Foot>,
) -> impl IntoView {
    let ctx = Ctx {
        size: theme::TEXT_BODY,
        color: theme::fg,
        depth: 0,
        prefix: copy::Prefix::default(),
        refs: Refs::of(state),
        routing: state.forge_routing,
        foot,
        quiet: false,
        hovered_citation: Some(RwSignal::new(None)),
    };
    let named = linked_commits(text, state);
    let mut ranges: Vec<SuggestionRange> = Vec::new();
    for event in pulldown_cmark::Parser::new(text) {
        if let pulldown_cmark::Event::Start(pulldown_cmark::Tag::CodeBlock(
            pulldown_cmark::CodeBlockKind::Fenced(info),
        )) = event
        {
            if let Some(range) = info
                .split_whitespace()
                .next()
                .and_then(SuggestionRange::parse)
            {
                if !ranges.contains(&range) {
                    ranges.push(range);
                }
            }
        }
    }
    let text: std::sync::Arc<str> = std::sync::Arc::from(text);
    let key = Memo::new(move |_| {
        let links = Links::new(state.subject_repo(), state.forge_routing);
        let commits = named.map_or_else(Vec::new, |m| m.get());
        let kind = state.forge_kind();
        let originals: Vec<(SuggestionRange, Option<Original>)> = ranges
            .iter()
            .copied()
            .filter(|r| r.supported_on(kind))
            .map(|r| (r, original(r)))
            .collect();
        (links, commits, kind, originals)
    });
    let body = floem::views::dyn_container(
        move || key.get(),
        move |(links, commits, kind, originals)| {
            let blocks = parse_body(&text, &links, &commits, body_kind);
            let blocks = suggesting(blocks, kind, &|range| {
                originals
                    .iter()
                    .find(|(r, _)| *r == range)
                    .and_then(|(_, orig)| orig.clone())
            });
            stack(blocks, ctx.clone())
        },
    )
    .style(|s| s.width_full())
    .into_any();
    passage(body)
}

/// The lines a `suggestion` fence's text puts in, as
/// [`suggestion::single_suggestion`](crate::review::suggestion::single_suggestion)
/// reads them: an empty fence suggests none, taking the lines out; a
/// fence holding one blank line suggests that.
fn suggested_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let text = text.strip_suffix('\n').unwrap_or(text);
    text.split('\n').map(str::to_string).collect()
}

/// The blocks with each `suggestion` fence made a suggested change to
/// `original`, in quotes and lists too, as github.com finds one there.
fn suggesting(
    blocks: Vec<Block>,
    kind: Option<perch_core::ForgeKind>,
    original: &dyn Fn(SuggestionRange) -> Option<Original>,
) -> Vec<Block> {
    blocks
        .into_iter()
        .map(|block| match block {
            Block::Code {
                lang: Some(lang),
                text,
            } if SuggestionRange::parse(&lang).is_some_and(|range| range.supported_on(kind)) => {
                Block::Suggestion {
                    lines: suggested_lines(&text),
                    original: SuggestionRange::parse(&lang).and_then(original),
                }
            }
            Block::Quote { alert, blocks } => Block::Quote {
                alert,
                blocks: suggesting(blocks, kind, original),
            },
            Block::Details { summary, blocks } => Block::Details {
                summary,
                blocks: suggesting(blocks, kind, original),
            },
            Block::List {
                start,
                tight,
                items,
            } => Block::List {
                start,
                tight,
                items: items
                    .into_iter()
                    .map(|item| Item {
                        checked: item.checked,
                        blocks: suggesting(item.blocks, kind, original),
                    })
                    .collect(),
            },
            other => other,
        })
        .collect()
}

/// Blocks already parsed, stacked, with the prose at `size`. A fenced
/// block is drawn in the code font at Codex's small size, as a
/// conversation card draws one; a tooltip hands its blocks here at the
/// meta size, so a doc comment reads a step below the signature.
pub fn render_blocks(blocks: Vec<Block>, size: f32) -> impl IntoView {
    render_blocks_for(blocks, size, None)
}

fn render_blocks_for(
    blocks: Vec<Block>,
    size: f32,
    routing: Option<crate::state::ForgeRouting>,
) -> impl IntoView {
    passage(stack(
        blocks,
        Ctx {
            size,
            color: theme::fg,
            depth: 0,
            prefix: copy::Prefix::default(),
            refs: None,
            routing,
            foot: None,
            quiet: false,
            hovered_citation: Some(RwSignal::new(None)),
        },
    ))
}

/// How the blocks in a container are drawn: the prose size, its colour,
/// how many lists deep, and the review the code in them is looked up in.
#[derive(Clone)]
struct Ctx {
    size: f32,
    color: fn() -> Color,
    depth: usize,
    prefix: copy::Prefix,
    refs: Option<Refs>,
    routing: Option<crate::state::ForgeRouting>,
    /// What a suggested change has under it.
    foot: Option<Foot>,
    /// A document's text, a description's under its title: its headings
    /// a step or two over the prose rather than Codex's scale, which put a
    /// description's `## Summary` beside the item's title, and its tables
    /// ruled between the rows with no box. See `render_document`.
    quiet: bool,
    /// The citation number currently hovered in this markdown body,
    /// shared across inline citation pills and reference rows.
    hovered_citation: Option<RwSignal<Option<usize>>>,
}

/// Codex's unit of vertical rhythm: a quarter of the prose size, 3.5px
/// at the base size. Every gap between blocks is a whole number of these.
fn space(size: f32) -> f64 {
    size as f64 / 4.0
}

/// Codex's small size, for code and a table: seven eighths of the prose,
/// but never under the code size, which is what a fenced block is set at.
fn small_size(size: f32) -> f32 {
    (size * 0.875).round().max(theme::PROSE_CODE_FONT_SIZE)
}

/// The room over a block, in units of `space`, as Codex's margins settle
/// it against what came before. Paragraphs sit four apart, and a heading
/// stands four off whatever precedes it and close over what it heads; a
/// fenced block takes five each side and a rule seven; a list or a table
/// follows its paragraph at one, and anything else at two.
///
/// A document's headings, at the prose's size or a pixel or a few over
/// it, need room to read as headings: seven units over each, a section's
/// break, and one under, close over what it heads.
fn gap_before(prev: &Block, block: &Block, quiet: bool) -> f64 {
    match (prev, block) {
        (_, Block::References(_)) => 3.5,
        (Block::Rule, _) | (_, Block::Rule) => 7.0,
        (Block::Code { .. } | Block::Suggestion { .. }, _)
        | (_, Block::Code { .. } | Block::Suggestion { .. }) => 5.0,
        (_, Block::Heading { .. }) if quiet => 7.0,
        (Block::Heading { .. }, _) if quiet => 1.0,
        _ => codex_gap(prev, block),
    }
}

/// Codex's margins, as `gap_before` has them outside a document.
fn codex_gap(prev: &Block, block: &Block) -> f64 {
    match (prev, block) {
        (Block::Rule, _) | (_, Block::Rule) => 7.0,
        (Block::Code { .. } | Block::Suggestion { .. }, _)
        | (_, Block::Code { .. } | Block::Suggestion { .. }) => 5.0,
        (_, Block::Heading { .. }) => 4.0,
        (Block::Heading { level, .. }, _) => match level {
            1 | 5 | 6 => 2.0,
            2 | 3 => 1.0,
            _ => 0.0,
        },
        (
            Block::Paragraph(_) | Block::Details { .. } | Block::Image(_) | Block::Math(_),
            Block::Paragraph(_) | Block::Details { .. } | Block::Image(_) | Block::Math(_),
        ) => 4.0,
        (Block::Paragraph(_), Block::List { .. } | Block::Table { .. } | Block::Quote { .. }) => {
            1.0
        }
        _ => 2.0,
    }
}

fn stack(blocks: Vec<Block>, mut ctx: Ctx) -> AnyView {
    let unit = space(ctx.size);
    let gaps: Vec<f64> = std::iter::once(0.0)
        .chain(
            blocks
                .windows(2)
                .map(|pair| gap_before(&pair[0], &pair[1], ctx.quiet) * unit),
        )
        .collect();
    let mut children = Vec::with_capacity(blocks.len());
    let mut blocks = blocks.into_iter().zip(gaps).peekable();
    while let Some((block, gap)) = blocks.next() {
        let view = if let Block::Image(first) = block {
            // A row of badges from one site only needs one decision.
            let origin = images::origin(&first.src);
            let mut group = vec![(first, 0.0)];
            while let Some((Block::Image(image), gap)) = blocks.next_if(|(block, _)| {
                matches!(block, Block::Image(next) if origin.is_some() && images::origin(&next.src) == origin)
            }) {
                group.push((image, gap));
            }
            image_view(origin, group, ctx.clone())
        } else {
            block_view(block, ctx.clone())
        };
        children.push(view.style(move |s| s.margin_top(gap)).into_any());
        ctx.prefix.next_block();
    }
    Stack::vertical_from_iter(children)
        .style(move |s| s.flex_col().width_full())
        .into_any()
}

fn block_view(block: Block, ctx: Ctx) -> AnyView {
    match block {
        Block::Paragraph(spans) => text_view(spans, theme::weight_body(), prose_leading(), ctx),
        Block::Image(image) => image_view(images::origin(&image.src), vec![(image, 0.0)], ctx),
        Block::Math(formula) => {
            math::display(formula, f64::from(ctx.size * math::SCALE), ctx.color).into_any()
        }
        Block::Heading { level, spans } => heading_view(level, spans, ctx),
        Block::Quote {
            alert: None,
            blocks,
        } => stack(
            blocks,
            Ctx {
                color: theme::fg_muted,
                prefix: ctx.prefix.quote(),
                ..ctx
            },
        )
        .style(|s| {
            s.padding_left(10.0)
                .border_left(3.0)
                .border_color(theme::border())
        })
        .into_any(),
        Block::Quote {
            alert: Some(alert),
            blocks,
        } => alert_view(alert, blocks, ctx),
        Block::List {
            start,
            tight,
            items,
        } => list_view(start, tight, items, ctx),
        Block::Code {
            lang: Some(lang),
            text,
        } if is_mermaid(&lang) => diagram_view(text, lang, ctx),
        // A `suggestion` fence drawn as code ends where any fence does.
        Block::Code { lang, text }
            if lang.as_deref().and_then(SuggestionRange::parse).is_some() =>
        {
            code_view(text.trim_end().to_string(), lang, ctx)
        }
        Block::Code { lang, text } => code_view(text, lang, ctx),
        Block::Suggestion { lines, original } => suggestion_view(lines, original, ctx.foot),
        Block::Table { align, head, rows } => table_view(align, head, rows, ctx),
        Block::Rule => Empty::new()
            .style(|s| {
                s.width_full()
                    .height(1.0)
                    .background(theme::border())
                    .margin_vert(4.0)
            })
            .into_any(),
        Block::Details { summary, blocks } => details_view(summary, blocks, ctx),
        Block::Footnotes(notes) => footnotes_view(notes, ctx),
        Block::References(references) => references_view(references, ctx),
    }
}

/// The desktop setting is shared across windows. A one-time choice belongs
/// only to this group. Neither the cache nor a new comment grants permission.
fn image_view(origin: Option<String>, group: Vec<(Image, f64)>, ctx: Ctx) -> AnyView {
    let once = RwSignal::new(false);
    let page = floem::reactive::Context::get::<Page>();
    let allowed = {
        let site = origin.clone();
        let page = page.clone();
        Memo::new(move |_| {
            once.get()
                || page
                    .as_ref()
                    .zip(site.as_ref())
                    .is_some_and(|(page, site)| {
                        page.with_config(|c| c.ui.auto_load_images.get(site) == Some(&true))
                    })
        })
    };
    dyn_container(
        move || allowed.get(),
        move |loading| {
            if loading {
                let pictures = group.iter().map(|(image, gap)| {
                    let gap = *gap;
                    loaded_image_view(image.clone(), ctx.clone()).style(move |s| s.margin_top(gap))
                });
                Stack::vertical_from_iter(pictures)
                    .style(|s| s.width_full())
                    .into_any()
            } else {
                image_prompt(origin.as_deref(), &group, page.clone(), once)
            }
        },
    )
    .style(|s| s.width_full())
    .into_any()
}

fn image_prompt(
    origin: Option<&str>,
    group: &[(Image, f64)],
    page: Option<Page>,
    once: RwSignal<bool>,
) -> AnyView {
    let site = origin.map(images::site_label).unwrap_or("External image");
    let title = match (origin, group.len()) {
        (None, _) => site.to_owned(),
        (_, 1) => format!("Image from {site}"),
        (_, count) => format!("{count} images from {site}"),
    };
    let alt = group
        .iter()
        .map(|(image, _)| image.alt.as_str())
        .collect::<Vec<_>>()
        .join(" · ");
    let details = Stack::horizontal((
        sidebar_glyph(SidebarIcon::Image, theme::fg_muted)
            .style(|s| s.size(18.0, 18.0).flex_shrink(0.0_f32)),
        Stack::vertical((
            Label::new(title).style(|s| {
                s.font_size(theme::TEXT_META)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::fg())
                    .width_full()
                    .text_wrap()
            }),
            Label::new(alt).style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::fg_muted())
                    .width_full()
                    .text_ellipsis()
            }),
        ))
        .style(|s| s.gap(2.0).min_width(0.0).flex_grow(1.0_f32).flex_basis(0.0)),
    ))
    .style(|s| {
        s.items_center()
            .gap(10.0)
            .min_width(0.0)
            .flex_grow(1.0_f32)
            .flex_basis(190.0)
    });
    let load = on_press(
        Label::new("Load once").style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg_muted())
                .padding_horiz(8.0)
                .padding_vert(7.0)
                .border_radius(theme::RADIUS)
                .hover(|s| s.background(theme::canvas_hover()).color(theme::fg()))
        }),
        move || once.set(true),
    )
    .debug_name("load markdown image");
    let always = if let Some((page, origin)) = page.zip(origin) {
        let enabled = page.clone();
        let origin = origin.to_owned();
        let button = action_button(
            || "Always load".to_string(),
            "always load markdown images",
            false,
            move || enabled.writable(),
            move || {
                page.write(perch_core::Setting::ImageOrigin {
                    origin: origin.clone(),
                    allow: true,
                })
            },
        );
        let tip = format!("Load images from {site} in all pull requests and issues. Change this in Settings → General.");
        super::cards::tip(button, tip).into_any()
    } else {
        Empty::new().style(|s| s.hide()).into_any()
    };
    let actions = Stack::horizontal((load, always)).style(|s| {
        s.items_center()
            .gap(5.0)
            .flex_wrap(floem::style::FlexWrap::Wrap)
    });
    Stack::horizontal((details, actions))
        .debug_name("markdown image prompt")
        .style(|s| {
            s.items_center()
                .width_full()
                .flex_wrap(floem::style::FlexWrap::Wrap)
                .gap(10.0)
                .padding_horiz(12.0)
                .padding_vert(9.0)
                .background(theme::canvas_subtle())
                .border(1.0)
                .border_color(theme::border_muted())
                .border_radius(theme::RADIUS_LG)
        })
        .into_any()
}

fn loaded_image_view(image: Image, ctx: Ctx) -> AnyView {
    images::want(&image.src);
    let shown = images::watch(image.src.clone());
    // The column's width, as it was last laid out. The picture is sized
    // from it here rather than by a max width and a ratio: taffy gives
    // a flex item the height its ratio makes of its width before a max
    // width narrows it, so a picture narrowed to the column kept the
    // height of its own width, a gap under it.
    let column = RwSignal::new(0.0_f64);
    dyn_container(
        move || shown.get(),
        move |decoded| match decoded {
            Some(decoded) => {
                let (width, ratio) = shown_size(&image, decoded.natural);
                let target = image.target().to_owned();
                images::Shown::new(decoded)
                    .on_event_stop(el::Click, move |_, _| follow_link(&target))
                    .style(move |s| {
                        let width = width.min(column.get()).max(0.0);
                        clickable(s)
                            .width(width)
                            .height(width / ratio)
                            .flex_shrink(0.0_f32)
                    })
                    .into_any()
            }
            None => text_view(
                vec![Span {
                    text: image.alt.clone(),
                    link: Some(image.target().to_owned()),
                    ..Span::default()
                }],
                theme::weight_body(),
                prose_leading(),
                ctx.clone(),
            ),
        },
    )
    .on_event_stop(
        LayoutChanged::listener(),
        move |_,
              LayoutChanged {
                  new_content_box, ..
              }| {
            let width = new_content_box.size().width;
            if column.get_untracked() != width {
                column.set(width);
            }
        },
    )
    .style(|s| s.flex_col().width_full())
    .into_any()
}

/// How wide a picture is drawn, in points, before the column narrows it,
/// and its width over its height: the size its tag asks for, or, as
/// GitHub draws one, a point for each of its pixels.
fn shown_size(image: &Image, natural: (u32, u32)) -> (f64, f64) {
    let (width, height) = (f64::from(natural.0), f64::from(natural.1));
    let ratio = width / height;
    match (image.width, image.height) {
        (Some(w), Some(h)) => (w, w / h),
        (Some(w), None) => (w, ratio),
        (None, Some(h)) => (h * ratio, ratio),
        (None, None) => (width, ratio),
    }
}

/// A `<details>` block: a chevron and the summary, which open and shut
/// what it folds on a click, and that, shut to begin with. Shut, it is
/// hidden, so a drag over the passage passes it by as it does on GitHub.
fn details_view(summary: Vec<Span>, blocks: Vec<Block>, ctx: Ctx) -> AnyView {
    let open = RwSignal::new(false);
    let shown = Memo::new(move |_| open.get());
    let side = theme::CHEVRON_GLYPH;
    // Centred on the first line of the summary, as a task box is.
    let lift = ((ctx.size * theme::PROSE_LINE_HEIGHT) as f64 - side) / 2.0;
    let chevron = crate::ui::widgets::dynamic_sidebar_glyph(
        move || {
            if shown.get() {
                SidebarIcon::ChevronDown
            } else {
                SidebarIcon::ChevronRight
            }
        },
        theme::fg_muted,
    )
    .style(move |s| {
        s.size(side, side)
            .flex_shrink(0.0_f32)
            .margin_top(lift.max(0.0))
            .margin_right(6.0)
    });
    let head = Stack::horizontal((
        chevron,
        prose_view(
            summary,
            theme::weight_body(),
            prose_leading(),
            Ctx {
                refs: None,
                ..ctx.clone()
            },
            false,
        )
        .style(|s| s.min_width(0.0).flex_shrink(1.0_f32)),
    ))
    .on_event_stop(el::Click, move |_, _| open.update(|open| *open = !*open))
    .style(|s| clickable(s).items_start().max_width_full())
    .debug_name("details:summary");
    let blocks = Rc::new(blocks);
    let body = dyn_container(
        move || shown.get(),
        move |open| {
            if open {
                stack((*blocks).clone(), ctx.clone())
                    .style(move |s| s.margin_top(space(ctx.size) * 2.0))
                    .debug_name("details:body")
                    .into_any()
            } else {
                Empty::new().into_any()
            }
        },
    )
    .style(move |s| s.width_full().apply_if(!shown.get(), |s| s.hide()));
    Stack::vertical((head, body))
        .style(|s| s.flex_col().width_full().items_start())
        .debug_name("details")
        .into_any()
}

/// Codex's scale: an h1 half again the body, then a quarter, then an
/// eighth, and the rest at the body's own size, told apart by weight
/// alone. Whole pixels, so sizes share glyph bitmaps.
fn heading_size(level: u8, body: f32) -> f32 {
    let scale = match level {
        1 => 1.5,
        2 => 1.25,
        3 => 1.125,
        _ => 1.0,
    };
    (body * scale).round()
}

/// A heading's line box, in Codex's units of the prose: eight for an h1,
/// seven for an h2 or h3, six for an h4, and the prose's own leading for
/// the two that share its size.
fn heading_leading(level: u8, body: f32) -> LineHeightValue {
    let units = match level {
        1 => 8.0,
        2 | 3 => 7.0,
        4 => 6.0,
        _ => return prose_leading(),
    };
    LineHeightValue::Pt((space(body) * units) as f32)
}

/// The prose's leading.
fn prose_leading() -> LineHeightValue {
    LineHeightValue::Normal(theme::PROSE_LINE_HEIGHT)
}

/// A document's heading size: an h1 a quarter over the prose, an h2 a
/// pixel over it, the rest at the prose's own size, told apart by weight.
fn quiet_heading_size(level: u8, body: f32) -> f32 {
    match level {
        1 => (body * 1.25).round(),
        2 => body + 1.0,
        _ => body,
    }
}

fn heading_view(level: u8, spans: Vec<Span>, ctx: Ctx) -> AnyView {
    let (size, leading) = if ctx.quiet {
        // Close over what it heads, on the prose's own leading.
        (quiet_heading_size(level, ctx.size), prose_leading())
    } else {
        (
            heading_size(level, ctx.size),
            heading_leading(level, ctx.size),
        )
    };
    text_view(
        spans,
        theme::weight_strong(),
        leading,
        Ctx {
            size,
            prefix: ctx.prefix.heading(level),
            ..ctx
        },
    )
    .debug_name(format!("heading:{level}"))
    .into_any()
}

fn alert_view(alert: Alert, blocks: Vec<Block>, mut ctx: Ctx) -> AnyView {
    let (title, icon, color): (_, _, fn() -> Color) = match alert {
        Alert::Note => ("Note", SidebarIcon::Note, theme::alert_note),
        Alert::Tip => ("Tip", SidebarIcon::Tip, theme::alert_tip),
        Alert::Important => ("Important", SidebarIcon::Important, theme::alert_important),
        Alert::Warning => ("Warning", SidebarIcon::Warning, theme::alert_warning),
        Alert::Caution => ("Caution", SidebarIcon::Caution, theme::alert_caution),
    };
    let size = ctx.size;
    let header = Stack::horizontal((
        sidebar_glyph(icon, color).style(|s| s.margin_right(6.0).flex_shrink(0.0_f32)),
        Label::derived(move || title.to_string()).style(move |s| {
            s.font_size(size)
                .font_weight(theme::weight_emphasis())
                .color(color())
                .selectable(false)
        }),
    ))
    .style(|s| s.items_center());
    ctx.prefix = ctx.prefix.alert(title);
    Stack::vertical((header, stack(blocks, ctx)))
        .style(move |s| {
            s.flex_col()
                .width_full()
                .gap(4.0)
                .padding_left(10.0)
                .border_left(3.0)
                .border_color(color())
        })
        .debug_name(format!("alert:{}", title.to_ascii_lowercase()))
        .into_any()
}

/// GitHub's bullets by depth: a disc, then a circle, then a square.
fn bullet(depth: usize) -> &'static str {
    match depth % 3 {
        0 => "\u{2022}",
        1 => "\u{25e6}",
        _ => "\u{25aa}",
    }
}

fn list_view(start: Option<u64>, tight: bool, items: Vec<Item>, ctx: Ctx) -> AnyView {
    let size = ctx.size;
    let depth = ctx.depth;
    let inner = Ctx {
        depth: depth + 1,
        ..ctx
    };
    // One column for every marker in the list, wide enough for its
    // last number, so the text lines up down the list and the numbers
    // line up on their dots.
    let column = match start {
        Some(n) => {
            (theme::text_width(&format!("{}.", n + items.len() as u64 - 1), size) + 4.0).max(18.0)
        }
        None => 18.0,
    };
    let rows: Vec<AnyView> = items
        .into_iter()
        .enumerate()
        .map(|(i, item)| {
            let marker: AnyView = match item.checked {
                Some(checked) => task_box(checked, size),
                None => {
                    let text = match start {
                        Some(n) => format!("{}.", n + i as u64),
                        None => bullet(depth).to_string(),
                    };
                    Container::new(Label::derived(move || text.clone()).style(move |s| {
                        // The prose's line box, so the marker shares its
                        // baseline.
                        s.font_size(size)
                            .line_height(theme::PROSE_LINE_HEIGHT)
                            .color(theme::fg_muted())
                            .selectable(false)
                    }))
                    .style(move |s| {
                        let s = s.width(column).padding_right(4.0).flex_shrink(0.0_f32);
                        if start.is_some() {
                            s.justify_end()
                        } else {
                            s
                        }
                    })
                    .into_any()
                }
            };
            let mut item_ctx = inner.clone();
            if i > 0 {
                item_ctx.prefix.next_block();
            }
            item_ctx.prefix.item(
                start.map(|n| n + i as u64),
                item.checked,
                if i == 0 { depth > 0 } else { tight },
            );
            Stack::horizontal((
                marker,
                stack(item.blocks, item_ctx)
                    .style(|s| s.min_width(0.0).flex_grow(1.0_f32))
                    .debug_name(format!("item-body:{depth}")),
            ))
            .style(|s| s.width_full().items_start())
            .into_any()
        })
        .collect();
    // Codex puts no room between items, tight or loose: the leading is
    // the air.
    Stack::vertical_from_iter(rows)
        .style(move |s| s.flex_col().width_full())
        .into_any()
}

/// A task item's box, drawn as the sidebar draws a checkbox but smaller
/// and still: GitHub lets an author tick these, and Perch shows them.
fn task_box(checked: bool, size: f32) -> AnyView {
    let side = 14.0;
    // Centred on the first line of the item's text.
    let lift = ((size * theme::PROSE_LINE_HEIGHT) as f64 - side) / 2.0;
    let glyph: AnyView = if checked {
        sidebar_glyph(SidebarIcon::Check, theme::canvas)
            .style(|s| s.size_full())
            .into_any()
    } else {
        Empty::new().into_any()
    };
    Container::new(
        Container::new(glyph).style(|s| s.size(10.0, 10.0).items_center().justify_center()),
    )
    .style(move |s| {
        let s = s
            .size(side, side)
            .items_center()
            .justify_center()
            .border_radius(3.0)
            .border(1.5)
            .flex_shrink(0.0_f32)
            .margin_top(lift.max(0.0))
            .margin_right(8.0);
        if checked {
            s.background(theme::accent()).border_color(theme::accent())
        } else {
            s.background(theme::canvas()).border_color(theme::border())
        }
    })
    .debug_name(if checked {
        "task:checked"
    } else {
        "task:empty"
    })
    .into_any()
}

/// Linked text in the code font, so it selects with the prose around
/// it. The fence's language is parsed but not coloured; it says whether
/// the block's type names are looked up, for a block that names
/// something of the review's worktree. Copy sits in its top right
/// corner while the pointer is over it, and takes the whole block.
fn code_view(text: String, lang: Option<String>, ctx: Ctx) -> AnyView {
    let code_size = small_size(ctx.size);
    let mut plan = Plan {
        server: lang.as_deref().and_then(perch_lsp::ServerKind::for_fence),
        ..Plan::default()
    };
    if let Some(refs) = ctx.refs.as_ref() {
        let symbols = code_refs::names_in_fence(lang.as_deref());
        plan.add_mentions(refs, 0, code_refs::scan(&text, symbols));
    }
    let code_box = move |s: floem::style::Style| {
        s.padding(8.0)
            .width_full()
            .background(theme::canvas_subtle())
            .border(1.0)
            .border_color(theme::border_muted())
            .border_radius(theme::RADIUS)
    };
    let whole: std::sync::Arc<str> = std::sync::Arc::from(text);
    let run_text = whole.clone();
    let run = linked_run(plan, ctx.refs, move |links| {
        let styled_links: Vec<Range<usize>> = links.iter().map(|(r, _)| r.clone()).collect();
        let prefix = ctx.prefix.clone();
        let lang = lang.clone();
        linked_text(run_text.to_string(), links, move || {
            (code_attrs(code_size, &styled_links), Vec::new())
        })
        .with_copy(move |out, run| prefix.code(out, run, lang.as_deref()))
        .style(|s| s.width_full())
        .into_any()
    });
    let hovered = RwSignal::new(false);
    let copy: Rc<dyn Fn()> =
        Rc::new(move || crate::ui::widgets::copy_to_clipboard(whole.to_string()));
    // On the block's own surface, so the line it sits over does not show
    // through the glyph.
    let copy = Container::new(crate::review::cards::hover_action(
        hovered,
        SidebarIcon::Copy,
        "Copy",
        "copy-code",
        copy,
    ))
    .style(|s| {
        s.position(floem::style::Position::Absolute)
            .inset_top(4.0)
            .inset_right(4.0)
            .z_index(1)
            .border_radius(12.0)
            .background(theme::canvas_subtle())
    });
    crate::review::cards::track_hover(
        Stack::new((run, copy)).style(move |s| code_box(s).flex_col()),
        hovered,
    )
    .into_any()
}

/// Whether a fence's language is Mermaid's, which GitHub draws as a
/// diagram.
fn is_mermaid(lang: &str) -> bool {
    lang.eq_ignore_ascii_case("mermaid")
}

/// A fence named `mermaid`, drawn as the diagram it describes. One that
/// can't be laid out is its code, under why, as GitHub leaves one.
fn diagram_view(text: String, lang: String, ctx: Ctx) -> AnyView {
    let source = text.clone();
    crate::review::diagram::view(source, move |why| {
        let note = Label::new(format!("The diagram couldn't be drawn: {why}")).style(|s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg_muted())
                .text_wrap()
                .width_full()
                .margin_bottom(4.0)
        });
        Stack::vertical((
            note,
            code_view(text.clone(), Some(lang.clone()), ctx.clone()),
        ))
        .debug_name("diagram:broken")
        .style(|s| s.flex_col().width_full())
        .into_any()
    })
    .into_any()
}

/// A suggested change as github.com draws one: headed Suggested change,
/// the lines it replaces, removed, over what it puts in their place,
/// added, each numbered from the first commented line. Without the
/// lines it replaces, what it puts in is all there is to show. `foot`
/// goes under the lines, inside the frame.
fn suggestion_view(lines: Vec<String>, original: Option<Original>, foot: Option<Foot>) -> AnyView {
    use crate::review::cards::{code_row, CodeLine, Tint};
    let first = original.as_ref().map(|o| o.first as usize);
    let line = |i: usize, tint: Tint, text: &str| CodeLine {
        number: first.map(|f| f + i),
        tint,
        text: text.to_string(),
        spans: Vec::new(),
    };
    let mut rows: Vec<AnyView> = Vec::new();
    for (i, old) in original.iter().flat_map(|o| o.lines.iter()).enumerate() {
        rows.push(code_row(line(i, Tint::Removed, old)).into_any());
    }
    // An empty fence suggests taking the lines out.
    for (i, new) in lines.iter().enumerate() {
        rows.push(code_row(line(i, Tint::Added, new)).into_any());
    }
    let header = Label::new("Suggested change").style(|s| {
        s.width_full()
            .padding_horiz(12.0)
            .padding_vert(6.0)
            .font_size(theme::TEXT_BADGE)
            .color(theme::fg_muted())
            .background(theme::canvas_subtle())
            .border_bottom(1.0)
            .border_color(theme::border_muted())
            .selectable(false)
    });
    let foot = match foot.zip(original) {
        Some((foot, original)) => foot.build(original, lines),
        None => Empty::new().into_any(),
    };
    Stack::vertical((
        header,
        Stack::vertical_from_iter(rows).style(|s| s.flex_col().width_full()),
        foot,
    ))
    .debug_name("suggested-change")
    .clip()
    .style(|s| {
        s.flex_col()
            .width_full()
            .border(1.0)
            .border_color(theme::border_muted())
            .border_radius(theme::RADIUS)
    })
    .into_any()
}

/// A fenced block's text in the code font, its links in the links'
/// colour.
fn code_attrs(size: f32, links: &[Range<usize>]) -> AttrsList {
    let family = theme::code_font_families();
    let base = || {
        Attrs::new()
            .color(theme::fg())
            .font_size(size)
            .weight(theme::weight_body())
            .family(family)
            .line_height(LineHeightValue::Normal(theme::PROSE_CODE_LINE_HEIGHT))
    };
    let mut list = AttrsList::new(base());
    for range in links {
        list.add_span(range.clone(), base().color(theme::link()));
    }
    list
}

fn table_view(
    align: Vec<Align>,
    head: Vec<Vec<Span>>,
    rows: Vec<Vec<Vec<Span>>>,
    ctx: Ctx,
) -> AnyView {
    let columns = align.len().max(head.len()).max(1);
    let mut align = align;
    align.resize(columns, Align::Left);
    let align: Rc<[Align]> = align.into();
    let cell = |spans, column, kind| {
        let mut ctx = ctx.clone();
        ctx.prefix.cell(column, kind == Cell::Head, align.clone());
        cell_view(spans, align[column], ctx, kind)
    };
    let quiet = ctx.quiet;
    let mut cells: Vec<AnyView> = Vec::new();
    let mut head = head;
    head.resize(columns, Vec::new());
    for (col, spans) in head.into_iter().enumerate() {
        cells.push(
            cell(spans, col, Cell::Head)
                .debug_name(format!("cell:0:{col}"))
                .into_any(),
        );
    }
    let count = rows.len();
    for (r, mut row) in rows.into_iter().enumerate() {
        row.resize(columns, Vec::new());
        let kind = if r + 1 == count {
            Cell::Last
        } else {
            Cell::Body
        };
        for (col, spans) in row.into_iter().enumerate() {
            cells.push(
                cell(spans, col, kind)
                    .style(move |s| {
                        // GitHub stripes every other row; a document's
                        // rows have only their rules.
                        if r % 2 == 1 && !quiet {
                            s.background(theme::canvas_subtle())
                        } else {
                            s
                        }
                    })
                    .debug_name(format!("cell:{}:{col}", r + 1))
                    .into_any(),
            );
        }
    }
    // Content-wide, up to the column, as GitHub sizes a table: the
    // column would stretch it, so it keeps to its own start; auto tracks
    // size to their cells and shrink together when they must. A word no
    // track can shrink to scrolls the table sideways, as on GitHub,
    // rather than running out past its border.
    let template: Vec<GridTemplateComponent<String>> = vec![auto(); columns];
    Stack::from_iter(cells)
        .style(move |s| {
            s.grid()
                .grid_template_columns(template.clone())
                .align_self(floem::taffy::AlignItems::FLEX_START)
                .max_width_full()
                .apply_if(!quiet, |s| {
                    s.border(1.0)
                        .border_color(theme::border())
                        .border_radius(theme::RADIUS)
                })
        })
        .debug_name("table")
        .scroll()
        .style(|s| s.width_full())
        .into_any()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cell {
    Head,
    Body,
    /// A cell in the last row: the table's border closes it, not a rule.
    Last,
}

fn cell_view(spans: Vec<Span>, align: Align, ctx: Ctx, kind: Cell) -> AnyView {
    // A document's header row names its columns quietly, a step back in
    // muted ink; the rows say what matters.
    let (weight, color): (_, fn() -> Color) = match (kind, ctx.quiet) {
        (Cell::Head, true) => (theme::weight_emphasis(), theme::fg_muted),
        (Cell::Head, false) => (theme::weight_strong(), ctx.color),
        _ => (theme::weight_body(), ctx.color),
    };
    // The text sizes to its words, and sits where the alignment puts it:
    // a width of its own, even a percentage, would throw the column's
    // measure off. A table is set a step under the prose, as Codex sets it.
    let size = small_size(ctx.size);
    let quiet = ctx.quiet;
    let text = prose_view(
        spans,
        weight,
        prose_leading(),
        Ctx { size, color, ..ctx },
        false,
    );
    Container::new(text)
        .style(move |s| {
            // With no box, a document's first column starts where its
            // prose does, and the room between columns is at their right.
            let s = if quiet {
                s.padding_left(0.0).padding_right(32.0).padding_vert(5.0)
            } else {
                s.padding_horiz(10.0).padding_vert(5.0)
            };
            let s = match align {
                Align::Left => s.justify_start(),
                Align::Center => s.justify_center(),
                Align::Right => s.justify_end(),
            };
            match kind {
                Cell::Head => s.border_bottom(1.0).border_color(theme::border()),
                Cell::Body => s.border_bottom(1.0).border_color(theme::border_muted()),
                // No box closes a document's table: its last row has a
                // rule like the rest.
                Cell::Last if quiet => s.border_bottom(1.0).border_color(theme::border_muted()),
                Cell::Last => s,
            }
        })
        .into_any()
}

fn footnotes_view(notes: Vec<Vec<Block>>, ctx: Ctx) -> AnyView {
    // A step below the prose, as GitHub sets its footnotes.
    let small = Ctx {
        size: (ctx.size - 2.0).max(theme::TEXT_SECTION),
        ..ctx
    };
    let items = notes
        .into_iter()
        .map(|blocks| Item {
            checked: None,
            blocks,
        })
        .collect();
    Stack::vertical((
        Empty::new().style(|s| s.width_full().height(1.0).background(theme::border())),
        list_view(Some(1), true, items, small),
    ))
    .style(|s| s.flex_col().width_full().gap(8.0).margin_top(8.0))
    .into_any()
}

/// Reference rows under a hairline: optional citation number pill, a kind
/// icon, the single-line title (ellipsised if long), and a muted
/// destination label (`owner/repo#N`, host, or file path). Hovering a row
/// highlights both the row and any matching inline citation pill; clicking
/// follows the link.
fn references_view(references: Vec<Reference>, ctx: Ctx) -> AnyView {
    let any_numbered = references.iter().any(|r| r.number.is_some());
    let title_size = (ctx.size - 1.5).max(theme::TEXT_SECTION);
    let where_size = (ctx.size - 2.5).max(11.0);
    let pill_h = (ctx.size + 1.0).clamp(13.0, 15.0) as f64;
    let pill_font = (ctx.size * 0.72).round().max(9.0);
    let shared = ctx.hovered_citation;

    let rows: Vec<AnyView> = references
        .into_iter()
        .map(|reference| {
            let target = resolve_url(&reference.url, ctx.refs.as_ref());
            let preview_target = target.clone();
            let (icon, dest) = reference_meta_for(
                &reference.url,
                &reference.title,
                ctx.refs.as_ref(),
                ctx.routing,
            );
            let row_hovered = RwSignal::new(false);
            let number = reference.number;
            let is_on_memo = Memo::new(move |_| {
                row_hovered.get()
                    || number.is_some_and(|n| shared.is_some_and(|s| s.get() == Some(n)))
            });
            let is_on = move || is_on_memo.get();

            let mut parts: Vec<AnyView> = Vec::new();
            if any_numbered {
                let badge: AnyView = match number {
                    Some(n) => Container::new(Label::new(n.to_string()).style(move |s| {
                        s.font_size(pill_font)
                            .font_weight(theme::weight_strong())
                            .color(if is_on() {
                                theme::canvas()
                            } else {
                                theme::fg_muted()
                            })
                            .selectable(false)
                    }))
                    .debug_name(format!("reference:pill:{n}"))
                    .style(move |s| {
                        s.min_width(pill_h)
                            .height(pill_h)
                            .padding_horiz(4.0)
                            .border_radius(999.0)
                            .items_center()
                            .justify_center()
                            .flex_shrink(0.0_f32)
                            .background(if is_on() {
                                theme::link()
                            } else {
                                theme::fg().with_alpha(0.11)
                            })
                    })
                    .into_any(),
                    None => Empty::new()
                        .style(move |s| s.width(pill_h).height(pill_h).flex_shrink(0.0_f32))
                        .into_any(),
                };
                parts.push(badge);
            }

            parts.push(
                sidebar_glyph(icon, theme::fg_muted)
                    .style(|s| s.size(13.0, 13.0).flex_shrink(0.0_f32))
                    .into_any(),
            );

            let title = reference.title.clone();
            let title_view = linked_line(title, Vec::new(), move || {
                let ink = if is_on() { theme::link() } else { theme::fg() };
                let attrs = AttrsList::new(
                    Attrs::new()
                        .color(ink)
                        .font_size(title_size)
                        .weight(theme::weight_body())
                        .family(theme::font_families())
                        .line_height(LineHeightValue::Normal(1.3)),
                );
                (attrs, Vec::new())
            })
            .debug_name("reference:title")
            .style(|s| s.selectable(false).min_width(0.0).flex_shrink(1.0_f32));
            parts.push(title_view.into_any());

            if let Some(dest) = dest {
                parts.push(
                    Label::new(dest)
                        .debug_name("reference:where")
                        .style(move |s| {
                            s.font_size(where_size)
                                .color(theme::fg_muted())
                                .flex_shrink(0.0_f32)
                                .selectable(false)
                        })
                        .into_any(),
                );
            }

            let row = Stack::horizontal_from_iter(parts)
                .on_event_stop(el::Click, move |_, _| follow_target(&target))
                .debug_name(match number {
                    Some(n) => format!("reference:row:{n}"),
                    None => "reference:row".to_string(),
                })
                .style(move |s| {
                    clickable(s)
                        .flex_grow(1.0_f32)
                        .items_center()
                        .gap(7.0)
                        .padding_vert(3.0)
                        .padding_horiz(6.0)
                        .border_radius(5.0)
                        .min_width(0.0)
                        .apply_if(is_on(), |s| s.background(theme::fg().with_alpha(0.06)))
                });
            let row = track_reference_hover(row, row_hovered, number, shared);
            crate::ui::link_preview::with_link_preview(row, preview_target)
                .style(|s| s.margin_horiz(-6.0).min_width(0.0))
                .into_any()
        })
        .collect();

    Stack::vertical_from_iter(rows)
        .debug_name("references")
        .style(|s| {
            s.flex_col()
                .width_full()
                .gap(1.0)
                .padding_top(9.0)
                .border_top(1.0)
                .border_color(theme::border())
        })
        .into_any()
}

/// Track pointer hover on a reference row and sync it with the body's
/// shared citation hover signal so inline pills light up with the row.
fn track_reference_hover<V: IntoView + 'static>(
    view: V,
    hovered: RwSignal<bool>,
    number: Option<usize>,
    shared: Option<RwSignal<Option<usize>>>,
) -> impl IntoView {
    let view = view.into_intermediate();
    let id = view.view_id();
    let follow = move |cx: &mut floem::event::EventCx| {
        let over = cx.window_state.is_hovered(id);
        if hovered.get_untracked() != over {
            hovered.set(over);
            if let (Some(n), Some(shared)) = (number, shared) {
                if over {
                    shared.set(Some(n));
                } else if shared.get_untracked() == Some(n) {
                    shared.set(None);
                }
            }
        }
    };
    view.on_event_cont(el::PointerEnter, move |cx, _| follow(cx))
        .on_event_cont(el::PointerLeave, move |cx, _| follow(cx))
        .on_cleanup(move || {
            if let (Some(n), Some(shared)) = (number, shared) {
                if hovered.get_untracked() && shared.get_untracked() == Some(n) {
                    shared.set(None);
                }
            }
        })
}

/// Kind icon and muted destination label for a reference row, derived
/// from what Perch recognises (GitHub pull request, issue, discussion,
/// commit, repository, worktree file, chat host, or generic host).
#[cfg(test)]
fn reference_meta(url: &str, title: &str, refs: Option<&Refs>) -> (SidebarIcon, Option<String>) {
    reference_meta_for(url, title, refs, None)
}

fn reference_meta_for(
    url: &str,
    title: &str,
    refs: Option<&Refs>,
    routing: Option<crate::state::ForgeRouting>,
) -> (SidebarIcon, Option<String>) {
    let dedup = |dest: String| -> Option<String> {
        (!dest.is_empty() && !title.trim().eq_ignore_ascii_case(&dest)).then_some(dest)
    };
    if let Some(link) = refs.and_then(|r| r.file_for_url(url)) {
        let dest = match link.line {
            Some(line) => format!("{}:{line}", link.path),
            None => link.path,
        };
        return (SidebarIcon::File, dedup(dest));
    }
    let lower = url.to_ascii_lowercase();
    let rest = ["https://", "http://"]
        .iter()
        .find_map(|scheme| lower.starts_with(scheme).then(|| &url[scheme.len()..]));
    let Some(rest) = rest else {
        return (SidebarIcon::File, dedup(url.to_string()));
    };
    let (raw_host, _path) = match rest.split_once('/') {
        Some((h, p)) => (h, p),
        None => (rest.split(['?', '#']).next().unwrap_or(rest), ""),
    };
    let host_lower = raw_host.to_ascii_lowercase();
    let host = host_lower.strip_prefix("www.").unwrap_or(&host_lower);

    let sites = routing.map_or_else(
        || crate::reference::ForgeHosts::configured(&[], &[]),
        crate::state::ForgeRouting::hosts,
    );
    if let Some((kind, subject)) = sites.subject(url) {
        let (icon, sigil) = match subject.kind {
            perch_core::ItemKind::Issue => (SidebarIcon::Issue, "#"),
            perch_core::ItemKind::PullRequest => (
                SidebarIcon::PullRequest,
                kind.descriptor().change_request_sigil,
            ),
        };
        return (
            icon,
            dedup(format!("{}{sigil}{}", subject.repo.path(), subject.number)),
        );
    }
    if let Some(target) = sites.preview(url) {
        use perch_forge::preview::Target as Resource;
        let repo = target.repo().path();
        let (icon, dest) = match &target {
            Resource::Commit { sha, .. } => (
                SidebarIcon::Branch,
                format!("{repo}@{}", &sha[..sha.len().min(7)]),
            ),
            Resource::Blob { .. } => (SidebarIcon::File, repo.to_owned()),
            Resource::Repository { .. } => (SidebarIcon::Repository, repo.to_owned()),
            Resource::Discussion { number, .. } => {
                (SidebarIcon::Comment, format!("{repo}#{number}"))
            }
            _ => (SidebarIcon::Link, host.to_string()),
        };
        return (icon, dedup(dest));
    }

    let is_chat = matches!(
        host,
        "discord.com" | "discord.gg" | "slack.com" | "matrix.to" | "gitter.im"
    ) || host.ends_with(".slack.com")
        || host.ends_with(".zulipchat.com");
    let icon = if is_chat {
        SidebarIcon::Comment
    } else {
        SidebarIcon::Link
    };
    (icon, dedup(host.to_string()))
}

/// One wrapped run of text with inline styles, across its container.
fn text_view(spans: Vec<Span>, weight: FontWeight, leading: LineHeightValue, ctx: Ctx) -> AnyView {
    prose_view(spans, weight, leading, ctx, true)
        .style(|s| s.width_full())
        .into_any()
}

/// The run, sized by whoever places it, or across its container when
/// `fill` is set. Styling and Copy share the same spans.
fn prose_view(
    spans: Vec<Span>,
    weight: FontWeight,
    leading: LineHeightValue,
    ctx: Ctx,
    fill: bool,
) -> AnyView {
    let Ctx {
        size,
        color,
        refs,
        hovered_citation,
        prefix,
        ..
    } = ctx;
    let spans: Rc<[Span]> = spans.into();
    let plan = plan(&spans, refs.as_ref());
    let draw_refs = refs.clone();
    linked_run(plan, refs, move |links| {
        let (text, attrs, links, strikes, formulas, citations) = layout(
            &spans,
            size,
            weight,
            color,
            leading,
            links,
            draw_refs.as_ref(),
        );
        let copy_spans = spans.clone();
        let prefix = prefix.clone();
        let spans = spans.clone();
        let link_ranges: Vec<Range<usize>> = links.iter().map(|(r, _)| r.clone()).collect();
        // Reuse the initial `(attrs, strikes)` computed above on mount instead
        // of running `layout()` a second time immediately inside `linked()`.
        let initial = std::cell::RefCell::new(Some((attrs, strikes)));
        linked_text_citing(
            text,
            links,
            formulas,
            citations,
            hovered_citation,
            move || {
                if let Some(first) = initial.borrow_mut().take() {
                    return first;
                }
                layout_attrs(&spans, size, weight, color, leading, &link_ranges)
            },
        )
        .with_copy(move |out, run| prefix.prose(out, run, &copy_spans))
        .style(move |s| if fill { s.width_full() } else { s })
        .into_any()
    })
}

/// Where a link's destination opens: a commit or file in the worktree
/// opens in Files; anything else opens as a URL.
fn resolve_url(url: &str, refs: Option<&Refs>) -> Target {
    refs.and_then(|refs| {
        refs.commit_target(url).or_else(|| {
            let file = refs.file_target(refs.file_for_url(url)?);
            Some(file.written_as(url.to_string()))
        })
    })
    .unwrap_or_else(|| Target::Url(url.to_string()))
}

/// What a run of spans links: every link's destination, one that is a
/// path into the worktree or a commit the checkout has opening in Files
/// rather than the browser, and, with a review to look in, the code its
/// code spans name. A link's runs split by another style are one link.
fn plan(spans: &[Span], refs: Option<&Refs>) -> Plan {
    let mut plan = Plan::default();
    let mut urls: Vec<(Range<usize>, String)> = Vec::new();
    let mut at = 0;
    for span in spans {
        let range = at..at + shown(span).len();
        at = range.end;
        if range.is_empty() {
            continue;
        }
        match (&span.link, refs) {
            (Some(url), Some(refs))
                if !span.code && span.text.starts_with('@') && span.text.contains('/') =>
            {
                let mentions = code_refs::scan(&span.text, false)
                    .into_iter()
                    .filter_map(|mut mention| {
                        let start = mention.range.start.checked_sub(1)?;
                        (span.text.as_bytes()[start] == b'@').then(|| {
                            mention.range.start = start;
                            mention
                        })
                    })
                    .collect();
                let before = plan.links.len();
                plan.add_mentions(refs, range.start, mentions);
                if plan.links.len() == before {
                    match urls.last_mut() {
                        Some((last, u)) if last.end == range.start && u == url => {
                            last.end = range.end;
                        }
                        _ => urls.push((range, url.clone())),
                    }
                }
            }
            (Some(url), _) => match urls.last_mut() {
                Some((last, u)) if last.end == range.start && u == url => last.end = range.end,
                _ => urls.push((range, url.clone())),
            },
            (None, Some(refs)) if span.code => {
                plan.add_mentions(refs, range.start, code_refs::in_code_span(&span.text));
            }
            (None, Some(refs))
                if !span.footnote && !span.soft_break && span.text.contains(['/', '.']) =>
            {
                // Link worktree file paths written in prose, keeping any
                // leading `@` on agent file mentions.
                for mut mention in code_refs::scan(&span.text, false) {
                    let Some(place) = mention.place.as_ref() else {
                        continue;
                    };
                    let Some(link) = refs.file(place) else {
                        continue;
                    };
                    let at_mention = mention
                        .range
                        .start
                        .checked_sub(1)
                        .is_some_and(|start| span.text.as_bytes()[start] == b'@');
                    if at_mention {
                        mention.range.start -= 1;
                    } else if !is_plain_prose_path(&place.path, &link.path) {
                        continue;
                    }
                    let link_range =
                        range.start + mention.range.start..range.start + mention.range.end;
                    plan.links.push((link_range, refs.file_target(link)));
                }
            }
            (None, _) => {}
        }
    }
    for (range, url) in urls {
        plan.links.push((range, resolve_url(&url, refs)));
    }
    plan.links.sort_by_key(|(range, _)| range.start);
    plan
}

/// A plain-prose word (outside backticks and without a leading `@`) links as
/// a file when its filename has an extension (such as `slatedb/src/config.rs`
/// or `README.md`) or it spells out the file's full path from the worktree
/// root (such as `crates/app/Makefile`), avoiding accidental links on phrases
/// like `read/write` against nested extensionless files.
fn is_plain_prose_path(written: &str, resolved: &str) -> bool {
    let name = written.rsplit('/').next().unwrap_or(written);
    let has_extension = name
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && !ext.is_empty());
    has_extension || written.trim_start_matches("./") == resolved
}

/// The text of `spans` run together, the attributes over each styled
/// byte range, the links as `links` has them, the ranges to strike
/// through in their text's colour, the formulas in the line, and the
/// citation pills, each an inline box in the attributes. A link is drawn
/// in the links' colour wherever it runs, a part of a code span as well
/// as a whole span.
#[allow(clippy::type_complexity)]
fn layout(
    spans: &[Span],
    size: f32,
    weight: FontWeight,
    color: fn() -> Color,
    leading: LineHeightValue,
    links: Vec<(Range<usize>, Target)>,
    refs: Option<&Refs>,
) -> (
    String,
    AttrsList,
    Vec<(Range<usize>, Target)>,
    Vec<Strike>,
    Vec<Inline>,
    Vec<Citation>,
) {
    let body = theme::font_families();
    let code = theme::code_font_families();
    let base = || {
        Attrs::new()
            .color(color())
            .font_size(size)
            .weight(weight)
            .family(body)
            .line_height(leading)
    };
    let mut list = AttrsList::new(base());
    let mut strikes: Vec<Strike> = Vec::new();
    let mut formulas: Vec<Inline> = Vec::new();
    let mut citations: Vec<Citation> = Vec::new();

    let mut text = String::new();
    for span in spans {
        if let Some(formula) = &span.math {
            let em = f64::from(size * math::SCALE);
            let (width, height, _) = formula.size_at(em);
            list.add_inline_box(InlineBox {
                id: formulas.len() as u64,
                index: text.len(),
                width: width as f32,
                height: height as f32,
            });
            let ink: fn() -> Color = if span.link.is_some() {
                theme::link
            } else {
                color
            };
            formulas.push(Inline {
                index: text.len(),
                formula: formula.clone(),
                em,
                ink,
            });
            continue;
        }
        if let Some(number) = span.citation {
            let pill_h = (size + 1.0).clamp(13.0, 15.0) as f64;
            let font_size = (size * 0.72).round().max(9.0);
            let pill_w = (theme::text_width(&number.to_string(), font_size) + 8.0)
                .ceil()
                .max(pill_h);
            let gap = 2.5;
            list.add_inline_box(InlineBox {
                id: citation_box_id(citations.len()),
                index: text.len(),
                width: (gap + pill_w) as f32,
                height: (pill_h - 1.0) as f32,
            });
            let url = span.link.as_deref().unwrap_or_default();
            citations.push(Citation {
                index: text.len(),
                number,
                target: resolve_url(url, refs),
                gap,
                width: pill_w,
                height: pill_h,
                font_size,
            });
            continue;
        }
        let start = text.len();
        text.push_str(shown(span));
        let range = start..text.len();
        if range.is_empty() {
            continue;
        }
        // The span in pieces, cut where a link starts or ends inside it:
        // an attribute span replaces any it overlaps, so the part of a
        // code span that is linked needs a span of its own beside the
        // rest's.
        let mut cuts = vec![range.start, range.end];
        for (link, _) in &links {
            cuts.extend(
                [link.start, link.end]
                    .into_iter()
                    .filter(|&e| range.start < e && e < range.end),
            );
        }
        cuts.sort_unstable();
        cuts.dedup();
        for piece in cuts.windows(2).map(|pair| pair[0]..pair[1]) {
            let linked = span.footnote
                || links
                    .iter()
                    .any(|(link, _)| link.start <= piece.start && piece.end <= link.end);
            let ink = if linked { theme::link() } else { color() };
            if span.strike {
                match strikes.last_mut() {
                    Some((last, tint)) if last.end == piece.start && *tint == ink => {
                        last.end = piece.end
                    }
                    _ => strikes.push((piece.clone(), ink)),
                }
            }
            let mut attrs = base();
            if span.bold {
                attrs = attrs.weight(theme::weight_strong());
            }
            if span.italic {
                attrs = attrs.font_style(FontStyle::Italic);
            }
            if span.code {
                attrs = attrs.family(code).font_size(small_size(size));
            }
            if linked {
                attrs = attrs.color(ink);
            }
            if span.bold || span.italic || span.code || linked {
                list.add_span(piece, attrs);
            }
        }
    }
    (text, list, links, strikes, formulas, citations)
}

/// Theme-restyle helper for [`prose_view`]: rebuilds `AttrsList` and
/// `Vec<Strike>` using only `link_ranges`, without keeping duplicate
/// `Target`s or `Refs` alive in the restyle closure.
fn layout_attrs(
    spans: &[Span],
    size: f32,
    weight: FontWeight,
    color: fn() -> Color,
    leading: LineHeightValue,
    link_ranges: &[Range<usize>],
) -> (AttrsList, Vec<Strike>) {
    let body = theme::font_families();
    let code = theme::code_font_families();
    let base = || {
        Attrs::new()
            .color(color())
            .font_size(size)
            .weight(weight)
            .family(body)
            .line_height(leading)
    };
    let mut list = AttrsList::new(base());
    let mut strikes: Vec<Strike> = Vec::new();
    let mut formula_count = 0usize;
    let mut citation_count = 0usize;
    let mut offset = 0usize;
    for span in spans {
        if let Some(formula) = &span.math {
            let em = f64::from(size * math::SCALE);
            let (width, height, _) = formula.size_at(em);
            list.add_inline_box(InlineBox {
                id: formula_count as u64,
                index: offset,
                width: width as f32,
                height: height as f32,
            });
            formula_count += 1;
            continue;
        }
        if let Some(number) = span.citation {
            let pill_h = (size + 1.0).clamp(13.0, 15.0) as f64;
            let font_size = (size * 0.72).round().max(9.0);
            let pill_w = (theme::text_width(&number.to_string(), font_size) + 8.0)
                .ceil()
                .max(pill_h);
            let gap = 2.5;
            list.add_inline_box(InlineBox {
                id: citation_box_id(citation_count),
                index: offset,
                width: (gap + pill_w) as f32,
                height: (pill_h - 1.0) as f32,
            });
            citation_count += 1;
            continue;
        }
        let start = offset;
        offset += shown(span).len();
        let range = start..offset;
        if range.is_empty() {
            continue;
        }
        let mut cuts = vec![range.start, range.end];
        for link in link_ranges {
            cuts.extend(
                [link.start, link.end]
                    .into_iter()
                    .filter(|&e| range.start < e && e < range.end),
            );
        }
        cuts.sort_unstable();
        cuts.dedup();
        for piece in cuts.windows(2).map(|pair| pair[0]..pair[1]) {
            let linked = span.footnote
                || link_ranges
                    .iter()
                    .any(|link| link.start <= piece.start && piece.end <= link.end);
            let ink = if linked { theme::link() } else { color() };
            if span.strike {
                match strikes.last_mut() {
                    Some((last, tint)) if last.end == piece.start && *tint == ink => {
                        last.end = piece.end
                    }
                    _ => strikes.push((piece.clone(), ink)),
                }
            }
            let mut attrs = base();
            if span.bold {
                attrs = attrs.weight(theme::weight_strong());
            }
            if span.italic {
                attrs = attrs.font_style(FontStyle::Italic);
            }
            if span.code {
                attrs = attrs.family(code).font_size(small_size(size));
            }
            if linked {
                attrs = attrs.color(ink);
            }
            if span.bold || span.italic || span.code || linked {
                list.add_span(piece, attrs);
            }
        }
    }
    (list, strikes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(s: &str) -> Span {
        Span {
            text: s.into(),
            ..Default::default()
        }
    }

    fn paragraph(s: &str) -> Block {
        Block::Paragraph(vec![plain(s)])
    }

    fn item(s: &str) -> Item {
        Item {
            checked: None,
            blocks: vec![paragraph(s)],
        }
    }

    /// The spans laid out as a paragraph with no review to look in: the
    /// text, its links and its strikes.
    #[allow(clippy::type_complexity)]
    fn laid(spans: &[Span]) -> (String, Vec<(Range<usize>, Target)>, Vec<Strike>) {
        let links = plan(spans, None).links;
        let (text, _, links, strikes, _, _) = layout(
            spans,
            14.0,
            theme::weight_body(),
            theme::fg,
            prose_leading(),
            links,
            None,
        );
        (text, links, strikes)
    }

    #[test]
    fn enterprise_references_use_the_subject_host_for_local_and_cross_repository_links() {
        let repo = perch_core::RepoKey::new("ghe.example", "Owner/Upstream").unwrap();
        assert_eq!(
            issue_refs("Fixes:#12", Some(&repo)),
            [
                ("Fixes:", None),
                (
                    "#12",
                    Some("https://ghe.example/Owner/Upstream/issues/12".into())
                )
            ]
        );
        let linked: Vec<_> = issue_refs("#6 and Fork/Project#7", Some(&repo))
            .into_iter()
            .filter_map(|(_, link)| link)
            .collect();
        assert_eq!(
            linked,
            [
                "https://ghe.example/Owner/Upstream/issues/6",
                "https://ghe.example/Fork/Project/issues/7"
            ]
        );
        assert_eq!(
            issue_address("https://ghe.example/owner/upstream/issues/6", Some(&repo)).as_deref(),
            Some("#6")
        );
        assert_eq!(
            issue_address("https://github.com/owner/upstream/issues/6", Some(&repo)).as_deref(),
            Some("owner/upstream#6")
        );
    }

    #[test]
    fn markdown_references_follow_the_configured_gitlab_mount_and_number_spaces() {
        use perch_core::{ForgeId, ForgeKind, RepoKey};
        use perch_forge::{ForgeAuthStatus, ForgeCapabilities, ForgeSummary};
        let app = crate::state::AppState::new();
        let repo = RepoKey::new("gitlab:8080", "org/nested/app").unwrap();
        app.forges.set(vec![ForgeSummary {
            id: ForgeId::new("lab").unwrap(),
            host: repo.host().into(),
            kind: ForgeKind::GitLab,
            web_base_path: Some("/tools/lab".into()),
            plain_http: true,
            capabilities: ForgeCapabilities::empty(),
            experimental: false,
            auth_status: ForgeAuthStatus::Unconfigured,
            viewer_identity: None,
        }]);
        let links = Links::new(Some(repo), Some(app.forge_routing()));
        let base = "http://gitlab:8080/tools/lab";
        let raw = format!("{base}/org/nested/app/-/issues/1");
        assert_eq!(autolink_for(&raw, &links), [(raw.as_str(), true)]);
        let sha = "f00ba12cafef00d".to_owned();
        let blocks = parse_sourced_with(
            "See #7, !7, a/b/c!8 and @jane.doe in f00ba12.",
            &links,
            std::slice::from_ref(&sha),
        );
        let Block::Paragraph(spans) = &blocks[0].0 else {
            panic!("expected prose");
        };
        let actual: Vec<_> = spans.iter().filter_map(|s| s.link.clone()).collect();
        assert_eq!(
            actual,
            [
                format!("{base}/org/nested/app/-/issues/7"),
                format!("{base}/org/nested/app/-/merge_requests/7"),
                format!("{base}/a/b/c/-/merge_requests/8"),
                format!("{base}/jane.doe"),
                format!("{base}/org/nested/app/-/commit/{sha}"),
            ]
        );
        assert_eq!(
            links
                .address(&format!("{base}/org/nested/app/-/merge_requests/7#note_42"))
                .as_deref(),
            Some("!7 (comment)")
        );
        assert!(links.is_mention("@jane.doe", &actual[3]));
        assert_eq!(
            links.subject("gitlab:8080/org/nested/app", '!', "8"),
            Some(format!("{base}/org/nested/app/-/merge_requests/8"))
        );
        assert_eq!(
            links.subject("my.group/project", '!', "8"),
            Some(format!("{base}/my.group/project/-/merge_requests/8"))
        );
        assert!(links
            .subject("unconfigured.example/team/project", '!', "8")
            .is_none());
        let subgroup = format!("{base}/org/sub.group");
        let linked_mentions: Vec<_> = mentions_for(
            "foo+tag@example.com @ada.lee@example.org @org./sub @org/sub.group. @src/review/mod.rs @src/main.cpp @docs/README.MD",
            &links,
        )
        .into_iter()
        .filter_map(|(title, url)| Some((title, url?)))
        .collect();
        assert_eq!(linked_mentions, [("@org/sub.group", subgroup.clone())]);
        assert!(links.is_mention("@org/sub.group", &subgroup));
        let prose = "@org/sub.group @src/review/mod.rs @crates/app/Makefile @src/missing.rs";
        let parsed = parse_sourced_with(prose, &links, &[]);
        let Block::Paragraph(spans) = &parsed[0].0 else {
            panic!("expected prose")
        };
        let checkout = code_refs::review_of(&["src/review/mod.rs", "crates/app/Makefile"]);
        let planned = plan(spans, Refs::of(checkout).as_ref());
        let file_at = prose.find("@src/review/mod.rs").unwrap();
        let make_at = prose.find("@crates/app/Makefile").unwrap();
        assert_eq!(
            planned.links,
            [
                (0.."@org/sub.group".len(), Target::Url(subgroup)),
                (
                    file_at..file_at + "@src/review/mod.rs".len(),
                    local("src/review/mod.rs")
                ),
                (
                    make_at..make_at + "@crates/app/Makefile".len(),
                    local("crates/app/Makefile")
                ),
            ]
        );

        let cloud = Links::new(Some("bitbucket.org/team/repo".parse().unwrap()), None);
        assert!(cloud.subject("docs.rs/tokio", '#', "12").is_none());
        let accounts = mentions_for("@{abc:123-456}", &cloud);
        assert!(cloud.is_mention(accounts[0].0, accounts[0].1.as_deref().unwrap()));
        assert_eq!(
            mentions("@Copilot/team", "github.com"),
            [(
                "@Copilot/team",
                Some("https://github.com/orgs/Copilot/teams/team".into())
            )]
        );
        assert_eq!(
            reference_meta_for(&actual[2], "See follow-up", None, Some(app.forge_routing())),
            (SidebarIcon::PullRequest, Some("a/b/c!8".into()))
        );
    }

    #[test]
    fn inline_styles_become_spans() {
        let blocks = parse("Use `epoch` here, **not** there.");
        assert_eq!(
            blocks,
            vec![Block::Paragraph(vec![
                plain("Use "),
                Span {
                    text: "epoch".into(),
                    code: true,
                    ..Default::default()
                },
                plain(" here, "),
                Span {
                    text: "not".into(),
                    bold: true,
                    ..Default::default()
                },
                plain(" there."),
            ])]
        );
    }

    #[test]
    fn lists_headings_and_code_are_their_own_blocks() {
        let blocks = parse(
            "## Why\n\n1. first\n2. second\n\n- bullet\n\n```rust\nlet a = 1;\n```\n\n> note",
        );
        assert_eq!(
            blocks[0],
            Block::Heading {
                level: 2,
                spans: vec![plain("Why")]
            }
        );
        assert_eq!(
            blocks[1],
            Block::List {
                start: Some(1),
                tight: true,
                items: vec![item("first"), item("second")]
            }
        );
        assert_eq!(
            blocks[2],
            Block::List {
                start: None,
                tight: true,
                items: vec![item("bullet")]
            }
        );
        assert_eq!(
            blocks[3],
            Block::Code {
                lang: Some("rust".into()),
                text: "let a = 1;".into()
            }
        );
        assert_eq!(
            blocks[4],
            Block::Quote {
                alert: None,
                blocks: vec![paragraph("note")]
            }
        );
    }

    /// The TeX of each formula in `spans`, and whether it is display math.
    fn formulas(spans: &[Span]) -> Vec<(String, bool)> {
        spans
            .iter()
            .filter_map(|s| Some((s.math.as_ref()?.source.clone(), s.math.as_ref()?.display)))
            .collect()
    }

    #[test]
    fn dollars_around_tex_are_a_formula_in_the_line() {
        let Block::Paragraph(spans) = &parse("I pay $O(memtablesize)$ in that case.")[0] else {
            panic!()
        };
        assert_eq!(
            formulas(spans),
            vec![("O(memtablesize)".to_string(), false)]
        );
        assert_eq!(spans[0].text, "I pay ");
        assert_eq!(spans[2].text, " in that case.");
        // GitHub's other spelling is the same formula.
        let Block::Paragraph(spans) = &parse("so $`a+b`$ here")[0] else {
            panic!()
        };
        assert_eq!(formulas(spans), vec![("a+b".to_string(), false)]);
    }

    #[test]
    fn prices_are_not_math() {
        assert_eq!(
            parse("costs $5 and $10 total"),
            vec![paragraph("costs $5 and $10 total")]
        );
        assert_eq!(parse("a $ b $ c"), vec![paragraph("a $ b $ c")]);
        assert_eq!(parse(r"escaped \$x\$"), vec![paragraph("escaped $x$")]);
        assert_eq!(
            spans_of("`$x$` in code"),
            vec![
                Span {
                    text: "$x$".into(),
                    code: true,
                    ..Default::default()
                },
                plain(" in code")
            ]
        );
    }

    #[test]
    fn tex_that_cannot_be_set_is_shown_as_code() {
        assert_eq!(
            spans_of(r"see $\nosuch{x}$ here"),
            vec![
                plain("see "),
                Span {
                    text: r"\nosuch{x}".into(),
                    code: true,
                    ..Default::default()
                },
                plain(" here"),
            ]
        );
    }

    #[test]
    fn display_math_is_a_block_of_its_own_from_dollars_or_a_fence() {
        let blocks = parse("Before $$\\sum_i x_i$$ after\n\n$$\nx = 1\n$$\n\n```math\ny^2\n```");
        let shown: Vec<String> = blocks
            .iter()
            .map(|b| match b {
                Block::Paragraph(spans) => format!(
                    "p:{}",
                    spans.iter().map(|s| s.text.as_str()).collect::<String>()
                ),
                Block::Math(f) => format!("m:{}:{}", f.source, f.display),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(
            shown,
            vec![
                "p:Before",
                "m:\\sum_i x_i:true",
                "p:after",
                "m:x = 1:true",
                "m:y^2:true"
            ]
        );
        // A fence of math that cannot be set is the code it is.
        assert_eq!(
            parse("```math\n\\nosuch\n```"),
            vec![Block::Code {
                lang: Some("math".into()),
                text: "\\nosuch".into()
            }]
        );
    }

    #[test]
    fn a_formula_takes_no_text_and_a_box_its_place() {
        let spans = spans_of("pay $O(n)$ for [it](https://x.dev) now");
        let (text, links, _) = laid(&spans);
        assert_eq!(text, "pay  for it now");
        // The link's range is in the text the line holds.
        assert_eq!(links.len(), 1);
        assert_eq!(&text[links[0].0.clone()], "it");
        let plan = plan(&spans, None);
        let (_, attrs, _, _, formulas, _) = layout(
            &spans,
            14.0,
            theme::weight_body(),
            theme::fg,
            prose_leading(),
            plan.links,
            None,
        );
        assert_eq!(formulas.len(), 1);
        assert_eq!(formulas[0].index, 4);
        let boxes = attrs.inline_boxes();
        assert_eq!(boxes.len(), 1);
        assert_eq!((boxes[0].id, boxes[0].index), (0, 4));
        let (width, height, _) = formulas[0].formula.size_at(f64::from(14.0 * math::SCALE));
        assert!((f64::from(boxes[0].width) - width).abs() < 0.01);
        assert!((f64::from(boxes[0].height) - height).abs() < 0.01);
    }

    #[test]
    fn a_newline_inside_a_paragraph_is_kept_as_a_line_break() {
        assert_eq!(parse("one\ntwo"), vec![paragraph("one\ntwo")]);
    }

    #[test]
    fn agent_prose_reflows_around_links_and_keeps_explicit_breaks_and_references() {
        let blocks = parse_body(
            "See\n[builder.rs](src/builder.rs)\nfor details.  \nNext\\\nline<br>here.\n\n\
             More\ntext.\n[Source](https://example.com)",
            &Links::new(None, None),
            &[],
            BodyKind::Agent,
        );
        let [Block::Paragraph(first), Block::Paragraph(second), Block::References(refs)] =
            blocks.as_slice()
        else {
            panic!("{blocks:?}");
        };
        let (text, links, _) = laid(first);
        assert_eq!(text, "See builder.rs for details.\nNext\nline\nhere.");
        assert_eq!(links, [(4..14, Target::Url("src/builder.rs".into()))]);
        assert_eq!(laid(second).0, "More text.");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].title, "Source");
    }

    #[test]
    fn a_link_an_agent_wrapped_onto_the_last_line_stays_in_its_sentence() {
        let agent = |text: &str| parse_body(text, &Links::new(None, None), &[], BodyKind::Agent);
        let blocks = agent("Intro.\n\nDefined in\n[builder.rs](src/builder.rs)");
        let [Block::Paragraph(_), Block::Paragraph(last)] = blocks.as_slice() else {
            panic!("{blocks:?}");
        };
        assert_eq!(laid(last).0, "Defined in builder.rs");

        // A `<br>` has made the break; the newline after it adds no space.
        let blocks = agent("one<br>\ntwo  \nthree");
        let [Block::Paragraph(only)] = blocks.as_slice() else {
            panic!("{blocks:?}");
        };
        assert_eq!(laid(only).0, "one\ntwo\nthree");
    }

    #[test]
    fn task_items_carry_their_box_whether_tight_or_loose() {
        let tight = parse("- [ ] todo\n- [x] done\n- plain");
        assert_eq!(
            tight,
            vec![Block::List {
                start: None,
                tight: true,
                items: vec![
                    Item {
                        checked: Some(false),
                        blocks: vec![paragraph("todo")]
                    },
                    Item {
                        checked: Some(true),
                        blocks: vec![paragraph("done")]
                    },
                    item("plain"),
                ],
            }]
        );
        let loose = parse("- [ ] todo\n\n- [x] done");
        assert_eq!(
            loose,
            vec![Block::List {
                start: None,
                tight: false,
                items: vec![
                    Item {
                        checked: Some(false),
                        blocks: vec![paragraph("todo")]
                    },
                    Item {
                        checked: Some(true),
                        blocks: vec![paragraph("done")]
                    },
                ],
            }]
        );
    }

    #[test]
    fn the_pr_template_checklist_parses_as_tasks_with_inline_code() {
        let blocks =
            parse("## Checklist\n\n- [ ] Small, scoped PR\n- [ ] Ran `cargo fmt`\n\nThank you!");
        let Block::List { items, .. } = &blocks[1] else {
            panic!("{blocks:?}")
        };
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].checked, Some(false));
        assert_eq!(
            items[1].blocks,
            vec![Block::Paragraph(vec![
                plain("Ran "),
                Span {
                    text: "cargo fmt".into(),
                    code: true,
                    ..Default::default()
                },
            ])]
        );
        assert_eq!(blocks[2], paragraph("Thank you!"));
    }

    #[test]
    fn a_tight_item_that_opens_with_a_style_keeps_it() {
        // "- **Label**: text" is the commonest line in a PR description,
        // and a tight item's text arrives without a paragraph around it.
        let blocks = parse("- **Fix**: thing\n- ~~gone~~ two\n- ![](i.png)");
        let Block::List { items, tight, .. } = &blocks[0] else {
            panic!("{blocks:?}")
        };
        assert!(tight);
        assert_eq!(
            items[0].blocks,
            vec![Block::Paragraph(vec![
                Span {
                    text: "Fix".into(),
                    bold: true,
                    ..Default::default()
                },
                plain(": thing"),
            ])]
        );
        assert_eq!(
            items[1].blocks,
            vec![Block::Paragraph(vec![
                Span {
                    text: "gone".into(),
                    strike: true,
                    ..Default::default()
                },
                plain(" two"),
            ])]
        );
        assert_eq!(
            items[2].blocks,
            vec![Block::Paragraph(vec![Span {
                text: "i.png".into(),
                link: Some("i.png".into()),
                ..Default::default()
            }])]
        );
    }

    #[test]
    fn a_task_item_keeps_its_box_over_a_nested_list() {
        let blocks = parse("- [ ] outer\n  - plain\n  - [x] inner\n- [x] next");
        let Block::List { items, .. } = &blocks[0] else {
            panic!("{blocks:?}")
        };
        assert_eq!(items[0].checked, Some(false));
        assert_eq!(items[1].checked, Some(true));
        let Block::List { items: inner, .. } = &items[0].blocks[1] else {
            panic!("{blocks:?}")
        };
        assert_eq!(inner[0].checked, None);
        assert_eq!(inner[1].checked, Some(true));
    }

    #[test]
    fn a_quote_inside_a_tight_item_leaves_the_list_tight() {
        let blocks = parse("- a\n  > q\n- b");
        let Block::List { tight, items, .. } = &blocks[0] else {
            panic!("{blocks:?}")
        };
        assert!(tight, "{blocks:?}");
        assert_eq!(
            items[0].blocks[1],
            Block::Quote {
                alert: None,
                blocks: vec![paragraph("q")]
            }
        );
    }

    #[test]
    fn bare_addresses_are_linked_as_github_links_them() {
        assert_eq!(
            parse("see https://example.com/a_(b), then www.example.org. Not [https://x.y](https://x.y) twice."),
            vec![Block::Paragraph(vec![
                plain("see "),
                Span { text: "https://example.com/a_(b)".into(), inferred: true, link: Some("https://example.com/a_(b)".into()), ..Default::default() },
                plain(", then "),
                Span { text: "www.example.org".into(), inferred: true, link: Some("http://www.example.org".into()), ..Default::default() },
                plain(". Not "),
                Span { text: "https://x.y".into(), link: Some("https://x.y".into()), ..Default::default() },
                plain(" twice."),
            ])]
        );
        assert_eq!(
            autolink("(https://a.b/c) https://x.com/?q=1&amp; foo.com ahttps://x.com https://x/."),
            vec![
                ("(", false),
                ("https://a.b/c", true),
                (") ", false),
                ("https://x.com/?q=1", true),
                ("&amp; foo.com ahttps://x.com https://x/.", false),
            ]
        );
        // A bare `www.` is prose, not an address.
        for text in [
            "strip the www. prefix",
            "see www.",
            "(www.)",
            "www..",
            "www.,",
        ] {
            assert_eq!(autolink(text), vec![(text, false)], "{text}");
        }
        assert_eq!(superscript(12), "\u{b9}\u{b2}");
    }

    #[test]
    fn issue_references_link_to_github_as_github_links_them() {
        let issue = |text: &str, url: &str| Span {
            inferred: true,
            text: text.into(),
            link: Some(url.into()),
            ..Default::default()
        };
        assert_eq!(
            parse_in(
                "Fixes #2118 (and slatedb/slatedb#7).",
                Some("criccomini/perch")
            ),
            vec![Block::Paragraph(vec![
                plain("Fixes "),
                issue("#2118", "https://github.com/criccomini/perch/issues/2118"),
                plain(" (and "),
                issue(
                    "slatedb/slatedb#7",
                    "https://github.com/slatedb/slatedb/issues/7"
                ),
                plain(")."),
            ])]
        );
        assert_eq!(
            parse_in("#1 and o/r#2", None),
            vec![Block::Paragraph(vec![
                plain("#1 and "),
                issue("o/r#2", "https://github.com/o/r/issues/2")
            ])]
        );
        assert_eq!(
            parse_in("#1 and o/r#2", Some("local/perch")),
            vec![Block::Paragraph(vec![
                plain("#1 and "),
                issue("o/r#2", "https://github.com/o/r/issues/2")
            ])]
        );
        let linked = |text: &str| -> Vec<String> {
            issue_refs(text, Some(&"o/r".parse().unwrap()))
                .into_iter()
                .filter(|(_, l)| l.is_some())
                .map(|(t, _)| t.to_string())
                .collect()
        };
        assert_eq!(linked("#1, #22: #3."), vec!["#1", "#22", "#3"]);
        assert_eq!(
            linked("x!#12 Fixes:owner/repo#34"),
            ["#12", "owner/repo#34"]
        );
        assert!(linked("a#1 #1a #0 # #x x/y/z#1 &#1 #1_ o/r/#1 é#1 /#1 -#1").is_empty());
        assert_eq!(
            linked("(#4) [#5] \"#6\" *#7*"),
            vec!["#4", "#5", "#6", "#7"]
        );
        // Not inside a link, a code span or an address.
        assert_eq!(
            parse_in("[#1](https://x.y) `#2` https://x.y/#3", Some("o/r")),
            vec![Block::Paragraph(vec![
                Span {
                    text: "#1".into(),
                    link: Some("https://x.y".into()),
                    ..Default::default()
                },
                plain(" "),
                Span {
                    text: "#2".into(),
                    code: true,
                    ..Default::default()
                },
                plain(" "),
                Span {
                    text: "https://x.y/#3".into(),
                    inferred: true,
                    link: Some("https://x.y/#3".into()),
                    ..Default::default()
                },
            ])]
        );
    }

    #[test]
    fn shortcodes_are_drawn_as_their_emoji_but_not_in_code_or_an_address() {
        assert_eq!(
            parse_in(
                "Ship it :rocket: [:tada:](https://x.y) `:fire:` https://x.y/:fire:/a",
                Some("o/r")
            ),
            vec![Block::Paragraph(vec![
                plain("Ship it 🚀 "),
                Span {
                    text: "🎉".into(),
                    link: Some("https://x.y".into()),
                    ..Default::default()
                },
                plain(" "),
                Span {
                    text: ":fire:".into(),
                    code: true,
                    ..Default::default()
                },
                plain(" "),
                Span {
                    text: "https://x.y/:fire:/a".into(),
                    inferred: true,
                    link: Some("https://x.y/:fire:/a".into()),
                    ..Default::default()
                },
            ])]
        );
    }

    #[test]
    fn mentions_link_to_the_person_as_github_links_them() {
        let person = |text: &str, url: &str| Span {
            inferred: true,
            text: text.into(),
            link: Some(url.into()),
            ..Default::default()
        };
        assert_eq!(
            parse_in(
                "@Barre @rodesai WDYT? cc @slatedb/core.",
                Some("slatedb/slatedb")
            ),
            vec![Block::Paragraph(vec![
                person("@Barre", "https://github.com/Barre"),
                plain(" "),
                person("@rodesai", "https://github.com/rodesai"),
                plain(" WDYT? cc "),
                person(
                    "@slatedb/core",
                    "https://github.com/orgs/slatedb/teams/core"
                ),
                plain("."),
            ])]
        );
        // Only where GitHub would read it: an agent's `@path` is a file.
        for repo in [None, Some("local/perch")] {
            assert_eq!(
                parse_in("@a", repo),
                vec![Block::Paragraph(vec![plain("@a")])]
            );
        }
        let linked = |text: &str| -> Vec<String> {
            mentions(text, "github.com")
                .into_iter()
                .filter(|(_, l)| l.is_some())
                .map(|(t, _)| t.to_string())
                .collect()
        };
        assert_eq!(
            linked("@a, (@b-c) \"@d\" @e... @f!"),
            vec!["@a", "@b-c", "@d", "@e", "@f"]
        );
        assert!(linked("a@b.com @a_b @a.b @-a @ @_a x@a @a/ @a/_b @a/b.c").is_empty());
        // Not inside a link or a code span.
        assert_eq!(
            parse_in("[@a](https://x.y) `@b`", Some("o/r")),
            vec![Block::Paragraph(vec![
                Span {
                    text: "@a".into(),
                    link: Some("https://x.y".into()),
                    ..Default::default()
                },
                plain(" "),
                Span {
                    text: "@b".into(),
                    code: true,
                    ..Default::default()
                },
            ])]
        );
    }

    #[test]
    fn a_commit_the_review_knows_links_by_its_sha_as_github_links_one() {
        let fix = format!("89af92ef{}", "0".repeat(32));
        let commit = |text: &str, sha: &str| Span {
            inferred: true,
            text: text.into(),
            code: true,
            link: Some(format!("https://github.com/o/r/commit/{sha}")),
            ..Default::default()
        };
        let commits = [fix.clone()];
        // Cut to seven, in the code font; a word that is only hex, or a
        // SHA no known commit has, is left as written.
        assert_eq!(
            parse_naming(
                "Fixed in 89af92ef. Not deadbee, 89af92e1 or 1234567.",
                Some("o/r"),
                &commits
            ),
            vec![Block::Paragraph(vec![
                plain("Fixed in "),
                commit("89af92e", &fix),
                plain(". Not deadbee, 89af92e1 or 1234567."),
            ])]
        );
        assert_eq!(
            parse_naming(&fix, Some("o/r"), &commits),
            vec![Block::Paragraph(vec![commit("89af92e", &fix)])]
        );
        // Not inside a link, a code span or an address, and not without
        // a repository on GitHub to link to.
        assert_eq!(
            parse_naming(
                "[89af92e](https://x.y) `89af92e` https://x.y/89af92e",
                Some("o/r"),
                &commits
            ),
            vec![Block::Paragraph(vec![
                Span {
                    text: "89af92e".into(),
                    link: Some("https://x.y".into()),
                    ..Default::default()
                },
                plain(" "),
                Span {
                    text: "89af92e".into(),
                    code: true,
                    ..Default::default()
                },
                plain(" "),
                Span {
                    text: "https://x.y/89af92e".into(),
                    inferred: true,
                    link: Some("https://x.y/89af92e".into()),
                    ..Default::default()
                },
            ])]
        );
        for repo in [None, Some("local/perch")] {
            assert_eq!(
                parse_naming("89af92e", repo, &commits),
                vec![Block::Paragraph(vec![plain("89af92e")])]
            );
        }
        // A SHA two commits start with names neither.
        let twin = format!("89af92e{}", "1".repeat(33));
        assert_eq!(named_commit("89af92e", &[fix.clone(), twin.clone()]), None);
        assert_eq!(
            named_commit("89af92e1", &[fix.clone(), twin.clone()]),
            Some(twin.as_str())
        );

        let words = |text: &str| -> Vec<String> {
            sha_words(text)
                .into_iter()
                .map(|w| text[w].to_string())
                .collect()
        };
        assert_eq!(
            words("abc1234, (abc12345) \"abc1234\" abc1234."),
            vec!["abc1234", "abc12345", "abc1234", "abc1234"]
        );
        assert_eq!(words(&"a".repeat(40)).len(), 1);
        assert!(words(&format!(
            "abc123 {} ABC1234 Abc1234 xabc1234 abc1234x abc1234_",
            "a".repeat(41)
        ))
        .is_empty());
        assert!(words(
            "#abc1234 @abc1234 a/abc1234 &abc1234 v1.abc1234 fix-abc1234 abc1234-dirty éabc1234"
        )
        .is_empty());
    }

    #[test]
    fn issue_addresses_read_as_references_as_github_writes_them() {
        let issue = |text: &str, url: &str| Span {
            text: text.into(),
            link: Some(url.into()),
            ..Default::default()
        };
        let here = "https://github.com/slatedb/slatedb/issues/2097";
        let there = "https://github.com/o/r/pull/5#issuecomment-9";
        assert_eq!(
            parse_in(
                &format!("Fixes {here}, see {there}. Also <{here}>."),
                Some("slatedb/slatedb")
            ),
            vec![Block::Paragraph(vec![
                plain("Fixes "),
                issue("#2097", here),
                plain(", see "),
                issue("o/r#5 (comment)", there),
                plain(". Also "),
                issue("#2097", here),
                plain("."),
            ])]
        );
        assert_eq!(
            issue_address(here, None).as_deref(),
            Some("slatedb/slatedb#2097")
        );
        assert_eq!(
            issue_address(here, Some(&"SlateDB/SlateDB".parse().unwrap())).as_deref(),
            Some("#2097")
        );
        for url in [
            "https://github.com/o/r/issues",
            "https://github.com/o/r/issues/1/",
            "https://github.com/o/r/pull/1/files",
            "https://github.com/o/r/issues/01",
            "https://github.com/o/r/issues/1#top",
            "https://github.com/o/r/blob/main/x",
            "https://example.com/o/r/issues/1",
        ] {
            assert_eq!(
                issue_address(url, Some(&"o/r".parse().unwrap())),
                None,
                "{url}"
            );
        }
        // A link with text of its own keeps it.
        assert_eq!(
            parse_in(&format!("[the bug]({here})"), Some("slatedb/slatedb")),
            vec![Block::Paragraph(vec![issue("the bug", here)])]
        );
    }

    #[test]
    fn nested_lists_sit_inside_their_item() {
        let blocks = parse("1. a\n   - b\n   - c\n2. d");
        assert_eq!(
            blocks,
            vec![Block::List {
                start: Some(1),
                tight: true,
                items: vec![
                    Item {
                        checked: None,
                        blocks: vec![
                            paragraph("a"),
                            Block::List {
                                start: None,
                                tight: true,
                                items: vec![item("b"), item("c")]
                            },
                        ],
                    },
                    item("d"),
                ],
            }]
        );
    }

    #[test]
    fn a_loose_inner_list_does_not_loosen_the_outer() {
        let blocks = parse("- a\n  - b\n\n  - c\n- d");
        let Block::List { tight, items, .. } = &blocks[0] else {
            panic!("{blocks:?}")
        };
        assert!(tight, "{blocks:?}");
        let Block::List {
            tight: inner_tight, ..
        } = &items[0].blocks[1]
        else {
            panic!("{blocks:?}")
        };
        assert!(!inner_tight, "{blocks:?}");
    }

    #[test]
    fn ordered_lists_keep_their_start() {
        let blocks = parse("3. c\n4. d");
        assert_eq!(
            blocks[0],
            Block::List {
                start: Some(3),
                tight: true,
                items: vec![item("c"), item("d")]
            }
        );
    }

    #[test]
    fn tables_keep_their_alignment_and_pad_short_rows() {
        let blocks = parse("| h1 | h2 |\n|:---|---:|\n| **a** | b |\n| c |");
        assert_eq!(
            blocks,
            vec![Block::Table {
                align: vec![Align::Left, Align::Right],
                head: vec![vec![plain("h1")], vec![plain("h2")]],
                rows: vec![
                    vec![
                        vec![Span {
                            text: "a".into(),
                            bold: true,
                            ..Default::default()
                        }],
                        vec![plain("b")]
                    ],
                    vec![vec![plain("c")], vec![]],
                ],
            }]
        );
    }

    #[test]
    fn quotes_hold_every_paragraph_and_alerts_know_their_kind() {
        let blocks = parse("> [!WARNING]\n> careful\n\n> two\n>\n> paras");
        assert_eq!(
            blocks,
            vec![
                Block::Quote {
                    alert: Some(Alert::Warning),
                    blocks: vec![paragraph("careful")]
                },
                Block::Quote {
                    alert: None,
                    blocks: vec![paragraph("two"), paragraph("paras")]
                },
            ]
        );
    }

    #[test]
    fn strikethrough_and_rules_and_heading_levels() {
        let blocks = parse("~~gone~~ text\n\n---\n\n# H1\n###### H6");
        assert_eq!(
            blocks,
            vec![
                Block::Paragraph(vec![
                    Span {
                        text: "gone".into(),
                        strike: true,
                        ..Default::default()
                    },
                    plain(" text"),
                ]),
                Block::Rule,
                Block::Heading {
                    level: 1,
                    spans: vec![plain("H1")]
                },
                Block::Heading {
                    level: 6,
                    spans: vec![plain("H6")]
                },
            ]
        );
    }

    #[test]
    fn footnotes_are_numbered_by_first_reference_and_gathered_at_the_end() {
        let blocks = parse(
            "[^b]: bee\n\nfirst[^a] then[^b] again[^a] and[^none]\n\n[^a]: ay\n\n[^unused]: never",
        );
        assert_eq!(
            blocks,
            vec![
                Block::Paragraph(vec![
                    plain("first"),
                    Span {
                        text: "\u{b9}".into(),
                        footnote: true,
                        ..Default::default()
                    },
                    plain(" then"),
                    Span {
                        text: "\u{b2}".into(),
                        footnote: true,
                        ..Default::default()
                    },
                    plain(" again"),
                    Span {
                        text: "\u{b9}".into(),
                        footnote: true,
                        ..Default::default()
                    },
                    plain(" and[^none]"),
                ]),
                Block::Footnotes(vec![vec![paragraph("ay")], vec![paragraph("bee")]]),
            ]
        );
    }

    #[test]
    fn link_only_footnotes_become_citations_and_prose_footnotes_stay_footnotes() {
        let pr = "https://github.com/slatedb/slatedb/pull/1234";
        let discord = "https://discord.com/channels/1/2/3";
        let blocks = parse(&format!(
            "First claim.[^1] Aside.[^note] Second claim.[^2] Again.[^1]\n\n\
             [^1]: [Writer cleanup]({pr})\n\
             [^note]: Real prose footnote.\n\
             [^2]: [Discord thread]({discord})"
        ));
        assert_eq!(
            blocks,
            vec![
                Block::Paragraph(vec![
                    plain("First claim."),
                    Span {
                        text: "1".into(),
                        link: Some(pr.into()),
                        citation: Some(1),
                        ..Default::default()
                    },
                    plain(" Aside."),
                    Span {
                        text: "\u{b9}".into(),
                        footnote: true,
                        ..Default::default()
                    },
                    plain(" Second claim."),
                    Span {
                        text: "2".into(),
                        link: Some(discord.into()),
                        citation: Some(2),
                        ..Default::default()
                    },
                    plain(" Again."),
                    Span {
                        text: "1".into(),
                        link: Some(pr.into()),
                        citation: Some(1),
                        ..Default::default()
                    },
                ]),
                Block::Footnotes(vec![vec![paragraph("Real prose footnote.")]]),
                Block::References(vec![
                    Reference {
                        number: Some(1),
                        title: "Writer cleanup".into(),
                        url: pr.into(),
                    },
                    Reference {
                        number: Some(2),
                        title: "Discord thread".into(),
                        url: discord.into(),
                    },
                ]),
            ]
        );
    }

    #[test]
    fn trailing_links_are_lifted_into_uncited_reference_rows() {
        let pr = "https://github.com/slatedb/slatedb/pull/1234";
        let discord = "https://discord.com/channels/1/2/3";
        let expected_refs = Block::References(vec![
            Reference {
                number: None,
                title: "Writer cleanup".into(),
                url: pr.into(),
            },
            Reference {
                number: None,
                title: "Discord thread".into(),
                url: discord.into(),
            },
        ]);

        // Trailing run in the last paragraph separated by middle dot.
        let same_line = parse(&format!(
            "The PR surfaces the error. [Writer cleanup]({pr}) \u{b7} [Discord thread]({discord})"
        ));
        assert_eq!(
            same_line,
            vec![
                paragraph("The PR surfaces the error."),
                expected_refs.clone()
            ]
        );

        // Soft break before a final line of links.
        let final_line = parse(&format!(
            "The PR surfaces the error.\n[Writer cleanup]({pr}) \u{b7} [Discord thread]({discord})"
        ));
        assert_eq!(
            final_line,
            vec![
                paragraph("The PR surfaces the error."),
                expected_refs.clone()
            ]
        );

        // Separate trailing paragraph, optionally prefixed `Sources:`.
        let sep_para = parse(&format!(
            "The PR surfaces the error.\n\n**Sources:** [Writer cleanup]({pr}) | [Discord thread]({discord})"
        ));
        assert_eq!(
            sep_para,
            vec![
                paragraph("The PR surfaces the error."),
                expected_refs.clone()
            ]
        );

        // Trailing bullet list under a `## Sources` heading.
        let bullet_list = parse(&format!(
            "The PR surfaces the error.\n\n## Sources\n\n- [Writer cleanup]({pr})\n- [Discord thread]({discord})"
        ));
        assert_eq!(
            bullet_list,
            vec![
                paragraph("The PR surfaces the error."),
                expected_refs.clone()
            ]
        );

        // Cited footnote and uncited trailing link coexist in one References block.
        let mixed = parse(&format!(
            "Claim one.[^1]\n[Discord thread]({discord})\n\n[^1]: [Writer cleanup]({pr})"
        ));
        assert_eq!(
            mixed,
            vec![
                Block::Paragraph(vec![
                    plain("Claim one."),
                    Span {
                        text: "1".into(),
                        link: Some(pr.into()),
                        citation: Some(1),
                        ..Default::default()
                    },
                ]),
                Block::References(vec![
                    Reference {
                        number: Some(1),
                        title: "Writer cleanup".into(),
                        url: pr.into(),
                    },
                    Reference {
                        number: None,
                        title: "Discord thread".into(),
                        url: discord.into(),
                    },
                ]),
            ]
        );
    }

    #[test]
    fn inline_prose_links_mentions_and_unrelated_lists_stay_inline() {
        let a = "https://example.com/a";
        let b = "https://example.com/b";
        for text in [
            format!("See [the docs]({a}) for more."),
            format!("Check [the docs]({a})."),
            format!("Fixed in [PR 1]({a}) and [PR 2]({b})."),
            format!("[the docs]({a})"),
            format!("## Related\n\n- [One]({a})\n- [Two]({b})"),
            format!("Summary.\n\n- [x] [One]({a})\n- [ ] [Two]({b})"),
        ] {
            let blocks = parse(&text);
            assert!(
                !blocks.iter().any(|b| matches!(b, Block::References(_))),
                "should not lift references from {text:?}: {blocks:?}"
            );
        }

        // Trailing @mentions must stay inline prose, not become reference rows.
        let mentions = parse_in("Looks good!\n\n@alice, @bob", Some("acme/repo"));
        assert!(
            !mentions.iter().any(|b| matches!(b, Block::References(_))),
            "{mentions:?}"
        );
    }

    #[test]
    fn finding_messages_render_footnote_citations_and_trailing_references_past_footers() {
        let discord = "https://discord.com/channels/1/2/3";
        let pr = "https://github.com/slatedb/slatedb/pull/1234";

        // 1. Footnote definitions inside a finding with Category/Verdict and `_Reported by ..._`,
        //    including a citation marker inside the bold title.
        let footnoted = format!(
            "**High \u{b7} Missing flush on close[^1]**\n\n\
             Failure scenario: Buffered writes are lost.[^2]\n\n\
             [^1]: [Discord discussion]({discord})\n\
             [^2]: [Writer cleanup]({pr})\n\n\
             Category: correctness \u{b7} Verdict: confirmed\n\n\
             _Reported by Claude Fable._"
        );
        let blocks = parse(&footnoted);
        assert_eq!(
            blocks,
            vec![
                Block::Paragraph(vec![
                    Span {
                        text: "High \u{b7} Missing flush on close".into(),
                        bold: true,
                        ..Default::default()
                    },
                    Span {
                        text: "1".into(),
                        link: Some(discord.into()),
                        citation: Some(1),
                        ..Default::default()
                    },
                ]),
                Block::Paragraph(vec![
                    plain("Failure scenario: Buffered writes are lost."),
                    Span {
                        text: "2".into(),
                        link: Some(pr.into()),
                        citation: Some(2),
                        ..Default::default()
                    },
                ]),
                paragraph("Category: correctness \u{b7} Verdict: confirmed"),
                Block::Paragraph(vec![Span {
                    text: "Reported by Claude Fable.".into(),
                    italic: true,
                    ..Default::default()
                }]),
                Block::References(vec![
                    Reference {
                        number: Some(1),
                        title: "Discord discussion".into(),
                        url: discord.into(),
                    },
                    Reference {
                        number: Some(2),
                        title: "Writer cleanup".into(),
                        url: pr.into(),
                    },
                ]),
            ]
        );

        // 2. Trailing `Sources:` list before Category/Verdict and `_Reported by ..._` still lifts.
        let with_sources = format!(
            "**High \u{b7} Missing flush on close**\n\n\
             Failure scenario: Buffered writes are lost.\n\n\
             Sources:\n\
             - [Discord discussion]({discord})\n\
             - [Writer cleanup]({pr})\n\n\
             Category: correctness \u{b7} Verdict: confirmed\n\n\
             _Reported by Claude Fable._"
        );
        let blocks = parse(&with_sources);
        assert_eq!(
            blocks,
            vec![
                Block::Paragraph(vec![Span {
                    text: "High \u{b7} Missing flush on close".into(),
                    bold: true,
                    ..Default::default()
                }]),
                paragraph("Failure scenario: Buffered writes are lost."),
                paragraph("Category: correctness \u{b7} Verdict: confirmed"),
                Block::Paragraph(vec![Span {
                    text: "Reported by Claude Fable.".into(),
                    italic: true,
                    ..Default::default()
                }]),
                Block::References(vec![
                    Reference {
                        number: None,
                        title: "Discord discussion".into(),
                        url: discord.into(),
                    },
                    Reference {
                        number: None,
                        title: "Writer cleanup".into(),
                        url: pr.into(),
                    },
                ]),
            ]
        );

        // 3. Trailing middle-dot link line before `_Reported by ..._` lifts too.
        let trailing_line = format!(
            "**High \u{b7} Missing flush on close**\n\n\
             Buffered writes are lost.\n\
             [Discord discussion]({discord}) \u{b7} [Writer cleanup]({pr})\n\n\
             _Reported by Codex._"
        );
        let blocks = parse(&trailing_line);
        assert_eq!(
            blocks.last(),
            Some(&Block::References(vec![
                Reference {
                    number: None,
                    title: "Discord discussion".into(),
                    url: discord.into(),
                },
                Reference {
                    number: None,
                    title: "Writer cleanup".into(),
                    url: pr.into(),
                },
            ]))
        );
        assert_eq!(blocks.len(), 4);

        // 4. Draft finding without `_Reported by ..._` still lifts past `Category: ...`.
        let draft = format!(
            "**High \u{b7} Missing flush on close**\n\n\
             Failure scenario: Buffered writes are lost.\n\n\
             [Discord discussion]({discord}) \u{b7} [Writer cleanup]({pr})\n\n\
             Category: correctness \u{b7} Verdict: confirmed"
        );
        let blocks = parse(&draft);
        assert_eq!(blocks.len(), 4);
        assert!(matches!(blocks.last(), Some(Block::References(_))));
    }

    #[test]
    fn reference_meta_recognises_destinations() {
        assert_eq!(
            reference_meta(
                "https://github.com/slatedb/slatedb/pull/1234",
                "Writer cleanup",
                None
            ),
            (
                SidebarIcon::PullRequest,
                Some("slatedb/slatedb#1234".into())
            )
        );
        // When the title already equals the shorthand, omit the duplicate label.
        assert_eq!(
            reference_meta(
                "https://github.com/slatedb/slatedb/pull/1234",
                "slatedb/slatedb#1234",
                None
            ),
            (SidebarIcon::PullRequest, None)
        );
        assert_eq!(
            reference_meta(
                "https://github.com/slatedb/slatedb/issues/42",
                "Shutdown bug",
                None
            ),
            (SidebarIcon::Issue, Some("slatedb/slatedb#42".into()))
        );
        assert_eq!(
            reference_meta(
                "https://github.com/slatedb/slatedb/commit/89af92ef12345678",
                "Flush on close",
                None
            ),
            (SidebarIcon::Branch, Some("slatedb/slatedb@89af92e".into()))
        );
        assert_eq!(
            reference_meta(
                "https://discord.com/channels/1/2/3",
                "Earlier Discord discussion",
                None
            ),
            (SidebarIcon::Comment, Some("discord.com".into()))
        );
        assert_eq!(
            reference_meta("https://www.docs.rs/tokio/latest", "Tokio docs", None),
            (SidebarIcon::Link, Some("docs.rs".into()))
        );
    }

    #[test]
    fn html_comments_vanish_and_tags_leave_their_text() {
        let blocks = parse(
            "<!-- Thanks for the PR! -->\n\n<details>\n<summary>More</summary>\n\ninside\n\n</details>\n\nline<br>break <kbd>Ctrl</kbd> &amp; <img src=\"x.png\" alt=\"pic\">",
        );
        assert_eq!(
            blocks,
            vec![
                Block::Details {
                    summary: vec![plain("More")],
                    blocks: vec![paragraph("inside")]
                },
                Block::Paragraph(vec![
                    plain("line\nbreak Ctrl & "),
                    Span {
                        text: "pic".into(),
                        link: Some("x.png".into()),
                        ..Default::default()
                    },
                ]),
            ]
        );
    }

    #[test]
    fn details_fold_their_blocks_under_their_summary() {
        // As Dosu writes a suggested page: a summary with a bold name,
        // then a fence, then the close in a block of its own.
        let blocks = parse(
            "Before\n\n<details>\n<summary>\u{1f4dd} <b>configuration</b></summary>\n\n````diff\n+ a\n````\n</details>\n\nAfter",
        );
        assert_eq!(
            blocks,
            vec![
                paragraph("Before"),
                Block::Details {
                    summary: vec![
                        plain("\u{1f4dd} "),
                        Span {
                            text: "configuration".into(),
                            bold: true,
                            ..Default::default()
                        },
                    ],
                    blocks: vec![Block::Code {
                        lang: Some("diff".into()),
                        text: "+ a".into()
                    }],
                },
                paragraph("After"),
            ]
        );
    }

    #[test]
    fn details_nest_close_inside_their_html_and_name_themselves_when_unsummarised() {
        let blocks = parse(
            "<details><summary>Outer</summary>\n\n<details>\n\n<summary>Inner <code>x</code></summary>\n\n- one\n\n</details>\n</details>\n\n<details>\nraw text\n</details>",
        );
        assert_eq!(
            blocks,
            vec![
                Block::Details {
                    summary: vec![plain("Outer")],
                    blocks: vec![Block::Details {
                        summary: vec![
                            plain("Inner "),
                            Span {
                                text: "x".into(),
                                code: true,
                                ..Default::default()
                            },
                        ],
                        blocks: vec![Block::List {
                            start: None,
                            tight: true,
                            items: vec![item("one")]
                        }],
                    }],
                },
                Block::Details {
                    summary: vec![plain("Details")],
                    blocks: vec![paragraph("raw text")]
                },
            ]
        );
    }

    #[test]
    fn details_left_open_end_with_their_container_and_a_stray_close_vanishes() {
        let blocks = parse("> <details><summary>S</summary>\n>\n> quoted\n\nafter\n\n</details>");
        assert_eq!(
            blocks,
            vec![
                Block::Quote {
                    alert: None,
                    blocks: vec![Block::Details {
                        summary: vec![plain("S")],
                        blocks: vec![paragraph("quoted")]
                    }],
                },
                paragraph("after"),
            ]
        );
    }

    #[test]
    fn html_pictures_show_their_alt_text_or_file_name() {
        // GitHub's editor pastes a screenshot as an img tag on a line of
        // its own.
        let blocks = parse("## Screenshots\n\n<img width=\"1052\" alt=\"Screenshot 2024-05-01\" src=\"https://x/assets/abc\">\n\nBefore: <img src=before.png> After: <video src=\"clip.mp4\"></video>");
        assert_eq!(
            blocks[1],
            Block::Image(Image {
                width: Some(1052.0),
                ..image("https://x/assets/abc", "Screenshot 2024-05-01")
            })
        );
        assert_eq!(
            blocks[2],
            Block::Paragraph(vec![
                plain("Before: "),
                Span {
                    text: "before.png".into(),
                    link: Some("before.png".into()),
                    ..Default::default()
                },
                plain(" After: "),
                Span {
                    text: "clip.mp4".into(),
                    link: Some("clip.mp4".into()),
                    ..Default::default()
                },
            ])
        );
        assert_eq!(
            attribute("img alt='single' src=x", "alt").as_deref(),
            Some("single")
        );
        assert_eq!(attribute("img data-alt=\"no\" src=x", "alt"), None);
    }

    #[test]
    fn html_images_are_drawn_where_they_stand_with_the_link_round_them() {
        let blocks = parse(
            "<p align=\"center\">\n  <a href=\"https://x.dev\"><img src=\"https://x/logo.png\" alt=\"Logo\" height=\"80px\"></a>\n  <br>A tagline\n</p>\n\nInline <img alt=\"&quot;q&quot;\" src=\"https://x/a.png?w=1&amp;h=2\" width=\"50%\"> too",
        );
        assert_eq!(
            blocks,
            vec![
                Block::Image(Image {
                    link: Some("https://x.dev".into()),
                    height: Some(80.0),
                    ..image("https://x/logo.png", "Logo")
                }),
                paragraph("A tagline"),
                paragraph("Inline"),
                Block::Image(image("https://x/a.png?w=1&h=2", "\"q\"")),
                paragraph("too"),
            ]
        );
    }

    #[test]
    fn a_picture_is_its_size_or_the_size_its_tag_asks_for() {
        let plain = image("https://x/a.png", "a");
        assert_eq!(shown_size(&plain, (800, 400)), (800.0, 2.0));
        assert_eq!(
            shown_size(
                &Image {
                    width: Some(200.0),
                    ..plain.clone()
                },
                (800, 400)
            ),
            (200.0, 2.0)
        );
        assert_eq!(
            shown_size(
                &Image {
                    height: Some(100.0),
                    ..plain.clone()
                },
                (800, 400)
            ),
            (200.0, 2.0)
        );
        assert_eq!(
            shown_size(
                &Image {
                    width: Some(300.0),
                    height: Some(300.0),
                    ..plain
                },
                (800, 400)
            ),
            (300.0, 1.0)
        );
    }

    #[test]
    fn html_tables_keep_a_gap_between_cells_and_a_bare_less_than_stays() {
        assert_eq!(
            html_text("<table><tr><td>a</td><td>b</td></tr><tr><td>c</td></tr></table>"),
            "a b\nc"
        );
        assert_eq!(
            html_text("<p>1 < 2 &lt; 3 &mdash; &copy; &#x41;</p>"),
            "1 < 2 < 3 \u{2014} \u{a9} A"
        );
    }

    #[test]
    fn an_html_block_of_only_a_comment_draws_nothing() {
        assert_eq!(parse("<!-- a -->\n<!-- b -->"), vec![]);
        assert_eq!(
            html_text("<p align=\"center\">\n  <b>Hi</b> &lt;there&gt;\n</p>"),
            "Hi <there>"
        );
    }

    fn image(src: &str, alt: &str) -> Image {
        Image {
            src: src.into(),
            alt: alt.into(),
            link: None,
            width: None,
            height: None,
        }
    }

    #[test]
    fn images_are_drawn_on_lines_of_their_own_named_by_their_alt_text_or_file_name() {
        assert_eq!(
            parse("See ![a *shot*](http://x/y.png) and\n![](https://x/z.png)"),
            vec![
                paragraph("See"),
                Block::Image(image("http://x/y.png", "a shot")),
                paragraph("and"),
                Block::Image(image("https://x/z.png", "z.png")),
            ]
        );
        // In a link, a click on it goes where the link does.
        assert_eq!(
            parse("[![build](https://ci/badge.png)](https://ci/run)"),
            vec![Block::Image(Image {
                link: Some("https://ci/run".into()),
                ..image("https://ci/badge.png", "build")
            })]
        );
    }

    #[test]
    fn an_image_in_a_cell_or_at_a_relative_address_stays_its_linked_alt_text() {
        let blocks = parse(
            "| a |\n|---|\n| ![shot](https://x/y.png) |\n\
             | [![build](https://x/badge)](https://ci/run) |\n\n![local](docs/a.png) here",
        );
        let Block::Table { rows, .. } = &blocks[0] else {
            panic!("{blocks:?}")
        };
        assert_eq!(rows[0][0].len(), 1);
        assert_eq!(rows[0][0][0].text, "shot");
        assert_eq!(rows[0][0][0].link.as_deref(), Some("https://x/y.png"));
        assert_eq!(rows[1][0][0].link.as_deref(), Some("https://ci/run"));
        assert_eq!(
            blocks[1],
            Block::Paragraph(vec![
                Span {
                    text: "local".into(),
                    link: Some("docs/a.png".into()),
                    ..Default::default()
                },
                plain(" here"),
            ])
        );
    }

    #[test]
    fn nested_bold_closes_once_per_opening() {
        let blocks = parse("**a *b* c**");
        assert_eq!(
            blocks,
            vec![Block::Paragraph(vec![
                Span {
                    text: "a ".into(),
                    bold: true,
                    ..Default::default()
                },
                Span {
                    text: "b".into(),
                    bold: true,
                    italic: true,
                    ..Default::default()
                },
                Span {
                    text: " c".into(),
                    bold: true,
                    ..Default::default()
                },
            ])]
        );
    }

    #[test]
    fn smart_punctuation_and_wikilinks_stay_as_written() {
        assert_eq!(
            parse("\"quoted\" -- [[not a link]]"),
            vec![paragraph("\"quoted\" -- [[not a link]]")]
        );
    }

    #[test]
    fn a_fence_without_a_language_is_plain_and_indented_code_too() {
        let blocks = parse("```\nx\n```\n\n    y\n");
        assert_eq!(
            blocks[0],
            Block::Code {
                lang: None,
                text: "x".into()
            }
        );
        assert_eq!(
            blocks[1],
            Block::Code {
                lang: None,
                text: "y".into()
            }
        );
    }

    /// A suggestion's lines are the fence's as written: a fence holding
    /// one blank line suggests that, not taking the line out, and
    /// trailing blank lines and spaces are kept, as the Suggest button
    /// and github.com read them.
    #[test]
    fn a_suggestion_keeps_its_blank_lines_and_trailing_spaces() {
        let lines = |text: &str| -> Option<Vec<String>> {
            match suggesting(parse(text), Some(perch_core::ForgeKind::GitLab), &|_| None)
                .into_iter()
                .next()?
            {
                Block::Suggestion { lines, .. } => Some(lines),
                _ => None,
            }
        };
        let strs = |l: &[&str]| Some(l.iter().map(|s| s.to_string()).collect());
        assert_eq!(lines("```suggestion\n```"), Some(Vec::new()));
        assert_eq!(lines("```suggestion\n\n```"), strs(&[""]));
        assert_eq!(lines("```suggestion\nfoo\n\n```"), strs(&["foo", ""]));
        assert_eq!(lines("```suggestion\nfoo  \n```"), strs(&["foo  "]));
        // The block keeps the fence as written; drawn as code, it ends
        // where any fence does.
        assert_eq!(
            parse("```suggestion\nfoo\n\n```"),
            vec![Block::Code {
                lang: Some("suggestion".into()),
                text: "foo\n\n".into()
            }]
        );
    }

    #[test]
    fn spans_map_to_byte_ranges_and_strikes_run_together() {
        let spans = vec![
            plain("a "),
            Span {
                text: "b".into(),
                code: true,
                strike: true,
                ..Default::default()
            },
            Span {
                text: "c".into(),
                strike: true,
                ..Default::default()
            },
            plain(" d"),
        ];
        let (text, links, strikes) = laid(&spans);
        assert_eq!(text, "a bc d");
        assert!(links.is_empty());
        assert_eq!(strikes, vec![(2..4, theme::fg())]);
    }

    #[test]
    fn a_struck_link_is_ruled_in_the_link_colour() {
        let spans = vec![
            Span {
                text: "a".into(),
                strike: true,
                ..Default::default()
            },
            Span {
                text: "b".into(),
                strike: true,
                link: Some("https://x".into()),
                ..Default::default()
            },
        ];
        let (_, links, strikes) = laid(&spans);
        assert_eq!(links, vec![(1..2, Target::Url("https://x".into()))]);
        assert_eq!(strikes, vec![(0..1, theme::fg()), (1..2, theme::link())]);
    }

    #[test]
    fn a_link_keeps_its_destination_and_its_byte_range() {
        let blocks =
            parse("See [the **docs**](https://example.com/x) and [more](https://example.com/y).");
        let Block::Paragraph(spans) = &blocks[0] else {
            panic!("{blocks:?}");
        };
        assert_eq!(
            spans[1],
            Span {
                text: "the ".into(),
                link: Some("https://example.com/x".into()),
                ..Default::default()
            }
        );
        assert_eq!(
            spans[2],
            Span {
                text: "docs".into(),
                bold: true,
                link: Some("https://example.com/x".into()),
                ..Default::default()
            }
        );
        let (text, links, _) = laid(spans);
        assert_eq!(text, "See the docs and more.");
        assert_eq!(
            links,
            vec![
                (4..12, Target::Url("https://example.com/x".into())),
                (17..21, Target::Url("https://example.com/y".into())),
            ],
            "one link stays one range across its styles"
        );
    }

    fn spans_of(markdown: &str) -> Vec<Span> {
        match parse(markdown).into_iter().next() {
            Some(Block::Paragraph(spans)) => spans,
            other => panic!("not a paragraph: {other:?}"),
        }
    }

    fn local(tip: &str) -> Target {
        Target::Local {
            tip: tip.into(),
            open: std::rc::Rc::new(|| {}),
            link: None,
            preview: None,
        }
    }

    #[test]
    fn code_that_names_a_file_links_to_it_and_an_address_stays_one() {
        let state = crate::review::code_refs::review_of(&["src/manifest.rs", "README.md"]);
        let spans = spans_of(
            "See `manifest.rs:2`, [the readme](README.md#L3), [x](https://x.y) and `src/nope.rs`.",
        );
        let planned = plan(&spans, Refs::of(state).as_ref());
        assert_eq!(
            planned.links,
            vec![
                (4..17, local("src/manifest.rs:2")),
                (19..29, local("README.md:3")),
                (31..32, Target::Url("https://x.y".into())),
            ]
        );
        assert!(planned.names.is_empty(), "a path is not a name");
        // Without a review there is nothing to look in: the links are
        // their addresses, and the code is code.
        assert_eq!(
            plan(&spans, None).links,
            vec![
                (19..29, Target::Url("README.md#L3".into())),
                (31..32, Target::Url("https://x.y".into())),
            ]
        );
        // A name in a code span waits on its answer, where it starts.
        let named = plan(
            &spans_of("The `Manifest::load()` call"),
            Refs::of(state).as_ref(),
        );
        assert!(named.links.is_empty());
        assert_eq!(named.names.len(), 1);
        assert_eq!(named.names[0].0, 4);
        assert_eq!(named.names[0].1.text, "Manifest::load()");
    }

    #[test]
    fn plain_prose_file_paths_link_when_they_exist_in_the_checkout() {
        let state = crate::review::code_refs::review_of(&[
            "slatedb/src/config.rs",
            "README.md",
            "crates/app/Makefile",
            "fixtures/read/write",
        ]);
        let text = "`Settings::object_store_max_retries` (slatedb/src/config.rs) and README.md:3 and crates/app/Makefile, not read/write or v0.18.1.";
        let spans = spans_of(text);
        let planned = plan(&spans, Refs::of(state).as_ref());
        let shown: String = spans.iter().map(shown).collect();
        let at = |needle: &str| {
            let start = shown.find(needle).unwrap();
            start..start + needle.len()
        };
        assert_eq!(
            planned.links,
            vec![
                (at("slatedb/src/config.rs"), local("slatedb/src/config.rs")),
                (at("README.md:3"), local("README.md:3")),
                (at("crates/app/Makefile"), local("crates/app/Makefile")),
            ]
        );
        assert_eq!(planned.names.len(), 1);
        assert_eq!(
            planned.names[0].1.text,
            "Settings::object_store_max_retries"
        );
    }

    #[test]
    fn a_link_inside_a_code_span_is_drawn_as_a_link_and_the_rest_as_code() {
        let spans = spans_of("A `regular: Option<WalGcPolicy>` field");
        let links = vec![(18..29, local("src/gc.rs:3"))];
        let (text, attrs, links, _, _, _) = layout(
            &spans,
            14.0,
            theme::weight_body(),
            theme::fg,
            prose_leading(),
            links,
            None,
        );
        assert_eq!(&text[18..29], "WalGcPolicy");
        assert_eq!(links.len(), 1);
        // Three pieces of code: before, the link in the links' colour,
        // and after, each in the code font.
        let pieces: Vec<Range<usize>> = attrs.spans().iter().map(|(r, _)| r.clone()).collect();
        assert_eq!(pieces, vec![2..18, 18..29, 29..30]);
        let size = small_size(14.0);
        let code = |i: usize| attrs.get_span(i).font_size;
        assert_eq!((code(5), code(25), code(29)), (size, size, size));
        assert_eq!(attrs.get_span(25).get_color(), Some(theme::link()));
        assert_eq!(attrs.get_span(5).get_color(), Some(theme::fg()));
    }

    #[test]
    fn a_document_s_headings_stay_a_step_or_two_over_its_prose() {
        let body = theme::TEXT_BODY;
        assert_eq!(quiet_heading_size(1, body), 18.0);
        assert_eq!(quiet_heading_size(2, body), 15.0);
        for level in 3..=6 {
            assert_eq!(quiet_heading_size(level, body), body);
        }
        // Each under the item's title, which heads the document.
        for level in 1..=6 {
            assert!(quiet_heading_size(level, body) < theme::TEXT_ITEM_TITLE);
        }
    }

    #[test]
    fn heading_sizes_step_down_in_whole_pixels() {
        let sizes: Vec<f32> = (1..=6).map(|l| heading_size(l, 14.0)).collect();
        assert_eq!(sizes, vec![21.0, 18.0, 16.0, 14.0, 14.0, 14.0]);
        for pair in sizes.windows(2) {
            assert!(pair[0] >= pair[1], "{sizes:?}");
        }
    }

    mod layout {
        use std::sync::Arc;

        use super::*;
        use floem::headless::{HeadlessHarness, TestRoot};
        use floem::kurbo::Rect;
        use floem::ViewId;

        const WIDTH: f64 = 400.0;

        /// The markdown laid out in a column `WIDTH` wide.
        fn harness(markdown: &str) -> HeadlessHarness {
            harness_at(markdown, WIDTH)
        }

        /// The markdown laid out in a column `width` wide.
        fn harness_at(markdown: &str, width: f64) -> HeadlessHarness {
            let root = TestRoot::new();
            let view = Container::new(render_blocks(parse(markdown), theme::TEXT_BODY))
                .style(move |s| s.width(width).padding(0.0));
            let mut harness = HeadlessHarness::new_with_size(root, view, width, 2000.0);
            harness.rebuild();
            harness.paint();
            harness
        }

        /// Every view whose debug name contains `text`, in tree order.
        fn find_all(id: ViewId, text: &str, out: &mut Vec<ViewId>) {
            if id.debug_name().contains(text) {
                out.push(id);
            }
            for child in id.children() {
                find_all(child, text, out);
            }
        }

        fn rect(harness: &HeadlessHarness, text: &str) -> Rect {
            let mut all = Vec::new();
            find_all(harness.root_id(), text, &mut all);
            assert_eq!(all.len(), 1, "{text}: {} views", all.len());
            all[0].get_visual_rect()
        }

        fn rects(harness: &HeadlessHarness, text: &str) -> Vec<Rect> {
            let mut all = Vec::new();
            find_all(harness.root_id(), text, &mut all);
            all.into_iter().map(|id| id.get_visual_rect()).collect()
        }

        #[test]
        fn a_badge_and_its_fallback_both_open_the_wrapping_link() {
            let src = "https://img.shields.io/badge/Feedback-555";
            let target = "https://example.com/feedback";
            images::asked();
            crate::ui::widgets::opened();
            let mut h = harness(&format!("[![Feedback]({src})]({target})"));
            assert!(images::asked().is_empty());
            let at = rect(&h, "load markdown image").center();
            h.click(at.x, at.y);
            h.rebuild();
            h.paint();
            assert_eq!(images::asked(), [src]);
            assert!(crate::ui::widgets::opened().is_empty());

            let at = links_on_first_line(&mut h, 0)[0];
            h.click(at.x, at.y);
            assert_eq!(crate::ui::widgets::opened(), [target]);

            let svg = br#"<svg width="90" height="20"><rect width="90" height="20"/></svg>"#;
            let decoded = images::decode(svg, src).unwrap();
            images::arrived(src.into(), Some(Arc::new(decoded)));
            h.rebuild();
            h.paint();
            let badge = rect(&h, "comment picture");
            assert_eq!((badge.width(), badge.height()), (90.0, 20.0));
            h.click(badge.center().x, badge.center().y);
            assert_eq!(crate::ui::widgets::opened(), [target]);
        }

        #[test]
        fn a_picture_is_its_link_until_it_comes_then_fits_the_column_and_opens_on_a_click() {
            images::asked();
            let wide = "https://x/layout-wide.png";
            let small = "https://x/layout-small.png";
            let tagged = "https://x/layout-tagged.png";
            let mut h = harness(&format!(
                "Before\n\n![wide]({wide})\n\n<img alt=small src=\"{small}\">\n\n\
                 <img width=\"2400\" height=\"1200\" alt=tagged src=\"{tagged}\" />\n\nAfter"
            ));
            assert!(images::asked().is_empty());
            let at = rect(&h, "load markdown image").center();
            h.click(at.x, at.y);
            h.rebuild();
            h.paint();
            assert_eq!(
                images::asked(),
                vec![wide.to_string(), small.to_string(), tagged.to_string()]
            );
            assert!(rects(&h, "comment picture").is_empty());
            let waiting = rect(&h, "Before").y1;

            for (url, size) in [(wide, (1200, 600)), (small, (100, 50)), (tagged, (40, 40))] {
                let decoded = images::decode(&images::tests::png(size.0, size.1), url).unwrap();
                images::arrived(url.into(), Some(Arc::new(decoded)));
            }
            h.rebuild();
            h.paint();
            let pictures = rects(&h, "comment picture");
            assert_eq!(pictures.len(), 3);
            assert_eq!(
                (pictures[0].width(), pictures[0].height()),
                (WIDTH, WIDTH / 2.0),
                "the column narrows it"
            );
            assert_eq!(
                (pictures[1].width(), pictures[1].height()),
                (100.0, 50.0),
                "a point a pixel"
            );
            assert_eq!(
                (pictures[2].width(), pictures[2].height()),
                (WIDTH, WIDTH / 2.0),
                "the size its tag asks for, narrowed"
            );
            assert!(pictures[0].y0 >= waiting);
            // Each takes only the room it draws in: the space between
            // blocks is the same under every picture, and no more under
            // one narrowed from the size it asked for.
            let after = rect(&h, "After").y0;
            let gap = pictures[1].y0 - pictures[0].y1;
            assert!(gap > 0.0 && gap < 40.0, "{gap}");
            assert_eq!(pictures[2].y0 - pictures[1].y1, gap);
            assert_eq!(after - pictures[2].y1, gap);

            crate::ui::widgets::opened();
            let at = pictures[1].center();
            h.click(at.x, at.y);
            assert_eq!(crate::ui::widgets::opened(), vec![small.to_string()]);
        }

        /// A fence named `mermaid` is drawn as its diagram, between the
        /// text around it; one that isn't Mermaid is its code, under why.
        #[test]
        fn a_mermaid_fence_is_its_diagram_and_a_broken_one_its_code() {
            let h = harness(
                "Before\n\n```mermaid\nflowchart LR\n  A[Flush] --> B[(Manifest)]\n```\n\n\
                 ```Mermaid\nflowchart LR\n  A[open -->\n```\n\nAfter",
            );
            let figures = rects(&h, "diagram-figure");
            assert_eq!(figures.len(), 1, "only the good fence draws");
            let figure = figures[0];
            assert!(
                figure.width() > 100.0 && figure.height() > 20.0,
                "{figure:?}"
            );
            assert!(figure.y0 > rect(&h, "Before").y1);
            let broken = rect(&h, "diagram:broken");
            assert!(broken.y0 > figure.y1);
            let mut code = Vec::new();
            find_all(h.root_id(), "diagram:broken", &mut code);
            let mut copy = Vec::new();
            find_all(code[0], "copy-code", &mut copy);
            assert_eq!(copy.len(), 1, "the broken fence is a code block");
            assert!(rect(&h, "After").y0 > broken.y1);
        }

        #[test]
        fn an_item_refresh_preserves_expanded_markdown_details() {
            let (mut h, state) = linked_harness(
                "<details>\n<summary>More</summary>\n\ninside\n\n</details>",
                &["README.md"],
            );
            let summary = rect(&h, "details:summary");
            h.click(summary.center().x, summary.center().y);
            h.rebuild();
            h.paint();
            assert!(rects(&h, "details")[0].height() > summary.height());
            state.item.set(state.item.get_untracked());
            h.rebuild();
            h.paint();
            assert!(rects(&h, "details")[0].height() > summary.height());
        }

        #[test]
        fn details_stay_shut_until_their_summary_is_clicked() {
            let mut h =
                harness("<details>\n<summary>More</summary>\n\ninside\n\n</details>\n\nafter");
            let summary = rect(&h, "details:summary");
            let whole = |h: &HeadlessHarness| rects(h, "details")[0];
            assert!(summary.height() > 0.0);
            assert_eq!(
                whole(&h).height(),
                summary.height(),
                "shut details are their summary"
            );
            let at = summary.center();
            h.click(at.x, at.y);
            h.rebuild();
            h.paint();
            let body = rect(&h, "details:body");
            assert!(body.height() > 0.0, "open body has no room: {body:?}");
            assert!(body.y0 >= summary.y1);
            assert!(whole(&h).height() > summary.height());
            h.click(at.x, at.y);
            h.rebuild();
            h.paint();
            assert_eq!(whole(&h).height(), summary.height());
        }

        #[test]
        fn table_cells_line_up_in_columns_and_rows() {
            let h = harness(
                "| Name | Count | Note |\n|---|---:|:---:|\n| a | 1 | x |\n| bbbbbb | 22 | yy |",
            );
            for col in 0..3 {
                let column: Vec<Rect> = (0..3)
                    .map(|row| rect(&h, &format!("cell:{row}:{col}")))
                    .collect();
                for cell in &column[1..] {
                    assert_eq!(cell.x0, column[0].x0, "column {col} drifts: {column:?}");
                    assert_eq!(
                        cell.width(),
                        column[0].width(),
                        "column {col} widths differ: {column:?}"
                    );
                }
            }
            for row in 0..3 {
                let cells: Vec<Rect> = (0..3)
                    .map(|col| rect(&h, &format!("cell:{row}:{col}")))
                    .collect();
                for cell in &cells[1..] {
                    assert_eq!(cell.y0, cells[0].y0, "row {row} drifts: {cells:?}");
                }
                assert!(
                    cells[0].x1 <= cells[1].x0 && cells[1].x1 <= cells[2].x0,
                    "{cells:?}"
                );
            }
            let head = rect(&h, "cell:0:0");
            let body = rect(&h, "cell:1:0");
            assert!(
                body.y0 >= head.y1,
                "the body starts under the head: {head:?} {body:?}"
            );
            // A wide column is wider than a narrow one: the tracks size to
            // their cells, not to a share of the width.
            let widths: Vec<f64> = (0..3)
                .map(|col| rect(&h, &format!("cell:0:{col}")).width())
                .collect();
            assert!(widths[0] > widths[1], "{widths:?}");
            let table = rect(&h, "table");
            assert!(table.width() <= WIDTH, "{table:?}");
            assert!(
                table.width() < WIDTH - 50.0,
                "content-wide, not stretched: {table:?}"
            );
        }

        #[test]
        fn a_table_wider_than_the_column_wraps_its_cells_rather_than_overflowing() {
            let long = "word ".repeat(40);
            let h = harness(&format!("| a | b |\n|---|---|\n| {long} | {long} |"));
            let table = rect(&h, "table");
            assert!(table.width() <= WIDTH + 0.5, "{table:?}");
            let short = rect(&h, "cell:0:0");
            let tall = rect(&h, "cell:1:0");
            assert!(
                tall.height() > short.height() * 3.0,
                "the long cell wraps: {short:?} {tall:?}"
            );
        }

        /// A table with room to spare is as wide as its words and holds
        /// them all. taffy 0.9's grid, sharing that width out between
        /// columns that reached theirs at different times, gave some more
        /// than their words and others less: the last column ran over the
        /// border, and a header that had room wrapped, pushing the last
        /// row out under it.
        #[test]
        fn a_table_that_fits_keeps_its_cells_inside_its_border() {
            let h = harness_at(
                "| Rows | L0/runs/SSTs | Reader | p50 | p99 | keys/s | GETs | Rounds |\n\
                 |---|---|---|---|---|---|---|---|\n\
                 | 1M | 2/0/2 | seq | 0.870 ms | 1.104 ms | 110k | 0.0 | |\n\
                 | | | concurrent | 1.088 ms | 1.327 ms | 90k | 0.0 | |\n\
                 | | | multi-get | 0.360 ms | 0.432 ms | 269k | 0.0 | 1.41 |",
                700.0,
            );
            let mut all = Vec::new();
            find_all(h.root_id(), "table", &mut all);
            assert_eq!(all.len(), 1);
            let table = all[0].get_visual_rect_no_clip();
            assert!(table.width() < 650.0, "content-wide: {table:?}");
            let mut cells = Vec::new();
            find_all(h.root_id(), "cell:", &mut cells);
            assert_eq!(cells.len(), 32);
            for cell in cells {
                let rect = cell.get_visual_rect_no_clip();
                assert!(
                    rect.x1 <= table.x1 + 0.5 && rect.y1 <= table.y1 + 0.5,
                    "{} runs out of {table:?}: {rect:?}",
                    cell.debug_name()
                );
            }
            let head = rect(&h, "cell:0:1");
            let body = rect(&h, "cell:1:1");
            assert_eq!(head.height(), body.height(), "the header keeps to one line");
        }

        #[test]
        fn a_task_box_sits_to_the_left_of_its_text_on_the_first_line() {
            let h = harness("- [ ] todo\n- [x] done");
            let empty = rect(&h, "task:empty");
            let checked = rect(&h, "task:checked");
            assert!((empty.width() - 14.0).abs() < 0.5, "{empty:?}");
            assert_eq!(rect(&h, "Svg"), checked.inset(-2.0));
            assert!(checked.y0 > empty.y1, "{empty:?} {checked:?}");
            let bodies = rects(&h, "item-body:0");
            assert_eq!(bodies.len(), 2);
            assert!(bodies[0].x0 >= empty.x1, "{empty:?} {bodies:?}");
            // The box is centred on the first line of the text.
            let line = (theme::TEXT_BODY * theme::PROSE_LINE_HEIGHT) as f64;
            let centre = empty.y0 + empty.height() / 2.0;
            assert!(
                (centre - (bodies[0].y0 + line / 2.0)).abs() < 2.0,
                "{empty:?} {bodies:?}"
            );
        }

        #[test]
        fn a_long_ordered_list_keeps_one_text_column() {
            let items: Vec<String> = (1..=12).map(|i| format!("{i}. step")).collect();
            let h = harness(&items.join("\n"));
            let bodies = rects(&h, "item-body:0");
            assert_eq!(bodies.len(), 12);
            for body in &bodies[1..] {
                assert_eq!(body.x0, bodies[0].x0, "{bodies:?}");
            }
            // The column is wider than a bulleted list's 18px, since it
            // must hold "12.".
            assert!(bodies[0].x0 > 18.0, "{bodies:?}");
        }

        #[test]
        fn nested_lists_step_in() {
            let h = harness("- outer\n  - inner\n- outer two");
            let outer = rects(&h, "item-body:0");
            let inner = rects(&h, "item-body:1");
            assert_eq!(outer.len(), 2);
            assert_eq!(inner.len(), 1);
            assert!(inner[0].x0 > outer[0].x0 + 10.0, "{outer:?} {inner:?}");
            assert!(inner[0].y0 > outer[0].y0, "{outer:?} {inner:?}");
            assert!(outer[1].y0 >= inner[0].y1, "{outer:?} {inner:?}");
        }

        #[test]
        fn copying_a_paragraph_keeps_its_inline_markdown() {
            let markdown = "Some **bold** words, `code` and a [link](https://example.com).";
            let mut h = harness(markdown);
            crate::ui::widgets::copied();
            let run = rect(&h, "LinkedText");
            let y = run.y0 + 10.0;
            drag(&mut h, (run.x0 + 1.0, y).into(), (run.x1 - 1.0, y).into());
            assert_eq!(copy(&mut h), [markdown]);
        }

        #[test]
        fn copying_a_section_leaves_out_the_surrounding_text() {
            let section =
                "### Cleaner alternative\n\nTrack `tick` in [snapshot.rs](src/snapshot.rs).";
            let mut h = harness(&format!("Before.\n\n{section}\n\nAfter."));
            crate::ui::widgets::copied();
            let runs = runs(&h);
            let start = (runs[1].x0 + 1.0, runs[1].y0 + 8.0).into();
            let end = (runs[2].x1 - 1.0, runs[2].y0 + 8.0).into();
            drag(&mut h, start, end);
            assert_eq!(copy(&mut h), [section]);
            drag(&mut h, end, start);
            assert_eq!(copy(&mut h), [section]);
        }

        /// A point on each link of the run of text with `index` among the
        /// view's, left to right along its first line.
        fn links_on_first_line(h: &mut HeadlessHarness, index: usize) -> Vec<floem::kurbo::Point> {
            let mut all = Vec::new();
            find_all(h.root_id(), "LinkedText", &mut all);
            crate::review::linked_text::links_on_first_line(h, all[index])
        }

        /// The markdown drawn for a review of a checkout holding `files`,
        /// with rust-analyzer ready.
        fn linked_harness(markdown: &str, files: &[&str]) -> (HeadlessHarness, ReviewState) {
            let root = TestRoot::new();
            let state = crate::review::code_refs::review_of(files);
            state.set_server_status(
                perch_lsp::ServerKind::RustAnalyzer,
                perch_lsp::Status::Ready,
            );
            let view = Container::new(render_linked(markdown, state))
                .style(|s| s.width(WIDTH).padding(0.0));
            let mut harness = HeadlessHarness::new_with_size(root, view, WIDTH, 2000.0);
            harness.rebuild();
            harness.paint();
            (harness, state)
        }

        #[test]
        fn a_finding_thread_link_opens_the_comment_and_keeps_its_citation() {
            use crate::ui::widgets::opened;
            let url = "https://github.com/slatedb/slatedb/pull/2330#discussion_r4952868822";
            let review = "https://github.com/slatedb/slatedb/pull/2330#pullrequestreview-9";
            let mut text = format!(
                "See `threads/r4952868822.md` for details.[^1]\n\n[^1]: [Review]({review})"
            );
            perch_knowledge::discussion::link_thread_files(
                &mut text,
                &std::collections::BTreeMap::from([("threads/r4952868822.md".into(), url.into())]),
            );
            let (mut h, _) = linked_harness(&text, &[]);
            let links = links_on_first_line(&mut h, 0);
            assert_eq!(links.len(), 2, "the thread link and the citation pill");
            opened();
            h.click(links[0].x, links[0].y);
            assert_eq!(opened(), [url]);
            h.click(links[1].x, links[1].y);
            assert_eq!(opened(), [review]);
            let row = rect(&h, "reference:row:1");
            h.click(row.center().x, row.center().y);
            assert_eq!(opened(), [review]);
        }

        #[test]
        fn a_path_in_code_opens_its_file_at_the_line_on_files() {
            use crate::review::model::ItemTab;
            let (mut h, state) = linked_harness(
                "Look at `manifest.rs:12` first.\n\n```\nerror: --> src/manifest.rs:40:5\n```",
                &["src/manifest.rs"],
            );
            assert_eq!(state.tab.get(), ItemTab::Conversation);
            let links = links_on_first_line(&mut h, 0);
            assert_eq!(links.len(), 1, "{links:?}");
            h.click(links[0].x, links[0].y);
            assert_eq!(state.tab.get(), ItemTab::Code);
            assert_eq!(
                state.pending_jump.get(),
                Some(("src/manifest.rs".into(), 11, 0))
            );

            // A fenced block names it too, with a column.
            state.pending_jump.set(None);
            let links = links_on_first_line(&mut h, 1);
            assert_eq!(links.len(), 1, "{links:?}");
            h.click(links[0].x, links[0].y);
            assert_eq!(
                state.pending_jump.get(),
                Some(("src/manifest.rs".into(), 39, 4))
            );
            assert!(
                state.pending_names.get().is_empty(),
                "nothing here is a name"
            );
        }

        /// An issue's text is drawn before the default branch it reads is
        /// there, with nothing to link to; its paths link once it comes.
        #[test]
        fn an_issues_paths_link_once_its_default_branch_is_here() {
            let root = TestRoot::new();
            let state = ReviewState::new();
            let mut item = perch_core::Item::new(
                &"acme/repo".parse().unwrap(),
                "2026-09-20T09:00:00Z".parse().unwrap(),
            );
            item.id = "issue".into();
            state.item.set(Some(std::sync::Arc::new(item)));
            let view = Container::new(render_linked("Look at `manifest.rs:12` first.", state))
                .style(|s| s.width(WIDTH).padding(0.0));
            let mut h = HeadlessHarness::new_with_size(root, view, WIDTH, 2000.0);
            h.rebuild();
            h.paint();
            assert!(
                links_on_first_line(&mut h, 0).is_empty(),
                "nothing to link to yet"
            );

            state
                .home
                .set(Some(std::sync::Arc::new(crate::backend::HomeCode {
                    path: "/tmp/home".into(),
                    branch: "main".into(),
                    head_sha: "0".repeat(40),
                    fetched_at: None,
                })));
            state
                .tree
                .set(std::sync::Arc::new(vec![perch_git::TreeEntry::new(
                    "src/manifest.rs",
                    false,
                )]));
            h.rebuild();
            h.paint();
            assert_eq!(links_on_first_line(&mut h, 0).len(), 1);
        }

        /// A commit named by its SHA links once the review knows it: one
        /// the checkout has shows on Files by itself, and one only the pull
        /// request on GitHub has opens there.
        #[test]
        fn a_commit_named_by_its_sha_opens_on_files_or_on_github() {
            use crate::review::model::ItemTab;
            use perch_core::{Discussion, PullEvent, PullEventKind};
            let (here, away) = (
                format!("89af92ef{}", "0".repeat(32)),
                format!("1b2c3d4e{}", "0".repeat(32)),
            );
            let (mut h, state) = linked_harness(
                &format!("Fixed in {}, then {}.", &here[..8], &away[..12]),
                &[],
            );
            assert!(
                links_on_first_line(&mut h, 0).is_empty(),
                "no commit is known yet"
            );

            state.commits.set(Arc::new(vec![perch_git::Commit {
                sha: here.clone(),
                subject: "Flush on close".into(),
                body: String::new(),
                author: "Chris".into(),
                authored_at: "2026-10-05T09:00:00Z".parse().unwrap(),
            }]));
            let mut discussion = Discussion::default();
            discussion.events.push(PullEvent::new(
                PullEventKind::Committed {
                    sha: away.clone(),
                    author: "Chris".into(),
                    login: String::new(),
                    subject: "Fence the manifest".into(),
                },
                "2026-10-05T10:00:00Z".parse().unwrap(),
                "",
            ));
            state.discussion.set(Some(Arc::new(discussion)));
            h.rebuild();
            h.paint();
            let mut all = Vec::new();
            find_all(h.root_id(), "LinkedText", &mut all);
            let text = crate::review::linked_text::with_text(all[0], str::to_string);
            assert_eq!(text.as_deref(), Some("Fixed in 89af92e, then 1b2c3d4."));
            let links = links_on_first_line(&mut h, 0);
            assert_eq!(links.len(), 2, "{links:?}");

            crate::ui::widgets::opened();
            h.click(links[0].x, links[0].y);
            assert_eq!(
                state.pending_scope.get(),
                Some(perch_git::Scope::Commit { sha: here.clone() })
            );
            assert_eq!(state.tab.get(), ItemTab::Code);
            assert!(crate::ui::widgets::opened().is_empty());

            state.pending_scope.set(None);
            h.click(links[1].x, links[1].y);
            assert_eq!(state.pending_scope.get(), None);
            assert_eq!(
                crate::ui::widgets::opened(),
                vec![format!("https://github.com/slatedb/slatedb/commit/{away}")]
            );
        }

        /// A cell whose text waits on a name's answer is drawn again when
        /// it lands, and wraps within the table either way.
        #[test]
        fn a_cell_that_names_a_symbol_still_wraps_in_its_table() {
            let long = "word ".repeat(40);
            let (mut h, state) = linked_harness(
                &format!("| a | b |\n|---|---|\n| {long} `Manifest` | {long} |"),
                &[],
            );
            let check = |h: &HeadlessHarness| {
                let table = rect(h, "table");
                assert!(table.width() <= WIDTH + 0.5, "{table:?}");
                let short = rect(h, "cell:0:0");
                let tall = rect(h, "cell:1:0");
                assert!(
                    tall.height() > short.height() * 3.0,
                    "the long cell wraps: {short:?} {tall:?}"
                );
            };
            check(&h);
            let (token, _) = state.pending_names.get()[0].clone();
            let found = vec![crate::review::code_refs::located("src/manifest.rs", 3, 11)];
            state.finish_names(token, vec![("Manifest".into(), Some((1, Arc::new(found))))]);
            h.rebuild();
            h.paint();
            check(&h);
        }

        /// A fenced block offers Copy in its top right corner while the
        /// pointer is over it, and Copy takes the whole block.
        #[test]
        fn a_fenced_block_offers_copy_under_the_pointer() {
            let mut h = harness("Before\n\n```\nfirst line\nsecond line\n```");
            let copy = {
                let mut all = Vec::new();
                find_all(h.root_id(), "copy-code", &mut all);
                assert_eq!(all.len(), 1);
                all[0]
            };
            assert_eq!(h.get_layout_rect(copy).width(), 0.0, "hidden until hovered");
            let before = rect(&h, "Before");
            h.pointer_move(before.center().x, before.center().y);
            h.rebuild();
            h.paint();
            assert_eq!(h.get_layout_rect(copy).width(), 0.0, "not over the prose");

            let block = rects(&h, "LinkedText")[1];
            h.pointer_move(block.center().x, block.center().y);
            h.rebuild();
            h.paint();
            assert_eq!(h.get_layout_rect(copy).width(), 24.0);
            let corner = copy.get_visual_rect_no_clip();
            assert!(corner.x1 > WIDTH - 10.0, "at the right: {corner:?}");
            assert!(corner.y0 < block.y0, "at the top: {corner:?} {block:?}");

            crate::ui::widgets::copied();
            let c = corner.center();
            h.click(c.x, c.y);
            assert_eq!(
                crate::ui::widgets::copied(),
                vec!["first line\nsecond line".to_string()]
            );
        }

        /// Cmd-C pressed, and what it copied.
        fn copy(h: &mut HeadlessHarness) -> Vec<String> {
            use crate::ui::widgets::copied;
            use crate::ui::OS_MOD;
            use floem::ui_events::keyboard::{Code, Key, KeyState, KeyboardEvent};
            h.dispatch_event(floem::event::Event::Key(KeyboardEvent {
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

        /// A drag with the primary button from one point to another.
        fn drag(h: &mut HeadlessHarness, from: floem::kurbo::Point, to: floem::kurbo::Point) {
            h.pointer_down(from.x, from.y);
            h.pointer_move(from.x + 5.0, from.y);
            h.pointer_move(to.x, to.y);
            h.pointer_up(to.x, to.y);
        }

        /// The runs of text, in the order they read.
        fn runs(h: &HeadlessHarness) -> Vec<Rect> {
            rects(h, "LinkedText")
        }

        /// A drag runs on out of its paragraph, through a quote, into the
        /// next, and copies the runs as paragraphs, each blank line apart.
        #[test]
        fn a_drag_selects_across_paragraphs_either_way() {
            let mut h = harness("First words here.\n\n> Quoted words.\n\nLast words end.");
            crate::ui::widgets::copied();
            let runs = runs(&h);
            assert_eq!(runs.len(), 3, "{runs:?}");
            let start = floem::kurbo::Point::new(runs[0].x0 + 1.0, runs[0].y0 + 8.0);
            let end = floem::kurbo::Point::new(WIDTH - 1.0, runs[2].y0 + 8.0);
            drag(&mut h, start, end);
            let all = "First words here.\n\n> Quoted words.\n\nLast words end.".to_string();
            assert_eq!(copy(&mut h), vec![all.clone()]);
            drag(&mut h, end, start);
            assert_eq!(copy(&mut h), vec![all]);
            // Stopping in the quote takes it up to the pointer.
            let quoted = floem::kurbo::Point::new(WIDTH - 1.0, runs[1].y0 + 8.0);
            drag(&mut h, start, quoted);
            assert_eq!(
                copy(&mut h),
                vec!["First words here.\n\n> Quoted words.".to_string()]
            );
            // A click clears it all, wherever it lands.
            h.click(runs[2].x0 + 2.0, runs[2].y0 + 8.0);
            assert_eq!(copy(&mut h), Vec::<String>::new());
        }

        /// A list's items are a line apart, and a fenced block is part of
        /// the passage too.
        #[test]
        fn a_drag_takes_list_items_and_a_fenced_block() {
            let markdown = "- one\n- two\n\n```rust\nlet x = 1;\n```";
            let mut h = harness(markdown);
            crate::ui::widgets::copied();
            let runs = runs(&h);
            assert_eq!(runs.len(), 3, "{runs:?}");
            let start = floem::kurbo::Point::new(runs[0].x0 + 1.0, runs[0].y0 + 8.0);
            let end = floem::kurbo::Point::new(runs[2].x1 - 1.0, runs[2].y1 + 40.0);
            drag(&mut h, start, end);
            assert_eq!(copy(&mut h), [markdown]);
        }

        #[test]
        fn copying_lists_and_tables_keeps_their_structure() {
            for markdown in [
                "3. one\n   - [x] done\n   - [ ] todo\n4. two",
                "| Name | Count |\n| --- | ---: |\n| `foo` | 1 |\n|  | 2 |",
                "> [!NOTE]\n> First\n> second\n>\n> Third",
            ] {
                let mut h = harness(markdown);
                crate::ui::widgets::copied();
                let runs = runs(&h);
                let first = runs[0];
                let last = runs.last().unwrap();
                let start = (first.x0 + 0.1, first.y0 + 8.0).into();
                let end = (last.x1 - 0.1, last.y1 + 20.0).into();
                drag(&mut h, start, end);
                assert_eq!(copy(&mut h), [markdown]);
            }
        }

        #[test]
        fn copying_one_cell_only_takes_its_inline_markdown() {
            let mut h = harness("| Name | Count |\n| --- | ---: |\n| `foo` | 1 |");
            crate::ui::widgets::copied();
            let run = runs(&h)[2];
            let y = run.center().y;
            drag(&mut h, (run.x0 + 0.1, y).into(), (run.x1 - 0.1, y).into());
            assert_eq!(copy(&mut h), ["`foo`"]);
        }

        /// A drag on from a double click grows by words into the next
        /// paragraph, and one from a triple click by whole paragraphs, as
        /// in a browser. A press soon after a double click is a triple.
        #[test]
        fn a_drag_from_a_double_or_triple_click_grows_by_words_or_paragraphs() {
            use crate::review::linked_text;
            use floem::event::Event;
            use floem::kurbo::Point;
            use floem::ui_events::pointer::{
                PointerButton, PointerButtonEvent, PointerEvent, PointerId, PointerInfo,
                PointerState, PointerType,
            };
            let press = |h: &mut HeadlessHarness, at: Point, count: u8| {
                let mut state = PointerState {
                    count,
                    ..PointerState::default()
                };
                state.position.x = at.x;
                state.position.y = at.y;
                h.dispatch_event(Event::Pointer(PointerEvent::Down(PointerButtonEvent {
                    state,
                    button: Some(PointerButton::Primary),
                    pointer: PointerInfo {
                        pointer_id: Some(PointerId::PRIMARY),
                        persistent_device_id: None,
                        pointer_type: PointerType::Mouse,
                    },
                })));
            };
            let text = "First words here.\n\nSecond words here.\n\nLast words end.";
            let mut h = harness(text);
            crate::ui::widgets::copied();
            let mut runs = Vec::new();
            find_all(h.root_id(), "LinkedText", &mut runs);
            assert_eq!(runs.len(), 3);
            // The middle of "words" in a run, in the window.
            let words = |run: ViewId| {
                let at = run.get_visual_rect_no_clip().origin().to_vec2();
                let start = linked_text::with_text(run, |t| t.find("words").unwrap()).unwrap();
                linked_text::range_rect(run, start..start + 5)
                    .unwrap()
                    .center()
                    + at
            };
            let (from, to) = (words(runs[0]), words(runs[1]));

            press(&mut h, from, 2);
            h.pointer_move(from.x, from.y);
            h.pointer_move(from.x, from.y + 30.0);
            h.pointer_move(to.x, to.y);
            h.pointer_up(to.x, to.y);
            assert_eq!(
                copy(&mut h),
                vec!["words here.\n\nSecond words".to_string()]
            );
            // Back up from the second paragraph's word, the same.
            press(&mut h, to, 2);
            h.pointer_move(to.x, to.y);
            h.pointer_move(from.x, from.y);
            h.pointer_up(from.x, from.y);
            assert_eq!(
                copy(&mut h),
                vec!["words here.\n\nSecond words".to_string()]
            );

            press(&mut h, from, 3);
            h.pointer_move(from.x, from.y);
            h.pointer_move(from.x + 20.0, from.y);
            assert_eq!(
                copy(&mut h),
                vec!["First words here.".to_string()],
                "whole while in it"
            );
            h.pointer_move(to.x, to.y);
            h.pointer_up(to.x, to.y);
            assert_eq!(
                copy(&mut h),
                vec!["First words here.\n\nSecond words here.".to_string()]
            );
        }

        #[test]
        fn a_name_links_when_its_answer_lands_and_opens_its_definition() {
            use crate::review::code_refs::{located, NameAsk};
            use crate::review::model::ItemTab;
            let (mut h, state) = linked_harness("Call `Manifest::load()` first.", &[]);
            let asked = state.pending_names.get();
            assert_eq!(asked.len(), 1, "{asked:?}");
            let (token, names) = asked[0].clone();
            assert_eq!(
                names,
                vec![NameAsk {
                    key: "Manifest::load()".into(),
                    segments: vec!["Manifest".into(), "load".into()],
                    server: None,
                }]
            );
            assert!(
                links_on_first_line(&mut h, 0).is_empty(),
                "no link before the answer"
            );

            let found = vec![located("src/manifest.rs", 12, 11)];
            state.finish_names(
                token,
                vec![("Manifest::load()".into(), Some((2, Arc::new(found))))],
            );
            h.rebuild();
            h.paint();
            let links = links_on_first_line(&mut h, 0);
            assert_eq!(links.len(), 1, "{links:?}");
            h.click(links[0].x, links[0].y);
            assert_eq!(state.tab.get(), ItemTab::Code);
            assert_eq!(
                state.pending_jump.get(),
                Some(("src/manifest.rs".into(), 11, 11))
            );
        }

        #[test]
        fn a_name_with_several_definitions_opens_them_in_the_panel() {
            use crate::review::code_refs::located;
            use crate::review::model::Locations;
            let (mut h, state) = linked_harness("A `Db` here.", &[]);
            let (token, _) = state.pending_names.get()[0].clone();
            let found = vec![
                located("slatedb/src/db.rs", 594, 11),
                located("bindings/uniffi/src/db.rs", 19, 11),
            ];
            state.finish_names(token, vec![("Db".into(), Some((1, Arc::new(found))))]);
            h.rebuild();
            h.paint();
            let links = links_on_first_line(&mut h, 0);
            h.click(links[0].x, links[0].y);
            let panel = state.references.get().expect("the panel opened");
            assert_eq!(
                (panel.kind, panel.symbol.as_str(), panel.locations.len()),
                (Locations::Definitions, "Db", 2)
            );
            assert_eq!(state.pending_jump.get(), None);
        }

        #[test]
        fn names_wait_for_the_server_and_go_with_it() {
            let (mut h, state) = {
                let root = TestRoot::new();
                let state = crate::review::code_refs::review_of(&[]);
                let view = Container::new(render_linked("A `Db` here.", state))
                    .style(|s| s.width(WIDTH).padding(0.0));
                let mut harness = HeadlessHarness::new_with_size(root, view, WIDTH, 400.0);
                harness.rebuild();
                harness.paint();
                (harness, state)
            };
            assert!(state.pending_names.get().is_empty(), "asked with no server");
            state.set_server_status(
                perch_lsp::ServerKind::RustAnalyzer,
                perch_lsp::Status::Indexing { percent: Some(10) },
            );
            let asked = state.pending_names.get();
            assert_eq!(asked.len(), 1, "asked once the server is there");
            let found = vec![crate::review::code_refs::located(
                "slatedb/src/db.rs",
                594,
                11,
            )];
            state.finish_names(asked[0].0, vec![("Db".into(), Some((1, Arc::new(found))))]);
            h.rebuild();
            h.paint();
            assert_eq!(links_on_first_line(&mut h, 0).len(), 1);
            // A server that fails takes its links with it.
            state.set_server_status(
                perch_lsp::ServerKind::RustAnalyzer,
                perch_lsp::Status::Failed {
                    reason: "gone".into(),
                },
            );
            h.rebuild();
            h.paint();
            assert!(links_on_first_line(&mut h, 0).is_empty());
        }

        /// Descriptions and summaries rendered via `render_document` link
        /// code symbols and both backticked and plain-text file paths once
        /// the issue's default branch and language server are ready.
        #[test]
        fn render_document_links_symbols_and_paths_once_issue_home_and_lsp_are_ready() {
            let root = TestRoot::new();
            let state = ReviewState::new();
            let mut item = perch_core::Item::new(
                &"slatedb/slatedb".parse().unwrap(),
                "2026-12-22T09:00:00Z".parse().unwrap(),
            );
            item.id = "issue-2367".into();
            state.item.set(Some(std::sync::Arc::new(item)));

            let view = Container::new(render_document(
                "`CompactorStateWriter::new` (slatedb/src/config.rs)",
                state,
            ))
            .style(|s| s.width(WIDTH).padding(0.0));
            let mut h = HeadlessHarness::new_with_size(root, view, WIDTH, 400.0);
            h.rebuild();
            h.paint();
            assert!(links_on_first_line(&mut h, 0).is_empty());

            // IssueHome lands: the plain-text file path links at once.
            state
                .home
                .set(Some(std::sync::Arc::new(crate::backend::HomeCode {
                    path: "/tmp/home".into(),
                    branch: "main".into(),
                    head_sha: "0".repeat(40),
                    fetched_at: None,
                })));
            state
                .tree
                .set(std::sync::Arc::new(vec![perch_git::TreeEntry::new(
                    "slatedb/src/config.rs",
                    false,
                )]));
            h.rebuild();
            h.paint();
            assert_eq!(links_on_first_line(&mut h, 0).len(), 1);
            assert!(state.pending_names.get().is_empty());

            // Language server becomes ready: the symbol is asked and links.
            state.set_server_status(
                perch_lsp::ServerKind::RustAnalyzer,
                perch_lsp::Status::Ready,
            );
            let asked = state.pending_names.get();
            assert_eq!(asked.len(), 1);
            let found = vec![crate::review::code_refs::located(
                "slatedb/src/compactor_state_protocols.rs",
                132,
                24,
            )];
            state.finish_names(
                asked[0].0,
                vec![(
                    "CompactorStateWriter::new".into(),
                    Some((2, Arc::new(found))),
                )],
            );
            h.rebuild();
            h.paint();
            assert_eq!(links_on_first_line(&mut h, 0).len(), 2);
        }

        /// The markdown laid out as a document, a description's text, in
        /// a column `WIDTH` wide.
        fn document(markdown: &str) -> HeadlessHarness {
            let root = TestRoot::new();
            let ctx = Ctx {
                size: theme::TEXT_BODY,
                color: theme::fg,
                depth: 0,
                prefix: copy::Prefix::default(),
                refs: None,
                routing: None,
                foot: None,
                quiet: true,
                hovered_citation: Some(RwSignal::new(None)),
            };
            let view = Container::new(passage(stack(parse(markdown), ctx)))
                .style(|s| s.width(WIDTH).padding(0.0));
            let mut harness = HeadlessHarness::new_with_size(root, view, WIDTH, 2000.0);
            harness.rebuild();
            harness.paint();
            harness
        }

        /// A document's headings sit a section's break under what is
        /// before them, closer than Codex's tall headings would be, and
        /// its table has no box: its first column starts where its prose
        /// does, and the same table outside a document is inset by its
        /// border and its padding.
        #[test]
        fn a_document_s_headings_have_room_over_them_and_its_table_no_box() {
            let text = "# One\n\n## Two\n\n| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |";
            let (doc, codex) = (document(text), harness(text));
            let gap = |h: &HeadlessHarness| rect(h, "heading:2").y0 - rect(h, "heading:1").y1;
            let unit = space(theme::TEXT_BODY);
            assert!((gap(&doc) - 7.0 * unit).abs() < 0.5, "{}", gap(&doc));
            assert!((gap(&codex) - 4.0 * unit).abs() < 0.5, "{}", gap(&codex));
            assert!(
                rect(&doc, "heading:1").height() < rect(&codex, "heading:1").height() + 2.0,
                "the document's h1 is as tall as Codex's"
            );
            let first = |h: &HeadlessHarness| rect(h, "cell:1:0").x0 - rect(h, "heading:1").x0;
            assert_eq!(first(&doc), 0.0, "the document's table is inset");
            assert!(first(&codex) >= 1.0, "Codex's table has its border");
            // Every row of a document's table has its rule, the last too.
            let last = rect(&doc, "cell:2:0");
            let table = rect(&doc, "table");
            assert!(last.y1 <= table.y1, "{last:?} {table:?}");
        }

        #[test]
        fn headings_step_down_and_alerts_take_the_width() {
            let h = harness("# One\n\n### Three\n\n> [!NOTE]\n> mind the gap");
            let one = rect(&h, "heading:1");
            let three = rect(&h, "heading:3");
            assert!(one.height() > three.height(), "{one:?} {three:?}");
            let alert = rect(&h, "alert:note");
            assert!((alert.width() - WIDTH).abs() < 0.5, "{alert:?}");
            assert!(alert.y0 >= three.y1, "{three:?} {alert:?}");
        }

        #[test]
        fn citation_pills_and_reference_rows_hover_click_and_copy() {
            use crate::ui::widgets::{copied, opened};
            use crate::ui::OS_MOD;
            use floem::style::{Background, Cursor as CursorProp};
            use floem::ui_events::keyboard::{Code, Key, KeyState, KeyboardEvent};

            let pr = "https://github.com/slatedb/slatedb/pull/1234";
            let discord = "https://discord.com/channels/1/2/3";
            let docs = "https://docs.rs/slatedb";
            let md = format!(
                "Flush error.[^1] Close error.[^2]\n[Extra docs]({docs})\n\n\
                 [^1]: [Writer cleanup]({pr})\n\
                 [^2]: [Earlier Discord discussion on what close should report]({discord})"
            );
            let mut h = harness(&md);

            let refs_box = rect(&h, "references");
            let row1 = rect(&h, "reference:row:1");
            let row2 = rect(&h, "reference:row:2");
            let mut all_rows = Vec::new();
            find_all(h.root_id(), "reference:row", &mut all_rows);
            assert_eq!(all_rows.len(), 3, "two cited rows plus one uncited row");
            assert!(
                row2.y0 >= row1.y1,
                "rows stack vertically: {row1:?} {row2:?}"
            );
            assert!(
                (row1.width() - (WIDTH + 12.0)).abs() < 0.5,
                "row hover band spans the full column plus its 6px outset: {row1:?}"
            );
            assert!(refs_box.height() > 40.0, "{refs_box:?}");

            // Inline citation pills sit inside the first LinkedText view.
            let mut runs = Vec::new();
            find_all(h.root_id(), "LinkedText", &mut runs);
            let prose_id = runs[0];
            let prose_origin = prose_id.get_visual_rect_no_clip().origin().to_vec2();
            let pills = crate::review::linked_text::citation_rects_of(prose_id);
            assert_eq!(pills.len(), 2, "{pills:?}");
            assert_eq!(pills[0].0, 1);
            assert_eq!(pills[1].0, 2);

            // Find the row-2 pill view so we can check its highlight colour.
            let mut pill2_views = Vec::new();
            find_all(h.root_id(), "reference:pill:2", &mut pill2_views);
            assert_eq!(pill2_views.len(), 1);
            let pill2_id = pill2_views[0];
            let pill2_bg = |h: &mut HeadlessHarness| {
                h.recompute_styles();
                h.get_computed_style(pill2_id).get(Background)
            };
            let rest_bg = pill2_bg(&mut h);

            // Hovering inline pill 2 sets Pointer cursor and fills row 2's pill blue.
            let inline_pill2 = pills[1].1.center() + prose_origin;
            h.pointer_move(inline_pill2.x, inline_pill2.y);
            h.recompute_styles();
            assert_eq!(
                h.get_computed_style(prose_id).get(CursorProp),
                Some(floem::style::CursorStyle::Pointer)
            );
            assert_ne!(
                pill2_bg(&mut h),
                rest_bg,
                "hovering inline citation 2 should light up reference row 2's pill"
            );

            // Moving off clears the highlight.
            h.pointer_move(WIDTH - 1.0, 1.0);
            assert_eq!(pill2_bg(&mut h), rest_bg);

            // Clicking inline citation 1 opens the PR URL.
            opened();
            let inline_pill1 = pills[0].1.center() + prose_origin;
            h.click(inline_pill1.x, inline_pill1.y);
            assert_eq!(opened(), vec![pr.to_string()]);

            // Clicking reference row 2 opens the Discord URL.
            h.click(row2.center().x, row2.center().y);
            assert_eq!(opened(), vec![discord.to_string()]);

            // Dragging across the paragraph copies clean prose without pill digits.
            copied();
            let prose_rect = prose_id.get_visual_rect();
            let y = prose_rect.y0 + 10.0;
            h.pointer_down(prose_rect.x0 + 1.0, y);
            h.pointer_move(prose_rect.x0 + 6.0, y);
            h.pointer_move(prose_rect.x1 - 1.0, y);
            h.pointer_up(prose_rect.x1 - 1.0, y);
            h.dispatch_event(floem::event::Event::Key(KeyboardEvent {
                state: KeyState::Down,
                key: Key::Character("c".into()),
                code: Code::KeyC,
                location: Default::default(),
                modifiers: OS_MOD,
                repeat: false,
                is_composing: false,
            }));
            assert_eq!(copied(), vec!["Flush error. Close error.".to_string()]);
        }

        #[test]
        fn uncited_reference_rows_omit_pills_and_keep_destination_within_column() {
            let url = "https://discord.com/channels/1/2/3";
            let md = format!(
                "Summary sentence.\n\n\
                 [An extraordinarily long reference title that definitely cannot fit on a single four hundred pixel wide row without ellipsis]({url})"
            );
            let h = harness(&md);
            assert!(
                rects(&h, "reference:pill").is_empty(),
                "uncited reference rows have no number pills"
            );
            let where_rect = rect(&h, "reference:where");
            assert!(
                where_rect.x1 <= WIDTH + 0.5,
                "destination stays inside the column without overflowing: {where_rect:?}"
            );
            assert!(where_rect.width() > 20.0, "{where_rect:?}");
        }

        #[test]
        fn citation_pill_and_reference_row_open_local_worktree_file() {
            use crate::review::model::ItemTab;
            let md = "See the writer.[^1]\n\n[^1]: [WAL writer](src/wal.rs#L12)";
            let (mut h, state) = linked_harness(md, &["src/wal.rs"]);

            let mut runs = Vec::new();
            find_all(h.root_id(), "LinkedText", &mut runs);
            let prose_id = runs[0];
            let pills = crate::review::linked_text::citation_rects_of(prose_id);
            assert_eq!(pills.len(), 1);
            let at = pills[0].1.center() + prose_id.get_visual_rect_no_clip().origin().to_vec2();
            h.click(at.x, at.y);
            assert_eq!(state.tab.get(), ItemTab::Code);
            assert_eq!(state.pending_jump.get(), Some(("src/wal.rs".into(), 11, 0)));

            state.pending_jump.set(None);
            state.tab.set(ItemTab::Conversation);
            let row = rect(&h, "reference:row:1");
            h.click(row.center().x, row.center().y);
            assert_eq!(state.tab.get(), ItemTab::Code);
            assert_eq!(state.pending_jump.get(), Some(("src/wal.rs".into(), 11, 0)));
        }

        #[test]
        fn reference_rows_and_pills_switch_to_dark_mode() {
            let md = "Claim.[^1]\n\n[^1]: [Writer cleanup](https://github.com/slatedb/slatedb/pull/1234)";
            let mut h = harness(md);
            let left = crate::theme::dark_check::light_left(&mut h);
            assert!(left.is_empty(), "{left:?}");
        }
    }
}
