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
    pub struct ForgeCapabilities: u64 {
        /// Native inbox / notifications / To-Dos feed.
        const NOTIFICATIONS              = 1 << 0;
        /// Mark a notification read independently of dismissing it from the inbox.
        const NOTIFICATION_UNREAD        = 1 << 1;
        /// Pending review batching (GitHub reviews or GitLab draft notes).
        const BATCH_REVIEWS              = 1 << 2;
        /// Resolving and unresolving inline diff threads.
        const THREAD_RESOLUTION          = 1 << 3;
        /// Inline ```suggestion``` code blocks.
        const SUGGESTIONS                = 1 << 4;
        /// Emoji reactions / award emoji on comments and subjects.
        const REACTIONS                  = 1 << 5;
        /// Native issue tracker on the forge.
        const ISSUES                     = 1 << 6;
        /// CI checks, pipelines, or build statuses on commits.
        const CI_CHECKS                  = 1 << 7;
        /// Admin bypass of branch protection / merge checks.
        const MERGE_ADMIN_BYPASS         = 1 << 8;
        /// Toggling draft / WIP status on a change request (and creating drafts).
        const DRAFT_TOGGLE               = 1 << 9;
        /// Repository starring.
        const STARS                      = 1 << 10;
        /// Fetching release metadata and assets for a repository.
        const RELEASES                   = 1 << 11;
        /// Repository-wide history archive synchronization.
        const HISTORY_SYNC               = 1 << 12;
        /// Committing a single file change via the forge API (e.g. applying suggestions).
        const REMOTE_FILE_COMMIT         = 1 << 13;
        /// Queue a reviewed head for merge after the forge checks pass.
        const AUTO_MERGE                 = 1 << 14;
        /// Inline comments anchored to a multi-line diff range.
        const INLINE_MULTILINE_COMMENTS  = 1 << 15;
        /// Submitting an approving review verdict on a change request.
        const REVIEW_APPROVE             = 1 << 16;
        /// Submitting a request-changes review verdict on a change request.
        const REVIEW_REQUEST_CHANGES     = 1 << 17;
        /// Requesting or removing reviewers on a change request.
        const REQUEST_REVIEWERS          = 1 << 18;
        /// Adding or removing assignees on a subject.
        const ASSIGNEES                  = 1 << 19;
        /// Closing / declining an open change request.
        const CHANGE_CLOSE               = 1 << 20;
        /// Reopening a closed change request.
        const CHANGE_REOPEN              = 1 << 21;
        /// Opening a change request across fork/source and base repositories.
        const CROSS_REPO_CHANGE_REQUEST  = 1 << 22;
        /// Merging a change request through the forge API.
        const MERGE                      = 1 << 23;
        /// Change-request authors may update/manage their own change request when overview omits `viewer_can_update_change` (true on GitHub and Bitbucket Cloud; false on GitLab where target-project permissions govern fork MRs).
        const AUTHOR_CAN_UPDATE_CHANGE   = 1 << 24;
        /// Closing issues with explicit close reasons (completed, not planned, duplicate).
        const ISSUE_CLOSE_REASONS        = 1 << 25;
        /// Unsubscribing from a notification thread's underlying subject.
        const NOTIFICATION_UNSUBSCRIBE   = 1 << 26;
        /// Filtering browse queries by viewer involvement.
        const BROWSE_INVOLVEMENT         = 1 << 27;
        /// Filtering browse queries by free-text search query.
        const BROWSE_TEXT                = 1 << 28;
        /// Browsing across all visible repositories without an explicit repo list.
        const BROWSE_ALL_REPOS           = 1 << 29;
        /// Repositories organized with multi-segment nested group/namespace paths.
        const NESTED_REPO_PATHS          = 1 << 30;
    }
}

impl ForgeCapabilities {
    /// Static capability set supported by GitHub.com and GitHub Enterprise.
    pub fn github_defaults() -> Self {
        Self::NOTIFICATIONS
            | Self::NOTIFICATION_UNREAD
            | Self::BATCH_REVIEWS
            | Self::THREAD_RESOLUTION
            | Self::SUGGESTIONS
            | Self::REACTIONS
            | Self::ISSUES
            | Self::CI_CHECKS
            | Self::MERGE_ADMIN_BYPASS
            | Self::DRAFT_TOGGLE
            | Self::STARS
            | Self::RELEASES
            | Self::HISTORY_SYNC
            | Self::REMOTE_FILE_COMMIT
            | Self::AUTO_MERGE
            | Self::INLINE_MULTILINE_COMMENTS
            | Self::REVIEW_APPROVE
            | Self::REVIEW_REQUEST_CHANGES
            | Self::REQUEST_REVIEWERS
            | Self::ASSIGNEES
            | Self::CHANGE_CLOSE
            | Self::CHANGE_REOPEN
            | Self::CROSS_REPO_CHANGE_REQUEST
            | Self::MERGE
            | Self::AUTHOR_CAN_UPDATE_CHANGE
            | Self::ISSUE_CLOSE_REASONS
            | Self::NOTIFICATION_UNSUBSCRIBE
            | Self::BROWSE_INVOLVEMENT
            | Self::BROWSE_TEXT
            | Self::BROWSE_ALL_REPOS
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
            Bits(u64),
        }
        match Wire::deserialize(de)? {
            Wire::Bits(bits) => Ok(Self::from_bits_retain(bits)),
            Wire::Names(names) => {
                // Ignore unknown flag names so older clients accept newer server strings.
                let mut out = Self::empty();
                for token in names.split('|') {
                    let trimmed = token.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(parsed) = bitflags::parser::from_str::<Self>(trimmed) {
                        out |= parsed;
                    }
                }
                Ok(out)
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
}

impl ForgeSnapshot {
    pub fn new(summaries: Vec<ForgeSummary>, routes: Option<perch_core::ForgeRoutes>) -> Self {
        Self { summaries, routes }
    }

    pub fn from_summaries(summaries: Vec<ForgeSummary>) -> Self {
        Self::new(summaries, None)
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
        let flags = ForgeCapabilities::CI_CHECKS
            | ForgeCapabilities::AUTO_MERGE
            | ForgeCapabilities::NESTED_REPO_PATHS;
        assert_eq!(
            serde_json::to_string(&flags).unwrap(),
            r#""CI_CHECKS | AUTO_MERGE | NESTED_REPO_PATHS""#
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
        assert_eq!(
            serde_json::from_str::<ForgeCapabilities>(
                r#""CI_CHECKS | FUTURE_CAPABILITY_XYZ | MERGE | ANOTHER_NEW_FLAG""#
            )
            .unwrap(),
            ForgeCapabilities::CI_CHECKS | ForgeCapabilities::MERGE
        );
        assert_eq!(
            serde_json::from_str::<ForgeCapabilities>(r#""ONLY_UNKNOWN_FLAG""#).unwrap(),
            ForgeCapabilities::empty()
        );
        assert_eq!(
            serde_json::from_str::<ForgeCapabilities>(r#""""#).unwrap(),
            ForgeCapabilities::empty()
        );

        let gh = ForgeCapabilities::github_defaults();
        assert!(gh.contains(ForgeCapabilities::AUTHOR_CAN_UPDATE_CHANGE));
        assert!(!gh.contains(ForgeCapabilities::NESTED_REPO_PATHS));
        assert_eq!(
            gh.bits().count_ones(),
            30,
            "GitHub defaults should contain 30 of the 31 capability bits"
        );
    }
}
