//! Live activity shares the agent's byline. Below it, a timeline keeps
//! the agent's words and tool calls in order. The latest calls show a
//! short tail, while earlier groups fold to a count. Once a run is over
//! the whole timeline folds under a summary.
//!
//! A step is only a line of text, "Read src/x.rs", so its kind, its verb
//! and what it names are read back from the words the agent crate wrote.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashSet;
use std::f64::consts::TAU;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use floem::context::PaintCx;
use floem::event::EventPropagation;
use floem::kurbo::{Affine, BezPath, Circle, Point, Stroke, Vec2};
use floem::prelude::*;
use floem::reactive::{Memo, RwSignal, SignalGet, SignalUpdate, SignalWith};
use floem::views::{dyn_container, dyn_stack, Container, Decorators, Empty, Label, Stack};
use floem::{View, ViewId};
use perch_core::{RunRecord, RunStatus, RunStep};

use crate::backend::Backend;
use crate::icons::{self, SidebarIcon};
use crate::review::cards;
use crate::review::code_refs::{written_place, CodeLink, Refs};
use crate::review::markdown::{self, BodyKind};
use crate::review::model::ReviewState;
use crate::review::picture::Drawing;
use crate::review::threads::{steps_summary, worked_for};
use crate::review::timeline::count_of;
use crate::state::AppState;
use crate::theme;
use crate::ui::widgets::{clickable, sidebar_glyph};

/// How many of the latest calls to show while a run is active.
const TAIL: usize = 4;

// ---------------------------------------------------------------------
// What a step says
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Read,
    Search,
    List,
    Run,
    Edit,
    Delegate,
    Other,
}

/// A step's line taken apart: the verb as written, as it reads once the
/// call is done and while it is going, what the call was on, and for an
/// edit the lines it adds and removes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepLine {
    pub kind: StepKind,
    pub verb: String,
    pub done: String,
    pub doing: String,
    pub arg: String,
    /// Whether `arg` is a path, which may open.
    pub path: bool,
    pub counts: Option<(usize, usize)>,
    /// A call a delegated agent made, which the agent crate marks `↳`.
    pub nested: bool,
}

/// The line's start, its kind, how it reads done and doing, and whether
/// what follows is a path. The first that fits is taken, so a longer
/// start goes before a shorter one it begins with.
const VERBS: &[(&str, StepKind, &str, &str, bool)] = &[
    ("Read ", StepKind::Read, "Read", "Reading", true),
    (
        "Searched for ",
        StepKind::Search,
        "Searched for",
        "Searching for",
        false,
    ),
    ("Listed ", StepKind::List, "Listed", "Listing", true),
    (
        "Ran outside the sandbox: ",
        StepKind::Run,
        "Ran outside the sandbox",
        "Running outside the sandbox",
        false,
    ),
    ("Ran ", StepKind::Run, "Ran", "Running", false),
    ("Asked to edit ", StepKind::Edit, "Edited", "Editing", true),
    ("Edited ", StepKind::Edit, "Edited", "Editing", true),
    (
        "Delegated: ",
        StepKind::Delegate,
        "Delegated",
        "Delegating",
        false,
    ),
];

/// Collapse text meant for a single-line label onto its first non-empty
/// line, marking hidden lines with an ellipsis.
pub(crate) fn single_line(text: &str) -> String {
    let mut lines = text
        .split([
            '\n', '\r', '\u{000B}', '\u{000C}', '\u{0085}', '\u{2028}', '\u{2029}',
        ])
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let Some(first) = lines.next() else {
        return String::new();
    };
    let more = lines.next().is_some();
    if more && !first.ends_with('…') {
        format!("{first}…")
    } else {
        first.to_string()
    }
}

pub fn step_line(summary: &str) -> StepLine {
    let (nested, text) = match summary.strip_prefix("↳ ") {
        Some(rest) => (true, rest),
        None => (false, summary),
    };
    for &(prefix, kind, done, doing, path) in VERBS {
        let Some(arg) = text.strip_prefix(prefix) else {
            continue;
        };
        let arg = single_line(arg);
        let (arg, counts) = if kind == StepKind::Edit {
            split_counts(&arg)
        } else {
            (arg, None)
        };
        return StepLine {
            kind,
            verb: prefix.trim_end().trim_end_matches(':').to_string(),
            done: done.to_string(),
            doing: doing.to_string(),
            arg,
            path,
            counts,
            nested,
        };
    }
    let text = single_line(text);
    StepLine {
        kind: StepKind::Other,
        verb: text.clone(),
        done: text.clone(),
        doing: text,
        arg: String::new(),
        path: false,
        counts: None,
        nested,
    }
}

/// `a.rs (+12 −3)` as `a.rs` and the counts, with whatever followed them,
/// the error a failed edit adds, kept.
fn split_counts(text: &str) -> (String, Option<(usize, usize)>) {
    let parsed = text.find(" (+").and_then(|start| {
        let rest = &text[start + 3..];
        let end = rest.find(')')?;
        let (added, removed) = rest[..end].split_once(" \u{2212}")?;
        let counts = (added.parse().ok()?, removed.parse().ok()?);
        Some((format!("{}{}", &text[..start], &rest[end + 1..]), counts))
    });
    match parsed {
        Some((text, counts)) => (text, Some(counts)),
        None => (text.to_string(), None),
    }
}

pub(crate) fn icon_of(kind: StepKind) -> SidebarIcon {
    match kind {
        StepKind::Read => SidebarIcon::File,
        StepKind::Search => SidebarIcon::Search,
        StepKind::List => SidebarIcon::Folder,
        StepKind::Run => SidebarIcon::Terminal,
        StepKind::Edit => SidebarIcon::Pencil,
        StepKind::Delegate => SidebarIcon::Agents,
        StepKind::Other => SidebarIcon::Source,
    }
}

/// Whether what a step names reads as code: a path, a command, a pattern.
fn is_code(kind: StepKind) -> bool {
    !matches!(kind, StepKind::Delegate | StepKind::Other)
}

/// What the run is doing now, as its line says it: the verb, what it is
/// on, and whether that is code. The latest call still waiting on its
/// result, or thinking between calls. A queued run says what it waits for.
pub fn doing_now(run: &RunRecord) -> (String, String, bool) {
    let word = |w: &str| (w.to_string(), String::new(), false);
    match run.status {
        RunStatus::Queued => match run
            .latest_activity
            .as_deref()
            .and_then(|activity| activity.strip_prefix("Waiting "))
        {
            Some(what) => ("Waiting".to_string(), single_line(what), false),
            None => word("Queued"),
        },
        RunStatus::Starting => word("Starting"),
        RunStatus::Stopping => word("Stopping"),
        _ => doing_step(&run.steps).unwrap_or_else(|| word("Thinking")),
    }
}

/// The call the agent is waiting on, the latest first, as `doing_now`
/// words it.
pub fn doing_step(steps: &[RunStep]) -> Option<(String, String, bool)> {
    let step = steps
        .iter()
        .rev()
        .find(|s| s.pending && !s.note && !s.user)?;
    let line = step_line(&step.summary);
    Some((line.doing, line.arg, is_code(line.kind)))
}

/// How long a run has gone, from when it started, or from when it was
/// asked for while it waits.
fn elapsed(run: &RunRecord, now: jiff::Timestamp) -> String {
    let from = run.started_at.unwrap_or(run.queued_at);
    let ms = now.duration_since(from).as_millis().max(0);
    worked_for(u64::try_from(ms).unwrap_or(0))
}

/// "18.2k tokens", with what it cost when that is known.
fn usage_label(run: &RunRecord) -> Option<String> {
    let usage = run.usage.as_ref()?;
    let tokens = usage.input_tokens.unwrap_or(0) + usage.output_tokens.unwrap_or(0);
    if tokens == 0 {
        return None;
    }
    let mut label = match tokens {
        0..1_000 => format!("{tokens} tokens"),
        1_000..1_000_000 => format!("{:.1}k tokens", tokens as f64 / 1_000.0),
        _ => format!("{:.1}M tokens", tokens as f64 / 1_000_000.0),
    };
    if let Some(cost) = run.cost_usd {
        label.push_str(&format!(" \u{00b7} ${cost:.2}"));
    }
    Some(label)
}

// ---------------------------------------------------------------------
// Animated activity marks
// ---------------------------------------------------------------------

/// Seconds a spinner takes to turn once.
const TURN: f64 = 0.9;
/// How often a mark on the screen is drawn again.
const FRAME: Duration = Duration::from_millis(66);

/// A quarter arc going round a faint ring, sized by its style. It is
/// drawn, not an SVG, since vger draws an SVG unturned; each paint asks
/// for the next, so a spinner off the screen or gone costs nothing.
pub struct Spinner {
    id: ViewId,
    color: Box<dyn Fn() -> Color>,
    armed: Rc<Cell<bool>>,
}

pub fn spinner(color: impl theme::Ink) -> Spinner {
    Spinner {
        id: ViewId::new(),
        color: Box::new(color),
        armed: Rc::new(Cell::new(false)),
    }
}

impl View for Spinner {
    fn id(&self) -> ViewId {
        self.id
    }

    fn debug_name(&self) -> Cow<'static, str> {
        "spinner".into()
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let Some(layout) = self.id.get_layout() else {
            return;
        };
        let (width, height) = (f64::from(layout.size.width), f64::from(layout.size.height));
        let stroke = 1.5;
        let radius = width.min(height) / 2.0 - stroke / 2.0;
        if radius <= 0.0 {
            return;
        }
        let center = Point::new(width / 2.0, height / 2.0);
        cx.stroke(
            &Circle::new(center, radius),
            theme::border(),
            &Stroke::new(stroke),
        );
        let arc = floem::kurbo::Arc {
            center,
            radii: Vec2::new(radius, radius),
            start_angle: cycle(TURN) * TAU,
            sweep_angle: TAU / 4.0,
            x_rotation: 0.0,
        };
        cx.stroke(&arc, (self.color)(), &Stroke::new(stroke));
        next_frame(self.id, &self.armed);
    }
}

/// Fraction of a cycle elapsed, shared by marks that appeared at different times.
fn cycle(period: f64) -> f64 {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    (seconds / period).fract()
}

/// Asks for a mark's next frame from its paint, coalesced onto one shared
/// 66ms ticker so multiple simultaneous spinners/sparkles trigger a single
/// repaint pass per tick instead of N staggered timers.
fn next_frame(id: ViewId, armed: &Rc<Cell<bool>>) {
    use std::cell::RefCell;

    thread_local! {
        static TICK_SCHEDULED: Cell<bool> = const { Cell::new(false) };
        static PENDING_MARKS: RefCell<Vec<(ViewId, Rc<Cell<bool>>)>> =
            const { RefCell::new(Vec::new()) };
    }

    if !armed.replace(true) {
        let armed = armed.clone();
        PENDING_MARKS.with(|pending| pending.borrow_mut().push((id, armed)));
        if !TICK_SCHEDULED.replace(true) {
            floem::action::exec_after(FRAME, |_| {
                TICK_SCHEDULED.set(false);
                let batch =
                    PENDING_MARKS.with(|pending| std::mem::take(&mut *pending.borrow_mut()));
                for (view_id, flag) in batch {
                    flag.set(false);
                    if view_id.is_valid() {
                        view_id.request_paint();
                    }
                }
            });
        }
    }
}

/// The refresh arrow going round, sized by its style: something still
/// in progress. Drawn from the glyph's own strokes, as the spinner is
/// drawn and for its reason, and turning on its clock.
static REFRESH_STROKES: LazyLock<Vec<BezPath>> = LazyLock::new(|| {
    icons::REFRESH_PATHS
        .iter()
        .filter_map(|path| BezPath::from_svg(path).ok())
        .collect()
});

pub struct TurningArrow {
    id: ViewId,
    color: Box<dyn Fn() -> Color>,
    armed: Rc<Cell<bool>>,
    strokes: &'static [BezPath],
}

pub fn turning_arrow(color: impl theme::Ink) -> TurningArrow {
    TurningArrow {
        id: ViewId::new(),
        color: Box::new(color),
        armed: Rc::new(Cell::new(false)),
        strokes: &REFRESH_STROKES,
    }
}

impl View for TurningArrow {
    fn id(&self) -> ViewId {
        self.id
    }

    fn debug_name(&self) -> Cow<'static, str> {
        "turning arrow".into()
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let Some(layout) = self.id.get_layout() else {
            return;
        };
        let (width, height) = (f64::from(layout.size.width), f64::from(layout.size.height));
        // The glyph's 16px box, fitted to the view.
        let scale = width.min(height) / 16.0;
        if scale <= 0.0 {
            return;
        }
        // The way the arrow points: clockwise.
        let placed = Affine::translate((width / 2.0, height / 2.0))
            * Affine::rotate(cycle(TURN) * TAU)
            * Affine::scale(scale)
            * Affine::translate((-8.0, -8.0));
        let stroke = Stroke::new(icons::REFRESH_STROKE * scale);
        let color = (self.color)();
        for path in self.strokes {
            cx.stroke(&(placed * path), color, &stroke);
        }
        next_frame(self.id, &self.armed);
    }
}

/// A soft, slightly tilted band of the sparkles' blue. vger only takes
/// two stops from a gradient brush, so slide a cached SVG mask instead.
/// The sparkles already request each frame for the row.
pub fn working_shine() -> impl IntoView {
    static BAND: LazyLock<Drawing> = LazyLock::new(|| {
        Drawing::parse(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="240" height="80">
                <linearGradient id="shine" gradientUnits="userSpaceOnUse"
                    x1="26" x2="240" gradientTransform="skewX(-18)">
                    <stop offset="0" stop-opacity="0"/>
                    <stop offset=".2" stop-opacity=".15"/>
                    <stop offset=".4" stop-opacity=".85"/>
                    <stop offset=".5" stop-opacity="1"/>
                    <stop offset=".6" stop-opacity=".85"/>
                    <stop offset=".8" stop-opacity=".15"/>
                    <stop offset="1" stop-opacity="0"/>
                </linearGradient>
                <rect width="240" height="80" fill="url(#shine)"/>
            </svg>"#,
        )
        .expect("working shine")
    });
    floem::views::canvas(|cx, size| {
        if size.to_rect().is_zero_area() {
            return;
        }
        let natural = BAND.size();
        let band = natural * (size.height / natural.height);
        // Both ends of the loop put the whole band outside the row.
        let x = cycle(3.6) * (size.width + band.width) - band.width;
        // Translate the canvas. The software renderer treats an SVG's
        // origin as device pixels, which shortens the sweep at 2x.
        let transform = cx
            .world_transform
            .then_scale(cx.window_state.effective_scale());
        cx.clip(&size.to_rect().to_rounded_rect(theme::NAV_ROW_RADIUS));
        cx.set_transform(transform * Affine::translate((x, 0.0)));
        cx.draw_svg(
            BAND.as_svg(),
            band.to_rect(),
            Some(theme::running().with_alpha(0.11)),
        );
        cx.set_transform(transform);
        cx.clear_clip();
    })
    .debug_name("working shine")
}

/// The Agents sparkle alternates between opposite corners of the item's
/// glyph. The glyph returns to full strength as the sparkles trade off.
pub fn working_glyph(svg: String, ink: impl theme::Ink) -> impl IntoView {
    let glyph = icons::cached_svg_from_str(&svg).expect("item glyph");
    sparkles(Some(glyph), ink)
}

/// The same animation in the Agents icon's own 16px box.
pub fn working_sparkles() -> impl IntoView {
    sparkles(None, theme::running)
}

fn sparkles(
    glyph: Option<std::sync::Arc<icons::CachedSvg>>,
    ink: impl theme::Ink,
) -> impl IntoView {
    static STAR: LazyLock<BezPath> = LazyLock::new(|| {
        Affine::translate((-7.0, -9.2))
            * BezPath::from_svg(icons::AGENT_SPARKLE).expect("Agents sparkle")
    });
    let stroke = Stroke::new(icons::AGENT_STROKE);
    let armed = Rc::new(Cell::new(false));
    floem::views::canvas(move |cx, size| {
        let rect = size.to_rect();
        if rect.is_zero_area() {
            return;
        }
        let pulse = (cycle(1.8) * TAU).cos();
        let stars = if let Some(glyph) = &glyph {
            cx.draw_svg(
                floem_renderer::Svg {
                    tree: &glyph.tree,
                    hash: &glyph.hash,
                },
                rect,
                Some(ink().with_alpha(1.0 - 0.2 * pulse.powi(2) as f32)),
            );
            // Give the larger lower-left sparkle room to clear the branch node.
            [
                (Vec2::new(7.75, -7.75), pulse, 1.0),
                (Vec2::new(-8.5, 8.5), -pulse, 1.35),
            ]
        } else {
            // Keep the larger star visible as the small one brightens.
            [
                (Vec2::new(4.2, -4.2), pulse, 0.65),
                (Vec2::new(-1.0, 1.2), 0.4 - 0.6 * pulse, 1.25),
            ]
        };
        let center = rect.center().to_vec2();
        let color = theme::running();
        for (offset, beat, size) in stars {
            let strength = 0.5 + 0.5 * beat;
            let scale = size * (0.25 + 0.55 * strength);
            let placed = Affine::translate(center + offset) * Affine::scale(scale);
            cx.stroke(
                &(placed * &*STAR),
                color.with_alpha(strength as f32),
                &stroke,
            );
        }
        next_frame(cx.target_id.owning_id(), &armed);
    })
    .debug_name("working sparkles")
    .style(|s| s.size(16.0, 16.0))
}

/// A spinner in a thread's header while an agent works in the thread,
/// so a folded thread says so too.
pub fn running_mark(state: ReviewState, thread_id: String) -> impl IntoView {
    running_mark_any(state, vec![thread_id])
}

/// A spinner in a header while an agent works in any of `thread_ids`.
pub fn running_mark_any(state: ReviewState, thread_ids: Vec<String>) -> impl IntoView {
    let running = Memo::new(move |_| {
        state.comment_threads.with(|threads| {
            threads
                .iter()
                .any(|t| thread_ids.contains(&t.id) && t.running_run().is_some())
        })
    });
    dyn_container(
        move || running.get(),
        |running| {
            if !running {
                return Empty::new().into_any();
            }
            cards::tip(
                spinner(theme::running).style(|s| s.size(10.0, 10.0).margin_left(8.0)),
                "An agent is working in this thread".to_string(),
            )
            .into_any()
        },
    )
    .debug_name("thread-running")
    .style(|s| s.items_center().flex_shrink(0.0_f32))
}

// ---------------------------------------------------------------------
// The line over a running run
// ---------------------------------------------------------------------

fn timeline_action(s: floem::style::Style) -> floem::style::Style {
    clickable(s)
        .keyboard_navigable()
        .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
}

/// The activity lives in the byline, while the steps it folds live below.
#[derive(Clone, Copy)]
pub(super) struct RunLayout {
    pub expanded: RwSignal<bool>,
    pub width: RwSignal<f64>,
}

impl RunLayout {
    pub fn new() -> Self {
        Self {
            expanded: RwSignal::new(true),
            width: RwSignal::new(0.0),
        }
    }

    pub fn compact(self) -> bool {
        self.width.get() < 430.0
    }
}

/// The activity and elapsed time toggle the timeline once the run has
/// steps to fold. Keep Stop independent so folding the steps never hides
/// or triggers it.
pub(super) fn run_header(
    app: AppState,
    backend: Rc<Backend>,
    live: crate::review::threads::LiveRun,
    layout: RunLayout,
) -> impl IntoView {
    let doing_live = live.clone();
    let doing = Memo::new(move |_| doing_live.with(doing_now));
    let status_live = live.clone();
    let status = Memo::new(move |_| status_live.with(|run| run.status));
    let steps_live = live.clone();
    let has_steps = Memo::new(move |_| steps_live.with(|run| !run.steps.is_empty()));
    let run_id = live.with_untracked(|run| run.id.clone());
    let access = crate::review::threads::run_access_picker(backend.clone(), live.clone());
    let stop_word = move || {
        if status.get() == RunStatus::Queued {
            "Cancel"
        } else {
            "Stop"
        }
    };
    let stop = cards::tip_with(
        Stack::horizontal((
            sidebar_glyph(SidebarIcon::Stop, theme::fg_muted)
                .style(|s| s.size(13.0, 13.0).flex_shrink(0.0_f32)),
            Label::derived(move || stop_word().to_string()).style(move |s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::fg_muted())
                    .selectable(false)
                    .margin_left(3.0)
                    .apply_if(layout.compact(), |s| s.hide())
            }),
        ))
        .debug_name("run-stop")
        .action(move || backend.cancel_run(&run_id))
        .style(move |s| {
            timeline_action(s)
                .items_center()
                .justify_center()
                .height(24.0)
                .padding_horiz(if layout.compact() { 4.5 } else { 7.0 })
                .border(1.0)
                .border_radius(theme::RADIUS)
                .border_color(theme::activity_line())
                .background(theme::canvas())
                .hover(|s| {
                    s.border_color(theme::fg_muted())
                        .background(theme::canvas_hover())
                })
        }),
        move || stop_word().to_string(),
    )
    .style(move |s| {
        s.margin_left(if layout.compact() { 6.0 } else { 10.0 })
            .flex_shrink(0.0_f32)
            .apply_if(status.get() == RunStatus::Stopping, |s| s.hide())
    });
    let clock = live.clone();
    let elapsed_text = Memo::new(move |_| {
        let now = app.agent_now.get();
        format!("\u{00b7} {}", clock.with(|run| elapsed(run, now)))
    });
    let toggle = Stack::horizontal((
        doing_row(doing),
        Label::derived(move || elapsed_text.get())
            .debug_name("run-elapsed")
            .style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::activity_muted())
                    .margin_left(5.0)
                    .selectable(false)
                    .flex_shrink(0.0_f32)
            }),
        crate::ui::widgets::dynamic_sidebar_glyph(
            move || {
                if layout.expanded.get() {
                    SidebarIcon::ChevronDown
                } else {
                    SidebarIcon::ChevronRight
                }
            },
            theme::activity_muted,
        )
        .debug_name("run-chevron")
        .style(move |s| {
            s.size(11.0, 11.0)
                .margin_left(4.0)
                .flex_shrink(0.0_f32)
                .apply_if(!has_steps.get() || layout.width.get() < 290.0, |s| s.hide())
        }),
    ))
    .debug_name("run-toggle")
    .on_event(el::Click, move |_, _| {
        if has_steps.get_untracked() {
            layout.expanded.update(|open| *open = !*open);
            EventPropagation::Stop
        } else {
            EventPropagation::Continue
        }
    })
    .style(move |s| {
        s.height(24.0)
            .items_center()
            .min_width(0.0)
            .selectable(false)
            .apply_if(has_steps.get(), timeline_action)
    });
    // Token counts and long commands belong in the tip so hovering never
    // displaces a stop button or a model name.
    let toggle = cards::tip_with(toggle, move || {
        let (verb, arg, _) = doing.get_untracked();
        let mut text = format!("{verb} {arg}").trim_end().to_string();
        if let Some(usage) = live.with_untracked(usage_label) {
            text.push_str(" \u{00b7} ");
            text.push_str(&usage);
        }
        text
    })
    .style(|s| s.min_width(0.0));
    Stack::horizontal((toggle, access, stop))
        .debug_name("run-header")
        .style(|s| s.items_center().min_width(0.0).height(24.0))
}

/// A spinner, then what the agent is doing and what to, as `doing_now`
/// words it, the start of a running run's line.
pub fn doing_row(doing: Memo<(String, String, bool)>) -> impl IntoView {
    Stack::horizontal((
        spinner(theme::running)
            .style(|s| s.size(13.0, 13.0).flex_shrink(0.0_f32).margin_right(6.0)),
        // A step no verb matched, such as an approval prompt, is all verb:
        // it gives way at the edge instead of the missing argument.
        Label::derived(move || doing.get().0).style(move |s| {
            let alone = doing.with(|(verb, arg, _)| arg.is_empty() || verb.len() > 10);
            s.font_size(theme::TEXT_META)
                .font_weight(theme::weight_emphasis())
                .color(theme::review_accent())
                .selectable(false)
                .apply_if(alone, |s| s.text_ellipsis().min_width(0.0))
                .apply_if(!alone, |s| s.flex_shrink(0.0_f32))
        }),
        Label::derived(move || doing.get().1).style(move |s| {
            let (_, arg, code) = doing.get();
            s.font_size(if code {
                theme::TEXT_BADGE
            } else {
                theme::TEXT_META
            })
            .apply_if(code, |s| s.font_family(theme::CODE_FONT_STACK.to_string()))
            .color(theme::fg_muted())
            .margin_left(5.0)
            .selectable(false)
            .text_ellipsis()
            .min_width(0.0)
            .apply_if(arg.is_empty(), |s| s.hide())
        }),
    ))
    .debug_name("run-doing")
    .style(|s| s.items_center().min_width(0.0))
}

// ---------------------------------------------------------------------
// The steps and words
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Segment {
    Note(String),
    Tools(Vec<RunStep>),
    /// What the reader said while it worked, and whether it is unread.
    Steer(String, bool),
}

/// The steps as the agent went: each thing it said, each run of calls
/// between, and what the reader told it.
fn segments(steps: &[RunStep]) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    for step in steps {
        if step.user {
            out.push(Segment::Steer(step.summary.clone(), step.pending));
        } else if step.note {
            out.push(Segment::Note(step.summary.clone()));
        } else if let Some(Segment::Tools(calls)) = out.last_mut() {
            calls.push(step.clone());
        } else {
            out.push(Segment::Tools(vec![step.clone()]));
        }
    }
    out
}

/// Where a run of calls sits: the latest while the run goes, one before
/// it, or one of a run that is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Place {
    Live,
    Past,
    Done,
}

/// The agent's words and its calls, in the order it went. While it runs
/// the latest box shows its last rows and the ones before fold to a
/// count; once it is over every box is whole. What the reader opens is
/// kept across events, which build only the part that changed.
pub fn timeline(
    state: ReviewState,
    steps: impl Fn() -> Vec<RunStep> + 'static,
    running: impl Fn() -> bool + 'static,
) -> impl IntoView {
    let opened: RwSignal<HashSet<usize>> = RwSignal::new(HashSet::new());
    let whole = RwSignal::new(false);
    let items = Memo::new(move |_| {
        let segments = segments(&steps());
        let running = running();
        let latest = segments
            .iter()
            .rposition(|s| matches!(s, Segment::Tools(_)));
        segments
            .into_iter()
            .enumerate()
            .map(|(i, segment)| {
                let place = match &segment {
                    // Notes render identically live or done; keeping Place
                    // constant avoids rebuilding and re-parsing completed
                    // note Markdown whenever the run advances or ends.
                    Segment::Note(_) | Segment::Steer(_, false) => Place::Done,
                    Segment::Steer(_, true) => {
                        if running {
                            Place::Live
                        } else {
                            Place::Done
                        }
                    }
                    Segment::Tools(_) => match running {
                        false => Place::Done,
                        true if Some(i) == latest => Place::Live,
                        true => Place::Past,
                    },
                };
                (i, segment, place)
            })
            .collect::<Vec<_>>()
    });
    #[derive(Clone)]
    struct KeyedSegment {
        index: usize,
        segment: Segment,
        place: Place,
    }

    #[derive(Clone, PartialEq, Eq, Hash)]
    enum SegmentKey {
        LiveTools(usize),
        Other(usize, Segment, Place),
    }

    impl KeyedSegment {
        fn key(&self) -> SegmentKey {
            match (&self.segment, self.place) {
                (Segment::Tools(_), Place::Live) => SegmentKey::LiveTools(self.index),
                _ => SegmentKey::Other(self.index, self.segment.clone(), self.place),
            }
        }
    }

    impl PartialEq for KeyedSegment {
        fn eq(&self, other: &Self) -> bool {
            self.key() == other.key()
        }
    }

    let keyed_items = Memo::new(move |_| {
        items.with(|items| {
            items
                .iter()
                .map(|(i, segment, place)| KeyedSegment {
                    index: *i,
                    segment: segment.clone(),
                    place: *place,
                })
                .collect::<Vec<_>>()
        })
    });

    dyn_stack(
        move || keyed_items.get(),
        KeyedSegment::key,
        move |entry| match entry.segment {
            Segment::Note(text) => note_view(state, &text),
            Segment::Steer(text, unread) => steer_view(state, &text, unread, entry.place),
            Segment::Tools(calls) => match entry.place {
                Place::Live => {
                    let seg_index = entry.index;
                    let live_calls = Memo::new(move |_| {
                        items.with(|all| {
                            all.get(seg_index)
                                .and_then(|(_, seg, _)| match seg {
                                    Segment::Tools(c) => Some(c.clone()),
                                    _ => None,
                                })
                                .unwrap_or_default()
                        })
                    });
                    live_box_reactive(state, live_calls, whole)
                }
                Place::Past => folded_box(state, entry.index, calls, opened),
                Place::Done => tools_box(rows(state, &calls, false)).into_any(),
            },
        },
    )
    .debug_name("run-timeline")
    .style(|s| s.flex_col().width_full().gap(8.0))
}

fn note_view(state: ReviewState, text: &str) -> floem::AnyView {
    Container::new(markdown::render_linked_as(text, state, BodyKind::Agent))
        .debug_name("run-note")
        .style(|s| s.width_full().min_width(0.0))
        .into_any()
}

/// What the reader told the agent, set off by a rule at its left. One
/// not yet read says so: waiting while the run goes, never once it is
/// over.
fn steer_view(state: ReviewState, text: &str, unread: bool, place: Place) -> floem::AnyView {
    let caption = match (unread, place) {
        (false, _) => None,
        (true, Place::Done) => Some("The agent ended without reading this"),
        (true, _) => Some("The agent reads this after its current step"),
    };
    Stack::vertical((
        Label::derived(|| "You".to_string()).style(|s| {
            s.font_size(theme::TEXT_META)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg_muted())
                .selectable(false)
        }),
        Container::new(markdown::render_linked(text, state))
            .style(|s| s.width_full().min_width(0.0)),
        match caption {
            Some(caption) => Label::derived(move || caption.to_string())
                .debug_name("run-steer-unread")
                .style(|s| {
                    s.font_size(theme::TEXT_META)
                        .color(theme::fg_muted())
                        .selectable(false)
                })
                .into_any(),
            None => Empty::new().into_any(),
        },
    ))
    .debug_name("run-steer")
    .style(|s| {
        s.flex_col()
            .width_full()
            .min_width(0.0)
            .gap(2.0)
            .padding_left(10.0)
            .border_left(2.0)
            .border_color(theme::border())
    })
    .into_any()
}

/// The line is behind the icons, which mask it in the colour of the
/// comment. It stops at the centres of the first and last row.
fn tools_box(inner: impl IntoView + 'static) -> impl IntoView {
    let line = Empty::new().debug_name("step-connector").style(|s| {
        s.absolute()
            .inset_left(7.5)
            .inset_top(12.0)
            .inset_bottom(12.0)
            .width(1.0)
            .background(theme::activity_line())
            .pointer_events_none()
    });
    Stack::vertical((line, inner))
        .debug_name("run-steps")
        .style(|s| s.flex_col().width_full().min_width(0.0))
}

fn rows(state: ReviewState, calls: &[RunStep], live: bool) -> impl IntoView {
    Stack::vertical_from_iter(calls.iter().map(|call| step_row(state, call.clone(), live)))
        .style(|s| s.flex_col().width_full().min_width(0.0))
}

/// The latest run of calls: its last `TAIL` rows, and a line for the
/// ones before that shows them all. Updates incrementally as new calls
/// stream in without rebuilding unchanged visible rows or the outer box.
fn live_box_reactive(
    state: ReviewState,
    calls: Memo<Vec<RunStep>>,
    whole: RwSignal<bool>,
) -> floem::AnyView {
    let more = Memo::new(move |_| calls.with(|c| c.len().saturating_sub(TAIL)));
    let hidden_count = Memo::new(move |_| if whole.get() { 0 } else { more.get() });
    let earlier = dyn_container(
        move || (more.get(), whole.get()),
        move |(count, open)| {
            if count == 0 {
                return Empty::new().into_any();
            }
            let text = if open {
                "Hide earlier steps".to_string()
            } else {
                count_of(count, "earlier step", "earlier steps")
            };
            fold_row(text, open, move || whole.set(!open)).into_any()
        },
    )
    .style(|s| s.width_full());
    let visible_calls = Memo::new(move |_| {
        let hidden = hidden_count.get();
        calls.with(|c| {
            c.iter()
                .enumerate()
                .skip(hidden)
                .map(|(idx, step)| (idx, step.clone()))
                .collect::<Vec<_>>()
        })
    });
    let step_rows = dyn_stack(
        move || visible_calls.get(),
        |(idx, step)| (*idx, step.clone()),
        move |(_, step)| step_row(state, step, true),
    )
    .style(|s| s.flex_col().width_full().min_width(0.0));
    tools_box(Stack::vertical((earlier, step_rows)).style(|s| s.flex_col().width_full())).into_any()
}

/// A run of calls the agent has talked past, folded to what it did until
/// it is clicked.
fn folded_box(
    state: ReviewState,
    index: usize,
    calls: Vec<RunStep>,
    opened: RwSignal<HashSet<usize>>,
) -> floem::AnyView {
    let calls = Rc::new(calls);
    let summary = steps_summary(&calls);
    let open = Memo::new(move |_| opened.with(|o| o.contains(&index)));
    tools_box(dyn_container(
        move || open.get(),
        move |open| {
            let line = fold_row(summary.clone(), open, move || {
                opened.update(|o| {
                    if !o.remove(&index) {
                        o.insert(index);
                    }
                })
            });
            if open {
                Stack::vertical((line, rows(state, &calls, true)))
                    .style(|s| s.flex_col().width_full())
                    .into_any()
            } else {
                line.into_any()
            }
        },
    ))
    .into_any()
}

/// A chevron and a summary that opens or closes the earlier steps.
fn fold_row(text: String, open: bool, toggle: impl Fn() + 'static) -> impl IntoView {
    Stack::horizontal((
        Container::new(
            sidebar_glyph(
                if open {
                    SidebarIcon::ChevronDown
                } else {
                    SidebarIcon::ChevronRight
                },
                theme::activity_muted,
            )
            .style(|s| s.size(10.0, 10.0)),
        )
        .style(|s| {
            s.width(16.0)
                .height(18.0)
                .background(theme::private_bg())
                .items_center()
                .justify_center()
                .flex_shrink(0.0_f32)
        }),
        Label::derived(move || text.clone()).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::activity_muted())
                .margin_left(8.0)
                .selectable(false)
        }),
    ))
    .on_event_stop(el::Click, move |_, _| toggle())
    .debug_name("run-fold")
    .style(|s| timeline_action(s).items_center().width_full().height(25.0))
}

/// One call: its icon, or a spinner while it goes; its verb; what it was
/// on, a link when the file can open; and what an edit added and
/// removed. A call that failed is red, with what went wrong after it.
fn step_row(state: ReviewState, step: RunStep, live: bool) -> floem::AnyView {
    let line = step_line(&step.summary);
    let pending = live && step.pending;
    let failed = !step.ok;
    let icon = if pending {
        spinner(theme::running)
            .style(|s| s.size(11.0, 11.0))
            .into_any()
    } else if failed {
        sidebar_glyph(SidebarIcon::Warning, theme::review_error)
            .style(|s| s.size(13.0, 13.0))
            .into_any()
    } else {
        let ink: fn() -> Color = if matches!(line.kind, StepKind::Read | StepKind::Edit) {
            theme::activity_file
        } else {
            theme::activity_muted
        };
        sidebar_glyph(icon_of(line.kind), ink)
            .style(|s| s.size(15.0, 15.0))
            .into_any()
    };
    let (verb, ink): (_, fn() -> Color) = if pending {
        (line.doing, theme::review_accent)
    } else if failed {
        (line.verb, theme::review_error)
    } else {
        (line.done, theme::activity_muted)
    };
    let arg = if line.arg.is_empty() {
        Empty::new().into_any()
    } else if line.path && !failed {
        step_path(state, line.arg.clone())
    } else {
        step_argument(line.arg.clone(), is_code(line.kind), failed)
    };
    let counts = match line.counts {
        Some((added, removed)) => Stack::horizontal((
            Label::derived(move || format!("+{added}")).style(|s| {
                s.font_family(theme::CODE_FONT_STACK.to_string())
                    .font_size(theme::TEXT_BADGE)
                    .color(theme::activity_added())
            }),
            Label::derived(move || format!("\u{2212}{removed}")).style(|s| {
                s.font_family(theme::CODE_FONT_STACK.to_string())
                    .font_size(theme::TEXT_BADGE)
                    .color(theme::review_error())
            }),
        ))
        .style(|s| s.gap(4.0).margin_left(6.0).flex_shrink(0.0_f32))
        .into_any(),
        None => Empty::new().into_any(),
    };
    let nested = line.nested;
    let alone = line.arg.is_empty();
    Stack::horizontal((
        Container::new(icon).style(|s| {
            s.width(16.0)
                .height(19.0)
                .background(theme::private_bg())
                .items_center()
                .justify_center()
                .flex_shrink(0.0_f32)
        }),
        // A step no verb matched, often an error, is all verb: it gives
        // way at the edge instead of the missing argument.
        Label::derived(move || verb.clone()).style(move |s| {
            s.font_size(theme::TEXT_META)
                .color(ink())
                .margin_left(8.0)
                .apply_if(!alone, |s| s.min_width(34.0))
                .apply_if(alone, |s| s.text_ellipsis().min_width(0.0))
                .apply_if(!alone, |s| s.flex_shrink(0.0_f32))
        }),
        Container::new(arg).style(|s| s.margin_left(6.0).min_width(0.0).flex_shrink(1.0_f32)),
        counts,
    ))
    .debug_name("run-step")
    .style(move |s| {
        s.items_center()
            .width_full()
            .min_width(0.0)
            .min_height(25.0)
            .apply_if(nested, |s| s.padding_left(18.0))
    })
    .into_any()
}

/// A long command stays on one line until opened. Wrap even a single
/// argument without spaces so it never widens the code pane.
fn step_argument(arg: String, code: bool, failed: bool) -> floem::AnyView {
    use floem::style::TextOverflow;
    use floem::text::{OverflowWrap, TextOverflowChanged, WordBreakStrength};

    let clipped = RwSignal::new(false);
    let expanded = RwSignal::new(false);
    let label = Label::new(&arg)
        .debug_name("step-argument")
        .on_event_cont(
            TextOverflowChanged::listener(),
            move |_, event: &TextOverflowChanged| {
                clipped.set(event.is_overflowing);
            },
        )
        .action(move || {
            if clipped.get_untracked() || expanded.get_untracked() {
                expanded.update(|open| *open = !*open);
            }
        })
        .style(move |s| {
            let open = expanded.get();
            s.font_size(if code {
                theme::TEXT_BADGE
            } else {
                theme::TEXT_META
            })
            .apply_if(code, |s| s.font_family(theme::CODE_FONT_STACK.to_string()))
            .color(if failed {
                theme::review_error()
            } else {
                theme::activity_text()
            })
            .min_width(0.0)
            .apply_if(open || clipped.get(), timeline_action)
            .apply_if(!open, |s| s.text_ellipsis())
            .apply_if(open, |s| {
                s.text_overflow(TextOverflow::Wrap {
                    overflow_wrap: OverflowWrap::Anywhere,
                    word_break: WordBreakStrength::Normal,
                })
                .padding_vert(4.0)
            })
        });
    cards::tip_with(label, move || {
        if expanded.get_untracked() {
            "Collapse line".to_string()
        } else {
            arg.clone()
        }
    })
    .style(move |s| {
        s.min_width(0.0)
            .max_width_full()
            .apply_if(!clipped.get() && !expanded.get(), |s| {
                s.pointer_events_none()
            })
    })
    .into_any()
}

/// Let long directories yield space to the filename. A linked path
/// opens in Code, including clicks on its directory or arrow.
fn step_path(state: ReviewState, path: String) -> floem::AnyView {
    let link = Refs::of(state).and_then(|refs| refs.file(&written_place(&path)?));
    let linked = link.is_some();
    let split = path.rfind('/').map_or(0, |at| at + 1);
    let (dir, name) = path.split_at(split);
    let part = |s: floem::style::Style| {
        s.font_family(theme::CODE_FONT_STACK.to_string())
            .font_size(theme::TEXT_BADGE)
            .text_ellipsis()
            .min_width(0.0)
    };
    let dir = Label::new(dir).style(move |s| {
        part(s)
            .color(theme::activity_muted())
            .flex_shrink(5.0_f32)
            .apply_if(split == 0, |s| s.hide())
    });
    let name = Label::new(name).style(move |s| {
        part(s).color(theme::activity_text()).apply_if(linked, |s| {
            s.color(theme::review_accent())
                .font_weight(theme::weight_strong())
        })
    });
    let arrow = if linked {
        sidebar_glyph(SidebarIcon::ArrowUpRight, theme::review_accent)
            .style(|s| s.size(13.0, 13.0).margin_left(2.0).flex_shrink(0.0_f32))
            .into_any()
    } else {
        Empty::new().into_any()
    };
    let row = Stack::horizontal((dir, name, arrow)).style(move |s| {
        s.items_center()
            .min_width(0.0)
            .apply_if(linked, crate::ui::widgets::underlined_link)
    });
    let row = match link {
        Some(link) => {
            let target = CodeLink::File {
                path: link.path,
                at: None,
                base: false,
            };
            row.on_event_stop(el::Click, move |cx, _| {
                target.open(state, crate::ui::OpenIn::for_click(cx));
            })
            .debug_name("step-file")
            .style(timeline_action)
            .into_any()
        }
        None => row.into_any(),
    };
    cards::tip(row, path).style(|s| s.min_width(0.0)).into_any()
}

// ---------------------------------------------------------------------
// A run that is over
// ---------------------------------------------------------------------

/// The line over a run that is over, "Worked for 4m 12s · read 11 files,
/// ran 4 commands", which opens its words and calls beneath it. When the
/// run has no steps to open, the line stays plain text without a toggle.
pub fn run_fold(state: ReviewState, run: &RunRecord, mut steps: Vec<RunStep>) -> impl IntoView {
    // A run that finished with the reader's words unread asked them as
    // the next question, which the thread shows.
    if run.status == RunStatus::Completed {
        steps.retain(|step| !(step.user && step.pending));
    }
    let (main, detail) = fold_words(run, &steps);
    let alone = detail.is_empty();
    if steps.is_empty() {
        return Stack::horizontal((Label::derived(move || main.clone()).style(|s| {
            s.font_size(theme::TEXT_META)
                .color(theme::activity_muted())
                .selectable(false)
                .text_ellipsis()
                .min_width(0.0)
        }),))
        .debug_name("run-fold")
        .style(|s| s.items_center().width_full().min_width(0.0).height(24.0))
        .into_any();
    }
    let run_id = run.id.clone();
    let open = Memo::new(move |_| state.expanded_runs.with(|e| e.contains(&run_id)));
    let toggle_id = run.id.clone();
    let steps = Rc::new(steps);
    Stack::vertical((
        Stack::horizontal((
            Container::new(dyn_container(
                move || open.get(),
                |open| {
                    sidebar_glyph(
                        if open {
                            SidebarIcon::ChevronDown
                        } else {
                            SidebarIcon::ChevronRight
                        },
                        theme::review_accent,
                    )
                    .style(|s| s.size(10.0, 10.0))
                    .into_any()
                },
            ))
            // Flush with the prose, and as wide as the running line's
            // spinner, so the words start where they did.
            .style(|s| s.width(12.0).items_center().flex_shrink(0.0_f32)),
            Label::derived(move || main.clone()).style(move |s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::review_accent())
                    .margin_left(8.0)
                    .selectable(false)
                    .apply_if(alone, |s| s.text_ellipsis().min_width(0.0))
                    .apply_if(!alone, |s| s.flex_shrink(0.0_f32))
            }),
            Label::derived(move || detail.clone()).style(move |s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg_muted())
                    .margin_left(5.0)
                    .selectable(false)
                    .text_ellipsis()
                    .min_width(0.0)
                    .apply_if(alone, |s| s.hide())
            }),
        ))
        .on_event_stop(el::Click, move |_, _| {
            state.expanded_runs.update(|e| {
                if !e.remove(&toggle_id) {
                    e.insert(toggle_id.clone());
                }
            })
        })
        .debug_name("run-fold")
        .style(|s| {
            timeline_action(s)
                .items_center()
                .width_full()
                .min_width(0.0)
                .height(24.0)
        }),
        dyn_container(
            move || open.get(),
            move |open| {
                if !open {
                    return Empty::new().into_any();
                }
                let steps = steps.clone();
                Container::new(timeline(state, move || steps.as_ref().clone(), || false))
                    .style(|s| s.width_full().padding_top(6.0))
                    .into_any()
            },
        )
        .style(|s| s.width_full()),
    ))
    .style(|s| s.flex_col().width_full())
    .into_any()
}

/// The fold's words: how long the run worked, and, after a dot, what it
/// did. Only what it did when how long is not known.
fn fold_words(run: &RunRecord, steps: &[RunStep]) -> (String, String) {
    let main = crate::review::threads::run_summary(run);
    let did = steps_summary(steps);
    if !main.starts_with("Worked for") || did == "No steps" {
        return (main, String::new());
    }
    let mut did = did;
    if let Some(first) = did.get_mut(0..1) {
        first.make_ascii_lowercase();
    }
    (main, format!("\u{00b7} {did}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The turning arrow draws both of Refresh's strokes, inside the
    /// glyph's box and about its centre, so it turns in place.
    #[test]
    fn the_turning_arrow_is_the_refresh_glyph() {
        use floem::kurbo::Shape;

        let arrow = turning_arrow(theme::fg_muted);
        assert_eq!(arrow.strokes.len(), icons::REFRESH_PATHS.len());
        let arc = arrow.strokes[0].bounding_box();
        assert!(
            (arc.center() - Point::new(8.0, 8.0)).hypot() < 0.1,
            "{arc:?}"
        );
        for stroke in arrow.strokes {
            let bounds = stroke.bounding_box();
            assert!(
                bounds.x0 >= 0.0 && bounds.y0 >= 0.0 && bounds.x1 <= 16.0 && bounds.y1 <= 16.0,
                "{bounds:?}"
            );
        }
    }

    #[test]
    fn a_step_line_is_read_back_into_its_parts() {
        let read = step_line("Read src/db.rs");
        assert_eq!(
            (read.kind, read.done.as_str(), read.doing.as_str()),
            (StepKind::Read, "Read", "Reading")
        );
        assert_eq!(read.arg, "src/db.rs");
        assert!(read.path);

        let search = step_line("Searched for fn open in src");
        assert_eq!(
            (search.kind, search.doing.as_str()),
            (StepKind::Search, "Searching for")
        );
        assert_eq!(search.arg, "fn open in src");

        let outside = step_line("Ran outside the sandbox: git commit -m x");
        assert_eq!(
            (outside.kind, outside.done.as_str()),
            (StepKind::Run, "Ran outside the sandbox")
        );
        assert_eq!(outside.arg, "git commit -m x");

        let nested = step_line("↳ Ran cargo test");
        assert!(nested.nested);
        assert_eq!(nested.arg, "cargo test");

        let other = step_line("WebFetch https://example.com");
        assert_eq!(other.kind, StepKind::Other);
        assert_eq!(other.done, "WebFetch https://example.com");
    }

    #[test]
    fn an_edit_s_counts_come_off_its_line_and_its_error_stays() {
        let edit = step_line("Asked to edit src/db.rs (+12 \u{2212}3)");
        assert_eq!(
            (edit.done.as_str(), edit.verb.as_str()),
            ("Edited", "Asked to edit")
        );
        assert_eq!(edit.arg, "src/db.rs");
        assert_eq!(edit.counts, Some((12, 3)));

        let denied = step_line("Asked to edit a.rs (+1 \u{2212}0): not allowed");
        assert_eq!(denied.arg, "a.rs: not allowed");
        assert_eq!(denied.counts, Some((1, 0)));

        let codex = step_line("Edited a.rs, b.rs");
        assert_eq!((codex.arg.as_str(), codex.counts), ("a.rs, b.rs", None));
    }

    fn step(summary: &str, pending: bool) -> RunStep {
        RunStep {
            summary: summary.into(),
            ok: true,
            note: false,
            pending,
            user: false,
        }
    }

    #[test]
    fn the_run_says_what_it_is_doing_now() {
        let mut run = RunRecord {
            status: RunStatus::Running,
            ..RunRecord::default()
        };
        assert_eq!(doing_now(&run).0, "Thinking");
        run.steps = vec![step("Read a.rs", false), step("Searched for foo", true)];
        assert_eq!(
            doing_now(&run),
            ("Searching for".into(), "foo".into(), true)
        );
        run.steps[1].pending = false;
        assert_eq!(doing_now(&run).0, "Thinking", "nothing waiting, it thinks");
        run.status = RunStatus::Queued;
        assert_eq!(doing_now(&run).0, "Queued");
        run.latest_activity = Some("Waiting for the Work run in this worktree".into());
        assert_eq!(
            doing_now(&run),
            (
                "Waiting".into(),
                "for the Work run in this worktree".into(),
                false
            )
        );
    }

    #[test]
    fn calls_between_words_group_together() {
        let note = |text: &str| RunStep {
            summary: text.into(),
            ok: true,
            note: true,
            pending: false,
            user: false,
        };
        let steps = vec![
            note("Looking."),
            step("Read a.rs", false),
            step("Read b.rs", false),
            note("Now the log."),
            step("Ran git log", false),
        ];
        let got = segments(&steps);
        assert_eq!(got.len(), 4);
        assert!(matches!(&got[1], Segment::Tools(calls) if calls.len() == 2));
        assert!(matches!(&got[3], Segment::Tools(calls) if calls.len() == 1));
    }

    #[test]
    fn usage_reads_in_thousands_with_its_cost() {
        let mut run = RunRecord::default();
        assert_eq!(usage_label(&run), None);
        run.usage = Some(perch_core::RunUsage {
            input_tokens: Some(18_000),
            output_tokens: Some(200),
            cached_input_tokens: None,
        });
        assert_eq!(usage_label(&run).as_deref(), Some("18.2k tokens"));
        run.cost_usd = Some(0.214);
        assert_eq!(
            usage_label(&run).as_deref(),
            Some("18.2k tokens \u{00b7} $0.21")
        );
    }

    #[test]
    fn a_finished_run_folds_to_how_long_and_what_it_did() {
        let run = RunRecord {
            status: RunStatus::Completed,
            duration_ms: Some(252_400),
            ..RunRecord::default()
        };
        let steps = vec![step("Read a.rs", false), step("Ran git log", false)];
        assert_eq!(
            fold_words(&run, &steps),
            (
                "Worked for 4m 12s".into(),
                "\u{00b7} read 1 file, ran 1 command".into()
            )
        );
        assert_eq!(
            fold_words(&run, &[]),
            ("Worked for 4m 12s".into(), String::new())
        );
    }

    /// A failed call's line, however long its error, stops at the edge of
    /// the inset, and does not widen the calls beside it.
    #[test]
    fn a_long_failed_step_stays_inside_its_box() {
        use floem::headless::{HeadlessHarness, TestRoot};

        let root = TestRoot::new();
        let failed = |summary: &str| RunStep {
            ok: false,
            ..step(summary, false)
        };
        let calls = vec![
            step("Read src/db.rs", false),
            failed("Ran cat INDEX.md && ls; grep -ril \"with_db_cache\\|share\" . | head: This Bash command contains multiple operations"),
            failed("Bash: This Bash command contains multiple operations. The following part requires approval: cd /Users/someone/.perch/context"),
        ];
        let view = Container::new(tools_box(rows(ReviewState::new(), &calls, false)))
            .debug_name("page")
            .style(|s| s.width(300.0).height_full());
        let mut harness = HeadlessHarness::new_with_size(root, view, 600.0, 300.0);
        for _ in 0..2 {
            harness.rebuild();
            harness.paint();
        }
        let right = crate::review::header::tests::rect(&harness, "page").x1;
        let mut ends = Vec::new();
        fn walk(id: floem::ViewId, ends: &mut Vec<f64>) {
            ends.push(id.get_visual_rect_no_clip().x1);
            for child in id.children() {
                walk(child, ends);
            }
        }
        let page = crate::review::header::tests::named(harness.root_id(), "page").unwrap();
        walk(page, &mut ends);
        let widest = ends.into_iter().fold(0.0, f64::max);
        assert!(
            widest <= right + 0.5,
            "a view ends at {widest}, past {right}"
        );
    }

    /// A long running step — whether its line matched a verb or not, such
    /// as an approval prompt — stops before the elapsed time and Stop, and
    /// never runs past the edge of its card.
    #[test]
    fn a_long_running_step_stays_inside_its_header() {
        use floem::headless::{HeadlessHarness, TestRoot};

        let root = TestRoot::new();
        let app = AppState::new();
        let run = RwSignal::new(RunRecord {
            status: RunStatus::Running,
            mode: perch_core::RunMode::Work,
            approvals: Some(perch_core::Approvals::Never),
            steps: vec![step(
                "Asked: Run outside the sandbox: git log -n 5 --oneline && rg -i \"SST_FORMAT_VERSION|format_version|FormatVersion|FullCompaction|compaction\" crates/slatedb/src",
                true,
            )],
            ..RunRecord::default()
        });
        let live = crate::review::threads::LiveRun::Streaming(Memo::new(move |_| {
            std::sync::Arc::new(run.get())
        }));
        let view = Container::new(run_header(
            app,
            Rc::new(Backend::detached()),
            live,
            RunLayout::new(),
        ))
        .debug_name("page")
        .style(|s| s.width(300.0).height_full());
        let mut harness = HeadlessHarness::new_with_size(root, view, 600.0, 120.0);

        let check_bounds = |harness: &mut HeadlessHarness, label: &str| {
            for _ in 0..2 {
                harness.rebuild();
                harness.paint();
            }
            let right = crate::review::header::tests::rect(harness, "page").x1;
            let elapsed = crate::review::header::tests::rect(harness, "run-elapsed");
            let access = crate::review::header::tests::rect(harness, "run-access");
            let stop = crate::review::header::tests::rect(harness, "run-stop");
            let doing =
                crate::review::header::tests::named(harness.root_id(), "run-doing").unwrap();

            fn max_x1(id: floem::ViewId) -> f64 {
                id.children()
                    .into_iter()
                    .map(max_x1)
                    .fold(id.get_visual_rect_no_clip().x1, f64::max)
            }

            let page = crate::review::header::tests::named(harness.root_id(), "page").unwrap();
            let widest = max_x1(page);
            assert!(
                widest <= right + 0.5,
                "{label}: a view ends at {widest}, past {right}"
            );
            let doing_right = max_x1(doing);
            assert!(
                doing_right <= elapsed.x0 + 0.5,
                "{label}: doing ends at {doing_right}, overlapping elapsed at {}",
                elapsed.x0
            );
            assert!(
                elapsed.x1 <= access.x0 + 0.5 && access.width() > 0.0 && access.x1 <= stop.x0 + 0.5,
                "{label}: run controls overlap: {elapsed:?} {access:?} {stop:?}"
            );
        };

        check_bounds(&mut harness, "unmatched step");

        run.update(|r| {
            r.steps = vec![step(
                "Ran git log -n 5 --oneline && rg -i \"SST_FORMAT_VERSION|format_version|FormatVersion|FullCompaction|compaction\" crates/slatedb/src",
                true,
            )];
        });
        check_bounds(&mut harness, "matched step");

        run.update(|r| {
            r.steps = vec![step(
                "Asked: Run outside the sandbox: git log -n 5 --oneline && rg -i \"SST_FORMAT_VERSION|format_version|FormatVersion|FullCompaction|compaction\" crates/slatedb/src",
                true,
            )];
        });
        check_bounds(&mut harness, "back to unmatched step");
    }

    #[test]
    fn a_clipped_command_can_be_opened_and_closed_in_place() {
        use crate::ui::agents::test_support::{click, settle};
        use floem::headless::{HeadlessHarness, TestRoot};
        let root = TestRoot::new();
        let row = step_row(
            ReviewState::new(),
            step(&format!("Ran rg {}", "a".repeat(128)), false),
            true,
        );
        let page = Stack::vertical((row,)).style(|s| s.width(300.0).flex_col());
        let mut harness = HeadlessHarness::new_with_size(root, page, 350.0, 300.0);
        settle(&mut harness);
        let height =
            |h: &HeadlessHarness| crate::review::header::tests::rect(h, "run-step").height();
        let folded = height(&harness);
        click(&mut harness, "step-argument");
        assert!(height(&harness) > folded);
        assert!(crate::review::header::tests::rect(&harness, "step-argument").x1 <= 300.5);
        click(&mut harness, "step-argument");
        assert_eq!(height(&harness), folded);
    }

    /// Multiline step summaries — such as approval steps persisted before
    /// approval commands were flattened — stay on one line inside their
    /// header and step rows and never spill vertically over neighbouring rows.
    #[test]
    fn multiline_steps_stay_inside_their_rows_and_header() {
        use floem::headless::{HeadlessHarness, TestRoot};

        let script = "BASE=$(git merge-base main HEAD)\necho \"=== DIFF STAT VS MERGE-BASE ($BASE) ===\"\ngit diff --stat $BASE\necho \"=== UNTRACKED FILES ===\"\nls -la .github/workflows/";

        let asked = step_line(&format!("Asked: Run outside the sandbox: {script}"));
        assert_eq!(
            asked.doing,
            "Asked: Run outside the sandbox: BASE=$(git merge-base main HEAD)…"
        );
        assert_eq!(asked.arg, "");

        let ran = step_line(&format!("Ran \n  {script}"));
        assert_eq!(ran.doing, "Running");
        assert_eq!(ran.arg, "BASE=$(git merge-base main HEAD)…");

        let trailing = step_line("Asked: Run outside the sandbox: git status\n");
        assert_eq!(trailing.doing, "Asked: Run outside the sandbox: git status");

        let unicode = step_line("Asked: Run outside the sandbox: first\u{2028}second\rthird");
        assert_eq!(unicode.doing, "Asked: Run outside the sandbox: first…");

        let queued = RunRecord {
            status: RunStatus::Queued,
            latest_activity: Some("Waiting for worktree\nextra line".into()),
            ..RunRecord::default()
        };
        assert_eq!(
            doing_now(&queued),
            ("Waiting".into(), "for worktree…".into(), false)
        );

        let steps = vec![
            step(&format!("Asked: Run outside the sandbox: {script}"), false),
            step(
                &format!("Allowed once: Run outside the sandbox: {script}"),
                false,
            ),
            step(&format!("Ran {script}"), true),
            step(&format!("Asked: Run outside the sandbox: {script}"), true),
        ];

        for width in [300.0, 800.0] {
            let root = TestRoot::new();
            let app = AppState::new();
            let run = RwSignal::new(RunRecord {
                status: RunStatus::Running,
                steps: steps.clone(),
                ..RunRecord::default()
            });
            let live = crate::review::threads::LiveRun::Streaming(Memo::new(move |_| {
                std::sync::Arc::new(run.get())
            }));
            let view = Container::new(
                Stack::vertical((
                    run_header(app, Rc::new(Backend::detached()), live, RunLayout::new()),
                    tools_box(rows(ReviewState::new(), &steps, true)),
                ))
                .style(|s| s.flex_col().width_full().gap(4.0)),
            )
            .debug_name("page")
            .style(move |s| s.width(width).height_full());
            let mut harness = HeadlessHarness::new_with_size(root, view, width + 100.0, 400.0);
            for _ in 0..2 {
                harness.rebuild();
                harness.paint();
            }

            fn check_inside(container: floem::ViewId, label: &str) {
                let bounds = container.get_visual_rect_no_clip();
                fn walk(id: floem::ViewId, bounds: floem::kurbo::Rect, label: &str) {
                    let name = id.debug_name();
                    if name.starts_with("Label: ") {
                        assert!(
                            !name.contains("\\n") && !name.contains("\\r"),
                            "{label}: label rendered multiple lines: {name}"
                        );
                    }
                    let rect = id.get_visual_rect_no_clip();
                    assert!(
                        rect.y0 >= bounds.y0 - 0.5 && rect.y1 <= bounds.y1 + 0.5,
                        "{label}: descendant {name} spans y={}..{}, outside container y={}..{}",
                        rect.y0,
                        rect.y1,
                        bounds.y0,
                        bounds.y1
                    );
                    assert!(
                        rect.x1 <= bounds.x1 + 0.5,
                        "{label}: descendant {name} ends at x={}, past container x={}",
                        rect.x1,
                        bounds.x1
                    );
                    for child in id.children() {
                        walk(child, bounds, label);
                    }
                }
                walk(container, bounds, label);
            }

            let header =
                crate::review::header::tests::named(harness.root_id(), "run-header").unwrap();
            check_inside(header, &format!("run-header@{width}"));

            let steps_box =
                crate::review::header::tests::named(harness.root_id(), "run-steps").unwrap();
            check_inside(steps_box, &format!("run-steps@{width}"));

            fn find_all(id: floem::ViewId, name: &str, out: &mut Vec<floem::ViewId>) {
                if id.debug_name().split_whitespace().any(|part| part == name) {
                    out.push(id);
                }
                for child in id.children() {
                    find_all(child, name, out);
                }
            }
            let mut step_rows = Vec::new();
            find_all(steps_box, "run-step", &mut step_rows);
            assert_eq!(step_rows.len(), 4);
            for (i, row) in step_rows.iter().enumerate() {
                check_inside(*row, &format!("run-step[{i}]@{width}"));
                if i > 0 {
                    let prev = step_rows[i - 1].get_visual_rect_no_clip();
                    let cur = row.get_visual_rect_no_clip();
                    assert!(
                        prev.y1 <= cur.y0 + 0.5,
                        "run-step[{i}]@{width} overlaps previous row ({} > {})",
                        prev.y1,
                        cur.y0
                    );
                }
            }
        }
    }

    #[test]
    fn streaming_tool_steps_update_live_box_without_rebuilding_it() {
        use floem::headless::{HeadlessHarness, TestRoot};

        let root = TestRoot::new();
        let state = ReviewState::new();
        let steps = RwSignal::new(vec![step("Read src/lib.rs", true)]);
        let view = Container::new(timeline(state, move || steps.get(), || true))
            .style(|s| s.width(400.0).height_full());
        let mut harness = HeadlessHarness::new_with_size(root, view, 420.0, 300.0);
        harness.rebuild();
        harness.paint();

        let steps_before =
            crate::review::header::tests::named(harness.root_id(), "run-steps").unwrap();

        steps.update(|s| {
            s[0].pending = false;
            s.push(step("Searched for fn main in src", true));
        });
        harness.rebuild();
        harness.paint();

        let steps_after =
            crate::review::header::tests::named(harness.root_id(), "run-steps").unwrap();
        assert_eq!(
            steps_before, steps_after,
            "streaming a new tool step into the live segment should update in place without rebuilding run-steps"
        );

        fn count_steps(id: floem::ViewId) -> usize {
            let hit = usize::from(id.debug_name().split_whitespace().any(|p| p == "run-step"));
            hit + id.children().into_iter().map(count_steps).sum::<usize>()
        }
        assert_eq!(count_steps(steps_after), 2);
    }

    #[test]
    fn a_run_header_without_steps_is_not_a_toggle() {
        use floem::headless::{HeadlessHarness, TestRoot};
        use floem::style::{Cursor, CursorStyle};

        let is_tab_stop = |id: ViewId| {
            id.focus_nav_meta_for_element(id.get_element_id())
                .is_some_and(|meta| meta.is_keyboard_navigable())
        };

        let root = TestRoot::new();
        let app = AppState::new();
        let run = RwSignal::new(RunRecord {
            status: RunStatus::Queued,
            latest_activity: Some("Waiting for a Gemini execution slot".into()),
            ..RunRecord::default()
        });
        let live = crate::review::threads::LiveRun::Streaming(Memo::new(move |_| {
            std::sync::Arc::new(run.get())
        }));
        let layout = RunLayout::new();
        layout.width.set(600.0);
        let view = Container::new(run_header(app, Rc::new(Backend::detached()), live, layout))
            .debug_name("page")
            .style(|s| s.width(500.0).height_full());
        let mut harness = HeadlessHarness::new_with_size(root, view, 600.0, 120.0);
        for _ in 0..2 {
            harness.rebuild();
            harness.paint();
        }

        let toggle = crate::review::header::tests::named(harness.root_id(), "run-toggle").unwrap();
        let chevron =
            crate::review::header::tests::named(harness.root_id(), "run-chevron").unwrap();
        assert_eq!(chevron.get_visual_rect_no_clip().width(), 0.0);
        assert!(!is_tab_stop(toggle));

        let center = toggle.get_visual_rect_no_clip().center();
        harness.pointer_move(center.x, center.y);
        harness.recompute_styles();
        assert_ne!(
            harness.get_computed_style(toggle).get(Cursor),
            Some(CursorStyle::Pointer)
        );
        let arg = crate::review::header::tests::named(
            harness.root_id(),
            "Label: \"for a Gemini execution slot\"",
        )
        .unwrap();
        assert_eq!(harness.get_computed_style(arg).get(Cursor), None);

        harness.click(center.x, center.y);
        harness.rebuild();
        assert!(
            layout.expanded.get_untracked(),
            "clicking a header with no steps does not flip expanded"
        );

        // Once the run gets a slot and records a step, the header becomes a toggle.
        run.update(|r| {
            r.status = RunStatus::Running;
            r.steps = vec![step("Read src/lib.rs", true)];
        });
        for _ in 0..2 {
            harness.rebuild();
            harness.paint();
        }
        assert!(chevron.get_visual_rect_no_clip().width() > 0.0);
        assert!(is_tab_stop(toggle));
        let center = toggle.get_visual_rect_no_clip().center();
        harness.pointer_move(center.x, center.y);
        harness.recompute_styles();
        assert_eq!(
            harness.get_computed_style(toggle).get(Cursor),
            Some(CursorStyle::Pointer)
        );
        harness.click(center.x, center.y);
        harness.rebuild();
        assert!(!layout.expanded.get_untracked());
        harness.click(center.x, center.y);
        harness.rebuild();
        assert!(layout.expanded.get_untracked());
    }

    #[test]
    fn a_finished_run_without_steps_is_not_a_toggle() {
        use floem::headless::{HeadlessHarness, TestRoot};
        use floem::style::{Cursor, CursorStyle};

        let is_tab_stop = |id: ViewId| {
            id.focus_nav_meta_for_element(id.get_element_id())
                .is_some_and(|meta| meta.is_keyboard_navigable())
        };

        let root = TestRoot::new();
        let state = ReviewState::new();
        let empty = RunRecord {
            id: "empty-run".into(),
            status: RunStatus::Completed,
            duration_ms: Some(14_000),
            ..RunRecord::default()
        };
        let with_steps = RunRecord {
            id: "stepped-run".into(),
            status: RunStatus::Completed,
            duration_ms: Some(25_000),
            ..RunRecord::default()
        };
        let view = Stack::vertical((
            Container::new(run_fold(state, &empty, Vec::new())).debug_name("empty-box"),
            Container::new(run_fold(state, &with_steps, vec![step("Read a.rs", false)]))
                .debug_name("stepped-box"),
        ))
        .style(|s| s.flex_col().width(400.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 500.0, 300.0);
        for _ in 0..2 {
            harness.rebuild();
            harness.paint();
        }

        let empty_box =
            crate::review::header::tests::named(harness.root_id(), "empty-box").unwrap();
        let empty_fold = crate::review::header::tests::named(empty_box, "run-fold").unwrap();
        assert_eq!(empty_fold.children().len(), 1, "label only, no chevron");
        assert!(!is_tab_stop(empty_fold));
        let at = empty_fold.get_visual_rect_no_clip().center();
        harness.pointer_move(at.x, at.y);
        harness.recompute_styles();
        assert_ne!(
            harness.get_computed_style(empty_fold).get(Cursor),
            Some(CursorStyle::Pointer)
        );
        harness.click(at.x, at.y);
        harness.rebuild();
        assert!(state.expanded_runs.get_untracked().is_empty());

        let stepped_box =
            crate::review::header::tests::named(harness.root_id(), "stepped-box").unwrap();
        let stepped_fold = crate::review::header::tests::named(stepped_box, "run-fold").unwrap();
        assert!(is_tab_stop(stepped_fold));
        let at = stepped_fold.get_visual_rect_no_clip().center();
        harness.pointer_move(at.x, at.y);
        harness.recompute_styles();
        assert_eq!(
            harness.get_computed_style(stepped_fold).get(Cursor),
            Some(CursorStyle::Pointer)
        );
        harness.click(at.x, at.y);
        harness.rebuild();
        assert!(state.expanded_runs.get_untracked().contains("stepped-run"));
    }
}
