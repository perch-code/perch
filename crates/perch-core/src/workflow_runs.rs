//! Check runs and their reported status.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
/// The checks pill: the head's status-check rollup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Passing,
    /// `workflow` is the name of the run that failed, for the hover.
    Failing {
        workflow: String,
    },
    Running,
    /// No rollup, or a state this build does not know.
    Unknown,
}

/// The pill and where clicking it goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checks {
    pub state: CheckState,
    /// The failing check's page, a pending check's page, or a pipeline
    /// overview page. `None` when the change request's own checks or pipelines
    /// overview is better.
    pub url: Option<String>,
    /// Each check or legacy commit status in GitHub's rollup. Older cached
    /// rows only held the aggregate fields above, so this must stay defaulted.
    #[serde(default)]
    pub runs: Vec<Check>,
}

/// One entry in GitHub's status-check rollup. A check run carries its
/// workflow and event when GitHub Actions made it; a legacy commit status
/// has neither and is distinguished by `kind`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    #[serde(default)]
    pub workflow: Option<String>,
    #[serde(default)]
    pub event: Option<String>,
    pub state: CheckRunState,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub started_at: Option<Timestamp>,
    #[serde(default)]
    pub completed_at: Option<Timestamp>,
    pub kind: CheckKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    CheckRun,
    StatusContext,
}

/// A detailed check's state. The aggregate [`CheckState`] intentionally has
/// fewer values because the header pill only needs red, yellow, and green.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckRunState {
    Pending,
    /// A job a newer run of its workflow has not got to yet. GitHub has no
    /// check run for it; the row comes from an older run's.
    Waiting,
    Success,
    Failure,
    Neutral,
    Skipped,
    Cancelled,
    TimedOut,
    ActionRequired,
    StartupFailure,
    Stale,
    Unknown,
}

impl CheckRunState {
    pub fn is_pending(self) -> bool {
        matches!(self, Self::Pending | Self::Waiting)
    }

    pub fn is_passing(self) -> bool {
        matches!(self, Self::Success | Self::Neutral | Self::Skipped)
    }

    pub fn is_failing(self) -> bool {
        matches!(
            self,
            Self::Failure
                | Self::Cancelled
                | Self::TimedOut
                | Self::ActionRequired
                | Self::StartupFailure
                | Self::Stale
        )
    }
}
