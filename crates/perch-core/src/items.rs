//! Items, and the repositories they belong to.
//!
//! An item is one record with three optional parts: a GitHub subject, a
//! checkout, and attention. Which parts are present decides what it looks
//! like and what opens when it is clicked. Nothing is stored as "a PR item"
//! or "an issue item": a worktree of your own becomes a pull request when
//! GitHub opens one on it, and it is the same row before and after.

use crate::RepoKey;
use std::path::PathBuf;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::model::SubjectState;
use crate::pulls::PullRequest;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Label {
    pub name: String,
    /// Six hex digits, as GitHub sends it.
    #[serde(default)]
    pub color: String,
}

/// A repository label offered in the picker.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LabelChoice {
    pub name: String,
    /// Six hex digits, as GitHub sends it.
    #[serde(default)]
    pub color: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// What Perch keeps of an issue.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Issue {
    pub number: u64,
    /// Canonical forge-scoped ID of the issue's description, which edits and
    /// reactions on it are keyed by, as they are for a discussion's
    /// description. `None` on a snapshot an older build kept until the cache
    /// reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_id: Option<crate::RemoteId>,
    /// Opaque forge-private handle used for issue-level mutations (e.g. subscribe)
    /// and for edits and reactions on the description. An older build kept
    /// it as `node_id`; the cache's schema 47 moves that key here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<crate::RemoteHandle>,
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// The reactions on the body, once read with the comments.
    #[serde(default)]
    pub reactions: crate::reactions::Reactions,
    /// Whether GitHub lets the reader edit the body, read with its
    /// reactions; false until they are.
    #[serde(default)]
    pub viewer_can_update: bool,
    /// `open` or `closed`.
    pub state: String,
    /// `completed`, `not_planned` or `duplicate`, for a closed issue.
    #[serde(default)]
    pub state_reason: Option<String>,
    #[serde(default)]
    pub author_login: String,
    #[serde(default)]
    pub author_avatar_url: String,
    #[serde(default)]
    pub labels: Vec<Label>,
    #[serde(default)]
    pub assignees: Vec<String>,
    #[serde(default)]
    pub comments: u32,
    /// When it was opened. Optional because a snapshot stored before this
    /// field existed has none.
    #[serde(default)]
    pub created_at: Option<Timestamp>,
    /// Optional web URL supplied by the forge when fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html_url: Option<String>,
    pub updated_at: Timestamp,
    #[serde(alias = "repo_full_name")]
    pub repo: RepoKey,
}

impl Issue {
    /// View key for the description: its `RemoteId`, as for a discussion's.
    pub fn target_key(&self) -> Option<&str> {
        crate::discussion::target_key(self.remote_id.as_ref())
    }

    /// True when `needle` is the description's `RemoteId`.
    pub fn matches_target(&self, needle: &str) -> bool {
        crate::discussion::matches_target(self.remote_id.as_ref(), needle)
    }

    pub fn is_open(&self) -> bool {
        self.state.eq_ignore_ascii_case("open")
    }

    /// Open, closed or not planned, as the sidebar's glyphs draw it.
    pub fn subject_state(&self) -> SubjectState {
        if self.is_open() {
            SubjectState::IssueOpen
        } else if matches!(
            self.state_reason.as_deref(),
            Some("not_planned" | "duplicate")
        ) {
            SubjectState::IssueNotPlanned
        } else {
            SubjectState::IssueClosed
        }
    }
}

/// What GitHub lets the reader do to an issue's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct IssueRights {
    pub close: bool,
    pub reopen: bool,
}

/// Why an issue is closed, as GitHub's Close issue menu offers it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
pub enum IssueCloseReason {
    /// Done, fixed or answered: GitHub's default.
    #[default]
    Completed,
    /// Won't be done.
    NotPlanned,
    /// The issue with this number asks the same.
    Duplicate(u64),
}

impl IssueCloseReason {
    /// The `state_reason` GitHub's REST API takes and answers with.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::NotPlanned => "not_planned",
            Self::Duplicate(_) => "duplicate",
        }
    }
}

/// The GitHub thing an item is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[allow(
    clippy::large_enum_variant,
    reason = "subjects are durable value snapshots and boxing one variant would ripple through the cache API"
)]
pub enum Subject {
    PullRequest(PullRequest),
    Issue(Issue),
}

impl Subject {
    pub fn key(&self) -> crate::SubjectKey {
        crate::SubjectKey::new(self.repo().clone(), self.kind(), self.number())
    }

    pub fn number(&self) -> u64 {
        match self {
            Subject::PullRequest(pr) => pr.number,
            Subject::Issue(i) => i.number,
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Subject::PullRequest(pr) => &pr.title,
            Subject::Issue(i) => &i.title,
        }
    }

    /// `pr` or `issue`: the column value.
    pub fn kind(&self) -> SubjectKind {
        match self {
            Subject::PullRequest(_) => SubjectKind::PullRequest,
            Subject::Issue(_) => SubjectKind::Issue,
        }
    }

    pub fn is_open(&self) -> bool {
        match self {
            Subject::PullRequest(pr) => pr.is_open(),
            Subject::Issue(i) => i.is_open(),
        }
    }

    /// The state as the sidebar's glyphs draw it.
    pub fn subject_state(&self) -> SubjectState {
        match self {
            Subject::PullRequest(pr) => pr.subject_state(),
            Subject::Issue(i) => i.subject_state(),
        }
    }

    /// The repository the subject lives in on GitHub. For a pull request
    /// opened from a fork this is the upstream, whichever repository the
    /// item's checkout is of.
    pub fn repo(&self) -> &RepoKey {
        match self {
            Subject::PullRequest(pr) => &pr.repo,
            Subject::Issue(i) => &i.repo,
        }
    }

    pub fn updated_at(&self) -> Option<Timestamp> {
        match self {
            Subject::PullRequest(pr) => pr.updated_at,
            Subject::Issue(i) => Some(i.updated_at),
        }
    }
}

/// The two kinds of subject an item can have.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum SubjectKind {
    PullRequest,
    Issue,
}

impl SubjectKind {
    /// The native number shown in links, prompts and the review UI.
    pub fn reference(self, forge: Option<crate::ForgeKind>, number: u64) -> String {
        let sigil = match self {
            Self::PullRequest => forge.map_or("#", |kind| kind.descriptor().change_request_sigil),
            Self::Issue => "#",
        };
        format!("{sigil}{number}")
    }

    pub fn column(self) -> &'static str {
        match self {
            SubjectKind::PullRequest => "pr",
            SubjectKind::Issue => "issue",
        }
    }
}

/// A branch checked out somewhere on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Checkout {
    pub branch: String,
    /// What the diff is taken against.
    pub base_ref: String,
    pub head_sha: String,
    pub path: PathBuf,
    /// Under Perch's store, so Perch may remove it. A checkout under one of
    /// the reader's roots is never touched.
    pub owned: bool,
    /// False while archived, or when a root's worktree has gone.
    pub on_disk: bool,
    /// Lines added and removed against the base, for the row. Filled by
    /// the root scan; `None` until then.
    pub churn: Option<(u32, u32)>,
    /// The head at the previous open, which "Since you last looked" diffs
    /// from. Set from `head_sha` when the item is opened, before `head_sha`
    /// is refreshed; `None` until the item has been opened once.
    pub last_seen_head: Option<String>,
    /// The repository an owned checkout was added from when that is one
    /// of the reader's roots rather than Perch's bare clone: where its
    /// branch lives, and where removing it prunes. `None` for the bare
    /// clone, and for a checkout that is not owned.
    pub source: Option<PathBuf>,
    /// How the checkout's head stood against its pull request's the last
    /// time both commits were here to count: set by the root scan and by
    /// opening the item. Read through `Item::divergence`, which checks it
    /// still describes the two heads the row has now.
    pub divergence: Option<Divergence>,
}

/// Commits on one head and not the other, counted in the checkout's
/// repository for a pair of heads.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Divergence {
    /// The checkout's head the counts were taken at.
    pub head: String,
    /// The pull request's head they were taken against.
    pub pr_head: String,
    /// Commits on the checkout that the pull request doesn't have.
    pub ahead: u32,
    /// Commits on the pull request that the checkout doesn't have.
    pub behind: u32,
}

/// An item whose checkout and open pull request are at different
/// commits. The counts are `None` when the pull request's head isn't in
/// the checkout's repository, or hasn't been counted for these heads yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Diverged {
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
}

impl Diverged {
    /// What the Branch row and the bylines say: `3 unpushed`,
    /// `2 behind PR`, both, or that the pull request's head isn't here.
    pub fn label(&self) -> String {
        match (self.ahead, self.behind) {
            (Some(ahead), Some(behind)) if ahead > 0 && behind > 0 => {
                format!("{ahead} unpushed \u{b7} {behind} behind PR")
            }
            (Some(ahead), Some(_)) if ahead > 0 => format!("{ahead} unpushed"),
            (Some(_), Some(behind)) if behind > 0 => format!("{behind} behind PR"),
            _ => "PR head not fetched".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Item {
    pub id: String,
    /// The repository the item is in, which is what the sidebar sections
    /// over: `owner/repo` on GitHub, `local/<name>` for one with no GitHub
    /// remote. For a checkout under a root this is its `[[repo]]`'s
    /// identity, the repository its GitHub remote names with `upstream`
    /// before `origin`, so a branch in a fork of a repository is that
    /// repository's, and its pull request there attaches to it.
    #[serde(alias = "repo_full_name")]
    pub repo: RepoKey,
    pub subject: Option<Subject>,
    pub checkout: Option<Checkout>,
    /// The issue or item this was cut from.
    pub from_item_id: Option<String>,
    /// A name of the reader's own, from Rename.
    pub name: Option<String>,
    /// Local title and description seeded from the item or prompt that
    /// started the worktree, or edited in place.
    pub worktree_title: Option<String>,
    pub worktree_description: Option<String>,
    pub pinned_at: Option<Timestamp>,
    pub archived_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub last_opened_at: Timestamp,
}

impl Item {
    /// A fresh item with nothing set but what is given.
    pub fn new(repo: &RepoKey, now: Timestamp) -> Self {
        Self {
            id: crate::comments::new_id(),
            repo: repo.clone(),
            subject: None,
            checkout: None,
            from_item_id: None,
            name: None,
            worktree_title: None,
            worktree_description: None,
            pinned_at: None,
            archived_at: None,
            created_at: now,
            last_opened_at: now,
        }
    }

    /// The repository serving the subject and its attached media. A checkout
    /// without a remote subject uses its own repository.
    pub fn subject_repo(&self) -> &RepoKey {
        self.subject.as_ref().map_or(&self.repo, Subject::repo)
    }

    /// The name, else the subject's title, else the branch.
    pub fn title(&self) -> &str {
        if let Some(name) = self.name.as_deref().filter(|n| !n.trim().is_empty()) {
            return name;
        }
        self.given_title()
    }

    /// The title before any Rename.
    pub fn given_title(&self) -> &str {
        match (&self.subject, &self.checkout) {
            (Some(s), _) => s.title(),
            (None, Some(c)) => self
                .worktree_title
                .as_deref()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or(&c.branch),
            (None, None) => "",
        }
    }

    pub fn pull_request(&self) -> Option<&PullRequest> {
        match &self.subject {
            Some(Subject::PullRequest(pr)) => Some(pr),
            _ => None,
        }
    }

    pub fn issue(&self) -> Option<&Issue> {
        match &self.subject {
            Some(Subject::Issue(i)) => Some(i),
            _ => None,
        }
    }

    pub fn branch(&self) -> Option<&str> {
        self.checkout.as_ref().map(|c| c.branch.as_str())
    }

    pub fn is_archived(&self) -> bool {
        self.archived_at.is_some()
    }

    pub fn is_pinned(&self) -> bool {
        self.pinned_at.is_some()
    }

    /// The subject is closed or merged.
    pub fn is_closed(&self) -> bool {
        self.subject.as_ref().is_some_and(|s| !s.is_open())
    }

    /// Not archived, and the subject open or absent.
    pub fn is_active(&self) -> bool {
        !self.is_archived() && !self.is_closed()
    }

    /// The subject's own activity. For a checkout-only item, when it was
    /// made.
    pub fn last_activity(&self) -> Timestamp {
        let subject = self.subject.as_ref().and_then(Subject::updated_at);
        [subject, Some(self.created_at)]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(self.created_at)
    }

    /// Whether the checkout and the open pull request are at different
    /// commits, and by how much when that has been counted. `None` when
    /// they match, when either head is unknown, and on an item with no
    /// checkout or no open pull request.
    pub fn divergence(&self) -> Option<Diverged> {
        let checkout = self.checkout.as_ref()?;
        let pr = self
            .pull_request()
            .filter(|pr| pr.is_open() && !pr.merged)?;
        if checkout.head_sha.is_empty()
            || pr.head_sha.is_empty()
            || checkout.head_sha == pr.head_sha
        {
            return None;
        }
        let counted = checkout
            .divergence
            .as_ref()
            .filter(|d| d.head == checkout.head_sha && d.pr_head == pr.head_sha);
        Some(Diverged {
            ahead: counted.map(|d| d.ahead),
            behind: counted.map(|d| d.behind),
        })
    }

    /// Whether the record is one the cache will take: a subject, a checkout,
    /// or both, never neither.
    pub fn is_valid(&self) -> bool {
        self.subject.is_some() || self.checkout.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn item() -> Item {
        Item::new(
            &RepoKey::github("criccomini/perch").unwrap(),
            at("2026-09-18T10:00:00Z"),
        )
    }

    #[test]
    fn the_title_prefers_a_name_then_the_subject_then_the_branch() {
        let mut i = item();
        i.checkout = Some(Checkout {
            branch: "perch/issue-42".into(),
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
        assert_eq!(i.title(), "perch/issue-42");
        i.worktree_title = Some("   ".into());
        assert_eq!(
            i.given_title(),
            "perch/issue-42",
            "a blank worktree title falls back to the branch"
        );
        i.worktree_title = Some("Prompt title".into());
        assert_eq!(i.title(), "Prompt title");
        assert_eq!(i.given_title(), "Prompt title");
        i.subject = Some(Subject::Issue(Issue {
            viewer_can_update: false,
            number: 42,
            remote_id: None,
            handle: None,
            title: "Fence the manifest".into(),
            body: String::new(),
            reactions: Default::default(),
            state: "open".into(),
            state_reason: None,
            author_login: "a".into(),
            author_avatar_url: String::new(),
            labels: vec![],
            assignees: vec![],
            comments: 0,
            created_at: None,
            html_url: None,
            updated_at: at("2026-09-18T10:00:00Z"),
            repo: RepoKey::parse_identity("criccomini/perch").unwrap(),
        }));
        assert_eq!(i.title(), "Fence the manifest");
        i.name = Some("the fence one".into());
        assert_eq!(i.title(), "the fence one");
        assert_eq!(i.given_title(), "Fence the manifest");
        i.name = Some("   ".into());
        assert_eq!(i.title(), "Fence the manifest", "a blank name is no name");
    }

    fn pr_with_checkout(checkout_head: &str, pr_head: &str) -> Item {
        let mut i = item();
        i.checkout = Some(Checkout {
            branch: "fix".into(),
            base_ref: "main".into(),
            head_sha: checkout_head.into(),
            path: "/x".into(),
            owned: false,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        let pr: PullRequest = serde_json::from_value(serde_json::json!({
            "number": 7, "title": "t", "html_url": "", "author_login": "a",
            "author_avatar_url": "", "head_sha": pr_head, "head_ref": "fix",
            "base_sha": "", "base_ref": "main", "draft": false, "merged": false,
            "state": "open", "additions": 0, "deletions": 0, "changed_files": 0,
            "repo_full_name": "criccomini/perch"
        }))
        .unwrap();
        i.subject = Some(Subject::PullRequest(pr));
        i
    }

    #[test]
    fn cached_pull_requests_keep_distinct_checkout_base_and_fork_identities() {
        let mut item = pr_with_checkout("h", "h");
        item.repo = RepoKey::new("ghe.example", "Fork/Project").unwrap();
        let mut old = serde_json::to_value(&item).unwrap();
        let row = old.as_object_mut().unwrap();
        let name = row.remove("repo").unwrap();
        row.insert("repo_full_name".into(), name);
        let pr = row.get_mut("subject").unwrap().as_object_mut().unwrap();
        pr.remove("repo");
        pr.remove("head_repo");
        pr.insert(
            "repo_full_name".into(),
            serde_json::json!("ghe.example/Upstream/Project"),
        );
        pr.insert(
            "head_repo_full_name".into(),
            serde_json::json!({"host":"GHE.Example", "path":"Fork/Project"}),
        );
        let restored: Item = serde_json::from_value(old).unwrap();
        let pull = restored.pull_request().unwrap();
        assert_eq!(restored.repo, *pull.head_repo.as_ref().unwrap());
        assert_eq!(
            restored.subject_repo().display_name(),
            "ghe.example/Upstream/Project"
        );
        assert_ne!(restored.repo, pull.repo);
        let encoded = serde_json::to_value(&restored).unwrap();
        assert_eq!(encoded["repo"], "ghe.example/Fork/Project");
        assert_eq!(encoded["subject"]["repo"], "ghe.example/Upstream/Project");
        assert_eq!(encoded["subject"]["head_repo"], "ghe.example/Fork/Project");
    }

    #[test]
    fn divergence_is_counted_only_for_the_heads_the_row_has_now() {
        assert_eq!(pr_with_checkout("h", "h").divergence(), None);
        let mut i = pr_with_checkout("h2", "h1");
        assert_eq!(
            i.divergence(),
            Some(Diverged {
                ahead: None,
                behind: None
            })
        );
        assert_eq!(i.divergence().unwrap().label(), "PR head not fetched");
        i.checkout.as_mut().unwrap().divergence = Some(Divergence {
            head: "h2".into(),
            pr_head: "h1".into(),
            ahead: 3,
            behind: 0,
        });
        assert_eq!(i.divergence().unwrap().label(), "3 unpushed");
        // A count for heads the row no longer has is not used.
        i.checkout.as_mut().unwrap().head_sha = "h3".into();
        assert_eq!(i.divergence().unwrap().label(), "PR head not fetched");
        // No open pull request, nothing to diverge from.
        if let Some(Subject::PullRequest(pr)) = &mut i.subject {
            pr.merged = true;
        }
        assert_eq!(i.divergence(), None);
        i.subject = None;
        assert_eq!(i.divergence(), None);
    }

    #[test]
    fn the_divergence_label_names_each_side() {
        let label = |ahead, behind| {
            Diverged {
                ahead: Some(ahead),
                behind: Some(behind),
            }
            .label()
        };
        assert_eq!(label(3, 0), "3 unpushed");
        assert_eq!(label(0, 2), "2 behind PR");
        assert_eq!(label(3, 2), "3 unpushed \u{b7} 2 behind PR");
    }

    #[test]
    fn closed_means_the_subject_is_closed() {
        let mut i = item();
        i.subject = Some(Subject::Issue(Issue {
            viewer_can_update: false,
            number: 1,
            remote_id: None,
            handle: None,
            title: "t".into(),
            body: String::new(),
            reactions: Default::default(),
            state: "closed".into(),
            state_reason: Some("completed".into()),
            author_login: String::new(),
            author_avatar_url: String::new(),
            labels: vec![],
            assignees: vec![],
            comments: 0,
            created_at: None,
            html_url: None,
            updated_at: at("2026-09-18T10:00:00Z"),
            repo: RepoKey::parse_identity("org/r").unwrap(),
        }));
        assert!(i.is_closed());
        assert!(!i.is_active());
        let mut j = item();
        j.checkout = Some(Checkout {
            branch: "b".into(),
            base_ref: "main".into(),
            head_sha: "h".into(),
            path: "/x".into(),
            owned: false,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            source: None,
            divergence: None,
        });
        assert!(j.is_active());
        j.archived_at = Some(at("2026-09-18T12:00:00Z"));
        assert!(j.is_archived());
        assert!(!j.is_active());
    }

    #[test]
    fn a_subject_serialises_with_its_kind() {
        let s = Subject::Issue(Issue {
            viewer_can_update: false,
            number: 7,
            remote_id: None,
            handle: None,
            title: "t".into(),
            body: "b".into(),
            reactions: Default::default(),
            state: "open".into(),
            state_reason: None,
            author_login: "a".into(),
            author_avatar_url: String::new(),
            labels: vec![Label {
                name: "bug".into(),
                color: "d73a4a".into(),
            }],
            assignees: vec!["chris".into()],
            comments: 2,
            created_at: None,
            html_url: None,
            updated_at: at("2026-09-18T10:00:00Z"),
            repo: RepoKey::parse_identity("org/r").unwrap(),
        });
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("\"kind\":\"issue\""));
        assert_eq!(serde_json::from_str::<Subject>(&json).unwrap(), s);
    }
}
