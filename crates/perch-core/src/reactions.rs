//! Emoji reactions and their counts.

use serde::{Deserialize, Serialize};

/// The eight reactions GitHub offers, in the order its picker shows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReactionKind {
    ThumbsUp,
    ThumbsDown,
    Laugh,
    Hooray,
    Confused,
    Heart,
    Rocket,
    Eyes,
}

impl ReactionKind {
    pub const ALL: [ReactionKind; 8] = [
        ReactionKind::ThumbsUp,
        ReactionKind::ThumbsDown,
        ReactionKind::Laugh,
        ReactionKind::Hooray,
        ReactionKind::Confused,
        ReactionKind::Heart,
        ReactionKind::Rocket,
        ReactionKind::Eyes,
    ];

    /// The emoji, as GitHub draws it.
    pub fn emoji(self) -> &'static str {
        match self {
            ReactionKind::ThumbsUp => "👍",
            ReactionKind::ThumbsDown => "👎",
            ReactionKind::Laugh => "😄",
            ReactionKind::Hooray => "🎉",
            ReactionKind::Confused => "😕",
            ReactionKind::Heart => "❤️",
            ReactionKind::Rocket => "🚀",
            ReactionKind::Eyes => "👀",
        }
    }

    /// The name in the tip of the picker's emoji.
    pub fn label(self) -> &'static str {
        match self {
            ReactionKind::ThumbsUp => "Thumbs up",
            ReactionKind::ThumbsDown => "Thumbs down",
            ReactionKind::Laugh => "Laugh",
            ReactionKind::Hooray => "Hooray",
            ReactionKind::Confused => "Confused",
            ReactionKind::Heart => "Heart",
            ReactionKind::Rocket => "Rocket",
            ReactionKind::Eyes => "Eyes",
        }
    }
}

/// One reaction on a subject: how many left it, whether the reader is
/// among them, and the logins of the first of them, at most
/// `REACTORS_NAMED`, as GitHub orders them. None on a payload an older
/// build kept.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReactionGroup {
    pub kind: ReactionKind,
    pub count: u32,
    pub viewer_reacted: bool,
    #[serde(default)]
    pub reactors: Vec<String>,
}

/// The reactions on one subject: only the kinds anyone left, in picker
/// order. Empty on a payload an older build kept, which had none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Reactions {
    pub groups: Vec<ReactionGroup>,
}

impl Reactions {
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    pub fn count(&self, kind: ReactionKind) -> u32 {
        self.groups
            .iter()
            .find(|g| g.kind == kind)
            .map_or(0, |g| g.count)
    }

    pub fn viewer_reacted(&self, kind: ReactionKind) -> bool {
        self.groups
            .iter()
            .any(|g| g.kind == kind && g.viewer_reacted)
    }

    /// The reader's reaction added or taken back, as the row shows it
    /// before GitHub answers. Adding one already there, or taking back one
    /// that is not, changes nothing. The names stay as GitHub gave them;
    /// the tip puts the reader in or out by `viewer_reacted`.
    pub fn toggle(&mut self, kind: ReactionKind, add: bool) {
        if self.viewer_reacted(kind) == add {
            return;
        }
        match self.groups.iter_mut().find(|g| g.kind == kind) {
            Some(group) if add => {
                group.count += 1;
                group.viewer_reacted = true;
            }
            Some(group) => {
                group.count = group.count.saturating_sub(1);
                group.viewer_reacted = false;
            }
            None if add => {
                self.groups.push(ReactionGroup {
                    kind,
                    count: 1,
                    viewer_reacted: true,
                    reactors: Vec::new(),
                });
                self.groups.sort_by_key(|g| g.kind);
            }
            None => {}
        }
        self.groups.retain(|g| g.count > 0);
    }
}
