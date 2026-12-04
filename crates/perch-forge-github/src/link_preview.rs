//! Lightweight previews of GitHub URLs for hover cards: issues, pull
//! requests, commits, discussions, releases, blobs and repositories.
//!
//! One GraphQL query answers for any supported GitHub URL. An `/issues/N`
//! link that actually names a pull request resolves to a pull request in
//! the same round trip via `issueOrPullRequest`.

use jiff::Timestamp;
use serde::Deserialize;

use crate::items::Label;
use crate::model::SubjectState;

pub use perch_forge::preview::{
    excerpt, slice_lines, Preview as GitHubPreview, Target as GitHubLink, EXCERPT_CHARS,
    PREVIEW_CODE_LINES,
};

pub use perch_forge::preview::parse_github as parse;

// ---------------------------------------------------------------------
// GraphQL queries & response decoding
// ---------------------------------------------------------------------

pub(crate) const SUBJECT_QUERY: &str = r#"
query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    nameWithOwner
    issueOrPullRequest(number: $number) {
      __typename
      ... on Issue {
        number
        title
        state
        stateReason
        bodyText
        createdAt
        closedAt
        author { login avatarUrl }
        labels(first: 6) { nodes { name color } }
        comments { totalCount }
      }
      ... on PullRequest {
        number
        title
        state
        isDraft
        bodyText
        createdAt
        mergedAt
        closedAt
        additions
        deletions
        changedFiles
        headRefName
        baseRefName
        author { login avatarUrl }
        labels(first: 6) { nodes { name color } }
        comments { totalCount }
      }
    }
  }
}
"#;

pub(crate) const COMMIT_QUERY: &str = r#"
query($owner: String!, $name: String!, $expression: String!) {
  repository(owner: $owner, name: $name) {
    nameWithOwner
    object(expression: $expression) {
      ... on Commit {
        oid
        abbreviatedOid
        messageHeadline
        messageBody
        committedDate
        additions
        deletions
        changedFilesIfAvailable
        author {
          name
          user { login avatarUrl }
        }
      }
    }
  }
}
"#;

pub(crate) const DISCUSSION_QUERY: &str = r#"
query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    nameWithOwner
    discussion(number: $number) {
      number
      title
      bodyText
      createdAt
      isAnswered
      category { name }
      author { login avatarUrl }
      comments { totalCount }
    }
  }
}
"#;

pub(crate) const RELEASE_QUERY: &str = r#"
query($owner: String!, $name: String!, $tag: String!) {
  repository(owner: $owner, name: $name) {
    nameWithOwner
    release(tagName: $tag) {
      tagName
      name
      isPrerelease
      isDraft
      publishedAt
      description
      author { login avatarUrl }
    }
  }
}
"#;

pub(crate) const REPOSITORY_QUERY: &str = r#"
query($owner: String!, $name: String!) {
  repository(owner: $owner, name: $name) {
    nameWithOwner
    description
    stargazerCount
    isPrivate
    isArchived
    primaryLanguage { name color }
  }
}
"#;

#[derive(Debug, Deserialize)]
struct ActorNode {
    #[serde(default)]
    login: String,
    #[serde(default, rename = "avatarUrl")]
    avatar_url: String,
}

#[derive(Debug, Deserialize)]
struct LabelNodes {
    #[serde(default)]
    nodes: Vec<Option<Label>>,
}

#[derive(Debug, Deserialize)]
struct CountNode {
    #[serde(default, rename = "totalCount")]
    total_count: u32,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SubjectData {
    repository: Option<SubjectRepository>,
}

#[derive(Debug, Deserialize)]
struct SubjectRepository {
    #[serde(default, rename = "nameWithOwner")]
    name_with_owner: String,
    #[serde(rename = "issueOrPullRequest")]
    item: Option<SubjectItem>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "__typename")]
enum SubjectItem {
    Issue {
        number: u64,
        #[serde(default)]
        title: String,
        #[serde(default)]
        state: String,
        #[serde(default, rename = "stateReason")]
        state_reason: Option<String>,
        #[serde(default, rename = "bodyText")]
        body_text: String,
        #[serde(default, rename = "createdAt")]
        created_at: Option<Timestamp>,
        #[serde(default, rename = "closedAt")]
        closed_at: Option<Timestamp>,
        #[serde(default)]
        author: Option<ActorNode>,
        #[serde(default)]
        labels: Option<LabelNodes>,
        #[serde(default)]
        comments: Option<CountNode>,
    },
    PullRequest {
        number: u64,
        #[serde(default)]
        title: String,
        #[serde(default)]
        state: String,
        #[serde(default, rename = "isDraft")]
        is_draft: bool,
        #[serde(default, rename = "bodyText")]
        body_text: String,
        #[serde(default, rename = "createdAt")]
        created_at: Option<Timestamp>,
        #[serde(default, rename = "mergedAt")]
        merged_at: Option<Timestamp>,
        #[serde(default, rename = "closedAt")]
        closed_at: Option<Timestamp>,
        #[serde(default)]
        additions: u32,
        #[serde(default)]
        deletions: u32,
        #[serde(default, rename = "changedFiles")]
        changed_files: u32,
        #[serde(default, rename = "headRefName")]
        head_ref_name: String,
        #[serde(default, rename = "baseRefName")]
        base_ref_name: String,
        #[serde(default)]
        author: Option<ActorNode>,
        #[serde(default)]
        labels: Option<LabelNodes>,
        #[serde(default)]
        comments: Option<CountNode>,
    },
}

fn preview_repo(requested: &perch_core::RepoKey, returned_path: &str) -> Option<String> {
    if returned_path.is_empty() {
        Some(requested.display_name().to_owned())
    } else {
        Some(
            crate::wire::repo_key(requested.host(), returned_path)
                .ok()?
                .display_name()
                .to_owned(),
        )
    }
}

impl SubjectData {
    pub(crate) fn into_preview(self, fallback_repo: &perch_core::RepoKey) -> Option<GitHubPreview> {
        let repo_node = self.repository?;
        let repo = preview_repo(fallback_repo, &repo_node.name_with_owner)?;
        match repo_node.item? {
            SubjectItem::Issue {
                number,
                title,
                state,
                state_reason,
                body_text,
                created_at,
                closed_at,
                author,
                labels,
                comments,
            } => {
                let state = if state.eq_ignore_ascii_case("open") {
                    SubjectState::IssueOpen
                } else if state_reason.as_deref().is_some_and(|r| {
                    r.eq_ignore_ascii_case("not_planned") || r.eq_ignore_ascii_case("duplicate")
                }) {
                    SubjectState::IssueNotPlanned
                } else {
                    SubjectState::IssueClosed
                };
                let (author_login, author_avatar_url) =
                    author.map(|a| (a.login, a.avatar_url)).unwrap_or_default();
                let labels = labels
                    .map(|l| l.nodes.into_iter().flatten().collect())
                    .unwrap_or_default();
                Some(GitHubPreview::Issue {
                    repo,
                    number,
                    title,
                    state,
                    author_login,
                    author_avatar_url,
                    created_at,
                    closed_at,
                    body_excerpt: excerpt(&body_text, EXCERPT_CHARS),
                    labels,
                    comments: comments.map_or(0, |c| c.total_count),
                })
            }
            SubjectItem::PullRequest {
                number,
                title,
                state,
                is_draft,
                body_text,
                created_at,
                merged_at,
                closed_at,
                additions,
                deletions,
                changed_files,
                head_ref_name,
                base_ref_name,
                author,
                labels,
                comments,
            } => {
                let state = if state.eq_ignore_ascii_case("merged") || merged_at.is_some() {
                    SubjectState::PrMerged
                } else if state.eq_ignore_ascii_case("closed") {
                    SubjectState::PrClosed
                } else if is_draft {
                    SubjectState::PrDraft
                } else {
                    SubjectState::PrOpen
                };
                let (author_login, author_avatar_url) =
                    author.map(|a| (a.login, a.avatar_url)).unwrap_or_default();
                let labels = labels
                    .map(|l| l.nodes.into_iter().flatten().collect())
                    .unwrap_or_default();
                Some(GitHubPreview::PullRequest {
                    repo,
                    number,
                    title,
                    state,
                    author_login,
                    author_avatar_url,
                    created_at,
                    merged_at,
                    closed_at,
                    body_excerpt: excerpt(&body_text, EXCERPT_CHARS),
                    labels,
                    additions,
                    deletions,
                    changed_files,
                    comments: comments.map_or(0, |c| c.total_count),
                    head_ref: head_ref_name,
                    base_ref: base_ref_name,
                })
            }
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct CommitData {
    repository: Option<CommitRepository>,
}

#[derive(Debug, Deserialize)]
struct CommitRepository {
    #[serde(default, rename = "nameWithOwner")]
    name_with_owner: String,
    object: Option<CommitObject>,
}

#[derive(Debug, Deserialize)]
struct CommitObject {
    #[serde(default)]
    oid: String,
    #[serde(default, rename = "abbreviatedOid")]
    abbreviated_oid: String,
    #[serde(default, rename = "messageHeadline")]
    message_headline: String,
    #[serde(default, rename = "messageBody")]
    message_body: String,
    #[serde(default, rename = "committedDate")]
    committed_date: Option<Timestamp>,
    #[serde(default)]
    additions: Option<u32>,
    #[serde(default)]
    deletions: Option<u32>,
    #[serde(default, rename = "changedFilesIfAvailable")]
    changed_files: Option<u32>,
    #[serde(default)]
    author: Option<CommitAuthor>,
}

#[derive(Debug, Deserialize)]
struct CommitAuthor {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    user: Option<ActorNode>,
}

impl CommitData {
    pub(crate) fn into_preview(self, fallback_repo: &perch_core::RepoKey) -> Option<GitHubPreview> {
        let repo_node = self.repository?;
        let repo = preview_repo(fallback_repo, &repo_node.name_with_owner)?;
        let obj = repo_node.object?;
        if obj.oid.is_empty() {
            return None;
        }
        let short_sha = if obj.abbreviated_oid.is_empty() {
            obj.oid[..obj.oid.len().min(7)].to_string()
        } else {
            obj.abbreviated_oid
        };
        let (author_name, author_login, author_avatar_url) = match obj.author {
            Some(a) => {
                let (login, avatar) = a.user.map(|u| (u.login, u.avatar_url)).unwrap_or_default();
                (a.name.unwrap_or_default(), login, avatar)
            }
            None => (String::new(), String::new(), String::new()),
        };
        Some(GitHubPreview::Commit {
            repo,
            sha: obj.oid,
            short_sha,
            subject: obj.message_headline,
            body_excerpt: excerpt(&obj.message_body, EXCERPT_CHARS),
            author_login,
            author_name,
            author_avatar_url,
            committed_at: obj.committed_date,
            additions: obj.additions,
            deletions: obj.deletions,
            changed_files: obj.changed_files,
        })
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct DiscussionData {
    repository: Option<DiscussionRepository>,
}

#[derive(Debug, Deserialize)]
struct DiscussionRepository {
    #[serde(default, rename = "nameWithOwner")]
    name_with_owner: String,
    discussion: Option<DiscussionNode>,
}

#[derive(Debug, Deserialize)]
struct DiscussionNode {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default, rename = "bodyText")]
    body_text: String,
    #[serde(default, rename = "createdAt")]
    created_at: Option<Timestamp>,
    #[serde(default, rename = "isAnswered")]
    is_answered: bool,
    #[serde(default)]
    category: Option<CategoryNode>,
    #[serde(default)]
    author: Option<ActorNode>,
    #[serde(default)]
    comments: Option<CountNode>,
}

#[derive(Debug, Deserialize)]
struct CategoryNode {
    #[serde(default)]
    name: String,
}

impl DiscussionData {
    pub(crate) fn into_preview(self, fallback_repo: &perch_core::RepoKey) -> Option<GitHubPreview> {
        let repo_node = self.repository?;
        let repo = preview_repo(fallback_repo, &repo_node.name_with_owner)?;
        let d = repo_node.discussion?;
        let (author_login, author_avatar_url) = d
            .author
            .map(|a| (a.login, a.avatar_url))
            .unwrap_or_default();
        Some(GitHubPreview::Discussion {
            repo,
            number: d.number,
            title: d.title,
            category: d.category.map(|c| c.name).unwrap_or_default(),
            answered: d.is_answered,
            author_login,
            author_avatar_url,
            created_at: d.created_at,
            body_excerpt: excerpt(&d.body_text, EXCERPT_CHARS),
            comments: d.comments.map_or(0, |c| c.total_count),
        })
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct ReleaseData {
    repository: Option<ReleaseRepository>,
}

#[derive(Debug, Deserialize)]
struct ReleaseRepository {
    #[serde(default, rename = "nameWithOwner")]
    name_with_owner: String,
    release: Option<ReleaseNode>,
}

#[derive(Debug, Deserialize)]
struct ReleaseNode {
    #[serde(default, rename = "tagName")]
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "isPrerelease")]
    is_prerelease: bool,
    #[serde(default, rename = "isDraft")]
    is_draft: bool,
    #[serde(default, rename = "publishedAt")]
    published_at: Option<Timestamp>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    author: Option<ActorNode>,
}

impl ReleaseData {
    pub(crate) fn into_preview(self, fallback_repo: &perch_core::RepoKey) -> Option<GitHubPreview> {
        let repo_node = self.repository?;
        let repo = preview_repo(fallback_repo, &repo_node.name_with_owner)?;
        let r = repo_node.release?;
        let (author_login, author_avatar_url) = r
            .author
            .map(|a| (a.login, a.avatar_url))
            .unwrap_or_default();
        let name = r
            .name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| r.tag_name.clone());
        Some(GitHubPreview::Release {
            repo,
            tag: r.tag_name,
            name,
            prerelease: r.is_prerelease,
            draft: r.is_draft,
            author_login,
            author_avatar_url,
            published_at: r.published_at,
            body_excerpt: excerpt(r.description.as_deref().unwrap_or_default(), EXCERPT_CHARS),
        })
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct RepositoryData {
    repository: Option<RepositoryNode>,
}

#[derive(Debug, Deserialize)]
struct RepositoryNode {
    #[serde(default, rename = "nameWithOwner")]
    name_with_owner: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, rename = "stargazerCount")]
    stargazer_count: u32,
    #[serde(default, rename = "isPrivate")]
    is_private: bool,
    #[serde(default, rename = "isArchived")]
    is_archived: bool,
    #[serde(default, rename = "primaryLanguage")]
    primary_language: Option<LanguageNode>,
}

#[derive(Debug, Deserialize)]
struct LanguageNode {
    name: String,
    #[serde(default)]
    color: Option<String>,
}

impl RepositoryData {
    pub(crate) fn into_preview(self, fallback_repo: &perch_core::RepoKey) -> Option<GitHubPreview> {
        let r = self.repository?;
        let repo = preview_repo(fallback_repo, &r.name_with_owner)?;
        Some(GitHubPreview::Repository {
            repo,
            description: excerpt(r.description.as_deref().unwrap_or_default(), EXCERPT_CHARS),
            language: r.primary_language.map(|l| (l.name, l.color)),
            stars: r.stargazer_count,
            is_private: r.is_private,
            is_archived: r.is_archived,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_github_issues_prs_commits_discussions_releases_blobs_and_repos() {
        let none: &[String] = &[];
        assert_eq!(
            parse("https://www.github.com:443/slatedb/slatedb/pull/57", none),
            parse("github.com/slatedb/slatedb/pull/57", none)
        );
        assert_eq!(
            parse("https://github.com/slatedb/slatedb/issues/2245", none),
            Some(GitHubLink::Subject {
                repo: perch_core::RepoKey::github("slatedb/slatedb").unwrap(),
                number: 2245
            })
        );
        assert_eq!(
            parse("https://github.com/slatedb/slatedb/pull/57/files?w=1", none),
            Some(GitHubLink::Subject {
                repo: perch_core::RepoKey::github("slatedb/slatedb").unwrap(),
                number: 57
            })
        );
        assert_eq!(
            parse(
                "https://github.com/slatedb/slatedb/pull/57/commits/a1b2c3d4e5",
                none
            ),
            Some(GitHubLink::Commit {
                repo: perch_core::RepoKey::github("slatedb/slatedb").unwrap(),
                sha: "a1b2c3d4e5".into()
            })
        );
        assert_eq!(
            parse("https://github.com/slatedb/slatedb/commit/ABCDEF1", none),
            Some(GitHubLink::Commit {
                repo: perch_core::RepoKey::github("slatedb/slatedb").unwrap(),
                sha: "abcdef1".into()
            })
        );
        assert_eq!(
            parse(
                "https://github.com/slatedb/slatedb/discussions/99#discussioncomment-1",
                none
            ),
            Some(GitHubLink::Discussion {
                repo: perch_core::RepoKey::github("slatedb/slatedb").unwrap(),
                number: 99
            })
        );
        assert_eq!(
            parse(
                "https://github.com/slatedb/slatedb/releases/tag/v0.13.0",
                none
            ),
            Some(GitHubLink::Release {
                repo: perch_core::RepoKey::github("slatedb/slatedb").unwrap(),
                tag: "v0.13.0".into()
            })
        );
        assert_eq!(
            parse(
                "https://github.com/slatedb/slatedb/blob/main/slatedb/src/mem_table.rs#L260-L270",
                none
            ),
            Some(GitHubLink::Blob {
                repo: perch_core::RepoKey::github("slatedb/slatedb").unwrap(),
                rev: "main".into(),
                path: "slatedb/src/mem_table.rs".into(),
                line: Some(260),
                end_line: Some(270),
            })
        );
        assert_eq!(
            parse("https://github.com/slatedb/slatedb", none),
            Some(GitHubLink::Repository {
                repo: perch_core::RepoKey::github("slatedb/slatedb").unwrap()
            })
        );
        // Reserved routes and non-GitHub hosts are ignored.
        assert_eq!(parse("https://github.com/settings/tokens", none), None);
        assert_eq!(
            parse("https://github.com/slatedb/slatedb/actions", none),
            None
        );
        assert_eq!(parse("https://example.com/a/b/issues/1", none), None);
        // Enterprise hosts match when configured.
        let hosts = vec!["git.corp.example".to_string()];
        assert_eq!(
            parse("https://git.corp.example/team/app/pull/12", &hosts),
            Some(GitHubLink::Subject {
                repo: perch_core::RepoKey::new("git.corp.example", "team/app").unwrap(),
                number: 12
            })
        );
    }

    #[test]
    fn slices_code_lines_around_target_and_clamps_to_file_edges() {
        let text = (1..=20)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (start, fs, fe, lines, total) = slice_lines(&text, Some(10), None, 6);
        assert_eq!((start, fs, fe, total), (8, Some(10), Some(10), 20));
        assert_eq!(
            lines,
            vec!["line 8", "line 9", "line 10", "line 11", "line 12", "line 13"]
        );

        // Near the bottom of the file: pulls start up to show full context.
        let (start, fs, fe, lines, _) = slice_lines(&text, Some(20), None, 6);
        assert_eq!((start, fs, fe), (15, Some(20), Some(20)));
        assert_eq!(lines.len(), 6);
        assert_eq!(lines.last().unwrap(), "line 20");

        // No line number: starts at line 1.
        let (start, fs, fe, lines, _) = slice_lines(&text, None, None, 4);
        assert_eq!((start, fs, fe), (1, None, None));
        assert_eq!(lines, vec!["line 1", "line 2", "line 3", "line 4"]);
    }

    #[test]
    fn excerpt_strips_html_comments_and_truncates_on_word_boundaries() {
        let raw = "<!-- template note -->\nFirst line\n\nSecond   line here.";
        assert_eq!(excerpt(raw, 100), "First line Second line here.");
        assert_eq!(
            excerpt("one two three four five", 14),
            "one two three\u{2026}"
        );
    }

    #[test]
    fn decodes_subject_graphql_as_issue_or_pull_request() {
        let pr_json = r#"{
            "repository": {
                "nameWithOwner": "slatedb/slatedb",
                "issueOrPullRequest": {
                    "__typename": "PullRequest",
                    "number": 2245,
                    "title": "Expose next_sync API",
                    "state": "OPEN",
                    "isDraft": false,
                    "bodyText": "Adds a public next_sync API.",
                    "additions": 42,
                    "deletions": 7,
                    "changedFiles": 3,
                    "headRefName": "feat/next-sync",
                    "baseRefName": "main",
                    "author": { "login": "alice", "avatarUrl": "https://a/1" },
                    "labels": { "nodes": [{ "name": "api", "color": "0e8a16" }] },
                    "comments": { "totalCount": 4 }
                }
            }
        }"#;
        let data: SubjectData = serde_json::from_str(pr_json).unwrap();
        let preview = data
            .into_preview(&perch_core::RepoKey::github("slatedb/slatedb").unwrap())
            .unwrap();
        match preview {
            GitHubPreview::PullRequest {
                number,
                state,
                additions,
                deletions,
                labels,
                ..
            } => {
                assert_eq!(number, 2245);
                assert_eq!(state, SubjectState::PrOpen);
                assert_eq!((additions, deletions), (42, 7));
                assert_eq!(labels.len(), 1);
            }
            other => panic!("expected PullRequest, got {other:?}"),
        }
    }
}
