//! A recording is owned by the box that started it, even while focus moves.
//! Only this module touches an editor. The service sees no draft or host.
mod controls;
mod service;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use floem::context::{EventCallbackConfig, Phases};
use floem::event::{listener as el, EventPropagation};
use floem::prelude::*;
use floem::reactive::{Effect, RwSignal, Scope, SignalGet, SignalUpdate};
use floem::views::editor::{
    actions::CommonAction,
    core::{
        command::EditCommand,
        cursor::{Cursor, CursorAffinity, CursorMode},
        register::Register,
        selection::Selection,
    },
    text_document::TextDocument,
    Editor,
};
use floem::views::{Container, Decorators, Stack, TextEditor};
use floem::window::WindowId;
use floem::ViewId;
use perch_core::config::{VoiceConfig, VoiceInputMode};
use perch_voice::{draft::Draft, models::Progress, Activity, Recording};

use crate::keymap::{self, Action};
use service::{Event, Task};

pub use controls::model_control;

thread_local! {
    static CONFIG: RefCell<VoiceConfig> = RefCell::default();
    // Floem preserves keyboard focus separately for each window. Returning
    // to an OS window needn't send its editor another FocusGained event.
    static FOCUS: RefCell<HashMap<ViewId, Target>> = RefCell::default();
    static REPEATING: Cell<Option<(ViewId, Code)>> = const { Cell::new(None) };
    // Independent of any one window's lifetime. Changes to the meter do
    // not rebuild the controls or invalidate unrelated editors.
    static SESSION: RwSignal<Option<Session>> = Scope::new().create_rw_signal(None);
    static LEVELS: RwSignal<[f32; 22]> = Scope::new().create_rw_signal([0.; 22]);
    static PROGRESS: RwSignal<Option<Progress>> = Scope::new().create_rw_signal(None);
}

pub fn configure(config: VoiceConfig) {
    CONFIG.replace(config);
}

pub fn cleanup_models() {
    if let Err(error) = service::models().cleanup() {
        tracing::warn!(%error, "Could not clean up incomplete speech model downloads");
    }
}

#[derive(Clone)]
struct Target {
    id: ViewId,
    controls: ViewId,
    // Settings can manage the models without ever opening a microphone.
    editor: Option<Editor>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    Confirm,
    Downloading {
        start_recording: bool,
        expanded: bool,
    },
    Preparing,
    Recording,
    Transcribing,
    Deleting,
    Error(String, Retry),
}

impl Phase {
    fn setup_open(&self) -> bool {
        matches!(
            self,
            Self::Confirm | Self::Downloading { expanded: true, .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Retry {
    None,
    Begin,
    Delete,
}

#[derive(Clone)]
struct Session {
    target: Target,
    recording: Recording,
    phase: Phase,
    press: Option<Press>,
    stopped_at: Option<Instant>,
    draft: Option<Rc<Draft>>,
    warning: Option<String>,
}

#[derive(Clone, Copy)]
struct Press {
    code: Code,
    modifiers: Modifiers,
    when: Instant,
    mode: VoiceInputMode,
}

impl Press {
    fn ends_with(self, code: Code) -> bool {
        // AppKit can omit the letter's keyUp while Command is held. The
        // first release in the chord ends the hold on either platform.
        self.code == code
            || match code {
                Code::MetaLeft | Code::MetaRight => self.modifiers.contains(Modifiers::META),
                Code::ControlLeft | Code::ControlRight => {
                    self.modifiers.contains(Modifiers::CONTROL)
                }
                Code::ShiftLeft | Code::ShiftRight => self.modifiers.contains(Modifiers::SHIFT),
                Code::AltLeft | Code::AltRight => self.modifiers.contains(Modifiers::ALT),
                _ => false,
            }
    }
}

fn active() -> Option<Session> {
    SESSION.with(|s| s.get_untracked())
}

fn show(session: Option<Session>) {
    SESSION.with(|s| s.set(session));
}

fn cancel(id: ViewId) {
    // A view's cleanup can run during thread-local destruction.
    let _ = SESSION.try_with(|state| {
        if let Some(s) = state
            .try_get_untracked()
            .flatten()
            .filter(|s| s.target.id == id)
        {
            s.recording.cancel.store(true, Relaxed);
            state.set(None);
        }
    });
}

/// A press outside the setup popover goes on to the editor or button it
/// landed on. Once the download starts, only an explicit cancel stops it.
pub fn dismiss_setup(root: ViewId, hit_path: Option<&[floem::ElementId]>) {
    let Some(mut s) = active().filter(|s| s.phase.setup_open() && s.target.within(root)) else {
        return;
    };
    let hit = hit_path
        .and_then(|path| path.last())
        .map(|leaf| leaf.owning_id());
    if std::iter::successors(hit, ViewId::parent).any(|id| id == s.target.controls) {
        return;
    }
    if let Phase::Downloading { expanded, .. } = &mut s.phase {
        *expanded = false;
        show(Some(s));
    } else {
        cancel(s.target.id);
    }
}

fn forget(id: ViewId) {
    let _ = FOCUS.try_with(|focused| {
        focused.borrow_mut().retain(|_, t| t.id != id);
    });
}

pub fn window_closed(window: WindowId) {
    let closing = |id: ViewId| !id.is_valid() || id.window_id() == Some(window);
    if let Some(s) = active().filter(|s| closing(s.target.id)) {
        cancel(s.target.id);
    }
    FOCUS.with_borrow_mut(|f| f.retain(|_, t| !closing(t.id)));
    if REPEATING.get().is_some_and(|(root, _)| closing(root)) {
        REPEATING.set(None);
    }
}

impl Target {
    fn within(&self, root: ViewId) -> bool {
        // Popovers have their own event root within the same OS window.
        std::iter::successors(Some(self.id), ViewId::parent).any(|id| id == root)
    }

    fn writable(&self) -> bool {
        self.id.is_valid()
            && !self.id.is_hidden()
            && !self.id.is_disabled()
            && self
                .editor
                .as_ref()
                .is_none_or(|ed| ed.read_only.try_get_untracked() == Some(false))
    }

    fn focus_editor(&self) {
        if let Some(id) = self
            .editor
            .as_ref()
            .and_then(|e| e.editor_view_id.try_get_untracked())
            .flatten()
        {
            id.request_focus();
        }
    }

    fn session(&self, phase: Phase) -> Option<Session> {
        if !self.writable() {
            return None;
        }
        if let Some(s) = active() {
            if !matches!(s.phase, Phase::Error(..)) {
                return None;
            }
            cancel(s.target.id);
        }
        Some(Session {
            target: self.clone(),
            recording: Recording::default(),
            phase,
            press: None,
            stopped_at: None,
            draft: None,
            warning: None,
        })
    }

    fn delete(&self) {
        if let Some(session) = self.session(Phase::Deleting) {
            session.submit(Task::Delete);
        }
    }

    fn begin(&self, key: Option<&KeyboardEvent>) {
        let Some(mut session) = self.session(Phase::Confirm) else {
            return;
        };
        if self.editor.is_none() {
            session.install();
            return;
        }
        if key.is_none() {
            self.focus_editor();
        }
        if service::installed() {
            session.press = key.map(|key| Press {
                code: key.code,
                modifiers: key.modifiers,
                when: Instant::now(),
                mode: CONFIG.with_borrow(|c| c.input_mode),
            });
            session.record();
        } else {
            show(Some(session));
        }
    }
}

impl Session {
    fn submit(self, task: Task) {
        let recording = self.recording.clone();
        show(Some(self));
        service::submit(&recording, task);
    }

    fn install(mut self) {
        let in_editor = self.target.editor.is_some();
        self.target.focus_editor();
        self.phase = Phase::Downloading {
            start_recording: in_editor,
            expanded: in_editor,
        };
        PROGRESS.with(|p| p.set(None));
        self.submit(Task::Install);
    }

    fn record(mut self) {
        let Some(editor) = &self.target.editor else {
            return;
        };
        let text = editor.doc().text().to_string();
        let cursor = editor.cursor.get_untracked();
        let (a, b, _) = cursor.regions_iter().next().unwrap_or((
            cursor.offset(),
            cursor.offset(),
            CursorAffinity::Backward,
        ));
        self.draft = Some(Rc::new(Draft {
            text,
            selection: a.min(b)..a.max(b),
        }));
        self.phase = Phase::Preparing;
        LEVELS.with(|levels| levels.set([0.; 22]));
        self.submit(Task::Dictate(CONFIG.with(|c| c.borrow().clone())));
    }

    fn stop(mut self) {
        match self.phase {
            // Stopping before the microphone opens (e.g. while macOS shows a
            // permission prompt) has no captured audio. Cancel quietly instead
            // of flashing "No speech heard".
            Phase::Preparing => cancel(self.target.id),
            Phase::Recording => {
                self.stopped_at = Some(Instant::now());
                self.recording.stop.store(true, Relaxed);
                self.phase = Phase::Transcribing;
                self.press = None;
                show(Some(self));
            }
            _ => {}
        }
    }
}

fn receive(recording: &Recording, event: Event) {
    let Some(mut s) = active().filter(|s| service::same(recording, &s.recording)) else {
        return;
    };
    if !s.target.writable() {
        cancel(s.target.id);
        return;
    }
    match event {
        Event::Download(p) => {
            PROGRESS.with(|v| v.set(Some(p)));
            return;
        }
        Event::Installed(warning) => {
            if let Some(message) = &warning {
                tracing::warn!("{message}");
            }
            if matches!(
                s.phase,
                Phase::Downloading {
                    start_recording: true,
                    ..
                }
            ) {
                s.warning = warning;
                s.record();
            } else if let Some(message) = warning {
                s.phase = Phase::Error(message, Retry::Begin);
                show(Some(s));
            } else {
                show(None);
            }
            return;
        }
        Event::Deleted => {
            show(None);
            return;
        }
        Event::Activity(Activity::Recording) => {
            if s.phase != Phase::Preparing {
                return;
            }
            s.phase = Phase::Recording;
        }
        Event::Activity(Activity::Level(level)) => {
            LEVELS.with(|levels| {
                levels.update(|a| {
                    a.rotate_left(1);
                    a[a.len() - 1] = level;
                })
            });
            return;
        }
        Event::Activity(Activity::Transcribing) => {
            // Capture can also stop at the five-minute limit.
            s.stopped_at.get_or_insert_with(Instant::now);
            s.press = None;
            s.phase = Phase::Transcribing;
        }
        Event::Error(message) => {
            s.press = None;
            let retry = if s.phase == Phase::Deleting {
                Retry::Delete
            } else {
                Retry::Begin
            };
            s.phase = Phase::Error(message, retry);
        }
        Event::Transcript(words) => {
            s.press = None;
            let (Some(editor), Some(draft)) = (&s.target.editor, &s.draft) else {
                return;
            };
            if words.trim().is_empty() {
                s.phase = Phase::Error("No speech heard".into(), Retry::None);
                let token = recording.clone();
                floem::action::exec_after(Duration::from_millis(2500), move |_| {
                    if active().is_some_and(|s| service::same(&token, &s.recording)) {
                        show(None);
                    }
                });
            } else {
                show(None);
                insert(editor, draft, &words);
                if let Some(stopped_at) = s.stopped_at {
                    tracing::info!(
                        stop_to_insert_ms = stopped_at.elapsed().as_millis(),
                        "Voice transcript inserted"
                    );
                }
                return;
            }
        }
    }
    show(Some(s));
}

/// Floem joins consecutive receive_char calls into a single undo group.
/// Its Paste command with a private register has the same update callbacks
/// and its own undo group, without reading or replacing the system clipboard.
fn insert(editor: &Editor, draft: &Draft, words: &str) {
    let Some(doc) = editor.try_doc() else {
        return;
    };
    let Ok(doc) = (doc as Rc<dyn std::any::Any>).downcast::<TextDocument>() else {
        return;
    };
    let current = editor.doc().text().to_string();
    let Some((range, content)) = draft.insertion(&current, words) else {
        return;
    };
    if current[range.clone()] == content {
        return;
    }
    editor.end_drag();
    let selection = Selection::region(range.start, range.end, CursorAffinity::Backward);
    let mut cursor = Cursor::new(CursorMode::Insert(selection), None, None);
    let mut register = Register::default();
    register.unnamed.content = content;
    if doc.do_edit(
        editor,
        &mut cursor,
        &EditCommand::Paste,
        false,
        &mut register,
        false,
    ) {
        editor.cursor.set(cursor);
    }
}

fn release_stops(mode: VoiceInputMode, elapsed: Duration) -> bool {
    match mode {
        VoiceInputMode::Auto => elapsed >= Duration::from_millis(300),
        VoiceInputMode::PushToTalk => true,
        VoiceInputMode::Toggle => false,
    }
}

pub fn key_down(root: ViewId, key: &KeyboardEvent) -> bool {
    if key.is_composing || crate::ui::menu::is_open() {
        return false;
    }
    let here = active().filter(|s| s.target.within(root));
    if key.code == Code::Escape && key.modifiers.is_empty() {
        if let Some(s) = here {
            if s.phase.setup_open() {
                s.target.focus_editor();
            }
            if s.phase != Phase::Deleting {
                cancel(s.target.id);
            }
            return true;
        }
        return false;
    }
    // The user can let go of Ctrl/Cmd and Shift before the dictation
    // key. Its remaining repeats still belong to the original press.
    if REPEATING.get() == Some((root, key.code)) {
        if key.repeat {
            return true;
        }
        REPEATING.set(None);
    }
    if !keymap::pressed(Action::Dictation, key, true) {
        return false;
    }
    if let Some(s) = here.filter(|s| !matches!(s.phase, Phase::Error(..))) {
        if !key.repeat {
            REPEATING.set(Some((root, key.code)));
            s.stop();
        }
        return true;
    }
    let Some(target) = FOCUS
        .with_borrow(|f| f.get(&root.root()).cloned())
        .filter(|t| t.within(root) && t.writable())
    else {
        return false;
    };
    if !key.repeat {
        REPEATING.set(Some((root, key.code)));
        target.begin(Some(key));
    }
    true
}

pub fn key_up(root: ViewId, key: &KeyboardEvent) -> bool {
    if REPEATING.get() == Some((root, key.code)) {
        REPEATING.set(None);
    }
    let Some(mut s) = active().filter(|s| s.target.within(root)) else {
        return false;
    };
    let Some(press) = s.press else {
        return false;
    };
    if !press.ends_with(key.code) {
        return false;
    }
    s.press = None;
    if release_stops(press.mode, press.when.elapsed()) {
        s.stop();
    } else {
        show(Some(s));
    }
    true
}

pub fn lost_focus(root: ViewId) {
    if REPEATING
        .get()
        .is_some_and(|(r, _)| !r.is_valid() || r.root() == root.root())
    {
        REPEATING.set(None);
    }
    let Some(mut s) = active().filter(|s| s.target.id.window_id() == root.window_id()) else {
        return;
    };
    if s.press.is_some() || s.phase == Phase::Confirm {
        cancel(s.target.id);
    } else if matches!(s.phase, Phase::Downloading { .. }) && s.target.editor.is_some() {
        // A large download can outlast the user's time in this window.
        // Finish installing, but don't turn on a background microphone.
        s.phase = Phase::Downloading {
            start_recording: false,
            expanded: false,
        };
        show(Some(s));
    }
}

pub fn attach(write: Container, editor: &Editor) -> (Container, impl IntoView) {
    let id = write.id();
    let controls = ViewId::new();
    let target = Target {
        id,
        controls,
        editor: Some(editor.clone()),
    };
    let focused = target.clone();
    let capture = || EventCallbackConfig {
        phases: Phases::CAPTURE_AND_TARGET,
    };
    // Leave the caret in the draft until Tab moves to a setup action.
    // The editor would otherwise insert a tab into the draft.
    let setup_tab = move |cx: &mut floem::context::EventCx<'_>, key: &KeyboardEvent| {
        if key.code == Code::Tab
            && (key.modifiers.is_empty() || key.modifiers == Modifiers::SHIFT)
            && !key.is_composing
            && !crate::ui::menu::is_open()
            && active().is_some_and(|s| s.target.id == id && s.phase.setup_open())
        {
            crate::ui::widgets::cycle_focus(cx, controls, key.modifiers == Modifiers::SHIFT);
            EventPropagation::Stop
        } else {
            EventPropagation::Continue
        }
    };
    let write = write
        .on_event_with_config(el::KeyDown, capture(), setup_tab)
        .on_event_with_config(el::FocusGained, capture(), move |_, _| {
            FOCUS.with_borrow_mut(|f| f.insert(id.root(), focused.clone()));
            EventPropagation::Continue
        })
        .on_event_with_config(el::FocusLost, capture(), move |_, _| {
            forget(id);
            EventPropagation::Continue
        })
        .on_cleanup(move || {
            forget(id);
            cancel(id);
        });
    let read_only = editor.read_only;
    Effect::new(move |_| {
        if read_only.get() {
            Effect::untrack(|| cancel(id));
        }
    });
    let control = Container::with_id(controls, controls::control(target))
        .on_event_with_config(el::KeyDown, capture(), setup_tab)
        .style(|s| s.min_width(0.).max_width_full());
    (write, control)
}

pub fn editor_box(
    editor: TextEditor,
    height: impl Fn() -> (f64, f64) + 'static,
    disabled: impl Fn() -> bool + 'static,
) -> impl IntoView {
    let ed = editor.editor().clone();
    let read_only = ed.read_only;
    Effect::new(move |_| read_only.set(disabled()));
    let (write, control) = attach(crate::ui::widgets::editor_box(editor, height, true), &ed);
    Stack::vertical((
        write,
        Container::new(control).style(|s| s.width_full().justify_end().margin_top(2.0)),
    ))
    .style(|s| s.width_full())
}

#[cfg(test)]
mod tests;
