//! Reactive app state.
//!
//! Every field is a signal, so `AppState` is `Copy` and can be handed to any
//! view closure without lifetime plumbing. Derived lists are plain functions
//! over these signals, recomputed by whichever effect reads them.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use floem::action::TimerToken;
use floem::reactive::{Effect, Memo, RwSignal, SignalGet, SignalUpdate, SignalWith};
use jiff::Timestamp;
use perch_core::{AgentConfig, DeclaredRepo, Item, ItemSubject, Thread};

use crate::backend::{Event, Status};
use crate::items::{InboxView, SidebarTab};
use crate::ui::agents::model::{AgentRunStatus, AgentRunSummary};

/// Signals shared by the window and its review. Repository overrides, owners
/// and defaults are resolved by the engine and carried in `routes`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ForgeRouting {
    legacy_hosts: RwSignal<Vec<String>>,
    summaries: RwSignal<Vec<perch_forge::ForgeSummary>>,
    routes: RwSignal<Option<perch_core::ForgeRoutes>>,
    known: RwSignal<bool>,
}

impl ForgeRouting {
    pub(crate) fn hosts(self) -> crate::reference::ForgeHosts {
        self.legacy_hosts.with(|legacy| {
            self.summaries
                .with(|summaries| crate::reference::ForgeHosts::configured(legacy, summaries))
        })
    }

    pub(crate) fn summary(self, repo: &perch_core::RepoKey) -> Option<perch_forge::ForgeSummary> {
        self.routes.with(|routes| {
            let route_id = routes.as_ref().and_then(|r| r.for_repo(repo).cloned());
            self.summaries.with(|summaries| {
                if routes.is_some() {
                    let id = route_id?;
                    return summaries
                        .iter()
                        .find(|f| f.id == id && f.host.eq_ignore_ascii_case(repo.host()))
                        .cloned();
                }
                let mut matches = summaries
                    .iter()
                    .filter(|f| f.host.eq_ignore_ascii_case(repo.host()));
                let first = matches.next()?;
                matches.next().is_none().then(|| first.clone())
            })
        })
    }

    fn legacy_public_kind(self, repo: &perch_core::RepoKey) -> Option<perch_core::ForgeKind> {
        if self.known.get() || !self.summaries.with(Vec::is_empty) {
            return None;
        }
        perch_forge::web::unconfigured_public_kind(repo.host())
    }

    pub(crate) fn kind(self, repo: &perch_core::RepoKey) -> Option<perch_core::ForgeKind> {
        if repo.is_local() {
            return Some(perch_core::ForgeKind::Local);
        }
        self.summary(repo)
            .map(|f| f.kind)
            .or_else(|| self.legacy_public_kind(repo))
    }

    pub(crate) fn target_web_url(
        self,
        repo: &perch_core::RepoKey,
        target: &perch_forge::WebUrlTarget,
    ) -> Option<String> {
        let summary = self.summary(repo);
        let kind = self.kind(repo)?;
        let mount = summary.as_ref().and_then(|s| s.web_base_path.as_deref());
        let plain_http = summary.as_ref().is_some_and(|s| s.plain_http);
        let dialect = perch_forge::web::dialect(kind);
        let endpoint = dialect.endpoint(repo.host(), mount, None, None)?;
        dialect.try_web_url(&endpoint, plain_http, target)
    }

    pub(crate) fn capabilities(self, repo: &perch_core::RepoKey) -> perch_forge::ForgeCapabilities {
        if repo.is_local() {
            return perch_forge::ForgeCapabilities::empty();
        }
        self.summary(repo)
            .map(|f| f.capabilities)
            .unwrap_or_else(|| {
                if self.legacy_public_kind(repo) == Some(perch_core::ForgeKind::GitHub) {
                    perch_forge::ForgeCapabilities::github_defaults()
                } else {
                    perch_forge::ForgeCapabilities::empty()
                }
            })
    }

    pub(crate) fn any_forge_supports(self, capability: perch_forge::ForgeCapabilities) -> bool {
        let known = self.known.get();
        let empty = self.summaries.with(Vec::is_empty);
        if !known && empty {
            return perch_forge::ForgeCapabilities::github_defaults().contains(capability);
        }
        // The engine retains capabilities while a CLI credential probe is
        // pending and clears them when the account is confirmed unconfigured.
        self.summaries.with(|summaries| {
            summaries
                .iter()
                .any(|f| f.capabilities.contains(capability))
        })
    }
}

/// Each window reveals its toolbar hints after one continuous modifier hold.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShortcutHints {
    Hidden,
    Waiting(TimerToken),
    Visible,
}

/// Whether a box is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checked {
    Empty,
    Full,
}

/// Where a history loaded a page at a time stands: an item's runs in the
/// Agents panel, or a run's events in its detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HistoryPage {
    /// Older entries are left to load.
    pub has_more: bool,
    /// A page is on its way.
    pub loading: bool,
}

/// A View action waits for its item to finish opening before focusing the
/// discussion.  The token prevents an older, slower open from stealing a
/// newer request's focus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAgentNavigation {
    pub token: u64,
    pub navigation_id: u64,
    pub item_id: String,
    pub review_attempt_id: Option<String>,
    /// Open a run or a review after its item's threads arrive. A group
    /// can still be preparing its snapshot with no run to navigate by.
    pub reveal: Option<AgentTarget>,
}

/// One row in the Agents panel, even when a review has several reviewers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AgentTarget {
    Run(String),
    Review(String),
}

/// Which asynchronous item open is still allowed to replace the workspace.
/// `Any` is used only for operations such as Start work whose item id is not
/// known until the backend creates it. A known target rejects stale Ready
/// events, and `Closed` keeps a late result from reopening a dismissed view.
#[derive(Debug, Clone, PartialEq, Eq)]
enum OpenExpectation {
    Any,
    Item(String),
    Closed,
}

/// Something worth surfacing wherever the reader is, in the popup at the
/// window's bottom right. The monotonically increasing token keeps an old
/// dismissal timer from clearing a newer toast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub kind: ToastKind,
    pub token: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToastKind {
    /// An agent run reached a terminal state.
    AgentRun(String),
    /// A line of news: something that could not be done, or was. One
    /// with `open` goes somewhere when clicked; one with `mute_key` offers
    /// "Don't show again" and persists the mute in `meta`.
    Message {
        text: String,
        tone: Tone,
        open: Option<ToastOpen>,
        mute_key: Option<String>,
    },
    /// A language server that isn't there, or is out of date, with the
    /// button that installs it; one held back until the reader trusts the
    /// code, with the button that does; or one that isn't running, with
    /// the button that starts it. It stays until it's closed or the
    /// install ends; other news shows over it meanwhile.
    Server(ServerOffer),
    /// The one ask for a star on GitHub, with the button that stars. It
    /// stays until it's answered, as an offer does.
    Star,
}

impl ToastKind {
    /// Whether the toast stays up until it is answered. News shows over
    /// one that does.
    fn waits(&self) -> bool {
        matches!(self, ToastKind::Server(_) | ToastKind::Star)
    }
}

/// A toast's offer to install or update a language server, to start the
/// ones held back for an item whose code the reader hasn't trusted, or to
/// start one that isn't running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerOffer {
    pub kind: perch_lsp::ServerKind,
    /// What the toast says.
    pub text: String,
    /// What its button runs, when Perch can install the server.
    pub install: Option<perch_lsp::Install>,
    /// Its button's label: Install, or Update.
    pub action: &'static str,
    /// Under which a closed offer stays closed for the session.
    pub key: String,
    /// What the reader is asked to trust, for an offer to start servers
    /// held back for an item: its button is Trust and start.
    pub trust: Option<TrustAsk>,
    /// Whether its button starts the open item's server, which hasn't
    /// started or has failed.
    pub start: bool,
}

/// An offer's ask to trust an item's code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustAsk {
    pub item_id: String,
    /// The item's repository, which an Always trust box covers.
    pub repo: perch_core::RepoKey,
    /// The servers held back, each with its own Always trust box.
    pub kinds: Vec<perch_lsp::ServerKind>,
}

impl ServerOffer {
    /// The offer for a server that isn't there. `text` is what the toast
    /// says, the missing server's own line unless a goto has more to say.
    pub fn missing(missing: &perch_lsp::Missing, text: Option<String>) -> Self {
        ServerOffer {
            kind: missing.kind,
            text: text.unwrap_or_else(|| missing.describe()),
            install: missing.install.as_deref().cloned(),
            action: "Install",
            key: missing.describe(),
            trust: None,
            start: false,
        }
    }

    /// The offer to start the open item's server of `kind`, which hasn't
    /// started or has failed. `text` is what the goto that found it out
    /// says.
    pub fn start(kind: perch_lsp::ServerKind, text: String) -> Self {
        ServerOffer {
            kind,
            text,
            install: None,
            action: "Start",
            key: format!("start {}", kind.name()),
            trust: None,
            start: true,
        }
    }

    /// The offer to start the servers held back because they would run
    /// `item`'s code, which the reader hasn't trusted. `kinds` is not
    /// empty. It names the item, so a click can't be read as being about
    /// another, and says that trust outlasts later pushes. A pull request
    /// is named in its own repository: a branch it attached to may be in
    /// the fork its head is in.
    pub fn held(item: &Item, kinds: &[perch_lsp::ServerKind]) -> Self {
        let names = kinds
            .iter()
            .map(|k| k.name())
            .collect::<Vec<_>>()
            .join(" and ");
        // A comma between servers: each one's code already has an "and".
        let code = kinds
            .iter()
            .filter_map(|k| k.project_code())
            .map(|code| format!("the {code}"))
            .collect::<Vec<_>>()
            .join(", and ");
        let (place, later) = match &item.subject {
            Some(ItemSubject::PullRequest(pr)) => (
                format!(
                    "{}#{} by @{}",
                    pr.repo.display_name(),
                    pr.number,
                    pr.author_login
                ),
                " Trusting it covers later pushes too.",
            ),
            Some(ItemSubject::Issue(_)) => {
                (format!("{}'s default branch", item.repo.display_name()), "")
            }
            None => match &item.checkout {
                Some(c) => (format!("{} on {}", item.repo.display_name(), c.branch), ""),
                None => (item.repo.display_name().to_owned(), ""),
            },
        };
        ServerOffer {
            kind: kinds[0],
            text: format!("{names} would run {code} in {place}.{later}"),
            install: None,
            action: "Trust and start",
            key: format!("trust {}", item.id),
            trust: Some(TrustAsk {
                item_id: item.id.clone(),
                repo: item.repo.clone(),
                kinds: kinds.to_vec(),
            }),
            start: false,
        }
    }
}

/// Where a message toast goes when clicked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToastOpen {
    /// A pull request or issue, opened as anything is.
    Subject {
        repo: perch_core::RepoKey,
        kind: perch_core::ItemKind,
        number: u64,
    },
    /// Send Feedback's preview, dropped down from the feedback icon.
    FeedbackPreview,
}

pub use perch_engine::feedback::Tone;

/// Tracks LRU recency and mounted detail-view pins for `agent_run_events`.
#[derive(Default)]
struct TranscriptRetention {
    /// Run IDs ordered from least-recently used (front) to most-recently used (back).
    order: VecDeque<String>,
    /// Refcounts of currently mounted transcript views (`ui::agents::detail::inline`)
    /// across all windows sharing this environment.
    pinned: HashMap<String, usize>,
}

/// Cached avatar image bytes together with whether the owning forge flagged
/// the face as a bot/app avatar (rounded-square instead of circular).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedAvatar {
    pub bytes: Arc<[u8]>,
    pub is_app_avatar: bool,
}

#[derive(Clone, Copy)]
pub struct AppState {
    pub place: RwSignal<crate::remote::Place>,
    /// Each face as a PNG already cut to its shape (`backend::avatar`),
    /// shared so a clone is a refcount bump.
    pub avatars: RwSignal<HashMap<String, CachedAvatar>>,
    avatar_generation: RwSignal<Option<String>>,
    /// Who acted last on each pull request and issue a look has found,
    /// most recent first, by repository and number: the faces an item's
    /// or a search hit's row stacks. A notification keeps its own on its
    /// snapshot.
    pub participants: RwSignal<
        HashMap<(perch_core::RepoKey, perch_core::ItemKind, u64), Vec<perch_core::Participant>>,
    >,
    /// Declared repository identities and display names, also offered by
    /// the sidebar's Repository filter when they have no cached items.
    pub repos: RwSignal<Vec<DeclaredRepo>>,
    /// Whether the backend has sent `repos` yet: until it has, an empty
    /// list says nothing about the config.
    pub repos_known: RwSignal<bool>,
    /// The hosts a pull request's or an issue's URL is read on.
    pub github_hosts: RwSignal<Vec<String>>,
    pub forges: RwSignal<Vec<perch_forge::ForgeSummary>>,
    pub(crate) forge_routes: RwSignal<Option<perch_core::ForgeRoutes>>,
    forges_known: RwSignal<bool>,
    /// config.toml as the backend last read it, for the Settings page.
    /// `None` until the backend says, or when there is no place for it.
    /// While the file doesn't parse, its `config` is the one read last,
    /// which is what Perch goes on with.
    pub settings_file: RwSignal<Option<crate::backend::SettingsFile>>,
    /// How the connection to an engine on another machine stands, as the
    /// client last said. `None` with the engine in process.
    pub link: RwSignal<Option<crate::backend::EngineLink>>,
    /// The footer control and anchor while its connection details are open in this window.
    pub link_details: RwSignal<Option<crate::ui::link::LinkDetails>>,
    /// What the host's engine says the host lacks, as last heard. Empty
    /// with the engine in process, which never looks.
    pub host_checks: RwSignal<Vec<perch_engine::host::HostCheck>>,
    /// Open…'s box.
    pub open_box: crate::ui::open_box::OpenBox,
    /// The Settings page over the window.
    pub settings: crate::ui::settings::SettingsState,
    /// What Browse's GitHub views have found, by search, until Perch
    /// quits.
    pub browse_revision: RwSignal<u64>,
    pub browse: RwSignal<HashMap<String, Arc<BrowsePage>>>,
    /// Non-reactive LRU order for `browse` queries (front = oldest, back = newest).
    browse_order: RwSignal<RefCell<VecDeque<String>>>,
    /// Rises with every poll that goes through, for the Browse view on
    /// screen to be asked for again.
    pub polls: RwSignal<u64>,
    /// Every item, active and archived.
    pub items: RwSignal<Vec<Item>>,
    /// Perch's visible notification list, in GitHub response order after local
    /// Done watermarks have been applied.
    pub notifications: RwSignal<Vec<Thread>>,
    /// The engine has sent an inbox, even if only the cached one. Before
    /// then the initial empty vector says nothing about the reader's inbox.
    pub notifications_known: RwSignal<bool>,
    /// Derived unread subject index for O(1) `subject_unread` lookups without
    /// scanning every notification or notifying unrelated rows when unread
    /// status is unchanged.
    unread_subjects: Memo<HashMap<perch_core::RepoKey, HashSet<(perch_core::ItemKind, u64)>>>,
    /// The threads marked Done in Perch that GitHub still lists, newest
    /// first: Inbox's View › Done.
    pub done_notifications: RwSignal<Vec<Thread>>,
    /// The threads snoozed in Perch that GitHub still lists, soonest back
    /// first: Inbox's View › Snoozed.
    pub snoozed_notifications: RwSignal<Vec<Thread>>,
    /// A poll's items the drawer is holding back because they would move
    /// its rows, until the reader asks for them or does something that
    /// sends the list again.
    pub pending_items: RwSignal<Option<Vec<Item>>>,
    /// The same for the notification list.
    pub pending_notifications: RwSignal<Option<Vec<Thread>>>,
    /// Each item's latest local activity, by item id: the run or review
    /// that last ended there.
    pub item_activity: RwSignal<HashMap<String, perch_core::ItemActivity>>,
    /// Activity that happened on its own and would move the inbox's rows,
    /// held back as a poll's notifications are.
    pub pending_item_activity: RwSignal<Option<HashMap<String, perch_core::ItemActivity>>>,
    /// Whether a poll's notifications have arrived since launch. The first
    /// replaces the cached list outright rather than waiting to be asked.
    notifications_polled: RwSignal<bool>,
    /// The initial destination, cancelled if the user navigates before connecting.
    pub initial_open: RwSignal<Option<crate::windows::InitialOpen>>,
    /// The item whose row is selected in the sidebar: the open one.
    pub open_item: RwSignal<Option<String>>,
    /// The agent section of config.toml: binary, defaults, and the models
    /// the picker offers.
    pub agent: RwSignal<AgentConfig>,
    /// Who decides each item's Work requests: config's level for its
    /// repository, or what the reader picked for it.
    pub work_approvals: RwSignal<crate::backend::WorkApprovals>,
    /// How much of each agent CLI's plan limits is used, as last heard.
    pub usage: RwSignal<perch_agent::usage::Board>,
    /// Where updating Perch stands: a newer release waiting for a
    /// restart, or the restart under way.
    pub update: RwSignal<crate::update::UpdateStatus>,
    /// The review view's state, once the window has made it, so a menu
    /// that ends in something being opened can put the progress card up.
    pub review: RwSignal<Option<crate::review::model::ReviewState>>,
    /// The reader's own login and avatar on GitHub, once known, for the
    /// byline of a thread of their own.
    pub viewer: RwSignal<Option<(String, String)>>,
    /// Files the view should ask the backend to load again, after a scope
    /// change threw the loaded ones away. Drained by the window, which
    /// holds the backend handle.
    pub reload: RwSignal<Vec<String>>,

    /// App-wide run summaries. The durable records live in the cache; this
    /// page is enough to draw Active and the first page of History.
    pub agent_runs: RwSignal<Arc<Vec<AgentRunSummary>>>,
    /// Active runs and reviews, counting each group once.
    pub active_agent_count: RwSignal<usize>,
    /// Results that finished during this session, shared between windows
    /// on the same host. Loading a history page never makes it unread.
    pub unread_agent_results: RwSignal<HashSet<AgentTarget>>,
    /// What was typed into each branch's pull request form, by item, until
    /// Perch quits or the pull request is opened.
    pub pull_request_drafts: RwSignal<HashMap<String, crate::review::open_pull::PullRequestDraft>>,
    /// What was typed into each pull request's Close as issue form, by
    /// item, until Perch quits or the issue is opened.
    pub issue_drafts: RwSignal<HashMap<String, crate::review::close_as_issue::IssueDraft>>,
    /// Automatic model-rewritten PR and issue descriptions, by item id.
    pub description_rewrites: RwSignal<HashMap<String, crate::backend::DescriptionRewrite>>,
    /// Items the reader left on Summary. Every other item opens on Description.
    pub summary_items: RwSignal<BTreeSet<String>>,
    /// Ordered persisted events for details the reader has opened. The first
    /// history page does not pull every transcript into memory.
    pub agent_run_events: RwSignal<HashMap<String, Arc<Vec<perch_core::comments::RunEventRecord>>>>,
    /// Per-detail pagination state. Event pages are retained only for runs
    /// the reader has opened, and fetched from newest toward oldest.
    pub agent_run_events_pages: RwSignal<HashMap<String, HistoryPage>>,
    /// Non-reactive LRU recency and active-viewer pins for `agent_run_events`.
    agent_run_events_retention: RwSignal<RefCell<TranscriptRetention>>,
    /// The right drawer keeps its contents while it slides shut.
    pub drawer_view: RwSignal<crate::ui::drawer::DrawerView>,
    pub drawer_open: RwSignal<bool>,
    /// How much of the drawer on the right is in the window while it
    /// slides open or shut, from 0 to 1. None at rest.
    pub drawer_slide: RwSignal<Option<f64>>,
    /// Counts its slides, so a slide stops when the next one starts.
    pub drawer_slide_run: RwSignal<u64>,
    /// How wide the drawer is. Dragged, so a signal rather than a constant;
    /// docked, it may be shown narrower than this to leave the main pane
    /// its minimum.
    pub drawer_width: RwSignal<f64>,
    pub drawer_resizing: RwSignal<bool>,
    /// Preferred height of the bottom drawer beneath the document.
    /// `None` follows the window-scaled default; a dragged height still clamps
    /// to the room the window leaves above the drawer.
    pub bottom_drawer_height: RwSignal<Option<f64>>,
    pub bottom_drawer_resizing: RwSignal<bool>,
    pub(crate) shortcut_hints: RwSignal<ShortcutHints>,
    /// The window's width, from its last layout. The drawer takes room
    /// from the main pane while there is enough, and lies over it when
    /// there is not.
    pub window_width: RwSignal<f64>,
    /// The window's height, from its last layout, for a list to know
    /// whether it fits under what it hangs from.
    pub window_height: RwSignal<f64>,
    /// Whether this window is in native full screen (macOS Spaces), where
    /// the traffic lights move to AppKit's sliding title bar.
    pub full_screen: RwSignal<bool>,
    /// The main pane's left and right edges in the window, from its last
    /// layout, for Cmd-P's palette to centre itself over.
    pub main_pane: RwSignal<(f64, f64)>,
    /// Current time for live run durations and activity indicators.
    pub agent_now: RwSignal<Timestamp>,
    /// Guards the one shared elapsed-time ticker; rows never make timers of
    /// their own.
    pub agents_clock_armed: RwSignal<bool>,
    /// The control the drawer was opened from, or whatever had the
    /// keyboard when it was opened by a shortcut, to hand it back to when
    /// the drawer shuts.
    pub drawer_opener: RwSignal<Option<floem::ViewId>>,
    /// Pagination for the run history in the Agents panel, by
    /// item: whether older runs are left to load, and whether a page is on
    /// its way.
    pub item_runs: RwSignal<HashMap<String, HistoryPage>>,
    pub pending_agent_navigation: RwSignal<Option<PendingAgentNavigation>>,
    pub agent_navigation_token: RwSignal<u64>,
    pub(crate) expected_navigation_id: RwSignal<Option<u64>>,
    open_expectation: RwSignal<OpenExpectation>,
    /// What Start work leaves in the new branch's composer, by the
    /// navigation that opens the branch. Taken when that navigation lands.
    pub start_work_draft: RwSignal<Option<(u64, String)>>,
    /// An archived discussion opened from run history is a read-only view.
    /// Keep it open across the normal Items refresh without restoring its
    /// checkout or changing its archived state.
    pub agent_archived_owner: RwSignal<Option<String>>,
    /// Toasts are queued so simultaneous ones do not erase one another
    /// before the reader can see them.
    pub toasts: RwSignal<VecDeque<Toast>>,
    /// The toast just taken down, while its card fades out. The next one
    /// waits behind it.
    pub toast_leaving: RwSignal<Option<Toast>>,
    pub toast_token: RwSignal<u64>,
    /// The language servers being installed, from any window.
    pub installing_servers: RwSignal<HashSet<perch_lsp::ServerKind>>,
    /// The server offers closed this session, by their keys.
    pub declined_offers: RwSignal<HashSet<String>>,
    /// The servers whose Always trust box is ticked on the trust offer up,
    /// which its Trust and start trusts on all of the item's repository.
    /// Unticked with each new offer.
    pub trust_everywhere: RwSignal<Vec<perch_lsp::ServerKind>>,
    /// The servers the reader trusts on everything in a repository, as
    /// `(repository, server)`, from the backend.
    pub trusted_servers: RwSignal<Vec<(perch_core::RepoKey, perch_lsp::ServerKind)>>,
    /// Send Feedback's draft. One for the app: every window's state holds
    /// the same signal (`windows::window`).
    pub feedback: RwSignal<Option<crate::feedback::FeedbackDraft>>,
    /// The session's last errors and warnings, for a report. Shared as
    /// `feedback` is.
    pub recent_problems: RwSignal<VecDeque<crate::feedback::Problem>>,
    /// Language server warnings already toasted this session, so switching
    /// items does not repeat the same warning. Shared across windows.
    pub seen_lsp_warnings: RwSignal<HashSet<String>>,
    /// Language server warnings muted via "Don't show again", persisted in
    /// `meta` under `MUTED_LSP_WARNINGS_META_KEY`. Shared across windows.
    pub muted_lsp_warnings: RwSignal<BTreeSet<String>>,

    /// Review capability/preferences are global; bases, groups, and launch
    /// errors are keyed by their stable item id so opening another item never
    /// lets a late dashboard response replace the visible one.
    pub review_capabilities: RwSignal<Arc<Vec<perch_agent::ReviewCapability>>>,
    pub review_preferences: RwSignal<Arc<Vec<perch_core::ReviewPreference>>>,
    pub review_base_refs: RwSignal<HashMap<String, Arc<Vec<String>>>>,
    pub review_groups:
        RwSignal<HashMap<String, Arc<Vec<crate::review::model::ReviewGroupSummary>>>>,
    pub review_findings:
        RwSignal<HashMap<String, Arc<Vec<crate::review::model::ReviewFindingSummary>>>>,
    pub review_launch_errors: RwSignal<HashMap<String, String>>,
    pub review_dashboard_loading: RwSignal<HashSet<String>>,
    /// Items whose review was asked for and has not reached the UI yet,
    /// with the newest group number they had then. Capturing the source
    /// can take seconds on a large repository, and Review should not sit
    /// unchanged meanwhile.
    pub review_launching: RwSignal<HashMap<String, u64>>,

    /// The item the pointer is over, so a row can show its buttons and a
    /// bare keystroke knows what it means.
    pub hovered_item: RwSignal<Option<String>>,
    /// The Inbox row the pointer is over, by its `InboxRow::key`: what the
    /// inbox's keys, Done and Mark Unread, act on before the open item.
    pub hovered_row: RwSignal<Option<String>>,
    /// The sidebar row the next and previous item keys last opened, by
    /// its key, for the moment while it opens and the pane has no item
    /// to say which row it is.
    pub stepped_to: RwSignal<Option<String>>,
    /// The sidebar's filter menu settings and search.
    pub item_filters: RwSignal<crate::items::ItemFilters>,
    /// The item whose title is a text box right now.
    pub renaming: RwSignal<Option<String>>,
    /// The item with a Delete confirmation open under it.
    pub confirm_delete: RwSignal<Option<String>>,
    /// An archive or delete the backend stopped before it lost something,
    /// open under its row until the reader answers.
    pub confirm_loss: RwSignal<Option<crate::backend::LossPrompt>>,
    /// What Start work would cut from, while its confirmation is up.
    pub start_work_confirm: RwSignal<Option<crate::review::start_work::Pending>>,
    /// The new-work view and what it holds between visits.
    pub new_work: crate::ui::new_work::NewWorkState,
    /// A repository Add repository just put in the config, for the
    /// new-work view to choose once something with the backend sees it.
    pub added_repo: RwSignal<Option<perch_core::RepoKey>>,
    /// The sidebar's search box, so Cmd-1 can focus it.
    pub search_box: RwSignal<Option<floem::ViewId>>,
    /// The root of the window's views, whose handlers hear the window's
    /// keys: for the menu bar to send it an action.
    pub root: RwSignal<Option<floem::ViewId>>,
    /// The view with the keyboard, as the root last heard, an overlay's
    /// too: for the window to have the keyboard back once it has gone,
    /// and for the menu bar to know what is being typed in.
    pub keyboard: RwSignal<Option<floem::ViewId>>,
    /// Cmd-1 was pressed with the drawer shut. The box does not exist
    /// until the drawer has been rebuilt, so it takes the keyboard when
    /// it is made and clears this.
    pub focus_search: RwSignal<bool>,
    /// What is typed in the sidebar's search box.
    pub item_query: RwSignal<String>,
    /// A setting the UI wants remembered, picked up by the root view
    /// which has the backend handle.
    pub pending_meta: RwSignal<Option<(String, String)>>,

    pub status: RwSignal<Status>,
    /// The message of the poll failure last popped up, so the same one on
    /// every poll pops up once. None once a poll goes through.
    pub last_poll_problem: RwSignal<Option<String>>,
    /// Ticks forward on refresh, to re-render relative timestamps.
    pub now: RwSignal<Timestamp>,
    /// Whether the left drawer is showing.
    pub sidebar_open: RwSignal<bool>,
    /// How much of the drawer is in the window while it slides open or
    /// shut, from 0 to 1. None at rest, where `sidebar_open` says.
    pub sidebar_slide: RwSignal<Option<f64>>,
    /// Counts the slides, so a slide stops when the next one starts.
    pub sidebar_slide_run: RwSignal<u64>,
    /// How wide the drawer is. Dragged, so a signal rather than a constant.
    pub sidebar_width: RwSignal<f64>,
    /// Whether the drawer's edge is being dragged. The cursor follows what
    /// is under the pointer, and a drag runs over rows that each want their
    /// own, so the window keeps the resize cursor up itself for the duration.
    pub sidebar_resizing: RwSignal<bool>,
    /// True while the search box has the keyboard.
    ///
    /// Bare letters are shortcuts everywhere except inside a text field, and
    /// the root handler cannot see focus on its own.
    pub search_focused: RwSignal<bool>,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub(crate) fn shortcut_modifier_changed(self, held: bool) {
        match (held, self.shortcut_hints.get_untracked()) {
            (true, ShortcutHints::Hidden) => {
                let timer = floem::action::exec_after(Duration::from_millis(400), move |timer| {
                    self.reveal_shortcut_hints(timer);
                });
                self.shortcut_hints.set(ShortcutHints::Waiting(timer));
            }
            (false, ShortcutHints::Waiting(timer)) => {
                timer.cancel();
                self.shortcut_hints.set(ShortcutHints::Hidden);
            }
            (false, ShortcutHints::Visible) => self.shortcut_hints.set(ShortcutHints::Hidden),
            _ => {}
        }
    }

    pub(crate) fn reveal_shortcut_hints(self, timer: TimerToken) {
        if self.shortcut_hints.try_get_untracked() == Some(ShortcutHints::Waiting(timer)) {
            self.shortcut_hints.set(ShortcutHints::Visible);
        }
    }

    pub fn new() -> Self {
        Self::new_shared(None)
    }

    /// Build a window's state, optionally sharing environment-wide signals
    /// directly from `env` before any dependent `ReviewState` captures them.
    pub(crate) fn new_shared(env: Option<&AppState>) -> Self {
        let notifications = RwSignal::new(Vec::<Thread>::new());
        let unread_subjects = Memo::new(move |_| {
            notifications.with(|threads| {
                let mut map: HashMap<perch_core::RepoKey, HashSet<(perch_core::ItemKind, u64)>> =
                    HashMap::new();
                for thread in threads {
                    if thread.unread {
                        if let Some(identity) = thread.subject_identity() {
                            map.entry(thread.repository.key.clone())
                                .or_default()
                                .insert(identity);
                        }
                    }
                }
                map
            })
        });
        Self {
            avatars: env.map_or_else(|| RwSignal::new(HashMap::new()), |e| e.avatars),
            avatar_generation: env.map_or_else(|| RwSignal::new(None), |e| e.avatar_generation),
            participants: env.map_or_else(|| RwSignal::new(HashMap::new()), |e| e.participants),
            repos: env.map_or_else(|| RwSignal::new(Vec::new()), |e| e.repos),
            repos_known: env.map_or_else(|| RwSignal::new(false), |e| e.repos_known),
            github_hosts: env.map_or_else(
                || RwSignal::new(vec!["github.com".to_string()]),
                |e| e.github_hosts,
            ),
            forges: RwSignal::new(Vec::new()),
            forge_routes: RwSignal::new(None),
            forges_known: RwSignal::new(false),
            settings_file: env.map_or_else(|| RwSignal::new(None), |e| e.settings_file),
            link: RwSignal::new(None),
            link_details: RwSignal::new(None),
            place: env.map_or_else(|| RwSignal::new(Default::default()), |e| e.place),
            open_box: crate::ui::open_box::OpenBox::new(),
            settings: crate::ui::settings::SettingsState::new(),
            browse_revision: RwSignal::new(0),
            browse: RwSignal::new(HashMap::new()),
            browse_order: RwSignal::new(RefCell::new(VecDeque::new())),
            polls: RwSignal::new(0),
            items: RwSignal::new(Vec::new()),
            notifications,
            notifications_known: RwSignal::new(false),
            unread_subjects,
            done_notifications: RwSignal::new(Vec::new()),
            snoozed_notifications: RwSignal::new(Vec::new()),
            pending_items: RwSignal::new(None),
            pending_notifications: RwSignal::new(None),
            item_activity: RwSignal::new(HashMap::new()),
            pending_item_activity: RwSignal::new(None),
            notifications_polled: RwSignal::new(false),
            open_item: RwSignal::new(None),
            initial_open: RwSignal::new(None),
            review: RwSignal::new(None),
            viewer: RwSignal::new(None),
            reload: RwSignal::new(Vec::new()),
            agent_runs: RwSignal::new(Arc::new(Vec::new())),
            active_agent_count: RwSignal::new(0),
            unread_agent_results: env
                .map_or_else(|| RwSignal::new(HashSet::new()), |e| e.unread_agent_results),
            pull_request_drafts: RwSignal::new(HashMap::new()),
            issue_drafts: RwSignal::new(HashMap::new()),
            description_rewrites: RwSignal::new(HashMap::new()),
            summary_items: env.map_or_else(|| RwSignal::new(BTreeSet::new()), |e| e.summary_items),
            agent_run_events: env
                .map_or_else(|| RwSignal::new(HashMap::new()), |e| e.agent_run_events),
            agent_run_events_pages: env.map_or_else(
                || RwSignal::new(HashMap::new()),
                |e| e.agent_run_events_pages,
            ),
            agent_run_events_retention: env.map_or_else(
                || RwSignal::new(RefCell::new(TranscriptRetention::default())),
                |e| e.agent_run_events_retention,
            ),
            drawer_view: RwSignal::new(crate::ui::drawer::DrawerView::Files),
            drawer_open: RwSignal::new(false),
            drawer_slide: RwSignal::new(None),
            drawer_slide_run: RwSignal::new(0),
            drawer_width: RwSignal::new(crate::theme::DRAWER_WIDTH),
            drawer_resizing: RwSignal::new(false),
            bottom_drawer_height: RwSignal::new(None),
            bottom_drawer_resizing: RwSignal::new(false),
            shortcut_hints: RwSignal::new(ShortcutHints::Hidden),
            window_width: RwSignal::new(0.0),
            window_height: RwSignal::new(0.0),
            full_screen: RwSignal::new(false),
            main_pane: RwSignal::new((0.0, 0.0)),
            agent_now: RwSignal::new(Timestamp::now()),
            agents_clock_armed: RwSignal::new(false),
            drawer_opener: RwSignal::new(None),
            item_runs: env.map_or_else(|| RwSignal::new(HashMap::new()), |e| e.item_runs),
            pending_agent_navigation: RwSignal::new(None),
            agent_navigation_token: RwSignal::new(0),
            expected_navigation_id: RwSignal::new(None),
            open_expectation: RwSignal::new(OpenExpectation::Any),
            start_work_draft: RwSignal::new(None),
            agent_archived_owner: RwSignal::new(None),
            toasts: RwSignal::new(VecDeque::new()),
            toast_leaving: RwSignal::new(None),
            toast_token: RwSignal::new(0),
            installing_servers: RwSignal::new(HashSet::new()),
            declined_offers: RwSignal::new(HashSet::new()),
            trust_everywhere: RwSignal::new(Vec::new()),
            trusted_servers: env.map_or_else(|| RwSignal::new(Vec::new()), |e| e.trusted_servers),
            feedback: env.map_or_else(|| RwSignal::new(None), |e| e.feedback),
            recent_problems: env
                .map_or_else(|| RwSignal::new(VecDeque::new()), |e| e.recent_problems),
            seen_lsp_warnings: env
                .map_or_else(|| RwSignal::new(HashSet::new()), |e| e.seen_lsp_warnings),
            muted_lsp_warnings: env
                .map_or_else(|| RwSignal::new(BTreeSet::new()), |e| e.muted_lsp_warnings),
            review_capabilities: RwSignal::new(Arc::new(Vec::new())),
            review_preferences: RwSignal::new(Arc::new(Vec::new())),
            review_base_refs: RwSignal::new(HashMap::new()),
            review_groups: RwSignal::new(HashMap::new()),
            review_findings: RwSignal::new(HashMap::new()),
            review_launch_errors: RwSignal::new(HashMap::new()),
            review_dashboard_loading: RwSignal::new(HashSet::new()),
            review_launching: RwSignal::new(HashMap::new()),
            agent: env.map_or_else(|| RwSignal::new(AgentConfig::default()), |e| e.agent),
            work_approvals: env
                .map_or_else(|| RwSignal::new(Default::default()), |e| e.work_approvals),
            usage: env.map_or_else(|| RwSignal::new(Default::default()), |e| e.usage),
            host_checks: env.map_or_else(|| RwSignal::new(Vec::new()), |e| e.host_checks),
            update: RwSignal::new(crate::update::UpdateStatus::Current),
            hovered_item: RwSignal::new(None),
            hovered_row: RwSignal::new(None),
            stepped_to: RwSignal::new(None),
            item_filters: RwSignal::new(crate::items::ItemFilters::default()),
            renaming: RwSignal::new(None),
            confirm_delete: RwSignal::new(None),
            confirm_loss: RwSignal::new(None),
            start_work_confirm: RwSignal::new(None),
            new_work: crate::ui::new_work::NewWorkState::new(),
            added_repo: RwSignal::new(None),
            search_box: RwSignal::new(None),
            root: RwSignal::new(None),
            keyboard: RwSignal::new(None),
            focus_search: RwSignal::new(false),
            item_query: RwSignal::new(String::new()),
            pending_meta: RwSignal::new(None),
            status: RwSignal::new(Status::Refreshing),
            last_poll_problem: RwSignal::new(None),
            now: RwSignal::new(Timestamp::now()),
            sidebar_open: RwSignal::new(true),
            sidebar_slide: RwSignal::new(None),
            sidebar_slide_run: RwSignal::new(0),
            sidebar_width: RwSignal::new(crate::theme::SIDEBAR_WIDTH),
            sidebar_resizing: RwSignal::new(false),
            search_focused: RwSignal::new(false),
        }
    }

    /// Start a new window from what `data` has heard from the backend, the
    /// rows, the inbox and the agents, and with `settings`' way of showing
    /// them. The backend sends most of it once, at launch.
    pub fn seed_from(&self, data: &AppState, settings: &AppState) {
        fn copy<T: Clone + 'static>(to: RwSignal<T>, from: RwSignal<T>) {
            if to.id() != from.id() {
                to.set(from.get_untracked());
            }
        }
        Effect::batch(|| {
            copy(self.avatars, data.avatars);
            copy(self.avatar_generation, data.avatar_generation);
            copy(self.repos, data.repos);
            copy(self.repos_known, data.repos_known);
            copy(self.trusted_servers, data.trusted_servers);
            copy(self.github_hosts, data.github_hosts);
            copy(self.forges_known, data.forges_known);
            copy(self.forge_routes, data.forge_routes);
            copy(self.forges, data.forges);
            copy(self.settings_file, data.settings_file);
            copy(self.link, data.link);
            copy(self.host_checks, data.host_checks);
            copy(self.browse, data.browse);
            if self.browse_order.id() != data.browse_order.id() {
                let order = data.browse_order.with_untracked(|c| c.borrow().clone());
                self.browse_order
                    .with_untracked(|c| *c.borrow_mut() = order);
            }
            copy(self.browse_revision, data.browse_revision);
            copy(self.items, data.items);
            copy(self.notifications, data.notifications);
            copy(self.notifications_known, data.notifications_known);
            copy(self.done_notifications, data.done_notifications);
            copy(self.snoozed_notifications, data.snoozed_notifications);
            copy(self.participants, data.participants);
            copy(self.item_activity, data.item_activity);
            copy(self.notifications_polled, data.notifications_polled);
            copy(self.agent, data.agent);
            copy(self.work_approvals, data.work_approvals);
            copy(self.usage, data.usage);
            copy(self.update, data.update);
            copy(self.viewer, data.viewer);
            copy(self.agent_runs, data.agent_runs);
            copy(self.agent_run_events, data.agent_run_events);
            // A page on its way was asked for by the other window.
            if self.agent_run_events_pages.id() != data.agent_run_events_pages.id() {
                self.agent_run_events_pages
                    .set(data.agent_run_events_pages.with_untracked(|pages| {
                        pages
                            .iter()
                            .map(|(id, page)| {
                                (
                                    id.clone(),
                                    HistoryPage {
                                        loading: false,
                                        ..*page
                                    },
                                )
                            })
                            .collect()
                    }));
            }
            copy(self.item_runs, data.item_runs);
            copy(self.review_capabilities, data.review_capabilities);
            copy(self.review_preferences, data.review_preferences);
            copy(self.review_base_refs, data.review_base_refs);
            copy(self.review_groups, data.review_groups);
            copy(self.review_findings, data.review_findings);
            copy(self.status, data.status);
            copy(self.now, data.now);
            copy(self.new_work.prefix, data.new_work.prefix);
            copy(self.item_filters, settings.item_filters);
            copy(self.drawer_view, settings.drawer_view);
            copy(self.drawer_open, settings.drawer_open);
            copy(self.drawer_width, settings.drawer_width);
            copy(self.bottom_drawer_height, settings.bottom_drawer_height);
            copy(self.sidebar_open, settings.sidebar_open);
            copy(self.sidebar_width, settings.sidebar_width);
            if let (Some(to), Some(data), Some(settings)) = (
                self.review.get_untracked(),
                data.review.get_untracked(),
                settings.review.get_untracked(),
            ) {
                copy(to.approvals, data.approvals);
                copy(to.grants, data.grants);
                copy(to.run_changes, data.run_changes);
                copy(to.layout, settings.layout);
            }
        });
    }

    /// Track both broadcasts so a pasted URL is re-evaluated when the engine's
    /// configured authorities, mounts, or forge dialects arrive or change.
    pub fn configured_forge_hosts(&self) -> crate::reference::ForgeHosts {
        self.github_hosts.with(|legacy| {
            self.forges
                .with(|forges| crate::reference::ForgeHosts::configured(legacy, forges))
        })
    }

    /// Ask for a page of an item's runs for the Agents panel: the first, or
    /// the one after the oldest it has.
    pub fn load_item_runs(&self, backend: &crate::backend::Backend, item_id: &str, older: bool) {
        const PAGE: usize = 20;
        let before = older
            .then(|| {
                self.agent_runs.with_untracked(|runs| {
                    runs.iter()
                        .filter(|run| {
                            run.item_id.as_deref() == Some(item_id) && !run.status.is_active()
                        })
                        .filter_map(|run| run.ended_at.map(|ended_at| (ended_at, run.id.clone())))
                        .min()
                        .map(|(ended_at, id)| perch_core::RunHistoryCursor { ended_at, id })
                })
            })
            .flatten();
        self.item_runs.update(|all| {
            all.entry(item_id.to_string()).or_default().loading = true;
        });
        backend.load_item_runs(item_id, before, PAGE);
    }

    fn merge_item_runs(
        &self,
        item_id: String,
        runs: impl IntoIterator<Item = perch_core::RunSummary>,
        has_more: bool,
    ) {
        self.merge_agent_runs(runs);
        let page = HistoryPage {
            has_more,
            loading: false,
        };
        if self
            .item_runs
            .with_untracked(|all| all.get(&item_id) != Some(&page))
        {
            self.item_runs.update(|all| {
                all.insert(item_id, page);
            });
        }
    }

    /// Replace the summaries loaded at startup or by History pagination.
    /// Active records win by id; repeated pages are harmless.
    /// Every run there is to show, in place of what the window has: what
    /// startup and a resync send. A row's transcript, read when it was
    /// opened, stays.
    pub fn replace_agent_runs(&self, runs: impl IntoIterator<Item = perch_core::RunSummary>) {
        self.agent_runs.update(|current| {
            let replaced = runs
                .into_iter()
                .map(|run| {
                    let mut summary = AgentRunSummary::from_summary(&run);
                    if let Some(held) = current.iter().find(|held| held.id == summary.id) {
                        summary.steps = held.steps.clone();
                        summary.response = held.response.clone();
                        summary.response_truncated = held.response_truncated;
                    }
                    summary
                })
                .collect();
            *current = Arc::new(replaced);
        });
        self.agent_runs.with_untracked(|runs| {
            self.drop_unread_results(|target| {
                matches!(target, AgentTarget::Run(id) if !runs.iter().any(|r| r.id == *id && r.source_available))
            });
        });
    }

    /// Only a choice by the reader changes what the next visit opens on.
    pub fn remember_summary_tab(&self, item_id: &str, summary: bool) {
        if self
            .summary_items
            .with_untracked(|ids| ids.contains(item_id))
            == summary
        {
            return;
        }
        self.summary_items.update(|ids| {
            if summary {
                ids.insert(item_id.to_owned());
            } else {
                ids.remove(item_id);
            }
        });
        if let Ok(json) = self.summary_items.with_untracked(serde_json::to_string) {
            self.pending_meta
                .set(Some((crate::backend::SUMMARY_ITEMS_META_KEY.into(), json)));
        }
    }

    /// A kept setting, or `None` for one not kept, which goes back to its
    /// default: a resync says every key, and a window that held a value
    /// another client has since taken out has to drop it.
    fn take_meta(&self, key: &str, value: Option<String>) {
        match key {
            "media.generation" => {
                if self.avatar_generation.get_untracked() != value {
                    self.avatar_generation.set(value.clone());
                    self.avatars.update(|faces| faces.clear());
                }
                crate::review::images::media_generation(value);
            }
            "item_filters" => match value.as_deref().map(crate::items::ItemFilters::parse) {
                Some(Ok(f)) => self.item_filters.set(f),
                Some(Err(e)) => tracing::warn!(error = %e, "ignoring saved item filters"),
                None => self.item_filters.set(crate::items::ItemFilters::default()),
            },
            "review.layout" => {
                if let Some(review) = self.review.get_untracked() {
                    match value.as_deref() {
                        Some(value) => {
                            if let Some(layout) = crate::review::model::Layout::parse(value) {
                                review.layout.set(layout);
                            }
                        }
                        None => review.layout.set(crate::review::model::Layout::Stacked),
                    }
                }
            }
            "review.wrap" => {
                if let Some(review) = self.review.get_untracked() {
                    review
                        .wrap
                        .set(value.is_some_and(|value| value.trim() == "on"));
                }
            }
            crate::backend::SUMMARY_ITEMS_META_KEY => match value.as_deref() {
                Some(raw) => match serde_json::from_str(raw) {
                    Ok(items) => self.summary_items.set(items),
                    Err(e) => tracing::warn!(error = %e, "ignoring saved summary tabs"),
                },
                None => self.summary_items.set(BTreeSet::new()),
            },
            "drawer.view" => {
                let view = value
                    .as_deref()
                    .and_then(crate::ui::drawer::DrawerView::parse);
                if let Some(view) = view {
                    self.drawer_view.set(view);
                }
                self.drawer_open.set(view.is_some());
            }
            "drawer.width" => match value.map(|value| value.parse::<f64>()) {
                Some(Ok(width)) => self.drawer_width.set(width.clamp(
                    crate::theme::DRAWER_MIN_WIDTH,
                    crate::theme::DRAWER_MAX_WIDTH,
                )),
                Some(Err(e)) => tracing::warn!(error = %e, "ignoring saved drawer width"),
                None => self.drawer_width.set(crate::theme::DRAWER_WIDTH),
            },
            crate::backend::AGENT_MONITOR_HEIGHT_META_KEY => {
                match value.map(|value| value.parse::<f64>()) {
                    Some(Ok(height)) if height.is_finite() => {
                        self.bottom_drawer_height
                            .set(Some(height.max(crate::theme::BOTTOM_DRAWER_MIN_HEIGHT)));
                    }
                    Some(Ok(_)) => tracing::warn!("ignoring non-finite saved bottom drawer height"),
                    Some(Err(e)) => {
                        tracing::warn!(error = %e, "ignoring saved bottom drawer height")
                    }
                    None => self.bottom_drawer_height.set(None),
                }
            }
            crate::backend::MUTED_LSP_WARNINGS_META_KEY => match value.as_deref() {
                Some(raw) => match serde_json::from_str::<BTreeSet<String>>(raw) {
                    Ok(muted) => self.muted_lsp_warnings.set(muted),
                    Err(e) => tracing::warn!(error = %e, "ignoring saved muted LSP warnings"),
                },
                None => self.muted_lsp_warnings.set(BTreeSet::new()),
            },
            // The two arrive one after the other; whichever comes second
            // completes the pair. No login is nobody known.
            "viewer.login" => self.viewer.update(|v| match value {
                Some(login) => {
                    let avatar = v.as_ref().map(|(_, a)| a.clone()).unwrap_or_default();
                    *v = Some((login, avatar));
                }
                None => *v = None,
            }),
            "viewer.avatar_url" => self.viewer.update(|v| {
                if let Some((_, avatar)) = v.as_mut() {
                    *avatar = value.unwrap_or_default();
                } else if let Some(avatar) = value {
                    *v = Some((String::new(), avatar));
                }
            }),
            _ => {}
        }
    }

    pub fn merge_agent_runs(&self, runs: impl IntoIterator<Item = perch_core::RunSummary>) {
        self.agent_runs.update(|current| {
            let mut merged = current.as_ref().clone();
            for run in runs {
                let mut summary = AgentRunSummary::from_summary(&run);
                match merged.iter().position(|existing| existing.id == summary.id) {
                    Some(index) if merged[index].can_replace_with(&summary) => {
                        // List pages intentionally omit transcript fields. A
                        // refresh must not erase detail already hydrated for
                        // an open row, even when both projections carry the
                        // same event sequence.
                        summary.steps = merged[index].steps.clone();
                        summary.response = merged[index].response.clone();
                        summary.response_truncated = merged[index].response_truncated;
                        merged[index] = summary
                    }
                    Some(_) => {}
                    None => merged.push(summary),
                }
            }
            *current = Arc::new(merged);
        });
    }

    pub fn begin_review_dashboard_load(&self, item_id: &str) {
        self.review_dashboard_loading
            .update(|loading| _ = loading.insert(item_id.to_string()));
        self.review_launch_errors
            .update(|errors| _ = errors.remove(item_id));
    }

    pub fn begin_review_launch(&self, item_id: &str) {
        let newest = self
            .review_groups_for(item_id)
            .iter()
            .map(|summary| summary.group.number)
            .max()
            .unwrap_or(0);
        self.review_launching
            .update(|launching| _ = launching.insert(item_id.to_string(), newest));
        self.review_launch_errors
            .update(|errors| _ = errors.remove(item_id));
    }

    pub fn is_review_launching(&self, item_id: &str) -> bool {
        self.review_launching
            .with(|launching| launching.contains_key(item_id))
    }

    pub fn set_review_dashboard(
        &self,
        item_id: String,
        capabilities: Vec<perch_agent::ReviewCapability>,
        preferences: Vec<perch_core::ReviewPreference>,
        base_refs: Vec<String>,
        mut groups: Vec<crate::review::model::ReviewGroupSummary>,
        findings: Vec<crate::review::model::ReviewFindingSummary>,
    ) {
        groups.sort_by_key(|summary| std::cmp::Reverse(summary.group.number));
        self.review_capabilities.set(Arc::new(capabilities));
        self.review_preferences.set(Arc::new(preferences));
        self.review_base_refs
            .update(|all| _ = all.insert(item_id.clone(), Arc::new(base_refs)));
        self.review_groups
            .update(|all| _ = all.insert(item_id.clone(), Arc::new(groups)));
        self.review_findings
            .update(|all| _ = all.insert(item_id.clone(), Arc::new(findings)));
        self.review_dashboard_loading
            .update(|loading| _ = loading.remove(&item_id));
        self.review_launch_errors
            .update(|errors| _ = errors.remove(&item_id));
    }

    pub fn update_review_group(
        &self,
        item_id: String,
        summary: crate::review::model::ReviewGroupSummary,
    ) {
        // An older group's news does not mean the new one has arrived.
        if self.review_launching.with_untracked(|launching| {
            launching
                .get(&item_id)
                .is_some_and(|newest| summary.group.number > *newest)
        }) {
            self.review_launching
                .update(|launching| _ = launching.remove(&item_id));
        }
        self.review_groups.update(|all| {
            let mut groups = all
                .get(&item_id)
                .map(|groups| groups.as_ref().clone())
                .unwrap_or_default();
            match groups
                .iter()
                .position(|existing| existing.group.id == summary.group.id)
            {
                Some(index) => groups[index] = summary,
                None => groups.push(summary),
            }
            groups.sort_by_key(|summary| std::cmp::Reverse(summary.group.number));
            all.insert(item_id, Arc::new(groups));
        });
    }

    pub fn fail_review_launch(&self, item_id: String, message: String) {
        self.review_launching
            .update(|launching| _ = launching.remove(&item_id));
        self.review_dashboard_loading
            .update(|loading| _ = loading.remove(&item_id));
        self.review_launch_errors
            .update(|errors| _ = errors.insert(item_id, message));
    }

    pub fn review_groups_for(
        &self,
        item_id: &str,
    ) -> Arc<Vec<crate::review::model::ReviewGroupSummary>> {
        self.review_groups
            .with(|all| all.get(item_id).cloned())
            .unwrap_or_else(|| Arc::new(Vec::new()))
    }

    pub fn review_findings_for(
        &self,
        item_id: &str,
    ) -> Arc<Vec<crate::review::model::ReviewFindingSummary>> {
        self.review_findings
            .with(|all| all.get(item_id).cloned())
            .unwrap_or_else(|| Arc::new(Vec::new()))
    }

    pub fn review_finding_for_thread(
        &self,
        item_id: &str,
        thread_id: &str,
    ) -> Option<crate::review::model::ReviewFindingSummary> {
        self.review_findings_for(item_id)
            .iter()
            .find(|summary| summary.finding.thread_id == thread_id)
            .cloned()
    }

    pub fn update_review_finding(
        &self,
        item_id: String,
        summary: crate::review::model::ReviewFindingSummary,
    ) {
        self.review_findings.update(|all| {
            let mut findings = all
                .get(&item_id)
                .map(|findings| findings.as_ref().clone())
                .unwrap_or_default();
            match findings
                .iter()
                .position(|existing| existing.finding.id == summary.finding.id)
            {
                Some(index) => findings[index] = summary,
                None => findings.push(summary),
            }
            findings.sort_by_key(|summary| std::cmp::Reverse(summary.finding.updated_at));
            all.insert(item_id, Arc::new(findings));
        });
    }

    pub fn review_base_refs_for(&self, item_id: &str) -> Arc<Vec<String>> {
        self.review_base_refs
            .with(|all| all.get(item_id).cloned())
            .unwrap_or_else(|| Arc::new(Vec::new()))
    }

    /// Apply one authoritative record after an event was persisted.
    /// Returns `true` when the record replaced or inserted a run entry.
    pub fn update_agent_run(&self, run: &perch_core::RunRecord) -> bool {
        let summary = AgentRunSummary::from_record(run);
        // Where it goes and whether it just finished, or nothing for an
        // older snapshot or the same one again.
        let found = self.agent_runs.with_untracked(|runs| {
            let Some(index) = runs.iter().position(|existing| existing.id == summary.id) else {
                return Some((None, false));
            };
            let previous = &runs[index];
            (previous.can_replace_with(&summary) && *previous != summary).then(|| {
                let completed_now = previous.status.is_active() && !summary.status.is_active();
                (Some(index), completed_now)
            })
        });
        let Some((index, completed_now)) = found else {
            return false;
        };
        let completed_id = completed_now.then(|| summary.id.clone());
        self.agent_runs.update(|current| {
            let all = Arc::make_mut(current);
            match index {
                Some(index) => all[index] = summary,
                None => all.push(summary),
            }
        });
        if let Some(id) = completed_id {
            self.show_agent_completion(id);
        }
        true
    }

    /// A new release ready says so once, and the footer keeps the restart
    /// on offer; a failed restart says why.
    fn apply_update(&self, status: crate::update::UpdateStatus) {
        use crate::update::UpdateStatus;
        let before = self.update.get_untracked();
        match &status {
            UpdateStatus::Ready { version, .. } if !matches!(&before, UpdateStatus::Ready { version: v, .. } if v == version) =>
            {
                self.notify(
                    format!(
                        "Perch {version} is ready. Restart from the drawer's footer to update."
                    ),
                    Tone::Success,
                );
            }
            UpdateStatus::Failed { error, .. } => self.notify(error.clone(), Tone::Error),
            _ => {}
        }
        self.update.set(status);
    }

    /// What Check for Updates… found, said in the window that asked.
    fn apply_update_checked(&self, found: crate::update::Checked) {
        use crate::update::{Checked, UpdateStatus};
        match found {
            Checked::Downloading { version } => {
                self.notify(format!("Downloading Perch {version}…"), Tone::Success)
            }
            Checked::Current => self.notify(
                format!(
                    "Perch {} is the latest version.",
                    crate::update::current_version()
                ),
                Tone::Success,
            ),
            Checked::Ready { version } => {
                self.notify(
                    format!(
                        "Perch {version} is ready. Restart from the drawer's footer to update."
                    ),
                    Tone::Success,
                );
                self.update.set(UpdateStatus::Ready { version });
            }
            Checked::NotARelease => self.notify(
                "This build of Perch isn't a release, so it can't update itself.",
                Tone::Warning,
            ),
            Checked::Failed(error) => {
                self.notify(format!("Couldn't check for updates: {error}"), Tone::Error)
            }
        }
    }

    /// Ask for a star on GitHub. The backend says to once.
    fn ask_for_star(&self) {
        self.drop_toasts(|kind| matches!(kind, ToastKind::Star));
        if self.repo_supports(
            &perch_engine::feedback::REPO_KEY,
            perch_forge::ForgeCapabilities::STARS,
        ) {
            self.show_toast(ToastKind::Star);
        }
    }

    /// The star the reader asked for was added, or couldn't be, in which
    /// case Perch's page opens for them to star it there.
    fn apply_starred(&self, added: bool) {
        if added {
            self.notify("Starred Perch on GitHub. Thank you!", Tone::Success);
        } else {
            crate::ui::widgets::open_in_browser(crate::feedback::REPO_URL);
        }
    }

    fn show_agent_completion(&self, run_id: String) {
        self.show_toast(ToastKind::AgentRun(run_id));
    }

    /// Put `text` up in the popup. It replaces any message still up or
    /// waiting, so a burst of complaints ends with the latest; an empty
    /// one only takes the old ones down.
    pub fn notify(&self, text: impl Into<String>, tone: Tone) {
        self.notify_with(text, tone, None);
    }

    /// [`Self::notify`], going to `open` when clicked. An error or a
    /// warning is kept for a bug report too.
    pub fn notify_with(&self, text: impl Into<String>, tone: Tone, open: Option<ToastOpen>) {
        let text = text.into();
        self.drop_toasts(|kind| matches!(kind, ToastKind::Message { .. }));
        if text.is_empty() {
            return;
        }
        if tone != Tone::Success {
            self.remember_problem(&text, tone);
        }
        self.show_toast(ToastKind::Message {
            text,
            tone,
            open,
            mute_key: None,
        });
    }

    /// Surface a language-server warning once per session unless muted,
    /// offering "Don't show again" on the toast.
    fn notify_lsp_warning(&self, text: String) {
        self.drop_toasts(|kind| matches!(kind, ToastKind::Message { .. }));
        if text.is_empty() {
            return;
        }
        self.remember_problem(&text, Tone::Warning);
        self.show_toast(ToastKind::Message {
            mute_key: Some(text.clone()),
            text,
            tone: Tone::Warning,
            open: None,
        });
    }

    /// Permanently mute an LSP warning, dismiss its toast, and return the
    /// serialized set to persist under `MUTED_LSP_WARNINGS_META_KEY`.
    pub fn mute_lsp_warning(&self, token: u64, key: &str) -> String {
        self.seen_lsp_warnings
            .update(|seen| _ = seen.insert(key.to_string()));
        let mut serialized = String::from("[]");
        self.muted_lsp_warnings.update(|muted| {
            muted.insert(key.to_string());
            if let Ok(json) = serde_json::to_string(muted) {
                serialized = json;
            }
        });
        self.dismiss_toast(token);
        serialized
    }

    /// Keep an error or warning for Send Feedback. Every window hears a
    /// poll's complaint and they share the list, so the same line again
    /// within a few seconds is the same problem.
    fn remember_problem(&self, text: &str, tone: Tone) {
        let at = Timestamp::now();
        let repeated = self.recent_problems.with_untracked(|problems| {
            problems
                .back()
                .is_some_and(|last| last.text == text && (at - last.at).get_seconds().abs() < 3)
        });
        if repeated {
            return;
        }
        self.recent_problems.update(|problems| {
            crate::feedback::remember_problem(
                problems,
                crate::feedback::Problem {
                    at,
                    text: text.to_string(),
                    tone,
                },
            )
        });
    }

    /// Something that could not be done, in the popup.
    pub fn complain(&self, text: impl Into<String>) {
        self.notify(text, Tone::Error);
    }

    /// The message up or waiting in the popup, if any.
    #[cfg(test)]
    pub fn notice(&self) -> Option<String> {
        self.toasts.with(|toasts| {
            toasts.iter().find_map(|toast| match &toast.kind {
                ToastKind::Message { text, .. } => Some(text.clone()),
                ToastKind::AgentRun(_) | ToastKind::Server(_) | ToastKind::Star => None,
            })
        })
    }

    fn show_toast(&self, kind: ToastKind) {
        let token = self.toast_token.get_untracked().wrapping_add(1);
        self.toast_token.set(token);
        // News goes in front of any offer waiting to be answered, behind
        // news already ahead of it, and the offer comes back once the news
        // has gone.
        let over_offer = if kind.waits() {
            None
        } else {
            self.toasts
                .with_untracked(|toasts| toasts.iter().position(|toast| toast.kind.waits()))
        };
        let mut front = false;
        self.toasts.update(|toasts| {
            let index = over_offer.unwrap_or(toasts.len());
            toasts.insert(index, Toast { kind, token });
            front = index == 0;
        });
        if front {
            self.schedule_toast_dismissal(token);
        }
    }

    /// Offer to install a language server, or to trust an item's code,
    /// unless the same offer is up already or, for one the reader didn't
    /// ask for, was closed this session. `asked` is a goto that couldn't
    /// be answered for want of the server, which offers it again whatever
    /// was closed.
    pub fn offer_server(&self, offer: ServerOffer, asked: bool) {
        if !asked
            && self
                .declined_offers
                .with_untracked(|d| d.contains(&offer.key))
        {
            return;
        }
        let shown = self.toasts.with_untracked(|toasts| {
            toasts.iter().any(|toast| match &toast.kind {
                ToastKind::Server(up) => up.key == offer.key,
                _ => false,
            })
        });
        if asked {
            self.declined_offers.update(|d| _ = d.remove(&offer.key));
            if shown {
                // The goto's line over the offer already up.
                self.toasts.update(|toasts| {
                    for toast in toasts.iter_mut() {
                        if let ToastKind::Server(up) = &mut toast.kind {
                            if up.key == offer.key {
                                up.text = offer.text.clone();
                                up.trust = offer.trust.clone();
                            }
                        }
                    }
                });
                return;
            }
        } else if shown {
            // A trust offer names every kind held so far, so one held
            // after it is up changes its line. Only a change is written:
            // Held comes again with every file of its language opened,
            // and each write rebuilds the toast. A goto's line ends with
            // the plain one, and is kept while the kinds are the same.
            if offer.trust.is_some() {
                let stale = self.toasts.with_untracked(|toasts| {
                    toasts.iter().any(|toast| {
                        matches!(
                            &toast.kind,
                            ToastKind::Server(up)
                                if up.key == offer.key && !up.text.ends_with(&offer.text)
                        )
                    })
                });
                if stale {
                    self.toasts.update(|toasts| {
                        for toast in toasts.iter_mut() {
                            if let ToastKind::Server(up) = &mut toast.kind {
                                if up.key == offer.key {
                                    up.text = offer.text.clone();
                                    up.trust = offer.trust.clone();
                                }
                            }
                        }
                    });
                }
            }
            return;
        }
        if offer.trust.is_some() {
            self.trust_everywhere.set(Vec::new());
        }
        self.show_toast(ToastKind::Server(offer));
    }

    /// Put `offer`'s line and ask on the trust offer up with its key, which
    /// named a server no longer held, and untick that server's box. No
    /// offer comes up for it: only one already up changes.
    fn narrow_trust_offer(&self, offer: ServerOffer) {
        let Some(ask) = offer.trust.clone() else {
            return;
        };
        let up = self.toasts.with_untracked(|toasts| {
            toasts.iter().any(|toast| {
                matches!(&toast.kind, ToastKind::Server(up) if up.key == offer.key && up.trust != offer.trust)
            })
        });
        if !up {
            return;
        }
        self.toasts.update(|toasts| {
            for toast in toasts.iter_mut() {
                if let ToastKind::Server(up) = &mut toast.kind {
                    if up.key == offer.key {
                        up.text = offer.text.clone();
                        up.trust = offer.trust.clone();
                    }
                }
            }
        });
        self.trust_everywhere
            .update(|ticked| ticked.retain(|kind| ask.kinds.contains(kind)));
    }

    /// Whether the reader trusts `kind` on everything in `repo`.
    pub fn trusts_everywhere(
        &self,
        repo: &perch_core::RepoKey,
        kind: perch_lsp::ServerKind,
    ) -> bool {
        self.trusted_servers
            .with_untracked(|trusted| trusted.iter().any(|(r, k)| *k == kind && r == repo))
    }

    /// The reader closed an offer: it stays closed for the session.
    pub fn decline_offer(&self, token: u64, key: &str) {
        self.declined_offers
            .update(|d| _ = d.insert(key.to_string()));
        self.dismiss_toast(token);
    }

    /// Take down the offers to install `kind`. An offer to trust is left:
    /// an install's news reaches every window, and has nothing to do with
    /// whose code is open.
    fn drop_offers(&self, kind: perch_lsp::ServerKind) {
        self.drop_toasts(|toast| {
            matches!(toast, ToastKind::Server(offer) if offer.kind == kind && offer.trust.is_none())
        });
    }

    /// Take down the offer to start `kind`: it has said something since,
    /// so the line the offer gave is out of date.
    fn drop_start_offers(&self, kind: perch_lsp::ServerKind) {
        self.drop_toasts(
            |toast| matches!(toast, ToastKind::Server(offer) if offer.kind == kind && offer.start),
        );
    }

    /// Take down the offers to trust an item's code, but `keep`'s: the
    /// item they were about is no longer the one open, or was just trusted.
    pub fn drop_trust_offers(&self, keep: Option<&str>) {
        self.drop_toasts(|toast| {
            matches!(
                toast,
                ToastKind::Server(ServerOffer { trust: Some(ask), .. })
                    if Some(ask.item_id.as_str()) != keep
            )
        });
    }

    /// Whether this state's window is still open. A closed window's
    /// signals are disposed, while copies of its state can still be held.
    pub fn is_live(&self) -> bool {
        self.toasts.try_with_untracked(|t| t.is_some())
    }

    pub fn current_toast(&self) -> Option<Toast> {
        self.toasts.with(|toasts| toasts.front().cloned())
    }

    pub fn dismiss_toast(&self, token: u64) {
        let mut next = None;
        // Before it leaves the queue, so its card is never off show
        // between the two writes.
        let shown = self.toasts.with_untracked(|toasts| toasts.front().cloned());
        if let Some(shown) = shown.filter(|toast| toast.token == token) {
            self.fade_toast(shown);
        }
        self.toasts.update(|toasts| {
            let Some(index) = toasts.iter().position(|toast| toast.token == token) else {
                return;
            };
            let was_front = index == 0;
            toasts.remove(index);
            if was_front {
                next = toasts.front().map(|toast| toast.token);
            }
        });
        if let Some(next) = next {
            self.schedule_toast_dismissal(next);
        }
    }

    /// Keep a toast that was up on show while its card fades out.
    fn fade_toast(&self, toast: Toast) {
        // One at a time: a toast dropped while another fades was never up.
        if TOAST_FADE.is_zero() || self.toast_leaving.with_untracked(Option::is_some) {
            return;
        }
        let token = toast.token;
        self.toast_leaving.set(Some(toast));
        let state = *self;
        floem::action::exec_after(TOAST_FADE, move |_| state.clear_faded_toast(token));
    }

    fn clear_faded_toast(&self, token: u64) {
        // The window or environment may have closed while the card faded.
        if self.toast_leaving.try_with_untracked(|leaving| {
            leaving.is_some_and(|l| l.as_ref().is_some_and(|l| l.token == token))
        }) {
            self.toast_leaving.set(None);
        }
    }

    /// Take down every toast `drop` picks, and start the clock on the one
    /// that comes to the front for it.
    fn drop_toasts(&self, drop: impl Fn(&ToastKind) -> bool) {
        if !self
            .toasts
            .with_untracked(|toasts| toasts.iter().any(|toast| drop(&toast.kind)))
        {
            return;
        }
        let front = |toasts: &VecDeque<Toast>| toasts.front().map(|toast| toast.token);
        let shown = self.toasts.with_untracked(|toasts| toasts.front().cloned());
        let before = shown.as_ref().map(|toast| toast.token);
        if let Some(shown) = shown.filter(|toast| drop(&toast.kind)) {
            self.fade_toast(shown);
        }
        self.toasts
            .update(|toasts| toasts.retain(|toast| !drop(&toast.kind)));
        let next = self.toasts.with_untracked(front);
        if let Some(next) = next.filter(|next| Some(*next) != before) {
            self.schedule_toast_dismissal(next);
        }
    }

    fn schedule_toast_dismissal(&self, token: u64) {
        let state = *self;
        // An offer waits for its answer.
        let offer = self.toasts.with_untracked(|toasts| {
            toasts
                .iter()
                .any(|toast| toast.token == token && toast.kind.waits())
        });
        if offer {
            return;
        }
        floem::action::exec_after(Duration::from_secs(8), move |_| state.expire_toast(token));
    }

    fn expire_toast(&self, token: u64) {
        // The window or environment may have closed in the meantime.
        if self.toasts.try_with_untracked(|toasts| {
            toasts.is_some_and(|t| t.front().is_some_and(|toast| toast.token == token))
        }) {
            self.dismiss_toast(token);
        }
    }

    pub fn set_agent_run_detail(
        &self,
        run: &perch_core::RunRecord,
        mut events: Vec<perch_core::comments::RunEventRecord>,
        has_more: bool,
    ) {
        self.update_agent_run(run);
        self.agent_run_events.update(|all| {
            let max_loaded = events.iter().map(|event| event.sequence).max();
            if let Some(live) = all.get(&run.id) {
                events.extend(
                    live.iter()
                        .filter(|event| max_loaded.is_none_or(|max| event.sequence > max))
                        .cloned(),
                );
            }
            events.sort_by_key(|event| event.sequence);
            all.insert(run.id.clone(), Arc::new(events));
        });
        let page = HistoryPage {
            has_more,
            loading: false,
        };
        self.agent_run_events_pages
            .update(|pages| _ = pages.insert(run.id.clone(), page));
        self.touch_agent_run_events(&run.id);
        self.prune_agent_run_events(Some(&run.id));
    }

    /// Record that `run_id`'s transcript was just inspected so LRU eviction
    /// retains the most recently used transcripts.
    pub(crate) fn touch_agent_run_events(&self, run_id: &str) {
        self.agent_run_events_retention.try_with_untracked(|cell| {
            if let Some(cell) = cell {
                let mut retention = cell.borrow_mut();
                retention.order.retain(|id| id != run_id);
                retention.order.push_back(run_id.to_string());
            }
        });
    }

    /// Pin `run_id`'s transcript while a detail view is mounted for it so
    /// another window cannot evict an open transcript.
    pub(crate) fn pin_agent_run_events(&self, run_id: &str) {
        self.agent_run_events_retention.try_with_untracked(|cell| {
            if let Some(cell) = cell {
                let mut retention = cell.borrow_mut();
                *retention.pinned.entry(run_id.to_string()).or_insert(0) += 1;
                retention.order.retain(|id| id != run_id);
                retention.order.push_back(run_id.to_string());
            }
        });
    }

    /// Release a mounted detail view's pin on `run_id`'s transcript.
    pub(crate) fn unpin_agent_run_events(&self, run_id: &str) {
        let mut released = false;
        self.agent_run_events_retention.try_with_untracked(|cell| {
            if let Some(cell) = cell {
                let mut retention = cell.borrow_mut();
                if let Some(count) = retention.pinned.get_mut(run_id) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        retention.pinned.remove(run_id);
                        released = true;
                    }
                }
            }
        });
        if released {
            self.prune_agent_run_events(None);
        }
    }

    fn open_agent_outputs(&self) -> HashSet<String> {
        let mut open: HashSet<String> = crate::windows::open_agent_outputs(*self)
            .into_iter()
            .collect();
        if let Some(id) = self
            .review
            .try_get_untracked()
            .flatten()
            .and_then(|review| review.agent_output())
        {
            open.insert(id);
        }
        open
    }

    /// Keep event transcripts for every active run, every currently open or
    /// mounted detail panel across windows, and the most recently inspected
    /// inactive runs, preventing unbounded memory growth after inspecting
    /// many long agent transcripts in one session.
    fn prune_agent_run_events(&self, keep_id: Option<&str>) {
        const MAX_INACTIVE_TRANSCRIPTS: usize = 4;
        let active: HashSet<String> = self.agent_runs.try_with_untracked(|runs| {
            runs.map(|runs| {
                runs.iter()
                    .filter(|r| r.status.is_active())
                    .map(|r| r.id.clone())
                    .collect()
            })
            .unwrap_or_default()
        });
        let open_outputs = self.open_agent_outputs();
        let evicted: Vec<String> = self.agent_run_events.try_with_untracked(|all| {
            let Some(all) = all else {
                return Vec::new();
            };
            self.agent_run_events_retention.try_with_untracked(|cell| {
                let Some(cell) = cell else {
                    return Vec::new();
                };
                let mut retention = cell.borrow_mut();
                retention.order.retain(|id| all.contains_key(id));
                let unpinned_inactive: HashSet<&str> = all
                    .keys()
                    .filter(|id| {
                        !active.contains(*id)
                            && !open_outputs.contains(*id)
                            && !retention.pinned.contains_key(*id)
                    })
                    .map(String::as_str)
                    .collect();
                if unpinned_inactive.len() <= MAX_INACTIVE_TRANSCRIPTS {
                    return Vec::new();
                }
                let drop_count = unpinned_inactive.len() - MAX_INACTIVE_TRANSCRIPTS;
                let tracked: HashSet<&str> = retention.order.iter().map(String::as_str).collect();
                // Any untracked key (e.g. seeded directly) is evicted first,
                // followed by least-recently-used tracked keys.
                let mut candidates: Vec<String> = unpinned_inactive
                    .iter()
                    .copied()
                    .filter(|id| Some(*id) != keep_id && !tracked.contains(*id))
                    .map(str::to_string)
                    .collect();
                candidates.sort();
                candidates.extend(
                    retention
                        .order
                        .iter()
                        .filter(|id| {
                            unpinned_inactive.contains(id.as_str()) && Some(id.as_str()) != keep_id
                        })
                        .cloned(),
                );
                let evicted: Vec<String> = candidates.into_iter().take(drop_count).collect();
                if !evicted.is_empty() {
                    let evicted_set: HashSet<&str> = evicted.iter().map(String::as_str).collect();
                    retention
                        .order
                        .retain(|id| !evicted_set.contains(id.as_str()));
                }
                evicted
            })
        });
        if !evicted.is_empty() {
            self.agent_run_events.update(|all| {
                for id in &evicted {
                    all.remove(id);
                }
            });
            self.agent_run_events_pages.update(|pages| {
                for id in &evicted {
                    pages.remove(id);
                }
            });
        }
    }

    pub fn merge_agent_run_events(
        &self,
        run_id: &str,
        events: Vec<perch_core::comments::RunEventRecord>,
        has_more: bool,
    ) {
        self.agent_run_events.update(|all| {
            let mut merged = all
                .get(run_id)
                .map(|events| events.as_ref().clone())
                .unwrap_or_default();
            for event in events {
                match merged
                    .iter()
                    .position(|existing| existing.sequence == event.sequence)
                {
                    Some(index) => merged[index] = event,
                    None => merged.push(event),
                }
            }
            merged.sort_by_key(|event| event.sequence);
            all.insert(run_id.to_string(), Arc::new(merged));
        });
        let page = HistoryPage {
            has_more,
            loading: false,
        };
        self.agent_run_events_pages
            .update(|pages| _ = pages.insert(run_id.to_string(), page));
        self.touch_agent_run_events(run_id);
        self.prune_agent_run_events(Some(run_id));
    }

    pub fn set_agent_run_events_loading(&self, run_id: &str) {
        self.agent_run_events_pages
            .update(|pages| pages.entry(run_id.to_string()).or_default().loading = true);
    }

    pub fn agent_run_events_page_state(&self, run_id: &str) -> HistoryPage {
        self.agent_run_events_pages
            .with(|pages| pages.get(run_id).copied().unwrap_or_default())
    }

    /// Keep an open run's detail live without retaining every transcript
    /// in the app signal: a run's events are here once its detail has been
    /// asked for, by opening its raw output. The same event already
    /// committed before AgentStep was published; its authoritative sequence
    /// comes from AgentRunUpdated.
    fn append_open_agent_event(&self, run_id: &str, event: &perch_agent::RunEvent) {
        let event = match event {
            perch_agent::RunEvent::Started { session_id, model } => perch_core::RunEvent::Started {
                session_id: session_id.clone(),
                model: Some(model.clone()),
            },
            perch_agent::RunEvent::Text(text) => perch_core::RunEvent::Text { text: text.clone() },
            perch_agent::RunEvent::Progress {
                text,
                before_tool_id,
            } => perch_core::RunEvent::Progress {
                text: text.clone(),
                before_tool_id: before_tool_id.clone(),
            },
            perch_agent::RunEvent::Steered(text) => {
                perch_core::RunEvent::SteerLanded { text: text.clone() }
            }
            perch_agent::RunEvent::ApprovalsChanged(Ok(approvals)) => {
                perch_core::RunEvent::ApprovalsChanged {
                    approvals: *approvals,
                }
            }
            perch_agent::RunEvent::ApprovalsChanged(Err(_)) => return,
            perch_agent::RunEvent::ToolCall {
                id,
                name,
                summary,
                parent_id,
            } => perch_core::RunEvent::ToolCall {
                id: id.clone(),
                name: name.clone(),
                summary: summary.clone(),
                parent_id: parent_id.clone(),
            },
            perch_agent::RunEvent::ToolResult { id, ok, summary } => {
                perch_core::RunEvent::ToolResult {
                    id: id.clone(),
                    ok: *ok,
                    summary: summary.clone(),
                }
            }
            perch_agent::RunEvent::Usage {
                input_tokens,
                output_tokens,
                cached_input_tokens,
            } => perch_core::RunEvent::Usage {
                usage: perch_core::RunUsage {
                    input_tokens: *input_tokens,
                    output_tokens: *output_tokens,
                    cached_input_tokens: *cached_input_tokens,
                },
                cost_usd: None,
                duration_ms: None,
            },
            perch_agent::RunEvent::PermissionDenied { tool, message } => {
                perch_core::RunEvent::PermissionDenied {
                    tool: tool.clone(),
                    message: message.clone(),
                }
            }
            perch_agent::RunEvent::Report { .. }
            | perch_agent::RunEvent::Approval { .. }
            | perch_agent::RunEvent::Finished { .. }
            | perch_agent::RunEvent::Failed { .. }
            | perch_agent::RunEvent::Stopped { .. } => return,
        };
        self.append_open_agent_record(run_id, event);
    }

    /// Record a live state or terminal transition in an open detail view,
    /// without overwriting any process event already recorded at that sequence.
    fn append_open_agent_status_change(
        &self,
        run: &perch_core::RunRecord,
        previous_status: Option<AgentRunStatus>,
    ) {
        let new_status = AgentRunStatus::parse(run.status.name());
        if !previous_status.is_some_and(|prev| prev != new_status) || run.last_event_sequence == 0 {
            return;
        }
        let already_recorded = self.agent_run_events.with_untracked(|all| {
            all.get(&run.id).is_some_and(|events| {
                let pos = events.partition_point(|e| e.sequence < run.last_event_sequence);
                events
                    .get(pos)
                    .is_some_and(|e| e.sequence == run.last_event_sequence)
            })
        });
        if already_recorded {
            return;
        }
        let event = match run.status {
            perch_core::RunStatus::Completed => perch_core::RunEvent::Completed {
                session_id: run.session_id.clone(),
                result: String::new(),
                cost_usd: run.cost_usd,
                duration_ms: run.duration_ms,
                usage: run.usage.clone(),
            },
            status if status.is_terminal() => perch_core::RunEvent::Terminated {
                status,
                reason: run
                    .terminal_reason
                    .unwrap_or(perch_core::TerminalReason::Other),
                message: run.error.clone().unwrap_or_default(),
            },
            status => perch_core::RunEvent::State { status },
        };
        self.append_open_agent_record(&run.id, event);
    }

    /// Add `event` to the open detail of run `run_id`, if it is open or
    /// currently loading, at the sequence its summary has reached.
    fn append_open_agent_record(&self, run_id: &str, event: perch_core::RunEvent) {
        let tracked = self
            .agent_run_events
            .with_untracked(|events| events.contains_key(run_id))
            || self
                .agent_run_events_pages
                .with_untracked(|pages| pages.get(run_id).is_some_and(|page| page.loading));
        if !tracked {
            return;
        }
        let Some(sequence) = self.agent_runs.with_untracked(|runs| {
            runs.iter()
                .find(|run| run.id == run_id)
                .map(|run| run.last_event_sequence)
        }) else {
            return;
        };
        if sequence == 0 {
            return;
        }
        let already_same = self.agent_run_events.with_untracked(|all| {
            all.get(run_id).is_some_and(|events| {
                let pos = events.partition_point(|e| e.sequence < sequence);
                events
                    .get(pos)
                    .is_some_and(|e| e.sequence == sequence && e.event == event)
            })
        });
        if already_same {
            return;
        }
        let record = perch_core::RunEventRecord {
            run_id: run_id.to_string(),
            sequence,
            event_id: format!("live-{sequence}"),
            occurred_at: Timestamp::now(),
            event,
            truncated: false,
        };
        self.agent_run_events.update(|all| {
            let entry = all
                .entry(run_id.to_string())
                .or_insert_with(|| Arc::new(Vec::new()));
            let events = Arc::make_mut(entry);
            match events.last() {
                Some(last) if last.sequence < sequence => {
                    events.push(record);
                }
                None => {
                    events.push(record);
                }
                Some(last) if last.sequence == sequence => {
                    *events.last_mut().unwrap() = record;
                }
                Some(_) => {
                    let pos = events.partition_point(|e| e.sequence < sequence);
                    if events.get(pos).is_some_and(|e| e.sequence == sequence) {
                        events[pos] = record;
                    } else {
                        events.insert(pos, record);
                    }
                }
            }
        });
    }

    pub fn agent_run(&self, id: &str) -> Option<AgentRunSummary> {
        self.agent_runs
            .with(|runs| runs.iter().find(|run| run.id == id).cloned())
    }

    pub fn read_agent_result(&self, target: &AgentTarget) {
        self.drop_unread_results(|result| result == target);
    }

    /// Forget results whose source was deleted, so the footer never
    /// points to an unread result the reader can no longer open.
    fn drop_unread_results(&self, drop: impl Fn(&AgentTarget) -> bool) {
        if self
            .unread_agent_results
            .with_untracked(|unread| unread.iter().any(&drop))
        {
            self.unread_agent_results
                .update(|unread| unread.retain(|result| !drop(result)));
        }
    }

    /// Remove summaries only when an authoritative owner snapshot proves
    /// their durable record was deleted. History pages remain additive.
    fn retain_agent_runs(&self, keep: impl Fn(&AgentRunSummary) -> bool) {
        let removed: HashSet<String> = self.agent_runs.with_untracked(|runs| {
            runs.iter()
                .filter(|run| !keep(run))
                .map(|run| run.id.clone())
                .collect()
        });
        if removed.is_empty() {
            return;
        }
        self.agent_runs
            .update(|current| Arc::make_mut(current).retain(&keep));
        self.agent_run_events
            .update(|events| events.retain(|run_id, _| !removed.contains(run_id)));
        self.agent_run_events_pages
            .update(|pages| pages.retain(|run_id, _| !removed.contains(run_id)));
        self.agent_run_events_retention.try_with_untracked(|cell| {
            if let Some(cell) = cell {
                cell.borrow_mut()
                    .order
                    .retain(|run_id| !removed.contains(run_id));
            }
        });
        self.drop_unread_results(
            |target| matches!(target, AgentTarget::Run(id) if removed.contains(id)),
        );
        self.drop_toasts(|kind| matches!(kind, ToastKind::AgentRun(id) if removed.contains(id)));
    }

    /// The right drawer belongs to an open item’s Code tab.
    pub fn drawer_available(&self) -> bool {
        self.review.get().is_some_and(|review| {
            review.is_open()
                && review.tab.get() == crate::review::model::ItemTab::Code
                && review.has_files()
        })
    }

    /// How much of the left drawer is in the window, from 0 to 1: where
    /// its slide has got to, or all or none of it at rest. Tracked.
    pub fn sidebar_shown(&self) -> f64 {
        let rest = if self.sidebar_open.get() { 1.0 } else { 0.0 };
        self.sidebar_slide.get().unwrap_or(rest)
    }

    /// The width the left drawer takes from the main pane now. Tracked.
    pub fn sidebar_shown_width(&self) -> f64 {
        match self.sidebar_shown() {
            shown if shown <= 0.0 => 0.0,
            shown => shown * self.sidebar_width.get(),
        }
    }

    /// Whether the left drawer is in the tree: open, or sliding. Tracked.
    pub fn sidebar_present(&self) -> bool {
        self.sidebar_open.get() || self.sidebar_slide.get().is_some()
    }

    /// Open or shut the left drawer, sliding it there.
    pub fn show_sidebar(&self, open: bool) {
        slide_to(
            self.sidebar_open,
            self.sidebar_slide,
            self.sidebar_slide_run,
            open,
        );
    }

    pub fn toggle_sidebar(&self) {
        self.show_sidebar(!self.sidebar_open.get_untracked());
    }

    pub fn drawer_shows(&self, view: crate::ui::drawer::DrawerView) -> bool {
        self.drawer_open.get() && self.drawer_view.get() == view && self.drawer_available()
    }

    /// Whether the drawer on the right is in the tree: showing, or
    /// sliding shut. Tracked.
    pub fn drawer_present(&self) -> bool {
        self.drawer_available() && (self.drawer_open.get() || self.drawer_slide.get().is_some())
    }

    /// How much of the drawer on the right is in the window, from 0 to 1:
    /// where its slide has got to, or all or none of it at rest. Tracked.
    pub fn drawer_slid(&self) -> f64 {
        let rest = if self.drawer_open.get() { 1.0 } else { 0.0 };
        self.drawer_slide.get().unwrap_or(rest).clamp(0.0, 1.0)
    }

    /// Opening or closing animates the drawer. Switching tabs hides it immediately.
    pub fn show_drawer(&self, open: bool) {
        slide_to(
            self.drawer_open,
            self.drawer_slide,
            self.drawer_slide_run,
            open,
        );
    }

    /// Items with AI work in progress. A review can be preparing or
    /// reconciling findings even when none of its reviewers are running.
    pub(crate) fn active_agent_items(&self) -> HashSet<String> {
        let mut active: HashSet<_> = self.agent_runs.with(|runs| {
            runs.iter()
                .filter(|run| run.status.is_active())
                .filter_map(|run| run.item_id.clone())
                .collect()
        });
        self.review_launching
            .with(|launching| active.extend(launching.keys().cloned()));
        self.review_groups.with(|all| {
            for (id, groups) in all {
                if groups.iter().any(|g| g.group.status.is_active()) {
                    active.insert(id.clone());
                }
            }
        });
        self.description_rewrites.with(|rewrites| {
            for (id, rewrite) in rewrites {
                if matches!(rewrite, crate::backend::DescriptionRewrite::Running { .. }) {
                    active.insert(id.clone());
                }
            }
        });
        active
    }

    /// Open a run's item on Conversation, and bring the run into view once
    /// the item's threads have landed: see `ui::agents::reveal`.
    pub fn begin_agent_run_navigation(
        &self,
        item_id: String,
        reveal: AgentTarget,
        navigation_id: u64,
    ) -> u64 {
        let token = self.begin_agent_navigation_to(item_id, None, navigation_id);
        self.pending_agent_navigation.update(|pending| {
            if let Some(pending) = pending {
                pending.reveal = Some(reveal);
            }
        });
        token
    }

    pub fn begin_agent_review_navigation(
        &self,
        review: crate::review::model::ReviewState,
        item_id: String,
        review_attempt_id: String,
        navigation_id: u64,
    ) -> u64 {
        review.begin_historical_review_rollback(self.expected_navigation_id.get_untracked());
        self.begin_agent_navigation_to(item_id, Some(review_attempt_id), navigation_id)
    }

    fn begin_agent_navigation_to(
        &self,
        item_id: String,
        review_attempt_id: Option<String>,
        navigation_id: u64,
    ) -> u64 {
        let token = self.agent_navigation_token.get_untracked().wrapping_add(1);
        self.agent_navigation_token.set(token);
        self.expected_navigation_id.set(Some(navigation_id));
        self.drop_trust_offers(Some(&item_id));
        self.open_expectation
            .set(OpenExpectation::Item(item_id.clone()));
        self.open_item.set(Some(item_id.clone()));
        self.agent_archived_owner.set(
            self.item(&item_id)
                .filter(perch_core::Item::is_archived)
                .map(|_| item_id.clone()),
        );
        self.pending_agent_navigation
            .set(Some(PendingAgentNavigation {
                token,
                navigation_id,
                item_id,
                review_attempt_id,
                reveal: None,
            }));
        token
    }

    /// A file's answer for a view since left is dropped. Its path may
    /// still be loading under the view now open, waiting on an answer
    /// that is not coming, so the drop is said.
    fn drop_file_answer(
        &self,
        review: crate::review::model::ReviewState,
        path: &str,
        navigation_id: u64,
        scope_gen: u64,
    ) {
        tracing::info!(
            path,
            navigation_id,
            expected = ?self.expected_navigation_id.get_untracked(),
            scope_gen,
            current_gen = ?review.scope_gen.get_untracked(),
            still_loading = review.loading.with_untracked(|l| l.contains(path)),
            "file answer for a view since left; dropped"
        );
    }

    pub(crate) fn accepts_navigation(&self, navigation_id: u64) -> bool {
        self.expected_navigation_id.get_untracked() == Some(navigation_id)
    }

    fn accepts_open_item(&self, navigation_id: u64, item_id: &str) -> bool {
        self.accepts_navigation(navigation_id)
            && self
                .open_expectation
                .with_untracked(|expected| match expected {
                    OpenExpectation::Any => true,
                    OpenExpectation::Item(expected) => expected == item_id,
                    OpenExpectation::Closed => false,
                })
    }

    /// Fold one backend event into the sidebar or the review view.
    pub fn apply_with_review(&self, event: Event, review: crate::review::model::ReviewState) {
        Effect::batch(|| self.apply_with_review_inner(event, review));
    }

    fn apply_with_review_inner(&self, event: Event, review: crate::review::model::ReviewState) {
        use crate::review::model::{ItemTab, Phase, Preparing};

        match event {
            Event::ReviewProgress {
                navigation_id,
                message,
                percent,
            } => {
                if !self.accepts_navigation(navigation_id) {
                    return;
                }
                // A kept page is showing while its item opens behind it.
                if review.refreshing.get_untracked() {
                    return;
                }
                // A pull request already showing: the progress is its
                // files', in Code, and the conversation stays up.
                if review.files_pending.with_untracked(Option::is_some) {
                    review
                        .files_pending
                        .set(Some(Preparing::Working { message, percent }));
                    return;
                }
                review
                    .preparing
                    .set(Preparing::Working { message, percent });
                review.set_phase(Phase::Preparing);
            }
            // The phase goes last, after every field the view will read.
            Event::ReviewReady {
                navigation_id,
                scope_gen,
                item,
                pull_request,
                scope,
                files,
                tree,
                stale_head,
                offline,
                shown_early,
            } => {
                if let Some(pull_request) = pull_request.as_deref() {
                    self.reconcile_browse_with_pull_request(pull_request, false);
                }
                if !self.accepts_open_item(navigation_id, &item.id) {
                    tracing::debug!(item = %item.id, "ignored a stale item-open result");
                    return;
                }
                // The files of a pull request that is already showing. The
                // header, the conversation and the pane are left as they
                // are; what came with the checkout is filled in.
                if shown_early && review.is_item(&item.id) {
                    review.scope_gen.set(Some(scope_gen));
                    review.scope.set(scope);
                    review.set_changed_files(files);
                    review.tree.set(tree);
                    if let Some(checkout) = item.checkout.as_ref() {
                        if review.head_moved.with_untracked(|head| {
                            head.as_deref() == Some(checkout.head_sha.as_str())
                        }) {
                            review.head_moved.set(None);
                        }
                    }
                    review.item.set(Some(item));
                    review.stale_head.set(stale_head);
                    review.pull_request.set(pull_request);
                    let mut paths = review
                        .files_reload
                        .try_update(std::mem::take)
                        .unwrap_or_default();
                    // A thread card on Conversation may have asked for its
                    // file meanwhile, of the checkout that was not there
                    // yet. That answer is for no generation the window
                    // knows and is dropped, and the path, still loading,
                    // would never be asked for again: a tab opened on it
                    // would say it is opening for good.
                    let mut asked: Vec<String> = review.loading.with_untracked(|l| {
                        l.iter().filter(|p| !paths.contains(p)).cloned().collect()
                    });
                    asked.sort();
                    paths.extend(asked);
                    if !paths.is_empty() {
                        self.reload.update(|reload| reload.extend(paths));
                    }
                    // Last, after every field the editor reads as it is
                    // built in place of the progress.
                    review.files_pending.set(None);
                    review.checkout_ready(navigation_id);
                    return;
                }
                // The item's pane comes back unless it is the one open
                // already, whose pane is still on screen.
                let fresh = !review.is_item(&item.id);
                if fresh {
                    self.reset_drawer_to_files();
                }
                review.prepare_ready_for(&item.id);
                // Whatever began this open, an offer about another item
                // goes with it.
                self.drop_trust_offers(Some(item.id.as_str()));
                self.open_expectation
                    .set(OpenExpectation::Item(item.id.clone()));
                review.preparing.set(Preparing::Idle);
                review.scope_gen.set(Some(scope_gen));
                // A normal item open restores the live checkout after a
                // retained review snapshot was being inspected.
                review.clear_historical_review();
                let findings = self.review_findings_for(&item.id);
                review.settle_findings(&findings);
                review.scope.set(scope);
                review.set_changed_files(files);
                review.tree.set(tree);
                self.open_item.set(Some(item.id.clone()));
                let overview_loading = pull_request.is_some() && !offline;
                review.item.set(Some(item));
                review.stale_head.set(stale_head);
                review.offline.set(offline);
                review.upstream_changed.set(false);
                review.head_moved.set(None);
                review.pull_request.set(pull_request);
                review.pull_request_overview_loading.set(overview_loading);
                review.issue.set(None);
                review.issue_comments.set(Arc::new(Vec::new()));
                review.issue_events.set(Arc::new(Vec::new()));
                // The threads follow on their own event; whatever is here
                // is the last item's, unless this one was showing.
                if fresh {
                    review.comment_threads.set(Arc::new(Vec::new()));
                    review.threads_ready.set(false);
                }
                if fresh {
                    let paths = review.restore_pane();
                    if !paths.is_empty() {
                        self.reload.update(|reload| reload.extend(paths));
                    }
                } else {
                    let paths = review.reload_all();
                    if !paths.is_empty() {
                        self.reload.update(|reload| reload.extend(paths));
                    }
                }
                review.ready.set(true);
                review.set_phase(Phase::Ready);
                review.checkout_ready(navigation_id);
                // Start work's branch opens with the issue in its composer,
                // for the reader to send or edit.
                let draft = self.start_work_draft.with_untracked(|d| {
                    d.as_ref()
                        .filter(|(id, _)| *id == navigation_id)
                        .map(|(_, text)| text.clone())
                });
                if let Some(draft) = draft {
                    self.start_work_draft.set(None);
                    if review.composer.with_untracked(Option::is_none) {
                        review.open_composer(
                            None,
                            None,
                            draft,
                            crate::review::threads::defaults(*self),
                        );
                    }
                }
            }
            // A pull request whose checkout is still being made: shown as an
            // item with no files yet, Code saying how the checkout is going.
            Event::PullRequestReady {
                navigation_id,
                item,
                pull_request,
            } => {
                self.reconcile_browse_with_pull_request(&pull_request, false);
                if !self.accepts_open_item(navigation_id, &item.id) {
                    tracing::debug!(item = %item.id, "ignored a stale pull-request-open result");
                    return;
                }
                let fresh = !review.is_item(&item.id);
                if fresh {
                    self.reset_drawer_to_files();
                }
                review.prepare_ready_for(&item.id);
                self.drop_trust_offers(Some(item.id.as_str()));
                self.open_expectation
                    .set(OpenExpectation::Item(item.id.clone()));
                let message = review.preparing.with_untracked(|p| match p {
                    Preparing::Working { message, .. } => message.clone(),
                    _ => String::new(),
                });
                review.preparing.set(Preparing::Idle);
                review.files_pending.set(Some(Preparing::Working {
                    message,
                    percent: None,
                }));
                review.clear_historical_review();
                let findings = self.review_findings_for(&item.id);
                review.settle_findings(&findings);
                review.set_changed_files(Arc::new(Vec::new()));
                review.tree.set(Arc::new(Vec::new()));
                self.open_item.set(Some(item.id.clone()));
                review.item.set(Some(item));
                review.stale_head.set(None);
                review.offline.set(false);
                review.upstream_changed.set(false);
                review.head_moved.set(None);
                review
                    .pull_request_overview_loading
                    .set(pull_request.is_open());
                review.pull_request.set(Some(pull_request));
                review.issue.set(None);
                review.issue_comments.set(Arc::new(Vec::new()));
                review.issue_events.set(Arc::new(Vec::new()));
                if fresh {
                    review.comment_threads.set(Arc::new(Vec::new()));
                    review.threads_ready.set(false);
                }
                // The tabs open last time come back now, and load once
                // there is a checkout to load them from. Those of the item
                // already showing were read from a checkout that is being
                // made anew, so they are asked for again then too.
                if fresh {
                    review.files_reload.set(review.restore_pane());
                } else {
                    review.files_reload.set(review.reload_all());
                }
                review.ready.set(true);
                review.set_phase(Phase::Ready);
            }
            Event::IssueReady {
                navigation_id,
                scope_gen,
                item,
                issue,
                comments,
                events,
                offline,
                fetched_at,
            } => {
                self.reconcile_browse_with_issue(&issue);
                if !self.accepts_open_item(navigation_id, &item.id) {
                    tracing::debug!(item = %item.id, "ignored a stale issue-open result");
                    return;
                }
                let fresh = !review.is_item(&item.id);
                if fresh {
                    self.reset_drawer_to_files();
                }
                review.prepare_ready_for(&item.id);
                self.drop_trust_offers(Some(item.id.as_str()));
                self.open_expectation
                    .set(OpenExpectation::Item(item.id.clone()));
                review.preparing.set(Preparing::Idle);
                review.scope_gen.set(Some(scope_gen));
                review.changed_files.set(Arc::new(Vec::new()));
                review.tree.set(Arc::new(Vec::new()));
                self.open_item.set(Some(item.id.clone()));
                review.clear_historical_review();
                review.item.set(Some(item));
                review.pull_request.set(None);
                review.stale_head.set(None);
                review.offline.set(offline);
                review.fetched_at.set(fetched_at);
                review.upstream_changed.set(false);
                review.head_moved.set(None);
                review.install_issue_reactions(&issue, &comments);
                if fresh {
                    review.issue_closable.set(None);
                    review.issue_reopenable.set(None);
                }
                review.issue.set(Some(issue));
                review.issue_comments.set(comments);
                review.issue_events.set(events);
                if fresh {
                    review.comment_threads.set(Arc::new(Vec::new()));
                    review.threads_ready.set(false);
                }
                // The tabs open last time come back now, and load once the
                // default branch they read is here.
                if fresh {
                    review.files_reload.set(review.restore_pane());
                }
                review.reconcile_composer_for_comments();
                review.ready.set(true);
                review.set_phase(Phase::Issue);
            }
            // The default branch an open issue's Code reads, as the issue
            // opens and each time it is fetched again.
            Event::IssueHome {
                navigation_id,
                item_id,
                home,
                tree,
            } => {
                if !self.accepts_open_item(navigation_id, &item_id)
                    || !review.is_item(&item_id)
                    || review.issue.with_untracked(Option::is_none)
                {
                    return;
                }
                let moved = review
                    .home
                    .with_untracked(|h| h.as_ref().map(|h| h.head_sha != home.head_sha));
                review.tree.set(tree);
                review.home_refreshing.set(false);
                review.home.set(Some(home));
                review.checkout_ready(navigation_id);
                let paths = match moved {
                    None => review
                        .files_reload
                        .try_update(std::mem::take)
                        .unwrap_or_default(),
                    Some(true) => review.reload_all(),
                    // A kept page's tabs that were never read.
                    Some(false) => review
                        .files_reload
                        .try_update(std::mem::take)
                        .unwrap_or_default(),
                };
                if !paths.is_empty() {
                    self.reload.update(|reload| reload.extend(paths));
                }
            }
            Event::CommentThreads {
                item_id,
                threads,
                review_group_id,
                review_request_id,
                test_threads,
            } => {
                let expected_historical = review.historical_review.with(|selected| {
                    selected.as_ref().and_then(|summary| {
                        review
                            .historical_review_request
                            .get_untracked()
                            .map(|request_id| (summary.group.id.clone(), request_id))
                    })
                });
                let matching_view = match (
                    expected_historical.as_ref(),
                    review_group_id.as_ref(),
                    review_request_id,
                ) {
                    (None, None, None) => true,
                    (
                        Some((expected_group, expected_request)),
                        Some(group_id),
                        Some(request_id),
                    ) => expected_group == group_id && *expected_request == request_id,
                    _ => false,
                };
                if !matching_view {
                    tracing::debug!(
                        item = %item_id,
                        group = ?review_group_id,
                        request = ?review_request_id,
                        "ignored comment threads for a stale review view"
                    );
                    return;
                }
                // Only the live view has every thread: a past review's
                // leaves out the ones that came after it, which may still
                // have runs.
                if expected_historical.is_none() {
                    let retained_threads: HashSet<_> =
                        threads.iter().map(|thread| thread.id.as_str()).collect();
                    self.retain_agent_runs(|run| {
                        run.item_id.as_deref() != Some(item_id.as_str())
                            || run
                                .thread_id
                                .as_deref()
                                .is_none_or(|thread_id| retained_threads.contains(thread_id))
                    });
                }
                let open = review.item.with(|i| i.as_ref().map(|i| i.id.clone()));
                if open.as_deref() == Some(item_id.as_str()) {
                    floem::reactive::Effect::batch(|| {
                        review.set_comment_threads(Arc::new(threads));
                        review.set_test_threads(Arc::new(test_threads));
                    });
                    review.threads_arrived();
                    if let Some(pending) = self.pending_agent_navigation.get().filter(|pending| {
                        pending.token == self.agent_navigation_token.get_untracked()
                            && self.expected_navigation_id.get_untracked()
                                == Some(pending.navigation_id)
                            && pending.item_id == item_id
                            && pending.review_attempt_id.is_none()
                    }) {
                        review.show_tab(ItemTab::Conversation);
                        match pending.reveal {
                            Some(AgentTarget::Run(id)) => review.pending_run_reveal.set(Some(id)),
                            Some(AgentTarget::Review(key)) => {
                                crate::ui::agents::open_review(review, key)
                            }
                            None => {}
                        }
                        self.pending_agent_navigation.set(None);
                    }
                }
            }
            Event::AgentStep {
                run_id,
                thread_id,
                event,
            } => {
                tracing::debug!(run_id, thread_id, ?event, "run event");
                self.append_open_agent_event(&run_id, &event);
                review.apply_run_event(&run_id, &event);
            }
            Event::AgentSteer { run_id, text } => {
                self.append_open_agent_record(
                    &run_id,
                    perch_core::RunEvent::Steer { text: text.clone() },
                );
                review.apply_steer(&run_id, &text);
            }
            Event::AgentRuns { runs, whole: false } => self.merge_agent_runs(runs),
            Event::AgentRuns { runs, whole: true } => self.replace_agent_runs(runs),
            Event::ItemRuns {
                item_id,
                runs,
                has_more,
            } => self.merge_item_runs(item_id, runs, has_more),
            Event::AgentRunUpdated { run } => {
                let previous_status = self.agent_runs.with_untracked(|runs| {
                    runs.iter()
                        .find(|existing| existing.id == run.id)
                        .map(|existing| existing.status)
                });
                review.apply_queue_activity(&run);
                review.apply_stopping(&run);
                if self.update_agent_run(&run) {
                    self.append_open_agent_status_change(&run, previous_status);
                }
            }
            Event::AgentRunDetail {
                run,
                events,
                has_more,
            } => self.set_agent_run_detail(&run, events, has_more),
            Event::AgentRunEvents {
                run_id,
                events,
                has_more,
            } => self.merge_agent_run_events(&run_id, events, has_more),
            Event::AgentReviewNavigationReady {
                item_id,
                attempt_id,
                request_id,
                owner_changed,
                summary,
            } => {
                let summary = *summary;
                self.update_review_group(item_id.clone(), summary.clone());
                let selected = self.pending_agent_navigation.get().is_some_and(|pending| {
                    pending.token == self.agent_navigation_token.get_untracked()
                        && pending.navigation_id == request_id
                        && self.accepts_navigation(request_id)
                        && pending.item_id == item_id
                        && pending.review_attempt_id.as_deref() == Some(attempt_id.as_str())
                });
                let newest_request = review
                    .historical_review_request
                    .get_untracked()
                    .is_none_or(|current| request_id >= current);
                if selected && newest_request && review.is_item(&item_id) {
                    if owner_changed {
                        // ReviewReady installed this owner's live context.
                        // It, not the item visible before Agents navigation,
                        // is the stable view retained when the snapshot fails.
                        review.clear_historical_review();
                    }
                    review.begin_historical_review(
                        owner_changed.then_some(request_id),
                        summary,
                        request_id,
                    );
                    self.pending_agent_navigation.set(None);
                }
            }
            Event::AgentReviewNavigationFailed {
                item_id,
                attempt_id,
                request_id,
                message,
            } => {
                let selected = self.pending_agent_navigation.get().is_some_and(|pending| {
                    pending.token == self.agent_navigation_token.get_untracked()
                        && pending.navigation_id == request_id
                        && pending.item_id == item_id
                        && pending.review_attempt_id.as_deref() == Some(attempt_id.as_str())
                        && self.accepts_navigation(request_id)
                });
                if selected {
                    if let Some(rollback) = review.rollback_historical_review() {
                        if let Some(navigation_id) = rollback.navigation_id {
                            self.expected_navigation_id.set(Some(navigation_id));
                        }
                    }
                    if let Some(owner) = review
                        .item
                        .with_untracked(|item| item.as_ref().map(|item| item.id.clone()))
                    {
                        self.open_expectation
                            .set(OpenExpectation::Item(owner.clone()));
                        self.open_item.set(Some(owner));
                    }
                    self.pending_agent_navigation.set(None);
                    review.preparing.set(Preparing::Idle);
                    if review.issue.with_untracked(Option::is_some) {
                        review.set_phase(Phase::Issue);
                    } else if review.ready.get_untracked() {
                        review.set_phase(Phase::Ready);
                    }
                    self.complain(message);
                }
            }
            Event::NavigationCancelled {
                item_id,
                navigation_id,
            } => {
                if self.accepts_open_item(navigation_id, &item_id) {
                    self.leave_review(review);
                }
            }
            Event::ItemArchived {
                item_id,
                cancelled_navigation_id,
            } => {
                review.forget_page(&item_id);
                let matches_item = review.is_item(&item_id)
                    || self
                        .open_item
                        .with_untracked(|open| open.as_deref() == Some(item_id.as_str()))
                    || self
                        .open_expectation
                        .with_untracked(|expected| matches!(expected, OpenExpectation::Any));
                if matches_item
                    && cancelled_navigation_id
                        .is_some_and(|navigation_id| self.accepts_navigation(navigation_id))
                {
                    self.leave_review(review);
                }
            }
            Event::ReviewDashboard {
                item_id,
                capabilities,
                preferences,
                base_refs,
                groups,
                findings,
            } => {
                self.set_review_dashboard(
                    item_id.clone(),
                    capabilities,
                    preferences,
                    base_refs,
                    groups,
                    findings.clone(),
                );
                // A past review shows every finding it had, whatever
                // has become of them since.
                if review.is_item(&item_id)
                    && review.historical_review.with_untracked(Option::is_none)
                {
                    review.settle_findings(&findings);
                }
            }
            Event::ReviewGroupUpdated { item_id, summary } => {
                self.update_review_group(item_id, *summary)
            }
            Event::ReviewFindingUpdated { item_id, summary } => {
                let summary = *summary;
                let was_open = self
                    .review_findings_for(&item_id)
                    .iter()
                    .find(|f| f.finding.id == summary.finding.id)
                    .is_none_or(|f| f.is_actionable());
                let settled = (was_open && !summary.is_actionable())
                    .then(|| summary.finding.thread_id.clone());
                self.update_review_finding(item_id.clone(), summary);
                if review.is_item(&item_id)
                    && review.historical_review.with_untracked(Option::is_none)
                {
                    let findings = self.review_findings_for(&item_id);
                    review.settle_findings(&findings);
                    if let Some(thread_id) = settled {
                        review.fold_settled(&thread_id);
                    }
                }
            }
            Event::ReviewLaunchFailed { item_id, message } => {
                self.fail_review_launch(item_id, message)
            }
            Event::HistoricalReviewReady {
                item_id,
                group_id,
                request_id,
                scope_gen,
                files,
                tree,
                findings,
            } => {
                let selected = review.historical_review.with(|selected| {
                    selected
                        .as_ref()
                        .is_some_and(|summary| summary.group.id == group_id)
                        && review.historical_review_request.get_untracked() == Some(request_id)
                        && self.accepts_navigation(request_id)
                });
                if review.is_item(&item_id) && selected {
                    review.scope_gen.set(Some(scope_gen));
                    review
                        .lsp_status
                        .set(crate::review::model::ServerStatuses::default());
                    // Historical membership is fixed by the selected
                    // group's observations, not by each finding's current
                    // disposition. Do not let today's dispositions hide or
                    // fold a finding that was present in this review.
                    review.settled_findings.set(HashSet::new());
                    review.finish_historical_review(findings);
                    // The backend has already switched its file context to
                    // this retained snapshot. Forget current-snapshot file
                    // buffers and let the normal reload queue ask for the
                    // historical versions of any open tabs.
                    let paths = review.change_scope(perch_git::Scope::Branch, files);
                    if !paths.is_empty() {
                        self.reload.update(|reload| reload.extend(paths));
                    }
                    review.tree.set(tree);
                    review.show_tab(ItemTab::Code);
                    review.checkout_ready(request_id);
                }
            }
            Event::HistoricalReviewFailed {
                item_id,
                group_id,
                request_id,
                message,
            } => {
                let selected = review.historical_review.with(|selected| {
                    selected.as_ref().is_some_and(|summary| {
                        summary.group.id == group_id
                            && (item_id.is_empty() || summary.group.item_id == item_id)
                            && review.historical_review_request.get_untracked() == Some(request_id)
                            && self.accepts_navigation(request_id)
                    })
                });
                if selected {
                    if let Some(rollback) = review.rollback_historical_review() {
                        if let Some(navigation_id) = rollback.navigation_id {
                            self.expected_navigation_id.set(Some(navigation_id));
                            let item_id = rollback
                                .review
                                .as_ref()
                                .map(|summary| summary.group.item_id.clone())
                                .or_else(|| (!item_id.is_empty()).then(|| item_id.clone()));
                            if let Some(item_id) = item_id {
                                self.open_expectation.set(OpenExpectation::Item(item_id));
                            }
                        }
                    }
                    self.complain(message);
                }
            }
            Event::Items(items) => {
                let retained_items: HashSet<_> =
                    items.iter().map(|item| item.id.as_str()).collect();
                self.retain_agent_runs(|run| {
                    run.item_id
                        .as_deref()
                        .is_none_or(|item_id| retained_items.contains(item_id))
                });
                self.review_groups.with_untracked(|all| {
                    self.drop_unread_results(|target| {
                        matches!(target, AgentTarget::Review(id) if all.iter().any(|(item, groups)| {
                            !retained_items.contains(item.as_str()) && groups.iter().any(|s| s.group.id == *id)
                        }))
                    });
                });
                review.forget_pages_where(|kept| {
                    items
                        .iter()
                        .find(|item| item.id == kept)
                        .is_some_and(perch_core::Item::is_archived)
                });
                // The open review can be archived from the sidebar, or by
                // the sweep, or deleted. Its files are gone, so the view
                // goes with them. Otherwise the header follows the row, so
                // a branch that gained a pull request fills in.
                //
                // A pull request shown before its checkout (`files_pending`)
                // may still be archived in the database until the checkout
                // finishes restoring it, or not yet written to the database
                // at all if never opened before. An item-list update arriving
                // in that window (such as the fresh PR snapshot fetched while
                // the worktree is being prepared, or a background poll) must
                // not close the conversation pane.
                if let Some(current) = review.item.get_untracked() {
                    let open = current.id.as_str();
                    let files_pending = review.files_pending.with_untracked(Option::is_some);
                    let was_listed = self
                        .items
                        .with_untracked(|all| all.iter().any(|item| item.id == open));
                    match items.iter().find(|i| i.id == open) {
                        Some(i)
                            if i.is_archived()
                                && !(files_pending && current.is_archived())
                                && self
                                    .agent_archived_owner
                                    .with_untracked(|owner| owner.as_deref() != Some(open)) =>
                        {
                            self.leave_review(review)
                        }
                        Some(i) => {
                            // The row's checkout is not the view's until the
                            // files it is waiting on arrive.
                            let next = if files_pending {
                                perch_core::Item {
                                    checkout: None,
                                    ..i.clone()
                                }
                            } else {
                                i.clone()
                            };
                            if review.item.with_untracked(|c| c.as_deref() != Some(&next)) {
                                review.item.set(Some(Arc::new(next)));
                            }
                            if !i.is_archived() {
                                self.agent_archived_owner.set(None);
                            }
                            // The snapshot, when it changed: a notification
                            // refetches it, and the header reads this.
                            if let Some(pr) = i.pull_request() {
                                let at_checkout = !files_pending
                                    && i.checkout
                                        .as_ref()
                                        .is_some_and(|checkout| checkout.head_sha == pr.head_sha);
                                let head_changed = review.pull_request.with_untracked(|p| {
                                    p.as_ref().is_some_and(|p| p.head_sha != pr.head_sha)
                                });
                                if at_checkout {
                                    review.head_moved.set(None);
                                    if head_changed {
                                        review.upstream_changed.set(false);
                                    }
                                } else if !files_pending && head_changed && !pr.head_sha.is_empty()
                                {
                                    review.head_moved.set(Some(pr.head_sha.clone()));
                                }
                                if review
                                    .pull_request
                                    .with_untracked(|p| p.as_deref() != Some(pr))
                                {
                                    review.pull_request.set(Some(Arc::new(pr.clone())));
                                }
                            }
                        }
                        None if files_pending && !was_listed => {}
                        None => self.leave_review(review),
                    }
                }
                self.apply(Event::Items(items));
            }
            Event::ItemsPolled(items) => {
                if self.holds_items(&items) {
                    self.reconcile_browse_with_items(&items);
                    self.pending_items.set(Some(items));
                } else {
                    self.apply_with_review(Event::Items(items), review);
                }
            }
            Event::OpenItemChanged { item_id } => {
                if review.is_item(&item_id) {
                    review.upstream_changed.set(true);
                }
            }
            Event::OpenItemRefreshed { item_id } => {
                if review.is_item(&item_id) {
                    review.item_refreshing.set(false);
                }
            }
            Event::ReviewFailed {
                navigation_id,
                message,
            } => {
                if !self.accepts_navigation(navigation_id) {
                    return;
                }
                // The checkout of a pull request already showing: Code says
                // why, and the conversation can still be read.
                if review.files_pending.with_untracked(Option::is_some) {
                    review
                        .files_pending
                        .set(Some(Preparing::Failed { message }));
                    return;
                }
                review.refreshing.set(false);
                review.preparing.set(Preparing::Failed { message });
                review.set_phase(Phase::Failed);
            }
            Event::LspStatus {
                navigation_id,
                kind,
                status,
            } => {
                if self.accepts_navigation(navigation_id) {
                    self.drop_start_offers(kind);
                    // Before the status, so what shows a name asks again as
                    // the status reaches it.
                    if status == perch_lsp::Status::Ready {
                        review.forget_missing_names();
                    }
                    // Said once as it starts: the backend tells a status
                    // only when it changes, and a server that failed to
                    // load its workspace would otherwise look ready.
                    if let perch_lsp::Status::Failed { .. } | perch_lsp::Status::Unhealthy { .. } =
                        &status
                    {
                        if review
                            .lsp_status
                            .with_untracked(|s| s.get(kind) != Some(&status))
                        {
                            self.complain(status.describe(kind));
                        }
                    }
                    if let perch_lsp::Status::Missing(missing) = &status {
                        self.offer_server(ServerOffer::missing(missing, None), false);
                    }
                    // One toast for the item, naming every kind held.
                    if status == perch_lsp::Status::Held {
                        if let Some(item) = review.item.get_untracked() {
                            let mut kinds = review.lsp_status.with_untracked(|s| s.held());
                            if !kinds.contains(&kind) {
                                kinds.push(kind);
                                kinds.sort();
                            }
                            self.offer_server(ServerOffer::held(&item, &kinds), false);
                        }
                    }
                    let ready = status == perch_lsp::Status::Ready;
                    let was_held = review
                        .lsp_status
                        .with_untracked(|s| s.get(kind) == Some(&perch_lsp::Status::Held));
                    let again = was_held && status == perch_lsp::Status::Held;
                    let released = was_held && !again;
                    // Held comes again with every file of its language
                    // opened. Written again, it would run all that reads
                    // the statuses for nothing.
                    if !again {
                        review.set_server_status(kind, status);
                    }
                    // The last one held has moved on, as after Trust and
                    // start in another window: the offer has nothing left
                    // to start. Only then: a status from another server,
                    // before this item's Held came, says nothing of it.
                    // One of several moved on, as after Always Trust for
                    // it alone, leaves the offer naming the rest.
                    if released {
                        let left = review.lsp_status.with_untracked(|s| s.held());
                        if left.is_empty() {
                            self.drop_trust_offers(None);
                        } else if let Some(item) = review.item.get_untracked() {
                            self.narrow_trust_offer(ServerOffer::held(&item, &left));
                        }
                    }
                    // After it, so the hover and the uses asked again are
                    // asked of a server that is ready.
                    if ready {
                        review.pending_ready.update(|kinds| kinds.push(kind));
                    }
                }
            }
            Event::LspInstalled { kind, install } => {
                // The open item's server was missing for want of this
                // install: start it now. One missing for another toolchain
                // stays missing.
                let wanted = review.lsp_status.with_untracked(|statuses| {
                    matches!(
                        statuses.get(kind),
                        Some(perch_lsp::Status::Missing(missing))
                            if missing.install.as_deref() == Some(&install)
                    )
                });
                if wanted {
                    review.set_server_status(kind, perch_lsp::Status::Starting);
                    review
                        .pending_server_starts
                        .update(|starts| starts.push(kind));
                }
                self.apply(Event::LspInstalled { kind, install });
            }
            Event::LspWarning {
                navigation_id,
                kind,
                message,
            } => {
                if self.accepts_navigation(navigation_id) {
                    let summary = perch_lsp::summary_line(&message);
                    let text = format!("{}: {summary}", kind.name());
                    let suppressed = self
                        .muted_lsp_warnings
                        .with_untracked(|muted| muted.contains(&text))
                        || self
                            .seen_lsp_warnings
                            .with_untracked(|seen| seen.contains(&text));
                    if !suppressed {
                        self.seen_lsp_warnings
                            .update(|seen| _ = seen.insert(text.clone()));
                        self.notify_lsp_warning(text);
                    }
                }
            }
            Event::LspHover { token, markdown } => {
                // Kept beside the symbol it answers, and only when it is the
                // answer to the ask still waiting: the pointer may have
                // moved to another symbol and asked about that since.
                review.hover.update(|hover| {
                    if let Some(h) = hover.as_mut().filter(|h| h.token == token) {
                        h.markdown = markdown;
                    }
                });
            }
            Event::LspDefinition { token, locations }
            | Event::LspTypeDefinition { token, locations }
            | Event::LspImplementation { token, locations } => {
                review.finish_goto(token, locations);
            }
            Event::LspDocumentHighlight { token, ranges } => {
                review.finish_highlights(token, ranges);
            }
            Event::LspDocumentSymbols { path, outline } => {
                if review.file(&path).is_none_or(|file| {
                    crate::review::sticky::file_lines_hash(&file) == outline.lines
                }) {
                    review.symbols.update(|symbols| {
                        symbols.insert(path, outline);
                    });
                }
            }
            Event::LspCallHierarchy {
                token,
                items,
                place,
            } => {
                review.finish_prepare_hierarchy(token, items, place);
            }
            Event::LspNames { token, answers } => {
                review.finish_names(token, answers);
            }
            Event::LspWorkspaceSymbols {
                navigation_id,
                token,
                symbols,
            } => {
                if self.accepts_navigation(navigation_id) {
                    review.go_to.finish_symbols(token, symbols);
                }
            }
            Event::LspCalls { token, calls } => {
                review.finish_calls(token, calls);
            }
            // A load for the last item, still on its way when the next one
            // opened, is nobody's now.
            Event::FileLoaded {
                navigation_id,
                scope_gen,
                item_id,
                path,
                file,
            } => {
                if self.accepts_navigation(navigation_id)
                    && review.is_item(&item_id)
                    && review.scope_gen.get_untracked() == Some(scope_gen)
                {
                    review.finish_load(&path, file);
                } else {
                    self.drop_file_answer(review, &path, navigation_id, scope_gen);
                }
            }
            Event::IssueComments {
                item_id,
                comments,
                events,
                body_reactions,
                fetched_at,
            } => {
                if review.is_item(&item_id) {
                    let body = review
                        .issue
                        .with_untracked(|i| {
                            i.as_ref().and_then(|i| i.target_key().map(str::to_owned))
                        })
                        .unwrap_or_default();
                    review.install_reactions(
                        std::iter::once((body.as_str(), &body_reactions)).chain(
                            comments
                                .iter()
                                .filter_map(|c| c.target_key().map(|k| (k, &c.reactions))),
                        ),
                    );
                    review.issue_comments.set(comments);
                    review.issue_events.set(events);
                    review.reconcile_composer_for_comments();
                    if let Some(at) = fetched_at {
                        review.fetched_at.set(Some(at));
                    }
                }
            }
            Event::MentionableUsers {
                item_id,
                query,
                users,
            } => {
                if review.is_item(&item_id) {
                    review.mentions.install(query, users);
                }
            }
            Event::IssueReferences {
                merge_requests,
                item_id,
                query,
                references,
            } => {
                if review.is_item(&item_id) {
                    review
                        .mentions
                        .install_references(merge_requests, query, references);
                }
            }
            Event::ReactionsUpdated {
                item_id,
                target,
                kind,
                reactions,
            } => {
                if review.is_item(&item_id) {
                    review.settle_reaction(target.as_str(), kind, reactions);
                }
            }
            // The complaint itself came as a notice.
            Event::ReactionFailed {
                item_id,
                target,
                kind,
                add,
            } => {
                if review.is_item(&item_id) {
                    review.revert_reaction(target.as_str(), kind, add);
                }
            }
            Event::ThreadResolveSettled { item_id, thread_id } => {
                if review.is_item(&item_id) {
                    review.settle_resolution(&thread_id);
                }
            }
            Event::FileFailed {
                navigation_id,
                scope_gen,
                item_id,
                path,
                message,
            } => {
                if self.accepts_navigation(navigation_id)
                    && review.is_item(&item_id)
                    && review.scope_gen.get_untracked() == Some(scope_gen)
                {
                    tracing::warn!(path, message, "could not open file");
                    review.fail_load(&path);
                } else {
                    self.drop_file_answer(review, &path, navigation_id, scope_gen);
                }
            }
            // A complaint may be about the send a sent question's card is
            // waiting on, whose thread is then not coming; the card's
            // rows go with it. The notice itself is the popup's.
            Event::Notice(message) => {
                review.drop_sent_placeholder();
                self.apply(Event::Notice(message));
            }
            // Everything about the open item that arrives after it is
            // ready. Each names its item, so a slow answer for the last
            // one opened cannot land on the next.
            Event::DiscussionReady {
                item_id,
                discussion,
                fetched_at,
            } => {
                if review.is_item(&item_id) {
                    review.install_reactions(discussion.reactions_by_id());
                    review
                        .discussion
                        .set(Some(review.with_submitted_reviews(discussion)));
                    review.reconcile_composer_for_comments();
                    if let Some(at) = fetched_at {
                        review.fetched_at.set(Some(at));
                    }
                }
            }
            Event::ChecksReady {
                item_id,
                repo,
                number,
                head_sha,
                status_generation,
                checks,
            } => {
                let is_current_subject = review.pull_request.with(|pull| {
                    pull.as_ref().is_some_and(|pull| {
                        pull.repo == repo && pull.number == number && pull.head_sha == head_sha
                    })
                });
                let is_current_generation =
                    status_generation >= review.pull_request_status_generation.get_untracked();
                if review.is_item(&item_id) && is_current_subject && is_current_generation {
                    review.pull_request_status_generation.set(status_generation);
                    review.checks.set(Some(checks));
                }
            }
            Event::PullRequestOverviewLoading {
                item_id,
                repo,
                number,
                head_sha,
                status_generation,
            } => {
                let is_current_subject = review.pull_request.with(|pull| {
                    pull.as_ref().is_some_and(|pull| {
                        pull.repo == repo && pull.number == number && pull.head_sha == head_sha
                    })
                });
                let is_current_generation =
                    status_generation >= review.pull_request_status_generation.get_untracked();
                if review.is_item(&item_id) && is_current_subject && is_current_generation {
                    review.pull_request_status_generation.set(status_generation);
                    // Reading before the overview goes: nothing here is
                    // batched, so the other way round there is a moment
                    // with no overview and nothing being read, in which
                    // what is kept while reading (the bar's Merge, the
                    // summary's status glyphs) lets go and its popover shuts.
                    review.pull_request_overview_loading.set(true);
                    review.pull_request_overview.set(None);
                    review.pull_request_overview_error.set(None);
                }
            }
            Event::PullRequestOverviewReady {
                item_id,
                repo,
                number,
                status_generation,
                overview,
            } => {
                let is_current_subject = review.pull_request.with(|pull| {
                    pull.as_ref().is_some_and(|pull| {
                        pull.repo == repo
                            && pull.number == number
                            && pull.head_sha == overview.head_sha
                    })
                });
                let is_current_generation =
                    status_generation >= review.pull_request_status_generation.get_untracked();
                if review.is_item(&item_id) && is_current_subject && is_current_generation {
                    review.pull_request_status_generation.set(status_generation);
                    review.pull_request_overview.set(Some(overview));
                    review.pull_request_overview_loading.set(false);
                    review.pull_request_overview_error.set(None);
                }
            }
            Event::PullRequestOverviewFailed {
                item_id,
                repo,
                number,
                head_sha,
                status_generation,
                message,
                moved_to,
            } => {
                let is_current_subject = review.pull_request.with(|pull| {
                    pull.as_ref().is_some_and(|pull| {
                        pull.repo == repo && pull.number == number && pull.head_sha == head_sha
                    })
                });
                let is_current_generation =
                    status_generation >= review.pull_request_status_generation.get_untracked();
                if review.is_item(&item_id) && is_current_subject && is_current_generation {
                    review.pull_request_status_generation.set(status_generation);
                    review.pull_request_overview.set(None);
                    review.pull_request_overview_loading.set(false);
                    review.pull_request_overview_error.set(Some(message));
                    if moved_to.is_some() {
                        review.head_moved.set(moved_to);
                    }
                }
            }
            Event::PullRequestUpdated {
                item_id,
                item,
                pull_request,
                merge_attempt_id,
            } => {
                self.reconcile_browse_with_pull_request(&pull_request, true);
                if review.is_item(&item_id) {
                    let files_pending = review.files_pending.with_untracked(Option::is_some);
                    // The row's checkout is not the view's until the files
                    // it is waiting on arrive.
                    let item = if files_pending {
                        Arc::new(perch_core::Item {
                            checkout: None,
                            ..(*item).clone()
                        })
                    } else {
                        item
                    };
                    let at_checkout = item
                        .checkout
                        .as_ref()
                        .is_some_and(|checkout| checkout.head_sha == pull_request.head_sha);
                    let moved = review.pull_request.with_untracked(|pull| {
                        pull.as_ref()
                            .is_some_and(|pull| pull.head_sha != pull_request.head_sha)
                    });
                    if at_checkout {
                        review.head_moved.set(None);
                        if moved {
                            review.upstream_changed.set(false);
                        }
                    } else if !files_pending && moved && !pull_request.head_sha.is_empty() {
                        review.head_moved.set(Some(pull_request.head_sha.clone()));
                    }
                    review.item.set(Some(item));
                    review.pull_request.set(Some(pull_request.clone()));
                    review.checks.set(None);
                    if let Some(attempt_id) = merge_attempt_id {
                        let is_current_attempt = review
                            .merge_attempt_id
                            .get_untracked()
                            .is_none_or(|current| attempt_id >= current);
                        if is_current_attempt {
                            review.merge_attempt_id.set(Some(attempt_id));
                            review.merge_pending.set(false);
                            review.merge_error.set(None);
                        }
                    }
                    // A REST snapshot can arrive because rules, permissions,
                    // or checks changed without the head moving. Never leave
                    // the old live authorization snapshot enabled while its
                    // replacement is being fetched.
                    // Reading first, as for PullRequestOverviewLoading, so
                    // what is kept while reading holds through the swap.
                    review
                        .pull_request_overview_loading
                        .set(pull_request.is_open() && !review.offline.get_untracked());
                    review.pull_request_overview.set(None);
                    review.pull_request_overview_error.set(None);
                }
            }
            Event::PullRequestMergeStarted {
                item_id,
                repo,
                number,
                expected_head_sha,
                attempt_id,
            } => {
                let is_current_subject = review.pull_request.with(|pull| {
                    pull.as_ref().is_some_and(|pull| {
                        pull.repo == repo
                            && pull.number == number
                            && pull.head_sha == expected_head_sha
                    })
                });
                let is_current_attempt = review
                    .merge_attempt_id
                    .get_untracked()
                    .is_none_or(|current| attempt_id >= current);
                if review.is_item(&item_id) && is_current_subject && is_current_attempt {
                    review.merge_attempt_id.set(Some(attempt_id));
                    review.merge_pending.set(true);
                    review.merge_error.set(None);
                }
            }
            Event::PullRequestMergeFailed {
                item_id,
                repo,
                number,
                expected_head_sha,
                attempt_id,
                message,
                moved_to,
            } => {
                let current_subject_is_open = review.pull_request.with(|pull| {
                    pull.as_ref().is_some_and(|pull| {
                        pull.repo == repo
                            && pull.number == number
                            && pull.head_sha == expected_head_sha
                            && pull.is_open()
                    })
                });
                let is_current_attempt = review
                    .merge_attempt_id
                    .get_untracked()
                    .is_none_or(|current| attempt_id >= current);
                if review.is_item(&item_id) && is_current_attempt {
                    review.merge_attempt_id.set(Some(attempt_id));
                    review.merge_pending.set(false);
                    if current_subject_is_open {
                        review.merge_error.set(Some(message));
                        // The merge box offers the new head in place of
                        // a merge of the old one.
                        if moved_to.is_some() {
                            review.head_moved.set(moved_to);
                        }
                    }
                }
            }
            Event::PullRequestReviewStarted {
                item_id,
                repo,
                number,
                expected_head_sha,
                attempt_id,
            } => {
                let is_current_subject = review.pull_request.with(|pull| {
                    pull.as_ref().is_some_and(|pull| {
                        pull.repo == repo
                            && pull.number == number
                            && pull.head_sha == expected_head_sha
                    })
                });
                // The UI registers the attempt synchronously before the
                // backend can acknowledge it. A Started event is therefore
                // only an acknowledgement: after navigation has reset the
                // UI, a delayed event must not claim a newly opened draft.
                let is_current_attempt =
                    review.submit_review_pending.get_untracked() == Some(attempt_id);
                if review.is_item(&item_id) && is_current_subject && is_current_attempt {
                    review.begin_submit_review(attempt_id);
                }
            }
            Event::PullRequestReviewSubmitted {
                item_id,
                repo,
                number,
                expected_head_sha,
                attempt_id,
                review: submitted,
                posted,
                unmatched,
                failed,
                outside_diff,
                partial,
                summary_posted,
            } => {
                // The review is already durable on GitHub. Accept it for the
                // same pull request even if a follow-up refresh has meanwhile
                // observed a newer head; the review itself remains part of
                // that pull request's timeline and names its exact commit.
                let (is_current_subject, is_current_head) = review.pull_request.with(|pull| {
                    pull.as_ref()
                        .map(|pull| {
                            (
                                pull.repo == repo && pull.number == number,
                                pull.head_sha == expected_head_sha,
                            )
                        })
                        .unwrap_or_default()
                });
                if review.is_item(&item_id) && is_current_subject {
                    if !is_current_head {
                        tracing::info!(
                            item = %item_id,
                            reviewed_head = %expected_head_sha,
                            "installed a submitted review after the pull request head moved"
                        );
                    }
                    let outcome = crate::review::model::submit_review_outcome(
                        submitted.is_some(),
                        posted,
                        &unmatched,
                        &failed,
                        &outside_diff,
                        &review.drafts(),
                    );
                    use crate::review::model::ReviewFormOutcome;
                    let went = submitted.is_some() || posted > 0 || summary_posted;
                    let form = match (&partial, &outcome) {
                        (Some(reason), _) => ReviewFormOutcome::Partial {
                            reason: reason.clone(),
                            summary_posted,
                        },
                        (None, Some(message)) if !went => {
                            ReviewFormOutcome::DraftsRemain(message.clone())
                        }
                        _ => ReviewFormOutcome::Submitted,
                    };
                    let owned = review.finish_submit_review(
                        attempt_id,
                        submitted.as_deref().cloned(),
                        form,
                    );
                    if let Some(reason) = partial {
                        if !owned {
                            self.notify(reason, Tone::Warning);
                        }
                    } else if let Some(outcome) = outcome {
                        if went {
                            self.notify(outcome, Tone::Warning);
                        } else if !owned {
                            self.complain(outcome);
                        }
                    }
                }
            }
            Event::PullRequestReviewFailed {
                item_id,
                repo,
                number,
                expected_head_sha,
                attempt_id,
                message,
            } => {
                let (is_current_subject, is_current_head) = review.pull_request.with(|pull| {
                    pull.as_ref()
                        .map(|pull| {
                            (
                                pull.repo == repo && pull.number == number,
                                pull.head_sha == expected_head_sha,
                            )
                        })
                        .unwrap_or_default()
                });
                if review.is_item(&item_id) && is_current_subject {
                    let message = if is_current_head {
                        message
                    } else {
                        format!(
                            "The {} moved; refresh and review the new head before submitting",
                            review.presentation().change_request_name()
                        )
                    };
                    review.fail_submit_review(attempt_id, message);
                }
            }
            // The comment itself came in a `DiscussionReady`, or an
            // `IssueComments` for an issue, before this.
            Event::IssueCommentPosted {
                item_id,
                token,
                result,
            } => {
                if review.is_item(&item_id) {
                    review.settle_issue_comment(token, result.map(|_| ()));
                }
            }
            // The closed pull request came in a `PullRequestUpdated`
            // before this.
            Event::PullRequestClosed {
                item_id,
                token,
                result,
            } => {
                if review.is_item(&item_id) {
                    review.settle_issue_comment(token, result);
                }
            }
            Event::SuggestionApplied {
                item_id,
                token,
                result,
            } => {
                if review.is_item(&item_id) {
                    review.settle_issue_comment(token, result);
                }
            }
            // The draft is in the threads sent out before this.
            Event::DraftSaved {
                item_id,
                token,
                result,
            } => {
                if review.is_item(&item_id) {
                    review.settle_issue_comment(token, result);
                }
            }
            // The question is admitted (threads follow) or refused with the
            // draft and edited text preserved.
            Event::QuestionSent {
                item_id,
                token,
                result,
            } => {
                if review.is_item(&item_id) {
                    review.settle_issue_comment(token, result);
                }
            }
            // The reply came in the threads before this.
            Event::ReplyPosted {
                item_id,
                token,
                result,
            } => {
                if review.is_item(&item_id) {
                    review.settle_issue_comment(token, result);
                }
            }
            // A thread resolved after its suggestion is committed folds
            // as one resolved by hand does, until `ThreadResolveSettled`.
            Event::SuggestionCommitted {
                item_id,
                token,
                thread_id,
                result,
            } => {
                if review.is_item(&item_id) {
                    if result == Ok(true) {
                        review.begin_resolve(&thread_id, true);
                    }
                    review.settle_suggestion_commit(token, result.map(drop));
                }
            }
            // The closed issue came in an `IssueUpdated` before this.
            Event::IssueClosed {
                item_id,
                token,
                result,
            } => {
                if review.is_item(&item_id) {
                    review.settle_issue_comment(token, result);
                }
            }
            Event::IssueUpdated {
                item_id,
                item,
                issue,
            } => {
                self.reconcile_browse_with_issue(&issue);
                let same_issue = review.issue.with_untracked(|current| {
                    current.as_ref().is_some_and(|current| {
                        current.repo == issue.repo && current.number == issue.number
                    })
                });
                if review.is_item(&item_id) && same_issue {
                    review.item.set(Some(item));
                    review.issue.set(Some(issue));
                }
            }
            Event::LabelsUpdated {
                item_id,
                item,
                key,
                labels,
            } => {
                if review.is_item(&item_id) && review.subject_key_untracked().as_ref() == Some(&key)
                {
                    let item = if review.files_pending.with_untracked(Option::is_some) {
                        Arc::new(perch_core::Item {
                            checkout: None,
                            ..(*item).clone()
                        })
                    } else {
                        item
                    };
                    review.item.set(Some(item));
                    match key.kind {
                        perch_core::ItemKind::Issue => {
                            review.issue.update(|current| {
                                if let Some(issue) = current.as_mut() {
                                    Arc::make_mut(issue).labels = (*labels).clone();
                                }
                            });
                        }
                        perch_core::ItemKind::PullRequest => {
                            review.pull_request.update(|current| {
                                if let Some(pr) = current.as_mut() {
                                    Arc::make_mut(pr).labels = (*labels).clone();
                                }
                            });
                        }
                    }
                }
            }
            Event::IssueClosable {
                item_id,
                repo,
                number,
                rights,
            } => {
                let same_issue = review.issue.with_untracked(|current| {
                    current
                        .as_ref()
                        .is_some_and(|current| current.repo == repo && current.number == number)
                });
                if review.is_item(&item_id) && same_issue {
                    review.issue_closable.set(Some(rights.close));
                    review.issue_reopenable.set(Some(rights.reopen));
                }
            }
            Event::CommitsReady {
                navigation_id,
                scope_gen,
                scope_id: _,
                item_id,
                commits,
                dirt,
                since,
                last_run,
            } => {
                if self.accepts_navigation(navigation_id)
                    && review.is_item(&item_id)
                    && review.scope_gen.get_untracked() == Some(scope_gen)
                {
                    review.commits.set(commits);
                    review.dirty.set(dirt);
                    review.since_head.set(since);
                    review.last_run.set(last_run);
                }
            }
            // An answer from before the engine heard of the window's latest
            // scope pick never gets here: the handle drops it.
            Event::ScopeReady {
                navigation_id,
                scope_gen,
                scope_id: _,
                item_id,
                scope,
                files,
                reread_all,
            } => {
                if self.accepts_navigation(navigation_id) && review.is_item(&item_id) {
                    review.scope_gen.set(Some(scope_gen));
                    let paths = if review.scope.with_untracked(|held| *held == scope) {
                        review.reread_scope(files, reread_all)
                    } else {
                        review.change_scope(scope, files)
                    };
                    self.reload.update(|r| r.extend(paths));
                }
            }
            Event::ViewedReady {
                item_id,
                viewed,
                reveals,
            } => {
                if review.is_item(&item_id) {
                    review.viewed.set(viewed);
                    // The open's answer carries the store's reveals, which
                    // replace what is held for the files it has rows for. A
                    // file with no blob has none there and keeps its own,
                    // under the empty blob. A write's answer carries none,
                    // and what is held stays: it was applied as it was
                    // clicked. The writes are skipped when nothing changed:
                    // each would rebuild the open file's document for
                    // nothing.
                    if let Some(reveals) = reveals {
                        let loaded: HashMap<(String, String), crate::review::doc::Reveals> =
                            reveals
                                .iter()
                                .map(|(key, ranges)| {
                                    (
                                        key.clone(),
                                        ranges
                                            .iter()
                                            .map(|&(a, b)| (a as usize, b as usize))
                                            .collect(),
                                    )
                                })
                                .collect();
                        let changed = review.reveals.with_untracked(|held| {
                            held.iter()
                                .filter(|((_, blob), _)| !blob.is_empty())
                                .count()
                                != loaded.len()
                                || loaded.iter().any(|(key, set)| held.get(key) != Some(set))
                        });
                        if changed {
                            review.reveals.update(|held| {
                                held.retain(|(_, blob), _| blob.is_empty());
                                held.extend(loaded);
                            });
                        }
                    }
                }
            }
            Event::PullRequestReadiness { item_id, readiness } => {
                if review.is_item(&item_id) {
                    review
                        .pull_readiness
                        .set(Some(readiness.map(|readiness| *readiness)));
                }
            }
            Event::PullRequestBases { item_id, bases } => {
                if review.is_item(&item_id) {
                    review.pull_bases.set(Some(bases));
                }
            }
            Event::OpenPullRequestStep { item_id, step } => {
                if review.is_item(&item_id) {
                    review.pull_step.set(Some(step));
                    review.pull_error.set(None);
                }
            }
            Event::OpenPullRequestFailed { item_id, message } => {
                if review.is_item(&item_id) {
                    review.pull_step.set(None);
                    review.pull_error.set(Some(message));
                }
            }
            Event::DraftSet { item_id } => {
                if review.is_item(&item_id) {
                    review.draft_pending.set(None);
                }
            }
            Event::StateChanged { item_id } => {
                if review.is_item(&item_id) {
                    review.state_pending.set(None);
                }
            }
            Event::BranchPushed { item_id } => {
                if review.is_item(&item_id) {
                    review.push_pending.set(false);
                    review.push_error.set(None);
                }
            }
            Event::BranchPushFailed { item_id, message } => {
                if review.is_item(&item_id) {
                    review.push_pending.set(false);
                    review.push_error.set(Some(message));
                }
            }
            Event::BranchUpdated { item_id, caught_up } => {
                if review.is_item(&item_id) {
                    review.update_pending.set(false);
                    review.rebase_pending.set(false);
                    review.update_error.set(None);
                    if caught_up {
                        review.stale_head.set(None);
                    }
                }
            }
            Event::BranchUpdateFailed { item_id, message } => {
                if review.is_item(&item_id) {
                    review.update_pending.set(false);
                    review.rebase_pending.set(false);
                    review.update_error.set(Some(message));
                }
            }
            Event::ConflictsAsked { item_id } => {
                if review.is_item(&item_id) {
                    review.resolving_conflicts.set(false);
                }
            }
            Event::PullRequestDescription { item_id, outcome } => {
                if review.is_item(&item_id) {
                    review.describing.set(false);
                    match &outcome {
                        crate::backend::DescriptionOutcome::Written { title, body }
                            if crate::review::open_pull::typed(*self, &item_id) =>
                        {
                            review
                                .description_offer
                                .set(Some((title.clone(), body.clone())));
                        }
                        crate::backend::DescriptionOutcome::Failed(message) => {
                            review.description_error.set(Some(message.clone()));
                        }
                        _ => {}
                    }
                }
                self.apply(Event::PullRequestDescription { item_id, outcome });
            }
            event @ (Event::FeedbackStep { .. }
            | Event::FeedbackReady(_)
            | Event::FeedbackSent { .. }
            | Event::FeedbackCaught { .. }
            | Event::FeedbackFailed(_)) => crate::ui::feedback::apply(*self, review, event),
            Event::IssueDraft { item_id, outcome } => {
                if review.is_item(&item_id) {
                    review.issue_drafting.set(false);
                    match &outcome {
                        crate::backend::DescriptionOutcome::Written { title, body }
                            if crate::review::close_as_issue::typed(*self, &item_id) =>
                        {
                            review
                                .issue_draft_offer
                                .set(Some((title.clone(), body.clone())));
                        }
                        crate::backend::DescriptionOutcome::Failed(message) => {
                            review.issue_draft_error.set(Some(message.clone()));
                        }
                        _ => {}
                    }
                }
                self.apply(Event::IssueDraft { item_id, outcome });
            }
            Event::DescriptionRewrite { item_id, state } => {
                self.apply(Event::DescriptionRewrite { item_id, state });
            }
            Event::ClosedAsIssue { item_id, result } => {
                if review.is_item(&item_id) {
                    review.issue_closing.set(false);
                    review.issue_error.set(result.as_ref().err().cloned());
                }
                self.apply(Event::ClosedAsIssue { item_id, result });
            }
            Event::PullRequestOpened {
                item_id,
                number,
                notice,
            } => {
                if review.is_item(&item_id) {
                    review.pull_step.set(None);
                    review.pull_error.set(None);
                }
                self.apply(Event::PullRequestOpened {
                    item_id,
                    number,
                    notice,
                });
            }
            Event::SearchResults {
                token,
                navigation_id,
                results,
            } => {
                if self.accepts_navigation(navigation_id) {
                    review.search.apply(token, results);
                }
            }
            Event::LspReferences { token, locations } => {
                review.finish_references(token, locations);
            }
            Event::Forges(snapshot) => {
                review.mentions.clear_pending();
                self.apply(Event::Forges(snapshot));
            }
            other => self.apply(other),
        }
    }

    /// Fold one event into what the sidebar and the popup read.
    pub fn apply(&self, event: Event) {
        Effect::batch(|| self.apply_inner(event));
    }

    fn apply_inner(&self, event: Event) {
        match event {
            Event::LspUpdateAvailable {
                navigation_id,
                kind,
                text,
                install,
            } => {
                if self.accepts_navigation(navigation_id) {
                    self.offer_server(
                        ServerOffer {
                            kind,
                            key: text.clone(),
                            text,
                            install: Some(install),
                            action: "Update",
                            trust: None,
                            start: false,
                        },
                        false,
                    );
                }
            }
            Event::LspInstalling { kind } => {
                self.installing_servers.update(|i| _ = i.insert(kind));
            }
            Event::LspInstalled { kind, .. } => {
                self.installing_servers.update(|i| _ = i.remove(&kind));
                self.drop_offers(kind);
            }
            Event::LspInstallFailed { kind, error } => {
                self.installing_servers.update(|i| _ = i.remove(&kind));
                self.drop_offers(kind);
                self.complain(format!("Couldn't install {}: {error}", kind.name()));
            }
            Event::Avatar {
                url,
                repo,
                account,
                is_app_avatar,
                bytes,
            } => {
                let entry = CachedAvatar {
                    bytes,
                    is_app_avatar,
                };
                self.avatars.update(|m| {
                    if repo.is_some() || account.is_none() {
                        m.insert(avatar_key(repo.as_deref(), &url), entry.clone());
                    }
                    if let Some(account) = account {
                        m.insert(format!("account:{account}\0{url}"), entry);
                    }
                });
            }
            Event::Picture {
                url,
                item_id,
                downloaded,
            } => crate::review::images::received(url, item_id.as_deref(), downloaded),
            Event::Profile { login, key, answer } => {
                crate::ui::profile_card::arrived(if key.is_empty() { login } else { key }, answer)
            }
            Event::GitHubPreview { key, answer } => {
                crate::ui::link_preview::github_arrived(key, answer)
            }
            Event::CodePreview { key, answer } => {
                crate::ui::link_preview::code_arrived(key, answer)
            }
            Event::Participants(found) => {
                self.participants.update(|m| m.extend(found));
            }
            // Start work's prompt, held until its worktree opens.
            Event::StartWorkDraft {
                navigation_id,
                prompt,
            } => {
                if self.accepts_navigation(navigation_id) {
                    self.start_work_draft.set(Some((navigation_id, prompt)));
                }
            }
            // What was typed went to GitHub, so the form's draft goes.
            Event::PullRequestOpened {
                item_id, notice, ..
            } => {
                self.pull_request_drafts.update(|drafts| {
                    drafts.remove(&item_id);
                });
                if let Some(notice) = notice {
                    self.complain(notice);
                }
            }
            // What the reader typed is never written over: the open item
            // asks first, and one not open keeps its text.
            Event::PullRequestDescription {
                item_id,
                outcome: crate::backend::DescriptionOutcome::Written { title, body },
            } => {
                if !crate::review::open_pull::typed(*self, &item_id) {
                    crate::review::open_pull::take_description(*self, &item_id, title, body);
                }
            }
            Event::PullRequestDescription { .. } => {}
            // The issue is open, so what was typed for it is spent.
            Event::ClosedAsIssue {
                item_id,
                result: Ok(_),
            } => {
                self.issue_drafts.update(|drafts| {
                    drafts.remove(&item_id);
                });
            }
            Event::ClosedAsIssue { .. } => {}
            Event::IssueDraft {
                item_id,
                outcome: crate::backend::DescriptionOutcome::Written { title, body },
            } => {
                if !crate::review::close_as_issue::typed(*self, &item_id) {
                    crate::review::close_as_issue::take_draft(*self, &item_id, title, body);
                }
            }
            Event::IssueDraft { .. } => {}
            Event::DescriptionRewrite { item_id, state } => {
                self.description_rewrites.update(|map| {
                    map.insert(item_id, state);
                });
            }
            // A window's own, applied with its review state.
            Event::FeedbackStep { .. }
            | Event::FeedbackReady(_)
            | Event::FeedbackSent { .. }
            | Event::FeedbackCaught { .. }
            | Event::FeedbackFailed(_) => {}
            // The rest are about the open item, and wait for no one.
            Event::PullRequestReadiness { .. }
            | Event::PullRequestBases { .. }
            | Event::OpenPullRequestStep { .. }
            | Event::OpenPullRequestFailed { .. }
            | Event::BranchPushed { .. }
            | Event::BranchPushFailed { .. }
            | Event::BranchUpdated { .. }
            | Event::BranchUpdateFailed { .. }
            | Event::ConflictsAsked { .. }
            | Event::DraftSet { .. }
            | Event::StateChanged { .. } => {}
            // What the reader did sends the whole list, so whatever a poll
            // was holding back is in it.
            Event::Items(items) => {
                self.reconcile_browse_with_items(&items);
                self.items.set(items);
                self.pending_items.set(None);
            }
            Event::ItemsPolled(items) => {
                if self.holds_items(&items) {
                    self.reconcile_browse_with_items(&items);
                    self.pending_items.set(Some(items));
                } else {
                    self.apply(Event::Items(items));
                }
            }
            // What the reader did sends the whole inbox, so whatever a
            // poll or a run's end was holding back goes up with it.
            Event::Notifications(notifications) => {
                self.reconcile_browse_with_threads(&notifications);
                self.notifications.set(notifications);
                self.notifications_known.set(true);
                self.pending_notifications.set(None);
                if let Some(activity) = self.pending_item_activity.get_untracked() {
                    self.set_item_activity(activity);
                }
            }
            Event::ItemActivity(activity) => self.set_item_activity(by_item(activity)),
            Event::ItemActivityPolled(activity) => {
                let activity = by_item(activity);
                if self.holds_item_activity(&activity) {
                    self.pending_item_activity.set(Some(activity));
                } else {
                    self.set_item_activity(activity);
                }
            }
            Event::DoneNotifications(threads) => {
                self.reconcile_browse_with_threads(&threads);
                self.done_notifications.set(threads);
            }
            Event::SnoozedNotifications(threads) => {
                self.reconcile_browse_with_threads(&threads);
                self.snoozed_notifications.set(threads);
            }
            Event::NotificationsPolled(notifications) => {
                let first = !self.notifications_polled.get_untracked();
                self.notifications_polled.set(true);
                if !first && self.holds_notifications(&notifications) {
                    self.reconcile_browse_with_threads(&notifications);
                    self.pending_notifications.set(Some(notifications));
                } else {
                    self.apply(Event::Notifications(notifications));
                }
            }
            Event::Repos(repos) => {
                self.repos.set(repos);
                self.repos_known.set(true);
            }
            Event::TrustedServers(trusted) => self.trusted_servers.set(trusted),
            Event::GithubHosts(hosts) => self.github_hosts.set(hosts),
            Event::Forges(snapshot) => {
                crate::ui::link_preview::reset_remote_previews();
                crate::ui::profile_card::reset();
                for forge in &snapshot.summaries {
                    if let perch_forge::ForgeAuthStatus::AccessExpired { remediation } =
                        &forge.auth_status
                    {
                        self.complain(format!(
                            "Access session expired for {}: {remediation}",
                            forge.host
                        ));
                    }
                }
                // A host-wide avatar can represent the reader when one account is signed in.
                let mut viewers = snapshot
                    .summaries
                    .iter()
                    .filter_map(|forge| forge.viewer_identity.as_ref());
                let viewer = viewers
                    .next()
                    .filter(|_| viewers.next().is_none())
                    .map(|identity| {
                        (
                            identity.login.clone(),
                            identity.avatar_url.clone().unwrap_or_default(),
                        )
                    });
                floem::reactive::Effect::batch(move || {
                    self.viewer.set(viewer);
                    self.forge_routes.set(snapshot.routes);
                    self.forges.set(snapshot.summaries);
                    self.forges_known.set(true);
                    self.browse.update(|pages| pages.clear());
                    self.browse_order
                        .with_untracked(|cell| cell.borrow_mut().clear());
                    self.browse_revision
                        .update(|revision| *revision = revision.wrapping_add(1));
                });
            }
            Event::SettingsWritten(request_id) => {
                self.settings.confirmed_write.set(Some(request_id))
            }
            Event::Settings(mut file) => {
                // A file that doesn't parse leaves Perch on the settings
                // it read last, so the page keeps showing those.
                if file.config.is_none() {
                    self.settings_file.with_untracked(|last| {
                        if let Some(last) = last {
                            file.config = last.config.clone();
                            file.client_overlay_only = last.client_overlay_only;
                        }
                    });
                }
                self.settings_file.set(Some(*file));
            }
            Event::OpenReferenceResolved {
                navigation_id,
                kind,
                forge,
            } => crate::ui::open_box::resolved(*self, navigation_id, kind, forge),
            Event::OpenReferenceFailed {
                navigation_id,
                message,
            } => crate::ui::open_box::failed(*self, navigation_id, message),
            Event::OpenReferences { token, references } => {
                crate::ui::open_box::finish_search(*self, token, references)
            }
            Event::BrowseResults {
                account_revision,
                cursor,
                query,
                page,
                poll,
                mut result,
            } => {
                if account_revision != self.browse_revision.get_untracked() {
                    return;
                }
                if let Ok(found) = &mut result {
                    self.reconcile_incoming_browse_hits(&mut found.hits);
                }
                let active = Effect::untrack(|| self.browse_query());
                if let Some(active) = active.as_deref() {
                    if self.browse.with_untracked(|all| all.contains_key(active)) {
                        self.touch_browse_query(active);
                    }
                }
                self.browse.update(|all| {
                    const MAX_BROWSE_QUERIES: usize = 8;
                    if all.len() >= MAX_BROWSE_QUERIES && !all.contains_key(&query) {
                        let evict = self.browse_order.with_untracked(|cell| {
                            let mut order = cell.borrow_mut();
                            order.retain(|k| all.contains_key(k));
                            let tracked: HashSet<&str> = order.iter().map(String::as_str).collect();
                            let mut untracked: Vec<&String> = all
                                .keys()
                                .filter(|k| {
                                    *k != &query
                                        && active.as_deref() != Some(k.as_str())
                                        && !tracked.contains(k.as_str())
                                })
                                .collect();
                            untracked.sort();
                            if let Some(key) = untracked.first() {
                                return Some((*key).clone());
                            }
                            order
                                .iter()
                                .position(|k| k != &query && active.as_deref() != Some(k.as_str()))
                                .and_then(|pos| order.remove(pos))
                        });
                        if let Some(evict) = evict {
                            all.remove(&evict);
                        }
                    }
                    let shown = Arc::make_mut(all.entry(query.clone()).or_default());
                    if page == 1
                        || cursor
                            .as_ref()
                            .is_some_and(|c| Some(c) == shown.next_cursor.as_ref())
                    {
                        shown.take(page, poll, result.map(|found| *found))
                    }
                });
                self.touch_browse_query(&query);
            }
            Event::Meta { key, value } => self.take_meta(&key, value),
            // An empty notice is the backend saying the last one has been
            // read: the reader has moved on to something else.
            Event::Notice(message) => {
                // A refusal answers what the Add repository box sent, if
                // it sent anything: it can be put right and sent again.
                self.settings.adding_sent.set(None);
                self.complain(message)
            }
            Event::Done(message) => self.notify(message, Tone::Success),
            Event::Bases { repo, bases } => self.new_work.take_bases(repo, bases),
            Event::WorkDefaults(work) => self.new_work.prefix.set(work.branch_prefix),
            Event::RepositoryAdded(identity) => {
                // With the engine on a host it may have been cloned
                // first, long enough to have looked away.
                let label = identity.display_name();
                if let Some(host) = self.place.get_untracked().host() {
                    self.notify(format!("Added {label} on {host}."), Tone::Success);
                } else if self.settings.adding_sent.get_untracked().is_some() {
                    self.notify(format!("Added {label}."), Tone::Success);
                }
                // The Add box empties if it still holds what was added;
                // anything typed since is left.
                let (adding, sent) = (self.settings.adding, self.settings.adding_sent);
                if let Some(sent) = sent.get_untracked() {
                    if adding.get_untracked().trim() == sent {
                        adding.set(String::new());
                    }
                }
                sent.set(None);
                self.added_repo.set(Some(identity));
            }
            Event::ApprovalRequested(view) => {
                if let Some(review) = self.review.get_untracked() {
                    review.approvals.update(|pending| {
                        if !pending
                            .iter()
                            .any(|p| p.run_id == view.run_id && p.id == view.id)
                        {
                            pending.push(*view);
                        }
                    });
                }
            }
            // A resync's: what is waiting now, which a card left from
            // before a reconnect, settled while away, is not.
            Event::Approvals(views) => {
                if let Some(review) = self.review.get_untracked() {
                    review.approvals.set(views);
                }
            }
            Event::ApprovalSettled {
                run_id,
                approval_id,
            } => {
                if let Some(review) = self.review.get_untracked() {
                    review.approvals.update(|pending| {
                        pending.retain(|p| !(p.run_id == run_id && p.id == approval_id))
                    });
                }
            }
            Event::Grants { repo, grants } => {
                if let Some(review) = self.review.get_untracked() {
                    review.grants.update(|all| {
                        all.insert(repo, grants);
                    });
                }
            }
            Event::AssignableUsers {
                kind,
                repo,
                number,
                users,
            } => {
                if let Some(review) = self.review.get_untracked() {
                    review.assignable.update(|all| {
                        if let Some(kind) = kind {
                            all.insert(perch_core::SubjectKey::new(repo, kind, number), users);
                        }
                    });
                }
            }
            Event::LabelChoices { repo, labels } => {
                if let Some(review) = self.review.get_untracked() {
                    review.label_choices.update(|all| {
                        all.insert(repo, labels);
                    });
                }
            }
            Event::LabelsUpdated { .. } => {}
            Event::LabelChangeSettled { token } => {
                if let Some(review) = self.review.get_untracked() {
                    review.pending_labels.update(|pending| {
                        pending.retain(|_, (latest, _)| *latest != token);
                    });
                }
            }
            Event::RequestableReviewers {
                repo,
                number,
                users,
            } => {
                if let Some(review) = self.review.get_untracked() {
                    review.requestable_reviewers.update(|all| {
                        all.insert((repo, number), users);
                    });
                }
            }
            Event::RunChanges { run_id, counts } => {
                if let Some(review) = self.review.get_untracked() {
                    review.run_changes.update(|changes| {
                        changes.insert(run_id, counts);
                    });
                }
            }
            Event::ConfirmLoss(prompt) => {
                self.renaming.set(None);
                self.confirm_delete.set(None);
                self.confirm_loss.set(Some(*prompt));
            }
            Event::AgentConfig(agent) => self.agent.set(*agent),
            Event::WorkApprovals(approvals) => self.work_approvals.set(*approvals),
            Event::Usage(board) => self.usage.set(*board),
            Event::HostChecks(checks) => self.host_checks.set(checks),
            Event::Update(status) => self.apply_update(status),
            Event::UpdateChecked(found) => self.apply_update_checked(found),
            Event::StarAsk => self.ask_for_star(),
            Event::Starred { added } => self.apply_starred(added),
            Event::UpdateInstalled => crate::windows::quit_app(),
            Event::ReviewReady { pull_request, .. } => {
                if let Some(pull_request) = pull_request.as_deref() {
                    self.reconcile_browse_with_pull_request(pull_request, false);
                }
            }
            Event::PullRequestReady { pull_request, .. } => {
                self.reconcile_browse_with_pull_request(&pull_request, false);
            }
            Event::PullRequestUpdated { pull_request, .. } => {
                self.reconcile_browse_with_pull_request(&pull_request, true);
            }
            Event::IssueReady { issue, .. } | Event::IssueUpdated { issue, .. } => {
                self.reconcile_browse_with_issue(&issue);
            }
            Event::CommentThreads { .. }
            | Event::AgentStep { .. }
            | Event::AgentSteer { .. }
            | Event::AgentRuns { .. }
            | Event::ItemRuns { .. }
            | Event::AgentRunUpdated { .. }
            | Event::AgentRunDetail { .. }
            | Event::AgentRunEvents { .. }
            | Event::AgentReviewNavigationReady { .. }
            | Event::AgentReviewNavigationFailed { .. }
            | Event::NavigationCancelled { .. }
            | Event::ItemArchived { .. }
            | Event::ReviewDashboard { .. }
            | Event::ReviewGroupUpdated { .. }
            | Event::ReviewFindingUpdated { .. }
            | Event::ReviewLaunchFailed { .. }
            | Event::HistoricalReviewReady { .. }
            | Event::HistoricalReviewFailed { .. }
            | Event::OpenItemChanged { .. }
            | Event::OpenItemRefreshed { .. }
            | Event::IssueHome { .. } => {}
            Event::ReviewProgress { .. }
            | Event::ReviewFailed { .. }
            | Event::FileLoaded { .. }
            | Event::FileFailed { .. }
            | Event::LspStatus { .. }
            | Event::LspWarning { .. }
            | Event::LspHover { .. }
            | Event::LspDefinition { .. }
            | Event::LspTypeDefinition { .. }
            | Event::LspImplementation { .. }
            | Event::LspDocumentHighlight { .. }
            | Event::LspDocumentSymbols { .. }
            | Event::LspCallHierarchy { .. }
            | Event::LspCalls { .. }
            | Event::LspNames { .. }
            | Event::LspWorkspaceSymbols { .. }
            | Event::DiscussionReady { .. }
            | Event::IssueComments { .. }
            | Event::MentionableUsers { .. }
            | Event::IssueReferences { .. }
            | Event::ReactionsUpdated { .. }
            | Event::ReactionFailed { .. }
            | Event::ThreadResolveSettled { .. }
            | Event::ChecksReady { .. }
            | Event::PullRequestOverviewLoading { .. }
            | Event::PullRequestOverviewReady { .. }
            | Event::PullRequestOverviewFailed { .. }
            | Event::PullRequestMergeStarted { .. }
            | Event::PullRequestMergeFailed { .. }
            | Event::PullRequestReviewStarted { .. }
            | Event::PullRequestReviewSubmitted { .. }
            | Event::PullRequestReviewFailed { .. }
            | Event::IssueCommentPosted { .. }
            | Event::PullRequestClosed { .. }
            | Event::IssueClosed { .. }
            | Event::SuggestionApplied { .. }
            | Event::DraftSaved { .. }
            | Event::QuestionSent { .. }
            | Event::ReplyPosted { .. }
            | Event::SuggestionCommitted { .. }
            | Event::IssueClosable { .. }
            | Event::CommitsReady { .. }
            | Event::ScopeReady { .. }
            | Event::ViewedReady { .. }
            | Event::SearchResults { .. }
            | Event::LspReferences { .. } => {}
            // Reopening each window's item when connected again is the
            // window list's, which holds the handles.
            Event::Link(link) => {
                // What a progress card waited for went with the
                // connection: the engine answers on the one it was asked on.
                // A restart lets a connection go too, when there was one.
                let was_up = self.link.with_untracked(|was| {
                    matches!(was, Some(crate::backend::EngineLink::Up { .. }))
                });
                match &link {
                    crate::backend::EngineLink::Down { host, .. } => {
                        self.drop_lost_open(host, true);
                        crate::ui::open_box::connection_lost(*self);
                    }
                    crate::backend::EngineLink::Restarting { host, .. } if was_up => {
                        self.drop_lost_open(host, true);
                        crate::ui::open_box::connection_lost(*self);
                    }
                    _ => {}
                }
                self.link.set(Some(link));
            }
            Event::Status(status) => {
                // Polls are quiet once one has gone through.
                if status == Status::Refreshing
                    && self
                        .status
                        .with_untracked(|s| matches!(s, Status::Idle { .. }))
                {
                    return;
                }
                if let Status::Idle { at, .. } = &status {
                    self.now.set(*at);
                    self.polls.update(|n| *n += 1);
                }
                // A failed poll is said once, when it starts failing or
                // fails another way; the next poll failing the same way
                // is not news. A missing token has a screen of its own.
                let said = |s: &Status| match s {
                    Status::Error { message } => Some((message.clone(), Tone::Error)),
                    Status::RateLimited { message } => Some((message.clone(), Tone::Warning)),
                    _ => None,
                };
                let last = self.last_poll_problem.get_untracked();
                let now = said(&status).map(|(message, _)| message);
                if status != Status::Refreshing {
                    if let Some((message, tone)) = said(&status).filter(|_| now != last) {
                        self.notify(message, tone);
                    }
                    self.last_poll_problem.set(now);
                }
                self.status.set(status);
            }
        }
    }

    // -----------------------------------------------------------------
    // The review view
    // -----------------------------------------------------------------

    /// Return the Code drawer from Find in Files to Files when switching
    /// items so another item never opens into an empty search box.
    fn reset_drawer_to_files(&self) {
        if self.drawer_view.get_untracked() != crate::ui::drawer::DrawerView::Files {
            if let Some(review) = self.review.get_untracked() {
                review.search.release_keyboard();
            }
            self.drawer_view.set(crate::ui::drawer::DrawerView::Files);
        }
    }

    /// Put the progress card up with `message` until the backend says what
    /// it opened.
    pub fn begin_review(&self, review: crate::review::model::ReviewState, message: &str) {
        self.initial_open.set(None);
        self.drop_trust_offers(None);
        self.reset_drawer_to_files();
        // Begun under new work, so Back from what opens comes to it.
        review.begin(message);
        self.new_work.open.set(false);
    }

    /// Open a known item. Its id is installed before the asynchronous work so
    /// a slower result from an earlier click cannot replace it.
    pub fn begin_item_review(
        &self,
        review: crate::review::model::ReviewState,
        message: &str,
        item_id: &str,
        navigation_id: u64,
    ) {
        self.expect_item_navigation(item_id, navigation_id);
        self.open_item.set(Some(item_id.to_string()));
        self.reset_drawer_to_files();
        // Begun under new work, so Back from the item comes to it.
        review.begin_item(item_id, message);
        self.new_work.open.set(false);
    }

    /// The progress card, over the open review or the empty main area, for
    /// an act that ends in another item being opened: Start work.
    pub fn begin_open(&self, message: &str, navigation_id: u64) {
        self.initial_open.set(None);
        self.expected_navigation_id.set(Some(navigation_id));
        self.drop_trust_offers(None);
        self.pending_agent_navigation.set(None);
        self.agent_archived_owner.set(None);
        self.open_expectation.set(OpenExpectation::Any);
        self.open_item.set(None);
        self.reset_drawer_to_files();
        // Begun under new work, so Back from what opens comes to it.
        if let Some(review) = self.review.get_untracked() {
            review.begin(message);
        }
        self.new_work.open.set(false);
        // With no connection to the engine's host, the ask was refused.
        let down = self.link.with_untracked(|link| match link {
            Some(crate::backend::EngineLink::Down { host, .. }) => Some(host.clone()),
            _ => None,
        });
        if let Some(host) = down {
            self.drop_lost_open(&host, false);
        }
    }

    /// Say on the progress card that what it waited for is lost, when it
    /// waits for an act begun with [`Self::begin_open`]: the connection to
    /// the engine on `host` went before the answer came. An item being
    /// opened is opened again once connected; what these began, Start
    /// work say, is not, since doing it twice is not the same as once.
    /// `sent` is whether the ask went to the engine before the connection
    /// did: then it may have been done, and Start work tried again would
    /// cut a second branch.
    pub fn drop_lost_open(&self, host: &str, sent: bool) {
        let Some(review) = self.review.get_untracked() else {
            return;
        };
        let Some(navigation_id) = self.expected_navigation_id.get_untracked() else {
            return;
        };
        let waiting = self.open_item.with_untracked(Option::is_none)
            && self
                .open_expectation
                .with_untracked(|expected| *expected == OpenExpectation::Any)
            && review.item.with_untracked(Option::is_none)
            && review.preparing.with_untracked(|preparing| {
                matches!(preparing, crate::review::model::Preparing::Working { .. })
            });
        if waiting {
            self.apply_with_review(
                Event::ReviewFailed {
                    navigation_id,
                    message: if sent {
                        format!(
                            "The connection to {host} was lost before this opened, and it may have been done. Look for it in the list before trying again."
                        )
                    } else {
                        format!(
                            "The connection to {host} was lost before this opened. Try it again."
                        )
                    },
                },
                review,
            );
        }
    }

    /// Register a known item without changing its visible loading state.
    pub fn expect_item_navigation(&self, item_id: &str, navigation_id: u64) {
        self.initial_open.set(None);
        self.expected_navigation_id.set(Some(navigation_id));
        self.drop_trust_offers(Some(item_id));
        self.open_expectation
            .set(OpenExpectation::Item(item_id.to_string()));
    }

    /// Select a retained review after the backend has synchronously assigned
    /// its request identity.
    pub fn begin_historical_review(
        &self,
        review: crate::review::model::ReviewState,
        summary: crate::review::model::ReviewGroupSummary,
        navigation_id: u64,
    ) {
        let item_id = summary.group.item_id.clone();
        review.begin_historical_review(
            self.expected_navigation_id.get_untracked(),
            summary,
            navigation_id,
        );
        self.expect_item_navigation(&item_id, navigation_id);
    }

    /// A user-initiated close has its own backend navigation identity.
    pub fn begin_close(&self, review: crate::review::model::ReviewState, navigation_id: u64) {
        self.initial_open.set(None);
        self.expected_navigation_id.set(Some(navigation_id));
        self.leave_review(review);
    }

    /// Leave the review view. The sidebar is the only place to land.
    pub fn leave_review(&self, review: crate::review::model::ReviewState) {
        self.drop_trust_offers(None);
        self.pending_agent_navigation.set(None);
        self.agent_archived_owner.set(None);
        self.open_expectation.set(OpenExpectation::Closed);
        self.open_item.set(None);
        self.reset_drawer_to_files();
        review.close();
    }

    pub fn item(&self, id: &str) -> Option<Item> {
        self.items
            .with(|all| all.iter().find(|i| i.id == id).cloned())
    }

    /// Whether the inbox has an unread notification about the pull
    /// request or the issue: what bolds its row and draws its dot, in
    /// whichever scope the row is.
    pub fn subject_unread(
        &self,
        repo: &perch_core::RepoKey,
        kind: perch_core::ItemKind,
        number: u64,
    ) -> bool {
        self.unread_subjects.with(|unread| {
            unread
                .get(repo)
                .is_some_and(|set| set.contains(&(kind, number)))
        })
    }

    /// The unread notification about the given pull request or issue,
    /// whose activity opening the subject goes to. None when every
    /// notification about it is read.
    pub fn unread_thread(
        &self,
        repo: &perch_core::RepoKey,
        kind: perch_core::ItemKind,
        number: u64,
    ) -> Option<Thread> {
        self.notifications.with_untracked(|threads| {
            threads
                .iter()
                .find(|thread| thread.unread && thread.is_about(repo, kind, number))
                .cloned()
        })
    }

    /// The id of the notification about the given pull request or issue
    /// that was put out of the inbox, Done or snoozed: what a Browse row's
    /// Move to Inbox takes back. None while the inbox still has it.
    pub fn put_away_thread(
        &self,
        repo: &perch_core::RepoKey,
        kind: perch_core::ItemKind,
        number: u64,
    ) -> Option<String> {
        [self.done_notifications, self.snoozed_notifications]
            .into_iter()
            .find_map(|list| {
                list.with_untracked(|threads| {
                    threads
                        .iter()
                        .find(|thread| thread.is_about(repo, kind, number))
                        .map(|thread| thread.id.clone())
                })
            })
    }

    /// Whether the main pane has the notification's pull request or issue
    /// open: what marking it Done closes. One still opening has no item
    /// yet, so it is not.
    pub fn is_viewing_thread(&self, thread: &Thread) -> bool {
        self.review.get_untracked().is_some_and(|review| {
            review.item.with_untracked(|item| {
                item.as_ref()
                    .and_then(|item| item.subject.as_ref())
                    .is_some_and(|subject| {
                        thread.is_about(subject.repo(), subject.kind(), subject.number())
                    })
            })
        })
    }

    /// Whether there is a revision of `thread` newer than the row the
    /// reader acted on and unread: Done will be refused for it, so the
    /// pane showing it stays open. It is in the poll held behind the pill,
    /// or already in the list when the row is one a menu kept from before
    /// a poll. The backend's own check is the one that decides; this only
    /// keeps the pane.
    pub fn held_back_unseen(&self, thread: &Thread) -> bool {
        let newer = |now: &Thread| {
            now.id == thread.id
                && now.updated_at > thread.updated_at
                && now.unread
                && !now.local_unread
        };
        self.pending_notifications
            .with_untracked(|held| held.as_ref().is_some_and(|held| held.iter().any(newer)))
            || self
                .notifications
                .with_untracked(|shown| shown.iter().any(newer))
    }

    /// Whether the drawer is showing local items: either of Worktrees'
    /// views.
    fn shows_items(&self) -> bool {
        self.item_filters
            .with_untracked(|f| f.tab == SidebarTab::Worktrees)
    }

    /// Whether a poll's items would change which rows the drawer shows,
    /// or their order. Changes inside a row go straight in; so does
    /// anything while the drawer shows no items, or nothing yet.
    fn holds_items(&self, incoming: &[Item]) -> bool {
        self.shows_items()
            && !self.items.with_untracked(Vec::is_empty)
            && self
                .items
                .with_untracked(|shown| self.visible_item_ids(shown))
                != self.visible_item_ids(incoming)
    }

    /// The same for notifications, while the drawer shows them.
    fn holds_notifications(&self, incoming: &[Thread]) -> bool {
        self.item_filters.with_untracked(|f| f.tab) == SidebarTab::Inbox
            && !self.notifications.with_untracked(Vec::is_empty)
            && self.item_activity.with_untracked(|activity| {
                self.notifications
                    .with_untracked(|shown| self.visible_inbox_keys(shown, activity))
                    != self.visible_inbox_keys(incoming, activity)
            })
    }

    /// Whether activity that happened on its own would add, remove or
    /// move rows of the inbox on screen.
    fn holds_item_activity(&self, incoming: &HashMap<String, perch_core::ItemActivity>) -> bool {
        self.item_filters.with_untracked(|f| f.tab) == SidebarTab::Inbox
            && self.notifications.with_untracked(|threads| {
                let shown = self
                    .item_activity
                    .with_untracked(|activity| self.visible_inbox_keys(threads, activity));
                !shown.is_empty() && shown != self.visible_inbox_keys(threads, incoming)
            })
    }

    fn set_item_activity(&self, activity: HashMap<String, perch_core::ItemActivity>) {
        self.pending_item_activity.set(None);
        if self.item_activity.with_untracked(|now| *now != activity) {
            self.item_activity.set(activity);
        }
    }

    pub(crate) fn inbox_supports(
        &self,
        repository: Option<&perch_core::RepoKey>,
        capability: perch_forge::ForgeCapabilities,
    ) -> bool {
        let routing = self.forge_routing();
        match repository {
            Some(repo) => routing.capabilities(repo).contains(capability),
            None => routing.any_forge_supports(capability),
        }
    }

    pub(crate) fn inbox_has_read_state(&self, repository: Option<&perch_core::RepoKey>) -> bool {
        use perch_forge::ForgeCapabilities as Cap;
        if (!self.forges_known.get() && self.forges.with(Vec::is_empty))
            || self.inbox_supports(repository, Cap::NOTIFICATION_UNREAD)
        {
            return true;
        }
        if let Some(repo) = repository {
            if repo.is_local() || !self.has_remote_inbox(repo) {
                return true;
            }
        } else if self.forges.with(|forges| {
            let mut configured = forges.iter().filter(|f| {
                !matches!(f.auth_status, perch_forge::ForgeAuthStatus::Unconfigured)
                    || !f.capabilities.is_empty()
            });
            configured.clone().next().is_none() || configured.any(|f| !f.kind.has_remote_inbox())
        }) {
            return true;
        }
        self.item_activity.with(|activity| {
            self.items.with(|items| {
                items.iter().any(|item| {
                    activity.contains_key(&item.id)
                        && repository.is_none_or(|r| r == &item.repo || r == item.subject_repo())
                        && item
                            .subject
                            .as_ref()
                            .is_none_or(|s| !self.has_remote_inbox(s.repo()))
                })
            })
        })
    }

    fn effective_inbox_filters(&self) -> (crate::items::InboxFilters, Option<perch_core::RepoKey>) {
        let (mut inbox, repository) = self
            .item_filters
            .with(|f| (f.inbox.clone(), f.repository.clone()));
        inbox.unread_only &= self.inbox_has_read_state(repository.as_ref());
        (inbox, repository)
    }

    /// The inbox's rows under the drawer's filters: GitHub's threads and
    /// the local rows among them, or under View › Done and View › Snoozed
    /// the threads put away so.
    pub fn visible_inbox(&self) -> Vec<crate::inbox::InboxRow> {
        let (inbox, repository) = self.effective_inbox_filters();
        let query = self.item_query.get();
        let mut viewers = HashMap::new();
        crate::inbox::filter_rows_for(
            &self.inbox_rows(inbox.view),
            &inbox,
            |repo| {
                viewers
                    .entry(repo.clone())
                    .or_insert_with(|| self.account_for_repo(repo))
                    .clone()
            },
            |repo| self.forge_kind_for_repo(repo),
            repository.as_ref(),
            &query,
        )
    }

    /// Every row of View's list, filters aside: what its menu offers.
    pub fn inbox_rows(&self, view: InboxView) -> Vec<crate::inbox::InboxRow> {
        if view.is_put_away() {
            return self.inbox_source(view).with(|threads| {
                threads
                    .iter()
                    .cloned()
                    .map(crate::inbox::InboxRow::Thread)
                    .collect()
            });
        }
        self.notifications.with(|threads| {
            self.item_activity.with(|activity| {
                self.items.with(|items| {
                    crate::inbox::rows(threads, activity, items, |repo| self.has_remote_inbox(repo))
                })
            })
        })
    }

    /// The list Inbox's View draws from.
    pub fn inbox_source(&self, view: InboxView) -> RwSignal<Vec<Thread>> {
        match view {
            InboxView::Done => self.done_notifications,
            InboxView::Snoozed => self.snoozed_notifications,
            InboxView::Inbox => self.notifications,
        }
    }

    /// The keys of the rows `threads` and `activity` would give under the
    /// drawer's filters, in order. None under View › Done or Snoozed,
    /// which a poll of the inbox does not move.
    fn visible_inbox_keys(
        &self,
        threads: &[Thread],
        activity: &HashMap<String, perch_core::ItemActivity>,
    ) -> Vec<String> {
        let (inbox, repository) =
            floem::reactive::Effect::untrack(|| self.effective_inbox_filters());
        if inbox.view.is_put_away() {
            return Vec::new();
        }
        let query = self.item_query.get_untracked();
        let mut viewers = HashMap::new();
        let rows = self.items.with_untracked(|items| {
            crate::inbox::rows(threads, activity, items, |repo| self.has_remote_inbox(repo))
        });
        crate::inbox::filter_rows_for(
            &rows,
            &inbox,
            |repo| {
                viewers
                    .entry(repo.clone())
                    .or_insert_with(|| self.account_for_repo(repo))
                    .clone()
            },
            |repo| self.forge_kind_for_repo(repo),
            repository.as_ref(),
            &query,
        )
        .iter()
        .map(crate::inbox::InboxRow::key)
        .collect()
    }

    /// Whether the item has local activity the reader hasn't opened it
    /// since, with no pull request or issue to have notifications instead.
    pub fn activity_unread(&self, item: &Item) -> bool {
        item.subject
            .as_ref()
            .is_none_or(|s| !self.has_remote_inbox(s.repo()))
            && self
                .item_activity
                .with(|all| all.get(&item.id).is_some_and(|a| a.is_unread()))
    }

    /// Whether the inbox has an unread notification about the item's pull
    /// request or issue, or the item has local activity it hasn't been
    /// opened since: what bolds its title, draws its dot, and keeps it
    /// under Unread Only.
    pub fn item_unread(&self, item: &Item) -> bool {
        self.activity_unread(item)
            || item.subject.as_ref().is_some_and(|subject| {
                self.subject_unread(subject.repo(), subject.kind(), subject.number())
            })
    }

    /// The ids of the rows `items` would give on the drawer's tab, in
    /// order.
    fn visible_item_ids(&self, items: &[Item]) -> Vec<String> {
        let mut filters = self.item_filters.get_untracked();
        filters.query = self.item_query.get_untracked();
        let unread = |item: &Item| self.item_unread(item);
        crate::items::local_items(items, &filters, &unread, &|repo| {
            self.forge_kind_for_repo(repo)
        })
        .into_iter()
        .map(|item| item.id)
        .collect()
    }

    pub(crate) fn supports_browse_view(
        &self,
        repository: Option<&perch_core::RepoKey>,
        view: crate::items::BrowseView,
    ) -> bool {
        use crate::items::BrowseView;
        use perch_forge::ForgeCapabilities as Cap;
        let cap = match view {
            BrowseView::ReviewRequested | BrowseView::Yours => Cap::BROWSE_INVOLVEMENT,
            BrowseView::Mentioned => Cap::BROWSE_MENTIONS,
            BrowseView::Assigned => Cap::BROWSE_ASSIGNED,
            BrowseView::All => return true,
        };
        match repository {
            Some(key) => self.repo_supports(key, cap),
            None => self.forge_routing().any_forge_supports(cap),
        }
    }

    /// Effective Browse view after degrading unsupported involvement filters to `All`.
    pub(crate) fn effective_browse_view(
        &self,
        f: &crate::items::ItemFilters,
    ) -> crate::items::BrowseView {
        if (!self.forges_known.get() && self.forges.with(Vec::is_empty))
            || self.supports_browse_view(f.repository.as_ref(), f.browse.view)
        {
            f.browse.view
        } else {
            crate::items::BrowseView::All
        }
    }

    pub(crate) fn effective_sidebar_filters(&self) -> crate::items::ItemFilters {
        let mut filters = self.item_filters.get();
        filters.inbox = self.effective_inbox_filters().0;
        filters.browse.view = self.effective_browse_view(&filters);
        filters
    }

    /// Record that `query` was just viewed or updated so Browse cache eviction
    /// removes least-recently-used searches first.
    pub(crate) fn touch_browse_query(&self, query: &str) {
        self.browse_order.try_with_untracked(|cell| {
            if let Some(cell) = cell {
                let mut order = cell.borrow_mut();
                order.retain(|q| q != query);
                order.push_back(query.to_string());
            }
        });
    }

    /// The search Browse is showing, if it is the tab and has one.
    pub fn browse_query(&self) -> Option<String> {
        self.item_filters.with(|f| {
            let effective = self.effective_browse_view(f);
            let github = self
                .repos
                .with(|repos| crate::items::github_repositories(repos));
            if effective != f.browse.view {
                let mut degraded = f.clone();
                degraded.browse.view = effective;
                degraded.browse_query(&github)
            } else {
                f.browse_query(&github)
            }
        })
    }

    /// What the drawer's pill says while a poll is held back for the list
    /// it shows: how many rows are new, or that there is activity when
    /// the rows only moved. `None` when nothing is held back.
    pub fn held_back_news(&self) -> Option<String> {
        let (new, noun) = if let Some(query) = self.browse_query() {
            let held = self
                .browse
                .with(|all| all.get(&query).and_then(|page| page.held.clone()))?;
            let shown: HashSet<_> = self.browse.with_untracked(|all| {
                all.get(&query)
                    .map(|page| page.hits.iter().map(hit_key).collect())
                    .unwrap_or_default()
            });
            (
                held.hits
                    .iter()
                    .filter(|hit| !shown.contains(&hit_key(hit)))
                    .count(),
                "result",
            )
        } else if self.item_filters.with(|f| f.tab) == SidebarTab::Inbox {
            if self.item_filters.with(|f| f.inbox.view).is_put_away() {
                return None;
            }
            let threads = self.pending_notifications.get();
            let activity = self.pending_item_activity.get();
            if threads.is_none() && activity.is_none() {
                return None;
            }
            let shown: HashSet<String> = self
                .notifications
                .with_untracked(|shown| {
                    self.item_activity
                        .with_untracked(|now| self.visible_inbox_keys(shown, now))
                })
                .into_iter()
                .collect();
            let threads = threads.unwrap_or_else(|| self.notifications.get_untracked());
            let activity = activity.unwrap_or_else(|| self.item_activity.get_untracked());
            let ids = self.visible_inbox_keys(&threads, &activity);
            (
                ids.iter().filter(|id| !shown.contains(*id)).count(),
                "notification",
            )
        } else {
            let incoming = self.pending_items.get()?;
            let shown: HashSet<String> = self
                .items
                .with_untracked(|shown| self.visible_item_ids(shown))
                .into_iter()
                .collect();
            let ids = self.visible_item_ids(&incoming);
            (ids.iter().filter(|id| !shown.contains(*id)).count(), "item")
        };
        Some(match new {
            0 => "New activity".to_string(),
            1 => format!("1 new {noun}"),
            n => format!("{n} new {noun}s"),
        })
    }

    /// Put up whatever the drawer's pill is holding back for the list it
    /// shows.
    pub fn show_held_back(&self) {
        if let Some(query) = floem::reactive::Effect::untrack(|| self.browse_query()) {
            self.browse.update(|all| {
                if let Some(page) = all.get_mut(&query) {
                    Arc::make_mut(page).show_held();
                }
            });
        } else if self.item_filters.with_untracked(|f| f.tab) == SidebarTab::Inbox {
            self.show_pending_notifications();
        } else {
            self.show_pending_items();
        }
    }

    fn reconcile_browse_with_pull_request(&self, pr: &perch_core::PullRequest, live: bool) {
        let key = perch_core::SubjectKey::new(
            pr.repo.clone(),
            perch_core::ItemKind::PullRequest,
            pr.number,
        );
        self.update_browse_subject(&key, |hit| hit.apply_pull_request(pr, live));
    }

    fn reconcile_browse_with_issue(&self, issue: &perch_core::Issue) {
        let key = perch_core::SubjectKey::new(
            issue.repo.clone(),
            perch_core::ItemKind::Issue,
            issue.number,
        );
        self.update_browse_subject(&key, |hit| hit.apply_issue(issue));
    }

    fn update_browse_subject(
        &self,
        key: &perch_core::SubjectKey,
        mut update: impl FnMut(&mut perch_core::SearchHit) -> bool,
    ) {
        let changed = self.browse.with_untracked(|all| {
            all.values().any(|page| {
                page.hits
                    .iter()
                    .chain(page.held.iter().flat_map(|held| held.hits.iter()))
                    .any(|hit| {
                        if hit_key(hit) != *key {
                            return false;
                        }
                        let mut probe = hit.clone();
                        update(&mut probe)
                    })
            })
        });
        if !changed {
            return;
        }
        self.browse.update(|all| {
            for page in all.values_mut() {
                Arc::make_mut(page).reconcile(|hit| hit_key(hit) == *key && update(hit));
            }
        });
    }

    fn reconcile_browse_with_items(&self, items: &[Item]) {
        let keys: HashSet<_> = self.browse.with_untracked(|all| {
            all.values()
                .flat_map(|page| {
                    page.hits
                        .iter()
                        .chain(page.held.iter().flat_map(|held| held.hits.iter()))
                })
                .map(hit_key)
                .collect()
        });
        if keys.is_empty() {
            return;
        }
        let mut matching: HashMap<perch_core::SubjectKey, Vec<&perch_core::ItemSubject>> =
            HashMap::new();
        for item in items {
            let Some(subject) = item.subject.as_ref() else {
                continue;
            };
            let key = subject_key(subject);
            if keys.contains(&key) {
                matching.entry(key).or_default().push(subject);
            }
        }
        if matching.is_empty() {
            return;
        }
        let changed = self.browse.with_untracked(|all| {
            all.values().any(|page| {
                page.hits
                    .iter()
                    .chain(page.held.iter().flat_map(|held| held.hits.iter()))
                    .any(|hit| {
                        let Some(subjects) = matching.get(&hit_key(hit)) else {
                            return false;
                        };
                        let mut probe = hit.clone();
                        subjects.iter().fold(false, |acc, subject| {
                            acc | probe.apply_subject(subject, false)
                        })
                    })
            })
        });
        if !changed {
            return;
        }
        self.browse.update(|all| {
            for page in all.values_mut() {
                Arc::make_mut(page).reconcile(|hit| {
                    let Some(subjects) = matching.get(&hit_key(hit)) else {
                        return false;
                    };
                    subjects.iter().fold(false, |acc, subject| {
                        acc | hit.apply_subject(subject, false)
                    })
                });
            }
        });
    }

    fn reconcile_browse_with_threads(&self, threads: &[Thread]) {
        let keys: HashSet<_> = self.browse.with_untracked(|all| {
            all.values()
                .flat_map(|page| {
                    page.hits
                        .iter()
                        .chain(page.held.iter().flat_map(|held| held.hits.iter()))
                })
                .map(hit_key)
                .collect()
        });
        if keys.is_empty() {
            return;
        }
        let mut matching: HashMap<perch_core::SubjectKey, Vec<&Thread>> = HashMap::new();
        for thread in threads {
            if thread.subject_snapshot.is_none() {
                continue;
            }
            let Some((kind, number)) = thread.subject_identity() else {
                continue;
            };
            let key = perch_core::SubjectKey::new(thread.repository.key.clone(), kind, number);
            if keys.contains(&key) {
                matching.entry(key).or_default().push(thread);
            }
        }
        if matching.is_empty() {
            return;
        }
        let changed = self.browse.with_untracked(|all| {
            all.values().any(|page| {
                page.hits
                    .iter()
                    .chain(page.held.iter().flat_map(|held| held.hits.iter()))
                    .any(|hit| {
                        let Some(threads) = matching.get(&hit_key(hit)) else {
                            return false;
                        };
                        let mut probe = hit.clone();
                        threads
                            .iter()
                            .fold(false, |acc, thread| acc | probe.apply_thread(thread))
                    })
            })
        });
        if !changed {
            return;
        }
        self.browse.update(|all| {
            for page in all.values_mut() {
                Arc::make_mut(page).reconcile(|hit| {
                    let Some(threads) = matching.get(&hit_key(hit)) else {
                        return false;
                    };
                    threads
                        .iter()
                        .fold(false, |acc, thread| acc | hit.apply_thread(thread))
                });
            }
        });
    }

    fn reconcile_incoming_browse_hits(&self, hits: &mut [perch_core::SearchHit]) {
        if hits.is_empty() {
            return;
        }
        let keys: HashSet<_> = hits.iter().map(hit_key).collect();
        self.items.with_untracked(|items| {
            apply_items_to_hits(hits, &keys, items);
        });
        self.pending_items.with_untracked(|pending| {
            if let Some(items) = pending {
                apply_items_to_hits(hits, &keys, items);
            }
        });
        if let Some(review) = self.review.get_untracked() {
            review.pull_request.with_untracked(|pull_request| {
                if let Some(pr) = pull_request.as_deref() {
                    for hit in hits.iter_mut() {
                        hit.apply_pull_request(pr, false);
                    }
                }
            });
            review.issue.with_untracked(|issue| {
                if let Some(issue) = issue.as_deref() {
                    for hit in hits.iter_mut() {
                        hit.apply_issue(issue);
                    }
                }
            });
        }
        for source in [
            self.notifications,
            self.done_notifications,
            self.snoozed_notifications,
        ] {
            source.with_untracked(|threads| {
                apply_threads_to_hits(hits, &keys, threads);
            });
        }
        self.pending_notifications.with_untracked(|pending| {
            if let Some(threads) = pending {
                apply_threads_to_hits(hits, &keys, threads);
            }
        });
    }

    /// Put up the items a poll was holding back.
    fn show_pending_items(&self) {
        let Some(items) = self.pending_items.get_untracked() else {
            return;
        };
        match self.review.get_untracked() {
            Some(review) => self.apply_with_review(Event::Items(items), review),
            None => self.apply(Event::Items(items)),
        }
    }

    /// Put up the notifications a poll, and the activity a run's end,
    /// was holding back.
    fn show_pending_notifications(&self) {
        if let Some(threads) = self.pending_notifications.get_untracked() {
            self.apply(Event::Notifications(threads));
        }
        if let Some(activity) = self.pending_item_activity.get_untracked() {
            self.set_item_activity(activity);
        }
    }

    /// The local rows the drawer shows on its tab, under its filters and
    /// search: Worktrees' view.
    pub fn visible_items(&self) -> Vec<Item> {
        let mut filters = self.item_filters.get();
        filters.query = self.item_query.get();
        let unread = |item: &Item| self.item_unread(item);
        self.items.with(|items| {
            crate::items::local_items(items, &filters, &unread, &|repo| {
                self.forge_kind_for_repo(repo)
            })
        })
    }

    pub(crate) fn forge_routing(self) -> ForgeRouting {
        ForgeRouting {
            legacy_hosts: self.github_hosts,
            summaries: self.forges,
            routes: self.forge_routes,
            known: self.forges_known,
        }
    }

    pub(crate) fn forge_kind_for_repo(
        &self,
        repo: &perch_core::RepoKey,
    ) -> Option<perch_core::ForgeKind> {
        self.forge_routing().kind(repo)
    }

    pub fn forge_name_for_repo(&self, repo: &perch_core::RepoKey) -> &'static str {
        self.forge_kind_for_repo(repo)
            .map_or("forge", |kind| kind.display_name())
    }

    pub fn forge_capabilities_for(
        &self,
        repo: &perch_core::RepoKey,
    ) -> perch_forge::ForgeCapabilities {
        self.forge_routing().capabilities(repo)
    }

    pub(crate) fn has_remote_inbox(&self, repo: &perch_core::RepoKey) -> bool {
        self.repo_supports(repo, perch_forge::ForgeCapabilities::NOTIFICATIONS)
            || self
                .forge_kind_for_repo(repo)
                .or_else(|| perch_forge::web::unconfigured_public_kind(repo.host()))
                .is_none_or(perch_core::ForgeKind::has_remote_inbox)
    }

    pub(crate) fn repo_supports(
        &self,
        repo: &perch_core::RepoKey,
        needed: perch_forge::ForgeCapabilities,
    ) -> bool {
        self.forge_capabilities_for(repo).contains(needed)
    }

    pub(crate) fn forge_target_web_url(
        &self,
        repo: &perch_core::RepoKey,
        target: &perch_forge::WebUrlTarget,
    ) -> Option<String> {
        self.forge_routing().target_web_url(repo, target)
    }

    pub(crate) fn repo_web_url(&self, repo: &perch_core::RepoKey) -> Option<String> {
        self.forge_target_web_url(repo, &perch_forge::WebUrlTarget::Repo(repo.clone()))
    }

    pub(crate) fn subject_web_url(
        &self,
        repo: &perch_core::RepoKey,
        kind: perch_core::ItemKind,
        number: u64,
    ) -> Option<String> {
        self.forge_target_web_url(
            repo,
            &perch_forge::WebUrlTarget::Subject(perch_core::SubjectKey::new(
                repo.clone(),
                kind,
                number,
            )),
        )
    }

    /// Pick the same configured account as the engine. Before Settings arrives,
    /// only a unique account on this host can identify the repository's viewer.
    pub(crate) fn forge_for_repo(
        &self,
        repo: &perch_core::RepoKey,
    ) -> Option<perch_forge::ForgeSummary> {
        self.forge_routing().summary(repo)
    }

    pub(crate) fn account_for_repo(
        &self,
        repo: &perch_core::RepoKey,
    ) -> Option<perch_core::AccountIdentity> {
        if let Some(forge) = self.forge_for_repo(repo) {
            return forge.account_identity();
        }
        self.viewer_for_repo(repo)
            .map(|(login, _)| perch_core::AccountIdentity::Login(login))
    }

    pub(crate) fn viewer_for_repo(&self, repo: &perch_core::RepoKey) -> Option<(String, String)> {
        if repo.is_local() {
            return self.unscoped_viewer();
        }
        if let Some(forge) = self.forge_for_repo(repo) {
            let perch_forge::ForgeAuthStatus::Connected {
                viewer: Some(login),
            } = forge.auth_status
            else {
                return None;
            };
            let avatar = forge
                .viewer_identity
                .filter(|v| v.login.eq_ignore_ascii_case(&login))
                .and_then(|v| v.avatar_url)
                .unwrap_or_default();
            return Some((login, avatar));
        }
        if self.forge_routing().legacy_public_kind(repo) == Some(perch_core::ForgeKind::GitHub) {
            self.viewer.get()
        } else {
            None
        }
    }

    pub(crate) fn review_repo(
        &self,
        state: crate::review::model::ReviewState,
    ) -> Option<perch_core::RepoKey> {
        state
            .item
            .with(|item| item.as_ref().map(|item| item.subject_repo().clone()))
            .or_else(|| {
                state
                    .pull_request
                    .with(|pr| pr.as_ref().map(|pr| pr.repo.clone()))
            })
            .or_else(|| {
                state
                    .issue
                    .with(|issue| issue.as_ref().map(|issue| issue.repo.clone()))
            })
    }

    pub(crate) fn current_repo(&self) -> Option<perch_core::RepoKey> {
        self.open_item
            .get()
            .and_then(|id| self.item(&id))
            .map(|item| item.subject_repo().clone())
            .or_else(|| self.review.get().and_then(|state| self.review_repo(state)))
    }

    pub(crate) fn review_viewer(
        &self,
        state: crate::review::model::ReviewState,
    ) -> Option<(String, String)> {
        self.review_repo(state).map_or_else(
            || self.unscoped_viewer(),
            |repo| self.viewer_for_repo(&repo),
        )
    }

    pub(crate) fn current_viewer(&self) -> Option<(String, String)> {
        self.current_repo().map_or_else(
            || self.unscoped_viewer(),
            |repo| self.viewer_for_repo(&repo),
        )
    }

    fn unscoped_forge_viewer(&self) -> Option<(perch_core::ForgeId, String, String)> {
        self.forges.with(|forges| {
            forges.iter().find_map(|forge| {
                let perch_forge::ForgeAuthStatus::Connected {
                    viewer: Some(login),
                } = &forge.auth_status
                else {
                    return None;
                };
                let avatar = forge
                    .viewer_identity
                    .as_ref()
                    .filter(|v| v.login.eq_ignore_ascii_case(login))
                    .and_then(|v| v.avatar_url.clone())
                    .unwrap_or_default();
                Some((forge.id.clone(), login.clone(), avatar))
            })
        })
    }

    fn unscoped_viewer(&self) -> Option<(String, String)> {
        if self.forges.with(Vec::is_empty) {
            return self.viewer.get();
        }
        self.unscoped_forge_viewer()
            .map(|(_, login, avatar)| (login, avatar))
    }

    pub(crate) fn current_viewer_avatar(&self, url: &str) -> Option<CachedAvatar> {
        if let Some(repo) = self.current_repo().filter(|r| !r.is_local()) {
            return self.avatar_for_repo(Some(repo.as_str()), url);
        }
        if let Some((account, _, avatar)) = self.unscoped_forge_viewer() {
            if avatar != url || url.is_empty() {
                return None;
            }
            let key = format!("account:{account}\0{url}");
            if let Some(image) = self.avatars.with(|cache| cache.get(&key).cloned()) {
                return Some(image);
            }
        }
        self.avatar_for_repo(None, url)
    }

    pub fn avatar_for(&self, url: &str) -> Option<CachedAvatar> {
        self.avatar_for_repo(
            self.current_repo()
                .as_ref()
                .map(perch_core::RepoKey::as_str),
            url,
        )
    }

    pub fn avatar_for_repo(&self, repo: Option<&str>, url: &str) -> Option<CachedAvatar> {
        if url.is_empty() {
            return None;
        }
        let parsed_repo = repo.and_then(|r| r.parse::<perch_core::RepoKey>().ok());
        // Fast path: check repo-scoped key first so a cache hit avoids reading
        // `repos`/`forges` signals and formatting an account fallback key.
        let key = parsed_repo
            .as_ref()
            .map(|repo| format!("{}\0{url}", repo.canonical()));
        if let Some(hit) = self
            .avatars
            .with(|m| m.get(key.as_deref().unwrap_or(url)).cloned())
        {
            return Some(hit);
        }
        let account = match parsed_repo.as_ref() {
            Some(repo) => self.forge_for_repo(repo).map(|f| f.id),
            None if repo.is_none() => self.forges.with(|forges| {
                let mut viewers = forges.iter().filter(|f| {
                    f.viewer_identity
                        .as_ref()
                        .is_some_and(|v| v.avatar_url.as_deref() == Some(url))
                });
                let first = viewers.next()?;
                viewers.next().is_none().then(|| first.id.clone())
            }),
            None => None,
        };
        let account_key = account.map(|account| format!("account:{account}\0{url}"));
        self.avatars.with(|m| {
            account_key
                .as_deref()
                .and_then(|k| m.get(k))
                .or_else(|| key.is_some().then(|| m.get(url)).flatten())
                .cloned()
        })
    }
}

fn avatar_key(repo: Option<&str>, url: &str) -> String {
    match repo.and_then(|r| r.parse::<perch_core::RepoKey>().ok()) {
        Some(repo) => format!("{}\0{url}", repo.canonical()),
        None => url.to_owned(),
    }
}

/// A Browse view's results so far.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BrowsePage {
    pub discovery_limited: bool,
    pub hits: Vec<perch_core::SearchHit>,
    /// Whether Show more has anything to show.
    pub next_cursor: Option<String>,
    /// How many pages `hits` is.
    pub pages: u32,
    /// Why the last search didn't answer. The results before it stay.
    pub error: Option<String>,
    /// A refetch's first page that would move the rows, and its `more`,
    /// until the reader asks for it.
    pub held: Option<perch_forge::BrowsePage>,
}

impl BrowsePage {
    /// Take what a search answered. The first page replaces what is
    /// shown, unless a poll's refetch would add, remove or reorder the
    /// rows, which waits behind the pill; a change inside a row goes
    /// straight in. A later page is added when it is the next one.
    fn take(&mut self, page: u32, poll: bool, result: Result<perch_forge::BrowsePage, String>) {
        let found = match result {
            Ok(found) => found,
            Err(message) => {
                if page > 1
                    && (message.contains("cursor")
                        || message.to_ascii_lowercase().contains("account changed"))
                {
                    self.next_cursor = None;
                    self.pages = 0;
                    self.held = None;
                }
                self.error = Some(message);
                return;
            }
        };
        self.error = None;
        if page == 1 {
            let first = (found.hits.len()).min(self.hits.len());
            let same_rows = self.hits.len() >= found.hits.len()
                && self.hits[..first]
                    .iter()
                    .map(hit_key)
                    .eq(found.hits.iter().map(hit_key));
            if poll && self.pages > 0 && !same_rows {
                self.held = Some(found);
            } else if poll && same_rows && self.pages > 1 {
                self.discovery_limited |= found.discovery_limited;
                self.hits.splice(..first, found.hits);
                self.held = None;
            } else {
                self.discovery_limited = found.discovery_limited;
                self.hits = found.hits;
                self.next_cursor = found.next_cursor;
                self.pages = 1;
                self.held = None;
            }
        } else if page == self.pages + 1 {
            self.discovery_limited |= found.discovery_limited;
            let known: HashSet<_> = self.hits.iter().map(hit_key).collect();
            self.hits.extend(
                found
                    .hits
                    .into_iter()
                    .filter(|hit| !known.contains(&hit_key(hit))),
            );
            self.next_cursor = found.next_cursor;
            self.pages = page;
        }
    }

    /// Put up what a poll's refetch was holding back.
    fn show_held(&mut self) {
        if let Some(page) = self.held.take() {
            self.discovery_limited = page.discovery_limited;
            self.hits = page.hits;
            self.next_cursor = page.next_cursor;
            self.pages = 1;
        }
    }

    /// Reconcile both the shown hits and any held refetch against fresher
    /// subject state Perch has learned directly.
    fn reconcile(&mut self, mut update: impl FnMut(&mut perch_core::SearchHit) -> bool) -> bool {
        let mut changed = false;
        for hit in &mut self.hits {
            changed |= update(hit);
        }
        if let Some(held) = self.held.as_mut() {
            for hit in &mut held.hits {
                changed |= update(hit);
            }
        }
        changed
    }
}

/// A search result's identity: its repository and number.
fn hit_key(hit: &perch_core::SearchHit) -> perch_core::SubjectKey {
    perch_core::SubjectKey::new(hit.repo.clone(), hit.kind, hit.number)
}

pub(crate) fn subject_key(subject: &perch_core::ItemSubject) -> perch_core::SubjectKey {
    perch_core::SubjectKey::new(subject.repo().clone(), subject.kind(), subject.number())
}

fn apply_items_to_hits(
    hits: &mut [perch_core::SearchHit],
    keys: &HashSet<perch_core::SubjectKey>,
    items: &[Item],
) {
    for item in items {
        let Some(subject) = item.subject.as_ref() else {
            continue;
        };
        if !keys.contains(&subject_key(subject)) {
            continue;
        }
        for hit in hits.iter_mut() {
            hit.apply_subject(subject, false);
        }
    }
}

fn apply_threads_to_hits(
    hits: &mut [perch_core::SearchHit],
    keys: &HashSet<perch_core::SubjectKey>,
    threads: &[Thread],
) {
    for thread in threads {
        if thread.subject_snapshot.is_none() {
            continue;
        }
        let Some((kind, number)) = thread.subject_identity() else {
            continue;
        };
        let key = perch_core::SubjectKey::new(thread.repository.key.clone(), kind, number);
        if !keys.contains(&key) {
            continue;
        }
        for hit in hits.iter_mut() {
            hit.apply_thread(thread);
        }
    }
}

/// Activity as the backend sends it, by item.
fn by_item(activity: Vec<perch_core::ItemActivity>) -> HashMap<String, perch_core::ItemActivity> {
    activity
        .into_iter()
        .map(|a| (a.item_id.clone(), a))
        .collect()
}

/// How long a toast takes to fade out once it is taken down. Zero under
/// test, where no timer runs to end the fade.
pub(crate) const TOAST_FADE: Duration = Duration::from_millis(if cfg!(test) { 0 } else { 180 });

/// How long a full slide takes. The headless harness never runs a
/// timer, so under test it moves at once.
const SLIDE_DURATION: Duration = Duration::from_millis(if cfg!(test) { 0 } else { 200 });

/// Where a slide from `from` to `to` has got to, `t` of the way through
/// its time: fast at first and settling, as the system's sidebars do.
fn slide_at(from: f64, to: f64, t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    from + (to - from) * (1.0 - (1.0 - t).powi(3))
}

/// Slide a drawer or description open or shut. `slide` is the fraction
/// open while moving and None at rest. A new run supersedes the last.
pub(crate) fn slide_to(
    is_open: RwSignal<bool>,
    slide: RwSignal<Option<f64>>,
    runs: RwSignal<u64>,
    open: bool,
) {
    if is_open.get_untracked() == open {
        return;
    }
    let run = runs.get_untracked() + 1;
    runs.set(run);
    if SLIDE_DURATION.is_zero() {
        slide.set(None);
        is_open.set(open);
        return;
    }
    // From where it is, which is part way when a slide is cut short.
    let rest = if open { 0.0 } else { 1.0 };
    let from = slide.get_untracked().unwrap_or(rest);
    let to = 1.0 - rest;
    // The slide first, so the drawer is never out of the tree between
    // the two writes.
    slide.set(Some(from));
    is_open.set(open);
    // A slide cut short has less far to go, and takes less time.
    let length = SLIDE_DURATION.mul_f64((to - from).abs());
    slide_on(
        slide,
        runs,
        run,
        from,
        to,
        std::time::Instant::now(),
        length,
    );
}

/// Move along on the next frame, and again until the slide finishes.
fn slide_on(
    slide: RwSignal<Option<f64>>,
    runs: RwSignal<u64>,
    run: u64,
    from: f64,
    to: f64,
    started: std::time::Instant,
    length: Duration,
) {
    let step = move |_| {
        if runs.try_get_untracked() != Some(run) {
            return;
        }
        let t = started.elapsed().as_secs_f64() / length.as_secs_f64().max(f64::EPSILON);
        if t >= 1.0 {
            slide.set(None);
        } else {
            slide.set(Some(slide_at(from, to, t)));
            slide_on(slide, runs, run, from, to, started, length);
        }
    };
    // With no window to take a frame from, a timer at about a frame.
    if floem::action::exec_after_animation_frame(step) == floem::action::TimerToken::INVALID {
        floem::action::exec_after(Duration::from_millis(16), step);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::model::ReviewState;
    use perch_core::{
        CheckState, Checks, MergeMethods, MergeState, MergeableState, PullRequest,
        PullRequestOverview, PullReviewEvent, Reason, Repository, RepositoryPermission, Review,
        Subject, SubjectKind,
    };

    /// A review with an item open, by id.
    fn review_of(id: &str) -> ReviewState {
        let review = ReviewState::new();
        let mut item = Item::new(
            &"slatedb/slatedb".parse().unwrap(),
            "2026-09-18T09:59:00Z".parse().unwrap(),
        );
        item.id = id.into();
        review.item.set(Some(Arc::new(item)));
        review
    }

    fn pull_request(number: u64, head_sha: &str, state: &str) -> PullRequest {
        PullRequest {
            number,
            title: format!("pull {number}"),
            html_url: format!("https://github.com/slatedb/slatedb/pull/{number}"),
            author_account: None,
            author_login: "u".into(),
            author_avatar_url: String::new(),
            head_sha: head_sha.into(),
            head_ref: "feature".into(),
            base_sha: "base".into(),
            base_ref: "main".into(),
            draft: false,
            merged: false,
            state: state.into(),
            additions: 0,
            deletions: 0,
            changed_files: 0,
            repo: "slatedb/slatedb".parse().unwrap(),
            diff_refs: None,
            head_repo: Some("slatedb/slatedb".parse().unwrap()),
            updated_at: None,
            review_requested: false,
            checks: None,
            review_decision: None,
            merged_at: None,
            merged_by: None,
            closed_at: None,
            requested_reviewers: Vec::new(),
            milestone: None,
            labels: Vec::new(),
            assignees: Vec::new(),
        }
    }

    fn pull_request_overview(head_sha: &str) -> Arc<PullRequestOverview> {
        Arc::new(PullRequestOverview {
            head_sha: head_sha.into(),
            mergeable: MergeableState::Mergeable,
            merge_state: MergeState::Clean,
            review_decision: None,
            viewer_can_merge_as_admin: false,
            viewer_can_merge: None,
            viewer_can_update_change: None,
            viewer_permission: Some(RepositoryPermission::Write),
            squash_message: Default::default(),
            merge_message: Default::default(),
            cross_repository: false,
            maintainer_can_modify: false,
            allowed_merge_methods: MergeMethods {
                merge: true,
                squash: true,
                rebase: true,
            },
            auto_merge_allowed: None,
            auto_merge_enabled: false,
            checks: Checks {
                state: CheckState::Passing,
                url: None,
                runs: Vec::new(),
            },
        })
    }

    fn review_of_pull(id: &str, number: u64, head_sha: &str) -> ReviewState {
        let review = review_of(id);
        review
            .pull_request
            .set(Some(Arc::new(pull_request(number, head_sha, "open"))));
        review
    }

    /// What the backend sends for an item on the open: `src/x.rs` at `b1`
    /// viewed, with two runs revealed in it.
    fn viewed_ready(item_id: &str, reveals: Vec<(u32, u32)>) -> Event {
        let key = ("src/x.rs".to_string(), "b1".to_string());
        Event::ViewedReady {
            item_id: item_id.into(),
            viewed: Arc::new([key.clone()].into_iter().collect()),
            reveals: Some(Arc::new(if reveals.is_empty() {
                HashMap::new()
            } else {
                [(key, reveals)].into_iter().collect()
            })),
        }
    }

    #[test]
    fn a_public_gitlab_link_before_forges_arrive_uses_only_its_web_dialect() {
        let app = AppState::new();
        app.viewer.set(Some(("hub-user".into(), String::new())));
        let repo = perch_core::RepoKey::new("gitlab.com", "team/nested/project").unwrap();
        assert_eq!(
            app.subject_web_url(&repo, perch_core::ItemKind::PullRequest, 2)
                .as_deref(),
            Some("https://gitlab.com/team/nested/project/-/merge_requests/2")
        );
        assert!(app.forge_routing().capabilities(&repo).is_empty());
        assert_eq!(app.viewer_for_repo(&repo), None);

        let review = ReviewState::new();
        let mut pull = pull_request(2, "sha", "open");
        pull.repo = repo;
        review.pull_request.set(Some(Arc::new(pull)));
        assert!(!review.supports(perch_forge::ForgeCapabilities::MERGE_ADMIN_BYPASS));
    }

    #[test]
    fn remote_client_overlay_preserves_unique_routes_and_real_settings_take_precedence() {
        use crate::client_settings::{alone, merge, Local};
        use perch_forge::{ForgeAuthStatus, ForgeCapabilities as Cap, ForgeSummary};
        let app = AppState::new();
        let local = Local::of("[remote]\nhost='engine'".into());
        let repo: perch_core::RepoKey = "review.example/team/repo".parse().unwrap();
        let account = ForgeSummary {
            id: perch_core::ForgeId::new("lab").unwrap(),
            host: repo.host().into(),
            kind: perch_core::ForgeKind::GitLab,
            web_base_path: Some("/lab".into()),
            plain_http: false,
            capabilities: Cap::REACTIONS,
            experimental: false,
            auth_status: ForgeAuthStatus::Connected {
                viewer: Some("reader".into()),
            },
            viewer_identity: None,
        };
        let overlay = alone("client.toml".into(), &local);
        app.apply(Event::Settings(Box::new(overlay.clone())));
        app.apply(Event::Forges(perch_forge::ForgeSnapshot::from_summaries(
            vec![account.clone()],
        )));
        let assert_routed = || {
            assert_eq!(app.viewer_for_repo(&repo).unwrap().0, "reader");
            assert!(app.repo_supports(&repo, Cap::REACTIONS));
            assert_eq!(
                app.subject_web_url(&repo, perch_core::ItemKind::PullRequest, 13)
                    .as_deref(),
                Some("https://review.example/lab/team/repo/-/merge_requests/13")
            );
        };
        assert_routed();
        let broken = crate::backend::SettingsFile {
            config: None,
            error: Some("invalid engine config".into()),
            client_overlay_only: false,
            ..overlay.clone()
        };
        app.apply(Event::Settings(Box::new(merge(broken.clone(), &local))));
        assert_routed();
        let sibling = ForgeSummary {
            id: perch_core::ForgeId::new("other").unwrap(),
            ..account.clone()
        };
        app.apply(Event::Forges(perch_forge::ForgeSnapshot::from_summaries(
            vec![account.clone(), sibling],
        )));
        assert!(app.viewer_for_repo(&repo).is_none());
        assert!(!app.repo_supports(&repo, Cap::REACTIONS));
        app.apply(Event::Forges(perch_forge::ForgeSnapshot::from_summaries(
            vec![account.clone()],
        )));
        // Engine routing now travels on Event::Forges via ForgeSnapshot, including
        // empty/rejected declarations while stale summaries might otherwise look unique.
        for config in [
            "",
            "[forge.providers.lab]\nkind='gitlab'\nhost='review.example'\nssh_port=0",
        ] {
            let parsed = perch_core::Config::parse(config).unwrap();
            let routes = perch_core::ForgeRoutes::new(&parsed.resolved_forges(), &parsed);
            let engine = crate::backend::SettingsFile {
                config: Some(Arc::new(parsed.to_client_config())),
                error: None,
                ..broken.clone()
            };
            app.apply(Event::Settings(Box::new(merge(engine, &local))));
            app.apply(Event::Forges(perch_forge::ForgeSnapshot::new(
                vec![account.clone()],
                Some(routes),
            )));
            assert!(app.forge_for_repo(&repo).is_none());
            assert!(app.viewer_for_repo(&repo).is_none());
            assert!(!app.repo_supports(&repo, Cap::REACTIONS));
        }
    }

    #[test]
    fn a_new_window_keeps_the_engines_definitive_empty_forge_list() {
        let source = AppState::new();
        let new = AppState::new();
        let repo = perch_core::RepoKey::github("team/project").unwrap();
        assert!(new.repo_supports(&repo, perch_forge::ForgeCapabilities::DRAFT_TOGGLE));
        source.apply(Event::Forges(perch_forge::ForgeSnapshot::empty()));
        new.seed_from(&source, &source);
        assert!(!new.repo_supports(&repo, perch_forge::ForgeCapabilities::DRAFT_TOGGLE));
        assert_eq!(new.forge_kind_for_repo(&repo), None);
    }

    #[test]
    fn review_capabilities_track_the_selected_account_and_mounted_subject_urls() {
        use perch_core::{ForgeKind, ItemKind, RepoKey};
        use perch_forge::{ForgeAuthStatus, ForgeCapabilities as Cap, ForgeSummary};

        let app = AppState::new();
        let repo: RepoKey = "code.example:9443/team/sub/repo".parse().unwrap();
        let config = perch_core::Config::parse(
            r#"
            [forge.providers.fallback]
            kind = "gitlab"
            host = "code.example:9443"
            default = true
            [forge.providers.team]
            kind = "gitlab"
            host = "code.example:9443"
            owners = ["team"]
            web_base_path = "/lab"
            api_url = "http://code.example:9443/lab/api/v4"
        "#,
        )
        .unwrap();
        let routes = perch_core::ForgeRoutes::new(&config.resolved_forges(), &config);
        app.settings_file.set(Some(crate::backend::SettingsFile {
            path: Default::default(),
            config: Some(Arc::new(config.to_client_config())),
            error: None,
            present: Default::default(),
            warnings: vec![],
            knowledge_problems: Default::default(),
            client_overlay_only: false,
            editable_providers: Default::default(),
            detected_cli_hosts: Vec::new(),
        }));
        let summary = |id: &str, caps| ForgeSummary {
            id: perch_core::ForgeId::new(id).unwrap(),
            kind: ForgeKind::GitLab,
            host: "code.example:9443".into(),
            web_base_path: (id == "team").then(|| "/lab".into()),
            plain_http: id == "team",
            capabilities: caps,
            experimental: false,
            auth_status: ForgeAuthStatus::Connected { viewer: None },
            viewer_identity: None,
        };

        let state = crate::review::model::ReviewState::new().with_forges(app);
        let mut pull = pull_request(7, "head", "open");
        pull.repo = repo.clone();
        state.pull_request.set(Some(Arc::new(pull)));
        let reactions = floem::reactive::Memo::new(move |_| state.supports(Cap::REACTIONS));
        assert!(!reactions.get());
        let sibling = summary("fallback", Cap::all());
        app.apply(Event::Forges(perch_forge::ForgeSnapshot::new(
            vec![sibling.clone(), summary("team", Cap::REACTIONS)],
            Some(routes.clone()),
        )));
        assert!(reactions.get());
        assert_eq!(state.forge_name(), "GitLab");
        assert!(!state.supports(Cap::BATCH_REVIEWS));
        assert_eq!(
            app.subject_web_url(&repo, ItemKind::PullRequest, 7)
                .as_deref(),
            Some("http://code.example:9443/lab/team/sub/repo/-/merge_requests/7")
        );
        assert_eq!(
            app.subject_web_url(&repo, ItemKind::Issue, 7).as_deref(),
            Some("http://code.example:9443/lab/team/sub/repo/-/issues/7")
        );
        app.apply(Event::Forges(perch_forge::ForgeSnapshot::new(
            vec![sibling.clone(), summary("team", Cap::CI_CHECKS)],
            Some(routes.clone()),
        )));
        assert!(!reactions.get());
        assert!(state.supports(Cap::CI_CHECKS));
        app.apply(Event::Forges(perch_forge::ForgeSnapshot::new(
            vec![sibling],
            Some(routes),
        )));
        assert!(app.forge_capabilities_for(&repo).is_empty());
        assert!(!state.supports(Cap::CI_CHECKS));
        assert_eq!(
            app.subject_web_url(
                &"looks-like-gitlab.example/o/r".parse().unwrap(),
                ItemKind::PullRequest,
                7
            ),
            None
        );
        assert!(app
            .forge_capabilities_for(&"local/o".parse().unwrap())
            .is_empty());
    }

    #[test]
    fn verified_viewers_and_their_avatars_follow_the_repository_owner_on_a_shared_host() {
        let state = AppState::new();
        let config=perch_core::Config::parse("[forge.providers.personal]\nkind='github'\nhost='github.com'\ndefault=true\n[forge.providers.company]\nkind='github'\nhost='github.com'\nowners=['team']").unwrap();
        let routes = perch_core::ForgeRoutes::new(&config.resolved_forges(), &config);
        state.settings_file.set(Some(crate::backend::SettingsFile {
            path: Default::default(),
            config: Some(Arc::new(config.to_client_config())),
            error: None,
            present: Default::default(),
            warnings: vec![],
            knowledge_problems: Default::default(),
            client_overlay_only: false,
            editable_providers: Default::default(),
            detected_cli_hosts: Vec::new(),
        }));
        let account = |id: &str, login: &str| perch_forge::ForgeSummary {
            id: perch_core::ForgeId::new(id).unwrap(),
            kind: perch_core::ForgeKind::GitHub,
            host: "github.com".into(),
            web_base_path: None,
            plain_http: false,
            capabilities: perch_forge::ForgeCapabilities::empty(),
            experimental: false,
            auth_status: perch_forge::ForgeAuthStatus::Connected {
                viewer: Some(login.into()),
            },
            viewer_identity: Some(perch_forge::ViewerIdentity {
                bitbucket_account: None,
                login: login.into(),
                name: None,
                avatar_url: Some("https://avatar/me".into()),
            }),
        };
        let personal = account("personal", "outside");
        let company = account("company", "inside");
        state.apply(Event::Forges(perch_forge::ForgeSnapshot::new(
            vec![personal.clone(), company.clone()],
            Some(routes),
        )));
        for (account, repo, login, bytes) in [
            (personal, "mars/app", "outside", vec![1]),
            (company, "team/app", "inside", vec![2]),
        ] {
            state.apply(Event::Avatar {
                repo: None,
                account: Some(account.id),
                is_app_avatar: false,
                url: "https://avatar/me".into(),
                bytes: Arc::from(bytes.as_slice()),
            });
            assert_eq!(
                state.viewer_for_repo(&repo.parse().unwrap()).unwrap().0,
                login
            );
            assert_eq!(
                state
                    .avatar_for_repo(Some(repo), "https://avatar/me")
                    .unwrap()
                    .bytes
                    .as_ref(),
                bytes.as_slice()
            );
        }
        assert_eq!(
            state
                .avatar_for_repo(Some("mars/app"), "https://avatar/me")
                .unwrap()
                .bytes
                .as_ref(),
            &[1]
        );
        assert!(state.avatar_for_repo(None, "https://avatar/me").is_none());
        assert_eq!(state.current_viewer().unwrap().0, "outside");
        assert_eq!(
            state
                .current_viewer_avatar("https://avatar/me")
                .unwrap()
                .bytes
                .as_ref(),
            &[1]
        );
        assert!(state
            .viewer_for_repo(&"elsewhere.example/team/app".parse().unwrap())
            .is_none());
    }

    fn notification(id: &str, unread: bool) -> Thread {
        Thread {
            id: id.into(),
            forge: None,
            unread,
            local_unread: false,
            local_read: false,
            restored_at: None,
            pinned_at: None,
            reason: Reason::Mention,
            updated_at: "2026-09-19T12:00:00Z".parse().unwrap(),
            last_read_at: (!unread).then(|| "2026-09-19T11:00:00Z".parse().unwrap()),
            subject: Subject {
                title: format!("Notification {id}"),
                kind: SubjectKind::Issue,
                url: Some(format!("https://api.github.com/repos/org/repo/issues/{id}")),
                latest_comment_url: None,
            },
            repository: Repository {
                key: "org/repo".parse().unwrap(),
                owner_avatar_url: String::new(),
            },
            subject_snapshot: None,
            run_snapshot: None,
            snoozed_until: None,
            check_verdict: None,
        }
    }

    fn review_ready(item_id: &str, navigation_id: u64) -> Event {
        review_ready_at_scope(item_id, navigation_id, navigation_id)
    }

    fn review_ready_at_scope(item_id: &str, navigation_id: u64, scope_gen: u64) -> Event {
        let mut item = Item::new(
            &"slatedb/slatedb".parse().unwrap(),
            "2026-09-18T09:59:00Z".parse().unwrap(),
        );
        item.id = item_id.into();
        Event::ReviewReady {
            navigation_id,
            scope_gen,
            item: Arc::new(item),
            pull_request: None,
            scope: perch_git::Scope::Branch,
            files: Arc::new(Vec::new()),
            tree: Arc::new(Vec::new()),
            stale_head: None,
            offline: true,
            shown_early: false,
        }
    }

    fn historical_summary(group_id: &str) -> crate::review::model::ReviewGroupSummary {
        let created_at = "2026-09-19T12:00:00Z".parse().unwrap();
        crate::review::model::ReviewGroupSummary {
            group: perch_core::ReviewGroup {
                id: group_id.into(),
                item_id: "wt".into(),
                snapshot_id: "snapshot".into(),
                number: 2,
                status: perch_core::ReviewGroupStatus::Completed,
                new_findings: 0,
                still_present: 0,
                verified_fixed: 0,
                not_verified: 0,
                created_at,
                started_at: Some(created_at),
                ended_at: Some(created_at),
                instructions: None,
            },
            snapshot: perch_core::ReviewSnapshot {
                id: "snapshot".into(),
                item_id: "wt".into(),
                repository: "slatedb/slatedb".into(),
                branch_label: Some("feature".into()),
                requested_base_ref: "main".into(),
                base_tip_sha: "base".into(),
                merge_base_sha: "merge-base".into(),
                head_sha: "head".into(),
                dirty_edits_excluded: false,
                retention_key: "snapshot".into(),
                retained_ref: None,
                manifest_path: None,
                diff_path: None,
                created_at,
                worktree_parent_sha: None,
            },
            attempts: Vec::new(),
        }
    }

    #[test]
    fn a_notifications_event_replaces_the_inbox_in_github_order_and_keeps_read_threads() {
        let app = AppState::new();
        app.apply(Event::Notifications(vec![
            notification("2", false),
            notification("1", true),
        ]));
        let notifications = app.notifications.get();
        assert_eq!(
            notifications
                .iter()
                .map(|thread| thread.id.as_str())
                .collect::<Vec<_>>(),
            ["2", "1"]
        );
        assert!(!notifications[0].unread);
        assert!(notifications[1].unread);
    }

    fn showing_notifications(app: &AppState) {
        app.item_filters.update(|f| f.tab = SidebarTab::Inbox);
    }

    fn ids(threads: &[Thread]) -> Vec<&str> {
        threads.iter().map(|thread| thread.id.as_str()).collect()
    }

    #[test]
    fn the_first_poll_replaces_the_cached_inbox_outright() {
        let app = AppState::new();
        showing_notifications(&app);
        app.apply(Event::Notifications(vec![notification("1", true)]));
        app.apply(Event::NotificationsPolled(vec![
            notification("2", true),
            notification("1", true),
        ]));
        assert_eq!(ids(&app.notifications.get()), ["2", "1"]);
        assert_eq!(app.held_back_news(), None);
    }

    #[test]
    fn a_poll_that_would_move_the_inbox_waits_to_be_asked_for() {
        let app = AppState::new();
        showing_notifications(&app);
        app.apply(Event::NotificationsPolled(vec![notification("1", true)]));

        app.apply(Event::NotificationsPolled(vec![
            notification("3", true),
            notification("2", true),
            notification("1", true),
        ]));
        assert_eq!(ids(&app.notifications.get()), ["1"]);
        assert_eq!(app.held_back_news().as_deref(), Some("2 new notifications"));

        app.show_held_back();
        assert_eq!(ids(&app.notifications.get()), ["3", "2", "1"]);
        assert_eq!(app.held_back_news(), None);
    }

    #[test]
    fn a_poll_that_only_changes_rows_in_place_goes_straight_in() {
        let app = AppState::new();
        showing_notifications(&app);
        app.apply(Event::NotificationsPolled(vec![notification("1", true)]));
        app.apply(Event::NotificationsPolled(vec![notification("1", false)]));
        assert!(!app.notifications.get()[0].unread);
        assert_eq!(app.held_back_news(), None);
    }

    #[test]
    fn a_reordered_inbox_is_news_without_new_rows() {
        let app = AppState::new();
        showing_notifications(&app);
        app.apply(Event::NotificationsPolled(vec![
            notification("1", true),
            notification("2", true),
        ]));
        app.apply(Event::NotificationsPolled(vec![
            notification("2", true),
            notification("1", true),
        ]));
        assert_eq!(ids(&app.notifications.get()), ["1", "2"]);
        assert_eq!(app.held_back_news().as_deref(), Some("New activity"));
    }

    #[test]
    fn what_the_reader_does_sends_the_whole_inbox_and_ends_the_wait() {
        let app = AppState::new();
        showing_notifications(&app);
        app.apply(Event::NotificationsPolled(vec![notification("1", true)]));
        app.apply(Event::NotificationsPolled(vec![
            notification("2", true),
            notification("1", true),
        ]));
        app.apply(Event::Notifications(vec![
            notification("2", true),
            notification("1", false),
        ]));
        assert_eq!(ids(&app.notifications.get()), ["2", "1"]);
        assert_eq!(app.held_back_news(), None);
    }

    #[test]
    fn a_poll_of_a_list_not_on_screen_goes_straight_in() {
        let app = AppState::new();
        app.item_filters.update(|f| f.tab = SidebarTab::Worktrees);
        app.apply(Event::NotificationsPolled(vec![notification("1", true)]));
        app.apply(Event::NotificationsPolled(vec![
            notification("2", true),
            notification("1", true),
        ]));
        assert_eq!(ids(&app.notifications.get()), ["2", "1"]);
    }

    fn hit(number: u64, title: &str) -> perch_core::SearchHit {
        perch_core::SearchHit {
            kind: perch_core::ItemKind::PullRequest,
            repo: "a/b".parse().unwrap(),
            number,
            title: title.into(),
            state: "open".into(),
            state_reason: None,
            draft: false,
            merged: false,
            author_login: "u".into(),
            author_avatar_url: String::new(),
            created_at: None,
            updated_at: "2026-09-20T10:00:00Z".parse().unwrap(),
            html_url: String::new(),
        }
    }

    fn found(
        hits: Vec<perch_core::SearchHit>,
        more: bool,
    ) -> Result<perch_forge::BrowsePage, String> {
        Ok(perch_forge::BrowsePage {
            discovery_limited: false,
            hits,
            next_cursor: more.then(|| "next".to_owned()),
        })
    }

    fn numbers(page: &BrowsePage) -> Vec<u64> {
        page.hits.iter().map(|hit| hit.number).collect()
    }

    /// A view's first page goes straight in; a poll's refetch that would
    /// move the rows waits behind the pill, and one that changes only
    /// inside a row doesn't; Show more adds the next page; a failure
    /// keeps what was there.
    #[test]
    fn a_browse_view_holds_back_a_refetch_that_moves_its_rows() {
        let mut page = BrowsePage::default();
        page.take(1, false, found(vec![hit(1, "one"), hit(2, "two")], true));
        assert_eq!(numbers(&page), [1, 2]);
        assert!(page.next_cursor.is_some());

        page.take(2, false, found(vec![hit(3, "three")], false));
        assert_eq!(numbers(&page), [1, 2, 3]);
        assert_eq!(page.pages, 2);
        page.take(2, false, found(vec![hit(9, "late")], false));
        assert_eq!(
            numbers(&page),
            [1, 2, 3],
            "a page already taken is not taken again"
        );

        page.take(
            1,
            true,
            found(vec![hit(1, "one, renamed"), hit(2, "two")], true),
        );
        assert_eq!(
            page.hits[0].title, "one, renamed",
            "a change inside a row goes in"
        );
        assert_eq!(numbers(&page), [1, 2, 3], "and the later page stays");
        assert!(page.held.is_none());

        let mut limited = found(vec![hit(4, "four"), hit(1, "one"), hit(2, "two")], true).unwrap();
        limited.discovery_limited = true;
        page.take(1, true, Ok(limited));
        assert!(
            !page.discovery_limited,
            "the notice belongs to the displayed results"
        );
        assert_eq!(numbers(&page), [1, 2, 3], "the rows stay put");
        assert!(page.held.is_some());
        page.show_held();
        assert_eq!(numbers(&page), [4, 1, 2]);
        assert!(page.discovery_limited);
        assert_eq!(page.pages, 1);

        page.take(1, false, Err("Offline".into()));
        assert_eq!(page.error.as_deref(), Some("Offline"));
        assert_eq!(numbers(&page), [4, 1, 2], "the last results stay");
        page.take(1, false, found(vec![hit(5, "five")], false));
        assert!(page.error.is_none());
        assert_eq!(
            numbers(&page),
            [5],
            "picking the view again takes what it finds"
        );
    }

    #[test]
    fn browse_pages_and_pending_responses_are_retired_on_account_changes() {
        let app = AppState::new();
        let result = |revision| Event::BrowseResults {
            account_revision: revision,
            query: "search".into(),
            page: 1,
            poll: false,
            cursor: None,
            result: found(vec![hit(2, "old account")], true).map(Box::new),
        };
        app.apply(result(0));
        assert_eq!(app.browse.get_untracked().len(), 1);
        app.apply(Event::Forges(perch_forge::ForgeSnapshot::empty()));
        app.apply(result(0));
        assert!(app.browse.get_untracked().is_empty());
        app.apply(result(1));
        let mut shown = (*app.browse.get_untracked().remove("search").unwrap()).clone();
        shown.take(
            2,
            false,
            Err("invalid request: expired GitLab mention browse cursor".into()),
        );
        assert!(shown.next_cursor.is_none());
        shown.take(1, true, found(vec![hit(3, "current")], true));
        assert_eq!(numbers(&shown), [3]);
    }

    #[test]
    fn the_pill_counts_new_browse_results() {
        let app = AppState::new();
        app.item_filters.update(|f| {
            f.tab = SidebarTab::Browse;
            f.browse.view = crate::items::BrowseView::Yours;
        });
        let query = app.browse_query().unwrap();
        let result = |hits, poll| Event::BrowseResults {
            account_revision: 0,
            cursor: None,
            query: query.clone(),
            page: 1,
            poll,
            result: found(hits, false).map(Box::new),
        };
        app.apply(result(vec![hit(1, "one")], false));
        assert_eq!(app.held_back_news(), None);
        app.apply(result(vec![hit(2, "two"), hit(1, "one")], true));
        assert_eq!(app.held_back_news().as_deref(), Some("1 new result"));
        app.show_held_back();
        assert_eq!(app.held_back_news(), None);
        assert_eq!(app.browse.with(|all| numbers(&all[&query])), [2, 1]);
    }

    #[test]
    fn merged_pull_request_updates_browse_rows_and_survives_lagging_search_polls() {
        let app = AppState::new();
        let review = ReviewState::new();
        app.review.set(Some(review));
        app.item_filters.update(|f| {
            f.tab = SidebarTab::Browse;
            f.browse.view = crate::items::BrowseView::Yours;
        });
        let query = app.browse_query().unwrap();
        let browse_event = |hits, poll| Event::BrowseResults {
            account_revision: 0,
            cursor: None,
            query: query.clone(),
            page: 1,
            poll,
            result: found(hits, false).map(Box::new),
        };

        // Load page 1 and hold a newer poll that also includes PR #1 as open.
        app.apply(browse_event(vec![hit(1, "one")], false));
        app.apply(browse_event(vec![hit(2, "two"), hit(1, "one")], true));
        assert_eq!(app.held_back_news().as_deref(), Some("1 new result"));

        // Merge PR #1 and send both Items and PullRequestUpdated, as the backend does.
        let mut merged = pull_request(1, "head", "closed");
        merged.repo = "a/b".parse().unwrap();
        merged.merged = true;
        merged.updated_at = Some("2026-09-20T10:05:00Z".parse().unwrap());
        let mut item = Item::new(
            &"a/b".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "pr-1".into();
        item.subject = Some(perch_core::ItemSubject::PullRequest(merged.clone()));
        app.apply_with_review(Event::Items(vec![item.clone()]), review);
        app.apply_with_review(
            Event::PullRequestUpdated {
                item_id: item.id.clone(),
                item: Arc::new(item),
                pull_request: Arc::new(merged.clone()),
                merge_attempt_id: Some(1),
            },
            review,
        );

        // Both the shown row and the held refetch row reflect the merge.
        let shown_state = app.browse.with(|all| all[&query].hits[0].subject_state());
        assert_eq!(shown_state, perch_core::SubjectState::PrMerged);
        let held_state = app.browse.with(|all| {
            all[&query]
                .held
                .as_ref()
                .unwrap()
                .hits
                .iter()
                .find(|h| h.number == 1)
                .unwrap()
                .subject_state()
        });
        assert_eq!(held_state, perch_core::SubjectState::PrMerged);

        // Showing the held poll keeps #1 merged.
        app.show_held_back();
        let after_held = app.browse.with(|all| {
            all[&query]
                .hits
                .iter()
                .find(|h| h.number == 1)
                .unwrap()
                .subject_state()
        });
        assert_eq!(after_held, perch_core::SubjectState::PrMerged);

        // A lagging poll whose search index still reports #1 as open must not revert it.
        app.apply(browse_event(vec![hit(2, "two"), hit(1, "one")], true));
        let after_lagging_poll = app.browse.with(|all| {
            all[&query]
                .hits
                .iter()
                .find(|h| h.number == 1)
                .unwrap()
                .subject_state()
        });
        assert_eq!(after_lagging_poll, perch_core::SubjectState::PrMerged);
    }

    #[test]
    fn stale_cached_item_does_not_overwrite_newer_browse_search_hit() {
        let app = AppState::new();
        app.item_filters.update(|f| {
            f.tab = SidebarTab::Browse;
            f.browse.view = crate::items::BrowseView::Yours;
        });
        let query = app.browse_query().unwrap();

        // An older cached item from before the PR was closed externally.
        let mut stale_open = pull_request(1, "head", "open");
        stale_open.repo = "a/b".parse().unwrap();
        stale_open.updated_at = Some("2026-09-20T09:00:00Z".parse().unwrap());
        let mut item = Item::new(
            &"a/b".parse().unwrap(),
            "2026-09-20T08:00:00Z".parse().unwrap(),
        );
        item.id = "pr-1".into();
        item.subject = Some(perch_core::ItemSubject::PullRequest(stale_open));
        app.apply(Event::Items(vec![item]));

        let mut closed_hit = hit(1, "closed externally");
        closed_hit.state = "closed".into();
        closed_hit.updated_at = "2026-09-20T10:00:00Z".parse().unwrap();
        app.apply(Event::BrowseResults {
            account_revision: 0,
            cursor: None,
            query: query.clone(),
            page: 1,
            poll: false,
            result: found(vec![closed_hit], false).map(Box::new),
        });

        let state = app.browse.with(|all| all[&query].hits[0].subject_state());
        assert_eq!(state, perch_core::SubjectState::PrClosed);
    }

    #[test]
    fn issue_update_and_merged_notification_update_browse_rows() {
        let app = AppState::new();
        app.item_filters.update(|f| {
            f.tab = SidebarTab::Browse;
            f.browse.view = crate::items::BrowseView::Yours;
        });
        let query = app.browse_query().unwrap();
        let mut issue_hit = hit(7, "an issue");
        issue_hit.kind = perch_core::ItemKind::Issue;
        app.apply(Event::BrowseResults {
            account_revision: 0,
            cursor: None,
            query: query.clone(),
            page: 1,
            poll: false,
            result: found(vec![hit(1, "a pr"), issue_hit], false).map(Box::new),
        });

        let mut thread = notification("t1", false);
        thread.repository.key = "a/b".parse().unwrap();
        thread.subject.kind = perch_core::SubjectKind::PullRequest;
        thread.subject.url = Some("https://api.github.com/repos/a/b/pulls/1".into());
        thread.subject_snapshot = Some(perch_core::SubjectSnapshot {
            author_login: "u".into(),
            author_account: None,
            author_avatar_url: String::new(),
            state: perch_core::SubjectState::PrMerged,
            churn: None,
            review_requested: false,
            participants: None,
            closed_at: Some("2026-09-20T10:05:00Z".parse().unwrap()),
            closed_by: None,
            at: "2026-09-20T10:05:00Z".parse().unwrap(),
        });
        app.apply(Event::Notifications(vec![thread]));
        assert_eq!(
            app.browse.with(|all| all[&query].hits[0].subject_state()),
            perch_core::SubjectState::PrMerged
        );

        let closed_issue = perch_core::Issue {
            number: 7,
            remote_id: None,
            handle: None,
            title: "an issue".into(),
            body: String::new(),
            reactions: Default::default(),
            viewer_can_update: false,
            state: "closed".into(),
            state_reason: Some("not_planned".into()),
            author_login: "u".into(),
            author_avatar_url: String::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
            comments: 0,
            created_at: None,
            html_url: None,
            updated_at: "2026-09-20T10:06:00Z".parse().unwrap(),
            repo: "a/b".parse().unwrap(),
        };
        let mut issue_item = Item::new(
            &"a/b".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        issue_item.id = "issue-7".into();
        issue_item.subject = Some(perch_core::ItemSubject::Issue(closed_issue.clone()));
        app.apply(Event::IssueUpdated {
            item_id: issue_item.id.clone(),
            item: Arc::new(issue_item),
            issue: Arc::new(closed_issue),
        });
        assert_eq!(
            app.browse.with(|all| all[&query].hits[1].subject_state()),
            perch_core::SubjectState::IssueNotPlanned
        );
    }

    #[test]
    fn a_poll_with_new_items_waits_to_be_asked_for() {
        let item = |id: &str| {
            let mut item = Item::new(
                &"a/b".parse().unwrap(),
                "2026-09-18T09:59:00Z".parse().unwrap(),
            );
            item.id = id.into();
            item
        };
        let app = AppState::new();
        // Worktrees › Recent, where items with no worktree are.
        app.item_filters.update(|f| {
            f.tab = SidebarTab::Worktrees;
            f.worktrees.view = crate::items::WorktreeView::Recent;
        });
        app.apply(Event::Items(vec![item("a")]));

        app.apply(Event::ItemsPolled(vec![item("a"), item("b")]));
        assert_eq!(app.items.get().len(), 1);
        assert_eq!(app.held_back_news().as_deref(), Some("1 new item"));

        app.show_held_back();
        assert_eq!(app.items.get().len(), 2);
        assert_eq!(app.held_back_news(), None);

        // A change inside a row moves nothing.
        let mut renamed = item("a");
        renamed.name = Some("renamed".into());
        app.apply(Event::ItemsPolled(vec![renamed, item("b")]));
        assert_eq!(app.items.get()[0].name.as_deref(), Some("renamed"));
        assert_eq!(app.held_back_news(), None);
    }

    #[test]
    fn news_about_the_open_item_is_flagged_until_it_opens_again() {
        let app = AppState::new();
        let review = review_of("open");
        app.apply_with_review(
            Event::OpenItemChanged {
                item_id: "other".into(),
            },
            review,
        );
        assert!(!review.upstream_changed.get());
        app.apply_with_review(
            Event::OpenItemChanged {
                item_id: "open".into(),
            },
            review,
        );
        assert!(review.upstream_changed.get());
        app.begin_item_review(review, "Reading the discussion", "open", 3);
        app.apply_with_review(review_ready("open", 3), review);
        assert!(!review.upstream_changed.get());
    }

    #[test]
    fn a_poll_after_one_has_gone_through_leaves_the_status_alone() {
        let app = AppState::new();
        let at = "2026-09-19T12:00:00Z".parse().unwrap();
        let idle = Status::Idle {
            at,
            source: "gh".into(),
        };
        app.apply(Event::Status(idle.clone()));
        app.apply(Event::Status(Status::Refreshing));
        assert_eq!(app.status.get(), idle);
    }

    #[test]
    fn done_closes_only_the_pane_showing_the_notifications_subject() {
        let issue = |repo: &str, number: u64| {
            let now = "2026-09-19T12:00:00Z".parse().unwrap();
            let mut item = Item::new(&repo.parse().unwrap(), now);
            item.subject = Some(perch_core::ItemSubject::Issue(perch_core::Issue {
                viewer_can_update: false,
                remote_id: None,
                handle: None,
                reactions: Default::default(),
                number,
                title: format!("Issue {number}"),
                body: String::new(),
                state: "open".into(),
                state_reason: None,
                author_login: "u".into(),
                author_avatar_url: String::new(),
                labels: vec![],
                assignees: vec![],
                repo: repo.parse().unwrap(),
                html_url: None,
                comments: 0,
                created_at: Some(now),
                updated_at: now,
            }));
            Arc::new(item)
        };
        let app = AppState::new();
        let review = ReviewState::new();
        app.review.set(Some(review));
        let thread = notification("7", true);

        assert!(!app.is_viewing_thread(&thread));
        review.item.set(Some(issue("org/repo", 7)));
        assert!(app.is_viewing_thread(&thread));
        review.item.set(Some(issue("org/repo", 8)));
        assert!(!app.is_viewing_thread(&thread));
        review.item.set(Some(issue("org/other", 7)));
        assert!(!app.is_viewing_thread(&thread));
        // Still opening: no item yet, so nothing to close.
        review.item.set(Some(issue("org/repo", 7)));
        review.begin("Reading the notification");
        assert!(!app.is_viewing_thread(&thread));
    }

    /// Done on a row the pill holds newer unread activity for is refused
    /// by the backend, and the pane showing the thread should stay for
    /// what arrived. A held revision that is read, or unread only by
    /// Perch's own reminder, is nothing new.
    #[test]
    fn a_held_back_poll_says_which_rows_done_will_leave() {
        let app = AppState::new();
        showing_notifications(&app);
        let shown = vec![notification("1", true), notification("2", true)];
        app.apply(Event::NotificationsPolled(shown.clone()));
        assert!(!app.held_back_unseen(&shown[1]));

        let mut moved = shown[1].clone();
        moved.updated_at = "2026-09-19T13:00:00Z".parse().unwrap();
        let held = |moved: &Thread| vec![moved.clone(), notification("1", true)];
        app.apply(Event::NotificationsPolled(held(&moved)));
        assert!(app.held_back_news().is_some(), "held behind the pill");
        assert!(app.held_back_unseen(&shown[1]));
        assert!(!app.held_back_unseen(&shown[0]));

        moved.unread = false;
        app.apply(Event::NotificationsPolled(held(&moved)));
        assert!(!app.held_back_unseen(&shown[1]), "the reader's own");
        moved.unread = true;
        moved.local_unread = true;
        app.apply(Event::NotificationsPolled(held(&moved)));
        assert!(!app.held_back_unseen(&shown[1]), "Perch's reminder");

        // Once it is on screen the row is the newer revision.
        moved.local_unread = false;
        app.apply(Event::NotificationsPolled(held(&moved)));
        assert!(app.held_back_unseen(&shown[1]));
        app.show_held_back();
        assert!(!app.held_back_unseen(&app.notifications.get()[0]));
        // A menu opened before then still holds the old row.
        assert!(app.held_back_unseen(&shown[1]));
    }

    /// A pull request shown before its checkout: the review is up with its
    /// header and conversation, the checkout's progress and failure go to
    /// Code rather than over the pane, and the files fill in without
    /// taking the rest down.
    #[test]
    fn a_pull_request_shown_before_its_checkout_takes_its_files_in_code() {
        use crate::review::model::{Phase, Preparing};
        let app = AppState::new();
        let review = ReviewState::new();
        app.begin_item_review(review, "Reading the pull request", "pr", 40);
        let mut item = Item::new(
            &"slatedb/slatedb".parse().unwrap(),
            "2026-09-18T09:59:00Z".parse().unwrap(),
        );
        item.id = "pr".into();
        let pull = pull_request(7, "h", "open");
        app.apply_with_review(
            Event::PullRequestReady {
                navigation_id: 40,
                item: Arc::new(item.clone()),
                pull_request: Arc::new(pull),
            },
            review,
        );
        assert_eq!(review.phase.get(), Phase::Ready);
        assert!(review.ready.get());
        assert!(review.pull_request.get().is_some());
        assert!(
            review.has_files(),
            "Code is there to show the checkout coming"
        );

        app.apply_with_review(
            Event::ReviewProgress {
                navigation_id: 40,
                message: "Fetching the pull request".into(),
                percent: None,
            },
            review,
        );
        assert_eq!(
            review.phase.get(),
            Phase::Ready,
            "the conversation stays up"
        );
        assert!(matches!(
            review.files_pending.get(),
            Some(Preparing::Working { message, .. }) if message == "Fetching the pull request"
        ));

        let mut ready = review_ready("pr", 40);
        if let Event::ReviewReady { shown_early, .. } = &mut ready {
            *shown_early = true;
        }
        app.apply_with_review(ready, review);
        assert_eq!(review.files_pending.get(), None);
        assert_eq!(review.phase.get(), Phase::Ready);
        assert!(review.is_item("pr"));
    }

    /// The item showing opened again, say on reconnecting, whose checkout
    /// has to be made anew: the files its tabs held were read from the old
    /// one, so they are asked for again once the new one is there.
    #[test]
    fn a_showing_pull_request_reopened_before_its_checkout_reloads_its_tabs() {
        use crate::review::model::ItemTab;
        let app = AppState::new();
        let review = ReviewState::new();
        app.begin_item_review(review, "Open", "pr", 40);
        app.apply_with_review(review_ready("pr", 40), review);
        review.open_tab("src/x.rs");
        review.show_tab(ItemTab::Code);
        review.finish_load(
            "src/x.rs",
            Arc::new(crate::backend::build_loaded_file(
                "src/x.rs".into(),
                "new\n".into(),
                "old\n".into(),
                Some(perch_git::ChangeStatus::Modified),
                false,
                perch_git::Scope::Branch,
                String::new(),
            )),
        );
        assert!(!review.is_loading("src/x.rs"));
        app.reload.set(Vec::new());

        let mut item = Item::new(
            &"slatedb/slatedb".parse().unwrap(),
            "2026-09-18T09:59:00Z".parse().unwrap(),
        );
        item.id = "pr".into();
        app.expect_item_navigation("pr", 41);
        app.apply_with_review(
            Event::PullRequestReady {
                navigation_id: 41,
                item: Arc::new(item),
                pull_request: Arc::new(pull_request(7, "h", "open")),
            },
            review,
        );
        let mut ready = review_ready("pr", 41);
        if let Event::ReviewReady { shown_early, .. } = &mut ready {
            *shown_early = true;
        }
        app.apply_with_review(ready, review);
        assert_eq!(app.reload.get(), ["src/x.rs"]);
        assert!(review.is_loading("src/x.rs"));
    }

    /// A thread card drawn while a pull request waits for its checkout
    /// asks for its file of a checkout that is not there; the answer is
    /// dropped. The file is asked for again when the files come, or a tab
    /// opened on it later says it is opening for good.
    #[test]
    fn a_file_asked_for_before_the_checkout_is_asked_for_again() {
        let app = AppState::new();
        let review = ReviewState::new();
        app.begin_item_review(review, "Reading the pull request", "pr", 40);
        let mut item = Item::new(
            &"slatedb/slatedb".parse().unwrap(),
            "2026-09-18T09:59:00Z".parse().unwrap(),
        );
        item.id = "pr".into();
        app.apply_with_review(
            Event::PullRequestReady {
                navigation_id: 40,
                item: Arc::new(item),
                pull_request: Arc::new(pull_request(7, "h", "open")),
            },
            review,
        );
        assert!(review.begin_load("src/card.rs"), "the card asks");

        let mut ready = review_ready("pr", 40);
        if let Event::ReviewReady { shown_early, .. } = &mut ready {
            *shown_early = true;
        }
        app.apply_with_review(ready, review);
        assert_eq!(app.reload.get(), ["src/card.rs"]);
        assert!(review.is_loading("src/card.rs"));
    }

    /// The checkout of a pull request already showing could not be made:
    /// Code says why, and the conversation can still be read.
    #[test]
    fn a_checkout_failing_under_a_shown_pull_request_leaves_it_up() {
        use crate::review::model::{Phase, Preparing};
        let app = AppState::new();
        let review = ReviewState::new();
        app.begin_item_review(review, "Reading the pull request", "pr", 41);
        review.files_pending.set(Some(Preparing::Working {
            message: String::new(),
            percent: None,
        }));
        review.set_phase(Phase::Ready);
        app.apply_with_review(
            Event::ReviewFailed {
                navigation_id: 41,
                message: "no such ref".into(),
            },
            review,
        );
        assert_eq!(review.phase.get(), Phase::Ready);
        assert_eq!(
            review.files_pending.get(),
            Some(Preparing::Failed {
                message: "no such ref".into()
            })
        );
    }

    /// An archived pull request shown early while its checkout is restored
    /// stays open when the backend sends `Event::Items` before the restore
    /// commits (for example, after fetching a newer PR snapshot from the
    /// forge, or on a background poll), and accepts the `ReviewReady` that
    /// follows.
    #[test]
    fn an_archived_pull_request_shown_before_its_checkout_stays_open_through_item_updates() {
        use crate::review::model::Phase;
        let app = AppState::new();
        let review = ReviewState::new();

        let ts: Timestamp = "2026-12-01T18:47:21Z".parse().unwrap();
        let old_pr = pull_request(2161, "old-sha", "open");
        let mut archived = Item::new(&"slatedb/slatedb".parse().unwrap(), ts);
        archived.id = "pr-2161".into();
        archived.archived_at = Some(ts);
        archived.subject = Some(perch_core::ItemSubject::PullRequest(old_pr.clone()));
        archived.checkout = Some(perch_core::ItemCheckout {
            branch: "perch/pr-2161".into(),
            base_ref: "main".into(),
            head_sha: "old-sha".into(),
            path: "/worktrees/pr-2161".into(),
            owned: true,
            on_disk: false,
            churn: None,
            last_seen_head: Some("old-sha".into()),
            divergence: None,
            source: None,
        });
        app.apply_with_review(Event::Items(vec![archived.clone()]), review);

        app.begin_item_review(review, "Checking out the files", "pr-2161", 40);
        let early_item = Item {
            checkout: None,
            ..archived.clone()
        };
        app.apply_with_review(
            Event::PullRequestReady {
                navigation_id: 40,
                item: Arc::new(early_item),
                pull_request: Arc::new(old_pr),
            },
            review,
        );
        assert!(review.is_showing());
        assert_eq!(review.phase.get(), Phase::Ready);

        // `open_pull_request_ahead` fetches the moved head from GitHub and
        // installs the refreshed snapshot before the checkout finishes: the
        // row is still archived in SQLite when `Event::Items` fires.
        let new_pr = pull_request(2161, "new-sha", "open");
        let mut refreshed_archived = archived.clone();
        refreshed_archived.subject = Some(perch_core::ItemSubject::PullRequest(new_pr.clone()));
        app.apply_with_review(Event::Items(vec![refreshed_archived.clone()]), review);
        assert!(
            review.is_showing(),
            "archived item-list update while restoring must not close the pane"
        );
        assert!(review.is_item("pr-2161"));
        assert!(
            review.item.get().unwrap().checkout.is_none(),
            "stale checkout stays hidden while files are pending"
        );
        assert_eq!(review.pull_request.get().unwrap().head_sha, "new-sha");

        app.apply_with_review(
            Event::PullRequestUpdated {
                item_id: "pr-2161".into(),
                item: Arc::new(refreshed_archived),
                pull_request: Arc::new(new_pr.clone()),
                merge_attempt_id: None,
            },
            review,
        );
        assert!(review.is_showing());
        assert_eq!(review.head_moved.get(), None);

        // The checkout finishes: the row is unarchived and `ReviewReady` lands.
        let mut restored = archived.clone();
        restored.archived_at = None;
        restored.subject = Some(perch_core::ItemSubject::PullRequest(new_pr.clone()));
        restored.checkout.as_mut().unwrap().head_sha = "new-sha".into();
        restored.checkout.as_mut().unwrap().on_disk = true;
        app.apply_with_review(Event::Items(vec![restored.clone()]), review);
        assert!(review.is_showing());
        assert!(!review.item.get().unwrap().is_archived());
        assert!(review.item.get().unwrap().checkout.is_none());

        app.apply_with_review(
            Event::ReviewReady {
                navigation_id: 40,
                scope_gen: 1,
                item: Arc::new(restored.clone()),
                pull_request: Some(Arc::new(new_pr)),
                scope: perch_git::Scope::Branch,
                files: Arc::new(Vec::new()),
                tree: Arc::new(Vec::new()),
                stale_head: None,
                offline: false,
                shown_early: true,
            },
            review,
        );
        assert!(review.is_showing());
        assert_eq!(review.files_pending.get(), None);
        assert_eq!(review.phase.get(), Phase::Ready);
        assert_eq!(
            review
                .item
                .get()
                .unwrap()
                .checkout
                .as_ref()
                .unwrap()
                .head_sha,
            "new-sha"
        );
        assert_eq!(review.head_moved.get(), None);

        // Once restored, archiving the item closes the review as usual.
        let mut archived_again = restored;
        archived_again.archived_at = Some(ts);
        app.apply_with_review(Event::Items(vec![archived_again]), review);
        assert!(!review.is_showing());
    }

    /// A brand-new pull request shown before its checkout is not in SQLite
    /// yet, so an `Event::Items` update that omits it must not close the
    /// conversation pane — neither while the checkout is working nor if it
    /// fails. Once recorded, deleting it still closes the review.
    #[test]
    fn a_brand_new_pull_request_shown_before_its_checkout_survives_items_updates() {
        use crate::review::model::{Phase, Preparing};
        let app = AppState::new();
        let review = ReviewState::new();
        app.review.set(Some(review));

        let ts: Timestamp = "2026-12-17T10:00:00Z".parse().unwrap();
        let mut other = Item::new(&"slatedb/slatedb".parse().unwrap(), ts);
        other.id = "other".into();
        app.apply_with_review(Event::Items(vec![other.clone()]), review);

        let pr = pull_request(99, "head-99", "open");
        let mut fresh = Item::new(&"slatedb/slatedb".parse().unwrap(), ts);
        fresh.id = "new-pr".into();
        fresh.subject = Some(perch_core::ItemSubject::PullRequest(pr.clone()));

        app.begin_open("Reading the pull request", 50);
        app.apply_with_review(
            Event::PullRequestReady {
                navigation_id: 50,
                item: Arc::new(fresh.clone()),
                pull_request: Arc::new(pr.clone()),
            },
            review,
        );
        assert!(review.is_showing());

        // Background poll while cloning does not list the unsaved item yet.
        app.apply_with_review(Event::Items(vec![other.clone()]), review);
        assert!(review.is_showing());
        assert!(review.is_item("new-pr"));

        // Even if the checkout fails, polls still leave the conversation up.
        app.apply_with_review(
            Event::ReviewFailed {
                navigation_id: 50,
                message: "network error".into(),
            },
            review,
        );
        assert!(matches!(
            review.files_pending.get(),
            Some(Preparing::Failed { .. })
        ));
        app.apply_with_review(Event::Items(vec![other.clone()]), review);
        assert!(review.is_showing());
        assert_eq!(review.phase.get(), Phase::Ready);

        // Retry succeeds: item is persisted, ReviewReady lands, and later
        // deletion closes the pane.
        app.begin_open("Reading the pull request", 51);
        app.apply_with_review(
            Event::PullRequestReady {
                navigation_id: 51,
                item: Arc::new(fresh.clone()),
                pull_request: Arc::new(pr.clone()),
            },
            review,
        );
        app.apply_with_review(Event::Items(vec![other.clone(), fresh.clone()]), review);
        app.apply_with_review(
            Event::ReviewReady {
                navigation_id: 51,
                scope_gen: 2,
                item: Arc::new(fresh),
                pull_request: Some(Arc::new(pr)),
                scope: perch_git::Scope::Branch,
                files: Arc::new(Vec::new()),
                tree: Arc::new(Vec::new()),
                stale_head: None,
                offline: false,
                shown_early: true,
            },
            review,
        );
        assert!(review.is_showing());
        assert_eq!(review.files_pending.get(), None);

        app.apply_with_review(Event::Items(vec![other]), review);
        assert!(!review.is_showing());
    }

    /// When a shown-early pull request's checkout fails, an archived item
    /// stays readable through polls until deleted, while an unarchived item
    /// closes if archived or deleted.
    #[test]
    fn failed_early_pull_request_respects_real_archive_and_delete() {
        let app = AppState::new();
        let review = ReviewState::new();
        let ts: Timestamp = "2026-12-17T10:00:00Z".parse().unwrap();

        // Archived PR whose checkout fails: stays open across polls, closes on delete.
        let pr = pull_request(11, "head-11", "open");
        let mut archived = Item::new(&"slatedb/slatedb".parse().unwrap(), ts);
        archived.id = "pr-11".into();
        archived.archived_at = Some(ts);
        archived.subject = Some(perch_core::ItemSubject::PullRequest(pr.clone()));
        app.apply_with_review(Event::Items(vec![archived.clone()]), review);

        app.begin_item_review(review, "Checking out the files", "pr-11", 60);
        app.apply_with_review(
            Event::PullRequestReady {
                navigation_id: 60,
                item: Arc::new(archived.clone()),
                pull_request: Arc::new(pr.clone()),
            },
            review,
        );
        app.apply_with_review(
            Event::ReviewFailed {
                navigation_id: 60,
                message: "fetch failed".into(),
            },
            review,
        );
        app.apply_with_review(Event::Items(vec![archived]), review);
        assert!(review.is_showing());
        app.apply_with_review(Event::Items(Vec::new()), review);
        assert!(!review.is_showing());

        // Unarchived PR whose checkout fails: closes when archived later.
        let mut active = Item::new(&"slatedb/slatedb".parse().unwrap(), ts);
        active.id = "pr-12".into();
        active.subject = Some(perch_core::ItemSubject::PullRequest(pr.clone()));
        app.apply_with_review(Event::Items(vec![active.clone()]), review);

        app.begin_item_review(review, "Reading the pull request", "pr-12", 61);
        app.apply_with_review(
            Event::PullRequestReady {
                navigation_id: 61,
                item: Arc::new(active.clone()),
                pull_request: Arc::new(pr),
            },
            review,
        );
        app.apply_with_review(
            Event::ReviewFailed {
                navigation_id: 61,
                message: "missing head".into(),
            },
            review,
        );
        assert!(review.is_showing());

        let mut now_archived = active;
        now_archived.archived_at = Some(ts);
        app.apply_with_review(Event::Items(vec![now_archived]), review);
        assert!(!review.is_showing());
    }

    /// Archiving an item drops any kept page so reopening or restoring it
    /// does not resurrect stale files before the checkout is recreated.
    #[test]
    fn archiving_an_item_forgets_its_kept_page() {
        use crate::review::model::Phase;
        let app = AppState::new();
        let review = ReviewState::new();
        let ts: Timestamp = "2026-12-17T10:00:00Z".parse().unwrap();

        app.begin_item_review(review, "Open", "a", 70);
        app.apply_with_review(review_ready("a", 70), review);
        app.begin_item_review(review, "Open", "b", 71);
        app.apply_with_review(review_ready("b", 71), review);

        let mut archived_a = Item::new(&"slatedb/slatedb".parse().unwrap(), ts);
        archived_a.id = "a".into();
        archived_a.archived_at = Some(ts);
        let mut item_b = Item::new(&"slatedb/slatedb".parse().unwrap(), ts);
        item_b.id = "b".into();
        app.apply_with_review(Event::Items(vec![archived_a, item_b]), review);

        app.begin_item_review(review, "Checking out the files", "a", 72);
        assert_eq!(
            review.phase.get(),
            Phase::Preparing,
            "archived item's kept page was dropped"
        );
    }

    /// A run on another item: the item opens on Conversation, whatever it
    /// was left on, and the run is asked to be brought into view once its
    /// threads are here.
    #[test]
    fn a_run_on_another_item_opens_it_on_conversation_asking_for_the_run() {
        use crate::review::model::ItemTab;
        let app = AppState::new();
        let review = ReviewState::new();
        app.begin_item_review(review, "Open", "other", 30);
        app.apply_with_review(review_ready("other", 30), review);
        review.show_tab(ItemTab::Code);
        app.begin_item_review(review, "Open", "here", 31);
        app.apply_with_review(review_ready("here", 31), review);

        app.begin_agent_run_navigation("other".into(), AgentTarget::Run("run-7".into()), 32);
        app.begin_review(review, "Reading the discussion");
        app.apply_with_review(review_ready("other", 32), review);
        assert_eq!(
            review.pending_run_reveal.get(),
            None,
            "asked before the threads are here"
        );
        app.apply_with_review(
            Event::CommentThreads {
                item_id: "other".into(),
                threads: Vec::new(),
                review_group_id: None,
                review_request_id: None,
                test_threads: Default::default(),
            },
            review,
        );
        assert!(review.is_item("other"));
        assert_eq!(review.tab.get(), ItemTab::Conversation);
        assert_eq!(review.pending_run_reveal.get().as_deref(), Some("run-7"));
        assert_eq!(review.focus_card.get(), None);
    }

    #[test]
    fn a_late_agent_view_cannot_replace_or_focus_over_the_latest_target() {
        let app = AppState::new();
        let review = ReviewState::new();

        let first =
            app.begin_agent_run_navigation("older".into(), AgentTarget::Run("run-old".into()), 11);
        let latest =
            app.begin_agent_run_navigation("latest".into(), AgentTarget::Run("run-new".into()), 12);
        assert!(latest > first);
        app.begin_review(review, "Reading the discussion");

        app.apply_with_review(review_ready("older", 11), review);
        assert_eq!(app.open_item.get().as_deref(), Some("latest"));
        assert!(!review.is_item("older"));

        app.apply_with_review(review_ready("latest", 12), review);
        app.apply_with_review(
            Event::CommentThreads {
                item_id: "latest".into(),
                threads: Vec::new(),
                review_group_id: None,
                review_request_id: None,
                test_threads: Default::default(),
            },
            review,
        );
        assert!(review.is_item("latest"));
        assert_eq!(review.pending_run_reveal.get().as_deref(), Some("run-new"));

        // The first load can still finish after the latest one. It remains
        // inert, and closing the workspace also fences delayed Ready events.
        app.apply_with_review(review_ready("older", 11), review);
        assert!(review.is_item("latest"));
        app.leave_review(review);
        app.apply_with_review(review_ready("latest", 12), review);
        assert!(!review.is_showing());
    }

    /// Start work's branch opens with the prompt in its composer, once:
    /// a later open of the same branch starts empty. A prompt from a
    /// Start work since overtaken is not kept.
    #[test]
    fn start_work_leaves_its_prompt_in_the_new_branchs_composer() {
        let app = AppState::new();
        let review = ReviewState::new();
        app.review.set(Some(review));

        app.begin_open("Cutting a branch", 40);
        app.apply(Event::StartWorkDraft {
            navigation_id: 39,
            prompt: "Work on #6".into(),
        });
        assert!(app.start_work_draft.get().is_none());
        app.apply(Event::StartWorkDraft {
            navigation_id: 40,
            prompt: "Work on #7".into(),
        });
        app.apply_with_review(review_ready("branch", 40), review);
        assert!(review.composer.get().is_some());
        assert_eq!(review.composer_draft.get(), "Work on #7");
        assert!(app.start_work_draft.get().is_none());

        review.close_composer();
        app.begin_item_review(review, "Opening", "branch", 41);
        app.apply_with_review(review_ready("branch", 41), review);
        assert!(review.composer.get().is_none());
    }

    #[test]
    fn a_queued_same_item_event_requires_the_exact_backend_navigation_id() {
        let app = AppState::new();
        let review = ReviewState::new();

        app.begin_item_review(review, "First open", "same", 31);
        app.begin_item_review(review, "Second open", "same", 32);

        app.apply_with_review(review_ready("same", 31), review);
        app.apply_with_review(
            Event::ReviewFailed {
                navigation_id: 31,
                message: "stale failure".into(),
            },
            review,
        );
        assert!(!review.ready.get());
        assert_eq!(review.phase.get(), crate::review::model::Phase::Preparing);

        app.apply_with_review(review_ready("same", 32), review);
        assert!(review.ready.get());
        assert!(review.is_item("same"));
    }

    #[test]
    fn an_accepted_cross_item_ready_clears_the_retained_checkout() {
        let app = AppState::new();
        let review = review_of("old");
        review.tabs.set(vec![crate::review::model::Tab {
            path: "src/old.rs".into(),
            origin: crate::review::model::Origin::Worktree,
        }]);
        review
            .loading
            .update(|loading| _ = loading.insert("src/old.rs".into()));
        review.set_server_status(
            perch_lsp::ServerKind::RustAnalyzer,
            perch_lsp::Status::Ready,
        );
        app.expect_item_navigation("new", 41);

        app.apply_with_review(review_ready("new", 41), review);

        assert!(review.is_item("new"));
        assert!(review.tabs.with(Vec::is_empty));
        assert!(review.loading.with(HashSet::is_empty));
        assert_eq!(review.lsp_status.get(), Default::default());
    }

    /// An item opened again comes back on the pane it was left with, and
    /// the files its tabs hold are asked for, the one showing first. One
    /// opened for the first time is on Conversation.
    #[test]
    fn an_item_opened_again_comes_back_on_its_pane_and_asks_for_its_files() {
        use crate::review::model::ItemTab;
        let app = AppState::new();
        let review = ReviewState::new();

        app.begin_item_review(review, "Open", "a", 71);
        app.apply_with_review(review_ready("a", 71), review);
        assert_eq!(review.tab.get(), ItemTab::Conversation);
        review.open_tab("src/x.rs");
        review.open_tab("src/y.rs");
        review.show_tab(ItemTab::Code);

        app.begin_item_review(review, "Open", "b", 72);
        app.apply_with_review(review_ready("b", 72), review);
        assert_eq!(review.tab.get(), ItemTab::Conversation);
        assert!(review.tabs.with(Vec::is_empty));
        assert!(app.reload.get().is_empty());

        app.begin_item_review(review, "Open", "a", 73);
        app.apply_with_review(review_ready("a", 73), review);
        assert_eq!(review.tab.get(), ItemTab::Code);
        assert_eq!(review.tabs.with(Vec::len), 2);
        assert_eq!(review.active.get().as_deref(), Some("src/y.rs"));
        assert_eq!(app.reload.get(), ["src/y.rs", "src/x.rs"]);
    }

    /// An item left a moment ago comes back as it was, at once: no
    /// progress card, its pane and what it held on show while the open
    /// reads it again, and that open's answer landing over it.
    #[test]
    fn an_item_left_shows_at_once_when_opened_again() {
        use crate::review::model::{ItemTab, Phase};
        let app = AppState::new();
        let review = ReviewState::new();

        app.begin_item_review(review, "Open", "a", 71);
        assert_eq!(review.phase.get(), Phase::Preparing, "never seen: the card");
        app.apply_with_review(review_ready("a", 71), review);
        review.open_tab("src/x.rs");
        review.show_tab(ItemTab::Code);
        review
            .comment_threads
            .set(Arc::new(vec![github_thread(false)]));

        app.begin_item_review(review, "Open", "b", 72);
        app.apply_with_review(review_ready("b", 72), review);
        assert!(review.comment_threads.with(|t| t.is_empty()));

        app.begin_item_review(review, "Open", "a", 73);
        assert!(review.is_item("a"));
        assert!(review.is_open());
        assert_eq!(review.phase.get(), Phase::Ready);
        assert_eq!(review.tab.get(), ItemTab::Code);
        assert_eq!(review.active.get().as_deref(), Some("src/x.rs"));
        assert_eq!(review.comment_threads.with(|t| t.len()), 1);
        assert!(review.refreshing.get());

        // The open's progress stays off the page.
        app.apply_with_review(
            Event::ReviewProgress {
                navigation_id: 73,
                message: "Computing the diff".into(),
                percent: None,
            },
            review,
        );
        assert_eq!(review.phase.get(), Phase::Ready);

        // Its answer lands over it: the threads stay until theirs come,
        // and the tab's file is asked for.
        app.apply_with_review(review_ready("a", 73), review);
        assert!(!review.refreshing.get());
        assert_eq!(review.comment_threads.with(|t| t.len()), 1);
        assert_eq!(review.tab.get(), ItemTab::Code);
        assert_eq!(app.reload.get(), ["src/x.rs"]);

        // b was kept as a was shown, and a failed open says so.
        app.begin_item_review(review, "Open", "b", 74);
        assert!(review.is_item("b"));
        assert_eq!(review.phase.get(), Phase::Ready);
        app.apply_with_review(
            Event::ReviewFailed {
                navigation_id: 74,
                message: "gone".into(),
            },
            review,
        );
        assert_eq!(review.phase.get(), Phase::Failed);
        app.begin_item_review(review, "Open", "b", 75);
        assert_eq!(
            review.phase.get(),
            Phase::Preparing,
            "a failure is not kept"
        );
    }

    /// Only the last few items are kept; one left longer ago opens under
    /// the progress card, as one never seen does.
    #[test]
    fn only_the_last_few_items_are_kept() {
        use crate::review::model::Phase;
        let app = AppState::new();
        let review = ReviewState::new();
        for (n, id) in ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]
            .into_iter()
            .enumerate()
        {
            app.begin_item_review(review, "Open", id, 100 + n as u64);
            app.apply_with_review(review_ready(id, 100 + n as u64), review);
        }
        app.begin_item_review(review, "Open", "a", 200);
        assert_eq!(review.phase.get(), Phase::Preparing);
        app.apply_with_review(review_ready("a", 200), review);
        app.begin_item_review(review, "Open", "i", 201);
        assert_eq!(review.phase.get(), Phase::Ready);
        assert!(review.is_item("i"));
    }

    /// Back and Forward walk across items: leaving one is a step, Back
    /// opens it again at the place it was left, and Forward comes back.
    /// Steps on the item open are taken there and then.
    #[test]
    fn back_and_forward_cross_items_and_land_where_they_left() {
        use crate::review::model::{ItemTab, Spot};
        let app = AppState::new();
        let review = ReviewState::new();
        app.begin_item_review(review, "Open", "a", 81);
        app.apply_with_review(review_ready("a", 81), review);
        review.open_tab("src/x.rs");
        review.show_tab(ItemTab::Code);
        app.begin_item_review(review, "Open", "b", 82);
        app.apply_with_review(review_ready("b", 82), review);

        // Back: a, on the file it was left on.
        let place = review.travel(true).expect("a step to another item");
        assert_eq!(place.item.as_deref(), Some("a"));
        review.travel_to(place, |id| app.begin_item_review(review, "Open", id, 83));
        app.apply_with_review(review_ready("a", 83), review);
        assert!(review.is_item("a"));
        assert_eq!(review.tab.get(), ItemTab::Code);
        assert_eq!(review.pending_jump.get(), Some(("src/x.rs".into(), 0, 0)));
        review.pending_jump.set(None);

        // Back on a itself: Conversation, where it started.
        assert_eq!(review.travel(true), None);
        assert_eq!(review.tab.get(), ItemTab::Conversation);
        assert!(!review.history.with(|h| h.can_go_back()));

        // Forward twice: the file on a, then b.
        assert_eq!(review.travel(false), None);
        assert_eq!(review.tab.get(), ItemTab::Code);
        let place = review.travel(false).expect("a step to b");
        assert_eq!(place.item.as_deref(), Some("b"));
        assert_eq!(place.spot, Spot::Conversation);
        review.travel_to(place, |id| app.begin_item_review(review, "Open", id, 84));
        app.apply_with_review(review_ready("b", 84), review);
        assert!(review.is_item("b"));
        assert!(
            !review.history.with(|h| h.can_go_forward()),
            "nothing ahead"
        );
        assert!(review.history.with(|h| h.can_go_back()));

        // Opened any other way, an item is a new step and Forward goes.
        review.travel(true).expect("a step to a");
        app.begin_item_review(review, "Open", "c", 85);
        app.apply_with_review(review_ready("c", 85), review);
        assert!(!review.history.with(|h| h.can_go_forward()));
        assert_eq!(review.tab.get(), ItemTab::Conversation, "c's own pane");
    }

    /// New work is a place: Back from it shuts it, over the place it
    /// covered, Forward opens it again, and Back from an item opened
    /// from it comes back to it before the item it covered.
    #[test]
    fn new_work_is_a_step_back_and_forward() {
        use crate::review::model::{ItemTab, Spot};
        let backend = crate::backend::Backend::detached();
        let app = AppState::new();
        let review = ReviewState::new().with_forges(app);
        app.review.set(Some(review));
        app.begin_item_review(review, "Open", "a", 81);
        app.apply_with_review(review_ready("a", 81), review);
        review.show_tab(ItemTab::Code);
        review.open_tab("src/x.rs");
        let on_a = review.current_place().expect("a place on a");
        let before = review.history.get_untracked();

        // Cmd-N: the place it covers is a step back.
        crate::ui::new_work::open(app, &backend);
        assert!(app.new_work.open.get_untracked());
        assert_eq!(review.current_place().map(|p| p.spot), Some(Spot::NewWork));
        // Cmd-N again, over itself, is no step.
        let covering = review.history.get_untracked();
        crate::ui::new_work::open(app, &backend);
        assert_eq!(review.history.get_untracked(), covering);

        // Back shuts it, on a where it was, with no step on a taken.
        assert_eq!(review.travel(true), None);
        assert!(!app.new_work.open.get_untracked(), "new work is still up");
        assert_eq!(review.current_place(), Some(on_a.clone()));
        assert_eq!(review.active.get_untracked().as_deref(), Some("src/x.rs"));
        assert_eq!(review.tab.get_untracked(), ItemTab::Code);

        // Forward opens it again.
        let place = review.travel(false).expect("new work ahead");
        assert_eq!(place.spot, Spot::NewWork);
        review.travel_to_new_work(|| crate::ui::new_work::open(app, &backend));
        assert!(app.new_work.open.get_untracked());
        assert!(!review.history.with_untracked(|h| h.can_go_forward()));

        // An item opened from it: Back comes to new work, over b.
        app.begin_item_review(review, "Open", "b", 82);
        app.apply_with_review(review_ready("b", 82), review);
        assert!(!app.new_work.open.get_untracked());
        let on_b = review.current_place().expect("a place on b");
        let place = review.travel(true).expect("new work behind");
        assert_eq!(place.spot, Spot::NewWork);
        review.travel_to_new_work(|| crate::ui::new_work::open(app, &backend));
        assert!(app.new_work.open.get_untracked());
        assert!(review.is_item("b"), "b is under it");

        // Back again: a, where it was left, and new work shut.
        let place = review.travel(true).expect("a behind");
        assert_eq!(place, on_a);
        review.travel_to(place, |id| app.begin_item_review(review, "Open", id, 83));
        app.apply_with_review(review_ready("a", 83), review);
        assert!(review.is_item("a"));
        assert!(!app.new_work.open.get_untracked());
        assert_eq!(
            review.history.get_untracked().back(None),
            before.clone().back(None),
            "the same steps behind a"
        );

        // Forward, Forward: new work, then b.
        let place = review.travel(false).expect("new work ahead");
        assert_eq!(place.spot, Spot::NewWork);
        review.travel_to_new_work(|| crate::ui::new_work::open(app, &backend));
        let place = review.travel(false).expect("b ahead");
        assert_eq!(place, on_b);
        review.travel_to(place, |id| app.begin_item_review(review, "Open", id, 84));
        app.apply_with_review(review_ready("b", 84), review);
        assert!(review.is_item("b"));
        assert!(!app.new_work.open.get_untracked());
        assert!(!review.history.with_untracked(|h| h.can_go_forward()));

        // Opened by Cmd-N, it is a new step: what was ahead is gone.
        review.travel(true).expect("new work behind");
        crate::ui::new_work::open(app, &backend);
        assert!(!review.history.with_untracked(|h| h.can_go_forward()));
    }

    /// New work shut by its X or Escape is no step: Back and Forward are
    /// as they were before it showed, with no dead step left behind, and
    /// an item closed under it is no step either.
    #[test]
    fn dismissing_new_work_leaves_no_step() {
        let backend = crate::backend::Backend::detached();
        let app = AppState::new();
        let review = ReviewState::new().with_forges(app);
        app.review.set(Some(review));
        app.begin_item_review(review, "Open", "a", 81);
        app.apply_with_review(review_ready("a", 81), review);
        assert!(!review.can_go_back());
        crate::ui::new_work::open(app, &backend);
        crate::ui::new_work::close(app);
        assert!(!app.new_work.open.get_untracked());
        assert!(!review.can_go_back(), "Back is lit with nowhere to go");

        // What was ahead is still ahead.
        app.begin_item_review(review, "Open", "b", 82);
        app.apply_with_review(review_ready("b", 82), review);
        let place = review.travel(true).expect("a behind");
        review.travel_to(place, |id| app.begin_item_review(review, "Open", id, 83));
        app.apply_with_review(review_ready("a", 83), review);
        let history = review.history.get_untracked();
        crate::ui::new_work::open(app, &backend);
        crate::ui::new_work::close(app);
        assert_eq!(review.history.get_untracked(), history);
        assert!(review.history.with_untracked(|h| h.can_go_forward()));

        // Shown again by Forward, then shut: as it was before Forward.
        crate::ui::new_work::open(app, &backend);
        assert_eq!(review.travel(true), None);
        let shut = review.history.get_untracked();
        review.travel(false).expect("new work ahead");
        review.travel_to_new_work(|| crate::ui::new_work::open(app, &backend));
        crate::ui::new_work::close(app);
        assert_eq!(review.history.get_untracked(), shut);

        // The item under it closed, then new work shut: no step to it.
        crate::ui::new_work::open(app, &backend);
        app.leave_review(review);
        crate::ui::new_work::close(app);
        assert_eq!(review.history.get_untracked(), shut);
    }

    /// Cmd-N while an item is on its way: Back from new work comes to that
    /// item, loaded under it (keeping its saved pane) or still on its way,
    /// not the one before it; Forward back to new work while it is still
    /// loading remembers it too.
    #[test]
    fn back_from_new_work_comes_to_the_item_on_its_way_under_it() {
        use crate::review::model::ItemTab;
        let backend = std::rc::Rc::new(crate::backend::Backend::detached());
        let app = AppState::new();
        let review = ReviewState::new().with_forges(app);
        app.review.set(Some(review));
        let item = |id: &str| {
            let mut item = Item::new(
                &"slatedb/slatedb".parse().unwrap(),
                "2026-09-18T09:59:00Z".parse().unwrap(),
            );
            item.id = id.into();
            item
        };
        app.items.set(vec![item("z"), item("a"), item("b")]);
        // Give `a` a saved Code pane before returning to `z`.
        app.begin_item_review(review, "Open", "a", 80);
        app.apply_with_review(review_ready("a", 80), review);
        review.show_tab(ItemTab::Code);
        review.open_tab("src/x.rs");
        app.begin_item_review(review, "Open", "z", 81);
        app.apply_with_review(review_ready("z", 81), review);
        review.forget_page("a");

        // Ready under new work: keeps its restored Code pane.
        app.begin_item_review(review, "Open", "a", 82);
        crate::ui::new_work::open(app, &backend);
        app.apply_with_review(review_ready("a", 82), review);
        crate::ui::history::travel(app, review, &backend, true);
        assert!(!app.new_work.open.get_untracked());
        assert!(review.is_item("a"), "Back went past a");
        assert_eq!(review.tab.get_untracked(), ItemTab::Code);
        assert_eq!(review.active.get_untracked().as_deref(), Some("src/x.rs"));

        // Still on its way: Back uncovers it, Forward returns to new work,
        // and Back again still comes back to it rather than skipping to a.
        app.begin_item_review(review, "Open", "b", 83);
        crate::ui::new_work::open(app, &backend);
        crate::ui::history::travel(app, review, &backend, true);
        assert!(!app.new_work.open.get_untracked());
        assert_eq!(app.open_item.get_untracked().as_deref(), Some("b"));
        crate::ui::history::travel(app, review, &backend, false);
        assert!(app.new_work.open.get_untracked());
        crate::ui::history::travel(app, review, &backend, true);
        assert!(!app.new_work.open.get_untracked());
        assert_eq!(
            app.open_item.get_untracked().as_deref(),
            Some("b"),
            "second Back skipped loading b"
        );
        app.apply_with_review(review_ready("b", 83), review);
        assert!(review.is_item("b"));
    }

    /// Over the empty pane, with nowhere before it, Back still shuts new
    /// work, and Forward opens it again; opening an item from the empty
    /// pane clears that forward step. After opening an item from new work
    /// and going Back to new work, Back stops there rather than looping
    /// back into the item.
    #[test]
    fn back_shuts_new_work_over_the_empty_pane() {
        use crate::review::model::{History, Spot};
        let backend = std::rc::Rc::new(crate::backend::Backend::detached());
        let app = AppState::new();
        let review = ReviewState::new().with_forges(app);
        app.review.set(Some(review));
        assert!(!review.can_go_back());
        crate::ui::new_work::open(app, &backend);
        assert!(review.can_go_back(), "Back is faded over new work");
        assert_eq!(review.travel(true), None);
        assert!(!app.new_work.open.get_untracked());
        assert!(!review.can_go_back());
        assert!(review.history.with_untracked(History::can_go_forward));
        let place = review.travel(false).expect("new work ahead");
        assert_eq!(place.spot, Spot::NewWork);
        review.travel_to_new_work(|| crate::ui::new_work::open(app, &backend));

        // Back to the empty pane, then opening an item clears Forward.
        assert_eq!(review.travel(true), None);
        assert!(review.history.with_untracked(History::can_go_forward));
        app.begin_item_review(review, "Open", "a", 81);
        app.apply_with_review(review_ready("a", 81), review);
        assert!(
            !review.history.with_untracked(History::can_go_forward),
            "opening from the empty pane kept new work ahead"
        );

        // Fresh window: empty pane -> Cmd-N -> open b -> Back to new work.
        // Nothing is behind new work; Back must not uncover b or corrupt
        // history, while Forward returns to b.
        let app = AppState::new();
        let review = ReviewState::new().with_forges(app);
        app.review.set(Some(review));
        crate::ui::new_work::open(app, &backend);
        app.begin_item_review(review, "Open", "b", 82);
        app.apply_with_review(review_ready("b", 82), review);
        crate::ui::history::travel(app, review, &backend, true);
        assert!(app.new_work.open.get_untracked());
        assert!(
            !review.can_go_back(),
            "Back is lit with nothing behind new work"
        );
        let at_start = review.history.get_untracked();
        crate::ui::history::travel(app, review, &backend, true);
        assert!(app.new_work.open.get_untracked(), "Back looped back into b");
        assert_eq!(review.history.get_untracked(), at_start);
        crate::ui::history::travel(app, review, &backend, false);
        assert!(!app.new_work.open.get_untracked());
        assert!(review.is_item("b"));
    }

    /// Back from new work to a different spot on the item underneath moves
    /// to that spot rather than leaving the item where it drifted.
    #[test]
    fn back_from_new_work_to_a_different_spot_moves_within_the_same_item() {
        use crate::review::model::ItemTab;
        let backend = std::rc::Rc::new(crate::backend::Backend::detached());
        let app = AppState::new();
        let review = ReviewState::new().with_forges(app);
        app.review.set(Some(review));
        let loaded = || {
            Arc::new(crate::backend::build_loaded_file(
                "src/x.rs".into(),
                "0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n".into(),
                "0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n".into(),
                Some(perch_git::ChangeStatus::Modified),
                false,
                perch_git::Scope::Branch,
                String::new(),
            ))
        };
        app.begin_item_review(review, "Open", "a", 81);
        app.apply_with_review(review_ready("a", 81), review);
        review.show_tab(ItemTab::Code);
        review.open_tab("src/x.rs");
        review.finish_load("src/x.rs", loaded());
        review.last_position.set(Some((2, 0)));
        review.last_position_base.set(false);
        crate::ui::new_work::open(app, &backend);
        // Reload the same item from new work, then move the caret within it.
        app.begin_item_review(review, "Open", "a", 82);
        app.apply_with_review(review_ready("a", 82), review);
        review.finish_load("src/x.rs", loaded());
        review.last_position.set(Some((8, 0)));
        // Back to new work, then Back to line 2 on a.
        crate::ui::history::travel(app, review, &backend, true);
        assert!(app.new_work.open.get_untracked());
        crate::ui::history::travel(app, review, &backend, true);
        assert!(!app.new_work.open.get_untracked());
        assert_eq!(
            review.pending_jump.get_untracked(),
            Some(("src/x.rs".into(), 2, 0)),
            "Back did not return to line 2"
        );
    }

    /// A click that shows Code and then a file is one step back to where
    /// it was made; closing the file showing is a step, which Back undoes.
    #[test]
    fn a_move_of_several_steps_is_one_place_back() {
        use crate::review::model::{ItemTab, Place, Spot};
        let review = review_of("a");
        let line = |path: &str| Place {
            item: Some("a".into()),
            spot: Spot::Line {
                path: path.into(),
                line: 0,
            },
        };
        review.one_move(|| {
            review.show_tab(ItemTab::Code);
            review.open_tab("src/x.rs");
        });
        review.open_tab("src/y.rs");
        review.close_tab("src/y.rs");
        let mut history = review.history.get();
        assert_eq!(history.back(None), Some(line("src/y.rs")));
        assert_eq!(history.back(None), Some(line("src/x.rs")));
        assert_eq!(
            history.back(None),
            Some(Place {
                item: Some("a".into()),
                spot: Spot::Conversation,
            })
        );
        assert_eq!(history.back(None), None);
    }

    /// A ready for the item already open, as agent navigation within it
    /// sends, or a pull request opened again at a head that moved, leaves
    /// its pane as it is on screen and asks for its files again: a load
    /// on its way was for the last generation, and is dropped.
    #[test]
    fn a_ready_for_the_item_already_open_keeps_its_pane() {
        use crate::review::model::ItemTab;
        let app = AppState::new();
        let review = review_of("same");
        review.open_tab("src/x.rs");
        review.show_tab(ItemTab::Code);
        app.expect_item_navigation("same", 43);

        app.apply_with_review(review_ready("same", 43), review);

        assert_eq!(review.tab.get(), ItemTab::Code);
        assert_eq!(review.active.get().as_deref(), Some("src/x.rs"));
        assert_eq!(app.reload.get(), ["src/x.rs"]);
        assert!(review.is_loading("src/x.rs"));
    }

    #[test]
    fn an_accepted_same_item_ready_fences_the_old_lsp_status() {
        let app = AppState::new();
        let review = review_of("same");
        review.set_server_status(
            perch_lsp::ServerKind::RustAnalyzer,
            perch_lsp::Status::Ready,
        );
        app.expect_item_navigation("same", 42);

        app.apply_with_review(review_ready("same", 42), review);

        assert_eq!(review.lsp_status.get(), Default::default());
    }

    fn missing_rust() -> perch_lsp::Missing {
        perch_lsp::Missing {
            kind: perch_lsp::ServerKind::RustAnalyzer,
            needs: None,
            install: Some(Box::new(perch_lsp::Install::Command {
                program: "rustup".into(),
                args: vec!["component".into(), "add".into(), "rust-analyzer".into()],
                env: Vec::new(),
                into: None,
            })),
            toolchain: Some("1.98.1-aarch64-apple-darwin".into()),
        }
    }

    fn offers(app: &AppState) -> Vec<ServerOffer> {
        app.toasts.with(|toasts| {
            toasts
                .iter()
                .filter_map(|toast| match &toast.kind {
                    ToastKind::Server(offer) => Some(offer.clone()),
                    _ => None,
                })
                .collect()
        })
    }

    /// A missing server is offered once, stays offered under other news,
    /// and once closed stays closed until a goto asks for it.
    #[test]
    fn a_missing_server_is_offered_until_it_is_turned_down() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let review = ReviewState::new();
        app.begin_item_review(review, "Open", "a", 91);
        app.apply_with_review(review_ready("a", 91), review);
        let missing = || Event::LspStatus {
            navigation_id: 91,
            kind: perch_lsp::ServerKind::RustAnalyzer,
            status: perch_lsp::Status::Missing(missing_rust()),
        };
        app.apply_with_review(missing(), review);
        let offered = offers(&app);
        assert_eq!(offered.len(), 1);
        assert_eq!(
            offered[0].text,
            "rust-analyzer isn't installed for Rust 1.98.1."
        );
        assert_eq!(offered[0].action, "Install");
        app.apply_with_review(missing(), review);
        assert_eq!(offers(&app).len(), 1, "the same offer is up once");

        // News goes over it, and it comes back when the news goes.
        app.complain("Could not post");
        assert_eq!(app.notice().as_deref(), Some("Could not post"));
        let news = app.current_toast().unwrap().token;
        app.dismiss_toast(news);
        assert!(matches!(
            app.current_toast().unwrap().kind,
            ToastKind::Server(_)
        ));

        let token = app.current_toast().unwrap().token;
        app.decline_offer(token, &offered[0].key);
        assert!(offers(&app).is_empty());
        app.apply_with_review(missing(), review);
        assert!(offers(&app).is_empty(), "closed for the session");

        // A goto that wanted the server offers it again, with its line.
        app.offer_server(
            ServerOffer::missing(
                &missing_rust(),
                Some("No definition found for `x`: …".into()),
            ),
            true,
        );
        assert_eq!(offers(&app)[0].text, "No definition found for `x`: …");
    }

    /// News that comes while earlier news is over an offer shows next,
    /// and the offer comes back only once all of it has gone.
    #[test]
    fn news_after_news_over_an_offer_shows_before_the_offer() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        app.offer_server(ServerOffer::missing(&missing_rust(), None), true);
        app.complain("Could not post");
        app.show_agent_completion("run".into());

        let news = app.current_toast().unwrap().token;
        app.dismiss_toast(news);
        assert!(matches!(
            app.current_toast().unwrap().kind,
            ToastKind::AgentRun(ref id) if id == "run"
        ));
        let news = app.current_toast().unwrap().token;
        app.dismiss_toast(news);
        assert!(matches!(
            app.current_toast().unwrap().kind,
            ToastKind::Server(_)
        ));
    }

    /// The offer to start a server comes down once the server says
    /// anything, as when a file of its language opening starts it.
    #[test]
    fn an_offer_to_start_goes_once_its_server_speaks() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let review = ReviewState::new();
        app.begin_item_review(review, "Open", "a", 91);
        app.apply_with_review(review_ready("a", 91), review);
        let rust = perch_lsp::ServerKind::RustAnalyzer;
        app.offer_server(
            ServerOffer::start(rust, "No definition found for `x`".into()),
            true,
        );
        assert_eq!(offers(&app).len(), 1);
        assert_eq!(offers(&app)[0].action, "Start");
        app.apply_with_review(
            Event::LspStatus {
                navigation_id: 91,
                kind: rust,
                status: perch_lsp::Status::Starting,
            },
            review,
        );
        assert!(offers(&app).is_empty());
    }

    /// A server held for want of trust asks once for the item, naming
    /// every kind held. The ask goes as soon as another item begins
    /// opening, and once nothing is held any more; an install leaves it.
    #[test]
    fn a_held_server_asks_for_trust_until_another_item_opens() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let review = ReviewState::new();
        app.begin_item_review(review, "Open", "a", 91);
        app.apply_with_review(review_ready("a", 91), review);
        let rust = perch_lsp::ServerKind::RustAnalyzer;
        let status = |navigation_id, kind, status| Event::LspStatus {
            navigation_id,
            kind,
            status,
        };
        // Counted through what a write runs: Held again, as each file of
        // its language opened sends it, writes nothing.
        let writes = RwSignal::new(0);
        floem::reactive::Effect::new(move |_| {
            floem::reactive::SignalTrack::track(&review.lsp_status);
            writes.update(|w| *w += 1);
        });
        app.apply_with_review(status(91, rust, perch_lsp::Status::Held), review);
        app.apply_with_review(status(91, rust, perch_lsp::Status::Held), review);
        assert_eq!(writes.get(), 2, "the effect's first run, and one write");
        let offered = offers(&app);
        assert_eq!(offered.len(), 1, "one ask for the item");
        assert_eq!(
            offered[0].text,
            "rust-analyzer would run the build scripts and proc macros in slatedb/slatedb."
        );
        assert_eq!(offered[0].action, "Trust and start");
        assert_eq!(
            offered[0].trust.as_ref().map(|t| t.item_id.as_str()),
            Some("a")
        );
        assert_eq!(offered[0].key, "trust a");

        // A second kind held joins the same toast.
        let jdtls = perch_lsp::ServerKind::Jdtls;
        app.apply_with_review(status(91, jdtls, perch_lsp::Status::Held), review);
        let offered = offers(&app);
        assert_eq!(offered.len(), 1);
        assert_eq!(
            offered[0].text,
            "rust-analyzer and jdtls would run the build scripts and proc macros, and the \
             Gradle or Maven build in slatedb/slatedb."
        );

        // An install's news reaches every window, and leaves it.
        app.apply_with_review(
            Event::LspInstalled {
                kind: rust,
                install: *missing_rust().install.unwrap(),
            },
            review,
        );
        assert_eq!(offers(&app).len(), 1);
        // The same item opening again keeps it.
        app.begin_item_review(review, "Open", "a", 92);
        assert_eq!(offers(&app).len(), 1);

        // Another item beginning to open takes it down, before any Ready.
        app.begin_item_review(review, "Open", "b", 93);
        assert!(offers(&app).is_empty());

        // As does a server no longer held, as after a trust in another
        // window.
        app.begin_item_review(review, "Open", "a", 94);
        app.apply_with_review(review_ready("a", 94), review);
        app.apply_with_review(status(94, rust, perch_lsp::Status::Held), review);
        assert_eq!(offers(&app).len(), 1);
        // The same item ready again starts its statuses over. Another
        // server's, before Held comes again, leaves the ask where it is.
        app.apply_with_review(review_ready("a", 94), review);
        let gopls = perch_lsp::ServerKind::Gopls;
        app.apply_with_review(status(94, gopls, perch_lsp::Status::Starting), review);
        assert_eq!(offers(&app).len(), 1);
        app.apply_with_review(status(94, rust, perch_lsp::Status::Held), review);
        assert_eq!(offers(&app).len(), 1);
        app.apply_with_review(status(94, rust, perch_lsp::Status::Starting), review);
        assert!(offers(&app).is_empty());
    }

    /// One of two servers held moving on, as after Always Trust for it
    /// from the worktree menu, leaves the offer naming the other, with
    /// only its box still ticked. The last one moving on takes it down.
    #[test]
    fn a_trust_offer_narrows_to_the_servers_still_held() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let review = ReviewState::new();
        app.begin_item_review(review, "Open", "a", 91);
        app.apply_with_review(review_ready("a", 91), review);
        let (rust, jdtls) = (
            perch_lsp::ServerKind::RustAnalyzer,
            perch_lsp::ServerKind::Jdtls,
        );
        let status = |kind, status| Event::LspStatus {
            navigation_id: 91,
            kind,
            status,
        };
        app.apply_with_review(status(rust, perch_lsp::Status::Held), review);
        app.apply_with_review(status(jdtls, perch_lsp::Status::Held), review);
        app.trust_everywhere.set(vec![rust, jdtls]);

        app.apply_with_review(status(rust, perch_lsp::Status::Starting), review);
        let offered = offers(&app);
        assert_eq!(offered.len(), 1);
        assert_eq!(
            offered[0].text,
            "jdtls would run the Gradle or Maven build in slatedb/slatedb."
        );
        assert_eq!(
            offered[0].trust.as_ref().map(|t| t.kinds.clone()),
            Some(vec![jdtls])
        );
        assert_eq!(app.trust_everywhere.get_untracked(), [jdtls]);

        app.apply_with_review(status(jdtls, perch_lsp::Status::Starting), review);
        assert!(offers(&app).is_empty());
    }

    /// The servers trusted on a repository come from the backend, and
    /// match the repository in any case.
    #[test]
    fn trusted_servers_match_a_repository_in_any_case() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let rust = perch_lsp::ServerKind::RustAnalyzer;
        app.apply(Event::TrustedServers(vec![(
            "SlateDB/slatedb".parse().unwrap(),
            rust,
        )]));
        assert!(app.trusts_everywhere(&"slatedb/SLATEDB".parse().unwrap(), rust));
        assert!(!app.trusts_everywhere(
            &"slatedb/slatedb".parse().unwrap(),
            perch_lsp::ServerKind::Jdtls
        ));
        assert!(!app.trusts_everywhere(&"slatedb/other".parse().unwrap(), rust));
    }

    /// A goto's ask says what it couldn't find. A Held for the same
    /// servers, as each file opened sends, leaves that line; one for
    /// another server names it.
    #[test]
    fn a_goto_s_ask_keeps_its_line_until_another_server_is_held() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let review = ReviewState::new();
        app.begin_item_review(review, "Open", "a", 91);
        app.apply_with_review(review_ready("a", 91), review);
        let rust = perch_lsp::ServerKind::RustAnalyzer;
        let item = review.item.get_untracked().unwrap();
        let mut asked = ServerOffer::held(&item, &[rust]);
        asked.text = format!("No definition found for `x`: {}", asked.text);
        app.offer_server(asked.clone(), true);
        let status = |kind| Event::LspStatus {
            navigation_id: 91,
            kind,
            status: perch_lsp::Status::Held,
        };
        app.apply_with_review(status(rust), review);
        assert_eq!(offers(&app)[0].text, asked.text);
        app.apply_with_review(status(perch_lsp::ServerKind::Jdtls), review);
        assert_eq!(
            offers(&app)[0].text,
            "rust-analyzer and jdtls would run the build scripts and proc macros, and the \
             Gradle or Maven build in slatedb/slatedb."
        );
    }

    /// The ask names a pull request with its author and says that trust
    /// covers later pushes; a branch is named with its repository.
    #[test]
    fn a_held_offer_names_a_pull_request_and_its_author() {
        let rust = perch_lsp::ServerKind::RustAnalyzer;
        let mut item = Item::new(
            &"slatedb/slatedb".parse().unwrap(),
            "2026-09-18T09:59:00Z".parse().unwrap(),
        );
        item.id = "pr".into();
        let pull = crate::review::header::tests::pull_request(812);
        item.subject = Some(ItemSubject::PullRequest(pull));
        assert_eq!(
            ServerOffer::held(&item, &[rust]).text,
            "rust-analyzer would run the build scripts and proc macros in slatedb/slatedb#812 \
             by @u. Trusting it covers later pushes too."
        );
        item.subject = None;
        item.checkout = Some(perch_core::ItemCheckout {
            branch: "perch/pr-57-work".into(),
            base_ref: "main".into(),
            head_sha: "h".into(),
            path: "/w/pr-57-work".into(),
            owned: true,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        assert_eq!(
            ServerOffer::held(&item, &[rust]).text,
            "rust-analyzer would run the build scripts and proc macros in slatedb/slatedb on \
             perch/pr-57-work."
        );
    }

    /// An out-of-date install of Perch's is offered its update once, not
    /// again for each start, and not for a navigation since left.
    #[test]
    fn an_old_install_is_offered_its_update_once() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let review = ReviewState::new();
        app.begin_item_review(review, "Open", "a", 93);
        app.apply_with_review(review_ready("a", 93), review);
        let update = |navigation_id| Event::LspUpdateAvailable {
            navigation_id,
            kind: perch_lsp::ServerKind::Gopls,
            text: "gopls 0.23.0 is available.".into(),
            install: perch_lsp::Install::Command {
                program: "go".into(),
                args: vec!["install".into()],
                env: Vec::new(),
                into: None,
            },
        };
        app.apply_with_review(update(92), review);
        assert!(offers(&app).is_empty(), "a navigation since left");
        app.apply_with_review(update(93), review);
        app.apply_with_review(update(93), review);
        let offered = offers(&app);
        assert_eq!(offered.len(), 1);
        assert_eq!(offered[0].action, "Update");
        assert_eq!(offered[0].text, "gopls 0.23.0 is available.");
        let token = app.current_toast().unwrap().token;
        app.decline_offer(token, &offered[0].key);
        app.apply_with_review(update(93), review);
        assert!(offers(&app).is_empty(), "turned down for the session");
    }

    /// Every window hears an install run; the one whose server was missing
    /// for want of it starts the server, and a failure says why.
    #[test]
    fn an_installed_server_starts_where_it_was_missing() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let review = ReviewState::new();
        app.begin_item_review(review, "Open", "a", 92);
        app.apply_with_review(review_ready("a", 92), review);
        let kind = perch_lsp::ServerKind::RustAnalyzer;
        app.apply_with_review(
            Event::LspStatus {
                navigation_id: 92,
                kind,
                status: perch_lsp::Status::Missing(missing_rust()),
            },
            review,
        );
        app.apply_with_review(Event::LspInstalling { kind }, review);
        assert!(app.installing_servers.get().contains(&kind));

        let mut other = missing_rust();
        other.install = None;
        app.apply_with_review(
            Event::LspInstalled {
                kind,
                install: perch_lsp::Install::Command {
                    program: "rustup".into(),
                    args: vec!["something".into(), "else".into()],
                    env: Vec::new(),
                    into: None,
                },
            },
            review,
        );
        assert!(
            review.pending_server_starts.get().is_empty(),
            "another toolchain's install"
        );
        assert!(offers(&app).is_empty());

        app.apply_with_review(
            Event::LspInstalled {
                kind,
                install: *missing_rust().install.unwrap(),
            },
            review,
        );
        assert!(!app.installing_servers.get().contains(&kind));
        assert_eq!(review.pending_server_starts.get(), [kind]);
        assert_eq!(
            review.lsp_status.get().get(kind),
            Some(&perch_lsp::Status::Starting)
        );

        app.apply_with_review(
            Event::LspInstallFailed {
                kind,
                error: "no network".into(),
            },
            review,
        );
        assert_eq!(
            app.notice().as_deref(),
            Some("Couldn't install rust-analyzer: no network")
        );
    }

    #[test]
    fn a_server_that_cannot_load_its_workspace_says_so_once() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let review = ReviewState::new();
        app.begin_item_review(review, "Open", "a", 81);
        app.apply_with_review(review_ready("a", 81), review);
        let status = |status| Event::LspStatus {
            navigation_id: 81,
            kind: perch_lsp::ServerKind::RustAnalyzer,
            status,
        };
        let unhealthy = perch_lsp::Status::Unhealthy {
            message: "Failed to load workspaces\nUsage: cargo metadata".into(),
        };

        app.apply_with_review(status(perch_lsp::Status::Ready), review);
        assert_eq!(app.notice(), None);
        // Ready: what came back empty is asked again by the root view.
        assert_eq!(
            review.pending_ready.get(),
            [perch_lsp::ServerKind::RustAnalyzer]
        );
        review.pending_ready.set(Vec::new());
        app.apply_with_review(status(unhealthy.clone()), review);
        assert!(review.pending_ready.get().is_empty());
        assert_eq!(
            app.notice().as_deref(),
            Some("rust-analyzer: Failed to load workspaces")
        );
        assert!(!review.lsp_status.get().usable_for("src/lib.rs"));

        // The same again is no news.
        app.notify("", Tone::Error);
        app.apply_with_review(status(unhealthy), review);
        assert_eq!(app.notice(), None);

        // A warning leaves the server usable and says its first line.
        app.apply_with_review(status(perch_lsp::Status::Ready), review);
        app.apply_with_review(
            Event::LspWarning {
                navigation_id: 81,
                kind: perch_lsp::ServerKind::RustAnalyzer,
                message: "Failed to read Cargo metadata: unexpected argument\n\nUsage: cargo"
                    .into(),
            },
            review,
        );
        assert_eq!(
            app.notice().as_deref(),
            Some("rust-analyzer: Failed to read Cargo metadata: unexpected argument")
        );
        assert!(review.lsp_status.get().usable_for("src/lib.rs"));

        // A warning whose first line ends in `:` keeps the detail line under it.
        app.apply_with_review(
            Event::LspWarning {
                navigation_id: 81,
                kind: perch_lsp::ServerKind::RustAnalyzer,
                message: "invalid config value:\ncheck/overrideCommand: unexpected field\n;".into(),
            },
            review,
        );
        assert_eq!(
            app.notice().as_deref(),
            Some("rust-analyzer: invalid config value: check/overrideCommand: unexpected field")
        );
        let problems_after_first = app.recent_problems.with(|p| p.len());

        // The same warning again in the same session does not re-toast or
        // add another problem.
        app.notify("", Tone::Error);
        app.apply_with_review(
            Event::LspWarning {
                navigation_id: 81,
                kind: perch_lsp::ServerKind::RustAnalyzer,
                message: "invalid config value:\ncheck/overrideCommand: unexpected field\n;".into(),
            },
            review,
        );
        assert_eq!(app.notice(), None);
        assert_eq!(app.recent_problems.with(|p| p.len()), problems_after_first);

        // A muted warning loaded from meta stays silent on a fresh session,
        // while a different warning still surfaces.
        let fresh = AppState::new();
        let fresh_review = ReviewState::new();
        fresh.begin_item_review(fresh_review, "Open", "b", 82);
        fresh.apply_with_review(review_ready("b", 82), fresh_review);
        let muted = serde_json::to_string(&[
            "rust-analyzer: invalid config value: check/overrideCommand: unexpected field",
        ])
        .unwrap();
        fresh.apply(Event::Meta {
            key: crate::backend::MUTED_LSP_WARNINGS_META_KEY.into(),
            value: Some(muted),
        });
        fresh.apply_with_review(
            Event::LspWarning {
                navigation_id: 82,
                kind: perch_lsp::ServerKind::RustAnalyzer,
                message: "invalid config value:\ncheck/overrideCommand: unexpected field\n;".into(),
            },
            fresh_review,
        );
        assert_eq!(fresh.notice(), None);
        fresh.apply_with_review(
            Event::LspWarning {
                navigation_id: 82,
                kind: perch_lsp::ServerKind::RustAnalyzer,
                message: "a different warning".into(),
            },
            fresh_review,
        );
        assert_eq!(
            fresh.notice().as_deref(),
            Some("rust-analyzer: a different warning")
        );

        // One from a checkout since left says nothing.
        app.notify("", Tone::Error);
        app.apply_with_review(
            Event::LspWarning {
                navigation_id: 80,
                kind: perch_lsp::ServerKind::RustAnalyzer,
                message: "stale".into(),
            },
            review,
        );
        assert_eq!(app.notice(), None);
    }

    #[test]
    fn file_results_require_the_current_scope_generation() {
        let app = AppState::new();
        let review = ReviewState::new();

        app.begin_item_review(review, "Open", "same", 61);
        app.apply_with_review(review_ready_at_scope("same", 61, 610), review);
        review.loading.update(|loading| {
            loading.insert("src/loaded.rs".into());
            loading.insert("src/failed.rs".into());
        });
        let file = Arc::new(crate::backend::build_loaded_file(
            "src/loaded.rs".into(),
            "new\n".into(),
            "old\n".into(),
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            String::new(),
        ));

        app.apply_with_review(
            Event::FileLoaded {
                navigation_id: 61,
                scope_gen: 609,
                item_id: "same".into(),
                path: "src/loaded.rs".into(),
                file: file.clone(),
            },
            review,
        );
        app.apply_with_review(
            Event::FileFailed {
                navigation_id: 61,
                scope_gen: 609,
                item_id: "same".into(),
                path: "src/failed.rs".into(),
                message: "stale".into(),
            },
            review,
        );
        assert!(!review
            .files
            .with(|files| files.contains_key("src/loaded.rs")));
        assert!(review
            .loading
            .with(|loading| loading.contains("src/loaded.rs")));
        assert!(review
            .loading
            .with(|loading| loading.contains("src/failed.rs")));

        app.apply_with_review(
            Event::FileLoaded {
                navigation_id: 61,
                scope_gen: 610,
                item_id: "same".into(),
                path: "src/loaded.rs".into(),
                file,
            },
            review,
        );
        app.apply_with_review(
            Event::FileFailed {
                navigation_id: 61,
                scope_gen: 610,
                item_id: "same".into(),
                path: "src/failed.rs".into(),
                message: "current".into(),
            },
            review,
        );
        assert!(review
            .files
            .with(|files| files.contains_key("src/loaded.rs")));
        assert!(!review
            .loading
            .with(|loading| loading.contains("src/loaded.rs")));
        assert!(!review
            .loading
            .with(|loading| loading.contains("src/failed.rs")));
    }

    /// A new list under the scope held, as a look after an agent's edit
    /// sends, asks again for the loaded files whose entry changed and
    /// leaves them showing until their new sides arrive. One whose entry
    /// is the same is kept as it is; with the head moved, it is asked for
    /// too. Another scope forgets them at once.
    #[test]
    fn a_reread_scope_reloads_the_files_whose_entry_changed_and_keeps_them_showing() {
        let app = AppState::new();
        let review = ReviewState::new();

        app.begin_item_review(review, "Open", "same", 81);
        app.apply_with_review(review_ready_at_scope("same", 81, 810), review);
        let loaded = |path: &str, text: &str| {
            Arc::new(crate::backend::build_loaded_file(
                path.into(),
                text.into(),
                "old\n".into(),
                Some(perch_git::ChangeStatus::Modified),
                false,
                perch_git::Scope::Branch,
                String::new(),
            ))
        };
        let entry = |path: &str, blob: &str| perch_git::ChangedFile {
            path: path.into(),
            old_path: None,
            status: perch_git::ChangeStatus::Modified,
            additions: 1,
            deletions: 1,
            binary: false,
            head_blob: Some(blob.into()),
        };
        let ready =
            |scope_gen, scope, files: Vec<perch_git::ChangedFile>, reread_all| Event::ScopeReady {
                scope_id: 0,
                navigation_id: 81,
                scope_gen,
                item_id: "same".into(),
                scope,
                files: Arc::new(files),
                reread_all,
            };
        let file_loaded = |scope_gen, path: &str, text: &str| Event::FileLoaded {
            navigation_id: 81,
            scope_gen,
            item_id: "same".into(),
            path: path.into(),
            file: loaded(path, text),
        };
        review.finish_load("src/x.rs", loaded("src/x.rs", "before\n"));
        review.finish_load("src/y.rs", loaded("src/y.rs", "same\n"));
        let _ = app.reload.try_update(std::mem::take);

        // Both enter the list: both are asked for again.
        app.apply_with_review(
            ready(
                811,
                perch_git::Scope::Branch,
                vec![entry("src/x.rs", "x1"), entry("src/y.rs", "y1")],
                false,
            ),
            review,
        );
        let mut asked = app.reload.try_update(std::mem::take).unwrap();
        asked.sort();
        assert_eq!(asked, ["src/x.rs", "src/y.rs"]);
        assert!(review.is_loading("src/x.rs"));
        assert!(
            review.file("src/x.rs").is_some(),
            "it shows while it reloads"
        );
        app.apply_with_review(file_loaded(811, "src/x.rs", "after\n"), review);
        app.apply_with_review(file_loaded(811, "src/y.rs", "same\n"), review);
        assert!(!review.is_loading("src/x.rs"));
        assert!(review
            .file("src/x.rs")
            .unwrap()
            .buffer
            .text
            .contains("after"));

        // Only x's blob moved: y is kept, the very file it was.
        let y = review.file("src/y.rs").unwrap();
        app.apply_with_review(
            ready(
                812,
                perch_git::Scope::Branch,
                vec![entry("src/x.rs", "x2"), entry("src/y.rs", "y1")],
                false,
            ),
            review,
        );
        assert_eq!(app.reload.try_update(std::mem::take).unwrap(), ["src/x.rs"]);
        assert!(!review.is_loading("src/y.rs"));
        assert!(Arc::ptr_eq(&y, &review.file("src/y.rs").unwrap()));

        // x's answer for 812 never came; the next list asks again though
        // its entry is the same, since that answer would be dropped.
        app.apply_with_review(
            ready(
                813,
                perch_git::Scope::Branch,
                vec![entry("src/x.rs", "x2"), entry("src/y.rs", "y1")],
                false,
            ),
            review,
        );
        assert_eq!(app.reload.try_update(std::mem::take).unwrap(), ["src/x.rs"]);
        app.apply_with_review(file_loaded(813, "src/x.rs", "after\n"), review);

        // The head moved: everything is read again.
        app.apply_with_review(
            ready(
                814,
                perch_git::Scope::Branch,
                vec![entry("src/x.rs", "x2"), entry("src/y.rs", "y1")],
                true,
            ),
            review,
        );
        let mut asked = app.reload.try_update(std::mem::take).unwrap();
        asked.sort();
        assert_eq!(asked, ["src/x.rs", "src/y.rs"]);

        app.apply_with_review(
            ready(815, perch_git::Scope::Uncommitted, Vec::new(), true),
            review,
        );
        assert!(review.file("src/x.rs").is_none());
    }

    #[test]
    fn scope_and_commit_results_require_the_current_navigation_and_generation() {
        let app = AppState::new();
        let review = ReviewState::new();

        app.begin_item_review(review, "Open", "same", 71);
        app.apply_with_review(review_ready_at_scope("same", 71, 710), review);
        let changed = Arc::new(vec![perch_git::ChangedFile {
            path: "src/current.rs".into(),
            old_path: None,
            status: perch_git::ChangeStatus::Modified,
            additions: 1,
            deletions: 0,
            binary: false,
            head_blob: Some("current".into()),
        }]);

        app.apply_with_review(
            Event::ScopeReady {
                scope_id: 0,
                navigation_id: 70,
                scope_gen: 711,
                item_id: "same".into(),
                scope: perch_git::Scope::Branch,
                files: changed.clone(),
                reread_all: true,
            },
            review,
        );
        assert_eq!(review.scope_gen.get(), Some(710));
        assert!(review.changed_files.get().is_empty());

        app.apply_with_review(
            Event::ScopeReady {
                scope_id: 0,
                navigation_id: 71,
                scope_gen: 712,
                item_id: "same".into(),
                scope: perch_git::Scope::Branch,
                files: changed,
                reread_all: true,
            },
            review,
        );
        assert_eq!(review.scope_gen.get(), Some(712));
        assert_eq!(review.changed_files.get()[0].path, "src/current.rs");

        app.apply_with_review(
            Event::CommitsReady {
                scope_id: 0,
                navigation_id: 71,
                scope_gen: 710,
                item_id: "same".into(),
                commits: Arc::new(Vec::new()),
                dirt: perch_git::Dirt::default(),
                since: Some("stale-generation".into()),
                last_run: crate::backend::LastRun::None,
            },
            review,
        );
        app.apply_with_review(
            Event::CommitsReady {
                scope_id: 0,
                navigation_id: 70,
                scope_gen: 712,
                item_id: "same".into(),
                commits: Arc::new(Vec::new()),
                dirt: perch_git::Dirt::default(),
                since: Some("stale-navigation".into()),
                last_run: crate::backend::LastRun::None,
            },
            review,
        );
        assert!(review.since_head.with(Option::is_none));

        app.apply_with_review(
            Event::CommitsReady {
                scope_id: 0,
                navigation_id: 71,
                scope_gen: 712,
                item_id: "same".into(),
                commits: Arc::new(Vec::new()),
                dirt: perch_git::Dirt::default(),
                since: Some("current".into()),
                last_run: crate::backend::LastRun::None,
            },
            review,
        );
        assert_eq!(review.since_head.get().as_deref(), Some("current"));
    }

    #[test]
    fn review_navigation_selects_only_the_latest_attempts_exact_group() {
        let app = AppState::new();
        let review = review_of("wt");

        let first =
            app.begin_agent_review_navigation(review, "wt".into(), "attempt-old".into(), 41);
        let latest =
            app.begin_agent_review_navigation(review, "wt".into(), "attempt-new".into(), 42);
        assert!(latest > first);

        app.apply_with_review(
            Event::AgentReviewNavigationReady {
                item_id: "wt".into(),
                attempt_id: "attempt-old".into(),
                request_id: 41,
                owner_changed: false,
                summary: Box::new(historical_summary("group-old")),
            },
            review,
        );
        assert!(review.historical_review.with(Option::is_none));

        app.apply_with_review(
            Event::AgentReviewNavigationReady {
                item_id: "wt".into(),
                attempt_id: "attempt-new".into(),
                request_id: 42,
                owner_changed: false,
                summary: Box::new(historical_summary("group-new")),
            },
            review,
        );
        assert_eq!(
            review
                .historical_review
                .with(|selected| selected.as_ref().map(|summary| summary.group.id.clone())),
            Some("group-new".to_string())
        );
        assert_eq!(review.historical_review_request.get(), Some(42));
        assert!(app.pending_agent_navigation.with(Option::is_none));
    }

    #[test]
    fn cross_item_attempt_failure_retains_the_new_live_owner() {
        // The popup times its messages out, which needs a root.
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let review = review_of("old-owner");
        app.expect_item_navigation("old-owner", 50);
        app.begin_agent_review_navigation(review, "wt".into(), "attempt".into(), 51);

        app.apply_with_review(review_ready("wt", 51), review);
        app.apply_with_review(
            Event::AgentReviewNavigationReady {
                item_id: "wt".into(),
                attempt_id: "attempt".into(),
                request_id: 51,
                owner_changed: true,
                summary: Box::new(historical_summary("group")),
            },
            review,
        );
        app.apply_with_review(
            Event::HistoricalReviewFailed {
                item_id: "wt".into(),
                group_id: "group".into(),
                request_id: 51,
                message: "missing snapshot".into(),
            },
            review,
        );

        assert!(review.is_item("wt"));
        assert!(review.historical_review.with(Option::is_none));
        assert!(app.accepts_navigation(51));
        assert!(!app.accepts_navigation(50));
    }

    #[test]
    fn an_older_same_head_status_generation_cannot_replace_or_clear_the_latest_overview() {
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");
        let latest = pull_request_overview("head");

        app.apply_with_review(
            Event::PullRequestOverviewLoading {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                head_sha: "head".into(),
                status_generation: 2,
            },
            review,
        );
        assert_eq!(review.pull_request_status_generation.get(), 2);
        assert!(review.pull_request_overview_loading.get());

        app.apply_with_review(
            Event::PullRequestOverviewReady {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                status_generation: 1,
                overview: pull_request_overview("head"),
            },
            review,
        );
        assert!(review.pull_request_overview.with(Option::is_none));
        assert!(review.pull_request_overview_loading.get());

        app.apply_with_review(
            Event::PullRequestOverviewReady {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                status_generation: 2,
                overview: latest.clone(),
            },
            review,
        );
        app.apply_with_review(
            Event::PullRequestOverviewFailed {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                head_sha: "head".into(),
                status_generation: 1,
                message: "stale failure".into(),
                moved_to: None,
            },
            review,
        );

        assert_eq!(review.pull_request_overview.get(), Some(latest));
        assert!(!review.pull_request_overview_loading.get());
        assert!(review.pull_request_overview_error.with(Option::is_none));
        assert_eq!(review.pull_request_status_generation.get(), 2);
    }

    #[test]
    fn a_current_status_failure_clears_the_merge_authorization_snapshot() {
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");

        app.apply_with_review(
            Event::PullRequestOverviewReady {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                status_generation: 4,
                overview: pull_request_overview("head"),
            },
            review,
        );
        assert!(review.pull_request_overview.with(Option::is_some));

        app.apply_with_review(
            Event::PullRequestOverviewFailed {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                head_sha: "head".into(),
                status_generation: 4,
                message: "status unavailable".into(),
                moved_to: None,
            },
            review,
        );

        assert!(review.pull_request_overview.with(Option::is_none));
        assert!(!review.pull_request_overview_loading.get());
        assert_eq!(
            review.pull_request_overview_error.get().as_deref(),
            Some("status unavailable")
        );
        assert_eq!(review.pull_request_status_generation.get(), 4);
    }

    #[test]
    fn a_head_github_moved_to_is_kept_until_the_item_opens_again() {
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");

        app.apply_with_review(
            Event::PullRequestOverviewFailed {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                head_sha: "head".into(),
                status_generation: 1,
                message: "could not refresh".into(),
                moved_to: None,
            },
            review,
        );
        assert_eq!(review.head_moved.get(), None);

        app.apply_with_review(
            Event::PullRequestOverviewFailed {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                head_sha: "head".into(),
                status_generation: 2,
                message: "moved".into(),
                moved_to: Some("newer".into()),
            },
            review,
        );
        assert_eq!(review.head_moved.get().as_deref(), Some("newer"));

        review.begin("Reading the pull request");
        assert_eq!(review.head_moved.get(), None);
    }

    #[test]
    fn a_refreshed_pull_request_on_another_head_marks_it_moved() {
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");
        let item = review.item.get().unwrap();

        app.apply_with_review(
            Event::PullRequestUpdated {
                item_id: "wt".into(),
                item: item.clone(),
                pull_request: Arc::new(pull_request(7, "head", "open")),
                merge_attempt_id: None,
            },
            review,
        );
        assert_eq!(review.head_moved.get(), None);

        app.apply_with_review(
            Event::PullRequestUpdated {
                item_id: "wt".into(),
                item,
                pull_request: Arc::new(pull_request(7, "newer", "open")),
                merge_attempt_id: None,
            },
            review,
        );
        assert_eq!(review.head_moved.get().as_deref(), Some("newer"));
    }

    #[test]
    fn items_before_pull_request_updated_still_marks_head_moved_and_clears_after_rebase() {
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");
        let mut item = (*review.item.get().unwrap()).clone();
        item.subject = Some(perch_core::ItemSubject::PullRequest(pull_request(
            7, "head", "open",
        )));
        item.checkout = Some(perch_core::ItemCheckout {
            branch: "perch/pr-7".into(),
            base_ref: "main".into(),
            head_sha: "head".into(),
            path: "/x".into(),
            owned: true,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            source: None,
            divergence: None,
        });
        review.item.set(Some(Arc::new(item.clone())));

        // `install_pull_request_snapshot` always sends `Event::Items` before
        // `Event::PullRequestUpdated`. The head move must not be lost between them.
        let newer_pr = pull_request(7, "newer", "open");
        let mut updated = item.clone();
        updated.subject = Some(perch_core::ItemSubject::PullRequest(newer_pr.clone()));
        app.apply_with_review(Event::Items(vec![updated.clone()]), review);
        app.apply_with_review(
            Event::PullRequestUpdated {
                item_id: "wt".into(),
                item: Arc::new(updated.clone()),
                pull_request: Arc::new(newer_pr.clone()),
                merge_attempt_id: None,
            },
            review,
        );

        assert_eq!(review.head_moved.get().as_deref(), Some("newer"));
        assert_eq!(crate::review::moved_head(review).as_deref(), Some("newer"));

        // Rebasing local commits onto the new head leaves the checkout ahead of
        // `newer` with `behind == 0`: it is no longer behind the moved head.
        let mut rebased = updated.clone();
        let checkout = rebased.checkout.as_mut().unwrap();
        checkout.head_sha = "rebased".into();
        checkout.divergence = Some(perch_core::Divergence {
            head: "rebased".into(),
            pr_head: "newer".into(),
            ahead: 1,
            behind: 0,
        });
        app.apply_with_review(Event::Items(vec![rebased]), review);
        assert_eq!(crate::review::moved_head(review), None);

        // Catching the checkout up to `newer` clears `head_moved`.
        let mut caught_up = updated;
        caught_up.checkout.as_mut().unwrap().head_sha = "newer".into();
        app.apply_with_review(Event::Items(vec![caught_up]), review);
        assert_eq!(review.head_moved.get(), None);
        assert_eq!(crate::review::moved_head(review), None);
    }

    #[test]
    fn pull_request_catching_up_to_checkout_clears_moved_and_upstream_changed() {
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "old");
        let mut item = (*review.item.get().unwrap()).clone();
        item.subject = Some(perch_core::ItemSubject::PullRequest(pull_request(
            7, "old", "open",
        )));
        item.checkout = Some(perch_core::ItemCheckout {
            branch: "feature".into(),
            base_ref: "main".into(),
            head_sha: "pushed".into(),
            path: "/x".into(),
            owned: true,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            source: None,
            divergence: Some(perch_core::Divergence {
                head: "pushed".into(),
                pr_head: "old".into(),
                ahead: 1,
                behind: 0,
            }),
        });
        review.item.set(Some(Arc::new(item.clone())));
        review.upstream_changed.set(true);
        review.head_moved.set(Some("old".into()));

        // Install the pushed PR snapshot the same way `install_pull_request_snapshot`
        // does: `Event::Items` first, then `Event::PullRequestUpdated`.
        let pushed_pr = pull_request(7, "pushed", "open");
        let mut synced = item;
        synced.subject = Some(perch_core::ItemSubject::PullRequest(pushed_pr.clone()));
        app.apply_with_review(Event::Items(vec![synced.clone()]), review);
        app.apply_with_review(
            Event::PullRequestUpdated {
                item_id: "wt".into(),
                item: Arc::new(synced),
                pull_request: Arc::new(pushed_pr),
                merge_attempt_id: None,
            },
            review,
        );

        assert_eq!(review.head_moved.get(), None);
        assert!(!review.upstream_changed.get());
        assert_eq!(review.item.get().unwrap().divergence(), None);
    }

    #[test]
    fn only_the_current_merge_attempt_can_be_settled_by_refresh_or_failure() {
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");
        let item = review.item.get().unwrap();

        app.apply_with_review(
            Event::PullRequestMergeStarted {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                expected_head_sha: "head".into(),
                attempt_id: 10,
            },
            review,
        );
        assert!(review.merge_pending.get());
        assert_eq!(review.merge_attempt_id.get(), Some(10));

        app.apply_with_review(
            Event::PullRequestUpdated {
                item_id: "wt".into(),
                item: item.clone(),
                pull_request: Arc::new(pull_request(7, "head", "open")),
                merge_attempt_id: None,
            },
            review,
        );
        app.apply_with_review(
            Event::PullRequestUpdated {
                item_id: "wt".into(),
                item: item.clone(),
                pull_request: Arc::new(pull_request(7, "head", "open")),
                merge_attempt_id: Some(9),
            },
            review,
        );
        app.apply_with_review(
            Event::PullRequestMergeFailed {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                expected_head_sha: "head".into(),
                attempt_id: 9,
                message: "stale failure".into(),
                moved_to: None,
            },
            review,
        );
        assert!(review.merge_pending.get());
        assert_eq!(review.merge_attempt_id.get(), Some(10));
        assert!(review.merge_error.with(Option::is_none));

        app.apply_with_review(
            Event::PullRequestMergeFailed {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                expected_head_sha: "head".into(),
                attempt_id: 10,
                message: "merge failed".into(),
                moved_to: Some("newer".into()),
            },
            review,
        );
        assert!(!review.merge_pending.get());
        assert_eq!(review.merge_attempt_id.get(), Some(10));
        assert_eq!(review.merge_error.get().as_deref(), Some("merge failed"));
        // The head GitHub moved to comes with the refusal.
        assert_eq!(review.head_moved.get().as_deref(), Some("newer"));

        app.apply_with_review(
            Event::PullRequestMergeStarted {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                expected_head_sha: "head".into(),
                attempt_id: 11,
            },
            review,
        );
        app.apply_with_review(
            Event::PullRequestUpdated {
                item_id: "wt".into(),
                item: item.clone(),
                pull_request: Arc::new(pull_request(7, "head", "open")),
                merge_attempt_id: Some(10),
            },
            review,
        );
        assert!(review.merge_pending.get());
        assert_eq!(review.merge_attempt_id.get(), Some(11));

        app.apply_with_review(
            Event::PullRequestUpdated {
                item_id: "wt".into(),
                item,
                pull_request: Arc::new(pull_request(7, "head", "closed")),
                merge_attempt_id: Some(11),
            },
            review,
        );
        assert!(!review.merge_pending.get());
        assert_eq!(review.merge_attempt_id.get(), Some(11));
        assert!(review.merge_error.with(Option::is_none));
    }

    /// A discussion with one comment, `IC_1`, carrying `reactions`.
    fn discussion_with_reactions(reactions: perch_core::Reactions) -> perch_core::Discussion {
        perch_core::Discussion {
            remote_id: Some(perch_core::RemoteId::new("PR_7")),
            handle: Some(perch_core::RemoteHandle::new("PR_7")),
            comments: vec![perch_core::IssueComment {
                id: 1,
                remote_id: Some(perch_core::RemoteId::new("IC_1")),
                handle: Some(perch_core::RemoteHandle::new("IC_1")),
                user: "chris".into(),
                user_avatar_url: String::new(),
                body: "q".into(),
                created_at: "2026-09-15T09:14:00Z".parse().unwrap(),
                updated_at: None,
                html_url: String::new(),
                reactions,
                viewer_can_delete: false,
                viewer_can_update: false,
            }],
            ..Default::default()
        }
    }

    /// Somebody else's reaction, `count` of them, none the reader's.
    fn theirs(kind: perch_core::ReactionKind, count: u32) -> perch_core::Reactions {
        perch_core::Reactions {
            groups: vec![perch_core::ReactionGroup {
                kind,
                count,
                viewer_reacted: false,
                reactors: vec![],
            }],
        }
    }

    #[test]
    fn a_reaction_is_toggled_where_it_is_shown_and_github_settles_or_reverts_it() {
        use perch_core::{ReactionKind, Reactions};
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");
        app.apply_with_review(
            Event::DiscussionReady {
                item_id: "wt".into(),
                discussion: Arc::new(discussion_with_reactions(theirs(ReactionKind::Heart, 1))),
                fetched_at: None,
            },
            review,
        );
        // Landed by node id: the comment's, and the description's, empty.
        assert_eq!(review.reactions_of("IC_1").count(ReactionKind::Heart), 1);
        assert!(review.reactions_of("PR_7").is_empty());

        // The pill toggles before GitHub is asked, and asks to add.
        assert_eq!(
            review.toggle_reaction("IC_1", ReactionKind::Heart),
            Some(true)
        );
        assert_eq!(review.reactions_of("IC_1").count(ReactionKind::Heart), 2);
        assert!(review
            .reactions_of("IC_1")
            .viewer_reacted(ReactionKind::Heart));
        assert!(review.is_reacting("IC_1", ReactionKind::Heart));
        // A second click on the same pill waits for the answer; another
        // pill does not.
        assert_eq!(review.toggle_reaction("IC_1", ReactionKind::Heart), None);
        assert_eq!(
            review.toggle_reaction("IC_1", ReactionKind::Eyes),
            Some(true)
        );
        assert_eq!(
            review.toggle_reaction("", ReactionKind::Eyes),
            None,
            "no id, nothing to ask"
        );

        // A read that lands meanwhile, with the older counts, does not
        // put them over the toggle; the description's it may set.
        let mut read = discussion_with_reactions(theirs(ReactionKind::Heart, 1));
        read.reactions = theirs(ReactionKind::Rocket, 1);
        app.apply_with_review(
            Event::DiscussionReady {
                item_id: "wt".into(),
                discussion: Arc::new(read),
                fetched_at: None,
            },
            review,
        );
        assert_eq!(review.reactions_of("IC_1").count(ReactionKind::Heart), 2);
        assert_eq!(review.reactions_of("IC_1").count(ReactionKind::Eyes), 1);
        assert_eq!(review.reactions_of("PR_7").count(ReactionKind::Rocket), 1);

        // GitHub's answer is what is shown from then on.
        let mut settled = theirs(ReactionKind::Heart, 2);
        settled.toggle(ReactionKind::Heart, true);
        settled.toggle(ReactionKind::Eyes, true);
        app.apply_with_review(
            Event::ReactionsUpdated {
                item_id: "wt".into(),
                target: perch_core::RemoteId::new("IC_1"),
                kind: ReactionKind::Heart,
                reactions: settled.clone(),
            },
            review,
        );
        assert!(!review.is_reacting("IC_1", ReactionKind::Heart));
        assert!(
            review.is_reacting("IC_1", ReactionKind::Eyes),
            "the other ask is still out"
        );
        assert_eq!(review.reactions_of("IC_1"), settled);

        // A refusal puts the pill back as it was before the click.
        app.apply_with_review(
            Event::ReactionFailed {
                item_id: "wt".into(),
                target: perch_core::RemoteId::new("IC_1"),
                kind: ReactionKind::Eyes,
                add: true,
            },
            review,
        );
        assert!(!review.is_reacting("IC_1", ReactionKind::Eyes));
        assert_eq!(review.reactions_of("IC_1").count(ReactionKind::Eyes), 0);
        assert_eq!(review.reactions_of("IC_1").count(ReactionKind::Heart), 3);

        // Another item's answer is not this one's.
        app.apply_with_review(
            Event::ReactionsUpdated {
                item_id: "other".into(),
                target: perch_core::RemoteId::new("IC_1"),
                kind: ReactionKind::Heart,
                reactions: Reactions::default(),
            },
            review,
        );
        assert_eq!(review.reactions_of("IC_1").count(ReactionKind::Heart), 3);

        // Leaving the item forgets them, in flight or not.
        review.close();
        assert!(review.reactions_of("IC_1").is_empty());
        assert!(!review.is_reacting("IC_1", ReactionKind::Heart));
    }

    /// One of GitHub's threads on the item, `resolved` or not, which the
    /// reader may resolve.
    fn github_thread(resolved: bool) -> perch_core::CommentThread {
        perch_core::CommentThread {
            id: "gh-31".into(),
            worktree_id: "wt".into(),
            origin: perch_core::ThreadOrigin::Remote,
            remote: Some(perch_core::RemoteThread {
                id: perch_core::RemoteId::new("gh:rc:31"),
                root_comment_id: perch_core::RemoteId::new("gh:rc:31"),
                reply_handle: Some(perch_core::RemoteHandle::new("PRRT_31")),
                remote_state: Some(perch_core::ThreadRemoteState {
                    resolve_handle: Some(perch_core::RemoteHandle::new("PRRT_31")),
                    outdated: false,
                    resolved,
                    can_resolve: true,
                }),
            }),
            anchor: None,
            outdated: false,
            resolved,
            can_resolve: true,
            created_at: "2026-09-19T12:00:00Z".parse().unwrap(),
            messages: Vec::new(),
        }
    }

    #[test]
    fn a_resolve_shows_before_github_answers_and_the_threads_say_after() {
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");
        let threads = |resolved: bool| Event::CommentThreads {
            item_id: "wt".into(),
            threads: vec![github_thread(resolved)],
            review_group_id: None,
            review_request_id: None,
            test_threads: Default::default(),
        };
        app.apply_with_review(threads(false), review);
        assert!(!review.is_resolved("gh-31"));

        // Shown resolved before GitHub is asked, and asked once.
        assert!(review.begin_resolve("gh-31", true));
        assert!(review.is_resolved("gh-31"));
        assert!(review.is_resolving("gh-31"));
        assert!(
            !review.begin_resolve("gh-31", false),
            "the first ask is unanswered"
        );
        // A thread list read before the answer does not undo it.
        app.apply_with_review(threads(false), review);
        assert!(review.is_resolved("gh-31"));

        // GitHub took it: the threads come first, then the settling.
        app.apply_with_review(threads(true), review);
        let settled = |item: &str| Event::ThreadResolveSettled {
            item_id: item.into(),
            thread_id: "gh-31".into(),
        };
        app.apply_with_review(settled("other"), review);
        assert!(
            review.is_resolving("gh-31"),
            "another item's answer is not this one's"
        );
        app.apply_with_review(settled("wt"), review);
        assert!(!review.is_resolving("gh-31"));
        assert!(review.is_resolved("gh-31"));

        // Refused: the threads never changed, and the thread is back as
        // they have it.
        assert!(review.begin_resolve("gh-31", false));
        assert!(!review.is_resolved("gh-31"));
        app.apply_with_review(settled("wt"), review);
        assert!(review.is_resolved("gh-31"));

        // Leaving the item forgets an ask in flight.
        assert!(review.begin_resolve("gh-31", false));
        review.close();
        assert!(!review.is_resolving("gh-31"));
    }

    /// Whether the issue may be closed, and the closed issue, land on the
    /// view showing that issue and no other.
    #[test]
    fn an_issues_closability_and_its_closed_self_land_only_on_that_issue() {
        let app = AppState::new();
        let review = review_of("wt");
        let issue = |state: &str| perch_core::Issue {
            viewer_can_update: false,
            number: 42,
            remote_id: None,
            handle: None,
            title: "Fence the manifest".into(),
            body: String::new(),
            reactions: Default::default(),
            state: state.into(),
            state_reason: None,
            author_login: "a".into(),
            author_avatar_url: String::new(),
            labels: vec![],
            assignees: vec![],
            comments: 0,
            created_at: None,
            updated_at: "2026-09-18T10:00:00Z".parse().unwrap(),
            repo: "slatedb/slatedb".parse().unwrap(),
            html_url: None,
        };
        review.issue.set(Some(Arc::new(issue("open"))));
        let closable = |item_id: &str, number: u64| Event::IssueClosable {
            item_id: item_id.into(),
            repo: "slatedb/slatedb".parse().unwrap(),
            number,
            rights: perch_core::IssueRights {
                close: true,
                reopen: false,
            },
        };
        app.apply_with_review(closable("other", 42), review);
        app.apply_with_review(closable("wt", 43), review);
        assert_eq!(review.issue_closable.get(), None);
        app.apply_with_review(closable("wt", 42), review);
        assert_eq!(review.issue_closable.get(), Some(true));
        assert_eq!(review.issue_reopenable.get(), Some(false));

        let item = review.item.get_untracked().unwrap();
        app.apply_with_review(
            Event::IssueUpdated {
                item_id: "wt".into(),
                item,
                issue: Arc::new(issue("closed")),
            },
            review,
        );
        assert!(!review.issue.get().unwrap().is_open());
    }

    #[test]
    fn an_issue_lands_with_the_reactions_on_its_body_and_comments() {
        use perch_core::{ReactionKind, Reactions};
        let app = AppState::new();
        let review = review_of("wt");
        let thumbs = theirs(ReactionKind::ThumbsUp, 4);
        let issue = perch_core::Issue {
            viewer_can_update: false,
            number: 42,
            remote_id: Some(perch_core::RemoteId::new("test:body")),
            handle: Some(perch_core::RemoteHandle::new("I_42")),
            title: "Fence the manifest".into(),
            body: String::new(),
            reactions: thumbs.clone(),
            state: "open".into(),
            state_reason: None,
            author_login: "a".into(),
            author_avatar_url: String::new(),
            labels: vec![],
            assignees: vec![],
            comments: 1,
            created_at: None,
            updated_at: "2026-09-18T10:00:00Z".parse().unwrap(),
            repo: "slatedb/slatedb".parse().unwrap(),
            html_url: None,
        };
        let comments = discussion_with_reactions(thumbs.clone()).comments;
        let item = review.item.get_untracked().unwrap();
        app.expect_item_navigation("wt", 7);
        app.apply_with_review(
            Event::IssueReady {
                navigation_id: 7,
                scope_gen: 1,
                item,
                issue: Arc::new(issue),
                comments: Arc::new(comments),
                events: Arc::new(Vec::new()),
                offline: false,
                fetched_at: None,
            },
            review,
        );
        // The body is keyed by its `RemoteId`, never by its node.
        assert_eq!(review.reactions_of("test:body"), thumbs);
        assert!(review.reactions_of("I_42").is_empty());
        assert_eq!(review.reactions_of("IC_1"), thumbs);

        // Fetched again: the comments' and the body's, read together.
        let hooray = theirs(ReactionKind::Hooray, 1);
        app.apply_with_review(
            Event::IssueComments {
                item_id: "wt".into(),
                comments: Arc::new(discussion_with_reactions(hooray.clone()).comments),
                events: Arc::new(Vec::new()),
                body_reactions: Reactions::default(),
                fetched_at: None,
            },
            review,
        );
        assert_eq!(review.reactions_of("IC_1"), hooray);
        assert!(review.reactions_of("test:body").is_empty());
    }

    #[test]
    fn only_the_current_review_attempt_settles_and_survives_stale_discussion_reads() {
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");
        review.ready.set(true);
        review.review_open.set(true);
        review.submit_review_draft.set("The summary I wrote".into());
        review
            .submit_review_event
            .set(PullReviewEvent::RequestChanges);
        review
            .discussion
            .set(Some(Arc::new(perch_core::Discussion::default())));
        // Submission registration is synchronous in the UI; Started only
        // acknowledges the attempt already owning this surface.
        review.begin_submit_review(10);

        app.apply_with_review(
            Event::PullRequestReviewStarted {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                expected_head_sha: "head".into(),
                attempt_id: 10,
            },
            review,
        );
        assert_eq!(review.submit_review_pending.get(), Some(10));

        let accepted = Review {
            viewer_can_update: false,
            remote_id: None,
            handle: None,
            reactions: Default::default(),
            id: 99,
            user: "reviewer".into(),
            user_avatar_url: String::new(),
            body: "Please cover the failure path".into(),
            state: "CHANGES_REQUESTED".into(),
            submitted_at: Some("2026-09-20T18:00:00Z".parse().unwrap()),
            html_url: "https://github.com/slatedb/slatedb/pull/7#pullrequestreview-99".into(),
        };
        app.apply_with_review(
            Event::PullRequestReviewSubmitted {
                partial: None,
                summary_posted: false,
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                expected_head_sha: "head".into(),
                attempt_id: 9,
                review: Some(Arc::new(accepted.clone())),
                posted: 0,
                unmatched: Vec::new(),
                failed: Vec::new(),
                outside_diff: Vec::new(),
            },
            review,
        );
        assert_eq!(review.submit_review_pending.get(), Some(10));
        assert!(review.review_open.get());
        assert_eq!(
            review.discussion.get().unwrap().reviews,
            vec![accepted.clone()],
            "an accepted older review enters the timeline without settling the newer attempt"
        );

        app.apply_with_review(
            Event::PullRequestReviewSubmitted {
                partial: None,
                summary_posted: false,
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                expected_head_sha: "head".into(),
                attempt_id: 10,
                review: Some(Arc::new(accepted.clone())),
                posted: 0,
                unmatched: Vec::new(),
                failed: Vec::new(),
                outside_diff: Vec::new(),
            },
            review,
        );
        assert!(review.submit_review_pending.with(Option::is_none));
        assert!(!review.review_open.get());
        assert!(review.submit_review_draft.get().is_empty());
        assert_eq!(review.submit_review_event.get(), PullReviewEvent::Comment);

        // A GET that began before the POST must not temporarily erase the
        // review GitHub already accepted.
        app.apply_with_review(
            Event::DiscussionReady {
                item_id: "wt".into(),
                discussion: Arc::new(perch_core::Discussion::default()),
                fetched_at: None,
            },
            review,
        );
        let discussion = review.discussion.get().unwrap();
        assert_eq!(discussion.reviews, vec![accepted]);
    }

    #[test]
    fn a_review_whose_drafts_did_not_all_post_closes_the_form_and_warns() {
        // The popup times its messages out, which needs a root.
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");
        review.review_open.set(true);
        review.submit_review_draft.set("Some thoughts".into());
        review.submit_review_event.set(PullReviewEvent::Approve);
        review.begin_submit_review(5);

        let accepted = Review {
            viewer_can_update: false,
            remote_id: None,
            handle: None,
            reactions: Default::default(),
            id: 55,
            user: "reviewer".into(),
            user_avatar_url: String::new(),
            body: "Some thoughts".into(),
            state: "APPROVED".into(),
            submitted_at: Some("2026-09-20T18:00:00Z".parse().unwrap()),
            html_url: String::new(),
        };
        app.apply_with_review(
            Event::PullRequestReviewSubmitted {
                partial: None,
                summary_posted: false,
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                expected_head_sha: "head".into(),
                attempt_id: 5,
                review: Some(Arc::new(accepted.clone())),
                posted: 1,
                unmatched: vec!["d2".into()],
                failed: vec![("d3".into(), "GitHub returned 422: no".into())],
                outside_diff: vec!["d4".into()],
            },
            review,
        );
        assert!(review.submit_review_pending.with(Option::is_none));
        assert!(!review.review_open.get(), "the review is up");
        assert!(
            review.submit_review_draft.get().is_empty(),
            "the summary posted"
        );
        assert_eq!(review.submit_review_event.get(), PullReviewEvent::Comment);
        assert_eq!(review.submit_review_error.get(), None);
        assert_eq!(review.submit_review_outcome.get(), None);
        assert_eq!(
            app.notice().as_deref(),
            Some(
                "Posted the review and 1 comment. The forge accepts inline comments only on changed files, so 1 comment is still a draft. 1 comment did not \
                 post: GitHub returned 422: no. 1 comment could not be matched to the posted review and is still a draft."
            )
        );
        assert!(app.toasts.with(|toasts| toasts.iter().any(|toast| matches!(
            &toast.kind,
            ToastKind::Message {
                tone: Tone::Warning,
                ..
            }
        ))));
        assert_eq!(*review.submitted_reviews.get(), vec![accepted]);
    }

    #[test]
    fn partially_accepted_reviews_keep_the_unsent_verdict_and_summary() {
        for summary_posted in [false, true] {
            let _root = floem::headless::TestRoot::new();
            let app = AppState::new();
            let review = review_of_pull("wt", 7, "head");
            review.review_open.set(true);
            review.submit_review_draft.set("Needs tests".into());
            review
                .submit_review_event
                .set(PullReviewEvent::RequestChanges);
            review.begin_submit_review(8);
            app.apply_with_review(
                Event::PullRequestReviewSubmitted {
                    item_id: "wt".into(),
                    repo: "slatedb/slatedb".parse().unwrap(),
                    number: 7,
                    expected_head_sha: "head".into(),
                    attempt_id: 8,
                    posted: 1,
                    review: None,
                    unmatched: Vec::new(),
                    failed: Vec::new(),
                    outside_diff: Vec::new(),
                    partial: Some("The forge refused the verdict".into()),
                    summary_posted,
                },
                review,
            );
            assert!(review.review_open.get());
            assert_eq!(review.submit_review_pending.get(), None);
            assert_eq!(
                review.submit_review_event.get(),
                PullReviewEvent::RequestChanges
            );
            assert_eq!(
                review.submit_review_draft.get(),
                if summary_posted { "" } else { "Needs tests" }
            );
            assert_eq!(review.submit_review_summary_posted.get(), summary_posted);
            assert_eq!(
                review.submit_review_outcome.get().as_deref(),
                Some("The forge refused the verdict")
            );
        }
    }

    #[test]
    fn a_submission_with_no_review_settles_the_form_and_adds_no_review() {
        // The popup times its messages out, which needs a root.
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");
        review
            .discussion
            .set(Some(Arc::new(perch_core::Discussion::default())));
        review.review_open.set(true);
        review.begin_submit_review(6);

        app.apply_with_review(
            Event::PullRequestReviewSubmitted {
                partial: None,
                summary_posted: false,
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                expected_head_sha: "head".into(),
                attempt_id: 6,
                review: None,
                posted: 1,
                unmatched: Vec::new(),
                failed: Vec::new(),
                outside_diff: Vec::new(),
            },
            review,
        );
        assert!(review.submit_review_pending.with(Option::is_none));
        assert!(
            !review.review_open.get(),
            "the reply posted; nothing to say"
        );
        assert!(review.submitted_reviews.get().is_empty());
        assert!(review.discussion.get().unwrap().reviews.is_empty());

        // The form that sent it is gone: what did not post goes to the
        // popup instead.
        review.begin_submit_review(7);
        review.submit_review_pending.set(None);
        app.apply_with_review(
            Event::PullRequestReviewSubmitted {
                partial: None,
                summary_posted: false,
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                expected_head_sha: "head".into(),
                attempt_id: 7,
                review: None,
                posted: 0,
                unmatched: Vec::new(),
                failed: vec![("r1".into(), "offline".into())],
                outside_diff: Vec::new(),
            },
            review,
        );
        assert_eq!(review.submit_review_outcome.get(), None);
        assert_eq!(
            app.notice().as_deref(),
            Some("1 comment did not post: offline.")
        );
    }

    /// The answer to an issue comment lands on the composer that sent it:
    /// a refusal leaves the text with the reason, a comment that posted
    /// closes the composer. Another item's answer, and one to a send that
    /// is not the one in flight, are not this composer's.
    #[test]
    fn an_issue_comments_answer_settles_only_the_send_in_flight() {
        use crate::review::model::Destination;
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");
        let choice = (
            perch_agent::Backend::ClaudeCode,
            "sonnet".to_string(),
            perch_agent::Effort::Medium,
        );
        review.open_composer(None, None, "Looks good".into(), choice);
        review.set_destination(Destination::GitHub);
        review.start_posting(3, "Looks good".into());
        let posted =
            |item_id: &str, token: u64, result: Result<(), String>| Event::IssueCommentPosted {
                item_id: item_id.into(),
                token,
                result: result.map(|()| {
                    Arc::new(perch_core::IssueComment {
                        id: 910,
                        remote_id: Some(perch_core::RemoteId::new("IC_910")),
                        handle: Some(perch_core::RemoteHandle::new("IC_910")),
                        user: "reader".into(),
                        user_avatar_url: String::new(),
                        body: "Looks good".into(),
                        created_at: "2026-09-21T18:00:00Z".parse().unwrap(),
                        updated_at: None,
                        html_url: String::new(),
                        reactions: Default::default(),
                        viewer_can_delete: false,
                        viewer_can_update: false,
                    })
                }),
            };

        app.apply_with_review(posted("other", 3, Err("no".into())), review);
        assert!(review.posting.get().is_some(), "another item's answer");
        app.apply_with_review(posted("wt", 2, Err("no".into())), review);
        assert!(review.posting.get().is_some(), "an older send's answer");

        app.apply_with_review(posted("wt", 3, Err("GitHub said no".into())), review);
        assert!(review.posting.get().is_none());
        assert!(review.composer.get().is_some(), "the text stays");
        assert_eq!(review.composer_draft.get(), "Looks good");
        assert_eq!(
            review.composer_error.get().as_deref(),
            Some("GitHub said no")
        );

        review.start_posting(4, "Looks good".into());
        assert!(review.composer_error.get().is_none());
        app.apply_with_review(posted("wt", 4, Ok(())), review);
        assert!(review.posting.get().is_none());
        assert!(
            review.composer.get().is_none(),
            "posted, the composer closes"
        );
    }

    #[test]
    fn review_submission_failure_keeps_the_draft_and_selected_outcome() {
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");
        review.review_open.set(true);
        review.submit_review_draft.set("Needs a test".into());
        review
            .submit_review_event
            .set(PullReviewEvent::RequestChanges);
        review.begin_submit_review(4);

        app.apply_with_review(
            Event::PullRequestReviewFailed {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                expected_head_sha: "head".into(),
                attempt_id: 4,
                message: "GitHub refused the review".into(),
            },
            review,
        );

        assert!(review.submit_review_pending.with(Option::is_none));
        assert!(review.review_open.get());
        assert_eq!(review.submit_review_draft.get(), "Needs a test");
        assert_eq!(
            review.submit_review_event.get(),
            PullReviewEvent::RequestChanges
        );
        assert_eq!(
            review.submit_review_error.get().as_deref(),
            Some("GitHub refused the review")
        );
    }

    #[test]
    fn returning_to_an_item_accepts_its_inflight_review_without_dropping_a_new_draft() {
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");
        review.ready.set(true);
        review.review_open.set(true);
        review.submit_review_draft.set("Original submission".into());
        review.begin_submit_review(12);

        // Leave after sending, then reopen the same pull request while the
        // backend still owns the item-scoped mutation.
        let item = review.item.get_untracked();
        let pull_request = review.pull_request.get_untracked();
        review.begin("Reopening pull request");
        review.item.set(item);
        review.pull_request.set(pull_request);
        review.ready.set(true);
        review.review_open.set(true);
        review.submit_review_draft.set("A second thought".into());
        review
            .discussion
            .set(Some(Arc::new(perch_core::Discussion::default())));

        // The delayed acknowledgement belongs to the surface that navigation
        // reset. It must not claim the new draft.
        app.apply_with_review(
            Event::PullRequestReviewStarted {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                expected_head_sha: "head".into(),
                attempt_id: 12,
            },
            review,
        );
        assert!(review.submit_review_pending.with(Option::is_none));
        assert!(review.review_open.get());
        assert_eq!(review.submit_review_draft.get(), "A second thought");

        // The durable result is still relevant to this pull request and
        // enters its timeline without settling the new surface.
        app.apply_with_review(
            Event::PullRequestReviewSubmitted {
                partial: None,
                summary_posted: false,
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                expected_head_sha: "head".into(),
                attempt_id: 12,
                review: Some(Arc::new(Review {
                    viewer_can_update: false,
                    remote_id: None,
                    handle: None,
                    reactions: Default::default(),
                    id: 101,
                    user: "reviewer".into(),
                    user_avatar_url: String::new(),
                    body: "Approved before navigation".into(),
                    state: "APPROVED".into(),
                    submitted_at: Some("2026-09-20T18:05:00Z".parse().unwrap()),
                    html_url: "https://github.com/slatedb/slatedb/pull/7#pullrequestreview-101"
                        .into(),
                })),
                posted: 0,
                unmatched: Vec::new(),
                failed: Vec::new(),
                outside_diff: Vec::new(),
            },
            review,
        );

        assert!(review.review_open.get());
        assert_eq!(review.submit_review_draft.get(), "A second thought");
        assert_eq!(
            review.discussion.get().unwrap().reviews[0].id,
            101,
            "the successful original attempt still enters the timeline"
        );
    }

    #[test]
    fn stale_submit_review_failure_after_navigation_does_not_pollute_fresh_form() {
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");
        review.ready.set(true);
        review.review_open.set(true);
        review.begin_submit_review(12);

        // Navigate away and return: submit_review_pending is now None.
        let item = review.item.get_untracked();
        let pull_request = review.pull_request.get_untracked();
        review.begin("Reopening");
        review.item.set(item);
        review.pull_request.set(pull_request);
        review.ready.set(true);
        review.review_open.set(true);
        assert!(review.submit_review_pending.with(Option::is_none));

        app.apply_with_review(
            Event::PullRequestReviewFailed {
                item_id: "wt".into(),
                repo: "slatedb/slatedb".parse().unwrap(),
                number: 7,
                expected_head_sha: "head".into(),
                attempt_id: 12,
                message: "Stale error".into(),
            },
            review,
        );
        assert_eq!(review.submit_review_error.get(), None);
    }

    #[test]
    fn stale_lsp_document_symbols_cannot_overwrite_matching_loaded_file_outline() {
        let app = AppState::new();
        let review = review_of_pull("wt", 7, "head");
        let file = Arc::new(crate::backend::build_loaded_file(
            "src/lib.rs".into(),
            "fn current() {\n    let x = 1;\n}\n".into(),
            String::new(),
            Some(perch_git::ChangeStatus::Added),
            false,
            perch_git::Scope::Branch,
            String::new(),
        ));
        let good_hash = crate::review::sticky::file_lines_hash(&file);
        review.files.update(|f| {
            f.insert("src/lib.rs".into(), file);
        });
        let good_outline = Arc::new(crate::review::model::Outline {
            lines: good_hash,
            blocks: vec![(0, 2)],
            symbols: vec![],
        });
        let stale_outline = Arc::new(crate::review::model::Outline {
            lines: good_hash.wrapping_add(1),
            blocks: vec![(0, 9)],
            symbols: vec![],
        });

        // Stale outline arriving before good outline is rejected.
        app.apply_with_review(
            Event::LspDocumentSymbols {
                path: "src/lib.rs".into(),
                outline: stale_outline.clone(),
            },
            review,
        );
        assert!(review.symbols.with(|s| !s.contains_key("src/lib.rs")));

        // Matching outline is accepted.
        app.apply_with_review(
            Event::LspDocumentSymbols {
                path: "src/lib.rs".into(),
                outline: good_outline.clone(),
            },
            review,
        );
        assert_eq!(
            review.symbols.with(|s| s.get("src/lib.rs").cloned()),
            Some(good_outline.clone())
        );

        // Stale outline arriving afterwards cannot overwrite the matching one.
        app.apply_with_review(
            Event::LspDocumentSymbols {
                path: "src/lib.rs".into(),
                outline: stale_outline,
            },
            review,
        );
        assert_eq!(
            review.symbols.with(|s| s.get("src/lib.rs").cloned()),
            Some(good_outline)
        );
    }

    #[test]
    fn only_the_selected_historical_snapshot_can_replace_the_open_diff() {
        let app = AppState::new();
        let review = review_of("wt");
        review
            .historical_review
            .set(Some(historical_summary("selected")));
        review.historical_review_request.set(Some(7));
        app.expect_item_navigation("wt", 7);
        review
            .changed_files
            .set(Arc::new(vec![perch_git::ChangedFile {
                path: "src/current.rs".into(),
                old_path: None,
                status: perch_git::ChangeStatus::Modified,
                additions: 1,
                deletions: 0,
                binary: false,
                head_blob: Some("current".into()),
            }]));

        let event = |item_id: &str, group_id: &str, request_id: u64, path: &str| {
            Event::HistoricalReviewReady {
                item_id: item_id.into(),
                group_id: group_id.into(),
                request_id,
                scope_gen: request_id,
                files: Arc::new(vec![perch_git::ChangedFile {
                    path: path.into(),
                    old_path: None,
                    status: perch_git::ChangeStatus::Added,
                    additions: 2,
                    deletions: 0,
                    binary: false,
                    head_blob: Some("historical".into()),
                }]),
                tree: Arc::new(vec![perch_git::TreeEntry::new(path, false)]),
                findings: Arc::new(Vec::new()),
            }
        };

        app.apply_with_review(event("wt", "stale", 7, "src/stale.rs"), review);
        app.apply_with_review(event("wt", "selected", 6, "src/repeated.rs"), review);
        app.apply_with_review(event("other", "selected", 7, "src/other.rs"), review);
        assert_eq!(review.changed_files.get()[0].path, "src/current.rs");
        assert_eq!(review.confirmed_checkout(), None);

        app.apply_with_review(event("wt", "selected", 7, "src/historical.rs"), review);
        assert_eq!(review.scope_gen.get(), Some(7));
        assert_eq!(review.confirmed_checkout(), Some(7));
        assert_eq!(review.changed_files.get()[0].path, "src/historical.rs");
        assert_eq!(review.tree.get()[0].path, "src/historical.rs");
        assert_eq!(review.tab.get(), crate::review::model::ItemTab::Code);
        assert!(review.historical_findings.with(Option::is_some));
        assert_eq!(
            review
                .historical_review
                .get()
                .as_ref()
                .map(|summary| summary.group.id.as_str()),
            Some("selected")
        );
    }

    /// A finding settled while a past review is up leaves that review
    /// showing it, since the past review shows every finding it had; on
    /// the live item the same news hides its thread.
    #[test]
    fn a_finding_settled_under_a_past_review_stays_in_it() {
        let app = AppState::new();
        let review = review_of("wt");
        let at: jiff::Timestamp = "2026-09-18T09:59:00Z".parse().unwrap();
        let dismissed = crate::review::model::ReviewFindingSummary {
            finding: perch_core::Finding {
                id: "f-1".into(),
                item_id: "wt".into(),
                stable_key: "lock".into(),
                thread_id: "finding-1".into(),
                created_group_id: None,
                disposition: perch_core::FindingDisposition::Dismissed,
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
        };
        let update = || Event::ReviewFindingUpdated {
            item_id: "wt".into(),
            summary: Box::new(dismissed.clone()),
        };

        review
            .historical_review
            .set(Some(historical_summary("selected")));
        app.apply_with_review(update(), review);
        assert!(
            review.settled_findings.with(HashSet::is_empty),
            "the past review lost a finding"
        );

        review.historical_review.set(None);
        app.apply_with_review(update(), review);
        assert!(review
            .settled_findings
            .with(|hidden| hidden.contains("finding-1")));
    }

    #[test]
    fn a_failed_historical_load_rolls_back_only_its_optimistic_selection() {
        // The popup times its messages out, which needs a root.
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let review = review_of("wt");
        review
            .historical_review
            .set(Some(historical_summary("stable")));
        review.historical_review_request.set(Some(7));
        review.historical_findings.set(Some(Arc::new(Vec::new())));
        app.expect_item_navigation("wt", 7);
        review.checkout_navigation.set(Some(7));

        app.begin_historical_review(review, historical_summary("selected"), 8);
        app.begin_historical_review(review, historical_summary("latest"), 9);
        assert_eq!(review.confirmed_checkout(), None);

        app.apply_with_review(
            Event::HistoricalReviewFailed {
                item_id: "wt".into(),
                group_id: "selected".into(),
                request_id: 8,
                message: "stale failed".into(),
            },
            review,
        );
        assert_eq!(
            review
                .historical_review
                .get()
                .as_ref()
                .map(|summary| summary.group.id.as_str()),
            Some("latest")
        );

        app.apply_with_review(
            Event::HistoricalReviewFailed {
                item_id: "wt".into(),
                group_id: "latest".into(),
                request_id: 9,
                message: "retained source missing".into(),
            },
            review,
        );
        assert_eq!(
            review
                .historical_review
                .get()
                .as_ref()
                .map(|summary| summary.group.id.as_str()),
            Some("stable")
        );
        assert_eq!(review.historical_review_request.get(), Some(7));
        assert!(review.historical_findings.with(Option::is_some));
        assert_eq!(app.expected_navigation_id.get(), Some(7));
        assert_eq!(review.confirmed_checkout(), Some(7));
        assert_eq!(app.notice().as_deref(), Some("retained source missing"));
    }

    #[test]
    fn an_older_historical_load_cannot_replace_threads_or_files_before_the_latest_fails() {
        // The popup times its messages out, which needs a root.
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let review = review_of("wt");
        review
            .historical_review
            .set(Some(historical_summary("group-b")));
        review.historical_review_request.set(Some(22));
        app.expect_item_navigation("wt", 22);
        review
            .changed_files
            .set(Arc::new(vec![perch_git::ChangedFile {
                path: "src/current.rs".into(),
                old_path: None,
                status: perch_git::ChangeStatus::Modified,
                additions: 1,
                deletions: 0,
                binary: false,
                head_blob: Some("current".into()),
            }]));
        review.set_comment_threads(Arc::new(vec![perch_core::CommentThread {
            id: "current-thread".into(),
            worktree_id: "wt".into(),
            origin: perch_core::ThreadOrigin::Local,
            remote: None,
            anchor: None,
            outdated: false,
            resolved: false,
            can_resolve: false,
            created_at: "2026-09-19T12:00:00Z".parse().unwrap(),
            messages: Vec::new(),
        }]));

        // Request A finishes after B is selected. Both its projected threads
        // and its file payload carry A's request identity and remain inert.
        app.apply_with_review(
            Event::CommentThreads {
                item_id: "wt".into(),
                threads: Vec::new(),
                review_group_id: Some("group-a".into()),
                review_request_id: Some(21),
                test_threads: Default::default(),
            },
            review,
        );
        app.apply_with_review(
            Event::HistoricalReviewReady {
                item_id: "wt".into(),
                group_id: "group-a".into(),
                request_id: 21,
                scope_gen: 21,
                files: Arc::new(vec![perch_git::ChangedFile {
                    path: "src/group-a.rs".into(),
                    old_path: None,
                    status: perch_git::ChangeStatus::Added,
                    additions: 2,
                    deletions: 0,
                    binary: false,
                    head_blob: Some("a".into()),
                }]),
                tree: Arc::new(vec![perch_git::TreeEntry::new("src/group-a.rs", false)]),
                findings: Arc::new(Vec::new()),
            },
            review,
        );
        assert_eq!(review.comment_threads.get()[0].id, "current-thread");
        assert_eq!(review.changed_files.get()[0].path, "src/current.rs");

        app.apply_with_review(
            Event::HistoricalReviewFailed {
                item_id: "wt".into(),
                group_id: "group-b".into(),
                request_id: 22,
                message: "group B failed".into(),
            },
            review,
        );
        assert!(review.historical_review.with(Option::is_none));
        assert!(review.historical_review_request.with(Option::is_none));
        assert_eq!(review.comment_threads.get()[0].id, "current-thread");
        assert_eq!(review.changed_files.get()[0].path, "src/current.rs");
        assert_eq!(app.notice().as_deref(), Some("group B failed"));
    }

    /// A past review's threads leave out the ones that came after it, so
    /// they say nothing of whether a run on one of those is gone.
    #[test]
    fn a_past_reviews_threads_keep_the_runs_on_later_threads() {
        let app = AppState::new();
        let review = review_of("wt");
        app.update_agent_run(&perch_core::RunRecord {
            id: "run".into(),
            owner: perch_core::RunOwner::Discussion {
                item_id: "wt".into(),
                thread_id: "later-thread".into(),
                request_id: "request".into(),
            },
            status: perch_core::RunStatus::Running,
            queued_at: "2026-09-19T10:00:00Z".parse().unwrap(),
            ..perch_core::RunRecord::default()
        });
        let threads = |group: Option<&str>, request: Option<u64>| Event::CommentThreads {
            item_id: "wt".into(),
            threads: Vec::new(),
            review_group_id: group.map(str::to_string),
            review_request_id: request,
            test_threads: Default::default(),
        };

        review
            .historical_review
            .set(Some(historical_summary("group-a")));
        review.historical_review_request.set(Some(7));
        app.apply_with_review(threads(Some("group-a"), Some(7)), review);
        assert!(app.agent_run("run").is_some());

        // The live threads have every one, so the run's is gone.
        review.historical_review.set(None);
        review.historical_review_request.set(None);
        app.apply_with_review(threads(None, None), review);
        assert!(app.agent_run("run").is_none());
    }

    #[test]
    fn viewed_ready_carries_the_reveals_into_the_open_item() {
        let app = AppState::new();
        let review = review_of("wt");
        // A file with no blob has reveals the store never sees.
        review.reveal("untracked.rs", "", 0, 9);

        // Another item's answer, arriving late, lands nowhere.
        app.apply_with_review(viewed_ready("other", vec![(4, 23)]), review);
        assert!(review.viewed.get().is_empty());
        assert!(review.reveals_for("src/x.rs", "b1").is_empty());

        app.apply_with_review(viewed_ready("wt", vec![(4, 23), (40, 59)]), review);
        assert!(review
            .viewed
            .get()
            .contains(&("src/x.rs".into(), "b1".into())));
        assert_eq!(
            review
                .reveals_for("src/x.rs", "b1")
                .iter()
                .collect::<Vec<_>>(),
            vec![(4, 23), (40, 59)]
        );
        assert!(
            review.reveals_for("untracked.rs", "").overlaps(0, 9),
            "the store has no row to replace it with"
        );

        // Opened again with fewer rows in the store, the state follows.
        app.apply_with_review(viewed_ready("wt", vec![(40, 59)]), review);
        assert_eq!(
            review
                .reveals_for("src/x.rs", "b1")
                .iter()
                .collect::<Vec<_>>(),
            vec![(40, 59)]
        );
        app.apply_with_review(viewed_ready("wt", Vec::new()), review);
        assert!(review.reveals_for("src/x.rs", "b1").is_empty());
        assert!(
            review.reveals_for("untracked.rs", "").overlaps(0, 9),
            "still kept"
        );
    }

    #[test]
    fn a_writes_answer_carries_only_the_viewed_set_and_leaves_the_reveals_alone() {
        let app = AppState::new();
        let review = review_of("wt");
        // Down, applied as it was clicked.
        review.reveal("src/x.rs", "b1", 4, 23);

        // A viewed write's answer, read from the store before the reveal
        // reached it, does not undo it.
        app.apply_with_review(
            Event::ViewedReady {
                item_id: "wt".into(),
                viewed: Arc::new(
                    [("src/x.rs".to_string(), "b1".to_string())]
                        .into_iter()
                        .collect(),
                ),
                reveals: None,
            },
            review,
        );
        assert!(review
            .viewed
            .get()
            .contains(&("src/x.rs".into(), "b1".into())));
        assert_eq!(
            review
                .reveals_for("src/x.rs", "b1")
                .iter()
                .collect::<Vec<_>>(),
            vec![(4, 23)]
        );
    }

    #[test]
    fn a_notice_reaches_the_popup_and_gives_up_a_sent_questions_rows() {
        // The popup times its messages out, which needs a root.
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let review = review_of("wt");
        let file = crate::backend::build_loaded_file(
            "src/x.rs".into(),
            "a\nB\nc\n".into(),
            "a\nb\nc\n".into(),
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            String::new(),
        );
        review.files.update(|m| {
            m.insert("src/x.rs".into(), Arc::new(file));
        });
        review.active.set(Some("src/x.rs".into()));
        // Lines are picked on Code.
        review.show_tab(crate::review::model::ItemTab::Code);
        let anchor = perch_core::Anchor {
            path: "src/x.rs".into(),
            start_line: 3,
            line: 3,
            side: perch_core::Side::Right,
            commit_sha: "h".into(),
        };
        review.open_composer(
            None,
            Some(anchor.clone()),
            String::new(),
            (
                perch_agent::Backend::ClaudeCode,
                "sonnet".into(),
                perch_agent::Effort::Medium,
            ),
        );
        review.composer_sent();
        assert_eq!(review.sent_composer.get(), Some(anchor));

        // The send failed: the complaint shows, and the blank rows under
        // the lines go.
        app.apply_with_review(
            Event::Notice("Could not save the question: disk full".into()),
            review,
        );
        assert_eq!(
            app.notice().as_deref(),
            Some("Could not save the question: disk full")
        );
        assert!(review.sent_composer.get().is_none());
        assert!(review.cards_in("src/x.rs").is_empty());
    }

    #[test]
    fn simultaneous_agent_completions_wait_their_turn() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        app.show_agent_completion("first".into());
        app.show_agent_completion("second".into());

        let first = app.current_toast().unwrap();
        assert_eq!(first.kind, ToastKind::AgentRun("first".into()));
        app.dismiss_toast(first.token);
        assert_eq!(
            app.current_toast().map(|toast| toast.kind),
            Some(ToastKind::AgentRun("second".into()))
        );
    }

    #[test]
    fn a_message_replaces_the_one_before_and_an_empty_one_takes_it_down() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        app.show_agent_completion("run".into());
        app.apply(Event::Notice("first".into()));
        app.apply(Event::Notice("second".into()));
        assert_eq!(app.toasts.with(VecDeque::len), 2, "the run and one message");
        assert_eq!(app.notice().as_deref(), Some("second"));

        app.apply(Event::Notice(String::new()));
        assert_eq!(app.notice(), None);
        assert_eq!(
            app.current_toast().map(|toast| toast.kind),
            Some(ToastKind::AgentRun("run".into()))
        );
    }

    /// A merge that went through is news, not a complaint.
    #[test]
    fn a_done_line_is_a_success_not_an_error() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        app.apply(Event::Done("Merged a/b#1 (squash)".into()));
        assert_eq!(
            app.current_toast().map(|toast| toast.kind),
            Some(ToastKind::Message {
                text: "Merged a/b#1 (squash)".into(),
                tone: Tone::Success,
                open: None,
                mute_key: None,
            })
        );
    }

    #[test]
    fn a_poll_error_pops_up_once_and_not_again_while_it_lasts() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let error = Status::Error {
            message: "GitHub is down".into(),
        };
        app.apply(Event::Status(error.clone()));
        assert_eq!(app.notice().as_deref(), Some("GitHub is down"));
        app.dismiss_toast(app.current_toast().unwrap().token);
        app.apply(Event::Status(Status::Refreshing));
        app.apply(Event::Status(error));
        assert_eq!(app.notice(), None, "the same error, still going");
    }

    /// Closing a window or switching its environment disposes its signals
    /// while the app's eight-second toast timer is still in flight.
    #[test]
    fn toast_timers_after_scope_disposal_do_nothing() {
        let _root = floem::headless::TestRoot::new();
        let live = AppState::new();
        live.apply(Event::Notice("first".into()));
        let live_token = live.current_toast().unwrap().token;
        live.expire_toast(live_token);
        assert!(live.current_toast().is_none());

        let scope = floem::reactive::Scope::new();
        let (disposed, token) = scope.enter(|| {
            let app = AppState::new();
            app.apply(Event::Notice("gone with the window".into()));
            let toast = app.current_toast().unwrap();
            let token = toast.token;
            app.toast_leaving.set(Some(toast));
            (app, token)
        });
        scope.dispose();

        disposed.expire_toast(token);
        disposed.clear_faded_toast(token);
    }

    /// A New Window built after the window it copies has closed starts
    /// from scratch instead.
    #[test]
    fn a_state_is_not_live_once_its_scope_is_disposed() {
        let scope = floem::reactive::Scope::new();
        let app = scope.enter(AppState::new);
        assert!(app.is_live());
        scope.dispose();
        assert!(!app.is_live());
    }

    /// A new window starts with what the backend sends only when it
    /// changes: the Done and Snoozed lists, the participants, and whether
    /// the repos have been heard.
    #[test]
    fn a_new_window_is_seeded_with_marked_notifications_and_participants() {
        let data = AppState::new();
        data.apply(Event::Repos(Vec::new()));
        data.apply(Event::Notifications(Vec::new()));
        data.done_notifications
            .set(vec![notification("done", false)]);
        data.snoozed_notifications
            .set(vec![notification("snoozed", false)]);
        data.participants.set(HashMap::from([(
            (
                "slatedb/slatedb".parse().unwrap(),
                perch_core::ItemKind::Issue,
                7,
            ),
            vec![perch_core::Participant {
                login: "u".into(),
                avatar_url: "https://example.com/u.png".into(),
            }],
        )]));

        let window = AppState::new();
        window.seed_from(&data, &data);
        assert!(window.repos_known.get());
        assert!(window.notifications_known.get());
        assert_eq!(window.done_notifications.get()[0].id, "done");
        assert_eq!(window.snoozed_notifications.get()[0].id, "snoozed");
        assert_eq!(window.participants.get().len(), 1);
    }

    #[test]
    fn a_summary_refresh_keeps_already_hydrated_detail() {
        let app = AppState::new();
        let run = perch_core::RunRecord {
            id: "run".into(),
            status: perch_core::RunStatus::Completed,
            terminal_reason: Some(perch_core::TerminalReason::Completed),
            queued_at: "2026-09-19T10:00:00Z".parse().unwrap(),
            ended_at: Some("2026-09-19T10:00:01Z".parse().unwrap()),
            final_result: Some("hydrated answer".into()),
            final_result_truncated: true,
            steps: vec![perch_core::RunStep {
                summary: "Read src/lib.rs".into(),
                ok: true,
                note: false,
                pending: false,
                user: false,
            }],
            last_event_sequence: 3,
            ..perch_core::RunRecord::default()
        };
        app.update_agent_run(&run);

        app.merge_agent_runs([perch_core::RunSummary::from(&run)]);

        let retained = app.agent_run("run").unwrap();
        assert_eq!(retained.response, "hydrated answer");
        assert!(retained.response_truncated);
        assert_eq!(retained.steps.len(), 1);
    }

    #[test]
    fn an_update_says_it_is_ready_once_and_its_failure_each_time() {
        use crate::update::UpdateStatus;
        let message = |app: &AppState| match app.current_toast().map(|t| t.kind) {
            Some(ToastKind::Message { text, .. }) => Some(text),
            _ => None,
        };
        let ready = || {
            Event::Update(UpdateStatus::Ready {
                version: "0.2.0".into(),
            })
        };
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();

        app.apply(ready());
        let said = message(&app).unwrap();
        assert!(said.contains("Perch 0.2.0 is ready"), "{said}");
        app.dismiss_toast(app.current_toast().unwrap().token);

        // The next look finds the same release: the footer still offers
        // it, and nothing new is said.
        app.apply(ready());
        assert_eq!(message(&app), None);
        assert_eq!(
            app.update.get(),
            UpdateStatus::Ready {
                version: "0.2.0".into()
            }
        );

        app.apply(Event::Update(UpdateStatus::Failed {
            version: "0.2.0".into(),
            error: "couldn't move /Applications/Perch.app aside".into(),
        }));
        assert_eq!(
            message(&app).as_deref(),
            Some("couldn't move /Applications/Perch.app aside")
        );
    }

    #[test]
    fn a_look_asked_for_always_says_what_it_found() {
        use crate::update::{Checked, UpdateStatus};
        let message = |app: &AppState| match app.current_toast().map(|t| t.kind) {
            Some(ToastKind::Message { text, .. }) => Some(text),
            _ => None,
        };
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();

        app.apply(Event::UpdateChecked(Checked::Current));
        let said = message(&app).unwrap();
        assert!(said.ends_with("is the latest version."), "{said}");

        // Ready is said even when the footer already offers it, and the
        // broadcast that follows adds nothing.
        let ready = UpdateStatus::Ready {
            version: "0.2.0".into(),
        };
        app.apply(Event::Update(ready.clone()));
        app.dismiss_toast(app.current_toast().unwrap().token);
        app.apply(Event::UpdateChecked(Checked::Ready {
            version: "0.2.0".into(),
        }));
        assert!(message(&app).unwrap().contains("Perch 0.2.0 is ready"));
        app.dismiss_toast(app.current_toast().unwrap().token);
        app.apply(Event::Update(ready.clone()));
        assert_eq!(message(&app), None);
        assert_eq!(app.update.get(), ready);

        app.apply(Event::UpdateChecked(Checked::Failed("no network".into())));
        assert_eq!(
            message(&app).as_deref(),
            Some("Couldn't check for updates: no network")
        );
    }

    #[test]
    fn a_slide_starts_fast_settles_and_ends_where_it_was_going() {
        assert_eq!(slide_at(0.0, 1.0, 0.0), 0.0);
        assert_eq!(slide_at(0.0, 1.0, 1.0), 1.0);
        assert_eq!(slide_at(1.0, 0.0, 1.0), 0.0);
        assert_eq!(slide_at(0.25, 1.0, 2.0), 1.0, "past its time");
        assert!(slide_at(0.0, 1.0, 0.5) > 0.5, "ahead of the clock");
        let steps: Vec<f64> = (0..=10)
            .map(|i| slide_at(1.0, 0.0, f64::from(i) / 10.0))
            .collect();
        assert!(steps.windows(2).all(|pair| pair[1] < pair[0]));
    }

    #[test]
    fn showing_the_drawer_under_test_moves_it_at_once() {
        let state = AppState::new();
        state.show_sidebar(false);
        assert!(!state.sidebar_open.get() && !state.sidebar_present());
        assert_eq!(state.sidebar_shown_width(), 0.0);
        state.toggle_sidebar();
        assert_eq!(state.sidebar_shown_width(), crate::theme::SIDEBAR_WIDTH);
    }

    #[test]
    fn asking_for_the_tree_under_test_moves_it_at_once() {
        let state = AppState::new();
        state.show_drawer(true);
        assert!(state.drawer_open.get() && state.drawer_slide.get().is_none());
        assert_eq!(state.drawer_slid(), 1.0);
        state.show_drawer(false);
        assert_eq!(state.drawer_slid(), 0.0);
    }

    #[test]
    fn comment_threads_test_classification_survives_page_restore_and_updates() {
        use std::collections::BTreeSet;

        let app = AppState::new();
        let review = ReviewState::new();
        app.begin_item_review(review, "Opening", "wt", 1);
        app.apply_with_review(review_ready("wt", 1), review);
        app.apply_with_review(
            Event::CommentThreads {
                item_id: "wt".into(),
                threads: vec![github_thread(false)],
                review_group_id: None,
                review_request_id: None,
                test_threads: BTreeSet::from(["gh-31".into()]),
            },
            review,
        );
        assert!(review.is_test_thread("gh-31"));
        assert!(!review.is_test_thread("other"));

        review.begin("Opening another");
        assert!(!review.is_test_thread("gh-31"));

        review.begin_item("wt", "Opening");
        assert!(
            review.is_test_thread("gh-31"),
            "kept page restores test-thread flags"
        );
    }

    #[test]
    fn agent_run_events_evicts_least_recently_used_and_preserves_open_and_pinned() {
        let app = AppState::new();
        let review = ReviewState::new();
        app.review.set(Some(review));
        let run = |id: &str| perch_core::RunRecord {
            id: id.into(),
            status: perch_core::RunStatus::Completed,
            ..Default::default()
        };

        // Open in reverse lexicographic order so sorting by ID would evict the
        // wrong entry. True LRU must keep the 4 most recently inspected runs.
        for id in ["r5", "r4", "r3", "r2", "r1", "r0"] {
            app.set_agent_run_detail(&run(id), Vec::new(), false);
        }
        let mut kept: Vec<_> = app
            .agent_run_events
            .with_untracked(|a| a.keys().cloned().collect());
        kept.sort();
        assert_eq!(kept, vec!["r0", "r1", "r2", "r3"]);

        // Re-inspecting r3 promotes it to MRU; opening r6 then evicts r2.
        app.touch_agent_run_events("r3");
        app.set_agent_run_detail(&run("r6"), Vec::new(), false);
        let mut kept: Vec<_> = app
            .agent_run_events
            .with_untracked(|a| a.keys().cloned().collect());
        kept.sort();
        assert_eq!(kept, vec!["r0", "r1", "r3", "r6"]);

        // Pinning a mounted detail view (r3) and opening an agent output (r1)
        // both prevent eviction even when many other runs are loaded.
        app.pin_agent_run_events("r3");
        review
            .agent_panel
            .set(crate::review::model::AgentPanel::Run("r1".into()));
        for id in ["r7", "r8", "r9", "r10", "r11"] {
            app.set_agent_run_detail(&run(id), Vec::new(), false);
        }
        app.agent_run_events.with_untracked(|a| {
            assert!(a.contains_key("r3"), "pinned transcript must stay cached");
            assert!(
                a.contains_key("r1"),
                "open output transcript must stay cached"
            );
            assert!(a.contains_key("r11"), "most recent run must stay cached");
            assert!(
                !a.contains_key("r7"),
                "oldest unpinned run should be evicted"
            );
        });

        app.unpin_agent_run_events("r3");
    }

    #[test]
    fn stale_agent_run_update_does_not_overwrite_open_transcript_events() {
        let app = AppState::new();
        let review = ReviewState::new();
        app.review.set(Some(review));

        let completed = perch_core::RunRecord {
            id: "r-done".into(),
            status: perch_core::RunStatus::Completed,
            last_event_sequence: 5,
            ..Default::default()
        };
        app.set_agent_run_detail(
            &completed,
            vec![perch_core::comments::RunEventRecord {
                run_id: "r-done".into(),
                sequence: 5,
                event_id: "terminal".into(),
                occurred_at: Timestamp::UNIX_EPOCH,
                event: perch_core::RunEvent::Completed {
                    session_id: None,
                    result: String::new(),
                    cost_usd: None,
                    duration_ms: None,
                    usage: None,
                },
                truncated: false,
            }],
            false,
        );

        let stale = perch_core::RunRecord {
            id: "r-done".into(),
            status: perch_core::RunStatus::Running,
            last_event_sequence: 3,
            ..Default::default()
        };
        app.apply_with_review(
            Event::AgentRunUpdated {
                run: Box::new(stale),
            },
            review,
        );
        app.agent_run_events.with_untracked(|all| {
            let events = all.get("r-done").unwrap();
            assert_eq!(events.len(), 1);
            assert!(matches!(
                events[0].event,
                perch_core::RunEvent::Completed { .. }
            ));
        });
    }

    #[test]
    fn browse_evicts_least_recently_used_and_never_drops_active_query() {
        let app = AppState::new();
        let send = |q: &str| {
            app.apply(Event::BrowseResults {
                account_revision: app.browse_revision.get_untracked(),
                cursor: None,
                query: q.into(),
                page: 1,
                poll: false,
                result: Ok(Box::new(perch_forge::BrowsePage {
                    discovery_limited: false,
                    hits: Vec::new(),
                    next_cursor: None,
                })),
            });
        };

        // Reproduces random-eviction bug: filling 8 queries, touching q7, then
        // receiving another query must deterministically evict q0, never q7.
        for i in 0..8 {
            send(&format!("q{i}"));
        }
        send("q7");
        send("other-window");
        app.browse.with_untracked(|all| {
            assert_eq!(all.len(), 8);
            assert!(!all.contains_key("q0"), "oldest query should be evicted");
            assert!(all.contains_key("q7"), "most recent query must stay cached");
            assert!(all.contains_key("other-window"));
        });

        // An active query on screen must never be evicted even when many other
        // queries arrive (for example, from another window).
        app.repos.set(vec![DeclaredRepo {
            identity: "github.com/acme/perch".parse().unwrap(),
            name: "acme/perch".into(),
        }]);
        app.item_filters.update(|f| {
            f.tab = SidebarTab::Browse;
            f.browse.view = crate::items::BrowseView::All;
        });
        let active = app.browse_query().expect("active browse query");
        send(&active);
        for i in 0..12 {
            send(&format!("flood-{i}"));
        }
        app.browse.with_untracked(|all| {
            assert!(
                all.contains_key(&active),
                "visible browse query must never be evicted"
            );
            assert!(all.contains_key("flood-11"));
            assert!(!all.contains_key("flood-0"));
        });
    }

    #[test]
    fn drawer_view_resets_to_files_on_item_switch_and_survives_same_item_reconnect() {
        use crate::ui::drawer::DrawerView;

        let app = AppState::new();
        let review = ReviewState::new();
        app.review.set(Some(review));
        app.begin_item_review(review, "Opening", "wt-a", 1);
        app.apply_with_review(review_ready("wt-a", 1), review);
        app.drawer_view.set(DrawerView::Search);
        app.drawer_open.set(true);

        // Reconnecting to the same open item keeps active Find in Files.
        app.expect_item_navigation("wt-a", 2);
        app.apply_with_review(review_ready("wt-a", 2), review);
        assert_eq!(
            app.drawer_view.get(),
            DrawerView::Search,
            "reconnecting to the same item keeps Find in Files"
        );

        // Switching to another item returns the drawer view to Files.
        app.begin_item_review(review, "Opening", "wt-b", 3);
        assert_eq!(app.drawer_view.get(), DrawerView::Files);
        app.apply_with_review(review_ready("wt-b", 3), review);
        assert_eq!(app.drawer_view.get(), DrawerView::Files);

        // Even a direct cross-item Ready event resets Search back to Files.
        app.drawer_view.set(DrawerView::Search);
        app.expect_item_navigation("wt-c", 4);
        app.apply_with_review(review_ready("wt-c", 4), review);
        assert_eq!(app.drawer_view.get(), DrawerView::Files);
    }
}
