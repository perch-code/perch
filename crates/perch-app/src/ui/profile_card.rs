//! The card under a login, as GitHub shows one: the face, the name they
//! go by beside the login, where they work and where they are.
//!
//! It opens once the pointer has rested on a login or a face and GitHub
//! has said who it is, so it never opens half filled, and stays while the
//! pointer is over either the login or the card. An app's login has no
//! card: GitHub has no profile for one.
//!
//! Who a login is is asked once and kept for every window. Only one card
//! is open at a time.
//!
//! A card can also hold what Perch knows already, as an agent's does
//! ([`with_card`]): it opens on the same rest, with nothing to wait on.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use floem::action::{add_overlay, remove_overlay};
use floem::prelude::*;
use floem::reactive::Scope;
use floem::views::{Container, Decorators, Empty, Label, Stack};
use floem::{AnyView, ViewId};
use perch_core::Profile;

use crate::backend::ProfileAnswer;
use crate::icons::SidebarIcon;
use crate::review::cards::within_window;
use crate::theme;
use crate::ui::widgets::sidebar_glyph;

/// How long the pointer rests on a login before its card is asked for.
const REST: Duration = Duration::from_millis(400);
/// How long the card stays once the pointer is over neither it nor the
/// login: long enough to cross the gap between them.
const GRACE: Duration = Duration::from_millis(200);
/// The gap between the login and its card.
const GAP: f64 = 4.0;
const FACE: f64 = 40.0;

#[derive(Clone)]
enum Known {
    Found(Rc<Profile>),
    /// GitHub has no account by the name: not asked after again.
    NoAccount,
}

#[derive(Default)]
pub(crate) struct Profiles {
    generation: Cell<u64>,
    profiles: RefCell<HashMap<String, Known>>,
    order: RefCell<VecDeque<String>>,
    asked: RefCell<HashSet<String>>,
}

fn profiles() -> Rc<Profiles> {
    thread_local! { static STANDALONE: Rc<Profiles> = Rc::default(); }
    floem::reactive::Context::get().unwrap_or_else(|| STANDALONE.with(Clone::clone))
}

thread_local! {
    /// The login the pointer rested on last, while its card is open or
    /// waiting on GitHub.
    static RESTED: RefCell<Option<Rc<Hover>>> = const { RefCell::new(None) };
}

/// Retire requests and visible profile content from the prior account set.
pub(crate) fn reset() {
    let cache = profiles();
    cache.generation.set(cache.generation.get().wrapping_add(1));
    cache.asked.borrow_mut().clear();
    cache.profiles.borrow_mut().clear();
    cache.order.borrow_mut().clear();
    let hover = RESTED.with(|rested| rested.borrow().clone());
    if let Some(hover) =
        hover.filter(|h| Rc::ptr_eq(&h.profiles, &cache) && matches!(h.subject, Subject::Login(_)))
    {
        hover.close();
    }
}

/// Close any active profile hover card whose trigger lived in `window`.
pub(crate) fn window_closed(window: floem::window::WindowId) {
    let hover = RESTED
        .try_with(|rested| rested.borrow().clone())
        .ok()
        .flatten();
    if let Some(hover) =
        hover.filter(|h| !h.trigger.is_valid() || h.trigger.window_id() == Some(window))
    {
        hover.close();
    }
}

const PROFILE_CACHE_LIMIT: usize = 512;

/// Whether a login has a profile to show: an app's has none.
fn carded(login: &str) -> bool {
    !login.is_empty() && login != "Copilot" && !login.ends_with("[bot]")
}

/// Ask GitHub who `login` is, unless it has been asked.
fn want(hover: &Hover, login: &str, key: &str) {
    if hover.profiles.asked.borrow_mut().insert(key.to_owned()) {
        #[cfg(test)]
        tests::WANTED.with(|wanted| wanted.borrow_mut().push(login.to_string()));
        crate::windows::want_profile(
            hover.state.as_deref().copied(),
            login,
            hover.repo.clone(),
            key.to_owned(),
        );
    }
}

/// What GitHub said of who `login` is. Each window hears it; the first
/// puts it in place and opens the card that was waiting on it. One that
/// could not be asked is forgotten, to be asked again on the next rest.
pub fn arrived(login: String, answer: ProfileAnswer) {
    let cache = profiles();
    if !cache.asked.borrow().contains(&login) {
        return;
    }
    let known = match answer {
        ProfileAnswer::Found(profile) => Known::Found(Rc::new(profile)),
        ProfileAnswer::NoAccount => Known::NoAccount,
        ProfileAnswer::Failed => {
            cache.asked.borrow_mut().remove(&login);
            return;
        }
    };
    let first = {
        let mut profiles = cache.profiles.borrow_mut();
        let mut order = cache.order.borrow_mut();
        let first = !profiles.contains_key(&login);
        if first {
            while profiles.len() >= PROFILE_CACHE_LIMIT {
                let Some(oldest) = order.pop_front() else {
                    break;
                };
                if profiles.remove(&oldest).is_some() {
                    // Only remove already-resolved evicted keys from `asked` so
                    // other in-flight requests are never dropped on arrival.
                    cache.asked.borrow_mut().remove(&oldest);
                }
            }
            order.push_back(login.clone());
        } else {
            order.retain(|k| k != &login);
            order.push_back(login.clone());
        }
        profiles.insert(login.clone(), known.clone());
        first
    };
    let waiting = RESTED.with(|rested| rested.borrow().clone());
    if let (true, Known::Found(profile), Some(hover)) = (first, known, waiting) {
        if Rc::ptr_eq(&hover.profiles, &cache)
            && hover.rested.borrow().as_deref() == Some(login.as_str())
        {
            hover.show_profile(profile);
        }
    }
}

/// What a card is of.
enum Subject {
    /// A login, whose card waits on GitHub.
    Login(Box<dyn Fn() -> Option<String>>),
    /// Something Perch knows already: what goes in its card.
    Local(Box<dyn Fn() -> AnyView>),
}

/// One login or face, and its card.
struct Hover {
    profiles: Rc<Profiles>,
    repo: Option<perch_core::RepoKey>,
    state: Option<Rc<crate::state::AppState>>,
    /// What the pointer rests on, which the card hangs under.
    trigger: ViewId,
    subject: Subject,
    over_trigger: Cell<bool>,
    over_card: Cell<bool>,
    /// Counts the pointer's comings and goings: a wait started before the
    /// last of them does nothing.
    moves: Cell<u64>,
    /// The login the pointer rested on, until the card closes; empty
    /// for a [`Subject::Local`].
    rested: RefCell<Option<String>>,
    /// The card, and the scope its views were built in.
    open: Cell<Option<(ViewId, Scope)>>,
}

impl Hover {
    /// The pointer came onto or left the login or the card.
    fn moved(self: &Rc<Self>) {
        let moves = self.moves.get() + 1;
        self.moves.set(moves);
        let hover = self.clone();
        let resting = self.rested.borrow().is_some();
        if self.over_trigger.get() && !resting {
            after(REST, move || {
                if hover.moves.get() == moves {
                    hover.rest();
                }
            });
        } else if !self.over_trigger.get() && !self.over_card.get() && resting {
            after(GRACE, move || {
                if hover.moves.get() == moves {
                    hover.close();
                }
            });
        }
    }

    /// The pointer has rested on the login: ask who it is, and show the
    /// card if GitHub has already said.
    fn rest(self: &Rc<Self>) {
        let login = match &self.subject {
            Subject::Login(login) => match login().filter(|login| carded(login)) {
                Some(login) => login,
                None => return,
            },
            Subject::Local(_) => String::new(),
        };
        let last = RESTED.with(|rested| rested.borrow_mut().replace(self.clone()));
        if let Some(last) = last.filter(|last| !Rc::ptr_eq(last, self)) {
            last.close();
        }
        let key = match &self.repo {
            Some(repo) => format!(
                "{}\0{}\0{login}",
                self.profiles.generation.get(),
                repo.canonical()
            ),
            None if self.profiles.generation.get() == 0 => login.clone(),
            None => format!("{}::{login}", self.profiles.generation.get()),
        };
        *self.rested.borrow_mut() = Some(key.clone());
        if let Subject::Local(body) = &self.subject {
            self.show("hover-card", body);
            return;
        }
        let known = self.profiles.profiles.borrow().get(&key).cloned();
        if known.is_some() {
            let mut order = self.profiles.order.borrow_mut();
            order.retain(|k| k != &key);
            order.push_back(key.clone());
        }
        match known {
            Some(Known::Found(profile)) => self.show_profile(profile),
            Some(Known::NoAccount) => {}
            None => want(self, &login, &key),
        }
    }

    fn show_profile(self: &Rc<Self>, profile: Rc<Profile>) {
        let state = self.state.as_deref().copied();
        let repo = self.repo.as_ref().map(|r| r.as_str().to_owned());
        self.show("profile-card", move || profile_body(state, &profile, repo));
    }

    /// Open the card, `name`d for tests, with `body` in it, unless it is
    /// open.
    fn show(self: &Rc<Self>, name: &'static str, body: impl FnOnce() -> AnyView) {
        let open = self.open.take();
        if open.is_some() {
            self.open.set(open);
            return;
        }
        let under = self.trigger.get_visual_rect_no_clip();
        let hover = self.clone();
        let scope = Scope::new();
        let overlay = scope.enter(move || {
            add_overlay(
                within_window(frame(name, body(), hover))
                    .style(move |s| s.inset_left(under.x0).inset_top(under.y1 + GAP)),
            )
        });
        overlay.set_style_parent(self.trigger);
        self.open.set(Some((overlay, scope)));
    }

    fn close(self: &Rc<Self>) {
        self.moves.set(self.moves.get() + 1);
        self.over_card.set(false);
        *self.rested.borrow_mut() = None;
        if let Some((overlay, scope)) = self.open.take() {
            remove_overlay(overlay);
            scope.dispose();
        }
        RESTED.with(|rested| {
            let mut rested = rested.borrow_mut();
            if rested.as_ref().is_some_and(|last| Rc::ptr_eq(last, self)) {
                *rested = None;
            }
        });
    }
}

/// Run `action` after `wait`. A test runs it when it says so, since no
/// timer fires without a window.
fn after(wait: Duration, action: impl FnOnce() + 'static) {
    #[cfg(test)]
    {
        let _ = wait;
        tests::WAITS.with(|waits| waits.borrow_mut().push(Box::new(action)));
    }
    #[cfg(not(test))]
    floem::action::exec_after(wait, move |_| action());
}

/// `view` with the card of the login it stands for: `None` for a name
/// that is not a login.
///
/// Whether the pointer is over the view is read from floem's hover path,
/// as `track_hover` reads it, rather than taken from which event came.
#[cfg(test)]
pub fn with_profile_card<V: IntoView + 'static>(
    view: V,
    login: impl Fn() -> Option<String> + 'static,
) -> impl IntoView {
    let state: Option<crate::state::AppState> = floem::reactive::Context::get();
    with_profile_card_for(view, state.and_then(|s| s.current_repo()), login)
}

pub(crate) fn with_profile_card_for<V: IntoView + 'static>(
    view: V,
    repo: Option<perch_core::RepoKey>,
    login: impl Fn() -> Option<String> + 'static,
) -> impl IntoView {
    hovered(view, Subject::Login(Box::new(login)), repo)
}

/// `view` with a card of what Perch already knows, built by `body` each
/// time it opens. It opens and closes as a login's does.
pub fn with_card<V: IntoView + 'static>(
    view: V,
    body: impl Fn() -> AnyView + 'static,
) -> impl IntoView {
    hovered(view, Subject::Local(Box::new(body)), None)
}

fn hovered<V: IntoView + 'static>(
    view: V,
    subject: Subject,
    repo: Option<perch_core::RepoKey>,
) -> impl IntoView {
    let view = view.into_intermediate();
    let id = view.view_id();
    let state = match &subject {
        Subject::Login(_) => floem::reactive::Context::get::<Rc<crate::state::AppState>>()
            .or_else(|| floem::reactive::Context::get::<crate::state::AppState>().map(Rc::new)),
        Subject::Local(_) => None,
    };
    let hover = Rc::new(Hover {
        profiles: profiles(),
        repo,
        state,
        trigger: id,
        subject,
        over_trigger: Cell::new(false),
        over_card: Cell::new(false),
        moves: Cell::new(0),
        rested: RefCell::new(None),
        open: Cell::new(None),
    });
    let follow = {
        let hover = hover.clone();
        move |cx: &mut floem::event::EventCx| {
            let over = cx.window_state.is_hovered(id);
            if hover.over_trigger.replace(over) != over {
                hover.moved();
            }
        }
    };
    let (enter, leave) = (follow.clone(), follow);
    let (press, wheel, gone) = (hover.clone(), hover.clone(), hover);
    view.on_event_cont(el::PointerEnter, move |cx, _| enter(cx))
        .on_event_cont(el::PointerLeave, move |cx, _| leave(cx))
        // A press opens their page, and a turn of the wheel moves the
        // login out from over its card.
        .on_event_cont(el::PointerDown, move |_, _| press.close())
        .on_event_cont(el::PointerWheel, move |_, _| wheel.close())
        .on_cleanup(move || gone.close())
}

/// A line of a card's text: `strong` for a name, muted otherwise. Read
/// live, so a card can follow what changes while it is open.
pub fn card_text(text: impl Fn() -> String + 'static, strong: bool) -> impl IntoView {
    Label::derived(text).style(move |s| {
        let s = s.font_size(theme::TEXT_META).text_ellipsis().min_width(0.0);
        if strong {
            s.font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .flex_shrink(0.0_f32)
                .max_width_full()
        } else {
            s.color(theme::fg_muted())
        }
    })
}

/// The face's name, then a second, muted name beside it, as a card's
/// first line under the face has them.
pub fn card_names(name: Option<String>, beside: String) -> AnyView {
    let fixed = |text: String| move || text.clone();
    match name {
        Some(name) => Stack::horizontal((
            card_text(fixed(name), true),
            card_text(fixed(beside), false),
        ))
        .into_any(),
        None => card_text(fixed(beside), true).into_any(),
    }
    .style(|s| s.gap(5.0).margin_top(10.0).max_width_full().min_width(0.0))
    .into_any()
}

/// A line of a card under the names: `icon`, then `said`, `name`d for
/// tests.
pub fn card_line(icon: SidebarIcon, said: impl IntoView + 'static, name: &'static str) -> AnyView {
    Stack::horizontal((
        sidebar_glyph(icon, theme::fg_muted).style(|s| s.size(14.0, 14.0).flex_shrink(0.0_f32)),
        said,
    ))
    .debug_name(name)
    .style(|s| s.items_center().gap(6.0).margin_top(6.0).max_width_full())
    .into_any()
}

/// A login's card: the face, the name beside the login, then a line each
/// for where they work and where they are, when they say.
fn profile_body(
    state: Option<crate::state::AppState>,
    profile: &Profile,
    repo: Option<String>,
) -> AnyView {
    let face = {
        let (url, seed) = (profile.avatar_url.clone(), profile.login.clone());
        match state {
            Some(app) => {
                crate::ui::widgets::avatar_for_repo(app, move || url.clone(), FACE, seed, repo)
                    .into_any()
            }
            None => Empty::new().into_any(),
        }
    };
    let line = |icon: SidebarIcon, said: Option<&str>, name: &'static str| match said {
        Some(said) => {
            let said = said.to_string();
            card_line(icon, card_text(move || said.clone(), false), name)
        }
        None => Empty::new().into_any(),
    };
    Stack::vertical((
        face,
        card_names(profile.name().map(str::to_string), profile.login.clone()),
        line(
            SidebarIcon::Organization,
            profile.company(),
            "profile-company",
        ),
        line(
            SidebarIcon::Location,
            profile.location(),
            "profile-location",
        ),
    ))
    .into_any()
}

/// The card around `body`, `name`d for tests, which keeps itself open
/// while the pointer is over it.
fn frame(name: &'static str, body: AnyView, hover: Rc<Hover>) -> impl IntoView {
    let card = Container::new(body)
        .debug_name(name)
        .style(|s| {
            crate::ui::menu::panel_surface(s)
                .padding(14.0)
                .min_width(200.0)
                .max_width(320.0)
                .pointer_events_auto()
        })
        .into_intermediate();
    let id = card.view_id();
    let follow = move |cx: &mut floem::event::EventCx| {
        let over = cx.window_state.is_hovered(id);
        if hover.over_card.replace(over) != over {
            hover.moved();
        }
    };
    let (enter, leave) = (follow.clone(), follow);
    card.on_event_cont(el::PointerEnter, move |cx, _| enter(cx))
        .on_event_cont(el::PointerLeave, move |cx, _| leave(cx))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use floem::headless::{HeadlessHarness, TestRoot};
    use floem::kurbo::Rect;

    thread_local! {
        /// What is waiting to run, in the order it was asked.
        pub(super) static WAITS: RefCell<Vec<Box<dyn FnOnce()>>> = RefCell::default();
        /// The logins GitHub was asked about.
        pub(super) static WANTED: RefCell<Vec<String>> = RefCell::default();
    }

    /// Let every wait run out.
    pub(crate) fn wait(harness: &mut HeadlessHarness) {
        for action in WAITS.with(|waits| std::mem::take(&mut *waits.borrow_mut())) {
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

    fn named(id: ViewId, name: &str) -> Option<ViewId> {
        if id.debug_name().contains(name) {
            return Some(id);
        }
        id.children()
            .into_iter()
            .find_map(|child| named(child, name))
    }

    fn rect(harness: &HeadlessHarness, name: &str) -> Option<Rect> {
        named(harness.root_id(), name).map(|id| id.get_visual_rect_no_clip())
    }

    fn wanted() -> Vec<String> {
        WANTED.with(|wanted| std::mem::take(&mut *wanted.borrow_mut()))
    }

    fn profile(login: &str, rest: &str) -> ProfileAnswer {
        ProfileAnswer::Found(
            serde_json::from_str(&format!(r#"{{"login":"{login}"{rest}}}"#)).unwrap(),
        )
    }

    /// A window with `login`'s name at (40, 30), 60 by 16.
    fn window(login: &'static str) -> HeadlessHarness {
        let root = TestRoot::new();
        let name = with_profile_card(
            Empty::new()
                .debug_name("login")
                .style(|s| s.size(60.0, 16.0)),
            move || Some(login.to_string()),
        );
        let page =
            Container::new(name).style(|s| s.size_full().padding_left(40.0).padding_top(30.0));
        let mut harness = HeadlessHarness::new_with_size(root, page, 600.0, 400.0);
        settle(&mut harness);
        harness
    }

    #[test]
    fn a_card_opens_under_a_login_the_pointer_rests_on_once_github_answers() {
        let mut harness = window("rests");
        harness.pointer_move(50.0, 38.0);
        settle(&mut harness);
        assert_eq!(wanted(), Vec::<String>::new(), "not before it has rested");
        wait(&mut harness);
        assert_eq!(wanted(), vec!["rests"]);
        assert_eq!(rect(&harness, "profile-card"), None, "not half filled");

        arrived(
            "rests".into(),
            profile(
                "rests",
                r#","name":"Rests Here","company":"@slatedb","location":null"#,
            ),
        );
        settle(&mut harness);
        let login = rect(&harness, "login").unwrap();
        let card = rect(&harness, "profile-card").expect("the card is open");
        assert_eq!((card.x0, card.y0), (login.x0, login.y1 + GAP));
        assert!(rect(&harness, "profile-company").is_some());
        assert_eq!(rect(&harness, "profile-location"), None, "nothing to say");
    }

    #[test]
    fn a_reload_discards_stale_profile_replies_and_releases_pending_requests() {
        let cache = profiles();
        let old = String::from("old-account-key");
        let current = String::from("new-account-key");
        cache.asked.borrow_mut().insert(old.clone());
        reset();
        cache.asked.borrow_mut().insert(current.clone());
        arrived(old.clone(), profile("sam", ""));
        assert!(!cache.profiles.borrow().contains_key(&old));
        arrived(current.clone(), ProfileAnswer::Failed);
        assert!(!cache.asked.borrow().contains(&current));
        cache.asked.borrow_mut().insert(current.clone());
        arrived(current.clone(), profile("sam", ""));
        assert!(cache.profiles.borrow().contains_key(&current));
    }

    #[test]
    fn a_pointer_that_only_passes_over_asks_nothing() {
        let mut harness = window("passes");
        harness.pointer_move(50.0, 38.0);
        settle(&mut harness);
        harness.pointer_move(300.0, 300.0);
        wait(&mut harness);
        assert_eq!(wanted(), Vec::<String>::new());
        assert_eq!(rect(&harness, "profile-card"), None);
    }

    #[test]
    fn the_card_stays_under_the_pointer_and_goes_when_it_leaves_both() {
        let mut harness = window("stays");
        profiles().asked.borrow_mut().insert("stays".into());
        arrived("stays".into(), profile("stays", ""));
        harness.pointer_move(50.0, 38.0);
        wait(&mut harness);
        assert_eq!(wanted(), Vec::<String>::new(), "GitHub had said already");
        let card = rect(&harness, "profile-card").expect("the card is open");

        // Across the gap and onto the card: the wait that would have
        // closed it finds the pointer there.
        harness.pointer_move(card.center().x, card.center().y);
        wait(&mut harness);
        assert!(rect(&harness, "profile-card").is_some());

        harness.pointer_move(500.0, 350.0);
        wait(&mut harness);
        assert_eq!(rect(&harness, "profile-card"), None);
    }

    #[test]
    fn an_app_and_a_login_github_does_not_know_have_no_card() {
        let mut harness = window("dependabot[bot]");
        harness.pointer_move(50.0, 38.0);
        wait(&mut harness);
        assert_eq!(wanted(), Vec::<String>::new());

        let mut harness = window("ghost-of");
        profiles().asked.borrow_mut().insert("ghost-of".into());
        arrived("ghost-of".into(), ProfileAnswer::NoAccount);
        harness.pointer_move(50.0, 38.0);
        wait(&mut harness);
        assert_eq!(wanted(), Vec::<String>::new());
        assert_eq!(rect(&harness, "profile-card"), None);
    }

    #[test]
    fn a_card_of_what_perch_knows_opens_on_the_rest_and_asks_nothing() {
        let root = TestRoot::new();
        let name = with_card(
            Empty::new()
                .debug_name("agent")
                .style(|s| s.size(60.0, 16.0)),
            || card_text(|| "Codex Astra 6".into(), true).into_any(),
        );
        let page =
            Container::new(name).style(|s| s.size_full().padding_left(40.0).padding_top(30.0));
        let mut harness = HeadlessHarness::new_with_size(root, page, 600.0, 400.0);
        settle(&mut harness);
        harness.pointer_move(50.0, 38.0);
        settle(&mut harness);
        assert_eq!(
            rect(&harness, "hover-card"),
            None,
            "not before it has rested"
        );
        wait(&mut harness);
        assert_eq!(wanted(), Vec::<String>::new());
        let agent = rect(&harness, "agent").unwrap();
        let card = rect(&harness, "hover-card").expect("the card is open");
        assert_eq!((card.x0, card.y0), (agent.x0, agent.y1 + GAP));

        harness.pointer_move(500.0, 350.0);
        wait(&mut harness);
        assert_eq!(rect(&harness, "hover-card"), None);
    }

    #[test]
    fn a_login_that_could_not_be_asked_after_is_asked_after_again() {
        let mut harness = window("flaky");
        harness.pointer_move(50.0, 38.0);
        wait(&mut harness);
        assert_eq!(wanted(), vec!["flaky"]);
        arrived("flaky".into(), ProfileAnswer::Failed);
        harness.pointer_move(300.0, 300.0);
        wait(&mut harness);
        harness.pointer_move(50.0, 38.0);
        wait(&mut harness);
        assert_eq!(wanted(), vec!["flaky"]);
    }

    #[test]
    fn evicting_at_cache_limit_preserves_in_flight_requests_and_lru() {
        reset();
        let cache = profiles();
        // Mark an in-flight request that has not arrived yet.
        cache.asked.borrow_mut().insert("in-flight".into());

        // Fill up to PROFILE_CACHE_LIMIT, then insert one more.
        for i in 0..=PROFILE_CACHE_LIMIT {
            let key = format!("user-{i}");
            cache.asked.borrow_mut().insert(key.clone());
            arrived(key, ProfileAnswer::NoAccount);
        }

        assert_eq!(cache.profiles.borrow().len(), PROFILE_CACHE_LIMIT);
        assert!(
            !cache.profiles.borrow().contains_key("user-0"),
            "oldest resolved entry should be evicted"
        );
        assert!(
            !cache.asked.borrow().contains("user-0"),
            "evicted key should also leave asked so it can be fetched again"
        );
        assert!(
            cache.asked.borrow().contains("in-flight"),
            "in-flight request must remain in asked across eviction"
        );

        // The in-flight reply must still be accepted when it lands.
        arrived("in-flight".into(), ProfileAnswer::NoAccount);
        assert!(cache.profiles.borrow().contains_key("in-flight"));
        reset();
    }
}
