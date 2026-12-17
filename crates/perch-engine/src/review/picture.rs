//! A file that draws as a picture: an SVG, whose markup the engine loads
//! as it loads any file's text and hands over as it is. The window parses
//! it into what the renderer draws (perch-app's `review::picture`).

use std::sync::Arc;

/// An SVG file's two sides as markup. `head` is `None` for a deletion,
/// `base` for an added file or one outside the changed list.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PictureSource {
    pub head: Option<Arc<str>>,
    pub base: Option<Arc<str>>,
}

impl PictureSource {
    /// The sides of the file at `path`, or `None` when the file is not one
    /// that draws: only an `.svg` is, by its extension in any case.
    pub fn of(path: &str, head: Option<&str>, base: Option<&str>) -> Option<PictureSource> {
        Self::of_shared(path, head.map(Arc::from), base.map(Arc::from))
    }

    /// Same as [`Self::of`], reusing shared `Arc<str>` buffers with zero copy.
    pub fn of_shared(
        path: &str,
        head: Option<Arc<str>>,
        base: Option<Arc<str>>,
    ) -> Option<PictureSource> {
        if !is_svg(path) {
            return None;
        }
        Some(PictureSource { head, base })
    }
}

/// Whether a path names an SVG file.
pub fn is_svg(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("svg"))
}
