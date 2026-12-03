pub use perch_core::users::*;

use serde::Deserialize;

/// The account fields read from GitHub's user endpoint.
#[derive(Deserialize)]
pub struct ProfilePayload {
    login: String,
    #[serde(default)]
    avatar_url: String,
    name: Option<String>,
    company: Option<String>,
    location: Option<String>,
}

impl From<ProfilePayload> for Profile {
    fn from(payload: ProfilePayload) -> Self {
        Profile::new(
            payload.login,
            payload.avatar_url,
            payload.name,
            payload.company,
            payload.location,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_fields_and_a_name_that_is_the_login_are_left_out() {
        let profile: Profile = serde_json::from_str::<ProfilePayload>(
            r#"{"login":"nomiero","avatar_url":"https://avatars/1","name":"nomiero",
                "company":"  ","location":null}"#,
        )
        .unwrap()
        .into();
        assert_eq!(profile.name(), None);
        assert_eq!(profile.company(), None);
        assert_eq!(profile.location(), None);

        let profile: Profile = serde_json::from_str::<ProfilePayload>(
            r#"{"login":"rohan","name":"Rohan D","company":" @slatedb ","location":"Lisbon"}"#,
        )
        .unwrap()
        .into();
        assert_eq!(profile.name(), Some("Rohan D"));
        assert_eq!(profile.company(), Some("@slatedb"));
        assert_eq!(profile.location(), Some("Lisbon"));
        assert_eq!(profile.avatar_url, "");
    }
}
