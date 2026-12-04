//! A repository's releases: what Perch's updater asks after, the newest
//! build of Perch and the tarball it ships in; and, with no token, Perch's
//! own latest release and the download of a file from one, which is how a
//! host gets its `perchd` and how an app whose engine is on a host updates.

pub use perch_http::releases::{
    download, download_with_progress, latest, DownloadError, Release, ReleaseAsset, PERCH_LATEST,
};
