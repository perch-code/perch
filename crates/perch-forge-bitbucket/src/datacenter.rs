//! Bitbucket Data Center REST 1.0 pull requests and authentication.
use super::*;

pub(super) fn dc_path_segment(raw: &str) -> Result<String, ForgeError> {
    if raw.is_empty() || matches!(raw, "." | "..") || raw.chars().any(char::is_control) {
        return Err(ForgeError::InvalidRequest(
            "invalid Bitbucket URL segment".into(),
        ));
    }
    Ok(perch_forge::encode_url_path(raw).replace('/', "%2F"))
}

#[derive(Debug, Deserialize)]
pub(super) struct DcUser {
    pub(super) slug: Option<String>,
    pub(super) name: Option<String>,
    #[serde(rename = "displayName")]
    pub(super) display_name: Option<String>,
    #[serde(rename = "avatarUrl")]
    avatar_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DcProject {
    key: String,
}

#[derive(Debug, Deserialize)]
struct DcRepository {
    slug: String,
    project: DcProject,
}

#[derive(Debug, Deserialize)]
struct DcRef {
    repository: Option<DcRepository>,
    #[serde(rename = "displayId", default)]
    display_id: String,
    #[serde(rename = "latestCommit", default)]
    latest_commit: String,
}

#[derive(Debug, Deserialize)]
struct DcAuthor {
    user: DcUser,
    #[serde(default)]
    status: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct DcPr {
    pub(super) id: u64,
    #[serde(rename = "createdDate")]
    pub(super) created_date: Option<i64>,
    #[serde(rename = "updatedDate")]
    updated_date: Option<i64>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    draft: bool,
    author: Option<DcAuthor>,
    #[serde(default)]
    reviewers: Vec<DcAuthor>,
    #[serde(default)]
    participants: Vec<DcAuthor>,
    #[serde(rename = "closedDate")]
    closed_date: Option<i64>,
    #[serde(rename = "fromRef")]
    from_ref: Option<DcRef>,
    #[serde(rename = "toRef")]
    to_ref: Option<DcRef>,
}

impl DcPr {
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
            .from_ref
            .as_ref()
            .and_then(|r| r.repository.as_ref())
            .map(|source| {
                RepoKey::new(
                    repo.host(),
                    &format!("{}/{}", source.project.key, source.slug),
                )
            })
            .transpose()
            .map_err(|e| ForgeError::Decode(e.to_string()))?;
        let review_decision = self.review_decision();
        let reviewers: Vec<_> = self
            .reviewers
            .iter()
            .filter_map(|r| {
                Some(perch_core::Reviewer {
                    bitbucket_account: None,
                    login: r.user.login()?.into(),
                    avatar_url: r.user.avatar(&html_url),
                })
            })
            .collect();
        let closed_at = self
            .closed_date
            .and_then(|n| Timestamp::from_millisecond(n).ok());
        let author_avatar_url = self
            .author
            .as_ref()
            .map(|a| a.user.avatar(&html_url))
            .unwrap_or_default();
        Ok(PullRequest {
            number: self.id,
            title: self.title,
            html_url,
            author_account: None,
            author_login: self
                .author
                .and_then(|a| a.user.slug.or(a.user.name))
                .unwrap_or_default(),
            author_avatar_url,
            head_sha: self
                .from_ref
                .as_ref()
                .map(|r| r.latest_commit.clone())
                .unwrap_or_default(),
            head_ref: self.from_ref.map(|r| r.display_id).unwrap_or_default(),
            base_sha: self
                .to_ref
                .as_ref()
                .map(|r| r.latest_commit.clone())
                .unwrap_or_default(),
            base_ref: self.to_ref.map(|r| r.display_id).unwrap_or_default(),
            draft: self.draft,
            merged,
            state,
            repo: repo.clone(),
            diff_refs: None,
            head_repo,
            additions: 0,
            deletions: 0,
            changed_files: 0,
            review_requested: !reviewers.is_empty(),
            checks: None,
            review_decision,
            updated_at: self
                .updated_date
                .and_then(|n| Timestamp::from_millisecond(n).ok()),
            merged_at: merged.then_some(closed_at).flatten(),
            merged_by: None,
            closed_at,
            requested_reviewers: reviewers,
            milestone: None,
            labels: Vec::new(),
            assignees: Vec::new(),
        })
    }

    pub(super) fn into_search_hit(self, repo: &RepoKey, html_url: String) -> SearchHit {
        let author_avatar_url = self
            .author
            .as_ref()
            .map(|a| a.user.avatar(&html_url))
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
                .and_then(|a| a.user.slug.or(a.user.name))
                .unwrap_or_default(),
            author_avatar_url,
            created_at: self
                .created_date
                .and_then(|n| Timestamp::from_millisecond(n).ok()),
            updated_at: self
                .updated_date
                .and_then(|n| Timestamp::from_millisecond(n).ok())
                .unwrap_or(Timestamp::UNIX_EPOCH),
            html_url,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Page<T> {
    pub(super) values: Vec<T>,
    is_last_page: bool,
    next_page_start: Option<u64>,
}

impl<T> Page<T> {
    pub(super) fn next(&self, start: u64) -> Result<Option<u64>, ForgeError> {
        if self.is_last_page {
            return Ok(None);
        }
        self.next_page_start
            .filter(|n| *n > start)
            .map(Some)
            .ok_or_else(|| {
                ForgeError::Decode(
                    "Bitbucket Data Center returned an invalid next page offset".into(),
                )
            })
    }
}

pub(super) fn installation_base(api: &str) -> &str {
    api.strip_suffix("/rest/api/1.0")
        .or_else(|| api.strip_suffix("/rest/api/latest"))
        .unwrap_or(api)
}

impl BitbucketForge {
    async fn dc_username(&self) -> Result<String, ForgeError> {
        let url = format!(
            "{}/plugins/servlet/applinks/whoami",
            installation_base(&self.api_base)
        );
        let answer = self.http.send(Method::GET, &url, None, &[]).await?;
        let header_login = |headers: &http::HeaderMap| -> Result<Option<String>, ForgeError> {
            headers
                .get("X-AUSERNAME")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(|v| {
                    percent_encoding::percent_decode_str(v)
                        .decode_utf8()
                        .map(|s| s.into_owned())
                        .map_err(|_| {
                            ForgeError::Decode("invalid Bitbucket username encoding".into())
                        })
                })
                .transpose()
        };
        let body = std::str::from_utf8(&answer.body).unwrap_or("").trim();
        let login = if let Some(login) = header_login(&answer.headers)? {
            login
        } else if !body.is_empty() {
            body.to_owned()
        } else {
            // AppLinks may give a PAT an empty 200. The REST API identifies
            // that same caller in its percent-encoded response header.
            let url = format!("{}/application-properties", self.api_base);
            let properties = self.http.send(Method::GET, &url, None, &[]).await?;
            header_login(&properties.headers)?.unwrap_or_default()
        };
        if login.is_empty()
            || login
                .bytes()
                .any(|b| b.is_ascii_control() || matches!(b, b'<' | b'>' | b'{' | b'}' | b'"'))
            || login.eq_ignore_ascii_case("anonymous")
        {
            return Err(ForgeError::Decode(
                "Bitbucket whoami did not return an authenticated username".into(),
            ));
        }
        Ok(login)
    }

    pub(super) async fn dc_viewer(&self) -> Result<ViewerIdentity, ForgeError> {
        let login = self.dc_username().await?;
        let profile = self.dc_profile(&login).await?;
        Ok(ViewerIdentity {
            bitbucket_account: None,
            login: profile
                .as_ref()
                .map(|p| p.login.clone())
                .unwrap_or_else(|| login.to_owned()),
            name: profile.as_ref().and_then(|p| p.name().map(str::to_owned)),
            avatar_url: profile.map(|p| p.avatar_url),
        })
    }
    pub(super) async fn dc_values<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
    ) -> Result<Vec<T>, ForgeError> {
        self.dc_values_up_to(url, usize::MAX).await
    }

    pub(super) async fn dc_values_up_to<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        max_items: usize,
    ) -> Result<Vec<T>, ForgeError> {
        if max_items == 0 {
            return Ok(Vec::new());
        }
        let mut values = Vec::new();
        let mut start = 0;
        let mut version = None;
        let joiner = if url.contains('?') { "&" } else { "?" };
        for _ in 0..100 {
            let page_limit = (max_items - values.len()).min(100);
            let page: Page<T> = self
                .http
                .get_json(&format!("{url}{joiner}limit={page_limit}&start={start}"))
                .await?;
            if version.is_some_and(|v| self.credential_version() != v) {
                return Err(ForgeError::InvalidRequest(
                    "Bitbucket credentials changed during pagination".into(),
                ));
            }
            version = Some(self.credential_version());
            let next = page.next(start)?;
            values.extend(page.values.into_iter().take(max_items - values.len()));
            if values.len() >= max_items {
                return Ok(values);
            }
            let Some(offset) = next else {
                return Ok(values);
            };
            start = offset;
        }
        Err(ForgeError::Decode(
            "Bitbucket Data Center pagination exceeded its limit".into(),
        ))
    }
}

impl BitbucketForge {
    pub(super) async fn dc_browse_page(
        &self,
        repo: &RepoKey,
        query: &BrowseQuery,
        collection: &str,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<BrowsePage, ForgeError> {
        self.dc_list_page(Some(repo), query, collection, limit, cursor)
            .await
    }

    pub(super) async fn dc_dashboard_page(
        &self,
        query: &BrowseQuery,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<BrowsePage, ForgeError> {
        self.dc_list_page(
            None,
            query,
            &format!("{}/dashboard/pull-requests", self.api_base),
            limit,
            cursor,
        )
        .await
    }

    async fn dc_list_page(
        &self,
        repo: Option<&RepoKey>,
        query: &BrowseQuery,
        collection: &str,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<BrowsePage, ForgeError> {
        use perch_forge::{FilterState, Involvement};
        let states: &[_] = match query.state.unwrap_or(FilterState::All) {
            FilterState::All if repo.is_none() => &["OPEN", "MERGED", "DECLINED"],
            FilterState::All => &["ALL"],
            FilterState::Open => &["OPEN"],
            FilterState::Merged => &["MERGED"],
            FilterState::Closed => &["DECLINED"],
            FilterState::ClosedOrMerged => &["DECLINED", "MERGED"],
        };
        let role = match query.involvement {
            Involvement::Any => None,
            Involvement::AuthoredByMe => Some("AUTHOR"),
            Involvement::ReviewRequestedFromMe => Some("REVIEWER"),
            _ => {
                return Err(ForgeError::Unsupported(
                    "Bitbucket Data Center involvement filter",
                ))
            }
        };
        let viewer = if repo.is_some() && role.is_some() {
            Some(self.dc_username().await?)
        } else {
            None
        };
        let text = query
            .text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut urls = Vec::new();
        for state in states {
            let mut url = url::Url::parse(collection)
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            url.query_pairs_mut().append_pair("state", state);
            if let Some(role) = role {
                if let Some(viewer) = viewer.as_ref() {
                    url.query_pairs_mut()
                        .append_pair("username.1", viewer)
                        .append_pair("role.1", role);
                } else {
                    url.query_pairs_mut().append_pair("role", role);
                }
            }
            if let Some(text) = text {
                url.query_pairs_mut().append_pair("filterText", text);
            }
            urls.push(url);
        }
        match query.sort {
            perch_forge::BrowseSort::UpdatedAsc | perch_forge::BrowseSort::UpdatedDesc => {
                // NEWEST and OLDEST are ordered by updatedDate on both PR collections.
                let order = if query.sort == perch_forge::BrowseSort::UpdatedAsc {
                    "OLDEST"
                } else {
                    "NEWEST"
                };
                return perch_forge::merge_browse_pages(
                    query,
                    cursor,
                    &(collection, states, self.credential_version()),
                    urls.len(),
                    |i, start| {
                        let mut url = urls[i].clone();
                        async move {
                            let start =
                                start
                                    .as_deref()
                                    .unwrap_or("0")
                                    .parse::<u64>()
                                    .map_err(|_| {
                                        ForgeError::InvalidRequest(
                                            "invalid Data Center page offset".into(),
                                        )
                                    })?;
                            url.query_pairs_mut()
                                .append_pair("order", order)
                                .append_pair("limit", &limit.to_string())
                                .append_pair("start", &start.to_string());
                            let page: Page<DcPr> = self.http.get_json(url.as_str()).await?;
                            let next_cursor = page.next(start)?.map(|n| n.to_string());
                            let mut hits = self.dc_hits(page.values, repo, text)?;
                            hits.sort_by(|a, b| query.sort.compare(a, b));
                            Ok(BrowsePage {
                                hits,
                                next_cursor,
                                discovery_limited: false,
                            })
                        }
                    },
                )
                .await;
            }
            // Data Center cannot order by creation date. Sort candidates after
            // applying repository, role, text and state filters on the server.
            _ => {}
        }
        let skip = cursor
            .unwrap_or("0")
            .parse::<usize>()
            .map_err(|_| ForgeError::InvalidRequest("invalid Bitbucket browse cursor".into()))?;
        let order = if query.sort == perch_forge::BrowseSort::CreatedAsc {
            "OLDEST"
        } else {
            "NEWEST"
        };
        let mut hits = Vec::new();
        for mut url in urls {
            url.query_pairs_mut().append_pair("order", order);
            const MAX_CREATED_CANDIDATES: usize = 200;
            let rows = self
                .dc_values_up_to::<DcPr>(url.as_str(), MAX_CREATED_CANDIDATES + 1)
                .await?;
            if rows.len() > MAX_CREATED_CANDIDATES {
                return Err(ForgeError::InvalidRequest(
                    "More than 200 pull requests match this Data Center search. Narrow the filters or sort by last activity.".into(),
                ));
            }
            hits.extend(self.dc_hits(rows, repo, text)?);
        }
        hits.sort_by(|a, b| query.sort.compare(a, b));
        let end = skip.saturating_add(limit as usize);
        let next_cursor = (end < hits.len()).then(|| end.to_string());
        Ok(BrowsePage {
            discovery_limited: false,
            hits: hits.into_iter().skip(skip).take(limit as usize).collect(),
            next_cursor,
        })
    }
    fn dc_hits(
        &self,
        rows: Vec<DcPr>,
        repo: Option<&RepoKey>,
        text: Option<&str>,
    ) -> Result<Vec<SearchHit>, ForgeError> {
        // The dashboard accepts the parameter but 9.4 doesn't apply it.
        // Restrict matches to the involved results returned by its role query.
        let needle = text.filter(|_| repo.is_none()).map(str::to_lowercase);
        let mut hits = Vec::new();
        for pr in rows {
            if needle.as_ref().is_some_and(|t| {
                !pr.title.to_lowercase().contains(t)
                    && !pr
                        .description
                        .as_deref()
                        .unwrap_or_default()
                        .to_lowercase()
                        .contains(t)
            }) {
                continue;
            }
            let destination = match repo {
                Some(repo) => repo.clone(),
                None => pr
                    .to_ref
                    .as_ref()
                    .and_then(|r| r.repository.as_ref())
                    .ok_or_else(|| {
                        ForgeError::Decode("dashboard pull request missing repository".into())
                    })?
                    .key(&self.host)?,
            };
            let web = self.subject_web(&destination, pr.id);
            hits.push(pr.into_search_hit(&destination, web));
        }
        Ok(hits)
    }
}

impl DcUser {
    fn login(&self) -> Option<&str> {
        self.slug
            .as_deref()
            .or(self.name.as_deref())
            .filter(|s| !s.is_empty())
    }

    fn avatar(&self, web: &str) -> String {
        if let Some(url) = &self.avatar_url {
            if let Ok(resolved) = url::Url::parse(web).and_then(|base| base.join(url)) {
                return resolved.to_string();
            }
        }
        let base = web
            .split_once("/projects/")
            .or_else(|| web.split_once("/users/"))
            .map(|(base, _)| base)
            .unwrap_or(web);
        self.login()
            .and_then(|login| dc_path_segment(login).ok())
            .map(|segment| format!("{base}/users/{segment}/avatar.png"))
            .unwrap_or_default()
    }
}

impl DcRepository {
    fn key(&self, host: &str) -> Result<RepoKey, ForgeError> {
        RepoKey::new(host, &format!("{}/{}", self.project.key, self.slug))
            .map_err(|e| ForgeError::Decode(e.to_string()))
    }
}

impl DcPr {
    fn review_decision(&self) -> Option<perch_core::ReviewDecision> {
        use perch_core::ReviewDecision;
        if self.reviewers.iter().any(|r| r.status == "NEEDS_WORK") {
            Some(ReviewDecision::ChangesRequested)
        } else if !self.reviewers.is_empty()
            && self.reviewers.iter().all(|r| r.status == "APPROVED")
        {
            Some(ReviewDecision::Approved)
        } else if !self.reviewers.is_empty() {
            Some(ReviewDecision::ReviewRequested)
        } else {
            None
        }
    }
}

impl BitbucketForge {
    pub(super) fn dc_repo_url(&self, repo: &RepoKey) -> Result<String, ForgeError> {
        let (project, slug) = self.repo_parts(repo)?;
        Ok(format!("{}/projects/{project}/repos/{slug}", self.api_base))
    }
    pub(super) async fn dc_user(&self, login: &str) -> Result<Option<DcUser>, ForgeError> {
        if !login.contains(['/', '\\']) {
            let url = format!("{}/users/{}", self.api_base, dc_path_segment(login)?);
            match self.http.get_json::<DcUser>(&url).await {
                Ok(user)
                    if user.login().is_some_and(|l| l.eq_ignore_ascii_case(login))
                        || user
                            .name
                            .as_deref()
                            .is_some_and(|n| n.eq_ignore_ascii_case(login)) =>
                {
                    return Ok(Some(user))
                }
                Ok(_) | Err(perch_forge::HttpError::NotFound(_)) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let mut url = url::Url::parse(&format!("{}/users", self.api_base))
            .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("filter", login)
            .append_pair("limit", "100");
        let page: Page<DcUser> = self.http.get_json(url.as_str()).await?;
        Ok(page.values.into_iter().find(|u| {
            u.name
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(login))
                || u.login().is_some_and(|s| s.eq_ignore_ascii_case(login))
        }))
    }
    pub(super) async fn dc_profile(&self, login: &str) -> Result<Option<Profile>, ForgeError> {
        let Some(user) = self.dc_user(login).await? else {
            return Ok(None);
        };
        let Some(login) = user.login() else {
            return Ok(None);
        };
        let avatar = user.avatar(&self.web_url(&WebUrlTarget::User(login.into())));
        Ok(Some(Profile::new(
            login.into(),
            avatar,
            user.display_name,
            None,
            None,
        )))
    }

    /// The repository listing applies the caller's effective permissions (including
    /// group grants), while the merge-check endpoint also includes temporary vetoes.
    pub(super) async fn dc_can_write(&self, repo: &RepoKey) -> Result<bool, ForgeError> {
        #[derive(Deserialize)]
        struct RepoName {
            #[serde(default)]
            name: String,
        }
        let (project, _) = repo
            .path()
            .split_once('/')
            .ok_or_else(|| ForgeError::InvalidRequest("invalid repository".into()))?;
        let display_name = match self
            .http
            .get_json::<RepoName>(&self.dc_repo_url(repo)?)
            .await
        {
            Ok(info) if !info.name.trim().is_empty() => info.name,
            Ok(_) => {
                return Err(ForgeError::Decode(
                    "missing Bitbucket repository name".into(),
                ))
            }
            Err(perch_forge::HttpError::NotFound(_) | perch_forge::HttpError::Forbidden(_)) => {
                return Ok(false);
            }
            Err(e) => return Err(e.into()),
        };
        let mut url = url::Url::parse(&format!("{}/repos", self.api_base))
            .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("projectkey", project)
            .append_pair("permission", "REPO_WRITE")
            .append_pair("name", &display_name);
        let mut start = 0;
        for _ in 0..100 {
            let page: Page<DcRepository> = self
                .http
                .get_json(&format!("{url}&start={start}&limit=100"))
                .await?;
            if page
                .values
                .iter()
                .any(|r| r.key(&self.host).as_ref().ok() == Some(repo))
            {
                return Ok(true);
            }
            match page.next(start)? {
                Some(next) => start = next,
                None => return Ok(false),
            }
        }
        Err(ForgeError::Decode(
            "Bitbucket permission lookup exceeded its page limit".into(),
        ))
    }

    pub(super) async fn dc_repos(&self) -> Result<(Vec<RepoKey>, bool), ForgeError> {
        let mut repos = Vec::new();
        let mut start = 0;
        let limit = super::common::BROWSE_REPO_LIMIT;
        loop {
            let remaining = limit - repos.len();
            let page: Page<DcRepository> = self
                .http
                .get_json(&format!(
                    "{}/repos?limit={remaining}&start={start}",
                    self.api_base
                ))
                .await?;
            let next = page.next(start)?;
            let extra = page.values.len() > remaining;
            for repo in page.values.into_iter().take(remaining) {
                repos.push(repo.key(&self.host)?);
            }
            if repos.len() == limit {
                return Ok((repos, extra || next.is_some()));
            }
            let Some(offset) = next else {
                return Ok((repos, false));
            };
            if start >= 10_000 {
                return Ok((repos, true));
            }
            start = offset;
        }
    }
    pub(super) async fn dc_parent(&self, repo: &RepoKey) -> Result<Option<RepoKey>, ForgeError> {
        #[derive(Deserialize)]
        struct Repository {
            origin: Option<DcRepository>,
        }
        let response: Repository = self.http.get_json(&self.dc_repo_url(repo)?).await?;
        response.origin.map(|r| r.key(&self.host)).transpose()
    }
    pub(super) async fn dc_users(
        &self,
        repo: &RepoKey,
        prefix: &str,
        limit: usize,
    ) -> Result<Vec<MentionableUser>, ForgeError> {
        let (project, slug) = repo
            .path()
            .split_once('/')
            .ok_or_else(|| ForgeError::InvalidRequest("invalid project path".into()))?;
        self.repo_parts(repo)?;
        let mut url = url::Url::parse(&format!("{}/users", self.api_base))
            .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("filter", prefix)
            .append_pair("permission.1", "REPO_READ")
            .append_pair("permission.1.projectKey", project)
            .append_pair("permission.1.repositorySlug", slug)
            .append_pair("limit", &limit.clamp(1, 100).to_string());
        let page: Page<DcUser> = self.http.get_json(url.as_str()).await?;
        Ok(page
            .values
            .into_iter()
            .take(limit)
            .filter_map(|user| {
                let login = user.login()?.to_owned();
                let avatar_url = user.avatar(&self.web_url(&WebUrlTarget::User(login.clone())));
                Some(MentionableUser {
                    mention_username: user.name.filter(|name| !name.is_empty()),
                    bitbucket_account: None,
                    login,
                    name: user.display_name,
                    avatar_url,
                })
            })
            .collect())
    }
    pub(super) async fn dc_participants(
        &self,
        key: &SubjectKey,
    ) -> Result<Vec<perch_core::Participant>, ForgeError> {
        let pull: DcPr = self.http.get_json(&self.subject_url(key)?).await?;
        let mut users = Vec::new();
        for person in pull
            .author
            .into_iter()
            .chain(pull.reviewers)
            .chain(pull.participants)
        {
            let Some(login) = person.user.login() else {
                continue;
            };
            if !users
                .iter()
                .any(|p: &perch_core::Participant| p.login == login)
            {
                users.push(perch_core::Participant {
                    login: login.into(),
                    avatar_url: person.user.avatar(&self.subject_web(&key.repo, key.number)),
                });
            }
        }
        Ok(users)
    }

    pub(super) async fn dc_find_change(
        &self,
        repo: &RepoKey,
        head_repo: &RepoKey,
        branch: &str,
    ) -> Result<Option<PullRequest>, ForgeError> {
        self.repo_parts(repo)?;
        let collection = self.pr_base_url(head_repo)?;
        for state in ["OPEN", "ALL"] {
            let mut url = url::Url::parse(&collection)
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            url.query_pairs_mut()
                .append_pair("at", &format!("refs/heads/{branch}"))
                .append_pair("direction", "OUTGOING")
                .append_pair("state", state);
            let mut rows = self.dc_values::<DcPr>(url.as_str()).await?;
            rows.sort_by_key(|p| std::cmp::Reverse(p.updated_date));
            for pr in rows {
                if !pr
                    .to_ref
                    .as_ref()
                    .and_then(|r| r.repository.as_ref())
                    .is_some_and(|r| r.key(&self.host).as_ref().ok() == Some(repo))
                {
                    continue;
                }
                if pr.from_ref.as_ref().is_some_and(|r| {
                    r.display_id == branch
                        && r.repository
                            .as_ref()
                            .is_some_and(|r| r.key(&self.host).as_ref().ok() == Some(head_repo))
                }) {
                    let web = self.subject_web(repo, pr.id);
                    return pr.into_pull_request(repo, web).map(Some);
                }
            }
        }
        Ok(None)
    }
}
