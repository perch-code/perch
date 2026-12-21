//! Only the worker process opens GGUFs or calls transcribe.cpp.

use std::io::{self, Write};
use std::os::fd::AsFd;
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::thread;

use anyhow::{bail, ensure, Result};
use transcribe_cpp::{
    sys::TRANSCRIBE_EXT_KIND_PARAKEET_BUFFERED_STREAM, Backend, Capabilities, ExtSlot, Model,
    ModelOptions, ParakeetBufferedStreamOptions, RunOptions, Session, SessionOptions,
    StreamExtension, StreamOptions, TimestampKind, VadSession, VadSessionOptions,
};

use super::{read_frame, write_frame, Reply, Request};

/// Entry point for `perch --speech-worker`. Keep listening for EOF even
/// during inference, so the worker cannot outlive a crashed desktop.
pub fn run() -> Result<()> {
    // Reserve the original pipe for framed replies. Native libraries and
    // drivers can print to fd 1 without corrupting the protocol.
    let mut out = std::fs::File::from(io::stdout().as_fd().try_clone_to_owned()?);
    rustix::stdio::dup2_stdout(io::stderr())?;
    let (writer, requests) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        while let Ok(request) = read_frame(&mut input) {
            if writer.send(request).is_err() {
                return;
            }
        }
        std::process::exit(0);
    });
    if let Err(error) = serve(&requests, &mut out) {
        write_frame(
            &mut out,
            &Reply::Error {
                message: error.to_string(),
            },
        )?;
    }
    Ok(())
}

fn serve(requests: &Receiver<Request>, out: &mut impl Write) -> Result<()> {
    let Request::Load {
        model_path,
        vad_path,
        force_cpu,
        n_threads,
    } = requests.recv()?
    else {
        bail!("Expected a voice model");
    };
    let model = Model::load_with(
        model_path,
        &ModelOptions {
            backend: if force_cpu {
                Backend::Cpu
            } else {
                Backend::Metal
            },
            ..Default::default()
        },
    )?;
    let capabilities = model.capabilities()?;
    let backend = model.backend();
    let streaming = stream_options(
        &backend,
        capabilities.supports_streaming
            && model.accepts_ext(
                ExtSlot::Stream,
                TRANSCRIBE_EXT_KIND_PARAKEET_BUFFERED_STREAM,
            ),
    );
    let mut session = model.session_with(&SessionOptions {
        n_threads,
        ..Default::default()
    })?;
    // The detector is optional. A missing or unsupported file must not
    // prevent the speech model from running.
    let mut vad = vad_path.as_deref().and_then(|path| load_vad(path).ok());
    write_frame(
        out,
        &Reply::Loaded {
            backend,
            supports_streaming: capabilities.supports_streaming,
            low_latency: streaming.family.is_some(),
        },
    )?;

    loop {
        let reply = match requests.recv()? {
            Request::Begin { filter_silence } => {
                let detector = vad.as_mut().filter(|_| filter_silence);
                record(
                    &mut session,
                    &capabilities,
                    &streaming,
                    detector,
                    requests,
                    out,
                )?
            }
            _ => bail!("Expected a new dictation"),
        };
        write_frame(out, &reply)?;
    }
}

// Shorter windows leave less speech for finalize(), but re-encode the
// left context more often. Keep the model defaults on CPU, even after a
// fallback from Metal.
fn stream_options(backend: &str, buffered: bool) -> StreamOptions {
    let mut options = StreamOptions::default();
    if backend == "metal" && buffered {
        options.family = Some(StreamExtension::ParakeetBuffered(
            ParakeetBufferedStreamOptions {
                chunk_ms: Some(560),
                right_ms: Some(560),
                ..Default::default()
            },
        ));
    }
    options
}

const FRAME: usize = 512;

fn load_vad(path: &Path) -> Result<VadSession> {
    let model = Model::load_with(
        path,
        &ModelOptions {
            backend: Backend::Cpu,
            ..Default::default()
        },
    )?;
    let info = model.vad_info()?;
    ensure!(
        info.frame_samples == FRAME as i32 && info.sample_rate == 16_000,
        "Unsupported silence detector"
    );
    Ok(model.vad_session_with(&VadSessionOptions { n_threads: 1 })?)
}

fn record(
    session: &mut Session,
    caps: &Capabilities,
    streaming: &StreamOptions,
    mut vad: Option<&mut VadSession>,
    requests: &Receiver<Request>,
    out: &mut impl Write,
) -> Result<Reply> {
    let mut gate = Gate::default();
    if let Some(detector) = vad.as_deref_mut() {
        detector.stream_reset();
    }
    let options = RunOptions {
        timestamps: TimestampKind::None,
        ..Default::default()
    };
    let mut stream = if caps.supports_streaming {
        Some(session.stream(&options, streaming)?)
    } else {
        None
    };
    let mut offline = Vec::new();
    let mut heard = false;
    loop {
        write_frame(out, &Reply::Ack)?;
        let (mut pcm, finish) = match requests.recv()? {
            Request::FeedPcm(pcm) => (pcm, false),
            Request::Finish => (Vec::new(), true),
            _ => bail!("Expected voice audio"),
        };
        if let Some(detector) = vad.as_deref_mut() {
            pcm = match gate.apply(pcm, finish, |frame| {
                detector.stream_feed(frame).ok()?.probs.first().copied()
            }) {
                Some(speech) => speech,
                None => return Ok(Reply::RetryWithoutVad),
            };
        }
        if !pcm.is_empty() {
            heard = true;
            if let Some(stream) = &mut stream {
                stream.feed(&pcm)?;
            } else {
                offline.extend(pcm);
            }
        }
        if finish {
            break;
        }
    }
    let mut text = String::new();
    if heard {
        if let Some(mut stream) = stream {
            stream.finalize()?;
            text = stream.text().full;
        } else {
            drop(stream);
            // Offline models can have a fixed input window. Never hand
            // them an unbounded recording or truncate to the first window.
            let window = match caps.max_audio_ms {
                1..=30_000 => caps.max_audio_ms as usize * 16,
                _ => 30 * 16_000,
            };
            for chunk in offline.chunks(window) {
                let result = session.run(chunk, &options)?;
                let words = result.text.trim();
                if words.is_empty() {
                    continue;
                }
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(words);
            }
        }
    }
    Ok(Reply::Finished { text })
}

/// Score complete 32 ms frames. Retain 160 ms before speech and 320 ms
/// after it so quiet consonants and short pauses stay with their words.
#[derive(Default)]
struct Gate {
    partial: Vec<f32>,
    before: Vec<f32>,
    hangover: usize,
}

impl Gate {
    fn apply(
        &mut self,
        pcm: Vec<f32>,
        finish: bool,
        mut score: impl FnMut(&[f32]) -> Option<f32>,
    ) -> Option<Vec<f32>> {
        self.partial.extend(pcm);
        let length = self.partial.len();
        if finish {
            self.partial.resize(length.next_multiple_of(FRAME), 0.0);
        }
        let mut speech = Vec::new();
        let mut frames = self.partial.chunks_exact(FRAME);
        for (i, frame) in frames.by_ref().enumerate() {
            let probability = score(frame).filter(|v| (0.0..=1.0).contains(v))?;
            let samples = &frame[..FRAME.min(length - i * FRAME)];
            if probability >= 0.3 {
                speech.append(&mut self.before);
                speech.extend_from_slice(samples);
                self.hangover = 10;
            } else if self.hangover > 0 {
                speech.extend_from_slice(samples);
                self.hangover -= 1;
            } else {
                self.before.extend_from_slice(samples);
                self.before
                    .drain(..self.before.len().saturating_sub(5 * FRAME));
            }
        }
        self.partial = frames.remainder().to_vec();
        Some(speech)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_buffered_parakeet_on_metal_uses_shorter_windows() {
        assert!(stream_options("cpu", true).family.is_none());
        assert!(stream_options("metal", false).family.is_none());
        let Some(StreamExtension::ParakeetBuffered(options)) = stream_options("metal", true).family
        else {
            panic!("expected buffered streaming");
        };
        assert_eq!(options.left_ms, None);
        assert_eq!(options.chunk_ms, Some(560));
        assert_eq!(options.right_ms, Some(560));
    }

    #[test]
    fn detector_frames_straddle_chunks_and_keep_pre_roll_and_hangover() {
        let mut gate = Gate::default();
        // One frame of speech between stretches of silence. Frame values
        // label the samples so padding can be checked for duplication.
        let pcm: Vec<_> = (0..25).flat_map(|i| [i as f32; FRAME]).collect();
        let mut actual = Vec::new();
        for chunk in pcm.chunks(crate::audio::CHUNK) {
            actual.extend(
                gate.apply(chunk.to_vec(), false, |frame| {
                    assert_eq!(frame.len(), FRAME);
                    Some(if frame[0] == 8.0 { 0.3 } else { 0.1 })
                })
                .unwrap(),
            );
        }
        assert_eq!(actual, pcm[3 * FRAME..19 * FRAME]);
    }

    #[test]
    fn detector_flush_preserves_partial_speech_without_adding_zeroes() {
        let mut gate = Gate::default();
        let first = gate.apply(vec![0.1; 75], false, |_| panic!()).unwrap();
        assert!(first.is_empty());
        let last = gate
            .apply(Vec::new(), true, |frame| {
                assert_eq!(frame.len(), FRAME);
                assert_eq!(frame[75], 0.0);
                Some(1.0)
            })
            .unwrap();
        assert_eq!(last, vec![0.1; 75]);
        assert!(gate.apply(vec![0.0; FRAME], false, |_| None).is_none());
    }
}
