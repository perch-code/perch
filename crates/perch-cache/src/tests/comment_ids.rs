use super::*;
use perch_core::{
    CommentKind, CommentRef, DiscussionHandle, RemoteHandle, RemoteId, SubjectKey,
    ThreadRemoteState,
};

fn subject(item: &Item) -> SubjectKey {
    let pr = item.pull_request().unwrap();
    SubjectKey::new(pr.repo.clone(), SubjectKind::PullRequest, pr.number)
}

fn receipt(item: &Item, note: u64, root: u64) -> CommentRef {
    let subject = subject(item);
    let id = format!("gl:note:{note}");
    CommentRef {
        discussion: Some(DiscussionHandle {
            subject: subject.clone(),
            discussion_id: Some(RemoteId::new(format!("gl:note:{root}"))),
            root_comment_id: Some(root),
            handle: Some(RemoteHandle::new("gl:disc:fixture")),
        }),
        subject,
        comment_id: RemoteId::new(&id),
        handle: Some(RemoteHandle::new(&id)),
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

fn gitlab_discussion(_item: &Item) -> Discussion {
    let mut discussion = discussion();
    discussion
        .review_comments
        .push(review_comment(4, Some(3), "2026-09-17T10:00:00Z"));
    for note in &mut discussion.review_comments {
        let id = format!("gl:note:{}", note.id);
        note.remote_id = Some(RemoteId::new(&id));
        note.handle = Some(RemoteHandle::new(&id));
    }
    discussion.review_threads = vec![perch_core::ReviewThreadState {
        remote_id: Some(RemoteId::new("gl:note:3")),
        handle: Some(RemoteHandle::new("gl:disc:fixture")),
        root_comment_id: 3,
        note_ids: Vec::new(),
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
    assert_eq!(local.remote.as_ref().unwrap().id.as_str(), "gl:note:3");
    assert_eq!(
        local.remote.as_ref().unwrap().reply_handle.as_str(),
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
    assert_eq!(
        reply.thread_remote_id.as_ref(),
        Some(&local.remote.as_ref().unwrap().id)
    );
    assert_eq!(
        reply.thread_reply_handle.as_ref(),
        Some(&local.remote.as_ref().unwrap().reply_handle)
    );
    assert_eq!(
        reply.thread_resolve_handle,
        local
            .remote
            .as_ref()
            .and_then(|r| r.remote_state.as_ref())
            .and_then(|s| s.resolve_handle.clone())
    );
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
        .find(|t| t.remote.is_some())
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
    wrong_thread.discussion.as_mut().unwrap().discussion_id = Some(RemoteId::new("gl:note:999"));
    assert!(cache
        .mark_remote_draft_posted(&lab.id, &message, &wrong_thread, None, None, true)
        .is_err());
    wrong_thread.discussion.as_mut().unwrap().discussion_id = Some(RemoteId::new("gl:note:3"));
    let mismatch_reply = perch_core::ReviewComment {
        in_reply_to_id: Some(3),
        ..d.review_comments[1].clone()
    };
    assert!(cache
        .mark_remote_draft_posted(
            &lab.id,
            &message,
            &receipt(&lab, 999, 999),
            Some(&mismatch_reply),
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
    cache
        .conn
        .execute_batch(
            "DROP INDEX IF EXISTS comment_threads_remote;
             DROP INDEX IF EXISTS comment_threads_root;
             DROP INDEX IF EXISTS comment_messages_remote;
             DROP INDEX IF EXISTS comment_threads_alias;
             DROP INDEX IF EXISTS comment_messages_alias;
             DROP TRIGGER IF EXISTS comment_message_scope_default;
             DROP TRIGGER IF EXISTS comment_message_scope_insert;
             DROP TRIGGER IF EXISTS comment_message_scope_update;
             DROP TRIGGER IF EXISTS comment_thread_scope_move;
             ALTER TABLE comment_threads DROP COLUMN root_comment_id;
             ALTER TABLE comment_threads DROP COLUMN reply_handle;
             ALTER TABLE comment_threads DROP COLUMN resolve_handle;
             ALTER TABLE comment_threads DROP COLUMN has_remote_state;
             ALTER TABLE comment_threads DROP COLUMN legacy_alias;
             ALTER TABLE comment_messages DROP COLUMN handle;
             ALTER TABLE comment_messages DROP COLUMN legacy_alias;
             ALTER TABLE comment_messages DROP COLUMN worktree_id;
             ALTER TABLE comment_threads ADD COLUMN github_id TEXT;
             ALTER TABLE comment_threads ADD COLUMN node_id TEXT;
             ALTER TABLE comment_messages ADD COLUMN github_id TEXT;
             ALTER TABLE comment_messages ADD COLUMN node_id TEXT;
             UPDATE meta SET value='43' WHERE key='schema_version';",
        )
        .unwrap();
}

fn downgrade_comments_to_v45(cache: &Cache) {
    cache
        .conn
        .execute_batch(
            "DROP INDEX IF EXISTS comment_threads_remote;
             DROP INDEX IF EXISTS comment_threads_root;
             DROP INDEX IF EXISTS comment_messages_remote;
             DROP INDEX IF EXISTS comment_threads_alias;
             DROP INDEX IF EXISTS comment_messages_alias;
             ALTER TABLE comment_threads DROP COLUMN root_comment_id;
             ALTER TABLE comment_threads DROP COLUMN reply_handle;
             ALTER TABLE comment_threads DROP COLUMN resolve_handle;
             ALTER TABLE comment_threads DROP COLUMN has_remote_state;
             ALTER TABLE comment_threads DROP COLUMN legacy_alias;
             ALTER TABLE comment_messages DROP COLUMN handle;
             ALTER TABLE comment_messages DROP COLUMN legacy_alias;
             ALTER TABLE comment_threads ADD COLUMN github_id TEXT;
             ALTER TABLE comment_threads ADD COLUMN node_id TEXT;
             ALTER TABLE comment_messages ADD COLUMN github_id TEXT;
             ALTER TABLE comment_messages ADD COLUMN node_id TEXT;
             CREATE UNIQUE INDEX IF NOT EXISTS comment_threads_remote
                 ON comment_threads(worktree_id,remote_id) WHERE remote_id IS NOT NULL;
             CREATE UNIQUE INDEX IF NOT EXISTS comment_messages_remote
                 ON comment_messages(worktree_id,remote_id) WHERE remote_id IS NOT NULL;
             CREATE UNIQUE INDEX IF NOT EXISTS comment_threads_native
                 ON comment_threads(worktree_id,github_id) WHERE github_id IS NOT NULL;
             CREATE UNIQUE INDEX IF NOT EXISTS comment_messages_native
                 ON comment_messages(worktree_id,github_id) WHERE github_id IS NOT NULL;
             UPDATE meta SET value='45' WHERE key='schema_version';",
        )
        .unwrap();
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
    let mut gh_disc = discussion();
    for note in &mut gh_disc.review_comments {
        note.remote_id = Some(RemoteId::new(format!("gh:rc:{}", note.id)));
        note.handle = Some(RemoteHandle::new(format!("PRRC_{}", note.id)));
    }
    gh_disc.review_threads = vec![perch_core::ReviewThreadState {
        remote_id: Some(RemoteId::new("gh:rc:3")),
        handle: Some(RemoteHandle::new("PRRT_3")),
        root_comment_id: 3,
        note_ids: Vec::new(),
        resolved: false,
        outdated: false,
        can_resolve: true,
    }];
    cache.store_discussion(&gh.id, &gh_disc).unwrap();
    cache
        .store_discussion(&lab.id, &gitlab_discussion(&lab))
        .unwrap();
    let old = cache.load_comment_threads(&gh.id).unwrap().remove(0);
    assert_eq!(old.id, "gh-3");
    assert_eq!(old.remote.as_ref().unwrap().id.as_str(), "gh:rc:3");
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
    assert_eq!(t.remote.as_ref().unwrap().id.as_str(), "gh:rc:3");
    assert_eq!(t.messages[0].id, "authored-root");
    assert_eq!(t.messages[0].body, "as authored");
    assert_eq!(
        t.messages[0].remote_id.as_ref().unwrap().as_str(),
        "gh:rc:3"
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
fn store_discussion_with_delegates_file_anchor_resolution_and_strips_permalink_header() {
    fn resolver<'a>(
        comment: &'a perch_core::ReviewComment,
        head: &str,
    ) -> Option<(comments::Anchor, &'a str)> {
        let (repo, _) = comment.html_url.rsplit_once("/pull/")?;
        comments::anchor_from_permalink(comment, head, &format!("{repo}/blob/"))
    }

    let mut d = discussion();
    let note = &mut d.review_comments[0];
    note.line = None;
    note.original_line = None;
    note.path = "a b".into();
    note.commit_id = "head".into();
    note.original_commit_id = "head".into();
    note.html_url = "https://forge.example/o/r/pull/3#note_3".into();
    note.body = "https://forge.example/o/r/blob/head/a%20b#L4-L9\n\nreview".into();
    let threads = cached_review_threads(&d, "item", "head", resolver);
    let anchor = threads[0].anchor.as_ref().unwrap();
    assert_eq!((anchor.start_line, anchor.line), (4, 9));
    assert_eq!(threads[0].messages[0].body, "review");
    d.review_comments[0].body =
        "https://forge.example/o/other/blob/head/a%20b#L4-L9\n\nreview".into();
    assert!(cached_review_threads(&d, "item", "head", resolver)[0]
        .anchor
        .is_none());

    let cache = Cache::open_in_memory().unwrap();
    let (_, item) = same_numbers(&cache);
    let mut persisted = discussion();
    persisted.review_comments[0].line = None;
    persisted.review_comments[0].original_line = None;
    persisted.review_comments[0].path = "a b".into();
    persisted.review_comments[0].commit_id = "head".into();
    persisted.review_comments[0].original_commit_id = "head".into();
    persisted.review_comments[0].html_url = "https://forge.example/o/r/pull/3#note_3".into();
    persisted.review_comments[0].body =
        "https://forge.example/o/r/blob/head/a%20b#L4-L9\n\nreview".into();
    cache
        .store_discussion_with(&item.id, &persisted, resolver)
        .unwrap();
    let stored = cache.load_comment_threads(&item.id).unwrap();
    let stored_anchor = stored[0].anchor.as_ref().unwrap();
    assert_eq!((stored_anchor.start_line, stored_anchor.line), (4, 9));
    assert_eq!(stored[0].messages[0].body, "review");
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
            remote_id: c.remote_id,
            handle: c.handle,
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
    d.review_threads[0].note_ids = vec![3, 4];
    d.comments = notes;
    d.comments.reverse();
    let mut plain = d.comments[0].clone();
    plain.id = 100;
    plain.remote_id = Some(RemoteId::new("gl:note:100"));
    plain.handle = Some(RemoteHandle::new("gl:note:100"));
    d.comments.push(plain);
    cache.store_discussion(&item.id, &d).unwrap();
    let threads = cache.load_comment_threads(&item.id).unwrap();
    assert_eq!(threads.len(), 1);
    let t = &threads[0];
    assert!(t.anchor.is_none() && !t.outdated && t.resolvable());
    assert_eq!(t.remote.as_ref().unwrap().id.as_str(), "gl:note:3");
    assert_eq!(
        t.remote.as_ref().unwrap().reply_handle.as_str(),
        "gl:disc:fixture"
    );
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
    assert!(before.on_github());
    assert_eq!(before.remote.as_ref().unwrap().id.as_str(), "gl:note:3");
    assert!(before.messages.iter().all(|m| m.from_github()));
    cache
        .store_discussion(&item.id, &gitlab_discussion(&item))
        .unwrap();
    let after = cache.load_comment_threads(&item.id).unwrap().remove(0);
    assert_eq!(after.id, thread.id);
    assert_eq!(after.remote.as_ref().unwrap().id.as_str(), "gl:note:3");
    assert_eq!(after.messages.len(), 2);
    assert!(after.messages.iter().any(
        |m| m.id == reply.id && m.remote_id.as_ref().map(RemoteId::as_str) == Some("gl:note:4")
    ));
    let mut no_resolve_handle = after;
    if let Some(state) = no_resolve_handle
        .remote
        .as_mut()
        .and_then(|r| r.remote_state.as_mut())
    {
        state.resolve_handle = None;
    }
    assert!(!no_resolve_handle.resolvable());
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
    assert_eq!(
        thread.remote.as_ref().unwrap().id,
        RemoteId::new("gl:note:3")
    );
    let v0 = perch_core::decode_legacy_v0(&thread.remote.as_ref().unwrap().reply_handle).unwrap();
    assert_eq!(v0.node_id.as_deref(), Some("gl:disc:fixture"));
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
        assert!(!msg.is_draft());
    }
    cache
        .store_discussion(&lab.id, &gitlab_discussion(&lab))
        .unwrap();
    let refreshed = cache.load_comment_threads(&lab.id).unwrap().remove(0);
    assert_eq!(refreshed.id, "old-thread");
    assert_eq!(refreshed.messages[0].id, "first-local-id");
    assert_eq!(refreshed.messages[1].id, "second-local-id");
    assert_eq!(
        refreshed.messages[0]
            .remote_id
            .as_ref()
            .map(RemoteId::as_str),
        Some("gl:note:3")
    );
    assert_eq!(
        refreshed.messages[1]
            .remote_id
            .as_ref()
            .map(RemoteId::as_str),
        Some("gl:note:4")
    );
}

#[test]
fn v45_to_v46_migrates_forges_preserves_rest_state_and_adopts_v43_node_only_rows() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("v45.db");
    let (gh, lab) = {
        let cache = Cache::open(&file, None).unwrap();
        let (gh, lab) = same_numbers(&cache);
        let mut bb = lab.clone();
        bb.id = "bb/item:9".into();
        bb.repo = "bitbucket.org/our/repo".parse().unwrap();
        if let Some(ItemSubject::PullRequest(pr)) = &mut bb.subject {
            pr.repo = bb.repo.clone();
            pr.head_repo = Some(pr.repo.clone());
        }
        cache.insert_item(&bb).unwrap();
        downgrade_comments_to_v45(&cache);
        cache.conn.execute_batch(
            "INSERT INTO comment_threads(id,worktree_id,origin,github_id,node_id,remote_id,outdated,resolved,can_resolve,created_at) VALUES
                ('t-rest', 'item-pr-7', 'github', '30', NULL, 'gh:rest:30', 1, 0, 0, '2026-09-18T08:00:00Z'),
                ('t-gql',  'item-pr-7', 'github', '12', 'PRRT_4', 'gh:node:PRRT_4', 0, 1, 1, '2026-09-18T08:05:00Z'),
                ('t-node', 'item-pr-7', 'github', NULL, 'PRRT_43', 'gh:node:PRRT_43', 0, 1, 1, '2026-09-18T08:10:00Z'),
                ('t-gl',   'other/item:7', 'github', '501', 'gl:disc:0123456789012345678901234567890123456789', 'gl:disc:0123456789012345678901234567890123456789', 0, 0, 1, '2026-09-18T08:15:00Z'),
                ('t-bb',   'bb/item:9', 'github', '701', 'bb:comment:701', 'bb:comment:701', 0, 0, 0, '2026-09-18T08:20:00Z');
             INSERT INTO comment_messages(id,thread_id,worktree_id,origin,github_id,node_id,remote_id,author_kind,body,created_at) VALUES
                ('m-rest', 't-rest', 'item-pr-7', 'github', '30', NULL, 'gh:rest:30', 'github_user', 'rest root', '2026-09-18T08:00:00Z'),
                ('m-gql',  't-gql',  'item-pr-7', 'github', '12', 'PRRC_12', 'gh:node:PRRC_12', 'github_user', 'gql root', '2026-09-18T08:05:00Z'),
                ('m-node', 't-node', 'item-pr-7', 'github', NULL, 'PRRC_43', 'gh:node:PRRC_43', 'github_user', 'node root', '2026-09-18T08:10:00Z'),
                ('m-node-draft', 't-node', 'item-pr-7', 'github', NULL, NULL, NULL, 'user', 'keep uuid', '2026-09-18T08:11:00Z'),
                ('m-gl',   't-gl',   'other/item:7', 'github', '501', 'gl:note:501', 'gl:note:501', 'github_user', 'gl root', '2026-09-18T08:15:00Z'),
                ('m-bb',   't-bb',   'bb/item:9', 'github', '701', 'bb:comment:701', 'bb:comment:701', 'github_user', 'bb root', '2026-09-18T08:20:00Z');"
        ).unwrap();
        let mut node_run = run("run-v43-node", "t-node", RunStatus::Completed);
        node_run.owner = RunOwner::Discussion {
            item_id: gh.id.clone(),
            thread_id: "t-node".into(),
            request_id: "m-node-draft".into(),
        };
        super::super::insert_run_row(&cache.conn, &node_run).unwrap();
        cache
            .conn
            .execute(
                "UPDATE comment_messages SET run_id='run-v43-node' WHERE id='m-node-draft'",
                [],
            )
            .unwrap();
        (gh, lab)
    };

    let (cache, outcome) = Cache::open_with_outcome(&file, None).unwrap();
    assert_eq!(
        outcome,
        CacheOpen::Migrated {
            from: 45,
            to: SCHEMA_VERSION
        }
    );
    assert!(dir.path().join("v45.db.v45.bak").is_file());

    let gh_threads = cache.load_comment_threads(&gh.id).unwrap();
    let by_id = |id: &str| gh_threads.iter().find(|t| t.id == id).unwrap();
    let t_rest = by_id("t-rest");
    assert_eq!(t_rest.remote.as_ref().unwrap().id.as_str(), "gh:rc:30");
    assert_eq!(t_rest.remote.as_ref().unwrap().remote_state, None);
    let t_gql = by_id("t-gql");
    assert_eq!(t_gql.remote.as_ref().unwrap().id.as_str(), "gh:rc:12");
    assert!(t_gql.remote.as_ref().unwrap().remote_state.is_some());
    assert!(t_gql.resolvable() && t_gql.resolved);
    let gql_v0 = perch_core::decode_legacy_v0(
        t_gql
            .remote
            .as_ref()
            .unwrap()
            .remote_state
            .as_ref()
            .unwrap()
            .resolve_handle
            .as_ref()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(gql_v0.node_id.as_deref(), Some("PRRT_4"));

    let gl_threads = cache.load_comment_threads(&lab.id).unwrap();
    assert_eq!(
        gl_threads[0].remote.as_ref().unwrap().id.as_str(),
        "gl:note:501"
    );
    let bb_threads = cache.load_comment_threads("bb/item:9").unwrap();
    assert_eq!(
        bb_threads[0].remote.as_ref().unwrap().id.as_str(),
        "bb:comment:701"
    );

    // Refresh:
    // - t-rest gets a REST-only refresh (`remote_state: None`) with outdated=false -> writes outdated (third SQL case!)
    // - t-gql gets a REST-only refresh (`remote_state: None`) -> MUST preserve resolved=true, can_resolve=true, resolve_handle, outdated=false!
    // - t-node gets enriched with numeric id 430 + node_id PRRT_43 -> MUST adopt t-node / m-node via legacy_alias, keeping draft UUID & run link!
    let make_thread = |id: &str,
                       rid: &str,
                       reply_h: &str,
                       msg_id: &str,
                       msg_h: &str,
                       outdated: bool,
                       state: Option<ThreadRemoteState>| CommentThread {
        id: id.into(),
        worktree_id: gh.id.clone(),
        origin: ThreadOrigin::Remote,
        remote: Some(perch_core::RemoteThread {
            id: RemoteId::new(rid),
            root_comment_id: RemoteId::new(rid),
            reply_handle: RemoteHandle::new(reply_h),
            remote_state: state,
        }),
        anchor: None,
        outdated,
        resolved: false,
        can_resolve: false,
        created_at: stamp_of("2026-09-18T08:00:00Z"),
        messages: vec![CommentMessage {
            id: msg_id.into(),
            thread_id: id.into(),
            origin: ThreadOrigin::Remote,
            author: Author::RemoteUser("alice".into()),
            body: "updated".into(),
            created_at: stamp_of("2026-09-18T08:00:00Z"),
            run: None,
            remote_id: Some(RemoteId::new(rid)),
            handle: Some(RemoteHandle::new(msg_h)),
            html_url: None,
            diff_hunk: None,
            reactions: Reactions::default(),
        }],
    };
    ingest_review_threads(
        &cache.conn,
        &gh.id,
        &[
            make_thread(
                "remote:9:item-pr-7:30",
                "gh:rc:30",
                "gh:rc:30",
                "remote:9:item-pr-7:30",
                "gh:rc:30",
                false,
                None,
            ),
            make_thread(
                "remote:9:item-pr-7:12",
                "gh:rc:12",
                "gh:rc:12",
                "remote:9:item-pr-7:12",
                "PRRC_12",
                true,
                None,
            ),
            make_thread(
                "remote:9:item-pr-7:430",
                "gh:rc:430",
                "gh:rc:430",
                "remote:9:item-pr-7:430",
                "PRRC_43",
                false,
                Some(ThreadRemoteState {
                    resolve_handle: Some(RemoteHandle::new("PRRT_43")),
                    outdated: false,
                    resolved: true,
                    can_resolve: true,
                }),
            ),
        ],
    )
    .unwrap();

    let after = cache.load_comment_threads(&gh.id).unwrap();
    assert_eq!(after.len(), 3);
    let after_by = |id: &str| after.iter().find(|t| t.id == id).unwrap();
    assert!(
        !after_by("t-rest").outdated,
        "third SQL case updated outdated when has_remote_state was 0"
    );
    let g = after_by("t-gql");
    assert!(g.resolved && g.can_resolve && !g.outdated);
    assert!(g
        .remote
        .as_ref()
        .unwrap()
        .remote_state
        .as_ref()
        .unwrap()
        .resolve_handle
        .is_some());
    let n = after_by("t-node");
    assert_eq!(n.remote.as_ref().unwrap().id.as_str(), "gh:rc:430");
    assert_eq!(n.messages[0].id, "m-node");
    assert_eq!(n.messages[1].id, "m-node-draft");
    assert_eq!(n.messages[1].run.as_ref().unwrap().id, "run-v43-node");
}

#[test]
fn mark_receipt_adopts_migrated_v43_node_only_thread_before_any_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cache.db");
    let gh;
    {
        let cache = Cache::open(&file, None).unwrap();
        (gh, _) = same_numbers(&cache);
        downgrade_comments_to_v43(&cache);
        cache.conn.execute(
            "INSERT INTO comment_threads(id,worktree_id,origin,github_id,remote_id,node_id,created_at)
             VALUES ('t-node',?1,'github',NULL,NULL,'PRRT_43','2026-09-18T09:00:00Z')",
            [&gh.id],
        ).unwrap();
        cache.conn.execute_batch(
            "INSERT INTO comment_messages(id,thread_id,origin,github_id,remote_id,node_id,author_kind,body,created_at)
             VALUES ('m-node','t-node','github',NULL,NULL,'PRRC_43','github_user','root','2026-09-18T09:00:00Z'),
                    ('m-draft-1','t-node','github',NULL,NULL,NULL,'user','reply one','2026-09-18T09:05:00Z'),
                    ('m-draft-2','t-node','github',NULL,NULL,NULL,'user','reply two','2026-09-18T09:06:00Z');"
        ).unwrap();
    }
    let cache = Cache::open(&file, None).unwrap();

    // First post carries only the thread node handle (no discussion root ID yet):
    // must keep `legacy_alias` intact so refresh or a later receipt can still match.
    let sub = subject(&gh);
    let opaque_only_reply = CommentRef {
        subject: sub.clone(),
        comment_id: RemoteId::new("gh:rc:431"),
        handle: Some(RemoteHandle::new("PRRC_431")),
        native_id: Some(431),
        kind: CommentKind::Line,
        discussion: Some(DiscussionHandle {
            subject: sub.clone(),
            discussion_id: None,
            root_comment_id: None,
            handle: Some(RemoteHandle::new("PRRT_43")),
        }),
    };
    cache
        .mark_remote_draft_posted(&gh.id, "m-draft-1", &opaque_only_reply, None, None, false)
        .unwrap();
    let alias_after_opaque: Option<String> = cache
        .conn
        .query_row(
            "SELECT legacy_alias FROM comment_threads WHERE id='t-node'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(alias_after_opaque.as_deref(), Some("PRRT_43"));

    // Posting with a mismatched thread node handle while `remote_id` is still None must fail.
    let wrong_thread_reply = CommentRef {
        comment_id: RemoteId::new("gh:rc:999"),
        handle: Some(RemoteHandle::new("PRRC_999")),
        native_id: Some(999),
        discussion: Some(DiscussionHandle {
            subject: sub.clone(),
            discussion_id: None,
            root_comment_id: None,
            handle: Some(RemoteHandle::new("PRRT_OTHER")),
        }),
        ..opaque_only_reply.clone()
    };
    assert!(matches!(
        cache.mark_remote_draft_posted(&gh.id, "m-draft-2", &wrong_thread_reply, None, None, false),
        Err(CacheError::Corrupt(_))
    ));

    // Posting with the thread root ID adopts the migrated v43 thread and clears `legacy_alias`.
    let resolving_reply = CommentRef {
        comment_id: RemoteId::new("gh:rc:432"),
        handle: Some(RemoteHandle::new("PRRC_432")),
        native_id: Some(432),
        discussion: Some(DiscussionHandle {
            subject: sub,
            discussion_id: Some(RemoteId::new("gh:rc:430")),
            root_comment_id: Some(430),
            handle: Some(RemoteHandle::new("PRRT_43")),
        }),
        ..opaque_only_reply
    };
    cache
        .mark_remote_draft_posted(&gh.id, "m-draft-2", &resolving_reply, None, None, false)
        .unwrap();
    let (adopted_remote, alias_after_adopt): (Option<String>, Option<String>) = cache
        .conn
        .query_row(
            "SELECT remote_id, legacy_alias FROM comment_threads WHERE id='t-node'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(adopted_remote.as_deref(), Some("gh:rc:430"));
    assert_eq!(alias_after_adopt, None);
    let t = cache.load_comment_threads(&gh.id).unwrap().remove(0);
    assert_eq!(t.id, "t-node");
    assert_eq!(t.remote.as_ref().unwrap().id.as_str(), "gh:rc:430");
}

#[test]
fn rest_only_first_refresh_adopts_migrated_v43_node_only_thread_and_keeps_draft() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cache.db");
    let gh;
    {
        let cache = Cache::open(&file, None).unwrap();
        (gh, _) = same_numbers(&cache);
        downgrade_comments_to_v43(&cache);
        // Thread row lacks `node_id`; only the root message row carried `PRRC_43`.
        cache.conn.execute(
            "INSERT INTO comment_threads(id,worktree_id,origin,github_id,remote_id,node_id,created_at)
             VALUES ('t-node',?1,'github',NULL,NULL,NULL,'2026-09-18T09:00:00Z')",
            [&gh.id],
        ).unwrap();
        cache.conn.execute_batch(
            "INSERT INTO comment_messages(id,thread_id,origin,github_id,remote_id,node_id,author_kind,body,created_at)
             VALUES ('m-node','t-node','github',NULL,NULL,'PRRC_43','github_user','root','2026-09-18T09:00:00Z'),
                    ('m-node-draft','t-node','github',NULL,NULL,NULL,'user','my draft','2026-09-18T09:05:00Z');"
        ).unwrap();
    }
    let cache = Cache::open(&file, None).unwrap();

    // REST-only refresh (`remote_state: None`) matches `comment_messages.legacy_alias = 'PRRC_43'`.
    let rest_thread = CommentThread {
        id: "remote:9:item-pr-7:430".into(),
        worktree_id: gh.id.clone(),
        origin: ThreadOrigin::Remote,
        remote: Some(perch_core::RemoteThread {
            id: RemoteId::new("gh:rc:430"),
            root_comment_id: RemoteId::new("gh:rc:430"),
            reply_handle: RemoteHandle::new("gh:rc:430"),
            remote_state: None,
        }),
        anchor: None,
        outdated: false,
        resolved: false,
        can_resolve: false,
        created_at: stamp_of("2026-09-18T09:00:00Z"),
        messages: vec![CommentMessage {
            id: "remote:9:item-pr-7:430".into(),
            thread_id: "remote:9:item-pr-7:430".into(),
            origin: ThreadOrigin::Remote,
            author: Author::RemoteUser("alice".into()),
            body: "root updated".into(),
            created_at: stamp_of("2026-09-18T09:00:00Z"),
            run: None,
            remote_id: Some(RemoteId::new("gh:rc:430")),
            handle: Some(RemoteHandle::new("PRRC_43")),
            html_url: None,
            diff_hunk: None,
            reactions: Reactions::default(),
        }],
    };
    ingest_review_threads(&cache.conn, &gh.id, &[rest_thread]).unwrap();

    let after = cache.load_comment_threads(&gh.id).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, "t-node");
    assert_eq!(after[0].remote.as_ref().unwrap().id.as_str(), "gh:rc:430");
    assert_eq!(after[0].messages[0].id, "m-node");
    assert_eq!(after[0].messages[0].body, "root updated");
    assert_eq!(after[0].messages[1].id, "m-node-draft");
    assert!(after[0].messages[1].is_draft());
    let drafts = cache.load_drafts(&gh.id).unwrap();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].message_id, "m-node-draft");
}
