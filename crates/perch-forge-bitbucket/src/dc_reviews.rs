//! Data Center discussion reads and optimistic-locking review writes.
use super::*;
use perch_core::{PullEventKind, RemoteHandle};
use perch_forge::{CredentialVersion, HttpError};
use serde_json::{json, Value};
use std::collections::HashSet;

fn versioned_handle(id: u64, handle: &RemoteHandle) -> Result<u64, ForgeError> {
    let (node, version) = handle
        .as_str()
        .split_once('@')
        .ok_or_else(|| ForgeError::Conflict("refresh the comment before editing".into()))?;
    if node != format!("bb:comment:{id}") {
        return Err(ForgeError::InvalidRequest(
            "inconsistent Bitbucket comment handle".into(),
        ));
    }
    version
        .parse()
        .map_err(|_| ForgeError::InvalidRequest("invalid Bitbucket comment version".into()))
}
fn activity_event(row: &Value) -> Option<PullEvent> {
    let at = Timestamp::from_millisecond(row["createdDate"].as_i64()?).ok()?;
    let actor = row
        .pointer("/user/slug")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let kind = match row["action"].as_str()? {
        "OPENED" => PullEventKind::Opened,
        "MERGED" => PullEventKind::Merged,
        "DECLINED" => PullEventKind::Closed,
        "REOPENED" => PullEventKind::Reopened,
        "AUTO_MERGE_REQUESTED" => PullEventKind::AutoMergeEnabled,
        "AUTO_MERGE_CANCELLED" => PullEventKind::AutoMergeDisabled,
        "RESCOPED" => PullEventKind::SystemNote {
            body: "Updated the pull request branches".into(),
        },
        "APPROVED" => PullEventKind::SystemNote {
            body: "Approved the pull request".into(),
        },
        "REVIEWED" | "NEEDS_WORK" => PullEventKind::SystemNote {
            body: "Reviewed the pull request".into(),
        },
        "UNAPPROVED" => PullEventKind::SystemNote {
            body: "Withdrew approval".into(),
        },
        "UPDATED" => PullEventKind::SystemNote {
            body: "Updated the pull request".into(),
        },
        _ => return None,
    };
    Some(PullEvent::new(kind, at, actor))
}

impl BitbucketForge {
    pub(super) async fn dc_timeline(&self, key: &SubjectKey) -> Result<Vec<PullEvent>, ForgeError> {
        let rows: Vec<Value> = self
            .dc_values(&format!("{}/activities", self.subject_url(key)?))
            .await?;
        Ok(perch_core::timeline::tidy(
            rows.iter().filter_map(activity_event).collect(),
        ))
    }
    pub(super) async fn dc_discussion(&self, key: &SubjectKey) -> Result<Discussion, ForgeError> {
        let (pr, rev) = self.dc_read_pr(key).await?;
        let rows: Vec<Value> = self
            .dc_values(&format!("{}/activities", self.subject_url(key)?))
            .await?;
        let viewer = self.dc_viewer().await?;
        let author =
            pr.pointer("/author/user/slug").and_then(Value::as_str) == Some(viewer.login.as_str());
        let can_update = author || self.dc_can_write(&key.repo).await.unwrap_or(false);
        if self.credential_version() != Some(rev) {
            return Err(ForgeError::Conflict(
                "credentials changed while reading discussions".into(),
            ));
        }
        let node = format!("bb:pr:{}", key.number);
        let mut disc = Discussion {
            remote_id: Some(RemoteId::new(&node)),
            handle: Some(RemoteHandle::new(&node)),
            body: pr["description"].as_str().unwrap_or_default().into(),
            opened_at: pr["createdDate"]
                .as_i64()
                .and_then(|n| Timestamp::from_millisecond(n).ok()),
            viewer_can_update: can_update,
            events: perch_core::timeline::tidy(rows.iter().filter_map(activity_event).collect()),
            ..Default::default()
        };
        let mut seen = HashSet::new();
        for activity in rows {
            if activity["action"] != "COMMENTED" || activity["commentAction"] == "DELETED" {
                continue;
            }
            let comment = &activity["comment"];
            let Some(root) = comment["id"].as_u64().filter(|n| *n > 0) else {
                continue;
            };
            if !seen.insert(root) {
                continue;
            }
            let anchor = activity
                .get("commentAnchor")
                .filter(|a| a.is_object())
                .unwrap_or(&comment["anchor"]);
            let kind = if anchor["line"].is_u64() {
                CommentKind::Line
            } else if anchor.is_object() {
                CommentKind::FileComment
            } else {
                CommentKind::Conversation
            };
            let node = format!("bb:comment:{root}");
            let mut thread = ReviewThreadState {
                remote_id: Some(RemoteId::new(&node)),
                handle: comment["version"]
                    .as_u64()
                    .map(|v| RemoteHandle::new(format!("{node}@{v}"))),
                root_comment_id: root,
                note_ids: Vec::new(),
                resolved: comment["threadResolved"] == true,
                outdated: anchor["orphaned"] == true,
                can_resolve: comment
                    .pointer("/permittedOperations/transitionable")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            };
            let mut pending = vec![comment];
            while let Some(row) = pending.pop() {
                let Some(id) = row["id"].as_u64() else {
                    continue;
                };
                if let Some(replies) = row["comments"].as_array() {
                    pending.extend(replies.iter().rev());
                }
                if id != root && !seen.insert(id) {
                    continue;
                }
                if row["state"] == "PENDING" || row["createdDate"].as_i64().is_none() {
                    continue;
                }
                let mut value = row.clone();
                if anchor.is_object() {
                    value["anchor"] = anchor.clone();
                }
                let receipt = self.posted(key, value, "", kind, Some(root), None).await?;
                thread.note_ids.push(id);
                let edit = row.pointer("/permittedOperations/editable") == Some(&Value::Bool(true));
                let delete =
                    row.pointer("/permittedOperations/deletable") == Some(&Value::Bool(true));
                match receipt.data {
                    Some(PostedCommentData::Inline(mut note)) => {
                        note.viewer_can_update = edit;
                        note.viewer_can_delete = delete;
                        disc.review_comments.push(note);
                    }
                    Some(PostedCommentData::Conversation(mut note)) => {
                        note.viewer_can_update = edit;
                        note.viewer_can_delete = delete;
                        disc.comments.push(note);
                    }
                    None => {}
                }
            }
            if !thread.note_ids.is_empty() {
                disc.review_threads.push(thread);
            }
        }
        disc.comments.sort_by_key(|c| (c.created_at, c.id));
        disc.review_comments.sort_by_key(|c| (c.created_at, c.id));
        Ok(disc)
    }

    pub(super) fn dc_inline_payload(draft: &InlineCommentDraft) -> Value {
        let mut anchor = json!({"path":draft.anchor.path});
        if let Some(line) = draft.anchor.line {
            let (file_type, line_type) = match draft.anchor.side {
                Side::Left => ("FROM", "REMOVED"),
                Side::Right => ("TO", "ADDED"),
            };
            anchor["line"] = line.into();
            anchor["fileType"] = file_type.into();
            anchor["lineType"] = if draft.anchor.opposite_line.is_some() {
                "CONTEXT"
            } else {
                line_type
            }
            .into();
        }
        json!({"text":draft.body,"anchor":anchor})
    }
    pub(super) async fn dc_edit_comment(
        &self,
        target: &CommentRef,
        body: &str,
    ) -> Result<PostedComment, ForgeError> {
        let id = self.target_comment(target)?;
        let version = versioned_handle(id, &target.handle)?;
        let url = format!("{}/comments/{id}", self.subject_url(&target.subject)?);
        let value: Value = self
            .http
            .put_json(&url, &json!({"version":version,"text":body}))
            .await?;
        if value["id"].as_u64() != Some(id) {
            return Err(ForgeError::Decode(
                "Bitbucket edited a different comment".into(),
            ));
        }
        let root = target
            .thread
            .as_ref()
            .map(|t| self.discussion_root(t))
            .transpose()?;
        let mut receipt = self
            .posted(&target.subject, value, body, target.kind, root, None)
            .await?;
        if root != Some(id) {
            receipt.target.thread = target.thread.clone();
        }
        Ok(receipt)
    }
    pub(super) async fn dc_delete_comment(&self, target: &CommentRef) -> Result<(), ForgeError> {
        let id = self.target_comment(target)?;
        let version = versioned_handle(id, &target.handle)?;
        let url = format!(
            "{}/comments/{id}?version={version}",
            self.subject_url(&target.subject)?
        );
        self.http.send(Method::DELETE, &url, None, &[]).await?;
        Ok(())
    }
    pub(super) async fn dc_resolve(
        &self,
        thread: &ThreadRef,
        resolved: bool,
    ) -> Result<bool, ForgeError> {
        let subject = self.subject_url(&thread.subject)?;
        let id = self.discussion_root(thread)?;
        versioned_handle(id, &thread.handle)?;
        let url = format!("{subject}/comments/{id}");
        self.http.resolve_credentials().await?;
        let revision = self
            .credential_version()
            .ok_or_else(|| ForgeError::Conflict("Bitbucket credentials changed".into()))?;
        let current: Value = self.http.get_json(&url).await?;
        if current["id"] != id {
            return Err(ForgeError::Decode("different Bitbucket comment".into()));
        }
        let version = current["version"]
            .as_u64()
            .ok_or_else(|| ForgeError::Decode("missing comment version".into()))?;
        // Resolution is independent of editing the author’s text on Data Center.
        let value = self
            .dc_write(
                Method::PUT,
                &url,
                &json!({"version":version,"threadResolved":resolved}),
                revision,
            )
            .await?;
        value["threadResolved"]
            .as_bool()
            .filter(|_| value["id"] == id)
            .ok_or_else(|| ForgeError::Decode("Bitbucket returned no thread resolution".into()))
    }

    async fn dc_pending_ids(&self, url: &str) -> Result<HashSet<u64>, ForgeError> {
        let rows: Vec<Value> = self.dc_values(url).await?;
        let mut ids = HashSet::new();
        let mut roots: Vec<_> = rows.iter().collect();
        while let Some(row) = roots.pop() {
            if row["state"] == "PENDING" {
                ids.insert(
                    row["id"]
                        .as_u64()
                        .ok_or_else(|| ForgeError::Decode("pending comment without ID".into()))?,
                );
            }
            if let Some(replies) = row["comments"].as_array() {
                roots.extend(replies);
            }
        }
        Ok(ids)
    }

    pub(super) async fn dc_submit_review(
        &self,
        key: &SubjectKey,
        review: ReviewSubmission,
    ) -> Result<SubmittedReview, ForgeError> {
        let _lock = self.dc_review_lock.lock().await;
        let base = self.subject_url(key)?;
        let review_url = format!("{base}/review");
        let (pr, revision) = self.dc_read_pr(key).await?;
        if !review.commit_sha.is_empty()
            && pr.pointer("/fromRef/latestCommit").and_then(Value::as_str)
                != Some(review.commit_sha.as_str())
        {
            return Err(ForgeError::Conflict("the review head changed".into()));
        }
        let reviewed_head = pr
            .pointer("/fromRef/latestCommit")
            .and_then(Value::as_str)
            .ok_or_else(|| ForgeError::Decode("missing review head".into()))?;
        let has_external = !self.dc_pending_ids(&review_url).await?.is_empty();
        let mut receipts = SubmittedReview::default();
        let mut staged = Vec::<(u64, u64)>::new();
        let result = async {
            for (index, mut payload) in review
                .comments
                .iter()
                .map(Self::dc_inline_payload)
                .chain(
                    review
                        .body
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| json!({"text":s})),
                )
                .enumerate()
            {
                if !has_external {
                    payload["state"] = "PENDING".into();
                }
                let value = self
                    .dc_write(
                        Method::POST,
                        &format!("{base}/comments"),
                        &payload,
                        revision,
                    )
                    .await?;
                let id = value["id"]
                    .as_u64()
                    .ok_or_else(|| ForgeError::Decode("missing review comment ID".into()))?;
                if !has_external {
                    staged.push((
                        id,
                        value["version"].as_u64().ok_or_else(|| {
                            ForgeError::Decode("missing pending comment version".into())
                        })?,
                    ));
                }
                let draft = review.comments.get(index);
                let kind = draft.map_or(CommentKind::Conversation, |d| {
                    if d.anchor.line.is_some() {
                        CommentKind::Line
                    } else {
                        CommentKind::FileComment
                    }
                });
                let receipt = self
                    .posted(
                        key,
                        value,
                        payload["text"].as_str().unwrap_or_default(),
                        kind,
                        None,
                        draft.map(|d| &d.anchor),
                    )
                    .await?;
                if draft.is_some() {
                    receipts.comments.push(Some(receipt));
                } else {
                    receipts.summary = Some(receipt);
                }
            }
            let status = match review.verdict {
                ReviewVerdict::Approve => Some("APPROVED"),
                ReviewVerdict::RequestChanges => Some("NEEDS_WORK"),
                ReviewVerdict::Comment => None,
            };
            if has_external || staged.is_empty() {
                if let Some(status) = status {
                    let viewer = self.dc_viewer().await?;
                    self.dc_write(
                        Method::PUT,
                        &format!(
                            "{base}/participants/{}",
                            super::datacenter::dc_path_segment(&viewer.login)?
                        ),
                        &json!({"status":status,"lastReviewedCommit":reviewed_head}),
                        revision,
                    )
                    .await?;
                }
            } else {
                let pending = self.dc_pending_ids(&review_url).await?;
                if pending != staged.iter().map(|(id, _)| *id).collect() {
                    return Err(ForgeError::Conflict(
                        "pending review changed during submission".into(),
                    ));
                }
                let mut finish = json!({"lastReviewedCommit":reviewed_head});
                if let Some(status) = status {
                    finish["participantStatus"] = status.into();
                }
                self.dc_write(
                    Method::PUT,
                    &format!("{review_url}?version={}", pr["version"]),
                    &finish,
                    revision,
                )
                .await?;
            }
            Ok::<(), ForgeError>(())
        }
        .await;
        if let Err(e) = result {
            if has_external && (!receipts.comments.is_empty() || receipts.summary.is_some()) {
                receipts.warning = Some(e.to_string());
                return Ok(receipts);
            }
            // Delete only our own drafts which are still pending with the exact
            // version that was staged. A failed response can follow a committed publish.
            let mut published = HashSet::new();
            for (id, ver) in staged {
                let url = format!("{base}/comments/{id}");
                if let Ok(row) = self.http.get_json::<Value>(&url).await {
                    if row["id"] != id || self.credential_version() != Some(revision) {
                        continue;
                    }
                    if matches!(row["state"].as_str(), Some("OPEN" | "RESOLVED")) {
                        published.insert(id);
                    } else if row["state"] == "PENDING" && row["version"] == ver {
                        let _ = self
                            .http
                            .send_for_credentials(
                                Method::DELETE,
                                &format!("{url}?version={ver}"),
                                None,
                                revision,
                            )
                            .await;
                    }
                }
            }
            if published.is_empty() {
                return Err(e);
            }
            // A lost response can follow a successful publish. Give the engine
            // receipts only for confirmed writes, so retrying skips those drafts.
            for slot in receipts
                .comments
                .iter_mut()
                .chain(std::iter::once(&mut receipts.summary))
            {
                if slot.as_ref().is_some_and(|posted| {
                    !self
                        .target_comment(&posted.target)
                        .is_ok_and(|id| published.contains(&id))
                }) {
                    *slot = None;
                }
            }
            receipts.warning = Some(e.to_string());
        }
        if !has_external {
            for receipt in receipts
                .comments
                .iter_mut()
                .flatten()
                .chain(receipts.summary.iter_mut())
            {
                self.dc_refresh_published(key, receipt, revision).await;
            }
        }
        Ok(receipts)
    }

    async fn dc_refresh_published(
        &self,
        key: &SubjectKey,
        receipt: &mut PostedComment,
        revision: CredentialVersion,
    ) {
        let Ok(id) = self.target_comment(&receipt.target) else {
            return;
        };
        let Ok(base) = self.subject_url(key) else {
            return;
        };
        let row: Result<Value, HttpError> =
            self.http.get_json(&format!("{base}/comments/{id}")).await;
        if let Ok(value) = row {
            if value["id"] == id && self.credential_version() == Some(revision) {
                if let Ok(mut fresh) = self
                    .posted(key, value, &receipt.body, receipt.target.kind, None, None)
                    .await
                {
                    if fresh.data.is_none() {
                        if let Some(PostedCommentData::Inline(mut comment)) = receipt.data.take() {
                            comment.handle = Some(fresh.target.handle.clone());
                            comment.body.clone_from(&fresh.body);
                            fresh.data = Some(PostedCommentData::Inline(comment));
                        }
                    }
                    *receipt = fresh;
                    return;
                }
            }
        }
        // A follow-up discussion read supplies the published version.
        receipt.target.handle = RemoteHandle::new(receipt.target.id.as_str());
        if let Some(thread) = receipt.target.thread.as_mut() {
            thread.handle = receipt.target.handle.clone();
        }
        receipt.data = None;
    }
}
