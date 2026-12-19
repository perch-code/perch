//! A speech model lives in a child copy of Perch. If a native call blocks,
//! aborts or crashes, the desktop can still cancel it and keep the draft.
//! Only the child's stdin/stdout carry audio and text.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

mod recognizer;
pub use recognizer::run;
#[cfg(test)]
mod tests;

#[derive(Serialize, Deserialize)]
enum Request {
    Load {
        model_path: PathBuf,
        vad_path: Option<PathBuf>,
        force_cpu: bool,
        n_threads: i32,
    },
    Begin {
        filter_silence: bool,
    },
    FeedPcm(Vec<f32>),
    Finish,
}

#[derive(Serialize, Deserialize)]
enum Reply {
    Loaded {
        backend: String,
        supports_streaming: bool,
    },
    Ack,
    Finished {
        text: String,
    },
    // The parent has the original PCM, including the silence already skipped.
    RetryWithoutVad,
    Error {
        message: String,
    },
}

// A normal audio message is 200 ms at 16 kHz. Bound both ends so a broken
// worker (including native code writing to stdout) cannot request huge reads.
const FRAME_LIMIT: usize = 1024 * 1024;

fn write_frame(out: &mut impl Write, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= FRAME_LIMIT, "Voice message too large");
    out.write_all(&(bytes.len() as u32).to_le_bytes())?;
    out.write_all(&bytes)?;
    out.flush()?;
    Ok(())
}

fn read_frame<T: DeserializeOwned>(input: &mut impl Read) -> Result<T> {
    let mut header = [0; 4];
    input.read_exact(&mut header)?;
    let size = u32::from_le_bytes(header) as usize;
    ensure!(size <= FRAME_LIMIT, "Invalid voice message size");
    let mut bytes = vec![0; size];
    input.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

struct Process {
    child: Child,
    requests: mpsc::Sender<Request>,
    replies: mpsc::Receiver<Result<Reply>>,
    stderr: Option<thread::JoinHandle<Vec<u8>>>,
}

impl Process {
    fn spawn(mut command: Command, force_cpu: bool) -> Result<Self> {
        if force_cpu {
            command.env("TRANSCRIBE_BACKENDS", "cpu");
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("Could not start the voice worker")?;
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let mut errors = child.stderr.take().unwrap();
        let stderr = thread::spawn(move || {
            let mut tail = Vec::new();
            let mut buf = [0; 4096];
            while let Ok(n) = errors.read(&mut buf) {
                if n == 0 {
                    break;
                }
                tail.extend_from_slice(&buf[..n]);
                tail.drain(..tail.len().saturating_sub(8192));
            }
            tail
        });
        // A hung child can block even a write. Keep both pipe operations
        // off the thread responsible for checking cancellation and killing it.
        let (requests, reader) = mpsc::channel();
        let (writer, replies) = mpsc::channel();
        thread::spawn(move || {
            for request in reader {
                let result =
                    write_frame(&mut input, &request).and_then(|_| read_frame(&mut output));
                if writer.send(result).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            requests,
            replies,
            stderr: Some(stderr),
        })
    }

    fn request(&mut self, request: Request, cancel: &AtomicBool) -> Result<Reply> {
        ensure!(!cancel.load(Ordering::Acquire), "Dictation cancelled");
        self.requests
            .send(request)
            .map_err(|_| anyhow::anyhow!("Voice worker stopped"))?;
        let start = Instant::now();
        loop {
            ensure!(!cancel.load(Ordering::Acquire), "Dictation cancelled");
            match self.replies.recv_timeout(Duration::from_millis(25)) {
                Ok(Ok(Reply::Error { message })) => bail!("{message}"),
                Ok(Ok(reply)) => return Ok(reply),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    ensure!(
                        start.elapsed() < Duration::from_secs(90),
                        "Voice worker timed out"
                    );
                }
                _ => {
                    let _ = self.child.kill();
                    let diagnostics = self
                        .stderr
                        .take()
                        .and_then(|h| h.join().ok())
                        .unwrap_or_default();
                    return Err(anyhow::anyhow!("{}", String::from_utf8_lossy(&diagnostics)))
                        .context("Voice worker stopped unexpectedly");
                }
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // No native destructor runs in the app, even on normal idle unload.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

static USE_METAL: AtomicBool =
    AtomicBool::new(cfg!(all(target_os = "macos", target_arch = "aarch64")));

/// Reuse the loaded model across dictations. Drop to unload it. All methods
/// run on the capture pump thread and accept only 16 kHz, mono PCM.
pub struct Worker {
    process: Option<Process>,
    model: PathBuf,
    vad: Option<PathBuf>,
    recording: Option<Recording>,
    metal: &'static AtomicBool,
    command: fn() -> Result<Command>,
}

impl Default for Worker {
    fn default() -> Self {
        Self {
            process: None,
            model: PathBuf::new(),
            vad: None,
            recording: None,
            metal: &USE_METAL,
            command: || {
                let mut command = Command::new(std::env::current_exe()?);
                command.arg("--speech-worker");
                Ok(command)
            },
        }
    }
}

struct Recording {
    cancel: Arc<AtomicBool>,
    filter: bool,
    // Replay on a failed Metal call or a failed silence detector. Drop
    // immediately after the recording, including when the model stays warm.
    pcm: Vec<f32>,
    sent: usize,
    begun: bool,
}

impl Worker {
    pub(crate) fn abort(&mut self) {
        self.process = None;
        self.recording = None;
    }

    pub fn begin(
        &mut self,
        asr: &Path,
        vad: Option<&Path>,
        filter: bool,
        cancel: &Arc<AtomicBool>,
    ) -> Result<()> {
        if self.model != asr || self.vad.as_deref() != vad || self.recording.is_some() {
            self.process = None;
        }
        self.model = asr.to_owned();
        self.vad = vad.map(Path::to_owned);
        self.recording = Some(Recording {
            cancel: cancel.clone(),
            filter: filter && vad.is_some(),
            pcm: Vec::new(),
            sent: 0,
            begun: false,
        });
        self.advance(false).map(|_| ())
    }

    pub fn feed(&mut self, samples: &[f32]) -> Result<()> {
        let recording = self.recording.as_mut().context("No active dictation")?;
        recording.pcm.extend_from_slice(samples);
        self.advance(false).map(|_| ())
    }

    pub fn finish(&mut self) -> Result<String> {
        let result = self.advance(true);
        self.recording = None;
        result
    }

    fn advance(&mut self, finish: bool) -> Result<String> {
        loop {
            let metal = self.metal.load(Ordering::Relaxed);
            let reply = self.attempt(finish, metal);
            let recording = self.recording.as_mut().context("No active dictation")?;
            if recording.cancel.load(Ordering::Acquire) {
                self.abort();
                bail!("Dictation cancelled");
            }
            match reply {
                Ok(Reply::Finished { text }) if finish => return Ok(text),
                Ok(Reply::Ack) if !finish => return Ok(String::new()),
                Ok(Reply::RetryWithoutVad) if recording.filter => recording.filter = false,
                Err(error) if metal => {
                    tracing::warn!(error = %format_args!("{error:#}"), "Retrying dictation on CPU");
                    self.metal.store(false, Ordering::Relaxed);
                }
                unexpected => {
                    self.process = None;
                    self.recording = None;
                    unexpected?;
                    bail!("Unexpected voice worker reply");
                }
            }
            // Each retry turns off a different optional component. Start a
            // fresh process so no partial hypothesis survives the replay.
            self.process = None;
            recording.begun = false;
            recording.sent = 0;
        }
    }

    fn attempt(&mut self, finish: bool, metal: bool) -> Result<Reply> {
        let recording = self.recording.as_mut().context("No active dictation")?;
        let cancel = &recording.cancel;
        if self.process.is_none() {
            let mut process = Process::spawn((self.command)()?, !metal)?;
            let cores = thread::available_parallelism().map_or(1, usize::from);
            let reply = process.request(
                Request::Load {
                    model_path: self.model.clone(),
                    vad_path: self.vad.clone(),
                    force_cpu: !metal,
                    n_threads: (cores / 2).max(2).min(cores) as i32,
                },
                cancel,
            )?;
            ensure!(
                matches!(reply, Reply::Loaded { .. }),
                "Voice model did not load"
            );
            self.process = Some(process);
        }
        let process = self.process.as_mut().unwrap();
        if !recording.begun {
            let reply = process.request(
                Request::Begin {
                    filter_silence: recording.filter,
                },
                cancel,
            )?;
            ensure!(
                matches!(reply, Reply::Ack),
                "Voice worker did not start recording"
            );
            recording.begun = true;
        }
        for samples in recording.pcm[recording.sent..].chunks(3200) {
            let reply = process.request(Request::FeedPcm(samples.to_vec()), cancel)?;
            if !matches!(reply, Reply::Ack) {
                return Ok(reply);
            }
        }
        recording.sent = recording.pcm.len();
        if finish {
            process.request(Request::Finish, cancel)
        } else {
            Ok(Reply::Ack)
        }
    }
}
