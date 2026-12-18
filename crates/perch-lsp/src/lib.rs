//! A small language server client.
//!
//! Hand-rolled rather than built on a framework: the review view needs a
//! dozen requests and three notifications, and owning the loop keeps request
//! matching, progress reporting, and shutdown explicit.

pub mod client;
pub mod install;
pub mod server;
pub mod transport;

pub use client::{Client, Request};
pub use install::install;
pub use server::{
    find, kinds_at_root, language_id, outdated, partial, start_warnings, summary_line, sweep, Env,
    Install, Missing, Need, Outdated, ServerKind, ServerSpec, Status,
};

pub use lsp_types;

/// Flatten a hover reply into markdown.
///
/// Legacy `MarkedString::LanguageString` entries (such as jdtls's Java
/// signatures) are wrapped in fenced code blocks so the tooltip renders
/// and formats them the same as `MarkupKind::Markdown` replies.
pub fn render_hover(hover: &lsp_types::Hover) -> String {
    use lsp_types::{HoverContents, MarkedString};
    match &hover.contents {
        HoverContents::Scalar(MarkedString::String(s)) => s.clone(),
        HoverContents::Scalar(MarkedString::LanguageString(s)) => fence_code(&s.language, &s.value),
        HoverContents::Markup(m) => m.value.clone(),
        HoverContents::Array(items) => items
            .iter()
            .filter_map(|item| {
                let block = match item {
                    MarkedString::String(s) => s.clone(),
                    MarkedString::LanguageString(s) => fence_code(&s.language, &s.value),
                };
                (!block.trim().is_empty()).then_some(block)
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
    }
}

fn fence_code(language: &str, value: &str) -> String {
    if value.trim().is_empty() {
        return String::new();
    }
    let mut longest = 0usize;
    let mut run = 0usize;
    for b in value.bytes() {
        if b == b'`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let ticks = "`".repeat(longest.max(2) + 1);
    let body = value.trim_end_matches(['\r', '\n']);
    let lang = language.trim();
    format!("{ticks}{lang}\n{body}\n{ticks}")
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("could not start {binary}: {source}")]
    Spawn {
        binary: String,
        source: std::io::Error,
    },
    #[error("the language server exited")]
    Exited,
    #[error("the language server exited: {0}")]
    ExitedSaying(String),
    #[error("the language server did not answer in time")]
    Timeout,
    /// Asked before the server had read the workspace, and answered with
    /// nothing, or not at all, before it had.
    #[error("{server} is still loading")]
    Loading { server: &'static str },
    #[error("the language server reported: {0}")]
    Server(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::{
        Hover, HoverContents, LanguageString, MarkedString, MarkupContent, MarkupKind,
    };

    #[test]
    fn language_strings_render_as_fenced_code_blocks() {
        let hover = Hover {
            contents: HoverContents::Array(vec![
                MarkedString::LanguageString(LanguageString {
                    language: "java".into(),
                    value: "void Main.startNew(int a, int b)".into(),
                }),
                MarkedString::String("Starts a new writer.".into()),
            ]),
            range: None,
        };
        assert_eq!(
            render_hover(&hover),
            "```java\nvoid Main.startNew(int a, int b)\n```\n\nStarts a new writer."
        );
    }

    #[test]
    fn fence_lengthens_when_value_contains_backticks() {
        let hover = Hover {
            contents: HoverContents::Scalar(MarkedString::LanguageString(LanguageString {
                language: "rust".into(),
                value: "const MD: &str = \"```\";".into(),
            })),
            range: None,
        };
        assert_eq!(
            render_hover(&hover),
            "````rust\nconst MD: &str = \"```\";\n````"
        );
    }

    #[test]
    fn markup_passes_through_unchanged() {
        let hover = Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: "```go\nfunc f(a int)\n```".into(),
            }),
            range: None,
        };
        assert_eq!(render_hover(&hover), "```go\nfunc f(a int)\n```");
    }
}
