use super::*;
use crate::icons::SidebarIcon;
use crate::review::cards::tip_with;
use crate::theme;
use crate::ui::widgets::{
    action_button, action_button_with_icon, icon_button, on_press, popover_position, progress_bar,
    progress_ring, POPOVER_EDGE,
};
use floem::reactive::Memo;
use floem::views::{canvas, dyn_container, Label, Overlay};
use floem::AnyView;

pub fn model_control() -> impl IntoView {
    let id = ViewId::new();
    Stack::from_iter_with_id(
        id,
        [control(Target {
            id,
            controls: id,
            editor: None,
        })],
        None,
    )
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

fn speech_model() -> impl IntoView {
    let waveform = canvas(|cx, size| {
        for (i, height) in [4., 10., 18., 8., 14., 6.].into_iter().enumerate() {
            let x = 7. + i as f64 * 4.;
            let y = (size.height - height) / 2.;
            let bar = floem::kurbo::RoundedRect::new(x, y, x + 2., y + height, 1.);
            cx.fill(&bar, theme::running(), 0.);
        }
    })
    .style(|s| {
        s.size(36., 36.)
            .flex_shrink(0.0_f32)
            .border_radius(8.)
            .background(theme::running().with_alpha(0.1))
    });
    let details = Stack::vertical((
        Label::new("Parakeet Unified English 0.6B").style(|s| {
            s.font_size(theme::TEXT_META)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .text_wrap()
        }),
        note("~700 MB  ·  huggingface.co").style(|s| s.font_size(theme::TEXT_BADGE)),
    ))
    .style(|s| s.min_width(0.).gap(3.));
    Stack::horizontal((waveform, details)).style(|s| {
        s.width_full()
            .items_center()
            .gap(10.)
            .padding(10.)
            .background(theme::fg().with_alpha(0.045))
            .border_radius(8.)
    })
}

/// Keep both stages of setup out of the formatting row. The overlay
/// follows the mic even inside a scrolling comment or another popover.
fn popover(anchor: ViewId, content: impl IntoView + 'static) -> impl IntoView {
    const WIDTH: f64 = 330.;
    let panel = Overlay::new(content)
        .on_event_stop(el::Click, |_, _| {})
        .debug_name("voice-setup");
    let panel_id = panel.id();
    let placement = RwSignal::new((0., 0., WIDTH));
    panel
        .on_event_cont(el::UpdatePhaseBoxTreeCommit, move |_, _| {
            let window = anchor.root().get_size().unwrap_or_default();
            let width = WIDTH.min(window.width - POPOVER_EDGE * 2.).max(0.);
            let size = panel_id.get_layout_rect().size();
            let (x, y) = popover_position(anchor.get_visual_rect_no_clip(), size, window);
            if placement.get_untracked() != (x, y, width) {
                placement.set((x, y, width));
            }
        })
        .style(move |s| {
            let (x, y, width) = placement.get();
            crate::ui::menu::surface(s)
                .fixed()
                .inset_left(x)
                .inset_top(y)
                .width(width)
                .padding(16.)
        })
}

fn setup(target: Target) -> impl IntoView {
    let id = target.id;
    let confirmation = move || active().filter(|s| s.target.id == id && s.phase == Phase::Confirm);
    let dismiss = move || {
        if let Some(s) = confirmation() {
            s.target.focus_editor();
            cancel(id);
        }
    };
    let mic = icon_button(|| SidebarIcon::Mic, theme::running, dismiss)
        .debug_name("voice-mic")
        .style(|s| s.background(theme::running().with_alpha(0.1)));
    let heading = Stack::vertical((
        Label::new("Set up dictation").style(|s| {
            s.font_size(theme::TEXT_SECTION_TITLE)
                .font_weight(theme::weight_strong())
                .color(theme::fg())
        }),
        note("Your audio stays on this device."),
    ))
    .style(|s| s.width_full().gap(4.));
    let actions = Stack::horizontal((
        action_button(|| "Not now".into(), "voice-cancel", false, || true, dismiss),
        action_button_with_icon(
            || SidebarIcon::Download,
            || "Download & record".into(),
            "voice-download",
            true,
            || true,
            move || {
                if let Some(s) = confirmation() {
                    s.install();
                }
            },
        ),
    ))
    .style(|s| {
        s.width_full()
            .justify_end()
            .gap(8.)
            .flex_wrap(floem::style::FlexWrap::Wrap)
    });
    let card =
        Stack::vertical((heading, speech_model(), actions)).style(|s| s.width_full().gap(14.));
    Stack::new((mic, popover(target.controls, card)))
}

fn progress() -> Option<Progress> {
    PROGRESS.with(|p| p.get())
}

fn verifying() -> bool {
    progress().is_some_and(|p| p.verifying)
}

fn download_status() -> &'static str {
    if verifying() {
        "Verifying speech model"
    } else {
        "Downloading speech model"
    }
}

fn download_bar() -> impl IntoView {
    progress_bar(|| progress().map_or(0, percentage), "voice-fill").debug_name("voice-track")
}

fn percentage(p: Progress) -> u8 {
    (p.downloaded * 100).checked_div(p.total).unwrap_or(0) as u8
}

fn download(target: Target, start_recording: bool, expanded: bool) -> AnyView {
    let id = target.id;
    let anchor = target.controls;
    let percent = Memo::new(move |_| progress().filter(|p| !p.verifying).map(percentage));
    // Settings has a dedicated column for the controls and never starts recording.
    if target.editor.is_none() {
        let status = Label::derived(move || match percent.get() {
            Some(p) => format!("Downloading · {p}%"),
            None if verifying() => "Verifying…".to_string(),
            None => "Downloading…".to_string(),
        })
        .style(|s| s.font_size(theme::TEXT_META).color(theme::fg_muted()));
        return Stack::horizontal((
            Stack::vertical((status, download_bar())).style(|s| s.width(148.).gap(5.)),
            action_button(
                || "Cancel".into(),
                "voice-cancel",
                false,
                || true,
                move || cancel(id),
            ),
        ))
        .style(|s| s.items_center().gap(10.))
        .into_any();
    }

    let trigger = on_press(
        Container::new(progress_ring(percent, "voice-ring").style(|s| s.size(18., 18.))),
        move || {
            if let Some(mut s) = active().filter(|s| s.target.id == id) {
                if let Phase::Downloading { expanded, .. } = &mut s.phase {
                    *expanded = !*expanded;
                    s.target.focus_editor();
                    show(Some(s));
                }
            }
        },
    )
    .debug_name("voice-progress")
    .style(move |s| {
        s.size(26., 26.)
            .items_center()
            .justify_center()
            .border_radius(13.)
            .apply_if(expanded, |s| s.background(theme::running().with_alpha(0.1)))
            .hover(|s| s.background(theme::badge_bg()))
    });
    if !expanded {
        return tip_with(trigger, move || match percent.get() {
            Some(p) => format!("{} · {p}%", download_status()),
            None => download_status().into(),
        })
        .into_any();
    }
    let heading = Stack::horizontal((
        Label::derived(|| download_status().to_string()).style(|s| {
            s.font_size(theme::TEXT_BODY)
                .font_weight(theme::weight_strong())
                .color(theme::fg())
                .flex_grow(1.0_f32)
                .min_width(0.)
                .text_wrap()
        }),
        Label::derived(move || percent.get().map_or_else(String::new, |p| format!("{p}%"))).style(
            |s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::running())
                    .font_weight(theme::weight_emphasis())
                    .flex_shrink(0.0_f32)
            },
        ),
    ))
    .style(|s| s.width_full().items_center().gap(8.));
    let bar = download_bar().style(|s| s.height(6.).border_radius(3.));
    let footer = Stack::horizontal((
        note(if start_recording {
            "Recording starts after setup."
        } else {
            "You can dictate after setup."
        })
        .style(|s| s.flex_grow(1.0_f32)),
        action_button(
            || "Cancel".into(),
            "voice-cancel",
            false,
            || true,
            move || {
                target.focus_editor();
                cancel(id);
            },
        ),
    ))
    .style(|s| s.width_full().items_center().gap(8.));
    let card = Stack::vertical((heading, bar, footer)).style(|s| s.width_full().gap(12.));
    Stack::new((trigger, popover(anchor, card))).into_any()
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
                Some(Phase::Confirm) => return setup(target).into_any(),
                Some(Phase::Deleting) => return note("Deleting…").into_any(),
                Some(Phase::Downloading {
                    start_recording,
                    expanded,
                }) => {
                    return download(target, start_recording, expanded);
                }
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
