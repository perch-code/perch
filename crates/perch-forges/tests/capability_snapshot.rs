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
fn forge_for(kind: &str, host: &str) -> std::sync::Arc<dyn perch_forge::Forge> {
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
    forge
}

fn capabilities_for(kind: &str, host: &str) -> C {
    perch_forge::capabilities(forge_for(kind, host).as_ref())
}

#[test]
fn optional_traits_and_core_editing_match_the_capability_matrix() {
    for (kind, host, expected) in [
        ("github", "github.com", 16),
        ("github", "ghe.example.com", 16),
        ("gitlab", "gitlab.example.com", 13),
        ("bitbucket_cloud", "bitbucket.org", 9),
        ("bitbucket_data_center", "bb.example.com", 9),
    ] {
        let forge = forge_for(kind, host);
        assert!(!forge.kind().experimental(), "{host}");
        let traits = [
            forge.participants().is_some(),
            forge.releases().is_some(),
            forge.notifications().is_some(),
            forge.issues().is_some(),
            forge.ci().is_some(),
            forge.reactions().is_some(),
            forge.history().is_some(),
            forge.remote_files().is_some(),
            forge.stars().is_some(),
            forge.merges().is_some(),
            forge.reviewers().is_some(),
            forge.assignees().is_some(),
            forge.labels().is_some(),
            forge.change_state().is_some(),
            forge.thread_resolution().is_some(),
            forge.repositories().is_some(),
        ];
        assert_eq!(
            traits.iter().filter(|&&enabled| enabled).count(),
            expected,
            "{host}"
        );
        let core = forge.core_features();
        assert!(
            core.edit_description && core.edit_comments && core.delete_comments,
            "{host}"
        );
    }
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
        | C::LABELS
        | C::CHANGE_CLOSE
        | C::CHANGE_REOPEN
        | C::CROSS_REPO_CHANGE_REQUEST
        | C::MERGE
        | C::AUTHOR_CAN_UPDATE_CHANGE
        | C::ISSUE_CLOSE_REASONS
        | C::NOTIFICATION_UNSUBSCRIBE
        | C::BROWSE_INVOLVEMENT
        | C::BROWSE_MENTIONS
        | C::BROWSE_ASSIGNED
        | C::BROWSE_TEXT
        | C::BROWSE_ALL_REPOS
}

#[test]
fn github_com_capabilities_are_pinned() {
    let caps = capabilities_for("github", "github.com");
    assert_eq!(caps, github());
    assert_eq!(caps.bits(), 0x3_bfff_ffff);
}

#[test]
fn github_enterprise_capabilities_are_pinned() {
    let caps = capabilities_for("github", "ghe.example.com");
    assert_eq!(caps, github());
    assert_eq!(caps.bits(), 0x3_bfff_ffff);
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
            | C::BROWSE_MENTIONS
            | C::BROWSE_ASSIGNED
            | C::BROWSE_TEXT
            | C::BROWSE_ALL_REPOS
            | C::NESTED_REPO_PATHS
    );
    assert_eq!(caps.bits(), 0x1_f8ff_f2fd);
}

fn bitbucket_shared() -> C {
    C::CI_CHECKS
        | C::THREAD_RESOLUTION
        | C::DRAFT_TOGGLE
        | C::REVIEW_APPROVE
        | C::REVIEW_REQUEST_CHANGES
        | C::CHANGE_CLOSE
        | C::AUTHOR_CAN_UPDATE_CHANGE
        | C::SUGGESTIONS
        | C::REMOTE_FILE_COMMIT
        | C::REQUEST_REVIEWERS
        | C::CROSS_REPO_CHANGE_REQUEST
        | C::HISTORY_SYNC
        | C::BROWSE_TEXT
        | C::BROWSE_INVOLVEMENT
        | C::BROWSE_ALL_REPOS
        | C::MERGE
}

#[test]
fn bitbucket_cloud_capabilities_are_pinned() {
    let caps = capabilities_for("bitbucket_cloud", "bitbucket.org");
    assert_eq!(caps, bitbucket_shared() | C::INLINE_MULTILINE_COMMENTS);
    assert_eq!(caps.bits().count_ones(), 17);
}

#[test]
fn bitbucket_data_center_capabilities_are_pinned() {
    let caps = capabilities_for("bitbucket_data_center", "bitbucket.example.com");
    assert_eq!(
        caps,
        bitbucket_shared() | C::BATCH_REVIEWS | C::CHANGE_REOPEN | C::AUTO_MERGE
    );
    assert_eq!(caps.bits().count_ones(), 19);
}
