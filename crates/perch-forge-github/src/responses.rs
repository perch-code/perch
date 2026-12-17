//! The bodies of recent REST reads, kept with their `ETag`s so the next
//! read of the same path can ask conditionally and take a 304 in place of
//! the body. A 304 does not count against GitHub's rate limit.
//!
//! Held in memory only, and bounded by the bytes of the bodies kept: when
//! the bound is passed, the paths read least recently go first.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use flate2::{read::DeflateDecoder, write::DeflateEncoder, Compression};

/// How many bytes of stored bodies are kept. Bodies >= 2 KiB are fast-deflate
/// compressed, so 8 MiB compressed holds ~40–60 MiB of logical JSON responses
/// in a fraction of the RAM.
pub(crate) const BUDGET_BYTES: usize = 8 * 1024 * 1024;

/// Minimum body size before fast-deflate compression is attempted.
const COMPRESS_MIN_BYTES: usize = 2048;

/// How many forgotten paths are remembered for the reads still out when
/// they were forgotten. Past it the oldest goes, and every read asked
/// before that forget is taken as asked before a forget of its own path.
const FORGOTTEN_KEPT: usize = 256;

/// A kept body and the tag GitHub sent with it.
#[derive(Clone)]
pub(crate) struct Known {
    pub credentials: Option<perch_http::CredentialVersion>,
    pub etag: String,
    pub body: Arc<str>,
    /// The `Link` header that came with the body, which says where a
    /// list's pages end.
    pub link: Option<String>,
}

enum StoredBody {
    Plain(Arc<str>),
    Deflated {
        bytes: Vec<u8>,
        uncompressed_len: usize,
    },
}

impl StoredBody {
    fn from_arc(body: Arc<str>) -> Self {
        if body.len() >= COMPRESS_MIN_BYTES {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
            if enc.write_all(body.as_bytes()).is_ok() {
                if let Ok(compressed) = enc.finish() {
                    if compressed.len() < body.len() {
                        return Self::Deflated {
                            bytes: compressed,
                            uncompressed_len: body.len(),
                        };
                    }
                }
            }
        }
        Self::Plain(body)
    }

    fn stored_len(&self) -> usize {
        match self {
            Self::Plain(s) => s.len(),
            Self::Deflated { bytes, .. } => bytes.len(),
        }
    }

    fn to_string(&self) -> Option<String> {
        match self {
            Self::Plain(s) => Some(s.to_string()),
            Self::Deflated {
                bytes,
                uncompressed_len,
            } => {
                let mut out = String::with_capacity(*uncompressed_len);
                DeflateDecoder::new(bytes.as_slice())
                    .read_to_string(&mut out)
                    .ok()?;
                Some(out)
            }
        }
    }

    fn to_arc(&self) -> Option<Arc<str>> {
        match self {
            Self::Plain(s) => Some(s.clone()),
            Self::Deflated { .. } => self.to_string().map(Arc::from),
        }
    }
}

/// Metadata + lazily-decompressed body handle returned by [`Responses::get_lazy`],
/// avoiding decompression on 200 OK responses or metadata-only checks.
#[derive(Clone)]
pub(crate) struct LazyKnown {
    pub credentials: Option<perch_http::CredentialVersion>,
    pub etag: String,
    body: Arc<StoredBody>,
    pub link: Option<String>,
}

impl LazyKnown {
    pub(crate) fn body_string(&self) -> Option<String> {
        self.body.to_string()
    }
}

struct StoredKnown {
    credentials: Option<perch_http::CredentialVersion>,
    etag: String,
    body: Arc<StoredBody>,
    link: Option<String>,
}

impl StoredKnown {
    fn from_known(known: Known) -> Self {
        Self {
            credentials: known.credentials,
            etag: known.etag,
            body: Arc::new(StoredBody::from_arc(known.body)),
            link: known.link,
        }
    }

    fn to_lazy(&self) -> LazyKnown {
        LazyKnown {
            credentials: self.credentials,
            etag: self.etag.clone(),
            body: Arc::clone(&self.body),
            link: self.link.clone(),
        }
    }

    fn to_known(&self) -> Option<Known> {
        Some(Known {
            credentials: self.credentials,
            etag: self.etag.clone(),
            body: self.body.to_arc()?,
            link: self.link.clone(),
        })
    }
}

struct Entry {
    known: StoredKnown,
    used: u64,
    /// When GitHub last said this body was current: it was read, or a
    /// conditional read of it came back 304.
    checked: Instant,
}

pub(crate) struct Responses {
    entries: HashMap<String, Entry>,
    bytes: usize,
    budget: usize,
    clock: u64,
    /// How many times a path was forgotten, which a read notes as it is
    /// asked.
    forgets: u64,
    /// Each path forgotten, lowercased, by the count of forgets when it
    /// last was.
    forgotten: HashMap<String, u64>,
    /// Reads asked before this many forgets are taken as asked before a
    /// forget of their own path: the forgets let go from `forgotten`.
    forgotten_floor: u64,
}

impl Responses {
    pub fn new(budget: usize) -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
            budget,
            clock: 0,
            forgets: 0,
            forgotten: HashMap::new(),
            forgotten_floor: 0,
        }
    }

    /// What was last read at `path`, marked as just used.
    pub fn get(&mut self, path: &str) -> Option<Known> {
        self.clock += 1;
        let entry = self.entries.get_mut(path)?;
        entry.used = self.clock;
        entry.known.to_known()
    }

    /// What was last read at `path`, marked as just used, without decompressing
    /// its body until the caller actually needs it (e.g. on a 304 response).
    pub fn get_lazy(&mut self, path: &str) -> Option<LazyKnown> {
        self.clock += 1;
        let entry = self.entries.get_mut(path)?;
        entry.used = self.clock;
        Some(entry.known.to_lazy())
    }

    /// What was last read at `path`, if GitHub said it was current no
    /// longer than `within` ago.
    pub fn fresh(&mut self, path: &str, within: Duration) -> Option<Known> {
        let checked = self.entries.get(path)?.checked;
        (checked.elapsed() <= within)
            .then(|| self.get(path))
            .flatten()
    }

    /// GitHub said what is kept at `path` is still current.
    #[cfg(test)]
    pub fn confirm(&mut self, path: &str) {
        if let Some(entry) = self.entries.get_mut(path) {
            entry.checked = Instant::now();
        }
    }

    /// Confirm `path` without decompressing its stored body when its
    /// credentials and tag still match the 304 response.
    pub fn confirm_if(
        &mut self,
        path: &str,
        credentials: Option<perch_http::CredentialVersion>,
        etag: Option<&str>,
    ) {
        self.clock += 1;
        if let Some(entry) = self.entries.get_mut(path) {
            if entry.known.credentials == credentials && Some(entry.known.etag.as_str()) == etag {
                entry.used = self.clock;
                entry.checked = Instant::now();
            }
        }
    }

    /// Keep `known` as what `path` answers while its tag holds. A body
    /// larger than the whole budget is not kept, and drops what was kept
    /// before.
    pub fn put(&mut self, path: &str, known: Known) {
        self.remove(path);
        let stored = StoredKnown::from_known(known);
        let size = cost(path, &stored);
        if size > self.budget {
            return;
        }
        self.clock += 1;
        self.bytes += size;
        self.entries.insert(
            path.to_string(),
            Entry {
                known: stored,
                used: self.clock,
                checked: Instant::now(),
            },
        );
        while self.bytes > self.budget {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.used)
                .map(|(p, _)| p.clone())
            else {
                break;
            };
            self.remove(&oldest);
        }
    }

    pub fn remove(&mut self, path: &str) {
        if let Some(entry) = self.entries.remove(path) {
            self.bytes -= cost(path, &entry.known);
        }
    }

    /// Forget what was read at `path` however its letters were cased:
    /// GitHub takes a repository's name in any case, so the same read can
    /// be kept under more than one spelling. A read of it already asked
    /// may answer from before the change that forgot it, so its answer is
    /// not kept either: see [`Self::forgotten_since`].
    pub fn remove_any_case(&mut self, path: &str) {
        let spellings: Vec<String> = self
            .entries
            .keys()
            .filter(|kept| kept.eq_ignore_ascii_case(path))
            .cloned()
            .collect();
        for spelling in spellings {
            self.remove(&spelling);
        }
        self.forgets += 1;
        self.forgotten
            .insert(path.to_ascii_lowercase(), self.forgets);
        if self.forgotten.len() > FORGOTTEN_KEPT {
            let oldest = self
                .forgotten
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(kept, at)| (kept.clone(), *at));
            if let Some((kept, at)) = oldest {
                self.forgotten.remove(&kept);
                self.forgotten_floor = self.forgotten_floor.max(at);
            }
        }
    }

    /// How many times a path has been forgotten: what a read notes as it
    /// is asked, to tell [`Self::forgotten_since`] when that was.
    pub fn forgets(&self) -> u64 {
        self.forgets
    }

    /// Whether `path`, in any casing, was forgotten since `forgets` were
    /// counted. An answer to a read asked then may be from before the
    /// change that forgot it: the reader may have it, but it is not kept,
    /// nor taken as current.
    pub fn forgotten_since(&self, path: &str, forgets: u64) -> bool {
        forgets < self.forgotten_floor
            || self
                .forgotten
                .get(&path.to_ascii_lowercase())
                .is_some_and(|at| *at > forgets)
    }
}

fn cost(path: &str, known: &StoredKnown) -> usize {
    path.len() + known.body.stored_len() + known.link.as_ref().map_or(0, String::len)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A body of `n` bytes kept under `etag`, with no `Link`.
    fn known(etag: &str, n: usize) -> Known {
        Known {
            credentials: None,
            etag: etag.into(),
            body: "x".repeat(n).into(),
            link: None,
        }
    }

    #[test]
    fn a_kept_body_comes_back_with_its_tag() {
        let mut r = Responses::new(1000);
        r.put("/a", known("\"1\"", 10));
        let known = r.get("/a").unwrap();
        assert_eq!(known.etag, "\"1\"");
        assert_eq!(known.body.len(), 10);
        assert!(r.get("/b").is_none());
    }

    #[test]
    fn a_new_body_replaces_the_old_one() {
        let mut r = Responses::new(1000);
        r.put("/a", known("\"1\"", 10));
        r.put("/a", known("\"2\"", 20));
        assert_eq!(r.get("/a").unwrap().etag, "\"2\"");
        assert_eq!(r.bytes, 22);
    }

    #[test]
    fn the_least_recently_read_path_goes_first() {
        let mut r = Responses::new(100);
        r.put("/a", known("a", 38));
        r.put("/b", known("b", 38));
        r.get("/a");
        r.put("/c", known("c", 38));
        assert!(r.get("/a").is_some());
        assert!(r.get("/b").is_none());
        assert!(r.get("/c").is_some());
        assert_eq!(r.bytes, 80);
    }

    #[test]
    fn a_body_is_fresh_only_for_a_while_after_github_said_it_was_current() {
        let mut r = Responses::new(1000);
        r.put("/a", known("a", 10));
        assert!(r.fresh("/a", Duration::from_secs(60)).is_some());
        assert!(r.fresh("/b", Duration::from_secs(60)).is_none());
        std::thread::sleep(Duration::from_millis(20));
        assert!(r.fresh("/a", Duration::from_millis(10)).is_none());
        r.confirm("/a");
        assert!(r.fresh("/a", Duration::from_millis(10)).is_some());
    }

    #[test]
    fn a_body_over_the_budget_is_not_kept() {
        let mut r = Responses::new(100);
        r.put("/a", known("a", 10));
        r.put("/a", known("a", 200));
        assert!(r.get("/a").is_none());
        assert_eq!(r.bytes, 0);
    }

    #[test]
    fn a_read_is_forgotten_under_every_casing_of_its_path() {
        let mut r = Responses::new(1000);
        r.put("/repos/A/B/pulls/7", known("a", 10));
        r.put("/repos/a/b/pulls/7", known("b", 10));
        r.put("/repos/a/b/pulls/7/comments", known("c", 10));
        r.remove_any_case("/repos/a/B/pulls/7");
        assert!(r.get("/repos/A/B/pulls/7").is_none());
        assert!(r.get("/repos/a/b/pulls/7").is_none());
        assert!(r.get("/repos/a/b/pulls/7/comments").is_some());
        assert_eq!(r.bytes, 37);
    }

    #[test]
    fn a_read_asked_before_its_path_was_forgotten_is_told_so() {
        let mut r = Responses::new(1000);
        let before = r.forgets();
        r.remove_any_case("/repos/A/B/pulls/7");
        let after = r.forgets();
        assert!(r.forgotten_since("/repos/a/b/pulls/7", before));
        assert!(!r.forgotten_since("/repos/a/b/pulls/7", after));
        assert!(!r.forgotten_since("/repos/a/b/pulls/7/comments", before));
        r.remove_any_case("/repos/a/b/pulls/7");
        assert!(r.forgotten_since("/repos/a/b/pulls/7", after));
    }

    #[test]
    fn a_forget_let_go_still_tells_every_read_asked_before_it() {
        let mut r = Responses::new(1000);
        let before = r.forgets();
        r.remove_any_case("/repos/a/b/pulls/0");
        let after = r.forgets();
        for n in 1..=FORGOTTEN_KEPT {
            r.remove_any_case(&format!("/repos/a/b/pulls/{n}"));
        }
        assert_eq!(r.forgotten.len(), FORGOTTEN_KEPT);
        assert!(r.forgotten_since("/repos/a/b/pulls/0", before));
        assert!(r.forgotten_since("/repos/a/b/issues/1", before));
        assert!(!r.forgotten_since("/repos/a/b/issues/1", after));
    }

    #[test]
    fn a_kept_link_counts_against_the_budget() {
        let mut r = Responses::new(1000);
        r.put(
            "/a",
            Known {
                link: Some("x".repeat(30)),
                ..known("a", 10)
            },
        );
        assert_eq!(r.bytes, 42);
        assert_eq!(r.get("/a").unwrap().link.unwrap().len(), 30);
        r.remove("/a");
        assert_eq!(r.bytes, 0);
    }
}
