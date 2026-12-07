//! Find in Files searches the same head text that opening a file displays.

use std::sync::atomic::Ordering;

use perch_git::search::{search_with_changes, SearchOptions, MAX_FILE_BYTES};

use super::{send_file_event_if_current, CheckoutState, Ctx, Event};

pub(super) fn start(
    ctx: &Ctx,
    navigation_id: u64,
    token: u64,
    query: String,
    options: SearchOptions,
) {
    if !ctx.navigation_requests.is_current(navigation_id) {
        return;
    }
    let generation = ctx
        .search_generation
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_add(1);
    if query.is_empty() {
        return;
    }
    let open = ctx.slot.lock().ok().and_then(|slot| {
        slot.as_ref()
            .filter(|open| open.navigation_id == navigation_id)
            .cloned()
    });
    let Some(open) = open.filter(|open| open.checkout_state == CheckoutState::Ready) else {
        ctx.send_navigation_event(
            navigation_id,
            Event::SearchResults {
                navigation_id,
                token,
                results: Err("This checkout is unavailable for search.".into()),
            },
        );
        return;
    };
    let ctx = ctx.clone();
    tokio::spawn(async move {
        let git = ctx.preparer.git().clone();
        let navigation = ctx.navigation_requests.clone();
        let searches = ctx.search_generation.clone();
        let item = open.item_id;
        let scope_gen = open.scope_gen;
        let results = tokio::task::spawn_blocking(move || {
            let (_, head) = open
                .scope
                .sides(&open.checkout.merge_base, &open.checkout.head_sha);
            let worktree = &open.checkout.worktree;
            let runtime = tokio::runtime::Handle::current();
            let mut blobs = git.blob_reader(worktree);
            search_with_changes(
                worktree,
                &query,
                options,
                &open.files,
                &head,
                |spec| {
                    runtime
                        .block_on(blobs.read(spec, MAX_FILE_BYTES))
                        .map_err(|e| e.to_string())
                },
                || {
                    searches.load(Ordering::Relaxed) != generation
                        || !navigation.is_current(navigation_id)
                },
            )
        })
        .await
        .unwrap_or_else(|error| Err(format!("Search failed: {error}")));
        if ctx.search_generation.load(Ordering::Relaxed) == generation {
            send_file_event_if_current(
                &ctx.navigation_requests,
                &ctx.slot,
                &ctx.events,
                navigation_id,
                &item,
                scope_gen,
                Event::SearchResults {
                    navigation_id,
                    token,
                    results,
                },
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::Arc, time::Duration};

    use perch_git::ChangeStatus;

    use super::*;
    use crate::backend::tests::{ctx, nowhere, open_in_slot, store_pull};

    #[tokio::test]
    async fn search_reads_the_editor_scope_and_only_publishes_the_latest_query() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("work");
        fs::create_dir(&wt).unwrap();
        let (ctx, events) = ctx(dir.path(), &nowhere(), &[]);
        let git = ctx.preparer.git();
        let timeout = Duration::from_secs(5);
        git.run(Some(&wt), ["init", "-q"], timeout).await.unwrap();
        fs::write(wt.join("changed"), "index needle").unwrap();
        git.run(Some(&wt), ["add", "changed"], timeout)
            .await
            .unwrap();
        fs::write(wt.join(".gitignore"), "/changed\n/ignored\n").unwrap();
        fs::write(wt.join("ignored"), "different").unwrap();
        fs::write(wt.join("changed"), "different worktree text").unwrap();
        fs::write(wt.join("untracked"), "worktree needle").unwrap();
        fs::write(wt.join("deleted"), "a disk needle hidden by the scope").unwrap();
        let item = store_pull(&ctx, 12);
        open_in_slot(&ctx, &item);
        let navigation_id = ctx.navigation_requests.begin_item(&item.id);
        {
            let mut slot = ctx.slot.lock().unwrap();
            let open = slot.as_mut().unwrap();
            open.navigation_id = navigation_id;
            open.checkout.worktree = wt;
            open.scope = perch_git::Scope::Staged;
            open.files = Arc::new(
                [
                    ("changed", ChangeStatus::Modified),
                    ("deleted", ChangeStatus::Deleted),
                ]
                .into_iter()
                .map(|(path, status)| perch_git::ChangedFile {
                    path: path.into(),
                    status,
                    old_path: None,
                    binary: false,
                    additions: 0,
                    deletions: 0,
                    head_blob: None,
                })
                .collect(),
            );
        }
        // Both requests are queued before the current-thread runtime yields.
        start(
            &ctx,
            navigation_id,
            1,
            "different".into(),
            SearchOptions::default(),
        );
        start(
            &ctx,
            navigation_id,
            2,
            "needle".into(),
            SearchOptions::default(),
        );
        let (received, events) =
            tokio::task::spawn_blocking(move || (events.recv_timeout(timeout).unwrap(), events))
                .await
                .unwrap();
        let Event::SearchResults {
            token: 2,
            results: Ok(found),
            ..
        } = received
        else {
            panic!("expected the current search result, got {received:?}");
        };
        let paths: Vec<_> = found
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.hits[0].column))
            .collect();
        assert_eq!(paths, [("changed", 6), ("untracked", 9)]);

        // Git still tracks "changed" even though .gitignore now matches
        // it. An unstaged scope must find its working copy, while the
        // ignored, untracked sibling stays out of the results.
        ctx.slot.lock().unwrap().as_mut().unwrap().scope = perch_git::Scope::Unstaged;
        start(
            &ctx,
            navigation_id,
            3,
            "different".into(),
            SearchOptions::default(),
        );
        let received = tokio::task::spawn_blocking(move || events.recv_timeout(timeout))
            .await
            .unwrap()
            .unwrap();
        let Event::SearchResults {
            token: 3,
            results: Ok(found),
            ..
        } = received
        else {
            panic!("expected worktree search results, got {received:?}");
        };
        assert_eq!(found.files.len(), 1);
        assert_eq!(found.files[0].path, "changed");
        assert_eq!(found.files[0].hits[0].after, " worktree text");
    }
}
