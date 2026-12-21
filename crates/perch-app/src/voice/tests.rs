use super::*;
use crate::ui::{
    tests::{key, window_with_a_file_open_on},
    widgets, OS_MOD,
};
use floem::event::Event as Input;
use floem::headless::{HeadlessHarness, TestRoot};
use floem::views::editor::command::Command;

#[test]
fn tap_or_hold_uses_the_mode_at_press_time() {
    let tap = Duration::from_millis(299);
    let hold = Duration::from_millis(300);
    assert!(!release_stops(VoiceInputMode::Auto, tap));
    assert!(release_stops(VoiceInputMode::Auto, hold));
    assert!(!release_stops(VoiceInputMode::Toggle, hold));
    assert!(release_stops(VoiceInputMode::PushToTalk, tap));
}

fn new_work_window() -> (HeadlessHarness, crate::state::AppState) {
    let (mut h, state, _) =
        window_with_a_file_open_on(Rc::new(crate::backend::Backend::detached()));
    state.new_work.open.set(true);
    h.rebuild();
    h.paint();
    (h, state)
}

fn shortcut() -> Input {
    key(
        Code::KeyD,
        Key::Character("D".into()),
        OS_MOD | Modifiers::SHIFT,
    )
}

#[test]
fn command_release_ends_a_tap_even_if_the_letter_never_gets_a_key_up() {
    let (mut h, state) = new_work_window();
    h.dispatch_event(shortcut());
    let mut s = active().unwrap();
    let token = s.recording.clone();
    s.phase = Phase::Recording;
    s.press = Some(Press {
        code: Code::KeyD,
        modifiers: Modifiers::META | Modifiers::SHIFT,
        when: Instant::now(),
        mode: VoiceInputMode::Auto,
    });
    show(Some(s));
    let Input::Key(mut cmd) = key(Code::MetaLeft, Key::Named(NamedKey::Meta), Modifiers::SHIFT)
    else {
        unreachable!()
    };
    cmd.state = KeyState::Up;
    h.dispatch_event(Input::Key(cmd));
    assert!(active().unwrap().press.is_none());
    assert!(!token.stop.load(Relaxed));
    h.dispatch_event(key(
        Code::KeyD,
        Key::Character("d".into()),
        Modifiers::empty(),
    ));
    assert_eq!(state.new_work.text.get_untracked(), "d");
    lost_focus(h.root_id());
    assert!(!token.cancel.load(Relaxed));
    cancel(active().unwrap().target.id);
}

#[test]
fn switching_windows_preserves_each_focused_box() {
    let (mut first, _) = new_work_window();
    let (mut second, _) = new_work_window();
    for h in [&mut first, &mut second] {
        h.dispatch_event(shortcut());
        let target = active().unwrap().target;
        assert!(target.within(h.root_id()));
        cancel(target.id);
    }
}

#[test]
fn settings_takes_escape_and_prevents_starting_a_covered_microphone() {
    let (mut h, state) = new_work_window();
    h.dispatch_event(shortcut());
    let mut session = active().unwrap();
    let token = session.recording.clone();
    session.phase = Phase::Downloading {
        start_recording: true,
        expanded: true,
    };
    show(Some(session));
    crate::ui::settings::show(state, None);
    h.rebuild();
    h.paint();
    assert!(matches!(
        active().unwrap().phase,
        Phase::Downloading {
            start_recording: false,
            expanded: false
        }
    ));
    h.dispatch_event(key(
        Code::Escape,
        Key::Named(NamedKey::Escape),
        Modifiers::empty(),
    ));
    assert!(!state.settings.open.get_untracked());
    assert!(!token.cancel.load(Relaxed));
    receive(&token, Event::Installed(None));
    assert!(active().is_none());
}

#[test]
fn releasing_modifiers_first_keeps_repeated_keys_out_of_the_draft() {
    let (mut h, state) = new_work_window();
    h.dispatch_event(shortcut());
    // Stand in for the capture thread once it has started recording.
    let mut s = active().unwrap();
    let token = s.recording.clone();
    s.phase = Phase::Recording;
    s.draft = Some(Rc::new(Draft {
        text: String::new(),
        selection: 0..0,
    }));
    s.press = Some(Press {
        code: Code::KeyD,
        modifiers: OS_MOD | Modifiers::SHIFT,
        when: Instant::now() - Duration::from_secs(1),
        mode: VoiceInputMode::Auto,
    });
    show(Some(s));

    let Input::Key(mut shift) = key(Code::ShiftLeft, Key::Named(NamedKey::Shift), OS_MOD) else {
        unreachable!()
    };
    shift.state = KeyState::Up;
    h.dispatch_event(Input::Key(shift));
    assert!(token.stop.load(Relaxed));
    assert!(active().unwrap().press.is_none());
    let Input::Key(mut d) = key(Code::KeyD, Key::Character("d".into()), Modifiers::empty()) else {
        unreachable!()
    };
    d.repeat = true;
    h.dispatch_event(Input::Key(d.clone()));
    assert!(state.new_work.text.get_untracked().is_empty());
    d.state = KeyState::Up;
    d.repeat = false;
    h.dispatch_event(Input::Key(d));
    assert!(token.stop.load(Relaxed));
    receive(&token, Event::Transcript("Add documentation".into()));
    assert_eq!(state.new_work.text.get_untracked(), "Add documentation");
    assert!(active().is_none());
}

#[test]
fn silence_filter_repair_failure_stays_visible_until_dismissed() {
    let root = TestRoot::new();
    let view = model_control().into_view();
    let id = view.id();
    let mut h = HeadlessHarness::new_with_size(root, view, 440., 180.);
    h.rebuild();
    let target = Target {
        id,
        controls: id,
        editor: None,
    };
    let session = target
        .session(Phase::Downloading {
            start_recording: false,
            expanded: false,
        })
        .unwrap();
    let token = session.recording.clone();
    show(Some(session));
    receive(
        &token,
        Event::Installed(Some("Silence filtering unavailable".into())),
    );
    h.rebuild();
    assert!(named(id, "voice-error").is_some());
    assert!(named(id, "voice-retry").is_some());
    let Input::Key(mut escape) = key(
        Code::Escape,
        Key::Named(NamedKey::Escape),
        Modifiers::empty(),
    ) else {
        unreachable!()
    };
    escape.is_composing = true;
    assert!(!key_down(h.root_id(), &escape));
    escape.is_composing = false;
    assert!(!key_down(named(id, "voice-retry").unwrap(), &escape));
    assert!(active().is_some());
    assert!(key_down(h.root_id(), &escape));
    assert!(active().is_none());
}

#[test]
fn transcript_is_one_edit_even_between_keystrokes() {
    let root = TestRoot::new();
    let text = RwSignal::new(String::new());
    let view = widgets::prose_editor("", "", None).update(move |event| {
        if let Some(ed) = event.editor {
            text.set(ed.doc().text().to_string());
        }
    });
    let ed = view.editor().clone();
    let _harness = HeadlessHarness::new_with_size(root, view, 460., 120.);
    ed.receive_char("A");
    let draft = Draft {
        text: "A".into(),
        selection: 1..1,
    };
    ed.receive_char("B");
    insert(&ed, &draft, "spoken text");
    assert_eq!(text.get_untracked(), "AB spoken text");
    ed.receive_char("!");
    assert_eq!(text.get_untracked(), "AB spoken text!");
    let undo = || {
        ed.doc().run_command(
            &ed,
            &Command::Edit(EditCommand::Undo),
            None,
            Modifiers::empty(),
        )
    };
    undo();
    assert_eq!(text.get_untracked(), "AB spoken text");
    undo();
    assert_eq!(text.get_untracked(), "AB");
    let draft = Draft {
        text: "AB".into(),
        selection: 0..2,
    };
    insert(&ed, &draft, "🐦");
    assert_eq!(text.get_untracked(), "🐦");
    undo();
    assert_eq!(text.get_untracked(), "AB");
}

fn named(id: ViewId, label: &str) -> Option<ViewId> {
    if id.debug_name().contains(label) {
        Some(id)
    } else {
        id.children()
            .into_iter()
            .find_map(|child| named(child, label))
    }
}

#[test]
fn download_owns_one_editor_and_never_opens_a_background_microphone() {
    let root = TestRoot::new();
    let make_box = || {
        let editor = widgets::prose_editor("", "", None);
        editor_box(editor, || (70., 90.), || false).into_view()
    };
    let first = make_box();
    let second = make_box();
    let (a, b) = (first.id(), second.id());
    let mut h = HeadlessHarness::new_with_size(
        root,
        Stack::vertical((first, second)).style(|s| s.width_full()),
        460.,
        350.,
    );
    let settle = |h: &mut HeadlessHarness| {
        for _ in 0..3 {
            h.rebuild();
            h.paint();
        }
    };
    settle(&mut h);
    let point = named(a, "voice-mic")
        .unwrap()
        .get_visual_rect_no_clip()
        .center();
    h.click(point.x, point.y);
    settle(&mut h);
    assert!(named(a, "voice-download").is_some());
    assert!(named(b, "voice-mic").unwrap().is_disabled());
    let mut session = active().unwrap();
    assert!(FOCUS.with(|f| f
        .borrow()
        .get(&session.target.id.root())
        .is_some_and(|t| t.id == session.target.id)));
    let token = session.recording.clone();
    session.phase = Phase::Downloading {
        start_recording: true,
        expanded: true,
    };
    show(Some(session));
    lost_focus(h.root_id());
    assert!(!token.cancel.load(Relaxed));
    assert!(matches!(
        active().unwrap().phase,
        Phase::Downloading {
            start_recording: false,
            expanded: false
        }
    ));
    receive(&token, Event::Installed(None));
    settle(&mut h);
    assert!(active().is_none());
    assert!(!named(b, "voice-mic").unwrap().is_disabled());
}

#[test]
fn toolbar_owns_recording_and_preview_discards_late_results() {
    let root = TestRoot::new();
    let state = crate::review::model::ReviewState::new();
    let view = widgets::prose_editor("", "", None).style(|s| s.size_full());
    let ed = view.editor().clone();
    let tabs = crate::review::markdown_toolbar::Tabs::new(&ed, || false);
    let box_view = widgets::editor_box(view, || (90., 120.), true);
    let view = tabs.view(state, box_view, 140.);
    let mut h = HeadlessHarness::new_with_size(root, view, 590., 270.);
    let settle = |h: &mut HeadlessHarness| {
        for _ in 0..3 {
            h.rebuild();
            h.paint();
        }
    };
    settle(&mut h);
    let click = |h: &mut HeadlessHarness, label: &str| {
        let r = named(h.root_id(), label).unwrap().get_visual_rect_no_clip();
        assert!(r.width() > 0. && r.height() > 0., "{label} has no area");
        h.click(r.center().x, r.center().y);
        settle(h);
    };
    click(&mut h, "voice-mic");
    assert!(matches!(active().unwrap().phase, Phase::Confirm));
    let first = active().unwrap().recording;
    click(&mut h, "voice-cancel");
    assert!(first.cancel.load(Relaxed));
    click(&mut h, "voice-mic");
    let mut s = active().unwrap();
    let second = s.recording.clone();
    s.phase = Phase::Preparing;
    s.draft = Some(Rc::new(Draft {
        text: String::new(),
        selection: 0..0,
    }));
    show(Some(s));
    receive(&first, Event::Transcript("wrong".into()));
    receive(&second, Event::Activity(Activity::Recording));
    receive(&second, Event::Activity(Activity::Level(0.8)));
    settle(&mut h);
    assert!(named(h.root_id(), "voice-meter").is_some());
    click(&mut h, "voice-stop");
    assert!(second.stop.load(Relaxed));
    assert!(matches!(active().unwrap().phase, Phase::Transcribing));
    tabs.previewing.set(true);
    settle(&mut h);
    assert!(active().is_none());
    assert!(second.cancel.load(Relaxed));
    receive(&second, Event::Transcript("too late".into()));
    assert!(ed.doc().text().is_empty());
}

#[test]
fn microphone_hover_and_focus_only_preload_installed_models() {
    for installed in [false, true] {
        let backend = service::TestBackend::start(installed);
        let root = TestRoot::new();
        let editor = widgets::prose_editor("", "", None);
        let view = editor_box(editor, || (70., 90.), || false);
        let mut h = HeadlessHarness::new_with_size(root, view, 460., 180.);
        h.rebuild();
        h.paint();
        let mic = named(h.root_id(), "voice-mic").unwrap();
        let point = mic.get_visual_rect_no_clip().center();
        let check = || {
            let tasks = backend.take_submitted();
            if installed {
                assert!(matches!(tasks.as_slice(), [(_, Task::Preload { .. })]));
            } else {
                assert!(tasks.is_empty());
            }
            assert!(active().is_none());
        };
        h.pointer_move(point.x, point.y);
        check();
        mic.request_focus();
        h.rebuild();
        check();
    }
}

#[test]
fn click_to_record_to_insert_runs_end_to_end_when_installed() {
    let backend = service::TestBackend::start(true);
    let root = TestRoot::new();
    let state = crate::review::model::ReviewState::new();
    let view = widgets::prose_editor("Intro", "", None).style(|s| s.size_full());
    let ed = view.editor().clone();
    let end = ed.doc().text().len();
    ed.cursor.set(Cursor::new(
        CursorMode::Insert(Selection::caret(end, CursorAffinity::Backward)),
        None,
        None,
    ));
    let tabs = crate::review::markdown_toolbar::Tabs::new(&ed, || false);
    let box_view = widgets::editor_box(view, || (90., 120.), true);
    let view = tabs.view(state, box_view, 140.);
    let mut h = HeadlessHarness::new_with_size(root, view, 590., 270.);
    let settle = |h: &mut HeadlessHarness| {
        for _ in 0..3 {
            h.rebuild();
            h.paint();
        }
    };
    settle(&mut h);
    let click = |h: &mut HeadlessHarness, label: &str| {
        let r = named(h.root_id(), label).unwrap().get_visual_rect_no_clip();
        assert!(r.width() > 0. && r.height() > 0., "{label} has no area");
        h.click(r.center().x, r.center().y);
        settle(h);
    };

    click(&mut h, "voice-mic");
    assert_eq!(active().unwrap().phase, Phase::Preparing);
    let submitted = backend.take_submitted();
    let Some(((token, Task::Dictate(_)), earlier)) = submitted.split_last() else {
        panic!("expected a single dictation");
    };
    assert!(earlier
        .iter()
        .all(|(_, task)| matches!(task, Task::Preload { .. })));

    receive(token, Event::Activity(Activity::Recording));
    receive(token, Event::Activity(Activity::Level(0.6)));
    settle(&mut h);
    assert!(named(h.root_id(), "voice-meter").is_some());

    click(&mut h, "voice-stop");
    assert!(token.stop.load(Relaxed));
    assert_eq!(active().unwrap().phase, Phase::Transcribing);

    receive(token, Event::Transcript("dictated text".into()));
    settle(&mut h);
    assert!(active().is_none());
    assert_eq!(ed.doc().text().to_string(), "Intro dictated text");

    ed.doc().run_command(
        &ed,
        &Command::Edit(EditCommand::Undo),
        None,
        Modifiers::empty(),
    );
    assert_eq!(ed.doc().text().to_string(), "Intro");
}

#[test]
fn stopping_during_preparing_cancels_quietly() {
    let backend = service::TestBackend::start(true);
    let (mut h, _state) = new_work_window();
    h.dispatch_event(shortcut());
    assert_eq!(active().unwrap().phase, Phase::Preparing);
    let submitted = backend.take_submitted();
    assert_eq!(submitted.len(), 1);
    let (token, _) = &submitted[0];

    // Simulate a second shortcut press while still preparing (e.g. waiting
    // on a microphone permission prompt): cancels without flashing an error.
    h.dispatch_event(shortcut());
    assert!(token.cancel.load(Relaxed));
    assert!(active().is_none());
}

#[test]
fn settings_download_starts_in_one_click() {
    let backend = service::TestBackend::start(false);
    let root = TestRoot::new();
    let view = model_control().into_view();
    let id = view.id();
    let mut h = HeadlessHarness::new_with_size(root, view, 440., 180.);
    for _ in 0..3 {
        h.rebuild();
        h.paint();
    }
    let button = named(id, "voice-get-model")
        .unwrap()
        .get_visual_rect_no_clip();
    h.click(button.center().x, button.center().y);
    for _ in 0..3 {
        h.rebuild();
        h.paint();
    }
    assert!(matches!(
        active().unwrap().phase,
        Phase::Downloading {
            start_recording: false,
            expanded: false
        }
    ));
    let submitted = backend.take_submitted();
    assert_eq!(submitted.len(), 1);
    assert!(matches!(submitted[0].1, Task::Install));
    receive(
        &submitted[0].0,
        Event::Download(Progress {
            downloaded: 35,
            total: 100,
            verifying: false,
        }),
    );
    h.rebuild();
    assert!(named(id, "35%").is_some());
    assert!(named(id, "voice-track").is_some());
    assert!(named(id, "voice-setup").is_none());
    cancel(id);
}

#[test]
fn setup_leaves_the_draft_and_toolbar_in_place() {
    let backend = service::TestBackend::start(false);
    let root = TestRoot::new();
    let state = crate::review::model::ReviewState::new();
    let view = widgets::prose_editor("My draft", "", None).style(|s| s.size_full());
    let ed = view.editor().clone();
    let tabs = crate::review::markdown_toolbar::Tabs::new(&ed, || false);
    let view = tabs.view(state, widgets::editor_box(view, || (90., 120.), true), 140.);
    let mut h = HeadlessHarness::new_with_size(root, view, 436., 300.);
    let root = h.root_id();
    let rect = |name| named(root, name).unwrap().get_visual_rect_no_clip();
    h.rebuild();
    let mic = rect("voice-mic");
    let editor = rect("markdown-toolbar-write");
    h.click(mic.center().x, mic.center().y);
    h.rebuild();
    assert_eq!(rect("voice-mic"), mic);
    assert_eq!(rect("markdown-toolbar-write"), editor);
    let card = rect("voice-setup");
    assert!(card.y0 >= mic.y1 && card.x1 <= 436. && card.x0 >= 0.);
    assert!(card.contains(rect("voice-download").center()));
    assert!(card.contains(rect("voice-cancel").center()));
    let button = rect("voice-download").center();
    h.click(button.x, button.y);
    h.rebuild();
    let tasks = backend.take_submitted();
    assert!(matches!(&tasks[..], [(_, Task::Install)]));
    let token = &tasks[0].0;
    let at = |downloaded, verifying| {
        Event::Download(Progress {
            downloaded,
            total: 700,
            verifying,
        })
    };
    receive(token, at(245, false));
    h.rebuild();
    assert_eq!(rect("voice-progress"), mic);
    assert_eq!(rect("markdown-toolbar-write"), editor);
    assert!(named(root, "35%").is_some());
    assert!((rect("voice-fill").width() - 0.35 * rect("voice-track").width()).abs() < 1.);

    h.click(mic.center().x, mic.center().y);
    h.rebuild();
    assert!(named(root, "voice-setup").is_none());
    assert!(named(root, "voice-ring").is_some());
    assert_eq!(rect("markdown-toolbar-write"), editor);
    receive(token, at(630, false));
    h.click(mic.center().x, mic.center().y);
    h.rebuild();
    assert!(named(root, "90%").is_some());
    assert!(backend.take_submitted().is_empty());
    receive(token, at(700, true));
    h.rebuild();
    assert!(named(root, "Verifying speech model").is_some());
    assert!(named(root, "90%").is_none());
    let button = rect("voice-cancel").center();
    h.click(button.x, button.y);
    h.rebuild();
    assert!(token.cancel.load(Relaxed));
    receive(token, Event::Installed(None));
    assert!(active().is_none());
    assert!(backend.take_submitted().is_empty());
    assert_eq!(rect("voice-mic"), mic);
    assert_eq!(ed.doc().text().to_string(), "My draft");
}

#[test]
fn outside_press_dismisses_only_unconfirmed_setup() {
    let backend = service::TestBackend::start(false);
    let (mut h, state) = new_work_window();
    let root = h.root_id();
    let point = |name| {
        named(root, name)
            .unwrap()
            .get_visual_rect_no_clip()
            .center()
    };
    h.dispatch_event(shortcut());
    h.rebuild();
    let message = point("new-work-message");
    h.click(message.x, message.y);
    h.rebuild();
    assert!(active().is_none());
    assert!(backend.take_submitted().is_empty());
    assert!(state.new_work.open.get_untracked());

    h.dispatch_event(shortcut());
    h.rebuild();
    let download = point("voice-download");
    h.click(download.x, download.y);
    h.rebuild();
    let tasks = backend.take_submitted();
    assert!(matches!(&tasks[..], [(_, Task::Install)]));
    h.click(message.x, message.y);
    h.rebuild();
    assert!(matches!(
        active().unwrap().phase,
        Phase::Downloading {
            start_recording: true,
            expanded: false
        }
    ));
    let token = &tasks[0].0;
    receive(token, Event::Installed(None));
    assert!(matches!(
        &backend.take_submitted()[..],
        [(_, Task::Dictate(_))]
    ));
    cancel(active().unwrap().target.id);
}

#[test]
fn tab_reaches_setup_actions_without_editing_the_draft() {
    let backend = service::TestBackend::start(false);
    let (mut h, state) = new_work_window();
    h.dispatch_event(shortcut());
    h.rebuild();
    let tab = |h: &mut HeadlessHarness, modifiers, button| {
        h.dispatch_event(key(Code::Tab, Key::Named(NamedKey::Tab), modifiers));
        h.rebuild();
        assert!(
            h.is_focused(named(h.root_id(), button).unwrap()),
            "{button}"
        );
    };
    tab(&mut h, Modifiers::empty(), "voice-cancel");
    tab(&mut h, Modifiers::empty(), "voice-download");
    tab(&mut h, Modifiers::SHIFT, "voice-cancel");
    assert!(state.new_work.text.get_untracked().is_empty());
    h.dispatch_event(key(
        Code::Escape,
        Key::Named(NamedKey::Escape),
        Modifiers::empty(),
    ));
    h.rebuild();
    assert!(active().is_none());
    h.dispatch_event(shortcut());
    h.rebuild();
    tab(&mut h, Modifiers::SHIFT, "voice-download");
    h.dispatch_event(key(
        Code::Enter,
        Key::Named(NamedKey::Enter),
        Modifiers::empty(),
    ));
    h.rebuild();
    assert!(matches!(
        &backend.take_submitted()[..],
        [(_, Task::Install)]
    ));
    assert!(state.new_work.text.get_untracked().is_empty());
    cancel(active().unwrap().target.id);
}
