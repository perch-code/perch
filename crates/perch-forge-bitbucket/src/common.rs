//! Bitbucket comment receipts, native IDs and commit build statuses.
use super::*;

impl BitbucketForge {
    /// The root comment a thread is replied to and resolved by. Its `RemoteId`
    /// and its handle each name it and must agree.
    pub(super) fn discussion_root(&self, thread: &ThreadRef) -> Result<u64, ForgeError> {
        self.repo_parts(&thread.subject.repo)?;
        let from_id = comment_number(&thread.id)?;
        let from_handle = Some(thread.handle.as_str())
            .filter(|s| !s.is_empty())
            .map(comment_number_str)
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
        if comment_number_str(target.handle.as_str()).is_ok_and(|h| h != id)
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
        let target = CommentRef {
            subject: key.clone(),
            kind,
            id: RemoteId::new(&node),
            handle: perch_core::RemoteHandle::new(&node),
            thread: Some(bb_thread(key, root)),
        };
        let body = value
            .pointer("/content/raw")
            .or_else(|| value.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or(requested)
            .to_owned();
        let html_url = value
            .pointer("/links/html/href")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let user = value
            .pointer("/user/username")
            .or_else(|| value.pointer("/user/nickname"))
            .or_else(|| value.pointer("/author/user/slug"))
            .or_else(|| value.pointer("/author/slug"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        let avatar = value
            .pointer("/user/links/avatar/href")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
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
        let data = created_at.map(|created_at| {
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
                let path = anchor
                    .map(|a| a.path.as_str())
                    .or_else(|| position["path"].as_str())
                    .or_else(|| value.pointer("/anchor/path").and_then(|v| v.as_str()))
                    .unwrap_or("");
                PostedCommentData::Inline(ReviewComment {
                    id,
                    remote_id: Some(RemoteId::new(&node)),
                    handle: Some(perch_core::RemoteHandle::new(&node)),
                    reply_handle: None,
                    user,
                    user_avatar_url: avatar,
                    body: body.clone(),
                    path: path.into(),
                    line,
                    original_line: line,
                    side,
                    start_side: None,
                    start_line: None,
                    original_start_line: None,
                    created_at,
                    updated_at,
                    html_url: html_url.clone().unwrap_or_default(),
                    commit_id: anchor.map(|a| a.commit_sha.clone()).unwrap_or_default(),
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
                    handle: Some(perch_core::RemoteHandle::new(&node)),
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
            self.change_ref_spec(key.number, head_sha)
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
                Dialect::Cloud => self.cloud_values(&url).await?,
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
    ) -> Result<BrowsePage, ForgeError> {
        use perch_forge::merge_browse_pages;
        perch_forge::validate_browse(self, query)?;
        let limit = query.page_size()?;
        let mut repos = query.repos.clone();
        repos.sort();
        repos.dedup();
        for repo in &repos {
            self.repo_parts(repo)?;
        }
        self.http.resolve_credentials().await?;
        let version = self.credential_version();
        let binding = (&self.id, &self.api_base, version);
        let page = merge_browse_pages(query, cursor, &binding, repos.len(), |i, cursor| {
            let repo = &repos[i];
            async move {
                let collection = self.pr_base_url(repo)?;
                match self.dialect {
                    Dialect::Cloud => {
                        self.cloud_browse_page(repo, query, &collection, limit, cursor.as_deref())
                            .await
                    }
                    Dialect::DataCenter => {
                        self.dc_browse_page(repo, query, &collection, limit, cursor.as_deref())
                            .await
                    }
                }
            }
        })
        .await?;
        if self.credential_version() != version {
            return Err(ForgeError::InvalidRequest(
                "Bitbucket credentials changed during browse".into(),
            ));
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
