use super::*;
use perch_core::{CommentKind, CommentRef, DiscussionHandle, RemoteId, SubjectKey};

fn subject(item: &Item) -> SubjectKey {
    let pr = item.pull_request().unwrap();
    SubjectKey::new(pr.repo.clone(), SubjectKind::PullRequest, pr.number)
}

fn receipt(item: &Item, note: u64, root: u64) -> CommentRef {
    let subject = subject(item);
    CommentRef {
        discussion: Some(DiscussionHandle {
            subject: subject.clone(),
            discussion_id: Some(RemoteId::new("gl:disc:fixture")),
            root_comment_id: Some(root),
        }),
        subject,
        comment_id: RemoteId::new(format!("gl:note:{note}")),
        native_id: Some(note),
        kind: CommentKind::Line,
    }
}

fn same_numbers(cache: &Cache) -> (Item, Item) {
    let gh = pr_item(7);
    let mut lab = gh.clone();
    lab.id = "other/item:7".into();
    lab.repo = "gitlab.example/team/widgets".parse().unwrap();
    if let Some(ItemSubject::PullRequest(pr)) = &mut lab.subject {
        pr.repo = lab.repo.clone();
        pr.head_repo = Some(pr.repo.clone());
    }
    cache.insert_item(&gh).unwrap();
    cache.insert_item(&lab).unwrap();
    (gh, lab)
}

fn gitlab_discussion(item: &Item) -> Discussion {
    let mut discussion = discussion();
    discussion
        .review_comments
        .push(review_comment(4, Some(3), "2026-09-17T10:00:00Z"));
    for note in &mut discussion.review_comments {
        note.node_id = format!("gl:note:{}", note.id);
        discussion
            .comment_refs
            .insert(note.node_id.clone(), receipt(item, note.id, 3));
    }
    discussion.review_threads = vec![perch_core::ReviewThreadState {
        node_id: "gl:disc:fixture".into(),
        root_comment_id: 3,
        resolved: false,
        outdated: false,
        can_resolve: true,
    }];
    discussion
}

#[test]
fn same_native_numbers_on_two_forges_ingest_update_and_delete_independently() {
    let cache = Cache::open_in_memory().unwrap();
    let (gh, lab) = same_numbers(&cache);
    cache.store_discussion(&gh.id, &discussion()).unwrap();
    let original = cache.load_comment_threads(&gh.id).unwrap();
    let mut d = gitlab_discussion(&lab);
    cache.store_discussion(&lab.id, &d).unwrap();
    let local = cache.load_comment_threads(&lab.id).unwrap().remove(0);
    assert_ne!(local.id, original[0].id);
    assert_ne!(local.messages[0].id, original[0].messages[0].id);
    assert_eq!(
        local.remote_id.as_ref().unwrap().as_str(),
        "gl:disc:fixture"
    );
    assert_eq!(
        local.messages[0].remote_id.as_ref().unwrap().as_str(),
        "gl:note:3"
    );
    cache
        .insert_draft(&draft("reply", &local.id, "2026-09-19T08:00:00Z"))
        .unwrap();
    let reply = cache.load_drafts(&lab.id).unwrap().remove(0);
    assert_eq!(reply.thread_remote_id, local.remote_id);
    assert_eq!(reply.thread_node_id, local.node_id);
    assert_eq!(reply.thread_github_id, Some(3));
    d.review_comments[0].body = "new epoch".into();
    d.review_comments.pop();
    cache.store_discussion(&lab.id, &d).unwrap();
    let after = cache.load_comment_threads(&lab.id).unwrap().remove(0);
    assert_eq!(after.id, local.id);
    assert_eq!(after.messages.len(), 2);
    assert!(after
        .messages
        .iter()
        .any(|m| m.id == "reply" && m.is_draft()));
    assert_eq!(after.messages[0].body, "new epoch");
    cache
        .store_discussion(&lab.id, &Discussion::default())
        .unwrap();
    assert_eq!(cache.load_drafts(&lab.id).unwrap().len(), 1);
    assert_eq!(cache.load_comment_threads(&gh.id).unwrap(), original);
}

#[test]
fn a_raced_posted_receipt_keeps_the_authored_rows_and_rejects_other_subjects() {
    let cache = Cache::open_in_memory().unwrap();
    let (gh, lab) = same_numbers(&cache);
    let mut local = draft_thread("user-thread", "2026-09-19T08:00:00Z");
    local.worktree_id = lab.id.clone();
    let message = local.messages[0].id.clone();
    cache.insert_comment_thread(&local).unwrap();
    let d = gitlab_discussion(&lab);
    cache.store_discussion(&lab.id, &d).unwrap();
    let mirrored = cache
        .load_comment_threads(&lab.id)
        .unwrap()
        .into_iter()
        .find(|t| t.remote_id.is_some())
        .unwrap();
    cache
        .insert_draft(&draft(
            "another-draft",
            &mirrored.id,
            "2026-09-19T08:00:00Z",
        ))
        .unwrap();
    let target = receipt(&lab, 3, 3);
    assert!(cache
        .mark_remote_draft_posted(&gh.id, &message, &target, None, None, true)
        .is_err());
    assert!(cache
        .mark_remote_draft_posted(&lab.id, &message, &receipt(&gh, 3, 3), None, None, true)
        .is_err());
    assert!(cache.store_discussion(&gh.id, &d).is_err());
    for _ in 0..2 {
        cache
            .mark_remote_draft_posted(
                &lab.id,
                &message,
                &target,
                Some(&d.review_comments[0]),
                None,
                true,
            )
            .unwrap();
    }
    let mut wrong_thread = target.clone();
    wrong_thread.discussion.as_mut().unwrap().discussion_id = Some(RemoteId::new("gl:disc:other"));
    assert!(cache
        .mark_remote_draft_posted(&lab.id, &message, &wrong_thread, None, None, true)
        .is_err());
    assert!(cache
        .mark_remote_draft_posted(
            &lab.id,
            &message,
            &target,
            Some(&d.review_comments[1]),
            None,
            true
        )
        .is_err());
    cache.store_discussion(&lab.id, &d).unwrap();
    let threads = cache.load_comment_threads(&lab.id).unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].id, "user-thread");
    assert_eq!(threads[0].messages.len(), 3);
    assert!(threads[0].messages.iter().any(|m| m.id == message
        && m.author == Author::User
        && m.remote_id.as_ref() == Some(&target.comment_id)));
    assert!(threads[0]
        .messages
        .iter()
        .any(|m| m.id == "another-draft" && m.is_draft()));
    assert_eq!(
        cache.load_drafts(&lab.id).unwrap()[0].thread_id,
        "user-thread"
    );
}

fn downgrade_comments_to_v43(cache: &Cache) {
    cache.conn.execute_batch(
        "DROP INDEX comment_threads_native; DROP INDEX comment_messages_native; DROP INDEX comment_threads_remote; DROP INDEX comment_messages_remote;
             DROP TRIGGER comment_message_scope_default; DROP TRIGGER comment_message_scope_insert;
             DROP TRIGGER comment_message_scope_update; DROP TRIGGER comment_thread_scope_move;
             ALTER TABLE comment_messages DROP COLUMN worktree_id;
             UPDATE meta SET value='43' WHERE key='schema_version';",
    ).unwrap();
}

#[test]
fn v43_upgrade_preserves_persisted_ids_private_drafts_run_links_and_a_protected_backup() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cache.db");
    let (gh, lab);
    {
        let cache = Cache::open(&file, None).unwrap();
        (gh, lab) = same_numbers(&cache);
        downgrade_comments_to_v43(&cache);
        cache.conn.execute_batch(
            "INSERT INTO comment_threads(id,worktree_id,origin,github_id,remote_id,node_id,created_at)
                VALUES ('gh-3','item-pr-7','github','3','3','PRRT_3','2026-09-18T09:00:00Z');
             INSERT INTO comment_messages(id,thread_id,origin,github_id,author_kind,body,node_id,created_at)
                VALUES ('gh-3','gh-3','github','3','github_user','old','PRRC_3','2026-09-18T09:00:00Z'),
                       ('local-draft','gh-3','github',NULL,'user','private draft',NULL,'2026-09-18T09:01:00Z');"
        ).unwrap();
        let mut prior = run("old-run", "gh-3", RunStatus::Completed);
        prior.owner = RunOwner::Discussion {
            item_id: gh.id.clone(),
            thread_id: "gh-3".into(),
            request_id: "local-draft".into(),
        };
        super::super::insert_run_row(&cache.conn, &prior).unwrap();
        cache
            .conn
            .execute(
                "UPDATE comment_messages SET run_id='old-run' WHERE id='local-draft'",
                [],
            )
            .unwrap();
    }
    let (cache, outcome) = Cache::open_with_outcome(&file, None).unwrap();
    assert_eq!(
        outcome,
        CacheOpen::Migrated {
            from: 43,
            to: SCHEMA_VERSION
        }
    );
    assert!(dir.path().join("cache.db.v43.bak").is_file());
    cache.store_discussion(&gh.id, &discussion()).unwrap();
    cache
        .store_discussion(&lab.id, &gitlab_discussion(&lab))
        .unwrap();
    let old = cache.load_comment_threads(&gh.id).unwrap().remove(0);
    assert_eq!(old.id, "gh-3");
    assert_eq!(old.remote_id.as_ref().unwrap().as_str(), "gh:node:PRRT_3");
    assert_eq!(old.messages[0].id, "gh-3");
    let draft = old.messages.iter().find(|m| m.id == "local-draft").unwrap();
    assert!(draft.is_draft());
    assert_eq!(draft.run.as_ref().unwrap().id, "old-run");
    assert_eq!(cache.load_drafts(&gh.id).unwrap()[0].thread_id, "gh-3");
    let other = cache.load_comment_threads(&lab.id).unwrap().remove(0);
    assert_ne!(other.id, "gh-3");
    assert!(cache
        .conn
        .execute(
            "UPDATE comment_messages SET thread_id=?1 WHERE id='local-draft'",
            [&other.id]
        )
        .is_err());
    assert!(cache
        .conn
        .execute(
            "UPDATE comment_messages SET thread_id=?1,worktree_id=?2 WHERE id='local-draft'",
            params![other.id, lab.id]
        )
        .is_err());
    let violations: i64 = cache
        .conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(violations, 0);
}

#[test]
fn v43_preserves_the_draft_uuid_when_a_fetched_mirror_has_the_same_native_id_and_a_richer_handle() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cache.db");
    {
        let cache = Cache::open(&file, None).unwrap();
        same_numbers(&cache);
        downgrade_comments_to_v43(&cache);
        cache.conn.execute_batch("INSERT INTO comment_threads
            (id,worktree_id,origin,github_id,node_id,can_resolve,resolved,created_at) VALUES
            ('authored-thread','item-pr-7','github','3',NULL,0,0,'2026-09-18T09:00:00Z'),
            ('gh-3','item-pr-7','github','3','PRRT_3',1,1,'2026-09-18T09:00:00Z');
            INSERT INTO comment_messages(id,thread_id,origin,github_id,author_kind,body,node_id,created_at) VALUES
            ('authored-root','authored-thread','github','3','user','as authored',NULL,'2026-09-18T09:00:00Z'),
            ('gh-3','gh-3','github','3','github_user','server mirror','PRRC_3','2026-09-18T09:00:00Z'),
            ('private','gh-3','local',NULL,'user','private reply',NULL,'2026-09-18T10:00:00Z');").unwrap();
    }
    let cache = Cache::open(&file, None).unwrap();
    let threads = cache.load_comment_threads("item-pr-7").unwrap();
    assert_eq!(threads.len(), 1);
    let t = &threads[0];
    assert_eq!(t.id, "authored-thread");
    assert!(t.resolvable() && t.resolved);
    assert_eq!(t.remote_id.as_ref().unwrap().as_str(), "gh:node:PRRT_3");
    assert_eq!(t.messages[0].id, "authored-root");
    assert_eq!(t.messages[0].body, "as authored");
    assert_eq!(
        t.messages[0].remote_id.as_ref().unwrap().as_str(),
        "gh:node:PRRC_3"
    );
    assert_eq!(t.messages[1].id, "private");
    assert_eq!(t.messages[1].thread_id, t.id);
}

#[test]
fn v43_protects_independently_authored_rows_in_an_ambiguous_migration() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cache.db");
    {
        let cache = Cache::open(&file, None).unwrap();
        same_numbers(&cache);
        downgrade_comments_to_v43(&cache);
        cache
            .conn
            .execute_batch(
                "INSERT INTO comment_threads(id,worktree_id,origin,github_id,created_at) VALUES
            ('authored-a','item-pr-7','github','3','2026-09-18T09:00:00Z'),
            ('authored-b','item-pr-7','github','3','2026-09-18T10:00:00Z');",
            )
            .unwrap();
    }
    let e = Cache::open(&file, None).err().unwrap();
    assert!(e.to_string().contains("multiple locally authored"));
    assert!(dir.path().join("cache.db.v43.bak").is_file());
    let conn = Connection::open(&file).unwrap();
    assert_eq!(
        conn.query_row("SELECT count(*) FROM comment_threads", [], |r| r
            .get::<_, u32>(0))
            .unwrap(),
        2
    );
    assert_eq!(
        conn.query_row(
            "SELECT value FROM meta WHERE key='schema_version'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "43"
    );
}

#[test]
fn file_anchor_permalink_roundtrips_forge_ranges_and_validates_the_note_repository() {
    for (page, link) in [
        (
            "https://gh/o/r/pull/3",
            "https://gh/o/r/blob/head/a%20b#L4-L9",
        ),
        (
            "https://gl/site/o/r/-/merge_requests/3",
            "https://gl/site/o/r/-/blob/head/a%20b#L4-9",
        ),
        (
            "https://bb/o/r/pull-requests/3",
            "https://bb/o/r/src/head/a%20b#lines-4-9",
        ),
        (
            "https://dc/site/projects/ABC/repos/r/pull-requests/3",
            "https://dc/site/projects/ABC/repos/r/browse/a%20b?at=head#4-9",
        ),
    ] {
        let mut d = discussion();
        let note = &mut d.review_comments[0];
        note.line = None;
        note.original_line = None;
        note.path = "a b".into();
        note.commit_id = "head".into();
        note.original_commit_id = "head".into();
        note.html_url = format!("{page}#note_3");
        note.body = format!("{link}\n\nreview");
        let threads = cached_review_threads(&d, "item", "head");
        let anchor = threads[0].anchor.as_ref().unwrap();
        assert_eq!((anchor.start_line, anchor.line), (4, 9));
        assert_eq!(threads[0].messages[0].body, "review");
        d.review_comments[0].body = link.replace("/r/", "/other/");
        assert!(cached_review_threads(&d, "item", "head")[0]
            .anchor
            .is_none());
    }
}

#[test]
fn general_resolvable_conversation_projects_root_and_replies_while_ordinary_notes_stay_in_conversation(
) {
    let cache = Cache::open_in_memory().unwrap();
    let (_, item) = same_numbers(&cache);
    let mut d = gitlab_discussion(&item);
    let notes = d
        .review_comments
        .drain(..)
        .map(|c| perch_core::IssueComment {
            id: c.id,
            node_id: c.node_id,
            user: c.user,
            user_avatar_url: c.user_avatar_url,
            body: c.body,
            created_at: c.created_at,
            updated_at: c.updated_at,
            html_url: c.html_url,
            reactions: c.reactions,
            viewer_can_update: c.viewer_can_update,
            viewer_can_delete: c.viewer_can_delete,
        })
        .collect::<Vec<_>>();
    for r in d.comment_refs.values_mut() {
        r.kind = CommentKind::Conversation;
    }
    d.comments = notes;
    d.comments.reverse();
    let mut plain = d.comments[0].clone();
    plain.id = 100;
    plain.node_id = "gl:note:100".into();
    d.comments.push(plain);
    cache.store_discussion(&item.id, &d).unwrap();
    let threads = cache.load_comment_threads(&item.id).unwrap();
    assert_eq!(threads.len(), 1);
    let t = &threads[0];
    assert!(t.anchor.is_none() && !t.outdated && t.resolvable());
    assert_eq!(t.remote_id.as_ref().unwrap().as_str(), "gl:disc:fixture");
    assert_eq!(t.messages.len(), 2);
    assert_eq!(
        t.messages[0].remote_id.as_ref().unwrap().as_str(),
        "gl:note:3"
    );
    assert_eq!(
        t.messages[1].remote_id.as_ref().unwrap().as_str(),
        "gl:note:4"
    );
    assert_eq!(t.messages[1].reactions, d.comments[0].reactions);
    assert_eq!(
        t.messages[1].author,
        Author::RemoteUser(d.comments[0].user.clone())
    );
    assert_eq!(t.created_at, d.comments[1].created_at);
}

#[test]
fn opaque_only_receipts_survive_retry_and_numeric_enrichment() {
    let cache = Cache::open_in_memory().unwrap();
    let (_, item) = same_numbers(&cache);
    let mut thread = draft_thread("own-thread", "2026-09-19T08:00:00Z");
    thread.worktree_id = item.id.clone();
    cache.insert_comment_thread(&thread).unwrap();
    let mut target = receipt(&item, 3, 3);
    target.native_id = None;
    target.discussion.as_mut().unwrap().root_comment_id = None;
    let root = &thread.messages[0].id;
    cache
        .mark_remote_draft_posted(&item.id, root, &target, None, None, true)
        .unwrap();
    let reply = draft("own-reply", &thread.id, "2026-09-19T08:01:00Z");
    target.comment_id = RemoteId::new("gl:note:4");
    for _ in 0..2 {
        cache
            .insert_remote_posted_reply(&item.id, &reply, &target, None, None)
            .unwrap();
    }
    assert!(cache.load_drafts(&item.id).unwrap().is_empty());
    let before = cache.load_comment_threads(&item.id).unwrap().remove(0);
    assert!(before.on_github() && before.github_id.is_none());
    assert!(before
        .messages
        .iter()
        .all(|m| m.from_github() && m.github_id.is_none()));
    cache
        .store_discussion(&item.id, &gitlab_discussion(&item))
        .unwrap();
    let after = cache.load_comment_threads(&item.id).unwrap().remove(0);
    assert_eq!(after.id, thread.id);
    assert_eq!(after.github_id, Some(3));
    assert_eq!(after.messages.len(), 2);
    assert!(after
        .messages
        .iter()
        .any(|m| m.id == reply.id && m.github_id == Some(4)));
    let mut handle_only = after;
    handle_only.node_id = None;
    assert!(handle_only.resolvable());
}

#[test]
fn v43_preserves_two_gitlab_replies_with_placeholder_numeric_ids_on_the_same_item() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cache.db");
    let lab;
    {
        let cache = Cache::open(&file, None).unwrap();
        (_, lab) = same_numbers(&cache);
        downgrade_comments_to_v43(&cache);
        cache.conn.execute(
            "INSERT INTO comment_threads(id,worktree_id,origin,github_id,remote_id,node_id,created_at)
             VALUES ('old-thread',?1,'github',' ', '0','gl:disc:fixture','2026-09-18T09:00:00Z')",
            [&lab.id],
        ).unwrap();
        cache.conn.execute_batch(
            "INSERT INTO comment_messages(id,thread_id,origin,github_id,remote_id,node_id,author_kind,body,created_at)
             VALUES ('first-local-id','old-thread','github','0',NULL,'gl:note:3','user','first','2026-09-18T09:00:00Z'),
                    ('second-local-id','old-thread','github','0',' ', 'gl:note:4','user','second','2026-09-18T09:10:00Z');"
        ).unwrap();
    }
    let cache = Cache::open(&file, None).unwrap();
    let thread = cache.load_comment_threads(&lab.id).unwrap().remove(0);
    assert_eq!(thread.remote_id, Some(RemoteId::new("gl:disc:fixture")));
    assert_eq!(thread.github_id, None);
    assert_eq!(thread.messages.len(), 2);
    for (msg, id, native) in [
        (&thread.messages[0], "first-local-id", 3),
        (&thread.messages[1], "second-local-id", 4),
    ] {
        assert_eq!(msg.id, id);
        assert_eq!(
            msg.remote_id,
            Some(RemoteId::new(format!("gl:note:{native}")))
        );
        assert_eq!(msg.github_id, None);
        assert!(!msg.is_draft());
    }
    cache
        .store_discussion(&lab.id, &gitlab_discussion(&lab))
        .unwrap();
    let refreshed = cache.load_comment_threads(&lab.id).unwrap().remove(0);
    assert_eq!(refreshed.id, "old-thread");
    assert_eq!(refreshed.messages[0].id, "first-local-id");
    assert_eq!(refreshed.messages[1].id, "second-local-id");
    assert_eq!(refreshed.messages[0].github_id, Some(3));
    assert_eq!(refreshed.messages[1].github_id, Some(4));
}
