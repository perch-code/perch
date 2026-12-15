//! Enclosing scopes around a position in a parsed file.
//!
//! Used by callers that need structural context—such as attributes on an
//! enclosing module or class, or a callback-taking call around a nested
//! helper—without running an extra language-server request.

use tree_sitter::{Node, Parser, Point, Tree};

use crate::Language;

/// A parsed file that can report the enclosing scopes around a position.
pub struct ScopeTree {
    language: Language,
    tree: Tree,
}

/// One enclosing declaration, block, or call around a position, from
/// innermost to outermost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope<'a> {
    /// The file itself, with any file-level attributes (such as Rust `#![…]`).
    File { attributes: Vec<&'a str> },
    /// A module or `impl` block.
    Container {
        name: Option<&'a str>,
        attributes: Vec<&'a str>,
    },
    /// A class, interface, record, struct, enum, or trait declaration.
    Type {
        name: Option<&'a str>,
        bases: Vec<&'a str>,
        attributes: Vec<&'a str>,
    },
    /// A function, method, or constructor declaration.
    Function {
        name: Option<&'a str>,
        attributes: Vec<&'a str>,
    },
    /// A block or statement carrying attributes (for example `#[cfg(test)] { … }`).
    Block { attributes: Vec<&'a str> },
    /// A call expression whose callback argument contains the position
    /// (for example `describe("…", () => { … })`).
    CallbackCall { callee: &'a str, arg_count: usize },
    /// A conditional whose taken branch contains the position
    /// (for example `if (import.meta.vitest) { … }`).
    Condition { text: &'a str },
}

impl ScopeTree {
    /// Parse `source` for structural scope queries. Returns `None` for
    /// languages without enclosing-scope rules or if parsing fails.
    pub fn parse(language: Language, source: &str) -> Option<Self> {
        let ts_language = match language {
            Language::Rust
            | Language::Java
            | Language::Python
            | Language::JavaScript
            | Language::TypeScript
            | Language::Tsx => language.tree_sitter_language()?,
            Language::Json
            | Language::Markdown
            | Language::Toml
            | Language::Yaml
            | Language::Go
            | Language::Clojure => return None,
        };
        let mut parser = Parser::new();
        parser.set_language(&ts_language).ok()?;
        let tree = parser.parse(source, None)?;
        Some(Self { language, tree })
    }

    /// The language this tree was parsed with.
    pub fn language(&self) -> Language {
        self.language
    }

    /// Enclosing scopes around `(line, column)` (0-based line, 0-based UTF-8
    /// byte column within the line), from innermost to outermost.
    ///
    /// `source` must be the same text passed to [`ScopeTree::parse`].
    pub fn enclosing_scopes<'a>(
        &self,
        source: &'a str,
        line: usize,
        column: usize,
    ) -> Vec<Scope<'a>> {
        let point = Point::new(line, column);
        let root = self.tree.root_node();
        if point > root.end_position() {
            return Vec::new();
        }
        let Some(start) = root.descendant_for_point_range(point, point) else {
            return Vec::new();
        };
        match self.language {
            Language::Rust => rust_scopes(source, start),
            Language::Java => java_scopes(source, start),
            Language::Python => python_scopes(source, start),
            Language::JavaScript | Language::TypeScript | Language::Tsx => js_scopes(source, start),
            _ => Vec::new(),
        }
    }
}

fn node_text<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    node.utf8_text(source.as_bytes()).ok()
}

fn field_text<'a>(node: Node<'_>, field: &str, source: &'a str) -> Option<&'a str> {
    node.child_by_field_name(field)
        .and_then(|child| node_text(child, source))
}

fn rust_scopes<'a>(source: &'a str, start: Node<'_>) -> Vec<Scope<'a>> {
    let mut out = Vec::new();
    let mut current = Some(start);
    while let Some(node) = current {
        match node.kind() {
            "source_file" => {
                let attributes = rust_inner_attributes(node, source);
                out.push(Scope::File { attributes });
            }
            "mod_item" => {
                let mut attributes = rust_outer_attributes(node, source);
                if let Some(body) = node.child_by_field_name("body") {
                    attributes.extend(rust_inner_attributes(body, source));
                }
                out.push(Scope::Container {
                    name: field_text(node, "name", source),
                    attributes,
                });
            }
            "impl_item" => {
                let mut attributes = rust_outer_attributes(node, source);
                if let Some(body) = node.child_by_field_name("body") {
                    attributes.extend(rust_inner_attributes(body, source));
                }
                out.push(Scope::Container {
                    name: None,
                    attributes,
                });
            }
            "struct_item" | "enum_item" | "trait_item" | "union_item" => {
                let mut attributes = rust_outer_attributes(node, source);
                if let Some(body) = node.child_by_field_name("body") {
                    attributes.extend(rust_inner_attributes(body, source));
                }
                out.push(Scope::Type {
                    name: field_text(node, "name", source),
                    bases: Vec::new(),
                    attributes,
                });
            }
            "function_item" => {
                let mut attributes = rust_outer_attributes(node, source);
                if let Some(body) = node.child_by_field_name("body") {
                    attributes.extend(rust_inner_attributes(body, source));
                }
                out.push(Scope::Function {
                    name: field_text(node, "name", source),
                    attributes,
                });
            }
            "block" => {
                // Outer `attribute_item` children of a block belong to their
                // following statement, not the block itself; only preceding
                // siblings (`#[cfg(test)] { … }`) and inner `#![…]` apply here.
                let mut attributes = rust_outer_attributes(node, source);
                attributes.extend(rust_inner_attributes(node, source));
                if !attributes.is_empty() {
                    out.push(Scope::Block { attributes });
                }
            }
            "match_arm" => {
                // `match_arm` owns its outer attributes as direct children.
                let mut attributes = rust_outer_attributes(node, source);
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    if matches!(child.kind(), "attribute_item" | "inner_attribute_item") {
                        if let Some(text) = node_text(child, source) {
                            attributes.push(text);
                        }
                    }
                }
                if !attributes.is_empty() {
                    out.push(Scope::Block { attributes });
                }
            }
            "declaration_list" | "attribute_item" | "inner_attribute_item" => {}
            _ => {
                let attributes = rust_outer_attributes(node, source);
                if !attributes.is_empty() {
                    out.push(Scope::Block { attributes });
                }
            }
        }
        current = node.parent();
    }
    out
}

/// Contiguous preceding `attribute_item` siblings of `node`, skipping comments.
fn rust_outer_attributes<'a>(node: Node<'_>, source: &'a str) -> Vec<&'a str> {
    let mut attrs = Vec::new();
    let mut prev = node.prev_sibling();
    while let Some(sibling) = prev {
        match sibling.kind() {
            "attribute_item" => {
                if let Some(text) = node_text(sibling, source) {
                    attrs.push(text);
                }
            }
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        prev = sibling.prev_sibling();
    }
    attrs.reverse();
    attrs
}

/// Direct `inner_attribute_item` (`#![…]`) children of a file, module, or block.
fn rust_inner_attributes<'a>(node: Node<'_>, source: &'a str) -> Vec<&'a str> {
    let mut attrs = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "inner_attribute_item" {
            if let Some(text) = node_text(child, source) {
                attrs.push(text);
            }
        }
    }
    attrs
}

fn java_scopes<'a>(source: &'a str, start: Node<'_>) -> Vec<Scope<'a>> {
    let mut out = Vec::new();
    let mut current = Some(start);
    while let Some(node) = current {
        match node.kind() {
            "class_declaration"
            | "interface_declaration"
            | "record_declaration"
            | "enum_declaration" => {
                out.push(Scope::Type {
                    name: field_text(node, "name", source),
                    bases: java_bases(node, source),
                    attributes: java_annotations(node, source),
                });
            }
            "method_declaration" | "constructor_declaration" => {
                out.push(Scope::Function {
                    name: field_text(node, "name", source),
                    attributes: java_annotations(node, source),
                });
            }
            _ => {}
        }
        current = node.parent();
    }
    out
}

fn java_annotations<'a>(node: Node<'_>, source: &'a str) -> Vec<&'a str> {
    let mut attrs = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "annotation" | "marker_annotation" => {
                if let Some(text) = node_text(child, source) {
                    attrs.push(text);
                }
            }
            "modifiers" => {
                let mut mod_cursor = child.walk();
                for modifier in child.children(&mut mod_cursor) {
                    if matches!(modifier.kind(), "annotation" | "marker_annotation") {
                        if let Some(text) = node_text(modifier, source) {
                            attrs.push(text);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    attrs
}

fn java_bases<'a>(node: Node<'_>, source: &'a str) -> Vec<&'a str> {
    let mut bases = Vec::new();
    if let Some(superclass) = node.child_by_field_name("superclass") {
        let mut cursor = superclass.walk();
        for child in superclass.named_children(&mut cursor) {
            if let Some(text) = node_text(child, source) {
                bases.push(strip_type_args(text));
            }
        }
    }
    if let Some(interfaces) = node.child_by_field_name("interfaces") {
        let mut cursor = interfaces.walk();
        for child in interfaces.named_children(&mut cursor) {
            if child.kind() == "type_list" {
                let mut list_cursor = child.walk();
                for ty in child.named_children(&mut list_cursor) {
                    if let Some(text) = node_text(ty, source) {
                        bases.push(strip_type_args(text));
                    }
                }
            }
        }
    }
    bases
}

fn python_scopes<'a>(source: &'a str, start: Node<'_>) -> Vec<Scope<'a>> {
    let mut out = Vec::new();
    let mut current = Some(start);
    while let Some(node) = current {
        match node.kind() {
            "class_definition" => {
                out.push(Scope::Type {
                    name: field_text(node, "name", source),
                    bases: python_bases(node, source),
                    attributes: python_decorators(node, source),
                });
            }
            "function_definition" => {
                out.push(Scope::Function {
                    name: field_text(node, "name", source),
                    attributes: python_decorators(node, source),
                });
            }
            _ => {}
        }
        current = node.parent();
    }
    out
}

fn python_decorators<'a>(node: Node<'_>, source: &'a str) -> Vec<&'a str> {
    let Some(parent) = node.parent().filter(|p| p.kind() == "decorated_definition") else {
        return Vec::new();
    };
    let mut attrs = Vec::new();
    let mut cursor = parent.walk();
    for child in parent.children(&mut cursor) {
        if child.kind() == "decorator" {
            if let Some(text) = node_text(child, source) {
                attrs.push(text.trim());
            }
        }
    }
    attrs
}

fn python_bases<'a>(node: Node<'_>, source: &'a str) -> Vec<&'a str> {
    let Some(superclasses) = node.child_by_field_name("superclasses") else {
        return Vec::new();
    };
    let mut bases = Vec::new();
    let mut cursor = superclasses.walk();
    for child in superclasses.named_children(&mut cursor) {
        if matches!(child.kind(), "keyword_argument" | "comment") {
            continue;
        }
        if let Some(text) = node_text(child, source) {
            bases.push(strip_type_args(text));
        }
    }
    bases
}

fn js_scopes<'a>(source: &'a str, start: Node<'_>) -> Vec<Scope<'a>> {
    let mut out = Vec::new();
    let mut current = Some(start);
    let mut prev: Option<Node<'_>> = None;
    let mut from_callback_arg = false;

    while let Some(node) = current {
        match node.kind() {
            "class_declaration" | "abstract_class_declaration" | "class" => {
                let mut attributes = js_direct_decorators(node, source);
                if let Some(export) = node.parent().filter(|p| p.kind() == "export_statement") {
                    attributes.extend(js_direct_decorators(export, source));
                }
                out.push(Scope::Type {
                    name: field_text(node, "name", source),
                    bases: Vec::new(),
                    attributes,
                });
                from_callback_arg = false;
            }
            "method_definition" => {
                let mut attributes = js_direct_decorators(node, source);
                attributes.extend(js_preceding_decorators(node, source));
                out.push(Scope::Function {
                    name: field_text(node, "name", source),
                    attributes,
                });
                from_callback_arg = false;
            }
            "function_declaration" => {
                out.push(Scope::Function {
                    name: field_text(node, "name", source),
                    attributes: Vec::new(),
                });
                from_callback_arg = false;
            }
            "arguments" => {
                from_callback_arg = prev.is_some_and(|child| {
                    matches!(
                        child.kind(),
                        "arrow_function" | "function_expression" | "generator_function"
                    )
                });
            }
            "call_expression" => {
                if from_callback_arg {
                    if let (Some(callee), Some(args)) = (
                        field_text(node, "function", source),
                        node.child_by_field_name("arguments"),
                    ) {
                        let mut cursor = args.walk();
                        let arg_count = args
                            .named_children(&mut cursor)
                            .filter(|c| c.kind() != "comment")
                            .count();
                        out.push(Scope::CallbackCall { callee, arg_count });
                    }
                }
                from_callback_arg = false;
            }
            "if_statement" => {
                if prev.is_some_and(|child| node.child_by_field_name("consequence") == Some(child))
                {
                    if let Some(cond) = field_text(node, "condition", source) {
                        out.push(Scope::Condition {
                            text: cond
                                .trim_matches(|c: char| c.is_whitespace() || c == '(' || c == ')'),
                        });
                    }
                }
                from_callback_arg = false;
            }
            _ => {
                from_callback_arg = false;
            }
        }
        prev = Some(node);
        current = node.parent();
    }
    out
}

fn js_direct_decorators<'a>(node: Node<'_>, source: &'a str) -> Vec<&'a str> {
    let mut attrs = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "decorator" {
            if let Some(text) = node_text(child, source) {
                attrs.push(text.trim());
            }
        }
    }
    attrs
}

/// In TypeScript's grammar, method decorators are preceding sibling nodes in `class_body`.
fn js_preceding_decorators<'a>(node: Node<'_>, source: &'a str) -> Vec<&'a str> {
    let mut attrs = Vec::new();
    let mut prev = node.prev_sibling();
    while let Some(sibling) = prev {
        match sibling.kind() {
            "decorator" => {
                if let Some(text) = node_text(sibling, source) {
                    attrs.push(text.trim());
                }
            }
            "comment" => {}
            _ => break,
        }
        prev = sibling.prev_sibling();
    }
    attrs.reverse();
    attrs
}

fn strip_type_args(text: &str) -> &str {
    text.split(['<', '[']).next().unwrap_or(text).trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scopes_at<'a>(language: Language, source: &'a str, needle: &str) -> Vec<Scope<'a>> {
        let offset = source.find(needle).expect("needle present");
        let prefix = &source[..offset];
        let line = prefix.bytes().filter(|&b| b == b'\n').count();
        let column = prefix.rsplit('\n').next().map_or(offset, str::len);
        let tree = ScopeTree::parse(language, source).expect("language supports scopes");
        tree.enclosing_scopes(source, line, column)
    }

    #[test]
    fn rust_finds_enclosing_mod_impl_nested_fn_and_inner_attributes() {
        let src = r#"#![cfg(test)]

#[cfg(test)]
/// Module doc comment.
mod tests {
    mod inner {
        struct Fixture;

        #[cfg(all(test, unix))]
        impl Fixture {
            fn helper() {
                target_in_impl();
            }
        }

        #[test]
        fn outer() {
            fn nested() {
                target_in_nested();
            }
            nested();
        }
    }
}

fn prod() {
    #[cfg(test)]
    {
        target_in_block();
    }
    target_in_prod();
}
"#;
        let in_impl = scopes_at(Language::Rust, src, "target_in_impl");
        assert!(in_impl.iter().any(|s| matches!(
            s,
            Scope::Container { name: None, attributes }
                if attributes.contains(&"#[cfg(all(test, unix))]")
        )));
        assert!(in_impl.iter().any(|s| matches!(
            s,
            Scope::Container { name: Some("tests"), attributes }
                if attributes.contains(&"#[cfg(test)]")
        )));
        assert!(in_impl.iter().any(|s| matches!(
            s,
            Scope::File { attributes } if attributes.contains(&"#![cfg(test)]")
        )));

        let in_nested = scopes_at(Language::Rust, src, "target_in_nested");
        assert!(in_nested.iter().any(|s| matches!(
            s,
            Scope::Function { name: Some("outer"), attributes }
                if attributes.contains(&"#[test]")
        )));

        let in_block = scopes_at(Language::Rust, src, "target_in_block");
        assert!(in_block.iter().any(|s| matches!(
            s,
            Scope::Block { attributes } if attributes.contains(&"#[cfg(test)]")
        )));

        let in_prod = scopes_at(Language::Rust, src, "target_in_prod");
        assert!(!in_prod
            .iter()
            .any(|s| matches!(s, Scope::Container { .. } | Scope::Block { .. })));
    }

    #[test]
    fn rust_outer_attributes_do_not_leak_to_following_siblings() {
        let src = r#"#[cfg(test)]
fn only_in_tests() {}

fn prod() {
    target();
}
"#;
        let scopes = scopes_at(Language::Rust, src, "target");
        assert_eq!(
            scopes,
            vec![
                Scope::Function {
                    name: Some("prod"),
                    attributes: vec![],
                },
                Scope::File { attributes: vec![] },
            ]
        );
    }

    #[test]
    fn rust_match_arm_and_statement_attributes_stay_local() {
        let src = r#"fn prod(flag: bool) {
    match flag {
        #[cfg(test)]
        true => in_test_arm(),
        false => in_prod_arm(),
    }
    #[cfg(test)]
    in_test_stmt();
    in_prod_stmt();
}
"#;
        let test_arm = scopes_at(Language::Rust, src, "in_test_arm");
        assert!(test_arm.iter().any(|s| matches!(
            s,
            Scope::Block { attributes } if attributes.contains(&"#[cfg(test)]")
        )));
        let prod_arm = scopes_at(Language::Rust, src, "in_prod_arm");
        assert!(!prod_arm.iter().any(|s| matches!(s, Scope::Block { .. })));

        let test_stmt = scopes_at(Language::Rust, src, "in_test_stmt");
        assert!(test_stmt.iter().any(|s| matches!(
            s,
            Scope::Block { attributes } if attributes.contains(&"#[cfg(test)]")
        )));
        let prod_stmt = scopes_at(Language::Rust, src, "in_prod_stmt");
        assert!(!prod_stmt.iter().any(|s| matches!(s, Scope::Block { .. })));
    }

    #[test]
    fn out_of_range_and_empty_inputs_return_empty_without_panicking() {
        let tree = ScopeTree::parse(Language::Rust, "").unwrap();
        assert_eq!(
            tree.enclosing_scopes("", 0, 0),
            vec![Scope::File { attributes: vec![] }]
        );
        assert!(tree.enclosing_scopes("", 99, 99).is_empty());
        assert!(ScopeTree::parse(Language::Go, "package main\n").is_none());
    }

    #[test]
    fn java_finds_nested_class_annotations_and_superclasses() {
        let src = r#"class Outer extends junit.framework.TestCase {
    @Nested
    class WhenEmpty {
        void helper() {
            target();
        }
    }
}
"#;
        let scopes = scopes_at(Language::Java, src, "target");
        assert_eq!(
            scopes,
            vec![
                Scope::Function {
                    name: Some("helper"),
                    attributes: vec![],
                },
                Scope::Type {
                    name: Some("WhenEmpty"),
                    bases: vec![],
                    attributes: vec!["@Nested"],
                },
                Scope::Type {
                    name: Some("Outer"),
                    bases: vec!["junit.framework.TestCase"],
                    attributes: vec![],
                },
            ]
        );
    }

    #[test]
    fn python_finds_decorated_functions_and_enclosing_test_classes() {
        let src = r#"import unittest

class TestReader(unittest.TestCase):
    @pytest.fixture
    def helper(self):
        def inner():
            target()
        inner()
"#;
        let scopes = scopes_at(Language::Python, src, "target");
        assert_eq!(
            scopes,
            vec![
                Scope::Function {
                    name: Some("inner"),
                    attributes: vec![],
                },
                Scope::Function {
                    name: Some("helper"),
                    attributes: vec!["@pytest.fixture"],
                },
                Scope::Type {
                    name: Some("TestReader"),
                    bases: vec!["unittest.TestCase"],
                    attributes: vec![],
                },
            ]
        );
    }

    #[test]
    fn ts_finds_describe_callbacks_vitest_guards_and_method_decorators() {
        let src = r#"function prod() {
    return test(direct_arg());
}

describe("reader", () => {
    function helper() {
        in_describe();
    }
    it.skip("handles empty", () => {
        helper();
    });
});

if (import.meta.vitest) {
    function in_vitest() {
        vitest_call();
    }
} else {
    function in_else() {
        else_call();
    }
}

class Suite {
    @Test
    checks() {
        in_decorated();
    }
}
"#;
        let direct = scopes_at(Language::TypeScript, src, "direct_arg");
        assert!(!direct
            .iter()
            .any(|s| matches!(s, Scope::CallbackCall { .. })));

        let described = scopes_at(Language::TypeScript, src, "in_describe");
        assert_eq!(
            described,
            vec![
                Scope::Function {
                    name: Some("helper"),
                    attributes: vec![],
                },
                Scope::CallbackCall {
                    callee: "describe",
                    arg_count: 2,
                },
            ]
        );

        let nested_it = scopes_at(Language::TypeScript, src, "helper();");
        assert_eq!(
            nested_it,
            vec![
                Scope::CallbackCall {
                    callee: "it.skip",
                    arg_count: 2,
                },
                Scope::CallbackCall {
                    callee: "describe",
                    arg_count: 2,
                },
            ]
        );

        let vitest = scopes_at(Language::TypeScript, src, "vitest_call");
        assert!(vitest.contains(&Scope::Condition {
            text: "import.meta.vitest",
        }));

        let in_else = scopes_at(Language::TypeScript, src, "else_call");
        assert!(!in_else.iter().any(|s| matches!(s, Scope::Condition { .. })));

        let decorated = scopes_at(Language::TypeScript, src, "in_decorated");
        assert!(decorated.contains(&Scope::Function {
            name: Some("checks"),
            attributes: vec!["@Test"],
        }));
    }
}
