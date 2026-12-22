//! Capability flags, features structs and wire-safe forge summaries.
//!
//! Each forge advertises what it supports so the engine and UI adapt cleanly
//! when working with GitLab, Bitbucket, or restricted self-hosted instances.
//! An adapter says so in two ways only: by which optional sub-traits its
//! accessors return, and by the typed features structs here, which say what
//! varies inside an operation it has. [`capabilities`] turns both into the
//! wire bitflags; an adapter never builds a `ForgeCapabilities` itself.

use bitflags::bitflags;
use perch_core::{ForgeId, ForgeKind, ItemKind};
use serde::{Deserialize, Serialize};

use std::marker::PhantomData;

use crate::error::ForgeError;
use crate::query::{BrowseQuery, Involvement};
use crate::traits::{
    AssigneeForge, CiForge, Forge, HistoryForge, LabelForge, ReactionForge, ReleaseForge,
    RemoteFileForge, ReviewerForge, StarForge, ThreadResolutionForge,
};

bitflags! {
    /// Operations a forge implementation supports, as sent over the wire.
    /// Computed by [`capabilities`] from the forge's sub-traits and features.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct ForgeCapabilities: u64 {
        /// Native inbox / notifications / To-Dos feed.
        const NOTIFICATIONS              = 1 << 0;
        /// Mark a notification read independently of dismissing it from the inbox.
        const NOTIFICATION_UNREAD        = 1 << 1;
        /// Inline comments are held as a pending review and published with the
        /// verdict (`ReviewFeatures::batch`).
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
        /// Filtering browse queries by authorship and review requests.
        const BROWSE_INVOLVEMENT         = 1 << 27;
        /// Filtering browse queries by free-text search query.
        const BROWSE_TEXT                = 1 << 28;
        /// Browsing across all visible repositories without an explicit repo list.
        const BROWSE_ALL_REPOS           = 1 << 29;
        /// Repositories organized with multi-segment nested group/namespace paths.
        const NESTED_REPO_PATHS          = 1 << 30;
        /// Filtering browse queries by mentions of the viewer.
        const BROWSE_MENTIONS            = 1 << 31;
        /// Filtering browse queries by assignment to the viewer.
        const BROWSE_ASSIGNED            = 1 << 32;
        /// Adding or removing repository labels on a subject.
        const LABELS                     = 1 << 33;
    }
}

impl ForgeCapabilities {
    /// What the app assumes of github.com, the one forge it presumes before
    /// the engine has described any. It is listed here because `perch-forge`
    /// cannot build the GitHub adapter, which depends on it; the GitHub
    /// adapter's tests hold it equal to what [`capabilities`] derives from
    /// the adapter on github.com and on GitHub Enterprise.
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
            | Self::LABELS
            | Self::CHANGE_CLOSE
            | Self::CHANGE_REOPEN
            | Self::CROSS_REPO_CHANGE_REQUEST
            | Self::MERGE
            | Self::AUTHOR_CAN_UPDATE_CHANGE
            | Self::ISSUE_CLOSE_REASONS
            | Self::NOTIFICATION_UNSUBSCRIBE
            | Self::BROWSE_INVOLVEMENT
            | Self::BROWSE_MENTIONS
            | Self::BROWSE_ASSIGNED
            | Self::BROWSE_TEXT
            | Self::BROWSE_ALL_REPOS
    }
}

/// What a forge's core operations support, beyond their presence. A forge
/// computes this per call, so a server probe that lands later (GitLab's
/// request-changes mutation) changes what it reports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CoreFeatures {
    /// `browse` filters by authorship and review requests.
    pub browse_involvement: bool,
    /// Filter by mentions of the viewer.
    pub browse_mentions: bool,
    /// Filter by assignment to the viewer.
    pub browse_assigned: bool,
    /// `browse` filters by a free-text query, which `issue_references` also needs.
    pub browse_text: bool,
    /// `browse` searches every visible repository when none is named.
    pub browse_all_repos: bool,
    /// `create_change_request` accepts a head repository other than the base.
    pub cross_repo_change_request: bool,
    /// A change request's author may update and manage it when the overview
    /// omits `viewer_can_update_change`. GitLab leaves this to target-project
    /// permissions, which a fork's author may lack.
    pub author_can_update_change: bool,
    /// Inline comments may anchor to a multi-line range.
    pub inline_multiline_comments: bool,
    /// Inline comments may carry suggestion blocks the author can apply as a commit.
    pub suggestions: bool,
    /// `update_change_request` replaces a change request's description.
    ///
    /// This and the two comment flags below have no capability bit: the app
    /// offers an edit or a delete by the row's own `viewer_can_update` and
    /// `viewer_can_delete`, which a forge without the feature reports false.
    pub edit_description: bool,
    /// `update_comment` edits a comment.
    pub edit_comments: bool,
    /// `delete_comment` deletes a comment.
    pub delete_comments: bool,
    /// What `submit_review` accepts.
    pub review: ReviewFeatures,
}

/// What `Forge::submit_review` accepts. Every forge takes a comment-only
/// review; the verdicts and batching vary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReviewFeatures {
    /// `ReviewVerdict::Approve`.
    pub approve: bool,
    /// `ReviewVerdict::RequestChanges`.
    ///
    /// A forge that learns this from its server may report it provisionally:
    /// GitLab assumes it until its probe finds a schema without the mutation,
    /// so before that probe lands, or when it fails, the server itself may
    /// still refuse the verdict with `Unsupported`.
    pub request_changes: bool,
    /// Inline comments are held as a pending review and published together
    /// with the verdict.
    pub batch: bool,
}

/// Which transitions `ChangeStateForge` makes on a change request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChangeStateFeatures {
    /// `set_change_state` closes (declines) an open change request.
    pub close: bool,
    /// `set_change_state` reopens a closed change request.
    pub reopen: bool,
    /// `set_change_draft` marks a change request a draft or ready for review.
    /// It also governs `Forge::create_change_request` with `draft: true`: a
    /// forge without it, or without `ChangeStateForge` at all, refuses that
    /// with `Unsupported` rather than opening a ready change request.
    pub draft: bool,
}

/// What `MergeForge::merge_change_request` accepts beyond an immediate merge
/// of the confirmed head.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MergeFeatures {
    /// `MergeOptions::auto_merge`: queue the reviewed head to merge once the
    /// forge's checks pass.
    pub auto_merge: bool,
    /// `MergeOptions::admin_bypass`: merge past branch requirements on the
    /// viewer's own authority.
    pub admin_bypass: bool,
}

/// What a forge's notification inbox supports beyond polling and dismissing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NotificationFeatures {
    /// `mark_read` marks a notification read without dismissing it.
    pub unread: bool,
    /// `ignore` unsubscribes from the subject before dismissing it.
    pub unsubscribe: bool,
}

/// What a forge's issue tracker supports beyond its required operations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IssueFeatures {
    /// `close_issue` records why an issue closed (completed, not planned, duplicate).
    pub close_reasons: bool,
}

/// The capability bits `forge` advertises. A bit for an optional sub-trait
/// follows its accessor, a bit for a feature follows that feature (and
/// appears only when the sub-trait reporting it does), and
/// `NESTED_REPO_PATHS` follows the forge kind's URL dialect. There is no
/// other source: no adapter declares a bit.
pub fn capabilities(forge: &dyn Forge) -> ForgeCapabilities {
    derive_capabilities(CapabilitySources {
        core: forge.core_features(),
        notifications: forge.notifications().map(|n| n.features()),
        issues: forge.issues().map(|i| i.features()),
        merges: forge.merges().map(|m| m.features()),
        change_state: forge.change_state().map(|c| c.features()),
        releases: offered(forge.releases()),
        ci: offered(forge.ci()),
        reactions: offered(forge.reactions()),
        history: offered(forge.history()),
        remote_files: offered(forge.remote_files()),
        stars: offered(forge.stars()),
        reviewers: offered(forge.reviewers()),
        assignees: offered(forge.assignees()),
        labels: offered(forge.labels()),
        thread_resolution: offered(forge.thread_resolution()),
        nested_repo_paths: crate::web::dialect(forge.kind()).allows_nested_repo_paths(),
    })
}

/// That a forge returned the optional sub-trait `T` from its accessor,
/// typed by that sub-trait: a source read from another accessor does not
/// compile, so the derivation's tests, which turn on one source at a time,
/// hold each bit to its accessor.
type Offered<'a, T> = Option<PhantomData<&'a T>>;

fn offered<T: ?Sized>(accessor: Option<&T>) -> Offered<'_, T> {
    accessor.map(|_| PhantomData)
}

/// Everything [`capabilities`] reads from a forge, held apart from the forge
/// so the derivation can be tested one source at a time. A sub-trait with
/// features is its features when present; one without is whether it is.
#[derive(Debug, Clone, Copy, Default)]
struct CapabilitySources<'a> {
    core: CoreFeatures,
    notifications: Option<NotificationFeatures>,
    issues: Option<IssueFeatures>,
    merges: Option<MergeFeatures>,
    change_state: Option<ChangeStateFeatures>,
    releases: Offered<'a, dyn ReleaseForge + 'a>,
    ci: Offered<'a, dyn CiForge + 'a>,
    reactions: Offered<'a, dyn ReactionForge + 'a>,
    history: Offered<'a, dyn HistoryForge + 'a>,
    remote_files: Offered<'a, dyn RemoteFileForge + 'a>,
    stars: Offered<'a, dyn StarForge + 'a>,
    reviewers: Offered<'a, dyn ReviewerForge + 'a>,
    assignees: Offered<'a, dyn AssigneeForge + 'a>,
    labels: Offered<'a, dyn LabelForge + 'a>,
    thread_resolution: Offered<'a, dyn ThreadResolutionForge + 'a>,
    nested_repo_paths: bool,
}

fn derive_capabilities(sources: CapabilitySources<'_>) -> ForgeCapabilities {
    let CapabilitySources {
        core,
        notifications,
        issues,
        merges,
        change_state,
        releases,
        ci,
        reactions,
        history,
        remote_files,
        stars,
        reviewers,
        assignees,
        labels,
        thread_resolution,
        nested_repo_paths,
    } = sources;
    let mut flags = ForgeCapabilities::empty();
    for (flag, enabled) in [
        (ForgeCapabilities::NOTIFICATIONS, notifications.is_some()),
        (
            ForgeCapabilities::NOTIFICATION_UNREAD,
            notifications.is_some_and(|n| n.unread),
        ),
        (
            ForgeCapabilities::NOTIFICATION_UNSUBSCRIBE,
            notifications.is_some_and(|n| n.unsubscribe),
        ),
        (ForgeCapabilities::ISSUES, issues.is_some()),
        (
            ForgeCapabilities::ISSUE_CLOSE_REASONS,
            issues.is_some_and(|i| i.close_reasons),
        ),
        (ForgeCapabilities::RELEASES, releases.is_some()),
        (ForgeCapabilities::CI_CHECKS, ci.is_some()),
        (ForgeCapabilities::REACTIONS, reactions.is_some()),
        (ForgeCapabilities::HISTORY_SYNC, history.is_some()),
        (
            ForgeCapabilities::REMOTE_FILE_COMMIT,
            remote_files.is_some(),
        ),
        (ForgeCapabilities::STARS, stars.is_some()),
        (ForgeCapabilities::MERGE, merges.is_some()),
        (
            ForgeCapabilities::AUTO_MERGE,
            merges.is_some_and(|m| m.auto_merge),
        ),
        (
            ForgeCapabilities::MERGE_ADMIN_BYPASS,
            merges.is_some_and(|m| m.admin_bypass),
        ),
        (ForgeCapabilities::REQUEST_REVIEWERS, reviewers.is_some()),
        (ForgeCapabilities::ASSIGNEES, assignees.is_some()),
        (ForgeCapabilities::LABELS, labels.is_some()),
        (
            ForgeCapabilities::CHANGE_CLOSE,
            change_state.is_some_and(|c| c.close),
        ),
        (
            ForgeCapabilities::CHANGE_REOPEN,
            change_state.is_some_and(|c| c.reopen),
        ),
        (
            ForgeCapabilities::DRAFT_TOGGLE,
            change_state.is_some_and(|c| c.draft),
        ),
        (
            ForgeCapabilities::THREAD_RESOLUTION,
            thread_resolution.is_some(),
        ),
        (
            ForgeCapabilities::BROWSE_INVOLVEMENT,
            core.browse_involvement,
        ),
        (ForgeCapabilities::BROWSE_MENTIONS, core.browse_mentions),
        (ForgeCapabilities::BROWSE_ASSIGNED, core.browse_assigned),
        (ForgeCapabilities::BROWSE_TEXT, core.browse_text),
        (ForgeCapabilities::BROWSE_ALL_REPOS, core.browse_all_repos),
        (
            ForgeCapabilities::CROSS_REPO_CHANGE_REQUEST,
            core.cross_repo_change_request,
        ),
        (
            ForgeCapabilities::AUTHOR_CAN_UPDATE_CHANGE,
            core.author_can_update_change,
        ),
        (
            ForgeCapabilities::INLINE_MULTILINE_COMMENTS,
            core.inline_multiline_comments,
        ),
        (ForgeCapabilities::SUGGESTIONS, core.suggestions),
        (ForgeCapabilities::REVIEW_APPROVE, core.review.approve),
        (
            ForgeCapabilities::REVIEW_REQUEST_CHANGES,
            core.review.request_changes,
        ),
        (ForgeCapabilities::BATCH_REVIEWS, core.review.batch),
        (ForgeCapabilities::NESTED_REPO_PATHS, nested_repo_paths),
    ] {
        flags.set(flag, enabled);
    }
    flags
}

/// Refuse a browse `forge` cannot run, with `Unsupported`, before any account
/// credential is resolved. Each refusal follows a `CoreFeatures` browse flag,
/// or for issues the forge's lack of a tracker, so it agrees with the
/// `BROWSE_*` and `ISSUES` bits the app filters its menus by. A query for
/// either kind on a forge without issues is fine: it finds change requests.
/// Blank text is no text filter.
pub fn validate_browse(forge: &dyn Forge, query: &BrowseQuery) -> Result<(), ForgeError> {
    match browse_refusal(forge.core_features(), forge.issues().is_some(), query) {
        Some(refusal) => Err(ForgeError::Unsupported(refusal)),
        None => Ok(()),
    }
}

fn browse_refusal(core: CoreFeatures, issues: bool, query: &BrowseQuery) -> Option<&'static str> {
    if query.kind == Some(ItemKind::Issue) && !issues {
        return Some("issue browse");
    }
    if query.repos.is_empty() && !core.browse_all_repos {
        return Some("browse without a repository");
    }
    let supported = match query.involvement {
        Involvement::Any => true,
        Involvement::AuthoredByMe | Involvement::ReviewRequestedFromMe => core.browse_involvement,
        Involvement::AssignedToMe => core.browse_assigned,
        Involvement::MentioningMe => core.browse_mentions,
    };
    if !supported {
        return Some("browse involvement filters");
    }
    if query.text.as_deref().is_some_and(|s| !s.trim().is_empty()) && !core.browse_text {
        return Some("browse text search");
    }
    None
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

impl ForgeSummary {
    pub fn account_identity(&self) -> Option<perch_core::AccountIdentity> {
        let ForgeAuthStatus::Connected {
            viewer: Some(login),
        } = &self.auth_status
        else {
            return None;
        };
        if !self.kind.has_unique_logins() {
            let viewer = self
                .viewer_identity
                .as_ref()
                .filter(|v| &v.login == login)?;
            return Some(perch_core::AccountIdentity::BitbucketCloud {
                login: login.clone(),
                account: viewer.bitbucket_account.clone()?,
            });
        }
        Some(perch_core::AccountIdentity::Login(login.clone()))
    }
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
    use crate::query::{BrowseSort, FilterState};

    /// Each source the derivation reads turns on exactly its own bits (a
    /// feature's together with its sub-trait's), and every source at once
    /// turns on every bit. So a bit wired to another source, or a new bit
    /// left out of the derivation, fails here whatever any adapter reports.
    #[test]
    fn each_capability_source_sets_exactly_its_own_bits() {
        type C = ForgeCapabilities;
        type TurnOn = fn(&mut CapabilitySources);
        let sources: &[(&str, TurnOn, ForgeCapabilities)] = &[
            (
                "notifications",
                |s| _ = s.notifications.get_or_insert_default(),
                C::NOTIFICATIONS,
            ),
            (
                "notifications.unread",
                |s| s.notifications.get_or_insert_default().unread = true,
                C::NOTIFICATIONS | C::NOTIFICATION_UNREAD,
            ),
            (
                "notifications.unsubscribe",
                |s| s.notifications.get_or_insert_default().unsubscribe = true,
                C::NOTIFICATIONS | C::NOTIFICATION_UNSUBSCRIBE,
            ),
            (
                "issues",
                |s| _ = s.issues.get_or_insert_default(),
                C::ISSUES,
            ),
            (
                "issues.close_reasons",
                |s| s.issues.get_or_insert_default().close_reasons = true,
                C::ISSUES | C::ISSUE_CLOSE_REASONS,
            ),
            ("merges", |s| _ = s.merges.get_or_insert_default(), C::MERGE),
            (
                "merges.auto_merge",
                |s| s.merges.get_or_insert_default().auto_merge = true,
                C::MERGE | C::AUTO_MERGE,
            ),
            (
                "merges.admin_bypass",
                |s| s.merges.get_or_insert_default().admin_bypass = true,
                C::MERGE | C::MERGE_ADMIN_BYPASS,
            ),
            // State changes have no bit of their own, only one per transition.
            (
                "change_state",
                |s| _ = s.change_state.get_or_insert_default(),
                C::empty(),
            ),
            (
                "change_state.close",
                |s| s.change_state.get_or_insert_default().close = true,
                C::CHANGE_CLOSE,
            ),
            (
                "change_state.reopen",
                |s| s.change_state.get_or_insert_default().reopen = true,
                C::CHANGE_REOPEN,
            ),
            (
                "change_state.draft",
                |s| s.change_state.get_or_insert_default().draft = true,
                C::DRAFT_TOGGLE,
            ),
            ("releases", |s| s.releases = Some(PhantomData), C::RELEASES),
            ("ci", |s| s.ci = Some(PhantomData), C::CI_CHECKS),
            (
                "reactions",
                |s| s.reactions = Some(PhantomData),
                C::REACTIONS,
            ),
            (
                "history",
                |s| s.history = Some(PhantomData),
                C::HISTORY_SYNC,
            ),
            (
                "remote_files",
                |s| s.remote_files = Some(PhantomData),
                C::REMOTE_FILE_COMMIT,
            ),
            ("stars", |s| s.stars = Some(PhantomData), C::STARS),
            (
                "reviewers",
                |s| s.reviewers = Some(PhantomData),
                C::REQUEST_REVIEWERS,
            ),
            (
                "assignees",
                |s| s.assignees = Some(PhantomData),
                C::ASSIGNEES,
            ),
            ("labels", |s| s.labels = Some(PhantomData), C::LABELS),
            (
                "thread_resolution",
                |s| s.thread_resolution = Some(PhantomData),
                C::THREAD_RESOLUTION,
            ),
            (
                "nested_repo_paths",
                |s| s.nested_repo_paths = true,
                C::NESTED_REPO_PATHS,
            ),
            (
                "core.browse_involvement",
                |s| s.core.browse_involvement = true,
                C::BROWSE_INVOLVEMENT,
            ),
            (
                "core.browse_mentions",
                |s| s.core.browse_mentions = true,
                C::BROWSE_MENTIONS,
            ),
            (
                "core.browse_assigned",
                |s| s.core.browse_assigned = true,
                C::BROWSE_ASSIGNED,
            ),
            (
                "core.browse_text",
                |s| s.core.browse_text = true,
                C::BROWSE_TEXT,
            ),
            (
                "core.browse_all_repos",
                |s| s.core.browse_all_repos = true,
                C::BROWSE_ALL_REPOS,
            ),
            (
                "core.cross_repo_change_request",
                |s| s.core.cross_repo_change_request = true,
                C::CROSS_REPO_CHANGE_REQUEST,
            ),
            (
                "core.author_can_update_change",
                |s| s.core.author_can_update_change = true,
                C::AUTHOR_CAN_UPDATE_CHANGE,
            ),
            (
                "core.inline_multiline_comments",
                |s| s.core.inline_multiline_comments = true,
                C::INLINE_MULTILINE_COMMENTS,
            ),
            (
                "core.suggestions",
                |s| s.core.suggestions = true,
                C::SUGGESTIONS,
            ),
            // The app gates these by each row's own rights, not by a bit.
            (
                "core.edit_description",
                |s| s.core.edit_description = true,
                C::empty(),
            ),
            (
                "core.edit_comments",
                |s| s.core.edit_comments = true,
                C::empty(),
            ),
            (
                "core.delete_comments",
                |s| s.core.delete_comments = true,
                C::empty(),
            ),
            (
                "core.review.approve",
                |s| s.core.review.approve = true,
                C::REVIEW_APPROVE,
            ),
            (
                "core.review.request_changes",
                |s| s.core.review.request_changes = true,
                C::REVIEW_REQUEST_CHANGES,
            ),
            (
                "core.review.batch",
                |s| s.core.review.batch = true,
                C::BATCH_REVIEWS,
            ),
        ];
        assert_eq!(
            derive_capabilities(CapabilitySources::default()),
            C::empty()
        );
        let mut every = CapabilitySources::default();
        for &(name, turn_on, bits) in sources {
            let mut one = CapabilitySources::default();
            turn_on(&mut one);
            assert_eq!(derive_capabilities(one), bits, "{name}");
            turn_on(&mut every);
        }
        assert_eq!(
            derive_capabilities(every),
            C::all(),
            "every capability bit needs a source in derive_capabilities and a row here"
        );
    }

    /// The `BROWSE_*` and `ISSUES` bits the app filters its browse menus by
    /// agree with what `validate_browse` refuses, for every combination of
    /// the sources both read.
    #[test]
    fn browse_bits_agree_with_browse_refusals() {
        let repo = perch_core::RepoKey::new("forge.example", "group/repo").unwrap();
        let queries = [
            (
                ForgeCapabilities::BROWSE_INVOLVEMENT,
                BrowseQuery {
                    repos: vec![repo.clone()],
                    involvement: Involvement::AuthoredByMe,
                    ..Default::default()
                },
            ),
            (
                ForgeCapabilities::BROWSE_MENTIONS,
                BrowseQuery {
                    repos: vec![repo.clone()],
                    involvement: Involvement::MentioningMe,
                    ..Default::default()
                },
            ),
            (
                ForgeCapabilities::BROWSE_ASSIGNED,
                BrowseQuery {
                    repos: vec![repo.clone()],
                    involvement: Involvement::AssignedToMe,
                    ..Default::default()
                },
            ),
            (
                ForgeCapabilities::BROWSE_TEXT,
                BrowseQuery {
                    repos: vec![repo.clone()],
                    text: Some("fix".into()),
                    ..Default::default()
                },
            ),
            (ForgeCapabilities::BROWSE_ALL_REPOS, BrowseQuery::default()),
            (
                ForgeCapabilities::ISSUES,
                BrowseQuery {
                    repos: vec![repo.clone()],
                    kind: Some(ItemKind::Issue),
                    ..Default::default()
                },
            ),
        ];
        for bits in 0..64u8 {
            let sources = CapabilitySources {
                issues: (bits & 1 != 0).then_some(IssueFeatures::default()),
                core: CoreFeatures {
                    browse_all_repos: bits & 2 != 0,
                    browse_involvement: bits & 4 != 0,
                    browse_text: bits & 8 != 0,
                    browse_mentions: bits & 16 != 0,
                    browse_assigned: bits & 32 != 0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let caps = derive_capabilities(sources);
            for (flag, query) in &queries {
                assert_eq!(
                    caps.contains(*flag),
                    browse_refusal(sources.core, sources.issues.is_some(), query).is_none(),
                    "{flag:?} for {query:?} with {sources:?}"
                );
            }
        }
    }

    /// Every combination of the features browsing reads against every
    /// combination of what a query can ask of them: a query is refused
    /// exactly when it needs one the forge lacks.
    #[test]
    fn browse_refusals_follow_the_features_each_query_needs() {
        let repo = perch_core::RepoKey::new("forge.example", "group/repo").unwrap();
        let involvements = [
            Involvement::Any,
            Involvement::AuthoredByMe,
            Involvement::ReviewRequestedFromMe,
            Involvement::AssignedToMe,
            Involvement::MentioningMe,
        ];
        for bits in 0..64u8 {
            let issues = bits & 1 != 0;
            let core = CoreFeatures {
                browse_all_repos: bits & 2 != 0,
                browse_involvement: bits & 4 != 0,
                browse_text: bits & 8 != 0,
                browse_mentions: bits & 16 != 0,
                browse_assigned: bits & 32 != 0,
                ..Default::default()
            };
            for kind in [None, Some(ItemKind::PullRequest), Some(ItemKind::Issue)] {
                for repos in [Vec::new(), vec![repo.clone()]] {
                    for involvement in involvements {
                        for text in [None, Some(""), Some("  "), Some("fix")] {
                            let query = BrowseQuery {
                                repos: repos.clone(),
                                kind,
                                involvement,
                                text: text.map(Into::into),
                                ..Default::default()
                            };
                            let runnable = (kind != Some(ItemKind::Issue) || issues)
                                && (!repos.is_empty() || core.browse_all_repos)
                                && match involvement {
                                    Involvement::Any => true,
                                    Involvement::MentioningMe => core.browse_mentions,
                                    Involvement::AssignedToMe => core.browse_assigned,
                                    _ => core.browse_involvement,
                                }
                                && (text.is_none_or(|t| t.trim().is_empty()) || core.browse_text);
                            assert_eq!(
                                browse_refusal(core, issues, &query).is_none(),
                                runnable,
                                "{query:?} with {core:?}, issues: {issues}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// State, sort and page size are open to every forge, and no feature
    /// outside browsing refuses a browse.
    #[test]
    fn browse_refusals_ignore_what_every_forge_filters_by() {
        let repo = perch_core::RepoKey::new("forge.example", "group/repo").unwrap();
        let unrelated = CoreFeatures {
            cross_repo_change_request: true,
            author_can_update_change: true,
            inline_multiline_comments: true,
            suggestions: true,
            edit_description: true,
            edit_comments: true,
            delete_comments: true,
            review: ReviewFeatures {
                approve: true,
                request_changes: true,
                batch: true,
            },
            ..Default::default()
        };
        for core in [CoreFeatures::default(), unrelated] {
            for state in [
                None,
                Some(FilterState::Open),
                Some(FilterState::Closed),
                Some(FilterState::ClosedOrMerged),
                Some(FilterState::Merged),
                Some(FilterState::All),
            ] {
                for sort in [
                    BrowseSort::UpdatedDesc,
                    BrowseSort::CreatedDesc,
                    BrowseSort::UpdatedAsc,
                    BrowseSort::CreatedAsc,
                ] {
                    let query = BrowseQuery {
                        repos: vec![repo.clone()],
                        kind: Some(ItemKind::PullRequest),
                        state,
                        sort,
                        limit: Some(1),
                        ..Default::default()
                    };
                    assert_eq!(browse_refusal(core, false, &query), None, "{query:?}");
                }
            }
        }
        // A query needing several missing features names the first.
        let query = BrowseQuery {
            kind: Some(ItemKind::Issue),
            involvement: Involvement::MentioningMe,
            text: Some("fix".into()),
            ..Default::default()
        };
        assert_eq!(
            browse_refusal(CoreFeatures::default(), false, &query),
            Some("issue browse")
        );
    }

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
            33,
            "GitHub defaults should contain 33 of the 34 capability bits"
        );
    }
}
