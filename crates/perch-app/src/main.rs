//! Perch: a desktop reader for the pull requests and issues in the
//! repositories the reader declares.

mod agents_cli;
mod app_icon;
mod app_menu;
mod ask_cli;
mod cli_checkout;
mod client_settings;
mod connect_cli;
mod desktop_entry;
mod icons;
mod items_cli;
mod keymap;
mod reference;
mod remote;
mod review;
mod scrollers;
mod snooze;
mod state;
mod swipes;
mod theme;
mod timefmt;
mod ui;
mod voice;
mod windows;

// The engine's modules, at the paths the window has always named them by.
pub(crate) use perch_engine::{ask, backend, feedback, inbox, items, log_file, repos, update};

use floem::reactive::{SignalUpdate, SignalWith};
use floem::Application;

mod dump;
#[cfg(all(test, feature = "gpu-bench"))]
mod perf_harness;
mod scan_cli;
mod scope_cli;
mod timeline_cli;

fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--speech-worker")) {
        if let Err(error) = perch_voice::worker::run() {
            eprintln!("Speech worker failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    // Perch started by `cargo run` inherits rustup's pin to Perch's own
    // toolchain and the path to that toolchain's cargo, and would hand both
    // to everything it starts in a checkout: agents, git and its hooks, the
    // language server. rustup ranks the pin above the checkout's
    // rust-toolchain.toml, so a `cargo build` there would use Perch's
    // compiler, which the checkout may not build with, and leave a second
    // build in its target dir. RUSTUP_TOOLCHAIN_SOURCE only says where the
    // pin came from. Removed before any thread starts, since nothing may
    // read the environment while it changes. CARGO_HOME and RUSTUP_HOME
    // stay: they say where the user's installs are.
    for name in ["RUSTUP_TOOLCHAIN", "RUSTUP_TOOLCHAIN_SOURCE", "CARGO"] {
        std::env::remove_var(name);
    }
    // A Finder launch gets a bare PATH. Everything Perch starts inherits it:
    // gh, the agents, an npm-installed agent's `node`, the `cargo` a
    // language server's check command looks for. Adding the install
    // dirs here, at the end, fixes them all at once. Its relative entries
    // go here too, since most of what Perch starts runs in a checkout.
    if let Some(path) = perch_agent::path_with_install_dirs(
        std::env::var_os("PATH").as_deref(),
        &perch_agent::install_dirs(),
    ) {
        std::env::set_var("PATH", path);
    }
    // A debugging mode that renders a file the way the editor would, without
    // a window. The screen has to be unlocked to look at the real thing, and
    // this checks everything up to the pixels.
    let args: Vec<String> = std::env::args().collect();
    // What Perch knows about the item a worktree is for, for an agent
    // working in it: read from the cache alone, beside a running engine.
    if args.get(1).map(String::as_str) == Some("context") {
        std::process::exit(i32::from(perch_engine::context_cli::main(
            &args[2..],
            &perch_forges::default_drivers(),
        )));
    }
    if args.get(1).map(String::as_str) == Some("--dump-file") {
        dump::run(&args[2..]);
        return;
    }
    // The same, for a question: the prompt as the app would build it, the
    // run's events one per line, then the answer.
    if args.get(1).map(String::as_str) == Some("--ask") {
        ask_cli::run(&args[2..]);
        return;
    }
    // The sidebar as text, from the cache alone: Pinned, then each section
    // and its rows.
    if args.get(1).map(String::as_str) == Some("--items") {
        items_cli::run(&args[2..]);
        return;
    }
    // App-wide agent activity and retained history, from the cache alone.
    if args.get(1).map(String::as_str) == Some("--agents") {
        agents_cli::run(&args[2..]);
        return;
    }
    // What the root scan finds under each repository's roots, without writing.
    if args.get(1).map(String::as_str) == Some("--scan") {
        scan_cli::run(&args[2..]);
        return;
    }
    // The changed list under a scope, as Code would show it.
    if args.get(1).map(String::as_str) == Some("--scope") {
        scope_cli::run(&args[2..]);
        return;
    }
    // An item's Conversation as text, from the cache alone: one line per
    // card, in the order the window shows them.
    if args.get(1).map(String::as_str) == Some("--timeline") {
        timeline_cli::run(&args[2..]);
        return;
    }
    // Connect to the engine on a host, installing perchd there first if
    // need be, and print its welcome: the link without a window.
    if args.get(1).map(String::as_str) == Some("--connect") {
        std::process::exit(connect_cli::run(&args[2..]));
    }
    // The icon and launcher entry a Linux desktop finds Perch by.
    if args.get(1).map(String::as_str) == Some("--install-desktop") {
        desktop_entry::run(&args[2..]);
        return;
    }
    let seeded_theme = client_settings::seed_theme(&perch_core::config::perch_home());
    init_logging();
    if let Err(error) = seeded_theme {
        tracing::warn!(%error, "couldn't set the initial theme");
    }
    tracing::info!("perch starting");
    let config = crate::client_settings::Local::read().config;
    theme::set_display(config.display);
    let ui = config.ui;
    theme::install_code_font(ui.code_font.as_deref());
    theme::install_symbol_fallbacks();
    let preferred = theme::Appearance::chosen(ui.appearance);
    theme::prefer(preferred);
    theme::set_theme(ui.theme);
    keymap::take_up(&config.keybindings);
    voice::configure(config.voice);
    voice::cleanup_models();

    windows::load_frame();

    let app = Application::new()
        // A click on the Dock icon with every window shut opens one.
        .on_event(|event| match event {
            floem::AppEvent::Reopen {
                has_visible_windows: false,
            } => windows::reopen(),
            floem::AppEvent::WillTerminate => windows::quitting(),
            _ => {}
        });
    // floem's own widgets, and on macOS the window's frame, in the
    // appearance `[ui] appearance` names, in every window.
    if let Some(appearance) = preferred {
        floem::action::set_global_theme(appearance.into());
    }
    // After the application, which AppKit's screens are asked of.
    windows::restore(app, config.remote.host()).run();
}

fn launch_hooks(
    state: state::AppState,
    review: review::model::ReviewState,
    backend: std::rc::Rc<backend::Backend>,
) {
    // A development hook: open a pull request at launch rather than by
    // clicking, so the whole chain can be exercised from a terminal.
    //   PERCH_OPEN_PR=slatedb/slatedb#2092 perch
    // PERCH_OPEN_BRANCH=owner/repo:branch opens a branch item once
    // the cache has painted it. Its id is not known until then.
    if let Ok(spec) = std::env::var("PERCH_OPEN_BRANCH") {
        if let Some((repo, branch)) = spec
            .rsplit_once(':')
            .and_then(|(repo, branch)| Some((repo.parse::<perch_core::RepoKey>().ok()?, branch)))
        {
            state.initial_open.set(None);
            let branch = branch.to_string();
            let backend = backend.clone();
            floem::reactive::Effect::new(move |opened: Option<bool>| {
                if opened == Some(true) {
                    return true;
                }
                let found = state.items.with(|all| {
                    all.iter()
                        .find(|i| i.repo == repo && i.branch() == Some(branch.as_str()))
                        .map(|i| i.id.clone())
                });
                match found {
                    Some(id) => {
                        let navigation_id = backend.open_item(&id);
                        state.begin_item_review(review, "Reading the worktree", &id, navigation_id);
                        true
                    }
                    None => false,
                }
            });
        }
    }

    // PERCH_OPEN_ISSUE=owner/repo#N opens an issue the same way.
    if let Ok(spec) = std::env::var("PERCH_OPEN_ISSUE") {
        let backend = backend.clone();
        floem::reactive::Effect::new(move |opened: Option<bool>| {
            if opened == Some(true) {
                return true;
            }
            let Some((repo, number)) =
                reference::launch_hook(&spec, &state.configured_forge_hosts())
            else {
                return false;
            };
            let navigation_id = backend.open_subject(&repo, perch_core::ItemKind::Issue, number);
            state.begin_open("Reading the issue", navigation_id);
            true
        });
    }

    // PERCH_START_WORK=1 presses Start work once the issue is up.
    if std::env::var("PERCH_START_WORK").is_ok() {
        let backend = backend.clone();
        floem::reactive::Effect::new(move |pressed: Option<bool>| {
            if pressed == Some(true) {
                return true;
            }
            let issue_item = review
                .issue
                .with(|i| i.is_some())
                .then(|| review.item.with(|i| i.as_ref().map(|i| i.id.clone())))
                .flatten();
            match issue_item {
                Some(id) => {
                    crate::review::start_work::start_work(state, &backend, &id);
                    true
                }
                None => false,
            }
        });
    }

    if let Ok(spec) = std::env::var("PERCH_OPEN_PR") {
        floem::reactive::Effect::new(move |launched: Option<bool>| {
            if launched == Some(true) {
                return true;
            }
            let Some((repo, number)) =
                reference::launch_hook(&spec, &state.configured_forge_hosts())
            else {
                return false;
            };
            let navigation_id =
                backend.open_subject(&repo, perch_core::ItemKind::PullRequest, number);
            state.begin_open(
                ui::open_box::reading(
                    perch_core::ItemKind::PullRequest,
                    state.forge_kind_for_repo(&repo),
                ),
                navigation_id,
            );

            // Optionally open a file once the checkout lands, so the
            // whole path can be exercised without a pointer.
            if let Ok(path) = std::env::var("PERCH_OPEN_FILE") {
                let backend = backend.clone();
                floem::reactive::Effect::new(move |opened: Option<bool>| {
                    if opened == Some(true) || !review.is_open() {
                        return opened.unwrap_or(false);
                    }
                    if review.open_tab(&path) {
                        backend.open_file(&path);
                    }
                    review.show_in_tree(&path);
                    true
                });
            }
            true
        });
    }
}

/// The engine on `[remote] host`, reached by ssh, with one named; else
/// the engine in this process. `PERCH_WIRE_LOOPBACK=1` reaches that one
/// through the JSON wire over a pipe in memory, as a host's engine is
/// reached, so a change that breaks the wire form shows here.
fn start_engine(
    remote: &perch_core::RemoteConfig,
) -> (
    backend::Backend,
    std::sync::mpsc::Receiver<(backend::WindowId, backend::Event)>,
) {
    // No engine here, and no lock on this machine's home: the host's
    // engine has its own.
    if let Some(host) = remote.host() {
        let bridge = bridge(remote);
        tracing::info!(host, ?bridge, "engine on a host");
        return perch_engine::wire::remote::over_ssh(host, bridge);
    }
    let drivers = perch_forges::default_drivers();
    if std::env::var("PERCH_WIRE_LOOPBACK").is_ok_and(|v| v == "1") {
        match perch_engine::wire::loopback(keymap::add_warnings, drivers.clone()) {
            Ok(started) => return started,
            Err(error) => {
                tracing::error!(%error, "could not start the loopback wire; in process instead")
            }
        }
    }
    backend::spawn(keymap::add_warnings, drivers)
}

/// What ssh runs on the host: `[remote] command` as given, or else the
/// app's own `perchd`, which it sends there.
pub(crate) fn bridge(remote: &perch_core::RemoteConfig) -> perch_engine::wire::remote::Bridge {
    use perch_engine::wire::remote::Bridge;
    if let Some(command) = remote.command() {
        return Bridge::Command(command.to_string());
    }
    Bridge::Installed(own_engine())
}

// `ENGINES`: what build.rs built into this app, each a platform's key,
// the SHA-256 of its `perchd`, and that `perchd` gzipped.
include!(concat!(env!("OUT_DIR"), "/engines.rs"));

/// Where the app's own `perchd` comes from: the engines it carries, one
/// for each platform its build could build for; and, for a host it
/// carries none for, its source, when it was built here and that is
/// still there.
fn own_engine() -> perch_engine::wire::provision::Source {
    use perch_engine::wire::provision::{Carried, Source};
    Source {
        carried: ENGINES
            .iter()
            .filter_map(|(platform, sum, packed)| Carried::embedded(platform, sum, packed))
            .collect(),
        workspace: source_workspace(),
    }
}

/// The workspace this app was built from, when it is still there. A
/// binary built somewhere else, a release's on its runner say, has no
/// workspace here at the path it was built from. Where the binary itself
/// sits says nothing: cargo's target directory can be anywhere.
fn source_workspace() -> Option<std::path::PathBuf> {
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)?
        .canonicalize()
        .ok()?;
    workspace
        .join("crates/perchd/Cargo.toml")
        .is_file()
        .then_some(workspace)
}

/// Default log filter when `RUST_LOG` is unset. `usvg` logs `warn` for
/// benign quirks in third-party SVGs (such as zero-width `<rect>`s in
/// shields.io badges and quirks in reviewed `.svg` files), so silence its
/// warnings by default even when `RUST_LOG` sets a broad level, while still
/// letting an explicit `usvg=...` directive opt back in.
const DEFAULT_LOG_FILTER: &str = "perch=info,usvg=error,warn";

fn log_filter() -> tracing_subscriber::EnvFilter {
    let raw = std::env::var(tracing_subscriber::EnvFilter::DEFAULT_ENV).ok();
    log_filter_from(raw.as_deref())
}

fn log_filter_from(raw: Option<&str>) -> tracing_subscriber::EnvFilter {
    let Some(raw) = raw else {
        return tracing_subscriber::EnvFilter::new(DEFAULT_LOG_FILTER);
    };
    let Ok(filter) = tracing_subscriber::EnvFilter::try_new(raw) else {
        return tracing_subscriber::EnvFilter::new(DEFAULT_LOG_FILTER);
    };
    if !enables_default_warn(&filter) {
        return filter;
    }
    tracing_subscriber::EnvFilter::try_new(format!("usvg=error,{raw}")).unwrap_or(filter)
}

/// Whether `filter` has a targetless default directive at `WARN` or more
/// verbose (`warn`, `info`, `debug`, `trace`), which would otherwise turn
/// `usvg`'s parser warnings back on under `RUST_LOG`.
fn enables_default_warn(filter: &tracing_subscriber::EnvFilter) -> bool {
    let formatted = filter.to_string();
    let mut start = 0;
    let mut depth = 0usize;
    for (i, ch) in formatted.char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                if matches!(&formatted[start..i], "warn" | "info" | "debug" | "trace") {
                    return true;
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    matches!(&formatted[start..], "warn" | "info" | "debug" | "trace")
}

/// The log goes to stderr, for a terminal launch, and to a file a day in
/// `$PERCH_HOME/logs`, which a Finder launch keeps and a bug report reads. One filter for both; the file gets no colours.
fn init_logging() {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let filter = log_filter();
    // stderr, so logs are not held in a block-buffered stdout when the
    // app is launched with its output redirected to a file.
    let stderr = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);
    let file = log_file::appender(&log_file::dir()).ok().map(|file| {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(file)
    });
    tracing_subscriber::registry()
        .with(filter)
        .with(stderr)
        .with(file)
        .init();
    log_file::install_panic_hook();
}

#[cfg(test)]
mod tests {
    use super::{log_filter_from, own_engine, ENGINES};

    /// Every engine the build put in the app is one the app can name: a
    /// platform Perch knows, once, under a whole SHA-256.
    #[test]
    fn the_engines_built_into_the_app_are_ones_it_can_send() {
        let source = own_engine();
        assert_eq!(source.carried.len(), ENGINES.len());
        let mut platforms: Vec<String> = source
            .carried
            .iter()
            .map(|engine| engine.platform.key())
            .collect();
        platforms.sort();
        platforms.dedup();
        assert_eq!(platforms.len(), ENGINES.len());
        for engine in &source.carried {
            assert_eq!(engine.build().len(), 12);
        }
    }

    #[test]
    fn log_filter_silences_usvg_parser_warnings_across_default_and_rust_log() {
        use std::io;
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::util::SubscriberInitExt;

        #[derive(Clone, Default)]
        struct Capture(Arc<Mutex<Vec<u8>>>);

        impl io::Write for Capture {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
            type Writer = Self;
            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let badge = br##"<svg xmlns="http://www.w3.org/2000/svg" width="99" height="20">
            <rect width="0" height="20" fill="#555555"/>
            <rect x="0" width="99" height="20" fill="#555555"/>
        </svg>"##;

        let capture_both = |filter: tracing_subscriber::EnvFilter| -> (String, String) {
            let stderr_buf = Capture::default();
            let file_buf = Capture::default();
            let stderr = tracing_subscriber::fmt::layer()
                .without_time()
                .with_ansi(false)
                .with_writer(stderr_buf.clone());
            let file = Some(
                tracing_subscriber::fmt::layer()
                    .without_time()
                    .with_ansi(false)
                    .with_writer(file_buf.clone()),
            );
            let _guard = tracing_subscriber::registry()
                .with(filter)
                .with(stderr)
                .with(file)
                .set_default();
            assert!(
                crate::review::images::decode(badge, "https://img.shields.io/badge/x").is_some()
            );
            tracing::error!(target: "usvg::parser::shapes", "usvg error stays when enabled");
            tracing::info!(target: "perch", "perch info stays");
            tracing::warn!(target: "other_crate", "other warn stays");
            tracing::info!(target: "other_crate", "other info stays hidden");
            let to_str = |buf: Capture| String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
            (to_str(stderr_buf), to_str(file_buf))
        };

        let (noisy, _) = capture_both(tracing_subscriber::EnvFilter::new("perch=info,warn"));
        assert!(
            noisy.contains("usvg::parser::shapes: Rect '' has an invalid 'width' value"),
            "expected usvg warning: {noisy}"
        );

        // Default (RUST_LOG unset) and broad RUST_LOG directives silence usvg warnings
        // on both layers while preserving usvg errors and non-usvg logs.
        for raw in [
            None,
            Some("warn"),
            Some("info"),
            Some("INFO"),
            Some("perch=info,warn"),
            Some("perch=debug,warn"),
            Some("invalid[directive"),
        ] {
            let (stderr, file) = capture_both(log_filter_from(raw));
            assert_eq!(stderr, file, "raw={raw:?}");
            assert!(
                !stderr.contains("Rect '' has an invalid 'width' value"),
                "usvg warning leaked for raw={raw:?}: {stderr}"
            );
            assert!(
                stderr.contains("usvg error stays when enabled"),
                "usvg error lost for raw={raw:?}: {stderr}"
            );
            assert!(
                stderr.contains("other warn stays"),
                "other warn lost for raw={raw:?}: {stderr}"
            );
            if matches!(
                raw,
                None | Some("info")
                    | Some("INFO")
                    | Some("perch=info,warn")
                    | Some("perch=debug,warn")
                    | Some("invalid[directive")
            ) {
                assert!(
                    stderr.contains("perch info stays"),
                    "perch info lost for raw={raw:?}: {stderr}"
                );
            }
            if matches!(
                raw,
                None | Some("warn")
                    | Some("perch=info,warn")
                    | Some("perch=debug,warn")
                    | Some("invalid[directive")
            ) {
                assert!(
                    !stderr.contains("other info stays hidden"),
                    "other info leaked for raw={raw:?}: {stderr}"
                );
            }
        }

        // Explicit usvg directives in RUST_LOG opt back in.
        for raw in [
            "usvg=warn",
            "info,usvg=warn",
            "usvg=warn,warn",
            "warn,usvg::parser::shapes=warn",
            "warn,usvg",
        ] {
            let (stderr, _) = capture_both(log_filter_from(Some(raw)));
            assert!(
                stderr.contains("Rect '' has an invalid 'width' value"),
                "explicit opt-in failed for raw={raw:?}: {stderr}"
            );
        }

        // Filters that do not enable default WARN never have usvg=error turned on.
        for raw in ["", "off", "perch=debug", "warn,off", "warn,usvg=off"] {
            let (stderr, _) = capture_both(log_filter_from(Some(raw)));
            assert!(
                !stderr.contains("usvg::"),
                "usvg should stay off for raw={raw:?}: {stderr}"
            );
        }
    }
}
