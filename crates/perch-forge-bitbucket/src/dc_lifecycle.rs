//! Versioned writes and merge policy for Bitbucket Data Center.
use super::*;
use perch_core::{MergeMethod, MergeResult};
use perch_forge::{CredentialVersion, MergeOptions, UpdatedDescription};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

impl BitbucketForge {
    pub(super) fn dc_draft_supported(&self) -> bool {
        self.dc_feature_level.load(Ordering::Relaxed) >= 1
    }
    pub(super) fn dc_auto_merge_supported(&self) -> bool {
        self.dc_feature_level.load(Ordering::Relaxed) >= 2
    }
    pub(super) async fn probe_dc_version(&self) {
        let url = format!("{}/application-properties", self.api_base);
        if let Ok(properties) = self.http.get_json::<Value>(&url).await {
            let Some(version) = properties["version"].as_str() else {
                return;
            };
            let mut parts = version.split('.').map(str::parse::<u32>);
            if let (Some(Ok(major)), Some(Ok(minor))) = (parts.next(), parts.next()) {
                self.dc_feature_level.store(
                    if major >= 9 {
                        2
                    } else if (major, minor) >= (8, 18) {
                        1
                    } else {
                        0
                    },
                    Ordering::Relaxed,
                );
            }
        }
    }

    pub(super) fn dc_create_payload(&self, req: &CreateChangeRequest) -> Result<Value, ForgeError> {
        let reference = |repo: &RepoKey, branch: &str| {
            self.repo_parts(repo)?;
            let (project, slug) = repo.path().split_once('/').ok_or_else(|| {
                ForgeError::InvalidRequest("invalid Bitbucket repository path".into())
            })?;
            Ok::<_, ForgeError>(
                json!({"id":format!("refs/heads/{branch}"),"repository":{"slug":slug,"project":{"key":project}}}),
            )
        };
        let mut payload = json!({"title":req.title,"description":req.body,
            "fromRef":reference(req.head_repo.as_ref().unwrap_or(&req.repo),&req.head_branch)?,
            "toRef":reference(&req.repo,&req.base_branch)?});
        if req.draft {
            payload["draft"] = true.into();
        }
        Ok(payload)
    }

    pub(super) async fn dc_read_pr(
        &self,
        key: &SubjectKey,
    ) -> Result<(Value, CredentialVersion), ForgeError> {
        self.http.resolve_credentials().await?;
        let revision = self.credential_version().ok_or_else(|| {
            ForgeError::Conflict("Bitbucket credentials changed before pull request lookup".into())
        })?;
        let response = self
            .http
            .send_for_credentials(Method::GET, &self.subject_url(key)?, None, revision)
            .await?;
        let value: Value = serde_json::from_slice(&response.body)
            .map_err(|e| ForgeError::Decode(e.to_string()))?;
        if value["id"].as_u64() != Some(key.number) || value["version"].as_u64().is_none() {
            return Err(ForgeError::Decode(
                "Bitbucket returned a different or unversioned pull request".into(),
            ));
        }
        Ok((value, revision))
    }
    pub(super) async fn dc_write(
        &self,
        method: Method,
        url: &str,
        payload: &Value,
        revision: CredentialVersion,
    ) -> Result<Value, ForgeError> {
        let bytes =
            serde_json::to_vec(payload).map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        let response = self
            .http
            .send_for_credentials(method, url, Some(&bytes), revision)
            .await?;
        if response.body.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&response.body).map_err(|e| ForgeError::Decode(e.to_string()))
    }
    pub(super) async fn dc_update_pr(
        &self,
        key: &SubjectKey,
        mut patch: Value,
    ) -> Result<Value, ForgeError> {
        let (before, revision) = self.dc_read_pr(key).await?;
        patch["version"] = before["version"].clone();
        // Bitbucket treats an omitted reviewers array as an empty replacement.
        for field in ["title", "description", "toRef", "reviewers", "draft"] {
            if patch.get(field).is_none() && before.get(field).is_some() {
                patch[field] = before[field].clone();
            }
        }
        let response = self
            .dc_write(Method::PUT, &self.subject_url(key)?, &patch, revision)
            .await?;
        if response["id"].as_u64() != Some(key.number) {
            return Err(ForgeError::Decode(
                "Bitbucket updated a different pull request".into(),
            ));
        }
        Ok(response)
    }

    pub(super) async fn dc_update_description(
        &self,
        key: &SubjectKey,
        body: &str,
    ) -> Result<UpdatedDescription, ForgeError> {
        let pr = self.dc_update_pr(key, json!({"description":body})).await?;
        Ok(UpdatedDescription {
            body: pr["description"].as_str().unwrap_or_default().into(),
            updated_at: pr["updatedDate"]
                .as_i64()
                .and_then(|t| Timestamp::from_millisecond(t).ok()),
        })
    }

    pub(super) async fn dc_set_reviewers(
        &self,
        key: &SubjectKey,
        logins: &[String],
    ) -> Result<(), ForgeError> {
        let mut users = Vec::new();
        for login in logins {
            let name = self
                .dc_user(login)
                .await?
                .and_then(|u| u.name)
                .ok_or_else(|| {
                    ForgeError::InvalidRequest(format!("unknown Bitbucket reviewer {login}"))
                })?;
            users.push(json!({"user":{"name":name}}));
        }
        self.dc_update_pr(key, json!({"reviewers":users})).await?;
        Ok(())
    }

    pub(super) async fn dc_state(
        &self,
        key: &SubjectKey,
        action: ChangeStateAction,
    ) -> Result<PullRequest, ForgeError> {
        let (pr, revision) = self.dc_read_pr(key).await?;
        let verb = match action {
            ChangeStateAction::Close => "decline",
            ChangeStateAction::Reopen => "reopen",
        };
        let url = format!("{}/{verb}", self.subject_url(key)?);
        let updated = self
            .dc_write(
                Method::POST,
                &url,
                &json!({"version":pr["version"]}),
                revision,
            )
            .await?;
        let row: DcPr =
            serde_json::from_value(updated).map_err(|e| ForgeError::Decode(e.to_string()))?;
        row.into_pull_request(&key.repo, self.subject_web(&key.repo, key.number))
    }

    async fn dc_strategies(&self, repo: &RepoKey) -> Result<Vec<String>, ForgeError> {
        let settings: Value = self
            .http
            .get_json(&format!(
                "{}/settings/pull-requests",
                self.dc_repo_url(repo)?
            ))
            .await?;
        let strategies = settings
            .pointer("/mergeConfig/strategies")
            .and_then(Value::as_array)
            .ok_or_else(|| ForgeError::Decode("Bitbucket did not list merge strategies".into()))?;
        Ok(strategies
            .iter()
            .filter(|s| s["enabled"] == true)
            .filter_map(|s| s["id"].as_str().map(str::to_owned))
            .collect())
    }

    pub(super) async fn dc_overview(
        &self,
        key: &SubjectKey,
    ) -> Result<PullRequestOverview, ForgeError> {
        let pr = self.fetch_change_request(key).await?;
        let url = format!("{}/merge", self.subject_url(key)?);
        let merge: Value = if pr.is_open() {
            self.http.get_json(&url).await?
        } else {
            Value::Null
        };
        let checks = if pr.head_sha.is_empty() {
            Checks {
                state: CheckState::Unknown,
                url: None,
                runs: Vec::new(),
            }
        } else {
            self.fetch_checks(key, &pr.head_sha).await?
        };
        let allowed = self.dc_strategies(&key.repo).await?;
        let clean = merge["outcome"] == "CLEAN";
        let conflict = merge["conflicted"] == true;
        let can_merge = merge["canMerge"].as_bool();
        let write = self.dc_can_write(&key.repo).await?;
        let cross_repo = pr.head_repo.as_ref().filter(|head| *head != &key.repo);
        let head_write = match cross_repo {
            Some(head) => self.dc_can_write(head).await?,
            None => write,
        };
        let (auto_merge_allowed, auto_merge_enabled) =
            if self.dc_auto_merge_supported() && pr.is_open() {
                let allowed = match self
                    .http
                    .get_json::<Value>(&format!(
                        "{}/settings/auto-merge",
                        self.dc_repo_url(&key.repo)?
                    ))
                    .await
                    .map_err(ForgeError::from)
                {
                    Ok(settings) => settings["enabled"].as_bool(),
                    Err(ForgeError::NotFound(_) | ForgeError::Forbidden(_)) => None,
                    Err(err) => return Err(err),
                };
                let enabled = if allowed == Some(false) {
                    false
                } else {
                    match self
                        .http
                        .get_json::<Value>(&format!("{}/auto-merge", self.subject_url(key)?))
                        .await
                        .map_err(ForgeError::from)
                    {
                        Ok(_) => true,
                        Err(ForgeError::NotFound(_) | ForgeError::Forbidden(_)) => false,
                        Err(err) => return Err(err),
                    }
                };
                (allowed, enabled)
            } else {
                (Some(false), false)
            };
        Ok(PullRequestOverview {
            review_decision: pr.review_decision,
            mergeable: if conflict {
                MergeableState::Conflicting
            } else if clean {
                MergeableState::Mergeable
            } else {
                MergeableState::Unknown
            },
            merge_state: if pr.draft {
                MergeState::Draft
            } else if conflict {
                MergeState::Dirty
            } else if can_merge == Some(false) {
                MergeState::Blocked
            } else if clean {
                MergeState::Clean
            } else {
                MergeState::Unknown
            },
            viewer_can_merge: Some(write),
            viewer_can_merge_as_admin: false,
            viewer_can_update_change: if write {
                Some(true)
            } else {
                self.dc_viewer()
                    .await
                    .ok()
                    .map(|v| v.login == pr.author_login)
            },
            viewer_permission: Some(if write {
                perch_core::RepositoryPermission::Write
            } else {
                perch_core::RepositoryPermission::Read
            }),
            allowed_merge_methods: MergeMethods {
                merge: strategy(MergeMethod::Merge, &allowed).is_some(),
                squash: strategy(MergeMethod::Squash, &allowed).is_some(),
                rebase: strategy(MergeMethod::Rebase, &allowed).is_some(),
            },
            auto_merge_allowed,
            auto_merge_enabled,
            checks,
            head_sha: pr.head_sha,
            squash_message: Default::default(),
            merge_message: Default::default(),
            cross_repository: cross_repo.is_some(),
            maintainer_can_modify: cross_repo.is_some() && head_write,
        })
    }

    pub(super) async fn dc_merge(
        &self,
        key: &SubjectKey,
        options: MergeOptions,
    ) -> Result<MergeResult, ForgeError> {
        if options.admin_bypass || (options.auto_merge && !self.dc_auto_merge_supported()) {
            return Err(ForgeError::Unsupported("Bitbucket Data Center merge mode"));
        }
        if options.delete_source_branch {
            return Err(ForgeError::InvalidRequest(
                "Data Center merge cannot delete the source branch".into(),
            ));
        }
        ChangeRefSpec::sha_only(&options.head_sha)
            .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        let strategies = self.dc_strategies(&key.repo).await?;
        let id = strategy(options.method, &strategies).ok_or_else(|| {
            ForgeError::InvalidRequest("merge method disabled for this repository".into())
        })?;
        let (pr, revision) = self.dc_read_pr(key).await?;
        if pr.pointer("/fromRef/latestCommit").and_then(Value::as_str)
            != Some(options.head_sha.as_str())
        {
            return Err(ForgeError::Conflict(
                "the pull request head changed; refresh before merging".into(),
            ));
        }
        let mut payload =
            json!({"version":pr["version"],"strategyId":id,"autoMerge":options.auto_merge});
        if let Some(message) = options.commit_message {
            payload["message"] = format!("{}\n\n{}", message.title, message.body)
                .trim_end()
                .into();
            payload["autoSubject"] = false.into();
        }
        let result = self
            .dc_write(
                Method::POST,
                &format!("{}/merge", self.subject_url(key)?),
                &payload,
                revision,
            )
            .await?;
        if result["id"].as_u64() != Some(key.number) {
            return Err(ForgeError::Decode(
                "Bitbucket returned a different pull request after merge".into(),
            ));
        }
        let merged = result["state"] == "MERGED";
        if !merged && !options.auto_merge {
            return Err(ForgeError::Conflict(
                "Bitbucket did not merge the pull request".into(),
            ));
        }
        Ok(MergeResult {
            merged,
            sha: merged
                .then(|| {
                    result
                        .pointer("/properties/mergeCommit/id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .flatten(),
            message: if merged {
                "Merged"
            } else {
                "Auto-merge requested"
            }
            .into(),
        })
    }
}

fn strategy(method: MergeMethod, allowed: &[String]) -> Option<&str> {
    let choices: &[&str] = match method {
        MergeMethod::Merge => &["no-ff", "ff", "ff-only"],
        MergeMethod::Squash => &["squash", "squash-ff-only"],
        MergeMethod::Rebase => &["rebase-no-ff", "rebase-ff-only"],
    };
    choices
        .iter()
        .find(|choice| allowed.iter().any(|s| s == **choice))
        .copied()
}
