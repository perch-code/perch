//! Metadata shared by the review header, sidebar and link previews.
use futures_util::{stream, StreamExt, TryStreamExt};
use perch_core::{
    Check, CheckKind, CheckRunState, CheckState, Checks, ItemKind, Participant, PullRequest,
    PullRequestOverview, RepoKey, RepositoryPermission, SubjectKey,
};
use perch_forge::preview::{
    excerpt, slice_lines, Preview, Target, EXCERPT_CHARS, PREVIEW_CODE_LINES,
};
use perch_forge::{BoxFuture, ForgeError, ParticipantForge, SubjectParticipants};
use serde::Deserialize;

use crate::types::{parse_ts, GitLabUser};
use crate::url::{encode_file_path, encode_project_path};
use crate::GitLabForge;

#[derive(Deserialize, Default)]
pub(super) struct Project {
    description: Option<String>,
    visibility: Option<String>,
    #[serde(default)]
    star_count: u32,
    #[serde(default)]
    archived: bool,
    merge_method: Option<String>,
    squash_option: Option<String>,
    permissions: Option<ProjectPermissions>,
}

#[derive(Deserialize)]
struct ProjectPermissions {
    project_access: Option<Access>,
    group_access: Option<Access>,
}

#[derive(Deserialize)]
struct Access {
    access_level: u32,
}

impl Project {
    pub(super) fn configure_overview(&self, overview: &mut PullRequestOverview) {
        overview.viewer_permission = self
            .permissions
            .as_ref()
            .and_then(|p| {
                p.group_access
                    .iter()
                    .chain(&p.project_access)
                    .map(|a| a.access_level)
                    .max()
            })
            .map(|level| match level {
                50.. => RepositoryPermission::Admin,
                40..50 => RepositoryPermission::Maintain,
                30..40 => RepositoryPermission::Write,
                10..30 => RepositoryPermission::Read,
                _ => RepositoryPermission::Unknown,
            });
        // GitLab performs the project's configured merge (including FF-only).
        // Squashing is the only per-request strategy change it accepts.
        let known = matches!(
            self.merge_method.as_deref(),
            None | Some("merge" | "rebase_merge" | "ff")
        );
        overview.allowed_merge_methods.merge =
            known && self.squash_option.as_deref() != Some("always");
        overview.allowed_merge_methods.squash =
            known && self.squash_option.as_deref() != Some("never");
    }
}

#[derive(Deserialize)]
struct Commit {
    id: String,
    short_id: String,
    title: String,
    message: String,
    author_name: String,
    committed_date: Option<String>,
    stats: Option<DiffStats>,
}
#[derive(Deserialize)]
struct DiffStats {
    additions: u32,
    deletions: u32,
}

#[derive(Deserialize)]
pub(super) struct CommitStatus {
    id: Option<u64>,
    name: String,
    status: String,
    #[serde(default)]
    allow_failure: bool,
    description: Option<String>,
    target_url: Option<String>,
    started_at: Option<String>,
    finished_at: Option<String>,
    sha: Option<String>,
    pub(super) pipeline_id: Option<u64>,
}

pub(super) fn add_statuses(
    checks: &mut Checks,
    mut statuses: Vec<CommitStatus>,
    pipeline: Option<u64>,
    head: &str,
    mut job_ids: std::collections::HashSet<u64>,
) {
    let mut names: std::collections::HashSet<_> =
        checks.runs.iter().map(|c| c.name.clone()).collect();
    statuses.sort_by_key(|s| std::cmp::Reverse(s.id));
    for mut s in statuses {
        if s.sha
            .as_deref()
            .is_some_and(|sha| !sha.eq_ignore_ascii_case(head))
            || pipeline
                .zip(s.pipeline_id)
                .is_some_and(|(wanted, actual)| wanted != actual)
            || s.id.is_some_and(|id| !job_ids.insert(id))
            || !names.insert(s.name.clone())
        {
            continue;
        }
        s.target_url = s.target_url.filter(|url| !url.trim().is_empty());
        let state = match s.status.as_str() {
            "failed" | "canceled" if s.allow_failure => CheckRunState::Neutral,
            "failed" => CheckRunState::Failure,
            "canceled" => CheckRunState::Cancelled,
            "pending" | "running" | "created" => CheckRunState::Pending,
            "success" => CheckRunState::Success,
            "skipped" => CheckRunState::Skipped,
            _ => CheckRunState::Unknown,
        };
        if !matches!(checks.state, CheckState::Failing { .. }) {
            if state.is_failing() {
                checks.state = CheckState::Failing {
                    workflow: s.name.clone(),
                };
                if s.target_url.is_some() {
                    checks.url.clone_from(&s.target_url);
                }
            } else if state.is_pending() {
                if !matches!(checks.state, CheckState::Running) || checks.url.is_none() {
                    if let Some(url) = &s.target_url {
                        checks.url = Some(url.clone());
                    }
                }
                checks.state = CheckState::Running;
            }
        }
        checks.runs.push(Check {
            name: s.name,
            workflow: None,
            event: None,
            description: s.description,
            url: s.target_url,
            started_at: parse_ts(s.started_at.as_deref()),
            completed_at: parse_ts(s.finished_at.as_deref()),
            state,
            kind: CheckKind::StatusContext,
        });
    }
    // A green standalone status can establish a result when there is no
    // pipeline. It cannot turn a cancelled or manual pipeline green.
    if pipeline.is_none()
        && matches!(checks.state, CheckState::Unknown)
        && checks
            .runs
            .iter()
            .any(|r| r.state == CheckRunState::Success)
        && checks.runs.iter().all(|r| r.state.is_passing())
    {
        checks.state = CheckState::Passing;
    }
}

impl GitLabForge {
    pub(super) async fn enrich_pull(
        &self,
        mut pull: PullRequest,
    ) -> Result<PullRequest, ForgeError> {
        if pull.head_sha.is_empty() && pull.requested_reviewers.is_empty() {
            return Ok(pull);
        }
        if !pull.requested_reviewers.is_empty() {
            let url = self.project_url(
                &pull.repo,
                &format!("/merge_requests/{}/reviewers", pull.number),
            )?;
            if let Ok(reviewers) = self.all_pages::<crate::types::GitLabReviewer>(&url).await {
                if !reviewers.is_empty() {
                    pull.review_requested = reviewers.iter().any(|r| r.awaiting_review());
                }
            }
        }
        let query = "query PerchMergeStats($path:ID!, $iid:String!) {
            project(fullPath:$path) { mergeRequest(iid:$iid) {
                diffHeadSha diffStatsSummary { additions deletions fileCount }
                labels(first:100) { nodes { title color } }
            } }
        }";
        let Ok(data) = self
            .graphql_or_gap(
                query,
                serde_json::json!({"path":pull.repo.path(),"iid":pull.number.to_string()}),
                Some("diffStatsSummary"),
            )
            .await
        else {
            // REST confirmed the MR, including successful lifecycle writes. Statistics
            // and label colors may be unavailable independently of that result.
            return Ok(pull);
        };
        let mr = &data["project"]["mergeRequest"];
        if let Some(nodes) = mr["labels"]["nodes"].as_array() {
            for node in nodes {
                if let (Some(title), Some(color)) = (node["title"].as_str(), node["color"].as_str())
                {
                    if let Some(label) = pull.labels.iter_mut().find(|label| label.name == title) {
                        label.color = color.trim_start_matches('#').to_owned();
                    }
                }
            }
        }
        if mr["diffHeadSha"].as_str() == Some(&pull.head_sha) && !mr["diffStatsSummary"].is_null() {
            let stats = &mr["diffStatsSummary"];
            let number = |name: &str| stats[name].as_u64().and_then(|n| u32::try_from(n).ok());
            if let (Some(added), Some(deleted)) = (number("additions"), number("deletions")) {
                pull.additions = added;
                pull.deletions = deleted;
                if let Some(files) = number("fileCount") {
                    pull.changed_files = files;
                }
            }
        }
        Ok(pull)
    }

    pub(super) async fn preview_resource(
        &self,
        target: &Target,
    ) -> Result<Option<Preview>, ForgeError> {
        let repo = target.repo();
        let preview = match target {
            Target::Commit { sha, .. } => {
                let url = self.project_url(
                    repo,
                    &format!(
                        "/repository/commits/{}?stats=true",
                        encode_project_path(sha)
                    ),
                )?;
                let commit: Commit = self.http.get_json(&url).await?;
                let (_, body) = commit.message.split_once('\n').unwrap_or(("", ""));
                Preview::Commit {
                    repo: repo.to_string(),
                    sha: commit.id,
                    short_sha: commit.short_id,
                    subject: commit.title,
                    body_excerpt: excerpt(body, EXCERPT_CHARS),
                    author_name: commit.author_name,
                    author_login: String::new(),
                    author_avatar_url: String::new(),
                    committed_at: parse_ts(commit.committed_date.as_deref()),
                    additions: commit.stats.as_ref().map(|s| s.additions),
                    deletions: commit.stats.map(|s| s.deletions),
                    changed_files: None,
                }
            }
            Target::Repository { .. } => {
                let project: Project = self.http.get_json(&self.project_url(repo, "")?).await?;
                Preview::Repository {
                    repo: repo.to_string(),
                    description: project.description.unwrap_or_default(),
                    language: None,
                    stars: project.star_count,
                    is_private: project.visibility.as_deref() != Some("public"),
                    is_archived: project.archived,
                }
            }
            Target::Blob {
                rev,
                path,
                line,
                end_line,
                ..
            } => {
                if !safe_blob_path(path) || rev.is_empty() || rev.chars().any(char::is_control) {
                    return Err(ForgeError::InvalidRequest(
                        "invalid GitLab blob path or revision".into(),
                    ));
                }
                let url = self.project_url(
                    repo,
                    &format!(
                        "/repository/files/{}/raw?ref={}",
                        encode_file_path(path),
                        encode_project_path(rev)
                    ),
                )?;
                let (bytes, truncated) = self.http.get_file_prefix(&url, 256 * 1024).await?;
                let text = match std::str::from_utf8(&bytes) {
                    Ok(text) => Some(text),
                    Err(e) if truncated && e.error_len().is_none() => {
                        std::str::from_utf8(&bytes[..e.valid_up_to()]).ok()
                    }
                    Err(_) => None,
                }
                .filter(|s| !s.contains('\0'));
                let text_lines = text.unwrap_or("");
                let available = text_lines.lines().count();
                let line = line.filter(|&n| !truncated || n <= available);
                let (start_line, focus_start, focus_end, mut lines, total_lines) =
                    slice_lines(text_lines, line, *end_line, PREVIEW_CODE_LINES);
                for snippet in &mut lines {
                    if let Some((end, _)) = snippet.char_indices().nth(1024) {
                        snippet.truncate(end);
                        snippet.push('…');
                    }
                }
                Preview::Blob {
                    repo: repo.to_string(),
                    rev: rev.clone(),
                    path: path.clone(),
                    start_line,
                    focus_start,
                    focus_end,
                    lines,
                    total_lines,
                    binary: text.is_none(),
                    truncated,
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(preview))
    }
}

fn safe_blob_path(path: &str) -> bool {
    let mut decoded = std::borrow::Cow::Borrowed(path);
    loop {
        if decoded.contains('\\')
            || decoded.chars().any(char::is_control)
            || decoded
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
        {
            return false;
        }
        let Ok(next) = percent_encoding::percent_decode_str(&decoded).decode_utf8() else {
            return false;
        };
        if next == decoded {
            return true;
        }
        decoded = std::borrow::Cow::Owned(next.into_owned());
    }
}

impl ParticipantForge for GitLabForge {
    fn fetch_participants<'a>(
        &'a self,
        subjects: &'a [(RepoKey, ItemKind, u64)],
    ) -> BoxFuture<'a, Result<SubjectParticipants, ForgeError>> {
        Box::pin(self.consistent_read(move |_| async move {
            let mut requests = Vec::with_capacity(subjects.len());
            for (repo, kind, number) in subjects {
                let subject = SubjectKey::new(repo.clone(), *kind, *number);
                let url = format!(
                    "{}/participants?per_page=3&page=1",
                    self.subject_url(&subject)?
                );
                requests.push(async move {
                    let users = match self
                        .http
                        .get_json::<Vec<GitLabUser>>(&url)
                        .await
                        .map_err(ForgeError::from)
                    {
                        Err(ForgeError::NotFound(_) | ForgeError::Forbidden(_)) => Vec::new(),
                        result => result?,
                    };
                    let participants = users
                        .into_iter()
                        .take(3)
                        .map(|user| Participant {
                            login: user.username,
                            avatar_url: user.avatar_url.unwrap_or_default(),
                        })
                        .collect();
                    Ok::<_, ForgeError>((
                        (subject.repo, subject.kind, subject.number),
                        participants,
                    ))
                });
            }
            stream::iter(requests).buffered(4).try_collect().await
        }))
    }
}
