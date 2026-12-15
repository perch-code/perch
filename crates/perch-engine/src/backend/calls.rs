//! The call sites shown under one expanded row of the call hierarchy.

use std::sync::LazyLock;

use perch_lsp::lsp_types::{CallHierarchyItem, Location, Position};
use perch_syntax::{Language, Scope};
use regex::Regex;

use super::{LocationReader, SourceFile};
use crate::review::model::{Call, Direction};

/// One caller or callee returned by the language server, with the first call
/// site shown in the row and (for incoming calls) every call-site position
/// inside that caller.
#[derive(Debug, Clone)]
pub(super) struct NamedCall {
    pub(super) item: CallHierarchyItem,
    pub(super) location: Location,
    pub(super) call_sites: Vec<Position>,
}

pub(super) async fn read_calls(
    client: &perch_lsp::Client,
    direction: Direction,
    named: Vec<NamedCall>,
) -> Vec<Call> {
    let mut reader = LocationReader::new(client.root(), Some(client), None);
    let mut calls = Vec::with_capacity(named.len());
    for entry in named {
        let Some((site, file)) = reader.read(&entry.location).await else {
            continue;
        };
        // Only incoming calls put the named function in the call site's file.
        let test_caller = direction == Direction::Callers
            && is_test_caller(
                &site.path,
                site.outside.is_some(),
                &entry.item,
                &entry.call_sites,
                file,
            )
            .await;
        calls.push(Call {
            item: entry.item,
            site,
            test_caller,
        });
    }
    // As in the references panel, the worktree's files first, then by line.
    calls.sort_by(|a, b| {
        a.site
            .outside
            .is_some()
            .cmp(&b.site.outside.is_some())
            .then_with(|| a.site.path.cmp(&b.site.path))
            .then(a.site.line.cmp(&b.site.line))
    });
    calls
}

// LSP has no test symbol kind or tag. Use shared path, annotation, and
// enclosing-scope conventions across servers, keeping the server's item
// intact for the next expansion.
async fn is_test_caller(
    path: &str,
    outside: bool,
    item: &CallHierarchyItem,
    call_sites: &[Position],
    file: &mut SourceFile,
) -> bool {
    if test_path(path, outside)
        || test_annotation(file, item.range.start, item.selection_range.start)
    {
        return true;
    }
    let Some((text, tree)) = file.scopes(path).await else {
        return false;
    };
    let language = tree.language();
    let in_test_scope = |pos: Position| {
        tree.enclosing_scopes(text, pos.line as usize, pos.character as usize)
            .iter()
            .any(|scope| is_test_scope(language, scope))
    };
    // Mute when the caller's declaration itself sits in a test scope, or when
    // every call site in that caller is inside one (so mixed test/production
    // callers keep normal contrast).
    in_test_scope(item.selection_range.start)
        || (!call_sites.is_empty() && call_sites.iter().all(|&pos| in_test_scope(pos)))
}

fn test_path(path: &str, outside: bool) -> bool {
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

/// Inspect only the declaration up to the name, so a neighbouring test
/// or a mention in the body doesn't count.
fn test_annotation(file: &SourceFile, start: Position, name: Position) -> bool {
    if start.line > name.line {
        return false;
    }
    for line_no in start.line..=name.line {
        let Some(line) = file.line(line_no as usize) else {
            return false;
        };
        let from = if line_no == start.line {
            start.character as usize
        } else {
            0
        };
        let to = if line_no == name.line {
            name.character as usize
        } else {
            line.len()
        };
        if line.get(from..to).is_some_and(is_test_attribute) {
            return true;
        }
    }
    false
}

/// Matches a test attribute, annotation, or decorator on a declaration or
/// enclosing scope (`#[test]`, `#[tokio::test]`, `#[rstest]`, `#[test_case(…)]`,
/// `#[cfg(test)]`, `@org.junit.Test`, `@ParameterizedTest`, `@pytest.fixture`).
fn is_test_attribute(text: &str) -> bool {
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

fn is_test_scope(language: Language, scope: &Scope<'_>) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::tests::named_server;
    use perch_lsp::lsp_types::{Range, SymbolKind};

    fn pos_of(source: &str, needle: &str) -> Position {
        let offset = source.find(needle).expect("needle present");
        let prefix = &source[..offset];
        let line = prefix.bytes().filter(|&b| b == b'\n').count() as u32;
        let column = prefix.rsplit('\n').next().map_or(offset, str::len) as u32;
        Position::new(line, column)
    }

    fn caller(
        uri: &perch_lsp::lsp_types::Uri,
        source: &str,
        name: &str,
        decl_needle: &str,
        call_needles: &[&str],
    ) -> NamedCall {
        let decl = pos_of(source, decl_needle);
        let call_sites: Vec<Position> = call_needles.iter().map(|n| pos_of(source, n)).collect();
        let first = call_sites[0];
        let item = CallHierarchyItem {
            name: name.into(),
            kind: SymbolKind::FUNCTION,
            tags: None,
            detail: None,
            uri: uri.clone(),
            range: Range::new(Position::new(decl.line, 0), first),
            selection_range: Range::new(
                decl,
                Position::new(decl.line, decl.character + name.len() as u32),
            ),
            data: Some(serde_json::json!({"key": 1})),
        };
        NamedCall {
            item,
            location: Location::new(uri.clone(), Range::new(first, first)),
            call_sites,
        }
    }

    #[test]
    fn test_paths_match_conventions_without_muting_production_specs_or_outside_dirs() {
        for path in [
            "tests/read.rs",
            "src/test/java/Reader.java",
            "src/foo/tests.rs",
            "pkg/read_test.go",
            "test_reader.py",
            "ReaderTest.java",
            "ReaderTests.java",
            "TestReader.java",
            "ui/read.spec.tsx",
            "spec/read_spec.rb",
            "ui/read.test.js",
            "ui/__tests__/read.ts",
        ] {
            assert!(test_path(path, false), "{path}");
        }
        for path in [
            "spec/api.ts",
            "specs/v1/schema.rs",
            "src/spec.rs",
            "pkg/pod_spec.go",
            "app/job_spec.py",
            "src/api-spec.ts",
            "src/PodSpec.go",
            "contest/read.rs",
            "src/latest.go",
            "lib/testing.py",
            "ui/testimony.ts",
        ] {
            assert!(!test_path(path, false), "{path}");
        }
        // Outside paths are absolute, so ancestor directories on the user's
        // machine (like `/home/me/test/…`) must not mute dependency callers.
        assert!(!test_path("/home/me/test/dep/src/lib.rs", true));
        assert!(test_path("/home/me/test/dep/src/lib_test.go", true));
    }

    #[test]
    fn only_test_markers_on_the_declaration_count() {
        let marked = |prefix: &str| {
            let file = SourceFile::new(format!("{prefix}empty()"));
            let name = Position::new(0, prefix.len() as u32);
            test_annotation(&file, Position::new(0, 0), name)
        };
        assert!(marked("  @org.junit.Test public void "));
        assert!(marked("@ParameterizedTest(name = 1) void "));
        assert!(marked("@TestInstance(Lifecycle.PER_CLASS) class "));
        assert!(marked("@pytest.fixture def "));
        assert!(marked("@pytest.mark.parametrize(\"x\", [1]) def "));
        assert!(marked("#[test] fn "));
        assert!(marked("#[rstest] fn "));
        assert!(marked("#[rstest::rstest] fn "));
        assert!(marked("#[test_case(1 => 2)] fn "));
        assert!(marked("#[cfg(test)] fn "));
        assert!(marked("#[cfg(all(test, unix))] fn "));
        assert!(marked("#[cfg(any(test, feature = \"test-support\"))] fn "));
        assert!(!marked("// @Test "));
        assert!(!marked("@Testable void "));
        assert!(!marked("#[cfg(not(test))] fn "));
        assert!(!marked("#[cfg(all(not(test), unix))] fn "));
        assert!(!marked("#[cfg(any(test, debug_assertions))] fn "));
        assert!(!marked("#[cfg_attr(test, derive(Debug))] struct "));
        assert!(!test_annotation(
            &SourceFile::new(String::new()),
            Position::new(0, 0),
            Position::new(1, 0)
        ));
    }

    #[tokio::test]
    async fn only_callers_with_test_declarations_are_muted_in_a_mixed_file() {
        let tree = tempfile::tempdir().unwrap();
        let root = tree.path();
        let file = root.join("reader.rs");
        let uri = perch_lsp::client::path_to_uri(&file).unwrap();
        let client = named_server(root, perch_lsp::ServerKind::RustAnalyzer, "-").await;
        // As under a commit, use the server's text even when it differs from disk.
        std::fs::write(&file, "fn production() {}").unwrap();
        let src = r#"#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn empty() {
    read();
}
fn latest() { read(); }
fn test_connection() { read(); }
"#;
        client.did_open(&file, src).await;

        let make = |name: &str, first, line, column, site| {
            let start = Position::new(line, column);
            let at = Position::new(site, 4);
            let item = CallHierarchyItem {
                name: name.into(),
                kind: SymbolKind::FUNCTION,
                tags: None,
                detail: None,
                uri: uri.clone(),
                range: Range::new(Position::new(first, 0), Position::new(site, 24)),
                selection_range: Range::new(start, Position::new(line, column + name.len() as u32)),
                data: Some(serde_json::json!({"key": 1})),
            };
            NamedCall {
                item,
                location: Location::new(uri.clone(), Range::new(at, at)),
                call_sites: vec![at],
            }
        };
        let test = make("empty", 0, 2, 9, 3);
        let ordinary = make("latest", 5, 5, 3, 5);
        let prod_named_test = make("test_connection", 6, 6, 3, 6);
        let calls = read_calls(
            &client,
            Direction::Callers,
            vec![prod_named_test, ordinary, test.clone()],
        )
        .await;
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls[0].item, test.item,
            "the server's item goes back intact"
        );
        assert_eq!(calls[0].site.text, "read();");
        assert!(calls[0].test_caller);
        assert!(!calls[1].test_caller, "latest stays normal");
        assert!(
            !calls[2].test_caller,
            "production function named test_connection stays normal"
        );

        let callees = read_calls(&client, Direction::Callees, vec![test]).await;
        assert!(!callees[0].test_caller);
        client.shutdown().await;
    }

    #[tokio::test]
    async fn rust_helpers_inside_cfg_test_modules_and_impls_are_muted() {
        let tree = tempfile::tempdir().unwrap();
        let root = tree.path();
        let file = root.join("src/store.rs");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let uri = perch_lsp::client::path_to_uri(&file).unwrap();
        let client = named_server(root, perch_lsp::ServerKind::RustAnalyzer, "-").await;
        let src = r#"struct Store;

trait HitTest {
    fn check() {
        read_in_hit_test_trait();
    }
}

fn prod_caller() {
    read_in_prod();
}

#[cfg(not(test))]
mod prod_only {
    fn non_test_helper() {
        read_in_not_test();
    }
}

#[cfg(all(
    test,
    unix,
))]
mod unix_helpers {
    fn unix_helper() {
        read_in_multiline_cfg();
    }
}

#[cfg(test)]
impl Store {
    fn fake_store() {
        read_in_test_impl();
    }
}

#[cfg(test)]
mod tests {
    mod nested {
        fn build_fixture() {
            read_in_nested_mod();
        }
    }

    #[rstest]
    fn parameterised() {
        fn local_helper() {
            read_in_nested_fn();
        }
        local_helper();
    }
}

fn mixed_caller() {
    #[cfg(test)]
    {
        read_in_mixed_cfg_block();
    }
    read_in_mixed_prod();
}

fn test_only_block_caller() {
    #[cfg(test)]
    {
        read_in_only_cfg_block();
    }
}
"#;
        client.did_open(&file, src).await;

        let inner_file = root.join("src/helpers.rs");
        let inner_uri = perch_lsp::client::path_to_uri(&inner_file).unwrap();
        let inner_src = "#![cfg(test)]\n\nfn file_level_helper() {\n    read_in_inner_attr();\n}\n";
        client.did_open(&inner_file, inner_src).await;

        let calls = read_calls(
            &client,
            Direction::Callers,
            vec![
                caller(&uri, src, "check", "check", &["read_in_hit_test_trait"]),
                caller(&uri, src, "prod_caller", "prod_caller", &["read_in_prod"]),
                caller(
                    &uri,
                    src,
                    "non_test_helper",
                    "non_test_helper",
                    &["read_in_not_test"],
                ),
                caller(
                    &uri,
                    src,
                    "unix_helper",
                    "unix_helper",
                    &["read_in_multiline_cfg"],
                ),
                caller(
                    &uri,
                    src,
                    "fake_store",
                    "fake_store",
                    &["read_in_test_impl"],
                ),
                caller(
                    &uri,
                    src,
                    "build_fixture",
                    "build_fixture",
                    &["read_in_nested_mod"],
                ),
                caller(
                    &uri,
                    src,
                    "local_helper",
                    "local_helper",
                    &["read_in_nested_fn"],
                ),
                // One caller with two from_ranges: the first is inside
                // `#[cfg(test)]`, the second is in production code, so the
                // caller must stay unmuted.
                caller(
                    &uri,
                    src,
                    "mixed_caller",
                    "mixed_caller",
                    &["read_in_mixed_cfg_block", "read_in_mixed_prod"],
                ),
                // A caller whose only call site is inside `#[cfg(test)]` is muted.
                caller(
                    &uri,
                    src,
                    "test_only_block_caller",
                    "test_only_block_caller",
                    &["read_in_only_cfg_block"],
                ),
                caller(
                    &inner_uri,
                    inner_src,
                    "file_level_helper",
                    "file_level_helper",
                    &["read_in_inner_attr"],
                ),
            ],
        )
        .await;
        let by_name = |name: &str| {
            calls
                .iter()
                .find(|c| c.item.name == name)
                .unwrap()
                .test_caller
        };
        assert!(
            !by_name("check"),
            "Rust trait named HitTest must not be muted"
        );
        assert!(!by_name("prod_caller"));
        assert!(!by_name("non_test_helper"));
        assert!(by_name("unix_helper"));
        assert!(by_name("fake_store"));
        assert!(by_name("build_fixture"));
        assert!(by_name("local_helper"));
        assert!(
            !by_name("mixed_caller"),
            "mixed test + production call sites must stay unmuted"
        );
        assert!(by_name("test_only_block_caller"));
        assert!(by_name("file_level_helper"));
        client.shutdown().await;
    }

    #[tokio::test]
    async fn enclosing_test_scopes_work_across_java_python_and_typescript() {
        let tree = tempfile::tempdir().unwrap();
        let root = tree.path();
        let client = named_server(root, perch_lsp::ServerKind::RustAnalyzer, "-").await;

        let java_file = root.join("src/main/java/Reader.java");
        std::fs::create_dir_all(java_file.parent().unwrap()).unwrap();
        let java_uri = perch_lsp::client::path_to_uri(&java_file).unwrap();
        let java_src = r#"class Reader {
    void testConnection() {
        read_java_prod();
    }

    @Nested
    class WhenEmpty {
        void helper() {
            read_java_nested();
        }
    }
}
"#;
        client.did_open(&java_file, java_src).await;

        let py_file = root.join("app/reader.py");
        std::fs::create_dir_all(py_file.parent().unwrap()).unwrap();
        let py_uri = perch_lsp::client::path_to_uri(&py_file).unwrap();
        let py_src = r#"def test_connection():
    read_py_prod()

class TestReader:
    def helper(self):
        read_py_class()

@pytest.fixture
def make_reader():
    read_py_fixture()
"#;
        client.did_open(&py_file, py_src).await;

        let ts_file = root.join("src/reader.ts");
        std::fs::create_dir_all(ts_file.parent().unwrap()).unwrap();
        let ts_uri = perch_lsp::client::path_to_uri(&ts_file).unwrap();
        let ts_src = r#"function testConnection() {
    return test(read_ts_prod());
}

describe("reader", () => {
    function helper() {
        read_ts_describe();
    }
    test.each([1, 2])("case %i", () => {
        read_ts_each();
    });
});

test.describe("playwright suite", () => {
    function pwHelper() {
        read_ts_playwright();
    }
});

if (import.meta.vitest) {
    function vitestHelper() {
        read_ts_vitest();
    }
}

if (!import.meta.vitest) {
    function prodOnlyHelper() {
        read_ts_negated_vitest();
    }
}
"#;
        client.did_open(&ts_file, ts_src).await;

        let calls = read_calls(
            &client,
            Direction::Callers,
            vec![
                caller(
                    &java_uri,
                    java_src,
                    "testConnection",
                    "testConnection",
                    &["read_java_prod"],
                ),
                caller(
                    &java_uri,
                    java_src,
                    "helper",
                    "helper",
                    &["read_java_nested"],
                ),
                caller(
                    &py_uri,
                    py_src,
                    "test_connection",
                    "test_connection",
                    &["read_py_prod"],
                ),
                caller(&py_uri, py_src, "helper", "helper", &["read_py_class"]),
                caller(
                    &py_uri,
                    py_src,
                    "make_reader",
                    "make_reader",
                    &["read_py_fixture"],
                ),
                caller(
                    &ts_uri,
                    ts_src,
                    "testConnection",
                    "testConnection",
                    &["read_ts_prod"],
                ),
                caller(&ts_uri, ts_src, "helper", "helper", &["read_ts_describe"]),
                caller(&ts_uri, ts_src, "each_cb", "test.each", &["read_ts_each"]),
                caller(
                    &ts_uri,
                    ts_src,
                    "pwHelper",
                    "pwHelper",
                    &["read_ts_playwright"],
                ),
                caller(
                    &ts_uri,
                    ts_src,
                    "vitestHelper",
                    "vitestHelper",
                    &["read_ts_vitest"],
                ),
                caller(
                    &ts_uri,
                    ts_src,
                    "prodOnlyHelper",
                    "prodOnlyHelper",
                    &["read_ts_negated_vitest"],
                ),
            ],
        )
        .await;
        let by_site = |needle: &str| {
            calls
                .iter()
                .find(|c| c.site.text.contains(needle))
                .unwrap()
                .test_caller
        };
        assert!(!by_site("read_java_prod"));
        assert!(by_site("read_java_nested"));
        assert!(!by_site("read_py_prod"));
        assert!(by_site("read_py_class"));
        assert!(by_site("read_py_fixture"));
        assert!(!by_site("read_ts_prod"));
        assert!(by_site("read_ts_describe"));
        assert!(by_site("read_ts_each"));
        assert!(by_site("read_ts_playwright"));
        assert!(by_site("read_ts_vitest"));
        assert!(
            !by_site("read_ts_negated_vitest"),
            "!import.meta.vitest must not be muted"
        );
        client.shutdown().await;
    }
}
