//! Perch's windows. Cmd-Shift-N, New Window in the File menu, opens
//! another, each with an item of its own open; Cmd-W closes one. They
//! share a backend and its broadcasts with other windows in the same
//! environment. Window-specific replies use the ID assigned by that backend.

mod hosts;
mod session;
use hosts::Hosts;
use session::{SavedWindow, Session};

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use floem::action::TimerToken;
use floem::ext_event::{register_ext_trigger, ExtSendTrigger};
use floem::kurbo::{Point, Rect, Size, Vec2};
use floem::prelude::*;
use floem::reactive::{Effect, RwSignal, Scope, SignalGet, SignalUpdate};
use floem::views::Stack;
use floem::window::WindowConfig;

use crate::backend::{Backend, Event, WindowId};
use crate::review::model::ReviewState;
use crate::state::AppState;
use crate::ui::sidebar::Row;

#[derive(Default)]
struct App {
    session: Option<Rc<Session>>,
    /// The SSH hosts windows have connected to, for the environment menu.
    hosts: Option<Hosts>,
    environments: RefCell<std::collections::HashMap<Option<String>, Rc<Environment>>>,
    windows: RefCell<Vec<Window>>,
    /// The window that last had the keyboard, for New Window to take its
    /// layout.
    focused: Cell<Option<floem::ViewId>>,
    /// Open… was asked for with no window open: the next one opens with
    /// the box up.
    open_box_on_open: Cell<bool>,
    /// Send Feedback… was asked for with no window open, the same way.
    feedback_on_open: Cell<bool>,
    /// Check for Updates… was, the same way: the next window asks.
    check_update_on_open: Cell<bool>,
    /// Settings… was, the same way: the next window opens on Settings.
    settings_on_open: Cell<bool>,
    /// The section it was asked for on, from the menu bar's Add
    /// Repository… or Keyboard Shortcuts.
    section_on_open: Cell<Option<crate::ui::settings::Section>>,
}

struct Environment {
    scope: Scope,
    pictures: Rc<crate::review::images::Store>,
    profiles: Rc<crate::ui::profile_card::Profiles>,
    link_previews: Rc<crate::ui::link_preview::LinkPreviews>,
    host: Option<String>,
    /// The handle windows are opened from. It sends nothing itself.
    backend: Backend,
    /// What the backend has said, heard as a window would. The backend
    /// sends most of it once, at launch, and a new window starts from it.
    model: AppState,
    /// The engine's Settings as it last sent them, before this machine's
    /// tables were put in: with the engine on a host, they are put in
    /// again after each write of the client's own.
    engine_settings: RefCell<Option<crate::backend::SettingsFile>>,
    /// Whether this machine's config.toml did not parse when last read,
    /// with the engine on a host: the client's rows go by it, not by
    /// whether the host's file parses.
    client_file_broken: Cell<bool>,
}

/// What to open once the window has its own backend handle and its engine
/// is connected. A notification or Browse result may have no item ID yet.
pub(crate) enum InitialOpen {
    Restore(String),
    Row(Row),
}

#[derive(Default)]
struct WindowStart {
    from: Option<AppState>,
    host: Option<String>,
    frame: Option<String>,
    target: Option<InitialOpen>,
}

impl WindowStart {
    fn new(from: AppState, row: Option<Row>) -> Self {
        Self {
            from: Some(from),
            // Capture the environment now. The source window may close before
            // Floem builds the new one.
            host: from.place.get_untracked().host(),
            frame: None,
            target: row.map(InitialOpen::Row),
        }
    }
}

impl From<SavedWindow> for WindowStart {
    fn from(saved: SavedWindow) -> Self {
        Self {
            from: None,
            host: saved.host,
            frame: saved.frame,
            target: saved.item.map(InitialOpen::Restore),
        }
    }
}

#[derive(Clone)]
struct Window {
    id: WindowId,
    environment: Rc<Environment>,
    destination: RwSignal<Option<String>>,
    frame: Rc<Cell<Rect>>,
    close_requested: Rc<Cell<bool>>,
    state: AppState,
    review: ReviewState,
    /// Brings the window to the front.
    raise: floem::ViewId,
    /// What the window asks the backend with, for a link followed in it.
    backend: Rc<Backend>,
}

impl Window {
    fn session_item(&self) -> Option<String> {
        self.state
            .open_item
            .get()
            .or_else(|| self.review.item.with(|i| i.as_ref().map(|i| i.id.clone())))
            .or_else(|| {
                self.state.initial_open.with(|target| match target {
                    Some(InitialOpen::Restore(id)) => Some(id.clone()),
                    Some(InitialOpen::Row(Row::Item(item))) => Some(item.id.clone()),
                    _ => None,
                })
            })
    }
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
    /// Where the last window moved or was resized to, for the next one
    /// opened with none open to go. Read from `FRAME_FILE` at launch.
    static LEFT_AT: Cell<Option<Rect>> = const { Cell::new(None) };
}

/// The file in this machine's Perch home a window's frame is kept in:
/// `x,y,width,height`, in points, the top-left from the top of the main
/// screen, as floem places windows. It is the client's, wherever the
/// engine is: an engine on a host has its own database, which knows
/// nothing of this machine's screens.
const FRAME_FILE: &str = "window-frame";
/// The meta key the frame was kept under in the database before
/// `FRAME_FILE`, read when there is no file so that nobody's window
/// moves after an upgrade.
const FRAME_KEY: &str = "window.frame";
const DEFAULT_SIZE: Size = Size::new(1280.0, 820.0);
const MIN_SIZE: Size = Size::new(900.0, 600.0);
/// How long a window has to sit still before where it is gets written: a
/// drag moves it on every frame.
const SAVE_AFTER: Duration = Duration::from_millis(500);
/// How far a cascaded window sits down and right of the key window.
const STEP: f64 = 28.0;
/// The strip along a window's top, which is what it is dragged by.
const DRAG_STRIP: f64 = 40.0;

/// Read where the last window was left. Before the backend starts, so
/// that it is not opening the database, a migration say, at the time.
pub fn load_frame() {
    LEFT_AT.set(read_frame(&perch_core::config::perch_home()));
}

/// The frame kept in `home`: the file, else the old meta key in this
/// machine's database, if it has one.
fn read_frame(home: &std::path::Path) -> Option<Rect> {
    if let Ok(value) = std::fs::read_to_string(home.join(FRAME_FILE)) {
        return parse_frame(value.trim());
    }
    perch_cache::Cache::peek_meta(&home.join("perch.db"), FRAME_KEY)
        .and_then(|value| parse_frame(&value))
}

/// Keep `frame` in `home`, whole or not at all: written beside the file
/// and moved over it.
fn write_frame(home: &std::path::Path, frame: Rect) -> std::io::Result<()> {
    std::fs::create_dir_all(home)?;
    let path = home.join(FRAME_FILE);
    let partial = path.with_extension("partial");
    std::fs::write(&partial, format_frame(frame))?;
    std::fs::rename(&partial, &path)
}

fn parse_frame(value: &str) -> Option<Rect> {
    let numbers = value
        .split(',')
        .map(|n| n.trim().parse::<f64>().ok().filter(|n| n.is_finite()))
        .collect::<Option<Vec<_>>>()?;
    let [x, y, width, height] = numbers[..] else {
        return None;
    };
    (width > 0.0 && height > 0.0).then(|| Rect::new(x, y, x + width, y + height))
}

fn format_frame(frame: Rect) -> String {
    format!(
        "{},{},{},{}",
        frame.x0.round(),
        frame.y0.round(),
        frame.width().round(),
        frame.height().round()
    )
}

fn app() -> Option<Rc<App>> {
    APP.with_borrow(Clone::clone)
}

/// Floem creates initial windows by popping its queue. Enqueue the
/// frontmost window first so that it opens last and takes focus.
pub fn restore(
    mut application: floem::Application,
    legacy_host: Option<&str>,
) -> floem::Application {
    let session = Rc::new(Session::load(
        &perch_core::config::perch_home(),
        legacy_host,
    ));
    let saved = session.last.borrow().clone();
    let count = saved.len();
    for (index, saved) in saved.into_iter().enumerate().rev() {
        let (config, frame) = config(saved.frame.as_deref());
        let session = session.clone();
        application = application.window(
            move |_| {
                if app().is_none() {
                    crate::app_icon::install();
                    crate::app_menu::install();
                    start(session.clone());
                }
                let root = view(saved.into(), frame, index + 1 == count).into_any();
                session.opening.set(session.opening.get().saturating_sub(1));
                save_windows();
                root
            },
            Some(config),
        );
    }
    application
}

fn save_windows() {
    let Some(app) = app() else { return };
    let Some(session) = &app.session else { return };
    let mut windows = app.windows.borrow().clone();
    windows.sort_by_key(|w| Some(w.raise) == app.focused.get());
    let snapshot = windows
        .iter()
        .map(|w| SavedWindow {
            host: w.environment.host.clone(),
            item: Effect::untrack(|| w.session_item()),
            frame: Some(format_frame(w.frame.get())),
        })
        .collect();
    session.save(snapshot);
}

pub fn quit_app() {
    quitting();
    floem::quit_app();
}

pub fn quitting() {
    save_windows();
    if let Some(app) = app() {
        if let Some(session) = &app.session {
            session.quitting.set(true);
        }
    }
}

fn start(session: Rc<Session>) {
    Scope::new().enter(|| {
        // A mouse's back and forward buttons as Logitech's Options+ sends
        // them, as swipes. They go to the window that has the keyboard,
        // which is the one under the pointer as a rule.
        let swiped = floem::ext_event::create_trigger();
        crate::swipes::watch(swiped);
        let woke = floem::ext_event::create_trigger();
        crate::remote::watch_wake(woke);
        #[cfg(target_os = "macos")]
        watch_command_key();
        Effect::new(move |_| {
            swiped.track();
            Effect::untrack(|| {
                for back in crate::swipes::take() {
                    travel_in_focused(back);
                }
            });
        });
        Effect::new(move |ran: Option<()>| {
            woke.track();
            if ran.is_none() {
                return;
            }
            Effect::untrack(reconnect_waiting_remotes);
        });
        floem::action::exec_after(STAR_ASK_AFTER, |_| star_due());
        watch_client_file(None);
        APP.set(Some(Rc::new(App {
            session: Some(session),
            hosts: Some(Hosts::load(&perch_core::config::perch_home())),
            ..Default::default()
        })));
    });
}

/// AppKit reports a lone Command press as flagsChanged. It can arrive
/// without a keyboard event directed to a Floem view.
#[cfg(target_os = "macos")]
fn watch_command_key() {
    use std::ptr::NonNull;

    use block2::RcBlock;
    use objc2_app_kit::{NSEvent, NSEventMask};

    let block = RcBlock::new(move |event: NonNull<NSEvent>| {
        if let Some(state) = focused_state() {
            // SAFETY: AppKit supplies a live event on the main thread. Read
            // this event's flags so a quick release and re-press stay distinct.
            sync_command_hints(state, unsafe { event.as_ref() }.modifierFlags());
        }
        event.as_ptr()
    });
    // SAFETY: the monitor returns AppKit's event unchanged and lives for the app's lifetime.
    let monitor = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::FlagsChanged, &block)
    };
    std::mem::forget(monitor);
}

#[cfg(target_os = "macos")]
pub(crate) fn sync_command_hints(state: AppState, flags: objc2_app_kit::NSEventModifierFlags) {
    use objc2_app_kit::{NSApplication, NSEventModifierFlags};

    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return;
    };
    let held = flags.contains(NSEventModifierFlags::Command)
        && NSApplication::sharedApplication(mtm).keyWindow().is_some()
        && !crate::ui::menu::is_open();
    state.shortcut_modifier_changed(held);
}

fn environment(host: Option<String>) -> Rc<Environment> {
    let app = app().expect("window registry");
    if let Some(existing) = app.environments.borrow().get(&host) {
        return existing.clone();
    }
    let mut remote = crate::client_settings::Local::read().config.remote;
    if remote.host().is_some() && host.as_deref() != remote.host() {
        remote.command = None;
    }
    remote.host = host.clone();
    if host.is_some() {
        static AWAKE: std::sync::Once = std::sync::Once::new();
        AWAKE.call_once(crate::remote::stay_awake_for_the_host);
    }
    let (backend, events) = crate::start_engine(&remote);
    register_environment(&app, host, backend, events)
}

fn register_environment(
    app: &App,
    host: Option<String>,
    backend: Backend,
    events: std::sync::mpsc::Receiver<(WindowId, Event)>,
) -> Rc<Environment> {
    let scope = Scope::new();
    scope.enter(|| {
        let model = new_state(None);
        floem::reactive::Context::provide(model);
        floem::reactive::Context::provide(Rc::new(model));
        if let Some(host) = &host {
            model.place.set(crate::remote::Place::Host {
                host: host.clone(),
                home: Default::default(),
                data_root: Default::default(),
            });
            model.link.set(Some(crate::backend::EngineLink::Connecting {
                host: host.clone(),
            }));
        }
        let pictures = Rc::new(crate::review::images::Store::new(scope));
        let profiles = Rc::new(crate::ui::profile_card::Profiles::default());
        let link_previews = Rc::new(crate::ui::link_preview::LinkPreviews::default());
        scope.provide_context(pictures.clone());
        scope.provide_context(profiles.clone());
        scope.provide_context(link_previews.clone());
        let env = Rc::new(Environment {
            pictures,
            profiles,
            link_previews,
            scope,
            backend,
            model,
            host: host.clone(),
            engine_settings: RefCell::new(None),
            client_file_broken: Cell::new(false),
        });
        app.environments.borrow_mut().insert(host, env.clone());
        if env.host.is_some() {
            refresh_client_settings(&env);
        }
        // Drain backend events through a coalescing queue: one OS wakeup per
        // burst, zero cloning of `Event`, and one reactive batch per drain.
        let queue: Arc<Mutex<VecDeque<(WindowId, Event)>>> = Arc::new(Mutex::new(VecDeque::new()));
        let trigger = ExtSendTrigger::new();
        {
            let queue = Arc::clone(&queue);
            std::thread::Builder::new()
                .name("perch-event-pump".into())
                .spawn(move || {
                    while let Ok(item) = events.recv() {
                        let mut guard = queue.lock().unwrap_or_else(|e| e.into_inner());
                        let wake = guard.is_empty();
                        guard.push_back(item);
                        while let Ok(more) = events.try_recv() {
                            guard.push_back(more);
                        }
                        drop(guard);
                        if wake {
                            register_ext_trigger(trigger);
                        }
                    }
                })
                .expect("spawn event pump thread");
        }
        let weak = Rc::downgrade(&env);
        Effect::new(move |_| {
            trigger.track();
            let batch = {
                let mut guard = queue.lock().unwrap_or_else(|e| e.into_inner());
                std::mem::take(&mut *guard)
            };
            if batch.is_empty() {
                return;
            }
            if let Some(env) = weak.upgrade() {
                Effect::untrack(|| {
                    env.scope.enter(|| {
                        Effect::batch(|| {
                            for (window, event) in batch {
                                deliver(&env, window, event);
                            }
                        });
                    });
                });
            }
        });
        env
    })
}

fn for_state(state: AppState) -> Option<Rc<Environment>> {
    let host = state.place.try_get_untracked()?.host();
    app()?
        .environments
        .borrow()
        .get(&host)
        .filter(|env| env.model.place == state.place)
        .cloned()
}

/// Back, or forward, in the window that last had the keyboard.
fn travel_in_focused(back: bool) {
    let Some(app) = app() else {
        return;
    };
    let focused = app.focused.get();
    let to = app
        .windows
        .borrow()
        .iter()
        .find(|w| Some(w.raise) == focused)
        .cloned();
    if let Some(to) = to {
        crate::ui::history::travel(to.state, to.review, &to.backend, back);
    }
}

fn new_state(shared: Option<&AppState>) -> AppState {
    let state = AppState::new_shared(shared);
    let mut review = ReviewState::new().with_forges(state);
    review.agent = state.agent;
    state.review.set(Some(review));
    state
}

/// Every run ID currently open in `review.agent_output` across all windows
/// sharing `state`'s environment-wide `agent_run_events` store.
pub(crate) fn open_agent_outputs(state: AppState) -> Vec<String> {
    let target = state.agent_run_events.id();
    app()
        .map(|app| {
            app.windows
                .borrow()
                .iter()
                .filter(|w| w.state.agent_run_events.id() == target)
                .filter_map(|w| w.review.agent_output.try_get_untracked().flatten())
                .collect()
        })
        .unwrap_or_default()
}

fn deliver(app: &Environment, window: WindowId, mut event: Event) {
    // With the engine on a host, its Settings have this machine's own
    // tables put in, which the client reads and writes here.
    if let Event::Settings(file) = &mut event {
        if app.host.is_some() {
            // A host file that doesn't parse leaves the engine on what it
            // read last, so the page keeps showing that.
            if file.config.is_none() {
                file.config = app
                    .engine_settings
                    .borrow()
                    .as_ref()
                    .and_then(|last| last.config.clone());
            }
            app.engine_settings.replace(Some((**file).clone()));
            let local = crate::client_settings::Local::read_kept();
            app.client_file_broken.set(local.error.is_some());
            **file = crate::client_settings::merge((**file).clone(), &local);
        }
    }
    let local_settings = app.host.is_none() && matches!(event, Event::Settings(_));
    deliver_as_is(app, window, event);
    if local_settings {
        client_settings_written();
    }
}

fn environment_windows(env: &Environment) -> Vec<Window> {
    app()
        .map(|app| {
            app.windows
                .borrow()
                .iter()
                .filter(|w| std::ptr::eq(w.environment.as_ref(), env))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// Hand `event` to the windows as it is.
fn deliver_as_is(app: &Environment, window: WindowId, event: Event) {
    // Appearance, theme, code font size and keybindings are the whole
    // app's, so they are taken up once here rather than by each window's
    // state.
    if let Event::Settings(file) = &event {
        if let Some(config) = &file.config {
            app.model.settings_file.with_untracked(|previous| {
                if let Some(previous) = previous.as_ref().and_then(|f| f.config.as_ref()) {
                    app.pictures.permissions_changed(&previous.ui, &config.ui);
                }
            });
            crate::theme::choose(config.ui.appearance);
            crate::theme::set_theme(config.ui.theme);
            crate::theme::set_code_font_size(config.display.code_font_size);
            crate::keymap::take_up(&config.keybindings);
            crate::voice::configure(config.voice.clone());
        }
    }
    // A copy, so a window closing while the event is applied does not find
    // the list borrowed.
    let windows = environment_windows(app);
    // The worker's own, a poll's complaint say, is everybody's.
    if window != crate::backend::NO_WINDOW && event.for_one_window() {
        if let Some(to) = windows.iter().find(|w| w.id == window) {
            to.state.apply_with_review(event, to.review);
        }
        return;
    }
    // Events that mutate only environment-wide shared signals or caches are
    // applied once on `app.model` instead of cloned and replayed N + 1 times.
    if is_shared_env_event(&event) {
        if let Some(review) = app.model.review.get_untracked() {
            app.model.apply_with_review(event, review);
        }
        return;
    }
    for to in &windows {
        to.state.apply_with_review(event.clone(), to.review);
    }
    // A pending notification or Browse result checks the window's link
    // when it opens. Let the window hear that it is connected first.
    if let Event::Link(link) = &event {
        linked(app, link);
    }
    if let Some(review) = app.model.review.get_untracked() {
        app.model.apply_with_review(event, review);
    }
}

/// True when `event` only updates signals/caches shared directly from
/// `env.model` onto every window (never per-window or per-review state).
fn is_shared_env_event(event: &Event) -> bool {
    matches!(
        event,
        Event::Picture { .. }
            | Event::Profile { .. }
            | Event::GitHubPreview { .. }
            | Event::CodePreview { .. }
            | Event::Avatar { .. }
            | Event::Participants(_)
            | Event::Repos(_)
            | Event::TrustedServers(_)
            | Event::GithubHosts(_)
            | Event::AgentConfig(_)
            | Event::WorkApprovals(_)
            | Event::Usage(_)
            | Event::HostChecks(_)
            | Event::Settings(_)
            | Event::AgentRunEvents { .. }
    )
}

/// Tell every window `text`: for what the app did itself, away from the
/// engine, such as opening an editor on the engine's host.
pub fn notice(text: String) {
    if let Some(state) = focused_state() {
        state.complain(text);
    }
}

/// The client's own settings were written to this machine's file: every
/// window is shown the engine's Settings with them put in again. Before
/// the engine on a host has sent its own, this machine's alone, so the
/// host can be put right when it cannot be reached.
pub fn client_settings_written() {
    if let Some(app) = app() {
        let remote: Vec<_> = app
            .environments
            .borrow()
            .values()
            .filter(|env| env.host.is_some())
            .cloned()
            .collect();
        for env in remote {
            refresh_client_settings(&env);
        }
    }
}

fn reconnect_waiting_remotes() {
    let Some(app) = app() else {
        return;
    };
    let remote: Vec<_> = app
        .environments
        .borrow()
        .values()
        .filter(|env| env.host.is_some())
        .cloned()
        .collect();
    for env in remote {
        env.backend.reconnect_if_waiting();
    }
}

fn refresh_client_settings(app: &Environment) {
    let engine = app.engine_settings.borrow().clone();
    match engine {
        Some(engine) => deliver(
            app,
            crate::backend::NO_WINDOW,
            Event::Settings(Box::new(engine)),
        ),
        None => {
            let Some(path) = perch_core::config::config_path() else {
                return;
            };
            let local = crate::client_settings::Local::read_kept();
            app.client_file_broken.set(local.error.is_some());
            let file = crate::client_settings::alone(path, &local);
            deliver_as_is(
                app,
                crate::backend::NO_WINDOW,
                Event::Settings(Box::new(file)),
            );
        }
    }
}

/// Whether the engine's settings are known: always in process, and with
/// the engine on a host once it has sent them. Until then only the
/// client's own can be changed.
pub fn engine_settings_heard(state: AppState) -> bool {
    state.settings_file.with(|_| {
        for_state(state)
            .is_none_or(|env| env.host.is_none() || env.engine_settings.borrow().is_some())
    })
}

pub fn client_file_broken(state: AppState) -> bool {
    for_state(state).is_some_and(|env| env.client_file_broken.get())
}

/// How often this machine's config.toml is looked at for edits made
/// outside Perch, with the engine on a host: the engine watches its own.
const CLIENT_FILE_CHECK: Duration = Duration::from_secs(2);

/// Look at this machine's config.toml every [`CLIENT_FILE_CHECK`], and put
/// its tables in again when it has changed since `seen`.
fn watch_client_file(seen: Option<(Option<std::time::SystemTime>, u64)>) {
    floem::action::exec_after(CLIENT_FILE_CHECK, move |_| {
        let now = perch_core::config::config_path()
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|meta| (meta.modified().ok(), meta.len()));
        if now != seen {
            client_settings_written();
        }
        watch_client_file(now);
    });
}

/// How the connection to the engine on a host stands. Connected, its home
/// is what `~` means; connected again, or after a first try that failed,
/// each window opens its item again, as the engine has forgotten what the
/// windows had open, or never heard them ask. The engine has been told of
/// the windows and asked for everything by then.
fn linked(app: &Environment, link: &crate::backend::EngineLink) {
    let crate::backend::EngineLink::Up {
        host,
        welcome,
        again,
        ..
    } = link
    else {
        return;
    };
    app.model.place.update(|place| place.connected(welcome));
    if let (Some(host), Some(registry)) = (&app.host, self::app()) {
        if let Some(hosts) = &registry.hosts {
            hosts.remember(host);
        }
    }
    for window in environment_windows(app) {
        if !open_initial(&window) && *again {
            reopen_item(window.state, window.review, &window.backend, host);
        }
    }
    if *again {
        crate::review::images::ask_again();
    }
}

fn open_initial(window: &Window) -> bool {
    let Some(target) = window.state.initial_open.try_update(Option::take).flatten() else {
        return false;
    };
    match target {
        InitialOpen::Restore(item) => {
            let navigation = window.backend.open_item(&item);
            window
                .state
                .begin_item_review(window.review, "Reopening item", &item, navigation);
        }
        InitialOpen::Row(row) => row.open(
            window.state,
            window.review,
            &window.backend,
            crate::ui::ItemOpen::NewWindow,
        ),
    }
    true
}

/// Open again the item a window had open, or was opening. One showing is
/// read again under what shows, as an answer lands on an item opened
/// again while it shows, so nothing typed into it goes. One being opened
/// is the window's latest ask, and the one its progress card waits for.
/// Any other act the card waits for is said lost.
pub(crate) fn reopen_item(state: AppState, review: ReviewState, backend: &Backend, host: &str) {
    let showing = review
        .item
        .with_untracked(|item| item.as_ref().map(|item| item.id.clone()));
    let Some(item_id) = state.open_item.get_untracked().or_else(|| showing.clone()) else {
        state.drop_lost_open(host, true);
        return;
    };
    let navigation_id = backend.open_item(&item_id);
    if showing.as_deref() == Some(item_id.as_str()) {
        state.expect_item_navigation(&item_id, navigation_id);
        return;
    }
    state.begin_item_review(
        review,
        "Reconnected; reading the item again",
        &item_id,
        navigation_id,
    );
}

/// A window's state and backend handle, from inside its view function.
/// `settings` is the window it was opened from, whose layout it takes.
fn window(env: &Environment, settings: Option<AppState>) -> (AppState, ReviewState, Rc<Backend>) {
    let app = app().expect("window registry");
    // Share environment-wide signals before creating `ReviewState` so
    // `review.agent` and `review.forge_routing` capture the shared signals.
    let state = new_state(Some(&env.model));
    state.seed_from(&env.model, settings.as_ref().unwrap_or(&env.model));
    let review = state.review.get_untracked().unwrap();
    if app.open_box_on_open.replace(false) {
        crate::ui::open_box::show(state, None);
    }
    if app.settings_on_open.replace(false) {
        if let Some(section) = app.section_on_open.take() {
            state.settings.section.set(section);
        }
        crate::ui::settings::show(state, None);
    }
    if app.feedback_on_open.replace(false) {
        crate::ui::feedback::open(state, review, crate::feedback::FeedbackKind::Idea, None);
    }
    let backend = Rc::new(env.backend.open_window());
    if app.check_update_on_open.replace(false) {
        backend.check_for_update();
    }
    (state, review, backend)
}

/// The window's whole view: the app's, and what makes it one of several.
/// `frame` is where it was opened, from `config`.
fn view(start: WindowStart, frame: Rect, run_launch_hooks: bool) -> impl IntoView {
    let raise = Raise::new();
    let raise_id = raise.id;
    let saved_frame = Rc::new(Cell::new(frame));
    let window_frame = saved_frame.clone();
    let close_requested = Rc::new(Cell::new(false));
    let window_close = close_requested.clone();
    let destination = RwSignal::new(start.host);
    let full_screen = RwSignal::new(false);
    let initial = Cell::new(Some((start.from, start.target)));
    let content = floem::views::dyn_container(
        move || destination.get(),
        move |host| {
            let initial = initial.take();
            // A window that changes environment with Settings open stays
            // on Settings, on the section it showed.
            let settings = if initial.is_some() {
                None
            } else {
                let section = open_settings_section(raise_id);
                detach(raise_id);
                section
            };
            let env = environment(host);
            let from = initial
                .as_ref()
                .and_then(|(from, _)| *from)
                .filter(AppState::is_live);
            let (mut state, review, backend) = window(&env, from);
            state.full_screen = full_screen;
            floem::reactive::Context::provide(state);
            floem::reactive::Context::provide(Rc::new(state));
            floem::reactive::Context::provide(env.pictures.clone());
            floem::reactive::Context::provide(env.profiles.clone());
            floem::reactive::Context::provide(env.link_previews.clone());
            if let Some(app) = app() {
                let window = Window {
                    frame: window_frame.clone(),
                    close_requested: window_close.clone(),
                    id: backend.window(),
                    state,
                    review,
                    raise: raise_id,
                    backend: backend.clone(),
                    environment: env,
                    destination,
                };
                app.windows.borrow_mut().push(window.clone());
                if let Some((_, target)) = initial {
                    state.initial_open.set(target);
                    if run_launch_hooks {
                        crate::launch_hooks(state, review, backend.clone());
                    }
                }
                if window.environment.host.is_none()
                    || matches!(
                        state.link.get_untracked(),
                        Some(crate::backend::EngineLink::Up { .. })
                    )
                {
                    open_initial(&window);
                }
                let item = floem::reactive::Memo::new(move |_| window.session_item());
                Effect::new(move |_| {
                    item.track();
                    Effect::untrack(save_windows);
                });
            }
            if let Some(section) = settings {
                state.settings.section.set(section);
                crate::ui::settings::show(state, None);
            }
            crate::ui::app_view(state, review, backend).into_any()
        },
    )
    .style(|s| s.size_full());
    // Where the window is, kept as it moves and resizes, and written once
    // it has stopped.
    let frame = Rc::new(Cell::new(frame));
    let timer = Rc::new(Cell::new(None::<TimerToken>));
    let close_timer = timer.clone();
    let remember = {
        move |at: Rect| {
            if let Some(timer) = timer.take() {
                timer.cancel();
            }
            let saved_frame = saved_frame.clone();
            timer.set(Some(floem::action::exec_after(SAVE_AFTER, move |_| {
                // A full-screen window is the screen's size; the next one
                // should open at the size it came out of full screen to.
                if !can_save_frame(raise_id) {
                    return;
                }
                saved_frame.set(at);
                save_windows();
                LEFT_AT.set(Some(at));
                let home = perch_core::config::perch_home();
                if let Err(error) = write_frame(&home, at) {
                    tracing::warn!(%error, "could not keep where the window is");
                }
            })));
        }
    };
    let (resized, moved) = (frame.clone(), frame);
    let remember_size = remember.clone();
    let full_screen_watch = Rc::new(RefCell::new(None::<FullScreenWatch>));
    let init_watch = full_screen_watch.clone();
    let init_watch_timer = Rc::new(Cell::new(Some(floem::action::exec_after(
        Duration::ZERO,
        move |_| {
            sync_traffic_lights(raise_id, full_screen, &init_watch);
        },
    ))));
    let focus_watch = full_screen_watch.clone();
    Stack::new((content, raise.style(|s| s.absolute())))
        .style(|s| s.size_full())
        .window_title(move || {
            destination
                .get()
                .map_or_else(|| "Perch".into(), |h| format!("Perch — {h}"))
        })
        .window_scale(crate::theme::zoom)
        .on_event_cont(
            floem::event::listener::WindowResized,
            move |_, size: &Size| {
                let at = Rect::from_origin_size(resized.get().origin(), *size);
                resized.set(at);
                remember_size(at);
            },
        )
        .on_event_cont(floem::event::listener::WindowMoved, move |_, to: &Point| {
            let at = Rect::from_origin_size(*to, moved.get().size());
            moved.set(at);
            remember(at);
        })
        // Sent as the window opens and whenever macOS switches between light
        // and dark, which `[ui] appearance` can overrule.
        .on_event_cont(
            floem::event::listener::ThemeChanged,
            |_, theme: &floem::window::Theme| {
                crate::theme::system_appearance((*theme).into());
            },
        )
        .on_event_cont(floem::event::listener::WindowGainedFocus, move |_, _| {
            if let Some(app) = app() {
                app.focused.set(Some(raise_id));
                save_windows();
            }
            sync_traffic_lights(raise_id, full_screen, &focus_watch);
        })
        .on_event_cont(floem::event::listener::WindowCloseRequested, {
            let requested = close_requested.clone();
            move |_, _| requested.set(true)
        })
        .on_event_cont(floem::event::listener::WindowClosed, move |_, _| {
            if let Some(timer) = close_timer.take() {
                timer.cancel();
            }
            if let Some(timer) = init_watch_timer.take() {
                timer.cancel();
            }
            full_screen_watch.borrow_mut().take();
            // Its signals are still here, until the window's scope goes.
            if let Some(window) = raise_id.window_id() {
                crate::ui::menu::window_closed(window);
                crate::review::apply_suggestion::window_closed(window);
                crate::voice::window_closed(window);
                crate::review::markdown_toolbar::window_closed(window);
                crate::review::conversation_find::window_closed(window);
                crate::review::diagram::window_closed(window);
                crate::ui::profile_card::window_closed(window);
                crate::ui::link_preview::window_closed(window);
            }
            if close_requested.get() {
                save_windows();
            } else {
                // AppKit destroys windows one by one during Quit, without asking
                // them to close. Keep the snapshot from before the first one goes.
                quitting();
            }
            detach(raise_id);
            save_windows();
        })
}

pub fn close_window(id: floem::window::WindowId) {
    // Cmd-W directly closes the empty window, bypassing WindowCloseRequested.
    if let Some(app) = app() {
        if let Some(window) = app
            .windows
            .borrow()
            .iter()
            .find(|w| w.raise.window_id() == Some(id))
        {
            window.close_requested.set(true);
        }
    }
    floem::close_window(id);
}

fn detach(raise: floem::ViewId) {
    let Some(app) = app() else { return };
    let mut windows = app.windows.borrow_mut();
    let Some(index) = windows.iter().position(|w| w.raise == raise) else {
        return;
    };
    let window = windows.remove(index);
    drop(windows);
    window.state.settings.window_closed();
    window.backend.close_window();
    let env = window.environment;
    if env.host.is_some() && environment_windows(&env).is_empty() {
        app.environments.borrow_mut().remove(&env.host);
        env.backend.disconnect_remote();
        // Floem builds the replacement before running the old view’s cleanup.
        floem::action::exec_after(Duration::ZERO, move |_| env.scope.dispose());
    }
}

/// The section Settings shows in the window `raise` brings forward, while
/// Settings is open there.
fn open_settings_section(raise: floem::ViewId) -> Option<crate::ui::settings::Section> {
    let app = app()?;
    let windows = app.windows.borrow();
    let settings = windows.iter().find(|w| w.raise == raise)?.state.settings;
    settings
        .open
        .try_get_untracked()
        .filter(|open| *open)
        .and_then(|_| settings.section.try_get_untracked())
}

/// An environment a window can be in, as the menu at the drawer's foot
/// lists it.
pub struct EnvironmentChoice {
    /// The SSH host, or none for this machine.
    pub host: Option<String>,
    /// Whether it is the asking window's.
    pub current: bool,
    /// Who is signed in to GitHub there, known while its engine runs:
    /// a host's while a window has it open, this machine's from its first
    /// window on.
    pub login: Option<String>,
    /// Whether the reader can take it out of the menu: a host no window
    /// has open.
    pub forgettable: bool,
}

/// The environments the window of `state` can be in: this machine, then
/// the hosts windows have connected to, then any other a window has open.
pub fn environments(state: AppState) -> Vec<EnvironmentChoice> {
    let login = |state: AppState| {
        state
            .current_viewer()
            .map(|v| v.0)
            .filter(|login| !login.is_empty())
    };
    let current = state.place.get_untracked().host();
    let app = app();
    // Each environment a window has open, and who is signed in there.
    let mut open: std::collections::HashMap<Option<String>, Option<String>> = app
        .iter()
        .flat_map(|app| {
            let environments = app.environments.borrow();
            environments
                .iter()
                .map(|(host, env)| (host.clone(), login(env.model)))
                .collect::<Vec<_>>()
        })
        .collect();
    open.insert(current.clone(), login(state));
    let mut hosts = app
        .as_ref()
        .and_then(|app| app.hosts.as_ref())
        .map(Hosts::list)
        .unwrap_or_default();
    let mut others: Vec<String> = open
        .keys()
        .flatten()
        .filter(|host| !hosts.contains(host))
        .cloned()
        .collect();
    others.sort();
    hosts.extend(others);
    std::iter::once(None)
        .chain(hosts.into_iter().map(Some))
        .map(|host| EnvironmentChoice {
            current: host == current,
            login: open.get(&host).cloned().flatten(),
            forgettable: host.is_some() && !open.contains_key(&host),
            host,
        })
        .collect()
}

/// The badge uses the machine alone when it identifies the connection.
pub fn host_tag(host: &str) -> String {
    app()
        .and_then(|app| app.hosts.as_ref().map(|hosts| hosts.tag(host)))
        .unwrap_or_else(|| hosts::machine(host))
}

/// Take `host` out of the environments the menu lists, unless a window
/// has it open. A menu can have been up since before another window
/// opened the host, and still offer to: it is put away then, having
/// already taken the row out, so the next one lists the host again.
pub fn forget_host(host: &str) {
    let Some(app) = app() else { return };
    let open = app
        .environments
        .borrow()
        .contains_key(&Some(host.to_owned()));
    if open {
        crate::ui::menu::close();
    } else if let Some(hosts) = &app.hosts {
        hosts.forget(host);
    }
}

/// Move the window of `state` to the engine on `host`, or with none to
/// this machine's. Settings stays open when it was.
pub fn switch_environment(state: AppState, host: Option<String>) {
    if let Some(app) = app() {
        let window = app
            .windows
            .borrow()
            .iter()
            .find(|w| w.state.settings.open == state.settings.open)
            .cloned();
        if let Some(w) = window.filter(|w| w.environment.host != host) {
            w.destination.set(host);
        }
    }
}

/// Open a new window, laid out as `from` is.
pub fn open(from: Option<AppState>) {
    let mut start = from.map_or_else(last_window, |from| WindowStart::new(from, None));
    start.target = None;
    open_window(start);
}

pub(crate) fn open_row(from: AppState, row: Row) {
    open_window(WindowStart::new(from, Some(row)));
}

fn last_window() -> WindowStart {
    app()
        .and_then(|app| app.session.as_ref()?.last.borrow().last().cloned())
        .map(WindowStart::from)
        .unwrap_or_default()
}

fn open_window(start: WindowStart) {
    let (config, frame) = config(start.frame.as_deref());
    floem::new_window(move |_| view(start, frame, false), Some(config));
}

/// New Window, from the File menu: laid out as the window in front, or
/// as the first window was with none left.
pub fn open_new() {
    open(focused_state());
}

/// Send Feedback… from the Help menu: the focused window's dropdown,
/// as an Idea unless a draft is there. With no window, one opens with it.
#[cfg(any(target_os = "macos", test))]
pub fn show_feedback() {
    let Some(app) = app() else {
        return;
    };
    let focused = app.focused.get();
    let window = {
        let windows = app.windows.borrow();
        windows
            .iter()
            .find(|w| Some(w.raise) == focused)
            .or(windows.first())
            .cloned()
    };
    match window {
        Some(window) => crate::ui::feedback::open(
            window.state,
            window.review,
            crate::feedback::FeedbackKind::Idea,
            None,
        ),
        None => {
            app.feedback_on_open.set(true);
            open(None);
        }
    }
}

/// Check for Updates… from the Perch menu: look now, and say what was
/// found in the focused window. With no window, one opens to say it.
#[cfg(target_os = "macos")]
pub fn check_for_update() {
    let Some(app) = app() else {
        return;
    };
    let focused = app.focused.get();
    let window = {
        let windows = app.windows.borrow();
        windows
            .iter()
            .find(|w| Some(w.raise) == focused)
            .or(windows.first())
            .cloned()
    };
    match window {
        Some(window) => window.backend.check_for_update(),
        None => {
            app.check_update_on_open.set(true);
            open(None);
        }
    }
}

/// How long Perch is up before it asks for a star: long enough to have
/// read something, and well past the busy start.
const STAR_ASK_AFTER: Duration = Duration::from_secs(3 * 60);

/// Perch has been up a while: have the backend ask for a star, in the
/// focused window, if it never has. With no window open it waits for one.
fn star_due() {
    let Some(app) = app() else {
        return;
    };
    let focused = app.focused.get();
    let window = {
        let windows = app.windows.borrow();
        windows
            .iter()
            .find(|w| Some(w.raise) == focused)
            .or(windows.first())
            .cloned()
    };
    match window {
        Some(window) => window.backend.star_due(),
        None => _ = floem::action::exec_after(Duration::from_secs(60), |_| star_due()),
    }
}

/// Star Perch on GitHub, from the Help menu: its page, in the browser.
#[cfg(any(target_os = "macos", test))]
pub fn star_on_github() {
    crate::ui::widgets::open_in_browser(crate::feedback::REPO_URL);
}

/// Each screen's size and backing scale, and the key window's size, for
/// a bug report: a drawing fault often belongs to one scale.
pub fn display_facts() -> Vec<String> {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::{NSApplication, NSScreen};
        let Some(mtm) = objc2::MainThreadMarker::new() else {
            return Vec::new();
        };
        let mut lines: Vec<String> = NSScreen::screens(mtm)
            .iter()
            .enumerate()
            .map(|(i, screen)| {
                let frame = screen.frame();
                format!(
                    "Screen {}: {}x{} points at {}x",
                    i + 1,
                    frame.size.width.round(),
                    frame.size.height.round(),
                    screen.backingScaleFactor()
                )
            })
            .collect();
        if let Some(window) = NSApplication::sharedApplication(mtm).keyWindow() {
            let frame = window.frame();
            lines.push(format!(
                "Window: {}x{} points",
                frame.size.width.round(),
                frame.size.height.round()
            ));
        }
        lines
    }
    #[cfg(not(target_os = "macos"))]
    Vec::new()
}

/// Open…, from the File menu: the box in the window that last had the
/// keyboard, or in a new one with none left.
#[cfg(any(target_os = "macos", test))]
pub fn show_open_box() {
    let Some(app) = app() else {
        return;
    };
    let focused = app.focused.get();
    let window = {
        let windows = app.windows.borrow();
        windows
            .iter()
            .find(|w| Some(w.raise) == focused)
            .or(windows.first())
            .cloned()
    };
    match window {
        Some(window) => crate::ui::open_box::show(window.state, None),
        None => {
            app.open_box_on_open.set(true);
            open(None);
        }
    }
}

/// Settings…, from the Perch menu: Settings over the window that last
/// had the keyboard, or a new window on Settings when none is open.
#[cfg(target_os = "macos")]
pub fn show_settings() {
    show_settings_at(None);
}

/// Settings as `show_settings` opens it, on `section` when there is one,
/// as the menu bar's Add Repository… and Keyboard Shortcuts open it.
#[cfg(any(target_os = "macos", test))]
pub fn show_settings_at(section: Option<crate::ui::settings::Section>) {
    let Some(app) = app() else {
        return;
    };
    match focused_state() {
        Some(state) => {
            if let Some(section) = section {
                crate::ui::settings::show_section(state, section);
            }
            crate::ui::settings::show(state, None);
        }
        None => {
            app.settings_on_open.set(true);
            app.section_on_open.set(section);
            open(None);
        }
    }
}

/// Open a pull request's or an issue's link in the window that last had
/// the keyboard, which is the one it was clicked in. Whether it was one:
/// anything else, or a link with no window to open it, is the browser's.
pub fn open_link(url: &str) -> bool {
    link_window()
        .is_some_and(|window| crate::ui::open_box::open_link(window.state, &window.backend, url))
}

/// Whether [`open_link`] would open `url` here rather than leave it for
/// the browser.
pub fn opens_link(url: &str) -> bool {
    link_window().is_some_and(|window| crate::ui::open_box::opens_here(window.state, url))
}

/// The window that last had the keyboard, or the first, which opens a
/// link to a pull request or an issue.
fn link_window() -> Option<Window> {
    let app = app()?;
    let focused = app.focused.get();
    let windows = app.windows.borrow();
    windows
        .iter()
        .find(|w| Some(w.raise) == focused)
        .or(windows.first())
        .cloned()
}

/// Download a picture a comment shows, for every window.
pub fn want_picture(url: &str, item: Option<&str>) {
    let state = floem::reactive::Context::get::<AppState>();
    let env = state.and_then(for_state).or_else(|| {
        let store = floem::reactive::Context::get::<Rc<crate::review::images::Store>>()?;
        app()?
            .environments
            .borrow()
            .values()
            .find(|e| Rc::ptr_eq(&e.pictures, &store))
            .cloned()
    });
    let Some(env) = env else {
        return;
    };
    if let Some(item) = item {
        if let Some(window) = environment_windows(&env)
            .into_iter()
            .find(|w| w.state.open_item.get_untracked().as_deref() == Some(item))
        {
            window.backend.want_picture_for(url, Some(item));
        }
    } else {
        env.backend.want_picture(url);
    }
}

/// Ask GitHub who a login is, for every window.
pub fn want_profile(
    state: Option<AppState>,
    login: &str,
    repo: Option<perch_core::RepoKey>,
    key: String,
) {
    if let Some(app) = state.and_then(for_state) {
        app.backend.want_profile(login, repo, key);
    }
}

/// Ask GitHub for a hover preview of a link, for every window.
pub fn want_github_preview(
    state: Option<AppState>,
    key: String,
    target: perch_forge::preview::Target,
) {
    if let Some(app) = state.and_then(for_state) {
        app.backend.want_github_preview(key, target);
    }
}

/// Ask the engine holding `review`'s window for a short code snippet for
/// a hovered code link.
#[allow(clippy::too_many_arguments)]
pub fn want_code_preview(
    review: ReviewState,
    key: String,
    item_id: String,
    path: String,
    outside: Option<String>,
    line: Option<usize>,
    end_line: Option<usize>,
    base: bool,
) {
    let Some(app) = app() else {
        return;
    };
    let backend = app
        .windows
        .borrow()
        .iter()
        .find(|w| w.review.item == review.item)
        .map(|w| w.backend.clone());
    if let Some(backend) = backend {
        backend.want_code_preview(key, item_id, path, outside, line, end_line, base);
    }
}

/// The window that last had the keyboard, as the menu bar acts on it.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone)]
pub struct Focused {
    pub state: AppState,
    pub review: ReviewState,
    pub backend: Rc<Backend>,
    /// The root of the window's views, whose handlers hear its keys.
    pub root: floem::ViewId,
}

/// The window that last had the keyboard, or the first one open; none
/// with none open.
#[cfg(target_os = "macos")]
pub fn focused_window() -> Option<Focused> {
    let app = app()?;
    let focused = app.focused.get();
    let windows = app.windows.borrow();
    let w = windows
        .iter()
        .find(|w| Some(w.raise) == focused)
        .or(windows.first())?;
    Some(Focused {
        state: w.state,
        review: w.review,
        backend: w.backend.clone(),
        root: w.state.root.get_untracked()?,
    })
}

/// The window that last had the keyboard: the one the pointer is in.
pub fn focused_state() -> Option<AppState> {
    let app = app()?;
    let focused = app.focused.get();
    let windows = app.windows.borrow();
    windows
        .iter()
        .find(|w| Some(w.raise) == focused)
        .or(windows.first())
        .map(|w| w.state)
}

/// A click on the Dock icon opens a window when none is left. A minimized
/// one macOS brings back itself.
pub fn reopen() {
    if app().is_some_and(|app| app.windows.borrow().is_empty()) {
        open_window(last_window());
    }
}

/// Bring to the front the window, other than `asking`, that has `item_id`
/// open. Whether there was one.
pub fn raise_holding(state: AppState, item_id: &str, asking: WindowId) -> bool {
    let Some(app) = app() else {
        return false;
    };
    let holding = app
        .windows
        .borrow()
        .iter()
        .find(|w| w.state.place == state.place && w.id != asking && w.review.is_item(item_id))
        .cloned();
    match holding {
        Some(window) => {
            window.raise.update_state(());
            true
        }
        None => false,
    }
}

/// A new window's config, and the frame it opens at. Off macOS the frame's
/// origin is no position: Perch can't see the screens there to check one
/// against, so the window manager, which can, places the window.
fn config(saved: Option<&str>) -> (WindowConfig, Rect) {
    let frame = saved
        .and_then(parse_frame)
        .map(|r| {
            if cfg!(target_os = "macos") {
                fit(r, &screens())
            } else {
                Rect::from_origin_size(
                    Point::ZERO,
                    Size::new(
                        r.width().max(MIN_SIZE.width),
                        r.height().max(MIN_SIZE.height),
                    ),
                )
            }
        })
        .unwrap_or_else(placement);
    let config = WindowConfig::default();
    let config = match position(frame) {
        Some(at) => config.position(at),
        None => config,
    };
    let config = config
        .size(frame.size())
        .min_size(MIN_SIZE)
        .title("Perch")
        .app_id(crate::desktop_entry::APP_ID)
        .with_mac_os_config(|mac| {
            // No title bar: the content runs to the top of the window and
            // the app draws its own strip, with the traffic lights sitting
            // in it.
            //
            // The offset is absolute. floem pins the red button's left edge
            // here and places each next one 6px after the previous, at
            // macOS's 14pt width, so the three span 54px. The Codex-shaped
            // navigation leaves 16px at the window edge and centres the
            // lights in its 56px title strip, both zoomed.
            let bar = crate::theme::WindowedTitlebar::new(crate::theme::zoom());
            mac.full_size_content_view(true)
                .transparent_title_bar(true)
                .hide_title(true)
                .traffic_lights_offset(bar.traffic_lights_offset())
        });
    (config, frame)
}

/// Where `config` places a window opening at `frame`: there on macOS,
/// and nowhere of Perch's choosing elsewhere.
fn position(frame: Rect) -> Option<Point> {
    cfg!(target_os = "macos").then(|| frame.origin())
}

/// Where a new window goes. Down and to the right of the key window, at
/// its size, as macOS cascades a document's windows, so a new one does
/// not land square on the last. With none open, where the last one was
/// left; the first time, the middle of the main screen.
///
/// Off macOS only the size counts, the last window's or the default: with
/// no screens to fit a frame to, every window had opened in the corner.
fn placement() -> Rect {
    if !cfg!(target_os = "macos") {
        let size = LEFT_AT.get().map_or(DEFAULT_SIZE, |frame| frame.size());
        let size = Size::new(
            size.width.max(MIN_SIZE.width),
            size.height.max(MIN_SIZE.height),
        );
        return Rect::from_origin_size(Point::ZERO, size);
    }
    let screens = screens();
    match key_window_frame()
        .map(|key| key + Vec2::new(STEP, STEP))
        .or(LEFT_AT.get())
    {
        Some(frame) => fit(frame, &screens),
        None => centred(DEFAULT_SIZE, &screens),
    }
}

/// `frame`, kept on the screen its top is on and no bigger than it. One
/// whose top is on no screen, left on a display since unplugged say, could
/// not be dragged back, and goes to the middle of the main screen.
fn fit(frame: Rect, screens: &[Rect]) -> Rect {
    let strip = Rect::new(frame.x0, frame.y0, frame.x1, frame.y0 + DRAG_STRIP);
    let on = screens.iter().find(|screen| {
        let overlap = screen.intersect(strip);
        overlap.width() >= 100.0 && overlap.height() >= DRAG_STRIP / 2.0
    });
    let Some(screen) = on else {
        return centred(frame.size(), screens);
    };
    let size = Size::new(
        frame.width().min(screen.width()).max(MIN_SIZE.width),
        frame.height().min(screen.height()).max(MIN_SIZE.height),
    );
    let x = frame.x0.min(screen.x1 - size.width).max(screen.x0);
    let y = frame.y0.min(screen.y1 - size.height).max(screen.y0);
    Rect::from_origin_size((x, y), size)
}

fn centred(size: Size, screens: &[Rect]) -> Rect {
    let Some(main) = screens.first() else {
        return Rect::from_origin_size(Point::ZERO, size);
    };
    let size = Size::new(
        size.width.min(main.width()).max(MIN_SIZE.width),
        size.height.min(main.height()).max(MIN_SIZE.height),
    );
    let x = (main.x0 + ((main.width() - size.width) / 2.0).max(0.0)).round();
    let y = (main.y0 + ((main.height() - size.height) / 2.0).max(0.0)).round();
    Rect::from_origin_size((x, y), size)
}

/// The key window's frame, top-left from the top of the main screen,
/// which is what floem takes.
#[cfg(target_os = "macos")]
fn key_window_frame() -> Option<Rect> {
    use objc2_app_kit::NSApplication;
    let mtm = objc2::MainThreadMarker::new()?;
    let app = NSApplication::sharedApplication(mtm);
    // Perch's frontmost when another app is active.
    let key = app
        .keyWindow()
        .or_else(|| app.orderedWindows().firstObject())?;
    Some(flipped(key.frame(), main_screen_height(mtm)?))
}

#[cfg(target_os = "macos")]
fn can_save_frame(view: floem::ViewId) -> bool {
    use floem::window::WindowIdExt;
    use objc2_app_kit::{NSView, NSWindowStyleMask};
    use raw_window_handle::RawWindowHandle;

    view.window_id()
        .and_then(|id| {
            id.with_window_handle(|handle| {
                let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
                    return false;
                };
                // The borrowed handle keeps its NSView valid for this callback on the UI thread.
                let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
                view.window().is_some_and(|window| {
                    !window.styleMask().contains(NSWindowStyleMask::FullScreen)
                })
            })
        })
        .unwrap_or(false)
}

/// Each screen's room for windows, less the menu bar and the Dock, top-left
/// from the top of the main screen. The main screen first.
#[cfg(target_os = "macos")]
fn screens() -> Vec<Rect> {
    use objc2_app_kit::NSScreen;
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return Vec::new();
    };
    let Some(height) = main_screen_height(mtm) else {
        return Vec::new();
    };
    NSScreen::screens(mtm)
        .iter()
        .map(|screen| flipped(screen.visibleFrame(), height))
        .collect()
}

#[cfg(target_os = "macos")]
fn main_screen_height(mtm: objc2::MainThreadMarker) -> Option<f64> {
    Some(
        objc2_app_kit::NSScreen::screens(mtm)
            .firstObject()?
            .frame()
            .size
            .height,
    )
}

/// An AppKit rect, whose origin is its bottom-left from the bottom of the
/// main screen, as floem's: top-left, from the top.
#[cfg(target_os = "macos")]
fn flipped(rect: objc2_foundation::NSRect, main_height: f64) -> Rect {
    let top = main_height - (rect.origin.y + rect.size.height);
    Rect::from_origin_size((rect.origin.x, top), (rect.size.width, rect.size.height))
}

#[cfg(not(target_os = "macos"))]
fn key_window_frame() -> Option<Rect> {
    None
}

#[cfg(not(target_os = "macos"))]
fn can_save_frame(_view: floem::ViewId) -> bool {
    true
}

/// Keeps one window's traffic lights and top-bar lane in sync with AppKit.
///
/// floem pins the traffic lights with Auto Layout constraints on
/// `NSTitlebarView` for Perch's 56pt windowed strip. In native full screen,
/// AppKit moves that view into a shorter, opaque title bar that slides down
/// beneath the menu bar. Give it back its native height before the move.
#[cfg(target_os = "macos")]
struct FullScreenWatch {
    observers: Vec<
        objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>,
    >,
    transition_started: Rc<Cell<Option<std::time::Instant>>>,
}

#[cfg(target_os = "macos")]
impl FullScreenWatch {
    fn in_transition(started: &Cell<Option<std::time::Instant>>) -> bool {
        started
            .get()
            .is_some_and(|at| at.elapsed() < Duration::from_secs(2))
    }

    fn install(window: &objc2_app_kit::NSWindow, full_screen: RwSignal<bool>) -> Self {
        use std::ptr::NonNull;

        use block2::RcBlock;
        use objc2::runtime::AnyObject;
        use objc2_app_kit::{
            NSWindow, NSWindowDidEnterFullScreenNotification,
            NSWindowDidExitFullScreenNotification, NSWindowDidResizeNotification,
            NSWindowStyleMask, NSWindowWillEnterFullScreenNotification,
            NSWindowWillExitFullScreenNotification,
        };
        use objc2_foundation::{NSNotification, NSNotificationCenter, NSNotificationName};

        let center = NSNotificationCenter::defaultCenter();
        let transition_started = Rc::new(Cell::new(None));
        let window_obj: &AnyObject = window;

        let observe = |name: &'static NSNotificationName, handler: Box<dyn Fn(&NSWindow)>| {
            let block = RcBlock::new(move |note: NonNull<NSNotification>| {
                if objc2::MainThreadMarker::new().is_none() {
                    return;
                }
                // SAFETY: AppKit posts window resize and full-screen notifications
                // synchronously on the main thread with a live notification.
                let Some(window) = (unsafe { note.as_ref() })
                    .object()
                    .and_then(|obj| obj.downcast::<NSWindow>().ok())
                else {
                    return;
                };
                handler(&window);
            });
            // SAFETY: scoped to `window_obj`, main-thread NSWindow notifications,
            // and unregistered in `Drop` when the window closes.
            unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(name),
                    Some(window_obj),
                    None,
                    &block,
                )
            }
        };

        let will_enter = {
            let transition = transition_started.clone();
            // Capture this before the first windowed layout. Only the height
            // survives a resize, and AppKit can replace the views themselves.
            let native_height = traffic_light_container(window)
                .map(|container| container.frame().size.height)
                .filter(|height| *height > 0.0)
                .unwrap_or(crate::theme::NATIVE_TITLEBAR_HEIGHT);
            observe(
                unsafe { NSWindowWillEnterFullScreenNotification },
                Box::new(move |window| {
                    transition.set(Some(std::time::Instant::now()));
                    set_full_screen(full_screen, true);
                    resize_titlebar(window, native_height);
                    apply_traffic_lights(window, true);
                }),
            )
        };
        let did_enter = {
            let transition = transition_started.clone();
            observe(
                unsafe { NSWindowDidEnterFullScreenNotification },
                Box::new(move |window| {
                    transition.set(None);
                    set_full_screen(full_screen, true);
                    apply_traffic_lights(window, true);
                }),
            )
        };
        let will_exit = {
            let transition = transition_started.clone();
            observe(
                unsafe { NSWindowWillExitFullScreenNotification },
                Box::new(move |_| {
                    transition.set(Some(std::time::Instant::now()));
                    set_full_screen(full_screen, false);
                }),
            )
        };
        let did_exit = {
            let transition = transition_started.clone();
            observe(
                unsafe { NSWindowDidExitFullScreenNotification },
                Box::new(move |window| {
                    transition.set(None);
                    set_full_screen(full_screen, false);
                    apply_traffic_lights(window, false);
                }),
            )
        };

        let resized = {
            let transition = transition_started.clone();
            observe(
                unsafe { NSWindowDidResizeNotification },
                Box::new(move |window| {
                    // AppKit resets the container's frame during live resize.
                    if !Self::in_transition(&transition)
                        && !window.styleMask().contains(NSWindowStyleMask::FullScreen)
                    {
                        apply_traffic_lights(window, false);
                    }
                }),
            )
        };

        Self {
            observers: vec![will_enter, did_enter, will_exit, did_exit, resized],
            transition_started,
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for FullScreenWatch {
    fn drop(&mut self) {
        if objc2::MainThreadMarker::new().is_none() {
            return;
        }
        let center = objc2_foundation::NSNotificationCenter::defaultCenter();
        for observer in self.observers.drain(..) {
            // SAFETY: each token was returned by `center` and is removed once here.
            unsafe {
                let raw: &objc2::runtime::AnyObject =
                    &*objc2::rc::Retained::as_ptr(&observer).cast();
                center.removeObserver(raw);
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
struct FullScreenWatch;

#[cfg(target_os = "macos")]
fn set_full_screen(signal: RwSignal<bool>, value: bool) {
    if signal.try_get_untracked().is_some_and(|now| now != value) {
        signal.set(value);
    }
}

/// A window opened from the Dock can become key before floem's constraints
/// take effect. Refresh tracking on focus and again on the first event loop
/// turn, regardless of which one installed the observers.
#[cfg(target_os = "macos")]
fn sync_traffic_lights(
    view: floem::ViewId,
    full_screen: RwSignal<bool>,
    watch: &RefCell<Option<FullScreenWatch>>,
) {
    if watch
        .borrow()
        .as_ref()
        .is_some_and(|watch| FullScreenWatch::in_transition(&watch.transition_started))
    {
        return;
    }
    use floem::window::WindowIdExt;
    use objc2_app_kit::{NSView, NSWindowStyleMask};
    use raw_window_handle::RawWindowHandle;

    let Some(id) = view.window_id() else { return };
    id.with_window_handle(|handle| {
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return;
        };
        // The borrowed handle keeps its NSView valid for this callback on the UI thread.
        let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
        let Some(window) = view.window() else { return };
        watch
            .borrow_mut()
            .get_or_insert_with(|| FullScreenWatch::install(&window, full_screen));
        let is_full = window.styleMask().contains(NSWindowStyleMask::FullScreen);
        set_full_screen(full_screen, is_full);
        apply_traffic_lights(&window, is_full);
    });
}

#[cfg(target_os = "macos")]
fn traffic_light_container(
    window: &objc2_app_kit::NSWindow,
) -> Option<objc2::rc::Retained<objc2_app_kit::NSView>> {
    let close = window.standardWindowButton(objc2_app_kit::NSWindowButton::CloseButton)?;
    // SAFETY: the live window owns the button and its ancestors on the UI thread.
    unsafe { close.superview()?.superview() }
}

/// The container's frame is in its parent's coordinates. Anchor it to
/// the current top edge even when AppKit has reset its position on resize.
#[cfg(any(target_os = "macos", test))]
fn titlebar_y(parent: std::ops::Range<f64>, flipped: bool, height: f64) -> f64 {
    if flipped {
        parent.start
    } else {
        parent.end - height
    }
}

/// The buttons can draw outside the native title bar, but AppKit still
/// tracks the pointer in that bar's geometry. Fit it to the whole strip.
#[cfg(target_os = "macos")]
fn resize_titlebar(window: &objc2_app_kit::NSWindow, height: f64) {
    let Some(container) = traffic_light_container(window) else {
        return;
    };
    // SAFETY: the window owns these views on the UI thread. If the container
    // is missing and we reached the root frame view, leave it alone.
    let Some(parent) = (unsafe { container.superview() }) else {
        return;
    };
    let bounds = parent.bounds();
    let y = titlebar_y(
        bounds.origin.y..bounds.origin.y + bounds.size.height,
        parent.isFlipped(),
        height,
    );
    let mut frame = container.frame();
    if frame.size.height != height || frame.origin.y != y {
        frame.origin.y = y;
        frame.size.height = height;
        container.setFrame(frame);
        container.layoutSubtreeIfNeeded();
    }
}

#[cfg(target_os = "macos")]
fn apply_traffic_lights(window: &objc2_app_kit::NSWindow, full_screen: bool) {
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSLayoutAttribute, NSLayoutConstraint, NSLayoutRelation, NSWindowButton};

    let windowed = crate::theme::WindowedTitlebar::new(crate::theme::zoom());
    if !full_screen {
        resize_titlebar(window, windowed.height);
    }
    let Some(close) = window.standardWindowButton(NSWindowButton::CloseButton) else {
        return;
    };
    let Some(bar) = (unsafe { close.superview() }) else {
        return;
    };
    let (leading, top) = if full_screen {
        crate::theme::full_screen_traffic_lights_offset(bar.bounds().size.height)
    } else {
        windowed.traffic_lights_offset()
    };

    let close_ptr = std::ptr::from_ref(&*close).cast::<AnyObject>();
    let bar_ptr = std::ptr::from_ref(&*bar).cast::<AnyObject>();
    let mut has_leading = false;
    let mut has_top = false;
    let mut changed = false;

    let constraints = bar.constraints();
    for i in 0..constraints.count() {
        let constraint = constraints.objectAtIndex(i);
        if constraint.relation() != NSLayoutRelation::Equal {
            continue;
        }
        // SAFETY: `bar` owns the constraint and both views are live on the main thread.
        let first = unsafe { constraint.firstItem() };
        let second = unsafe { constraint.secondItem() };
        if first.as_deref().map(std::ptr::from_ref) != Some(close_ptr)
            || second.as_deref().map(std::ptr::from_ref) != Some(bar_ptr)
        {
            continue;
        }
        match (constraint.firstAttribute(), constraint.secondAttribute()) {
            (NSLayoutAttribute::Leading, NSLayoutAttribute::Leading) => {
                has_leading = true;
                if (constraint.constant() - leading).abs() > f64::EPSILON {
                    constraint.setConstant(leading);
                    changed = true;
                }
            }
            (NSLayoutAttribute::Top, NSLayoutAttribute::Top) => {
                has_top = true;
                if (constraint.constant() - top).abs() > f64::EPSILON {
                    constraint.setConstant(top);
                    changed = true;
                }
            }
            _ => {}
        }
    }

    if close.translatesAutoresizingMaskIntoConstraints() {
        if !full_screen {
            install_traffic_light_constraints(window, &bar, &close, leading, top);
            changed = true;
        }
    } else {
        if !has_leading {
            // SAFETY: `close` is a subview of `bar`, both live on the main thread.
            let c = unsafe {
                NSLayoutConstraint::constraintWithItem_attribute_relatedBy_toItem_attribute_multiplier_constant(
                    &close,
                    NSLayoutAttribute::Leading,
                    NSLayoutRelation::Equal,
                    Some(&bar),
                    NSLayoutAttribute::Leading,
                    1.0,
                    leading,
                )
            };
            bar.addConstraint(&c);
            changed = true;
        }
        if !has_top {
            // SAFETY: `close` is a subview of `bar`, both live on the main thread.
            let c = unsafe {
                NSLayoutConstraint::constraintWithItem_attribute_relatedBy_toItem_attribute_multiplier_constant(
                    &close,
                    NSLayoutAttribute::Top,
                    NSLayoutRelation::Equal,
                    Some(&bar),
                    NSLayoutAttribute::Top,
                    1.0,
                    top,
                )
            };
            bar.addConstraint(&c);
            changed = true;
        }
    }

    if changed {
        bar.setNeedsLayout(true);
    }
    // AppKit may already have registered the hover areas at the old
    // positions. Refresh the buttons themselves as well as the shared
    // tracking area once Auto Layout has moved all three.
    bar.layoutSubtreeIfNeeded();
    close.updateTrackingAreas();
    for kind in [
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ] {
        if let Some(button) = window.standardWindowButton(kind) {
            button.updateTrackingAreas();
        }
    }
    let mut above = Some(bar);
    while let Some(holder) = above {
        holder.updateTrackingAreas();
        above = unsafe { holder.superview() };
    }
}

#[cfg(target_os = "macos")]
fn install_traffic_light_constraints(
    window: &objc2_app_kit::NSWindow,
    bar: &objc2_app_kit::NSView,
    close: &objc2_app_kit::NSButton,
    leading: f64,
    top: f64,
) {
    use objc2_app_kit::{NSLayoutAttribute, NSLayoutConstraint, NSLayoutRelation, NSWindowButton};
    use objc2_foundation::NSArray;

    close.setTranslatesAutoresizingMaskIntoConstraints(false);
    // SAFETY: the standard window buttons are live subviews of `bar` on the main thread.
    unsafe {
        let c_leading = NSLayoutConstraint::constraintWithItem_attribute_relatedBy_toItem_attribute_multiplier_constant(
            close,
            NSLayoutAttribute::Leading,
            NSLayoutRelation::Equal,
            Some(bar),
            NSLayoutAttribute::Leading,
            1.0,
            leading,
        );
        let c_top = NSLayoutConstraint::constraintWithItem_attribute_relatedBy_toItem_attribute_multiplier_constant(
            close,
            NSLayoutAttribute::Top,
            NSLayoutRelation::Equal,
            Some(bar),
            NSLayoutAttribute::Top,
            1.0,
            top,
        );
        bar.addConstraints(&NSArray::from_slice(&[&*c_leading, &*c_top]));

        if let Some(mini) = window.standardWindowButton(NSWindowButton::MiniaturizeButton) {
            mini.setTranslatesAutoresizingMaskIntoConstraints(false);
            let m_leading = NSLayoutConstraint::constraintWithItem_attribute_relatedBy_toItem_attribute_multiplier_constant(
                &mini,
                NSLayoutAttribute::Leading,
                NSLayoutRelation::Equal,
                Some(close),
                NSLayoutAttribute::Trailing,
                1.0,
                6.0,
            );
            let m_center = NSLayoutConstraint::constraintWithItem_attribute_relatedBy_toItem_attribute_multiplier_constant(
                &mini,
                NSLayoutAttribute::CenterY,
                NSLayoutRelation::Equal,
                Some(close),
                NSLayoutAttribute::CenterY,
                1.0,
                0.0,
            );
            bar.addConstraints(&NSArray::from_slice(&[&*m_leading, &*m_center]));

            if let Some(zoom) = window.standardWindowButton(NSWindowButton::ZoomButton) {
                zoom.setTranslatesAutoresizingMaskIntoConstraints(false);
                let z_leading = NSLayoutConstraint::constraintWithItem_attribute_relatedBy_toItem_attribute_multiplier_constant(
                    &zoom,
                    NSLayoutAttribute::Leading,
                    NSLayoutRelation::Equal,
                    Some(&mini),
                    NSLayoutAttribute::Trailing,
                    1.0,
                    6.0,
                );
                let z_center = NSLayoutConstraint::constraintWithItem_attribute_relatedBy_toItem_attribute_multiplier_constant(
                    &zoom,
                    NSLayoutAttribute::CenterY,
                    NSLayoutRelation::Equal,
                    Some(&mini),
                    NSLayoutAttribute::CenterY,
                    1.0,
                    0.0,
                );
                bar.addConstraints(&NSArray::from_slice(&[&*z_leading, &*z_center]));
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn sync_traffic_lights(
    _view: floem::ViewId,
    _full_screen: RwSignal<bool>,
    _watch: &RefCell<Option<FullScreenWatch>>,
) {
}

#[cfg(not(target_os = "macos"))]
fn screens() -> Vec<Rect> {
    Vec::new()
}

/// Nothing to see. A state update to it focuses its window: floem focuses
/// whichever window is handling an update, and a view's update is handled
/// by its own window.
struct Raise {
    id: floem::ViewId,
}

impl Raise {
    fn new() -> Self {
        Self {
            id: floem::ViewId::new(),
        }
    }
}

impl floem::View for Raise {
    fn id(&self) -> floem::ViewId {
        self.id
    }

    fn update(&mut self, _cx: &mut floem::context::UpdateCx, _state: Box<dyn std::any::Any>) {
        floem::action::focus_window();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect::new(0.0, 24.0, 1920.0, 1080.0);

    #[test]
    fn traffic_lights_stay_at_the_top_on_resize_and_return_to_the_native_bar() {
        let height = crate::theme::WindowedTitlebar::new(1.0).height;
        assert_eq!(titlebar_y(0.0..800.0, false, height), 744.0);
        assert_eq!(titlebar_y(0.0..920.0, false, height), 864.0);
        assert_eq!(titlebar_y(0.0..920.0, false, 28.0), 892.0);
        assert_eq!(titlebar_y(10.0..930.0, true, height), 10.0);
    }

    #[test]
    fn switching_one_window_isolates_replies_and_broadcasts() {
        use floem::headless::{HeadlessHarness, TestRoot};

        let app = Rc::new(App::default());
        APP.set(Some(app.clone()));
        let root = TestRoot::new();
        let (_, local_events) = std::sync::mpsc::channel();
        let local = register_environment(&app, None, Backend::detached(), local_events);
        let (_, host_events) = std::sync::mpsc::channel();
        let remote = register_environment(
            &app,
            Some("devbox".into()),
            Backend::detached(),
            host_events,
        );
        let frame = Rect::from_origin_size(Point::ZERO, DEFAULT_SIZE);
        let _first = HeadlessHarness::new(
            root,
            view(WindowStart::new(local.model, None), frame, false),
        );
        let first = app.windows.borrow()[0].clone();
        let second_root = TestRoot::new();
        let mut second_view = HeadlessHarness::new(
            second_root,
            view(WindowStart::new(first.state, None), frame, false),
        );
        let second = app.windows.borrow()[1].clone();
        assert!(Rc::ptr_eq(&first.environment, &second.environment));

        // Settings is open: it stays open, on its section, in the
        // window's new environment.
        second
            .state
            .settings
            .section
            .set(crate::ui::settings::Section::Appearance);
        second.state.settings.open.set(true);
        switch_environment(second.state, Some("devbox".into()));
        second_view.rebuild();
        let switched = app.windows.borrow()[1].clone();
        assert_eq!(switched.raise, second.raise);
        assert!(Rc::ptr_eq(&switched.environment, &remote));
        assert_eq!(switched.id, first.id, "IDs belong to their engine");
        assert!(switched.state.settings.open.get_untracked());
        assert_eq!(
            switched.state.settings.section.get_untracked(),
            crate::ui::settings::Section::Appearance
        );
        let choices: Vec<_> = environments(switched.state)
            .into_iter()
            .map(|c| (c.host, c.current, c.forgettable))
            .collect();
        assert_eq!(
            choices,
            [(None, false, false), (Some("devbox".into()), true, false)]
        );
        deliver(&remote, switched.id, Event::Notice("remote only".into()));
        assert_eq!(switched.state.notice().as_deref(), Some("remote only"));
        assert_eq!(first.state.notice(), None);

        deliver(
            &local,
            crate::backend::NO_WINDOW,
            Event::Meta {
                key: "viewer.login".into(),
                value: Some("local-reader".into()),
            },
        );
        assert!(first.state.viewer.get_untracked().is_some());
        assert!(switched.state.viewer.get_untracked().is_none());

        // With Settings shut, as from the menu at the drawer's foot, it
        // stays shut.
        crate::ui::settings::close(switched.state, false);
        switch_environment(switched.state, None);
        second_view.rebuild();
        let returned = app.windows.borrow()[1].clone();
        assert!(Rc::ptr_eq(&returned.environment, &local));
        assert!(!returned.state.settings.open.get_untracked());
        assert_eq!(
            environments(returned.state)
                .iter()
                .find(|c| c.current)
                .and_then(|c| c.login.as_deref()),
            Some("local-reader")
        );
        assert_eq!(
            returned.state.viewer.get_untracked(),
            first.state.viewer.get_untracked()
        );
        assert!(!app
            .environments
            .borrow()
            .contains_key(&Some("devbox".into())));
        APP.set(None);
    }

    fn session_with_host(home: &std::path::Path) -> (Rc<App>, Rc<Environment>) {
        let _root = floem::headless::TestRoot::new();
        let session = Rc::new(Session::load(home, None));
        session.opening.set(0);
        let app = Rc::new(App {
            session: Some(session),
            hosts: Some(Hosts::load(home)),
            ..Default::default()
        });
        APP.set(Some(app.clone()));
        let (_, local_events) = std::sync::mpsc::channel();
        register_environment(&app, None, Backend::detached(), local_events);
        let (_, events) = std::sync::mpsc::channel();
        let remote = register_environment(&app, Some("devbox".into()), Backend::detached(), events);
        (app, remote)
    }

    fn test_view(start: WindowStart) -> (floem::headless::HeadlessHarness, Window) {
        let root = floem::headless::TestRoot::new();
        let frame = Rect::from_origin_size(Point::ZERO, DEFAULT_SIZE);
        let harness = floem::headless::HeadlessHarness::new(root, view(start, frame, false));
        let window = app().unwrap().windows.borrow().last().unwrap().clone();
        (harness, window)
    }

    fn saved_view(host: Option<&str>, item: &str) -> (floem::headless::HeadlessHarness, Window) {
        let saved = SavedWindow {
            host: host.map(str::to_owned),
            item: Some(item.into()),
            frame: None,
        };
        test_view(saved.into())
    }

    fn connected(remote: &Environment) {
        deliver(
            remote,
            crate::backend::NO_WINDOW,
            Event::Link(crate::backend::EngineLink::Up {
                host: "devbox".into(),
                again: false,
                other: None,
                welcome: perch_engine::wire::Welcome {
                    protocol: perch_engine::wire::PROTOCOL,
                    engine_version: "test".into(),
                    connection: 1,
                    host: "devbox".into(),
                    home: "/home/reader".into(),
                    data_root: "/home/reader/.perch".into(),
                    clients: 1,
                    runs: 0,
                    build: "test".into(),
                },
            }),
        );
    }

    /// A host is kept for the menu once it connects, and the menu's ×
    /// takes it out only while no window has it open: a menu up since
    /// before a window opened the host still offers to.
    #[test]
    fn a_connected_host_is_kept_for_the_menu_until_forgotten_with_no_window_on_it() {
        let home = tempfile::tempdir().unwrap();
        let (app, remote) = session_with_host(home.path());
        let kept = || Hosts::load(home.path()).list();
        assert!(kept().is_empty(), "not before it connects");
        connected(&remote);
        connected(&remote);
        assert_eq!(kept(), ["devbox"]);

        forget_host("devbox");
        assert_eq!(kept(), ["devbox"], "a window has it open");
        app.environments.borrow_mut().remove(&remote.host);
        let choices: Vec<_> = environments(remote.model)
            .into_iter()
            .map(|c| (c.host, c.forgettable))
            .collect();
        assert_eq!(
            choices,
            [(None, false), (Some("devbox".into()), false)],
            "the asking window's own"
        );
        forget_host("devbox");
        assert!(kept().is_empty());
        APP.set(None);
    }

    #[test]
    fn new_window_opens_even_an_item_the_source_is_showing() {
        let home = tempfile::tempdir().unwrap();
        let (_app, remote) = session_with_host(home.path());
        connected(&remote);
        let (_a, source) = saved_view(Some("devbox"), "branch");
        let mut item = perch_core::Item::new(&"org/repo".parse().unwrap(), jiff::Timestamp::now());
        item.id = "branch".into();
        source.review.item.set(Some(Arc::new(item.clone())));
        source.state.sidebar_width.set(397.0);
        let (_b, opened) = test_view(WindowStart::new(
            source.state,
            Some(Row::Item(Box::new(item))),
        ));
        assert!(Rc::ptr_eq(&opened.environment, &remote));
        assert_ne!(opened.id, source.id);
        assert_eq!(opened.state.sidebar_width.get_untracked(), 397.0);
        assert_eq!(
            opened.state.open_item.get_untracked().as_deref(),
            Some("branch")
        );
        assert!(source.review.is_item("branch"));
        assert!(!open_initial(&opened), "the row opens only once");
        APP.set(None);
    }

    #[test]
    fn a_new_window_follows_the_selected_notification_when_its_host_connects() {
        use crate::backend::{Command, EngineLink, NO_WINDOW};
        use crate::review::model::Preparing;

        let _root = floem::headless::TestRoot::new();
        let app = Rc::new(App::default());
        APP.set(Some(app.clone()));
        let (backend, mut commands) = Backend::recording();
        let (_, events) = std::sync::mpsc::channel();
        let remote = register_environment(&app, Some("devbox".into()), backend, events);
        let (_a, source) = saved_view(Some("devbox"), "original");
        deliver(
            &remote,
            NO_WINDOW,
            Event::Link(EngineLink::Down {
                host: "devbox".into(),
                why: "offline".into(),
                retry_in: None,
                ever: true,
                other: None,
                retrying: false,
            }),
        );
        let thread: perch_core::Thread = serde_json::from_value(serde_json::json!({
            "id": "123", "reason": "mention", "unread": true,
            "updated_at": "2026-09-19T12:00:00Z",
            "repository": { "key": "org/repo" },
            "subject": { "title": "Issue", "type": "Issue", "url": "https://api.github.com/repos/org/repo/issues/7" }
        })).unwrap();
        let row = Row::Thread(Box::new(thread.clone()));
        let (_b, opened) = test_view(WindowStart::new(source.state, Some(row)));
        while let Ok(command) = commands.try_recv() {
            assert!(!matches!(command, Command::OpenNotification { .. }));
        }
        connected(&remote);
        let visits: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|c| match c {
                Command::OpenNotification {
                    thread,
                    navigation_id: Some(id),
                } => Some((*thread, id)),
                _ => None,
            })
            .collect();
        assert_eq!(visits.len(), 1);
        assert_eq!(visits[0].0, thread);
        assert!(opened.state.accepts_navigation(visits[0].1));
        assert!(matches!(
            opened.review.preparing.get_untracked(),
            Preparing::Working { .. }
        ));
        assert!(opened.review.notified.get_untracked().is_some());
        assert!(source.review.notified.get_untracked().is_none());
        assert_eq!(
            source.state.open_item.get_untracked().as_deref(),
            Some("original")
        );
        APP.set(None);
    }

    #[test]
    fn restored_items_open_on_their_own_engines_unless_the_user_navigates_first() {
        let home = tempfile::tempdir().unwrap();
        let (_app, remote) = session_with_host(home.path());
        let (_a, local) = saved_view(None, "local-item");
        let (_b, waiting) = saved_view(Some("devbox"), "remote-item");
        let (_c, opening) = saved_view(Some("devbox"), "old-issue");
        let (_d, composing) = saved_view(Some("devbox"), "old-work");

        assert_eq!(
            local.state.open_item.get_untracked().as_deref(),
            Some("local-item")
        );
        assert!(waiting.state.open_item.get_untracked().is_none());
        let navigation =
            opening
                .backend
                .open_subject(&"a/b".parse().unwrap(), perch_core::ItemKind::Issue, 7);
        opening.state.begin_open("Reading the issue", navigation);
        crate::ui::new_work::open(composing.state, &composing.backend);
        composing.state.new_work.open.set(false);
        save_windows();
        let snapshot = Session::load(home.path(), None).last.into_inner();
        assert_eq!(
            snapshot
                .iter()
                .map(|w| w.item.as_deref())
                .collect::<Vec<_>>(),
            [Some("local-item"), Some("remote-item"), None, None]
        );

        connected(&remote);
        assert_eq!(
            waiting.state.open_item.get_untracked().as_deref(),
            Some("remote-item")
        );
        assert!(opening.state.accepts_navigation(navigation));
        assert!(opening.state.open_item.get_untracked().is_none());
        assert!(composing.state.open_item.get_untracked().is_none());
        APP.set(None);
    }

    #[test]
    fn closing_one_shared_window_then_quitting_restores_the_two_remaining_windows() {
        use floem::event::{Event as UiEvent, WindowEvent};

        let home = tempfile::tempdir().unwrap();
        let (app, remote) = session_with_host(home.path());
        let (mut local_view, local) = saved_view(None, "local-item");
        let (mut first_view, first) = saved_view(Some("devbox"), "old-item");
        let (mut second_view, second) = saved_view(Some("devbox"), "remote-item");
        assert!(Rc::ptr_eq(&first.environment, &second.environment));
        second_view.dispatch_event(UiEvent::Window(WindowEvent::FocusGained));
        first_view.dispatch_event(UiEvent::Window(WindowEvent::CloseRequested));
        first_view.dispatch_event(UiEvent::Window(WindowEvent::Closed));
        assert_eq!(environment_windows(&remote).len(), 1);
        assert!(Rc::ptr_eq(&environment(Some("devbox".into())), &remote));
        connected(&remote);
        assert_eq!(
            second.state.open_item.get_untracked().as_deref(),
            Some("remote-item")
        );
        assert_eq!(
            local.state.open_item.get_untracked().as_deref(),
            Some("local-item")
        );

        // AppKit Quit destroys the remaining windows without individual close requests.
        second_view.dispatch_event(UiEvent::Window(WindowEvent::Closed));
        local_view.dispatch_event(UiEvent::Window(WindowEvent::Closed));
        assert!(app.windows.borrow().is_empty());
        assert!(!app
            .environments
            .borrow()
            .contains_key(&Some("devbox".into())));
        let restored = Session::load(home.path(), None).last.into_inner();
        assert_eq!(
            restored
                .iter()
                .map(|w| (w.host.as_deref(), w.item.as_deref()))
                .collect::<Vec<_>>(),
            [
                (None, Some("local-item")),
                (Some("devbox"), Some("remote-item"))
            ]
        );
        APP.set(None);
    }

    /// Off macOS a window opens at the last one's size, never under the
    /// minimum, and with no position, for the window manager to choose.
    #[test]
    #[cfg(not(target_os = "macos"))]
    fn off_macos_a_window_takes_the_last_size_and_no_position() {
        LEFT_AT.set(None);
        let frame = placement();
        assert_eq!(frame.size(), DEFAULT_SIZE);
        assert_eq!(position(frame), None);

        LEFT_AT.set(Some(Rect::new(300.0, 200.0, 1500.0, 1100.0)));
        let frame = placement();
        assert_eq!(frame.size(), Size::new(1200.0, 900.0));
        assert_eq!(
            position(frame),
            None,
            "where it was left is the window manager's to say"
        );

        LEFT_AT.set(Some(Rect::new(0.0, 0.0, 400.0, 300.0)));
        assert_eq!(placement().size(), MIN_SIZE);
        LEFT_AT.set(None);
    }

    #[test]
    fn the_frame_is_kept_on_this_machine_and_an_old_one_still_read() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(read_frame(home.path()), None);
        // Kept in the database, as before the file.
        let old = Rect::new(10.0, 20.0, 1010.0, 820.0);
        let cache = perch_cache::Cache::open(&home.path().join("perch.db"), None).unwrap();
        cache.set_meta(FRAME_KEY, &format_frame(old)).unwrap();
        drop(cache);
        assert_eq!(read_frame(home.path()), Some(old));
        // Kept in the file, which wins from then on.
        let new = Rect::new(120.0, 80.0, 1520.0, 980.0);
        write_frame(home.path(), new).unwrap();
        assert_eq!(read_frame(home.path()), Some(new));
        assert!(!home.path().join("window-frame.partial").exists());
    }

    #[test]
    fn frames_round_trip() {
        let frame = Rect::new(120.0, 80.0, 1520.0, 980.0);
        assert_eq!(parse_frame(&format_frame(frame)), Some(frame));
        assert_eq!(parse_frame("1,2,3"), None);
        assert_eq!(parse_frame("1,2,0,4"), None);
        assert_eq!(parse_frame("a,b,c,d"), None);
    }

    #[test]
    fn a_frame_on_screen_stays_put() {
        let frame = Rect::new(120.0, 80.0, 1520.0, 980.0);
        assert_eq!(fit(frame, &[SCREEN]), frame);
    }

    #[test]
    fn a_frame_off_every_screen_is_centred() {
        let frame = Rect::new(3000.0, 80.0, 4400.0, 980.0);
        let placed = fit(frame, &[SCREEN]);
        assert_eq!(placed.size(), frame.size());
        assert_eq!(placed.center(), SCREEN.center());
    }

    #[test]
    fn a_frame_bigger_than_its_screen_shrinks_onto_it() {
        let frame = Rect::new(100.0, 100.0, 3000.0, 2000.0);
        assert_eq!(fit(frame, &[SCREEN]), SCREEN);
    }

    #[test]
    fn a_frame_is_never_under_the_minimum() {
        let frame = Rect::new(100.0, 100.0, 300.0, 300.0);
        assert_eq!(fit(frame, &[SCREEN]).size(), MIN_SIZE);
    }

    /// Connected again, a window opens its item again: the engine it now
    /// talks to has no view of it.
    #[test]
    fn a_window_reopens_its_item_when_the_engine_is_back() {
        let state = AppState::new();
        let review = ReviewState::new();
        let (backend, mut commands) = Backend::recording();
        // A window with nothing open asks for nothing.
        reopen_item(state, review, &backend, "halo");
        assert!(commands.try_recv().is_err());

        let mut item = perch_core::Item::new(
            &"a/b".parse().unwrap(),
            "2026-09-18T09:59:00Z".parse().unwrap(),
        );
        item.id = "pr".into();
        review.item.set(Some(std::sync::Arc::new(item)));
        // What the reader was typing into it stays.
        review.composer_draft.set("half a comment".into());
        review.submit_review_draft.set("half a summary".into());
        reopen_item(state, review, &backend, "halo");
        match commands.try_recv() {
            Ok(crate::backend::Command::OpenItem { id, navigation_id }) => {
                assert_eq!(id, "pr");
                assert!(state.accepts_navigation(navigation_id));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(review.composer_draft.get_untracked(), "half a comment");
        assert_eq!(review.submit_review_draft.get_untracked(), "half a summary");
        assert!(review.is_item("pr"));

        // A window still opening another item, whose ask was lost with the
        // connection, opens that one: its card waits for it.
        state.begin_item_review(review, "Opening", "branch", 1);
        reopen_item(state, review, &backend, "halo");
        match commands.try_recv() {
            Ok(crate::backend::Command::OpenItem { id, navigation_id }) => {
                assert_eq!(id, "branch");
                assert!(state.accepts_navigation(navigation_id));
            }
            other => panic!("{other:?}"),
        }
    }

    /// An act that ends in an item opening, a notification read or Start
    /// work, whose answer went with the connection, is not done again;
    /// its card says so rather than waiting for good.
    #[test]
    fn a_window_waiting_on_a_lost_open_is_told() {
        use crate::review::model::Preparing;
        let state = AppState::new();
        let review = ReviewState::new();
        state.review.set(Some(review));
        let (backend, mut commands) = Backend::recording();
        state.begin_open("Reading the notification", 7);
        reopen_item(state, review, &backend, "halo");
        assert!(commands.try_recv().is_err());
        assert!(matches!(
            review.preparing.get_untracked(),
            Preparing::Failed { message } if message.contains("halo")
        ));

        // The link dropping says so at once. The ask had gone to the
        // engine, so it may have been done: Start work again would cut a
        // second branch.
        state.begin_open("Cutting a branch", 8);
        state.apply(crate::backend::Event::Link(
            crate::backend::EngineLink::Down {
                host: "halo".into(),
                why: "gone".into(),
                retry_in: None,
                ever: true,
                other: None,
                retrying: false,
            },
        ));
        assert!(matches!(
            review.preparing.get_untracked(),
            Preparing::Failed { message }
                if message.contains("may have been done") && !message.contains("Try it again")
        ));

        // Begun while down, its ask was refused, and nothing was done.
        state.begin_open("Reading the issue", 9);
        assert!(matches!(
            review.preparing.get_untracked(),
            Preparing::Failed { message }
                if message.ends_with("Try it again.") && !message.contains("may have been done")
        ));
    }

    #[test]
    fn settings_delivery_updates_code_font_size_live() {
        use floem::headless::{HeadlessHarness, TestRoot};
        struct Reset(f32);
        impl Drop for Reset {
            fn drop(&mut self) {
                crate::theme::set_code_font_size(self.0);
                APP.set(None);
            }
        }
        let _reset = Reset(crate::theme::code_font_size());
        crate::theme::set_code_font_size(12.0);

        let app = Rc::new(App::default());
        APP.set(Some(app.clone()));
        let root = TestRoot::new();
        let (_, events) = std::sync::mpsc::channel();
        let env = register_environment(&app, None, Backend::detached(), events);
        let frame = Rect::from_origin_size(Point::ZERO, DEFAULT_SIZE);
        let _harness =
            HeadlessHarness::new(root, view(WindowStart::new(env.model, None), frame, false));

        let mut config = perch_core::ClientConfig::default();
        config.display.code_font_size = 18.0;
        let file = crate::backend::SettingsFile {
            path: std::path::PathBuf::from("/tmp/config.toml"),
            config: Some(std::sync::Arc::new(config)),
            error: None,
            present: Default::default(),
            warnings: Vec::new(),
            knowledge_problems: Default::default(),
            editable_providers: Default::default(),
            detected_cli_hosts: Vec::new(),
            client_overlay_only: false,
        };
        deliver_as_is(
            &env,
            crate::backend::NO_WINDOW,
            Event::Settings(Box::new(file)),
        );
        assert_eq!(crate::theme::code_font_size(), 18.0);
    }

    #[test]
    fn shared_env_events_reach_window_review_and_protect_open_transcripts() {
        use floem::headless::{HeadlessHarness, TestRoot};
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                APP.set(None);
            }
        }
        let _reset = Reset;

        let app = Rc::new(App::default());
        APP.set(Some(app.clone()));
        let root = TestRoot::new();
        let (_, events) = std::sync::mpsc::channel();
        let env = register_environment(&app, None, Backend::detached(), events);
        let frame = Rect::from_origin_size(Point::ZERO, DEFAULT_SIZE);
        let _harness =
            HeadlessHarness::new(root, view(WindowStart::new(env.model, None), frame, false));

        let win = app.windows.borrow()[0].clone();

        // 1. AgentConfig delivered once to env.model must also update window's review.agent.
        let cfg = perch_core::AgentConfig {
            binary: "custom-agent-bin".into(),
            ..Default::default()
        };
        deliver_as_is(
            &env,
            crate::backend::NO_WINDOW,
            Event::AgentConfig(Box::new(cfg)),
        );
        assert_eq!(win.state.agent.get_untracked().binary, "custom-agent-bin");
        assert_eq!(win.review.agent.get_untracked().binary, "custom-agent-bin");

        // 2. GithubHosts delivered once must update window's review.forge_routing.
        deliver_as_is(
            &env,
            crate::backend::NO_WINDOW,
            Event::GithubHosts(vec!["git.corp.example".into()]),
        );
        let hosts = win.state.configured_forge_hosts();
        assert_eq!(
            hosts.kind_on("git.corp.example"),
            Some(perch_core::ForgeKind::GitHub)
        );
        assert_eq!(
            win.review
                .forge_routing
                .expect("review forge_routing")
                .hosts()
                .kind_on("git.corp.example"),
            Some(perch_core::ForgeKind::GitHub),
            "window review must share env github_hosts"
        );

        // 3. ItemRuns must populate window's agent_runs (not only env.model).
        let completed = |id: &str| perch_core::RunRecord {
            id: id.into(),
            status: perch_core::RunStatus::Completed,
            ..Default::default()
        };
        let item_run = perch_core::RunSummary::from(&completed("item-run-1"));
        deliver_as_is(
            &env,
            crate::backend::NO_WINDOW,
            Event::ItemRuns {
                item_id: "item-1".into(),
                runs: vec![item_run],
                has_more: false,
            },
        );
        assert!(
            win.state.agent_run("item-run-1").is_some(),
            "window agent_runs must receive ItemRuns"
        );

        // 4. A completed transcript open in a window must not be evicted when
        //    env.model receives other runs' detail/events.
        deliver_as_is(
            &env,
            crate::backend::NO_WINDOW,
            Event::AgentRunDetail {
                run: Box::new(completed("open-in-win")),
                events: Vec::new(),
                has_more: false,
            },
        );
        win.review.agent_output.set(Some("open-in-win".into()));
        for i in 0..6 {
            deliver_as_is(
                &env,
                crate::backend::NO_WINDOW,
                Event::AgentRunDetail {
                    run: Box::new(completed(&format!("other-{i}"))),
                    events: Vec::new(),
                    has_more: false,
                },
            );
            deliver_as_is(
                &env,
                crate::backend::NO_WINDOW,
                Event::AgentRunEvents {
                    run_id: format!("other-{i}"),
                    events: Vec::new(),
                    has_more: false,
                },
            );
        }
        assert!(
            win.state
                .agent_run_events
                .with_untracked(|all| all.contains_key("open-in-win")),
            "transcript open in another window must never be evicted"
        );
    }
}
