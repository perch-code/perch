//! Conversation: the item's description, everything said about it on
//! GitHub, and every thread the reader has had with an agent about it, in
//! one quiet reading column. Under the summary comes what Perch is doing
//! about the item, its agents and the forms the menus unfold; then the
//! description, the composer, and the timeline, newest first, its older
//! cards built as the reader scrolls down to them.
//!
//! The order is `review::timeline`'s, oldest first, which the page turns
//! round as it draws it. The cards are in `review::cards`, and a thread's
//! card shares its views with the inline card on Code.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use floem::prelude::*;
use floem::reactive::{Effect, Memo, SignalGet, SignalTrack, SignalUpdate, SignalWith};
use floem::style::Position;
use floem::views::scroll::ScrollChanged;
use floem::views::{
    dyn_container, dyn_stack, Container, Decorators, Empty, Label, ScrollExt, Stack,
};
use floem::ViewId;

use crate::backend::Backend;
use crate::review::cards;
use crate::review::doc::CardId;
use crate::review::model::{Paging, ReviewState};
use crate::review::threads::{self, ThreadFace};
use crate::review::timeline::{timeline, Card};
use crate::review::OpenFile;
use crate::review::{conversation_find, find};
use crate::state::AppState;
use crate::theme;

/// How many cards the timeline builds at a time: the newest when the page
/// opens, enough to catch up on what happened lately, and as many more
/// each time the reader comes near the end of what is built. A long
/// history is not built all at once for a reader who only wants the top.
const BATCH: usize = 10;

/// How far down the timeline is built.
#[derive(Clone, Copy)]
struct Unfolded {
    /// How many of the oldest cards are not built yet. Counted from the
    /// oldest end, so a card landing at the top is built along with
    /// everything the reader had already scrolled through. `usize::MAX`
    /// until the reader scrolls, asks for an older card or opens Cmd-F,
    /// while what is built is counted from the newest end instead.
    left: RwSignal<usize>,
    /// How many of the newest cards are built while `left` is
    /// `usize::MAX`: the first batch, and more while they leave the window
    /// short. Counted from the newest end, so GitHub's cards, which can
    /// come in under the agents' threads after them, are not all built at
    /// once.
    newest: RwSignal<usize>,
}

impl Unfolded {
    /// How many of the newest entries are built, as `built` says, with the
    /// depth as it is now. Untracked.
    fn built_untracked(&self, entries: &[TimelineEntry], held: Option<&Held>) -> usize {
        let (left, newest) = (self.left.get_untracked(), self.newest.get_untracked());
        built(entries, left, newest, held)
    }
}

/// The timeline as the page shows it: newest first, and without the
/// description, which is pinned above it.
fn newest_first(cards: &[Rc<Card>]) -> impl Iterator<Item = &Rc<Card>> {
    cards
        .iter()
        .rev()
        .filter(|card| !matches!(card.as_ref(), Card::Description { .. }))
}

/// One rendered row of Conversation's timeline: a single card, or a
/// contiguous run of anchored threads sharing a file collapsed into one
/// file card in top-to-bottom line order.
#[derive(Debug, Clone, PartialEq)]
enum TimelineEntry {
    Card(Rc<Card>),
    FileThreads(Rc<FileThreads>),
}

/// Keep the original group's identity and total even when the filter
/// leaves just one thread. Only matching threads need snippets and cards.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct FileThreads {
    pub path: String,
    pub threads: Vec<perch_core::CommentThread>,
    pub total: usize,
    pub fold_key: String,
}

impl TimelineEntry {
    fn key(&self) -> String {
        match self {
            TimelineEntry::Card(card) => cards::key(card),
            TimelineEntry::FileThreads(group) => cards::file_threads_key(group),
        }
    }

    fn contains_card(&self, id: &CardId) -> bool {
        match self {
            TimelineEntry::Card(card) => cards::card_id(card) == *id,
            TimelineEntry::FileThreads(group) => match id {
                CardId::Thread(target) => group.threads.iter().any(|t| t.id == *target),
                _ => false,
            },
        }
    }

    fn is_event(&self) -> bool {
        matches!(self, TimelineEntry::Card(card) if matches!(card.as_ref(), Card::Event(_)))
    }
}

/// Top-to-bottom ordering for threads grouped into one file card: live
/// threads before outdated ones, ascending by anchor end line, base side
/// before head side (matching unified diffs and keeping same-side anchors
/// on the same end line adjacent for clustering), then start line, oldest
/// first for ties on the same line, and by thread id as final tie-breaker.
fn file_thread_order(
    a: &perch_core::CommentThread,
    b: &perch_core::CommentThread,
) -> std::cmp::Ordering {
    let key = |t: &perch_core::CommentThread| {
        let (end, start, side) = t
            .anchor
            .as_ref()
            .map(|anchor| {
                let side = match anchor.side {
                    perch_core::Side::Left => 0u8,
                    perch_core::Side::Right => 1u8,
                };
                (
                    anchor.start_line.max(anchor.line),
                    anchor.start_line.min(anchor.line),
                    side,
                )
            })
            .unwrap_or((u32::MAX, u32::MAX, 1));
        let at = t
            .messages
            .first()
            .map(|m| m.created_at)
            .unwrap_or(t.created_at);
        (t.outdated, end, side, start, at)
    };
    key(a).cmp(&key(b)).then_with(|| a.id.cmp(&b.id))
}

/// Groups contiguous runs of anchored threads in `newest_first(cards)` by
/// file path while preserving chronological order across non-thread entries
/// (events, comments, reviews, and unanchored item-level threads). Within a
/// contiguous run, files appear in the order of their newest thread; a file
/// with only one thread stays a single `Card::Thread`, while two or more
/// threads on the same file collapse into one `FileThreads` card sorted
/// top-to-bottom by line number.
fn group_entries_rc(
    cards: &[Rc<Card>],
    include: impl Fn(&perch_core::CommentThread) -> bool,
) -> Vec<TimelineEntry> {
    let mut entries = Vec::new();
    let mut run: Vec<&Rc<Card>> = Vec::new();

    let flush = |run: &mut Vec<&Rc<Card>>, out: &mut Vec<TimelineEntry>| {
        if run.is_empty() {
            return;
        }
        let mut by_path: Vec<(String, Vec<&Rc<Card>>)> = Vec::new();
        for card in run.drain(..) {
            let Card::Thread(thread) = card.as_ref() else {
                continue;
            };
            let Some(path) = thread.anchor.as_ref().map(|a| a.path.as_str()) else {
                continue;
            };
            if let Some((_, group)) = by_path.iter_mut().find(|(p, _)| p == path) {
                group.push(card);
            } else {
                by_path.push((path.to_string(), vec![card]));
            }
        }
        for (path, group) in by_path {
            let total = group.len();
            if total == 1 {
                let card = group[0];
                if let Card::Thread(thread) = card.as_ref() {
                    if include(thread) {
                        out.push(TimelineEntry::Card(Rc::clone(card)));
                    }
                }
                continue;
            }
            let mut threads: Vec<perch_core::CommentThread> = group
                .into_iter()
                .filter_map(|card| match card.as_ref() {
                    Card::Thread(thread) => Some(thread.clone()),
                    _ => None,
                })
                .collect();
            let fold_key = cards::file_group_fold_key(&path, &threads);
            threads.retain(&include);
            if !threads.is_empty() {
                threads.sort_by(file_thread_order);
                out.push(TimelineEntry::FileThreads(Rc::new(FileThreads {
                    path,
                    threads,
                    total,
                    fold_key,
                })));
            }
        }
    };

    for card in newest_first(cards) {
        match card.as_ref() {
            Card::Thread(thread) if thread.anchor.is_some() => run.push(card),
            _ => {
                flush(&mut run, &mut entries);
                entries.push(TimelineEntry::Card(Rc::clone(card)));
            }
        }
    }
    flush(&mut run, &mut entries);
    entries
}

#[cfg(test)]
fn group_entries(
    cards: &[Card],
    include: impl Fn(&perch_core::CommentThread) -> bool,
) -> Vec<TimelineEntry> {
    let wrapped: Vec<Rc<Card>> = cards.iter().cloned().map(Rc::new).collect();
    group_entries_rc(&wrapped, include)
}

/// Where the card `id` is in the timeline, the newest at 0.
fn position(entries: &[TimelineEntry], id: &CardId) -> Option<usize> {
    entries.iter().position(|entry| entry.contains_card(id))
}

/// The card holding a composer for a follow-up, a new thread on one
/// of its lines, or a comment or review being edited in place.
#[derive(Clone, PartialEq)]
enum Held {
    Thread(String),
    Edit(String),
}

impl Held {
    /// What the open composer is in, when it is in a card.
    fn of(state: ReviewState) -> Option<Held> {
        if state.composer_in_code() {
            return None;
        }
        state.composer.with(|c| {
            let c = c.as_ref()?;
            if let Some(line) = &c.snippet {
                return Some(Held::Thread(line.host_thread.clone()));
            }
            match (&c.thread_id, &c.editing) {
                (Some(thread), _) => Some(Held::Thread(thread.clone())),
                (None, Some(target)) => Some(Held::Edit(target.clone())),
                (None, None) => None,
            }
        })
    }

    fn is(&self, entry: &TimelineEntry) -> bool {
        match (self, entry) {
            (Held::Thread(id), TimelineEntry::Card(card)) => {
                matches!(card.as_ref(), Card::Thread(thread) if thread.id == *id)
            }
            (Held::Thread(id), TimelineEntry::FileThreads(group)) => {
                group.threads.iter().any(|t| t.id == *id)
            }
            (Held::Edit(target), TimelineEntry::Card(card)) => match card.as_ref() {
                Card::Comment(comment) => comment.matches_target(target),
                Card::Review { review } => review.matches_target(target),
                _ => false,
            },
            _ => false,
        }
    }
}

/// How many of the newest entries the timeline builds, with `left` of the
/// oldest not built yet, or `newest` of the newest built while `left` is
/// `usize::MAX`: never fewer than the first batch, and always down to
/// the card a composer is open in, however far newer cards have pushed
/// it. That card is not taken away under the reader as they type in it,
/// which would take the box and the keyboard with it.
fn built(entries: &[TimelineEntry], left: usize, newest: usize, held: Option<&Held>) -> usize {
    let count = entries.len();
    let built = if left == usize::MAX {
        newest.min(count)
    } else {
        count.saturating_sub(left)
    };
    let built = built.max(BATCH.min(count));
    match held.and_then(|held| entries.iter().position(|entry| held.is(entry))) {
        Some(at) => built.max(at + 1),
        None => built,
    }
}

/// The entries the timeline builds, `built` of the newest, each key once:
/// the stack under it keeps one view a key, and two event lines can share
/// one, as two of a reviewer's reviews dismissed in the same second do.
fn built_entries(entries: &[TimelineEntry], built: usize) -> impl Iterator<Item = &TimelineEntry> {
    let mut keys = HashSet::new();
    entries
        .iter()
        .take(built)
        .filter(move |entry| keys.insert(entry.key()))
}

/// Builds the timeline down to the entry at `at`, the newest at 0, and
/// keeps it built.
fn build_to(unfolded: Unfolded, entries: &[TimelineEntry], at: usize) {
    let left = entries.len().saturating_sub(at + 1);
    if unfolded.left.get_untracked() > left {
        unfolded.left.set(left);
    }
}

/// Whether the reader's view, `height` tall and scrolled to `offset`,
/// is within a window's height of the column's end, where the next
/// cards should be ready before they scroll into it.
fn near_end(column: ViewId, offset: f64, height: f64) -> bool {
    height > 0.0 && offset + 2.0 * height >= column.get_layout_rect().y1
}

/// The room above each timeline entry, by its key: cards sit the standard
/// gap apart, and an event line, which has no box, a little closer to
/// whatever is on either side of it. Apart from the entries' keys, and
/// read as each card is styled, so a newer card landing over the one
/// that was first moves it down without building it again, along with
/// whatever is open in it.
fn gaps(entries: &[TimelineEntry]) -> HashMap<String, f64> {
    let mut gaps = HashMap::new();
    // Whether the entry over this one was an event line; `None` for the
    // first.
    let mut after_event = None;
    for entry in entries {
        let event = entry.is_event();
        let gap = match after_event {
            None => 0.0,
            Some(was) if was || event => theme::EVENT_GAP,
            Some(_) => theme::CARD_GAP,
        };
        after_event = Some(event);
        gaps.insert(entry.key(), gap);
    }
    gaps
}

/// Where the reader is on the page, so what they are looking at stays
/// where it is in the window when something over it changes height. The
/// timeline is newest first, so a comment a poll brings, a thread an Ask
/// starts and an answer streaming into it all land over a reader who has
/// scrolled down to older cards; and a form over everything as it
/// unfolds. floem's scroll keeps its offset, not what is at it, so without
/// this each would push the page down under the reader.
#[derive(Default)]
struct Place {
    /// The scroll's offset, as it last said.
    offset: Cell<f64>,
    /// The column's rows in sight, top first, each with its top on the
    /// page as it was last laid out.
    seen: RefCell<Vec<(ViewId, f64)>>,
}

impl Place {
    /// The column's rows, each of the timeline's cards a row of its own,
    /// with their tops and bottoms on the page. Hidden ones have no
    /// height.
    fn rows(column: ViewId, timeline: ViewId) -> Vec<(ViewId, f64, f64)> {
        let top = column.get_layout_rect().y0;
        let mut rows = Vec::new();
        for row in column.children() {
            let rect = row.get_layout_rect();
            if row == timeline {
                for card in row.children() {
                    let card_rect = card.get_layout_rect();
                    let y = top + rect.y0;
                    rows.push((card, y + card_rect.y0, y + card_rect.y1));
                }
            } else {
                rows.push((row, top + rect.y0, top + rect.y1));
            }
        }
        rows
    }

    /// Takes note of the rows in sight with the page scrolled to `offset`.
    fn see(&self, rows: &[(ViewId, f64, f64)], offset: f64, height: f64) {
        self.offset.set(offset);
        *self.seen.borrow_mut() = rows
            .iter()
            .filter(|(_, y0, y1)| y1 > y0 && *y1 > offset && *y0 < offset + height)
            .map(|(id, y0, _)| (*id, *y0))
            .collect();
    }

    /// How far the topmost row the reader had in sight that is still on
    /// the page has moved since. Nothing at the page's top, where what
    /// lands over the reader is what they should see.
    fn moved(&self, rows: &[(ViewId, f64, f64)]) -> Option<f64> {
        if self.offset.get() <= 0.0 {
            return None;
        }
        let seen = self.seen.borrow();
        if rows.len() > 16 && seen.len() > 2 {
            let mut by_id = HashMap::with_capacity(rows.len());
            for &(row, y0, y1) in rows {
                if y1 > y0 {
                    by_id.entry(row).or_insert(y0);
                }
            }
            return seen
                .iter()
                .find_map(|(id, was)| by_id.get(id).map(|now| now - was))
                .filter(|moved| moved.abs() >= 0.5);
        }
        seen.iter()
            .find_map(|(id, was)| {
                rows.iter()
                    .find(|(row, y0, y1)| row == id && y1 > y0)
                    .map(|(_, now, _)| now - was)
            })
            .filter(|moved| moved.abs() >= 0.5)
    }
}

/// Builds the timeline down to a card whenever something asks for one
/// not built yet: a question's run from the Agents dropdown or a
/// notification's open, which name the card to bring into view; and
/// builds all of it for Cmd-F, which looks through every card on the
/// page. And keeps it built down to the card a composer is open in once
/// newer cards have pushed that card past the rest, so it is not taken
/// away when the composer closes either.
fn unfold_when_asked(
    state: ReviewState,
    entries: Memo<Vec<TimelineEntry>>,
    held: Memo<Option<Held>>,
    unfolded: Unfolded,
) {
    // Where the card `id` is when it is not built yet.
    let unbuilt = move |entries: &[TimelineEntry], id: &CardId| {
        position(entries, id).filter(|at| *at >= unfolded.built_untracked(entries, None))
    };
    // A card asked for once it is laid out, which one not built never
    // is. Watched as the entries change too, since one asked for before it
    // landed may land past what is built.
    Effect::new(move |_| {
        let Some(id) = state.pending_focus_card.get() else {
            return;
        };
        entries.with(|entries| {
            if let Some(at) = unbuilt(entries, &id) {
                build_to(unfolded, entries, at);
            }
        });
    });
    // A card asked for at once, which scrolls itself into view only if it
    // was there to hear it: one not built is asked again once it is. The
    // first run only subscribes, as the cards' own do, so a card focused
    // on Code does not move the page as it comes up.
    Effect::new(move |first: Option<()>| {
        let asked = state.focus_card.get();
        if first.is_none() {
            return;
        }
        let Some(id) = asked else {
            return;
        };
        let built = entries.with_untracked(|entries| {
            let at = unbuilt(entries, &id)?;
            build_to(unfolded, entries, at);
            Some(at)
        });
        if built.is_some() {
            state.pending_focus_card.set(Some(id));
        }
    });
    Effect::new(move |_| {
        if state.conversation_find_open.get() && unfolded.left.get_untracked() != 0 {
            unfolded.left.set(0);
        }
    });
    Effect::new(move |_| {
        let held = held.get();
        entries.with(|entries| {
            let at = held.as_ref().and_then(|held| {
                entries
                    .iter()
                    .position(|entry| held.is(entry))
                    .filter(|at| *at >= unfolded.built_untracked(entries, None))
            });
            if let Some(at) = at {
                build_to(unfolded, entries, at);
            }
        });
    });
}

/// What Perch is doing about the item, under the summary: the forms the
/// menus unfold. Its merge is the bar's Merge button's, its agents' runs
/// the bar's Agents dropdown's, and their reviews the Review popover's.
/// Each puts room above
/// itself; the group gives that room back at its top and keeps it at its
/// foot, so with none of them showing the description is where it would
/// be without them.
fn sections(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    Stack::vertical((
        crate::review::open_pull::surface(app, state, backend.clone()),
        crate::review::close_as_issue::surface(app, state, backend),
    ))
    .debug_name("conversation sections")
    .style(|s| {
        s.flex_col()
            .width_full()
            .margin_top(-theme::CONVERSATION_ENTRY_PADDING)
            .padding_bottom(theme::CONVERSATION_ENTRY_PADDING)
    })
}

/// A card paired with its `dyn_stack` key, compared by key alone so a
/// streaming run mutating a thread's steps in place does not wake the stack
/// on an empty diff.
#[derive(Clone)]
struct KeyedCard {
    key: String,
    card: Rc<Card>,
}

impl PartialEq for KeyedCard {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

/// A timeline entry paired with its `dyn_stack` key, compared by key alone.
#[derive(Clone)]
struct KeyedEntry {
    key: String,
    entry: TimelineEntry,
}

impl PartialEq for KeyedEntry {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

/// One scrolling column, centred, on the page grey, with the find bar
/// hung over its top right.
pub fn view(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    open_file: OpenFile,
) -> impl IntoView {
    let description_backend = backend.clone();
    let description_file = open_file.clone();
    let card_backend = backend.clone();
    let composer_backend = backend.clone();
    // Every card, oldest first, as the timeline sorts them; a memo, so a
    // write that changes no card leaves the page alone. Wrapped in `Rc` so
    // `entries`, `description`, and `rows` share cards without deep-cloning.
    let all: Memo<Vec<Rc<Card>>> =
        Memo::new(move |_| cards(state).into_iter().map(Rc::new).collect());
    // Filter after timeline deduplication. The full set stays available
    // to notification and permalink lookup, including hidden threads.
    let entries = Memo::new(move |_| {
        all.with(|cards| group_entries_rc(cards, |thread| state.matches_comment_filter(thread)))
    });
    let unfolded = Unfolded {
        left: state.conversation_unbuilt,
        newest: RwSignal::new(BATCH),
    };
    let held = Memo::new(move |_| Held::of(state));
    unfold_when_asked(state, entries, held, unfolded);
    let gaps = Memo::new(move |_| entries.with(|entries| gaps(entries)));
    let description = Memo::new(move |_| {
        all.with(|cards| {
            cards
                .iter()
                .filter(|card| matches!(card.as_ref(), Card::Description { .. }))
                .map(|card| KeyedCard {
                    key: cards::key(card),
                    card: Rc::clone(card),
                })
                .collect::<Vec<_>>()
        })
    });
    // How far down the timeline is built is worked out here, from the
    // entries, the composer and the depth as they are now, rather than in a
    // memo of its own or left to the effect that keeps a held card
    // built: run after this, either would have it drop a card at the
    // bottom for a moment and build it again.
    let rows = Memo::new(move |_| {
        let (left, newest) = (unfolded.left.get(), unfolded.newest.get());
        let held = held.get();
        entries.with(|entries| {
            let built = built(entries, left, newest, held.as_ref());
            built_entries(entries, built)
                .map(|entry| KeyedEntry {
                    key: entry.key(),
                    entry: entry.clone(),
                })
                .collect::<Vec<_>>()
        })
    });
    // Once the reader scrolls, the entries built so far are theirs as much
    // as any they scroll down to later: a card landing at the top no
    // longer takes the oldest of them away.
    let keep = move || {
        if unfolded.left.get_untracked() == usize::MAX {
            let held = held.get_untracked();
            entries.with_untracked(|entries| {
                let built = unfolded.built_untracked(entries, held.as_ref());
                unfolded.left.set(entries.len().saturating_sub(built));
            });
        }
    };
    // The next batch of older entries, when there are any left. Not while
    // the timeline has yet to build the last batch asked for, which the
    // layout asking now has not seen. Counted from the newest end until
    // the reader scrolls, so a page filling the window before GitHub's
    // cards have come does not build every one of them when they do.
    let more = move |timeline: ViewId| {
        let held = held.get_untracked();
        entries.with_untracked(|entries| {
            let count = entries.len();
            let built = unfolded.built_untracked(entries, held.as_ref());
            if built < count && timeline.children().len() >= built_entries(entries, built).count() {
                if unfolded.left.get_untracked() == usize::MAX {
                    unfolded.newest.set(built + BATCH);
                } else {
                    unfolded.left.set(count - (built + BATCH).min(count));
                }
            }
        });
    };
    let empty = Memo::new(move |_| {
        // Only a bare branch has nothing: a pull request or an issue has a
        // description whatever else it has.
        state.comment_threads.with(|t| t.is_empty())
            && state.commits.with(|c| c.is_empty())
            && state.pull_request.with(Option::is_none)
            && state.issue.with(Option::is_none)
            && state
                .item
                .with(|item| item.as_ref().map(|item| item.id.clone()))
                .is_none_or(|item_id| app.review_groups_for(&item_id).is_empty())
    });

    let timeline = dyn_stack(
        move || rows.get(),
        |entry| entry.key.clone(),
        move |entry| {
            let key = entry.key;
            let gap = move || gaps.with(|gaps| gaps.get(&key).copied().unwrap_or(0.0));
            entry_view(
                app,
                state,
                card_backend.clone(),
                open_file.clone(),
                entry.entry,
                gap,
            )
        },
    )
    .debug_name("timeline")
    .style(|s| s.flex_col().width_full());
    let timeline_id = timeline.id();

    let column = Stack::vertical((
        crate::review::summary::summary(app, state, backend.clone()),
        sections(app, state, backend.clone()),
        // The description first whatever else there is: it says what
        // the item is, and the timeline under it is what came of it.
        dyn_stack(
            move || description.get(),
            |entry| entry.key.clone(),
            move |entry| {
                card_view(
                    app,
                    state,
                    description_backend.clone(),
                    description_file.clone(),
                    (*entry.card).clone(),
                    || 0.0,
                )
            },
        )
        .style(|s| s.flex_col().width_full()),
        composer(app, state, composer_backend).style(|s| {
            s.width_full()
                .padding_top(theme::CARD_GAP)
                .padding_bottom(theme::CARD_GAP)
        }),
        super::comment_filter::conversation(state),
        timeline,
        Label::derived(|| "Nothing here yet. Ask about the worktree above.".to_string()).style(
            move |s| {
                // Hidden rather than absent, so it takes no share of the
                // column's gap while there is something here.
                s.font_size(theme::TEXT_BODY)
                    .color(theme::fg_subtle())
                    .width_full()
                    .text_align(floem::text::Alignment::Center)
                    .padding_vert(28.0)
                    .selectable(false)
                    .apply_if(!empty.get(), |s| s.hide())
            },
        ),
    ))
    .debug_name("conversation column")
    // A definite width, cut to the page's when the page is narrower,
    // rather than the page's width capped: under a cap, the pass that
    // sizes the page unconstrained lands on the cap's width as well,
    // and taffy takes its unwrapped height for the constrained pass
    // at that same width. The column's bottom, wrapped rows and long
    // comments included, could then not be scrolled into view.
    .style(|s| {
        s.flex_col()
            .width(theme::CONVERSATION_WIDTH)
            .max_width_full()
    });
    let column_id = column.id();
    let place = Rc::new(Place::default());
    let seen = place.clone();
    let shift = RwSignal::new(0.0_f64);
    let saved = state.conversation_scroll.get_untracked();
    let restoring = RwSignal::new(saved > 0.0);
    let manual_scroll = move || {
        if restoring.get_untracked() {
            restoring.set(false);
            // Scrolling up on a page still too short to move emits no
            // ScrollChanged. Keep its actual offset for the next visit.
            if let Some(page) = state.conversation_page.get_untracked() {
                state
                    .conversation_scroll
                    .set(page.get_child_translation().y);
            }
        }
        crate::review::notified::cancel(state);
    };

    let page = Container::new(column)
        .style(|s| {
            s.width_full()
                .items_start()
                .justify_center()
                .padding(theme::CONVERSATION_PADDING)
        })
        .scroll()
        // On a cache miss the description and threads can arrive in
        // separate layouts. Retry a clamped scroll as the cards arrive,
        // until we get there or the reader picks a different place.
        .scroll_to(move || {
            if !restoring.get() {
                return None;
            }
            if state.pending_focus_card.with(Option::is_some) {
                restoring.set(false);
                return None;
            }
            all.track();
            Some(floem::kurbo::Point::new(0.0, saved))
        })
        // Page Up and Page Down: a page, less a line kept in sight so the
        // reader keeps their place. Cmd-Up and Cmd-Down: the top, or the end,
        // by a delta past it, which the scroll clamps. A delta rather than a
        // point shows the bars that hide while idle, as the wheel does.
        .scroll_delta(move || {
            let Some(paging) = state.paging.get() else {
                return floem::kurbo::Vec2::ZERO;
            };
            state.paging.set(None);
            manual_scroll();
            let page = || {
                let height = state
                    .conversation_page
                    .get_untracked()
                    .map_or(0.0, |id| id.get_content_rect_local().height());
                (height - theme::code_line_height() as f64).max(0.0)
            };
            let y = match paging {
                Paging::Up => -page(),
                Paging::Down => page(),
                Paging::Top => -f64::MAX,
                Paging::End => f64::MAX,
            };
            floem::kurbo::Vec2::new(0.0, y)
        })
        // What keeps the reader's place: a delta rather than a point, sent at
        // once rather than after layout, so a view that brings itself into
        // view from the same layout, as a composer opening does, moves the
        // page after it, from where it has been put back to.
        .scroll_delta(move || floem::kurbo::Vec2::new(0.0, shift.get()))
        .on_event_cont(
            ScrollChanged::listener(),
            move |_, event: &ScrollChanged| {
                // A scrollbar drag away from the clamped end takes over too.
                if restoring.get_untracked()
                    && (event.offset.y >= saved || event.offset.y < seen.offset.get())
                {
                    restoring.set(false);
                }
                state.conversation_scroll.set(event.offset.y);
                if let Some(page) = state.conversation_page.get_untracked() {
                    let height = page.get_content_rect_local().height();
                    seen.see(&Place::rows(column_id, timeline_id), event.offset.y, height);
                    if event.offset.y > 0.0 {
                        keep();
                    }
                    // Scrolled near the end of what is built.
                    if near_end(column_id, event.offset.y, height) {
                        more(timeline_id);
                    }
                }
            },
        )
        .on_event_cont(el::PointerWheel, move |_, _| manual_scroll())
        .debug_name("conversation")
        // A bare key goes to the focused view and bubbles up from there, and
        // a click on the page would otherwise focus nothing: the column takes
        // the focus so `a` reaches the window's handler.
        .style(|s| {
            s.size_full()
                .min_height(0.0)
                .background(theme::canvas())
                .focusable()
        });

    // Cmd-F's bar looks through the page and scrolls it; its matches
    // follow the query from here, and the page's text as it is laid out.
    let page_id = page.id();
    state.conversation_page.set(Some(page_id));
    conversation_find::wire(state);
    // The page takes the keyboard when it comes up with nothing else
    // holding it, as when it replaces the code and the editor goes with
    // the focus: floem hands a bare key, Page Down or `a`, only to what
    // has the focus, and with nothing focused it goes nowhere. Not from a
    // composer, which takes the keyboard itself as it opens, nor from the
    // find bar; and not from the sidebar's list, or whatever else the
    // reader left it with. Asked from the first layout, as a request made
    // while the page is being built is dropped.
    let asked = Rc::new(std::cell::Cell::new(false));
    // And back to the page when a composer on it closes.
    floem::reactive::Effect::new(move |was_open: Option<bool>| {
        let open = state.composer.with(Option::is_some);
        if was_open == Some(true) && !open {
            page_id.request_focus();
        }
        open
    });
    let (ticks, ticks_invalidator) = conversation_find::ticks(state, page_id);
    Stack::new((page, ticks, find::bar(state, find::Pane::Conversation)))
        .on_event_cont(el::UpdatePhaseLayout, move |cx, _| {
            // First, so the page is back in place before what the find
            // bar or a view laid out here scrolls to.
            let rows = Place::rows(column_id, timeline_id);
            let offset = place.offset.get();
            let offset = match place.moved(&rows) {
                Some(moved) => {
                    shift.set(moved);
                    (offset + moved).max(0.0)
                }
                None => offset,
            };
            let height = page_id.get_content_rect_local().height();
            place.see(&rows, offset, height);
            // A page whose cards do not reach far enough past the window
            // builds the next batch, and the layout that brings looks
            // again, until they do or none are left; one batch a layout.
            if near_end(column_id, offset, height) {
                more(timeline_id);
            }
            if !asked.replace(true)
                && state
                    .composer
                    .with_untracked(|c| c.as_ref().is_none_or(|c| c.restored))
                && !state.find_focused.get_untracked()
                && crate::ui::focused_descendant(cx, page_id.root()).is_none()
            {
                page_id.request_focus();
            }
            conversation_find::laid_out(state);
            if state.conversation_find_open.get_untracked() {
                ticks_invalidator.invalidate();
            }
        })
        .on_cleanup(move || {
            if state.conversation_page.get_untracked() == Some(page_id) {
                state.conversation_page.set(None);
            }
        })
        .style(|s| s.size_full().min_height(0.0).position(Position::Relative))
}

/// The page's cards, oldest first as `review::timeline` sorts them, the
/// description at their head. The page shows them the other way round.
/// Tracked.
pub(crate) fn cards(state: ReviewState) -> Vec<Card> {
    let pull = state.pull_request.get();
    let discussion = state.discussion.get();
    let issue = state.issue.get();
    let comments = state.issue_comments.get();
    let issue_events = state.issue_events.get();
    // Only a bare branch's own commits: an item about a pull request
    // or an issue has GitHub's timeline, which may not have landed yet.
    let bare = state
        .item
        .with(|item| item.as_ref().is_some_and(|item| item.subject.is_none()));
    let commits = if bare {
        state.commits.get()
    } else {
        Default::default()
    };
    state.comment_threads.with(|threads| {
        timeline(
            pull.as_deref(),
            discussion.as_deref(),
            issue
                .as_deref()
                .map(|i| (i, comments.as_slice(), issue_events.as_slice())),
            &commits,
            threads
                .iter()
                .filter(|thread| state.in_conversation(thread)),
        )
    })
}

/// One timeline entry — either a standalone card or a grouped file card —
/// with the room above it.
fn entry_view(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    open_file: OpenFile,
    entry: TimelineEntry,
    gap: impl Fn() -> f64 + 'static,
) -> floem::AnyView {
    match entry {
        TimelineEntry::Card(card) => {
            card_view(app, state, backend, open_file, (*card).clone(), gap)
        }
        TimelineEntry::FileThreads(group) => {
            cards::file_threads_card(app, state, backend, open_file, (*group).clone())
                .debug_name("card:file")
                .style(move |s| s.width_full().margin_top(gap()))
                .into_any()
        }
    }
}

/// One card, with the room above it.
fn card_view(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    open_file: OpenFile,
    card: Card,
    gap: impl Fn() -> f64 + 'static,
) -> floem::AnyView {
    let pull = state.pull_request.get_untracked();
    let debug = card.kind();
    let card_id = cards::card_id(&card);
    let view: floem::AnyView = match card {
        // Work started from an issue appears under Linked work in its details.
        Card::Description {
            body,
            target,
            editable,
            ..
        } => cards::description_card(
            app,
            state,
            backend,
            body,
            target,
            editable,
            state.description_expanded,
        )
        .into_any(),
        Card::Comment(comment) => cards::comment_card(app, state, backend, comment).into_any(),
        Card::Review { review } => cards::review_card(app, state, backend, review).into_any(),
        Card::Event(event) => {
            let link = state.item.with_untracked(|i| {
                let item = i.as_deref()?;
                Some((
                    item.subject.as_ref()?.number(),
                    crate::ui::items::web_url(app, item)?,
                ))
            });
            cards::event_row(
                app,
                state,
                event,
                pull.map(|p| p.author_login.clone()),
                link,
            )
            .into_any()
        }
        Card::Thread(thread) => {
            cards::thread_card(app, state, backend, open_file, thread).into_any()
        }
    };
    let flashing = RwSignal::new(false);
    threads::wire_flash(state, card_id.clone(), flashing);
    let view = focusable(view, state, card_id);
    view.debug_name(format!("card:{debug}"))
        .style(move |s| {
            s.width_full()
                .margin_top(gap())
                .apply_if(flashing.get(), |s| s.border_color(theme::accent()))
        })
        .into_any()
}

/// Both standalone cards and threads inside file cards take a pending
/// focus once laid out. For a permalink into a thread, the message itself
/// handles the scroll so a long thread doesn't hide the reply.
pub(super) fn focusable(view: impl IntoView, state: ReviewState, card: CardId) -> impl IntoView {
    let view = view.into_intermediate();
    let id = view.view_id();
    let focus_id = card.clone();
    Effect::new(move |first: Option<()>| {
        let focused = state.focus_card.with(|f| f.as_ref() == Some(&focus_id));
        let scroll_message = state
            .pending_focus_message
            .with_untracked(|m| m.as_ref().is_some_and(|m| m.card == focus_id));
        if first.is_some() && focused && !scroll_message {
            id.scroll_to(None);
        }
    });
    view.on_event_cont(el::UpdatePhaseLayout, move |_, _| {
        if state
            .pending_focus_card
            .with_untracked(|p| p.as_ref() == Some(&card))
        {
            state.pending_focus_card.set(None);
            state.focus_card.set(Some(card.clone()));
            let fallback = state
                .pending_focus_message
                .try_update(|m| m.take_if(|m| m.card == card).is_some_and(|m| !m.handled))
                .unwrap_or(false);
            if fallback {
                id.scroll_to(None);
            }
            if state.notified.with_untracked(Option::is_some) {
                state.notified.set(None);
            }
        }
    })
}

/// The composer for asking about the item as a whole, in place under the
/// description and over the timeline, where what it starts will land; or
/// the box that opens it. A follow-up's composer is under its thread
/// instead, and one editing a comment is in its card. One drawn in the
/// code, a new thread on lines of the open file, is left to the code.
fn composer(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    // Keyed on whether one is open, what it is about and which opening it
    // is, not on the composer itself: picking a model writes the composer,
    // and a rebuild on that would throw the typed question away. The
    // opening count is there so Ask about this on a second comment, which
    // opens a composer about the same thing with another quote, gets a
    // fresh box rather than the first one's text.
    let open = floem::reactive::Memo::new(move |_| {
        if state.composer_in_code() {
            return None;
        }
        state.composer.with(|c| {
            c.as_ref()
                .filter(|c| c.thread_id.is_none() && c.editing.is_none() && c.snippet.is_none())
                .map(|c| (c.anchor.clone(), c.opening))
        })
    });
    dyn_container(
        move || open.get(),
        move |open| match open {
            Some(_) => match state.composer.get_untracked() {
                Some(c) => threads::composer_view(app, state, backend.clone(), c, ThreadFace::Card)
                    .into_any(),
                None => Empty::new().into_any(),
            },
            None => cards::ask_box(app, state).into_any(),
        },
    )
    .debug_name("composer")
    .style(|s| s.width_full())
}

/// The whole window with an item open on Conversation, and what is on it.
#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::Arc;

    use floem::headless::{HeadlessHarness, TestRoot};
    use floem::reactive::{SignalGet, SignalUpdate, SignalWith};
    use perch_core::{
        Anchor, Author, CommentMessage, CommentThread, Discussion, IssueComment, Item,
        ItemCheckout, ItemSubject, PullEvent, PullEventKind, PullRequest, Review, ReviewComment,
        RunRecord, RunStatus, RunStep, Side, ThreadOrigin,
    };

    use crate::review::model::{Paging, ReviewState};
    use crate::review::threads::ThreadFace;
    use crate::state::AppState;

    fn at(s: &str) -> jiff::Timestamp {
        s.parse().unwrap()
    }

    fn pull() -> PullRequest {
        PullRequest {
            number: 57,
            title: "Fence the manifest".into(),
            author_account: None,
            author_login: "rohan".into(),
            author_avatar_url: String::new(),
            head_sha: "h".into(),
            head_ref: "fence".into(),
            base_sha: "b".into(),
            base_ref: "main".into(),
            draft: false,
            merged: true,
            state: "closed".into(),
            additions: 12,
            deletions: 3,
            changed_files: 1,
            repo: "criccomini/perch".parse().unwrap(),
            html_url: "https://github.com/criccomini/perch/pull/57".into(),
            diff_refs: None,
            head_repo: None,
            updated_at: None,
            review_requested: false,
            checks: None,
            review_decision: None,
            merged_at: Some(at("2026-09-17T15:00:00Z")),
            merged_by: Some("rohan".into()),
            closed_at: Some(at("2026-09-17T15:00:00Z")),
            requested_reviewers: vec![],
            milestone: None,
            labels: vec![],
            assignees: vec![],
        }
    }

    fn issue() -> perch_core::Issue {
        perch_core::Issue {
            viewer_can_update: false,
            remote_id: None,
            handle: None,
            reactions: Default::default(),
            number: 43,
            title: "Fence the manifest".into(),
            body: String::new(),
            state: "open".into(),
            state_reason: None,
            author_login: "rohan".into(),
            author_avatar_url: String::new(),
            labels: vec![],
            assignees: vec![],
            comments: 1,
            created_at: None,
            updated_at: at("2026-09-16T11:40:00Z"),
            repo: "criccomini/perch".parse().unwrap(),
            html_url: None,
        }
    }

    /// One comment, one approving review with a line comment and a reply,
    /// and the merge.
    fn discussion() -> Discussion {
        let line = |id: u64, reply_to: Option<u64>, when: &str, body: &str| ReviewComment {
            remote_id: None,
            handle: None,
            reply_handle: None,
            reactions: Default::default(),
            id,
            pull_request_review_id: Some(9),
            in_reply_to_id: reply_to,
            user: "chris".into(),
            body: body.into(),
            path: "src/manifest.rs".into(),
            line: Some(41),
            original_line: None,
            start_line: None,
            original_start_line: None,
            start_side: None,
            commit_id: String::new(),
            original_commit_id: String::new(),
            user_avatar_url: String::new(),
            diff_hunk: "@@ -39,3 +39,3 @@\n a\n-b\n+c".into(),
            side: Side::Right,
            created_at: at(when),
            updated_at: None,
            html_url: format!("https://github.com/criccomini/perch/pull/57#discussion_r{id}"),
            viewer_can_delete: false,
            viewer_can_update: false,
        };
        Discussion {
            viewer_can_update: false,
            remote_id: None,
            handle: None,
            reactions: Default::default(),
            opened_at: Some(at("2026-09-14T14:02:00Z")),
            body: "The description.".into(),
            comments: vec![IssueComment {
                remote_id: None,
                handle: None,
                reactions: Default::default(),
                id: 1,
                user: "chris".into(),
                user_avatar_url: String::new(),
                body: "Thanks".into(),
                created_at: at("2026-09-15T10:00:00Z"),
                updated_at: None,
                html_url: "https://github.com/criccomini/perch/pull/57#issuecomment-1".into(),
                viewer_can_delete: false,
                viewer_can_update: false,
            }],
            reviews: vec![Review {
                viewer_can_update: false,
                remote_id: None,
                handle: None,
                reactions: Default::default(),
                id: 9,
                user: "chris".into(),
                user_avatar_url: String::new(),
                body: "Looks right.".into(),
                state: "APPROVED".into(),
                submitted_at: Some(at("2026-09-16T11:40:00Z")),
                html_url: String::new(),
            }],
            review_comments: vec![
                line(31, None, "2026-09-16T11:38:00Z", "epoch"),
                line(32, Some(31), "2026-09-16T12:00:00Z", "the reply"),
            ],
            events: vec![
                PullEvent::new(PullEventKind::Opened, at("2026-09-14T14:02:00Z"), "rohan"),
                PullEvent::new(PullEventKind::Merged, at("2026-09-17T15:00:00Z"), "rohan"),
            ],
            review_threads: Vec::new(),
        }
    }

    fn run() -> RunRecord {
        RunRecord {
            id: "r1".into(),
            owner: perch_core::RunOwner::Discussion {
                item_id: "wt".into(),
                thread_id: "t1".into(),
                request_id: "q1".into(),
            },
            backend: "claude-code".into(),
            model: "sonnet".into(),
            effort: "high".into(),
            session_id: Some("sess".into()),
            status: RunStatus::Completed,
            cost_usd: Some(0.03),
            duration_ms: Some(14_000),
            steps: vec![
                RunStep {
                    summary: "Read src/manifest.rs".into(),
                    ok: true,
                    note: false,
                    pending: false,
                    user: false,
                },
                RunStep {
                    summary: "Ran git log".into(),
                    ok: true,
                    note: false,
                    pending: false,
                    user: false,
                },
            ],
            error: None,
            started_at: Some(at("2026-09-16T13:00:00Z")),
            ended_at: Some(at("2026-09-16T13:00:14Z")),
            ..RunRecord::default()
        }
    }

    /// A thread asked between the review and the merge.
    fn thread() -> CommentThread {
        let message = |id: &str, author: Author, body: &str, when: &str| CommentMessage {
            id: id.into(),
            thread_id: "t1".into(),
            origin: ThreadOrigin::Local,
            author,
            body: body.into(),
            created_at: at(when),
            run: Some(Box::new(run())),
            remote_id: None,
            handle: None,
            html_url: None,
            diff_hunk: None,
            reactions: Default::default(),
        };
        CommentThread {
            id: "t1".into(),
            worktree_id: "wt".into(),
            origin: ThreadOrigin::Local,
            remote: None,
            anchor: Some(Anchor {
                path: "src/manifest.rs".into(),
                start_line: 41,
                line: 58,
                side: Side::Right,
                commit_sha: "h".into(),
            }),
            outdated: false,
            resolved: false,
            can_resolve: false,
            created_at: at("2026-09-16T13:00:00Z"),
            messages: vec![
                message("m1", Author::User, "why the fence?", "2026-09-16T13:00:00Z"),
                message(
                    "m2",
                    Author::Agent {
                        backend: "claude-code".into(),
                        model: "sonnet".into(),
                    },
                    "because",
                    "2026-09-16T13:00:14Z",
                ),
            ],
        }
    }

    /// Conversation, with its timeline and a thread, all of it dark once the system is.
    #[test]
    fn goes_dark_with_the_system() {
        let mut harness = app_harness().0;
        let left = crate::theme::dark_check::light_left(&mut harness);
        assert!(
            left.is_empty(),
            "light colours left in dark:\n{}",
            left.join("\n")
        );
    }

    fn app_harness() -> (HeadlessHarness, AppState, ReviewState) {
        app_harness_on(crate::backend::Backend::detached(), discussion())
    }

    /// The window with the pull request open on Conversation, with this
    /// discussion, and the backend the window's asks go to.
    fn app_harness_on(
        backend: crate::backend::Backend,
        discussion: Discussion,
    ) -> (HeadlessHarness, AppState, ReviewState) {
        app_harness_prepared(backend, discussion, |_| {})
    }

    /// The same, with the review state set up further by `prepare` before
    /// the window is built.
    fn app_harness_prepared(
        backend: crate::backend::Backend,
        discussion: Discussion,
        prepare: impl FnOnce(ReviewState),
    ) -> (HeadlessHarness, AppState, ReviewState) {
        app_harness_sized(backend, discussion, prepare, 900.0)
    }

    /// The window with this discussion, `height` tall from its first
    /// layout, so a short one has built only what fits it.
    fn short_harness(
        discussion: Discussion,
        height: f64,
    ) -> (HeadlessHarness, AppState, ReviewState) {
        app_harness_sized(
            crate::backend::Backend::detached(),
            discussion,
            |_| {},
            height,
        )
    }

    fn app_harness_sized(
        backend: crate::backend::Backend,
        discussion: Discussion,
        prepare: impl FnOnce(ReviewState),
        height: f64,
    ) -> (HeadlessHarness, AppState, ReviewState) {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let pr = pull();
        let now = at("2026-09-18T09:59:00Z");
        let mut item = Item::new(&"criccomini/perch".parse().unwrap(), now);
        item.id = "wt".into();
        item.subject = Some(ItemSubject::PullRequest(pr.clone()));
        item.checkout = Some(ItemCheckout {
            branch: "perch/pr-57".into(),
            base_ref: "main".into(),
            head_sha: "h".into(),
            path: std::path::PathBuf::from("/tmp/wt"),
            owned: true,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        state.item.set(Some(Arc::new(item)));
        state.ready.set(true);
        state.set_phase(crate::review::model::Phase::Ready);
        state.pull_request.set(Some(Arc::new(pr)));
        state.install_reactions(discussion.reactions_by_id());
        state.discussion.set(Some(Arc::new(discussion)));
        state.comment_threads.set(Arc::new(vec![thread()]));
        // See the field: a focused editor cannot be driven headlessly.
        state.composer_autofocus.set(false);
        prepare(state);
        let view = crate::ui::app_view(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, height);
        harness.rebuild();
        harness.paint();
        (harness, app, state)
    }

    #[test]
    fn an_open_comment_gains_and_loses_the_hover_reaction_picker_with_its_forge() {
        let mut discussion = discussion();
        discussion.comments[0].remote_id = Some(perch_core::RemoteId::new("IC_1"));
        let (mut harness, app, _) = app_harness_on(crate::backend::Backend::detached(), discussion);
        let visible = |h: &HeadlessHarness| {
            find(h.root_id(), "card:comment")
                .and_then(|card| find(card, "react-button"))
                .is_some()
        };
        assert!(visible(&harness));
        app.apply(crate::backend::Event::Forges(
            perch_forge::ForgeSnapshot::empty(),
        ));
        harness.rebuild();
        harness.paint();
        assert!(!visible(&harness));
        app.apply(crate::backend::Event::Forges(
            perch_forge::ForgeSnapshot::from_summaries(vec![perch_forge::ForgeSummary {
                id: perch_core::ForgeId::new("github").unwrap(),
                kind: perch_core::ForgeKind::GitHub,
                host: "github.com".into(),
                web_base_path: None,
                plain_http: false,
                capabilities: perch_forge::ForgeCapabilities::REACTIONS,
                experimental: false,
                auth_status: perch_forge::ForgeAuthStatus::Connected { viewer: None },
                viewer_identity: None,
            }]),
        ));
        harness.rebuild();
        harness.paint();
        assert!(visible(&harness));
    }

    /// The reactions on a comment are pills under it, one a kind, and a
    /// click on one toggles it where it is and asks the backend; a second
    /// click waits for the answer. An entry nobody reacted to has no row,
    /// and one an older build kept without a `RemoteId` has no picker.
    #[test]
    fn a_reaction_pill_toggles_where_it_is_and_asks_the_backend() {
        use perch_core::{ReactionGroup, ReactionKind, Reactions};
        let (backend, mut commands) = crate::backend::Backend::recording();
        let mut discussion = discussion();
        discussion.remote_id = Some(perch_core::RemoteId::new("PR_57"));
        discussion.comments[0].remote_id = Some(perch_core::RemoteId::new("IC_1"));
        discussion.comments[0].reactions = Reactions {
            groups: vec![
                ReactionGroup {
                    kind: ReactionKind::ThumbsUp,
                    count: 2,
                    viewer_reacted: false,
                    reactors: vec![],
                },
                ReactionGroup {
                    kind: ReactionKind::Rocket,
                    count: 1,
                    viewer_reacted: true,
                    reactors: vec![],
                },
            ],
        };
        let (mut harness, app, state) = app_harness_on(backend, discussion);
        let root = harness.root_id();
        let comment = find(root, "card:comment").unwrap();
        let description = find(root, "card:description").unwrap();
        let review = find(root, "card:review").unwrap();
        to_top(&mut harness, comment);

        // The pills, and the picker at their end; the description, with
        // nothing on it, has the row hidden; the review, kept without a
        // `RemoteId`, has no picker at all.
        let pill = |harness: &HeadlessHarness, kind: ReactionKind| {
            let id = find(comment, &format!("reaction:{kind:?}"))
                .unwrap_or_else(|| panic!("no {kind:?} pill"));
            let mut all = Vec::new();
            names(id, &mut all);
            (id, all.join(" "), harness.get_layout_rect(id).height())
        };
        let (thumbs, text, height) = pill(&harness, ReactionKind::ThumbsUp);
        assert!(text.contains("\"2\""), "{text}");
        assert_eq!(height, crate::theme::REACTION_PILL_HEIGHT);
        assert!(pill(&harness, ReactionKind::Rocket).1.contains("\"1\""));
        assert!(find(comment, "reaction:Eyes").is_none(), "nobody left one");
        assert!(find(comment, "react-button").is_some());
        let row = find(description, "reactions").unwrap();
        assert_eq!(
            harness.get_layout_rect(row).height(),
            0.0,
            "nothing to show"
        );
        assert!(
            find(description, "react-button").is_some(),
            "the picker is the way in"
        );
        assert!(find(review, "react-button").is_none());
        assert!(find(review, "reactions").is_none());

        // A click: the pill counts the reader in before GitHub is asked.
        let c = thumbs.get_visual_rect_no_clip().center();
        assert_eq!(
            harness.element_id_at(c.x, c.y).map(|e| e.owning_id()),
            Some(thumbs),
            "the pill is not under the pointer"
        );
        // Whatever the window asked for on its way up is not the click's.
        while commands.try_recv().is_ok() {}
        harness.click(c.x, c.y);
        assert!(matches!(
            commands.try_recv(),
            Ok(crate::backend::Command::SetReaction { item_id, target, kind: ReactionKind::ThumbsUp, add: true })
                if item_id == "wt" && target.as_str() == "IC_1"
        ));
        assert!(state
            .reactions_of("IC_1")
            .viewer_reacted(ReactionKind::ThumbsUp));
        harness.rebuild();
        harness.paint();
        let (thumbs, text, _) = pill(&harness, ReactionKind::ThumbsUp);
        assert!(text.contains("\"3\""), "{text}");

        // A second click on the same pill waits for GitHub.
        let c = thumbs.get_visual_rect_no_clip().center();
        harness.click(c.x, c.y);
        assert!(commands.try_recv().is_err(), "asked twice");
        assert_eq!(state.reactions_of("IC_1").count(ReactionKind::ThumbsUp), 3);

        // GitHub's answer is what the row shows then, and the pill is a
        // pill again.
        app.apply_with_review(
            crate::backend::Event::ReactionsUpdated {
                item_id: "wt".into(),
                target: perch_core::RemoteId::new("IC_1"),
                kind: ReactionKind::ThumbsUp,
                reactions: Reactions {
                    groups: vec![ReactionGroup {
                        kind: ReactionKind::ThumbsUp,
                        count: 4,
                        viewer_reacted: true,
                        reactors: vec![],
                    }],
                },
            },
            state,
        );
        harness.rebuild();
        harness.paint();
        let (thumbs, text, _) = pill(&harness, ReactionKind::ThumbsUp);
        assert!(text.contains("\"4\""), "{text}");
        assert!(
            find(comment, "reaction:Rocket").is_none(),
            "GitHub says nobody's"
        );
        let c = thumbs.get_visual_rect_no_clip().center();
        harness.click(c.x, c.y);
        assert!(matches!(
            commands.try_recv(),
            Ok(crate::backend::Command::SetReaction {
                kind: ReactionKind::ThumbsUp,
                add: false,
                ..
            })
        ));
        assert_eq!(state.reactions_of("IC_1").count(ReactionKind::ThumbsUp), 3);
    }

    /// A comment with a Thumbs up from others and the reader's Rocket, in
    /// the window, with the backend it asks.
    fn reacted_harness() -> (
        HeadlessHarness,
        ReviewState,
        tokio::sync::mpsc::UnboundedReceiver<crate::backend::Command>,
    ) {
        use perch_core::{ReactionGroup, ReactionKind, Reactions};
        let (backend, mut commands) = crate::backend::Backend::recording();
        let mut discussion = discussion();
        discussion.comments[0].remote_id = Some(perch_core::RemoteId::new("IC_1"));
        discussion.comments[0].reactions = Reactions {
            groups: vec![
                ReactionGroup {
                    kind: ReactionKind::ThumbsUp,
                    count: 2,
                    viewer_reacted: false,
                    reactors: vec![],
                },
                ReactionGroup {
                    kind: ReactionKind::Rocket,
                    count: 1,
                    viewer_reacted: true,
                    reactors: vec![],
                },
            ],
        };
        let (mut harness, _, state) = app_harness_on(backend, discussion);
        let comment = find(harness.root_id(), "card:comment").unwrap();
        to_top(&mut harness, comment);
        while commands.try_recv().is_ok() {}
        (harness, state, commands)
    }

    /// The page scrolled to put `id` near the top of the window, or as
    /// near as the page's end lets it, as a reader scrolls to what they
    /// are reading: the older cards are under the fold.
    fn to_top(harness: &mut HeadlessHarness, id: floem::ViewId) {
        let viewport = find(harness.root_id(), "conversation")
            .unwrap()
            .get_visual_rect_no_clip();
        let by = id.get_visual_rect_no_clip().y0 - viewport.y0 - 40.0;
        let c = viewport.center();
        if by > 0.0 {
            harness.scroll_down(c.x, c.y, by);
        } else if by < 0.0 {
            harness.scroll_up(c.x, c.y, -by);
        }
        for _ in 0..2 {
            harness.rebuild();
            harness.paint();
        }
    }

    /// The page scrolled down to its end, again and again as the end
    /// brings more cards, until it brings none.
    fn to_end(harness: &mut HeadlessHarness) {
        let c = find(harness.root_id(), "conversation")
            .unwrap()
            .get_visual_rect_no_clip()
            .center();
        let mut built = timeline_cards(harness);
        for _ in 0..20 {
            harness.scroll_down(c.x, c.y, 100_000.0);
            settle(harness);
            let now = timeline_cards(harness);
            if now == built {
                return;
            }
            built = now;
        }
        panic!("the page kept building");
    }

    fn click_on(harness: &mut HeadlessHarness, id: floem::ViewId) {
        let c = id.get_visual_rect_no_clip().center();
        harness.click(c.x, c.y);
        harness.rebuild();
        harness.paint();
    }

    /// A named key going down, or, with `up`, coming up.
    fn key(
        code: floem::prelude::Code,
        named: floem::prelude::NamedKey,
        modifiers: floem::prelude::Modifiers,
        up: bool,
    ) -> floem::event::Event {
        use floem::prelude::{Key, KeyState, KeyboardEvent};
        floem::event::Event::Key(KeyboardEvent {
            state: if up { KeyState::Up } else { KeyState::Down },
            key: Key::Named(named),
            code,
            location: Default::default(),
            modifiers,
            repeat: false,
            is_composing: false,
        })
    }

    fn escape() -> floem::event::Event {
        use floem::prelude::{Code, Modifiers, NamedKey};
        key(Code::Escape, NamedKey::Escape, Modifiers::empty(), false)
    }

    /// The face after the pills opens GitHub's picker over itself: a card
    /// of the eight in a row, starting at the face's left edge, drawn
    /// over everything under it. A pick asks the backend, takes the
    /// reader's own back, and closes the picker.
    #[test]
    fn the_rows_face_opens_the_picker_over_it_and_a_pick_closes_it() {
        use perch_core::ReactionKind;
        let (mut harness, state, mut commands) = reacted_harness();
        let comment = find(harness.root_id(), "card:comment").unwrap();
        let row = find(comment, "reactions").unwrap();
        let face = find(row, "react-button").unwrap();
        assert_eq!(
            harness.get_layout_rect(face).height(),
            crate::theme::REACTION_PILL_HEIGHT,
            "the face is a pill's height"
        );
        assert!(find(harness.root_id(), "react-picker").is_none());

        click_on(&mut harness, face);
        let picker = find(harness.root_id(), "react-picker").expect("the click opened it");
        let card = picker.get_visual_rect_no_clip();
        let at = face.get_visual_rect_no_clip();
        assert_eq!((card.width(), card.height()), (294.0, 42.0));
        assert_eq!(card.y1, at.y0 - 8.0, "not over the face");
        assert_eq!(card.x0, at.x0, "not from the face's left edge");
        for (i, kind) in ReactionKind::ALL.into_iter().enumerate() {
            let pick = find(picker, &format!("react-pick:{kind:?}"))
                .unwrap_or_else(|| panic!("no {kind:?}"));
            let rect = pick.get_visual_rect_no_clip();
            assert_eq!((rect.width(), rect.height()), (32.0, 32.0));
            assert_eq!(
                rect.x0,
                card.x0 + 5.0 + 36.0 * i as f64,
                "{kind:?} out of line"
            );
            let c = rect.center();
            assert_eq!(
                harness.element_id_at(c.x, c.y).map(|e| e.owning_id()),
                Some(pick),
                "something is drawn over {kind:?}"
            );
        }
        let order = harness.paint_and_get_order();
        let painted = |id| order.iter().position(|&p| p == id).expect("not painted");
        assert!(
            painted(picker) > painted(comment),
            "the entry is painted over the picker"
        );
        assert!(
            harness.is_focused(find(picker, "react-pick:ThumbsUp").unwrap()),
            "the first emoji did not take the focus"
        );

        // The reader's Rocket is taken back, and the picker goes.
        let rocket = find(picker, "react-pick:Rocket").unwrap();
        click_on(&mut harness, rocket);
        assert!(matches!(
            commands.try_recv(),
            Ok(crate::backend::Command::SetReaction {
                kind: ReactionKind::Rocket,
                add: false,
                ..
            })
        ));
        assert!(!state
            .reactions_of("IC_1")
            .viewer_reacted(ReactionKind::Rocket));
        assert!(
            find(harness.root_id(), "react-picker").is_none(),
            "the pick left it open"
        );

        // An Eyes is left, and a pill is drawn for it.
        click_on(&mut harness, face);
        let eyes = find(harness.root_id(), "react-pick:Eyes").unwrap();
        click_on(&mut harness, eyes);
        assert!(matches!(
            commands.try_recv(),
            Ok(crate::backend::Command::SetReaction {
                kind: ReactionKind::Eyes,
                add: true,
                ..
            })
        ));
        assert!(find(comment, "reaction:Eyes").is_some());
    }

    /// The byline's face, drawn while the entry is under the pointer,
    /// opens the picker under itself and running left, and it stays
    /// drawn, as the picker's anchor, while the picker is open.
    #[test]
    fn the_bylines_face_opens_the_picker_under_it() {
        let (mut harness, _, _commands) = reacted_harness();
        let comment = find(harness.root_id(), "card:comment").unwrap();
        let face = find(comment, "react-button").unwrap();
        assert_eq!(
            harness.get_layout_rect(face).height(),
            0.0,
            "drawn without the pointer"
        );
        let over = comment.get_visual_rect_no_clip().center();
        harness.pointer_move(over.x, over.y);
        harness.rebuild();
        harness.paint();
        assert_eq!(harness.get_layout_rect(face).height(), 24.0);

        click_on(&mut harness, face);
        let card = find(harness.root_id(), "react-picker")
            .expect("the click opened it")
            .get_visual_rect_no_clip();
        let at = face.get_visual_rect_no_clip();
        assert_eq!(card.y0, at.y1 + 8.0, "not under the face");
        assert_eq!(card.x1, at.x1, "not from the face's right edge");

        // The pointer leaves the entry for the picker's backdrop; the face
        // stays, and the picker with it.
        harness.pointer_move(5.0, 5.0);
        harness.rebuild();
        harness.paint();
        assert_eq!(
            harness.get_layout_rect(face).height(),
            24.0,
            "the anchor went"
        );
        let picker = find(harness.root_id(), "react-picker").expect("the picker went");
        assert_eq!(picker.get_visual_rect_no_clip(), card);
    }

    /// The picker hangs from its face, so an entry above that grows while
    /// it is open carries it down with the face. At the page's top, as
    /// further down the page keeps what is in view where it was.
    #[test]
    fn the_picker_follows_its_face_when_the_column_moves() {
        let (mut harness, state, _commands) = reacted_harness();
        harness.set_size(1400.0, 2400.0);
        state.paging.set(Some(crate::review::model::Paging::Top));
        settle(&mut harness);
        assert_eq!(state.conversation_scroll.get_untracked(), 0.0);
        let comment = find(harness.root_id(), "card:comment").unwrap();
        let face = find(find(comment, "reactions").unwrap(), "react-button").unwrap();
        click_on(&mut harness, face);
        let before = face.get_visual_rect_no_clip();

        let mut longer = state.discussion.get_untracked().unwrap().as_ref().clone();
        longer.body = "A much longer description.\n\n".repeat(6);
        state.discussion.set(Some(std::sync::Arc::new(longer)));
        harness.rebuild();
        harness.paint();

        let at = face.get_visual_rect_no_clip();
        assert!(
            at.y0 > before.y0 + 50.0,
            "the face did not move: {before:?} to {at:?}"
        );
        let card = find(harness.root_id(), "react-picker")
            .expect("the picker closed")
            .get_visual_rect_no_clip();
        assert_eq!(
            (card.y1, card.x0),
            (at.y0 - 8.0, at.x0),
            "the picker stayed behind"
        );
    }

    /// A click anywhere but the picker closes it and does nothing else:
    /// the pill under it is not toggled. So does Escape. Either way the
    /// face has the focus after, so a key still reaches the column.
    #[test]
    fn a_click_elsewhere_or_escape_closes_the_picker_and_does_nothing_else() {
        use perch_core::ReactionKind;
        let (mut harness, state, mut commands) = reacted_harness();
        let comment = find(harness.root_id(), "card:comment").unwrap();
        let row = find(comment, "reactions").unwrap();
        let face = find(row, "react-button").unwrap();
        let thumbs = find(comment, "reaction:ThumbsUp").unwrap();

        click_on(&mut harness, face);
        assert!(find(harness.root_id(), "react-picker").is_some());
        click_on(&mut harness, thumbs);
        assert!(
            find(harness.root_id(), "react-picker").is_none(),
            "the click left it open"
        );
        assert!(commands.try_recv().is_err(), "the click reached the pill");
        assert_eq!(state.reactions_of("IC_1").count(ReactionKind::ThumbsUp), 2);
        assert!(harness.is_focused(face), "the click left the focus nowhere");

        // The face again, which a click while it is open closes.
        click_on(&mut harness, face);
        click_on(&mut harness, face);
        assert!(
            find(harness.root_id(), "react-picker").is_none(),
            "the face left it open"
        );

        // Escape reaches the picker, which took the focus as it opened.
        click_on(&mut harness, face);
        assert!(!harness.is_focused(face));
        harness.dispatch_event(escape());
        harness.rebuild();
        harness.paint();
        assert!(
            find(harness.root_id(), "react-picker").is_none(),
            "Escape left it open"
        );
        assert!(
            harness.is_focused(face),
            "the face did not take the focus back"
        );
        assert!(commands.try_recv().is_err());
    }

    /// The keys move the focus along the picker's row and around from
    /// either end, Tab included, so the focus stays in it; Return picks.
    #[test]
    fn the_keys_move_along_the_picker_and_return_picks() {
        use floem::prelude::{Code, Modifiers, NamedKey};
        use perch_core::ReactionKind;
        let (mut harness, _, mut commands) = reacted_harness();
        let comment = find(harness.root_id(), "card:comment").unwrap();
        let face = find(find(comment, "reactions").unwrap(), "react-button").unwrap();
        click_on(&mut harness, face);
        let picker = find(harness.root_id(), "react-picker").unwrap();
        let pick = |kind: ReactionKind| find(picker, &format!("react-pick:{kind:?}")).unwrap();
        let none = Modifiers::empty();
        for (code, named, modifiers, then) in [
            (
                Code::ArrowLeft,
                NamedKey::ArrowLeft,
                none,
                ReactionKind::Eyes,
            ),
            (
                Code::ArrowRight,
                NamedKey::ArrowRight,
                none,
                ReactionKind::ThumbsUp,
            ),
            (Code::Tab, NamedKey::Tab, none, ReactionKind::ThumbsDown),
            (
                Code::Tab,
                NamedKey::Tab,
                Modifiers::SHIFT,
                ReactionKind::ThumbsUp,
            ),
            (
                Code::Tab,
                NamedKey::Tab,
                Modifiers::SHIFT,
                ReactionKind::Eyes,
            ),
            (Code::Tab, NamedKey::Tab, none, ReactionKind::ThumbsUp),
            (Code::End, NamedKey::End, none, ReactionKind::Eyes),
            (Code::Home, NamedKey::Home, none, ReactionKind::ThumbsUp),
            (
                Code::ArrowRight,
                NamedKey::ArrowRight,
                none,
                ReactionKind::ThumbsDown,
            ),
            (
                Code::ArrowRight,
                NamedKey::ArrowRight,
                none,
                ReactionKind::Laugh,
            ),
        ] {
            harness.dispatch_event(key(code, named, modifiers, false));
            harness.rebuild();
            harness.paint();
            assert!(
                harness.is_focused(pick(then)),
                "{code:?} did not reach {then:?}"
            );
        }

        harness.dispatch_event(key(Code::Enter, NamedKey::Enter, none, false));
        harness.dispatch_event(key(Code::Enter, NamedKey::Enter, none, true));
        harness.rebuild();
        harness.paint();
        assert!(matches!(
            commands.try_recv(),
            Ok(crate::backend::Command::SetReaction {
                kind: ReactionKind::Laugh,
                add: true,
                ..
            })
        ));
        assert!(
            find(harness.root_id(), "react-picker").is_none(),
            "Return left it open"
        );
        assert!(harness.is_focused(face));
    }

    /// Every view's debug names, in tree order.
    fn names(id: floem::ViewId, out: &mut Vec<String>) {
        out.push(id.debug_name());
        for child in id.children() {
            names(child, out);
        }
    }

    /// The first view whose debug name contains `text`.
    fn find(id: floem::ViewId, text: &str) -> Option<floem::ViewId> {
        if id.debug_name().contains(text) {
            return Some(id);
        }
        id.children().into_iter().find_map(|c| find(c, text))
    }

    /// Where `needle` is drawn on an event's line, in the window: the
    /// line's linked text, and the box around the words.
    fn on_event_line(root: floem::ViewId, needle: &str) -> (floem::ViewId, floem::kurbo::Rect) {
        use crate::review::linked_text::{range_rect, shown_under, with_text};
        let mut rows = Vec::new();
        fn rows_under(id: floem::ViewId, out: &mut Vec<floem::ViewId>) {
            if id.debug_name().contains("card:event") {
                out.push(id);
            }
            for child in id.children() {
                rows_under(child, out);
            }
        }
        rows_under(root, &mut rows);
        for line in rows.into_iter().flat_map(shown_under) {
            let Some(Some(start)) = with_text(line, |text| text.find(needle)) else {
                continue;
            };
            let rect = range_rect(line, start..start + needle.len()).expect("laid out");
            return (
                line,
                rect + line.get_visual_rect_no_clip().origin().to_vec2(),
            );
        }
        panic!("no event's line has {needle:?}");
    }

    /// Cmd-C, and what it copied.
    fn copy(harness: &mut HeadlessHarness) -> Vec<String> {
        use floem::event::Event;
        use floem::ui_events::keyboard::{Code, Key, KeyState, KeyboardEvent};
        harness.dispatch_event(Event::Key(KeyboardEvent {
            state: KeyState::Down,
            key: Key::Character("c".into()),
            code: Code::KeyC,
            location: Default::default(),
            modifiers: crate::ui::OS_MOD,
            repeat: false,
            is_composing: false,
        }));
        crate::ui::widgets::copied()
    }

    /// Whether a view is laid out at all: a hidden one has no size.
    fn shown(harness: &HeadlessHarness, text: &str) -> bool {
        find(harness.root_id(), text).is_some_and(|id| harness.get_layout_rect(id).height() > 0.0)
    }

    /// The cards on the page, the description first, as `cards_in_order`
    /// names them.
    fn card_views(harness: &HeadlessHarness) -> Vec<floem::ViewId> {
        fn under(id: floem::ViewId, out: &mut Vec<floem::ViewId>) {
            if id
                .debug_name()
                .split_whitespace()
                .any(|w| w.starts_with("card:"))
            {
                out.push(id);
            }
            for child in id.children() {
                under(child, out);
            }
        }
        let mut found = Vec::new();
        under(harness.root_id(), &mut found);
        found
    }

    fn cards_in_order(harness: &HeadlessHarness) -> Vec<String> {
        let mut all = Vec::new();
        names(harness.root_id(), &mut all);
        all.into_iter()
            .filter_map(|n| {
                n.split_whitespace()
                    .find(|w| w.starts_with("card:"))
                    .map(str::to_string)
            })
            .collect()
    }

    /// Every view under `id` whose debug name contains `text`, in tree
    /// order.
    fn all_named(id: floem::ViewId, text: &str) -> Vec<floem::ViewId> {
        let mut found = Vec::new();
        fn under(id: floem::ViewId, text: &str, out: &mut Vec<floem::ViewId>) {
            if id.debug_name().contains(text) {
                out.push(id);
            }
            for child in id.children() {
                under(child, text, out);
            }
        }
        under(id, text, &mut found);
        found
    }

    /// The page from its top: the description, headed by the title and
    /// the byline, the composer, and the timeline under them,
    /// the newest card first and the oldest last. The item's runs, even
    /// with one there, are the bar's Agents dropdown's.
    #[test]
    fn the_page_runs_from_the_summary_down_to_the_oldest_card() {
        let (mut harness, app, _) = app_harness();
        app.merge_agent_runs([perch_core::RunSummary::from(&run())]);
        let mut review = crate::ui::agents::model::tests::review_summary("group-1", &[]);
        review.group.item_id = "wt".into();
        app.review_groups.update(|all| {
            all.insert("wt".into(), Arc::new(vec![review]));
        });
        harness.rebuild();
        harness.paint();
        let column = find(harness.root_id(), "conversation column").unwrap();
        let at = |name: &str| {
            let id = find(column, name).unwrap_or_else(|| panic!("no {name} on the page"));
            let rect = id.get_visual_rect_no_clip();
            assert!(rect.height() > 0.0, "{name} is not shown");
            rect
        };
        // The run and the review are the bar's, and so is Merge: none of
        // their views, by the names they have there, is on the page.
        for theirs in [
            "agents-dropdown",
            "agent-review",
            "agent-run",
            "merge-split",
            "merge-popover",
            "merge-action",
        ] {
            let found = all_named(column, theirs);
            assert!(
                found.is_empty(),
                "the page has {theirs}: {:?}",
                found.iter().map(|id| id.debug_name()).collect::<Vec<_>>()
            );
        }
        let (heading, bar, description) = (
            at("item heading"),
            at("description byline"),
            at("card:description"),
        );
        assert!(
            description.contains(heading.origin()) && heading.y1 <= bar.y0,
            "the title at {heading:?} does not head the description {description:?} over {bar:?}"
        );
        assert!(
            description.contains(bar.origin()) && bar.y1 <= description.y1,
            "the bar at {bar:?} is not in the description {description:?}"
        );
        let order = ["card:description", "composer", "timeline"];
        for pair in order.windows(2) {
            let (above, below) = (at(pair[0]), at(pair[1]));
            assert!(
                above.y1 <= below.y0,
                "{} at {above:?} is not over {} at {below:?}",
                pair[0],
                pair[1]
            );
        }
        assert_eq!(
            cards_in_order(&harness),
            [
                "card:description",
                "card:event",
                "card:thread",
                "card:review",
                "card:comment",
                "card:event"
            ]
        );
        let events = all_named(column, "card:event");
        assert!(
            events[0].get_visual_rect_no_clip().y0 < events[1].get_visual_rect_no_clip().y0,
            "the merge is not over the opening"
        );
    }

    /// Close as issue's form, which a menu unfolds, sits over the
    /// description, with no merge box on the page, since merging is the
    /// bar's, and the timeline runs straight on from the composer, with
    /// no strip of finding filters between them.
    #[test]
    fn the_forms_sit_in_their_places() {
        let (mut harness, app, state) = app_harness();
        let at: jiff::Timestamp = "2026-09-18T09:59:00Z".parse().unwrap();
        app.update_review_finding(
            "wt".into(),
            crate::review::model::ReviewFindingSummary {
                finding: perch_core::Finding {
                    id: "f-1".into(),
                    item_id: "wt".into(),
                    stable_key: "lock".into(),
                    thread_id: "finding-1".into(),
                    created_group_id: None,
                    disposition: perch_core::FindingDisposition::Open,
                    verification: perch_core::FindingVerification::Unverified,
                    dismissal_reason: None,
                    possible_duplicate_of: None,
                    duplicate_of: None,
                    primary_observation_id: None,
                    last_verified_snapshot_id: None,
                    last_verified_head_sha: None,
                    last_checked_snapshot_id: None,
                    last_checked_head_sha: None,
                    created_at: at,
                    updated_at: at,
                },
                severity: perch_core::FindingSeverity::High,
                primary_attempt_id: None,
                attributions: Vec::new(),
                seen_in_reviews: Vec::new(),
                backend: None,
                model: None,
                original_review_number: None,
                title: "The lock is held across an await.".into(),
                other_reviews: Vec::new(),
            },
        );
        crate::review::close_as_issue::unfold(app, state, "wt");
        harness.set_size(1400.0, 3000.0);
        settle(&mut harness);
        let column = find(harness.root_id(), "conversation column").unwrap();
        // The column's own rows first, as the forms have boxes of their
        // own called composer.
        let at = |name: &str| {
            let id = column
                .children()
                .into_iter()
                .find(|row| row.debug_name().contains(name))
                .or_else(|| find(column, name))
                .unwrap_or_else(|| panic!("no {name} on the page"));
            let rect = id.get_visual_rect_no_clip();
            assert!(rect.height() > 0.0, "{name} is not shown");
            rect
        };
        assert!(
            find(column, "merge-action").is_none(),
            "a merge box on the page"
        );
        let order = ["close-as-issue", "card:description", "composer", "timeline"];
        assert!(
            find(column, "review-finding-filters").is_none(),
            "the findings strip is back"
        );
        for pair in order.windows(2) {
            let (above, below) = (at(pair[0]), at(pair[1]));
            assert!(
                above.y1 <= below.y0,
                "{} at {above:?} is not over {} at {below:?}",
                pair[0],
                pair[1]
            );
        }
    }

    /// The window hears that the thread `t1` is a finding's, as it now
    /// stands.
    fn report(
        app: AppState,
        state: ReviewState,
        disposition: perch_core::FindingDisposition,
        verification: perch_core::FindingVerification,
    ) {
        let at: jiff::Timestamp = "2026-09-18T09:59:00Z".parse().unwrap();
        let summary = crate::review::model::ReviewFindingSummary {
            finding: perch_core::Finding {
                id: "f-1".into(),
                item_id: "wt".into(),
                stable_key: "fence".into(),
                thread_id: "t1".into(),
                created_group_id: None,
                disposition,
                verification,
                dismissal_reason: None,
                possible_duplicate_of: None,
                duplicate_of: None,
                primary_observation_id: None,
                last_verified_snapshot_id: None,
                last_verified_head_sha: None,
                last_checked_snapshot_id: None,
                last_checked_head_sha: None,
                created_at: at,
                updated_at: at,
            },
            severity: perch_core::FindingSeverity::Low,
            primary_attempt_id: None,
            attributions: Vec::new(),
            seen_in_reviews: Vec::new(),
            backend: None,
            model: None,
            original_review_number: None,
            title: "The fence is not needed.".into(),
            other_reviews: Vec::new(),
        };
        app.apply_with_review(
            crate::backend::Event::ReviewFindingUpdated {
                item_id: "wt".into(),
                summary: Box::new(summary),
            },
            state,
        );
    }

    /// A dismissed finding's thread stays in the timeline where it was,
    /// folded to its header with Show resolved, as a thread resolved on
    /// GitHub is; Show resolved opens it and Hide resolved folds it again.
    /// It is not resolved on GitHub for that, and the code leaves it out.
    #[test]
    fn a_dismissed_finding_folds_in_place_with_show_resolved() {
        use perch_core::{FindingDisposition, FindingVerification};
        let (mut harness, app, state) = app_harness();
        report(
            app,
            state,
            FindingDisposition::Open,
            FindingVerification::Unverified,
        );
        settle(&mut harness);
        assert!(shown(&harness, "thread-messages"), "an open finding folded");
        assert!(!shown(&harness, "resolved-toggle"));

        report(
            app,
            state,
            FindingDisposition::Dismissed,
            FindingVerification::Unverified,
        );
        settle(&mut harness);
        assert!(shown(&harness, "card:thread"), "the thread left the page");
        assert!(
            !shown(&harness, "thread-messages"),
            "the dismissed thread is open"
        );
        assert!(shown(&harness, "Label: \"Show resolved\""));
        assert!(!state.is_resolved("t1"), "dismissed is not resolved");
        let in_code = state.comment_threads.get_untracked()[0].clone();
        assert!(!state.thread_visible(&in_code), "the code shows it");

        let toggle = find(harness.root_id(), "resolved-toggle").unwrap();
        to_top(&mut harness, toggle);
        click_on(&mut harness, toggle);
        settle(&mut harness);
        assert!(
            shown(&harness, "thread-messages"),
            "Show resolved did not open it"
        );
        assert!(shown(&harness, "Label: \"Hide resolved\""));

        let toggle = find(harness.root_id(), "resolved-toggle").unwrap();
        click_on(&mut harness, toggle);
        settle(&mut harness);
        assert!(
            !shown(&harness, "thread-messages"),
            "Hide resolved left it open"
        );
    }

    /// A finding fixed while the reader has its thread open folds, even
    /// one they had shown when it was dismissed before and then reopened.
    #[test]
    fn a_finding_fixed_folds_its_thread() {
        use perch_core::{FindingDisposition, FindingVerification};
        let (mut harness, app, state) = app_harness();
        report(
            app,
            state,
            FindingDisposition::Dismissed,
            FindingVerification::Unverified,
        );
        settle(&mut harness);
        state.toggle_fold("t1");
        settle(&mut harness);
        assert!(shown(&harness, "thread-messages"));

        report(
            app,
            state,
            FindingDisposition::Open,
            FindingVerification::Unverified,
        );
        settle(&mut harness);
        assert!(shown(&harness, "thread-messages"), "reopened, it folded");
        assert!(!shown(&harness, "resolved-toggle"));

        report(
            app,
            state,
            FindingDisposition::Open,
            FindingVerification::Fixed,
        );
        settle(&mut harness);
        assert!(!shown(&harness, "thread-messages"), "fixed, it stayed open");
        assert!(shown(&harness, "Label: \"Show resolved\""));
    }

    /// Going to a dismissed finding's thread from the Agents dropdown or
    /// the Review popover builds the timeline down to it, however old it
    /// is, and opens it in view.
    #[test]
    fn going_to_a_dismissed_finding_builds_and_opens_it() {
        use perch_core::{FindingDisposition, FindingVerification};
        let (mut harness, app, state) = short_harness(long_discussion(), 300.0);
        report(
            app,
            state,
            FindingDisposition::Dismissed,
            FindingVerification::Unverified,
        );
        settle(&mut harness);
        assert_eq!(timeline_cards(&harness), super::BATCH);
        assert!(find(harness.root_id(), "card:thread").is_none());

        crate::ui::agents::show_thread(state, "t1");
        settle(&mut harness);
        settle(&mut harness);
        assert!(!state.is_folded("t1"));
        assert_eq!(
            state.focus_card.get_untracked(),
            Some(crate::review::doc::CardId::Thread("t1".into()))
        );
        assert!(shown(&harness, "thread-messages"), "the thread is folded");
        let card = find(harness.root_id(), "card:thread")
            .expect("the thread is not built")
            .get_visual_rect_no_clip();
        let viewport = find(harness.root_id(), "conversation")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(
            card.y0 < viewport.y1 && card.y1 > viewport.y0,
            "the thread at {card:?} is not in view in {viewport:?}"
        );
    }

    /// How many comments `long_discussion` adds.
    const LONG: usize = 30;

    /// A discussion with thirty more comments, between the review and the
    /// merge, so the timeline has thirty-five cards: the merge, these,
    /// newest first, and the five of the fixture's that came before them.
    fn long_discussion() -> Discussion {
        long_discussion_of(LONG)
    }

    /// The same with `n` more comments.
    fn long_discussion_of(n: usize) -> Discussion {
        let mut discussion = discussion();
        for i in 0..n as u64 {
            discussion.comments.push(IssueComment {
                remote_id: None,
                handle: None,
                reactions: Default::default(),
                id: 100 + i,
                user: "rohan".into(),
                user_avatar_url: String::new(),
                body: format!("Comment {i}."),
                created_at: at(&format!("2026-09-17T{:02}:{:02}:00Z", i / 60, i % 60)),
                updated_at: None,
                html_url: format!("https://github.com/criccomini/perch/pull/57#issuecomment-{i}"),
                viewer_can_delete: false,
                viewer_can_update: false,
            });
        }
        discussion
    }

    /// The timeline cards on the page, the description left out.
    fn timeline_cards(harness: &HeadlessHarness) -> usize {
        cards_in_order(harness)
            .iter()
            .filter(|card| *card != "card:description")
            .count()
    }

    /// The comment `long_discussion` puts at `at` in the timeline, the
    /// newest card at 0 being the merge.
    fn long_comment_at(at: usize) -> u64 {
        assert!((1..=LONG).contains(&at));
        100 + (LONG - at) as u64
    }

    /// The page opens on the newest cards alone, and builds more each time
    /// the reader scrolls near the end of what is built, by the keys or the
    /// wheel, down to the oldest. They stay built when Conversation comes
    /// back from Code, with the page where it was left, and another item
    /// starts again from the newest.
    #[test]
    fn the_timeline_builds_its_older_cards_as_the_reader_scrolls_down() {
        let (mut harness, _, state) = short_harness(long_discussion(), 300.0);
        settle(&mut harness);
        assert_eq!(timeline_cards(&harness), super::BATCH);
        assert!(
            find(harness.root_id(), "show-older").is_none(),
            "a row for them"
        );
        let cards = cards_in_order(&harness);
        assert_eq!(cards[1], "card:event", "the merge is not first");
        assert!(cards[2..].iter().all(|card| card == "card:comment"));

        // Cmd-Down to the end of what is built brings the next batch.
        harness.click(460.0, 200.0);
        harness.rebuild();
        harness.dispatch_event(page_key(Paging::End));
        settle(&mut harness);
        let built = timeline_cards(&harness);
        assert!(built > super::BATCH, "Cmd-Down built nothing more");
        assert!(built < LONG + 5, "the end built everything at once");

        // And so does the wheel, down to the opening.
        to_end(&mut harness);
        assert_eq!(timeline_cards(&harness), LONG + 5);
        assert_eq!(
            cards_in_order(&harness).last().map(String::as_str),
            Some("card:event"),
            "the opening is not last"
        );

        // Back up the page a way, from where Code takes it and gives it back.
        let c = find(harness.root_id(), "conversation")
            .unwrap()
            .get_visual_rect_no_clip()
            .center();
        harness.scroll_up(c.x, c.y, 600.0);
        settle(&mut harness);
        let scrolled = state.conversation_scroll.get_untracked();
        let root = harness.root_id();
        let column = move || find(root, "conversation column").unwrap();
        let top = column().get_visual_rect_no_clip().y0;
        state.show_tab(crate::review::model::ItemTab::Code);
        settle(&mut harness);
        state.show_tab(crate::review::model::ItemTab::Conversation);
        settle(&mut harness);
        assert_eq!(
            timeline_cards(&harness),
            LONG + 5,
            "Code took the older cards away"
        );
        assert_eq!(state.conversation_scroll.get_untracked(), scrolled);
        assert_eq!(
            column().get_visual_rect_no_clip().y0,
            top,
            "the page opened somewhere else"
        );

        state.item.update(|item| {
            if let Some(item) = item {
                Arc::make_mut(item).id = "wt2".into();
            }
        });
        state.restore_pane();
        state.show_tab(crate::review::model::ItemTab::Code);
        settle(&mut harness);
        state.show_tab(crate::review::model::ItemTab::Conversation);
        settle(&mut harness);
        assert_eq!(
            timeline_cards(&harness),
            super::BATCH,
            "another item kept them built"
        );
    }

    /// A page whose first cards leave room in the window builds more until
    /// they reach a window past its foot, or none are left.
    #[test]
    fn a_short_page_builds_until_it_fills_the_window() {
        let (mut harness, _, _) = short_harness(long_discussion(), 900.0);
        settle(&mut harness);
        let built = timeline_cards(&harness);
        assert!(built > super::BATCH, "the window is left half empty");
        assert!(built < LONG + 5, "the page built everything");
        let viewport = find(harness.root_id(), "conversation")
            .unwrap()
            .get_visual_rect_no_clip();
        let column = find(harness.root_id(), "conversation column")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(
            column.y1 >= viewport.y0 + 2.0 * viewport.height(),
            "the column at {column:?} stops short of a window past {viewport:?}"
        );

        // Too few to fill it: all of them, and then the page is still.
        let (mut harness, _, _) = short_harness(long_discussion_of(12), 900.0);
        settle(&mut harness);
        assert_eq!(timeline_cards(&harness), 12 + 5);
    }

    /// A card that lands at the top of the timeline, as a poll's comment
    /// does, joins the cards the reader has scrolled through without taking
    /// the oldest of them away, and the oldest of them is not built again.
    #[test]
    fn a_card_landing_at_the_top_keeps_the_cards_the_reader_scrolled_to() {
        let (mut harness, app, state) = short_harness(long_discussion(), 300.0);
        settle(&mut harness);
        harness.click(460.0, 200.0);
        harness.rebuild();
        harness.dispatch_event(page_key(Paging::End));
        settle(&mut harness);
        let built = timeline_cards(&harness);
        assert!(built > super::BATCH);
        let oldest = *card_views(&harness).last().unwrap();
        // The reader a little way up from the end, out of its reach.
        let c = find(harness.root_id(), "conversation")
            .unwrap()
            .get_visual_rect_no_clip()
            .center();
        harness.scroll_up(c.x, c.y, 900.0);
        settle(&mut harness);
        assert_eq!(timeline_cards(&harness), built);

        deliver(app, state, one_more(long_discussion()));
        settle(&mut harness);
        assert_eq!(timeline_cards(&harness), built + 1, "a card was taken away");
        assert_eq!(
            *card_views(&harness).last().unwrap(),
            oldest,
            "the oldest built card was built again"
        );
    }

    /// The discussion with a comment newer than all of it.
    fn one_more(mut discussion: Discussion) -> Discussion {
        discussion.comments.push(IssueComment {
            id: 2,
            remote_id: None,
            handle: None,
            user: "rohan".into(),
            user_avatar_url: String::new(),
            body: "One more thing.".into(),
            created_at: at("2026-09-18T09:00:00Z"),
            updated_at: None,
            html_url: "https://github.com/criccomini/perch/pull/57#issuecomment-2".into(),
            reactions: Default::default(),
            viewer_can_delete: false,
            viewer_can_update: false,
        });
        discussion
    }

    /// A reader who has scrolled a little way into the first cards, not
    /// near their end, keeps them all when a card lands at the top: it
    /// joins them, and the oldest of them is not taken away.
    #[test]
    fn a_card_landing_after_a_short_scroll_keeps_the_first_cards() {
        let mut discussion = long_discussion();
        // Long comments, so the first batch runs well past the window and
        // a short scroll builds no more.
        for comment in &mut discussion.comments {
            comment.body = "A paragraph of the comment.\n\n".repeat(6);
        }
        let (mut harness, app, state) = short_harness(discussion.clone(), 600.0);
        settle(&mut harness);
        assert_eq!(timeline_cards(&harness), super::BATCH);
        let oldest = *card_views(&harness).last().unwrap();
        let c = find(harness.root_id(), "conversation")
            .unwrap()
            .get_visual_rect_no_clip()
            .center();
        harness.scroll_down(c.x, c.y, 200.0);
        settle(&mut harness);
        assert!(state.conversation_scroll.get_untracked() > 0.0);
        assert_eq!(
            timeline_cards(&harness),
            super::BATCH,
            "a short scroll built more"
        );

        deliver(app, state, one_more(discussion));
        settle(&mut harness);
        assert_eq!(
            timeline_cards(&harness),
            super::BATCH + 1,
            "the oldest card was taken away"
        );
        assert_eq!(
            *card_views(&harness).last().unwrap(),
            oldest,
            "the oldest card was built again"
        );
    }

    /// A page that fills the window with the agents' threads before
    /// GitHub's cards have come builds as many of the newest as it would
    /// have anyway once they do, not every one of them.
    #[test]
    fn a_page_filled_before_github_answers_builds_only_the_newest_after() {
        let threads = (0..15)
            .map(|i| {
                let mut thread = thread();
                thread.id = format!("t{i}");
                // Distinct files so consecutive-file grouping keeps each
                // thread its own timeline card.
                if let Some(anchor) = &mut thread.anchor {
                    anchor.path = format!("src/file_{i}.rs");
                }
                // Resolved, so each is folded to its header and the page
                // stays short.
                thread.resolved = true;
                for message in &mut thread.messages {
                    message.thread_id = thread.id.clone();
                }
                thread
            })
            .collect::<Vec<_>>();
        let (mut harness, app, state) = app_harness_sized(
            crate::backend::Backend::detached(),
            long_discussion(),
            move |state| {
                state.discussion.set(None);
                state.comment_threads.set(Arc::new(threads));
            },
            600.0,
        );
        settle(&mut harness);
        assert_eq!(timeline_cards(&harness), 15, "the threads did not fill it");

        deliver(app, state, long_discussion());
        settle(&mut harness);
        let built = timeline_cards(&harness);
        assert!(built >= 2 * super::BATCH, "the threads were taken away");
        assert_ne!(
            cards_in_order(&harness).last().map(String::as_str),
            Some("card:event"),
            "GitHub's cards were all built, down to the opening"
        );
    }

    /// Two event lines alike, as two of a reviewer's reviews dismissed in
    /// the same second are, are one card, and the cards under them still
    /// build as the reader scrolls down.
    #[test]
    fn two_events_alike_do_not_stop_the_older_cards_building() {
        let mut discussion = long_discussion();
        // Under the ninth comment from the top, among the second batch.
        for _ in 0..2 {
            discussion.events.push(PullEvent::new(
                PullEventKind::HeadDeleted,
                at("2026-09-17T00:20:30Z"),
                "rohan",
            ));
        }
        let (mut harness, _, _) = short_harness(discussion, 300.0);
        settle(&mut harness);
        assert_eq!(timeline_cards(&harness), super::BATCH);
        to_end(&mut harness);
        assert_eq!(timeline_cards(&harness), LONG + 5 + 1);
        assert_eq!(
            cards_in_order(&harness).last().map(String::as_str),
            Some("card:event"),
            "the opening is not last"
        );
    }

    /// A card asked for that is not built yet, as a question's run asks for
    /// its thread, is built along with every card over it and comes into
    /// view; and Cmd-F's bar builds them all, so it looks through every
    /// card.
    #[test]
    fn a_card_asked_for_or_find_builds_the_older_cards() {
        let (mut harness, _, state) = short_harness(long_discussion(), 500.0);
        settle(&mut harness);
        assert_eq!(timeline_cards(&harness), super::BATCH);

        state
            .focus_card
            .set(Some(crate::review::doc::CardId::Entry("comment:1".into())));
        settle(&mut harness);
        assert!(timeline_cards(&harness) >= LONG + 4);
        assert!(
            card_shown(&harness, "card:comment", false),
            "the oldest comment is not in view"
        );

        let (mut harness, _, state) = short_harness(long_discussion(), 500.0);
        settle(&mut harness);
        assert_eq!(timeline_cards(&harness), super::BATCH);
        state.conversation_find_open.set(true);
        settle(&mut harness);
        assert_eq!(
            timeline_cards(&harness),
            LONG + 5,
            "find sees only the newest"
        );
    }

    /// A notification's open, or a question's run from the Agents
    /// dropdown, asks for its card to be focused once it is laid out: a
    /// card not built yet is built and comes into view, and so is one
    /// asked for before the cards it lands among have come.
    #[test]
    fn a_card_asked_for_ahead_of_its_layout_is_built() {
        let wanted = long_comment_at(super::BATCH + 5);
        let comment = move || {
            Some(crate::review::doc::CardId::Entry(format!(
                "comment:{wanted}"
            )))
        };
        let (mut harness, _, state) = short_harness(long_discussion(), 300.0);
        settle(&mut harness);
        assert_eq!(timeline_cards(&harness), super::BATCH);
        state.pending_focus_card.set(comment());
        settle(&mut harness);
        assert!(timeline_cards(&harness) > super::BATCH + 5);
        assert_eq!(state.focus_card.get_untracked(), comment());
        let card = card_views(&harness)[super::BATCH + 6].get_visual_rect_no_clip();
        let viewport = find(harness.root_id(), "conversation")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(
            card.y0 < viewport.y1 && card.y1 > viewport.y0,
            "the comment at {card:?} is not in view in {viewport:?}"
        );

        // Asked for before the discussion with it has landed.
        let mut early = discussion();
        early.comments.clear();
        let (mut harness, app, state) = short_harness(early, 300.0);
        settle(&mut harness);
        let oldest = || Some(crate::review::doc::CardId::Entry("comment:1".into()));
        state.pending_focus_card.set(oldest());
        settle(&mut harness);
        assert_eq!(state.pending_focus_card.get_untracked(), oldest());
        deliver(app, state, long_discussion());
        settle(&mut harness);
        assert!(
            timeline_cards(&harness) >= LONG + 4,
            "the older cards were not built"
        );
        assert_eq!(state.focus_card.get_untracked(), oldest());
        assert!(
            card_shown(&harness, "card:comment", false),
            "the oldest comment is not in view"
        );
    }

    /// A card with a composer open in it stays on the page when newer
    /// cards push it past the first batch: the timeline builds down to it
    /// rather than take it away, and its box and the keyboard with it. It
    /// stays built once the composer closes.
    #[test]
    fn a_card_being_edited_is_not_taken_away_by_newer_ones() {
        use crate::review::model::Destination;
        let mut discussion = long_discussion();
        // Long comments, so the first batch runs well past the window and
        // builds no more, and the newest comment, the one edited, is in
        // the window from the start.
        for comment in &mut discussion.comments {
            comment.body = "A paragraph of the comment.\n\n".repeat(6);
        }
        let id = long_comment_at(1);
        let edited = discussion.comments.iter_mut().find(|c| c.id == id).unwrap();
        edited.remote_id = Some(perch_core::RemoteId::new("IC_EDIT"));
        edited.viewer_can_update = true;
        let (mut harness, app, state) = short_harness(discussion.clone(), 600.0);
        settle(&mut harness);
        assert_eq!(timeline_cards(&harness), super::BATCH);
        state.open_composer_with(
            None,
            None,
            "Edited.".into(),
            Destination::GitHub,
            Some("IC_EDIT".into()),
        );
        settle(&mut harness);
        let editor = find(harness.root_id(), "comment-editor").unwrap();
        let typing = find(editor, "composer-box").expect("the card holds the editor");
        let editing = state.composer_box.get_untracked();
        assert!(
            editing.is_some(),
            "the editor's box is not where `a` finds it"
        );

        // A batch's worth of newer comments at once, past which the first
        // batch alone would not reach.
        for i in 0..super::BATCH as u64 {
            discussion.comments.push(IssueComment {
                id: 200 + i,
                remote_id: None,
                handle: None,
                user: "rohan".into(),
                user_avatar_url: String::new(),
                body: "One more thing.".into(),
                created_at: at(&format!("2026-09-18T09:{i:02}:00Z")),
                updated_at: None,
                html_url: format!("https://github.com/criccomini/perch/pull/57#issuecomment-{i}"),
                reactions: Default::default(),
                viewer_can_delete: false,
                viewer_can_update: false,
            });
        }
        deliver(app, state, discussion);
        settle(&mut harness);
        let held = super::Held::Edit("IC_EDIT".into());
        assert_eq!(
            super::built(
                &super::group_entries(&super::cards(state), |_| true),
                usize::MAX,
                super::BATCH,
                Some(&held)
            ),
            super::BATCH + 2,
            "the first batch does not reach down to the edited card"
        );
        let built = timeline_cards(&harness);
        assert!(built >= super::BATCH + 2, "the edited card was taken away");
        let editor = find(harness.root_id(), "comment-editor").unwrap();
        assert_eq!(
            find(editor, "composer-box"),
            Some(typing),
            "the editor was built again"
        );
        assert_eq!(state.composer_box.get_untracked(), editing);

        state.close_composer();
        settle(&mut harness);
        assert_eq!(
            timeline_cards(&harness),
            built,
            "closing it took the card away"
        );
    }

    /// A long description is cut to a few hundred pixels, with Show more
    /// under it, which draws all of it, and Show less, which cuts it
    /// again; Cmd-F's bar draws it whole. A short one has neither.
    #[test]
    fn a_long_description_is_cut_until_show_more() {
        let (harness, _, _) = app_harness();
        assert!(!shown(&harness, "description-more"), "a short one is cut");
        assert!(!shown(&harness, "description-footer"));

        let mut long = discussion();
        long.body = "A paragraph of the description.\n\n".repeat(40);
        let (mut harness, _, state) = app_harness_on(crate::backend::Backend::detached(), long);
        settle(&mut harness);
        let text = |harness: &HeadlessHarness| {
            let id = find(harness.root_id(), "description-text").unwrap();
            id.get_visual_rect_no_clip().height()
        };
        assert_eq!(text(&harness), crate::review::cards::DESCRIPTION_CLAMP);
        assert!(find(harness.root_id(), "Show more").is_some());
        // The cut's last lines fade out, flush with its foot.
        let fade = find(harness.root_id(), "description-fade").unwrap();
        let cut = find(harness.root_id(), "description-text")
            .unwrap()
            .get_visual_rect_no_clip();
        let faded = fade.get_visual_rect_no_clip();
        assert_eq!((faded.y1, faded.width()), (cut.y1, cut.width()));
        assert!(faded.height() > 20.0, "{faded:?}");
        let more = find(harness.root_id(), "description-more").unwrap();
        click_on(&mut harness, more);
        assert!(!shown(&harness, "description-fade"), "the whole text fades");
        assert!(text(&harness) > 2.0 * crate::review::cards::DESCRIPTION_CLAMP);
        assert!(find(harness.root_id(), "Show less").is_some());
        // Under the whole of it now, a screen or more down.
        more.scroll_to(None);
        settle(&mut harness);
        click_on(&mut harness, more);
        assert_eq!(text(&harness), crate::review::cards::DESCRIPTION_CLAMP);
        // And the cut text is back in view, not the timeline far below.
        settle(&mut harness);
        let viewport = find(harness.root_id(), "conversation")
            .unwrap()
            .get_visual_rect_no_clip();
        let cut = find(harness.root_id(), "description-text")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(
            cut.y0 >= viewport.y0 && cut.y0 < viewport.y1,
            "the description at {cut:?} is out of {viewport:?}"
        );
        let more = more.get_visual_rect_no_clip();
        assert!(
            more.y0 >= viewport.y0 && more.y1 <= viewport.y1,
            "Show more at {more:?} is out of {viewport:?}"
        );

        state.conversation_find_open.set(true);
        settle(&mut harness);
        assert!(text(&harness) > 2.0 * crate::review::cards::DESCRIPTION_CLAMP);
        assert!(!shown(&harness, "description-more"));
        assert!(!shown(&harness, "description-footer"));
    }

    fn deliver_summary(app: AppState, item_id: &str, body: &str, fresh: bool) {
        app.apply(crate::backend::Event::DescriptionRewrite {
            item_id: item_id.into(),
            state: crate::backend::DescriptionRewrite::Ready {
                model: "gemini-4-neon".into(),
                effort: "medium".into(),
                body: body.into(),
                fresh,
            },
        });
    }

    fn start_summary(app: AppState) {
        app.apply(crate::backend::Event::DescriptionRewrite {
            item_id: "wt".into(),
            state: crate::backend::DescriptionRewrite::Running {
                model: "gemini-4-neon".into(),
                effort: "medium".into(),
            },
        });
    }

    #[test]
    fn the_description_actions_line_up_with_the_tabs_at_minimum_width() {
        let mut discussion = discussion();
        discussion.remote_id = Some(perch_core::RemoteId::new("PR_57"));
        let (mut harness, app, _) = app_harness_on(crate::backend::Backend::detached(), discussion);
        let narrow = crate::theme::SIDEBAR_WIDTH + crate::theme::MAIN_MIN_WIDTH;
        harness.set_size(narrow, 800.0);
        app.window_width.set(narrow);
        settle(&mut harness);

        let card = find(harness.root_id(), "card:description").unwrap();
        let rect = |name| find(card, name).unwrap().get_visual_rect_no_clip();
        let summary = rect("description-summary-tab");
        let over = rect("The description.").center();
        harness.pointer_move(over.x, over.y);
        settle(&mut harness);

        assert_eq!(rect("description-summary-tab"), summary);
        let react = rect("react-button");
        let more = rect("comment-more");
        assert!(summary.x1 <= react.x0 && react.x1 <= more.x0);
        assert!((more.x1 - rect("description-tabs").x1).abs() <= 4.0);
        for button in [react, more] {
            assert!(button.width() > 0.0);
            assert!((button.center().y - summary.center().y).abs() < 1.0);
        }
    }

    #[test]
    fn the_description_tabs_stay_in_place_while_a_summary_runs() {
        use floem::prelude::{Code, Modifiers, NamedKey};

        let (mut harness, app, _) = app_harness();
        let root = harness.root_id();
        let original = find(root, "description-original-tab").unwrap();
        let summary = find(root, "description-summary-tab").unwrap();
        let description = find(root, "The description.").unwrap();
        let before = summary.get_visual_rect_no_clip();
        assert!(find(original, "Description").is_some());
        assert!(find(summary, "Summary").is_some());
        assert!(original.get_visual_rect_no_clip().x1 <= before.x0);
        assert!(
            find(root, "description byline")
                .unwrap()
                .get_visual_rect_no_clip()
                .y1
                <= before.y0
        );
        assert!(before.height() > 0.0 && before.y1 <= description.get_visual_rect_no_clip().y0);
        assert!(find(summary, "working sparkles").is_none());
        click_on(&mut harness, summary);
        assert!(!app.summary_items.get_untracked().contains("wt"));

        start_summary(app);
        settle(&mut harness);
        let mark = find(summary, "working sparkles").expect("animated star in the Summary tab");
        assert!(harness.paint_and_get_order().contains(&mark));
        assert_eq!(summary.get_visual_rect_no_clip(), before);
        click_on(&mut harness, summary);
        assert!(!app.summary_items.get_untracked().contains("wt"));
        assert_eq!(find(root, "The description."), Some(description));

        deliver_summary(app, "wt", "A short summary.", true);
        settle(&mut harness);
        assert!(find(summary, "working sparkles").is_none());
        assert_eq!(summary.get_visual_rect_no_clip(), before);
        assert_eq!(find(root, "The description."), Some(description));
        assert!(find(root, "A short summary.").is_none());
        assert!(!shown(&harness, "description-summary-model"));

        click_on(&mut harness, original);
        assert_eq!(find(root, "The description."), Some(description));

        click_on(&mut harness, summary);
        assert!(find(root, "A short summary.").is_some());
        assert!(shown(&harness, "description-summary-model"));
        assert!(!shown(&harness, "description-more"));

        summary.request_focus();
        harness.rebuild();
        for (code, named, tab) in [
            (Code::ArrowLeft, NamedKey::ArrowLeft, original),
            (Code::ArrowRight, NamedKey::ArrowRight, summary),
        ] {
            harness.dispatch_event(key(code, named, Modifiers::empty(), false));
            settle(&mut harness);
            assert!(harness.is_focused(tab));
            assert_eq!(shown(&harness, "description-summary-model"), tab == summary);
            assert_eq!(
                app.summary_items.get_untracked().contains("wt"),
                tab == summary
            );
        }
    }

    #[test]
    fn code_references_link_in_both_description_and_summary_tabs() {
        use crate::backend::{Backend, Command};
        let (backend, mut commands) = Backend::recording();
        let mut discussion = discussion();
        discussion.body = "`CompactorStateWriter::new` (slatedb/src/config.rs)".into();
        let (mut harness, app, state) = app_harness_prepared(backend, discussion, |state| {
            state.tree.set(Arc::new(vec![
                perch_git::TreeEntry::new("slatedb/src/config.rs", false),
                perch_git::TreeEntry::new("slatedb/src/compactor_state_protocols.rs", false),
            ]));
            state.set_server_status(
                perch_lsp::ServerKind::RustAnalyzer,
                perch_lsp::Status::Ready,
            );
        });
        let mut asked_names = || {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter_map(|cmd| match cmd {
                    Command::Names { token, names } => Some((token, names)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let desc_links = |h: &mut HeadlessHarness| {
            let card = find(h.root_id(), "card:description").unwrap();
            crate::review::linked_text::shown_under(card)
                .into_iter()
                .flat_map(|id| crate::review::linked_text::links_on_first_line(h, id))
                .collect::<Vec<_>>()
        };

        // Plain-text file path in Description links immediately; symbol is sent to the backend.
        let asked = asked_names();
        assert_eq!(asked.len(), 1);
        let (token, names) = &asked[0];
        assert_eq!(names[0].key, "CompactorStateWriter::new");
        state.finish_names(
            *token,
            vec![(
                "CompactorStateWriter::new".into(),
                Some((
                    2,
                    Arc::new(vec![crate::review::code_refs::located(
                        "slatedb/src/compactor_state_protocols.rs",
                        132,
                        24,
                    )]),
                )),
            )],
        );
        settle(&mut harness);
        assert_eq!(
            desc_links(&mut harness).len(),
            2,
            "symbol and plain-text path both link in Description"
        );

        // Switch to Summary: both cached/new symbols and file paths link there too.
        deliver_summary(
            app,
            "wt",
            "`CompactorStateWriter::new` and `Admin::submit_compaction` in `slatedb/src/compactor_state_protocols.rs`",
            true,
        );
        settle(&mut harness);
        let summary_tab = find(harness.root_id(), "description-summary-tab").unwrap();
        click_on(&mut harness, summary_tab);
        settle(&mut harness);

        let asked = asked_names();
        assert_eq!(asked.len(), 1);
        let (token, names) = &asked[0];
        assert_eq!(names[0].key, "Admin::submit_compaction");
        state.finish_names(
            *token,
            vec![(
                "Admin::submit_compaction".into(),
                Some((
                    2,
                    Arc::new(vec![crate::review::code_refs::located(
                        "slatedb/src/admin.rs",
                        229,
                        17,
                    )]),
                )),
            )],
        );
        settle(&mut harness);
        assert_eq!(
            desc_links(&mut harness).len(),
            3,
            "both symbols and the file path link in Summary"
        );
    }

    fn summary_harness() -> (
        HeadlessHarness,
        AppState,
        impl FnMut() -> Vec<crate::backend::Command>,
    ) {
        use crate::backend::{Backend, Command};
        let (backend, mut commands) = Backend::recording();
        let (mut harness, app, _) = app_harness_on(backend, discussion());
        start_summary(app);
        settle(&mut harness);
        (harness, app, move || {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter(|c| {
                    matches!(
                        c,
                        Command::StopSummary { .. } | Command::RestartSummary { .. }
                    )
                })
                .collect()
        })
    }

    #[test]
    fn hovering_the_summary_icon_offers_stop_then_play_without_switching_tabs() {
        use crate::backend::{Command, DescriptionRewrite, Event};

        let (mut harness, app, mut actions) = summary_harness();
        let root = harness.root_id();
        let tab = find(root, "description-summary-tab").unwrap();
        let before = tab.get_visual_rect_no_clip();
        let sparkle = find(tab, "working sparkles")
            .unwrap()
            .get_visual_rect_no_clip();
        let over = sparkle.center();
        let hover = |harness: &mut HeadlessHarness| {
            harness.pointer_move(over.x, over.y);
            settle(harness);
        };

        hover(&mut harness);
        let stop = find(tab, "description-summary-stop").unwrap();
        assert_eq!(stop.get_visual_rect_no_clip(), sparkle);
        assert!(find(tab, "working sparkles").is_none());
        assert!(actions().is_empty());
        click_on(&mut harness, stop);
        assert!(
            matches!(actions().as_slice(), [Command::StopSummary { item_id }] if item_id == "wt")
        );
        app.apply(Event::DescriptionRewrite {
            item_id: "wt".into(),
            state: DescriptionRewrite::Stopped,
        });
        settle(&mut harness);
        assert!(!app.active_agent_items().contains("wt"));
        assert_eq!(tab.get_visual_rect_no_clip(), before);
        let label = find(tab, "Summary").unwrap();
        let away = label.get_visual_rect_no_clip().center();
        harness.pointer_move(away.x, away.y);
        click_on(&mut harness, label);
        assert!(actions().is_empty());
        assert!(find(tab, "working sparkles").is_none());
        assert!(find(tab, "description-summary-play").is_none());

        hover(&mut harness);
        let play = find(tab, "description-summary-play").unwrap();
        assert_eq!(play.get_visual_rect_no_clip(), sparkle);
        click_on(&mut harness, play);
        assert!(
            matches!(actions().as_slice(), [Command::RestartSummary { item_id }] if item_id == "wt")
        );
        start_summary(app);
        harness.pointer_move(5.0, 5.0);
        settle(&mut harness);
        assert!(find(tab, "working sparkles").is_some());
        assert!(shown(&harness, "The description."));
        assert!(!app.summary_items.get_untracked().contains("wt"));

        // Once ready the icon is part of the tab again.
        deliver_summary(app, "wt", "A short summary.", true);
        hover(&mut harness);
        harness.click(over.x, over.y);
        settle(&mut harness);
        assert!(actions().is_empty());
        assert!(shown(&harness, "A short summary."));
    }

    #[test]
    fn a_key_press_only_activates_the_summary_control_once() {
        use crate::backend::{Command, DescriptionRewrite, Event};
        use floem::prelude::{Code, Modifiers, NamedKey};

        let (mut harness, app, mut actions) = summary_harness();
        let button = find(harness.root_id(), "description-summary-control").unwrap();
        button.request_focus();
        settle(&mut harness);
        assert!(harness.is_focused(button));
        harness.dispatch_event(key(Code::Enter, NamedKey::Enter, Modifiers::empty(), false));
        app.apply(Event::DescriptionRewrite {
            item_id: "wt".into(),
            state: DescriptionRewrite::Stopped,
        });
        settle(&mut harness);
        harness.dispatch_event(key(Code::Enter, NamedKey::Enter, Modifiers::empty(), true));
        settle(&mut harness);
        assert!(matches!(
            actions().as_slice(),
            [Command::StopSummary { .. }]
        ));
    }

    #[test]
    fn a_failed_summary_stops_the_stars_and_leaves_both_tabs_in_place() {
        let (mut harness, app, _) = app_harness();
        let root = harness.root_id();
        start_summary(app);
        settle(&mut harness);
        let summary = find(root, "description-summary-tab").unwrap();
        assert!(find(summary, "working sparkles").is_some());

        app.apply(crate::backend::Event::DescriptionRewrite {
            item_id: "wt".into(),
            state: crate::backend::DescriptionRewrite::Failed {
                message: "No response".into(),
            },
        });
        settle(&mut harness);
        assert!(shown(&harness, "description-original-tab"));
        assert!(shown(&harness, "description-summary-tab"));
        assert!(find(summary, "working sparkles").is_none());
        click_on(&mut harness, summary);
        assert!(!app.summary_items.get_untracked().contains("wt"));
        assert!(shown(&harness, "The description."));
    }

    #[test]
    fn editing_keeps_both_tabs_visible_and_the_draft_in_place() {
        let mut discussion = discussion();
        discussion.remote_id = Some(perch_core::RemoteId::new("PR_57"));
        discussion.viewer_can_update = true;
        let (mut harness, app, state) =
            app_harness_on(crate::backend::Backend::detached(), discussion);
        let card = find(harness.root_id(), "card:description").unwrap();
        deliver_summary(app, "wt", "A short summary.", false);
        settle(&mut harness);
        crate::review::cards::more::pick(&mut harness, card, "Edit");
        assert!(shown(&harness, "description-original-tab"));
        assert!(shown(&harness, "description-summary-tab"));
        click_on(&mut harness, find(card, "description-summary-tab").unwrap());
        assert!(shown(&harness, "comment-editor"));
        assert_eq!(state.composer_draft.get(), "The description.");
        assert!(!app.summary_items.get_untracked().contains("wt"));
        state.close_composer();
        settle(&mut harness);
        click_on(&mut harness, find(card, "description-summary-tab").unwrap());
        assert!(shown(&harness, "A short summary."));
    }

    #[test]
    fn the_description_choice_is_remembered_separately_for_each_item() {
        let (mut harness, app, state) = app_harness();
        let root = harness.root_id();
        // Even identical descriptions belong to different items.
        let open = |harness: &mut HeadlessHarness, id: &str| {
            state
                .item
                .update(|item| Arc::make_mut(item.as_mut().unwrap()).id = id.into());
            settle(harness);
        };
        deliver_summary(app, "wt", "First summary.", false);
        deliver_summary(app, "other", "Second summary.", false);
        settle(&mut harness);
        assert!(find(root, "The description.").is_some());
        click_on(&mut harness, find(root, "description-summary-tab").unwrap());
        assert!(find(root, "First summary.").is_some());

        open(&mut harness, "other");
        assert!(find(root, "The description.").is_some());
        click_on(&mut harness, find(root, "description-summary-tab").unwrap());
        assert!(find(root, "Second summary.").is_some());

        open(&mut harness, "wt");
        assert!(find(root, "First summary.").is_some());
        click_on(
            &mut harness,
            find(root, "description-original-tab").unwrap(),
        );
        open(&mut harness, "other");
        assert!(find(root, "Second summary.").is_some());
        open(&mut harness, "wt");
        assert!(find(root, "The description.").is_some());
        assert!(!shown(&harness, "description-summary-model"));
    }

    #[test]
    fn a_saved_summary_opens_from_cache_but_a_new_run_does_not_switch_tabs() {
        use crate::backend::{Backend, Command, Event, SUMMARY_ITEMS_META_KEY};
        use crate::review::model::ItemTab;

        let (backend, mut commands) = Backend::recording();
        let (mut harness, app, _) = app_harness_on(backend, discussion());
        deliver_summary(app, "wt", "Cached summary.", false);
        settle(&mut harness);
        let summary = find(harness.root_id(), "description-summary-tab").unwrap();
        click_on(&mut harness, summary);
        let saved = std::iter::from_fn(|| commands.try_recv().ok())
            .find_map(|command| match command {
                Command::SetMeta { key, value } if key == SUMMARY_ITEMS_META_KEY => Some(value),
                _ => None,
            })
            .expect("the tab choice was saved");

        let (mut harness, app, state) = app_harness();
        let root = harness.root_id();
        app.apply(Event::Meta {
            key: SUMMARY_ITEMS_META_KEY.into(),
            value: Some(saved),
        });
        deliver_summary(app, "wt", "Cached summary.", false);
        settle(&mut harness);
        assert!(find(root, "Cached summary.").is_some());

        start_summary(app);
        settle(&mut harness);
        assert!(find(root, "The description.").is_some());
        deliver_summary(app, "wt", "New summary.", true);
        settle(&mut harness);
        assert!(find(root, "The description.").is_some());
        assert!(!shown(&harness, "description-summary-model"));

        // Waiting changed what was available, never the reader's last pick.
        state.show_tab(ItemTab::Code);
        settle(&mut harness);
        state.show_tab(ItemTab::Conversation);
        settle(&mut harness);
        assert!(find(root, "New summary.").is_some());
    }

    #[test]
    fn the_model_sits_opposite_show_more_and_show_less() {
        use floem::prelude::{Code, Modifiers, NamedKey};

        let (mut harness, app, _) = app_harness();
        deliver_summary(
            app,
            "wt",
            &"A paragraph of the summary.\n\n".repeat(20),
            false,
        );
        settle(&mut harness);
        let summary = find(harness.root_id(), "description-summary-tab").unwrap();
        click_on(&mut harness, summary);
        settle(&mut harness);
        let root = harness.root_id();
        let more = find(root, "description-more").unwrap();
        let model = find(root, "description-summary-model").unwrap();
        assert!(find(model, "Summarized by").is_some());
        assert!(find(model, "Neon 4").is_some());
        let body = find(root, "description-text").unwrap();
        for label in ["Show more", "Show less"] {
            assert!(find(more, label).is_some());
            let text = body.get_visual_rect_no_clip();
            let credit = model.get_visual_rect_no_clip();
            let button = more.get_visual_rect_no_clip();
            assert!((button.x0 - text.x0).abs() < 1.0);
            assert!(credit.y0 >= text.y1 && credit.x0 > button.x1);
            assert!((credit.x1 - text.x1).abs() < 1.0);
            assert!((credit.center().y - button.center().y).abs() < 1.0);
            if label == "Show more" {
                // One full key press should toggle the button exactly once.
                more.request_focus();
                harness.rebuild();
                for up in [false, true] {
                    harness.dispatch_event(key(
                        Code::Enter,
                        NamedKey::Enter,
                        Modifiers::empty(),
                        up,
                    ));
                }
                settle(&mut harness);
            }
        }
    }

    /// The page's end can be scrolled to, whatever wraps on it. Under a
    /// width cap taffy served the column's unwrapped height for the pass
    /// at the cap's width, and the oldest cards under long comments sat
    /// past the scroll's end.
    #[test]
    fn the_end_of_the_page_can_be_scrolled_into_view_when_its_text_and_rows_wrap() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let mut pr = pull();
        pr.labels = (0..40)
            .map(|i| perch_core::Label {
                name: format!("label-{i}"),
                color: "0e8a16".into(),
            })
            .collect();
        let now = at("2026-09-18T09:59:00Z");
        let mut item = Item::new(&"criccomini/perch".parse().unwrap(), now);
        item.id = "wt".into();
        item.subject = Some(ItemSubject::PullRequest(pr.clone()));
        state.item.set(Some(Arc::new(item)));
        state.ready.set(true);
        state.set_phase(crate::review::model::Phase::Ready);
        state.pull_request.set(Some(Arc::new(pr)));
        let mut discussion = discussion();
        for i in 0..3 {
            discussion.comments.push(IssueComment {
                remote_id: None,
                handle: None,
                reactions: Default::default(),
                id: 100 + i,
                user: "chris".into(),
                user_avatar_url: String::new(),
                body: "A sentence that runs on well past the column's width, ".repeat(12),
                created_at: at("2026-09-15T11:00:00Z"),
                updated_at: None,
                html_url: format!("https://github.com/criccomini/perch/pull/57#issuecomment-{i}"),
                viewer_can_delete: false,
                viewer_can_update: false,
            });
        }
        state.discussion.set(Some(Arc::new(discussion)));
        state.composer_autofocus.set(false);
        let backend = crate::backend::Backend::detached();
        let view = crate::ui::app_view(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        harness.rebuild();
        harness.paint();

        // The column is at its full width, and its comments wrap.
        let scroll = find(harness.root_id(), "conversation").unwrap();
        let column = find(harness.root_id(), "conversation column").unwrap();
        assert_eq!(
            harness.get_layout_rect(column).width(),
            crate::theme::CONVERSATION_WIDTH
        );

        // What the scroll thinks it holds is what the column is, with the
        // page's padding around it.
        let child = scroll.children()[0];
        assert_eq!(
            harness.get_layout_rect(child).height(),
            harness.get_layout_rect(column).height() + 2.0 * crate::theme::CONVERSATION_PADDING,
            "the scroll's content is not the column"
        );

        // And so the oldest card, at the column's end, can be reached.
        let viewport = scroll.get_visual_rect_no_clip();
        harness.scroll_down(viewport.center().x, viewport.center().y, 100_000.0);
        harness.rebuild();
        harness.paint();
        let end = column.get_visual_rect_no_clip();
        assert_eq!(
            end.y1,
            viewport.y1 - crate::theme::CONVERSATION_PADDING,
            "the column's end at {end:?} is not at the end of the scroll {viewport:?}"
        );
        let oldest = *card_views(&harness).last().unwrap();
        assert!(oldest.get_visual_rect_no_clip().y1 <= viewport.y1);
    }

    #[test]
    fn the_cards_are_newest_first_with_the_thread_between_the_merge_and_the_review() {
        let (harness, _, state) = app_harness();
        assert_eq!(state.tab.get(), crate::review::model::ItemTab::Conversation);
        assert_eq!(
            cards_in_order(&harness),
            [
                "card:description",
                "card:event",
                "card:thread",
                "card:review",
                "card:comment",
                "card:event"
            ]
        );
        let mut all = Vec::new();
        names(harness.root_id(), &mut all);
        let text = all.join("\n");
        for expected in [
            "Thanks",
            "approved",
            "Perch only",
            "You",
            "merged",
            "Label: \"src/manifest.rs\"",
            "Ask about this pull request",
        ] {
            assert!(text.contains(expected), "no {expected:?} on screen");
        }
        assert!(!shown(&harness, "Nothing here yet"));
    }

    /// What GitHub's timeline says was done is a line each, with the
    /// pieces the line is made of: a label in its own pill, a commit by
    /// its sha and subject, a review request by who it is of, and a
    /// reference by where it points. A commit is signed by the name git
    /// recorded, since it has no account behind it.
    ///
    /// Nothing on a line spills past it: the time at the end stays on
    /// screen however long the commit's subject is.
    #[test]
    fn what_github_says_was_done_is_a_line_each_with_its_own_pieces() {
        let mut discussion = discussion();
        let event = |kind, when: &str| PullEvent::new(kind, at(when), "rohan");
        discussion.events.extend([
            event(
                PullEventKind::Labeled {
                    label: perch_core::Label {
                        name: "needs work".into(),
                        color: "d73a4a".into(),
                    },
                },
                "2026-09-15T08:00:00Z",
            ),
            PullEvent::new(
                PullEventKind::Committed {
                    sha: "abc1234def5678".into(),
                    author: "Chris Riccomini".into(),
                    login: String::new(),
                    subject: "Fence the manifest ".repeat(12),
                },
                at("2026-09-15T09:00:00Z"),
                "",
            ),
            event(
                PullEventKind::ReviewRequested {
                    who: "chris".into(),
                },
                "2026-09-15T10:00:00Z",
            ),
            event(
                PullEventKind::CrossReferenced {
                    reference: perch_core::Reference {
                        repo: "slatedb/slatedb".parse().unwrap(),
                        number: 2098,
                        title: "Use remote_seq".into(),
                        pull: true,
                        html_url: "https://github.com/slatedb/slatedb/pull/2098".into(),
                    },
                },
                "2026-09-15T10:30:00Z",
            ),
        ]);
        let (mut harness, _, _) = app_harness_on(crate::backend::Backend::detached(), discussion);

        let mut all = Vec::new();
        names(harness.root_id(), &mut all);
        let text = all.join("\n");
        for expected in [
            "needs work",
            "abc1234",
            "Chris Riccomini",
            "requested a review from chris",
            "slatedb/slatedb#2098",
            "Use remote_seq",
        ] {
            assert!(text.contains(expected), "no {expected:?} on screen");
        }
        assert!(!text.contains("abc1234def5678"), "a sha is shown short");

        // The reference opens what it points at.
        let opened = crate::ui::widgets::opened;
        opened();
        let slug = find(harness.root_id(), "slatedb/slatedb#2098").unwrap();
        to_top(&mut harness, slug);
        let c = slug.get_visual_rect_no_clip().center();
        harness.click(c.x, c.y);
        assert_eq!(
            opened(),
            vec!["https://github.com/slatedb/slatedb/pull/2098".to_string()]
        );

        // Every line's pieces are inside the line: a subject too long
        // for the column is cut, and the time at the end stays on it.
        // The children's rects are the row's own coordinates.
        fn rows(id: floem::ViewId, out: &mut Vec<floem::ViewId>) {
            if id.debug_name().contains("card:event") {
                out.push(id);
            }
            for child in id.children() {
                rows(child, out);
            }
        }
        let mut found = Vec::new();
        rows(harness.root_id(), &mut found);
        assert_eq!(found.len(), 6, "opened, four of these, and merged");
        for row in found {
            let width = harness.get_layout_rect(row).width();
            let last = *row.children().last().unwrap();
            for child in row.children() {
                let rect = harness.get_layout_rect(child);
                assert!(
                    rect.x1 <= width + 0.5,
                    "{} runs past its line: {rect:?} in a row {width} wide",
                    child.debug_name()
                );
            }
            assert!(
                harness.get_layout_rect(last).width() > 0.0,
                "the time is off the end of {}",
                row.debug_name()
            );
        }
    }

    /// A commit's line links what it names: its author's page when GitHub
    /// tied the commit to an account, the commit itself, and a file its
    /// subject names. A commit the checkout has opens on Files by itself;
    /// one it lacks opens under the pull request on GitHub. A file opens
    /// on Files.
    #[test]
    fn a_commit_line_links_its_author_its_sha_and_the_file_it_names() {
        let (here, away) = ("a".repeat(40), "b".repeat(40));
        let mut discussion = discussion();
        let commit = |sha: &str, login: &str, subject: &str, when: &str| {
            PullEvent::new(
                PullEventKind::Committed {
                    sha: sha.into(),
                    author: "Chris".into(),
                    login: login.into(),
                    subject: subject.into(),
                },
                at(when),
                "",
            )
        };
        discussion.events.extend([
            commit(
                &here,
                "criccomini",
                "Fence the manifest",
                "2026-09-15T09:00:00Z",
            ),
            commit(&away, "", "Update src/manifest.rs", "2026-09-15T10:00:00Z"),
        ]);
        let (backend, mut commands) = crate::backend::Backend::recording();
        let checked_out = here.clone();
        let (mut harness, _, state) = app_harness_prepared(backend, discussion, move |state| {
            state.commits.set(Arc::new(vec![perch_git::Commit {
                sha: checked_out,
                subject: "Fence the manifest".into(),
                body: String::new(),
                author: "Chris".into(),
                authored_at: at("2026-09-15T09:00:00Z"),
            }]));
            state.tree.set(Arc::new(vec![perch_git::TreeEntry::new(
                "src/manifest.rs",
                false,
            )]));
        });
        let opened = crate::ui::widgets::opened;
        opened();
        let click = |harness: &mut HeadlessHarness, needle: &str| {
            let line = on_event_line(harness.root_id(), needle).0;
            to_top(harness, line);
            let at = on_event_line(harness.root_id(), needle).1.center();
            harness.click(at.x, at.y);
        };

        // The account's login, not git's name, as every other line names
        // someone; a commit with no account is signed by git's name, which
        // leads nowhere.
        click(&mut harness, "criccomini");
        assert_eq!(opened(), ["https://github.com/criccomini"]);
        click(&mut harness, "Chris");
        assert!(opened().is_empty(), "git's name led somewhere");

        // The line is one text: a drag from the subject back over the sha
        // takes both, to copy, and opens nothing.
        let line = on_event_line(harness.root_id(), "Fence").0;
        to_top(&mut harness, line);
        let (line, subject) = on_event_line(harness.root_id(), "Fence");
        let (other, sha) = on_event_line(harness.root_id(), "aaaaaaa");
        assert_eq!(line, other, "the sha and the subject are one text");
        let y = subject.center().y;
        harness.pointer_down(subject.x1 - 1.0, y);
        harness.pointer_move(subject.x0, y);
        harness.pointer_move(sha.x0 + 1.0, y);
        harness.pointer_up(sha.x0 + 1.0, y);
        assert!(opened().is_empty(), "a drag is not a click");
        assert_eq!(copy(&mut harness), ["aaaaaaa Fence"]);

        click(&mut harness, "bbbbbbb");
        assert_eq!(
            opened(),
            vec![format!(
                "https://github.com/criccomini/perch/pull/57/commits/{away}"
            )]
        );

        while commands.try_recv().is_ok() {}
        click(&mut harness, "aaaaaaa");
        assert!(opened().is_empty(), "the checkout has it");
        assert!(matches!(
            commands.try_recv(),
            Ok(crate::backend::Command::SetScope { item_id, scope: perch_git::Scope::Commit { sha }, .. })
                if item_id == "wt" && sha == here
        ));
        assert_eq!(state.tab.get_untracked(), crate::review::ItemTab::Code);

        state.show_tab(crate::review::ItemTab::Conversation);
        harness.rebuild();
        harness.paint();
        click(&mut harness, "src/manifest.rs");
        assert_eq!(state.tab.get_untracked(), crate::review::ItemTab::Code);
        harness.rebuild();
        assert_eq!(
            state.active.get_untracked().as_deref(),
            Some("src/manifest.rs"),
            "Files took it"
        );
        assert!(opened().is_empty());
    }

    /// A name on a card is a link to its page on GitHub: the author of a
    /// comment, and who opened the pull request on its event line. The
    /// reader's own thread says "You" until GitHub has said who they are,
    /// and "You" is no link, in look or in deed.
    #[test]
    fn a_name_on_a_card_is_a_link_to_its_page_on_github() {
        use crate::theme;
        use floem::peniko::Color;
        use floem::style::{BorderBottomColor, Cursor, CursorStyle};
        let (mut harness, app, _) = app_harness();
        let opened = crate::ui::widgets::opened;
        opened();
        // The name label under a card, and the click that reaches it. The
        // lookup is scoped to the card: chris also reviewed, so the strip
        // under the header names them first, and rohan wrote the
        // description as well as opening.
        let name_in = |card: floem::ViewId, name: &str| {
            find(card, &format!("name label - Label: {name:?}"))
                .unwrap_or_else(|| panic!("no name {name:?} on {}", card.debug_name()))
        };
        let click = |harness: &mut HeadlessHarness, id: floem::ViewId| {
            let c = id.get_visual_rect_no_clip().center();
            assert_eq!(
                harness.element_id_at(c.x, c.y).map(|e| e.owning_id()),
                Some(id),
                "{} is not under the pointer at {c:?}",
                id.debug_name()
            );
            harness.click(c.x, c.y);
        };
        let root = harness.root_id();
        let comment = find(root, "card:comment").unwrap();
        to_top(&mut harness, comment);
        click(&mut harness, name_in(comment, "chris"));
        assert_eq!(opened(), vec!["https://github.com/chris".to_string()]);
        to_top(&mut harness, on_event_line(root, "rohan").0);
        let rohan = on_event_line(root, "rohan").1.center();
        harness.click(rohan.x, rohan.y);
        assert_eq!(opened(), vec!["https://github.com/rohan".to_string()]);

        // The reader: "You" has no underline and no pointer, and leads
        // nowhere; once GitHub has named them, the same label is a link.
        let thread = find(root, "card:thread").unwrap();
        let you = name_in(thread, "You");
        // The summary over the cards puts the thread under the fold.
        you.scroll_to(None);
        harness.rebuild();
        harness.paint();
        let c = you.get_visual_rect_no_clip().center();
        harness.pointer_move(c.x, c.y);
        harness.recompute_styles();
        let plain = harness.get_computed_style(you);
        assert_eq!(
            plain.get(BorderBottomColor),
            Some(Color::TRANSPARENT.into())
        );
        assert_ne!(plain.get(Cursor), Some(CursorStyle::Pointer));
        click(&mut harness, you);
        assert_eq!(opened(), Vec::<String>::new(), "You led somewhere");
        app.viewer.set(Some(("me".into(), String::new())));
        harness.rebuild();
        harness.paint();
        let me = name_in(thread, "me");
        assert_eq!(me, you, "the label was rebuilt rather than reworded");
        harness.pointer_move(c.x, c.y);
        harness.recompute_styles();
        let linked = harness.get_computed_style(me);
        assert_eq!(
            linked.get(BorderBottomColor),
            Some(theme::fg_muted().into())
        );
        assert_eq!(linked.get(Cursor), Some(CursorStyle::Pointer));
        click(&mut harness, me);
        assert_eq!(opened(), vec!["https://github.com/me".to_string()]);
    }

    /// The Opened line names the pull request's number after "opened",
    /// and the number opens it on github.com.
    #[test]
    fn the_opened_line_links_the_pull_requests_number() {
        let (mut harness, ..) = app_harness();
        let opened = crate::ui::widgets::opened;
        opened();
        // The opening is the oldest card, at the page's end.
        let line = on_event_line(harness.root_id(), "#57").0;
        to_top(&mut harness, line);
        let (line, number) = on_event_line(harness.root_id(), "#57");
        assert_eq!(
            crate::review::linked_text::with_text(line, str::to_string).as_deref(),
            Some("rohan opened #57")
        );
        let c = number.center();
        harness.click(c.x, c.y);
        assert_eq!(opened(), ["https://github.com/criccomini/perch/pull/57"]);
    }

    /// Code a comment names is a link to it in Files. A path and a line in
    /// a code span leaves Conversation for Files at a click and lands on
    /// the line once the file is in; a name in a code span is asked about,
    /// and the path is not.
    #[test]
    fn a_path_a_comment_names_opens_on_files_at_its_line() {
        use crate::backend::Command;
        use crate::review::model::ItemTab;
        let (backend, mut commands) = crate::backend::Backend::recording();
        let mut discussion = discussion();
        discussion.comments[0].body = "See `manifest.rs:2` and `Manifest`.".into();
        let (mut harness, _, state) = app_harness_prepared(backend, discussion, |state| {
            state.tree.set(Arc::new(vec![
                perch_git::TreeEntry::new("src", true),
                perch_git::TreeEntry::new("src/manifest.rs", false),
            ]));
            state.set_server_status(
                perch_lsp::ServerKind::RustAnalyzer,
                perch_lsp::Status::Ready,
            );
        });
        let mut asked = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let Command::Names { names, .. } = command {
                asked.extend(names.into_iter().map(|n| n.key));
            }
        }
        assert_eq!(asked, vec!["Manifest".to_string()]);

        let comment = find(harness.root_id(), "card:comment").unwrap();
        to_top(&mut harness, comment);
        let text = find(comment, "LinkedText").unwrap();
        let links = crate::review::linked_text::links_on_first_line(&mut harness, text);
        assert_eq!(
            links.len(),
            1,
            "the path, and not the name no one has answered: {links:?}"
        );
        harness.click(links[0].x, links[0].y);
        harness.rebuild();
        harness.paint();
        assert_eq!(state.tab.get(), ItemTab::Code);
        assert_eq!(state.active.get().as_deref(), Some("src/manifest.rs"));
        // On its way already, for the thread's lines on Conversation.
        assert!(state.is_loading("src/manifest.rs"));

        let file = crate::backend::build_loaded_file(
            "src/manifest.rs".into(),
            "fn a() {}\nfn b() {}\nfn c() {}\n".into(),
            "fn a() {}\nfn old() {}\nfn c() {}\n".into(),
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            String::new(),
        );
        state.finish_load("src/manifest.rs", Arc::new(file));
        harness.rebuild();
        harness.paint();
        assert_eq!(state.jump_to_line.get(), None, "the editor took the jump");
        assert_eq!(
            state.last_position.get(),
            Some((1, 0)),
            "the caret is on line 2"
        );
    }

    /// One of GitHub's review threads is a thread card at its first
    /// comment's time, opening with where it was left rather than "You
    /// asked": each comment carries its own byline, the reply under the
    /// comment it answers, and no Local chip. Quote reply on a comment
    /// opens the composer under the thread itself, quoting the comment.
    #[test]
    fn a_github_thread_is_a_thread_card_whose_quote_reply_opens_under_it() {
        let (mut harness, _, state) = app_harness();
        let mut open = pull();
        open.state = "open".into();
        open.merged = false;
        state.pull_request.set(Some(Arc::new(open)));
        // Named as a read names them.
        let mut discussion = discussion();
        for comment in &mut discussion.review_comments {
            comment.remote_id = Some(perch_core::RemoteId::new(format!("gh:rc:{}", comment.id)));
        }
        let mut github =
            perch_core::comments::project_review_threads(&discussion, "wt", "h", |_, _| None);
        assert_eq!(github.len(), 1);
        let github = github.remove(0);
        let row_id =
            perch_core::comments::remote_row_id("wt", &perch_core::RemoteId::new("gh:rc:31"));
        assert_eq!(github.id, row_id);
        state.set_comment_threads(Arc::new(vec![thread(), github]));
        harness.rebuild();
        harness.paint();
        assert_eq!(
            cards_in_order(&harness),
            [
                "card:description",
                "card:event",
                "card:thread",
                "card:review",
                "card:thread",
                "card:comment",
                "card:event"
            ],
            "GitHub's thread at its comment's time, under the review it was left in"
        );
        let root = harness.root_id();
        let card = *all_named(root, "card:thread").last().unwrap();
        let mut all = Vec::new();
        names(card, &mut all);
        let text = all.join("\n");
        assert!(
            text.contains("thread-path - Label: \"src/manifest.rs\""),
            "the header names the file: {text}"
        );
        assert_eq!(
            text.matches("name label - Label: \"chris\"").count(),
            2,
            "a byline a comment"
        );
        assert!(
            !text.contains("Label: \"Local\""),
            "GitHub's thread is not marked Local"
        );
        assert!(!text.contains("Label: \"You\""), "nobody here asked");
        assert!(
            text.contains("[\"epoch\"]") && text.contains("[\"the reply\"]"),
            "{text}"
        );
        let bylines: Vec<_> = all
            .iter()
            .enumerate()
            .filter(|(_, n)| n.contains("name label - Label: \"chris\""))
            .map(|(i, _)| i)
            .collect();
        let reply_after_root = all[bylines[0]..bylines[1]]
            .iter()
            .any(|n| n.contains("[\"epoch\"]"));
        assert!(
            reply_after_root,
            "the reply's byline comes after the comment"
        );

        // The card is under the fold; bring it up and hover it for Quote Reply.
        card.scroll_to(None);
        harness.rebuild();
        harness.paint();
        let c = card.get_visual_rect_no_clip().center();
        harness.pointer_move(c.x, c.y);
        harness.rebuild();
        harness.paint();
        crate::review::cards::more::pick(&mut harness, card, "Quote Reply");
        let composer = state.composer.get().expect("the composer opened");
        assert_eq!(composer.thread_id.as_deref(), Some(row_id.as_str()));
        assert_eq!(
            composer.anchor.as_ref().map(|a| a.label()),
            Some("src/manifest.rs:41".to_string())
        );
        assert_eq!(
            state.composer_draft.get(),
            "> epoch\n\n",
            "the comment is quoted"
        );
        assert!(
            find(card, "composer-box").is_some(),
            "the follow-up composer is inside the GitHub thread's card"
        );
    }

    /// Quote reply on a comment opens the composer over the timeline,
    /// bound for GitHub, with the comment quoted and room under
    /// it; Quote reply on the review then quotes it under what the reader
    /// typed, rather than throwing that away.
    #[test]
    fn quote_reply_quotes_a_card_into_the_composer_for_github() {
        let (mut harness, _, state) = app_harness();
        let quote = |harness: &mut HeadlessHarness, card: &str| {
            let card = find(harness.root_id(), card).unwrap();
            crate::review::cards::more::pick(harness, card, "Quote Reply");
        };

        quote(&mut harness, "card:comment");
        let composer = state.composer.get().expect("the composer opened");
        assert_eq!(
            (composer.thread_id, composer.anchor),
            (None, None),
            "over the timeline"
        );
        assert!(composer.destination.is_github());
        assert_eq!(state.composer_draft.get(), "> Thanks\n\n");
        let foot = find(harness.root_id(), "composer").unwrap();
        assert!(
            find(foot, "composer-box").is_some(),
            "the box is open over the timeline"
        );

        state
            .composer_draft
            .set("> Thanks\n\nYou're welcome.".into());
        quote(&mut harness, "card:review");
        assert_eq!(
            state.composer_draft.get(),
            "> Thanks\n\nYou're welcome.\n\n> Looks right.\n\n"
        );
    }

    /// Delete on a comment the reader may delete asks first, under the
    /// comment; Cancel leaves it. Delete then takes the comment out at
    /// once, puts a line in the timeline saying who deleted whose, and
    /// asks the backend. A card GitHub did not say the reader may delete
    /// offers no Delete.
    #[test]
    fn delete_asks_then_leaves_a_line_where_the_comment_was() {
        let (backend, mut commands) = crate::backend::Backend::recording();
        let mut discussion = discussion();
        discussion.comments[0].remote_id = Some(perch_core::RemoteId::new("IC_1"));
        discussion.comments[0].user = "kvnloo".into();
        discussion.comments[0].viewer_can_delete = true;
        let (mut harness, app, state) = app_harness_on(backend, discussion);
        app.viewer.set(Some(("criccomini".into(), String::new())));
        let root = harness.root_id();
        let comment = find(root, "card:comment").unwrap();
        to_top(&mut harness, comment);
        crate::review::cards::more::pick(&mut harness, comment, "Delete\u{2026}");
        assert_eq!(state.confirm_comment.get().as_deref(), Some("IC_1"));
        assert!(shown(&harness, "delete-comment-confirmation"));
        let cancel = find(comment, "cancel-delete-comment").unwrap();
        click_on(&mut harness, cancel);
        assert_eq!(state.confirm_comment.get(), None);
        assert!(!shown(&harness, "delete-comment-confirmation"));

        while commands.try_recv().is_ok() {}
        let comment = find(harness.root_id(), "card:comment").unwrap();
        crate::review::cards::more::pick(&mut harness, comment, "Delete\u{2026}");
        let delete = find(comment, "confirm-delete-comment").unwrap();
        click_on(&mut harness, delete);
        assert!(matches!(
            commands.try_recv(),
            Ok(crate::backend::Command::DeleteRemoteComment { item_id, target, place: perch_core::CommentPlace::Conversation })
                if item_id == "wt" && target.as_str() == "IC_1"
        ));
        let root = harness.root_id();
        assert!(find(root, "card:comment").is_none(), "the comment is gone");
        let mut all = Vec::new();
        names(root, &mut all);
        assert!(
            all.iter()
                .any(|n| n.contains("deleted a comment from kvnloo")),
            "the timeline says who deleted whose"
        );

        let review = find(root, "card:review").unwrap();
        let rows = crate::review::cards::more::rows(&mut harness, review);
        assert!(
            !rows.is_empty() && !rows.iter().any(|r| r.starts_with("Delete")),
            "a review is not deleted from here: {rows:?}"
        );
    }

    /// Edit on a comment the reader may edit opens the composer in the
    /// card, its words in it, the composer over the timeline keeping the
    /// box that asks; Update comment shows the new words at once and asks
    /// the backend. A card GitHub did not say the reader may edit offers
    /// no Edit.
    #[test]
    fn edit_opens_the_composer_in_the_card_and_updates_the_comment() {
        use crate::review::model::Destination;
        let (backend, mut commands) = crate::backend::Backend::recording();
        let mut discussion = discussion();
        discussion.comments[0].remote_id = Some(perch_core::RemoteId::new("IC_1"));
        discussion.comments[0].viewer_can_update = true;
        let (mut harness, _, state) = app_harness_on(backend, discussion);
        let comment = find(harness.root_id(), "card:comment").unwrap();
        comment.scroll_to(None);
        harness.rebuild();
        harness.paint();
        crate::review::cards::more::pick(&mut harness, comment, "Edit");
        let composer = state.composer.get().expect("Edit opened the composer");
        assert_eq!(composer.editing.as_deref(), Some("IC_1"));
        assert_eq!(composer.thread_id, None);
        assert_eq!(composer.destination, Destination::GitHub);
        assert_eq!(state.composer_draft.get(), "Thanks");
        let comment = find(harness.root_id(), "card:comment").unwrap();
        let editor = find(comment, "comment-editor").expect("the card holds the editor");
        assert!(harness.get_layout_rect(editor).height() > 0.0);
        assert!(find(editor, "Label: \"Update comment\"").is_some());
        assert!(
            find(editor, "composer-destination").is_none(),
            "it goes nowhere else"
        );
        let mut all = Vec::new();
        names(harness.root_id(), &mut all);
        let boxes = all.iter().filter(|n| n.contains("composer-box")).count();
        assert_eq!(
            boxes, 1,
            "the card's alone; the page's composer keeps the box that asks"
        );

        // Opened again with other words, as the reader would type them.
        while commands.try_recv().is_ok() {}
        state.open_composer_with(
            None,
            None,
            "Thanks a lot".into(),
            Destination::GitHub,
            Some("IC_1".into()),
        );
        harness.rebuild();
        harness.paint();
        let comment = find(harness.root_id(), "card:comment").unwrap();
        let send = find(comment, "composer-send").expect("Update comment");
        click_on(&mut harness, send);
        assert!(matches!(
            commands.try_recv(),
            Ok(crate::backend::Command::UpdateRemoteComment { item_id, target, place: perch_core::CommentPlace::Conversation, body })
                if item_id == "wt" && target.as_str() == "IC_1" && body == "Thanks a lot"
        ));
        assert!(state.composer.get().is_none(), "the edit closed");
        let kept = state.discussion.get().unwrap();
        assert_eq!(
            kept.comments[0].body, "Thanks a lot",
            "shown before GitHub answers"
        );
        let comment = find(harness.root_id(), "card:comment").unwrap();
        assert!(!shown(&harness, "comment-editor"));
        let mut all = Vec::new();
        names(comment, &mut all);
        assert!(
            all.iter().any(|n| n.contains("Thanks a lot")),
            "the card shows the new words"
        );

        let review = find(harness.root_id(), "card:review").unwrap();
        let rows = crate::review::cards::more::rows(&mut harness, review);
        assert!(
            !rows.is_empty() && !rows.contains(&"Edit".to_string()),
            "not without GitHub's say so: {rows:?}"
        );
    }

    #[test]
    fn closing_a_focused_comment_editor_removes_the_whole_suggestion_menu() {
        use crate::review::model::Destination;

        let mut discussion = discussion();
        discussion.comments[0].remote_id = Some(perch_core::RemoteId::new("IC_1"));
        discussion.comments[0].viewer_can_update = true;
        let (mut harness, _, state) =
            app_harness_on(crate::backend::Backend::detached(), discussion);
        state.composer_autofocus.set(true);
        state.mentions.install_references(
            false,
            "2330".into(),
            vec![perch_core::IssueReference {
                number: 2330,
                title: "Related change".into(),
                state: perch_core::SubjectState::PrOpen,
            }],
        );
        state.open_composer_with(
            None,
            None,
            "See #2330".into(),
            Destination::GitHub,
            Some("IC_1".into()),
        );
        settle(&mut harness);
        assert!(shown(&harness, "mention-row:#2330"));

        // The editor goes away without first losing focus.
        state.close_composer();
        settle(&mut harness);
        assert!(state.mentions.shown.get().is_none());
        assert!(!shown(&harness, "mentions"), "the empty menu stayed up");

        // The next editor can still show and dismiss the same suggestions.
        state.open_composer_with(None, None, "#2330".into(), Destination::GitHub, None);
        settle(&mut harness);
        assert!(shown(&harness, "mention-row:#2330"));
        harness.dispatch_event(escape());
        settle(&mut harness);
        assert!(!shown(&harness, "mentions"));
        assert!(state.composer.get().is_some());
    }

    /// The description and a review's summary, which GitHub says the
    /// reader may edit, are edited in their cards as a comment is, each
    /// by its own place; neither offers Edit without GitHub's say so.
    #[test]
    fn the_description_and_a_review_summary_are_edited_in_their_cards() {
        use crate::review::model::Destination;
        use perch_core::CommentPlace;
        let (backend, mut commands) = crate::backend::Backend::recording();
        let mut discussion = discussion();
        discussion.remote_id = Some(perch_core::RemoteId::new("PR_57"));
        discussion.viewer_can_update = true;
        discussion.reviews[0].remote_id = Some(perch_core::RemoteId::new("PRR_9"));
        discussion.reviews[0].viewer_can_update = true;
        let (mut harness, _, state) = app_harness_on(backend, discussion);

        let cases = [
            (
                "card:description",
                "PR_57",
                "The description.",
                CommentPlace::PullRequestBody,
            ),
            ("card:review", "PRR_9", "Looks right.", CommentPlace::Review),
        ];
        for (name, id, was, place) in cases {
            let card = find(harness.root_id(), name).unwrap();
            card.scroll_to(None);
            harness.rebuild();
            harness.paint();
            crate::review::cards::more::pick(&mut harness, card, "Edit");
            let composer = state
                .composer
                .get()
                .unwrap_or_else(|| panic!("{name}: no composer"));
            assert_eq!(composer.editing.as_deref(), Some(id), "{name}");
            assert_eq!(state.composer_draft.get(), was, "{name}");
            let card = find(harness.root_id(), name).unwrap();
            let editor = find(card, "comment-editor").expect("the card holds the editor");
            assert!(harness.get_layout_rect(editor).height() > 0.0, "{name}");
            assert!(
                find(editor, "Label: \"Update comment\"").is_some(),
                "{name}"
            );

            while commands.try_recv().is_ok() {}
            let words = format!("{was} Edited.");
            state.open_composer_with(
                None,
                None,
                words.clone(),
                Destination::GitHub,
                Some(id.into()),
            );
            harness.rebuild();
            harness.paint();
            let card = find(harness.root_id(), name).unwrap();
            click_on(
                &mut harness,
                find(card, "composer-send").expect("Update comment"),
            );
            match commands.try_recv() {
                Ok(crate::backend::Command::UpdateRemoteComment {
                    item_id,
                    target,
                    place: asked,
                    body,
                }) => {
                    assert_eq!(
                        (item_id.as_str(), target.as_str(), asked),
                        ("wt", id, place),
                        "{name}"
                    );
                    assert_eq!(body, words, "{name}");
                }
                other => panic!("{name}: the edit was not asked for: {other:?}"),
            }
            assert!(state.composer.get().is_none(), "{name}: the edit closed");
            let card = find(harness.root_id(), name).unwrap();
            let mut all = Vec::new();
            names(card, &mut all);
            assert!(
                all.iter().any(|n| n.contains("Edited.")),
                "{name}: shows the new words"
            );
        }
        let kept = state.discussion.get().unwrap();
        assert_eq!(kept.body, "The description. Edited.");
        assert_eq!(kept.reviews[0].body, "Looks right. Edited.");

        // Without GitHub's say so, neither offers Edit.
        state.discussion.update(|d| {
            let d = Arc::make_mut(d.as_mut().unwrap());
            d.viewer_can_update = false;
            d.reviews[0].viewer_can_update = false;
        });
        harness.rebuild();
        harness.paint();
        for name in ["card:description", "card:review"] {
            let card = find(harness.root_id(), name).unwrap();
            card.scroll_to(None);
            harness.rebuild();
            harness.paint();
            let rows = crate::review::cards::more::rows(&mut harness, card);
            assert!(!rows.contains(&"Edit".to_string()), "{name}: {rows:?}");
        }
    }

    /// A description may be emptied. It and a comment keep the whitespace
    /// they open with, an indented code block's, losing only what trails.
    /// A review's summary emptied is not sent, as a comment's is not.
    #[test]
    fn an_edited_description_may_be_empty_and_keeps_its_leading_whitespace() {
        use crate::review::model::Destination;
        use perch_core::CommentPlace;
        let (backend, mut commands) = crate::backend::Backend::recording();
        let mut discussion = discussion();
        discussion.remote_id = Some(perch_core::RemoteId::new("PR_57"));
        discussion.viewer_can_update = true;
        discussion.comments[0].remote_id = Some(perch_core::RemoteId::new("IC_1"));
        discussion.comments[0].viewer_can_update = true;
        discussion.reviews[0].remote_id = Some(perch_core::RemoteId::new("PRR_9"));
        discussion.reviews[0].viewer_can_update = true;
        let (mut harness, _, state) = app_harness_on(backend, discussion);
        let mut update = |harness: &mut HeadlessHarness, name: &str, id: &str, words: &str| {
            while commands.try_recv().is_ok() {}
            state.open_composer_with(
                None,
                None,
                words.into(),
                Destination::GitHub,
                Some(id.into()),
            );
            harness.rebuild();
            harness.paint();
            let card = find(harness.root_id(), name).unwrap();
            card.scroll_to(None);
            harness.rebuild();
            harness.paint();
            click_on(
                harness,
                find(card, "composer-send").expect("Update comment"),
            );
            match commands.try_recv() {
                Ok(crate::backend::Command::UpdateRemoteComment {
                    target,
                    place,
                    body,
                    ..
                }) => {
                    assert_eq!(target.as_str(), id);
                    Some((place, body))
                }
                _ => None,
            }
        };

        let cases = [
            ("", ""),
            (" \n\n", ""),
            (
                "    let x = 1;\n\nThe description.\n\n",
                "    let x = 1;\n\nThe description.",
            ),
        ];
        for (words, sent) in cases {
            let asked = update(&mut harness, "card:description", "PR_57", words);
            assert_eq!(
                asked,
                Some((CommentPlace::PullRequestBody, sent.to_string())),
                "{words:?}"
            );
            assert!(state.composer.get().is_none(), "{words:?}: the edit closed");
            assert_eq!(
                state.discussion.get().unwrap().body,
                sent,
                "{words:?}: shown at once"
            );
        }
        update(&mut harness, "card:description", "PR_57", "");
        let card = find(harness.root_id(), "card:description").unwrap();
        assert!(
            find(card, "No description.").is_some(),
            "an emptied description says so"
        );

        let words = "    let y = 2;\n\nThis panics.\n";
        let asked = update(&mut harness, "card:comment", "IC_1", words);
        let sent = "    let y = 2;\n\nThis panics.";
        assert_eq!(
            asked,
            Some((CommentPlace::Conversation, sent.to_string())),
            "a comment too"
        );
        assert_eq!(state.discussion.get().unwrap().comments[0].body, sent);

        let asked = update(&mut harness, "card:review", "PRR_9", "  ");
        assert_eq!(asked, None, "a summary needs words");
        assert!(state.composer.get().is_some(), "the edit stays open");
        assert_eq!(
            state.discussion.get().unwrap().reviews[0].body,
            "Looks right."
        );
    }

    /// An emptied edit of the description asks for a description, not
    /// about the pull request: Update comment sends it empty. A comment's
    /// and a review summary's ask for what goes in them.
    #[test]
    fn an_emptied_edit_says_what_goes_in_it() {
        use crate::review::model::Destination;
        let mut discussion = discussion();
        discussion.remote_id = Some(perch_core::RemoteId::new("PR_57"));
        discussion.viewer_can_update = true;
        discussion.comments[0].remote_id = Some(perch_core::RemoteId::new("IC_1"));
        discussion.comments[0].viewer_can_update = true;
        discussion.reviews[0].remote_id = Some(perch_core::RemoteId::new("PRR_9"));
        discussion.reviews[0].viewer_can_update = true;
        let (mut harness, _, state) =
            app_harness_on(crate::backend::Backend::detached(), discussion);
        let cases = [
            ("card:description", "PR_57", "add-a-description…"),
            ("card:comment", "IC_1", "leave-a-comment…"),
            ("card:review", "PRR_9", "leave-a-review…"),
        ];
        for (name, id, placeholder) in cases {
            state.open_composer_with(
                None,
                None,
                String::new(),
                Destination::GitHub,
                Some(id.into()),
            );
            harness.rebuild();
            harness.paint();
            let card = find(harness.root_id(), name).unwrap();
            let editor = find(card, "comment-editor").expect("the card holds the editor");
            let mut all = Vec::new();
            names(editor, &mut all);
            let shown: Vec<_> = all
                .iter()
                .filter(|n| n.contains("composer-placeholder:"))
                .collect();
            let wanted = format!("composer-placeholder:{placeholder}");
            assert!(
                shown.len() == 1 && shown[0].contains(&wanted),
                "{name}: {shown:?}"
            );
        }
    }

    /// A comment GitHub did not say the reader may edit has no Edit.
    #[test]
    fn a_comment_the_reader_may_not_edit_offers_no_edit() {
        let mut discussion = discussion();
        discussion.comments[0].remote_id = Some(perch_core::RemoteId::new("IC_1"));
        let (mut harness, _, _) = app_harness_on(crate::backend::Backend::detached(), discussion);
        let comment = find(harness.root_id(), "card:comment").unwrap();
        comment.scroll_to(None);
        harness.rebuild();
        harness.paint();
        let c = comment.get_visual_rect_no_clip().center();
        harness.pointer_move(c.x, c.y);
        harness.rebuild();
        harness.paint();
        assert_eq!(
            crate::review::cards::more::rows(&mut harness, comment),
            ["Quote Reply", "Copy Link", "Open on GitHub"]
        );
    }

    /// Scroll to a card and find the linked text that reads `text`.
    fn leaf_of(harness: &mut HeadlessHarness, card: floem::ViewId, text: &str) -> floem::ViewId {
        use crate::review::linked_text::{shown_under, with_text};
        card.scroll_to(None);
        harness.rebuild();
        harness.paint();
        shown_under(card)
            .into_iter()
            .find(|id| with_text(*id, |t| t == text).unwrap_or(false))
            .unwrap_or_else(|| panic!("no text reading {text:?}"))
    }

    /// Double-click the first word of the linked text under `card` that
    /// reads `text`, selecting it.
    fn select_first_word(harness: &mut HeadlessHarness, card: floem::ViewId, text: &str) {
        let rect = leaf_of(harness, card, text).get_visual_rect_no_clip();
        harness.double_click(rect.x0 + 3.0, rect.y0 + 8.0);
        harness.rebuild();
        harness.paint();
    }

    #[test]
    fn selecting_a_passage_offers_quote_reply_above_the_highlight() {
        use crate::review::linked_text::{range_rect, selected_under};

        let mut discussion = discussion();
        let body = "Thanks for fixing the manifest before the next release.";
        discussion.comments[0].body = body.into();
        let (mut harness, _, state) =
            app_harness_on(crate::backend::Backend::detached(), discussion);
        let root = harness.root_id();
        let comment = find(root, "card:comment").unwrap();
        let leaf = leaf_of(&mut harness, comment, body);
        let words = "fixing the manifest";
        let start = body.find(words).unwrap();
        let rect = range_rect(leaf, start..start + words.len()).unwrap()
            + leaf.get_visual_rect_no_clip().origin().to_vec2();
        let y = rect.center().y;
        let button = || find(root, "selection-quote-reply");
        harness.pointer_down(rect.x0 + 1.0, y);
        harness.pointer_move(rect.x1 - 1.0, y);
        assert!(button().is_none());
        harness.pointer_up(rect.x1 - 1.0, y);
        harness.rebuild();
        harness.paint();
        assert!(harness.is_focused(leaf));
        assert_eq!(selected_under(comment).as_deref(), Some(words));
        let popup = button().expect("a selection offers Quote Reply");
        let bounds = popup.get_visual_rect_no_clip();
        assert!(bounds.y1 < rect.y0, "{bounds:?} over {rect:?}");
        assert!(
            (bounds.center().x - rect.center().x).abs() < 1.0,
            "{bounds:?} over {rect:?}"
        );
        let at = bounds.center();
        harness.pointer_move(at.x, at.y);
        harness.pointer_down(at.x, at.y);
        assert_eq!(selected_under(comment).as_deref(), Some(words));
        harness.pointer_up(at.x, at.y);
        harness.rebuild();
        harness.paint();
        assert_eq!(state.composer_draft.get(), "> fixing the manifest\n\n");
        assert!(state.composer.get().unwrap().destination.is_github());
        assert!(button().is_none());
        assert_eq!(selected_under(comment), None);
    }

    #[test]
    fn the_selection_quote_reply_button_on_an_answer_follows_up_privately() {
        let (mut harness, _, state) = app_harness();
        let mut thread = thread();
        thread.messages[1].body = "because the lock".into();
        state.set_comment_threads(Arc::new(vec![thread]));
        harness.rebuild();
        harness.paint();
        let root = harness.root_id();
        let card = find(root, "card:thread").unwrap();
        select_first_word(&mut harness, card, "because the lock");
        let button = find(root, "selection-quote-reply").unwrap();
        let at = button.get_visual_rect_no_clip().center();
        harness.pointer_move(at.x, at.y);
        click_on(&mut harness, button);
        let composer = state.composer.get().unwrap();
        assert_eq!(composer.thread_id.as_deref(), Some("t1"));
        assert!(!composer.destination.is_github());
        assert_eq!(state.composer_draft.get(), "> because\n\n");
        assert!(find(root, "selection-quote-reply").is_none());
    }

    #[test]
    fn escape_and_scrolling_dismiss_the_quote_reply_button() {
        use crate::review::linked_text::selected_under;
        let (mut harness, _, _) = short_harness(discussion(), 600.0);
        let root = harness.root_id();
        let description = find(root, "card:description").unwrap();
        let button = || find(root, "selection-quote-reply");
        select_first_word(&mut harness, description, "The description.");
        assert!(button().is_some());
        harness.dispatch_event(escape());
        harness.rebuild();
        assert!(button().is_none());
        assert_eq!(selected_under(description).as_deref(), Some("The"));

        select_first_word(&mut harness, description, "The description.");
        assert!(button().is_some());
        let c = description.get_visual_rect_no_clip().center();
        harness.scroll_down(c.x, c.y, 60.0);
        harness.rebuild();
        assert!(button().is_none());
    }

    /// With words of a comment selected, Quote reply quotes those words
    /// and not the whole, as github.com does, and opening the `⋯` menu it
    /// is in leaves them selected; words selected in another card leave
    /// the comment's Quote reply quoting all of it.
    #[test]
    fn quote_reply_quotes_the_selection_when_there_is_one() {
        let mut discussion = discussion();
        discussion.comments[0].body = "Thanks for the fix".into();
        let (mut harness, _, state) =
            app_harness_on(crate::backend::Backend::detached(), discussion);
        let comment = find(harness.root_id(), "card:comment").unwrap();
        select_first_word(&mut harness, comment, "Thanks for the fix");
        // The menu takes the keyboard; the selection stays, and is still
        // there with the menu shut and nothing picked.
        let selected = || crate::review::linked_text::selected_under(comment);
        assert!(crate::review::cards::more::open(&mut harness, comment));
        assert_eq!(selected().as_deref(), Some("Thanks"));
        crate::ui::menu::close();
        harness.rebuild();
        harness.paint();
        assert_eq!(selected().as_deref(), Some("Thanks"));
        crate::review::cards::more::pick(&mut harness, comment, "Quote Reply");
        assert_eq!(state.composer_draft.get(), "> Thanks\n\n");

        state.close_composer();
        let description = find(harness.root_id(), "card:description").unwrap();
        select_first_word(&mut harness, description, "The description.");
        let comment = find(harness.root_id(), "card:comment").unwrap();
        crate::review::cards::more::pick(&mut harness, comment, "Quote Reply");
        assert_eq!(state.composer_draft.get(), "> Thanks for the fix\n\n");
    }

    /// An issue takes a comment from its Conversation as a pull request
    /// does, so its comments offer Quote reply too.
    #[test]
    fn quote_reply_on_an_issue_quotes_into_the_composer_for_github() {
        let (mut harness, _, state) =
            app_harness_prepared(crate::backend::Backend::detached(), discussion(), |state| {
                state.pull_request.set(None);
                state.issue.set(Some(Arc::new(issue())));
            });
        let comment = find(harness.root_id(), "card:comment").unwrap();
        crate::review::cards::more::pick(&mut harness, comment, "Quote Reply");
        let composer = state.composer.get().expect("the composer opened");
        assert_eq!(
            (composer.thread_id, composer.anchor),
            (None, None),
            "over the timeline"
        );
        assert!(composer.destination.is_github());
        assert_eq!(state.composer_draft.get(), "> Thanks\n\n");
    }

    /// Quote reply on an agent's answer opens the thread's Follow up box
    /// with the selected words quoted, bound for the agent, never GitHub,
    /// and keeps what the reader had typed there above the quote.
    #[test]
    fn quote_reply_on_an_answer_follows_up_with_the_agent() {
        let (mut harness, _, state) = app_harness();
        let mut thread = thread();
        thread.messages[1].body = "because the lock".into();
        state.set_comment_threads(Arc::new(vec![thread]));
        harness.rebuild();
        harness.paint();
        let card = find(harness.root_id(), "card:thread").unwrap();
        select_first_word(&mut harness, card, "because the lock");
        crate::review::cards::more::pick(&mut harness, card, "Quote Reply");
        let composer = state.composer.get().expect("the Follow up box opened");
        assert_eq!(composer.thread_id.as_deref(), Some("t1"));
        assert!(
            !composer.destination.is_github(),
            "{:?}",
            composer.destination
        );
        assert_eq!(state.composer_draft.get(), "> because\n\n");

        // Nothing selected now: the whole answer, under what was typed.
        state.composer_draft.set("> because\n\nWhy?".into());
        let card = find(harness.root_id(), "card:thread").unwrap();
        crate::review::cards::more::pick(&mut harness, card, "Quote Reply");
        assert_eq!(
            state.composer_draft.get(),
            "> because\n\nWhy?\n\n> because the lock\n\n"
        );
        let composer = state.composer.get().unwrap();
        assert!(!composer.destination.is_github());
    }

    /// Right-clicking text inside a comment, description, or agent answer
    /// gives Copy (when selected in that card), Quote Reply, and Select All,
    /// keeping link actions when right-clicking a link.
    #[test]
    fn right_click_on_comment_text_offers_copy_quote_reply_and_select_all() {
        use crate::review::linked_text::selected_under;
        use crate::ui::widgets::copied;

        fn menu_rows(harness: &HeadlessHarness) -> Vec<String> {
            fn collect(id: floem::ViewId, out: &mut Vec<String>) {
                if let Some((_, label)) = id.debug_name().split_once("menu-row:") {
                    let label = label.rsplit_once(" - ").map_or(label, |(name, _)| name);
                    out.push(label.to_string());
                }
                for child in id.children() {
                    collect(child, out);
                }
            }
            let mut out = Vec::new();
            collect(harness.root_id(), &mut out);
            out
        }

        fn pick_row(harness: &mut HeadlessHarness, label: &str) {
            fn find_row(id: floem::ViewId, want: &str) -> Option<floem::ViewId> {
                if let Some((_, name)) = id.debug_name().split_once("menu-row:") {
                    let name = name.rsplit_once(" - ").map_or(name, |(n, _)| n);
                    if name == want {
                        return Some(id);
                    }
                }
                id.children()
                    .into_iter()
                    .find_map(|child| find_row(child, want))
            }
            let row = find_row(harness.root_id(), label)
                .unwrap_or_else(|| panic!("no {label:?} in open menu: {:?}", menu_rows(harness)));
            let c = row.get_visual_rect_no_clip().center();
            harness.click(c.x, c.y);
            harness.rebuild();
            harness.paint();
        }

        let mut discussion = discussion();
        discussion.comments[0].body = "**Thanks** @rodesai for the fix".into();
        let (mut harness, _, state) =
            app_harness_on(crate::backend::Backend::detached(), discussion);
        copied();

        let comment = find(harness.root_id(), "card:comment").unwrap();
        let leaf = leaf_of(&mut harness, comment, "Thanks @rodesai for the fix");
        let rect = leaf.get_visual_rect_no_clip();

        // With nothing selected, right-clicking offers Quote Reply (whole body) and Select All.
        harness.secondary_pointer_down(rect.x0 + 6.0, rect.y0 + 8.0);
        harness.rebuild();
        harness.paint();
        assert_eq!(menu_rows(&harness), vec!["Quote Reply", "Select All"]);
        pick_row(&mut harness, "Quote Reply");
        assert_eq!(
            state.composer_draft.get(),
            "> **Thanks** @rodesai for the fix\n\n"
        );
        state.close_composer();

        // With a word selected, right-clicking offers Copy, Quote Reply (selected text), and Select All.
        let comment = find(harness.root_id(), "card:comment").unwrap();
        select_first_word(&mut harness, comment, "Thanks @rodesai for the fix");
        let leaf = leaf_of(&mut harness, comment, "Thanks @rodesai for the fix");
        let rect = leaf.get_visual_rect_no_clip();
        harness.secondary_pointer_down(rect.x0 + 6.0, rect.y0 + 8.0);
        harness.rebuild();
        harness.paint();
        assert_eq!(
            menu_rows(&harness),
            vec!["Copy", "Quote Reply", "Select All"]
        );
        pick_row(&mut harness, "Copy");
        assert_eq!(copied(), ["**Thanks**"]);
        assert_eq!(selected_under(comment).as_deref(), Some("Thanks"));

        // Right-clicking a link (@rodesai) in the comment keeps link items alongside Copy and Quote Reply.
        let links = crate::review::linked_text::links_on_first_line(&mut harness, leaf);
        assert_eq!(links.len(), 1, "expected @rodesai link");
        harness.secondary_pointer_down(links[0].x, links[0].y);
        harness.rebuild();
        harness.paint();
        assert_eq!(
            menu_rows(&harness),
            vec![
                "Open Link",
                "Copy Link",
                "Copy",
                "Quote Reply",
                "Select All"
            ]
        );
        pick_row(&mut harness, "Copy Link");
        assert_eq!(copied(), vec!["https://github.com/rodesai".to_string()]);
        assert_eq!(selected_under(comment).as_deref(), Some("Thanks"));

        harness.secondary_pointer_down(rect.x0 + 6.0, rect.y0 + 8.0);
        harness.rebuild();
        harness.paint();
        pick_row(&mut harness, "Quote Reply");
        assert_eq!(state.composer_draft.get(), "> Thanks\n\n");
        assert_eq!(selected_under(comment), None);
        state.close_composer();

        // A selection in another card does not offer Copy or leak into this card's Quote Reply.
        let description = find(harness.root_id(), "card:description").unwrap();
        select_first_word(&mut harness, description, "The description.");
        let comment = find(harness.root_id(), "card:comment").unwrap();
        let leaf = leaf_of(&mut harness, comment, "Thanks @rodesai for the fix");
        let rect = leaf.get_visual_rect_no_clip();
        harness.secondary_pointer_down(rect.x0 + 6.0, rect.y0 + 8.0);
        harness.rebuild();
        harness.paint();
        assert_eq!(menu_rows(&harness), vec!["Quote Reply", "Select All"]);
        pick_row(&mut harness, "Quote Reply");
        assert_eq!(
            state.composer_draft.get(),
            "> **Thanks** @rodesai for the fix\n\n"
        );
        state.close_composer();

        // Select All on the answer's paragraph and Copy from its heading.
        let answer = "### Why\n\nbecause the `lock`";
        let mut thread = thread();
        thread.messages[1].body = answer.into();
        state.set_comment_threads(Arc::new(vec![thread]));
        harness.rebuild();
        harness.paint();
        let card = find(harness.root_id(), "card:thread").unwrap();
        for (text, action) in [("because the lock", "Select All"), ("Why", "Copy")] {
            let rect = leaf_of(&mut harness, card, text).get_visual_rect_no_clip();
            harness.secondary_pointer_down(rect.x0 + 6.0, rect.y0 + 8.0);
            harness.rebuild();
            harness.paint();
            pick_row(&mut harness, action);
        }
        assert_eq!(copied(), [answer]);

        // Right-clicking selected text in an agent answer quotes to the agent.
        select_first_word(&mut harness, card, "because the lock");
        let leaf = leaf_of(&mut harness, card, "because the lock");
        let rect = leaf.get_visual_rect_no_clip();
        harness.secondary_pointer_down(rect.x0 + 6.0, rect.y0 + 8.0);
        harness.rebuild();
        harness.paint();
        assert_eq!(
            menu_rows(&harness),
            vec!["Copy", "Quote Reply", "Select All"]
        );
        pick_row(&mut harness, "Quote Reply");
        let composer = state.composer.get().expect("the Follow up box opened");
        assert_eq!(composer.thread_id.as_deref(), Some("t1"));
        assert!(!composer.destination.is_github());
        assert_eq!(state.composer_draft.get(), "> because\n\n");
    }

    #[test]
    fn a_thread_without_a_file_omits_the_issue_label() {
        let (harness, _, _) =
            app_harness_prepared(crate::backend::Backend::detached(), discussion(), |state| {
                state.pull_request.set(None);
                state.issue.set(Some(Arc::new(issue())));
                let mut thread = thread();
                thread.anchor = None;
                state.set_comment_threads(Arc::new(vec![thread]));
            });
        let header = find(harness.root_id(), "thread-header").unwrap();
        assert!(find(header, "Label: \"Perch only\"").is_some());
        assert!(find(header, "Label: \"This issue\"").is_none());
    }

    #[test]
    fn unanchored_thread_headers_align_with_file_headers() {
        let (mut harness, app, state) = app_harness();
        let make = |id: &str, path: Option<&str>, line: u32, time: &str| -> CommentThread {
            let mut t = thread();
            t.id = id.into();
            t.anchor = path.map(|p| {
                let mut anchor = t.anchor.take().unwrap();
                anchor.path = p.into();
                anchor.start_line = line;
                anchor.line = line;
                anchor
            });
            let ts: jiff::Timestamp = time.parse().unwrap();
            for (index, message) in t.messages.iter_mut().enumerate() {
                message.id = format!("{id}-m{index}");
                message.thread_id = id.into();
                message.created_at = ts;
                message.run = None;
            }
            t
        };

        let mut finding_thread = make("unanchored-finding", None, 1, "2026-09-16T13:04:00Z");
        finding_thread.messages[0].author = Author::Agent {
            backend: "claude".into(),
            model: "sonnet".into(),
        };
        finding_thread.messages[0].run = None;
        let ts: jiff::Timestamp = "2026-09-16T13:04:00Z".parse().unwrap();
        app.update_review_finding(
            "wt".into(),
            crate::review::model::ReviewFindingSummary {
                finding: perch_core::Finding {
                    id: "f-unanchored".into(),
                    item_id: "wt".into(),
                    stable_key: "whole-pr".into(),
                    thread_id: "unanchored-finding".into(),
                    created_group_id: None,
                    disposition: perch_core::FindingDisposition::Open,
                    verification: perch_core::FindingVerification::Unverified,
                    dismissal_reason: None,
                    possible_duplicate_of: None,
                    duplicate_of: None,
                    primary_observation_id: None,
                    last_verified_snapshot_id: None,
                    last_verified_head_sha: None,
                    last_checked_snapshot_id: None,
                    last_checked_head_sha: None,
                    created_at: ts,
                    updated_at: ts,
                },
                severity: perch_core::FindingSeverity::High,
                primary_attempt_id: None,
                attributions: Vec::new(),
                seen_in_reviews: Vec::new(),
                backend: None,
                model: None,
                original_review_number: None,
                title: "Whole-PR finding".into(),
                other_reviews: Vec::new(),
            },
        );

        state.set_comment_threads(Arc::new(vec![
            make(
                "grouped-1",
                Some("src/grouped.rs"),
                10,
                "2026-09-16T13:00:00Z",
            ),
            make(
                "grouped-2",
                Some("src/grouped.rs"),
                40,
                "2026-09-16T13:01:00Z",
            ),
            make(
                "anchored",
                Some("src/anchored.rs"),
                10,
                "2026-09-16T13:02:00Z",
            ),
            make("unanchored", None, 1, "2026-09-16T13:03:00Z"),
            finding_thread,
        ]));
        settle(&mut harness);

        let file_header = find(harness.root_id(), "file-threads-header").unwrap();
        let file_chevron = find(file_header, "thread-chevron")
            .unwrap()
            .get_visual_rect_no_clip();
        let file_path = find(file_header, "thread-path")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(
            (file_path.x0 - (file_chevron.x1 + 8.0)).abs() < 0.5,
            "file header path should sit 8px after chevron: chevron={file_chevron:?}, path={file_path:?}"
        );

        let headers = all_named(harness.root_id(), "thread-header");
        let anchored_header = headers
            .iter()
            .copied()
            .find(|&h| find(h, "Label: \"src/anchored.rs\"").is_some())
            .expect("anchored thread header");
        let unanchored_header = headers
            .iter()
            .copied()
            .find(|&h| find(h, "thread-path").is_none() && find(h, "finding-severity").is_none())
            .expect("unanchored thread header");
        let finding_header = headers
            .iter()
            .copied()
            .find(|&h| find(h, "finding-severity").is_some())
            .expect("unanchored finding header");

        let anchored_chevron = find(anchored_header, "thread-chevron")
            .unwrap()
            .get_visual_rect_no_clip();
        let anchored_path = find(anchored_header, "thread-path")
            .unwrap()
            .get_visual_rect_no_clip();
        let anchored_badge = find(anchored_header, "Label: \"Perch only\"")
            .unwrap()
            .parent()
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(
            (anchored_path.x0 - (anchored_chevron.x1 + 8.0)).abs() < 0.5,
            "anchored path should sit 8px after chevron: chevron={anchored_chevron:?}, path={anchored_path:?}"
        );
        assert!(
            (anchored_badge.x0 - (anchored_path.x1 + 8.0)).abs() < 0.5,
            "Perch only badge should sit 8px after path: path={anchored_path:?}, badge={anchored_badge:?}"
        );

        let unanchored_chevron = find(unanchored_header, "thread-chevron")
            .unwrap()
            .get_visual_rect_no_clip();
        let unanchored_badge = find(unanchored_header, "Label: \"Perch only\"")
            .unwrap()
            .parent()
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(
            (unanchored_badge.x0 - (unanchored_chevron.x1 + 8.0)).abs() < 0.5,
            "unanchored Perch only badge should sit 8px after chevron: chevron={unanchored_chevron:?}, badge={unanchored_badge:?}"
        );
        assert!(
            (unanchored_badge.x0 - file_path.x0).abs() < 0.5
                && (unanchored_badge.x0 - anchored_path.x0).abs() < 0.5,
            "unanchored Perch only badge should align with file paths: badge={unanchored_badge:?}, file_path={file_path:?}, anchored_path={anchored_path:?}"
        );

        let finding_chevron = find(finding_header, "thread-chevron")
            .unwrap()
            .get_visual_rect_no_clip();
        let finding_severity = find(finding_header, "finding-severity")
            .unwrap()
            .parent()
            .unwrap()
            .get_visual_rect_no_clip();
        let finding_badge = find(finding_header, "Label: \"Perch only\"")
            .unwrap()
            .parent()
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(
            (finding_severity.x0 - (finding_chevron.x1 + 8.0)).abs() < 0.5,
            "severity should sit 8px after chevron: chevron={finding_chevron:?}, severity={finding_severity:?}"
        );
        assert!(
            (finding_badge.x0 - (finding_severity.x1 + 8.0)).abs() < 0.5,
            "Perch only badge should sit 8px after severity on an unanchored finding: severity={finding_severity:?}, badge={finding_badge:?}"
        );
    }

    /// Conversation is the home for local threads that have no inline card:
    /// item-level threads, stale anchors, and anchors in another file.
    #[test]
    fn local_threads_without_an_inline_home_still_draw_on_conversation() {
        let (mut harness, _, state) = app_harness();
        let local_thread =
            |id: &str, body: &str, path: Option<&str>, outdated: bool| -> CommentThread {
                let mut thread = thread();
                thread.id = id.into();
                thread.anchor = match path {
                    Some(path) => {
                        let mut anchor = thread.anchor.take().unwrap();
                        anchor.path = path.into();
                        Some(anchor)
                    }
                    None => None,
                };
                thread.outdated = outdated;
                for (index, message) in thread.messages.iter_mut().enumerate() {
                    message.id = format!("{id}-m{index}");
                    message.thread_id = id.into();
                    message.run = None;
                }
                thread.messages[0].body = body.into();
                thread
            };
        state.comment_threads.set(Arc::new(vec![
            local_thread("item-level", "question about the whole item", None, false),
            local_thread(
                "outdated",
                "question about stale lines",
                Some("src/manifest.rs"),
                true,
            ),
            local_thread(
                "other-file",
                "question in another file",
                Some("src/elsewhere.rs"),
                false,
            ),
        ]));
        harness.rebuild();
        harness.paint();

        assert_eq!(
            cards_in_order(&harness)
                .iter()
                .filter(|card| card.as_str() == "card:thread")
                .count(),
            3
        );
        let mut all = Vec::new();
        names(harness.root_id(), &mut all);
        let text = all.join("\n");
        for expected in [
            "question about the whole item",
            "question about stale lines",
            "question in another file",
            "Outdated",
            "Label: \"src/elsewhere.rs\"",
        ] {
            assert!(text.contains(expected), "no {expected:?} on Conversation");
        }
    }

    #[test]
    fn an_issue_worktree_edits_its_local_summary() {
        let (backend, mut commands) = crate::backend::Backend::recording();
        let (mut harness, _, _) = app_harness_prepared(backend, discussion(), |state| {
            state.pull_request.set(None);
            state.discussion.set(None);
            state.item.update(|item| {
                let item = Arc::make_mut(item.as_mut().unwrap());
                item.subject = None;
                item.worktree_title = Some("Fence the manifest".into());
                item.worktree_description = Some("Compare both versions.".into());
            });
        });
        assert!(shown(&harness, "Fence the manifest"));
        let summary = find(harness.root_id(), "worktree-summary").unwrap();
        assert_eq!(
            crate::review::cards::more::rows(&mut harness, summary),
            ["Edit"]
        );
        crate::review::cards::more::pick(&mut harness, summary, "Edit");
        let editor = find(summary, "comment-editor").expect("the summary holds the editor");
        assert!(harness.get_layout_rect(editor).height() > 0.0);
        assert!(find(editor, "composer-box").is_some());
        assert!(find(editor, "composer-tabs").is_some());
        assert!(find(summary, "worktree-summary-title").is_some());

        // Closing cancels without saving.
        let close = find(editor, "composer-close").expect("close button");
        while commands.try_recv().is_ok() {}
        click_on(&mut harness, close);
        assert!(!shown(&harness, "comment-editor"));
        assert!(commands.try_recv().is_err());

        // Re-open via the `⋯` menu and save.
        crate::review::cards::more::pick(&mut harness, summary, "Edit");
        let editor = find(summary, "comment-editor").expect("editor reopened");
        let save = find(editor, "composer-send").expect("Save button");
        while commands.try_recv().is_ok() {}
        click_on(&mut harness, save);
        assert!(
            matches!(commands.try_recv(), Ok(crate::backend::Command::EditWorktreeSummary {
            id, title, description
        }) if id == "wt" && title == "Fence the manifest" && description == "Compare both versions.")
        );
        assert!(!shown(&harness, "comment-editor"));
    }

    #[test]
    fn a_bare_worktree_without_a_description_still_shows_its_editable_summary() {
        let (backend, mut commands) = crate::backend::Backend::recording();
        let (mut harness, _, _) = app_harness_prepared(backend, discussion(), |state| {
            state.pull_request.set(None);
            state.discussion.set(None);
            state.comment_threads.set(Arc::new(vec![]));
            state.item.update(|item| {
                let item = Arc::make_mut(item.as_mut().unwrap());
                item.subject = None;
                item.worktree_title = None;
                item.worktree_description = None;
                item.checkout.as_mut().unwrap().branch = "t3/unify-compactor-safety".into();
            });
        });
        assert!(shown(&harness, "t3/unify-compactor-safety"));
        assert!(shown(&harness, "No description."));
        let summary = find(harness.root_id(), "worktree-summary").unwrap();
        assert_eq!(
            crate::review::cards::more::rows(&mut harness, summary),
            ["Edit"]
        );
        crate::review::cards::more::pick(&mut harness, summary, "Edit");
        let editor = find(summary, "comment-editor").expect("the summary holds the editor");
        let save = find(editor, "composer-send").expect("Save button");
        while commands.try_recv().is_ok() {}
        click_on(&mut harness, save);
        assert!(
            matches!(commands.try_recv(), Ok(crate::backend::Command::EditWorktreeSummary {
                id, title, description
            }) if id == "wt" && title == "t3/unify-compactor-safety" && description.is_empty())
        );
    }

    #[test]
    fn a_bare_branch_says_so_under_the_composer() {
        let (mut harness, _, state) = app_harness();
        state.pull_request.set(None);
        state.discussion.set(None);
        state.comment_threads.set(Arc::new(vec![]));
        harness.rebuild();
        harness.paint();
        assert!(cards_in_order(&harness).is_empty());
        assert!(shown(&harness, "Nothing here yet"));
        assert!(shown(&harness, "Ask about this worktree"));
        let at = |text: &str| {
            find(harness.root_id(), text)
                .unwrap()
                .get_visual_rect_no_clip()
        };
        let (composer, empty) = (at("composer"), at("Nothing here yet"));
        assert!(
            composer.y1 <= empty.y0,
            "the label at {empty:?} is not under the composer at {composer:?}"
        );
    }

    #[test]
    fn a_bare_branch_lists_its_commits() {
        let (mut harness, _, state) = app_harness();
        state.item.update(|item| {
            if let Some(item) = item {
                Arc::make_mut(item).subject = None;
            }
        });
        state.pull_request.set(None);
        state.discussion.set(None);
        state.comment_threads.set(Arc::new(vec![]));
        state.commits.set(Arc::new(vec![perch_git::Commit {
            sha: "abcdef1234".into(),
            subject: "Mirror the manifest".into(),
            body: String::new(),
            author: "Chris".into(),
            authored_at: at("2026-09-18T09:00:00Z"),
        }]));
        harness.rebuild();
        harness.paint();
        assert_eq!(
            cards_in_order(&harness).len(),
            1,
            "{:?}",
            cards_in_order(&harness)
        );
        assert!(!shown(&harness, "Nothing here yet"));
    }

    #[test]
    fn the_composer_opens_in_place_and_a_follow_up_under_its_thread() {
        let (mut harness, _, state) = app_harness();
        state.open_composer(
            None,
            None,
            "why?".into(),
            (
                perch_agent::Backend::ClaudeCode,
                "sonnet".into(),
                perch_agent::Effort::Medium,
            ),
        );
        harness.rebuild();
        harness.paint();
        let mut all = Vec::new();
        names(harness.root_id(), &mut all);
        assert!(
            all.iter().any(|n| n.contains("composer")),
            "the in-place composer is not in the tree"
        );
        assert!(
            state.composer_box.get().is_some(),
            "the box did not register itself for `a`"
        );

        // Picking a destination keeps the box: the container is keyed on
        // what the composer is about, not on the composer.
        let before = state.composer_box.get();
        state.composer.update(|c| {
            if let Some(c) = c {
                c.destination = crate::review::model::Destination::Agent {
                    backend: perch_agent::Backend::ClaudeCode,
                    model: "opus".into(),
                    effort: perch_agent::Effort::Medium,
                };
            }
        });
        harness.rebuild();
        harness.paint();
        assert_eq!(state.composer_box.get(), before);

        state.close_composer();
        harness.rebuild();
        harness.paint();
        assert!(
            state.composer_box.get().is_none(),
            "closing the composer left its box registered"
        );
    }

    #[test]
    fn the_style_buttons_edit_the_draft_and_preview_shows_it_read() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        state.open_composer(
            None,
            None,
            "why?".into(),
            (
                perch_agent::Backend::ClaudeCode,
                "sonnet".into(),
                perch_agent::Effort::Medium,
            ),
        );
        let backend = Rc::new(crate::backend::Backend::detached());
        let view = crate::review::threads::composer_view(
            app,
            state,
            backend,
            state.composer.get().unwrap(),
            ThreadFace::Card,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "composer-format:bold"));

        // The caret is after the draft, so Bold leaves empty marks to
        // type between.
        let bold = find(harness.root_id(), "composer-format:bold").unwrap();
        click_on(&mut harness, bold);
        assert_eq!(state.composer_draft.get(), "why?****");

        let preview = find(harness.root_id(), "composer-tab:Preview").unwrap();
        click_on(&mut harness, preview);
        assert!(shown(&harness, "composer-preview"));
        assert!(!shown(&harness, "composer editor box"));
        assert!(
            !shown(&harness, "composer-format:bold"),
            "no styles to put on in Preview"
        );

        let write = find(harness.root_id(), "composer-tab:Write").unwrap();
        click_on(&mut harness, write);
        assert!(!shown(&harness, "composer-preview"));
        assert!(shown(&harness, "composer editor box"));
        assert_eq!(state.composer_draft.get(), "why?****");

        // Cmd-B again, with the caret still between the marks, takes
        // them off; Cmd-Shift-P goes to Preview and back.
        let cmd = |code, c: &str, shift: bool| {
            let mut modifiers = crate::ui::OS_MOD;
            if shift {
                modifiers |= floem::prelude::Modifiers::SHIFT;
            }
            floem::event::Event::Key(floem::prelude::KeyboardEvent {
                state: floem::prelude::KeyState::Down,
                key: floem::prelude::Key::Character(c.into()),
                code,
                location: Default::default(),
                modifiers,
                repeat: false,
                is_composing: false,
            })
        };
        harness.dispatch_event(cmd(floem::prelude::Code::KeyB, "b", false));
        harness.rebuild();
        assert_eq!(state.composer_draft.get(), "why?");
        harness.dispatch_event(cmd(floem::prelude::Code::KeyP, "p", true));
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "composer-preview"));
        harness.dispatch_event(cmd(floem::prelude::Code::KeyP, "p", true));
        harness.rebuild();
        harness.paint();
        assert!(!shown(&harness, "composer-preview"));
    }

    /// Suggest is there on a composer on lines, puts the lines in a
    /// suggestion fence, and Preview draws the change against them; a
    /// composer on the item as a whole has no lines to suggest on.
    #[test]
    fn suggest_fences_the_lines_and_preview_draws_the_change() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let file = crate::backend::build_loaded_file(
            "src/x.rs".into(),
            "a\n    mut manifest,\nc\n".into(),
            "a\n    manifest,\nc\n".into(),
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            String::new(),
        );
        state.files.update(|m| {
            m.insert("src/x.rs".into(), Arc::new(file));
        });
        let choice = (
            perch_agent::Backend::ClaudeCode,
            "sonnet".to_string(),
            perch_agent::Effort::Medium,
        );
        let anchor = Anchor {
            path: "src/x.rs".into(),
            start_line: 2,
            line: 2,
            side: Side::Right,
            commit_sha: "h".into(),
        };
        state.open_composer(None, Some(anchor), String::new(), choice.clone());
        let backend = Rc::new(crate::backend::Backend::detached());
        let view = crate::review::threads::composer_view(
            app,
            state,
            backend,
            state.composer.get().unwrap(),
            ThreadFace::Card,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "composer-suggest"));

        let suggest = find(harness.root_id(), "composer-suggest").unwrap();
        click_on(&mut harness, suggest);
        assert_eq!(
            state.composer_draft.get(),
            "```suggestion\n    mut manifest,\n```"
        );

        let preview = find(harness.root_id(), "composer-tab:Preview").unwrap();
        click_on(&mut harness, preview);
        assert!(shown(&harness, "suggested-change"));

        // On the item as a whole there are no lines to suggest on.
        state.open_composer(None, None, String::new(), choice);
        harness.rebuild();
        harness.paint();
        assert!(!shown(&harness, "composer-suggest"));
    }

    /// A comment from GitHub with a suggestion in it is drawn as the
    /// change, against the lines its hunk ends on.
    #[test]
    fn a_suggestion_from_github_is_drawn_against_its_hunk() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let mut thread = thread();
        thread.anchor = Some(Anchor {
            path: "src/manifest.rs".into(),
            start_line: 40,
            line: 40,
            side: Side::Right,
            commit_sha: "h".into(),
        });
        thread.messages.truncate(1);
        let message = &mut thread.messages[0];
        message.origin = ThreadOrigin::Remote;
        message.author = Author::RemoteUser("rohan".into());
        message.remote_id = Some(perch_core::RemoteId::new("gh:rc:7"));
        message.run = None;
        message.body = "```suggestion\nlet c = 3;\n```".into();
        message.diff_hunk = Some("@@ -39,2 +39,2 @@\n a\n-b\n+let c = 2;".into());
        state.comment_threads.set(Arc::new(vec![thread]));
        let backend = Rc::new(crate::backend::Backend::detached());
        let view = crate::review::threads::messages_view(
            app,
            state,
            backend,
            "t1".into(),
            ThreadFace::Card,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        let change = find(harness.root_id(), "suggested-change").expect("drawn as a change");
        // The header, then the line it replaces and the line it suggests.
        let rows = change.children()[1].children().len();
        assert_eq!(rows, 2);
    }

    /// The thread views build for Conversation and inline, from the same thread.
    #[test]
    fn a_thread_draws_with_both_faces() {
        use floem::views::Stack;
        let root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        state.comment_threads.set(Arc::new(vec![thread()]));
        let backend = Rc::new(crate::backend::Backend::detached());
        let open_file: crate::review::OpenFile = Rc::new(|_| {});
        let view = Stack::vertical((
            crate::review::threads::messages_view(
                app,
                state,
                backend.clone(),
                "t1".into(),
                ThreadFace::Card,
            ),
            crate::review::threads::messages_view(
                app,
                state,
                backend.clone(),
                "t1".into(),
                ThreadFace::Inline,
            ),
            crate::review::threads::follow_up(
                app,
                state,
                backend.clone(),
                "t1".into(),
                ThreadFace::Card,
            ),
            crate::review::threads::follow_up(
                app,
                state,
                backend.clone(),
                "t1".into(),
                ThreadFace::Inline,
            ),
            crate::review::cards::thread_card(
                app,
                state,
                backend.clone(),
                open_file.clone(),
                thread(),
            ),
            crate::review::threads::thread_card(app, state, backend, thread()),
        ));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 1600.0);
        harness.rebuild();
        harness.paint();
        let mut all = Vec::new();
        names(harness.root_id(), &mut all);
        let text = all.join("\n");
        assert_eq!(
            text.matches("Worked for 14s").count(),
            8,
            "each face folds the run's steps to one line"
        );
        assert_eq!(text.matches("Follow up…").count(), 4);
        // Conversation's header names the file, as github.com's does; the
        // card in the code is under its lines, and names them.
        assert_eq!(
            text.matches("Label: \"src/manifest.rs\"").count(),
            1,
            "Conversation's card names the file; the inline one does not"
        );
        assert_eq!(
            text.matches("Label: \"R41\"").count(),
            1,
            "the inline card is on line R41; Conversation's does not say"
        );
    }

    fn key_a() -> floem::event::Event {
        floem::event::Event::Key(floem::prelude::KeyboardEvent {
            state: floem::prelude::KeyState::Down,
            key: floem::prelude::Key::Character("a".into()),
            code: floem::prelude::Code::KeyA,
            location: Default::default(),
            modifiers: floem::prelude::Modifiers::empty(),
            repeat: false,
            is_composing: false,
        })
    }

    /// `a` on Conversation opens the composer in place, about the item as
    /// a whole, and leaves its box registered for the next `a` to focus.
    #[test]
    fn a_opens_the_in_place_composer_and_leaves_its_box_for_the_next_press() {
        let (mut harness, _, state) = app_harness();
        // A bare letter goes to the focused view, and a fresh window has
        // none; a click on the page is what a reader would have done.
        harness.click(700.0, 500.0);
        harness.rebuild();
        // A selection left over from Code does not anchor it.
        state.selection.set(Some((3, 5)));
        harness.dispatch_event(key_a());
        harness.rebuild();
        harness.paint();
        let composer = state.composer.get().expect("`a` did not open the composer");
        assert_eq!((composer.thread_id, composer.anchor), (None, None));
        assert!(state.composer_box.get().is_some());
    }

    /// The poll's status, which the main pane's key reads, must not build
    /// the page again: the reader's place on it is in the scroll, and a
    /// new scroll starts at the top.
    #[test]
    fn a_poll_leaves_the_page_where_it_was_scrolled_to() {
        use crate::backend::{Event, Status};

        let (mut harness, app, _) = app_harness();
        let scroll = find(harness.root_id(), "conversation").unwrap();
        let viewport = scroll.get_visual_rect_no_clip();
        let column = find(harness.root_id(), "conversation column").unwrap();
        let top = column.get_visual_rect_no_clip().y0;
        harness.scroll_down(viewport.center().x, viewport.center().y, 300.0);
        harness.rebuild();
        harness.paint();
        let scrolled = column.get_visual_rect_no_clip().y0;
        assert!(
            scrolled < top,
            "the page did not scroll: {top} then {scrolled}"
        );

        app.apply(Event::Status(Status::Refreshing));
        app.apply(Event::Status(Status::Idle {
            at: at("2026-09-18T10:00:00Z"),
            source: "GITHUB_TOKEN".into(),
        }));
        harness.rebuild();
        harness.paint();

        let after = find(harness.root_id(), "conversation").unwrap();
        assert_eq!(after, scroll, "the poll built the page again");
        assert_eq!(
            column.get_visual_rect_no_clip().y0,
            scrolled,
            "the poll moved the page"
        );
    }

    /// What a notification has the poll fetch lands on the page as it
    /// is: a comment said while the reader is on it is one more card in
    /// the same scroll, over the newest, and the reader is where they
    /// were: the card they had in view stays where it was in the window,
    /// the page scrolling down by what landed over it. The card that was
    /// newest moves down without being built again.
    #[test]
    fn a_comment_that_arrives_joins_the_page_in_place() {
        use crate::backend::Event;

        let (mut harness, app, state) = app_harness();
        harness.set_size(1400.0, 400.0);
        settle(&mut harness);
        let scroll = find(harness.root_id(), "conversation").unwrap();
        // The reader down at the oldest card, with newer ones over it.
        let oldest = *all_named(harness.root_id(), "card:event").last().unwrap();
        to_top(&mut harness, oldest);
        let in_view = oldest.get_visual_rect_no_clip().y0;
        let scrolled = state.conversation_scroll.get_untracked();
        assert!(scrolled > 0.0, "the page did not scroll");
        let before = cards_in_order(&harness);
        let newest = card_views(&harness)[1];
        assert!(newest.debug_name().contains("card:event"));

        let mut discussion = discussion();
        discussion.comments.push(IssueComment {
            id: 2,
            remote_id: None,
            handle: None,
            user: "rohan".into(),
            user_avatar_url: String::new(),
            body: "One more thing.".into(),
            created_at: at("2026-09-18T09:00:00Z"),
            updated_at: None,
            html_url: "https://github.com/criccomini/perch/pull/57#issuecomment-2".into(),
            reactions: Default::default(),
            viewer_can_delete: false,
            viewer_can_update: false,
        });
        app.apply_with_review(
            Event::DiscussionReady {
                item_id: "wt".into(),
                discussion: Arc::new(discussion),
                fetched_at: None,
            },
            state,
        );
        settle(&mut harness);

        let mut expected = before.clone();
        expected.insert(1, "card:comment".into());
        assert_eq!(
            cards_in_order(&harness),
            expected,
            "the comment is not a new card"
        );
        assert_eq!(
            find(harness.root_id(), "conversation").unwrap(),
            scroll,
            "the comment built the page again"
        );
        assert_eq!(
            oldest.get_visual_rect_no_clip().y0,
            in_view,
            "the comment moved the card in view"
        );
        let comment = find(harness.root_id(), "card:comment").unwrap();
        assert!(
            state.conversation_scroll.get_untracked()
                >= scrolled + comment.get_visual_rect_no_clip().height(),
            "the page did not scroll by what landed over the reader"
        );
        assert_eq!(
            card_views(&harness)[2],
            newest,
            "the card that was newest was built again"
        );
        assert_eq!(
            newest.get_visual_rect_no_clip().y0 - comment.get_visual_rect_no_clip().y1,
            crate::theme::EVENT_GAP,
            "the card that was newest has not the room under a comment"
        );
    }

    /// At the page's top, what lands over the timeline is what the reader
    /// should see: the page stays at its top.
    #[test]
    fn a_comment_that_arrives_at_the_top_of_the_page_does_not_scroll_it() {
        let (mut harness, app, state) = app_harness();
        harness.set_size(1400.0, 400.0);
        settle(&mut harness);
        let mut more = discussion();
        more.comments.push(IssueComment {
            id: 2,
            remote_id: None,
            handle: None,
            user: "rohan".into(),
            user_avatar_url: String::new(),
            body: "One more thing.".into(),
            created_at: at("2026-09-18T09:00:00Z"),
            updated_at: None,
            html_url: "https://github.com/criccomini/perch/pull/57#issuecomment-2".into(),
            reactions: Default::default(),
            viewer_can_delete: false,
            viewer_can_update: false,
        });
        deliver(app, state, more);
        settle(&mut harness);
        assert_eq!(state.conversation_scroll.get_untracked(), 0.0);
    }

    /// A file's tab showing takes the page away, as a link to a file from
    /// a card does; showing Conversation again builds the page scrolled to
    /// where the reader left it, not at its top.
    #[test]
    fn the_page_opens_where_it_was_left_after_a_files_tab() {
        use crate::review::model::ItemTab;

        let (mut harness, _, state) = app_harness();
        let scroll = find(harness.root_id(), "conversation").unwrap();
        let viewport = scroll.get_visual_rect_no_clip();
        let root = harness.root_id();
        let column = move || find(root, "conversation column").unwrap();
        let top = column().get_visual_rect_no_clip().y0;
        harness.scroll_down(viewport.center().x, viewport.center().y, 300.0);
        harness.rebuild();
        harness.paint();
        let scrolled = column().get_visual_rect_no_clip().y0;
        assert!(scrolled < top, "the page did not scroll");

        state.show_tab(ItemTab::Code);
        harness.rebuild();
        harness.paint();
        assert!(
            find(harness.root_id(), "conversation").is_none(),
            "the page is still up under the file's tab"
        );

        state.show_tab(ItemTab::Conversation);
        harness.rebuild();
        harness.paint();
        assert_ne!(find(harness.root_id(), "conversation").unwrap(), scroll);
        assert_eq!(
            column().get_visual_rect_no_clip().y0,
            scrolled,
            "the page opened somewhere else"
        );
    }

    /// A key that moves through the page, as the window receives it:
    /// Page Up and Page Down bare, the arrows with Cmd.
    fn page_key(paging: Paging) -> floem::event::Event {
        use floem::prelude::{Code, Key, Modifiers, NamedKey};
        let (code, key, modifiers) = match paging {
            Paging::Up => (Code::PageUp, NamedKey::PageUp, Modifiers::empty()),
            Paging::Down => (Code::PageDown, NamedKey::PageDown, Modifiers::empty()),
            Paging::Top => (Code::ArrowUp, NamedKey::ArrowUp, crate::ui::OS_MOD),
            Paging::End => (Code::ArrowDown, NamedKey::ArrowDown, crate::ui::OS_MOD),
        };
        floem::event::Event::Key(floem::prelude::KeyboardEvent {
            state: floem::prelude::KeyState::Down,
            key: Key::Named(key),
            code,
            location: Default::default(),
            modifiers,
            repeat: false,
            is_composing: false,
        })
    }

    /// Cmd-Down goes to the end of the page, the oldest card at the foot
    /// of the scroll, and Cmd-Up back to its top. A composer keeps them.
    #[test]
    fn cmd_up_and_down_go_to_the_end_of_the_page_and_back_to_its_top() {
        let (mut harness, _, state) = app_harness();
        let scroll = find(harness.root_id(), "conversation").unwrap();
        let viewport = scroll.get_visual_rect_no_clip();
        let column = find(harness.root_id(), "conversation column").unwrap();
        let top = column.get_visual_rect_no_clip().y0;
        harness.click(700.0, 500.0);
        harness.rebuild();

        harness.dispatch_event(page_key(Paging::End));
        harness.rebuild();
        harness.paint();
        assert_eq!(state.paging.get(), None, "the page took the key");
        let foot = column.get_visual_rect_no_clip();
        // To a hundredth: the column's height is a sum of f32 rows.
        assert!(
            (foot.y1 - (viewport.y1 - crate::theme::CONVERSATION_PADDING)).abs() < 0.01,
            "the column's end at {foot:?} is not at the end of the scroll {viewport:?}"
        );
        let end = column.get_visual_rect_no_clip().y0;
        assert!(end < top);

        // A composer's are the start and the end of its text.
        state.composer_focused.set(true);
        harness.dispatch_event(page_key(Paging::Top));
        harness.rebuild();
        harness.paint();
        assert_eq!(state.paging.get(), None);
        assert_eq!(column.get_visual_rect_no_clip().y0, end);
        state.composer_focused.set(false);

        harness.dispatch_event(page_key(Paging::Top));
        harness.rebuild();
        harness.paint();
        assert_eq!(column.get_visual_rect_no_clip().y0, top);
    }

    /// The ask box at the foot of the window opens into a composer taller
    /// than itself, and the page follows it down: the whole composer,
    /// Send and all, is on screen, not only its first lines.
    #[test]
    fn the_composer_opened_at_the_foot_of_the_window_is_all_on_screen() {
        let (mut harness, _, state) = app_harness();
        // The window cut under the ask box, with the room the composer
        // needs to fit once the page has followed it.
        let foot = find(harness.root_id(), "composer").unwrap();
        harness.set_size(1400.0, foot.get_visual_rect_no_clip().y1 + 100.0);
        harness.rebuild();
        harness.paint();
        let scroll = find(harness.root_id(), "conversation").unwrap();
        let viewport = scroll.get_visual_rect_no_clip();

        click_on(&mut harness, foot);
        harness.rebuild();
        harness.paint();
        assert!(state.composer.get().is_some(), "the composer opened");
        let composer = find(harness.root_id(), "composer-box")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(
            composer.y0 >= viewport.y0 && composer.y1 <= viewport.y1 + 0.01,
            "the composer at {composer:?} is not all in the page {viewport:?}"
        );
    }

    /// Any text box on the page keeps Cmd-Up and Cmd-Down, not only the
    /// composer: the close-as-issue form's title and body do too.
    #[test]
    fn a_text_box_keeps_cmd_up_and_down() {
        let (mut harness, app, state) = app_harness();
        crate::review::close_as_issue::unfold(app, state, "wt");
        harness.rebuild();
        harness.paint();
        let root = harness.root_id();
        let column = move || find(root, "conversation column").unwrap();
        let top = column().get_visual_rect_no_clip().y0;
        let form = find(root, "close-as-issue").expect("no form");
        let boxes = [
            find(form, "TextInput").expect("no title box"),
            find(form, "Editor View").expect("no body box"),
        ];
        for text_box in boxes {
            text_box.request_focus();
            harness.rebuild();
            assert!(harness.is_focused(text_box));
            harness.dispatch_event(page_key(Paging::End));
            harness.rebuild();
            harness.paint();
            assert_eq!(state.paging.get(), None);
            assert_eq!(
                column().get_visual_rect_no_clip().y0,
                top,
                "{} gave the page the key",
                text_box.debug_name()
            );
        }
    }

    /// Page Down scrolls a page less a line, and Page Up back; from a
    /// composer as well, as its few lines are not what a reader pages
    /// through.
    #[test]
    fn the_page_keys_scroll_by_a_page() {
        let (mut harness, _, state) = app_harness();
        // Short enough that the page is over two pages long.
        harness.set_size(1400.0, 240.0);
        harness.rebuild();
        harness.paint();
        let scroll = find(harness.root_id(), "conversation").unwrap();
        let page =
            scroll.get_content_rect_local().height() - crate::theme::code_line_height() as f64;
        let column = find(harness.root_id(), "conversation column").unwrap();
        let top = column.get_visual_rect_no_clip().y0;
        // On the page beside the column, where a click opens nothing.
        harness.click(460.0, 200.0);
        harness.rebuild();

        harness.dispatch_event(page_key(Paging::Down));
        harness.rebuild();
        harness.paint();
        assert_eq!(state.paging.get(), None, "the page took the key");
        assert_eq!(state.conversation_scroll.get(), page);
        harness.dispatch_event(page_key(Paging::Down));
        harness.rebuild();
        harness.paint();
        assert_eq!(state.conversation_scroll.get(), 2.0 * page);
        assert_eq!(column.get_visual_rect_no_clip().y0, top - 2.0 * page);

        state.composer_focused.set(true);
        harness.dispatch_event(page_key(Paging::Up));
        harness.rebuild();
        harness.paint();
        assert_eq!(state.conversation_scroll.get(), page);
    }

    /// The page keys work before the page is clicked: floem hands them
    /// only to what has the focus, so the page takes it as it comes up,
    /// the first time and again in place of the code.
    #[test]
    fn the_page_keys_work_on_a_page_nobody_clicked() {
        let (mut harness, _, state) = app_harness();
        let root = harness.root_id();
        let column = move || find(root, "conversation column").unwrap();
        let top = column().get_visual_rect_no_clip().y0;
        harness.dispatch_event(page_key(Paging::Down));
        harness.rebuild();
        harness.paint();
        assert!(
            column().get_visual_rect_no_clip().y0 < top,
            "the first page did not move"
        );

        harness.dispatch_event(page_key(Paging::Up));
        harness.rebuild();
        harness.paint();
        state.show_tab(crate::review::model::ItemTab::Code);
        harness.rebuild();
        harness.paint();
        state.show_tab(crate::review::model::ItemTab::Conversation);
        harness.rebuild();
        harness.paint();
        assert_eq!(column().get_visual_rect_no_clip().y0, top);
        harness.dispatch_event(page_key(Paging::Down));
        harness.rebuild();
        harness.paint();
        assert!(
            column().get_visual_rect_no_clip().y0 < top,
            "the page back from Code did not move"
        );
    }

    /// The notification about pull request 57, dated `updated_at`.
    fn notification(updated_at: &str, unread: bool) -> perch_core::Thread {
        use perch_core::{Reason, Repository, Subject, SubjectKind, Thread};
        Thread {
            id: "n57".into(),
            forge: None,
            unread,
            local_unread: false,
            local_read: false,
            restored_at: None,
            pinned_at: None,
            reason: Reason::Comment,
            updated_at: at(updated_at),
            last_read_at: Some(at("2026-09-16T00:00:00Z")),
            subject: Subject {
                title: "Fence the manifest".into(),
                kind: SubjectKind::PullRequest,
                url: Some("https://api.github.com/repos/criccomini/perch/pulls/57".into()),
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

    /// The fixture's discussion, with the comment the notification is
    /// about said after the merge.
    fn with_new_comment() -> Discussion {
        let mut discussion = discussion();
        discussion.comments.push(IssueComment {
            id: 2,
            remote_id: None,
            handle: None,
            user: "rohan".into(),
            user_avatar_url: String::new(),
            body: "One more thing.".into(),
            created_at: at("2026-09-18T09:00:00Z"),
            updated_at: None,
            html_url: "https://github.com/criccomini/perch/pull/57#issuecomment-2".into(),
            reactions: Default::default(),
            viewer_can_delete: false,
            viewer_can_update: false,
        });
        discussion
    }

    /// The window, short enough that the page is longer than it, with an
    /// open of `thread` followed from its first paint.
    fn opened_from(thread: perch_core::Thread) -> (HeadlessHarness, AppState, ReviewState) {
        let (mut harness, app, state) = app_harness_prepared(
            crate::backend::Backend::detached(),
            discussion(),
            move |state| crate::review::notified::follow(state, &thread),
        );
        harness.set_size(1400.0, 320.0);
        harness.rebuild();
        harness.paint();
        (harness, app, state)
    }

    fn settle(harness: &mut HeadlessHarness) {
        for _ in 0..3 {
            harness.rebuild();
            harness.paint();
        }
    }

    /// Whether all of the newest card of `kind` on the page, the first,
    /// or else the oldest, the last, is inside the scroll's box.
    fn card_shown(harness: &HeadlessHarness, kind: &str, newest: bool) -> bool {
        let found = all_named(harness.root_id(), kind);
        let card = if newest { found.first() } else { found.last() }
            .expect("no such card")
            .get_visual_rect_no_clip();
        let viewport = find(harness.root_id(), "conversation")
            .unwrap()
            .get_visual_rect_no_clip();
        viewport.contains(card.origin()) && card.y1 <= viewport.y1 + 0.5
    }

    fn deliver(app: AppState, state: ReviewState, discussion: Discussion) {
        app.apply_with_review(
            crate::backend::Event::DiscussionReady {
                item_id: "wt".into(),
                discussion: Arc::new(discussion),
                fetched_at: None,
            },
            state,
        );
    }

    /// Resolve a link clicked in Markdown to a pull request.
    fn resolve_pull_link(app: AppState, url: &str) -> u64 {
        use crate::backend::{Backend, Command, Event};

        let (backend, mut commands) = Backend::recording();
        assert!(crate::ui::open_box::open_link(app, &backend, url));
        let Ok(Command::OpenReference { navigation_id, .. }) = commands.try_recv() else {
            panic!("no open for {url}");
        };
        app.apply(Event::OpenReferenceResolved {
            navigation_id,
            kind: perch_core::ItemKind::PullRequest,
            forge: Some(perch_core::ForgeKind::GitHub),
        });
        navigation_id
    }

    /// Follow a link through the same resolution and early page as a
    /// click in Markdown while viewing another item. The discussion and
    /// threads arrive separately.
    fn follow_link(app: AppState, state: ReviewState, url: &str) {
        let item = state.item.get().unwrap();
        // Leave the item so its pane is saved and `open_link` goes through
        // cross-item resolution rather than jumping in place.
        state.begin("Opening another item");
        let navigation_id = resolve_pull_link(app, url);
        app.apply_with_review(
            crate::backend::Event::PullRequestReady {
                navigation_id,
                item,
                pull_request: Arc::new(pull()),
            },
            state,
        );
    }

    fn column_top(root: floem::ViewId) -> f64 {
        find(root, "conversation column")
            .unwrap()
            .get_visual_rect_no_clip()
            .y0
    }

    #[test]
    fn back_from_a_pull_request_link_restores_the_issue_reply_and_its_destination() {
        use crate::backend::Event;

        let (mut harness, app, state) = app_harness();
        let pull_item = state.item.get().unwrap();
        let issue = issue();
        let mut item = Item::new(&issue.repo, issue.updated_at);
        item.id = "issue".into();
        item.subject = Some(ItemSubject::Issue(issue.clone()));
        app.items.set(vec![item.clone(), (*pull_item).clone()]);
        app.begin_item_review(state, "Reading the issue", &item.id, 42);
        app.apply_with_review(
            Event::IssueReady {
                navigation_id: 42,
                scope_gen: 1,
                item: Arc::new(item),
                issue: Arc::new(issue),
                comments: Arc::new(discussion().comments),
                events: Default::default(),
                offline: false,
                fetched_at: None,
            },
            state,
        );
        settle(&mut harness);

        // The editor has more than the quote it opened with.
        state.composer_autofocus.set(true);
        let root = harness.root_id();
        let comment = find(root, "card:comment").unwrap();
        crate::review::cards::more::pick(&mut harness, comment, "Quote Reply");
        harness.dispatch_event(key_a());
        assert_eq!(state.composer_draft.get(), "> Thanks\n\na");

        let navigation_id = resolve_pull_link(app, "https://github.com/criccomini/perch/issues/57");
        app.apply_with_review(
            Event::PullRequestReady {
                navigation_id,
                item: pull_item,
                pull_request: Arc::new(pull()),
            },
            state,
        );
        settle(&mut harness);
        assert!(state.is_item("wt"));
        assert!(state.composer.get().is_none());
        assert!(state.composer_draft.get().is_empty());

        let arrows = find(root, "history arrows").unwrap();
        click_on(&mut harness, find(arrows, "back").unwrap());
        settle(&mut harness);
        assert!(state.is_item("issue"));
        assert_eq!(state.composer_draft.get(), "> Thanks\n\na");
        assert!(state.composer.get().unwrap().destination.is_github());
        assert!(state.composer.get().unwrap().restored);
        state.composer_box.get().unwrap().request_focus();
        settle(&mut harness);
        assert!(!state.composer.get().unwrap().restored);
        harness.dispatch_event(key_a());
        assert_eq!(state.composer_draft.get(), "> Thanks\n\naa");
    }

    #[test]
    fn back_and_forward_restore_each_conversation_after_following_a_link() {
        use crate::backend::Event;

        let mut discussion = long_discussion();
        discussion.body = "A paragraph of the description.\n\n".repeat(40);
        let (mut harness, app, state) = short_harness(discussion, 700.0);
        let root = harness.root_id();
        let top = column_top(root);
        click_on(&mut harness, find(root, "description-more").unwrap());
        // Back should return to the link even with a draft above the timeline.
        state.composer_autofocus.set(true);
        state.open_composer(
            None,
            None,
            "A thought".into(),
            crate::review::threads::defaults(app),
        );
        settle(&mut harness);
        to_end(&mut harness);
        let c = find(root, "conversation")
            .unwrap()
            .get_visual_rect_no_clip()
            .center();
        harness.scroll_up(c.x, c.y, 400.0);
        settle(&mut harness);
        let first_top = column_top(root);
        assert!(first_top < top);

        // A #58 link goes through reference resolution. Both PRs are
        // ready when we step through history, with no loading page between.
        let first = (*state.item.get().unwrap()).clone();
        let mut second = first.clone();
        second.id = "other".into();
        let mut pr = pull();
        pr.number = 58;
        second.subject = Some(ItemSubject::PullRequest(pr.clone()));
        app.items.set(vec![first, second.clone()]);
        let navigation_id = resolve_pull_link(app, "https://github.com/criccomini/perch/issues/58");
        settle(&mut harness);
        app.apply_with_review(
            Event::ReviewReady {
                navigation_id,
                scope_gen: 1,
                item: Arc::new(second),
                pull_request: Some(Arc::new(pr)),
                scope: perch_git::Scope::Branch,
                files: Default::default(),
                tree: Default::default(),
                stale_head: None,
                offline: false,
                shown_early: false,
            },
            state,
        );
        app.apply_with_review(
            Event::DiscussionReady {
                item_id: "other".into(),
                discussion: Arc::new(long_discussion()),
                fetched_at: None,
            },
            state,
        );
        settle(&mut harness);
        assert_eq!(column_top(root), top);
        harness.scroll_down(c.x, c.y, 260.0);
        settle(&mut harness);
        let second_top = column_top(root);
        assert!(first_top < second_top && second_top < top);

        // New activity on #57 while away shouldn't redirect Back.
        app.notifications
            .set(vec![notification("2026-09-17T15:00:00Z", true)]);
        let arrows = find(root, "history arrows").unwrap();
        click_on(&mut harness, find(arrows, "back").unwrap());
        settle(&mut harness);
        assert!(state.is_item("wt"));
        assert!(state.focus_card.get().is_none());
        assert_eq!(column_top(root), first_top);
        assert_eq!(state.composer_draft.get(), "A thought");
        assert!(!state.composer_focused.get(), "the draft is off screen");
        assert!(shown(&harness, "Show less"));
        assert_eq!(timeline_cards(&harness), LONG + 5);

        let arrows = find(root, "history arrows").unwrap();
        click_on(&mut harness, find(arrows, "forward").unwrap());
        settle(&mut harness);
        assert!(state.is_item("other"));
        assert_eq!(column_top(root), second_top);
    }

    #[test]
    fn a_reopened_conversation_restores_its_scroll_when_the_threads_arrive_later() {
        let mut discussion = discussion();
        discussion.body = "A paragraph of the description.\n\n".repeat(40);
        let (mut harness, app, state) = short_harness(discussion.clone(), 500.0);
        let root = harness.root_id();
        to_end(&mut harness);
        let scrolled = column_top(root);
        assert!(scrolled < 0.0);

        follow_link(app, state, "https://github.com/criccomini/perch/pull/57");
        settle(&mut harness);
        deliver(app, state, discussion);
        settle(&mut harness);
        state.comment_threads.set(Arc::new(vec![thread()]));
        settle(&mut harness);
        assert_eq!(column_top(root), scrolled);
    }

    #[test]
    fn scrolling_before_a_discussion_arrives_cancels_restoration() {
        let (mut harness, app, state) = short_harness(long_discussion(), 500.0);
        let root = harness.root_id();
        let top = column_top(root);
        to_end(&mut harness);
        assert!(column_top(root) < top);

        follow_link(app, state, "https://github.com/criccomini/perch/pull/57");
        settle(&mut harness);
        let c = find(root, "conversation")
            .unwrap()
            .get_visual_rect_no_clip()
            .center();
        harness.scroll_up(c.x, c.y, 200.0);
        settle(&mut harness);
        deliver(app, state, long_discussion());
        settle(&mut harness);
        assert_eq!(column_top(root), top);
        assert_eq!(state.conversation_scroll.get_untracked(), 0.0);
    }

    #[test]
    fn a_comment_link_waits_for_its_card_beyond_the_first_batch() {
        let (mut harness, app, state) = short_harness(discussion(), 320.0);
        follow_link(
            app,
            state,
            "https://github.com/criccomini/perch/pull/57#issuecomment-1",
        );
        let mut cached = long_discussion();
        cached.comments.remove(0);
        deliver(app, state, cached);
        settle(&mut harness);
        assert_eq!(state.focus_card.get(), None);
        assert_eq!(timeline_cards(&harness), super::BATCH);

        deliver(app, state, long_discussion());
        settle(&mut harness);
        assert_eq!(
            state.focus_card.get(),
            Some(super::CardId::Entry("comment:1".into()))
        );
        assert!(card_shown(&harness, "card:comment", false));
        assert!(state.notified.get().is_none());
    }

    #[test]
    fn an_issue_comment_link_survives_lookup_and_the_first_layout() {
        use crate::backend::{Backend, Command, Event};

        let (mut harness, app, state) = short_harness(discussion(), 320.0);
        let (backend, mut commands) = Backend::recording();
        let url = "https://github.com/criccomini/perch/issues/43#issuecomment-1";
        assert!(crate::ui::open_box::open_link(app, &backend, url));
        let Ok(Command::OpenReference {
            navigation_id,
            kind: None,
            ..
        }) = commands.try_recv()
        else {
            panic!("expected GitHub to resolve the issue number");
        };
        app.apply(Event::OpenReferenceResolved {
            navigation_id,
            kind: perch_core::ItemKind::Issue,
            forge: None,
        });
        let issue = issue();
        let mut item = Item::new(&issue.repo, issue.updated_at);
        item.subject = Some(ItemSubject::Issue(issue.clone()));
        app.apply_with_review(
            Event::IssueReady {
                navigation_id,
                scope_gen: 1,
                item: Arc::new(item),
                issue: Arc::new(issue),
                comments: Arc::new(long_discussion().comments),
                events: Default::default(),
                offline: false,
                fetched_at: None,
            },
            state,
        );
        settle(&mut harness);
        assert_eq!(
            state.focus_card.get(),
            Some(super::CardId::Entry("comment:1".into()))
        );
        assert!(card_shown(&harness, "card:comment", false));
    }

    #[test]
    fn a_review_link_takes_precedence_over_the_saved_code_tab() {
        let (mut harness, app, state) = short_harness(discussion(), 320.0);
        state.show_tab(crate::review::model::ItemTab::Code);
        follow_link(
            app,
            state,
            "https://github.com/criccomini/perch/pull/57#pullrequestreview-9",
        );
        deliver(app, state, long_discussion());
        settle(&mut harness);
        assert_eq!(
            state.focus_card.get(),
            Some(super::CardId::Entry("review:9".into()))
        );
        assert!(card_shown(&harness, "card:review", true));
    }

    #[test]
    fn a_link_follows_a_cached_note_into_its_thread_before_layout() {
        let (mut harness, app, state) = short_harness(discussion(), 320.0);
        let url = "https://github.com/criccomini/perch/pull/57#issuecomment-1";
        follow_link(app, state, url);
        let mut discussion = discussion();
        let remote = perch_core::RemoteId::new("IC_1");
        discussion.comments[0].remote_id = Some(remote.clone());
        deliver(app, state, discussion);
        assert_eq!(
            state.pending_focus_card.get(),
            Some(super::CardId::Entry("comment:1".into()))
        );

        let mut thread = anchored_thread(
            "notes",
            "src/lib.rs",
            1,
            1,
            "2026-09-16T13:00:00Z",
            "Thanks",
            ThreadOrigin::Remote,
        );
        thread.anchor = None;
        thread.resolved = true;
        thread.messages[0].remote_id = Some(remote);
        thread.messages[0].html_url = Some(url.into());
        state.set_comment_threads(Arc::new(vec![thread]));
        settle(&mut harness);
        assert_eq!(
            state.focus_card.get(),
            Some(super::CardId::Thread("notes".into()))
        );
        assert!(card_shown(&harness, "message-row", true));
        assert!(state.notified.get().is_none());
    }

    #[test]
    fn a_reply_link_unfolds_its_thread_and_scrolls_to_the_reply() {
        // GitHub also gives the reply its own review with an empty body.
        for suffix in ["/files#discussion_r32", "#pullrequestreview-9"] {
            let (mut harness, app, state) = short_harness(discussion(), 320.0);
            follow_link(
                app,
                state,
                &format!("https://github.com/criccomini/perch/pull/57{suffix}"),
            );
            let mut discussion = discussion();
            discussion.reviews[0].body.clear();
            discussion.reviews[0].state = "COMMENTED".into();
            discussion.review_comments[0].pull_request_review_id = None;
            discussion.review_comments[0].body = "A long comment.\n\n".repeat(30);
            let mut threads =
                perch_core::comments::project_review_threads(&discussion, "wt", "h", |_, _| None);
            threads[0].resolved = true;
            let id = threads[0].id.clone();
            deliver(app, state, discussion);
            settle(&mut harness);
            assert_eq!(state.focus_card.get(), None);

            state.set_comment_threads(Arc::new(threads));
            settle(&mut harness);
            assert!(!state.is_folded(&id));
            assert_eq!(state.focus_card.get(), Some(super::CardId::Thread(id)));
            let rows = all_named(harness.root_id(), "message-row");
            assert_eq!(rows.len(), 2);
            let reply = rows[1].get_visual_rect_no_clip();
            let viewport = find(harness.root_id(), "conversation")
                .unwrap()
                .get_visual_rect_no_clip();
            assert!(
                viewport.contains(reply.origin()) && reply.y1 <= viewport.y1 + 0.5,
                "reply {reply:?} outside {viewport:?}"
            );
        }
    }

    #[test]
    fn a_comment_link_is_not_overridden_by_saved_conversation_scroll() {
        let (mut harness, app, state) = short_harness(long_discussion(), 320.0);
        let newest = long_comment_at(1);
        // Leave PR #57 scrolled deep down on Conversation so reopening it
        // restores a non-zero saved scroll offset.
        state.conversation_scroll.set(1600.0);
        follow_link(
            app,
            state,
            &format!("https://github.com/criccomini/perch/pull/57#issuecomment-{newest}"),
        );
        deliver(app, state, long_discussion());
        settle(&mut harness);
        assert_eq!(
            state.focus_card.get(),
            Some(super::CardId::Entry(format!("comment:{newest}")))
        );
        assert!(
            card_shown(&harness, "card:comment", true),
            "saved conversation_scroll clobbered the linked comment at the top"
        );
    }

    #[test]
    fn a_same_item_comment_link_jumps_in_place_without_reloading() {
        use crate::backend::{Backend, Command};

        let (mut harness, app, state) = short_harness(long_discussion(), 320.0);
        let newest = long_comment_at(1);
        let (backend, mut commands) = Backend::recording();
        // Clicking a link to an older comment on the open PR jumps directly
        // without issuing OpenReference or resetting the open item.
        assert!(crate::ui::open_box::open_link(
            app,
            &backend,
            "https://github.com/criccomini/perch/pull/57#issuecomment-1"
        ));
        assert!(commands.try_recv().is_err(), "should not reload open PR");
        assert!(state.ready.get(), "page stays ready");
        settle(&mut harness);
        assert_eq!(
            state.focus_card.get(),
            Some(super::CardId::Entry("comment:1".into()))
        );
        assert!(card_shown(&harness, "card:comment", false));

        // GitHub's /issues/N URL also jumps in place when PR #N is open,
        // switching back from Code without tearing down the checkout.
        state.show_tab(crate::review::model::ItemTab::Code);
        settle(&mut harness);
        assert!(crate::ui::open_box::open_link(
            app,
            &backend,
            &format!("https://github.com/criccomini/perch/issues/57#issuecomment-{newest}")
        ));
        assert!(
            commands.try_recv().is_err(),
            "should not ask GitHub for the open PR's kind"
        );
        settle(&mut harness);
        assert_eq!(state.tab.get(), crate::review::model::ItemTab::Conversation);
        assert_eq!(
            state.focus_card.get(),
            Some(super::CardId::Entry(format!("comment:{newest}")))
        );
        assert!(card_shown(&harness, "card:comment", true));

        // A comment not yet in the loaded discussion falls back to OpenReference.
        assert!(crate::ui::open_box::open_link(
            app,
            &backend,
            "https://github.com/criccomini/perch/pull/57#issuecomment-999"
        ));
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::OpenReference { number: 57, .. })
        ));
    }

    #[test]
    fn a_reply_link_unfolds_a_folded_file_card_and_scrolls_to_the_reply() {
        let (mut harness, app, state) = short_harness(discussion(), 320.0);
        let mut d = discussion();
        d.reviews[0].body.clear();
        d.reviews[0].state = "COMMENTED".into();
        d.review_comments[0].body = "A long comment.\n\n".repeat(30);
        // Add a second review comment on the same file so the two threads
        // collapse into a grouped FileThreads card.
        d.review_comments.push(perch_core::ReviewComment {
            id: 33,
            remote_id: Some(perch_core::RemoteId::new("PRRC_33")),
            handle: None,
            reply_handle: None,
            pull_request_review_id: Some(9),
            in_reply_to_id: None,
            user: "bob".into(),
            user_avatar_url: String::new(),
            body: "Another note on the same file.".into(),
            path: d.review_comments[0].path.clone(),
            line: Some(5),
            original_line: Some(5),
            start_line: None,
            original_start_line: None,
            diff_hunk: "@@ -1,6 +1,6 @@\n+a".into(),
            side: perch_core::Side::Right,
            start_side: None,
            commit_id: "h".into(),
            original_commit_id: "h".into(),
            created_at: at("2026-09-16T11:36:00Z"),
            updated_at: None,
            html_url: "https://github.com/criccomini/perch/pull/57#discussion_r33".into(),
            reactions: Default::default(),
            viewer_can_update: false,
            viewer_can_delete: false,
        });
        let mut threads = perch_core::comments::project_review_threads(&d, "wt", "h", |_, _| None);
        assert_eq!(threads.len(), 2);
        for t in &mut threads {
            t.resolved = true;
        }
        let target_id = threads
            .iter()
            .find(|t| t.messages.len() == 2)
            .unwrap()
            .id
            .clone();

        follow_link(
            app,
            state,
            "https://github.com/criccomini/perch/pull/57/files#r32",
        );
        deliver(app, state, d);
        state.set_comment_threads(Arc::new(threads));
        settle(&mut harness);

        assert!(find(harness.root_id(), "card:file").is_some());
        assert!(!state.is_folded(&target_id));
        assert_eq!(
            state.focus_card.get(),
            Some(super::CardId::Thread(target_id))
        );
        let rows = all_named(harness.root_id(), "message-row");
        assert!(rows.len() >= 2);
        let reply = rows.last().unwrap().get_visual_rect_no_clip();
        let viewport = find(harness.root_id(), "conversation")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(
            viewport.contains(reply.origin()) && reply.y1 <= viewport.y1 + 0.5,
            "reply {reply:?} outside {viewport:?}"
        );
    }

    #[test]
    fn a_review_and_reply_link_match_via_remote_id_when_html_url_is_missing() {
        for suffix in ["/files#r32", "#pullrequestreview-9"] {
            let (mut harness, app, state) = short_harness(discussion(), 320.0);
            follow_link(
                app,
                state,
                &format!("https://github.com/criccomini/perch/pull/57{suffix}"),
            );
            let mut d = discussion();
            d.reviews[0].body.clear();
            d.reviews[0].state = "COMMENTED".into();
            // First comment on review 9 is missing from `threads` (e.g.
            // filtered out); the second comment (id 32) is present without html_url.
            d.review_comments[0].pull_request_review_id = Some(9);
            d.review_comments[0].remote_id = Some(perch_core::RemoteId::new("gh:rc:31"));
            d.review_comments[1].remote_id = Some(perch_core::RemoteId::new("gh:rc:32"));
            let mut threads =
                perch_core::comments::project_review_threads(&d, "wt", "h", |_, _| None);
            threads[0].messages.remove(0);
            threads[0].messages[0].html_url = None;
            let id = threads[0].id.clone();

            deliver(app, state, d);
            state.set_comment_threads(Arc::new(threads));
            settle(&mut harness);

            assert_eq!(state.focus_card.get(), Some(super::CardId::Thread(id)));
            assert!(card_shown(&harness, "message-row", true));
        }
    }

    #[test]
    fn a_comment_link_matches_a_cached_inline_comment_only_when_ids_are_shared() {
        use crate::review::notified::jump_to_comment;
        use perch_core::ForgeKind::{BitbucketCloud, BitbucketDataCenter, GitHub, GitLab};
        use perch_forge::web::CommentTarget;

        let state = ReviewState::new();
        let mut d = discussion();
        let inline = &mut d.review_comments[0];
        inline.remote_id = Some(perch_core::RemoteId::new("inline"));
        let target = CommentTarget::Comment(inline.id);
        let mut threads = perch_core::comments::project_review_threads(&d, "wt", "h", |_, _| None);
        threads[0].messages[0].html_url = None;
        state.discussion.set(Some(Arc::new(d)));
        state.set_comment_threads(Arc::new(threads));

        assert!(!jump_to_comment(state, GitHub, target));
        for forge in [GitLab, BitbucketCloud, BitbucketDataCenter] {
            assert!(jump_to_comment(state, forge, target), "{forge:?}");
        }
    }

    #[test]
    fn a_missing_message_falls_back_to_scrolling_its_card() {
        let (mut harness, _app, state) = short_harness(long_discussion(), 320.0);
        let mut old_thread = anchored_thread(
            "old-thread",
            "src/lib.rs",
            1,
            1,
            "2026-09-16T08:00:00Z",
            "Very old thread",
            ThreadOrigin::Remote,
        );
        old_thread.anchor = None;
        state.set_comment_threads(Arc::new(vec![old_thread]));
        settle(&mut harness);

        let card = super::CardId::Thread("old-thread".into());
        state
            .pending_focus_message
            .set(Some(crate::review::model::PendingFocusMessage {
                card: card.clone(),
                message: "missing-message".into(),
                handled: false,
            }));
        state.pending_focus_card.set(Some(card.clone()));
        if let Some(page) = state.conversation_page.get_untracked() {
            page.request_layout();
        }
        settle(&mut harness);

        assert_eq!(state.focus_card.get(), Some(card));
        assert_eq!(state.pending_focus_message.get(), None);
        assert!(card_shown(&harness, "card:thread", false));
    }

    #[test]
    fn scrolling_cancels_pending_focus_even_when_notified_is_cleared() {
        let (mut harness, _app, state) = short_harness(long_discussion(), 320.0);
        crate::review::notified::go_to(state, super::CardId::Entry("comment:1".into()));
        assert!(state.notified.get().is_none());
        assert!(state.pending_focus_card.get().is_some());

        let viewport = find(harness.root_id(), "conversation")
            .unwrap()
            .get_visual_rect_no_clip();
        harness.scroll_down(viewport.center().x, viewport.center().y, 40.0);
        settle(&mut harness);
        assert_eq!(state.pending_focus_card.get(), None);
        assert_eq!(state.focus_card.get(), None);
    }

    #[test]
    fn a_comment_link_does_not_apply_to_a_different_item() {
        let (mut harness, _app, state) = short_harness(long_discussion(), 320.0);
        let other = perch_core::SubjectKey::new(
            "criccomini/perch".parse().unwrap(),
            perch_core::ItemKind::PullRequest,
            999,
        );
        crate::review::notified::follow_comment(
            state,
            perch_core::ForgeKind::GitHub,
            other,
            perch_forge::web::CommentTarget::Comment(1),
        );
        settle(&mut harness);
        assert_eq!(state.focus_card.get(), None);
        assert!(state.notified.get().is_none());
    }

    /// The page painted from the cache waits; GitHub's answer brings the
    /// comment that woke the reader, and the page goes to it.
    #[test]
    fn an_unread_notification_opens_on_the_comment_that_woke_the_reader() {
        let (mut harness, app, state) = opened_from(notification("2026-09-18T09:00:20Z", true));
        let column = find(harness.root_id(), "conversation column").unwrap();
        let top = column.get_visual_rect_no_clip().y0;
        assert_eq!(state.focus_card.get(), None, "the cached page is older");

        deliver(app, state, with_new_comment());
        settle(&mut harness);

        assert_eq!(
            state.focus_card.get(),
            Some(crate::review::doc::CardId::Entry("comment:2".into()))
        );
        assert!(
            column.get_visual_rect_no_clip().y0 < top,
            "the page did not move"
        );
        assert!(
            card_shown(&harness, "card:comment", true),
            "the new comment is not in view"
        );
        assert!(state.notified.get().is_none(), "the open is done");
    }

    /// What woke the reader is not always on the page: after the wait,
    /// the newest card there is.
    #[test]
    fn a_wait_out_goes_to_the_newest_card_the_page_has() {
        let (mut harness, _, state) = opened_from(notification("2026-09-18T09:00:20Z", true));
        crate::review::notified::settle(state, &super::cards(state), true);
        settle(&mut harness);
        assert!(
            matches!(
                state.focus_card.get(),
                Some(crate::review::doc::CardId::Entry(id)) if id.starts_with("event:merged")
            ),
            "{:?}",
            state.focus_card.get()
        );
        assert!(card_shown(&harness, "card:event", true));
    }

    /// A read notification opens where the reader left the page, and so
    /// does one the reader scrolled before GitHub answered.
    #[test]
    fn a_read_notification_or_a_scroll_first_leaves_the_page_alone() {
        let (mut harness, app, state) = opened_from(notification("2026-09-18T09:00:20Z", false));
        deliver(app, state, with_new_comment());
        settle(&mut harness);
        assert_eq!(state.focus_card.get(), None);

        let (mut harness, app, state) = opened_from(notification("2026-09-18T09:00:20Z", true));
        let viewport = find(harness.root_id(), "conversation")
            .unwrap()
            .get_visual_rect_no_clip();
        harness.scroll_down(viewport.center().x, viewport.center().y, 40.0);
        deliver(app, state, with_new_comment());
        settle(&mut harness);
        assert_eq!(state.focus_card.get(), None);
        assert!(state.notified.get().is_none());
    }

    /// An item last left on Code opens on Conversation for the update.
    #[test]
    fn an_unread_notification_opens_on_conversation_from_code() {
        let thread = notification("2026-09-18T09:00:20Z", true);
        let (mut harness, app, state) = app_harness_prepared(
            crate::backend::Backend::detached(),
            discussion(),
            move |state| {
                state.show_tab(crate::review::model::ItemTab::Code);
                crate::review::notified::follow(state, &thread);
            },
        );
        harness.set_size(1400.0, 500.0);
        settle(&mut harness);
        assert!(find(harness.root_id(), "conversation").is_none());

        deliver(app, state, with_new_comment());
        settle(&mut harness);
        assert_eq!(state.tab.get(), crate::review::model::ItemTab::Conversation);
        assert!(
            card_shown(&harness, "card:comment", true),
            "the new comment is not in view"
        );
    }

    /// A streaming step in a collapsed thread does not wake the timeline,
    /// description, empty-state style, or another thread's message list.
    #[test]
    fn streaming_agent_step_in_collapsed_thread_does_not_repaint_conversation() {
        let (mut harness, _app, state) = app_harness();
        let when = at("2026-09-18T10:00:00Z");
        let idle = CommentThread {
            id: "t-idle".into(),
            worktree_id: "wt".into(),
            origin: ThreadOrigin::Local,
            remote: None,
            anchor: None,
            outdated: false,
            resolved: false,
            can_resolve: false,
            created_at: when,
            messages: vec![CommentMessage {
                id: "m-idle".into(),
                thread_id: "t-idle".into(),
                origin: ThreadOrigin::Local,
                author: Author::User,
                body: "Idle question".into(),
                created_at: when,
                run: None,
                remote_id: None,
                handle: None,
                html_url: None,
                diff_hunk: None,
                reactions: Default::default(),
            }],
        };
        let live = CommentThread {
            id: "t-live".into(),
            worktree_id: "wt".into(),
            origin: ThreadOrigin::Local,
            remote: None,
            anchor: None,
            outdated: false,
            resolved: false,
            can_resolve: false,
            created_at: at("2026-09-18T10:01:00Z"),
            messages: vec![CommentMessage {
                id: "m-live".into(),
                thread_id: "t-live".into(),
                origin: ThreadOrigin::Local,
                author: Author::User,
                body: "Streaming question".into(),
                created_at: at("2026-09-18T10:01:00Z"),
                run: Some(Box::new(RunRecord {
                    id: "run-live".into(),
                    status: RunStatus::Running,
                    backend: "claude-code".into(),
                    model: "sonnet".into(),
                    effort: "high".into(),
                    queued_at: at("2026-09-18T10:01:00Z"),
                    started_at: Some(at("2026-09-18T10:01:01Z")),
                    ..RunRecord::default()
                })),
                remote_id: None,
                handle: None,
                html_url: None,
                diff_hunk: None,
                reactions: Default::default(),
            }],
        };
        state.toggle_fold("t-live");
        state.set_comment_threads(Arc::new(vec![idle, live]));
        settle(&mut harness);
        harness.clear_paint_request();

        state.apply_run_event(
            "run-live",
            &perch_agent::RunEvent::Text("Still thinking".into()),
        );
        harness.rebuild();

        assert!(!harness.paint_requested());
    }

    fn anchored_thread(
        id: &str,
        path: &str,
        start: u32,
        end: u32,
        when: &str,
        body: &str,
        origin: ThreadOrigin,
    ) -> CommentThread {
        CommentThread {
            id: id.into(),
            worktree_id: "wt".into(),
            origin,
            remote: None,
            anchor: Some(Anchor {
                path: path.into(),
                start_line: start,
                line: end,
                side: Side::Right,
                commit_sha: "h".into(),
            }),
            outdated: false,
            resolved: false,
            can_resolve: false,
            created_at: at(when),
            messages: vec![CommentMessage {
                id: format!("{id}-m0"),
                thread_id: id.into(),
                origin,
                author: Author::User,
                body: body.into(),
                created_at: at(when),
                run: None,
                remote_id: None,
                handle: None,
                html_url: None,
                diff_hunk: None,
                reactions: Default::default(),
            }],
        }
    }

    fn numbered_loaded_file(path: &str, lines: usize) -> crate::review::model::LoadedFile {
        let head: String = (1..=lines)
            .map(|i| format!("let line_{i} = {i};\n"))
            .collect();
        crate::backend::build_loaded_file(
            path.into(),
            head,
            String::new(),
            Some(perch_git::ChangeStatus::Added),
            false,
            perch_git::Scope::Branch,
            String::new(),
        )
    }

    #[test]
    fn a_conversation_line_starts_a_separate_review_draft_under_the_clicked_row() {
        use crate::backend::Command;
        use crate::review::model::{Destination, ItemTab};

        let path = "src/retention_iterator.rs";
        let (backend, mut commands) = crate::backend::Backend::recording();
        let (mut harness, _, state) = app_harness_prepared(backend, discussion(), |state| {
            state.pull_request.set(Some(Arc::new(PullRequest {
                state: "open".into(),
                merged: false,
                ..pull()
            })));
            state.composer_autofocus.set(true);
            state.comment_threads.set(Arc::new(vec![
                anchored_thread(
                    "first",
                    path,
                    282,
                    298,
                    "2026-09-16T13:00:00Z",
                    "one",
                    ThreadOrigin::Remote,
                ),
                anchored_thread(
                    "second",
                    path,
                    310,
                    310,
                    "2026-09-16T13:01:00Z",
                    "two",
                    ThreadOrigin::Remote,
                ),
            ]));
        });
        let head: String = (1..=310).map(|i| format!("let x = {i};\n")).collect();
        let base = "removed\n".repeat(89) + &head.replace("let x = 284;", "old");
        let file = crate::backend::build_loaded_file(
            path.into(),
            head,
            base,
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            String::new(),
        );
        state.finish_load(path, Arc::new(file));
        settle(&mut harness);
        let root = harness.root_id();
        let card = find(root, "card:file").unwrap();
        let lines = find(card, "thread-lines").unwrap();
        to_top(&mut harness, lines);
        let number = |n| find(lines, &format!("Label: \"{n}\"")).unwrap();
        let row = number(284);
        let plus_for = |n| {
            let gutter = all_named(lines, "snippet-gutter")
                .into_iter()
                .find(|g| find(*g, &format!("Label: \"{n}\"")).is_some())
                .unwrap();
            find(gutter, "snippet-plus").unwrap()
        };
        let plus = plus_for(284);
        assert!(plus.is_hidden());
        let point = row.get_visual_rect_no_clip().center();
        harness.pointer_move(point.x + 120.0, point.y);
        settle(&mut harness);
        assert!(!plus.is_hidden());
        click_on(&mut harness, row);
        settle(&mut harness);

        let anchor = Anchor {
            path: path.into(),
            start_line: 284,
            line: 284,
            side: Side::Right,
            commit_sha: "h".into(),
        };
        let composer = state.composer.get().unwrap();
        assert_eq!(composer.anchor.as_ref(), Some(&anchor));
        assert_eq!(composer.thread_id, None);
        assert_eq!(state.tab.get(), ItemTab::Conversation);
        assert!(!state.composer_in_code());
        let editor = find(lines, "composer-box").expect("a box inside the snippet");
        assert_eq!(all_named(root, "composer-box"), vec![editor]);
        let rect = editor.get_visual_rect_no_clip();
        assert!(row.get_visual_rect_no_clip().y1 <= rect.y0);
        assert!(rect.y1 <= number(285).get_visual_rect_no_clip().y0);

        // A destination change and a second click leave the text intact.
        assert!(harness.is_focused(state.composer_box.get().unwrap()));
        harness.dispatch_event(key_a());
        state
            .composer
            .update(|c| c.as_mut().unwrap().destination = Destination::GitHub);
        settle(&mut harness);
        click_on(&mut harness, row);
        assert_eq!(state.composer_draft.get(), "a");
        assert_eq!(find(lines, "composer-box"), Some(editor));
        assert!(find(editor, "Add to review").is_some());
        while commands.try_recv().is_ok() {}
        click_on(&mut harness, find(editor, "composer-send").unwrap());
        settle(&mut harness);
        assert!(matches!(commands.try_recv(), Ok(Command::SaveDraft {
            thread_id: None, anchor: Some(on), body, editing: None, ..
        }) if on == anchor && body == "a"));
        assert!(state.composer.get().is_none());
        assert!(find(lines, "composer-box").is_none());

        // The hover button on a removal in the same range uses the base.
        let point = number(373).get_visual_rect_no_clip().center();
        harness.pointer_move(point.x, point.y);
        settle(&mut harness);
        click_on(&mut harness, plus_for(373));
        let composer = state.composer.get().unwrap();
        assert_eq!(composer.destination, Destination::GitHub);
        assert_eq!(
            composer.anchor,
            Some(Anchor {
                side: Side::Left,
                start_line: 373,
                line: 373,
                ..anchor
            })
        );
    }

    #[test]
    fn an_expanded_conversation_line_keeps_its_draft_when_folded_away() {
        let (mut harness, _, state) = app_harness();
        let path = "src/manifest.rs";
        state.finish_load(path, Arc::new(numbered_loaded_file(path, 60)));
        settle(&mut harness);
        let root = harness.root_id();
        let lines = find(root, "thread-lines").unwrap();
        let more = find(lines, "thread-lines-more").unwrap();
        to_top(&mut harness, lines);
        click_on(&mut harness, more);
        settle(&mut harness);
        let gutter = all_named(lines, "snippet-gutter")
            .into_iter()
            .find(|g| find(*g, "Label: \"56\"").is_some())
            .unwrap();
        gutter.request_focus();
        settle(&mut harness);
        harness.dispatch_event(key(
            floem::prelude::Code::Enter,
            floem::prelude::NamedKey::Enter,
            floem::prelude::Modifiers::empty(),
            false,
        ));
        settle(&mut harness);
        assert!(find(lines, "composer-box").is_some());
        state.composer_draft.set("Keep this".into());
        click_on(&mut harness, more);
        settle(&mut harness);
        assert!(find(lines, "composer-box").is_none());
        assert_eq!(all_named(root, "composer-box").len(), 1);
        assert!(find(find(root, "composer-box").unwrap(), "src/manifest.rs:56").is_some());
        assert_eq!(state.composer_draft.get(), "Keep this");
        let composer = state.composer.get().unwrap();
        assert_eq!(composer.thread_id, None);
        assert_eq!(composer.anchor.unwrap().label(), "src/manifest.rs:56");
    }

    #[test]
    fn a_conversation_line_in_a_forge_hunk_keeps_the_hunks_side_and_revision() {
        let (mut harness, _, state) =
            app_harness_prepared(crate::backend::Backend::detached(), discussion(), |state| {
                let mut t = thread();
                let anchor = t.anchor.as_mut().unwrap();
                anchor.side = Side::Left;
                anchor.commit_sha = "reviewed".into();
                let root = &mut t.messages[0];
                root.origin = ThreadOrigin::Remote;
                root.remote_id = Some(perch_core::RemoteId::new("gh:rc:33"));
                root.diff_hunk = Some("@@ -57,2 +48,2 @@\n context\n-old\n+new".into());
                state.comment_threads.set(Arc::new(vec![t]));
                state.scope.set(perch_git::Scope::Commit {
                    sha: "other".into(),
                });
            });
        let lines = find(harness.root_id(), "thread-lines").unwrap();
        to_top(&mut harness, lines);
        for (n, side) in [(48, Side::Right), (58, Side::Left), (49, Side::Right)] {
            let number = find(lines, &format!("Label: \"{n}\"")).unwrap();
            click_on(&mut harness, number);
            settle(&mut harness);
            let c = state.composer.get().unwrap();
            assert_eq!(
                c.anchor,
                Some(Anchor {
                    path: "src/manifest.rs".into(),
                    start_line: n,
                    line: n,
                    side,
                    commit_sha: "reviewed".into(),
                })
            );
            assert!(c.picked.is_none());
            assert_eq!(all_named(harness.root_id(), "composer-box").len(), 1);
        }
    }

    #[test]
    fn interleaved_multi_file_review_groups_each_file_while_events_break_runs() {
        use super::{group_entries, TimelineEntry};
        use crate::review::timeline::Card;

        // Oldest first, as `timeline` produces them:
        // Run 1 (interleaved across vfs_uring.rs and cache.rs):
        //   t1: vfs_uring.rs:10 at 10:00
        //   t2: cache.rs:5      at 10:01
        //   t3: vfs_uring.rs:50 at 10:02
        //   t4: cache.rs:20     at 10:03
        // Intervening commit event at 11:00
        // Run 2 (newer comment on vfs_uring.rs after the commit):
        //   t5: vfs_uring.rs:80 at 12:00
        let cards = vec![
            Card::Thread(anchored_thread(
                "t1",
                "src/vfs_uring.rs",
                10,
                12,
                "2026-09-16T10:00:00Z",
                "first",
                ThreadOrigin::Remote,
            )),
            Card::Thread(anchored_thread(
                "t2",
                "src/cache.rs",
                5,
                6,
                "2026-09-16T10:01:00Z",
                "cache low",
                ThreadOrigin::Remote,
            )),
            Card::Thread(anchored_thread(
                "t3",
                "src/vfs_uring.rs",
                50,
                52,
                "2026-09-16T10:02:00Z",
                "second",
                ThreadOrigin::Remote,
            )),
            Card::Thread(anchored_thread(
                "t4",
                "src/cache.rs",
                20,
                22,
                "2026-09-16T10:03:00Z",
                "cache high",
                ThreadOrigin::Remote,
            )),
            Card::Event(PullEvent::new(
                PullEventKind::Committed {
                    sha: "abcdef1".into(),
                    author: "chris".into(),
                    login: "chris".into(),
                    subject: "Fix cache".into(),
                },
                at("2026-09-16T11:00:00Z"),
                "chris",
            )),
            Card::Thread(anchored_thread(
                "t5",
                "src/vfs_uring.rs",
                80,
                82,
                "2026-09-16T12:00:00Z",
                "after commit",
                ThreadOrigin::Remote,
            )),
        ];

        let entries = group_entries(&cards, |_| true);
        assert_eq!(entries.len(), 4);
        assert!(
            matches!(&entries[0], TimelineEntry::Card(card) if matches!(card.as_ref(), Card::Thread(t) if t.id == "t5")),
            "newer thread after the commit stays its own card at the top"
        );
        assert!(
            matches!(&entries[1], TimelineEntry::Card(card) if matches!(card.as_ref(), Card::Event(_)))
        );
        match &entries[2] {
            TimelineEntry::FileThreads(group) => {
                assert_eq!(group.path, "src/cache.rs");
                let ids: Vec<&str> = group.threads.iter().map(|t| t.id.as_str()).collect();
                assert_eq!(ids, vec!["t2", "t4"], "sorted top-to-bottom by line");
            }
            other => panic!("expected cache.rs file group, got {other:?}"),
        }
        match &entries[3] {
            TimelineEntry::FileThreads(group) => {
                assert_eq!(group.path, "src/vfs_uring.rs");
                let ids: Vec<&str> = group.threads.iter().map(|t| t.id.as_str()).collect();
                assert_eq!(ids, vec!["t1", "t3"], "sorted top-to-bottom by line");
            }
            other => panic!("expected vfs_uring.rs file group, got {other:?}"),
        }
    }

    #[test]
    fn consecutive_threads_on_same_file_group_into_one_file_card_in_line_order() {
        use crate::backend::Command;
        use crate::review::model::ItemTab;

        let (backend, mut commands) = crate::backend::Backend::recording();
        let (mut harness, _, state) = app_harness_prepared(backend, discussion(), |state| {
            // Two consecutive findings on the same file: line 50 is newer
            // than line 10, so newest-first would have reversed them without
            // file grouping.
            state.comment_threads.set(Arc::new(vec![
                anchored_thread(
                    "t-low",
                    "src/vfs_uring.rs",
                    10,
                    12,
                    "2026-09-16T13:00:00Z",
                    "earlier line finding",
                    ThreadOrigin::Remote,
                ),
                anchored_thread(
                    "t-high",
                    "src/vfs_uring.rs",
                    50,
                    52,
                    "2026-09-16T13:01:00Z",
                    "later line finding",
                    ThreadOrigin::Remote,
                ),
            ]));
        });
        settle(&mut harness);

        // Only one OpenFile request for the grouped file card.
        let mut opens = Vec::new();
        while let Ok(cmd) = commands.try_recv() {
            if let Command::OpenFile { path, .. } = cmd {
                opens.push(path);
            }
        }
        assert_eq!(
            opens
                .iter()
                .filter(|p| p.as_str() == "src/vfs_uring.rs")
                .count(),
            1,
            "the grouped file card should load its file once: {opens:?}"
        );

        state.finish_load(
            "src/vfs_uring.rs",
            Arc::new(numbered_loaded_file("src/vfs_uring.rs", 60)),
        );
        settle(&mut harness);

        let cards = cards_in_order(&harness);
        assert_eq!(
            cards.iter().filter(|c| c.as_str() == "card:file").count(),
            1,
            "expected one grouped file card: {cards:?}"
        );
        assert_eq!(
            cards.iter().filter(|c| c.as_str() == "card:thread").count(),
            0,
            "grouped threads should not render as standalone thread cards: {cards:?}"
        );

        let file_card = find(harness.root_id(), "card:file").unwrap();
        let mut all = Vec::new();
        names(file_card, &mut all);
        let text = all.join("\n");
        assert!(text.contains("thread-path - Label: \"src/vfs_uring.rs\""));
        assert!(text.contains("file-threads-count - Label: \"2 comments\""));
        assert!(text.contains("Label: \"37 hidden lines\""));

        let nested = all_named(file_card, "nested-thread");
        assert_eq!(nested.len(), 2);
        let top_rect = nested[0].get_visual_rect_no_clip();
        let bot_rect = nested[1].get_visual_rect_no_clip();
        assert!(
            top_rect.y1 <= bot_rect.y0,
            "line 10 thread should sit above line 50 thread: {top_rect:?} vs {bot_rect:?}"
        );
        let mut top_names = Vec::new();
        names(nested[0], &mut top_names);
        assert!(
            top_names.join("\n").contains("earlier line finding"),
            "first nested thread should be the earlier line"
        );
        let mut bot_names = Vec::new();
        names(nested[1], &mut bot_names);
        assert!(
            bot_names.join("\n").contains("later line finding"),
            "second nested thread should be the later line"
        );

        // Clicking the hidden-lines divider opens Code on the already-loaded
        // file and scrolls the editor to line 50 (0-based 49).
        let divider = find(file_card, "file-threads-divider").expect("divider");
        to_top(&mut harness, divider);
        click_on(&mut harness, divider);
        settle(&mut harness);
        assert_eq!(state.tab.get(), ItemTab::Code);
        assert_eq!(state.active.get().as_deref(), Some("src/vfs_uring.rs"));
        assert_eq!(state.jump_to_line.get(), None, "the editor took the jump");
        let place = state
            .file_places
            .with(|places| places.get("src/vfs_uring.rs").cloned())
            .expect("the editor recorded its scrolled place");
        assert!(
            place.y > 0.0,
            "the editor did not scroll down toward line 50: {place:?}"
        );
    }

    #[test]
    fn file_card_folds_whole_file_and_individual_threads_independently() {
        let (mut harness, _, state) =
            app_harness_prepared(crate::backend::Backend::detached(), discussion(), |state| {
                state.comment_threads.set(Arc::new(vec![
                    anchored_thread(
                        "t1",
                        "src/vfs_uring.rs",
                        10,
                        12,
                        "2026-09-16T13:00:00Z",
                        "first note",
                        ThreadOrigin::Remote,
                    ),
                    anchored_thread(
                        "t2",
                        "src/vfs_uring.rs",
                        50,
                        52,
                        "2026-09-16T13:01:00Z",
                        "second note",
                        ThreadOrigin::Remote,
                    ),
                ]));
            });
        state.finish_load(
            "src/vfs_uring.rs",
            Arc::new(numbered_loaded_file("src/vfs_uring.rs", 60)),
        );
        settle(&mut harness);

        let file_card = find(harness.root_id(), "card:file").unwrap();
        assert_eq!(all_named(file_card, "thread-messages").len(), 2);
        assert!(find(file_card, "file-threads-divider").is_some());

        // Folding the second thread hides its code but keeps the line gap
        // between the open comment and the collapsed row.
        state.toggle_fold("t2");
        settle(&mut harness);
        let file_card = find(harness.root_id(), "card:file").unwrap();
        assert_eq!(all_named(file_card, "thread-lines").len(), 1);
        let divider = find(file_card, "file-threads-divider").expect("gap before folded thread");
        assert!(find(divider, "37 hidden lines").is_some());
        let nested = all_named(file_card, "nested-thread");
        assert!(find(nested[0], "thread-messages").is_some());
        assert!(find(nested[1], "collapsed-row").is_some());
        let gap = divider.get_visual_rect_no_clip();
        assert!(nested[0].get_visual_rect_no_clip().y1 <= gap.y0);
        assert!(gap.y1 <= nested[1].get_visual_rect_no_clip().y0);

        // The code above an open thread already separates it from leading
        // folded rows.
        state.toggle_fold("t2");
        state.toggle_fold("t1");
        settle(&mut harness);
        let file_card = find(harness.root_id(), "card:file").unwrap();
        assert_eq!(all_named(file_card, "collapsed-row").len(), 1);
        assert_eq!(all_named(file_card, "thread-messages").len(), 1);
        assert!(
            find(file_card, "file-threads-divider").is_none(),
            "no divider once the first thread's snippet is folded away"
        );

        // Clicking the file card header chevron collapses the entire file card.
        let header = find(file_card, "file-threads-header").unwrap();
        let chevron = find(header, "thread-chevron").unwrap();
        to_top(&mut harness, chevron);
        click_on(&mut harness, chevron);
        settle(&mut harness);
        let file_card = find(harness.root_id(), "card:file").unwrap();
        assert!(all_named(file_card, "nested-thread").is_empty());

        // Clicking it again re-opens the file card preserving t1's fold.
        let header = find(file_card, "file-threads-header").unwrap();
        let chevron = find(header, "thread-chevron").unwrap();
        click_on(&mut harness, chevron);
        settle(&mut harness);
        let file_card = find(harness.root_id(), "card:file").unwrap();
        assert_eq!(all_named(file_card, "collapsed-row").len(), 1);
        assert_eq!(all_named(file_card, "thread-messages").len(), 1);
    }

    #[test]
    fn all_settled_threads_collapse_file_card_and_show_thread_unfolds_target() {
        let (mut harness, _, state) =
            app_harness_prepared(crate::backend::Backend::detached(), discussion(), |state| {
                state.comment_threads.set(Arc::new(vec![
                    anchored_thread(
                        "t1",
                        "src/vfs_uring.rs",
                        10,
                        12,
                        "2026-09-16T13:00:00Z",
                        "first settled",
                        ThreadOrigin::Local,
                    ),
                    anchored_thread(
                        "t2",
                        "src/vfs_uring.rs",
                        50,
                        52,
                        "2026-09-16T13:01:00Z",
                        "second settled",
                        ThreadOrigin::Local,
                    ),
                ]));
            });
        settle(&mut harness);

        // Settling only t1 folds t1 inside the open file card while t2 stays open.
        state.settled_findings.set(["t1".to_string()].into());
        settle(&mut harness);
        let file_card = find(harness.root_id(), "card:file").unwrap();
        assert_eq!(all_named(file_card, "resolved-row").len(), 1);
        assert_eq!(all_named(file_card, "thread-messages").len(), 1);

        // Settling t2 too collapses the whole file card to its header with
        // Show resolved.
        state
            .settled_findings
            .set(["t1".to_string(), "t2".to_string()].into());
        settle(&mut harness);
        let file_card = find(harness.root_id(), "card:file").unwrap();
        assert!(all_named(file_card, "nested-thread").is_empty());
        assert!(shown(&harness, "Label: \"Show resolved\""));

        // Jumping to t1 from the review popover / Agents dropdown unfolds
        // the file card and opens t1 while keeping t2 folded.
        crate::ui::agents::show_thread(state, "t1");
        settle(&mut harness);
        settle(&mut harness);
        assert!(!state.is_folded("t1"));
        assert!(state.is_folded("t2"));
        assert_eq!(
            state.focus_card.get_untracked(),
            Some(crate::review::doc::CardId::Thread("t1".into()))
        );
        let file_card = find(harness.root_id(), "card:file").unwrap();
        assert_eq!(all_named(file_card, "thread-messages").len(), 1);
        assert_eq!(all_named(file_card, "resolved-row").len(), 1);

        // Clicking Hide resolved on the file header folds the whole file card back.
        let header = find(file_card, "file-threads-header").unwrap();
        let toggle = find(header, "resolved-toggle").unwrap();
        to_top(&mut harness, toggle);
        click_on(&mut harness, toggle);
        settle(&mut harness);
        let file_card = find(harness.root_id(), "card:file").unwrap();
        assert!(all_named(file_card, "nested-thread").is_empty());
    }

    #[test]
    fn streaming_in_sibling_thread_keeps_composer_and_does_not_repaint_folded_file_card() {
        let (mut harness, _, state) =
            app_harness_prepared(crate::backend::Backend::detached(), discussion(), |state| {
                let t1 = anchored_thread(
                    "t1",
                    "src/vfs_uring.rs",
                    10,
                    12,
                    "2026-09-16T13:00:00Z",
                    "question one",
                    ThreadOrigin::Local,
                );
                let mut t2 = anchored_thread(
                    "t2",
                    "src/vfs_uring.rs",
                    50,
                    52,
                    "2026-09-16T13:01:00Z",
                    "question two",
                    ThreadOrigin::Local,
                );
                t2.messages[0].run = Some(Box::new(RunRecord {
                    id: "run-sibling".into(),
                    status: RunStatus::Running,
                    backend: "claude-code".into(),
                    model: "sonnet".into(),
                    effort: "high".into(),
                    queued_at: at("2026-09-16T13:01:00Z"),
                    started_at: Some(at("2026-09-16T13:01:01Z")),
                    ..RunRecord::default()
                }));
                state.comment_threads.set(Arc::new(vec![t1, t2]));
            });
        settle(&mut harness);

        // Open a follow-up composer in t1, then stream into sibling t2:
        // t1's composer box stays the exact same ViewId.
        state.open_composer(
            Some("t1".into()),
            Some(Anchor {
                path: "src/vfs_uring.rs".into(),
                start_line: 10,
                line: 12,
                side: Side::Right,
                commit_sha: "h".into(),
            }),
            String::new(),
            (
                perch_agent::Backend::ClaudeCode,
                "sonnet".into(),
                perch_agent::Effort::Medium,
            ),
        );
        settle(&mut harness);
        let before = find(harness.root_id(), "composer-box").expect("composer open in t1");
        state.apply_run_event(
            "run-sibling",
            &perch_agent::RunEvent::Text("Still thinking".into()),
        );
        settle(&mut harness);
        assert_eq!(find(harness.root_id(), "composer-box"), Some(before));

        // Close composer and fold the whole file card: streaming in t2 does
        // not request a Conversation repaint.
        state.close_composer();
        let file_card = find(harness.root_id(), "card:file").unwrap();
        let header = find(file_card, "file-threads-header").unwrap();
        let chevron = find(header, "thread-chevron").unwrap();
        to_top(&mut harness, chevron);
        click_on(&mut harness, chevron);
        settle(&mut harness);
        harness.clear_paint_request();

        state.apply_run_event(
            "run-sibling",
            &perch_agent::RunEvent::Text("More tokens".into()),
        );
        harness.rebuild();
        assert!(!harness.paint_requested());
    }

    #[test]
    fn grouped_file_card_goes_dark_with_the_system() {
        let (mut harness, _, state) =
            app_harness_prepared(crate::backend::Backend::detached(), discussion(), |state| {
                let mut resolved = anchored_thread(
                    "t-resolved",
                    "src/vfs_uring.rs",
                    5,
                    6,
                    "2026-09-16T13:00:00Z",
                    "already handled",
                    ThreadOrigin::Remote,
                );
                resolved.resolved = true;
                let remote_open = anchored_thread(
                    "t-remote",
                    "src/vfs_uring.rs",
                    10,
                    12,
                    "2026-09-16T13:01:00Z",
                    "remote comment",
                    ThreadOrigin::Remote,
                );
                let local_open = anchored_thread(
                    "t-local",
                    "src/vfs_uring.rs",
                    50,
                    52,
                    "2026-09-16T13:02:00Z",
                    "local question",
                    ThreadOrigin::Local,
                );
                let manual_fold = anchored_thread(
                    "t-folded",
                    "src/vfs_uring.rs",
                    55,
                    56,
                    "2026-09-16T13:03:00Z",
                    "manually folded",
                    ThreadOrigin::Local,
                );
                state.comment_threads.set(Arc::new(vec![
                    resolved,
                    remote_open,
                    local_open,
                    manual_fold,
                ]));
            });
        state.toggle_fold("t-folded");
        state.finish_load(
            "src/vfs_uring.rs",
            Arc::new(numbered_loaded_file("src/vfs_uring.rs", 60)),
        );
        settle(&mut harness);
        let left = crate::theme::dark_check::light_left(&mut harness);
        assert!(
            left.is_empty(),
            "light colours left in dark:\n{}",
            left.join("\n")
        );
    }

    #[test]
    fn comment_filter_follows_a_mixed_file_between_conversation_and_code() {
        use crate::review::model::{CommentFilter, ItemTab};

        let path = "src/cache.rs";
        let (mut harness, _, state) =
            app_harness_prepared(crate::backend::Backend::detached(), discussion(), |state| {
                let note = |id, path, line, body| {
                    anchored_thread(
                        id,
                        path,
                        line,
                        line,
                        "2026-09-17T18:00:00Z",
                        body,
                        ThreadOrigin::Remote,
                    )
                };
                let mut general = thread();
                general.anchor = None;
                state.set_comment_threads(Arc::new(vec![
                    note("prod", path, 3, "production note"),
                    note("unit", path, 9, "unit test note"),
                    note("integration", "tests/cache.rs", 1, "integration test note"),
                    general,
                ]));
            });
        state.finish_load(path, Arc::new(numbered_loaded_file(path, 12)));
        settle(&mut harness);
        assert!(!shown(&harness, "comment-filter-bar"));
        state.set_test_threads(Arc::new(["unit".into(), "integration".into()].into()));
        settle(&mut harness);
        assert!(shown(&harness, "comment-filter-bar"));
        assert!(shown(&harness, "All  3"));
        assert!(shown(&harness, "Tests  2"));
        assert!(shown(&harness, "Non-test  1"));
        let pick = |h: &mut HeadlessHarness, name| {
            let id = find(h.root_id(), name).unwrap_or_else(|| panic!("missing {name}"));
            click_on(h, id);
            settle(h);
        };
        let bar = find(harness.root_id(), "comment-filter-bar").unwrap();
        to_top(&mut harness, bar);
        pick(&mut harness, "comment-filter:Non-test");
        assert_eq!(state.comment_filter.get(), CommentFilter::NonTest);
        assert!(shown(&harness, "1 of 2 comments"));
        assert!(shown(&harness, "production note"));
        assert!(!shown(&harness, "unit test note"));
        assert!(!shown(&harness, "tests/cache.rs"));
        assert!(shown(&harness, "card:thread"), "general discussion stays");
        assert!(shown(&harness, "card:comment"));

        state.open_tab(path);
        state.show_tab(ItemTab::Code);
        settle(&mut harness);
        assert!(shown(&harness, "Non-test · 1 of 3"));
        let file = state.active_file().unwrap();
        assert!(state.thread_ending_at(&file, 2).is_some());
        assert!(state.thread_ending_at(&file, 8).is_none());
        assert_eq!(state.cards_in(path).len(), 1);
        assert!(shown(&harness, "production note"));
        assert!(!shown(&harness, "unit test note"));
        pick(&mut harness, "comment-filter-menu");
        pick(&mut harness, "menu-row:Tests");
        assert_eq!(state.comment_filter.get(), CommentFilter::Tests);
        assert!(state.thread_ending_on(&file, Side::Right, 2).is_none());
        assert!(state.thread_ending_on(&file, Side::Right, 8).is_some());
        assert!(!shown(&harness, "production note"));
        assert!(shown(&harness, "unit test note"));

        state.show_tab(ItemTab::Conversation);
        settle(&mut harness);
        assert!(shown(&harness, "unit test note"));
        assert!(shown(&harness, "integration test note"));
        assert!(!shown(&harness, "production note"));
        let file_card = find(harness.root_id(), "card:file").unwrap();
        let pill = find(file_card, "test-code-pill").unwrap();
        to_top(&mut harness, pill);
        click_on(&mut harness, pill);
        settle(&mut harness);
        assert_eq!(state.comment_filter.get(), CommentFilter::All);
        assert!(
            !state.is_folded("unit"),
            "badge click did not fold the thread"
        );
        assert!(shown(&harness, "2 comments"));
        assert!(shown(&harness, "production note"));
        let pill = find(harness.root_id(), "test-code-pill").unwrap();
        to_top(&mut harness, pill);
        click_on(&mut harness, pill);
        settle(&mut harness);
        assert_eq!(state.comment_filter.get(), CommentFilter::Tests);

        // An explicit jump to a hidden thread should still reach it.
        let target = super::CardId::Thread("prod".into());
        crate::review::notified::go_to(state, target.clone());
        settle(&mut harness);
        assert_eq!(state.comment_filter.get(), CommentFilter::All);
        assert_eq!(state.focus_card.get(), Some(target));
    }

    #[test]
    fn conversation_cards_mark_test_code_threads_and_folded_all_test_file_groups() {
        use std::collections::BTreeSet;

        fn count_pills(harness: &HeadlessHarness, root: floem::ViewId) -> usize {
            let mut count = 0;
            if root.debug_name().contains("test-code-pill")
                && harness.get_layout_rect(root).width() > 0.0
            {
                count += 1;
            }
            for child in root.children() {
                count += count_pills(harness, child);
            }
            count
        }

        let (mut harness, _, state) =
            app_harness_prepared(crate::backend::Backend::detached(), discussion(), |state| {
                let solo_test = anchored_thread(
                    "t-solo-test",
                    "tests/solo_test.rs",
                    4,
                    6,
                    "2026-09-16T13:00:00Z",
                    "standalone test thread",
                    ThreadOrigin::Remote,
                );
                let mixed_prod = anchored_thread(
                    "t-mixed-prod",
                    "src/db.rs",
                    10,
                    12,
                    "2026-09-16T13:01:00Z",
                    "prod finding",
                    ThreadOrigin::Remote,
                );
                let mixed_test = anchored_thread(
                    "t-mixed-test",
                    "src/db.rs",
                    50,
                    52,
                    "2026-09-16T13:02:00Z",
                    "test finding",
                    ThreadOrigin::Remote,
                );
                let group_test_a = anchored_thread(
                    "t-all-a",
                    "tests/all_test.rs",
                    5,
                    6,
                    "2026-09-16T13:03:00Z",
                    "first test comment",
                    ThreadOrigin::Remote,
                );
                let group_test_b = anchored_thread(
                    "t-all-b",
                    "tests/all_test.rs",
                    20,
                    22,
                    "2026-09-16T13:04:00Z",
                    "second test comment",
                    ThreadOrigin::Remote,
                );
                state.comment_threads.set(Arc::new(vec![
                    solo_test,
                    mixed_prod,
                    mixed_test,
                    group_test_a,
                    group_test_b,
                ]));
                state.set_test_threads(Arc::new(BTreeSet::from([
                    "t-solo-test".into(),
                    "t-mixed-test".into(),
                    "t-all-a".into(),
                    "t-all-b".into(),
                ])));
            });
        state.finish_load("src/db.rs", Arc::new(numbered_loaded_file("src/db.rs", 60)));
        state.finish_load(
            "tests/all_test.rs",
            Arc::new(numbered_loaded_file("tests/all_test.rs", 30)),
        );
        settle(&mut harness);

        // 1 standalone test card + 1 test nested thread in src/db.rs + 2 test nested threads in tests/all_test.rs.
        assert_eq!(count_pills(&harness, harness.root_id()), 4);

        // Folding the all-test file card moves the Test pill onto its file header (4 - 2 + 1 = 3).
        let all_test_threads = state.comment_threads.with_untracked(|ts| {
            ts.iter()
                .filter(|t| t.id == "t-all-a" || t.id == "t-all-b")
                .cloned()
                .collect::<Vec<_>>()
        });
        let key = crate::review::cards::file_group_fold_key("tests/all_test.rs", &all_test_threads);
        state.toggle_file_group(&key, &["t-all-a".into(), "t-all-b".into()]);
        settle(&mut harness);
        assert_eq!(count_pills(&harness, harness.root_id()), 3);

        // Folding the mixed file card shows no Test pill on its file header (3 - 1 = 2).
        let mixed_threads = state.comment_threads.with_untracked(|ts| {
            ts.iter()
                .filter(|t| t.id == "t-mixed-prod" || t.id == "t-mixed-test")
                .cloned()
                .collect::<Vec<_>>()
        });
        let mixed_key = crate::review::cards::file_group_fold_key("src/db.rs", &mixed_threads);
        state.toggle_file_group(&mixed_key, &["t-mixed-prod".into(), "t-mixed-test".into()]);
        settle(&mut harness);
        assert_eq!(count_pills(&harness, harness.root_id()), 2);

        let left = crate::theme::dark_check::light_left(&mut harness);
        assert!(
            left.is_empty(),
            "light colours left in dark:\n{}",
            left.join("\n")
        );
    }
}
