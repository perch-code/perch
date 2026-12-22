//! Vector icons, built from primitives rather than pasted path data.
//!
//! Colour is baked into each string at build time, which avoids depending on
//! how `currentColor` resolves inside floem's SVG view.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use floem::peniko::Color;
use floem_renderer::usvg;
use perch_core::{ForgeKind, SubjectState};

use crate::theme;

/// A pre-parsed vector icon and stable renderer cache key.
///
/// Every icon is single-colour and drawn through Floem's `OverrideColorSvg` /
/// alpha-mask path using the view's `TextColor` (or `SvgColor`), so parsing
/// each glyph once with opaque black and sharing the parsed `usvg::Tree` +
/// cache key across every instance and colour produces bit-for-bit identical
/// output while eliminating repeated XML parsing, SHA-256 hashing, and
/// duplicate GPU atlas masks.
pub(crate) struct CachedSvg {
    pub tree: usvg::Tree,
    pub hash: [u8; 8],
    pub width: f32,
    pub height: f32,
}

impl CachedSvg {
    fn parse(markup: &str, key_tag: u8, key_hash: u64) -> Option<Arc<Self>> {
        let tree = usvg::Tree::from_str(markup, &usvg::Options::default()).ok()?;
        let size = tree.size();
        let mut hasher = DefaultHasher::new();
        b"perch-icon-svg".hash(&mut hasher);
        key_tag.hash(&mut hasher);
        key_hash.hash(&mut hasher);
        Some(Arc::new(Self {
            tree,
            hash: hasher.finish().to_be_bytes(),
            width: size.width(),
            height: size.height(),
        }))
    }
}

thread_local! {
    static SIDEBAR_SVG_CACHE: RefCell<HashMap<SidebarIcon, Arc<CachedSvg>>> =
        RefCell::new(HashMap::new());
    static STATE_SVG_CACHE: RefCell<[Option<Arc<CachedSvg>>; 7]> =
        const { RefCell::new([const { None }; 7]) };
    static AGENT_LOGO_SVG_CACHE: RefCell<HashMap<perch_agent::Backend, Arc<CachedSvg>>> =
        RefCell::new(HashMap::new());
    static RAW_SVG_CACHE: RefCell<HashMap<String, Option<Arc<CachedSvg>>>> =
        RefCell::new(HashMap::new());
}

const RAW_SVG_CACHE_LIMIT: usize = 512;

fn state_index(state: SubjectState) -> usize {
    match state {
        SubjectState::IssueOpen => 0,
        SubjectState::IssueClosed => 1,
        SubjectState::IssueNotPlanned => 2,
        SubjectState::PrOpen => 3,
        SubjectState::PrDraft => 4,
        SubjectState::PrMerged => 5,
        SubjectState::PrClosed => 6,
    }
}

pub(crate) fn cached_sidebar_svg(name: SidebarIcon) -> Arc<CachedSvg> {
    SIDEBAR_SVG_CACHE.with(|cache| {
        if let Some(svg) = cache.borrow().get(&name) {
            return Arc::clone(svg);
        }
        let markup = sidebar_icon(name, Color::BLACK);
        let mut h = DefaultHasher::new();
        name.hash(&mut h);
        let svg = CachedSvg::parse(&markup, 1, h.finish()).expect("sidebar icon SVG must parse");
        cache.borrow_mut().insert(name, Arc::clone(&svg));
        svg
    })
}

pub(crate) fn cached_state_svg(state: SubjectState) -> Arc<CachedSvg> {
    // PrOpen and PrDraft share identical geometry; keep their own slots so
    // state_index stays direct and zero-alloc.
    let idx = state_index(state);
    STATE_SVG_CACHE.with(|cache| {
        if let Some(svg) = &cache.borrow()[idx] {
            return Arc::clone(svg);
        }
        let markup = state_icon_with_hex(state, "#000000");
        let svg = CachedSvg::parse(&markup, 2, idx as u64).expect("state icon SVG must parse");
        cache.borrow_mut()[idx] = Some(Arc::clone(&svg));
        svg
    })
}

pub(crate) fn cached_agent_logo_svg(backend: perch_agent::Backend) -> Option<Arc<CachedSvg>> {
    if !has_agent_logo(backend) {
        return None;
    }
    AGENT_LOGO_SVG_CACHE.with(|cache| {
        if let Some(svg) = cache.borrow().get(&backend) {
            return Some(Arc::clone(svg));
        }
        let markup = agent_logo(backend, Color::BLACK)?;
        let mut h = DefaultHasher::new();
        backend.hash(&mut h);
        let svg = CachedSvg::parse(&markup, 3, h.finish())?;
        cache.borrow_mut().insert(backend, Arc::clone(&svg));
        Some(svg)
    })
}

pub(crate) fn cached_agent_avatar_svg(backend: Option<perch_agent::Backend>) -> Arc<CachedSvg> {
    backend
        .and_then(cached_agent_logo_svg)
        .unwrap_or_else(|| cached_sidebar_svg(SidebarIcon::Agents))
}

pub(crate) fn cached_svg_from_str(markup: &str) -> Option<Arc<CachedSvg>> {
    RAW_SVG_CACHE.with(|cache| {
        if let Some(entry) = cache.borrow().get(markup) {
            return entry.clone();
        }
        let mut h = DefaultHasher::new();
        markup.hash(&mut h);
        let parsed = CachedSvg::parse(markup, 4, h.finish());
        let mut map = cache.borrow_mut();
        if map.len() >= RAW_SVG_CACHE_LIMIT {
            map.clear();
        }
        map.insert(markup.to_owned(), parsed.clone());
        parsed
    })
}

/// Wrap a fragment in a 16x16 SVG envelope.
/// Every icon is drawn in a single colour.
///
/// floem paints an SVG with the view's inherited text colour, overriding any
/// `fill` in the markup, so a two-colour glyph collapses into one. The colour
/// is still written into the markup here, because it is what the tests read
/// and what a renderer without that override would use; the view sets the
/// same colour on itself so the two agree.
fn svg16(body: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16">{body}</svg>"#
    )
}

fn hex(c: Color) -> String {
    let [r, g, b, _] = c.to_rgba8().to_u8_array();
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn agent_mark(backend: perch_agent::Backend) -> Option<&'static str> {
    match backend {
        perch_agent::Backend::ClaudeCode => Some(CLAUDE_MARK),
        perch_agent::Backend::Codex => Some(OPENAI_MARK),
        perch_agent::Backend::Gemini => Some(GEMINI_MARK),
        perch_agent::Backend::OpenCode => None,
    }
}

/// Whether Perch carries a company mark for `backend`.
pub fn has_agent_logo(backend: perch_agent::Backend) -> bool {
    agent_mark(backend).is_some()
}

/// The mark of the company behind an agent CLI, in one colour like every
/// other glyph: Claude's spark, OpenAI's blossom for Codex, and Gemini's
/// sparkle. OpenCode can run models from different providers, so its
/// own mark identifies the CLI in the picker only.
pub fn agent_logo(backend: perch_agent::Backend, color: Color) -> Option<String> {
    let c = hex(color);
    let path = agent_mark(backend)?;
    Some(format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="16" height="16"><path d="{path}" fill="{c}"/></svg>"#
    ))
}

/// The glyph for an agent avatar: its provider's mark when Perch carries
/// one, or the generic agent sparkles otherwise.
pub fn agent_avatar_icon(backend: Option<perch_agent::Backend>, color: Color) -> String {
    backend
        .and_then(|backend| agent_logo(backend, color))
        .unwrap_or_else(|| sidebar_icon(SidebarIcon::Agents, color))
}

/// Claude's spark, on a 24px grid.
const CLAUDE_MARK: &str = "M4.709 15.955l4.72-2.647.08-.23-.08-.128H9.2l-.79-.048-2.698-.073-2.339-.097-2.266-.122-.571-.121L0 11.784l.055-.352.48-.321.686.06 1.52.103 2.278.158 1.652.097 2.449.255h.389l.055-.157-.134-.098-.103-.097-2.358-1.596-2.552-1.688-1.336-.972-.724-.491-.364-.462-.158-1.008.656-.722.881.06.225.061.893.686 1.908 1.476 2.491 1.833.365.304.145-.103.019-.073-.164-.274-1.355-2.446-1.446-2.49-.644-1.032-.17-.619a2.97 2.97 0 01-.104-.729L6.283.134 6.696 0l.996.134.42.364.62 1.414 1.002 2.229 1.555 3.03.456.898.243.832.091.255h.158V9.01l.128-1.706.237-2.095.23-2.695.08-.76.376-.91.747-.492.584.28.48.685-.067.444-.286 1.851-.559 2.903-.364 1.942h.212l.243-.242.985-1.306 1.652-2.064.73-.82.85-.904.547-.431h1.033l.76 1.129-.34 1.166-1.064 1.347-.881 1.142-1.264 1.7-.79 1.36.073.11.188-.02 2.856-.606 1.543-.28 1.841-.315.833.388.091.395-.328.807-1.969.486-2.309.462-3.439.813-.042.03.049.061 1.549.146.662.036h1.622l3.02.225.79.522.474.638-.079.485-1.215.62-1.64-.389-3.829-.91-1.312-.329h-.182v.11l1.093 1.068 2.006 1.81 2.509 2.33.127.578-.322.455-.34-.049-2.205-1.657-.851-.747-1.926-1.62h-.128v.17l.444.649 2.345 3.521.122 1.08-.17.353-.608.213-.668-.122-1.374-1.925-1.415-2.167-1.143-1.943-.14.08-.674 7.254-.316.37-.729.28-.607-.461-.322-.747.322-1.476.389-1.924.315-1.53.286-1.9.17-.632-.012-.042-.14.018-1.434 1.967-2.18 2.945-1.726 1.845-.414.164-.717-.37.067-.662.401-.589 2.388-3.036 1.44-1.882.93-1.086-.006-.158h-.055L4.132 18.56l-1.13.146-.487-.456.061-.729.231-.243 1.908-1.312-.006.006z";

/// OpenAI's blossom, on a 24px grid.
const OPENAI_MARK: &str = "M22.2819 9.8211a5.9847 5.9847 0 0 0-.5157-4.9108 6.0462 6.0462 0 0 0-6.5098-2.9A6.0651 6.0651 0 0 0 4.9807 4.1818a5.9847 5.9847 0 0 0-3.9977 2.9 6.0462 6.0462 0 0 0 .7427 7.0966 5.98 5.98 0 0 0 .511 4.9107 6.051 6.051 0 0 0 6.5146 2.9001A5.9847 5.9847 0 0 0 13.2599 24a6.0557 6.0557 0 0 0 5.7718-4.2058 5.9894 5.9894 0 0 0 3.9977-2.9001 6.0557 6.0557 0 0 0-.7475-7.0729zm-9.022 12.6081a4.4755 4.4755 0 0 1-2.8764-1.0408l.1419-.0804 4.7783-2.7582a.7948.7948 0 0 0 .3927-.6813v-6.7369l2.02 1.1686a.071.071 0 0 1 .038.052v5.5826a4.504 4.504 0 0 1-4.4945 4.4944zm-9.6607-4.1254a4.4708 4.4708 0 0 1-.5346-3.0137l.142.0852 4.783 2.7582a.7712.7712 0 0 0 .7806 0l5.8428-3.3685v2.3324a.0804.0804 0 0 1-.0332.0615L9.74 19.9502a4.4992 4.4992 0 0 1-6.1408-1.6464zM2.3408 7.8956a4.485 4.485 0 0 1 2.3655-1.9728V11.6a.7664.7664 0 0 0 .3879.6765l5.8144 3.3543-2.0201 1.1685a.0757.0757 0 0 1-.071 0l-4.8303-2.7865A4.504 4.504 0 0 1 2.3408 7.872zm16.5963 3.8558L13.1038 8.364 15.1192 7.2a.0757.0757 0 0 1 .071 0l4.8303 2.7913a4.4944 4.4944 0 0 1-.6765 8.1042v-5.6772a.79.79 0 0 0-.407-.667zm2.0107-3.0231l-.142-.0852-4.7735-2.7818a.7759.7759 0 0 0-.7854 0L9.409 9.2297V6.8974a.0662.0662 0 0 1 .0284-.0615l4.8303-2.7866a4.4992 4.4992 0 0 1 6.6802 4.66zM8.3065 12.863l-2.02-1.1638a.0804.0804 0 0 1-.038-.0567V6.0742a4.4992 4.4992 0 0 1 7.3757-3.4537l-.142.0805L8.704 5.459a.7948.7948 0 0 0-.3927.6813zm1.0976-2.3654l2.602-1.4998 2.6069 1.4998v2.9994l-2.5974 1.4997-2.6067-1.4997Z";

/// Gemini's sparkle, on a 24px grid: four quarter-arcs meeting at points.
const GEMINI_MARK: &str = "M12 24A14.304 14.304 0 0 0 0 12 14.304 14.304 0 0 0 12 0a14.304 14.304 0 0 0 12 12 14.304 14.304 0 0 0-12 12Z";

/// The colour a state's icon and its number are drawn in.
pub fn state_color(state: SubjectState) -> Color {
    match state {
        SubjectState::IssueOpen | SubjectState::PrOpen => theme::open(),
        SubjectState::IssueClosed | SubjectState::PrMerged => theme::merged(),
        SubjectState::PrClosed => theme::closed(),
        SubjectState::IssueNotPlanned | SubjectState::PrDraft => theme::draft(),
    }
}

/// Icon for a resolved issue or pull request state.
pub fn state_icon(state: SubjectState) -> String {
    let c = hex(state_color(state));
    state_icon_with_hex(state, &c)
}

fn state_icon_with_hex(state: SubjectState, c: &str) -> String {
    let body = match state {
        SubjectState::IssueOpen => issue_body(c),
        SubjectState::IssueClosed => format!(
            r#"<circle cx="8" cy="8" r="6.3" fill="none" stroke="{c}" stroke-width="1.2"/>
               <path d="M5.1 8.2 L7.1 10.2 L11 5.9" fill="none" stroke="{c}"
                     stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SubjectState::IssueNotPlanned => format!(
            r#"<circle cx="8" cy="8" r="6.3" fill="none" stroke="{c}" stroke-width="1.2"/>
               <path d="M3.9 12.1 L12.1 3.9" stroke="{c}" stroke-width="1.2" stroke-linecap="round"/>"#
        ),
        SubjectState::PrOpen | SubjectState::PrDraft => pull_request_body(c),
        SubjectState::PrMerged => format!(
            r#"<circle cx="4.5" cy="3.4" r="1.9" fill="none" stroke="{c}" stroke-width="1.2"/>
               <circle cx="4.5" cy="12.6" r="1.9" fill="none" stroke="{c}" stroke-width="1.2"/>
               <circle cx="11.6" cy="8" r="1.9" fill="none" stroke="{c}" stroke-width="1.2"/>
               <path d="M4.5 5.3 V10.7" stroke="{c}" stroke-width="1.2" stroke-linecap="round"/>
               <path d="M4.9 5.9 C5.4 7.4 6.9 8 9.6 8" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round"/>"#
        ),
        SubjectState::PrClosed => format!(
            r#"<circle cx="4.5" cy="3.4" r="1.9" fill="none" stroke="{c}" stroke-width="1.2"/>
               <circle cx="4.5" cy="12.6" r="1.9" fill="none" stroke="{c}" stroke-width="1.2"/>
               <path d="M4.5 5.3 V10.7" stroke="{c}" stroke-width="1.2" stroke-linecap="round"/>
               <circle cx="11.6" cy="12.6" r="1.9" fill="none" stroke="{c}" stroke-width="1.2"/>
               <path d="M11.6 10.7 V8.4" stroke="{c}" stroke-width="1.2" stroke-linecap="round"/>
               <path d="M9.9 3.0 L13.3 6.4 M13.3 3.0 L9.9 6.4" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round"/>"#
        ),
    };
    svg16(&body)
}

/// An open pull request: a branch with an arrow curving into it. The
/// state glyph for open and draft, and the summary's Status glyph in the
/// caller's colour.
fn pull_request_body(c: &str) -> String {
    format!(
        r#"<circle cx="4.5" cy="3.4" r="1.9" fill="none" stroke="{c}" stroke-width="1.2"/>
           <circle cx="4.5" cy="12.6" r="1.9" fill="none" stroke="{c}" stroke-width="1.2"/>
           <path d="M4.5 5.3 V10.7" stroke="{c}" stroke-width="1.2" stroke-linecap="round"/>
           <circle cx="11.6" cy="12.6" r="1.9" fill="none" stroke="{c}" stroke-width="1.2"/>
           <path d="M11.6 10.7 V6.6 A2 2 0 0 0 9.6 4.6 H7.9" fill="none" stroke="{c}"
                 stroke-width="1.2" stroke-linecap="round"/>
           <path d="M9.4 3.1 L7.7 4.6 L9.4 6.1" fill="none" stroke="{c}"
                 stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/>"#
    )
}

/// An open issue: a ring with a dot. The state glyph for open, and the
/// summary's Closes glyph in the caller's colour.
fn issue_body(c: &str) -> String {
    format!(
        r#"<circle cx="8" cy="8" r="6.3" fill="none" stroke="{c}" stroke-width="1.2"/>
           <circle cx="8" cy="8" r="2" fill="{c}"/>"#
    )
}

/// Refresh's strokes in its 16px box, an arc about the box's centre and
/// the arrow's head: the SVG's, and the ones a turning arrow draws.
pub const REFRESH_PATHS: [&str; 2] = ["M13.2 8 a5.2 5.2 0 1 1 -1.6 -3.7", "M13.4 1.8 v3.1 h-3.1"];
/// How wide Refresh's strokes are in that box.
pub const REFRESH_STROKE: f64 = 1.2;

/// The outlined sparkle in the Agents glyph, centred on (7, 9.2).
pub const AGENT_SPARKLE: &str = "M7 4.2 C7.5 7.3 8.9 8.7 12 9.2 C8.9 9.7 7.5 11.1 7 14.2 \
     C6.5 11.1 5.1 9.7 2 9.2 C5.1 8.7 6.5 7.3 7 4.2 Z";
pub const AGENT_STROKE: f64 = 1.1;

/// Sidebar glyphs. Drawn at 16px, tinted by the caller's colour.
pub fn sidebar_icon(name: SidebarIcon, color: Color) -> String {
    let c = hex(color);
    let body = match name {
        SidebarIcon::Bookmark => format!(
            r#"<path d="M4 2.2 h8 v11.6 l-4-3.1 -4 3.1 z" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linejoin="round"/>"#
        ),
        // Refresh, mirrored: the same gesture running the other way.
        SidebarIcon::Undo => format!(
            r#"<path d="M2.8 8 a5.2 5.2 0 1 0 1.6 -3.7" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round"/>
               <path d="M2.6 1.8 v3.1 h3.1" fill="none" stroke="{c}" stroke-width="1.2"
                     stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Check => format!(
            r#"<path d="M3.2 8.4 L6.4 11.6 L12.8 4.6" fill="none" stroke="{c}"
                     stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Comment => format!(
            r#"<path d="M2.4 3.4 h11.2 v7.1 h-5.5 l-3.1 2.6 v-2.6 h-2.6 z" fill="none"
                     stroke="{c}" stroke-width="1.15" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Search => format!(
            r#"<circle cx="7" cy="7" r="4.4" fill="none" stroke="{c}" stroke-width="1.2"/>
               <path d="M10.4 10.4 L14 14" stroke="{c}" stroke-width="1.2" stroke-linecap="round"/>"#
        ),
        SidebarIcon::MatchCase => format!(
            r#"<path d="M1 12.5 L4.5 3.5 L8 12.5 M2.2 9.5 H6.8
                     M10 7.5 C10.8 5.6 14.5 5.7 14.5 8.1 V12.5
                     M14.5 8.9 C12.9 8.9 9.7 8.8 9.7 10.9 C9.7 13.1 13 13.2 14.5 11"
                     fill="none" stroke="{c}" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::WholeWord => format!(
            r#"<path d="M2.8 5.6 C3.6 3.8 7 3.9 7 6.3 V10.4
                     M7 7 C5.4 7 2.5 6.9 2.5 8.9 C2.5 11 5.6 11.1 7 9
                     M9.5 2 V10.4 M9.5 6 C10.9 3.2 14 4.2 14 7.4 C14 10.6 10.9 11.6 9.5 8.9
                     M1.5 12.6 V14 H14.5 V12.6" fill="none" stroke="{c}"
                     stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Regex => format!(
            r#"<circle cx="3.5" cy="12" r="1.5" fill="{c}"/>
               <path d="M10 2 V10 M6.5 4 L13.5 8 M6.5 8 L13.5 4"
                     stroke="{c}" stroke-width="1.4" stroke-linecap="round"/>"#
        ),
        SidebarIcon::Upload => format!(
            r#"<path d="M8 10 V2 M4.5 5.5 L8 2 L11.5 5.5 M2 9.5 V12.5 Q2 14 3.5 14 H12.5 Q14 14 14 12.5 V9.5"
                     fill="none" stroke="{c}" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Download => format!(
            r#"<path d="M8 2 V10 M4.5 6.5 L8 10 L11.5 6.5 M2 9.5 V12.5 Q2 14 3.5 14 H12.5 Q14 14 14 12.5 V9.5"
                     fill="none" stroke="{c}" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Refresh => {
            let [arc, head] = REFRESH_PATHS;
            format!(
                r#"<path d="{arc}" fill="none" stroke="{c}"
                     stroke-width="{REFRESH_STROKE}" stroke-linecap="round"/>
               <path d="{head}" fill="none" stroke="{c}" stroke-width="{REFRESH_STROKE}"
                     stroke-linecap="round" stroke-linejoin="round"/>"#
            )
        }
        // Close, smaller and ringed: empty a field.
        SidebarIcon::Clear => format!(
            r#"<circle cx="8" cy="8" r="6.3" fill="none" stroke="{c}" stroke-width="1.15"/>
               <path d="M5.8 5.8 L10.2 10.2 M10.2 5.8 L5.8 10.2" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linecap="round"/>"#
        ),
        SidebarIcon::Close => format!(
            r#"<path d="M4.4 4.4 L11.6 11.6 M11.6 4.4 L4.4 11.6" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round"/>"#
        ),
        SidebarIcon::ChevronRight => format!(
            r#"<path d="M6.2 3.6 L10.6 8 L6.2 12.4" fill="none" stroke="{c}"
                     stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::ChevronUp => format!(
            r#"<path d="M3.6 9.8 L8 5.4 L12.4 9.8" fill="none" stroke="{c}"
                     stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::ChevronDown => format!(
            r#"<path d="M3.6 6.2 L8 10.6 L12.4 6.2" fill="none" stroke="{c}"
                     stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Branch => format!(
            r#"<circle cx="4.5" cy="3.5" r="1.7" fill="none" stroke="{c}" stroke-width="1.15"/>
               <circle cx="4.5" cy="12.5" r="1.7" fill="none" stroke="{c}" stroke-width="1.15"/>
               <circle cx="11.5" cy="5" r="1.7" fill="none" stroke="{c}" stroke-width="1.15"/>
               <path d="M4.5 5.2 V10.8" stroke="{c}" stroke-width="1.15" stroke-linecap="round"/>
               <path d="M11.5 6.7 C11.5 9.6 4.5 8.3 4.5 10.8" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linecap="round"/>"#
        ),
        // An arrow curling back to the left: a reply under someone's comment.
        SidebarIcon::Reply => format!(
            r#"<path d="M6.6 3.4 L2.6 7.2 L6.6 11" fill="none" stroke="{c}" stroke-width="1.2"
                     stroke-linecap="round" stroke-linejoin="round"/>
               <path d="M2.8 7.2 H9.2 a4 4 0 0 1 4 4 V13" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round"/>"#
        ),
        // The text styles over a composer, drawn after GitHub's: a letter
        // for each of the three that change a word, and for the rest a
        // few lines with what starts each one.
        SidebarIcon::Heading => format!(
            r#"<path d="M3.8 2.8 V13.2 M12.2 2.8 V13.2 M3.8 8 H12.2" fill="none" stroke="{c}"
                     stroke-width="1.25" stroke-linecap="round"/>"#
        ),
        SidebarIcon::Bold => format!(
            r#"<path d="M4.5 2.9 H8.7 a2.55 2.55 0 0 1 0 5.1 H4.5 Z M4.5 8 H9.4 a2.55 2.55 0 0 1 0 5.1 H4.5 Z"
                     fill="none" stroke="{c}" stroke-width="1.9" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Italic => format!(
            r#"<path d="M7 2.8 H12.2 M3.8 13.2 H9 M9.6 2.8 L6.4 13.2" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round"/>"#
        ),
        SidebarIcon::Quote => format!(
            r#"<path d="M2.8 4 V12 M6.2 4 H13.2 M6.2 8 H13.2 M6.2 12 H11" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round"/>"#
        ),
        SidebarIcon::NumberedList => format!(
            r#"<path d="M7 4 H13.5 M7 8 H13.5 M7 12 H13.5" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round"/>
               <path d="M2.7 3.1 L3.7 2.5 V6.4" fill="none" stroke="{c}" stroke-width="1.1"
                     stroke-linecap="round" stroke-linejoin="round"/>
               <path d="M2.5 10.1 a1.05 1.05 0 0 1 2.1 0.1 c0 0.8 -2.1 1.6 -2.1 3 H4.7" fill="none"
                     stroke="{c}" stroke-width="1.1" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::BulletList => format!(
            r#"<circle cx="3.3" cy="4" r="1.05" fill="{c}"/>
               <circle cx="3.3" cy="8" r="1.05" fill="{c}"/>
               <circle cx="3.3" cy="12" r="1.05" fill="{c}"/>
               <path d="M6.5 4 H13.5 M6.5 8 H13.5 M6.5 12 H13.5" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round"/>"#
        ),
        // A page with a plus over a minus: suggest a change to the lines,
        // after GitHub's file-diff.
        SidebarIcon::Suggest => format!(
            r#"<path d="M3.2 2.8 a1 1 0 0 1 1 -1 H9.6 L12.8 5 V13.2 a1 1 0 0 1 -1 1 H4.2 a1 1 0 0 1 -1 -1 Z"
                     fill="none" stroke="{c}" stroke-width="1.15" stroke-linejoin="round"/>
               <path d="M8 4.8 V9 M5.9 6.9 H10.1 M5.9 11.3 H10.1" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linecap="round"/>"#
        ),
        SidebarIcon::TaskList => format!(
            r#"<path d="M2.2 2.4 H6.2 V6.4 H2.2 Z M2.2 9.6 H6.2 V13.6 H2.2 Z" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linejoin="round"/>
               <path d="M3.1 4.4 L3.9 5.2 L5.4 3.5" fill="none" stroke="{c}" stroke-width="1.1"
                     stroke-linecap="round" stroke-linejoin="round"/>
               <path d="M8.5 4.4 H13.8 M8.5 11.6 H13.8" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round"/>"#
        ),
        // A pencil at a slant: edit.
        SidebarIcon::Pencil => format!(
            r#"<path d="M3 13 l0.9 -3.4 l7.2 -7.2 a1.2 1.2 0 0 1 1.7 0 l0.8 0.8 a1.2 1.2 0 0 1 0 1.7 l-7.2 7.2 z"
                     fill="none" stroke="{c}" stroke-width="1.15" stroke-linejoin="round"/>
               <path d="M9.9 3.6 l2.5 2.5" fill="none" stroke="{c}" stroke-width="1.15"/>"#
        ),
        // Two pages, one behind the other: copy.
        SidebarIcon::Copy => format!(
            r#"<rect x="5.7" y="5.7" width="7.6" height="7.6" rx="1.3" fill="none" stroke="{c}"
                     stroke-width="1.15"/>
               <path d="M10.3 4.2 V3.7 a1 1 0 0 0 -1 -1 H3.7 a1 1 0 0 0 -1 1 V9.3 a1 1 0 0 0 1 1 H4.2"
                     fill="none" stroke="{c}" stroke-width="1.15" stroke-linecap="round"/>"#
        ),
        // Scissors: cut.
        SidebarIcon::Cut => format!(
            r#"<circle cx="4.7" cy="4.7" r="1.8" fill="none" stroke="{c}" stroke-width="1.15"/>
               <circle cx="4.7" cy="11.3" r="1.8" fill="none" stroke="{c}" stroke-width="1.15"/>
               <path d="M6.1 6 L13.1 12.2 M13.1 3.8 L6.1 10" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linecap="round"/>"#
        ),
        // A clipboard: paste.
        SidebarIcon::Paste => format!(
            r#"<rect x="5.7" y="2.2" width="4.6" height="2.3" rx="0.8" fill="none" stroke="{c}"
                     stroke-width="1.15"/>
               <path d="M5.7 3.4 H4.4 a1.2 1.2 0 0 0 -1.2 1.2 V12.4 a1.2 1.2 0 0 0 1.2 1.2 H11.6
                       a1.2 1.2 0 0 0 1.2 -1.2 V4.6 a1.2 1.2 0 0 0 -1.2 -1.2 H10.3"
                     fill="none" stroke="{c}" stroke-width="1.15" stroke-linecap="round"
                     stroke-linejoin="round"/>"#
        ),
        // Four corner marks around lines of text: select all.
        SidebarIcon::SelectAll => format!(
            r#"<path d="M2.8 5.4 V3.8 a1 1 0 0 1 1 -1 H5.4 M10.6 2.8 H12.2 a1 1 0 0 1 1 1 V5.4
                       M13.2 10.6 V12.2 a1 1 0 0 1 -1 1 H10.6 M5.4 13.2 H3.8 a1 1 0 0 1 -1 -1 V10.6
                       M5.6 6.4 H10.4 M5.6 9.6 H9.2"
                     fill="none" stroke="{c}" stroke-width="1.15" stroke-linecap="round"
                     stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Trash => format!(
            r#"<path d="M2.8 4.3 H13.2" stroke="{c}" stroke-width="1.15" stroke-linecap="round"/>
               <path d="M6.2 4.3 V2.9 a0.7 0.7 0 0 1 0.7 -0.7 H9.1 a0.7 0.7 0 0 1 0.7 0.7 V4.3"
                     fill="none" stroke="{c}" stroke-width="1.15"/>
               <path d="M4 4.3 L4.7 12.6 a1 1 0 0 0 1 0.9 H10.3 a1 1 0 0 0 1 -0.9 L12 4.3"
                     fill="none" stroke="{c}" stroke-width="1.15" stroke-linejoin="round"/>
               <path d="M6.7 6.8 V11 M9.3 6.8 V11" stroke="{c}" stroke-width="1.1"
                     stroke-linecap="round"/>"#
        ),
        SidebarIcon::Ellipsis => format!(
            r#"<circle cx="3.5" cy="8" r="1.3" fill="{c}"/>
               <circle cx="8" cy="8" r="1.3" fill="{c}"/>
               <circle cx="12.5" cy="8" r="1.3" fill="{c}"/>"#
        ),
        SidebarIcon::ArrowUpRight => format!(
            r#"<path d="M4.5 11.5 L11.5 4.5 M5.8 4.5 H11.5 V10.2" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::NewWindow => format!(
            r#"<rect x="5" y="2" width="9" height="8.5" rx="1.4" fill="none" stroke="{c}"
                     stroke-width="1.15"/>
               <path d="M5 4.7 H14 M3 5.5 A1.4 1.4 0 0 0 2 6.85 V12.5 A1.4 1.4 0 0 0 3.4 13.9
                        H9.6 A1.4 1.4 0 0 0 11 12.5" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linecap="round"/>"#
        ),
        // A cog round a hub: one outline, six flat-topped teeth on the rim
        // (tips on r6.9, roots on r4.9). Separate spokes on a ring read as a
        // ship's wheel at 16px. Settings.
        SidebarIcon::Gear => format!(
            r#"<path d="M6.4 3.37 L6.57 1.25 A6.9 6.9 0 0 1 9.43 1.25 L9.6 3.37
                       A4.9 4.9 0 0 1 11.21 4.3 L13.13 3.38 A6.9 6.9 0 0 1 14.56 5.87
                       L12.81 7.07 A4.9 4.9 0 0 1 12.81 8.93 L14.56 10.13
                       A6.9 6.9 0 0 1 13.13 12.62 L11.21 11.7 A4.9 4.9 0 0 1 9.6 12.63
                       L9.43 14.75 A6.9 6.9 0 0 1 6.57 14.75 L6.4 12.63
                       A4.9 4.9 0 0 1 4.79 11.7 L2.87 12.62 A6.9 6.9 0 0 1 1.44 10.13
                       L3.19 8.93 A4.9 4.9 0 0 1 3.19 7.07 L1.44 5.87
                       A6.9 6.9 0 0 1 2.87 3.38 L4.79 4.3 A4.9 4.9 0 0 1 6.4 3.37 Z"
                     fill="none" stroke="{c}" stroke-width="1.15" stroke-linejoin="round"/>
               <circle cx="8" cy="8" r="1.9" fill="none" stroke="{c}" stroke-width="1.15"/>"#
        ),
        // A painter's palette with its thumb notch and three dabs of paint:
        // how Perch looks.
        SidebarIcon::Palette => format!(
            r#"<path d="M8 2 A6 6 0 1 0 8 14 C9.1 14 9.5 13.2 9.1 12.4 C8.6 11.4 9.2 10.4 10.4 10.4
                       H11.8 A2.2 2.2 0 0 0 14 8.2 C14 4.7 11.3 2 8 2 Z" fill="none"
                     stroke="{c}" stroke-width="1.15" stroke-linejoin="round"/>
               <circle cx="5" cy="7.6" r="1" fill="{c}"/>
               <circle cx="7.2" cy="4.9" r="1" fill="{c}"/>
               <circle cx="10.4" cy="5.4" r="1" fill="{c}"/>"#
        ),
        // Two rack units, a light on each: a server, as a language
        // server is.
        SidebarIcon::Server => format!(
            r#"<rect x="2.3" y="2.5" width="11.4" height="4.7" rx="1.3" fill="none" stroke="{c}"
                     stroke-width="1.15"/>
               <rect x="2.3" y="8.8" width="11.4" height="4.7" rx="1.3" fill="none" stroke="{c}"
                     stroke-width="1.15"/>
               <circle cx="5" cy="4.85" r="0.9" fill="{c}"/>
               <circle cx="5" cy="11.15" r="0.9" fill="{c}"/>"#
        ),
        // A keyboard: its outline, two rows of keys and the space bar.
        SidebarIcon::Keyboard => format!(
            r#"<rect x="1.6" y="3.8" width="12.8" height="8.4" rx="1.6" fill="none" stroke="{c}"
                     stroke-width="1.15"/>
               <circle cx="4.4" cy="6.4" r="0.8" fill="{c}"/>
               <circle cx="6.8" cy="6.4" r="0.8" fill="{c}"/>
               <circle cx="9.2" cy="6.4" r="0.8" fill="{c}"/>
               <circle cx="11.6" cy="6.4" r="0.8" fill="{c}"/>
               <path d="M5.4 9.6 H10.6" stroke="{c}" stroke-width="1.15"
                     stroke-linecap="round"/>"#
        ),
        // Two rules, a knob on each: the settings of a view.
        SidebarIcon::View => format!(
            r#"<path d="M2.5 5 H7.6 M12 5 H13.5 M2.5 11 H4 M8.4 11 H13.5" stroke="{c}"
                     stroke-width="1.15" stroke-linecap="round"/>
               <circle cx="9.8" cy="5" r="1.9" fill="none" stroke="{c}" stroke-width="1.15"/>
               <circle cx="6.2" cy="11" r="1.9" fill="none" stroke="{c}" stroke-width="1.15"/>"#
        ),
        SidebarIcon::Terminal => format!(
            r#"<rect x="2" y="2.8" width="12" height="10.4" rx="2" fill="none" stroke="{c}"
                     stroke-width="1.15"/>
               <path d="M4.8 6.2 L6.8 8 L4.8 9.8 M8.2 10 H11" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Unread => format!(
            r#"<path d="M1.6 8 C3 5.2 5.3 3.7 8 3.7 S13 5.2 14.4 8 C13 10.8 10.7 12.3 8 12.3
                       S3 10.8 1.6 8 Z" fill="none" stroke="{c}" stroke-width="1.15"
                     stroke-linejoin="round"/>
               <circle cx="8" cy="8" r="2" fill="none" stroke="{c}" stroke-width="1.15"/>"#
        ),
        SidebarIcon::Archive => format!(
            r#"<rect x="2" y="2.8" width="12" height="3.2" rx="1" fill="none" stroke="{c}"
                     stroke-width="1.15"/>
               <path d="M3.2 6 V12 a1.2 1.2 0 0 0 1.2 1.2 H11.6 a1.2 1.2 0 0 0 1.2 -1.2 V6
                       M6.5 8.6 H9.5" fill="none" stroke="{c}" stroke-width="1.15"
                     stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::BellOff => format!(
            r#"<path d="M4.2 10.8 V7.2 a3.8 3.8 0 0 1 6.4 -2.8 M11.8 7.2 V10.8 L12.8 11.8 H5"
                     fill="none" stroke="{c}" stroke-width="1.15" stroke-linecap="round"
                     stroke-linejoin="round"/>
               <path d="M6.6 13.6 H9.4 M2.5 13.5 L13.5 2.5" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linecap="round"/>"#
        ),
        SidebarIcon::Inbox => format!(
            r#"<path d="M2 8.6 L3.8 3.6 a1 1 0 0 1 0.9 -0.6 H11.3 a1 1 0 0 1 0.9 0.6 L14 8.6 V12
                       a1 1 0 0 1 -1 1 H3 a1 1 0 0 1 -1 -1 Z" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linejoin="round"/>
               <path d="M2 8.6 H5.4 L6.4 10.2 H9.6 L10.6 8.6 H14" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Clock => format!(
            r#"<circle cx="8" cy="8" r="6.2" fill="none" stroke="{c}" stroke-width="1.15"/>
               <path d="M8 4.6 V8 L10.4 9.6" fill="none" stroke="{c}" stroke-width="1.15"
                     stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Sort => format!(
            r#"<path d="M5 13 V3 M2.6 5.4 L5 3 L7.4 5.4 M11 3 V13 M8.6 10.6 L11 13 L13.4 10.6"
                     fill="none" stroke="{c}" stroke-width="1.15" stroke-linecap="round"
                     stroke-linejoin="round"/>"#
        ),
        SidebarIcon::File => format!(
            r#"<path d="M4.2 2 H9.4 L12.6 5.2 V13 a1 1 0 0 1 -1 1 H4.2 a1 1 0 0 1 -1 -1 V3 a1 1 0 0 1 1 -1 Z"
                     fill="none" stroke="{c}" stroke-width="1.15" stroke-linejoin="round"/>
               <path d="M9.2 2.2 V5.4 H12.4" fill="none" stroke="{c}" stroke-width="1.15"
                     stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Folder => format!(
            r#"<path d="M2 4.2 a1 1 0 0 1 1 -1 H6.2 L7.6 4.8 H13 a1 1 0 0 1 1 1 V12 a1 1 0 0 1 -1 1
                       H3 a1 1 0 0 1 -1 -1 Z" fill="none" stroke="{c}" stroke-width="1.15"
                     stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Plus => format!(
            r#"<path d="M8 3.2 V12.8 M3.2 8 H12.8" stroke="{c}" stroke-width="1.4"
                     stroke-linecap="round"/>"#
        ),
        SidebarIcon::Mic => format!(
            r#"<g stroke="{c}" stroke-width="1.35" fill="none" stroke-linecap="round">
               <rect x="5.6" y="1.35" width="4.8" height="8.2" rx="2.4"/>
               <path d="M3.25 7.2a4.75 4.75 0 0 0 9.5 0M8 12v2.5M5.8 14.5h4.4"/></g>"#
        ),
        SidebarIcon::Stop => format!(
            r#"<path d="M5.5 4 H10.5 A1.5 1.5 0 0 1 12 5.5 V10.5 A1.5 1.5 0 0 1 10.5 12 H5.5
                       A1.5 1.5 0 0 1 4 10.5 V5.5 A1.5 1.5 0 0 1 5.5 4 Z" fill="{c}"/>"#
        ),
        SidebarIcon::Play => format!(
            r#"<path d="M5 4.2 Q5 3 6.1 3.6 L12.5 7.3 Q13.7 8 12.5 8.7 L6.1 12.4 Q5 13 5 11.8 Z"
                     fill="{c}"/>"#
        ),
        SidebarIcon::Agents => format!(
            r#"<path d="{AGENT_SPARKLE}" fill="none" stroke="{c}" stroke-width="{AGENT_STROKE}"
                     stroke-linejoin="round"/>
               <path d="M12.2 1.6 C12.4 3 13 3.6 14.4 3.8 C13 4 12.4 4.6 12.2 6
                       C12 4.6 11.4 4 10 3.8 C11.4 3.6 12 3 12.2 1.6 Z" fill="{c}"/>"#
        ),
        // OpenCode's 4:5 mark, centred in the menu's square (https://opencode.ai/brand).
        SidebarIcon::Agent(perch_agent::Backend::OpenCode) => format!(
            r#"<path d="M5 6.5H11V12.5H5Z" fill="{c}" fill-opacity=".2"/>
               <path d="M2 .5H14V15.5H2Z M5 3.5V12.5H11V3.5Z" fill="{c}"/>"#
        ),
        SidebarIcon::Agent(backend) => return agent_avatar_icon(Some(backend), color),
        SidebarIcon::GitHub => {
            return include_str!("../../../website/img/github.svg")
                .replace("<path ", &format!(r#"<path fill="{c}" "#));
        }
        // A dial's 240° arc with its needle past the middle. The hub sits
        // low so the drawing's box, caps included, is centred on 8,8.
        SidebarIcon::Gauge => format!(
            r#"<path d="M2.98 12.35 A5.8 5.8 0 1 1 13.02 12.35" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linecap="round"/>
               <path d="M8 9.45 L10.5 6.95" fill="none" stroke="{c}" stroke-width="1.15"
                     stroke-linecap="round"/>
               <circle cx="8" cy="9.45" r="1.3" fill="{c}"/>"#
        ),
        SidebarIcon::BarChart => format!(
            r#"<path d="M3 13 V3 M8 13 V8 M13 13 V5" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linecap="round"/>"#
        ),
        // A bug with antennae, six legs, and a split shell.
        SidebarIcon::Feedback => format!(
            r#"<path d="M5.5 5 V4.5 A2.5 2.5 0 0 1 10.5 4.5 V5
                       M6.2 2.8 L4.8 1.5 M9.8 2.8 L11.2 1.5
                       M4.5 6 L2.5 4.5 M4.5 9 H1.5 M4.5 11.5 L2.5 13
                       M11.5 6 L13.5 4.5 M11.5 9 H14.5 M11.5 11.5 L13.5 13"
                     fill="none" stroke="{c}" stroke-width="1.15" stroke-linecap="round"
                     stroke-linejoin="round"/>
               <path d="M4.5 5 H11.5 V10.5 A3.5 3.5 0 0 1 4.5 10.5 Z M8 5 V14"
                     fill="none" stroke="{c}" stroke-width="1.15" stroke-linecap="round"
                     stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Thread => format!(
            r#"<path d="M2.4 3.4 h11.2 v7.1 h-5.5 l-3.1 2.6 v-2.6 h-2.6 z" fill="{c}"
                     stroke="{c}" stroke-width="1.2" stroke-linejoin="round"/>"#
        ),
        // The same shape, hollow: a comment from GitHub, not a thread of
        // the reader's own.
        SidebarIcon::ThreadHollow => format!(
            r#"<path d="M2.4 3.4 h11.2 v7.1 h-5.5 l-3.1 2.6 v-2.6 h-2.6 z" fill="none"
                     stroke="{c}" stroke-width="1.1" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Pin => format!(
            r#"<path d="M6 2.5 H10 L9.3 6.2 L11.6 8.6 V9.6 H8.6 V13.8 L8 14.4 L7.4 13.8 V9.6 H4.4 V8.6
                       L6.7 6.2 Z" fill="none" stroke="{c}" stroke-width="1.1" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Pinned => format!(
            r#"<path d="M6 2.5 H10 L9.3 6.2 L11.6 8.6 V9.6 H8.6 V13.8 L8 14.4 L7.4 13.8 V9.6 H4.4 V8.6
                       L6.7 6.2 Z" fill="{c}" stroke="{c}" stroke-width="1.1" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Filter => format!(
            r#"<path d="M2.5 4 H13.5 M4.5 8 H11.5 M6.5 12 H9.5" stroke="{c}" stroke-width="1.25"
                     stroke-linecap="round"/>"#
        ),
        SidebarIcon::Warning => format!(
            r#"<path d="M8 2.2 L14.6 13.4 H1.4 Z" fill="none" stroke="{c}" stroke-width="1.15"
                     stroke-linejoin="round"/>
               <path d="M8 6.2 V9.3" stroke="{c}" stroke-width="1.2" stroke-linecap="round"/>
               <circle cx="8" cy="11.3" r="0.95" fill="{c}"/>"#
        ),
        // A circle with an i in it: a note alert.
        SidebarIcon::Note => format!(
            r#"<circle cx="8" cy="8" r="6.3" fill="none" stroke="{c}" stroke-width="1.15"/>
               <path d="M8 7.2 V11.2" stroke="{c}" stroke-width="1.2" stroke-linecap="round"/>
               <circle cx="8" cy="4.9" r="0.95" fill="{c}"/>"#
        ),
        // A bulb on a stem: a tip alert.
        SidebarIcon::Tip => format!(
            r#"<path d="M5.2 9.6 a4 4 0 1 1 5.6 0 L10.2 10.6 V11.6 H5.8 V10.6 Z" fill="none"
                     stroke="{c}" stroke-width="1.15" stroke-linejoin="round"/>
               <path d="M6.4 13.6 H9.6" stroke="{c}" stroke-width="1.15" stroke-linecap="round"/>"#
        ),
        // A speech bubble with a mark in it: an important alert.
        SidebarIcon::Important => format!(
            r#"<path d="M2.4 2.6 h11.2 v8.2 h-4.6 l-3.1 2.8 v-2.8 h-3.5 z" fill="none"
                     stroke="{c}" stroke-width="1.15" stroke-linejoin="round"/>
               <path d="M8 4.8 V7.4" stroke="{c}" stroke-width="1.2" stroke-linecap="round"/>
               <circle cx="8" cy="9.2" r="0.95" fill="{c}"/>"#
        ),
        // An octagon with a mark in it: a caution alert.
        SidebarIcon::Caution => format!(
            r#"<path d="M5.5 1.8 H10.5 L14.2 5.5 V10.5 L10.5 14.2 H5.5 L1.8 10.5 V5.5 Z" fill="none"
                     stroke="{c}" stroke-width="1.15" stroke-linejoin="round"/>
               <path d="M8 4.8 V8.4" stroke="{c}" stroke-width="1.2" stroke-linecap="round"/>
               <circle cx="8" cy="10.9" r="0.95" fill="{c}"/>"#
        ),
        // An empty circle: a job not started yet, as GitHub draws one.
        SidebarIcon::Waiting => format!(
            r#"<circle cx="8" cy="8" r="6.3" fill="none" stroke="{c}" stroke-width="1.2"/>"#
        ),
        // A circle with a slash through it: a run that was called off, as
        // GitHub draws a skipped check.
        SidebarIcon::Skip => format!(
            r#"<circle cx="8" cy="8" r="6.3" fill="none" stroke="{c}" stroke-width="1.2"/>
               <path d="M3.9 12.1 L12.1 3.9" stroke="{c}" stroke-width="1.2" stroke-linecap="round"/>"#
        ),
        // Two links of a chain, on the diagonal: a permalink.
        SidebarIcon::Link => format!(
            r#"<path d="M6.3 5.5 L8.4 3.4 a3 3 0 0 1 4.2 4.2 L10.5 9.7" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/>
               <path d="M9.7 10.5 L7.6 12.6 a3 3 0 0 1 -4.2 -4.2 L5.5 6.3" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/>
               <path d="M6.2 9.8 L9.8 6.2" stroke="{c}" stroke-width="1.2" stroke-linecap="round"/>"#
        ),
        // A page with a plus and a minus on it: a review that asked for
        // changes.
        SidebarIcon::ChangesRequested => format!(
            r#"<path d="M3.8 2.4 H9.6 L12.2 5 V13.6 H3.8 Z" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linejoin="round"/>
               <path d="M8 5.6 V8.4 M6.6 7 H9.4" stroke="{c}" stroke-width="1.1" stroke-linecap="round"/>
               <path d="M6.6 10.9 H9.4" stroke="{c}" stroke-width="1.1" stroke-linecap="round"/>"#
        ),
        // A signpost: a milestone.
        SidebarIcon::Milestone => format!(
            r#"<path d="M2.4 4.4 H11.2 L13.8 7 L11.2 9.6 H2.4 Z" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linejoin="round"/>
               <path d="M6.6 2 V4.4 M6.6 9.6 V14" stroke="{c}" stroke-width="1.15" stroke-linecap="round"/>"#
        ),
        // The two layouts are the same frame, cut across or cut down.
        SidebarIcon::Stacked => format!(
            r#"<path d="M3.7 2.7 H12.3 a1.5 1.5 0 0 1 1.5 1.5 V11.8 a1.5 1.5 0 0 1 -1.5 1.5 H3.7
                       a1.5 1.5 0 0 1 -1.5 -1.5 V4.2 a1.5 1.5 0 0 1 1.5 -1.5 Z" fill="none"
                     stroke="{c}" stroke-width="1.15"/>
               <path d="M2.2 8 H13.8" stroke="{c}" stroke-width="1.15"/>"#
        ),
        SidebarIcon::Split => format!(
            r#"<path d="M3.7 2.7 H12.3 a1.5 1.5 0 0 1 1.5 1.5 V11.8 a1.5 1.5 0 0 1 -1.5 1.5 H3.7
                       a1.5 1.5 0 0 1 -1.5 -1.5 V4.2 a1.5 1.5 0 0 1 1.5 -1.5 Z" fill="none"
                     stroke="{c}" stroke-width="1.15"/>
               <path d="M8 2.7 V13.3" stroke="{c}" stroke-width="1.15"/>"#
        ),
        // Two angle brackets, as github.com's code glyph: the markup
        // behind a picture.
        SidebarIcon::Source => format!(
            r#"<path d="M5.6 4.4 L2.2 8 L5.6 11.6 M10.4 4.4 L13.8 8 L10.4 11.6" fill="none"
                     stroke="{c}" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        // A rule with a chevron pointing at it from each side: the diff
        // folded to its changes, the shape github.com folds with.
        SidebarIcon::Fold => format!(
            r#"<path d="M2.5 8 H13.5" stroke="{c}" stroke-width="1.2" stroke-linecap="round"/>
               <path d="M8 2 V5.6 M5.9 3.7 L8 5.8 L10.1 3.7" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/>
               <path d="M8 14 V10.4 M5.9 12.3 L8 10.2 L10.1 12.3" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        // A line, then one that runs to the edge and turns back under
        // itself, an arrow at its end, onto a short third: word wrap, as
        // editors draw it.
        SidebarIcon::Wrap => format!(
            r#"<path d="M2.5 4 H13.5 M2.5 12 H5.5" stroke="{c}" stroke-width="1.2" stroke-linecap="round"/>
               <path d="M2.5 8 H11.2 a2 2 0 0 1 0 4 H8.6" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round"/>
               <path d="M10.2 10.4 L8.6 12 L10.2 13.6" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        // The fold opened: the rule dotted, and the chevrons pointing away
        // from it, as github.com draws Show resolved.
        SidebarIcon::Unfold => format!(
            r#"<path d="M2.5 8 H3.7 M6.4 8 H9.6 M12.3 8 H13.5" stroke="{c}" stroke-width="1.2"
                     stroke-linecap="round"/>
               <path d="M8 5.6 V2.2 M5.9 4.1 L8 2 L10.1 4.1" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/>
               <path d="M8 10.4 V13.8 M5.9 11.9 L8 14 L10.1 11.9" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        // github.com's expanders in a diff's hunk rows: a dotted rule for
        // the code already shown, and an arrow away from it, stem and a
        // solid head, for the way the code grows. The dots are squares of
        // their own, since vger draws a dashed stroke solid, and the dots
        // and the stem sit on whole pixels, so a 1x screen draws them
        // sharp.
        SidebarIcon::ExpandDown => format!(
            r#"{}<path d="M8 6.5 V10.5" stroke="{c}" stroke-width="2"/>
               <path d="M4 10 H12 L8 14 Z" fill="{c}"/>"#,
            expander_dots(&c, 3.0)
        ),
        SidebarIcon::ExpandUp => format!(
            r#"{}<path d="M8 9.5 V5.5" stroke="{c}" stroke-width="2"/>
               <path d="M4 6 H12 L8 2 Z" fill="{c}"/>"#,
            expander_dots(&c, 11.0)
        ),
        SidebarIcon::ExpandAll => format!(
            r#"{}<path d="M8 6 V4 M8 10 V12" stroke="{c}" stroke-width="2"/>
               <path d="M4.5 4.5 H11.5 L8 1 Z M4.5 11.5 H11.5 L8 15 Z" fill="{c}"/>"#,
            expander_dots(&c, 7.0)
        ),
        // A frame with a rule down its left third: the drawer, as Codex and
        // the system draw the sidebar toggle.
        SidebarIcon::Drawer => format!(
            r#"<path d="M3.7 2.7 H12.3 a1.5 1.5 0 0 1 1.5 1.5 V11.8 a1.5 1.5 0 0 1 -1.5 1.5 H3.7
                       a1.5 1.5 0 0 1 -1.5 -1.5 V4.2 a1.5 1.5 0 0 1 1.5 -1.5 Z" fill="none"
                     stroke="{c}" stroke-width="1.15"/>
               <path d="M6.3 2.7 V13.3" stroke="{c}" stroke-width="1.15"/>"#
        ),
        SidebarIcon::Back => format!(
            r#"<path d="M13 8 H3.4 M7.2 4.2 L3.4 8 L7.2 11.8" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Forward => format!(
            r#"<path d="M3 8 H12.6 M8.8 4.2 L12.6 8 L8.8 11.8" fill="none" stroke="{c}"
                     stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        // A box with an arrow leaving its top right corner: open elsewhere.
        SidebarIcon::External => format!(
            r#"<path d="M7 3.5 H4.2 a1.5 1.5 0 0 0 -1.5 1.5 V11.8 a1.5 1.5 0 0 0 1.5 1.5 H10.5
                       a1.5 1.5 0 0 0 1.5 -1.5 V9" fill="none" stroke="{c}" stroke-width="1.15"
                     stroke-linecap="round" stroke-linejoin="round"/>
               <path d="M9.4 2.5 H13.5 V6.6 M13.5 2.5 L7.6 8.4" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Person => format!(
            r#"<circle cx="8" cy="5.3" r="2.7" fill="none" stroke="{c}" stroke-width="1.15"/>
               <path d="M2.8 13.6 C2.8 10.6 5.1 9.1 8 9.1 S13.2 10.6 13.2 13.6" fill="none"
                     stroke="{c}" stroke-width="1.15" stroke-linecap="round"/>"#
        ),
        SidebarIcon::Organization => format!(
            r#"<path d="M2.8 13.8 V2.6 H9.6 V13.8 M9.6 6.6 H13.2 V13.8 M1.8 13.8 H14.2" fill="none"
                     stroke="{c}" stroke-width="1.15" stroke-linecap="round" stroke-linejoin="round"/>
               <path d="M5.2 5.3 H7.2 M5.2 7.9 H7.2 M5.2 10.5 H7.2" stroke="{c}" stroke-width="1.15"
                     stroke-linecap="round"/>"#
        ),
        SidebarIcon::Location => format!(
            r#"<path d="M8 14.2 C8 14.2 3.4 10 3.4 6.4 A4.6 4.6 0 0 1 12.6 6.4 C12.6 10 8 14.2 8 14.2 Z"
                     fill="none" stroke="{c}" stroke-width="1.15" stroke-linejoin="round"/>
               <circle cx="8" cy="6.4" r="1.6" fill="none" stroke="{c}" stroke-width="1.1"/>"#
        ),
        SidebarIcon::Image => format!(
            r#"<g fill="none" stroke="{c}" stroke-width="1.2" stroke-linejoin="round">
               <rect x="1.6" y="2.5" width="12.8" height="11" rx="2"/>
               <path d="M1.9 11.5 5 8.4 7.3 10.7 10.9 7.1 14.4 10.6"/></g>
               <circle cx="5.5" cy="5.9" r="1.15" fill="{c}"/>"#
        ),
        SidebarIcon::Shield => format!(
            r#"<path d="M8 1.8 L13 3.7 V7.6 C13 10.7 10.9 13 8 14.2 C5.1 13 3 10.7 3 7.6 V3.7 Z"
                     fill="none" stroke="{c}" stroke-width="1.15" stroke-linejoin="round"/>"#
        ),
        SidebarIcon::Coins => format!(
            r#"<ellipse cx="8" cy="4.3" rx="5" ry="2" fill="none" stroke="{c}" stroke-width="1.1"/>
               <path d="M3 4.3 V11.7 C3 12.8 5.2 13.7 8 13.7 S13 12.8 13 11.7 V4.3
                        M3 8 C3 9.1 5.2 10 8 10 S13 9.1 13 8" fill="none" stroke="{c}"
                     stroke-width="1.1"/>"#
        ),
        SidebarIcon::Tag => format!(
            r#"<path d="M2.2 2.2 H7.6 L13.8 8.4 L8.4 13.8 L2.2 7.6 Z" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linejoin="round"/>
               <circle cx="5.4" cy="5.4" r="1.1" fill="{c}"/>"#
        ),
        // A face: leave a reaction.
        SidebarIcon::Smiley => format!(
            r#"<circle cx="8" cy="8" r="6.3" fill="none" stroke="{c}" stroke-width="1.15"/>
               <circle cx="5.7" cy="6.3" r="0.95" fill="{c}"/>
               <circle cx="10.3" cy="6.3" r="0.95" fill="{c}"/>
               <path d="M5.1 9.5 C5.7 11 6.9 11.7 8 11.7 C9.1 11.7 10.3 11 10.9 9.5" fill="none"
                     stroke="{c}" stroke-width="1.15" stroke-linecap="round"/>"#
        ),
        SidebarIcon::PullRequest => pull_request_body(&c),
        SidebarIcon::Issue => issue_body(&c),
        // GitHub's merge glyph: a line between two commits, and a third
        // off to the side joining it.
        SidebarIcon::Merge => format!(
            r#"<circle cx="4.5" cy="3.6" r="1.7" fill="none" stroke="{c}" stroke-width="1.15"/>
               <circle cx="4.5" cy="12.4" r="1.7" fill="none" stroke="{c}" stroke-width="1.15"/>
               <circle cx="11.6" cy="8.6" r="1.7" fill="none" stroke="{c}" stroke-width="1.15"/>
               <path d="M4.5 5.3 V10.7 M4.5 5.3 C4.5 7.6 6.6 8.6 9.9 8.6" fill="none"
                     stroke="{c}" stroke-width="1.15" stroke-linecap="round"/>"#
        ),
        SidebarIcon::Repository => format!(
            r#"<path d="M4.6 1.9 H13 V11.6 H4.8 a1.6 1.6 0 0 0 0 3.2 H13 M3.2 13.2 V3.3
                       A1.4 1.4 0 0 1 4.6 1.9 M13 11.6 V14.8" fill="none" stroke="{c}"
                     stroke-width="1.15" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
    };
    svg16(&body)
}

/// The dotted rule of an expander glyph: five two-pixel dots across the
/// glyph with a pixel between, their tops at `top`.
fn expander_dots(c: &str, top: f64) -> String {
    [1.0, 4.0, 7.0, 10.0, 13.0]
        .iter()
        .map(|x| format!(r#"<rect x="{x}" y="{top}" width="2" height="2" rx="0.5" fill="{c}"/>"#))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SidebarIcon {
    Bookmark,
    Check,
    Undo,
    Comment,
    ChevronRight,
    ChevronDown,
    ChevronUp,
    Close,
    Search,
    MatchCase,
    WholeWord,
    Regex,
    Upload,
    Download,
    Refresh,
    Warning,
    /// A branch forking off a line: the worktrees section.
    Branch,
    Trash,
    /// Three dots: more actions.
    Ellipsis,
    Folder,
    Plus,
    /// A filled square: stop.
    Stop,
    Play,
    Mic,
    /// Two sparkles: app-wide agent activity.
    Agents,
    /// The CLI's mark in the model picker.
    Agent(perch_agent::Backend),
    GitHub,
    /// A dial with its needle: how much of a plan's limits is used.
    Gauge,
    /// Three vertical bars: usage statistics.
    BarChart,
    /// A speech bubble with a dot: a thread anchored here.
    Thread,
    /// A pushpin drawn hollow: Pin, on a row that isn't.
    Pin,
    /// The same pushpin, filled: a row that is pinned.
    Pinned,
    /// Three lines of decreasing length: the filter menu.
    Filter,
    /// Two links of a chain: a permalink.
    Link,
    /// A speech bubble drawn hollow: a review comment from GitHub.
    ThreadHollow,
    /// A page with a plus and a minus: a review that requested changes.
    ChangesRequested,
    /// A signpost: a milestone.
    Milestone,
    /// A frame cut across: the head with the removed lines spliced in.
    Stacked,
    /// A frame cut down: base beside head.
    Split,
    /// A rule with a chevron pointing at it from above and below: a diff
    /// folded to its changes.
    Fold,
    /// The same rule dotted, with the chevrons pointing away from it:
    /// something folded, to open.
    Unfold,
    /// A line turning back under itself: long lines wrapped.
    Wrap,
    /// A dotted rule with an arrow down from it: a divider's Down, which
    /// grows the code above it into the hidden lines.
    ExpandDown,
    /// A dotted rule with an arrow up to it: a divider's Up, which grows
    /// the code below it into the hidden lines.
    ExpandUp,
    /// A dotted rule with arrows up and down from it: a divider's All,
    /// which opens every hidden line.
    ExpandAll,
    /// A frame with a rule down its left third: the drawer toggle.
    Drawer,
    /// Arrows left and right: Back and Forward.
    Back,
    Forward,
    /// A box with an arrow leaving it: open on GitHub.
    External,
    /// A head and shoulders: the reviewers and the assignees.
    Person,
    /// A luggage tag: the labels.
    Tag,
    /// A building and its annex: where someone works.
    Organization,
    /// A map's pin: where someone is.
    Location,
    /// A framed landscape for pictures in Markdown.
    Image,
    /// A shield: what an agent run may do.
    Shield,
    /// A stack of coins: what an agent run used.
    Coins,
    /// The pull request glyph in the caller's colour, for a row's name
    /// rather than a state.
    PullRequest,
    /// The issue glyph in the caller's colour, for a row's name rather
    /// than a state.
    Issue,
    /// A book: a repository, for a branch's Repository row.
    Repository,
    /// A circle with an i in it: a note alert.
    Note,
    /// A bulb on a stem: a tip alert.
    Tip,
    /// A speech bubble with a mark in it: an important alert.
    Important,
    /// An octagon with a mark in it: a caution alert.
    Caution,
    /// A circle with a slash through it: a run that was cancelled.
    Skip,
    /// An empty circle: a check that has not started.
    Waiting,
    /// A face: leave a reaction.
    Smiley,
    /// Two angle brackets: a file's markup, for the tile that shows a
    /// picture's source.
    Source,
    /// A pencil at a slant: edit.
    Pencil,
    /// Two pages, one behind the other: copy.
    Copy,
    /// Scissors: cut.
    Cut,
    /// A clipboard: paste.
    Paste,
    /// Four corner marks around lines of text: select all.
    SelectAll,
    /// An arrow curling back: a reply.
    Reply,
    /// A cross in a ring: empty the search box.
    Clear,
    /// An H, a B and an I: a heading, bold and italics.
    Heading,
    Bold,
    Italic,
    /// Lines behind a rule: a quote.
    Quote,
    /// Lines with a 1 and a 2, with dots, and with boxes: the three lists.
    NumberedList,
    BulletList,
    TaskList,
    /// A page with a plus over a minus: suggest a change.
    Suggest,
    /// An arrow up and to the right: open somewhere else.
    ArrowUpRight,
    /// Two overlapping windows.
    NewWindow,
    /// Two sliders: the menu of how a file is shown.
    View,
    /// A prompt and a cursor in a window: a terminal.
    Terminal,
    /// An eye: mark unread, to look at again.
    Unread,
    /// A box with a lid: put a worktree away.
    Archive,
    /// A bell struck through: stop hearing about it.
    BellOff,
    /// A tray: the inbox.
    Inbox,
    /// Arrows up and down: the order.
    Sort,
    /// A clock face: snooze.
    Clock,
    /// A page with its corner turned down: a file an agent read.
    File,
    /// A bug: send feedback, a bug or an idea.
    Feedback,
    /// A branch joining a line: whether a pull request merges cleanly.
    Merge,
    /// A cog: Settings, and its General section.
    Gear,
    /// A painter's palette: Settings' Appearance section.
    Palette,
    /// Two rack units: Settings' Language servers section.
    Server,
    /// A keyboard's outline, its keys and space bar: Settings' Keyboard
    /// shortcuts section.
    Keyboard,
}

impl SidebarIcon {
    /// The forge's mark in menus when Perch carries one.
    pub const fn forge(kind: ForgeKind) -> Option<Self> {
        match kind {
            ForgeKind::GitHub => Some(Self::GitHub),
            ForgeKind::GitLab
            | ForgeKind::BitbucketCloud
            | ForgeKind::BitbucketDataCenter
            | ForgeKind::Local => None,
        }
    }

    /// Every glyph, so a test can check them all and a new one cannot be
    /// added without being drawn.
    #[cfg(test)]
    pub const ALL: [SidebarIcon; 102] = [
        SidebarIcon::Gear,
        SidebarIcon::Palette,
        SidebarIcon::Server,
        SidebarIcon::Keyboard,
        SidebarIcon::View,
        SidebarIcon::Shield,
        SidebarIcon::Coins,
        SidebarIcon::Merge,
        SidebarIcon::Organization,
        SidebarIcon::Location,
        SidebarIcon::Image,
        SidebarIcon::Feedback,
        SidebarIcon::Waiting,
        SidebarIcon::File,
        SidebarIcon::Clock,
        SidebarIcon::ArrowUpRight,
        SidebarIcon::NewWindow,
        SidebarIcon::Terminal,
        SidebarIcon::Unread,
        SidebarIcon::Archive,
        SidebarIcon::BellOff,
        SidebarIcon::Inbox,
        SidebarIcon::Sort,
        SidebarIcon::Suggest,
        SidebarIcon::Heading,
        SidebarIcon::Bold,
        SidebarIcon::Italic,
        SidebarIcon::Quote,
        SidebarIcon::NumberedList,
        SidebarIcon::BulletList,
        SidebarIcon::TaskList,
        SidebarIcon::Clear,
        SidebarIcon::Unfold,
        SidebarIcon::Wrap,
        SidebarIcon::ExpandDown,
        SidebarIcon::ExpandUp,
        SidebarIcon::ExpandAll,
        SidebarIcon::Copy,
        SidebarIcon::Cut,
        SidebarIcon::Paste,
        SidebarIcon::SelectAll,
        SidebarIcon::Reply,
        SidebarIcon::Pencil,
        SidebarIcon::Source,
        SidebarIcon::Smiley,
        SidebarIcon::Skip,
        SidebarIcon::Person,
        SidebarIcon::Tag,
        SidebarIcon::PullRequest,
        SidebarIcon::Issue,
        SidebarIcon::Repository,
        SidebarIcon::Note,
        SidebarIcon::Tip,
        SidebarIcon::Important,
        SidebarIcon::Caution,
        SidebarIcon::Drawer,
        SidebarIcon::Back,
        SidebarIcon::Forward,
        SidebarIcon::External,
        SidebarIcon::Link,
        SidebarIcon::ThreadHollow,
        SidebarIcon::ChangesRequested,
        SidebarIcon::Milestone,
        SidebarIcon::Stacked,
        SidebarIcon::Split,
        SidebarIcon::Fold,
        SidebarIcon::Pin,
        SidebarIcon::Pinned,
        SidebarIcon::Filter,
        SidebarIcon::Plus,
        SidebarIcon::Stop,
        SidebarIcon::Play,
        SidebarIcon::Mic,
        SidebarIcon::Agents,
        SidebarIcon::Agent(perch_agent::Backend::ClaudeCode),
        SidebarIcon::Agent(perch_agent::Backend::Codex),
        SidebarIcon::Agent(perch_agent::Backend::Gemini),
        SidebarIcon::Agent(perch_agent::Backend::OpenCode),
        SidebarIcon::GitHub,
        SidebarIcon::Gauge,
        SidebarIcon::BarChart,
        SidebarIcon::Thread,
        SidebarIcon::Branch,
        SidebarIcon::Trash,
        SidebarIcon::Ellipsis,
        SidebarIcon::Folder,
        SidebarIcon::Bookmark,
        SidebarIcon::Check,
        SidebarIcon::Undo,
        SidebarIcon::Comment,
        SidebarIcon::ChevronRight,
        SidebarIcon::ChevronDown,
        SidebarIcon::ChevronUp,
        SidebarIcon::Close,
        SidebarIcon::Search,
        SidebarIcon::MatchCase,
        SidebarIcon::WholeWord,
        SidebarIcon::Regex,
        SidebarIcon::Upload,
        SidebarIcon::Download,
        SidebarIcon::Refresh,
        SidebarIcon::Warning,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_state_produces_a_well_formed_icon() {
        for s in [
            SubjectState::IssueOpen,
            SubjectState::IssueClosed,
            SubjectState::IssueNotPlanned,
            SubjectState::PrOpen,
            SubjectState::PrDraft,
            SubjectState::PrMerged,
            SubjectState::PrClosed,
        ] {
            let svg = state_icon(s);
            assert!(svg.starts_with("<svg"), "{s:?}");
            assert!(svg.ends_with("</svg>"), "{s:?}");
            assert!(svg.contains("viewBox=\"0 0 16 16\""), "{s:?}");
        }
    }

    #[test]
    fn draft_and_open_prs_differ_only_in_colour() {
        // Same geometry, different tint, which is how GitHub distinguishes them.
        let open = state_icon(SubjectState::PrOpen);
        let draft = state_icon(SubjectState::PrDraft);
        assert_ne!(open, draft);
        assert_eq!(
            open.replace(&hex(theme::open()), "X"),
            draft.replace(&hex(theme::draft()), "X")
        );
    }

    #[test]
    fn every_sidebar_glyph_is_drawn() {
        use floem_renderer::usvg;

        for icon in SidebarIcon::ALL {
            let svg = sidebar_icon(icon, theme::fg());
            let tree = usvg::Tree::from_str(&svg, &usvg::Options::default())
                .unwrap_or_else(|err| panic!("{icon:?}: {err}"));
            assert_eq!(tree.size().width(), 16.0, "{icon:?}");
            assert_eq!(tree.size().height(), 16.0, "{icon:?}");
            assert!(!tree.root().children().is_empty(), "{icon:?}");
        }
    }

    #[test]
    fn the_sidebar_icon_list_is_complete() {
        // A duplicate here would mean a variant was added to the list twice
        // and another left out, which the length check alone would not catch.
        let mut seen = std::collections::HashSet::new();
        for icon in SidebarIcon::ALL {
            assert!(seen.insert(format!("{icon:?}")), "{icon:?} listed twice");
        }
    }

    #[test]
    fn colours_render_as_six_digit_hex() {
        assert_eq!(hex(Color::from_rgb8(0x09, 0x69, 0xda)), "#0969da");
    }

    #[test]
    fn agent_avatar_uses_provider_marks_and_falls_back_to_generic_sparkles() {
        use perch_agent::Backend;
        let color = theme::fg_muted();
        let claude = agent_logo(Backend::ClaudeCode, color).expect("Claude mark");
        let codex = agent_logo(Backend::Codex, color).expect("Codex mark");
        let gemini = agent_logo(Backend::Gemini, color).expect("Gemini mark");
        assert!(agent_logo(Backend::OpenCode, color).is_none());
        assert!(has_agent_logo(Backend::ClaudeCode));
        assert!(has_agent_logo(Backend::Codex));
        assert!(has_agent_logo(Backend::Gemini));
        assert!(!has_agent_logo(Backend::OpenCode));
        assert_ne!(claude, codex);
        assert_ne!(claude, gemini);
        assert_ne!(codex, gemini);
        for svg in [&claude, &codex, &gemini] {
            assert!(svg.starts_with("<svg"));
            assert!(svg.ends_with("</svg>"));
            assert!(svg.contains("viewBox=\"0 0 24 24\""));
            assert!(svg.contains("<path "));
        }
        assert_eq!(agent_avatar_icon(Some(Backend::ClaudeCode), color), claude);
        assert_eq!(agent_avatar_icon(Some(Backend::Codex), color), codex);
        assert_eq!(agent_avatar_icon(Some(Backend::Gemini), color), gemini);
        let fallback = sidebar_icon(SidebarIcon::Agents, color);
        assert_eq!(agent_avatar_icon(Some(Backend::OpenCode), color), fallback);
        assert_eq!(agent_avatar_icon(None, color), fallback);
    }

    #[test]
    fn forge_icon_returns_marks_perch_carries() {
        assert_eq!(
            SidebarIcon::forge(ForgeKind::GitHub),
            Some(SidebarIcon::GitHub)
        );
        assert_eq!(SidebarIcon::forge(ForgeKind::GitLab), None);
        assert_eq!(SidebarIcon::forge(ForgeKind::BitbucketCloud), None);
        assert_eq!(SidebarIcon::forge(ForgeKind::BitbucketDataCenter), None);
        assert_eq!(SidebarIcon::forge(ForgeKind::Local), None);
    }
}
