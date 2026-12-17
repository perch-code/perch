//! Interactive hover preview cards for GitHub links (issues, pull
//! requests, commits, discussions, releases, blobs and repositories) and
//! local code links (files, lines, commits and symbol definitions).
//!
//! A card opens below the link once the pointer rests on it, stays open
//! while the pointer crosses into the card to read or click it, and
//! closes after a short grace period once the pointer leaves both. Only
//! one link preview card is open at a time.
//!
//! GitHub previews are fetched once per canonical link and cached across
//! windows for the session (just like profile cards). Local code
//! snippets read immediately from `ReviewState.files` when the file is
//! already loaded, and otherwise ask the engine for a compact window of
//! lines around the target without opening a tab or starting a language
//! server.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use floem::action::{add_overlay, remove_overlay};
use floem::kurbo::Rect;
use floem::peniko::Color;
use floem::prelude::*;
use floem::reactive::{RwSignal, Scope, SignalGet, SignalUpdate, SignalWith};
use floem::style::{
    BorderBottomLeftRadius, BorderBottomRightRadius, BorderTopLeftRadius, BorderTopRightRadius,
    TextOverflow,
};
use floem::text::{Attrs, AttrsList, LineHeightValue, OverflowWrap, WordBreakStrength};
use floem::views::{dyn_container, rich_text, ClipExt, Container, Decorators, Empty, Label, Stack};
use floem::{AnyView, ViewId};
use perch_core::{ItemSubject, Label as GhLabel, SubjectState};
use perch_forge::preview::{Preview as GitHubPreview, Target as GitHubLink};

use crate::backend::{CodePreview, CodePreviewAnswer, LinkPreviewAnswer};
use crate::icons::{self, SidebarIcon};
use crate::review::cards::within_window;
use crate::review::linked_text::{follow_target, target_tip, Target};
use crate::review::model::{LoadedFile, Located, ReviewState};
use crate::review::summary::label_chip;
use crate::state::AppState;
use crate::theme;
use crate::timefmt;
use crate::ui::nav_row;
use crate::ui::widgets::{clickable, sidebar_glyph, state_glyph};

/// How long the pointer rests on a link before its preview card opens.
pub const REST: Duration = Duration::from_millis(400);
/// How long the pointer rests on a code link before prefetching its
/// snippet from the engine, so the code is already cached when the card
/// opens.
pub const CODE_PREFETCH: Duration = Duration::from_millis(120);
/// How long an open card stays once the pointer is over neither the
/// trigger nor the card: long enough to cross the gap into the card.
const GRACE: Duration = Duration::from_millis(200);
/// Vertical gap between the link and its card, in logical pixels.
const GAP: f64 = 5.0;
/// Maximum width of a GitHub metadata card.
const GITHUB_CARD_MAX_WIDTH: f64 = 440.0;
/// Minimum width of a GitHub metadata card.
const GITHUB_CARD_MIN_WIDTH: f64 = 280.0;
/// Maximum width of a code snippet / definitions card.
const CODE_CARD_MAX_WIDTH: f64 = 560.0;
/// Minimum width of a code snippet / definitions card.
const CODE_CARD_MIN_WIDTH: f64 = 320.0;
/// Height of one code line row inside a code preview card.
const CODE_LINE_HEIGHT: f64 = 19.0;
/// Width of the line-number gutter inside a code preview card.
const CODE_GUTTER_WIDTH: f64 = 42.0;
/// Maximum number of GitHub labels shown in a hover card.
const MAX_LABELS: usize = 4;
/// Maximum number of definitions shown inline in a multi-definition card.
const MAX_INLINE_DEFS: usize = 6;
/// Wrap normal prose at word boundaries and break overlong URLs or tokens at
/// the card edge so they never paint outside the hover card.
const WRAP_ANYWHERE: TextOverflow = TextOverflow::Wrap {
    overflow_wrap: OverflowWrap::Anywhere,
    word_break: WordBreakStrength::Normal,
};

/// Rich preview metadata carried on a `Target::Local` link.
#[derive(Clone)]
pub enum Preview {
    /// A file (and optional line / line range) in or outside the worktree.
    File {
        state: Rc<ReviewState>,
        path: String,
        outside: Option<String>,
        line: Option<usize>,
        end_line: Option<usize>,
        base: bool,
    },
    /// Multiple definitions of a symbol named in text.
    Definitions {
        state: Rc<ReviewState>,
        name: String,
        locations: Arc<Vec<Located>>,
    },
    /// A commit in the open review's repository.
    Commit {
        state: Rc<ReviewState>,
        repo: perch_core::RepoKey,
        sha: String,
        url: Option<String>,
    },
}

impl std::fmt::Debug for Preview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Preview::File {
                path,
                outside,
                line,
                end_line,
                base,
                ..
            } => f
                .debug_struct("File")
                .field("path", path)
                .field("outside", outside)
                .field("line", line)
                .field("end_line", end_line)
                .field("base", base)
                .finish(),
            Preview::Definitions {
                name, locations, ..
            } => f
                .debug_struct("Definitions")
                .field("name", name)
                .field("count", &locations.len())
                .finish(),
            Preview::Commit { repo, sha, url, .. } => f
                .debug_struct("Commit")
                .field("repo", repo)
                .field("sha", sha)
                .field("url", url)
                .finish(),
        }
    }
}

#[derive(Clone)]
enum KnownGitHub {
    Found(Rc<GitHubPreview>),
    NotFound,
}

/// Per-environment cache of GitHub link previews and local code snippets.
#[derive(Default)]
pub(crate) struct LinkPreviews {
    account_revision: Cell<u64>,
    github: RefCell<HashMap<String, KnownGitHub>>,
    github_order: RefCell<VecDeque<String>>,
    github_asked: RefCell<HashSet<String>>,
    code: RefCell<HashMap<String, CodePreviewAnswer>>,
    code_order: RefCell<VecDeque<String>>,
    code_asked: RefCell<HashSet<String>>,
}

fn cache() -> Rc<LinkPreviews> {
    thread_local! { static STANDALONE: Rc<LinkPreviews> = Rc::default(); }
    floem::reactive::Context::get().unwrap_or_else(|| STANDALONE.with(Clone::clone))
}

/// What the open hover card currently displays.
#[derive(Clone)]
enum CardContent {
    Loading {
        header: String,
        subtitle: String,
    },
    GitHub(Rc<GitHubPreview>),
    Code(Rc<CodePreview>),
    Definitions {
        state: Rc<ReviewState>,
        name: String,
        locations: Arc<Vec<Located>>,
    },
    Fallback(String),
}

/// What async key the open card is waiting for, if any.
#[derive(Clone, PartialEq, Eq)]
enum WaitingFor {
    GitHub(String),
    Code(String),
}

/// The currently open hover preview card.
struct ActiveCard {
    cache: Rc<LinkPreviews>,
    owner: ViewId,
    target: Target,
    content: RwSignal<CardContent>,
    waiting: RefCell<Option<WaitingFor>>,
    over_trigger: Cell<bool>,
    over_card: Cell<bool>,
    moves: Cell<u64>,
    overlay: Cell<Option<(ViewId, Scope)>>,
}

thread_local! {
    static ACTIVE: RefCell<Option<Rc<ActiveCard>>> = const { RefCell::new(None) };
}

impl ActiveCard {
    fn moved(self: &Rc<Self>) {
        let moves = self.moves.get() + 1;
        self.moves.set(moves);
        if !self.over_trigger.get() && !self.over_card.get() {
            let card = self.clone();
            after(GRACE, move || {
                if card.moves.get() == moves && !card.over_trigger.get() && !card.over_card.get() {
                    card.close();
                }
            });
        }
    }

    fn close(self: &Rc<Self>) {
        self.moves.set(self.moves.get() + 1);
        self.over_trigger.set(false);
        self.over_card.set(false);
        *self.waiting.borrow_mut() = None;
        if let Some((overlay, scope)) = self.overlay.take() {
            remove_overlay(overlay);
            scope.dispose();
        }
        ACTIVE.with(|active| {
            let mut active = active.borrow_mut();
            if active.as_ref().is_some_and(|a| Rc::ptr_eq(a, self)) {
                *active = None;
            }
        });
    }
}

/// Run `action` after `wait`. Tests drain queued waits explicitly since
/// headless harnesses do not tick wall-clock timers.
fn after(wait: Duration, action: impl FnOnce() + 'static) {
    #[cfg(test)]
    {
        let _ = wait;
        tests::WAITS.with(|waits| waits.borrow_mut().push(Box::new(action)));
    }
    #[cfg(not(test))]
    floem::action::exec_after(wait, move |_| action());
}

/// Close any currently open link preview card immediately.
pub fn close_active() {
    if let Some(active) = ACTIVE.with(|a| a.borrow().clone()) {
        active.close();
    }
}

/// Close any open link preview card owned by `window`.
pub(crate) fn window_closed(window: floem::window::WindowId) {
    let active = ACTIVE.try_with(|a| a.borrow().clone()).ok().flatten();
    if let Some(active) =
        active.filter(|a| !a.owner.is_valid() || a.owner.window_id() == Some(window))
    {
        active.close();
    }
}

const GITHUB_PREVIEW_CACHE_LIMIT: usize = 256;
const CODE_PREVIEW_CACHE_LIMIT: usize = 128;

/// Close the active link preview card if it belongs to `owner`.
pub fn close_if_owner(owner: ViewId) {
    if let Some(active) = ACTIVE.with(|a| a.borrow().clone()) {
        if active.owner == owner {
            active.close();
        }
    }
}

/// Notify the active preview card that the pointer left its trigger
/// (`owner`). Starts the grace timer so the user can move into the card.
pub fn trigger_left(owner: ViewId) {
    if let Some(active) = ACTIVE.with(|a| a.borrow().clone()) {
        if active.owner == owner && active.over_trigger.replace(false) {
            active.moved();
        }
    }
}

/// Notify the active preview card that the pointer returned onto its
/// trigger (`owner`) and matching `target`, cancelling any pending close.
pub fn trigger_entered(owner: ViewId, target: &Target) -> bool {
    if let Some(active) = ACTIVE.with(|a| a.borrow().clone()) {
        if active.owner == owner && active.target == *target {
            if !active.over_trigger.replace(true) {
                active.moved();
            }
            return true;
        }
    }
    false
}

/// Retire account-scoped cards and their in-flight requests when forge state
/// is republished. The next request has a fresh key, even for the same URL.
pub fn reset_remote_previews() {
    let store = cache();
    store
        .account_revision
        .set(store.account_revision.get().wrapping_add(1));
    store.github.borrow_mut().clear();
    store.github_order.borrow_mut().clear();
    store.github_asked.borrow_mut().clear();
    let remote = ACTIVE.with(|slot| {
        slot.borrow().as_ref().is_some_and(|a| {
            Rc::ptr_eq(&a.cache, &store)
                && (matches!(a.waiting.borrow().as_ref(), Some(WaitingFor::GitHub(_)))
                    || matches!(a.content.get_untracked(), CardContent::GitHub(_)))
        })
    });
    if remote {
        close_active();
    }
}

/// Receive a GitHub preview response from the engine.
pub fn github_arrived(key: String, answer: LinkPreviewAnswer) {
    let store = cache();
    if !store.github_asked.borrow().contains(&key) {
        return;
    }
    let known = match answer {
        LinkPreviewAnswer::Found(preview) => KnownGitHub::Found(Rc::from(preview)),
        LinkPreviewAnswer::NotFound => KnownGitHub::NotFound,
        LinkPreviewAnswer::Failed => {
            store.github_asked.borrow_mut().remove(&key);
            if let Some(active) = ACTIVE.with(|a| a.borrow().clone()) {
                if Rc::ptr_eq(&active.cache, &store)
                    && *active.waiting.borrow() == Some(WaitingFor::GitHub(key))
                {
                    *active.waiting.borrow_mut() = None;
                    if matches!(active.content.get_untracked(), CardContent::Loading { .. }) {
                        active
                            .content
                            .set(CardContent::Fallback(target_tip(&active.target)));
                    }
                }
            }
            return;
        }
    };
    {
        let mut github = store.github.borrow_mut();
        let mut order = store.github_order.borrow_mut();
        if !github.contains_key(&key) {
            while github.len() >= GITHUB_PREVIEW_CACHE_LIMIT {
                let Some(oldest) = order.pop_front() else {
                    break;
                };
                if github.remove(&oldest).is_some() {
                    // Only remove already-resolved evicted keys so in-flight
                    // preview requests remain accepted on arrival.
                    store.github_asked.borrow_mut().remove(&oldest);
                }
            }
            order.push_back(key.clone());
        } else {
            order.retain(|k| k != &key);
            order.push_back(key.clone());
        }
        github.insert(key.clone(), known.clone());
    }
    if let Some(active) = ACTIVE.with(|a| a.borrow().clone()) {
        if Rc::ptr_eq(&active.cache, &store)
            && *active.waiting.borrow() == Some(WaitingFor::GitHub(key))
        {
            *active.waiting.borrow_mut() = None;
            match known {
                KnownGitHub::Found(preview) => active.content.set(CardContent::GitHub(preview)),
                KnownGitHub::NotFound => {
                    if matches!(active.content.get_untracked(), CardContent::Loading { .. }) {
                        active
                            .content
                            .set(CardContent::Fallback(target_tip(&active.target)));
                    }
                }
            }
        }
    }
}

/// Receive a local code preview response from the engine.
pub fn code_arrived(key: String, answer: CodePreviewAnswer) {
    let store = cache();
    {
        let mut code = store.code.borrow_mut();
        let mut order = store.code_order.borrow_mut();
        if !code.contains_key(&key) {
            while code.len() >= CODE_PREVIEW_CACHE_LIMIT {
                let Some(oldest) = order.pop_front() else {
                    break;
                };
                if code.remove(&oldest).is_some() {
                    store.code_asked.borrow_mut().remove(&oldest);
                }
            }
            order.push_back(key.clone());
        } else {
            order.retain(|k| k != &key);
            order.push_back(key.clone());
        }
        code.insert(key.clone(), answer.clone());
    }
    if let Some(active) = ACTIVE.with(|a| a.borrow().clone()) {
        if Rc::ptr_eq(&active.cache, &store)
            && *active.waiting.borrow() == Some(WaitingFor::Code(key))
        {
            *active.waiting.borrow_mut() = None;
            match answer {
                CodePreviewAnswer::Found(preview) => {
                    active.content.set(CardContent::Code(Rc::new(preview)))
                }
                CodePreviewAnswer::Unavailable => {
                    active
                        .content
                        .set(CardContent::Fallback(target_tip(&active.target)));
                }
            }
        }
    }
}

/// Canonical cache key for a local code snippet request.
fn code_cache_key(
    item_id: &str,
    scope_gen: u64,
    path: &str,
    outside: Option<&str>,
    line: Option<usize>,
    end_line: Option<usize>,
    base: bool,
) -> String {
    format!(
        "{item_id}:{scope_gen}:{}:{path}:{:?}:{:?}:{base}",
        outside.unwrap_or(""),
        line,
        end_line
    )
}

/// Ask the engine for a local code snippet early (on hover before `REST`)
/// if it isn't already in `ReviewState.files` or the preview cache.
pub fn prefetch_if_local(target: &Target) {
    let Target::Local {
        preview:
            Some(Preview::File {
                state,
                path,
                outside,
                line,
                end_line,
                base,
            }),
        ..
    } = target
    else {
        return;
    };
    if snippet_from_loaded_file(**state, path, outside.as_deref(), *line, *end_line, *base)
        .is_some()
    {
        return;
    }
    let Some(item_id) = state
        .item
        .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
    else {
        return;
    };
    let scope_gen = state.scope_gen.get_untracked().unwrap_or(0);
    let key = code_cache_key(
        &item_id,
        scope_gen,
        path,
        outside.as_deref(),
        *line,
        *end_line,
        *base,
    );
    let store = cache();
    if store.code.borrow().contains_key(&key) {
        return;
    }
    if store.code_asked.borrow_mut().insert(key.clone()) {
        #[cfg(test)]
        tests::WANTED_CODE.with(|w| w.borrow_mut().push(key.clone()));
        crate::windows::want_code_preview(
            **state,
            key,
            item_id,
            path.clone(),
            outside.clone(),
            *line,
            *end_line,
            *base,
        );
    }
}

/// Open a rich hover preview card anchored below `anchor_rect` (in window
/// coordinates) for `target`. Returns `false` if `target` is a plain
/// non-GitHub URL (so the caller can show the plain `tip_body` pill).
pub fn open_for_target(
    owner: ViewId,
    anchor_rect: Rect,
    target: &Target,
    state: Option<AppState>,
) -> bool {
    let store = cache();
    let (initial, waiting, is_code) = match resolve_initial(&store, target, state) {
        Some(resolved) => resolved,
        None => return false,
    };

    // Replace any previously open preview card.
    close_active();

    let scope = Scope::new();
    let content = scope.create_rw_signal(initial);
    let active = Rc::new(ActiveCard {
        cache: store,
        owner,
        target: target.clone(),
        content,
        waiting: RefCell::new(waiting),
        over_trigger: Cell::new(true),
        over_card: Cell::new(false),
        moves: Cell::new(0),
        overlay: Cell::new(None),
    });

    let card_handle = active.clone();
    let open_target = target.clone();
    let overlay = scope.enter(move || {
        add_overlay(
            within_window(card_frame(
                card_handle,
                content,
                open_target,
                state,
                is_code,
            ))
            .style(move |s| s.inset_left(anchor_rect.x0).inset_top(anchor_rect.y1 + GAP)),
        )
    });
    overlay.set_style_parent(owner);
    active.overlay.set(Some((overlay, scope)));
    ACTIVE.with(|slot| *slot.borrow_mut() = Some(active));
    true
}

/// Wrap `view` (such as a reference row) so resting the pointer on it
/// opens the rich hover preview card for `target`, or a plain URL tip
/// when `target` is a regular web address.
pub fn with_link_preview<V: IntoView + 'static>(view: V, target: Target) -> impl IntoView {
    let view = view.into_intermediate();
    let id = view.view_id();
    let state: Option<AppState> = floem::reactive::Context::get();
    let over = Rc::new(Cell::new(false));
    let moves = Rc::new(Cell::new(0u64));
    let plain_tip: Rc<RefCell<Option<ViewId>>> = Rc::new(RefCell::new(None));

    let dismiss_plain = {
        let plain_tip = plain_tip.clone();
        move || {
            if let Some(overlay) = plain_tip.borrow_mut().take() {
                remove_overlay(overlay);
            }
        }
    };

    let follow = {
        let over = over.clone();
        let moves = moves.clone();
        let target = target.clone();
        let plain_tip = plain_tip.clone();
        let dismiss_plain = dismiss_plain.clone();
        move |cx: &mut floem::event::EventCx| {
            let now = cx.window_state.is_hovered(id);
            if over.replace(now) == now {
                return;
            }
            let gen = moves.get() + 1;
            moves.set(gen);
            if now {
                if trigger_entered(id, &target) {
                    return;
                }
                // Prefetch local code snippets early.
                let prefetch_target = target.clone();
                let moves_pf = moves.clone();
                let over_pf = over.clone();
                after(CODE_PREFETCH, move || {
                    if moves_pf.get() == gen && over_pf.get() {
                        prefetch_if_local(&prefetch_target);
                    }
                });
                let open_target = target.clone();
                let moves_open = moves.clone();
                let over_open = over.clone();
                let plain_tip = plain_tip.clone();
                after(REST, move || {
                    if moves_open.get() != gen || !over_open.get() {
                        return;
                    }
                    let rect = id.get_visual_rect_no_clip();
                    if !open_for_target(id, rect, &open_target, state) {
                        let text = target_tip(&open_target);
                        if !text.is_empty() {
                            let overlay = add_overlay(
                                within_window(crate::review::cards::tip_body(move || text.clone()))
                                    .style(move |s| s.inset_left(rect.x0).inset_top(rect.y1 + GAP)),
                            );
                            overlay.set_style_parent(id);
                            *plain_tip.borrow_mut() = Some(overlay);
                        }
                    }
                });
            } else {
                dismiss_plain();
                trigger_left(id);
            }
        }
    };

    let enter = follow.clone();
    let leave = follow;
    let close_all = {
        let moves = moves.clone();
        let dismiss_plain = dismiss_plain.clone();
        move || {
            moves.set(moves.get() + 1);
            dismiss_plain();
            close_if_owner(id);
        }
    };
    let on_down = close_all.clone();
    let on_wheel = close_all.clone();

    view.on_event_cont(el::PointerEnter, move |cx, _| enter(cx))
        .on_event_cont(el::PointerLeave, move |cx, _| leave(cx))
        .on_event_cont(el::PointerDown, move |_, _| on_down())
        .on_event_cont(el::PointerWheel, move |_, _| on_wheel())
        .on_cleanup(close_all)
}

// ---------------------------------------------------------------------
// Resolving initial content and issuing requests
// ---------------------------------------------------------------------

fn parse_forge_url(state: Option<AppState>, url: &str) -> Option<GitHubLink> {
    state
        .map(|app| app.configured_forge_hosts())
        .unwrap_or_else(|| crate::reference::ForgeHosts::configured(&[], &[]))
        .preview(url)
}

/// Seed a GitHub subject preview from `AppState.items` if the item is
/// already known in the sidebar, so hovering it feels instantaneous.
fn seed_from_items(state: Option<AppState>, link: &GitHubLink) -> Option<GitHubPreview> {
    let app = state?;
    let (repo, number, kind) = match link {
        GitHubLink::ChangeRequest { repo, number } => {
            (repo, *number, Some(perch_core::ItemKind::PullRequest))
        }
        GitHubLink::Subject { repo, number } => {
            let issue_only = !app
                .forge_kind_for_repo(repo)?
                .descriptor()
                .shared_issue_pr_numbers;
            (
                repo,
                *number,
                issue_only.then_some(perch_core::ItemKind::Issue),
            )
        }
        _ => return None,
    };
    app.items.with_untracked(|items| {
        items.iter().find_map(|item| {
            let subject = item.subject.as_ref()?;
            if subject.number() != number
                || subject.repo() != repo
                || kind.is_some_and(|kind| kind != subject.kind())
            {
                return None;
            }
            match subject {
                ItemSubject::Issue(issue) => Some(GitHubPreview::Issue {
                    repo: issue.repo.display_name().to_owned(),
                    number: issue.number,
                    title: issue.title.clone(),
                    state: issue.subject_state(),
                    author_login: issue.author_login.clone(),
                    author_avatar_url: issue.author_avatar_url.clone(),
                    created_at: issue.created_at,
                    closed_at: None,
                    body_excerpt: perch_forge::preview::excerpt(
                        &issue.body,
                        perch_forge::preview::EXCERPT_CHARS,
                    ),
                    labels: issue.labels.clone(),
                    comments: issue.comments,
                }),
                ItemSubject::PullRequest(pr) => Some(GitHubPreview::PullRequest {
                    repo: pr.repo.display_name().to_owned(),
                    number: pr.number,
                    title: pr.title.clone(),
                    state: subject.subject_state(),
                    author_login: pr.author_login.clone(),
                    author_avatar_url: pr.author_avatar_url.clone(),
                    created_at: None,
                    merged_at: pr.merged_at,
                    closed_at: pr.closed_at,
                    body_excerpt: String::new(),
                    labels: pr.labels.clone(),
                    additions: pr.additions,
                    deletions: pr.deletions,
                    changed_files: pr.changed_files,
                    comments: 0,
                    head_ref: pr.head_ref.clone(),
                    base_ref: pr.base_ref.clone(),
                }),
            }
        })
    })
}

/// Extract a local commit preview from `ReviewState.commits` or
/// `ReviewState.discussion` without any network call.
fn local_commit_preview(
    state: ReviewState,
    repo: &perch_core::RepoKey,
    sha: &str,
) -> Option<GitHubPreview> {
    let from_checkout = state.commits.with_untracked(|commits| {
        commits
            .iter()
            .find(|c| c.sha.starts_with(sha))
            .map(|c| GitHubPreview::Commit {
                repo: repo.display_name().to_owned(),
                sha: c.sha.clone(),
                short_sha: c.short_sha().to_string(),
                subject: c.subject.clone(),
                body_excerpt: perch_forge::preview::excerpt(
                    &c.body,
                    perch_forge::preview::EXCERPT_CHARS,
                ),
                author_login: String::new(),
                author_name: c.author.clone(),
                author_avatar_url: String::new(),
                committed_at: Some(c.authored_at),
                additions: None,
                deletions: None,
                changed_files: None,
            })
    });
    if from_checkout.is_some() {
        return from_checkout;
    }
    state.discussion.with_untracked(|d| {
        d.iter()
            .flat_map(|d| &d.events)
            .find_map(|e| match &e.kind {
                perch_core::PullEventKind::Committed {
                    sha: s,
                    subject,
                    author,
                    login,
                } if s.starts_with(sha) => {
                    let short_sha = s[..s.len().min(7)].to_string();
                    Some(GitHubPreview::Commit {
                        repo: repo.display_name().to_owned(),
                        sha: s.clone(),
                        short_sha,
                        subject: subject.clone(),
                        body_excerpt: String::new(),
                        author_login: if login.is_empty() {
                            e.actor.clone()
                        } else {
                            login.clone()
                        },
                        author_name: author.clone(),
                        author_avatar_url: String::new(),
                        committed_at: Some(e.at),
                        additions: None,
                        deletions: None,
                        changed_files: None,
                    })
                }
                _ => None,
            })
    })
}

/// Extract a code snippet directly from `ReviewState.files` if the file
/// is already loaded under the current scope.
fn snippet_from_loaded_file(
    state: ReviewState,
    path: &str,
    outside: Option<&str>,
    line: Option<usize>,
    end_line: Option<usize>,
    base: bool,
) -> Option<CodePreview> {
    let scope = state.scope.get_untracked();
    state.files.with_untracked(|files| {
        let file = files.get(path)?;
        if file.scope != scope || file.truncated {
            return None;
        }
        code_preview_from_loaded(
            file,
            path,
            outside.map(str::to_string),
            line,
            end_line,
            base,
        )
    })
}

fn code_preview_from_loaded(
    file: &LoadedFile,
    path: &str,
    outside: Option<String>,
    line: Option<usize>,
    end_line: Option<usize>,
    base: bool,
) -> Option<CodePreview> {
    let (start_line, focus_start, focus_end, lines, total_lines) = if base {
        let text = &file.base_buffer.as_ref()?.text;
        perch_forge::preview::slice_lines(
            text,
            line,
            end_line,
            perch_forge::preview::PREVIEW_CODE_LINES,
        )
    } else if file.status.is_none() {
        perch_forge::preview::slice_lines(
            &file.buffer.text,
            line,
            end_line,
            perch_forge::preview::PREVIEW_CODE_LINES,
        )
    } else {
        // Pure head lines without allocating and joining the full file text.
        let head_lines: Vec<&str> = file
            .buffer
            .iter_rows()
            .zip(file.buffer.text.split('\n'))
            .filter(|(row, _)| matches!(row, perch_git::Row::Head { .. }))
            .map(|(_, text)| text.strip_suffix('\r').unwrap_or(text))
            .collect();
        perch_forge::preview::slice_line_refs(
            &head_lines,
            line,
            end_line,
            perch_forge::preview::PREVIEW_CODE_LINES,
        )
    };
    Some(CodePreview {
        path: path.to_string(),
        outside,
        start_line,
        focus_start,
        focus_end,
        lines,
        total_lines,
        binary: false,
    })
}

/// Resolve the initial card content and optional async wait for `target`.
/// Returns `(content, waiting, is_code_card)`.
fn resolve_initial(
    store: &LinkPreviews,
    target: &Target,
    state: Option<AppState>,
) -> Option<(CardContent, Option<WaitingFor>, bool)> {
    match target {
        Target::Local {
            preview: Some(preview),
            ..
        } => match preview {
            Preview::Definitions {
                state,
                name,
                locations,
            } => Some((
                CardContent::Definitions {
                    state: Rc::clone(state),
                    name: name.clone(),
                    locations: locations.clone(),
                },
                None,
                true,
            )),
            Preview::File {
                state,
                path,
                outside,
                line,
                end_line,
                base,
            } => {
                if let Some(code) = snippet_from_loaded_file(
                    **state,
                    path,
                    outside.as_deref(),
                    *line,
                    *end_line,
                    *base,
                ) {
                    return Some((CardContent::Code(Rc::new(code)), None, true));
                }
                let item_id = state
                    .item
                    .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))?;
                let scope_gen = state.scope_gen.get_untracked().unwrap_or(0);
                let key = code_cache_key(
                    &item_id,
                    scope_gen,
                    path,
                    outside.as_deref(),
                    *line,
                    *end_line,
                    *base,
                );
                if let Some(cached) = store.code.borrow().get(&key).cloned() {
                    let mut order = store.code_order.borrow_mut();
                    order.retain(|k| k != &key);
                    order.push_back(key);
                    return Some(match cached {
                        CodePreviewAnswer::Found(code) => {
                            (CardContent::Code(Rc::new(code)), None, true)
                        }
                        CodePreviewAnswer::Unavailable => {
                            (CardContent::Fallback(target_tip(target)), None, false)
                        }
                    });
                }
                if store.code_asked.borrow_mut().insert(key.clone()) {
                    #[cfg(test)]
                    tests::WANTED_CODE.with(|w| w.borrow_mut().push(key.clone()));
                    crate::windows::want_code_preview(
                        **state,
                        key.clone(),
                        item_id,
                        path.clone(),
                        outside.clone(),
                        *line,
                        *end_line,
                        *base,
                    );
                }
                let header = format_code_location(path, *line, *end_line);
                Some((
                    CardContent::Loading {
                        header,
                        subtitle: "Loading snippet\u{2026}".into(),
                    },
                    Some(WaitingFor::Code(key)),
                    true,
                ))
            }
            Preview::Commit {
                state: review,
                repo,
                sha,
                url,
            } => {
                if let Some(commit) = local_commit_preview(**review, repo, sha) {
                    return Some((CardContent::GitHub(Rc::new(commit)), None, false));
                }
                let Some(link) = url
                    .as_deref()
                    .and_then(|u| parse_forge_url(state, u))
                    .or_else(|| {
                        Some(GitHubLink::Commit {
                            repo: repo.clone(),
                            sha: sha.to_ascii_lowercase(),
                        })
                    })
                else {
                    return Some((CardContent::Fallback(target_tip(target)), None, false));
                };
                Some(resolve_github(store, link, target, state))
            }
        },
        Target::Local {
            link: Some(url), ..
        }
        | Target::Url(url) => {
            let link = parse_forge_url(state, url)?;
            Some(resolve_github(store, link, target, state))
        }
        Target::Local { .. } => None,
    }
}

fn resolve_github(
    store: &LinkPreviews,
    link: GitHubLink,
    target: &Target,
    state: Option<AppState>,
) -> (CardContent, Option<WaitingFor>, bool) {
    let mut key = link.cache_key();
    if store.account_revision.get() != 0 {
        key = format!("{}:{key}", store.account_revision.get());
    }
    let is_code = matches!(link, GitHubLink::Blob { .. });
    if let Some(known) = store.github.borrow().get(&key).cloned() {
        let mut order = store.github_order.borrow_mut();
        order.retain(|k| k != &key);
        order.push_back(key);
        return match known {
            KnownGitHub::Found(preview) => (CardContent::GitHub(preview), None, is_code),
            KnownGitHub::NotFound => (CardContent::Fallback(target_tip(target)), None, false),
        };
    }
    if store.github_asked.borrow_mut().insert(key.clone()) {
        #[cfg(test)]
        tests::WANTED_GITHUB.with(|w| w.borrow_mut().push(key.clone()));
        crate::windows::want_github_preview(state, key.clone(), link.clone());
    }
    if let Some(seeded) = seed_from_items(state, &link) {
        return (
            CardContent::GitHub(Rc::new(seeded)),
            Some(WaitingFor::GitHub(key)),
            is_code,
        );
    }
    (
        CardContent::Loading {
            header: link.header_label(
                state
                    .and_then(|app| app.forge_kind_for_repo(link.repo()))
                    .or_else(|| perch_forge::web::unconfigured_public_kind(link.repo().host())),
            ),
            subtitle: "Loading preview\u{2026}".into(),
        },
        Some(WaitingFor::GitHub(key)),
        is_code,
    )
}

// ---------------------------------------------------------------------
// Card views
// ---------------------------------------------------------------------

fn card_frame(
    active: Rc<ActiveCard>,
    content: RwSignal<CardContent>,
    target: Target,
    state: Option<AppState>,
    is_code: bool,
) -> impl IntoView {
    let close_for_click = active.clone();
    let body = dyn_container(
        move || content.get(),
        move |content| {
            let close = close_for_click.clone();
            let target = target.clone();
            match content {
                CardContent::Loading { header, subtitle } => loading_view(header, subtitle),
                CardContent::GitHub(preview) => {
                    github_preview_view(preview, target, state, move || close.close())
                }
                CardContent::Code(preview) => {
                    code_preview_view(preview, target, move || close.close())
                }
                CardContent::Definitions {
                    state: review,
                    name,
                    locations,
                } => definitions_view(*review, name, locations, move || close.close()),
                CardContent::Fallback(text) => fallback_view(text),
            }
        },
    )
    .style(|s| s.width_full().flex_col());

    let card = Container::new(body)
        .debug_name("link-preview-card")
        .style(move |s| {
            let (min_w, max_w) = if is_code {
                (CODE_CARD_MIN_WIDTH, CODE_CARD_MAX_WIDTH)
            } else {
                (GITHUB_CARD_MIN_WIDTH, GITHUB_CARD_MAX_WIDTH)
            };
            crate::ui::menu::panel_surface(s)
                .border_radius(theme::RADIUS_LG)
                .padding(0.0)
                .min_width(min_w)
                .max_width(max_w)
                .pointer_events_auto()
        })
        .into_intermediate();

    let id = card.view_id();
    let follow = move |cx: &mut floem::event::EventCx| {
        let over = cx.window_state.is_hovered(id);
        if active.over_card.replace(over) != over {
            active.moved();
        }
    };
    let enter = follow.clone();
    let leave = follow;
    card.on_event_cont(el::PointerEnter, move |cx, _| enter(cx))
        .on_event_cont(el::PointerLeave, move |cx, _| leave(cx))
}

fn header_strip(content: impl IntoView + 'static, alone: bool) -> impl IntoView {
    Container::new(content).style(move |s| {
        // Inside the card's border, so 1px less than `menu::RADIUS`.
        let radius = (theme::RADIUS_LG - 1.0).max(0.0);
        let s = s
            .width_full()
            .padding_horiz(12.0)
            .padding_vert(7.0)
            .background(theme::canvas_subtle())
            .set(BorderTopLeftRadius, radius)
            .set(BorderTopRightRadius, radius)
            .set(BorderBottomLeftRadius, if alone { radius } else { 0.0 })
            .set(BorderBottomRightRadius, if alone { radius } else { 0.0 });
        if alone {
            s
        } else {
            s.border_bottom(1.0).border_color(theme::border_muted())
        }
    })
}

fn loading_view(header: String, subtitle: String) -> AnyView {
    Stack::vertical((
        header_strip(
            Label::derived(move || header.clone()).style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::fg_muted())
                    .text_ellipsis()
                    .min_width(0.0)
                    .selectable(false)
            }),
            false,
        ),
        Container::new(Label::derived(move || subtitle.clone()).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_subtle())
                .selectable(false)
        }))
        .debug_name("link-preview-loading")
        .style(|s| s.padding_horiz(12.0).padding_vert(9.0)),
    ))
    .style(|s| s.flex_col().width_full())
    .into_any()
}

fn fallback_view(text: String) -> AnyView {
    Container::new(Label::derived(move || text.clone()).style(|s| {
        s.font_size(theme::TEXT_BADGE)
            .color(theme::fg())
            .text_overflow(WRAP_ANYWHERE)
            .min_width(0.0)
            .selectable(false)
    }))
    .debug_name("link-preview-fallback")
    .style(|s| s.padding_horiz(10.0).padding_vert(7.0).width_full())
    .into_any()
}

fn github_preview_view(
    preview: Rc<GitHubPreview>,
    target: Target,
    state: Option<AppState>,
    close: impl Fn() + Clone + 'static,
) -> AnyView {
    let forge = match &target {
        Target::Url(url)
        | Target::Local {
            link: Some(url), ..
        } => state
            .map(|app| app.configured_forge_hosts())
            .unwrap_or_else(|| crate::reference::ForgeHosts::configured(&[], &[]))
            .subject(url)
            .map(|(forge, _)| forge),
        _ => None,
    };
    match preview.as_ref() {
        GitHubPreview::Issue {
            repo,
            number,
            title,
            state: subject_state,
            author_login,
            author_avatar_url,
            created_at,
            closed_at,
            body_excerpt,
            labels,
            comments,
        } => subject_card_view(
            SubjectCard {
                repo: repo.clone(),
                reference: perch_core::ItemKind::Issue.reference(forge, *number),
                title: title.clone(),
                state: *subject_state,
                author_login: author_login.clone(),
                author_avatar_url: author_avatar_url.clone(),
                when: closed_at.or(*created_at),
                when_verb: if closed_at.is_some() {
                    "closed"
                } else {
                    "opened"
                },
                body_excerpt: body_excerpt.clone(),
                labels: labels.clone(),
                comments: *comments,
                churn: None,
                branches: None,
            },
            target,
            state,
            close,
        ),
        GitHubPreview::PullRequest {
            repo,
            number,
            title,
            state: subject_state,
            author_login,
            author_avatar_url,
            created_at,
            merged_at,
            closed_at,
            body_excerpt,
            labels,
            additions,
            deletions,
            comments,
            head_ref,
            base_ref,
            ..
        } => {
            let (when, when_verb) = if merged_at.is_some() {
                (*merged_at, "merged")
            } else if closed_at.is_some() {
                (
                    *closed_at,
                    forge
                        .map(perch_core::ForgeKind::change_closed_past_verb)
                        .unwrap_or("closed"),
                )
            } else {
                (*created_at, "opened")
            };
            let branches = if !head_ref.is_empty() && !base_ref.is_empty() {
                Some((head_ref.clone(), base_ref.clone()))
            } else {
                None
            };
            subject_card_view(
                SubjectCard {
                    repo: repo.clone(),
                    reference: perch_core::ItemKind::PullRequest.reference(forge, *number),
                    title: title.clone(),
                    state: *subject_state,
                    author_login: author_login.clone(),
                    author_avatar_url: author_avatar_url.clone(),
                    when,
                    when_verb,
                    body_excerpt: body_excerpt.clone(),
                    labels: labels.clone(),
                    comments: *comments,
                    churn: (*additions > 0 || *deletions > 0).then_some((*additions, *deletions)),
                    branches,
                },
                target,
                state,
                close,
            )
        }
        GitHubPreview::Commit {
            repo,
            short_sha,
            subject,
            body_excerpt,
            author_login,
            author_name,
            author_avatar_url,
            committed_at,
            additions,
            deletions,
            changed_files,
            ..
        } => commit_card_view(
            repo.clone(),
            short_sha.clone(),
            subject.clone(),
            body_excerpt.clone(),
            author_login.clone(),
            author_name.clone(),
            author_avatar_url.clone(),
            *committed_at,
            additions.zip(*deletions),
            *changed_files,
            target,
            state,
            close,
        ),
        GitHubPreview::Discussion {
            repo,
            number,
            title,
            category,
            answered,
            author_login,
            author_avatar_url,
            created_at,
            body_excerpt,
            comments,
        } => discussion_card_view(
            repo.clone(),
            *number,
            title.clone(),
            category.clone(),
            *answered,
            author_login.clone(),
            author_avatar_url.clone(),
            *created_at,
            body_excerpt.clone(),
            *comments,
            target,
            state,
            close,
        ),
        GitHubPreview::Release {
            repo,
            tag,
            name,
            prerelease,
            draft,
            author_login,
            author_avatar_url,
            published_at,
            body_excerpt,
        } => release_card_view(
            repo.clone(),
            tag.clone(),
            name.clone(),
            *prerelease,
            *draft,
            author_login.clone(),
            author_avatar_url.clone(),
            *published_at,
            body_excerpt.clone(),
            target,
            state,
            close,
        ),
        GitHubPreview::Repository {
            repo,
            description,
            language,
            stars,
            is_private,
            is_archived,
        } => repository_card_view(
            repo.clone(),
            description.clone(),
            language.clone(),
            *stars,
            *is_private,
            *is_archived,
            target,
            close,
        ),
        GitHubPreview::Blob {
            repo,
            rev,
            path,
            start_line,
            focus_start,
            focus_end,
            lines,
            total_lines,
            truncated,
            binary,
        } => {
            let short_rev = if rev.len() > 10 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
                rev[..7].to_string()
            } else {
                rev.clone()
            };
            let code = Rc::new(CodePreview {
                path: path.clone(),
                outside: Some(if *truncated {
                    format!("{repo}@{short_rev} · partial preview")
                } else {
                    format!("{repo}@{short_rev}")
                }),
                start_line: *start_line,
                focus_start: *focus_start,
                focus_end: *focus_end,
                lines: lines.clone(),
                total_lines: *total_lines,
                binary: *binary,
            });
            code_preview_view(code, target, close)
        }
    }
}

struct SubjectCard {
    repo: String,
    reference: String,
    title: String,
    state: SubjectState,
    author_login: String,
    author_avatar_url: String,
    when: Option<jiff::Timestamp>,
    when_verb: &'static str,
    body_excerpt: String,
    labels: Vec<GhLabel>,
    comments: u32,
    churn: Option<(u32, u32)>,
    branches: Option<(String, String)>,
}

fn subject_card_view(
    card: SubjectCard,
    target: Target,
    state: Option<AppState>,
    close: impl Fn() + Clone + 'static,
) -> AnyView {
    let when_text = card.when.map(|at| {
        let now = state
            .map(|app| app.now.get_untracked())
            .unwrap_or_else(jiff::Timestamp::now);
        format!("{} {}", card.when_verb, timefmt::relative(at, now))
    });
    let repo_and_num = format!("{} {}", card.repo, card.reference);
    let header_left = Stack::horizontal((
        Label::derived(move || repo_and_num.clone()).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_muted())
                .text_ellipsis()
                .min_width(0.0)
                .selectable(false)
        }),
        match when_text {
            Some(when) => Label::derived(move || format!("\u{00b7} {when}"))
                .style(|s| {
                    s.font_size(theme::TEXT_BADGE)
                        .color(theme::fg_subtle())
                        .flex_shrink(0.0_f32)
                        .selectable(false)
                })
                .into_any(),
            None => Empty::new().into_any(),
        },
    ))
    .style(|s| {
        s.items_center()
            .gap(5.0)
            .min_width(0.0)
            .flex_grow(1.0_f32)
            .flex_basis(0.0)
    });

    let header = header_strip(
        Stack::horizontal((header_left, nav_row::churn(card.churn)))
            .style(|s| s.items_center().gap(8.0).width_full().min_width(0.0)),
        false,
    );

    let title = card.title;
    let subject_state = card.state;
    let title_row = Stack::horizontal((
        state_glyph(subject_state, move || icons::state_color(subject_state))
            .style(|s| s.size(15.0, 15.0).margin_top(2.0).flex_shrink(0.0_f32)),
        Label::derived(move || title.clone())
            .debug_name("link-preview-title")
            .style(|s| {
                s.font_size(theme::TEXT_META)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::fg())
                    .line_height(1.35)
                    .text_overflow(WRAP_ANYWHERE)
                    .min_width(0.0)
                    .flex_grow(1.0_f32)
                    .flex_basis(0.0)
                    .selectable(false)
            }),
    ))
    .on_event_stop(el::Click, move |_, _| {
        close();
        follow_target(&target);
    })
    .style(|s| {
        clickable(s)
            .items_start()
            .gap(7.0)
            .width_full()
            .min_width(0.0)
    });

    let excerpt_view = if card.body_excerpt.is_empty() {
        Empty::new().into_any()
    } else {
        let excerpt = card.body_excerpt;
        Label::derived(move || excerpt.clone())
            .debug_name("link-preview-excerpt")
            .style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::fg_muted())
                    .line_height(1.4)
                    .text_overflow(WRAP_ANYWHERE)
                    .width_full()
                    .selectable(false)
            })
            .into_any()
    };

    let labels_view = labels_row(card.labels);
    let footer = meta_footer(
        state,
        card.repo,
        card.author_login,
        card.author_avatar_url,
        card.comments,
        card.branches,
    );

    Stack::vertical((
        header,
        Stack::vertical((title_row, excerpt_view, labels_view, footer)).style(|s| {
            s.flex_col()
                .width_full()
                .padding_horiz(12.0)
                .padding_vert(10.0)
                .gap(7.0)
        }),
    ))
    .debug_name("link-preview-github-subject")
    .style(|s| s.flex_col().width_full())
    .into_any()
}

fn labels_row(labels: Vec<GhLabel>) -> AnyView {
    if labels.is_empty() {
        return Empty::new().into_any();
    }
    let overflow = labels.len().saturating_sub(MAX_LABELS);
    let mut children: Vec<AnyView> = labels
        .into_iter()
        .take(MAX_LABELS)
        .map(|l| label_chip(l.name, l.color).into_any())
        .collect();
    if overflow > 0 {
        children.push(
            Label::new(format!("+{overflow}"))
                .style(|s| {
                    s.font_size(theme::TEXT_BADGE)
                        .color(theme::fg_subtle())
                        .padding_horiz(4.0)
                        .selectable(false)
                })
                .into_any(),
        );
    }
    Stack::horizontal_from_iter(children)
        .style(|s| {
            s.flex_wrap(floem::style::FlexWrap::Wrap)
                .items_center()
                .gap(4.0)
                .width_full()
        })
        .into_any()
}

fn meta_footer(
    state: Option<AppState>,
    repo: String,
    author_login: String,
    author_avatar_url: String,
    comments: u32,
    branches: Option<(String, String)>,
) -> AnyView {
    if author_login.is_empty() && comments == 0 && branches.is_none() {
        return Empty::new().into_any();
    }
    let mut items: Vec<AnyView> = Vec::new();
    if !author_login.is_empty() {
        if let Some(app) = state {
            if !author_avatar_url.is_empty() {
                let url = author_avatar_url.clone();
                let seed = author_login.clone();
                items.push(
                    crate::ui::widgets::avatar_for_repo(
                        app,
                        move || url.clone(),
                        16.0,
                        seed,
                        Some(repo),
                    )
                    .style(|s| s.flex_shrink(0.0_f32))
                    .into_any(),
                );
            }
        }
        items.push(
            Label::derived(move || author_login.clone())
                .style(|s| {
                    s.font_size(theme::TEXT_BADGE)
                        .font_weight(theme::weight_emphasis())
                        .color(theme::fg_muted())
                        .flex_shrink(0.0_f32)
                        .selectable(false)
                })
                .into_any(),
        );
    }
    if let Some((head, base)) = branches {
        let label = format!("{head} \u{2192} {base}");
        items.push(
            Label::derived(move || label.clone())
                .style(|s| {
                    s.font_family(theme::CODE_FONT_STACK.to_string())
                        .font_size(11.0)
                        .color(theme::fg_subtle())
                        .padding_horiz(5.0)
                        .padding_vert(1.0)
                        .border_radius(4.0)
                        .background(theme::canvas_subtle())
                        .text_ellipsis()
                        .min_width(0.0)
                        .flex_shrink(1.0_f32)
                        .selectable(false)
                })
                .into_any(),
        );
    }
    if comments > 0 {
        items.push(Empty::new().style(|s| s.flex_grow(1.0_f32)).into_any());
        items.push(
            Stack::horizontal((
                sidebar_glyph(SidebarIcon::Comment, theme::fg_subtle)
                    .style(|s| s.size(12.0, 12.0).flex_shrink(0.0_f32)),
                Label::new(comments.to_string()).style(|s| {
                    s.font_size(theme::TEXT_BADGE)
                        .color(theme::fg_muted())
                        .selectable(false)
                }),
            ))
            .style(|s| s.items_center().gap(4.0).flex_shrink(0.0_f32))
            .into_any(),
        );
    }
    Stack::horizontal_from_iter(items)
        .style(|s| {
            s.items_center()
                .gap(6.0)
                .width_full()
                .min_width(0.0)
                .margin_top(2.0)
        })
        .into_any()
}

#[allow(clippy::too_many_arguments)]
fn commit_card_view(
    repo: String,
    short_sha: String,
    subject: String,
    body_excerpt: String,
    author_login: String,
    author_name: String,
    author_avatar_url: String,
    committed_at: Option<jiff::Timestamp>,
    churn: Option<(u32, u32)>,
    changed_files: Option<u32>,
    target: Target,
    state: Option<AppState>,
    close: impl Fn() + Clone + 'static,
) -> AnyView {
    let avatar_repo = repo.clone();
    let when_text = committed_at.map(|at| {
        let now = state
            .map(|app| app.now.get_untracked())
            .unwrap_or_else(jiff::Timestamp::now);
        timefmt::relative(at, now)
    });
    let header_left = Stack::horizontal((
        sidebar_glyph(SidebarIcon::Branch, theme::fg_muted)
            .style(|s| s.size(13.0, 13.0).flex_shrink(0.0_f32)),
        Label::derived(move || repo.clone()).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_muted())
                .text_ellipsis()
                .min_width(0.0)
                .selectable(false)
        }),
        Label::derived(move || short_sha.clone()).style(|s| {
            s.font_family(theme::CODE_FONT_STACK.to_string())
                .font_size(theme::TEXT_BADGE)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .flex_shrink(0.0_f32)
                .selectable(false)
        }),
        match when_text {
            Some(when) => Label::derived(move || format!("\u{00b7} {when}"))
                .style(|s| {
                    s.font_size(theme::TEXT_BADGE)
                        .color(theme::fg_subtle())
                        .flex_shrink(0.0_f32)
                        .selectable(false)
                })
                .into_any(),
            None => Empty::new().into_any(),
        },
    ))
    .style(|s| {
        s.items_center()
            .gap(5.0)
            .min_width(0.0)
            .flex_grow(1.0_f32)
            .flex_basis(0.0)
    });

    let header = header_strip(
        Stack::horizontal((header_left, nav_row::churn(churn)))
            .style(|s| s.items_center().gap(8.0).width_full().min_width(0.0)),
        false,
    );

    let title_view = Label::derived(move || subject.clone())
        .debug_name("link-preview-title")
        .on_event_stop(el::Click, move |_, _| {
            close();
            follow_target(&target);
        })
        .style(|s| {
            clickable(s)
                .font_size(theme::TEXT_META)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .line_height(1.35)
                .text_overflow(WRAP_ANYWHERE)
                .width_full()
                .selectable(false)
        });

    let excerpt_view = if body_excerpt.is_empty() {
        Empty::new().into_any()
    } else {
        Label::derived(move || body_excerpt.clone())
            .style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::fg_muted())
                    .line_height(1.4)
                    .text_overflow(WRAP_ANYWHERE)
                    .width_full()
                    .selectable(false)
            })
            .into_any()
    };

    let author_label = if !author_login.is_empty() {
        author_login
    } else {
        author_name
    };
    let files_note = changed_files.map(|n| {
        if n == 1 {
            "1 file".to_string()
        } else {
            format!("{n} files")
        }
    });
    let footer = if author_label.is_empty() && files_note.is_none() {
        Empty::new().into_any()
    } else {
        let mut items: Vec<AnyView> = Vec::new();
        if !author_label.is_empty() {
            if let Some(app) = state {
                if !author_avatar_url.is_empty() {
                    let url = author_avatar_url.clone();
                    let seed = author_label.clone();
                    items.push(
                        crate::ui::widgets::avatar_for_repo(
                            app,
                            move || url.clone(),
                            16.0,
                            seed,
                            Some(avatar_repo),
                        )
                        .style(|s| s.flex_shrink(0.0_f32))
                        .into_any(),
                    );
                }
            }
            items.push(
                Label::derived(move || author_label.clone())
                    .style(|s| {
                        s.font_size(theme::TEXT_BADGE)
                            .font_weight(theme::weight_emphasis())
                            .color(theme::fg_muted())
                            .selectable(false)
                    })
                    .into_any(),
            );
        }
        if let Some(files) = files_note {
            items.push(Empty::new().style(|s| s.flex_grow(1.0_f32)).into_any());
            items.push(
                Label::derived(move || files.clone())
                    .style(|s| {
                        s.font_size(theme::TEXT_BADGE)
                            .color(theme::fg_subtle())
                            .selectable(false)
                    })
                    .into_any(),
            );
        }
        Stack::horizontal_from_iter(items)
            .style(|s| s.items_center().gap(6.0).width_full().margin_top(2.0))
            .into_any()
    };

    Stack::vertical((
        header,
        Stack::vertical((title_view, excerpt_view, footer)).style(|s| {
            s.flex_col()
                .width_full()
                .padding_horiz(12.0)
                .padding_vert(10.0)
                .gap(7.0)
        }),
    ))
    .debug_name("link-preview-commit")
    .style(|s| s.flex_col().width_full())
    .into_any()
}

#[allow(clippy::too_many_arguments)]
fn discussion_card_view(
    repo: String,
    number: u64,
    title: String,
    category: String,
    answered: bool,
    author_login: String,
    author_avatar_url: String,
    created_at: Option<jiff::Timestamp>,
    body_excerpt: String,
    comments: u32,
    target: Target,
    state: Option<AppState>,
    close: impl Fn() + Clone + 'static,
) -> AnyView {
    let when_text = created_at.map(|at| {
        let now = state
            .map(|app| app.now.get_untracked())
            .unwrap_or_else(jiff::Timestamp::now);
        timefmt::relative(at, now)
    });
    let repo_num = format!("{repo} #{number}");
    let header_left = Stack::horizontal((
        sidebar_glyph(SidebarIcon::ThreadHollow, theme::fg_muted)
            .style(|s| s.size(13.0, 13.0).flex_shrink(0.0_f32)),
        Label::derived(move || repo_num.clone()).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_muted())
                .text_ellipsis()
                .min_width(0.0)
                .selectable(false)
        }),
        if category.is_empty() {
            Empty::new().into_any()
        } else {
            Label::derived(move || format!("\u{00b7} {category}"))
                .style(|s| {
                    s.font_size(theme::TEXT_BADGE)
                        .color(theme::fg_subtle())
                        .flex_shrink(0.0_f32)
                        .selectable(false)
                })
                .into_any()
        },
        match when_text {
            Some(when) => Label::derived(move || format!("\u{00b7} {when}"))
                .style(|s| {
                    s.font_size(theme::TEXT_BADGE)
                        .color(theme::fg_subtle())
                        .flex_shrink(0.0_f32)
                        .selectable(false)
                })
                .into_any(),
            None => Empty::new().into_any(),
        },
    ))
    .style(|s| {
        s.items_center()
            .gap(5.0)
            .min_width(0.0)
            .flex_grow(1.0_f32)
            .flex_basis(0.0)
    });

    let answered_badge = if answered {
        Stack::horizontal((
            sidebar_glyph(SidebarIcon::Check, theme::open)
                .style(|s| s.size(12.0, 12.0).flex_shrink(0.0_f32)),
            Label::new("Answered").style(|s| {
                s.font_size(11.0)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::open())
                    .selectable(false)
            }),
        ))
        .style(|s| s.items_center().gap(3.0).flex_shrink(0.0_f32))
        .into_any()
    } else {
        Empty::new().into_any()
    };

    let header = header_strip(
        Stack::horizontal((header_left, answered_badge))
            .style(|s| s.items_center().gap(8.0).width_full().min_width(0.0)),
        false,
    );

    let title_view = Label::derived(move || title.clone())
        .debug_name("link-preview-title")
        .on_event_stop(el::Click, move |_, _| {
            close();
            follow_target(&target);
        })
        .style(|s| {
            clickable(s)
                .font_size(theme::TEXT_META)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .line_height(1.35)
                .text_overflow(WRAP_ANYWHERE)
                .width_full()
                .selectable(false)
        });

    let excerpt_view = if body_excerpt.is_empty() {
        Empty::new().into_any()
    } else {
        Label::derived(move || body_excerpt.clone())
            .style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::fg_muted())
                    .line_height(1.4)
                    .text_overflow(WRAP_ANYWHERE)
                    .width_full()
                    .selectable(false)
            })
            .into_any()
    };

    let footer = meta_footer(state, repo, author_login, author_avatar_url, comments, None);

    Stack::vertical((
        header,
        Stack::vertical((title_view, excerpt_view, footer)).style(|s| {
            s.flex_col()
                .width_full()
                .padding_horiz(12.0)
                .padding_vert(10.0)
                .gap(7.0)
        }),
    ))
    .debug_name("link-preview-discussion")
    .style(|s| s.flex_col().width_full())
    .into_any()
}

#[allow(clippy::too_many_arguments)]
fn release_card_view(
    repo: String,
    tag: String,
    name: String,
    prerelease: bool,
    draft: bool,
    author_login: String,
    author_avatar_url: String,
    published_at: Option<jiff::Timestamp>,
    body_excerpt: String,
    target: Target,
    state: Option<AppState>,
    close: impl Fn() + Clone + 'static,
) -> AnyView {
    let avatar_repo = repo.clone();
    let when_text = published_at.map(|at| {
        let now = state
            .map(|app| app.now.get_untracked())
            .unwrap_or_else(jiff::Timestamp::now);
        timefmt::relative(at, now)
    });
    let tag_badge = if draft {
        Some("Draft")
    } else if prerelease {
        Some("Pre-release")
    } else {
        None
    };
    let header_left = Stack::horizontal((
        sidebar_glyph(SidebarIcon::Tag, theme::fg_muted)
            .style(|s| s.size(13.0, 13.0).flex_shrink(0.0_f32)),
        Label::derived(move || repo.clone()).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_muted())
                .text_ellipsis()
                .min_width(0.0)
                .selectable(false)
        }),
        Label::derived(move || tag.clone()).style(|s| {
            s.font_family(theme::CODE_FONT_STACK.to_string())
                .font_size(theme::TEXT_BADGE)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .flex_shrink(0.0_f32)
                .selectable(false)
        }),
        match tag_badge {
            Some(badge) => Label::new(badge)
                .style(|s| {
                    s.font_size(11.0)
                        .color(theme::fg_muted())
                        .padding_horiz(5.0)
                        .padding_vert(1.0)
                        .border_radius(999.0)
                        .background(theme::badge_bg())
                        .flex_shrink(0.0_f32)
                        .selectable(false)
                })
                .into_any(),
            None => Empty::new().into_any(),
        },
    ))
    .style(|s| {
        s.items_center()
            .gap(5.0)
            .min_width(0.0)
            .flex_grow(1.0_f32)
            .flex_basis(0.0)
    });

    let header = header_strip(
        Stack::horizontal((
            header_left,
            match when_text {
                Some(when) => Label::derived(move || when.clone())
                    .style(|s| {
                        s.font_size(theme::TEXT_BADGE)
                            .color(theme::fg_subtle())
                            .flex_shrink(0.0_f32)
                            .selectable(false)
                    })
                    .into_any(),
                None => Empty::new().into_any(),
            },
        ))
        .style(|s| s.items_center().gap(8.0).width_full().min_width(0.0)),
        false,
    );

    let title_view = Label::derived(move || name.clone())
        .debug_name("link-preview-title")
        .on_event_stop(el::Click, move |_, _| {
            close();
            follow_target(&target);
        })
        .style(|s| {
            clickable(s)
                .font_size(theme::TEXT_META)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .line_height(1.35)
                .text_overflow(WRAP_ANYWHERE)
                .width_full()
                .selectable(false)
        });

    let excerpt_view = if body_excerpt.is_empty() {
        Empty::new().into_any()
    } else {
        Label::derived(move || body_excerpt.clone())
            .style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::fg_muted())
                    .line_height(1.4)
                    .text_overflow(WRAP_ANYWHERE)
                    .width_full()
                    .selectable(false)
            })
            .into_any()
    };

    let footer = meta_footer(state, avatar_repo, author_login, author_avatar_url, 0, None);

    Stack::vertical((
        header,
        Stack::vertical((title_view, excerpt_view, footer)).style(|s| {
            s.flex_col()
                .width_full()
                .padding_horiz(12.0)
                .padding_vert(10.0)
                .gap(7.0)
        }),
    ))
    .debug_name("link-preview-release")
    .style(|s| s.flex_col().width_full())
    .into_any()
}

#[allow(clippy::too_many_arguments)]
fn repository_card_view(
    repo: String,
    description: String,
    language: Option<(String, Option<String>)>,
    stars: u32,
    is_private: bool,
    is_archived: bool,
    target: Target,
    close: impl Fn() + Clone + 'static,
) -> AnyView {
    let badge = if is_archived {
        Some("Archived")
    } else if is_private {
        Some("Private")
    } else {
        None
    };
    let repo_title = repo.clone();
    let header = header_strip(
        Stack::horizontal((
            sidebar_glyph(SidebarIcon::Repository, theme::fg_muted)
                .style(|s| s.size(14.0, 14.0).flex_shrink(0.0_f32)),
            Label::derived(move || repo_title.clone())
                .debug_name("link-preview-title")
                .on_event_stop(el::Click, move |_, _| {
                    close();
                    follow_target(&target);
                })
                .style(|s| {
                    clickable(s)
                        .font_size(theme::TEXT_META)
                        .font_weight(theme::weight_emphasis())
                        .color(theme::fg())
                        .text_ellipsis()
                        .min_width(0.0)
                        .flex_grow(1.0_f32)
                        .flex_basis(0.0)
                        .selectable(false)
                }),
            match badge {
                Some(label) => Label::new(label)
                    .style(|s| {
                        s.font_size(11.0)
                            .color(theme::fg_muted())
                            .padding_horiz(5.0)
                            .padding_vert(1.0)
                            .border_radius(999.0)
                            .background(theme::badge_bg())
                            .flex_shrink(0.0_f32)
                            .selectable(false)
                    })
                    .into_any(),
                None => Empty::new().into_any(),
            },
        ))
        .style(|s| s.items_center().gap(6.0).width_full().min_width(0.0)),
        description.is_empty() && language.is_none() && stars == 0,
    );

    if description.is_empty() && language.is_none() && stars == 0 {
        return header.debug_name("link-preview-repo").into_any();
    }

    let desc_view = if description.is_empty() {
        Empty::new().into_any()
    } else {
        Label::derived(move || description.clone())
            .style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::fg_muted())
                    .line_height(1.4)
                    .text_overflow(WRAP_ANYWHERE)
                    .width_full()
                    .selectable(false)
            })
            .into_any()
    };

    let mut meta: Vec<AnyView> = Vec::new();
    if let Some((lang_name, lang_color)) = language {
        let dot_color = lang_color
            .as_deref()
            .and_then(parse_hex_color)
            .unwrap_or_else(theme::fg_subtle);
        meta.push(
            Stack::horizontal((
                Empty::new().style(move |s| {
                    s.size(8.0, 8.0)
                        .border_radius(4.0)
                        .background(dot_color)
                        .flex_shrink(0.0_f32)
                }),
                Label::derived(move || lang_name.clone()).style(|s| {
                    s.font_size(theme::TEXT_BADGE)
                        .color(theme::fg_muted())
                        .selectable(false)
                }),
            ))
            .style(|s| s.items_center().gap(5.0))
            .into_any(),
        );
    }
    if stars > 0 {
        let stars_label = format!("\u{2605} {}", compact_count(stars));
        meta.push(
            Label::derived(move || stars_label.clone())
                .style(|s| {
                    s.font_size(theme::TEXT_BADGE)
                        .color(theme::fg_muted())
                        .selectable(false)
                })
                .into_any(),
        );
    }
    let meta_row = if meta.is_empty() {
        Empty::new().into_any()
    } else {
        Stack::horizontal_from_iter(meta)
            .style(|s| s.items_center().gap(10.0).width_full())
            .into_any()
    };

    Stack::vertical((
        header,
        Stack::vertical((desc_view, meta_row)).style(|s| {
            s.flex_col()
                .width_full()
                .padding_horiz(12.0)
                .padding_vert(9.0)
                .gap(7.0)
        }),
    ))
    .debug_name("link-preview-repo")
    .style(|s| s.flex_col().width_full())
    .into_any()
}

// ---------------------------------------------------------------------
// Code snippet & multi-definition cards
// ---------------------------------------------------------------------

fn format_code_location(path: &str, line: Option<usize>, end_line: Option<usize>) -> String {
    match (line, end_line) {
        (Some(s), Some(e)) if e > s => format!("{path}:{s}-{e}"),
        (Some(s), _) => format!("{path}:{s}"),
        (None, _) => path.to_string(),
    }
}

fn code_preview_view(
    preview: Rc<CodePreview>,
    target: Target,
    close: impl Fn() + Clone + 'static,
) -> AnyView {
    let location = format_code_location(&preview.path, preview.focus_start, preview.focus_end);
    let trailing: AnyView = if let Some(outside) = preview.outside.clone() {
        Label::derived(move || outside.clone())
            .style(|s| {
                s.font_size(11.0)
                    .color(theme::fg_muted())
                    .padding_horiz(6.0)
                    .padding_vert(1.0)
                    .border_radius(999.0)
                    .background(theme::badge_bg())
                    .flex_shrink(0.0_f32)
                    .selectable(false)
            })
            .into_any()
    } else if preview.focus_start.is_none() && preview.total_lines > 0 {
        let count = if preview.total_lines == 1 {
            "1 line".to_string()
        } else {
            format!("{} lines", preview.total_lines)
        };
        Label::derived(move || count.clone())
            .style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::fg_subtle())
                    .flex_shrink(0.0_f32)
                    .selectable(false)
            })
            .into_any()
    } else {
        Empty::new().into_any()
    };

    let open_header = target.clone();
    let close_header = close.clone();
    let header = header_strip(
        Stack::horizontal((
            sidebar_glyph(SidebarIcon::File, theme::fg_muted)
                .style(|s| s.size(13.0, 13.0).flex_shrink(0.0_f32)),
            Label::derived(move || location.clone())
                .debug_name("link-preview-code-path")
                .style(|s| {
                    s.font_family(theme::CODE_FONT_STACK.to_string())
                        .font_size(theme::TEXT_BADGE)
                        .font_weight(theme::weight_emphasis())
                        .color(theme::fg())
                        .text_ellipsis()
                        .min_width(0.0)
                        .flex_grow(1.0_f32)
                        .flex_basis(0.0)
                        .selectable(false)
                }),
            trailing,
        ))
        .on_event_stop(el::Click, move |_, _| {
            close_header();
            follow_target(&open_header);
        })
        .style(|s| {
            clickable(s)
                .items_center()
                .gap(6.0)
                .width_full()
                .min_width(0.0)
        }),
        false,
    );

    let body: AnyView = if preview.binary {
        Container::new(Label::new("Binary file").style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_subtle())
                .selectable(false)
        }))
        .style(|s| s.padding_horiz(12.0).padding_vert(9.0))
        .into_any()
    } else if preview.lines.is_empty() {
        Container::new(Label::new("Empty file").style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_subtle())
                .selectable(false)
        }))
        .style(|s| s.padding_horiz(12.0).padding_vert(9.0))
        .into_any()
    } else {
        let per_line_spans = highlight_snippet(&preview.path, &preview.lines);
        let focus = preview
            .focus_start
            .map(|s| (s, preview.focus_end.unwrap_or(s)));
        let rows: Vec<AnyView> = preview
            .lines
            .iter()
            .zip(per_line_spans)
            .enumerate()
            .map(|(idx, (text, spans))| {
                let line_no = preview.start_line + idx;
                let focused = focus.is_some_and(|(s, e)| line_no >= s && line_no <= e);
                code_preview_line(line_no, text.clone(), spans, focused)
            })
            .collect();
        Stack::vertical_from_iter(rows)
            .on_event_stop(el::Click, move |_, _| {
                close();
                follow_target(&target);
            })
            .style(|s| clickable(s).flex_col().width_full().padding_vert(5.0))
            .into_any()
    };

    Stack::vertical((header, body))
        .debug_name("link-preview-code")
        .style(|s| s.flex_col().width_full())
        .into_any()
}

fn code_preview_line(
    line_no: usize,
    text: String,
    spans: Vec<perch_syntax::Span>,
    focused: bool,
) -> AnyView {
    let number = line_no.to_string();
    let code = highlighted_code_text(text, spans);
    Stack::horizontal((
        // Left accent bar on focused line(s).
        Empty::new().style(move |s| {
            s.width(2.0)
                .height_full()
                .flex_shrink(0.0_f32)
                .background(if focused {
                    theme::link()
                } else {
                    Color::TRANSPARENT
                })
        }),
        Label::derived(move || number.clone()).style(move |s| {
            s.width(CODE_GUTTER_WIDTH)
                .padding_right(10.0)
                .text_align(floem::text::Alignment::End)
                .font_family(theme::CODE_FONT_STACK.to_string())
                .font_size(theme::TEXT_BADGE)
                .color(if focused {
                    theme::fg_muted()
                } else {
                    theme::gutter_fg()
                })
                .selectable(false)
                .flex_shrink(0.0_f32)
        }),
        code,
    ))
    .debug_name(if focused {
        "link-preview-code-line-focused"
    } else {
        "link-preview-code-line"
    })
    .style(move |s| {
        let s = s
            .items_center()
            .width_full()
            .height(CODE_LINE_HEIGHT)
            .padding_right(12.0);
        if focused {
            s.background(theme::link().with_alpha(0.09))
        } else {
            s
        }
    })
    .into_any()
}

fn definitions_view(
    state: ReviewState,
    name: String,
    locations: Arc<Vec<Located>>,
    close: impl Fn() + Clone + 'static,
) -> AnyView {
    let total = locations.len();
    let count_label = format!("{total} definitions");
    let header_name = name.clone();
    let header_open_name = name.clone();
    let header_locations = locations.clone();
    let header_close = close.clone();
    let header = header_strip(
        Stack::horizontal((
            sidebar_glyph(SidebarIcon::Source, theme::fg_muted)
                .style(|s| s.size(13.0, 13.0).flex_shrink(0.0_f32)),
            Label::derived(move || header_name.clone()).style(|s| {
                s.font_family(theme::CODE_FONT_STACK.to_string())
                    .font_size(theme::TEXT_BADGE)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::fg())
                    .text_ellipsis()
                    .min_width(0.0)
                    .flex_grow(1.0_f32)
                    .flex_basis(0.0)
                    .selectable(false)
            }),
            Label::derived(move || count_label.clone()).style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::fg_subtle())
                    .flex_shrink(0.0_f32)
                    .selectable(false)
            }),
        ))
        .on_event_stop(el::Click, move |_, _| {
            header_close();
            state.go_to_definitions(&header_open_name, &header_locations);
        })
        .style(|s| {
            clickable(s)
                .items_center()
                .gap(6.0)
                .width_full()
                .min_width(0.0)
        }),
        false,
    );

    let mut rows: Vec<AnyView> = locations
        .iter()
        .take(MAX_INLINE_DEFS)
        .cloned()
        .map(|loc| {
            let loc_path = format!("{}:{}", loc.path, loc.line);
            let outside = loc.outside.clone();
            let spans = highlight_single_line(&loc.path, &loc.text);
            let snippet = highlighted_code_text(loc.text.clone(), spans);
            let row_close = close.clone();
            Stack::vertical((
                Stack::horizontal((
                    Label::derived(move || loc_path.clone()).style(|s| {
                        s.font_family(theme::CODE_FONT_STACK.to_string())
                            .font_size(11.0)
                            .color(theme::fg_muted())
                            .text_ellipsis()
                            .min_width(0.0)
                            .flex_grow(1.0_f32)
                            .flex_basis(0.0)
                            .selectable(false)
                    }),
                    match outside {
                        Some(chip) => Label::derived(move || chip.clone())
                            .style(|s| {
                                s.font_size(10.5)
                                    .color(theme::fg_subtle())
                                    .padding_horiz(5.0)
                                    .border_radius(999.0)
                                    .background(theme::badge_bg())
                                    .flex_shrink(0.0_f32)
                                    .selectable(false)
                            })
                            .into_any(),
                        None => Empty::new().into_any(),
                    },
                ))
                .style(|s| s.items_center().gap(6.0).width_full().min_width(0.0)),
                snippet,
            ))
            .debug_name("link-preview-def-row")
            .on_event_stop(el::Click, move |_, _| {
                row_close();
                if state.tab.get_untracked() != crate::review::model::ItemTab::Code {
                    state.show_tab(crate::review::model::ItemTab::Code);
                }
                state.open_located(&loc);
            })
            .style(|s| {
                clickable(s)
                    .flex_col()
                    .width_full()
                    .padding_horiz(12.0)
                    .padding_vert(5.0)
                    .gap(1.0)
                    .hover(|s| s.background(theme::fg().with_alpha(0.05)))
            })
            .into_any()
        })
        .collect();

    if total > MAX_INLINE_DEFS {
        let more = total - MAX_INLINE_DEFS;
        let more_name = name;
        let more_locations = locations;
        rows.push(
            Label::new(format!("+{more} more definitions\u{2026}"))
                .on_event_stop(el::Click, move |_, _| {
                    close();
                    state.go_to_definitions(&more_name, &more_locations);
                })
                .style(|s| {
                    clickable(s)
                        .font_size(theme::TEXT_BADGE)
                        .color(theme::link())
                        .padding_horiz(12.0)
                        .padding_vert(5.0)
                        .width_full()
                        .selectable(false)
                })
                .into_any(),
        );
    }

    Stack::vertical((
        header,
        Stack::vertical_from_iter(rows).style(|s| s.flex_col().width_full().padding_vert(4.0)),
    ))
    .debug_name("link-preview-definitions")
    .style(|s| s.flex_col().width_full())
    .into_any()
}

// ---------------------------------------------------------------------
// Syntax highlighting & formatting helpers
// ---------------------------------------------------------------------

/// Highlight a multi-line code snippet once with tree-sitter and split
/// the resulting spans per line (with byte offsets relative to each line).
pub(crate) fn highlight_snippet(path: &str, lines: &[String]) -> Vec<Vec<perch_syntax::Span>> {
    let Some(lang) = perch_syntax::Language::from_path(path) else {
        return vec![Vec::new(); lines.len()];
    };
    let joined = lines.join("\n");
    let all_spans = perch_syntax::highlight(lang, &joined);
    if all_spans.is_empty() {
        return vec![Vec::new(); lines.len()];
    }
    let mut per_line = vec![Vec::new(); lines.len()];
    let mut line_starts = Vec::with_capacity(lines.len());
    let mut offset = 0usize;
    for line in lines {
        line_starts.push((offset, offset + line.len()));
        offset += line.len() + 1; // '\n'
    }
    let mut line_idx = 0usize;
    for span in all_spans {
        let span_start = span.start_usize();
        let span_end = span.end_usize();
        while line_idx < line_starts.len() && line_starts[line_idx].1 <= span_start {
            line_idx += 1;
        }
        let mut cur = line_idx;
        while cur < line_starts.len() && line_starts[cur].0 < span_end {
            let (ls, le) = line_starts[cur];
            let s = span_start.max(ls) - ls;
            let e = span_end.min(le) - ls;
            if s < e {
                per_line[cur].push(perch_syntax::Span {
                    start: s as u32,
                    end: e as u32,
                    capture: span.capture,
                });
            }
            cur += 1;
        }
    }
    per_line
}

fn highlight_single_line(path: &str, line: &str) -> Vec<perch_syntax::Span> {
    let Some(lang) = perch_syntax::Language::from_path(path) else {
        return Vec::new();
    };
    perch_syntax::highlight(lang, line)
}

fn highlighted_code_text(text: String, spans: Vec<perch_syntax::Span>) -> AnyView {
    if spans.is_empty() {
        return Label::new(text)
            .style(|s| {
                s.font_family(theme::CODE_FONT_STACK.to_string())
                    .font_size(theme::TEXT_BADGE)
                    .color(theme::fg())
                    .text_ellipsis()
                    .min_width(0.0)
                    .flex_grow(1.0_f32)
                    .selectable(false)
            })
            .into_any();
    }
    rich_text(String::new(), AttrsList::new(Attrs::new()), move || {
        snippet_layout(&text, &spans)
    })
    .style(|s| s.width_full().selectable(false))
    .clip()
    .style(|s| s.height(CODE_LINE_HEIGHT).flex_grow(1.0_f32).min_width(0.0))
    .into_any()
}

fn snippet_layout(text: &str, spans: &[perch_syntax::Span]) -> (String, AttrsList) {
    let palette = theme::current_palette();
    let default = Attrs::new()
        .family(theme::code_font_families())
        .font_size(theme::TEXT_BADGE)
        .weight(theme::weight_body())
        .color(theme::fg())
        .line_height(LineHeightValue::Pt(CODE_LINE_HEIGHT as f32));
    let mut attrs = AttrsList::new(default.clone());
    for span in spans {
        let start = span.start_usize();
        let end = span.end_usize().min(text.len());
        if start < end && text.is_char_boundary(start) && text.is_char_boundary(end) {
            attrs.add_span(
                start..end,
                default
                    .clone()
                    .color(theme::syntax_color_for(palette, span.capture_usize())),
            );
        }
    }
    (text.to_string(), attrs)
}

fn parse_hex_color(hex: &str) -> Option<Color> {
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color::from_rgb8(r, g, b))
}

fn compact_count(n: u32) -> String {
    if n < 1_000 {
        n.to_string()
    } else if n < 1_000_000 {
        format!("{:.1}k", f64::from(n) / 1_000.0)
    } else {
        format!("{:.1}M", f64::from(n) / 1_000_000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use floem::headless::{HeadlessHarness, TestRoot};

    thread_local! {
        pub(super) static WAITS: RefCell<Vec<Box<dyn FnOnce()>>> = RefCell::default();
        pub(super) static WANTED_GITHUB: RefCell<Vec<String>> = RefCell::default();
        pub(super) static WANTED_CODE: RefCell<Vec<String>> = RefCell::default();
    }

    fn drain_waits(harness: &mut HeadlessHarness) {
        let pending = WAITS.with(|w| std::mem::take(&mut *w.borrow_mut()));
        for action in pending {
            action();
        }
        settle(harness);
    }

    fn settle(harness: &mut HeadlessHarness) {
        for _ in 0..3 {
            harness.rebuild();
            harness.paint();
        }
    }

    fn named(id: ViewId, needle: &str) -> Option<ViewId> {
        if id.debug_name().contains(needle) {
            return Some(id);
        }
        id.children()
            .into_iter()
            .find_map(|child| named(child, needle))
    }

    fn clear_test_state() {
        close_active();
        WAITS.with(|w| w.borrow_mut().clear());
        WANTED_GITHUB.with(|w| w.borrow_mut().clear());
        WANTED_CODE.with(|w| w.borrow_mut().clear());
        let store = cache();
        store.account_revision.set(0);
        store.github.borrow_mut().clear();
        store.github_order.borrow_mut().clear();
        store.github_asked.borrow_mut().clear();
        store.code.borrow_mut().clear();
        store.code_order.borrow_mut().clear();
        store.code_asked.borrow_mut().clear();
    }

    #[test]
    fn gitlab_hover_routes_the_mounted_nested_project_and_seeds_the_requested_kind() {
        let app = AppState::new();
        let repo: perch_core::RepoKey = "lab.example:8443/Team/Sub/Widget".parse().unwrap();
        let first = perch_forge::ForgeSummary {
            id: perch_core::ForgeId::new("company").unwrap(),
            kind: perch_core::ForgeKind::GitLab,
            host: repo.host().into(),
            web_base_path: Some("/apps/git".into()),
            plain_http: false,
            experimental: false,
            capabilities: perch_forge::ForgeCapabilities::empty(),
            auth_status: perch_forge::ForgeAuthStatus::Connected {
                viewer: Some("reader".into()),
            },
            viewer_identity: None,
        };
        let config = perch_core::Config::parse(
            r#"
            [forge.providers.company]
            kind="gitlab"
            host="lab.example:8443"
            web_base_path="/apps/git"
            default=true
            [forge.providers.enterprise]
            kind="github"
            host="lab.example:8443"
            web_base_path="/ghe"
            owners=["other"]
        "#,
        )
        .unwrap();
        let routes = perch_core::ForgeRoutes::new(&config.resolved_forges(), &config);
        app.settings_file.set(Some(crate::backend::SettingsFile {
            path: Default::default(),
            config: Some(std::sync::Arc::new(config.to_client_config())),
            error: None,
            present: Default::default(),
            warnings: vec![],
            knowledge_problems: Default::default(),
            client_overlay_only: false,
            editable_providers: Default::default(),
            detected_cli_hosts: Vec::new(),
        }));
        let second = perch_forge::ForgeSummary {
            id: perch_core::ForgeId::new("enterprise").unwrap(),
            kind: perch_core::ForgeKind::GitHub,
            web_base_path: Some("/ghe".into()),
            capabilities: perch_forge::ForgeCapabilities::ISSUES,
            ..first.clone()
        };
        app.apply(crate::backend::Event::Forges(
            perch_forge::ForgeSnapshot::new(vec![first, second], Some(routes)),
        ));
        let issue = ItemSubject::Issue(serde_json::from_value(serde_json::json!({
            "repo":repo,"number":7,"title":"Issue seven","state":"open","updated_at":"2026-10-01T00:00:00Z"
        })).unwrap());
        let pr = ItemSubject::PullRequest(serde_json::from_value(serde_json::json!({
            "repo":repo,"number":7,"title":"MR seven","state":"open","author_login":"writer","author_avatar_url":"",
            "head_sha":"head","head_ref":"topic","base_sha":"base","base_ref":"main","draft":false,"merged":false,
            "additions":0,"deletions":0,"changed_files":0
        })).unwrap());
        let item = |subject: ItemSubject| {
            let mut item = perch_core::Item::new(subject.repo(), jiff::Timestamp::UNIX_EPOCH);
            item.subject = Some(subject);
            item
        };
        let ItemSubject::PullRequest(mut gh_pr) = pr.clone() else {
            unreachable!()
        };
        gh_pr.repo = perch_core::RepoKey::new(repo.host(), "other/tools").unwrap();
        gh_pr.title = "Enterprise PR".into();
        app.items.set(vec![item(ItemSubject::PullRequest(gh_pr))]);
        let gh_url = "https://lab.example:8443/ghe/other/tools/pull/7";
        let gh_target = app.configured_forge_hosts().preview(gh_url).unwrap();
        assert!(
            matches!(seed_from_items(Some(app), &gh_target), Some(GitHubPreview::PullRequest {title,..}) if title == "Enterprise PR")
        );
        for (url, opens) in [
            ("https://lab.example:8443/ghe/other/tools/issues/7", true),
            (
                "https://lab.example:8443/apps/git/Team/Sub/Widget/-/issues/7",
                false,
            ),
            (
                "https://lab.example:8443/apps/git/other/tools/-/issues/7",
                false,
            ),
        ] {
            assert_eq!(crate::ui::open_box::opens_here(app, url), opens, "{url}");
        }
        let issues_first = vec![item(issue.clone()), item(pr.clone())];
        let mrs_first = vec![item(pr), item(issue)];
        let store = LinkPreviews::default();
        for (path, items, expected) in [
            (
                "issues",
                mrs_first,
                "subject:lab.example:8443/team/sub/widget#7",
            ),
            (
                "merge_requests",
                issues_first,
                "change:lab.example:8443/team/sub/widget!7",
            ),
        ] {
            app.items.set(items);
            let target = Target::Url(format!(
                "https://LAB.example:8443/apps/git/Team/Sub/Widget/-/{path}/7#note_123"
            ));
            let (content, Some(WaitingFor::GitHub(key)), _) =
                resolve_initial(&store, &target, Some(app)).unwrap()
            else {
                panic!("missing hover request")
            };
            assert_eq!(key, expected);
            let CardContent::GitHub(preview) = content else {
                panic!("missing cached subject preview")
            };
            assert!(match preview.as_ref() {
                GitHubPreview::Issue { title, .. } => path == "issues" && title == "Issue seven",
                GitHubPreview::PullRequest { title, .. } =>
                    path == "merge_requests" && title == "MR seven",
                _ => false,
            });
        }
        for url in [
            "https://lab.example:8443/sibling/Team/Sub/Widget/-/issues/7",
            "https://lab.example/Team/Sub/Widget/-/issues/7",
            "https://other.example:8443/apps/git/Team/Sub/Widget/-/issues/7",
        ] {
            assert!(parse_forge_url(Some(app), url).is_none());
        }
    }

    #[test]
    fn github_preview_opens_loading_then_upgrades_and_stays_open_while_hovered() {
        clear_test_state();
        let root = TestRoot::new();
        let target = Target::Url("https://github.com/slatedb/slatedb/issues/2245".into());
        let trigger = with_link_preview(
            Empty::new()
                .debug_name("gh-link")
                .style(|s| s.size(60.0, 16.0)),
            target,
        );
        let page =
            Container::new(trigger).style(|s| s.size_full().padding_left(40.0).padding_top(30.0));
        let mut harness = HeadlessHarness::new_with_size(root, page, 800.0, 500.0);
        settle(&mut harness);

        harness.pointer_move(50.0, 38.0);
        settle(&mut harness);
        assert!(named(harness.root_id(), "link-preview-card").is_none());

        drain_waits(&mut harness);
        assert_eq!(
            WANTED_GITHUB.with(|w| std::mem::take(&mut *w.borrow_mut())),
            vec!["subject:github.com/slatedb/slatedb#2245".to_string()]
        );
        assert!(
            named(harness.root_id(), "link-preview-loading").is_some(),
            "loading card opens while waiting for GitHub"
        );

        github_arrived(
            "subject:github.com/slatedb/slatedb#2245".into(),
            LinkPreviewAnswer::Found(Box::new(GitHubPreview::PullRequest {
                repo: "slatedb/slatedb".into(),
                number: 2245,
                title: "Expose next_sync API".into(),
                state: SubjectState::PrOpen,
                author_login: "alice".into(),
                author_avatar_url: String::new(),
                created_at: None,
                merged_at: None,
                closed_at: None,
                body_excerpt: "Exposes next_sync to external callers.".into(),
                labels: vec![GhLabel {
                    name: "api".into(),
                    color: "0e8a16".into(),
                }],
                additions: 42,
                deletions: 7,
                changed_files: 3,
                comments: 4,
                head_ref: "feat/next-sync".into(),
                base_ref: "main".into(),
            })),
        );
        settle(&mut harness);
        assert!(
            named(harness.root_id(), "link-preview-github-subject").is_some(),
            "card upgrades in place once GitHub answers"
        );

        // Move pointer across the gap onto the card: stays open.
        let card_rect = named(harness.root_id(), "link-preview-card")
            .unwrap()
            .get_visual_rect_no_clip();
        let trigger_rect = named(harness.root_id(), "gh-link")
            .unwrap()
            .get_visual_rect_no_clip();
        assert_eq!(
            (card_rect.x0, card_rect.y0),
            (trigger_rect.x0, trigger_rect.y1 + GAP)
        );

        harness.pointer_move(card_rect.center().x, card_rect.center().y);
        drain_waits(&mut harness);
        assert!(
            named(harness.root_id(), "link-preview-card").is_some(),
            "card stays open while pointer is over it"
        );

        // Move pointer off both trigger and card: closes after grace.
        harness.pointer_move(700.0, 450.0);
        drain_waits(&mut harness);
        assert!(named(harness.root_id(), "link-preview-card").is_none());
    }

    #[test]
    fn code_snippet_highlights_lines_and_marks_focused_line() {
        let lines = vec![
            "/// Syncs the table.".to_string(),
            "pub fn next_sync(&self) -> bool {".to_string(),
            "    true".to_string(),
            "}".to_string(),
        ];
        let spans = highlight_snippet("slatedb/src/mem_table.rs", &lines);
        assert_eq!(spans.len(), 4);
        assert!(!spans[0].is_empty(), "comment is highlighted");
        assert!(!spans[1].is_empty(), "Rust signature is highlighted");
        for (line, line_spans) in lines.iter().zip(&spans) {
            for span in line_spans {
                assert!(span.start < span.end && span.end_usize() <= line.len());
            }
        }
    }

    #[test]
    fn multi_definition_preview_shows_clickable_definition_rows() {
        clear_test_state();
        let root = TestRoot::new();
        let review = ReviewState::new();
        let locations = Arc::new(vec![
            Located {
                path: "slatedb/src/mem_table.rs".into(),
                outside: None,
                line: 263,
                character: 7,
                text: "pub fn next_sync(&self) -> bool {".into(),
                base: false,
            },
            Located {
                path: "slatedb/src/db.rs".into(),
                outside: None,
                line: 98,
                character: 7,
                text: "pub async fn next_sync(&self) {".into(),
                base: false,
            },
        ]);
        let target = Target::Local {
            tip: "2 definitions".into(),
            open: Rc::new(|| {}),
            link: None,
            preview: Some(Preview::Definitions {
                state: Rc::new(review),
                name: "next_sync".into(),
                locations,
            }),
        };
        let trigger = with_link_preview(
            Empty::new()
                .debug_name("sym-link")
                .style(|s| s.size(60.0, 16.0)),
            target,
        );
        let page =
            Container::new(trigger).style(|s| s.size_full().padding_left(40.0).padding_top(30.0));
        let mut harness = HeadlessHarness::new_with_size(root, page, 800.0, 500.0);
        settle(&mut harness);

        harness.pointer_move(50.0, 38.0);
        drain_waits(&mut harness);
        assert!(named(harness.root_id(), "link-preview-definitions").is_some());
        let row = named(harness.root_id(), "link-preview-def-row").unwrap();
        let center = row.get_visual_rect_no_clip().center();
        harness.click(center.x, center.y);
        settle(&mut harness);
        assert!(
            named(harness.root_id(), "link-preview-card").is_none(),
            "clicking a definition closes the card"
        );
    }

    #[test]
    fn loaded_file_code_preview_opens_immediately_with_focused_line_range() {
        clear_test_state();
        let root = TestRoot::new();
        let review = ReviewState::new();
        let source = (1..=20)
            .map(|n| format!("pub fn f_{n}() -> usize {{ {n} }}"))
            .collect::<Vec<_>>()
            .join("\n");
        let loaded = crate::backend::build_loaded_file(
            "src/mem_table.rs".into(),
            source,
            String::new(),
            None,
            false,
            review.scope.get_untracked(),
            String::new(),
        );
        review.files.update(|files| {
            files.insert("src/mem_table.rs".into(), Arc::new(loaded));
        });
        let target = Target::Local {
            tip: "src/mem_table.rs:10-12".into(),
            open: Rc::new(|| {}),
            link: None,
            preview: Some(Preview::File {
                state: Rc::new(review),
                path: "src/mem_table.rs".into(),
                outside: None,
                line: Some(10),
                end_line: Some(12),
                base: false,
            }),
        };
        let trigger = with_link_preview(
            Empty::new()
                .debug_name("file-link")
                .style(|s| s.size(60.0, 16.0)),
            target,
        );
        let page =
            Container::new(trigger).style(|s| s.size_full().padding_left(40.0).padding_top(30.0));
        let mut harness = HeadlessHarness::new_with_size(root, page, 800.0, 500.0);
        settle(&mut harness);

        harness.pointer_move(50.0, 38.0);
        drain_waits(&mut harness);
        assert_eq!(
            WANTED_CODE.with(|w| std::mem::take(&mut *w.borrow_mut())),
            Vec::<String>::new(),
            "already loaded in ReviewState.files so engine is not asked"
        );
        assert!(named(harness.root_id(), "link-preview-code").is_some());
        assert!(named(harness.root_id(), "link-preview-code-line-focused").is_some());
        close_active();
    }

    #[test]
    fn failed_github_preview_falls_back_and_retries_on_next_hover() {
        clear_test_state();
        let root = TestRoot::new();
        let target = Target::Url("https://github.com/slatedb/slatedb/issues/999".into());
        let trigger = with_link_preview(
            Empty::new()
                .debug_name("gh-fail")
                .style(|s| s.size(60.0, 16.0)),
            target,
        );
        let page =
            Container::new(trigger).style(|s| s.size_full().padding_left(40.0).padding_top(30.0));
        let mut harness = HeadlessHarness::new_with_size(root, page, 800.0, 500.0);
        settle(&mut harness);

        harness.pointer_move(50.0, 38.0);
        drain_waits(&mut harness);
        assert_eq!(
            WANTED_GITHUB.with(|w| std::mem::take(&mut *w.borrow_mut())),
            vec!["subject:github.com/slatedb/slatedb#999".to_string()]
        );

        github_arrived(
            "subject:github.com/slatedb/slatedb#999".into(),
            LinkPreviewAnswer::Failed,
        );
        settle(&mut harness);
        assert!(named(harness.root_id(), "link-preview-fallback").is_some());

        // Leave, close, hover again: asked a second time because Failed is retryable.
        harness.pointer_move(700.0, 450.0);
        drain_waits(&mut harness);
        harness.pointer_move(50.0, 38.0);
        drain_waits(&mut harness);
        assert_eq!(
            WANTED_GITHUB.with(|w| std::mem::take(&mut *w.borrow_mut())),
            vec!["subject:github.com/slatedb/slatedb#999".to_string()]
        );
        close_active();
    }

    #[test]
    fn local_commit_preview_opens_without_hitting_github() {
        clear_test_state();
        let root = TestRoot::new();
        let review = ReviewState::new();
        review.commits.set(Arc::new(vec![perch_git::Commit {
            sha: "abcdef1234567890".into(),
            subject: "Expose next_sync on MemTable".into(),
            body: "Makes next_sync visible to external callers.".into(),
            author: "Chris".into(),
            authored_at: jiff::Timestamp::now(),
        }]));
        let target = Target::Local {
            tip: "Expose next_sync on MemTable".into(),
            open: Rc::new(|| {}),
            link: Some("https://github.com/slatedb/slatedb/commit/abcdef1".into()),
            preview: Some(Preview::Commit {
                state: Rc::new(review),
                repo: "slatedb/slatedb".parse().unwrap(),
                sha: "abcdef1".into(),
                url: Some("https://github.com/slatedb/slatedb/commit/abcdef1".into()),
            }),
        };
        let trigger = with_link_preview(
            Empty::new()
                .debug_name("commit-link")
                .style(|s| s.size(60.0, 16.0)),
            target,
        );
        let page =
            Container::new(trigger).style(|s| s.size_full().padding_left(40.0).padding_top(30.0));
        let mut harness = HeadlessHarness::new_with_size(root, page, 800.0, 500.0);
        settle(&mut harness);

        harness.pointer_move(50.0, 38.0);
        drain_waits(&mut harness);
        assert_eq!(
            WANTED_GITHUB.with(|w| std::mem::take(&mut *w.borrow_mut())),
            Vec::<String>::new(),
            "known locally so GitHub is not asked"
        );
        assert!(named(harness.root_id(), "link-preview-commit").is_some());
        close_active();
    }

    #[test]
    fn long_url_hover_tip_and_fallback_card_wrap_within_bounds() {
        use floem::style::LineHeight;
        use floem::text::{TextLayout, TextWrapMode};

        fn find_label(id: ViewId, needle: &str) -> Option<ViewId> {
            if id.debug_name().contains(needle) {
                return Some(id);
            }
            id.children()
                .into_iter()
                .find_map(|child| find_label(child, needle))
        }

        let measure = |text: &str, wrap: OverflowWrap, leading: LineHeightValue, width: f64| {
            let mut layout = TextLayout::new();
            layout.set_text_wrap_mode(TextWrapMode::Wrap);
            layout.set_overflow_wrap(wrap);
            layout.set_text(
                text,
                AttrsList::new(
                    Attrs::new()
                        .font_size(theme::TEXT_BADGE)
                        .line_height(leading),
                ),
                None,
            );
            layout.set_size(width as f32, f32::MAX);
            layout.size()
        };

        // 1. Plain URL hover tip (e.g. a Discord message reference row).
        clear_test_state();
        let discord = "https://discord.com/channels/1232385660460204122/1463597603357986837/1463599957406777526";
        let root = TestRoot::new();
        let trigger = with_link_preview(
            Empty::new()
                .debug_name("discord-link")
                .style(|s| s.size(60.0, 16.0)),
            Target::Url(discord.into()),
        );
        let page =
            Container::new(trigger).style(|s| s.size_full().padding_left(40.0).padding_top(30.0));
        let mut harness = HeadlessHarness::new_with_size(root, page, 800.0, 500.0);
        settle(&mut harness);

        harness.pointer_move(50.0, 38.0);
        drain_waits(&mut harness);
        let tip = find_label(harness.root_id(), "1463599957406777526").expect("plain tip opened");
        let tip_outer = tip.get_visual_rect_no_clip();
        let tip_content = harness.get_content_rect(tip);
        let tip_leading = harness.get_computed_style(tip).get(LineHeight);
        assert!(tip_outer.width() <= 320.5, "tip outer={tip_outer:?}");
        let normal = measure(
            discord,
            OverflowWrap::Normal,
            tip_leading,
            tip_content.width(),
        );
        let wrapped = measure(
            discord,
            OverflowWrap::Anywhere,
            tip_leading,
            tip_content.width(),
        );
        assert!(normal.width > tip_content.width() + 1.0);
        assert!(
            (tip_content.height() - wrapped.height).abs() < 0.5,
            "plain URL tip wraps to {}px, not {}px",
            wrapped.height,
            tip_content.height()
        );

        // 2. Fallback link-preview card for a long unresolvable forge URL.
        clear_test_state();
        let long_gh = "https://github.com/slatedb/slatedb/blob/1234567890abcdef1234567890abcdef12345678/channels/1232385660460204122/1463597603357986837/1463599957406777526/9876543210987654321";
        let root = TestRoot::new();
        let trigger = with_link_preview(
            Empty::new()
                .debug_name("gh-long-fail")
                .style(|s| s.size(60.0, 16.0)),
            Target::Url(long_gh.into()),
        );
        let page =
            Container::new(trigger).style(|s| s.size_full().padding_left(40.0).padding_top(30.0));
        let mut harness = HeadlessHarness::new_with_size(root, page, 800.0, 500.0);
        settle(&mut harness);

        harness.pointer_move(50.0, 38.0);
        drain_waits(&mut harness);
        let asked = WANTED_GITHUB.with(|w| std::mem::take(&mut *w.borrow_mut()));
        assert_eq!(asked.len(), 1);
        github_arrived(asked[0].clone(), LinkPreviewAnswer::Failed);
        settle(&mut harness);

        let card = named(harness.root_id(), "link-preview-card").expect("fallback card opened");
        let card_outer = card.get_visual_rect_no_clip();
        assert!(
            card_outer.width() <= CODE_CARD_MAX_WIDTH + 0.5,
            "fallback card stays within max width: {card_outer:?}"
        );
        let label = find_label(card, "9876543210987654321").expect("fallback URL label");
        let label_content = harness.get_content_rect(label);
        let label_leading = harness.get_computed_style(label).get(LineHeight);
        let normal = measure(
            long_gh,
            OverflowWrap::Normal,
            label_leading,
            label_content.width(),
        );
        let wrapped = measure(
            long_gh,
            OverflowWrap::Anywhere,
            label_leading,
            label_content.width(),
        );
        assert!(
            normal.width > label_content.width() + 1.0,
            "precondition: normal wrap would overflow ({normal:?} vs {label_content:?})"
        );
        assert!(
            (label_content.height() - wrapped.height).abs() < 0.5,
            "fallback URL wraps to {}px, not {}px (label_content={label_content:?}, card={card_outer:?})",
            wrapped.height,
            label_content.height()
        );
        close_active();
    }

    #[test]
    fn github_and_code_preview_eviction_preserves_in_flight_requests() {
        clear_test_state();
        let store = cache();
        store
            .github_asked
            .borrow_mut()
            .insert("gh-in-flight".into());
        for i in 0..=GITHUB_PREVIEW_CACHE_LIMIT {
            let key = format!("gh-{i}");
            store.github_asked.borrow_mut().insert(key.clone());
            github_arrived(key, LinkPreviewAnswer::NotFound);
        }
        assert_eq!(store.github.borrow().len(), GITHUB_PREVIEW_CACHE_LIMIT);
        assert!(!store.github.borrow().contains_key("gh-0"));
        assert!(!store.github_asked.borrow().contains("gh-0"));
        assert!(
            store.github_asked.borrow().contains("gh-in-flight"),
            "in-flight GitHub preview must remain in github_asked"
        );
        github_arrived("gh-in-flight".into(), LinkPreviewAnswer::NotFound);
        assert!(store.github.borrow().contains_key("gh-in-flight"));

        store
            .code_asked
            .borrow_mut()
            .insert("code-in-flight".into());
        for i in 0..=CODE_PREVIEW_CACHE_LIMIT {
            let key = format!("code-{i}");
            store.code_asked.borrow_mut().insert(key.clone());
            code_arrived(key, CodePreviewAnswer::Unavailable);
        }
        assert_eq!(store.code.borrow().len(), CODE_PREVIEW_CACHE_LIMIT);
        assert!(!store.code.borrow().contains_key("code-0"));
        assert!(!store.code_asked.borrow().contains("code-0"));
        assert!(
            store.code_asked.borrow().contains("code-in-flight"),
            "in-flight code preview must remain in code_asked"
        );
        clear_test_state();
    }
}
