use crate::support::rest::{self, Response};
use perch_core::{
    CommentKind, CommentRef, ForgeId, ItemKind, RemoteHandle, RemoteId, RepoKey, Side, SubjectKey,
    ThreadRef,
};
use perch_forge::{
    DiffAnchor, Forge, InlineCommentDraft, PostedCommentData, ReviewSubmission, ReviewVerdict,
    ThreadResolutionForge,
};
use perch_forge_github::{GitHub, GitHubForge};
use serde_json::{json, Value};
use std::sync::Arc;

fn forge(base: &str) -> GitHubForge {
    GitHubForge::new(
        ForgeId::new("work").unwrap(),
        "ghe.example",
        Arc::new(GitHub::with_base_uri("fixture", base).unwrap()),
    )
}

fn key() -> SubjectKey {
    SubjectKey::new(
        RepoKey::new("ghe.example", "octo/perch").unwrap(),
        ItemKind::PullRequest,
        9,
    )
}

fn anchor() -> DiffAnchor {
    DiffAnchor {
        path: "src/my file.rs".into(),
        old_path: None,
        side: Side::Right,
        start_line: Some(4),
        line: Some(6),
        start_side: Some(Side::Left),
        opposite_line: None,
        start_opposite_line: None,
        commit_sha: "head".into(),
        diff_refs: None,
    }
}

fn comment(id: u64, body: &str) -> Value {
    json!({"id":id,"node_id":format!("PRRC_{id}"),"user":{"login":"alice","avatar_url":"https://ghe.example/alice"},"body":body,"line":6,"side":"RIGHT","path":"src/my file.rs","created_at":"2026-10-01T10:00:00Z","html_url":format!("https://ghe.example/octo/perch/pull/9#discussion_r{id}")})
}

#[tokio::test]
async fn github_uses_database_ids_for_replies_and_node_ids_for_graphql() {
    let base = rest::route(|req| {
        let data: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
        let (status, body) = match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/repos/octo/perch/pulls/9/comments") => {
                if data["in_reply_to"].is_null() {
                    assert_eq!(
                        data,
                        json!({"body":"contract thread","path":"src/my file.rs","side":"RIGHT","line":6,"start_side":"LEFT","start_line":4,"commit_id":"head"})
                    );
                    ("201 Created", comment(12, "contract thread"))
                } else {
                    assert_eq!(data, json!({"in_reply_to":12,"body":"contract reply"}));
                    ("201 Created", comment(24, "contract reply"))
                }
            }
            ("GET", "/repos/octo/perch/pulls/9") => {
                ("200 OK", json!({"node_id":"PR_9","body":"discussion"}))
            }
            ("GET", "/repos/octo/perch/pulls/9/comments?per_page=100&page=1") => {
                let reply = |id, parent| {
                    let mut note = comment(id, "reply");
                    note["in_reply_to_id"] = json!(parent);
                    note
                };
                (
                    "200 OK",
                    json!([
                        comment(12, "contract thread"),
                        reply(24, 12),
                        reply(25, 24),
                        reply(40, 39),
                        reply(41, 40),
                        comment(51, "contract batch")
                    ]),
                )
            }
            ("GET", "/repos/octo/perch/pulls/comments/24") => {
                let mut note = comment(24, "contract reply");
                note["pull_request_url"] =
                    json!("https://ghe.example/api/v3/repos/octo/perch/pulls/9");
                ("200 OK", note)
            }
            ("POST", "/repos/octo/perch/issues/9/comments") => (
                "201 Created",
                json!({
                    "id": 30,
                    "node_id": "IC_30",
                    "user": { "login": "alice", "avatar_url": "" },
                    "body": "contract conversation",
                    "created_at": "2026-10-01T10:00:00Z",
                    "html_url": "https://ghe.example/octo/perch/pull/9#issuecomment-30"
                }),
            ),
            ("GET", "/repos/octo/perch/issues/9/comments?per_page=100&page=1") => (
                "200 OK",
                json!([{
                    "id": 30,
                    "node_id": "IC_30",
                    "user": { "login": "alice", "avatar_url": "" },
                    "body": "contract conversation",
                    "created_at": "2026-10-01T10:00:00Z",
                    "html_url": "https://ghe.example/octo/perch/pull/9#issuecomment-30"
                }]),
            ),
            ("POST", "/repos/octo/perch/pulls/9/reviews") => (
                "200 OK",
                json!({
                    "id": 60,
                    "node_id": "PRR_60",
                    "user": { "login": "alice", "avatar_url": "" },
                    "body": "contract review",
                    "state": "COMMENTED",
                    "submitted_at": "2026-10-01T10:00:00Z",
                    "html_url": "https://ghe.example/octo/perch/pull/9#pullrequestreview-60"
                }),
            ),
            ("GET", "/repos/octo/perch/pulls/9/reviews?per_page=100&page=1") => (
                "200 OK",
                json!([{
                    "id": 60,
                    "node_id": "PRR_60",
                    "user": { "login": "alice", "avatar_url": "" },
                    "body": "contract review",
                    "state": "COMMENTED",
                    "submitted_at": "2026-10-01T10:00:00Z",
                    "html_url": "https://ghe.example/octo/perch/pull/9#pullrequestreview-60"
                }]),
            ),
            ("GET", "/repos/octo/perch/issues/9/timeline?per_page=100&page=1") => {
                ("200 OK", json!([]))
            }
            ("POST", "/graphql") => {
                let query = data["query"].as_str().unwrap();
                let vars = &data["variables"];
                let answer = if query.contains("reviewThreads") {
                    json!({"repository":{"pull_request":{"review_threads":{"nodes":[{"id":"PRRT_4","comments":{"nodes":[{"database_id":12}]}},
                        {"id":"PRRT_surviving","comments":{"nodes":[{"database_id":40}]}}],"page_info":{"has_next_page":false}}}}})
                } else if query.contains("unresolveReviewThread") {
                    assert_eq!(vars["thread"], "PRRT_4");
                    json!({"unresolveReviewThread":{"thread":{"isResolved":false}}})
                } else if query.contains("resolveReviewThread") {
                    assert_eq!(vars["thread"], "PRRT_4");
                    json!({"resolveReviewThread":{"thread":{"isResolved":true}}})
                } else if query.contains("updatePullRequestReviewComment") {
                    assert_eq!(vars["id"], "PRRC_24");
                    json!({"updatePullRequestReviewComment":{"pullRequestReviewComment":{"body":vars["body"]}}})
                } else if query.contains("deletePullRequestReviewComment") {
                    assert_eq!(vars["id"], "PRRC_24");
                    json!({"deletePullRequestReviewComment":{"clientMutationId":null}})
                } else if query.contains("updateIssueComment") {
                    assert_eq!(vars["id"], "IC_30");
                    json!({"updateIssueComment":{"issueComment":{"body":vars["body"]}}})
                } else if query.contains("deleteIssueComment") {
                    assert_eq!(vars["id"], "IC_30");
                    json!({"deleteIssueComment":{"clientMutationId":null}})
                } else if query.contains("addReaction") || query.contains("removeReaction") {
                    assert!(
                        vars["subject"] == "PRRC_24" || vars["subject"] == "IC_30",
                        "{vars}"
                    );
                    let field = if query.contains("addReaction") {
                        "addReaction"
                    } else {
                        "removeReaction"
                    };
                    json!({field:{"subject":{"reactionGroups":[]}}})
                } else {
                    json!({"nodes":[]})
                };
                ("200 OK", json!({"data":answer}))
            }
            other => panic!("unexpected request {other:?}"),
        };
        Response::new(status, body.to_string())
    });
    let forge = forge(&base);
    perch_forge_conformance::assert_discussion_write_contract(&forge, &key(), anchor()).await;
    let mut read = forge.fetch_discussion(&key()).await.unwrap();
    let check_parents = |read: &perch_core::Discussion| {
        for (id, root, node) in [
            (25, 12, "PRRT_4"),
            (40, 40, "PRRT_surviving"),
            (41, 40, "PRRT_surviving"),
        ] {
            let thread = read
                .comment_ref(&key(), &format!("gh:rc:{id}"), CommentKind::Line)
                .unwrap()
                .thread
                .unwrap();
            assert_eq!(thread.id, RemoteId::new(format!("gh:rc:{root}")));
            assert_eq!(thread.handle, RemoteHandle::new(node));
        }
    };
    check_parents(&read);
    let expected = read
        .comment_ref(&key(), "gh:rc:12", CommentKind::Line)
        .unwrap();
    assert_eq!(expected.id.as_str(), "gh:rc:12");
    assert_eq!(expected.handle, RemoteHandle::new("PRRC_12"));
    // A row is named by its `RemoteId`; its node id names nothing.
    assert_eq!(read.comment_ref(&key(), "PRRC_12", CommentKind::Line), None);
    assert_eq!(
        read.comment_ref(&key(), "PR_9", CommentKind::PullRequestBody),
        None
    );
    let mut other = key();
    other.number += 1;
    assert_eq!(
        read.comment_ref(&key(), "gh:rc:12", CommentKind::Line)
            .unwrap()
            .thread
            .unwrap()
            .handle,
        RemoteHandle::new("PRRT_4")
    );
    read.review_comments[0].line = None;
    read.review_comments[0].original_line = None;
    assert_eq!(
        read.comment_ref(&key(), "gh:rc:12", CommentKind::Line)
            .unwrap()
            .kind,
        CommentKind::FileComment
    );
    let pr_body = read
        .comment_ref(&key(), "gh:body", CommentKind::PullRequestBody)
        .unwrap();
    assert_eq!(pr_body.id.as_str(), "gh:body");
    assert_eq!(pr_body.handle, RemoteHandle::new("PR_9"));
}

#[tokio::test]
async fn file_posts_and_confirmed_reviews_preserve_native_responses() {
    let responses = vec![
        Response::new("201 Created", comment(3, "file").to_string()),
        Response::new(
            "200 OK",
            r#"{"id":14,"node_id":"PRR_14","user":{"login":"alice"},"body":"approved","state":"APPROVED"}"#,
        ),
    ];
    let (base, requests) = rest::spawn(responses);
    let forge = forge(&base);
    let mut file = anchor();
    file.line = None;
    file.start_line = None;
    file.start_side = None;
    let posted = forge
        .create_inline_comment(
            &key(),
            InlineCommentDraft {
                anchor: file,
                body: "file".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(posted.target.kind, CommentKind::FileComment);
    let confirmed = forge
        .submit_review(
            &key(),
            ReviewSubmission {
                verdict: ReviewVerdict::Approve,
                body: Some("approved".into()),
                commit_sha: "head".into(),
                comments: vec![],
            },
        )
        .await
        .unwrap();
    assert_eq!(confirmed.review.unwrap().id, 14);
    let requests = requests.lock().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&requests[0].body).unwrap(),
        json!({"subject_type":"file","commit_id":"head","path":"src/my file.rs","body":"file"})
    );
    assert_eq!(requests[1].path, "/repos/octo/perch/pulls/9/reviews");
}

#[tokio::test]
async fn a_rest_only_comment_is_resolved_before_a_node_mutation() {
    let (base, requests) = rest::spawn(vec![
        Response::new("200 OK", r#"{"id":3,"node_id":"IC_3"}"#),
        Response::new("200 OK", r#"{"data":{"deleteIssueComment":{}}}"#),
    ]);
    let target = CommentRef {
        subject: key(),
        kind: CommentKind::Conversation,
        id: RemoteId::new("gh:rest:3"),
        handle: RemoteHandle::new("gh:rest:3"),
        thread: None,
    };
    forge(&base).delete_comment(&target).await.unwrap();
    let requests = requests.lock().unwrap();
    assert_eq!(requests[0].path, "/repos/octo/perch/issues/comments/3");
    assert_eq!(
        serde_json::from_str::<Value>(&requests[1].body).unwrap()["variables"]["id"],
        "IC_3"
    );
}

/// A comment on a whole file shares the review comments' REST IDs, so a row
/// kept without its node acts by the `gh:rc:` ID that stands in for it.
#[tokio::test]
async fn a_file_comment_named_by_its_review_comment_id_acts() {
    let (base, requests) = rest::spawn(vec![
        Response::new("200 OK", r#"{"id":5,"node_id":"PRRC_5"}"#),
        Response::new(
            "200 OK",
            r#"{"data":{"deletePullRequestReviewComment":{}}}"#,
        ),
    ]);
    let target = CommentRef {
        subject: key(),
        kind: CommentKind::FileComment,
        id: RemoteId::new("gh:rc:5"),
        handle: RemoteHandle::new("gh:rc:5"),
        thread: None,
    };
    forge(&base).delete_comment(&target).await.unwrap();
    let requests = requests.lock().unwrap();
    assert_eq!(requests[0].path, "/repos/octo/perch/pulls/comments/5");
    assert_eq!(
        serde_json::from_str::<Value>(&requests[1].body).unwrap()["variables"]["id"],
        "PRRC_5"
    );
}

#[tokio::test]
async fn single_id_threads_resolve_the_missing_identity_in_the_same_pull() {
    let threads = json!({"data":{"repository":{"pull_request":{"review_threads":{"nodes":[{"id":"PRRT_9","comments":{"nodes":[{"database_id":3}]}}],"page_info":{"has_next_page":false}}}}}});
    let (base, requests) = rest::spawn(vec![
        Response::new("200 OK", threads.to_string()),
        Response::new(
            "200 OK",
            r#"{"data":{"resolveReviewThread":{"thread":{"isResolved":true}}}}"#,
        ),
        Response::new("200 OK", threads.to_string()),
        Response::new("201 Created", comment(15, "reply").to_string()),
    ]);
    let forge = forge(&base);
    let mut thread = ThreadRef {
        subject: key(),
        id: RemoteId::new("gh:rc:3"),
        handle: RemoteHandle::new("gh:rc:3"),
    };
    assert!(forge.set_discussion_resolved(&thread, true).await.unwrap());
    thread.handle = RemoteHandle::new("PRRT_9");
    thread.id = RemoteId::new("gh:node:PRRT_9");
    let posted = forge.reply_to_discussion(&thread, "reply").await.unwrap();
    assert_eq!(
        posted.target.thread.as_ref().unwrap().id,
        RemoteId::new("gh:rc:3")
    );
    let requests = requests.lock().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&requests[1].body).unwrap()["variables"]["thread"],
        "PRRT_9"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&requests[3].body).unwrap()["in_reply_to"],
        3
    );
}

#[tokio::test]
async fn partial_creation_responses_preserve_the_remote_receipts() {
    let (base, requests) = rest::spawn(vec![
        Response::new(
            "201 Created",
            r#"{"id":17,"html_url":"https://ghe.example/x#issuecomment-17"}"#,
        ),
        Response::new(
            "201 Created",
            r#"{"id":18,"node_id":"PRRC_18","body":"as stored"}"#,
        ),
    ]);
    let forge = forge(&base);
    let posted = forge
        .create_conversation_comment(&key(), "draft")
        .await
        .unwrap();
    assert_eq!(posted.target.id.as_str(), "gh:ic:17");
    assert_eq!(posted.target.handle.as_str(), "gh:ic:17");
    assert_eq!(posted.body, "draft");
    // The receipt is kept as the conversation row it created, under its own
    // number, so no caller has to invent one.
    let Some(PostedCommentData::Conversation(row)) = &posted.data else {
        panic!("a conversation receipt must return its row")
    };
    assert_eq!(row.id, 17);
    assert_eq!(row.remote_id, Some(RemoteId::new("gh:ic:17")));
    assert_eq!(row.handle, None);
    assert_eq!(row.body, "draft");
    assert_eq!(row.html_url, "https://ghe.example/x#issuecomment-17");
    let posted = forge
        .create_inline_comment(
            &key(),
            InlineCommentDraft {
                body: "line".into(),
                anchor: anchor(),
            },
        )
        .await
        .unwrap();
    assert_eq!(posted.target.id.as_str(), "gh:rc:18");
    assert_eq!(posted.target.thread.unwrap().id, RemoteId::new("gh:rc:18"));
    assert_eq!(posted.body, "as stored");
    assert!(posted.data.is_none());
    assert_eq!(requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_rest_comment_must_belong_to_the_requested_repository_and_subject_before_mutation() {
    for (kind, field, uri) in [
        (
            CommentKind::Conversation,
            "issue_url",
            "https://ghe.example/api/v3/repos/octo/perch/issues/8",
        ),
        (
            CommentKind::Line,
            "pull_request_url",
            "https://ghe.example/api/v3/repos/octo/perch/pulls/10",
        ),
        (
            CommentKind::Conversation,
            "issue_url",
            "https://ghe.example/api/v3/repos/another/perch/issues/9",
        ),
        (
            CommentKind::Line,
            "pull_request_url",
            "https://outside.example/api/v3/repos/octo/perch/pulls/9",
        ),
    ] {
        let body = json!({"id":3,"node_id":"NODE_3",field:uri});
        let (base, requests) = rest::spawn(vec![Response::new("200 OK", body.to_string())]);
        let target = CommentRef {
            subject: key(),
            kind,
            id: RemoteId::new("gh:rest:3"),
            handle: RemoteHandle::new("gh:rest:3"),
            thread: None,
        };
        let error = forge(&base).delete_comment(&target).await.unwrap_err();
        assert!(error.to_string().contains("another subject"), "{error}");
        assert_eq!(requests.lock().unwrap().len(), 1);
    }

    let (base, requests) = rest::spawn(vec![
        Response::new(
            "200 OK",
            r#"{"id":3,"node_id":"PRRC_3","pull_request_url":"https://ghe.example/api/v3/repos/Octo/Perch/pulls/9"}"#,
        ),
        Response::new(
            "200 OK",
            r#"{"data":{"deletePullRequestReviewComment":{}}}"#,
        ),
    ]);
    let target = CommentRef {
        subject: key(),
        kind: CommentKind::Line,
        id: RemoteId::new("gh:rest:3"),
        handle: RemoteHandle::new("gh:rest:3"),
        thread: None,
    };
    forge(&base).delete_comment(&target).await.unwrap();
    assert_eq!(requests.lock().unwrap().len(), 2);
}
