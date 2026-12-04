//! Optional repository history synchronized by the owning forge.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use jiff::Timestamp;
use perch_cache::Cache;
use perch_core::{
    history::{HistoryStream, HistorySubject},
    RepoKey,
};
use perch_forge::{Forge, ForgeError, HistoryForge};
use serde::{Deserialize, Serialize};
use tokio::task::{JoinHandle, JoinSet};

use super::{Ctx, ForgeConnections};

const SYNC_INTERVAL: Duration = Duration::from_secs(3600);
const RETRY_INTERVAL: Duration = Duration::from_secs(300);
const CONFIG_INTERVAL: Duration = Duration::from_secs(10);
const TRANSPORT_FAILURE_LIMIT: usize = 3;
// GitHub's timestamps have second precision. Revisit the boundary, also
// allowing a little time for changes to become visible in the listings.
const OVERLAP_SECONDS: i64 = 60;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Serialize, Deserialize)]
enum Checkpoint {
    Complete {
        watermark: Timestamp,
        deferred: Vec<HistorySubject>,
    },
    Pending(Batch),
}

#[derive(Serialize, Deserialize)]
struct Batch {
    started_at: Timestamp,
    backfill: bool,
    subjects: Vec<HistorySubject>,
}

#[derive(Serialize, Deserialize)]
struct Progress {
    started_at: Timestamp,
    next: usize,
    deferred: Vec<HistorySubject>,
}

pub(super) fn start(ctx: Ctx) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut workers = JoinSet::new();
        let mut running = HashMap::new();
        let mut clock = tokio::time::interval(CONFIG_INTERVAL);
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            clock.tick().await;
            while let Some(result) = workers.try_join_next() {
                if let Err(error) = result {
                    if !error.is_cancelled() {
                        tracing::warn!(%error, "repository history worker stopped");
                    }
                }
            }
            let connections = ctx.forge_connections();
            let enabled: HashSet<_> = connections
                .config
                .history_sync_repos()
                .filter_map(|repo| perch_core::RepoKey::parse_identity(repo).ok())
                .filter(|repo| {
                    connections
                        .registry
                        .for_repo(repo)
                        .is_some_and(|f| f.history().is_some())
                })
                .map(|repo| (repo, connections.generation))
                .collect();
            running.retain(|repo, task: &mut tokio::task::AbortHandle| {
                if !enabled.contains(repo) {
                    task.abort();
                    return false;
                }
                !task.is_finished()
            });
            for (repo, generation) in enabled {
                running
                    .entry((repo.clone(), generation))
                    .or_insert_with(|| {
                        let ctx = ctx.clone();
                        workers.spawn(async move { run_repo(&ctx, &repo).await })
                    });
            }
        }
    })
}

async fn run_repo(ctx: &Ctx, repo: &perch_core::RepoKey) {
    let mut retry = RETRY_INTERVAL;
    loop {
        let delay = match sync(ctx, repo).await {
            Ok(delay) => {
                retry = RETRY_INTERVAL;
                delay
            }
            Err(error) => {
                tracing::warn!(%repo,%error,"could not sync repository history");
                if let Some(ForgeError::RateLimited {
                    reset_epoch,
                    retry_after_secs,
                    ..
                }) = error.downcast_ref::<ForgeError>()
                {
                    let until = reset_epoch
                        .and_then(|epoch| u64::try_from(epoch - Timestamp::now().as_second()).ok())
                        .unwrap_or(0);
                    let seconds = until.max(retry_after_secs.unwrap_or(0));
                    if seconds == 0 {
                        RETRY_INTERVAL
                    } else {
                        Duration::from_secs(seconds)
                    }
                } else {
                    let delay = retry;
                    retry = (retry * 2).min(SYNC_INTERVAL);
                    delay
                }
            }
        };
        tokio::time::sleep(delay).await;
    }
}

fn until_next_sync(started_at: Timestamp, now: Timestamp) -> Duration {
    let elapsed = now.as_second().saturating_sub(started_at.as_second());
    SYNC_INTERVAL.saturating_sub(Duration::from_secs(elapsed.max(0) as u64))
}

/// Check routing after every API read and again immediately before committing.
struct HistoryPass<'a> {
    ctx: &'a Ctx,
    connections: &'a ForgeConnections,
    forge: &'a dyn Forge,
    history: &'a dyn HistoryForge,
    revision: Option<perch_forge::CredentialVersion>,
}
impl HistoryPass<'_> {
    fn current(&self) -> bool {
        self.ctx
            .with_current_forges(self.connections, || ())
            .is_some()
            && self.revision == self.forge.credential_version()
    }
    fn cache<T>(&self, run: impl FnOnce(&Cache) -> Result<T>) -> Result<T> {
        self.ctx
            .with_cache(|c| c.history_transaction(|| self.current(), run))
            .ok_or("repository history cache unavailable")??
            .ok_or_else(|| "repository history account changed".into())
    }
}

async fn sync(ctx: &Ctx, key: &RepoKey) -> Result<Duration> {
    let connections = ctx.forge_connections();
    let forge = connections
        .registry
        .for_repo(key)
        .ok_or("no forge for repository history")?;
    let history = forge
        .history()
        .ok_or("forge does not support repository history")?;
    let mut revision = forge.credential_version();
    let mut canonical_repo = history.history_repository(key).await?;
    if revision != forge.credential_version() {
        // First-time credential resolution or a refresh can change which private
        // repository this name resolves to. Resolve again with the new account.
        revision = forge.credential_version();
        canonical_repo = history.history_repository(key).await?;
        if revision != forge.credential_version() {
            return Err("repository history account changed".into());
        }
    }
    if connections
        .registry
        .for_repo(&canonical_repo)
        .is_none_or(|owner| owner.id() != forge.id())
    {
        return Err("renamed repository belongs to a different account".into());
    }
    let pass = HistoryPass {
        ctx,
        connections: &connections,
        forge: forge.as_ref(),
        history,
        revision,
    };
    let repo = key.as_str();
    let name = key.canonical();
    let checkpoint_key = format!("history.checkpoint:{name}");
    let progress_key = format!("history.progress:{name}");
    let owner_key = format!("history.owner:{name}");
    let (checkpoint, progress) = pass.cache(|cache| {
        let saved = cache.meta(&owner_key)?;
        if saved.as_deref() != Some(forge.id().as_str()) {
            cache.clear_history_meta(&checkpoint_key)?;
            cache.clear_history_meta(&progress_key)?;
            // The former worker only ran for the ambient public GitHub session.
            if saved.is_none()
                && crate::forges::legacy_unscoped_public_github(
                    &connections.config,
                    forge.kind(),
                    forge.host(),
                    forge.id(),
                )
            {
                for alias in [key.display_name().to_ascii_lowercase(), name.clone()] {
                    let old = format!("github.history.{alias}");
                    if let Some(checkpoint) = cache.meta(&old)? {
                        let old_progress = format!("github.history.progress.{alias}");
                        cache.set_meta(&checkpoint_key, &checkpoint)?;
                        if let Some(progress) = cache.meta(&old_progress)? {
                            cache.set_meta(&progress_key, &progress)?
                        }
                        cache.clear_history_meta(&old)?;
                        cache.clear_history_meta(&old_progress)?;
                        break;
                    }
                }
            }
            cache.set_meta(&owner_key, forge.id().as_str())?;
        }
        Ok((
            read_meta(cache, &checkpoint_key)?,
            read_meta::<Progress>(cache, &progress_key)?,
        ))
    })?;
    let resumed = matches!(checkpoint, Some(Checkpoint::Pending(_)));
    let batch = match checkpoint {
        Some(Checkpoint::Pending(batch)) => batch,
        Some(Checkpoint::Complete {
            watermark,
            deferred,
        }) => discover_and_save(&pass, key, &checkpoint_key, Some(watermark), deferred).await?,
        None => discover_and_save(&pass, key, &checkpoint_key, None, Vec::new()).await?,
    };
    let mut progress = progress
        .filter(|progress| progress.started_at == batch.started_at)
        .unwrap_or(Progress {
            started_at: batch.started_at,
            next: 0,
            deferred: Vec::new(),
        });
    let mut transport_failures = 0;
    for (offset, subject) in batch
        .subjects
        .iter()
        .copied()
        .enumerate()
        .skip(progress.next)
    {
        if !pass.current() {
            return Err("repository history account changed".into());
        }
        let snapshot = history
            .fetch_history_subject(key, &canonical_repo, subject)
            .await;
        if matches!(
            &snapshot,
            Err(ForgeError::Network(_)
                | ForgeError::Status {
                    status: 500..=599,
                    ..
                })
        ) {
            transport_failures += 1;
        } else {
            transport_failures = 0;
        }
        pass.cache(|cache| {
            match snapshot {
                Ok(Some((subject, discussion))) => {
                    let key=perch_core::SubjectKey::new(canonical_repo.clone(),subject.kind(),subject.number());
                    let url=forge.web_url(&perch_forge::WebUrlTarget::Subject(key));
                    cache.store_history_subject_with_url(&subject, &discussion, Some(&url))?
                }
                Ok(None) => cache.delete_history_subject(&perch_cache::history_subject_id_for_kind(
                    key.as_str(),subject.kind,
                    subject.number,
                ))?,
                Err(error) if defer_subject(&error) => {
                    tracing::warn!(repo, number = subject.number, %error, "will retry repository history subject in the next pass");
                    progress.deferred.push(subject);
                }
                Err(error) => return Err(error.into()),
            }
            // Commit progress atomically with this subject's snapshot.
            progress.next = offset + 1;
            cache.set_meta(&progress_key, &serde_json::to_string(&progress)?)?;
            Ok(())
        })?;
        if transport_failures == TRANSPORT_FAILURE_LIMIT {
            return Err("repository history reads failed repeatedly; pausing this pass".into());
        }
    }
    let checkpoint = serde_json::to_string(&Checkpoint::Complete {
        watermark: batch.started_at,
        deferred: progress.deferred,
    })?;
    pass.cache(|cache| {
        cache.set_meta(&checkpoint_key, &checkpoint)?;
        Ok(())
    })?;
    tracing::debug!(
        repo,
        backfill = batch.backfill,
        subjects = batch.subjects.len(),
        "synced repository history"
    );
    // Catch changes that landed during a long first import or while this
    // checkpoint was waiting for a restart, a retry or an API quota reset.
    let delay = if batch.backfill || resumed {
        Duration::ZERO
    } else {
        until_next_sync(batch.started_at, Timestamp::now())
    };
    Ok(delay)
}

fn defer_subject(error: &ForgeError) -> bool {
    matches!(
        error,
        ForgeError::NotFound(_)
            | ForgeError::Decode(_)
            | ForgeError::Network(_)
            | ForgeError::Status {
                status: 400 | 422 | 500..=599,
                ..
            }
    )
}

async fn discover_and_save(
    pass: &HistoryPass<'_>,
    repo: &RepoKey,
    checkpoint_key: &str,
    previous: Option<Timestamp>,
    deferred: Vec<HistorySubject>,
) -> Result<Batch> {
    let started_at = Timestamp::now();
    let since = previous.map(|time| {
        Timestamp::from_second(time.as_second() - OVERLAP_SECONDS).unwrap_or(Timestamp::MIN)
    });
    let mut seen = HashSet::new();
    let mut subjects = Vec::new();
    for stream in [
        HistoryStream::Items,
        HistoryStream::IssueComments,
        HistoryStream::ReviewComments,
    ] {
        if previous.is_none() && stream != HistoryStream::Items {
            break;
        }
        let mut next_path = None;
        let mut visited = HashSet::new();
        loop {
            if !pass.current() {
                return Err("repository history account changed".into());
            }
            let result = pass
                .history
                .history_page(repo, stream, since, next_path.as_deref())
                .await?;
            subjects.extend(
                result
                    .subjects
                    .into_iter()
                    .filter(|subject| seen.insert(*subject)),
            );
            let Some(next) = result.next_path else {
                break;
            };
            if !visited.insert(next.clone()) {
                return Err("repeated repository history cursor".into());
            }
            next_path = Some(next);
        }
    }
    if pass.history.lists_full_history() {
        let archived = pass.cache(|c| Ok(c.history_subjects_for_repo(repo)?))?;
        subjects.extend(archived.into_iter().filter(|subject| seen.insert(*subject)));
    }
    subjects.extend(deferred.into_iter().filter(|subject| seen.insert(*subject)));
    let checkpoint = Checkpoint::Pending(Batch {
        started_at,
        backfill: previous.is_none(),
        subjects,
    });
    let serialized = serde_json::to_string(&checkpoint)?;
    pass.cache(|cache| {
        cache.set_meta(checkpoint_key, &serialized)?;
        Ok(())
    })?;
    let Checkpoint::Pending(batch) = checkpoint else {
        unreachable!()
    };
    Ok(batch)
}

fn read_meta<T: serde::de::DeserializeOwned>(cache: &Cache, key: &str) -> Result<Option<T>> {
    cache
        .meta(key)?
        .map(|text| {
            serde_json::from_str(&text).map_err(|error| format!("reading {key}: {error}").into())
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::Arc;

    use super::*;
    use crate::backend::tests::{ctx, serve_by_method};

    #[tokio::test]
    async fn a_bad_subject_is_retried_without_blocking_the_rest_of_the_batch() {
        let first = Arc::new(AtomicU8::new(1));
        let server_first = first.clone();
        let (base, requests) = serve_by_method(move |_, path, _| {
            let first = server_first.load(Ordering::Relaxed) == 1;
            let (path, _) = path.split_once('?').unwrap_or((path, ""));
            let body = match path {
                "/repos/a/b" => r#"{"full_name":"a/b"}"#,
                "/repos/a/b/issues" if first => r#"[{"number":1},{"number":2}]"#,
                "/repos/a/b/issues/1" if first => "{}",
                "/repos/a/b/issues/1" => r#"{"number":1,"updated_at":"2025-01-01T00:00:00Z"}"#,
                "/repos/a/b/issues/2" => r#"{"number":2,"updated_at":"2025-01-01T00:00:00Z"}"#,
                _ => "[]",
            };
            ("200 OK", body.into())
        });
        let dir = tempfile::tempdir().unwrap();
        {
            let (engine, _) = ctx(dir.path(), &base, &["a/b"]);
            sync(&engine, &"a/b".parse().unwrap()).await.unwrap();
            engine.with_cache(|cache| {
                assert_eq!(
                    cache.load_history_ids().unwrap(),
                    ["history:github.com/a/b:issue:2"]
                );
            });
        }
        first.store(0, Ordering::Relaxed);
        requests.lock().unwrap().clear();
        let (engine, _) = ctx(dir.path(), &base, &["a/b"]);
        sync(&engine, &"a/b".parse().unwrap()).await.unwrap();
        assert!(requests
            .lock()
            .unwrap()
            .iter()
            .any(|path| path == "/repos/a/b/issues/1"));
        engine.with_cache(|cache| {
            assert_eq!(cache.load_history_ids().unwrap().len(), 2);
        });
    }

    #[tokio::test]
    async fn full_gitlab_pass_checks_archived_items_missing_from_both_listings() {
        let (api, paths) = serve_by_method(|_, path, _| {
            let path = path.split('?').next().unwrap();
            match path {
                "/projects/team%2Fwork" | "/projects/team%2fwork" => {
                    ("200 OK", r#"{"path_with_namespace":"team/work"}"#.into())
                }
                _ if path.ends_with("/issues") || path.ends_with("/merge_requests") => {
                    ("200 OK", "[]".into())
                }
                _ => ("404 Not Found", "{}".into()),
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let (engine, _) = ctx(dir.path(), &api, &[]);
        let config=perch_core::Config::parse(&format!("[forge.providers.lab]\nkind='gitlab'\nhost='git.example'\napi_url={api:?}\n[forge.providers.lab.auth]\ntoken='test'")).unwrap();
        engine.replace_config(config);
        let repo = RepoKey::new("git.example", "team/work").unwrap();
        let mut issue = super::super::tests::store_issue(&engine, 9)
            .issue()
            .cloned()
            .unwrap();
        issue.repo = repo.clone();
        engine.with_cache(|cache| {
            cache
                .store_history_subject(&perch_core::ItemSubject::Issue(issue), &Default::default())
                .unwrap()
        });
        sync(&engine, &repo).await.unwrap();
        assert!(paths
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.ends_with("/issues/9")));
        assert!(engine
            .with_cache(|cache| cache.load_history_ids().unwrap())
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    #[ignore = "requires the private GitLab CE fixture"]
    async fn live_gitlab_history_worker_archives_the_same_iid_on_both_collections() {
        use std::env;
        let base = env::var("GITLAB_TEST_URL").unwrap();
        let project = env::var("GITLAB_TEST_PROJECT").unwrap();
        let token_file = env::var("GITLAB_TEST_TOKEN_FILE").unwrap();
        let endpoint = base.split_once("://").unwrap().1;
        let (host, mount) = endpoint.split_once('/').unwrap_or((endpoint, ""));
        let repo = RepoKey::new(host, &project).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (engine, _) = ctx(dir.path(), &crate::backend::tests::nowhere(), &[]);
        let config=perch_core::Config::parse(&format!(
            "[forge.providers.lab]\nkind='gitlab'\nhost={host:?}\nweb_base_path={mount:?}\napi_url={api:?}\n[forge.providers.lab.auth]\ntoken_command=['cat',{token_file:?}]\n[[repo]]\nforge='lab'\npath={project:?}\nsync_history=true",
            mount=format!("/{}",mount.trim_end_matches('/')),api=format!("{}/api/v4",base.trim_end_matches('/'))
        )).unwrap();
        engine.replace_config(config);
        let job = start(engine.clone());
        let export = engine.knowledge.start(engine.item_lifecycle.clone());
        let repo_dir = super::super::knowledge::repo_place(engine.preparer.store().root(), &repo);
        let issue = repo_dir.join("history/issues/1/conversation.md");
        let mr = repo_dir.join("history/pulls/1/conversation.md");
        let observed = tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                if std::fs::read_to_string(&issue).is_ok_and(|s| s.contains("perch issue note 102"))
                    && std::fs::read_to_string(&mr).is_ok_and(|s| s.contains("perch MR note 1"))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
        job.abort();
        export.abort();
        observed.expect("both kinds should be exported by the optional history worker");
        let index = std::fs::read_to_string(issue.with_file_name("INDEX.md")).unwrap();
        assert!(
            index.contains(&format!(
                "{}/{project}/-/issues/1",
                base.trim_end_matches('/')
            )),
            "{index}"
        );
        assert!(!index.contains("On GitHub"), "{index}");
    }

    #[tokio::test]
    async fn a_route_replacement_while_reading_a_subject_cannot_publish_its_snapshot_or_progress() {
        let arrived = Arc::new(tokio::sync::Notify::new());
        let response = Arc::new(std::sync::Barrier::new(2));
        let server_arrived = arrived.clone();
        let server_response = response.clone();
        let (api, _) = serve_by_method(move |_, path, _| {
            let path = path.split('?').next().unwrap();
            let body = match path {
                "/repos/a/b" => r#"{"full_name":"a/b"}"#,
                "/repos/a/b/issues" => r#"[{"number":1}]"#,
                "/repos/a/b/issues/1" => {
                    server_arrived.notify_one();
                    server_response.wait();
                    r#"{"number":1,"title":"stale response","updated_at":"2025-01-01T00:00:00Z"}"#
                }
                _ => "[]",
            };
            ("200 OK", body.into())
        });
        let dir = tempfile::tempdir().unwrap();
        let (engine, _) = ctx(dir.path(), &api, &["a/b"]);
        let worker = engine.clone();
        let run =
            tokio::spawn(async move { sync(&worker, &RepoKey::github("a/b").unwrap()).await });
        tokio::time::timeout(Duration::from_secs(5), arrived.notified())
            .await
            .unwrap();
        engine.replace_config(perch_core::Config::parse(&format!("[forge.providers.newaccount]\nkind='github'\nhost='github.com'\ndefault=true\napi_url='{api}'\n[forge.providers.newaccount.auth]\ntoken='new-account'")).unwrap());
        response.wait();
        assert!(run.await.unwrap().is_err());
        engine.with_cache(|cache| {
            assert!(cache.load_history_ids().unwrap().is_empty());
            assert!(cache
                .meta("history.progress:github.com/a/b")
                .unwrap()
                .is_none());
        });
    }

    #[tokio::test]
    async fn resumes_backfill_then_refreshes_a_changed_discussion() {
        const REPO: &str = "a/b";
        let mode = Arc::new(AtomicU8::new(0));
        let server_mode = mode.clone();
        let (base, requests) = serve_by_method(move |_, path, _| {
            let mode = server_mode.load(Ordering::Relaxed);
            let (path, query) = path.split_once('?').unwrap_or((path, ""));
            let body = match path {
                "/repos/a/b" => r#"{"full_name":"a/b"}"#,
                "/repos/a/b/issues" if mode == 0 => r#"[{"number":1},{"number":2}]"#,
                "/repos/a/b/issues" if query.contains("since=") => "[]",
                "/repos/a/b/issues/comments" if query.contains("since=") => {
                    r#"[{"html_url":"https://github.com/a/b/issues/1#issuecomment-4"},{"html_url":"https://github.com/a/b/issues/1#issuecomment-5"}]"#
                }
                "/repos/a/b/issues/1" => {
                    r#"{"number":1,"title":"First issue","state":"closed","updated_at":"2025-01-01T00:00:00Z"}"#
                }
                "/repos/a/b/issues/2" if mode == 0 => return ("403 Forbidden", "{}".into()),
                "/repos/a/b/issues/2" => {
                    r#"{"number":2,"title":"Second issue","state":"open","updated_at":"2025-01-01T00:00:00Z"}"#
                }
                "/repos/a/b/issues/1/comments" if mode == 2 => {
                    r#"[{"id":4,"body":"A design decision","created_at":"2025-01-01T00:00:00Z"}]"#
                }
                "/repos/a/b/issues/1/comments" | "/repos/a/b/issues/2/comments" => "[]",
                "/repos/a/b/pulls/comments" if query.contains("since=") => "[]",
                _ => {
                    return (
                        "500 Internal Server Error",
                        format!("unexpected path {path}?{query}"),
                    )
                }
            };
            ("200 OK", body.into())
        });
        let dir = tempfile::tempdir().unwrap();
        {
            let (engine, _) = ctx(dir.path(), &base, &[REPO]);
            assert!(sync(&engine, &REPO.parse().unwrap()).await.is_err());
            engine.with_cache(|cache| {
                assert_eq!(cache.load_history_ids().unwrap().len(), 1);
                assert!(cache.load_items().unwrap().is_empty());
                // This pass was interrupted on a v44 client using qualified legacy keys.
                for (key, legacy) in [
                    (
                        "history.checkpoint:github.com/a/b",
                        "github.history.github.com/a/b",
                    ),
                    (
                        "history.progress:github.com/a/b",
                        "github.history.progress.github.com/a/b",
                    ),
                ] {
                    cache
                        .set_meta(legacy, &cache.meta(key).unwrap().unwrap())
                        .unwrap();
                    cache.clear_history_meta(key).unwrap();
                }
                cache
                    .clear_history_meta("history.owner:github.com/a/b")
                    .unwrap();
            });
        }

        mode.store(1, Ordering::Relaxed);
        requests.lock().unwrap().clear();
        let (engine, _) = ctx(dir.path(), &base, &[REPO]);
        assert_eq!(
            sync(&engine, &REPO.parse().unwrap()).await.unwrap(),
            Duration::ZERO
        );
        let resumed_requests = std::mem::take(&mut *requests.lock().unwrap());
        assert_eq!(resumed_requests.len(), 3);
        assert_eq!(resumed_requests[0], "/repos/a/b");
        assert!(resumed_requests[1..]
            .iter()
            .all(|path| path.starts_with("/repos/a/b/issues/2")));

        mode.store(2, Ordering::Relaxed);
        let delay = sync(&engine, &REPO.parse().unwrap()).await.unwrap();
        assert!(delay > SYNC_INTERVAL - Duration::from_secs(30));
        assert_eq!(
            requests
                .lock()
                .unwrap()
                .iter()
                .filter(|path| *path == "/repos/a/b/issues/1")
                .count(),
            1
        );
        let subject = engine
            .with_cache(|cache| {
                let id = perch_cache::history_subject_id(REPO, 1);
                let (subject, discussion) = cache.load_history_subject(&id).unwrap().unwrap();
                assert_eq!(discussion.comments[0].body, "A design decision");
                assert_eq!(cache.load_history_ids().unwrap().len(), 2);
                assert!(cache.load_items().unwrap().is_empty());
                subject
            })
            .unwrap();

        let export = engine.knowledge.start(engine.item_lifecycle.clone());
        let repo_dir = dir.path().join("store/knowledge/perch/repos/a/b");
        let archived = repo_dir.join("github/issues/1");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !repo_dir.join("INDEX.md").is_file() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let index = std::fs::read_to_string(repo_dir.join("INDEX.md")).unwrap();
        assert!(index.contains("github/issues/1"));
        assert!(index.contains("github/issues/2"));
        assert!(std::fs::read_to_string(archived.join("INDEX.md"))
            .unwrap()
            .contains("https://github.com/a/b/issues/1"));
        assert!(std::fs::read_to_string(archived.join("conversation.md"))
            .unwrap()
            .contains("A design decision"));
        let mut item = perch_core::Item::new(&REPO.parse().unwrap(), Timestamp::now());
        item.subject = Some(subject);
        assert_eq!(engine.knowledge_dir(&item).await, Some(repo_dir));
        export.abort();
    }
}
