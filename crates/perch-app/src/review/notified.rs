//! A comment link opens on exactly the comment or review it names.
//! An unread notification opens on what it is about: Conversation
//! scrolled to the card with the newest activity GitHub woke the reader
//! for, a comment, a review, a reply in a thread or an event such as a
//! merge, and the card flashes.
//!
//! The discussion is painted from the cache first and GitHub's answer
//! follows, so the page waits for a card about as new as the
//! notification before it moves. When none comes, as when what happened
//! is not on the page, it goes to the newest it has after a moment. A
//! reader who scrolls first is left where they are.

use std::cell::Cell;
use std::time::{Duration, Instant};

use floem::reactive::{Effect, SignalGet, SignalUpdate, SignalWith};
use perch_core::{ForgeKind, ItemKind, RemoteId, SubjectKey, Thread};
use perch_forge::web::{self, CommentTarget};

use crate::review::cards;
use crate::review::conversation;
use crate::review::doc::CardId;
use crate::review::model::{ItemTab, ReviewState};
use crate::review::timeline::{self, Card, NOTIFIED_SLACK};
use crate::state::AppState;

/// How long the page waits for GitHub's answer to bring a card as new as
/// the notification, once it has any card to go to.
const WAIT: Duration = Duration::from_secs(4);

/// How long an open waits at all. An item that never had a card to go to
/// does not jump at the reader much later, when a poll brings one.
const GIVE_UP: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
enum Target {
    Notification(Box<Thread>),
    Comment {
        forge: ForgeKind,
        subject: SubjectKey,
        target: CommentTarget,
    },
}

/// What the reader opened, and the page's wait for it.
#[derive(Debug, Clone)]
pub struct Notified {
    target: Target,
    opened: Instant,
    /// Which wait the timer is for, once one has begun.
    wait: Option<u64>,
}

thread_local! {
    static WAITS: Cell<u64> = const { Cell::new(0) };
}

/// A notification's row was clicked to open its pull request or issue.
/// Only an unread one is followed: a read one opens where the reader
/// left it.
pub fn follow(review: ReviewState, thread: &Thread) {
    if !thread.unread {
        return;
    }
    review.notified.set(Some(Notified {
        target: Target::Notification(Box::new(thread.clone())),
        opened: Instant::now(),
        wait: None,
    }));
}

/// Called after the reference has resolved and the old page has gone.
pub fn follow_comment(
    review: ReviewState,
    forge: ForgeKind,
    subject: SubjectKey,
    target: CommentTarget,
) {
    review.notified.set(Some(Notified {
        target: Target::Comment {
            forge,
            subject,
            target,
        },
        opened: Instant::now(),
        wait: None,
    }));
}

/// Jump straight to a comment already present on the currently open page.
pub fn jump_to_comment(review: ReviewState, forge: ForgeKind, target: CommentTarget) -> bool {
    let cards = Effect::untrack(|| conversation::cards(review));
    let Some((card, message)) = linked_card(review, &cards, forge, target) else {
        return false;
    };
    cancel(review);
    go_to_message(review, card, message);
    true
}

/// A pull request or an issue was opened from a row that shows its
/// notification's unread dot, in Worktrees or Browse: as from the
/// notification's own row.
pub fn follow_subject(app: AppState, repo: &perch_core::RepoKey, kind: ItemKind, number: u64) {
    let Some(review) = app.review.get_untracked() else {
        return;
    };
    if let Some(thread) = app.unread_thread(repo, kind, number) {
        follow(review, &thread);
    }
}

/// The reader scrolled the page or asked for another card.
pub fn cancel(review: ReviewState) {
    if review.notified.with_untracked(Option::is_some) {
        review.notified.set(None);
    }
    if review.pending_focus_card.with_untracked(Option::is_some) {
        review.pending_focus_card.set(None);
    }
    if review.pending_focus_message.with_untracked(Option::is_some) {
        review.pending_focus_message.set(None);
    }
}

/// Look again whenever what the page shows changes, while an open is
/// waiting. For the window's life.
pub fn wire(review: ReviewState) {
    Effect::new(move |_| {
        // Wait for the saved pane to be restored before choosing Conversation.
        if review.notified.with(Option::is_none) || !review.ready.get() {
            return;
        }
        let cards = conversation::cards(review);
        Effect::untrack(|| settle(review, &cards, false));
    });
}

/// Go to the card, if the open item is the notification's and the page
/// has caught up with it or has waited long enough.
pub(crate) fn settle(review: ReviewState, cards: &[Card], waited: bool) {
    let Some(notified) = review.notified.get_untracked() else {
        return;
    };
    if notified.opened.elapsed() > GIVE_UP {
        cancel(review);
        return;
    }
    let about = review.item.with_untracked(|item| {
        item.as_ref().map(|item| {
            item.subject
                .as_ref()
                .is_some_and(|s| match &notified.target {
                    Target::Notification(thread) => thread.is_about(s.repo(), s.kind(), s.number()),
                    Target::Comment { subject, .. } => {
                        s.repo() == &subject.repo
                            && s.kind() == subject.kind
                            && s.number() == subject.number
                    }
                })
        })
    });
    match about {
        // Still opening.
        None => return,
        Some(false) => {
            cancel(review);
            return;
        }
        Some(true) => {}
    }
    let thread = match notified.target {
        Target::Comment { forge, target, .. } => {
            // A cached page may be missing this comment. Never substitute
            // the newest activity for an explicit link.
            // Keep following until layout. A cached note can move from a
            // standalone card into a thread as the thread list arrives.
            if let Some((card, message)) = linked_card(review, cards, forge, target) {
                go_to_message(review, card, message);
            }
            return;
        }
        Target::Notification(thread) => thread,
    };
    let updated_at = thread.updated_at;
    let Some((card, at)) = timeline::notified_card(cards, updated_at) else {
        return;
    };
    let caught_up = at
        .checked_add(NOTIFIED_SLACK)
        .is_ok_and(|at| at >= updated_at);
    if !caught_up && !waited {
        if notified.wait.is_none() {
            start_wait(review);
        }
        return;
    }
    let card = cards::card_id(card);
    review.notified.set(None);
    go_to(review, card);
}

/// A note may be a standalone card or a message in a thread. The
/// projection keeps the message's permalink even when its local id differs;
/// cached messages that predate `html_url` still carry their `remote_id`.
fn linked_card(
    review: ReviewState,
    cards: &[Card],
    forge: ForgeKind,
    target: CommentTarget,
) -> Option<(CardId, Option<String>)> {
    let targets = match target {
        CommentTarget::Review(id) => {
            if let Some(card) = cards
                .iter()
                .find(|card| matches!(card, Card::Review { review } if review.id == id))
            {
                return Some((cards::card_id(card), None));
            }
            // A review with only inline comments has no summary card.
            let inline: Vec<CommentTarget> = review.discussion.with_untracked(|d| {
                d.as_ref()
                    .map(|d| {
                        d.review_comments
                            .iter()
                            .filter(|c| c.pull_request_review_id == Some(id))
                            .map(|c| CommentTarget::ReviewComment(c.id))
                            .collect()
                    })
                    .unwrap_or_default()
            });
            if inline.is_empty() {
                return None;
            }
            inline
        }
        other => vec![other],
    };
    let dialect = web::dialect(forge);
    for target in targets {
        let remote_id = remote_id_for_target(review, forge, target);
        let found = cards.iter().find_map(|card| {
            let message = match card {
                Card::Comment(c) if target == CommentTarget::Comment(c.id) => None,
                Card::Thread(thread) => {
                    let message = thread.messages.iter().find(|m| {
                        m.html_url
                            .as_deref()
                            .and_then(web::browser_url)
                            .and_then(|url| dialect.comment_target(&url))
                            == Some(target)
                            || (remote_id.is_some() && m.remote_id == remote_id)
                    })?;
                    Some(message.id.clone())
                }
                _ => return None,
            };
            Some((cards::card_id(card), message))
        });
        if found.is_some() {
            return found;
        }
    }
    None
}

fn remote_id_for_target(
    review: ReviewState,
    forge: ForgeKind,
    target: CommentTarget,
) -> Option<RemoteId> {
    match target {
        CommentTarget::Comment(id) => review
            .discussion
            .with_untracked(|d| {
                let d = d.as_ref()?;
                d.comments
                    .iter()
                    .find(|c| c.id == id)
                    .and_then(|c| c.remote_id.clone())
                    .or_else(|| {
                        forge
                            .shares_comment_ids()
                            .then(|| {
                                d.review_comments
                                    .iter()
                                    .find(|c| c.id == id)
                                    .and_then(|c| c.remote_id.clone())
                            })
                            .flatten()
                    })
            })
            .or_else(|| {
                review.issue_comments.with_untracked(|comments| {
                    comments
                        .iter()
                        .find(|c| c.id == id)
                        .and_then(|c| c.remote_id.clone())
                })
            }),
        CommentTarget::ReviewComment(id) => review.discussion.with_untracked(|d| {
            d.as_ref()?
                .review_comments
                .iter()
                .find(|c| c.id == id)
                .and_then(|c| c.remote_id.clone())
        }),
        CommentTarget::Review(_) => None,
    }
}

/// After `WAIT`, the newest card the page has by then, if this is still
/// the open waiting.
fn start_wait(review: ReviewState) {
    let wait = WAITS.with(|w| {
        w.set(w.get() + 1);
        w.get()
    });
    review.notified.update(|n| {
        if let Some(n) = n {
            n.wait = Some(wait);
        }
    });
    floem::action::exec_after(WAIT, move |_| {
        // The window may have closed in the meantime.
        let current = review
            .notified
            .try_with_untracked(|n| n.and_then(|n| n.as_ref()?.wait));
        if current == Some(wait) {
            let cards = Effect::untrack(|| conversation::cards(review));
            settle(review, &cards, true);
        }
    });
}

/// Conversation up, the card open if it is a folded thread, and asked to
/// come into view once it is laid out.
pub(crate) fn go_to(review: ReviewState, card: CardId) {
    cancel(review);
    go_to_message(review, card, None);
}

fn go_to_message(review: ReviewState, card: CardId, message: Option<String>) {
    if let CardId::Thread(id) = &card {
        review.reveal_thread(id);
        if review.is_folded(id) {
            review.toggle_fold(id);
        }
    }
    if review.tab.get_untracked() != ItemTab::Conversation {
        // Where the reader left the page is not where they are going.
        review.conversation_scroll.set(0.0);
        review.show_tab(ItemTab::Conversation);
    } else if review.conversation_page.with_untracked(Option::is_none) {
        // The page is about to mount from a restored pane; don't let its
        // saved scroll position override the card we're jumping to.
        review.conversation_scroll.set(0.0);
    }
    review.pending_focus_message.set(message.map(|message| {
        crate::review::model::PendingFocusMessage {
            card: card.clone(),
            message,
            handled: false,
        }
    }));
    review.pending_focus_card.set(Some(card));
    if let Some(page) = review.conversation_page.get_untracked() {
        page.request_layout();
    }
}

#[cfg(test)]
mod tests {
    use floem::reactive::{SignalGet, SignalUpdate};
    use perch_core::{ItemKind, Reason, Repository, Subject, SubjectKind, Thread};

    use crate::review::model::ReviewState;
    use crate::state::AppState;

    fn thread(number: u64, unread: bool) -> Thread {
        Thread {
            id: format!("n{number}"),
            forge: None,
            unread,
            local_unread: false,
            local_read: false,
            restored_at: None,
            pinned_at: None,
            reason: Reason::Comment,
            updated_at: "2026-09-18T09:00:20Z".parse().unwrap(),
            last_read_at: None,
            subject: Subject {
                title: "Fence the manifest".into(),
                kind: SubjectKind::PullRequest,
                url: Some(format!(
                    "https://api.github.com/repos/criccomini/perch/pulls/{number}"
                )),
                latest_comment_url: None,
            },
            repository: Repository {
                key: "criccomini/perch".parse().unwrap(),
                owner_avatar_url: String::new(),
            },
            subject_snapshot: None,
            run_snapshot: None,
            snoozed_until: None,
            check_verdict: None,
        }
    }

    /// An item's row with the unread dot opens as its notification's row
    /// does; one whose notification is read, or that has none, does not.
    #[test]
    fn a_subject_is_followed_only_while_its_notification_is_unread() {
        let app = AppState::new();
        let review = ReviewState::new();
        app.review.set(Some(review));
        app.notifications
            .set(vec![thread(57, true), thread(58, false)]);

        super::follow_subject(
            app,
            &"criccomini/perch".parse().unwrap(),
            ItemKind::PullRequest,
            58,
        );
        assert!(review.notified.get().is_none(), "read");
        super::follow_subject(
            app,
            &"criccomini/perch".parse().unwrap(),
            ItemKind::PullRequest,
            59,
        );
        assert!(review.notified.get().is_none(), "no notification");
        super::follow_subject(
            app,
            &"criccomini/perch".parse().unwrap(),
            ItemKind::Issue,
            57,
        );
        assert!(review.notified.get().is_none(), "another kind");
        super::follow_subject(
            app,
            &"Criccomini/Perch".parse().unwrap(),
            ItemKind::PullRequest,
            57,
        );
        assert!(matches!(
            review.notified.get().map(|n| n.target),
            Some(super::Target::Notification(thread)) if thread.id == "n57"
        ));
    }
}
