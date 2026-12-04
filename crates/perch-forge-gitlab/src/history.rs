//! Project history. GitLab's issue and merge-request IID sequences are independent.
use super::{Forge, ForgeError, GitLabForge, RepoKey};
use perch_core::{
    history::{HistoryPage, HistoryStream, HistorySubject},
    Discussion, ItemKind, ItemSubject, SubjectKey,
};
use perch_forge::{BoxFuture, HistoryForge, IssueForge};
use serde::Deserialize;

impl HistoryForge for GitLabForge {
    fn lists_full_history(&self) -> bool {
        true
    }

    fn history_repository<'a>(
        &'a self,
        repo: &'a RepoKey,
    ) -> BoxFuture<'a, Result<RepoKey, ForgeError>> {
        Box::pin(async move {
            #[derive(Deserialize)]
            struct Project {
                path_with_namespace: String,
            }
            let project: Project = self.http.get_json(&self.project_url(repo, "")?).await?;
            RepoKey::new(repo.host(), &project.path_with_namespace)
                .map_err(|e| ForgeError::Decode(e.to_string()))
        })
    }

    fn history_page<'a>(
        &'a self,
        repo: &'a RepoKey,
        stream: HistoryStream,
        _since: Option<jiff::Timestamp>,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<HistoryPage, ForgeError>> {
        Box::pin(async move {
            if stream != HistoryStream::Items {
                return Ok(HistoryPage {
                    subjects: vec![],
                    next_path: None,
                });
            }
            // A subject timestamp isn't a change feed for edits to older notes.
            // Revisit project history on each opt-in sync to catch those edits.
            let (endpoint, page) = cursor
                .unwrap_or("issues:1")
                .split_once(':')
                .ok_or_else(|| ForgeError::InvalidRequest("invalid history cursor".into()))?;
            let kind = match endpoint {
                "issues" => ItemKind::Issue,
                "merge_requests" => ItemKind::PullRequest,
                _ => {
                    return Err(ForgeError::InvalidRequest(
                        "invalid history collection".into(),
                    ))
                }
            };
            let page = page
                .parse::<u64>()
                .ok()
                .filter(|p| *p > 0)
                .ok_or_else(|| ForgeError::InvalidRequest("invalid history page".into()))?;
            let url=self.project_url(repo,&format!("/{endpoint}?scope=all&state=all&order_by=created_at&sort=asc&per_page=100&page={page}"))?;
            let response = self.http.send(http::Method::GET, &url, None, &[]).await?;
            #[derive(Deserialize)]
            struct Entry {
                iid: u64,
            }
            let entries: Vec<Entry> = serde_json::from_slice(&response.body)
                .map_err(|e| ForgeError::Decode(e.to_string()))?;
            let next = match response.headers.get("x-next-page") {
                Some(header) => {
                    let h = header
                        .to_str()
                        .map_err(|_| ForgeError::Decode("invalid history next page".into()))?;
                    if h.is_empty() {
                        None
                    } else {
                        Some(h.parse::<u64>().ok().filter(|n| *n > page).ok_or_else(|| {
                            ForgeError::Decode("invalid history next page".into())
                        })?)
                    }
                }
                None if entries.len() == 100 => Some(
                    page.checked_add(1)
                        .ok_or_else(|| ForgeError::Decode("invalid history page".into()))?,
                ),
                None => None,
            };
            let next_path = next
                .map(|p| format!("{endpoint}:{p}"))
                .or_else(|| (kind == ItemKind::Issue).then(|| "merge_requests:1".into()));
            Ok(HistoryPage {
                subjects: entries
                    .into_iter()
                    .map(|entry| HistorySubject {
                        kind,
                        number: entry.iid,
                    })
                    .collect(),
                next_path,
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
            let snapshot = async {
                match entry.kind {
                    ItemKind::Issue => {
                        let mut result = self.fetch_issue_view(&key).await?;
                        result.issue.repo = repo.clone();
                        let discussion = result.discussion.ok_or_else(|| {
                            ForgeError::Forbidden("cannot read GitLab issue discussion".into())
                        })?;
                        Ok((ItemSubject::Issue(result.issue), discussion))
                    }
                    ItemKind::PullRequest => {
                        let (mut pull, discussion) = tokio::try_join!(
                            self.fetch_change_request(&key),
                            self.fetch_discussion(&key)
                        )?;
                        pull.repo = repo.clone();
                        Ok((ItemSubject::PullRequest(pull), discussion))
                    }
                }
            }
            .await;
            let (subject, discussion) = match snapshot {
                Err(error @ ForgeError::NotFound(_)) => {
                    // A discussion endpoint can fail independently of its parent.
                    // Retain the archive unless the subject itself is missing.
                    match self
                        .http
                        .send(http::Method::GET, &self.subject_url(&key)?, None, &[])
                        .await
                        .map_err(ForgeError::from)
                    {
                        Ok(_) => return Err(error),
                        Err(ForgeError::NotFound(_)) => {}
                        Err(error) => return Err(error),
                    }
                    match self.history_repository(canonical).await {
                        Ok(project) if project == *canonical => return Ok(None),
                        Ok(_) => {
                            return Err(ForgeError::Conflict(
                                "GitLab project moved during history sync".into(),
                            ))
                        }
                        Err(ForgeError::NotFound(_)) => {
                            return Err(ForgeError::Forbidden(
                                "GitLab project is no longer accessible during history sync".into(),
                            ))
                        }
                        Err(error) => return Err(error),
                    }
                }
                result => result?,
            };
            if subject.number() != entry.number {
                return Err(ForgeError::Conflict(
                    "GitLab history subject changed identity".into(),
                ));
            }
            Ok(Some((subject, discussion)))
        })
    }
}
