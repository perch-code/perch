pub use perch_core::subscription::*;

use serde::Deserialize;

/// One query for several issues of one repository, each under an alias
/// of its number.
pub fn issues_query(numbers: &[u64]) -> String {
    let fields = numbers
        .iter()
        .map(|n| {
            format!(
                "i{n}: issue(number: {n}) {{ number id viewerSubscription \
                 reactionGroups {{ content viewerHasReacted reactors {{ totalCount }} }} }}"
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "query($owner: String!, $name: String!) {{ repository(owner: $owner, name: $name) {{ {fields} }} }}"
    )
}

pub const SUBSCRIPTION_MUTATION: &str = "mutation($id: ID!, $state: SubscriptionState!) { \
    updateSubscription(input: { subscribableId: $id, state: $state }) { \
    subscribable { viewerSubscription } } }";

#[derive(Debug, Deserialize)]
pub struct IssuesData {
    repository: Option<serde_json::Map<String, serde_json::Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssueNode {
    number: u64,
    id: String,
    #[serde(default)]
    viewer_subscription: Option<String>,
    #[serde(default)]
    reaction_groups: Vec<GroupNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupNode {
    content: String,
    #[serde(default)]
    viewer_has_reacted: bool,
    reactors: Option<Count>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Count {
    total_count: u64,
}

impl IssuesData {
    /// The issues found, in the order asked; one GitHub couldn't find is
    /// left out.
    pub fn into_states(self, numbers: &[u64]) -> Vec<IssueViewerState> {
        let Some(repository) = self.repository else {
            return Vec::new();
        };
        numbers
            .iter()
            .filter_map(|n| repository.get(&format!("i{n}")))
            .filter_map(|value| serde_json::from_value::<IssueNode>(value.clone()).ok())
            .map(|node| {
                let thumbs = node
                    .reaction_groups
                    .iter()
                    .find(|g| g.content == "THUMBS_UP");
                IssueViewerState {
                    number: node.number,
                    // The description, as every GitHub issue and pull request
                    // names it; the number tells similar issues apart.
                    remote_id: perch_core::RemoteId::new("gh:body"),
                    handle: perch_core::RemoteHandle::new(node.id),
                    thumbs_up: thumbs
                        .and_then(|g| g.reactors.as_ref())
                        .map_or(0, |c| c.total_count),
                    viewer_thumbs_up: thumbs.is_some_and(|g| g.viewer_has_reacted),
                    viewer_subscription: node
                        .viewer_subscription
                        .unwrap_or_else(|| "UNSUBSCRIBED".to_string()),
                }
            })
            .collect()
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionData {
    update_subscription: Option<SubscriptionPayload>,
}

#[derive(Debug, Deserialize)]
struct SubscriptionPayload {
    subscribable: Option<Subscribable>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Subscribable {
    viewer_subscription: Option<String>,
}

impl SubscriptionData {
    pub fn state(self) -> Option<String> {
        self.update_subscription?.subscribable?.viewer_subscription
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_query_aliases_each_number() {
        let query = issues_query(&[57, 9]);
        assert!(query.contains("i57: issue(number: 57)"));
        assert!(query.contains("i9: issue(number: 9)"));
        assert!(query.contains("viewerSubscription"));
    }

    #[test]
    fn states_parse_in_the_order_asked_and_skip_the_missing() {
        let data: IssuesData = serde_json::from_value(serde_json::json!({
            "repository": {
                "i9": {
                    "number": 9, "id": "I_9", "viewerSubscription": "SUBSCRIBED",
                    "reactionGroups": [
                        { "content": "THUMBS_UP", "viewerHasReacted": true, "reactors": { "totalCount": 4 } },
                        { "content": "HEART", "viewerHasReacted": false, "reactors": { "totalCount": 1 } }
                    ]
                },
                "i57": {
                    "number": 57, "id": "I_57", "viewerSubscription": "IGNORED",
                    "reactionGroups": []
                },
                "i3": null
            }
        }))
        .unwrap();
        let states = data.into_states(&[57, 3, 9]);
        assert_eq!(states.len(), 2);
        assert_eq!(states[0].number, 57);
        assert_eq!(states[0].thumbs_up, 0);
        assert!(!states[0].viewer_thumbs_up);
        assert_eq!(states[0].viewer_subscription, "IGNORED");
        assert_eq!(states[1].handle.as_str(), "I_9");
        assert_eq!(states[1].remote_id.as_str(), "gh:body");
        assert_eq!(states[1].thumbs_up, 4);
        assert!(states[1].viewer_thumbs_up);
    }

    #[test]
    fn the_mutation_answer_parses() {
        let data: SubscriptionData = serde_json::from_value(serde_json::json!({
            "updateSubscription": { "subscribable": { "viewerSubscription": "SUBSCRIBED" } }
        }))
        .unwrap();
        assert_eq!(data.state().as_deref(), Some("SUBSCRIBED"));
    }
}
