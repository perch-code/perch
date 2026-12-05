//! GitHub REST and GraphQL request and response types.

pub mod assignees;
pub mod comments;
pub mod discussion;
pub mod items;
pub mod mentions;
pub mod model;
pub(crate) mod nodes;
pub mod pulls;
pub mod reactions;
pub mod references;
pub mod reviewers;
pub mod search;
pub mod subscription;
pub mod timeline;
pub mod users;
pub mod workflow_runs;

/// GitHub repositories always have two path segments, including on Enterprise.
pub(crate) fn repo_key(
    host: &str,
    slug: &str,
) -> Result<perch_core::RepoKey, perch_core::RepoKeyError> {
    if !slug
        .split_once('/')
        .is_some_and(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/'))
    {
        return Err(perch_core::RepoKeyError::InvalidPath(slug.to_owned()));
    }
    perch_core::RepoKey::new(host, slug)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_repository_names_are_scoped_to_the_responding_github_host() {
        let key = repo_key("Enterprise.Test", "Local/Fork").unwrap();
        assert_eq!(key.as_str(), "enterprise.test/Local/Fork");
        for name in [
            "",
            "/Owner/Repo",
            "git.example/Owner/Repo",
            "Owner/../Repo",
            "Owner/Repo#7",
        ] {
            assert!(repo_key("enterprise.test", name).is_err(), "{name}");
        }
    }
}
