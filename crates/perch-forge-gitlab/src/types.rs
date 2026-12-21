//! GitLab REST API v4 payloads and conversions into `perch-core` domain models.

use jiff::Timestamp;
use perch_core::{
    Check, CheckKind, CheckRunState, CheckState, Checks, Discussion, Issue, IssueComment, ItemKind,
    Label, MergeMethods, MergeState, MergeableState, PullRequest, PullRequestOverview,
    ReactionGroup, ReactionKind, Reactions, Reason, RepoKey, Repository, ReviewComment,
    ReviewDecision, ReviewThreadState, Reviewer, SearchHit, Side, Subject, SubjectKind, Thread,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
pub struct GitLabUser {
    pub id: Option<u64>,
    pub username: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub web_url: Option<String>,
    pub organization: Option<String>,
    pub location: Option<String>,
}

pub type GitLabDiffRefs = perch_core::DiffRefs;

#[derive(Debug, Deserialize)]
pub struct GitLabMergeRequest {
    pub iid: u64,
    pub source_project_id: Option<u64>,
    pub target_project_id: Option<u64>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub work_in_progress: bool,
    #[serde(default)]
    pub web_url: String,
    #[serde(default)]
    pub sha: Option<String>,
    #[serde(default)]
    pub source_branch: String,
    #[serde(default)]
    pub target_branch: String,
    #[serde(default)]
    pub diff_refs: Option<GitLabDiffRefs>,
    #[serde(default)]
    pub author: Option<GitLabUser>,
    #[serde(default)]
    pub merged_by: Option<GitLabUser>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub merged_at: Option<String>,
    #[serde(default)]
    pub closed_at: Option<String>,
    #[serde(default)]
    pub labels: Vec<GitLabLabel>,
    pub milestone: Option<GitLabMilestone>,
    pub changes_count: Option<String>,
    #[serde(default)]
    pub assignees: Vec<GitLabUser>,
    #[serde(default)]
    pub reviewers: Vec<GitLabUser>,
    #[serde(default)]
    pub detailed_merge_status: Option<String>,
    pub merge_status: Option<String>,
    pub user: Option<GitLabMergePermissions>,
    pub allow_collaboration: Option<bool>,
    #[serde(default)]
    pub auto_merge_enabled: Option<bool>,
    #[serde(default)]
    pub merge_when_pipeline_succeeds: Option<bool>,
    #[serde(default)]
    pub has_conflicts: bool,
    #[serde(default)]
    pub user_notes_count: u32,
    #[serde(default)]
    pub references: Option<GitLabReferences>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum GitLabLabel {
    Name(String),
    Details { name: String, color: String },
}

impl From<GitLabLabel> for Label {
    fn from(label: GitLabLabel) -> Self {
        match label {
            GitLabLabel::Name(name) => Self {
                name,
                color: String::new(),
            },
            GitLabLabel::Details { name, color } => Self {
                name,
                color: color.trim_start_matches('#').to_owned(),
            },
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct GitLabMilestone {
    pub title: String,
}

#[derive(Debug, Deserialize)]
pub struct GitLabMergePermissions {
    pub can_merge: bool,
}

#[derive(Debug, Deserialize)]
pub struct GitLabReferences {
    #[serde(default)]
    pub full: String,
}

impl GitLabMergeRequest {
    pub fn into_pull_request(self, repo: &RepoKey, head_repo: Option<RepoKey>) -> PullRequest {
        let draft = self.draft || self.work_in_progress;
        let merged = self.state.eq_ignore_ascii_case("merged") || self.merged_at.is_some();
        let head_sha = self
            .sha
            .clone()
            .or_else(|| self.diff_refs.as_ref().map(|r| r.head_sha.clone()))
            .unwrap_or_default();
        let base_sha = self
            .diff_refs
            .as_ref()
            .map(|r| r.base_sha.clone())
            .unwrap_or_default();
        let (author_login, author_avatar_url) = self
            .author
            .map(|u| (u.username, u.avatar_url.unwrap_or_default()))
            .unwrap_or_default();

        PullRequest {
            number: self.iid,
            title: self.title,
            html_url: self.web_url,
            author_account: None,
            author_login,
            author_avatar_url,
            head_sha,
            diff_refs: self.diff_refs,
            head_ref: self.source_branch,
            base_sha,
            base_ref: self.target_branch,
            draft,
            merged,
            state: normalize_state(&self.state),
            repo: repo.clone(),
            head_repo,
            additions: 0,
            deletions: 0,
            changed_files: self
                .changes_count
                .as_deref()
                .and_then(|v| v.trim_end_matches('+').parse().ok())
                .unwrap_or(0),
            review_requested: !self.reviewers.is_empty(),
            checks: None,
            review_decision: None,
            updated_at: parse_ts(self.updated_at.as_deref()),
            merged_at: parse_ts(self.merged_at.as_deref()),
            merged_by: self.merged_by.map(|u| u.username),
            closed_at: parse_ts(self.closed_at.as_deref()),
            requested_reviewers: self
                .reviewers
                .into_iter()
                .map(|u| Reviewer {
                    bitbucket_account: None,
                    login: u.username,
                    avatar_url: u.avatar_url.unwrap_or_default(),
                })
                .collect(),
            milestone: self.milestone.map(|m| m.title),
            labels: self.labels.into_iter().map(Into::into).collect(),
            assignees: self.assignees.into_iter().map(|u| u.username).collect(),
        }
    }

    pub fn into_search_hit(
        self,
        host: &str,
        project: Option<&RepoKey>,
    ) -> Result<SearchHit, perch_forge::ForgeError> {
        let repo = match self
            .references
            .as_ref()
            .and_then(|r| r.full.rsplit_once('!'))
        {
            Some((path, _)) => RepoKey::new(host, path)
                .map_err(|e| perch_forge::ForgeError::Decode(e.to_string()))?,
            None => project.cloned().ok_or_else(|| {
                perch_forge::ForgeError::Decode(
                    "GitLab merge request has no repository identity".into(),
                )
            })?,
        };
        let (author_login, author_avatar_url) = self
            .author
            .map(|u| (u.username, u.avatar_url.unwrap_or_default()))
            .unwrap_or_default();
        Ok(SearchHit {
            repo,
            kind: ItemKind::PullRequest,
            number: self.iid,
            title: self.title,
            state: normalize_state(&self.state),
            state_reason: None,
            draft: self.draft || self.work_in_progress,
            merged: self.state.eq_ignore_ascii_case("merged") || self.merged_at.is_some(),
            author_login,
            author_avatar_url,
            created_at: parse_ts(self.created_at.as_deref()),
            updated_at: parse_ts(self.updated_at.as_deref()).unwrap_or(Timestamp::UNIX_EPOCH),
            html_url: self.web_url,
        })
    }
}

#[derive(Debug, Deserialize)]
pub struct GitLabApprovals {
    #[serde(default)]
    pub approved: Option<bool>,
    #[serde(default)]
    pub approvals_left: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct GitLabReviewer {
    pub review_state: Option<String>,
    pub state: Option<String>,
}

impl GitLabReviewer {
    pub(super) fn state(&self) -> Option<&str> {
        self.review_state.as_deref().or(self.state.as_deref())
    }
    pub(super) fn awaiting_review(&self) -> bool {
        matches!(
            self.state(),
            Some("unreviewed" | "review_requested" | "requested_review")
        )
    }
}

pub fn build_overview(
    mr: &GitLabMergeRequest,
    approvals: Option<&GitLabApprovals>,
    reviewers: &[GitLabReviewer],
    checks: Checks,
    can_update: bool,
) -> PullRequestOverview {
    let status = mr.detailed_merge_status.as_deref().unwrap_or("");
    let mergeable = if mr.has_conflicts || status == "conflict" {
        MergeableState::Conflicting
    } else if status == "mergeable" || mr.merge_status.as_deref() == Some("can_be_merged") {
        MergeableState::Mergeable
    } else {
        MergeableState::Unknown
    };

    let merge_state = match status {
        "mergeable" => MergeState::Clean,
        "conflict" => MergeState::Dirty,
        "draft_status" => MergeState::Draft,
        "need_rebase" => MergeState::Behind,
        "ci_must_pass"
        | "ci_still_running"
        | "requested_changes"
        | "not_approved"
        | "discussions_not_resolved"
        | "blocked_status" => MergeState::Blocked,
        _ => MergeState::Unknown,
    };

    let review_decision = if status == "requested_changes"
        || reviewers
            .iter()
            .any(|r| matches!(r.state(), Some("changes_requested" | "requested_changes")))
    {
        Some(ReviewDecision::ChangesRequested)
    } else if approvals.and_then(|a| a.approved) == Some(true) {
        Some(ReviewDecision::Approved)
    } else if approvals.and_then(|a| a.approvals_left).unwrap_or(0) > 0
        || reviewers.iter().any(GitLabReviewer::awaiting_review)
        || (reviewers.is_empty() && !mr.reviewers.is_empty())
    {
        Some(ReviewDecision::ReviewRequested)
    } else {
        None
    };

    PullRequestOverview {
        head_sha: mr
            .sha
            .clone()
            .or_else(|| mr.diff_refs.as_ref().map(|r| r.head_sha.clone()))
            .unwrap_or_default(),
        mergeable,
        merge_state,
        allowed_merge_methods: MergeMethods {
            merge: true,
            squash: true,
            rebase: false,
        },
        auto_merge_allowed: Some(true),
        auto_merge_enabled: mr
            .auto_merge_enabled
            .or(mr.merge_when_pipeline_succeeds)
            .unwrap_or(false),
        review_decision,
        viewer_can_merge_as_admin: false,
        viewer_can_merge: Some(mr.user.as_ref().is_some_and(|user| user.can_merge)),
        viewer_can_update_change: Some(can_update),
        viewer_permission: None,
        squash_message: perch_core::CommitMessage::default(),
        merge_message: perch_core::CommitMessage::default(),
        cross_repository: matches!((mr.source_project_id, mr.target_project_id), (Some(source), Some(target)) if source != target),
        maintainer_can_modify: mr.allow_collaboration.unwrap_or(false),
        checks,
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct GitLabDiscussion {
    pub id: String,
    #[serde(default)]
    pub individual_note: bool,
    #[serde(default)]
    pub notes: Vec<GitLabNote>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct GitLabNote {
    pub id: u64,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub author: Option<GitLabUser>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub system: bool,
    #[serde(default)]
    pub resolvable: bool,
    #[serde(default)]
    pub resolved: bool,
    #[serde(default)]
    pub position: Option<GitLabPosition>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GitLabPosition {
    #[serde(default)]
    pub position_type: Option<String>,
    #[serde(default)]
    pub head_sha: Option<String>,
    #[serde(default)]
    pub old_path: Option<String>,
    #[serde(default)]
    pub new_path: Option<String>,
    #[serde(default)]
    pub old_line: Option<u64>,
    #[serde(default)]
    pub new_line: Option<u64>,
    #[serde(default)]
    pub line_range: Option<GitLabLineRange>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GitLabLineRange {
    #[serde(default)]
    pub start: Option<GitLabLinePoint>,
    #[serde(default)]
    pub end: Option<GitLabLinePoint>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GitLabLinePoint {
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub old_line: Option<u64>,
    #[serde(default)]
    pub new_line: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct GitLabDraftNote {
    pub id: u64,
    #[serde(default)]
    pub author_id: Option<u64>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub position: Option<GitLabPosition>,
}

#[derive(Debug, Deserialize)]
pub struct GitLabDescription {
    pub iid: u64,
    pub description: Option<String>,
    pub created_at: Option<String>,
    #[serde(default)]
    pub web_url: String,
}

pub(crate) fn build_discussion(
    key: &perch_core::SubjectKey,
    subject: GitLabDescription,
    discussions: Vec<GitLabDiscussion>,
    metadata: &super::discussion::Metadata,
) -> Discussion {
    use perch_core::{PullEvent, PullEventKind, RemoteHandle, RemoteId};
    let body_id = format!(
        "gl:{}:{}",
        if key.kind == ItemKind::Issue {
            "issue"
        } else {
            "mr"
        },
        key.number
    );
    let mut discussion = Discussion {
        remote_id: Some(RemoteId::new(&body_id)),
        handle: Some(RemoteHandle::new(&body_id)),
        body: subject.description.unwrap_or_default(),
        opened_at: parse_ts(subject.created_at.as_deref()),
        viewer_can_update: metadata.update,
        reactions: metadata.reactions.clone(),
        ..Default::default()
    };
    for disc in discussions {
        let root = disc.notes.iter().find(|n| !n.system);
        let root_id = root.map(|n| n.id);
        let root_position = root.and_then(|n| n.position.clone());
        if let Some(root) = root.filter(|root| root.resolvable) {
            let note_ids = if root_position.is_none() {
                disc.notes
                    .iter()
                    .filter(|n| !n.system && n.position.is_none())
                    .map(|n| n.id)
                    .collect()
            } else {
                Vec::new()
            };
            discussion.review_threads.push(ReviewThreadState {
                remote_id: Some(RemoteId::new(format!("gl:note:{}", root.id))),
                handle: Some(RemoteHandle::new(format!("gl:disc:{}", disc.id))),
                root_comment_id: root.id,
                note_ids,
                resolved: root.resolved,
                outdated: false,
                can_resolve: metadata.notes.get(&root.id).is_some_and(|m| m.resolve),
            });
        }
        for note in disc.notes {
            let (user, avatar) = note
                .author
                .map(|u| (u.username, u.avatar_url.unwrap_or_default()))
                .unwrap_or_default();
            let created_at = parse_ts(note.created_at.as_deref()).unwrap_or(Timestamp::UNIX_EPOCH);
            if note.system {
                discussion.events.push(PullEvent::new(
                    PullEventKind::SystemNote { body: note.body },
                    created_at,
                    user,
                ));
                continue;
            }
            let node_id = format!("gl:note:{}", note.id);
            let meta = metadata.notes.get(&note.id);
            let reactions = meta.map(|m| m.reactions.clone()).unwrap_or_default();
            let can_admin = meta.is_some_and(|m| m.admin);
            let html_url = if subject.web_url.is_empty() {
                String::new()
            } else {
                format!("{}#note_{}", subject.web_url, note.id)
            };
            let updated_at = parse_ts(note.updated_at.as_deref());
            let pos = note.position.or_else(|| root_position.clone());
            if let Some(pos) = pos {
                let side = if pos.new_line.is_none() && pos.old_line.is_some() {
                    Side::Left
                } else {
                    Side::Right
                };
                let line = if side == Side::Left {
                    pos.old_line
                } else {
                    pos.new_line
                };
                let start = pos
                    .line_range
                    .as_ref()
                    .and_then(|range| range.start.as_ref());
                let start_side = start.map(|point| {
                    if point.kind.as_deref() == Some("old") || point.new_line.is_none() {
                        Side::Left
                    } else {
                        Side::Right
                    }
                });
                let start_line = start.and_then(|p| {
                    if start_side == Some(Side::Left) {
                        p.old_line
                    } else {
                        p.new_line
                    }
                });
                let path = pos.new_path.or(pos.old_path).unwrap_or_default();
                let head_sha = pos.head_sha.unwrap_or_default();
                discussion.review_comments.push(ReviewComment {
                    id: note.id,
                    remote_id: Some(RemoteId::new(&node_id)),
                    handle: Some(RemoteHandle::new(&node_id)),
                    reply_handle: None,
                    in_reply_to_id: root_id.filter(|id| *id != note.id),
                    pull_request_review_id: None,
                    path,
                    line,
                    original_line: line,
                    start_line,
                    original_start_line: start_line,
                    side,
                    start_side,
                    commit_id: head_sha.clone(),
                    original_commit_id: head_sha,
                    user,
                    user_avatar_url: avatar,
                    body: note.body,
                    diff_hunk: String::new(),
                    created_at,
                    updated_at,
                    html_url,
                    reactions,
                    viewer_can_update: can_admin,
                    viewer_can_delete: can_admin,
                });
            } else {
                discussion.comments.push(IssueComment {
                    id: note.id,
                    remote_id: Some(RemoteId::new(&node_id)),
                    handle: Some(RemoteHandle::new(&node_id)),
                    user,
                    user_avatar_url: avatar,
                    body: note.body,
                    created_at,
                    updated_at,
                    html_url,
                    reactions,
                    viewer_can_update: can_admin,
                    viewer_can_delete: can_admin,
                });
            }
        }
    }
    discussion
}

#[derive(Debug, Deserialize)]
pub struct GitLabTodo {
    pub id: u64,
    #[serde(default)]
    pub action_name: String,
    #[serde(default)]
    pub target_type: String,
    #[serde(default)]
    pub target_url: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub project: Option<GitLabProject>,
    #[serde(default)]
    pub target: Option<GitLabTodoTarget>,
}

#[derive(Debug, Deserialize)]
pub struct GitLabProject {
    pub id: Option<u64>,
    #[serde(default)]
    pub path_with_namespace: String,
}

#[derive(Debug, Deserialize)]
pub struct GitLabTodoTarget {
    pub state: Option<String>,
    pub author: Option<GitLabUser>,
    pub merged_by: Option<GitLabUser>,
    pub closed_by: Option<GitLabUser>,
    pub merged_at: Option<String>,
    pub closed_at: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub reviewers: Vec<GitLabUser>,
    #[serde(default)]
    pub iid: Option<u64>,
    #[serde(default)]
    pub title: Option<String>,
}

impl GitLabTodo {
    pub fn item_kind(&self) -> Option<ItemKind> {
        match self.target_type.as_str() {
            "Issue" | "WorkItem" => Some(ItemKind::Issue),
            "MergeRequest" => Some(ItemKind::PullRequest),
            _ => None,
        }
    }

    pub fn target_iid(&self) -> Option<u64> {
        self.target.as_ref()?.iid.filter(|id| *id > 0)
    }

    pub fn into_thread(self, host: &str) -> Result<Thread, perch_forge::ForgeError> {
        let kind = match self.target_type.as_str() {
            "MergeRequest" => SubjectKind::PullRequest,
            "Issue" | "WorkItem" => SubjectKind::Issue,
            other => SubjectKind::Other(other.to_string()),
        };
        let reason = match self.action_name.as_str() {
            "assigned" => Reason::Assign,
            "mentioned" | "directly_addressed" => Reason::Mention,
            "review_requested" => Reason::ReviewRequested,
            "build_failed" | "unmergeable" => Reason::CiActivity,
            other => Reason::Other(other.to_string()),
        };
        let updated_at = parse_ts(self.updated_at.as_deref().or(self.created_at.as_deref()))
            .unwrap_or(Timestamp::UNIX_EPOCH);
        let subject_snapshot = self.target.as_ref().and_then(|target| {
            use perch_core::{SubjectSnapshot, SubjectState};
            let state = match (self.item_kind()?, target.state.as_deref()?) {
                (ItemKind::Issue, "opened" | "open") => SubjectState::IssueOpen,
                (ItemKind::Issue, "closed") => SubjectState::IssueClosed,
                (ItemKind::PullRequest, "merged") => SubjectState::PrMerged,
                (ItemKind::PullRequest, "closed") => SubjectState::PrClosed,
                (ItemKind::PullRequest, "opened" | "open") if target.draft => SubjectState::PrDraft,
                (ItemKind::PullRequest, "opened" | "open") => SubjectState::PrOpen,
                _ => return None,
            };
            let (author_login, author_avatar_url) = target
                .author
                .as_ref()
                .map(|u| (u.username.clone(), u.avatar_url.clone().unwrap_or_default()))
                .unwrap_or_default();
            Some(SubjectSnapshot {
                author_account: None,
                author_login,
                author_avatar_url,
                state,
                churn: None,
                review_requested: !target.reviewers.is_empty(),
                participants: None,
                closed_at: parse_ts(target.merged_at.as_deref().or(target.closed_at.as_deref())),
                closed_by: target
                    .merged_by
                    .as_ref()
                    .or(target.closed_by.as_ref())
                    .map(|u| u.username.clone()),
                at: updated_at,
            })
        });
        let path = self
            .project
            .ok_or_else(|| perch_forge::ForgeError::Decode("GitLab to-do has no project".into()))?
            .path_with_namespace;
        let key = RepoKey::new(host, &path)
            .map_err(|e| perch_forge::ForgeError::Decode(e.to_string()))?;
        let title = self
            .target
            .as_ref()
            .and_then(|t| t.title.clone())
            .unwrap_or_else(|| self.body.clone());
        let subject_url = (!self.target_url.is_empty()).then(|| {
            self.target_url
                .split(['#', '?'])
                .next()
                .unwrap_or_default()
                .trim_end_matches('/')
                .to_owned()
        });

        Ok(Thread {
            id: format!("gl:todo:{}", self.id),
            forge: None,
            unread: self.state.eq_ignore_ascii_case("pending"),
            local_unread: false,
            local_read: false,
            restored_at: None,
            pinned_at: None,
            reason,
            updated_at,
            last_read_at: None,
            subject: Subject {
                title,
                url: subject_url,
                latest_comment_url: None,
                kind,
            },
            check_verdict: None,
            repository: Repository {
                key,
                owner_avatar_url: String::new(),
            },
            subject_snapshot,
            run_snapshot: None,
            snoozed_until: None,
        })
    }
}

#[derive(Debug, Deserialize)]
pub struct GitLabPipeline {
    pub id: u64,
    pub project_id: Option<u64>,
    pub sha: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub web_url: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct GitLabJob {
    pub id: Option<u64>,
    pub name: String,
    #[serde(default)]
    pub allow_failure: bool,
    pub downstream_pipeline: Option<GitLabPipeline>,
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub web_url: Option<String>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub finished_at: Option<String>,
}

pub fn build_checks(pipeline: Option<GitLabPipeline>, jobs: Vec<GitLabJob>) -> Checks {
    let pipeline_url = pipeline
        .as_ref()
        .and_then(|p| p.web_url.as_deref())
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_owned);
    let runs: Vec<Check> = jobs
        .into_iter()
        .map(|j| {
            let child = j.downstream_pipeline;
            let status = child
                .as_ref()
                .map(|p| p.status.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&j.status);
            let state = match status {
                "failed" | "manual" | "canceled" if j.allow_failure => CheckRunState::Neutral,
                "success" => CheckRunState::Success,
                "failed" => CheckRunState::Failure,
                "canceled" => CheckRunState::Cancelled,
                "skipped" => CheckRunState::Skipped,
                "running" | "pending" | "created" | "waiting_for_resource" | "preparing" => {
                    CheckRunState::Pending
                }
                "manual" => CheckRunState::ActionRequired,
                _ => CheckRunState::Unknown,
            };
            Check {
                name: j.name,
                workflow: j.stage,
                event: None,
                state,
                kind: CheckKind::CheckRun,
                description: (j.allow_failure && state == CheckRunState::Neutral)
                    .then(|| "Allowed to fail".to_owned()),
                url: child
                    .and_then(|p| p.web_url)
                    .or(j.web_url)
                    .map(|u| u.trim().to_owned())
                    .filter(|u| !u.is_empty()),
                started_at: parse_ts(j.started_at.as_deref()),
                completed_at: parse_ts(j.finished_at.as_deref()),
            }
        })
        .collect();

    let selected_failing = runs
        .iter()
        .find(|r| r.state.is_failing() && r.url.is_some())
        .or_else(|| runs.iter().find(|r| r.state.is_failing()));
    let state = match pipeline.as_ref().map(|p| p.status.as_str()) {
        Some("success") => CheckState::Passing,
        Some("failed") => CheckState::Failing {
            workflow: selected_failing
                .map(|r| r.name.clone())
                .unwrap_or_else(|| "pipeline".into()),
        },
        Some("running" | "pending" | "created" | "preparing" | "waiting_for_resource") => {
            CheckState::Running
        }
        _ => CheckState::Unknown,
    };

    let preferred_run_url = match &state {
        CheckState::Failing { .. } => selected_failing.and_then(|check| check.url.clone()),
        CheckState::Running => runs
            .iter()
            .find(|check| check.state.is_pending() && check.url.is_some())
            .and_then(|check| check.url.clone()),
        CheckState::Passing | CheckState::Unknown => None,
    };

    let url = pipeline_url.or(preferred_run_url);

    Checks { state, url, runs }
}

#[derive(Debug, Deserialize)]
pub struct GitLabIssue {
    pub references: Option<GitLabReferences>,
    pub iid: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub web_url: String,
    #[serde(default)]
    pub author: Option<GitLabUser>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub assignees: Vec<GitLabUser>,
    #[serde(default)]
    pub user_notes_count: u32,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub closed_at: Option<String>,
}

impl GitLabIssue {
    pub fn into_search_hit(
        self,
        host: &str,
        project: Option<&RepoKey>,
    ) -> Result<SearchHit, perch_forge::ForgeError> {
        let repo = match self
            .references
            .as_ref()
            .and_then(|r| r.full.rsplit_once('#'))
        {
            Some((path, _)) => RepoKey::new(host, path)
                .map_err(|e| perch_forge::ForgeError::Decode(e.to_string()))?,
            None => project.cloned().ok_or_else(|| {
                perch_forge::ForgeError::Decode("GitLab issue has no repository identity".into())
            })?,
        };
        let (author_login, author_avatar_url) = self
            .author
            .map(|u| (u.username, u.avatar_url.unwrap_or_default()))
            .unwrap_or_default();
        Ok(SearchHit {
            repo,
            kind: ItemKind::Issue,
            number: self.iid,
            title: self.title,
            state: normalize_state(&self.state),
            state_reason: None,
            draft: false,
            merged: false,
            author_login,
            author_avatar_url,
            created_at: parse_ts(self.created_at.as_deref()),
            updated_at: parse_ts(self.updated_at.as_deref()).unwrap_or(Timestamp::UNIX_EPOCH),
            html_url: self.web_url,
        })
    }

    pub fn into_issue(self, repo: &RepoKey) -> Issue {
        let (author_login, author_avatar_url) = self
            .author
            .map(|u| (u.username, u.avatar_url.unwrap_or_default()))
            .unwrap_or_default();
        // The description's `RemoteId` and handle are both `gl:issue:<iid>`,
        // as the issue's discussion names it.
        let body_id = format!("gl:issue:{}", self.iid);
        Issue {
            number: self.iid,
            remote_id: Some(perch_core::RemoteId::new(&body_id)),
            handle: Some(perch_core::RemoteHandle::new(body_id)),
            html_url: (!self.web_url.trim().is_empty()).then_some(self.web_url),
            title: self.title,
            body: self.description.unwrap_or_default(),
            author_login,
            author_avatar_url,
            state: normalize_state(&self.state),
            state_reason: None,
            repo: repo.clone(),
            labels: self
                .labels
                .into_iter()
                .map(|name| Label {
                    name,
                    color: String::new(),
                })
                .collect(),
            assignees: self.assignees.into_iter().map(|u| u.username).collect(),
            comments: self.user_notes_count,
            created_at: parse_ts(self.created_at.as_deref()),
            updated_at: parse_ts(self.updated_at.as_deref()).unwrap_or_else(Timestamp::now),
            reactions: Reactions::default(),
            viewer_can_update: false,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct GitLabAwardEmoji {
    #[serde(default)]
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub user: Option<GitLabUser>,
}

pub fn reaction_to_gitlab_emoji(kind: ReactionKind) -> &'static str {
    match kind {
        ReactionKind::ThumbsUp => "thumbsup",
        ReactionKind::ThumbsDown => "thumbsdown",
        ReactionKind::Laugh => "smile",
        ReactionKind::Hooray => "tada",
        ReactionKind::Confused => "confused",
        ReactionKind::Heart => "heart",
        ReactionKind::Rocket => "rocket",
        ReactionKind::Eyes => "eyes",
    }
}

pub fn gitlab_emoji_to_reaction(name: &str) -> Option<ReactionKind> {
    match name {
        "thumbsup" | "+1" => Some(ReactionKind::ThumbsUp),
        "thumbsdown" | "-1" => Some(ReactionKind::ThumbsDown),
        "smile" | "laughing" => Some(ReactionKind::Laugh),
        "tada" | "hooray" => Some(ReactionKind::Hooray),
        "confused" => Some(ReactionKind::Confused),
        "heart" => Some(ReactionKind::Heart),
        "rocket" => Some(ReactionKind::Rocket),
        "eyes" => Some(ReactionKind::Eyes),
        _ => None,
    }
}

pub fn build_reactions(awards: Vec<GitLabAwardEmoji>, viewer: Option<&str>) -> Reactions {
    let mut groups: Vec<ReactionGroup> = Vec::new();
    for award in awards {
        let Some(kind) = gitlab_emoji_to_reaction(&award.name) else {
            continue;
        };
        let login = award.user.map(|u| u.username).unwrap_or_default();
        let is_viewer = viewer.is_some_and(|v| v.eq_ignore_ascii_case(&login));
        if let Some(group) = groups.iter_mut().find(|g| g.kind == kind) {
            group.count += 1;
            if is_viewer {
                group.viewer_reacted = true;
            }
            if !login.is_empty() && !group.reactors.contains(&login) {
                group.reactors.push(login);
            }
        } else {
            groups.push(ReactionGroup {
                kind,
                count: 1,
                viewer_reacted: is_viewer,
                reactors: if login.is_empty() {
                    Vec::new()
                } else {
                    vec![login]
                },
            });
        }
    }
    Reactions { groups }
}

#[derive(Debug, Deserialize)]
pub struct GitLabRepoFile {
    pub content: String,
    #[serde(default)]
    pub encoding: String,
}

fn normalize_state(state: &str) -> String {
    match state.to_ascii_lowercase().as_str() {
        "opened" | "open" => "open".into(),
        "merged" => "closed".into(),
        "closed" => "closed".into(),
        other => other.to_string(),
    }
}

pub(super) fn parse_ts(raw: Option<&str>) -> Option<Timestamp> {
    raw.and_then(|s| s.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_checks_populates_url_from_pipeline_or_preferred_job() {
        let make_jobs = || {
            vec![
                GitLabJob {
                    id: None,
                    name: "no-url-fail".into(),
                    allow_failure: false,
                    downstream_pipeline: None,
                    stage: Some("lint".into()),
                    status: "failed".into(),
                    web_url: Some("   ".into()),
                    started_at: None,
                    finished_at: None,
                },
                GitLabJob {
                    id: None,
                    name: "test".into(),
                    allow_failure: false,
                    downstream_pipeline: None,
                    stage: Some("test".into()),
                    status: "failed".into(),
                    web_url: Some("https://gitlab.example/group/repo/-/jobs/55".into()),
                    started_at: None,
                    finished_at: None,
                },
            ]
        };
        let pipeline = GitLabPipeline {
            id: 10,
            project_id: Some(1),
            sha: None,
            status: "failed".into(),
            web_url: Some("https://gitlab.example/group/repo/-/pipelines/10".into()),
        };
        let checks = build_checks(Some(pipeline), make_jobs());
        assert_eq!(
            checks.state,
            CheckState::Failing {
                workflow: "test".into()
            }
        );
        assert_eq!(
            checks.url.as_deref(),
            Some("https://gitlab.example/group/repo/-/pipelines/10")
        );

        let pipeline_without_url = GitLabPipeline {
            id: 11,
            project_id: Some(1),
            sha: None,
            status: "failed".into(),
            web_url: Some("  ".into()),
        };
        let fallback = build_checks(Some(pipeline_without_url), make_jobs());
        assert_eq!(
            fallback.state,
            CheckState::Failing {
                workflow: "test".into()
            }
        );
        assert_eq!(
            fallback.url.as_deref(),
            Some("https://gitlab.example/group/repo/-/jobs/55")
        );

        let passing_without_url = GitLabPipeline {
            id: 12,
            project_id: Some(1),
            sha: None,
            status: "success".into(),
            web_url: None,
        };
        let passing = build_checks(
            Some(passing_without_url),
            vec![GitLabJob {
                id: None,
                name: "ok".into(),
                allow_failure: false,
                downstream_pipeline: None,
                stage: Some("test".into()),
                status: "success".into(),
                web_url: Some("https://gitlab.example/group/repo/-/jobs/77".into()),
                started_at: None,
                finished_at: None,
            }],
        );
        assert_eq!(passing.state, CheckState::Passing);
        assert!(passing.url.is_none());
    }
}
