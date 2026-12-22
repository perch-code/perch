pub use perch_core::references::*;

use perch_core::SubjectState;
use serde::Deserialize;

/// The search for `query` in `repo`: the most recently updated
/// with nothing typed, and the titles that have the words otherwise.
pub fn search_terms(repo: &str, query: &str) -> String {
    let query = query.trim();
    if query.is_empty() {
        return format!("repo:{repo} sort:updated-desc");
    }
    let words: Vec<String> = query
        .split_whitespace()
        .map(|word| {
            let special = word.contains([':', '"', '\\'])
                || word.starts_with('-')
                || matches!(word, "OR" | "AND" | "NOT");
            if special {
                let escaped = word.replace('\\', "\\\\").replace('"', "\\\"");
                format!("\"{escaped}\"")
            } else {
                word.to_string()
            }
        })
        .collect();
    format!("repo:{repo} in:title {}", words.join(" "))
}

/// The search, and the issue or pull request with the number when the
/// query is one.
pub fn issue_references_query() -> &'static str {
    "query($owner: String!, $name: String!, $search: String!, $first: Int!, $number: Int!, $byNumber: Boolean!) {
  repository(owner: $owner, name: $name) {
    issueOrPullRequest(number: $number) @include(if: $byNumber) {
      ...Reference
    }
  }
  search(query: $search, type: ISSUE, first: $first) {
    nodes { ...Reference }
  }
}
fragment Reference on IssueOrPullRequest {
  __typename
  ... on Issue { number title state stateReason }
  ... on PullRequest { number title state isDraft }
}"
}

#[derive(Debug, Deserialize)]
pub struct IssueReferencesData {
    #[serde(default)]
    repository: Option<RepositoryNode>,
    #[serde(default)]
    search: Option<SearchNode>,
}

#[derive(Debug, Deserialize)]
struct RepositoryNode {
    #[serde(default, rename = "issueOrPullRequest")]
    issue_or_pull_request: Option<ReferenceNode>,
}

#[derive(Debug, Deserialize)]
struct SearchNode {
    #[serde(default)]
    nodes: Vec<Option<ReferenceNode>>,
}

#[derive(Debug, Deserialize)]
struct ReferenceNode {
    #[serde(default, rename = "__typename")]
    typename: String,
    #[serde(default)]
    number: Option<u64>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default, rename = "stateReason")]
    state_reason: Option<String>,
    #[serde(default, rename = "isDraft")]
    is_draft: bool,
}

impl ReferenceNode {
    fn into_reference(self) -> Option<IssueReference> {
        let state = match (self.typename.as_str(), self.state.as_str()) {
            ("PullRequest", "MERGED") => SubjectState::PrMerged,
            ("PullRequest", "CLOSED") => SubjectState::PrClosed,
            ("PullRequest", _) if self.is_draft => SubjectState::PrDraft,
            ("PullRequest", _) => SubjectState::PrOpen,
            ("Issue", "CLOSED") => match self.state_reason.as_deref() {
                Some("NOT_PLANNED" | "DUPLICATE") => SubjectState::IssueNotPlanned,
                _ => SubjectState::IssueClosed,
            },
            ("Issue", _) => SubjectState::IssueOpen,
            _ => return None,
        };
        Some(IssueReference {
            number: self.number?,
            title: self.title,
            state,
        })
    }
}

impl IssueReferencesData {
    /// The one with the number first, then the search's in GitHub's
    /// order, each once. A node GitHub could not resolve is left out.
    pub fn into_references(self) -> Vec<IssueReference> {
        let by_number = self.repository.and_then(|r| r.issue_or_pull_request);
        let found = self.search.map(|s| s.nodes).unwrap_or_default();
        let mut out: Vec<IssueReference> = Vec::new();
        for node in by_number.into_iter().chain(found.into_iter().flatten()) {
            if let Some(reference) = node.into_reference() {
                if !out.iter().any(|r| r.number == reference.number) {
                    out.push(reference);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_number_comes_first_then_the_search_each_once() {
        let data: IssueReferencesData = serde_json::from_str(
            r#"{
              "repository": {"issueOrPullRequest":
                {"__typename":"PullRequest","number":12,"title":"Fence","state":"OPEN","isDraft":true}},
              "search": {"nodes": [
                {"__typename":"Issue","number":120,"title":"Leak","state":"CLOSED","stateReason":"NOT_PLANNED"},
                null,
                {"__typename":"PullRequest","number":12,"title":"Fence","state":"OPEN","isDraft":true},
                {"__typename":"PullRequest","number":121,"title":"Merge","state":"MERGED","isDraft":false},
                {"__typename":"Issue","number":122,"title":"Done","state":"CLOSED","stateReason":"COMPLETED"},
                {"__typename":"Discussion","number":7,"title":"Other"}
              ]}
            }"#,
        )
        .unwrap();
        let got: Vec<(u64, SubjectState)> = data
            .into_references()
            .into_iter()
            .map(|r| (r.number, r.state))
            .collect();
        assert_eq!(
            got,
            [
                (12, SubjectState::PrDraft),
                (120, SubjectState::IssueNotPlanned),
                (121, SubjectState::PrMerged),
                (122, SubjectState::IssueClosed),
            ]
        );
    }

    #[test]
    fn a_number_nobody_has_leaves_the_search() {
        let data: IssueReferencesData = serde_json::from_str(
            r#"{"repository":{"issueOrPullRequest":null},
                "search":{"nodes":[{"__typename":"Issue","number":3,"title":"A","state":"OPEN"}]}}"#,
        )
        .unwrap();
        assert_eq!(data.into_references().len(), 1);
    }

    #[test]
    fn nothing_typed_lists_the_recently_updated() {
        assert_eq!(search_terms("a/b", ""), "repo:a/b sort:updated-desc");
        assert_eq!(search_terms("a/b", "rfc"), "repo:a/b in:title rfc");
        assert_eq!(
            search_terms("a/b", "  durability   level "),
            "repo:a/b in:title durability level"
        );
        assert_eq!(
            search_terms("a/b", "DurabilityLevel::Remote"),
            r#"repo:a/b in:title "DurabilityLevel::Remote""#
        );
        assert_eq!(
            search_terms("a/b", "repo:other/repo -is:open OR fix"),
            r#"repo:a/b in:title "repo:other/repo" "-is:open" "OR" fix"#
        );
    }
}
