//! Bitbucket comment receipts, native IDs and commit build statuses.
use super::*;

pub(super) const BROWSE_REPO_LIMIT: usize = 32;
pub(super) struct CachedCloudBrowse {
    query: BrowseQuery,
    version: Option<perch_forge::CredentialVersion>,
    fetched: std::time::Instant,
    page: BrowsePage,
}

impl BitbucketForge {
    /// The root comment a thread is replied to and resolved by. Its `RemoteId`
    /// and its handle each name it and must agree.
    pub(super) fn discussion_root(&self, thread: &ThreadRef) -> Result<u64, ForgeError> {
        self.repo_parts(&thread.subject.repo)?;
        let from_id = comment_number(&thread.id)?;
        let from_handle = Some(thread.handle.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| comment_number_str(s.split_once("@").map_or(s, |(id, _)| id)))
            .transpose()?;
        if from_handle.is_some_and(|h| h != from_id) {
            return Err(ForgeError::InvalidRequest(
                "inconsistent Bitbucket thread IDs".into(),
            ));
        }
        Ok(from_id)
    }

    /// The comment a ref names, by its `RemoteId`. A handle naming another
    /// comment is refused.
    pub(super) fn target_comment(&self, target: &CommentRef) -> Result<u64, ForgeError> {
        let id = comment_number(&target.id)?;
        if comment_number_str(
            target
                .handle
                .as_str()
                .split_once("@")
                .map_or(target.handle.as_str(), |(id, _)| id),
        )
        .is_ok_and(|h| h != id)
            || target
                .thread
                .as_ref()
                .is_some_and(|d| d.subject != target.subject)
        {
            return Err(ForgeError::InvalidRequest(
                "inconsistent Bitbucket comment identity".into(),
            ));
        }
        Ok(id)
    }

    pub(super) async fn posted(
        &self,
        key: &SubjectKey,
        mut value: serde_json::Value,
        requested: &str,
        kind: CommentKind,
        root: Option<u64>,
        anchor: Option<&perch_forge::DiffAnchor>,
    ) -> Result<PostedComment, ForgeError> {
        let id = value["id"].as_u64().filter(|&id| id > 0).ok_or_else(|| {
            ForgeError::Decode("Bitbucket created comment has no database ID".into())
        })?;
        if comment_date(&value).is_none() {
            let url = format!(
                "{}/{}/comments/{id}",
                self.pr_base_url(&key.repo)?,
                key.number
            );
            let version = self.credential_version();
            if let Ok(mut full) = self.http.get_json::<serde_json::Value>(&url).await {
                if self.credential_version() == version && full["id"].as_u64() == Some(id) {
                    // Reply anchors may have been inherited from their root.
                    for field in ["inline", "anchor"] {
                        if !full[field].is_object() && value[field].is_object() {
                            full[field] = value[field].clone();
                        }
                    }
                    value = full;
                }
            }
        }
        let node = format!("bb:comment:{id}");
        let inline = matches!(kind, CommentKind::Line | CommentKind::FileComment);
        let root = root.unwrap_or(id);
        let handle = if self.dialect == Dialect::DataCenter {
            value["version"]
                .as_u64()
                .map(|v| perch_core::RemoteHandle::new(format!("{node}@{v}")))
        } else {
            None
        }
        .unwrap_or_else(|| perch_core::RemoteHandle::new(&node));
        let mut thread = bb_thread(key, root);
        if root == id {
            thread.handle = handle.clone();
        }
        let target = CommentRef {
            subject: key.clone(),
            kind,
            id: RemoteId::new(&node),
            handle: handle.clone(),
            thread: Some(thread),
        };
        let body = value
            .pointer("/content/raw")
            .or_else(|| value.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or(requested)
            .to_owned();
        let mut html_url = value
            .pointer("/links/html/href")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        if self.dialect == Dialect::DataCenter && html_url.is_none() {
            html_url = Some(format!(
                "{}?commentId={id}#comment-{id}",
                self.subject_web(&key.repo, key.number)
            ));
        }
        let user = value
            .pointer("/user/username")
            .or_else(|| value.pointer("/user/nickname"))
            .or_else(|| value.pointer("/author/user/slug"))
            .or_else(|| value.pointer("/author/slug"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        let mut avatar = value
            .pointer("/user/links/avatar/href")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        if self.dialect == Dialect::DataCenter && !user.is_empty() && avatar.is_empty() {
            avatar = format!(
                "{}/avatar.png",
                self.web_url(&WebUrlTarget::User(user.clone()))
            );
        }
        let updated_at = value["updated_on"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .or_else(|| {
                value["updatedDate"]
                    .as_i64()
                    .and_then(|v| Timestamp::from_millisecond(v).ok())
            });
        // A conversation comment is kept as the row it created even when
        // neither answer dated it, so the caller never invents its number.
        let created_at = comment_date(&value).or_else(|| (!inline).then(Timestamp::now));
        // The viewer wrote it, so whether they may change it is whether
        // this dialect changes comments at all.
        let features = self.core_features();
        let has_anchor = anchor.is_some()
            || value
                .pointer("/inline/path")
                .and_then(|p| p.as_str())
                .is_some()
            || value
                .pointer("/anchor/path")
                .and_then(|p| p.as_str())
                .is_some();
        let data = created_at
            .filter(|_| !inline || has_anchor)
            .map(|created_at| {
                if inline {
                    let position = &value["inline"];
                    let line = anchor
                        .and_then(|a| a.line.map(u64::from))
                        .or_else(|| position["to"].as_u64())
                        .or_else(|| position["from"].as_u64())
                        .or_else(|| value.pointer("/anchor/line").and_then(|v| v.as_u64()));
                    let side = anchor.map(|a| a.side).unwrap_or_else(|| {
                        if (position["from"].is_u64() && !position["to"].is_u64())
                            || value.pointer("/anchor/fileType").and_then(|v| v.as_str())
                                == Some("FROM")
                        {
                            Side::Left
                        } else {
                            Side::Right
                        }
                    });
                    let start_line = anchor
                        .and_then(|a| a.start_line.map(u64::from))
                        .or_else(|| position["start_to"].as_u64())
                        .or_else(|| position["start_from"].as_u64());
                    let start_side = start_line.map(|_| {
                        anchor
                            .map(|a| a.start_side.unwrap_or(a.side))
                            .unwrap_or_else(|| {
                                if position["start_to"].is_u64() {
                                    Side::Right
                                } else {
                                    Side::Left
                                }
                            })
                    });
                    let path = anchor
                        .map(|a| a.path.as_str())
                        .or_else(|| position["path"].as_str())
                        .or_else(|| value.pointer("/anchor/path").and_then(|v| v.as_str()))
                        .unwrap_or("");
                    PostedCommentData::Inline(ReviewComment {
                        id,
                        remote_id: Some(RemoteId::new(&node)),
                        handle: Some(handle.clone()),
                        reply_handle: None,
                        user,
                        user_avatar_url: avatar,
                        body: body.clone(),
                        path: path.into(),
                        line,
                        original_line: line,
                        side,
                        start_side,
                        start_line,
                        original_start_line: start_line,
                        created_at,
                        updated_at,
                        html_url: html_url.clone().unwrap_or_default(),
                        commit_id: anchor
                            .map(|a| a.commit_sha.clone())
                            .or_else(|| {
                                value
                                    .pointer("/anchor/toHash")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_owned)
                            })
                            .unwrap_or_default(),
                        original_commit_id: String::new(),
                        in_reply_to_id: (root != id).then_some(root),
                        pull_request_review_id: None,
                        diff_hunk: String::new(),
                        reactions: Default::default(),
                        viewer_can_delete: features.delete_comments,
                        viewer_can_update: features.edit_comments,
                    })
                } else {
                    PostedCommentData::Conversation(IssueComment {
                        id,
                        remote_id: Some(RemoteId::new(&node)),
                        handle: Some(handle.clone()),
                        user,
                        user_avatar_url: avatar,
                        body: body.clone(),
                        created_at,
                        updated_at,
                        html_url: html_url.clone().unwrap_or_default(),
                        reactions: Default::default(),
                        viewer_can_delete: features.delete_comments,
                        viewer_can_update: features.edit_comments,
                    })
                }
            });
        Ok(PostedComment {
            target,
            body,
            html_url,
            subject_updated_at: None,
            data,
        })
    }
}

fn comment_number(id: &RemoteId) -> Result<u64, ForgeError> {
    comment_number_str(id.as_str())
}

fn comment_number_str(raw: &str) -> Result<u64, ForgeError> {
    raw.strip_prefix("bb:comment:")
        .filter(|s| !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| n > 0)
        .ok_or_else(|| ForgeError::InvalidRequest("expected a numeric Bitbucket comment ID".into()))
}

fn bb_thread(key: &SubjectKey, root: u64) -> ThreadRef {
    ThreadRef {
        subject: key.clone(),
        id: RemoteId::new(format!("bb:comment:{root}")),
        handle: perch_core::RemoteHandle::new(format!("bb:comment:{root}")),
    }
}
fn comment_date(row: &serde_json::Value) -> Option<Timestamp> {
    row["created_on"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| {
            row["createdDate"]
                .as_i64()
                .and_then(|v| Timestamp::from_millisecond(v).ok())
        })
}

impl CiForge for BitbucketForge {
    fn fetch_checks<'a>(
        &'a self,
        key: &'a SubjectKey,
        head_sha: &'a str,
    ) -> BoxFuture<'a, Result<Checks, ForgeError>> {
        Box::pin(async move {
            if key.repo.host() != self.host {
                return Err(ForgeError::InvalidRequest(format!(
                    "repository {} belongs to another host",
                    key.repo
                )));
            }
            ChangeRefSpec::sha_only(head_sha)
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            let (ws, slug) = self.repo_parts(&key.repo)?;
            let url = match self.dialect {
                Dialect::Cloud => {
                    format!(
                        "{}/repositories/{ws}/{slug}/commit/{head_sha}/statuses",
                        self.api_base
                    )
                }
                Dialect::DataCenter => {
                    let base = datacenter::installation_base(&self.api_base);
                    format!("{base}/rest/build-status/1.0/commits/{head_sha}")
                }
            };
            let values: Vec<BuildStatus> = match self.dialect {
                Dialect::Cloud => match self.cloud_values(&url).await {
                    Ok(statuses) => statuses,
                    Err(ForgeError::NotFound(_)) => {
                        // Cloud may only expose a fork commit through the destination PR.
                        let pr_url = self.subject_url(key)?;
                        let pr: CloudPr = self.http.get_json(&pr_url).await?;
                        let head = self
                            .cloud_pull(&key.repo, pr, self.subject_web(&key.repo, key.number))
                            .await?;
                        if head.head_sha != head_sha {
                            return Err(ForgeError::Conflict("pull request head changed".into()));
                        }
                        let statuses = self.cloud_values(&format!("{pr_url}/statuses")).await?;
                        let pr: CloudPr = self.http.get_json(&pr_url).await?;
                        if self
                            .cloud_pull(&key.repo, pr, self.subject_web(&key.repo, key.number))
                            .await?
                            .head_sha
                            != head_sha
                        {
                            return Err(ForgeError::Conflict(
                                "pull request head changed during status lookup".into(),
                            ));
                        }
                        statuses
                    }
                    Err(e) => return Err(e),
                },
                Dialect::DataCenter => self.dc_values(&url).await?,
            };
            let runs: Vec<Check> = values
                .into_iter()
                .map(|s| {
                    let state = match s.state.to_ascii_uppercase().as_str() {
                        "SUCCESSFUL" => CheckRunState::Success,
                        "FAILED" => CheckRunState::Failure,
                        "STOPPED" => CheckRunState::Cancelled,
                        "INPROGRESS" => CheckRunState::Pending,
                        _ => CheckRunState::Unknown,
                    };
                    Check {
                        name: s.name.unwrap_or(s.key),
                        workflow: None,
                        event: None,
                        state,
                        kind: CheckKind::StatusContext,
                        description: s.description,
                        url: s.url.map(|u| u.trim().to_owned()).filter(|u| !u.is_empty()),
                        started_at: None,
                        completed_at: None,
                    }
                })
                .collect();
            let selected_failing = runs
                .iter()
                .find(|r| r.state == CheckRunState::Failure && r.url.is_some())
                .or_else(|| runs.iter().find(|r| r.state == CheckRunState::Failure));
            let state = if let Some(failing) = selected_failing {
                CheckState::Failing {
                    workflow: failing.name.clone(),
                }
            } else if runs.iter().any(|r| r.state == CheckRunState::Pending) {
                CheckState::Running
            } else if !runs.is_empty() && runs.iter().all(|r| r.state == CheckRunState::Success) {
                CheckState::Passing
            } else {
                CheckState::Unknown
            };
            let url = match state {
                CheckState::Failing { .. } => selected_failing.and_then(|check| check.url.clone()),
                CheckState::Running => runs
                    .iter()
                    .find(|check| check.state == CheckRunState::Pending && check.url.is_some())
                    .and_then(|check| check.url.clone()),
                CheckState::Passing | CheckState::Unknown => None,
            };
            Ok(Checks { state, url, runs })
        })
    }
}

#[derive(Debug, Deserialize)]
struct BuildStatus {
    #[serde(default)]
    key: String,
    name: Option<String>,
    #[serde(default)]
    state: String,
    description: Option<String>,
    url: Option<String>,
}

pub(super) fn parse_ts(raw: Option<&str>) -> Option<Timestamp> {
    raw.and_then(|s| s.parse().ok())
}

impl BitbucketForge {
    pub(super) async fn browse_prs(
        &self,
        query: &BrowseQuery,
        cursor: Option<&str>,
        poll: bool,
    ) -> Result<BrowsePage, ForgeError> {
        perch_forge::validate_browse(self, query)?;
        let limit = query.page_size()?;
        self.http.resolve_credentials().await?;
        let version = self.credential_version();
        // The account-wide sidebar views poll frequently. Share their first page
        // across polls, including concurrent readers. Explicit searches and
        // continuations go to the API with their original cursor binding.
        if self.dialect == Dialect::Cloud && query.repos.len() != 1 && cursor.is_none() {
            let epoch = self
                .cloud_browse_epoch
                .load(std::sync::atomic::Ordering::Acquire);
            {
                let mut cache = self.cloud_browse_pages.lock().await;
                if version != self.credential_version() {
                    return Err(ForgeError::Conflict(
                        "Bitbucket credentials changed during browse".into(),
                    ));
                }
                cache.retain(|entry| {
                    entry.version == version
                        && entry.fetched.elapsed() < std::time::Duration::from_secs(300)
                });
                if let Some(index) = cache.iter().position(|entry| &entry.query == query) {
                    if poll {
                        return Ok(cache[index].page.clone());
                    }
                    cache.remove(index);
                }
            }
            let page = self
                .fetch_browse_page(query, None, limit, version, !poll)
                .await?;
            let mut cache = self.cloud_browse_pages.lock().await;
            if self
                .cloud_browse_epoch
                .load(std::sync::atomic::Ordering::Acquire)
                == epoch
                && self.credential_version() == version
            {
                cache.retain(|entry| {
                    entry.version == version
                        && entry.fetched.elapsed() < std::time::Duration::from_secs(300)
                        && &entry.query != query
                });
                if cache.len() >= 16 {
                    cache.pop_front();
                }
                cache.push_back(CachedCloudBrowse {
                    query: query.clone(),
                    version,
                    fetched: std::time::Instant::now(),
                    page: page.clone(),
                });
            }
            return Ok(page);
        }
        self.fetch_browse_page(query, cursor, limit, version, !poll)
            .await
    }

    async fn fetch_browse_page(
        &self,
        query: &BrowseQuery,
        cursor: Option<&str>,
        limit: u32,
        version: Option<perch_forge::CredentialVersion>,
        refresh_repos: bool,
    ) -> Result<BrowsePage, ForgeError> {
        use perch_forge::merge_browse_pages;
        let dashboard = self.dialect == Dialect::DataCenter
            && query.repos.is_empty()
            && query.involvement != perch_forge::Involvement::Any;
        let discover = query.repos.is_empty() && !dashboard;
        #[derive(serde::Serialize, serde::Deserialize)]
        struct DiscoveryCursor {
            #[serde(default)]
            discovery_limited: bool,
            repos: Vec<RepoKey>,
            position: String,
        }
        let saved = cursor
            .filter(|_| discover)
            .map(serde_json::from_str::<DiscoveryCursor>)
            .transpose()
            .map_err(|_| ForgeError::InvalidRequest("invalid repository browse cursor".into()))?;
        let (mut repos, discovery_limited) = if let Some(saved) = &saved {
            if saved.repos.len() > BROWSE_REPO_LIMIT {
                return Err(ForgeError::InvalidRequest(
                    "invalid repository count".into(),
                ));
            }
            (saved.repos.clone(), saved.discovery_limited)
        } else if discover {
            match self.dialect {
                Dialect::Cloud => self.cloud_repos(refresh_repos).await?,
                Dialect::DataCenter => self.dc_repos().await?,
            }
        } else {
            (query.repos.clone(), false)
        };
        repos.sort();
        repos.dedup();
        for repo in &repos {
            self.repo_parts(repo)?;
        }
        let binding = (&self.id, &self.api_base, version, &repos);
        let mut page = merge_browse_pages(
            query,
            saved.as_ref().map(|s| s.position.as_str()).or(cursor),
            &binding,
            if dashboard { 1 } else { repos.len() },
            |i, cursor| {
                let repos = &repos;
                async move {
                    if dashboard {
                        return self
                            .dc_dashboard_page(query, limit, cursor.as_deref())
                            .await;
                    }
                    let repo = &repos[i];
                    let collection = self.pr_base_url(repo)?;
                    let result = match self.dialect {
                        Dialect::Cloud => {
                            self.cloud_browse_page(
                                repo,
                                query,
                                &collection,
                                limit,
                                cursor.as_deref(),
                            )
                            .await
                        }
                        Dialect::DataCenter => {
                            self.dc_browse_page(repo, query, &collection, limit, cursor.as_deref())
                                .await
                        }
                    };
                    match result {
                        Err(ForgeError::Forbidden(_) | ForgeError::NotFound(_))
                            if discover || repos.len() > 1 =>
                        {
                            Ok(BrowsePage {
                                discovery_limited: false,
                                hits: Vec::new(),
                                next_cursor: None,
                            })
                        }
                        result => result,
                    }
                }
            },
        )
        .await?;
        if self.credential_version() != version {
            return Err(ForgeError::Conflict(
                "Bitbucket credentials changed during browse".into(),
            ));
        }
        if discover {
            page.discovery_limited = discovery_limited;
            page.next_cursor = page
                .next_cursor
                .take()
                .map(|position| {
                    serde_json::to_string(&DiscoveryCursor {
                        repos,
                        position,
                        discovery_limited,
                    })
                })
                .transpose()
                .map_err(|e| ForgeError::Decode(e.to_string()))?;
        }
        Ok(page)
    }

    pub(super) fn subject_web(&self, repo: &RepoKey, number: u64) -> String {
        self.web_url(&WebUrlTarget::Subject(SubjectKey::new(
            repo.clone(),
            ItemKind::PullRequest,
            number,
        )))
    }
}

impl BitbucketForge {
    pub(super) fn validate_file_path(path: &str) -> Result<String, ForgeError> {
        if path
            .split('/')
            .any(|component| component.is_empty() || matches!(component, "." | ".."))
            || path.chars().any(char::is_control)
        {
            return Err(ForgeError::InvalidRequest(
                "invalid repository file path".into(),
            ));
        }
        Ok(path
            .split('/')
            .map(perch_forge::encode_url_path)
            .collect::<Vec<_>>()
            .join("/"))
    }

    /// Transport accepts raw bodies so that multipart writes use the same scoped
    /// credentials, proxy and TLS configuration as every other API request.
    pub(super) fn multipart_fields(
        fields: &[(&str, &str)],
    ) -> Result<(String, Vec<u8>), ForgeError> {
        Self::multipart_with_attributes(fields, &[])
    }

    /// Cloud otherwise replaces executable and symlink entries with regular files.
    pub(super) fn multipart_with_attributes(
        fields: &[(&str, &str)],
        attributes: &[&str],
    ) -> Result<(String, Vec<u8>), ForgeError> {
        let boundary = (0u64..)
            .map(|i| format!("PerchFormBoundary-{i:x}"))
            .find(|b| !fields.iter().any(|(k, v)| k.contains(b) || v.contains(b)))
            .expect("a finite multipart body has a free boundary");
        let mut body = Vec::new();
        for (key, value) in fields {
            if key.chars().any(char::is_control) {
                return Err(ForgeError::InvalidRequest(
                    "control character in multipart field".into(),
                ));
            }
            let name = key.replace('\\', "\\\\").replace('"', "\\\"");
            let filename = if key.starts_with('/') || *key == "content" {
                "; filename=\"file\""
            } else {
                ""
            };
            let attributes = if key.starts_with('/') && !attributes.is_empty() {
                format!("; x-attributes=\"{}\"", attributes.join(","))
            } else {
                String::new()
            };
            body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"{filename}{attributes}\r\n\r\n").as_bytes());
            body.extend_from_slice(value.as_bytes());
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        Ok((format!("multipart/form-data; boundary={boundary}"), body))
    }
}
