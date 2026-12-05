//! `perch_forge::validate_browse` took over from each adapter's own browse
//! check. This pins that it refuses exactly the queries each adapter refused
//! before: GitHub and GitLab refused none, and Bitbucket, Cloud and Data
//! Center alike, refused issues, a browse without a repository, and
//! involvement or non-blank text filters.

use std::sync::Arc;

use perch_core::{Config, ItemKind, RepoKey};
use perch_forge::{BrowseQuery, BrowseSort, FilterState, Forge, ForgeError, Involvement};

/// Build the provider `kind` at `host` the way the engine does, with a fixed
/// token so nothing is resolved from the environment or the network.
fn forge_for(kind: &str, host: &str) -> Arc<dyn Forge> {
    let config = Config::parse(&format!(
        "[forge.providers.under_test]\nkind='{kind}'\nhost='{host}'\n\
         [forge.providers.under_test.auth]\ntoken='fixture'"
    ))
    .unwrap();
    let forge_config = config.forge_by_id("under_test").unwrap();
    perch_forges::default_drivers()
        .build(&forge_config)
        .unwrap()
        .expect("a configured forge with credentials builds")
}

/// Which browse check an adapter ran before the free function.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Before {
    /// The trait's default, which refused nothing (GitHub and GitLab).
    Default,
    /// Bitbucket's own.
    Bitbucket,
}

impl Before {
    fn refused(self, query: &BrowseQuery) -> bool {
        match self {
            Self::Default => false,
            // Bitbucket's `validate_browse` as it was before it moved.
            Self::Bitbucket => {
                query.kind == Some(ItemKind::Issue)
                    || query.repos.is_empty()
                    || query.involvement != Involvement::Any
                    || query.text.as_deref().is_some_and(|s| !s.trim().is_empty())
            }
        }
    }
}

/// Every combination of what a browse can ask for, on `repo` or on none.
fn queries(repo: &RepoKey) -> Vec<BrowseQuery> {
    let mut all = Vec::new();
    for kind in [None, Some(ItemKind::PullRequest), Some(ItemKind::Issue)] {
        for repos in [Vec::new(), vec![repo.clone()]] {
            for involvement in [
                Involvement::Any,
                Involvement::AuthoredByMe,
                Involvement::ReviewRequestedFromMe,
                Involvement::AssignedToMe,
                Involvement::MentioningMe,
            ] {
                for text in [None, Some(""), Some(" \t"), Some("fix")] {
                    for state in [None, Some(FilterState::Open), Some(FilterState::Merged)] {
                        all.push(BrowseQuery {
                            repos: repos.clone(),
                            kind,
                            state,
                            involvement,
                            text: text.map(Into::into),
                            sort: BrowseSort::CreatedAsc,
                            limit: Some(5),
                        });
                    }
                }
            }
        }
    }
    all
}

const ADAPTERS: [(&str, &str, &str, Before); 5] = [
    ("github", "github.com", "owner/repo", Before::Default),
    ("github", "ghe.example.com", "owner/repo", Before::Default),
    (
        "gitlab",
        "gitlab.example.com",
        "group/sub/repo",
        Before::Default,
    ),
    (
        "bitbucket_cloud",
        "bitbucket.org",
        "workspace/repo",
        Before::Bitbucket,
    ),
    (
        "bitbucket_data_center",
        "bitbucket.example.com",
        "PROJ/repo",
        Before::Bitbucket,
    ),
];

#[test]
fn validate_browse_refuses_what_each_adapter_refused() {
    for (kind, host, path, before) in ADAPTERS {
        let forge = forge_for(kind, host);
        let repo = RepoKey::new(host, path).unwrap();
        let mut refusals = 0;
        for query in queries(&repo) {
            let checked = perch_forge::validate_browse(&*forge, &query);
            assert_eq!(
                checked.is_err(),
                before.refused(&query),
                "{kind} at {host}: {query:?} gave {checked:?}"
            );
            if let Err(error) = checked {
                refusals += 1;
                assert!(
                    matches!(error, ForgeError::Unsupported(_)),
                    "{kind}: {error:?}"
                );
            }
        }
        // Bitbucket refuses most of the matrix; the others none of it.
        assert_eq!(refusals > 0, before == Before::Bitbucket, "{kind}");
    }
}

/// Bitbucket's `browse` refuses what the check refuses, before resolving a
/// credential or asking the network.
#[tokio::test]
async fn bitbucket_browse_refuses_what_validate_browse_refuses() {
    for (kind, host, path, before) in ADAPTERS {
        if before != Before::Bitbucket {
            continue;
        }
        let forge = forge_for(kind, host);
        let repo = RepoKey::new(host, path).unwrap();
        for query in queries(&repo).into_iter().filter(|q| before.refused(q)) {
            let browsed = forge.browse(&query, None).await;
            assert!(
                matches!(browsed, Err(ForgeError::Unsupported(_))),
                "{kind}: {query:?} gave {browsed:?}"
            );
        }
    }
}
