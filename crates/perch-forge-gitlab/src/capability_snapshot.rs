//! Pins GitLab's exact capability bits in every request-changes probe state.
//! It is a child of the adapter so it can set the private probe state without
//! a request, and it has a file of its own so any change to it stands out from
//! edits to the adapter. The other forge configurations are pinned in
//! `perch-forges/tests/capability_snapshot.rs`.

use std::sync::atomic::Ordering;

use perch_forge::ForgeCapabilities as C;

use crate::{
    GitLabForge, REQUEST_CHANGES_SUPPORTED, REQUEST_CHANGES_UNPROBED, REQUEST_CHANGES_UNSUPPORTED,
};

/// Every bit GitLab advertises whatever its request-changes probe found.
fn without_request_changes() -> C {
    C::NOTIFICATIONS
        | C::BATCH_REVIEWS
        | C::THREAD_RESOLUTION
        | C::SUGGESTIONS
        | C::REACTIONS
        | C::ISSUES
        | C::CI_CHECKS
        | C::DRAFT_TOGGLE
        | C::HISTORY_SYNC
        | C::REMOTE_FILE_COMMIT
        | C::AUTO_MERGE
        | C::INLINE_MULTILINE_COMMENTS
        | C::REVIEW_APPROVE
        | C::REQUEST_REVIEWERS
        | C::ASSIGNEES
        | C::CHANGE_CLOSE
        | C::CHANGE_REOPEN
        | C::CROSS_REPO_CHANGE_REQUEST
        | C::MERGE
        | C::BROWSE_INVOLVEMENT
        | C::BROWSE_MENTIONS
        | C::BROWSE_ASSIGNED
        | C::BROWSE_TEXT
        | C::BROWSE_ALL_REPOS
        | C::NESTED_REPO_PATHS
}

/// Pins the exact bits in each request-changes probe state, set directly
/// so no request is made.
#[test]
fn capabilities_in_each_request_changes_probe_state_are_pinned() {
    let config = perch_core::Config::parse(
        "[forge.providers.gl]\nkind='gitlab'\nhost='gitlab.example.com'\n\
         [forge.providers.gl.auth]\ntoken='fixture'",
    )
    .unwrap();
    let forge = GitLabForge::from_config(&config.forge_by_id("gl").unwrap()).unwrap();
    for (state, expected, bits) in [
        (
            REQUEST_CHANGES_UNPROBED,
            without_request_changes() | C::REVIEW_REQUEST_CHANGES,
            0x1_f8ff_f2fd,
        ),
        (
            REQUEST_CHANGES_SUPPORTED,
            without_request_changes() | C::REVIEW_REQUEST_CHANGES,
            0x1_f8ff_f2fd,
        ),
        (
            REQUEST_CHANGES_UNSUPPORTED,
            without_request_changes(),
            0x1_f8fd_f2fd,
        ),
    ] {
        forge.probed_request_changes.store(state, Ordering::Release);
        let caps = perch_forge::capabilities(&forge);
        assert_eq!(caps, expected, "probe state {state}");
        assert_eq!(caps.bits(), bits, "probe state {state}");
    }
}
