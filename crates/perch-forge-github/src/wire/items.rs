pub use perch_core::items::*;

use super::pulls::UserRef;
use jiff::Timestamp;
use serde::Deserialize;

/// The subset of GitHub's issue payload we read.
///
/// The issues endpoint answers for pull requests too, since GitHub numbers
/// them together; such a payload carries a `pull_request` key, and a caller
/// must refuse it rather than file a pull request as an issue.
#[derive(Debug, Deserialize)]
pub struct IssuePayload {
    /// The database id, which a close as a duplicate names the original by.
    #[serde(default)]
    pub id: u64,
    pub number: u64,
    #[serde(default)]
    pub repository_url: Option<String>,
    #[serde(default)]
    pub node_id: String,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub state_reason: Option<String>,
    #[serde(default)]
    pub user: Option<UserRef>,
    #[serde(default)]
    pub labels: Vec<LabelRef>,
    #[serde(default)]
    pub assignees: Vec<UserRef>,
    #[serde(default)]
    pub comments: u32,
    #[serde(default)]
    pub created_at: Option<Timestamp>,
    pub updated_at: Timestamp,
    #[serde(default)]
    pub pull_request: Option<serde::de::IgnoredAny>,
}

/// A label as GitHub sends it. `color` and `description` are nullable there,
/// which `Label` does not allow.
#[derive(Debug, Deserialize)]
pub struct LabelRef {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

impl From<LabelRef> for Label {
    fn from(label: LabelRef) -> Self {
        Self {
            name: label.name,
            color: label.color.unwrap_or_default(),
        }
    }
}

impl From<LabelRef> for LabelChoice {
    fn from(label: LabelRef) -> Self {
        let description = label
            .description
            .map(|d| d.trim().to_owned())
            .filter(|d| !d.is_empty());
        Self {
            name: label.name,
            color: label.color.unwrap_or_default(),
            description,
        }
    }
}

impl IssuePayload {
    pub fn is_pull_request(&self) -> bool {
        self.pull_request.is_some()
    }

    pub fn into_issue(self, repo: &perch_core::RepoKey) -> Issue {
        let (author_login, author_avatar_url) = self
            .user
            .map(|u| (u.login, u.avatar_url))
            .unwrap_or_default();
        let handle =
            (!self.node_id.is_empty()).then(|| perch_core::RemoteHandle::new(&self.node_id));
        Issue {
            viewer_can_update: false,
            number: self.number,
            // Named as the issue's discussion names its description.
            remote_id: handle
                .is_some()
                .then(|| perch_core::RemoteId::new("gh:body")),
            handle,
            html_url: self.html_url.filter(|u| !u.trim().is_empty()),
            title: self.title,
            body: self.body.unwrap_or_default(),
            reactions: crate::wire::reactions::Reactions::default(),
            state: self.state,
            state_reason: self.state_reason,
            author_login,
            author_avatar_url,
            labels: self.labels.into_iter().map(Into::into).collect(),
            assignees: self.assignees.into_iter().map(|u| u.login).collect(),
            comments: self.comments,
            created_at: self.created_at,
            updated_at: self.updated_at,
            repo: repo.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    const ISSUE_PAYLOAD: &str = r#"{
        "number": 42,
        "title": "Fence the manifest",
        "body": null,
        "state": "closed",
        "state_reason": "completed",
        "user": { "login": "rohan", "avatar_url": "https://avatars/2" },
        "labels": [
            { "name": "bug", "color": "d73a4a" },
            { "name": "storage", "color": null }
        ],
        "assignees": [ { "login": "chris" }, { "login": "rohan" } ],
        "comments": 3,
        "created_at": "2026-09-14T14:02:00Z",
        "updated_at": "2026-09-16T11:40:00Z"
    }"#;

    #[test]
    fn an_issue_payload_maps_to_what_perch_keeps() {
        let payload: IssuePayload = serde_json::from_str(ISSUE_PAYLOAD).unwrap();
        assert!(!payload.is_pull_request());
        let issue = payload.into_issue(&perch_core::RepoKey::github("slatedb/slatedb").unwrap());
        assert_eq!(issue.number, 42);
        assert_eq!(issue.body, "", "a null body is an empty one");
        assert_eq!(issue.state_reason.as_deref(), Some("completed"));
        assert!(!issue.is_open());
        assert_eq!(issue.author_login, "rohan");
        assert_eq!(issue.author_avatar_url, "https://avatars/2");
        assert_eq!(
            issue.labels,
            vec![
                Label {
                    name: "bug".into(),
                    color: "d73a4a".into()
                },
                Label {
                    name: "storage".into(),
                    color: String::new()
                },
            ]
        );
        assert_eq!(issue.assignees, vec!["chris", "rohan"]);
        assert_eq!(issue.comments, 3);
        assert_eq!(issue.created_at, Some(at("2026-09-14T14:02:00Z")));
        assert_eq!(issue.repo.path(), "slatedb/slatedb");
    }

    #[test]
    fn an_issue_is_named_by_its_description_only_with_a_node() {
        let repo = perch_core::RepoKey::github("slatedb/slatedb").unwrap();
        let json = ISSUE_PAYLOAD.replace(
            r#""number": 42,"#,
            r#""number": 42, "node_id": "I_kwDO42","#,
        );
        let payload: IssuePayload = serde_json::from_str(&json).unwrap();
        let issue = payload.into_issue(&repo);
        // As the issue's discussion names its description.
        assert_eq!(issue.remote_id, Some(perch_core::RemoteId::new("gh:body")));
        assert_eq!(
            issue.handle,
            Some(perch_core::RemoteHandle::new("I_kwDO42"))
        );

        let payload: IssuePayload = serde_json::from_str(ISSUE_PAYLOAD).unwrap();
        let issue = payload.into_issue(&repo);
        assert_eq!((issue.remote_id, issue.handle), (None, None));
    }

    #[test]
    fn a_pull_request_shows_in_the_issue_payload() {
        let json = ISSUE_PAYLOAD.replace(
            r#""comments": 3,"#,
            r#""comments": 3, "pull_request": { "url": "https://api.github.com/repos/slatedb/slatedb/pulls/42" },"#,
        );
        let payload: IssuePayload = serde_json::from_str(&json).unwrap();
        assert!(payload.is_pull_request());
    }
}
