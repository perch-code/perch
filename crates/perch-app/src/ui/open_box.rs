//! Open…: a one-line box over the window that opens any pull request or
//! issue from its URL, `owner/repo#57`, or `#57`. The File menu puts it
//! up, with `Cmd-O`.

use floem::event::EventPropagation;
use floem::peniko::Brush;
use floem::prelude::*;
use floem::reactive::{Memo, RwSignal, SignalGet, SignalUpdate, SignalWith};
use floem::style::Position;
use floem::views::editor::SelectionColor;
use floem::views::{
    dyn_container, Container, Decorators, Empty, Label, PlaceholderTextClass, Stack, TextInput,
};
use perch_core::{ForgeKind, ItemKind};
use perch_forge::web::{self, CommentTarget};

use crate::backend::Backend;
use crate::reference::{self, Reference};
use crate::review::model::{Phase, Preparing};
use crate::state::{AppState, Tone};
use crate::theme;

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
    /// The part of a reference the engine doesn't need to open the item.
    destination: RwSignal<Option<Destination>>,
    text_box: RwSignal<Option<floem::ViewId>>,
}

#[derive(Clone)]
struct Destination {
    navigation_id: u64,
    /// While a shared issue/PR number is unresolved the old page stays
    /// up. A different navigation from there supersedes this one.
    previous: Option<u64>,
    repo: perch_core::RepoKey,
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

/// If `text` names a comment already loaded on the currently open item,
/// jump straight to it without tearing down or reloading the page.
fn try_jump_current(
    state: AppState,
    repo: &perch_core::RepoKey,
    number: u64,
    kind: Option<ItemKind>,
    text: &str,
) -> bool {
    let Some((forge, target)) = comment_in_text(state, text) else {
        return false;
    };
    let Some(review) = state.review.get_untracked() else {
        return false;
    };
    if !is_open_subject(review, forge, repo, number, kind) {
        return false;
    }
    if !crate::review::notified::jump_to_comment(review, forge, target) {
        return false;
    }
    state.open_box.destination.set(None);
    state.new_work.open.set(false);
    true
}

// Keep the location in the window until the engine resolves the reference.
// Beginning the open resets the previous item's pending scroll requests.
fn remember_destination(
    state: AppState,
    navigation_id: u64,
    repo: perch_core::RepoKey,
    number: u64,
    text: &str,
    fallback: bool,
) {
    let comment = comment_in_text(state, text);
    state.open_box.destination.set(Some(Destination {
        navigation_id,
        previous: state.expected_navigation_id.get_untracked(),
        repo,
        number,
        comment,
        fallback: fallback.then(|| text.to_owned()),
    }));
}

fn take_destination(state: AppState, navigation_id: u64) -> Option<Destination> {
    let destination = state
        .open_box
        .destination
        .try_update(|pending| pending.take_if(|d| d.navigation_id == navigation_id))
        .flatten()?;
    let current = state.expected_navigation_id.get_untracked();
    (current == Some(navigation_id) || current == destination.previous).then_some(destination)
}

/// Put the box up, empty, with the keyboard.
pub fn show(state: AppState, opener: Option<floem::ViewId>) {
    let open_box = state.open_box;
    open_box.opener.set(opener);
    open_box.text.set(String::new());
    open_box.error.set(None);
    open_box.waiting.set(None);
    open_box.open.set(true);
}

/// Put the box away. With `restore_focus`, the keyboard goes back to
/// what had it.
pub fn close(state: AppState, restore_focus: bool) {
    let open_box = state.open_box;
    let opener = open_box.opener.get_untracked();
    let text_box = open_box.text_box.get_untracked();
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

/// Open what `text` names. Returns `Ok(None)` when a comment link jumped
/// straight to a location already loaded on the open item, or
/// `Ok(Some(navigation_id))` while GitHub says what the number is; see
/// `resolved` and `failed`.
pub fn open_text(state: AppState, backend: &Backend, text: &str) -> Result<Option<u64>, String> {
    let (repo, reference) = target(state, text)?;
    if try_jump_current(state, &repo, reference.number, reference.kind, text) {
        return Ok(None);
    }
    let navigation_id = backend.open_reference(&repo, reference.number, reference.kind);
    remember_destination(state, navigation_id, repo, reference.number, text, false);
    Ok(Some(navigation_id))
}

/// The Browse search box's Open row, and Enter in the box: the progress
/// card goes up at once, as it does for a row, and says why if GitHub has
/// no such item. With no repository to ask about, a toast says so.
pub fn open_from_search(state: AppState, backend: &Backend, text: &str) {
    let (repo, reference) = match target(state, text) {
        Ok(target) => target,
        Err(message) => return state.notify(message, Tone::Warning),
    };
    if try_jump_current(state, &repo, reference.number, reference.kind, text) {
        return;
    }
    let navigation_id = backend.open_reference(&repo, reference.number, reference.kind);
    remember_destination(
        state,
        navigation_id,
        repo.clone(),
        reference.number,
        text,
        false,
    );
    let message = match reference.kind {
        Some(kind) => reading(kind, state.forge_kind_for_repo(&repo)).to_string(),
        None => format!("Reading {}#{}", repo.display_name(), reference.number),
    };
    state.begin_open(&message, navigation_id);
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

/// Enter.
fn submit(state: AppState, backend: &Backend) {
    if state.open_box.waiting.get_untracked().is_some() {
        return;
    }
    let text = state.open_box.text.get_untracked();
    match open_text(state, backend, &text) {
        Ok(Some(navigation_id)) => {
            state.open_box.error.set(None);
            state.open_box.waiting.set(Some(navigation_id));
        }
        Ok(None) => close(state, false),
        Err(message) => state.open_box.error.set(Some(message)),
    }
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

/// Follow a link to a pull request or an issue on GitHub by opening it
/// here, as Open… would. Whether `url` is one: anything else is left for
/// the browser.
///
/// A link to `/issues/N` may be a pull request, since GitHub sends one
/// there on to `/pull/N` and a `#N` in text is written as the former, so
/// GitHub is asked which it is.
pub fn open_link(state: AppState, backend: &Backend, url: &str) -> bool {
    let Some((forge, subject)) = item_link(state, url) else {
        return false;
    };
    if try_jump_current(
        state,
        &subject.repo,
        subject.number,
        Some(subject.kind),
        url,
    ) {
        return true;
    }
    let shared_numbers =
        forge.descriptor().shared_issue_pr_numbers && subject.kind == ItemKind::Issue;
    let kind = (!shared_numbers).then_some(subject.kind);
    let navigation_id = backend.open_reference(&subject.repo, subject.number, kind);
    remember_destination(
        state,
        navigation_id,
        subject.repo,
        subject.number,
        url,
        shared_numbers,
    );
    if let Some(kind) = kind {
        state.begin_open(reading(kind, Some(forge)), navigation_id);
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
    if let Some(url) = destination.fallback {
        tracing::info!(url, message, "opening a link in the browser instead");
        crate::ui::widgets::open_in_browser(&url);
        return;
    }
    if waiting {
        state.open_box.waiting.set(None);
        state.open_box.error.set(Some(message));
        return;
    }
    if !state.accepts_navigation(navigation_id) {
        return;
    }
    if let Some(review) = state.review.get_untracked() {
        review.preparing.set(Preparing::Failed { message });
        review.set_phase(Phase::Failed);
    }
}

/// The box's keys, from the window while it is up: Escape and Enter. The
/// rest are the text box's.
pub fn key(state: AppState, backend: &Backend, key: &KeyboardEvent) -> EventPropagation {
    if key.is_composing || !key.modifiers.is_empty() {
        return EventPropagation::Continue;
    }
    match key.code {
        Code::Escape => close(state, true),
        Code::Enter | Code::NumpadEnter => submit(state, backend),
        Code::Tab => {}
        _ => return EventPropagation::Continue,
    }
    EventPropagation::Stop
}

/// The box over the window, while it is up. A press outside it puts it
/// away, as one outside Cmd-P's palette does.
pub fn overlay(state: AppState) -> impl IntoView {
    let shown = Memo::new(move |_| state.open_box.open.get());
    dyn_container(
        move || shown.get(),
        move |open| {
            if !open {
                return Empty::new().into_any();
            }
            Container::new(panel(state))
                .on_event_stop(el::PointerDown, move |_, _| close(state, true))
                .style(|s| s.size_full())
                .into_any()
        },
    )
    .debug_name("open-box")
    .style(move |s| {
        s.position(Position::Absolute)
            .inset(0.0)
            .z_index(100)
            .apply_if(!shown.get(), |s| s.hide())
    })
}

fn panel(state: AppState) -> impl IntoView {
    let line = Label::derived(move || {
        if state.open_box.waiting.get().is_some() {
            return "Opening…".to_string();
        }
        state.open_box.error.get().unwrap_or_default()
    })
    .debug_name("open-box-line")
    .style(move |s| {
        let failed = state.open_box.error.with(Option::is_some)
            && state.open_box.waiting.with(Option::is_none);
        let quiet = state.open_box.error.with(Option::is_none)
            && state.open_box.waiting.with(Option::is_none);
        s.font_size(theme::TEXT_META)
            .color(if failed {
                theme::closed()
            } else {
                theme::fg_muted()
            })
            .padding_horiz(4.0)
            .margin_top(6.0)
            .apply_if(quiet, |s| s.hide())
    });
    Stack::vertical((text_box(state), line))
        .on_event_stop(el::PointerDown, move |_, _| {
            if let Some(id) = state.open_box.text_box.get_untracked() {
                id.request_focus();
            }
        })
        .debug_name("open-box-panel")
        .style(move |s| {
            let (left, width) =
                crate::review::go_to::placement(state.main_pane.get(), state.window_width.get());
            s.position(Position::Absolute)
                .inset_top(theme::GO_TO_TOP)
                .inset_left(left)
                .width(width)
                .flex_col()
                .padding(theme::GO_TO_PADDING)
                .apply(crate::ui::menu::surface(floem::style::Style::new()))
        })
}

fn text_box(state: AppState) -> impl IntoView {
    let input = TextInput::new(state.open_box.text)
        .placeholder("URL, owner/repo#57, or group/project!57")
        .debug_name("open-box-text")
        .style(|s| {
            s.width_full()
                .height(theme::GO_TO_BOX_HEIGHT)
                .font_size(theme::TEXT_BODY)
                .padding_horiz(8.0)
                .background(theme::canvas())
                .hover(|s| s.background(theme::canvas()))
                .border(1.0)
                .border_color(theme::border())
                .border_radius(crate::ui::menu::ROW_RADIUS)
                .focus(|s| s.border_color(theme::accent()))
                .set(SelectionColor, Brush::Solid(theme::selection_bg()))
                .class(PlaceholderTextClass, |s| s.color(theme::fg_subtle()))
        });
    let id = input.view_id();
    state.open_box.text_box.set(Some(id));
    // Typing again after a complaint takes it away.
    let typed = state.open_box.text;
    floem::reactive::Effect::new(move |_| {
        typed.track();
        if state.open_box.error.get_untracked().is_some() {
            state.open_box.error.set(None);
        }
    });
    let taken = RwSignal::new(false);
    input
        .on_event_cont(el::UpdatePhaseLayout, move |_, _| {
            if !taken.get_untracked() {
                taken.set(true);
                id.request_focus();
            }
        })
        .on_cleanup(move || {
            if state.open_box.text_box.get_untracked() == Some(id) {
                state.open_box.text_box.set(None);
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Command;
    use perch_core::{DeclaredRepo, Item};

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

        open_from_search(state, &backend, "#5");
        assert!(commands.try_recv().is_err(), "nothing asked");
        assert_eq!(
            state.notice().as_deref(),
            Some("Which repository? Type owner/repo#57")
        );

        open_from_search(state, &backend, " https://github.com/a/b/pull/7 ");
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

        open_from_search(state, &backend, "a/b#8");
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
        open_from_search(state, &backend, "a/b#9");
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
            open_from_search(state, &backend, url);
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

        open_from_search(state, &backend, url);
        let Ok(Command::OpenReference { navigation_id, .. }) = commands.try_recv() else {
            panic!("no OpenReference");
        };
        assert!(review.notified.get().is_none());
        resolved(state, navigation_id, ItemKind::PullRequest, None);
        assert!(review.notified.get().is_some());

        open_from_search(state, &backend, "a/b#7");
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
}
