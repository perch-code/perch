//! Shared conformance test assertions run against every `Forge`
//! implementation (GitHub, GitLab, Bitbucket Cloud, Bitbucket Data Center).

use perch_core::{GitProtocol, ItemKind, RepoKey, SubjectKey};
use perch_forge::{BrowseQuery, Forge, ForgeCapabilities, Involvement, WebUrlTarget};

/// Verify identity, remote URL parsing, clone URL generation, and browser URL
/// round-tripping for a forge implementation.
pub fn assert_url_and_identity_contract(forge: &dyn Forge, repo: &RepoKey, change_number: u64) {
    assert!(
        forge.host().eq_ignore_ascii_case(repo.host()),
        "test repo host {} must match forge host {}",
        repo.host(),
        forge.host()
    );

    for proto in [GitProtocol::Ssh, GitProtocol::Https] {
        let clone_url = forge.clone_url(repo, proto);
        let parsed = forge.parse_remote_url(&clone_url);
        assert_eq!(
            parsed.as_ref(),
            Some(repo),
            "clone_url({proto:?}) = {clone_url:?} must round-trip through parse_remote_url"
        );
    }

    let subject = SubjectKey::new(repo.clone(), ItemKind::PullRequest, change_number);
    let web_url = forge.web_url(&WebUrlTarget::Subject(subject.clone()));
    let parsed = forge.parse_web_url(&web_url);
    assert_eq!(
        parsed.as_ref().map(|p| &p.subject),
        Some(&subject),
        "web_url = {web_url:?} must round-trip through parse_web_url"
    );

    let sha = "0123456789abcdef0123456789abcdef01234567";
    let ref_spec = forge.change_ref_spec(change_number, sha).unwrap();
    assert_eq!(ref_spec.fallback_sha(), sha);
}

/// Verify capability flag consistency: optional sub-trait accessors must match
/// advertised `ForgeCapabilities` bits.
pub fn assert_capability_consistency(forge: &dyn Forge) {
    let caps = forge.capabilities();
    assert_eq!(
        caps.contains(ForgeCapabilities::RELEASES),
        forge.releases().is_some(),
        "RELEASES bit must match releases()"
    );
    assert_eq!(
        caps.contains(ForgeCapabilities::NOTIFICATIONS),
        forge.notifications().is_some(),
        "NOTIFICATIONS bit must match notifications()"
    );
    assert_eq!(
        caps.contains(ForgeCapabilities::ISSUES),
        forge.issues().is_some(),
        "ISSUES bit must match issues()"
    );
    assert_eq!(
        caps.contains(ForgeCapabilities::CI_CHECKS),
        forge.ci().is_some(),
        "CI_CHECKS bit must match ci()"
    );
    assert_eq!(
        caps.contains(ForgeCapabilities::REACTIONS),
        forge.reactions().is_some(),
        "REACTIONS bit must match reactions()"
    );
    assert_eq!(
        caps.contains(ForgeCapabilities::HISTORY_SYNC),
        forge.history().is_some(),
        "HISTORY_SYNC bit must match history()"
    );
    assert_eq!(
        caps.contains(ForgeCapabilities::REMOTE_FILE_COMMIT),
        forge.remote_files().is_some(),
        "REMOTE_FILE_COMMIT bit must match remote_files()"
    );
    assert_eq!(
        caps.contains(ForgeCapabilities::STARS),
        forge.stars().is_some(),
        "STARS bit must match stars()"
    );
}

/// Verify core read-path operations against a forge wired to a mock server:
/// `viewer`, `fetch_change_request`, `fetch_discussion`, and `browse`.
pub async fn assert_core_read_contract(forge: &dyn Forge, subject: &SubjectKey) {
    let viewer = forge.viewer().await.expect("viewer() should succeed");
    assert!(!viewer.login.is_empty(), "viewer login must be non-empty");

    let cr = forge
        .fetch_change_request(subject)
        .await
        .expect("fetch_change_request() should succeed");
    assert_eq!(cr.number, subject.number);
    assert_eq!(cr.repo, subject.repo);
    assert!(!cr.title.is_empty());

    let disc = forge
        .fetch_discussion(subject)
        .await
        .expect("fetch_discussion() should succeed");
    assert!(!disc.body.is_empty() || !disc.comments.is_empty() || !disc.review_comments.is_empty());

    let page = forge
        .browse(
            &BrowseQuery {
                repos: vec![subject.repo.clone()],
                kind: Some(ItemKind::PullRequest),
                involvement: Involvement::Any,
                limit: Some(10),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("browse() should succeed");
    assert!(page.hits.iter().all(|hit| hit.repo == subject.repo));
    assert!(
        !page.hits.is_empty(),
        "browse() should return at least one change request"
    );
}

mod transport;
pub use transport::assert_transport_contract;

/// Exercise a provider's returned identities through a complete inline discussion.
pub async fn assert_discussion_write_contract(
    forge: &dyn Forge,
    key: &SubjectKey,
    anchor: perch_forge::DiffAnchor,
) {
    use perch_core::CommentKind;
    use perch_forge::{InlineCommentDraft, PostedCommentData};
    let posted = forge
        .create_inline_comment(
            key,
            InlineCommentDraft {
                anchor,
                body: "contract thread".into(),
            },
        )
        .await
        .unwrap();
    let Some(PostedCommentData::Inline(root)) = posted.data else {
        panic!("an inline write must return its persisted row")
    };
    assert!(root.id > 0 && !root.node_id.is_empty() && !root.user.is_empty());
    assert_eq!(posted.target.native_id, Some(root.id));
    assert_eq!(posted.target.subject, *key);
    let read = forge.fetch_discussion(key).await.unwrap();
    let remote = read
        .comment_ref(key, &root.node_id, CommentKind::Line)
        .unwrap();
    assert_eq!(remote.comment_id, posted.target.comment_id);
    let thread = remote.discussion.unwrap();
    assert_eq!(thread.subject, *key);
    let reply = forge
        .reply_to_discussion(&thread, "contract reply")
        .await
        .unwrap();
    assert_eq!(reply.target.subject, *key);
    assert_ne!(reply.target.native_id, posted.target.native_id);
    assert!(forge.set_discussion_resolved(&thread, true).await.unwrap());
    let edited = forge
        .update_comment(&reply.target, "contract edit")
        .await
        .unwrap();
    assert_eq!(edited.target, reply.target);
    assert_eq!(edited.body, "contract edit");
    if let Some(reactions) = forge.reactions() {
        for add in [true, false] {
            reactions
                .set_reaction(&reply.target, perch_core::ReactionKind::Heart, add)
                .await
                .unwrap();
        }
    }
    forge.delete_comment(&reply.target).await.unwrap();
}

/// Exercise lifecycle transitions on a disposable, open change request.
pub async fn assert_change_lifecycle(
    forge: &dyn Forge,
    key: &SubjectKey,
    description: &str,
    reviewer: &str,
) {
    use perch_forge::ChangeStateAction;
    let changed = forge.update_change_request(key, description).await.unwrap();
    assert_eq!(changed.body, description);
    forge
        .set_requested_reviewers(key, &[reviewer.to_owned()])
        .await
        .unwrap();
    let pull = forge.fetch_change_request(key).await.unwrap();
    assert_eq!(pull.requested_reviewers.len(), 1);
    assert!(pull.requested_reviewers[0]
        .login
        .eq_ignore_ascii_case(reviewer));
    forge.set_requested_reviewers(key, &[]).await.unwrap();
    assert!(forge
        .fetch_change_request(key)
        .await
        .unwrap()
        .requested_reviewers
        .is_empty());
    for (action, open) in [
        (ChangeStateAction::Close, false),
        (ChangeStateAction::Reopen, true),
    ] {
        forge.set_change_state(key, action).await.unwrap();
        assert_eq!(
            forge.fetch_change_request(key).await.unwrap().is_open(),
            open
        );
    }
}

/// Verify a confirmed immediate merge. A queued change cannot claim a merge SHA.
pub async fn assert_merge_contract(
    forge: &dyn Forge,
    key: &SubjectKey,
    opts: perch_forge::MergeOptions,
) -> perch_core::MergeResult {
    assert!(!opts.auto_merge);
    let result = forge.merge_change_request(key, opts).await.unwrap();
    assert!(result.merged);
    assert!(result
        .sha
        .as_ref()
        .is_some_and(|s| perch_core::ChangeRefSpec::sha_only(s).is_ok()));
    result
}

/// Follow the provider's continuation on a fixture with an exact expected order.
/// The subjects may span projects or kinds and the supplied page limit should
/// force at least two pages.
pub async fn assert_browse_pagination(
    forge: &dyn Forge,
    query: &BrowseQuery,
    expected: &[perch_core::SubjectKey],
) {
    let mut cursor = None;
    let mut visited = std::collections::HashSet::new();
    let mut actual = Vec::new();
    loop {
        let page = forge
            .browse(query, cursor.as_deref())
            .await
            .expect("browse fixture");
        assert!(page.hits.len() <= query.page_size().unwrap() as usize);
        actual.extend(
            page.hits
                .into_iter()
                .map(|row| perch_core::SubjectKey::new(row.repo, row.kind, row.number)),
        );
        cursor = page.next_cursor;
        let Some(value) = &cursor else { break };
        assert!(visited.insert(value.clone()), "browse cursor cycle");
        assert!(visited.len() <= expected.len(), "too many pages");
    }
    assert!(!visited.is_empty(), "fixture must exercise continuation");
    assert_eq!(actual, expected);
}
