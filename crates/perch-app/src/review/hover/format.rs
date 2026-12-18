//! Pretty-printing hover signatures to fit a tooltip's column width.
//!
//! Language servers frequently send function and method headers on one line
//! (`rust-analyzer`, `gopls`, `typescript-language-server`, `jdtls`) and in
//! hover pseudo-syntax that standalone language formatters reject
//! (`(method) Foo.bar`, `Main.startNew`, `bound method Foo.bar`). Rather than
//! carrying per-language syntax rules, this module parses any signature into a
//! tree of balanced delimiters (`()`, `[]`, `<>`, `{}`) and lets the standard
//! Wadler-Lindig layout engine (`pretty`) decide which groups stay flat and
//! which break across indented lines.
//!
//! Formatting touches whitespace alone: every non-whitespace token in the
//! output is identical to the input, in the same order.

use pretty::RcDoc;

/// Spaces added per indentation level, matching rust-analyzer's `where`
/// clauses, tsserver's inline object types, ty's Python hovers, and `wrap::TAB`.
const INDENT: isize = 4;

/// Columns per tab stop when measuring existing indentation (such as gopls's
/// structs and interfaces).
const TAB: usize = 4;

/// Narrowest layout width, matching `wrap::MIN_COLUMNS`.
const MIN_COLUMNS: usize = 20;

/// Minimum flat length before a single-item attached `(...)` without `: ` or
/// nested breakable delimiters is allowed to break, so short prefixes like
/// `pub(crate)` or `pub(in crate::foo)` stay flat while a long single-parameter
/// Java/Go method still wraps.
const SINGLE_ITEM_BREAK_MIN: usize = 28;

/// Format a hover signature block to fit within `columns` display columns.
pub fn signature(text: &str, columns: usize) -> String {
    let trimmed = text.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return String::new();
    }
    let width = columns.max(MIN_COLUMNS);
    let nodes = parse(trimmed);
    let doc = render_lines(&nodes, 0);
    let mut rendered = String::with_capacity(trimmed.len() + 32);
    if doc.render_fmt(width, &mut rendered).is_err() {
        return trimmed.to_string();
    }
    rendered
        .split('\n')
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, Clone)]
enum Node<'a> {
    Text(&'a str),
    Comment(&'a str),
    Sep(char),
    Newline(usize),
    Delim {
        open: char,
        close: char,
        attached: bool,
        children: Vec<Node<'a>>,
    },
}

struct Frame<'a> {
    open: char,
    close: char,
    attached: bool,
    children: Vec<Node<'a>>,
}

/// Parse `input` into a tree of balanced delimiters, keeping strings,
/// comments, arrows, comparisons, and Rust lifetimes intact.
fn parse<'a>(input: &'a str) -> Vec<Node<'a>> {
    let bytes = input.as_bytes();
    let mut stack: Vec<Frame<'a>> = vec![Frame {
        open: '\0',
        close: '\0',
        attached: false,
        children: Vec::new(),
    }];
    let mut i = 0usize;
    let mut text_start = 0usize;

    let flush = |stack: &mut [Frame<'a>], text_start: &mut usize, end: usize| {
        if *text_start < end {
            stack
                .last_mut()
                .unwrap()
                .children
                .push(Node::Text(&input[*text_start..end]));
            *text_start = end;
        }
    };

    while i < bytes.len() {
        let b = bytes[i];

        // Line breaks: record measured leading indentation of the next line.
        if b == b'\n' || (b == b'\r' && bytes.get(i + 1) == Some(&b'\n')) {
            flush(&mut stack, &mut text_start, i);
            i += if b == b'\r' { 2 } else { 1 };
            let mut indent = 0usize;
            while i < bytes.len() {
                match bytes[i] {
                    b' ' => {
                        indent += 1;
                        i += 1;
                    }
                    b'\t' => {
                        indent += TAB - indent % TAB;
                        i += 1;
                    }
                    _ => break,
                }
            }
            stack
                .last_mut()
                .unwrap()
                .children
                .push(Node::Newline(indent));
            text_start = i;
            continue;
        }

        // Line comments: opaque until the end of the line.
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            flush(&mut stack, &mut text_start, i);
            let start = i;
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            stack
                .last_mut()
                .unwrap()
                .children
                .push(Node::Comment(&input[start..i]));
            text_start = i;
            continue;
        }

        // Block comments: opaque until `*/` (multiline ones split on `\n` so
        // `pretty` tracks column width accurately).
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            flush(&mut stack, &mut text_start, i);
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            push_opaque(&mut stack.last_mut().unwrap().children, &input[start..i]);
            text_start = i;
            continue;
        }

        // Double-quoted strings.
        if b == b'"' {
            flush(&mut stack, &mut text_start, i);
            let start = i;
            i = scan_quoted(bytes, i, b'"', true);
            push_opaque(&mut stack.last_mut().unwrap().children, &input[start..i]);
            text_start = i;
            continue;
        }

        // Backtick strings (Go raw strings / JS template literals).
        if b == b'`' {
            flush(&mut stack, &mut text_start, i);
            let start = i;
            i = scan_quoted(bytes, i, b'`', false);
            push_opaque(&mut stack.last_mut().unwrap().children, &input[start..i]);
            text_start = i;
            continue;
        }

        // Single-quoted strings / char literals, leaving Rust lifetimes like
        // `'a` or `'static` untouched.
        if b == b'\'' {
            if let Some(end) = scan_single_quoted(input, i) {
                flush(&mut stack, &mut text_start, i);
                stack
                    .last_mut()
                    .unwrap()
                    .children
                    .push(Node::Text(&input[i..end]));
                i = end;
                text_start = i;
                continue;
            }
            i += 1;
            continue;
        }

        // Two-character arrows and comparison operators are never delimiters.
        if matches!(
            (b, bytes.get(i + 1)),
            (b'-', Some(b'>'))
                | (b'=', Some(b'>'))
                | (b'<', Some(b'-'))
                | (b'<', Some(b'='))
                | (b'>', Some(b'='))
        ) {
            i += 2;
            continue;
        }

        // Opening delimiters.
        if let Some(close) = closing_for(b) {
            // Spaced ` < ` is a comparison operator, never a generic list.
            if b == b'<'
                && input[..i]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace)
                && input[i + 1..]
                    .chars()
                    .next()
                    .is_some_and(char::is_whitespace)
            {
                i += 1;
                continue;
            }
            flush(&mut stack, &mut text_start, i);
            let attached = input[..i].chars().next_back().is_some_and(|c| {
                !c.is_whitespace()
                    && !matches!(
                        c,
                        '(' | '[' | '{' | '<' | ',' | ';' | ':' | '=' | '|' | '&' | '*' | '!'
                    )
            });
            stack.push(Frame {
                open: b as char,
                close,
                attached,
                children: Vec::new(),
            });
            i += 1;
            text_start = i;
            continue;
        }

        // Separators inside delimiter frames.
        if b == b',' && stack.len() > 1 {
            flush(&mut stack, &mut text_start, i);
            stack.last_mut().unwrap().children.push(Node::Sep(','));
            i += 1;
            text_start = i;
            continue;
        }
        if b == b';' {
            // A bare `;` directly inside a speculative `<` means `<` was a
            // comparison operator rather than a generic list.
            while stack.len() > 1 && stack.last().unwrap().open == '<' {
                flush(&mut stack, &mut text_start, i);
                unwind_top(&mut stack);
            }
            if stack.last().unwrap().open == '{' {
                flush(&mut stack, &mut text_start, i);
                stack.last_mut().unwrap().children.push(Node::Sep(';'));
                i += 1;
                text_start = i;
                continue;
            }
            i += 1;
            continue;
        }

        // Closing delimiters.
        if matches!(b, b')' | b']' | b'}' | b'>') {
            let ch = b as char;
            if let Some(match_idx) = find_matching_frame(&stack, ch) {
                flush(&mut stack, &mut text_start, i);
                while stack.len() - 1 > match_idx {
                    unwind_top(&mut stack);
                }
                let frame = stack.pop().unwrap();
                stack.last_mut().unwrap().children.push(Node::Delim {
                    open: frame.open,
                    close: frame.close,
                    attached: frame.attached,
                    children: frame.children,
                });
                i += 1;
                text_start = i;
                continue;
            }
            i += 1;
            continue;
        }

        i += input[i..].chars().next().map_or(1, char::len_utf8);
    }

    flush(&mut stack, &mut text_start, bytes.len());
    while stack.len() > 1 {
        unwind_top(&mut stack);
    }
    stack.pop().unwrap().children
}

fn closing_for(b: u8) -> Option<char> {
    match b {
        b'(' => Some(')'),
        b'[' => Some(']'),
        b'{' => Some('}'),
        b'<' => Some('>'),
        _ => None,
    }
}

/// Find the topmost frame closed by `ch`, skipping over unclosed speculative
/// `<` frames so an unmatched `<` (e.g. `a<b`) does not prevent closing an
/// enclosing `(...)` or `[...]`.
fn find_matching_frame(stack: &[Frame<'_>], ch: char) -> Option<usize> {
    for idx in (1..stack.len()).rev() {
        if stack[idx].close == ch {
            return Some(idx);
        }
        if stack[idx].open != '<' {
            return None;
        }
    }
    None
}

/// Unwind an unclosed frame into its parent as literal text plus its children.
fn unwind_top(stack: &mut Vec<Frame<'_>>) {
    let frame = stack.pop().unwrap();
    let parent_is_root = stack.len() == 1;
    let parent_is_brace = stack.last().unwrap().open == '{';
    let parent = &mut stack.last_mut().unwrap().children;
    parent.push(Node::Text(open_str(frame.open)));
    for child in frame.children {
        match child {
            Node::Sep(',') if parent_is_root => parent.push(Node::Text(",")),
            Node::Sep(';') if !parent_is_brace => parent.push(Node::Text(";")),
            other => parent.push(other),
        }
    }
}

fn open_str(ch: char) -> &'static str {
    match ch {
        '(' => "(",
        '[' => "[",
        '{' => "{",
        '<' => "<",
        _ => "",
    }
}

fn close_str(ch: char) -> &'static str {
    match ch {
        ')' => ")",
        ']' => "]",
        '}' => "}",
        '>' => ">",
        _ => "",
    }
}

fn sep_str(ch: char) -> &'static str {
    match ch {
        ',' => ",",
        ';' => ";",
        _ => "",
    }
}

/// Push an opaque token (string literal or block comment), splitting on any
/// embedded newlines so `pretty` measures every line's width accurately.
fn push_opaque<'a>(out: &mut Vec<Node<'a>>, s: &'a str) {
    if !s.contains('\n') {
        out.push(Node::Text(s));
        return;
    }
    let mut first = true;
    for raw_line in s.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if !first {
            let trimmed = line.trim_start_matches([' ', '\t']);
            let lead = &line[..line.len() - trimmed.len()];
            out.push(Node::Newline(measure_indent(lead)));
            if !trimmed.is_empty() {
                out.push(Node::Text(trimmed));
            }
        } else if !line.is_empty() {
            out.push(Node::Text(line));
        }
        first = false;
    }
}

fn measure_indent(lead: &str) -> usize {
    let mut col = 0;
    for b in lead.bytes() {
        match b {
            b' ' => col += 1,
            b'\t' => col += TAB - col % TAB,
            _ => break,
        }
    }
    col
}

/// Scan a quoted literal starting at `start` (on `quote`), returning the byte
/// index just past the closing quote (or `bytes.len()` if unclosed).
fn scan_quoted(bytes: &[u8], start: usize, quote: u8, backslash_escapes: bool) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if backslash_escapes && b == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        i += 1;
        if b == quote {
            return i;
        }
    }
    bytes.len()
}

/// Scan a single-quoted string or char literal at `start`, returning `None`
/// when `'` begins a Rust lifetime (e.g. `'a`, `'static`, `&'a str`, `<'a, 'b>`).
fn scan_single_quoted(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let rest = &input[start + 1..];

    // Escape char literal like `'\n'`, `'\''`, `'\u{1234}'`.
    if rest.starts_with('\\') {
        let mut i = start + 2;
        if i < bytes.len() {
            i += input[i..].chars().next().map_or(1, char::len_utf8);
        }
        while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
            if bytes[i] == b'\'' {
                return Some(i + 1);
            }
            i += 1;
        }
        return None;
    }

    // Immediately after `&` or `<`, `'ident` without an immediate closing `'`
    // is a Rust lifetime (`&'a`, `<'a, 'b>`, `<'static>`).
    let prev = input[..start].chars().next_back();
    if matches!(prev, Some('&' | '<')) {
        let ident_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        if ident_len > 0 {
            let after = start + 1 + ident_len;
            return (bytes.get(after) == Some(&b'\'')).then_some(after + 1);
        }
    }

    // General single-quoted literal on the same line: require a closing `'`
    // not immediately followed by an identifier character, so lifetimes in
    // `for<'a, 'b>` or `T: 'a + 'b` never pair up across their commas.
    let mut i = start + 1;
    while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == b'\'' {
            let next = input[i + 1..].chars().next();
            if !next.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                return Some(i + 1);
            }
            return None;
        }
        i += 1;
    }
    None
}

/// Render a slice of nodes that may contain explicit `Node::Newline` breaks,
/// preserving relative indentation against `base_indent`.
fn render_lines<'a>(nodes: &[Node<'a>], base_indent: usize) -> RcDoc<'a, ()> {
    let mut doc = RcDoc::nil();
    let mut iter = split_lines(nodes).into_iter();
    if let Some((_, first)) = iter.next() {
        doc = render_inline(first, base_indent);
    }
    for (line_indent, line_nodes) in iter {
        let rel = line_indent.saturating_sub(base_indent) as isize;
        if line_nodes.is_empty() {
            doc = doc.append(RcDoc::hardline());
        } else {
            let line_doc = render_inline(line_nodes, line_indent);
            doc = doc.append(RcDoc::hardline().append(line_doc).nest(rel));
        }
    }
    doc
}

/// Split `nodes` on top-level `Node::Newline` into `(line_indent, slice)` pairs.
fn split_lines<'a, 'b>(nodes: &'b [Node<'a>]) -> Vec<(usize, &'b [Node<'a>])> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut indent = 0usize;
    for (idx, node) in nodes.iter().enumerate() {
        if let Node::Newline(next_indent) = *node {
            lines.push((indent, &nodes[start..idx]));
            start = idx + 1;
            indent = next_indent;
        }
    }
    lines.push((indent, &nodes[start..]));
    lines
}

fn render_inline<'a>(nodes: &[Node<'a>], base_indent: usize) -> RcDoc<'a, ()> {
    let mut doc = RcDoc::nil();
    for node in nodes {
        doc = doc.append(match node {
            Node::Text(s) => RcDoc::text(*s),
            Node::Comment(s) => RcDoc::text(*s),
            Node::Sep(c) => RcDoc::text(sep_str(*c)),
            Node::Newline(_) => RcDoc::hardline(),
            Node::Delim {
                open,
                close,
                attached,
                children,
            } => render_delim(*open, *close, *attached, children, base_indent),
        });
    }
    doc
}

fn render_delim<'a>(
    open: char,
    close: char,
    attached: bool,
    children: &[Node<'a>],
    base_indent: usize,
) -> RcDoc<'a, ()> {
    if is_blank(children) {
        return RcDoc::text(open_str(open)).append(RcDoc::text(close_str(close)));
    }

    // Preserve already-multiline brace blocks (structs, enums, interfaces,
    // TypeScript inline object types) and multiline delimited blocks that
    // carry line comments, shifting them by the enclosing indent and
    // formatting any long single-line items inside them.
    if (open == '{' || has_top_comment(children)) && has_top_newline(children) {
        return render_multiline_delim(open, close, children, base_indent);
    }

    // Determine whether this delimiter holds a separated list.
    let sep = if has_top_sep(children, ',') {
        Some(',')
    } else if open == '{' && has_top_sep(children, ';') {
        Some(';')
    } else {
        None
    };

    let mut raw_items: Vec<&[Node<'a>]> = match sep {
        Some(sep_ch) => split_sep(children, sep_ch),
        None => vec![children],
    };

    let mut trailing_sep = false;
    if sep.is_some() && raw_items.len() >= 2 && is_blank(raw_items.last().unwrap()) {
        raw_items.pop();
        trailing_sep = true;
    }

    let breakable = is_breakable(open, attached, &raw_items, trailing_sep);
    if !breakable {
        return RcDoc::text(open_str(open))
            .append(render_lines(children, base_indent))
            .append(RcDoc::text(close_str(close)));
    }

    let pad_flat = open == '{' && starts_with_space(children);
    let inner_pad = if pad_flat {
        RcDoc::line()
    } else {
        RcDoc::line_()
    };
    let sep_doc = sep.map(|c| RcDoc::text(sep_str(c)));

    let mut body = RcDoc::nil();
    for (idx, raw) in raw_items.iter().enumerate() {
        if idx > 0 {
            if let Some(ref s) = sep_doc {
                body = body.append(s.clone()).append(RcDoc::line());
            }
        }
        let (trimmed, item_base) = trim_item(raw, base_indent);
        body = body.append(render_trimmed_item(trimmed, item_base));
    }
    if trailing_sep {
        if let Some(ref s) = sep_doc {
            body = body.append(s.clone());
        }
    }

    RcDoc::text(open_str(open))
        .append(inner_pad.clone().append(body).nest(INDENT))
        .append(inner_pad)
        .append(RcDoc::text(close_str(close)))
        .group()
}

fn render_multiline_delim<'a>(
    open: char,
    close: char,
    children: &[Node<'a>],
    base_indent: usize,
) -> RcDoc<'a, ()> {
    let lines = split_lines(children);
    let mut doc = RcDoc::text(open_str(open));
    if let Some((_, first)) = lines.first() {
        doc = doc.append(render_inline(first, base_indent));
    }
    let last_idx = lines.len().saturating_sub(1);
    for (idx, &(line_indent, line_nodes)) in lines.iter().enumerate().skip(1) {
        let rel = line_indent.saturating_sub(base_indent) as isize;
        if idx == last_idx {
            // Attach the closing delimiter to the final line so its
            // indentation aligns with the opening block's indent level.
            let tail = render_inline(line_nodes, line_indent).append(RcDoc::text(close_str(close)));
            doc = doc.append(RcDoc::hardline().append(tail).nest(rel));
            return doc;
        }
        if line_nodes.is_empty() {
            doc = doc.append(RcDoc::hardline());
        } else {
            let line_doc = render_inline(line_nodes, line_indent);
            doc = doc.append(RcDoc::hardline().append(line_doc).nest(rel));
        }
    }
    doc.append(RcDoc::text(close_str(close)))
}

fn is_breakable(open: char, attached: bool, items: &[&[Node<'_>]], trailing_sep: bool) -> bool {
    if items.len() >= 2 {
        return true;
    }
    let Some(&single) = items.first() else {
        return false;
    };
    if trailing_sep {
        return true;
    }
    // Don't wrap a single-item delimiter around an already-multiline brace
    // block (keeps TypeScript `Promise<{\n    ...\n}>` tight).
    if has_any_newline(single) {
        return false;
    }
    // Break an outer single-item wrapper before breaking a nested list inside
    // it (e.g. `WatchableOnceCellReader<Result<(), Error>>` or `fn f(cb: fn(a, b))`),
    // while leaving unattached prefixes like Go's `func (w *Writer[K, V])` intact.
    if (attached || contains_colon_space(single)) && contains_nested_breakable(single) {
        return true;
    }
    // Single-argument typed parameter (e.g. `foo(config: VeryLongStruct)` or
    // `Main.startNew(VeryLongConfig config)`), while leaving short prefixes
    // like `pub(crate)`, `(method)`, `(w *Writer)`, `(&self)`, `(+1 overload)`
    // atomic so long trailing tokens never split them awkwardly.
    let len = flat_len(single);
    if len >= 16 && contains_colon_space(single) {
        return true;
    }
    attached && open == '(' && len >= SINGLE_ITEM_BREAK_MIN && contains_space(single)
}

fn is_blank(nodes: &[Node<'_>]) -> bool {
    nodes.iter().all(|n| match n {
        Node::Text(s) => s.trim().is_empty(),
        Node::Newline(_) => true,
        _ => false,
    })
}

fn has_top_newline(nodes: &[Node<'_>]) -> bool {
    nodes.iter().any(|n| matches!(n, Node::Newline(_)))
}

fn has_any_newline(nodes: &[Node<'_>]) -> bool {
    nodes.iter().any(|n| match n {
        Node::Newline(_) => true,
        Node::Delim { children, .. } => has_any_newline(children),
        _ => false,
    })
}

fn has_top_comment(nodes: &[Node<'_>]) -> bool {
    nodes.iter().any(|n| matches!(n, Node::Comment(_)))
}

fn has_top_sep(nodes: &[Node<'_>], sep: char) -> bool {
    nodes.iter().any(|n| matches!(n, Node::Sep(c) if *c == sep))
}

fn starts_with_space(nodes: &[Node<'_>]) -> bool {
    matches!(
        nodes.first(),
        Some(Node::Text(s)) if s.starts_with([' ', '\t'])
    )
}

fn split_sep<'a, 'b>(nodes: &'b [Node<'a>], sep: char) -> Vec<&'b [Node<'a>]> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for (idx, node) in nodes.iter().enumerate() {
        if matches!(node, Node::Sep(c) if *c == sep) {
            out.push(&nodes[start..idx]);
            start = idx + 1;
        }
    }
    out.push(&nodes[start..]);
    out
}

fn contains_nested_breakable(nodes: &[Node<'_>]) -> bool {
    nodes.iter().any(|n| match n {
        Node::Delim {
            open,
            attached,
            children,
            ..
        } => {
            if is_blank(children) {
                return false;
            }
            if *open == '{' && has_top_newline(children) {
                return false;
            }
            let sep = if has_top_sep(children, ',') {
                Some(',')
            } else if *open == '{' && has_top_sep(children, ';') {
                Some(';')
            } else {
                None
            };
            let mut items = match sep {
                Some(c) => split_sep(children, c),
                None => vec![children.as_slice()],
            };
            let mut trailing = false;
            if sep.is_some() && items.len() >= 2 && is_blank(items.last().unwrap()) {
                items.pop();
                trailing = true;
            }
            is_breakable(*open, *attached, &items, trailing)
        }
        _ => false,
    })
}

fn flat_len(nodes: &[Node<'_>]) -> usize {
    let mut total = 0usize;
    for node in nodes {
        total += match node {
            Node::Text(s) | Node::Comment(s) => s.chars().count(),
            Node::Sep(_) => 1,
            Node::Newline(_) => 1,
            Node::Delim { children, .. } => 2 + flat_len(children),
        };
    }
    total
}

fn contains_colon_space(nodes: &[Node<'_>]) -> bool {
    nodes
        .iter()
        .any(|n| matches!(n, Node::Text(s) if s.contains(": ")))
}

fn contains_space(nodes: &[Node<'_>]) -> bool {
    nodes
        .iter()
        .any(|n| matches!(n, Node::Text(s) if s.trim().contains(' ')))
}

/// A slice of nodes with leading/trailing horizontal whitespace stripped off
/// its boundary `Text` nodes, plus the measured base indentation of the item's
/// opening line.
struct TrimmedItem<'a, 'b> {
    nodes: &'b [Node<'a>],
    first_trim: Option<&'a str>,
    last_trim: Option<&'a str>,
}

fn trim_item<'a, 'b>(raw: &'b [Node<'a>], fallback_indent: usize) -> (TrimmedItem<'a, 'b>, usize) {
    let mut start = 0usize;
    let mut end = raw.len();
    let mut base_indent = fallback_indent;

    while start < end {
        match raw[start] {
            Node::Newline(ind) => {
                base_indent = ind;
                start += 1;
            }
            Node::Text(s) if s.trim().is_empty() => start += 1,
            _ => break,
        }
    }
    while end > start {
        match raw[end - 1] {
            Node::Newline(_) => end -= 1,
            Node::Text(s) if s.trim().is_empty() => end -= 1,
            _ => break,
        }
    }

    let slice = &raw[start..end];
    if slice.is_empty() {
        return (
            TrimmedItem {
                nodes: slice,
                first_trim: None,
                last_trim: None,
            },
            base_indent,
        );
    }

    if slice.len() == 1 {
        let trimmed = match slice[0] {
            Node::Text(s) => Some(s.trim()),
            _ => None,
        };
        return (
            TrimmedItem {
                nodes: slice,
                first_trim: trimmed,
                last_trim: None,
            },
            base_indent,
        );
    }

    let first_trim = match slice[0] {
        Node::Text(s) => Some(s.trim_start()),
        _ => None,
    };
    let last_trim = match slice[slice.len() - 1] {
        Node::Text(s) => Some(s.trim_end()),
        _ => None,
    };
    (
        TrimmedItem {
            nodes: slice,
            first_trim,
            last_trim,
        },
        base_indent,
    )
}

fn render_trimmed_item<'a>(item: TrimmedItem<'a, '_>, base_indent: usize) -> RcDoc<'a, ()> {
    if item.nodes.is_empty() {
        return RcDoc::nil();
    }
    if item.nodes.len() == 1 {
        if let Some(s) = item.first_trim {
            return RcDoc::text(s);
        }
        return render_lines(item.nodes, base_indent);
    }

    // Replace boundary `Text` nodes with their trimmed views before rendering
    // the item's lines (preserving any internal newlines and multiline blocks).
    if item.first_trim.is_none() && item.last_trim.is_none() {
        return render_lines(item.nodes, base_indent);
    }
    let mut owned: Vec<Node<'a>> = item.nodes.to_vec();
    if let Some(s) = item.first_trim {
        owned[0] = Node::Text(s);
    }
    if let Some(s) = item.last_trim {
        let last = owned.len() - 1;
        owned[last] = Node::Text(s);
    }
    render_lines(&owned, base_indent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn non_ws(s: &str) -> String {
        s.chars().filter(|c| !c.is_whitespace()).collect()
    }

    /// Verify lossless non-whitespace preservation, idempotence, and clean
    /// line endings across multiple widths.
    fn check_invariants(input: &str) {
        let expected_tokens = non_ws(input);
        for width in [30, 50, 65, 80, 120] {
            let formatted = signature(input, width);
            assert_eq!(
                non_ws(&formatted),
                expected_tokens,
                "lost or altered tokens at width {width}:\ninput:\n{input}\noutput:\n{formatted}"
            );
            assert_eq!(
                signature(&formatted, width),
                formatted,
                "not idempotent at width {width}:\nfirst:\n{formatted}\nsecond:\n{}",
                signature(&formatted, width)
            );
            for line in formatted.split('\n') {
                assert_eq!(
                    line,
                    line.trim_end(),
                    "trailing whitespace at width {width}: {line:?}"
                );
            }
        }
    }

    #[test]
    fn rust_long_fn_header_breaks_parameters_and_nested_generics() {
        let input = "pub(crate) async fn start_new(closed_result_reader: WatchableOnceCellReader<Result<(), SlateDBError>>, recorder: &MetricsRecorderHelper, last_flushed_wal_id: u64, writer_epoch: u64, table_store: Arc<WalTableStore>, max_wal_bytes_size: usize, max_wal_flushes_before_l0_flush: u64, max_flush_interval: Option<Duration>, task_executor: Arc<MessageHandlerExecutor>) -> Result<Self, SlateDBError>";
        check_invariants(input);

        // At 80 cols every parameter fits on its own line.
        assert_eq!(
            signature(input, 80),
            "\
pub(crate) async fn start_new(
    closed_result_reader: WatchableOnceCellReader<Result<(), SlateDBError>>,
    recorder: &MetricsRecorderHelper,
    last_flushed_wal_id: u64,
    writer_epoch: u64,
    table_store: Arc<WalTableStore>,
    max_wal_bytes_size: usize,
    max_wal_flushes_before_l0_flush: u64,
    max_flush_interval: Option<Duration>,
    task_executor: Arc<MessageHandlerExecutor>
) -> Result<Self, SlateDBError>"
        );

        // At 64 cols the 76-col first parameter wraps cleanly inside its outer generic.
        assert_eq!(
            signature(input, 64),
            "\
pub(crate) async fn start_new(
    closed_result_reader: WatchableOnceCellReader<
        Result<(), SlateDBError>
    >,
    recorder: &MetricsRecorderHelper,
    last_flushed_wal_id: u64,
    writer_epoch: u64,
    table_store: Arc<WalTableStore>,
    max_wal_bytes_size: usize,
    max_wal_flushes_before_l0_flush: u64,
    max_flush_interval: Option<Duration>,
    task_executor: Arc<MessageHandlerExecutor>
) -> Result<Self, SlateDBError>"
        );
    }

    #[test]
    fn rust_where_clause_lifetimes_and_short_sigs() {
        let with_where = "\
async fn start_new<T, E, F>(closed_result_reader: Arc<Result<(), E>>, recorder: &HashMap<String, Vec<T>>, last_flushed_wal_id: u64, writer_epoch: u64, max_wal_bytes_size: usize, callback: F) -> Result<Self, E>
where
    T: Clone + Send + Sync + 'static,
    E: std::fmt::Debug + Send,
    F: FnMut(u64, &str) -> Result<(), E>,";
        check_invariants(with_where);
        assert_eq!(
            signature(with_where, 65),
            "\
async fn start_new<T, E, F>(
    closed_result_reader: Arc<Result<(), E>>,
    recorder: &HashMap<String, Vec<T>>,
    last_flushed_wal_id: u64,
    writer_epoch: u64,
    max_wal_bytes_size: usize,
    callback: F
) -> Result<Self, E>
where
    T: Clone + Send + Sync + 'static,
    E: std::fmt::Debug + Send,
    F: FnMut(u64, &str) -> Result<(), E>,"
        );

        // Lifetimes are never mistaken for single-quoted strings.
        let lifetimes = "pub fn transform<'a, 'b: 'a, F>(input: &'a str, scratch: &'b mut String, f: F) -> &'a str";
        check_invariants(lifetimes);
        assert_eq!(
            signature(lifetimes, 50),
            "\
pub fn transform<'a, 'b: 'a, F>(
    input: &'a str,
    scratch: &'b mut String,
    f: F
) -> &'a str"
        );

        // Short signatures stay on one line, and 1-tuples keep their comma.
        let short = "pub async fn flush(&self) -> Result<(u64,), crate::Error>";
        check_invariants(short);
        assert_eq!(signature(short, 65), short);

        // `pub(crate)` and `pub(in ...)` stay flat even before a long name.
        let vis = "pub(crate) async fn very_long_function_name_exceeding_width_limit(a: u64, b: u64) -> Result<(), Error>";
        check_invariants(vis);
        assert!(signature(vis, 50).starts_with("pub(crate) async fn very_long_function_name"));

        // Fixed-size array `[u8; N]` is never split on `;`.
        let arr = "pub fn copy_into<const N: usize>(src: &[u8; N], dst: &mut [u8; N], offset: usize) -> Result<usize, Error>";
        check_invariants(arr);
        assert_eq!(
            signature(arr, 60),
            "\
pub fn copy_into<const N: usize>(
    src: &[u8; N],
    dst: &mut [u8; N],
    offset: usize
) -> Result<usize, Error>"
        );
    }

    #[test]
    fn go_method_generics_channels_and_interface_hover() {
        let method = "func (w *Writer) StartNew(ctx context.Context, recorder map[string][]int, lastFlushedID uint64, writerEpoch uint64, maxWalBytesSize int, callback func(id uint64, name string) error) (*Writer, error)";
        check_invariants(method);
        assert_eq!(
            signature(method, 65),
            "\
func (w *Writer) StartNew(
    ctx context.Context,
    recorder map[string][]int,
    lastFlushedID uint64,
    writerEpoch uint64,
    maxWalBytesSize int,
    callback func(id uint64, name string) error
) (*Writer, error)"
        );

        // Generic receiver is never broken as `func (\n    w *Writer...`, and
        // stays flat on line 1 whenever the method header fits.
        let generic_recv = "func (w *Writer[K, V]) VeryLongMethodNameForTestingReceiverHandling(ctx context.Context, key K, val V) error";
        check_invariants(generic_recv);
        assert!(signature(generic_recv, 72).starts_with("func (w *Writer[K, V]) VeryLong"));
        assert!(!signature(generic_recv, 50).starts_with("func (\n"));

        // gopls instantiated generic hover with trailing comment line.
        let generic_comment = "\
func GenericFn(items map[string][]int, filter func(string, int) bool, maxItems int, fallback int) (result []int, matched int, err error)
// func[K comparable, V any](items map[K][]V, filter func(K, V) bool, maxItems int, fallback V) (result []V, matched int, err error)";
        check_invariants(generic_comment);
        assert_eq!(
            signature(generic_comment, 65),
            "\
func GenericFn(
    items map[string][]int,
    filter func(string, int) bool,
    maxItems int,
    fallback int
) (result []int, matched int, err error)
// func[K comparable, V any](items map[K][]V, filter func(K, V) bool, maxItems int, fallback V) (result []V, matched int, err error)"
        );

        // Channel directions `<-chan` / `chan<-` are not treated as `<`.
        let channels = "func (s *Server) Stream(ctx context.Context, incoming <-chan Event, outgoing chan<- Response, done <-chan struct{}, opts ...Option) error";
        check_invariants(channels);
        assert_eq!(
            signature(channels, 60),
            "\
func (s *Server) Stream(
    ctx context.Context,
    incoming <-chan Event,
    outgoing chan<- Response,
    done <-chan struct{},
    opts ...Option
) error"
        );

        // Interface hover indents long methods inside `{ ... }`.
        let iface = "type Runner interface {\n\tRun(ctx string, input []byte, timeout int, retries int) (output []byte, err error)\n}";
        check_invariants(iface);
        assert_eq!(
            signature(iface, 55),
            "\
type Runner interface {
    Run(
        ctx string,
        input []byte,
        timeout int,
        retries int
    ) (output []byte, err error)
}"
        );
    }

    #[test]
    fn typescript_method_inline_objects_arrows_and_overloads() {
        let method = "\
(method) Writer.startNew<T extends Record<string, unknown>, E = Error>(closedResultReader: Promise<T | null>, recorder: Map<string, Array<T>>, lastFlushedWalId: bigint, writerEpoch: number, options: {
    maxWalBytesSize: number;
    maxFlushIntervalMs?: number;
}, callback: (id: bigint, name: string) => Promise<void>): Promise<{
    writer: Writer;
    error?: E;
}>";
        check_invariants(method);
        assert_eq!(
            signature(method, 65),
            "\
(method) Writer.startNew<
    T extends Record<string, unknown>,
    E = Error
>(
    closedResultReader: Promise<T | null>,
    recorder: Map<string, Array<T>>,
    lastFlushedWalId: bigint,
    writerEpoch: number,
    options: {
        maxWalBytesSize: number;
        maxFlushIntervalMs?: number;
    },
    callback: (id: bigint, name: string) => Promise<void>
): Promise<{
    writer: Writer;
    error?: E;
}>"
        );

        let arrow = "const arrowFn: (firstParam: string, secondParam: number, thirdParam: boolean, fourthParam: Map<string, number>) => Promise<string>";
        check_invariants(arrow);
        assert_eq!(
            signature(arrow, 65),
            "\
const arrowFn: (
    firstParam: string,
    secondParam: number,
    thirdParam: boolean,
    fourthParam: Map<string, number>
) => Promise<string>"
        );

        let overloaded = "function overloaded(a: string, b: number, c: boolean, d: Record<string, string>): number (+1 overload)";
        check_invariants(overloaded);
        assert_eq!(
            signature(overloaded, 65),
            "\
function overloaded(
    a: string,
    b: number,
    c: boolean,
    d: Record<string, string>
): number (+1 overload)"
        );

        // Single-quoted string literal unions and single-line semicolon object types.
        let req = "(method) HttpClient.request<TResponse = unknown, TBody = Record<string, unknown>>(method: 'GET' | 'POST' | 'PUT' | 'DELETE', url: string, options?: { headers?: Record<string, string>; body?: TBody; timeoutMs?: number; }): Promise<Response<TResponse>>";
        check_invariants(req);
        assert_eq!(
            signature(req, 65),
            "\
(method) HttpClient.request<
    TResponse = unknown,
    TBody = Record<string, unknown>
>(
    method: 'GET' | 'POST' | 'PUT' | 'DELETE',
    url: string,
    options?: {
        headers?: Record<string, string>;
        body?: TBody;
        timeoutMs?: number;
    }
): Promise<Response<TResponse>>"
        );
    }

    #[test]
    fn java_method_generics_annotations_and_throws() {
        let method = "<?, Exception> Map<String, List<?>> Main.startNew(List<?> closedResultReader, Map<String, Integer> recorder, long lastFlushedWalId, long writerEpoch, int maxWalBytesSize, BiFunction<Long, String, Boolean> callback) throws IOException, IllegalArgumentException";
        check_invariants(method);
        assert_eq!(
            signature(method, 65),
            "\
<?, Exception> Map<String, List<?>> Main.startNew(
    List<?> closedResultReader,
    Map<String, Integer> recorder,
    long lastFlushedWalId,
    long writerEpoch,
    int maxWalBytesSize,
    BiFunction<Long, String, Boolean> callback
) throws IOException, IllegalArgumentException"
        );

        // Single long Java parameter wraps cleanly without inventing commas.
        let single_param = "public ResponseEntity<AuditReport> AuditController.generateReport(VeryLongAuditReportRequestConfiguration configuration) throws IOException";
        check_invariants(single_param);
        assert_eq!(
            signature(single_param, 70),
            "\
public ResponseEntity<AuditReport> AuditController.generateReport(
    VeryLongAuditReportRequestConfiguration configuration
) throws IOException"
        );
    }

    #[test]
    fn python_single_and_multiline_signatures() {
        let single =
            "def medium(alpha: str, beta: int, gamma: float, delta: bool) -> dict[str, int]";
        check_invariants(single);
        assert_eq!(
            signature(single, 60),
            "\
def medium(
    alpha: str,
    beta: int,
    gamma: float,
    delta: bool
) -> dict[str, int]"
        );

        // ty's already-multiline bound method stays tidy at 65 cols and adapts to 45 cols.
        let ty_out = "\
bound method Writer.start_new(
    closed_result_reader: dict[str, list[tuple[int, str]]],
    recorder: dict[str, int] | None = None,
    *,
    last_flushed_wal_id: int = 0,
    writer_epoch: int = 0,
    max_wal_bytes_size: int = 1024,
    callback: ((int, str, /) -> bool) | None = None
) -> CoroutineType[Any, Any, tuple[Writer, Exception | None]]";
        check_invariants(ty_out);
        assert_eq!(signature(ty_out, 65), ty_out);
        assert_eq!(
            signature(ty_out, 45),
            "\
bound method Writer.start_new(
    closed_result_reader: dict[
        str,
        list[tuple[int, str]]
    ],
    recorder: dict[str, int] | None = None,
    *,
    last_flushed_wal_id: int = 0,
    writer_epoch: int = 0,
    max_wal_bytes_size: int = 1024,
    callback: ((
        int,
        str,
        /
    ) -> bool) | None = None
) -> CoroutineType[
    Any,
    Any,
    tuple[Writer, Exception | None]
]"
        );

        // Comparisons and quoted commas in default values do not break parsing.
        let defaults = "def check(flag: bool = a < b, tight: bool = a<b, sep: str = ', ', quote: str = \"a, (b)\") -> bool";
        check_invariants(defaults);
        assert_eq!(
            signature(defaults, 50),
            "\
def check(
    flag: bool = a < b,
    tight: bool = a<b,
    sep: str = ', ',
    quote: str = \"a, (b)\"
) -> bool"
        );
    }

    #[test]
    fn other_languages_and_unbalanced_inputs_stay_safe() {
        // Clojure S-expressions have no commas and are left untouched.
        let clj = "(defn start-new [reader recorder epoch] (assoc reader :epoch epoch))";
        check_invariants(clj);
        assert_eq!(signature(clj, 40), clj);

        // Truncated / unbalanced LSP hover drops nothing and never panics.
        let truncated = "fn foo(first_arg: VeryLongType, second_arg: Truncated<Inner<...";
        check_invariants(truncated);

        // Multiline struct preserves comments and fields verbatim.
        let rust_struct = "\
pub struct Config {
    /// Listening host.
    pub host: String, // inline note
    pub port: u16,
}";
        check_invariants(rust_struct);
        assert_eq!(signature(rust_struct, 50), rust_struct);
    }
}
