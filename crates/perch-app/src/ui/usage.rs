//! The gauge in the drawer footer and the popover it opens. Each bar
//! shows the quota left and, where known, the time left until reset.
//!
//! The gauge turns amber when a window is past four fifths
//! and red when a CLI is refusing work, so a limit is seen coming without
//! opening anything. The numbers are what the CLIs last said: a poll every
//! five minutes, every run as it goes, and a poll as the popover opens.

use std::rc::Rc;

use floem::event::EventPropagation;
use floem::kurbo::{Line, Rect, Stroke};
use floem::peniko::Color;
use floem::prelude::*;
use floem::reactive::{Effect, Memo, RwSignal, SignalGet, SignalUpdate};
use floem::style::Position;
use floem::views::{canvas, dyn_container, Container, Decorators, Empty, Label, ScrollExt, Stack};
use jiff::Timestamp;
use perch_agent::usage::{Account, Board, Usage, Window};

use crate::backend::Backend;
use crate::icons::{self, SidebarIcon};
use crate::review::cards::tip;
use crate::review::model::ReviewState;
use crate::state::AppState;
use crate::theme;
use crate::ui::widgets::{icon_in, sidebar_glyph};

/// Past this share of a window, it is getting close.
const WARM_PERCENT: f64 = 80.0;

/// How the gauge and a window's bar are coloured.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Tone {
    Calm,
    Warm,
    Hot,
}

impl Tone {
    fn of(percent: f64, limited: bool) -> Self {
        if limited || percent >= 100.0 {
            Tone::Hot
        } else if percent >= WARM_PERCENT {
            Tone::Warm
        } else {
            Tone::Calm
        }
    }

    fn color(self, calm: Color) -> Color {
        match self {
            Tone::Calm => calm,
            Tone::Warm => theme::alert_warning(),
            Tone::Hot => theme::alert_caution(),
        }
    }
}

fn usage_tone(usage: &Usage) -> Tone {
    usage
        .windows
        .iter()
        .map(|w| Tone::of(w.used_percent, false))
        .chain(std::iter::once(Tone::of(0.0, usage.limited)))
        .max()
        .unwrap_or(Tone::Calm)
}

/// The CLIs the reader has, in the popover's order.
fn installed(app: AppState) -> Vec<perch_agent::Backend> {
    app.agent.with(|agent| {
        let mut found = Vec::new();
        if !agent.models.is_empty() {
            found.push(perch_agent::Backend::ClaudeCode);
        }
        if !agent.codex.models.is_empty() {
            found.push(perch_agent::Backend::Codex);
        }
        if !agent.gemini.models.is_empty() {
            found.push(perch_agent::Backend::Gemini);
        }
        found
    })
}

/// The worst any installed CLI's limits stand.
fn board_tone(app: AppState) -> Tone {
    let backends = installed(app);
    app.usage.with(|board| {
        backends
            .iter()
            .filter_map(|backend| board.account(*backend).usage.as_ref())
            .map(usage_tone)
            .max()
            .unwrap_or(Tone::Calm)
    })
}

/// The bar chart in the drawer's footer, and the popover over it while it is
/// open.
pub fn button(app: AppState, review: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let color = move || board_tone(app).color(theme::nav_muted());
    let button = Container::new(
        icon_in(
            move || icons::sidebar_icon(SidebarIcon::BarChart, color()),
            color,
        )
        .style(|s| s.pointer_events_none()),
    );
    let button_id = button.view_id();
    let click_backend = backend.clone();
    let button = button
        .on_event_stop(el::Click, move |_, _| {
            toggle(review, &click_backend, Some(button_id))
        })
        .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
            if matches!(key.code, Code::Enter | Code::Space) {
                toggle(review, &backend, Some(button_id));
                EventPropagation::Stop
            } else {
                EventPropagation::Continue
            }
        })
        .style(move |s| crate::ui::sidebar::footer_button(s, review.usage_open.get()))
        .debug_name("usage-button");

    let stack = Stack::new((
        tip(button, "Plan usage".to_string()),
        dyn_container(
            move || review.usage_open.get(),
            move |open| {
                if open {
                    popover(app).into_any()
                } else {
                    Empty::new().into_any()
                }
            },
        )
        .style(crate::ui::sidebar::footer_popover),
    ));
    // A press outside the button and what hangs from it shuts it: see
    // `ui::dismiss_popovers`.
    let anchor = stack.view_id();
    Effect::new(move |_| {
        if review.usage_open.get() {
            review.usage_anchor.set(Some(anchor));
        }
    });
    stack
        .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
            if key.code == Code::Escape
                && key.modifiers.is_empty()
                && review.usage_open.get_untracked()
            {
                close(review, true);
                EventPropagation::Stop
            } else {
                EventPropagation::Continue
            }
        })
        // The bar it sits in lets the pointer through everywhere but its
        // controls; this is one.
        .style(|s| {
            s.position(Position::Relative)
                .flex_shrink(0.0_f32)
                .pointer_events_auto()
        })
}

/// Open the popover, or shut it when it is open. `opener` gets the
/// keyboard back when it shuts.
pub fn toggle(review: ReviewState, backend: &Backend, opener: Option<floem::ViewId>) {
    if review.usage_open.get_untracked() {
        close(review, true);
    } else {
        open(review, backend, opener);
    }
}

/// Open the popover over whatever else hangs from the bar, and ask the
/// CLIs again unless they were asked a minute ago.
pub fn open(review: ReviewState, backend: &Backend, opener: Option<floem::ViewId>) {
    crate::review::review_menu::close(review, false);
    crate::review::header::close_details(review, false);
    crate::ui::agents::dropdown::close(review, false);
    crate::ui::feedback::close(review, false);
    review.usage_opener.set(opener);
    review.usage_open.set(true);
    backend.refresh_usage();
}

/// Shut the popover, giving the keyboard back to what had it when it
/// opened when `restore_focus`.
pub fn close(review: ReviewState, restore_focus: bool) {
    if !review.usage_open.get_untracked() {
        return;
    }
    review.usage_open.set(false);
    let opener = review.usage_opener.get_untracked();
    review.usage_opener.set(None);
    if restore_focus {
        if let Some(opener) = opener {
            opener.request_focus();
        }
    }
}

/// What the popover shows, so it is rebuilt when that changes and not on
/// every write to the board.
#[derive(Clone, PartialEq)]
struct Shown {
    accounts: Vec<(perch_agent::Backend, Account)>,
    opencode: bool,
    now: Timestamp,
}

fn popover(app: AppState) -> impl IntoView {
    // The clock the ages and resets are read against, kept while the
    // popover is up: the app's own only runs while agents do.
    let now = RwSignal::new(Timestamp::now());
    tick(now);
    let shown = Memo::new(move |_| Shown {
        accounts: {
            let backends = installed(app);
            app.usage.with(|board: &Board| {
                backends
                    .into_iter()
                    .map(|backend| (backend, board.account(backend).clone()))
                    .collect()
            })
        },
        opencode: app.agent.with(|agent| !agent.opencode.models.is_empty()),
        now: now.get(),
    });
    let body = dyn_container(
        move || shown.get(),
        |shown| {
            if shown.accounts.is_empty() {
                let text = if shown.opencode {
                    "OpenCode reports no usage limits"
                } else {
                    "No agent CLI found"
                };
                return Label::new(text)
                    .style(|s| {
                        s.font_size(theme::TEXT_META)
                            .color(theme::fg_subtle())
                            .padding(16.0)
                            .selectable(false)
                    })
                    .into_any();
            }
            let sections = shown
                .accounts
                .into_iter()
                .map(|(backend, account)| section(backend, account, shown.now));
            Stack::vertical_from_iter(sections)
                .style(|s| {
                    s.flex_col()
                        .width_full()
                        .gap(16.0)
                        .padding_vert(6.0)
                        .padding_left(14.0)
                        .padding_right(14.0 - crate::ui::menu::GUTTER)
                })
                .into_any()
        },
    )
    .style(|s| s.width_full());
    // Keep the scroller mounted across clock ticks and quota updates.
    Container::new(body.scroll().style(|s| {
        s.width_full()
            .min_height(0.0)
            .overflow_x(floem::taffy::Overflow::Hidden)
            .scrollbar_width(crate::ui::menu::GUTTER)
    }))
    .style(move |s| {
        s.width(theme::FOOTER_POPOVER_WIDTH)
            .max_height(crate::ui::sidebar::footer_popover_room(
                app,
                theme::USAGE_POPOVER_MAX_HEIGHT,
            ))
            .flex_col()
            .padding_vert(6.0)
            .apply(crate::ui::menu::panel_surface(floem::style::Style::new()))
    })
    .debug_name("usage-popover")
}

/// Move `now` along every half minute until the popover goes.
fn tick(now: RwSignal<Timestamp>) {
    floem::action::exec_after(std::time::Duration::from_secs(30), move |_| {
        // Gone with the popover: the update finds nothing to update.
        if now.try_update(|now| *now = Timestamp::now()).is_some() {
            tick(now);
        }
    });
}

/// One CLI: its mark, name and plan, each window, what is wrong if
/// anything is, and how old the numbers are.
fn section(backend: perch_agent::Backend, account: Account, now: Timestamp) -> impl IntoView {
    let name = backend.label();
    let usage = account.usage.as_ref();
    let plan = usage.and_then(|u| u.plan.as_deref()).unwrap_or_default();
    let age = usage.map_or_else(String::new, |u| {
        format!("Updated {}", crate::timefmt::relative(u.observed_at, now))
    });
    let mut rows: Vec<floem::AnyView> = vec![Stack::horizontal((
        logo(backend),
        Label::new(name).style(|s| {
            s.font_size(theme::TEXT_TITLE)
                .font_weight(theme::weight_strong())
                .color(theme::fg())
                .flex_shrink(0.0_f32)
        }),
        Label::new(plan).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_muted())
                .text_ellipsis()
                .min_width(0.0)
        }),
        Empty::new().style(|s| s.flex_grow(1.0_f32)),
        Label::new(age).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_subtle())
                .flex_shrink(0.0_f32)
        }),
    ))
    .style(|s| s.width_full().items_center().gap(7.0).selectable(false))
    .into_any()];
    match usage {
        Some(usage) => {
            for window in &usage.windows {
                rows.push(window_row(backend, window, now).into_any());
            }
            let mut notices = notes(usage);
            if account.error.is_some() {
                notices.push(("The last check failed".into(), theme::alert_warning));
            }
            if !notices.is_empty() {
                let labels = notices.into_iter().map(|(text, color)| line(text, color));
                rows.push(
                    Stack::horizontal_from_iter(labels)
                        .style(|s| {
                            s.width_full()
                                .flex_wrap(floem::style::FlexWrap::Wrap)
                                .gap(14.0)
                                .row_gap(4.0)
                        })
                        .into_any(),
                );
            }
        }
        None => {
            let text = account.error.unwrap_or_else(|| "Checking…".to_string());
            rows.push(line(text, theme::fg_subtle).into_any());
        }
    }
    Stack::vertical_from_iter(rows)
        .style(|s| s.flex_col().width_full().gap(7.0))
        .debug_name(format!("usage-section:{name}"))
}

/// What is worth saying beyond the windows.
fn notes(usage: &Usage) -> Vec<(String, fn() -> Color)> {
    let mut notes: Vec<(String, fn() -> Color)> = Vec::new();
    if usage.limited {
        notes.push(("Limit reached".to_string(), theme::alert_caution));
    }
    if usage.overage {
        notes.push(("Using extra usage".to_string(), theme::alert_warning));
    }
    match usage.free_resets {
        Some(1) => notes.push(("1 free reset available".to_string(), theme::fg_muted)),
        Some(n) if n > 1 => notes.push((format!("{n} free resets available"), theme::fg_muted)),
        _ => {}
    }
    notes
}

/// Two units at most. The clock only ticks once every half minute.
fn countdown(seconds: i64) -> String {
    if seconds <= 0 {
        return "Reset due".into();
    }
    let minutes = seconds / 60;
    let hours = minutes / 60;
    match (hours / 24, hours % 24, minutes % 60) {
        (0, 0, 0) => "<1m".into(),
        (0, 0, m) => format!("{m}m"),
        (0, h, 0) => format!("{h}h"),
        (0, h, m) => format!("{h}h {m}m"),
        (d, 0, _) => format!("{d}d"),
        (d, h, _) => format!("{d}d {h}h"),
    }
}

/// Where the fill would end if usage were spread evenly over the window.
/// Only the five-hour and weekly limits have a known length here.
fn time_left(key: &str, seconds: i64) -> Option<f64> {
    let hours = match key {
        "session" => 5,
        "weekly" => 7 * 24,
        _ if key.starts_with("weekly:") => 7 * 24,
        _ => return None,
    };
    let duration = hours * 3600;
    (1..duration)
        .contains(&seconds)
        .then_some(seconds as f64 / duration as f64)
}

/// Keep a fraction of a percent distinct from a full or exhausted plan.
fn percent(value: f64) -> String {
    if value > 0.0 && value < 1.0 {
        "<1%".into()
    } else if value > 99.0 && value < 100.0 {
        ">99%".into()
    } else {
        format!("{value:.0}%")
    }
}

fn window_tip(window: &Window, now: Timestamp, marker: Option<f64>) -> String {
    let mut detail = format!("{} · {} used", window.label, percent(window.used_percent));
    if let Some(at) = window.resets_at {
        if at > now {
            detail.push_str(&format!(" · Resets {}", crate::timefmt::ahead(at, now)));
        } else {
            detail.push_str(" · Reset since last update");
        }
    }
    if let Some(time) = marker {
        detail.push_str(&format!(
            "\nThe line marks the time remaining ({}).",
            percent(time * 100.0)
        ));
    }
    detail
}

fn window_row(backend: perch_agent::Backend, window: &Window, now: Timestamp) -> impl IntoView {
    let tone = Tone::of(window.used_percent, false);
    let left = (100.0 - window.used_percent).clamp(0.0, 100.0);
    let seconds = window.resets_at.map(|at| at.as_second() - now.as_second());
    let marker = seconds.and_then(|s| time_left(&window.key, s));
    let label = Label::new(&window.label).style(|s| {
        s.font_size(theme::TEXT_BADGE)
            .font_weight(theme::weight_emphasis())
            .color(theme::fg())
            .text_ellipsis()
            .min_width(0.0)
            .flex_grow(1.0_f32)
    });
    let reset = match seconds {
        Some(seconds) => Stack::horizontal((
            sidebar_glyph(SidebarIcon::Refresh, theme::fg_muted).style(|s| s.size(12.0, 12.0)),
            Label::new(countdown(seconds))
                .style(|s| s.font_size(theme::TEXT_BADGE).color(theme::fg_muted())),
        ))
        .style(|s| s.items_center().gap(4.0).flex_shrink(0.0_f32))
        .debug_name("usage-reset")
        .into_any(),
        None => Empty::new().into_any(),
    };
    let amount = Stack::horizontal((
        Label::new(percent(left)).style(move |s| {
            s.font_size(20.0)
                .font_weight(theme::weight_strong())
                .color(tone.color(theme::fg()))
        }),
        Label::new("left").style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_muted())
                .padding_bottom(2.0)
        }),
    ))
    .style(|s| s.width(88.0).items_end().gap(4.0));
    let bar = meter(
        move || tone.color(theme::usage_color(backend)),
        left / 100.0,
        marker,
    );
    let row = Stack::vertical((
        Stack::horizontal((label, reset)).style(|s| s.width_full().items_center().gap(8.0)),
        Stack::horizontal((amount, bar)).style(|s| s.width_full().items_center().gap(10.0)),
    ))
    .style(|s| {
        s.flex_col()
            .width_full()
            .padding_horiz(10.0)
            .padding_vert(6.0)
            .border(1.0)
            .border_radius(8.0)
            .border_color(theme::menu_separator())
            .selectable(false)
    });
    tip(row, window_tip(window, now, marker))
        .style(|s| s.width_full())
        .debug_name(format!("usage-window:{}", window.key))
}

/// The line projects just past the track so it is visible even at the
/// boundary between the solid quota left and the hatched quota spent.
fn meter(ink: impl theme::Ink, left: f64, marker: Option<f64>) -> impl IntoView {
    canvas(move |cx, size| {
        let (w, h) = (size.width, size.height);
        let end = w * left;
        let color = ink();
        if end > 0.0 {
            cx.fill(
                &Rect::new(0.0, 2.0, end, h - 2.0).to_rounded_rect(3.0),
                color.with_alpha(0.42),
                0.0,
            );
        }
        if end < w {
            let used = Rect::new(end, 2.0, w, h - 2.0).to_rounded_rect((0.0, 3.0, 3.0, 0.0));
            cx.clip(&used);
            let stroke = Stroke::new(1.0);
            let mut x = w;
            while x > end - h {
                cx.stroke(
                    &Line::new((x, h), (x + h, 0.0)),
                    color.with_alpha(0.29),
                    &stroke,
                );
                x -= 5.0;
            }
            cx.clear_clip();
        }
        if let Some(time) = marker {
            let x = (w * time).round();
            cx.fill(&Rect::new(x - 2.5, 0.0, x + 2.5, h), theme::menu_bg(), 0.0);
            cx.fill(
                &Rect::new(x - 1.0, 0.0, x + 1.0, h).to_rounded_rect(1.0),
                theme::fg(),
                0.0,
            );
        }
    })
    .style(|s| s.flex_grow(1.0_f32).height(14.0))
    .debug_name("usage-meter")
}

/// The CLI's mark in the same colour as its bars.
fn logo(backend: perch_agent::Backend) -> floem::AnyView {
    if !icons::has_agent_logo(backend) {
        return Empty::new().into_any();
    }
    crate::ui::widgets::agent_logo_glyph(backend, move || theme::usage_color(backend))
        .style(|s| s.size(14.0, 14.0).flex_shrink(0.0_f32))
        .debug_name(format!("usage-logo:{}", backend.name()))
        .into_any()
}

fn line(text: String, color: impl theme::Ink) -> impl IntoView {
    Label::new(text).style(move |s| {
        s.font_size(theme::TEXT_BADGE)
            .color(color())
            .selectable(false)
            .max_width_full()
            .text_wrap()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use floem::headless::HeadlessHarness;

    use crate::review::header::tests::{named, pull_request_harness, rect};

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn window(key: &str, label: &str, used: f64) -> Window {
        Window {
            key: key.into(),
            label: label.into(),
            used_percent: used,
            resets_at: Some(Timestamp::now() + jiff::SignedDuration::from_hours(3)),
        }
    }

    fn settle(harness: &mut HeadlessHarness) {
        for _ in 0..2 {
            harness.rebuild();
            harness.paint();
        }
    }

    /// Three CLIs installed, with Codex out of quota.
    fn window_with_usage() -> (HeadlessHarness, AppState, ReviewState) {
        let (mut harness, app, review) = pull_request_harness();
        app.agent.update(|agent| {
            agent.models = vec!["sonnet".into()];
            agent.codex.models = vec!["gpt-5".into()];
            agent.gemini.models = vec!["gemini-4-neon-medium".into()];
        });
        app.usage.set(Board {
            claude: Account {
                usage: Some(Usage {
                    plan: Some("Max 20x".into()),
                    windows: vec![
                        window("session", "5-hour", 3.0),
                        window("weekly", "Weekly", 50.0),
                        window("weekly:Fable", "Weekly · Fable", 16.0),
                    ],
                    limited: false,
                    overage: false,
                    free_resets: None,
                    observed_at: Timestamp::now(),
                }),
                error: None,
            },
            codex: Account {
                usage: Some(Usage {
                    plan: Some("Pro".into()),
                    windows: vec![window("weekly", "Weekly", 100.0)],
                    limited: true,
                    overage: false,
                    free_resets: Some(1),
                    observed_at: at("2026-09-27T17:00:00Z"),
                }),
                error: Some("Codex took too long to report usage".into()),
            },
            gemini: Account {
                usage: Some(Usage {
                    plan: Some("Google AI Ultra".into()),
                    windows: vec![
                        window("session", "5-hour", 3.0),
                        window("weekly", "Weekly", 16.0),
                    ],
                    limited: false,
                    overage: false,
                    free_resets: None,
                    observed_at: Timestamp::now(),
                }),
                error: None,
            },
            opencode: Account::default(),
        });
        settle(&mut harness);
        (harness, app, review)
    }

    fn open(harness: &mut HeadlessHarness) {
        let at = rect(harness, "usage-button").center();
        harness.click(at.x, at.y);
        settle(harness);
    }

    #[test]
    fn resets_count_down_and_only_known_windows_have_a_time_marker() {
        assert_eq!(countdown(0), "Reset due");
        assert_eq!(countdown(37), "<1m");
        assert_eq!(countdown(60), "1m");
        assert_eq!(countdown(3 * 3600 + 16 * 60), "3h 16m");
        assert_eq!(countdown(5 * 86400 + 2 * 3600), "5d 2h");
        assert_eq!(time_left("session", 9000), Some(0.5));
        assert_eq!(time_left("weekly", 84 * 3600), Some(0.5));
        assert_eq!(time_left("weekly:Fable", 84 * 3600), Some(0.5));
        assert_eq!(time_left("window", 9000), None);
        assert_eq!(time_left("weekly", 0), None);
        assert_eq!(time_left("session", 6 * 3600), None);
    }

    #[test]
    fn the_tooltip_keeps_the_used_share_and_local_reset_time() {
        let now = at("2026-09-27T17:00:00Z");
        let reset = now + jiff::SignedDuration::from_mins(150);
        let mut session = window("session", "5-hour", 99.8);
        session.resets_at = Some(reset);
        let text = window_tip(&session, now, Some(0.5));
        assert!(text.contains(">99% used"));
        assert!(text.contains(&crate::timefmt::ahead(reset, now)));
        assert!(text.contains("50%"));
    }

    #[test]
    fn windows_show_quota_left_and_only_their_own_reset() {
        let (mut harness, app, _) = window_with_usage();
        app.usage.update(|board| {
            let windows = &mut board.claude.usage.as_mut().unwrap().windows;
            windows[0].used_percent = 99.8;
            windows[0].resets_at = None;
            windows[1].used_percent = 101.0;
            windows[1].resets_at = Some(Timestamp::now() - jiff::SignedDuration::from_hours(1));
        });
        open(&mut harness);
        let session = named(harness.root_id(), "usage-window:session").unwrap();
        assert!(named(session, "\"<1%\"").is_some());
        assert!(named(session, "usage-reset").is_none());
        let weekly = named(harness.root_id(), "usage-window:weekly").unwrap();
        assert!(named(weekly, "\"0%\"").is_some());
        assert!(named(weekly, "Reset due").is_some());
        let model = named(harness.root_id(), "usage-window:weekly:Fable").unwrap();
        assert!(named(model, "\"84%\"").is_some());
        assert!(named(model, "\"left\"").is_some());
        assert!(named(model, "usage-reset").is_some());
        let bar = named(model, "usage-meter")
            .unwrap()
            .get_visual_rect_no_clip();
        let label = rect(&harness, "\"Weekly · Fable\"");
        let reset = named(model, "usage-reset")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!((reset.center().y - label.center().y).abs() < 1.0);
        assert!(reset.x0 > label.x1 && reset.y1 <= bar.y0);
        assert!((bar.x1 - reset.x1).abs() < 1.0);
        assert!(bar.height() <= 14.0);
        assert!(bar.width() > theme::FOOTER_POPOVER_WIDTH / 2.0);
    }

    #[test]
    fn a_short_window_scrolls_to_the_last_provider_without_moving_the_panel() {
        let (mut harness, _, _) = window_with_usage();
        harness.set_size(1000.0, 420.0);
        settle(&mut harness);
        open(&mut harness);
        let panel = rect(&harness, "usage-popover");
        assert!(panel.y0 >= theme::TITLEBAR_HEIGHT && panel.y1 < 420.0 - theme::BOTTOM_BAR_HEIGHT);
        assert!(rect(&harness, "usage-section:Gemini").y1 > panel.y1);
        let at = panel.center();
        harness.scroll_down(at.x, at.y, 1000.0);
        settle(&mut harness);
        assert_eq!(rect(&harness, "usage-popover"), panel);
        assert!(rect(&harness, "usage-section:Gemini").y1 <= panel.y1);
    }

    #[test]
    fn the_gauge_is_as_hot_as_the_worst_limit() {
        let (_harness, app, _review) = window_with_usage();
        assert_eq!(board_tone(app), Tone::Hot);
        app.usage.update(|board| board.codex = Account::default());
        assert_eq!(board_tone(app), Tone::Calm);
        app.usage
            .update(|board| board.claude.usage.as_mut().unwrap().windows[1].used_percent = 95.0);
        assert_eq!(board_tone(app), Tone::Warm);
        // A CLI that is not installed says nothing, whatever it last said.
        app.agent.update(|agent| agent.models.clear());
        assert_eq!(board_tone(app), Tone::Calm);
    }

    #[test]
    fn the_popover_lists_each_clis_windows_above_the_gauge() {
        let (mut harness, _app, review) = window_with_usage();
        let gauge = rect(&harness, "usage-button");
        let footer = rect(&harness, "drawer footer");
        assert!(
            footer.contains(gauge.center()),
            "the gauge is not in the drawer's footer"
        );

        open(&mut harness);
        assert!(review.usage_open.get());
        let popover = rect(&harness, "usage-popover");
        assert!(
            (footer.y0 - popover.y1 - 6.0).abs() < 1.0,
            "{popover:?} {footer:?}"
        );
        assert!(popover.height() <= theme::USAGE_POPOVER_MAX_HEIGHT + 1.0);
        assert!(
            (popover.x0 - gauge.x0).abs() < 1.0,
            "left edges aligned: {popover:?} {gauge:?}"
        );
        assert!(
            (popover.width() - theme::FOOTER_POPOVER_WIDTH).abs() < 1.0,
            "as wide as the bug report"
        );
        let claude = rect(&harness, "usage-section:Claude");
        let codex = rect(&harness, "usage-section:Codex");
        let gemini = rect(&harness, "usage-section:Gemini");
        assert!(claude.y1 <= codex.y0, "Claude before Codex");
        assert!(codex.y1 <= gemini.y0, "Codex before Gemini");
        for name in [
            "usage-window:session",
            "usage-window:weekly:Fable",
            "usage-logo:claude-code",
            "usage-logo:codex",
            "usage-logo:gemini",
        ] {
            assert!(named(harness.root_id(), name).is_some(), "no {name}");
        }
        // The plan beside the name, the last check against the right edge.
        let logo = rect(&harness, "usage-logo:claude-code");
        let name = rect(&harness, "\"Claude\"");
        let plan = rect(&harness, "\"Max 20x\"");
        let age = rect(&harness, "\"Updated just now\"");
        assert!(
            (logo.width() - 14.0).abs() < 0.5 && (logo.height() - 14.0).abs() < 0.5,
            "{logo:?}"
        );
        assert!(
            logo.x1 <= name.x0 && name.x1 < plan.x0,
            "{logo:?} {name:?} {plan:?}"
        );
        assert!(
            (logo.center().y - name.center().y).abs() < 1.5,
            "{logo:?} {name:?}"
        );
        assert!(
            plan.x1 < age.x0 && (age.x1 - claude.x1).abs() < 1.0,
            "{plan:?} {age:?} {claude:?}"
        );
        // Names and plans as they are spelled, not shouted.
        for text in [
            "\"Claude\"",
            "\"Max 20x\"",
            "\"Pro\"",
            "\"Google AI Ultra\"",
            "\"Limit reached\"",
            "\"1 free reset available\"",
            "The last check failed",
        ] {
            assert!(
                named(harness.root_id(), text).is_some(),
                "the popover has no {text}"
            );
        }

        open(&mut harness);
        assert!(!review.usage_open.get(), "a second click did not shut it");
    }

    #[test]
    fn the_popover_and_the_agents_dropdown_shut_each_other() {
        let (mut harness, _app, review) = window_with_usage();
        open(&mut harness);
        let agents = rect(&harness, "agents-button").center();
        harness.click(agents.x, agents.y);
        settle(&mut harness);
        assert!(review.agents_dropdown_open.get());
        assert!(!review.usage_open.get());

        open(&mut harness);
        assert!(review.usage_open.get());
        assert!(!review.agents_dropdown_open.get());
    }

    #[test]
    fn a_press_outside_shuts_the_popover_and_the_agents_dropdown() {
        let (mut harness, _app, review) = window_with_usage();
        open(&mut harness);
        // Inside it stays.
        let popover = rect(&harness, "usage-popover");
        harness.click(popover.center().x, popover.center().y);
        settle(&mut harness);
        assert!(review.usage_open.get(), "a press in it shut it");

        // Anywhere else, the page under the bar, it goes.
        let outside = popover.x1 + 20.0;
        harness.click(outside, popover.center().y);
        settle(&mut harness);
        assert!(!review.usage_open.get(), "a press outside left it up");

        let agents = rect(&harness, "agents-button").center();
        harness.click(agents.x, agents.y);
        settle(&mut harness);
        assert!(review.agents_dropdown_open.get());
        harness.click(outside, popover.center().y);
        settle(&mut harness);
        assert!(
            !review.agents_dropdown_open.get(),
            "a press outside left it up"
        );
    }
}
