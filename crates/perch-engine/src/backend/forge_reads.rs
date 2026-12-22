//! Conditional reads share a validator only with the representation and account that produced it.
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, Weak};

use perch_core::{Discussion, ItemKind, PullRequest, RepoKey, SubjectKey};
use perch_forge::{Conditional, CredentialVersion, Forge, ForgeError};

use super::Ctx;

#[derive(Default)]
pub(super) struct Reads {
    branches: Mutex<VecDeque<BranchValidator>>,
    pulls: Responses<PullRequest>,
    discussions: Responses<Discussion>,
    // Concurrent issue reads share a ticket until a mutation forgets their subject.
    issues: Mutex<HashMap<SubjectKey, Weak<()>>>,
}

struct BranchValidator {
    key: (RepoKey, RepoKey, String),
    owner: Weak<dyn Forge>,
    version: CredentialVersion,
    tag: String,
}
type Responses<T> = Mutex<Entries<T>>;

/// Maximum approximate payload bytes kept per conditional response cache.
const RESPONSE_BUDGET_BYTES: usize = 16 * 1024 * 1024;

trait ApproxBytes {
    fn approx_bytes(&self) -> usize;
}

impl ApproxBytes for PullRequest {
    fn approx_bytes(&self) -> usize {
        std::mem::size_of::<PullRequest>()
            + self.title.len()
            + self.html_url.len()
            + self.head_ref.len()
            + self.base_ref.len()
    }
}

impl ApproxBytes for Discussion {
    fn approx_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Discussion>() + self.body.len();
        for c in &self.comments {
            bytes += std::mem::size_of_val(c) + c.body.len();
        }
        for c in &self.review_comments {
            bytes += std::mem::size_of_val(c) + c.body.len() + c.diff_hunk.len();
        }
        for r in &self.reviews {
            bytes += std::mem::size_of_val(r) + r.body.len();
        }
        bytes
    }
}

struct Entries<T> {
    responses: VecDeque<Response<T>>,
    bytes: usize,
    // Concurrent readers share a ticket until a mutation forgets their subject.
    active: HashMap<SubjectKey, Weak<()>>,
}

impl<T> Default for Entries<T> {
    fn default() -> Self {
        Self {
            responses: VecDeque::new(),
            bytes: 0,
            active: HashMap::new(),
        }
    }
}

impl<T> Entries<T> {
    fn ticket(&mut self, key: &SubjectKey) -> Arc<()> {
        self.active.retain(|_, ticket| ticket.strong_count() != 0);
        if let Some(ticket) = self.active.get(key).and_then(Weak::upgrade) {
            return ticket;
        }
        let ticket = Arc::new(());
        self.active.insert(key.clone(), Arc::downgrade(&ticket));
        ticket
    }

    fn remove_subject(&mut self, key: &SubjectKey) {
        self.responses.retain(|r| {
            if &r.subject == key {
                self.bytes = self.bytes.saturating_sub(r.bytes);
                false
            } else {
                true
            }
        });
    }

    fn forget(&mut self, key: &SubjectKey) {
        self.remove_subject(key);
        self.active.remove(key);
    }
}

impl Reads {
    pub(super) fn branch_tag(
        &self,
        key: &(RepoKey, RepoKey, String),
        forge: &Arc<dyn Forge>,
    ) -> Option<String> {
        let version = forge.credential_version()?;
        self.branches
            .lock()
            .ok()?
            .iter()
            .find(|b| {
                &b.key == key && b.owner.ptr_eq(&Arc::downgrade(forge)) && b.version == version
            })
            .map(|b| b.tag.clone())
    }
    // Only an empty response can be reused without retaining its body. A
    // confirmed PR may need attaching again after a local item is removed.
    pub(super) fn remember_missing_branch(
        &self,
        key: &(RepoKey, RepoKey, String),
        forge: &Arc<dyn Forge>,
        version: CredentialVersion,
        tag: String,
    ) {
        if let Ok(mut entries) = self.branches.lock() {
            entries.retain(|b| &b.key != key && b.owner.strong_count() > 0);
            entries.push_front(BranchValidator {
                key: key.clone(),
                owner: Arc::downgrade(forge),
                version,
                tag,
            });
            entries.truncate(512);
        }
    }

    pub(super) fn forget(&self, key: &SubjectKey) {
        self.pulls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .forget(key);
        self.discussions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .forget(key);
        self.issues
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(key);
    }
}

struct Response<T> {
    subject: SubjectKey,
    credentials: Option<CredentialVersion>,
    validator: String,
    value: Arc<T>,
    bytes: usize,
}

pub(super) struct Reader<'a> {
    ctx: &'a Ctx,
    pub forge: Arc<dyn Forge>,
    pub key: SubjectKey,
    reads: Arc<Reads>,
}

impl<'a> Reader<'a> {
    pub fn new(ctx: &'a Ctx, repo: &RepoKey, kind: ItemKind, number: u64) -> Option<Self> {
        let state = ctx.forges.read().unwrap_or_else(|p| p.into_inner());
        Some(Self {
            ctx,
            forge: state.registry.for_repo(repo)?,
            key: SubjectKey::new(repo.clone(), kind, number),
            reads: state.reads.clone(),
        })
    }

    pub async fn pull(&self) -> Result<PullRequest, ForgeError> {
        self.read(&self.reads.pulls, |tag| async move {
            let answer = self
                .forge
                .fetch_change_request_conditional(&self.key, tag.as_deref())
                .await?;
            if matches!(&answer, Conditional::Changed { value, .. }
                if value.repo != self.key.repo || value.number != self.key.number)
            {
                return Err(ForgeError::Decode(
                    "forge returned a different change request".into(),
                ));
            }
            Ok(answer)
        })
        .await
    }

    pub async fn discussion(&self) -> Result<Discussion, ForgeError> {
        self.read(&self.reads.discussions, |tag| async move {
            self.forge
                .fetch_discussion_conditional(&self.key, tag.as_deref())
                .await
        })
        .await
    }

    pub(super) fn current(&self) -> bool {
        self.ctx
            .forges
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .registry
            .for_repo(&self.key.repo)
            .is_some_and(|f| Arc::ptr_eq(&f, &self.forge))
    }

    /// Resolve lazy token and proxy headers before binding a multi-step operation.
    pub(super) async fn resolve_credentials(
        &self,
    ) -> Result<Option<perch_forge::CredentialVersion>, String> {
        self.forge
            .git_http_credentials()
            .await
            .map_err(|error| error.to_string())?;
        if !self.current() {
            return Err("The repository's forge account changed".into());
        }
        Ok(self.forge.credential_version())
    }

    /// Repeat a composite read once if credentials rotated between requests.
    pub async fn stable<T, F: Future<Output = Result<T, ForgeError>>>(
        &self,
        fetch: impl Fn() -> F,
    ) -> Result<T, ForgeError> {
        for _ in 0..2 {
            if !self.current() {
                break;
            }
            let version = self.forge.credential_version();
            let answer = fetch().await;
            if self.current() && self.forge.credential_version() == version {
                return answer;
            }
        }
        Err(ForgeError::Conflict(
            "repository connection changed during the read".into(),
        ))
    }

    /// Run a composite issue read fenced against concurrent mutations on this
    /// subject: if `forget_subject_reads` runs while the fetch is in flight,
    /// the stale answer is rejected rather than overwriting the mutation.
    pub async fn fenced<T, F: Future<Output = Result<T, ForgeError>>>(
        &self,
        fetch: impl Fn() -> F,
    ) -> Result<T, ForgeError> {
        let ticket = {
            let mut active = self.reads.issues.lock().unwrap_or_else(|p| p.into_inner());
            active.retain(|_, ticket| ticket.strong_count() != 0);
            if let Some(ticket) = active.get(&self.key).and_then(Weak::upgrade) {
                ticket
            } else {
                let ticket = Arc::new(());
                active.insert(self.key.clone(), Arc::downgrade(&ticket));
                ticket
            }
        };
        let answer = self.stable(fetch).await?;
        let current = self
            .reads
            .issues
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&self.key)
            .is_some_and(|w| w.ptr_eq(&Arc::downgrade(&ticket)));
        if !current {
            return Err(ForgeError::Conflict(
                "subject changed during the read".into(),
            ));
        }
        Ok(answer)
    }

    async fn read<
        T: Clone + ApproxBytes,
        F: Future<Output = Result<Conditional<T>, ForgeError>>,
    >(
        &self,
        cache: &Responses<T>,
        fetch: impl Fn(Option<String>) -> F,
    ) -> Result<T, ForgeError> {
        let mut version = self.forge.credential_version();
        let (ticket, mut cached) = {
            let mut entries = cache.lock().unwrap_or_else(|p| p.into_inner());
            let ticket = entries.ticket(&self.key);
            let cached = entries
                .responses
                .iter()
                .find(|r| r.subject == self.key && r.credentials == version)
                .map(|r| (r.validator.clone(), r.value.clone()));
            (ticket, cached)
        };
        let mut answer = fetch(cached.as_ref().map(|(tag, _)| tag.clone())).await;
        if self.forge.credential_version() != version && self.current() {
            // A credential refresh can happen between pages or while another
            // request is in flight. Read the whole representation on one account.
            cached = None;
            version = self.forge.credential_version();
            answer = fetch(None).await;
        }
        if !self.current() || self.forge.credential_version() != version {
            return Err(ForgeError::Conflict(
                "repository connection changed during the read".into(),
            ));
        }
        let mut entries = cache.lock().unwrap_or_else(|p| p.into_inner());
        if !entries
            .active
            .get(&self.key)
            .is_some_and(|w| w.ptr_eq(&Arc::downgrade(&ticket)))
        {
            return Err(ForgeError::Conflict(
                "subject changed during the read".into(),
            ));
        }
        match answer? {
            Conditional::Unchanged => cached.map(|(_, v)| (*v).clone()).ok_or_else(|| {
                ForgeError::Decode("forge returned unchanged without a cached response".into())
            }),
            Conditional::Changed { value, validator } => {
                entries.remove_subject(&self.key);
                // Snapshot-hash validators (`sha256:`) are computed only after
                // fetching the full payload anyway, so caching the full struct
                // saves zero network requests while retaining megabytes of RAM.
                if let Some(validator) = validator.filter(|v| !v.starts_with("sha256:")) {
                    let size = value.approx_bytes();
                    if size <= RESPONSE_BUDGET_BYTES {
                        while entries.responses.len() >= 32
                            || entries.bytes + size > RESPONSE_BUDGET_BYTES
                        {
                            let Some(evicted) = entries.responses.pop_front() else {
                                break;
                            };
                            entries.bytes = entries.bytes.saturating_sub(evicted.bytes);
                        }
                        entries.bytes += size;
                        entries.responses.push_back(Response {
                            subject: self.key.clone(),
                            credentials: version,
                            validator,
                            value: Arc::new(value.clone()),
                            bytes: size,
                        });
                    }
                }
                Ok(value)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::tests::{ctx, nowhere, open_in_slot, store_pull};
    use crate::backend::{begin_pull_request_status, fetch_checks, Event};

    fn changed(body: &str) -> Conditional<Discussion> {
        Conditional::Changed {
            value: Discussion {
                body: body.into(),
                ..Discussion::default()
            },
            validator: Some(format!("tag-{body}")),
        }
    }

    #[tokio::test]
    async fn conditional_bodies_are_scoped_evicted_and_fenced_across_writes() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _) = ctx(dir.path(), &nowhere(), &[]);
        let repo: RepoKey = "a/b".parse().unwrap();
        let reader = Reader::new(&ctx, &repo, ItemKind::PullRequest, 1).unwrap();
        let cache = &reader.reads.discussions;
        let seed = || {
            reader.read(cache, |tag| async move {
                assert!(tag.is_none());
                Ok(changed("original"))
            })
        };
        seed().await.unwrap();
        let hit = reader
            .read(cache, |tag| async move {
                assert_eq!(tag.as_deref(), Some("tag-original"));
                Ok(Conditional::Unchanged)
            })
            .await
            .unwrap();
        assert_eq!(hit.body, "original");

        // A 304 or 200 already in flight before the mutation cannot bring its data back.
        for answer in [Conditional::Unchanged, changed("stale")] {
            let result = reader
                .read(cache, |tag| {
                    assert_eq!(tag.as_deref(), Some("tag-original"));
                    ctx.forget_subject_reads(&reader.key);
                    std::future::ready(Ok(answer.clone()))
                })
                .await;
            assert!(matches!(result, Err(ForgeError::Conflict(_))));
            seed().await.unwrap();
        }

        for number in 2..=33 {
            let other = Reader::new(&ctx, &repo, ItemKind::PullRequest, number).unwrap();
            other
                .read(cache, |tag| async move {
                    assert!(tag.is_none());
                    Ok(changed("other"))
                })
                .await
                .unwrap();
        }
        seed().await.unwrap();
        let result = reader
            .read(cache, |_| {
                ctx.set_test_public_auth(crate::backend::TestPublicAuth::None);
                std::future::ready(Ok(Conditional::Unchanged))
            })
            .await;
        assert!(matches!(result, Err(ForgeError::Conflict(_))));
    }

    #[tokio::test]
    async fn rotation_discards_the_old_validator_and_restarts_the_entire_read() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("token");
        std::fs::write(&token, "first").unwrap();
        let rotate = Arc::new(AtomicBool::new(false));
        let revoked = Arc::clone(&rotate);
        let (api, _) = crate::backend::tests::serve_by_request(move |_, headers| {
            let first = headers
                .iter()
                .any(|h| h.eq_ignore_ascii_case("authorization: Bearer first"));
            if first && revoked.load(Ordering::SeqCst) {
                return ("401 Unauthorized", "{}".into());
            }
            (
                "200 OK",
                serde_json::json!({ "login": if first { "first" } else { "second" } }).to_string(),
            )
        });
        let (ctx, _) = ctx(dir.path(), &api, &[]);
        ctx.replace_config(perch_core::Config::parse(&format!(
            "[forge.providers.work]\nkind='github'\nhost='github.com'\napi_url={api:?}\n[forge.providers.work.auth]\ntoken_command=['cat', {token:?}]"
        )).unwrap());
        let reader = Reader::new(&ctx, &"a/b".parse().unwrap(), ItemKind::PullRequest, 1).unwrap();
        assert_eq!(reader.forge.viewer().await.unwrap().login, "first");
        let cache = &reader.reads.discussions;
        reader
            .read(cache, |_| async { Ok(changed("first")) })
            .await
            .unwrap();
        std::fs::write(token, "second").unwrap();
        rotate.store(true, Ordering::SeqCst);
        let requests = AtomicUsize::new(0);
        let read = |tag: Option<String>| {
            let request = requests.fetch_add(1, Ordering::SeqCst);
            let forge = &reader.forge;
            async move {
                if request == 0 {
                    assert_eq!(tag.as_deref(), Some("tag-first"));
                    assert_eq!(forge.viewer().await?.login, "second");
                    return Ok(Conditional::Unchanged);
                }
                assert!(tag.is_none());
                Ok(changed("second"))
            }
        };
        assert_eq!(reader.read(cache, read).await.unwrap().body, "second");
        assert_eq!(requests.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn fenced_issue_read_rejects_stale_answer_after_a_concurrent_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _) = ctx(dir.path(), &nowhere(), &[]);
        let repo: RepoKey = "a/b".parse().unwrap();
        let reader = Reader::new(&ctx, &repo, ItemKind::Issue, 7).unwrap();
        assert_eq!(
            reader.fenced(|| std::future::ready(Ok(42))).await.unwrap(),
            42
        );
        let result = reader
            .fenced(|| {
                ctx.forget_subject_reads(&reader.key);
                std::future::ready(Ok(7))
            })
            .await;
        assert!(matches!(result, Err(ForgeError::Conflict(_))));
    }

    #[tokio::test]
    async fn disconnected_check_read_settles_the_current_loading_event() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, events) = ctx(dir.path(), &nowhere(), &[]);
        let item = store_pull(&ctx, 12);
        open_in_slot(&ctx, &item);
        let pull = item.pull_request().unwrap();
        let generation = begin_pull_request_status(&ctx, &item.id, pull);
        ctx.set_test_public_auth(crate::backend::TestPublicAuth::None);
        assert!(!fetch_checks(&ctx, &item.id, pull, generation).await);
        let events: Vec<_> = events.try_iter().collect();
        assert!(events.iter().any(|e| matches!(e, Event::PullRequestOverviewLoading { status_generation, .. } if *status_generation == generation)));
        assert!(events.iter().any(|e| matches!(e, Event::PullRequestOverviewFailed { status_generation, .. } if *status_generation == generation)));
    }
}
