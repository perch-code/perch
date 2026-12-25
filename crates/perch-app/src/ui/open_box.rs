//! Open…: a quick-open palette over the window that searches and opens pull
//! requests, issues, and worktrees from text, numbers, `owner/repo#57`,
//! `group/project!57`, or URLs. The File menu puts it up, with `Cmd-O`.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use floem::event::EventPropagation;
use floem::prelude::*;
use floem::reactive::{Effect, RwSignal, SignalGet, SignalUpdate, SignalWith};
use floem::views::{ClipExt, Decorators, Empty, Stack};
use perch_core::{ForgeKind, ItemKind, RepoKey, ScopedReference};
use perch_forge::web::{self, CommentTarget};

use crate::backend::Backend;
use crate::icons::SidebarIcon;
use crate::reference::{self, Reference};
use crate::review::model::{Phase, Preparing};
use crate::state::{AppState, Tone};
use crate::theme;
use crate::ui::palette::{self, highlighted};
use crate::ui::widgets::{sidebar_glyph, state_glyph};
use crate::ui::OpenIn;

mod search;

pub use search::{Pick, Results};

/// How long typing rests on a query before the forge is asked about it.
const SEARCH_DELAY: Duration = Duration::from_millis(180);

/// The box's state, in the app state. Signals, so it is `Copy`.
#[derive(Clone, Copy)]
pub struct OpenBox {
    pub open: RwSignal<bool>,
    pub text: RwSignal<String>,
    /// Why the last Enter didn't open anything.
    pub error: RwSignal<Option<String>>,
    /// The open asked for, while GitHub is asked what the number is.
    pub waiting: RwSignal<Option<u64>>,
    /// Whatever had the keyboard, for Escape to give it back to.
    pub opener: RwSignal<Option<floem::ViewId>>,
    /// The row Enter acts on.
    pub selected: RwSignal<usize>,
    page: RwSignal<palette::Page>,
    /// What the query lists, built while the palette is up.
    pub results: RwSignal<Arc<Results>>,
    /// Monotonic token per remote search request, so superseded searches yield.
    search_token: RwSignal<u64>,
    /// The currently scheduled or in-flight remote search.
    pending_search: RwSignal<Option<(u64, search::RemoteQueryKey)>>,
    /// Remote answers kept for this open session, cleared on close.
    remote_cache: RwSignal<HashMap<search::RemoteQueryKey, Arc<Vec<ScopedReference>>>>,
    /// A reference awaiting the engine's answer in this window.
    destination: RwSignal<Option<Destination>>,
    text_box: RwSignal<Option<floem::ViewId>>,
}

#[derive(Clone)]
struct Destination {
    navigation_id: u64,
    /// While a shared issue/PR number is unresolved the old page stays
    /// up. A different navigation from there supersedes this one.
    previous: Option<u64>,
    link: ItemLink,
}

/// Resolve the repository and comment where the link was clicked. A new
/// window has no current item to give a bare number its repository.
#[derive(Clone)]
pub(crate) struct ItemLink {
    repo: RepoKey,
    kind: Option<ItemKind>,
    forge: Option<ForgeKind>,
    number: u64,
    comment: Option<(ForgeKind, CommentTarget)>,
    /// A clicked /issues/N link GitHub can't place goes to the browser.
    fallback: Option<String>,
}

impl Default for OpenBox {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenBox {
    pub fn new() -> Self {
        Self {
            open: RwSignal::new(false),
            text: RwSignal::new(String::new()),
            error: RwSignal::new(None),
            waiting: RwSignal::new(None),
            opener: RwSignal::new(None),
            selected: RwSignal::new(0),
            page: RwSignal::new(palette::Page::default()),
            results: RwSignal::new(Arc::new(Results::default())),
            search_token: RwSignal::new(0),
            pending_search: RwSignal::new(None),
            remote_cache: RwSignal::new(HashMap::new()),
            destination: RwSignal::new(None),
            text_box: RwSignal::new(None),
        }
    }
}

fn comment_in_text(state: AppState, text: &str) -> Option<(ForgeKind, CommentTarget)> {
    let url = web::browser_url(text)?;
    let (forge, _) = state.configured_forge_hosts().endpoint(&url)?;
    Some((forge, web::dialect(forge).comment_target(&url)?))
}

fn is_open_subject(
    review: crate::review::model::ReviewState,
    forge: ForgeKind,
    repo: &perch_core::RepoKey,
    number: u64,
    kind: Option<ItemKind>,
) -> bool {
    if !review.ready.get_untracked()
        || !matches!(review.phase.get_untracked(), Phase::Ready | Phase::Issue)
        || review.historical_review.with_untracked(Option::is_some)
    {
        return false;
    }
    review.item.with_untracked(|item| {
        let Some(subject) = item.as_ref().and_then(|item| item.subject.as_ref()) else {
            return false;
        };
        let kind_matches = match kind {
            Some(kind) => {
                subject.kind() == kind
                    || (forge.descriptor().shared_issue_pr_numbers && kind == ItemKind::Issue)
            }
            None => true,
        };
        subject.repo() == repo && subject.number() == number && kind_matches
    })
}

impl ItemLink {
    fn from_text(state: AppState, text: &str) -> Result<Self, String> {
        let (repo, reference) = target(state, text)?;
        Ok(Self {
            forge: state.forge_kind_for_repo(&repo),
            repo,
            number: reference.number,
            kind: reference.kind,
            comment: comment_in_text(state, text),
            fallback: None,
        })
    }

    pub(crate) fn from_url(state: AppState, url: &str) -> Option<Self> {
        let (forge, subject) = item_link(state, url)?;
        // A #N in text may be a pull request on a forge with shared
        // numbers. Let the engine find out which kind it is.
        let shared = forge.descriptor().shared_issue_pr_numbers && subject.kind == ItemKind::Issue;
        Some(Self {
            repo: subject.repo,
            number: subject.number,
            kind: (!shared).then_some(subject.kind),
            forge: Some(forge),
            comment: comment_in_text(state, url),
            fallback: shared.then(|| url.to_owned()),
        })
    }

    fn try_jump_current(&self, state: AppState) -> bool {
        let Some((forge, target)) = self.comment else {
            return false;
        };
        let Some(review) = state.review.get_untracked() else {
            return false;
        };
        if !is_open_subject(review, forge, &self.repo, self.number, self.kind)
            || !crate::review::notified::jump_to_comment(review, forge, target)
        {
            return false;
        }
        state.open_box.destination.set(None);
        state.new_work.open.set(false);
        true
    }

    /// A comment on this item may already be loaded. Otherwise keep its
    /// location until the engine resolves the reference in this window.
    fn begin(self, state: AppState, backend: &Backend) -> Option<u64> {
        if self.try_jump_current(state) {
            return None;
        }
        let navigation_id = backend.open_reference(&self.repo, self.number, self.kind);
        state.open_box.destination.set(Some(Destination {
            navigation_id,
            previous: state.expected_navigation_id.get_untracked(),
            link: self,
        }));
        Some(navigation_id)
    }

    /// Show progress right away in a new window or when opening from Browse.
    pub(crate) fn open(self, state: AppState, backend: &Backend) {
        let message = match self.kind {
            Some(kind) => reading(kind, self.forge).to_owned(),
            None => format!("Reading {}#{}", self.repo.display_name(), self.number),
        };
        if let Some(navigation_id) = self.begin(state, backend) {
            state.begin_open(&message, navigation_id);
        }
    }
}

fn take_destination(state: AppState, navigation_id: u64) -> Option<ItemLink> {
    let destination = state
        .open_box
        .destination
        .try_update(|pending| pending.take_if(|d| d.navigation_id == navigation_id))
        .flatten()?;
    let current = state.expected_navigation_id.get_untracked();
    (current == Some(navigation_id) || current == destination.previous).then_some(destination.link)
}

fn is_open_subject_exact(
    review: crate::review::model::ReviewState,
    repo: &perch_core::RepoKey,
    kind: ItemKind,
    number: u64,
) -> bool {
    if !review.ready.get_untracked()
        || !matches!(review.phase.get_untracked(), Phase::Ready | Phase::Issue)
        || review.historical_review.with_untracked(Option::is_some)
    {
        return false;
    }
    review.item.with_untracked(|item| {
        item.as_ref()
            .and_then(|item| item.subject.as_ref())
            .is_some_and(|subject| {
                subject.repo() == repo && subject.kind() == kind && subject.number() == number
            })
    })
}

fn is_open_item_ready(review: crate::review::model::ReviewState, item_id: &str) -> bool {
    if !review.ready.get_untracked()
        || !matches!(review.phase.get_untracked(), Phase::Ready | Phase::Issue)
        || review.historical_review.with_untracked(Option::is_some)
    {
        return false;
    }
    review.item.with_untracked(|item| {
        item.as_ref()
            .is_some_and(|i| i.id == item_id && !i.is_archived())
    })
}

fn cancel_remote(state: AppState) {
    let open_box = state.open_box;
    if open_box.pending_search.with_untracked(Option::is_some) {
        open_box.pending_search.set(None);
    }
    let next = open_box.search_token.get_untracked().wrapping_add(1);
    open_box.search_token.set(next);
}

/// Drop an in-flight remote search when the engine connection goes down so
/// "Searching…" does not stay stuck.
pub fn connection_lost(state: AppState) {
    let had_pending = state
        .open_box
        .pending_search
        .with_untracked(Option::is_some);
    cancel_remote(state);
    if had_pending && state.open_box.open.get_untracked() {
        let text = state.open_box.text.get_untracked();
        let results = compute_results(state, &text, false);
        state.open_box.results.set(Arc::new(results));
    }
}

/// Receive a remote reference search reply from the engine.
pub fn finish_search(state: AppState, token: u64, references: Vec<ScopedReference>) {
    let open_box = state.open_box;
    if open_box.open.try_get_untracked() != Some(true)
        || open_box.search_token.get_untracked() != token
    {
        return;
    }
    let pending_key = open_box
        .pending_search
        .try_update(|pending| pending.take_if(|(t, _)| *t == token).map(|(_, key)| key))
        .flatten();
    if let Some(key) = pending_key {
        open_box
            .remote_cache
            .update(|cache| drop(cache.insert(key, Arc::new(references))));
    }
    let text = open_box.text.get_untracked();
    let results = compute_results(state, &text, false);
    clamp_selected(state, results.picks.len());
    open_box.results.set(Arc::new(results));
}

fn clamp_selected(state: AppState, len: usize) {
    let selected = state.open_box.selected.get_untracked();
    if len == 0 {
        if selected != 0 {
            state.open_box.selected.set(0);
        }
    } else if selected >= len {
        state.open_box.selected.set(len - 1);
    }
}

/// Put the box up, empty, with the keyboard.
pub fn show(state: AppState, opener: Option<floem::ViewId>) {
    let open_box = state.open_box;
    cancel_remote(state);
    open_box.remote_cache.set(HashMap::new());
    open_box.opener.set(opener);
    open_box.text.set(String::new());
    open_box.error.set(None);
    open_box.waiting.set(None);
    open_box.selected.set(0);
    open_box.results.set(Arc::new(Results::default()));
    open_box.open.set(true);
}

/// Put the box away. With `restore_focus`, the keyboard goes back to
/// what had it.
pub fn close(state: AppState, restore_focus: bool) {
    let open_box = state.open_box;
    let opener = open_box.opener.get_untracked();
    let text_box = open_box.text_box.get_untracked();
    cancel_remote(state);
    open_box.remote_cache.set(HashMap::new());
    open_box.opener.set(None);
    open_box.waiting.set(None);
    open_box.open.set(false);
    match opener.filter(|_| restore_focus) {
        Some(opener) => opener.request_focus(),
        None => {
            if let Some(id) = text_box {
                id.clear_focus();
            }
        }
    }
}

/// The repository a bare `#57` is in: the open item's, else the one
/// Browse is narrowed to, else the only GitHub repository
/// configured.
pub fn default_repo(state: AppState) -> Option<perch_core::RepoKey> {
    let open = state.review.get_untracked().and_then(|review| {
        review
            .item
            .with_untracked(|item| item.as_ref().map(|item| item.subject_repo().clone()))
    });
    if let Some(repo) = open.filter(|repo| !repo.is_local()) {
        return Some(repo);
    }
    if let Some(repo) = state
        .item_filters
        .with_untracked(|f| f.browse_repository().cloned())
    {
        return Some(repo);
    }
    let github: Vec<perch_core::RepoKey> = state.repos.with_untracked(|repos| {
        repos
            .iter()
            .map(|repo| repo.identity.clone())
            .filter(|repo| !repo.is_local())
            .collect()
    });
    match github.as_slice() {
        [only] => Some(only.clone()),
        _ => None,
    }
}

/// What the text names, with its repository filled in, or why not.
pub fn target(state: AppState, text: &str) -> Result<(perch_core::RepoKey, Reference), String> {
    let hosts = state.configured_forge_hosts();
    let Some(reference) = reference::parse(text, &hosts) else {
        return Err("Paste a pull/merge request or issue URL, or type owner/repo#57".into());
    };
    let repo = match reference.repo.clone() {
        Some(repo) => repo,
        None => {
            default_repo(state).ok_or_else(|| "Which repository? Type owner/repo#57".to_string())?
        }
    };
    Ok((repo, reference))
}

/// The Browse search box's Open row, and Enter in the box. With no
/// repository to ask about, a toast says so in the originating window.
pub fn open_from_search(state: AppState, backend: &Backend, text: &str, open_in: OpenIn) {
    let link = match ItemLink::from_text(state, text) {
        Ok(link) => link,
        Err(message) => return state.notify(message, Tone::Warning),
    };
    match open_in {
        OpenIn::Here => link.open(state, backend),
        OpenIn::NewWindow => crate::windows::open_reference(state, link),
    }
}

/// What the progress card says while an item of `kind` is read.
pub(crate) fn reading(kind: ItemKind, forge: Option<perch_core::ForgeKind>) -> &'static str {
    match kind {
        ItemKind::PullRequest => forge
            .map(perch_core::ForgeKind::reading_change_label)
            .unwrap_or("Reading the pull request"),
        ItemKind::Issue => "Reading the issue",
    }
}

/// Open a direct URL or reference string, keeping the box up while the
/// engine checks whether the number exists.
fn open_direct(state: AppState, backend: &Backend, text: &str, open_in: OpenIn) {
    let link = match ItemLink::from_text(state, text) {
        Ok(link) => link,
        Err(message) => return state.open_box.error.set(Some(message)),
    };
    if open_in == OpenIn::NewWindow {
        close(state, true);
        crate::windows::open_reference(state, link);
    } else if let Some(navigation_id) = link.begin(state, backend) {
        state.open_box.error.set(None);
        state.open_box.waiting.set(Some(navigation_id));
    } else {
        close(state, false);
    }
}

/// Accept row `index` (from Enter or a click).
fn accept(state: AppState, backend: &Backend, index: usize, open_in: OpenIn) {
    if state.open_box.waiting.get_untracked().is_some() {
        return;
    }
    let text = state.open_box.text.get_untracked();
    let results = if state.open_box.results.with_untracked(|r| r.text == text) {
        state.open_box.results.get_untracked()
    } else {
        Arc::new(compute_results(state, &text, false))
    };
    let Some(pick) = results.picks.get(index).cloned() else {
        if !text.trim().is_empty() {
            open_direct(state, backend, &text, open_in);
        }
        return;
    };
    match pick {
        Pick::Direct { text, .. } => open_direct(state, backend, &text, open_in),
        Pick::Subject {
            item_id,
            repo,
            kind,
            number,
            comment_url,
            ..
        } => {
            if let Some(url) = comment_url {
                open_direct(state, backend, &url, open_in);
                return;
            }
            if let Some(review) = state.review.get_untracked() {
                if open_in == OpenIn::Here
                    && !state.new_work.open.get_untracked()
                    && is_open_subject_exact(review, &repo, kind, number)
                {
                    close(state, true);
                    return;
                }
                if let Some(item) = item_id.as_deref().and_then(|id| state.item(id)) {
                    close(state, open_in == OpenIn::NewWindow);
                    open_in.item(state, &item, |item| {
                        crate::ui::open_item(state, review, backend, item, crate::ui::ItemOpen::Row)
                    });
                    return;
                }
            }
            close(state, open_in == OpenIn::NewWindow);
            crate::ui::browse::open_hit(state, backend, &repo, kind, number, open_in);
        }
        Pick::Worktree { item_id, .. } => {
            let Some(review) = state.review.get_untracked() else {
                close(state, false);
                return;
            };
            if open_in == OpenIn::Here
                && !state.new_work.open.get_untracked()
                && is_open_item_ready(review, &item_id)
            {
                close(state, true);
                return;
            }
            if let Some(item) = state.item(&item_id) {
                close(state, open_in == OpenIn::NewWindow);
                open_in.item(state, &item, |item| {
                    crate::ui::open_item(state, review, backend, item, crate::ui::ItemOpen::Row)
                });
            }
        }
    }
}

/// Enter.
fn submit(state: AppState, backend: &Backend) {
    accept(
        state,
        backend,
        state.open_box.selected.get_untracked(),
        OpenIn::Here,
    );
}

/// Whether `url` is a link to a pull request or an issue that
/// [`open_link`] opens here.
pub fn opens_here(state: AppState, url: &str) -> bool {
    item_link(state, url).is_some()
}

/// The repository, number and kind of a pull request's or an issue's
/// link the routed provider can open in Perch.
fn item_link(
    state: AppState,
    url: &str,
) -> Option<(perch_core::ForgeKind, perch_core::SubjectKey)> {
    let (kind, subject) = state.configured_forge_hosts().subject(url)?;
    if state
        .forge_kind_for_repo(&subject.repo)
        .is_some_and(|routed| routed != kind)
    {
        return None;
    }
    if subject.kind == ItemKind::Issue
        && !state.repo_supports(&subject.repo, perch_forge::ForgeCapabilities::ISSUES)
    {
        return None;
    }
    Some((kind, subject))
}

/// Follow a PR or issue link here. Other URLs belong to the browser.
pub fn open_link(state: AppState, backend: &Backend, url: &str) -> bool {
    let Some(link) = ItemLink::from_url(state, url) else {
        return false;
    };
    // Keep the current page until the engine can place a shared number.
    if link.fallback.is_some() {
        link.begin(state, backend);
    } else {
        link.open(state, backend);
    }
    true
}

/// GitHub has it: the box goes, and the open it asked for goes ahead
/// under the progress card. The search's card is up already, and now
/// says which kind of item it is reading.
pub fn resolved(
    state: AppState,
    navigation_id: u64,
    kind: ItemKind,
    forge: Option<perch_core::ForgeKind>,
) {
    let waiting = state.open_box.waiting.get_untracked() == Some(navigation_id);
    let Some(destination) = take_destination(state, navigation_id) else {
        if waiting {
            state.open_box.waiting.set(None);
        }
        return;
    };
    if waiting {
        close(state, false);
    } else if !state.accepts_navigation(navigation_id) && destination.fallback.is_none() {
        // The reader dismissed the box before the answer came.
        return;
    }
    state.begin_open(reading(kind, forge), navigation_id);
    if let (Some(review), Some((forge, target))) =
        (state.review.get_untracked(), destination.comment)
    {
        let subject = perch_core::SubjectKey::new(destination.repo, kind, destination.number);
        crate::review::notified::follow_comment(review, forge, subject, target);
    }
}

/// It can't be opened: the box says why and keeps what was typed, and
/// the search's progress card says why as a failed open does. A link
/// goes to the browser instead.
pub fn failed(state: AppState, navigation_id: u64, message: String) {
    let waiting = state.open_box.waiting.get_untracked() == Some(navigation_id);
    let Some(destination) = take_destination(state, navigation_id) else {
        if waiting {
            state.open_box.waiting.set(None);
        }
        return;
    };
    let fell_back = if let Some(url) = destination.fallback {
        tracing::info!(url, message, "opening a link in the browser instead");
        crate::ui::widgets::open_in_browser(&url);
        true
    } else {
        false
    };
    if waiting {
        state.open_box.waiting.set(None);
        state.open_box.error.set(Some(message));
        return;
    }
    if !state.accepts_navigation(navigation_id) {
        return;
    }
    if fell_back {
        if let Some(review) = state.review.get_untracked() {
            if review.item.with_untracked(Option::is_none) {
                if !crate::windows::close_if_not_last(state) {
                    state.leave_review(review);
                }
                return;
            }
        }
    }
    if let Some(review) = state.review.get_untracked() {
        review.preparing.set(Preparing::Failed { message });
        review.set_phase(Phase::Failed);
    }
}

/// Up and down the list, wrapping at the ends, as Cmd-P does.
fn step(state: AppState, by: isize) {
    let n = state.open_box.results.with_untracked(|r| r.picks.len());
    if n == 0 {
        return;
    }
    let at = state.open_box.selected.get_untracked() as isize;
    state
        .open_box
        .selected
        .set((at + by).rem_euclid(n as isize) as usize);
}

fn page(state: AppState, down: bool) {
    let picker = state.open_box;
    picker
        .page
        .with_untracked(|page| page.step(picker.selected, down));
}

/// The box's keys, from the window while it is up: Escape, Enter, the
/// arrows, Ctrl-N and Ctrl-P, and the page keys. The rest are the box's.
pub fn key(state: AppState, backend: &Backend, key: &KeyboardEvent) -> EventPropagation {
    if key.is_composing {
        return EventPropagation::Continue;
    }
    let plain = key.modifiers.is_empty();
    let ctrl = key.modifiers == Modifiers::CONTROL;
    match key.code {
        Code::Escape if plain => close(state, true),
        Code::Enter | Code::NumpadEnter if plain => submit(state, backend),
        Code::ArrowDown if plain => step(state, 1),
        Code::ArrowUp if plain => step(state, -1),
        Code::KeyN if ctrl => step(state, 1),
        Code::KeyP if ctrl => step(state, -1),
        Code::PageDown if plain => page(state, true),
        Code::PageUp if plain => page(state, false),
        Code::Tab => {}
        _ => return EventPropagation::Continue,
    }
    EventPropagation::Stop
}

fn filter_searchable_remote(
    state: AppState,
    mut key: search::RemoteQueryKey,
) -> Option<search::RemoteQueryKey> {
    let numeric = !key.query.is_empty() && key.query.bytes().all(|b| b.is_ascii_digit());
    key.repos.retain(|repo| {
        !repo.is_local()
            && (numeric || state.repo_supports(repo, perch_forge::ForgeCapabilities::BROWSE_TEXT))
    });
    (!key.repos.is_empty()).then_some(key)
}

/// Compute Open… results from the current signals. When `tracked` is true,
/// reads local data signals reactively; remote pending state is always read
/// untracked to keep scheduling idempotent.
fn compute_results(state: AppState, text: &str, tracked: bool) -> Results {
    let items = if tracked {
        state.items.get()
    } else {
        state.items.get_untracked()
    };
    let open_item = if tracked {
        state.review.get().and_then(|r| r.item.get())
    } else {
        state
            .review
            .get_untracked()
            .and_then(|r| r.item.get_untracked())
    };
    let notifications = if tracked {
        state.notifications.get()
    } else {
        state.notifications.get_untracked()
    };
    let done = if tracked {
        state.done_notifications.get()
    } else {
        state.done_notifications.get_untracked()
    };
    let snoozed = if tracked {
        state.snoozed_notifications.get()
    } else {
        state.snoozed_notifications.get_untracked()
    };
    let browse_hits = if tracked {
        state.browse.with(search::collect_browse_hits)
    } else {
        state.browse.with_untracked(search::collect_browse_hits)
    };
    let declared = if tracked {
        state.repos.get()
    } else {
        state.repos.get_untracked()
    };
    if tracked {
        state.forges.track();
        state.github_hosts.track();
    }
    let hosts = state.configured_forge_hosts();
    let default = default_repo(state);
    let configured_repos = search::known_repos(&declared, &items, &notifications, default.as_ref());
    let forge_kind = |repo: &RepoKey| state.forge_kind_for_repo(repo);
    let parsed = search::parse_query(
        text,
        &hosts,
        default.as_ref(),
        &configured_repos,
        &forge_kind,
    );
    let remote_key = parsed
        .remote
        .and_then(|key| filter_searchable_remote(state, key));

    let remote_cache = if tracked {
        state.open_box.remote_cache.get()
    } else {
        state.open_box.remote_cache.get_untracked()
    };
    let remote_finished = remote_key
        .as_ref()
        .is_some_and(|key| remote_cache.contains_key(key));
    let remote_searching = remote_key.as_ref().is_some_and(|key| {
        state.open_box.pending_search.with_untracked(|pending| {
            pending
                .as_ref()
                .is_some_and(|(t, k)| *t == state.open_box.search_token.get_untracked() && k == key)
        })
    });

    let archived_slices: [&[perch_core::Thread]; 2] = [&done, &snoozed];
    let sources = search::Sources {
        items: &items,
        open_item: open_item.as_deref(),
        notifications: &notifications,
        archived_notifications: &archived_slices,
        browse_hits: &browse_hits,
        remote_cache: &remote_cache,
        remote_searching,
        remote_finished,
        default_repo: default.as_ref(),
        hosts: &hosts,
        configured_repos: &configured_repos,
        forge_kind_for_repo: &forge_kind,
    };
    search::results(text, &sources)
}

/// Keep Open…'s list updated as the reader types, scheduling a debounced
/// remote forge search whenever the query targets a repository not yet
/// answered in this session.
fn wire(state: AppState, backend: Rc<Backend>) {
    Effect::new(move |last_text: Option<String>| {
        let text = state.open_box.text.get();
        let offline = state
            .link
            .with(|link| matches!(link, Some(crate::backend::EngineLink::Down { .. })));

        // Reconcile remote search scheduling before computing results so
        // `remote_searching` immediately reflects whether a lookup is queued.
        let hosts = state.configured_forge_hosts();
        let default = default_repo(state);
        let configured_repos = state.repos.with_untracked(|declared| {
            state.items.with_untracked(|items| {
                state.notifications.with_untracked(|notifications| {
                    search::known_repos(declared, items, notifications, default.as_ref())
                })
            })
        });
        let forge_kind = |repo: &RepoKey| state.forge_kind_for_repo(repo);
        let parsed = search::parse_query(
            &text,
            &hosts,
            default.as_ref(),
            &configured_repos,
            &forge_kind,
        );
        let desired_remote = (!offline)
            .then_some(parsed.remote)
            .flatten()
            .and_then(|key| filter_searchable_remote(state, key));

        match desired_remote {
            None => cancel_remote(state),
            Some(key) => {
                let cached = state
                    .open_box
                    .remote_cache
                    .with_untracked(|cache| cache.contains_key(&key));
                if cached {
                    cancel_remote(state);
                } else {
                    let already_pending = state.open_box.pending_search.with_untracked(|pending| {
                        pending.as_ref().is_some_and(|(t, k)| {
                            *t == state.open_box.search_token.get_untracked() && k == &key
                        })
                    });
                    if !already_pending {
                        let token = state.open_box.search_token.get_untracked().wrapping_add(1);
                        state.open_box.search_token.set(token);
                        state
                            .open_box
                            .pending_search
                            .set(Some((token, key.clone())));
                        let backend = backend.clone();
                        floem::action::exec_after(SEARCH_DELAY, move |_| {
                            if state.open_box.open.try_get_untracked() == Some(true)
                                && state.open_box.search_token.get_untracked() == token
                            {
                                backend
                                    .search_open_references(token, key.repos, key.kind, key.query);
                            }
                        });
                    }
                }
            }
        }

        let results = compute_results(state, &text, true);
        let count = results.picks.len();
        state.open_box.results.set(Arc::new(results));
        if last_text.as_deref() != Some(text.as_str()) {
            state.open_box.selected.set(0);
        } else {
            clamp_selected(state, count);
        }
        text
    });
}

/// Search the window's recent items, inbox, worktrees and forges.
pub fn overlay(state: AppState, backend: Rc<Backend>) -> impl IntoView {
    let picker = state.open_box;
    palette::overlay(
        state,
        picker.open,
        "open-box-panel",
        move || close(state, true),
        move || {
            wire(state, backend.clone());
            // Typing again clears the previous error.
            Effect::new(move |_| {
                picker.text.track();
                if picker.error.with_untracked(Option::is_some) {
                    picker.error.set(None);
                }
            });
            let input = palette::input(
                picker.text,
                picker.text_box,
                "Search issues, PRs, owner/repo#57 or URLs",
            )
            .debug_name("open-box-text");
            let backend = backend.clone();
            let list = palette::list(
                state,
                picker.selected,
                picker.page,
                move || {
                    picker
                        .results
                        .with(|r| palette::Rows::new(&r.picks, |p| p.section().label()))
                },
                move || {
                    if picker.waiting.with(Option::is_some) {
                        Some(palette::Note::Info("Opening…".into()))
                    } else if let Some(error) = picker.error.get() {
                        Some(palette::Note::Error(error))
                    } else {
                        picker
                            .results
                            .with(|r| r.note.clone().map(palette::Note::Info))
                    }
                },
                move |index, pick| {
                    let (name, content) = row_view(&pick);
                    let backend = backend.clone();
                    palette::row(content, picker.selected, index, move |open_in| {
                        accept(state, &backend, index, open_in)
                    })
                    .debug_name(format!("open-box-row:{name}"))
                    .into_any()
                },
            );
            (input, list)
        },
    )
    .debug_name("open-box")
}

fn row_view(pick: &Pick) -> (&str, floem::AnyView) {
    let (name, icon, title, title_matches, detail) = match pick {
        Pick::Subject {
            state,
            title,
            reference,
            title_matches,
            reference_matches,
            ..
        } => {
            let state = *state;
            let (title, matches, detail) = if title.is_empty() {
                (reference, reference_matches, Empty::new().into_any())
            } else {
                (
                    title,
                    title_matches,
                    subject_reference(reference, reference_matches).into_any(),
                )
            };
            (
                reference.as_str(),
                state_glyph(state, move || crate::icons::state_color(state)).into_any(),
                title.as_str(),
                matches.as_slice(),
                detail,
            )
        }
        Pick::Worktree {
            item_id,
            title,
            detail,
            title_matches,
            detail_matches,
            ..
        } => (
            item_id.as_str(),
            sidebar_glyph(SidebarIcon::Branch, theme::fg_muted).into_any(),
            title.as_str(),
            title_matches.as_slice(),
            highlighted(detail, detail_matches, theme::TEXT_BADGE, theme::fg_muted)
                .clip()
                .into_any(),
        ),
        Pick::Direct { label, .. } => (
            label.as_str(),
            sidebar_glyph(SidebarIcon::ArrowUpRight, theme::fg_muted).into_any(),
            label.as_str(),
            &[][..],
            Empty::new().into_any(),
        ),
    };
    let content = palette::columns(
        icon,
        highlighted(title, title_matches, theme::TEXT_META, theme::fg).clip(),
        detail.style(|s| s.max_width_pct(42.0).flex_shrink(0.0_f32)),
    );
    (name, content.into_any())
}

/// Leave the number visible even when a long repository name is clipped.
/// Match offsets are character indices into the full reference.
fn subject_reference(reference: &str, matches: &[Range<usize>]) -> impl IntoView {
    let (repo, number) = reference.split_at(reference.rfind(['#', '!']).unwrap_or(reference.len()));
    let start = repo.chars().count();
    let number_matches: Vec<_> = matches
        .iter()
        .filter(|m| m.end > start)
        .map(|m| m.start.saturating_sub(start)..m.end - start)
        .collect();
    Stack::horizontal((
        highlighted(repo, matches, theme::TEXT_BADGE, theme::fg_muted)
            .clip()
            .style(|s| s.min_width(0.0).flex_shrink(1.0_f32)),
        highlighted(number, &number_matches, theme::TEXT_BADGE, theme::fg_muted).style(|s| {
            s.flex_shrink(0.0_f32)
                .margin_left(5.0)
                .font_weight(theme::weight_emphasis())
        }),
    ))
    .style(|s| s.items_center().min_width(0.0))
}

#[cfg(test)]
mod tests {
    use super::search::Section;
    use super::*;
    use crate::backend::Command;
    use perch_core::{DeclaredRepo, Item};

    #[test]
    fn a_long_project_name_gives_way_before_the_merge_request_number() {
        use floem::headless::{HeadlessHarness, TestRoot};

        let root = TestRoot::new();
        let project = "organisation/équipe/long-subgroup/project";
        let offset = project.chars().count();
        let reference =
            subject_reference(&format!("{project}!1234"), &[0..3, offset - 1..offset + 5])
                .style(|s| s.width(145.0).height(32.0));
        let id = reference.view_id();
        let mut harness = HeadlessHarness::new(root, floem::views::Container::new(reference));
        harness.rebuild();
        let children = id.children();
        let repo = children[0].get_visual_rect_no_clip();
        let number = children[1].get_visual_rect_no_clip();
        assert!(repo.width() > 0.0 && repo.x1 < number.x0);
        assert!(number.width() > 0.0 && number.x1 <= id.get_visual_rect_no_clip().x1);
    }

    fn declared(identities: &[&str]) -> Vec<DeclaredRepo> {
        identities
            .iter()
            .map(|identity| DeclaredRepo {
                identity: identity.parse().unwrap(),
                name: identity.to_string(),
            })
            .collect()
    }

    #[test]
    fn a_bare_number_takes_the_open_item_then_the_one_repository() {
        let state = AppState::new();
        state
            .repos
            .set(declared(&["a/one", "a/two", "local/notes"]));
        assert_eq!(
            target(state, "#5"),
            Err("Which repository? Type owner/repo#57".to_string())
        );

        state.repos.set(declared(&["a/one", "local/notes"]));
        let (repo, reference) = target(state, "#5").unwrap();
        assert_eq!(
            (repo.display_name(), reference.number),
            ("a/one", 5),
            "the only GitHub repository"
        );

        state.item_filters.update(|f| {
            f.tab = crate::items::SidebarTab::Browse;
            f.repository = Some("c/picked".parse().unwrap());
        });
        assert_eq!(
            target(state, "#5").unwrap().0.display_name(),
            "c/picked",
            "the one Browse is showing"
        );

        let review = crate::review::model::ReviewState::new();
        review.item.set(Some(std::sync::Arc::new(Item::new(
            &"b/open".parse().unwrap(),
            "2026-09-20T12:00:00Z".parse().unwrap(),
        ))));
        state.review.set(Some(review));

        assert_eq!(
            target(state, "57").unwrap().0.display_name(),
            "b/open",
            "the open item's"
        );

        assert_eq!(
            target(state, "x/y#3").unwrap().0.display_name(),
            "x/y",
            "one that names its own"
        );
        assert!(target(state, "fence").is_err());
    }

    #[test]
    fn enter_waits_for_github_then_the_box_goes_or_says_why() {
        let state = AppState::new();
        let review = crate::review::model::ReviewState::new();
        state.review.set(Some(review));
        let (backend, mut commands) = Backend::recording();

        show(state, None);
        state.open_box.text.set("nonsense".into());
        submit(state, &backend);
        assert!(state.open_box.error.get().is_some());
        assert!(commands.try_recv().is_err(), "nothing asked");

        state
            .open_box
            .text
            .set("https://github.com/a/b/pull/7".into());
        submit(state, &backend);
        let Ok(Command::OpenReference {
            repo,
            number,
            kind,
            navigation_id,
        }) = commands.try_recv()
        else {
            panic!("no OpenReference");
        };
        assert_eq!(
            (repo.display_name(), number, kind),
            ("a/b", 7, Some(ItemKind::PullRequest))
        );
        assert_eq!(state.open_box.waiting.get(), Some(navigation_id));
        assert!(state.open_box.error.get().is_none());

        failed(state, navigation_id + 1, "not this one".into());
        assert!(
            state.open_box.error.get().is_none(),
            "another open's failure is not this box's"
        );
        failed(state, navigation_id, "No #7 in a/b".into());
        assert_eq!(state.open_box.error.get().as_deref(), Some("No #7 in a/b"));
        assert!(state.open_box.open.get(), "the box stays up");
        assert_eq!(
            state.open_box.text.get(),
            "https://github.com/a/b/pull/7",
            "with what was typed"
        );

        submit(state, &backend);
        let Ok(Command::OpenReference { navigation_id, .. }) = commands.try_recv() else {
            panic!("no OpenReference");
        };
        resolved(state, navigation_id, ItemKind::PullRequest, None);
        assert!(!state.open_box.open.get(), "the box goes");
        assert!(
            state.accepts_navigation(navigation_id),
            "and the open is the window's"
        );
    }

    #[test]
    fn the_search_puts_the_progress_card_up_and_it_says_why_if_github_cant() {
        // The toast's timer.
        let _root = floem::headless::TestRoot::new();
        let state = AppState::new();
        state.repos.set(declared(&["a/one", "a/two"]));
        let review = crate::review::model::ReviewState::new();
        state.review.set(Some(review));
        let (backend, mut commands) = Backend::recording();

        open_from_search(state, &backend, "#5", OpenIn::Here);
        assert!(commands.try_recv().is_err(), "nothing asked");
        assert_eq!(
            state.notice().as_deref(),
            Some("Which repository? Type owner/repo#57")
        );

        open_from_search(
            state,
            &backend,
            " https://github.com/a/b/pull/7 ",
            OpenIn::Here,
        );
        let Ok(Command::OpenReference { navigation_id, .. }) = commands.try_recv() else {
            panic!("no OpenReference");
        };
        assert!(!state.open_box.open.get(), "no box goes up");
        assert!(state.accepts_navigation(navigation_id));
        assert_eq!(review.phase.get(), Phase::Preparing);
        assert_eq!(
            review.preparing.get(),
            Preparing::Working {
                message: "Reading the pull request".into(),
                percent: None
            }
        );

        failed(state, navigation_id, "No #7 in a/b".into());
        assert_eq!(review.phase.get(), Phase::Failed, "the card says why");
        assert_eq!(
            review.preparing.get(),
            Preparing::Failed {
                message: "No #7 in a/b".into()
            }
        );

        open_from_search(state, &backend, "a/b#8", OpenIn::Here);
        let Ok(Command::OpenReference { navigation_id, .. }) = commands.try_recv() else {
            panic!("no OpenReference");
        };
        assert_eq!(
            review.preparing.get(),
            Preparing::Working {
                message: "Reading a/b#8".into(),
                percent: None
            },
            "before GitHub says which kind it is"
        );
        resolved(state, navigation_id, ItemKind::Issue, None);
        assert_eq!(
            review.preparing.get(),
            Preparing::Working {
                message: "Reading the issue".into(),
                percent: None
            }
        );
        assert!(state.accepts_navigation(navigation_id));

        // The reader went on to another item before GitHub answered.
        open_from_search(state, &backend, "a/b#9", OpenIn::Here);
        let Ok(Command::OpenReference { navigation_id, .. }) = commands.try_recv() else {
            panic!("no OpenReference");
        };
        state.begin_open("Reading the pull request", navigation_id + 1);
        failed(state, navigation_id, "No #9 in a/b".into());
        assert_eq!(
            review.phase.get(),
            Phase::Preparing,
            "the other open's card stays"
        );
    }

    #[test]
    fn gitlab_issue_links_keep_their_kind_in_open_and_browse() {
        let state = AppState::new();
        state
            .review
            .set(Some(crate::review::model::ReviewState::new()));
        state.forges.set(vec![perch_forge::ForgeSummary {
            id: perch_core::ForgeId::new("lab").unwrap(),
            kind: perch_core::ForgeKind::GitLab,
            host: "review.test:8443".into(),
            web_base_path: Some("/forge".into()),
            plain_http: false,
            capabilities: perch_forge::ForgeCapabilities::ISSUES,
            experimental: false,
            auth_status: perch_forge::ForgeAuthStatus::Connected { viewer: None },
            viewer_identity: None,
        }]);
        let key = perch_core::RepoKey::new("review.test:8443", "team/sub/tools").unwrap();
        let (backend, mut commands) = Backend::recording();
        for url in [
            "https://review.test:8443/forge/team/sub/tools/issues/7",
            "https://review.test:8443/forge/team/sub/tools/-/issues/7",
        ] {
            assert!(opens_here(state, url));
            assert!(open_link(state, &backend, url));
            assert!(matches!(
                commands.try_recv(),
                Ok(Command::OpenReference { repo, number: 7, kind: Some(ItemKind::Issue), .. }) if repo == key
            ));
            open_from_search(state, &backend, url, OpenIn::Here);
            assert!(matches!(
                commands.try_recv(),
                Ok(Command::OpenReference { repo, number: 7, kind: Some(ItemKind::Issue), .. }) if repo == key
            ));
        }
    }

    #[test]
    fn markdown_leaves_unsupported_issue_links_to_the_browser() {
        let state = AppState::new();
        let (backend, mut commands) = Backend::recording();
        let lab = perch_forge::ForgeSummary {
            id: perch_core::ForgeId::new("lab").unwrap(),
            kind: perch_core::ForgeKind::GitLab,
            host: "code.example".into(),
            web_base_path: None,
            plain_http: false,
            capabilities: perch_forge::ForgeCapabilities::empty(),
            experimental: false,
            auth_status: perch_forge::ForgeAuthStatus::Unconfigured,
            viewer_identity: None,
        };
        state.forges.set(vec![lab.clone()]);
        let url = "https://code.example/Org/Proj/-/issues/2";
        assert!(!opens_here(state, url));
        assert!(!open_link(state, &backend, url));
        assert!(commands.try_recv().is_err());
        state.forges.set(vec![perch_forge::ForgeSummary {
            capabilities: perch_forge::ForgeCapabilities::ISSUES,
            ..lab
        }]);
        assert!(opens_here(state, url));
        assert!(open_link(state, &backend, url));
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::OpenReference {
                number: 2,
                kind: Some(ItemKind::Issue),
                ..
            })
        ));
    }

    #[test]
    fn a_link_to_an_item_opens_here_and_one_github_cant_place_goes_to_the_browser() {
        let state = AppState::new();
        state
            .review
            .set(Some(crate::review::model::ReviewState::new()));
        state.forges.set(
            ["ghe.example.com", "github.com"]
                .into_iter()
                .enumerate()
                .map(|(index, host)| perch_forge::ForgeSummary {
                    id: perch_core::ForgeId::new(format!("github-{index}")).unwrap(),
                    kind: perch_core::ForgeKind::GitHub,
                    host: host.into(),
                    web_base_path: None,
                    plain_http: false,
                    capabilities: perch_forge::ForgeCapabilities::ISSUES,
                    experimental: false,
                    auth_status: perch_forge::ForgeAuthStatus::Connected { viewer: None },
                    viewer_identity: None,
                })
                .collect(),
        );
        let (backend, mut commands) = Backend::recording();

        for url in [
            "https://github.com/a/b/commit/abc",
            "https://example.com/a/b/pull/7",
            "https://github.com/a/b",
        ] {
            assert!(!open_link(state, &backend, url), "{url} is the browser's");
        }
        assert!(commands.try_recv().is_err(), "nothing asked");

        let mut asked = |url: &str| {
            assert!(open_link(state, &backend, url));
            let Ok(Command::OpenReference {
                repo,
                number,
                kind,
                navigation_id,
            }) = commands.try_recv()
            else {
                panic!("no OpenReference for {url}");
            };
            (repo, number, kind, navigation_id)
        };
        let (repo, number, kind, pull_nav) = asked("https://github.com/a/b/pull/7/files");
        assert_eq!(
            (repo.display_name(), number, kind),
            ("a/b", 7, Some(ItemKind::PullRequest))
        );
        assert!(
            state.accepts_navigation(pull_nav),
            "a pull request link shows progress at once"
        );
        assert_eq!(
            state.review.get().unwrap().preparing.get(),
            Preparing::Working {
                message: "Reading the pull request".into(),
                percent: None
            }
        );
        let (repo, number, kind, pending) =
            asked("https://ghe.example.com/c/d/issues/9#issuecomment-1");
        assert_eq!(
            (repo.display_name(), number, kind),
            ("ghe.example.com/c/d", 9, None),
            "GitHub says which"
        );
        assert!(!state.open_box.open.get(), "no box goes up");
        state.begin_open("Reading another item", pending + 1);
        resolved(state, pending, ItemKind::Issue, None);
        assert!(state.accepts_navigation(pending + 1));
        assert!(state.review.get().unwrap().notified.get().is_none());

        // Following a pull request link while an issue link is still unresolved
        // drops the earlier link so a late failure does not open the browser.
        crate::ui::widgets::opened();
        let (_, _, _, stale_issue) = asked("https://github.com/a/b/issues/2");
        let (_, _, _, _) = asked("https://github.com/a/b/pull/8");
        failed(state, stale_issue, "No #2 in a/b".into());
        assert_eq!(crate::ui::widgets::opened(), Vec::<String>::new());

        let (_, _, _, navigation_id) = asked("https://github.com/a/b/issues/3");
        resolved(state, navigation_id, ItemKind::PullRequest, None);
        assert!(
            state.accepts_navigation(navigation_id),
            "the open is the window's"
        );

        crate::ui::widgets::opened();
        let (_, _, _, navigation_id) = asked("https://github.com/a/b/issues/4");
        failed(state, navigation_id, "No #4 in a/b".into());
        assert_eq!(
            crate::ui::widgets::opened(),
            vec!["https://github.com/a/b/issues/4"]
        );
        assert!(state.open_box.error.get().is_none(), "the box says nothing");
    }

    #[test]
    fn pasted_comment_links_follow_only_the_resolved_request() {
        let state = AppState::new();
        let review = crate::review::model::ReviewState::new();
        state.review.set(Some(review));
        let (backend, mut commands) = Backend::recording();
        let url = "https://github.com/a/b/pull/7#issuecomment-12";
        show(state, None);
        state.open_box.text.set(url.into());
        submit(state, &backend);
        let Ok(Command::OpenReference { navigation_id, .. }) = commands.try_recv() else {
            panic!("no OpenReference");
        };
        resolved(state, navigation_id, ItemKind::PullRequest, None);
        assert!(review.notified.get().is_some());

        open_from_search(state, &backend, url, OpenIn::Here);
        let Ok(Command::OpenReference { navigation_id, .. }) = commands.try_recv() else {
            panic!("no OpenReference");
        };
        assert!(review.notified.get().is_none());
        resolved(state, navigation_id, ItemKind::PullRequest, None);
        assert!(review.notified.get().is_some());

        open_from_search(state, &backend, "a/b#7", OpenIn::Here);
        let Ok(Command::OpenReference { navigation_id, .. }) = commands.try_recv() else {
            panic!("no OpenReference");
        };
        resolved(state, navigation_id, ItemKind::PullRequest, None);
        assert!(review.notified.get().is_none());
    }

    #[test]
    fn superseded_open_box_requests_do_not_leave_waiting_stuck() {
        let state = AppState::new();
        let review = crate::review::model::ReviewState::new();
        state.review.set(Some(review));
        let (backend, mut commands) = Backend::recording();

        show(state, None);
        state
            .open_box
            .text
            .set("https://github.com/a/b/pull/7".into());
        submit(state, &backend);
        let Ok(Command::OpenReference { navigation_id, .. }) = commands.try_recv() else {
            panic!("no OpenReference");
        };
        assert_eq!(state.open_box.waiting.get(), Some(navigation_id));

        state.begin_open("Reading another item", navigation_id + 1);
        failed(state, navigation_id, "No #7 in a/b".into());
        assert_eq!(state.open_box.waiting.get(), None);
        assert!(state.open_box.error.get().is_none());

        submit(state, &backend);
        let Ok(Command::OpenReference { navigation_id, .. }) = commands.try_recv() else {
            panic!("box should accept a new submit after unsticking");
        };
        state.begin_open("Reading another item", navigation_id + 1);
        resolved(state, navigation_id, ItemKind::PullRequest, None);
        assert_eq!(state.open_box.waiting.get(), None);
        assert!(state.accepts_navigation(navigation_id + 1));
    }

    #[test]
    fn same_item_jump_respects_separate_issue_and_mr_numbers_on_gitlab() {
        let state = AppState::new();
        let review = crate::review::model::ReviewState::new();
        state.review.set(Some(review));
        state.forges.set(vec![perch_forge::ForgeSummary {
            id: perch_core::ForgeId::new("lab").unwrap(),
            kind: perch_core::ForgeKind::GitLab,
            host: "gitlab.example".into(),
            web_base_path: None,
            plain_http: false,
            capabilities: perch_forge::ForgeCapabilities::ISSUES,
            experimental: false,
            auth_status: perch_forge::ForgeAuthStatus::Connected { viewer: None },
            viewer_identity: None,
        }]);
        let repo = perch_core::RepoKey::new("gitlab.example", "team/app").unwrap();
        let now: jiff::Timestamp = "2026-09-20T12:00:00Z".parse().unwrap();
        let issue = perch_core::Issue {
            viewer_can_update: false,
            remote_id: None,
            handle: None,
            reactions: Default::default(),
            number: 7,
            title: "Issue 7".into(),
            body: String::new(),
            state: "open".into(),
            state_reason: None,
            author_login: "alice".into(),
            author_avatar_url: String::new(),
            labels: vec![],
            assignees: vec![],
            comments: 1,
            created_at: None,
            updated_at: now,
            repo: repo.clone(),
            html_url: None,
        };
        let mut item = Item::new(&repo, now);
        item.subject = Some(perch_core::ItemSubject::Issue(issue.clone()));
        review.item.set(Some(std::sync::Arc::new(item)));
        review.issue.set(Some(std::sync::Arc::new(issue)));
        review
            .issue_comments
            .set(std::sync::Arc::new(vec![perch_core::IssueComment {
                id: 42,
                remote_id: None,
                handle: None,
                user: "alice".into(),
                user_avatar_url: String::new(),
                body: "Note on issue 7".into(),
                created_at: now,
                updated_at: None,
                html_url: "https://gitlab.example/team/app/-/issues/7#note_42".into(),
                reactions: Default::default(),
                viewer_can_update: false,
                viewer_can_delete: false,
            }]));
        review.ready.set(true);
        review.set_phase(Phase::Issue);

        let (backend, mut commands) = Backend::recording();
        // Same issue #7 jumps in place via Cmd-O submit and closes the box.
        show(state, None);
        state
            .open_box
            .text
            .set("https://gitlab.example/team/app/-/issues/7#note_42".into());
        submit(state, &backend);
        assert!(!state.open_box.open.get());
        assert!(commands.try_recv().is_err());
        assert_eq!(
            review.pending_focus_card.get(),
            Some(crate::review::doc::CardId::Entry("comment:42".into()))
        );

        // MR !7 on GitLab is a distinct item from Issue #7 and must open remotely.
        assert!(open_link(
            state,
            &backend,
            "https://gitlab.example/team/app/-/merge_requests/7#note_42"
        ));
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::OpenReference {
                number: 7,
                kind: Some(ItemKind::PullRequest),
                ..
            })
        ));
    }

    #[test]
    fn palette_auto_searches_locally_and_remotely_with_keyboard_navigation() {
        use floem::headless::{HeadlessHarness, TestRoot};

        let state = AppState::new();
        let review = crate::review::model::ReviewState::new();
        state.review.set(Some(review));
        state.repos.set(declared(&["slatedb/slatedb"]));
        let repo: RepoKey = "slatedb/slatedb".parse().unwrap();
        let now: jiff::Timestamp = "2026-09-20T12:00:00Z".parse().unwrap();
        let mut recent_item = Item::new(&repo, now);
        recent_item.id = "item-2355".into();
        recent_item.last_opened_at = now;
        recent_item.subject = Some(perch_core::ItemSubject::Issue(perch_core::Issue {
            number: 2355,
            remote_id: None,
            handle: None,
            title: "DbState::try_modify torn state".into(),
            body: String::new(),
            reactions: Default::default(),
            viewer_can_update: false,
            state: "open".into(),
            state_reason: None,
            author_login: "alice".into(),
            author_avatar_url: String::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
            comments: 0,
            created_at: Some(now),
            html_url: None,
            updated_at: now,
            repo: repo.clone(),
        }));
        state.items.set(vec![recent_item]);

        let (backend, mut commands) = Backend::recording();
        let backend = Rc::new(backend);
        let root = TestRoot::new();
        let view = overlay(state, backend.clone()).style(|s| s.size_full());
        let mut harness = HeadlessHarness::new_with_size(root, view, 1000.0, 700.0);
        harness.rebuild();

        // Opening Cmd-O immediately lists recently opened items.
        show(state, None);
        harness.rebuild();
        harness.paint();
        assert_eq!(state.open_box.results.get().picks.len(), 1);
        assert!(matches!(
            &state.open_box.results.get().picks[0],
            Pick::Subject {
                number: 2355,
                section: Section::Recent,
                ..
            }
        ));

        // Typing `slatedb/slatedb#1147` queues a remote search and shows Searching….
        state.open_box.text.set("slatedb/slatedb#1147".into());
        harness.rebuild();
        let token = state.open_box.search_token.get_untracked();
        assert_eq!(
            state.open_box.results.get().note.as_deref(),
            Some("Searching…")
        );
        assert!(matches!(
            &state.open_box.results.get().picks[0],
            Pick::Direct { number: 1147, .. }
        ));

        // Stale tokens are ignored.
        finish_search(
            state,
            token.wrapping_sub(1),
            vec![ScopedReference {
                repo: repo.clone(),
                reference: perch_core::IssueReference {
                    number: 999,
                    title: "Stale".into(),
                    state: perch_core::SubjectState::IssueOpen,
                },
            }],
        );
        assert_eq!(
            state.open_box.results.get().note.as_deref(),
            Some("Searching…")
        );

        // Current token replaces Direct with the resolved issue and clears Searching….
        finish_search(
            state,
            token,
            vec![
                ScopedReference {
                    repo: repo.clone(),
                    reference: perch_core::IssueReference {
                        number: 1147,
                        title: "Support `DurabilityLevel::Remote`".into(),
                        state: perch_core::SubjectState::IssueOpen,
                    },
                },
                ScopedReference {
                    repo: repo.clone(),
                    reference: perch_core::IssueReference {
                        number: 11470,
                        title: "Follow up on 1147".into(),
                        state: perch_core::SubjectState::PrOpen,
                    },
                },
            ],
        );
        harness.rebuild();
        assert_eq!(state.open_box.results.get().note, None);
        assert_eq!(state.open_box.results.get().picks.len(), 2);
        assert!(matches!(
            &state.open_box.results.get().picks[0],
            Pick::Subject {
                number: 1147,
                kind: ItemKind::Issue,
                ..
            }
        ));

        // ArrowDown selects the second match (#11470); Enter opens it via OpenSubject.
        let down = KeyboardEvent {
            state: KeyState::Down,
            key: Key::Named(NamedKey::ArrowDown),
            code: Code::ArrowDown,
            location: Default::default(),
            modifiers: Modifiers::empty(),
            repeat: false,
            is_composing: false,
        };
        assert!(matches!(
            key(state, &backend, &down),
            EventPropagation::Stop
        ));
        assert_eq!(state.open_box.selected.get(), 1);

        let enter = KeyboardEvent {
            state: KeyState::Down,
            key: Key::Named(NamedKey::Enter),
            code: Code::Enter,
            location: Default::default(),
            modifiers: Modifiers::empty(),
            repeat: false,
            is_composing: false,
        };
        assert!(matches!(
            key(state, &backend, &enter),
            EventPropagation::Stop
        ));
        assert!(!state.open_box.open.get());
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::OpenSubject {
                repo: got_repo,
                kind: ItemKind::PullRequest,
                number: 11470,
                ..
            }) if got_repo == repo
        ));

        // Opening Cmd-O again and accepting a local recent item uses OpenItem.
        show(state, None);
        harness.rebuild();
        assert!(matches!(
            key(state, &backend, &enter),
            EventPropagation::Stop
        ));
        assert!(!state.open_box.open.get());
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::OpenItem { id, .. }) if id == "item-2355"
        ));

        // Disconnecting clears Searching… instead of leaving it stuck.
        show(state, None);
        state.open_box.text.set("slatedb/slatedb#durability".into());
        harness.rebuild();
        assert_eq!(
            state.open_box.results.get().note.as_deref(),
            Some("Searching…")
        );
        connection_lost(state);
        assert_ne!(
            state.open_box.results.get().note.as_deref(),
            Some("Searching…")
        );
    }
}
