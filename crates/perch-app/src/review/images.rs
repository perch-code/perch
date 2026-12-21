//! The pictures a comment shows: a screenshot pasted into a pull request,
//! drawn in the thread as GitHub draws it rather than named by a link.
//!
//! Once the reader approves a picture or its site, the engine downloads
//! it and a worker here decodes it into pixels. The windows share a
//! cache of decoded pictures for the session.
//!
//! It is shrunk to [`MAX_SIDE`] as it is decoded. vger keeps a picture in
//! its atlas at its own size and grows the atlas, for good, to twice the
//! longest side it has seen: a retina screenshot as it came, 3000 pixels
//! and more across, would leave atlases of 6000 pixels a side behind it,
//! hundreds of megabytes of video memory, for a picture drawn in a column
//! narrower than half of that.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;
use std::sync::Arc;

use floem::context::PaintCx;
use floem::kurbo::Size;
use floem::peniko::{Blob, ImageAlphaType, ImageBrush, ImageData, ImageFormat, ImageQuality};
use floem::reactive::{Memo, RwSignal, Scope, SignalGet, SignalUpdate, SignalWith};
use floem::{Renderer, View, ViewId};
use image::imageops::FilterType;
use perch_core::config::UiConfig;
use perch_engine::review::images::Downloaded;
use resvg::{tiny_skia, usvg};

/// Maximum width or height accepted before scaling a download.
const MAX_SOURCE_SIDE: u32 = 16_384;

/// Bound the work of building a tree before we know its dimensions.
const MAX_SVG_BYTES: usize = 2 * 1024 * 1024;
const MAX_SVG_NODES: u32 = 50_000;

/// The most pixels a side of a picture keeps: a comment's column at 2x.
pub const MAX_SIDE: u32 = 1536;

/// How much of the decoded pictures the session keeps for views yet to be
/// drawn. A view already showing one holds its own, so going past this
/// only means a picture scrolled back to is downloaded again.
const KEPT_BYTES: usize = 192 * 1024 * 1024;

/// A picture ready to draw.
pub struct Decoded {
    brush: ImageBrush,
    /// The renderer's key for it, from its address.
    hash: [u8; 8],
    /// Its size as it came, in pixels: GitHub draws a picture a pixel to
    /// a point, as wide as that or the column, whichever is narrower.
    pub natural: (u32, u32),
}

impl std::fmt::Debug for Decoded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Decoded")
            .field("natural", &self.natural)
            .field("kept", &(self.brush.image.width, self.brush.image.height))
            .finish()
    }
}

impl Decoded {
    fn bytes(&self) -> usize {
        self.brush.image.data.len()
    }
}

/// One picture is another when it is the same address's.
impl PartialEq for Decoded {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash && self.natural == other.natural
    }
}

/// The bytes downloaded from `url` as a picture to draw, shrunk to
/// [`MAX_SIDE`]; `None` when they are not a picture this decodes, or one
/// too large to. Slow for a big one: off the main thread.
pub fn decode(bytes: &[u8], url: &str) -> Option<Decoded> {
    // Badge services often use URLs without a file extension.
    let (natural, pixels) = match image::guess_format(bytes) {
        Ok(format) => decode_raster(bytes, format)?,
        Err(_) => decode_svg(bytes)?,
    };
    let (width, height) = pixels.dimensions();
    let mut hasher = DefaultHasher::new();
    url.hash(&mut hasher);
    bytes.hash(&mut hasher);
    let brush = ImageBrush::new(ImageData {
        data: Blob::new(Arc::new(pixels.into_raw())),
        format: ImageFormat::Rgba8,
        alpha_type: ImageAlphaType::Alpha,
        width,
        height,
    })
    .with_quality(ImageQuality::High);
    Some(Decoded {
        brush,
        hash: hasher.finish().to_be_bytes(),
        natural,
    })
}

fn decode_raster(
    bytes: &[u8],
    format: image::ImageFormat,
) -> Option<((u32, u32), image::RgbaImage)> {
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_SIDE);
    limits.max_image_height = Some(MAX_SOURCE_SIDE);
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    let picture = reader.decode().ok()?;
    let natural = (picture.width(), picture.height());
    if natural.0 == 0 || natural.1 == 0 {
        return None;
    }
    let picture = if natural.0.max(natural.1) > MAX_SIDE {
        picture.resize(MAX_SIDE, MAX_SIDE, FilterType::CatmullRom)
    } else {
        picture
    };
    Some((natural, picture.into_rgba8()))
}

/// Keep labels sharp at 2x while using the same atlas and cache limits as photos.
fn decode_svg(bytes: &[u8]) -> Option<((u32, u32), image::RgbaImage)> {
    let tree = svg_tree(bytes, true)?;
    let size = tree.size();
    let scale = (MAX_SIDE as f32 / size.width().max(size.height())).min(2.0);
    let width = (size.width() * scale).round().max(1.0) as u32;
    let height = (size.height() * scale).round().max(1.0) as u32;
    let mut pixmap = tiny_skia::Pixmap::new(width, height)?;
    let transform = tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    // tiny-skia premultiplies alpha. The image brush expects straight RGBA.
    let mut pixels = image::RgbaImage::new(width, height);
    for (out, pixel) in pixels.pixels_mut().zip(pixmap.pixels()) {
        let p = pixel.demultiply();
        *out = image::Rgba([p.red(), p.green(), p.blue(), p.alpha()]);
    }
    Some((size.to_int_size().dimensions(), pixels))
}

/// Only the downloaded bytes may supply images. Allow a badge's inline SVG
/// logo, but no further nesting, compressed images or local file lookups.
fn svg_tree(bytes: &[u8], allow_logo: bool) -> Option<usvg::Tree> {
    if bytes.len() > MAX_SVG_BYTES {
        return None;
    }
    let markup = std::str::from_utf8(bytes).ok()?;
    let xml = usvg::roxmltree::Document::parse_with_options(
        markup,
        usvg::roxmltree::ParsingOptions {
            nodes_limit: MAX_SVG_NODES,
            ..Default::default()
        },
    )
    .ok()?;
    let mut options = super::picture::options(markup);
    options.image_href_resolver = usvg::ImageHrefResolver {
        resolve_string: Box::new(|_, _| None),
        resolve_data: Box::new(move |mime, data, _| {
            if allow_logo && mime == "image/svg+xml" {
                svg_tree(&data, false).map(usvg::ImageKind::SVG)
            } else {
                None
            }
        }),
    };
    let tree = usvg::Tree::from_xmltree(&xml, &options).ok()?;
    let size = tree.size();
    // resvg sizes a pattern tile independently of the output pixmap, so
    // even a small canvas could request an arbitrarily large allocation.
    (tree.root().has_children()
        && tree.patterns().is_empty()
        && size.width().max(size.height()) <= MAX_SOURCE_SIDE as f32)
        .then_some(tree)
}

/// Whether a picture's address is one to download: a relative one names a
/// file in a repository whose root this does not know.
pub fn fetchable(src: &str) -> bool {
    src.starts_with("https://") || src.starts_with("http://")
}

/// Match the exact site, never a suffix, path or query. A different scheme
/// or non-default port is a separate permission.
pub(super) fn origin(src: &str) -> Option<String> {
    let url = url::Url::parse(src).ok()?;
    (matches!(url.scheme(), "https" | "http")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.origin().ascii_serialization())
}

pub(crate) fn site_label(origin: &str) -> &str {
    origin.strip_prefix("https://").unwrap_or(origin)
}

pub(crate) struct Store {
    /// What the store's signal, and each decode's way back to the main
    /// thread, are made under.
    scope: Scope,
    generation: RwSignal<Option<String>>,
    pictures: RwSignal<HashMap<String, Arc<Decoded>>>,
    /// Every address asked for, so each is asked for once.
    asked: RefCell<HashSet<String>>,
    /// The addresses being decoded, so a picture every window hears of is
    /// decoded once.
    decoding: RefCell<HashSet<String>>,
    /// The pictures kept, oldest first, with what each weighs.
    kept: RefCell<VecDeque<(String, usize)>>,
}

impl Store {
    pub(crate) fn new(scope: Scope) -> Self {
        Self {
            scope,
            generation: scope.create_rw_signal(None),
            pictures: scope.create_rw_signal(HashMap::new()),
            asked: RefCell::default(),
            decoding: RefCell::default(),
            kept: RefCell::default(),
        }
    }

    /// A disconnected engine may have missed a request. Don't replay it
    /// on reconnect if the reader has since revoked that site's permission.
    pub(crate) fn permissions_changed(&self, before: &UiConfig, after: &UiConfig) {
        if before.auto_load_images == after.auto_load_images {
            return;
        }
        self.pictures.with_untracked(|pictures| {
            self.asked.borrow_mut().retain(|key| {
                let (_, src) = split_key(key);
                pictures.contains_key(key)
                    || origin(src).is_none_or(|site| {
                        before.auto_load_images.get(&site) != Some(&true)
                            || after.auto_load_images.get(&site) == Some(&true)
                    })
            });
        });
    }
}

fn with_store<T>(read: impl FnOnce(&Store) -> T) -> T {
    if let Some(store) = floem::reactive::Context::get::<std::rc::Rc<Store>>() {
        return read(&store);
    }
    // Standalone views (including headless renders) have no engine session.
    thread_local! { static STANDALONE: Store = Store::new(Scope::new()); }
    STANDALONE.with(read)
}

/// A route or its credential changed. Old bytes and pending decodes belong to
/// the previous account even when the next account serves the same URL.
pub(crate) fn media_generation(generation: Option<String>) {
    with_store(|store| {
        if store.generation.get_untracked() == generation {
            return;
        }
        store.asked.borrow_mut().clear();
        store.decoding.borrow_mut().clear();
        store.kept.borrow_mut().clear();
        store.pictures.update(|p| p.clear());
        store.generation.update(|g| *g = generation);
    });
}

/// Have the picture at `src` downloaded, unless it has been asked for or
/// cannot be.
pub fn want(src: &str) {
    if !fetchable(src) {
        return;
    }
    let key = picture_key(current_item().as_deref(), src);
    want_key(&key);
}

fn want_key(key: &str) {
    if with_store(|store| store.asked.borrow_mut().insert(key.to_owned())) {
        ask(key);
    }
}

/// Ask again for every picture asked for and not yet come: with the
/// engine on a host, one asked for while the connection was down was
/// refused, and one being downloaded as it dropped never arrives. Each is
/// asked for once in [`want`], so the views showing them would not.
pub fn ask_again() {
    let waiting: Vec<String> = with_store(|store| {
        let decoding = store.decoding.borrow();
        store.pictures.with_untracked(|pictures| {
            store
                .asked
                .borrow()
                .iter()
                .filter(|url| !pictures.contains_key(*url) && !decoding.contains(*url))
                .cloned()
                .collect()
        })
    });
    for url in waiting {
        ask(&url);
    }
}

fn current_item() -> Option<String> {
    let state = floem::reactive::Context::get::<crate::state::AppState>()?;
    state.open_item.get_untracked()
}

fn picture_key(item_id: Option<&str>, url: &str) -> String {
    match item_id {
        Some(id) => format!("{id}\0{url}"),
        None => url.to_owned(),
    }
}

fn split_key(key: &str) -> (Option<&str>, &str) {
    key.split_once('\0')
        .map_or((None, key), |(id, url)| (Some(id), url))
}

fn ask(key: &str) {
    let (item, src) = split_key(key);
    #[cfg(test)]
    ASKED.with(|asked| asked.borrow_mut().push(src.to_string()));
    crate::windows::want_picture(src, item);
}

#[cfg(test)]
thread_local! {
    static ASKED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// The addresses asked for since the last call.
#[cfg(test)]
pub(crate) fn asked() -> Vec<String> {
    ASKED.with(|asked| std::mem::take(&mut *asked.borrow_mut()))
}

/// What the engine downloaded from `url`, `None` when it could not. Each
/// window hears it; the first has it decoded on a thread of its own,
/// since a big one is slow, and put in place by [`arrived`].
pub fn received(url: String, item_id: Option<&str>, downloaded: Option<Downloaded>) {
    let url = picture_key(item_id, &url);
    let Some(Downloaded(bytes)) = downloaded else {
        arrived(url, None);
        return;
    };
    let Some(scope) = claim(&url) else {
        return;
    };
    let generation = with_store(|store| store.generation.get_untracked());
    let done = floem::ext_event::create_ext_action(
        scope,
        move |(url, decoded): (String, Option<Decoded>)| {
            if with_store(|store| store.generation.get_untracked()) == generation {
                decoded_from(url, decoded);
            }
        },
    );
    std::thread::spawn(move || {
        let decoded = decode(&bytes, &url);
        if decoded.is_none() {
            tracing::debug!(url, "picture did not decode");
        }
        done((url, decoded));
    });
}

/// The store's scope, for the decode's way back, when the picture at
/// `url` is this window's to decode: none is drawn yet and no other window
/// has started on it.
fn claim(url: &str) -> Option<Scope> {
    with_store(|store| {
        let have = store
            .pictures
            .with_untracked(|pictures| pictures.contains_key(url));
        (!have && store.decoding.borrow_mut().insert(url.to_string())).then_some(store.scope)
    })
}

/// A decode [`claim`]ed for `url` is done, `None` when the bytes were not
/// a picture.
fn decoded_from(url: String, decoded: Option<Decoded>) {
    with_store(|store| store.decoding.borrow_mut().remove(&url));
    arrived(url, decoded.map(Arc::new));
}

/// The picture at `url` decoded, `None` when it could not be downloaded
/// or decoded. One that failed is forgotten, to be asked for again the
/// next time a view shows it.
pub fn arrived(url: String, decoded: Option<Arc<Decoded>>) {
    with_store(|store| {
        let Some(decoded) = decoded else {
            let mut asked = store.asked.borrow_mut();
            asked.remove(&url);
            if store.generation.get_untracked().is_none() && !url.contains('\0') {
                // An older server answers by URL alone, even for an item request.
                asked.retain(|key| !key.split_once('\0').is_some_and(|(_, src)| src == url));
            }
            return;
        };
        if store
            .pictures
            .with_untracked(|pictures| pictures.contains_key(&url))
        {
            return;
        }
        let gone = {
            let mut kept = store.kept.borrow_mut();
            kept.push_back((url.clone(), decoded.bytes()));
            trim(&mut kept, KEPT_BYTES)
        };
        let mut asked = store.asked.borrow_mut();
        for url in &gone {
            asked.remove(url);
        }
        store.pictures.update(|pictures| {
            for url in &gone {
                pictures.remove(url);
            }
            pictures.insert(url, decoded);
        });
    });
}

/// The oldest of `kept` let go until the rest weigh `budget` or less, or
/// only the newest is left; the addresses let go.
fn trim(kept: &mut VecDeque<(String, usize)>, budget: usize) -> Vec<String> {
    let mut total: usize = kept.iter().map(|(_, bytes)| bytes).sum();
    let mut gone = Vec::new();
    while total > budget && kept.len() > 1 {
        let Some((url, bytes)) = kept.pop_front() else {
            break;
        };
        total -= bytes;
        gone.push(url);
    }
    gone
}

/// The picture at `src`, `None` until it has come. Once shown it stays
/// shown here, though the session lets it go.
pub fn watch(src: String) -> Memo<Option<Arc<Decoded>>> {
    let key = picture_key(current_item().as_deref(), &src);
    let (pictures, generation) = with_store(|store| (store.pictures, store.generation));
    let current = RefCell::new(generation.get_untracked());
    Memo::new(move |before: Option<&Option<Arc<Decoded>>>| {
        let now = generation.get();
        let changed = *current.borrow() != now;
        if changed {
            *current.borrow_mut() = now.clone();
            want_key(&key);
        }
        pictures
            .with(|pictures| {
                pictures.get(&key).cloned().or_else(|| {
                    // Engines predating item-scoped media answer by URL and never
                    // advertise a media generation.
                    now.is_none().then(|| pictures.get(&src).cloned()).flatten()
                })
            })
            .or_else(|| {
                if changed {
                    None
                } else {
                    before.cloned().flatten()
                }
            })
    })
}

/// A picture, filling its view.
pub struct Shown {
    id: ViewId,
    decoded: Arc<Decoded>,
    /// Whether it has been painted. The renderer's atlas grows to take a
    /// picture larger than it holds only once a frame is done, so the
    /// first paint of one may draw nothing: it asks for one more.
    painted: bool,
}

impl Shown {
    pub fn new(decoded: Arc<Decoded>) -> Self {
        Self {
            id: ViewId::new(),
            decoded,
            painted: false,
        }
    }
}

// What the pictures were drawn at in the last paint, for the tests: the
// headless renderer draws nothing.
#[cfg(test)]
thread_local! {
    pub(crate) static DRAWN: RefCell<Vec<((u32, u32), floem::kurbo::Rect)>> = const { RefCell::new(Vec::new()) };
}

impl View for Shown {
    fn id(&self) -> ViewId {
        self.id
    }

    fn debug_name(&self) -> Cow<'static, str> {
        "comment picture".into()
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let Some(layout) = self.id.get_layout() else {
            return;
        };
        let rect = Size::new(f64::from(layout.size.width), f64::from(layout.size.height)).to_rect();
        if rect.is_zero_area() {
            return;
        }
        #[cfg(test)]
        DRAWN.with(|drawn| drawn.borrow_mut().push((self.decoded.natural, rect)));
        cx.draw_img(
            floem_renderer::Img {
                img: self.decoded.brush.clone(),
                hash: &self.decoded.hash,
            },
            rect,
        );
        if !self.painted {
            self.painted = true;
            self.id.request_paint();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use floem::reactive::SignalGet;
    use image::{Rgba, RgbaImage};

    /// A picture of one colour, `width` by `height`, as PNG.
    pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        RgbaImage::from_pixel(width, height, Rgba([30, 120, 200, 255]))
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        bytes
    }

    #[test]
    fn a_big_picture_is_shrunk_to_the_most_a_side_keeps_and_remembers_its_size() {
        let decoded = decode(&png(3024, 1964), "https://x/big.png").unwrap();
        assert_eq!(decoded.natural, (3024, 1964));
        assert_eq!(decoded.brush.image.width, MAX_SIDE);
        assert_eq!(
            decoded.brush.image.height,
            (1964.0 * MAX_SIDE as f64 / 3024.0).round() as u32
        );
        assert_eq!(
            decoded.bytes(),
            (decoded.brush.image.width * decoded.brush.image.height * 4) as usize
        );

        let small = decode(&png(40, 20), "https://x/small.png").unwrap();
        assert_eq!(small.natural, (40, 20));
        assert_eq!(
            (small.brush.image.width, small.brush.image.height),
            (40, 20)
        );
        assert_ne!(small.hash, decoded.hash, "each address is its own key");
    }

    #[test]
    fn an_extensionless_svg_badge_draws_its_label_and_embedded_logo() {
        let badge = br#"<svg xmlns="http://www.w3.org/2000/svg" width="99" height="20">
            <rect width="99" height="20" fill="black"/>
            <image x="2" y="6" width="8" height="8"
                href="data:image/svg+xml,&lt;svg width='8' height='8'&gt;&lt;rect width='8' height='8' fill='red'/&gt;&lt;/svg&gt;"/>
            <text x="15" y="14" font-size="11" font-family="sans-serif" fill="white">Feedback</text>
        </svg>"#;
        let decoded = decode(badge, "https://img.shields.io/badge/Feedback-555").unwrap();
        assert_eq!(decoded.natural, (99, 20));
        let image = &decoded.brush.image;
        assert_eq!((image.width, image.height), (198, 40));
        let mut pixels = image.data.data().chunks_exact(4);
        assert!(pixels.clone().any(|p| p == [255, 0, 0, 255]), "logo");
        assert!(pixels.any(|p| p[1] > 0), "label");
    }

    #[test]
    fn a_downloaded_svg_cannot_read_a_local_picture() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.png");
        std::fs::write(&path, png(8, 8)).unwrap();
        let svg = format!(
            r#"<svg width="8" height="8"><image href="{}" width="8" height="8"/></svg>"#,
            path.display()
        );
        assert!(decode(svg.as_bytes(), "https://x/badge").is_none());
    }

    #[test]
    fn svg_dimensions_are_limited_before_drawing() {
        let svg = br#"<svg viewBox="0 0 4096 1024"><rect width="4096" height="1024"/></svg>"#;
        let decoded = decode(svg, "https://x/wide.svg").unwrap();
        assert_eq!(decoded.natural, (4096, 1024));
        let image = &decoded.brush.image;
        assert_eq!((image.width, image.height), (MAX_SIDE, MAX_SIDE / 4));
        let huge = br#"<svg width="1000000" height="20"><circle r="5"/></svg>"#;
        assert!(decode(huge, "https://x/huge.svg").is_none());
        let pattern = br#"<svg width="20" height="20">
            <pattern id="tile" width="1" height="1"><circle r="5"/></pattern>
            <rect width="20" height="20" fill="url(#tile)"/>
        </svg>"#;
        assert!(decode(pattern, "https://x/pattern.svg").is_none());
    }

    #[test]
    fn one_picture_address_is_cached_independently_for_two_open_items() {
        let _root = floem::headless::TestRoot::new();
        let url = "https://example/image";
        let a = picture_key(Some("first"), url);
        let b = picture_key(Some("second"), url);
        let image = Arc::new(decode(&png(8, 8), url).unwrap());
        arrived(a.clone(), Some(image));
        with_store(|store| {
            store.pictures.with_untracked(|pictures| {
                assert!(pictures.contains_key(&a));
                assert!(!pictures.contains_key(&b));
                assert!(!pictures.contains_key(url));
            })
        });
    }

    #[test]
    fn legacy_pictures_display_until_an_engine_advertises_scoped_media() {
        let _root = floem::headless::TestRoot::new();
        let scope = Scope::new();
        scope.enter(|| {
            let store = std::rc::Rc::new(Store::new(scope));
            scope.provide_context(store);
            let state = crate::state::AppState::new();
            state.open_item.set(Some("first".into()));
            scope.provide_context(state);
            let src = "https://example/picture";
            let seen = watch(src.to_owned());
            let old = Arc::new(decode(&png(4, 4), src).unwrap());
            arrived(src.to_owned(), Some(old.clone()));
            assert!(Arc::ptr_eq(&seen.get_untracked().unwrap(), &old));
            media_generation(Some("scoped".into()));
            assert!(seen.get_untracked().is_none());
            arrived(src.to_owned(), Some(old));
            assert!(seen.get_untracked().is_none());
            let private = Arc::new(decode(&png(8, 8), src).unwrap());
            arrived(picture_key(Some("first"), src), Some(private.clone()));
            assert!(Arc::ptr_eq(&seen.get_untracked().unwrap(), &private));
            media_generation(Some("scoped".into()));
            assert!(Arc::ptr_eq(&seen.get_untracked().unwrap(), &private));
            media_generation(Some("replacement".into()));
            assert!(seen.get_untracked().is_none());
        });
    }

    #[test]
    fn what_is_not_a_picture_does_not_decode() {
        assert!(decode(b"<html>Not Found</html>", "https://x/a.png").is_none());
        assert!(decode(b"<svg><rect>", "https://x/broken.svg").is_none());
        assert!(decode(&[], "https://x/a.png").is_none());
    }

    #[test]
    fn image_permissions_match_the_exact_site() {
        let site = origin("https://IMG.shields.io:443/badge/one?token=secret#fragment");
        assert_eq!(site.as_deref(), Some("https://img.shields.io"));
        assert_eq!(site, origin("https://img.shields.io/badge/two"));
        for other in [
            "http://img.shields.io/",
            "https://img.shields.io:8443/",
            "https://img.shields.io.example.com/",
            "https://sub.img.shields.io/",
            "https://shields.io/",
        ] {
            assert_ne!(origin(other), site);
        }
        for invalid in [
            "https://name@img.shields.io/path",
            "file:///picture",
            "https://",
        ] {
            assert!(origin(invalid).is_none());
        }
    }

    #[test]
    fn a_picture_is_asked_for_once_and_only_from_the_web() {
        asked();
        want("https://x/once.png");
        want("https://x/once.png");
        want("relative/path.png");
        want("data:image/png;base64,AAAA");
        assert_eq!(asked(), vec!["https://x/once.png".to_string()]);
    }

    #[test]
    fn a_shown_picture_stays_shown_and_the_first_window_to_hear_it_wins() {
        let _root = floem::headless::TestRoot::new();
        let url = "https://x/stays.png".to_string();
        let seen = watch(url.clone());
        assert_eq!(seen.get_untracked(), None);
        let decoded = Arc::new(decode(&png(4, 4), &url).unwrap());
        arrived(url.clone(), Some(decoded.clone()));
        let again = Arc::new(decode(&png(8, 8), &url).unwrap());
        arrived(url.clone(), Some(again));
        assert!(Arc::ptr_eq(&seen.get_untracked().unwrap(), &decoded));

        // Let go by the session, it is still what this view shows.
        with_store(|store| {
            store.pictures.update(|pictures| {
                pictures.remove(&url);
            })
        });
        assert!(Arc::ptr_eq(&seen.get_untracked().unwrap(), &decoded));
    }

    /// Connected again, what was asked for and never came is asked for
    /// again; what came is not.
    #[test]
    fn a_picture_that_never_came_is_asked_for_again_once_reconnected() {
        let _root = floem::headless::TestRoot::new();
        asked();
        let (lost, came) = ("https://x/lost.png", "https://x/came.png");
        want(lost);
        want(came);
        arrived(
            came.to_string(),
            Some(Arc::new(decode(&png(4, 4), came).unwrap())),
        );
        asked();
        ask_again();
        assert_eq!(asked(), vec![lost.to_string()]);
    }

    #[test]
    fn reconnect_skips_downloads_from_a_revoked_site() {
        let _root = floem::headless::TestRoot::new();
        let mut allowed = UiConfig::default();
        allowed
            .auto_load_images
            .insert("https://example.org".into(), true);
        want_key(&picture_key(Some("pr"), "https://example.org/first"));
        want("https://other.org/once");
        asked();
        with_store(|store| store.permissions_changed(&allowed, &UiConfig::default()));
        ask_again();
        assert_eq!(asked(), ["https://other.org/once"]);
    }

    #[test]
    fn a_picture_that_failed_is_asked_for_again() {
        asked();
        let url = "https://x/failed.png";
        want(url);
        arrived(url.to_string(), None);
        want(url);
        assert_eq!(asked(), vec![url.to_string(), url.to_string()]);
    }

    /// Every window hears a download; the first has it decoded, and the
    /// rest, while that runs or once it has landed, do nothing.
    #[test]
    fn a_download_every_window_hears_is_decoded_once() {
        let _root = floem::headless::TestRoot::new();
        let url = "https://x/heard.png".to_string();
        received(url.clone(), None, Some(Downloaded(png(4, 4).into())));
        assert!(claim(&url).is_none(), "a second window decoded it too");

        decoded_from(url.clone(), decode(&png(4, 4), &url));
        assert!(watch(url.clone()).get_untracked().is_some());
        with_store(|store| assert!(!store.decoding.borrow().contains(&url)));
        assert!(claim(&url).is_none(), "decoded again once drawn");
    }

    /// Bytes that are not a picture, or no bytes, leave nothing behind:
    /// the next view to show it asks again, and that download is decoded.
    #[test]
    fn a_download_that_does_not_decode_is_asked_for_again() {
        let _root = floem::headless::TestRoot::new();
        asked();
        let url = "https://x/not-a-picture.png".to_string();
        want(&url);
        assert!(claim(&url).is_some());
        decoded_from(url.clone(), decode(b"<html>Not Found</html>", &url));
        with_store(|store| assert!(!store.decoding.borrow().contains(&url)));
        assert!(watch(url.clone()).get_untracked().is_none());
        want(&url);

        received(url.clone(), None, None);
        want(&url);
        assert_eq!(asked(), vec![url.clone(), url.clone(), url.clone()]);
        assert!(claim(&url).is_some(), "the next download is decoded");
    }

    #[test]
    fn the_oldest_pictures_go_past_the_budget_but_never_the_newest() {
        let mut kept: VecDeque<(String, usize)> = [("a", 40), ("b", 30), ("c", 20)]
            .map(|(url, bytes)| (url.to_string(), bytes))
            .into();
        assert_eq!(trim(&mut kept, 100), Vec::<String>::new());
        assert_eq!(trim(&mut kept, 50), vec!["a".to_string()]);
        assert_eq!(kept.len(), 2);
        assert_eq!(trim(&mut kept, 1), vec!["b".to_string()]);
        assert_eq!(kept, VecDeque::from([("c".to_string(), 20)]));
    }
}
