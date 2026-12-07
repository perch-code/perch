use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::time::Instant;

use super::*;
use perch_forge::{merge_browse_pages, BrowseSort};

/// One project/kind stream. Mentioned targets are looked up from GitLab's own
/// To-Dos so mentions in discussion notes also match, including completed To-Dos.
#[derive(serde::Serialize)]
struct Source {
    repo: Option<RepoKey>,
    kind: ItemKind,
    iids: Vec<u64>,
    state: Option<FilterState>,
}

/// The membership of a Mentioned search stays fixed while paging. Only IDs
/// are retained. Titles, permissions and state still come from the live API.
pub(super) struct MentionSearch {
    id: u64,
    query: BrowseQuery,
    version: perch_forge::CredentialVersion,
    created: Instant,
    sources: Arc<Vec<Source>>,
}
pub(super) type MentionSearches = std::sync::Mutex<VecDeque<MentionSearch>>;

impl GitLabForge {
    async fn mentioned_ids(
        &self,
        repos: &[RepoKey],
    ) -> Result<BTreeMap<(RepoKey, ItemKind), BTreeSet<u64>>, ForgeError> {
        let mut scopes = Vec::new();
        if repos.is_empty() {
            scopes.push(String::new());
        }
        for repo in repos {
            #[derive(serde::Deserialize)]
            struct Project {
                id: u64,
            }
            let project: Project = self.http.get_json(&self.project_url(repo, "")?).await?;
            scopes.push(format!("&project_id={}", project.id));
        }
        let mut mentions = BTreeMap::<_, BTreeSet<_>>::new();
        for scope in scopes {
            for (state, pages) in [("pending", 10), ("done", 5)] {
                for action in ["mentioned", "directly_addressed"] {
                    let url = format!(
                        "{}/todos?state={state}&action={action}{scope}",
                        self.api_base
                    );
                    let mut page = 1;
                    for _ in 0..pages {
                        let (rows, next) = self.page_size::<GitLabTodo>(&url, page, 100).await?;
                        for row in rows {
                            if row.action_name != action {
                                continue;
                            }
                            let (Some(kind), Some(iid), Some(project)) =
                                (row.item_kind(), row.target_iid(), row.project)
                            else {
                                continue;
                            };
                            let repo = RepoKey::new(self.host(), &project.path_with_namespace)
                                .map_err(|e| ForgeError::Decode(e.to_string()))?;
                            if repos.is_empty() || repos.binary_search(&repo).is_ok() {
                                mentions.entry((repo, kind)).or_default().insert(iid);
                            }
                        }
                        let Some(n) = next else { break };
                        page = n;
                    }
                }
            }
        }
        Ok(mentions)
    }

    async fn browse_sources(&self, query: &BrowseQuery) -> Result<Vec<Source>, ForgeError> {
        let mut repos = query.repos.clone();
        repos.sort();
        repos.dedup();
        for repo in &repos {
            self.validate_repo(repo)?;
        }
        let mut sources = Vec::new();
        let mut add = |repo: Option<RepoKey>, kind: ItemKind, iids: &[u64]| {
            if query.kind.is_some_and(|want| want != kind)
                || (kind == ItemKind::Issue
                    && (query.state == Some(FilterState::Merged)
                        || query.involvement == Involvement::ReviewRequestedFromMe))
            {
                return;
            }
            let mut source = |state| {
                sources.push(Source {
                    repo: repo.clone(),
                    kind,
                    iids: iids.to_vec(),
                    state,
                })
            };
            if query.state == Some(FilterState::ClosedOrMerged) {
                source(Some(FilterState::Closed));
                if kind == ItemKind::PullRequest {
                    source(Some(FilterState::Merged));
                }
            } else {
                source(query.state);
            }
        };
        if query.involvement == Involvement::MentioningMe {
            for ((repo, kind), ids) in self.mentioned_ids(&repos).await? {
                for batch in ids.into_iter().collect::<Vec<_>>().chunks(80) {
                    add(Some(repo.clone()), kind, batch);
                }
            }
        } else {
            let scopes: Vec<_> = if repos.is_empty() {
                vec![None]
            } else {
                repos.into_iter().map(Some).collect()
            };
            for repo in scopes {
                for kind in [ItemKind::Issue, ItemKind::PullRequest] {
                    add(repo.clone(), kind, &[]);
                }
            }
        }
        Ok(sources)
    }

    async fn mention_search(
        &self,
        query: &BrowseQuery,
        session: Option<u64>,
    ) -> Result<(u64, Arc<Vec<Source>>), ForgeError> {
        let version = self.account_version()?;
        {
            let mut searches = self
                .mention_searches
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            searches
                .retain(|s| s.version == version && s.created.elapsed() < Duration::from_secs(900));
            if let Some(s) = searches.iter().rev().find(|s| {
                &s.query == query
                    && session.map_or_else(
                        || s.created.elapsed() < Duration::from_secs(15),
                        |id| id == s.id,
                    )
            }) {
                return Ok((s.id, s.sources.clone()));
            }
            if session.is_some() {
                return Err(ForgeError::InvalidRequest(
                    "expired GitLab mention browse cursor".into(),
                ));
            }
        }
        let sources = Arc::new(self.browse_sources(query).await?);
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut searches = self
            .mention_searches
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if searches.len() >= 16 {
            searches.pop_front();
        }
        searches.push_back(MentionSearch {
            id,
            query: query.clone(),
            version,
            created: Instant::now(),
            sources: sources.clone(),
        });
        Ok((id, sources))
    }

    pub(super) async fn search(
        &self,
        query: &BrowseQuery,
        cursor: Option<&str>,
    ) -> Result<BrowsePage, ForgeError> {
        self.consistent_read(|_| async {
            let limit = query.page_size()?;
            self.http.resolve_credentials().await?;
            let (sources, session, cursor) = if query.involvement == Involvement::MentioningMe {
                let (id, inner) = match cursor {
                    None => (None, None),
                    Some(raw) => {
                        let (id, page) = raw
                            .split_once('/')
                            .and_then(|(id, p)| Some((id.parse::<u64>().ok()?, p)))
                            .ok_or_else(|| {
                                ForgeError::InvalidRequest(
                                    "invalid GitLab mention browse cursor".into(),
                                )
                            })?;
                        (Some(id), Some(page))
                    }
                };
                let (id, sources) = self.mention_search(query, id).await?;
                (sources, Some(id), inner)
            } else {
                (Arc::new(self.browse_sources(query).await?), None, cursor)
            };
            let reviewer =
                if query.involvement == Involvement::ReviewRequestedFromMe && !sources.is_empty() {
                    let login = self.viewer().await?.login;
                    if login.trim().is_empty() {
                        return Err(ForgeError::Decode("GitLab viewer has no username".into()));
                    }
                    Some(login)
                } else {
                    None
                };
            let binding = (self.id.as_str(), self.credential_version(), session);
            let mut result =
                merge_browse_pages(query, cursor, &binding, sources.len(), |i, cursor| {
                    let source = &sources[i];
                    let reviewer = reviewer.as_deref();
                    async move {
                        let number = match cursor.as_deref() {
                            None => 1,
                            Some(raw) => raw
                                .parse::<u64>()
                                .ok()
                                .filter(|n| *n > 0 && n.to_string() == raw)
                                .ok_or_else(|| {
                                    ForgeError::InvalidRequest("invalid GitLab browse page".into())
                                })?,
                        };
                        let path = if source.kind == ItemKind::Issue {
                            "/issues"
                        } else {
                            "/merge_requests"
                        };
                        let url = match &source.repo {
                            Some(repo) => self.project_url(repo, path)?,
                            None => format!("{}{path}", self.api_base),
                        };
                        let scope = match query.involvement {
                            Involvement::AuthoredByMe => "created_by_me",
                            Involvement::AssignedToMe => "assigned_to_me",
                            _ => "all",
                        };
                        let state = match source.state {
                            Some(FilterState::Open) => "opened",
                            Some(FilterState::Closed) => "closed",
                            Some(FilterState::Merged) => "merged",
                            _ => "all",
                        };
                        let (order, sort) = match query.sort {
                            BrowseSort::CreatedAsc => ("created_at", "asc"),
                            BrowseSort::CreatedDesc => ("created_at", "desc"),
                            BrowseSort::UpdatedAsc => ("updated_at", "asc"),
                            BrowseSort::UpdatedDesc => ("updated_at", "desc"),
                        };
                        let params = {
                            let mut params = ::url::form_urlencoded::Serializer::new(String::new());
                            params.extend_pairs([
                                ("scope", scope),
                                ("state", state),
                                ("order_by", order),
                                ("sort", sort),
                            ]);
                            if let Some(login) = reviewer {
                                params.append_pair("reviewer_username", login);
                            }
                            if let Some(text) = query
                                .text
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                params.append_pair("search", text);
                            }
                            for iid in &source.iids {
                                params.append_pair("iids[]", &iid.to_string());
                            }
                            params.finish()
                        };
                        let url = format!("{url}?{params}");
                        let (mut hits, next): (Vec<_>, _) = if source.kind == ItemKind::Issue {
                            let (rows, next) =
                                self.page_size::<GitLabIssue>(&url, number, limit).await?;
                            let hits = rows
                                .into_iter()
                                .map(|row| row.into_search_hit(self.host(), source.repo.as_ref()))
                                .collect::<Result<_, _>>()?;
                            (hits, next)
                        } else {
                            let (rows, next) = self
                                .page_size::<GitLabMergeRequest>(&url, number, limit)
                                .await?;
                            let hits = rows
                                .into_iter()
                                .map(|row| row.into_search_hit(self.host(), source.repo.as_ref()))
                                .collect::<Result<_, _>>()?;
                            (hits, next)
                        };
                        hits.retain(|hit| {
                            source.repo.as_ref().is_none_or(|repo| &hit.repo == repo)
                                && (source.iids.is_empty()
                                    || source.iids.binary_search(&hit.number).is_ok())
                        });
                        hits.sort_by(|a, b| query.sort.compare(a, b));
                        Ok(BrowsePage {
                            discovery_limited: false,
                            hits,
                            next_cursor: next.map(|n| n.to_string()),
                        })
                    }
                })
                .await?;
            if let Some(id) = session {
                result.next_cursor = result.next_cursor.map(|native| format!("{id}/{native}"));
            }
            Ok(result)
        })
        .await
    }
}
