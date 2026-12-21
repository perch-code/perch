use super::*;
use crate::icons::SidebarIcon;
use crate::review::cards::tip_with;
use crate::theme;
use crate::ui::widgets::{action_button, icon_button};
use floem::views::{canvas, dyn_container, Label};

pub fn model_control() -> impl IntoView {
    let id = ViewId::new();
    Stack::from_iter_with_id(id, [control(Target { id, editor: None })], None)
        .on_cleanup(move || cancel(id))
        .style(|s| s.min_width(0.0).max_width(300.0))
}

fn note(text: impl Into<String>) -> impl IntoView {
    Label::new(text.into()).style(|s| {
        s.font_size(theme::TEXT_META)
            .color(theme::fg_muted())
            .text_wrap()
            .min_width(0.0)
    })
}

fn meter() -> impl IntoView {
    canvas(move |cx, size| {
        let levels = LEVELS.with(|l| l.get());
        for (i, level) in levels.iter().enumerate() {
            let h = (size.height - 2.) * f64::from(*level) + 2.;
            let x = i as f64 * 3.5;
            let y = (size.height - h) / 2.;
            let bar = floem::kurbo::RoundedRect::new(x, y, x + 2., y + h, 1.);
            cx.fill(&bar, theme::accent(), 0.);
        }
    })
    .debug_name("voice-meter")
    .style(|s| s.size(77., 16.))
}

fn settings(target: Target, busy: bool) -> impl IntoView {
    let models = service::models();
    let installed = models.installed();
    let vad = models.vad_installed();
    let can_delete = installed || vad || models.has_files();
    let status = match (installed, vad) {
        (true, true) => "Downloaded · ~700 MB with Silero VAD",
        (true, false) => "Downloaded · Silence filter unavailable",
        (false, _) if can_delete => "Incomplete download",
        (false, _) => "Not downloaded",
    };
    let mut buttons = vec![];
    if !installed || !vad {
        let download = target.clone();
        buttons.push(
            action_button(
                || "Download".into(),
                "voice-get-model",
                false,
                move || !busy,
                move || download.begin(None),
            )
            .into_any(),
        );
    }
    if can_delete {
        buttons.push(
            action_button(
                || "Delete".into(),
                "voice-delete",
                false,
                move || !busy,
                move || target.delete(),
            )
            .into_any(),
        );
    }
    Stack::vertical((
        note(status),
        Stack::horizontal_from_iter(buttons).style(|s| s.gap(5.)),
    ))
    .style(|s| s.items_end().gap(4.).min_width(0.))
}

pub(super) fn control(target: Target) -> impl IntoView {
    let id = target.id;
    dyn_container(
        move || {
            SESSION.with(|state| match state.get() {
                Some(s) if s.target.id == id => (Some(s.phase), false),
                Some(s) => (None, !matches!(s.phase, Phase::Error(..))),
                _ => (None, false),
            })
        },
        move |(phase, busy)| {
            let target = target.clone();
            let own = move || active().filter(|s| s.target.id == id);
            let mut items = Vec::new();
            match phase {
                None => {
                    let Some(ed) = target.editor.as_ref() else {
                        return settings(target, busy).into_any();
                    };
                    let disabled = ed.read_only;
                    let preload = move || {
                        if !busy && !disabled.get_untracked() && service::installed() {
                            let filter_silence = CONFIG.with_borrow(|c| c.filter_silence);
                            service::submit(
                                &Recording::default(),
                                Task::Preload { filter_silence },
                            );
                        }
                    };
                    return tip_with(
                        icon_button(
                            || SidebarIcon::Mic,
                            theme::fg_muted,
                            move || target.begin(None),
                        )
                        .debug_name("voice-mic")
                        .on_event_cont(el::PointerEnter, move |_, _| preload())
                        .on_event_cont(el::FocusGained, move |_, _| preload())
                        .style(move |s| {
                            s.keyboard_navigable()
                                .focus_visible(|s| {
                                    s.outline(2.0).outline_color(theme::accent_ring())
                                })
                                .set_disabled(busy || disabled.get())
                                .apply_if(busy || disabled.get(), |s| s.opacity(0.42_f32))
                        }),
                        || keymap::tip("Voice input", Action::Dictation),
                    )
                    .into_any();
                }
                Some(Phase::Confirm) => {
                    items.push(
                        note(
                            "Download Parakeet Unified English 0.6B (~700 MB) from huggingface.co?",
                        )
                        .style(|s| s.max_width(255.))
                        .into_any(),
                    );
                    items.push(
                        action_button(
                            || "Download".into(),
                            "voice-download",
                            true,
                            || true,
                            move || {
                                if let Some(mut s) = own().filter(|s| s.phase == Phase::Confirm) {
                                    PROGRESS.with(|p| p.set("Downloading…".into()));
                                    s.target.focus_editor();
                                    s.phase = Phase::Downloading {
                                        start_recording: s.target.editor.is_some(),
                                    };
                                    s.submit(Task::Install);
                                }
                            },
                        )
                        .into_any(),
                    );
                }
                Some(Phase::Deleting) => return note("Deleting…").into_any(),
                Some(Phase::Downloading { .. }) => items.push(
                    Label::derived(|| PROGRESS.with(|p| p.get()))
                        .style(|s| s.font_size(theme::TEXT_META).color(theme::fg_muted()))
                        .into_any(),
                ),
                Some(Phase::Preparing) => items.push(note("Preparing…").into_any()),
                Some(Phase::Recording) => {
                    if let Some(message) = own().and_then(|s| s.warning) {
                        items.push(
                            tip_with(note("Silence filter off"), move || message.clone())
                                .into_any(),
                        );
                    }
                    items.push(meter().into_any());
                    items.push(
                        tip_with(
                            icon_button(
                                || SidebarIcon::Stop,
                                theme::closed,
                                move || {
                                    if let Some(s) = own() {
                                        s.target.focus_editor();
                                        s.stop();
                                    }
                                },
                            )
                            .debug_name("voice-stop"),
                            || keymap::tip("Stop and insert", Action::Dictation),
                        )
                        .into_any(),
                    );
                }
                Some(Phase::Transcribing) => items.push(note("Transcribing…").into_any()),
                Some(Phase::Error(message, retry)) => {
                    items.push(
                        note(message)
                            .debug_name("voice-error")
                            .style(|s| s.max_width(255.).color(theme::closed()))
                            .into_any(),
                    );
                    if retry != Retry::None {
                        items.push(
                            action_button(
                                || "Retry".into(),
                                "voice-retry",
                                false,
                                || true,
                                move || match retry {
                                    Retry::Delete => target.delete(),
                                    Retry::Begin => target.begin(None),
                                    Retry::None => {}
                                },
                            )
                            .into_any(),
                        );
                    }
                }
            }
            items.push(
                tip_with(
                    icon_button(|| SidebarIcon::Close, theme::fg_muted, move || cancel(id))
                        .debug_name("voice-cancel"),
                    || "Cancel voice input (Esc)".into(),
                )
                .into_any(),
            );
            Stack::horizontal_from_iter(items)
                .style(|s| {
                    s.items_center()
                        .min_width(0.)
                        .gap(4.)
                        .padding_left(6.)
                        .background(theme::canvas_subtle())
                        .border_radius(12.)
                        .flex_wrap(floem::style::FlexWrap::Wrap)
                        .justify_end()
                })
                .into_any()
        },
    )
    .style(|s| s.min_width(0.).max_width_full())
}
