//! Shared test-code detection for Call Hierarchy callers and anchored
//! comment threads.
//!
//! Combines path conventions (`tests/`, `*_test.go`, `*.spec.ts`, …) with
//! tree-sitter enclosing-scope inspection via `perch_syntax::ScopeTree`
//! (handling Rust `#[cfg(test)]` modules/impls/blocks and `#[test]` items,
//! Java `@Test`/`@Nested` and test classes, Python `@pytest.*`/`Test*`
//! classes, and JS/TS `describe`/`it`/`test` callbacks and Vitest guards)
//! without relying on a language server.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::UNIX_EPOCH;

use perch_core::{Anchor, ReviewSnapshot, Side};
use perch_git::cmd::Git;
use perch_git::{ChangeStatus, ChangedFile, Checkout, DiffSide, Rev, ReviewSnapshotStore};
use perch_syntax::{Language, Scope, ScopeTree};
use regex::Regex;

use super::MAX_SCOPE_PARSE_BYTES;

/// Maximum cached `(source, start_line, end_line) -> bool` classifications
/// kept in memory across the engine's lifetime.
const MAX_CACHE_ENTRIES: usize = 8192;

// ---------------------------------------------------------------------
// Shared path, annotation, and scope rules
// ---------------------------------------------------------------------

pub(super) fn test_path(path: &str, outside: bool) -> bool {
    let (dirs, file) = path.rsplit_once('/').unwrap_or(("", path));
    let (stem, ext) = file.rsplit_once('.').unwrap_or((file, ""));
    let is_test_segment = |s: &str| {
        ["test", "tests", "__tests__"]
            .iter()
            .any(|part| s.eq_ignore_ascii_case(part))
    };
    let is_spec_file = stem.rsplit_once('.').is_some_and(|(head, tail)| {
        !head.is_empty()
            && (tail.eq_ignore_ascii_case("spec") || tail.eq_ignore_ascii_case("specs"))
    }) || (ext.eq_ignore_ascii_case("rb")
        && stem
            .rsplit_once('_')
            .is_some_and(|(head, tail)| !head.is_empty() && tail.eq_ignore_ascii_case("spec")));
    (!outside && dirs.split('/').any(is_test_segment))
        || is_spec_file
        || stem
            .rsplit(['.', '_', '-'])
            .next()
            .is_some_and(is_test_segment)
        || stem.split(['.', '_', '-']).next().is_some_and(|part| {
            part.eq_ignore_ascii_case("test") || part.eq_ignore_ascii_case("tests")
        })
        || stem.ends_with("Test")
        || stem.ends_with("Tests")
        || stem
            .strip_prefix("Test")
            .is_some_and(|rest| rest.starts_with(char::is_uppercase))
}

/// Matches a test attribute, annotation, or decorator on a declaration or
/// enclosing scope (`#[test]`, `#[tokio::test]`, `#[rstest]`, `#[test_case(…)]`,
/// `#[cfg(test)]`, `@org.junit.Test`, `@ParameterizedTest`, `@pytest.fixture`).
pub(super) fn is_test_attribute(text: &str) -> bool {
    if is_rust_cfg_test(text) {
        return true;
    }
    static ANNOTATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?x)
            ^\s* (?: @ | \#!? \[ \s* )
            (?:
                (?: pytest | unittest ) \. \w+ (?: \. \w+ )*
                |
                (?: \w+ (?: :: | \. ) )*
                (?:
                    test
                    | rstest
                    | test_case
                    | \w+_test
                    | \w*Test
                    | Test[A-Z]\w*
                )
            )
            (?: \] | \( | \s | $ )",
        )
        .unwrap()
    });
    ANNOTATION.is_match(text)
}

fn is_nested_test_class_attribute(text: &str) -> bool {
    static NESTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*@(?:[\w.]+\.)?Nested(?:\s|\(|$)").unwrap());
    NESTED.is_match(text)
}

/// Recognise a Rust `#[cfg(…)]` or `#![cfg(…)]` attribute whose predicate
/// only holds for tests. Rejects `cfg(not(test))` and `cfg_attr(…)`.
fn is_rust_cfg_test(text: &str) -> bool {
    let trimmed = text.trim_start();
    let Some(rest) = trimmed
        .strip_prefix("#![")
        .or_else(|| trimmed.strip_prefix("#["))
    else {
        return false;
    };
    let Some(rest) = rest.trim_start().strip_prefix("cfg") else {
        return false;
    };
    let Some(rest) = rest.trim_start().strip_prefix('(') else {
        return false;
    };
    let Some((inner, _)) = split_balanced_parens(rest) else {
        return false;
    };
    cfg_expr_requires_test(inner)
}

fn cfg_expr_requires_test(expr: &str) -> bool {
    let expr = expr.trim();
    if expr == "test" {
        return true;
    }
    if let Some(inner) = strip_cfg_call(expr, "all") {
        return split_top_level_commas(inner)
            .into_iter()
            .any(cfg_expr_requires_test);
    }
    if let Some(inner) = strip_cfg_call(expr, "any") {
        let parts = split_top_level_commas(inner);
        let has_test = parts.iter().any(|part| cfg_expr_requires_test(part));
        let all_test_like = parts
            .iter()
            .all(|part| cfg_expr_requires_test(part) || cfg_is_test_feature(part));
        return has_test && all_test_like;
    }
    false
}

fn strip_cfg_call<'a>(expr: &'a str, name: &str) -> Option<&'a str> {
    let rest = expr.strip_prefix(name)?.trim_start().strip_prefix('(')?;
    let (inner, trailing) = split_balanced_parens(rest)?;
    trailing.trim().is_empty().then_some(inner)
}

fn cfg_is_test_feature(expr: &str) -> bool {
    let Some(rest) = expr.trim().strip_prefix("feature") else {
        return false;
    };
    let Some(rest) = rest.trim_start().strip_prefix('=') else {
        return false;
    };
    let rest = rest.trim();
    let Some(value) = rest.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return false;
    };
    value.split(['-', '_']).any(|part| {
        part.eq_ignore_ascii_case("test")
            || part.eq_ignore_ascii_case("tests")
            || part.eq_ignore_ascii_case("testing")
    })
}

/// Given the text immediately after an opening `(`, return `(inside, after_close)`.
fn split_balanced_parens(s: &str) -> Option<(&str, &str)> {
    let mut depth = 1usize;
    let mut in_string = false;
    let mut escaped = false;
    for (i, ch) in s.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&s[..i], &s[i + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut start = 0usize;
    for (i, ch) in s.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                let part = s[start..i].trim();
                if !part.is_empty() {
                    parts.push(part);
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

pub(super) fn is_test_scope(language: Language, scope: &Scope<'_>) -> bool {
    match scope {
        Scope::File { attributes }
        | Scope::Container { attributes, .. }
        | Scope::Function { attributes, .. }
        | Scope::Block { attributes } => attributes.iter().any(|attr| is_test_attribute(attr)),
        Scope::Type {
            name,
            bases,
            attributes,
        } => {
            attributes.iter().any(|attr| {
                is_test_attribute(attr)
                    || (language == Language::Java && is_nested_test_class_attribute(attr))
            }) || bases.iter().any(|base| is_test_base(base))
                || name.is_some_and(|name| is_test_type_name(language, name))
        }
        Scope::CallbackCall { callee, arg_count } => is_test_callback_call(callee, *arg_count),
        Scope::Condition { text } => is_vitest_guard(text),
    }
}

fn is_test_base(base: &str) -> bool {
    let last = base.rsplit(['.', ':']).next().unwrap_or(base);
    last.ends_with("TestCase")
}

fn is_test_type_name(language: Language, name: &str) -> bool {
    // Rust types and traits (such as `trait HitTest`) use `#[cfg(test)]`
    // rather than naming conventions to mark test-only code.
    if language == Language::Rust {
        return false;
    }
    name.ends_with("Test")
        || name.ends_with("Tests")
        || name.ends_with("TestCase")
        || (language == Language::Python
            && name
                .strip_prefix("Test")
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_uppercase() || c == '_')))
}

/// Matches `import.meta.vitest` or `import.meta.vitest && …`, rejecting
/// negated (`!import.meta.vitest`) and disjunctive (`import.meta.vitest || …`)
/// guards where the branch still runs outside tests.
fn is_vitest_guard(text: &str) -> bool {
    fn strip_outer_parens(mut s: &str) -> &str {
        loop {
            let trimmed = s.trim();
            if let Some(after_open) = trimmed.strip_prefix('(') {
                if let Some((inner, trailing)) = split_balanced_parens(after_open) {
                    if trailing.trim().is_empty() {
                        s = inner;
                        continue;
                    }
                }
            }
            return trimmed;
        }
    }
    let expr = strip_outer_parens(text);
    if split_top_level_js_op(expr, "||").len() > 1 {
        return false;
    }
    split_top_level_js_op(expr, "&&")
        .into_iter()
        .any(|part| strip_outer_parens(part) == "import.meta.vitest")
}

fn split_top_level_js_op<'a>(s: &'a str, op: &str) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut start = 0usize;
    let bytes = s.as_bytes();
    let op_bytes = op.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if depth == 0 && bytes[i..].starts_with(op_bytes) {
            parts.push(s[start..i].trim());
            i += op_bytes.len();
            start = i;
            continue;
        }
        match ch {
            '\'' | '"' | '`' => quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    parts.push(s[start..].trim());
    parts
}

fn is_test_callback_call(callee: &str, arg_count: usize) -> bool {
    let segments = split_js_callee_segments(callee.trim());
    let Some((first, rest)) = segments.split_first() else {
        return false;
    };
    // The root receiver itself must be a bare identifier, not a call like `get().test`.
    let head = *first;
    let modifiers: Vec<&str> = rest
        .iter()
        .map(|seg| seg.split(['(', '`']).next().unwrap_or(seg).trim())
        .collect();
    let is_runner_modifier = |part: &str| {
        matches!(
            part,
            "describe"
                | "only"
                | "skip"
                | "todo"
                | "concurrent"
                | "sequential"
                | "parallel"
                | "serial"
                | "each"
                | "for"
                | "runIf"
                | "skipIf"
                | "fails"
                | "extend"
                | "shuffle"
        )
    };
    match (head, modifiers.as_slice()) {
        ("describe" | "it" | "test", []) => arg_count >= 2,
        ("describe" | "it" | "test", mods) => {
            arg_count >= 2 && mods.iter().all(|m| is_runner_modifier(m))
        }
        ("Deno" | "Bun", ["test"]) => arg_count >= 1,
        ("Deno" | "Bun", ["test", "only" | "skip" | "ignore"]) => arg_count >= 1,
        ("vitest", ["describe" | "it" | "test"]) => arg_count >= 2,
        ("vitest", ["describe" | "it" | "test", mods @ ..]) => {
            arg_count >= 2 && mods.iter().all(|m| is_runner_modifier(m))
        }
        _ => false,
    }
}

/// Split a JS/TS callee expression on top-level `.` outside `(...)`, `[...]`,
/// and quoted/template strings.
fn split_js_callee_segments(callee: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut start = 0usize;
    for (i, ch) in callee.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' | '`' => quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '.' if depth == 0 => {
                parts.push(callee[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = callee[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

// ---------------------------------------------------------------------
// Comment anchor range classification
// ---------------------------------------------------------------------

/// Whether `path`'s language supports tree-sitter enclosing-scope inspection
/// for inline test blocks in mixed production/test files.
pub(super) fn supports_inline_scopes(path: &str) -> bool {
    matches!(
        Language::from_path(path),
        Some(
            Language::Rust
                | Language::Java
                | Language::Python
                | Language::JavaScript
                | Language::TypeScript
                | Language::Tsx
        )
    )
}

/// Classify a batch of 1-based inclusive `(start_line, end_line)` ranges
/// within one `source` file. Parses `source` once.
pub(super) fn classify_ranges(path: &str, source: &str, ranges: &[(u32, u32)]) -> Vec<bool> {
    if ranges.is_empty() {
        return Vec::new();
    }
    if test_path(path, false) {
        return vec![true; ranges.len()];
    }
    if source.len() > MAX_SCOPE_PARSE_BYTES {
        return vec![false; ranges.len()];
    }
    let Some(language) = Language::from_path(path) else {
        return vec![false; ranges.len()];
    };
    let Some(tree) = ScopeTree::parse(language, source) else {
        return vec![false; ranges.len()];
    };
    let line_starts = line_starts(source);
    ranges
        .iter()
        .map(|&(start, end)| is_test_line_range(source, &line_starts, &tree, start, end))
        .collect()
}

fn line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (i, byte) in source.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(i + 1);
        }
    }
    starts
}

fn line_slice<'a>(source: &'a str, starts: &[usize], row: usize) -> Option<&'a str> {
    let start = *starts.get(row)?;
    let end = starts
        .get(row + 1)
        .map_or(source.len(), |&next| next.saturating_sub(1));
    let line = source.get(start..end)?;
    Some(line.strip_suffix('\r').unwrap_or(line))
}

fn is_test_line_range(
    source: &str,
    starts: &[usize],
    tree: &ScopeTree,
    start_line: u32,
    end_line: u32,
) -> bool {
    let lo = start_line.min(end_line);
    let hi = start_line.max(end_line);
    if lo == 0 || (hi as usize) > starts.len() {
        return false;
    }
    let language = tree.language();
    let in_test = |row: usize, col: usize| {
        tree.line_scopes(source, row, col)
            .iter()
            .any(|scope| is_test_scope(language, scope))
    };

    let mut saw_non_blank = false;
    for row in (lo as usize - 1)..(hi as usize) {
        let Some(line) = line_slice(source, starts, row) else {
            return false;
        };
        if let Some(col) = line.bytes().position(|b| !b.is_ascii_whitespace()) {
            saw_non_blank = true;
            if !in_test(row, col) {
                return false;
            }
        }
    }
    if saw_non_blank {
        return true;
    }
    in_test(lo as usize - 1, 0)
}

// ---------------------------------------------------------------------
// Engine-side source resolution and cache
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum SourceRevKey {
    Sha(String),
    Blob(String),
    Index {
        scope_gen: u64,
    },
    Worktree {
        len: u64,
        modified_nanos: Option<u128>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct SourceKey {
    pub(super) worktree: PathBuf,
    pub(super) rev: SourceRevKey,
    pub(super) path: String,
}

#[derive(Debug, Clone)]
pub(super) struct SourceSpec {
    pub(super) key: SourceKey,
    pub(super) rev: Rev,
    pub(super) fallback_snapshot: Option<(String, DiffSide)>,
}

fn worktree_rev_key(worktree: &Path, path: &str) -> Option<SourceRevKey> {
    let meta = std::fs::metadata(worktree.join(path)).ok()?;
    if !meta.is_file() {
        return None;
    }
    let modified_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    Some(SourceRevKey::Worktree {
        len: meta.len(),
        modified_nanos,
    })
}

fn rev_key(
    worktree: &Path,
    rev: &Rev,
    path: &str,
    head_sha: &str,
    blob: Option<&str>,
    scope_gen: u64,
) -> Option<(SourceRevKey, Rev)> {
    match rev {
        Rev::Sha(sha) => {
            let resolved = if sha == "HEAD" {
                head_sha
            } else {
                sha.as_str()
            };
            if resolved.is_empty() {
                let key = worktree_rev_key(worktree, path)?;
                return Some((key, Rev::Worktree));
            }
            Some((
                SourceRevKey::Sha(resolved.to_string()),
                Rev::Sha(resolved.to_string()),
            ))
        }
        Rev::Index => {
            let key = match blob {
                Some(blob) if !blob.is_empty() => SourceRevKey::Blob(blob.to_string()),
                _ => SourceRevKey::Index { scope_gen },
            };
            Some((key, Rev::Index))
        }
        Rev::Worktree => {
            let key = worktree_rev_key(worktree, path)?;
            Some((key, Rev::Worktree))
        }
    }
}

/// Resolve how to read the source file behind an anchored thread in an open
/// review view. Returns `None` when the file is already known not to have
/// inline test scopes, does not exist on that side, or has no safe revision.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_anchor_source(
    checkout: &Checkout,
    scope: &perch_git::Scope,
    scope_gen: u64,
    files: &[ChangedFile],
    snapshots: &[ReviewSnapshot],
    anchor: &Anchor,
    outdated: bool,
) -> Option<SourceSpec> {
    if !supports_inline_scopes(&anchor.path) {
        return None;
    }
    if !checkout.worktree.is_dir() {
        return None;
    }
    let worktree = checkout.worktree.clone();
    if !outdated {
        let entry = files.iter().find(|f| f.path == anchor.path);
        let (base_rev, head_rev) = scope.sides(&checkout.merge_base, &checkout.head_sha);
        match anchor.side {
            Side::Right => {
                if entry.is_some_and(|f| f.status == ChangeStatus::Deleted) {
                    return None;
                }
                if let Some(f) = entry {
                    let (rev_key, rev) = rev_key(
                        &worktree,
                        &head_rev,
                        &anchor.path,
                        &checkout.head_sha,
                        f.head_blob.as_deref(),
                        scope_gen,
                    )?;
                    return Some(SourceSpec {
                        key: SourceKey {
                            worktree,
                            rev: rev_key,
                            path: anchor.path.clone(),
                        },
                        rev,
                        fallback_snapshot: None,
                    });
                }
                // Outside the changed list: match `open_file`, reading from
                // disk first and falling back to head_sha if absent on disk.
                if let Some(key) = worktree_rev_key(&worktree, &anchor.path) {
                    return Some(SourceSpec {
                        key: SourceKey {
                            worktree,
                            rev: key,
                            path: anchor.path.clone(),
                        },
                        rev: Rev::Worktree,
                        fallback_snapshot: None,
                    });
                }
                if !checkout.head_sha.is_empty() {
                    return Some(SourceSpec {
                        key: SourceKey {
                            worktree,
                            rev: SourceRevKey::Sha(checkout.head_sha.clone()),
                            path: anchor.path.clone(),
                        },
                        rev: Rev::Sha(checkout.head_sha.clone()),
                        fallback_snapshot: None,
                    });
                }
                None
            }
            Side::Left => {
                if entry.is_some_and(|f| f.status == ChangeStatus::Added) {
                    return None;
                }
                let base_path = entry
                    .and_then(|f| f.old_path.as_deref())
                    .unwrap_or(&anchor.path);
                let (rev_key, rev) = rev_key(
                    &worktree,
                    &base_rev,
                    base_path,
                    &checkout.head_sha,
                    None,
                    scope_gen,
                )?;
                Some(SourceSpec {
                    key: SourceKey {
                        worktree,
                        rev: rev_key,
                        path: base_path.to_string(),
                    },
                    rev,
                    fallback_snapshot: None,
                })
            }
        }
    } else {
        let matching_snapshot = if anchor.commit_sha.is_empty() {
            None
        } else {
            snapshots
                .iter()
                .rev()
                .find(|s| s.head_sha == anchor.commit_sha)
        };
        match anchor.side {
            Side::Right => {
                if anchor.commit_sha.is_empty() {
                    return None;
                }
                Some(SourceSpec {
                    key: SourceKey {
                        worktree,
                        rev: SourceRevKey::Sha(anchor.commit_sha.clone()),
                        path: anchor.path.clone(),
                    },
                    rev: Rev::Sha(anchor.commit_sha.clone()),
                    fallback_snapshot: matching_snapshot.map(|s| (s.id.clone(), DiffSide::Right)),
                })
            }
            Side::Left => {
                if let Some(snapshot) = matching_snapshot {
                    if !snapshot.merge_base_sha.is_empty() {
                        return Some(SourceSpec {
                            key: SourceKey {
                                worktree,
                                rev: SourceRevKey::Sha(snapshot.merge_base_sha.clone()),
                                path: anchor.path.clone(),
                            },
                            rev: Rev::Sha(snapshot.merge_base_sha.clone()),
                            fallback_snapshot: Some((snapshot.id.clone(), DiffSide::Left)),
                        });
                    }
                }
                if !checkout.merge_base.is_empty()
                    && (anchor.commit_sha.is_empty() || anchor.commit_sha == checkout.head_sha)
                {
                    return Some(SourceSpec {
                        key: SourceKey {
                            worktree,
                            rev: SourceRevKey::Sha(checkout.merge_base.clone()),
                            path: anchor.path.clone(),
                        },
                        rev: Rev::Sha(checkout.merge_base.clone()),
                        fallback_snapshot: None,
                    });
                }
                None
            }
        }
    }
}

pub(super) type CacheKey = (SourceKey, u32, u32);

pub(super) enum Lookup {
    Hit(bool),
    InFlight,
    Miss(SourceSpec, u32, u32),
}

#[derive(Default)]
pub(super) struct Cache {
    results: HashMap<CacheKey, bool>,
    in_flight: HashSet<CacheKey>,
}

impl Cache {
    pub(super) fn lookup_or_queue(&mut self, spec: SourceSpec, start: u32, end: u32) -> Lookup {
        let (lo, hi) = (start.min(end), start.max(end));
        let key = (spec.key.clone(), lo, hi);
        if let Some(&is_test) = self.results.get(&key) {
            return Lookup::Hit(is_test);
        }
        if !self.in_flight.insert(key) {
            return Lookup::InFlight;
        }
        Lookup::Miss(spec, lo, hi)
    }

    fn finish(&mut self, entries: Vec<(CacheKey, bool)>) {
        if self.results.len() + entries.len() > MAX_CACHE_ENTRIES {
            self.results.clear();
        }
        for (key, is_test) in entries {
            self.in_flight.remove(&key);
            self.results.insert(key, is_test);
        }
    }

    pub(super) fn cancel(&mut self, keys: &[CacheKey]) {
        for key in keys {
            self.in_flight.remove(key);
        }
    }
}

/// Ensures `in_flight` keys are released if a classification task is cancelled
/// or unwinds before calling `finish`.
struct InFlightGuard {
    cache: Arc<Mutex<Cache>>,
    keys: Vec<CacheKey>,
}

impl InFlightGuard {
    fn disarm(mut self) {
        self.keys.clear();
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if !self.keys.is_empty() {
            if let Ok(mut cache) = self.cache.lock() {
                cache.cancel(&self.keys);
            }
        }
    }
}

/// Read each distinct file in `pending` once, parse with tree-sitter off the
/// async executor, populate `cache`, and return whether any newly classified
/// anchor resolved to test code.
pub(super) async fn classify_batch(
    cache: Arc<Mutex<Cache>>,
    git: Git,
    review_snapshots: Arc<ReviewSnapshotStore>,
    pending: Vec<(SourceSpec, u32, u32)>,
) -> bool {
    if pending.is_empty() {
        return false;
    }
    let guard_keys: Vec<CacheKey> = pending
        .iter()
        .map(|(spec, lo, hi)| (spec.key.clone(), *lo, *hi))
        .collect();
    let guard = InFlightGuard {
        cache: cache.clone(),
        keys: guard_keys,
    };

    let mut grouped: HashMap<SourceKey, (SourceSpec, Vec<(u32, u32)>)> = HashMap::new();
    for (spec, lo, hi) in pending {
        grouped
            .entry(spec.key.clone())
            .or_insert_with(|| (spec, Vec::new()))
            .1
            .push((lo, hi));
    }

    let mut entries: Vec<(CacheKey, bool)> = Vec::new();
    let mut any_test = false;
    for (source_key, (spec, ranges)) in grouped {
        let text = read_source_text(&git, &review_snapshots, &spec).await;
        let flags = match text {
            Some(text) if text.len() <= MAX_SCOPE_PARSE_BYTES => {
                let path = source_key.path.clone();
                let ranges_for_parse = ranges.clone();
                tokio::task::spawn_blocking(move || {
                    classify_ranges(&path, &text, &ranges_for_parse)
                })
                .await
                .unwrap_or_else(|_| vec![false; ranges.len()])
            }
            _ => vec![false; ranges.len()],
        };
        for ((lo, hi), is_test) in ranges.into_iter().zip(flags) {
            any_test |= is_test;
            entries.push(((source_key.clone(), lo, hi), is_test));
        }
    }

    if let Ok(mut guard_cache) = cache.lock() {
        guard_cache.finish(entries);
    }
    guard.disarm();
    any_test
}

async fn read_source_text(
    git: &Git,
    review_snapshots: &ReviewSnapshotStore,
    spec: &SourceSpec,
) -> Option<String> {
    if let Ok(Some(text)) =
        perch_git::read_side(git, &spec.key.worktree, &spec.rev, &spec.key.path).await
    {
        return Some(text);
    }
    let (snapshot_id, side) = spec.fallback_snapshot.as_ref()?;
    let snapshot = review_snapshots.open(snapshot_id).ok()??;
    let bytes = snapshot.read_file(*side, &spec.key.path).await.ok()??;
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line_of(source: &str, needle: &str) -> u32 {
        let offset = source.find(needle).expect("needle present");
        source[..offset].bytes().filter(|&b| b == b'\n').count() as u32 + 1
    }

    #[test]
    fn rust_mixed_file_classifies_test_and_production_ranges_accurately() {
        let src = r#"fn flush_db() {
    let x = 1;
    let y = 2;
}

#[cfg(not(test))]
mod prod_only {
    fn helper() {}
}

#[tokio::test]
#[ignore]
async fn standalone_test() {
    assert_eq!(1, 1);
}

#[cfg(test)]
mod tests {
    fn setup() {
        for i in 0..16 {
            assert_eq!(i, i);
        }
    }

    #[test]
    fn handles_empty() {
        setup();
    }
}
"#;
        let prod_start = line_of(src, "let x = 1");
        let prod_end = line_of(src, "let y = 2");
        let not_test = line_of(src, "fn helper()");
        let attr_line = line_of(src, "#[tokio::test]");
        let ignore_line = line_of(src, "#[ignore]");
        let standalone_body = line_of(src, "assert_eq!(1, 1)");
        let cfg_test_line = line_of(src, "#[cfg(test)]");
        let loop_start = line_of(src, "for i in 0..16");
        let loop_end = line_of(src, "assert_eq!(i, i)");
        let blank_in_tests = line_of(src, "    #[test]") - 1;

        let flags = classify_ranges(
            "crates/slatedb/src/db.rs",
            src,
            &[
                (prod_start, prod_end),
                (not_test, not_test),
                (attr_line, ignore_line),
                (standalone_body, standalone_body),
                (cfg_test_line, cfg_test_line),
                (loop_start, loop_end),
                (blank_in_tests, blank_in_tests),
                // Spans prod + test: stays unmarked.
                (not_test, standalone_body),
                // Out of range: stays unmarked.
                (999, 1000),
            ],
        );
        assert_eq!(
            flags,
            vec![false, false, true, true, true, true, true, false, false]
        );
    }

    #[test]
    fn test_path_skips_parsing_and_handles_non_ast_languages() {
        assert_eq!(
            classify_ranges(
                "pkg/db_test.go",
                "package db\nfunc TestFlush() {}\n",
                &[(2, 2)]
            ),
            vec![true]
        );
        assert_eq!(
            classify_ranges("tests/integration.rs", "", &[(99, 100)]),
            vec![true]
        );
        assert_eq!(
            classify_ranges("pkg/db.go", "package db\nfunc Flush() {}\n", &[(2, 2)]),
            vec![false]
        );
    }

    #[test]
    fn java_python_and_typescript_ranges_classify_inline_tests() {
        let java_src = r#"class Reader {
    void read() {}

    @Test
    void checksEmpty() {
        read();
    }

    @Nested
    class WhenEmpty {
        void helper() {
            read();
        }
    }
}
"#;
        assert_eq!(
            classify_ranges(
                "src/main/java/Reader.java",
                java_src,
                &[
                    (
                        line_of(java_src, "void read()"),
                        line_of(java_src, "void read()")
                    ),
                    (
                        line_of(java_src, "@Test"),
                        line_of(java_src, "void checksEmpty")
                    ),
                    (
                        line_of(java_src, "void helper()"),
                        line_of(java_src, "void helper()") + 1
                    ),
                ],
            ),
            vec![false, true, true]
        );

        let py_src = r#"def prod():
    return 1

@pytest.fixture
def client():
    return None

class TestReader:
    def helper(self):
        return 2
"#;
        assert_eq!(
            classify_ranges(
                "app/reader.py",
                py_src,
                &[
                    (line_of(py_src, "return 1"), line_of(py_src, "return 1")),
                    (
                        line_of(py_src, "@pytest.fixture"),
                        line_of(py_src, "return None")
                    ),
                    (line_of(py_src, "return 2"), line_of(py_src, "return 2")),
                ],
            ),
            vec![false, true, true]
        );

        let ts_src = r#"export function read() {
    return test(helper());
}

describe("reader", () => {
    it("works", () => {
        expect(read()).toBe(1);
    });
});

if (import.meta.vitest) {
    expect(1).toBe(1);
} else {
    read();
}
"#;
        assert_eq!(
            classify_ranges(
                "src/reader.ts",
                ts_src,
                &[
                    (
                        line_of(ts_src, "return test(helper"),
                        line_of(ts_src, "return test(helper")
                    ),
                    (
                        line_of(ts_src, "describe(\"reader\""),
                        line_of(ts_src, "expect(read())")
                    ),
                    (
                        line_of(ts_src, "if (import.meta.vitest)"),
                        line_of(ts_src, "expect(1)")
                    ),
                    (
                        line_of(ts_src, "    read();"),
                        line_of(ts_src, "    read();")
                    ),
                ],
            ),
            vec![false, true, true, false]
        );
    }

    #[tokio::test]
    async fn send_threads_classifies_path_inline_base_and_outdated_test_anchors_and_caches() {
        use std::collections::BTreeSet;
        use std::process::Command as StdCommand;
        use std::time::Duration;

        use crate::backend::tests::{ctx, nowhere, store_pull};
        use crate::backend::{CheckoutState, Event, ReviewContext};

        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("wt");
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::create_dir_all(wt.join("tests")).unwrap();

        let git = |args: &[&str]| -> String {
            let out = StdCommand::new("git")
                .current_dir(&wt)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .args(args)
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };

        git(&["init", "-q"]);
        let base_src = "\
fn flush() {
    let a = 1;
}

#[cfg(test)]
mod base_tests {
    fn old_helper() {
        assert_eq!(1, 1);
    }
}
";
        std::fs::write(wt.join("src/db.rs"), base_src).unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "base"]);
        let base_sha = git(&["rev-parse", "HEAD"]);

        let head_src = "\
fn flush() {
    let a = 1;
    let b = 2;
    let c = a + b;
    let _ = c;
}

#[cfg(test)]
mod tests {
    #[test]
    fn checks_flush() {
        for i in 0..16 {
            assert_eq!(i, i);
        }
    }
}
";
        std::fs::write(wt.join("src/db.rs"), head_src).unwrap();
        std::fs::write(wt.join("tests/integration.rs"), "fn runs() {}\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "head"]);
        let head_sha = git(&["rev-parse", "HEAD"]);

        let (ctx, rx) = ctx(dir.path(), &nowhere(), &[]);
        let item = store_pull(&ctx, 42);
        let now: jiff::Timestamp = "2026-12-16T10:00:00Z".parse().unwrap();

        let make_thread =
            |id: &str, path: &str, start: u32, end: u32, side: Side, sha: &str, outdated: bool| {
                perch_core::CommentThread {
                    id: id.into(),
                    worktree_id: item.id.clone(),
                    origin: perch_core::ThreadOrigin::Remote,
                    remote: None,
                    anchor: Some(Anchor {
                        path: path.into(),
                        start_line: start,
                        line: end,
                        side,
                        commit_sha: sha.into(),
                    }),
                    outdated,
                    resolved: false,
                    can_resolve: false,
                    created_at: now,
                    messages: Vec::new(),
                }
            };

        let threads = vec![
            make_thread(
                "t-path",
                "tests/integration.rs",
                1,
                1,
                Side::Right,
                &head_sha,
                false,
            ),
            make_thread("t-prod", "src/db.rs", 2, 4, Side::Right, &head_sha, false),
            make_thread(
                "t-inline",
                "src/db.rs",
                line_of(head_src, "for i in 0..16"),
                line_of(head_src, "assert_eq!(i, i)"),
                Side::Right,
                &head_sha,
                false,
            ),
            make_thread(
                "t-base",
                "src/db.rs",
                line_of(base_src, "assert_eq!(1, 1)"),
                line_of(base_src, "assert_eq!(1, 1)"),
                Side::Left,
                &head_sha,
                false,
            ),
            make_thread(
                "t-outdated",
                "src/db.rs",
                line_of(base_src, "assert_eq!(1, 1)"),
                line_of(base_src, "assert_eq!(1, 1)"),
                Side::Right,
                &base_sha,
                true,
            ),
        ];
        ctx.with_cache(|cache| {
            for thread in &threads {
                cache.insert_comment_thread(thread)?;
            }
            Ok::<_, perch_cache::CacheError>(())
        })
        .unwrap()
        .unwrap();

        *ctx.slot.lock().unwrap() = Some(ReviewContext {
            checkout: Checkout {
                worktree: wt.clone(),
                bare: wt.clone(),
                branch: "pr".into(),
                head_sha: head_sha.clone(),
                stale: None,
                merge_base: base_sha.clone(),
            },
            checkout_state: CheckoutState::Ready,
            files: Arc::new(vec![
                ChangedFile {
                    path: "src/db.rs".into(),
                    old_path: None,
                    status: ChangeStatus::Modified,
                    additions: 10,
                    deletions: 4,
                    binary: false,
                    head_blob: None,
                },
                ChangedFile {
                    path: "tests/integration.rs".into(),
                    old_path: None,
                    status: ChangeStatus::Added,
                    additions: 1,
                    deletions: 0,
                    binary: false,
                    head_blob: None,
                },
            ]),
            scope: perch_git::Scope::Branch,
            since: None,
            scope_gen: 1,
            navigation_id: 1,
            item_id: item.id.clone(),
            pull_request: item.pull_request().map(|p| Arc::new(p.clone())),
            body: None,
            issue: None,
            review_snapshot_id: None,
            review_group_id: None,
            review_request_id: None,
        });

        ctx.send_threads(&item.id);
        let first = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("initial CommentThreads");
        let Event::CommentThreads { test_threads, .. } = first else {
            panic!("expected CommentThreads");
        };
        assert_eq!(
            test_threads,
            BTreeSet::from(["t-path".to_string()]),
            "test-path threads are classified immediately"
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let second = loop {
            if let Ok(event) = rx.try_recv() {
                break event;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for follow-up CommentThreads"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let Event::CommentThreads { test_threads, .. } = second else {
            panic!("expected follow-up CommentThreads");
        };
        assert_eq!(
            test_threads,
            BTreeSet::from([
                "t-base".to_string(),
                "t-inline".to_string(),
                "t-outdated".to_string(),
                "t-path".to_string(),
            ]),
            "inline, base, outdated, and path test threads are marked while prod stays unmarked"
        );

        // Warm cache: a second send classifies everything immediately with no follow-up event.
        ctx.send_threads(&item.id);
        let warm = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("warm CommentThreads");
        let Event::CommentThreads { test_threads, .. } = warm else {
            panic!("expected warm CommentThreads");
        };
        assert_eq!(
            test_threads,
            BTreeSet::from([
                "t-base".to_string(),
                "t-inline".to_string(),
                "t-outdated".to_string(),
                "t-path".to_string(),
            ])
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            rx.try_recv().is_err(),
            "warm cache emits no redundant follow-up"
        );
    }
}
