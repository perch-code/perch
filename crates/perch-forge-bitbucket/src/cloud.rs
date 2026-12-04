//! Bitbucket Cloud REST 2.0 pull requests and discussions.
use super::*;

impl BitbucketForge {
    /// Cloud pull requests abbreviate source commit hashes. Git needs the
    /// unambiguous object ID, including when the source lives on a fork.
    pub(super) async fn cloud_pull(
        &self,
        repo: &RepoKey,
        pr: CloudPr,
        web: String,
    ) -> Result<PullRequest, ForgeError> {
        let mut pull = pr.into_pull_request(repo, web)?;
        let head = &pull.head_sha;
        if head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
            if !(4..40).contains(&head.len()) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ForgeError::Decode(
                    "invalid Bitbucket source commit hash".into(),
                ));
            }
            let matches = |hash: &str| {
                hash.len() == 40
                    && hash.bytes().all(|b| b.is_ascii_hexdigit())
                    && hash[..head.len()].eq_ignore_ascii_case(head)
            };
            let full = if pull.head_repo.as_ref().is_some_and(|r| r != repo) {
                // The target-side PR endpoint includes fork commits. Never send
                // this account's token to a separately routed source repository.
                let url = format!("{}/{}/commits", self.pr_base_url(repo)?, pull.number);
                let mut candidates = self
                    .cloud_values::<CloudCommit>(&url)
                    .await?
                    .into_iter()
                    .filter(|c| matches(&c.hash));
                let first = candidates.next();
                if let Some(first) = first.as_ref() {
                    if candidates.any(|c| !c.hash.eq_ignore_ascii_case(&first.hash)) {
                        return Err(ForgeError::Decode(
                            "ambiguous Bitbucket source commit hash".into(),
                        ));
                    }
                }
                first
            } else {
                let (owner, slug) = self.repo_parts(repo)?;
                let commit: CloudCommit = self
                    .http
                    .get_json(&format!(
                        "{}/repositories/{owner}/{slug}/commit/{head}",
                        self.api_base
                    ))
                    .await?;
                Some(commit).filter(|c| matches(&c.hash))
            };
            pull.head_sha = full
                .ok_or_else(|| {
                    ForgeError::Decode(
                        "Bitbucket commit lookup did not match the source commit".into(),
                    )
                })?
                .hash;
        }
        Ok(pull)
    }

    pub(super) async fn cloud_discussion(
        &self,
        key: &SubjectKey,
    ) -> Result<Discussion, ForgeError> {
        let pr_url = self.subject_url(key)?;
        let comments_url = format!("{pr_url}/comments");
        let mut comments = Vec::new();
        let mut review_comments = Vec::new();
        let mut review_threads = Vec::new();
        let mut comment_refs = std::collections::BTreeMap::new();

        let viewer_account = self.cloud_viewer_account().await;
        let pr: CloudPr = self.http.get_json(&pr_url).await?;
        let viewer_can_update_pr = (pr.state.is_empty() || pr.state.eq_ignore_ascii_case("OPEN"))
            && viewer_account
                .as_ref()
                .is_some_and(|viewer| viewer.matches(pr.author.as_ref()));
        let comments_page = self.cloud_values::<CloudComment>(&comments_url).await?;
        let mut ids = std::collections::HashSet::new();
        if comments_page.iter().any(|c| c.id == 0 || !ids.insert(c.id)) {
            return Err(ForgeError::Decode(
                "invalid or duplicate Bitbucket comment ID".into(),
            ));
        }
        let parents: std::collections::HashMap<_, _> = comments_page
            .iter()
            .filter_map(|c| c.parent.as_ref().map(|p| (c.id, p.id)))
            .collect();
        let anchors: std::collections::HashMap<_, _> = comments_page
            .iter()
            .filter_map(|c| c.inline.clone().map(|a| (c.id, a)))
            .collect();
        for c in comments_page {
            let mut root = c.id;
            let mut seen = std::collections::HashSet::new();
            while let Some(&parent) = parents.get(&root) {
                if !seen.insert(root) || parent == 0 {
                    return Err(ForgeError::Decode(
                        "invalid Bitbucket comment parent".into(),
                    ));
                }
                root = parent;
            }
            let node = format!("bb:comment:{}", c.id);
            let viewer_can_edit = !c.deleted
                && viewer_account
                    .as_ref()
                    .is_some_and(|viewer| viewer.matches(c.user.as_ref()));
            let author = c
                .user
                .and_then(|u| u.username.or(u.nickname))
                .unwrap_or_default();
            let text = c.content.map(|x| x.raw).unwrap_or_default();
            let created_at = parse_ts(c.created_on.as_deref()).unwrap_or_else(Timestamp::now);
            if let Some(inline) = c.inline.or_else(|| anchors.get(&root).cloned()) {
                let is_left = inline.to.is_none() && inline.from.is_some();
                let side = if is_left { Side::Left } else { Side::Right };
                let line = if is_left { inline.from } else { inline.to };
                let kind = if line.is_some() {
                    CommentKind::Line
                } else {
                    CommentKind::FileComment
                };
                comment_refs.insert(
                    node.clone(),
                    CommentRef {
                        subject: key.clone(),
                        discussion: Some(bb_thread(key, root)),
                        comment_id: RemoteId::new(&node),
                        native_id: Some(c.id),
                        kind,
                    },
                );
                if root == c.id {
                    review_threads.push(ReviewThreadState {
                        node_id: format!("bb:comment:{}", c.id),
                        root_comment_id: c.id,
                        resolved: c.resolution.is_some(),
                        outdated: false,
                        can_resolve: true,
                    });
                }
                review_comments.push(ReviewComment {
                    id: c.id,
                    node_id: format!("bb:comment:{}", c.id),
                    in_reply_to_id: (root != c.id).then_some(root),
                    pull_request_review_id: None,
                    path: inline.path,
                    line,
                    original_line: line,
                    start_line: None,
                    original_start_line: None,
                    side,
                    start_side: None,
                    commit_id: String::new(),
                    original_commit_id: String::new(),
                    user: author,
                    user_avatar_url: String::new(),
                    body: text,
                    diff_hunk: String::new(),
                    created_at,
                    updated_at: None,
                    html_url: String::new(),
                    reactions: Default::default(),
                    viewer_can_update: viewer_can_edit,
                    viewer_can_delete: viewer_can_edit,
                });
            } else {
                comment_refs.insert(
                    node.clone(),
                    CommentRef {
                        subject: key.clone(),
                        discussion: Some(bb_thread(key, root)),
                        comment_id: RemoteId::new(&node),
                        native_id: Some(c.id),
                        kind: CommentKind::Conversation,
                    },
                );
                comments.push(IssueComment {
                    id: c.id,
                    node_id: format!("bb:comment:{}", c.id),
                    user: author,
                    user_avatar_url: String::new(),
                    body: text,
                    created_at,
                    updated_at: None,
                    html_url: String::new(),
                    reactions: Default::default(),
                    viewer_can_update: viewer_can_edit,
                    viewer_can_delete: viewer_can_edit,
                });
            }
        }
        Ok(Discussion {
            comment_refs,
            node_id: format!("bb:pr:{}", key.number),
            body: pr.description.unwrap_or_default(),
            opened_at: None,
            reactions: Default::default(),
            viewer_can_update: viewer_can_update_pr,
            comments,
            reviews: Vec::new(),
            review_comments,
            review_threads,
            events: Vec::new(),
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct CloudUser {
    pub(super) uuid: Option<String>,
    pub(super) account_id: Option<String>,
    pub(super) username: Option<String>,
    pub(super) nickname: Option<String>,
    pub(super) display_name: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct CloudViewerAccount {
    pub(super) account_id: Option<String>,
    pub(super) uuid: Option<String>,
}

impl CloudViewerAccount {
    pub(super) fn from_user(user: &CloudUser) -> Self {
        let norm = |value: Option<&str>| {
            value
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        Self {
            account_id: norm(user.account_id.as_deref()),
            uuid: norm(user.uuid.as_deref()),
        }
    }

    fn matches(&self, author: Option<&CloudUser>) -> bool {
        let Some(author) = author else {
            return false;
        };
        fn norm(value: Option<&str>) -> Option<&str> {
            value.map(str::trim).filter(|s| !s.is_empty())
        }
        if let (Some(viewer_id), Some(author_id)) = (
            self.account_id.as_deref(),
            norm(author.account_id.as_deref()),
        ) {
            return viewer_id == author_id;
        }
        if let (Some(viewer_uuid), Some(author_uuid)) =
            (self.uuid.as_deref(), norm(author.uuid.as_deref()))
        {
            return viewer_uuid.eq_ignore_ascii_case(author_uuid);
        }
        false
    }
}

#[derive(Debug, Deserialize)]
struct CloudRepository {
    full_name: String,
}

#[derive(Debug, Deserialize)]
struct CloudBranchRef {
    repository: Option<CloudRepository>,
    branch: CloudBranchName,
    commit: Option<CloudCommit>,
}

#[derive(Debug, Deserialize)]
struct CloudBranchName {
    name: String,
}

#[derive(Debug, Deserialize)]
struct CloudCommit {
    hash: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct CloudPr {
    pub(super) id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    draft: bool,
    author: Option<CloudUser>,
    source: Option<CloudBranchRef>,
    destination: Option<CloudBranchRef>,
    updated_on: Option<String>,
    pub(super) created_on: Option<String>,
    #[serde(default)]
    pub(super) comment_count: u32,
}

impl CloudPr {
    pub(super) fn into_pull_request(
        self,
        repo: &RepoKey,
        html_url: String,
    ) -> Result<PullRequest, ForgeError> {
        let merged = self.state.eq_ignore_ascii_case("MERGED");
        let state = if self.state.eq_ignore_ascii_case("OPEN") {
            "open".into()
        } else {
            "closed".into()
        };
        let head_repo = self
            .source
            .as_ref()
            .and_then(|source| source.repository.as_ref())
            .map(|source| RepoKey::new(repo.host(), &source.full_name))
            .transpose()
            .map_err(|error| ForgeError::Decode(error.to_string()))?;
        Ok(PullRequest {
            number: self.id,
            title: self.title,
            html_url,
            author_login: self
                .author
                .and_then(|u| u.username.or(u.nickname))
                .unwrap_or_default(),
            author_avatar_url: String::new(),
            head_sha: self
                .source
                .as_ref()
                .and_then(|s| s.commit.as_ref().map(|c| c.hash.clone()))
                .unwrap_or_default(),
            head_ref: self.source.map(|s| s.branch.name).unwrap_or_default(),
            base_sha: self
                .destination
                .as_ref()
                .and_then(|d| d.commit.as_ref().map(|c| c.hash.clone()))
                .unwrap_or_default(),
            base_ref: self.destination.map(|d| d.branch.name).unwrap_or_default(),
            draft: self.draft,
            merged,
            state,
            repo: repo.clone(),
            diff_refs: None,
            head_repo,
            additions: 0,
            deletions: 0,
            changed_files: 0,
            review_requested: false,
            checks: None,
            review_decision: None,
            updated_at: parse_ts(self.updated_on.as_deref()),
            merged_at: None,
            merged_by: None,
            closed_at: None,
            requested_reviewers: Vec::new(),
            milestone: None,
            labels: Vec::new(),
            assignees: Vec::new(),
        })
    }

    pub(super) fn into_search_hit(self, repo: &RepoKey, html_url: String) -> SearchHit {
        SearchHit {
            repo: repo.clone(),
            kind: ItemKind::PullRequest,
            number: self.id,
            title: self.title,
            state: if self.state.eq_ignore_ascii_case("OPEN") {
                "open".into()
            } else {
                "closed".into()
            },
            state_reason: None,
            draft: self.draft,
            merged: self.state.eq_ignore_ascii_case("MERGED"),
            author_login: self
                .author
                .and_then(|u| u.username.or(u.nickname))
                .unwrap_or_default(),
            author_avatar_url: String::new(),
            created_at: parse_ts(self.created_on.as_deref()),
            updated_at: parse_ts(self.updated_on.as_deref()).unwrap_or(Timestamp::UNIX_EPOCH),
            html_url,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Page<T> {
    pub(super) values: Vec<T>,
    pub(super) next: Option<String>,
}

pub(super) fn page_url(collection: &str, current: &str, next: &str) -> Result<String, ForgeError> {
    let invalid = || ForgeError::Decode("invalid Bitbucket Cloud pagination URL".into());
    let base = url::Url::parse(collection).map_err(|_| invalid())?;
    let url = url::Url::parse(current)
        .and_then(|p| p.join(next))
        .map_err(|_| invalid())?;
    if next.trim().is_empty()
        || base.origin() != url.origin()
        || base.path() != url.path()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url.into())
}

impl BitbucketForge {
    pub(super) async fn cloud_values<T: serde::de::DeserializeOwned>(
        &self,
        collection: &str,
    ) -> Result<Vec<T>, ForgeError> {
        let mut url = format!("{collection}?pagelen=100");
        let mut all = Vec::new();
        let mut visited = std::collections::HashSet::new();
        let mut version = None;
        loop {
            if visited.len() >= 100 || !visited.insert(url.clone()) {
                return Err(ForgeError::Decode(
                    "Bitbucket Cloud pagination exceeded its limit or repeated a page".into(),
                ));
            }
            let page: Page<T> = self.http.get_json(&url).await?;
            if version.is_some_and(|v| self.credential_version() != v) {
                return Err(ForgeError::InvalidRequest(
                    "Bitbucket credentials changed during pagination".into(),
                ));
            }
            version = Some(self.credential_version());
            all.extend(page.values);
            let Some(next) = page.next else {
                return Ok(all);
            };
            url = page_url(collection, &url, &next)?;
        }
    }
}

#[derive(Debug, Deserialize)]
struct CloudComment {
    id: u64,
    parent: Option<CloudParent>,
    user: Option<CloudUser>,
    content: Option<CloudContent>,
    inline: Option<CloudInline>,
    resolution: Option<serde_json::Value>,
    created_on: Option<String>,
    #[serde(default)]
    deleted: bool,
}

#[derive(Debug, Deserialize)]
struct CloudContent {
    #[serde(default)]
    raw: String,
}

#[derive(Debug, Deserialize)]
struct CloudParent {
    id: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct CloudInline {
    path: String,
    from: Option<u64>,
    to: Option<u64>,
}

impl BitbucketForge {
    pub(super) async fn cloud_browse_page(
        &self,
        repo: &RepoKey,
        query: &BrowseQuery,
        collection: &str,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<BrowsePage, ForgeError> {
        use perch_forge::{BrowseSort, FilterState};
        let mut start =
            url::Url::parse(collection).map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        let states: &[_] = match query.state.unwrap_or(FilterState::All) {
            FilterState::All => &["OPEN", "MERGED", "DECLINED", "SUPERSEDED"],
            FilterState::Open => &["OPEN"],
            FilterState::Merged => &["MERGED"],
            FilterState::ClosedOrMerged => &["MERGED", "DECLINED", "SUPERSEDED"],
            FilterState::Closed => &["DECLINED", "SUPERSEDED"],
        };
        for state in states {
            start.query_pairs_mut().append_pair("state", state);
        }
        let order = match query.sort {
            BrowseSort::CreatedAsc => "created_on",
            BrowseSort::CreatedDesc => "-created_on",
            BrowseSort::UpdatedAsc => "updated_on",
            BrowseSort::UpdatedDesc => "-updated_on",
        };
        start
            .query_pairs_mut()
            .append_pair("sort", order)
            .append_pair("pagelen", &limit.to_string());
        let url = match cursor {
            None => start.to_string(),
            Some(c) => page_url(collection, start.as_str(), c)?,
        };
        let page: Page<CloudPr> = self.http.get_json(&url).await?;
        let next_cursor = page
            .next
            .map(|n| page_url(collection, &url, &n))
            .transpose()?;
        let hits = page
            .values
            .into_iter()
            .map(|pr| {
                let web = self.subject_web(repo, pr.id);
                pr.into_search_hit(repo, web)
            })
            .collect();
        Ok(BrowsePage { hits, next_cursor })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pagination_links_stay_on_the_original_collection() {
        let base =
            "https://api.bitbucket.org/2.0/repositories/acme/widgets/pullrequests/1/comments";
        assert_eq!(
            page_url(base, base, "?page=2").unwrap(),
            format!("{base}?page=2")
        );
        for next in [
            "//other.example/2.0",
            "https://user@api.bitbucket.org/2.0/repositories/acme/widgets/pullrequests/1/comments",
            "/2.0/repositories/other/widgets/pullrequests/1/comments",
            "?page=2#fragment",
            "",
        ] {
            assert!(page_url(base, base, next).is_err(), "{next}");
        }
    }
}
