use std::collections::{BTreeMap, HashSet};

use http::Method;
use perch_core::{CommentKind, CommentRef, ItemKind, Reactions, SubjectKey, ThreadRef};
use perch_forge::{
    Forge, ForgeError, PostedComment, PostedCommentData, ReviewSubmission, ReviewVerdict,
    SubmittedReview, ViewerIdentity, WebUrlTarget,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    types::{
        self, build_reactions, GitLabAwardEmoji, GitLabDescription, GitLabDiscussion, GitLabNote,
    },
    GitLabForge,
};

const AWARD_QUERY: &str =
    "awardEmoji(first:1) { nodes { name user { username } } pageInfo { hasNextPage } }";

/// A field a GraphQL request needs that this GitLab's schema lacks. GitLab
/// answers one as an ordinary query error, and only the caller that asked
/// for the field knows what its absence means. Keeping these out of
/// `ForgeError` leaves `ForgeError::Unsupported` meaning only a feature the
/// forge reports false.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SchemaGap {
    /// `Note.awardEmoji`. Older schemas expose note awards through REST only.
    NoteAwards,
    /// The field the request's `operation` names: a mutation, or for
    /// `updateMergeRequest` the permission or the `userPermissions` object
    /// that holds it.
    Operation,
}

/// A failed GraphQL request, with the schema gap behind it when there is one.
pub(super) struct GraphqlFailure {
    pub gap: Option<SchemaGap>,
    pub error: ForgeError,
}

impl From<ForgeError> for GraphqlFailure {
    fn from(error: ForgeError) -> Self {
        Self { gap: None, error }
    }
}

#[derive(Default, Serialize)]
pub(crate) struct Metadata {
    pub update: bool,
    pub authoritative: bool,
    pub reactions: Reactions,
    pub notes: BTreeMap<u64, NoteMeta>,
}

#[derive(Default, Serialize)]
pub(crate) struct NoteMeta {
    pub admin: bool,
    pub resolve: bool,
    pub reactions: Reactions,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NodePage<T> {
    nodes: Vec<T>,
    page_info: PageInfo,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NoteRights {
    admin_note: bool,
    resolve_note: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlNote {
    id: String,
    system: bool,
    user_permissions: NoteRights,
    award_emoji: Option<NodePage<GitLabAwardEmoji>>,
}
#[derive(Deserialize)]
struct SubjectRights {
    update: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NoteSubject {
    user_permissions: SubjectRights,
    notes: Option<NodePage<GqlNote>>,
}

fn invalid(what: &str) -> ForgeError {
    ForgeError::InvalidRequest(format!("invalid GitLab {what}"))
}

fn discussion_hash(raw: &str) -> bool {
    raw.len() == 40 && raw.bytes().all(|c| c.is_ascii_hexdigit())
}

/// The hash of the discussion `thread` names; replying, resolving and
/// reading a thread all need it. Every thread a read or a receipt gives
/// names its discussion (`gl:disc:<hash>`); one named any other way, by
/// its root note for one, is a caller bug, refused before any request
/// whatever is asked of it.
pub(super) fn thread_hash(thread: &ThreadRef) -> Result<String, ForgeError> {
    let raw = Some(thread.handle.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| thread.id.as_str());
    raw.strip_prefix("gl:disc:")
        .filter(|id| discussion_hash(id))
        .map(str::to_owned)
        .ok_or_else(|| invalid("discussion id"))
}

/// The note a `gl:note:` `RemoteId` names, if it names one.
fn note_number(id: &str) -> Option<u64> {
    let raw = id.strip_prefix("gl:note:")?;
    raw.parse::<u64>()
        .ok()
        .filter(|&n| n > 0 && n.to_string() == raw)
}

pub(super) fn note_id(target: &CommentRef) -> Result<Option<u64>, ForgeError> {
    if let Some(thread) = &target.thread {
        if thread.subject != target.subject {
            return Err(invalid("discussion subject"));
        }
        thread_hash(thread)?;
    }
    let id = target.id.as_str();
    match (target.kind, target.subject.kind) {
        (CommentKind::IssueBody, ItemKind::Issue)
        | (CommentKind::PullRequestBody, ItemKind::PullRequest) => {
            let kind = if target.subject.kind == ItemKind::Issue {
                "issue"
            } else {
                "mr"
            };
            if id == format!("gl:{kind}:{}", target.subject.number) && target.thread.is_none() {
                return Ok(None);
            }
        }
        (CommentKind::Conversation, _)
        | (CommentKind::Line | CommentKind::FileComment, ItemKind::PullRequest) => {
            // The handle names the same note as the `RemoteId` when it names one.
            let handle_note = note_number(target.handle.as_str());
            if let Some(n) = note_number(id) {
                if handle_note.is_none_or(|h| h == n) {
                    return Ok(Some(n));
                }
            }
        }
        _ => {}
    }
    Err(invalid("comment id or kind"))
}

impl GitLabForge {
    pub(super) fn subject_url(&self, key: &SubjectKey) -> Result<String, ForgeError> {
        if key.number == 0 {
            return Err(invalid("subject number"));
        }
        let kind = match key.kind {
            ItemKind::Issue => "issues",
            ItemKind::PullRequest => "merge_requests",
        };
        self.project_url(&key.repo, &format!("/{kind}/{}", key.number))
    }

    pub(super) async fn scoped_viewer(&self) -> Result<ViewerIdentity, ForgeError> {
        let mut cache = self.cached_viewer.lock().await;
        if let Some((version, viewer)) = cache.as_ref() {
            if *version == self.credential_version() {
                return Ok(viewer.clone());
            }
        }
        let (version, viewer) = self
            .consistent_read(|_| async {
                let version = self.credential_version();
                Ok((version, self.viewer().await?))
            })
            .await?;
        *cache = Some((version, viewer.clone()));
        Ok(viewer)
    }

    pub(super) async fn graphql(
        &self,
        query: &str,
        variables: Value,
        operation: Option<&str>,
    ) -> Result<Value, ForgeError> {
        self.graphql_or_gap(query, variables, operation)
            .await
            .map_err(|failure| failure.error)
    }

    /// `graphql`, but a field missing from this GitLab's schema is reported
    /// as a `SchemaGap` for the caller to resolve.
    pub(super) async fn graphql_or_gap(
        &self,
        query: &str,
        variables: Value,
        operation: Option<&str>,
    ) -> Result<Value, GraphqlFailure> {
        let value: Value = self
            .http
            .post_json(&self.graphql, &json!({"query":query,"variables":variables}))
            .await
            .map_err(ForgeError::from)?;
        if let Some(errors) = value["errors"]
            .as_array()
            .filter(|errors| !errors.is_empty())
        {
            let error = ForgeError::Graphql(
                errors
                    .iter()
                    .filter_map(|e| e["message"].as_str())
                    .collect::<Vec<_>>()
                    .join("; "),
            );
            let note_awards = operation.is_none()
                && errors.iter().all(|e| {
                    e["extensions"]["code"] == "undefinedField"
                        && e["extensions"]["typeName"] == "Note"
                        && e["extensions"]["fieldName"] == "awardEmoji"
                });
            let update_permission = operation == Some("updateMergeRequest")
                && errors.iter().all(|e| {
                    let ext = &e["extensions"];
                    ext["code"] == "undefinedField"
                        && matches!(
                            (ext["typeName"].as_str(), ext["fieldName"].as_str()),
                            (Some("MergeRequestPermissions"), Some("updateMergeRequest"))
                                | (Some("MergeRequest"), Some("userPermissions"))
                        )
                });
            let absent = |e: &Value| {
                e["extensions"]["code"] == "undefinedField"
                    && operation.is_some_and(|op| e["extensions"]["fieldName"] == op)
            };
            // GitLab also reports the operation's orphaned input variables
            // whenever this mutation is absent from the schema.
            let operation_absent = errors.iter().any(&absent)
                && errors
                    .iter()
                    .all(|e| absent(e) || e["extensions"]["code"] == "variableNotUsed");
            let gap = if note_awards {
                Some(SchemaGap::NoteAwards)
            } else if update_permission || operation_absent {
                Some(SchemaGap::Operation)
            } else {
                None
            };
            return Err(GraphqlFailure { gap, error });
        }
        value
            .get("data")
            .cloned()
            .ok_or_else(|| ForgeError::Decode("GitLab GraphQL response has no data".into()).into())
    }

    async fn metadata_page(
        &self,
        query: &mut String,
        variables: Value,
    ) -> Result<Value, ForgeError> {
        match self.graphql_or_gap(query, variables.clone(), None).await {
            Err(GraphqlFailure {
                gap: Some(SchemaGap::NoteAwards),
                ..
            }) if query.contains(AWARD_QUERY) => {
                // Older GitLab schemas expose note awards through REST only.
                *query = query.replace(AWARD_QUERY, "");
                self.graphql(query, variables, None).await
            }
            result => result.map_err(|failure| failure.error),
        }
    }

    pub(super) async fn metadata(
        &self,
        key: &SubjectKey,
        include_notes: bool,
    ) -> Result<Metadata, ForgeError> {
        let url = self.subject_url(key)?;
        // Paginate note rights together. Only notes with multiple awards need
        // an independent fetch for the complete list of reactors.
        let (subject, update) = match key.kind {
            ItemKind::Issue => ("issue", "updateIssue"),
            ItemKind::PullRequest => ("mergeRequest", "updateMergeRequest"),
        };
        let mut query = r#"query PerchNotePermissions($path: ID!, $iid: String!, $cursor: String, $includeNotes:Boolean!) {
            currentUser { username }
            project(fullPath: $path) { subject: SUBJECT(iid:$iid) {
                userPermissions { update: UPDATE }
                notes(first:100,after:$cursor) @include(if:$includeNotes){ nodes { id system userPermissions { adminNote resolveNote }
                    AWARDS }
                    pageInfo { hasNextPage endCursor } } } } }"#.replace("AWARDS",AWARD_QUERY).replace("SUBJECT",subject).replace("UPDATE",update);
        let mut meta = Metadata::default();
        let mut cursor = None;
        let mut seen = HashSet::new();
        for _ in 0..100 {
            let page = match self
                .metadata_page(
                    &mut query,
                    json!({"path": key.repo.path(), "iid": key.number.to_string(),"cursor":cursor,"includeNotes":include_notes}),
                )
                .await
            {
                Err(ForgeError::NotFound(_) | ForgeError::Forbidden(_)) if cursor.is_none() => {
                    return Ok(meta)
                }
                other => other?,
            };
            if page["project"]["subject"].is_null() {
                return Ok(Metadata::default());
            }
            let login = page["currentUser"]["username"].as_str();
            let subject: NoteSubject = serde_json::from_value(page["project"]["subject"].clone())
                .map_err(|e| ForgeError::Decode(e.to_string()))?;
            if cursor.is_none() {
                meta.update = subject.user_permissions.update;
                meta.reactions =
                    build_reactions(self.all_pages(&format!("{url}/award_emoji")).await?, login);
                meta.authoritative = true;
            }
            if !include_notes {
                return Ok(meta);
            }
            let notes = subject
                .notes
                .ok_or_else(|| ForgeError::Decode("GitLab omitted note permissions".into()))?;
            for note in notes.nodes.into_iter().filter(|note| !note.system) {
                // Synthetic system events use resource-event IDs rather than note IDs.
                let Some(id) = note
                    .id
                    .strip_prefix("gid://gitlab/")
                    .and_then(|s| s.split_once('/'))
                    .and_then(|(kind, id)| {
                        matches!(
                            kind,
                            "Note" | "DiscussionNote" | "DiffNote" | "LegacyDiffNote"
                        )
                        .then_some(id)
                    })
                    .and_then(|s| s.parse::<u64>().ok())
                else {
                    continue;
                };
                let awards = match note.award_emoji {
                    Some(page) if !page.page_info.has_next_page => page.nodes,
                    _ => {
                        self.all_pages(&format!("{url}/notes/{id}/award_emoji"))
                            .await?
                    }
                };
                meta.notes.insert(
                    id,
                    NoteMeta {
                        admin: note.user_permissions.admin_note,
                        resolve: note.user_permissions.resolve_note,
                        reactions: build_reactions(awards, login),
                    },
                );
            }
            if !notes.page_info.has_next_page {
                return Ok(meta);
            }
            cursor = notes
                .page_info
                .end_cursor
                .filter(|c| !c.is_empty() && seen.insert(c.clone()));
            if cursor.is_none() {
                return Err(ForgeError::Decode("invalid GitLab notes cursor".into()));
            }
        }
        Err(ForgeError::Decode(
            "GitLab note permissions exceed 100 pages".into(),
        ))
    }

    fn confirmed(
        &self,
        key: &SubjectKey,
        disc: GitLabDiscussion,
        id: u64,
        legacy: Option<&CommentRef>,
        can_delete: bool,
    ) -> Result<PostedComment, ForgeError> {
        if id == 0 || (!disc.individual_note && !discussion_hash(&disc.id)) {
            return Err(ForgeError::Decode(
                "GitLab returned an invalid discussion or note id".into(),
            ));
        }
        let thread = (!disc.individual_note).then(|| {
            let root_id = disc.notes.iter().find(|n| !n.system).map(|n| n.id);
            ThreadRef {
                subject: key.clone(),
                id: perch_core::RemoteId::new(match root_id {
                    Some(root) => format!("gl:note:{root}"),
                    None => format!("gl:disc:{}", disc.id),
                }),
                handle: perch_core::RemoteHandle::new(format!("gl:disc:{}", disc.id)),
            }
        });
        let subject = GitLabDescription {
            iid: key.number,
            description: None,
            created_at: None,
            web_url: self.web_url(&WebUrlTarget::Subject(key.clone())),
        };
        let view = types::build_discussion(key, subject, vec![disc], &Metadata::default());
        let note_id = format!("gl:note:{id}");
        let (body, html_url, kind, data) =
            if let Some(mut row) = view.review_comments.into_iter().find(|r| r.id == id) {
                row.viewer_can_update = true;
                row.viewer_can_delete = can_delete;
                let kind = if row.line.or(row.original_line).is_some() {
                    CommentKind::Line
                } else {
                    CommentKind::FileComment
                };
                (
                    row.body.clone(),
                    row.html_url.clone(),
                    kind,
                    PostedCommentData::Inline(row),
                )
            } else if let Some(mut row) = view.comments.into_iter().find(|r| r.id == id) {
                row.viewer_can_update = true;
                row.viewer_can_delete = can_delete;
                (
                    row.body.clone(),
                    row.html_url.clone(),
                    CommentKind::Conversation,
                    PostedCommentData::Conversation(row),
                )
            } else {
                return Err(ForgeError::Decode("invalid GitLab posted note".into()));
            };
        let target = legacy.cloned().unwrap_or_else(|| CommentRef {
            subject: key.clone(),
            kind,
            id: perch_core::RemoteId::new(&note_id),
            handle: perch_core::RemoteHandle::new(&note_id),
            thread,
        });
        Ok(PostedComment {
            target,
            body,
            html_url: Some(html_url),
            subject_updated_at: None,
            data: Some(data),
        })
    }

    pub(super) async fn post_discussion(
        &self,
        key: &SubjectKey,
        body: &str,
        position: Option<&Value>,
    ) -> Result<PostedComment, ForgeError> {
        let base = self.subject_url(key)?;
        if position.is_none() && key.kind == ItemKind::PullRequest {
            // GitLab can require every resolvable MR discussion to be closed
            // before merging. Ordinary conversation and review summaries are notes.
            let note: GitLabNote = self
                .http
                .post_json(&format!("{base}/notes"), &json!({"body":body}))
                .await?;
            let id = note.id;
            return self.confirmed(
                key,
                GitLabDiscussion {
                    id: String::new(),
                    individual_note: true,
                    notes: vec![note],
                },
                id,
                None,
                true,
            );
        }
        let url = format!("{base}/discussions");
        let mut payload = json!({"body":body});
        if let Some(pos) = position {
            payload["position"] = pos.clone();
        }
        let disc: GitLabDiscussion = self.http.post_json(&url, &payload).await?;
        let id = disc
            .notes
            .first()
            .map(|n| n.id)
            .ok_or_else(|| ForgeError::Decode("GitLab posted an empty discussion".into()))?;
        self.confirmed(key, disc, id, None, true)
    }

    async fn read_thread(
        &self,
        thread: &ThreadRef,
    ) -> Result<(String, GitLabDiscussion), ForgeError> {
        let hash = thread_hash(thread)?;
        let url = format!("{}/discussions/{hash}", self.subject_url(&thread.subject)?);
        let disc: GitLabDiscussion = self.http.get_json(&url).await?;
        let root = note_number(thread.id.as_str());
        if disc.id != hash
            || disc
                .notes
                .first()
                .is_none_or(|n| root.is_some_and(|id| id != n.id))
        {
            return Err(ForgeError::Conflict(
                "GitLab discussion root changed".into(),
            ));
        }
        Ok((url, disc))
    }

    pub(super) async fn reply(
        &self,
        thread: &ThreadRef,
        body: &str,
    ) -> Result<PostedComment, ForgeError> {
        // GitLab replies omit the position. Read the root before writing so
        // a failed follow-up read never hides an already accepted reply.
        let (url, mut disc) = self.read_thread(thread).await?;
        let note: GitLabNote = self
            .http
            .post_json(&format!("{url}/notes"), &json!({"body":body}))
            .await?;
        let id = note.id;
        disc.notes.push(note);
        self.confirmed(&thread.subject, disc, id, None, true)
    }

    pub(super) async fn edit(
        &self,
        target: &CommentRef,
        body: &str,
    ) -> Result<PostedComment, ForgeError> {
        let url = self.subject_url(&target.subject)?;
        // A description is edited through `update_change_request` or
        // `update_issue`, which return what the subject keeps.
        let Some(id) = note_id(target)? else {
            return Err(ForgeError::InvalidRequest(
                "a GitLab description is edited through its subject".into(),
            ));
        };
        let mut disc = if let Some(thread) = &target.thread {
            let (_, disc) = self.read_thread(thread).await?;
            if !disc.notes.iter().any(|n| n.id == id) {
                return Err(ForgeError::Conflict(
                    "note is outside the selected GitLab discussion".into(),
                ));
            }
            disc
        } else {
            GitLabDiscussion {
                id: String::new(),
                individual_note: true,
                notes: vec![],
            }
        };
        let res = self
            .http
            .send(
                Method::PUT,
                &format!("{url}/notes/{id}"),
                Some(json!({"body":body}).to_string().as_bytes()),
                &[("content-type", "application/json")],
            )
            .await?;
        let note: GitLabNote =
            serde_json::from_slice(&res.body).map_err(|e| ForgeError::Decode(e.to_string()))?;
        if note.id != id {
            return Err(ForgeError::Decode(
                "GitLab returned a different edited note".into(),
            ));
        }
        if let Some(row) = disc.notes.iter_mut().find(|n| n.id == id) {
            *row = note;
        } else {
            disc.notes.push(note);
        }
        // Editing succeeded. GitLab can grant delete separately, so read
        // that permission independently. A failed read must not undo the receipt.
        let rights=self.graphql("query PerchEditedNoteRights($id:NoteID!){note(id:$id){userPermissions{adminNote}}}",json!({"id": format!("gid://gitlab/Note/{id}")}),None).await;
        let can_delete = rights
            .ok()
            .and_then(|v| v["note"]["userPermissions"]["adminNote"].as_bool())
            .unwrap_or(false);
        self.confirmed(
            &target.subject,
            disc,
            id,
            target.thread.is_none().then_some(target),
            can_delete,
        )
    }

    async fn request_changes(&self, key: &SubjectKey, preflight: bool) -> Result<(), ForgeError> {
        let op = "mergeRequestRequestChanges";
        // GraphQL validates skipped fields without executing their resolvers.
        // Check support before publishing any accompanying comments.
        let data = match self.graphql_or_gap("mutation PerchRequestChanges($path:ID!, $iid:String!, $preflight:Boolean!) { mergeRequestRequestChanges(input:{projectPath:$path,iid:$iid}) @skip(if:$preflight) {mergeRequest{iid} errors} }",json!({"path":key.repo.path(),"iid":key.number.to_string(),"preflight":preflight}),Some(op)).await {
            Ok(data) => data,
            // The server's schema is authoritative over the provisional
            // `ReviewFeatures::request_changes` assumed before the probe lands.
            Err(GraphqlFailure {
                gap: Some(SchemaGap::Operation),
                ..
            }) => {
                return Err(ForgeError::Unsupported(
                    "this GitLab schema does not support requesting changes",
                ))
            }
            Err(failure) => return Err(failure.error),
        };
        if preflight {
            return Ok(());
        }
        let errors = data[op]["errors"]
            .as_array()
            .ok_or_else(|| ForgeError::Decode("missing GitLab review mutation result".into()))?;
        if !errors.is_empty() {
            return Err(ForgeError::Graphql(
                errors
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("; "),
            ));
        }
        if data[op]["mergeRequest"]["iid"].as_str() != Some(&key.number.to_string()) {
            return Err(ForgeError::Decode(
                "missing reviewed GitLab merge request".into(),
            ));
        }
        Ok(())
    }

    pub(super) async fn review(
        &self,
        key: &SubjectKey,
        review: ReviewSubmission,
    ) -> Result<SubmittedReview, ForgeError> {
        let url = self.subject_url(key)?;
        if key.kind != ItemKind::PullRequest {
            return Err(invalid("review subject"));
        }
        if review.verdict == ReviewVerdict::RequestChanges
            && !self.core_features().review.request_changes
        {
            return Err(ForgeError::Unsupported(
                "this GitLab schema does not support requesting changes",
            ));
        }
        let (positions, head) = self
            .positions(
                key,
                &review.comments,
                &review.commit_sha,
                review.verdict != ReviewVerdict::Comment,
            )
            .await?;
        if review.verdict == ReviewVerdict::RequestChanges
            && (!review.comments.is_empty()
                || review.body.as_ref().is_some_and(|b| !b.trim().is_empty()))
        {
            self.request_changes(key, true).await?;
        }
        let mut result = SubmittedReview::default();
        let apply = async {
            for (draft, position) in review.comments.iter().zip(&positions) {
                result.comments.push(
                    self.post_discussion(key, &draft.body, Some(position))
                        .await?,
                );
            }
            if let Some(body) = review.body.as_deref().filter(|s| !s.trim().is_empty()) {
                result.summary = Some(self.post_discussion(key, body, None).await?);
            }
            match review.verdict {
                ReviewVerdict::Comment => Ok(()),
                ReviewVerdict::RequestChanges => self.request_changes(key, false).await,
                ReviewVerdict::Approve => {
                    self.http
                        .post_json::<_, Value>(&format!("{url}/approve"), &json!({"sha":head}))
                        .await?;
                    Ok(())
                }
            }
        }
        .await;
        match apply {
            Ok(()) => Ok(result),
            Err(error) if result.comments.is_empty() && result.summary.is_none() => Err(error),
            Err(error) => {
                result.warning = Some(error.to_string());
                Ok(result)
            }
        }
    }
}
