//! One queue serializes model installation, dictation and deletion. The UI
//! can always cancel a job directly, even while a native call is blocked.
use std::sync::{atomic::Ordering::Relaxed, mpsc, Arc};
use std::time::Duration;

use floem::ext_event::{register_ext_trigger, ExtSendTrigger};
use floem::reactive::{Effect, Scope};
use perch_core::config::VoiceConfig;
use perch_voice::{
    models::{Models, Progress},
    worker::Worker,
    Activity, Recording,
};

#[derive(Clone)]
pub enum Task {
    Install,
    Delete,
    Preload { filter_silence: bool },
    Dictate(VoiceConfig),
}

pub enum Event {
    Download(Progress),
    Installed(Option<String>),
    Deleted,
    Activity(Activity),
    Transcript(String),
    Error(String),
}

pub fn models() -> Models {
    Models::new(perch_core::config::perch_home().join("voice/models"))
}

#[cfg(not(test))]
pub fn installed() -> bool {
    models().installed()
}

#[cfg(test)]
pub fn installed() -> bool {
    TEST_BACKEND.with_borrow(|backend| backend.as_ref().is_some_and(|b| b.installed))
}

#[cfg(test)]
struct TestState {
    installed: bool,
    submitted: Vec<(Recording, Task)>,
}

#[cfg(test)]
thread_local! {
    static TEST_BACKEND: std::cell::RefCell<Option<TestState>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub struct TestBackend;

#[cfg(test)]
impl TestBackend {
    pub fn start(installed: bool) -> Self {
        TEST_BACKEND.replace(Some(TestState {
            installed,
            submitted: Vec::new(),
        }));
        Self
    }

    pub fn take_submitted(&self) -> Vec<(Recording, Task)> {
        TEST_BACKEND.with_borrow_mut(|backend| {
            backend
                .as_mut()
                .map(|b| std::mem::take(&mut b.submitted))
                .unwrap_or_default()
        })
    }
}

#[cfg(test)]
impl Drop for TestBackend {
    fn drop(&mut self) {
        let _ = TEST_BACKEND.try_with(|backend| {
            *backend.borrow_mut() = None;
        });
    }
}

thread_local! {
    static JOBS: mpsc::Sender<(Recording, Task)> = Scope::new().enter(start);
}

pub fn submit(recording: &Recording, task: Task) {
    #[cfg(test)]
    if TEST_BACKEND.with_borrow_mut(|backend| {
        if let Some(state) = backend.as_mut() {
            state.submitted.push((recording.clone(), task.clone()));
            true
        } else {
            false
        }
    }) {
        return;
    }
    if JOBS
        .with(|jobs| jobs.send((recording.clone(), task)))
        .is_err()
    {
        super::receive(
            recording,
            Event::Error("Restart Perch to resume voice input.".into()),
        );
    }
}

fn start() -> mpsc::Sender<(Recording, Task)> {
    let (jobs, queue) = mpsc::channel::<(Recording, Task)>();
    let (events, inbox) = mpsc::channel();
    let trigger = ExtSendTrigger::new();
    Effect::new(move |_| {
        trigger.track();
        Effect::untrack(|| {
            for (recording, event) in inbox.try_iter() {
                super::receive(&recording, event);
            }
        });
    });
    std::thread::spawn(move || {
        let mut worker = Worker::default();
        loop {
            let (recording, task) = match queue.recv_timeout(Duration::from_secs(15 * 60)) {
                Ok(job) => job,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    worker = Worker::default();
                    continue;
                }
                Err(_) => break,
            };
            if recording.cancel.load(Relaxed) {
                continue;
            }
            let models = models();
            let report = |event| {
                if !recording.cancel.load(Relaxed)
                    && events.send((recording.clone(), event)).is_ok()
                {
                    register_ext_trigger(trigger);
                }
            };
            let result = match task {
                Task::Preload { filter_silence } => {
                    // A deletion could have run since the hover. Only load
                    // verified files, and never start capture or change the UI.
                    if models.installed() {
                        let vad = models.silence_detector(filter_silence);
                        if let Err(error) = worker.preload(&models.asr_path(), vad.as_deref()) {
                            tracing::debug!(%error, "Could not preload voice model");
                        }
                    }
                    continue;
                }
                Task::Install => {
                    worker = Worker::default();
                    models
                        .prepare(&recording.cancel, |p| report(Event::Download(p)))
                        .map(Event::Installed)
                }
                Task::Delete => {
                    worker = Worker::default();
                    models.delete().map(|()| Event::Deleted)
                }
                Task::Dictate(config) => recording
                    .transcribe(
                        &mut worker,
                        &models,
                        config.microphone.as_deref(),
                        config.filter_silence,
                        |a| report(Event::Activity(a)),
                    )
                    .map(Event::Transcript),
            };
            if result.is_err() || recording.cancel.load(Relaxed) {
                worker = Worker::default();
            }
            report(result.unwrap_or_else(|e| {
                if !recording.cancel.load(Relaxed) {
                    tracing::warn!(error = %format_args!("{e:#}"), "Voice task failed");
                }
                Event::Error(e.to_string())
            }));
        }
    });
    jobs
}

// A cancelled job may have queued its final result before Escape reached
// the UI. Never apply it to the next session, even in the same composer.
pub fn same(a: &Recording, b: &Recording) -> bool {
    Arc::ptr_eq(&a.cancel, &b.cancel)
}
