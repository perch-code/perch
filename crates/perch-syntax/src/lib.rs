//! Syntax highlighting with tree-sitter.
//!
//! Produces byte-range spans tagged with a capture name. Mapping a capture to
//! a colour is the caller's job, so this crate carries no theme and no UI
//! dependency.

use std::sync::{Arc, Mutex, OnceLock};

use tree_sitter_highlight::{Highlight, HighlightConfiguration, HighlightEvent, Highlighter};

/// Maximum file size whose parser allocations are returned to the pool.
/// Highlighting larger files drops its temporary tree-sitter scratch buffers
/// instead of pinning them for the life of the process.
const POOL_MAX_SOURCE_BYTES: usize = 256 * 1024;

static HIGHLIGHTER_POOL: Mutex<Vec<Highlighter>> = Mutex::new(Vec::new());

fn highlighter_pool_cap() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4)))
}

fn with_highlighter<R>(source_len: usize, f: impl FnOnce(&mut Highlighter) -> R) -> R {
    let mut highlighter = HIGHLIGHTER_POOL
        .lock()
        .ok()
        .and_then(|mut pool| pool.pop())
        .unwrap_or_default();
    let out = f(&mut highlighter);
    if source_len <= POOL_MAX_SOURCE_BYTES {
        if let Ok(mut pool) = HIGHLIGHTER_POOL.lock() {
            if pool.len() < highlighter_pool_cap() {
                pool.push(highlighter);
            }
        }
    }
    out
}

mod scopes;
pub use scopes::{Scope, ScopeTree};

/// Capture names requested from every grammar, in priority order.
///
/// tree-sitter reports a capture as an index into this list, so the order
/// here is the order a theme must use.
pub const CAPTURES: &[&str] = &[
    "attribute",
    "comment",
    "constant",
    "constant.builtin",
    "constructor",
    "escape",
    "function",
    "function.builtin",
    "function.macro",
    "function.method",
    "keyword",
    "label",
    "number",
    "operator",
    "property",
    "punctuation",
    "punctuation.bracket",
    "punctuation.delimiter",
    "string",
    "string.special",
    "tag",
    "type",
    "type.builtin",
    "variable",
    "variable.builtin",
    "variable.parameter",
    // Markdown, from both the block and the inline grammar. Appended, so
    // every earlier index keeps its colour.
    "punctuation.special",
    "text.emphasis",
    "text.literal",
    "text.reference",
    "text.strong",
    "text.title",
    "text.uri",
];

/// The name of a capture index, for a styling that cares about more than
/// colour.
pub fn capture_name(index: usize) -> &'static str {
    CAPTURES.get(index).copied().unwrap_or("")
}

/// A highlighted run of bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    /// Index into [`CAPTURES`].
    pub capture: u16,
}

impl Span {
    #[inline]
    pub fn start_usize(self) -> usize {
        self.start as usize
    }

    #[inline]
    pub fn end_usize(self) -> usize {
        self.end as usize
    }

    #[inline]
    pub fn capture_usize(self) -> usize {
        self.capture as usize
    }

    #[inline]
    pub fn range(self) -> std::ops::Range<usize> {
        self.start as usize..self.end as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Language {
    Rust,
    Json,
    Markdown,
    Toml,
    Yaml,
    Go,
    /// JavaScript, JSX among it.
    JavaScript,
    TypeScript,
    Tsx,
    Java,
    Python,
    /// Clojure and ClojureScript, and EDN.
    Clojure,
}

impl Language {
    /// Pick a grammar from a file path. `None` renders as plain text.
    pub fn from_path(path: &str) -> Option<Self> {
        // A class file jdtls gave the source of.
        if path.starts_with("jdt://") {
            return Some(Language::Java);
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        if let Some((_, ext)) = name.rsplit_once('.') {
            if ext.eq_ignore_ascii_case("rs") {
                return Some(Language::Rust);
            } else if ext.eq_ignore_ascii_case("json") {
                return Some(Language::Json);
            } else if ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown") {
                return Some(Language::Markdown);
            } else if ext.eq_ignore_ascii_case("toml") {
                return Some(Language::Toml);
            } else if ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml") {
                return Some(Language::Yaml);
            } else if ext.eq_ignore_ascii_case("go") {
                return Some(Language::Go);
            } else if ext.eq_ignore_ascii_case("js")
                || ext.eq_ignore_ascii_case("mjs")
                || ext.eq_ignore_ascii_case("cjs")
                || ext.eq_ignore_ascii_case("jsx")
            {
                return Some(Language::JavaScript);
            } else if ext.eq_ignore_ascii_case("ts")
                || ext.eq_ignore_ascii_case("mts")
                || ext.eq_ignore_ascii_case("cts")
            {
                return Some(Language::TypeScript);
            } else if ext.eq_ignore_ascii_case("tsx") {
                return Some(Language::Tsx);
            } else if ext.eq_ignore_ascii_case("java") {
                return Some(Language::Java);
            } else if ext.eq_ignore_ascii_case("py")
                || ext.eq_ignore_ascii_case("pyi")
                || ext.eq_ignore_ascii_case("pyw")
            {
                return Some(Language::Python);
            } else if ext.eq_ignore_ascii_case("clj")
                || ext.eq_ignore_ascii_case("cljs")
                || ext.eq_ignore_ascii_case("cljc")
                || ext.eq_ignore_ascii_case("cljd")
                || ext.eq_ignore_ascii_case("edn")
                || ext.eq_ignore_ascii_case("bb")
            {
                return Some(Language::Clojure);
            }
        }
        // Files whose name carries the type rather than an extension.
        match name {
            "Cargo.lock" => Some(Language::Toml),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Language::Rust => "Rust",
            Language::Json => "JSON",
            Language::Markdown => "Markdown",
            Language::Toml => "TOML",
            Language::Yaml => "YAML",
            Language::Go => "Go",
            Language::JavaScript => "JavaScript",
            Language::TypeScript => "TypeScript",
            Language::Tsx => "TSX",
            Language::Java => "Java",
            Language::Python => "Python",
            Language::Clojure => "Clojure",
        }
    }

    /// The grammar a fenced block's language names, as GitHub reads it.
    pub fn from_fence(lang: &str) -> Option<Self> {
        if lang.eq_ignore_ascii_case("rust") || lang.eq_ignore_ascii_case("rs") {
            Some(Language::Rust)
        } else if lang.eq_ignore_ascii_case("json") {
            Some(Language::Json)
        } else if lang.eq_ignore_ascii_case("markdown") || lang.eq_ignore_ascii_case("md") {
            Some(Language::Markdown)
        } else if lang.eq_ignore_ascii_case("toml") {
            Some(Language::Toml)
        } else if lang.eq_ignore_ascii_case("yaml") || lang.eq_ignore_ascii_case("yml") {
            Some(Language::Yaml)
        } else if lang.eq_ignore_ascii_case("go") || lang.eq_ignore_ascii_case("golang") {
            Some(Language::Go)
        } else if lang.eq_ignore_ascii_case("javascript")
            || lang.eq_ignore_ascii_case("js")
            || lang.eq_ignore_ascii_case("jsx")
            || lang.eq_ignore_ascii_case("mjs")
            || lang.eq_ignore_ascii_case("cjs")
        {
            Some(Language::JavaScript)
        } else if lang.eq_ignore_ascii_case("typescript")
            || lang.eq_ignore_ascii_case("ts")
            || lang.eq_ignore_ascii_case("mts")
            || lang.eq_ignore_ascii_case("cts")
        {
            Some(Language::TypeScript)
        } else if lang.eq_ignore_ascii_case("tsx") {
            Some(Language::Tsx)
        } else if lang.eq_ignore_ascii_case("java") {
            Some(Language::Java)
        } else if lang.eq_ignore_ascii_case("python") || lang.eq_ignore_ascii_case("py") {
            Some(Language::Python)
        } else if lang.eq_ignore_ascii_case("clojure")
            || lang.eq_ignore_ascii_case("clj")
            || lang.eq_ignore_ascii_case("cljs")
            || lang.eq_ignore_ascii_case("cljc")
            || lang.eq_ignore_ascii_case("edn")
        {
            Some(Language::Clojure)
        } else {
            None
        }
    }

    pub(crate) fn tree_sitter_language(self) -> Option<tree_sitter::Language> {
        Some(match self {
            Language::Rust => tree_sitter_rust::LANGUAGE.into(),
            Language::Json => tree_sitter_json::LANGUAGE.into(),
            Language::Markdown => tree_sitter_md::LANGUAGE.into(),
            Language::Toml => tree_sitter_toml_ng::LANGUAGE.into(),
            Language::Yaml => tree_sitter_yaml::LANGUAGE.into(),
            Language::Go => tree_sitter_go::LANGUAGE.into(),
            Language::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Language::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Language::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Language::Java => tree_sitter_java::LANGUAGE.into(),
            Language::Python => tree_sitter_python::LANGUAGE.into(),
            Language::Clojure => tree_sitter_clojure_orchard::LANGUAGE.into(),
        })
    }

    fn config(self) -> Option<&'static HighlightConfiguration> {
        macro_rules! grammar {
            ($cell:ident, $lang:expr, $name:expr, $hl:expr, $inj:expr, $loc:expr) => {{
                static $cell: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
                $cell
                    .get_or_init(|| {
                        let mut config =
                            HighlightConfiguration::new($lang.into(), $name, $hl, $inj, $loc)
                                .map_err(|e| {
                                    tracing::warn!(language = $name, error = %e, "grammar failed to load");
                                })
                                .ok()?;
                        config.configure(CAPTURES);
                        Some(config)
                    })
                    .as_ref()
            }};
        }

        match self {
            Language::Rust => grammar!(
                RUST,
                tree_sitter_rust::LANGUAGE,
                "rust",
                tree_sitter_rust::HIGHLIGHTS_QUERY,
                "",
                ""
            ),
            Language::Json => grammar!(
                JSON,
                tree_sitter_json::LANGUAGE,
                "json",
                tree_sitter_json::HIGHLIGHTS_QUERY,
                "",
                ""
            ),
            Language::Markdown => grammar!(
                MD,
                tree_sitter_md::LANGUAGE,
                "markdown",
                tree_sitter_md::HIGHLIGHT_QUERY_BLOCK,
                tree_sitter_md::INJECTION_QUERY_BLOCK,
                ""
            ),
            Language::Toml => grammar!(
                TOML,
                tree_sitter_toml_ng::LANGUAGE,
                "toml",
                tree_sitter_toml_ng::HIGHLIGHTS_QUERY,
                "",
                ""
            ),
            Language::Yaml => grammar!(
                YAML,
                tree_sitter_yaml::LANGUAGE,
                "yaml",
                tree_sitter_yaml::HIGHLIGHTS_QUERY,
                "",
                ""
            ),
            Language::Go => grammar!(
                GO,
                tree_sitter_go::LANGUAGE,
                "go",
                tree_sitter_go::HIGHLIGHTS_QUERY,
                "",
                ""
            ),
            Language::JavaScript => {
                static JAVASCRIPT: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
                JAVASCRIPT
                    .get_or_init(|| {
                        let hl = [
                            tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                            tree_sitter_javascript::HIGHLIGHT_QUERY,
                        ]
                        .join("\n");
                        let mut config = HighlightConfiguration::new(
                            tree_sitter_javascript::LANGUAGE.into(),
                            "javascript",
                            &hl,
                            "",
                            tree_sitter_javascript::LOCALS_QUERY,
                        )
                        .map_err(|e| {
                            tracing::warn!(language = "javascript", error = %e, "grammar failed to load");
                        })
                        .ok()?;
                        config.configure(CAPTURES);
                        Some(config)
                    })
                    .as_ref()
            }
            Language::TypeScript => {
                static TYPESCRIPT: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
                TYPESCRIPT
                    .get_or_init(|| {
                        let hl = [
                            tree_sitter_typescript::HIGHLIGHTS_QUERY,
                            tree_sitter_javascript::HIGHLIGHT_QUERY,
                        ]
                        .join("\n");
                        let loc = [
                            tree_sitter_typescript::LOCALS_QUERY,
                            tree_sitter_javascript::LOCALS_QUERY,
                        ]
                        .join("\n");
                        let mut config = HighlightConfiguration::new(
                            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
                            "typescript",
                            &hl,
                            "",
                            &loc,
                        )
                        .map_err(|e| {
                            tracing::warn!(language = "typescript", error = %e, "grammar failed to load");
                        })
                        .ok()?;
                        config.configure(CAPTURES);
                        Some(config)
                    })
                    .as_ref()
            }
            Language::Tsx => {
                static TSX: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
                TSX.get_or_init(|| {
                    let hl = [
                        tree_sitter_typescript::HIGHLIGHTS_QUERY,
                        tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                        tree_sitter_javascript::HIGHLIGHT_QUERY,
                    ]
                    .join("\n");
                    let loc = [
                        tree_sitter_typescript::LOCALS_QUERY,
                        tree_sitter_javascript::LOCALS_QUERY,
                    ]
                    .join("\n");
                    let mut config = HighlightConfiguration::new(
                        tree_sitter_typescript::LANGUAGE_TSX.into(),
                        "tsx",
                        &hl,
                        "",
                        &loc,
                    )
                    .map_err(|e| {
                        tracing::warn!(language = "tsx", error = %e, "grammar failed to load");
                    })
                    .ok()?;
                    config.configure(CAPTURES);
                    Some(config)
                })
                .as_ref()
            }
            Language::Java => grammar!(
                JAVA,
                tree_sitter_java::LANGUAGE,
                "java",
                tree_sitter_java::HIGHLIGHTS_QUERY,
                "",
                ""
            ),
            Language::Python => grammar!(
                PYTHON,
                tree_sitter_python::LANGUAGE,
                "python",
                tree_sitter_python::HIGHLIGHTS_QUERY,
                "",
                ""
            ),
            Language::Clojure => grammar!(
                CLOJURE,
                tree_sitter_clojure_orchard::LANGUAGE,
                "clojure",
                include_str!("../queries/clojure.scm"),
                "",
                ""
            ),
        }
    }
}

/// The inline half of the markdown grammar.
fn markdown_inline() -> Option<&'static HighlightConfiguration> {
    static INLINE: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
    INLINE
        .get_or_init(|| {
            let mut config = HighlightConfiguration::new(
                tree_sitter_md::INLINE_LANGUAGE.into(),
                "markdown_inline",
                tree_sitter_md::HIGHLIGHT_QUERY_INLINE,
                "",
                "",
            )
            .map_err(|e| tracing::warn!(error = %e, "markdown inline grammar failed to load"))
            .ok()?;
            config.configure(CAPTURES);
            Some(config)
        })
        .as_ref()
}

/// Highlight a whole file into byte-range spans.
///
/// Returns an empty vector for an unknown language or a grammar error, which
/// renders as unhighlighted text rather than failing the open.
pub fn highlight(language: Language, source: &str) -> Vec<Span> {
    let Some(config) = language.config() else {
        return Vec::new();
    };

    with_highlighter(source.len(), |highlighter| {
        // Markdown's emphasis, code spans and links live in a second grammar
        // the block grammar injects; everything else injects nothing.
        let events = match highlighter.highlight(config, source.as_bytes(), None, None, |name| {
            if name == "markdown_inline" {
                markdown_inline()
            } else {
                None
            }
        }) {
            Ok(events) => events,
            Err(e) => {
                tracing::warn!(language = language.name(), error = %e, "highlight failed");
                return Vec::new();
            }
        };

        let mut spans = Vec::with_capacity(source.len() / 8);
        let mut stack: Vec<u16> = Vec::with_capacity(8);

        for event in events {
            match event {
                Ok(HighlightEvent::HighlightStart(Highlight(index))) => stack.push(index as u16),
                Ok(HighlightEvent::HighlightEnd) => {
                    stack.pop();
                }
                Ok(HighlightEvent::Source { start, end }) => {
                    // The innermost capture wins, which is what a theme expects.
                    if let Some(&capture) = stack.last() {
                        if start < end {
                            if let (Ok(start), Ok(end)) = (u32::try_from(start), u32::try_from(end))
                            {
                                spans.push(Span {
                                    start,
                                    end,
                                    capture,
                                });
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "highlight event error");
                    break;
                }
            }
        }

        spans
    })
}

/// Markdown, with inline styles.
///
/// The block grammar injects an inline grammar for emphasis, code spans and
/// links, but tree-sitter-highlight emits nothing from that layer here, so
/// the inline grammar is run over the text directly and its spans dropped
/// inside literal blocks (fenced or indented code blocks and link titles).
/// Spans may overlap when inline styles appear inside headings or nested
/// emphasis; they are ordered outermost-first so callers can layer them.
pub fn highlight_markdown(source: &str) -> Vec<Span> {
    let mut spans = with_highlighter(source.len(), |highlighter| {
        let Some(config) = Language::Markdown.config() else {
            return Vec::new();
        };
        let events = match highlighter.highlight(config, source.as_bytes(), None, None, |name| {
            if name == "markdown_inline" {
                markdown_inline()
            } else {
                None
            }
        }) {
            Ok(events) => events,
            Err(e) => {
                tracing::warn!(language = "Markdown", error = %e, "highlight failed");
                return Vec::new();
            }
        };
        let mut out = Vec::with_capacity(source.len() / 8);
        let mut stack: Vec<u16> = Vec::with_capacity(8);
        for event in events {
            match event {
                Ok(HighlightEvent::HighlightStart(Highlight(index))) => stack.push(index as u16),
                Ok(HighlightEvent::HighlightEnd) => {
                    stack.pop();
                }
                Ok(HighlightEvent::Source { start, end }) => {
                    if let Some(&capture) = stack.last() {
                        if start < end {
                            if let (Ok(start), Ok(end)) = (u32::try_from(start), u32::try_from(end))
                            {
                                out.push(Span {
                                    start,
                                    end,
                                    capture,
                                });
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "highlight event error");
                    break;
                }
            }
        }
        out
    });

    let Some(inline) = markdown_inline() else {
        return spans;
    };
    // Skip inline parsing inside fenced code (including unclosed fences while
    // typing) and any block-level literal/fence delimiter span (indented code
    // blocks, tilde fences, fences inside blockquotes/lists, link titles).
    let mut skip = fenced_ranges(source);
    for span in &spans {
        if matches!(
            capture_name(span.capture_usize()),
            "text.literal" | "punctuation.delimiter"
        ) {
            skip.push(span.range());
        }
    }
    skip.sort_by_key(|r| (r.start, r.end));
    let mut merged_skip: Vec<std::ops::Range<usize>> = Vec::with_capacity(skip.len());
    for range in skip {
        if let Some(last) = merged_skip.last_mut() {
            if range.start <= last.end {
                last.end = last.end.max(range.end);
                continue;
            }
        }
        merged_skip.push(range);
    }

    with_highlighter(source.len(), |highlighter| {
        let events = match highlighter.highlight(inline, source.as_bytes(), None, None, |_| None) {
            Ok(events) => events,
            Err(_) => return,
        };
        let mut stack: Vec<u16> = Vec::with_capacity(8);
        let mut skip_idx = 0usize;
        for event in events.flatten() {
            match event {
                HighlightEvent::HighlightStart(Highlight(index)) => stack.push(index as u16),
                HighlightEvent::HighlightEnd => {
                    stack.pop();
                }
                HighlightEvent::Source { start, end } => {
                    let Some(&last) = stack.last() else {
                        continue;
                    };
                    while skip_idx < merged_skip.len() && merged_skip[skip_idx].end <= start {
                        skip_idx += 1;
                    }
                    let in_skip =
                        skip_idx < merged_skip.len() && merged_skip[skip_idx].contains(&start);
                    if start < end && !in_skip {
                        if let (Ok(start), Ok(end)) = (u32::try_from(start), u32::try_from(end)) {
                            if matches!(
                                capture_name(last as usize),
                                "punctuation.delimiter" | "punctuation.special"
                            ) {
                                spans.push(Span {
                                    start,
                                    end,
                                    capture: last,
                                });
                            } else {
                                // Emit the full active stack (outermost first)
                                // so nested inline styles like `**bold *em***`
                                // or `[**bold link**](url)` keep every layer.
                                for (i, &capture) in stack.iter().enumerate() {
                                    if !stack[..i].contains(&capture) {
                                        spans.push(Span {
                                            start,
                                            end,
                                            capture,
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    });
    // Outermost spans first: earlier start first, longer span first on equal
    // start, and stable sort preserves block-before-inline and stack order on
    // equal ranges.
    spans.sort_by_key(|s| (s.start, std::cmp::Reverse(s.end)));
    spans
}

/// Byte ranges of the content of fenced code blocks, fences included.
fn fenced_ranges(source: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut open: Option<usize> = None;
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            match open.take() {
                Some(start) => out.push(start..offset + line.len()),
                None => open = Some(offset),
            }
        }
        offset += line.len();
    }
    if let Some(start) = open {
        out.push(start..source.len());
    }
    out
}

/// Spans grouped per line, with byte offsets relative to the line start.
///
/// Stored in a flat compressed-sparse-row (CSR) layout behind an `Arc`, so
/// constructing it performs a handful of contiguous allocations rather than
/// one `Vec` per line, and cloning is an O(1) refcount bump.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct LineSpans {
    #[serde(default)]
    empty_lines: usize,
    inner: Option<Arc<LineSpansInner>>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct LineSpansInner {
    spans: Vec<Span>,
    /// Start index in `spans` for each line, plus trailing sentinel `spans.len()`.
    offsets: Vec<u32>,
}

impl LineSpans {
    pub fn new(source: &str, spans: &[Span]) -> Self {
        let bytes = source.as_bytes();
        // Fast path: empty spans require zero heap allocation, just line count.
        if spans.is_empty() {
            let line_count = if bytes.is_empty() {
                1
            } else {
                let nl = bytes.iter().filter(|&&b| b == b'\n').count();
                if bytes.last() == Some(&b'\n') {
                    nl.max(1)
                } else {
                    nl + 1
                }
            };
            return Self {
                empty_lines: line_count,
                inner: None,
            };
        }

        // Byte offset where each line starts.
        let mut starts = Vec::with_capacity((bytes.len() / 32).max(2));
        starts.push(0usize);
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                starts.push(i + 1);
            }
        }
        let line_count = if bytes.is_empty() {
            1
        } else if bytes.last() == Some(&b'\n') {
            (starts.len() - 1).max(1)
        } else {
            starts.len()
        };

        // Helper: find line index of `pos` using a monotonic cursor when possible.
        let find_line = |pos: usize, cursor: &mut usize| -> usize {
            let mut c = *cursor;
            if c < starts.len() && pos >= starts[c] {
                while c + 1 < starts.len() && starts[c + 1] <= pos {
                    c += 1;
                }
                *cursor = c;
                c
            } else {
                let line = match starts.binary_search(&pos) {
                    Ok(i) => i,
                    Err(i) => i.saturating_sub(1),
                };
                *cursor = line;
                line
            }
        };

        let line_end_for = |line: usize| -> usize {
            let line_start = starts[line];
            let next_start = starts.get(line + 1).copied();
            let mut line_end = next_start
                .unwrap_or(bytes.len() + 1)
                .saturating_sub(1)
                .min(bytes.len());
            if next_start.is_some() && line_end > line_start && bytes[line_end - 1] == b'\r' {
                line_end -= 1;
            }
            line_end
        };

        // Pass 1: count pieces per line into CSR offsets.
        let mut offsets = vec![0u32; line_count + 1];
        let mut cursor = 0usize;
        for span in spans {
            let span_start = span.start as usize;
            let span_end = span.end as usize;
            let line = find_line(span_start, &mut cursor);
            if line >= line_count {
                continue;
            }
            let mut current_line = line;
            let mut start = span_start;
            while start < span_end && current_line < line_count {
                let line_end = line_end_for(current_line);
                if span_end.min(line_end) > start {
                    offsets[current_line + 1] += 1;
                }
                current_line += 1;
                start = starts.get(current_line).copied().unwrap_or(span_end);
            }
        }

        // Prefix sum to get starting offsets per line.
        let mut total = 0u32;
        for slot in &mut offsets {
            total += *slot;
            *slot = total;
        }
        let total_spans = total as usize;
        if total_spans == 0 {
            return Self {
                empty_lines: line_count,
                inner: None,
            };
        }

        // Pass 2: scatter pieces into the flat buffer, preserving per-line order.
        let mut packed = vec![
            Span {
                start: 0,
                end: 0,
                capture: 0,
            };
            total_spans
        ];
        let mut write_pos = offsets[..line_count].to_vec();
        cursor = 0;
        for span in spans {
            let span_start = span.start as usize;
            let span_end = span.end as usize;
            let line = find_line(span_start, &mut cursor);
            if line >= line_count {
                continue;
            }
            let mut current_line = line;
            let mut start = span_start;
            while start < span_end && current_line < line_count {
                let line_start = starts[current_line];
                let line_end = line_end_for(current_line);
                let piece_end = span_end.min(line_end);
                if piece_end > start {
                    let dst = write_pos[current_line] as usize;
                    packed[dst] = Span {
                        start: (start - line_start) as u32,
                        end: (piece_end - line_start) as u32,
                        capture: span.capture,
                    };
                    write_pos[current_line] += 1;
                }
                current_line += 1;
                start = starts.get(current_line).copied().unwrap_or(span_end);
            }
        }

        Self {
            empty_lines: 0,
            inner: Some(Arc::new(LineSpansInner {
                spans: packed,
                offsets,
            })),
        }
    }

    pub fn line(&self, line: usize) -> &[Span] {
        let Some(inner) = self.inner.as_deref() else {
            return &[];
        };
        if line + 1 < inner.offsets.len() {
            let start = inner.offsets[line] as usize;
            let end = inner.offsets[line + 1] as usize;
            &inner.spans[start..end]
        } else {
            &[]
        }
    }

    pub fn len(&self) -> usize {
        self.inner.as_deref().map_or(self.empty_lines, |inner| {
            inner.offsets.len().saturating_sub(1)
        })
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_highlighting_covers_headings_inline_styles_and_skips_fences() {
        let src = "# Title\n\nplain **bold** and `code` and *em*\n\n```\n**not bold**\n```\n";
        let spans = highlight_markdown(src);
        let names: Vec<(&str, &str)> = spans
            .iter()
            .map(|s| (super::capture_name(s.capture_usize()), &src[s.range()]))
            .collect();
        assert!(names.contains(&("text.title", "Title")), "{names:?}");
        assert!(names.contains(&("text.strong", "bold")), "{names:?}");
        assert!(names.contains(&("text.literal", "code")), "{names:?}");
        assert!(names.contains(&("text.emphasis", "em")), "{names:?}");
        // Inside a fence the block grammar's literal wins; nothing there is
        // strong.
        assert!(
            names.contains(&("text.literal", "**not bold**\n")),
            "{names:?}"
        );
        assert!(
            !names
                .iter()
                .any(|(n, t)| *n == "text.strong" && t.contains("not bold")),
            "{names:?}"
        );
    }

    #[test]
    fn markdown_highlighting_orders_nested_spans_outermost_first_and_skips_code_blocks() {
        let src = concat!(
            "### `RetentionIterator` fix alone is not enough\n",
            "plain **bold *em* and `code` bold** and ***both***\n",
            "[**bold link**](https://example.com)\n",
            "\n",
            "    **indented not bold**\n",
            "\n",
            "~~~\n",
            "**tilde not bold**\n",
            "~~~\n",
        );
        let spans = highlight_markdown(src);
        let names: Vec<(&str, &str)> = spans
            .iter()
            .map(|s| (super::capture_name(s.capture_usize()), &src[s.range()]))
            .collect();

        // Heading text starts at the exact same byte as the opening backtick;
        // `text.title` must precede the narrower inline spans.
        let title_pos = names
            .iter()
            .position(|&(n, t)| {
                n == "text.title" && t == "`RetentionIterator` fix alone is not enough"
            })
            .unwrap_or_else(|| panic!("missing text.title in {names:?}"));
        let tick_pos = names
            .iter()
            .position(|&(n, t)| n == "punctuation.delimiter" && t == "`")
            .unwrap_or_else(|| panic!("missing backtick delimiter in {names:?}"));
        assert!(
            title_pos < tick_pos,
            "outer text.title must precede inner delimiter: {names:?}"
        );

        // Nested inline styles keep every enclosing capture.
        assert!(names.contains(&("text.strong", "em")), "{names:?}");
        assert!(names.contains(&("text.emphasis", "em")), "{names:?}");
        assert!(names.contains(&("text.strong", "code")), "{names:?}");
        assert!(names.contains(&("text.literal", "code")), "{names:?}");
        assert!(names.contains(&("text.emphasis", "both")), "{names:?}");
        assert!(names.contains(&("text.strong", "both")), "{names:?}");
        assert!(
            names.contains(&("text.reference", "bold link")),
            "{names:?}"
        );
        assert!(names.contains(&("text.strong", "bold link")), "{names:?}");

        // Indented code blocks and tilde fences do not get inline emphasis.
        assert!(
            !names
                .iter()
                .any(|(n, t)| *n == "text.strong" && t.contains("not bold")),
            "{names:?}"
        );
    }

    fn capture_name(span: &Span) -> &'static str {
        CAPTURES[span.capture_usize()]
    }

    #[test]
    fn extensions_select_a_grammar() {
        assert_eq!(Language::from_path("src/main.rs"), Some(Language::Rust));
        assert_eq!(Language::from_path("Cargo.toml"), Some(Language::Toml));
        assert_eq!(Language::from_path("a/b/c.json"), Some(Language::Json));
        assert_eq!(Language::from_path("README.md"), Some(Language::Markdown));
        assert_eq!(Language::from_path("ci.yml"), Some(Language::Yaml));
        assert_eq!(Language::from_path("cmd/main.go"), Some(Language::Go));
        assert_eq!(
            Language::from_path("src/index.js"),
            Some(Language::JavaScript)
        );
        assert_eq!(
            Language::from_path("src/App.jsx"),
            Some(Language::JavaScript)
        );
        assert_eq!(Language::from_path("lib/a.mjs"), Some(Language::JavaScript));
        assert_eq!(
            Language::from_path("src/index.ts"),
            Some(Language::TypeScript)
        );
        assert_eq!(
            Language::from_path("src/a.d.mts"),
            Some(Language::TypeScript)
        );
        assert_eq!(Language::from_path("src/App.tsx"), Some(Language::Tsx));
        assert_eq!(Language::from_path("src/Main.java"), Some(Language::Java));
        assert_eq!(
            Language::from_path("jdt://contents/java.base/java.util/List.class"),
            Some(Language::Java)
        );
        assert_eq!(Language::from_path("app/main.py"), Some(Language::Python));
        assert_eq!(Language::from_path("app/stubs.pyi"), Some(Language::Python));
        assert_eq!(Language::from_path("app/gui.pyw"), Some(Language::Python));
        assert_eq!(
            Language::from_path("src/app/core.clj"),
            Some(Language::Clojure)
        );
        assert_eq!(
            Language::from_path("src/app/ui.cljs"),
            Some(Language::Clojure)
        );
        assert_eq!(
            Language::from_path("src/app/db.cljc"),
            Some(Language::Clojure)
        );
        assert_eq!(Language::from_path("deps.edn"), Some(Language::Clojure));
        assert_eq!(Language::from_path("bb/tasks.bb"), Some(Language::Clojure));
    }

    #[test]
    fn a_fence_names_its_grammar() {
        assert_eq!(Language::from_fence("Go"), Some(Language::Go));
        assert_eq!(Language::from_fence("ts"), Some(Language::TypeScript));
        assert_eq!(Language::from_fence("tsx"), Some(Language::Tsx));
        assert_eq!(
            Language::from_fence("javascript"),
            Some(Language::JavaScript)
        );
        assert_eq!(Language::from_fence("java"), Some(Language::Java));
        assert_eq!(Language::from_fence("python"), Some(Language::Python));
        assert_eq!(Language::from_fence("py"), Some(Language::Python));
        assert_eq!(Language::from_fence("Clojure"), Some(Language::Clojure));
        assert_eq!(Language::from_fence("edn"), Some(Language::Clojure));
        assert_eq!(Language::from_fence("diff"), None);
    }

    #[test]
    fn cargo_lock_is_toml_despite_its_extension() {
        assert_eq!(Language::from_path("Cargo.lock"), Some(Language::Toml));
    }

    #[test]
    fn unknown_extensions_render_as_plain_text() {
        assert_eq!(Language::from_path("LICENSE"), None);
        assert_eq!(Language::from_path("a.xyz"), None);
    }

    #[test]
    fn rust_keywords_and_strings_are_captured() {
        let src = r#"fn main() { let x = "hello"; }"#;
        let spans = highlight(Language::Rust, src);
        assert!(!spans.is_empty(), "the rust grammar produced no spans");

        let names: Vec<&str> = spans.iter().map(capture_name).collect();
        assert!(names.iter().any(|n| n.starts_with("keyword")), "{names:?}");
        assert!(names.iter().any(|n| n.starts_with("string")), "{names:?}");
    }

    #[test]
    fn python_keywords_functions_strings_and_comments_are_captured() {
        let src = "# a note\ndef greet(name):\n    return \"hi\"\n";
        let spans = highlight(Language::Python, src);
        let names: Vec<(&str, &str)> = spans
            .iter()
            .map(|s| (capture_name(s), &src[s.range()]))
            .collect();
        assert!(names.contains(&("keyword", "def")), "{names:?}");
        assert!(names.contains(&("function", "greet")), "{names:?}");
        assert!(names.contains(&("string", "\"hi\"")), "{names:?}");
        assert!(names.contains(&("comment", "# a note")), "{names:?}");
    }

    #[test]
    fn clojure_forms_calls_and_literals_are_captured() {
        let src = r#"(ns app.core
  (:require [clojure.string :as str]))

;; a note
(defn- greet
  "Says hi."
  [^String name & more]
  (when (str/blank? name)
    (throw (IllegalArgumentException. "no name")))
  (.toUpperCase (str "hi " name \! nil true 1.5 #"\d+" *out*)))

(defrecord Point [x y])
#_(ignored "form")
#{1 2} #(inc %) @state 'sym #inst "2026-10-27"
"#;
        let spans = highlight(Language::Clojure, src);
        let names: Vec<(&str, &str)> = spans
            .iter()
            .map(|s| (capture_name(s), &src[s.range()]))
            .collect();
        let expected = [
            ("keyword", "ns"),
            ("type", "app.core"),
            ("constant", ":require"),
            ("comment", ";; a note\n"),
            ("keyword", "defn-"),
            ("function", "greet"),
            ("string", "\"Says hi.\""),
            ("type", "String"),
            ("operator", "^"),
            ("operator", "&"),
            ("keyword", "when"),
            ("function", "str"),
            ("function", "/"),
            ("function", "blank?"),
            ("keyword", "throw"),
            ("constructor", "IllegalArgumentException."),
            ("function.method", ".toUpperCase"),
            ("string", "\\!"),
            ("constant.builtin", "nil"),
            ("constant.builtin", "true"),
            ("number", "1.5"),
            ("string.special", "#\"\\d+\""),
            ("variable.builtin", "*out*"),
            ("keyword", "defrecord"),
            ("type", "Point"),
            ("comment", "#_"),
            ("punctuation.bracket", "#"),
            ("punctuation.bracket", "("),
            ("operator", "@"),
            ("operator", "'"),
            ("type", "inst"),
            ("function", "inc"),
        ];
        for pair in expected {
            assert!(names.contains(&pair), "{pair:?} missing from {names:?}");
        }
        // Not a call, so not a function: an argument, and a symbol in a
        // vector.
        assert!(!names.iter().any(|(_, t)| *t == "name"), "{names:?}");
        assert!(!names.contains(&("function", "x")), "{names:?}");
    }

    #[test]
    fn a_clojure_package_is_a_type_and_only_def_and_a_word_is_a_def() {
        let src = r#"(ns app (:import (java.net URI)))
(java.util.Date. 0)
(Math/abs -1)
Math/PI
(default-config opts)
(def-locals* "-")
(deftest parses)
"#;
        let spans = highlight(Language::Clojure, src);
        let names: Vec<(&str, &str)> = spans
            .iter()
            .map(|s| (capture_name(s), &src[s.range()]))
            .collect();
        for pair in [
            ("type", "java.net"),
            ("type", "URI"),
            ("constructor", "java.util.Date."),
            ("type", "Math"),
            ("function", "abs"),
            ("type", "PI"),
            ("function", "default-config"),
            ("function", "def-locals*"),
            ("keyword", "deftest"),
            ("function", "parses"),
        ] {
            assert!(names.contains(&pair), "{pair:?} missing from {names:?}");
        }
        assert!(
            !names.contains(&("function", "Math")),
            "Java class namespace stays a type in call position: {names:?}"
        );
        assert!(!names.iter().any(|(_, t)| *t == "opts"), "{names:?}");
    }

    #[test]
    fn rust_comments_are_captured() {
        let spans = highlight(Language::Rust, "// a note\nfn f() {}\n");
        assert!(spans.iter().any(|s| capture_name(s) == "comment"));
    }

    #[test]
    fn spans_stay_within_the_source() {
        let src = "fn main() {}\n";
        for s in highlight(Language::Rust, src) {
            assert!(s.end_usize() <= src.len());
            assert!(s.start < s.end);
        }
    }

    #[test]
    fn every_grammar_loads_and_produces_spans() {
        let cases = [
            (Language::Rust, "fn f() {}\n"),
            (Language::Json, "{\"a\": 1}\n"),
            (Language::Toml, "[table]\nkey = 1\n"),
            (Language::Yaml, "key: value\n"),
            (Language::Markdown, "# Heading\n\ntext\n"),
            (Language::Go, "package main\n\nfunc f() int { return 1 }\n"),
            (
                Language::JavaScript,
                "const a = () => <div className=\"x\">{1}</div>;\n",
            ),
            (
                Language::TypeScript,
                "interface A { b: number }\nconst c: A = { b: 1 };\n",
            ),
            (
                Language::Tsx,
                "const a = (p: { n: number }) => <b>{p.n}</b>;\n",
            ),
            (Language::Java, "class A { int f() { return 1; } }\n"),
            (Language::Python, "def f():\n    return 1\n"),
            (Language::Clojure, "(defn f [] 1)\n"),
        ];
        for (lang, src) in cases {
            assert!(
                lang.config().is_some(),
                "{} grammar failed to load",
                lang.name()
            );
            assert!(
                !highlight(lang, src).is_empty(),
                "{} produced no spans for {src:?}",
                lang.name()
            );
        }
    }

    #[test]
    fn broken_source_still_returns_rather_than_panicking() {
        let spans = highlight(Language::Rust, "fn ( { ] unclosed \"string");
        let _ = spans;
    }

    #[test]
    fn line_spans_are_relative_to_their_line() {
        let src = "fn a() {}\nfn b() {}\n";
        let spans = highlight(Language::Rust, src);
        let by_line = LineSpans::new(src, &spans);

        assert_eq!(by_line.len(), 2);
        for line in 0..2 {
            for s in by_line.line(line) {
                assert!(s.end <= 9, "line {line} span {s:?} runs past the line");
            }
        }
        assert!(!by_line.line(0).is_empty());
        assert!(!by_line.line(1).is_empty());
    }

    #[test]
    fn a_span_crossing_a_newline_is_split_per_line() {
        let src = "/* one\n   two */\nfn f() {}\n";
        let spans = highlight(Language::Rust, src);
        let by_line = LineSpans::new(src, &spans);

        // The block comment covers lines 0 and 1, and each piece must be
        // addressable in its own line's coordinates.
        assert!(!by_line.line(0).is_empty());
        assert!(!by_line.line(1).is_empty());
        for s in by_line.line(1) {
            assert!(s.start_usize() <= "   two */".len());
        }
    }

    #[test]
    fn asking_beyond_the_last_line_is_empty_not_a_panic() {
        let by_line = LineSpans::new("fn f() {}\n", &highlight(Language::Rust, "fn f() {}\n"));
        assert!(by_line.line(999).is_empty());
    }

    #[test]
    fn crlf_multiline_spans_stay_within_stripped_line_lengths() {
        let src = "/* a\r\nb */\r\n// tail\r\nfn f() {}\r\n";
        let spans = highlight(Language::Rust, src);
        let by_line = LineSpans::new(src, &spans);
        for (idx, line) in src.lines().enumerate() {
            for s in by_line.line(idx) {
                assert!(
                    s.end_usize() <= line.len(),
                    "line {idx} ({line:?}) span {s:?} exceeds line len {}",
                    line.len()
                );
            }
        }
        assert!(!by_line.line(0).is_empty());
        assert!(!by_line.line(1).is_empty());
    }

    #[test]
    fn an_empty_file_has_one_empty_line() {
        let by_line = LineSpans::new("", &[]);
        assert_eq!(by_line.len(), 1);
        assert!(by_line.line(0).is_empty());
    }
}
