//! Capabilities shared by Bitbucket's two REST dialects.
use super::*;
use perch_core::{HistoryPage, HistoryStream, HistorySubject, ItemSubject, MergeResult};
use perch_forge::{
    HistoryForge, MergeFeatures, MergeOptions, ParticipantForge, RemoteFileForge,
    RepositoryMetaForge, ReviewerForge, SubjectParticipants,
};
use std::collections::HashSet;

impl MergeForge for BitbucketForge {
    fn features(&self) -> MergeFeatures {
        MergeFeatures {
            auto_merge: self.dialect == Dialect::DataCenter && self.dc_auto_merge_supported(),
            admin_bypass: false,
        }
    }

    fn merge_change_request<'a>(
        &'a self,
        key: &'a SubjectKey,
        opts: MergeOptions,
    ) -> BoxFuture<'a, Result<MergeResult, ForgeError>> {
        Box::pin(async move {
            self.subject_url(key)?;
            let features = MergeForge::features(self);
            if opts.admin_bypass {
                return Err(ForgeError::Unsupported("Bitbucket merge admin bypass"));
            }
            if opts.auto_merge && !features.auto_merge {
                return Err(ForgeError::Unsupported("Bitbucket auto-merge"));
            }
            ChangeRefSpec::sha_only(&opts.head_sha)
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            match self.dialect {
                Dialect::Cloud => self.cloud_merge(key, opts).await,
                Dialect::DataCenter => self.dc_merge(key, opts).await,
            }
        })
    }
}

impl RepositoryMetaForge for BitbucketForge {
    fn fork_root<'a>(&'a self, repo: &'a RepoKey) -> BoxFuture<'a, Result<RepoKey, ForgeError>> {
        self.fork_root_within(repo, &|_| true)
    }

    fn fork_root_within<'a>(
        &'a self,
        repo: &'a RepoKey,
        owns: &'a (dyn Fn(&RepoKey) -> bool + Sync),
    ) -> BoxFuture<'a, Result<RepoKey, ForgeError>> {
        Box::pin(async move {
            let mut current = repo.clone();
            let mut seen = HashSet::new();
            self.http.resolve_credentials().await?;
            let version = self.credential_version();
            loop {
                if !seen.insert(current.clone()) || seen.len() > 100 {
                    return Err(ForgeError::Decode("invalid Bitbucket fork ancestry".into()));
                }
                if !owns(&current) || self.credential_version() != version {
                    return Err(ForgeError::InvalidRequest(
                        "fork belongs to another Bitbucket connection".into(),
                    ));
                }
                let parent = match self.dialect {
                    Dialect::Cloud => self.cloud_parent(&current).await?,
                    Dialect::DataCenter => self.dc_parent(&current).await?,
                };
                match parent {
                    Some(parent) => current = parent,
                    None => return Ok(current),
                }
            }
        })
    }

    fn repository_size_kb<'a>(
        &'a self,
        repo: &'a RepoKey,
    ) -> BoxFuture<'a, Result<u64, ForgeError>> {
        Box::pin(async move {
            match self.dialect {
                Dialect::Cloud => self.cloud_repository_size_kb(repo).await,
                Dialect::DataCenter => self.dc_repository_size_kb(repo).await,
            }
        })
    }
}

impl RemoteFileForge for BitbucketForge {
    fn read_file<'a>(
        &'a self,
        repo: &'a RepoKey,
        git_ref: &'a str,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ForgeError>> {
        Box::pin(async move {
            match self.dialect {
                Dialect::Cloud => self.cloud_read_file(repo, git_ref, path).await,
                Dialect::DataCenter => self.dc_read_file(repo, git_ref, path).await,
            }
        })
    }
    fn commit_file<'a>(
        &'a self,
        repo: &'a RepoKey,
        branch: &'a str,
        expected_head_sha: &'a str,
        path: &'a str,
        contents: &'a str,
        message: &'a str,
    ) -> BoxFuture<'a, Result<String, ForgeError>> {
        Box::pin(async move {
            ChangeRefSpec::sha_only(expected_head_sha)
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            match self.dialect {
                Dialect::Cloud => {
                    self.cloud_commit_file(repo, branch, expected_head_sha, path, contents, message)
                        .await
                }
                Dialect::DataCenter => {
                    self.dc_commit_file(repo, branch, expected_head_sha, path, contents, message)
                        .await
                }
            }
        })
    }
}

impl ParticipantForge for BitbucketForge {
    fn fetch_participants<'a>(
        &'a self,
        subjects: &'a [(RepoKey, ItemKind, u64)],
    ) -> BoxFuture<'a, Result<SubjectParticipants, ForgeError>> {
        Box::pin(async move {
            let mut result = Vec::new();
            for (repo, kind, number) in subjects {
                let key = SubjectKey::new(repo.clone(), *kind, *number);
                let actors = match self.dialect {
                    Dialect::Cloud => self.cloud_participants(&key).await?,
                    Dialect::DataCenter => self.dc_participants(&key).await?,
                };
                result.push(((repo.clone(), *kind, *number), actors));
            }
            Ok(result)
        })
    }
}

impl ReviewerForge for BitbucketForge {
    fn set_requested_reviewers<'a>(
        &'a self,
        key: &'a SubjectKey,
        reviewers: &'a [String],
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            match self.dialect {
                Dialect::Cloud => self.cloud_set_reviewers(key, reviewers).await,
                Dialect::DataCenter => self.dc_set_reviewers(key, reviewers).await,
            }
        })
    }
    fn requestable_reviewers<'a>(
        &'a self,
        key: &'a SubjectKey,
        limit: usize,
    ) -> BoxFuture<'a, Result<Option<Vec<MentionableUser>>, ForgeError>> {
        Box::pin(async move {
            self.subject_url(key)?;
            let users = match self.dialect {
                Dialect::Cloud => match self.cloud_pr(key).await {
                    Ok(_) | Err(ForgeError::NotFound(_) | ForgeError::Forbidden(_)) => {
                        self.cloud_users(&key.repo, "", limit).await
                    }
                    Err(e) => Err(e),
                },
                Dialect::DataCenter => self.dc_users(&key.repo, "", limit).await,
            };
            match users {
                Err(ForgeError::Forbidden(_)) => Ok(None),
                result => result.map(Some),
            }
        })
    }
}

impl HistoryForge for BitbucketForge {
    fn lists_full_history(&self) -> bool {
        self.dialect == Dialect::DataCenter
    }
    fn history_page<'a>(
        &'a self,
        repo: &'a RepoKey,
        stream: HistoryStream,
        since: Option<Timestamp>,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<HistoryPage, ForgeError>> {
        Box::pin(async move {
            if stream != HistoryStream::Items {
                return Ok(HistoryPage {
                    subjects: Vec::new(),
                    next_path: None,
                });
            }
            if self.dialect == Dialect::Cloud {
                return self.cloud_history_page(repo, since, cursor).await;
            }
            let query = BrowseQuery {
                repos: vec![repo.clone()],
                kind: Some(ItemKind::PullRequest),
                state: Some(perch_forge::FilterState::All),
                sort: perch_forge::BrowseSort::UpdatedAsc,
                limit: Some(100),
                ..Default::default()
            };
            let page = self.browse_prs(&query, cursor, false).await?;
            Ok(HistoryPage {
                subjects: page
                    .hits
                    .into_iter()
                    .map(|hit| HistorySubject {
                        kind: hit.kind,
                        number: hit.number,
                    })
                    .collect(),
                next_path: page.next_cursor,
            })
        })
    }
    fn fetch_history_subject<'a>(
        &'a self,
        repo: &'a RepoKey,
        canonical: &'a RepoKey,
        entry: HistorySubject,
    ) -> BoxFuture<'a, Result<Option<(ItemSubject, Discussion)>, ForgeError>> {
        Box::pin(async move {
            let key = SubjectKey::new(canonical.clone(), entry.kind, entry.number);
            let mut pull = match self.fetch_change_request(&key).await {
                Ok(pull) => pull,
                Err(not_found @ ForgeError::NotFound(_)) => {
                    // Never delete an archived PR due to a sub-endpoint 404 (such
                    // as `/commits` or `/commit/{sha}`). Confirm the PR endpoint
                    // itself returns 404 while the repository still exists.
                    let subject_url = self.subject_url(&key)?;
                    match self.http.get_json::<serde_json::Value>(&subject_url).await {
                        Err(perch_forge::HttpError::NotFound(_)) => {
                            match self.dialect {
                                Dialect::Cloud => self.cloud_parent(canonical).await?,
                                Dialect::DataCenter => self.dc_parent(canonical).await?,
                            };
                            return Ok(None);
                        }
                        Ok(_) => return Err(not_found),
                        Err(e) => return Err(e.into()),
                    }
                }
                Err(e) => return Err(e),
            };
            let discussion = self.fetch_discussion(&key).await?;
            pull.repo = repo.clone();
            Ok(Some((ItemSubject::PullRequest(pull), discussion)))
        })
    }
}
