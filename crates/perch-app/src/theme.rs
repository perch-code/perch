//! Every colour, size, and type choice in one place.
//!
//! Each palette has light and dark variants. GitHub states, links, and
//! most syntax colors keep their familiar meaning across themes.

use std::sync::LazyLock;

use floem::peniko::Color;
use floem::reactive::{RwSignal, Scope, SignalGet, SignalUpdate, SignalWith};
use floem::text::{FamilyOwned, FontWeight, FONT_CONTEXT};
use fontique::{FallbackKey, FamilyId, FontInfoOverride, Script};
use perch_core::config::Theme;

mod palette;
pub use palette::*;

/// Light or dark, as macOS has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Appearance {
    Light,
    Dark,
}

thread_local! {
    /// The theme and appearance every colour is picked by, combined into one
    /// signal so palette reads track a single reactive dependency. Its own
    /// scope, so no view's going takes it with it.
    static PALETTE: RwSignal<(Theme, Appearance)> =
        Scope::new().create_rw_signal((Theme::Classic, Appearance::Light));
}

pub(crate) fn current_palette() -> (Theme, Appearance) {
    PALETTE.with(|p| p.get())
}

/// Restyles all views that read a palette color.
pub fn set_theme(to: Theme) {
    PALETTE.with(|p| {
        if p.with_untracked(|now| now.0 != to) {
            p.update(|now| now.0 = to);
        }
    });
}

/// The appearance the colours are in, tracked: a style or an effect that
/// reads a colour runs again when the appearance changes, so a view that
/// names its colours in its style restyles itself.
pub fn appearance() -> Appearance {
    PALETTE.with(|p| p.get().1)
}

thread_local! {
    /// `[ui] appearance`, when it names one: the appearance the colours
    /// keep whatever the system says.
    static PREFERRED: std::cell::Cell<Option<Appearance>> = const { std::cell::Cell::new(None) };
}

/// Keeps the colours in `appearance` from now on, or, with `None`, has
/// them follow the system. From `[ui] appearance`, before any window.
pub fn prefer(appearance: Option<Appearance>) {
    PREFERRED.set(appearance);
    if let Some(appearance) = appearance {
        set_appearance(appearance);
    }
}

thread_local! {
    /// The appearance a window last said the system is in, heard while
    /// `[ui] appearance` named none, for going back to the system's.
    static SYSTEM: std::cell::Cell<Option<Appearance>> = const { std::cell::Cell::new(None) };
}

/// The appearance a window says the system is in. Taken unless `[ui]
/// appearance` names one.
///
/// It is remembered only while nothing is preferred. With a preference
/// set, floem keeps the windows in it and says so with this same event,
/// so what arrives then is the preference over again, not the system.
pub fn system_appearance(to: Appearance) {
    if PREFERRED.get().is_none() {
        SYSTEM.set(Some(to));
        set_appearance(to);
    }
}

/// `[ui] appearance` as config.toml now has it, from Settings or an edit
/// while Perch runs: the colours and floem's windows go over to it. A
/// no-op when it is what they already follow.
///
/// Going back to the system's takes the system's appearance as macOS
/// says it now, else as a window last said it. floem has no way to let
/// go of an appearance it was told to keep, so the windows are kept in
/// the system's present one, and a switch of the system's later isn't
/// followed until Perch starts again.
pub fn choose(choice: perch_core::config::Appearance) {
    let chosen = Appearance::chosen(choice);
    if chosen == PREFERRED.get() {
        return;
    }
    prefer(chosen);
    let shown = match chosen {
        Some(appearance) => appearance,
        None => {
            let system = system_now().or(SYSTEM.get()).unwrap_or_else(appearance);
            SYSTEM.set(Some(system));
            set_appearance(system);
            system
        }
    };
    floem::action::set_global_theme(shown.into());
}

/// Light or dark as macOS has it set now, whatever any window was told.
#[cfg(target_os = "macos")]
fn system_now() -> Option<Appearance> {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;

    let key = NSString::from_str("AppleInterfaceStyle");
    // SAFETY: `standardUserDefaults` and `stringForKey:` are NSUserDefaults
    // methods, the first returning the shared instance and the second an
    // NSString or nil.
    let style: Option<Retained<NSString>> = unsafe {
        let defaults: Option<Retained<AnyObject>> =
            msg_send![class!(NSUserDefaults), standardUserDefaults];
        let defaults = defaults?;
        msg_send![&*defaults, stringForKey: &*key]
    };
    // The key is there only in dark mode.
    Some(match style {
        Some(style) if style.to_string().eq_ignore_ascii_case("dark") => Appearance::Dark,
        _ => Appearance::Light,
    })
}

#[cfg(not(target_os = "macos"))]
fn system_now() -> Option<Appearance> {
    None
}

/// Switches every colour, from the window's theme. A no-op when nothing
/// changes, since every style that read a colour would run again.
pub fn set_appearance(to: Appearance) {
    PALETTE.with(|p| {
        if p.with_untracked(|now| now.1 != to) {
            p.update(|now| now.1 = to);
        }
    });
}

impl Appearance {
    /// The one `[ui] appearance` names, or `None` for the system's.
    pub fn chosen(choice: perch_core::config::Appearance) -> Option<Self> {
        match choice {
            perch_core::config::Appearance::System => None,
            perch_core::config::Appearance::Light => Some(Appearance::Light),
            perch_core::config::Appearance::Dark => Some(Appearance::Dark),
        }
    }
}

impl From<Appearance> for floem::window::Theme {
    fn from(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Light => floem::window::Theme::Light,
            Appearance::Dark => floem::window::Theme::Dark,
        }
    }
}

impl From<floem::window::Theme> for Appearance {
    fn from(theme: floem::window::Theme) -> Self {
        match theme {
            floem::window::Theme::Light => Appearance::Light,
            floem::window::Theme::Dark => Appearance::Dark,
        }
    }
}

/// A colour read where it is used rather than where it is named: a
/// colour function, `theme::fg_muted`, or a closure that picks one. A
/// view handed a `Color` keeps it through a change of appearance; one
/// handed an `Ink` reads it again in its style.
pub trait Ink: Fn() -> Color + Copy + 'static {}
impl<T: Fn() -> Color + Copy + 'static> Ink for T {}

fn pick(light: Color, dark: Color) -> Color {
    #[cfg(test)]
    dark_check::served(light, dark);
    match appearance() {
        Appearance::Light => light,
        Appearance::Dark => dark,
    }
}

/// A text editor's laid-out lines carry their colors. Key the cache on
/// the theme and appearance so a palette change redraws those lines.
pub fn styling_id(id: u64) -> u64 {
    let (theme, appearance) = current_palette();
    let palette = match theme {
        Theme::Classic => 0,
        Theme::WarmLinen => 1,
        Theme::BlueMist => 2,
    };
    id.wrapping_mul(8) + palette * 2 + u64::from(appearance == Appearance::Dark)
}

/// Like `styling_id`, with the code font size mixed in so a live size
/// change invalidates a code editor's laid-out lines too.
pub fn code_styling_id(id: u64) -> u64 {
    let size = code_font_size().round() as u64;
    styling_id(id).wrapping_mul(64) + size
}

const fn rgb(hex: u32) -> Color {
    Color::from_rgb8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

const fn rgba(hex: u32, alpha: u8) -> Color {
    Color::from_rgba8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8, alpha)
}

pub use perch_engine::backend::APP_AVATAR_CORNER;

/// The dot on an unread notification: the blue GitHub's own inbox marks
/// one with, so it reads as the same mark here.
pub fn unread() -> Color {
    pick(rgb(0x0969da), rgb(0x4493f8))
}
/// What is on GitHub, or will be: a draft's mark and the gutter's mark
/// on a line that holds one. GitHub's own blue, the same as `unread()`.
pub fn github() -> Color {
    pick(rgb(0x0969da), rgb(0x4493f8))
}
/// A link in rendered markdown: GitHub's own link blue, so a link reads
/// as one against the prose rather than as a darker word.
pub fn link() -> Color {
    pick(rgb(0x0969da), rgb(0x4493f8))
}
/// The wash under a Draft pill: the blue GitHub washes its own marks
/// with, the same as `reacted_bg()`.
pub fn github_bg() -> Color {
    pick(rgb(0xddf4ff), rgb(0x1c2635))
}
pub fn accent_ring() -> Color {
    pick(rgba(0x32322f, 0x4d), rgba(0xdcdcd9, 0x4d))
}

/// Subject states.
pub fn open() -> Color {
    pick(rgb(0x1a7f37), rgb(0x3fb950))
}
pub fn merged() -> Color {
    pick(rgb(0x8250df), rgb(0xab7df8))
}
pub fn closed() -> Color {
    pick(rgb(0xd1242f), rgb(0xf85149))
}
/// The red delete button under the pointer, with the canvas as its text.
pub fn delete_hover() -> Color {
    pick(rgb(0xb41d28), rgb(0xff736d))
}
pub fn draft() -> Color {
    pick(rgb(0x59636e), rgb(0x9198a1))
}
/// An agent at work: a blue that reads as live against the grey it sits
/// on, as the accent's near-black did not.
pub fn running() -> Color {
    pick(rgb(0x0969da), rgb(0x4493f8))
}
/// A provider's mark and the tint of its remaining quota.
pub fn usage_color(backend: perch_agent::Backend) -> Color {
    match backend {
        perch_agent::Backend::ClaudeCode => pick(rgb(0xd96c48), rgb(0xff966f)),
        perch_agent::Backend::Gemini => pick(rgb(0x7960cc), rgb(0xb299ff)),
        perch_agent::Backend::Codex | perch_agent::Backend::OpenCode => fg(),
    }
}
/// A check still running: GitHub's pending yellow.
pub fn draft_yellow() -> Color {
    pick(rgb(0xbf8700), rgb(0xd29922))
}
/// The bar's Merge while GitHub would take the pull request: the green
/// GitHub's own merge button is, deeper under the pointer.
pub fn merge_bg() -> Color {
    pick(rgb(0x1f883d), rgb(0x238636))
}
pub fn merge_hover() -> Color {
    pick(rgb(0x1a7f37), rgb(0x2ea043))
}
/// The words on the green, and the rule between its two parts.
pub fn on_merge() -> Color {
    pick(rgb(0xffffff), rgb(0xf0f6fc))
}
pub fn merge_rule() -> Color {
    pick(rgba(0xffffff, 0x4d), rgba(0xf0f6fc, 0x4d))
}

/// Badges.
/// A caution pill: the amber GitHub uses for an attention banner.
pub fn notice_bg() -> Color {
    pick(rgb(0xfff8c5), rgb(0x302816))
}
pub fn notice_border() -> Color {
    pick(rgb(0xd4a72c), rgb(0x9e6a03))
}
pub fn notice_fg() -> Color {
    pick(rgb(0x7d4e00), rgb(0xd29922))
}

/// GitHub's alert callouts in a blockquote: `> [!NOTE]` and its kin, each
/// with the colour the site gives its border and title.
pub fn alert_note() -> Color {
    pick(rgb(0x0969da), rgb(0x4493f8))
}
pub fn alert_tip() -> Color {
    pick(rgb(0x1a7f37), rgb(0x3fb950))
}
pub fn alert_important() -> Color {
    pick(rgb(0x8250df), rgb(0xab7df8))
}
pub fn alert_warning() -> Color {
    pick(rgb(0x9a6700), rgb(0xd29922))
}
pub fn alert_caution() -> Color {
    pick(rgb(0xcf222e), rgb(0xf85149))
}

/// A reaction pill the reader is among: the blue wash and rule GitHub
/// draws its own with, so it reads as the same mark here.
pub fn reacted_bg() -> Color {
    pick(rgb(0xddf4ff), rgb(0x1c2635))
}
pub fn reacted_border() -> Color {
    pick(rgb(0x54aeff), rgb(0x1f6feb))
}
/// The pill saying GitHub has something newer: GitHub's blue wash and
/// rule, so it stands out from the grey list it floats over. Refresh sits
/// on white inside it and deepens to the blue GitHub hovers with.
pub fn news_bg() -> Color {
    pick(rgb(0xddf4ff), rgb(0x1c2635))
}
pub fn news_border() -> Color {
    pick(rgb(0x54aeff), rgb(0x1f6feb))
}
pub fn news_fg() -> Color {
    pick(rgb(0x0969da), rgb(0x4493f8))
}
pub fn news_button_hover() -> Color {
    pick(rgb(0xb6e3ff), rgb(0x203551))
}
/// Over the window, under something opened over it.
pub fn scrim() -> Color {
    pick(rgba(0x000000, 0x40), rgba(0x000000, 0x80))
}
pub fn shadow() -> Color {
    pick(rgba(0x20201e, 0x12), rgba(0x000000, 0x40))
}

pub fn menu_ring() -> Color {
    pick(rgba(0x000000, 0x17), rgba(0xffffff, 0x1a))
}
pub fn menu_shadow() -> Color {
    pick(rgba(0x000000, 0x1f), rgba(0x000000, 0x66))
}
/// A panel's deeper shadow, Codex's `shadow-2xl`.
pub fn panel_shadow() -> Color {
    pick(rgba(0x000000, 0x30), rgba(0x000000, 0x80))
}

const AVATAR_TINT_PAIRS: [(u32, u32); 6] = [
    (0xddf4ff, 0x1c2b3a),
    (0xddffe6, 0x1b3324),
    (0xfae7ff, 0x2e2238),
    (0xffefdb, 0x3a2a1a),
    (0xffe3e3, 0x3a2020),
    (0xe7ebff, 0x23263d),
];

/// Type scale, in whole pixels, as Codex's desktop window sets it: a 14px
/// base for a row's title, the prose and a summary's rows; a step down
/// for a toolbar's labels and the bar's title; two for a row's byline and
/// age, a section's heading and a chip; and up to 16 for a section's
/// title. Codex has nothing smaller than 12, so a
/// section heading and a badge are the same size and differ in weight
/// and colour. The renderer rounds the size in its glyph cache key, so
/// fractional sizes that round together share bitmaps on a non-retina
/// display.
pub const TEXT_TITLE: f32 = 14.0;
pub const TEXT_SECTION_TITLE: f32 = 16.0;
/// The item's title at the head of its description, the page's heading:
/// a step over anything else on the page, so the description's own
/// headings stay under it.
pub const TEXT_ITEM_TITLE: f32 = 24.0;
pub const TEXT_BODY: f32 = 14.0;
pub const TEXT_META: f32 = 13.0;
pub const TEXT_BADGE: f32 = 12.0;
pub const TEXT_SECTION: f32 = 12.0;

/// The weights, as Codex sets them. Its body is 430, a shade heavier
/// than Regular, which the system font can draw because it is variable:
/// asking for 430 sets its weight axis rather than rounding to a face.
/// Emphasis is Medium, for a title, a section's heading, a selected tab
/// and a button that matters; Codex keeps Semibold for prose, where a
/// heading, a bold run and a table's header row carry it, and for the
/// initial on a placeholder avatar. Nothing is Bold. Regular is the one
/// step below the body, and only a read row's title takes it, so it sits
/// as far from an unread title's Medium as the axis is worth using.
///
/// Functions rather than constants because a weight off the named
/// steps cannot be built in a `const`.
pub fn weight_read() -> FontWeight {
    FontWeight::NORMAL
}
pub fn weight_body() -> FontWeight {
    FontWeight::new(430.0)
}
pub fn weight_emphasis() -> FontWeight {
    FontWeight::MEDIUM
}
pub fn weight_strong() -> FontWeight {
    FontWeight::SEMI_BOLD
}

static FONT_FAMILIES: LazyLock<Vec<FamilyOwned>> =
    LazyLock::new(|| FamilyOwned::parse_list(FONT_STACK).collect());
static CODE_FONT_FAMILIES_PARSED: LazyLock<Vec<FamilyOwned>> =
    LazyLock::new(|| FamilyOwned::parse_list(CODE_FONT_STACK).collect());

/// Pre-parsed `FONT_STACK` families so callers avoid re-parsing on every layout.
pub fn font_families() -> &'static [FamilyOwned] {
    &FONT_FAMILIES
}

/// Pre-parsed `CODE_FONT_STACK` families so callers avoid re-parsing on every layout.
pub fn code_font_families() -> &'static [FamilyOwned] {
    &CODE_FONT_FAMILIES_PARSED
}

/// How wide `text` is in the body font at `size`.
pub fn text_width(text: &str, size: f32) -> f64 {
    use floem::text::{Attrs, AttrsList, TextLayout};

    let attrs = AttrsList::new(Attrs::new().font_size(size).family(font_families()));
    TextLayout::new_with_text(text, attrs, None).size().width
}

/// Line heights, as a multiple of the size. Prose runs at 1.625, Codex's
/// relaxed leading, which is what its description and comments read at.
pub const PROSE_LINE_HEIGHT: f32 = 1.625;

/// The rule between two panes or between a toolbar and its contents.
pub const DIVIDER_WIDTH: f64 = 0.75;

/// Layout constants.
/// The navigation panel, matching the roomy Codex dock at its default size.
pub const SIDEBAR_WIDTH: f64 = 442.0;
pub const SIDEBAR_MIN_WIDTH: f64 = 320.0;
pub const SIDEBAR_MAX_WIDTH: f64 = 520.0;
/// The lane the traffic lights sit in, at the left of whichever bar is at
/// the top left: the drawer's strip, or the main pane's bar while the
/// drawer is shut. Off macOS the window keeps the system's title bar, with
/// its own buttons, and the lane is only a bar's usual padding.
pub const ACTIVITY_RAIL_WIDTH: f64 = if cfg!(target_os = "macos") {
    72.0
} else {
    REVIEW_HEADER_PADDING
};
/// An item row in the sidebar: two lines of text and the glyph beside them.
pub const ROW_HEIGHT: f64 = 68.0;
/// The drawer on the right, which holds the open item's files as a tree,
/// on Code. Docked beside the main pane while the window has the room, and
/// over it while it does not.
pub const DRAWER_WIDTH: f64 = 408.0;
pub const DRAWER_MIN_WIDTH: f64 = 336.0;
pub const DRAWER_MAX_WIDTH: f64 = 620.0;
/// The least the main pane is left with before the drawer stops taking
/// room from it and lies over it instead: enough for the item bar's
/// controls and the tab strip's, with the title given way.
pub const MAIN_MIN_WIDTH: f64 = 620.0;
/// The Agents dropdown leaves room for the agent's mark and a line of
/// findings. Its heading stays in place when the list scrolls.
pub const AGENTS_DROPDOWN_WIDTH: f64 = 460.0;
pub const AGENTS_DROPDOWN_MAX_HEIGHT: f64 = 560.0;
/// The popovers over the drawer's footer, bug reports and plan usage, one
/// width for both: the bug report's preview wants the room.
pub const FOOTER_POPOVER_WIDTH: f64 = 440.0;
/// Additional limits scroll within the panel above the drawer footer.
pub const USAGE_POPOVER_MAX_HEIGHT: f64 = 520.0;
/// Past this the dropdown scrolls: the preview, with similar issues, is
/// taller.
pub const FEEDBACK_DROPDOWN_MAX_HEIGHT: f64 = 640.0;
/// The strip at the top of the drawer, where the traffic lights sit.
///
/// The lights and the scope controls share this strip, and the bar over
/// the item is the same height so the two read as one title bar.
pub const TITLEBAR_HEIGHT: f64 = 56.0;
/// The sidebar footer and collapsed agent monitor share a top divider.
pub const BOTTOM_BAR_BORDER: f64 = 1.0;
pub const BOTTOM_BAR_HEIGHT: f64 = 36.0 + BOTTOM_BAR_BORDER;
/// The bar at the top of the drawer on the right, under the item's tabs.
pub const DRAWER_HEADER_HEIGHT: f64 = 40.0;
pub const RADIUS: f64 = 6.0;
pub const RADIUS_LG: f64 = 10.0;
/// The room inside a text box, between its border and its lines.
pub const EDITOR_BOX_PADDING: f64 = 10.0;
/// The space between the drawer's edges and its search row and rows.
pub const NAV_GUTTER: f64 = 12.0;
pub const NAV_ROW_RADIUS: f64 = 14.0;
pub const NAV_CONTROL_HEIGHT: f64 = 36.0;
pub const NAV_CONTROL_RADIUS: f64 = NAV_CONTROL_HEIGHT / 2.0;
/// The references panel under the editor, and how far it can be dragged.
pub const REFERENCES_HEIGHT: f64 = 220.0;
pub const REFERENCES_MIN_HEIGHT: f64 = 100.0;
pub const REFERENCES_MAX_HEIGHT: f64 = 600.0;
/// The expanded agent drawer beneath the document, and the room it leaves
/// for the document above it.
pub const AGENT_MONITOR_MIN_HEIGHT: f64 = 128.0;
pub const AGENT_MONITOR_DEFAULT_MAX_HEIGHT: f64 = 320.0;
pub const AGENT_MONITOR_MIN_DOCUMENT_HEIGHT: f64 = 120.0;

/// The system UI font, by the one generic that reaches it.
///
/// It has to be a single entry: floem hands a lone family straight to
/// parley, which understands `system-ui`, but a comma-separated list takes a
/// different path where the generic is never resolved. "SF Pro Text" and
/// "SF Pro Display", which this used to name, are not installed families at
/// all and resolved to nothing.
pub const FONT_STACK: &str = "system-ui";

/// A stable tint for a login, so the same person keeps the same placeholder.
pub fn tint_for(seed: &str) -> Color {
    let sum: u32 = seed.bytes().map(u32::from).sum();
    let (light, dark) = AVATAR_TINT_PAIRS[(sum as usize) % AVATAR_TINT_PAIRS.len()];
    pick(rgb(light), rgb(dark))
}

// ---------------------------------------------------------------------------
// Review view
// ---------------------------------------------------------------------------

pub fn diff_modified_bg() -> Color {
    diff_added_bg()
}

pub fn diff_modified_bar() -> Color {
    pick(rgb(0xbf8700), rgb(0xd29922))
}

/// Status letters in the changed-files rail.
pub fn status_added() -> Color {
    pick(rgb(0x1a7f37), rgb(0x3fb950))
}
pub fn status_modified() -> Color {
    pick(rgb(0x9a6700), rgb(0xd29922))
}
pub fn status_deleted() -> Color {
    pick(rgb(0xcf222e), rgb(0xf85149))
}
pub fn status_renamed() -> Color {
    pick(rgb(0x8250df), rgb(0xab7df8))
}

/// Colour for a capture index from `perch_syntax::CAPTURES`, computed from a
/// pre-fetched `(Theme, Appearance)` palette without touching reactive signals
/// per token.
pub fn syntax_color_for(palette: (Theme, Appearance), capture: usize) -> Color {
    let (theme, appearance) = palette;
    let pick_fixed = |light: Color, dark: Color| -> Color {
        #[cfg(test)]
        dark_check::served(light, dark);
        match appearance {
            Appearance::Light => light,
            Appearance::Dark => dark,
        }
    };
    let palette_colors = colors(theme, appearance);
    #[cfg(test)]
    let _record = |role: fn(&Palette) -> Color| {
        dark_check::served(
            role(colors(theme, Appearance::Light)),
            role(colors(theme, Appearance::Dark)),
        );
        role(palette_colors)
    };
    let default_fg = {
        #[cfg(test)]
        {
            _record(|p| p.syntax_default)
        }
        #[cfg(not(test))]
        {
            palette_colors.syntax_default
        }
    };
    let accent_fg = {
        #[cfg(test)]
        {
            _record(|p| p.accent)
        }
        #[cfg(not(test))]
        {
            palette_colors.accent
        }
    };
    match capture {
        // attribute, function, function.builtin, function.macro, function.method
        0 | 6 | 7 | 8 | 9 => pick_fixed(rgb(0x8250df), rgb(0xd2a8ff)),
        // comment
        1 => pick_fixed(rgb(0x6e7781), rgb(0x8b949e)),
        // constant, constant.builtin, number
        2 | 3 | 12 => pick_fixed(rgb(0x0550ae), rgb(0x79c0ff)),
        // constructor, label, type, type.builtin
        4 | 11 | 21 | 22 => pick_fixed(rgb(0x953800), rgb(0xffa657)),
        // escape, string, string.special, text.literal
        5 | 18 | 19 | 28 => pick_fixed(rgb(0x0a3069), rgb(0xa5d6ff)),
        // keyword, operator, variable.builtin
        10 | 13 | 24 => pick_fixed(rgb(0xcf222e), rgb(0xff7b72)),
        // punctuation, punctuation.bracket, punctuation.delimiter, punctuation.special
        15 | 16 | 17 | 26 => pick_fixed(rgb(0x57606a), rgb(0xb1bac4)),
        // tag
        20 => pick_fixed(rgb(0x116329), rgb(0x7ee787)),
        // text.reference, text.uri
        29 | 32 => accent_fg,
        // property, variable, variable.parameter, text.emphasis, text.strong, text.title, fallback
        _ => default_fg,
    }
}

/// `[display]` from config.toml, set once at startup before any window.
static DISPLAY: std::sync::OnceLock<perch_core::config::DisplayConfig> = std::sync::OnceLock::new();

thread_local! {
    /// `[display] code_font_size`, tracked: styles, rich text and the code
    /// editor follow a change while Perch runs. Its own scope, so no view's
    /// going takes it with it.
    static CODE_FONT_SIZE: RwSignal<f32> = Scope::new()
        .create_rw_signal(perch_core::config::DisplayConfig::default().code_font_size);
}

pub fn set_display(display: perch_core::config::DisplayConfig) {
    set_code_font_size(display.code_font_size);
    let _ = DISPLAY.set(display);
}

fn display() -> perch_core::config::DisplayConfig {
    DISPLAY.get().cloned().unwrap_or_default()
}

/// `[display]` as Perch started with it. Zoom doesn't change while Perch
/// runs, so a file that says otherwise waits for a restart.
pub fn started_display() -> perch_core::config::DisplayConfig {
    display()
}

/// Switches the code font size while Perch runs, held to the whole range
/// `config.toml` allows. A no-op when nothing changes, since the code
/// editor and styles that read it would rebuild.
pub fn set_code_font_size(size: f32) {
    let size = if size.is_finite() {
        size.round().clamp(
            *perch_core::config::CODE_FONT_SIZE_RANGE.start(),
            *perch_core::config::CODE_FONT_SIZE_RANGE.end(),
        )
    } else {
        perch_core::config::DisplayConfig::default().code_font_size
    };
    CODE_FONT_SIZE.with(|current| {
        if current.with_untracked(|now| (*now - size).abs() > f32::EPSILON) {
            current.set(size);
        }
    });
}

/// `[ui] code_font` as Perch started with it, set once at startup.
static CODE_FONT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// The code font Perch started with, which a new `[ui] code_font` waits
/// for a restart to replace.
pub fn started_code_font() -> Option<String> {
    CODE_FONT.get().cloned().flatten()
}

/// What every window is scaled by.
pub fn zoom() -> f64 {
    display().zoom
}

/// Both the native title bar and floem's button constraints use window
/// points. The strip scales with the UI while the buttons stay 14pt tall.
pub struct WindowedTitlebar {
    pub height: f64,
    leading: f64,
}

impl WindowedTitlebar {
    pub fn new(zoom: f64) -> Self {
        Self {
            height: TITLEBAR_HEIGHT * zoom,
            leading: 16.0 * zoom.max(1.0),
        }
    }

    /// Top-left corner of the close button, relative to the strip.
    pub fn traffic_lights_offset(&self) -> (f64, f64) {
        (self.leading, (self.height - 14.0) / 2.0)
    }
}

/// The height macOS gives its standard title bar (`NSTitlebarView`) without a
/// toolbar: in full screen AppKit slides this opaque bar under the menu bar
/// with the traffic lights inside it.
#[cfg(any(target_os = "macos", test))]
pub const NATIVE_TITLEBAR_HEIGHT: f64 = 28.0;

/// Where the red traffic light's top-left corner sits inside macOS's
/// full-screen title bar of height `bar_height`, in unscaled points.
///
/// The full-screen bar is native, does not zoom, and is much shorter than
/// `TITLEBAR_HEIGHT` (28pt by default); keeping the windowed offset pushed
/// the 14pt buttons across its bottom border and shadow. Centring vertically
/// and matching that inset on the leading edge puts the 12pt circles 8pt
/// from the top, bottom and left edges of a 28pt bar.
#[cfg(any(target_os = "macos", test))]
pub fn full_screen_traffic_lights_offset(bar_height: f64) -> (f64, f64) {
    let height = if bar_height.is_finite() && bar_height >= 14.0 {
        bar_height
    } else {
        NATIVE_TITLEBAR_HEIGHT
    };
    let inset = ((height - 14.0) / 2.0).round();
    (inset, inset)
}

/// The lane the lights sit in. Under a zoom below 1 the lights stay their
/// size and 16pt in while the lane shrinks, so it widens back to the
/// points they need.
pub fn lights_lane_width() -> f64 {
    let zoom = zoom();
    ACTIVITY_RAIL_WIDTH * zoom.max(1.0) / zoom
}

/// The lane at the left of the top bar: `lights_lane_width()` while the
/// traffic lights live inside the window, and only the bar's usual padding
/// while full screen keeps the lights in macOS's sliding title bar.
pub fn lights_lane_width_for(full_screen: bool) -> f64 {
    if full_screen {
        REVIEW_HEADER_PADDING
    } else {
        lights_lane_width()
    }
}

/// Code metrics, as Codex sets its diffs: 12px at 1.8, which is 21.6 and
/// rounds up to a whole pixel here because the editor needs a fixed line
/// height to place the gutter. `[display] code_font_size` sets the size,
/// always whole, and the line follows at 1.8.
pub fn code_font_size() -> f32 {
    CODE_FONT_SIZE.with(|size| size.get())
}
pub fn code_line_height() -> f32 {
    (code_font_size() * 9.0 / 5.0).ceil()
}
/// A fenced block in prose, or code inline in the UI's own text: Codex
/// gives its code content the greater of 1.5em and 20px, which at this
/// size is 20px. The UI's text, so `code_font_size` leaves it be.
pub const PROSE_CODE_FONT_SIZE: f32 = 12.0;
pub const PROSE_CODE_LINE_HEIGHT: f32 = 20.0 / 12.0;
/// SF Mono, by the name the system's copy is installed under.
///
/// Codex asks for `ui-monospace`, which is SF Mono on a Mac. There is no
/// "SF Mono" family here unless the developer download is installed, but
/// the copy the system ships is reachable as ".SF NS Mono", and it is a
/// variable font, so it draws the body weight the sans does. The
/// `monospace` generic resolves to Courier, and Menlo, which this used
/// to name, is a different design.
#[cfg(target_os = "macos")]
pub const CODE_FONT_STACK: &str = ".SF NS Mono";

/// Off macOS, the name `install_code_font` registers the chosen family's
/// files under, so code names one family wherever it is drawn whichever
/// family that is.
#[cfg(not(target_os = "macos"))]
pub const CODE_FONT_STACK: &str = "Perch Code";

/// The families code is set in off macOS, the first installed one taken
/// unless `[ui] code_font` names another. JetBrains Mono is the nearest to
/// SF Mono's proportions; DejaVu Sans Mono has the widest coverage of the
/// ones a Linux desktop is likely to have.
#[cfg(not(target_os = "macos"))]
const CODE_FONT_FAMILIES: [&str; 6] = [
    "JetBrains Mono",
    "DejaVu Sans Mono",
    "Noto Sans Mono",
    "Liberation Mono",
    "Adwaita Mono",
    "Droid Sans Mono",
];

/// Puts SF Mono's two files under the name `CODE_FONT_STACK` asks for,
/// each flagged with its slope. Called once, before any text is laid out.
///
/// Apple ships the italic without the italic bit in its OS/2 or head
/// table: only its `post` angle and its "Light Italic" name say what it
/// is. fontique reads the bits alone, so it files both as upright, and
/// asked for an upright at the body weight it takes the last one it
/// scanned, which is the italic. Every line of code in Perch then slants,
/// and the branch pill's arrow goes missing, since the italic has no
/// arrow glyph. A family registered by hand is found before a scanned one
/// of the same name, so this is the family the code font resolves to. A
/// file that is not there is skipped, and with neither the name falls
/// through to the scanned family as before.
///
/// `_wanted` is `[ui] code_font`, which only the other platforms read.
#[cfg(target_os = "macos")]
pub fn install_code_font(_wanted: Option<&str>) {
    use std::path::Path;
    use std::sync::Arc;

    use floem::peniko::Blob;
    use floem::text::FontStyle;

    let _ = CODE_FONT.set(_wanted.map(str::to_string));

    let faces = [
        ("SFNSMono.ttf", FontStyle::Normal),
        ("SFNSMonoItalic.ttf", FontStyle::Italic),
    ];
    let mut fonts = FONT_CONTEXT.lock();
    for (file, style) in faces {
        let path = Path::new("/System/Library/Fonts").join(file);
        let data = match std::fs::read(&path) {
            Ok(data) => data,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "code font file not read");
                continue;
            }
        };
        fonts.collection.register_fonts(
            Blob::new(Arc::new(data)),
            Some(FontInfoOverride {
                family_name: Some(CODE_FONT_STACK),
                style: Some(style),
                ..Default::default()
            }),
        );
    }
}

/// Puts an installed monospace family's files under `CODE_FONT_STACK`:
/// `wanted` if it is installed, else the first of `CODE_FONT_FAMILIES`
/// that is, else whatever the system's `monospace` is. Called once,
/// before any text is laid out.
#[cfg(not(target_os = "macos"))]
pub fn install_code_font(wanted: Option<&str>) {
    use fontique::GenericFamily;

    let _ = CODE_FONT.set(wanted.map(str::to_string));

    let mut guard = FONT_CONTEXT.lock();
    let fonts = &mut *guard;
    let collection = &mut fonts.collection;
    if let Some(name) = wanted.filter(|name| collection.family_id(name).is_none()) {
        tracing::warn!(family = name, "code font not installed");
    }
    let named = wanted
        .into_iter()
        .chain(CODE_FONT_FAMILIES)
        .find_map(|name| collection.family_by_name(name));
    let family = named.or_else(|| {
        let id = collection
            .generic_families(GenericFamily::Monospace)
            .next()?;
        collection.family(id)
    });
    let Some(family) = family else {
        tracing::warn!("no monospace font installed");
        return;
    };
    tracing::info!(family = family.name(), "code font");
    // A collection file holds several faces and registers them all at
    // once, so each file goes in once however many of its faces the
    // family lists.
    let mut registered = Vec::new();
    for font in family.fonts() {
        let source = font.source().id();
        if registered.contains(&source) {
            continue;
        }
        registered.push(source);
        let Some(data) = font.load(Some(&mut fonts.source_cache)) else {
            continue;
        };
        fonts.collection.register_fonts(
            data,
            Some(FontInfoOverride {
                family_name: Some(CODE_FONT_STACK),
                ..Default::default()
            }),
        );
    }
}

/// Where a symbol neither SF Pro nor SF Mono has is drawn from, in the
/// order macOS's own cascade list names them: Apple Symbols for set and
/// logic signs (∪, ∀, ⊢), Menlo for letterlike ones (ℕ), and STIX for
/// the rest of mathematics.
#[cfg(target_os = "macos")]
const SYMBOL_FONTS: &[&str] = &["Apple Symbols", "Menlo", "STIX Two Math"];

/// Off macOS, the common Linux families that cover the same ground: Noto's
/// symbol and math faces, then DejaVu Sans for letterlike signs.
#[cfg(not(target_os = "macos"))]
const SYMBOL_FONTS: &[&str] = &[
    "Noto Sans Symbols",
    "Noto Sans Symbols 2",
    "Noto Sans Math",
    "DejaVu Sans",
    "STIX Two Math",
];

/// The scripts whose text gets `SYMBOL_FONTS`: Latin, which a line of
/// symbols alone falls back as too, and the two whose letters stand in
/// formulas beside Latin ones. Each costs a CoreText lookup at startup,
/// about 3ms, so not all 161 fontique knows.
const SYMBOL_SCRIPTS: [[u8; 4]; 3] = [*b"Latn", *b"Grek", *b"Cyrl"];

/// Adds `SYMBOL_FONTS` to the end of `SYMBOL_SCRIPTS`' fallback families.
/// Called once, before any text is laid out.
///
/// parley falls back by script, not by character: a character the text's
/// fonts lack goes to the one family the system picks for the script's
/// sample letters, which for Latin is Helvetica. A symbol has no script of
/// its own and takes its neighbours', so ∪ in English went to Helvetica,
/// which lacks it too, and drew as SF's .notdef, a stack of bars. The
/// system's own family stays first, so nothing it drew changes.
pub fn install_symbol_fallbacks() {
    let mut fonts = FONT_CONTEXT.lock();
    let collection = &mut fonts.collection;
    let symbols: Vec<FamilyId> = SYMBOL_FONTS
        .iter()
        .filter_map(|name| collection.family_id(name))
        .collect();
    for script in SYMBOL_SCRIPTS {
        let key = FallbackKey::new(Script(script), None);
        let mut families: Vec<FamilyId> = collection.fallback_families(key).collect();
        for &family in &symbols {
            if !families.contains(&family) {
                families.push(family);
            }
        }
        collection.set_fallbacks(key, families.into_iter());
    }
}
/// The line-number gutter, left to right: the room before the slot a
/// thread's mark or the `+` sits in, the slot, the room between the slot
/// and the widest number, the room after the numbers, and the change bar.
/// The numbers take what the file's widest needs, and never less than
/// three digits, so most files' gutters are one width; see
/// `review::gutter::width`. A divider's expanders sit in the gutter too,
/// a row each, so it needs no room for a row of controls.
pub const GUTTER_SLOT_INSET: f64 = 2.0;
pub const GUTTER_SLOT: f64 = 16.0;
pub const GUTTER_NUMBER_GAP: f64 = 4.0;
pub const GUTTER_NUMBER_PADDING: f64 = 6.0;
pub const GUTTER_BAR: f64 = 3.0;
pub const GUTTER_MIN_DIGITS: usize = 3;
/// Gap between the gutter's change bar and the first character of code.
pub const CODE_GUTTER_GAP: f64 = 12.0;
pub const REVIEW_HEADER_HEIGHT: f64 = TITLEBAR_HEIGHT;
/// The room at either end of the bar over the item.
pub const REVIEW_HEADER_PADDING: f64 = 14.0;
pub const TAB_HEIGHT: f64 = 42.0;
/// Widest a tab grows before its name is ellipsized.
pub const TAB_MAX_WIDTH: f64 = 210.0;

/// A dot beside a tab name, coloured by language.
pub fn language_color(language: Option<perch_syntax::Language>) -> Color {
    use perch_syntax::Language;
    match language {
        Some(Language::Rust) => Color::from_rgb8(0xce, 0x69, 0x3a),
        Some(Language::Toml) => Color::from_rgb8(0x9c, 0x7a, 0x4f),
        Some(Language::Json) => Color::from_rgb8(0xc6, 0xa1, 0x00),
        Some(Language::Markdown) => Color::from_rgb8(0x51, 0x7f, 0xbf),
        Some(Language::Yaml) => Color::from_rgb8(0x8a, 0x6d, 0xbd),
        Some(Language::Go) => Color::from_rgb8(0x00, 0x9c, 0xc4),
        Some(Language::JavaScript) => Color::from_rgb8(0xd4, 0xb8, 0x30),
        Some(Language::TypeScript | Language::Tsx) => Color::from_rgb8(0x31, 0x78, 0xc6),
        Some(Language::Java) => Color::from_rgb8(0xb0, 0x72, 0x19),
        Some(Language::Python) => Color::from_rgb8(0x35, 0x72, 0xa5),
        Some(Language::Clojure) => Color::from_rgb8(0xdb, 0x58, 0x55),
        None => Color::from_rgb8(0xa8, 0xb0, 0xb8),
    }
}

// ---------------------------------------------------------------------------
// The item view: the summary's rows and pills, and Conversation's cards
// ---------------------------------------------------------------------------

/// Compact pill controls in the item's details and description footer.
pub const PROPERTY_HEIGHT: f64 = 26.0;
pub const PROPERTY_RADIUS: f64 = 7.0;
pub const PROPERTY_GLYPH_GAP: f64 = 6.0;
pub const PROPERTY_PADDING: f64 = 9.0;
pub const DESCRIPTION_BYLINE_GAP: f64 = 6.0;
pub const DESCRIPTION_BODY_GAP: f64 = 24.0;
/// The room under the description, over the hairline that ends it.
pub const DESCRIPTION_FOOT: f64 = 20.0;
/// The byline's avatar.
pub const DESCRIPTION_AVATAR: f64 = 18.0;

/// Subtle pill fill, ring, and hover fill shared by compact item controls.
pub fn property_fill() -> Color {
    pick(rgba(0x252523, 0x0b), rgba(0xffffff, 0x0e))
}
pub fn property_ring() -> Color {
    pick(rgba(0x252523, 0x12), rgba(0xffffff, 0x12))
}
pub fn property_hover() -> Color {
    pick(rgba(0x252523, 0x16), rgba(0xffffff, 0x1a))
}
/// A detail row may wrap to additional lines for long values.
pub const SUMMARY_ROW: f64 = 32.0;
/// The name column: the glyph, its gap, and the longest name with room
/// to spare.
pub const SUMMARY_NAME_WIDTH: f64 = 130.0;
pub const SUMMARY_GLYPH: f64 = 14.0;
/// Between the parts of a value: the branches and their churn, the pill
/// and the number.
pub const SUMMARY_GAP: f64 = 12.0;
pub const SUMMARY_AVATAR: f64 = 16.0;
/// A badge: a label, a linked issue, a grant, the Local, Outdated and
/// Draft marks on a thread, Author in a byline. Every one is this tall
/// and fully round, with GitHub's padding either side, so two side by
/// side line up. See `widgets::badge`.
pub const CHIP_HEIGHT: f64 = 18.0;
pub const CHIP_PADDING: f64 = 7.0;

/// How wide the reading column is. Prose past this is hard to follow.
pub const CONVERSATION_WIDTH: f64 = 845.0;
pub const CONVERSATION_PADDING: f64 = 40.0;
/// Breathing room under the summary's rows, and between the sections
/// under them.
pub const CONVERSATION_TITLE_GAP: f64 = 28.0;
pub const CONVERSATION_ENTRY_PADDING: f64 = 24.0;
/// Room between two cards, and between an event line and its neighbours.
pub const CARD_GAP: f64 = 12.0;
pub const EVENT_GAP: f64 = 6.0;
/// Every box on Conversation, a comment's, a thread's, a section's, has
/// these corners and this room at its sides. See `cards::github_surface`
/// and `cards::perch_surface`.
pub const CARD_RADIUS: f64 = RADIUS_LG;
pub const CARD_PADDING: f64 = 16.0;
/// The compact byline at the top of a Conversation entry.
pub const BYLINE_HEIGHT: f64 = 32.0;
/// A reaction pill under a comment, and the room above the row of them.
pub const REACTION_PILL_HEIGHT: f64 = 26.0;
pub const REACTIONS_GAP: f64 = 10.0;
/// A card's byline avatar.
pub const CARD_AVATAR: f64 = 22.0;
/// An event is one line with a dot where the avatars sit.
pub const EVENT_HEIGHT: f64 = 32.0;
pub const EVENT_DOT: f64 = 8.0;
/// A line of code under a thread's header: GitHub's 20px rows and its
/// 50px number column.
pub const CODE_ROW_HEIGHT: f64 = 20.0;
pub const CODE_ROW_NUMBER_WIDTH: f64 = 50.0;
/// How many lines of a review comment's hunk are shown above it, and how
/// many of a thread's anchor before the rest are counted instead.
pub const HUNK_LINES: usize = 4;
pub const ANCHOR_LINES: usize = 8;
/// A thread as github.com draws one, on Conversation and in the code: a
/// box with a header, the comments, the reply and a foot with Resolve.
/// The avatar beside each comment, smaller in the code, and the room
/// between it and the name, past which a reply's text is indented.
pub const THREAD_AVATAR: f64 = 24.0;
pub const INLINE_THREAD_AVATAR: f64 = 20.0;
pub const THREAD_AVATAR_GAP: f64 = 8.0;
/// The room at a thread's sides, and above and below each comment, so
/// two comments are twice it apart. The first comment has the side's
/// room over it. Conversation's is under GitHub's 16, so the foot's
/// button is not far further from the side than from the hairline.
pub const THREAD_INSET: f64 = 12.0;
pub const INLINE_THREAD_INSET: f64 = 12.0;
pub const THREAD_COMMENT_SPACE: f64 = 12.0;
pub const INLINE_THREAD_COMMENT_SPACE: f64 = 10.0;
/// The line down the avatars, from one comment to the next.
pub const THREAD_CONNECTOR: f64 = 2.0;
/// The header across a thread on Conversation: GitHub's 8px round a 28px
/// chevron button.
pub const THREAD_HEADER_PADDING: f64 = 8.0;
pub const THREAD_HEADER_BUTTON: f64 = 28.0;
/// The header of a thread in the code, "Comment on line R12".
pub const INLINE_THREAD_HEADER: f64 = 32.0;
/// A thread in the code is no wider than github.com draws one.
pub const INLINE_THREAD_MAX_WIDTH: f64 = 780.0;
/// The Follow up box and the foot's Resolve button, and the room over
/// and under each in its row on Conversation.
pub const THREAD_CONTROL: f64 = 32.0;
pub const THREAD_CONTROL_SPACE: f64 = 10.0;
/// A line of a comment being typed, which the composer's styling gives
/// the editor and the box's heights are counted in.
pub const COMPOSER_LINE_HEIGHT: f32 = TEXT_BODY * 1.5;
/// How tall the comment box is before it is dragged: five lines of body
/// text and the room around them, which is the size GitHub gives a
/// comment. It grows with what is typed as far as
/// `COMPOSER_GROWN_HEIGHT`, and once dragged it is exactly as tall as
/// the reader left it.
pub const COMPOSER_HEIGHT: f64 = composer_lines(5.0);
/// How tall an undragged box grows before its lines scroll instead.
pub const COMPOSER_GROWN_HEIGHT: f64 = 220.0;
/// The heights the grip along the bottom edge drags between. The
/// shortest is two lines: the one being typed and the one above it.
pub const COMPOSER_MIN_HEIGHT: f64 = composer_lines(2.0);
pub const COMPOSER_MAX_HEIGHT: f64 = 520.0;
/// How tall a pull request's description box opens: ten lines, about
/// what GitHub gives one. It grows with what is typed as far as
/// `PULL_BODY_GROWN_HEIGHT`, and drags as tall as `PULL_BODY_MAX_HEIGHT`.
pub const PULL_BODY_HEIGHT: f64 = composer_lines(10.0);
pub const PULL_BODY_GROWN_HEIGHT: f64 = 420.0;
pub const PULL_BODY_MAX_HEIGHT: f64 = 900.0;
/// The band along the inside of the box's bottom edge that the drag
/// happens in, which is the room under the last line, and the grip
/// drawn in the middle of it.
pub const COMPOSER_GRIP: f64 = EDITOR_BOX_PADDING;
/// The room over and under the composer's rows: between the card's edge
/// and the bar, the bar and the box, the box and the footer, and the
/// footer and the card's edge, so each row sits in the middle of its
/// band of grey.
pub const COMPOSER_GAP: f64 = 10.0;
pub const COMPOSER_GRIP_WIDTH: f64 = 28.0;
pub const COMPOSER_GRIP_MARK: f64 = 3.0;

/// How tall a comment box is that holds this many lines: the lines, the
/// room around them and the border either side.
const fn composer_lines(lines: f64) -> f64 {
    lines * COMPOSER_LINE_HEIGHT as f64 + 2.0 * EDITOR_BOX_PADDING + 2.0
}

/// The `...` at the end of a thread's header, open or collapsed.
pub const THREAD_MENU: f64 = 22.0;
pub const COLLAPSED_CARD_MENU: f64 = THREAD_MENU;
/// A card drawn over its spacer rows in the code sits this far inside
/// its first and last rows, so its border never touches a tinted line
/// above or a second card below.
pub const CARD_INSET: f64 = 3.0;
/// A collapsed card sits further inside its two rows than an open one,
/// which leaves it about as tall as github.com draws a folded thread.
pub const COLLAPSED_CARD_INSET: f64 = 5.0;
/// The collapsed card's row: the room at either end, and the pill that
/// says how many messages follow the first, with this much room before
/// it and before the `...` after it, so no two fills touch.
pub const COLLAPSED_CARD_PADDING: f64 = 10.0;
pub const COLLAPSED_CARD_PILL_GAP: f64 = 8.0;
/// The face beside the first author on a collapsed card.
pub const COLLAPSED_CARD_AVATAR: f64 = 20.0;
/// The slot a chevron sits in, and the glyph inside it, the sizes the
/// gutter's controls use, and the larger ones at a card's left.
pub const CHEVRON_SLOT: f64 = 16.0;
pub const CHEVRON_GLYPH: f64 = 12.0;
pub const CARD_CHEVRON_SLOT: f64 = 20.0;
pub const CARD_CHEVRON_GLYPH: f64 = 14.0;
/// How long a card's border stays in the accent after its marker is
/// clicked.
pub const CARD_FLASH_MILLIS: u64 = 900;
/// The box that opens the composer, and the composer in its place.
pub const ASK_BOX_HEIGHT: f64 = 54.0;
/// The scope button at the top of the rail, and the Viewed count row
/// between it and the tree.
pub const SCOPE_BUTTON_HEIGHT: f64 = 34.0;
pub const VIEWED_ROW_HEIGHT: f64 = 28.0;
/// A row of the rail's tree. The Viewed check is 26 high and sits inside it.
pub const TREE_ROW_HEIGHT: f64 = 28.0;
/// The divider's hunk header, muted as github.com sets it, so the row
/// reads as a seam in the file and not as a line of it.
pub fn diff_divider_fg() -> Color {
    fg_muted()
}
pub fn diff_expander_fg() -> Color {
    fg_muted()
}
pub fn diff_expander_hover_bg() -> Color {
    pick(github(), rgb(0x1f6feb))
}
pub fn diff_expander_hover_fg() -> Color {
    rgb(0xffffff)
}
/// The Source, Preview, view menu and tree tiles at the right end of the
/// file tab bar.
pub const LAYOUT_TILE: f64 = 22.0;
/// A picture, an SVG drawn in place of its markup: the wash under it, so
/// its canvas shows and so does a shape in the pane's own white, and the
/// room between the picture and the edges of its pane.
pub fn picture_canvas() -> Color {
    canvas_subtle()
}
pub const PICTURE_INSET: f64 = 24.0;
/// The references panel under the editor: its header, a file's heading
/// row, the rows under it, and the line number column at their left.
pub const REFERENCES_HEADER_HEIGHT: f64 = 30.0;
pub const REFERENCES_GROUP_HEIGHT: f64 = 28.0;
pub const REFERENCES_ROW_HEIGHT: f64 = 22.0;
pub const REFERENCES_LINE_WIDTH: f64 = 48.0;
/// The chip on a tab, and on a panel's file row, naming where a file
/// outside the worktree is from.
pub const ORIGIN_CHIP_HEIGHT: f64 = 16.0;
/// The tint behind every other use of the symbol the caret rests on: the
/// accent at low alpha, so it reads through a diff's green and under a
/// selection alike.
pub fn symbol_highlight_bg() -> Color {
    pick(rgba(0x32322f, 0x1c), rgba(0xdcdcd9, 0x24))
}
/// The selection in an editor, the code's and the composers' alike, and
/// over prose and a label: the system's selection blue, translucent so
/// that a selected line keeps its diff tint, the way a selection over a
/// diff on github.com does. floem's own default is black at half alpha
/// in an editor and its theme's teal over a label.
pub fn selection_bg() -> Color {
    pick(rgba(0x007aff, 0x4d), rgba(0x267dff, 0x59))
}
/// Amber marks the matched text in the editor, conversation and file
/// results. The current hit is opaque so the selection blue beneath it
/// doesn't change its colour.
pub fn find_match_bg() -> Color {
    pick(rgba(0xffcb45, 0x60), rgba(0xffc045, 0x38))
}
pub fn find_current_bg() -> Color {
    pick(rgb(0xffcd61), rgb(0x6e4816))
}
/// The ticks along the right edge marking every match of the find bar's
/// query, and the bolder one marking the match the bar is on: warm orange
/// from the same family as `find_match_bg`, strong enough to read at two
/// pixels on either canvas and over the scrollbar handle alike.
pub fn find_tick() -> Color {
    pick(rgba(0xea5c00, 0x99), rgba(0xf08c3a, 0xb3))
}
pub fn find_current_tick() -> Color {
    pick(rgb(0xb84a00), rgb(0xffb366))
}
/// The floating find bar leaves the scrollbar and match ticks clear.
pub const FIND_FIELD_HEIGHT: f64 = 38.0;
pub const FIND_BAR_WIDTH: f64 = 446.0;
pub const FIND_BAR_INSET: f64 = 16.0;
/// The strip along the right edge that carries the find ticks: floem's
/// scrollbar width, so ticks sit centered inside the scrollbar lane
/// without changing the scrollbar itself.
pub const FIND_TICKS_WIDTH: f64 = 8.0;
pub const FIND_TICK_WIDTH: f64 = 6.0;
pub const FIND_TICK_HEIGHT: f64 = 2.0;
pub const FIND_CURRENT_TICK_WIDTH: f64 = 8.0;
pub const FIND_CURRENT_TICK_HEIGHT: f64 = 3.0;
pub const FIND_TICK_INSET_Y: f64 = 2.0;
/// The Open and Go to File palettes sit just below the title bar.
pub const GO_TO_WIDTH: f64 = 680.0;
pub const GO_TO_TOP: f64 = TITLEBAR_HEIGHT + 6.0;
pub fn palette_scrim() -> Color {
    pick(rgba(0x14171c, 0x1c), rgba(0x000000, 0x52))
}
pub fn palette_selection() -> Color {
    pick(rgba(0x0969da, 0x19), rgba(0x4493f8, 0x2b))
}

/// Compact suggestion menus elsewhere in the app.
pub const GO_TO_PADDING: f64 = crate::ui::menu::GUTTER;
pub const GO_TO_ROW_HEIGHT: f64 = 26.0;
/// The list an `@` puts up under a composer's caret: as wide as a path
/// and a name want, and ten rows before it scrolls.
pub const MENTION_WIDTH: f64 = 440.0;
pub const MENTION_ROWS: usize = 10;
/// The letters of a name that a query matched, in Cmd-P's list: blue, as
/// VS Code draws them, and GitHub's blue so it is one Perch already uses.
pub fn match_fg() -> Color {
    pick(rgb(0x0969da), rgb(0x4493f8))
}

/// The fonts `main` installs before the first window, once for the test
/// process, for a test that lays code out as the app would. Off macOS
/// `CODE_FONT_STACK` names no family until this registers one, and code
/// falls back to a proportional face whose characters are other widths.
#[cfg(test)]
pub(crate) fn install_fonts_for_tests() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        install_code_font(None);
        install_symbol_fallbacks();
    });
}

/// A test's check that a view goes dark with the system: that after a
/// switch, nothing on screen still holds a colour only the light palette
/// has. A view that took a `Color` when it was built, where it wanted an
/// `Ink`, is what this catches.
#[cfg(test)]
pub(crate) mod dark_check {
    use std::cell::RefCell;
    use std::collections::HashSet;

    use floem::headless::HeadlessHarness;
    use floem::peniko::{Brush, Color};
    use floem::style::{
        Background, BorderBottomColor, BorderLeftColor, BorderRightColor, BorderTopColor,
        BoxShadowProp, OutlineColor, Style, TextColor,
    };
    use floem::ViewId;

    use super::{set_appearance, Appearance};

    type Rgba = [u8; 4];

    thread_local! {
        /// Every light and dark pair a colour has been picked from that
        /// differ, as `pick` served them.
        static SERVED: RefCell<HashSet<(Rgba, Rgba)>> = RefCell::new(HashSet::new());
    }

    fn rgba(color: Color) -> Rgba {
        color.to_rgba8().to_u8_array()
    }

    pub(super) fn served(light: Color, dark: Color) {
        let (light, dark) = (rgba(light), rgba(dark));
        if light != dark {
            SERVED.with(|served| served.borrow_mut().insert((light, dark)));
        }
    }

    /// Puts the colours back to light when the test is done with them,
    /// so a test run on the same thread after it starts in light.
    struct Restore;

    impl Drop for Restore {
        fn drop(&mut self) {
            set_appearance(Appearance::Light);
        }
    }

    /// Switches to dark and lists every view, by its debug names, still
    /// holding a colour that only the light palette has.
    pub(crate) fn light_left(harness: &mut HeadlessHarness) -> Vec<String> {
        let _restore = Restore;
        harness.rebuild();
        harness.paint();
        set_appearance(Appearance::Dark);
        harness.rebuild();
        harness.paint();
        let (lights, darks): (HashSet<Rgba>, HashSet<Rgba>) =
            SERVED.with(|served| served.borrow().iter().copied().unzip());
        let light_only: HashSet<Rgba> = lights.difference(&darks).copied().collect();
        let mut found = Vec::new();
        walk(
            harness,
            harness.root_id(),
            &mut Vec::new(),
            &light_only,
            &mut found,
        );
        found
    }

    fn walk(
        harness: &HeadlessHarness,
        id: ViewId,
        names: &mut Vec<String>,
        light_only: &HashSet<Rgba>,
        found: &mut Vec<String>,
    ) {
        let name = id.debug_name();
        let named = !name.is_empty();
        if named {
            names.push(name);
        }
        for (prop, color) in colors(&harness.get_computed_style(id)) {
            let [r, g, b, a] = rgba(color);
            if light_only.contains(&[r, g, b, a]) {
                let at = names
                    .iter()
                    .rev()
                    .take(4)
                    .rev()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" > ");
                found.push(format!(
                    "{at} [{id:?}]: {prop} #{r:02x}{g:02x}{b:02x}{a:02x}"
                ));
            }
        }
        for child in id.children() {
            walk(harness, child, names, light_only, found);
        }
        if named {
            names.pop();
        }
    }

    fn colors(style: &Style) -> Vec<(&'static str, Color)> {
        let solid = |brush: Option<Brush>| match brush {
            Some(Brush::Solid(color)) => Some(color),
            _ => None,
        };
        let mut out = Vec::new();
        let mut add = |prop, color: Option<Color>| out.extend(color.map(|c| (prop, c)));
        add("background", solid(style.get(Background)));
        add("color", style.get(TextColor));
        add("border-left", solid(style.get(BorderLeftColor)));
        add("border-top", solid(style.get(BorderTopColor)));
        add("border-right", solid(style.get(BorderRightColor)));
        add("border-bottom", solid(style.get(BorderBottomColor)));
        add("outline", solid(Some(style.get(OutlineColor))));
        for shadow in style.get(BoxShadowProp) {
            add("shadow", Some(shadow.color));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use floem::text::{Attrs, AttrsList, FamilyOwned, TextLayout};

    use super::*;

    /// Every glyph `text` shapes to in the code font at the body weight.
    fn code_glyphs(text: &str) -> Vec<u32> {
        glyphs(CODE_FONT_STACK, text)
    }

    /// Every glyph `text` shapes to in `stack` at the body weight.
    fn glyphs(stack: &str, text: &str) -> Vec<u32> {
        let family: Vec<FamilyOwned> = FamilyOwned::parse_list(stack).collect();
        let attrs = Attrs::new()
            .font_size(TEXT_BADGE)
            .family(&family)
            .weight(weight_body());
        let layout = TextLayout::new_with_text(text, AttrsList::new(attrs), None);
        let mut ids = Vec::new();
        for line in layout.parley_layout().lines() {
            for run in line.runs() {
                for cluster in run.clusters() {
                    ids.extend(cluster.glyphs().map(|g| g.id));
                }
            }
        }
        ids
    }

    /// The branch pill's arrow is set in the code font, and the italic
    /// file, which fontique takes for the upright, has no glyph for it.
    /// `[ui] appearance` holds whatever the system says; with none named,
    /// the system's is taken.
    #[test]
    fn a_chosen_appearance_holds_against_the_systems() {
        use perch_core::config::Appearance as Choice;
        prefer(Appearance::chosen(Choice::Dark));
        assert_eq!(appearance(), Appearance::Dark);
        system_appearance(Appearance::Light);
        assert_eq!(
            appearance(),
            Appearance::Dark,
            "the system does not overrule it"
        );

        prefer(Appearance::chosen(Choice::System));
        system_appearance(Appearance::Light);
        assert_eq!(appearance(), Appearance::Light, "the system's is taken");
        system_appearance(Appearance::Dark);
        assert_eq!(appearance(), Appearance::Dark);
        set_appearance(Appearance::Light);
    }

    #[test]
    fn code_font_draws_the_arrow() {
        install_code_font(None);
        let ids = code_glyphs("main \u{2190} topic");
        assert_eq!(ids.len(), 12, "one glyph a character: {ids:?}");
        assert!(ids.iter().all(|&id| id != 0), "a .notdef among {ids:?}");
    }

    /// Neither SF face has ∪, and the system's fallback for Latin text,
    /// Helvetica, has none either.
    #[test]
    fn symbols_neither_sf_face_has_are_drawn() {
        install_code_font(None);
        install_symbol_fallbacks();
        for stack in [FONT_STACK, CODE_FONT_STACK] {
            let ids = glyphs(stack, "A \u{222a} B, \u{2200}x \u{2115}");
            assert_eq!(ids.len(), 11, "{stack}: one glyph a character: {ids:?}");
            assert!(
                ids.iter().all(|&id| id != 0),
                "{stack}: a .notdef among {ids:?}"
            );
        }
        let ids = glyphs(FONT_STACK, "\u{3b1} \u{222a} \u{3b2}");
        assert!(
            ids.iter().all(|&id| id != 0),
            "Greek: a .notdef among {ids:?}"
        );
    }

    #[test]
    fn code_font_size_updates_live_and_keys_code_styling_id() {
        struct Reset(f32);
        impl Drop for Reset {
            fn drop(&mut self) {
                set_code_font_size(self.0);
            }
        }
        let _reset = Reset(code_font_size());

        set_code_font_size(12.0);
        let base_styling = styling_id(7);
        let base_code_styling = code_styling_id(7);
        assert_eq!(code_font_size(), 12.0);
        assert_eq!(code_line_height(), 22.0);

        set_code_font_size(16.0);
        assert_eq!(code_font_size(), 16.0);
        assert_eq!(code_line_height(), 29.0);
        assert_eq!(
            styling_id(7),
            base_styling,
            "composer styling ignores code font size"
        );
        assert_ne!(
            code_styling_id(7),
            base_code_styling,
            "code styling invalidates on size change"
        );

        // Out-of-range and fractional sizes normalize like config.toml.
        set_code_font_size(40.0);
        assert_eq!(code_font_size(), 32.0);
        set_code_font_size(13.4);
        assert_eq!(code_font_size(), 13.0);
        set_code_font_size(f32::NAN);
        assert_eq!(
            code_font_size(),
            perch_core::config::DisplayConfig::default().code_font_size
        );
    }

    #[test]
    fn windowed_titlebar_contains_the_traffic_lights_at_every_zoom() {
        for (zoom, height, left, top) in [
            (0.75, 42.0, 16.0, 14.0),
            (1.0, 56.0, 16.0, 21.0),
            (1.25, 70.0, 20.0, 28.0),
            (2.0, 112.0, 32.0, 49.0),
        ] {
            let bar = WindowedTitlebar::new(zoom);
            assert_eq!(bar.height, height);
            assert_eq!(bar.traffic_lights_offset(), (left, top));
            assert_eq!(bar.height - top - 14.0, top);
        }
    }

    #[test]
    fn full_screen_traffic_lights_centre_in_the_native_bar() {
        assert_eq!(
            full_screen_traffic_lights_offset(NATIVE_TITLEBAR_HEIGHT),
            (7.0, 7.0)
        );
        assert_eq!(full_screen_traffic_lights_offset(32.0), (9.0, 9.0));
        assert_eq!(full_screen_traffic_lights_offset(0.0), (7.0, 7.0));
        assert_eq!(full_screen_traffic_lights_offset(f64::NAN), (7.0, 7.0));
        assert_eq!(lights_lane_width_for(true), REVIEW_HEADER_PADDING);
        assert_eq!(lights_lane_width_for(false), lights_lane_width());
    }
}
