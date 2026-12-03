//! The assignees for an issue or pull request.

/// The most people GitHub assigns one issue or pull request to.
pub const MAX_ASSIGNEES: usize = 10;

/// The assignees GitHub answered a change with, and when the issue last
/// changed by its clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assigned {
    pub assignees: Vec<String>,
    pub updated_at: jiff::Timestamp,
}
