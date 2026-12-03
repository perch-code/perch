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
