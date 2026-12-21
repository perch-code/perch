//! The Inbox list: GitHub's threads, and a row for each worktree without
//! a GitHub subject (pull request or issue) where an agent run or a review
//! ended, under the View, repository, State, Unread Only and search the
//! sidebar has picked. Pinned rows lead the active inbox, most recently
//! pinned first. The rest follow GitHub's order with local rows fitted in
//! by time, reversed for Oldest first.

use std::collections::HashMap;

use jiff::Timestamp;
use perch_core::{AccountIdentity, RepoKey};
use perch_core::{ActivityEvent, ActivityOutcome, Item, ItemActivity, Reason, RunMode, Thread};

use crate::items::{BrowseView, Direction, InboxFilters, SearchTerms};

/// A row of the inbox: a GitHub thread, or what last happened on one of
/// the reader's worktrees.
#[derive(Debug, Clone, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "a list of a few hundred rows, rebuilt as the inbox changes; a box per row buys nothing"
)]
pub enum InboxRow {
    Thread(Thread),
    Local { activity: ItemActivity, item: Item },
}

impl InboxRow {
    /// What the row is known by across lists.
    pub fn key(&self) -> String {
        match self {
            InboxRow::Thread(thread) => format!("thread:{}", thread.id),
            InboxRow::Local { item, .. } => format!("item:{}", item.id),
        }
    }

    pub fn thread(&self) -> Option<&Thread> {
        match self {
            InboxRow::Thread(thread) => Some(thread),
            InboxRow::Local { .. } => None,
        }
    }

    pub fn pinned_at(&self) -> Option<Timestamp> {
        match self {
            InboxRow::Thread(thread) => thread.pinned_at,
            InboxRow::Local { item, .. } => item.pinned_at,
        }
    }
}

/// Interleave remote notifications with local activity by timestamp. A subject
/// on a notification-enabled forge gets its activity from the remote inbox.
pub fn rows(
    threads: &[Thread],
    activity: &HashMap<String, ItemActivity>,
    items: &[Item],
    has_notifications: impl Fn(&RepoKey) -> bool,
) -> Vec<InboxRow> {
    let mut subject_pins = HashMap::new();
    let mut local = Vec::new();
    for item in items {
        if let Some(subject) = &item.subject {
            subject_pins.insert(
                (subject.repo(), subject.kind(), subject.number()),
                item.pinned_at,
            );
        }
        if item
            .subject
            .as_ref()
            .is_none_or(|s| !has_notifications(s.repo()))
        {
            if let Some(activity) = activity.get(&item.id).filter(|a| a.is_visible()) {
                local.push((activity, item));
            }
        }
    }
    // Newest first; ties by item id so the order is stable.
    local.sort_by(|a, b| b.0.at.cmp(&a.0.at).then_with(|| a.1.id.cmp(&b.1.id)));

    // Before each thread, whatever happened locally after the time its
    // row shows. Maintain the running minimum inline instead of allocating a
    // HashMap<String, Timestamp> cloning every thread ID.
    let mut out = Vec::with_capacity(threads.len() + local.len());
    let mut local = local.into_iter().peekable();
    let mut bound: Option<Timestamp> = None;
    for thread in threads {
        let at = match bound {
            Some(prev) => prev.min(thread.updated_at),
            None => thread.updated_at,
        };
        bound = Some(at);
        while let Some((activity, item)) = local.next_if(|(a, _)| a.at > at) {
            out.push(InboxRow::Local {
                activity: activity.clone(),
                item: item.clone(),
            });
        }
        let mut thread = thread.clone();
        if let Some(pin) = thread
            .subject_identity()
            .and_then(|(kind, number)| subject_pins.get(&(&thread.repository.key, kind, number)))
        {
            thread.pinned_at = *pin;
        }
        out.push(InboxRow::Thread(thread));
    }
    out.extend(local.map(|(activity, item)| InboxRow::Local {
        activity: activity.clone(),
        item: item.clone(),
    }));
    out
}

/// The rows under the menu's narrowing and the search, in order. The
/// view's list, which the rows come from, is the caller's. `viewer` is
/// the signed-in login, for Yours. A local row is the reader's own work,
/// so it is under Yours and All and the reader is who opened it, and
/// its search reads the item as a Worktrees row's does, and what the
/// chip says.
pub fn filter_rows(
    rows: &[InboxRow],
    filters: &InboxFilters,
    viewer: Option<&str>,
    repository: Option<&RepoKey>,
    query: &str,
) -> Vec<InboxRow> {
    filter_rows_for(
        rows,
        filters,
        |_| viewer.map(|s| AccountIdentity::Login(s.to_owned())),
        |repo| perch_forge::web::unconfigured_public_kind(repo.host()),
        repository,
        query,
    )
}

/// Resolve the reader on the account that owns each row, including author:@me.
pub fn filter_rows_for(
    rows: &[InboxRow],
    filters: &InboxFilters,
    mut viewer_for: impl FnMut(&RepoKey) -> Option<AccountIdentity>,
    forge_for: impl Fn(&RepoKey) -> Option<perch_core::ForgeKind>,
    repository: Option<&RepoKey>,
    query: &str,
) -> Vec<InboxRow> {
    let search = Search::parse(query);
    let mut out: Vec<InboxRow> = rows
        .iter()
        .filter(|row| {
            let repo = match row {
                InboxRow::Thread(t) => &t.repository.key,
                InboxRow::Local { item, .. } => item.subject_repo(),
            };
            let account = viewer_for(repo);
            let viewer = account.as_ref();
            match row {
                InboxRow::Thread(thread) => admits_thread(
                    thread,
                    filters,
                    viewer,
                    repository,
                    &search,
                    forge_for(repo),
                ),
                InboxRow::Local { activity, item } => {
                    let (login, mine) = match &item.subject {
                        Some(perch_core::ItemSubject::PullRequest(pr)) => (
                            pr.author_login.as_str(),
                            viewer.is_some_and(|v| {
                                v.matches_author(&pr.author_login, pr.author_account.as_deref())
                            }),
                        ),
                        Some(perch_core::ItemSubject::Issue(issue)) => (
                            issue.author_login.as_str(),
                            viewer.is_some_and(|v| v.matches_author(&issue.author_login, None)),
                        ),
                        None => (viewer.map_or("", AccountIdentity::login), viewer.is_some()),
                    };
                    (!filters.unread_only || activity.is_unread())
                        && matches!(filters.whose, BrowseView::Yours | BrowseView::All)
                        && repository.is_none_or(|key| key == repo)
                        && filters.kind.is_none_or(|kind| {
                            item.subject.as_ref().is_some_and(|s| s.kind() == kind)
                        })
                        && filters.state.admits(item.is_closed())
                        && search.admits_author(login, mine)
                        && (search.text.is_empty()
                            || search.text.matches_item(
                                item,
                                forge_for(item.subject_repo()),
                                Some(&chip(&activity.event)),
                            ))
                }
            }
        })
        .cloned()
        .collect();
    if filters.direction == Direction::Oldest {
        out.reverse();
    }
    if !filters.view.is_put_away() {
        // A stable sort keeps unpinned rows in the chosen activity order.
        out.sort_by_key(|row| std::cmp::Reverse(row.pinned_at()));
    }
    out
}

/// Inbox search treats `author:` and `from:` as the same author filter.
/// All other words are text terms.
struct Search {
    /// Logins from `author:rohan` and `author:@rohan`, and the reader's
    /// for `author:@me`. A row passes on any one of them.
    authors: Vec<String>,
    text: SearchTerms,
}

impl Search {
    fn parse(query: &str) -> Self {
        let mut authors = Vec::new();
        let mut text: Vec<&str> = Vec::new();
        let query = query.to_lowercase();
        for word in query.split_whitespace() {
            match word
                .strip_prefix("author:")
                .or_else(|| word.strip_prefix("from:"))
            {
                Some("@me") => authors.push("@me".to_owned()),
                Some(login) => authors.push(login.trim_start_matches('@').to_string()),
                None => text.push(word),
            }
        }
        Self {
            authors,
            text: SearchTerms::from_words(text),
        }
    }

    /// Whether `login` opened what an `author:` word asks for. The start
    /// of a login is enough, so the list narrows as it is typed.
    fn admits_author(&self, login: &str, is_viewer: bool) -> bool {
        if self.authors.is_empty() {
            return true;
        }
        let login = login.to_lowercase();
        self.authors.iter().any(|author| {
            if author == "@me" {
                is_viewer
            } else {
                login.starts_with(author)
            }
        })
    }

    fn matches_thread_text(
        &self,
        thread: &Thread,
        author: &str,
        forge: Option<perch_core::ForgeKind>,
    ) -> bool {
        if self.text.is_empty() {
            return true;
        }
        let number = thread
            .number_hint()
            .map(|number| {
                let kind = if thread.subject.kind == perch_core::SubjectKind::PullRequest {
                    perch_core::ItemKind::PullRequest
                } else {
                    perch_core::ItemKind::Issue
                };
                kind.reference(forge, number)
            })
            .unwrap_or_default();
        self.text.matches(&[
            &thread.subject.title,
            thread.repository.key.as_str(),
            thread.reason.label(),
            thread.subject.kind.wire(),
            author,
            &number,
        ])
    }
}

/// Whether the thread passes the menu's narrowing and the search. Who
/// opened it is known once a look has found them; the text reads their
/// login too.
fn admits_thread(
    thread: &Thread,
    filters: &InboxFilters,
    viewer: Option<&AccountIdentity>,
    repository: Option<&RepoKey>,
    search: &Search,
    forge: Option<perch_core::ForgeKind>,
) -> bool {
    let author = thread
        .subject_snapshot
        .as_ref()
        .map(|snapshot| snapshot.author_login.as_str())
        .unwrap_or("");
    (!filters.unread_only || thread.unread)
        && involves(filters.whose, thread, viewer)
        && repository.is_none_or(|key| *key == thread.repository.key)
        && filters.kind.is_none_or(|kind| {
            matches!(
                (kind, &thread.subject.kind),
                (
                    perch_core::ItemKind::PullRequest,
                    perch_core::SubjectKind::PullRequest
                ) | (perch_core::ItemKind::Issue, perch_core::SubjectKind::Issue)
            )
        })
        && filters.state.admits(closed(thread))
        && search.admits_author(author, viewer_authored(thread, viewer))
        && search.matches_thread_text(thread, author, forge)
}

/// What a local row's chip says happened: `Claude · Work · 3 files`,
/// `Codex · Ask`, `Claude · Work · failed`, `Review · 2 findings`.
pub fn chip(event: &ActivityEvent) -> String {
    let plural = |n: u32, one: &str, many: &str| {
        if n == 1 {
            format!("1 {one}")
        } else {
            format!("{n} {many}")
        }
    };
    match event {
        ActivityEvent::Run {
            backend,
            mode,
            outcome,
            files,
            ..
        } => {
            let agent = perch_agent::Backend::parse(backend)
                .map(perch_agent::Backend::label)
                .unwrap_or("Agent");
            let mode_label = match mode {
                RunMode::Ask => "Ask",
                RunMode::Work => "Work",
            };
            let tail = match (outcome, mode, files) {
                (ActivityOutcome::Failed, _, _) => Some("failed".to_string()),
                (ActivityOutcome::Interrupted, _, _) => Some("interrupted".to_string()),
                (ActivityOutcome::Completed, RunMode::Work, Some(0)) => {
                    Some("no changes".to_string())
                }
                (ActivityOutcome::Completed, RunMode::Work, Some(n)) => {
                    Some(plural(*n, "file", "files"))
                }
                _ => None,
            };
            match tail {
                Some(tail) => format!("{agent} \u{b7} {mode_label} \u{b7} {tail}"),
                None => format!("{agent} \u{b7} {mode_label}"),
            }
        }
        ActivityEvent::Review {
            outcome, findings, ..
        } => match outcome {
            ActivityOutcome::Completed => {
                format!("Review \u{b7} {}", plural(*findings, "finding", "findings"))
            }
            _ => "Review \u{b7} failed".to_string(),
        },
    }
}

/// Whether the thread is under View › Review requested, Yours, Assigned
/// or Mentioned. GitHub gives one reason, the latest, so a mention on the
/// reader's own pull request is no longer `author`: Yours also takes a
/// thread a look found the reader opened.
pub fn involves(whose: BrowseView, thread: &Thread, viewer: Option<&AccountIdentity>) -> bool {
    match whose {
        BrowseView::ReviewRequested => thread.reason == Reason::ReviewRequested,
        BrowseView::Yours => thread.reason == Reason::Author || viewer_authored(thread, viewer),
        BrowseView::Assigned => thread.reason == Reason::Assign,
        BrowseView::Mentioned => matches!(thread.reason, Reason::Mention | Reason::TeamMention),
        BrowseView::All => true,
    }
}

fn viewer_authored(thread: &Thread, viewer: Option<&AccountIdentity>) -> bool {
    thread
        .subject_snapshot
        .as_ref()
        .zip(viewer)
        .is_some_and(|(subject, reader)| {
            reader.matches_author(&subject.author_login, subject.author_account.as_deref())
        })
}

/// Whether a look has found the thread's pull request merged or closed,
/// or its issue closed. A thread not yet looked at, or with nothing to
/// look at, is open.
pub fn closed(thread: &Thread) -> bool {
    thread
        .subject_snapshot
        .as_ref()
        .is_some_and(|snapshot| snapshot.state.is_closed())
}

/// The time each thread's age shows: its `updated_at`, held no newer
/// than the row above. GitHub orders the list by when it last notified
/// the reader, which it doesn't send, while `updated_at` also moves for
/// things that notify no one, such as an edited comment. Taken over the
/// whole list, before filtering, so a hidden row still bounds the rows
/// under it.
pub fn listed_at(threads: &[Thread]) -> HashMap<String, Timestamp> {
    let mut bound = Timestamp::MAX;
    threads
        .iter()
        .map(|thread| {
            bound = bound.min(thread.updated_at);
            (thread.id.clone(), bound)
        })
        .collect()
}

/// Repository choices for the filter: every thread's, once, by name.
pub fn repository_options(threads: &[Thread]) -> Vec<RepoKey> {
    let rows: Vec<InboxRow> = threads.iter().cloned().map(InboxRow::Thread).collect();
    row_repository_options(&rows)
}

/// The same over the inbox's rows, local ones included.
pub fn row_repository_options(rows: &[InboxRow]) -> Vec<RepoKey> {
    let mut seen = std::collections::HashSet::new();
    let mut repos: Vec<RepoKey> = rows
        .iter()
        .map(|row| match row {
            InboxRow::Thread(thread) => thread.repository.key.clone(),
            InboxRow::Local { item, .. } => item.subject_repo().clone(),
        })
        .filter(|repo| seen.insert(repo.clone()))
        .collect();
    repos.sort_by_key(|repo| repo.display_name().to_lowercase());
    repos
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`filter_rows`] over threads alone.
    fn filter(
        threads: &[Thread],
        filters: &InboxFilters,
        viewer: Option<&str>,
        repository: Option<&RepoKey>,
        query: &str,
    ) -> Vec<Thread> {
        let rows: Vec<InboxRow> = threads.iter().cloned().map(InboxRow::Thread).collect();
        filter_rows(&rows, filters, viewer, repository, query)
            .into_iter()
            .filter_map(|row| row.thread().cloned())
            .collect()
    }
    use perch_core::{Reason, Repository, Subject, SubjectKind, SubjectState};

    fn thread(
        id: &str,
        repo: &str,
        title: &str,
        kind: SubjectKind,
        reason: Reason,
        unread: bool,
    ) -> Thread {
        Thread {
            id: id.into(),
            forge: None,
            unread,
            local_unread: false,
            local_read: false,
            restored_at: None,
            pinned_at: None,
            reason,
            updated_at: "2026-09-19T12:00:00Z".parse().unwrap(),
            last_read_at: (!unread).then(|| "2026-09-19T11:00:00Z".parse().unwrap()),
            subject: Subject {
                title: title.into(),
                kind,
                url: Some(format!("https://api.github.com/repos/{repo}/issues/{id}")),
                latest_comment_url: None,
            },
            repository: Repository {
                key: repo.parse().unwrap(),
                owner_avatar_url: String::new(),
            },
            subject_snapshot: None,
            run_snapshot: None,
            snoozed_until: None,
            check_verdict: None,
        }
    }

    #[test]
    fn filtering_keeps_github_order_and_does_not_drop_read_or_unknown_kinds() {
        let threads = vec![
            thread(
                "3",
                "org/one",
                "A read discussion",
                SubjectKind::Discussion,
                Reason::Subscribed,
                false,
            ),
            thread(
                "2",
                "org/one",
                "An unread PR",
                SubjectKind::PullRequest,
                Reason::Mention,
                true,
            ),
            thread(
                "1",
                "org/two",
                "A release",
                SubjectKind::Release,
                Reason::Other("release".into()),
                true,
            ),
        ];
        let visible = filter(&threads, &InboxFilters::default(), None, None, "");
        assert_eq!(
            visible
                .iter()
                .map(|thread| thread.id.as_str())
                .collect::<Vec<_>>(),
            ["3", "2", "1"]
        );
        assert!(!visible[0].unread);

        // Unread Only leaves the read one out, in the same order.
        let unread_only = InboxFilters {
            unread_only: true,
            ..Default::default()
        };
        let unread = filter(&threads, &unread_only, None, None, "");
        assert_eq!(
            unread
                .iter()
                .map(|thread| thread.id.as_str())
                .collect::<Vec<_>>(),
            ["2", "1"]
        );
    }

    #[test]
    fn canonical_repo_qualifiers_filter_without_mixing_lookalike_hosts() {
        let make = |id, repo| {
            thread(
                id,
                repo,
                "read this",
                SubjectKind::Issue,
                Reason::Mention,
                true,
            )
        };
        let threads = [make("a", "Owner/Repo"), make("b", "ghe.example/Owner/Repo")];
        let filters = InboxFilters::default();
        for (qualifier, id) in [
            ("github.com/owner/repo", "a"),
            ("OWNER/REPO", "a"),
            ("GHE.EXAMPLE/owner/repo", "b"),
        ] {
            let key: RepoKey = qualifier.parse().unwrap();
            let rows = filter(&threads, &filters, None, Some(&key), "");
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].id, id);
        }
        assert_eq!(
            filter(&threads, &filters, None, None, "github.com/owner/repo")[0].id,
            "a"
        );
        assert_eq!(
            repository_options(&threads),
            ["ghe.example/Owner/Repo", "Owner/Repo"].map(|s| s.parse::<RepoKey>().unwrap())
        );
    }

    #[test]
    fn repository_and_search_filter_notification_fields() {
        let threads = vec![
            thread(
                "8",
                "org/one",
                "Manifest race",
                SubjectKind::Issue,
                Reason::Mention,
                true,
            ),
            thread(
                "7",
                "org/one",
                "RFC: Standalone SST writing and ingestion",
                SubjectKind::PullRequest,
                Reason::ReviewRequested,
                true,
            ),
            thread(
                "6",
                "org/two",
                "Manifest docs",
                SubjectKind::Issue,
                Reason::Mention,
                true,
            ),
        ];
        let org_one: RepoKey = "ORG/ONE".parse().unwrap();
        let visible = filter(
            &threads,
            &InboxFilters::default(),
            None,
            Some(&org_one),
            "manifest",
        );
        assert_eq!(
            visible
                .iter()
                .map(|thread| thread.id.as_str())
                .collect::<Vec<_>>(),
            ["8"]
        );
        let ids = |query| {
            filter(&threads, &InboxFilters::default(), None, None, query)
                .into_iter()
                .map(|thread| thread.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids("rfc in"), ["7"]);
        assert_eq!(ids("rfc #7"), ["7"]);
        assert_eq!(ids("  INGEST\trfc  org/one  requested pullreq 7  "), ["7"]);
        assert!(ids("rfc manifest").is_empty());
        assert_eq!(
            repository_options(&threads),
            ["org/one", "org/two"].map(|s| s.parse::<RepoKey>().unwrap())
        );
    }

    /// State goes by what a look found; a thread not yet looked at, or a
    /// kind with nothing to look at, is open. Oldest first turns GitHub's
    /// order over.
    #[test]
    fn search_reads_who_opened_it_and_author_words_narrow_to_them() {
        let opened_by = |id: &str, title: &str, login: &str| {
            let mut thread = thread(
                id,
                "org/one",
                title,
                SubjectKind::PullRequest,
                Reason::Subscribed,
                true,
            );
            thread.subject_snapshot = Some(perch_core::SubjectSnapshot {
                closed_at: None,
                closed_by: None,
                author_account: None,
                author_login: login.into(),
                author_avatar_url: String::new(),
                state: SubjectState::PrOpen,
                churn: None,
                review_requested: false,
                participants: None,
                at: "2026-09-19T12:00:00Z".parse().unwrap(),
            });
            thread
        };
        let threads = vec![
            opened_by("5", "Compaction", "Rohan"),
            opened_by("4", "What rohan asked for", "ada"),
            opened_by("3", "Manifest race", "Reader"),
            // Not looked at yet: no one is known to have opened it.
            thread(
                "2",
                "org/one",
                "Manifest docs",
                SubjectKind::Issue,
                Reason::Mention,
                true,
            ),
        ];
        let ids = |query: &str| {
            filter(
                &threads,
                &InboxFilters::default(),
                Some("reader"),
                None,
                query,
            )
            .into_iter()
            .map(|thread| thread.id)
            .collect::<Vec<_>>()
        };
        assert_eq!(ids("rohan"), ["5", "4"], "a login or a title");
        assert_eq!(ids("rohan compaction"), ["5"], "a login and a title");
        assert_eq!(ids("author:rohan"), ["5"]);
        assert_eq!(ids("Author:@ROH"), ["5"], "any case, as it is typed");
        assert_eq!(ids("from:roh"), ["5"]);
        assert_eq!(ids("From:@ROH author:ada"), ["5", "4"]);
        assert_eq!(ids("author:rohan author:ada"), ["5", "4"], "either one");
        assert_eq!(ids("author:@me"), ["3"]);
        assert_eq!(ids("from:@me race"), ["3"]);
        assert_eq!(
            ids("race author:ada author:reader manifest"),
            ["3"],
            "author alternatives are ORed, while both text terms must match"
        );
        assert_eq!(ids("author:ada compaction"), Vec::<String>::new());
        assert_eq!(ids("author:"), ["5", "4", "3", "2"], "nothing typed yet");

        let account = perch_core::BitbucketAccount {
            account_id: Some("557058:me".into()),
            uuid: None,
        };
        let viewer = AccountIdentity::BitbucketCloud {
            login: "Reader".into(),
            account: account.clone(),
        };
        let mut mine = opened_by("1", "Mine", "renamed");
        mine.subject_snapshot.as_mut().unwrap().author_account = Some(Box::new(account));
        let impostor = opened_by("2", "Someone else's", "Reader");
        let rows = [InboxRow::Thread(mine), InboxRow::Thread(impostor)];
        let yours = InboxFilters {
            whose: BrowseView::Yours,
            ..Default::default()
        };
        for (filters, query) in [(&yours, ""), (&InboxFilters::default(), "author:@me")] {
            let hits = filter_rows_for(
                &rows,
                filters,
                |_| Some(viewer.clone()),
                |_| None,
                None,
                query,
            );
            assert_eq!(hits, rows[..1]);
        }
    }

    #[test]
    fn state_narrows_on_the_look_and_oldest_first_turns_the_order_over() {
        use crate::items::StateFilter;
        let snapshot = |state| perch_core::SubjectSnapshot {
            closed_at: None,
            closed_by: None,
            author_account: None,
            author_login: String::new(),
            author_avatar_url: String::new(),
            state,
            churn: None,
            review_requested: false,
            participants: None,
            at: "2026-09-19T12:00:00Z".parse().unwrap(),
        };
        let mut merged = thread(
            "4",
            "org/one",
            "Merged",
            SubjectKind::PullRequest,
            Reason::Author,
            false,
        );
        merged.subject_snapshot = Some(snapshot(SubjectState::PrMerged));
        let mut not_planned = thread(
            "3",
            "org/one",
            "Not planned",
            SubjectKind::Issue,
            Reason::Author,
            false,
        );
        not_planned.subject_snapshot = Some(snapshot(SubjectState::IssueNotPlanned));
        let mut open = thread(
            "2",
            "org/one",
            "Open",
            SubjectKind::PullRequest,
            Reason::Author,
            false,
        );
        open.subject_snapshot = Some(snapshot(SubjectState::PrDraft));
        let unlooked = thread(
            "1",
            "org/one",
            "Unlooked",
            SubjectKind::Release,
            Reason::Author,
            false,
        );
        let threads = vec![merged, not_planned, open, unlooked];
        let ids = |filters: &InboxFilters| {
            filter(&threads, filters, None, None, "")
                .into_iter()
                .map(|thread| thread.id)
                .collect::<Vec<_>>()
        };
        let closed = InboxFilters {
            state: StateFilter::Closed,
            ..Default::default()
        };
        assert_eq!(ids(&closed), ["4", "3"]);
        let open_only = InboxFilters {
            state: StateFilter::Open,
            ..Default::default()
        };
        assert_eq!(ids(&open_only), ["2", "1"]);
        let oldest = InboxFilters {
            direction: Direction::Oldest,
            ..Default::default()
        };
        assert_eq!(ids(&oldest), ["1", "2", "3", "4"]);
    }

    /// View › Review requested, Yours, Assigned and Mentioned go by
    /// GitHub's reason; Yours also by who a look found opened it.
    #[test]
    fn an_edit_does_not_make_a_row_newer_than_the_one_above() {
        let at = |id: &str, time: &str| Thread {
            updated_at: time.parse().unwrap(),
            ..thread(
                id,
                "org/one",
                id,
                SubjectKind::Discussion,
                Reason::Subscribed,
                false,
            )
        };
        let threads = vec![
            at("1", "2026-10-12T19:52:00Z"),
            at("2", "2026-10-12T19:16:00Z"),
            at("edited", "2026-10-12T23:52:00Z"),
            at("4", "2026-10-05T10:00:00Z"),
        ];
        let listed = listed_at(&threads);
        let shown = |id: &str| listed[id].to_string();
        assert_eq!(shown("1"), "2026-10-12T19:52:00Z");
        assert_eq!(shown("2"), "2026-10-12T19:16:00Z");
        assert_eq!(shown("edited"), "2026-10-12T19:16:00Z");
        assert_eq!(shown("4"), "2026-10-05T10:00:00Z");
    }

    #[test]
    fn whose_narrows_on_the_reason_and_yours_on_the_author_too() {
        let mut mentioned_on_mine = thread(
            "6",
            "org/one",
            "Mine",
            SubjectKind::PullRequest,
            Reason::Mention,
            true,
        );
        mentioned_on_mine.subject_snapshot = Some(perch_core::SubjectSnapshot {
            closed_at: None,
            closed_by: None,
            author_account: None,
            author_login: "Reader".into(),
            author_avatar_url: String::new(),
            state: SubjectState::PrOpen,
            churn: None,
            review_requested: false,
            participants: None,
            at: "2026-09-19T12:00:00Z".parse().unwrap(),
        });
        let threads = vec![
            mentioned_on_mine,
            thread(
                "5",
                "org/one",
                "Team",
                SubjectKind::Issue,
                Reason::TeamMention,
                true,
            ),
            thread(
                "4",
                "org/one",
                "Assigned",
                SubjectKind::Issue,
                Reason::Assign,
                true,
            ),
            thread(
                "3",
                "org/one",
                "Authored",
                SubjectKind::PullRequest,
                Reason::Author,
                true,
            ),
            thread(
                "2",
                "org/one",
                "Review",
                SubjectKind::PullRequest,
                Reason::ReviewRequested,
                true,
            ),
            thread(
                "1",
                "org/one",
                "Watching",
                SubjectKind::Issue,
                Reason::Subscribed,
                true,
            ),
        ];
        let ids = |whose, viewer| {
            let filters = InboxFilters {
                whose,
                ..Default::default()
            };
            filter(&threads, &filters, viewer, None, "")
                .into_iter()
                .map(|thread| thread.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(BrowseView::ReviewRequested, Some("reader")), ["2"]);
        assert_eq!(ids(BrowseView::Yours, Some("reader")), ["6", "3"]);
        assert_eq!(ids(BrowseView::Yours, None), ["3"], "no login yet");
        assert_eq!(ids(BrowseView::Assigned, Some("reader")), ["4"]);
        assert_eq!(ids(BrowseView::Mentioned, Some("reader")), ["6", "5"]);
        assert_eq!(ids(BrowseView::All, Some("reader")).len(), 6);
    }

    fn ran(item_id: &str, at: &str, outcome: ActivityOutcome) -> ItemActivity {
        ItemActivity {
            item_id: item_id.into(),
            at: at.parse().unwrap(),
            event: ActivityEvent::Run {
                run_id: "r".into(),
                backend: "codex".into(),
                mode: RunMode::Ask,
                outcome,
                files: None,
            },
            read_at: None,
            done_at: None,
            local_unread: false,
        }
    }

    fn branch(id: &str) -> Item {
        let mut item = Item::new(
            &"org/one".parse().unwrap(),
            "2026-09-19T12:00:00Z".parse().unwrap(),
        );
        item.id = id.into();
        item.checkout = Some(perch_core::ItemCheckout {
            branch: format!("fix-{id}"),
            base_ref: "main".into(),
            head_sha: "h".into(),
            path: "/x".into(),
            owned: true,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        item
    }

    fn keys(rows: &[InboxRow]) -> Vec<String> {
        rows.iter().map(InboxRow::key).collect()
    }

    #[test]
    fn inbox_pins_lead_in_both_directions_and_respect_the_filters() {
        let notification = |id, unread| {
            thread(
                id,
                "org/one",
                "Release",
                SubjectKind::Release,
                Reason::Subscribed,
                unread,
            )
        };
        let mut release = notification("2", false);
        release.pinned_at = Some("2026-09-20T00:00:00Z".parse().unwrap());
        let mut item = branch("work");
        item.pinned_at = Some("2026-09-21T00:00:00Z".parse().unwrap());
        let rows = [
            InboxRow::Thread(notification("3", true)),
            InboxRow::Thread(release),
            InboxRow::Thread(notification("1", true)),
            InboxRow::Local {
                activity: ran(&item.id, "2026-09-18T00:00:00Z", ActivityOutcome::Completed),
                item,
            },
        ];
        let visible = |filters| keys(&filter_rows(&rows, &filters, None, None, ""));
        let mut filters = InboxFilters::default();
        assert_eq!(
            visible(filters.clone()),
            ["item:work", "thread:2", "thread:3", "thread:1"]
        );
        filters.direction = Direction::Oldest;
        assert_eq!(
            visible(filters.clone()),
            ["item:work", "thread:2", "thread:1", "thread:3"]
        );
        filters.unread_only = true;
        assert_eq!(visible(filters), ["item:work", "thread:1", "thread:3"]);

        for view in [
            crate::items::InboxView::Done,
            crate::items::InboxView::Snoozed,
        ] {
            let threads_only = &rows[..3];
            let filters = InboxFilters {
                view,
                ..Default::default()
            };
            assert_eq!(
                keys(&filter_rows(threads_only, &filters, None, None, "")),
                ["thread:3", "thread:2", "thread:1"]
            );
        }
    }

    /// A local row goes above the first thread it is newer than, by the
    /// time that thread's row shows, and GitHub's order is left alone.
    /// Activity put away with Done has no row.
    #[test]
    fn local_rows_fit_in_by_time_among_github_s() {
        let mut newer = thread(
            "2",
            "org/one",
            "Newer",
            SubjectKind::Issue,
            Reason::Mention,
            true,
        );
        newer.updated_at = "2026-09-20T12:00:00Z".parse().unwrap();
        // Edited after the row above it: its row shows the one above's time.
        let mut edited = thread(
            "1",
            "org/one",
            "Edited",
            SubjectKind::Issue,
            Reason::Mention,
            true,
        );
        edited.updated_at = "2026-09-21T12:00:00Z".parse().unwrap();
        let mut older = thread(
            "0",
            "org/one",
            "Older",
            SubjectKind::Issue,
            Reason::Mention,
            true,
        );
        older.updated_at = "2026-09-18T12:00:00Z".parse().unwrap();
        let threads = vec![newer, edited, older];

        let items = vec![branch("a"), branch("b"), branch("done")];
        let mut done = ran("done", "2026-09-22T00:00:00Z", ActivityOutcome::Completed);
        done.done_at = Some(done.at);
        let activity: HashMap<String, ItemActivity> = [
            ran("a", "2026-09-20T06:00:00Z", ActivityOutcome::Completed),
            ran("b", "2026-09-17T00:00:00Z", ActivityOutcome::Failed),
            done,
        ]
        .into_iter()
        .map(|a| (a.item_id.clone(), a))
        .collect();
        let rows = rows(&threads, &activity, &items, |_| true);
        assert_eq!(
            keys(&rows),
            ["thread:2", "thread:1", "item:a", "thread:0", "item:b"]
        );

        // Mentioned is GitHub's; Unread Only reads the run; Oldest first
        // turns the whole list over.
        let mentioned = InboxFilters {
            whose: BrowseView::Mentioned,
            ..Default::default()
        };
        assert_eq!(
            keys(&filter_rows(&rows, &mentioned, None, None, "")),
            ["thread:2", "thread:1", "thread:0"]
        );
        let oldest = InboxFilters {
            direction: Direction::Oldest,
            ..Default::default()
        };
        assert_eq!(
            keys(&filter_rows(&rows, &oldest, None, None, ""))[0],
            "item:b"
        );
        let search = |query| {
            keys(&filter_rows(
                &rows,
                &InboxFilters::default(),
                None,
                None,
                query,
            ))
        };
        assert_eq!(search("fix-a"), ["item:a"], "the search reads the branch");
        assert_eq!(search("failed"), ["item:b"], "and the chip");
        assert_eq!(search("  FAIled  FIX-b\tCoDex "), ["item:b"]);
        assert!(search("failed fix-a").is_empty());
    }

    #[test]
    fn local_activity_on_subjects_depends_on_their_forges_notifications() {
        let mut issue_item = Item::new(
            &"org/one".parse().unwrap(),
            "2026-09-19T12:00:00Z".parse().unwrap(),
        );
        issue_item.id = "issue".into();
        let mut issue = crate::test_support::issue("");
        issue.repo = "org/one".parse().unwrap();
        issue_item.subject = Some(perch_core::ItemSubject::Issue(issue));

        let mut pr_item = branch("pr");
        pr_item.subject = Some(perch_core::ItemSubject::PullRequest(
            crate::test_support::pull_request(9),
        ));

        let branch_item = branch("branch");
        let items = vec![issue_item, pr_item, branch_item];
        let activity: HashMap<String, ItemActivity> = [
            ran("issue", "2026-09-21T00:00:00Z", ActivityOutcome::Completed),
            ran("pr", "2026-09-21T00:00:00Z", ActivityOutcome::Completed),
            ran("branch", "2026-09-20T00:00:00Z", ActivityOutcome::Completed),
        ]
        .into_iter()
        .map(|a| (a.item_id.clone(), a))
        .collect();
        let threads = vec![thread(
            "7",
            "org/one",
            "Issue",
            SubjectKind::Issue,
            Reason::Mention,
            false,
        )];
        let built = rows(&threads, &activity, &items, |_| true);
        assert_eq!(keys(&built), ["item:branch", "thread:7"]);
        let mut local = keys(&rows(&[], &activity, &items, |_| false));
        local.sort();
        assert_eq!(local, ["item:branch", "item:issue", "item:pr"]);
    }

    #[test]
    fn notifications_share_their_subjects_pin_across_views() {
        let mut item = branch("fork");
        item.subject = Some(perch_core::ItemSubject::PullRequest(
            crate::test_support::pull_request(7),
        ));
        item.pinned_at = Some(item.created_at);
        let notification = |id: &str, repo, kind| {
            let mut thread = thread("7", repo, "Update", kind, Reason::Subscribed, false);
            thread.id = id.into();
            thread
        };
        let mut release = notification("release", "slatedb/slatedb", SubjectKind::Release);
        release.pinned_at = Some(release.updated_at);
        let threads = [
            notification("upstream", "slatedb/slatedb", SubjectKind::PullRequest),
            notification("issue", "slatedb/slatedb", SubjectKind::Issue),
            notification("fork", "org/one", SubjectKind::PullRequest),
            release.clone(),
        ];
        let pins = |item: &Item| {
            rows(
                &threads,
                &HashMap::new(),
                std::slice::from_ref(item),
                |_| true,
            )
            .iter()
            .map(InboxRow::pinned_at)
            .collect::<Vec<_>>()
        };
        assert_eq!(pins(&item), [item.pinned_at, None, None, release.pinned_at]);
        item.pinned_at = None;
        assert_eq!(pins(&item), [None, None, None, release.pinned_at]);
    }

    #[test]
    fn the_chip_says_who_ran_what_and_how_it_ended() {
        let run = |mode, outcome, files| ActivityEvent::Run {
            run_id: "r".into(),
            backend: "claude-code".into(),
            mode,
            outcome,
            files,
        };
        use ActivityOutcome::*;
        assert_eq!(
            chip(&run(RunMode::Work, Completed, Some(3))),
            "Claude \u{b7} Work \u{b7} 3 files"
        );
        assert_eq!(
            chip(&run(RunMode::Work, Completed, Some(1))),
            "Claude \u{b7} Work \u{b7} 1 file"
        );
        assert_eq!(
            chip(&run(RunMode::Work, Completed, Some(0))),
            "Claude \u{b7} Work \u{b7} no changes"
        );
        assert_eq!(
            chip(&run(RunMode::Ask, Completed, None)),
            "Claude \u{b7} Ask"
        );
        assert_eq!(
            chip(&run(RunMode::Ask, Failed, None)),
            "Claude \u{b7} Ask \u{b7} failed"
        );
        assert_eq!(
            chip(&ActivityEvent::Review {
                group_id: "g".into(),
                outcome: Completed,
                findings: 2,
            }),
            "Review \u{b7} 2 findings"
        );
    }
}
