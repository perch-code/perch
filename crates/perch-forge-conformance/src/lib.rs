//! Shared conformance test assertions run against every `Forge`
//! implementation (GitHub, GitLab, Bitbucket Cloud, Bitbucket Data Center).

use perch_core::{
    DiscussionHandle, GitProtocol, IssueCloseReason, ItemKind, MergeMethod, RemoteId, RepoKey,
    Side, SubjectKey,
};
use perch_forge::{
    BrowseQuery, ChangeStateAction, CreateChangeRequest, DiffAnchor, Forge, ForgeCapabilities,
    ForgeError, InlineCommentDraft, Involvement, MergeOptions, ReviewSubmission, ReviewVerdict,
    WebUrlTarget,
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

/// Verify absent-flag capability consistency across `ForgeCapabilities`:
/// optional sub-trait accessors must match their bits, `validate_browse`
/// must agree with `BROWSE_*`, and every absent capability's method must
/// fail with `Err(ForgeError::Unsupported(_))` before touching HTTP.
/// (This tests absent-flag behavior; positive live behavior is covered by
/// the dialect-specific lifecycle and contract tests.)
pub async fn assert_capability_consistency(forge: &dyn Forge, repo: &RepoKey) {
    let caps = forge.capabilities();

    let sub_traits: &[(ForgeCapabilities, bool, &str)] = &[
        (
            ForgeCapabilities::RELEASES,
            forge.releases().is_some(),
            "RELEASES bit must match releases()",
        ),
        (
            ForgeCapabilities::NOTIFICATIONS,
            forge.notifications().is_some(),
            "NOTIFICATIONS bit must match notifications()",
        ),
        (
            ForgeCapabilities::ISSUES,
            forge.issues().is_some(),
            "ISSUES bit must match issues()",
        ),
        (
            ForgeCapabilities::CI_CHECKS,
            forge.ci().is_some(),
            "CI_CHECKS bit must match ci()",
        ),
        (
            ForgeCapabilities::REACTIONS,
            forge.reactions().is_some(),
            "REACTIONS bit must match reactions()",
        ),
        (
            ForgeCapabilities::HISTORY_SYNC,
            forge.history().is_some(),
            "HISTORY_SYNC bit must match history()",
        ),
        (
            ForgeCapabilities::REMOTE_FILE_COMMIT,
            forge.remote_files().is_some(),
            "REMOTE_FILE_COMMIT bit must match remote_files()",
        ),
        (
            ForgeCapabilities::STARS,
            forge.stars().is_some(),
            "STARS bit must match stars()",
        ),
    ];
    for &(flag, present, msg) in sub_traits {
        assert_eq!(caps.contains(flag), present, "{msg}");
    }

    let pr = SubjectKey::new(repo.clone(), ItemKind::PullRequest, 1);
    let issue = SubjectKey::new(repo.clone(), ItemKind::Issue, 1);
    let dummy_id = RemoteId::new("1");
    let sha = "0123456789abcdef0123456789abcdef01234567";

    if !forge.supports_participants() {
        assert!(
            matches!(
                forge.participants(&[]).await,
                Err(ForgeError::Unsupported(_))
            ),
            "supports_participants() == false must return Err(Unsupported)"
        );
    }

    // Table-driven check across every absent behavioral capability flag.
    type AbsentCheckFn<'a> =
        Box<dyn FnOnce() -> perch_forge::BoxFuture<'a, Option<Result<(), ForgeError>>> + 'a>;

    struct AbsentCheck<'a> {
        flag: ForgeCapabilities,
        name: &'a str,
        check: AbsentCheckFn<'a>,
    }

    let mut checks: Vec<AbsentCheck<'_>> = vec![
        AbsentCheck {
            flag: ForgeCapabilities::NOTIFICATION_UNREAD,
            name: "NOTIFICATION_UNREAD",
            check: Box::new(|| {
                let dummy = &dummy_id;
                Box::pin(async move {
                    let notifs = forge.notifications()?;
                    Some(notifs.mark_read(dummy).await)
                })
            }),
        },
        AbsentCheck {
            flag: ForgeCapabilities::NOTIFICATION_UNSUBSCRIBE,
            name: "NOTIFICATION_UNSUBSCRIBE",
            check: Box::new(|| {
                let dummy = &dummy_id;
                Box::pin(async move {
                    let notifs = forge.notifications()?;
                    Some(notifs.ignore(dummy).await)
                })
            }),
        },
        AbsentCheck {
            flag: ForgeCapabilities::THREAD_RESOLUTION,
            name: "THREAD_RESOLUTION",
            check: Box::new(|| {
                let pr = pr.clone();
                Box::pin(async move {
                    let handle = DiscussionHandle {
                        subject: pr,
                        discussion_id: Some(RemoteId::new("1")),
                        root_comment_id: Some(1),
                        handle: None,
                    };
                    Some(
                        forge
                            .set_discussion_resolved(&handle, true)
                            .await
                            .map(|_| ()),
                    )
                })
            }),
        },
        AbsentCheck {
            flag: ForgeCapabilities::MERGE_ADMIN_BYPASS,
            name: "MERGE_ADMIN_BYPASS",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move {
                    Some(
                        forge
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
            flag: ForgeCapabilities::DRAFT_TOGGLE,
            name: "DRAFT_TOGGLE (set_change_draft)",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move { Some(forge.set_change_draft(pr, true).await) })
            }),
        },
        AbsentCheck {
            flag: ForgeCapabilities::DRAFT_TOGGLE,
            name: "DRAFT_TOGGLE (create_change_request draft)",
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
            flag: ForgeCapabilities::AUTO_MERGE,
            name: "AUTO_MERGE",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move {
                    Some(
                        forge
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
            flag: ForgeCapabilities::INLINE_MULTILINE_COMMENTS,
            name: "INLINE_MULTILINE_COMMENTS (create_inline_comment)",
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
            flag: ForgeCapabilities::INLINE_MULTILINE_COMMENTS,
            name: "INLINE_MULTILINE_COMMENTS (submit_review)",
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
            flag: ForgeCapabilities::REVIEW_APPROVE,
            name: "REVIEW_APPROVE",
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
            flag: ForgeCapabilities::REVIEW_REQUEST_CHANGES,
            name: "REVIEW_REQUEST_CHANGES",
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
            flag: ForgeCapabilities::REQUEST_REVIEWERS,
            name: "REQUEST_REVIEWERS",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(
                    async move { Some(forge.set_requested_reviewers(pr, &["alice".into()]).await) },
                )
            }),
        },
        AbsentCheck {
            flag: ForgeCapabilities::ASSIGNEES,
            name: "ASSIGNEES",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(
                    async move { Some(forge.change_assignee(pr, "alice", true).await.map(|_| ())) },
                )
            }),
        },
        AbsentCheck {
            flag: ForgeCapabilities::CHANGE_CLOSE,
            name: "CHANGE_CLOSE",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move {
                    Some(
                        forge
                            .set_change_state(pr, ChangeStateAction::Close)
                            .await
                            .map(|_| ()),
                    )
                })
            }),
        },
        AbsentCheck {
            flag: ForgeCapabilities::CHANGE_REOPEN,
            name: "CHANGE_REOPEN",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move {
                    Some(
                        forge
                            .set_change_state(pr, ChangeStateAction::Reopen)
                            .await
                            .map(|_| ()),
                    )
                })
            }),
        },
        AbsentCheck {
            flag: ForgeCapabilities::CROSS_REPO_CHANGE_REQUEST,
            name: "CROSS_REPO_CHANGE_REQUEST",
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
            flag: ForgeCapabilities::MERGE,
            name: "MERGE",
            check: Box::new(|| {
                let pr = &pr;
                Box::pin(async move {
                    Some(
                        forge
                            .merge_change_request(
                                pr,
                                MergeOptions {
                                    head_sha: sha.into(),
                                    method: MergeMethod::Merge,
                                    commit_message: None,
                                    auto_merge: false,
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
            flag: ForgeCapabilities::ISSUE_CLOSE_REASONS,
            name: "ISSUE_CLOSE_REASONS",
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
            flag: ForgeCapabilities::BROWSE_TEXT,
            name: "BROWSE_TEXT (issue_references)",
            check: Box::new(|| {
                Box::pin(
                    async move { Some(forge.issue_references(repo, "fix", 5).await.map(|_| ())) },
                )
            }),
        },
    ];

    for entry in checks.drain(..) {
        if !caps.contains(entry.flag) {
            if let Some(outcome) = (entry.check)().await {
                assert!(
                    matches!(outcome, Err(ForgeError::Unsupported(_))),
                    "absent {} must fail with Err(ForgeError::Unsupported(_)), got {outcome:?}",
                    entry.name
                );
            }
        }
    }

    // Browse validation flags must agree between advertised capabilities and validate_browse().
    let browse_involvement = BrowseQuery {
        repos: vec![repo.clone()],
        involvement: Involvement::AuthoredByMe,
        ..Default::default()
    };
    assert_eq!(
        caps.contains(ForgeCapabilities::BROWSE_INVOLVEMENT),
        forge.validate_browse(&browse_involvement).is_ok(),
        "BROWSE_INVOLVEMENT must match validate_browse()"
    );
    if !caps.contains(ForgeCapabilities::BROWSE_INVOLVEMENT) {
        assert!(matches!(
            forge.browse(&browse_involvement, None).await,
            Err(ForgeError::Unsupported(_))
        ));
    }

    let browse_text = BrowseQuery {
        repos: vec![repo.clone()],
        text: Some("fix".into()),
        ..Default::default()
    };
    assert_eq!(
        caps.contains(ForgeCapabilities::BROWSE_TEXT),
        forge.validate_browse(&browse_text).is_ok(),
        "BROWSE_TEXT must match validate_browse()"
    );
    if !caps.contains(ForgeCapabilities::BROWSE_TEXT) {
        assert!(matches!(
            forge.browse(&browse_text, None).await,
            Err(ForgeError::Unsupported(_))
        ));
    }

    let browse_all_repos = BrowseQuery {
        repos: Vec::new(),
        ..Default::default()
    };
    assert_eq!(
        caps.contains(ForgeCapabilities::BROWSE_ALL_REPOS),
        forge.validate_browse(&browse_all_repos).is_ok(),
        "BROWSE_ALL_REPOS must match validate_browse()"
    );
    if !caps.contains(ForgeCapabilities::BROWSE_ALL_REPOS) {
        assert!(matches!(
            forge.browse(&browse_all_repos, None).await,
            Err(ForgeError::Unsupported(_))
        ));
    }

    // Repo path nesting shape must agree with NESTED_REPO_PATHS.
    let nested_remote = format!("https://{}/group/sub/repo.git", repo.host());
    assert_eq!(
        caps.contains(ForgeCapabilities::NESTED_REPO_PATHS),
        forge.parse_remote_url(&nested_remote).is_some(),
        "NESTED_REPO_PATHS must match parse_remote_url on a 3-segment path"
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

/// Exercise a provider's returned identities through a complete inline and
/// conversation discussion, verifying receipt `RemoteId` parity with `fetch_discussion`.
pub async fn assert_discussion_write_contract(
    forge: &dyn Forge,
    key: &SubjectKey,
    anchor: perch_forge::DiffAnchor,
) {
    use perch_core::{CommentRef, Discussion, RemoteHandle};
    use perch_forge::{InlineCommentDraft, PostedCommentData, ReviewSubmission, ReviewVerdict};
    let find_ref = |read: &Discussion, receipt: &CommentRef| {
        let match_key = receipt
            .handle
            .as_ref()
            .map(RemoteHandle::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| receipt.native_id.map(|n| n.to_string()))
            .unwrap_or_else(|| {
                panic!(
                    "receipt for {:?} {:?} must carry native_id or handle",
                    receipt.kind, receipt.comment_id
                )
            });
        read.comment_ref(key, &match_key, receipt.kind)
            .unwrap_or_else(|| {
                panic!(
                    "missing fetched ref for {:?} {} (lookup={match_key})",
                    receipt.kind, receipt.comment_id
                )
            })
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
    let Some(PostedCommentData::Inline(root)) = posted.data else {
        panic!("an inline write must return its persisted row")
    };
    assert!(root.id > 0 && !root.user.is_empty());
    assert_eq!(posted.target.native_id, Some(root.id));
    assert_eq!(posted.target.subject, *key);
    let read = forge.fetch_discussion(key).await.unwrap();
    let mut posted_lookup = posted.target.clone();
    if posted_lookup.handle.is_none() {
        posted_lookup.handle = root.handle.clone();
    }
    let remote = find_ref(&read, &posted_lookup);
    assert_eq!(remote.comment_id, posted.target.comment_id);
    let thread = remote.discussion.unwrap();
    assert_eq!(thread.subject, *key);
    assert_eq!(thread.discussion_id, Some(posted.target.comment_id.clone()));
    let reply = forge
        .reply_to_discussion(&thread, "contract reply")
        .await
        .unwrap();
    assert_eq!(reply.target.subject, *key);
    assert_ne!(reply.target.native_id, posted.target.native_id);
    let reply_handle = match &reply.data {
        Some(PostedCommentData::Inline(c)) => c.handle.clone(),
        _ => None,
    };
    let read = forge.fetch_discussion(key).await.unwrap();
    let mut reply_lookup = reply.target.clone();
    if reply_lookup.handle.is_none() {
        reply_lookup.handle = reply_handle;
    }
    let reply_ref = find_ref(&read, &reply_lookup);
    assert_eq!(reply_ref.comment_id, reply.target.comment_id);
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

    let conv = forge
        .create_conversation_comment(key, "contract conversation")
        .await
        .unwrap();
    assert_eq!(conv.target.subject, *key);
    let conv_handle = match &conv.data {
        Some(PostedCommentData::Conversation(c)) => c.handle.clone(),
        _ => None,
    };
    let read = forge.fetch_discussion(key).await.unwrap();
    let mut conv_lookup = conv.target.clone();
    if conv_lookup.handle.is_none() {
        conv_lookup.handle = conv_handle;
    }
    let conv_ref = find_ref(&read, &conv_lookup);
    assert_eq!(conv_ref.comment_id, conv.target.comment_id);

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
        let mut target_lookup = target.clone();
        if target_lookup.handle.is_none() {
            target_lookup.handle = submitted.review.as_ref().and_then(|r| r.handle.clone());
        }
        let fetched = find_ref(&read, &target_lookup);
        assert_eq!(fetched.comment_id, target.comment_id);
    }
    if let Some(summary) = &submitted.summary {
        let mut sum_lookup = summary.target.clone();
        if sum_lookup.handle.is_none() {
            sum_lookup.handle = match &summary.data {
                Some(PostedCommentData::Conversation(c)) => c.handle.clone(),
                _ => None,
            };
        }
        let fetched = find_ref(&read, &sum_lookup);
        assert_eq!(fetched.comment_id, summary.target.comment_id);
    }
    for comment in &submitted.comments {
        let mut comment_lookup = comment.target.clone();
        if comment_lookup.handle.is_none() {
            comment_lookup.handle = match &comment.data {
                Some(PostedCommentData::Inline(c)) => c.handle.clone(),
                _ => None,
            };
        }
        let fetched = find_ref(&read, &comment_lookup);
        assert_eq!(fetched.comment_id, comment.target.comment_id);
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
pub async fn assert_requested_reviewers_lifecycle(
    forge: &dyn Forge,
    key: &SubjectKey,
    reviewer: &str,
) {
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
}

/// Close an open change request and confirm it transitions to closed (`CHANGE_CLOSE`).
pub async fn assert_change_close_lifecycle(forge: &dyn Forge, key: &SubjectKey) {
    forge
        .set_change_state(key, ChangeStateAction::Close)
        .await
        .unwrap();
    assert!(!forge.fetch_change_request(key).await.unwrap().is_open());
}

/// Reopen a closed change request and confirm it transitions to open (`CHANGE_REOPEN`).
pub async fn assert_change_reopen_lifecycle(forge: &dyn Forge, key: &SubjectKey) {
    forge
        .set_change_state(key, ChangeStateAction::Reopen)
        .await
        .unwrap();
    assert!(forge.fetch_change_request(key).await.unwrap().is_open());
}

/// Toggle draft status on an open change request and restore its non-draft state (`DRAFT_TOGGLE`).
pub async fn assert_change_draft_toggle(forge: &dyn Forge, key: &SubjectKey) {
    for draft in [true, false] {
        forge.set_change_draft(key, draft).await.unwrap();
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
    let caps = forge.capabilities();
    if caps.contains(ForgeCapabilities::CHANGE_CLOSE) {
        assert_change_description_update(forge, key, description).await;
    }
    if caps.contains(ForgeCapabilities::REQUEST_REVIEWERS) {
        assert_requested_reviewers_lifecycle(forge, key, reviewer).await;
    }
    if caps.contains(ForgeCapabilities::CHANGE_CLOSE) {
        assert_change_close_lifecycle(forge, key).await;
    }
    if caps.contains(ForgeCapabilities::CHANGE_REOPEN) {
        assert_change_reopen_lifecycle(forge, key).await;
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

/// Verify `NotificationForge::ignore` unsubscribes and marks `thread_id` done
/// so it leaves the inbox when `NOTIFICATION_UNSUBSCRIBE` is advertised, and
/// returns `Err(ForgeError::Unsupported(_))` otherwise.
pub async fn assert_notification_ignore_contract(forge: &dyn Forge, thread_id: &RemoteId) {
    let Some(notifs) = forge.notifications() else {
        assert!(!forge
            .capabilities()
            .contains(ForgeCapabilities::NOTIFICATIONS));
        return;
    };
    if !forge
        .capabilities()
        .contains(ForgeCapabilities::NOTIFICATION_UNSUBSCRIBE)
    {
        assert!(
            matches!(
                notifs.ignore(thread_id).await,
                Err(ForgeError::Unsupported(_))
            ),
            "forges without NOTIFICATION_UNSUBSCRIBE must reject ignore() with Unsupported"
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
