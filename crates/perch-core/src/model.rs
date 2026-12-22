//! Notification threads and their cached item and workflow snapshots.

use crate::{ForgeId, RepoKey};
use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize};

use crate::items::SubjectKind as ItemKind;
fn deserialize_opt_forge_id<'de, D>(deserializer: D) -> Result<Option<ForgeId>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    let Some(raw) = opt.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    ForgeId::new(raw)
        .map(Some)
        .map_err(serde::de::Error::custom)
}

/// A notification thread, as returned by `GET /notifications`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub id: String,
    /// Owning configured forge account. `None` only for legacy pre-Plan-1c rows
    /// or unpopulated in-memory fixtures before route binding.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_forge_id"
    )]
    pub forge: Option<ForgeId>,
    pub unread: bool,
    /// A Perch-only unread reminder. GitHub's public API can mark a thread
    /// read, but has no inverse operation. Cached threads retain this bit so
    /// the reminder survives restarts and inbox refreshes. It holds while
    /// GitHub reports the thread read, through later revisions too, and
    /// goes when the thread is viewed in Perch or GitHub reports it
    /// unread. A thread put away as Done loses it at the next list GitHub
    /// sends, which is what the Done list then holds.
    #[serde(default)]
    pub local_unread: bool,
    /// Perch marked this revision of the thread read, and GitHub took the
    /// request. GitHub's list can go on reporting the revision unread for
    /// a while after, and a snapshot taken then must not undo what it
    /// accepted: the bit is carried while the revision stands, and goes
    /// with newer activity or Mark Unread.
    #[serde(default)]
    pub local_read: bool,
    /// When the reader moved the thread back to the inbox, if they did.
    /// The automatic Done of a closed subject's notification leaves alone
    /// a close from before then: the reader had it in front of them and
    /// wanted the row, and a poll later it would be gone again. A close
    /// after it is marked Done as any other. Kept by thread, not by
    /// revision: GitHub moves `updated_at` some twenty seconds after the
    /// reader's own merge, which is no news.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "ts_opt")]
    pub restored_at: Option<Timestamp>,
    /// When the reader pinned this notification in Perch's inbox.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "ts_opt")]
    pub pinned_at: Option<Timestamp>,
    pub reason: Reason,
    #[serde(with = "ts")]
    pub updated_at: Timestamp,
    #[serde(default, with = "ts_opt")]
    pub last_read_at: Option<Timestamp>,
    pub subject: Subject,
    pub repository: Repository,
    /// What a look at the pull request or the issue found, once one has
    /// been taken: who opened it, and the state it is in. `None` until
    /// then, and for every other kind of subject.
    #[serde(default)]
    pub subject_snapshot: Option<SubjectSnapshot>,
    /// The run a workflow run notification is about, once a look has
    /// found it. `None` until then, and for every other kind of subject.
    #[serde(default)]
    pub run_snapshot: Option<RunSnapshot>,
    /// Verdict announced in a check-suite notification title when it could
    /// be parsed from the thread metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_verdict: Option<crate::CheckRunState>,
    /// When a thread snoozed in Perch comes back to the inbox. Set only on
    /// the threads of Show › Snoozed; the mark itself is kept beside the
    /// Done marks, not in the thread.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "ts_opt")]
    pub snoozed_until: Option<Timestamp>,
}

impl Thread {
    /// The issue or PR number, parsed from the tail of the subject API URL,
    /// which is how a notification is matched to its item.
    pub fn number_hint(&self) -> Option<u64> {
        let url = self.subject.url.as_deref()?;
        url.rsplit('/').next()?.parse().ok()
    }

    /// The kind and number of the Perch item this thread is about in its repository.
    pub fn subject_identity(&self) -> Option<(ItemKind, u64)> {
        let kind = match self.subject.kind {
            SubjectKind::Issue => ItemKind::Issue,
            SubjectKind::PullRequest => ItemKind::PullRequest,
            _ => return None,
        };
        Some((kind, self.number_hint()?))
    }

    /// Whether the thread is the notification about the given pull
    /// request or issue: the one viewing it reads, whichever row it was
    /// opened from, and whose unread state that row shows.
    pub fn is_about(&self, repo: &RepoKey, kind: ItemKind, number: u64) -> bool {
        &self.repository.key == repo && self.subject_identity() == Some((kind, number))
    }

    /// Whether the subject wants looking at: a pull request or an issue
    /// with a number, whose snapshot is missing or was taken before the
    /// thread's latest activity. A pull request's snapshot from before
    /// the look asked for its churn is taken again too, and a closed one's
    /// from before it asked when it closed and who closed it.
    pub fn wants_snapshot(&self) -> bool {
        self.subject_identity().is_some()
            && self.subject_snapshot.as_ref().is_none_or(|snapshot| {
                snapshot.at < self.updated_at
                    || snapshot.participants.is_none()
                    || (self.subject.kind == SubjectKind::PullRequest && snapshot.churn.is_none())
                    || (snapshot.state.is_closed()
                        && (snapshot.closed_at.is_none() || snapshot.closed_by.is_none()))
            })
    }
}

/// Merge per-account notification lists into one newest-first inbox while
/// preserving each account's own order.
///
/// GitHub orders its inbox by when it last notified the reader rather than by
/// `updated_at`, which also moves for things that notify no one (the reader's
/// own comment or review, an edited comment, a label). A single account is
/// returned in its exact order; multiple accounts are interleaved by each
/// list's monotonically non-increasing effective time (the running minimum of
/// `updated_at` from top to bottom).
pub fn merge_account_threads(groups: Vec<Vec<Thread>>) -> Vec<Thread> {
    let mut non_empty: Vec<Vec<Thread>> = groups
        .into_iter()
        .filter(|group| !group.is_empty())
        .collect();
    if non_empty.is_empty() {
        return Vec::new();
    }
    if non_empty.len() == 1 {
        return non_empty.pop().unwrap();
    }
    let total: usize = non_empty.iter().map(Vec::len).sum();
    let mut iters: Vec<_> = non_empty
        .into_iter()
        .map(|group| {
            let mut bound = Timestamp::MAX;
            let stamped: Vec<(Timestamp, Thread)> = group
                .into_iter()
                .map(|thread| {
                    bound = bound.min(thread.updated_at);
                    (bound, thread)
                })
                .collect();
            stamped.into_iter().peekable()
        })
        .collect();
    let mut out = Vec::with_capacity(total);
    while let Some((best_idx, _)) = iters
        .iter_mut()
        .enumerate()
        .filter_map(|(i, iter)| iter.peek().map(|(at, _)| (i, *at)))
        .max_by(|(i_a, at_a), (i_b, at_b)| at_a.cmp(at_b).then_with(|| i_b.cmp(i_a)))
    {
        if let Some((_, thread)) = iters[best_idx].next() {
            out.push(thread);
        }
    }
    out
}

/// What one look at a notification's pull request or issue found: who
/// opened it, the state it was in, and on a pull request its churn and
/// whether a review is still wanted.
///
/// The notifications API says the subject's title and kind and nothing
/// else. This is asked for after the thread arrives, and kept on the
/// thread so its row has a face and a state before the next look.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SubjectSnapshot {
    /// Empty when the account that opened it is gone.
    pub author_login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_account: Option<Box<crate::BitbucketAccount>>,
    pub author_avatar_url: String,
    pub state: SubjectState,
    /// A pull request's additions and deletions, as GitHub counts them.
    /// `None` on an issue, and on a snapshot taken before this was asked
    /// for.
    #[serde(default)]
    pub churn: Option<(u32, u32)>,
    /// Whether someone has been asked to review the pull request and has
    /// not yet.
    #[serde(default)]
    pub review_requested: bool,
    /// Who acted on it most recently, most recent first, at most three.
    /// `None` on a snapshot taken before this was asked for.
    #[serde(default)]
    pub participants: Option<Vec<Participant>>,
    /// When a pull request was merged or closed, or an issue closed. `None`
    /// while it is open, and on a snapshot taken before this was asked for
    /// or whose state Perch settled without a look.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "ts_opt")]
    pub closed_at: Option<Timestamp>,
    /// Who merged or closed it last, by login: the actor of its latest
    /// close. Empty when GitHub names nobody (the account is gone). `None`
    /// while it is open, and on a snapshot taken before this was asked for
    /// or whose state Perch settled without a look.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_by: Option<String>,
    /// The thread's `updated_at` when the look was taken. Activity since
    /// can have changed the state, so a thread newer than this is looked
    /// at again.
    #[serde(with = "ts")]
    pub at: Timestamp,
}

/// Someone who acted on a pull request or an issue: opened it, commented
/// on it, reviewed it, or wrote its latest commit.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Participant {
    pub login: String,
    pub avatar_url: String,
}

/// Where a workflow run notification's run is, once a look has found it.
///
/// A `CheckSuite` notification names its workflow and branch in its title
/// and carries no URL. The run is asked for after the thread arrives and
/// kept on the thread, so its row opens the run itself rather than the
/// repository's Actions page.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RunSnapshot {
    pub html_url: String,
    /// The thread's `updated_at` when the look was taken. A re-run moves
    /// the thread on, and its run is looked for again.
    #[serde(with = "ts")]
    pub at: Timestamp,
}

/// Why GitHub sent this notification.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Reason {
    Assign,
    Author,
    Comment,
    CiActivity,
    Invitation,
    Manual,
    Mention,
    ReviewRequested,
    SecurityAlert,
    StateChange,
    Subscribed,
    TeamMention,
    Other(String),
}

impl Reason {
    /// The string GitHub uses on the wire. Serializing this rather than the
    /// variant name keeps a cached thread lossless across a round trip.
    pub fn wire(&self) -> &str {
        match self {
            Reason::Assign => "assign",
            Reason::Author => "author",
            Reason::Comment => "comment",
            Reason::CiActivity => "ci_activity",
            Reason::Invitation => "invitation",
            Reason::Manual => "manual",
            Reason::Mention => "mention",
            Reason::ReviewRequested => "review_requested",
            Reason::SecurityAlert => "security_alert",
            Reason::StateChange => "state_change",
            Reason::Subscribed => "subscribed",
            Reason::TeamMention => "team_mention",
            Reason::Other(s) => s,
        }
    }

    /// The wording GitHub's web UI shows in the right-hand badge.
    pub fn label(&self) -> &str {
        match self {
            Reason::Assign => "assigned",
            Reason::Author => "author",
            Reason::Comment => "commented",
            Reason::CiActivity => "ci activity",
            Reason::Invitation => "invited",
            Reason::Manual => "subscribed",
            Reason::Mention => "mention",
            Reason::ReviewRequested => "review requested",
            Reason::SecurityAlert => "security alert",
            Reason::StateChange => "state change",
            Reason::Subscribed => "subscribed",
            Reason::TeamMention => "team mentioned",
            Reason::Other(s) => s,
        }
    }
}

impl Serialize for Reason {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.wire())
    }
}

impl<'de> Deserialize<'de> for Reason {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(match s.as_str() {
            "assign" => Reason::Assign,
            "author" => Reason::Author,
            "comment" => Reason::Comment,
            "ci_activity" => Reason::CiActivity,
            "invitation" => Reason::Invitation,
            "manual" => Reason::Manual,
            "mention" => Reason::Mention,
            "review_requested" => Reason::ReviewRequested,
            "security_alert" => Reason::SecurityAlert,
            "state_change" => Reason::StateChange,
            "subscribed" => Reason::Subscribed,
            "team_mention" => Reason::TeamMention,
            _ => Reason::Other(s),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Subject {
    pub title: String,
    #[serde(rename = "type")]
    pub kind: SubjectKind,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub latest_comment_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SubjectKind {
    Issue,
    PullRequest,
    Discussion,
    Commit,
    Release,
    CheckSuite,
    RepositoryVulnerabilityAlert,
    Other(String),
}

impl SubjectKind {
    pub fn wire(&self) -> &str {
        match self {
            SubjectKind::Issue => "Issue",
            SubjectKind::PullRequest => "PullRequest",
            SubjectKind::Discussion => "Discussion",
            SubjectKind::Commit => "Commit",
            SubjectKind::Release => "Release",
            SubjectKind::CheckSuite => "CheckSuite",
            SubjectKind::RepositoryVulnerabilityAlert => "RepositoryVulnerabilityAlert",
            SubjectKind::Other(s) => s,
        }
    }
}

impl Serialize for SubjectKind {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.wire())
    }
}

impl<'de> Deserialize<'de> for SubjectKind {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(match s.as_str() {
            "Issue" => SubjectKind::Issue,
            "PullRequest" => SubjectKind::PullRequest,
            "Discussion" => SubjectKind::Discussion,
            "Commit" => SubjectKind::Commit,
            "Release" => SubjectKind::Release,
            "CheckSuite" => SubjectKind::CheckSuite,
            "RepositoryVulnerabilityAlert" => SubjectKind::RepositoryVulnerabilityAlert,
            _ => SubjectKind::Other(s),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Repository {
    #[serde(alias = "full_name")]
    pub key: RepoKey,
    /// Stored under the historical cache key `owner`.
    #[serde(rename = "owner", default, deserialize_with = "cached_owner_avatar")]
    pub owner_avatar_url: String,
}

/// Older thread records can contain the original nested owner.
fn cached_owner_avatar<'de, D: Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum CachedAvatar {
        Flat(String),
        Legacy {
            #[serde(default)]
            avatar_url: String,
        },
    }
    Ok(match CachedAvatar::deserialize(de)? {
        CachedAvatar::Flat(url) => url,
        CachedAvatar::Legacy { avatar_url } => avatar_url,
    })
}

/// The state an issue or pull request is in, as its row and its header
/// draw it. Derived from the item's snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SubjectState {
    IssueOpen,
    IssueClosed,
    IssueNotPlanned,
    PrOpen,
    PrDraft,
    PrMerged,
    PrClosed,
}

impl SubjectState {
    /// Merged or closed, or an issue closed either way.
    pub fn is_closed(self) -> bool {
        matches!(
            self,
            SubjectState::PrMerged
                | SubjectState::PrClosed
                | SubjectState::IssueClosed
                | SubjectState::IssueNotPlanned
        )
    }

    /// Whether this state belongs to a pull/merge request or an issue.
    pub fn kind(self) -> ItemKind {
        match self {
            SubjectState::PrOpen
            | SubjectState::PrDraft
            | SubjectState::PrMerged
            | SubjectState::PrClosed => ItemKind::PullRequest,
            SubjectState::IssueOpen | SubjectState::IssueClosed | SubjectState::IssueNotPlanned => {
                ItemKind::Issue
            }
        }
    }
}

/// GitHub emits RFC 3339 with a `Z` suffix, which `jiff::Timestamp` parses.
pub mod ts {
    use jiff::Timestamp;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &Timestamp, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&t.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Timestamp, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

mod ts_opt {
    use jiff::Timestamp;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &Option<Timestamp>, s: S) -> Result<S::Ok, S::Error> {
        match t {
            Some(t) => s.serialize_str(&t.to_string()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Timestamp>, D::Error> {
        let s = Option::<String>::deserialize(d)?;
        match s {
            Some(s) => s.parse().map(Some).map_err(serde::de::Error::custom),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_reasons_map_to_variants() {
        let cases = [
            (r#""review_requested""#, Reason::ReviewRequested),
            (r#""team_mention""#, Reason::TeamMention),
            (r#""ci_activity""#, Reason::CiActivity),
            (r#""subscribed""#, Reason::Subscribed),
        ];
        for (json, want) in cases {
            assert_eq!(serde_json::from_str::<Reason>(json).unwrap(), want);
        }
    }

    #[test]
    fn unknown_reason_falls_back_to_other() {
        let r: Reason = serde_json::from_str(r#""brand_new_reason""#).unwrap();
        assert_eq!(r, Reason::Other("brand_new_reason".into()));
        assert_eq!(r.label(), "brand_new_reason");
    }

    #[test]
    fn unknown_subject_kind_falls_back_to_other() {
        let k: SubjectKind = serde_json::from_str(r#""Sponsorship""#).unwrap();
        assert_eq!(k, SubjectKind::Other("Sponsorship".into()));
    }

    #[test]
    fn number_is_parsed_from_subject_url() {
        let t = thread_with_url(Some(
            "https://api.github.com/repos/slatedb/slatedb/issues/2097",
        ));
        assert_eq!(t.number_hint(), Some(2097));
    }

    #[test]
    fn number_hint_is_none_without_a_url() {
        assert_eq!(thread_with_url(None).number_hint(), None);
    }

    #[test]
    fn a_subject_wants_a_look_until_one_is_taken_after_its_latest_activity() {
        let mut t = thread_with_url(Some("https://api.github.com/repos/a/b/issues/9"));
        assert!(t.wants_snapshot());

        // A look taken for this revision of the thread settles it.
        t.subject_snapshot = Some(SubjectSnapshot {
            closed_at: None,
            closed_by: None,
            author_account: None,
            author_login: "someone".into(),
            author_avatar_url: "https://avatars/2".into(),
            state: SubjectState::IssueOpen,
            churn: None,
            review_requested: false,
            participants: Some(vec![]),
            at: t.updated_at,
        });
        assert!(!t.wants_snapshot());

        // Activity since the look may have closed it.
        t.updated_at = "2026-09-18T18:00:00Z".parse().unwrap();
        assert!(t.wants_snapshot());

        // Only a pull request or an issue has anyone who opened it.
        t.subject.kind = SubjectKind::CheckSuite;
        assert!(!t.wants_snapshot());
        t.subject.kind = SubjectKind::PullRequest;
        t.subject.url = None;
        assert!(!t.wants_snapshot());
    }

    #[test]
    fn a_pull_requests_snapshot_without_its_churn_is_taken_again() {
        let mut t = thread_with_url(Some("https://api.github.com/repos/a/b/pulls/9"));
        t.subject.kind = SubjectKind::PullRequest;
        let mut snapshot = SubjectSnapshot {
            closed_at: None,
            closed_by: None,
            author_account: None,
            author_login: "someone".into(),
            author_avatar_url: "https://avatars/2".into(),
            state: SubjectState::PrOpen,
            churn: None,
            review_requested: false,
            participants: Some(vec![]),
            at: t.updated_at,
        };
        // Taken by a version that did not ask.
        t.subject_snapshot = Some(snapshot.clone());
        assert!(t.wants_snapshot());
        snapshot.churn = Some((12, 3));
        t.subject_snapshot = Some(snapshot.clone());
        assert!(!t.wants_snapshot());

        // An issue has no churn to wait for.
        t.subject.kind = SubjectKind::Issue;
        snapshot.churn = None;
        t.subject_snapshot = Some(snapshot);
        assert!(!t.wants_snapshot());
    }

    #[test]
    fn a_snapshot_without_its_participants_is_taken_again() {
        let mut t = thread_with_url(Some("https://api.github.com/repos/a/b/issues/9"));
        let mut snapshot = SubjectSnapshot {
            closed_at: None,
            closed_by: None,
            author_account: None,
            author_login: "someone".into(),
            author_avatar_url: "https://avatars/2".into(),
            state: SubjectState::IssueOpen,
            churn: None,
            review_requested: false,
            participants: None,
            at: t.updated_at,
        };
        // Taken by a version that did not ask.
        t.subject_snapshot = Some(snapshot.clone());
        assert!(t.wants_snapshot());
        // Asked, and nobody there: settled all the same.
        snapshot.participants = Some(vec![]);
        t.subject_snapshot = Some(snapshot);
        assert!(!t.wants_snapshot());
    }

    #[test]
    fn a_snapshot_round_trips_through_the_cache_and_is_absent_from_the_wire() {
        let mut t = thread_with_url(Some("https://api.github.com/repos/a/b/pulls/9"));
        t.subject_snapshot = Some(SubjectSnapshot {
            closed_at: None,
            closed_by: None,
            author_account: None,
            author_login: "someone".into(),
            author_avatar_url: "https://avatars/2".into(),
            state: SubjectState::PrMerged,
            churn: Some((1192, 36)),
            review_requested: true,
            participants: Some(vec![Participant {
                login: "someone".into(),
                avatar_url: "https://avatars/2".into(),
            }]),
            at: t.updated_at,
        });
        let json = serde_json::to_string(&t).unwrap();
        let back: Thread = serde_json::from_str(&json).unwrap();
        assert_eq!(back, t);

        // A snapshot cached before the churn was asked for still reads,
        // with none.
        let mut older: serde_json::Value = serde_json::from_str(&json).unwrap();
        let snapshot = older["subject_snapshot"].as_object_mut().unwrap();
        snapshot.remove("churn");
        snapshot.remove("review_requested");
        snapshot.remove("participants");
        let older: Thread = serde_json::from_value(older).unwrap();
        let snapshot = older.subject_snapshot.unwrap();
        assert_eq!(snapshot.churn, None);
        assert!(!snapshot.review_requested);
        assert_eq!(snapshot.participants, None);

        // GitHub's payload has no such field, and is not refused for it.
        let mut from_wire: serde_json::Value = serde_json::from_str(&json).unwrap();
        from_wire
            .as_object_mut()
            .unwrap()
            .remove("subject_snapshot");
        let bare: Thread = serde_json::from_value(from_wire).unwrap();
        assert_eq!(bare.subject_snapshot, None);
    }

    #[test]
    fn a_found_run_round_trips_through_the_cache_and_is_absent_from_the_wire() {
        let mut t = thread_with_url(None);
        t.subject.kind = SubjectKind::CheckSuite;
        t.run_snapshot = Some(RunSnapshot {
            html_url: "https://github.com/a/b/actions/runs/1".into(),
            at: t.updated_at,
        });
        let json = serde_json::to_string(&t).unwrap();
        let back: Thread = serde_json::from_str(&json).unwrap();
        assert_eq!(back, t);

        // GitHub's payload has no such field, nor do rows cached before
        // runs were looked for, and neither is refused for it.
        let mut from_wire: serde_json::Value = serde_json::from_str(&json).unwrap();
        from_wire.as_object_mut().unwrap().remove("run_snapshot");
        let bare: Thread = serde_json::from_value(from_wire).unwrap();
        assert_eq!(bare.run_snapshot, None);
    }

    #[test]
    fn a_thread_is_about_its_subject_by_repository_kind_and_number() {
        let issue = thread_with_url(Some("https://api.github.com/repos/a/b/issues/42"));
        assert!(issue.is_about(&RepoKey::github("a/b").unwrap(), ItemKind::Issue, 42));
        assert!(
            issue.is_about(&RepoKey::github("A/B").unwrap(), ItemKind::Issue, 42),
            "as GitHub spells it, or not"
        );
        assert!(
            !issue.is_about(&RepoKey::github("a/b").unwrap(), ItemKind::PullRequest, 42),
            "a pull request is not the issue"
        );
        assert!(!issue.is_about(&RepoKey::github("a/b").unwrap(), ItemKind::Issue, 43));
        assert!(!issue.is_about(&RepoKey::github("a/c").unwrap(), ItemKind::Issue, 42));

        let mut pull = thread_with_url(Some("https://api.github.com/repos/a/b/pulls/42"));
        pull.subject.kind = SubjectKind::PullRequest;
        assert!(pull.is_about(&RepoKey::github("a/b").unwrap(), ItemKind::PullRequest, 42));
        assert!(!pull.is_about(&RepoKey::github("a/b").unwrap(), ItemKind::Issue, 42));

        // A subject with no number is about nothing an item can be.
        let mut run = thread_with_url(None);
        run.subject.kind = SubjectKind::CheckSuite;
        assert!(!run.is_about(&RepoKey::github("a/b").unwrap(), ItemKind::PullRequest, 42));
    }

    #[test]
    fn enums_round_trip_through_their_wire_format() {
        for reason in [
            Reason::ReviewRequested,
            Reason::CiActivity,
            Reason::Subscribed,
            Reason::Other("something_new".into()),
        ] {
            let json = serde_json::to_string(&reason).unwrap();
            assert_eq!(serde_json::from_str::<Reason>(&json).unwrap(), reason);
        }

        for kind in [
            SubjectKind::PullRequest,
            SubjectKind::Issue,
            SubjectKind::Other("Sponsorship".into()),
        ] {
            let json = serde_json::to_string(&kind).unwrap();
            assert_eq!(serde_json::from_str::<SubjectKind>(&json).unwrap(), kind);
        }
    }

    #[test]
    fn an_older_cached_owner_reads_and_is_stored_flat() {
        let repo: Repository = serde_json::from_value(serde_json::json!({
            "full_name": "a/b", "owner": {"avatar_url": "https://avatars/9"}
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_value(repo).unwrap()["owner"],
            "https://avatars/9"
        );
    }

    #[test]
    fn repository_without_an_owner_is_not_an_error() {
        let r: Repository = serde_json::from_str(r#"{"full_name":"a/b"}"#).unwrap();
        assert_eq!(r.owner_avatar_url, "");
    }

    fn thread_with_url(url: Option<&str>) -> Thread {
        Thread {
            id: "1".into(),
            forge: None,
            unread: true,
            local_unread: false,
            local_read: false,
            restored_at: None,
            pinned_at: None,
            reason: Reason::Subscribed,
            updated_at: "2026-09-17T18:00:00Z".parse().unwrap(),
            last_read_at: None,
            subject: Subject {
                title: "t".into(),
                kind: SubjectKind::Issue,
                url: url.map(String::from),
                latest_comment_url: None,
            },
            repository: Repository {
                key: RepoKey::github("a/b").unwrap(),
                owner_avatar_url: String::new(),
            },
            subject_snapshot: None,
            run_snapshot: None,
            check_verdict: None,
            snoozed_until: None,
        }
    }

    #[test]
    fn thread_forge_serializes_none_and_deserializes_legacy_empty_as_none() {
        let bare = thread_with_url(None);
        let json = serde_json::to_string(&bare).unwrap();
        assert!(
            !json.contains("\"forge\""),
            "absent forge should omit JSON field: {json}"
        );
        let parsed: Thread = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.forge, None);

        let with_empty = json.replacen('{', "{\"forge\":\"\",", 1);
        let parsed_empty: Thread = serde_json::from_str(&with_empty).unwrap();
        assert_eq!(parsed_empty.forge, None);

        let mut owned = bare;
        owned.forge = Some(ForgeId::new("github").unwrap());
        let owned_json = serde_json::to_string(&owned).unwrap();
        assert!(owned_json.contains("\"forge\":\"github\""));
        let parsed_owned: Thread = serde_json::from_str(&owned_json).unwrap();
        assert_eq!(parsed_owned.forge, Some(ForgeId::new("github").unwrap()));
    }

    #[test]
    fn merge_account_threads_preserves_single_account_order_and_clamps_multi_account_order() {
        let at = |id: &str, ts: &str| {
            let mut t = thread_with_url(None);
            t.id = id.into();
            t.updated_at = ts.parse().unwrap();
            t
        };
        // A single account keeps GitHub's exact order even when a lower row's
        // updated_at moved ahead of the top row (e.g. the reader's own comment).
        let single = vec![
            at("top", "2026-09-17T12:00:00Z"),
            at("middle", "2026-09-17T11:00:00Z"),
            at("commented", "2026-09-17T12:05:00Z"),
        ];
        assert_eq!(
            merge_account_threads(vec![single.clone()])
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            ["top", "middle", "commented"]
        );

        // Across multiple accounts, the lower GitHub row stays clamped to the
        // row above it and cannot leapfrog a newer row from another account.
        let other = vec![
            at("other-new", "2026-09-17T11:30:00Z"),
            at("other-old", "2026-09-17T10:00:00Z"),
        ];
        assert_eq!(
            merge_account_threads(vec![single, other])
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            ["top", "other-new", "middle", "commented", "other-old"]
        );
    }
}
