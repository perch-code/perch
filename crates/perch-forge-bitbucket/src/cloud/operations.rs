//! Bitbucket Cloud pull request, account and repository operations.
use super::*;
use perch_core::{MergeMethod, MergeResult, Participant, PullEventKind};
use perch_forge::{
    preview::{excerpt, slice_lines, Preview, Target, EXCERPT_CHARS, PREVIEW_CODE_LINES},
    MergeOptions,
};
use serde_json::{json, Value};
use std::collections::HashSet;

fn cloud_update_summary(update: &Value) -> Option<String> {
    let changes = update.get("changes").and_then(Value::as_object)?;
    let mut parts = Vec::new();
    if changes.contains_key("title") {
        parts.push("Changed the title");
    }
    if changes.contains_key("description") {
        parts.push("Edited the description");
    }
    if changes.contains_key("reviewers") {
        parts.push("Updated reviewers");
    }
    if changes.contains_key("draft") {
        if update["draft"].as_bool() == Some(true) {
            parts.push("Marked as draft");
        } else {
            parts.push("Marked ready for review");
        }
    }
    if changes.contains_key("source") {
        parts.push("Pushed new commits");
    }
    if changes.contains_key("destination") {
        parts.push("Changed the target branch");
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

fn segment(raw: &str) -> Result<String, ForgeError> {
    if raw.is_empty() || matches!(raw, "." | "..") || raw.chars().any(char::is_control) {
        return Err(ForgeError::InvalidRequest(
            "invalid Bitbucket URL segment".into(),
        ));
    }
    Ok(perch_forge::encode_url_path(raw).replace('/', "%2F"))
}

fn decode<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, ForgeError> {
    serde_json::from_slice(body).map_err(|e| ForgeError::Decode(e.to_string()))
}

#[derive(Deserialize)]
struct Repository {
    full_name: String,
    parent: Option<CloudRepository>,
    size: Option<u64>,
    #[serde(default)]
    description: String,
    language: Option<String>,
    #[serde(default)]
    is_private: bool,
}

#[derive(Deserialize)]
struct Branch {
    name: String,
    target: CloudCommit,
    merge_strategies: Option<Vec<String>>,
}

fn strategy(method: MergeMethod, allowed: Option<&[String]>) -> Option<&'static str> {
    let choices: &[&str] = match method {
        MergeMethod::Merge => &["merge_commit", "fast_forward", "fast_forward_only"],
        MergeMethod::Squash => &["squash", "squash_fast_forward"],
        MergeMethod::Rebase => &["rebase_fast_forward", "rebase_merge"],
    };
    choices
        .iter()
        .copied()
        .find(|choice| allowed.is_none_or(|list| list.iter().any(|s| s == choice)))
}

impl BitbucketForge {
    async fn cloud_ref(
        &self,
        repo: &RepoKey,
        collection: &str,
        name: &str,
    ) -> Result<Option<Branch>, ForgeError> {
        let mut url = url::Url::parse(&format!("{}/refs/{collection}", self.cloud_repo_url(repo)?))
            .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("q", &format!("name = {}", json!(name)))
            .append_pair("pagelen", "1");
        let page: Page<Branch> = self.http.get_json(url.as_str()).await?;
        Ok(page.values.into_iter().find(|b| b.name == name))
    }

    async fn cloud_strategies(
        &self,
        repo: &RepoKey,
        pr: &CloudPr,
    ) -> Result<Option<Vec<String>>, ForgeError> {
        let Some(dest) = &pr.destination else {
            return Ok(None);
        };
        match self.cloud_ref(repo, "branches", &dest.branch.name).await {
            Ok(branch) => Ok(branch.and_then(|b| b.merge_strategies)),
            Err(ForgeError::Forbidden(_) | ForgeError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn cloud_update_pr(
        &self,
        key: &SubjectKey,
        mut fields: Value,
        version: perch_forge::CredentialVersion,
    ) -> Result<CloudPr, ForgeError> {
        let url = self.subject_url(key)?;
        let snapshot = self
            .http
            .send_for_credentials(Method::GET, &url, None, version)
            .await?;
        #[derive(Deserialize)]
        struct UpdateSnapshot {
            id: u64,
            title: String,
            reviewers: Option<Vec<CloudUser>>,
            description: Option<String>,
            draft: Option<bool>,
            close_source_branch: Option<bool>,
        }
        let current: UpdateSnapshot = decode(&snapshot.body)?;
        if current.id != key.number || current.title.is_empty() {
            return Err(ForgeError::Decode(
                "Bitbucket returned no matching pull request title".into(),
            ));
        }
        fields["title"] = current.title.into();
        for (key, current_value) in [
            ("description", current.description.map(Value::String)),
            ("draft", current.draft.map(Value::Bool)),
            (
                "close_source_branch",
                current.close_source_branch.map(Value::Bool),
            ),
        ] {
            if let Some(value) = current_value.filter(|_| fields.get(key).is_none()) {
                fields[key] = value;
            }
        }
        if fields.get("reviewers").is_none() {
            let reviewers = current
                .reviewers
                .ok_or_else(|| {
                    ForgeError::Decode("Bitbucket omitted the current reviewers".into())
                })?
                .into_iter()
                .map(|user| {
                    if let Some(uuid) = &user.account.uuid {
                        Ok(json!({"uuid": uuid}))
                    } else if let Some(id) = &user.account.account_id {
                        Ok(json!({"account_id": id}))
                    } else {
                        Err(ForgeError::Decode(
                            "existing reviewer has no stable identity".into(),
                        ))
                    }
                })
                .collect::<Result<Vec<_>, _>>()?;
            fields["reviewers"] = reviewers.into();
        }
        let body =
            serde_json::to_vec(&fields).map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        let response = self
            .http
            .send_for_credentials(Method::PUT, &url, Some(&body), version)
            .await?;
        self.invalidate_cloud_browse_cache().await;
        let updated: CloudPr = decode(&response.body)?;
        if updated.id != key.number {
            return Err(ForgeError::Decode(
                "Bitbucket updated another pull request".into(),
            ));
        }
        Ok(updated)
    }

    pub(crate) async fn cloud_credentials(
        &self,
    ) -> Result<perch_forge::CredentialVersion, ForgeError> {
        self.http.resolve_credentials().await?;
        self.credential_version()
            .ok_or_else(|| ForgeError::Conflict("Bitbucket credentials changed".into()))
    }

    async fn cloud_merge_result(
        &self,
        key: &SubjectKey,
        value: &Value,
    ) -> Result<MergeResult, ForgeError> {
        if value["id"].as_u64() != Some(key.number) || value["state"].as_str() != Some("MERGED") {
            return Err(ForgeError::Decode(
                "Bitbucket did not confirm the requested merge".into(),
            ));
        }
        let mut sha = value
            .pointer("/merge_commit/hash")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(prefix) = sha
            .as_deref()
            .filter(|s| ChangeRefSpec::sha_only(*s).is_err())
        {
            if !(4..40).contains(&prefix.len()) || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ForgeError::Decode(
                    "invalid Bitbucket merge commit hash".into(),
                ));
            }
            let commit: CloudCommit = self
                .http
                .get_json(&format!(
                    "{}/commit/{prefix}",
                    self.cloud_repo_url(&key.repo)?
                ))
                .await?;
            if ChangeRefSpec::sha_only(&commit.hash).is_err()
                || !commit
                    .hash
                    .to_ascii_lowercase()
                    .starts_with(&prefix.to_ascii_lowercase())
            {
                return Err(ForgeError::Decode(
                    "Bitbucket returned another merge commit".into(),
                ));
            }
            sha = Some(commit.hash);
        }
        Ok(MergeResult {
            merged: true,
            sha,
            message: "Merged".into(),
        })
    }

    fn cloud_repo_url(&self, repo: &RepoKey) -> Result<String, ForgeError> {
        let (ws, slug) = self.repo_parts(repo)?;
        Ok(format!("{}/repositories/{ws}/{slug}", self.api_base))
    }

    pub(crate) async fn cloud_repos(
        &self,
        refresh: bool,
    ) -> Result<(Vec<RepoKey>, bool), ForgeError> {
        #[derive(Deserialize)]
        struct Permission {
            repository: CloudRepository,
        }
        #[derive(Deserialize)]
        struct Workspace {
            slug: String,
        }
        #[derive(Deserialize)]
        struct Access {
            workspace: Workspace,
        }
        let version = self.cloud_credentials().await?;
        if !refresh {
            let cached = self.cloud_accessible_repos.lock().await;
            if let Some(entry) = cached.as_ref() {
                if entry.version == version
                    && entry.fetched.elapsed() < std::time::Duration::from_secs(300)
                {
                    return Ok((entry.repos.clone(), entry.limited));
                }
            }
        }
        let limit = super::super::common::BROWSE_REPO_LIMIT;
        let workspaces: Vec<Access> = self
            .cloud_values_up_to(&format!("{}/user/workspaces", self.api_base), limit + 1)
            .await?;
        let limited_workspaces = workspaces.len() > limit;
        let mut repos = Vec::new();
        for access in workspaces.into_iter().take(limit) {
            if self.credential_version() != Some(version) {
                return Err(ForgeError::Conflict(
                    "Bitbucket credentials changed during repository discovery".into(),
                ));
            }
            let workspace = segment(&access.workspace.slug)?;
            let url = format!(
                "{}/user/workspaces/{workspace}/permissions/repositories",
                self.api_base
            );
            let remaining = limit + 1 - repos.len();
            if remaining == 0 {
                break;
            }
            let permissions = match self.cloud_values_up_to::<Permission>(&url, remaining).await {
                Err(ForgeError::NotFound(_) | ForgeError::Forbidden(_)) => continue,
                result => result?,
            };
            for permission in permissions {
                repos.push(
                    RepoKey::new(&self.host, &permission.repository.full_name)
                        .map_err(|e| ForgeError::Decode(e.to_string()))?,
                );
            }
        }
        if self.credential_version() != Some(version) {
            return Err(ForgeError::Conflict(
                "Bitbucket credentials changed during repository discovery".into(),
            ));
        }
        let limited = limited_workspaces || repos.len() > limit;
        repos.truncate(limit);
        *self.cloud_accessible_repos.lock().await = Some(super::CloudAccessibleRepos {
            version,
            fetched: std::time::Instant::now(),
            repos: repos.clone(),
            limited,
        });
        Ok((repos, limited))
    }

    pub(crate) async fn cloud_parent(&self, repo: &RepoKey) -> Result<Option<RepoKey>, ForgeError> {
        let r: Repository = self.http.get_json(&self.cloud_repo_url(repo)?).await?;
        r.parent
            .map(|p| {
                RepoKey::new(&self.host, &p.full_name)
                    .map_err(|e| ForgeError::Decode(e.to_string()))
            })
            .transpose()
    }

    pub(crate) async fn cloud_repository_size_kb(&self, repo: &RepoKey) -> Result<u64, ForgeError> {
        let r: Repository = self.http.get_json(&self.cloud_repo_url(repo)?).await?;
        r.size
            .map(|size| size.div_ceil(1024))
            .ok_or_else(|| ForgeError::Decode("Bitbucket repository size missing".into()))
    }

    pub(crate) async fn cloud_pr(&self, key: &SubjectKey) -> Result<CloudPr, ForgeError> {
        let pr: CloudPr = self.http.get_json(&self.subject_url(key)?).await?;
        if pr.id != key.number {
            return Err(ForgeError::Decode(
                "Bitbucket returned another pull request".into(),
            ));
        }
        self.remember_cloud_users(
            Some(&key.repo),
            pr.author
                .iter()
                .chain(&pr.reviewers)
                .chain(pr.participants.iter().map(|p| &p.user)),
        );
        Ok(pr)
    }

    pub(crate) async fn cloud_find_change(
        &self,
        repo: &RepoKey,
        head_repo: &RepoKey,
        branch: &str,
    ) -> Result<Option<PullRequest>, ForgeError> {
        let condition = format!(
            "source.branch.name = {} AND source.repository.full_name = {}",
            json!(branch),
            json!(head_repo.path().to_ascii_lowercase())
        );
        let base = self.pr_base_url(repo)?;
        for states in [&["OPEN"][..], &["MERGED", "DECLINED", "SUPERSEDED"][..]] {
            let mut url =
                url::Url::parse(&base).map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            let predicate = format!("{condition} AND {}", super::state_predicate(states));
            url.query_pairs_mut()
                .append_pair("q", &predicate)
                .append_pair("sort", "-updated_on")
                .append_pair("pagelen", "1");
            let page: Page<CloudPr> = self.http.get_json(url.as_str()).await?;
            if let Some(pr) = page.values.into_iter().next() {
                let key = SubjectKey::new(repo.clone(), ItemKind::PullRequest, pr.id);
                return self.fetch_change_request(&key).await.map(Some);
            }
        }
        Ok(None)
    }

    /// Use the immutable source and destination revisions from the same PR
    /// snapshot. Cloud's comparison spec puts the source revision first.
    pub(crate) async fn cloud_diffstat(&self, pull: &mut PullRequest) -> Result<(), ForgeError> {
        #[derive(Deserialize)]
        struct File {
            lines_added: Option<u32>,
            lines_removed: Option<u32>,
        }
        if pull.head_sha.is_empty()
            || !(4..=64).contains(&pull.base_sha.len())
            || !pull.base_sha.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Ok(());
        }
        let url = format!(
            "{}/diffstat/{}..{}?topic=true",
            self.cloud_repo_url(&pull.repo)?,
            pull.head_sha,
            pull.base_sha
        );
        let files = match self.cloud_values::<File>(&url).await {
            Ok(files) => files,
            // The destination may not expose a fork commit outside the PR.
            Err(
                ForgeError::NotFound(_)
                | ForgeError::Forbidden(_)
                | ForgeError::Status { status: 555, .. },
            ) => return Ok(()),
            Err(e) => return Err(e),
        };
        pull.changed_files = files.len() as u32;
        for file in files {
            pull.additions = pull
                .additions
                .saturating_add(file.lines_added.unwrap_or_default());
            pull.deletions = pull
                .deletions
                .saturating_add(file.lines_removed.unwrap_or_default());
        }
        Ok(())
    }

    async fn cloud_permission(
        &self,
        repo: &RepoKey,
        name: Option<&str>,
    ) -> Result<Option<perch_core::RepositoryPermission>, ForgeError> {
        #[derive(Deserialize)]
        struct Grant {
            repository: CloudRepository,
            permission: String,
        }
        let (ws, _) = self.repo_parts(repo)?;
        let mut url = url::Url::parse(&format!(
            "{}/user/workspaces/{ws}/permissions/repositories",
            self.api_base
        ))
        .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        // Cloud documents repository.name for this endpoint. The display name
        // can differ from the slug and is not unique; confirm full_name below.
        let fetched;
        let name = if let Some(name) = name {
            name
        } else {
            match self
                .http
                .get_json::<CloudRepository>(&self.cloud_repo_url(repo)?)
                .await
                .map_err(ForgeError::from)
            {
                Ok(repository) => {
                    fetched = repository.name;
                    let Some(name) = &fetched else {
                        return Ok(None);
                    };
                    name
                }
                Err(ForgeError::Forbidden(_) | ForgeError::NotFound(_)) => return Ok(None),
                Err(error) => return Err(error),
            }
        };
        url.query_pairs_mut()
            .append_pair("q", &format!("repository.name = {}", json!(name)));
        let rows = match self.cloud_values::<Grant>(url.as_str()).await {
            Ok(rows) => rows,
            Err(ForgeError::NotFound(_) | ForgeError::Forbidden(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(rows
            .into_iter()
            .find(|r| r.repository.full_name.eq_ignore_ascii_case(repo.path()))
            .and_then(|r| match r.permission.as_str() {
                "write" => Some(perch_core::RepositoryPermission::Write),
                "admin" => Some(perch_core::RepositoryPermission::Admin),
                "read" => Some(perch_core::RepositoryPermission::Read),
                _ => None,
            }))
    }

    pub(crate) async fn cloud_overview(
        &self,
        key: &SubjectKey,
    ) -> Result<PullRequestOverview, ForgeError> {
        #[derive(Deserialize)]
        struct MergeCheck {
            #[serde(rename = "type")]
            kind: String,
            status: String,
            blocking: bool,
        }
        #[derive(Deserialize)]
        struct MergeChecks {
            values: Vec<MergeCheck>,
        }
        let pr = self.cloud_pr(key).await?;
        let head_available = pr
            .source
            .as_ref()
            .and_then(|r| r.commit.as_ref())
            .is_some_and(|c| !c.hash.is_empty());
        let methods = if head_available {
            self.cloud_strategies(&key.repo, &pr).await?
        } else {
            Some(Vec::new())
        };
        let target_name = pr
            .destination
            .as_ref()
            .and_then(|branch| branch.repository.as_ref())
            .and_then(|r| r.name.clone());
        let source_name = pr
            .source
            .as_ref()
            .and_then(|branch| branch.repository.as_ref())
            .and_then(|r| r.name.clone());
        let allowed_merge_methods = MergeMethods {
            merge: strategy(MergeMethod::Merge, methods.as_deref()).is_some(),
            squash: strategy(MergeMethod::Squash, methods.as_deref()).is_some(),
            rebase: strategy(MergeMethod::Rebase, methods.as_deref()).is_some(),
        };
        let pull = self
            .cloud_pull(&key.repo, pr, self.subject_web(&key.repo, key.number))
            .await?;
        let merge_checks = if !head_available {
            Vec::new()
        } else {
            match self
                .http
                .get_json::<MergeChecks>(&format!("{}/mergeability/checks", self.subject_url(key)?))
                .await
                .map_err(ForgeError::from)
            {
                Ok(checks) => checks.values,
                Err(
                    ForgeError::NotFound(_)
                    | ForgeError::Forbidden(_)
                    | ForgeError::RateLimited { .. }
                    | ForgeError::Status {
                        status: 500..=599, ..
                    },
                ) => Vec::new(),
                Err(e) => return Err(e),
            }
        };
        let passed = |kind: &str| {
            merge_checks
                .iter()
                .find(|c| c.kind == kind)
                .and_then(|c| match c.status.as_str() {
                    "PASSED" => Some(true),
                    "FAILED" => Some(false),
                    _ => None,
                })
        };
        let mergeable = match passed("git_mergeability_check") {
            Some(true) => MergeableState::Mergeable,
            Some(false) => MergeableState::Conflicting,
            None => MergeableState::Unknown,
        };
        let merge_state = if pull.draft {
            MergeState::Draft
        } else if mergeable == MergeableState::Conflicting {
            MergeState::Dirty
        } else if merge_checks
            .iter()
            .any(|c| c.blocking && c.status != "PASSED")
        {
            MergeState::Blocked
        } else if mergeable == MergeableState::Mergeable {
            MergeState::Clean
        } else {
            MergeState::Unknown
        };
        let viewer = self.cloud_viewer_account().await;
        let author = viewer
            .as_ref()
            .zip(pull.author_account.as_deref())
            .is_some_and(|(v, a)| v.matches(a));
        let checks_fut = async {
            if pull.head_sha.is_empty() {
                Ok(Checks {
                    state: CheckState::Unknown,
                    url: None,
                    runs: Vec::new(),
                })
            } else {
                self.fetch_checks(key, &pull.head_sha).await
            }
        };
        let (checks, viewer_permission) = tokio::try_join!(
            checks_fut,
            self.cloud_permission(&key.repo, target_name.as_deref())
        )?;
        let maintainer_can_modify =
            if let Some(head) = pull.head_repo.as_ref().filter(|r| *r != &key.repo) {
                matches!(
                    self.cloud_permission(head, source_name.as_deref()).await?,
                    Some(
                        perch_core::RepositoryPermission::Admin
                            | perch_core::RepositoryPermission::Write
                    )
                )
            } else {
                false
            };
        Ok(PullRequestOverview {
            head_sha: pull.head_sha,
            mergeable,
            merge_state,
            review_decision: pull.review_decision,
            viewer_can_merge_as_admin: false,
            viewer_can_merge: if head_available {
                passed("current_user_permission_check")
            } else {
                Some(false)
            },
            viewer_can_update_change: author.then_some(true),
            viewer_permission,
            allowed_merge_methods,
            auto_merge_allowed: Some(false),
            auto_merge_enabled: false,
            checks,
            squash_message: Default::default(),
            merge_message: Default::default(),
            cross_repository: pull.head_repo.as_ref().is_some_and(|r| r != &key.repo),
            maintainer_can_modify,
        })
    }

    pub(crate) async fn cloud_merge(
        &self,
        key: &SubjectKey,
        opts: MergeOptions,
    ) -> Result<MergeResult, ForgeError> {
        self.http.resolve_credentials().await?;
        let version = self.credential_version();
        let pr = self.cloud_pr(key).await?;
        let methods = self.cloud_strategies(&key.repo, &pr).await?;
        let strategy = strategy(opts.method, methods.as_deref()).ok_or_else(|| {
            ForgeError::InvalidRequest("merge strategy disabled for this branch".into())
        })?;
        let mut payload = json!({"type":"pullrequest","merge_strategy":strategy,"close_source_branch":opts.delete_source_branch});
        if let Some(m) = opts.commit_message {
            payload["message"] = Value::String(if m.body.is_empty() {
                m.title
            } else {
                format!("{}\n\n{}", m.title, m.body)
            });
        }
        let pull = self
            .cloud_pull(&key.repo, pr, self.subject_web(&key.repo, key.number))
            .await?;
        if pull.head_sha.is_empty()
            || !pull.head_sha.eq_ignore_ascii_case(&opts.head_sha)
            || version != self.credential_version()
        {
            return Err(ForgeError::Conflict(
                "the reviewed head or Bitbucket credentials changed".into(),
            ));
        }
        let merge = format!("{}/merge", self.subject_url(key)?);
        let bytes =
            serde_json::to_vec(&payload).map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        let result = self
            .http
            .send_for_credentials(
                Method::POST,
                &merge,
                Some(&bytes),
                version.ok_or_else(|| {
                    ForgeError::Conflict("Bitbucket credentials changed before merge".into())
                })?,
            )
            .await?;
        self.invalidate_cloud_browse_cache().await;
        if result.status != http::StatusCode::ACCEPTED {
            return self.cloud_merge_result(key, &decode(&result.body)?).await;
        }
        let task: Value = serde_json::from_slice(&result.body).unwrap_or(Value::Null);
        let location = result
            .headers
            .get("location")
            .and_then(|h| h.to_str().ok())
            .or_else(|| task.pointer("/links/self/href")?.as_str())
            .ok_or_else(|| ForgeError::Decode("Bitbucket merge task has no location".into()))?;
        let base = url::Url::parse(&merge).map_err(|e| ForgeError::Decode(e.to_string()))?;
        let task_url = base
            .join(location)
            .map_err(|e| ForgeError::Decode(e.to_string()))?;
        let task_path = format!("{}/task-status", base.path());
        if task_url.origin() != base.origin()
            || !task_url.username().is_empty()
            || task_url.password().is_some()
            || task_url.query().is_some()
            || task_url.fragment().is_some()
            || !task_url
                .path()
                .rsplit_once('/')
                .is_some_and(|(parent, id)| {
                    super::same_resource_path(&task_path, parent)
                        && !id.is_empty()
                        && percent_encoding::percent_decode_str(id).all(|b| {
                            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'{' | b'}')
                        })
                })
        {
            return Err(ForgeError::Decode(
                "unexpected Bitbucket merge task location".into(),
            ));
        }
        for _ in 0..60 {
            if version != self.credential_version() {
                return Err(ForgeError::Conflict(
                    "Bitbucket credentials changed during merge".into(),
                ));
            }
            let status: Value = self.http.get_json(task_url.as_str()).await?;
            match status["task_status"].as_str() {
                Some("SUCCESS") => {
                    self.invalidate_cloud_browse_cache().await;
                    return self.cloud_merge_result(key, &status["merge_result"]).await;
                }
                Some("PENDING" | "UNSTARTED" | "IN_PROGRESS") => {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await
                }
                _ => {
                    return Err(ForgeError::Conflict(
                        status
                            .pointer("/error/message")
                            .and_then(Value::as_str)
                            .unwrap_or("Bitbucket merge task failed")
                            .into(),
                    ))
                }
            }
        }
        self.invalidate_cloud_browse_cache().await;
        Ok(MergeResult {
            merged: false,
            sha: None,
            message: "Bitbucket is still processing the merge".into(),
        })
    }

    pub(crate) async fn cloud_participants(
        &self,
        key: &SubjectKey,
    ) -> Result<Vec<Participant>, ForgeError> {
        let mut pr = self.cloud_pr(key).await?;
        pr.participants
            .sort_by_key(|p| std::cmp::Reverse(p.participated_on));
        let mut seen = HashSet::new();
        Ok(pr
            .participants
            .into_iter()
            .map(|p| p.user)
            .chain(pr.reviewers)
            .chain(pr.author)
            .filter(|u| u.account.id().is_some_and(|id| seen.insert(id.to_owned())))
            .map(|u| Participant {
                login: u.login(),
                avatar_url: u.avatar().unwrap_or_default(),
            })
            .collect())
    }

    /// Workspace membership does not support nickname/display-name filters.
    /// Retain pages and the validated continuation, so broad queries can stop
    /// early and narrower queries resume without downloading those pages again.
    async fn cloud_matching_members(
        &self,
        repo: &RepoKey,
        limit: usize,
        matches: impl Fn(&CloudUser) -> bool,
    ) -> Result<Vec<CloudUser>, ForgeError> {
        #[derive(Deserialize)]
        struct Member {
            user: CloudUser,
        }
        let (workspace, _) = self.repo_parts(repo)?;
        if limit == 0 {
            return Ok(Vec::new());
        }
        const MAX_MEMBER_PAGES: usize = 100;
        const MAX_CACHED_WORKSPACES: usize = 32;
        let version = self.cloud_credentials().await?;
        let collection = format!("{}/workspaces/{workspace}/members", self.api_base);
        let mut cached = self.cloud_memberships.lock().await;
        cached.retain(|_, entry| {
            entry.version == version
                && entry.fetched.elapsed() < std::time::Duration::from_secs(300)
        });
        if !cached.contains_key(&workspace) && cached.len() >= MAX_CACHED_WORKSPACES {
            if let Some(oldest) = cached
                .iter()
                .min_by_key(|(_, entry)| entry.fetched)
                .map(|(ws, _)| ws.clone())
            {
                cached.remove(&oldest);
            }
        }
        let entry = cached
            .entry(workspace)
            .or_insert_with(|| super::WorkspaceMembers {
                version,
                fetched: std::time::Instant::now(),
                users: Vec::new(),
                next: Some(format!("{collection}?pagelen=100")),
                visited: HashSet::new(),
            });
        let mut seen = HashSet::new();
        let mut results = Vec::new();
        let mut offset = 0;
        loop {
            if self.credential_version() != Some(version) {
                return Err(ForgeError::Conflict(
                    "Bitbucket credentials changed during member lookup".into(),
                ));
            }
            for user in &entry.users[offset..] {
                if matches(user)
                    && user
                        .account
                        .id()
                        .is_some_and(|id| seen.insert(id.to_owned()))
                {
                    results.push(user.clone());
                    if results.len() == limit {
                        return Ok(results);
                    }
                }
            }
            offset = entry.users.len();
            let Some(url) = entry.next.as_deref() else {
                return Ok(results);
            };
            if entry.visited.len() >= MAX_MEMBER_PAGES {
                return Ok(results);
            }
            if entry.visited.contains(url) {
                return Err(ForgeError::Decode(
                    "cyclic Bitbucket workspace membership pagination".into(),
                ));
            }
            let response = self
                .http
                .send_for_credentials(Method::GET, url, None, version)
                .await?;
            let page: Page<Member> = decode(&response.body)?;
            let next = page
                .next
                .map(|n| page_url(&collection, url, &n))
                .transpose()?;
            entry.visited.insert(url.to_owned());
            entry.next = next;
            entry.users.extend(page.values.into_iter().map(|m| m.user));
        }
    }

    pub(crate) async fn cloud_users(
        &self,
        repo: &RepoKey,
        prefix: &str,
        limit: usize,
    ) -> Result<Vec<MentionableUser>, ForgeError> {
        let prefix = prefix.to_lowercase();
        let members = self
            .cloud_matching_members(repo, limit, |user| {
                user.login().to_lowercase().contains(&prefix)
                    || user
                        .display_name
                        .as_ref()
                        .is_some_and(|name| name.to_lowercase().contains(&prefix))
            })
            .await;
        if let Ok(users) = &members {
            self.remember_cloud_users(None, users);
        }
        let profiles = self
            .cloud_profiles
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let known = profiles
            .collaborators
            .get(repo)
            .filter(|_| profiles.version == self.credential_version());
        let members = match members {
            Err(ForgeError::Forbidden(_) | ForgeError::NotFound(_)) if known.is_some() => {
                Default::default()
            }
            other => other?,
        };
        let mut seen = HashSet::new();
        Ok(known
            .into_iter()
            .flat_map(|known| known.values())
            .filter(|u| {
                u.login.to_lowercase().contains(&prefix)
                    || u.name
                        .as_ref()
                        .is_some_and(|n| n.to_lowercase().contains(&prefix))
            })
            .cloned()
            .chain(members.iter().map(CloudUser::mentionable))
            .filter(|u| seen.insert(u.reviewer_id().to_owned()))
            .take(limit)
            .collect())
    }

    pub(crate) async fn cloud_set_reviewers(
        &self,
        key: &SubjectKey,
        reviewers: &[String],
    ) -> Result<(), ForgeError> {
        let version = self.cloud_credentials().await?;
        let (workspace, _) = self.repo_parts(&key.repo)?;
        let mut values = Vec::new();
        let mut seen = HashSet::new();
        for id in reviewers {
            // Picker results and existing PR reviewers already carry stable
            // identities. Updating the PR does not require profile-read access.
            let known = {
                let profiles = self
                    .cloud_profiles
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                profiles
                    .collaborators
                    .get(&key.repo)
                    .filter(|_| profiles.version == Some(version))
                    .and_then(|users| users.get(id))
                    .and_then(|u| u.bitbucket_account.clone())
            };
            let known = match known {
                Some(account) if self.credential_version() == Some(version) => Some(account),
                _ => self
                    .cloud_memberships
                    .lock()
                    .await
                    .get(&workspace)
                    .filter(|m| {
                        m.version == version
                            && m.fetched.elapsed() < std::time::Duration::from_secs(300)
                    })
                    .and_then(|m| {
                        m.users
                            .iter()
                            .find(|u| account_matches_id(&u.account, id))
                            .map(|u| u.account.clone())
                    }),
            };
            let account = match known {
                Some(account) => account,
                None => self.cloud_reviewer_account(&key.repo, id).await?,
            };
            let stable = account
                .id()
                .ok_or_else(|| ForgeError::Decode("reviewer has no account ID".into()))?;
            if seen.insert(stable.to_owned()) {
                values.push(if let Some(uuid) = account.uuid {
                    json!({"uuid":uuid})
                } else {
                    json!({"account_id":stable})
                });
            }
        }
        self.cloud_update_pr(key, json!({"reviewers":values}), version)
            .await?;
        Ok(())
    }

    async fn cloud_reviewer_account(
        &self,
        repo: &RepoKey,
        id: &str,
    ) -> Result<BitbucketAccount, ForgeError> {
        if !id.contains(['/', '\\']) {
            let url = format!("{}/users/{}", self.api_base, segment(id)?);
            match self
                .http
                .get_json::<CloudUser>(&url)
                .await
                .map_err(ForgeError::from)
            {
                Ok(user) if account_matches_id(&user.account, id) => return Ok(user.account),
                Ok(_) | Err(ForgeError::NotFound(_) | ForgeError::Forbidden(_)) => {}
                Err(e) => return Err(e),
            }
        }
        let users = self
            .cloud_matching_members(repo, 2, |user| {
                account_matches_id(&user.account, id) || user.login().eq_ignore_ascii_case(id)
            })
            .await?;
        match users.as_slice() {
            [user] => Ok(user.account.clone()),
            [] => Err(ForgeError::InvalidRequest(format!("unknown reviewer {id}"))),
            _ => Err(ForgeError::InvalidRequest(format!(
                "ambiguous reviewer {id}"
            ))),
        }
    }

    pub(crate) async fn cloud_profile(&self, login: &str) -> Result<Option<Profile>, ForgeError> {
        let id = {
            let known = self
                .cloud_profiles
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match known
                .users
                .get(&login.to_lowercase())
                .filter(|_| known.version == self.credential_version())
            {
                Some(Some(id)) => id.clone(),
                Some(None) => return Ok(None),
                None => login.to_owned(),
            }
        };
        let url = format!("{}/users/{}", self.api_base, segment(&id)?);
        let u: CloudUser = match self.http.get_json(&url).await.map_err(ForgeError::from) {
            Ok(user) => user,
            Err(ForgeError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(Some(Profile::new(
            u.login(),
            u.avatar().unwrap_or_default(),
            u.display_name,
            None,
            u.location,
        )))
    }

    pub(crate) async fn cloud_timeline(
        &self,
        key: &SubjectKey,
    ) -> Result<Vec<PullEvent>, ForgeError> {
        let rows: Vec<Value> = self
            .cloud_values(&format!("{}/activity", self.subject_url(key)?))
            .await?;
        let mut events = Vec::new();
        for row in rows {
            let (event, data) = if let Some(approval) = row.get("approval") {
                (
                    PullEventKind::SystemNote {
                        body: if approval["state"] == "changes_requested" {
                            "Requested changes"
                        } else {
                            "Approved the pull request"
                        }
                        .into(),
                    },
                    approval,
                )
            } else if let Some(request) = row.get("changes_requested") {
                (
                    PullEventKind::SystemNote {
                        body: "Requested changes".into(),
                    },
                    request,
                )
            } else if let Some(update) = row.get("update") {
                let event = match update["state"].as_str() {
                    Some("MERGED") => PullEventKind::Merged,
                    Some("DECLINED" | "SUPERSEDED") => PullEventKind::Closed,
                    _ => {
                        let Some(note) = cloud_update_summary(update) else {
                            continue;
                        };
                        PullEventKind::SystemNote { body: note }
                    }
                };
                (event, update)
            } else {
                continue;
            };
            let Some(at) = parse_ts(data["date"].as_str()) else {
                continue;
            };
            let actor = data
                .pointer("/author/nickname")
                .or_else(|| data.pointer("/user/nickname"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            events.push(PullEvent::new(event, at, actor));
        }
        Ok(perch_core::timeline::tidy(events))
    }

    async fn cloud_raw(
        &self,
        repo: &RepoKey,
        git_ref: &str,
        path: &str,
    ) -> Result<Option<Vec<u8>>, ForgeError> {
        let path = Self::validate_file_path(path)?;
        let sha = if ChangeRefSpec::sha_only(git_ref).is_ok() {
            git_ref.to_owned()
        } else {
            let reference = match self.cloud_ref(repo, "branches", git_ref).await? {
                Some(branch) => Some(branch),
                None => self.cloud_ref(repo, "tags", git_ref).await?,
            };
            match reference {
                Some(r) if ChangeRefSpec::sha_only(&r.target.hash).is_ok() => r.target.hash,
                _ if (4..40).contains(&git_ref.len())
                    && git_ref.bytes().all(|b| b.is_ascii_hexdigit()) =>
                {
                    git_ref.to_owned()
                }
                _ => return Ok(None),
            }
        };
        let url = format!("{}/src/{sha}/{path}", self.cloud_repo_url(repo)?);
        match self
            .http
            .get_json::<Value>(&format!("{url}?format=meta"))
            .await
            .map_err(ForgeError::from)
        {
            Ok(meta) if meta["type"] == "commit_file" => {}
            Ok(_) | Err(ForgeError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(e),
        }
        match self
            .http
            .send(Method::GET, &url, None, &[("Accept", "*/*")])
            .await
            .map_err(ForgeError::from)
        {
            Ok(r) => Ok(Some(r.body.to_vec())),
            Err(ForgeError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub(crate) async fn cloud_read_file(
        &self,
        repo: &RepoKey,
        git_ref: &str,
        path: &str,
    ) -> Result<Option<String>, ForgeError> {
        self.cloud_raw(repo, git_ref, path)
            .await?
            .map(String::from_utf8)
            .transpose()
            .map_err(|_| ForgeError::Decode("file is not UTF-8 text".into()))
    }

    pub(crate) async fn cloud_commit_file(
        &self,
        repo: &RepoKey,
        branch: &str,
        expected: &str,
        path: &str,
        contents: &str,
        message: &str,
    ) -> Result<String, ForgeError> {
        let encoded_path = Self::validate_file_path(path)?;
        let base = self.cloud_repo_url(repo)?;
        self.http.resolve_credentials().await?;
        let version = self.credential_version().ok_or_else(|| {
            ForgeError::Conflict("Bitbucket credentials changed before editing the file".into())
        })?;
        #[derive(Deserialize)]
        struct FileMeta {
            #[serde(rename = "type")]
            kind: String,
            #[serde(default)]
            attributes: Vec<String>,
        }
        let meta = self
            .http
            .get_json::<FileMeta>(&format!("{base}/src/{expected}/{encoded_path}?format=meta"))
            .await
            .map_err(ForgeError::from);
        let meta = match meta {
            Ok(meta) if meta.kind == "commit_file" => meta.attributes,
            Ok(_) => return Err(ForgeError::InvalidRequest("expected a file".into())),
            Err(ForgeError::NotFound(_)) => Vec::new(),
            Err(e) => return Err(e),
        };
        if meta.iter().any(|m| m == "subrepository") {
            return Err(ForgeError::InvalidRequest(
                "a submodule is not an editable file".into(),
            ));
        }
        let attributes: Vec<_> = meta
            .iter()
            .map(String::as_str)
            .filter(|m| matches!(*m, "link" | "executable"))
            .collect();
        let reference = self.cloud_ref(repo, "branches", branch).await?;
        if !reference
            .as_ref()
            .map(|r| r.target.hash.as_str())
            .is_some_and(|h| h.eq_ignore_ascii_case(expected))
            || self.credential_version() != Some(version)
        {
            return Err(ForgeError::Conflict(
                "branch head or credentials changed".into(),
            ));
        }
        let filename = format!("/{path}");
        let (content_type, bytes) = Self::multipart_with_attributes(
            &[
                ("branch", branch),
                ("parents", expected),
                ("message", message),
                (&filename, contents),
            ],
            &attributes,
        )?;
        let mut headers = http::HeaderMap::new();
        headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_str(&content_type)
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?,
        );
        let response = self
            .http
            .send_with_headers_for_credentials(
                Method::POST,
                &format!("{base}/src"),
                Some(&bytes),
                &headers,
                version,
            )
            .await?;
        let receipt: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
        let result = receipt["hash"].as_str().or_else(|| {
            response
                .headers
                .get("location")?
                .to_str()
                .ok()?
                .trim_end_matches('/')
                .rsplit('/')
                .next()
        });
        if let Some(sha) = result.filter(|s| ChangeRefSpec::sha_only(*s).is_ok()) {
            return Ok(sha.to_owned());
        }
        // Some Cloud tenants return an empty 201. Confirm the commit's parent,
        // message and uploaded bytes before using its SHA as our receipt.
        let reference = self.cloud_ref(repo, "branches", branch).await?;
        let sha = reference
            .as_ref()
            .map(|r| r.target.hash.as_str())
            .filter(|s| ChangeRefSpec::sha_only(*s).is_ok())
            .ok_or_else(|| ForgeError::Decode("new branch head is missing".into()))?;
        let commit: Value = self.http.get_json(&format!("{base}/commit/{sha}")).await?;
        if commit.pointer("/parents/0/hash").and_then(Value::as_str) == Some(expected)
            && commit["message"]
                .as_str()
                .is_some_and(|s| s.trim_end() == message.trim_end())
            && self.cloud_read_file(repo, sha, path).await?.as_deref() == Some(contents)
        {
            Ok(sha.to_owned())
        } else {
            Err(ForgeError::Conflict(
                "Bitbucket accepted the file but its commit could not be confirmed".into(),
            ))
        }
    }

    pub(crate) async fn cloud_preview(
        &self,
        target: &Target,
    ) -> Result<Option<Preview>, ForgeError> {
        let repo = target.repo();
        let base = self.cloud_repo_url(repo)?;
        Ok(Some(match target {
            Target::Repository { .. } => {
                let r: Repository = self.http.get_json(&base).await?;
                Preview::Repository {
                    repo: r.full_name,
                    description: r.description,
                    language: r.language.filter(|s| !s.is_empty()).map(|s| (s, None)),
                    stars: 0,
                    is_private: r.is_private,
                    is_archived: false,
                }
            }
            Target::Blob {
                rev,
                path,
                line,
                end_line,
                ..
            } => {
                let Some(bytes) = self.cloud_raw(repo, rev, path).await? else {
                    return Ok(None);
                };
                let text = std::str::from_utf8(&bytes)
                    .ok()
                    .filter(|s| !s.contains('\0'));
                let (start_line, focus_start, focus_end, lines, total_lines) = slice_lines(
                    text.unwrap_or_default(),
                    *line,
                    *end_line,
                    PREVIEW_CODE_LINES,
                );
                Preview::Blob {
                    truncated: false,
                    repo: repo.to_string(),
                    rev: rev.clone(),
                    path: path.clone(),
                    start_line,
                    focus_start,
                    focus_end,
                    lines,
                    total_lines,
                    binary: text.is_none(),
                }
            }
            Target::Commit { sha, .. } => {
                let c: Value = self
                    .http
                    .get_json(&format!("{base}/commit/{}", segment(sha)?))
                    .await?;
                let sha = c["hash"]
                    .as_str()
                    .ok_or_else(|| ForgeError::Decode("commit has no hash".into()))?;
                let msg = c["message"].as_str().unwrap_or_default();
                let (subject, body) = msg.split_once('\n').unwrap_or((msg, ""));
                Preview::Commit {
                    repo: repo.to_string(),
                    short_sha: sha.chars().take(7).collect(),
                    sha: sha.into(),
                    subject: subject.into(),
                    body_excerpt: excerpt(body, EXCERPT_CHARS),
                    author_login: c
                        .pointer("/author/user/nickname")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .into(),
                    author_name: c
                        .pointer("/author/raw")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .into(),
                    author_avatar_url: c
                        .pointer("/author/user/links/avatar/href")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .into(),
                    committed_at: parse_ts(c["date"].as_str()),
                    additions: None,
                    deletions: None,
                    changed_files: None,
                }
            }
            _ => return Ok(None),
        }))
    }
}

fn account_matches_id(account: &BitbucketAccount, id: &str) -> bool {
    account.account_id.as_deref() == Some(id)
        || account.uuid.as_deref().is_some_and(|uuid| {
            uuid.trim_matches(['{', '}'])
                .eq_ignore_ascii_case(id.trim_matches(['{', '}']))
        })
}
