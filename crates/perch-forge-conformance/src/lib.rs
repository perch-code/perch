//! Shared conformance test assertions run against every `Forge`
//! implementation (GitHub, GitLab, Bitbucket Cloud, Bitbucket Data Center).

use perch_core::{
    GitProtocol, IssueCloseReason, ItemKind, MergeMethod, RemoteId, RepoKey, Side, SubjectKey,
    ThreadRef,
};
use perch_forge::{
    BrowseQuery, ChangeStateAction, CreateChangeRequest, DiffAnchor, Forge, ForgeCapabilities,
    ForgeError, InlineCommentDraft, Involvement, MergeForge, MergeOptions, ReviewSubmission,
    ReviewVerdict, ReviewerForge, WebUrlTarget,
};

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

/// Verify what a forge's capabilities depend on beyond their derivation,
/// which `perch_forge::capabilities`'s own tests hold bit by bit: that its
/// `NESTED_REPO_PATHS` bit matches how it parses a nested path, that a
/// sub-trait it returns supports something, and that every operation whose
/// feature the forge reports false fails with `Err(ForgeError::Unsupported(_))`
/// before touching HTTP. (This tests what a missing feature does; positive
/// live behavior is covered by the dialect-specific lifecycle and contract
/// tests.)
pub async fn assert_capability_consistency(forge: &dyn Forge, repo: &RepoKey) {
    let caps = perch_forge::capabilities(forge);
    let core = forge.core_features();
    let notifications = forge.notifications().map(|n| n.features());
    let issues = forge.issues().map(|i| i.features());
    let merges = forge.merges().map(|m| m.features());
    let change_state = forge.change_state().map(|s| s.features());

    // `perch_forge::capabilities` derives every other bit from the accessors
    // and features read above: its sources are typed by the accessor each
    // is read from, and its own tests hold each bit to its source.
    // `NESTED_REPO_PATHS` alone comes from the forge kind's URL dialect, so
    // check that this forge parses a nested path as it claims.
    let nested_remote = format!("https://{}/group/sub/repo.git", repo.host());
    assert_eq!(
        caps.contains(ForgeCapabilities::NESTED_REPO_PATHS),
        forge.parse_remote_url(&nested_remote).is_some(),
        "NESTED_REPO_PATHS must match whether parse_remote_url accepts {nested_remote}"
    );
    // A forge that makes no state transition says so with `None`, not with a
    // sub-trait whose features are all false.
    assert_ne!(
        change_state,
        Some(perch_forge::ChangeStateFeatures::default()),
        "change_state() must be None when it supports no transition"
    );

    let pr = SubjectKey::new(repo.clone(), ItemKind::PullRequest, 1);
    let issue = SubjectKey::new(repo.clone(), ItemKind::Issue, 1);
    let dummy_id = RemoteId::new("1");
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let comment = perch_core::CommentRef {
        subject: pr.clone(),
        kind: perch_core::CommentKind::Conversation,
        id: dummy_id.clone(),
        handle: perch_core::RemoteHandle::new(dummy_id.as_str()),
        thread: None,
    };

    // `browse()` must refuse each query `perch_forge::validate_browse`
    // refuses for this forge, which the checks below try.
    let browse_involvement = BrowseQuery {
        repos: vec![repo.clone()],
        involvement: Involvement::AuthoredByMe,
        ..Default::default()
    };
    let browse_mentions = BrowseQuery {
        repos: vec![repo.clone()],
        involvement: Involvement::MentioningMe,
        ..Default::default()
    };
    let browse_assigned = BrowseQuery {
        repos: vec![repo.clone()],
        involvement: Involvement::AssignedToMe,
        ..Default::default()
    };
    let browse_text = BrowseQuery {
        repos: vec![repo.clone()],
        text: Some("fix".into()),
        ..Default::default()
    };
    let browse_all_repos = BrowseQuery {
        repos: Vec::new(),
        ..Default::default()
    };
    // A forge without a tracker refuses an issue browse rather than quietly
    // answering with change requests.
    let browse_issues = BrowseQuery {
        repos: vec![repo.clone()],
        kind: Some(ItemKind::Issue),
        ..Default::default()
    };

    // Each operation below needs one feature, and must be refused when the
    // forge reports that feature false. Some features have no capability
    // bit (the app gates editing and deleting by each row's own rights), so
    // every check is keyed on the feature itself. A check returns `None` when
    // the forge lacks the sub-trait it calls through: there is nothing to
    // call.
    type AbsentCheckFn<'a> =
        Box<dyn FnOnce() -> perch_forge::BoxFuture<'a, Option<Result<(), ForgeError>>> + 'a>;

    struct AbsentCheck<'a> {
        /// Whether the forge reports the feature the operation needs.
        reported: bool,
        name: &'a str,
        check: AbsentCheckFn<'a>,
    }

    let checks: Vec<AbsentCheck<'_>> = vec![
        AbsentCheck {
            reported: notifications.is_some_and(|n| n.unread),
            name: "mark_read without NotificationFeatures::unread",
            check: Box::new(|| {
                let dummy = &dummy_id;
                Box::pin(async move {
                    let notifs = forge.notifications()?;
                    Some(notifs.mark_read(dummy).await)
                })
            }),
        },
        AbsentCheck {
            reported: notifications.is_some_and(|n| n.unsubscribe),
            name: "ignore without NotificationFeatures::unsubscribe",
            check: Box::new(|| {
                let dummy = &dummy_id;
                Box::pin(async move {
                    let notifs = forge.notifications()?;
                    Some(notifs.ignore(dummy).await)
                })
            }),
        },
        AbsentCheck {
            reported: merges.is_some_and(|m| m.admin_bypass),
            name: "merge_change_request admin_bypass without MergeFeatures::admin_bypass",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move {
                    let merges = forge.merges()?;
                    Some(
                        merges
                            .merge_change_request(
                                pr,
                                MergeOptions {
                                    head_sha: sha.into(),
                                    method: MergeMethod::Merge,
                                    commit_message: None,
                                    auto_merge: false,
                                    delete_source_branch: false,
                                    admin_bypass: true,
                                },
                            )
                            .await
                            .map(|_| ()),
                    )
                })
            }),
        },
        AbsentCheck {
            reported: change_state.is_some_and(|s| s.draft),
            name: "set_change_draft without ChangeStateFeatures::draft",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move {
                    let state = forge.change_state()?;
                    Some(state.set_change_draft(pr, true).await)
                })
            }),
        },
        AbsentCheck {
            reported: change_state.is_some_and(|s| s.draft),
            name: "create_change_request draft without ChangeStateFeatures::draft",
            check: Box::new(|| {
                let repo = repo.clone();
                Box::pin(async move {
                    Some(
                        forge
                            .create_change_request(CreateChangeRequest {
                                repo,
                                title: "draft".into(),
                                body: String::new(),
                                head_branch: "feat".into(),
                                head_repo: None,
                                base_branch: "main".into(),
                                draft: true,
                            })
                            .await
                            .map(|_| ()),
                    )
                })
            }),
        },
        AbsentCheck {
            reported: merges.is_some_and(|m| m.auto_merge),
            name: "merge_change_request auto_merge without MergeFeatures::auto_merge",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move {
                    let merges = forge.merges()?;
                    Some(
                        merges
                            .merge_change_request(
                                pr,
                                MergeOptions {
                                    head_sha: sha.into(),
                                    method: MergeMethod::Merge,
                                    commit_message: None,
                                    auto_merge: true,
                                    delete_source_branch: false,
                                    admin_bypass: false,
                                },
                            )
                            .await
                            .map(|_| ()),
                    )
                })
            }),
        },
        AbsentCheck {
            reported: core.inline_multiline_comments,
            name: "create_inline_comment over lines without CoreFeatures::inline_multiline_comments",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move {
                    Some(
                        forge
                            .create_inline_comment(
                                pr,
                                InlineCommentDraft {
                                    body: "multi".into(),
                                    anchor: DiffAnchor {
                                        path: "a.rs".into(),
                                        old_path: None,
                                        side: Side::Right,
                                        start_line: Some(1),
                                        line: Some(3),
                                        start_side: None,
                                        opposite_line: None,
                                        start_opposite_line: None,
                                        commit_sha: sha.into(),
                                        diff_refs: None,
                                    },
                                },
                            )
                            .await
                            .map(|_| ()),
                    )
                })
            }),
        },
        AbsentCheck {
            reported: core.inline_multiline_comments,
            name: "submit_review over lines without CoreFeatures::inline_multiline_comments",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move {
                    Some(
                        forge
                            .submit_review(
                                pr,
                                ReviewSubmission {
                                    commit_sha: sha.into(),
                                    verdict: ReviewVerdict::Comment,
                                    body: None,
                                    comments: vec![InlineCommentDraft {
                                        body: "multi".into(),
                                        anchor: DiffAnchor {
                                            path: "a.rs".into(),
                                            old_path: None,
                                            side: Side::Right,
                                            start_line: Some(1),
                                            line: Some(3),
                                            start_side: None,
                                            opposite_line: None,
                                            start_opposite_line: None,
                                            commit_sha: sha.into(),
                                            diff_refs: None,
                                        },
                                    }],
                                },
                            )
                            .await
                            .map(|_| ()),
                    )
                })
            }),
        },
        AbsentCheck {
            reported: core.review.approve,
            name: "submit_review Approve without ReviewFeatures::approve",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move {
                    Some(
                        forge
                            .submit_review(
                                pr,
                                ReviewSubmission {
                                    commit_sha: sha.into(),
                                    verdict: ReviewVerdict::Approve,
                                    body: None,
                                    comments: Vec::new(),
                                },
                            )
                            .await
                            .map(|_| ()),
                    )
                })
            }),
        },
        AbsentCheck {
            reported: core.review.request_changes,
            name: "submit_review RequestChanges without ReviewFeatures::request_changes",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move {
                    Some(
                        forge
                            .submit_review(
                                pr,
                                ReviewSubmission {
                                    commit_sha: sha.into(),
                                    verdict: ReviewVerdict::RequestChanges,
                                    body: None,
                                    comments: Vec::new(),
                                },
                            )
                            .await
                            .map(|_| ()),
                    )
                })
            }),
        },
        AbsentCheck {
            reported: change_state.is_some_and(|s| s.close),
            name: "set_change_state Close without ChangeStateFeatures::close",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move {
                    let state = forge.change_state()?;
                    Some(
                        state
                            .set_change_state(pr, ChangeStateAction::Close)
                            .await
                            .map(|_| ()),
                    )
                })
            }),
        },
        AbsentCheck {
            reported: change_state.is_some_and(|s| s.reopen),
            name: "set_change_state Reopen without ChangeStateFeatures::reopen",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move {
                    let state = forge.change_state()?;
                    Some(
                        state
                            .set_change_state(pr, ChangeStateAction::Reopen)
                            .await
                            .map(|_| ()),
                    )
                })
            }),
        },
        AbsentCheck {
            reported: core.cross_repo_change_request,
            name: "create_change_request from another repository without CoreFeatures::cross_repo_change_request",
            check: Box::new(|| {
                let repo = repo.clone();
                Box::pin(async move {
                    let head_repo = RepoKey::new(repo.host(), "other/fork").unwrap();
                    Some(
                        forge
                            .create_change_request(CreateChangeRequest {
                                repo,
                                title: "fork".into(),
                                body: String::new(),
                                head_branch: "feat".into(),
                                head_repo: Some(head_repo),
                                base_branch: "main".into(),
                                draft: false,
                            })
                            .await
                            .map(|_| ()),
                    )
                })
            }),
        },
        AbsentCheck {
            reported: issues.is_some_and(|i| i.close_reasons),
            name: "close_issue NotPlanned without IssueFeatures::close_reasons",
            check: Box::new(|| {
                let issue = &issue;
                Box::pin(async move {
                    let issues = forge.issues()?;
                    Some(
                        issues
                            .close_issue(issue, Some(IssueCloseReason::NotPlanned))
                            .await
                            .map(|_| ()),
                    )
                })
            }),
        },
        AbsentCheck {
            reported: core.browse_text,
            name: "issue_references without CoreFeatures::browse_text",
            check: Box::new(|| {
                Box::pin(
                    async move { Some(forge.issue_references(repo, "fix", 5).await.map(|_| ())) },
                )
            }),
        },
        AbsentCheck {
            reported: core.edit_description,
            name: "update_change_request without CoreFeatures::edit_description",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move {
                    Some(
                        forge
                            .update_change_request(pr, "edited")
                            .await
                            .map(|_| ()),
                    )
                })
            }),
        },
        AbsentCheck {
            reported: core.edit_comments,
            name: "update_comment without CoreFeatures::edit_comments",
            check: Box::new(|| {
                let comment = &comment;
                Box::pin(async move {
                    Some(forge.update_comment(comment, "edited").await.map(|_| ()))
                })
            }),
        },
        AbsentCheck {
            reported: core.delete_comments,
            name: "delete_comment without CoreFeatures::delete_comments",
            check: Box::new(|| {
                let comment = &comment;
                Box::pin(async move { Some(forge.delete_comment(comment).await) })
            }),
        },
        AbsentCheck {
            reported: core.browse_involvement,
            name: "browse by involvement without CoreFeatures::browse_involvement",
            check: Box::new(|| {
                let query = &browse_involvement;
                Box::pin(async move { Some(forge.browse(query, None).await.map(|_| ())) })
            }),
        },
        AbsentCheck {
            reported: core.browse_mentions,
            name: "browse by mentions without CoreFeatures::browse_mentions",
            check: Box::new(|| {
                let query = &browse_mentions;
                Box::pin(async move { Some(forge.browse(query, None).await.map(|_| ())) })
            }),
        },
        AbsentCheck {
            reported: core.browse_assigned,
            name: "browse by assigned without CoreFeatures::browse_assigned",
            check: Box::new(|| {
                let query = &browse_assigned;
                Box::pin(async move { Some(forge.browse(query, None).await.map(|_| ())) })
            }),
        },
        AbsentCheck {
            reported: core.browse_text,
            name: "browse by text without CoreFeatures::browse_text",
            check: Box::new(|| {
                let query = &browse_text;
                Box::pin(async move { Some(forge.browse(query, None).await.map(|_| ())) })
            }),
        },
        AbsentCheck {
            reported: core.browse_all_repos,
            name: "browse without a repository without CoreFeatures::browse_all_repos",
            check: Box::new(|| {
                let query = &browse_all_repos;
                Box::pin(async move { Some(forge.browse(query, None).await.map(|_| ())) })
            }),
        },
        AbsentCheck {
            reported: issues.is_some(),
            name: "an issue browse without issues()",
            check: Box::new(|| {
                let query = &browse_issues;
                Box::pin(async move { Some(forge.browse(query, None).await.map(|_| ())) })
            }),
        },
    ];

    for entry in checks {
        if entry.reported {
            continue;
        }
        if let Some(outcome) = (entry.check)().await {
            assert!(
                matches!(outcome, Err(ForgeError::Unsupported(_))),
                "{} must fail with Err(ForgeError::Unsupported(_)), got {outcome:?}",
                entry.name
            );
        }
    }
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

/// Exercise a provider's returned identities through a complete inline and
/// conversation discussion, verifying receipt `RemoteId` parity with `fetch_discussion`.
///
/// Every mutation acts on a ref built from the rows `fetch_discussion` returns,
/// as the engine acts on what it kept, never on the receipt the write returned:
/// the adapter must act from the row's `RemoteId` and handle alone. Each
/// receipt's handles must name the rows it names, since the cache keeps them
/// and the engine acts on them until the next read; a receipt that names its
/// thread by another handle than a read does is replied to by that handle
/// too. Each mutation the forge supports is exercised. Thread resolution is
/// tried only where `thread_resolution()` hands one out, and reactions only
/// where `reactions()` does; an edit or delete the forge does not support
/// must say so with `Unsupported`. Deleting the description, which no forge
/// does, or editing it as a comment rather than through its subject, must be
/// refused as `InvalidRequest`.
pub async fn assert_discussion_write_contract(
    forge: &dyn Forge,
    key: &SubjectKey,
    anchor: perch_forge::DiffAnchor,
) {
    use perch_core::{CommentRef, Discussion};
    use perch_forge::{InlineCommentDraft, PostedCommentData, ReviewSubmission, ReviewVerdict};
    // The row a receipt names, found by its `RemoteId`, as a ref built from
    // that row. A receipt without the handle a read lists may stand its
    // `RemoteId` in for it, which its adapter must then act on.
    let fetched_ref = |read: &Discussion, receipt: &CommentRef| -> CommentRef {
        let fetched = read
            .comment_ref(key, receipt.id.as_str(), receipt.kind)
            .unwrap_or_else(|| {
                panic!(
                    "fetch_discussion must list {:?} {} with its handle",
                    receipt.kind, receipt.id
                )
            });
        assert_eq!(
            fetched.id, receipt.id,
            "the fetched row must carry the receipt's RemoteId"
        );
        assert_eq!(fetched.subject, *key);
        assert!(
            fetched.handle == receipt.handle || receipt.handle.as_str() == receipt.id.as_str(),
            "the receipt for {} must carry its row's handle {} or its RemoteId, not {}",
            receipt.id,
            fetched.handle,
            receipt.handle
        );
        fetched
    };
    // The thread a receipt says its write created or joined must be the
    // fetched one, by `RemoteId` and by handle (or its `RemoteId` in its
    // place, which `reply_by_receipt` then replies by).
    let same_thread = |receipt: &CommentRef, fetched: &ThreadRef, write: &str| {
        let named = receipt
            .thread
            .as_ref()
            .unwrap_or_else(|| panic!("{write} receipt must carry its thread"));
        assert_eq!(named.subject, *key);
        assert_eq!(named.id, fetched.id, "{write} receipt names another thread");
        assert!(
            named.handle == fetched.handle || named.handle.as_str() == named.id.as_str(),
            "{write} receipt must carry its thread's handle {} or its RemoteId, not {}",
            fetched.handle,
            named.handle
        );
    };

    let posted = forge
        .create_inline_comment(
            key,
            InlineCommentDraft {
                anchor: anchor.clone(),
                body: "contract thread".into(),
            },
        )
        .await
        .unwrap();
    let Some(PostedCommentData::Inline(root)) = &posted.data else {
        panic!("an inline write must return its persisted row")
    };
    assert!(root.id > 0 && !root.user.is_empty());
    assert_eq!(root.remote_id.as_ref(), Some(&posted.target.id));
    assert_eq!(posted.target.subject, *key);
    let read = forge.fetch_discussion(key).await.unwrap();
    // A description is edited through its subject, never deleted, so
    // deleting one, or editing it as a comment, is a caller bug rather than
    // a missing feature.
    if let Some(body) = read
        .target_key()
        .and_then(|id| read.comment_ref(key, id, perch_core::CommentKind::PullRequestBody))
    {
        let outcome = forge.delete_comment(&body).await;
        assert!(
            matches!(outcome, Err(ForgeError::InvalidRequest(_))),
            "deleting a description must fail with InvalidRequest, got {outcome:?}"
        );
        let outcome = forge.update_comment(&body, "contract edit").await;
        assert!(
            matches!(outcome, Err(ForgeError::InvalidRequest(_))),
            "editing a description as a comment must fail with InvalidRequest, got {outcome:?}"
        );
    }
    let remote = fetched_ref(&read, &posted.target);
    let thread = remote
        .thread
        .clone()
        .expect("an inline root's fetched row must name its thread");
    assert_eq!(thread.subject, *key);
    assert_eq!(thread.id, posted.target.id, "a thread is named by its root");
    same_thread(&posted.target, &thread, "an inline");
    reply_by_receipt(forge, &posted.target, &thread, "an inline").await;

    let reply = forge
        .reply_to_discussion(&thread, "contract reply")
        .await
        .unwrap();
    assert_eq!(reply.target.subject, *key);
    assert_ne!(reply.target.id, posted.target.id);
    same_thread(&reply.target, &thread, "a reply");
    reply_by_receipt(forge, &reply.target, &thread, "a reply").await;
    let read = forge.fetch_discussion(key).await.unwrap();
    let reply_ref = fetched_ref(&read, &reply.target);
    assert_eq!(reply_ref.thread.as_ref().map(|t| &t.id), Some(&thread.id));

    assert_thread_resolution(forge, &thread).await;
    assert_comment_mutations(forge, &reply_ref).await;

    let conv = forge
        .create_conversation_comment(key, "contract conversation")
        .await
        .unwrap();
    assert_eq!(conv.target.subject, *key);
    if let Some(PostedCommentData::Conversation(row)) = &conv.data {
        assert_eq!(row.remote_id.as_ref(), Some(&conv.target.id));
    }
    let read = forge.fetch_discussion(key).await.unwrap();
    let conv_ref = fetched_ref(&read, &conv.target);
    assert_comment_mutations(forge, &conv_ref).await;

    let submitted = forge
        .submit_review(
            key,
            ReviewSubmission {
                verdict: ReviewVerdict::Comment,
                body: Some("contract review".into()),
                commit_sha: anchor.commit_sha.clone(),
                comments: vec![InlineCommentDraft {
                    anchor,
                    body: "contract batch".into(),
                }],
            },
        )
        .await
        .unwrap();
    assert!(
        submitted.target.is_some() || submitted.summary.is_some(),
        "submitted review must return target or summary receipt"
    );
    let read = forge.fetch_discussion(key).await.unwrap();
    if let Some(target) = &submitted.target {
        fetched_ref(&read, target);
    }
    if let Some(summary) = &submitted.summary {
        fetched_ref(&read, &summary.target);
    }
    for comment in submitted.comments.iter().flatten() {
        fetched_ref(&read, &comment.target);
    }
}

/// Reply to the thread `receipt` names, where it names it by another handle
/// than `fetched`, the thread as a read lists it: the cache keeps a receipt's
/// thread handle and the engine replies by it until the next read, so the
/// adapter must take a reply by it.
async fn reply_by_receipt(
    forge: &dyn Forge,
    receipt: &perch_core::CommentRef,
    fetched: &ThreadRef,
    write: &str,
) {
    let Some(named) = receipt
        .thread
        .as_ref()
        .filter(|named| named.handle != fetched.handle)
    else {
        return;
    };
    let reply = forge
        .reply_to_discussion(named, "contract reply")
        .await
        .unwrap_or_else(|e| {
            panic!(
                "{write} receipt's thread handle {} must take a reply: {e}",
                named.handle
            )
        });
    assert_eq!(
        reply.target.thread.as_ref().map(|t| &t.id),
        Some(&fetched.id),
        "a reply by {write} receipt's thread handle must join that thread"
    );
}

/// Edit, react to and delete `target`, a ref built from a fetched row, each
/// as far as `forge` supports it. Reactions are tried only where
/// `reactions()` hands them out; an edit or delete that `core_features()`
/// says the forge does not make must answer `Unsupported`.
pub async fn assert_comment_mutations(forge: &dyn Forge, target: &perch_core::CommentRef) {
    let features = forge.core_features();
    let edited = forge.update_comment(target, "contract edit").await;
    let current = if features.edit_comments {
        let edited = edited.unwrap();
        assert_eq!(edited.target.id, target.id);
        assert_eq!(edited.target.subject, target.subject);
        assert_eq!(edited.target.kind, target.kind);
        assert_eq!(edited.body, "contract edit");
        edited.target
    } else {
        assert!(matches!(edited, Err(ForgeError::Unsupported(_))));
        target.clone()
    };
    if let Some(reactions) = forge.reactions() {
        for add in [true, false] {
            reactions
                .set_reaction(&current, perch_core::ReactionKind::Heart, add)
                .await
                .unwrap();
        }
    }
    let deleted = forge.delete_comment(&current).await;
    if features.delete_comments {
        deleted.unwrap();
    } else {
        assert!(matches!(deleted, Err(ForgeError::Unsupported(_))));
    }
}

/// Resolve `thread` and reopen it where `forge` resolves threads. One that
/// does not has no `thread_resolution()` to ask, so there is nothing to try.
pub async fn assert_thread_resolution(forge: &dyn Forge, thread: &ThreadRef) {
    let Some(resolution) = forge.thread_resolution() else {
        return;
    };
    for resolved in [true, false] {
        let answer = resolution.set_discussion_resolved(thread, resolved).await;
        assert_eq!(answer.unwrap(), resolved);
    }
}

/// Verify that a target of the wrong kind is refused as a caller bug, with
/// `InvalidRequest`, whatever the forge's features say: a description named
/// to `update_comment` (it is edited through its subject) or to
/// `delete_comment` (it is never deleted), a review named to `delete_comment`,
/// a comment on an issue where the forge has no issues, and an issue's thread
/// named to `set_discussion_resolved` where the forge resolves threads. Each
/// is a mistake the adapter can see without asking the server. The refs carry
/// a placeholder `RemoteId`, which an adapter may refuse first instead, as the
/// same kind of caller bug.
pub async fn assert_wrong_kinds_are_invalid_requests(forge: &dyn Forge, repo: &RepoKey) {
    use perch_core::{CommentKind, CommentRef, RemoteHandle};
    let pr = SubjectKey::new(repo.clone(), ItemKind::PullRequest, 1);
    let issue = SubjectKey::new(repo.clone(), ItemKind::Issue, 1);
    let comment = |subject: &SubjectKey, kind: CommentKind| CommentRef {
        subject: subject.clone(),
        kind,
        id: RemoteId::new("1"),
        handle: RemoteHandle::new("1"),
        thread: None,
    };
    let invalid = |what: String, outcome: Result<(), ForgeError>| {
        assert!(
            matches!(outcome, Err(ForgeError::InvalidRequest(_))),
            "{what} must fail with InvalidRequest, got {outcome:?}"
        );
    };
    let mut edits = vec![
        comment(&pr, CommentKind::PullRequestBody),
        comment(&issue, CommentKind::IssueBody),
    ];
    let mut deletes = vec![
        comment(&pr, CommentKind::PullRequestBody),
        comment(&issue, CommentKind::IssueBody),
        comment(&pr, CommentKind::Review),
    ];
    if forge.issues().is_none() {
        edits.push(comment(&issue, CommentKind::Conversation));
        deletes.push(comment(&issue, CommentKind::Conversation));
    }
    for target in &edits {
        invalid(
            format!(
                "update_comment of a {:?} on a {:?}",
                target.kind, target.subject.kind
            ),
            forge.update_comment(target, "edited").await.map(|_| ()),
        );
    }
    for target in &deletes {
        invalid(
            format!(
                "delete_comment of a {:?} on a {:?}",
                target.kind, target.subject.kind
            ),
            forge.delete_comment(target).await,
        );
    }
    if let Some(resolution) = forge.thread_resolution() {
        let thread = ThreadRef {
            subject: issue,
            id: RemoteId::new("1"),
            handle: RemoteHandle::new("1"),
        };
        for resolved in [true, false] {
            invalid(
                format!("set_discussion_resolved({resolved}) of an issue's thread"),
                resolution
                    .set_discussion_resolved(&thread, resolved)
                    .await
                    .map(|_| ()),
            );
        }
    }
}

/// Update the change request description and verify the saved body.
pub async fn assert_change_description_update(
    forge: &dyn Forge,
    key: &SubjectKey,
    description: &str,
) {
    let changed = forge.update_change_request(key, description).await.unwrap();
    assert_eq!(changed.body, description);
}

/// Request and clear reviewers on a change request (`REQUEST_REVIEWERS`).
/// Taking the sub-trait means a forge without reviewer requests cannot be
/// passed in at all.
pub async fn assert_requested_reviewers_lifecycle(
    reviewers: &dyn ReviewerForge,
    key: &SubjectKey,
    reviewer: &str,
) {
    reviewers
        .set_requested_reviewers(key, &[reviewer.to_owned()])
        .await
        .unwrap();
    let pull = reviewers.fetch_change_request(key).await.unwrap();
    assert_eq!(pull.requested_reviewers.len(), 1);
    assert!(pull.requested_reviewers[0]
        .login
        .eq_ignore_ascii_case(reviewer));
    reviewers.set_requested_reviewers(key, &[]).await.unwrap();
    assert!(reviewers
        .fetch_change_request(key)
        .await
        .unwrap()
        .requested_reviewers
        .is_empty());
}

/// Close an open change request and confirm it transitions to closed (`CHANGE_CLOSE`).
pub async fn assert_change_close_lifecycle(forge: &dyn Forge, key: &SubjectKey) {
    forge
        .change_state()
        .expect("closing needs change_state()")
        .set_change_state(key, ChangeStateAction::Close)
        .await
        .unwrap();
    assert!(!forge.fetch_change_request(key).await.unwrap().is_open());
}

/// Reopen a closed change request and confirm it transitions to open (`CHANGE_REOPEN`).
pub async fn assert_change_reopen_lifecycle(forge: &dyn Forge, key: &SubjectKey) {
    forge
        .change_state()
        .expect("reopening needs change_state()")
        .set_change_state(key, ChangeStateAction::Reopen)
        .await
        .unwrap();
    assert!(forge.fetch_change_request(key).await.unwrap().is_open());
}

/// Toggle draft status on an open change request and restore its non-draft state (`DRAFT_TOGGLE`).
pub async fn assert_change_draft_toggle(forge: &dyn Forge, key: &SubjectKey) {
    let state = forge
        .change_state()
        .expect("toggling drafts needs change_state()");
    for draft in [true, false] {
        state.set_change_draft(key, draft).await.unwrap();
        assert_eq!(forge.fetch_change_request(key).await.unwrap().draft, draft);
    }
}

/// Exercise lifecycle transitions on a disposable, open change request.
pub async fn assert_change_lifecycle(
    forge: &dyn Forge,
    key: &SubjectKey,
    description: &str,
    reviewer: &str,
) {
    let state = forge
        .change_state()
        .map(|s| s.features())
        .unwrap_or_default();
    if forge.core_features().edit_description {
        assert_change_description_update(forge, key, description).await;
    }
    if let Some(reviewers) = forge.reviewers() {
        assert_requested_reviewers_lifecycle(reviewers, key, reviewer).await;
    }
    if state.close {
        assert_change_close_lifecycle(forge, key).await;
    }
    if state.reopen {
        assert_change_reopen_lifecycle(forge, key).await;
    }
}

/// Verify a confirmed immediate merge. A queued change cannot claim a merge SHA.
pub async fn assert_merge_contract(
    merges: &dyn MergeForge,
    key: &SubjectKey,
    opts: perch_forge::MergeOptions,
) -> perch_core::MergeResult {
    assert!(!opts.auto_merge);
    let result = merges.merge_change_request(key, opts).await.unwrap();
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

/// Verify `NotificationForge::ignore` unsubscribes and marks `thread_id` done
/// so it leaves the inbox when `NotificationFeatures::unsubscribe` is
/// reported, and returns `Err(ForgeError::Unsupported(_))` otherwise.
pub async fn assert_notification_ignore_contract(forge: &dyn Forge, thread_id: &RemoteId) {
    let Some(notifs) = forge.notifications() else {
        return;
    };
    if !notifs.features().unsubscribe {
        assert!(
            matches!(
                notifs.ignore(thread_id).await,
                Err(ForgeError::Unsupported(_))
            ),
            "forges whose notifications cannot unsubscribe must reject ignore() with Unsupported"
        );
        return;
    }

    let before = notifs
        .poll_notifications(None)
        .await
        .expect("poll_notifications() before ignore() should succeed");
    let perch_forge::Conditional::Changed { value, .. } = before.threads else {
        panic!("expected changed notification poll before ignore()");
    };
    assert!(
        value.iter().any(|t| t.id == thread_id.as_str()),
        "thread {} must be present in inbox before ignore()",
        thread_id
    );

    notifs
        .ignore(thread_id)
        .await
        .expect("ignore() should unsubscribe and mark notification done");

    let after = notifs
        .poll_notifications(None)
        .await
        .expect("poll_notifications() after ignore() should succeed");
    let perch_forge::Conditional::Changed { value, .. } = after.threads else {
        panic!("expected changed notification poll after ignore()");
    };
    assert!(
        value.iter().all(|t| t.id != thread_id.as_str()),
        "ignored thread {} must be marked done and absent from inbox after ignore()",
        thread_id
    );
}
