//! What the review view holds about a pull request and its files.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use floem::reactive::{RwSignal, SignalGet, SignalUpdate, SignalWith};
use floem::views::editor::core::cursor::Cursor;
use floem::views::editor::text::Document;
use perch_core::{
    Anchor, Checks, CommentPlace, CommentThread, Discussion, Issue, IssueComment, Item, PullEvent,
    PullEventKind, PullRequest, PullRequestOverview, PullReviewEvent, ReactionKind, Reactions,
    Review,
};
use perch_git::{
    ChangeStatus, ChangedFile, Commit, Dirt, DisplayBuffer, LineStatus, Row, Scope, TreeEntry,
};

pub use perch_engine::review::model::{
    is_outside_path, AgentChoice, AlternateReview, AlternateReviewKind, Call, Direction,
    Highlights, LoadedFile, Located, Origin, Outline, Picked, ReviewFindingSummary,
    ReviewGroupSummary, ReviewLaunchChoice, ReviewLaunchRequest, ReviewPreferenceChoice, Symbol,
};

use crate::review::code_refs::{CodeLink, Found, NameAsk, Named};
use crate::review::doc::{self, Card, CardId, Doc, Reveals};
use crate::review::timeline::count_of;

/// A key that moves through Conversation or the open file: Page Up and
/// Page Down by a page, Cmd-Up and Cmd-Down to the top and the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paging {
    Up,
    Down,
    Top,
    End,
}

/// What the item view shows: Conversation, or Code, the open file and
/// the tabs over it. The two are the switch in the bar; Conversation
/// cannot be closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ItemTab {
    #[default]
    Conversation,
    Code,
}

/// Which review threads to read on this item. Item-level discussion and
/// the drafts going out with a review are independent of this choice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CommentFilter {
    #[default]
    All,
    NonTest,
    Tests,
}

impl CommentFilter {
    pub fn matches(self, test: bool) -> bool {
        match self {
            Self::All => true,
            Self::NonTest => !test,
            Self::Tests => test,
        }
    }
}

/// Which tab the bar's Review popover shows on an open pull request: the
/// reader's own review for GitHub, or the agent review launcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewPopoverTab {
    #[default]
    YourReview,
    Agents,
}

/// Open pages live in their own signals. The drawer only tracks which
/// one to show, so background results cannot change the selected tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BottomTab {
    Agents,
    References,
    CallHierarchy,
}

impl BottomTab {
    pub const ALL: [Self; 3] = [Self::Agents, Self::References, Self::CallHierarchy];
}

/// One page at a time in the Agents tab. Reviews are keyed
/// by the group (or a provisional attempt), logs by the individual run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AgentPanel {
    #[default]
    Closed,
    List,
    Review(String),
    Run(String),
}

impl AgentPanel {
    pub fn is_open(&self) -> bool {
        !matches!(self, Self::Closed)
    }
}

/// Unsent text or verdict in the Review popover, kept per item while the
/// reader navigates away and comes back.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReviewDraft {
    body: String,
    event: PullReviewEvent,
}

/// An item's pane as it was left: which of Conversation and Code was
/// showing, the file tabs, the files shown whole, where the reader was on
/// each tab, and any unsent text in the composer or Review popover.
#[derive(Debug, Clone)]
pub struct Pane {
    tab: ItemTab,
    tabs: Vec<Tab>,
    active: Option<String>,
    whole: HashSet<String>,
    conversation_scroll: f64,
    conversation_unbuilt: usize,
    description_expanded: bool,
    composer: Option<(Composer, String)>,
    composer_close_reason: perch_core::IssueCloseReason,
    review_draft: Option<ReviewDraft>,
    file_places: HashMap<String, FilePlace>,
    code_seen: bool,
}

impl Default for Pane {
    fn default() -> Self {
        Self {
            tab: ItemTab::Conversation,
            tabs: Vec::new(),
            active: None,
            whole: HashSet::new(),
            conversation_scroll: 0.0,
            conversation_unbuilt: usize::MAX,
            description_expanded: false,
            composer: None,
            composer_close_reason: Default::default(),
            review_draft: None,
            file_places: HashMap::new(),
            code_seen: false,
        }
    }
}

/// How many items' pages are kept.
const KEPT_PAGES: usize = 8;

/// How many most-recent kept pages retain all loaded files (including closed
/// tabs); older kept pages trim `files` down to open tabs, active file, and
/// comment-anchored files.
const FULL_KEPT_PAGES: usize = 3;

/// An item as it was showing when it was left: what its open brought,
/// kept so that going back to it paints at once. The open that follows
/// reads everything again and lands over it. Its pane is `Pane`'s to
/// keep.
struct Page {
    phase: Phase,
    item: Arc<Item>,
    pull_request: Option<Arc<PullRequest>>,
    issue: Option<Arc<Issue>>,
    issue_comments: Arc<Vec<IssueComment>>,
    issue_events: Arc<Vec<perch_core::PullEvent>>,
    issue_closable: Option<bool>,
    issue_reopenable: Option<bool>,
    home: Option<Arc<crate::backend::HomeCode>>,
    fetched_at: Option<jiff::Timestamp>,
    stale_head: Option<String>,
    offline: bool,
    scope: Scope,
    scope_gen: Option<u64>,
    commits: Arc<Vec<Commit>>,
    dirty: Dirt,
    since_head: Option<String>,
    last_run: crate::backend::LastRun,
    discussion: Option<Arc<Discussion>>,
    reactions: HashMap<String, Reactions>,
    submitted_reviews: Arc<Vec<Review>>,
    checks: Option<Arc<Checks>>,
    pull_request_overview: Option<Arc<PullRequestOverview>>,
    viewed: Arc<std::collections::HashSet<(String, String)>>,
    reveals: HashMap<(String, String), Reveals>,
    changed_files: Arc<Vec<ChangedFile>>,
    tree: Arc<Vec<TreeEntry>>,
    changed_only: bool,
    expanded: std::collections::HashSet<String>,
    files: HashMap<String, Arc<LoadedFile>>,
    /// Paths that must stay cached once this page ages past `FULL_KEPT_PAGES`
    /// (`None` once already trimmed).
    essential_files: Option<HashSet<String>>,
    comment_threads: Arc<Vec<CommentThread>>,
    test_threads: Arc<std::collections::BTreeSet<String>>,
    symbols: HashMap<String, Arc<Outline>>,
    names: HashMap<String, Named>,
}

impl Page {
    fn trim_nonessential_files(&mut self) {
        if let Some(essential) = self.essential_files.take() {
            self.files.retain(|path, _| essential.contains(path));
        }
    }
}

/// Where the reader was in a file: the view's scroll, and the caret.
///
/// The scroll is held as a line and how far the view's top is from it, so
/// that the file shows the same code when its document is built again
/// with other rows above, a card grown or a fold opened, or in the other
/// layout. The line is the first one at or under the view's top, a
/// display line of the unified buffer, which the stacked document and a
/// split's head side both have rows for; the pixels are kept as well, for
/// a document that no longer shows the line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FilePlace {
    /// The first line at or under the top of the view, and how far the
    /// top is below that line's own top, in rows (multiples of
    /// `code_line_height`): negative when the line is under it, below a
    /// card or a divider. Stored in rows so a live code font size change
    /// puts the view back on the same line.
    pub anchor: Option<(usize, f64)>,
    /// The scroll offset, in pixels.
    pub x: f64,
    pub y: f64,
    /// The caret, as a display line and a byte column in it; `None` when
    /// it was on a row that is no line.
    pub caret: Option<(usize, usize)>,
    /// The selection's anchor end, as a display line and a byte column,
    /// when a range is selected rather than a collapsed caret.
    pub selection_start: Option<(usize, usize)>,
}

/// How Files draws a changed file: head with the removed lines spliced in,
/// or base and head side by side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Layout {
    #[default]
    Stacked,
    Split,
}

impl Layout {
    /// The word `meta` stores.
    pub fn name(self) -> &'static str {
        match self {
            Layout::Stacked => "stacked",
            Layout::Split => "split",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "stacked" => Some(Layout::Stacked),
            "split" => Some(Layout::Split),
            _ => None,
        }
    }

    /// Where the layout's columns are in `wrap_columns`.
    pub fn index(self) -> usize {
        match self {
            Layout::Stacked => 0,
            Layout::Split => 1,
        }
    }
}

/// What rust-analyzer said about a symbol, kept beside the symbol it
/// answers. `markdown` is empty from the ask until the answer lands, and
/// the tooltip draws it only while `symbol` is the pointer's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoverAnswer {
    pub symbol: Symbol,
    pub markdown: String,
    /// The request's token, which the answer is matched against.
    pub token: u64,
}

/// What a list of locations is a list of: the panel's heading and its
/// summary read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Locations {
    References,
    Implementations,
    Definitions,
}

impl Locations {
    pub fn label(self) -> &'static str {
        match self {
            Locations::References => "References",
            Locations::Implementations => "Implementations",
            Locations::Definitions => "Definitions",
        }
    }
}

/// The answer to a question with a list for an answer: what was asked
/// about and where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct References {
    pub kind: Locations,
    pub symbol: String,
    /// Every location, those outside the worktree among them.
    pub locations: Vec<Located>,
    /// True until the answer lands, so an empty answer can say so rather
    /// than look like one still on its way.
    pub pending: bool,
    /// The request's token. The answer is matched against this, not the
    /// shared counter, which every hover moves on.
    pub token: u64,
    /// The server's error, when it answered with one: that it is still
    /// loading, say. The panel says it beside "None found".
    pub failed: Option<String>,
    /// The symbol asked about, so an ask the server failed can be asked
    /// again once it is ready. `None` for a list that was not asked for
    /// as one: a goto's several answers.
    pub asked: Option<Symbol>,
}

/// One row of the call hierarchy panel's tree, which is flat with depths
/// the way the sidebar's lists are, so `dyn_stack` draws it.
#[derive(Debug, Clone, PartialEq)]
pub struct HierarchyRow {
    pub item: perch_lsp::lsp_types::CallHierarchyItem,
    pub depth: usize,
    /// The call sites: none for the root, whose place is its definition.
    pub site: Option<Located>,
    pub test_caller: bool,
    /// Which name the call's line emphasises: the callee's.
    pub emphasis: String,
    pub expanded: bool,
    /// The token of the ask for this row's children, while one is out.
    pub pending: Option<u64>,
    /// True when the same function is open above this row: a recursive
    /// call, which expands to nothing.
    pub repeats: bool,
    /// The server's error for the ask for this row's children, when it
    /// answered with one, until the row is asked again.
    pub failed: Option<String>,
}

impl HierarchyRow {
    /// Whether two items are the same function: the server's items carry
    /// no identity but where they are.
    fn same(
        a: &perch_lsp::lsp_types::CallHierarchyItem,
        b: &perch_lsp::lsp_types::CallHierarchyItem,
    ) -> bool {
        a.uri == b.uri && a.selection_range == b.selection_range && a.name == b.name
    }
}

/// The call hierarchy panel's content: a root function and the tree under
/// it, one way or the other.
#[derive(Debug, Clone, PartialEq)]
pub struct Hierarchy {
    pub root: perch_lsp::lsp_types::CallHierarchyItem,
    /// Where the root is, for its row.
    pub root_place: Located,
    pub direction: Direction,
    pub rows: Vec<HierarchyRow>,
}

impl Hierarchy {
    /// A fresh tree of the root alone, with its children on their way
    /// under `token`.
    pub fn new(
        root: perch_lsp::lsp_types::CallHierarchyItem,
        root_place: Located,
        direction: Direction,
        token: u64,
    ) -> Self {
        let rows = vec![HierarchyRow {
            item: root.clone(),
            depth: 0,
            site: None,
            test_caller: false,
            emphasis: root.name.clone(),
            expanded: false,
            pending: Some(token),
            repeats: false,
            failed: None,
        }];
        Self {
            root,
            root_place,
            direction,
            rows,
        }
    }

    /// The children asked for under `token` arrived: they go under the row
    /// that asked, one deeper, each marked when it repeats a function open
    /// above it. `None` when no row was waiting on the token.
    pub fn fill(&mut self, token: u64, calls: Vec<Call>) -> Option<usize> {
        let at = self.rows.iter().position(|r| r.pending == Some(token))?;
        let depth = self.rows[at].depth;
        let ancestors: Vec<perch_lsp::lsp_types::CallHierarchyItem> = self.ancestors(at);
        let parent_name = self.rows[at].item.name.clone();
        let direction = self.direction;
        let children: Vec<HierarchyRow> = calls
            .into_iter()
            .map(|call| {
                let repeats = ancestors.iter().any(|a| HierarchyRow::same(a, &call.item));
                // The call's line emphasises the callee: the function above
                // for a caller, the row's own for a callee.
                let emphasis = match direction {
                    Direction::Callers => parent_name.clone(),
                    Direction::Callees => call.item.name.clone(),
                };
                HierarchyRow {
                    item: call.item,
                    depth: depth + 1,
                    site: Some(call.site),
                    test_caller: call.test_caller,
                    emphasis,
                    expanded: false,
                    pending: None,
                    repeats,
                    failed: None,
                }
            })
            .collect();
        let row = &mut self.rows[at];
        row.pending = None;
        row.expanded = true;
        row.failed = None;
        let count = children.len();
        self.rows.splice(at + 1..at + 1, children);
        Some(count)
    }

    /// The ask for a row's children under `token` failed: the row is open
    /// with nothing under it, and says why. `None` when no row was
    /// waiting on the token.
    pub fn fail(&mut self, token: u64, error: String) -> Option<usize> {
        let at = self.rows.iter().position(|r| r.pending == Some(token))?;
        let row = &mut self.rows[at];
        row.pending = None;
        row.expanded = true;
        row.failed = Some(error);
        Some(at)
    }

    /// The row and every ancestor of it, root first.
    fn ancestors(&self, at: usize) -> Vec<perch_lsp::lsp_types::CallHierarchyItem> {
        let mut out = Vec::new();
        let mut depth = self.rows[at].depth;
        out.push(self.rows[at].item.clone());
        for row in self.rows[..at].iter().rev() {
            if row.depth < depth {
                out.push(row.item.clone());
                depth = row.depth;
            }
        }
        out.reverse();
        out
    }

    /// Fold a row: its subtree goes. Nothing for one that is not open.
    pub fn collapse(&mut self, at: usize) {
        let Some(row) = self.rows.get_mut(at) else {
            return;
        };
        if !row.expanded {
            return;
        }
        row.expanded = false;
        let depth = row.depth;
        let end = self.rows[at + 1..]
            .iter()
            .position(|r| r.depth <= depth)
            .map(|n| at + 1 + n)
            .unwrap_or(self.rows.len());
        self.rows.drain(at + 1..end);
    }

    /// Mark a row's children as asked for under `token`.
    pub fn expanding(&mut self, at: usize, token: u64) {
        if let Some(row) = self.rows.get_mut(at) {
            row.pending = Some(token);
        }
    }

    /// The same root, the other way: the tree starts again.
    pub fn turned(&self, direction: Direction, token: u64) -> Self {
        Self::new(self.root.clone(), self.root_place.clone(), direction, token)
    }
}

/// A call hierarchy asked for and not yet prepared: the panel opens when
/// the server names a function, and does not when it names nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HierarchyAsk {
    pub token: u64,
    pub symbol: String,
}

/// A goto in flight: a definition, a type definition or an implementation
/// asked for and not yet answered. One answer opens; several list under
/// `kind`; none says so in a notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GotoAsk {
    pub token: u64,
    pub symbol: String,
    pub kind: Locations,
    /// What was asked for, as the notice names it: "definition", "type
    /// definition", "implementations".
    pub noun: &'static str,
}

/// Somewhere the reader was, for Back and Forward: an item, and where on
/// it. The item is `None` for new work, which is over whatever item is
/// open, and for a review with no item, as in tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub item: Option<String>,
    pub spot: Spot,
}

/// Where on an item: Conversation, Code with no file open, or a head
/// line of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spot {
    Conversation,
    Code,
    Line {
        path: String,
        line: usize,
    },
    /// An item left while still loading: returning to it leaves whatever
    /// pane it opens with rather than forcing Conversation.
    Opening,
    /// The new-work view, over the main pane: Back from it goes to what
    /// it covers, and Forward opens it again.
    NewWork,
}

/// How many places Back remembers.
pub const HISTORY_CAP: usize = 50;

/// Where the reader came from and went, as VS Code's Back and Forward
/// keep it. Leaving a place pushes it onto `back` and clears `forward`;
/// Back pops one and pushes the current place onto `forward`, and Forward
/// the other way. The oldest of `back` goes when there are more than the
/// cap. A place that is where the reader already is goes by without a
/// step, so Back always moves.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct History {
    back: Vec<Place>,
    forward: Vec<Place>,
}

impl History {
    /// The reader is about to leave `from`.
    pub fn push(&mut self, from: Place) {
        // Leaving where the last move left is one place, not two.
        if self.back.last() != Some(&from) {
            self.back.push(from);
        }
        if self.back.len() > HISTORY_CAP {
            self.back.remove(0);
        }
        self.forward.clear();
    }

    /// The place before this one, with `current` kept for Forward. No
    /// current place, the empty pane, keeps nothing.
    pub fn back(&mut self, current: Option<Place>) -> Option<Place> {
        Self::step(&mut self.back, &mut self.forward, current)
    }

    /// The place after this one, with `current` kept for Back.
    pub fn forward(&mut self, current: Option<Place>) -> Option<Place> {
        Self::step(&mut self.forward, &mut self.back, current)
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    /// The places in one direction, nearest first, as the arrows list them.
    pub fn places<'a>(
        &'a self,
        back: bool,
        current: Option<&'a Place>,
    ) -> impl Iterator<Item = &'a Place> {
        let places = if back { &self.back } else { &self.forward };
        places.iter().rev().skip_while(move |p| Some(*p) == current)
    }

    /// Back from `current` with nothing before it, as from new work over
    /// the empty pane, which shuts it: `current` is kept for Forward.
    pub fn back_to_nothing(&mut self, current: Place) {
        if self.forward.last() != Some(&current) {
            self.forward.push(current);
        }
    }

    /// A step from nowhere, the empty pane: what was ahead is gone.
    pub fn clear_forward(&mut self) {
        self.forward.clear();
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    fn step(from: &mut Vec<Place>, to: &mut Vec<Place>, current: Option<Place>) -> Option<Place> {
        while from.last().is_some_and(|p| Some(p) == current.as_ref()) {
            from.pop();
        }
        let place = from.pop()?;
        if let Some(current) = current {
            if to.last() != Some(&current) {
                to.push(current);
            }
        }
        Some(place)
    }
}

/// What the review view has on screen. One signal, written once per
/// event after every field it depends on, so the view rebuilds when the
/// shape changes and not once per field that changes on the way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Preparing,
    Failed,
    /// A checkout and its files, with or without a pull request.
    Ready,
    /// An issue, which has no files.
    Issue,
}

/// How far along preparing a checkout is.
#[derive(Debug, Clone, PartialEq)]
pub enum Preparing {
    Idle,
    Working {
        message: String,
        percent: Option<u8>,
    },
    Failed {
        message: String,
    },
}

/// Where what is typed in the composer goes: to an agent, which runs
/// and answers, or to GitHub, where it waits as a draft until the review
/// is submitted.
#[derive(Debug, Clone, PartialEq)]
pub enum Destination {
    Agent {
        backend: perch_agent::Backend,
        model: String,
        effort: perch_agent::Effort,
    },
    GitHub,
}

impl Destination {
    pub fn agent(choice: AgentChoice) -> Self {
        let (backend, model, effort) = choice;
        Destination::Agent {
            backend,
            model,
            effort,
        }
    }

    /// The agent choice, when the destination is one.
    pub fn agent_choice(&self) -> Option<AgentChoice> {
        match self {
            Destination::Agent {
                backend,
                model,
                effort,
            } => Some((*backend, model.clone(), *effort)),
            Destination::GitHub => None,
        }
    }

    pub fn is_github(&self) -> bool {
        matches!(self, Destination::GitHub)
    }
}

/// What sending to the forge does. A reply goes straight to the existing
/// thread even when that thread has a line anchor.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PostKind {
    IssueComment,
    Reply,
    ReviewDraft,
}

impl PostKind {
    fn for_target(thread: Option<&CommentThread>, anchor: Option<&Anchor>) -> Self {
        if thread.is_some_and(CommentThread::on_github) {
            Self::Reply
        } else if anchor.is_some() || thread.is_some_and(|t| t.anchor.is_some()) {
            Self::ReviewDraft
        } else {
            Self::IssueComment
        }
    }

    /// Only a draft needs an open pull request to submit a review.
    fn offered(self, state: &ReviewState) -> bool {
        state.pull_request.with(|pull| match pull {
            Some(pull) => self != Self::ReviewDraft || pull.is_open(),
            None => self == Self::IssueComment && state.issue.with(Option::is_some),
        })
    }

    fn offered_untracked(self, state: &ReviewState) -> bool {
        floem::reactive::Effect::untrack(|| self.offered(state))
    }
}

/// A message to GitHub that has not been posted: what the review form
/// lists, the button counts and the gutter marks. `in_reply_to` is the
/// thread's root comment on GitHub, when it has one; `reply` says the
/// draft posts as a reply, under that root or under the draft that opens
/// its thread; `commit_sha` is the anchor's, the head the lines were read
/// at, which only a draft that opens a thread posts against.
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub thread_id: String,
    pub message_id: String,
    pub anchor: Option<Anchor>,
    pub in_reply_to: Option<perch_core::RemoteId>,
    pub reply: bool,
    pub body: String,
    pub commit_sha: String,
}

/// An issue comment the backend is posting: the text, so the composer
/// can be shown still while it goes; the token the answer names, so an
/// answer to an older send is not taken for this one's; and which
/// opening of the composer sent it, so the answer settles that composer
/// and not one opened since. `closing` when the text goes with a close
/// of the pull request, or is empty and the close goes alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Posting {
    pub token: u64,
    pub opening: u64,
    pub body: String,
    pub closing: bool,
    /// A suggestion going into the worktree's file, not to GitHub.
    pub applying: bool,
    /// A draft being replaced by a private question to a model.
    pub sending: bool,
}

/// Where a composer opens on, by the rules of the follow-up. Editing a
/// draft is GitHub. A follow-up follows the last message in its thread:
/// under a GitHub user, or under a draft or a posted comment of the
/// reader's, GitHub; under an agent, that agent at the effort its run
/// took, or the nearest the model takes now, and the last agent used
/// when config no longer offers the model at all; under a question of
/// the reader's still with an agent, whatever agent was last used. A new
/// composer on lines is what the reader last sent from that face, else
/// the last agent; one about the item as a whole is always an agent.
pub fn default_destination(
    thread: Option<&CommentThread>,
    anchor: Option<&Anchor>,
    last: Option<Destination>,
    agent_last: Option<AgentChoice>,
    defaults: AgentChoice,
    editing: bool,
    agent: &perch_core::AgentConfig,
) -> Destination {
    use perch_core::{Author, ThreadOrigin};

    let last_agent = || Destination::agent(agent_last.clone().unwrap_or(defaults.clone()));
    if editing {
        return Destination::GitHub;
    }
    if let Some(thread) = thread {
        let Some(message) = thread.messages.last() else {
            return last_agent();
        };
        return match (&message.author, message.origin) {
            (Author::RemoteUser(_), _) => Destination::GitHub,
            (Author::User, ThreadOrigin::Remote) => Destination::GitHub,
            (Author::Agent { backend, model }, _) => {
                let Some(backend) = perch_agent::Backend::parse(backend) else {
                    return last_agent();
                };
                let is_offered = |candidate: &str| {
                    agent
                        .models_for(backend.name())
                        .iter()
                        .any(|m| m == candidate)
                };
                let chosen_model = if is_offered(model) {
                    Some(model.clone())
                } else {
                    message
                        .run
                        .as_ref()
                        .map(|r| r.requested_model.as_str())
                        .filter(|requested| !requested.is_empty() && is_offered(requested))
                        .map(str::to_string)
                };
                let Some(chosen_model) = chosen_model else {
                    return last_agent();
                };
                let effort = message
                    .run
                    .as_ref()
                    .and_then(|r| perch_agent::Effort::parse(&r.effort))
                    .unwrap_or(defaults.2);
                Destination::Agent {
                    backend,
                    effort: crate::review::threads::nearest_effort(
                        agent,
                        backend,
                        &chosen_model,
                        effort,
                    ),
                    model: chosen_model,
                }
            }
            (Author::User, ThreadOrigin::Local) => last_agent(),
        };
    }
    match (anchor, last) {
        (Some(_), Some(last)) => last,
        _ => last_agent(),
    }
}

/// Whether a thread holds a draft, which posts with the review.
fn holds_draft(thread: &CommentThread) -> bool {
    thread.messages.iter().any(|m| m.is_draft())
}

/// The drafts among `threads`, each with its thread's anchor and root
/// comment on GitHub.
pub fn drafts_of(threads: &[CommentThread]) -> Vec<Draft> {
    threads
        .iter()
        .flat_map(|t| {
            t.messages
                .iter()
                .filter(|m| m.is_draft())
                .enumerate()
                .map(move |(nth, m)| Draft {
                    thread_id: t.id.clone(),
                    message_id: m.id.clone(),
                    anchor: t.anchor.clone(),
                    in_reply_to: t.remote.as_ref().map(|r| r.id.clone()),
                    reply: t.remote.is_some() || nth > 0,
                    body: m.body.clone(),
                    commit_sha: t
                        .anchor
                        .as_ref()
                        .map(|a| a.commit_sha.clone())
                        .unwrap_or_default(),
                })
        })
        .collect()
}

/// `3 comments`, `1 reply, 2 comments`, `1 comment`: what the review form
/// says of its drafts. A reply is a draft under a thread on GitHub, or
/// after the draft that opens its thread. Nothing for none.
pub fn drafts_summary(drafts: &[Draft]) -> String {
    let replies = drafts.iter().filter(|d| d.reply).count();
    let comments = drafts.len() - replies;
    let mut parts = Vec::new();
    if replies > 0 {
        parts.push(count_of(replies, "reply", "replies"));
    }
    if comments > 0 {
        parts.push(count_of(comments, "comment", "comments"));
    }
    parts.join(", ")
}

pub enum ReviewFormOutcome {
    Submitted,
    DraftsRemain(String),
    Partial {
        reason: String,
        summary_posted: bool,
    },
}

/// What the reader is told once the submission is done and not every
/// draft posted, from the counts the backend answered with: nothing when
/// they all did. `review` says a review posted; `posted` counts the
/// drafts confirmed on GitHub. `drafts` are the drafts still kept, which
/// say whether a failed one was a reply or a comment, and where each of
/// `outside_diff`, those on files the pull request does not change, is.
/// Those are named, the first three, since each has to be moved or
/// dropped before it can go.
pub fn submit_review_outcome(
    review: bool,
    posted: usize,
    unmatched: &[String],
    failed: &[(String, String)],
    outside_diff: &[String],
    drafts: &[Draft],
) -> Option<String> {
    if unmatched.is_empty() && failed.is_empty() && outside_diff.is_empty() {
        return None;
    }
    let mut text = String::new();
    if review {
        text.push_str("Posted the review");
        if posted > 0 {
            text.push_str(&format!(" and {}", count_of(posted, "comment", "comments")));
        }
        text.push('.');
    } else if posted > 0 {
        text.push_str(&format!(
            "Posted {}.",
            count_of(posted, "comment", "comments")
        ));
    }
    if !outside_diff.is_empty() {
        let n = outside_diff.len();
        let mut named: Vec<String> = outside_diff
            .iter()
            .filter_map(|id| drafts.iter().find(|d| d.message_id == *id)?.anchor.as_ref())
            .map(|anchor| anchor.label())
            .take(3)
            .collect();
        let more = n - named.len();
        if more > 0 {
            named.push(if named.is_empty() {
                count_of(more, "comment", "comments")
            } else {
                format!("{more} more")
            });
        }
        let last = named.pop().unwrap_or_default();
        let which = if named.is_empty() {
            last
        } else {
            format!("{} and {last}", named.join(", "))
        };
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&format!(
            "The forge accepts inline comments only on changed files, \
             so {which} {} still {}.",
            if n == 1 { "is" } else { "are" },
            if n == 1 { "a draft" } else { "drafts" },
        ));
    }
    if !failed.is_empty() {
        let is_reply = |id: &str| drafts.iter().any(|d| d.message_id == id && d.reply);
        let replies = failed.iter().filter(|(id, _)| is_reply(id)).count();
        let comments = failed.len() - replies;
        let mut parts = Vec::new();
        if replies > 0 {
            parts.push(count_of(replies, "reply", "replies"));
        }
        if comments > 0 {
            parts.push(count_of(comments, "comment", "comments"));
        }
        let error = failed[0].1.trim_end_matches('.');
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&format!("{} did not post: {error}.", parts.join(" and ")));
    }
    if !unmatched.is_empty() {
        let n = unmatched.len();
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&format!(
            "{} could not be matched to the posted review and {} still {}.",
            count_of(n, "comment", "comments"),
            if n == 1 { "is" } else { "are" },
            if n == 1 { "a draft" } else { "drafts" },
        ));
    }
    Some(text)
}

/// The last stable file context while one or more historical selections are
/// optimistic. A later click keeps this original baseline so failure of the
/// eventual winner can restore the view the reader actually came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HistoricalReviewRollback {
    pub navigation_id: Option<u64>,
    pub review: Option<ReviewGroupSummary>,
    pub request_id: Option<u64>,
    pub findings: Option<Arc<Vec<ReviewFindingSummary>>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewLaunchDraft {
    pub item_id: String,
    pub base_ref: Option<String>,
    pub choices: Vec<ReviewPreferenceChoice>,
}

/// Where a new thread was started in Conversation. The same line can
/// appear in several snippets. Only the clicked gutter gets the box.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct SnippetLine {
    pub host_thread: String,
    pub row: usize,
    /// A forge hunk already uses the review's line numbers, even when
    /// Code is showing a different scope.
    pub from_hunk: bool,
}

/// A composer that is open: where the question will be anchored and how
/// it will be run.
#[derive(Debug, Clone, PartialEq)]
pub struct Composer {
    /// `None` starts a thread; `Some` is a follow-up in that thread.
    pub thread_id: Option<String>,
    pub anchor: Option<Anchor>,
    /// Where the text goes: an agent, its model and effort together,
    /// since the picker lists models and config says whose each is, or
    /// GitHub.
    pub destination: Destination,
    /// The message being edited in place. A draft keeps its id while
    /// the reader picks a model, so they can switch back before sending.
    pub editing: Option<String>,
    /// Which opening this is, so a view keyed on what the composer is
    /// about still starts afresh when it is opened again about the same
    /// thing with a new draft. In the composer rather than beside it so
    /// opening is one write.
    pub opening: u64,
    /// A draft restored with its pane leaves the scroll and keyboard
    /// to the page. An explicit open or move brings the editor into view.
    pub(super) restored: bool,
    /// Ask or Work, where the item allows Work; see `composer_mode`.
    pub mode: perch_core::RunMode,
    /// Where a new thread's lines were picked, when that was a diff GitHub
    /// does not number them by; see `Picked`.
    pub picked: Option<Picked>,
    /// Opened on Conversation, so drawn there and not in the code, even
    /// where the code has a place for it. One opened on Code is drawn in
    /// the code alone, and on Conversation only while the code cannot
    /// show it; see `composer_in_code`.
    pub on_page: bool,
    pub(super) snippet: Option<SnippetLine>,
}

/// The head file a unified buffer shows, without the removed lines
/// spliced into it.
fn head_text(buffer: &DisplayBuffer) -> String {
    buffer
        .text
        .lines()
        .zip(buffer.iter_rows())
        .filter(|(_, row)| row.head_line().is_some())
        .map(|(line, _)| line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// One open editor tab. The origin is here as well as on the loaded
/// file, so the strip can draw the chip before the file has loaded.
#[derive(Debug, Clone, PartialEq)]
pub struct Tab {
    pub path: String,
    pub origin: Origin,
}

/// One editor's document, live: the handle the editor lays out from, which
/// a programmatic edit goes through, and the row table over it, which
/// everything that reads the editor's rows goes through. The table is a
/// signal so that a lookup after an edit sees the edited document rather
/// than a snapshot taken when the editor was built. With them the
/// editor's cursor, for the find bar to select a match through, and its
/// content view, the one a click gives the keyboard to, for the bar to
/// give it back to.
///
/// All of it lives with the editor's view: the signals are disposed when
/// the editor is torn down, so a reader that can run after that, on
/// another tab, reads them with the `try_` variants.
#[derive(Clone)]
pub struct LiveDoc {
    pub handle: Rc<dyn Document>,
    pub doc: RwSignal<Arc<Doc>>,
    pub cursor: RwSignal<Cursor>,
    pub content: Option<floem::ViewId>,
}

impl LiveDoc {
    /// What `editor`, built over `doc`, holds.
    pub fn of(editor: &floem::views::TextEditor, doc: RwSignal<Arc<Doc>>) -> Self {
        Self {
            handle: editor.doc(),
            doc,
            cursor: editor.editor().cursor,
            content: editor.editor().editor_view_id.get_untracked(),
        }
    }
}

/// The file an editor shows. A reload of it under the same scope is set
/// in here and edited into the editor where it stands, rather than
/// building the editor again; see `editor::edits_in_place`. Read it when
/// it is used, never keep what it held.
pub type LiveFile = RwSignal<Arc<LoadedFile>>;

/// The documents the open editors hold, for the epoch they were built in.
/// A reader checks the epoch against `editor_epoch` first: an entry from an
/// editor since rebuilt is stale.
#[derive(Clone)]
pub struct LiveDocs {
    pub epoch: u64,
    pub layout: LiveLayout,
}

/// Which editors are open: the stacked one, or a split's two.
///
/// Like [`LiveDoc`]'s signals, a split's `active` signal lives with the
/// editor's view and is disposed when the editor is torn down, so readers
/// outside the editor use the `try_` variants.
#[derive(Clone)]
pub enum LiveLayout {
    Stacked(LiveDoc),
    Split {
        left: LiveDoc,
        right: LiveDoc,
        active: RwSignal<crate::review::editor::Side>,
    },
}

impl LiveLayout {
    /// The document the folds are counted from: the stacked one, or the
    /// head side of a split, whose dividers the base side mirrors.
    pub fn head(&self) -> &LiveDoc {
        match self {
            LiveLayout::Stacked(live) => live,
            LiveLayout::Split { right, .. } => right,
        }
    }

    /// The document whose cursor is currently the pane's, or `None` once
    /// the split editor's scope has been disposed.
    pub fn active(&self) -> Option<&LiveDoc> {
        match self {
            LiveLayout::Stacked(live) => Some(live),
            LiveLayout::Split {
                left,
                right,
                active,
            } => match active.try_get_untracked()? {
                crate::review::editor::Side::Base => Some(left),
                crate::review::editor::Side::Head => Some(right),
            },
        }
    }
}

/// A write to the store's reveals, waiting for the backend. The state has
/// no handle to it, so a reveal queues one of these and the root view,
/// which has the handle, sends it on, as it sends a setting on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevealWrite {
    /// Head lines `first` to `last` of a file's content were opened.
    Reveal {
        path: String,
        blob: String,
        first: u32,
        last: u32,
    },
    /// Every reveal overlapping `first` to `last` is forgotten: a Reset.
    Reset {
        path: String,
        blob: String,
        first: u32,
        last: u32,
    },
}

/// What each of the worktree's language servers last said, by kind. A
/// kind with no entry has said nothing: no file of its language has asked
/// for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerStatuses(std::collections::BTreeMap<perch_lsp::ServerKind, perch_lsp::Status>);

impl ServerStatuses {
    pub fn get(&self, kind: perch_lsp::ServerKind) -> Option<&perch_lsp::Status> {
        self.0.get(&kind)
    }

    pub fn set(&mut self, kind: perch_lsp::ServerKind, status: perch_lsp::Status) {
        self.0.insert(kind, status);
    }

    /// The kinds held back until the reader trusts the code, in order.
    pub fn held(&self) -> Vec<perch_lsp::ServerKind> {
        self.0
            .iter()
            .filter(|(_, status)| **status == perch_lsp::Status::Held)
            .map(|(kind, _)| *kind)
            .collect()
    }

    /// Every server's status, as its status line says it, for a bug
    /// report: `none started` when none has said anything.
    pub fn describe(&self) -> String {
        if self.0.is_empty() {
            return "none started".to_string();
        }
        self.0
            .iter()
            .map(|(kind, status)| status.describe(*kind))
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// Whether the server for `path`'s language can be asked about it.
    pub fn usable_for(&self, path: &str) -> bool {
        perch_lsp::ServerKind::for_path(path)
            .and_then(|kind| self.get(kind))
            .is_some_and(perch_lsp::Status::is_usable)
    }

    /// Whether any server can be asked, as a name in prose may be of all
    /// of them.
    pub fn any_usable(&self) -> bool {
        self.0.values().any(perch_lsp::Status::is_usable)
    }

    /// Why the server for `path` can't be asked, naming it, or `None`
    /// when it can. A file of a language with no server has none to ask.
    pub fn unusable_reason(&self, path: &str) -> Option<String> {
        let Some(kind) = perch_lsp::ServerKind::for_path(path) else {
            return Some("no language server for this file".to_string());
        };
        match self.get(kind) {
            Some(status) if status.is_usable() => None,
            Some(status) => Some(status.describe(kind)),
            None => Some(format!("{} not started", kind.name())),
        }
    }
}

type SubjectUsers<K> = HashMap<K, Option<Arc<Vec<perch_core::MentionableUser>>>>;
type RepoLabels = HashMap<perch_core::RepoKey, Option<Arc<Vec<perch_core::LabelChoice>>>>;

/// A pending message-level scroll target within a focused thread card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFocusMessage {
    pub card: CardId,
    pub message: String,
    pub handled: bool,
}

/// Cached login-to-avatar-URL lookup table derived per pull request / issue /
/// discussion update.
pub type AvatarUrlMap = floem::reactive::Memo<Arc<HashMap<String, String>>>;

/// Everything the review view renders from. All fields are signals, so the
/// struct is `Copy` and can be handed to any view closure.
#[derive(Clone, Copy)]
pub struct ReviewState {
    pub(crate) forge_routing: Option<crate::state::ForgeRouting>,
    /// `None` until a pull request is open: an issue and a bare branch
    /// have none.
    pub pull_request: RwSignal<Option<Arc<PullRequest>>>,
    /// The item this review is reading: its checkout, and its pull request
    /// when it has one.
    pub item: RwSignal<Option<Arc<Item>>>,
    /// True once the checkout is ready, whether or not there is a pull
    /// request to show.
    pub ready: RwSignal<bool>,
    /// The issue, when the item is one; the view is the issue view then.
    pub issue: RwSignal<Option<Arc<Issue>>>,
    pub issue_comments: RwSignal<Arc<Vec<IssueComment>>>,
    /// What GitHub's timeline says was done to the issue. A pull
    /// request's are in its discussion instead.
    pub issue_events: RwSignal<Arc<Vec<perch_core::PullEvent>>>,
    /// Whether GitHub says the reader may close the issue: `None` until
    /// it answers, when only the issue's author is offered the close.
    pub issue_closable: RwSignal<Option<bool>>,
    /// Whether GitHub says the reader may reopen the issue, as
    /// `issue_closable` says whether they may close it.
    pub issue_reopenable: RwSignal<Option<bool>>,
    /// What an issue's Code reads: the repository's home checkout, on the
    /// default branch. `None` on anything else, and on an issue until the
    /// home is there.
    pub home: RwSignal<Option<Arc<crate::backend::HomeCode>>>,
    /// The reader asked for the default branch again, and the answer is
    /// not in.
    pub home_refreshing: RwSignal<bool>,
    /// When the open pull request or issue was last fetched from GitHub.
    pub fetched_at: RwSignal<Option<jiff::Timestamp>>,
    /// The reader asked to refresh the open item, and the answer is not in.
    pub item_refreshing: RwSignal<bool>,
    /// The head the pull request moved to while the worktree had work in
    /// it. The files on screen are the older ones.
    pub stale_head: RwSignal<Option<String>>,
    /// The pull request could not be fetched; this is the checkout as it
    /// was last left.
    pub offline: RwSignal<bool>,
    /// GitHub has news about the item that the view has not fetched. Set
    /// by a notification, cleared by opening the item or asking for it.
    pub upstream_changed: RwSignal<bool>,
    /// The head GitHub says the pull request moved to after the view
    /// opened. Opening it again checks it out.
    pub head_moved: RwSignal<Option<String>>,
    /// True from the click until the review view is left, so the progress
    /// card can show before the pull request itself has resolved.
    pub opening: RwSignal<bool>,
    pub phase: RwSignal<Phase>,
    pub preparing: RwSignal<Preparing>,
    /// A pull request shown before its checkout: how making the checkout
    /// is going, or why it could not be made, which Code shows in place
    /// of the files. `None` once the files are here, and for every other
    /// open.
    pub files_pending: RwSignal<Option<Preparing>>,
    /// The tabs a pull request shown before its checkout had open last
    /// time, loaded once the files are here.
    pub files_reload: RwSignal<Vec<String>>,
    /// The bar's Review popover launches an agent review or,
    /// on an open pull request, submits the reader's own review. What
    /// to give the keyboard back to when it shuts.
    pub review_open: RwSignal<bool>,
    pub review_opener: RwSignal<Option<floem::ViewId>>,
    /// The button and popover together, so a press anywhere else shuts it.
    pub review_anchor: RwSignal<Option<floem::ViewId>>,
    pub review_tab: RwSignal<ReviewPopoverTab>,
    pub agent_panel: RwSignal<AgentPanel>,
    /// Most recently selected first, independently of the visible tab order.
    bottom_order: RwSignal<[BottomTab; 3]>,
    pub agents_opener: RwSignal<Option<floem::ViewId>>,
    pub agent_full_log: RwSignal<bool>,
    /// The agent launcher and the immutable history selection are
    /// view-local; durable preferences and groups live on `AppState`.
    pub review_launcher_draft: RwSignal<Option<ReviewLaunchDraft>>,
    /// The launcher's instructions box. Apart from the draft, which is
    /// rebuilt whenever a reviewer's support changes while it is open, and
    /// kept across closing it until another checkout opens.
    pub review_launcher_instructions: RwSignal<String>,
    /// Whether the reader picked the working tree (`Some(true)`) or the
    /// last commit as the head to review; `None` until they pick, when
    /// the launcher decides. Kept like the instructions.
    pub review_launcher_uncommitted: RwSignal<Option<bool>>,
    /// The reader's review for GitHub, under the agents' in the same
    /// popover. Its draft stays with the open pull request so a cancelled
    /// or failed submission can be resumed without retyping it.
    pub submit_review_draft: RwSignal<String>,
    pub submit_review_event: RwSignal<PullReviewEvent>,
    /// The item title and its popover share an anchor for outside presses.
    pub details_open: RwSignal<bool>,
    pub details_anchor: RwSignal<Option<floem::ViewId>>,
    pub details_opener: RwSignal<Option<floem::ViewId>>,
    /// The plan usage popover under the bar's gauge, the same way.
    pub usage_open: RwSignal<bool>,
    pub usage_opener: RwSignal<Option<floem::ViewId>>,
    pub usage_anchor: RwSignal<Option<floem::ViewId>>,
    /// Send Feedback's dropdown under the bar's feedback icon, the same way.
    /// The draft is the app's (`AppState::feedback`); only whether this
    /// window shows it is here.
    pub feedback_open: RwSignal<bool>,
    pub feedback_opener: RwSignal<Option<floem::ViewId>>,
    pub feedback_anchor: RwSignal<Option<floem::ViewId>>,
    pub submit_review_focused: RwSignal<bool>,
    pub submit_review_autofocus: RwSignal<bool>,
    /// The backend-assigned attempt currently in flight, if any.
    pub submit_review_pending: RwSignal<Option<u64>>,
    /// The forge accepted this review's summary before its verdict failed.
    pub submit_review_summary_posted: RwSignal<bool>,
    pub submit_review_error: RwSignal<Option<String>>,
    /// What the last submission left undone, once it is over: a line the
    /// form keeps until the next submission or a close, through edits.
    pub submit_review_outcome: RwSignal<Option<String>>,
    /// Rebuilds the form's editor when the forge confirms a standalone summary.
    pub submit_review_generation: RwSignal<u64>,
    /// Discard all was pressed and is being asked about.
    pub submit_review_confirm_discard: RwSignal<bool>,
    /// Reviews accepted by GitHub in this session. They are merged into
    /// later discussion snapshots so an older in-flight GET cannot briefly
    /// erase a review that the POST already confirmed.
    pub submitted_reviews: RwSignal<Arc<Vec<Review>>>,
    pub historical_review: RwSignal<Option<ReviewGroupSummary>>,
    /// Identity of the in-flight or installed History request. A group id
    /// alone is insufficient when the same group is requested twice and
    /// its async results arrive out of order.
    pub historical_review_request: RwSignal<Option<u64>>,
    /// Finding state reconstructed at the selected group's cutoff. Current
    /// dashboard state remains in `AppState` and is restored on Back.
    pub historical_findings: RwSignal<Option<Arc<Vec<ReviewFindingSummary>>>>,
    historical_review_rollback: RwSignal<Option<HistoricalReviewRollback>>,
    /// Conversation or the open file.
    pub tab: RwSignal<ItemTab>,
    /// Each item's pane as it was last left, by item, for the life of the
    /// app.
    pub panes: RwSignal<HashMap<String, Pane>>,
    /// The items last left, as they were showing, the latest last.
    pages: RwSignal<Vec<(String, std::rc::Rc<Page>)>>,
    /// Whether what shows is a kept page whose open is still on its way:
    /// the open's progress stays off it.
    pub refreshing: RwSignal<bool>,
    /// Whether the open item has been on Code, so the tree opens for it
    /// the first time only.
    pub code_seen: RwSignal<bool>,
    /// The tree asked for by the item's first visit to Code, taken by the
    /// right drawer, which holds the backend handle to save it as open.
    pub tree_wanted: RwSignal<bool>,
    /// A run to bring into view once it and its item are here: a
    /// question's thread on Conversation, or a reviewer's review open in
    /// the Agents panel. See `ui::agents::reveal`.
    pub pending_run_reveal: RwSignal<Option<String>>,
    /// How far down Conversation was scrolled, kept as it scrolls, so the
    /// page shows where it was left when it is built again: after a file's
    /// tab has shown in its place, or when the item comes back. Written
    /// on every scroll and read only as the page is built, so nothing
    /// tracks it.
    pub conversation_scroll: RwSignal<f64>,
    /// Keep the page tall enough to restore its scroll. The number of
    /// older timeline entries still unbuilt (`usize::MAX` until the first
    /// scroll), and whether the reader expanded the description.
    pub(super) conversation_unbuilt: RwSignal<usize>,
    pub(super) description_expanded: RwSignal<bool>,
    /// Where the reader was in each open file, by path, kept as its editor
    /// scrolls and its caret moves, so a file shows where it was left when
    /// its tab shows again or its editor is built again. The place is the
    /// tab's, as Show whole is: it goes when the tab closes. Nothing
    /// tracks it, as with `conversation_scroll`.
    pub file_places: RwSignal<HashMap<String, FilePlace>>,
    /// Stacked or Split, remembered across items in `meta`.
    pub layout: RwSignal<Layout>,
    /// Whether long lines wrap at the code's width, rather than running
    /// on past it. A way of reading, as the layout is, so remembered
    /// across items in `meta` the same way.
    pub wrap: RwSignal<bool>,
    /// The columns the last editor of each layout wrapped at, stacked and
    /// split, so that a file opens wrapped at the width it will have
    /// rather than whole until its editor has been laid out.
    pub wrap_columns: RwSignal<[Option<usize>; 2]>,
    /// The files with a picture that the reader asked to see as markup,
    /// by path. A picture is drawn until they ask, and the strip's Source
    /// tile asks and unasks; the choice lives as long as the app.
    pub as_source: RwSignal<HashSet<String>>,
    /// The markdown files the reader asked to see rendered, by path. A
    /// markdown file shows its source, as every file does, until they
    /// ask; the strip's Preview tile asks and unasks, for the app's life.
    pub as_preview: RwSignal<HashSet<String>>,
    /// What the diff is over. Per item; Branch when the item opens.
    pub scope: RwSignal<Scope>,
    /// Identity of the backend file context currently rendered. File and
    /// metadata events must name this exact generation as well as the item
    /// and navigation request before they can update the view.
    pub scope_gen: RwSignal<Option<u64>>,
    /// Navigation whose checkout the engine has finished installing. A kept
    /// page can show its old files while the new navigation is still opening.
    pub(crate) checkout_navigation: RwSignal<Option<u64>>,
    /// Whether this checkout's threads have arrived from the engine.
    pub(crate) threads_ready: RwSignal<bool>,
    /// A code link opened in a new window, waiting for this navigation's files.
    pub(crate) initial_code: RwSignal<Option<(u64, crate::windows::CheckoutLink)>>,
    /// The commits over the base, newest first, for the scope menu.
    pub commits: RwSignal<Arc<Vec<Commit>>>,
    /// Whether the checkout has unstaged or staged work, for greying the
    /// scope menu's entries.
    pub dirty: RwSignal<Dirt>,
    /// The head at the previous open of this item, which "Since you last
    /// looked" ranges from. `None` before the first.
    pub since_head: RwSignal<Option<String>>,
    /// The newest Work run on the item that changed something, for the
    /// scope menu's Last run.
    pub last_run: RwSignal<crate::backend::LastRun>,
    /// Everything said on the pull request on GitHub, once fetched or read
    /// back from the cache.
    pub discussion: RwSignal<Option<Arc<Discussion>>>,
    /// The reactions on everything said, by the subject's `RemoteId`: the
    /// discussion's or the issue's when they land, then whatever the
    /// reader toggles. Kept apart from the discussion so a click redraws
    /// one row of pills, not the column.
    pub reactions: RwSignal<HashMap<String, Reactions>>,
    /// The reactions asked of GitHub and not yet answered, by subject and
    /// kind. A pill in flight takes no second click, and a discussion that
    /// lands meanwhile does not put its older count over the toggle.
    pub reacting: RwSignal<HashSet<(String, ReactionKind)>>,
    /// The threads whose resolve or unresolve is not yet answered, by
    /// thread id, and whether resolved is what was asked. The thread shows
    /// as asked until the answer, whatever thread lists land meanwhile,
    /// and takes no second click.
    pub resolving: RwSignal<HashMap<String, bool>>,
    /// Suggestions sent to be committed from Apply suggestion, by token:
    /// `None` while GitHub is asked, then how it went, until the popover
    /// that sent it lets it go.
    pub suggestion_commits: RwSignal<HashMap<u64, Option<Result<(), String>>>>,
    /// The workflow runs' verdict for the head, once fetched. `None` means
    /// unknown, and the summary has no checks chip.
    pub checks: RwSignal<Option<Arc<Checks>>>,
    /// Live GitHub mergeability, permissions, enabled merge methods, and
    /// detailed checks for the pull request's exact head. Unlike `checks`,
    /// this is never restored from disk: merge controls require a fresh
    /// answer from GitHub.
    pub pull_request_overview: RwSignal<Option<Arc<PullRequestOverview>>>,
    pub pull_request_overview_loading: RwSignal<bool>,
    pub pull_request_overview_error: RwSignal<Option<String>>,
    /// Latest live status cycle accepted for the open pull request. Merge UI
    /// uses this to discard consent captured against an older rules snapshot.
    pub pull_request_status_generation: RwSignal<u64>,
    /// State of the deliberate, confirmed merge mutation.
    pub merge_pending: RwSignal<bool>,
    pub merge_error: RwSignal<Option<String>>,
    /// Whether the merge box hangs open under the bar's Merge.
    pub merge_open: RwSignal<bool>,
    /// Whether the bar shows Merge, which opens the box: where the merge
    /// key does too.
    pub merge_offered: RwSignal<bool>,
    /// The button and box together, so a press anywhere else shuts it.
    pub merge_anchor: RwSignal<Option<floem::ViewId>>,
    /// Whatever had the keyboard when the merge key opened the box, to have
    /// it back when the key shuts it.
    pub merge_opener: RwSignal<Option<floem::ViewId>>,
    /// Latest merge mutation observed for the displayed checkout. Every event
    /// also carries the item and pull-request identity, so checkout resets can
    /// clear this without letting a different subject settle the new view.
    pub merge_attempt_id: RwSignal<Option<u64>>,
    /// How the branch stands for a pull request, as the backend last
    /// read it, or why it couldn't.
    pub pull_readiness: RwSignal<Option<Result<crate::backend::PullRequestReadiness, String>>>,
    /// The branches a pull request from the branch could go into.
    pub pull_bases: RwSignal<Option<Result<Vec<String>, String>>>,
    /// Where opening a pull request has got to, while it is under way.
    pub pull_step: RwSignal<Option<crate::backend::OpenStep>>,
    pub pull_error: RwSignal<Option<String>>,
    /// Bring the open-pull-request form into view on Conversation, set when
    /// it is opened from the bar's details.
    pub pull_reveal: RwSignal<bool>,
    /// How tall the reader has dragged the description's box, and whether
    /// they are dragging it, as `composer_height` and
    /// `composer_resizing` are for a comment's.
    pub pull_body_height: RwSignal<Option<f64>>,
    pub pull_body_resizing: RwSignal<bool>,
    /// A change of the pull request to a draft (true) or out of one
    /// (false) under way.
    pub draft_pending: RwSignal<Option<bool>>,
    /// A close or reopen from the state pill under way.
    pub state_pending: RwSignal<Option<crate::backend::StateChange>>,
    /// A Push to the pull request under way, and what stopped the last.
    pub push_pending: RwSignal<bool>,
    pub push_error: RwSignal<Option<String>>,
    /// An Update branch from the pull request under way, and what stopped
    /// the last.
    pub update_pending: RwSignal<bool>,
    pub update_error: RwSignal<Option<String>>,
    /// A Rebase on the pull request under way. What stopped the last is
    /// `update_error`: the two are one command.
    pub rebase_pending: RwSignal<bool>,
    /// An agent asked to resolve the pull request's conflicts, from the
    /// fetch of its base until the run ends or is refused.
    pub resolving_conflicts: RwSignal<bool>,
    /// An agent writing the pull request's description, what stopped the
    /// last, and an answer waiting on the reader because they had typed.
    pub describing: RwSignal<bool>,
    pub description_error: RwSignal<Option<String>>,
    pub description_offer: RwSignal<Option<(String, String)>>,
    /// Close as issue under way, and what stopped the last.
    pub issue_closing: RwSignal<bool>,
    pub issue_error: RwSignal<Option<String>>,
    /// How tall the reader has dragged the issue's body, and whether they
    /// are dragging it.
    pub issue_body_height: RwSignal<Option<f64>>,
    pub issue_body_resizing: RwSignal<bool>,
    /// An agent writing the issue, what stopped the last, and an answer
    /// waiting on the reader because they had typed.
    pub issue_drafting: RwSignal<bool>,
    pub issue_draft_error: RwSignal<Option<String>>,
    pub issue_draft_offer: RwSignal<Option<(String, String)>>,
    /// The (path, blob) pairs the reader has checked as viewed.
    pub viewed: RwSignal<Arc<std::collections::HashSet<(String, String)>>>,
    /// The open files the reader asked to see whole rather than folded to
    /// their changes, by path. Every file opens folded, and the strip's
    /// Show whole tile asks and unasks for the one that is open; the
    /// choice is the tab's, so it goes when the tab closes and a file
    /// opened again opens folded, and waits with the item's pane while
    /// another item is open. Not stored: a reader unfolds a file to read
    /// it now, not to read it that way every time.
    pub whole: RwSignal<HashSet<String>>,
    /// The runs the reader asked to see, by (path, blob), in head lines,
    /// so a reveal made in one layout holds in the other. Loaded with the
    /// viewed set when the item opens; a file with no blob keeps its
    /// reveals here under `(path, "")` and nowhere else.
    pub reveals: RwSignal<HashMap<(String, String), Reveals>>,
    /// Reveals and resets not yet sent to the store, drained by the root
    /// view, which holds the backend handle.
    pub pending_reveals: RwSignal<Vec<RevealWrite>>,
    /// The references panel's content, when it is open.
    pub references: RwSignal<Option<Arc<References>>>,
    /// A goto asked for and not yet answered.
    pub goto: RwSignal<Option<GotoAsk>>,
    /// The call tree survives switches to other drawer tabs.
    pub hierarchy: RwSignal<Option<Arc<Hierarchy>>>,
    /// A call hierarchy asked for and not yet prepared.
    pub hierarchy_ask: RwSignal<Option<HierarchyAsk>>,
    /// Asks for the calls under an item not yet sent, drained by the panel,
    /// which holds the backend handle: the event that opens the panel has
    /// none, and asks for the root's calls this way.
    pub pending_calls: RwSignal<Vec<(u64, perch_lsp::lsp_types::CallHierarchyItem, Direction)>>,
    /// Where the reader has been, for Back and Forward: across the items
    /// the window has shown, so it lives as long as the window.
    pub history: RwSignal<History>,
    /// Whether the new-work view covers the pane: `AppState::new_work`'s
    /// own signal once the app has wired it. Back and Forward count it a
    /// place.
    pub new_work_open: RwSignal<bool>,
    /// The item the window has asked to open: `AppState::open_item` once
    /// the app has wired it, so stepping over a loading item remembers it.
    open_item: RwSignal<Option<String>>,
    /// The history from before and after the step that last showed new
    /// work, by Cmd-N or by Back or Forward: shutting it with no other
    /// step taken puts the history back, so a dismissed view leaves no
    /// step behind. See `dismiss_new_work`.
    new_work_step: RwSignal<Option<(History, History)>>,
    /// Set while a move is under way that has remembered where it left,
    /// or needs nothing remembered: Back or Forward opening another item,
    /// or a click that shows Code and then a file. See `one_move`.
    quiet: RwSignal<bool>,
    /// The place Back or Forward is opening another item for, gone to once
    /// the item is ready and its pane is back.
    arrival: RwSignal<Option<Place>>,
    pub changed_files: RwSignal<Arc<Vec<ChangedFile>>>,
    pub tree: RwSignal<Arc<Vec<TreeEntry>>>,
    /// Whether the rail's tree is cut down to the changed files. On by
    /// default: the review is of the changes, and the whole worktree is
    /// a click away. Comes off on its own when a file the cut hides is
    /// opened, from a definition say, so the tree can show it.
    pub changed_only: RwSignal<bool>,
    pub tabs: RwSignal<Vec<Tab>>,
    pub active: RwSignal<Option<String>>,
    pub files: RwSignal<HashMap<String, Arc<LoadedFile>>>,
    /// Paths whose load is in flight, so a tab can show a spinner and a
    /// second click does not queue the work twice.
    pub loading: RwSignal<HashSet<String>>,
    /// Display line the cursor sits on.
    pub cursor_line: RwSignal<usize>,
    /// Bumped whenever the active file's content changes, to rebuild the
    /// editor view: another file is another editor.
    pub editor_epoch: RwSignal<u64>,
    /// Cached login -> avatar URL map derived once per PR/issue/discussion
    /// update so per-card avatar lookups stay O(1) instead of scanning every
    /// comment and review.
    pub avatar_url_map: RwSignal<Option<AvatarUrlMap>>,
    /// The `(path, epoch)` that already has an `ask_again_while_opening`
    /// timer running, so rebuilding the editor pane at the same epoch (for
    /// instance switching tabs or toggling layout) does not start a second
    /// concurrent retry loop.
    opening_retry: RwSignal<Option<(String, u64)>>,
    /// The documents the open editors hold, set by the view that builds
    /// them and `None` while no editor is open. What the editor lays out
    /// is edited in place through these when the document changes under
    /// it, rather than the editor being rebuilt.
    pub docs: RwSignal<Option<LiveDocs>>,

    /// Every thread in the open worktree, with messages and runs.
    pub comment_threads: RwSignal<Arc<Vec<CommentThread>>>,
    /// Threads whose anchored lines sit in test code, as classified by the
    /// engine from path conventions and enclosing syntax scopes.
    pub test_threads: RwSignal<Arc<std::collections::BTreeSet<String>>>,
    /// Shared by Conversation, Code and the agent findings list.
    pub comment_filter: RwSignal<CommentFilter>,
    /// The threads of the item's findings that are fixed or dismissed.
    /// Code leaves them out, and Conversation folds them to their header
    /// as it does a resolved thread. Empty on a past review, which shows
    /// every finding it had.
    pub settled_findings: RwSignal<HashSet<String>>,
    /// Finding threads linked as duplicates of a canonical finding; hidden
    /// from Conversation when they carry only their initial local report,
    /// because that report lives inside the canonical finding's collapsed
    /// "other reviews" drawer.
    pub duplicate_findings: RwSignal<HashSet<String>>,
    /// An open composer, and where it is anchored.
    pub composer: RwSignal<Option<Composer>>,
    /// How many composers have been opened, for `Composer::opening`.
    pub composer_opened: RwSignal<u64>,
    /// The anchor of a question sent from the composer's card in the
    /// code whose thread has not arrived yet. The card's rows stay under
    /// the anchor, blank, until the next thread list brings the thread
    /// and its card takes their place, so the code does not close over
    /// the rows and open again a moment later.
    pub sent_composer: RwSignal<Option<Anchor>>,
    /// The editor's selection as display lines, first and last inclusive.
    pub selection: RwSignal<Option<(usize, usize)>>,
    /// The selection's base lines, zero-based and inclusive, while it is
    /// on the base side of a split: a question asked from there is about
    /// the old file's lines, removed or not, as the reader chose that side.
    /// `None` for a selection anywhere else, and with no selection.
    pub selection_base: RwSignal<Option<(usize, usize)>>,
    /// A gutter marker was clicked: the inline card to scroll to and flash.
    /// Left as it was set rather than taken so a second click on the same
    /// marker is still a second flash, while a card built after the click
    /// ignores what it finds here.
    pub focus_card: RwSignal<Option<CardId>>,
    /// A card to focus once Conversation has built and laid it out, as
    /// one a notification or the Agents panel goes to. The card takes
    /// it into `focus_card` then, since one built after `focus_card` was
    /// set ignores it.
    pub pending_focus_card: RwSignal<Option<CardId>>,
    /// For a link into a thread, scroll its message instead of the
    /// whole thread. The enclosing card still opens and flashes.
    pub pending_focus_message: RwSignal<Option<PendingFocusMessage>>,
    /// An unread notification or comment link being opened: Conversation goes to the
    /// card it is about once the discussion has it. See
    /// `review::notified`.
    pub notified: RwSignal<Option<crate::review::notified::Notified>>,
    /// A thread whose Delete is waiting for a yes, under its byline.
    pub confirm_thread: RwSignal<Option<String>>,
    /// A comment on GitHub whose Delete is waiting for a yes, under its
    /// text, by its `RemoteId`.
    pub confirm_comment: RwSignal<Option<String>>,
    /// Runs whose step list the reader opened.
    pub expanded_runs: RwSignal<std::collections::HashSet<String>>,
    /// The rows each card has now: the estimate until the card has been
    /// laid out, and what the layout said after. Empty for a card whose
    /// rows are the estimate.
    pub card_rows: RwSignal<HashMap<CardId, usize>>,
    /// The cards drawn as one row. Kept for the app's life and not per
    /// item, as `expanded_runs` is: a card's ids are unique across items.
    pub collapsed_cards: RwSignal<HashSet<CardId>>,
    /// The resolved threads whose cards the reader opened. A resolved
    /// thread is drawn as one row until it is here, the reverse of
    /// `collapsed_cards`, so a thread resolved on GitHub folds away
    /// without a write.
    pub opened_cards: RwSignal<HashSet<CardId>>,
    /// Conversation's threads the reader folded to their header, and the
    /// resolved ones they showed. Conversation keeps its own, as
    /// github.com's Conversation keeps its own from Files changed: a
    /// resolved thread is folded there until it is shown, and any other
    /// is open until it is folded. By thread id, for the app's life.
    pub folded_threads: RwSignal<HashSet<String>>,
    pub shown_resolved: RwSignal<HashSet<String>>,
    /// Conversation file cards the reader folded to their file header,
    /// keyed by `<path>:<oldest_thread_id>` for the app's life.
    pub folded_file_groups: RwSignal<HashSet<String>>,
    /// Findings whose collapsed "other reviews" drawer the reader expanded,
    /// keyed by thread id. Default is collapsed so only the winning review
    /// comment shows first.
    pub expanded_other_reviews: RwSignal<HashSet<String>>,
    /// Conversation thread cards whose truncated anchored code snippet the
    /// reader expanded to show every line in the anchor, keyed by thread id.
    pub expanded_anchors: RwSignal<HashSet<String>>,
    /// Every card that has arrived since launch. A thread's card starts
    /// collapsed when the thread is outdated, and that default is applied
    /// once, when the thread first arrives; after that the reader's own
    /// choice stands, through closing the item and opening it again.
    pub known_cards: RwSignal<HashSet<CardId>>,
    /// The backend, model and effort last sent, which the next composer
    /// starts on.
    pub agent_last: RwSignal<Option<AgentChoice>>,
    /// Ask or Work, as last picked on each item, by item id. A new
    /// question on the item starts on it.
    pub work_modes: RwSignal<HashMap<String, perch_core::RunMode>>,
    /// What each Work run changed, by run id, as the backend counted it:
    /// files, lines added, lines removed.
    pub run_changes: RwSignal<HashMap<String, (u32, u32, u32)>>,
    /// Requests Work runs are waiting on the reader for, oldest first,
    /// whichever item they are on.
    pub approvals: RwSignal<Vec<crate::backend::ApprovalView>>,
    /// Grants for each repository.
    pub grants: RwSignal<HashMap<perch_core::RepoKey, Vec<perch_cache::WorkGrantRecord>>>,
    /// Who each issue or pull request can be assigned to, by
    /// repository and number, when the reader may assign them; none when they
    /// may not, and absent until GitHub says. Kept per item, not per
    /// repository, since whoever took part in one can be assigned to it.
    pub assignable: RwSignal<SubjectUsers<perch_core::SubjectKey>>,
    /// Repository labels the viewer may apply, by repository, when editable;
    /// none when read-only or archived, and absent until the forge answers.
    pub label_choices: RwSignal<RepoLabels>,
    /// Latest outstanding request per label. An earlier answer must not
    /// flip a check the reader has already toggled again.
    pub pending_labels: RwSignal<HashMap<String, (u64, bool)>>,
    /// Who each open pull request can request a review from, by
    /// repository and number, when the reader may request reviewers; none when
    /// they may not, and absent until GitHub says.
    pub requestable_reviewers: RwSignal<SubjectUsers<(perch_core::RepoKey, u64)>>,
    /// The destination last sent from each face, by `ThreadFace::index`:
    /// inline in the code, and on Conversation. A new composer on lines
    /// starts on its face's. Kept for the app's life, as `agent_last` is.
    pub last_destination: [RwSignal<Option<Destination>>; 2],
    /// The agent section of config, `AppState::agent`'s own signal once
    /// the app has wired it, so a follow-up under an agent's answer opens
    /// on a model config offers, at an effort it takes.
    pub agent: RwSignal<perch_core::AgentConfig>,
    /// The display line the pointer is over in the gutter, for the `+`,
    /// or the first row of a divider, for its Fold again.
    pub hovered_line: RwSignal<Option<usize>>,
    /// Whether `hovered_line` was recorded by a split's base gutter. The
    /// two gutters of a split number their rows alike, so a row on one
    /// side is the row beside it on the other, and only the gutter the
    /// pointer is in shows its `+`.
    pub hovered_base: RwSignal<bool>,
    /// The element that recorded `hovered_line`. A divider is several
    /// elements, its expanders in the gutter and the parts of the bar over
    /// the code, and floem delivers the enter to the next before the
    /// leave from the last; a leave clears the line only when it comes
    /// from the element that set it, so a move between the parts of one
    /// divider keeps its Fold again.
    pub hovered_by: RwSignal<Option<floem::ElementId>>,
    /// True while the composer's text box has the keyboard, so `a` stands
    /// down.
    pub composer_focused: RwSignal<bool>,
    /// The editor's current text. Kept separately so typing doesn't
    /// rebuild views that depend on the composer.
    pub composer_draft: RwSignal<String>,
    /// Whether a composer takes the keyboard when it opens. On, except in
    /// the headless tests, which drive the keys through the window and
    /// want no text box taking them.
    pub composer_autofocus: RwSignal<bool>,
    /// The text box of a composer laid in place on Conversation, while one
    /// is open, so `a` can focus it and scroll to it.
    pub composer_box: RwSignal<Option<floem::ViewId>>,
    /// How tall the reader has dragged the composer's box by its grip, or
    /// None while it is the height it opens at and grows with what is
    /// typed. Once dragged it is that tall and stays there, and the next
    /// composer opens at the height the last one was left: the size is
    /// the reader's, not this question's.
    pub composer_height: RwSignal<Option<f64>>,
    /// Whether the box's bottom edge is being dragged. The cursor follows
    /// what is under the pointer, and the drag runs over the code and the
    /// footer, which each want their own, so the card keeps the resize
    /// cursor up itself for the duration.
    pub composer_resizing: RwSignal<bool>,
    /// The composer's Comment was clicked once and the footer is asking
    /// whether to post to the pull request; the next Enter or Post does.
    pub composer_confirming: RwSignal<bool>,
    /// What the confirm up is for, when `composer_confirming`: closing
    /// the pull request, with the text as a comment when there is any,
    /// rather than only posting the text. Read under the confirm only.
    pub composer_closing: RwSignal<bool>,
    /// Why an issue closed from the composer is closed: what was last
    /// picked in the close menu, completed until then. It stays with the
    /// item, as github.com's pick stays with the page.
    pub composer_close_reason: RwSignal<perch_core::IssueCloseReason>,
    /// The menu under the close button's arrow, while it is up.
    pub close_menu: RwSignal<Option<crate::review::close_menu::CloseMenu>>,
    /// What is typed into the close menu's search for the issue a
    /// duplicate repeats.
    pub close_duplicate_query: RwSignal<String>,
    /// An issue comment in flight, with the token its answer carries. The
    /// composer stays open and still until the answer comes.
    pub posting: RwSignal<Option<Posting>>,
    /// Why the last issue comment did not post, under the composer's
    /// box until the text changes or the composer closes.
    pub composer_error: RwSignal<Option<String>>,
    pub lsp_status: RwSignal<ServerStatuses>,
    /// Rises with every hover and jump request. An answer carrying an older
    /// token is stale, because the pointer has moved on since it was asked.
    pub request_token: RwSignal<u64>,
    /// The identifier under the pointer, kept by the editor's pointer
    /// tracking. `None` over nothing: whitespace, punctuation, a removed
    /// line, a divider, a filler row, or outside the code.
    pub pointer_symbol: RwSignal<Option<Symbol>>,
    /// The last hover asked for, and its answer once it lands.
    pub hover: RwSignal<Option<HoverAnswer>>,
    /// Every other use in the file of the symbol the caret rests on, on
    /// both sides of the diff, tinted by the editor. Empty is none.
    pub highlights: RwSignal<Arc<Highlights>>,
    /// The document highlight asked for, with the symbol at the caret it
    /// is about, until the caret leaves the symbol.
    pub highlight_ask: RwSignal<Option<(u64, Symbol)>>,
    /// The server's outline of each file it has been asked about, by path,
    /// for sticky scroll and Go to Symbol in File.
    pub symbols: RwSignal<HashMap<String, Arc<Outline>>>,
    /// Whether the find bar is over the code. It stays up from one file
    /// to the next, searching each for the same thing, until Escape or
    /// its Close puts it away; leaving the item puts it away too.
    pub find_open: RwSignal<bool>,
    /// What is in the find bar's box. Kept for the app's life, as
    /// `agent_last` is: the bar opens on what was last looked for.
    pub find_query: RwSignal<String>,
    /// How the query is read: with regard to case, as a whole word, as a
    /// regular expression. Kept with the query.
    pub find_options: RwSignal<crate::review::find::Options>,
    /// Every match of the query in the active file, in order down it, as
    /// a display line and byte columns; the editor tints them. Empty
    /// while the bar is closed, with no query, and for a pattern that
    /// does not parse.
    pub find_matches: RwSignal<Arc<Vec<crate::review::find::Match>>>,
    /// Which of `find_matches` the bar is on: the one selected in the
    /// editor and counted up to. `None` when the bar has not walked to
    /// one, as when it has just opened or the file has just changed.
    pub find_current: RwSignal<Option<usize>>,
    /// Why a pattern matched nothing, when it did not parse, for the bar
    /// to say in place of the count.
    pub find_error: RwSignal<Option<String>>,
    /// True while the find bar's box has the keyboard, so the code's
    /// keys stand down, as `composer_focused` does for the composer.
    pub find_focused: RwSignal<bool>,
    /// The find bar's box while the bar is up, so Cmd-F can give it the
    /// keyboard again.
    pub find_box: RwSignal<Option<floem::ViewId>>,
    /// Cmd-F asked for the keyboard before the bar's box was built; the
    /// box takes it once it is in the tree, as the sidebar's search box
    /// does with `focus_search`.
    pub find_focus: RwSignal<bool>,
    /// Whether the find bar is over Conversation's page. Its query and
    /// toggles are the code's bar's; the box, its keyboard and the rest
    /// above are shared too, since only one of the bars is ever built.
    pub conversation_find_open: RwSignal<bool>,
    /// Every match of the query on the page, in the order it reads; the
    /// page's text tints them. Empty while the bar is closed.
    pub conversation_find_hits: RwSignal<std::rc::Rc<Vec<crate::review::conversation_find::Hit>>>,
    /// Which of `conversation_find_hits` the bar is on, when it has
    /// walked to one.
    pub conversation_find_current: RwSignal<Option<usize>>,
    /// Why a pattern matched nothing on the page, when it did not parse.
    pub conversation_find_error: RwSignal<Option<String>>,
    /// The page's scroll while Conversation is up, for the bar to look
    /// through, scroll and give the keyboard back to.
    pub conversation_page: RwSignal<Option<floem::ViewId>>,
    /// Cmd-P's palette.
    pub go_to: crate::review::go_to::GoTo,
    /// Find in Files in the Code drawer.
    pub search: crate::review::search::Search,
    /// The list an `@` in a composer puts up.
    pub mentions: crate::review::mention::Mentions,
    /// The files each item has had on screen, by item, the most recent
    /// first, for Cmd-P to list before anything is typed: a file moves to
    /// the front whenever it becomes the active one, from a tab, the
    /// tree, a definition or anywhere else. Kept for the life of the app,
    /// as `panes` is.
    pub recent_files: RwSignal<HashMap<String, Vec<String>>>,
    /// A jump waiting to be made, as the file, the line and the column the
    /// caret lands on. The view with the file-opening closure takes it.
    pub pending_jump: RwSignal<Option<(String, usize, usize)>>,
    /// True when `pending_jump` counts its line in the file's base side.
    pub pending_jump_base: RwSignal<bool>,
    /// For a finding, center this card once the editor has a viewport.
    /// The line still places the caret and serves as a fallback if the
    /// file no longer has the card.
    pub jump_card: RwSignal<Option<CardId>>,
    /// A file to open with no line to go to, as a link that names only the
    /// file opens it. Taken by the same view as `pending_jump`.
    pub pending_open: RwSignal<Option<String>>,
    /// Whether the file being opened is a jump's, a link's, or Back/Forward's,
    /// which already managed navigation history: see `open_for_jump`.
    opening_for_jump: RwSignal<bool>,
    /// What rust-analyzer's workspace search made of each name written in
    /// a comment or an answer, by the name as written, for the item's life.
    pub names: RwSignal<HashMap<String, Named>>,
    /// Names asked about and not yet sent, with each ask's token, drained
    /// by the root view, which holds the backend handle.
    pub pending_names: RwSignal<Vec<(u64, Vec<NameAsk>)>>,
    /// A notice for the popup, drained by the root view, which holds the
    /// app state: why a goto opened nothing, for one.
    pub pending_notice: RwSignal<Option<String>>,
    /// An offer to install the server a goto wanted, drained by the root
    /// view as the notice is.
    pub pending_offer: RwSignal<Option<crate::state::ServerOffer>>,
    /// A scope for the diff, asked for by a commit a comment links,
    /// drained by the root view, which holds the backend handle.
    pub pending_scope: RwSignal<Option<Scope>>,
    /// The servers to start again, as their installs land, drained by the
    /// root view, which holds the backend.
    pub pending_server_starts: RwSignal<Vec<perch_lsp::ServerKind>>,
    /// The servers that have just said they are ready, drained by the
    /// root view, which asks again what they answered with nothing while
    /// they loaded. See `ask_again`.
    pub pending_ready: RwSignal<Vec<perch_lsp::ServerKind>>,
    /// A head line (or base line when `jump_base` is true) to scroll to
    /// once the file it belongs to is loaded.
    pub jump_to_line: RwSignal<Option<usize>>,
    /// True when `jump_to_line` and `jump_caret` name a base line.
    pub jump_base: RwSignal<bool>,
    /// Where the caret lands after `jump_to_line`, as the line and a
    /// column, when the jump is a navigation and not a scroll: a jump to a
    /// definition puts the caret on it, so the next jump remembers leaving
    /// from there. Read by the jump, and cleared by it.
    pub jump_caret: RwSignal<Option<(usize, usize)>>,
    /// The last head line of a range `jump_to_line` starts, when the jump
    /// is to lines and not a line: the jump reveals all of them in a
    /// folded file, not just the few around the first. Read by the jump,
    /// and cleared by it.
    pub jump_through: RwSignal<Option<usize>>,
    /// Page Up, Page Down, Cmd-Up or Cmd-Down, pressed. Conversation or
    /// the open file's editor, whichever is showing, scrolls and clears it.
    pub paging: RwSignal<Option<Paging>>,
    /// The position the last request was made about, so keyboard shortcuts
    /// ask about the symbol the caret rests on.
    pub last_position: RwSignal<Option<(usize, usize)>>,
    /// True when `last_position` is counted in the file's base side.
    pub last_position_base: RwSignal<bool>,
    /// Directories open in the rail's tree. A checkout has thousands of
    /// entries, so only the way to each changed file starts open.
    pub expanded: RwSignal<std::collections::HashSet<String>>,
    /// The row the rail's tree scrolls to once it is laid out: the file
    /// just opened, which may be far down the tree or in a part of it the
    /// filter hid until now. The row takes it on its next layout.
    pub scroll_to_row: RwSignal<Option<String>>,
}

/// How many tabs stay open before the oldest is dropped.
const MAX_TABS: usize = 20;

/// How many files an item's recently opened list keeps.
const MAX_RECENT: usize = 50;

impl Default for ReviewState {
    fn default() -> Self {
        Self::new()
    }
}

impl ReviewState {
    /// Wired to the window's `app`: its forges, its open item, and its
    /// new-work view, which Back and Forward step through.
    pub(crate) fn with_forges(mut self, app: crate::state::AppState) -> Self {
        self.forge_routing = Some(app.forge_routing());
        self.new_work_open = app.new_work.open;
        self.open_item = app.open_item;
        self
    }

    pub(crate) fn subject_repo(self) -> Option<perch_core::RepoKey> {
        self.pull_request
            .with(|pr| pr.as_ref().map(|p| p.repo.clone()))
            .or_else(|| self.issue.with(|i| i.as_ref().map(|i| i.repo.clone())))
            .or_else(|| {
                self.item
                    .with(|i| i.as_ref().map(|i| i.subject_repo().clone()))
            })
    }

    pub(crate) fn subject_key(self) -> Option<perch_core::SubjectKey> {
        self.item
            .with(|i| Some(i.as_ref()?.subject.as_ref()?.key()))
    }

    pub(crate) fn subject_key_untracked(self) -> Option<perch_core::SubjectKey> {
        self.item
            .with_untracked(|i| Some(i.as_ref()?.subject.as_ref()?.key()))
    }

    pub(crate) fn forge_kind(self) -> Option<perch_core::ForgeKind> {
        let repo = self.subject_repo()?;
        match self.forge_routing {
            Some(routes) => routes.kind(&repo),
            None => perch_forge::web::unconfigured_public_kind(repo.host()),
        }
    }

    pub(crate) fn presentation(self) -> perch_core::ForgeKind {
        self.forge_kind()
            .unwrap_or_else(perch_core::ForgeKind::local)
    }

    pub(crate) fn supports(self, capability: perch_forge::ForgeCapabilities) -> bool {
        match self.forge_routing {
            Some(routes) => self
                .subject_repo()
                .is_some_and(|r| routes.capabilities(&r).contains(capability)),
            None => {
                self.subject_repo()
                    .is_none_or(|r| r.host() == perch_forge::web::default_public_host())
                    && perch_forge::ForgeCapabilities::github_defaults().contains(capability)
            }
        }
    }

    pub(crate) fn target_web_url(
        self,
        repo: &perch_core::RepoKey,
        target: &perch_forge::WebUrlTarget,
    ) -> Option<String> {
        match self.forge_routing {
            Some(routes) => routes.target_web_url(repo, target),
            None => {
                let kind = perch_forge::web::unconfigured_public_kind(repo.host())?;
                let dialect = perch_forge::web::dialect(kind);
                let endpoint = dialect.endpoint(repo.host(), None, None, None)?;
                dialect.try_web_url(&endpoint, false, target)
            }
        }
    }

    pub fn forge_name(&self) -> &'static str {
        self.forge_kind().map_or("forge", |k| k.display_name())
    }
    /// Keep what the server of `kind` last said.
    pub fn set_server_status(&self, kind: perch_lsp::ServerKind, status: perch_lsp::Status) {
        self.lsp_status
            .update(|statuses| statuses.set(kind, status));
    }

    pub fn new() -> Self {
        let state = Self {
            forge_routing: None,
            pull_request: RwSignal::new(None),
            item: RwSignal::new(None),
            ready: RwSignal::new(false),
            issue: RwSignal::new(None),
            issue_comments: RwSignal::new(Arc::new(Vec::new())),
            issue_events: RwSignal::new(Arc::new(Vec::new())),
            issue_closable: RwSignal::new(None),
            issue_reopenable: RwSignal::new(None),
            home: RwSignal::new(None),
            home_refreshing: RwSignal::new(false),
            fetched_at: RwSignal::new(None),
            item_refreshing: RwSignal::new(false),
            stale_head: RwSignal::new(None),
            offline: RwSignal::new(false),
            upstream_changed: RwSignal::new(false),
            head_moved: RwSignal::new(None),
            opening: RwSignal::new(false),
            phase: RwSignal::new(Phase::Preparing),
            preparing: RwSignal::new(Preparing::Idle),
            files_pending: RwSignal::new(None),
            files_reload: RwSignal::new(Vec::new()),
            review_open: RwSignal::new(false),
            review_anchor: RwSignal::new(None),
            review_opener: RwSignal::new(None),
            review_tab: RwSignal::new(ReviewPopoverTab::YourReview),
            agent_panel: RwSignal::new(AgentPanel::Closed),
            bottom_order: RwSignal::new(BottomTab::ALL),
            agents_opener: RwSignal::new(None),
            agent_full_log: RwSignal::new(false),
            review_launcher_draft: RwSignal::new(None),
            review_launcher_instructions: RwSignal::new(String::new()),
            review_launcher_uncommitted: RwSignal::new(None),
            submit_review_draft: RwSignal::new(String::new()),
            submit_review_event: RwSignal::new(PullReviewEvent::Comment),
            details_open: RwSignal::new(false),
            details_anchor: RwSignal::new(None),
            details_opener: RwSignal::new(None),
            usage_open: RwSignal::new(false),
            usage_opener: RwSignal::new(None),
            usage_anchor: RwSignal::new(None),
            feedback_open: RwSignal::new(false),
            feedback_opener: RwSignal::new(None),
            feedback_anchor: RwSignal::new(None),
            submit_review_focused: RwSignal::new(false),
            submit_review_autofocus: RwSignal::new(true),
            submit_review_pending: RwSignal::new(None),
            submit_review_summary_posted: RwSignal::new(false),
            submit_review_error: RwSignal::new(None),
            submit_review_outcome: RwSignal::new(None),
            submit_review_generation: RwSignal::new(0),
            submit_review_confirm_discard: RwSignal::new(false),
            submitted_reviews: RwSignal::new(Arc::new(Vec::new())),
            historical_review: RwSignal::new(None),
            historical_review_request: RwSignal::new(None),
            historical_findings: RwSignal::new(None),
            historical_review_rollback: RwSignal::new(None),
            tab: RwSignal::new(ItemTab::Conversation),
            panes: RwSignal::new(HashMap::new()),
            pages: RwSignal::new(Vec::new()),
            refreshing: RwSignal::new(false),
            code_seen: RwSignal::new(false),
            tree_wanted: RwSignal::new(false),
            pending_run_reveal: RwSignal::new(None),
            conversation_scroll: RwSignal::new(0.0),
            conversation_unbuilt: RwSignal::new(usize::MAX),
            description_expanded: RwSignal::new(false),
            file_places: RwSignal::new(HashMap::new()),
            layout: RwSignal::new(Layout::Stacked),
            wrap: RwSignal::new(false),
            wrap_columns: RwSignal::new([None; 2]),
            as_source: RwSignal::new(HashSet::new()),
            as_preview: RwSignal::new(HashSet::new()),
            scope: RwSignal::new(Scope::Branch),
            scope_gen: RwSignal::new(None),
            checkout_navigation: RwSignal::new(None),
            threads_ready: RwSignal::new(false),
            initial_code: RwSignal::new(None),
            commits: RwSignal::new(Arc::new(Vec::new())),
            dirty: RwSignal::new(Dirt::default()),
            since_head: RwSignal::new(None),
            last_run: RwSignal::new(crate::backend::LastRun::None),
            discussion: RwSignal::new(None),
            reactions: RwSignal::new(HashMap::new()),
            reacting: RwSignal::new(HashSet::new()),
            resolving: RwSignal::new(HashMap::new()),
            suggestion_commits: RwSignal::new(HashMap::new()),
            checks: RwSignal::new(None),
            pull_request_overview: RwSignal::new(None),
            pull_request_overview_loading: RwSignal::new(false),
            pull_request_overview_error: RwSignal::new(None),
            pull_request_status_generation: RwSignal::new(0),
            merge_pending: RwSignal::new(false),
            merge_error: RwSignal::new(None),
            merge_open: RwSignal::new(false),
            merge_offered: RwSignal::new(false),
            merge_anchor: RwSignal::new(None),
            merge_opener: RwSignal::new(None),
            merge_attempt_id: RwSignal::new(None),
            pull_readiness: RwSignal::new(None),
            pull_bases: RwSignal::new(None),
            pull_step: RwSignal::new(None),
            pull_error: RwSignal::new(None),
            pull_reveal: RwSignal::new(false),
            pull_body_height: RwSignal::new(None),
            pull_body_resizing: RwSignal::new(false),
            draft_pending: RwSignal::new(None),
            state_pending: RwSignal::new(None),
            push_pending: RwSignal::new(false),
            push_error: RwSignal::new(None),
            update_pending: RwSignal::new(false),
            update_error: RwSignal::new(None),
            rebase_pending: RwSignal::new(false),
            resolving_conflicts: RwSignal::new(false),
            describing: RwSignal::new(false),
            description_error: RwSignal::new(None),
            description_offer: RwSignal::new(None),
            issue_closing: RwSignal::new(false),
            issue_error: RwSignal::new(None),
            issue_body_height: RwSignal::new(None),
            issue_body_resizing: RwSignal::new(false),
            issue_drafting: RwSignal::new(false),
            issue_draft_error: RwSignal::new(None),
            issue_draft_offer: RwSignal::new(None),
            viewed: RwSignal::new(Arc::new(std::collections::HashSet::new())),
            whole: RwSignal::new(HashSet::new()),
            reveals: RwSignal::new(HashMap::new()),
            pending_reveals: RwSignal::new(Vec::new()),
            references: RwSignal::new(None),
            goto: RwSignal::new(None),
            hierarchy: RwSignal::new(None),
            hierarchy_ask: RwSignal::new(None),
            pending_calls: RwSignal::new(Vec::new()),
            history: RwSignal::new(History::default()),
            new_work_open: RwSignal::new(false),
            open_item: RwSignal::new(None),
            new_work_step: RwSignal::new(None),
            quiet: RwSignal::new(false),
            arrival: RwSignal::new(None),
            changed_files: RwSignal::new(Arc::new(Vec::new())),
            tree: RwSignal::new(Arc::new(Vec::new())),
            changed_only: RwSignal::new(true),
            tabs: RwSignal::new(Vec::new()),
            active: RwSignal::new(None),
            files: RwSignal::new(HashMap::new()),
            loading: RwSignal::new(HashSet::new()),
            cursor_line: RwSignal::new(0),
            editor_epoch: RwSignal::new(0),
            avatar_url_map: RwSignal::new(None),
            opening_retry: RwSignal::new(None),
            docs: RwSignal::new(None),
            comment_threads: RwSignal::new(Arc::new(Vec::new())),
            test_threads: RwSignal::new(Arc::new(std::collections::BTreeSet::new())),
            comment_filter: RwSignal::new(CommentFilter::All),
            settled_findings: RwSignal::new(HashSet::new()),
            duplicate_findings: RwSignal::new(HashSet::new()),
            composer: RwSignal::new(None),
            composer_opened: RwSignal::new(0),
            sent_composer: RwSignal::new(None),
            selection: RwSignal::new(None),
            selection_base: RwSignal::new(None),
            focus_card: RwSignal::new(None),
            pending_focus_card: RwSignal::new(None),
            pending_focus_message: RwSignal::new(None),
            notified: RwSignal::new(None),
            confirm_thread: RwSignal::new(None),
            confirm_comment: RwSignal::new(None),
            expanded_runs: RwSignal::new(std::collections::HashSet::new()),
            card_rows: RwSignal::new(HashMap::new()),
            collapsed_cards: RwSignal::new(HashSet::new()),
            opened_cards: RwSignal::new(HashSet::new()),
            folded_threads: RwSignal::new(HashSet::new()),
            shown_resolved: RwSignal::new(HashSet::new()),
            folded_file_groups: RwSignal::new(HashSet::new()),
            expanded_other_reviews: RwSignal::new(HashSet::new()),
            expanded_anchors: RwSignal::new(HashSet::new()),
            known_cards: RwSignal::new(HashSet::new()),
            agent_last: RwSignal::new(None),
            work_modes: RwSignal::new(HashMap::new()),
            run_changes: RwSignal::new(HashMap::new()),
            approvals: RwSignal::new(Vec::new()),
            grants: RwSignal::new(HashMap::new()),
            assignable: RwSignal::new(HashMap::new()),
            label_choices: RwSignal::new(HashMap::new()),
            pending_labels: RwSignal::new(HashMap::new()),
            requestable_reviewers: RwSignal::new(HashMap::new()),
            last_destination: [RwSignal::new(None), RwSignal::new(None)],
            agent: RwSignal::new(perch_core::AgentConfig::default()),
            hovered_line: RwSignal::new(None),
            hovered_base: RwSignal::new(false),
            hovered_by: RwSignal::new(None),
            composer_focused: RwSignal::new(false),
            composer_draft: RwSignal::new(String::new()),
            composer_autofocus: RwSignal::new(true),
            composer_box: RwSignal::new(None),
            composer_height: RwSignal::new(None),
            composer_resizing: RwSignal::new(false),
            composer_confirming: RwSignal::new(false),
            composer_closing: RwSignal::new(false),
            composer_close_reason: RwSignal::new(Default::default()),
            close_menu: RwSignal::new(None),
            close_duplicate_query: RwSignal::new(String::new()),
            posting: RwSignal::new(None),
            composer_error: RwSignal::new(None),
            lsp_status: RwSignal::new(ServerStatuses::default()),
            request_token: RwSignal::new(0),
            pointer_symbol: RwSignal::new(None),
            hover: RwSignal::new(None),
            highlights: RwSignal::new(Arc::new(Highlights::default())),
            highlight_ask: RwSignal::new(None),
            symbols: RwSignal::new(HashMap::new()),
            find_open: RwSignal::new(false),
            find_query: RwSignal::new(String::new()),
            find_options: RwSignal::new(Default::default()),
            find_matches: RwSignal::new(Arc::new(Vec::new())),
            find_current: RwSignal::new(None),
            find_error: RwSignal::new(None),
            find_focused: RwSignal::new(false),
            find_box: RwSignal::new(None),
            find_focus: RwSignal::new(false),
            conversation_find_open: RwSignal::new(false),
            conversation_find_hits: RwSignal::new(std::rc::Rc::new(Vec::new())),
            conversation_find_current: RwSignal::new(None),
            conversation_find_error: RwSignal::new(None),
            conversation_page: RwSignal::new(None),
            go_to: crate::review::go_to::GoTo::new(),
            search: crate::review::search::Search::new(),
            mentions: crate::review::mention::Mentions::new(),
            recent_files: RwSignal::new(HashMap::new()),
            pending_jump: RwSignal::new(None),
            pending_jump_base: RwSignal::new(false),
            jump_card: RwSignal::new(None),
            pending_open: RwSignal::new(None),
            opening_for_jump: RwSignal::new(false),
            names: RwSignal::new(HashMap::new()),
            pending_names: RwSignal::new(Vec::new()),
            pending_notice: RwSignal::new(None),
            pending_offer: RwSignal::new(None),
            pending_scope: RwSignal::new(None),
            pending_server_starts: RwSignal::new(Vec::new()),
            pending_ready: RwSignal::new(Vec::new()),
            jump_to_line: RwSignal::new(None),
            jump_base: RwSignal::new(false),
            jump_caret: RwSignal::new(None),
            jump_through: RwSignal::new(None),
            paging: RwSignal::new(None),
            last_position: RwSignal::new(None),
            last_position_base: RwSignal::new(false),
            expanded: RwSignal::new(std::collections::HashSet::new()),
            scroll_to_row: RwSignal::new(None),
        };
        // A live code font size change invalidates card spacer row counts
        // measured at the previous line height and rebuilds any mounted code
        // editor with fresh gutter widths and line heights. `wrap_columns` is
        // left intact because the outgoing editor's `columns` memo updates it
        // for the new glyph width, so the rebuilt editor starts wrapped at the
        // right column count rather than flashing unwrapped. Bumping
        // `editor_epoch` synchronously also keeps the outgoing editor's
        // effects from writing stale places before teardown, and skipping it
        // when no code editor is mounted avoids resetting preview/picture
        // views.
        let avatar_url_map = floem::reactive::Memo::new(move |_| {
            let mut map = HashMap::<String, String>::new();
            state.pull_request.with(|p| {
                if let Some(p) = p.as_ref() {
                    if !p.author_avatar_url.is_empty() {
                        map.entry(p.author_login.clone())
                            .or_insert_with(|| p.author_avatar_url.clone());
                    }
                    for r in &p.requested_reviewers {
                        if !r.avatar_url.is_empty() {
                            map.entry(r.login.clone())
                                .or_insert_with(|| r.avatar_url.clone());
                        }
                    }
                }
            });
            state.issue.with(|i| {
                if let Some(i) = i.as_ref() {
                    if !i.author_avatar_url.is_empty() {
                        map.entry(i.author_login.clone())
                            .or_insert_with(|| i.author_avatar_url.clone());
                    }
                }
            });
            state.discussion.with(|d| {
                if let Some(d) = d.as_ref() {
                    for c in &d.comments {
                        if !c.user_avatar_url.is_empty() {
                            map.entry(c.user.clone())
                                .or_insert_with(|| c.user_avatar_url.clone());
                        }
                    }
                    for r in &d.reviews {
                        if !r.user_avatar_url.is_empty() {
                            map.entry(r.user.clone())
                                .or_insert_with(|| r.user_avatar_url.clone());
                        }
                    }
                    for c in &d.review_comments {
                        if !c.user_avatar_url.is_empty() {
                            map.entry(c.user.clone())
                                .or_insert_with(|| c.user_avatar_url.clone());
                        }
                    }
                }
            });
            state.issue_comments.with(|comments| {
                for c in comments.iter() {
                    if !c.user_avatar_url.is_empty() {
                        map.entry(c.user.clone())
                            .or_insert_with(|| c.user_avatar_url.clone());
                    }
                }
            });
            Arc::new(map)
        });
        state.avatar_url_map.set(Some(avatar_url_map));

        floem::reactive::Effect::new(move |before: Option<u32>| {
            let size = crate::theme::code_font_size().to_bits();
            if before.is_some_and(|prev| prev != size) {
                floem::reactive::Effect::batch(|| {
                    state.card_rows.set(HashMap::new());
                    if state.docs.with_untracked(Option::is_some) {
                        state.editor_epoch.update(|e| *e += 1);
                    }
                });
            }
            size
        });
        state
    }

    pub fn agents_open(&self) -> bool {
        self.agent_panel.with(AgentPanel::is_open)
    }

    pub fn bottom_tab_open(&self, tab: BottomTab) -> bool {
        match tab {
            BottomTab::Agents => self.agents_open(),
            BottomTab::References => self.references.with(Option::is_some) && self.in_code(),
            BottomTab::CallHierarchy => self.hierarchy.with(Option::is_some) && self.in_code(),
        }
    }

    fn in_code(&self) -> bool {
        !self.new_work_open.get() && super::showing_code(*self)
    }

    /// Closing a tab, or leaving Code, reveals the last available page.
    pub fn bottom_tab(&self) -> Option<BottomTab> {
        self.bottom_order
            .get()
            .into_iter()
            .find(|&tab| self.bottom_tab_open(tab))
    }

    pub fn agents_visible(&self) -> bool {
        self.bottom_tab() == Some(BottomTab::Agents)
    }

    pub fn select_bottom_tab(&self, tab: BottomTab) {
        self.bottom_order.update(|order| {
            let index = order.iter().position(|&t| t == tab).unwrap();
            order[..=index].rotate_right(1);
        });
    }

    /// Transcript retention also checks windows in the process of closing.
    pub fn agent_output(&self) -> Option<String> {
        match self.agent_panel.try_get_untracked()? {
            AgentPanel::Run(id) => Some(id),
            _ => None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.ready.get()
    }

    /// Move to a phase. A write of the same value would still rebuild the
    /// view, so it is skipped.
    pub fn set_phase(&self, phase: Phase) {
        if self.phase.get_untracked() != phase {
            self.phase.set(phase);
        }
    }

    /// Start opening something: the progress card, over whatever was
    /// showing, until the next Ready or Failed. Everything that belonged
    /// to the last checkout goes, so the next one's files are not shown
    /// under its name.
    pub fn begin(&self, message: &str) {
        // Opened any way but Back or Forward, the item opens as it was
        // left, not at the place a travel that never landed was after.
        if !self.quiet.get_untracked() {
            self.arrival.set(None);
        }
        self.new_work_step.set(None);
        self.reset_checkout();
        floem::reactive::Effect::batch(|| {
            // Whatever the last item still has on its way, a discussion or a
            // list of commits, must not land on the one being opened. Until
            // Ready says which item this is, there is none.
            self.item.set(None);
            self.preparing.set(Preparing::Working {
                message: message.into(),
                percent: None,
            });
            self.opening.set(true);
            self.set_phase(Phase::Preparing);
        });
    }

    /// Forget the open checkout: its files, tabs, threads and the rest.
    /// The item and `opening` are the caller's to set. Its pane is kept,
    /// for the next time it opens.
    fn reset_checkout(&self) {
        floem::reactive::Effect::batch(|| {
            self.remember_here();
            self.remember_pane();
            self.keep_page();
            self.refreshing.set(false);
            self.files_pending.set(None);
            self.files_reload.set(Vec::new());
            self.pull_request.set(None);
            self.upstream_changed.set(false);
            self.head_moved.set(None);
            self.ready.set(false);
            self.issue.set(None);
            self.issue_comments.set(Arc::new(Vec::new()));
            self.issue_events.set(Arc::new(Vec::new()));
            self.issue_closable.set(None);
            self.issue_reopenable.set(None);
            self.home.set(None);
            self.home_refreshing.set(false);
            self.fetched_at.set(None);
            self.item_refreshing.set(false);
            self.composer_close_reason.set(Default::default());
            self.close_menu.set(None);
            self.stale_head.set(None);
            self.offline.set(false);
            self.review_open.set(false);
            self.review_opener.set(None);
            self.review_tab.set(ReviewPopoverTab::YourReview);
            self.agent_panel.set(AgentPanel::Closed);
            self.bottom_order.set(BottomTab::ALL);
            self.agents_opener.set(None);
            self.details_open.set(false);
            self.details_opener.set(None);
            self.details_anchor.set(None);
            self.pending_labels.set(HashMap::new());
            self.review_launcher_draft.set(None);
            self.review_launcher_instructions.set(String::new());
            self.review_launcher_uncommitted.set(None);
            self.submit_review_summary_posted.set(false);
            self.submit_review_draft.set(String::new());
            self.submit_review_event.set(PullReviewEvent::Comment);
            self.submit_review_focused.set(false);
            self.submit_review_pending.set(None);
            self.submit_review_error.set(None);
            self.submit_review_outcome.set(None);
            self.submit_review_confirm_discard.set(false);
            self.submitted_reviews.set(Arc::new(Vec::new()));
            self.clear_historical_review();
            self.tab.set(ItemTab::Conversation);
            self.scope.set(Scope::Branch);
            self.scope_gen.set(None);
            self.checkout_navigation.set(None);
            self.threads_ready.set(false);
            self.initial_code.set(None);
            self.commits.set(Arc::new(Vec::new()));
            self.dirty.set(Dirt::default());
            self.since_head.set(None);
            self.last_run.set(crate::backend::LastRun::None);
            self.discussion.set(None);
            self.reactions.set(HashMap::new());
            self.reacting.set(HashSet::new());
            self.resolving.set(HashMap::new());
            self.suggestion_commits.set(HashMap::new());
            self.checks.set(None);
            self.pull_request_overview.set(None);
            self.pull_request_overview_loading.set(false);
            self.pull_request_overview_error.set(None);
            self.pull_request_status_generation.set(0);
            self.merge_pending.set(false);
            self.merge_error.set(None);
            self.merge_open.set(false);
            self.merge_attempt_id.set(None);
            self.pull_readiness.set(None);
            self.pull_bases.set(None);
            self.pull_step.set(None);
            self.pull_error.set(None);
            self.pull_reveal.set(false);
            self.draft_pending.set(None);
            self.state_pending.set(None);
            self.push_pending.set(false);
            self.push_error.set(None);
            self.update_pending.set(false);
            self.update_error.set(None);
            self.rebase_pending.set(false);
            self.resolving_conflicts.set(false);
            self.describing.set(false);
            self.description_error.set(None);
            self.description_offer.set(None);
            self.issue_closing.set(false);
            self.issue_error.set(None);
            self.issue_drafting.set(false);
            self.issue_draft_error.set(None);
            self.issue_draft_offer.set(None);
            self.viewed.set(Arc::new(std::collections::HashSet::new()));
            // Only written when they change: the open editor rebuilds its
            // document on either, and it is about to go.
            if !self.whole.with_untracked(HashSet::is_empty) {
                self.whole.set(HashSet::new());
            }
            if !self.reveals.with_untracked(HashMap::is_empty) {
                self.reveals.set(HashMap::new());
            }
            self.conversation_scroll.set(0.0);
            self.conversation_unbuilt.set(usize::MAX);
            self.description_expanded.set(false);
            self.file_places.set(HashMap::new());
            self.pending_reveals.set(Vec::new());
            self.references.set(None);
            self.goto.set(None);
            self.hierarchy.set(None);
            self.hierarchy_ask.set(None);
            self.pending_calls.set(Vec::new());
            self.pending_jump.set(None);
            self.pending_jump_base.set(false);
            self.jump_card.set(None);
            self.jump_base.set(false);
            self.changed_files.set(Arc::new(Vec::new()));
            self.tree.set(Arc::new(Vec::new()));
            self.tabs.set(Vec::new());
            self.active.set(None);
            self.files.set(HashMap::new());
            self.loading.set(HashSet::new());
            self.changed_only.set(true);
            self.lsp_status.set(ServerStatuses::default());
            self.comment_threads.set(Arc::new(Vec::new()));
            self.test_threads
                .set(Arc::new(std::collections::BTreeSet::new()));
            self.comment_filter.set(CommentFilter::All);
            self.settled_findings.set(HashSet::new());
            self.duplicate_findings.set(HashSet::new());
            self.composer.set(None);
            self.sent_composer.set(None);
            self.selection.set(None);
            self.selection_base.set(None);
            self.focus_card.set(None);
            self.pending_focus_card.set(None);
            self.pending_focus_message.set(None);
            self.notified.set(None);
            self.confirm_thread.set(None);
            self.confirm_comment.set(None);
            // The rows are the next item's cards' to fill; whether a card is
            // open is the reader's and stays, as `collapsed_cards` says.
            self.card_rows.set(HashMap::new());
            self.hovered_line.set(None);
            self.hovered_base.set(false);
            self.hovered_by.set(None);
            self.composer_focused.set(false);
            self.composer_draft.set(String::new());
            self.composer_confirming.set(false);
            self.posting.set(None);
            self.composer_error.set(None);
            self.expanded.set(std::collections::HashSet::new());
            self.scroll_to_row.set(None);
            self.editor_epoch.update(|e| *e += 1);
            self.docs.set(None);
            self.pointer_symbol.set(None);
            self.hover.set(None);
            self.clear_highlights();
            self.symbols.set(HashMap::new());
            self.last_position.set(None);
            self.last_position_base.set(false);
            // The names were looked up in this checkout's worktree.
            self.names.set(HashMap::new());
            self.pending_names.set(Vec::new());
            self.pending_open.set(None);
            self.pending_scope.set(None);
            // The bar goes with the files it was over; what it was looking
            // for stays, for the next item.
            self.find_open.set(false);
            self.find_focused.set(false);
            self.find_focus.set(false);
            self.find_current.set(None);
            self.find_error.set(None);
            if !self.find_matches.with_untracked(|m| m.is_empty()) {
                self.find_matches.set(Arc::new(Vec::new()));
            }
            self.conversation_find_open.set(false);
            // Cmd-P's palette goes too; what each item had open stays.
            self.go_to.reset();
            self.search.reset();
            // And an `@`'s list, with the people GitHub found in the item's
            // repository.
            self.mentions.reset();
        });
    }

    /// Prepare to install an accepted live result. Agent history navigation
    /// keeps the prior owner visible while its new owner is resolving, so a
    /// cross-item result must clear that owner's checkout at commit time.
    pub(crate) fn prepare_ready_for(&self, item_id: &str) {
        self.refreshing.set(false);
        self.item_refreshing.set(false);
        if self
            .item
            .with_untracked(|item| item.as_ref().is_some_and(|item| item.id != item_id))
        {
            self.reset_checkout();
        } else {
            // A fresh live checkout always gets a fresh language server. Its
            // status event follows Ready and names the same navigation.
            self.lsp_status.set(ServerStatuses::default());
        }
    }

    /// Optimistically select an immutable review while retaining the last
    /// stable live or historical view. Repeated clicks do not replace the
    /// original rollback point with another optimistic selection.
    pub fn begin_historical_review(
        &self,
        navigation_id: Option<u64>,
        summary: ReviewGroupSummary,
        request_id: u64,
    ) {
        self.begin_historical_review_rollback(navigation_id);
        self.historical_review.set(Some(summary));
        self.historical_review_request.set(Some(request_id));
        self.historical_findings.set(None);
        self.threads_ready.set(false);
    }

    /// Capture the stable view before a history target whose summary has not
    /// been resolved yet, as with navigation from a reviewer child.
    pub(crate) fn begin_historical_review_rollback(&self, navigation_id: Option<u64>) {
        if self
            .historical_review_rollback
            .with_untracked(Option::is_none)
        {
            self.historical_review_rollback
                .set(Some(HistoricalReviewRollback {
                    navigation_id,
                    review: self.historical_review.get_untracked(),
                    request_id: self.historical_review_request.get_untracked(),
                    findings: self.historical_findings.get_untracked(),
                }));
        }
    }

    /// A PR can show its conversation before it has files. Only follow a
    /// code link once, after the checkout is installed and the pane restored.
    /// Thread links also wait for the item's threads so filters, fold state,
    /// and inline cards are present before jumping.
    pub(crate) fn checkout_ready(&self, navigation_id: u64) {
        self.checkout_navigation.set(Some(navigation_id));
        let wait_for_threads = self.initial_code.with_untracked(|pending| {
            matches!(
                pending,
                Some((
                    id,
                    crate::windows::CheckoutLink::Code(CodeLink::Thread { .. })
                )) if *id == navigation_id
            ) && !self.threads_ready.get_untracked()
        });
        if wait_for_threads {
            return;
        }
        if let Some((id, link)) = self.initial_code.try_update(Option::take).flatten() {
            if id == navigation_id {
                self.quietly(|| link.show(*self));
            }
        }
    }

    /// Mark this checkout's threads loaded and follow a deferred thread link
    /// once both the checkout and its threads are ready.
    pub(crate) fn threads_arrived(&self) {
        self.threads_ready.set(true);
        let Some(navigation_id) = self.checkout_navigation.get_untracked() else {
            return;
        };
        let ready = self.initial_code.with_untracked(|pending| {
            matches!(
                pending,
                Some((
                    id,
                    crate::windows::CheckoutLink::Code(CodeLink::Thread { .. })
                )) if *id == navigation_id
            )
        });
        if ready {
            if let Some((_, link)) = self.initial_code.try_update(Option::take).flatten() {
                self.quietly(|| link.show(*self));
            }
        }
    }

    /// The engine can answer file queries once the selection has settled.
    pub(crate) fn confirmed_checkout(&self) -> Option<u64> {
        if self.historical_review_rollback.with(Option::is_some) {
            return None;
        }
        self.checkout_navigation.get()
    }

    /// The selected request is now the stable baseline for any later switch.
    pub fn finish_historical_review(&self, findings: Arc<Vec<ReviewFindingSummary>>) {
        self.historical_findings.set(Some(findings));
        self.historical_review_rollback.set(None);
    }

    /// Restore the stable view captured by the first optimistic selection.
    /// With no captured baseline, failure falls back to the live view.
    pub(crate) fn rollback_historical_review(&self) -> Option<HistoricalReviewRollback> {
        let rollback = self.historical_review_rollback.get_untracked();
        if let Some(rollback) = rollback.as_ref() {
            self.historical_review.set(rollback.review.clone());
            self.historical_review_request.set(rollback.request_id);
            self.historical_findings.set(rollback.findings.clone());
        } else {
            self.historical_review.set(None);
            self.historical_review_request.set(None);
            self.historical_findings.set(None);
        }
        self.historical_review_rollback.set(None);
        rollback
    }

    /// Return to a live/current context and discard any optimistic rollback.
    pub fn clear_historical_review(&self) {
        self.historical_review.set(None);
        self.historical_review_request.set(None);
        self.historical_findings.set(None);
        self.historical_review_rollback.set(None);
    }

    /// Show Conversation or Code. Code with no file open opens none, and
    /// the pane says so; the item's first visit to Code asks for the tree
    /// beside it, to pick one from.
    pub fn show_tab(&self, tab: ItemTab) {
        if tab == ItemTab::Code && !self.code_seen.get_untracked() {
            self.code_seen.set(true);
            self.tree_wanted.set(true);
        }
        // A write of the same value would still rebuild the pane.
        if self.tab.get_untracked() != tab {
            self.remember_here();
            self.tab.set(tab);
        }
    }

    /// Whether the open item has a checkout, and so files to open, or
    /// is a pull request whose checkout is on its way, or is an issue
    /// reading the default branch. Tracked.
    pub fn has_files(&self) -> bool {
        self.files_pending.with(Option::is_some)
            || self.home.with(Option::is_some)
            || self
                .item
                .with(|i| i.as_ref().is_some_and(|i| i.checkout.is_some()))
    }

    /// Where the open item's files are on disk: its checkout, or the home
    /// an issue reads. Tracked.
    pub fn files_root(&self) -> Option<std::path::PathBuf> {
        self.item
            .with(|i| {
                i.as_ref()
                    .and_then(|i| i.checkout.as_ref().map(|c| c.path.clone()))
            })
            .or_else(|| self.home.with(|h| h.as_ref().map(|h| h.path.clone())))
    }

    /// Keep the open item's pane for the next time it opens.
    fn remember_pane(&self) {
        let Some(id) = self
            .item
            .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
        else {
            return;
        };
        // A comment already on its way can post while the reader is away.
        // Only keep text they can still edit.
        let composer = self.composer.get_untracked().and_then(|composer| {
            let draft = self.composer_draft.get_untracked();
            if draft.trim().is_empty()
                || floem::reactive::Effect::untrack(|| self.posting_from(composer.opening))
            {
                return None;
            }
            Some((composer, draft))
        });
        let composer_close_reason = if self
            .posting
            .with_untracked(|p| p.as_ref().is_some_and(|p| p.closing))
        {
            Default::default()
        } else {
            self.composer_close_reason.get_untracked()
        };
        // A review already on its way can submit while the reader is away.
        // Only keep an unsent summary or verdict they can still edit.
        let review_draft = if self.submit_review_pending.with_untracked(Option::is_some)
            || self.submit_review_summary_posted.get_untracked()
        {
            None
        } else {
            let body = self.submit_review_draft.get_untracked();
            let body = if body.trim().is_empty() {
                String::new()
            } else {
                body
            };
            let event = self.submit_review_event.get_untracked();
            (!body.is_empty() || event != PullReviewEvent::Comment)
                .then_some(ReviewDraft { body, event })
        };
        let pane = Pane {
            tab: self.tab.get_untracked(),
            tabs: self.tabs.get_untracked(),
            active: self.active.get_untracked(),
            whole: self.whole.get_untracked(),
            conversation_scroll: self.conversation_scroll.get_untracked(),
            conversation_unbuilt: self.conversation_unbuilt.get_untracked(),
            description_expanded: self.description_expanded.get_untracked(),
            composer,
            composer_close_reason,
            review_draft,
            file_places: self.file_places.get_untracked(),
            code_seen: self.code_seen.get_untracked(),
        };
        self.panes.update(|panes| {
            panes.insert(id, pane);
        });
    }

    /// Put back the pane the open item was last left with, or Conversation
    /// alone the first time it opens. Answers the files its tabs hold, the
    /// active one first, which are loading as it returns: the caller asks
    /// the backend for them.
    pub fn restore_pane(&self) -> Vec<String> {
        let id = self
            .item
            .with_untracked(|i| i.as_ref().map(|i| i.id.clone()));
        let pane = id
            .as_ref()
            .and_then(|id| self.panes.try_update(|panes| panes.remove(id)))
            .flatten()
            .unwrap_or_default();
        let mut paths: Vec<String> = pane.tabs.iter().map(|t| t.path.clone()).collect();
        if let Some(at) = pane
            .active
            .as_ref()
            .and_then(|active| paths.iter().position(|p| p == active))
        {
            let active = paths.remove(at);
            paths.insert(0, active);
        }
        // One rebuild of a pane on screen, not one for each write.
        floem::reactive::Effect::batch(|| {
            self.tab.set(pane.tab);
            self.tabs.set(pane.tabs);
            self.active.set(pane.active);
            self.cursor_line.set(0);
            if !pane.whole.is_empty() {
                self.whole.set(pane.whole);
            }
            self.conversation_scroll.set(pane.conversation_scroll);
            self.conversation_unbuilt.set(pane.conversation_unbuilt);
            self.description_expanded.set(pane.description_expanded);
            if let Some((mut composer, draft)) = pane.composer {
                composer.restored = true;
                // A snippet editor's fallback to the page composer only runs on
                // unmount; restoring into Conversation's composer directly keeps
                // line drafts visible even if the host snippet is folded or gone.
                composer.snippet = None;
                let thread_id = composer.thread_id.clone();
                self.composer_draft.set(draft);
                self.composer.set(Some(composer));
                if let Some(thread_id) = thread_id {
                    self.ensure_composer_thread_visible(&thread_id);
                }
            }
            self.composer_close_reason.set(pane.composer_close_reason);
            if let Some(review_draft) = pane.review_draft {
                self.submit_review_draft.set(review_draft.body);
                self.submit_review_event.set(review_draft.event);
                self.submit_review_generation.update(|n| *n += 1);
            }
            self.file_places.set(pane.file_places);
            self.code_seen.set(pane.code_seen);
            self.tree_wanted.set(false);
            if !paths.is_empty() {
                self.loading
                    .update(|loading| loading.extend(paths.iter().cloned()));
            }
        });
        // Back or Forward opened the item for a place on it: there, over
        // the pane as it was left.
        if let Some(place) = self.arrival.get_untracked().filter(|p| p.item == id) {
            self.arrival.set(None);
            self.go_to_spot(place.spot);
        }
        paths
    }

    /// Whether what shows is an item in full: not a pull request still
    /// waiting on its files, nor a retained review read in place of the
    /// live one.
    fn is_whole(&self) -> bool {
        self.ready.get_untracked()
            && matches!(self.phase.get_untracked(), Phase::Ready | Phase::Issue)
            && self.files_pending.with_untracked(Option::is_none)
            && self.historical_review.with_untracked(Option::is_none)
    }

    /// Keep the open item's page, if it is whole, for the next time it
    /// opens.
    fn keep_page(&self) {
        if !self.is_whole() {
            return;
        }
        let phase = self.phase.get_untracked();
        let Some(item) = self.item.get_untracked() else {
            return;
        };
        let id = item.id.clone();
        // Capture the paths that must stay cached once this page ages past
        // `FULL_KEPT_PAGES` (open tabs, active file, and comment anchors),
        // while keeping all loaded files intact for the most recent reviews.
        let essential_files: HashSet<String> = self
            .tabs
            .with_untracked(|tabs| tabs.iter().map(|t| t.path.clone()).collect::<HashSet<_>>())
            .into_iter()
            .chain(self.active.get_untracked())
            .chain(self.comment_threads.with_untracked(|threads| {
                threads
                    .iter()
                    .filter_map(|t| t.anchor.as_ref().map(|a| a.path.clone()))
                    .collect::<Vec<_>>()
            }))
            .collect();
        let page = Page {
            phase,
            item,
            pull_request: self.pull_request.get_untracked(),
            issue: self.issue.get_untracked(),
            issue_comments: self.issue_comments.get_untracked(),
            issue_events: self.issue_events.get_untracked(),
            issue_closable: self.issue_closable.get_untracked(),
            issue_reopenable: self.issue_reopenable.get_untracked(),
            home: self.home.get_untracked(),
            fetched_at: self.fetched_at.get_untracked(),
            stale_head: self.stale_head.get_untracked(),
            offline: self.offline.get_untracked(),
            scope: self.scope.get_untracked(),
            scope_gen: self.scope_gen.get_untracked(),
            commits: self.commits.get_untracked(),
            dirty: self.dirty.get_untracked(),
            since_head: self.since_head.get_untracked(),
            last_run: self.last_run.get_untracked(),
            discussion: self.discussion.get_untracked(),
            reactions: self.reactions.get_untracked(),
            submitted_reviews: self.submitted_reviews.get_untracked(),
            checks: self.checks.get_untracked(),
            pull_request_overview: self.pull_request_overview.get_untracked(),
            viewed: self.viewed.get_untracked(),
            reveals: self.reveals.get_untracked(),
            changed_files: self.changed_files.get_untracked(),
            tree: self.tree.get_untracked(),
            changed_only: self.changed_only.get_untracked(),
            expanded: self.expanded.get_untracked(),
            files: self.files.get_untracked(),
            essential_files: Some(essential_files),
            comment_threads: self.comment_threads.get_untracked(),
            test_threads: self.test_threads.get_untracked(),
            symbols: self.symbols.get_untracked(),
            // In-flight lookups belong to the navigation we are leaving; drop
            // them so returning to this kept page asks again instead of waiting
            // on a token whose answer will never land.
            names: self.names.with_untracked(|names| {
                names
                    .iter()
                    .filter(|(_, named)| !matches!(named, Named::Asked(_)))
                    .map(|(key, named)| (key.clone(), named.clone()))
                    .collect()
            }),
        };
        self.pages.update(|pages| {
            pages.retain(|(kept, _)| *kept != id);
            pages.push((id, std::rc::Rc::new(page)));
            if pages.len() > KEPT_PAGES {
                pages.remove(0);
            }
            let trim_before = pages.len().saturating_sub(FULL_KEPT_PAGES);
            for (_, kept) in &mut pages[..trim_before] {
                if let Some(page) = std::rc::Rc::get_mut(kept) {
                    page.trim_nonessential_files();
                }
            }
        });
    }

    /// Drop an item's kept page: it is archived, say, and its checkout
    /// has to be made again before anything of it can show.
    pub fn forget_page(&self, item_id: &str) {
        self.forget_pages_where(|kept| kept == item_id);
    }

    /// Drop any kept pages matching `predicate`.
    pub fn forget_pages_where(&self, predicate: impl Fn(&str) -> bool) {
        if self
            .pages
            .with_untracked(|pages| pages.iter().any(|(kept, _)| predicate(kept)))
        {
            self.pages
                .update(|pages| pages.retain(|(kept, _)| !predicate(kept)));
        }
    }

    /// Start opening a known item. One whose page is kept shows it at
    /// once, on its pane, in place of the progress card, and what the
    /// backend answers lands over it as it does on an item opened again
    /// while it shows. Any other gets the card, as `begin` puts it up,
    /// and so does the one showing.
    pub fn begin_item(&self, item_id: &str, message: &str) {
        // The item showing, asked for again, is read again under the
        // card: Check again has to be seen to do something.
        let showing = self
            .item
            .with_untracked(|i| i.as_ref().is_some_and(|i| i.id == item_id));
        let kept = self
            .pages
            .with_untracked(|pages| pages.iter().any(|(kept, _)| kept == item_id));
        if showing || !kept {
            self.begin(message);
            return;
        }
        floem::reactive::Effect::batch(|| {
            if !self.quiet.get_untracked() {
                self.arrival.set(None);
            }
            self.new_work_step.set(None);
            self.reset_checkout();
            let page = self
                .pages
                .try_update(|pages| {
                    let at = pages.iter().position(|(kept, _)| kept == item_id)?;
                    Some(pages.remove(at).1)
                })
                .flatten();
            let Some(page) = page else {
                self.item.set(None);
                self.preparing.set(Preparing::Working {
                    message: message.into(),
                    percent: None,
                });
                self.opening.set(true);
                self.set_phase(Phase::Preparing);
                return;
            };
            let phase = page.phase;
            match std::rc::Rc::try_unwrap(page) {
                Ok(page) => {
                    self.item.set(Some(page.item));
                    self.pull_request.set(page.pull_request);
                    self.issue.set(page.issue);
                    self.issue_comments.set(page.issue_comments);
                    self.issue_events.set(page.issue_events);
                    self.issue_closable.set(page.issue_closable);
                    self.issue_reopenable.set(page.issue_reopenable);
                    self.home.set(page.home);
                    self.fetched_at.set(page.fetched_at);
                    self.stale_head.set(page.stale_head);
                    self.offline.set(page.offline);
                    self.scope.set(page.scope);
                    self.scope_gen.set(page.scope_gen);
                    self.commits.set(page.commits);
                    self.dirty.set(page.dirty);
                    self.since_head.set(page.since_head);
                    self.last_run.set(page.last_run);
                    self.reactions.set(page.reactions);
                    self.submitted_reviews.set(page.submitted_reviews);
                    self.discussion.set(page.discussion);
                    self.checks.set(page.checks);
                    self.pull_request_overview.set(page.pull_request_overview);
                    self.viewed.set(page.viewed);
                    self.reveals.set(page.reveals);
                    self.expanded.set(page.expanded);
                    self.changed_files.set(page.changed_files);
                    self.tree.set(page.tree);
                    self.changed_only.set(page.changed_only);
                    self.files.set(page.files);
                    self.comment_threads.set(page.comment_threads);
                    self.test_threads.set(page.test_threads);
                    self.symbols.set(page.symbols);
                    self.names.set(page.names);
                }
                Err(page) => {
                    self.item.set(Some(page.item.clone()));
                    self.pull_request.set(page.pull_request.clone());
                    self.issue.set(page.issue.clone());
                    self.issue_comments.set(page.issue_comments.clone());
                    self.issue_events.set(page.issue_events.clone());
                    self.issue_closable.set(page.issue_closable);
                    self.issue_reopenable.set(page.issue_reopenable);
                    self.home.set(page.home.clone());
                    self.fetched_at.set(page.fetched_at);
                    self.stale_head.set(page.stale_head.clone());
                    self.offline.set(page.offline);
                    self.scope.set(page.scope.clone());
                    self.scope_gen.set(page.scope_gen);
                    self.commits.set(page.commits.clone());
                    self.dirty.set(page.dirty);
                    self.since_head.set(page.since_head.clone());
                    self.last_run.set(page.last_run.clone());
                    self.reactions.set(page.reactions.clone());
                    self.submitted_reviews.set(page.submitted_reviews.clone());
                    self.discussion.set(page.discussion.clone());
                    self.checks.set(page.checks.clone());
                    self.pull_request_overview
                        .set(page.pull_request_overview.clone());
                    self.viewed.set(page.viewed.clone());
                    self.reveals.set(page.reveals.clone());
                    self.expanded.set(page.expanded.clone());
                    self.changed_files.set(page.changed_files.clone());
                    self.tree.set(page.tree.clone());
                    self.changed_only.set(page.changed_only);
                    self.files.set(page.files.clone());
                    self.comment_threads.set(page.comment_threads.clone());
                    self.test_threads.set(page.test_threads.clone());
                    self.symbols.set(page.symbols.clone());
                    self.names.set(page.names.clone());
                }
            }
            // The tabs whose files were never read wait for the open, which
            // asks for them; the rest show as they were. Must run after
            // `self.item` and `self.files` are installed.
            let unread: Vec<String> = self.files.with_untracked(|files| {
                self.restore_pane()
                    .into_iter()
                    .filter(|path| !files.contains_key(path))
                    .collect()
            });
            self.loading.set(unread.iter().cloned().collect());
            self.files_reload.set(unread);
            self.preparing.set(Preparing::Idle);
            self.opening.set(true);
            self.refreshing.set(true);
            self.ready.set(true);
            self.set_phase(phase);
        });
    }

    /// Whether the open item is this one.
    pub fn is_item(&self, id: &str) -> bool {
        self.item.with(|i| i.as_ref().is_some_and(|i| i.id == id))
    }

    /// Record the backend attempt that owns the review submission UI. An
    /// older result can still enter the timeline, but must not settle this
    /// surface once a newer attempt owns it.
    pub fn begin_submit_review(&self, attempt_id: u64) {
        self.submit_review_pending.set(Some(attempt_id));
        self.submit_review_error.set(None);
        self.submit_review_outcome.set(None);
        self.submit_review_confirm_discard.set(false);
    }

    /// Install the confirmed review even after navigation. Only the attempt
    /// that owns the form may close it or consume its summary and verdict.
    pub fn finish_submit_review(
        &self,
        attempt_id: u64,
        review: Option<Review>,
        outcome: ReviewFormOutcome,
    ) -> bool {
        let pending = self.submit_review_pending.get_untracked();
        let owns_surface = pending == Some(attempt_id);
        // `None` means the item was left and reopened while the backend kept
        // this attempt alive. A different id means a newer submission now
        // owns the surface. In both cases the durable review still belongs in
        // the timeline, without disturbing that fresh draft or attempt.
        if owns_surface {
            self.submit_review_pending.set(None);
            self.submit_review_confirm_discard.set(false);
            self.submit_review_error.set(None);
            match outcome {
                ReviewFormOutcome::Partial {
                    reason,
                    summary_posted,
                } => {
                    if summary_posted {
                        self.submit_review_summary_posted.set(true);
                        self.submit_review_draft.set(String::new());
                        self.submit_review_generation.update(|n| *n += 1);
                    }
                    self.submit_review_outcome.set(Some(reason));
                }
                ReviewFormOutcome::DraftsRemain(message) => {
                    self.submit_review_outcome.set(Some(message));
                }
                ReviewFormOutcome::Submitted => {
                    self.submit_review_summary_posted.set(false);
                    self.submit_review_draft.set(String::new());
                    self.submit_review_event.set(PullReviewEvent::Comment);
                    self.submit_review_outcome.set(None);
                    self.review_open.set(false);
                    self.review_tab.set(ReviewPopoverTab::YourReview);
                    self.submit_review_focused.set(false);
                }
            }
        }

        if let Some(review) = review {
            self.submitted_reviews.update(|reviews| {
                let reviews = Arc::make_mut(reviews);
                match reviews.iter_mut().find(|known| known.id == review.id) {
                    Some(known) => *known = review.clone(),
                    None => reviews.push(review.clone()),
                }
            });
            self.discussion.update(|discussion| {
                let Some(current) = discussion.as_ref() else {
                    return;
                };
                let mut current = (**current).clone();
                match current
                    .reviews
                    .iter_mut()
                    .find(|known| known.id == review.id)
                {
                    Some(known) => *known = review.clone(),
                    None => current.reviews.push(review.clone()),
                }
                *discussion = Some(Arc::new(current));
            });
        }

        if owns_surface && !self.review_open.get_untracked() {
            if let Some(opener) = self.review_opener.get_untracked() {
                opener.request_focus();
            }
            self.review_opener.set(None);
        }
        owns_surface
    }

    pub fn fail_submit_review(&self, attempt_id: u64, message: String) -> bool {
        if self.submit_review_pending.get_untracked() != Some(attempt_id) {
            return false;
        }
        self.submit_review_pending.set(None);
        self.submit_review_error.set(Some(message));
        true
    }

    /// Merge locally confirmed reviews into a fetched discussion only when
    /// that snapshot does not contain their id. A newer server-side state
    /// (for example a dismissed review) wins when it is present.
    pub fn with_submitted_reviews(&self, discussion: Arc<Discussion>) -> Arc<Discussion> {
        let submitted = self.submitted_reviews.get_untracked();
        if submitted.is_empty()
            || submitted
                .iter()
                .all(|review| discussion.reviews.iter().any(|known| known.id == review.id))
        {
            return discussion;
        }
        let mut merged = (*discussion).clone();
        for review in submitted.iter() {
            if !merged.reviews.iter().any(|known| known.id == review.id) {
                merged.reviews.push(review.clone());
            }
        }
        Arc::new(merged)
    }

    /// The reactions on the subject `target` names by its `RemoteId`, as
    /// the pills draw them. Tracked.
    pub fn reactions_of(&self, target: &str) -> Reactions {
        self.reactions
            .with(|m| m.get(target).cloned())
            .unwrap_or_default()
    }

    /// Whether a reaction of this kind on this subject is with GitHub.
    pub fn is_reacting(&self, target: &str, kind: ReactionKind) -> bool {
        self.reacting
            .with(|r| r.contains(&(target.to_string(), kind)))
    }

    /// Take the reactions a discussion or an issue landed with. A subject
    /// with a toggle in flight keeps what the reader sees: the answer to
    /// the toggle settles it, and an older read must not.
    pub fn install_reactions<'a>(&self, read: impl IntoIterator<Item = (&'a str, &'a Reactions)>) {
        let in_flight: HashSet<String> = self
            .reacting
            .with_untracked(|r| r.iter().map(|(id, _)| id.clone()).collect());
        self.reactions.update(|m| {
            for (id, reactions) in read {
                if id.is_empty() || in_flight.contains(id) {
                    continue;
                }
                m.insert(id.to_string(), reactions.clone());
            }
        });
    }

    /// An issue's reactions: the body's and each comment's.
    pub fn install_issue_reactions(&self, issue: &Issue, comments: &[IssueComment]) {
        self.install_reactions(
            issue
                .target_key()
                .map(|k| (k, &issue.reactions))
                .into_iter()
                .chain(
                    comments
                        .iter()
                        .filter_map(|c| c.target_key().map(|k| (k, &c.reactions))),
                ),
        );
    }

    /// The reader's reaction, toggled where it is shown before GitHub is
    /// asked: what to ask, or `None` while an earlier ask on the same pill
    /// is unanswered.
    pub fn toggle_reaction(&self, target: &str, kind: ReactionKind) -> Option<bool> {
        let busy = self
            .reacting
            .with_untracked(|r| r.contains(&(target.to_string(), kind)));
        if target.is_empty() || busy {
            return None;
        }
        let add = !self
            .reactions
            .with_untracked(|m| m.get(target).is_some_and(|r| r.viewer_reacted(kind)));
        self.reacting.update(|r| {
            r.insert((target.to_string(), kind));
        });
        self.reactions.update(|m| {
            m.entry(target.to_string()).or_default().toggle(kind, add);
        });
        Some(add)
    }

    /// GitHub's answer to a toggle: the subject's reactions as it has them.
    pub fn settle_reaction(&self, target: &str, kind: ReactionKind, reactions: Reactions) {
        self.reacting.update(|r| {
            r.remove(&(target.to_string(), kind));
        });
        self.reactions.update(|m| {
            m.insert(target.to_string(), reactions);
        });
    }

    /// GitHub's refusal of a toggle: the pill goes back to what it showed.
    pub fn revert_reaction(&self, target: &str, kind: ReactionKind, add: bool) {
        self.reacting.update(|r| {
            r.remove(&(target.to_string(), kind));
        });
        self.reactions.update(|m| {
            if let Some(reactions) = m.get_mut(target) {
                reactions.toggle(kind, !add);
            }
        });
    }

    /// Read edit and delete permissions from the source row behind a projected
    /// thread message. Issue notes, pull request notes and inline comments are
    /// delivered separately; the thread alone does not carry those rights.
    pub fn thread_comment_rights(&self, target: &str) -> Option<(bool, bool)> {
        if target.is_empty() {
            return None;
        }
        let note_rights = |notes: &[IssueComment]| {
            notes
                .iter()
                .find(|c| c.matches_target(target))
                .map(|c| (c.viewer_can_update, c.viewer_can_delete))
        };
        self.issue_comments
            .with(|notes| note_rights(notes))
            .or_else(|| {
                self.discussion.with(|discussion| {
                    let d = discussion.as_ref()?;
                    note_rights(&d.comments).or_else(|| {
                        d.review_comments
                            .iter()
                            .find(|c| c.matches_target(target))
                            .map(|c| (c.viewer_can_update, c.viewer_can_delete))
                    })
                })
            })
    }

    /// Where what has this `RemoteId` on the forge is shown: the description,
    /// a review's summary, a comment in the conversation or on a line.
    /// `None` when nothing shown has it, or when nothing shown places it: a
    /// message of a thread on no line that the discussion has none of.
    pub fn github_comment_place(&self, target: &str) -> Option<CommentPlace> {
        if target.is_empty() {
            return None;
        }
        if self
            .issue
            .with_untracked(|i| i.as_ref().is_some_and(|i| i.matches_target(target)))
        {
            return Some(CommentPlace::IssueBody);
        }
        if self
            .issue_comments
            .with_untracked(|comments| comments.iter().any(|c| c.matches_target(target)))
        {
            return Some(CommentPlace::Conversation);
        }
        self.discussion
            .with_untracked(|d| d.as_ref()?.place_of(target))
            .or_else(|| {
                self.comment_threads.with_untracked(|threads| {
                    let thread = threads
                        .iter()
                        .find(|t| t.messages.iter().any(|m| m.matches_target(target)))?;
                    // A remote message the discussion does not have yet, a
                    // reply just posted, is where the rest of its thread
                    // is: on a line when the thread is, and otherwise where
                    // the discussion has another of its messages, on a file
                    // or in the conversation.
                    if thread.anchor.is_some() {
                        return Some(CommentPlace::Line);
                    }
                    self.discussion.with_untracked(|d| {
                        let d = d.as_ref()?;
                        thread
                            .messages
                            .iter()
                            .filter_map(|m| m.remote_id.as_ref())
                            .find_map(|id| d.place_of(id.as_str()))
                    })
                })
            })
    }

    /// Show `body` for what the reader is editing on GitHub, before
    /// GitHub answers, wherever it is shown.
    pub fn rewrite_github_comment(&self, target: &str, body: &str) {
        if target.is_empty() {
            return;
        }
        if self
            .issue
            .with_untracked(|i| i.as_ref().is_some_and(|i| i.matches_target(target)))
        {
            self.issue.update(|i| {
                if let Some(i) = i {
                    Arc::make_mut(i).body = body.to_string();
                }
            });
        }
        if self
            .issue_comments
            .with_untracked(|comments| comments.iter().any(|c| c.matches_target(target)))
        {
            self.issue_comments.update(|comments| {
                for c in Arc::make_mut(comments)
                    .iter_mut()
                    .filter(|c| c.matches_target(target))
                {
                    c.body = body.to_string();
                }
            });
        }
        if self
            .discussion
            .with_untracked(|d| d.as_ref().is_some_and(|d| d.place_of(target).is_some()))
        {
            self.discussion.update(|d| {
                if let Some(d) = d {
                    Arc::make_mut(d).set_body(&perch_core::RemoteId::new(target), body);
                }
            });
        }
        let holds = |t: &CommentThread| t.messages.iter().any(|m| m.matches_target(target));
        if self
            .comment_threads
            .with_untracked(|threads| threads.iter().any(holds))
        {
            self.comment_threads.update(|threads| {
                for m in Arc::make_mut(threads)
                    .iter_mut()
                    .flat_map(|t| t.messages.iter_mut())
                    .filter(|m| m.matches_target(target))
                {
                    m.body = body.to_string();
                }
            });
        }
    }

    /// Take a comment the reader is deleting on GitHub out of what is
    /// shown, before GitHub answers. One in the conversation leaves a line
    /// in the timeline where it was, `actor` deleting it, as GitHub's own
    /// timeline will. One on a line goes from its thread, and the thread
    /// with it when nothing else was under it. Where the comment was, or
    /// `None`, with nothing taken out, when nothing shown has that id or
    /// places it (see `github_comment_place`).
    pub fn take_out_github_comment(&self, target: &str, actor: &str) -> Option<CommentPlace> {
        let place = self.github_comment_place(target)?;
        if !matches!(
            place,
            CommentPlace::Conversation | CommentPlace::Line | CommentPlace::FileComment
        ) {
            return None;
        }
        let deletion = |author: String| {
            PullEvent::new(
                PullEventKind::CommentDeleted { author },
                jiff::Timestamp::now(),
                actor,
            )
        };
        let issue_author = self.issue_comments.with_untracked(|comments| {
            comments
                .iter()
                .find(|c| c.matches_target(target))
                .map(|c| c.user.clone())
        });
        if let Some(author) = issue_author {
            self.issue_comments
                .update(|comments| Arc::make_mut(comments).retain(|c| !c.matches_target(target)));
            self.issue_events
                .update(|events| Arc::make_mut(events).push(deletion(author)));
        }
        let in_discussion = self.discussion.with_untracked(|d| {
            d.as_ref().and_then(|d| {
                let author = d
                    .comments
                    .iter()
                    .find(|c| c.matches_target(target))
                    .map(|c| c.user.clone());
                let line = d.review_comments.iter().any(|c| c.matches_target(target));
                (author.is_some() || line).then_some(author)
            })
        });
        if let Some(author) = in_discussion {
            self.discussion.update(|d| {
                if let Some(d) = d {
                    let d = Arc::make_mut(d);
                    d.comments.retain(|c| !c.matches_target(target));
                    d.review_comments.retain(|c| !c.matches_target(target));
                    if let Some(author) = author {
                        d.events.push(deletion(author));
                    }
                }
            });
        }
        let holds = |t: &CommentThread| t.messages.iter().any(|m| m.matches_target(target));
        if self
            .comment_threads
            .with_untracked(|threads| threads.iter().any(holds))
        {
            self.comment_threads.update(|threads| {
                let threads = Arc::make_mut(threads);
                threads.retain_mut(|t| {
                    if !holds(t) {
                        return true;
                    }
                    t.messages.retain(|m| !m.matches_target(target));
                    !t.messages.is_empty()
                });
            });
        }
        Some(place)
    }

    /// Whether the review view should be on screen at all.
    pub fn is_showing(&self) -> bool {
        self.opening.get() || self.is_open()
    }

    fn is_showing_untracked(&self) -> bool {
        self.opening.get_untracked() || self.ready.get_untracked()
    }

    /// Leave the review view for the sidebar's empty main area.
    pub fn close(&self) {
        floem::reactive::Effect::batch(|| {
            // Under new work the reader is not on the item, and does not
            // leave it: new work's own step already remembered it. With
            // nothing showing, there is nothing to leave either.
            if self.new_work_open.get_untracked() || self.current_place().is_none() {
                self.quietly(|| self.reset_checkout());
            } else {
                self.reset_checkout();
            }
            self.opening.set(false);
            self.item.set(None);
            self.preparing.set(Preparing::Idle);
            self.set_phase(Phase::Preparing);
        });
    }

    /// Start a new request, invalidating any answer still in flight.
    pub fn next_token(&self) -> u64 {
        self.request_token.update(|t| *t += 1);
        self.request_token.get()
    }

    /// The base side's text for `symbol`, when `symbol` is counted in it.
    pub fn base_text_for(&self, symbol: &Symbol) -> Option<Arc<str>> {
        symbol
            .base
            .then(|| self.file(&symbol.path)?.base_text.clone())
            .flatten()
    }

    /// Ask about the symbol under the pointer. The answer's slot is taken
    /// at once, empty, so the tooltip can fill it in place when the answer
    /// lands with the same token; asking about a symbol whose answer is
    /// already here, or on its way, asks nothing.
    pub fn ask_hover(&self, backend: &crate::backend::Backend, symbol: Symbol) {
        if self
            .hover
            .with_untracked(|h| h.as_ref().is_some_and(|h| h.symbol == symbol))
        {
            return;
        }
        let token = self.next_token();
        let base_text = self.base_text_for(&symbol);
        backend.hover(
            token,
            &symbol.path,
            symbol.line as u32,
            symbol.column as u32,
            base_text,
        );
        self.hover.set(Some(HoverAnswer {
            symbol,
            markdown: String::new(),
            token,
        }));
    }

    /// The caret left the symbol whose uses were tinted, or nothing was:
    /// no tint, and no answer taken.
    pub fn clear_highlights(&self) {
        if !self.highlights.with_untracked(|h| h.is_empty()) {
            self.highlights.set(Arc::new(Highlights::default()));
        }
        if self.highlight_ask.with_untracked(Option::is_some) {
            self.highlight_ask.set(None);
        }
    }

    /// Ask for every use in the file of the symbol the caret rests on, on
    /// both sides of the diff.
    pub fn ask_highlights(&self, backend: &crate::backend::Backend, symbol: Symbol) {
        if !self
            .lsp_status
            .with_untracked(|s| s.usable_for(&symbol.path))
        {
            return;
        }
        let token = self.next_token();
        let file = self.file(&symbol.path);
        backend.document_highlight(token, symbol.clone(), file);
        self.highlight_ask.set(Some((token, symbol)));
    }

    /// The server of `kind` is ready, or ready again. The hover under the
    /// pointer and the uses of the symbol at the caret were answered with
    /// nothing if they were asked while it loaded, and nothing asks them
    /// again until the pointer or the caret moves, so whichever of them
    /// it answered with nothing is asked again here. So is what the panel
    /// under the editor shows the server's error for: the references, or
    /// a row of the call hierarchy.
    pub fn ask_again(&self, backend: &crate::backend::Backend, kind: perch_lsp::ServerKind) {
        let served = |symbol: &Symbol| perch_lsp::ServerKind::for_path(&symbol.path) == Some(kind);
        let references = self
            .references
            .get_untracked()
            .filter(|r| r.failed.is_some() && !r.pending)
            .and_then(|r| Some((r.asked.clone().filter(served)?, r.kind)));
        if let Some((symbol, asked_for)) = references {
            crate::review::references::retry(*self, backend, &symbol, asked_for);
        }
        if let Some(hierarchy) = self.hierarchy.get_untracked() {
            let served_item = |item: &perch_lsp::lsp_types::CallHierarchyItem| {
                perch_lsp::client::uri_to_path(item.uri.as_str())
                    .and_then(|path| perch_lsp::ServerKind::for_path(&path.to_string_lossy()))
                    == Some(kind)
            };
            let failed: Vec<usize> = (0..hierarchy.rows.len())
                .filter(|&at| {
                    let row = &hierarchy.rows[at];
                    row.failed.is_some()
                        && row.expanded
                        && row.pending.is_none()
                        && served_item(&row.item)
                })
                .collect();
            if !failed.is_empty() {
                let mut open = (*hierarchy).clone();
                for at in failed {
                    let token = self.ask_calls(open.rows[at].item.clone(), open.direction);
                    open.expanding(at, token);
                }
                self.hierarchy.set(Some(Arc::new(open)));
            }
        }
        let highlight = self
            .highlight_ask
            .get_untracked()
            .map(|(_, symbol)| symbol)
            .filter(|symbol| served(symbol) && self.highlights.with_untracked(|h| h.is_empty()));
        if let Some(symbol) = highlight {
            self.ask_highlights(backend, symbol);
        }
        let hover = self.hover.get_untracked().filter(|h| {
            h.markdown.is_empty()
                && served(&h.symbol)
                && self
                    .pointer_symbol
                    .with_untracked(|p| p.as_ref() == Some(&h.symbol))
        });
        if let Some(hover) = hover {
            // The slot is let go first: a symbol with one is not asked.
            self.hover.set(None);
            self.ask_hover(backend, hover.symbol);
        }
    }

    /// The uses arrived. Kept only for the ask still waiting: the caret
    /// may have moved on since.
    pub fn finish_highlights(&self, token: u64, mut ranges: Highlights) {
        if self
            .highlight_ask
            .with_untracked(|a| a.as_ref().is_some_and(|(t, _)| *t == token))
        {
            ranges.head.sort_unstable();
            ranges.base.sort_unstable();
            if self.highlights.with_untracked(|old| **old != ranges) {
                self.highlights.set(Arc::new(ranges));
            }
        }
    }

    /// The hover's answer, when it is about the symbol under the pointer
    /// and has landed. What the tooltip draws; `None` draws nothing.
    pub fn hover_for_pointer(&self) -> Option<String> {
        let pointer = self.pointer_symbol.get()?;
        self.hover.with(|h| {
            h.as_ref()
                .filter(|h| h.symbol == pointer && !h.markdown.is_empty())
                .map(|h| h.markdown.clone())
        })
    }

    /// Where the reader is: the open item, and on it Conversation, or
    /// Code at the caret's head line in the active file. `None` with no
    /// item open.
    pub fn current_place(&self) -> Option<Place> {
        if self.new_work_open.get_untracked() {
            return Some(Place {
                item: None,
                spot: Spot::NewWork,
            });
        }
        floem::reactive::Effect::untrack(|| {
            let item = self.item.with(|i| i.as_ref().map(|i| i.id.clone()));
            let spot = match self.tab.get() {
                ItemTab::Conversation => Spot::Conversation,
                ItemTab::Code => match self.active.get() {
                    Some(path) => {
                        // The file's own caret first: `last_position` can
                        // still be the last file's while this one opens.
                        // A file still loading is at its top.
                        let line = self.file(&path).and_then(|file| {
                            let head_near = |display: usize| {
                                file.buffer
                                    .len()
                                    .checked_sub(1)
                                    .and_then(|last| {
                                        (0..=display.min(last))
                                            .rev()
                                            .find_map(|d| file.buffer.head_line(d))
                                    })
                                    .or_else(|| {
                                        (display..file.buffer.len())
                                            .find_map(|d| file.buffer.head_line(d))
                                    })
                            };
                            self.file_places
                                .with(|places| places.get(&path).and_then(|p| p.caret))
                                .and_then(|(line, _)| head_near(line))
                                .or_else(|| {
                                    self.last_position.get().and_then(|(line, _)| {
                                        if self.last_position_base.get() {
                                            file.display_of_base(line).and_then(head_near)
                                        } else {
                                            Some(line)
                                        }
                                    })
                                })
                                .or_else(|| head_near(self.cursor_line.get()))
                        });
                        Spot::Line {
                            path,
                            line: line.unwrap_or(0),
                        }
                    }
                    None => Spot::Code,
                },
            };
            // Conversation or an empty Code of no item is nowhere.
            if item.is_none() && !matches!(spot, Spot::Line { .. }) {
                return None;
            }
            Some(Place { item, spot })
        })
    }

    /// Remember the place the reader is about to leave, for Back. From
    /// nowhere, the empty pane, nothing is pushed, but what was ahead is
    /// gone.
    pub fn remember_here(&self) {
        if self.quiet.get_untracked() {
            return;
        }
        match self.current_place() {
            Some(from) => self.history.update(|h| h.push(from)),
            None => {
                if self.history.with_untracked(History::can_go_forward) {
                    self.history.update(History::clear_forward);
                }
            }
        }
    }

    /// Remember the place new work is about to cover, for Back: where the
    /// reader is, or the item still on its way. Over the empty pane nothing
    /// is remembered, but it is still a new step: what was ahead is gone.
    pub fn leave_for_new_work(&self) {
        if self.quiet.get_untracked() || self.new_work_open.get_untracked() {
            return;
        }
        let from = self.current_place().or_else(|| {
            self.open_item.get_untracked().map(|item| Place {
                item: Some(item),
                spot: Spot::Opening,
            })
        });
        let before = self.history.get_untracked();
        self.history.update(|h| match from {
            Some(from) => h.push(from),
            None => h.clear_forward(),
        });
        self.new_work_step
            .set(Some((before, self.history.get_untracked())));
    }

    /// Leave new work for the item already open under it, remembering new
    /// work for Back.
    pub fn leave_new_work(&self) {
        if !self.new_work_open.get_untracked() {
            return;
        }
        self.remember_here();
        self.new_work_step.set(None);
        self.new_work_open.set(false);
    }

    /// New work shut by its X, Escape or Back to the sidebar, which is no
    /// step: the step that showed it is taken back, unless another step
    /// has been taken since.
    pub fn dismiss_new_work(&self) {
        if let Some((before, after)) = self.new_work_step.get_untracked() {
            self.new_work_step.set(None);
            if self.history.with_untracked(|h| *h == after) {
                self.history.set(before);
            }
        }
        self.new_work_open.set(false);
    }

    /// Run `steps` remembering nothing, then as before.
    fn quietly<R>(&self, steps: impl FnOnce() -> R) -> R {
        let was = self.quiet.get_untracked();
        self.quiet.set(true);
        let done = steps();
        self.quiet.set(was);
        done
    }

    /// Take `steps` as one move: the place they leave is remembered once,
    /// not again for each tab or file they show on the way. Code then a
    /// file, from Conversation, is one step back to Conversation.
    pub fn one_move<R>(&self, steps: impl FnOnce() -> R) -> R {
        if self.quiet.get_untracked() {
            return steps();
        }
        self.remember_here();
        self.quiet.set(true);
        let done = steps();
        self.quiet.set(false);
        done
    }

    /// Jump to a head line of a file, remembering where the jump left. The
    /// caret lands at `column` on the line.
    pub fn navigate_to(&self, path: &str, line: usize, column: usize) {
        self.remember_here();
        self.queue_jump(path, line, column, false, None);
    }

    /// Jump to a zero-based base line of a file, remembering where the jump
    /// left: lands on the removed ghost in the stacked layout, or on the
    /// left side in a split.
    pub fn navigate_to_base(&self, path: &str, line: usize, column: usize) {
        self.remember_here();
        self.queue_jump(path, line, column, true, None);
    }

    fn queue_jump(&self, path: &str, line: usize, column: usize, base: bool, card: Option<CardId>) {
        self.pending_jump_base.set(base);
        self.jump_card.set(card);
        self.pending_jump
            .set(Some((path.to_string(), line, column)));
    }

    /// Open a finding in Code, with its comment in view even when a
    /// deletion separates the start of the range from the comment.
    pub fn go_to_finding(&self, thread_id: &str, anchor: &Anchor) {
        self.remember_here();
        let card = CardId::Thread(thread_id.to_string());
        self.expand_card(&card);
        let line = anchor.start_line.min(anchor.line).saturating_sub(1) as usize;
        let base = anchor.side == perch_core::Side::Left;
        self.queue_jump(&anchor.path, line, 0, base, Some(card));
        if self.tab.get_untracked() != ItemTab::Code {
            self.tab.set(ItemTab::Code);
        }
    }

    /// Back, `Ctrl--`, or Forward, `Ctrl-Shift--`. A place on the open
    /// item is gone to here, and new work over it shut; an item still on
    /// its way under new work is uncovered rather than opened again. One on
    /// another item, or new work itself, is answered, for the caller to
    /// open with `travel_to` or `travel_to_new_work`, which have the means
    /// to. Back from new work over the empty pane with nothing before it
    /// shuts it.
    pub fn travel(&self, back: bool) -> Option<Place> {
        self.travel_past(back, 0)
    }

    /// Jump over `skip` places to a history menu choice. Keep the places
    /// passed on the opposite stack without opening the items along the way.
    pub fn travel_past(&self, back: bool, skip: usize) -> Option<Place> {
        let current = self.current_place();
        let from_new_work = current.as_ref().is_some_and(|p| p.spot == Spot::NewWork);
        let before = self.history.get_untracked();
        let place = self
            .history
            .try_update(|h| {
                // Moving to new work over an item still on its way keeps
                // that item in history, so stepping back returns to it.
                let mut at = current.clone().or_else(|| {
                    let to_new_work = h
                        .places(back, None)
                        .nth(skip)
                        .is_some_and(|p| p.spot == Spot::NewWork);
                    to_new_work
                        .then(|| self.open_item.get_untracked())
                        .flatten()
                        .map(|item| Place {
                            item: Some(item),
                            spot: Spot::Opening,
                        })
                });
                for _ in 0..=skip {
                    at = Some(if back { h.back(at) } else { h.forward(at) }?);
                }
                at
            })
            .flatten();
        let Some(place) = place else {
            if back && from_new_work && !self.is_showing_untracked() {
                if let Some(current) = current {
                    self.history.update(|h| h.back_to_nothing(current));
                }
                self.new_work_step.set(None);
                self.new_work_open.set(false);
            }
            return None;
        };
        if place.spot == Spot::NewWork {
            self.new_work_step
                .set(Some((before, self.history.get_untracked())));
            return Some(place);
        }
        let open = self
            .item
            .with_untracked(|i| i.as_ref().map(|i| i.id.clone()));
        if place.item == open {
            self.new_work_open.set(false);
            if from_new_work {
                self.new_work_step.set(None);
            }
            if self.current_place().as_ref() != Some(&place) {
                self.go_to_spot(place.spot);
            }
            return None;
        }
        if open.is_none()
            && from_new_work
            && place.item.is_some()
            && place.item == self.open_item.get_untracked()
        {
            self.new_work_open.set(false);
            self.new_work_step.set(None);
            if place.spot != Spot::Opening {
                self.arrival.set(Some(place));
            }
            return None;
        }
        if from_new_work {
            self.new_work_step.set(None);
        }
        Some(place)
    }

    /// Whether Back goes anywhere: a place behind, or new work over the
    /// empty pane to shut. Tracked.
    pub fn can_go_back(&self) -> bool {
        (self.new_work_open.get() && !self.is_showing()) || self.history.with(History::can_go_back)
    }

    /// Show new work again as a travel answered it, through `open`,
    /// remembering nothing: the travel kept where it left.
    pub fn travel_to_new_work(&self, open: impl FnOnce()) {
        self.quietly(open);
    }

    /// Open the item a travel answered, through `open`, and go to its
    /// place once it is ready. Leaving the item open now is not a step:
    /// the travel kept it already.
    pub fn travel_to(&self, place: Place, open: impl FnOnce(&str)) {
        let Some(item) = place.item.clone() else {
            return;
        };
        self.arrival.set(Some(place));
        self.quiet.set(true);
        open(&item);
        self.quiet.set(false);
    }

    /// Show a spot on the open item, remembering nothing.
    fn go_to_spot(&self, spot: Spot) {
        match spot {
            Spot::Conversation => {
                if self.tab.get_untracked() != ItemTab::Conversation {
                    self.tab.set(ItemTab::Conversation);
                }
            }
            Spot::Code => {
                if self.tab.get_untracked() != ItemTab::Code {
                    self.tab.set(ItemTab::Code);
                }
            }
            Spot::Line { path, line } => {
                self.queue_jump(&path, line, 0, false, None);
                if self.tab.get_untracked() != ItemTab::Code {
                    self.tab.set(ItemTab::Code);
                }
            }
            // Left while still loading: keep whatever pane it opens with.
            Spot::Opening => {}
            // Not on an item: `travel` answers it for the caller.
            Spot::NewWork => {}
        }
    }

    /// Open a location rust-analyzer named: the file, at the line, with
    /// the caret on the symbol.
    pub fn open_located(&self, located: &Located) {
        if located.base {
            self.navigate_to_base(
                &located.path,
                located.line.saturating_sub(1),
                located.character,
            );
        } else {
            self.navigate_to(
                &located.path,
                located.line.saturating_sub(1),
                located.character,
            );
        }
    }

    /// Go to a file a comment or an answer names, on Code: at the head
    /// line and column it names, or, named alone, as the tree opens it,
    /// with no jump to unfold anything. The place left is remembered for
    /// `Ctrl--`, unless the file named alone is the one open, which
    /// leaves nothing. A line is gone to straight: Code with no file open
    /// does not open its first change on the way.
    pub fn go_to_file(&self, path: &str, at: Option<(usize, usize)>) {
        match at {
            Some((line, column)) => {
                self.navigate_to(path, line, column);
                if self.tab.get_untracked() != ItemTab::Code {
                    self.tab.set(ItemTab::Code);
                }
            }
            None => {
                let here = matches!(
                    self.current_place(),
                    Some(Place { spot: Spot::Line { path: open, .. }, .. }) if open == path
                );
                if !here {
                    self.remember_here();
                }
                if self.tab.get_untracked() != ItemTab::Code {
                    self.show_tab(ItemTab::Code);
                }
                self.pending_open.set(Some(path.to_string()));
            }
        }
    }

    /// The SHAs, in full, of the commits the review knows: the pull
    /// request's, as GitHub's timeline lists them, and the checkout's
    /// over the base, among them a branch's that are not pushed. Tracked.
    pub fn known_commits(&self) -> Vec<String> {
        let mut known: Vec<String> = self.discussion.with(|d| {
            d.iter()
                .flat_map(|d| &d.events)
                .filter_map(|e| match &e.kind {
                    PullEventKind::Committed { sha, .. } => Some(sha.clone()),
                    _ => None,
                })
                .collect()
        });
        self.commits
            .with(|c| known.extend(c.iter().map(|c| c.sha.clone())));
        known.sort_unstable();
        known.dedup();
        known
    }

    /// The subject of a commit the review knows, by its SHA, in full or
    /// cut short.
    pub fn commit_subject(&self, sha: &str) -> Option<String> {
        let checkout = self.commits.with_untracked(|c| {
            c.iter()
                .find(|c| c.sha.starts_with(sha))
                .map(|c| c.subject.clone())
        });
        checkout.or_else(|| {
            self.discussion.with_untracked(|d| {
                d.iter()
                    .flat_map(|d| &d.events)
                    .find_map(|e| match &e.kind {
                        PullEventKind::Committed {
                            sha: s, subject, ..
                        } if s.starts_with(sha) => Some(subject.clone()),
                        _ => None,
                    })
            })
        })
    }

    /// Show a commit's changes by themselves on Files, by its SHA, in
    /// full or cut short, when the checkout has it: whether it does. A
    /// checkout that has not fetched a push yet lacks its commits.
    pub fn show_commit(&self, sha: &str, open_in: crate::ui::OpenIn) -> bool {
        let full = self.commits.with_untracked(|c| {
            c.iter()
                .find(|c| c.sha.starts_with(sha))
                .map(|c| c.sha.clone())
        });
        let Some(sha) = full else {
            return false;
        };
        CodeLink::Commit(sha).open(*self, open_in);
        true
    }

    /// Go to what a name in a comment or an answer names, on Code: one
    /// definition opens, and several open the panel as its definitions.
    pub fn go_to_definitions(&self, name: &str, locations: &[Located]) {
        if self.tab.get_untracked() != ItemTab::Code {
            self.show_tab(ItemTab::Code);
        }
        match locations {
            [] => {}
            [one] => self.open_located(one),
            several => self.open_references(References {
                kind: Locations::Definitions,
                symbol: name.to_string(),
                locations: several.to_vec(),
                pending: false,
                token: self.next_token(),
                failed: None,
                asked: None,
            }),
        }
    }

    /// Ask the workspace search about the names not yet asked about, in
    /// one batch under one token.
    pub fn ask_names(&self, asks: &[NameAsk]) {
        let mut seen = HashSet::new();
        let fresh: Vec<NameAsk> = self.names.with_untracked(|names| {
            asks.iter()
                .filter(|ask| !names.contains_key(&ask.key) && seen.insert(ask.key.clone()))
                .cloned()
                .collect()
        });
        if fresh.is_empty() {
            return;
        }
        let token = self.next_token();
        floem::reactive::Effect::batch(|| {
            self.names.update(|names| {
                for ask in &fresh {
                    names.insert(ask.key.clone(), Named::Asked(token));
                }
            });
            self.pending_names
                .update(|pending| pending.push((token, fresh)));
        });
    }

    /// The names' answers landed. Each is kept for the ask still waiting
    /// on it: an item opened since has asked afresh, or not at all.
    pub fn finish_names(&self, token: u64, answers: Vec<(String, Option<Found>)>) {
        self.names.update(|names| {
            for (key, answer) in answers {
                if let Some(named) = names.get_mut(&key).filter(|n| **n == Named::Asked(token)) {
                    *named = answer.map_or(Named::Missing, Named::Found);
                }
            }
        });
    }

    /// The server is ready, or ready again: what it found nothing for — or
    /// was still looking up — may have been asked before it had read the
    /// workspace, so it is asked again by whatever still shows it.
    pub fn forget_missing_names(&self) {
        if self
            .names
            .with_untracked(|n| n.values().any(|n| !matches!(n, Named::Found(_))))
        {
            self.names
                .update(|names| names.retain(|_, n| matches!(n, Named::Found(_))));
        }
    }

    /// A goto's answer landed. One location opens; several open the panel
    /// under the ask's kind, and the reader picks. None, or the server's
    /// error, says so in a notice: a click that opens nothing and says
    /// nothing reads as a click that missed.
    pub fn finish_goto(&self, token: u64, answer: Result<Vec<Located>, String>) {
        let ask = self
            .goto
            .try_update(|g| g.take_if(|g| g.token == token))
            .flatten();
        let Some(ask) = ask else { return };
        let locations = match answer {
            Ok(locations) => locations,
            Err(error) => {
                self.pending_notice.set(Some(format!(
                    "No {} found for `{}` ({error})",
                    ask.noun, ask.symbol
                )));
                return;
            }
        };
        if locations.is_empty() {
            self.pending_notice
                .set(Some(format!("No {} found for `{}`", ask.noun, ask.symbol)));
            return;
        }
        let open = || match locations.as_slice() {
            [one] => self.open_located(one),
            _ => self.open_references(References {
                kind: ask.kind,
                symbol: ask.symbol,
                locations,
                pending: false,
                token,
                failed: None,
                asked: None,
            }),
        };
        // They open on Code: asked from another tab, that tab is left
        // once, for Back.
        if self.tab.get_untracked() == ItemTab::Code {
            open();
        } else {
            self.one_move(|| {
                self.show_tab(ItemTab::Code);
                open();
            });
        }
    }

    pub fn open_references(&self, references: References) {
        floem::reactive::Effect::batch(|| {
            self.references.set(Some(Arc::new(references)));
            self.select_bottom_tab(BottomTab::References);
        });
    }

    pub fn open_hierarchy(&self, hierarchy: Hierarchy) {
        floem::reactive::Effect::batch(|| {
            self.hierarchy.set(Some(Arc::new(hierarchy)));
            self.select_bottom_tab(BottomTab::CallHierarchy);
        });
    }

    pub fn close_hierarchy(&self) {
        self.hierarchy_ask.set(None);
        self.pending_calls.set(Vec::new());
        self.hierarchy.set(None);
    }

    /// Ask for the calls under an item, one way or the other: queued for
    /// the panel to send, under a fresh token, which the answer carries.
    pub fn ask_calls(
        &self,
        item: perch_lsp::lsp_types::CallHierarchyItem,
        direction: Direction,
    ) -> u64 {
        let token = self.next_token();
        self.pending_calls
            .update(|p| p.push((token, item, direction)));
        token
    }

    /// The server named what a call hierarchy can start from. Nothing
    /// named opens nothing; the first item opens the panel as its callers,
    /// with the calls on their way. The server's error, that it is still
    /// loading say, is said in a notice, as a goto's is.
    pub fn finish_prepare_hierarchy(
        &self,
        token: u64,
        items: Result<Vec<perch_lsp::lsp_types::CallHierarchyItem>, String>,
        place: Option<Located>,
    ) {
        let ask = self
            .hierarchy_ask
            .try_update(|a| a.take_if(|a| a.token == token))
            .flatten();
        let Some(ask) = ask else { return };
        let items = match items {
            Ok(items) => items,
            Err(error) => {
                self.pending_notice.set(Some(format!(
                    "No call hierarchy for `{}` ({error})",
                    ask.symbol
                )));
                return;
            }
        };
        let Some(root) = items.into_iter().next() else {
            return;
        };
        let place = place.unwrap_or_else(|| Located {
            path: root.uri.as_str().to_string(),
            outside: None,
            line: root.selection_range.start.line as usize + 1,
            character: root.selection_range.start.character as usize,
            text: String::new(),
            base: false,
        });
        let token = self.ask_calls(root.clone(), Direction::Callers);
        self.open_hierarchy(Hierarchy::new(root, place, Direction::Callers, token));
    }

    /// Expand a row of the call hierarchy: its calls are asked for. A row
    /// that repeats a function open above it, a recursive call, expands
    /// to nothing and says so, and asks nothing.
    pub fn expand_hierarchy_row(&self, at: usize) {
        let Some(hierarchy) = self.hierarchy.get_untracked() else {
            return;
        };
        let Some(row) = hierarchy.rows.get(at) else {
            return;
        };
        if row.expanded || row.pending.is_some() {
            return;
        }
        let token = if row.repeats {
            None
        } else {
            Some(self.ask_calls(row.item.clone(), hierarchy.direction))
        };
        let mut open = (*hierarchy).clone();
        match token {
            Some(token) => open.expanding(at, token),
            None => {
                open.rows[at].expanded = true;
            }
        }
        self.hierarchy.set(Some(Arc::new(open)));
    }

    /// Fold a row of the call hierarchy: its subtree goes.
    pub fn collapse_hierarchy_row(&self, at: usize) {
        let Some(hierarchy) = self.hierarchy.get_untracked() else {
            return;
        };
        let mut open = (*hierarchy).clone();
        open.collapse(at);
        self.hierarchy.set(Some(Arc::new(open)));
    }

    /// Turn the call hierarchy the other way: the same root, its tree
    /// started again.
    pub fn turn_hierarchy(&self, direction: Direction) {
        let Some(hierarchy) = self.hierarchy.get_untracked() else {
            return;
        };
        if hierarchy.direction == direction {
            return;
        }
        let token = self.ask_calls(hierarchy.root.clone(), direction);
        self.hierarchy
            .set(Some(Arc::new(hierarchy.turned(direction, token))));
    }

    /// The calls under a row arrived, or the server's error did.
    pub fn finish_calls(&self, token: u64, calls: Result<Vec<Call>, String>) {
        self.hierarchy.update(|h| {
            if let Some(h) = h.as_mut() {
                let mut open = (**h).clone();
                let filled = match calls {
                    Ok(calls) => open.fill(token, calls),
                    Err(error) => open.fail(token, error),
                };
                if filled.is_some() {
                    *h = Arc::new(open);
                }
            }
        });
    }

    /// The references asked for under `token` arrived, or the server's
    /// error did. Matched against the panel's own token: the shared
    /// counter moves on with every hover while the answer is on its way.
    pub fn finish_references(&self, token: u64, locations: Result<Vec<Located>, String>) {
        self.references.update(|r| {
            if let Some(r) = r.as_mut().filter(|r| r.token == token) {
                let mut open = (**r).clone();
                match locations {
                    Ok(locations) => open.locations = locations,
                    Err(error) => open.failed = Some(error),
                }
                open.pending = false;
                *r = Arc::new(open);
            }
        });
    }

    pub fn file(&self, path: &str) -> Option<Arc<LoadedFile>> {
        self.files.with(|m| m.get(path).cloned())
    }

    pub fn active_file(&self) -> Option<Arc<LoadedFile>> {
        let path = self.active.get()?;
        self.file(&path)
    }

    /// Whether the file at `path` is shown as its markup rather than
    /// drawn, which only means anything for a file with a picture.
    pub fn shows_source(&self, path: &str) -> bool {
        self.as_source.with(|paths| paths.contains(path))
    }

    /// Whether the active file is markdown drawn as it reads, rather than
    /// its source: only when the reader asked, and only for a file whose
    /// text loaded whole.
    pub fn previewed(&self) -> bool {
        self.active_file().is_some_and(|file| {
            crate::review::preview::can_preview(&file)
                && self.as_preview.with(|paths| paths.contains(&file.path))
        })
    }

    /// Flip the active file between its source and its preview.
    pub fn toggle_preview(&self) {
        let Some(path) = self.active.get_untracked() else {
            return;
        };
        self.as_preview.update(|paths| {
            if !paths.remove(&path) {
                paths.insert(path);
            }
        });
    }

    /// Whether the active file is drawn, a picture or a preview, in place
    /// of the editor: no lines to jump between, find in or page through.
    pub fn drawn(&self) -> bool {
        // A file with a picture's markup is drawn unless the reader asked
        // for the markup.
        let pictured = self
            .active_file()
            .is_some_and(|file| file.picture.is_some() && !self.shows_source(&file.path));
        pictured || self.previewed()
    }

    /// Flip the active file between its picture and its markup.
    pub fn toggle_source(&self) {
        let Some(path) = self.active.get_untracked() else {
            return;
        };
        self.as_source.update(|paths| {
            if !paths.remove(&path) {
                paths.insert(path);
            }
        });
    }

    /// Whether the file at `path` is folded to its changes, which it is
    /// unless the reader asked to see it whole. Tracked, so a document
    /// built from it is rebuilt when the answer changes.
    pub fn folded(&self, path: &str) -> bool {
        self.whole.with(|paths| !paths.contains(path))
    }

    /// Show whole for the active file: fold it to its changes, or show it
    /// whole. The folds come back with the reveals as they were; showing
    /// the file whole does not throw the reveals away. The other tabs
    /// stay as they are.
    pub fn toggle_whole(&self) {
        let Some(path) = self.active.get_untracked() else {
            return;
        };
        self.whole.update(|paths| {
            if !paths.remove(&path) {
                paths.insert(path);
            }
        });
    }

    pub fn is_loading(&self, path: &str) -> bool {
        self.loading.with(|m| m.contains(path))
    }

    /// Whether the editor built at `epoch` for `path` still says it is
    /// opening the file: the file is the active one, asked for, and not
    /// here. One that failed is not loading.
    pub fn still_opening(&self, path: &str, epoch: u64) -> bool {
        self.editor_epoch.try_get_untracked() == Some(epoch)
            && self
                .active
                .try_with_untracked(|a| a.is_some_and(|a| a.as_deref() == Some(path)))
            && self
                .loading
                .try_with_untracked(|l| l.is_some_and(|l| l.contains(path)))
            && self
                .files
                .try_with_untracked(|f| f.is_some_and(|f| !f.contains_key(path)))
    }

    /// Claim the single retry timer for `(path, epoch)` while it is still
    /// opening. Returns `false` if the file is no longer opening or another
    /// timer already owns this `(path, epoch)`.
    pub fn claim_opening_retry(&self, path: &str, epoch: u64) -> bool {
        if !self.still_opening(path, epoch) {
            return false;
        }
        let already = self.opening_retry.try_with_untracked(|slot| {
            slot.is_some_and(|slot| slot.as_ref().is_some_and(|(p, e)| p == path && *e == epoch))
        });
        if already {
            return false;
        }
        self.opening_retry.set(Some((path.to_string(), epoch)));
        true
    }

    /// Mark `path` loading unless it is loaded or loading already.
    /// Returns true when the caller should ask the backend to load it.
    pub fn begin_load(&self, path: &str) -> bool {
        let wanted = !self.files.with_untracked(|m| m.contains_key(path))
            && !self.loading.with_untracked(|m| m.contains(path));
        if wanted {
            self.loading.update(|m| {
                m.insert(path.to_string());
            });
        }
        wanted
    }

    /// Focus a tab, opening one if the file is not already open.
    ///
    /// Code stays up over a composer drawn in the file it leaves; the
    /// composer waits in its file and is drawn there again when the reader
    /// comes back to it.
    ///
    /// Returns true when the caller should ask the backend to load the file.
    pub fn open_tab(&self, path: &str) -> bool {
        floem::reactive::Effect::batch(|| {
            // A jump or a link remembered where it left before it opened the
            // file; Back and Forward remember nothing.
            if !self.opening_for_jump.get_untracked()
                && self.active.with_untracked(|a| a.as_deref() != Some(path))
            {
                self.remember_here();
            }
            let already_open = self.tabs.with(|t| t.iter().any(|x| x.path == path));
            if !already_open {
                let mut dropped = None;
                self.tabs.update(|tabs| {
                    tabs.push(Tab {
                        path: path.to_string(),
                        origin: Origin::of_path(path),
                    });
                    // Oldest first, so the cap drops the least recently opened.
                    if tabs.len() > MAX_TABS {
                        dropped = Some(tabs.remove(0));
                    }
                });
                if let Some(dropped) = dropped {
                    self.forget_whole(&dropped.path);
                    self.forget_place(&dropped.path);
                }
            }
            self.active.set(Some(path.to_string()));
            self.remember_recent(path);
            self.cursor_line.set(0);
            // The tint was another file's, or another caret's.
            self.clear_highlights();
            self.editor_epoch.update(|e| *e += 1);

            self.begin_load(path)
        })
    }

    /// The open file closed under an open composer. One that was drawn in
    /// the code of the file that closed, `was_in_code`, would now have no
    /// tab to go back to, so show Conversation, where new questions and
    /// follow-ups always have a home. One that was not, a question about
    /// the item as a whole say, or a card in a file other than the closed
    /// one, is not hidden by the change: the reader chose Code over it,
    /// and keeps it.
    fn keep_composer_in_view(&self, was_in_code: bool) {
        let hidden = was_in_code && !self.composer_in_code_untracked();
        if hidden && self.tab.get_untracked() != ItemTab::Conversation {
            self.show_tab(ItemTab::Conversation);
        }
    }

    /// Open a file, through `open`, for a jump, link, or Back/Forward,
    /// without pushing another history step.
    pub fn open_for_jump<R>(&self, open: impl FnOnce() -> R) -> R {
        self.opening_for_jump.set(true);
        let opened = open();
        self.opening_for_jump.set(false);
        opened
    }

    /// `composer_in_code` for a caller that may be an effect, which is not
    /// to depend on the file or the composer merely for having checked.
    fn composer_in_code_untracked(&self) -> bool {
        floem::reactive::Effect::untrack(|| self.composer_in_code())
    }

    /// Show a file just opened in the rail's tree: open the directories
    /// on the way to it, turn the filter off when it is not one of the
    /// changed files, since the filtered tree has no row for it, and
    /// scroll its row into view. The row is the active one, so it is
    /// drawn selected. A file outside the worktree has no row and is left
    /// alone, as is one the listing lacks, in an ignored directory say:
    /// the filter would come off for a tree that still does not show it.
    pub fn show_in_tree(&self, path: &str) {
        if is_outside_path(path) {
            return;
        }
        let changed = self
            .changed_files
            .with_untracked(|files| files.iter().any(|f| f.path == path));
        // A deleted file is in the changed list and not the listing, and
        // the rail gives it a row all the same.
        let has_row = changed
            || self
                .tree
                .with_untracked(|tree| tree.iter().any(|e| e.path == path));
        if !has_row {
            return;
        }
        // One rebuild of the rows, not one per write.
        floem::reactive::Effect::batch(|| {
            self.expanded
                .update(|expanded| crate::review::tree::reveal(expanded, path));
            // With nothing changed the tree is whole whatever the filter
            // says, so the reader's setting stands.
            let cut = self.changed_only.get_untracked()
                && !self.changed_files.with_untracked(|files| files.is_empty());
            if cut && !changed {
                self.changed_only.set(false);
            }
            self.scroll_to_row.set(Some(path.to_string()));
        });
    }

    pub fn close_tab(&self, path: &str) {
        floem::reactive::Effect::batch(|| {
            let was_active = self.active.with(|a| a.as_deref() == Some(path));
            // Back opens it again, as in VS Code.
            if was_active {
                self.remember_here();
            }
            let composer_was_in_code = self.composer_in_code_untracked();
            let mut neighbour = None;

            self.tabs.update(|tabs| {
                if let Some(i) = tabs.iter().position(|t| t.path == path) {
                    tabs.remove(i);
                    neighbour = tabs
                        .get(i)
                        .or_else(|| tabs.get(i.saturating_sub(1)))
                        .map(|t| t.path.clone());
                }
            });
            // Show whole was the tab's: opened again, the file opens folded.
            self.forget_whole(path);

            // Keep the loaded content: reopening a closed tab should not refetch.
            if was_active {
                if let Some(neighbour) = &neighbour {
                    self.remember_recent(neighbour);
                }
                self.active.set(neighbour);
                self.cursor_line.set(0);
                self.editor_epoch.update(|e| *e += 1);
                self.keep_composer_in_view(composer_was_in_code);
            }
            // So was the place in the file: opened again, it opens at its top.
            // Forgotten once its editor is no longer the one showing, which
            // folding it again above may have moved the caret of.
            self.forget_place(path);
        });
    }

    /// The files the open item has had on screen, the most recent first.
    /// Tracked.
    pub fn recent(&self) -> Vec<String> {
        let Some(id) = self.item.with(|i| i.as_ref().map(|i| i.id.clone())) else {
            return Vec::new();
        };
        self.recent_files
            .with(|all| all.get(&id).cloned())
            .unwrap_or_default()
    }

    /// A file became the active one: first among the item's recent files.
    /// Not written when it is first already, so nothing that lists them
    /// is woken for a tab clicked twice.
    fn remember_recent(&self, path: &str) {
        let Some(id) = self
            .item
            .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
        else {
            return;
        };
        let first = self.recent_files.with_untracked(|all| {
            all.get(&id)
                .and_then(|recent| recent.first())
                .is_some_and(|p| p == path)
        });
        if first {
            return;
        }
        self.recent_files.update(|all| {
            let recent = all.entry(id).or_default();
            recent.retain(|p| p != path);
            recent.insert(0, path.to_string());
            recent.truncate(MAX_RECENT);
        });
    }

    /// A tab is gone: its file is folded again next time. Only written
    /// when the file was whole, since the open editor rebuilds its
    /// document on every write.
    fn forget_whole(&self, path: &str) {
        if self.whole.with_untracked(|paths| paths.contains(path)) {
            self.whole.update(|paths| {
                paths.remove(path);
            });
        }
    }

    /// A tab is gone: its file opens at its top next time.
    fn forget_place(&self, path: &str) {
        self.file_places.update(|places| {
            places.remove(path);
        });
    }

    pub fn finish_load(&self, path: &str, file: Arc<LoadedFile>) {
        self.loading.update(|m| {
            m.remove(path);
        });
        // A load from a scope since left is thrown away; the reload for
        // the current one is on its way.
        if self.scope.with(|s| *s != file.scope) {
            return;
        }
        // New sides of a file already loaded, as an agent's edit brings,
        // are edited into its editor in place when they can be: a new
        // editor draws a frame at the top of the file before the reader's
        // place is put back. A preview has no editor to edit, and is
        // drawn again.
        let previewed = self.as_preview.with_untracked(|p| p.contains(path));
        let in_place = !previewed
            && self.files.with_untracked(|m| {
                m.get(path)
                    .is_some_and(|old| crate::review::editor::edits_in_place(old, &file))
            });
        self.files.update(|m| {
            m.insert(path.to_string(), file);
        });
        if !in_place && self.active.with(|a| a.as_deref() == Some(path)) {
            self.editor_epoch.update(|e| *e += 1);
        }
    }

    /// A new changed list, from an open, a scope change, or the poll
    /// finding the head moved.
    ///
    /// Kept in the tree's order rather than git's, which puts a file
    /// beside a directory before the directory's contents: `}` and `{`
    /// walk this list, and the rail shows the tree, so the two have to
    /// agree on what comes next.
    ///
    /// The path to each file the list did not have before is opened in
    /// the tree, so the filtered rail shows every changed file rather
    /// than a row of shut directories, and the whole tree, when the
    /// reader turns to it, is open at the changes. Only the new ones: a
    /// poll that rereads the same list must not spring open what the
    /// reader shut.
    pub fn set_changed_files(&self, files: Arc<Vec<ChangedFile>>) {
        let mut sorted = files.as_ref().clone();
        sorted.sort_by(|a, b| perch_git::compare_paths(&a.path, false, &b.path, false));
        let known: std::collections::HashSet<String> = self
            .changed_files
            .with_untracked(|old| old.iter().map(|f| f.path.clone()).collect());
        let new: Vec<&str> = sorted
            .iter()
            .map(|f| f.path.as_str())
            .filter(|p| !known.contains(*p))
            .collect();
        if !new.is_empty() {
            self.expanded.update(|expanded| {
                for path in new {
                    crate::review::tree::reveal(expanded, path);
                }
            });
        }
        self.changed_files.set(Arc::new(sorted));
    }

    /// The scope changed: every loaded file was diffed under the old one.
    /// Forget them all and reload the open tabs, active one first, so the
    /// editor repaints from the new sides rather than the stale ones.
    /// Returns the paths to ask the backend for.
    pub fn change_scope(&self, scope: Scope, files: Arc<Vec<ChangedFile>>) -> Vec<String> {
        floem::reactive::Effect::batch(|| {
            self.scope.set(scope);
            self.set_changed_files(files);
            let paths = self.reload_loaded(|_| true);
            self.files.set(HashMap::new());
            self.editor_epoch.update(|e| *e += 1);
            paths
        })
    }

    /// The scope read again with a new list under it: the working tree
    /// was written to, or the head moved. The files asked for again stay
    /// on screen until their new sides arrive, so each edit of an agent at
    /// work does not flash the open file to its loading view.
    ///
    /// With the head where it was, a file whose entry in the list is the
    /// same, blob and counts, has the same sides, and is kept as it is: a
    /// file reloaded builds its editor again, which draws a frame at the
    /// top of the file before the reader's place is put back. One loading
    /// is asked for again all the same, since its answer is for the old
    /// generation and will be dropped. `all` is for a head that moved,
    /// where a base side can change under an unchanged entry, and a file
    /// outside the list can be another file.
    pub fn reread_scope(&self, files: Arc<Vec<ChangedFile>>, all: bool) -> Vec<String> {
        let old = self.changed_files.get_untracked();
        self.set_changed_files(files.clone());
        if all {
            return self.reload_loaded(|_| true);
        }
        let entry =
            |list: &[ChangedFile], path: &str| list.iter().find(|f| f.path == path).cloned();
        let loaded = self.files.get_untracked();
        let loading = self.loading.get_untracked();
        self.reload_loaded(|path| {
            !loaded.contains_key(path)
                || loading.contains(path)
                || entry(&old, path) != entry(&files, path)
        })
    }

    /// The open item came ready again on a checkout read anew, its head
    /// moved say. A file on its way was asked of the last generation and
    /// will be dropped, and one loaded may be the old head's: all are
    /// asked for again, and stay on screen until their new sides arrive.
    pub fn reload_all(&self) -> Vec<String> {
        self.reload_loaded(|_| true)
    }

    /// Every loaded file, not only the tabs: a thread card on
    /// Conversation shows lines from a file no tab has, and would go
    /// blank until something loaded it again. And every file on its way,
    /// whose answer is for the old generation and will be dropped. Then
    /// every tab, the active one first. Those `wanted` says are all
    /// marked loading.
    fn reload_loaded(&self, wanted: impl Fn(&str) -> bool) -> Vec<String> {
        let mut paths: Vec<String> = self.files.with(|m| m.keys().cloned().collect());
        for path in self.loading.with(|m| m.iter().cloned().collect::<Vec<_>>()) {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        for tab in self
            .tabs
            .with(|t| t.iter().map(|t| t.path.clone()).collect::<Vec<_>>())
        {
            if !paths.contains(&tab) {
                paths.push(tab);
            }
        }
        if let Some(active) = self.active.get() {
            paths.retain(|p| *p != active);
            paths.insert(0, active);
        }
        paths.retain(|p| wanted(p));
        self.loading.set(paths.iter().cloned().collect());
        paths
    }

    /// Whether a changed file's content has been marked viewed.
    pub fn is_viewed(&self, file: &ChangedFile) -> bool {
        match file.viewed_key() {
            Some(key) => self
                .viewed
                .with(|v| v.contains(&(file.path.clone(), key.to_string()))),
            None => false,
        }
    }

    /// How many of the changed files are viewed, and how many there are.
    ///
    /// A file with nothing to key Viewed on is in neither number.
    pub fn viewed_count(&self) -> (usize, usize) {
        self.changed_files.with(|files| {
            let viewable = files.iter().filter(|f| f.viewed_key().is_some());
            let viewed = viewable.clone().filter(|f| self.is_viewed(f)).count();
            (viewed, viewable.count())
        })
    }

    /// The next changed file after `from` in rail order that is not viewed,
    /// wrapping round; `None` when every file is viewed.
    pub fn next_unviewed(&self, from: Option<&str>, forward: bool) -> Option<String> {
        self.changed_files.with(|files| {
            if files.is_empty() {
                return None;
            }
            let n = files.len();
            let start = from.and_then(|p| files.iter().position(|f| f.path == p));
            let order: Vec<usize> = (1..=n)
                .map(|k| {
                    let base =
                        start
                            .map(|s| s as isize)
                            .unwrap_or(if forward { -1 } else { n as isize });
                    let k = k as isize;
                    ((base + if forward { k } else { -k }).rem_euclid(n as isize)) as usize
                })
                .collect();
            order
                .into_iter()
                .map(|i| &files[i])
                .find(|f| f.viewed_key().is_some() && !self.is_viewed(f))
                .map(|f| f.path.clone())
        })
    }

    /// The head lines a file's current threads are anchored on, for the folds to
    /// keep in view, and the composer card's while it has one: the thread
    /// being written keeps its lines in view as a written one does, so a
    /// run folded again cannot close over the card. Tracked, so a document
    /// built from them follows the threads, the discussion and the
    /// composer.
    pub fn anchors_in(&self, path: &str) -> Vec<(usize, usize)> {
        let file = self.files.with(|files| files.get(path).cloned());
        let mut out = self.comment_threads.with(|threads| {
            let mut out = Vec::new();
            for thread in threads.iter() {
                let Some(anchor) = thread.anchor.as_ref() else {
                    continue;
                };
                if anchor.path != path || thread.outdated || !self.thread_visible(thread) {
                    continue;
                }
                match anchor.side {
                    perch_core::Side::Right => {
                        let (first, last) = (
                            anchor.start_line.min(anchor.line),
                            anchor.start_line.max(anchor.line),
                        );
                        out.push((
                            first.saturating_sub(1) as usize,
                            last.saturating_sub(1) as usize,
                        ));
                    }
                    perch_core::Side::Left => {
                        if let Some(file) = file.as_deref() {
                            out.extend(aligned_head_ranges(file, anchor));
                        }
                    }
                }
            }
            out
        });
        if let Some(a) = self.composer_card_anchor(path) {
            match a.side {
                perch_core::Side::Right => {
                    let (first, last) = (a.start_line.min(a.line), a.start_line.max(a.line));
                    out.push((
                        first.saturating_sub(1) as usize,
                        last.saturating_sub(1) as usize,
                    ));
                }
                perch_core::Side::Left => {
                    if let Some(file) = file.as_deref() {
                        out.extend(aligned_head_ranges(file, &a));
                    }
                }
            }
        }
        out
    }

    /// The cards of a file: the current threads anchored in it, the
    /// reader's own and GitHub's, and the composer when it is a card in
    /// it, each with the rows it has now. Tracked on the threads, the
    /// composer, the rows and which cards are collapsed, so a document
    /// built from them follows them all; the file itself is read as it
    /// is, since a file's content is fixed for the editor built over it.
    pub fn cards_in(&self, path: &str) -> Vec<Card> {
        let Some(file) = self.files.with_untracked(|m| m.get(path).cloned()) else {
            return Vec::new();
        };
        let composer = self.composer_card_anchor(path);
        self.comment_threads.with(|threads| {
            let visible = threads
                .iter()
                .filter(|thread| {
                    !thread.outdated
                        && thread.anchor.as_ref().is_some_and(|a| a.path == path)
                        && self.thread_visible(thread)
                })
                .cloned()
                .collect::<Vec<_>>();
            let collapsed: HashSet<CardId> = visible
                .iter()
                .map(|thread| CardId::Thread(thread.id.clone()))
                .filter(|card| self.is_collapsed(card))
                .collect();
            self.card_rows
                .with(|rows| cards_of(&visible, composer.as_ref(), &file, &collapsed, rows))
        })
    }

    /// The anchor the composer's card in a file sits under, if it has
    /// one there: the open composer's, when it starts a thread on lines
    /// of the file and was not opened on Conversation, or else the one a
    /// sent question's card keeps until its thread arrives. Tracked on
    /// both.
    pub fn composer_card_anchor(&self, path: &str) -> Option<Anchor> {
        self.composer
            .with(|c| {
                c.as_ref()
                    .filter(|c| c.thread_id.is_none() && !c.on_page)
                    .and_then(|c| c.anchor.clone())
            })
            .or_else(|| self.sent_composer.get())
            .filter(|a| a.path == path)
    }

    /// Whether the open composer is drawn as a card in the code: it starts
    /// a thread on lines of the active file, which is loaded and has the
    /// lines, and was not opened on Conversation. A file drawn as a
    /// picture or a preview has no cards. Tracked.
    pub fn composer_is_inline(&self) -> bool {
        let Some(file) = self.active_file().filter(|_| !self.drawn()) else {
            return false;
        };
        let anchor = self.composer.with(|c| {
            c.as_ref()
                .filter(|c| c.thread_id.is_none() && !c.on_page)
                .and_then(|c| c.anchor.clone())
        });
        anchor.is_some_and(|anchor| anchor.path == file.path && card_line(&file, &anchor).is_some())
    }

    /// Whether a follow-up on a thread is drawn inside the thread's card
    /// in the code: the thread has a card in the active file, which is
    /// loaded, drawn as its text and has its lines. Tracked.
    pub fn follow_up_is_inline(&self, thread_id: &str) -> bool {
        let Some(file) = self.active_file().filter(|_| !self.drawn()) else {
            return false;
        };
        self.comment_threads.with(|threads| {
            threads
                .iter()
                .find(|t| t.id == thread_id && !t.outdated && self.thread_visible(t))
                .and_then(|t| t.anchor.as_ref())
                .is_some_and(|a| a.path == file.path && card_line(&file, a).is_some())
        })
    }

    /// Whether the open composer is drawn in the code: a new thread's as a
    /// card under its lines, a follow-up's inside its thread's card. It is
    /// drawn in one place, so Conversation leaves out one drawn here, and
    /// one opened on Conversation is never drawn here. Tracked.
    pub fn composer_in_code(&self) -> bool {
        match self
            .composer
            .with(|c| c.as_ref().map(|c| (c.thread_id.clone(), c.on_page)))
        {
            Some((_, true)) => false,
            Some((Some(thread_id), false)) => self.follow_up_is_inline(&thread_id),
            Some((None, false)) => self.composer_is_inline(),
            None => false,
        }
    }

    /// Open a card drawn as one row, so what is inside it can be seen.
    /// Nothing is written for a card that is open already.
    pub fn expand_card(&self, card: &CardId) {
        if self.thread_resolved(card) {
            if !self.opened_cards.with_untracked(|c| c.contains(card)) {
                self.opened_cards.update(|c| {
                    c.insert(card.clone());
                });
            }
            self.forget_collapsed(card);
            return;
        }
        self.forget_collapsed(card);
    }

    /// A card the reader opened is no longer one they collapsed: a
    /// resolved thread opened and then unresolved on GitHub stays open.
    fn forget_collapsed(&self, card: &CardId) {
        if self.collapsed_cards.with_untracked(|c| c.contains(card)) {
            self.collapsed_cards.update(|c| {
                c.remove(card);
            });
        }
    }

    /// Whether a card is drawn as one row. A resolved thread's is, unless
    /// the reader opened it; any other's is when the reader collapsed it.
    pub fn is_collapsed(&self, card: &CardId) -> bool {
        if self.thread_resolved(card) {
            return !self.opened_cards.with(|c| c.contains(card));
        }
        self.collapsed_cards.with(|c| c.contains(card))
    }

    /// Whether the card is a resolved thread's, or one the reader has just
    /// asked to resolve. Tracked.
    fn thread_resolved(&self, card: &CardId) -> bool {
        let CardId::Thread(id) = card else {
            return false;
        };
        self.is_resolved(id)
    }

    /// Whether a thread is resolved: as asked while the ask is out, else
    /// as the threads say. Tracked on both.
    pub fn is_resolved(&self, thread_id: &str) -> bool {
        if let Some(asked) = self.resolving.with(|r| r.get(thread_id).copied()) {
            return asked;
        }
        self.comment_threads
            .with(|threads| threads.iter().any(|t| t.id == thread_id && t.resolved))
    }

    /// Whether a thread is folded away on Conversation until the reader
    /// shows it: one resolved, and a fixed or dismissed finding's, unless
    /// it holds a draft, which nothing posts from out of sight. A
    /// finding's thread is not resolved on GitHub for being settled here,
    /// so Resolve and Unresolve go by `is_resolved`. Tracked.
    pub fn is_settled(&self, thread_id: &str) -> bool {
        if self.is_resolved(thread_id) {
            return true;
        }
        self.settled_findings.with(|s| s.contains(thread_id))
            && self
                .comment_threads
                .with(|threads| threads.iter().any(|t| t.id == thread_id && !holds_draft(t)))
    }

    /// A finding was fixed or dismissed: its thread folds on Conversation,
    /// as one the reader resolves does, whatever they showed of it before.
    pub fn fold_settled(&self, thread_id: &str) {
        if self
            .shown_resolved
            .with_untracked(|s| s.contains(thread_id))
        {
            self.shown_resolved.update(|s| {
                s.remove(thread_id);
            });
        }
    }

    /// Whether a resolve or unresolve of the thread is not yet answered.
    /// Tracked.
    pub fn is_resolving(&self, thread_id: &str) -> bool {
        self.resolving.with(|r| r.contains_key(thread_id))
    }

    /// The reader resolves a thread, or unresolves it: the thread shows
    /// it before the backend is asked. A thread resolved here folds, in
    /// the code and on Conversation, as one resolved on GitHub arrives
    /// folded, whatever the reader opened before. Whether to ask: not
    /// while an earlier ask about the thread is unanswered.
    pub fn begin_resolve(&self, thread_id: &str, resolve: bool) -> bool {
        if self.resolving.with_untracked(|r| r.contains_key(thread_id)) {
            return false;
        }
        let card = CardId::Thread(thread_id.to_string());
        floem::reactive::Effect::batch(|| {
            if resolve && self.opened_cards.with_untracked(|c| c.contains(&card)) {
                self.opened_cards.update(|c| {
                    c.remove(&card);
                });
            }
            if resolve
                && self
                    .shown_resolved
                    .with_untracked(|s| s.contains(thread_id))
            {
                self.shown_resolved.update(|s| {
                    s.remove(thread_id);
                });
            }
            self.resolving.update(|r| {
                r.insert(thread_id.to_string(), resolve);
            });
        });
        true
    }

    /// The ask about a thread was answered, or did not go: the thread
    /// shows as the thread list says, which the answer came after.
    pub fn settle_resolution(&self, thread_id: &str) {
        if self.resolving.with_untracked(|r| r.contains_key(thread_id)) {
            self.resolving.update(|r| {
                r.remove(thread_id);
            });
        }
    }

    /// A suggestion was sent to be committed under `token`.
    pub fn start_suggestion_commit(&self, token: u64) {
        self.suggestion_commits.update(|c| {
            c.insert(token, None);
        });
    }

    /// How the commit sent under `token` went, kept while its popover
    /// is still waiting on it.
    pub fn settle_suggestion_commit(&self, token: u64, result: Result<(), String>) {
        if self
            .suggestion_commits
            .with_untracked(|c| c.contains_key(&token))
        {
            self.suggestion_commits.update(|c| {
                c.insert(token, Some(result));
            });
        }
    }

    /// The commit sent under `token` is no longer waited on.
    pub fn forget_suggestion_commit(&self, token: u64) {
        // A popover can outlive the window whose review it commits from.
        if self
            .suggestion_commits
            .try_with_untracked(|c| c.is_some_and(|c| c.contains_key(&token)))
        {
            self.suggestion_commits.update(|c| {
                c.remove(&token);
            });
        }
    }

    /// A card has been laid out, and its height takes `rows`: what the
    /// document built from the cards gives it from here on, in place of
    /// the estimate. Nothing is written when that is what it already
    /// says, since the write rebuilds the open file's document.
    pub fn set_card_rows(&self, card: &CardId, rows: usize) {
        if self
            .card_rows
            .with_untracked(|r| r.get(card) == Some(&rows))
        {
            return;
        }
        self.card_rows.update(|r| {
            r.insert(card.clone(), rows);
        });
    }

    /// Whether a thread on Conversation is folded to its header. A
    /// resolved thread's is, or a fixed or dismissed finding's, unless the
    /// reader showed it; any other's is when the reader folded it.
    /// Tracked.
    pub fn is_folded(&self, thread_id: &str) -> bool {
        if self.is_settled(thread_id) {
            return !self.shown_resolved.with(|s| s.contains(thread_id));
        }
        self.folded_threads.with(|f| f.contains(thread_id))
    }

    /// A thread's header on Conversation was clicked, or Show resolved or
    /// Hide resolved: a folded thread opens, an open one folds. A
    /// resolved thread shown is no longer one the reader folded, so it
    /// stays open if it is unresolved.
    pub fn toggle_fold(&self, thread_id: &str) {
        if self.is_settled(thread_id) {
            let showing = self
                .shown_resolved
                .with_untracked(|s| !s.contains(thread_id));
            floem::reactive::Effect::batch(|| {
                self.shown_resolved.update(|s| {
                    if !s.remove(thread_id) {
                        s.insert(thread_id.to_string());
                    }
                });
                if showing
                    && self
                        .folded_threads
                        .with_untracked(|f| f.contains(thread_id))
                {
                    self.folded_threads.update(|f| {
                        f.remove(thread_id);
                    });
                }
            });
            return;
        }
        self.folded_threads.update(|f| {
            if !f.remove(thread_id) {
                f.insert(thread_id.to_string());
            }
        });
    }

    /// Whether a grouped file card on Conversation is folded to its file
    /// header. A group whose threads are all settled (resolved, fixed, or
    /// dismissed) and individually folded folds as a whole; any other folds
    /// when the reader collapsed its file header. Tracked.
    pub fn is_file_group_folded(&self, group_key: &str, thread_ids: &[String]) -> bool {
        if !thread_ids.is_empty()
            && thread_ids
                .iter()
                .all(|id| self.is_settled(id) && self.is_folded(id))
        {
            return true;
        }
        self.folded_file_groups.with(|f| f.contains(group_key))
    }

    /// A grouped file card's header chevron (or Show/Hide resolved) was
    /// clicked. When every thread in the group is settled, opening shows
    /// its threads and hiding folds them back; otherwise it toggles the
    /// file card's own fold while leaving individual thread folds intact.
    pub fn toggle_file_group(&self, group_key: &str, thread_ids: &[String]) {
        let all_settled = !thread_ids.is_empty()
            && floem::reactive::Effect::untrack(|| thread_ids.iter().all(|id| self.is_settled(id)));
        let folded =
            floem::reactive::Effect::untrack(|| self.is_file_group_folded(group_key, thread_ids));
        if all_settled {
            floem::reactive::Effect::batch(|| {
                self.folded_file_groups.update(|f| {
                    f.remove(group_key);
                });
                if folded {
                    self.shown_resolved.update(|s| {
                        for id in thread_ids {
                            s.insert(id.clone());
                        }
                    });
                    self.folded_threads.update(|f| {
                        for id in thread_ids {
                            f.remove(id);
                        }
                    });
                } else {
                    self.shown_resolved.update(|s| {
                        for id in thread_ids {
                            s.remove(id);
                        }
                    });
                }
            });
            return;
        }
        self.folded_file_groups.update(|f| {
            if !f.remove(group_key) {
                f.insert(group_key.to_string());
            }
        });
    }

    /// Ensures a grouped file card is unfolded (for example, when jumping
    /// to a thread inside it from a notification or the Agents panel).
    pub fn unfold_file_group(&self, group_key: &str) {
        if self
            .folded_file_groups
            .with_untracked(|f| f.contains(group_key))
        {
            self.folded_file_groups.update(|f| {
                f.remove(group_key);
            });
        }
    }

    /// Whether the collapsed "other reviews" drawer on a consolidated finding
    /// thread is currently expanded. Tracked.
    pub fn other_reviews_expanded(&self, thread_id: &str) -> bool {
        self.expanded_other_reviews
            .with(|set| set.contains(thread_id))
    }

    /// Toggle whether the other reviewers' comments beneath a consolidated
    /// finding are expanded.
    pub fn toggle_other_reviews(&self, thread_id: &str) {
        self.expanded_other_reviews.update(|set| {
            if !set.remove(thread_id) {
                set.insert(thread_id.to_string());
            }
        });
    }

    /// Whether a thread card's anchored code snippet on Conversation is
    /// expanded past its preview cap. Tracked.
    pub fn anchor_expanded(&self, thread_id: &str) -> bool {
        self.expanded_anchors.with(|set| set.contains(thread_id))
    }

    /// Toggle whether a thread card's anchored code snippet shows all of its
    /// anchored lines or only the first `theme::ANCHOR_LINES`.
    pub fn toggle_anchor_lines(&self, thread_id: &str) {
        self.expanded_anchors.update(|set| {
            if !set.remove(thread_id) {
                set.insert(thread_id.to_string());
            }
        });
    }

    /// The chevron was clicked: a collapsed card opens, an open one
    /// collapses.
    pub fn toggle_card(&self, card: &CardId) {
        if self.thread_resolved(card) {
            let opened = self.opened_cards.with_untracked(|c| !c.contains(card));
            self.opened_cards.update(|c| {
                if !c.remove(card) {
                    c.insert(card.clone());
                }
            });
            if opened {
                self.forget_collapsed(card);
            }
            return;
        }
        self.collapsed_cards.update(|c| {
            if !c.remove(card) {
                c.insert(card.clone());
            }
        });
    }

    /// The worktree's threads, as the backend sent them. A thread arriving
    /// for the first time since launch starts its card collapsed when it
    /// is outdated, and open otherwise; one seen before keeps whatever the
    /// reader left it as. The cards are settled before the threads are
    /// written, so the document built from the threads is built once.
    ///
    /// A sent question's card gives up its rows here, in the same pass
    /// as the threads land, so the thread's card takes the rows in the
    /// one edit rather than the code closing over them and opening
    /// again. Only a thread new since launch can be the question's, and
    /// the threads are sent after every store of the discussion too, so
    /// a batch with nothing new leaves the rows where they are.
    pub fn set_comment_threads(&self, threads: Arc<Vec<CommentThread>>) {
        let new: Vec<(CardId, bool)> = self.known_cards.with_untracked(|known| {
            threads
                .iter()
                .filter(|t| t.anchor.is_some())
                .map(|t| (CardId::Thread(t.id.clone()), t.outdated))
                .filter(|(id, _)| !known.contains(id))
                .collect()
        });
        let arrived = !new.is_empty();
        if arrived {
            let collapsed: Vec<CardId> = new
                .iter()
                .filter(|(_, outdated)| *outdated)
                .map(|(id, _)| id.clone())
                .collect();
            if !collapsed.is_empty() {
                self.collapsed_cards.update(|c| c.extend(collapsed));
            }
            self.known_cards
                .update(|k| k.extend(new.into_iter().map(|(id, _)| id)));
        }
        floem::reactive::Effect::batch(|| {
            if arrived && self.sent_composer.with_untracked(Option::is_some) {
                self.sent_composer.set(None);
                self.forget_composer_rows();
            }
            if arrived || self.comment_threads.with_untracked(|cur| *cur != threads) {
                self.comment_threads.set(threads);
            }
            self.reconcile_composer_for_threads();
        });
    }

    /// Update the set of threads classified as test code, avoiding redundant
    /// notifications when unchanged.
    pub fn set_test_threads(&self, test_threads: Arc<std::collections::BTreeSet<String>>) {
        // Losing the last test thread also removes the filter control.
        if test_threads.is_empty() && self.comment_filter.get_untracked() != CommentFilter::All {
            self.comment_filter.set(CommentFilter::All);
        }
        if self.test_threads.with_untracked(|cur| *cur != test_threads) {
            self.test_threads.set(test_threads);
        }
    }

    /// Whether `thread_id`'s anchored lines sit in test code. Tracked.
    pub fn is_test_thread(&self, thread_id: &str) -> bool {
        self.test_threads.with(|ids| ids.contains(thread_id))
    }

    /// A thread with its own place in Conversation, including settled
    /// findings. A duplicate's initial report lives in Other reviews until
    /// it gains a follow-up or a remote comment.
    pub fn in_conversation(&self, thread: &CommentThread) -> bool {
        !thread.messages.is_empty()
            && (thread.messages.len() > 1
                || !self.duplicate_findings.with(|ids| ids.contains(&thread.id))
                || thread.has_github_message())
    }

    pub fn matches_comment_filter(&self, thread: &CommentThread) -> bool {
        let filter = self.comment_filter.get();
        filter == CommentFilter::All
            || thread.anchor.is_none()
            || filter.matches(self.is_test_thread(&thread.id))
    }

    /// Following a direct link or a draft's location must still work
    /// when the reader has filtered its thread out.
    pub fn reveal_thread(&self, id: &str) {
        if self.comment_filter.get_untracked() == CommentFilter::All {
            return;
        }
        let hidden = floem::reactive::Effect::untrack(|| {
            self.comment_threads.with(|threads| {
                threads
                    .iter()
                    .any(|t| t.id == id && !self.matches_comment_filter(t))
            })
        });
        if hidden {
            self.comment_filter.set(CommentFilter::All);
        }
    }

    /// The composer's laid-out rows are the card's that was, and the next
    /// composer starts on the estimate.
    fn forget_composer_rows(&self) {
        if self
            .card_rows
            .with_untracked(|r| r.contains_key(&CardId::Composer))
        {
            self.card_rows.update(|r| {
                r.remove(&CardId::Composer);
            });
        }
    }

    /// The reveals for a file's content, tracked, so a document built from
    /// them is rebuilt when they change.
    pub fn reveals_for(&self, path: &str, blob: &str) -> Reveals {
        self.reveals.with(|m| {
            m.get(&(path.to_string(), blob.to_string()))
                .cloned()
                .unwrap_or_default()
        })
    }

    /// Show head lines `first` to `last` of a file, inclusive, whatever
    /// fold they are in, and remember it for the file's content.
    pub fn reveal(&self, path: &str, blob: &str, first: usize, last: usize) {
        self.reveals.update(|m| {
            m.entry((path.to_string(), blob.to_string()))
                .or_default()
                .add(first, last);
        });
        self.queue_reveal_write(
            blob,
            RevealWrite::Reveal {
                path: path.to_string(),
                blob: blob.to_string(),
                first: first as u32,
                last: last as u32,
            },
        );
    }

    /// Reveal the lines around a head line of a folded file, for a jump
    /// into a fold: a few of context on either side, as a divider shows
    /// around a change. Nothing for a file shown whole, or one whose line
    /// is not in it. The reveal reaches the editor before this returns:
    /// the effect that rebuilds the document runs on the write.
    pub fn reveal_around(&self, file: &LoadedFile, head_line: usize) {
        self.reveal_lines(file, head_line, head_line);
    }

    /// Reveal head lines `first` to `last` of a folded file and a few of
    /// context on either side, as `reveal_around` does for one line.
    pub fn reveal_lines(&self, file: &LoadedFile, first: usize, last: usize) {
        let folded = floem::reactive::Effect::untrack(|| self.folded(&file.path));
        if !folded || file.buffer.display_line(first).is_none() {
            return;
        }
        self.reveal(
            &file.path,
            &file.blob,
            first.saturating_sub(doc::CONTEXT_LINES),
            last.max(first) + doc::CONTEXT_LINES,
        );
    }

    /// Fold runs back to their default: forget every reveal overlapping
    /// each of `ranges`, the head lines of a run as the folds have it by
    /// default, here and in the store. A divider's Reset gives its own
    /// run's and those of the runs it carries; see `doc::reset_ranges`.
    pub fn reset(&self, path: &str, blob: &str, ranges: &[(usize, usize)]) {
        self.reveals.update(|m| {
            if let Some(reveals) = m.get_mut(&(path.to_string(), blob.to_string())) {
                for &(first, last) in ranges {
                    reveals.remove_overlapping(first, last);
                }
                if reveals.is_empty() {
                    m.remove(&(path.to_string(), blob.to_string()));
                }
            }
        });
        for &(first, last) in ranges {
            self.queue_reveal_write(
                blob,
                RevealWrite::Reset {
                    path: path.to_string(),
                    blob: blob.to_string(),
                    first: first as u32,
                    last: last as u32,
                },
            );
        }
    }

    /// Hand a write to the root view for the backend. A file with no blob
    /// has nothing to key a row by, so its reveals stay in memory.
    fn queue_reveal_write(&self, blob: &str, write: RevealWrite) {
        if blob.is_empty() {
            return;
        }
        self.pending_reveals.update(|w| w.push(write));
    }

    /// How many lines the open file's dividers hide between them, from the
    /// document the editor is laying out: the stacked one, or the head
    /// side of a split. Nothing when no editor is open, when the file is
    /// shown whole, or when the entry is an editor's since rebuilt.
    #[cfg(test)]
    pub fn hidden_lines(&self) -> usize {
        self.docs
            .with(|docs| {
                let docs = docs
                    .as_ref()
                    .filter(|d| d.epoch == self.editor_epoch.get())?;
                // The document's signal lives with its editor; see `LiveDoc`.
                docs.layout
                    .head()
                    .doc
                    .try_with(|doc| doc.map(|d| d.hidden_lines()))
            })
            .unwrap_or(0)
    }

    pub fn fail_load(&self, path: &str) {
        self.loading.update(|m| {
            m.remove(path);
        });
    }

    /// Status of a path in the pull request, for the tree's change markers.
    /// Fold a run event into the thread list in place, so the running block
    /// updates without a reload.
    pub fn apply_run_event(&self, run_id: &str, event: &perch_agent::RunEvent) {
        self.change_run(run_id, |run| {
            crate::ask::apply_run_event(run, event);
        });
    }

    /// What a queued run now waits for, as the thread holding it shows it.
    /// The scheduler says so without reloading the threads.
    pub fn apply_queue_activity(&self, update: &perch_core::RunRecord) {
        if update.status != perch_core::RunStatus::Queued {
            return;
        }
        self.change_run(&update.id, |run| {
            if run.status == perch_core::RunStatus::Queued {
                run.latest_activity = update.latest_activity.clone();
            }
        });
    }

    /// A run asked to stop says so where its thread shows it: the stop is
    /// the scheduler's and comes with no step and no reload of the
    /// threads, and without this the line keeps its Stop and its last
    /// step until the process is gone.
    pub fn apply_stopping(&self, update: &perch_core::RunRecord) {
        use perch_core::RunStatus;
        if update.status != RunStatus::Stopping {
            return;
        }
        self.change_run(&update.id, |run| {
            if run.status != RunStatus::Stopping
                && run.status.can_transition_to(RunStatus::Stopping)
            {
                run.status = RunStatus::Stopping;
            }
        });
    }

    /// The reader told run `run_id` something while it worked.
    pub fn apply_steer(&self, run_id: &str, text: &str) {
        self.change_run(run_id, |run| crate::ask::apply_steer(run, text));
    }

    /// Change run `run_id` where a message holds it. Every agent's steps
    /// come through here, so a run no thread shown holds, as another
    /// item's, changes nothing and tells no one.
    fn change_run(&self, run_id: &str, change: impl Fn(&mut perch_core::RunRecord)) {
        let holds = |t: &CommentThread| {
            t.messages
                .iter()
                .any(|m| m.run.as_ref().is_some_and(|r| r.id == run_id))
        };
        if !self
            .comment_threads
            .with_untracked(|threads| threads.iter().any(holds))
        {
            return;
        }
        self.comment_threads.update(|threads| {
            for run in Arc::make_mut(threads)
                .iter_mut()
                .flat_map(|t| t.messages.iter_mut())
                .filter_map(|m| m.run.as_mut().filter(|r| r.id == run_id))
            {
                change(run);
            }
        });
    }

    /// The pointer came onto `row`, on the element `by`.
    pub fn enter_row(&self, by: floem::ElementId, row: usize) {
        self.enter_row_on(by, row, false);
    }

    /// The pointer came onto `row` of a split's base gutter.
    pub fn enter_base_row(&self, by: floem::ElementId, row: usize) {
        self.enter_row_on(by, row, true);
    }

    fn enter_row_on(&self, by: floem::ElementId, row: usize, base: bool) {
        floem::reactive::Effect::batch(|| {
            self.hovered_line.set(Some(row));
            self.hovered_base.set(base);
            self.hovered_by.set(Some(by));
        });
    }

    /// The pointer left the element `by`. The row goes when `by` is the
    /// element that recorded it, and stays when another has since: see
    /// `hovered_by`.
    pub fn leave_row(&self, by: floem::ElementId) {
        if self.hovered_by.get_untracked() == Some(by) {
            self.hovered_line.set(None);
            self.hovered_by.set(None);
        }
    }

    /// The lines under the editor's selection, as an anchor: the base
    /// lines of one on the base side of a split; else its head lines, or
    /// the base lines when it is all removed lines. `None` when nothing is
    /// selected.
    pub fn anchor_from_selection(&self) -> Option<Anchor> {
        let (first, last) = self.selection.get()?;
        let file = self.active_file()?;
        // A file outside the worktree is a place to read, not part of the
        // review: nothing is anchored in it.
        if file.origin.is_outside() {
            return None;
        }
        if let Some((first, last)) = self.selection_base.get() {
            return self.anchor_on(&file, perch_core::Side::Left, first, last);
        }
        self.anchor_for_display_range(&file, first, last)
    }

    /// An anchor for a display range in a file: on the head lines in it,
    /// or, when it holds none, on the base lines of the removed lines it
    /// is, as github.com anchors a comment on the left of its diff.
    pub fn anchor_for_display_range(
        &self,
        file: &LoadedFile,
        first: usize,
        last: usize,
    ) -> Option<Anchor> {
        let (first, last) = (first.min(last), first.max(last));
        let mut heads = (first..=last).filter_map(|d| file.buffer.head_line(d));
        if let Some(start) = heads.next() {
            let end = heads.next_back().unwrap_or(start);
            return self.anchor_on(file, perch_core::Side::Right, start, end);
        }
        let mut bases = (first..=last).filter_map(|d| match file.buffer.row(d)? {
            Row::Deleted { base_line } => Some(base_line),
            Row::Head { .. } => None,
        });
        let start = bases.next()?;
        let end = bases.next_back().unwrap_or(start);
        self.anchor_on(file, perch_core::Side::Left, start, end)
    }

    /// An anchor on zero-based lines `start` to `end` of one side of a
    /// file, at the commit the lines are of. Under a commit scope that is
    /// the commit, not the branch head: the numbers are its, and the quote
    /// and the outdated check read from it. A base anchor carries the
    /// same commit, as GitHub's left-side comments do: its lines are of
    /// the base that commit is diffed against.
    pub fn anchor_on(
        &self,
        file: &LoadedFile,
        side: perch_core::Side,
        start: usize,
        end: usize,
    ) -> Option<Anchor> {
        let (start, end) = (start.min(end), start.max(end));
        Some(Anchor {
            path: file.path.clone(),
            start_line: start as u32 + 1,
            line: end as u32 + 1,
            side,
            commit_sha: self.lines_commit()?,
        })
    }

    /// The commit lines of a file as Code has it are lines of: the one
    /// the scope shows, else the head.
    fn lines_commit(&self) -> Option<String> {
        let head = self.item.with(|i| {
            i.as_ref()
                .and_then(|i| i.checkout.as_ref())
                .map(|c| c.head_sha.clone())
        })?;
        Some(match self.scope.get_untracked() {
            Scope::Commit { sha } => sha,
            Scope::Run { after, .. } => after,
            _ => head,
        })
    }

    /// Open a composer, for a new thread on `anchor` or the item as a whole,
    /// or a follow-up in `thread_id`.
    ///
    /// A composer on lines of the open file is a card under them, and a
    /// follow-up on a thread with a card in the open file sits inside that
    /// card. Anything that cannot be drawn inline moves to Conversation,
    /// where every item-level thread is available. A card the follow-up
    /// sits inside is opened if it was collapsed, so the box is seen. A
    /// sent question's card gives way to the new composer, since there is
    /// one composer card at a time, and whatever rows the last composer's
    /// card had are forgotten: they were that card's, and this one starts
    /// on the estimate.
    pub fn open_composer(
        &self,
        thread_id: Option<String>,
        anchor: Option<Anchor>,
        draft: String,
        defaults: AgentChoice,
    ) {
        let destination = self.destination_for(thread_id.as_deref(), anchor.as_ref(), defaults);
        self.open_composer_with(thread_id, anchor, draft, destination, None);
    }

    /// Where a new composer about `thread_id` or `anchor` sends.
    fn destination_for(
        &self,
        thread_id: Option<&str>,
        anchor: Option<&Anchor>,
        defaults: AgentChoice,
    ) -> Destination {
        let thread = thread_id.and_then(|id| {
            self.comment_threads
                .with_untracked(|t| t.iter().find(|t| t.id == id).cloned())
        });
        let face = floem::reactive::Effect::untrack(|| self.face_for(thread_id, anchor));
        let destination = self.agent.with_untracked(|agent| {
            default_destination(
                thread.as_ref(),
                anchor,
                self.last_destination[face.index()].get_untracked(),
                self.agent_last.get_untracked(),
                defaults.clone(),
                false,
                agent,
            )
        });
        if destination.is_github()
            && !PostKind::for_target(thread.as_ref(), anchor).offered_untracked(self)
        {
            Destination::agent(self.agent_last.get_untracked().unwrap_or(defaults))
        } else {
            destination
        }
    }

    /// The face a composer about `thread_id` or `anchor` would take: inline
    /// when Files is showing and it has a card in the code, else a card,
    /// on Conversation. Tracked, as the
    /// placement checks are.
    fn face_for(
        &self,
        thread_id: Option<&str>,
        anchor: Option<&Anchor>,
    ) -> crate::review::threads::ThreadFace {
        use crate::review::threads::ThreadFace;
        if self.tab.get() == ItemTab::Conversation {
            return ThreadFace::Card;
        }
        let in_code = match thread_id {
            Some(id) => self.follow_up_is_inline(id),
            None => match (self.active_file(), anchor) {
                (Some(file), Some(a)) => a.path == file.path && card_line(&file, a).is_some(),
                _ => false,
            },
        };
        if in_code {
            ThreadFace::Inline
        } else {
            ThreadFace::Card
        }
    }

    /// Open a composer on a destination the caller chose: Ask about this
    /// goes to an agent whatever the thread's last message was, and a
    /// draft's edit goes back to GitHub with `editing` set to it. It opens
    /// in the code when it has a card there, else on Conversation.
    pub fn open_composer_with(
        &self,
        thread_id: Option<String>,
        anchor: Option<Anchor>,
        draft: String,
        destination: Destination,
        editing: Option<String>,
    ) {
        self.open_composer_at(thread_id, anchor, draft, destination, editing, None);
    }

    /// Start a separate thread under a line in a Conversation snippet.
    pub(super) fn open_snippet_composer(
        &self,
        anchor: Anchor,
        line: SnippetLine,
        defaults: AgentChoice,
    ) {
        let destination = self.destination_for(None, Some(&anchor), defaults);
        self.open_composer_at(
            None,
            Some(anchor),
            String::new(),
            destination,
            None,
            Some(line),
        );
    }

    fn open_composer_at(
        &self,
        thread_id: Option<String>,
        anchor: Option<Anchor>,
        draft: String,
        destination: Destination,
        editing: Option<String>,
        snippet: Option<SnippetLine>,
    ) {
        self.composer_draft.set(draft);
        // A confirm or a refusal was about the composer this replaces.
        self.composer_confirming.set(false);
        self.composer_error.set(None);
        let opening = self.composer_opened.get_untracked() + 1;
        self.composer_opened.set(opening);
        floem::reactive::Effect::batch(|| {
            if self.sent_composer.with_untracked(Option::is_some) {
                self.sent_composer.set(None);
            }
            self.forget_composer_rows();
            let mode = self.composer_mode(thread_id.as_deref());
            let picked = match (&thread_id, &anchor) {
                (None, Some(anchor)) if !snippet.as_ref().is_some_and(|s| s.from_hunk) => {
                    self.picked_for(anchor)
                }
                _ => None,
            };
            let on_page = self.tab.get_untracked() == ItemTab::Conversation;
            self.composer.set(Some(Composer {
                thread_id,
                anchor,
                destination,
                opening,
                restored: false,
                editing,
                mode,
                picked,
                on_page,
                snippet,
            }));
        });
        let in_code = self.composer_in_code_untracked();
        if !in_code && self.tab.get_untracked() != ItemTab::Conversation {
            self.show_tab(ItemTab::Conversation);
        } else if let Some(id) = self
            .composer
            .with_untracked(|c| c.as_ref().and_then(|c| c.thread_id.clone()))
        {
            self.expand_card(&CardId::Thread(id));
        }
    }

    /// Where lines of `anchor`'s file were picked, when its file is loaded
    /// under a scope other than Branch. The base path is the changed
    /// list's, which is the open scope's, so it is only taken for a file
    /// loaded under that scope.
    fn picked_for(&self, anchor: &Anchor) -> Option<Picked> {
        let loaded = self.files.with_untracked(|files| {
            files.get(&anchor.path).map(|f| {
                let source = (!f.truncated)
                    .then(|| match anchor.side {
                        perch_core::Side::Left => {
                            f.base_buffer.as_ref().map(|b| Arc::clone(&b.text))
                        }
                        perch_core::Side::Right => Some(head_text(&f.buffer).into()),
                    })
                    .flatten();
                (f.scope.clone(), source)
            })
        });
        let (scope, source) = loaded.unwrap_or_else(|| (self.scope.get_untracked(), None));
        if scope == Scope::Branch {
            return None;
        }
        let base_path = (scope == self.scope.get_untracked())
            .then(|| {
                self.changed_files.with_untracked(|files| {
                    files
                        .iter()
                        .find(|f| f.path == anchor.path)
                        .and_then(|f| f.old_path.clone())
                })
            })
            .flatten()
            .unwrap_or_else(|| anchor.path.clone());
        Some(Picked {
            scope,
            base_path,
            source,
        })
    }

    /// Move the open composer to Conversation, `on_page`, or to the code,
    /// draft and all: Follow up… was clicked under its thread on the tab
    /// that does not hold it.
    pub fn move_composer(&self, on_page: bool) {
        let moves = self
            .composer
            .with_untracked(|c| c.as_ref().is_some_and(|c| c.on_page != on_page));
        if moves {
            self.composer.update(|c| {
                if let Some(c) = c {
                    c.on_page = on_page;
                    c.restored = false;
                }
            });
        }
    }

    /// Unfold a thread on Conversation and expand its card in Code so a
    /// restored composer inside it stays visible even if the thread was
    /// resolved, settled, or folded while away.
    fn ensure_composer_thread_visible(&self, thread_id: &str) {
        self.expand_card(&CardId::Thread(thread_id.to_string()));
        if floem::reactive::Effect::untrack(|| self.is_settled(thread_id))
            && !self
                .shown_resolved
                .with_untracked(|s| s.contains(thread_id))
        {
            self.shown_resolved.update(|s| {
                s.insert(thread_id.to_string());
            });
        }
        if self
            .folded_threads
            .with_untracked(|f| f.contains(thread_id))
        {
            self.folded_threads.update(|f| {
                f.remove(thread_id);
            });
        }
    }

    /// Close an edit whose target disappeared and unfold a restored
    /// thread that arrived resolved or outdated.
    fn reconcile_composer_for_threads(&self) {
        if self.historical_review.with_untracked(Option::is_some) {
            return;
        }
        let Some((thread_id, editing, github, restored)) = self.composer.with_untracked(|c| {
            let c = c.as_ref()?;
            let thread_id = c.thread_id.clone()?;
            Some((
                thread_id,
                c.editing.clone(),
                c.destination.is_github(),
                c.restored,
            ))
        }) else {
            return;
        };
        let found = self.comment_threads.with_untracked(|threads| {
            threads.iter().find(|t| t.id == thread_id).map(|thread| {
                editing.as_deref().is_none_or(|msg| {
                    thread
                        .messages
                        .iter()
                        .any(|m| m.id == msg && (github || m.is_draft()))
                })
            })
        });
        match found {
            Some(true) => {}
            // If the draft was posted or discarded while the reader was
            // asking a model, keep the question as a private follow-up.
            Some(false) if !github => self.composer.update(|c| {
                if let Some(c) = c {
                    c.editing = None;
                }
            }),
            Some(false) | None => return self.close_composer(),
        }
        if restored {
            self.ensure_composer_thread_visible(&thread_id);
        }
    }

    /// Close an in-place edit composer once the item's comments or
    /// discussion have arrived if its target no longer exists.
    pub(crate) fn reconcile_composer_for_comments(&self) {
        let Some(target) = self.composer.with_untracked(|c| {
            let c = c.as_ref()?;
            if c.thread_id.is_some() {
                return None;
            }
            c.editing.clone()
        }) else {
            return;
        };
        let loaded = self.issue.with_untracked(Option::is_some)
            || self.discussion.with_untracked(Option::is_some);
        if loaded && self.github_comment_place(&target).is_none() {
            self.close_composer();
        }
    }

    /// Switch to Code and clear any restored flag so the inline composer
    /// takes keyboard focus as it does when freshly opened.
    pub(crate) fn focus_code_composer(&self) {
        self.clear_composer_restored();
        self.show_tab(ItemTab::Code);
    }

    /// Mark a restored composer as active once the reader engages with it.
    pub(crate) fn clear_composer_restored(&self) {
        if self
            .composer
            .with_untracked(|c| c.as_ref().is_some_and(|c| c.restored))
        {
            self.composer.update(|c| {
                if let Some(c) = c {
                    c.restored = false;
                }
            });
        }
    }

    /// Ask about the item as a whole, from Conversation; or, while a
    /// composer is open in the code, go back to it there rather than throw
    /// its draft away for a new one.
    pub fn ask_on_page(&self, defaults: AgentChoice) {
        if self.composer_in_code_untracked() {
            self.focus_code_composer();
            return;
        }
        self.open_composer(None, None, String::new(), defaults);
    }

    /// Close the composer and forget its draft. A composer card's rows go
    /// with it.
    pub fn close_composer(&self) {
        floem::reactive::Effect::batch(|| {
            self.composer.set(None);
            self.forget_composer_rows();
        });
        self.composer_draft.set(String::new());
        self.composer_confirming.set(false);
        self.composer_error.set(None);
        self.close_menu.set(None);
        // The box goes with the composer and is never told it lost focus,
        // so the flag that stands the keys down is cleared here.
        self.composer_focused.set(false);
    }

    /// The composer's question went to the backend, and the composer is
    /// closed. A composer that was a card in the code leaves its rows
    /// where they are, under its anchor, for the thread's card to take
    /// when the thread arrives; see `sent_composer`.
    pub fn composer_sent(&self) {
        let card = floem::reactive::Effect::untrack(|| self.composer_is_inline())
            .then(|| {
                self.composer
                    .with_untracked(|c| c.as_ref().and_then(|c| c.anchor.clone()))
            })
            .flatten();
        floem::reactive::Effect::batch(|| {
            self.composer.set(None);
            match card {
                Some(anchor) => self.sent_composer.set(Some(anchor)),
                None => self.forget_composer_rows(),
            }
        });
        self.composer_draft.set(String::new());
        self.composer_confirming.set(false);
        self.composer_error.set(None);
        self.composer_focused.set(false);
    }

    /// Change where the composer's text goes. The confirm, if one was up,
    /// was about the old destination and goes.
    /// What a composer starts on: a follow-up on its thread's last run;
    /// a new question on what was last picked on the item, else Work on
    /// a branch Perch made, which is there to be worked on, and Ask on
    /// anything else. Whether Work is allowed at all is the view's and the
    /// backend's to say.
    fn composer_mode(&self, thread_id: Option<&str>) -> perch_core::RunMode {
        use perch_core::RunMode;
        let last = thread_id.and_then(|id| {
            self.comment_threads.with_untracked(|threads| {
                threads
                    .iter()
                    .find(|t| t.id == id)
                    .and_then(|t| t.last_mode())
            })
        });
        if let Some(mode) = last {
            return mode;
        }
        self.item.with_untracked(|item| {
            let Some(item) = item else {
                return RunMode::Ask;
            };
            if let Some(mode) = self.work_modes.with_untracked(|m| m.get(&item.id).copied()) {
                return mode;
            }
            let made_here =
                item.subject.is_none() && item.checkout.as_ref().is_some_and(|c| c.owned);
            if made_here {
                RunMode::Work
            } else {
                RunMode::Ask
            }
        })
    }

    /// Switch the open composer between Ask and Work, and remember it for
    /// the item. Not on an issue, whose Work is Start work, done once: its
    /// next question is a question again.
    pub fn set_composer_mode(&self, mode: perch_core::RunMode) {
        self.composer.update(|c| {
            if let Some(c) = c {
                c.mode = mode;
            }
        });
        if let Some(id) = self.item.with_untracked(|i| {
            i.as_ref()
                .filter(|i| !matches!(i.subject, Some(perch_core::ItemSubject::Issue(_))))
                .map(|i| i.id.clone())
        }) {
            self.work_modes.update(|m| {
                m.insert(id, mode);
            });
        }
    }

    pub fn set_destination(&self, destination: Destination) {
        self.composer.update(|c| {
            if let Some(c) = c {
                c.destination = destination;
            }
        });
        self.composer_confirming.set(false);
    }

    /// The open composer's text is on its way to the pull request's
    /// conversation as an issue comment. That composer stays open and
    /// still until `settle_issue_comment` says how it went.
    pub fn start_posting(&self, token: u64, body: String) {
        self.start_sending(token, body, false, false, false);
    }

    /// The open composer's suggestion is going into the worktree's file,
    /// settled by `settle_issue_comment` as a comment is.
    pub fn start_applying(&self, token: u64, body: String) {
        self.start_sending(token, body, false, true, false);
    }

    /// The pull request is being closed from the open composer, with
    /// its text as a comment first when there is any. The composer is
    /// still until `settle_issue_comment`, as for a comment.
    pub fn start_closing(&self, token: u64, body: String) {
        self.start_sending(token, body, true, false, false);
    }

    /// A saved draft is being replaced by a private question to a model.
    /// The composer stays open until `Event::QuestionSent` says whether
    /// the run was admitted, so a refusal keeps the edited text.
    pub fn start_asking(&self, token: u64, body: String) {
        self.start_sending(token, body, false, false, true);
    }

    fn start_sending(
        &self,
        token: u64,
        body: String,
        closing: bool,
        applying: bool,
        sending: bool,
    ) {
        let opening = self
            .composer
            .with_untracked(|c| c.as_ref().map(|c| c.opening))
            .unwrap_or_default();
        self.composer_confirming.set(false);
        self.composer_error.set(None);
        self.posting.set(Some(Posting {
            token,
            opening,
            body,
            closing,
            applying,
            sending,
        }));
    }

    /// Whether the composer opened as `opening` has an issue comment in
    /// flight, and so is still. Tracked.
    pub fn posting_from(&self, opening: u64) -> bool {
        self.posting
            .with(|p| p.as_ref().is_some_and(|p| p.opening == opening))
    }

    /// The backend answered the issue comment in flight. Posted, the
    /// composer that sent it closes and the comment is in the timeline
    /// through the discussion the backend already sent; refused, the
    /// text stays in its box with the reason under it. An answer to a
    /// send that is not the one in flight is ignored, and one whose
    /// composer was put away since only clears the flight.
    pub fn settle_issue_comment(&self, token: u64, result: Result<(), String>) {
        let sent_from = self
            .posting
            .with_untracked(|p| p.as_ref().filter(|p| p.token == token).map(|p| p.opening));
        let Some(sent_from) = sent_from else {
            return;
        };
        self.posting.set(None);
        let still_open = self
            .composer
            .with_untracked(|c| c.as_ref().is_some_and(|c| c.opening == sent_from));
        if !still_open {
            return;
        }
        match result {
            // No thread comes of a comment or a suggestion put in the
            // file, so a card's rows are not kept for one.
            Ok(()) => {
                self.composer_sent();
                self.drop_sent_placeholder();
            }
            Err(message) => self.composer_error.set(Some(message)),
        }
    }

    /// Use the same target for the destination picker and the send action.
    /// A missing thread must never turn a reply into a top-level comment.
    fn post_kind(&self, composer: &Composer) -> Option<PostKind> {
        let anchor = composer.anchor.as_ref();
        let Some(id) = composer.thread_id.as_deref() else {
            return Some(PostKind::for_target(None, anchor));
        };
        self.comment_threads.with_untracked(|threads| {
            let thread = threads.iter().find(|t| t.id == id)?;
            let kind = PostKind::for_target(Some(thread), anchor);
            Some(match kind {
                PostKind::Reply if composer.editing.is_some() => PostKind::ReviewDraft,
                _ => kind,
            })
        })
    }

    /// A comment about the item as a whole posts at once. Untracked.
    pub fn posts_issue_comment(&self, composer: &Composer) -> bool {
        self.post_kind(composer) == Some(PostKind::IssueComment)
    }

    /// A reply posts at once. A draft being edited stays a draft. Untracked.
    pub fn posts_reply(&self, composer: &Composer) -> bool {
        self.post_kind(composer) == Some(PostKind::Reply)
    }

    /// The backend complained about something, which may be the send
    /// whose thread a sent question's card is waiting for. The card's rows
    /// are given up, so a failed send does not leave blank rows under the
    /// lines; a thread that does arrive after all brings its own card.
    pub fn drop_sent_placeholder(&self) {
        if self.sent_composer.with_untracked(Option::is_none) {
            return;
        }
        floem::reactive::Effect::batch(|| {
            self.sent_composer.set(None);
            self.forget_composer_rows();
        });
    }

    /// Whether GitHub is a destination for `composer`. Untracked.
    pub fn github_offered(&self, composer: &Composer) -> bool {
        self.post_kind(composer)
            .is_some_and(|kind| kind.offered_untracked(self))
    }

    /// Quote Reply and Post to GitHub track the pull request or issue,
    /// which may load after the thread.
    pub(super) fn github_offered_on(self, thread: &CommentThread) -> impl Fn() -> bool + 'static {
        let kind = PostKind::for_target(Some(thread), None);
        move || kind.offered(&self)
    }

    /// Every draft in the open item, in thread order and time order within
    /// a thread: what the review form lists and the gutter marks. A
    /// tracked read over the threads.
    pub fn drafts(&self) -> Vec<Draft> {
        self.comment_threads.with(|threads| drafts_of(threads))
    }

    /// The thread whose anchor ends on a display line of the open file,
    /// where its marker goes: on the last line, beside the card under it,
    /// as github.com puts a range's thread under its last line. A left-side
    /// anchor ends on its base row: an exact ghost when the line was
    /// changed or removed, otherwise the head row paired with it.
    #[cfg(test)]
    pub fn thread_ending_at(
        &self,
        file: &LoadedFile,
        display_line: usize,
    ) -> Option<CommentThread> {
        self.comment_threads.with(|t| {
            t.iter()
                .filter(|thread| !thread.outdated && self.thread_visible(thread))
                .find(|t| {
                    t.anchor.as_ref().is_some_and(|a| {
                        a.path == file.path
                            && display_line_of_anchor_line(file, a.side, a.start_line.max(a.line))
                                == Some(display_line)
                    })
                })
                .cloned()
        })
    }

    /// Map every display line in `file` that has a current thread ending on it
    /// to its first matching thread badge in one O(T) pass without cloning
    /// `CommentThread`s.
    pub(crate) fn thread_marks_at(
        &self,
        file: &LoadedFile,
    ) -> HashMap<usize, (String, perch_core::ThreadOrigin, bool, bool)> {
        self.comment_threads.with(|threads| {
            let mut out = HashMap::new();
            for thread in threads.iter() {
                let Some(anchor) = thread.anchor.as_ref() else {
                    continue;
                };
                if anchor.path != file.path || thread.outdated || !self.thread_visible(thread) {
                    continue;
                }
                if let Some(display_line) = display_line_of_anchor_line(
                    file,
                    anchor.side,
                    anchor.start_line.max(anchor.line),
                ) {
                    out.entry(display_line).or_insert_with(|| {
                        let draft = thread.messages.iter().any(|m| m.is_draft());
                        (thread.id.clone(), thread.origin, thread.outdated, draft)
                    });
                }
            }
            out
        })
    }

    /// Map every zero-based line on `side` of `file` that has a current thread
    /// ending on it to its first matching thread badge in one O(T) pass without
    /// cloning `CommentThread`s.
    pub(crate) fn thread_marks_on(
        &self,
        file: &LoadedFile,
        side: perch_core::Side,
    ) -> HashMap<usize, (String, perch_core::ThreadOrigin, bool, bool)> {
        self.comment_threads.with(|threads| {
            let mut out = HashMap::new();
            for thread in threads.iter() {
                let Some(anchor) = thread.anchor.as_ref() else {
                    continue;
                };
                if anchor.path != file.path
                    || anchor.side != side
                    || thread.outdated
                    || !self.thread_visible(thread)
                {
                    continue;
                }
                let last = anchor.start_line.max(anchor.line);
                if let Some(line) = last.checked_sub(1).map(|l| l as usize) {
                    out.entry(line).or_insert_with(|| {
                        let draft = thread.messages.iter().any(|m| m.is_draft());
                        (thread.id.clone(), thread.origin, thread.outdated, draft)
                    });
                }
            }
            out
        })
    }

    /// The current thread whose anchor ends on a zero-based line of one
    /// particular side. Split gutters use this so a paired row does not show
    /// a left-side marker in the head gutter, or vice versa.
    #[cfg(test)]
    pub fn thread_ending_on(
        &self,
        file: &LoadedFile,
        side: perch_core::Side,
        line: usize,
    ) -> Option<CommentThread> {
        self.comment_threads.with(|threads| {
            threads
                .iter()
                .filter(|thread| !thread.outdated && self.thread_visible(thread))
                .find(|thread| {
                    thread.anchor.as_ref().is_some_and(|anchor| {
                        let last = anchor.start_line.max(anchor.line);
                        anchor.path == file.path
                            && anchor.side == side
                            && last.checked_sub(1).map(|line| line as usize) == Some(line)
                    })
                })
                .cloned()
        })
    }

    /// Whether a thread is drawn in Code. Within the selection, a draft
    /// stays visible even on a settled finding. The submission list reads
    /// all threads directly, including drafts outside the selection.
    pub fn thread_visible(&self, thread: &CommentThread) -> bool {
        if !self.matches_comment_filter(thread) {
            return false;
        }
        if holds_draft(thread) {
            return true;
        }
        !thread.messages.is_empty()
            && !self
                .settled_findings
                .with(|settled| settled.contains(&thread.id))
    }

    /// Takes note of which of the item's findings are fixed, dismissed, or
    /// linked as duplicates.
    pub fn settle_findings(&self, findings: &[ReviewFindingSummary]) {
        let settled: HashSet<String> = findings
            .iter()
            .filter(|summary| !summary.is_actionable())
            .map(|summary| summary.finding.thread_id.clone())
            .collect();
        if self.settled_findings.with_untracked(|was| *was != settled) {
            self.settled_findings.set(settled);
        }
        let duplicates: HashSet<String> = findings
            .iter()
            .filter(|summary| summary.finding.duplicate_of.is_some())
            .map(|summary| summary.finding.thread_id.clone())
            .collect();
        if self
            .duplicate_findings
            .with_untracked(|was| *was != duplicates)
        {
            self.duplicate_findings.set(duplicates);
        }
        if let Some(thread_id) = self.composer.with_untracked(|c| {
            c.as_ref()
                .filter(|c| c.restored)
                .and_then(|c| c.thread_id.clone())
        }) {
            if floem::reactive::Effect::untrack(|| self.is_settled(&thread_id)) {
                self.ensure_composer_thread_visible(&thread_id);
            }
        }
    }

    pub fn status_of(&self, path: &str) -> Option<ChangeStatus> {
        self.changed_files
            .with(|files| files.iter().find(|f| f.path == path).map(|f| f.status))
    }
}

/// A file's cards: the current threads anchored in it, the reader's own
/// and GitHub's alike, oldest first, so two under one line stack in the
/// order they were made; then the composer, when `composer` is the anchor
/// of its card in the file. A card sits under the last line of its
/// anchor, after any ghost spliced under that line, and takes the rows in
/// `rows` when the card has been laid out, else the estimate, and one row
/// when collapsed. A thread whose last line the file does not have,
/// because its anchor has gone stale past the end, has nowhere to sit and
/// gets no card.
pub fn cards_of(
    threads: &[CommentThread],
    composer: Option<&Anchor>,
    file: &LoadedFile,
    collapsed: &HashSet<CardId>,
    rows: &HashMap<CardId, usize>,
) -> Vec<Card> {
    let rows_for = |id: &CardId, estimate: &dyn Fn(bool) -> usize| {
        let is_collapsed = collapsed.contains(id);
        match rows.get(id) {
            Some(&rows) if !is_collapsed => rows,
            _ => estimate(is_collapsed),
        }
    };

    let mut anchored: Vec<&CommentThread> = threads
        .iter()
        .filter(|t| !t.outdated)
        .filter(|t| t.anchor.as_ref().is_some_and(|a| a.path == file.path))
        .collect();
    anchored.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut out: Vec<Card> = anchored
        .into_iter()
        .filter_map(|t| {
            let after_display_line = card_line(file, t.anchor.as_ref()?)?;
            let id = CardId::Thread(t.id.clone());
            let rows = rows_for(&id, &|collapsed| doc::estimate_rows(t, collapsed));
            Some(Card {
                id,
                after_display_line,
                rows,
                side: t.anchor.as_ref()?.side,
            })
        })
        .collect();

    if let Some(composer) = composer {
        if let Some(after_display_line) = card_line(file, composer) {
            let rows = rows
                .get(&CardId::Composer)
                .copied()
                .unwrap_or(doc::COMPOSER_ROWS);
            out.push(Card {
                id: CardId::Composer,
                after_display_line,
                rows,
                side: composer.side,
            });
        }
    }
    out
}

/// The display line a card for an anchor goes after. A right-side card goes
/// after its head line and any deletion belonging under that line. A
/// left-side card goes after the exact base row: its ghost when changed or
/// removed, or the aligned head row when unchanged. `None` when the file
/// does not have the line on that side.
pub(crate) fn card_line(file: &LoadedFile, anchor: &Anchor) -> Option<usize> {
    let last = anchor.start_line.max(anchor.line);
    match anchor.side {
        perch_core::Side::Left => {
            let display = display_line_of_anchor_line(file, anchor.side, last)?;
            match file.buffer.row(display)? {
                Row::Deleted { .. } => Some(display),
                Row::Head { head_line, .. } => display_line_with_ghosts(&file.buffer, head_line),
            }
        }
        perch_core::Side::Right => {
            let last = last.checked_sub(1)? as usize;
            display_line_with_ghosts(&file.buffer, last)
        }
    }
}

/// Where a one-based line on one side of the diff appears in the unified
/// display. Head lines map directly. A base line prefers its ghost because a
/// rewritten line also has a paired head row; an unchanged base line has no
/// ghost and maps through the split alignment instead.
fn display_line_of_anchor_line(
    file: &LoadedFile,
    side: perch_core::Side,
    line: u32,
) -> Option<usize> {
    let line = line.checked_sub(1)? as usize;
    match side {
        perch_core::Side::Right => file.buffer.display_line(line),
        perch_core::Side::Left => display_line_of_base_line(file, line),
    }
}

/// Where a zero-based base line appears in the unified display, as
/// `display_line_of_anchor_line` maps the left side.
pub(crate) fn display_line_of_base_line(file: &LoadedFile, line: usize) -> Option<usize> {
    file.display_of_base(line)
}

/// The head ranges corresponding to a left-side anchor, for folds. Removed
/// base lines have no head range and need none: ghosts are changed rows and
/// are never folded. Consecutive aligned head lines stay one range.
fn aligned_head_ranges(file: &LoadedFile, anchor: &Anchor) -> Vec<(usize, usize)> {
    let first = anchor.start_line.min(anchor.line) as usize;
    let last = anchor.start_line.max(anchor.line) as usize;
    let mut out: Vec<(usize, usize)> = Vec::new();
    for head in file.alignment.iter().filter_map(|&(base, head)| {
        let base = base?.get() as usize;
        (first..=last)
            .contains(&base)
            .then_some(head)
            .flatten()
            .map(|h| h.get() as usize - 1)
    }) {
        match out.last_mut() {
            Some((_, end)) if end.checked_add(1) == Some(head) => *end = head,
            _ => out.push((head, head)),
        }
    }
    out
}

/// The display line a card under a head line goes after: the line's own,
/// or the last of the ghosts spliced under it. The buffer splices a run
/// of removed lines above the head line that follows them, so the run
/// after a line is under it when that next line is unchanged, or there
/// is none: lines removed and nothing put in their place. When the next
/// line is changed, the run is its rewrite's old side, which the split
/// pairs with it, and the card goes before the run on both layouts.
fn display_line_with_ghosts(buffer: &DisplayBuffer, head_line: usize) -> Option<usize> {
    let display = buffer.display_line(head_line)?;
    let ghosts = (display + 1..)
        .take_while(|&d| matches!(buffer.row(d), Some(Row::Deleted { .. })))
        .count();
    let next = buffer.row(display + 1 + ghosts);
    let under = next.is_none_or(|r| r.status() == Some(LineStatus::Unchanged));
    Some(if under { display + ghosts } else { display })
}

/// The head lines current threads are anchored on in a file, as inclusive
/// zero-based ranges, which the folds keep in view: each from its first
/// line to its last, the reader's own and GitHub's alike. One on the base
/// side has nowhere in the head to be and does not count.
pub fn anchors_of(threads: &[CommentThread], path: &str) -> Vec<(usize, usize)> {
    threads
        .iter()
        .filter(|t| !t.outdated)
        .filter_map(|t| t.anchor.as_ref())
        .filter(|a| a.path == path && a.side == perch_core::Side::Right)
        .map(|a| {
            let (first, last) = (a.start_line.min(a.line), a.start_line.max(a.line));
            (
                first.saturating_sub(1) as usize,
                last.saturating_sub(1) as usize,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file asks the server of its own language, and a name in prose
    /// any server that can answer.
    #[test]
    fn a_file_is_served_by_its_own_languages_server() {
        use perch_lsp::{ServerKind, Status};
        let mut statuses = ServerStatuses::default();
        assert!(!statuses.usable_for("src/lib.rs"));
        assert!(!statuses.any_usable());
        assert_eq!(
            statuses.unusable_reason("src/lib.rs").as_deref(),
            Some("rust-analyzer not started")
        );
        statuses.set(ServerKind::RustAnalyzer, Status::Starting);
        assert_eq!(
            statuses.unusable_reason("src/lib.rs").as_deref(),
            Some("rust-analyzer starting")
        );
        statuses.set(ServerKind::RustAnalyzer, Status::Ready);
        assert!(statuses.usable_for("src/lib.rs"));
        assert!(statuses.any_usable());
        assert_eq!(statuses.unusable_reason("src/lib.rs"), None);
        assert!(!statuses.usable_for("README.md"));
        assert!(statuses.unusable_reason("README.md").is_some());
    }

    fn changed(path: &str, blob: Option<&str>) -> ChangedFile {
        ChangedFile {
            path: path.into(),
            old_path: None,
            status: if blob.is_some() {
                ChangeStatus::Modified
            } else {
                ChangeStatus::Deleted
            },
            additions: 1,
            deletions: 1,
            binary: false,
            head_blob: blob.map(String::from),
        }
    }

    /// Three files with content and one deletion, with `b` viewed.
    fn state() -> ReviewState {
        let state = ReviewState::new();
        state.changed_files.set(Arc::new(vec![
            changed("a.rs", Some("blob-a")),
            changed("b.rs", Some("blob-b")),
            changed("gone.rs", None),
            changed("c.rs", Some("blob-c")),
        ]));
        state.viewed.set(Arc::new(
            [("b.rs".to_string(), "blob-b".to_string())]
                .into_iter()
                .collect(),
        ));
        state
    }

    #[test]
    fn viewed_is_by_path_and_blob_and_a_deletion_by_a_fixed_key() {
        let state = state();
        let files = state.changed_files.get();
        assert!(state.is_viewed(&files[1]));
        assert!(!state.is_viewed(&files[0]));
        assert!(
            !state.is_viewed(&changed("b.rs", Some("blob-b2"))),
            "a new blob is new content"
        );
        assert!(!state.is_viewed(&files[2]));
        assert_eq!(state.viewed_count(), (1, 4));

        state.viewed.update(|v| {
            Arc::make_mut(v).insert(("gone.rs".into(), perch_git::DELETED_VIEWED_KEY.into()));
        });
        assert!(state.is_viewed(&files[2]), "a deletion can be marked");
        assert_eq!(state.viewed_count(), (2, 4));
    }

    #[test]
    fn next_unviewed_skips_viewed_files_and_wraps_both_ways() {
        let state = state();
        // b is viewed, so it is stepped over; the deletion is not.
        assert_eq!(
            state.next_unviewed(Some("a.rs"), true).as_deref(),
            Some("gone.rs")
        );
        assert_eq!(
            state.next_unviewed(Some("gone.rs"), true).as_deref(),
            Some("c.rs")
        );
        assert_eq!(
            state.next_unviewed(Some("c.rs"), true).as_deref(),
            Some("a.rs"),
            "wraps forward"
        );
        assert_eq!(
            state.next_unviewed(Some("a.rs"), false).as_deref(),
            Some("c.rs"),
            "wraps back"
        );
        assert_eq!(
            state.next_unviewed(Some("gone.rs"), false).as_deref(),
            Some("a.rs")
        );
        // No open file: the first from either end.
        assert_eq!(state.next_unviewed(None, true).as_deref(), Some("a.rs"));
        assert_eq!(state.next_unviewed(None, false).as_deref(), Some("c.rs"));
        // A file outside the list counts as none open.
        assert_eq!(
            state.next_unviewed(Some("elsewhere.rs"), true).as_deref(),
            Some("a.rs")
        );
    }

    #[test]
    fn a_new_changed_list_is_in_tree_order_and_opens_the_way_to_what_is_new() {
        let state = ReviewState::new();
        // Git's order: bytewise, so src/main.rs comes before src/ui/.
        state.set_changed_files(Arc::new(vec![
            changed("src/main.rs", Some("blob-m")),
            changed("src/ui/row.rs", Some("blob-r")),
            changed("README.md", Some("blob-d")),
        ]));
        let order: Vec<String> = state
            .changed_files
            .with(|f| f.iter().map(|f| f.path.clone()).collect());
        assert_eq!(
            order,
            ["src/ui/row.rs", "src/main.rs", "README.md"],
            "the tree's order: ui/ before main.rs"
        );
        assert_eq!(
            state.next_unviewed(None, true).as_deref(),
            Some("src/ui/row.rs"),
            "the next key starts at the top row"
        );
        let expanded = state.expanded.get();
        assert!(expanded.contains("src") && expanded.contains("src/ui"));

        // The reader shuts src/ui, and the poll rereads the same list.
        state
            .expanded
            .update(|e| crate::review::tree::toggle(e, "src/ui"));
        state.set_changed_files(state.changed_files.get());
        assert!(
            !state.expanded.get().contains("src/ui"),
            "nothing new, nothing reopened"
        );

        // A file in a new directory opens the way to it, and only it.
        state.set_changed_files(Arc::new(vec![
            changed("src/main.rs", Some("blob-m")),
            changed("src/ui/row.rs", Some("blob-r")),
            changed("docs/guide.md", Some("blob-g")),
        ]));
        let expanded = state.expanded.get();
        assert!(expanded.contains("docs"));
        assert!(!expanded.contains("src/ui"));
    }

    /// Showing an opened file in the tree opens the way to it and asks
    /// the rail to scroll to it; a file the filter hides turns the filter
    /// off, and one with no row does nothing.
    #[test]
    fn showing_a_file_in_the_tree_turns_the_filter_off_when_it_hides_the_file() {
        let state = ReviewState::new();
        state.tree.set(Arc::new(
            [
                "src",
                "src/a.rs",
                "src/untouched.rs",
                "docs",
                "docs/guide.md",
            ]
            .into_iter()
            .map(|path| perch_git::TreeEntry::new(path, !path.contains('.')))
            .collect(),
        ));
        state.set_changed_files(Arc::new(vec![
            changed("src/a.rs", Some("blob-a")),
            changed("src/gone.rs", None),
        ]));
        state
            .expanded
            .update(|e| crate::review::tree::toggle(e, "src"));
        assert!(state.changed_only.get(), "the filter starts on");

        // A changed file is in the filtered tree: the filter stays.
        state.show_in_tree("src/a.rs");
        assert!(state.changed_only.get());
        assert!(state.expanded.get().contains("src"), "the way to it opened");
        assert_eq!(state.scroll_to_row.get().as_deref(), Some("src/a.rs"));
        // So is a deleted one, though the worktree lacks it.
        state.scroll_to_row.set(None);
        state.show_in_tree("src/gone.rs");
        assert!(state.changed_only.get());
        assert_eq!(state.scroll_to_row.get().as_deref(), Some("src/gone.rs"));

        // A file the branch left alone is not, so the whole worktree shows.
        state.show_in_tree("docs/guide.md");
        assert!(!state.changed_only.get(), "the filter came off");
        assert!(state.expanded.get().contains("docs"));
        assert_eq!(state.scroll_to_row.get().as_deref(), Some("docs/guide.md"));

        // Nothing to show for a file with no row: one the listing lacks,
        // or one outside the worktree.
        state.changed_only.set(true);
        state.scroll_to_row.set(None);
        state.show_in_tree("target/out.rs");
        state.show_in_tree("/Users/me/.cargo/registry/src/index/tokio-1.40.0/src/lib.rs");
        assert!(state.changed_only.get(), "the filter stands");
        assert_eq!(state.scroll_to_row.get(), None);
        assert!(!state.expanded.get().contains("target"));

        // With nothing changed the tree is whole already, and the flag is
        // the reader's to keep.
        state.set_changed_files(Arc::new(Vec::new()));
        state.show_in_tree("src/untouched.rs");
        assert!(state.changed_only.get());
        assert_eq!(
            state.scroll_to_row.get().as_deref(),
            Some("src/untouched.rs")
        );
    }

    #[test]
    fn the_anchors_in_a_file_are_its_threads_head_side_lines() {
        use perch_core::{CommentThread, Side, ThreadOrigin};
        let at = "2026-09-18T09:59:00Z".parse().unwrap();
        let thread =
            |id: &str, path: &str, start_line: u32, line: u32, side: Side, outdated: bool| {
                CommentThread {
                    id: id.into(),
                    worktree_id: "wt".into(),
                    origin: if id.starts_with("gh-") {
                        ThreadOrigin::Remote
                    } else {
                        ThreadOrigin::Local
                    },
                    remote: id
                        .strip_prefix("gh-")
                        .and_then(|n| n.parse::<u64>().ok())
                        .map(|n| {
                            let rid = perch_core::RemoteId::new(format!("gh:rc:{n}"));
                            perch_core::RemoteThread {
                                id: rid.clone(),
                                root_comment_id: rid,
                                reply_handle: Some(perch_core::RemoteHandle::new(format!(
                                    "gh:rc:{n}"
                                ))),
                                remote_state: None,
                            }
                        }),
                    anchor: Some(Anchor {
                        path: path.into(),
                        start_line,
                        line,
                        side,
                        commit_sha: "h".into(),
                    }),
                    outdated,
                    resolved: false,
                    can_resolve: false,
                    created_at: at,
                    messages: anchored(id, 1, 1, "2026-09-18T09:59:00Z", false).messages,
                }
            };
        let mut worktree = thread("w", "", 0, 0, Side::Right, false);
        worktree.anchor = None;
        let threads = vec![
            thread("a", "src/x.rs", 41, 58, Side::Right, false),
            thread("b", "src/x.rs", 7, 7, Side::Right, true),
            thread("c", "src/y.rs", 1, 3, Side::Right, false),
            thread("gh-1", "src/x.rs", 100, 100, Side::Right, false),
            thread("gh-2", "src/x.rs", 200, 200, Side::Left, false),
            thread("gh-3", "src/x.rs", 300, 300, Side::Right, true),
            thread("gh-4", "src/y.rs", 9, 9, Side::Right, false),
            worktree,
        ];
        // Zero based and inclusive: the current thread over 41 to 58 and
        // GitHub's on 100. Not the outdated threads, the base side, or
        // anything from the other file or the worktree.
        assert_eq!(anchors_of(&threads, "src/x.rs"), vec![(40, 57), (99, 99)]);
        assert_eq!(
            anchors_of(&threads, "src/z.rs"),
            Vec::<(usize, usize)>::new()
        );

        let state = ReviewState::new();
        state.comment_threads.set(Arc::new(threads));
        assert_eq!(state.anchors_in("src/y.rs"), vec![(0, 2), (8, 8)]);
    }

    /// Settling a finding leaves any draft in view. An empty thread is
    /// never drawn, as when the last draft in it has been deleted.
    #[test]
    fn settling_a_finding_keeps_its_draft_visible_and_an_empty_thread_is_never_drawn() {
        use perch_core::ThreadOrigin;
        let at = "2026-09-18T10:00:00Z";
        let finding = anchored("t1", 3, 3, at, false);
        let mut drafted = anchored("t2", 5, 5, at, false);
        drafted.origin = ThreadOrigin::Remote;
        drafted.messages[0].origin = ThreadOrigin::Remote;
        assert!(drafted.messages[0].is_draft());
        let mut empty = anchored("t3", 7, 7, at, false);
        empty.messages.clear();

        let state = ReviewState::new();
        state.comment_threads.set(Arc::new(vec![
            finding.clone(),
            drafted.clone(),
            empty.clone(),
        ]));
        state
            .settled_findings
            .set(["t1", "t2", "t3"].map(String::from).into_iter().collect());
        assert!(!state.thread_visible(&finding));
        assert!(state.thread_visible(&drafted));
        assert!(!state.thread_visible(&empty));
        assert!(state.is_folded("t1"));
        assert!(!state.is_resolved("t1"));
        assert!(!state.is_folded("t2"));

        state.settled_findings.set(HashSet::new());
        assert!(state.thread_visible(&finding));
        assert!(state.thread_visible(&drafted));
        assert!(!state.thread_visible(&empty));
        assert!(!state.is_folded("t1"));
    }

    #[test]
    fn comment_filter_tracks_reclassification_and_resets_for_a_new_item() {
        let state = ReviewState::new();
        let at = "2026-09-18T10:00:00Z";
        state.set_comment_threads(Arc::new(vec![
            anchored("one", 3, 3, at, false),
            anchored("two", 5, 5, at, false),
        ]));
        state.set_test_threads(Arc::new(["one".into()].into()));
        assert_eq!(state.comment_filter.get(), CommentFilter::All);
        state.comment_filter.set(CommentFilter::Tests);
        assert_eq!(state.anchors_in("src/x.rs"), [(2, 2)]);
        state.set_test_threads(Arc::new(["two".into()].into()));
        state.reveal_thread("two");
        assert_eq!(state.comment_filter.get(), CommentFilter::Tests);
        assert_eq!(state.anchors_in("src/x.rs"), [(4, 4)]);
        state.set_test_threads(Arc::default());
        assert_eq!(state.comment_filter.get(), CommentFilter::All);
        assert_eq!(state.anchors_in("src/x.rs"), [(2, 2), (4, 4)]);

        state.set_test_threads(Arc::new(["one".into()].into()));
        state.comment_filter.set(CommentFilter::NonTest);
        state.begin_item("another", "Opening");
        assert_eq!(state.comment_filter.get(), CommentFilter::All);
    }

    /// A thread of the reader's own anchored on head lines `start` to
    /// `line` of `src/x.rs`, one-based, asked at `at`.
    fn anchored(id: &str, start: u32, line: u32, at: &str, outdated: bool) -> CommentThread {
        use perch_core::{Author, CommentMessage, Side, ThreadOrigin};
        let at = at.parse().unwrap();
        CommentThread {
            id: id.into(),
            worktree_id: "wt".into(),
            origin: ThreadOrigin::Local,
            remote: None,
            anchor: Some(Anchor {
                path: "src/x.rs".into(),
                start_line: start,
                line,
                side: Side::Right,
                commit_sha: "h".into(),
            }),
            outdated,
            resolved: false,
            can_resolve: false,
            created_at: at,
            messages: vec![CommentMessage {
                id: format!("{id}-m1"),
                thread_id: id.into(),
                origin: ThreadOrigin::Local,
                author: Author::User,
                body: "why?".into(),
                created_at: at,
                run: None,
                remote_id: None,
                handle: None,
                html_url: None,
                diff_hunk: None,
                reactions: Default::default(),
            }],
        }
    }

    #[test]
    fn a_files_cards_sit_under_their_anchors_last_line_past_its_ghosts_oldest_first() {
        // base a b c d e f g; head a B c e F g: b and f rewritten, d
        // removed. Display: a, ghost(b), B, c, ghost(d), e, ghost(f), F, g.
        let file = crate::backend::build_loaded_file(
            "src/x.rs".into(),
            "a\nB\nc\ne\nF\ng\n".into(),
            "a\nb\nc\nd\ne\nf\ng\n".into(),
            Some(ChangeStatus::Modified),
            false,
            Scope::Branch,
            String::new(),
        );
        let threads = vec![
            // Asked later, on c, whose ghost of d is spliced under it:
            // nothing took d's place, so the card goes after the ghost.
            anchored("later", 3, 3, "2026-09-18T10:00:00Z", false),
            // Asked first, over a to B; B's ghost is above it, not under.
            anchored("first", 1, 2, "2026-09-18T09:00:00Z", false),
            // Asked last, on e: the ghost after it is F's old side, which
            // the split pairs with F, so the card goes before it.
            anchored("last", 4, 4, "2026-09-18T11:00:00Z", false),
            // Past the end of the file: nowhere to sit.
            anchored("gone", 9, 9, "2026-09-18T09:30:00Z", true),
        ];
        let mut elsewhere = anchored("elsewhere", 1, 1, "2026-09-18T08:00:00Z", false);
        elsewhere.anchor.as_mut().unwrap().path = "src/y.rs".into();
        let mut worktree = anchored("worktree", 1, 1, "2026-09-18T08:00:00Z", false);
        worktree.anchor = None;
        let threads = [threads, vec![elsewhere, worktree]].concat();

        let cards = cards_of(&threads, None, &file, &HashSet::new(), &HashMap::new());
        let estimate = doc::estimate_rows(&threads[0], false);
        assert_eq!(
            cards,
            vec![
                Card {
                    id: CardId::Thread("first".into()),
                    after_display_line: 2,
                    rows: estimate,
                    side: perch_core::Side::Right
                },
                Card {
                    id: CardId::Thread("later".into()),
                    after_display_line: 4,
                    rows: estimate,
                    side: perch_core::Side::Right
                },
                Card {
                    id: CardId::Thread("last".into()),
                    after_display_line: 5,
                    rows: estimate,
                    side: perch_core::Side::Right
                },
            ]
        );
        // A run removed from the end of the file is under the last line.
        let cut = crate::backend::build_loaded_file(
            "src/x.rs".into(),
            "a\n".into(),
            "a\nb\nc\n".into(),
            Some(ChangeStatus::Modified),
            false,
            Scope::Branch,
            String::new(),
        );
        let on_a = [anchored("end", 1, 1, "2026-09-18T10:00:00Z", false)];
        assert_eq!(
            cards_of(&on_a, None, &cut, &HashSet::new(), &HashMap::new())[0].after_display_line,
            2
        );

        // Collapsed, a card is its fixed rows; laid out, it has the rows the
        // layout gave it, unless it is collapsed.
        let collapsed: HashSet<CardId> = [CardId::Thread("first".into())].into_iter().collect();
        let rows: HashMap<CardId, usize> = [
            (CardId::Thread("first".into()), 9),
            (CardId::Thread("later".into()), 7),
        ]
        .into_iter()
        .collect();
        let cards = cards_of(&threads, None, &file, &collapsed, &rows);
        assert_eq!(cards[0].rows, doc::COLLAPSED_ROWS);
        assert_eq!(cards[1].rows, 7);

        let state = ReviewState::new();
        assert!(state.cards_in("src/x.rs").is_empty(), "no file, no cards");
        state.files.update(|m| {
            m.insert("src/x.rs".into(), Arc::new(file));
        });
        state.comment_threads.set(Arc::new(threads));
        assert_eq!(state.cards_in("src/x.rs").len(), 3);
        state.toggle_card(&CardId::Thread("later".into()));
        assert!(state.is_collapsed(&CardId::Thread("later".into())));
        assert_eq!(state.cards_in("src/x.rs")[1].rows, doc::COLLAPSED_ROWS);
        state.toggle_card(&CardId::Thread("later".into()));
        assert_eq!(state.cards_in("src/x.rs")[1].rows, estimate);
    }

    #[test]
    fn base_side_anchors_use_ghosts_and_alignment_for_markers_and_cards() {
        use perch_core::Side;

        // base a b c d e f g; head a B c e F g. The old b and f are
        // rewritten ghosts, d is a deleted ghost, and unchanged e and g
        // have shifted head line numbers.
        let file = spliced_file();
        let on_side = |id: &str, line: u32, side: Side, at: &str| {
            let mut thread = anchored(id, line, line, at, false);
            thread.anchor.as_mut().unwrap().side = side;
            thread
        };
        let threads = vec![
            on_side("left-rewrite", 2, Side::Left, "2026-09-18T08:00:00Z"),
            on_side("right-rewrite", 2, Side::Right, "2026-09-18T09:00:00Z"),
            on_side("left-deleted", 4, Side::Left, "2026-09-18T10:00:00Z"),
            on_side("left-unchanged", 5, Side::Left, "2026-09-18T11:00:00Z"),
            on_side("left-shifted", 7, Side::Left, "2026-09-18T12:00:00Z"),
        ];

        let cards = cards_of(&threads, None, &file, &HashSet::new(), &HashMap::new());
        let placed: Vec<(CardId, usize)> = cards
            .iter()
            .map(|card| (card.id.clone(), card.after_display_line))
            .collect();
        assert_eq!(
            placed,
            vec![
                (CardId::Thread("left-rewrite".into()), 1),
                (CardId::Thread("right-rewrite".into()), 2),
                (CardId::Thread("left-deleted".into()), 4),
                (CardId::Thread("left-unchanged".into()), 5),
                (CardId::Thread("left-shifted".into()), 8),
            ]
        );

        // A base line that is unchanged still owns a pure-deletion run
        // immediately below it, just as the corresponding head line does.
        let cut = crate::backend::build_loaded_file(
            "src/x.rs".into(),
            "a\n".into(),
            "a\nb\nc\n".into(),
            Some(ChangeStatus::Modified),
            false,
            Scope::Branch,
            String::new(),
        );
        let left_on_a = [on_side(
            "left-before-cut",
            1,
            Side::Left,
            "2026-09-18T13:00:00Z",
        )];
        assert_eq!(
            cards_of(&left_on_a, None, &cut, &HashSet::new(), &HashMap::new())[0]
                .after_display_line,
            2
        );

        let state = ReviewState::new();
        state.comment_threads.set(Arc::new(threads));
        let id_at = |display| {
            state
                .thread_ending_at(&file, display)
                .map(|thread| thread.id)
        };
        assert_eq!(id_at(1).as_deref(), Some("left-rewrite"));
        assert_eq!(id_at(2).as_deref(), Some("right-rewrite"));
        assert_eq!(id_at(4).as_deref(), Some("left-deleted"));
        assert_eq!(id_at(5).as_deref(), Some("left-unchanged"));
        assert_eq!(id_at(8).as_deref(), Some("left-shifted"));
        assert_eq!(
            state
                .thread_ending_on(&file, Side::Left, 1)
                .map(|thread| thread.id),
            Some("left-rewrite".into())
        );
        assert_eq!(
            state
                .thread_ending_on(&file, Side::Right, 1)
                .map(|thread| thread.id),
            Some("right-rewrite".into())
        );
    }

    #[test]
    fn a_range_is_marked_on_its_last_line_beside_its_card() {
        use perch_core::Side;

        // base a b c d e f g; head a B c e F g. Head c..e is display 3..5,
        // base b..d display 1..4.
        let file = spliced_file();
        let mut on_base = anchored("left", 2, 4, "2026-09-18T08:00:00Z", false);
        on_base.anchor.as_mut().unwrap().side = Side::Left;
        let threads = vec![
            anchored("right", 3, 4, "2026-09-18T09:00:00Z", false),
            on_base,
        ];
        let state = ReviewState::new();
        state.comment_threads.set(Arc::new(threads));

        let id_at = |display| state.thread_ending_at(&file, display).map(|t| t.id);
        assert_eq!(id_at(5).as_deref(), Some("right"));
        assert_eq!(id_at(4).as_deref(), Some("left"));
        assert_eq!(id_at(3), None, "nothing on the right range's first line");
        assert_eq!(id_at(1), None, "nothing on the left range's first line");

        let id_on = |side, line| state.thread_ending_on(&file, side, line).map(|t| t.id);
        assert_eq!(id_on(Side::Right, 3).as_deref(), Some("right"));
        assert_eq!(id_on(Side::Right, 2), None);
        assert_eq!(id_on(Side::Left, 3).as_deref(), Some("left"));
        assert_eq!(id_on(Side::Left, 1), None);
    }

    #[test]
    fn base_side_anchor_ranges_use_aligned_head_lines_for_folds() {
        use perch_core::Side;

        let file = crate::backend::build_loaded_file(
            "src/x.rs".into(),
            "new\na\nb\nc\n".into(),
            "a\nb\nc\n".into(),
            Some(ChangeStatus::Modified),
            false,
            Scope::Branch,
            String::new(),
        );
        let mut on_base_b = anchored("left", 2, 2, "2026-09-18T10:00:00Z", false);
        on_base_b.anchor.as_mut().unwrap().side = Side::Left;

        let state = ReviewState::new();
        state.files.update(|files| {
            files.insert("src/x.rs".into(), Arc::new(file));
        });
        state.comment_threads.set(Arc::new(vec![on_base_b]));

        assert_eq!(state.anchors_in("src/x.rs"), vec![(2, 2)]);
    }

    #[test]
    fn outdated_reader_threads_stay_off_inline_surfaces() {
        let file = spliced_file();
        let threads = vec![
            anchored("outdated", 1, 1, "2026-09-18T09:00:00Z", true),
            anchored("current", 3, 3, "2026-09-18T10:00:00Z", false),
        ];

        let cards = cards_of(&threads, None, &file, &HashSet::new(), &HashMap::new());
        let card_ids: Vec<CardId> = cards.iter().map(|card| card.id.clone()).collect();
        assert_eq!(card_ids, vec![CardId::Thread("current".into())]);
        assert_eq!(anchors_of(&threads, "src/x.rs"), vec![(2, 2)]);

        let state = ReviewState::new();
        state.files.update(|files| {
            files.insert("src/x.rs".into(), Arc::new(file));
        });
        state.active.set(Some("src/x.rs".into()));
        state.comment_threads.set(Arc::new(threads));
        let active = state.active_file().unwrap();

        assert!(state.thread_ending_at(&active, 0).is_none());
        assert_eq!(
            state.thread_ending_at(&active, 3).map(|thread| thread.id),
            Some("current".into())
        );
        let card_ids: Vec<CardId> = state
            .cards_in("src/x.rs")
            .iter()
            .map(|card| card.id.clone())
            .collect();
        assert_eq!(card_ids, vec![CardId::Thread("current".into())]);
        assert_eq!(state.anchors_in("src/x.rs"), vec![(2, 2)]);
        assert!(!state.follow_up_is_inline("outdated"));

        // A reply to an outdated thread has no inline card, so it moves to
        // Conversation without losing what was typed.
        state.show_tab(ItemTab::Code);
        let choice = (
            perch_agent::Backend::ClaudeCode,
            "sonnet".to_string(),
            perch_agent::Effort::Medium,
        );
        let outdated_anchor = state
            .comment_threads
            .with(|threads| threads[0].anchor.clone());
        state.open_composer(
            Some("outdated".into()),
            outdated_anchor,
            "reply".into(),
            choice,
        );
        assert!(!state.composer_in_code());
        assert_eq!(state.tab.get(), ItemTab::Conversation);
        assert_eq!(state.composer_draft.get(), "reply");
    }

    /// A line comment being deleted goes from its thread, and the thread
    /// with it when it was the only comment there; no timeline line is
    /// put in for it, GitHub's timeline having none. An id nothing shown
    /// has is nothing to delete.
    #[test]
    fn a_deleted_line_comment_leaves_its_thread_and_an_emptied_thread_goes() {
        let state = ReviewState::new();
        let mut one = github_thread(10, 3, perch_core::Side::Right, "2026-09-18T09:00:00Z", 0);
        one.messages[0].remote_id = Some(perch_core::RemoteId::new("PRRC_10"));
        let mut two = github_thread(20, 5, perch_core::Side::Right, "2026-09-18T09:00:00Z", 1);
        two.messages[1].remote_id = Some(perch_core::RemoteId::new("PRRC_21"));
        state.comment_threads.set(Arc::new(vec![one, two]));

        assert_eq!(
            state.take_out_github_comment("PRRC_21", "chris"),
            Some(CommentPlace::Line)
        );
        let threads = state.comment_threads.get();
        assert_eq!(threads.len(), 2);
        assert_eq!(
            threads[1].messages.len(),
            1,
            "the reply went, the root stayed"
        );

        assert_eq!(
            state.take_out_github_comment("PRRC_10", "chris"),
            Some(CommentPlace::Line)
        );
        let threads = state.comment_threads.get();
        assert_eq!(
            threads.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            vec!["gh-20"]
        );
        assert!(state.issue_events.get().is_empty());

        assert_eq!(state.take_out_github_comment("PRRC_99", "chris"), None);
        assert_eq!(state.take_out_github_comment("", "chris"), None);
    }

    /// A comment being edited shows its new words wherever it is shown,
    /// and its place names the mutation that edits it; an id nothing
    /// shown has has no place. Rows are named by their `RemoteId`, never by
    /// the handle the forge acts on them by.
    #[test]
    fn an_edited_comment_shows_its_new_words_and_knows_its_place() {
        let state = ReviewState::new();
        let mut thread = github_thread(10, 3, perch_core::Side::Right, "2026-09-18T09:00:00Z", 0);
        thread.messages[0].remote_id = Some(perch_core::RemoteId::new("test:rc:10"));
        thread.messages[0].handle = Some(perch_core::RemoteHandle::new("PRRC_10"));
        // A remote message the discussion does not have, on no line.
        let mut unanchored =
            github_thread(11, 4, perch_core::Side::Right, "2026-09-18T09:00:00Z", 0);
        unanchored.anchor = None;
        unanchored.messages[0].remote_id = Some(perch_core::RemoteId::new("test:rc:11"));
        state
            .comment_threads
            .set(Arc::new(vec![thread, unanchored]));
        state.issue_comments.set(Arc::new(vec![IssueComment {
            id: 1,
            remote_id: Some(perch_core::RemoteId::new("test:ic:1")),
            handle: Some(perch_core::RemoteHandle::new("IC_1")),
            user: "rohan".into(),
            user_avatar_url: String::new(),
            body: "tpyo".into(),
            created_at: "2026-10-03T22:00:00Z".parse().unwrap(),
            updated_at: None,
            html_url: String::new(),
            reactions: Default::default(),
            viewer_can_delete: true,
            viewer_can_update: true,
        }]));

        assert_eq!(
            state.github_comment_place("test:ic:1"),
            Some(CommentPlace::Conversation)
        );
        assert_eq!(state.github_comment_place("IC_1"), None);
        assert_eq!(
            state.github_comment_place("test:rc:10"),
            Some(CommentPlace::Line)
        );
        assert_eq!(state.github_comment_place("PRRC_10"), None);
        assert_eq!(state.github_comment_place("test:rc:11"), None);
        assert_eq!(state.github_comment_place("PRRC_99"), None);
        state.discussion.set(Some(Arc::new(perch_core::Discussion {
            remote_id: Some(perch_core::RemoteId::new("test:body")),
            handle: Some(perch_core::RemoteHandle::new("PR_1")),
            reviews: vec![Review {
                id: 9,
                remote_id: Some(perch_core::RemoteId::new("test:rev:9")),
                handle: Some(perch_core::RemoteHandle::new("PRR_9")),
                user: "rohan".into(),
                user_avatar_url: String::new(),
                body: "lgtm".into(),
                state: "APPROVED".into(),
                submitted_at: None,
                html_url: String::new(),
                reactions: Default::default(),
                viewer_can_update: true,
            }],
            ..Default::default()
        })));
        assert_eq!(
            state.github_comment_place("test:body"),
            Some(CommentPlace::PullRequestBody)
        );
        assert_eq!(
            state.github_comment_place("test:rev:9"),
            Some(CommentPlace::Review)
        );
        assert_eq!(state.github_comment_place("PR_1"), None);
        assert_eq!(state.github_comment_place("PRR_9"), None);
        state.rewrite_github_comment("PR_1", "by its handle");
        state.rewrite_github_comment("test:body", "described");
        state.rewrite_github_comment("test:rev:9", "approved");
        let d = state.discussion.get().unwrap();
        assert_eq!(
            (d.body.as_str(), d.reviews[0].body.as_str()),
            ("described", "approved")
        );
        assert_eq!(state.github_comment_place(""), None);

        state.rewrite_github_comment("IC_1", "by its handle");
        state.rewrite_github_comment("test:ic:1", "typo");
        state.rewrite_github_comment("test:rc:10", "fixed");
        assert_eq!(state.issue_comments.get()[0].body, "typo");
        assert_eq!(state.comment_threads.get()[0].messages[0].body, "fixed");
    }

    /// A reply just posted that the discussion does not have yet is placed
    /// where the rest of its thread is, for a thread on no line: on its
    /// file for a comment on a file, in the conversation for a
    /// conversation's thread. One whose thread the discussion has nothing
    /// of is placed nowhere. Taken out, the reply goes from its thread
    /// alone.
    #[test]
    fn a_fresh_reply_on_no_line_is_placed_where_the_rest_of_its_thread_is() {
        let state = ReviewState::new();
        let on_no_line = |id: u64| {
            let mut t = github_thread(id, 1, perch_core::Side::Right, "2026-09-18T09:00:00Z", 1);
            t.anchor = None;
            t
        };
        let mut conversation = on_no_line(50);
        conversation.messages[0].remote_id = Some(perch_core::RemoteId::new("test:note:50"));
        conversation.messages[1].remote_id = Some(perch_core::RemoteId::new("test:note:51"));
        state
            .comment_threads
            .set(Arc::new(vec![on_no_line(40), conversation, on_no_line(60)]));
        assert_eq!(state.github_comment_place("gh:rc:41"), None, "nothing read");

        let at: jiff::Timestamp = "2026-09-18T09:00:00Z".parse().unwrap();
        let on_file = perch_core::ReviewComment {
            remote_id: Some(perch_core::RemoteId::new("gh:rc:40")),
            handle: Some(perch_core::RemoteHandle::new("PRRC_40")),
            reply_handle: None,
            reactions: Default::default(),
            id: 40,
            pull_request_review_id: None,
            in_reply_to_id: None,
            user: "rohan".into(),
            body: "this file".into(),
            path: "src/x.rs".into(),
            line: None,
            original_line: None,
            start_line: None,
            original_start_line: None,
            start_side: None,
            commit_id: String::new(),
            original_commit_id: String::new(),
            user_avatar_url: String::new(),
            diff_hunk: String::new(),
            side: perch_core::Side::Right,
            created_at: at,
            updated_at: None,
            html_url: String::new(),
            viewer_can_delete: false,
            viewer_can_update: false,
        };
        let note = IssueComment {
            id: 50,
            remote_id: Some(perch_core::RemoteId::new("test:note:50")),
            handle: Some(perch_core::RemoteHandle::new("test:note:50")),
            user: "rohan".into(),
            user_avatar_url: String::new(),
            body: "overall".into(),
            created_at: at,
            updated_at: None,
            html_url: String::new(),
            reactions: Default::default(),
            viewer_can_delete: false,
            viewer_can_update: false,
        };
        state.discussion.set(Some(Arc::new(perch_core::Discussion {
            comments: vec![note],
            review_comments: vec![on_file],
            ..Default::default()
        })));
        assert_eq!(
            state.github_comment_place("gh:rc:41"),
            Some(CommentPlace::FileComment)
        );
        assert_eq!(
            state.github_comment_place("test:note:51"),
            Some(CommentPlace::Conversation)
        );
        assert_eq!(state.github_comment_place("gh:rc:61"), None);

        assert_eq!(
            state.take_out_github_comment("gh:rc:41", "chris"),
            Some(CommentPlace::FileComment)
        );
        let threads = state.comment_threads.get();
        assert_eq!(threads.len(), 3);
        let left: Vec<_> = threads[0].messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(left, ["gh-40"]);
        let d = state.discussion.get().unwrap();
        assert_eq!((d.comments.len(), d.review_comments.len()), (1, 1));
        assert!(d.events.is_empty());
    }

    /// An issue's description is named by its `RemoteId`, which a forge may
    /// give it apart from its node, and an edit of it shows at once.
    #[test]
    fn an_issue_body_is_named_by_its_remote_id() {
        let state = ReviewState::new();
        state.issue.set(Some(Arc::new(perch_core::Issue {
            viewer_can_update: true,
            remote_id: Some(perch_core::RemoteId::new("test:issue-body")),
            handle: Some(perch_core::RemoteHandle::new("I_42")),
            reactions: Default::default(),
            number: 42,
            title: "Fence the manifest".into(),
            body: "tpyo".into(),
            state: "open".into(),
            state_reason: None,
            author_login: "octocat".into(),
            author_avatar_url: String::new(),
            labels: vec![],
            assignees: vec![],
            comments: 0,
            created_at: None,
            updated_at: "2026-09-16T11:40:00Z".parse().unwrap(),
            repo: "acme/repo".parse().unwrap(),
            html_url: None,
        })));

        assert_eq!(
            state.github_comment_place("test:issue-body"),
            Some(CommentPlace::IssueBody)
        );
        assert_eq!(state.github_comment_place("I_42"), None);
        state.rewrite_github_comment("I_42", "by its node");
        assert_eq!(state.issue.get().unwrap().body, "tpyo");
        state.rewrite_github_comment("test:issue-body", "typo");
        assert_eq!(state.issue.get().unwrap().body, "typo");
        // Nothing is taken out for a description.
        assert_eq!(
            state.take_out_github_comment("test:issue-body", "chris"),
            None
        );
    }

    /// An issue's comment being deleted goes, and a line saying who
    /// deleted whose takes its place in the issue's timeline.
    #[test]
    fn a_deleted_issue_comment_leaves_a_line_in_the_timeline() {
        let state = ReviewState::new();
        let comment = |id: u64, node: &str, user: &str| IssueComment {
            id,
            remote_id: (!node.is_empty()).then(|| perch_core::RemoteId::new(node)),
            handle: (!node.is_empty()).then(|| perch_core::RemoteHandle::new(node)),
            user: user.into(),
            user_avatar_url: String::new(),
            body: "spam".into(),
            created_at: "2026-10-03T22:00:00Z".parse().unwrap(),
            updated_at: None,
            html_url: String::new(),
            reactions: Default::default(),
            viewer_can_delete: true,
            viewer_can_update: false,
        };
        state.issue_comments.set(Arc::new(vec![
            comment(1, "IC_1", "kvnloo"),
            comment(2, "IC_2", "rohan"),
        ]));

        assert_eq!(
            state.take_out_github_comment("IC_1", "criccomini"),
            Some(CommentPlace::Conversation)
        );
        let left: Vec<u64> = state.issue_comments.get().iter().map(|c| c.id).collect();
        assert_eq!(left, vec![2]);
        let events = state.issue_events.get();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].actor, "criccomini");
        assert_eq!(
            events[0].kind,
            PullEventKind::CommentDeleted {
                author: "kvnloo".into()
            }
        );
    }

    /// One of GitHub's threads on head line `line` of `src/x.rs`,
    /// one-based, with `replies` comments under its first.
    fn github_thread(
        id: u64,
        line: u32,
        side: perch_core::Side,
        at: &str,
        replies: usize,
    ) -> CommentThread {
        use perch_core::{Author, CommentMessage, ThreadOrigin};
        let at = at.parse().unwrap();
        let thread_id = format!("gh-{id}");
        let rid = perch_core::RemoteId::new(format!("gh:rc:{id}"));
        CommentThread {
            id: thread_id.clone(),
            worktree_id: "wt".into(),
            origin: ThreadOrigin::Remote,
            remote: Some(perch_core::RemoteThread {
                id: rid.clone(),
                root_comment_id: rid,
                reply_handle: Some(perch_core::RemoteHandle::new(format!("gh:rc:{id}"))),
                remote_state: None,
            }),
            anchor: Some(Anchor {
                path: "src/x.rs".into(),
                start_line: line,
                line,
                side,
                commit_sha: "h".into(),
            }),
            outdated: false,
            resolved: false,
            can_resolve: false,
            created_at: at,
            messages: (0..=replies)
                .map(|i| CommentMessage {
                    id: format!("gh-{}", id + i as u64),
                    thread_id: thread_id.clone(),
                    origin: ThreadOrigin::Remote,
                    author: Author::RemoteUser("octocat".into()),
                    body: "nit".into(),
                    created_at: at,
                    run: None,
                    remote_id: Some(perch_core::RemoteId::new(format!(
                        "gh:rc:{}",
                        id + i as u64
                    ))),
                    handle: None,
                    html_url: None,
                    diff_hunk: None,
                    reactions: Default::default(),
                })
                .collect(),
        }
    }

    /// The file of `a_files_cards_sit_under_their_anchors_last_line_past_its_ghosts_oldest_first`.
    fn spliced_file() -> LoadedFile {
        crate::backend::build_loaded_file(
            "src/x.rs".into(),
            "a\nB\nc\ne\nF\ng\n".into(),
            "a\nb\nc\nd\ne\nf\ng\n".into(),
            Some(ChangeStatus::Modified),
            false,
            Scope::Branch,
            String::new(),
        )
    }

    #[test]
    fn githubs_threads_and_the_composer_are_cards_with_the_readers_under_the_same_line() {
        use perch_core::Side;
        let file = spliced_file();
        // The reader's on c, two of GitHub's on c around it in time, one
        // on e, and one on the base side, which sits on the ghost.
        let threads = vec![
            anchored("mine", 3, 3, "2026-09-18T10:00:00Z", false),
            github_thread(20, 3, Side::Right, "2026-09-18T11:00:00Z", 0),
            github_thread(10, 3, Side::Right, "2026-09-18T09:00:00Z", 1),
            github_thread(30, 4, Side::Right, "2026-09-18T09:30:00Z", 0),
            github_thread(40, 2, Side::Left, "2026-09-18T09:40:00Z", 0),
        ];
        let composer = Anchor {
            path: "src/x.rs".into(),
            start_line: 1,
            line: 3,
            side: Side::Right,
            commit_sha: "h".into(),
        };
        let cards = cards_of(
            &threads,
            Some(&composer),
            &file,
            &HashSet::new(),
            &HashMap::new(),
        );
        let ids: Vec<(CardId, usize)> = cards
            .iter()
            .map(|c| (c.id.clone(), c.after_display_line))
            .collect();
        // Under c, past the ghost of d at display line 4, in time order
        // whoever made them, then the composer on the last selected line;
        // GitHub's on e is under e alone, and the base side's on b's ghost.
        assert_eq!(
            ids,
            vec![
                (CardId::Thread("gh-10".into()), 4),
                (CardId::Thread("gh-30".into()), 5),
                (CardId::Thread("gh-40".into()), 1),
                (CardId::Thread("mine".into()), 4),
                (CardId::Thread("gh-20".into()), 4),
                (CardId::Composer, 4),
            ]
        );
        assert_eq!(cards[0].rows, doc::estimate_rows(&threads[2], false));
        assert!(
            cards[4].rows < cards[0].rows,
            "a comment without a reply is shorter"
        );
        assert_eq!(
            cards[5].rows,
            doc::COMPOSER_ROWS,
            "the composer's estimate until it is laid out"
        );

        // Laid out and collapsed, as the reader's cards are.
        let collapsed: HashSet<CardId> = [CardId::Thread("gh-10".into())].into_iter().collect();
        let rows: HashMap<CardId, usize> =
            [(CardId::Thread("gh-20".into()), 6), (CardId::Composer, 12)]
                .into_iter()
                .collect();
        let cards = cards_of(&threads, Some(&composer), &file, &collapsed, &rows);
        assert_eq!(cards[0].rows, doc::COLLAPSED_ROWS);
        assert_eq!(cards[4].rows, 6);
        assert_eq!(cards[5].rows, 12);

        // Through the state: the composer is read with the threads.
        let state = ReviewState::new();
        state.files.update(|m| {
            m.insert("src/x.rs".into(), Arc::new(file));
        });
        state.active.set(Some("src/x.rs".into()));
        state.comment_threads.set(Arc::new(threads));
        assert_eq!(state.cards_in("src/x.rs").len(), 5);
        assert!(!state.composer_is_inline());
        let choice = (
            perch_agent::Backend::ClaudeCode,
            "sonnet".to_string(),
            perch_agent::Effort::Medium,
        );
        state.show_tab(ItemTab::Code);
        state.open_composer(None, Some(composer.clone()), String::new(), choice.clone());
        assert!(state.composer_is_inline());
        assert_eq!(state.tab.get(), ItemTab::Code);
        assert_eq!(
            state.composer_card_anchor("src/x.rs"),
            Some(composer.clone())
        );
        assert_eq!(state.composer_card_anchor("src/y.rs"), None);
        assert_eq!(state.cards_in("src/x.rs").len(), 6);
        // A follow-up is inside its thread's card, not a card of its own,
        // and stays on Code when that card is in the open file. A question
        // about the item as a whole moves to Conversation.
        state.open_composer(
            Some("mine".into()),
            Some(composer.clone()),
            String::new(),
            choice.clone(),
        );
        assert!(!state.composer_is_inline());
        assert!(state.follow_up_is_inline("mine"));
        assert!(
            !state.follow_up_is_inline("elsewhere"),
            "no such thread in the file"
        );
        assert!(state.composer_in_code());
        assert_eq!(state.tab.get(), ItemTab::Code);
        assert_eq!(state.cards_in("src/x.rs").len(), 5);
        state.open_composer(None, None, "whole item".into(), choice.clone());
        assert!(!state.composer_is_inline());
        assert!(!state.composer_in_code());
        assert_eq!(state.tab.get(), ItemTab::Conversation);
        assert_eq!(state.composer_draft.get(), "whole item");
        assert_eq!(state.cards_in("src/x.rs").len(), 5);

        // A follow-up on a thread whose card is collapsed opens the card,
        // so the box it sits inside is seen.
        state.show_tab(ItemTab::Code);
        state.toggle_card(&CardId::Thread("mine".into()));
        state.open_composer(Some("mine".into()), Some(composer), String::new(), choice);
        assert!(!state.is_collapsed(&CardId::Thread("mine".into())));
        assert_eq!(state.tab.get(), ItemTab::Code);
    }

    #[test]
    fn a_composer_starts_on_work_where_perch_made_the_branch_and_follows_its_thread() {
        use perch_core::RunMode;
        let state = ReviewState::new();
        let choice = (
            perch_agent::Backend::ClaudeCode,
            "sonnet".to_string(),
            perch_agent::Effort::Medium,
        );
        let mode = || state.composer.with_untracked(|c| c.as_ref().unwrap().mode);
        let mut item = perch_core::Item::new(
            &"a/b".parse().unwrap(),
            "2026-09-18T10:00:00Z".parse().unwrap(),
        );
        item.checkout = Some(perch_core::ItemCheckout {
            branch: "chris/readme".into(),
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
        state.item.set(Some(Arc::new(item.clone())));
        state.open_composer(None, None, String::new(), choice.clone());
        assert_eq!(
            mode(),
            RunMode::Work,
            "a branch Perch made is there to be worked on"
        );

        // Picked, it is what the next question on the item starts on.
        state.set_composer_mode(RunMode::Ask);
        state.open_composer(None, None, String::new(), choice.clone());
        assert_eq!(mode(), RunMode::Ask);

        // A follow-up goes on as its thread's last run went.
        let mut thread = github_thread(1, 3, perch_core::Side::Right, "2026-09-18T09:00:00Z", 0);
        thread.messages[0].run = Some(Box::new(perch_core::RunRecord {
            mode: RunMode::Work,
            ..Default::default()
        }));
        let thread_id = thread.id.clone();
        state.comment_threads.set(Arc::new(vec![thread]));
        state.open_composer(Some(thread_id), None, String::new(), choice.clone());
        assert_eq!(mode(), RunMode::Work);

        // A root's branch, not one Perch made, starts on Ask.
        item.id = "other".into();
        item.checkout.as_mut().unwrap().owned = false;
        state.item.set(Some(Arc::new(item)));
        state.open_composer(None, None, String::new(), choice);
        assert_eq!(mode(), RunMode::Ask);
    }

    #[test]
    fn a_resolved_thread_starts_collapsed_and_opens_when_the_reader_asks() {
        use perch_core::Side;
        let file = spliced_file();
        let mut resolved = github_thread(10, 3, Side::Right, "2026-09-18T09:00:00Z", 1);
        resolved.resolved = true;
        let open = github_thread(20, 4, Side::Right, "2026-09-18T09:30:00Z", 0);
        let state = ReviewState::new();
        state.files.update(|m| {
            m.insert("src/x.rs".into(), Arc::new(file));
        });
        state.active.set(Some("src/x.rs".into()));
        state.comment_threads.set(Arc::new(vec![resolved, open]));
        let card = CardId::Thread("gh-10".into());
        let other = CardId::Thread("gh-20".into());
        assert!(state.is_collapsed(&card));
        assert!(!state.is_collapsed(&other));
        assert_eq!(state.cards_in("src/x.rs")[0].rows, doc::COLLAPSED_ROWS);

        state.toggle_card(&card);
        assert!(!state.is_collapsed(&card));
        assert!(
            state.collapsed_cards.get().is_empty(),
            "opening a resolved thread is its own set"
        );
        assert_ne!(state.cards_in("src/x.rs")[0].rows, doc::COLLAPSED_ROWS);
        state.toggle_card(&card);
        assert!(state.is_collapsed(&card));
        state.expand_card(&card);
        assert!(!state.is_collapsed(&card));

        // Any other thread collapses the way it always has.
        state.toggle_card(&other);
        assert!(state.is_collapsed(&other));
        assert!(state.collapsed_cards.get().contains(&other));
    }

    #[test]
    fn a_thread_collapsed_then_resolved_and_opened_stays_open_when_unresolved() {
        use perch_core::Side;
        let state = ReviewState::new();
        state.files.update(|m| {
            m.insert("src/x.rs".into(), Arc::new(spliced_file()));
        });
        state.active.set(Some("src/x.rs".into()));
        let thread = github_thread(10, 3, Side::Right, "2026-09-18T09:00:00Z", 1);
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let card = CardId::Thread("gh-10".into());

        state.toggle_card(&card);
        assert!(state.is_collapsed(&card), "collapsed by the reader");
        let mut resolved = thread.clone();
        resolved.resolved = true;
        state.comment_threads.set(Arc::new(vec![resolved]));
        assert!(state.is_collapsed(&card));
        state.toggle_card(&card);
        assert!(!state.is_collapsed(&card), "opened by the reader");

        // Unresolved on GitHub, it is as the reader last left it.
        state.comment_threads.set(Arc::new(vec![thread]));
        assert!(!state.is_collapsed(&card));
    }

    /// Conversation keeps its own folds, as github.com's Conversation
    /// keeps its own from Files changed: a resolved thread is folded there
    /// until the reader shows it, any other is open until they fold it,
    /// and resolving one folds it wherever it was opened. Nothing done on
    /// Conversation opens or collapses the card in the code.
    #[test]
    fn conversation_folds_a_resolved_thread_until_it_is_shown_and_resolving_folds_it_again() {
        use perch_core::Side;
        let state = ReviewState::new();
        let mut resolved = github_thread(10, 3, Side::Right, "2026-09-18T09:00:00Z", 1);
        resolved.resolved = true;
        let open = github_thread(20, 4, Side::Right, "2026-09-18T09:30:00Z", 0);
        state
            .comment_threads
            .set(Arc::new(vec![resolved.clone(), open.clone()]));
        let card = CardId::Thread("gh-10".into());
        assert!(state.is_folded("gh-10"), "resolved, so folded");
        assert!(!state.is_folded("gh-20"), "open until folded");

        // Shown on Conversation, the resolved thread is open there and
        // still collapsed in the code.
        state.toggle_fold("gh-10");
        assert!(!state.is_folded("gh-10"));
        assert!(state.is_collapsed(&card), "Conversation's fold is its own");
        state.toggle_fold("gh-10");
        assert!(state.is_folded("gh-10"), "Hide resolved folds it again");

        // Any other thread folds from its chevron, and not in the code.
        state.toggle_fold("gh-20");
        assert!(state.is_folded("gh-20"));
        assert!(!state.is_collapsed(&CardId::Thread("gh-20".into())));
        state.toggle_fold("gh-20");
        assert!(!state.is_folded("gh-20"));

        // Resolving a thread the reader showed, or never folded, folds it,
        // before the answer and after.
        state.toggle_fold("gh-10");
        let mut reopened = resolved.clone();
        reopened.resolved = false;
        state
            .comment_threads
            .set(Arc::new(vec![reopened, open.clone()]));
        assert!(
            !state.is_folded("gh-10"),
            "unresolved on GitHub, it stays as the reader left it"
        );
        assert!(state.begin_resolve("gh-10", true));
        assert!(state.is_folded("gh-10"), "resolved here, folded at once");
        state.comment_threads.set(Arc::new(vec![resolved, open]));
        state.settle_resolution("gh-10");
        assert!(
            state.is_folded("gh-10"),
            "and still folded once GitHub has it"
        );
        assert!(state.begin_resolve("gh-20", true));
        assert!(state.is_folded("gh-20"));

        // Unresolving shows the thread, as github.com does.
        state.settle_resolution("gh-20");
        assert!(state.begin_resolve("gh-10", false));
        assert!(!state.is_folded("gh-10"));
    }

    #[test]
    fn the_composers_card_anchor_counts_among_the_files_anchors_until_its_thread_arrives() {
        use perch_core::Side;
        let state = ReviewState::new();
        state.files.update(|m| {
            m.insert("src/x.rs".into(), Arc::new(spliced_file()));
        });
        state.active.set(Some("src/x.rs".into()));
        // Lines are picked on Code.
        state.show_tab(ItemTab::Code);
        let anchor = Anchor {
            path: "src/x.rs".into(),
            start_line: 2,
            line: 3,
            side: Side::Right,
            commit_sha: "h".into(),
        };
        let choice = (
            perch_agent::Backend::ClaudeCode,
            "sonnet".to_string(),
            perch_agent::Effort::Medium,
        );
        assert!(state.anchors_in("src/x.rs").is_empty());

        // Open on lines 2 to 3, the composer's card keeps them out of the
        // folds as a thread's would; the other file has nothing.
        state.open_composer(None, Some(anchor.clone()), String::new(), choice.clone());
        assert_eq!(state.anchors_in("src/x.rs"), vec![(1, 2)]);
        assert!(state.anchors_in("src/y.rs").is_empty());

        // Sent, the placeholder keeps them until the thread's own anchor
        // takes over, and the thread is then the one anchor.
        state.composer_sent();
        assert_eq!(state.anchors_in("src/x.rs"), vec![(1, 2)]);
        state.set_comment_threads(Arc::new(vec![anchored(
            "new",
            2,
            3,
            "2026-09-18T10:00:00Z",
            false,
        )]));
        assert_eq!(state.anchors_in("src/x.rs"), vec![(1, 2)]);

        // Escape gives the lines back; a follow-up is no card and adds
        // none; a composer in Conversation adds none.
        state.open_composer(None, Some(anchor.clone()), String::new(), choice.clone());
        assert_eq!(state.anchors_in("src/x.rs"), vec![(1, 2), (1, 2)]);
        state.close_composer();
        assert_eq!(state.anchors_in("src/x.rs"), vec![(1, 2)]);
        state.open_composer(
            Some("new".into()),
            Some(anchor),
            String::new(),
            choice.clone(),
        );
        assert_eq!(state.anchors_in("src/x.rs"), vec![(1, 2)]);
        state.open_composer(None, None, String::new(), choice);
        assert_eq!(state.anchors_in("src/x.rs"), vec![(1, 2)]);
    }

    /// A file drawn as its preview has no cards, so a comment opened on
    /// its lines in the code is on Conversation while the preview shows,
    /// and back in the code with the source.
    #[test]
    fn a_composer_in_a_previewed_file_is_on_conversation() {
        let state = ReviewState::new();
        let file = crate::backend::build_loaded_file(
            "README.md".into(),
            "# a\nB\nc\n".into(),
            "# a\nb\nc\n".into(),
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            String::new(),
        );
        state.files.update(|m| {
            m.insert("README.md".into(), Arc::new(file));
        });
        state.active.set(Some("README.md".into()));
        state.show_tab(ItemTab::Code);
        let anchor = Anchor {
            path: "README.md".into(),
            start_line: 2,
            line: 2,
            side: perch_core::Side::Right,
            commit_sha: "h".into(),
        };
        let choice = (
            perch_agent::Backend::ClaudeCode,
            "sonnet".to_string(),
            perch_agent::Effort::Medium,
        );
        state.open_composer(None, Some(anchor), "draft".into(), choice);
        assert!(state.composer_in_code());
        state.toggle_preview();
        assert!(state.drawn());
        assert!(!state.composer_in_code(), "the preview has no cards");
        state.toggle_preview();
        assert!(state.composer_in_code());
    }

    #[test]
    fn a_composer_replacing_an_open_one_starts_on_the_estimate() {
        use perch_core::Side;
        let state = ReviewState::new();
        state.files.update(|m| {
            m.insert("src/x.rs".into(), Arc::new(spliced_file()));
        });
        state.active.set(Some("src/x.rs".into()));
        // Lines are picked on Code.
        state.show_tab(ItemTab::Code);
        let choice = (
            perch_agent::Backend::ClaudeCode,
            "sonnet".to_string(),
            perch_agent::Effort::Medium,
        );
        let on = |start: u32, line: u32| Anchor {
            path: "src/x.rs".into(),
            start_line: start,
            line,
            side: Side::Right,
            commit_sha: "h".into(),
        };

        // A composer typed into grows to fourteen rows; `a` on other
        // lines replaces it with an empty one, which is the estimate's
        // height, not the last box's.
        state.open_composer(None, Some(on(3, 3)), String::new(), choice.clone());
        state.set_card_rows(&CardId::Composer, 14);
        assert_eq!(state.cards_in("src/x.rs")[0].rows, 14);
        state.open_composer(None, Some(on(1, 2)), String::new(), choice.clone());
        assert!(
            !state.card_rows.get().contains_key(&CardId::Composer),
            "the last card's rows are not this one's"
        );
        assert_eq!(
            state.cards_in("src/x.rs"),
            vec![Card {
                id: CardId::Composer,
                after_display_line: 2,
                rows: doc::COMPOSER_ROWS,
                side: perch_core::Side::Right
            }]
        );

        // A follow-up replacing it leaves nothing behind for the next
        // new composer either.
        state.set_card_rows(&CardId::Composer, 12);
        state.set_comment_threads(Arc::new(vec![anchored(
            "t",
            3,
            3,
            "2026-09-18T10:00:00Z",
            false,
        )]));
        state.open_composer(
            Some("t".into()),
            Some(on(3, 3)),
            String::new(),
            choice.clone(),
        );
        assert!(!state.card_rows.get().contains_key(&CardId::Composer));
        state.open_composer(None, Some(on(1, 2)), String::new(), choice);
        assert_eq!(
            state
                .cards_in("src/x.rs")
                .iter()
                .find(|c| c.id == CardId::Composer)
                .map(|c| c.rows),
            Some(doc::COMPOSER_ROWS)
        );
    }

    #[test]
    fn an_inline_composer_stays_on_code_when_another_file_opens_and_moves_when_its_tab_closes() {
        use perch_core::Side;
        let state = ReviewState::new();
        state.files.update(|m| {
            m.insert("src/x.rs".into(), Arc::new(spliced_file()));
        });
        state.open_tab("src/x.rs");
        let anchor = Anchor {
            path: "src/x.rs".into(),
            start_line: 3,
            line: 3,
            side: Side::Right,
            commit_sha: "h".into(),
        };
        let choice = (
            perch_agent::Backend::ClaudeCode,
            "sonnet".to_string(),
            perch_agent::Effort::Medium,
        );

        // Opened on lines of the open file, the composer is a card there
        // and Code stays visible. Opening another file keeps Code up and
        // leaves the draft waiting in its own file.
        state.show_tab(ItemTab::Code);
        state.open_composer(None, Some(anchor.clone()), "why?".into(), choice.clone());
        assert!(state.composer_in_code());
        assert_eq!(state.tab.get(), ItemTab::Code);
        state.open_tab("src/y.rs");
        assert!(!state.composer_in_code());
        assert_eq!(state.tab.get(), ItemTab::Code);
        assert_eq!(state.composer_draft.get(), "why?");
        state.open_tab("src/x.rs");
        assert!(state.composer_in_code());
        assert_eq!(state.tab.get(), ItemTab::Code);

        // Closing the composer's file leaves no tab to return to, so
        // Conversation takes over without losing the draft.
        state.close_tab("src/x.rs");
        assert_eq!(state.active.get().as_deref(), Some("src/y.rs"));
        assert_eq!(state.tab.get(), ItemTab::Conversation);
        assert_eq!(state.composer_draft.get(), "why?");

        // A follow-up inside a card of the open file behaves the same way:
        // opening another file stays on Code, closing its tab moves to
        // Conversation.
        state.close_composer();
        state.open_tab("src/x.rs");
        state.show_tab(ItemTab::Code);
        state.set_comment_threads(Arc::new(vec![anchored(
            "t",
            3,
            3,
            "2026-09-18T10:00:00Z",
            false,
        )]));
        state.open_composer(
            Some("t".into()),
            Some(anchor),
            "follow up".into(),
            choice.clone(),
        );
        assert!(state.composer_in_code());
        assert_eq!(state.tab.get(), ItemTab::Code);
        state.open_tab("src/y.rs");
        assert!(!state.composer_in_code());
        assert_eq!(state.tab.get(), ItemTab::Code);
        state.open_tab("src/x.rs");
        assert!(state.composer_in_code());
        state.close_tab("src/x.rs");
        assert_eq!(state.tab.get(), ItemTab::Conversation);
        assert_eq!(state.composer_draft.get(), "follow up");

        // Without a composer, changing or closing files leaves Code selected.
        state.close_composer();
        state.open_tab("src/x.rs");
        state.show_tab(ItemTab::Code);
        state.open_tab("src/y.rs");
        assert_eq!(state.tab.get(), ItemTab::Code);
        state.close_tab("src/y.rs");
        assert_eq!(state.tab.get(), ItemTab::Code);
    }

    #[test]
    fn a_composer_that_was_not_in_the_code_stays_put_when_the_open_file_changes() {
        use perch_core::Side;
        let state = ReviewState::new();
        state.files.update(|m| {
            m.insert("src/x.rs".into(), Arc::new(spliced_file()));
        });
        state.open_tab("src/x.rs");
        let choice = (
            perch_agent::Backend::ClaudeCode,
            "sonnet".to_string(),
            perch_agent::Effort::Medium,
        );

        // A question about the item as a whole opens on Conversation. The
        // reader who then picks Code and opens a file there was not shown
        // the composer in the code, so nothing is hidden: Code stays, and
        // the draft with it.
        state.open_composer(None, None, "what does this do?".into(), choice.clone());
        assert_eq!(state.tab.get(), ItemTab::Conversation);
        state.show_tab(ItemTab::Code);
        state.open_tab("src/y.rs");
        assert_eq!(state.tab.get(), ItemTab::Code);
        state.open_tab("src/x.rs");
        assert_eq!(state.tab.get(), ItemTab::Code);
        assert_eq!(state.composer_draft.get(), "what does this do?");

        // Closing a tab likewise.
        state.close_tab("src/x.rs");
        assert_eq!(state.active.get().as_deref(), Some("src/y.rs"));
        assert_eq!(state.tab.get(), ItemTab::Code);

        // A composer on lines of a file other than the open one is not in
        // the code either, so opening or closing other tabs leaves Code up;
        // opening its own file draws it in the code again.
        state.close_composer();
        state.open_tab("src/x.rs");
        state.show_tab(ItemTab::Code);
        let anchor = Anchor {
            path: "src/x.rs".into(),
            start_line: 3,
            line: 3,
            side: Side::Right,
            commit_sha: "h".into(),
        };
        state.open_composer(None, Some(anchor), "why?".into(), choice);
        assert!(state.composer_in_code());
        state.open_tab("src/y.rs");
        assert_eq!(state.tab.get(), ItemTab::Code);
        state.open_tab("src/z.rs");
        assert_eq!(state.tab.get(), ItemTab::Code);
        state.close_tab("src/z.rs");
        assert_eq!(state.tab.get(), ItemTab::Code);
        state.open_tab("src/x.rs");
        assert!(state.composer_in_code());
        assert_eq!(state.tab.get(), ItemTab::Code);
        assert_eq!(state.composer_draft.get(), "why?");
    }

    /// Code with no file open opens none, with changes or without. The
    /// item's first visit asks for the tree, and later ones do not, nor
    /// the first again once the item comes back. Closing the last file's
    /// tab leaves Code showing, not Conversation.
    #[test]
    fn code_opens_no_file_asks_for_the_tree_once_and_stays_when_its_last_tab_closes() {
        let state = ReviewState::new();
        let open = |id: &str| {
            let mut item = perch_core::Item::new(
                &"slatedb/slatedb".parse().unwrap(),
                "2026-09-18T09:59:00Z".parse().unwrap(),
            );
            item.id = id.into();
            state.begin("Reading the worktree");
            state.item.set(Some(Arc::new(item)));
            state.restore_pane();
        };
        open("a");
        state
            .changed_files
            .set(Arc::new(vec![perch_git::ChangedFile {
                path: "src/a.rs".into(),
                old_path: None,
                status: perch_git::ChangeStatus::Modified,
                additions: 1,
                deletions: 0,
                binary: false,
                head_blob: None,
            }]));
        state.show_tab(ItemTab::Code);
        assert_eq!(state.tab.get(), ItemTab::Code);
        assert_eq!(state.pending_open.get(), None, "a change opened by itself");
        assert!(
            state.tree_wanted.get(),
            "the first visit did not ask for the tree"
        );

        state.tree_wanted.set(false);
        state.show_tab(ItemTab::Conversation);
        state.show_tab(ItemTab::Code);
        assert!(!state.tree_wanted.get(), "a later visit asked for the tree");

        // Another item's first visit asks; back on the first, none does.
        open("b");
        state.show_tab(ItemTab::Code);
        assert!(
            state.tree_wanted.get(),
            "another item's first visit did not ask"
        );
        open("a");
        assert!(!state.tree_wanted.get(), "the ask followed the item away");
        state.show_tab(ItemTab::Conversation);
        state.show_tab(ItemTab::Code);
        assert!(
            !state.tree_wanted.get(),
            "the item came back and asked again"
        );

        state.open_tab("src/a.rs");
        state.close_tab("src/a.rs");
        assert_eq!(state.active.get(), None);
        assert_eq!(state.tab.get(), ItemTab::Code);
    }

    /// An item opens on Conversation the first time, and after that on
    /// the pane it was left with: Conversation or Code, the files' tabs, the one showing, and the files shown whole. What
    /// its tabs hold is loading, the file showing first.
    #[test]
    fn an_item_opens_on_conversation_the_first_time_and_on_its_pane_after() {
        let state = ReviewState::new();
        let open = |id: &str| {
            let mut item = perch_core::Item::new(
                &"slatedb/slatedb".parse().unwrap(),
                "2026-09-18T09:59:00Z".parse().unwrap(),
            );
            item.id = id.into();
            state.begin("Reading the worktree");
            state.item.set(Some(Arc::new(item)));
            state.restore_pane()
        };
        let tabs = || {
            state
                .tabs
                .with(|t| t.iter().map(|t| t.path.clone()).collect::<Vec<_>>())
        };

        assert!(open("a").is_empty());
        assert_eq!(state.tab.get(), ItemTab::Conversation);
        assert!(tabs().is_empty());

        // Two files on Code, the second showing and shown whole.
        state.open_tab("src/x.rs");
        state.open_tab("src/y.rs");
        state.show_tab(ItemTab::Code);
        state.toggle_whole();

        // Another item, the first time: Conversation alone.
        assert!(open("b").is_empty());
        assert_eq!(state.tab.get(), ItemTab::Conversation);
        assert!(tabs().is_empty());
        assert_eq!(state.active.get(), None);
        assert!(state.whole.get().is_empty());
        state.open_tab("src/z.rs");

        // Back to the first, as it was left.
        assert_eq!(open("a"), ["src/y.rs", "src/x.rs"]);
        assert_eq!(state.tab.get(), ItemTab::Code);
        assert_eq!(tabs(), ["src/x.rs", "src/y.rs"]);
        assert_eq!(state.active.get().as_deref(), Some("src/y.rs"));
        assert!(!state.folded("src/y.rs"));
        assert!(state.folded("src/x.rs"));
        assert!(state.is_loading("src/x.rs") && state.is_loading("src/y.rs"));

        // And the second: its file's tab behind Conversation.
        assert_eq!(open("b"), ["src/z.rs"]);
        assert_eq!(state.tab.get(), ItemTab::Conversation);
        assert_eq!(tabs(), ["src/z.rs"]);
        assert_eq!(state.active.get().as_deref(), Some("src/z.rs"));
        assert!(state.whole.get().is_empty());
    }

    /// Where the reader was, on Conversation and in each file, waits with
    /// the item's pane while another item is open, and a file's place goes
    /// with its tab.
    #[test]
    fn the_places_on_an_items_tabs_wait_with_its_pane() {
        let state = ReviewState::new();
        let open = |id: &str| {
            let mut item = perch_core::Item::new(
                &"slatedb/slatedb".parse().unwrap(),
                "2026-09-18T09:59:00Z".parse().unwrap(),
            );
            item.id = id.into();
            state.begin("Reading the worktree");
            state.item.set(Some(Arc::new(item)));
            state.restore_pane()
        };
        let place = |y: f64| FilePlace {
            anchor: Some((3, 0.0)),
            x: 0.0,
            y,
            caret: Some((3, 1)),
            selection_start: None,
        };

        open("a");
        state.open_tab("src/x.rs");
        state.open_tab("src/y.rs");
        state.conversation_scroll.set(300.0);
        state.file_places.update(|places| {
            places.insert("src/x.rs".into(), place(66.0));
            places.insert("src/y.rs".into(), place(88.0));
        });

        open("b");
        assert_eq!(state.conversation_scroll.get(), 0.0);
        assert!(state.file_places.with(HashMap::is_empty));

        open("a");
        assert_eq!(state.conversation_scroll.get(), 300.0);
        assert_eq!(
            state.file_places.with(|p| p.get("src/x.rs").copied()),
            Some(place(66.0))
        );

        state.close_tab("src/x.rs");
        assert!(!state.file_places.with(|p| p.contains_key("src/x.rs")));
        assert_eq!(
            state.file_places.with(|p| p.get("src/y.rs").copied()),
            Some(place(88.0))
        );
    }

    #[test]
    fn each_item_keeps_its_unsent_composer_even_without_a_cached_page() {
        let state = ReviewState::new();
        let open = |id: &str| {
            let mut item = Item::new(
                &"slatedb/slatedb".parse().unwrap(),
                "2026-09-18T09:59:00Z".parse().unwrap(),
            );
            item.id = id.into();
            state.begin("Opening");
            state.item.set(Some(Arc::new(item)));
            state.restore_pane();
        };

        open("a");
        state.open_composer_with(None, None, "Looks good".into(), Destination::GitHub, None);
        state.composer_confirming.set(true);

        open("b");
        state.open_composer(Some("thread".into()), None, String::new(), opus_high());
        state.set_composer_mode(perch_core::RunMode::Work);
        state.composer_draft.set("Check this line\n".into());

        open("a");
        assert_eq!(state.composer_draft.get(), "Looks good");
        assert!(!state.composer_confirming.get());
        state.start_posting(1, "Looks good".into());

        open("b");
        let follow_up = state.composer.get().unwrap();
        assert_eq!(follow_up.thread_id.as_deref(), Some("thread"));
        assert_eq!(follow_up.destination, Destination::agent(opus_high()));
        assert_eq!(follow_up.mode, perch_core::RunMode::Work);
        assert_eq!(state.composer_draft.get(), "Check this line\n");
        state.close_composer();

        open("a");
        assert!(state.composer.get().is_none(), "already posting");
        open("b");
        assert!(state.composer.get().is_none(), "discarded");
    }

    #[test]
    fn whitespace_only_drafts_are_discarded_and_snippet_drafts_restore_to_page_composer() {
        use perch_core::Side;

        let state = ReviewState::new();
        let open = |id: &str| {
            let mut item = Item::new(
                &"slatedb/slatedb".parse().unwrap(),
                "2026-09-18T09:59:00Z".parse().unwrap(),
            );
            item.id = id.into();
            state.begin("Opening");
            state.item.set(Some(Arc::new(item)));
            state.restore_pane();
        };

        // Whitespace-only text is not kept across item switches.
        open("a");
        state.open_composer_with(None, None, "  \n\t ".into(), Destination::GitHub, None);
        open("b");
        open("a");
        assert!(state.composer.get().is_none());
        assert!(state.composer_draft.get().is_empty());

        // A snippet draft degrades to Conversation's page composer on restore,
        // still anchored to the same line.
        let anchor = Anchor {
            path: "src/x.rs".into(),
            start_line: 12,
            line: 12,
            side: Side::Right,
            commit_sha: "h".into(),
        };
        state.open_snippet_composer(
            anchor.clone(),
            SnippetLine {
                host_thread: "gh-1".into(),
                row: 4,
                from_hunk: true,
            },
            opus_high(),
        );
        state.composer_draft.set("Check bounds".into());
        assert!(state.composer.get().unwrap().snippet.is_some());

        open("b");
        open("a");
        let restored = state.composer.get().unwrap();
        assert!(restored.snippet.is_none());
        assert_eq!(restored.anchor, Some(anchor));
        assert_eq!(state.composer_draft.get(), "Check bounds");
    }

    #[test]
    fn restored_thread_and_edit_composers_unfold_or_close_when_targets_change() {
        use perch_core::Side;

        let state = ReviewState::new();
        let open = |id: &str| {
            let mut item = Item::new(
                &"slatedb/slatedb".parse().unwrap(),
                "2026-09-18T09:59:00Z".parse().unwrap(),
            );
            item.id = id.into();
            state.begin("Opening");
            state.item.set(Some(Arc::new(item)));
            state.restore_pane();
        };

        // A follow-up on a thread that got resolved and folded while away
        // unfolds when the thread list arrives.
        let mut thread = github_thread(10, 3, Side::Right, "2026-09-18T10:00:00Z", 0);
        let thread_id = thread.id.clone();
        open("a");
        state.set_comment_threads(Arc::new(vec![thread.clone()]));
        state.open_composer(
            Some(thread_id.clone()),
            thread.anchor.clone(),
            "Still worth checking".into(),
            opus_high(),
        );
        state.toggle_fold(&thread_id);
        assert!(state.is_folded(&thread_id));

        open("b");
        open("a");
        thread.resolved = true;
        state.set_comment_threads(Arc::new(vec![thread.clone()]));
        assert!(state.composer.get().is_some());
        assert_eq!(state.composer_draft.get(), "Still worth checking");
        assert!(!state.is_folded(&thread_id));
        assert!(!state.is_collapsed(&CardId::Thread(thread_id.clone())));

        // If the edited message disappears from its thread, close the composer.
        let msg_id = thread.messages[0].id.clone();
        state.open_composer_with(
            Some(thread_id.clone()),
            thread.anchor.clone(),
            "Edited".into(),
            Destination::GitHub,
            Some(msg_id),
        );
        open("b");
        open("a");
        let mut replaced = thread.clone();
        replaced.messages[0].id = "other-msg".into();
        state.set_comment_threads(Arc::new(vec![replaced]));
        assert!(state.composer.get().is_none());
        assert!(state.composer_draft.get().is_empty());

        // If the host thread itself disappears, close the follow-up composer.
        state.set_comment_threads(Arc::new(vec![thread.clone()]));
        state.open_composer(
            Some(thread_id.clone()),
            thread.anchor.clone(),
            "Follow up".into(),
            opus_high(),
        );
        open("b");
        open("a");
        state.set_comment_threads(Arc::new(vec![]));
        assert!(state.composer.get().is_none());
        assert!(state.composer_draft.get().is_empty());

        // An in-place comment edit closes when its comment disappears from
        // the discussion, and stays open while the comment is present.
        let comment = perch_core::IssueComment {
            id: 1,
            user: "octocat".into(),
            user_avatar_url: String::new(),
            body: "Original".into(),
            created_at: "2026-09-18T10:00:00Z".parse().unwrap(),
            updated_at: None,
            html_url: String::new(),
            remote_id: Some(perch_core::RemoteId::new("gh:ic:1")),
            handle: None,
            viewer_can_update: true,
            viewer_can_delete: false,
            reactions: Default::default(),
        };
        let with_comment = perch_core::Discussion {
            comments: vec![comment],
            ..Default::default()
        };
        state.discussion.set(Some(Arc::new(with_comment.clone())));
        state.open_composer_with(
            None,
            None,
            "Revised".into(),
            Destination::GitHub,
            Some("gh:ic:1".into()),
        );
        open("b");
        open("a");
        state.discussion.set(Some(Arc::new(with_comment)));
        state.reconcile_composer_for_comments();
        assert_eq!(state.composer_draft.get(), "Revised");

        state
            .discussion
            .set(Some(Arc::new(perch_core::Discussion::default())));
        state.reconcile_composer_for_comments();
        assert!(state.composer.get().is_none());
        assert!(state.composer_draft.get().is_empty());
    }

    #[test]
    fn each_item_keeps_its_review_draft_and_close_reason_across_navigation() {
        use perch_core::{IssueCloseReason, PullReviewEvent};

        let state = ReviewState::new();
        let open = |id: &str| {
            let mut item = Item::new(
                &"slatedb/slatedb".parse().unwrap(),
                "2026-09-18T09:59:00Z".parse().unwrap(),
            );
            item.id = id.into();
            state.begin("Opening");
            state.item.set(Some(Arc::new(item)));
            state.restore_pane();
        };

        open("a");
        state.submit_review_draft.set("Needs tests".into());
        state
            .submit_review_event
            .set(PullReviewEvent::RequestChanges);
        state
            .composer_close_reason
            .set(IssueCloseReason::Duplicate(1387));

        open("b");
        assert!(state.submit_review_draft.get().is_empty());
        assert_eq!(state.submit_review_event.get(), PullReviewEvent::Comment);
        assert_eq!(
            state.composer_close_reason.get(),
            IssueCloseReason::Completed
        );
        // Whitespace-only summary with a non-default verdict keeps the verdict
        // without the whitespace; an in-flight review is not restored.
        state.submit_review_draft.set("   ".into());
        state.submit_review_event.set(PullReviewEvent::Approve);

        open("a");
        assert_eq!(state.submit_review_draft.get(), "Needs tests");
        assert_eq!(
            state.submit_review_event.get(),
            PullReviewEvent::RequestChanges
        );
        assert_eq!(
            state.composer_close_reason.get(),
            IssueCloseReason::Duplicate(1387)
        );
        state.begin_submit_review(9);
        state.start_closing(10, String::new());

        open("b");
        assert!(state.submit_review_draft.get().is_empty());
        assert_eq!(state.submit_review_event.get(), PullReviewEvent::Approve);

        open("a");
        assert!(state.submit_review_draft.get().is_empty());
        assert_eq!(state.submit_review_event.get(), PullReviewEvent::Comment);
        assert_eq!(
            state.composer_close_reason.get(),
            IssueCloseReason::Completed
        );
    }

    #[test]
    fn a_notice_gives_up_a_sent_questions_rows() {
        use perch_core::Side;
        let state = ReviewState::new();
        state.files.update(|m| {
            m.insert("src/x.rs".into(), Arc::new(spliced_file()));
        });
        state.active.set(Some("src/x.rs".into()));
        // Lines are picked on Code.
        state.show_tab(ItemTab::Code);
        let anchor = Anchor {
            path: "src/x.rs".into(),
            start_line: 3,
            line: 3,
            side: Side::Right,
            commit_sha: "h".into(),
        };
        let choice = (
            perch_agent::Backend::ClaudeCode,
            "sonnet".to_string(),
            perch_agent::Effort::Medium,
        );

        // Nothing sent: nothing to give up.
        state.drop_sent_placeholder();
        assert!(state.sent_composer.get().is_none());

        // Sent and laid out at ten rows, the send fails: the rows go, and
        // the composer that was already closed stays closed.
        state.open_composer(None, Some(anchor.clone()), String::new(), choice);
        state.set_card_rows(&CardId::Composer, 10);
        state.composer_sent();
        assert_eq!(state.sent_composer.get(), Some(anchor));
        state.drop_sent_placeholder();
        assert!(state.sent_composer.get().is_none());
        assert!(
            state.cards_in("src/x.rs").is_empty(),
            "the placeholder's rows went with it"
        );
        assert!(!state.card_rows.get().contains_key(&CardId::Composer));
        assert!(state.composer.get().is_none());
    }

    #[test]
    fn a_sent_question_keeps_its_cards_rows_until_the_threads_arrive_and_escape_gives_them_up() {
        use perch_core::Side;
        let state = ReviewState::new();
        state.files.update(|m| {
            m.insert("src/x.rs".into(), Arc::new(spliced_file()));
        });
        state.active.set(Some("src/x.rs".into()));
        // Lines are picked on Code.
        state.show_tab(ItemTab::Code);
        let anchor = Anchor {
            path: "src/x.rs".into(),
            start_line: 3,
            line: 3,
            side: Side::Right,
            commit_sha: "h".into(),
        };
        let choice = (
            perch_agent::Backend::ClaudeCode,
            "sonnet".to_string(),
            perch_agent::Effort::Medium,
        );

        // Opened, laid out at ten rows, and sent: the composer is gone,
        // and the card's rows stay under its lines.
        state.open_composer(None, Some(anchor.clone()), String::new(), choice.clone());
        state.set_card_rows(&CardId::Composer, 10);
        assert_eq!(
            state.cards_in("src/x.rs"),
            vec![Card {
                id: CardId::Composer,
                after_display_line: 4,
                rows: 10,
                side: perch_core::Side::Right
            }]
        );
        state.composer_sent();
        assert!(state.composer.get().is_none());
        assert_eq!(state.sent_composer.get(), Some(anchor.clone()));
        assert_eq!(
            state.cards_in("src/x.rs"),
            vec![Card {
                id: CardId::Composer,
                after_display_line: 4,
                rows: 10,
                side: perch_core::Side::Right
            }]
        );

        // Threads with nothing new, as a reaction's store sends them,
        // leave the rows waiting.
        state.set_comment_threads(Arc::new(vec![]));
        assert_eq!(state.sent_composer.get(), Some(anchor.clone()));

        // The thread arrives, and its card takes the place of the rows.
        state.set_comment_threads(Arc::new(vec![anchored(
            "new",
            3,
            3,
            "2026-09-18T10:00:00Z",
            false,
        )]));
        assert_eq!(state.sent_composer.get(), None);
        let cards = state.cards_in("src/x.rs");
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].id, CardId::Thread("new".into()));
        assert!(
            !state.card_rows.get().contains_key(&CardId::Composer),
            "the next composer starts on the estimate"
        );

        // Escape gives the rows up at once.
        state.open_composer(None, Some(anchor.clone()), String::new(), choice.clone());
        state.set_card_rows(&CardId::Composer, 10);
        state.close_composer();
        assert_eq!(state.cards_in("src/x.rs").len(), 1);
        assert!(!state.card_rows.get().contains_key(&CardId::Composer));

        // A question sent from Conversation keeps no rows: it was no card.
        state.open_composer(None, None, String::new(), choice.clone());
        state.composer_sent();
        assert_eq!(state.sent_composer.get(), None);
        state.show_tab(ItemTab::Code);

        // A new composer opened before the thread lands takes the
        // placeholder's place: there is one composer card at a time.
        state.open_composer(None, Some(anchor.clone()), String::new(), choice.clone());
        state.composer_sent();
        assert!(state.sent_composer.get().is_some());
        state.open_composer(None, Some(anchor.clone()), String::new(), choice.clone());
        assert_eq!(state.sent_composer.get(), None);
        assert_eq!(
            state
                .cards_in("src/x.rs")
                .iter()
                .filter(|c| c.id == CardId::Composer)
                .count(),
            1
        );

        // A suggestion put in the file brings no thread, so its rows go
        // with the composer rather than wait under the lines for one.
        state.close_composer();
        state.open_composer(None, Some(anchor), "```suggestion\nx\n```".into(), choice);
        state.set_card_rows(&CardId::Composer, 10);
        state.start_applying(7, "```suggestion\nx\n```".into());
        state.settle_issue_comment(7, Ok(()));
        assert!(state.composer.get().is_none());
        assert_eq!(state.sent_composer.get(), None);
        assert!(!state
            .cards_in("src/x.rs")
            .iter()
            .any(|c| c.id == CardId::Composer));
    }

    #[test]
    fn a_cards_laid_out_rows_are_written_when_they_change_and_not_otherwise() {
        use floem::reactive::{Effect, SignalTrack};
        let state = ReviewState::new();
        let card = CardId::Thread("t1".into());
        // Every write rebuilds the open file's document, so the writes
        // are counted through what a write runs.
        let writes = RwSignal::new(0);
        Effect::new(move |_| {
            state.card_rows.track();
            writes.update(|w| *w += 1);
        });
        assert_eq!(writes.get(), 1, "the effect's first run");

        state.set_card_rows(&card, 8);
        assert_eq!(state.card_rows.get().get(&card), Some(&8));
        assert_eq!(writes.get(), 2);
        state.set_card_rows(&card, 8);
        assert_eq!(writes.get(), 2, "the same rows again is no write");
        state.set_card_rows(&card, 5);
        assert_eq!(state.card_rows.get().get(&card), Some(&5));
        assert_eq!(writes.get(), 3);
        // Another card's rows are its own.
        state.set_card_rows(&CardId::Thread("t2".into()), 5);
        assert_eq!(writes.get(), 4);
        assert_eq!(state.card_rows.get().len(), 2);
    }

    #[test]
    fn a_thread_arriving_outdated_starts_collapsed_once_and_the_readers_choice_stands_after() {
        let state = ReviewState::new();
        let stale = CardId::Thread("stale".into());
        let fresh = CardId::Thread("fresh".into());
        state.set_comment_threads(Arc::new(vec![
            anchored("stale", 1, 1, "2026-09-18T09:00:00Z", true),
            anchored("fresh", 2, 2, "2026-09-18T09:00:00Z", false),
        ]));
        assert!(state.is_collapsed(&stale));
        assert!(!state.is_collapsed(&fresh));
        assert_eq!(state.comment_threads.get().len(), 2);

        // Opened by the reader, it stays open when the threads come again,
        // as they do every time the item is opened.
        state.toggle_card(&stale);
        state.begin("Reading the pull request");
        assert!(state.comment_threads.get().is_empty());
        assert!(
            !state.is_collapsed(&stale),
            "the reader's choice outlives the item"
        );
        state.set_comment_threads(Arc::new(vec![anchored(
            "stale",
            1,
            1,
            "2026-09-18T09:00:00Z",
            true,
        )]));
        assert!(!state.is_collapsed(&stale));

        // A thread with no anchor is no card, and a new outdated one is
        // collapsed as the first was.
        let mut worktree = anchored("worktree", 1, 1, "2026-09-18T09:00:00Z", true);
        worktree.anchor = None;
        state.set_comment_threads(Arc::new(vec![
            worktree,
            anchored("another", 3, 3, "2026-09-18T09:00:00Z", true),
        ]));
        assert!(!state.is_collapsed(&CardId::Thread("worktree".into())));
        assert!(state.is_collapsed(&CardId::Thread("another".into())));
    }

    #[test]
    fn a_reveal_is_kept_by_path_and_blob_and_reset_forgets_the_run_it_is_in() {
        let state = ReviewState::new();
        assert!(state.reveals_for("src/x.rs", "b1").is_empty());
        state.reveal("src/x.rs", "b1", 4, 23);
        state.reveal("src/x.rs", "b2", 50, 60);
        assert!(state.reveals_for("src/x.rs", "b1").overlaps(4, 37));
        assert!(
            !state.reveals_for("src/x.rs", "b1").overlaps(50, 60),
            "another blob's reveal is another file's"
        );
        // Reset on a piece of the run folds the whole run: the piece
        // remembers the run it was cut from.
        let piece = crate::review::doc::Run {
            first: 25,
            last: 38,
            first_head: 24,
            default_heads: (4, 37),
        };
        state.reset("src/x.rs", "b1", &[piece.default_heads]);
        assert!(state.reveals_for("src/x.rs", "b1").is_empty());
        assert!(
            state.reveals_for("src/x.rs", "b2").overlaps(50, 60),
            "and no other"
        );
        let key = ("src/x.rs".to_string(), "b1".to_string());
        assert!(
            !state.reveals.get().contains_key(&key),
            "an empty set is dropped"
        );

        // Each went to the store as it happened, the reset over the whole
        // run the piece was cut from.
        assert_eq!(
            state.pending_reveals.get(),
            vec![
                RevealWrite::Reveal {
                    path: "src/x.rs".into(),
                    blob: "b1".into(),
                    first: 4,
                    last: 23
                },
                RevealWrite::Reveal {
                    path: "src/x.rs".into(),
                    blob: "b2".into(),
                    first: 50,
                    last: 60
                },
                RevealWrite::Reset {
                    path: "src/x.rs".into(),
                    blob: "b1".into(),
                    first: 4,
                    last: 37
                },
            ]
        );

        // A file with no blob keeps its reveals here and sends nothing.
        state.pending_reveals.set(Vec::new());
        state.reveal("untracked.rs", "", 0, 9);
        state.reset("untracked.rs", "", &[piece.default_heads]);
        assert!(state.pending_reveals.get().is_empty());
        assert!(
            state.reveals_for("untracked.rs", "").is_empty(),
            "the reset still took in memory"
        );

        // A divider carrying a run taken whole resets both, one write each.
        state.reveal("src/x.rs", "b1", 4, 23);
        state.reveal("src/x.rs", "b1", 43, 58);
        state.reveal("src/x.rs", "b1", 70, 79);
        state.pending_reveals.set(Vec::new());
        state.reset("src/x.rs", "b1", &[(4, 37), (43, 58)]);
        assert_eq!(
            state
                .reveals_for("src/x.rs", "b1")
                .iter()
                .collect::<Vec<_>>(),
            vec![(70, 79)]
        );
        assert_eq!(
            state.pending_reveals.get(),
            vec![
                RevealWrite::Reset {
                    path: "src/x.rs".into(),
                    blob: "b1".into(),
                    first: 4,
                    last: 37
                },
                RevealWrite::Reset {
                    path: "src/x.rs".into(),
                    blob: "b1".into(),
                    first: 43,
                    last: 58
                },
            ]
        );
    }

    #[test]
    fn next_unviewed_is_none_once_everything_is_viewed() {
        let state = state();
        state.viewed.set(Arc::new(
            [
                ("a.rs", "blob-a"),
                ("b.rs", "blob-b"),
                ("gone.rs", perch_git::DELETED_VIEWED_KEY),
                ("c.rs", "blob-c"),
            ]
            .into_iter()
            .map(|(p, b)| (p.to_string(), b.to_string()))
            .collect(),
        ));
        assert_eq!(state.next_unviewed(Some("a.rs"), true), None);
        assert_eq!(state.viewed_count(), (4, 4));

        state
            .changed_files
            .set(Arc::new(vec![changed("a.rs", Some("blob-a"))]));
        assert_eq!(state.next_unviewed(Some("a.rs"), true), None);
        assert_eq!(state.next_unviewed(None, false), None);
        assert_eq!(state.viewed_count(), (1, 1));

        state.changed_files.set(Arc::new(Vec::new()));
        assert_eq!(state.next_unviewed(None, true), None);
        assert_eq!(state.viewed_count(), (0, 0));
    }

    #[test]
    fn the_history_goes_back_and_forward_and_drops_the_oldest() {
        let place = |line: usize| Place {
            item: None,
            spot: Spot::Line {
                path: "src/a.rs".into(),
                line,
            },
        };
        let mut history = History::default();
        assert_eq!(history.back(Some(place(0))), None);
        assert_eq!(history.forward(Some(place(0))), None);

        // Two jumps: from 1 to 5, then from 5 to 9.
        history.push(place(1));
        history.push(place(5));

        // Back lands on 5 with 9 kept ahead, then on 1 with 5 ahead.
        assert_eq!(history.back(Some(place(9))), Some(place(5)));
        assert_eq!(history.back(Some(place(5))), Some(place(1)));
        assert_eq!(
            history.back(Some(place(1))),
            None,
            "nothing before the first"
        );
        assert_eq!(history.forward(Some(place(1))), Some(place(5)));
        assert_eq!(history.forward(Some(place(5))), Some(place(9)));
        assert_eq!(history.forward(Some(place(9))), None);

        // A jump from the middle of the history clears what was ahead.
        assert_eq!(history.back(Some(place(9))), Some(place(5)));
        history.push(place(5));
        assert_eq!(history.forward(Some(place(20))), None);
        // And jumping twice from one place is one place, not two.
        history.push(place(5));
        assert_eq!(history.back(Some(place(20))), Some(place(5)));
        assert_eq!(history.back(Some(place(5))), Some(place(1)));

        let mut long = History::default();
        for line in 0..(HISTORY_CAP + 10) {
            long.push(place(line));
        }
        let mut back = 0;
        while long.back(Some(place(999))).is_some() {
            back += 1;
        }
        assert_eq!(back, HISTORY_CAP, "the oldest were dropped");
    }

    #[test]
    fn a_tab_opening_a_file_asked_for_already_is_still_opening_until_it_lands() {
        let state = ReviewState::new();
        state.tab.set(ItemTab::Code);
        // Something asked first, and its answer never came: the tab opened
        // after does not ask, so only asking again can land the file.
        assert!(state.begin_load("src/a.rs"));
        assert!(!state.open_tab("src/a.rs"), "already loading, no ask");
        let epoch = state.editor_epoch.get_untracked();
        assert!(state.still_opening("src/a.rs", epoch));

        let file = Arc::new(crate::backend::build_loaded_file(
            "src/a.rs".into(),
            "fn a() {}\n".into(),
            String::new(),
            None,
            false,
            Scope::Branch,
            String::new(),
        ));
        state.finish_load("src/a.rs", file);
        assert!(!state.still_opening("src/a.rs", epoch), "it landed");

        // A failed load is not asked for again.
        state.open_tab("src/b.rs");
        let epoch = state.editor_epoch.get_untracked();
        state.fail_load("src/b.rs");
        assert!(!state.still_opening("src/b.rs", epoch));

        // Nor is one whose editor has gone.
        state.open_tab("src/c.rs");
        let epoch = state.editor_epoch.get_untracked();
        state.open_tab("src/a.rs");
        assert!(!state.still_opening("src/c.rs", epoch));
    }

    #[test]
    fn a_jump_remembers_where_it_left_and_the_keys_walk_the_history() {
        let state = ReviewState::new();
        state.tab.set(ItemTab::Code);
        let file = |path: &str| {
            Arc::new(crate::backend::build_loaded_file(
                path.into(),
                "fn a() {}\nfn b() {}\nfn c() {}\n".into(),
                String::new(),
                None,
                false,
                Scope::Branch,
                String::new(),
            ))
        };
        state.open_tab("src/a.rs");
        state.finish_load("src/a.rs", file("src/a.rs"));
        state.last_position.set(Some((1, 3)));

        // A jump to another file: the place left is a.rs line 1.
        state.navigate_to("src/b.rs", 2, 3);
        assert_eq!(state.pending_jump.get(), Some(("src/b.rs".into(), 2, 3)));

        // The view opened b.rs and the caret landed on line 2.
        state.pending_jump.set(None);
        state.open_for_jump(|| state.open_tab("src/b.rs"));
        state.finish_load("src/b.rs", file("src/b.rs"));
        state.last_position.set(Some((2, 3)));

        state.travel(true);
        assert_eq!(state.pending_jump.get(), Some(("src/a.rs".into(), 1, 0)));
        state.pending_jump.set(None);
        state.open_for_jump(|| state.open_tab("src/a.rs"));
        state.last_position.set(Some((1, 0)));

        state.travel(false);
        assert_eq!(state.pending_jump.get(), Some(("src/b.rs".into(), 2, 0)));
        state.pending_jump.set(None);
        state.travel(false);
        assert_eq!(state.pending_jump.get(), None, "nothing ahead");
    }

    #[test]
    fn a_gotos_answer_opens_one_location_lists_several_and_drops_a_stale_one() {
        let state = ReviewState::new();
        let located = |path: &str, line: usize| Located {
            path: path.into(),
            outside: None,
            line,
            character: 4,
            text: "x".into(),
            base: false,
        };
        let ask = |token| GotoAsk {
            token,
            symbol: "x".into(),
            kind: Locations::Definitions,
            noun: "definition",
        };
        state.goto.set(Some(ask(7)));

        // A stale token answers nothing and leaves the ask waiting.
        state.finish_goto(6, Ok(vec![located("src/a.rs", 3)]));
        assert_eq!(state.pending_jump.get(), None);
        assert!(state.goto.get().is_some());

        state.finish_goto(7, Ok(vec![located("src/a.rs", 3)]));
        assert_eq!(state.pending_jump.get(), Some(("src/a.rs".into(), 2, 4)));
        assert!(state.goto.get().is_none(), "the ask is answered");

        state.pending_jump.set(None);
        state.goto.set(Some(ask(8)));
        state.finish_goto(8, Ok(vec![located("src/a.rs", 3), located("src/b.rs", 9)]));
        assert_eq!(
            state.pending_jump.get(),
            None,
            "several open the panel, not a file"
        );
        let panel = state.references.get().expect("the panel opened");
        assert_eq!(panel.kind, Locations::Definitions);
        assert_eq!(panel.symbol, "x");
        assert_eq!(panel.locations.len(), 2);
        assert!(!panel.pending);

        assert_eq!(state.pending_notice.get(), None, "an answer is no news");
    }

    #[test]
    fn a_goto_that_finds_nothing_or_fails_says_so() {
        let state = ReviewState::new();
        let ask = |token, noun| GotoAsk {
            token,
            symbol: "alpha".into(),
            kind: Locations::Definitions,
            noun,
        };

        state.goto.set(Some(ask(9, "definition")));
        state.finish_goto(9, Ok(vec![]));
        assert_eq!(state.pending_jump.get(), None, "none opens nothing");
        assert!(state.references.get().is_none());
        assert_eq!(
            state.pending_notice.get().as_deref(),
            Some("No definition found for `alpha`")
        );

        // rust-analyzer with no workspace loaded answers "content modified".
        state.pending_notice.set(None);
        state.goto.set(Some(ask(10, "type definition")));
        state.finish_goto(
            10,
            Err("the language server reported: content modified".into()),
        );
        assert_eq!(state.pending_jump.get(), None);
        assert_eq!(
            state.pending_notice.get().as_deref(),
            Some(
                "No type definition found for `alpha` \
                 (the language server reported: content modified)"
            )
        );

        // An answer to an ask since replaced says nothing.
        state.pending_notice.set(None);
        state.goto.set(Some(ask(12, "definition")));
        state.finish_goto(11, Ok(vec![]));
        assert_eq!(state.pending_notice.get(), None);
    }

    #[test]
    fn an_origin_is_read_off_the_path() {
        assert_eq!(Origin::of_path("src/lib.rs"), Origin::Worktree);
        let outside = Origin::of_path("/opt/vendor/src/lib.rs");
        assert_eq!(outside.label(), Some("/opt/vendor/src/lib.rs"));
        assert!(outside.is_outside());
        assert!(!Origin::Worktree.is_outside());

        let state = ReviewState::new();
        state.open_tab("/opt/vendor/src/lib.rs");
        assert_eq!(
            state.tabs.get()[0].origin,
            Origin::Outside {
                label: "/opt/vendor/src/lib.rs".into()
            },
            "the tab carries the origin before the file has loaded"
        );

        // A class file jdtls names is outside too, and read from jdtls.
        let class_file = "jdt://contents/java.base/java.util/List.class";
        state.open_tab(class_file);
        assert_eq!(
            state.tabs.get()[1].origin,
            Origin::Outside {
                label: "JDK".into()
            }
        );
    }

    /// `anchored("t1", ..)` with its last message replaced by one from
    /// `author`, of `origin`, on GitHub as `github_id`, with `run`.
    fn thread_ending_in(
        author: perch_core::Author,
        origin: perch_core::ThreadOrigin,
        github_id: Option<u64>,
        run: Option<perch_core::RunRecord>,
    ) -> CommentThread {
        let mut thread = anchored("t1", 3, 3, "2026-09-18T10:00:00Z", false);
        let mut last = thread.messages[0].clone();
        last.id = "t1-last".into();
        last.author = author;
        last.origin = origin;
        last.remote_id = github_id.map(|id| perch_core::RemoteId::new(format!("gh:rc:{id}")));
        last.run = run.map(Box::new);
        thread.messages.push(last);
        thread
    }

    fn agent_run(model: &str, effort: &str) -> perch_core::RunRecord {
        perch_core::RunRecord {
            id: "r1".into(),
            backend: "claude-code".into(),
            model: model.into(),
            effort: effort.into(),
            status: perch_core::RunStatus::Completed,
            ..Default::default()
        }
    }

    fn sonnet_medium() -> AgentChoice {
        (
            perch_agent::Backend::ClaudeCode,
            "sonnet".into(),
            perch_agent::Effort::Medium,
        )
    }

    fn opus_high() -> AgentChoice {
        (
            perch_agent::Backend::ClaudeCode,
            "opus".into(),
            perch_agent::Effort::High,
        )
    }

    #[test]
    fn editing_a_draft_opens_on_github_whatever_else_is_true() {
        use perch_core::{Author, ThreadOrigin};
        let thread = thread_ending_in(Author::User, ThreadOrigin::Local, None, None);
        let agent = perch_core::AgentConfig::default();
        let d = default_destination(
            Some(&thread),
            thread.anchor.as_ref(),
            Some(Destination::agent(opus_high())),
            Some(opus_high()),
            sonnet_medium(),
            true,
            &agent,
        );
        assert_eq!(d, Destination::GitHub);
    }

    #[test]
    fn posting_the_draft_while_asking_a_model_keeps_the_question_private() {
        use perch_core::{Author, ThreadOrigin};
        let state = ReviewState::new();
        let mut thread = thread_ending_in(Author::User, ThreadOrigin::Remote, None, None);
        state.set_comment_threads(Arc::new(vec![thread.clone()]));
        state.open_composer_with(
            Some(thread.id.clone()),
            thread.anchor.clone(),
            "Can this happen?".into(),
            Destination::GitHub,
            Some(thread.messages.last().unwrap().id.clone()),
        );
        state.set_destination(Destination::agent(sonnet_medium()));
        thread.messages.last_mut().unwrap().remote_id = Some(perch_core::RemoteId::new("gh:rc:42"));
        state.set_comment_threads(Arc::new(vec![thread.clone()]));

        let composer = state.composer.get().unwrap();
        assert_eq!(composer.editing, None);
        assert_eq!(composer.thread_id, Some(thread.id));
        assert_eq!(composer.destination, Destination::agent(sonnet_medium()));
        assert_eq!(state.composer_draft.get(), "Can this happen?");
    }

    #[test]
    fn a_follow_up_under_a_github_user_or_the_readers_own_comment_opens_on_github() {
        use perch_core::{Author, ThreadOrigin};
        let agent = perch_core::AgentConfig::default();
        let under = |thread: CommentThread| {
            default_destination(
                Some(&thread),
                thread.anchor.as_ref(),
                None,
                Some(opus_high()),
                sonnet_medium(),
                false,
                &agent,
            )
        };
        let theirs = thread_ending_in(
            Author::RemoteUser("octocat".into()),
            ThreadOrigin::Remote,
            Some(31),
            None,
        );
        assert_eq!(under(theirs), Destination::GitHub);
        let draft = thread_ending_in(Author::User, ThreadOrigin::Remote, None, None);
        assert_eq!(under(draft), Destination::GitHub, "a draft of the reader's");
        let posted = thread_ending_in(Author::User, ThreadOrigin::Remote, Some(32), None);
        assert_eq!(
            under(posted),
            Destination::GitHub,
            "a comment the reader posted"
        );
    }

    #[test]
    fn a_follow_up_under_an_agent_opens_on_that_agent_at_its_runs_effort() {
        use perch_core::{Author, ThreadOrigin};
        let agent = perch_core::AgentConfig::default();
        let answered = |run: Option<perch_core::RunRecord>| {
            thread_ending_in(
                Author::Agent {
                    backend: "claude-code".into(),
                    model: "opus".into(),
                },
                ThreadOrigin::Local,
                None,
                run,
            )
        };
        let thread = answered(Some(agent_run("opus", "high")));
        let d = default_destination(
            Some(&thread),
            thread.anchor.as_ref(),
            Some(Destination::GitHub),
            None,
            sonnet_medium(),
            false,
            &agent,
        );
        assert_eq!(d, Destination::agent(opus_high()));

        // Without a run, the defaults' effort.
        let thread = answered(None);
        let d = default_destination(
            Some(&thread),
            thread.anchor.as_ref(),
            None,
            None,
            sonnet_medium(),
            false,
            &agent,
        );
        assert_eq!(
            d,
            Destination::Agent {
                backend: perch_agent::Backend::ClaudeCode,
                model: "opus".into(),
                effort: perch_agent::Effort::Medium,
            }
        );
    }

    #[test]
    fn a_follow_up_under_an_agent_keeps_to_what_config_offers() {
        use perch_core::{Author, ThreadOrigin};
        // Codex's gpt-5 takes low to high; the run went at xhigh, which
        // the catalog has since dropped.
        let mut agent = perch_core::AgentConfig::default();
        agent.codex.models = vec!["gpt-5".into()];
        agent.codex.efforts.insert(
            "gpt-5".into(),
            vec!["low".into(), "medium".into(), "high".into()],
        );
        let mut run = agent_run("gpt-5", "xhigh");
        run.backend = "codex".into();
        let thread = thread_ending_in(
            Author::Agent {
                backend: "codex".into(),
                model: "gpt-5".into(),
            },
            ThreadOrigin::Local,
            None,
            Some(run),
        );
        let d = default_destination(
            Some(&thread),
            thread.anchor.as_ref(),
            None,
            None,
            sonnet_medium(),
            false,
            &agent,
        );
        assert_eq!(
            d,
            Destination::Agent {
                backend: perch_agent::Backend::Codex,
                model: "gpt-5".into(),
                effort: perch_agent::Effort::High,
            },
            "the nearest effort the model takes"
        );

        // A follow-up under a fast/ultrafast run keeps its speed, including
        // when Claude reports a resolved model ID instead of the alias.
        let mut fast_agent = perch_core::AgentConfig::default();
        fast_agent.models.push("opus (Fast)".into());
        fast_agent.codex.models = vec!["gpt-6.2-sol".into(), "gpt-6.2-sol (Ultrafast)".into()];

        let mut claude_run = agent_run("claude-opus-5-5 (Fast)", "high");
        claude_run.requested_model = "opus (Fast)".into();
        let claude_thread = thread_ending_in(
            Author::Agent {
                backend: "claude-code".into(),
                model: "claude-opus-5-5 (Fast)".into(),
            },
            ThreadOrigin::Local,
            None,
            Some(claude_run),
        );
        assert_eq!(
            default_destination(
                Some(&claude_thread),
                claude_thread.anchor.as_ref(),
                None,
                None,
                sonnet_medium(),
                false,
                &fast_agent,
            ),
            Destination::Agent {
                backend: perch_agent::Backend::ClaudeCode,
                model: "opus (Fast)".into(),
                effort: perch_agent::Effort::High,
            }
        );

        let mut codex_run = agent_run("gpt-6.2-sol (Ultrafast)", "high");
        codex_run.backend = "codex".into();
        codex_run.requested_model = "gpt-6.2-sol (Ultrafast)".into();
        let codex_thread = thread_ending_in(
            Author::Agent {
                backend: "codex".into(),
                model: "gpt-6.2-sol (Ultrafast)".into(),
            },
            ThreadOrigin::Local,
            None,
            Some(codex_run),
        );
        assert_eq!(
            default_destination(
                Some(&codex_thread),
                codex_thread.anchor.as_ref(),
                None,
                None,
                sonnet_medium(),
                false,
                &fast_agent,
            ),
            Destination::Agent {
                backend: perch_agent::Backend::Codex,
                model: "gpt-6.2-sol (Ultrafast)".into(),
                effort: perch_agent::Effort::High,
            }
        );

        // A model config no longer lists at all: the last agent used.
        agent.codex.models.clear();
        let d = default_destination(
            Some(&thread),
            thread.anchor.as_ref(),
            None,
            Some(opus_high()),
            sonnet_medium(),
            false,
            &agent,
        );
        assert_eq!(d, Destination::agent(opus_high()));
    }

    #[test]
    fn a_follow_up_under_the_readers_own_question_opens_on_the_last_agent() {
        use perch_core::{Author, ThreadOrigin};
        let agent = perch_core::AgentConfig::default();
        let thread = thread_ending_in(Author::User, ThreadOrigin::Local, None, None);
        let d = default_destination(
            Some(&thread),
            thread.anchor.as_ref(),
            Some(Destination::GitHub),
            Some(opus_high()),
            sonnet_medium(),
            false,
            &agent,
        );
        assert_eq!(d, Destination::agent(opus_high()));
        let d = default_destination(
            Some(&thread),
            thread.anchor.as_ref(),
            Some(Destination::GitHub),
            None,
            sonnet_medium(),
            false,
            &agent,
        );
        assert_eq!(d, Destination::agent(sonnet_medium()), "else the defaults");

        // An empty thread has no last message to follow.
        let mut empty = thread.clone();
        empty.messages.clear();
        let d = default_destination(
            Some(&empty),
            empty.anchor.as_ref(),
            Some(Destination::GitHub),
            Some(opus_high()),
            sonnet_medium(),
            false,
            &agent,
        );
        assert_eq!(d, Destination::agent(opus_high()));
    }

    #[test]
    fn a_new_composer_on_lines_opens_where_its_face_last_sent_and_one_on_the_item_on_an_agent() {
        let agent = perch_core::AgentConfig::default();
        let anchor = anchored("t1", 3, 3, "2026-09-18T10:00:00Z", false).anchor;
        let d = default_destination(
            None,
            anchor.as_ref(),
            Some(Destination::GitHub),
            Some(opus_high()),
            sonnet_medium(),
            false,
            &agent,
        );
        assert_eq!(d, Destination::GitHub);
        let d = default_destination(
            None,
            anchor.as_ref(),
            None,
            Some(opus_high()),
            sonnet_medium(),
            false,
            &agent,
        );
        assert_eq!(
            d,
            Destination::agent(opus_high()),
            "nothing sent from this face yet"
        );
        let d = default_destination(
            None,
            None,
            Some(Destination::GitHub),
            Some(opus_high()),
            sonnet_medium(),
            false,
            &agent,
        );
        assert_eq!(
            d,
            Destination::agent(opus_high()),
            "no anchor: an agent, whatever was last"
        );
        let d = default_destination(None, None, None, None, sonnet_medium(), false, &agent);
        assert_eq!(d, Destination::agent(sonnet_medium()));
    }

    #[test]
    fn the_drafts_are_listed_with_their_threads_root_on_github_and_the_anchors_head() {
        use perch_core::{Author, Side, ThreadOrigin};
        // A draft replying under one of GitHub's, and a new thread of one.
        let mut reply = github_thread(31, 3, Side::Right, "2026-09-18T10:00:00Z", 0);
        let mut draft = reply.messages[0].clone();
        draft.id = "d1".into();
        draft.author = Author::User;
        draft.remote_id = None;
        draft.body = "I will fix it".into();
        reply.messages.push(draft);
        let mut fresh = anchored("t2", 5, 6, "2026-09-18T10:01:00Z", false);
        fresh.origin = ThreadOrigin::Remote;
        fresh.messages[0].origin = ThreadOrigin::Remote;
        fresh.messages[0].body = "and this".into();
        let mine = anchored("t3", 7, 7, "2026-09-18T10:02:00Z", false);

        let state = ReviewState::new();
        state
            .comment_threads
            .set(Arc::new(vec![reply, fresh, mine]));
        let drafts = state.drafts();
        assert_eq!(drafts.len(), 2);
        assert_eq!(drafts[0].thread_id, "gh-31");
        assert_eq!(drafts[0].message_id, "d1");
        assert_eq!(
            drafts[0].in_reply_to,
            Some(perch_core::RemoteId::new("gh:rc:31"))
        );
        assert_eq!(drafts[0].commit_sha, "h");
        assert_eq!(drafts[0].body, "I will fix it");
        assert_eq!(drafts[1].thread_id, "t2");
        assert_eq!(
            drafts[1].in_reply_to, None,
            "a new thread has no root there yet"
        );
        assert_eq!(
            drafts[1].anchor.as_ref().map(|a| (a.start_line, a.line)),
            Some((5, 6))
        );
        assert!(drafts[0].reply);
        assert!(!drafts[1].reply);
    }

    #[test]
    fn a_second_draft_in_a_thread_not_yet_on_github_is_a_reply() {
        use perch_core::ThreadOrigin;
        let mut fresh = anchored("t2", 5, 6, "2026-09-18T10:01:00Z", false);
        fresh.origin = ThreadOrigin::Remote;
        fresh.messages[0].origin = ThreadOrigin::Remote;
        let mut second = fresh.messages[0].clone();
        second.id = "d2".into();
        fresh.messages.push(second);

        let drafts = drafts_of(&[fresh]);
        assert_eq!(drafts.len(), 2);
        assert!(!drafts[0].reply, "the first opens the thread");
        assert!(drafts[1].reply, "the second posts under it");
        assert_eq!(drafts_summary(&drafts), "1 reply, 1 comment");
    }

    fn a_draft(id: &str, in_reply_to: Option<u64>) -> Draft {
        Draft {
            thread_id: format!("t-{id}"),
            message_id: id.into(),
            anchor: None,
            in_reply_to: in_reply_to.map(|n| perch_core::RemoteId::new(format!("gh:rc:{n}"))),
            reply: in_reply_to.is_some(),
            body: "x".into(),
            commit_sha: "h".into(),
        }
    }

    #[test]
    fn the_drafts_are_summed_up_as_replies_and_comments() {
        assert_eq!(drafts_summary(&[]), "");
        assert_eq!(drafts_summary(&[a_draft("a", None)]), "1 comment");
        assert_eq!(
            drafts_summary(&[a_draft("a", None), a_draft("b", None), a_draft("c", None)]),
            "3 comments"
        );
        assert_eq!(
            drafts_summary(&[
                a_draft("a", Some(1)),
                a_draft("b", None),
                a_draft("c", None)
            ]),
            "1 reply, 2 comments"
        );
        assert_eq!(
            drafts_summary(&[a_draft("a", Some(1)), a_draft("b", Some(2))]),
            "2 replies"
        );
    }

    #[test]
    fn the_outcome_says_what_did_not_post_and_nothing_when_all_did() {
        assert_eq!(submit_review_outcome(true, 3, &[], &[], &[], &[]), None);
        assert_eq!(submit_review_outcome(false, 1, &[], &[], &[], &[]), None);
        let kept = [
            a_draft("r1", Some(31)),
            a_draft("c1", None),
            a_draft("c2", None),
        ];
        assert_eq!(
            submit_review_outcome(
                true,
                2,
                &["c1".into()],
                &[("r1".into(), "GitHub returned 422: nope.".into())],
                &[],
                &kept,
            )
            .as_deref(),
            Some(
                "Posted the review and 2 comments. 1 reply did not post: GitHub returned 422: nope. \
                 1 comment could not be matched to the posted review and is still a draft."
            )
        );
        assert_eq!(
            submit_review_outcome(true, 0, &["c1".into(), "c2".into()], &[], &[], &kept).as_deref(),
            Some(
                "Posted the review. 2 comments could not be matched to the posted review and \
                 are still drafts."
            )
        );
        // No review went: a reply on its own that did not post, or one
        // that did beside one that did not.
        assert_eq!(
            submit_review_outcome(
                false,
                0,
                &[],
                &[("r1".into(), "offline".into())],
                &[],
                &kept
            )
            .as_deref(),
            Some("1 reply did not post: offline.")
        );
        assert_eq!(
            submit_review_outcome(
                false,
                1,
                &[],
                &[("r1".into(), "offline".into())],
                &[],
                &kept
            )
            .as_deref(),
            Some("Posted 1 comment. 1 reply did not post: offline.")
        );
        assert_eq!(
            submit_review_outcome(
                true,
                1,
                &[],
                &[
                    ("r1".into(), "offline".into()),
                    ("c1".into(), "offline".into()),
                    ("c2".into(), "offline".into()),
                ],
                &[],
                &kept,
            )
            .as_deref(),
            Some("Posted the review and 1 comment. 1 reply and 2 comments did not post: offline.")
        );
    }

    /// The drafts kept out of the review, on files the pull request does
    /// not change, are named by their lines, the first three, since each
    /// has to be moved or dropped; one the form no longer has is counted
    /// instead.
    #[test]
    fn the_outcome_names_the_drafts_kept_off_the_diff() {
        let on = |id: &str, start_line: u32, line: u32| Draft {
            anchor: Some(perch_core::Anchor {
                path: format!("src/{id}.rs"),
                start_line,
                line,
                side: perch_core::Side::Right,
                commit_sha: "h".into(),
            }),
            ..a_draft(id, None)
        };
        let kept = [
            on("a", 9, 9),
            on("b", 3, 5),
            on("c", 1, 1),
            on("d", 7, 7),
            a_draft("r1", Some(31)),
        ];
        assert_eq!(
            submit_review_outcome(true, 1, &[], &[], &["a".into()], &kept).as_deref(),
            Some(
                "Posted the review and 1 comment. The forge accepts inline comments only on changed files, so src/a.rs:9 is still a draft."
            )
        );
        assert_eq!(
            submit_review_outcome(true, 0, &[], &[], &["a".into(), "b".into()], &kept).as_deref(),
            Some(
                "Posted the review. The forge accepts inline comments only on changed files, so src/a.rs:9 and src/b.rs:3\u{2013}5 are still drafts."
            )
        );
        // No review went, and a reply under one of them could not follow it.
        let four = ["a".into(), "b".into(), "c".into(), "d".into()];
        let orphaned = [(
            "r1".into(),
            "the comment that opens its thread did not post".into(),
        )];
        assert_eq!(
            submit_review_outcome(false, 0, &[], &orphaned, &four, &kept).as_deref(),
            Some(
                "The forge accepts inline comments only on changed files, so \
                 src/a.rs:9, src/b.rs:3\u{2013}5, src/c.rs:1 and 1 more are still drafts. 1 reply \
                 did not post: the comment that opens its thread did not post."
            )
        );
        assert_eq!(
            submit_review_outcome(false, 0, &[], &[], &["gone".into()], &kept).as_deref(),
            Some(
                "The forge accepts inline comments only on changed files, so \
                 1 comment is still a draft."
            )
        );
    }

    #[test]
    fn forget_suggestion_commit_after_scope_disposal_does_nothing() {
        let scope = floem::reactive::Scope::new();
        let state = scope.enter(|| {
            let state = ReviewState::new();
            state.start_suggestion_commit(7);
            state
        });
        state.forget_suggestion_commit(7);
        assert!(state.suggestion_commits.with_untracked(|c| c.is_empty()));
        state.start_suggestion_commit(7);
        scope.dispose();
        state.forget_suggestion_commit(7);
    }

    #[test]
    fn still_opening_is_false_after_scope_disposal() {
        let scope = floem::reactive::Scope::new();
        let (state, epoch) = scope.enter(|| {
            let state = ReviewState::new();
            state.open_tab("src/lib.rs");
            (state, state.editor_epoch.get_untracked())
        });
        assert!(state.still_opening("src/lib.rs", epoch));
        scope.dispose();
        assert!(!state.still_opening("src/lib.rs", epoch));
    }

    #[test]
    fn claim_opening_retry_runs_once_per_path_and_epoch() {
        let scope = floem::reactive::Scope::new();
        let (state, epoch) = scope.enter(|| {
            let state = ReviewState::new();
            state.open_tab("src/config.rs");
            (state, state.editor_epoch.get_untracked())
        });
        assert!(state.claim_opening_retry("src/config.rs", epoch));
        assert!(
            !state.claim_opening_retry("src/config.rs", epoch),
            "rebuilding the view at the same epoch must not start a second timer"
        );
        // Opening another tab bumps the epoch and allows claiming that tab.
        state.open_tab("src/other.rs");
        let other_epoch = state.editor_epoch.get_untracked();
        assert!(!state.claim_opening_retry("src/config.rs", epoch));
        assert!(state.claim_opening_retry("src/other.rs", other_epoch));
        // Failed loads are never claimed.
        state.open_tab("src/fail.rs");
        let fail_epoch = state.editor_epoch.get_untracked();
        state.fail_load("src/fail.rs");
        assert!(!state.claim_opening_retry("src/fail.rs", fail_epoch));
        scope.dispose();
        assert!(!state.claim_opening_retry("src/other.rs", other_epoch));
    }

    #[test]
    fn kept_pages_retain_all_files_for_recent_reviews_and_trim_older_ones() {
        let state = ReviewState::new();
        let make_file = |path: &str| {
            Arc::new(crate::backend::build_loaded_file(
                path.into(),
                "fn main() {}\n".into(),
                "fn main() {}\n".into(),
                Some(ChangeStatus::Modified),
                false,
                Scope::Branch,
                String::new(),
            ))
        };
        let repo: perch_core::RepoKey = "github.com/acme/perch".parse().unwrap();
        let now: jiff::Timestamp = "2026-09-18T10:00:00Z".parse().unwrap();
        let load_review = |id: &str| {
            let mut item = perch_core::Item::new(&repo, now);
            item.id = id.into();
            state.item.set(Some(Arc::new(item)));
            state.phase.set(Phase::Ready);
            state.ready.set(true);
            state.files_pending.set(None);
            state.historical_review.set(None);
            state.tabs.set(Vec::new());
            state.open_tab("open.rs");
            state.comment_threads.set(Arc::new(vec![anchored(
                "c1",
                1,
                1,
                "2026-09-18T10:00:00Z",
                false,
            )]));
            state.files.set(HashMap::from([
                ("open.rs".into(), make_file("open.rs")),
                ("src/x.rs".into(), make_file("src/x.rs")),
                ("closed.rs".into(), make_file("closed.rs")),
            ]));
        };

        // Push 3 kept pages: all 3 should keep every loaded file (including closed.rs).
        for id in ["p0", "p1", "p2"] {
            load_review(id);
            state.keep_page();
        }
        state.pages.with_untracked(|pages| {
            assert_eq!(pages.len(), 3);
            for (id, page) in pages {
                assert!(
                    page.files.contains_key("closed.rs"),
                    "recent kept page {id} should keep closed files"
                );
            }
        });

        // Pushing p3 and p4 ages p0 and p1 past FULL_KEPT_PAGES (= 3): they
        // drop closed.rs while keeping open.rs and comment-anchored src/x.rs,
        // and subsequent pushes must not wipe already-trimmed essential files.
        for id in ["p3", "p4"] {
            load_review(id);
            state.keep_page();
        }
        state.pages.with_untracked(|pages| {
            assert_eq!(pages.len(), 5);
            for (id, page) in &pages[..2] {
                assert!(
                    !page.files.contains_key("closed.rs"),
                    "older kept page {id} should trim closed non-commented files"
                );
                assert!(
                    page.files.contains_key("open.rs"),
                    "older kept page {id} must keep open tab"
                );
                assert!(
                    page.files.contains_key("src/x.rs"),
                    "older kept page {id} must keep comment-anchored file"
                );
            }
            for (id, page) in &pages[2..] {
                assert!(
                    page.files.contains_key("closed.rs"),
                    "recent kept page {id} should retain all loaded files"
                );
            }
        });
    }
}
