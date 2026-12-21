//! The desktop client's speech models. Only `prepare` (after confirmation)
//! can contact Hugging Face. Looking up a model on each dictation takes
//! just a stat and a small stamp, even when the model came from T3.

use std::cell::Cell;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use reqwest::{header, Client, StatusCode};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy)]
struct Model {
    repo: &'static str,
    revision: &'static str,
    name: &'static str,
    size: u64,
    digest: &'static str,
}

const ASR: Model = Model {
    repo: "handy-computer/parakeet-unified-en-0.6b-gguf",
    revision: "7e948f21b7bdbac698d3318db9d350f1096f3b6c",
    name: "parakeet-unified-en-0.6b-Q8_0.gguf",
    size: 731_357_568,
    digest: "4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795",
};
const VAD: Model = Model {
    repo: "handy-computer/silero-vad-v6.2-gguf",
    revision: "97bbd75179f535e4708bccdf61e9278b8b60dfc7",
    name: "silero-vad-v6.2-F32.gguf",
    size: 1_241_056,
    digest: "0d871a800c420fdd5d1b17a3aea4296d1c39608f0ff4a9295eb76457eb1c88e6",
};

#[derive(Debug, Clone, Copy)]
pub struct Progress {
    pub downloaded: u64,
    pub total: u64,
    pub verifying: bool,
}

#[derive(Clone)]
pub struct Models {
    dir: PathBuf,
}

struct ModelLock(File);

impl Drop for ModelLock {
    fn drop(&mut self) {
        // A concurrent fork can keep a copy of the descriptor until exec.
        // Release the lock now so a subsequent operation needn't wait for
        // the last copy of the descriptor to close.
        let _ = self.0.unlock();
    }
}

impl Models {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn asr_path(&self) -> PathBuf {
        self.dir.join(ASR.name)
    }

    pub fn vad_path(&self) -> PathBuf {
        self.dir.join(VAD.name)
    }

    pub fn installed(&self) -> bool {
        ASR.installed(&self.dir)
    }

    pub fn vad_installed(&self) -> bool {
        VAD.installed(&self.dir)
    }

    pub fn silence_detector(&self, filter: bool) -> Option<PathBuf> {
        (filter && self.vad_installed()).then(|| self.vad_path())
    }

    /// A cancelled or unverified download also takes up space. Let the
    /// user remove it without having to finish installing the model.
    pub fn has_files(&self) -> bool {
        [ASR, VAD].iter().any(|model| {
            ["", ".part"].iter().any(|suffix| {
                self.dir
                    .join(format!("{}{suffix}", model.name))
                    .symlink_metadata()
                    .is_ok()
            })
        })
    }

    // Serialize installs and removals, even between two desktop processes.
    fn lock(&self) -> Result<ModelLock> {
        // Exclusive locks on NFS need a writable regular file. Keep its
        // inode across deletions so all installers lock the same file.
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join(".lock"))
            .context("Could not open the speech model lock")?;
        match file.try_lock() {
            Ok(()) => Ok(ModelLock(file)),
            Err(fs::TryLockError::WouldBlock) => bail!("The speech models are in use"),
            Err(fs::TryLockError::Error(e)) => Err(e).context("Could not lock the speech models"),
        }
    }

    /// Keep interrupted transfers that can be resumed. Drop orphaned
    /// transfers from older model versions and unpublished links.
    pub fn cleanup(&self) -> Result<()> {
        if self.dir.exists() {
            let _lock = self.lock()?;
            for entry in fs::read_dir(&self.dir)? {
                let entry = entry?;
                let name = entry.file_name();
                if name
                    .to_str()
                    .and_then(|n| n.strip_suffix(".part"))
                    .is_some_and(|n| n.ends_with(".gguf") && n != ASR.name && n != VAD.name)
                {
                    remove(&entry.path())?;
                }
            }
            for model in [ASR, VAD] {
                model.resume_offset(&self.dir)?;
                remove(&self.dir.join(format!("{}.link", model.name)))?;
            }
        }
        Ok(())
    }

    /// Only unlink Perch's own names, even for files shared with T3.
    pub fn delete(&self) -> Result<()> {
        if self.dir.exists() {
            let _lock = self.lock()?;
            for model in [ASR, VAD] {
                for suffix in ["", ".verified", ".part", ".link"] {
                    remove(&self.dir.join(format!("{}{suffix}", model.name)))?;
                }
            }
        }
        Ok(())
    }

    /// Run on a background thread. A failed silence detector leaves the
    /// recognizer usable and returns a warning for the UI.
    pub fn prepare(
        &self,
        cancel: &AtomicBool,
        report: impl Fn(Progress) + Sync + Send,
    ) -> Result<Option<String>> {
        let reuse = std::env::home_dir().map(|p| p.join(".t3/userdata/speech/models"));
        self.install(
            [ASR, VAD],
            "https://huggingface.co",
            reuse.as_deref(),
            cancel,
            report,
        )
    }

    fn install(
        &self,
        [asr, vad]: [Model; 2],
        host: &str,
        reuse: Option<&Path>,
        cancel: &AtomicBool,
        report: impl Fn(Progress),
    ) -> Result<Option<String>> {
        fs::create_dir_all(&self.dir)?;
        let _lock = self.lock()?;
        check_cancel(cancel)?;
        let total = asr.size + vad.size;
        let counts = Cell::new([0, 0]);
        let last = Cell::new(None);
        let update = |index: usize, bytes: u64, verifying| {
            let mut done = counts.get();
            done[index] = bytes;
            counts.set(done);
            let downloaded = done.iter().sum::<u64>();
            // At most one UI event per percentage point. Verifying the
            // small detector shouldn't hide a still-downloading recognizer.
            let verifying = verifying && done[0] == asr.size;
            let status = Some((downloaded * 100 / total, verifying));
            if last.replace(status) == status {
                return;
            }
            report(Progress {
                downloaded,
                total,
                verifying,
            });
        };

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                let builder = Client::builder()
                    .https_only(true)
                    .user_agent(concat!("perch/", env!("CARGO_PKG_VERSION")))
                    .connect_timeout(Duration::from_secs(20))
                    .read_timeout(Duration::from_secs(60));
                #[cfg(test)]
                let builder = builder
                    .https_only(!host.starts_with("http://127.0.0.1:"))
                    .no_proxy();
                let client = builder.build()?;
                let fetch = async |model: Model, index| {
                    let url = format!(
                        "{host}/{}/resolve/{}/{}",
                        model.repo, model.revision, model.name
                    );
                    model
                        .install(&self.dir, reuse, &client, &url, cancel, |n, verifying| {
                            update(index, n, verifying)
                        })
                        .await
                };
                let both = async {
                    let ((), warning) = tokio::try_join!(fetch(asr, 0), async {
                        Ok(fetch(vad, 1)
                            .await
                            .err()
                            .map(|e| format!("Silence filtering unavailable. {e}")))
                    })?;
                    check_cancel(cancel)?;
                    Ok(warning)
                };
                // Also cancel a stalled connection without waiting for
                // another chunk, response headers, or a network timeout.
                tokio::select! {
                    result = both => result,
                    _ = async {
                        while !cancel.load(Ordering::Relaxed) {
                            tokio::time::sleep(Duration::from_millis(75)).await;
                        }
                    } => bail!("Speech model download cancelled"),
                }
            })
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    ensure!(
        !cancel.load(Ordering::Relaxed),
        "Speech model download cancelled"
    );
    Ok(())
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

impl Model {
    fn stamp(self, path: &Path) -> Option<String> {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() != self.size {
            return None;
        }
        let modified = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some(format!(
            "{}:{}:{}",
            self.digest,
            self.size,
            modified.as_nanos()
        ))
    }

    fn installed(self, dir: &Path) -> bool {
        self.stamp(&dir.join(self.name)).is_some_and(|stamp| {
            fs::read_to_string(dir.join(format!("{}.verified", self.name)))
                .is_ok_and(|text| text == stamp)
        })
    }

    /// Return the stamp of the file we hashed. Do not mark it verified if
    /// it was replaced or modified during the check.
    fn verify(self, path: &Path, cancel: &AtomicBool) -> Result<Option<String>> {
        let Some(before) = self.stamp(path) else {
            return Ok(None);
        };
        let mut file = File::open(path)?;
        let mut hash = Sha256::new();
        let mut buf = vec![0; 128 * 1024];
        loop {
            check_cancel(cancel)?;
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
        let valid = format!("{:x}", hash.finalize()) == self.digest
            && self.stamp(path).as_ref() == Some(&before);
        Ok(valid.then_some(before))
    }

    // A transfer must be a private, regular file, never a link to another
    // app's model or the final destination.
    fn resume_offset(self, dir: &Path) -> io::Result<u64> {
        let part = dir.join(format!("{}.part", self.name));
        match part.symlink_metadata() {
            Ok(m)
                if m.is_file()
                    && m.nlink() == 1
                    && (1..=self.size).contains(&m.len())
                    && !self.installed(dir) =>
            {
                Ok(m.len())
            }
            Ok(_) => {
                remove(&part)?;
                Ok(0)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(e) => Err(e),
        }
    }

    async fn install(
        self,
        dir: &Path,
        reuse: Option<&Path>,
        client: &Client,
        url: &str,
        cancel: &AtomicBool,
        update: impl Fn(u64, bool),
    ) -> Result<()> {
        let path = dir.join(self.name);
        let stamp = dir.join(format!("{}.verified", self.name));
        let part = dir.join(format!("{}.part", self.name));
        let link = dir.join(format!("{}.link", self.name));
        if self.installed(dir) {
            update(self.size, false);
            return Ok(());
        }
        remove(&stamp)?;
        // A crash between publishing the file and writing its stamp
        // shouldn't force another download.
        if let Some(verified) = self.verify(&path, cancel)? {
            fs::write(stamp, verified)?;
            update(self.size, false);
            return Ok(());
        }
        // T3 can itself link into a model cache. Resolve it before
        // linking so a relative symlink still refers to the same file.
        if let Some(source) = reuse.and_then(|root| root.join(self.name).canonicalize().ok()) {
            remove(&link)?;
            if self.stamp(&source).is_some()
                && fs::hard_link(&source, &link)
                    .or_else(|_| symlink(&source, &link))
                    .is_ok()
            {
                update(self.size, true);
                if let Ok(Some(verified)) = self.verify(&link, cancel) {
                    fs::rename(link, &path)?;
                    fs::write(stamp, verified)?;
                    remove(&part)?;
                    return Ok(());
                }
                remove(&link)?;
            }
        }

        check_cancel(cancel)?;
        let offset = self.resume_offset(dir)?;
        if offset < self.size {
            self.download(client, url, &part, offset, cancel, &update)
                .await?;
        }
        update(self.size, true);
        let Some(verified) = self.verify(&part, cancel)? else {
            remove(&part)?;
            bail!(
                "SHA-256 mismatch for {}. Please retry the download.",
                self.name
            );
        };
        check_cancel(cancel)?;
        fs::rename(part, path)?;
        fs::write(stamp, verified)?;
        Ok(())
    }

    async fn download(
        self,
        client: &Client,
        url: &str,
        part: &Path,
        mut offset: u64,
        cancel: &AtomicBool,
        update: impl Fn(u64, bool),
    ) -> Result<()> {
        let mut request = client.get(url).header(header::ACCEPT_ENCODING, "identity");
        if offset > 0 {
            request = request.header(header::RANGE, format!("bytes={offset}-"));
        }
        update(offset, false);
        let mut response = request.send().await.map_err(reqwest::Error::without_url)?;
        match response.status() {
            StatusCode::OK => offset = 0, // A server can ignore Range.
            StatusCode::PARTIAL_CONTENT => {
                let expected = format!("bytes {offset}-{}/{}", self.size - 1, self.size);
                ensure!(
                    response
                        .headers()
                        .get(header::CONTENT_RANGE)
                        .is_some_and(|h| h == expected.as_str()),
                    "Unexpected byte range for {}",
                    self.name
                );
            }
            status => bail!("Couldn't download {} (HTTP {status})", self.name),
        }
        ensure!(
            response
                .content_length()
                .is_none_or(|len| len <= self.size - offset),
            "{} is larger than expected",
            self.name
        );
        let mut file = File::options()
            .write(true)
            .create(true)
            .truncate(offset == 0)
            .append(offset > 0)
            .open(part)?;
        update(offset, false);
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(reqwest::Error::without_url)?
        {
            check_cancel(cancel)?;
            if chunk.len() as u64 > self.size - offset {
                remove(part)?;
                bail!("{} is larger than expected", self.name);
            }
            file.write_all(&chunk)?;
            offset += chunk.len() as u64;
            update(offset, false);
        }
        ensure!(offset == self.size, "Incomplete download of {}", self.name);
        file.sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::thread;

    const TINY: Model = Model {
        size: 6,
        digest: "bef57ec7f53a6d40beb640a780a639c83bc29ac8a9816f1fc6c5c6dcd93c4721",
        ..ASR
    };
    const PAIR: [Model; 2] = [
        TINY,
        Model {
            size: TINY.size,
            digest: TINY.digest,
            ..VAD
        },
    ];

    fn store() -> (tempfile::TempDir, Models) {
        let tmp = tempfile::tempdir().unwrap();
        let models = Models::new(tmp.path().into());
        // Already present, but without a stamp (e.g. interrupted promotion).
        fs::write(models.vad_path(), "abcdef").unwrap();
        (tmp, models)
    }

    fn serve(
        reply: impl FnOnce(&mut TcpStream) + Send + 'static,
    ) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let request = BufReader::new(&stream)
                .lines()
                .map(|s| s.unwrap().to_lowercase())
                .take_while(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            reply(&mut stream);
            request
        });
        (url, task)
    }

    #[test]
    fn resumes_only_when_the_range_matches_and_restarts_on_200() {
        for reply in [
            "206 Partial Content\r\nContent-Range: bytes 3-5/6\r\n\r\ndef",
            "200 OK\r\n\r\nabcdef",
        ] {
            let (tmp, models) = store();
            let part = tmp.path().join(format!("{}.part", ASR.name));
            fs::write(&part, "abc").unwrap();
            models.cleanup().unwrap();
            let (host, server) = serve(move |stream| write!(stream, "HTTP/1.1 {reply}").unwrap());
            let verified = Cell::new(false);
            let warning = models
                .install(PAIR, &host, None, &AtomicBool::new(false), |p| {
                    assert!(p.downloaded <= p.total);
                    if p.verifying {
                        verified.set(true);
                    }
                })
                .unwrap();
            assert!(warning.is_none());
            assert!(server.join().unwrap().contains("range: bytes=3-"));
            assert!(verified.get());
            assert!(!part.exists());
            assert!(PAIR.iter().all(|m| m.installed(tmp.path())));
            assert_eq!(fs::read(models.asr_path()).unwrap(), b"abcdef");
            let file = File::open(models.asr_path()).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1))
                .unwrap();
            assert!(!TINY.installed(tmp.path()));
        }
    }

    #[test]
    fn bad_ranges_overflow_and_bad_digests_never_publish() {
        for (reply, why) in [
            (
                "206 Partial Content\r\nContent-Range: bytes 2-5/6\r\n\r\ncdef",
                "range",
            ),
            ("200 OK\r\nContent-Length: 7\r\n\r\nabcdefg", "larger"),
            ("200 OK\r\n\r\nabcdefg", "larger"),
            ("200 OK\r\n\r\n123456", "SHA-256"),
        ] {
            let (tmp, models) = store();
            let part = tmp.path().join(format!("{}.part", ASR.name));
            fs::write(&part, "abc").unwrap();
            let (host, server) = serve(move |stream| write!(stream, "HTTP/1.1 {reply}").unwrap());
            let err = models
                .install(PAIR, &host, None, &AtomicBool::new(false), |_| {})
                .unwrap_err();
            server.join().unwrap();
            assert!(err.to_string().contains(why), "{err:#}");
            assert!(!models.asr_path().exists());
            if why == "SHA-256" {
                assert!(!part.exists());
            }
        }
    }

    #[test]
    fn cancel_while_waiting_for_a_response_closes_the_connection() {
        let (_tmp, models) = store();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let (host, server) = serve(move |stream| {
            flag.store(true, Ordering::Relaxed);
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        });
        let err = models
            .install(PAIR, &host, None, &cancel, |_| {})
            .unwrap_err();
        server.join().unwrap();
        assert!(err.to_string().contains("cancelled"));
        assert!(!models.asr_path().exists());
    }

    #[test]
    fn cancellation_keeps_partial_bytes_and_progress_is_throttled() {
        let (tmp, models) = store();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let (host, server) = serve(move |stream| {
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\n\r\n").unwrap();
            for _ in 0..1000 {
                if flag.load(Ordering::Relaxed) || stream.write_all(&[0; 1000]).is_err() {
                    break;
                }
            }
        });
        let mut pair = PAIR;
        pair[0].size = 1_000_000;
        let events = Cell::new(0);
        let err = models
            .install(pair, &host, None, &cancel, |p| {
                events.set(events.get() + 1);
                if p.downloaded >= p.total / 2 {
                    cancel.store(true, Ordering::Relaxed);
                }
            })
            .unwrap_err();
        server.join().unwrap();
        assert!(err.to_string().contains("cancelled"));
        assert!(events.get() <= 52);
        assert!(!models.asr_path().exists());
        models.cleanup().unwrap();
        assert!(pair[0].resume_offset(tmp.path()).unwrap() > 0);
        fs::remove_file(models.vad_path()).unwrap();
        assert!(models.has_files());
        models.delete().unwrap();
        assert!(!models.has_files());
    }

    #[test]
    fn reuse_requires_a_valid_digest_and_delete_keeps_the_source() {
        let (tmp, models) = store();
        let sibling = tempfile::tempdir().unwrap();
        let source = sibling.path().join(ASR.name);
        fs::write(&source, b"abcdef").unwrap();
        fs::remove_file(models.vad_path()).unwrap();
        fs::write(sibling.path().join(VAD.name), b"123456").unwrap();
        let (host, server) =
            serve(|stream| write!(stream, "HTTP/1.1 404 Not Found\r\n\r\n").unwrap());
        let warning = models
            .install(
                PAIR,
                &host,
                Some(sibling.path()),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        assert!(server.join().unwrap().contains(VAD.repo));
        assert!(warning.unwrap().contains("404"));
        assert!(TINY.installed(tmp.path()));
        assert!(!models.vad_path().exists());
        assert_eq!(
            models.asr_path().metadata().unwrap().ino(),
            source.metadata().unwrap().ino()
        );
        models.delete().unwrap();
        assert!(!models.asr_path().exists());
        assert_eq!(fs::read(&source).unwrap(), b"abcdef");
        // Reinstall with both files available locally and no HTTP server.
        fs::write(sibling.path().join(VAD.name), b"abcdef").unwrap();
        let warning = models
            .install(
                PAIR,
                &host,
                Some(sibling.path()),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        assert!(warning.is_none());
        assert!(PAIR.iter().all(|m| m.installed(tmp.path())));
    }

    #[test]
    fn cleanup_retains_only_resumable_parts_and_respects_other_installers() {
        let (tmp, models) = store();
        let stale = tmp.path().join("obsolete.gguf.part");
        let valid = tmp.path().join(format!("{}.part", ASR.name));
        let bad = tmp.path().join(format!("{}.part", VAD.name));
        fs::write(&stale, "unused").unwrap();
        fs::write(&valid, "abc").unwrap();
        symlink(models.vad_path(), &bad).unwrap();
        let lock = models.lock().unwrap();
        assert!(lock.0.metadata().unwrap().is_file());
        assert_eq!(
            models.delete().unwrap_err().to_string(),
            "The speech models are in use"
        );
        let _inherited = lock.0.try_clone().unwrap();
        drop(lock);
        models.cleanup().unwrap();
        assert!(!stale.exists());
        assert!(valid.exists());
        assert!(!bad.exists());
        assert!(models.vad_path().exists());
    }

    #[test]
    fn lock_io_failure_is_distinct_from_contention() {
        let (tmp, models) = store();
        fs::create_dir(tmp.path().join(".lock")).unwrap();
        let error = models.delete().unwrap_err();
        assert!(error.downcast_ref::<io::Error>().is_some());
        assert_eq!(error.to_string(), "Could not open the speech model lock");
    }
}
