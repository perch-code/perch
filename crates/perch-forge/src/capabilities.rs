//! Capability flags and wire-safe forge summaries.
//!
//! Each forge advertises what it supports so the engine and UI adapt cleanly
//! when working with GitLab, Bitbucket, or restricted self-hosted instances.

use bitflags::bitflags;
use perch_core::{ForgeId, ForgeKind};
use serde::{Deserialize, Serialize};

bitflags! {
    /// Operations a forge implementation supports.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct ForgeCapabilities: u32 {
        /// Native inbox / notifications / To-Dos feed.
        const NOTIFICATIONS        = 1 << 0;
        /// Mark a notification read independently of dismissing it from the inbox.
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
        /// Fetching release metadata and assets for a repository.
        const RELEASES             = 1 << 11;
        /// Repository-wide history archive synchronization.
        const HISTORY_SYNC         = 1 << 12;
        /// Committing a single file change via the forge API (e.g. applying suggestions).
        const REMOTE_FILE_COMMIT   = 1 << 13;
        /// Queue a reviewed head for merge after the forge checks pass.
        const AUTO_MERGE           = 1 << 14;
    }
}

// Keep the established uppercase names and separators used by older daemons.
impl Serialize for ForgeCapabilities {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        bitflags::serde::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for ForgeCapabilities {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        if !de.is_human_readable() {
            return bitflags::serde::deserialize(de);
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Names(String),
            Bits(u32),
        }
        match Wire::deserialize(de)? {
            Wire::Bits(bits) => Ok(Self::from_bits_retain(bits)),
            Wire::Names(names) => {
                bitflags::parser::from_str(&names).map_err(serde::de::Error::custom)
            }
        }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_base_path: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plain_http: bool,
    pub capabilities: ForgeCapabilities,
    #[serde(default)]
    pub experimental: bool,
    pub auth_status: ForgeAuthStatus,
    #[serde(default)]
    pub viewer_identity: Option<crate::ViewerIdentity>,
}

/// Authoritative forge status and repository routing state pushed by the engine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeSnapshot {
    #[serde(default)]
    pub summaries: Vec<ForgeSummary>,
    #[serde(default)]
    pub routes: Option<perch_core::ForgeRoutes>,
    #[serde(default)]
    pub legacy_public: bool,
}

impl ForgeSnapshot {
    pub fn new(
        summaries: Vec<ForgeSummary>,
        routes: Option<perch_core::ForgeRoutes>,
        legacy_public: bool,
    ) -> Self {
        Self {
            summaries,
            routes,
            legacy_public,
        }
    }

    pub fn from_summaries(summaries: Vec<ForgeSummary>) -> Self {
        Self::new(summaries, None, false)
    }

    pub fn empty() -> Self {
        Self::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_wire_capabilities_accept_historical_bitsets_and_names() {
        let flags = ForgeCapabilities::CI_CHECKS | ForgeCapabilities::AUTO_MERGE;
        assert_eq!(
            serde_json::to_string(&flags).unwrap(),
            r#""CI_CHECKS | AUTO_MERGE""#
        );
        assert_eq!(
            serde_json::from_value::<ForgeCapabilities>(serde_json::json!(flags.bits())).unwrap(),
            flags
        );
        assert_eq!(
            serde_json::from_str::<ForgeCapabilities>(r#""NOTIFICATION_UNREAD | RELEASES""#)
                .unwrap()
                .bits(),
            (1 << 1) | (1 << 11)
        );
    }
}
