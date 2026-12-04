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
        Some(FilterState::ClosedOrMerged) => terms.push("is:closed".into()),
        Some(FilterState::Closed) => {
            terms.push("is:closed".into());
            if query.kind != Some(ItemKind::Issue) {
                terms.push(
                    if query.kind == Some(ItemKind::PullRequest) {
                        "is:unmerged"
                    } else {
                        "-is:merged"
                    }
                    .into(),
                );
            }
        }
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
        // Treat free text as literals, including search qualifiers, quotes and operators.
        let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
        terms.push(format!("\"{escaped}\""));
    }

    terms.push("archived:false".into());
    match query.sort {
        BrowseSort::UpdatedDesc => terms.push("sort:updated-desc".into()),
        BrowseSort::UpdatedAsc => terms.push("sort:updated-asc".into()),
        BrowseSort::CreatedAsc => terms.push("sort:created-asc".into()),
        BrowseSort::CreatedDesc => terms.push("sort:created-desc".into()),
    }

    terms.join(" ")
}

/// Batch the repository qualifiers into native searches that fit GitHub's
/// query length. Each batch remains confined to this account.
pub(super) fn search_batches(query: &BrowseQuery) -> Vec<String> {
    const QUERY_BYTES: usize = 256;
    let mut base = query.clone();
    base.repos.clear();
    let fixed = compile_search_query(&base).len();
    let mut bytes = fixed;
    let mut compiled = Vec::new();
    let mut repos = query.repos.clone();
    repos.sort();
    repos.dedup();
    for repo in repos {
        let term = repo.path().len() + " repo:".len();
        if !base.repos.is_empty() && bytes + term > QUERY_BYTES {
            compiled.push(compile_search_query(&base));
            base.repos.clear();
            bytes = fixed;
        }
        base.repos.push(repo);
        bytes += term;
    }
    compiled.push(compile_search_query(&base));
    compiled
}

#[cfg(test)]
mod tests {
    use super::*;
    use perch_core::RepoKey;

    #[test]
    fn repo_batches_bound_requests_and_preserve_every_filter() {
        let repos = (0..40)
            .map(|n| RepoKey::github(&format!("organisation/repository-{n:02}")).unwrap())
            .collect::<Vec<_>>();
        let query = BrowseQuery {
            repos: repos.clone(),
            involvement: Involvement::AssignedToMe,
            state: Some(FilterState::ClosedOrMerged),
            ..Default::default()
        };
        let batches = search_batches(&query);
        assert!(batches.len() > 1 && batches.len() < repos.len() / 2);
        assert!(batches.iter().all(|q| q.len() <= 256
            && q.contains("is:closed")
            && q.contains("assignee:@me")
            && !q.contains("unmerged")));
        let observed = batches
            .iter()
            .flat_map(|q| q.split_whitespace().filter_map(|s| s.strip_prefix("repo:")))
            .collect::<Vec<_>>();
        assert_eq!(
            observed,
            repos.iter().map(RepoKey::path).collect::<Vec<_>>()
        );
    }

    #[test]
    fn compiles_structured_browse_query_to_github_search_syntax() {
        let q = BrowseQuery {
            repos: vec![RepoKey::github("perch-code/perch").unwrap()],
            kind: Some(ItemKind::PullRequest),
            state: Some(FilterState::Open),
            involvement: Involvement::ReviewRequestedFromMe,
            text: Some("forge".into()),
            sort: BrowseSort::UpdatedDesc,
            limit: Some(25),
        };
        assert_eq!(
            compile_search_query(&q),
            "is:pr is:open review-requested:@me repo:perch-code/perch \"forge\" archived:false sort:updated-desc"
        );
    }
}
