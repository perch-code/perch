//! Account suggestions for mentions.

/// Someone who can be mentioned, as the suggestion list shows them: the
/// login, the name on their profile when they gave one, and the avatar.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct MentionableUser {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitbucket_account: Option<crate::BitbucketAccount>,
    /// Stable profile/reviewer identifier (the user slug on Bitbucket Data Center).
    pub login: String,
    /// Directory username to insert in an @mention when the forge distinguishes it from the slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention_username: Option<String>,
    pub name: Option<String>,
    pub avatar_url: String,
}

impl MentionableUser {
    /// Stable identity for reviewer writes. Cloud nicknames need not be unique.
    pub fn reviewer_id(&self) -> &str {
        self.bitbucket_account
            .as_ref()
            .and_then(crate::BitbucketAccount::id)
            .unwrap_or(&self.login)
    }
}
