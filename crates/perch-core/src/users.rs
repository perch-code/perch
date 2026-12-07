//! Account details shown in a profile card.

use serde::Deserialize;

/// Account details supplied by a forge.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct Profile {
    pub login: String,
    #[serde(default)]
    pub avatar_url: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    company: Option<String>,
    #[serde(default)]
    location: Option<String>,
}

impl Profile {
    pub fn new(
        login: String,
        avatar_url: String,
        name: Option<String>,
        company: Option<String>,
        location: Option<String>,
    ) -> Self {
        Self {
            login,
            avatar_url,
            name,
            company,
            location,
        }
    }

    /// The name they go by, when they gave one that is not their login
    /// again.
    pub fn name(&self) -> Option<&str> {
        filled(&self.name).filter(|name| *name != self.login)
    }

    /// Where they say they work: free text, `@slatedb` as often as a name.
    pub fn company(&self) -> Option<&str> {
        filled(&self.company)
    }

    pub fn location(&self) -> Option<&str> {
        filled(&self.location)
    }
}

/// A field with something in it.
fn filled(field: &Option<String>) -> Option<&str> {
    field
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// Stable identity fields supplied by Bitbucket Cloud. A nickname is display text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, serde::Serialize, Deserialize)]
pub struct BitbucketAccount {
    pub account_id: Option<String>,
    pub uuid: Option<String>,
}

impl BitbucketAccount {
    pub fn id(&self) -> Option<&str> {
        filled(&self.account_id).or_else(|| filled(&self.uuid))
    }

    pub fn matches(&self, other: &Self) -> bool {
        if let (Some(a), Some(b)) = (filled(&self.account_id), filled(&other.account_id)) {
            return a == b;
        }
        filled(&self.uuid)
            .zip(filled(&other.uuid))
            .is_some_and(|(a, b)| {
                a.trim_matches(['{', '}'])
                    .eq_ignore_ascii_case(b.trim_matches(['{', '}']))
            })
    }
}

/// The identity verified on the account that owns a repository.
#[derive(Debug, Clone)]
pub enum AccountIdentity {
    Login(String),
    BitbucketCloud {
        login: String,
        account: BitbucketAccount,
    },
}

impl AccountIdentity {
    pub fn login(&self) -> &str {
        match self {
            Self::Login(login) | Self::BitbucketCloud { login, .. } => login,
        }
    }

    /// Bitbucket Cloud namespaces name workspaces, which can have a different owner.
    pub fn owns_namespace(&self, namespace: &str) -> bool {
        matches!(self, Self::Login(login) if !login.is_empty() && login.eq_ignore_ascii_case(namespace))
    }

    pub fn matches_author(&self, login: &str, author: Option<&BitbucketAccount>) -> bool {
        match self {
            Self::Login(reader) => {
                author.is_none() && !reader.is_empty() && reader.eq_ignore_ascii_case(login)
            }
            Self::BitbucketCloud { account, .. } => {
                author.is_some_and(|author| account.matches(author))
            }
        }
    }
}
