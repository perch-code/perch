//! The sidebar's tabs and their lists: filtering and sorting items. Pure
//! functions over the declared repositories and the items the cache holds.
//!
//! Everything here runs in memory. Changing a setting never refetches, and
//! the sidebar is paintable from the cache alone.
//!
//! Every tab has one filter menu of the same shape: View, then what the
//! list is narrowed to (Repository, State), then Sort By, then
//! what is shown and done. A section is left out only where it cannot
//! apply.

use std::collections::HashSet;

use jiff::Timestamp;
use perch_core::{AccountIdentity, RepoKey};
use perch_core::{DeclaredRepo, Item, ItemKind, ItemSubject, SearchHit};

/// What an item's shape makes it. Not stored anywhere: derived from which
/// parts the item has, as the spec asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    PullRequest,
    Issue,
    Branch,
}

impl RowKind {
    pub fn of(item: &Item) -> Self {
        match &item.subject {
            Some(ItemSubject::PullRequest(_)) => RowKind::PullRequest,
            Some(ItemSubject::Issue(_)) => RowKind::Issue,
            None => RowKind::Branch,
        }
    }

    /// The letter `perch --items` prints where the window draws a glyph.
    pub fn letter(self) -> char {
        match self {
            RowKind::PullRequest => 'P',
            RowKind::Issue => 'I',
            RowKind::Branch => 'B',
        }
    }
}

/// The three tabs at the top of the sidebar, one source each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarTab {
    /// GitHub's notifications.
    #[default]
    Inbox,
    /// Perch's local items: the worktrees on disk, or what was opened
    /// lately.
    Worktrees,
    /// GitHub's searches.
    Browse,
}

impl SidebarTab {
    pub const ALL: [SidebarTab; 3] = [SidebarTab::Inbox, SidebarTab::Worktrees, SidebarTab::Browse];

    pub fn label(self) -> &'static str {
        match self {
            SidebarTab::Inbox => "Inbox",
            SidebarTab::Worktrees => "Worktrees",
            SidebarTab::Browse => "Browse",
        }
    }

    fn key(self) -> &'static str {
        match self {
            SidebarTab::Inbox => "inbox",
            SidebarTab::Worktrees => "worktrees",
            SidebarTab::Browse => "browse",
        }
    }

    fn from_key(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.key() == s)
    }
}

impl std::fmt::Display for SidebarTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Inbox's View: the inbox, or the threads put out of it, to move back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InboxView {
    #[default]
    Inbox,
    Snoozed,
    Done,
}

impl InboxView {
    pub const ALL: [InboxView; 3] = [InboxView::Inbox, InboxView::Snoozed, InboxView::Done];

    pub fn label(self) -> &'static str {
        match self {
            InboxView::Inbox => "Inbox",
            InboxView::Snoozed => "Snoozed",
            InboxView::Done => "Done",
        }
    }

    fn key(self) -> &'static str {
        match self {
            InboxView::Inbox => "inbox",
            InboxView::Snoozed => "snoozed",
            InboxView::Done => "done",
        }
    }

    fn from_key(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.key() == s)
    }

    /// Whether the view lists threads put out of the inbox, Done or
    /// snoozed, rather than the inbox itself.
    pub fn is_put_away(self) -> bool {
        matches!(self, InboxView::Done | InboxView::Snoozed)
    }
}

impl std::fmt::Display for InboxView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Worktrees' View: the worktrees on disk, or everything opened lately,
/// worktree or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorktreeView {
    #[default]
    Worktrees,
    Recent,
}

impl WorktreeView {
    pub const ALL: [WorktreeView; 2] = [WorktreeView::Worktrees, WorktreeView::Recent];

    pub fn label(self) -> &'static str {
        match self {
            WorktreeView::Worktrees => "Worktrees",
            WorktreeView::Recent => "Recent",
        }
    }

    fn key(self) -> &'static str {
        match self {
            WorktreeView::Worktrees => "worktrees",
            WorktreeView::Recent => "recent",
        }
    }

    fn from_key(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.key() == s)
    }
}

impl std::fmt::Display for WorktreeView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Browse's View: one of GitHub's searches. Inbox's View offers the
/// same, under its lists, from the reasons GitHub gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BrowseView {
    ReviewRequested,
    Yours,
    Assigned,
    Mentioned,
    /// Everything in the declared repositories, or in the one Repository
    /// picks.
    #[default]
    All,
}

impl BrowseView {
    pub const ALL: [BrowseView; 5] = [
        BrowseView::ReviewRequested,
        BrowseView::Yours,
        BrowseView::Assigned,
        BrowseView::Mentioned,
        BrowseView::All,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BrowseView::ReviewRequested => "Review requested",
            BrowseView::Yours => "Yours",
            BrowseView::Assigned => "Assigned",
            BrowseView::Mentioned => "Mentioned",
            BrowseView::All => "All",
        }
    }

    /// The search the view runs, leaving out archived repositories.
    /// `repository` narrows it to one; without it, All searches every
    /// repository in `github_repositories`. The sort is left out at
    /// GitHub's default, most recently updated first, so the search reads
    /// as it always has.
    ///
    /// `None` when there is nothing to search: a repository that is not
    /// on a remote forge, or All with no declared repositories.
    pub fn query(
        self,
        repository: Option<&RepoKey>,
        github_repositories: &[RepoKey],
        state: StateFilter,
        order: Order,
    ) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        match self {
            BrowseView::ReviewRequested => parts.push("is:pr review-requested:@me".into()),
            BrowseView::Yours => parts.push("author:@me".into()),
            BrowseView::Assigned => parts.push("assignee:@me".into()),
            BrowseView::Mentioned => parts.push("mentions:@me".into()),
            BrowseView::All => {}
        }
        match repository {
            Some(key) => {
                if key.is_local() {
                    return None;
                }
                parts.push(format!("repo:{}", key.display_name()));
            }
            None if self == BrowseView::All => {
                if github_repositories.is_empty() {
                    return None;
                }
                parts.extend(
                    github_repositories
                        .iter()
                        .map(|repo| format!("repo:{}", repo.display_name())),
                );
            }
            None => {}
        }
        match state {
            StateFilter::Any => {}
            StateFilter::Open => parts.push("is:open".into()),
            StateFilter::Closed => parts.push("is:closed".into()),
        }
        parts.push("archived:false".into());
        if order != Order::BROWSE {
            parts.push(format!(
                "sort:{}-{}",
                order.sort.search_key(),
                order.direction.search_key()
            ));
        }
        Some(parts.join(" "))
    }

    fn key(self) -> &'static str {
        match self {
            BrowseView::ReviewRequested => "review_requested",
            BrowseView::Yours => "yours",
            BrowseView::Assigned => "assigned",
            BrowseView::Mentioned => "mentioned",
            BrowseView::All => "all",
        }
    }

    fn from_key(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.key() == s)
    }
}

impl std::fmt::Display for BrowseView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// State: a pull request's or an issue's, whatever the row is. Merged,
/// closed and not planned are all Merged or Closed. A row with no state
/// to go by, a branch, a release, or a thread not yet looked at, counts as
/// Open, so nothing goes missing for want of a look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateFilter {
    Any,
    Open,
    Closed,
}

impl StateFilter {
    pub const ALL: [StateFilter; 3] = [StateFilter::Any, StateFilter::Open, StateFilter::Closed];

    pub fn label(self) -> &'static str {
        match self {
            StateFilter::Any => "Any",
            StateFilter::Open => "Open",
            StateFilter::Closed => "Merged or Closed",
        }
    }

    /// Whether a row that is `closed` or not passes.
    pub fn admits(self, closed: bool) -> bool {
        match self {
            StateFilter::Any => true,
            StateFilter::Open => !closed,
            StateFilter::Closed => closed,
        }
    }

    fn key(self) -> &'static str {
        match self {
            StateFilter::Any => "any",
            StateFilter::Open => "open",
            StateFilter::Closed => "closed",
        }
    }

    fn from_key(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.key() == s)
    }
}

impl std::fmt::Display for StateFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ItemSort {
    #[default]
    LastActivity,
    LastOpened,
    Created,
}

impl ItemSort {
    pub const ALL: [ItemSort; 3] = [
        ItemSort::LastActivity,
        ItemSort::LastOpened,
        ItemSort::Created,
    ];
    /// What GitHub's search can order by. Last opened is Perch's own.
    pub const BROWSE: [ItemSort; 2] = [ItemSort::LastActivity, ItemSort::Created];

    pub fn label(self) -> &'static str {
        match self {
            ItemSort::LastActivity => "Last activity",
            ItemSort::LastOpened => "Last opened",
            ItemSort::Created => "Created",
        }
    }

    /// The time this sort orders by across all repositories.
    pub fn time(self, item: &Item) -> Timestamp {
        match self {
            ItemSort::LastActivity => item.last_activity(),
            ItemSort::LastOpened => item.last_opened_at,
            ItemSort::Created => item.created_at,
        }
    }

    /// GitHub's search's name for it. Last opened has none and searches
    /// as Last activity.
    fn search_key(self) -> &'static str {
        match self {
            ItemSort::LastActivity | ItemSort::LastOpened => "updated",
            ItemSort::Created => "created",
        }
    }

    fn key(self) -> &'static str {
        match self {
            ItemSort::LastActivity => "last_activity",
            ItemSort::LastOpened => "last_opened",
            ItemSort::Created => "created",
        }
    }

    fn from_key(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.key() == s)
    }
}

impl std::fmt::Display for ItemSort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Which end of the sort the rows start from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    #[default]
    Newest,
    Oldest,
}

impl Direction {
    pub const ALL: [Direction; 2] = [Direction::Newest, Direction::Oldest];

    pub fn label(self) -> &'static str {
        match self {
            Direction::Newest => "Newest first",
            Direction::Oldest => "Oldest first",
        }
    }

    fn search_key(self) -> &'static str {
        match self {
            Direction::Newest => "desc",
            Direction::Oldest => "asc",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Direction::Newest => "newest",
            Direction::Oldest => "oldest",
        }
    }

    fn from_key(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.key() == s)
    }
}

impl std::fmt::Display for Direction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// A list's Sort By: what it orders by, and from which end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Order {
    pub sort: ItemSort,
    pub direction: Direction,
}

impl Order {
    pub const WORKTREES: Order = Order {
        sort: ItemSort::LastActivity,
        direction: Direction::Newest,
    };
    pub const RECENT: Order = Order {
        sort: ItemSort::LastOpened,
        direction: Direction::Newest,
    };
    pub const BROWSE: Order = Order {
        sort: ItemSort::LastActivity,
        direction: Direction::Newest,
    };
}

/// Inbox's menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxFilters {
    pub view: InboxView,
    /// The threads about the reader's part in them, as Browse's View
    /// searches for it.
    pub whose: BrowseView,
    pub kind: Option<ItemKind>,
    pub unread_only: bool,
    pub state: StateFilter,
    /// GitHub's order, newest first, or turned over.
    pub direction: Direction,
}

impl Default for InboxFilters {
    fn default() -> Self {
        Self {
            view: InboxView::Inbox,
            whose: BrowseView::All,
            kind: None,
            unread_only: false,
            state: StateFilter::Any,
            direction: Direction::Newest,
        }
    }
}

/// Worktrees' menu. Each view keeps its own Sort By.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeFilters {
    pub view: WorktreeView,
    pub unread_only: bool,
    pub state: StateFilter,
    pub worktrees: Order,
    pub recent: Order,
}

impl WorktreeFilters {
    /// The Sort By of the view showing.
    pub fn order(&self) -> Order {
        match self.view {
            WorktreeView::Worktrees => self.worktrees,
            WorktreeView::Recent => self.recent,
        }
    }

    pub fn order_mut(&mut self) -> &mut Order {
        match self.view {
            WorktreeView::Worktrees => &mut self.worktrees,
            WorktreeView::Recent => &mut self.recent,
        }
    }
}

impl Default for WorktreeFilters {
    fn default() -> Self {
        Self {
            view: WorktreeView::Worktrees,
            unread_only: false,
            state: StateFilter::Any,
            worktrees: Order::WORKTREES,
            recent: Order::RECENT,
        }
    }
}

/// Browse's menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseFilters {
    pub view: BrowseView,
    pub state: StateFilter,
    pub order: Order,
}

impl Default for BrowseFilters {
    fn default() -> Self {
        Self {
            view: BrowseView::All,
            state: StateFilter::Open,
            order: Order::BROWSE,
        }
    }
}

/// Everything the tabs, their filter menus and the search box hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemFilters {
    pub tab: SidebarTab,
    /// Repository identity, shared by the three tabs; `None` includes
    /// every repository.
    pub repository: Option<RepoKey>,
    pub inbox: InboxFilters,
    pub worktrees: WorktreeFilters,
    pub browse: BrowseFilters,
    pub query: String,
}

impl Default for ItemFilters {
    fn default() -> Self {
        Self {
            tab: SidebarTab::Inbox,
            repository: None,
            inbox: InboxFilters::default(),
            worktrees: WorktreeFilters::default(),
            browse: BrowseFilters::default(),
            query: String::new(),
        }
    }
}

impl ItemFilters {
    /// The form kept in the `meta` table: `key=value;` pairs. Search is
    /// deliberately transient. Repository identities are percent-encoded
    /// so local names can contain delimiters, percent signs, or spaces.
    ///
    /// `sort` and `direction` are Worktrees', as they were when it had
    /// the only Sort By.
    pub fn to_meta(&self) -> String {
        let (inbox, worktrees, browse) = (&self.inbox, &self.worktrees, &self.browse);
        format!(
            "tab={};repository={};\
             inbox={};inbox_whose={};inbox_unread={};inbox_state={};inbox_kind={};inbox_direction={};\
             worktrees={};worktrees_unread={};worktrees_state={};sort={};direction={};\
             recent_sort={};recent_direction={};\
             browse={};browse_state={};browse_sort={};browse_direction={}",
            self.tab.key(),
            self.repository
                .as_ref()
                .map(|repo| encode_meta_value(repo.as_str()))
                .unwrap_or_default(),
            inbox.view.key(),
            inbox.whose.key(),
            u8::from(inbox.unread_only),
            inbox.state.key(),
            inbox.kind.map(ItemKind::column).unwrap_or("any"),
            inbox.direction.key(),
            worktrees.view.key(),
            u8::from(worktrees.unread_only),
            worktrees.state.key(),
            worktrees.worktrees.sort.key(),
            worktrees.worktrees.direction.key(),
            worktrees.recent.sort.key(),
            worktrees.recent.direction.key(),
            browse.view.key(),
            browse.state.key(),
            browse.order.sort.key(),
            browse.order.direction.key(),
        )
    }

    /// Missing keys keep their defaults. Older forms map onto the menus
    /// as they are now:
    ///
    /// - the old scopes onto the tabs: All is Worktrees, Notifications is
    ///   Inbox, and Authored is Browse › Yours;
    /// - Show's `inbox=all` and `inbox=unread` onto the Inbox view, the
    ///   second with Unread Only;
    /// - `browse=recent` onto Worktrees › Recent while Browse was the tab.
    ///   It was Browse's default, written whether or not anyone chose it,
    ///   so otherwise Worktrees keeps its own view;
    /// - `browse=repository` onto Browse › All, narrowed to the repository
    ///   it listed while Browse is the tab;
    /// - Open · Closed's `closed` onto Browse's State.
    ///
    /// Settings that have gone are validated and ignored.
    pub fn parse(s: &str) -> Result<Self, String> {
        let mut out = Self::default();
        let mut browse_recent = false;
        let mut browse_repository_view = false;
        let mut browse_repository = None;
        for pair in s.split(';').map(str::trim).filter(|p| !p.is_empty()) {
            let (key, value) = pair
                .split_once('=')
                .ok_or_else(|| format!("expected key=value, got {pair:?}"))?;
            let (key, value) = (key.trim(), value.trim());
            let bad = || format!("bad value for {key}: {value:?}");
            let repository = |value: &str| -> Result<Option<RepoKey>, String> {
                if value.is_empty() {
                    Ok(None)
                } else {
                    let raw = decode_meta_value(value).ok_or_else(bad)?;
                    Ok(raw.parse::<RepoKey>().ok())
                }
            };
            let flag = || parse_flag(value).ok_or_else(bad);
            let state = || StateFilter::from_key(value).ok_or_else(bad);
            let sort = || ItemSort::from_key(value).ok_or_else(bad);
            let direction = || Direction::from_key(value).ok_or_else(bad);
            match key {
                "tab" => out.tab = SidebarTab::from_key(value).ok_or_else(bad)?,
                "scope" => match value {
                    "all" => out.tab = SidebarTab::Worktrees,
                    "notifications" => out.tab = SidebarTab::Inbox,
                    "authored" => {
                        out.tab = SidebarTab::Browse;
                        out.browse.view = BrowseView::Yours;
                    }
                    _ => return Err(bad()),
                },
                "repository" => out.repository = repository(value)?,
                "status" if matches!(value, "active" | "closed" | "archived" | "all") => {}
                "status" => return Err(bad()),
                "kinds" => {
                    let known = value
                        .split(',')
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .all(|p| matches!(p, "pr" | "issue" | "branch"));
                    if !known {
                        return Err(bad());
                    }
                }
                "group" if matches!(value, "repo" | "owner" | "date") => {}
                "group" => return Err(bad()),
                "show_empty" | "saved" | "show_pr_status" => {
                    flag()?;
                }
                "inbox" => match value {
                    "all" => out.inbox.view = InboxView::Inbox,
                    "unread" => {
                        out.inbox.view = InboxView::Inbox;
                        out.inbox.unread_only = true;
                    }
                    _ => out.inbox.view = InboxView::from_key(value).ok_or_else(bad)?,
                },
                "inbox_whose" => out.inbox.whose = BrowseView::from_key(value).ok_or_else(bad)?,
                // Before Done, Show was only ever Unread or All.
                "unread" | "inbox_unread" => out.inbox.unread_only = flag()?,
                "inbox_kind" => {
                    out.inbox.kind = match value {
                        "any" => None,
                        "pr" => Some(ItemKind::PullRequest),
                        "issue" => Some(ItemKind::Issue),
                        _ => return Err(bad()),
                    }
                }
                "inbox_state" => out.inbox.state = state()?,
                "inbox_direction" => out.inbox.direction = direction()?,
                "worktrees" => {
                    out.worktrees.view = WorktreeView::from_key(value).ok_or_else(bad)?
                }
                "worktrees_unread" => out.worktrees.unread_only = flag()?,
                "worktrees_state" => out.worktrees.state = state()?,
                "sort" => out.worktrees.worktrees.sort = sort()?,
                "direction" => out.worktrees.worktrees.direction = direction()?,
                "recent_sort" => out.worktrees.recent.sort = sort()?,
                "recent_direction" => out.worktrees.recent.direction = direction()?,
                "browse" => match value {
                    "recent" => browse_recent = true,
                    "repository" => browse_repository_view = true,
                    _ => out.browse.view = BrowseView::from_key(value).ok_or_else(bad)?,
                },
                "browse_repository" => browse_repository = repository(value)?,
                "closed" => {
                    out.browse.state = if flag()? {
                        StateFilter::Closed
                    } else {
                        StateFilter::Open
                    }
                }
                "browse_state" => out.browse.state = state()?,
                "browse_sort" => {
                    out.browse.order.sort = sort()
                        .ok()
                        .filter(|sort| ItemSort::BROWSE.contains(sort))
                        .ok_or_else(bad)?
                }
                "browse_direction" => out.browse.order.direction = direction()?,
                "query" => out.query = value.to_string(),
                _ => return Err(format!("unknown key {key:?}")),
            }
        }
        if browse_recent && out.tab == SidebarTab::Browse {
            out.worktrees.view = WorktreeView::Recent;
            out.tab = SidebarTab::Worktrees;
        }
        if browse_repository_view {
            out.browse.view = BrowseView::All;
            if out.tab == SidebarTab::Browse && browse_repository.is_some() {
                out.repository = browse_repository;
            }
        }
        Ok(out)
    }

    /// The search Browse is showing, given the repositories on GitHub
    /// that All searches without one picked.
    pub fn browse_query(&self, github_repositories: &[RepoKey]) -> Option<String> {
        if self.tab != SidebarTab::Browse {
            return None;
        }
        let browse = &self.browse;
        browse.view.query(
            self.repository.as_ref(),
            github_repositories,
            browse.state,
            browse.order,
        )
    }

    /// The repository on GitHub Browse is narrowed to, while it is the
    /// tab.
    pub fn browse_repository(&self) -> Option<&RepoKey> {
        (self.tab == SidebarTab::Browse)
            .then_some(self.repository.as_ref())
            .flatten()
            .filter(|repo| !repo.is_local())
    }

    /// Whether the tab's menu is anywhere but its defaults, which lights
    /// the filter button.
    pub fn narrowed(&self) -> bool {
        let d = Self::default();
        self.repository.is_some()
            || match self.tab {
                SidebarTab::Inbox => self.inbox != d.inbox,
                SidebarTab::Worktrees => {
                    let w = &self.worktrees;
                    let order = match w.view {
                        WorktreeView::Worktrees => Order::WORKTREES,
                        WorktreeView::Recent => Order::RECENT,
                    };
                    w.view != d.worktrees.view
                        || w.unread_only != d.worktrees.unread_only
                        || w.state != d.worktrees.state
                        || w.order() != order
                }
                SidebarTab::Browse => self.browse != d.browse,
            }
    }

    /// The name of the list the tab shows, for the search box to say what
    /// it searches.
    pub fn view_label(&self) -> &'static str {
        match self.tab {
            SidebarTab::Inbox => self.inbox.view.label(),
            SidebarTab::Worktrees => self.worktrees.view.label(),
            SidebarTab::Browse => self.browse.view.label(),
        }
    }
}

/// Each whitespace-separated term must be a case-insensitive substring
/// of at least one searchable field, in any order.
pub(crate) struct SearchTerms(Vec<String>);

impl SearchTerms {
    pub(crate) fn new(query: &str) -> Self {
        Self::from_words(query.split_whitespace())
    }

    pub(crate) fn from_words<'a>(words: impl IntoIterator<Item = &'a str>) -> Self {
        Self(
            words
                .into_iter()
                .filter(|word| !word.is_empty())
                .map(str::to_lowercase)
                .collect(),
        )
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn matches(&self, fields: &[&str]) -> bool {
        match self.0.as_slice() {
            [] => true,
            [term] => fields
                .iter()
                .any(|field| !field.is_empty() && field.to_lowercase().contains(term)),
            terms => {
                let fields: Vec<_> = fields
                    .iter()
                    .filter(|field| !field.is_empty())
                    .map(|field| field.to_lowercase())
                    .collect();
                terms
                    .iter()
                    .all(|term| fields.iter().any(|field| field.contains(term)))
            }
        }
    }

    /// Search both names of a renamed item, its forge-specific reference (`#57`
    /// or `!57`), its branch and repository, and the Inbox activity chip if supplied.
    pub(crate) fn matches_item(
        &self,
        item: &Item,
        forge: Option<perch_core::ForgeKind>,
        extra: Option<&str>,
    ) -> bool {
        if self.is_empty() {
            return true;
        }
        let number = item
            .subject
            .as_ref()
            .map(|s| s.kind().reference(forge, s.number()))
            .unwrap_or_default();
        self.matches(&[
            item.title(),
            item.given_title(),
            &number,
            item.branch().unwrap_or(""),
            item.repo.as_str(),
            extra.unwrap_or(""),
        ])
    }
}

fn encode_meta_value(value: &str) -> String {
    value.bytes().fold(String::new(), |mut out, byte| {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.') {
            out.push(char::from(byte));
        } else {
            use std::fmt::Write;
            write!(out, "%{byte:02X}").expect("writing to a String cannot fail");
        }
        out
    })
}

fn decode_meta_value(value: &str) -> Option<String> {
    let mut bytes = value.bytes();
    let mut out = Vec::new();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            out.push((high * 16 + low) as u8);
        } else {
            out.push(byte);
        }
    }
    String::from_utf8(out).ok()
}

fn parse_flag(s: &str) -> Option<bool> {
    match s {
        "1" | "true" | "on" => Some(true),
        "0" | "false" | "off" => Some(false),
        _ => None,
    }
}

/// Whether the item is a worktree on disk, and so a row of Worktrees.
pub fn in_worktrees(item: &Item) -> bool {
    !item.is_archived() && item.checkout.as_ref().is_some_and(|c| c.on_disk)
}

/// Whether the item passes Worktrees' narrowing: the repository, State,
/// Unread Only and the search. `unread` says whether the inbox has an
/// unread notification about it, as its row's dot does.
fn narrowed_to(
    item: &Item,
    repo: Option<&RepoKey>,
    filters: &ItemFilters,
    unread: &dyn Fn(&Item) -> bool,
    terms: &SearchTerms,
    forge_for: &dyn Fn(&RepoKey) -> Option<perch_core::ForgeKind>,
) -> bool {
    let w = &filters.worktrees;
    repo.is_none_or(|repo| *repo == item.repo)
        && w.state.admits(item.is_closed())
        && (!w.unread_only || unread(item))
        && terms.matches_item(item, forge_for(item.subject_repo()), None)
}

/// Worktrees › Worktrees: every worktree on disk under the menu and the
/// search, most recently pinned first and then by the sort.
pub fn worktree_items(
    items: &[Item],
    filters: &ItemFilters,
    unread: &dyn Fn(&Item) -> bool,
    forge_for: &dyn Fn(&RepoKey) -> Option<perch_core::ForgeKind>,
) -> Vec<Item> {
    let repo = filters.repository.as_ref();
    let terms = SearchTerms::new(&filters.query);
    let rows: Vec<&Item> = items
        .iter()
        .filter(|item| {
            in_worktrees(item) && narrowed_to(item, repo, filters, unread, &terms, forge_for)
        })
        .collect();
    let (mut pinned, mut rest): (Vec<&Item>, Vec<&Item>) =
        rows.into_iter().partition(|item| item.is_pinned());
    sort_pins(&mut pinned);
    sort_items(&mut rest, filters.worktrees.worktrees);
    pinned.into_iter().chain(rest).cloned().collect()
}

/// How many unpinned rows Recent shows.
pub const RECENT_LIMIT: usize = 50;

/// Whether the reader has opened the item. A pull request, an issue or
/// a worktree Perch made was opened, or made, by the reader. One the root
/// scan found is a checkout of the reader's own that Perch only noticed,
/// until it is opened, which moves `last_opened_at` past when it was
/// found.
pub(crate) fn opened(item: &Item) -> bool {
    item.checkout.as_ref().is_none_or(|c| c.owned) || item.last_opened_at > item.created_at
}

/// Worktrees › Recent: everything pinned or opened, worktree or not, pinned first,
/// then the `RECENT_LIMIT` most recently opened in the view's sort. The
/// menu and the search narrow what is shown; an older row is found by
/// opening it again, which brings it back.
pub fn recent_items(
    items: &[Item],
    filters: &ItemFilters,
    unread: &dyn Fn(&Item) -> bool,
    forge_for: &dyn Fn(&RepoKey) -> Option<perch_core::ForgeKind>,
) -> Vec<Item> {
    let repo = filters.repository.as_ref();
    let terms = SearchTerms::new(&filters.query);
    let (mut pinned, mut rest): (Vec<&Item>, Vec<&Item>) = items
        .iter()
        .filter(|item| item.is_pinned() || opened(item))
        .partition(|item| item.is_pinned());
    sort_pins(&mut pinned);
    let recent_cmp = |a: &&Item, b: &&Item| {
        b.last_opened_at
            .cmp(&a.last_opened_at)
            .then_with(|| a.id.cmp(&b.id))
    };
    if rest.len() > RECENT_LIMIT {
        rest.select_nth_unstable_by(RECENT_LIMIT, recent_cmp);
        rest.truncate(RECENT_LIMIT);
    }
    rest.sort_by(recent_cmp);
    sort_items(&mut rest, filters.worktrees.recent);
    pinned
        .into_iter()
        .chain(rest)
        .filter(|item| narrowed_to(item, repo, filters, unread, &terms, forge_for))
        .cloned()
        .collect()
}

/// The local items the tab in `filters` lists: Worktrees' view, or none,
/// for Inbox and Browse.
pub fn local_items(
    items: &[Item],
    filters: &ItemFilters,
    unread: &dyn Fn(&Item) -> bool,
    forge_for: &dyn Fn(&RepoKey) -> Option<perch_core::ForgeKind>,
) -> Vec<Item> {
    match (filters.tab, filters.worktrees.view) {
        (SidebarTab::Worktrees, WorktreeView::Worktrees) => {
            worktree_items(items, filters, unread, forge_for)
        }
        (SidebarTab::Worktrees, WorktreeView::Recent) => {
            recent_items(items, filters, unread, forge_for)
        }
        _ => Vec::new(),
    }
}

/// A GitHub view's results under the search box, over the title, the
/// number and the repository, in GitHub's order.
pub fn search_hits(
    hits: &[SearchHit],
    query: &str,
    forge_for: impl Fn(&RepoKey) -> Option<perch_core::ForgeKind>,
) -> Vec<SearchHit> {
    let terms = SearchTerms::new(query);
    if terms.is_empty() {
        return hits.to_vec();
    }
    hits.iter()
        .filter(|hit| {
            let reference = hit.kind.reference(forge_for(&hit.repo), hit.number);
            terms.matches(&[&hit.title, &reference, hit.repo.as_str()])
        })
        .cloned()
        .collect()
}

/// Whether a Work run may be sent on an item: a worktree of the reader's
/// own, or a pull request the reader opened, with its checkout on disk.
/// Someone else's pull request, an issue, and anything archived are
/// Ask-only: their text and code are other people's.
pub fn work_allowed(item: &Item, viewer: Option<&AccountIdentity>) -> bool {
    if item.is_archived() {
        return false;
    }
    if !item.checkout.as_ref().is_some_and(|c| c.on_disk) {
        return false;
    }
    match &item.subject {
        None => true,
        Some(ItemSubject::PullRequest(pr)) => viewer.is_some_and(|reader| {
            reader.matches_author(&pr.author_login, pr.author_account.as_deref())
        }),
        Some(ItemSubject::Issue(_)) => false,
    }
}

/// Whether the reader may push to the item's pull request from its
/// checkout: their own pull request, where Work is allowed, or anyone's
/// whose branch GitHub says, in `overview`, they may push to. That is a
/// committer's, as GitHub's own Resolve conflicts lets them, and on a fork
/// only when its author let maintainers edit it.
pub fn may_push_pull(
    item: &Item,
    viewer: Option<&AccountIdentity>,
    overview: Option<&perch_core::PullRequestOverview>,
) -> bool {
    if item.pull_request().is_none_or(|pr| pr.head_sha.is_empty()) {
        return false;
    }
    work_allowed(item, viewer)
        || (!item.is_archived()
            && item.checkout.as_ref().is_some_and(|c| c.on_disk)
            && overview.is_some_and(perch_core::PullRequestOverview::viewer_can_push_head))
}

/// Whether rust-analyzer or jdtls, which run a checkout's own code as they
/// load it, may start on `item` without asking.
///
/// `[repo.lsp] trust` decides first, and so does Always trust for the
/// server on the item's repository (`server_trusted`), each as the reader's
/// say on everything there. Then the reader's answer for the item
/// (`granted`): Trust and start, or the `false` a branch cut from
/// untrusted code starts with, which outranks the rules below, so a pull
/// request the reader opens from such a branch asks too. Else only the
/// reader's own work (`readers_own_code`) in a repository in the config
/// (local ones always are).
///
/// A branch in a root that someone else's pull request attaches to
/// (`branch_item_for`) becomes their pull request, and asks.
pub fn code_trusted(
    item: &Item,
    viewer: Option<&AccountIdentity>,
    config: &perch_core::Config,
    granted: Option<bool>,
    server_trusted: bool,
) -> bool {
    if server_trusted || config.lsp_trusted(&item.repo) {
        return true;
    }
    if let Some(granted) = granted {
        return granted;
    }
    config.is_declared(&item.repo) && readers_own_code(item, viewer)
}

/// Whether a branch cut from `source` starts out untrusted: it holds the
/// source's code, and the reader neither trusted the source (`granted`)
/// nor wrote it. Neither the config, `[repo.lsp] trust` nor Always trust
/// counts here. The cut is the reader's own branch by the rule, so without
/// its `false` a stranger's code would pass as the reader's once the
/// repository was added to the config, or once `[repo.lsp] trust` or
/// Always trust was turned off.
pub fn cut_inherits_distrust(
    source: &Item,
    viewer: Option<&AccountIdentity>,
    granted: Option<bool>,
) -> bool {
    !granted.unwrap_or_else(|| readers_own_code(source, viewer))
}

/// Whether `item` is the reader's own work, wherever it is: a branch, an
/// issue's default-branch checkout, and a pull request the reader opened
/// whose head is in its repository or the reader's own fork. One from
/// someone else's fork can be pushed to by its owner, and one with no head
/// repository (a deleted fork) is nobody's. With no viewer known, the
/// first launch until GitHub answers, no pull request is the reader's.
fn readers_own_code(item: &Item, viewer: Option<&AccountIdentity>) -> bool {
    match &item.subject {
        Some(ItemSubject::PullRequest(pr)) => {
            let Some(reader) = viewer else {
                return false;
            };
            let head_is_theirs = pr.head_repo.as_ref().is_some_and(|head| {
                *head == pr.repo
                    || (head.host() == pr.repo.host()
                        && head
                            .namespace()
                            .is_some_and(|owner| reader.owns_namespace(owner)))
            });
            item.repo.host() == pr.repo.host()
                && reader.matches_author(&pr.author_login, pr.author_account.as_deref())
                && head_is_theirs
        }
        Some(ItemSubject::Issue(_)) | None => true,
    }
}

/// Repository identities from config and the cache, including repositories
/// without visible rows. A declared spelling wins over the cache's spelling.
pub fn repository_options(declared: &[DeclaredRepo], items: &[Item]) -> Vec<RepoKey> {
    let mut seen = HashSet::new();
    let mut repositories: Vec<RepoKey> = declared
        .iter()
        .map(|repo| repo.identity.clone())
        .chain(items.iter().map(|item| item.repo.clone()))
        .filter(|repo| seen.insert(repo.clone()))
        .collect();
    repositories.sort_by_key(|repo| repo.display_name().to_lowercase());
    repositories
}

/// What Browse's Repository offers: every repository on GitHub Perch
/// knows of, from config, the cache and the inbox's threads, so a
/// reader with nothing declared still has their inbox's repositories to
/// pick. A declared spelling wins, as on Worktrees.
pub fn browse_repository_options(
    declared: &[DeclaredRepo],
    items: &[Item],
    inbox: &[RepoKey],
) -> Vec<RepoKey> {
    let mut seen = HashSet::new();
    let mut repositories: Vec<RepoKey> = declared
        .iter()
        .map(|repo| repo.identity.clone())
        .chain(items.iter().map(|item| item.repo.clone()))
        .chain(inbox.iter().cloned())
        .filter(|repo| !repo.is_local())
        .filter(|repo| seen.insert(repo.clone()))
        .collect();
    repositories.sort_by_key(|repo| repo.display_name().to_lowercase());
    repositories
}

/// The declared repositories on GitHub, in the file's order: what All
/// searches with none picked. Only these, since a search holds few.
pub fn github_repositories(declared: &[DeclaredRepo]) -> Vec<RepoKey> {
    let mut seen = HashSet::new();
    declared
        .iter()
        .map(|repo| repo.identity.clone())
        .filter(|key| !key.is_local() && seen.insert(key.clone()))
        .collect()
}

/// Most recently pinned first, ties by id.
fn sort_pins(items: &mut [&Item]) {
    items.sort_by(|a, b| b.pinned_at.cmp(&a.pinned_at).then_with(|| a.id.cmp(&b.id)));
}

/// Newest first, ties by id so the order never jitters between refreshes,
/// then the whole thing turned over for Oldest first. Reversing after the
/// sort rather than flipping the comparison keeps one ordering to reason
/// about, and the reversed tiebreak is the price.
fn sort_items(items: &mut [&Item], order: Order) {
    items.sort_by(|a, b| {
        order
            .sort
            .time(b)
            .cmp(&order.sort.time(a))
            .then_with(|| a.id.cmp(&b.id))
    });
    if order.direction == Direction::Oldest {
        items.reverse();
    }
}

/// The row's second line always includes the repository: `owner/repo #57 · branch`,
/// `owner/repo #42`, or `owner/repo · branch`. A checkout
/// of a fork uses the fork's identity, as repository filtering does.
pub fn full_reference(item: &Item, forge: Option<perch_core::ForgeKind>) -> String {
    let place = item.repo.display_name();
    match &item.subject {
        Some(ItemSubject::PullRequest(pr)) => {
            let branch = item.branch().unwrap_or(pr.head_ref.as_str());
            let reference = ItemKind::PullRequest.reference(forge, pr.number);
            if branch.is_empty() {
                format!("{place} {reference}")
            } else {
                format!("{place} {reference} · {branch}")
            }
        }
        Some(ItemSubject::Issue(issue)) => format!("{place} #{}", issue.number),
        None => match item.branch() {
            Some(branch) => format!("{place} · {branch}"),
            None => place.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use perch_core::{Issue, ItemCheckout, PullRequest};

    fn login(name: &str) -> AccountIdentity {
        AccountIdentity::Login(name.into())
    }

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn pr(number: u64, title: &str, branch: &str, state: &str, updated: &str) -> ItemSubject {
        ItemSubject::PullRequest(PullRequest {
            number,
            html_url: format!("https://github.com/criccomini/perch/pull/{number}"),
            title: title.into(),
            author_account: None,
            author_login: "a".into(),
            author_avatar_url: String::new(),
            head_sha: "h".into(),
            head_ref: branch.into(),
            diff_refs: None,
            base_sha: "b".into(),
            base_ref: "main".into(),
            draft: false,
            merged: state == "merged",
            state: if state == "merged" {
                "closed".into()
            } else {
                state.into()
            },
            additions: 0,
            deletions: 0,
            changed_files: 0,
            repo: "criccomini/perch".parse().unwrap(),
            head_repo: None,
            updated_at: Some(at(updated)),
            review_requested: false,
            checks: None,
            review_decision: None,
            merged_at: None,
            merged_by: None,
            closed_at: None,
            requested_reviewers: vec![],
            milestone: None,
            labels: vec![],
            assignees: vec![],
        })
    }

    fn issue(number: u64, title: &str, state: &str, updated: &str) -> ItemSubject {
        ItemSubject::Issue(Issue {
            viewer_can_update: false,
            remote_id: None,
            handle: None,
            reactions: Default::default(),
            number,
            title: title.into(),
            body: String::new(),
            state: state.into(),
            state_reason: None,
            author_login: "a".into(),
            author_avatar_url: String::new(),
            labels: vec![],
            assignees: vec![],
            comments: 0,
            created_at: None,
            updated_at: at(updated),
            repo: "criccomini/perch".parse().unwrap(),
            html_url: None,
        })
    }

    fn checkout(branch: &str) -> ItemCheckout {
        ItemCheckout {
            branch: branch.into(),
            base_ref: "main".into(),
            head_sha: "h".into(),
            path: format!("/w/{branch}").into(),
            owned: true,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            divergence: None,
            source: None,
        }
    }

    fn item(id: &str, repo: &str, created: &str) -> Item {
        let mut i = Item::new(&repo.parse().unwrap(), at(created));
        i.id = id.into();
        i
    }

    /// Declared as `github = "owner/repo"` with no `name`, so each shows
    /// as the repo half, the way config.toml defaults it.
    fn declared(identities: &[&str]) -> Vec<DeclaredRepo> {
        identities
            .iter()
            .map(|id| DeclaredRepo {
                identity: id.parse().unwrap(),
                name: id.split_once('/').map_or(*id, |(_, repo)| repo).to_string(),
            })
            .collect()
    }

    /// Three declared repositories. criccomini/perch has an open pull
    /// request, a closed pull request, a merged one, an issue, an archived
    /// branch, and a plain branch. slatedb/slatedb has one open pull request.
    /// x/empty has nothing.
    fn fixture() -> (Vec<DeclaredRepo>, Vec<Item>) {
        let declared = declared(&["criccomini/perch", "slatedb/slatedb", "x/empty"]);

        let mut wanted = item("pr-wanted", "criccomini/perch", "2026-09-10T10:00:00Z");
        wanted.subject = Some(pr(
            57,
            "Fence the manifest",
            "fence",
            "open",
            "2026-09-17T10:00:00Z",
        ));
        wanted.checkout = Some(checkout("fence"));

        let mut closed = item("pr-closed", "criccomini/perch", "2026-09-11T10:00:00Z");
        closed.subject = Some(pr(
            58,
            "Tracing spans",
            "spans",
            "closed",
            "2026-09-16T10:00:00Z",
        ));

        let mut merged = item("pr-merged", "criccomini/perch", "2026-09-01T10:00:00Z");
        merged.subject = Some(pr(50, "Old thing", "old", "merged", "2026-09-02T10:00:00Z"));

        let mut bug = item("issue", "criccomini/perch", "2026-09-12T10:00:00Z");
        bug.subject = Some(issue(
            42,
            "Compaction stalls",
            "open",
            "2026-09-15T10:00:00Z",
        ));

        let mut archived = item(
            "branch-archived",
            "criccomini/perch",
            "2026-08-01T10:00:00Z",
        );
        archived.checkout = Some(checkout("perch/issue-7"));
        archived.archived_at = Some(at("2026-09-01T10:00:00Z"));

        let mut branch = item("branch", "criccomini/perch", "2026-09-14T10:00:00Z");
        branch.checkout = Some(checkout("perch/issue-42"));
        branch.from_item_id = Some("issue".into());

        let mut other = item("slatedb-pr", "slatedb/slatedb", "2026-09-13T10:00:00Z");
        other.subject = Some(pr(
            2092,
            "Two-phase checkpoint",
            "checkpoint",
            "open",
            "2026-09-14T10:00:00Z",
        ));
        if let Some(ItemSubject::PullRequest(p)) = &mut other.subject {
            p.repo = "slatedb/slatedb".parse().unwrap();
        }

        (
            declared,
            vec![wanted, closed, merged, bug, archived, branch, other],
        )
    }

    fn worktrees_of(items: &[Item], filters: &ItemFilters) -> Vec<Item> {
        worktree_items(items, filters, &|_| false, &|_| None)
    }

    fn recent_of(items: &[Item], query: &str) -> Vec<Item> {
        recent_items(
            items,
            &ItemFilters {
                query: query.into(),
                ..Default::default()
            },
            &|_| false,
            &|_| None,
        )
    }

    fn sorted(sort: ItemSort, direction: Direction) -> ItemFilters {
        let mut filters = ItemFilters::default();
        filters.worktrees.worktrees = Order { sort, direction };
        filters
    }

    fn ids(items: &[Item]) -> Vec<&str> {
        items.iter().map(|i| i.id.as_str()).collect()
    }

    #[test]
    fn worktrees_are_the_checkouts_on_disk_and_recent_is_everything_opened() {
        let (_, items) = fixture();
        assert_eq!(
            ids(&worktrees_of(&items, &ItemFilters::default())),
            ["pr-wanted", "branch"]
        );
        // By when each was last opened, which the fixture leaves at when
        // it was made. The worktrees are in both.
        assert_eq!(
            ids(&recent_of(&items, "")),
            [
                "branch",
                "slatedb-pr",
                "issue",
                "pr-closed",
                "pr-wanted",
                "pr-merged",
                "branch-archived"
            ]
        );
    }

    #[test]
    fn a_worktree_that_goes_leaves_worktrees_and_stays_in_recent() {
        let (_, mut items) = fixture();
        items[5].checkout.as_mut().unwrap().on_disk = false;
        assert_eq!(
            ids(&worktrees_of(&items, &ItemFilters::default())),
            ["pr-wanted"]
        );
        assert!(ids(&recent_of(&items, "")).contains(&"branch"));

        let (_, mut items) = fixture();
        items[0].archived_at = Some(at("2026-09-18T10:00:00Z"));
        assert_eq!(
            ids(&worktrees_of(&items, &ItemFilters::default())),
            ["branch"]
        );
        assert!(ids(&recent_of(&items, "")).contains(&"pr-wanted"));
    }

    /// A worktree the root scan found is the reader's checkout, noticed:
    /// it is in Worktrees at once and in Recent once it is opened.
    #[test]
    fn a_scanned_worktree_is_recent_once_pinned_or_opened() {
        let (_, mut items) = fixture();
        items[5].checkout.as_mut().unwrap().owned = false;
        assert!(ids(&worktrees_of(&items, &ItemFilters::default())).contains(&"branch"));
        assert!(
            !ids(&recent_of(&items, "")).contains(&"branch"),
            "found, not opened"
        );
        items[5].pinned_at = Some(at("2026-09-19T10:00:00Z"));
        assert_eq!(ids(&recent_of(&items, ""))[0], "branch", "pinned");
        items[5].pinned_at = None;
        items[5].last_opened_at = at("2026-09-20T10:00:00Z");
        assert_eq!(ids(&recent_of(&items, ""))[0], "branch", "opened");
    }

    #[test]
    fn worktrees_sort_and_pin_and_filter_by_repository() {
        let (_, mut items) = fixture();
        let filters = sorted(ItemSort::Created, Direction::Newest);
        assert_eq!(
            ids(&worktrees_of(&items, &filters)),
            ["branch", "pr-wanted"]
        );
        let filters = sorted(ItemSort::Created, Direction::Oldest);
        assert_eq!(
            ids(&worktrees_of(&items, &filters)),
            ["pr-wanted", "branch"]
        );

        items[0].pinned_at = Some(at("2026-09-18T10:00:00Z"));
        let filters = sorted(ItemSort::Created, Direction::Newest);
        assert_eq!(
            ids(&worktrees_of(&items, &filters)),
            ["pr-wanted", "branch"],
            "the pin leads"
        );

        items[0].repo = "chris/perch".parse().unwrap();
        let filters = ItemFilters {
            repository: Some("CHRIS/Perch".parse().unwrap()),
            ..Default::default()
        };
        assert_eq!(ids(&worktrees_of(&items, &filters)), ["pr-wanted"]);
        let filters = ItemFilters {
            repository: Some("missing/repo".parse().unwrap()),
            ..Default::default()
        };
        assert!(worktrees_of(&items, &filters).is_empty());
    }

    /// State narrows on the pull request's or the issue's own state; a
    /// branch with neither counts as open. Unread Only keeps the rows the
    /// inbox has unread news about.
    #[test]
    fn worktrees_narrow_to_a_state_and_to_the_unread() {
        let (_, mut items) = fixture();
        items[1].checkout = Some(checkout("spans"));
        items[2].checkout = Some(checkout("old"));
        let mut filters = ItemFilters::default();
        assert_eq!(
            ids(&worktrees_of(&items, &filters)),
            ["pr-wanted", "pr-closed", "branch", "pr-merged"]
        );
        filters.worktrees.state = StateFilter::Closed;
        assert_eq!(
            ids(&worktrees_of(&items, &filters)),
            ["pr-closed", "pr-merged"]
        );
        filters.worktrees.state = StateFilter::Open;
        assert_eq!(
            ids(&worktrees_of(&items, &filters)),
            ["pr-wanted", "branch"],
            "a branch is open"
        );

        filters.worktrees.state = StateFilter::Any;
        filters.worktrees.unread_only = true;
        let unread = |item: &Item| item.id == "pr-merged";
        assert_eq!(
            ids(&worktree_items(&items, &filters, &unread, &|_| None)),
            ["pr-merged"]
        );
    }

    /// Recent keeps its own Sort By, applied to the fifty last opened;
    /// the repository and State narrow it as they do Worktrees.
    #[test]
    fn recent_sorts_and_narrows_like_worktrees() {
        let (_, items) = fixture();
        let mut filters = ItemFilters {
            tab: SidebarTab::Worktrees,
            ..Default::default()
        };
        filters.worktrees.view = WorktreeView::Recent;
        filters.worktrees.recent = Order {
            sort: ItemSort::LastActivity,
            direction: Direction::Newest,
        };
        assert_eq!(
            ids(&local_items(&items, &filters, &|_| false, &|_| None)),
            [
                "pr-wanted",
                "pr-closed",
                "issue",
                "branch",
                "slatedb-pr",
                "pr-merged",
                "branch-archived"
            ]
        );
        filters.worktrees.state = StateFilter::Closed;
        assert_eq!(
            ids(&local_items(&items, &filters, &|_| false, &|_| None)),
            ["pr-closed", "pr-merged"]
        );
        filters.worktrees.state = StateFilter::Any;
        filters.repository = Some("slatedb/slatedb".parse().unwrap());
        assert_eq!(
            ids(&local_items(&items, &filters, &|_| false, &|_| None)),
            ["slatedb-pr"]
        );

        filters.worktrees.view = WorktreeView::Worktrees;
        filters.repository = None;
        assert_eq!(
            ids(&local_items(&items, &filters, &|_| false, &|_| None)),
            ["pr-wanted", "branch"]
        );
        filters.tab = SidebarTab::Inbox;
        assert!(local_items(&items, &filters, &|_| false, &|_| None).is_empty());
    }

    #[test]
    fn recent_keeps_pins_on_top_and_the_fifty_last_opened_after_them() {
        let base: Timestamp = at("2026-09-01T00:00:00Z");
        let mut items: Vec<Item> = (0..60)
            .map(|n| {
                let mut i = item(&format!("r{n:02}"), "a/b", "2026-09-01T00:00:00Z");
                i.subject = Some(issue(n + 1, "t", "open", "2026-09-01T00:00:00Z"));
                i.last_opened_at = base + jiff::SignedDuration::from_hours(n as i64);
                i
            })
            .collect();
        // The oldest two, pinned: they stay, however old.
        items[0].pinned_at = Some(at("2026-09-20T00:00:00Z"));
        items[1].pinned_at = Some(at("2026-09-21T00:00:00Z"));
        let rows = recent_of(&items, "");
        assert_eq!(rows.len(), 2 + RECENT_LIMIT);
        assert_eq!(ids(&rows)[..4], ["r01", "r00", "r59", "r58"]);
        assert!(
            !ids(&rows).contains(&"r09"),
            "fifty after the pins, the rest not shown"
        );
        assert!(ids(&rows).contains(&"r10"));

        // Opening an old one brings it back to the top.
        items[5].last_opened_at = at("2026-09-25T00:00:00Z");
        assert_eq!(ids(&recent_of(&items, ""))[2], "r05");
    }

    #[test]
    fn gitlab_number_search_separates_issues_from_merge_requests() {
        let (_, items) = fixture();
        let forge = Some(perch_core::ForgeKind::GitLab);
        let pr = items
            .iter()
            .find(|item| item.pull_request().is_some())
            .unwrap();
        let n = pr.pull_request().unwrap().number;
        assert!(SearchTerms::new(&format!("!{n}")).matches_item(pr, forge, None));
        assert!(!SearchTerms::new(&format!("#{n}")).matches_item(pr, forge, None));
        let issue = items.iter().find(|item| item.issue().is_some()).unwrap();
        let n = issue.issue().unwrap().number;
        assert!(SearchTerms::new(&format!("#{n}")).matches_item(issue, forge, None));
        assert!(!SearchTerms::new(&format!("!{n}")).matches_item(issue, forge, None));
    }

    #[test]
    fn item_search_matches_number_titles_branch_and_repository() {
        let (_, mut items) = fixture();
        items[0].name = Some("the fence one".into());
        // Recent has every row of the fixture; the worktrees are opened
        // Perch-made ones.
        let everything = |query: &str| recent_of(&items, query);
        assert_eq!(ids(&everything("#57")), ["pr-wanted"]);
        assert_eq!(ids(&everything("57")), ["pr-wanted"]);
        assert_eq!(ids(&everything("fence the manifest")), ["pr-wanted"]);
        assert_eq!(ids(&everything("fence one")), ["pr-wanted"]);
        assert_eq!(ids(&everything("ISSUE-42")), ["branch"]);
        assert_eq!(ids(&everything("slatedb")), ["slatedb-pr"]);
        assert_eq!(everything("criccomini/").len(), 6);
        assert!(everything("nothing like this").is_empty());

        for view in [WorktreeView::Worktrees, WorktreeView::Recent] {
            let mut filters = ItemFilters {
                tab: SidebarTab::Worktrees,
                ..Default::default()
            };
            filters.worktrees.view = view;
            filters.query = "  MANIFEST\t#57 ONE criccomini/  ".into();
            assert_eq!(
                ids(&local_items(&items, &filters, &|_| false, &|_| None)),
                ["pr-wanted"]
            );
            filters.query = "manifest issue-42".into();
            assert!(local_items(&items, &filters, &|_| false, &|_| None).is_empty());
        }
    }

    #[test]
    fn browse_search_matches_all_terms_and_keeps_result_order() {
        let hit = |number, title: &str| SearchHit {
            kind: ItemKind::Issue,
            repo: "slatedb/slatedb".parse().unwrap(),
            number,
            title: title.into(),
            state: "open".into(),
            state_reason: None,
            draft: false,
            merged: false,
            author_login: String::new(),
            author_avatar_url: String::new(),
            created_at: None,
            updated_at: at("2026-09-19T12:00:00Z"),
            html_url: String::new(),
        };
        let hits = [
            hit(57, "RFC: Standalone SST writing and ingestion"),
            hit(59, "RFC: Checksums"),
            hit(60, "Ingestion performance"),
            hit(42, "Ingestion RFC"),
        ];
        let numbers = |query| {
            search_hits(&hits, query, |_| None)
                .into_iter()
                .map(|hit| hit.number)
                .collect::<Vec<_>>()
        };
        assert_eq!(numbers("rfc in"), [57, 42]);
        assert_eq!(numbers("  geST\tRFC  "), [57, 42]);
        assert_eq!(numbers("slatedb #57 rfc"), [57]);
        assert!(numbers("rfc missing").is_empty());
        assert_eq!(search_hits(&hits, " \t", |_| None), hits);
    }

    #[test]
    fn work_is_for_the_reader_s_own_branches_and_pull_requests() {
        let (_, items) = fixture();
        let mut branch = items
            .iter()
            .find(|i| i.subject.is_none() && i.checkout.is_some())
            .cloned()
            .expect("a branch in the fixture");
        branch.archived_at = None;
        branch.checkout.as_mut().unwrap().on_disk = true;
        assert!(work_allowed(&branch, None));
        branch.checkout.as_mut().unwrap().on_disk = false;
        assert!(!work_allowed(&branch, None), "nothing on disk to work in");
        branch.checkout.as_mut().unwrap().on_disk = true;
        branch.archived_at = Some(at("2026-09-18T10:00:00Z"));
        assert!(!work_allowed(&branch, None), "archived");

        let mut pull = items
            .iter()
            .find(|i| matches!(i.subject, Some(ItemSubject::PullRequest(_))))
            .cloned()
            .unwrap();
        pull.archived_at = None;
        pull.checkout = branch.checkout.clone();
        let author = match &pull.subject {
            Some(ItemSubject::PullRequest(pr)) => pr.author_login.clone(),
            _ => unreachable!(),
        };
        assert!(
            work_allowed(&pull, Some(&AccountIdentity::Login(author.to_uppercase()))),
            "the reader's own"
        );
        assert!(!work_allowed(&pull, Some(&login("someone-else"))));
        assert!(!work_allowed(&pull, None), "nobody signed in");

        let mut issue = items
            .iter()
            .find(|i| matches!(i.subject, Some(ItemSubject::Issue(_))))
            .cloned()
            .unwrap();
        issue.archived_at = None;
        issue.checkout = branch.checkout.clone();
        assert!(!work_allowed(&issue, Some(&login(&author))));
    }

    #[test]
    fn bitbucket_cloud_work_push_and_code_trust_require_the_same_account() {
        use perch_core::BitbucketAccount;

        let (_, items) = fixture();
        let base = items.into_iter().find(|i| i.id == "pr-wanted").unwrap();
        let own = BitbucketAccount {
            account_id: Some("557058:own".into()),
            uuid: Some("{A000}".into()),
        };
        let reader = AccountIdentity::BitbucketCloud {
            login: "a".into(),
            account: own.clone(),
        };
        let pull = |author: Option<BitbucketAccount>, nickname: &str, head: &str| {
            let mut item = base.clone();
            item.repo = "bitbucket.org/team/project".parse().unwrap();
            let Some(ItemSubject::PullRequest(pr)) = &mut item.subject else {
                unreachable!()
            };
            pr.repo = item.repo.clone();
            pr.head_repo = Some(RepoKey::new("bitbucket.org", head).unwrap());
            pr.author_account = author.map(Box::new);
            pr.author_login = nickname.into();
            item
        };
        for author in [
            None,
            Some(BitbucketAccount::default()),
            Some(BitbucketAccount {
                account_id: Some("557058:other".into()),
                uuid: own.uuid.clone(),
            }),
        ] {
            let item = pull(author, "a", "team/project");
            assert!(!work_allowed(&item, Some(&reader)));
            assert!(!may_push_pull(&item, Some(&reader), None));
            assert!(!readers_own_code(&item, Some(&reader)));
        }
        let uuid = BitbucketAccount {
            account_id: None,
            uuid: Some("{a000}".into()),
        };
        let mine = pull(Some(uuid), "renamed", "team/project");
        assert!(work_allowed(&mine, Some(&reader)));
        assert!(may_push_pull(&mine, Some(&reader), None));
        assert!(readers_own_code(&mine, Some(&reader)));
        let mut deleted = mine.clone();
        if let Some(ItemSubject::PullRequest(pr)) = &mut deleted.subject {
            pr.head_sha.clear();
            pr.head_repo = None;
        }
        assert!(!may_push_pull(&deleted, Some(&reader), None));
        assert!(!readers_own_code(
            &pull(Some(own), "a", "a/project"),
            Some(&reader)
        ));
    }

    /// Push, and an agent's merge for conflicts, go where the reader may
    /// push: their own pull request, or anyone's as a committer, which on a
    /// fork also needs its author's leave for maintainers to edit it.
    #[test]
    fn a_committer_may_push_to_someone_else_s_pull_request() {
        use perch_core::RepositoryPermission::{Admin, Triage, Write};

        let (_, items) = fixture();
        let mut pull = items
            .iter()
            .find(|i| matches!(i.subject, Some(ItemSubject::PullRequest(_))))
            .cloned()
            .unwrap();
        pull.archived_at = None;
        pull.checkout = items
            .iter()
            .find(|i| i.subject.is_none())
            .and_then(|i| i.checkout.clone());
        pull.checkout.as_mut().unwrap().on_disk = true;
        let author = pull.pull_request().unwrap().author_login.clone();
        let overview =
            |permission, cross_repository, maintainer_can_modify| perch_core::PullRequestOverview {
                head_sha: "h".into(),
                mergeable: perch_core::MergeableState::Conflicting,
                merge_state: perch_core::MergeState::Dirty,
                review_decision: None,
                viewer_can_merge_as_admin: false,
                viewer_can_merge: None,
                viewer_can_update_change: None,
                viewer_permission: Some(permission),
                allowed_merge_methods: Default::default(),
                auto_merge_allowed: None,
                auto_merge_enabled: false,
                checks: perch_core::Checks {
                    state: perch_core::CheckState::Passing,
                    url: None,
                    runs: Vec::new(),
                },
                squash_message: Default::default(),
                merge_message: Default::default(),
                cross_repository,
                maintainer_can_modify,
            };

        assert!(
            may_push_pull(&pull, Some(&login(&author)), None),
            "the reader's own"
        );
        assert!(
            !may_push_pull(&pull, Some(&login("me")), None),
            "nothing says they may"
        );
        assert!(may_push_pull(
            &pull,
            Some(&login("me")),
            Some(&overview(Write, false, false))
        ));
        assert!(!may_push_pull(
            &pull,
            Some(&login("me")),
            Some(&overview(Triage, false, false))
        ));
        assert!(
            !may_push_pull(
                &pull,
                Some(&login("me")),
                Some(&overview(Write, true, false))
            ),
            "a fork that keeps maintainers out"
        );
        assert!(may_push_pull(
            &pull,
            Some(&login("me")),
            Some(&overview(Admin, true, true))
        ));
        pull.checkout.as_mut().unwrap().on_disk = false;
        assert!(
            !may_push_pull(
                &pull,
                Some(&login("me")),
                Some(&overview(Write, false, false))
            ),
            "nothing on disk to push from"
        );
    }

    #[test]
    fn code_runs_unasked_only_on_the_reader_s_own_work() {
        let (_, items) = fixture();
        let find = |id: &str| items.iter().find(|i| i.id == id).cloned().unwrap();
        let mut config = perch_core::Config::default();
        let mut perch = perch_core::RepoConfig::default();
        perch.github = Some("criccomini/perch".into());
        let mut slatedb = perch_core::RepoConfig::default();
        slatedb.github = Some("slatedb/slatedb".into());
        slatedb.lsp.trust = true;
        let mut notes = perch_core::RepoConfig::default();
        notes.root = Some("/x/notes".into());
        notes.resolve(None); // local/notes, as the startup scan resolves it
        config.repo = vec![perch, slatedb, notes];
        let trusted = |item: &Item, viewer: Option<&str>, granted: Option<bool>| {
            code_trusted(item, viewer.map(login).as_ref(), &config, granted, false)
        };
        let with_head = |item: &Item, head: Option<&str>| {
            let mut item = item.clone();
            if let Some(ItemSubject::PullRequest(pr)) = &mut item.subject {
                pr.head_repo = head.map(|r| r.parse().unwrap());
            }
            item
        };

        // "a" opened #57.
        let wanted = with_head(&find("pr-wanted"), Some("criccomini/perch"));
        assert!(
            trusted(&wanted, Some("A"), None),
            "the reader's own, from the repository"
        );
        assert!(
            !trusted(&with_head(&wanted, None), Some("a"), None),
            "a deleted fork"
        );
        assert!(
            !trusted(
                &with_head(&wanted, Some("someone-else/perch")),
                Some("a"),
                None
            ),
            "its owner can push to it"
        );
        assert!(
            trusted(&with_head(&wanted, Some("A/perch")), Some("a"), None),
            "the reader's fork"
        );
        assert!(!trusted(
            &with_head(&wanted, Some("ghe.example/A/perch")),
            Some("a"),
            None
        ));
        let mut enterprise_checkout = wanted.clone();
        enterprise_checkout.repo = "ghe.example/criccomini/perch".parse().unwrap();
        assert!(!readers_own_code(&enterprise_checkout, Some(&login("a"))));
        assert!(!trusted(&wanted, Some("someone-else"), None));
        assert!(
            trusted(&wanted, Some("someone-else"), Some(true)),
            "trusted once"
        );
        assert!(!trusted(&wanted, None, None), "no viewer known yet");
        assert!(!trusted(&wanted, Some(""), None));
        assert!(
            !trusted(&wanted, Some("a"), Some(false)),
            "a branch cut from someone else's code stays asked"
        );
        let mut elsewhere = with_head(&wanted, Some("x/elsewhere"));
        elsewhere.repo = "x/elsewhere".parse().unwrap();
        if let Some(ItemSubject::PullRequest(pr)) = &mut elsewhere.subject {
            pr.repo = "x/elsewhere".parse().unwrap();
        }
        assert!(!trusted(&elsewhere, Some("a"), None), "not in the config");

        // [repo.lsp] trust decides first.
        assert!(trusted(&find("slatedb-pr"), Some("someone-else"), None));
        assert!(trusted(
            &find("slatedb-pr"),
            Some("someone-else"),
            Some(false)
        ));
        // So does Always trust for the server, in the config or not.
        assert!(!trusted(&elsewhere, Some("someone-else"), Some(false)));
        assert!(code_trusted(
            &elsewhere,
            Some(&login("someone-else")),
            &config,
            Some(false),
            true
        ));

        let branch = find("branch");
        assert!(trusted(&branch, None, None));
        assert!(!trusted(&branch, None, Some(false)));
        let mut stray = branch.clone();
        stray.repo = "x/elsewhere".parse().unwrap();
        assert!(!trusted(&stray, None, None), "not in the config");

        let issue = find("issue");
        assert!(trusted(&issue, None, None));
        let mut issue_elsewhere = issue.clone();
        issue_elsewhere.repo = "x/elsewhere".parse().unwrap();
        assert!(!trusted(&issue_elsewhere, None, None));
        assert!(trusted(&issue_elsewhere, None, Some(true)));

        let mut note = branch.clone();
        note.repo = "local/notes".parse().unwrap();
        assert!(trusted(&note, None, None));
        assert!(!code_trusted(
            &note,
            None,
            &perch_core::Config::default(),
            None,
            false
        ));
    }

    /// A branch cut from someone else's code starts untrusted wherever it
    /// is, so neither declaring its repository later nor turning off
    /// `[repo.lsp] trust` makes it the reader's own. One cut from the
    /// reader's own work, or from code they trusted, doesn't.
    #[test]
    fn a_cut_inherits_distrust_from_anything_but_the_reader_s_own_work() {
        let (_, items) = fixture();
        let find = |id: &str| items.iter().find(|i| i.id == id).cloned().unwrap();
        let mut wanted = find("pr-wanted");
        if let Some(ItemSubject::PullRequest(pr)) = &mut wanted.subject {
            pr.head_repo = Some("criccomini/perch".parse().unwrap());
        }
        assert!(cut_inherits_distrust(
            &wanted,
            Some(&login("someone-else")),
            None
        ));
        assert!(
            cut_inherits_distrust(&wanted, None, None),
            "no viewer known yet"
        );
        assert!(
            !cut_inherits_distrust(&wanted, Some(&login("a")), None),
            "the reader's own"
        );
        assert!(
            !cut_inherits_distrust(&wanted, Some(&login("someone-else")), Some(true)),
            "trusted"
        );
        assert!(
            cut_inherits_distrust(&wanted, Some(&login("a")), Some(false)),
            "itself cut from someone else's code"
        );

        // Whatever the config says of the repository.
        let mut elsewhere = wanted.clone();
        elsewhere.repo = "x/elsewhere".parse().unwrap();
        assert!(cut_inherits_distrust(
            &elsewhere,
            Some(&login("someone-else")),
            None
        ));
        assert!(cut_inherits_distrust(
            &find("slatedb-pr"),
            Some(&login("someone-else")),
            None
        ));

        let mut stray = find("branch");
        stray.repo = "x/elsewhere".parse().unwrap();
        assert!(
            !cut_inherits_distrust(&stray, None, None),
            "a branch is the reader's"
        );
        assert!(cut_inherits_distrust(&stray, None, Some(false)));
        assert!(!cut_inherits_distrust(&find("issue"), None, None));
    }

    #[test]
    fn repository_options_include_declared_empty_and_undeclared_repositories_once() {
        let (mut declared, mut items) = fixture();
        declared[0].identity = "Criccomini/Perch".parse().unwrap();
        declared.push(DeclaredRepo {
            identity: "CRICCOMINI/PERCH".parse().unwrap(),
            name: "duplicate".into(),
        });
        declared.push(DeclaredRepo {
            identity: "local/notes".parse().unwrap(),
            name: "notes".into(),
        });
        items.push(item("extra", "Aardvark/first", "2026-09-13T10:00:00Z"));
        items.push(item("extra-case", "aardvark/FIRST", "2026-09-13T10:00:00Z"));
        assert_eq!(
            repository_options(&declared, &items),
            [
                "Aardvark/first",
                "Criccomini/Perch",
                "local/notes",
                "slatedb/slatedb",
                "x/empty",
            ]
            .map(|s| s.parse::<RepoKey>().unwrap())
        );
    }

    /// Issue 25: with nothing declared, Browse offered no repositories
    /// while the inbox showed many.
    #[test]
    fn browse_offers_the_inbox_and_cache_repositories_on_github() {
        let (mut declared, mut items) = fixture();
        declared[0].identity = "Criccomini/Perch".parse().unwrap();
        declared.push(DeclaredRepo {
            identity: "local/notes".parse().unwrap(),
            name: "notes".into(),
        });
        items.push(item("extra", "Aardvark/first", "2026-09-13T10:00:00Z"));
        let inbox =
            ["apache/datafusion", "criccomini/perch"].map(|s| s.parse::<RepoKey>().unwrap());
        assert_eq!(
            browse_repository_options(&declared, &items, &inbox),
            [
                "Aardvark/first",
                "apache/datafusion",
                "Criccomini/Perch",
                "slatedb/slatedb",
                "x/empty",
            ]
            .map(|s| s.parse::<RepoKey>().unwrap())
        );
        assert_eq!(
            browse_repository_options(&[], &[], &inbox),
            inbox,
            "nothing declared"
        );
    }

    #[test]
    fn repository_filters_and_browse_options_unify_public_aliases_and_distinguish_enterprise() {
        let declared = [
            "Github.Com/Owner/Repo",
            "owner/REPO",
            "ghe.example/Owner/Repo",
        ]
        .map(|identity| DeclaredRepo {
            identity: identity.parse().unwrap(),
            name: identity.into(),
        });
        let mut first = item("one", "owner/repo", "2026-09-13T10:00:00Z");
        first.checkout = Some(checkout("feature"));
        let mut second = first.clone();
        second.id = "two".into();
        second.repo = "ghe.example/owner/repo".parse().unwrap();
        let items = [first, second];
        let opts = ["Owner/Repo", "ghe.example/Owner/Repo"].map(|s| s.parse::<RepoKey>().unwrap());
        assert_eq!(github_repositories(&declared), opts);
        assert_eq!(
            browse_repository_options(&declared, &items, &[]),
            [opts[1].clone(), opts[0].clone()]
        );
        assert!(full_reference(&items[1], None).starts_with("ghe.example/owner/repo"));
        for (selection, id) in [
            ("github.com/OWNER/Repo", "one"),
            ("owner/repo", "one"),
            ("ghe.example/owner/repo", "two"),
        ] {
            let filters = ItemFilters::parse(&format!("repository={selection}")).unwrap();
            let ids: Vec<String> = worktree_items(&items, &filters, &|_| false, &|_| None)
                .into_iter()
                .map(|r| r.id)
                .collect();
            assert_eq!(ids, [id], "{selection}");
        }
        assert_eq!(
            ItemFilters::parse("repository=github.com/Owner/Repo")
                .unwrap()
                .repository,
            Some("github.com/Owner/Repo".parse().unwrap())
        );
    }

    #[test]
    fn the_second_line_always_names_the_repository_and_pr_head_branch() {
        let (_, items) = fixture();
        assert_eq!(
            full_reference(&items[0], None),
            "criccomini/perch #57 · fence"
        );
        assert_eq!(
            full_reference(&items[1], None),
            "criccomini/perch #58 · spans"
        );
        assert_eq!(full_reference(&items[3], None), "criccomini/perch #42");
        assert_eq!(
            full_reference(&items[5], None),
            "criccomini/perch · perch/issue-42"
        );
    }

    #[test]
    fn filters_round_trip_with_all_preferences_and_safe_repository_encoding() {
        let filters = ItemFilters {
            tab: SidebarTab::Browse,
            repository: Some("local/notes;scope=all% ☃ ".parse().unwrap()),
            inbox: InboxFilters {
                view: InboxView::Done,
                whose: BrowseView::Mentioned,
                kind: Some(ItemKind::Issue),
                unread_only: true,
                state: StateFilter::Closed,
                direction: Direction::Oldest,
            },
            worktrees: WorktreeFilters {
                view: WorktreeView::Recent,
                unread_only: true,
                state: StateFilter::Open,
                worktrees: Order {
                    sort: ItemSort::Created,
                    direction: Direction::Oldest,
                },
                recent: Order {
                    sort: ItemSort::LastActivity,
                    direction: Direction::Oldest,
                },
            },
            browse: BrowseFilters {
                view: BrowseView::All,
                state: StateFilter::Any,
                order: Order {
                    sort: ItemSort::Created,
                    direction: Direction::Oldest,
                },
            },
            query: String::new(),
        };
        let meta = filters.to_meta();
        assert!(meta.contains("repository=local/notes%3Bscope%3Dall%25%20%E2%98%83%20;"));
        assert_eq!(ItemFilters::parse(&meta).unwrap(), filters);
        assert_eq!(filters.browse_repository(), None, "not on GitHub");
        let github = ItemFilters {
            repository: Some("slatedb/slatedb".parse().unwrap()),
            ..filters.clone()
        };
        assert_eq!(
            github.browse_repository(),
            Some(&"slatedb/slatedb".parse::<RepoKey>().unwrap())
        );
        assert_eq!(ItemFilters::parse("").unwrap(), ItemFilters::default());
        assert_eq!(
            ItemFilters::parse(&ItemFilters::default().to_meta()).unwrap(),
            ItemFilters::default()
        );
        assert_eq!(
            ItemFilters::default().tab,
            SidebarTab::Inbox,
            "Inbox is where it opens"
        );
        assert_eq!(
            ItemFilters::parse("repository=owner/repo")
                .unwrap()
                .repository,
            Some("owner/repo".parse().unwrap())
        );
        assert_eq!(ItemFilters::parse("repository=").unwrap().repository, None);
        let gone = [
            ";group=",
            ";show_empty=",
            ";status=",
            ";kinds=",
            ";saved=",
            ";scope=",
            ";closed=",
            ";browse_repository=",
        ];
        for gone in gone {
            assert!(!meta.contains(gone), "{gone}");
        }
    }

    /// Show's Unread and All are the Inbox view, the first with Unread
    /// Only; Done and Snoozed are views of their own.
    #[test]
    fn inbox_show_becomes_the_view_and_unread_only() {
        let inbox = |s: &str| ItemFilters::parse(s).unwrap().inbox;
        assert_eq!(
            inbox("inbox=unread"),
            InboxFilters {
                unread_only: true,
                ..Default::default()
            }
        );
        assert_eq!(inbox("inbox=all"), InboxFilters::default());
        assert_eq!(inbox("inbox=snoozed").view, InboxView::Snoozed);
        assert_eq!(inbox("inbox=done").view, InboxView::Done);
        assert!(inbox("unread=1").unread_only, "as saved before Done");
        assert!(!inbox("unread=0").unread_only);
    }

    /// Browse › Recent moves to Worktrees when Browse was showing it; By
    /// repository becomes All narrowed to the repository it listed; Open ·
    /// Closed becomes State.
    #[test]
    fn browse_s_old_views_move_onto_the_menus() {
        let old = "tab=browse;repository=org/inbox;browse=recent;browse_repository=a/b;closed=0";
        let filters = ItemFilters::parse(old).unwrap();
        assert_eq!(filters.tab, SidebarTab::Worktrees);
        assert_eq!(filters.worktrees.view, WorktreeView::Recent);
        assert_eq!(filters.browse.view, BrowseView::All);
        assert_eq!(
            filters.repository,
            Some("org/inbox".parse().unwrap()),
            "not By repository's"
        );
        assert_eq!(filters.browse.state, StateFilter::Open);

        // Recent was Browse's default, saved whether or not it was chosen.
        let filters = ItemFilters::parse("tab=inbox;browse=recent").unwrap();
        assert_eq!(
            (filters.tab, filters.worktrees.view),
            (SidebarTab::Inbox, WorktreeView::Worktrees)
        );

        let filters = ItemFilters::parse(
            "tab=browse;repository=org/inbox;browse=repository;browse_repository=a/b;closed=1",
        )
        .unwrap();
        assert_eq!(
            (filters.tab, filters.browse.view),
            (SidebarTab::Browse, BrowseView::All)
        );
        assert_eq!(
            filters.repository,
            Some("a/b".parse().unwrap()),
            "the one it was listing"
        );
        assert_eq!(filters.browse.state, StateFilter::Closed);

        let filters = ItemFilters::parse(
            "tab=worktrees;repository=org/inbox;browse=repository;browse_repository=a/b",
        )
        .unwrap();
        assert_eq!(filters.browse.view, BrowseView::All);
        assert_eq!(
            filters.repository,
            Some("org/inbox".parse().unwrap()),
            "the tab showing keeps its own"
        );
    }

    /// The button lights for whatever the tab showing is narrowed or
    /// ordered by, and for nothing on the other tabs.
    #[test]
    fn the_filter_button_lights_for_the_tab_showing() {
        let mut filters = ItemFilters::default();
        assert!(!filters.narrowed());
        filters.worktrees.state = StateFilter::Closed;
        assert!(!filters.narrowed(), "Worktrees' own");
        filters.tab = SidebarTab::Worktrees;
        assert!(filters.narrowed());
        filters.worktrees.state = StateFilter::Any;
        filters.worktrees.view = WorktreeView::Recent;
        assert!(filters.narrowed(), "a view other than the first");
        filters.worktrees.view = WorktreeView::Worktrees;
        assert!(!filters.narrowed());
        filters.worktrees.recent.direction = Direction::Oldest;
        assert!(!filters.narrowed(), "the order of a view not showing");
        filters.tab = SidebarTab::Browse;
        filters.browse.state = StateFilter::Any;
        assert!(filters.narrowed());
        filters.browse.state = StateFilter::Open;
        filters.repository = Some("a/b".parse().unwrap());
        assert!(filters.narrowed(), "the repository, on every tab");
    }

    #[test]
    fn search_is_transient() {
        let filters = ItemFilters {
            query: "fence".into(),
            ..Default::default()
        };
        assert!(!filters.to_meta().contains("fence"));
        assert_eq!(ItemFilters::parse("query=fence").unwrap().query, "fence");
    }

    #[test]
    fn invalid_settings_and_malformed_repository_encoding_are_rejected() {
        for (setting, key) in [
            ("status=open", "status"),
            ("colour=red", "colour"),
            ("kinds=pr,tags", "kinds"),
            ("group=bogus", "group"),
            ("show_empty=maybe", "show_empty"),
            ("saved=yes", "saved"),
            ("unread=yes", "unread"),
            ("closed=maybe", "closed"),
            ("attention=maybe", "attention"),
            ("reason=bogus", "reason"),
            ("direction=sideways", "direction"),
            ("scope=reviewing", "scope"),
            ("tab=elsewhere", "tab"),
            ("browse=everything", "browse"),
            ("inbox=everything", "inbox"),
            ("worktrees=everything", "worktrees"),
            ("inbox_state=merged", "inbox_state"),
            ("browse_sort=last_opened", "browse_sort"),
            ("recent_direction=up", "recent_direction"),
            ("repository=local/%", "repository"),
            ("repository=%ZZ", "repository"),
            ("browse_repository=%FF", "browse_repository"),
            ("nonsense", "key=value"),
        ] {
            assert!(
                ItemFilters::parse(setting).unwrap_err().contains(key),
                "{setting}"
            );
        }
        let ignored_repo =
            ItemFilters::parse("tab=inbox;repository=bogus;query=keep;closed=1").unwrap();
        assert_eq!(ignored_repo.tab, SidebarTab::Inbox);
        assert_eq!(ignored_repo.repository, None);
        assert_eq!(ignored_repo.query, "keep");
        assert_eq!(ignored_repo.browse.state, StateFilter::Closed);
    }

    #[test]
    fn each_github_view_is_a_search() {
        let open = StateFilter::Open;
        let newest = Order::BROWSE;
        let none: &[RepoKey] = &[];
        let ab: RepoKey = "a/b".parse().unwrap();
        let local_notes: RepoKey = "local/notes".parse().unwrap();
        assert_eq!(
            BrowseView::ReviewRequested
                .query(None, none, open, newest)
                .as_deref(),
            Some("is:pr review-requested:@me is:open archived:false")
        );
        assert_eq!(
            BrowseView::Yours
                .query(None, none, StateFilter::Closed, newest)
                .as_deref(),
            Some("author:@me is:closed archived:false")
        );
        assert_eq!(
            BrowseView::Assigned
                .query(None, none, StateFilter::Any, newest)
                .as_deref(),
            Some("assignee:@me archived:false")
        );
        assert_eq!(
            BrowseView::Mentioned
                .query(Some(&ab), none, open, newest)
                .as_deref(),
            Some("mentions:@me repo:a/b is:open archived:false"),
            "any view narrows to a repository"
        );
        let oldest_created = Order {
            sort: ItemSort::Created,
            direction: Direction::Oldest,
        };
        assert_eq!(
            BrowseView::Yours
                .query(None, none, open, oldest_created)
                .as_deref(),
            Some("author:@me is:open archived:false sort:created-asc")
        );
        assert_eq!(
            BrowseView::Yours.query(Some(&local_notes), none, open, newest),
            None,
            "not on GitHub"
        );
    }

    /// All searches the repository picked, or every declared one on
    /// GitHub; with none, or more than a search holds, there is nothing
    /// to search.
    #[test]
    fn all_searches_the_declared_repositories() {
        let (declared, _) = fixture();
        let github = github_repositories(&declared);
        let open = StateFilter::Open;
        let slatedb: RepoKey = "slatedb/slatedb".parse().unwrap();
        assert_eq!(
            BrowseView::All
                .query(None, &github, open, Order::BROWSE)
                .as_deref(),
            Some("repo:criccomini/perch repo:slatedb/slatedb repo:x/empty is:open archived:false")
        );
        assert_eq!(
            BrowseView::All
                .query(Some(&slatedb), &github, open, Order::BROWSE)
                .as_deref(),
            Some("repo:slatedb/slatedb is:open archived:false")
        );
        assert_eq!(BrowseView::All.query(None, &[], open, Order::BROWSE), None);
        let many: Vec<RepoKey> = (0..20)
            .map(|n| format!("organisation/repository-{n}").parse().unwrap())
            .collect();
        assert!(BrowseView::All
            .query(None, &many, open, Order::BROWSE)
            .unwrap()
            .contains("repo:organisation/repository-19"));

        let mut filters = ItemFilters::default();
        assert_eq!(
            filters.browse_query(&github),
            None,
            "not while Browse is not showing"
        );
        filters.tab = SidebarTab::Browse;
        assert_eq!(
            filters.browse_query(&github).as_deref(),
            Some("repo:criccomini/perch repo:slatedb/slatedb repo:x/empty is:open archived:false"),
            "All is Browse's default"
        );
    }

    #[test]
    fn every_option_has_a_label_and_a_key_that_reads_back() {
        for value in SidebarTab::ALL {
            assert_eq!(SidebarTab::from_key(value.key()), Some(value));
            assert_eq!(value.to_string(), value.label());
        }
        for value in BrowseView::ALL {
            assert_eq!(BrowseView::from_key(value.key()), Some(value));
            assert_eq!(value.to_string(), value.label());
        }
        for value in InboxView::ALL {
            assert_eq!(InboxView::from_key(value.key()), Some(value));
            assert_eq!(value.to_string(), value.label());
        }
        for value in WorktreeView::ALL {
            assert_eq!(WorktreeView::from_key(value.key()), Some(value));
            assert_eq!(value.to_string(), value.label());
        }
        for value in StateFilter::ALL {
            assert_eq!(StateFilter::from_key(value.key()), Some(value));
            assert_eq!(value.to_string(), value.label());
        }
        for value in ItemSort::ALL {
            assert_eq!(ItemSort::from_key(value.key()), Some(value));
            assert_eq!(value.to_string(), value.label());
        }
        for value in Direction::ALL {
            assert_eq!(Direction::from_key(value.key()), Some(value));
            assert_eq!(value.to_string(), value.label());
        }
    }

    #[test]
    fn row_kinds_remain_readable() {
        let (_, items) = fixture();
        assert_eq!(RowKind::of(&items[0]), RowKind::PullRequest);
        assert_eq!(RowKind::of(&items[3]), RowKind::Issue);
        assert_eq!(RowKind::of(&items[5]), RowKind::Branch);
        assert_eq!(RowKind::PullRequest.letter(), 'P');
        assert_eq!(RowKind::Issue.letter(), 'I');
        assert_eq!(RowKind::Branch.letter(), 'B');
    }
}
