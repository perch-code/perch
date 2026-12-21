//! Desktop-only dictation. No engine or remote connection participates.
pub mod audio;
pub mod draft;
pub mod models;
pub mod worker;

use anyhow::{Context, Result};
use models::Models;
use std::sync::{
    atomic::{AtomicBool, Ordering::Relaxed},
    mpsc, Arc,
};
use std::time::Instant;
use worker::Worker;

#[derive(Clone, Default)]
pub struct Recording {
    pub cancel: Arc<AtomicBool>,
    pub stop: Arc<AtomicBool>,
}

pub enum Activity {
    Recording,
    Level(f32),
    Transcribing,
}

impl Recording {
    /// Run capture alongside the worker. The first audio can arrive while
    /// the model is loading. The five-minute recording limit bounds the
    /// backlog to 3000 chunks, even on a very slow CPU.
    pub fn transcribe(
        &self,
        worker: &mut Worker,
        models: &Models,
        microphone: Option<&str>,
        filter: bool,
        report: impl Fn(Activity) + Sync,
    ) -> Result<String> {
        let vad = models.silence_detector(filter);
        let (samples, chunks) = mpsc::channel();
        let result = std::thread::scope(|scope| {
            let report = &report;
            let capture = scope.spawn(move || {
                let result = audio::record(
                    microphone,
                    &self.stop,
                    &self.cancel,
                    || report(Activity::Recording),
                    |level| report(Activity::Level(level)),
                    |chunk| {
                        samples
                            .send(chunk)
                            .map_err(|_| anyhow::anyhow!("Recording stopped"))
                    },
                );
                let ended = Instant::now();
                if result.is_ok() && !self.cancel.load(Relaxed) {
                    report(Activity::Transcribing);
                }
                result.map(|()| ended)
            });
            // A shortcut can skip the microphone button's preload. Start
            // loading alongside device setup, but only begin on real audio.
            let asr = models.asr_path();
            if !self.cancel.load(Relaxed) && !self.stop.load(Relaxed) {
                // A failed speculative spawn is retried by begin().
                let _ = worker.preload(&asr, vad.as_deref());
            }
            let decode = || -> Result<usize> {
                let mut samples = 0;
                for chunk in chunks {
                    if self.cancel.load(Relaxed) {
                        break;
                    }
                    if samples == 0 {
                        worker.begin(&asr, vad.as_deref(), filter, &self.cancel)?;
                    }
                    worker.feed(&chunk)?;
                    samples += chunk.len();
                }
                Ok(samples)
            };
            let result = decode();
            self.stop.store(true, Relaxed);
            let recorded = capture.join().ok().context("Microphone capture failed")?;
            let samples = result?;
            let ended = recorded?;
            if samples > 0 && !self.cancel.load(Relaxed) {
                let finishing = Instant::now();
                let text = worker.finish()?;
                tracing::info!(
                    backend = worker.backend(),
                    audio_ms = samples / 16,
                    drain_ms = finishing.duration_since(ended).as_millis(),
                    finish_ms = finishing.elapsed().as_millis(),
                    "Voice transcription finished"
                );
                Ok(text)
            } else {
                Ok(String::new())
            }
        });
        if result.is_err() || self.cancel.load(Relaxed) {
            worker.abort();
        }
        result
    }
}
