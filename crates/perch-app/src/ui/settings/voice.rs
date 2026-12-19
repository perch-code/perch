//! Local speech recognition and the devices and keys that control it.

use std::rc::Rc;

use floem::prelude::IntoView;
use perch_core::config::VoiceInputMode;
use perch_core::Setting;

use super::controls::{choices, dropdown, select, toggle};
use super::{Group, Page, Row};

pub(super) fn groups(page: &Page) -> Vec<Group> {
    let page = &page.here();
    vec![
        Group::new("Dictation", vec![microphone(page), shortcut_mode(page)]),
        Group::new("On this computer", vec![model(), filter_silence(page)]),
    ]
}

fn model() -> Row {
    Row::new(
        "voice-model",
        "Speech model",
        || "Parakeet Unified English 0.6B (~700 MB from huggingface.co) transcribes speech on this computer. Audio stays here, even over SSH.".into(),
        || crate::voice::model_control().into_any(),
    )
    .keywords(&["download", "delete", "offline", "silero", "dictation"])
}

fn microphone(page: &Page) -> Row {
    const DEFAULT: &str = "System default";
    let page = page.clone();
    Row::new(
        "voice-microphone",
        "Microphone",
        || "If this microphone is disconnected, Perch uses the system default.".into(),
        move || {
            let (label, menu, enabled) = (page.clone(), page.clone(), page.clone());
            select(
                move || {
                    label.with_config(|c| {
                        c.voice.microphone.clone().unwrap_or_else(|| DEFAULT.into())
                    })
                },
                // Enumerate only when opening the menu, so newly connected
                // devices appear and a settings search never probes hardware.
                move || {
                    let current = menu.with_config(|c| c.voice.microphone.clone());
                    let mut options = vec![(DEFAULT.into(), None)];
                    options.extend(
                        perch_voice::audio::microphones()
                            .into_iter()
                            .map(|name| (name.clone(), Some(name))),
                    );
                    let write = menu.clone();
                    choices(
                        options,
                        &current,
                        Rc::new(move |name| {
                            if write.writable() {
                                write.write(Setting::VoiceMicrophone(name));
                            }
                        }),
                    )
                },
                move || enabled.writable(),
                "settings-voice-microphone",
            )
            .into_any()
        },
    )
    .keywords(&["voice.microphone", "input device", "audio"])
    .reset("voice.microphone", Setting::VoiceMicrophone(None))
}

fn shortcut_mode(page: &Page) -> Row {
    let page = page.clone();
    Row::new(
        "voice-mode",
        "Dictation shortcut mode",
        || "In Auto, tap to start or stop, or hold while speaking. Change Voice Input in Keyboard shortcuts to pick another key.".into(),
        move || {
            dropdown(
                &page,
                |page| {
                    (
                        vec![
                            ("Auto (tap or hold)".into(), VoiceInputMode::Auto),
                            ("Tap to toggle".into(), VoiceInputMode::Toggle),
                            ("Hold to talk".into(), VoiceInputMode::PushToTalk),
                        ],
                        page.with_config(|c| c.voice.input_mode),
                    )
                },
                |mode| Setting::VoiceInputMode(Some(mode)),
                "settings-voice-mode",
            )
        },
    )
    .keywords(&["voice.input_mode", "push to talk", "push_to_talk", "toggle"])
    .reset("voice.input_mode", Setting::VoiceInputMode(None))
}

fn filter_silence(page: &Page) -> Row {
    let page = page.clone();
    Row::new(
        "voice-filter-silence",
        "Silence filtering",
        || "Use Silero VAD to skip pauses during dictation.".into(),
        move || {
            let (read, enabled, write) = (page.clone(), page.clone(), page.clone());
            toggle(
                move || read.with_config(|c| c.voice.filter_silence),
                move || enabled.writable(),
                move |on| write.write(Setting::VoiceFilterSilence((!on).then_some(false))),
                "settings-voice-filter-silence",
            )
            .into_any()
        },
    )
    .keywords(&["voice.filter_silence", "speech detection"])
    .reset("voice.filter_silence", Setting::VoiceFilterSilence(None))
}

#[cfg(test)]
mod tests {
    use floem::reactive::SignalUpdate;

    use super::super::tests::{click, goes_dark, open_on, pick, settle, shown, window, written};
    use super::super::Section;
    use super::*;

    #[test]
    fn voice_controls_edit_local_preferences_and_appear_in_search() {
        let (mut harness, state, mut commands) =
            window(1400.0, 900.0, "[voice]\nmicrophone = \"Headset\"\n");
        open_on(&mut harness, state, Section::Voice);
        assert!(shown(&harness, "settings-row:voice-model"));
        assert!(shown(&harness, "settings-voice-microphone"));
        assert!(shown(&harness, "settings-reset:voice-microphone"));
        click(&mut harness, "settings-reset:voice-microphone");
        pick(&mut harness, "settings-voice-mode", "Hold to talk");
        click(&mut harness, "settings-voice-filter-silence");
        assert_eq!(
            written(&mut commands),
            vec![
                Setting::VoiceMicrophone(None),
                Setting::VoiceInputMode(Some(VoiceInputMode::PushToTalk)),
                Setting::VoiceFilterSilence(Some(false)),
            ]
        );
        goes_dark(&mut harness);
        state.settings.query.set("push to talk".into());
        settle(&mut harness);
        assert!(shown(&harness, "settings-voice-mode"));
        assert!(!shown(&harness, "settings-voice-microphone"));
    }
}
