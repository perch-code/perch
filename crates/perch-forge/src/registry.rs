//! Registry holding all active forge instances for one Perch session.

use std::sync::Arc;

use perch_core::{ForgeId, RepoKey};

use crate::traits::{Forge, ParsedForgeUrl};

/// Routes repository keys, hostnames, remote URLs, and pasted browser links
/// to the configured `Forge` that owns them.
#[derive(Default, Clone)]
pub struct ForgeRegistry {
    forges: Vec<Arc<dyn Forge>>,
}

impl ForgeRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a forge instance. Replaces any existing entry with the same id.
    pub fn register(&mut self, forge: Arc<dyn Forge>) {
        if let Some(slot) = self.forges.iter_mut().find(|existing| {
            existing
                .id()
                .as_str()
                .eq_ignore_ascii_case(forge.id().as_str())
        }) {
            *slot = forge;
        } else {
            self.forges.push(forge);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.forges.is_empty()
    }

    pub fn len(&self) -> usize {
        self.forges.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn Forge>> {
        self.forges.iter()
    }

    pub fn by_id(&self, id: &ForgeId) -> Option<Arc<dyn Forge>> {
        self.forges
            .iter()
            .find(|f| f.id().as_str().eq_ignore_ascii_case(id.as_str()))
            .cloned()
    }

    pub fn by_host(&self, host: &str) -> Option<Arc<dyn Forge>> {
        self.forges
            .iter()
            .find(|f| f.host().eq_ignore_ascii_case(host))
            .cloned()
    }

    pub fn for_repo(&self, repo: &RepoKey) -> Option<Arc<dyn Forge>> {
        self.by_host(repo.host())
    }

    pub fn hosts(&self) -> Vec<&str> {
        self.forges.iter().map(|f| f.host()).collect()
    }

    /// Match a git remote URL against every registered forge.
    pub fn parse_remote_url(&self, url: &str) -> Option<(Arc<dyn Forge>, RepoKey)> {
        self.forges
            .iter()
            .find_map(|f| f.parse_remote_url(url).map(|key| (Arc::clone(f), key)))
    }

    /// Match a pasted browser URL against every registered forge.
    pub fn parse_web_url(&self, url: &str) -> Option<(Arc<dyn Forge>, ParsedForgeUrl)> {
        self.forges
            .iter()
            .find_map(|f| f.parse_web_url(url).map(|parsed| (Arc::clone(f), parsed)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capabilities::ForgeCapabilities;
    use crate::error::ForgeError;
    use crate::query::{BrowsePage, BrowseQuery, Conditional};
    use crate::traits::*;
    use perch_core::{
        ChangeRefSpec, CommentRef, Discussion, ForgeKind, GitProtocol, ItemKind, MentionableUser,
        MergeResult, Profile, PullEvent, PullRequest, PullRequestOverview, RemoteId, SubjectKey,
    };

    struct StubForge {
        id: ForgeId,
        kind: ForgeKind,
        host: String,
    }

    impl Forge for StubForge {
        fn id(&self) -> &ForgeId {
            &self.id
        }
        fn kind(&self) -> ForgeKind {
            self.kind
        }
        fn host(&self) -> &str {
            &self.host
        }
        fn capabilities(&self) -> ForgeCapabilities {
            ForgeCapabilities::CI_CHECKS
        }
        fn parse_remote_url(&self, url: &str) -> Option<RepoKey> {
            let prefix = format!("git@{}:", self.host);
            let path = url.strip_prefix(&prefix)?;
            RepoKey::new(&self.host, path).ok()
        }
        fn clone_url(&self, repo: &RepoKey, _protocol: GitProtocol) -> String {
            format!("git@{}:{}.git", self.host, repo.path())
        }
        fn web_url(&self, target: &WebUrlTarget) -> String {
            match target {
                WebUrlTarget::Repo(r) => format!("https://{}/{}", r.host(), r.path()),
                _ => format!("https://{}", self.host),
            }
        }
        fn parse_web_url(&self, url: &str) -> Option<ParsedForgeUrl> {
            let prefix = format!("https://{}/", self.host);
            let rest = url.strip_prefix(&prefix)?;
            let (path, num) = rest.split_once("/-/merge_requests/")?;
            let number = num.parse().ok()?;
            Some(ParsedForgeUrl {
                subject: SubjectKey::new(
                    RepoKey::new(&self.host, path).ok()?,
                    ItemKind::PullRequest,
                    number,
                ),
                comment_id: None,
            })
        }
        fn change_ref_spec(&self, number: u64, head_sha: &str) -> ChangeRefSpec {
            ChangeRefSpec::gitlab(number, head_sha)
        }
        fn template_paths(&self, _kind: ItemKind) -> &'static [&'static str] {
            &[]
        }
        fn git_credential_username(&self) -> &'static str {
            "oauth2"
        }
        fn viewer(&self) -> BoxFuture<'_, Result<ViewerIdentity, ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn profile<'a>(
            &'a self,
            _login: &'a str,
        ) -> BoxFuture<'a, Result<Option<Profile>, ForgeError>> {
            Box::pin(async { Ok(None) })
        }
        fn fetch_media<'a>(&'a self, _url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn fetch_change_request<'a>(
            &'a self,
            _key: &'a SubjectKey,
        ) -> BoxFuture<'a, Result<PullRequest, ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn fetch_change_overview<'a>(
            &'a self,
            _key: &'a SubjectKey,
        ) -> BoxFuture<'a, Result<PullRequestOverview, ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn find_change_for_branch<'a>(
            &'a self,
            _repo: &'a RepoKey,
            _head_repo: &'a RepoKey,
            _branch: &'a str,
            _etag: Option<&'a str>,
        ) -> BoxFuture<'a, Result<Conditional<Option<PullRequest>>, ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn create_change_request(
            &self,
            _req: CreateChangeRequest,
        ) -> BoxFuture<'_, Result<PullRequest, ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn merge_change_request<'a>(
            &'a self,
            _key: &'a SubjectKey,
            _opts: MergeOptions,
        ) -> BoxFuture<'a, Result<MergeResult, ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn set_change_state<'a>(
            &'a self,
            _key: &'a SubjectKey,
            _action: ChangeStateAction,
        ) -> BoxFuture<'a, Result<(), ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn set_change_draft<'a>(
            &'a self,
            _key: &'a SubjectKey,
            _draft: bool,
        ) -> BoxFuture<'a, Result<(), ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn set_requested_reviewers<'a>(
            &'a self,
            _key: &'a SubjectKey,
            _reviewers: &'a [String],
        ) -> BoxFuture<'a, Result<(), ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn fetch_discussion<'a>(
            &'a self,
            _key: &'a SubjectKey,
        ) -> BoxFuture<'a, Result<Discussion, ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn fetch_timeline<'a>(
            &'a self,
            _key: &'a SubjectKey,
        ) -> BoxFuture<'a, Result<Vec<PullEvent>, ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn create_conversation_comment<'a>(
            &'a self,
            _key: &'a SubjectKey,
            _body: &'a str,
        ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn create_inline_comment<'a>(
            &'a self,
            _key: &'a SubjectKey,
            _draft: InlineCommentDraft,
        ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn reply_to_discussion<'a>(
            &'a self,
            _key: &'a SubjectKey,
            _discussion_id: &'a RemoteId,
            _body: &'a str,
        ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn update_comment<'a>(
            &'a self,
            _target: &'a CommentRef,
            _body: &'a str,
        ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn delete_comment<'a>(
            &'a self,
            _target: &'a CommentRef,
        ) -> BoxFuture<'a, Result<(), ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn set_discussion_resolved<'a>(
            &'a self,
            _key: &'a SubjectKey,
            _discussion_id: &'a RemoteId,
            _resolved: bool,
        ) -> BoxFuture<'a, Result<bool, ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn submit_review<'a>(
            &'a self,
            _key: &'a SubjectKey,
            _review: ReviewSubmission,
        ) -> BoxFuture<'a, Result<(), ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn browse<'a>(
            &'a self,
            _query: &'a BrowseQuery,
            _cursor: Option<&'a str>,
        ) -> BoxFuture<'a, Result<BrowsePage, ForgeError>> {
            Box::pin(async { Err(ForgeError::Unsupported("stub")) })
        }
        fn mentionable_users<'a>(
            &'a self,
            _repo: &'a RepoKey,
            _prefix: &'a str,
        ) -> BoxFuture<'a, Result<Vec<MentionableUser>, ForgeError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    #[test]
    fn registry_routes_by_id_host_repo_remote_and_web_url() {
        let mut reg = ForgeRegistry::new();
        reg.register(Arc::new(StubForge {
            id: ForgeId::new("github"),
            kind: ForgeKind::GitHub,
            host: "github.com".into(),
        }));
        reg.register(Arc::new(StubForge {
            id: ForgeId::new("work-gitlab"),
            kind: ForgeKind::GitLab,
            host: "gitlab.internal.example".into(),
        }));

        assert_eq!(reg.len(), 2);
        assert_eq!(
            reg.by_host("GITLAB.INTERNAL.EXAMPLE")
                .unwrap()
                .id()
                .as_str(),
            "work-gitlab"
        );

        let key = RepoKey::new("gitlab.internal.example", "org/sub/repo").unwrap();
        assert_eq!(reg.for_repo(&key).unwrap().kind(), ForgeKind::GitLab);

        let (forge, parsed_key) = reg
            .parse_remote_url("git@gitlab.internal.example:org/sub/repo.git")
            .unwrap();
        assert_eq!(forge.id().as_str(), "work-gitlab");
        assert_eq!(parsed_key, key);

        let (forge, parsed_url) = reg
            .parse_web_url("https://gitlab.internal.example/org/sub/repo/-/merge_requests/77")
            .unwrap();
        assert_eq!(forge.id().as_str(), "work-gitlab");
        assert_eq!(parsed_url.subject.number, 77);
        assert_eq!(parsed_url.subject.repo, key);
    }
}
