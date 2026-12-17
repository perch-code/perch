//! A face as the window draws it: cropped square and cut to its circle
//! here, once, as it arrives, so the view draws the picture as it is. An
//! app's face is cut to a rounded square instead, as GitHub draws a bot.
//!
//! The view could clip it round, but vger, the renderer, clips with a hard
//! edge and rounds all four corners of a clip by the top-left one's
//! radius, so a face half under the top of a list, where its clip is cut
//! square, would draw square. A circle in the picture's alpha has a soft
//! rim whatever draws it.
//!
//! It is shrunk here too. GitHub sends identicons at 420 px whatever size
//! is asked for, and vger keeps a picture in its atlas at its own size: a
//! few of those filled the atlas past the point where it clears itself,
//! so it cleared and refilled every frame, and the face that no longer
//! fit was never drawn.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use image::{imageops, ImageFormat};

const CUT_CACHE_LIMIT: usize = 512;
const DISK_CUT_CACHE_LIMIT: usize = 1024;

/// Faces already cut, by a hash of what GitHub sent and the shape. The
/// rows send every face again from disk each time they change, and the
/// cut, a decode and an encode, is most of what that costs: some
/// milliseconds a face in a debug build.
static CUT: LazyLock<Mutex<HashMap<u64, Arc<[u8]>>>> = LazyLock::new(Default::default);

type DiskCutCache = HashMap<(PathBuf, bool), Arc<[u8]>>;

/// Faces already read from disk and cut, keyed by `(disk_path, is_app_avatar)`,
/// so repeated item broadcasts avoid re-reading avatar files from disk or
/// contending on the SQLite cache mutex.
static DISK_CUT: LazyLock<Mutex<DiskCutCache>> = LazyLock::new(Default::default);

pub(crate) fn load_drawn_in(dir: &Path, key: &str, is_app_avatar: bool) -> Option<Arc<[u8]>> {
    let path = perch_cache::avatar_path_in(dir, key);
    let cache_key = (path.clone(), is_app_avatar);
    if let Some(hit) = DISK_CUT
        .lock()
        .ok()
        .and_then(|m| m.get(&cache_key).cloned())
    {
        return Some(hit);
    }
    let raw = std::fs::read(&path).ok()?;
    // Disk-backed avatars already live in DISK_CUT, so skip duplicating them
    // into CUT as well.
    let cut = cut_or_raw(raw, is_app_avatar);
    if let Ok(mut memo) = DISK_CUT.lock() {
        if memo.len() >= DISK_CUT_CACHE_LIMIT {
            memo.clear();
        }
        memo.insert(cache_key, Arc::clone(&cut));
    }
    Some(cut)
}

pub(crate) fn remember_drawn_in(dir: &Path, key: &str, is_app_avatar: bool, cut: Arc<[u8]>) {
    let path = perch_cache::avatar_path_in(dir, key);
    if let Ok(mut memo) = DISK_CUT.lock() {
        if memo.len() >= DISK_CUT_CACHE_LIMIT {
            memo.clear();
        }
        memo.insert((path, is_app_avatar), cut);
    }
}

/// How round an app's face is, as a share of its side: GitHub's 4px on
/// a 16px bot. The window rounds what it draws of one by it too.
pub const APP_AVATAR_CORNER: f64 = 0.25;

/// The most pixels a side a face keeps: what `GitHub::fetch_avatar` asks
/// for, and more than the largest face drawn (24 pt) needs at 2x.
const SIDE: u32 = 64;

fn cut_or_raw(bytes: Vec<u8>, is_app_avatar: bool) -> Arc<[u8]> {
    match cut(
        &bytes,
        if is_app_avatar {
            APP_AVATAR_CORNER as f32
        } else {
            0.5
        },
    ) {
        Some(cut) => Arc::from(cut),
        None => Arc::from(bytes),
    }
}

/// The face as the window draws it, from what the forge sent: its `cut`,
/// round or, when `is_app_avatar` is true, a rounded square; or the bytes
/// as they came when they are not a picture.
pub(crate) fn drawn(bytes: Vec<u8>, is_app_avatar: bool) -> Arc<[u8]> {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    is_app_avatar.hash(&mut hasher);
    let key = hasher.finish();
    if let Some(cut) = CUT.lock().ok().and_then(|cut| cut.get(&key).cloned()) {
        return cut;
    }
    match cut(
        &bytes,
        if is_app_avatar {
            APP_AVATAR_CORNER as f32
        } else {
            0.5
        },
    ) {
        Some(cut) => {
            let cut: Arc<[u8]> = Arc::from(cut);
            if let Ok(mut memo) = CUT.lock() {
                if memo.len() >= CUT_CACHE_LIMIT {
                    memo.clear();
                }
                memo.insert(key, Arc::clone(&cut));
            }
            cut
        }
        None => Arc::from(bytes),
    }
}

/// The picture in `bytes` cropped square about its centre, shrunk to
/// `SIDE` if it is bigger, with its corners rounded by `corner` of its
/// side, as PNG: a half is a circle. Only the alpha changes: the colour
/// under the rim stays the picture's, so scaling the picture blends the
/// rim with its own colours rather than with black. `None` for bytes that
/// are not a picture.
fn cut(bytes: &[u8], corner: f32) -> Option<Vec<u8>> {
    let picture = image::load_from_memory(bytes).ok()?.into_rgba8();
    let side = picture.width().min(picture.height());
    if side == 0 {
        return None;
    }
    let (x, y) = ((picture.width() - side) / 2, (picture.height() - side) / 2);
    let mut square = imageops::crop_imm(&picture, x, y, side, side).to_image();
    if side > SIDE {
        square = imageops::resize(&square, SIDE, SIDE, imageops::FilterType::Lanczos3);
    }
    let half = square.width() as f32 / 2.0;
    let radius = square.width() as f32 * corner;
    for (px, py, pixel) in square.enumerate_pixels_mut() {
        // How far past the straight edges toward a corner's centre the
        // pixel is, and so how much of it is inside, over a rim a pixel
        // wide.
        let (dx, dy) = (
            ((px as f32 + 0.5 - half).abs() - (half - radius)).max(0.0),
            ((py as f32 + 0.5 - half).abs() - (half - radius)).max(0.0),
        );
        let inside = (radius - dx.hypot(dy) + 0.5).clamp(0.0, 1.0);
        pixel[3] = (f32::from(pixel[3]) * inside).round() as u8;
    }
    let mut png = Vec::new();
    square
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .ok()?;
    Some(png)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    /// A picture of one opaque colour, `width` by `height`, as PNG.
    pub(crate) fn picture(width: u32, height: u32) -> Vec<u8> {
        let mut png = Vec::new();
        RgbaImage::from_pixel(width, height, Rgba([200, 40, 90, 255]))
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        png
    }

    /// A wide picture comes back square about its middle, clear in the
    /// corners, solid inside, and soft at the rim, in its own colour
    /// all over.
    #[test]
    fn a_face_is_cropped_square_and_cut_to_a_soft_circle() {
        let cut = image::load_from_memory(&drawn(picture(40, 32), false))
            .unwrap()
            .into_rgba8();
        assert_eq!(cut.dimensions(), (32, 32));
        let alpha = |x, y| cut.get_pixel(x, y)[3];
        for (x, y) in [(0, 0), (31, 0), (0, 31), (31, 31), (3, 3)] {
            assert_eq!(alpha(x, y), 0, "({x}, {y}) is outside the circle");
        }
        for (x, y) in [(16, 16), (16, 1), (1, 16), (30, 16), (16, 30)] {
            assert_eq!(alpha(x, y), 255, "({x}, {y}) is inside the circle");
        }
        let rim = cut.pixels().filter(|p| p[3] > 0 && p[3] < 255).count();
        assert!(rim > 16, "the rim is stepped: {rim} pixels between");
        assert!(cut.pixels().all(|p| p.0[..3] == [200, 40, 90]));
    }

    /// An identicon, which GitHub sends at 420 px, comes back at the size
    /// asked for, so it takes no more of vger's atlas than any other face.
    #[test]
    fn a_big_face_is_shrunk_to_the_size_asked_for() {
        let cut = image::load_from_memory(&drawn(picture(420, 420), false))
            .unwrap()
            .into_rgba8();
        assert_eq!(cut.dimensions(), (SIDE, SIDE));
        assert_eq!(
            cut.get_pixel(0, 0)[3],
            0,
            "the corner is outside the circle"
        );
        assert_eq!(cut.get_pixel(SIDE / 2, SIDE / 2)[3], 255);
    }

    /// The same picture sent again is cut once: the second time is the
    /// first's bytes.
    #[test]
    fn a_face_sent_again_is_not_cut_again() {
        let sent = picture(24, 24);
        let first = drawn(sent.clone(), false);
        let mut hasher = DefaultHasher::new();
        sent.hash(&mut hasher);
        false.hash(&mut hasher);
        let key = hasher.finish();
        assert_eq!(CUT.lock().unwrap().get(&key), Some(&first));
        assert_eq!(drawn(sent, false), first);
    }

    /// Bytes that are not a picture go through as they came, for the
    /// view to fail on as it would have.
    /// An app's face keeps more of its corners than a person's: clear
    /// only in the rounding, solid where a circle would have cut it.
    #[test]
    fn an_apps_face_is_cut_to_a_rounded_square() {
        let cut = image::load_from_memory(&drawn(picture(32, 32), true))
            .unwrap()
            .into_rgba8();
        let alpha = |x, y| cut.get_pixel(x, y)[3];
        assert_eq!(alpha(0, 0), 0, "the very corner is rounded off");
        assert_eq!(
            alpha(3, 3),
            255,
            "a circle would cut here; the square keeps it"
        );
        assert_eq!(alpha(16, 0), 255, "the edges are straight");
    }

    #[test]
    fn what_is_not_a_picture_goes_through_as_it_came() {
        let bytes = b"<html>not found</html>".to_vec();
        assert_eq!(drawn(bytes.clone(), false).as_ref(), bytes.as_slice());
    }
}
