//! Perch's live, rebuildable Markdown view of the cache.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use perch_cache::{Cache, CacheError, HISTORY_SUBJECT_ID_PREFIX};
use perch_core::{Config, ForgeKind, Item, ItemKind, ItemSubject, RepoKey, SubjectState};
use perch_knowledge::sanitize::{clean, one_line};
use perch_knowledge::{
    child_dirs, encode_component, ensure_dir, prune_temporary_files, remove_dir, remove_empty_dir,
    safe_component, sync, write_file,
};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;

use super::Ctx;
use crate::context_cli::{gather_archive, gather_history, render, Mode};

const ITEM_KINDS: [&str; 7] = [
    "pulls",
    "issues",
    "worktrees",
    "github/pulls",
    "github/issues",
    "history/pulls",
    "history/issues",
];
const HISTORY_EXPORT_BATCH: usize = 32;
const HISTORY_INDEX_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExportBatch {
    Startup,
    Interactive,
    History,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Place {
    key: RepoKey,
    repo: Arc<Path>,
    item: Arc<Path>,
}

impl Place {
    fn path(&self) -> PathBuf {
        self.repo.join(&self.item)
    }
}

pub(super) fn repo_place(root: &Path, key: &RepoKey) -> PathBuf {
    let repos = root.join("knowledge/perch/repos");
    if key.is_local() || key.as_str() != key.display_name() {
        // Preserve the conventional owner/repo and local/name directories.
        let (owner, name) = key.display_name().split_once('/').expect("validated repo");
        return repos
            .join(encode_component(&owner.to_ascii_lowercase()))
            .join(encode_component(&name.to_ascii_lowercase()));
    }
    // A whole repository archive is a read grant. Keeping the complete forge
    // path in one component makes parent and subgroup repositories siblings,
    // including groups called "pulls", "github" or "worktrees".
    repos
        .join(encode_component(key.host()))
        .join(encode_component(&key.path().to_ascii_lowercase()))
}

fn item_path(item: &Item) -> Option<PathBuf> {
    Some(if let Some(pr) = item.pull_request() {
        Path::new("pulls").join(pr.number.to_string())
    } else if let Some(issue) = item.issue() {
        Path::new("issues").join(issue.number.to_string())
    } else {
        let branch = safe_component(item.branch()?).to_ascii_lowercase();
        let hash = Sha256::digest(item.id.as_bytes());
        Path::new("worktrees").join(format!(
            "{branch}--{:02x}{:02x}{:02x}{:02x}",
            hash[0], hash[1], hash[2], hash[3]
        ))
    })
}

fn place(root: &Path, item: &Item) -> Option<Place> {
    Some(Place {
        key: item.repo.clone(),
        repo: Arc::from(repo_place(root, &item.repo)),
        item: Arc::from(item_path(item)?),
    })
}

fn history_place(key: &RepoKey, repo: Arc<Path>, kind: ItemKind, number: u64) -> Place {
    let kind = match kind {
        ItemKind::PullRequest => "pulls",
        ItemKind::Issue => "issues",
    };
    let prefix = key.archive_history_dir();
    let item = Arc::from(Path::new(prefix).join(kind).join(number.to_string()));
    Place {
        key: key.clone(),
        repo,
        item,
    }
}

fn stored_places(root: &Path, cache: &Cache) -> Result<Vec<Place>, CacheError> {
    let mut dirs = HashMap::<RepoKey, Arc<Path>>::new();
    let mut dir_for = |key: &RepoKey| {
        dirs.entry(key.clone())
            .or_insert_with(|| Arc::from(repo_place(root, key)))
            .clone()
    };
    let mut places = Vec::new();
    for item in cache.load_items()? {
        if let Some(path) = item_path(&item) {
            places.push(Place {
                key: item.repo.clone(),
                repo: dir_for(&item.repo),
                item: Arc::from(path),
            });
        }
    }
    for (raw, subject) in cache.load_history_locations()? {
        if let Ok(key) = raw.parse::<RepoKey>() {
            places.push(history_place(
                &key,
                dir_for(&key),
                subject.kind,
                subject.number,
            ));
        }
    }
    Ok(places)
}

#[derive(Clone)]
pub(super) struct Archive {
    root: PathBuf,
    db: PathBuf,
    config: Arc<std::sync::RwLock<Arc<Config>>>,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    marked: Mutex<BTreeSet<String>>,
    ready: Notify,
    catalog: Mutex<Catalog>,
    #[cfg(test)]
    after_gather: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[derive(Default)]
struct Catalog {
    places: HashMap<String, Place>,
    repos: BTreeMap<Arc<Path>, BTreeMap<Arc<Path>, Entry>>,
    changed_repos: BTreeSet<Arc<Path>>,
    startup_complete: bool,
}

#[derive(PartialEq, Eq)]
struct Entry {
    id: String,
    line: String,
}

impl Entry {
    fn new(
        place: &Place,
        id: String,
        title: &str,
        state: Option<SubjectState>,
        archived: bool,
    ) -> Self {
        let state = match state {
            Some(SubjectState::PrDraft) => "draft",
            Some(SubjectState::PrMerged) => "merged",
            Some(SubjectState::PrClosed | SubjectState::IssueClosed) => "closed",
            Some(SubjectState::IssueNotPlanned) => "not planned",
            Some(SubjectState::PrOpen | SubjectState::IssueOpen) => "open",
            None => "worktree",
        };
        let archived = if archived { "archived · " } else { "" };
        let line = format!(
            "- `{}/` · {archived}{state} · {}",
            place.item.display(),
            one_line(&clean(title))
        );
        Self { id, line }
    }
}

impl Catalog {
    fn intern_repo(&self, repo: Arc<Path>) -> Arc<Path> {
        self.repos
            .get_key_value(&repo)
            .map(|(k, _)| k.clone())
            .unwrap_or(repo)
    }

    fn write_entry(
        &mut self,
        mut place: Place,
        entry: Entry,
        files: &BTreeMap<String, String>,
    ) -> io::Result<()> {
        place.repo = self.intern_repo(place.repo);
        sync(&place.path(), files)?;
        let id = entry.id.clone();
        let entries = self.repos.entry(place.repo.clone()).or_default();
        if entries.get(&place.item) != Some(&entry) {
            if let Some(old) = entries.insert(place.item.clone(), entry) {
                if old.id != id {
                    self.places.remove(&old.id);
                }
            }
            self.changed_repos.insert(place.repo.clone());
        }
        if let Some(old) = self.places.insert(id.clone(), place.clone()) {
            if old != place {
                self.remove_at(&old, &id);
            }
        }
        Ok(())
    }

    fn remove_at(&mut self, place: &Place, id: &str) {
        let entries = self.repos.entry(place.repo.clone()).or_default();
        if entries.get(&place.item).is_some_and(|entry| entry.id != id) {
            return;
        }
        let path = place.path();
        if let Err(error) = remove_dir(&path) {
            warn_path(&path, error);
        }
        entries.remove(&place.item);
        self.changed_repos.insert(place.repo.clone());
    }

    fn remove_item(&mut self, id: &str, current: Option<Place>) {
        let previous = self.places.remove(id);
        if let Some(current) = current
            .as_ref()
            .filter(|place| Some(*place) != previous.as_ref())
        {
            self.remove_at(current, id);
        }
        if let Some(previous) = previous {
            self.remove_at(&previous, id);
        }
    }

    fn write_index(&mut self, root: &Path, repo: &Path) -> io::Result<()> {
        let entries = &self.repos[repo];
        if entries.is_empty() {
            // The exporter may not have reached this repository yet on
            // startup. Prune only if no item directory is there.
            prune_repo(root, repo)?;
            self.repos.remove(repo);
        } else {
            let mut contents = String::from("# Perch items\n\n");
            for entry in entries.values() {
                let _ = writeln!(contents, "{}", entry.line);
            }
            write_file(&repo.join("INDEX.md"), &contents)?;
            prune_repo(root, repo)?;
        }
        self.changed_repos.remove(repo);
        Ok(())
    }

    fn write_indexes(&mut self, root: &Path, missing_only: bool) {
        for repo in self.changed_repos.clone() {
            if missing_only && repo.join("INDEX.md").is_file() {
                continue;
            }
            if let Err(error) = self.write_index(root, &repo) {
                warn_path(&repo.join("INDEX.md"), error);
            }
        }
    }
}

// Resolve the configured home once. Archive components below it still use
// the filesystem helpers that refuse symlinks.
fn canonical_home(root: &Path) -> PathBuf {
    root.canonicalize()
        .or_else(|_| std::path::absolute(root))
        .unwrap_or_else(|_| root.to_owned())
}

impl Archive {
    pub(super) fn new(
        root: PathBuf,
        db: PathBuf,
        config: Arc<std::sync::RwLock<Arc<Config>>>,
    ) -> Self {
        Self {
            root: canonical_home(&root),
            db: std::path::absolute(&db).unwrap_or(db),
            config,
            shared: Arc::default(),
        }
    }

    fn forge_kind_for_repo(&self, repo: &RepoKey) -> Option<ForgeKind> {
        let config = self
            .config
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        config.forge_for_repo(repo).map(|p| p.connection.kind)
    }

    pub(super) fn watch(&self, cache: &mut Cache) {
        let shared = self.shared.clone();
        if let Err(error) = cache.watch_item_changes(move |ids| {
            shared.marked.lock().expect("archive marks").extend(ids);
            shared.ready.notify_one();
        }) {
            tracing::warn!(%error, "could not watch the cache for item archive changes");
        }
    }

    pub(super) fn start(
        &self,
        lifecycle: Arc<perch_git::KeyedMutex>,
    ) -> tokio::task::JoinHandle<()> {
        let archive = self.clone();
        tokio::spawn(async move {
            if let Err(error) = archive.run(lifecycle).await {
                tracing::warn!(%error, "could not run the item archive exporter");
            }
        })
    }

    async fn run(&self, lifecycle: Arc<perch_git::KeyedMutex>) -> Result<(), String> {
        // The full pass reads everything committed before this point.
        self.shared.marked.lock().expect("archive marks").clear();
        let db = self.db.clone();
        let (mut cache, ids) = tokio::task::spawn_blocking(move || {
            let cache = Cache::open_read_only(&db)?;
            let ids = cache
                .load_items()?
                .into_iter()
                .map(|item| item.id)
                .collect();
            Ok::<_, CacheError>((cache, ids))
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;

        cache = self
            .write_batch(cache, &lifecycle, ids, ExportBatch::Startup)
            .await?;
        let (returned, ids) = tokio::task::spawn_blocking(move || {
            let ids = cache.load_history_ids();
            (cache, ids)
        })
        .await
        .map_err(|e| e.to_string())?;
        let mut cache: Option<Cache> = Some(returned);
        let mut history: BTreeSet<_> = ids.map_err(|e| e.to_string())?.into_iter().collect();
        let mut rebuilding_history = !history.is_empty();
        let mut index_pending = false;
        let mut index_due = tokio::time::Instant::now() + HISTORY_INDEX_INTERVAL;
        loop {
            if history.is_empty() {
                // Release the read-only SQLite connection and its page cache while idle.
                if let Some(idle_cache) = cache.take() {
                    let _ = tokio::task::spawn_blocking(move || {
                        idle_cache.shrink_memory();
                        drop(idle_cache);
                    })
                    .await;
                }
                tokio::select! {
                    _ = self.shared.ready.notified() => {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                    }
                    _ = tokio::time::sleep_until(index_due), if index_pending => {}
                }
            }
            let ids = std::mem::take(&mut *self.shared.marked.lock().expect("archive marks"));
            let (synced, interactive): (BTreeSet<_>, BTreeSet<_>) = ids
                .into_iter()
                .partition(|id| id.starts_with(HISTORY_SUBJECT_ID_PREFIX));
            history.extend(synced);
            if (!interactive.is_empty() || !history.is_empty()) && cache.is_none() {
                let db = self.db.clone();
                let opened = tokio::task::spawn_blocking(move || Cache::open_read_only(&db))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?;
                cache = Some(opened);
            }
            if !interactive.is_empty() {
                let c = cache.take().expect("archive cache opened");
                cache = Some(
                    self.write_batch(c, &lifecycle, interactive, ExportBatch::Interactive)
                        .await?,
                );
            }
            if !history.is_empty() {
                let batch = (0..HISTORY_EXPORT_BATCH)
                    .map_while(|_| history.pop_first())
                    .collect();
                let c = cache.take().expect("archive cache opened");
                cache = Some(
                    self.write_batch(c, &lifecycle, batch, ExportBatch::History)
                        .await?,
                );
                index_pending = true;
            }
            if index_pending
                && (tokio::time::Instant::now() >= index_due
                    || (rebuilding_history && history.is_empty()))
            {
                let shared = self.shared.clone();
                let root = self.root.clone();
                tokio::task::spawn_blocking(move || {
                    shared
                        .catalog
                        .lock()
                        .expect("archive catalog")
                        .write_indexes(&root, false);
                })
                .await
                .map_err(|e| e.to_string())?;
                index_pending = false;
                index_due = tokio::time::Instant::now() + HISTORY_INDEX_INTERVAL;
                if history.is_empty() {
                    rebuilding_history = false;
                }
            }
        }
    }

    async fn write_batch(
        &self,
        mut cache: Cache,
        lifecycle: &perch_git::KeyedMutex,
        ids: BTreeSet<String>,
        kind: ExportBatch,
    ) -> Result<Cache, String> {
        let mut missing = Vec::new();
        for id in ids {
            let guard = lifecycle.lock(format!("item {id}")).await;
            let archive = self.clone();
            let (returned, gone) = tokio::task::spawn_blocking(move || {
                // Keep the lifecycle lock across both reads and disk writes,
                // even if the async worker is canceled during the write.
                let _guard = guard;
                let gone = match archive.write_item(&cache, &id) {
                    Ok(false) => Some(id),
                    Ok(true) => None,
                    Err(error) => {
                        tracing::warn!(item = id, %error, "could not export item");
                        None
                    }
                };
                (cache, gone)
            })
            .await
            .map_err(|e| e.to_string())?;
            cache = returned;
            missing.extend(gone);
        }
        let archive = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut catalog = archive.shared.catalog.lock().expect("archive catalog");
            // Process vanished rows after writes so taking over a pull
            // request replaces its old archive before any cleanup.
            for id in missing {
                catalog.remove_item(&id, None);
            }
            // History can arrive faster than each full repository index
            // can be rewritten. Put a new repository on disk promptly,
            // and let the outer loop batch updates to existing indexes.
            catalog.write_indexes(&archive.root, kind == ExportBatch::History);
            if kind == ExportBatch::Startup {
                catalog.startup_complete = false;
                match cache.read_snapshot(|cache| stored_places(&archive.root, cache)) {
                    Ok(Ok(places)) => match archive.sweep(&catalog, places) {
                        Ok(()) => catalog.startup_complete = true,
                        Err(error) => warn_path(&archive.root.join("knowledge/perch/repos"), error),
                    },
                    Ok(Err(error)) | Err(error) => {
                        tracing::warn!(%error, "could not list items to sweep the archive")
                    }
                }
                let legacy = archive.root.join("knowledge/reviews");
                if let Err(error) = remove_dir(&legacy) {
                    warn_path(&legacy, error);
                }
            }
            cache
        })
        .await
        .map_err(|e| e.to_string())
    }

    fn write_item(&self, cache: &Cache, id: &str) -> Result<bool, String> {
        if id.starts_with(HISTORY_SUBJECT_ID_PREFIX) {
            return self.write_history(cache, id);
        }
        let gathered = cache
            .read_snapshot(|cache| {
                cache
                    .load_item(id)?
                    .map(|item| {
                        let forge_kind = self.forge_kind_for_repo(&item.repo);
                        let gathered = gather_archive(cache, &item, forge_kind)?;
                        Ok::<_, CacheError>((item, gathered))
                    })
                    .transpose()
            })
            .and_then(|result| result)
            .map_err(|error| error.to_string())?;
        let Some((item, gathered)) = gathered else {
            return Ok(false);
        };
        let place = place(&self.root, &item)
            .ok_or_else(|| format!("invalid repository or branch for {}", item.repo))?;
        let entry = Entry::new(
            &place,
            item.id.clone(),
            item.title(),
            item.subject.as_ref().map(ItemSubject::subject_state),
            item.is_archived(),
        );
        let files = render(&gathered, Mode::Archive);
        #[cfg(test)]
        if let Some(pause) = self.shared.after_gather.lock().unwrap().take() {
            pause();
        }
        self.shared
            .catalog
            .lock()
            .expect("archive catalog")
            .write_entry(place, entry, &files)
            .map_err(|error| error.to_string())?;
        Ok(true)
    }

    fn write_history(&self, cache: &Cache, id: &str) -> Result<bool, String> {
        let Some(perch_cache::HistoryEntry {
            subject,
            discussion,
            web_url,
        }) = cache.load_history_entry(id).map_err(|e| e.to_string())?
        else {
            return Ok(false);
        };
        let place = history_place(
            subject.repo(),
            Arc::from(repo_place(&self.root, subject.repo())),
            subject.kind(),
            subject.number(),
        );
        let entry = Entry::new(
            &place,
            id.into(),
            subject.title(),
            Some(subject.subject_state()),
            false,
        );
        let forge_kind = self.forge_kind_for_repo(subject.repo());
        let files = render(
            &gather_history(id, subject, &discussion, web_url, forge_kind),
            Mode::Archive,
        );
        self.shared
            .catalog
            .lock()
            .expect("archive catalog")
            .write_entry(place, entry, &files)
            .map_err(|e| e.to_string())?;
        Ok(true)
    }

    fn sweep(&self, catalog: &Catalog, places: Vec<Place>) -> io::Result<()> {
        let repos = self.root.join("knowledge/perch/repos");
        let mut repositories: HashMap<&Path, HashSet<&Path>> = HashMap::new();
        let mut unrebuilt = HashSet::new();
        let written: HashSet<_> = catalog.places.values().map(Place::path).collect();
        let mut items = HashSet::new();
        let mut parents = HashSet::new();
        for place in places.iter().chain(catalog.places.values()) {
            repositories
                .entry(&place.repo)
                .or_default()
                .insert(&place.item);
            let item = place.path();
            if !written.contains(&item) && item.exists() {
                unrebuilt.insert(place.repo.as_ref());
            }
            parents.extend(
                item.ancestors()
                    .skip(1)
                    .take_while(|parent| parent.starts_with(&repos))
                    .map(Path::to_owned),
            );
            items.insert(item);
        }
        // This subtree is the generated export. Follow the complete set of
        // live paths, instead of inferring repository boundaries from depth or
        // reserved words. A legacy namespace can itself be called "pulls".
        let mut pending = vec![repos.clone()];
        while let Some(dir) = pending.pop() {
            for child in child_dirs(&dir)? {
                if items.contains(&child) {
                    continue;
                }
                if parents.contains(&child) {
                    pending.push(child);
                } else {
                    remove_dir(&child)?;
                }
            }
            prune_temporary_files(&dir)?;
            if !repositories.contains_key(dir.as_path()) {
                // A legacy repository can now be only a namespace.
                perch_knowledge::remove_file(&dir.join("INDEX.md"))?;
            }
        }
        // History items are exported in the next batch. Until then their
        // retained directories may still be from a layout with nested repos.
        for repo in unrebuilt {
            if !perch_knowledge::contains_only_archive_items(repo, &repositories[repo]) {
                return Err(io::Error::other(format!(
                    "repository archive still contains unexpected entries at {}",
                    repo.display()
                )));
            }
        }
        remove_empty_dir(&repos)
    }

    /// The caller holds the item's lifecycle lock through this call.
    pub(super) async fn delete(&self, item: Item) {
        let archive = self.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || {
            let mut catalog = archive.shared.catalog.lock().expect("archive catalog");
            let current = place(&archive.root, &item);
            // A takeover can have committed before the exporter replaces
            // the old row's contents at the same path.
            if let Some(place) = &current {
                if let Some(entry) = catalog
                    .repos
                    .get(&place.repo)
                    .and_then(|entries| entries.get(&place.item))
                {
                    if entry.id != item.id {
                        match Cache::open_read_only(&archive.db)
                            .and_then(|cache| cache.load_item(&entry.id))
                        {
                            Ok(None) => {
                                let stale_id = entry.id.clone();
                                catalog.remove_item(&stale_id, None);
                            }
                            Ok(Some(_)) => {}
                            Err(error) => {
                                tracing::warn!(%error, "could not check the previous archive owner")
                            }
                        }
                    }
                }
            }
            catalog.remove_item(&item.id, current);
            if catalog.startup_complete {
                catalog.write_indexes(&archive.root, false);
            }
        })
        .await
        {
            tracing::warn!(%error, "could not delete item archive");
        }
    }
}

impl Ctx {
    pub(super) async fn knowledge_dir(&self, item: &Item) -> Option<PathBuf> {
        let path = item_path(item)?;
        let key = item.repo.clone();
        let archive = self.knowledge.clone();
        let id = item.id.clone();
        tokio::task::spawn_blocking(move || {
            let place = Place {
                key: key.clone(),
                repo: Arc::from(repo_place(&archive.root, &key)),
                item: Arc::from(path),
            };
            let mut catalog = archive.shared.catalog.lock().expect("archive catalog");
            if !catalog.startup_complete {
                drop(catalog);
                let cache = Cache::open_read_only(&archive.db).ok()?;
                return existing_knowledge_dir(
                    &archive.root,
                    &key,
                    Some(&place),
                    cache
                        .read_snapshot(|cache| stored_places(&archive.root, cache))
                        .ok()?
                        .ok()?,
                );
            }
            let entries = catalog.repos.get(&place.repo)?;
            if !entries.iter().any(|(path, entry)| {
                *path != place.item
                    && entry.id != id
                    && std::fs::symlink_metadata(place.repo.join(path).join("INDEX.md"))
                        .is_ok_and(|metadata| metadata.is_file())
            }) {
                return None;
            }
            if let Err(error) = ensure_dir(&place.repo).and_then(|()| {
                if !place.repo.join("INDEX.md").is_file() {
                    catalog.write_index(&archive.root, &place.repo)?;
                }
                Ok(())
            }) {
                warn_path(&place.repo, error);
                return None;
            }
            Some(place.repo.to_path_buf())
        })
        .await
        .ok()
        .flatten()
    }
}

/// Locate the existing archive for a standalone Ask, without starting the
/// engine or creating files. GitHub may have an item Perch has never opened.
pub fn cached_knowledge_dir(
    root: &Path,
    repo: &RepoKey,
    kind: ItemKind,
    number: u64,
) -> Option<PathBuf> {
    let root = canonical_home(root);
    let cache = Cache::open_read_only(&root.join("perch.db")).ok()?;
    let (target, places) = cache
        .read_snapshot(|cache| {
            Ok::<_, CacheError>((
                cache.find_item_by_subject(repo, kind, number)?,
                stored_places(&root, cache)?,
            ))
        })
        .ok()?
        .ok()?;
    let key = target.as_ref().map_or(repo, |item| &item.repo);
    let own = target.as_ref().and_then(|item| place(&root, item));
    existing_knowledge_dir(&root, key, own.as_ref(), places)
}

/// How many files and directories a configured source may hold. The check
/// stops there and the source is not shared, as OpenCode's own scan of a
/// granted directory stops.
pub const SOURCE_ENTRY_LIMIT: usize = 200_000;

/// How long a source's check is trusted. A run checks its sources when it
/// is admitted and again when it starts, and Settings shows the same
/// answer, so one walk of a large source serves all of them.
const SOURCE_CHECK_TTL: Duration = Duration::from_secs(60);

/// Each source's last check, by directory, kept after it goes stale so a
/// change of answer can be told from the same answer again.
type SourceChecks = HashMap<PathBuf, (Instant, Result<(), String>)>;
static SOURCE_CHECKS: Mutex<Option<SourceChecks>> = Mutex::new(None);

/// Why a configured source can't be shared with runs, or `None` when it can.
/// A fresh answer is reused; a new one that differs from the last is logged.
fn source_problem(dir: &Path) -> Option<String> {
    let cached = SOURCE_CHECKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|checks| checks.get(dir).cloned());
    if let Some((at, result)) = &cached {
        if at.elapsed() < SOURCE_CHECK_TTL {
            return result.clone().err();
        }
    }
    let result = perch_knowledge::check_source(dir, SOURCE_ENTRY_LIMIT);
    if cached.as_ref().map(|(_, previous)| previous) != Some(&result) {
        match &result {
            Err(why) => {
                tracing::warn!(dir = %dir.display(), %why, "knowledge source is not shared with runs")
            }
            Ok(()) if cached.is_some() => {
                tracing::info!(dir = %dir.display(), "knowledge source is shared with runs again")
            }
            Ok(()) => {}
        }
    }
    SOURCE_CHECKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_or_insert_with(HashMap::new)
        .insert(dir.to_owned(), (Instant::now(), result.clone()));
    result.err()
}

/// Why each configured source that can't be shared isn't, by its `dir` as
/// config.toml has it, for the Settings page.
pub fn knowledge_problems(root: &Path, config: &Config) -> BTreeMap<PathBuf, String> {
    let root = canonical_home(root).join("knowledge");
    config
        .knowledge
        .iter()
        .filter(|source| source.validate().is_ok())
        .filter_map(|source| {
            source_problem(&root.join(&source.dir)).map(|why| (source.dir.clone(), why))
        })
        .collect()
}

/// Check every configured source again and give Settings what changed.
pub(super) async fn refresh_knowledge_status(ctx: Ctx) {
    let config = ctx.config();
    let root = ctx.preparer.store().root().to_owned();
    let problems = tokio::task::spawn_blocking(move || knowledge_problems(&root, &config))
        .await
        .unwrap_or_default();
    ctx.settings.set_knowledge_problems(&ctx, problems);
}

/// Locate configured sources on the engine and check whether the backend
/// can add them alongside the existing read grants.
pub fn external_knowledge_dirs(
    root: &Path,
    config: &Config,
    repo: &RepoKey,
    backend: perch_agent::Backend,
    cwd: &Path,
    read_dirs: &[PathBuf],
    mode: &perch_agent::Mode,
) -> Vec<PathBuf> {
    if config.knowledge.is_empty() {
        return Vec::new();
    }
    let root = canonical_home(root).join("knowledge");
    let mut added = read_dirs.to_vec();
    for source in &config.knowledge {
        if !source.applies_to(repo) || source.validate().is_err() {
            continue;
        }
        let dir = root.join(&source.dir);
        if dir
            .to_str()
            .is_none_or(|path| path.contains(char::is_control))
            || added.contains(&dir)
            || source_problem(&dir).is_some()
        {
            continue;
        }
        if perch_agent::can_add_read_dir(backend, cwd, &added, &dir, mode) {
            added.push(dir);
        }
    }
    added.split_off(read_dirs.len())
}

fn legacy_repo_dir(root: &Path, raw: &str) -> PathBuf {
    let parts: PathBuf = raw
        .split('/')
        .map(|part| encode_component(&part.to_lowercase()))
        .collect();
    root.join("knowledge/perch/repos").join(parts)
}

fn existing_knowledge_dir(
    root: &Path,
    key: &RepoKey,
    own: Option<&Place>,
    places: Vec<Place>,
) -> Option<PathBuf> {
    let other_keys: HashSet<_> = places
        .iter()
        .map(|p| &p.key)
        .filter(|k| *k != key)
        .collect();
    let expected: HashSet<&Path> = places
        .iter()
        .filter(|place| &place.key == key)
        .map(|p| p.item.as_ref())
        .collect();
    let has_index =
        |dir: &Path| std::fs::symlink_metadata(dir.join("INDEX.md")).is_ok_and(|m| m.is_file());
    // Before the exporter rebuilds, legacy clients may still have only
    // the nested archive layout on disk. Never grant a parent and all of
    // its subgroup repositories as a single read directory.
    let mut candidates = Vec::new();
    for dir in [
        repo_place(root, key),
        legacy_repo_dir(root, key.display_name()),
        legacy_repo_dir(root, key.as_str()),
    ] {
        if !candidates.contains(&dir) {
            candidates.push(dir);
        }
    }
    candidates.into_iter().find(|repo| {
        perch_knowledge::has_repository_index(repo)
            && expected
                .iter()
                .any(|p| own.is_none_or(|o| o.item.as_ref() != *p) && has_index(&repo.join(p)))
            && perch_knowledge::contains_only_archive_items(repo, &expected)
            && !other_keys.iter().any(|key| {
                [
                    repo_place(root, key),
                    legacy_repo_dir(root, key.display_name()),
                    legacy_repo_dir(root, key.as_str()),
                ]
                .iter()
                .any(|foreign| {
                    foreign.starts_with(repo) && perch_knowledge::has_repository_index(foreign)
                })
            })
    })
}

fn prune_repo(root: &Path, repo: &Path) -> io::Result<()> {
    let boundary = root.join("knowledge/perch/repos");
    if repo == boundary || !repo.starts_with(&boundary) {
        return Err(io::Error::other("repository outside knowledge archive"));
    }
    for kind in ITEM_KINDS {
        remove_empty_dir(&repo.join(kind))?;
    }
    remove_empty_dir(&repo.join("github"))?;
    remove_empty_dir(&repo.join("history"))?;
    // The only file at this level is the generated index. Keep it when
    // any item directories (including ones still being rebuilt) remain.
    let index = repo.join("INDEX.md");
    if ITEM_KINDS.iter().all(|kind| {
        matches!(std::fs::symlink_metadata(repo.join(kind)), Err(error) if error.kind() == io::ErrorKind::NotFound)
    }) {
        perch_knowledge::remove_file(&index)?;
        for dir in repo.ancestors().take_while(|dir| *dir != boundary) {
            remove_empty_dir(dir)?;
        }
    }
    Ok(())
}

fn warn_path(path: &Path, error: io::Error) {
    tracing::warn!(path = %path.display(), %error, "could not update item archive");
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::backend::{
        delete_item, take_pull_request,
        tests::{ctx, nowhere, pull_request},
    };
    use jiff::Timestamp;
    use perch_core::{
        Author, CheckState, Checks, CommentMessage, CommentThread, Discussion, ItemCheckout,
        ItemSubject, NewReviewerAttempt, ReviewAdmission, ReviewGroupStatus, ReviewSnapshot,
        ReviewerPhase, ThreadOrigin,
    };
    use std::fs;

    #[test]
    fn external_knowledge_grants_only_matching_configured_safe_directories() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let knowledge = root.join("knowledge");
        for relative in [
            "discord/slatedb",
            "notes",
            "perch",
            "unconfigured",
            "includes-link",
            "includes-instructions/topic",
        ] {
            fs::create_dir_all(knowledge.join(relative)).unwrap();
        }
        fs::write(knowledge.join("notes/INDEX.md"), "# Notes").unwrap();
        fs::write(
            knowledge.join("includes-instructions/topic/AGENTS.md"),
            "text",
        )
        .unwrap();
        let home = root.join("perch-home");
        std::os::unix::fs::symlink(&root, &home).unwrap();
        std::os::unix::fs::symlink(knowledge.join("perch"), knowledge.join("alias")).unwrap();
        std::os::unix::fs::symlink(&root, knowledge.join("includes-link/outside")).unwrap();
        let config = Config::parse_text(
            r#"
[[knowledge]]
dir = "discord/slatedb"
repos = ["slatedb/slatedb", "slatedb/slatedb-go"]
[[knowledge]]
dir = "notes"
[[knowledge]]
dir = "alias"
[[knowledge]]
dir = "includes-link"
[[knowledge]]
dir = "includes-instructions"
[[knowledge]]
dir = "missing"
"#,
        )
        .unwrap();
        let grants = |repo: &str| {
            let repo: RepoKey = repo.parse().unwrap();
            external_knowledge_dirs(
                &home,
                &config,
                &repo,
                perch_agent::Backend::ClaudeCode,
                &root,
                &[],
                &perch_agent::Mode::Ask,
            )
        };
        assert_eq!(
            grants("SlateDB/SlateDB-Go"),
            [knowledge.join("discord/slatedb"), knowledge.join("notes")]
        );
        assert_eq!(
            grants("github.com/SLATEDB/slatedb-go"),
            grants("slatedb/slatedb-go")
        );
        assert_eq!(
            grants("ghe.corp/slatedb/slatedb-go"),
            [knowledge.join("notes")]
        );
        assert_eq!(grants("perch-code/perch"), [knowledge.join("notes")]);
        assert!(!knowledge.join("missing").exists());

        // Settings is told why each source that is skipped is.
        let problems = knowledge_problems(&home, &config);
        let why = |dir: &str| problems.get(Path::new(dir)).map(String::as_str);
        assert_eq!(why("discord/slatedb"), None);
        assert_eq!(why("notes"), None);
        assert_eq!(why("missing"), Some("the directory does not exist"));
        assert_eq!(why("includes-link"), Some("outside is a symlink"));
        assert_eq!(
            why("includes-instructions"),
            Some("topic/AGENTS.md is an agent instructions file")
        );
        assert!(why("alias").is_some());
    }

    #[test]
    fn a_source_is_walked_once_while_its_check_is_fresh() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().canonicalize().unwrap().join("notes");
        fs::create_dir_all(&source).unwrap();
        assert_eq!(source_problem(&source), None);
        // A link made now is not seen until the check goes stale, so a run's
        // admission and its start walk a large source once between them.
        std::os::unix::fs::symlink(&source, source.join("loop")).unwrap();
        assert_eq!(source_problem(&source), None);
        SOURCE_CHECKS
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .get_mut(&source)
            .unwrap()
            .0 -= SOURCE_CHECK_TTL;
        assert_eq!(source_problem(&source), Some("loop is a symlink".into()));
    }

    fn worktree(repo: &str, branch: &str) -> Item {
        let mut item = Item::new(&repo.parse().unwrap(), Timestamp::now());
        item.checkout = Some(ItemCheckout {
            branch: branch.into(),
            base_ref: "main".into(),
            head_sha: "head".into(),
            path: "/checkout".into(),
            owned: false,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        item
    }

    #[test]
    fn archive_places_are_stable_and_distinguish_worktrees() {
        let root = Path::new("/perch-home");
        let slash = worktree("Acme/Widgets", "fix/wal");
        let hyphen = worktree("acme/widgets", "fix-wal");
        let upper = worktree("acme/widgets", "Fix");
        let lower = worktree("acme/widgets", "fix");
        let path = |item: &Item| place(root, item).unwrap();
        assert_eq!(path(&slash).repo, path(&hyphen).repo);
        assert_ne!(path(&slash), path(&hyphen));
        assert_ne!(path(&upper), path(&lower));
        let mut changed = slash.clone();
        changed.checkout.as_mut().unwrap().branch = "renamed".into();
        assert_ne!(path(&changed), path(&slash));
        changed.subject = Some(ItemSubject::PullRequest(pull_request(7)));
        assert_eq!(path(&changed).item.as_ref(), Path::new("pulls/7"));
    }

    async fn flush(ctx: &Ctx, startup: bool) {
        let archive = &ctx.knowledge;
        let cache = Cache::open_read_only(&archive.db).unwrap();
        let ids = if startup {
            cache
                .load_items()
                .unwrap()
                .into_iter()
                .map(|item| item.id)
                .collect()
        } else {
            std::mem::take(&mut *archive.shared.marked.lock().unwrap())
        };
        archive
            .write_batch(
                cache,
                &ctx.item_lifecycle,
                ids,
                if startup {
                    ExportBatch::Startup
                } else {
                    ExportBatch::Interactive
                },
            )
            .await
            .unwrap();
    }

    fn tree(path: &Path) -> BTreeMap<PathBuf, String> {
        fn read(root: &Path, path: &Path, out: &mut BTreeMap<PathBuf, String>) {
            for entry in fs::read_dir(path).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    read(root, &entry.path(), out);
                } else {
                    out.insert(
                        entry.path().strip_prefix(root).unwrap().into(),
                        fs::read_to_string(entry.path()).unwrap(),
                    );
                }
            }
        }
        let mut files = BTreeMap::new();
        read(path, path, &mut files);
        files
    }

    pub(in crate::backend) async fn assert_rebuild(ctx: &Ctx) {
        flush(ctx, false).await;
        let root = ctx.knowledge.root.join("knowledge/perch");
        let before = tree(&root);
        assert!(before.keys().any(|file| file.ends_with("findings.md")));
        fs::remove_dir_all(&root).unwrap();
        *ctx.knowledge.shared.catalog.lock().unwrap() = Catalog::default();
        flush(ctx, true).await;
        assert_eq!(tree(&root), before);
    }

    pub(in crate::backend) fn admit_review(cache: &Cache, item: &Item, id: &str) {
        let now = Timestamp::now();
        cache
            .admit_review_group(&ReviewAdmission {
                group_id: id.into(),
                snapshot: ReviewSnapshot {
                    id: format!("{id}-snapshot"),
                    item_id: item.id.clone(),
                    repository: item.repo.to_string(),
                    branch_label: item.branch().map(str::to_string),
                    requested_base_ref: "main".into(),
                    base_tip_sha: "base".into(),
                    merge_base_sha: "base".into(),
                    head_sha: "head".into(),
                    dirty_edits_excluded: false,
                    retention_key: format!("{id}-retention"),
                    retained_ref: None,
                    manifest_path: None,
                    diff_path: None,
                    created_at: now,
                    worktree_parent_sha: None,
                },
                attempts: vec![NewReviewerAttempt {
                    id: format!("{id}-attempt"),
                    run_id: None,
                    backend: "codex".into(),
                    executable: None,
                    executable_version: None,
                    model: "test".into(),
                    effort: "low".into(),
                    adapter_version: "1".into(),
                    output_format_version: "1".into(),
                    created_at: now,
                }],
                admitted_at: now,
                instructions: None,
            })
            .unwrap();
    }

    pub(in crate::backend) fn finish_review(cache: &Cache, id: &str) {
        let now = Timestamp::now();
        let attempt = format!("{id}-attempt");
        cache
            .transition_review_group(id, ReviewGroupStatus::Reviewing, now)
            .unwrap();
        cache
            .transition_reviewer_attempt(&attempt, ReviewerPhase::Reviewing, now)
            .unwrap();
        cache
            .transition_reviewer_attempt(&attempt, ReviewerPhase::Completed, now)
            .unwrap();
        cache
            .transition_review_group(id, ReviewGroupStatus::Reconciling, now)
            .unwrap();
        cache
            .finish_review_group(id, ReviewGroupStatus::Completed, now)
            .unwrap();
    }

    fn private_thread(item: &Item, id: &str) -> CommentThread {
        let now = Timestamp::now();
        CommentThread {
            id: id.into(),
            worktree_id: item.id.clone(),
            origin: ThreadOrigin::Local,
            remote: None,
            anchor: None,
            outdated: false,
            resolved: false,
            can_resolve: false,
            created_at: now,
            messages: vec![CommentMessage {
                id: format!("{id}-question"),
                thread_id: id.into(),
                origin: ThreadOrigin::Local,
                author: Author::User,
                body: "Private question".into(),
                created_at: now,
                run: None,
                remote_id: None,
                handle: None,
                html_url: None,
                diff_hunk: None,
                reactions: Default::default(),
            }],
        }
    }

    #[tokio::test]
    async fn the_first_poll_proceeds_before_a_large_archive_is_written() {
        use crate::backend::{command_loop, connections::Inbound, tests::serve_by_method};

        let (url, requests) = serve_by_method(|_, _, _| ("200 OK", "[]".into()));
        let tmp = tempfile::tempdir().unwrap();
        let (ctx, _) = ctx(&tmp.path().canonicalize().unwrap(), &url, &[]);
        ctx.with_cache(|cache| {
            for number in 0..2_000 {
                cache
                    .insert_item(&worktree("local/notes", &format!("branch-{number}")))
                    .unwrap();
            }
        });

        let (gathered, gathered_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        *ctx.knowledge.shared.after_gather.lock().unwrap() = Some(Box::new(move || {
            let _ = gathered.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
        }));
        let (commands, inbound) = tokio::sync::mpsc::unbounded_channel();
        let engine = tokio::spawn(command_loop(ctx.clone(), inbound));
        tokio::time::timeout(Duration::from_secs(5), gathered_rx)
            .await
            .unwrap()
            .unwrap();
        assert!(requests
            .lock()
            .unwrap()
            .iter()
            .any(|path| path.starts_with("/notifications")));
        assert!(!ctx.knowledge.root.join("knowledge/perch/repos").exists());
        commands.send(Inbound::Shutdown).unwrap();
        tokio::time::timeout(Duration::from_secs(5), engine)
            .await
            .unwrap()
            .unwrap();
        release.send(()).unwrap();
    }

    #[tokio::test]
    async fn delete_waits_for_an_export_that_already_gathered_the_item() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _) = ctx(&dir.path().canonicalize().unwrap(), &nowhere(), &[]);
        let item = worktree("a/b", "ready");
        let path = place(&ctx.knowledge.root, &item).unwrap().path();
        ctx.with_cache(|cache| cache.insert_item(&item).unwrap());

        let (gathered, gathered_rx) = tokio::sync::oneshot::channel();
        let (resume, resume_rx) = std::sync::mpsc::channel();
        *ctx.knowledge.shared.after_gather.lock().unwrap() = Some(Box::new(move || {
            gathered.send(()).unwrap();
            resume_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        }));
        let writing = tokio::spawn({
            let ctx = ctx.clone();
            async move { flush(&ctx, false).await }
        });
        gathered_rx.await.unwrap();
        let mut deleting = tokio::spawn({
            let ctx = ctx.clone();
            let id = item.id.clone();
            async move { delete_item(&ctx, &id, true).await }
        });
        let blocked = tokio::time::timeout(Duration::from_millis(50), &mut deleting).await;
        resume.send(()).unwrap();
        assert!(blocked.is_err(), "Delete must wait for the exporter");
        writing.await.unwrap();
        deleting.await.unwrap().unwrap();
        flush(&ctx, false).await;
        assert!(!path.exists());
    }

    #[test]
    fn standalone_knowledge_lookup_accepts_both_public_names_and_existing_archive_layouts() {
        for prefix in ["", "github.com/"] {
            let home = tempfile::tempdir().unwrap();
            let root = home.path().canonicalize().unwrap();
            let cache = Cache::open(&root.join("perch.db"), None).unwrap();
            let item = worktree("github.com/Acme/Widgets", "feature");
            cache.insert_item(&item).unwrap();
            let archive = root.join(format!("knowledge/perch/repos/{prefix}acme/widgets"));
            std::fs::create_dir_all(&archive).unwrap();
            std::fs::write(archive.join("INDEX.md"), "# Perch items\n\n- `entry/`").unwrap();
            let entry = archive.join(item_path(&item).unwrap());
            std::fs::create_dir_all(&entry).unwrap();
            std::fs::write(entry.join("INDEX.md"), "item").unwrap();
            for repo in ["Acme/Widgets", "github.com/Acme/Widgets"] {
                assert_eq!(
                    cached_knowledge_dir(&root, &repo.parse().unwrap(), ItemKind::Issue, 1),
                    Some(archive.clone())
                );
            }
            assert_eq!(
                cached_knowledge_dir(
                    &root,
                    &"ghe.example/acme/widgets".parse().unwrap(),
                    ItemKind::Issue,
                    1,
                ),
                None
            );
        }
    }

    #[test]
    fn pruning_legacy_namespaces_stops_at_the_archive_and_keeps_siblings() {
        let temp = tempfile::tempdir().unwrap();
        let repos = temp.path().join("knowledge/perch/repos");
        let stale = repos.join("host/group/deep/subgroup/old");
        let sibling = repos.join("host/group/other/INDEX.md");
        std::fs::create_dir_all(stale.join("issues")).unwrap();
        std::fs::create_dir_all(sibling.parent().unwrap()).unwrap();
        std::fs::write(&sibling, "other repository").unwrap();
        prune_repo(temp.path(), &stale).unwrap();
        assert!(!repos.join("host/group/deep").exists());
        assert!(sibling.is_file());
        assert!(prune_repo(temp.path(), &repos).is_err());
    }

    #[tokio::test]
    async fn nested_repository_archives_have_disjoint_read_grants_and_sweep_reserved_names_safely()
    {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let (ctx, _) = ctx(&home, &nowhere(), &[]);
        let archive = &ctx.knowledge;
        let repos = [
            "gitlab.example/g/team",
            "gitlab.example/g/team/pulls/17",
            "gitlab.example/g/team/issues",
            "gitlab.example/g/team/worktrees",
            "gitlab.example/g/team/github/issues/27",
        ];
        let mut items = Vec::new();
        for repo in repos {
            for name in ["one", "two"] {
                let item = worktree(repo, name);
                ctx.with_cache(|cache| cache.insert_item(&item).unwrap());
                items.push(item);
            }
        }
        let mut old = HashSet::new();
        for item in &items {
            let legacy = legacy_repo_dir(&archive.root, item.repo.as_str());
            let entry = legacy.join(item_path(item).unwrap());
            fs::create_dir_all(&entry).unwrap();
            fs::write(legacy.join("INDEX.md"), "# Perch items\n\n- `entry/`").unwrap();
            fs::write(entry.join("INDEX.md"), item.repo.as_str()).unwrap();
            old.insert(legacy);
        }
        assert!(
            ctx.knowledge_dir(&items[0]).await.is_none(),
            "a legacy directory containing another repository is never shared"
        );
        let isolated_legacy = legacy_repo_dir(&archive.root, items[2].repo.as_str());
        assert_eq!(
            ctx.knowledge_dir(&items[2]).await,
            Some(isolated_legacy),
            "an isolated leaf in the legacy layout remains readable"
        );
        let fresh = items
            .iter()
            .step_by(2)
            .map(|item| place(&archive.root, item).unwrap().repo)
            .collect::<Vec<_>>();
        flush(&ctx, true).await;
        assert!(old.iter().all(|dir| !dir.exists()));
        for (i, path) in fresh.iter().enumerate() {
            assert_eq!(
                ctx.knowledge_dir(&items[i * 2]).await.as_deref(),
                Some(path.as_ref())
            );
            for other in fresh.iter().filter(|other| *other != path) {
                assert!(!other.starts_with(path));
            }
            assert!(path
                .join(item_path(&items[i * 2]).unwrap())
                .join("INDEX.md")
                .is_file());
        }
        // A second sweep and removal of the parent's last items preserve its former descendants.
        flush(&ctx, true).await;
        for item in &items[..2] {
            delete_item(&ctx, &item.id, true).await.unwrap();
        }
        flush(&ctx, false).await;
        assert!(!fresh[0].exists());
        assert!(fresh
            .iter()
            .skip(1)
            .all(|path| path.join("INDEX.md").is_file()));
    }

    #[tokio::test]
    async fn startup_uses_the_existing_index_through_a_symlinked_home() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let (mut ctx, _) = ctx(&home, &nowhere(), &[]);
        let actual = ctx.knowledge.root.clone();
        fs::create_dir_all(&actual).unwrap();
        let alias = home.join("alias");
        std::os::unix::fs::symlink(&actual, &alias).unwrap();
        ctx.knowledge = Archive::new(alias, ctx.knowledge.db.clone(), ctx.config.clone());

        let items = ["one", "two", "three"].map(|branch| worktree("a/b", branch));
        ctx.with_cache(|cache| {
            for item in &items {
                cache.insert_item(item).unwrap();
            }
        });
        flush(&ctx, true).await;
        let repo = repo_place(&actual, &"a/b".parse().unwrap());
        let index = repo.join("INDEX.md");
        let contents = fs::read_to_string(&index).unwrap();
        let mtime = fs::metadata(&index).unwrap().modified().unwrap();

        *ctx.knowledge.shared.catalog.lock().unwrap() = Catalog::default();
        let archive = &ctx.knowledge;
        let cache = Cache::open_read_only(&archive.db).unwrap();
        assert_eq!(ctx.knowledge_dir(&items[0]).await, Some(repo.clone()));
        for item in &items[..2] {
            assert!(archive.write_item(&cache, &item.id).unwrap());
        }
        assert_eq!(ctx.knowledge_dir(&items[0]).await, Some(repo));
        delete_item(&ctx, &items[1].id, true).await.unwrap();
        assert!(!place(&actual, &items[1]).unwrap().path().exists());
        assert_eq!(fs::read_to_string(&index).unwrap(), contents);
        assert_eq!(fs::metadata(&index).unwrap().modified().unwrap(), mtime);
    }

    #[tokio::test]
    async fn the_live_archive_matches_a_rebuild_after_unopened_item_changes_and_takeover() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _) = ctx(&dir.path().canonicalize().unwrap(), &nowhere(), &[]);
        let archive = &ctx.knowledge;
        let mut branch = worktree("a/b", "branch");
        let mut pull = Item::new(&"a/b".parse().unwrap(), Timestamp::now());
        pull.subject = Some(ItemSubject::PullRequest(pull_request(7)));
        let pull_id = pull.id.clone();
        let branch_path = place(&archive.root, &branch).unwrap().path();
        let pull_place = place(&archive.root, &pull).unwrap();
        let pull_path = pull_place.path();
        ctx.with_cache(|cache| {
            cache.insert_item(&branch).unwrap();
            cache.insert_item(&pull).unwrap();
            cache
                .insert_comment_thread(&private_thread(&pull, "question"))
                .unwrap();
            cache
                .insert_comment_thread(&private_thread(&pull, "removed"))
                .unwrap();
            admit_review(cache, &pull, "pull-review");
        });
        flush(&ctx, true).await;
        assert!(branch_path.join("INDEX.md").is_file());
        assert!(pull_path.join("private/removed.md").is_file());
        assert_eq!(
            ctx.knowledge_dir(&branch).await.as_deref(),
            Some(pull_place.repo.as_ref())
        );

        ctx.with_cache(|cache| {
            cache
                .store_checks(
                    &pull.id,
                    &pull.pull_request().unwrap().head_sha,
                    &Checks {
                        state: CheckState::Passing,
                        url: None,
                        runs: vec![perch_core::Check {
                            name: "unit tests".into(),
                            workflow: None,
                            event: None,
                            state: perch_core::CheckRunState::Success,
                            description: None,
                            url: None,
                            started_at: None,
                            completed_at: None,
                            kind: perch_core::CheckKind::StatusContext,
                        }],
                    },
                )
                .unwrap();
            cache.delete_private_messages("removed").unwrap();
            finish_review(cache, "pull-review");
        });
        flush(&ctx, false).await;
        assert!(
            pull_path.join("checks.md").is_file(),
            "checks without a stored discussion"
        );
        assert!(!pull_path.join("private/removed.md").exists());
        assert!(fs::read_to_string(pull_path.join("findings.md"))
            .unwrap()
            .contains("### Review #1 · `head` · completed"));

        let mut merged = pull_request(7);
        merged.merged = true;
        merged.state = "closed".into();
        pull.subject = Some(ItemSubject::PullRequest(merged.clone()));
        ctx.with_cache(|cache| {
            cache.update_item(&pull).unwrap();
            cache
                .rewrite_discussion(&pull.id, &Discussion::default())
                .unwrap();
        });
        flush(&ctx, false).await;
        assert!(fs::read_to_string(pull_place.repo.join("INDEX.md"))
            .unwrap()
            .contains("merged"));

        ctx.with_cache(|cache| {
            admit_review(cache, &branch, "branch-review");
            finish_review(cache, "branch-review");
            assert!(take_pull_request(cache, &mut branch, merged).unwrap());
            assert!(cache.load_item(&pull_id).unwrap().is_none());
            assert_eq!(
                cache
                    .list_review_groups(&branch.id, None, 10)
                    .unwrap()
                    .len(),
                2
            );
            assert!(cache.load_discussion(&branch.id).unwrap().is_some());
        });
        flush(&ctx, false).await;
        assert!(!branch_path.exists());
        assert!(pull_path.join("private/question.md").is_file());
        assert!(ctx.knowledge_dir(&branch).await.is_none());

        let knowledge = archive.root.join("knowledge");
        let before = tree(&knowledge);
        let repo_index = pull_place.repo.join("INDEX.md");
        let mtime = fs::metadata(&repo_index).unwrap().modified().unwrap();
        flush(&ctx, true).await;
        assert_eq!(
            fs::metadata(&repo_index).unwrap().modified().unwrap(),
            mtime
        );
        fs::remove_dir_all(knowledge.join("perch")).unwrap();
        let legacy = knowledge.join("reviews/a/b");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("old.md"), "old history").unwrap();
        let abandoned = pull_place.repo.join("pulls/23");
        fs::create_dir_all(&abandoned).unwrap();
        fs::write(abandoned.join("INDEX.md"), "left after a crash").unwrap();
        // A fresh process starts with an empty catalog.
        *ctx.knowledge.shared.catalog.lock().unwrap() = Catalog::default();
        flush(&ctx, true).await;
        assert_eq!(tree(&knowledge), before);
        assert!(!abandoned.exists());
        assert!(!knowledge.join("reviews").exists());
        delete_item(&ctx, &branch.id, true).await.unwrap();
        assert!(!pull_path.exists());
        assert!(!pull_place.repo.exists());
        flush(&ctx, false).await;
        assert!(!pull_path.exists());
    }

    #[tokio::test]
    async fn archive_preserves_file_comment_threads_for_non_github_com_config() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let cfg = Config::parse(
            r#"
            [forge.providers.lab]
            kind = "gitlab"
            host = "gitlab.example"
            [forge.providers.lab.auth]
            token = "glpat-fixture"

            [[repo]]
            repo = "gitlab.example/group/sub/app"
            path = "gl"
            "#,
        )
        .unwrap();
        let (ctx, _) = ctx(&home, &nowhere(), &[]);
        *ctx.config.write().unwrap() = Arc::new(cfg.clone());
        let gl_repo: RepoKey = "gitlab.example/group/sub/app".parse().unwrap();
        let mut gl_pr = pull_request(11);
        gl_pr.repo = gl_repo.clone();
        gl_pr.head_repo = Some(gl_repo.clone());
        gl_pr.head_sha = "glsha".into();
        gl_pr.html_url = "https://gitlab.example/group/sub/app/-/merge_requests/11".into();
        let mut gl_item = worktree("gitlab.example/group/sub/app", "feature");
        gl_item.id = "gl-item-11".into();
        gl_item.repo = gl_repo;
        gl_item.subject = Some(ItemSubject::PullRequest(gl_pr.clone()));
        let gl_disc = Discussion {
            review_comments: vec![perch_core::ReviewComment {
                id: 303,
                remote_id: Some(perch_core::RemoteId::new("gl:note:303")),
                handle: Some(perch_core::RemoteHandle::new("gl:note:303")),
                reply_handle: None,
                pull_request_review_id: Some(1),
                in_reply_to_id: None,
                user: "alice".into(),
                user_avatar_url: String::new(),
                body: "https://gitlab.example/group/sub/app/-/blob/glsha/src/lib.rs#L5-8\n\nArchive anchor".into(),
                path: "src/lib.rs".into(),
                line: None,
                original_line: None,
                start_line: None,
                original_start_line: None,
                diff_hunk: String::new(),
                side: perch_core::Side::Right,
                start_side: None,
                commit_id: String::new(),
                original_commit_id: String::new(),
                created_at: Timestamp::now(),
                updated_at: None,
                html_url: "https://gitlab.example/group/sub/app/-/merge_requests/11#note_303".into(),
                reactions: Default::default(),
                viewer_can_delete: false,
                viewer_can_update: false,
            }],
            ..Default::default()
        };
        ctx.with_cache(|cache| {
            cache.insert_item(&gl_item).unwrap();
            cache.store_discussion(&gl_item.id, &gl_disc).unwrap();
            cache
                .store_history_subject(&ItemSubject::PullRequest(gl_pr), &gl_disc)
                .unwrap();
        });
        let archive = &ctx.knowledge;
        let cache = Cache::open_read_only(&archive.db).unwrap();
        assert!(archive.write_item(&cache, &gl_item.id).unwrap());
        let item_place = place(&archive.root, &gl_item).unwrap();
        assert!(item_place.path().join("threads/r303.md").is_file());

        let hist_ids = cache.load_history_ids().unwrap();
        assert_eq!(hist_ids.len(), 1);
        assert!(archive.write_history(&cache, &hist_ids[0]).unwrap());
        let hist_place = history_place(
            &gl_item.repo,
            Arc::from(repo_place(&archive.root, &gl_item.repo)),
            ItemKind::PullRequest,
            11,
        );
        assert!(hist_place.path().join("threads/r303.md").is_file());
    }
}
