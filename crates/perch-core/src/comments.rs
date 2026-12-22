//! Comment threads anchored to lines of a worktree, and the agent runs
//! that answer in them.
//!
//! Shaped like GitHub's review threads on purpose: `side` and `start_line`
//! are its names, and a review thread fetched from GitHub sits in the same
//! list with the same anchor type, told apart by `origin`. Nothing here
//! fetches or posts one; `project_review_threads` turns a fetched discussion
//! into threads, and the cache keeps them.
//!
//! `CommentThread` rather than `Thread`: that word is the notification.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::discussion::{Discussion, ReviewComment};
use crate::reactions::Reactions;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ThreadOrigin {
    /// Perch's own. The truth; nothing replaces it.
    Local,
    /// A comment or draft for the repository’s forge.
    #[serde(rename = "GitHub", alias = "Remote")]
    Remote,
}

impl ThreadOrigin {
    pub fn name(self) -> &'static str {
        match self {
            ThreadOrigin::Local => "local",
            ThreadOrigin::Remote => "github",
        }
    }

    fn parse(s: &str) -> Self {
        if s == "github" {
            ThreadOrigin::Remote
        } else {
            ThreadOrigin::Local
        }
    }
}

/// Which file a line number counts in: the old one or the new one.
///
/// Shared with GitHub's review comments, whose `side` is the same two
/// words. Serialised as `left` and `right`, the column values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
}

impl Side {
    pub fn name(self) -> &'static str {
        match self {
            Side::Left => "left",
            Side::Right => "right",
        }
    }

    fn parse(s: &str) -> Self {
        if s == "left" {
            Side::Left
        } else {
            Side::Right
        }
    }
}

/// Lines a thread is about.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Anchor {
    pub path: String,
    /// Inclusive, one-based, in the file on `side`.
    pub start_line: u32,
    /// Inclusive; equal to `start_line` for one line.
    pub line: u32,
    pub side: Side,
    /// The head the lines were read at.
    pub commit_sha: String,
}

impl Anchor {
    /// `src/x.rs:41–58`, or `src/x.rs:41`, with ` (base)` after lines of
    /// the base's side, whose numbers are the old file's.
    pub fn label(&self) -> String {
        let lines = if self.start_line == self.line {
            format!("{}:{}", self.path, self.line)
        } else {
            format!("{}:{}\u{2013}{}", self.path, self.start_line, self.line)
        };
        match self.side {
            Side::Right => lines,
            Side::Left => format!("{lines} (base)"),
        }
    }
}

/// Forge-authoritative thread state and resolve handle.
///
/// Present only when a fetch included authoritative thread resolution state
/// (e.g. GitHub GraphQL or GitLab discussion metadata); absent on REST-only
/// refreshes so cached resolution state and `resolve_handle` are never clobbered.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ThreadRemoteState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve_handle: Option<crate::RemoteHandle>,
    pub outdated: bool,
    pub resolved: bool,
    pub can_resolve: bool,
}

/// Remote identity and handles attached to a projected [`CommentThread`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RemoteThread {
    /// Thread's canonical `RemoteId`, equal to `root_comment_id`.
    pub id: crate::RemoteId,
    /// Canonical `RemoteId` of the thread's root comment.
    pub root_comment_id: crate::RemoteId,
    /// Opaque handle consumed by the owning forge when replying to this thread.
    /// `None` for a thread kept without one, such as a row whose handle
    /// schema 47 cleared or one whose forge named none: the engine reads the
    /// item again before replying, and never replies by the thread's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_handle: Option<crate::RemoteHandle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_state: Option<ThreadRemoteState>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CommentThread {
    /// Durable Perch row ID, including pre-v44 IDs retained during upgrade.
    pub id: String,
    pub worktree_id: String,
    pub origin: ThreadOrigin,
    /// Remote identity, reply handle, and optional authoritative thread state.
    /// `None` for Perch's own threads and for a remote draft not yet posted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteThread>,
    /// `None` for a thread about the worktree as a whole.
    pub anchor: Option<Anchor>,
    /// The file changed after the anchor was made; the lines may have moved.
    pub outdated: bool,
    pub resolved: bool,
    /// Whether the forge lets the reader resolve the thread and unresolve it.
    pub can_resolve: bool,
    pub created_at: Timestamp,
    pub messages: Vec<CommentMessage>,
}

impl CommentThread {
    /// The session id of the last run that finished, which a follow-up
    /// resumes. `None` means start over with the history folded in.
    ///
    /// A session belongs to the backend that made it, so the last finished
    /// run only counts when it ran on `backend`. Switching backends
    /// mid-thread starts over rather than looking for an older run of the
    /// right kind, because the history since that run would be lost.
    pub fn resumable_session(&self, backend: &str) -> Option<String> {
        self.resumable_run(backend)
            .and_then(|r| r.session_id.clone())
    }

    /// The run [`resumable_session`](Self::resumable_session) continues,
    /// by the same rule, so what it recorded comes with its session.
    pub fn resumable_run(&self, backend: &str) -> Option<&RunRecord> {
        self.messages
            .iter()
            .rev()
            .filter_map(|m| m.run.as_deref())
            .find(|r| r.status == RunStatus::Completed)
            .filter(|r| r.backend == backend && r.session_id.is_some())
    }

    /// [`resumable_run`](Self::resumable_run), when it was of `mode`: a
    /// session begun as a question was told not to change a file, and
    /// one begun as work was told it may, so neither is continued as the
    /// other.
    pub fn resumable_run_in(&self, backend: &str, mode: RunMode) -> Option<&RunRecord> {
        self.resumable_run(backend).filter(|r| r.mode == mode)
    }

    /// The mode of the thread's latest run, which a follow-up starts on.
    pub fn last_mode(&self) -> Option<RunMode> {
        self.messages
            .iter()
            .rev()
            .find_map(|m| m.run.as_deref())
            .map(|r| r.mode)
    }

    pub fn running_run(&self) -> Option<&RunRecord> {
        self.messages
            .iter()
            .filter_map(|m| m.run.as_deref())
            .find(|r| r.status.is_active())
    }

    /// Whether the thread is GitHub's, posted or not yet.
    pub fn is_github_bound(&self) -> bool {
        self.origin == ThreadOrigin::Remote
    }

    /// Whether anything in the thread went to GitHub, or is going.
    pub fn has_github_message(&self) -> bool {
        self.messages
            .iter()
            .any(|m| m.origin == ThreadOrigin::Remote)
    }

    /// Whether the thread is on the remote forge, so that resolving it is remote.
    /// One on its way there with a draft is not yet.
    pub fn on_github(&self) -> bool {
        self.remote.is_some()
    }

    /// The handle the remote forge resolves the thread by, when it gave
    /// one: none on a thread not on the forge, or kept without its state.
    pub fn resolve_handle(&self) -> Option<&crate::RemoteHandle> {
        self.remote
            .as_ref()?
            .remote_state
            .as_ref()?
            .resolve_handle
            .as_ref()
    }

    /// Whether the reader can resolve the thread, or unresolve it. One on
    /// the remote forge resolves there, where the forge said they may and
    /// provided a resolve handle; any other resolves in Perch.
    pub fn resolvable(&self) -> bool {
        !self.on_github() || (self.can_resolve && self.resolve_handle().is_some())
    }

    /// Whether the thread is on the remote forge, the forge said the reader
    /// may resolve it, and it was kept without the handle to resolve it by,
    /// as an upgrade leaves one until the item is read again: the engine
    /// reads the item again before resolving it.
    pub fn lacks_resolve_handle(&self) -> bool {
        self.on_github() && self.can_resolve && self.resolve_handle().is_none()
    }

    /// Whether the reader may ask to resolve the thread, or unresolve it:
    /// `resolvable`, or one the forge said they may resolve that was kept
    /// without the handle to resolve it by, as an upgrade leaves one until
    /// the item is read again. The engine reads it again before resolving.
    pub fn may_resolve(&self) -> bool {
        !self.on_github()
            || (self.can_resolve
                && self
                    .remote
                    .as_ref()
                    .is_some_and(|r| r.remote_state.is_some()))
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Author {
    User,
    Agent {
        backend: String,
        model: String,
    },
    #[serde(rename = "GitHubUser", alias = "RemoteUser")]
    RemoteUser(String),
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CommentMessage {
    pub id: String,
    pub thread_id: String,
    /// Where the message went: to the remote forge, or to an agent and so to no one
    /// else.
    pub origin: ThreadOrigin,
    pub author: Author,
    pub body: String,
    pub created_at: Timestamp,
    /// An agent's answer carries the run that produced it. A user's
    /// question carries the run that is answering it while it runs, so
    /// the thread has somewhere to show the steps before there is an
    /// answer.
    pub run: Option<Box<RunRecord>>,
    /// Canonical forge-scoped ID of this comment; `None` until it is posted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_id: Option<crate::RemoteId>,
    /// Forge-private opaque handle used for mutations and reactions on this comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<crate::RemoteHandle>,
    /// Where the comment is on the remote forge.
    pub html_url: Option<String>,
    /// The hunk a review comment was left on, as the forge shows it, for
    /// when the lines are not in the checkout.
    pub diff_hunk: Option<String>,
    /// The reactions on a comment from the remote forge. Empty on Perch's own.
    pub reactions: Reactions,
}

impl CommentMessage {
    /// The reader's message to the remote forge that has not been posted yet.
    pub fn is_draft(&self) -> bool {
        self.origin == ThreadOrigin::Remote
            && self.author == Author::User
            && self.remote_id.is_none()
    }

    /// A message no one on the remote forge can see.
    pub fn is_private(&self) -> bool {
        self.origin == ThreadOrigin::Local
    }

    /// True when `needle` is non-empty and is this message's `RemoteId`,
    /// the key a view names a remote comment by.
    pub fn matches_target(&self, needle: &str) -> bool {
        crate::discussion::matches_target(self.remote_id.as_ref(), needle)
    }

    /// A comment that is on the remote forge.
    pub fn from_github(&self) -> bool {
        self.origin == ThreadOrigin::Remote && self.remote_id.is_some()
    }
}

/// The key for a remote row: by its `RemoteId`, or, on a row read without
/// one, by its number.
fn comment_row_id(item_id: &str, remote_id: Option<&crate::RemoteId>, fallback_id: u64) -> String {
    match remote_id {
        Some(id) => remote_row_id(item_id, id),
        None => format!("remote:{}:{item_id}:{fallback_id}", item_id.len()),
    }
}

/// The review threads of a discussion as `CommentThread`s: each root
/// comment with its replies under it, in time order, threads in the order
/// their roots were left. A reply names the first comment of its thread,
/// but a chain is followed all the same, and a reply whose parent is
/// missing starts a thread of its own. Comments of a review still pending
/// on github.com are the viewer's own unfinished review and are left out.
///
/// The thread's anchor is the root's line, or the line it was left on when
/// the head no longer has it, and the commit likewise; a root that names
/// no commit is anchored at `fallback_head_sha`. What GitHub says of the
/// thread's state wins; without it, a root with no head line is outdated
/// and nothing is resolved.
pub fn project_review_threads(
    discussion: &Discussion,
    item_id: &str,
    fallback_head_sha: &str,
    file_anchor: impl for<'a> Fn(&'a ReviewComment, &str) -> Option<(Anchor, &'a str)>,
) -> Vec<CommentThread> {
    let pending: Vec<u64> = discussion
        .reviews
        .iter()
        .filter(|r| r.state == "PENDING")
        .map(|r| r.id)
        .collect();
    let comments: Vec<&ReviewComment> = discussion
        .review_comments
        .iter()
        .filter(|c| {
            !c.pull_request_review_id
                .is_some_and(|id| pending.contains(&id))
        })
        .collect();

    let roots = crate::discussion::review_comment_roots(comments.iter().copied());
    let root_of = |c: &ReviewComment| roots[&c.id];

    let mut root_row_ids = std::collections::HashMap::new();
    let mut threads: Vec<CommentThread> = comments
        .iter()
        .filter(|c| root_of(c) == c.id)
        .map(|root| {
            let root_remote_id = root.remote_id.clone();
            let thread_id = comment_row_id(item_id, root_remote_id.as_ref(), root.id);
            root_row_ids.insert(root.id, (thread_id.clone(), root_remote_id.clone()));

            let state = discussion
                .review_threads
                .iter()
                .find(|s| s.root_comment_id == root.id);
            let at_head = root.line.is_some();
            let line = root.line.or(root.original_line);
            let on_file = match line {
                None => file_anchor(root, fallback_head_sha),
                Some(_) => None,
            };
            let anchor = line.map(|line| {
                let start_line = if at_head {
                    root.start_line
                } else {
                    root.original_start_line
                };
                let commit = if at_head {
                    &root.commit_id
                } else {
                    &root.original_commit_id
                };
                Anchor {
                    path: root.path.clone(),
                    start_line: start_line.unwrap_or(line) as u32,
                    line: line as u32,
                    side: root.side,
                    commit_sha: if commit.is_empty() {
                        fallback_head_sha.to_string()
                    } else {
                        commit.clone()
                    },
                }
            });
            let mut message = remote_message(item_id, &thread_id, root);
            if let Some((_, body)) = &on_file {
                message.body = body.to_string();
            }
            // A forge that sent no state for the thread, as a read over
            // GitHub's REST API alone does, may name what a reply goes by on
            // the root. Without either, the thread is kept with no reply
            // handle, and the engine reads it again before replying.
            let remote = root_remote_id.map(|id| RemoteThread {
                reply_handle: state
                    .and_then(|s| s.handle.clone())
                    .or_else(|| root.reply_handle.clone()),
                id: id.clone(),
                root_comment_id: id,
                remote_state: state.map(|s| ThreadRemoteState {
                    resolve_handle: s.handle.clone(),
                    outdated: s.outdated,
                    resolved: s.resolved,
                    can_resolve: s.can_resolve,
                }),
            });
            CommentThread {
                id: thread_id,
                worktree_id: item_id.to_string(),
                origin: ThreadOrigin::Remote,
                remote,
                outdated: state.map_or(!at_head && on_file.is_none(), |s| s.outdated),
                anchor: anchor.or(on_file.map(|(anchor, _)| anchor)),
                resolved: state.is_some_and(|s| s.resolved),
                can_resolve: state.is_some_and(|s| s.can_resolve),
                created_at: root.created_at,
                messages: vec![message],
            }
        })
        .collect();
    for c in comments.iter().filter(|c| root_of(c) != c.id) {
        let root = root_of(c);
        if let Some((thread_id, _)) = root_row_ids.get(&root) {
            if let Some(t) = threads.iter_mut().find(|t| &t.id == thread_id) {
                t.messages.push(remote_message(item_id, thread_id, c));
            }
        }
    }
    project_conversation_threads(discussion, item_id, &mut threads);
    for t in &mut threads {
        t.messages[1..].sort_by_key(|m| m.created_at);
    }
    threads.sort_by_key(|t| t.created_at);
    threads
}

/// A forge may expose resolvable conversations away from the diff. Keep
/// ordinary issue notes in the conversation view and give the threaded ones
/// the same durable reply and resolution handles as inline comments.
fn project_conversation_threads(
    discussion: &Discussion,
    item: &str,
    threads: &mut Vec<CommentThread>,
) {
    for state in &discussion.review_threads {
        let Some(root) = discussion.comments.iter().find(|note| {
            note.id == state.root_comment_id
                && (state.note_ids.contains(&note.id)
                    || (note.remote_id.is_some() && state.remote_id == note.remote_id))
        }) else {
            continue;
        };
        let Some(root_remote_id) = root.remote_id.clone().or_else(|| state.remote_id.clone())
        else {
            continue;
        };
        let reply_handle = state.handle.clone();
        let thread_id = remote_row_id(item, &root_remote_id);
        let remote = RemoteThread {
            id: root_remote_id.clone(),
            root_comment_id: root_remote_id.clone(),
            reply_handle,
            remote_state: Some(ThreadRemoteState {
                resolve_handle: state.handle.clone(),
                outdated: false,
                resolved: state.resolved,
                can_resolve: state.can_resolve,
            }),
        };
        let thread = match threads.iter_mut().find(|t| t.id == thread_id) {
            Some(t) => t,
            None => {
                threads.push(CommentThread {
                    id: thread_id.clone(),
                    worktree_id: item.to_string(),
                    origin: ThreadOrigin::Remote,
                    remote: Some(remote),
                    anchor: None,
                    outdated: false,
                    resolved: state.resolved,
                    can_resolve: state.can_resolve,
                    created_at: root.created_at,
                    messages: Vec::new(),
                });
                threads.last_mut().unwrap()
            }
        };
        for note in discussion
            .comments
            .iter()
            .filter(|note| note.id == state.root_comment_id || state.note_ids.contains(&note.id))
        {
            let Some(note_remote_id) = note.remote_id.clone() else {
                continue;
            };
            if thread
                .messages
                .iter()
                .any(|m| m.remote_id.as_ref() == Some(&note_remote_id))
            {
                continue;
            }
            let message_handle = note.handle.clone();
            let message = CommentMessage {
                id: remote_row_id(item, &note_remote_id),
                thread_id: thread_id.clone(),
                origin: ThreadOrigin::Remote,
                author: Author::RemoteUser(note.user.clone()),
                body: note.body.clone(),
                created_at: note.created_at,
                run: None,
                remote_id: Some(note_remote_id),
                handle: message_handle,
                html_url: Some(note.html_url.clone()).filter(|url| !url.is_empty()),
                diff_hunk: None,
                reactions: note.reactions.clone(),
            };
            if note.id == root.id {
                thread.messages.insert(0, message)
            } else {
                thread.messages.push(message)
            }
        }
    }
}

/// Recover the line range and message from a Perch file comment. The caller
/// supplies the forge's blob URL prefix for this comment's own repository.
pub fn anchor_from_permalink<'a>(
    c: &'a ReviewComment,
    fallback_head_sha: &str,
    blob_prefix: &str,
) -> Option<(Anchor, &'a str)> {
    if c.line.is_some() || c.original_line.is_some() {
        return None;
    }
    let body = c.body.trim_start();
    let (link, rest) = body.split_once('\n').unwrap_or((body, ""));
    let link = link.trim_end().strip_prefix(blob_prefix)?;
    let (resource, fragment) = link.split_once('#')?;
    let (commit, path, lines) = if blob_prefix.ends_with("/browse/") {
        let (path, commit) = resource.split_once("?at=")?;
        (commit, path, fragment)
    } else {
        let (commit, path) = resource.split_once('/')?;
        let lines = if blob_prefix.ends_with("/src/") {
            fragment.strip_prefix("lines-")?
        } else {
            fragment.strip_prefix('L')?
        };
        (commit, path, lines)
    };
    if path != encoded_file_path(&c.path) || commit.is_empty() || commit.contains(['/', '?', '&']) {
        return None;
    }
    let (start_line, line) = match lines.split_once('-') {
        Some((start, end)) => (
            start.parse().ok()?,
            end.strip_prefix('L').unwrap_or(end).parse().ok()?,
        ),
        None => {
            let line = lines.parse().ok()?;
            (line, line)
        }
    };
    if start_line == 0 || start_line > line {
        return None;
    }
    let head = [c.original_commit_id.as_str(), c.commit_id.as_str()]
        .into_iter()
        .find(|sha| !sha.is_empty());
    let side = match head {
        Some(head) if head != commit => Side::Left,
        _ => Side::Right,
    };
    let anchor = Anchor {
        path: c.path.clone(),
        start_line,
        line,
        side,
        commit_sha: head.unwrap_or(fallback_head_sha).to_string(),
    };
    Some((anchor, rest.trim_start_matches(['\r', '\n'])))
}

/// `path` as a URL's path: each part percent-encoded, the slashes kept.
pub fn encoded_file_path(path: &str) -> String {
    const PART: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    path.split('/')
        .map(|part| percent_encoding::utf8_percent_encode(part, PART).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

/// The key a row for a remote comment or thread is kept under when it is
/// first seen: its item and its whole `RemoteId`, which nothing reads back.
///
/// A key is only a key. The cache finds a row it already keeps by its
/// `RemoteId` and keeps that row's key, so a row an older build kept under
/// the comment's number alone keeps that key, with the drafts, runs and
/// findings that point at it.
pub fn remote_row_id(item_id: &str, remote_id: &crate::RemoteId) -> String {
    format!("remote:{}:{item_id}:{}", item_id.len(), remote_id.as_str())
}

fn remote_message(item_id: &str, thread_id: &str, c: &ReviewComment) -> CommentMessage {
    let remote_id = c.remote_id.clone();
    let handle = c.handle.clone();
    CommentMessage {
        id: comment_row_id(item_id, remote_id.as_ref(), c.id),
        thread_id: thread_id.to_string(),
        origin: ThreadOrigin::Remote,
        author: Author::RemoteUser(c.user.clone()),
        body: c.body.clone(),
        created_at: c.created_at,
        run: None,
        remote_id,
        handle,
        html_url: Some(c.html_url.clone()).filter(|url| !url.is_empty()),
        diff_hunk: Some(c.diff_hunk.clone()).filter(|hunk| !hunk.is_empty()),
        reactions: c.reactions.clone(),
    }
}

/// The durable thing an agent run belongs to. Labels and paths are display
/// snapshots; these ids are what an action validates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunOwner {
    Discussion {
        item_id: String,
        thread_id: String,
        request_id: String,
    },
    Review {
        item_id: String,
        reviewer_run_id: String,
    },
    /// Retained schema-13 history whose discussion owner could not be
    /// recovered. It remains readable, but cannot be acted on.
    Unavailable { legacy_thread_id: Option<String> },
}

impl RunOwner {
    pub fn item_id(&self) -> Option<&str> {
        match self {
            Self::Discussion { item_id, .. } | Self::Review { item_id, .. } => Some(item_id),
            Self::Unavailable { .. } => None,
        }
    }

    pub fn thread_id(&self) -> Option<&str> {
        match self {
            Self::Discussion { thread_id, .. } => Some(thread_id),
            Self::Unavailable { legacy_thread_id } => legacy_thread_id.as_deref(),
            Self::Review { .. } => None,
        }
    }

    pub fn request_id(&self) -> Option<&str> {
        match self {
            Self::Discussion { request_id, .. } => Some(request_id),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunPurpose {
    Question,
    FollowUp,
    WorktreeReview,
}

impl RunPurpose {
    pub fn name(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::FollowUp => "follow_up",
            Self::WorktreeReview => "worktree_review",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "question" => Some(Self::Question),
            "follow_up" => Some(Self::FollowUp),
            "worktree_review" => Some(Self::WorktreeReview),
            _ => None,
        }
    }
}

/// What a run was allowed to do: answer a question, or change the
/// worktree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    #[default]
    Ask,
    Work,
}

impl RunMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Work => "work",
        }
    }

    /// What the card and the inspector call it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask",
            Self::Work => "Work",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "ask" => Some(Self::Ask),
            "work" => Some(Self::Work),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    Starting,
    Running,
    Stopping,
    Completed,
    Failed,
    Stopped,
    Interrupted,
}

impl RunStatus {
    pub const ACTIVE: [Self; 4] = [Self::Queued, Self::Starting, Self::Running, Self::Stopping];

    pub fn name(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Starting | Self::Running | Self::Stopping
        )
    }

    pub fn is_terminal(self) -> bool {
        !self.is_active()
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        if self == next {
            return true;
        }
        match self {
            Self::Queued => matches!(
                next,
                Self::Starting | Self::Stopped | Self::Interrupted | Self::Failed
            ),
            Self::Starting => matches!(
                next,
                Self::Running | Self::Stopping | Self::Failed | Self::Stopped | Self::Interrupted
            ),
            Self::Running => matches!(
                next,
                Self::Stopping | Self::Completed | Self::Failed | Self::Stopped | Self::Interrupted
            ),
            Self::Stopping => matches!(
                next,
                Self::Completed | Self::Failed | Self::Stopped | Self::Interrupted
            ),
            Self::Completed | Self::Failed | Self::Stopped | Self::Interrupted => false,
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "queued" => Some(Self::Queued),
            "starting" => Some(Self::Starting),
            "running" => Some(Self::Running),
            "stopping" => Some(Self::Stopping),
            "completed" | "finished" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "stopped" => Some(Self::Stopped),
            "interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalReason {
    Completed,
    QueueCancelled,
    UserStopped,
    SpawnFailed,
    PermissionDenied,
    MalformedStream,
    UnexpectedExit,
    AppShutdown,
    AppRestart,
    UnavailableConfiguration,
    Other,
}

impl TerminalReason {
    pub fn name(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::QueueCancelled => "queue_cancelled",
            Self::UserStopped => "user_stopped",
            Self::SpawnFailed => "spawn_failed",
            Self::PermissionDenied => "permission_denied",
            Self::MalformedStream => "malformed_stream",
            Self::UnexpectedExit => "unexpected_exit",
            Self::AppShutdown => "app_shutdown",
            Self::AppRestart => "app_restart",
            Self::UnavailableConfiguration => "unavailable_configuration",
            Self::Other => "other",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "completed" => Some(Self::Completed),
            "queue_cancelled" => Some(Self::QueueCancelled),
            "user_stopped" => Some(Self::UserStopped),
            "spawn_failed" => Some(Self::SpawnFailed),
            "permission_denied" => Some(Self::PermissionDenied),
            "malformed_stream" => Some(Self::MalformedStream),
            "unexpected_exit" => Some(Self::UnexpectedExit),
            "app_shutdown" => Some(Self::AppShutdown),
            "app_restart" => Some(Self::AppRestart),
            "unavailable_configuration" => Some(Self::UnavailableConfiguration),
            "other" => Some(Self::Other),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RevisionContext {
    #[default]
    Unknown,
    LiveCheckout {
        head_sha: Option<String>,
        base_ref: Option<String>,
        dirty: Option<bool>,
    },
    Snapshot {
        base_sha: String,
        head_sha: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RunLabels {
    pub repository: String,
    pub item: String,
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RunUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cached_input_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RunRecord {
    pub id: String,
    pub owner: RunOwner,
    pub purpose: RunPurpose,
    pub backend: String,
    pub executable: Option<String>,
    pub executable_version: Option<String>,
    pub requested_model: String,
    /// The model actually reported or used by the CLI.
    pub model: String,
    pub requested_effort: String,
    /// The effort actually used after backend capability normalization.
    pub effort: String,
    pub session_id: Option<String>,
    pub original_request: String,
    /// Full prompt captured when the run was admitted. Unlike
    /// `original_request`, this is execution context rather than display
    /// text and is what a retry should replay when it is available.
    pub prompt_snapshot: Option<String>,
    pub working_directory: Option<String>,
    pub revision: RevisionContext,
    pub labels: RunLabels,
    pub status: RunStatus,
    pub terminal_reason: Option<TerminalReason>,
    pub cost_usd: Option<f64>,
    pub duration_ms: Option<u64>,
    pub usage: Option<RunUsage>,
    pub retry_of: Option<String>,
    /// Compatibility projection of tool events for the existing cards.
    pub steps: Vec<RunStep>,
    pub error: Option<String>,
    pub queued_at: Timestamp,
    pub started_at: Option<Timestamp>,
    pub ended_at: Option<Timestamp>,
    pub final_result: Option<String>,
    /// Whether `final_result` is only a bounded prefix. The complete stored
    /// stream remains available through paginated run events.
    pub final_result_truncated: bool,
    pub latest_activity: Option<String>,
    pub last_event_sequence: u64,
    pub mode: RunMode,
    /// A Work run's worktree recorded as a commit as it left the queue,
    /// and as it ended; `None` until then, and for Ask.
    pub work_before: Option<String>,
    pub work_after: Option<String>,
    /// The Work run's current approval level, initially the item's default.
    /// `None` for Ask and for Work runs from before Perch kept it.
    pub approvals: Option<crate::Approvals>,
}

impl RunRecord {
    pub fn thread_id(&self) -> Option<&str> {
        self.owner.thread_id()
    }
}

impl Default for RunRecord {
    fn default() -> Self {
        Self {
            id: String::new(),
            owner: RunOwner::Unavailable {
                legacy_thread_id: None,
            },
            purpose: RunPurpose::Question,
            backend: String::new(),
            executable: None,
            executable_version: None,
            requested_model: String::new(),
            model: String::new(),
            requested_effort: String::new(),
            effort: String::new(),
            session_id: None,
            original_request: String::new(),
            prompt_snapshot: None,
            working_directory: None,
            revision: RevisionContext::Unknown,
            labels: RunLabels::default(),
            status: RunStatus::Queued,
            terminal_reason: None,
            cost_usd: None,
            duration_ms: None,
            usage: None,
            retry_of: None,
            steps: Vec::new(),
            error: None,
            queued_at: Timestamp::UNIX_EPOCH,
            started_at: None,
            ended_at: None,
            final_result: None,
            final_result_truncated: false,
            latest_activity: None,
            last_event_sequence: 0,
            mode: crate::comments::RunMode::Ask,
            work_before: None,
            work_after: None,
            approvals: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RunStep {
    pub summary: String,
    pub ok: bool,
    /// What the agent said between its tool calls, rather than a call:
    /// `summary` holds the words.
    #[serde(default)]
    pub note: bool,
    /// A tool call whose result has not come back: what the agent is
    /// doing now, while its run goes. For a `user` step, a message the
    /// agent has not read yet.
    #[serde(default)]
    pub pending: bool,
    /// What the reader told the agent while it worked, rather than
    /// something the agent did: `summary` holds the words. One not yet
    /// read waits at the end of the steps; one read sits where it landed.
    #[serde(default)]
    pub user: bool,
}

impl RunStep {
    pub fn approvals_changed(approvals: crate::Approvals) -> Self {
        Self {
            summary: format!("Changed permissions to {}", approvals.label()),
            ok: true,
            note: false,
            pending: false,
            user: false,
        }
    }
}

/// One durable, ordered observation from a process or the scheduler.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunEvent {
    State {
        status: RunStatus,
    },
    Started {
        session_id: String,
        model: Option<String>,
    },
    Text {
        text: String,
    },
    /// A task update or narration that does not belong in the answer.
    /// Late narration may refer to a tool call already in the log.
    Progress {
        text: String,
        before_tool_id: Option<String>,
    },
    /// The reader told the agent something while it worked.
    Steer {
        text: String,
    },
    /// The agent read the oldest unread steer with this text.
    SteerLanded {
        text: String,
    },
    /// A permission change confirmed by this run.
    ApprovalsChanged {
        approvals: crate::Approvals,
    },
    ToolCall {
        id: String,
        name: String,
        summary: String,
        /// The delegation tool call that owns this activity. Older stored
        /// events predate hierarchy and deserialize as top-level calls.
        #[serde(default)]
        parent_id: Option<String>,
    },
    ToolResult {
        id: String,
        ok: bool,
        summary: String,
    },
    PermissionDenied {
        tool: Option<String>,
        message: String,
    },
    Usage {
        usage: RunUsage,
        cost_usd: Option<f64>,
        duration_ms: Option<u64>,
    },
    Completed {
        session_id: Option<String>,
        result: String,
        cost_usd: Option<f64>,
        duration_ms: Option<u64>,
        usage: Option<RunUsage>,
    },
    Terminated {
        status: RunStatus,
        reason: TerminalReason,
        message: String,
    },
    /// Schema 13 retained only a rendered tool line. Migration keeps it
    /// exactly, without inventing a tool id or name.
    LegacyStep {
        summary: String,
        ok: bool,
    },
}

impl RunEvent {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::State { .. } => "state",
            Self::Started { .. } => "started",
            Self::Text { .. } => "text",
            Self::Progress { .. } => "progress",
            Self::Steer { .. } => "steer",
            Self::SteerLanded { .. } => "steer_landed",
            Self::ApprovalsChanged { .. } => "approvals_changed",
            Self::ToolCall { .. } => "tool_call",
            Self::ToolResult { .. } => "tool_result",
            Self::PermissionDenied { .. } => "permission_denied",
            Self::Usage { .. } => "usage",
            Self::Completed { .. } => "completed",
            Self::Terminated { .. } => "terminated",
            Self::LegacyStep { .. } => "legacy_step",
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RunEventRecord {
    pub run_id: String,
    pub sequence: u64,
    pub event_id: String,
    pub occurred_at: Timestamp,
    pub event: RunEvent,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewRunEvent {
    pub event_id: String,
    pub occurred_at: Timestamp,
    pub event: RunEvent,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunHistoryFilter {
    pub item_id: Option<String>,
    pub backend: Option<String>,
    pub status: Option<RunStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RunHistoryCursor {
    pub ended_at: Timestamp,
    pub id: String,
}

/// The scalar projection used by app-wide run lists. It deliberately omits
/// steps, event text, the final result, and the retry prompt; those belong to
/// the selected run's paginated detail query.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RunSummary {
    pub id: String,
    pub owner: RunOwner,
    pub purpose: RunPurpose,
    pub backend: String,
    pub model: String,
    pub effort: String,
    pub original_request: String,
    pub labels: RunLabels,
    pub status: RunStatus,
    pub terminal_reason: Option<TerminalReason>,
    pub cost_usd: Option<f64>,
    pub duration_ms: Option<u64>,
    pub usage: Option<RunUsage>,
    pub retry_of: Option<String>,
    pub error: Option<String>,
    pub queued_at: Timestamp,
    pub started_at: Option<Timestamp>,
    pub ended_at: Option<Timestamp>,
    pub latest_activity: Option<String>,
    pub last_event_sequence: u64,
    pub mode: RunMode,
    pub work_before: Option<String>,
    pub work_after: Option<String>,
}

impl RunSummary {
    pub fn thread_id(&self) -> Option<&str> {
        self.owner.thread_id()
    }
}

impl From<&RunRecord> for RunSummary {
    fn from(run: &RunRecord) -> Self {
        Self {
            id: run.id.clone(),
            owner: run.owner.clone(),
            purpose: run.purpose,
            backend: run.backend.clone(),
            model: run.model.clone(),
            effort: run.effort.clone(),
            original_request: run.original_request.clone(),
            labels: run.labels.clone(),
            status: run.status,
            terminal_reason: run.terminal_reason,
            cost_usd: run.cost_usd,
            duration_ms: run.duration_ms,
            usage: run.usage.clone(),
            retry_of: run.retry_of.clone(),
            error: run.error.clone(),
            queued_at: run.queued_at,
            started_at: run.started_at,
            ended_at: run.ended_at,
            latest_activity: run.latest_activity.clone(),
            last_event_sequence: run.last_event_sequence,
            mode: run.mode,
            work_before: run.work_before.clone(),
            work_after: run.work_after.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunHistoryPage {
    pub runs: Vec<RunSummary>,
    pub next_cursor: Option<RunHistoryCursor>,
}

/// A fresh id: time-ordered, unique on this machine, safe in a URL.
pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = Timestamp::now().as_nanosecond();
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{:x}-{:x}-{:x}", nanos, std::process::id(), n)
}

pub mod sql {
    //! The rows, so the cache module stays about SQL and not about parsing.

    use super::*;

    pub fn origin(s: &str) -> ThreadOrigin {
        ThreadOrigin::parse(s)
    }

    pub fn side(s: &str) -> Side {
        Side::parse(s)
    }

    pub fn author(kind: &str, name: Option<String>, model: Option<String>) -> Author {
        match kind {
            "agent" => Author::Agent {
                backend: name.unwrap_or_default(),
                model: model.unwrap_or_default(),
            },
            "github_user" => Author::RemoteUser(name.unwrap_or_default()),
            _ => Author::User,
        }
    }

    pub fn author_columns(a: &Author) -> (&'static str, Option<String>) {
        match a {
            Author::User => ("user", None),
            Author::Agent { backend, .. } => ("agent", Some(backend.clone())),
            Author::RemoteUser(login) => ("github_user", Some(login.clone())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_label_a_line_or_a_range() {
        let one = Anchor {
            path: "src/x.rs".into(),
            start_line: 41,
            line: 41,
            side: Side::Right,
            commit_sha: "h".into(),
        };
        assert_eq!(one.label(), "src/x.rs:41");
        let range = Anchor { line: 58, ..one };
        assert_eq!(range.label(), "src/x.rs:41–58");
        let base = Anchor {
            side: Side::Left,
            ..range
        };
        assert_eq!(base.label(), "src/x.rs:41–58 (base)");
    }

    #[test]
    fn ids_are_unique_and_ordered() {
        let a = new_id();
        let b = new_id();
        assert_ne!(a, b);
        assert!(!a.contains('/'));
    }

    fn run(backend: &str, session: &str, status: RunStatus) -> RunRecord {
        RunRecord {
            id: new_id(),
            owner: RunOwner::Discussion {
                item_id: "w".into(),
                thread_id: "t".into(),
                request_id: "q".into(),
            },
            purpose: RunPurpose::Question,
            backend: backend.into(),
            executable: None,
            executable_version: None,
            requested_model: "m".into(),
            model: "m".into(),
            requested_effort: "medium".into(),
            effort: "medium".into(),
            session_id: Some(session.into()),
            original_request: "why?".into(),
            prompt_snapshot: Some("full prompt: why?".into()),
            working_directory: None,
            revision: RevisionContext::Unknown,
            labels: RunLabels::default(),
            status,
            terminal_reason: status.is_terminal().then_some(TerminalReason::Other),
            cost_usd: None,
            duration_ms: None,
            usage: None,
            retry_of: None,
            steps: Vec::new(),
            error: None,
            queued_at: Timestamp::UNIX_EPOCH,
            started_at: Some(Timestamp::UNIX_EPOCH),
            ended_at: status.is_terminal().then_some(Timestamp::UNIX_EPOCH),
            final_result: None,
            final_result_truncated: false,
            latest_activity: None,
            last_event_sequence: 0,
            mode: crate::comments::RunMode::Ask,
            work_before: None,
            work_after: None,
            approvals: None,
        }
    }

    #[test]
    fn remote_comments_roundtrip_the_existing_daemon_wire_spelling() {
        assert_eq!(
            serde_json::to_string(&ThreadOrigin::Remote).unwrap(),
            r#""GitHub""#
        );
        assert_eq!(
            serde_json::from_str::<ThreadOrigin>(r#""GitHub""#).unwrap(),
            ThreadOrigin::Remote
        );
        let old = r#"{"GitHubUser":"sam"}"#;
        let user: Author = serde_json::from_str(old).unwrap();
        assert_eq!(user, Author::RemoteUser("sam".into()));
        assert_eq!(serde_json::to_string(&user).unwrap(), old);
    }

    fn thread_of(runs: Vec<RunRecord>) -> CommentThread {
        let messages = runs
            .into_iter()
            .map(|r| CommentMessage {
                id: new_id(),
                thread_id: "t".into(),
                origin: ThreadOrigin::Local,
                author: Author::Agent {
                    backend: r.backend.clone(),
                    model: r.model.clone(),
                },
                body: String::new(),
                created_at: Timestamp::UNIX_EPOCH,
                run: Some(Box::new(r)),
                remote_id: None,
                handle: None,
                html_url: None,
                diff_hunk: None,
                reactions: Reactions::default(),
            })
            .collect();
        CommentThread {
            id: "t".into(),
            worktree_id: "w".into(),
            origin: ThreadOrigin::Local,
            remote: None,
            anchor: None,
            outdated: false,
            resolved: false,
            can_resolve: false,
            created_at: Timestamp::UNIX_EPOCH,
            messages,
        }
    }

    #[test]
    fn a_follow_up_resumes_only_a_session_of_its_own_backend() {
        let t = thread_of(vec![run("codex", "thread-1", RunStatus::Completed)]);
        assert_eq!(t.resumable_session("codex").as_deref(), Some("thread-1"));
        assert_eq!(t.resumable_session("claude-code"), None);
    }

    #[test]
    fn switching_backends_does_not_reach_past_the_last_finished_run() {
        let t = thread_of(vec![
            run("claude-code", "sess-1", RunStatus::Completed),
            run("codex", "thread-2", RunStatus::Completed),
        ]);
        assert_eq!(t.resumable_session("codex").as_deref(), Some("thread-2"));
        assert_eq!(
            t.resumable_session("claude-code"),
            None,
            "the newer Codex run made its history stale"
        );
    }

    #[test]
    fn a_newer_failed_run_does_not_hide_an_older_finished_one() {
        let t = thread_of(vec![
            run("claude-code", "sess-1", RunStatus::Completed),
            run("claude-code", "sess-2", RunStatus::Failed),
        ]);
        assert_eq!(
            t.resumable_session("claude-code").as_deref(),
            Some("sess-1")
        );
        let none = thread_of(vec![run("claude-code", "sess-1", RunStatus::Failed)]);
        assert_eq!(none.resumable_session("claude-code"), None);
    }

    fn review_threads_of(discussion: &Discussion, item_id: &str, head: &str) -> Vec<CommentThread> {
        project_review_threads(discussion, item_id, head, |_, _| None)
    }

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn comment(id: u64, reply_to: Option<u64>, at_s: &str) -> ReviewComment {
        ReviewComment {
            id,
            remote_id: Some(crate::RemoteId::new(format!("test:rc:{id}"))),
            handle: Some(crate::RemoteHandle::new(format!("PRRC_{id}"))),
            reply_handle: None,
            pull_request_review_id: Some(9),
            in_reply_to_id: reply_to,
            user: format!("u{id}"),
            user_avatar_url: String::new(),
            body: format!("c{id}"),
            path: "a.rs".into(),
            line: Some(41),
            original_line: Some(40),
            start_line: None,
            original_start_line: None,
            diff_hunk: "@@ -40,3 +40,3 @@".into(),
            side: Side::Right,
            start_side: None,
            commit_id: "head".into(),
            original_commit_id: "orig".into(),
            created_at: at(at_s),
            updated_at: None,
            html_url: format!("https://github.com/a/b/pull/1#discussion_r{id}"),
            reactions: Reactions::default(),
            viewer_can_delete: false,
            viewer_can_update: false,
        }
    }

    fn discussion(comments: Vec<ReviewComment>) -> Discussion {
        Discussion {
            review_comments: comments,
            ..Discussion::default()
        }
    }

    #[test]
    fn a_remote_row_is_keyed_by_its_item_and_its_whole_remote_id() {
        assert_eq!(
            remote_row_id("w", &crate::RemoteId::new("test:rc:42")),
            "remote:1:w:test:rc:42"
        );
        assert_eq!(
            remote_row_id("item-1", &crate::RemoteId::new("forge:note:99")),
            "remote:6:item-1:forge:note:99"
        );
        assert_eq!(
            remote_row_id("w", &crate::RemoteId::new("forge:opaque:abc-1")),
            "remote:1:w:forge:opaque:abc-1"
        );
        // Two kinds of comment a forge numbers apart keep apart.
        assert_ne!(
            remote_row_id("w", &crate::RemoteId::new("test:rc:42")),
            remote_row_id("w", &crate::RemoteId::new("test:ic:42"))
        );
    }

    #[test]
    fn replies_nest_under_their_root_and_a_reply_whose_root_is_missing_is_its_own_root() {
        let d = discussion(vec![
            comment(3, Some(1), "2026-09-16T11:40:00Z"),
            comment(2, Some(1), "2026-09-16T11:39:00Z"),
            comment(1, None, "2026-09-16T11:38:00Z"),
            comment(7, Some(6), "2026-09-16T11:30:00Z"),
        ]);
        let threads = review_threads_of(&d, "w", "fallback");
        let ids: Vec<_> = threads.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["remote:1:w:test:rc:7", "remote:1:w:test:rc:1"],
            "threads sort by their root's time"
        );
        let first = &threads[1];
        assert_eq!(
            first.remote.as_ref().map(|r| r.id.as_str()),
            Some("test:rc:1")
        );
        assert_eq!(
            first.remote.as_ref().map(|r| r.root_comment_id.as_str()),
            Some("test:rc:1")
        );
        assert_eq!(first.origin, ThreadOrigin::Remote);
        assert_eq!(first.worktree_id, "w");
        assert_eq!(first.created_at, at("2026-09-16T11:38:00Z"));
        let messages: Vec<_> = first.messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            messages,
            vec![
                "remote:1:w:test:rc:1",
                "remote:1:w:test:rc:2",
                "remote:1:w:test:rc:3"
            ]
        );
        let root = &first.messages[0];
        assert_eq!(root.author, Author::RemoteUser("u1".into()));
        assert_eq!(root.thread_id, "remote:1:w:test:rc:1");
        assert_eq!(
            root.remote_id.as_ref().map(crate::RemoteId::as_str),
            Some("test:rc:1")
        );
        assert_eq!(
            root.handle.as_ref().map(crate::RemoteHandle::as_str),
            Some("PRRC_1")
        );
        assert_eq!(
            root.html_url.as_deref(),
            Some("https://github.com/a/b/pull/1#discussion_r1")
        );
        assert_eq!(root.diff_hunk.as_deref(), Some("@@ -40,3 +40,3 @@"));
        assert!(root.from_github() && !root.is_draft() && !root.is_private());
        assert_eq!(first.messages[2].thread_id, "remote:1:w:test:rc:1");
        assert!(first.is_github_bound() && first.has_github_message());
        assert_eq!(threads[0].messages.len(), 1);
    }

    #[test]
    fn comments_of_a_pending_review_are_left_out() {
        let mut d = discussion(vec![
            comment(1, None, "2026-09-16T11:38:00Z"),
            comment(2, None, "2026-09-16T11:39:00Z"),
        ]);
        d.review_comments[1].pull_request_review_id = Some(10);
        d.reviews = vec![crate::discussion::Review {
            viewer_can_update: false,
            id: 10,
            remote_id: None,
            handle: None,
            user: "me".into(),
            user_avatar_url: String::new(),
            body: String::new(),
            state: "PENDING".into(),
            submitted_at: None,
            html_url: String::new(),
            reactions: Reactions::default(),
        }];
        let threads = review_threads_of(&d, "w", "");
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].id, "remote:1:w:test:rc:1");
    }

    #[test]
    fn the_anchor_is_the_head_line_and_commit_when_the_head_has_it() {
        let mut root = comment(1, None, "2026-09-16T11:38:00Z");
        root.start_line = Some(39);
        root.original_start_line = Some(30);
        let threads = review_threads_of(&discussion(vec![root]), "w", "fallback");
        assert_eq!(
            threads[0].anchor,
            Some(Anchor {
                path: "a.rs".into(),
                start_line: 39,
                line: 41,
                side: Side::Right,
                commit_sha: "head".into(),
            })
        );
        assert!(!threads[0].outdated);
        assert!(!threads[0].resolved);
    }

    #[test]
    fn a_comment_the_head_no_longer_has_anchors_where_it_was_left_and_is_outdated() {
        let mut root = comment(1, None, "2026-09-16T11:38:00Z");
        root.line = None;
        root.start_line = None;
        root.original_start_line = Some(30);
        let threads = review_threads_of(&discussion(vec![root]), "w", "fallback");
        assert_eq!(
            threads[0].anchor,
            Some(Anchor {
                path: "a.rs".into(),
                start_line: 30,
                line: 40,
                side: Side::Right,
                commit_sha: "orig".into(),
            })
        );
        assert!(
            threads[0].outdated,
            "no head line means outdated without GitHub's word"
        );
    }

    #[test]
    fn github_says_when_a_thread_is_resolved_or_outdated() {
        let mut root = comment(1, None, "2026-09-16T11:38:00Z");
        root.line = None;
        let mut d = discussion(vec![root, comment(2, None, "2026-09-16T11:39:00Z")]);
        d.review_threads = vec![
            crate::discussion::ReviewThreadState {
                remote_id: Some(crate::RemoteId::new("test:rc:1")),
                handle: Some(crate::RemoteHandle::new("PRRT_1")),
                root_comment_id: 1,
                note_ids: Vec::new(),
                resolved: true,
                outdated: false,
                can_resolve: true,
            },
            crate::discussion::ReviewThreadState {
                remote_id: Some(crate::RemoteId::new("test:rc:2")),
                handle: Some(crate::RemoteHandle::new("PRRT_2")),
                root_comment_id: 2,
                note_ids: Vec::new(),
                resolved: false,
                outdated: true,
                can_resolve: false,
            },
        ];
        let threads = review_threads_of(&d, "w", "");
        assert!(
            (threads[0].resolved, threads[0].outdated) == (true, false),
            "GitHub's word wins over the missing line"
        );
        assert!((threads[1].resolved, threads[1].outdated) == (false, true));
        // Resolving goes by the thread's own resolve handle, where the forge allows it.
        assert_eq!(
            threads[0]
                .remote
                .as_ref()
                .and_then(|r| r.remote_state.as_ref())
                .and_then(|s| s.resolve_handle.as_ref())
                .map(crate::RemoteHandle::as_str),
            Some("PRRT_1")
        );
        assert_eq!(
            threads[0].remote.as_ref().map(|r| r.id.as_str()),
            Some("test:rc:1")
        );
        assert!(threads[0].resolvable());
        assert_eq!(
            threads[1]
                .remote
                .as_ref()
                .and_then(|r| r.remote_state.as_ref())
                .and_then(|s| s.resolve_handle.as_ref())
                .map(crate::RemoteHandle::as_str),
            Some("PRRT_2")
        );
        assert!(!threads[1].resolvable(), "GitHub does not let the reader");
    }

    /// A thread and its comments are acted on only by handles their forge
    /// names, never by their ids: a reply goes by the thread's state's
    /// handle, else by what its first comment names for one, else by
    /// nothing until a read gives one. A comment read without a handle has
    /// none, as does a conversation thread whose state names none.
    #[test]
    fn a_thread_and_its_comments_take_only_the_handles_their_forge_names() {
        let reply_handle = |threads: &[CommentThread]| {
            threads[0]
                .remote
                .as_ref()
                .and_then(|r| r.reply_handle.as_ref())
                .map(|h| h.as_str().to_owned())
        };
        let mut root = comment(1, None, "2026-09-16T11:38:00Z");
        root.handle = None;
        let threads = review_threads_of(&discussion(vec![root.clone()]), "w", "");
        assert_eq!(reply_handle(&threads), None);
        assert_eq!(threads[0].messages[0].handle, None);

        root.reply_handle = Some(crate::RemoteHandle::new("test:reply:1"));
        let mut d = discussion(vec![root]);
        let threads = review_threads_of(&d, "w", "");
        assert_eq!(reply_handle(&threads).as_deref(), Some("test:reply:1"));
        assert_eq!(
            threads[0]
                .remote
                .as_ref()
                .and_then(|r| r.remote_state.as_ref()),
            None,
            "a handle on the root says nothing of the thread's state"
        );

        d.review_threads = vec![crate::discussion::ReviewThreadState {
            remote_id: Some(crate::RemoteId::new("test:rc:1")),
            handle: Some(crate::RemoteHandle::new("PRRT_1")),
            root_comment_id: 1,
            note_ids: Vec::new(),
            resolved: false,
            outdated: false,
            can_resolve: true,
        }];
        let threads = review_threads_of(&d, "w", "");
        assert_eq!(reply_handle(&threads).as_deref(), Some("PRRT_1"));

        // A conversation thread, as GitLab's, whose state names no handle.
        let mut note = crate::discussion::IssueComment {
            id: 5,
            remote_id: Some(crate::RemoteId::new("test:note:5")),
            handle: None,
            user: "u5".into(),
            user_avatar_url: String::new(),
            body: "a note".into(),
            created_at: at("2026-09-16T11:40:00Z"),
            updated_at: None,
            html_url: String::new(),
            reactions: Reactions::default(),
            viewer_can_delete: false,
            viewer_can_update: false,
        };
        let conversation = Discussion {
            comments: vec![note.clone()],
            review_threads: vec![crate::discussion::ReviewThreadState {
                remote_id: Some(crate::RemoteId::new("test:note:5")),
                handle: None,
                root_comment_id: 5,
                note_ids: vec![5],
                resolved: false,
                outdated: false,
                can_resolve: true,
            }],
            ..Discussion::default()
        };
        let threads = review_threads_of(&conversation, "w", "");
        assert_eq!(reply_handle(&threads), None);
        assert_eq!(threads[0].messages[0].handle, None);
        note.handle = Some(crate::RemoteHandle::new("test:note:5"));
        let conversation = Discussion {
            comments: vec![note],
            ..conversation
        };
        let threads = review_threads_of(&conversation, "w", "");
        assert_eq!(
            threads[0].messages[0]
                .handle
                .as_ref()
                .map(crate::RemoteHandle::as_str),
            Some("test:note:5")
        );
    }

    #[test]
    fn a_thread_github_said_nothing_about_cannot_be_resolved() {
        let threads = review_threads_of(
            &discussion(vec![comment(1, None, "2026-09-16T11:38:00Z")]),
            "w",
            "",
        );
        assert_eq!(
            threads[0]
                .remote
                .as_ref()
                .and_then(|r| r.remote_state.as_ref()),
            None
        );
        assert!(!threads[0].can_resolve);
        assert!(!threads[0].resolvable());
    }

    #[test]
    fn a_thread_not_on_github_resolves_in_perch() {
        let mut t = thread_of(Vec::new());
        assert!(!t.on_github());
        assert!(t.resolvable(), "Perch's own");
        t.origin = ThreadOrigin::Remote;
        assert!(t.resolvable(), "on its way with a draft, and not there yet");
        t.remote = Some(RemoteThread {
            id: crate::RemoteId::new("test:rc:3"),
            root_comment_id: crate::RemoteId::new("test:rc:3"),
            reply_handle: Some(crate::RemoteHandle::new("test:rc:3")),
            remote_state: None,
        });
        assert!(
            !t.resolvable(),
            "on GitHub, and GitHub has not said the reader may"
        );
    }

    /// A thread the forge lets the reader resolve, kept without the handle
    /// to resolve it by, is offered all the same: the engine reads the item
    /// again for one. One the forge said nothing about, or said no to, is not.
    #[test]
    fn a_thread_kept_without_its_resolve_handle_may_still_be_resolved() {
        let mut t = thread_of(Vec::new());
        assert!(t.may_resolve(), "Perch's own");
        assert!(!t.lacks_resolve_handle(), "Perch's own needs none");
        let state = |can_resolve: bool| ThreadRemoteState {
            resolve_handle: None,
            outdated: false,
            resolved: false,
            can_resolve,
        };
        t.remote = Some(RemoteThread {
            id: crate::RemoteId::new("test:rc:3"),
            root_comment_id: crate::RemoteId::new("test:rc:3"),
            reply_handle: None,
            remote_state: Some(state(true)),
        });
        t.can_resolve = true;
        assert!(!t.resolvable(), "nothing to resolve it by yet");
        assert!(t.may_resolve());
        assert!(t.lacks_resolve_handle());
        assert_eq!(t.resolve_handle(), None);
        t.remote
            .as_mut()
            .unwrap()
            .remote_state
            .as_mut()
            .unwrap()
            .resolve_handle = Some(crate::RemoteHandle::new("test:thread:3"));
        assert_eq!(
            t.resolve_handle(),
            Some(&crate::RemoteHandle::new("test:thread:3"))
        );
        assert!(t.resolvable() && t.may_resolve() && !t.lacks_resolve_handle());
        t.can_resolve = false;
        t.remote.as_mut().unwrap().remote_state = Some(state(false));
        assert!(!t.may_resolve(), "the forge says the reader may not");
        assert!(!t.lacks_resolve_handle(), "nor is it read again for one");
        t.can_resolve = true;
        t.remote.as_mut().unwrap().remote_state = None;
        assert!(!t.may_resolve(), "the forge said nothing");
        assert!(t.lacks_resolve_handle(), "read again, it may say");
    }

    #[test]
    fn a_root_without_a_commit_is_anchored_at_the_head_passed_in_and_without_a_line_at_nothing() {
        let mut root = comment(1, None, "2026-09-16T11:38:00Z");
        root.commit_id = String::new();
        let mut nowhere = comment(2, None, "2026-09-16T11:39:00Z");
        nowhere.line = None;
        nowhere.original_line = None;
        let threads = review_threads_of(&discussion(vec![root, nowhere]), "w", "fallback");
        assert_eq!(threads[0].anchor.as_ref().unwrap().commit_sha, "fallback");
        assert_eq!(threads[1].anchor, None);
        assert!(threads[1].outdated);
    }
}
