//! Bitbucket Data Center REST 1.0 pull requests and authentication.
use super::*;

#[derive(Debug, Deserialize)]
pub(super) struct DcUser {
    pub(super) slug: Option<String>,
    pub(super) name: Option<String>,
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
        Ok(PullRequest {
            number: self.id,
            title: self.title,
            html_url,
            author_account: None,
            author_login: self
                .author
                .and_then(|a| a.user.slug.or(a.user.name))
                .unwrap_or_default(),
            author_avatar_url: String::new(),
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
            review_requested: false,
            checks: None,
            review_decision: None,
            updated_at: self
                .updated_date
                .and_then(|n| Timestamp::from_millisecond(n).ok()),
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
                .and_then(|a| a.user.slug.or(a.user.name))
                .unwrap_or_default(),
            author_avatar_url: String::new(),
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
    pub(super) async fn dc_viewer(&self) -> Result<ViewerIdentity, ForgeError> {
        let url = format!(
            "{}/plugins/servlet/applinks/whoami",
            installation_base(&self.api_base)
        );
        let answer = self.http.send(Method::GET, &url, None, &[]).await?;
        let login = answer
            .headers
            .get("X-AUSERNAME")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::str::from_utf8(&answer.body)
                    .ok()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("");
        // On Data Center 9.4 the AppLinks servlet can return an empty 200
        // for a personal access token. Bitbucket's own REST API identifies
        // that same caller in the response headers.
        let properties;
        let login = if login.is_empty() {
            let url = format!("{}/application-properties", self.api_base);
            properties = self.http.send(Method::GET, &url, None, &[]).await?;
            properties
                .headers
                .get("X-AUSERNAME")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .trim()
        } else {
            login
        };
        if login.is_empty()
            || login.bytes().any(|b| {
                b.is_ascii_control()
                    || b.is_ascii_whitespace()
                    || matches!(b, b'<' | b'>' | b'{' | b'}' | b'"')
            })
            || login.eq_ignore_ascii_case("anonymous")
        {
            return Err(ForgeError::Decode(
                "Bitbucket whoami did not return an authenticated username".into(),
            ));
        }
        Ok(ViewerIdentity {
            bitbucket_account: None,
            login: login.to_owned(),
            name: None,
            avatar_url: None,
        })
    }
    pub(super) async fn dc_values<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
    ) -> Result<Vec<T>, ForgeError> {
        let mut values = Vec::new();
        let mut start = 0;
        let mut version = None;
        let joiner = if url.contains('?') { "&" } else { "?" };
        for _ in 0..100 {
            let page: Page<T> = self
                .http
                .get_json(&format!("{url}{joiner}limit=100&start={start}"))
                .await?;
            if version.is_some_and(|v| self.credential_version() != v) {
                return Err(ForgeError::InvalidRequest(
                    "Bitbucket credentials changed during pagination".into(),
                ));
            }
            version = Some(self.credential_version());
            let next = page.next(start)?;
            values.extend(page.values);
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
        use perch_forge::FilterState;
        let skip = cursor
            .unwrap_or("0")
            .parse::<usize>()
            .map_err(|_| ForgeError::InvalidRequest("invalid Bitbucket browse cursor".into()))?;
        let states: &[_] = match query.state.unwrap_or(FilterState::All) {
            FilterState::All => &["ALL"],
            FilterState::Open => &["OPEN"],
            FilterState::Merged => &["MERGED"],
            FilterState::Closed => &["DECLINED"],
            FilterState::ClosedOrMerged => &["DECLINED", "MERGED"],
        };
        // DC cannot sort the REST collection by updatedDate. Gather its bounded
        // native pages for each requested state before applying a shared sort.
        let mut rows = Vec::<DcPr>::new();
        for state in states {
            rows.extend(
                self.dc_values::<DcPr>(&format!("{collection}?state={state}"))
                    .await?,
            );
        }
        let mut hits: Vec<_> = rows
            .into_iter()
            .map(|pr| {
                let web = self.subject_web(repo, pr.id);
                pr.into_search_hit(repo, web)
            })
            .collect();
        hits.sort_by(|a, b| query.sort.compare(a, b));
        let end = skip.saturating_add(limit as usize);
        let next_cursor = (end < hits.len()).then(|| end.to_string());
        Ok(BrowsePage {
            hits: hits.into_iter().skip(skip).take(limit as usize).collect(),
            next_cursor,
        })
    }
}
