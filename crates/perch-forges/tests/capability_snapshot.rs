//! Pins the exact capability bits each built-in adapter advertises, so moving
//! a flag from a hand-written declaration to a sub-trait or a features struct
//! cannot silently change what the engine and app are told. GitLab's probed
//! request-changes states are pinned in
//! `perch-forge-gitlab/src/capability_snapshot.rs`, which can set the private
//! probe state directly.

use perch_core::Config;
use perch_forge::ForgeCapabilities as C;

/// Build the provider `kind` at `host` the way the engine does, with a fixed
/// token so nothing is resolved from the environment or the network.
fn capabilities_for(kind: &str, host: &str) -> C {
    let config = Config::parse(&format!(
        "[forge.providers.under_test]\nkind='{kind}'\nhost='{host}'\n\
         [forge.providers.under_test.auth]\ntoken='fixture'"
    ))
    .unwrap();
    let forge_config = config.forge_by_id("under_test").unwrap();
    let forge = perch_forges::default_drivers()
        .build(&forge_config)
        .unwrap()
        .expect("a configured forge with credentials builds");
    assert_eq!(forge.kind(), forge_config.connection.kind);
    assert_eq!(forge.host(), host);
    perch_forge::capabilities(&*forge)
}

fn github() -> C {
    C::NOTIFICATIONS
        | C::NOTIFICATION_UNREAD
        | C::BATCH_REVIEWS
        | C::THREAD_RESOLUTION
        | C::SUGGESTIONS
        | C::REACTIONS
        | C::ISSUES
        | C::CI_CHECKS
        | C::MERGE_ADMIN_BYPASS
        | C::DRAFT_TOGGLE
        | C::STARS
        | C::RELEASES
        | C::HISTORY_SYNC
        | C::REMOTE_FILE_COMMIT
        | C::AUTO_MERGE
        | C::INLINE_MULTILINE_COMMENTS
        | C::REVIEW_APPROVE
        | C::REVIEW_REQUEST_CHANGES
        | C::REQUEST_REVIEWERS
        | C::ASSIGNEES
        | C::CHANGE_CLOSE
        | C::CHANGE_REOPEN
        | C::CROSS_REPO_CHANGE_REQUEST
        | C::MERGE
        | C::AUTHOR_CAN_UPDATE_CHANGE
        | C::ISSUE_CLOSE_REASONS
        | C::NOTIFICATION_UNSUBSCRIBE
        | C::BROWSE_INVOLVEMENT
        | C::BROWSE_TEXT
        | C::BROWSE_ALL_REPOS
}

#[test]
fn github_com_capabilities_are_pinned() {
    let caps = capabilities_for("github", "github.com");
    assert_eq!(caps, github());
    assert_eq!(caps.bits(), 0x3fff_ffff);
}

#[test]
fn github_enterprise_capabilities_are_pinned() {
    let caps = capabilities_for("github", "ghe.example.com");
    assert_eq!(caps, github());
    assert_eq!(caps.bits(), 0x3fff_ffff);
}

#[test]
fn gitlab_capabilities_before_the_probe_are_pinned() {
    let caps = capabilities_for("gitlab", "gitlab.example.com");
    assert_eq!(
        caps,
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
            | C::REVIEW_REQUEST_CHANGES
            | C::REQUEST_REVIEWERS
            | C::ASSIGNEES
            | C::CHANGE_CLOSE
            | C::CHANGE_REOPEN
            | C::CROSS_REPO_CHANGE_REQUEST
            | C::MERGE
            | C::BROWSE_INVOLVEMENT
            | C::BROWSE_TEXT
            | C::BROWSE_ALL_REPOS
            | C::NESTED_REPO_PATHS
    );
    assert_eq!(caps.bits(), 0x78ff_f2fd);
}

#[test]
fn bitbucket_cloud_capabilities_are_pinned() {
    let caps = capabilities_for("bitbucket_cloud", "bitbucket.org");
    assert_eq!(
        caps,
        C::THREAD_RESOLUTION
            | C::CI_CHECKS
            | C::DRAFT_TOGGLE
            | C::REVIEW_APPROVE
            | C::REVIEW_REQUEST_CHANGES
            | C::CHANGE_CLOSE
            | C::AUTHOR_CAN_UPDATE_CHANGE
    );
    assert_eq!(caps.bits(), 0x0113_0288);
}

#[test]
fn bitbucket_data_center_capabilities_are_pinned() {
    let caps = capabilities_for("bitbucket_data_center", "bitbucket.example.com");
    assert_eq!(caps, C::CI_CHECKS);
    assert_eq!(caps.bits(), 0x80);
}
