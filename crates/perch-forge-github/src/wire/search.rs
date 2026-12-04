pub use perch_core::search::*;

use jiff::Timestamp;
use serde::Deserialize;

use crate::wire::items::SubjectKind;
use crate::wire::pulls::UserRef;

/// GitHub serves at most the first thousand results of a search.
pub const SEARCH_RESULT_CAP: u64 = 1000;
#[derive(Debug, Deserialize)]
pub struct SearchPayload {
    #[serde(default)]
    total_count: u64,
    #[serde(default)]
    items: Vec<SearchItemPayload>,
}

#[derive(Debug, Deserialize)]
struct SearchItemPayload {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    state_reason: Option<String>,
    #[serde(default)]
    draft: Option<bool>,
    #[serde(default)]
    user: Option<UserRef>,
    created_at: Option<Timestamp>,
    updated_at: Timestamp,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    repository_url: String,
    #[serde(default)]
    pull_request: Option<PullRef>,
}

#[derive(Debug, Deserialize)]
struct PullRef {
    #[serde(default)]
    merged_at: Option<Timestamp>,
}

impl SearchPayload {
    /// The page, and whether one after it, `page` of `per_page`, would
    /// have anything.
    pub fn into_page(self, host: &str, page: u32, per_page: u32) -> SearchPage {
        let shown = u64::from(page) * u64::from(per_page);
        let more = shown < self.total_count.min(SEARCH_RESULT_CAP);
        let hits = self
            .items
            .into_iter()
            .filter_map(|item| {
                let repo = repo_of(host, &item.repository_url)?;
                let (login, avatar) = item
                    .user
                    .map(|u| (u.login, u.avatar_url))
                    .unwrap_or_default();
                Some(SearchHit {
                    kind: if item.pull_request.is_some() {
                        SubjectKind::PullRequest
                    } else {
                        SubjectKind::Issue
                    },
                    merged: item
                        .pull_request
                        .as_ref()
                        .is_some_and(|pr| pr.merged_at.is_some()),
                    repo,
                    number: item.number,
                    title: item.title,
                    state: item.state,
                    state_reason: item.state_reason,
                    draft: item.draft.unwrap_or(false),
                    author_login: login,
                    author_avatar_url: avatar,
                    created_at: item.created_at,
                    updated_at: item.updated_at,
                    html_url: item.html_url,
                })
            })
            .collect();
        SearchPage { hits, more }
    }
}

/// `owner/repo` from `https://api.github.com/repos/owner/repo`, or an
/// enterprise host's `…/api/v3/repos/owner/repo`.
fn repo_of(host: &str, repository_url: &str) -> Option<perch_core::RepoKey> {
    let url = url::Url::parse(repository_url).ok()?;
    if !matches!(url.scheme(), "https" | "http") {
        return None;
    }
    let mut segments = url.path_segments()?.rev();
    let name = segments.next()?;
    let owner = segments.next()?;
    if segments.next()? != "repos" {
        return None;
    }
    crate::wire::repo_key(host, &format!("{owner}/{name}")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use perch_core::SubjectState;

    #[test]
    fn a_page_reads_pull_requests_and_issues_and_knows_when_there_is_more() {
        let body = r#"{"total_count": 51, "incomplete_results": false, "items": [
            {"number": 7, "title": "Fence", "state": "open", "draft": true,
             "user": {"login": "rohan", "avatar_url": "https://avatars/1"},
             "updated_at": "2026-09-20T10:00:00Z", "html_url": "https://github.com/a/b/pull/7",
             "repository_url": "https://api.github.com/repos/a/b",
             "pull_request": {"merged_at": null}},
            {"number": 8, "title": "Merged", "state": "closed",
             "updated_at": "2026-09-19T10:00:00Z",
             "repository_url": "https://git.corp/api/v3/repos/repos/App",
             "pull_request": {"merged_at": "2026-09-19T10:00:00Z"}},
            {"number": 9, "title": "Wontfix", "state": "closed", "state_reason": "not_planned",
             "draft": null, "updated_at": "2026-09-18T10:00:00Z",
             "repository_url": "https://api.github.com/repos/a/b"},
            {"number": 10, "title": "Again", "state": "closed", "state_reason": "duplicate",
             "updated_at": "2026-09-17T10:00:00Z",
             "repository_url": "https://api.github.com/repos/a/b"}
        ]}"#;
        let payload: SearchPayload = serde_json::from_str(body).unwrap();
        let page = payload.into_page(perch_core::GITHUB_COM, 1, 50);
        assert!(page.more, "51 results, 50 a page");
        let states: Vec<SubjectState> = page.hits.iter().map(SearchHit::subject_state).collect();
        assert_eq!(
            states,
            [
                SubjectState::PrDraft,
                SubjectState::PrMerged,
                SubjectState::IssueNotPlanned,
                SubjectState::IssueNotPlanned
            ]
        );
        assert_eq!(page.hits[0].repo.path(), "a/b");
        assert_eq!(page.hits[0].author_login, "rohan");
        assert_eq!(
            page.hits[1].repo.path(),
            "repos/App",
            "an enterprise host's"
        );
        assert_eq!(page.hits[2].kind, SubjectKind::Issue);

        let payload: SearchPayload = serde_json::from_str(body).unwrap();
        assert!(!payload.into_page(perch_core::GITHUB_COM, 2, 50).more);
    }

    #[test]
    fn github_serves_no_more_than_a_thousand() {
        let payload: SearchPayload =
            serde_json::from_str(r#"{"total_count": 5000, "items": []}"#).unwrap();
        assert!(!payload.into_page(perch_core::GITHUB_COM, 20, 50).more);
    }
}
