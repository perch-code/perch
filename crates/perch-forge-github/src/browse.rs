//! Compile a forge-neutral `BrowseQuery` into GitHub's `/search/issues` syntax.

use perch_core::ItemKind;
use perch_forge::{BrowseQuery, BrowseSort, FilterState, Involvement};

/// Build a GitHub Search query string from a structured `BrowseQuery`.
pub fn compile_search_query(query: &BrowseQuery) -> String {
    let mut terms: Vec<String> = Vec::new();

    match query.kind {
        Some(ItemKind::PullRequest) => terms.push("is:pr".into()),
        Some(ItemKind::Issue) => terms.push("is:issue".into()),
        None => {}
    }

    match query.state {
        Some(FilterState::Open) => terms.push("is:open".into()),
        Some(FilterState::Closed) => terms.push("is:closed".into()),
        Some(FilterState::Merged) => terms.push("is:merged".into()),
        Some(FilterState::All) | None => {}
    }

    match query.involvement {
        Involvement::Any => {}
        Involvement::AuthoredByMe => terms.push("author:@me".into()),
        Involvement::ReviewRequestedFromMe => terms.push("review-requested:@me".into()),
        Involvement::AssignedToMe => terms.push("assignee:@me".into()),
        Involvement::MentioningMe => terms.push("mentions:@me".into()),
    }

    for repo in &query.repos {
        terms.push(format!("repo:{}", repo.path()));
    }

    if let Some(text) = query
        .text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        terms.push(text.to_string());
    }

    match query.sort {
        BrowseSort::UpdatedDesc => terms.push("sort:updated-desc".into()),
        BrowseSort::CreatedDesc => terms.push("sort:created-desc".into()),
    }

    terms.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use perch_core::RepoKey;

    #[test]
    fn compiles_structured_browse_query_to_github_search_syntax() {
        let q = BrowseQuery {
            repos: vec![RepoKey::github("perch-code/perch").unwrap()],
            kind: Some(ItemKind::PullRequest),
            state: Some(FilterState::Open),
            involvement: Involvement::ReviewRequestedFromMe,
            text: Some("forge".into()),
            sort: BrowseSort::UpdatedDesc,
            limit: 25,
        };
        assert_eq!(
            compile_search_query(&q),
            "is:pr is:open review-requested:@me repo:perch-code/perch forge sort:updated-desc"
        );
    }
}
