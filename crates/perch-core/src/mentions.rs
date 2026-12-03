//! Account suggestions for mentions.

/// Someone who can be mentioned, as the suggestion list shows them: the
/// login, the name on their profile when they gave one, and the avatar.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct MentionableUser {
    pub login: String,
    pub name: Option<String>,
    pub avatar_url: String,
}
