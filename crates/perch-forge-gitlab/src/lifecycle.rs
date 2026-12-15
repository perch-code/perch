//! Merge request lifecycle and repository metadata on GitLab REST v4.
use http::Method;
use std::{collections::HashSet, time::Duration};

use perch_core::{
    ItemKind, MentionableUser, MergeMethod, MergeResult, PullRequest, RepoKey, SubjectKey,
};
use perch_forge::{
    Conditional, CreateChangeRequest, CredentialVersion, ForgeError, MergeOptions,
    UpdatedDescription,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    discussion::GraphqlFailure,
    types::{GitLabMergeRequest, GitLabUser},
    GitLabForge,
};

#[derive(Deserialize)]
struct ProjectId {
    id: u64,
}
#[derive(Deserialize)]
struct ProjectInfo {
    path_with_namespace: String,
    forked_from_project: Option<ForkParent>,
    statistics: Option<ProjectStatistics>,
}
#[derive(Deserialize)]
struct ForkParent {
    path_with_namespace: String,
}
#[derive(Deserialize)]
struct ProjectStatistics {
    repository_size: u64,
}

impl GitLabForge {
    pub(super) fn account_version(&self) -> Result<CredentialVersion, ForgeError> {
        self.http
            .credential_version()
            .ok_or_else(|| ForgeError::Conflict("GitLab credential version unavailable".into()))
    }

    /// The transport compares the credentials after resolving access headers,
    /// including zero-TTL commands and any 401 refresh, before sending bytes.
    pub(super) async fn account_json<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        url: &str,
        payload: Option<&Value>,
        account: CredentialVersion,
    ) -> Result<T, ForgeError> {
        let bytes = payload
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        let response = self
            .http
            .send_for_credentials(method, url, bytes.as_deref(), account)
            .await?;
        serde_json::from_slice(&response.body).map_err(|e| ForgeError::Decode(e.to_string()))
    }

    /// Reopening a merge request invalidates its cached mergeability in CE.
    /// Request recalculation once and poll the same head within a bounded wait.
    pub(super) async fn merge_status_for_overview(
        &self,
        key: &SubjectKey,
    ) -> Result<GitLabMergeRequest, ForgeError> {
        let url = self.mr_url(key)?;
        let mut mr: GitLabMergeRequest = self.http.get_json(&url).await?;
        let head = mr.sha.clone();
        for (attempt, delay) in [100, 200, 400, 800, 1600].into_iter().enumerate() {
            if mr.state != "opened"
                || !matches!(
                    mr.detailed_merge_status.as_deref(),
                    Some("unchecked" | "checking" | "preparing" | "approvals_syncing")
                )
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(delay)).await;
            mr = if attempt == 0 {
                self.http
                    .get_json(&format!("{url}?with_merge_status_recheck=true"))
                    .await?
            } else {
                self.http.get_json(&url).await?
            };
            if mr.sha != head {
                return Err(ForgeError::Conflict(
                    "GitLab merge request head changed during mergeability checks".into(),
                ));
            }
        }
        Ok(mr)
    }

    pub(super) async fn root_project(
        &self,
        repo: &RepoKey,
        owns: &(dyn Fn(&RepoKey) -> bool + Sync),
    ) -> Result<RepoKey, ForgeError> {
        let mut current = repo.clone();
        let mut seen = HashSet::new();
        for _ in 0..100 {
            if !seen.insert(current.clone()) {
                break;
            }
            if !owns(&current) {
                return Err(ForgeError::Forbidden(
                    "fork ancestry belongs to another account".into(),
                ));
            }
            let meta: ProjectInfo = self.http.get_json(&self.project_url(&current, "")?).await?;
            let confirmed = RepoKey::new(repo.host(), &meta.path_with_namespace)
                .map_err(|e| ForgeError::Decode(e.to_string()))?;
            if confirmed != current {
                return Err(ForgeError::Conflict("GitLab fork ancestry changed".into()));
            }
            let Some(parent) = meta.forked_from_project else {
                return Ok(current);
            };
            current = RepoKey::new(repo.host(), &parent.path_with_namespace)
                .map_err(|e| ForgeError::Decode(e.to_string()))?;
        }
        Err(ForgeError::Decode(
            "cyclic or excessive GitLab fork ancestry".into(),
        ))
    }

    pub(super) async fn repo_size(&self, repo: &RepoKey) -> Result<u64, ForgeError> {
        let meta: ProjectInfo = self
            .http
            .get_json(&self.project_url(repo, "?statistics=true")?)
            .await?;
        meta.statistics
            .map(|s| s.repository_size.div_ceil(1024))
            .ok_or_else(|| {
                ForgeError::Forbidden(
                    "GitLab repository statistics are unavailable to this account".into(),
                )
            })
    }

    pub(super) async fn repository_merge_base(
        &self,
        repo: &RepoKey,
        base_sha: &str,
        head_sha: &str,
    ) -> Result<Option<String>, ForgeError> {
        perch_core::ChangeRefSpec::sha_only(base_sha)
            .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        perch_core::ChangeRefSpec::sha_only(head_sha)
            .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        #[derive(serde::Deserialize)]
        struct MergeBaseCommit {
            #[serde(default)]
            id: String,
        }
        let url = self.project_url(
            repo,
            &format!("/repository/merge_base?refs[]={base_sha}&refs[]={head_sha}"),
        )?;
        let commit: MergeBaseCommit = match self.http.get_json(&url).await {
            Ok(commit) => commit,
            Err(
                perch_forge::HttpError::NotFound(_)
                | perch_forge::HttpError::Status { status: 400, .. },
            ) => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        if commit.id.is_empty() {
            return Ok(None);
        }
        perch_core::ChangeRefSpec::sha_only(&commit.id)
            .map_err(|e| ForgeError::Decode(e.to_string()))?;
        Ok(Some(commit.id))
    }

    pub(super) async fn find_branch_change(
        &self,
        repo: &RepoKey,
        head_repo: &RepoKey,
        branch: &str,
        previous: Option<&str>,
    ) -> Result<Conditional<Option<PullRequest>>, ForgeError> {
        self.validate_repo(head_repo)?;
        let branch = crate::url::encode_project_path(branch);
        let url = self.project_url(
            repo,
            &format!("/merge_requests?state=opened&source_branch={branch}"),
        )?;
        let url = url.as_str();
        let branch = branch.as_str();
        self.conditional_read(previous, |validator| async move {
            let source: ProjectId = self
                .http
                .get_json(&self.project_url(head_repo, "")?)
                .await?;
            const MAX_BRANCH_LOOKUP_PAGES: usize = 5;
            let mut chosen = None;
            let recent = self.project_url(repo, &format!(
                "/merge_requests?state=all&source_branch={branch}&order_by=updated_at&sort=desc"
            ))?;
            for (url, opened_only) in [(url, true), (recent.as_str(), false)] {
                let mut page = Some(1);
                for _ in 0..MAX_BRANCH_LOOKUP_PAGES {
                    let Some(n) = page else { break };
                    let (rows, next) = self.page::<GitLabMergeRequest>(url, n).await?;
                    chosen = rows.into_iter().find(|mr| {
                        mr.source_project_id == Some(source.id) && (!opened_only || mr.state == "opened")
                    });
                    if chosen.is_some() {
                        break;
                    }
                    page = next;
                }
                if chosen.is_some() {
                    break;
                }
                if opened_only && page.is_some() {
                    return Err(ForgeError::Conflict(
                        "Too many merge requests share this branch name to identify its source project. Open the merge request by number or URL.".into()
                    ));
                }
            }
            let chosen = chosen.map(|mr| mr.into_pull_request(repo, Some(head_repo.clone())));
            Conditional::from_snapshot(chosen, validator.as_deref())
        })
        .await
    }

    pub(super) async fn create_mr(
        &self,
        req: CreateChangeRequest,
    ) -> Result<PullRequest, ForgeError> {
        let account = self.account_version()?;
        let source = req.head_repo.as_ref().unwrap_or(&req.repo);
        let url = self.project_url(source, "/merge_requests")?;
        let target = self.project_url(&req.repo, "")?;
        let title = if req.draft && !req.title.to_ascii_lowercase().starts_with("draft:") {
            format!("Draft: {}", req.title)
        } else {
            req.title
        };
        let mut payload = json!({
            "source_branch": req.head_branch,
            "target_branch": req.base_branch,
            "title": title,
            "description": req.body,
        });
        if source != &req.repo {
            let target: ProjectId = self
                .account_json(Method::GET, &target, None, account)
                .await?;
            payload["target_project_id"] = json!(target.id);
        }
        let mr: GitLabMergeRequest = self
            .account_json(Method::POST, &url, Some(&payload), account)
            .await?;
        Ok(mr.into_pull_request(&req.repo, Some(source.clone())))
    }

    pub(super) async fn merge_mr(
        &self,
        key: &SubjectKey,
        opts: MergeOptions,
    ) -> Result<MergeResult, ForgeError> {
        let url = self.mr_url(key)?;
        // The overview never allows Rebase, so a request for it is a caller
        // bug rather than a missing feature.
        if opts.method == MergeMethod::Rebase {
            return Err(ForgeError::InvalidRequest(
                "GitLab selects its rebase policy at the project level".into(),
            ));
        }
        if opts.admin_bypass {
            return Err(ForgeError::Unsupported(
                "GitLab cannot bypass merge checks per request",
            ));
        }
        if opts.head_sha.is_empty() {
            return Err(ForgeError::InvalidRequest(
                "a GitLab merge requires the expected head SHA".into(),
            ));
        }
        let mut payload = json!({
            "sha": opts.head_sha,
            "squash": opts.method == MergeMethod::Squash,
            "should_remove_source_branch": opts.delete_source_branch,
        });
        if opts.auto_merge {
            // Older v4 servers ignore unknown request fields. Use the older,
            // still-supported v4 spelling if the server version is unavailable.
            let field = if self.server_version().await.is_ok_and(|v| v >= (17, 11)) {
                "auto_merge"
            } else {
                "merge_when_pipeline_succeeds"
            };
            payload[field] = Value::Bool(true);
        }
        if let Some(message) = opts.commit_message.filter(|m| !m.title.is_empty()) {
            let text = if message.body.is_empty() {
                message.title
            } else {
                format!("{}\n\n{}", message.title, message.body)
            };
            payload[if opts.method == MergeMethod::Squash {
                "squash_commit_message"
            } else {
                "merge_commit_message"
            }] = Value::String(text);
        }
        let account = self.account_version()?;
        let mut response: Value = self
            .account_json(
                Method::PUT,
                &format!("{url}/merge"),
                Some(&payload),
                account,
            )
            .await?;
        if !opts.auto_merge {
            // CE may acknowledge an immediate merge before its worker finishes.
            // Read back the result without submitting a second merge.
            for millis in [200, 400, 800, 1600, 2000] {
                if !matches!(response["state"].as_str(), Some("opened" | "locked")) {
                    break;
                }
                if response["merge_error"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty())
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(millis)).await;
                response = self.account_json(Method::GET, &url, None, account).await?;
            }
        }
        if let Some(error) = response["merge_error"].as_str().filter(|s| !s.is_empty()) {
            return Err(ForgeError::Conflict(error.to_owned()));
        }
        let merged = response["state"] == "merged";
        let sha = if merged {
            // Fast-forward omits merge_commit_sha. A squash has its own SHA,
            // while an ordinary fast-forward advances to the source head.
            let sha = ["merge_commit_sha", "squash_commit_sha", "sha"]
                .into_iter()
                .find_map(|field| response[field].as_str().filter(|sha| !sha.is_empty()))
                .filter(|s| perch_core::ChangeRefSpec::sha_only(*s).is_ok())
                .ok_or_else(|| {
                    ForgeError::Decode(
                        "GitLab confirmed a merge without a valid resulting SHA".into(),
                    )
                })?;
            Some(sha.to_owned())
        } else {
            None
        };
        if !merged && opts.auto_merge {
            // CE 19.x still serializes the setting under its legacy REST name.
            let enabled = response
                .get("auto_merge_enabled")
                .and_then(Value::as_bool)
                .or_else(|| {
                    response
                        .get("merge_when_pipeline_succeeds")
                        .and_then(Value::as_bool)
                });
            if enabled != Some(true) {
                return Err(ForgeError::Conflict(
                    "GitLab did not enable auto-merge".into(),
                ));
            }
        }
        if !merged && !matches!(response["state"].as_str(), Some("locked" | "opened")) {
            return Err(ForgeError::Conflict(
                "GitLab did not accept the merge".into(),
            ));
        }
        Ok(MergeResult {
            merged,
            sha,
            message: if merged {
                "Merged"
            } else if opts.auto_merge {
                "Auto-merge enabled"
            } else {
                "Merge pending"
            }
            .into(),
        })
    }

    pub(super) fn mr_url(&self, key: &SubjectKey) -> Result<String, ForgeError> {
        if key.kind != ItemKind::PullRequest {
            return Err(ForgeError::InvalidRequest(
                "expected a GitLab merge request".into(),
            ));
        }
        self.subject_url(key)
    }

    pub(super) async fn description(
        &self,
        key: &SubjectKey,
        body: &str,
        kind: ItemKind,
    ) -> Result<UpdatedDescription, ForgeError> {
        if key.kind != kind {
            return Err(ForgeError::InvalidRequest(
                "wrong GitLab subject kind for description".into(),
            ));
        }
        let doc: Value = self
            .http
            .put_json(&self.subject_url(key)?, &json!({"description":body}))
            .await?;
        Ok(UpdatedDescription {
            body: match doc.get("description") {
                Some(Value::String(body)) => body.clone(),
                Some(Value::Null) => String::new(),
                _ => {
                    return Err(ForgeError::Decode(
                        "GitLab omitted the updated description".into(),
                    ))
                }
            },
            updated_at: doc["updated_at"]
                .as_str()
                .map(str::parse)
                .transpose()
                .map_err(|e: jiff::Error| ForgeError::Decode(e.to_string()))?,
        })
    }

    pub(super) async fn change_issue_state(
        &self,
        key: &SubjectKey,
        event: &str,
    ) -> Result<perch_core::Issue, ForgeError> {
        if key.kind != ItemKind::Issue {
            return Err(ForgeError::InvalidRequest("expected a GitLab issue".into()));
        }
        let updated: crate::types::GitLabIssue = self
            .http
            .put_json(&self.subject_url(key)?, &json!({"state_event":event}))
            .await?;
        let state = if event == "close" { "closed" } else { "opened" };
        if updated.iid != key.number || updated.state != state {
            return Err(ForgeError::Conflict(
                "GitLab did not confirm the requested issue state".into(),
            ));
        }
        let mut issue = updated.into_issue(&key.repo);
        if issue.html_url.is_none() {
            use perch_forge::Forge;
            issue.html_url = Some(self.web_url(&perch_forge::WebUrlTarget::Subject(key.clone())));
        }
        Ok(issue)
    }

    pub(super) async fn draft(&self, key: &SubjectKey, draft: bool) -> Result<(), ForgeError> {
        self.mr_url(key)?;
        let query = "mutation PerchSetDraft($project: ID!, $iid: String!, $draft: Boolean!) {
            mergeRequestSetDraft(input: { projectPath: $project, iid: $iid, draft: $draft }) {
                errors mergeRequest { draft }
            }
        }";
        let variables =
            json!({"project": key.repo.path(), "iid": key.number.to_string(), "draft": draft});
        let data = self.graphql(query, variables, None).await?;
        let payload = &data["mergeRequestSetDraft"];
        if let Some(errors) = payload["errors"].as_array().filter(|e| !e.is_empty()) {
            return Err(ForgeError::Graphql(
                errors
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("; "),
            ));
        }
        if payload["mergeRequest"]["draft"].as_bool() != Some(draft) {
            return Err(ForgeError::Conflict(
                "GitLab did not change the draft state".into(),
            ));
        }
        Ok(())
    }

    pub(super) async fn can_update_change(&self, key: &SubjectKey) -> Result<bool, ForgeError> {
        self.mr_url(key)?;
        let query = "query PerchReviewerRights($path: ID!, $iid: String!) {
            project(fullPath: $path) { mergeRequest(iid: $iid) { userPermissions { updateMergeRequest } } }
        }";
        let variables = json!({"path":key.repo.path(),"iid":key.number.to_string()});
        let data = match self
            .graphql_or_gap(query, variables, Some("updateMergeRequest"))
            .await
        {
            Ok(data) => data,
            // An older schema without the permission cannot confirm the right.
            Err(GraphqlFailure { gap: Some(_), .. })
            | Err(GraphqlFailure {
                error: ForgeError::Forbidden(_) | ForgeError::NotFound(_),
                ..
            }) => return Ok(false),
            Err(failure) => return Err(failure.error),
        };
        Ok(
            data["project"]["mergeRequest"]["userPermissions"]["updateMergeRequest"].as_bool()
                == Some(true),
        )
    }
    pub(super) async fn eligible_reviewers(
        &self,
        key: &SubjectKey,
        limit: usize,
    ) -> Result<Option<Vec<MentionableUser>>, ForgeError> {
        if !self.can_update_change(key).await? {
            return Ok(None);
        }
        self.project_users(&key.repo, limit).await.map(Some)
    }

    pub(super) async fn set_assignee(
        &self,
        key: &SubjectKey,
        login: &str,
        assign: bool,
    ) -> Result<perch_core::Assigned, ForgeError> {
        self.validate_repo(&key.repo)?;
        let (operation, input, subject) = match key.kind {
            ItemKind::Issue => ("issueSetAssignees", "IssueSetAssigneesInput", "issue"),
            ItemKind::PullRequest => (
                "mergeRequestSetAssignees",
                "MergeRequestSetAssigneesInput",
                "mergeRequest",
            ),
        };
        // APPEND/REMOVE changes only this user, including when another client is editing.
        let query = format!(
            "mutation PerchAssignee($input: {input}!) {{
                result: {operation}(input: $input) {{ errors subject: {subject} {{
                    iid updatedAt assignees {{ nodes {{ username }} }} }} }}
            }}"
        );
        let variables = json!({ "input": {
            "projectPath": key.repo.path(), "iid": key.number.to_string(),
            "assigneeUsernames": [login], "operationMode": if assign { "APPEND" } else { "REMOVE" },
        }});
        let data = self.graphql(&query, variables, None).await?;
        let result = &data["result"];
        if let Some(errors) = result["errors"]
            .as_array()
            .filter(|errors| !errors.is_empty())
        {
            return Err(ForgeError::Graphql(
                errors
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("; "),
            ));
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Receipt {
            iid: String,
            updated_at: jiff::Timestamp,
            assignees: Assignees,
        }
        #[derive(Deserialize)]
        struct Assignees {
            nodes: Vec<GitLabUser>,
        }
        let receipt: Receipt = serde_json::from_value(result["subject"].clone())
            .map_err(|e| ForgeError::Decode(format!("GitLab assignee response: {e}")))?;
        if receipt.iid.parse::<u64>().ok() != Some(key.number) {
            return Err(ForgeError::Conflict(
                "GitLab returned another subject's assignees".into(),
            ));
        }
        Ok(perch_core::Assigned {
            assignees: receipt
                .assignees
                .nodes
                .into_iter()
                .map(|user| user.username)
                .collect(),
            updated_at: receipt.updated_at,
        })
    }

    pub(super) async fn project_users(
        &self,
        repo: &RepoKey,
        limit: usize,
    ) -> Result<Vec<MentionableUser>, ForgeError> {
        let mut members = Vec::new();
        let mut page = Some(1);
        let url = self.project_url(repo, "/users")?;
        while let Some(n) = page.filter(|_| members.len() < limit) {
            let (users, next) = self.page::<GitLabUser>(&url, n).await?;
            members.extend(users.into_iter().take(limit - members.len()).map(|u| {
                MentionableUser {
                    mention_username: None,
                    bitbucket_account: None,
                    login: u.username,
                    name: u.name,
                    avatar_url: u.avatar_url.unwrap_or_default(),
                }
            }));
            page = next;
        }
        Ok(members)
    }
}

#[cfg(test)]
mod tests {
    use perch_core::{Config, RepoKey};
    use perch_forge::{Forge, ForgeError};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use crate::GitLabForge;

    #[tokio::test]
    async fn merge_base_reads_commit_id_and_maps_400_and_404_to_none() {
        let base = "a".repeat(40);
        let head = "b".repeat(40);
        let unrelated = "c".repeat(40);
        let missing = "e".repeat(40);
        let expected_mb = "d".repeat(40);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ok_path = format!(
            "/api/v4/projects/group%2Fapp/repository/merge_base?refs[]={base}&refs[]={head}"
        );
        let unrelated_path = format!(
            "/api/v4/projects/group%2Fapp/repository/merge_base?refs[]={unrelated}&refs[]={head}"
        );
        let missing_path = format!(
            "/api/v4/projects/group%2Fapp/repository/merge_base?refs[]={missing}&refs[]={head}"
        );
        let mb_reply = expected_mb.clone();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap();
                let (status, body) = if path == ok_path {
                    ("200 OK", serde_json::json!({ "id": mb_reply }).to_string())
                } else if path == unrelated_path {
                    (
                        "400 Bad Request",
                        r#"{"message":"Could not find merge base"}"#.to_string(),
                    )
                } else if path == missing_path {
                    (
                        "404 Not Found",
                        r#"{"message":"404 Commit Not Found"}"#.to_string(),
                    )
                } else {
                    panic!("unexpected path: {path}");
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let cfg = Config::parse(&format!(
            "[forge.providers.lab]\nkind='gitlab'\nhost='gitlab.example'\napi_url='http://{addr}/api/v4'\n[forge.providers.lab.auth]\ntoken='glpat-test'"
        ))
        .unwrap()
        .forge_by_id("lab")
        .unwrap();
        let forge = GitLabForge::from_config(&cfg).unwrap();
        let repo = RepoKey::new("gitlab.example", "group/app").unwrap();
        let lookup = forge
            .merge_base()
            .expect("GitLab implements MergeBaseForge");

        assert_eq!(
            lookup.merge_base(&repo, &base, &head).await.unwrap(),
            Some(expected_mb)
        );
        assert_eq!(
            lookup.merge_base(&repo, &unrelated, &head).await.unwrap(),
            None
        );
        assert_eq!(
            lookup.merge_base(&repo, &missing, &head).await.unwrap(),
            None
        );
        assert!(matches!(
            lookup.merge_base(&repo, "bad-sha", &head).await,
            Err(ForgeError::InvalidRequest(_))
        ));
        server.await.unwrap();
    }
}
