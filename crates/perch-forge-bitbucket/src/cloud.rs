//! Bitbucket Cloud REST 2.0 pull requests and discussions.
mod operations;
use super::*;

/// The API addresses profiles by account ID. Keep nicknames for display,
/// and refuse ambiguous nickname-to-account lookups within one session.
#[derive(Default)]
pub(super) struct CloudProfiles {
    version: Option<perch_forge::CredentialVersion>,
    users: std::collections::HashMap<String, Option<String>>,
    collaborators:
        std::collections::HashMap<RepoKey, std::collections::BTreeMap<String, MentionableUser>>,
}

pub(super) struct WorkspaceMembers {
    version: perch_forge::CredentialVersion,
    fetched: std::time::Instant,
    users: Vec<CloudUser>,
    next: Option<String>,
    visited: std::collections::HashSet<String>,
}

pub(super) struct CloudAccessibleRepos {
    version: perch_forge::CredentialVersion,
    fetched: std::time::Instant,
    repos: Vec<RepoKey>,
    limited: bool,
}

impl BitbucketForge {
    pub(super) fn remember_cloud_users<'a>(
        &self,
        repo: Option<&RepoKey>,
        users: impl IntoIterator<Item = &'a CloudUser>,
    ) {
        let mut profiles = self
            .cloud_profiles
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.credential_version() != profiles.version {
            profiles.users.clear();
            profiles.collaborators.clear();
            profiles.version = self.credential_version();
        }
        for user in users {
            let Some(id) = user.account.id() else {
                continue;
            };
            let login = user.login().to_lowercase();
            if login.is_empty() {
                continue;
            }
            if let Some(repo) = repo {
                let collaborators = profiles.collaborators.entry(repo.clone()).or_default();
                if collaborators.len() < 100 || collaborators.contains_key(id) {
                    collaborators.insert(id.to_owned(), user.mentionable());
                }
            }
            profiles
                .users
                .entry(login)
                .and_modify(|existing| {
                    if existing.as_deref() != Some(id) {
                        *existing = None;
                    }
                })
                .or_insert_with(|| Some(id.to_owned()));
        }
    }
    /// Cloud pull requests abbreviate source commit hashes. Git needs the
    /// unambiguous object ID, including when the source lives on a fork.
    pub(super) async fn cloud_pull(
        &self,
        repo: &RepoKey,
        pr: CloudPr,
        web: String,
    ) -> Result<PullRequest, ForgeError> {
        self.remember_cloud_users(
            Some(repo),
            pr.author
                .iter()
                .chain(&pr.reviewers)
                .chain(pr.participants.iter().map(|p| &p.user)),
        );
        let mut pull = pr.into_pull_request(repo, web)?;
        let head = &pull.head_sha;
        // A PR whose source fork was deleted has a null source commit on Cloud.
        if !head.is_empty() && ChangeRefSpec::sha_only(head.as_str()).is_err() {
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
            let mut full = None;
            if pull.head_repo.as_ref() != Some(repo) {
                // The target-side PR endpoint includes fork commits. Never send
                // this account's token to a separately routed source repository.
                let url = format!("{}/{}/commits", self.pr_base_url(repo)?, pull.number);
                let commits = match self.cloud_values::<CloudCommit>(&url).await {
                    Ok(commits) => commits,
                    Err(ForgeError::NotFound(_)) => Vec::new(),
                    Err(e) => return Err(e),
                };
                let mut candidates = commits.into_iter().filter(|c| matches(&c.hash));
                let first = candidates.next();
                if let Some(first) = first.as_ref() {
                    if candidates.any(|c| !c.hash.eq_ignore_ascii_case(&first.hash)) {
                        return Err(ForgeError::Decode(
                            "ambiguous Bitbucket source commit hash".into(),
                        ));
                    }
                }
                full = first;
            }
            if full.is_none() {
                // Merged PRs (and identical tips) can have no exclusive commits.
                // Resolve only against the target repo and verify the abbreviation.
                let (owner, slug) = self.repo_parts(repo)?;
                match self
                    .http
                    .get_json::<CloudCommit>(&format!(
                        "{}/repositories/{owner}/{slug}/commit/{head}",
                        self.api_base
                    ))
                    .await
                {
                    Ok(commit) => {
                        full = Some(commit).filter(|c| matches(&c.hash));
                    }
                    Err(perch_forge::HttpError::NotFound(_))
                        if pull.head_repo.is_none() || !pull.is_open() =>
                    {
                        // A PR whose source fork was deleted (or a closed PR whose
                        // branch was pruned) can retain an abbreviated hash that no
                        // longer resolves. Degrade like a null source commit so the
                        // conversation and archive remain readable.
                        pull.head_sha.clear();
                        return Ok(pull);
                    }
                    Err(e) => return Err(e.into()),
                }
            }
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

        let viewer_account = self.cloud_viewer_account().await;
        let pr: CloudPr = self.http.get_json(&pr_url).await?;
        let viewer_can_update_pr = (pr.state.is_empty() || pr.state.eq_ignore_ascii_case("OPEN"))
            && viewer_account.as_ref().is_some_and(|viewer| {
                pr.author
                    .as_ref()
                    .is_some_and(|u| viewer.matches(&u.account))
            });
        let comments_page = self.cloud_values::<CloudComment>(&comments_url).await?;
        self.remember_cloud_users(
            Some(&key.repo),
            comments_page.iter().filter_map(|c| c.user.as_ref()),
        );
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
                && viewer_account.as_ref().is_some_and(|viewer| {
                    c.user.as_ref().is_some_and(|u| viewer.matches(&u.account))
                });
            let avatar = c.user.as_ref().and_then(|u| u.avatar()).unwrap_or_default();
            let author = c
                .user
                .and_then(|u| u.username.or(u.nickname))
                .unwrap_or_default();
            let updated_at = parse_ts(c.updated_on.as_deref());
            let html_url = c.links.html.map(|link| link.href).unwrap_or_else(|| {
                format!(
                    "{}#comment-{}",
                    self.subject_web(&key.repo, key.number),
                    c.id
                )
            });
            let text = c.content.map(|x| x.raw).unwrap_or_default();
            let created_at = parse_ts(c.created_on.as_deref()).unwrap_or_else(Timestamp::now);
            if let Some(inline) = c.inline.or_else(|| anchors.get(&root).cloned()) {
                let is_left = inline.to.is_none() && inline.from.is_some();
                let side = if is_left { Side::Left } else { Side::Right };
                let line = if is_left { inline.from } else { inline.to };
                let start_side = if inline.start_to.is_some() {
                    Some(Side::Right)
                } else {
                    inline.start_from.map(|_| Side::Left)
                };
                let start_line = inline.start_to.or(inline.start_from);
                if root == c.id {
                    review_threads.push(ReviewThreadState {
                        remote_id: Some(RemoteId::new(&node)),
                        handle: Some(perch_core::RemoteHandle::new(&node)),
                        root_comment_id: c.id,
                        note_ids: Vec::new(),
                        resolved: c.resolution.is_some(),
                        outdated: false,
                        can_resolve: true,
                    });
                }
                review_comments.push(ReviewComment {
                    id: c.id,
                    remote_id: Some(RemoteId::new(&node)),
                    handle: Some(perch_core::RemoteHandle::new(&node)),
                    reply_handle: None,
                    in_reply_to_id: (root != c.id).then_some(root),
                    pull_request_review_id: None,
                    path: inline.path,
                    line,
                    original_line: line,
                    start_line,
                    original_start_line: start_line,
                    side,
                    start_side,
                    commit_id: String::new(),
                    original_commit_id: String::new(),
                    user: author,
                    user_avatar_url: avatar,
                    body: text,
                    diff_hunk: String::new(),
                    created_at,
                    updated_at,
                    html_url,
                    reactions: Default::default(),
                    viewer_can_update: viewer_can_edit,
                    viewer_can_delete: viewer_can_edit,
                });
            } else {
                comments.push(IssueComment {
                    id: c.id,
                    remote_id: Some(RemoteId::new(&node)),
                    handle: Some(perch_core::RemoteHandle::new(&node)),
                    user: author,
                    user_avatar_url: avatar,
                    body: text,
                    created_at,
                    updated_at,
                    html_url,
                    reactions: Default::default(),
                    viewer_can_update: viewer_can_edit,
                    viewer_can_delete: viewer_can_edit,
                });
            }
        }
        let body_id = format!("bb:pr:{}", key.number);
        Ok(Discussion {
            remote_id: Some(RemoteId::new(&body_id)),
            handle: Some(perch_core::RemoteHandle::new(&body_id)),
            body: pr.description.unwrap_or_default(),
            opened_at: parse_ts(pr.created_on.as_deref()),
            reactions: Default::default(),
            viewer_can_update: viewer_can_update_pr,
            comments,
            reviews: Vec::new(),
            review_comments,
            review_threads,
            events: self.cloud_timeline(key).await?,
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct CloudUser {
    #[serde(flatten)]
    pub(super) account: BitbucketAccount,
    pub(super) username: Option<String>,
    pub(super) nickname: Option<String>,
    pub(super) display_name: Option<String>,
    #[serde(default)]
    links: UserLinks,
    location: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct UserLinks {
    avatar: Option<CloudLink>,
}
#[derive(Debug, Clone, Deserialize)]
struct CloudLink {
    href: String,
}

impl CloudUser {
    fn mentionable(&self) -> MentionableUser {
        MentionableUser {
            mention_username: None,
            login: self.login(),
            avatar_url: self.avatar().unwrap_or_default(),
            name: self.display_name.clone(),
            bitbucket_account: Some(self.account.clone()),
        }
    }
    pub(super) fn avatar(&self) -> Option<String> {
        self.links.avatar.as_ref().map(|l| l.href.clone())
    }
    fn login(&self) -> String {
        self.username
            .as_ref()
            .or(self.nickname.as_ref())
            .or(self.display_name.as_ref())
            .cloned()
            .unwrap_or_default()
    }
}

#[derive(Debug, Deserialize)]
struct CloudRepository {
    full_name: String,
    name: Option<String>,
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
    #[serde(default)]
    reviewers: Vec<CloudUser>,
    #[serde(default)]
    participants: Vec<CloudParticipant>,
    source: Option<CloudBranchRef>,
    destination: Option<CloudBranchRef>,
    pub(super) updated_on: Option<String>,
    pub(super) created_on: Option<String>,
    #[serde(default)]
    pub(super) comment_count: u32,
}

#[derive(Debug, Deserialize)]
struct CloudParticipant {
    user: CloudUser,
    state: Option<String>,
    #[serde(default)]
    approved: bool,
    participated_on: Option<Timestamp>,
}

impl CloudPr {
    fn review_decision(&self) -> Option<perch_core::ReviewDecision> {
        use perch_core::ReviewDecision::*;
        if self
            .participants
            .iter()
            .any(|p| p.state.as_deref() == Some("changes_requested"))
        {
            Some(ChangesRequested)
        } else if self
            .participants
            .iter()
            .any(|p| p.approved || p.state.as_deref() == Some("approved"))
        {
            Some(Approved)
        } else if !self.reviewers.is_empty() {
            Some(ReviewRequested)
        } else {
            None
        }
    }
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
        let review_decision = self.review_decision();
        let author_avatar_url = self
            .author
            .as_ref()
            .and_then(|u| u.avatar())
            .unwrap_or_default();
        Ok(PullRequest {
            number: self.id,
            title: self.title,
            html_url,
            author_account: self.author.as_ref().map(|u| Box::new(u.account.clone())),
            author_login: self
                .author
                .and_then(|u| u.username.or(u.nickname))
                .unwrap_or_default(),
            author_avatar_url,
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
            review_requested: !self.reviewers.is_empty(),
            checks: None,
            review_decision,
            updated_at: parse_ts(self.updated_on.as_deref()),
            merged_at: None,
            merged_by: None,
            closed_at: None,
            requested_reviewers: self
                .reviewers
                .into_iter()
                .map(|u| perch_core::Reviewer {
                    login: u.login(),
                    avatar_url: u.avatar().unwrap_or_default(),
                    bitbucket_account: Some(u.account),
                })
                .collect(),
            milestone: None,
            labels: Vec::new(),
            assignees: Vec::new(),
        })
    }

    pub(super) fn into_search_hit(self, repo: &RepoKey, html_url: String) -> SearchHit {
        let author_avatar_url = self
            .author
            .as_ref()
            .and_then(|u| u.avatar())
            .unwrap_or_default();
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
            author_avatar_url,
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

/// Cloud canonicalizes the workspace and repository slugs in absolute links.
pub(super) fn same_resource_path(expected: &str, actual: &str) -> bool {
    if expected == actual {
        return true;
    }
    let split = |path: &str| path.split('/').map(str::to_owned).collect::<Vec<_>>();
    let (expected, actual) = (split(expected), split(actual));
    if expected.len() != actual.len() {
        return false;
    }
    let repo_index = expected.iter().rposition(|part| part == "repositories");
    let workspace_index = expected.iter().rposition(|part| part == "workspaces");
    if repo_index.is_none() && workspace_index.is_none() {
        return false;
    }
    expected.iter().zip(&actual).enumerate().all(|(i, (a, b))| {
        let case_insensitive = repo_index.is_some_and(|idx| (idx + 1..=idx + 2).contains(&i))
            || workspace_index.is_some_and(|idx| i == idx + 1);
        if case_insensitive {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    })
}

pub(super) fn page_url(collection: &str, current: &str, next: &str) -> Result<String, ForgeError> {
    let invalid = || ForgeError::Decode("invalid Bitbucket Cloud pagination URL".into());
    let base = url::Url::parse(collection).map_err(|_| invalid())?;
    let url = url::Url::parse(current)
        .and_then(|p| p.join(next))
        .map_err(|_| invalid())?;
    if next.trim().is_empty()
        || base.origin() != url.origin()
        || !same_resource_path(base.path(), url.path())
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
        self.cloud_values_up_to(collection, usize::MAX).await
    }

    pub(super) async fn cloud_values_up_to<T: serde::de::DeserializeOwned>(
        &self,
        collection: &str,
        limit: usize,
    ) -> Result<Vec<T>, ForgeError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut url =
            url::Url::parse(collection).map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        let page_size = if url.path().ends_with("/activity") {
            50
        } else {
            100
        };
        url.query_pairs_mut()
            .append_pair("pagelen", &limit.min(page_size).to_string());
        let mut url = url.to_string();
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
            all.extend(page.values.into_iter().take(limit - all.len()));
            if all.len() == limit {
                return Ok(all);
            }
            let Some(next) = page.next else {
                return Ok(all);
            };
            url = page_url(collection, &url, &next)?;
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct CommentLinks {
    html: Option<CloudLink>,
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
    updated_on: Option<String>,
    #[serde(default)]
    links: CommentLinks,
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
    start_from: Option<u64>,
    start_to: Option<u64>,
}

fn state_predicate(states: &[&str]) -> String {
    let states = states
        .iter()
        .map(|state| format!("state = {}", serde_json::json!(state)))
        .collect::<Vec<_>>();
    format!("({})", states.join(" OR "))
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
        let mut predicates = Vec::new();
        if let Some(text) = query
            .text
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            let quoted = serde_json::Value::String(text.to_owned());
            predicates.push(format!("(title ~ {quoted} OR description ~ {quoted})"));
        }
        if query.involvement != perch_forge::Involvement::Any {
            let field = match query.involvement {
                perch_forge::Involvement::AuthoredByMe => "author",
                perch_forge::Involvement::ReviewRequestedFromMe => "reviewers",
                _ => return Err(ForgeError::Unsupported("Bitbucket involvement filter")),
            };
            let account = self.cloud_viewer_account().await.ok_or_else(|| {
                ForgeError::Forbidden("Bitbucket viewer identity unavailable".into())
            })?;
            let (id, field_type) = if let Some(id) = account.account_id {
                (id, "account_id")
            } else if let Some(id) = account.uuid {
                (id, "uuid")
            } else {
                return Err(ForgeError::Decode(
                    "Bitbucket viewer has no stable ID".into(),
                ));
            };
            predicates.push(format!(
                "{field}.{field_type} = {}",
                serde_json::Value::String(id)
            ));
        }
        if predicates.is_empty() {
            for state in states {
                start.query_pairs_mut().append_pair("state", state);
            }
        } else {
            predicates.push(state_predicate(states));
            start
                .query_pairs_mut()
                .append_pair("q", &predicates.join(" AND "));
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
            .append_pair("pagelen", &limit.min(50).to_string());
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
        Ok(BrowsePage {
            hits,
            next_cursor,
            discovery_limited: false,
        })
    }

    pub(super) async fn cloud_history_page(
        &self,
        repo: &RepoKey,
        since: Option<Timestamp>,
        cursor: Option<&str>,
    ) -> Result<perch_core::HistoryPage, ForgeError> {
        let collection = self.pr_base_url(repo)?;
        let mut start =
            url::Url::parse(&collection).map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        let states = &["OPEN", "MERGED", "DECLINED", "SUPERSEDED"];
        if let Some(since) = since {
            let query = format!("updated_on >= {since} AND {}", state_predicate(states));
            start.query_pairs_mut().append_pair("q", &query);
        } else {
            for state in states {
                start.query_pairs_mut().append_pair("state", state);
            }
        }
        start
            .query_pairs_mut()
            .append_pair("sort", "created_on")
            .append_pair("pagelen", "50");
        let url = match cursor {
            None => start.to_string(),
            Some(c) => page_url(&collection, start.as_str(), c)?,
        };
        let page: Page<CloudPr> = self.http.get_json(&url).await?;
        let next_path = page
            .next
            .map(|n| page_url(&collection, &url, &n))
            .transpose()?;
        Ok(perch_core::HistoryPage {
            subjects: page
                .values
                .into_iter()
                .map(|pr| perch_core::HistorySubject {
                    kind: ItemKind::PullRequest,
                    number: pr.id,
                })
                .collect(),
            next_path,
        })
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
        assert!(same_resource_path(
            "/2.0/workspaces/acme/members",
            "/2.0/workspaces/Acme/members"
        ));
        assert!(same_resource_path(
            "/2.0/user/workspaces/acme/permissions/repositories",
            "/2.0/user/workspaces/ACME/permissions/repositories"
        ));
        assert!(!same_resource_path(
            "/2.0/workspaces/acme/members",
            "/2.0/workspaces/other/members"
        ));
    }
}
