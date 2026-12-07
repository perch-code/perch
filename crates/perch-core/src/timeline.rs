//! Events in a pull request or issue timeline.

use crate::RepoKey;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::Label;
/// One line in the timeline: what was done, by whom, and when.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PullEvent {
    pub kind: PullEventKind,
    pub at: Timestamp,
    /// The account that did it. Empty where GitHub names none: a commit
    /// carries a git author rather than an account, and a row an older
    /// build kept has no actor at all.
    #[serde(default)]
    pub actor: String,
}

impl PullEvent {
    pub fn new(kind: PullEventKind, at: Timestamp, actor: impl Into<String>) -> Self {
        Self {
            kind,
            at,
            actor: actor.into(),
        }
    }
}

/// What was done. `Opened` has no event of its own on the timeline and is
/// made from the pull request's or issue's own payload; everything else
/// here is a line GitHub sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullEventKind {
    /// Activity recorded as a system note by the forge.
    SystemNote {
        body: String,
    },
    Opened,
    Merged,
    Closed,
    Reopened,
    Draft,
    Ready,
    /// A commit on the head branch. Its author is a name out of git, not
    /// an account, so it is here rather than in the event's actor, and
    /// only the subject of its message is kept: a line is all that is
    /// ever drawn of it. `login` is the account the commit belongs to,
    /// when GitHub could tie its email to one; empty when it could not,
    /// and on a row an older build kept.
    Committed {
        sha: String,
        author: String,
        #[serde(default)]
        login: String,
        subject: String,
    },
    ForcePushed {
        sha: String,
    },
    HeadDeleted,
    HeadRestored,
    Labeled {
        label: Label,
    },
    Unlabeled {
        label: Label,
    },
    Assigned {
        who: String,
    },
    Unassigned {
        who: String,
    },
    ReviewRequested {
        who: String,
    },
    ReviewRequestRemoved {
        who: String,
    },
    /// A review someone threw out. `who` wrote it.
    ReviewDismissed {
        who: String,
    },
    Renamed {
        from: String,
        to: String,
    },
    Milestoned {
        title: String,
    },
    Demilestoned {
        title: String,
    },
    /// A commit elsewhere that named this one.
    Referenced {
        sha: String,
    },
    /// Another issue or pull request that named this one.
    CrossReferenced {
        reference: Reference,
    },
    Pinned,
    Unpinned,
    Locked,
    Unlocked,
    AutoMergeEnabled,
    AutoMergeDisabled,
    MergeQueued,
    MergeDequeued,
    /// A comment someone deleted. `author` wrote it: the REST timeline
    /// leaves that out and GraphQL is asked, so it is empty when GitHub
    /// could not say.
    CommentDeleted {
        #[serde(default)]
        author: String,
    },
}

/// The issue or pull request on the other end of a cross-reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    /// `owner/name`, which may not be the repository being read: a fork's
    /// pull request references the upstream issue it closes.
    #[serde(alias = "repo_full_name")]
    pub repo: RepoKey,
    pub number: u64,
    pub title: String,
    /// A pull request rather than an issue.
    pub pull: bool,
    pub html_url: String,
}

impl Reference {
    /// `owner/name#7`, as a reference is written.
    pub fn slug(&self, forge: Option<crate::ForgeKind>) -> String {
        let kind = if self.pull {
            crate::ItemKind::PullRequest
        } else {
            crate::ItemKind::Issue
        };
        format!(
            "{}{}",
            self.repo.display_name(),
            kind.reference(forge, self.number)
        )
    }
}
/// Whether two stamps are one thing as GitHub records it. A merge's
/// `merged_at`, its timeline event and the close that comes with it are
/// written separately and can land a second or two apart.
pub fn same_moment(a: Timestamp, b: Timestamp) -> bool {
    a.duration_since(b).abs() <= jiff::SignedDuration::from_secs(5)
}

/// The events in the order they are read in, with the noise GitHub's own
/// timeline hides taken out.
///
/// A commit is dated by when it was written and not by when it was
/// pushed, so the list as GitHub sends it is not in time order. And a
/// merge closes the pull request, which GitHub sends as a second event at
/// the same moment; only the merge is a line.
pub fn tidy(mut events: Vec<PullEvent>) -> Vec<PullEvent> {
    events.sort_by_key(|e| e.at);
    let merges: Vec<Timestamp> = events
        .iter()
        .filter(|e| e.kind == PullEventKind::Merged)
        .map(|e| e.at)
        .collect();
    events.retain(|e| {
        e.kind != PullEventKind::Closed || !merges.iter().any(|&m| same_moment(m, e.at))
    });
    events
}
