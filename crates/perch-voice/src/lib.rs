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
    /// backlog to 1500 chunks, even on a very slow CPU.
    pub fn transcribe(
        &self,
        worker: &mut Worker,
        models: &Models,
        microphone: Option<&str>,
        filter: bool,
        report: impl Fn(Activity) + Sync,
    ) -> Result<String> {
        let vad = (filter && models.vad_installed()).then(|| models.vad_path());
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
                if result.is_ok() && !self.cancel.load(Relaxed) {
                    report(Activity::Transcribing);
                }
                result
            });
            // Wait for actual audio before starting a potentially expensive
            // load. A permission prompt or missing device needs no worker.
            let decode = || -> Result<bool> {
                let mut started = false;
                for chunk in chunks {
                    if self.cancel.load(Relaxed) {
                        break;
                    }
                    if !started {
                        worker.begin(&models.asr_path(), vad.as_deref(), filter, &self.cancel)?;
                        started = true;
                    }
                    worker.feed(&chunk)?;
                }
                Ok(started)
            };
            let result = decode();
            self.stop.store(true, Relaxed);
            let recorded = capture.join().ok().context("Microphone capture failed")?;
            let started = result?;
            recorded?;
            if started && !self.cancel.load(Relaxed) {
                worker.finish()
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
