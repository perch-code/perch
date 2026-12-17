//! The connection to a host. While the window is empty the connection
//! has the main pane. With work open, progress sits beside the host in
//! the drawer. Anything that needs attention keeps its actions in sight
//! across the foot of the window, even when the drawer is shut.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use floem::action::TimerToken;
use floem::prelude::*;
use floem::reactive::{Effect, Memo, SignalGet, SignalUpdate, SignalWith};
use floem::views::{dyn_container, Container, Decorators, Empty, Stack};

use crate::backend::{Backend, EngineLink, Status};
use crate::icons::SidebarIcon;
use crate::state::AppState;
use crate::theme;
use crate::ui::widgets::{self, action_button, sidebar_glyph};
use perch_engine::host::HostCheck;
use perch_engine::wire::remote::other_said;

/// The open footer popover's outside-click anchor and focus target.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LinkDetails {
    pub anchor: floem::ViewId,
    pub opener: floem::ViewId,
}

/// Only changes of placement should rebuild a pane or a footer control.
/// In particular, uploading another chunk must leave an open review and
/// the reader's disclosure of the connection details alone.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Placement {
    PaneProgress,
    PaneWarning,
    Footer,
    Banner,
}

pub(super) fn placement(state: AppState) -> Option<Placement> {
    state.link.with(|link| {
        let link = link.as_ref()?;
        if matches!(link, EngineLink::Up { other: None, .. })
            && !state
                .host_checks
                .with(|checks| perch_engine::host::needs_setup(checks))
        {
            return None;
        }
        let working = state.new_work.open.get()
            || state.review.get().is_some_and(|review| review.is_showing());
        // Keep the ways to sign in and add a repository available.
        let onboarding = state.status.with(|s| matches!(s, Status::NoToken { .. }))
            || (state.repos_known.get() && state.repos.with(Vec::is_empty));
        match link {
            EngineLink::Connecting { .. }
            | EngineLink::Installing { .. }
            | EngineLink::Restarting { .. } => Some(if working || onboarding {
                Placement::Footer
            } else {
                Placement::PaneProgress
            }),
            EngineLink::Down { .. } | EngineLink::Up { .. } => Some(if working || onboarding {
                Placement::Banner
            } else {
                Placement::PaneWarning
            }),
        }
    })
}

/// Ceiling to whole seconds so sub-second waits display as 1s rather than 0s.
fn retry_seconds(remaining: Duration) -> u64 {
    if remaining.is_zero() {
        return 0;
    }
    remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)
}

/// The warning and its reason, if any.
#[cfg(test)]
pub fn said(link: &EngineLink, checks: &[HostCheck]) -> Option<(String, Option<String>)> {
    said_with_countdown(link, checks, None)
}

fn said_with_countdown(
    link: &EngineLink,
    checks: &[HostCheck],
    remaining: Option<Duration>,
) -> Option<(String, Option<String>)> {
    match link {
        EngineLink::Up {
            host, other: None, ..
        } => needs_setup(link, checks).then(|| {
            let missing: Vec<&str> = checks
                .iter()
                .filter(|check| check.blocks())
                .map(|check| check.detail.as_str())
                .collect();
            (format!("{host} needs setup."), Some(missing.join(" ")))
        }),
        EngineLink::Up {
            host,
            other: Some(other),
            ..
        } => Some((other_said(host, other), None)),
        EngineLink::Connecting { .. }
        | EngineLink::Installing { .. }
        | EngineLink::Restarting { .. } => None,
        EngineLink::Down {
            host,
            why,
            other: Some(other),
            ..
        } => Some((
            other_said(host, other),
            Some(why.clone()).filter(|why| !why.is_empty()),
        )),
        EngineLink::Down {
            host,
            why,
            retry_in,
            ever,
            other: None,
            retrying,
        } => {
            let secs = (!*retrying)
                .then(|| retry_in.map(|w| retry_seconds(remaining.unwrap_or(w))))
                .flatten();
            let headline = match (ever, *retrying, secs) {
                (true, true, _) | (true, false, Some(0)) => {
                    format!("Disconnected from {host}. Reconnecting…")
                }
                (false, true, _) | (false, false, Some(0)) => {
                    format!("Can't connect to {host}. Trying again…")
                }
                (true, false, Some(secs)) => {
                    format!("Disconnected from {host}. Retrying in {secs}s…")
                }
                (false, false, Some(secs)) => {
                    format!("Can't connect to {host}. Retrying in {secs}s…")
                }
                (_, false, None) => format!("Perch can't connect to {host}."),
            };
            Some((headline, Some(why.clone()).filter(|why| !why.is_empty())))
        }
    }
}

/// Whether the warning offers Settings: connected to the app's own build,
/// which found something required missing. Another build's warning takes
/// precedence.
fn needs_setup(link: &EngineLink, checks: &[HostCheck]) -> bool {
    matches!(link, EngineLink::Up { other: None, .. }) && perch_engine::host::needs_setup(checks)
}

/// Whether the reader can ask for a try now.
fn can_retry(link: &EngineLink) -> bool {
    matches!(link, EngineLink::Down { .. })
}

/// Whether the reader can restart the host's engine: another build than
/// the app's, left running.
fn can_restart(link: &EngineLink) -> bool {
    matches!(
        link,
        EngineLink::Up { other: Some(_), .. } | EngineLink::Down { other: Some(_), .. }
    )
}

fn schedule_countdown(
    deadline: Instant,
    expected_gen: u64,
    generation: Rc<Cell<u64>>,
    timer: Rc<Cell<Option<TimerToken>>>,
    remaining: RwSignal<Option<Duration>>,
) {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return;
    }
    let step = if left.subsec_nanos() == 0 {
        Duration::from_secs(1)
    } else {
        Duration::from_nanos(u64::from(left.subsec_nanos())) + Duration::from_millis(5)
    };
    let next_timer = timer.clone();
    let token = floem::action::exec_after(step, move |_| {
        if generation.get() != expected_gen || remaining.try_get_untracked().is_none() {
            return;
        }
        next_timer.set(None);
        let now_left = deadline.saturating_duration_since(Instant::now());
        remaining.set(Some(now_left));
        if !now_left.is_zero() {
            schedule_countdown(deadline, expected_gen, generation, next_timer, remaining);
        }
    });
    if token != TimerToken::INVALID {
        timer.set(Some(token));
    }
}

/// Keep the deadline as the reader opens or closes an item and the
/// warning moves between the empty pane and the bottom of the window.
pub(super) fn retry_at(state: AppState) -> Memo<Option<Instant>> {
    Memo::new(move |_| {
        state.link.with(|link| match link {
            Some(EngineLink::Down {
                retry_in: Some(wait),
                retrying: false,
                other: None,
                ..
            }) => Some(Instant::now() + *wait),
            _ => None,
        })
    })
}

pub(super) fn warning(
    state: AppState,
    backend: Rc<Backend>,
    deadline: Memo<Option<Instant>>,
    centered: bool,
) -> impl IntoView {
    let remaining = RwSignal::new(None::<Duration>);
    let timer = Rc::new(Cell::new(None::<TimerToken>));
    let generation = Rc::new(Cell::new(0u64));
    Effect::new({
        let timer = timer.clone();
        let generation = generation.clone();
        move |_| {
            if let Some(pending) = timer.take() {
                pending.cancel();
            }
            let expected_gen = generation.get().wrapping_add(1);
            generation.set(expected_gen);
            let deadline = deadline.get();
            remaining.set(deadline.map(|at| at.saturating_duration_since(Instant::now())));
            if let Some(at) = deadline {
                schedule_countdown(
                    at,
                    expected_gen,
                    generation.clone(),
                    timer.clone(),
                    remaining,
                );
            }
        }
    });
    let said_now = Memo::new(move |_| {
        let left = remaining.get();
        state.host_checks.with(|checks| {
            state.link.with(|link| {
                link.as_ref()
                    .and_then(|link| said_with_countdown(link, checks, left))
            })
        })
    });
    let setup = move || {
        state.host_checks.with(|checks| {
            state
                .link
                .with(|link| link.as_ref().is_some_and(|link| needs_setup(link, checks)))
        })
    };
    let headline = move || said_now.get().map(|(s, _)| s).unwrap_or_default();
    let why = move || said_now.get().and_then(|(_, why)| why).unwrap_or_default();
    let retry = move || state.link.with(|link| link.as_ref().is_some_and(can_retry));
    let restart = move || {
        state
            .link
            .with(|link| link.as_ref().is_some_and(can_restart))
    };
    let restarter = backend.clone();
    let has_reason = move || said_now.with(|text| matches!(text, Some((_, Some(_)))));
    let icon = sidebar_glyph(SidebarIcon::Warning, theme::notice_fg);
    let messages = Stack::vertical((
        Label::derived(headline)
            .debug_name("link-banner-headline")
            .style(move |s| {
                s.font_size(if centered {
                    theme::TEXT_SECTION_TITLE
                } else {
                    theme::TEXT_META
                })
                .font_weight(theme::weight_emphasis())
                .color(if centered {
                    theme::fg()
                } else {
                    theme::notice_fg()
                })
                .text_wrap()
                .apply_if(centered, |s| {
                    s.width_full().text_align(floem::text::Alignment::Center)
                })
            }),
        Label::derived(why)
            .debug_name("link-banner-why")
            .style(move |s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg_muted())
                    .text_wrap()
                    .apply_if(centered, |s| {
                        s.width_full().text_align(floem::text::Alignment::Center)
                    })
                    .apply_if(!has_reason(), |s| s.hide())
            }),
    ));
    let actions = Stack::horizontal((
        action_button(
            || "Reconnect".to_string(),
            "link-reconnect",
            false,
            || true,
            move || backend.reconnect(),
        )
        .style(move |s| s.apply_if(!retry(), |s| s.hide())),
        action_button(
            || "Restart".to_string(),
            "link-restart",
            false,
            || true,
            move || restarter.restart_engine(),
        )
        .style(move |s| s.apply_if(!restart(), |s| s.hide())),
        action_button(
            || "Open Settings".to_string(),
            "link-settings",
            false,
            || true,
            move || {
                state
                    .settings
                    .section
                    .set(crate::ui::settings::Section::Environment);
                crate::ui::settings::show(state, None);
            },
        )
        .style(move |s| s.apply_if(!setup(), |s| s.hide())),
    ))
    .style(|s| s.gap(8.0).flex_shrink(0.0_f32));
    let view = if centered {
        Stack::vertical((
            Container::new(icon.style(|s| s.size(20.0, 20.0)))
                .style(|s| round_icon(s).background(theme::notice_bg())),
            messages.style(|s| s.items_center().gap(6.0).width(480.0).max_width_full()),
            actions,
        ))
        .debug_name("link-problem")
        .style(|s| {
            s.size_full()
                .items_center()
                .justify_center()
                .gap(14.0)
                .padding(24.0)
        })
    } else {
        Stack::horizontal((
            icon.style(|s| s.size(16.0, 16.0).flex_shrink(0.0_f32)),
            messages.style(|s| s.gap(2.0).min_width(0.0).flex_grow(1.0_f32).flex_basis(0.0)),
            actions,
        ))
        .debug_name("link-banner")
        .style(|s| {
            s.items_center()
                .width_full()
                .flex_shrink(0.0_f32)
                .gap(10.0)
                .padding_horiz(14.0)
                .padding_vert(6.0)
                .border_top(1.0)
                .border_color(theme::notice_border())
                .background(theme::canvas())
        })
    };
    view.on_cleanup(move || {
        generation.set(generation.get().wrapping_add(1));
        if let Some(pending) = timer.take() {
            pending.cancel();
        }
    })
}

fn round_icon(s: floem::style::Style) -> floem::style::Style {
    s.size(44.0, 44.0)
        .border_radius(22.0)
        .items_center()
        .justify_center()
}

/// The short label is for the footer. Keep the actual SSH destination
/// and build in the details, even when the window uses a short host tag.
#[derive(Clone, PartialEq)]
struct Activity {
    title: String,
    icon: SidebarIcon,
    phase: String,
    short: &'static str,
    details: String,
}

fn activity(state: AppState) -> Memo<Activity> {
    Memo::new(move |_| {
        state.link.with(|link| {
            let host = link.as_ref().map(EngineLink::host).unwrap_or_default();
            let name = crate::windows::host_tag(host);
            match link {
                Some(EngineLink::Installing {
                    build, progress, ..
                }) => {
                    let phase = progress
                        .as_ref()
                        .map(|p| p.phase.as_str())
                        .unwrap_or_default();
                    let (label, short, icon) = match phase {
                        "Uploading perchd" => {
                            ("Uploading remote engine", "Uploading", SidebarIcon::Upload)
                        }
                        "Checking what arrived" => {
                            ("Verifying upload", "Verifying", SidebarIcon::Shield)
                        }
                        "Building perchd from source" => (
                            "Building remote engine from source",
                            "Building",
                            SidebarIcon::Server,
                        ),
                        "Unpacking perchd" => {
                            ("Unpacking remote engine", "Unpacking", SidebarIcon::Server)
                        }
                        "Connecting for upload" => {
                            ("Connecting for upload", "Connecting", SidebarIcon::Server)
                        }
                        "" => ("Preparing remote engine", "Preparing", SidebarIcon::Server),
                        other => (other, "Installing", SidebarIcon::Server),
                    };
                    Activity {
                        title: format!("Setting up Perch on {name}"),
                        icon,
                        phase: label.to_string(),
                        short,
                        details: format!("perchd {build} · {host}"),
                    }
                }
                Some(EngineLink::Restarting { build, .. }) => Activity {
                    title: format!("Setting up Perch on {name}"),
                    icon: SidebarIcon::Refresh,
                    phase: "Restarting remote engine".into(),
                    short: "Restarting",
                    details: format!("perchd {build} · {host}"),
                },
                _ => Activity {
                    title: format!("Connecting to {name}"),
                    icon: SidebarIcon::Server,
                    phase: "Waiting for remote engine".into(),
                    short: "Connecting",
                    details: host.to_string(),
                },
            }
        })
    })
}

/// A percentage measures just the current phase. Never carry an upload's
/// percentage into verification or the next SSH handshake.
fn percent(state: AppState) -> Memo<Option<u8>> {
    Memo::new(move |_| {
        state.link.with(|link| match link {
            Some(EngineLink::Installing { progress, .. }) => {
                progress.as_ref().and_then(|p| p.percent())
            }
            _ => None,
        })
    })
}

fn progress_bar(percent: Memo<Option<u8>>) -> impl IntoView {
    Container::new(
        Empty::new()
            .debug_name("link-install-fill")
            .style(move |s| {
                s.height_full()
                    .width_pct(f64::from(percent.get().unwrap_or(0)))
                    .background(theme::running())
                    .border_radius(2.0)
            }),
    )
    .debug_name("link-install-progress")
    .style(move |s| {
        s.width_full()
            .height(4.0)
            .margin_top(8.0)
            .background(theme::running().with_alpha(0.14))
            .border_radius(2.0)
            .apply_if(percent.get().is_none(), |s| s.hide())
    })
}

fn details_style(s: floem::style::Style) -> floem::style::Style {
    s.font_size(theme::TEXT_BADGE)
        .font_family(theme::CODE_FONT_STACK.to_string())
        .color(theme::fg_muted())
        .min_width(0.0)
        .max_width_full()
        .text_wrap()
}

pub(super) fn progress(state: AppState) -> impl IntoView {
    let activity = activity(state);
    let percent = percent(state);
    let expanded = RwSignal::new(false);
    let measured = Memo::new(move |_| percent.get().is_some());
    let phase = Stack::horizontal((
        crate::review::run_view::spinner(theme::running)
            .style(move |s| s.size(14.0, 14.0).apply_if(measured.get(), |s| s.hide())),
        Label::derived(move || activity.with(|a| a.phase.clone())).style(move |s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg_muted())
                .min_width(0.0)
                .text_wrap()
                .apply_if(measured.get(), |s| s.flex_grow(1.0_f32))
        }),
        Label::derived(move || percent.get().map(|p| format!("{p}%")).unwrap_or_default()).style(
            move |s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg())
                    .flex_shrink(0.0_f32)
                    .apply_if(!measured.get(), |s| s.hide())
            },
        ),
    ))
    .style(|s| s.width_full().items_center().justify_center().gap(8.0));
    let disclosure = widgets::on_press(
        Stack::horizontal((
            Label::derived(move || {
                if expanded.get() {
                    activity.with(|a| a.details.clone())
                } else {
                    "Connection details".to_string()
                }
            })
            .style(move |s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::fg_muted())
                    .apply_if(expanded.get(), details_style)
                    .text_align(floem::text::Alignment::Center)
            }),
            widgets::dynamic_sidebar_glyph(
                move || {
                    if expanded.get() {
                        SidebarIcon::ChevronUp
                    } else {
                        SidebarIcon::ChevronDown
                    }
                },
                theme::fg_muted,
            )
            .style(|s| s.size(11.0, 11.0).flex_shrink(0.0_f32)),
        )),
        move || expanded.update(|v| *v = !*v),
    )
    .debug_name("link-disclosure")
    .style(|s| {
        s.items_center()
            .gap(5.0)
            .min_height(26.0)
            .max_width_full()
            .padding_horiz(8.0)
            .padding_vert(4.0)
            .border_radius(7.0)
            .hover(|s| s.background(theme::canvas_hover()))
    });
    Stack::vertical((
        Container::new(
            widgets::dynamic_sidebar_glyph(move || activity.with(|a| a.icon), theme::running)
                .style(|s| s.size(20.0, 20.0)),
        )
        .style(|s| round_icon(s).background(theme::running().with_alpha(0.08))),
        Label::derived(move || activity.with(|a| a.title.clone())).style(|s| {
            s.font_size(theme::TEXT_SECTION_TITLE)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .max_width_full()
                .text_wrap()
                .text_align(floem::text::Alignment::Center)
        }),
        Stack::vertical((phase, progress_bar(percent))).style(|s| s.width(256.0).max_width_full()),
        disclosure,
    ))
    .debug_name("link-progress-pane")
    .style(|s| {
        s.size_full()
            .items_center()
            .justify_center()
            .gap(12.0)
            .padding(24.0)
    })
}

/// Keep the spinner's size and track when the upload gets a byte count,
/// but only repaint the measured ring when progress changes.
fn ring(percent: Memo<Option<u8>>) -> impl IntoView {
    use floem::kurbo::{Arc, Circle, Stroke, Vec2};
    use std::f64::consts::TAU;

    let measured = Memo::new(move |_| percent.get().is_some());
    dyn_container(
        move || measured.get(),
        move |measured| {
            if !measured {
                return crate::review::run_view::spinner(theme::running)
                    .style(|s| s.size_full())
                    .into_any();
            }
            floem::views::canvas(move |cx, size| {
                let radius = size.width.min(size.height) / 2.0 - 1.0;
                if radius <= 0.0 {
                    return;
                }
                let center = size.to_rect().center();
                let stroke = Stroke::new(1.75);
                cx.stroke(&Circle::new(center, radius), theme::border(), &stroke);
                let arc = Arc {
                    center,
                    radii: Vec2::new(radius, radius),
                    start_angle: -TAU / 4.0,
                    sweep_angle: TAU * f64::from(percent.get().unwrap_or(0)) / 100.0,
                    x_rotation: 0.0,
                };
                cx.stroke(&arc, theme::running(), &stroke);
            })
            .debug_name("link-ring")
            .style(|s| s.size_full())
            .into_any()
        },
    )
    .style(|s| {
        s.size(15.0, 15.0)
            .flex_shrink(0.0_f32)
            .pointer_events_none()
    })
}

fn open_details(state: AppState, details: LinkDetails) {
    Effect::batch(|| {
        if let Some(review) = state.review.get_untracked() {
            crate::review::review_menu::close(review, false);
            crate::review::header::close_details(review, false);
            crate::ui::agents::dropdown::close(review, false);
            crate::ui::usage::close(review, false);
            crate::ui::feedback::close(review, false);
            crate::review::merge_button::close(review);
        }
        state.link_details.set(Some(details));
    });
}

pub(super) fn close_details(state: AppState, restore_focus: bool) {
    if let Some(details) = state.link_details.get_untracked() {
        state.link_details.set(None);
        if restore_focus {
            details.opener.request_focus();
        }
    }
}

fn phase_summary(activity: Memo<Activity>, percent: Memo<Option<u8>>, tracked: bool) -> String {
    let phase = if tracked {
        activity.with(|a| a.phase.clone())
    } else {
        activity.with_untracked(|a| a.phase.clone())
    };
    let value = if tracked {
        percent.get()
    } else {
        percent.get_untracked()
    };
    match value {
        Some(p) => format!("{phase} · {p}%"),
        None => format!("{phase}…"),
    }
}

fn popover(state: AppState, activity: Memo<Activity>, percent: Memo<Option<u8>>) -> impl IntoView {
    Stack::vertical((
        Stack::horizontal((
            Label::derived(move || phase_summary(activity, percent, true)).style(|s| {
                s.font_size(theme::TEXT_META)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::fg())
                    .text_wrap()
                    .min_width(0.0)
                    .flex_grow(1.0_f32)
            }),
            widgets::icon_action(
                SidebarIcon::Close,
                "link-close-details",
                || true,
                move || close_details(state, true),
            )
            .style(|s| s.size(22.0, 22.0).flex_shrink(0.0_f32)),
        ))
        .style(|s| s.width_full().items_center().gap(6.0)),
        Label::derived(move || activity.with(|a| a.details.clone())).style(details_style),
        progress_bar(percent),
    ))
    .debug_name("link-popover")
    .on_event_stop(el::Click, |_, _| {})
    .style(|s| {
        super::menu::panel_surface(s)
            .width(300.0)
            .padding(12.0)
            .gap(3.0)
    })
}

/// This is a separate control from the environment menu. The popover
/// stays mounted through phase changes and closes with the control.
pub(super) fn button(state: AppState, updating: Memo<bool>) -> impl IntoView {
    let activity = activity(state);
    let percent = percent(state);
    let open = move || state.link_details.get().is_some();
    let anchor_slot: Rc<Cell<Option<floem::ViewId>>> = Rc::new(Cell::new(None));
    let opener_slot: Rc<Cell<Option<floem::ViewId>>> = Rc::new(Cell::new(None));
    let trigger_anchor = anchor_slot.clone();
    let trigger_opener = opener_slot.clone();
    let trigger = widgets::on_press(
        Stack::horizontal((
            ring(percent),
            Label::derived(move || {
                let short = activity.with(|a| a.short);
                match percent.get() {
                    Some(p) => format!("{short} {p}%"),
                    None => format!("{short}…"),
                }
            })
            .style(move |s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::nav_fg())
                    .pointer_events_none()
                    .apply_if(updating.get() || state.sidebar_width.get() < 380.0, |s| {
                        s.hide()
                    })
            }),
        ))
        .style(|s| s.items_center().gap(6.0)),
        move || {
            if state.link_details.get_untracked().is_some() {
                close_details(state, true);
            } else if let (Some(anchor), Some(opener)) =
                (trigger_anchor.get(), trigger_opener.get())
            {
                open_details(state, LinkDetails { anchor, opener });
            }
        },
    )
    .debug_name("link-button")
    .style(move |s| {
        s.height(26.0)
            .padding_horiz(6.0)
            .items_center()
            .border_radius(7.0)
            .hover(|s| s.background(theme::nav_hover()))
            .apply_if(open(), |s| s.background(theme::nav_selected()))
    });
    let opener = trigger.view_id();
    opener_slot.set(Some(opener));
    let stack = Stack::new((
        crate::review::cards::tip_with(trigger, move || phase_summary(activity, percent, false)),
        dyn_container(open, move |open| {
            if open {
                popover(state, activity, percent).into_any()
            } else {
                Empty::new().into_any()
            }
        })
        .style(super::sidebar::footer_popover),
    ));
    let anchor = stack.view_id();
    anchor_slot.set(Some(anchor));
    Effect::new(move |_| {
        let other = state.settings.open.get()
            || !state.sidebar_open.get()
            || state.review.get().is_some_and(|review| {
                review.usage_open.get()
                    || review.feedback_open.get()
                    || review.agents_dropdown_open.get()
                    || review.details_open.get()
                    || review.review_open.get()
                    || review.merge_open.get()
            });
        if other && state.link_details.get_untracked().is_some() {
            close_details(state, false);
        }
    });
    stack
        .on_cleanup(move || {
            if state
                .link_details
                .try_get_untracked()
                .flatten()
                .is_some_and(|details| details.anchor == anchor)
            {
                close_details(state, false);
            }
        })
        .style(|s| {
            s.position(floem::style::Position::Relative)
                .flex_shrink(0.0_f32)
                .pointer_events_auto()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::header::tests::{named, rect};
    use floem::headless::{HeadlessHarness, TestRoot};
    use std::time::Duration;

    /// What the strip says with no host checks heard.
    fn said_(link: &EngineLink) -> Option<(String, Option<String>)> {
        said(link, &[])
    }

    fn check(what: &str, ok: bool, required: bool) -> HostCheck {
        HostCheck {
            what: what.into(),
            ok,
            required,
            detail: format!("No {what}."),
            fix: None,
        }
    }

    fn up(other: Option<perch_engine::backend::OtherEngine>) -> EngineLink {
        EngineLink::Up {
            host: "halo".into(),
            welcome: perch_engine::wire::Welcome {
                protocol: perch_engine::wire::PROTOCOL,
                engine_version: "0".into(),
                connection: 1,
                host: "halo".into(),
                home: "/home/chris".into(),
                data_root: "/home/chris/.perch".into(),
                clients: 0,
                runs: 0,
                build: "0".into(),
            },
            again: true,
            other,
        }
    }

    /// Connected to a host that lacks something required: the strip says
    /// so, with what is missing and a way to Settings. Something optional
    /// missing says nothing, and another build's strip comes first.
    #[test]
    fn a_host_missing_something_required_needs_setup() {
        let missing = [
            check("git", true, true),
            check("GitHub token", false, true),
            check("Codex", false, false),
            check("logind", false, true),
        ];
        assert_eq!(
            said(&up(None), &missing),
            Some((
                "halo needs setup.".to_string(),
                Some("No GitHub token. No logind.".to_string())
            ))
        );
        assert!(needs_setup(&up(None), &missing));
        let optional = [check("git", true, true), check("Codex", false, false)];
        assert_eq!(said(&up(None), &optional), None);
        assert!(!needs_setup(&up(None), &optional));
        assert!(!needs_setup(&up(Some(older(0))), &missing));
        assert!(said(&up(Some(older(0))), &missing)
            .unwrap()
            .0
            .contains("restart it"));
        let down = EngineLink::Down {
            host: "halo".into(),
            why: String::new(),
            retry_in: Some(Duration::from_secs(1)),
            ever: true,
            other: None,
            retrying: false,
        };
        assert!(!needs_setup(&down, &missing));

        let (mut harness, state) = window();
        state.link.set(Some(up(None)));
        assert!(!shown(&mut harness, "link-problem"));
        state.host_checks.set(missing.to_vec());
        assert!(shown(&mut harness, "link-settings"));
        assert!(!shown(&mut harness, "link-restart"));
        click(&mut harness, "link-settings");
        assert!(state.settings.open.get_untracked());
        assert_eq!(
            state.settings.section.get_untracked(),
            crate::ui::settings::Section::Environment
        );
        crate::ui::settings::close(state, false);
        state.host_checks.set(optional.to_vec());
        assert!(!shown(&mut harness, "link-problem"));
    }

    fn shown(harness: &mut HeadlessHarness, name: &str) -> bool {
        for _ in 0..3 {
            harness.rebuild();
            harness.paint();
        }
        named(harness.root_id(), name).is_some_and(|id| {
            let r = id.get_visual_rect_no_clip();
            r.width() > 0.0 && r.height() > 0.0
        })
    }

    fn window() -> (HeadlessHarness, AppState) {
        let root = TestRoot::new();
        let state = AppState::new();
        let review = crate::review::model::ReviewState::new();
        let view = crate::ui::app_view(state, review, Rc::new(Backend::detached()));
        (
            HeadlessHarness::new_with_size(root, view, 1160.0, 680.0),
            state,
        )
    }

    fn click(harness: &mut HeadlessHarness, name: &str) {
        let point = rect(harness, name).center();
        harness.click(point.x, point.y);
    }

    fn installing(completed: u64, total: Option<u64>) -> EngineLink {
        EngineLink::Installing {
            host: "chris@halo:2222".into(),
            build: "0.15.0".into(),
            progress: Some(perch_engine::backend::InstallProgress {
                phase: "Uploading perchd".into(),
                completed,
                total,
            }),
        }
    }

    fn down() -> EngineLink {
        EngineLink::Down {
            host: "halo".into(),
            why: "SSH connection timed out.".into(),
            retry_in: Some(Duration::from_secs(5)),
            ever: true,
            other: None,
            retrying: false,
        }
    }

    #[test]
    fn the_first_connection_precedes_the_first_inbox() {
        let (mut harness, state) = window();
        state.link.set(Some(EngineLink::Connecting {
            host: "chris@halo:2222".into(),
        }));
        assert!(shown(&mut harness, "Connecting to halo"));
        for name in [
            "link-banner",
            "link-button",
            "Nothing open",
            "No matching notifications",
        ] {
            assert!(!shown(&mut harness, name), "{name}");
        }
        state.link.set(Some(installing(25, Some(100))));
        assert!(shown(&mut harness, "Setting up Perch on halo"));
        assert!(shown(&mut harness, "Uploading remote engine"));
        assert!(!shown(&mut harness, "perchd 0.15.0"));
        let before = rect(&harness, "link-disclosure").center();
        click(&mut harness, "link-disclosure");
        assert!(shown(&mut harness, "perchd 0.15.0 · chris@halo:2222"));
        assert!(rect(&harness, "link-disclosure").contains(before));
        let bar = named(harness.root_id(), "link-install-progress").unwrap();
        for p in [25, 75] {
            state.link.set(Some(installing(p, Some(100))));
            assert!(shown(&mut harness, &format!("{p}%")));
            assert_eq!(named(harness.root_id(), "link-install-progress"), Some(bar));
            let fill = rect(&harness, "link-install-fill").width();
            assert!(
                (fill / rect(&harness, "link-install-progress").width() - p as f64 / 100.0).abs()
                    < 0.01
            );
        }
        // Unknown and zero totals have no misleading percentage.
        for total in [None, Some(0)] {
            state.link.set(Some(installing(0, total)));
            assert!(!shown(&mut harness, "link-install-progress"));
            assert!(shown(&mut harness, "perchd 0.15.0 · chris@halo:2222"));
            assert!(shown(&mut harness, "spinner"));
        }
        state.link.set(Some(EngineLink::Restarting {
            host: "halo".into(),
            build: "0.15.0".into(),
        }));
        assert!(shown(&mut harness, "Restarting remote engine"));
        assert!(!shown(&mut harness, "link-banner"));
        state.link.set(Some(up(None)));
        assert!(!shown(&mut harness, "link-progress-pane"));
        assert!(shown(&mut harness, "Nothing open"));
        assert!(!shown(&mut harness, "No matching notifications"));
        state.apply(crate::backend::Event::Notifications(Vec::new()));
        assert!(shown(&mut harness, "No matching notifications"));
    }

    #[test]
    fn progress_beside_the_host_keeps_the_open_file_and_updates_the_details() {
        let (mut harness, state, _) =
            crate::ui::tests::window_with_a_file_open_on(Rc::new(Backend::detached()));
        state.place.set(crate::remote::Place::Host {
            host: "chris@halo:2222".into(),
            home: Default::default(),
            data_root: Default::default(),
        });
        let file = named(harness.root_id(), "tinted editor").unwrap();
        state.link.set(Some(installing(81, Some(100))));
        assert!(shown(&mut harness, "link-ring"));
        assert!(shown(&mut harness, "Uploading 81%"));
        assert!(!shown(&mut harness, "link-banner"));
        assert!(!shown(&mut harness, "link-progress-pane"));
        click(&mut harness, "link-button");
        assert!(shown(&mut harness, "link-popover"));
        assert!(shown(&mut harness, "perchd 0.15.0 · chris@halo:2222"));
        assert!(rect(&harness, "link-popover").y1 < rect(&harness, "drawer footer").y0);
        state.link.set(Some(installing(93, Some(100))));
        assert!(shown(&mut harness, "Uploading remote engine · 93%"));
        state.link.set(Some(EngineLink::Installing {
            host: "chris@halo:2222".into(),
            build: "0.15.0".into(),
            progress: Some(perch_engine::backend::InstallProgress::phase(
                "Checking what arrived",
            )),
        }));
        assert!(shown(&mut harness, "Verifying upload"));
        assert!(!shown(&mut harness, "link-install-progress"));
        assert!(!shown(&mut harness, "link-ring"));
        harness.click(220.0, 220.0);
        assert!(!shown(&mut harness, "link-popover"));
        state.sidebar_width.set(theme::SIDEBAR_MIN_WIDTH);
        assert!(shown(&mut harness, "link-button"));
        assert!(rect(&harness, "link-button").x1 < rect(&harness, "feedback-button").x0);
        state.update.set(crate::update::UpdateStatus::Ready {
            version: "0.16.0".into(),
        });
        assert!(shown(&mut harness, "update-button"));
        assert!(rect(&harness, "link-button").x1 <= rect(&harness, "update-button").x0);
        assert!(rect(&harness, "update-button").x1 <= rect(&harness, "feedback-button").x0);
        let button = named(harness.root_id(), "link-button").unwrap();
        button.request_focus();
        harness.rebuild();
        harness.dispatch_event(crate::ui::tests::key(
            Code::Enter,
            Key::Named(NamedKey::Enter),
            Modifiers::empty(),
        ));
        assert!(shown(&mut harness, "link-popover"));
        harness.dispatch_event(crate::ui::tests::key(
            Code::Escape,
            Key::Named(NamedKey::Escape),
            Modifiers::empty(),
        ));
        assert!(!shown(&mut harness, "link-popover"));
        click(&mut harness, "link-button");
        assert!(shown(&mut harness, "link-popover"));
        // Clicking inside the popover leaves it open; its close button shuts it.
        click(&mut harness, "perchd 0.15.0 · chris@halo:2222");
        assert!(shown(&mut harness, "link-popover"));
        click(&mut harness, "link-close-details");
        assert!(!shown(&mut harness, "link-popover"));
        // Mutual exclusion with other footer popovers, Settings, and closing the drawer.
        let review = state.review.get_untracked().unwrap();
        let backend = Backend::detached();
        crate::ui::usage::open(review, &backend, None);
        assert!(review.usage_open.get_untracked());
        button.request_focus();
        harness.rebuild();
        harness.dispatch_event(crate::ui::tests::key(
            Code::Enter,
            Key::Named(NamedKey::Enter),
            Modifiers::empty(),
        ));
        assert!(shown(&mut harness, "link-popover"));
        assert!(!review.usage_open.get_untracked());
        crate::ui::usage::open(review, &backend, None);
        assert!(!shown(&mut harness, "link-popover"));
        crate::ui::usage::close(review, false);
        click(&mut harness, "link-button");
        assert!(shown(&mut harness, "link-popover"));
        crate::ui::settings::show(state, None);
        assert!(!shown(&mut harness, "link-popover"));
        crate::ui::settings::close(state, false);
        assert!(shown(&mut harness, "link-button"));
        click(&mut harness, "link-button");
        assert!(shown(&mut harness, "link-popover"));
        state.sidebar_open.set(false);
        assert!(!shown(&mut harness, "link-popover"));
        state.sidebar_open.set(true);
        assert!(shown(&mut harness, "link-button"));
        click(&mut harness, "link-button");
        assert!(shown(&mut harness, "link-popover"));
        state.link.set(Some(up(None)));
        assert!(!shown(&mut harness, "link-button"));
        assert!(!shown(&mut harness, "link-popover"));
        assert!(state.link_details.get_untracked().is_none());
        assert_eq!(named(harness.root_id(), "tinted editor"), Some(file));
    }

    #[test]
    fn reconnecting_during_onboarding_keeps_sign_in_visible() {
        let (mut harness, state) = window();
        state.status.set(Status::NoToken {
            detail: "Sign in to a forge.".into(),
        });
        state.link.set(Some(EngineLink::Connecting {
            host: "chris@halo:2222".into(),
        }));
        assert!(shown(&mut harness, "sign-in ways"));
        assert!(shown(&mut harness, "link-button"));
        assert!(!shown(&mut harness, "link-progress-pane"));
        state.link.set(Some(down()));
        assert!(shown(&mut harness, "sign-in ways"));
        assert!(shown(&mut harness, "link-banner"));
        assert!(!shown(&mut harness, "link-problem"));
    }

    #[test]
    fn a_problem_keeps_its_actions_with_or_without_the_drawer() {
        let (mut harness, state) = window();
        state.link.set(Some(installing(44, Some(100))));
        assert!(shown(&mut harness, "link-install-progress"));
        state.link.set(Some(down()));
        assert!(shown(&mut harness, "link-problem"));
        assert!(shown(&mut harness, "link-reconnect"));
        assert!(!shown(&mut harness, "link-install-progress"));
        assert!(!shown(&mut harness, "Nothing open"));
        state.link.set(Some(up(Some(older(2)))));
        assert!(shown(&mut harness, "2 agent runs would be stopped"));
        let headline = rect(&harness, "link-banner-headline");
        assert!(
            headline.width() <= 480.0 && headline.height() > 26.0,
            "{headline:?}"
        );
        state.link.set(Some(down()));
        state.sidebar_open.set(false);
        state.new_work.open.set(true);
        assert!(shown(&mut harness, "link-banner"));
        assert!(shown(&mut harness, "link-banner-why"));
        assert!(shown(&mut harness, "link-reconnect"));
        assert!(!shown(&mut harness, "link-restart"));
        assert!(!shown(&mut harness, "link-problem"));
        state.link.set(Some(up(Some(older(2)))));
        assert!(shown(&mut harness, "link-restart"));
        assert!(shown(&mut harness, "2 agent runs would be stopped"));
        assert!(!shown(&mut harness, "link-reconnect"));
        state.link.set(Some(up(None)));
        assert!(!shown(&mut harness, "link-banner"));
    }

    fn older(runs: usize) -> perch_engine::backend::OtherEngine {
        perch_engine::backend::OtherEngine {
            engine: "0.8.0".into(),
            wanted: "0.9.0".into(),
            runs,
            clients: 0,
        }
    }

    #[test]
    fn the_strip_says_what_happened_and_why() {
        let down = |ever, retry_in, retrying| EngineLink::Down {
            host: "halo".into(),
            why: "ssh: connect to host halo port 22: Operation timed out".into(),
            retry_in,
            ever,
            other: None,
            retrying,
        };
        assert_eq!(
            said_(&down(true, Some(Duration::from_secs(2)), false)),
            Some((
                "Disconnected from halo. Retrying in 2s…".to_string(),
                Some("ssh: connect to host halo port 22: Operation timed out".to_string())
            ))
        );
        assert_eq!(
            said_(&down(false, Some(Duration::from_secs(1)), false))
                .unwrap()
                .0,
            "Can't connect to halo. Retrying in 1s…"
        );
        // Sub-second waits round up to 1s; zero or active retrying says it is retrying now.
        assert_eq!(
            said_(&down(true, Some(Duration::from_millis(20)), false))
                .unwrap()
                .0,
            "Disconnected from halo. Retrying in 1s…"
        );
        assert_eq!(
            said_(&down(true, Some(Duration::ZERO), false)).unwrap().0,
            "Disconnected from halo. Reconnecting…"
        );
        assert_eq!(
            said_(&down(true, None, true)),
            Some((
                "Disconnected from halo. Reconnecting…".to_string(),
                Some("ssh: connect to host halo port 22: Operation timed out".to_string())
            ))
        );
        assert_eq!(
            said_(&down(false, None, true)).unwrap().0,
            "Can't connect to halo. Trying again…"
        );
        assert!(can_retry(&down(true, None, true)));
        // Halted state ignores any stale countdown override.
        assert_eq!(
            said_with_countdown(&down(true, None, false), &[], Some(Duration::from_secs(5)))
                .unwrap()
                .0,
            "Perch can't connect to halo."
        );
        // Countdown override replaces the initial retry_in while waiting.
        assert_eq!(
            said_with_countdown(
                &down(true, Some(Duration::from_secs(10)), false),
                &[],
                Some(Duration::from_millis(3200)),
            )
            .unwrap()
            .0,
            "Disconnected from halo. Retrying in 4s…"
        );
        // A refused protocol says which side to update, in its reason, and
        // that no more tries are coming.
        assert_eq!(
            said_(&down(true, None, false)).unwrap().0,
            "Perch can't connect to halo."
        );
        assert!(said_(&EngineLink::Connecting {
            host: "halo".into()
        })
        .is_none());
        assert!(said_(&installing(0, None)).is_none());
        assert!(said_(&EngineLink::Restarting {
            host: "halo".into(),
            build: "0.9.0".into()
        })
        .is_none());
        assert!(can_retry(&down(true, None, false)));
        assert!(!can_retry(&EngineLink::Connecting {
            host: "halo".into()
        }));

        // Refused by another build's engine with runs: what a restart would stop,
        // why there is no connection, and both buttons.
        let refused = EngineLink::Down {
            host: "halo".into(),
            why: "It speaks protocol 4, and this app 5, so Perch can't use it until it restarts."
                .into(),
            retry_in: None,
            ever: false,
            other: Some(older(1)),
            retrying: false,
        };
        let (headline, why) = said_(&refused).unwrap();
        assert_eq!(
            headline,
            "halo's engine is perchd 0.8.0; restart it to run this app's, perchd 0.9.0 (1 agent run would be stopped)."
        );
        assert!(why.unwrap().contains("protocol 4"));
        assert!(can_restart(&refused) && can_retry(&refused));
        // Whichever version is the later, the restart is offered.
        let later = up(Some(perch_engine::backend::OtherEngine {
            engine: "1.0.0 (ba9876543210)".into(),
            ..older(0)
        }));
        assert_eq!(
            said_(&later).unwrap().0,
            "halo's engine is perchd 1.0.0 (ba9876543210); restart it to run this app's, perchd 0.9.0."
        );
        assert!(can_restart(&later));
    }
}
