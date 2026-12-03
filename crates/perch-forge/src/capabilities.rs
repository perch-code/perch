//! Capability flags and wire-safe forge summaries.
//!
//! Each forge advertises what it supports so the engine and UI adapt cleanly
//! when working with GitLab, Bitbucket, or restricted self-hosted instances.

use bitflags::bitflags;
use perch_core::{ForgeId, ForgeKind};
use serde::{Deserialize, Serialize};

bitflags! {
    /// Operations a forge implementation supports.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(transparent)]
    pub struct ForgeCapabilities: u32 {
        /// Native inbox / notifications / To-Dos feed.
        const NOTIFICATIONS        = 1 << 0;
        /// Native unread/read toggle on notifications.
        const NOTIFICATION_UNREAD  = 1 << 1;
        /// Pending review batching (GitHub reviews or GitLab draft notes).
        const BATCH_REVIEWS        = 1 << 2;
        /// Resolving and unresolving inline diff threads.
        const THREAD_RESOLUTION    = 1 << 3;
        /// Inline ```suggestion``` code blocks.
        const SUGGESTIONS          = 1 << 4;
        /// Emoji reactions / award emoji on comments and subjects.
        const REACTIONS            = 1 << 5;
        /// Native issue tracker on the forge.
        const ISSUES               = 1 << 6;
        /// CI checks, pipelines, or build statuses on commits.
        const CI_CHECKS            = 1 << 7;
        /// Admin bypass of branch protection / merge checks.
        const MERGE_ADMIN_BYPASS   = 1 << 8;
        /// Toggling draft / WIP status on a change request.
        const DRAFT_TOGGLE         = 1 << 9;
        /// Repository starring.
        const STARS                = 1 << 10;
        /// Release listings and downloadable assets.
        const RELEASES             = 1 << 11;
        /// Repository-wide history archive synchronization.
        const HISTORY_SYNC         = 1 << 12;
        /// Committing a single file change via the forge API (e.g. applying suggestions).
        const REMOTE_FILE_COMMIT   = 1 << 13;
    }
}

/// Current authentication state of a configured forge, sent to clients over
/// the wire so the UI can show actionable banners without leaking secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ForgeAuthStatus {
    Connected { viewer: Option<String> },
    Unconfigured,
    Unauthorized,
    AccessExpired { remediation: String },
    Error { message: String },
}

/// Wire-safe summary of one configured forge instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeSummary {
    pub id: ForgeId,
    pub kind: ForgeKind,
    pub host: String,
    pub capabilities: ForgeCapabilities,
    pub auth_status: ForgeAuthStatus,
}
