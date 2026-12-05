use super::*;
use perch_core::{
    CommentKind, CommentRef, RemoteHandle, RemoteId, SubjectKey, ThreadRef, ThreadRemoteState,
};

fn subject(item: &Item) -> SubjectKey {
    let pr = item.pull_request().unwrap();
    SubjectKey::new(pr.repo.clone(), SubjectKind::PullRequest, pr.number)
}

fn receipt(item: &Item, note: u64, root: u64) -> CommentRef {
    let subject = subject(item);
    let id = format!("gl:note:{note}");
    CommentRef {
        thread: Some(ThreadRef {
            subject: subject.clone(),
            id: RemoteId::new(format!("gl:note:{root}")),
            handle: RemoteHandle::new("gl:disc:fixture"),
        }),
        subject,
        kind: CommentKind::Line,
        id: RemoteId::new(&id),
        handle: RemoteHandle::new(&id),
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
        local
            .remote
            .as_ref()
            .unwrap()
            .reply_handle
            .as_ref()
            .map(RemoteHandle::as_str),
        Some("gl:disc:fixture")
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
        local.remote.as_ref().unwrap().reply_handle.as_ref()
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
    wrong_thread.thread.as_mut().unwrap().id = RemoteId::new("gl:note:999");
    assert!(cache
        .mark_remote_draft_posted(&lab.id, &message, &wrong_thread, None, None, true)
        .is_err());
    wrong_thread.thread.as_mut().unwrap().id = RemoteId::new("gl:note:3");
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
        && m.remote_id.as_ref() == Some(&target.id)));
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
    assert!(t.can_resolve && t.resolved);
    // Kept without a resolve handle until the next read gives one.
    let state = t.remote.as_ref().unwrap().remote_state.as_ref().unwrap();
    assert_eq!(state.resolve_handle, None);
    assert!(!t.resolvable());
    assert!(t.may_resolve(), "offered, and read again for the handle");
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
        t.remote
            .as_ref()
            .unwrap()
            .reply_handle
            .as_ref()
            .map(RemoteHandle::as_str),
        Some("gl:disc:fixture")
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
    let root = &thread.messages[0].id;
    cache
        .mark_remote_draft_posted(&item.id, root, &target, None, None, true)
        .unwrap();
    let reply = draft("own-reply", &thread.id, "2026-09-19T08:01:00Z");
    target.id = RemoteId::new("gl:note:4");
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
    // The upgrade keeps no handle for the thread; the read below gives it one.
    assert_eq!(thread.remote.as_ref().unwrap().reply_handle, None);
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
    assert_eq!(
        refreshed.remote.as_ref().unwrap().reply_handle,
        Some(RemoteHandle::new("gl:disc:fixture"))
    );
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
    assert!(t_gql.resolved && t_gql.can_resolve);
    // The upgrade keeps no handle: the next read gives each row its own, and
    // the engine reads the item again before acting on a row without one.
    assert_eq!(
        t_gql.remote.as_ref().unwrap().remote_state,
        Some(ThreadRemoteState {
            resolve_handle: None,
            outdated: false,
            resolved: true,
            can_resolve: true,
        })
    );
    assert!(gh_threads.iter().all(
        |t| t.remote.as_ref().is_some_and(|r| r.reply_handle.is_none())
            && t.messages.iter().all(|m| m.handle.is_none())
    ));
    // As a GraphQL read of the thread leaves it.
    cache
        .conn
        .execute(
            "UPDATE comment_threads SET resolve_handle='PRRT_4' WHERE id='t-gql'",
            [],
        )
        .unwrap();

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
            reply_handle: Some(RemoteHandle::new(reply_h)),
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
                "remote:9:item-pr-7:gh:rc:30",
                "gh:rc:30",
                "gh:rc:30",
                "remote:9:item-pr-7:gh:rc:30",
                "gh:rc:30",
                false,
                None,
            ),
            make_thread(
                "remote:9:item-pr-7:gh:rc:12",
                "gh:rc:12",
                "gh:rc:12",
                "remote:9:item-pr-7:gh:rc:12",
                "PRRC_12",
                true,
                None,
            ),
            make_thread(
                "remote:9:item-pr-7:gh:rc:430",
                "gh:rc:430",
                "gh:rc:430",
                "remote:9:item-pr-7:gh:rc:430",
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

    // The migration names the thread only by its root's node, a non-canonical
    // `RemoteId`. A first post whose receipt names the thread by that id and
    // its node keeps it so: `legacy_alias` stays intact, so a refresh or a
    // later receipt can still match.
    let sub = subject(&gh);
    let (migrated_remote, _): (Option<String>, Option<String>) = cache
        .conn
        .query_row(
            "SELECT remote_id, legacy_alias FROM comment_threads WHERE id='t-node'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let migrated_remote = migrated_remote.expect("the migration names the thread");
    assert!(migrated_remote.starts_with("gh:node:"), "{migrated_remote}");
    let opaque_only_reply = CommentRef {
        subject: sub.clone(),
        kind: CommentKind::Line,
        id: RemoteId::new("gh:rc:431"),
        handle: RemoteHandle::new("PRRC_431"),
        thread: Some(ThreadRef {
            subject: sub.clone(),
            id: RemoteId::new(&migrated_remote),
            handle: RemoteHandle::new("PRRT_43"),
        }),
    };
    cache
        .mark_remote_draft_posted(&gh.id, "m-draft-1", &opaque_only_reply, None, None, false)
        .unwrap();
    let (remote_after_opaque, alias_after_opaque): (Option<String>, Option<String>) = cache
        .conn
        .query_row(
            "SELECT remote_id, legacy_alias FROM comment_threads WHERE id='t-node'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(remote_after_opaque, Some(migrated_remote));
    assert_eq!(alias_after_opaque.as_deref(), Some("PRRT_43"));

    // Posting with a thread handle that matches neither the thread's alias
    // nor its migrated `RemoteId` must fail.
    let wrong_thread_reply = CommentRef {
        id: RemoteId::new("gh:rc:999"),
        handle: RemoteHandle::new("PRRC_999"),
        thread: Some(ThreadRef {
            subject: sub.clone(),
            id: RemoteId::new("gh:rc:430"),
            handle: RemoteHandle::new("PRRT_OTHER"),
        }),
        ..opaque_only_reply.clone()
    };
    assert!(matches!(
        cache.mark_remote_draft_posted(&gh.id, "m-draft-2", &wrong_thread_reply, None, None, false),
        Err(CacheError::Corrupt(_))
    ));

    // Posting with the thread root ID adopts the migrated v43 thread and clears `legacy_alias`.
    let resolving_reply = CommentRef {
        id: RemoteId::new("gh:rc:432"),
        handle: RemoteHandle::new("PRRC_432"),
        thread: Some(ThreadRef {
            subject: sub,
            id: RemoteId::new("gh:rc:430"),
            handle: RemoteHandle::new("PRRT_43"),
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
        id: "remote:9:item-pr-7:gh:rc:430".into(),
        worktree_id: gh.id.clone(),
        origin: ThreadOrigin::Remote,
        remote: Some(perch_core::RemoteThread {
            id: RemoteId::new("gh:rc:430"),
            root_comment_id: RemoteId::new("gh:rc:430"),
            reply_handle: Some(RemoteHandle::new("gh:rc:430")),
            remote_state: None,
        }),
        anchor: None,
        outdated: false,
        resolved: false,
        can_resolve: false,
        created_at: stamp_of("2026-09-18T09:00:00Z"),
        messages: vec![CommentMessage {
            id: "remote:9:item-pr-7:gh:rc:430".into(),
            thread_id: "remote:9:item-pr-7:gh:rc:430".into(),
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

/// A discussion and an issue an older build kept without `RemoteId`s read
/// with the ids their forge gives those rows now, so the rows can be matched,
/// reacted to and edited before the next fetch.
#[test]
fn rows_kept_without_remote_ids_read_with_them() {
    let cache = Cache::open_in_memory().unwrap();
    let item = pr_item(7);
    cache.insert_item(&item).unwrap();
    let legacy = serde_json::json!({
        "node_id": "PR_1",
        "opened_at": null,
        "body": "",
        "comments": [{
            "id": 11, "node_id": "IC_11", "user": "a", "user_avatar_url": "", "body": "q",
            "created_at": "2026-09-15T09:14:00Z", "updated_at": null, "html_url": ""
        }],
        "reviews": [{
            "id": 9, "node_id": "PRR_9", "user": "r", "body": "nice", "state": "APPROVED",
            "submitted_at": null, "html_url": ""
        }],
        "review_comments": [],
        "events": []
    });
    cache
        .conn
        .execute(
            "INSERT INTO discussions (item_id, fetched_at, json) VALUES (?1, ?2, ?3)",
            params![item.id, Timestamp::now().to_string(), legacy.to_string()],
        )
        .unwrap();
    let (_, kept) = cache.load_discussion(&item.id).unwrap().unwrap();
    assert_eq!(kept.target_key(), Some("gh:body"));
    assert_eq!(kept.comments[0].target_key(), Some("gh:ic:11"));
    assert_eq!(kept.reviews[0].target_key(), Some("gh:rev:9"));

    // As schema 47 leaves one an older build kept with its node and no id:
    // the node as its handle.
    let mut issue_item = item.clone();
    issue_item.id = "item-issue-8".into();
    issue_item.subject = Some(ItemSubject::Issue(perch_core::items::Issue {
        number: 8,
        remote_id: None,
        handle: Some(RemoteHandle::new("I_8")),
        title: "t".into(),
        body: String::new(),
        reactions: Reactions::default(),
        viewer_can_update: false,
        state: "open".into(),
        state_reason: None,
        author_login: String::new(),
        author_avatar_url: String::new(),
        labels: Vec::new(),
        assignees: Vec::new(),
        comments: 0,
        created_at: None,
        html_url: None,
        updated_at: Timestamp::now(),
        repo: item.repo.clone(),
    }));
    cache.insert_item(&issue_item).unwrap();
    let issue = cache
        .load_items()
        .unwrap()
        .into_iter()
        .find(|i| i.id == issue_item.id)
        .and_then(|i| i.issue().cloned())
        .expect("the issue reads");
    assert_eq!(issue.target_key(), Some("gh:body"));
    assert_eq!(issue.handle, Some(RemoteHandle::new("I_8")));
}

/// The threads of `discussion()`'s line comment 3, with GitHub's state for it.
fn discussion_with_thread() -> Discussion {
    let mut d = discussion();
    d.review_threads = vec![perch_core::ReviewThreadState {
        remote_id: Some(RemoteId::new("gh:rc:3")),
        handle: Some(RemoteHandle::new("PRRT_3")),
        root_comment_id: 3,
        note_ids: Vec::new(),
        resolved: true,
        outdated: false,
        can_resolve: true,
    }];
    d
}

/// Every handle an item's threads and messages are kept with, by row.
fn handles_of(cache: &Cache, item_id: &str) -> Vec<(String, Option<String>, Option<String>)> {
    cache
        .conn
        .prepare(
            "SELECT id, reply_handle, resolve_handle FROM comment_threads WHERE worktree_id=?1
             UNION ALL
             SELECT id, handle, NULL FROM comment_messages WHERE worktree_id=?1
             ORDER BY 1",
        )
        .unwrap()
        .query_map([item_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// Key an item's remote threads and messages as a v46 cache keeps them: a
/// build before v47 keyed a row whose `RemoteId` ends in a number by its
/// item and that number alone, `remote:9:item-pr-7:3` for `gh:rc:3`, where
/// a read now keys a row it first sees by the whole `RemoteId`.
fn key_by_number_as_v46(cache: &Cache, item_id: &str) {
    let rows = |table: &str| -> Vec<(String, String)> {
        cache
            .conn
            .prepare(&format!(
                "SELECT id, remote_id FROM {table} WHERE worktree_id=?1 AND remote_id IS NOT NULL"
            ))
            .unwrap()
            .query_map([item_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let by_number = |remote_id: &str| {
        let (_, number) = remote_id.rsplit_once(':').unwrap();
        assert!(number.parse::<u64>().is_ok(), "{remote_id}");
        format!("remote:{}:{item_id}:{number}", item_id.len())
    };
    let threads = rows("comment_threads");
    let messages = rows("comment_messages");
    cache.conn.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
    for (id, remote_id) in threads {
        let old = by_number(&remote_id);
        cache
            .conn
            .execute("UPDATE comment_threads SET id=?2 WHERE id=?1", [&id, &old])
            .unwrap();
        cache
            .conn
            .execute(
                "UPDATE comment_messages SET thread_id=?2 WHERE thread_id=?1",
                [&id, &old],
            )
            .unwrap();
    }
    for (id, remote_id) in messages {
        cache
            .conn
            .execute(
                "UPDATE comment_messages SET id=?2 WHERE id=?1",
                [&id, &by_number(&remote_id)],
            )
            .unwrap();
    }
    cache.conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
}

/// A v46 cache kept what an older build knew of a row in a `legacy_v0:`
/// handle. v47 clears every one and keeps the rest: ids, roots, aliases,
/// drafts, runs and findings, and every handle that is not an envelope. A
/// read then gives each row its handle back, on the row under the key the
/// older build gave it.
#[test]
fn v47_clears_legacy_handles_and_keeps_ids_aliases_drafts_runs_and_findings() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("v46.db");
    let (gh, lab, thread_id, root_id, native, issue_id);
    {
        let cache = Cache::open(&file, None).unwrap();
        (gh, lab) = same_numbers(&cache);
        // A forge's own handles, beside the envelopes, are left as they are.
        cache
            .store_discussion(&lab.id, &gitlab_discussion(&lab))
            .unwrap();
        native = handles_of(&cache, &lab.id);
        assert!(
            native
                .iter()
                .any(|(_, h, _)| h.as_deref() == Some("gl:disc:fixture")),
            "{native:?}"
        );
        // An issue's description handle, kept in its item.
        let mut issue_item = gh.clone();
        issue_item.id = "item-issue-8".into();
        issue_id = issue_item.id.clone();
        issue_item.subject = Some(ItemSubject::Issue(perch_core::items::Issue {
            number: 8,
            remote_id: Some(RemoteId::new("gh:body")),
            handle: Some(RemoteHandle::new("I_8")),
            title: "t".into(),
            body: String::new(),
            reactions: Reactions::default(),
            viewer_can_update: false,
            state: "open".into(),
            state_reason: None,
            author_login: String::new(),
            author_avatar_url: String::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
            comments: 0,
            created_at: None,
            html_url: None,
            updated_at: Timestamp::now(),
            repo: gh.repo.clone(),
        }));
        cache.insert_item(&issue_item).unwrap();
        cache
            .conn
            .execute(
                r#"UPDATE items SET subject_json=json_set(subject_json, '$.handle',
                     'legacy_v0:{"node_id":"I_8"}', '$.node_id', 'I_8') WHERE id=?1"#,
                [&issue_id],
            )
            .unwrap();
        cache
            .store_discussion(&gh.id, &discussion_with_thread())
            .unwrap();
        key_by_number_as_v46(&cache, &gh.id);
        let thread = cache.load_comment_threads(&gh.id).unwrap().remove(0);
        thread_id = thread.id.clone();
        root_id = thread.messages[0].id.clone();
        assert_eq!(
            (thread_id.as_str(), root_id.as_str()),
            ("remote:9:item-pr-7:3", "remote:9:item-pr-7:3"),
            "kept under the number alone, as an older build kept them"
        );
        cache
            .insert_draft(&draft("kept-draft", &thread_id, "2026-09-19T08:00:00Z"))
            .unwrap();
        let mut prior = run("kept-run", &thread_id, RunStatus::Completed);
        prior.owner = RunOwner::Discussion {
            item_id: gh.id.clone(),
            thread_id: thread_id.clone(),
            request_id: "kept-draft".into(),
        };
        super::super::insert_run_row(&cache.conn, &prior).unwrap();
        cache
            .conn
            .execute(
                "UPDATE comment_messages SET run_id='kept-run' WHERE id='kept-draft'",
                [],
            )
            .unwrap();
        cache
            .conn
            .execute(
                "INSERT INTO review_findings
                 (id,item_id,stable_key,thread_id,disposition,verification,created_at,updated_at)
                 VALUES ('kept-finding',?1,'k',?2,'open','unverified',
                         '2026-09-19T08:00:00Z','2026-09-19T08:00:00Z')",
                params![gh.id, thread_id],
            )
            .unwrap();
        // As schema 46 left a row an older build wrote, beside one it did not.
        cache
            .conn
            .execute(
                r#"UPDATE comment_threads SET
                     reply_handle='legacy_v0:{"github_id":"3"}',
                     resolve_handle='legacy_v0:{"node_id":"PRRT_3"}',
                     legacy_alias='PRRT_3'
                   WHERE id=?1"#,
                [&thread_id],
            )
            .unwrap();
        cache
            .conn
            .execute(
                r#"UPDATE comment_messages SET
                     handle='legacy_v0:{"node_id":"PRRC_3"}', legacy_alias='PRRC_3'
                   WHERE id=?1"#,
                [&root_id],
            )
            .unwrap();
        // A kept discussion never held one, but one there goes too. Text
        // that starts the same way is a comment's, and stays.
        let (_, mut kept) = cache.load_discussion(&gh.id).unwrap().unwrap();
        kept.comments[0].body = "legacy_v0: is how this comment starts".into();
        cache.rewrite_discussion(&gh.id, &kept).unwrap();
        let json: String = cache
            .conn
            .query_row(
                "SELECT json FROM discussions WHERE item_id=?1",
                [&gh.id],
                |r| r.get(0),
            )
            .unwrap();
        let json = json.replace(r#""IC_1""#, r#""legacy_v0:{\"node_id\":\"IC_1\"}""#);
        cache
            .conn
            .execute_batch(&format!(
                "UPDATE discussions SET json='{}' WHERE item_id='{}';
                 UPDATE meta SET value='46' WHERE key='schema_version';",
                json.replace('\'', "''"),
                gh.id
            ))
            .unwrap();
    }

    let (cache, outcome) = Cache::open_with_outcome(&file, None).unwrap();
    assert_eq!(
        outcome,
        CacheOpen::Migrated {
            from: 46,
            to: SCHEMA_VERSION
        }
    );
    assert!(dir.path().join("v46.db.v46.bak").is_file());
    let legacy: i64 = cache
        .conn
        .query_row(
            "SELECT (SELECT count(*) FROM comment_threads
                     WHERE reply_handle GLOB 'legacy_v0:*' OR resolve_handle GLOB 'legacy_v0:*')
                  + (SELECT count(*) FROM comment_messages WHERE handle GLOB 'legacy_v0:*')
                  + (SELECT count(*) FROM discussions WHERE json GLOB '*\"legacy_v0:{*')
                  + (SELECT count(*) FROM items WHERE subject_json GLOB '*legacy_v0:*')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(legacy, 0);
    assert_eq!(handles_of(&cache, &lab.id), native);
    // The issue loses the envelope and keeps the rest of what it was kept
    // with, its node as its handle.
    let subject: String = cache
        .conn
        .query_row(
            "SELECT subject_json FROM items WHERE id=?1",
            [&issue_id],
            |r| r.get(0),
        )
        .unwrap();
    let subject: serde_json::Value = serde_json::from_str(&subject).unwrap();
    assert_eq!(subject["handle"], "I_8", "{subject}");
    assert_eq!(subject.get("node_id"), None, "{subject}");
    assert_eq!(subject["remote_id"], "gh:body");
    assert_eq!(subject["title"], "t");
    let issue = cache
        .load_items()
        .unwrap()
        .into_iter()
        .find(|i| i.id == issue_id)
        .and_then(|i| i.issue().cloned())
        .expect("the issue reads");
    assert_eq!(issue.number, 8);
    assert_eq!(issue.remote_id, Some(RemoteId::new("gh:body")));
    assert_eq!(issue.handle, Some(RemoteHandle::new("I_8")));

    let thread = cache.load_comment_threads(&gh.id).unwrap().remove(0);
    assert_eq!(thread.id, thread_id);
    let remote = thread.remote.as_ref().unwrap();
    assert_eq!(remote.id.as_str(), "gh:rc:3");
    assert_eq!(remote.root_comment_id.as_str(), "gh:rc:3");
    assert_eq!(remote.reply_handle, None);
    assert_eq!(
        remote.remote_state,
        Some(ThreadRemoteState {
            resolve_handle: None,
            outdated: false,
            resolved: true,
            can_resolve: true,
        })
    );
    let root = &thread.messages[0];
    assert_eq!(root.id, root_id);
    assert_eq!(root.remote_id, Some(RemoteId::new("gh:rc:3")));
    assert_eq!(root.handle, None);
    let aliases: (Option<String>, Option<String>) = cache
        .conn
        .query_row(
            "SELECT t.legacy_alias, m.legacy_alias FROM comment_threads t
             JOIN comment_messages m ON m.id=?2 WHERE t.id=?1",
            [&thread_id, &root_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        aliases,
        (Some("PRRT_3".to_string()), Some("PRRC_3".to_string()))
    );
    let draft = thread
        .messages
        .iter()
        .find(|m| m.id == "kept-draft")
        .unwrap();
    assert!(draft.is_draft());
    assert_eq!(draft.run.as_ref().unwrap().id, "kept-run");
    let drafts = cache.load_drafts(&gh.id).unwrap();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].thread_remote_id, Some(RemoteId::new("gh:rc:3")));
    assert_eq!(drafts[0].thread_reply_handle, None);
    let findings = cache.list_findings(&gh.id, None).unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].thread_id, thread_id);
    let (_, kept) = cache.load_discussion(&gh.id).unwrap().unwrap();
    assert_eq!(kept.comments[0].handle, None);
    assert_eq!(kept.comments[0].remote_id, Some(RemoteId::new("gh:ic:1")));
    assert_eq!(
        kept.comments[0].body,
        "legacy_v0: is how this comment starts"
    );
    assert_eq!(kept.reviews[0].handle, Some(RemoteHandle::new("PRR_9")));

    // The next read gives the same rows their handles back, under the keys
    // they were kept by: the read keys a row it first sees by the whole
    // `RemoteId`, and finds these by theirs.
    cache
        .store_discussion(&gh.id, &discussion_with_thread())
        .unwrap();
    let mut threads = cache.load_comment_threads(&gh.id).unwrap();
    assert_eq!(threads.len(), 1, "{threads:?}");
    let thread = threads.remove(0);
    assert_eq!(thread.id, thread_id);
    let remote = thread.remote.as_ref().unwrap();
    assert_eq!(remote.reply_handle, Some(RemoteHandle::new("PRRT_3")));
    assert_eq!(
        remote
            .remote_state
            .as_ref()
            .and_then(|s| s.resolve_handle.clone()),
        Some(RemoteHandle::new("PRRT_3"))
    );
    assert_eq!(thread.messages[0].id, root_id);
    assert_eq!(thread.messages[0].handle, Some(RemoteHandle::new("PRRC_3")));
    let drafts = cache.load_drafts(&gh.id).unwrap();
    assert_eq!(
        (drafts[0].message_id.as_str(), drafts[0].thread_id.as_str()),
        ("kept-draft", thread_id.as_str())
    );
    assert_eq!(
        drafts[0].thread_reply_handle,
        Some(RemoteHandle::new("PRRT_3"))
    );
    let draft = thread
        .messages
        .iter()
        .find(|m| m.id == "kept-draft")
        .unwrap();
    assert_eq!(draft.run.as_ref().unwrap().id, "kept-run");
    let findings = cache.list_findings(&gh.id, None).unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].thread_id, thread_id);
}

/// A thread an older build kept under its root's number alone, with a
/// draft, a run and a finding under it, that a read after v47 no longer
/// lists stays for them, off the forge. When a later read lists it again,
/// it rejoins that row, though a read keys a row it first sees by the
/// whole `RemoteId`: nothing is left behind on a row of its own.
#[test]
fn a_thread_kept_under_its_number_rejoins_its_row_when_a_read_after_v47_lists_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("v46.db");
    let (item_id, thread_id);
    {
        let cache = Cache::open(&file, None).unwrap();
        let (gh, _) = same_numbers(&cache);
        item_id = gh.id.clone();
        cache
            .store_discussion(&item_id, &discussion_with_thread())
            .unwrap();
        key_by_number_as_v46(&cache, &item_id);
        thread_id = cache.load_comment_threads(&item_id).unwrap()[0].id.clone();
        assert_eq!(thread_id, "remote:9:item-pr-7:3");
        cache
            .insert_draft(&draft("kept-draft", &thread_id, "2026-09-19T08:00:00Z"))
            .unwrap();
        let mut prior = run("kept-run", &thread_id, RunStatus::Completed);
        prior.owner = RunOwner::Discussion {
            item_id: item_id.clone(),
            thread_id: thread_id.clone(),
            request_id: "kept-draft".into(),
        };
        super::super::insert_run_row(&cache.conn, &prior).unwrap();
        cache
            .conn
            .execute_batch(&format!(
                "UPDATE comment_messages SET run_id='kept-run' WHERE id='kept-draft';
                 INSERT INTO review_findings
                 (id,item_id,stable_key,thread_id,disposition,verification,created_at,updated_at)
                 VALUES ('kept-finding','{item_id}','k','{thread_id}','open','unverified',
                         '2026-09-19T08:00:00Z','2026-09-19T08:00:00Z');
                 UPDATE meta SET value='46' WHERE key='schema_version';"
            ))
            .unwrap();
    }
    let (cache, outcome) = Cache::open_with_outcome(&file, None).unwrap();
    assert_eq!(
        outcome,
        CacheOpen::Migrated {
            from: 46,
            to: SCHEMA_VERSION
        }
    );

    // GitHub no longer lists the thread. It stays for what Perch put under
    // it, with nothing on the forge to reply to.
    let mut gone = discussion_with_thread();
    gone.review_comments.clear();
    gone.review_threads.clear();
    cache.store_discussion(&item_id, &gone).unwrap();
    let threads = cache.load_comment_threads(&item_id).unwrap();
    assert_eq!(threads.len(), 1, "{threads:?}");
    assert_eq!(threads[0].id, thread_id);
    assert_eq!(threads[0].remote, None);
    let ids: Vec<_> = threads[0].messages.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["kept-draft"]);
    assert_eq!(
        cache.load_drafts(&item_id).unwrap()[0].thread_remote_id,
        None
    );
    // It stays so through a read that still does not list it.
    cache.store_discussion(&item_id, &gone).unwrap();
    assert_eq!(
        cache.load_comment_threads(&item_id).unwrap()[0].remote,
        None
    );

    // GitHub lists it again: the row under the number takes it back.
    cache
        .store_discussion(&item_id, &discussion_with_thread())
        .unwrap();
    let threads = cache.load_comment_threads(&item_id).unwrap();
    assert_eq!(threads.len(), 1, "{threads:?}");
    let thread = &threads[0];
    assert_eq!(thread.id, thread_id);
    let remote = thread.remote.as_ref().expect("on GitHub again");
    assert_eq!(remote.id, RemoteId::new("gh:rc:3"));
    assert_eq!(remote.reply_handle, Some(RemoteHandle::new("PRRT_3")));
    assert_eq!(
        remote
            .remote_state
            .as_ref()
            .and_then(|s| s.resolve_handle.clone()),
        Some(RemoteHandle::new("PRRT_3"))
    );
    let ids: Vec<_> = thread.messages.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["remote:9:item-pr-7:gh:rc:3", "kept-draft"]);
    assert_eq!(
        thread.messages[1].run.as_ref().map(|r| r.id.as_str()),
        Some("kept-run")
    );
    let drafts = cache.load_drafts(&item_id).unwrap();
    assert_eq!(drafts[0].thread_id, thread_id);
    assert_eq!(drafts[0].thread_remote_id, Some(RemoteId::new("gh:rc:3")));
    let findings = cache.list_findings(&item_id, None).unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].thread_id, thread_id);
}

/// A thread an older build kept under its root's number alone, with a
/// draft, a run and a finding under it, that a read by that build no
/// longer listed: it cleared the row's `RemoteId` and root, took out what
/// came from the forge and kept the row off the forge. When a read after
/// v47 lists the thread again, it rejoins that row by its key, though a
/// read keys a row it first sees by the whole `RemoteId`: the draft is a
/// reply under it again, and nothing is left on a row of its own.
#[test]
fn a_thread_an_older_build_left_off_the_forge_rejoins_its_row_when_a_read_after_v47_lists_it() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("v46.db");
    let (item_id, thread_id);
    {
        let cache = Cache::open(&file, None).unwrap();
        let (gh, _) = same_numbers(&cache);
        item_id = gh.id.clone();
        cache
            .store_discussion(&item_id, &discussion_with_thread())
            .unwrap();
        key_by_number_as_v46(&cache, &item_id);
        thread_id = cache.load_comment_threads(&item_id).unwrap()[0].id.clone();
        assert_eq!(thread_id, "remote:9:item-pr-7:3");
        cache
            .insert_draft(&draft("kept-draft", &thread_id, "2026-09-19T08:00:00Z"))
            .unwrap();
        let mut prior = run("kept-run", &thread_id, RunStatus::Completed);
        prior.owner = RunOwner::Discussion {
            item_id: item_id.clone(),
            thread_id: thread_id.clone(),
            request_id: "kept-draft".into(),
        };
        super::super::insert_run_row(&cache.conn, &prior).unwrap();
        // What that build's read did to a thread it no longer listed.
        cache
            .conn
            .execute_batch(&format!(
                "UPDATE comment_messages SET run_id='kept-run' WHERE id='kept-draft';
                 INSERT INTO review_findings
                 (id,item_id,stable_key,thread_id,disposition,verification,created_at,updated_at)
                 VALUES ('kept-finding','{item_id}','k','{thread_id}','open','unverified',
                         '2026-09-19T08:00:00Z','2026-09-19T08:00:00Z');
                 DELETE FROM comment_messages WHERE thread_id='{thread_id}'
                     AND remote_id IS NOT NULL;
                 UPDATE comment_threads SET remote_id=NULL, root_comment_id=NULL,
                     reply_handle=NULL, resolve_handle=NULL, has_remote_state=0,
                     legacy_alias=NULL, can_resolve=0, origin='local'
                 WHERE id='{thread_id}';
                 UPDATE meta SET value='46' WHERE key='schema_version';"
            ))
            .unwrap();
    }
    let (cache, outcome) = Cache::open_with_outcome(&file, None).unwrap();
    assert_eq!(
        outcome,
        CacheOpen::Migrated {
            from: 46,
            to: SCHEMA_VERSION
        }
    );
    let threads = cache.load_comment_threads(&item_id).unwrap();
    assert_eq!(threads.len(), 1, "{threads:?}");
    assert_eq!(threads[0].id, thread_id);
    assert_eq!(threads[0].remote, None);
    assert_eq!(
        cache.load_drafts(&item_id).unwrap()[0].thread_remote_id,
        None
    );

    // GitHub lists it again: the row under the number takes it back.
    cache
        .store_discussion(&item_id, &discussion_with_thread())
        .unwrap();
    let threads = cache.load_comment_threads(&item_id).unwrap();
    assert_eq!(threads.len(), 1, "{threads:?}");
    let thread = &threads[0];
    assert_eq!(thread.id, thread_id);
    let remote = thread.remote.as_ref().expect("on GitHub again");
    assert_eq!(remote.id, RemoteId::new("gh:rc:3"));
    assert_eq!(remote.root_comment_id, RemoteId::new("gh:rc:3"));
    assert_eq!(remote.reply_handle, Some(RemoteHandle::new("PRRT_3")));
    let ids: Vec<_> = thread.messages.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["remote:9:item-pr-7:gh:rc:3", "kept-draft"]);
    assert_eq!(
        thread.messages[1].run.as_ref().map(|r| r.id.as_str()),
        Some("kept-run")
    );
    let drafts = cache.load_drafts(&item_id).unwrap();
    assert_eq!(drafts[0].thread_id, thread_id);
    assert_eq!(drafts[0].thread_remote_id, Some(RemoteId::new("gh:rc:3")));
    let findings = cache.list_findings(&item_id, None).unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].thread_id, thread_id);

    // A later read that lists it finds it by its `RemoteId`, as ever.
    cache
        .store_discussion(&item_id, &discussion_with_thread())
        .unwrap();
    let threads = cache.load_comment_threads(&item_id).unwrap();
    assert_eq!(threads.len(), 1, "{threads:?}");
    assert_eq!(threads[0].id, thread_id);
}

/// Older builds kept an issue's node as `node_id`, beside its handle or in
/// place of it, and an older GitLab build kept its issue id there. v47 moves
/// the key into `handle` where there is none, drops it where there is one,
/// in items and in the repository history alike, and leaves a pull request
/// as it is. Each issue then reads with its handle and its description's id.
#[test]
fn v47_moves_an_issues_node_id_into_its_handle() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("v46.db");
    let issue = |number: u64, repo: &RepoKey| perch_core::items::Issue {
        number,
        remote_id: None,
        handle: None,
        title: "t".into(),
        body: String::new(),
        reactions: Reactions::default(),
        viewer_can_update: false,
        state: "open".into(),
        state_reason: None,
        author_login: String::new(),
        author_avatar_url: String::new(),
        labels: Vec::new(),
        assignees: Vec::new(),
        comments: 0,
        created_at: None,
        html_url: None,
        updated_at: Timestamp::now(),
        repo: repo.clone(),
    };
    let (gh, kept) = {
        let cache = Cache::open(&file, None).unwrap();
        let (gh, _) = same_numbers(&cache);
        // (item, node_id as an older build kept it, handle beside it)
        let kept = [
            ("item-issue-1", "I_1", None),
            ("item-issue-2", "I_2", Some("I_2")),
            ("item-issue-3", "gl:issue:3", None),
            ("item-issue-4", "", None),
        ];
        for (number, (id, node, handle)) in (1..).zip(kept) {
            let mut item = gh.clone();
            item.id = id.into();
            let mut subject = issue(number, &gh.repo);
            subject.handle = handle.map(RemoteHandle::new);
            item.subject = Some(ItemSubject::Issue(subject));
            cache.insert_item(&item).unwrap();
            cache
                .conn
                .execute(
                    "UPDATE items SET subject_json=json_set(subject_json, '$.node_id', ?2)
                     WHERE id=?1",
                    params![id, node],
                )
                .unwrap();
        }
        cache
            .store_history_subject(
                &ItemSubject::Issue(issue(5, &gh.repo)),
                &Discussion::default(),
            )
            .unwrap();
        cache
            .conn
            .execute_batch(
                "UPDATE history_subjects SET subject_json=json_set(subject_json, '$.node_id', 'I_5');
                 UPDATE meta SET value='46' WHERE key='schema_version';",
            )
            .unwrap();
        (gh, kept)
    };

    let (cache, outcome) = Cache::open_with_outcome(&file, None).unwrap();
    assert_eq!(
        outcome,
        CacheOpen::Migrated {
            from: 46,
            to: SCHEMA_VERSION
        }
    );
    let left: i64 = cache
        .conn
        .query_row(
            "SELECT (SELECT count(*) FROM items WHERE json_type(subject_json, '$.node_id') IS NOT NULL)
                  + (SELECT count(*) FROM history_subjects
                     WHERE json_type(subject_json, '$.node_id') IS NOT NULL)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
    let items = cache.load_items().unwrap();
    let read = |id: &str| {
        let issue = items
            .iter()
            .find(|i| i.id == id)
            .and_then(|i| i.issue().cloned())
            .expect("the issue reads");
        (
            issue.remote_id.map(|r| r.as_str().to_owned()),
            issue.handle.map(|h| h.as_str().to_owned()),
        )
    };
    let named = |id: &str, handle: &str| (Some(id.to_owned()), Some(handle.to_owned()));
    assert_eq!(read(kept[0].0), named("gh:body", "I_1"));
    assert_eq!(read(kept[1].0), named("gh:body", "I_2"));
    assert_eq!(read(kept[2].0), named("gl:issue:3", "gl:issue:3"));
    assert_eq!(read(kept[3].0), (None, None));
    assert!(
        items
            .iter()
            .any(|i| i.id == gh.id && i.pull_request().is_some()),
        "a pull request reads as it did"
    );
    let history = cache
        .load_history_entry(&SubjectKey::new(gh.repo.clone(), SubjectKind::Issue, 5).history_id())
        .unwrap()
        .expect("the history entry reads");
    let ItemSubject::Issue(archived) = history.subject else {
        panic!("an issue was archived");
    };
    assert_eq!(archived.handle, Some(RemoteHandle::new("I_5")));
}

/// A row kept without a handle, as v47 leaves one, takes the handle the next
/// read carries, and stays the row its drafts are under.
#[test]
fn a_read_gives_rows_kept_without_handles_their_fresh_ones() {
    let cache = Cache::open_in_memory().unwrap();
    let (gh, _) = same_numbers(&cache);
    cache
        .store_discussion(&gh.id, &discussion_with_thread())
        .unwrap();
    let before = cache.load_comment_threads(&gh.id).unwrap().remove(0);
    cache
        .insert_draft(&draft("reply", &before.id, "2026-09-19T08:00:00Z"))
        .unwrap();
    cache
        .conn
        .execute_batch(
            "UPDATE comment_threads SET reply_handle=NULL, resolve_handle=NULL;
             UPDATE comment_messages SET handle=NULL;",
        )
        .unwrap();
    let bare = cache.load_comment_threads(&gh.id).unwrap().remove(0);
    assert_eq!(bare.remote.as_ref().unwrap().reply_handle, None);
    assert!(!bare.resolvable(), "nothing to resolve it by yet");
    assert_eq!(
        cache.load_drafts(&gh.id).unwrap()[0].thread_reply_handle,
        None
    );

    let mut fresh = discussion_with_thread();
    fresh.review_threads[0].handle = Some(RemoteHandle::new("PRRT_3_fresh"));
    fresh.review_comments[0].handle = Some(RemoteHandle::new("PRRC_3_fresh"));
    cache.store_discussion(&gh.id, &fresh).unwrap();
    let after = cache.load_comment_threads(&gh.id).unwrap().remove(0);
    assert_eq!(after.id, before.id);
    let remote = after.remote.as_ref().unwrap();
    assert_eq!(remote.reply_handle, Some(RemoteHandle::new("PRRT_3_fresh")));
    assert_eq!(
        remote
            .remote_state
            .as_ref()
            .and_then(|s| s.resolve_handle.clone()),
        Some(RemoteHandle::new("PRRT_3_fresh"))
    );
    assert!(after.resolvable());
    assert_eq!(after.messages[0].id, before.messages[0].id);
    assert_eq!(
        after.messages[0].handle,
        Some(RemoteHandle::new("PRRC_3_fresh"))
    );
    let drafts = cache.load_drafts(&gh.id).unwrap();
    assert_eq!(drafts[0].message_id, "reply");
    assert_eq!(
        drafts[0].thread_reply_handle,
        Some(RemoteHandle::new("PRRT_3_fresh"))
    );
}

/// Whether a receipt may name a draft's thread otherwise than the cache does
/// goes by the thread's `legacy_alias` alone, never by how an id is spelled.
/// A thread with no alias is named for good; one with an alias, which only
/// an upgrade leaves, is checked against it and renamed once a receipt names
/// it by another id.
#[test]
fn a_receipt_is_checked_against_a_threads_alias_never_its_ids_spelling() {
    let cache = Cache::open_in_memory().unwrap();
    let (gh, _) = same_numbers(&cache);
    let sub = subject(&gh);
    let remote_thread = |id: &str, remote: &str| {
        let mut t = draft_thread(id, "2026-09-19T08:00:00Z");
        t.worktree_id = gh.id.clone();
        t.remote = Some(perch_core::RemoteThread {
            id: RemoteId::new(remote),
            root_comment_id: RemoteId::new(remote),
            reply_handle: Some(RemoteHandle::new(format!("{remote}-handle"))),
            remote_state: None,
        });
        cache.insert_comment_thread(&t).unwrap();
        t.messages[0].id.clone()
    };
    let reply = |thread: &str, handle: &str, comment: &str| CommentRef {
        subject: sub.clone(),
        kind: CommentKind::Line,
        id: RemoteId::new(comment),
        handle: RemoteHandle::new(comment),
        thread: Some(ThreadRef {
            subject: sub.clone(),
            id: RemoteId::new(thread),
            handle: RemoteHandle::new(handle),
        }),
    };
    let saved = |id: &str| -> (Option<String>, Option<String>, Option<String>) {
        cache
            .conn
            .query_row(
                "SELECT remote_id, reply_handle, legacy_alias FROM comment_threads WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    };

    // Spelled the way an upgrade's stand-ins once were, but with no alias:
    // named for good.
    let named = remote_thread("named", "gh:node:PRRC_1");
    assert!(matches!(
        cache.mark_remote_draft_posted(
            &gh.id,
            &named,
            &reply("gh:rc:5", "gh:node:PRRC_1-handle", "test:c:1"),
            None,
            None,
            false
        ),
        Err(CacheError::Corrupt(_))
    ));
    cache
        .mark_remote_draft_posted(
            &gh.id,
            &named,
            &reply("gh:node:PRRC_1", "fresh-handle", "test:c:2"),
            None,
            None,
            false,
        )
        .unwrap();
    assert_eq!(
        saved("named"),
        (
            Some("gh:node:PRRC_1".into()),
            Some("fresh-handle".into()),
            None
        )
    );

    // Any spelling with an alias: checked by the alias, renamed by the receipt.
    let aliased = remote_thread("aliased", "test:thread:7");
    cache
        .conn
        .execute(
            "UPDATE comment_threads SET legacy_alias='old-node', reply_handle=NULL WHERE id='aliased'",
            [],
        )
        .unwrap();
    assert!(matches!(
        cache.mark_remote_draft_posted(
            &gh.id,
            &aliased,
            &reply("test:thread:8", "other-node", "test:c:3"),
            None,
            None,
            false
        ),
        Err(CacheError::Corrupt(_))
    ));
    cache
        .mark_remote_draft_posted(
            &gh.id,
            &aliased,
            &reply("test:thread:8", "old-node", "test:c:4"),
            None,
            None,
            false,
        )
        .unwrap();
    assert_eq!(
        saved("aliased"),
        (Some("test:thread:8".into()), Some("old-node".into()), None)
    );
}

/// A receipt that names no handle for the thread a draft opened leaves the
/// thread without one rather than standing its id in.
#[test]
fn a_receipt_without_a_thread_handle_leaves_the_thread_without_one() {
    let cache = Cache::open_in_memory().unwrap();
    let (gh, _) = same_numbers(&cache);
    let sub = subject(&gh);
    let mut t = draft_thread("opens", "2026-09-19T08:00:00Z");
    t.worktree_id = gh.id.clone();
    let message = t.messages[0].id.clone();
    cache.insert_comment_thread(&t).unwrap();
    let posted = CommentRef {
        subject: sub,
        kind: CommentKind::Line,
        id: RemoteId::new("test:c:9"),
        handle: RemoteHandle::new("test-node-9"),
        thread: None,
    };
    cache
        .mark_remote_draft_posted(&gh.id, &message, &posted, None, None, true)
        .unwrap();
    let thread = cache.load_comment_threads(&gh.id).unwrap().remove(0);
    let remote = thread.remote.as_ref().unwrap();
    assert_eq!(remote.id.as_str(), "test:c:9");
    assert_eq!(remote.reply_handle, None);
    assert_eq!(
        thread.messages[0].handle,
        Some(RemoteHandle::new("test-node-9"))
    );
}

/// Threads an upgrade named by a stand-in for want of their own alias. One
/// an older build knew only by its root's node takes that root's stand-in id,
/// and the root keeps the alias: a receipt naming the thread by its real id
/// renames it, and it is named for good after. One named by its real id with
/// its node as its alias takes any receipt that names it by that id, whatever
/// thread handle the receipt carries.
#[test]
fn a_receipt_renames_a_thread_named_by_its_roots_stand_in_and_takes_its_own_id() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cache.db");
    let gh;
    {
        let cache = Cache::open(&file, None).unwrap();
        (gh, _) = same_numbers(&cache);
        downgrade_comments_to_v43(&cache);
        cache.conn.execute(
            "INSERT INTO comment_threads(id,worktree_id,origin,github_id,remote_id,node_id,created_at)
             VALUES ('t-root',?1,'github',NULL,NULL,NULL,'2026-09-18T09:00:00Z'),
                    ('t-named',?1,'github',NULL,NULL,'PRRT_5','2026-09-18T09:00:00Z')",
            [&gh.id],
        ).unwrap();
        cache.conn.execute_batch(
            "INSERT INTO comment_messages(id,thread_id,origin,github_id,remote_id,node_id,author_kind,body,created_at)
             VALUES ('m-root','t-root','github',NULL,NULL,'PRRC_43','github_user','root','2026-09-18T09:00:00Z'),
                    ('m-root-draft','t-root','github',NULL,NULL,NULL,'user','reply','2026-09-18T09:05:00Z'),
                    ('m-root-later','t-root','github',NULL,NULL,NULL,'user','later','2026-09-18T09:06:00Z'),
                    ('m-named','t-named','github','5',NULL,'PRRC_5','github_user','root','2026-09-18T09:00:00Z'),
                    ('m-named-draft','t-named','github',NULL,NULL,NULL,'user','reply','2026-09-18T09:05:00Z');"
        ).unwrap();
    }
    let cache = Cache::open(&file, None).unwrap();
    let saved = |id: &str| -> (Option<String>, Option<String>) {
        cache
            .conn
            .query_row(
                "SELECT remote_id, legacy_alias FROM comment_threads WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    };
    let (stand_in, alias) = saved("t-root");
    let stand_in = stand_in.expect("named by its root's stand-in");
    assert_eq!(alias, None, "the alias is the root's");
    let sub = subject(&gh);
    let reply = |thread: &str, handle: &str, comment: u64| CommentRef {
        subject: sub.clone(),
        kind: CommentKind::Line,
        id: RemoteId::new(format!("gh:rc:{comment}")),
        handle: RemoteHandle::new(format!("PRRC_{comment}")),
        thread: Some(ThreadRef {
            subject: sub.clone(),
            id: RemoteId::new(thread),
            handle: RemoteHandle::new(handle),
        }),
    };

    cache
        .mark_remote_draft_posted(
            &gh.id,
            "m-root-draft",
            &reply("gh:rc:430", "gh:rc:430", 431),
            None,
            None,
            false,
        )
        .unwrap();
    assert_eq!(saved("t-root"), (Some("gh:rc:430".into()), None));
    assert_ne!(stand_in, "gh:rc:430");
    // Named for good now.
    assert!(matches!(
        cache.mark_remote_draft_posted(
            &gh.id,
            "m-root-later",
            &reply("gh:rc:999", "gh:rc:999", 432),
            None,
            None,
            false
        ),
        Err(CacheError::Corrupt(_))
    ));

    assert_eq!(
        saved("t-named"),
        (Some("gh:rc:5".into()), Some("PRRT_5".into()))
    );
    cache
        .mark_remote_draft_posted(
            &gh.id,
            "m-named-draft",
            &reply("gh:rc:5", "gh:rc:5", 6),
            None,
            None,
            false,
        )
        .unwrap();
    let t = cache
        .load_comment_threads(&gh.id)
        .unwrap()
        .into_iter()
        .find(|t| t.id == "t-named")
        .unwrap();
    assert_eq!(t.remote.as_ref().unwrap().id.as_str(), "gh:rc:5");
    assert!(t
        .messages
        .iter()
        .any(|m| m.id == "m-named-draft" && m.remote_id == Some(RemoteId::new("gh:rc:6"))));
}
