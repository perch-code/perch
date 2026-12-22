//! Query parsing, local/remote candidate matching, ranking, and highlighting
//! for Open… (`Cmd-O`).

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use perch_core::{
    ForgeKind, Item, ItemKind, RepoKey, ScopedReference, SearchHit, SubjectState, Thread,
};

use crate::reference::{self, ForgeHosts};

/// Maximum rows returned to the palette list.
pub(super) const MAX_PICKS: usize = 60;
/// Maximum query length sent to a remote forge search.
const MAX_REMOTE_QUERY: usize = 100;
/// Maximum configured repositories searched remotely when no repository is active.
const MAX_MULTI_REPO_SEARCH: usize = 4;

/// The parts of Open…'s list, each named on its first row as Cmd-P names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section {
    /// Direct open action when a typed URL or reference is not yet in the matches.
    Direct,
    /// Items the reader has opened or pinned in Perch.
    Recent,
    /// Active inbox notifications.
    Inbox,
    /// Local worktrees on disk not yet in Recent.
    Worktrees,
    /// Remote forge search results and cached browse hits.
    Results,
}

impl Section {
    pub fn label(self) -> Option<&'static str> {
        match self {
            Section::Direct => None,
            Section::Recent => Some("recently opened"),
            Section::Inbox => Some("inbox"),
            Section::Worktrees => Some("worktrees"),
            Section::Results => Some("search results"),
        }
    }
}

/// A row that Enter or a click acts on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Pick {
    /// A pull request or issue, known locally or returned by forge search.
    Subject {
        item_id: Option<String>,
        repo: RepoKey,
        kind: ItemKind,
        number: u64,
        state: SubjectState,
        title: String,
        /// `owner/repo#57` or `group/project!57`.
        reference: String,
        title_matches: Vec<Range<usize>>,
        reference_matches: Vec<Range<usize>>,
        section: Section,
        /// When the typed text is a URL targeting a specific comment on this
        /// subject, preserve the raw URL so accepting jumps straight to it.
        comment_url: Option<String>,
    },
    /// A local worktree item with no forge pull request or issue attached.
    Worktree {
        item_id: String,
        title: String,
        /// Repository name (and branch when the title differs from the branch).
        detail: String,
        title_matches: Vec<Range<usize>>,
        detail_matches: Vec<Range<usize>>,
        section: Section,
    },
    /// Direct open for a typed URL or reference not yet represented in the list.
    Direct {
        repo: RepoKey,
        number: u64,
        kind: Option<ItemKind>,
        label: String,
        /// Canonical reference or URL passed to `open_text`.
        text: String,
    },
}

impl Pick {
    pub fn section(&self) -> Section {
        match self {
            Pick::Subject { section, .. } | Pick::Worktree { section, .. } => *section,
            Pick::Direct { .. } => Section::Direct,
        }
    }
}

/// What the box currently lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Results {
    /// The input text these results were built for.
    pub text: String,
    pub picks: Vec<Pick>,
    /// Status note below or in place of rows.
    pub note: Option<String>,
}

/// Cache key for a remote Open… forge search.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct RemoteQueryKey {
    pub repos: Vec<RepoKey>,
    pub kind: Option<ItemKind>,
    pub query: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DirectTarget {
    pub repo: RepoKey,
    pub number: u64,
    pub kind: Option<ItemKind>,
    pub has_comment: bool,
    pub open_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedQuery {
    pub direct: Option<DirectTarget>,
    pub bare_number_without_repo: bool,
    pub repo_scope: Option<RepoKey>,
    pub strict_repo_scope: bool,
    pub kind_scope: Option<ItemKind>,
    pub sigil: Option<char>,
    pub filter: String,
    pub subjects_only: bool,
    pub remote: Option<RemoteQueryKey>,
}

/// Parse what is typed into Open… into local filter parameters, a direct
/// open target when applicable, and the remote search query to fire after
/// typing rests.
pub(super) fn parse_query(
    text: &str,
    hosts: &ForgeHosts,
    default_repo: Option<&RepoKey>,
    configured_repos: &[RepoKey],
    forge_kind_for_repo: &impl Fn(&RepoKey) -> Option<ForgeKind>,
) -> ParsedQuery {
    let trimmed = text.trim();
    let default_repo = default_repo.filter(|r| !r.is_local());
    let forge_repos: Vec<RepoKey> = configured_repos
        .iter()
        .filter(|r| !r.is_local())
        .cloned()
        .collect();

    if trimmed.is_empty() {
        let remote = default_repo.map(|repo| RemoteQueryKey {
            repos: vec![repo.clone()],
            kind: None,
            query: String::new(),
        });
        return ParsedQuery {
            direct: None,
            bare_number_without_repo: false,
            repo_scope: None,
            strict_repo_scope: false,
            kind_scope: None,
            sigil: None,
            filter: String::new(),
            subjects_only: false,
            remote,
        };
    }

    // 1. Browser URL (full forge subject URL, or a partial URL being pasted/typed).
    if let Some((forge, subject)) = hosts.subject(trimmed) {
        let shared_numbers =
            forge.descriptor().shared_issue_pr_numbers && subject.kind == ItemKind::Issue;
        let kind = (!shared_numbers).then_some(subject.kind);
        let has_comment = perch_forge::web::browser_url(trimmed)
            .and_then(|url| perch_forge::web::dialect(forge).comment_target(&url))
            .is_some();
        let number_str = subject.number.to_string();
        let remote = (!subject.repo.is_local()).then(|| RemoteQueryKey {
            repos: vec![subject.repo.clone()],
            kind,
            query: number_str.clone(),
        });
        return ParsedQuery {
            direct: Some(DirectTarget {
                repo: subject.repo.clone(),
                number: subject.number,
                kind,
                has_comment,
                open_text: trimmed.to_string(),
            }),
            bare_number_without_repo: false,
            repo_scope: Some(subject.repo),
            strict_repo_scope: true,
            kind_scope: kind,
            sigil: None,
            filter: number_str,
            subjects_only: true,
            remote,
        };
    }
    if trimmed.contains("://") {
        return ParsedQuery {
            direct: None,
            bare_number_without_repo: false,
            repo_scope: None,
            strict_repo_scope: false,
            kind_scope: None,
            sigil: None,
            filter: trimmed.to_string(),
            subjects_only: false,
            remote: None,
        };
    }

    // 2. Explicit `repo#query`, `repo!query`, `#query`, or `!query` (no whitespace before the sigil).
    if let Some((sigil, lhs, rhs)) = split_sigil(trimmed) {
        let rhs = rhs.trim();
        let resolved_repo = if lhs.is_empty() {
            Ok(None)
        } else if sigil == '!' {
            hosts
                .merge_repo(lhs)
                .or_else(|| resolve_configured_repo(lhs, &forge_repos))
                .map(Some)
                .ok_or(())
        } else {
            perch_core::parse_user_repo_input(lhs, &hosts.host_specs())
                .ok()
                .or_else(|| resolve_configured_repo(lhs, &forge_repos))
                .map(Some)
                .ok_or(())
        };

        if let Ok(repo_scope) = resolved_repo {
            let effective_repo = repo_scope.as_ref().or(default_repo);
            let kind_scope = if sigil == '!' {
                Some(ItemKind::PullRequest)
            } else if effective_repo
                .and_then(forge_kind_for_repo)
                .is_some_and(|k| k.descriptor().change_request_sigil == "!")
            {
                Some(ItemKind::Issue)
            } else {
                None
            };

            let number = positive(rhs);
            let (direct, bare_number_without_repo) = match number {
                Some(number) => match effective_repo {
                    Some(repo) => {
                        let open_text = if reference::parse(trimmed, hosts).is_some() {
                            trimmed.to_string()
                        } else {
                            canonical_reference(repo, number, kind_scope, forge_kind_for_repo(repo))
                        };
                        (
                            Some(DirectTarget {
                                repo: repo.clone(),
                                number,
                                kind: kind_scope,
                                has_comment: false,
                                open_text,
                            }),
                            false,
                        )
                    }
                    None => (None, true),
                },
                None => (None, false),
            };

            let remote_repos = remote_targets(
                repo_scope.as_ref(),
                default_repo,
                &forge_repos,
                !rhs.is_empty(),
            );
            let remote = (!remote_repos.is_empty() && rhs.len() <= MAX_REMOTE_QUERY).then(|| {
                RemoteQueryKey {
                    repos: remote_repos,
                    kind: kind_scope,
                    query: rhs.to_string(),
                }
            });

            return ParsedQuery {
                direct,
                bare_number_without_repo,
                repo_scope,
                strict_repo_scope: true,
                kind_scope,
                sigil: Some(sigil),
                filter: rhs.to_string(),
                subjects_only: true,
                remote,
            };
        }
    }

    // 3. Bare positive number (`1147`).
    if let Some(number) = positive(trimmed) {
        let (direct, bare_number_without_repo) = match default_repo {
            Some(repo) => (
                Some(DirectTarget {
                    repo: repo.clone(),
                    number,
                    kind: None,
                    has_comment: false,
                    open_text: trimmed.to_string(),
                }),
                false,
            ),
            None => (None, true),
        };
        let remote_repos = remote_targets(None, default_repo, &forge_repos, true);
        let remote = (!remote_repos.is_empty()).then(|| RemoteQueryKey {
            repos: remote_repos,
            kind: None,
            query: trimmed.to_string(),
        });
        return ParsedQuery {
            direct,
            bare_number_without_repo,
            repo_scope: None,
            strict_repo_scope: false,
            kind_scope: None,
            sigil: None,
            filter: trimmed.to_string(),
            subjects_only: false,
            remote,
        };
    }

    // 4. Configured repository prefix (`slatedb/slatedb` or `slatedb/slatedb durability` or `slatedb/slatedb 1147`).
    let (first, rest) = match trimmed.split_once(char::is_whitespace) {
        Some((first, rest)) => (first, rest.trim()),
        None => (trimmed, ""),
    };
    if first.contains('/') {
        if let Some(repo) = resolve_exact_configured_repo(first, hosts, &forge_repos) {
            let direct = positive(rest).map(|number| DirectTarget {
                repo: repo.clone(),
                number,
                kind: None,
                has_comment: false,
                open_text: canonical_reference(&repo, number, None, forge_kind_for_repo(&repo)),
            });
            let remote = (rest.len() <= MAX_REMOTE_QUERY).then(|| RemoteQueryKey {
                repos: vec![repo.clone()],
                kind: None,
                query: rest.to_string(),
            });
            return ParsedQuery {
                direct,
                bare_number_without_repo: false,
                repo_scope: Some(repo),
                strict_repo_scope: !rest.is_empty(),
                kind_scope: None,
                sigil: None,
                filter: rest.to_string(),
                subjects_only: false,
                remote,
            };
        }
    }

    // 5. Free text query across local items and default/configured forge repos.
    let remote_repos = remote_targets(None, default_repo, &forge_repos, true);
    let remote =
        (!remote_repos.is_empty() && trimmed.len() <= MAX_REMOTE_QUERY).then(|| RemoteQueryKey {
            repos: remote_repos,
            kind: None,
            query: trimmed.to_string(),
        });
    ParsedQuery {
        direct: None,
        bare_number_without_repo: false,
        repo_scope: None,
        strict_repo_scope: false,
        kind_scope: None,
        sigil: None,
        filter: trimmed.to_string(),
        subjects_only: false,
        remote,
    }
}

fn split_sigil(trimmed: &str) -> Option<(char, &str, &str)> {
    // Prefer the earliest `#` or `!` before any whitespace.
    let (index, sigil) = trimmed
        .char_indices()
        .take_while(|(_, c)| !c.is_whitespace())
        .find(|(_, c)| matches!(c, '#' | '!'))?;
    Some((
        sigil,
        &trimmed[..index],
        &trimmed[index + sigil.len_utf8()..],
    ))
}

fn positive(digits: &str) -> Option<u64> {
    let digits = digits.trim();
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|n| *n > 0)
}

fn canonical_reference(
    repo: &RepoKey,
    number: u64,
    kind: Option<ItemKind>,
    forge: Option<ForgeKind>,
) -> String {
    let sigil = match kind {
        Some(ItemKind::PullRequest) => forge.map_or("#", |f| f.descriptor().change_request_sigil),
        _ => "#",
    };
    format!("{}{sigil}{number}", repo.display_name())
}

fn resolve_exact_configured_repo(
    token: &str,
    hosts: &ForgeHosts,
    configured_repos: &[RepoKey],
) -> Option<RepoKey> {
    if let Some(found) = configured_repos.iter().find(|repo| {
        repo.display_name().eq_ignore_ascii_case(token) || repo.path().eq_ignore_ascii_case(token)
    }) {
        return Some(found.clone());
    }
    let parsed = perch_core::parse_user_repo_input(token, &hosts.host_specs()).ok()?;
    configured_repos
        .iter()
        .find(|repo| *repo == &parsed)
        .cloned()
}

fn resolve_configured_repo(token: &str, configured_repos: &[RepoKey]) -> Option<RepoKey> {
    if let Some(found) = configured_repos.iter().find(|repo| {
        repo.display_name().eq_ignore_ascii_case(token) || repo.path().eq_ignore_ascii_case(token)
    }) {
        return Some(found.clone());
    }
    if token.contains('/') {
        return None;
    }
    let mut matches = configured_repos.iter().filter(|repo| {
        repo.path()
            .rsplit('/')
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case(token))
    });
    let only = matches.next()?;
    matches.next().is_none().then(|| only.clone())
}

fn remote_targets(
    repo_scope: Option<&RepoKey>,
    default_repo: Option<&RepoKey>,
    forge_repos: &[RepoKey],
    allow_multi: bool,
) -> Vec<RepoKey> {
    if let Some(repo) = repo_scope {
        return (!repo.is_local())
            .then(|| repo.clone())
            .into_iter()
            .collect();
    }
    if let Some(repo) = default_repo {
        return vec![repo.clone()];
    }
    if allow_multi {
        forge_repos
            .iter()
            .take(MAX_MULTI_REPO_SEARCH)
            .cloned()
            .collect()
    } else if forge_repos.len() == 1 {
        vec![forge_repos[0].clone()]
    } else {
        Vec::new()
    }
}

// ---------------------------------------------------------------------
// Candidate gathering, scoring, and highlighting
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum CandidateKey {
    Subject(RepoKey, ItemKind, u64),
    Worktree(String),
}

enum CandidateKind {
    Subject {
        item_id: Option<String>,
        kind: ItemKind,
        number: u64,
        state: SubjectState,
        reference: String,
        branch: Option<String>,
        alt_title: Option<String>,
    },
    Worktree {
        item_id: String,
        detail: String,
        branch: Option<String>,
    },
}

struct Candidate {
    repo: RepoKey,
    title: String,
    section: Section,
    order: usize,
    from_exact_search: bool,
    kind: CandidateKind,
}

/// Everything the palette searches locally and from the current session's
/// remote cache.
pub(super) struct Sources<'a> {
    pub items: &'a [Item],
    pub open_item: Option<&'a Item>,
    pub notifications: &'a [Thread],
    pub archived_notifications: &'a [&'a [Thread]],
    pub browse_hits: &'a [SearchHit],
    pub remote_cache: &'a HashMap<RemoteQueryKey, Arc<Vec<ScopedReference>>>,
    pub remote_searching: bool,
    pub remote_finished: bool,
    pub default_repo: Option<&'a RepoKey>,
    pub hosts: &'a ForgeHosts,
    pub configured_repos: &'a [RepoKey],
    pub forge_kind_for_repo: &'a dyn Fn(&RepoKey) -> Option<ForgeKind>,
}

/// Build the ranked, highlighted rows and optional status note for `text`.
pub(super) fn results(text: &str, sources: &Sources<'_>) -> Results {
    let parsed = parse_query(
        text,
        sources.hosts,
        sources.default_repo,
        sources.configured_repos,
        &sources.forge_kind_for_repo,
    );
    let trimmed = text.trim();
    let empty_input = trimmed.is_empty();

    let candidates = collect_candidates(&parsed, empty_input, sources);
    let mut scored: Vec<ScoredPick> = Vec::new();

    for candidate in candidates {
        if let Some(hit) = score_candidate(candidate, &parsed, trimmed, sources.default_repo) {
            scored.push(hit);
        }
    }

    // Sort:
    // - When filter is empty, preserve clean section order (Recent -> Inbox -> Worktrees -> Results).
    // - When filter is non-empty, put exact number matches (tier 0) first regardless of section,
    //   then strong matches grouped cleanly by section so recently opened items stay on top
    //   without alternating section headers, then fuzzy/remote-only matches.
    if parsed.filter.is_empty() {
        scored.sort_by_key(|s| (section_rank(s.pick.section()), !s.in_default_repo, s.order));
    } else {
        scored.sort_by_key(|s| {
            let group = if s.tier == 0 {
                0
            } else if s.tier <= 3 {
                1
            } else {
                2
            };
            (
                group,
                if group == 0 {
                    // Exact number hits: default repo first, then Recent > Inbox > Results.
                    (
                        !s.in_default_repo,
                        section_rank(s.pick.section()),
                        s.tier,
                        s.sub_rank,
                        s.order,
                    )
                } else {
                    // Other matches: group cleanly by section to avoid alternating dividers.
                    (
                        false,
                        section_rank(s.pick.section()),
                        s.tier,
                        s.sub_rank,
                        s.order,
                    )
                },
            )
        });
    }

    let mut picks: Vec<Pick> = scored.into_iter().take(MAX_PICKS).map(|s| s.pick).collect();

    // Attach comment URL to a matching subject pick, or insert a direct-open row
    // when the typed reference/URL isn't already represented.
    if let Some(direct) = &parsed.direct {
        let mut matched_index = None;
        for (i, pick) in picks.iter_mut().enumerate() {
            if let Pick::Subject {
                repo,
                kind,
                number,
                comment_url,
                ..
            } = pick
            {
                let kind_ok = direct.kind.is_none_or(|want| want == *kind);
                if repo == &direct.repo && *number == direct.number && kind_ok {
                    if direct.has_comment {
                        *comment_url = Some(direct.open_text.clone());
                    }
                    matched_index = Some(i);
                    break;
                }
            }
        }
        if matched_index.is_none() {
            let forge = (sources.forge_kind_for_repo)(&direct.repo);
            let reference = canonical_reference(&direct.repo, direct.number, direct.kind, forge);
            let direct_pick = Pick::Direct {
                repo: direct.repo.clone(),
                number: direct.number,
                kind: direct.kind,
                label: format!("Open {reference}"),
                text: direct.open_text.clone(),
            };
            // Put Direct at the top while remote search hasn't confirmed the number
            // is absent (or when there are no other picks), so fast paste/type + Enter
            // opens the exact reference immediately. Once remote search finishes without
            // returning that exact number and other matches exist, place Direct last.
            if !sources.remote_finished || picks.is_empty() {
                picks.insert(0, direct_pick);
            } else {
                picks.push(direct_pick);
            }
        }
    }

    let note = if sources.remote_searching && (!empty_input || picks.is_empty()) {
        Some("Searching…".to_string())
    } else if picks.is_empty() && !empty_input {
        if parsed.bare_number_without_repo {
            Some("Which repository? Type owner/repo#57".to_string())
        } else {
            Some("No matching pull requests or issues".to_string())
        }
    } else {
        None
    };

    Results {
        text: text.to_string(),
        picks,
        note,
    }
}

fn section_rank(section: Section) -> u8 {
    match section {
        Section::Direct => 0,
        Section::Recent => 1,
        Section::Inbox => 2,
        Section::Worktrees => 3,
        Section::Results => 4,
    }
}

fn collect_candidates(
    parsed: &ParsedQuery,
    empty_input: bool,
    sources: &Sources<'_>,
) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();
    let mut seen: HashMap<CandidateKey, usize> = HashMap::new();
    let mut order: usize = 0;

    let mut all_items: Vec<&Item> = sources.items.iter().filter(|i| i.is_valid()).collect();
    if let Some(open) = sources.open_item.filter(|i| i.is_valid()) {
        if !all_items.iter().any(|i| i.id == open.id) {
            all_items.push(open);
        }
    }

    // 1. Recently opened / pinned items, most recently opened first.
    let mut recent: Vec<&Item> = all_items
        .iter()
        .copied()
        .filter(|item| item.is_pinned() || perch_engine::items::opened(item))
        .collect();
    recent.sort_by(|a, b| {
        b.last_opened_at
            .cmp(&a.last_opened_at)
            .then_with(|| b.last_activity().cmp(&a.last_activity()))
            .then_with(|| a.id.cmp(&b.id))
    });
    for item in recent {
        push_item_candidate(
            &mut out,
            &mut seen,
            &mut order,
            item,
            Section::Recent,
            sources.forge_kind_for_repo,
        );
    }

    // 2. Active inbox notifications.
    for thread in sources.notifications {
        push_thread_candidate(
            &mut out,
            &mut seen,
            &mut order,
            thread,
            Section::Inbox,
            sources.forge_kind_for_repo,
        );
    }

    // 3. Remaining worktrees on disk not yet in Recent.
    let mut worktrees: Vec<&Item> = all_items
        .iter()
        .copied()
        .filter(|item| perch_engine::items::in_worktrees(item))
        .collect();
    worktrees.sort_by(|a, b| {
        b.last_activity()
            .cmp(&a.last_activity())
            .then_with(|| a.id.cmp(&b.id))
    });
    for item in worktrees {
        push_item_candidate(
            &mut out,
            &mut seen,
            &mut order,
            item,
            Section::Worktrees,
            sources.forge_kind_for_repo,
        );
    }

    // 4. Remote search results: exact query matches first, then other cached queries
    //    in this session (e.g. recently updated items fetched for the same repo) so typing
    //    narrows smoothly with zero flicker.
    if let Some(current_key) = &parsed.remote {
        if let Some(exact_hits) = sources.remote_cache.get(current_key) {
            for hit in exact_hits.iter() {
                push_remote_candidate(
                    &mut out,
                    &mut seen,
                    &mut order,
                    hit,
                    true,
                    sources.forge_kind_for_repo,
                );
            }
        }
    }
    // Sort cached keys deterministically by query length descending (most specific first)
    // so prefix caches stay stable across renders.
    let mut other_keys: Vec<&RemoteQueryKey> = sources
        .remote_cache
        .keys()
        .filter(|k| parsed.remote.as_ref() != Some(*k))
        .collect();
    other_keys.sort_by(|a, b| {
        b.query
            .len()
            .cmp(&a.query.len())
            .then_with(|| a.query.cmp(&b.query))
    });
    for key in other_keys {
        if let Some(hits) = sources.remote_cache.get(key) {
            for hit in hits.iter() {
                push_remote_candidate(
                    &mut out,
                    &mut seen,
                    &mut order,
                    hit,
                    false,
                    sources.forge_kind_for_repo,
                );
            }
        }
    }

    // 5. Cached Browse hits and done/snoozed notifications (when searching, so an
    //    empty Cmd-O stays focused on recently opened, inbox, and worktrees).
    if !empty_input {
        let mut hits: Vec<&SearchHit> = sources.browse_hits.iter().collect();
        hits.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.number.cmp(&b.number))
        });
        for hit in hits {
            let key = CandidateKey::Subject(hit.repo.clone(), hit.kind, hit.number);
            if seen.contains_key(&key) {
                continue;
            }
            let forge = (sources.forge_kind_for_repo)(&hit.repo);
            let reference = format!(
                "{}{}",
                hit.repo.display_name(),
                hit.kind.reference(forge, hit.number)
            );
            seen.insert(key, out.len());
            out.push(Candidate {
                repo: hit.repo.clone(),
                title: hit.title.clone(),
                section: Section::Results,
                order,
                from_exact_search: false,
                kind: CandidateKind::Subject {
                    item_id: None,
                    kind: hit.kind,
                    number: hit.number,
                    state: hit.subject_state(),
                    reference,
                    branch: None,
                    alt_title: None,
                },
            });
            order += 1;
        }

        for list in sources.archived_notifications {
            for thread in *list {
                push_thread_candidate(
                    &mut out,
                    &mut seen,
                    &mut order,
                    thread,
                    Section::Results,
                    sources.forge_kind_for_repo,
                );
            }
        }
    }

    out
}

fn push_item_candidate(
    out: &mut Vec<Candidate>,
    seen: &mut HashMap<CandidateKey, usize>,
    order: &mut usize,
    item: &Item,
    section: Section,
    forge_kind_for_repo: &dyn Fn(&RepoKey) -> Option<ForgeKind>,
) {
    if let Some(subject) = &item.subject {
        let repo = subject.repo().clone();
        let kind = subject.kind();
        let number = subject.number();
        let key = CandidateKey::Subject(repo.clone(), kind, number);
        if seen.contains_key(&key) {
            return;
        }
        let forge = forge_kind_for_repo(&repo);
        let reference = format!("{}{}", repo.display_name(), kind.reference(forge, number));
        let title = item.title().to_string();
        let alt_title = (title != subject.title()).then(|| subject.title().to_string());
        seen.insert(key, out.len());
        out.push(Candidate {
            repo,
            title,
            section,
            order: *order,
            from_exact_search: false,
            kind: CandidateKind::Subject {
                item_id: Some(item.id.clone()),
                kind,
                number,
                state: subject.subject_state(),
                reference,
                branch: item.branch().map(str::to_string),
                alt_title,
            },
        });
        *order += 1;
        return;
    }

    let key = CandidateKey::Worktree(item.id.clone());
    if seen.contains_key(&key) {
        return;
    }
    let title = item.title().to_string();
    let branch = item.branch().map(str::to_string);
    let detail = match branch.as_deref() {
        Some(branch) if branch != title => format!("{} · {branch}", item.repo.display_name()),
        _ => item.repo.display_name().to_string(),
    };
    seen.insert(key, out.len());
    out.push(Candidate {
        repo: item.repo.clone(),
        title,
        section,
        order: *order,
        from_exact_search: false,
        kind: CandidateKind::Worktree {
            item_id: item.id.clone(),
            detail,
            branch,
        },
    });
    *order += 1;
}

fn push_thread_candidate(
    out: &mut Vec<Candidate>,
    seen: &mut HashMap<CandidateKey, usize>,
    order: &mut usize,
    thread: &Thread,
    section: Section,
    forge_kind_for_repo: &dyn Fn(&RepoKey) -> Option<ForgeKind>,
) {
    let Some((kind, number)) = thread.subject_identity() else {
        return;
    };
    let repo = thread.repository.key.clone();
    let key = CandidateKey::Subject(repo.clone(), kind, number);
    if seen.contains_key(&key) {
        return;
    }
    let state = thread
        .subject_snapshot
        .as_ref()
        .map(|s| s.state)
        .unwrap_or(match kind {
            ItemKind::PullRequest => SubjectState::PrOpen,
            ItemKind::Issue => SubjectState::IssueOpen,
        });
    let forge = forge_kind_for_repo(&repo);
    let reference = format!("{}{}", repo.display_name(), kind.reference(forge, number));
    seen.insert(key, out.len());
    out.push(Candidate {
        repo,
        title: thread.subject.title.clone(),
        section,
        order: *order,
        from_exact_search: false,
        kind: CandidateKind::Subject {
            item_id: None,
            kind,
            number,
            state,
            reference,
            branch: None,
            alt_title: None,
        },
    });
    *order += 1;
}

fn push_remote_candidate(
    out: &mut Vec<Candidate>,
    seen: &mut HashMap<CandidateKey, usize>,
    order: &mut usize,
    hit: &ScopedReference,
    from_exact_search: bool,
    forge_kind_for_repo: &dyn Fn(&RepoKey) -> Option<ForgeKind>,
) {
    let kind = hit.reference.state.kind();
    let key = CandidateKey::Subject(hit.repo.clone(), kind, hit.reference.number);
    if let Some(&existing_index) = seen.get(&key) {
        let existing = &mut out[existing_index];
        existing.from_exact_search |= from_exact_search;
        // Enrich an inbox thread that didn't have a snapshot yet with the live state/title.
        if let CandidateKind::Subject {
            item_id: None,
            state,
            ..
        } = &mut existing.kind
        {
            *state = hit.reference.state;
            if existing.title.is_empty() && !hit.reference.title.is_empty() {
                existing.title = hit.reference.title.clone();
            }
        }
        return;
    }
    let forge = forge_kind_for_repo(&hit.repo);
    let reference = format!(
        "{}{}",
        hit.repo.display_name(),
        kind.reference(forge, hit.reference.number)
    );
    seen.insert(key, out.len());
    out.push(Candidate {
        repo: hit.repo.clone(),
        title: hit.reference.title.clone(),
        section: Section::Results,
        order: *order,
        from_exact_search,
        kind: CandidateKind::Subject {
            item_id: None,
            kind,
            number: hit.reference.number,
            state: hit.reference.state,
            reference,
            branch: None,
            alt_title: None,
        },
    });
    *order += 1;
}

struct ScoredPick {
    tier: u8,
    sub_rank: usize,
    in_default_repo: bool,
    order: usize,
    pick: Pick,
}

fn score_candidate(
    candidate: Candidate,
    parsed: &ParsedQuery,
    raw_trimmed: &str,
    default_repo: Option<&RepoKey>,
) -> Option<ScoredPick> {
    if parsed.subjects_only && matches!(candidate.kind, CandidateKind::Worktree { .. }) {
        return None;
    }

    if let Some(scope_repo) = &parsed.repo_scope {
        let repo_matches = &candidate.repo == scope_repo;
        if parsed.strict_repo_scope && !repo_matches {
            return None;
        }
        if !repo_matches {
            // Non-strict repo scope (e.g. typed `slatedb/slatedb` with no `#` yet):
            // still let local items whose title explicitly mentions the raw text match.
            let title_folded = folded(&candidate.title);
            let q = folded(raw_trimmed);
            let idx = find(&title_folded, &q, |_| true)?;
            return Some(build_scored(
                candidate,
                3,
                idx,
                default_repo,
                single_span(idx..idx + q.len()),
                Vec::new(),
            ));
        }
    }

    if let Some(want_kind) = parsed.kind_scope {
        match &candidate.kind {
            CandidateKind::Subject { kind, .. } if *kind == want_kind => {}
            _ => return None,
        }
    }

    let filter = parsed.filter.as_str();
    let repo_chars = candidate.repo.display_name().chars().count();
    let repo_prefix_highlight = move |reference: &str| -> Vec<Range<usize>> {
        if parsed.repo_scope.is_none() {
            return Vec::new();
        }
        let ref_chars = reference.chars().count();
        let end = if parsed.sigil.is_some() {
            (repo_chars + 1).min(ref_chars)
        } else {
            repo_chars.min(ref_chars)
        };
        if end > 0 {
            single_span(0..end)
        } else {
            Vec::new()
        }
    };

    if filter.is_empty() {
        let ref_matches = match &candidate.kind {
            CandidateKind::Subject { reference, .. } => {
                let mut ranges = repo_prefix_highlight(reference);
                if ranges.is_empty() && parsed.sigil.is_some() {
                    if let Some(pos) = sigil_char_pos(reference) {
                        ranges.push(pos..pos + 1);
                    }
                }
                ranges
            }
            CandidateKind::Worktree { detail, .. } => repo_prefix_highlight(detail),
        };
        return Some(build_scored(
            candidate,
            1,
            0,
            default_repo,
            Vec::new(),
            ref_matches,
        ));
    }

    // Numeric filter (`1147`, `#1147`, `slatedb/slatedb#1147`, URL `.../pull/1147`).
    if filter.bytes().all(|b| b.is_ascii_digit()) {
        return score_numeric(
            candidate,
            parsed,
            filter,
            default_repo,
            repo_prefix_highlight,
        );
    }

    // Text filter (single or multi-word).
    score_text(
        candidate,
        parsed,
        filter,
        default_repo,
        repo_prefix_highlight,
    )
}

fn score_numeric(
    candidate: Candidate,
    parsed: &ParsedQuery,
    digits: &str,
    default_repo: Option<&RepoKey>,
    repo_prefix_highlight: impl Fn(&str) -> Vec<Range<usize>>,
) -> Option<ScoredPick> {
    let q = folded(digits);
    if let CandidateKind::Subject {
        number,
        reference,
        branch,
        alt_title,
        ..
    } = &candidate.kind
    {
        let num_str = number.to_string();
        let mut ref_matches = repo_prefix_highlight(reference);
        let num_start = reference.chars().count().saturating_sub(num_str.len());
        let include_sigil = parsed.sigil.is_some() && num_start > 0;
        let sigil_start = if include_sigil {
            num_start - 1
        } else {
            num_start
        };

        if num_str == digits {
            ref_matches.push(sigil_start..num_start + num_str.len());
            return Some(build_scored(
                candidate,
                0,
                0,
                default_repo,
                Vec::new(),
                merged(ref_matches),
            ));
        }
        if num_str.starts_with(digits) {
            ref_matches.push(sigil_start..num_start + digits.len());
            return Some(build_scored(
                candidate,
                1,
                num_str.len(),
                default_repo,
                Vec::new(),
                merged(ref_matches),
            ));
        }
        if let Some(pos) = num_str.find(digits) {
            ref_matches.push(num_start + pos..num_start + pos + digits.len());
            return Some(build_scored(
                candidate,
                2,
                pos,
                default_repo,
                Vec::new(),
                merged(ref_matches),
            ));
        }
        let title_folded = folded(&candidate.title);
        if let Some(i) = find(&title_folded, &q, |i| word_start(&title_folded, i)) {
            return Some(build_scored(
                candidate,
                3,
                i,
                default_repo,
                single_span(i..i + q.len()),
                merged(ref_matches),
            ));
        }
        if let Some(i) = find(&title_folded, &q, |_| true) {
            return Some(build_scored(
                candidate,
                3,
                1000 + i,
                default_repo,
                single_span(i..i + q.len()),
                merged(ref_matches),
            ));
        }
        if alt_title
            .as_deref()
            .is_some_and(|alt| find(&folded(alt), &q, |_| true).is_some())
            || branch
                .as_deref()
                .is_some_and(|b| find(&folded(b), &q, |_| true).is_some())
        {
            return Some(build_scored(
                candidate,
                3,
                2000,
                default_repo,
                Vec::new(),
                merged(ref_matches),
            ));
        }
        if candidate.from_exact_search {
            return Some(build_scored(
                candidate,
                4,
                0,
                default_repo,
                Vec::new(),
                merged(ref_matches),
            ));
        }
        return None;
    }

    // Worktree candidate matched against numeric query (e.g. branch `perch/issue-1147`).
    let title_folded = folded(&candidate.title);
    if let Some(i) = find(&title_folded, &q, |_| true) {
        return Some(build_scored(
            candidate,
            3,
            i,
            default_repo,
            single_span(i..i + q.len()),
            Vec::new(),
        ));
    }
    if let CandidateKind::Worktree { detail, branch, .. } = &candidate.kind {
        let detail_folded = folded(detail);
        if let Some(i) = find(&detail_folded, &q, |_| true) {
            return Some(build_scored(
                candidate,
                3,
                1000 + i,
                default_repo,
                Vec::new(),
                single_span(i..i + q.len()),
            ));
        }
        if branch
            .as_deref()
            .is_some_and(|b| find(&folded(b), &q, |_| true).is_some())
        {
            return Some(build_scored(
                candidate,
                3,
                2000,
                default_repo,
                Vec::new(),
                Vec::new(),
            ));
        }
    }
    None
}

fn score_text(
    candidate: Candidate,
    parsed: &ParsedQuery,
    filter: &str,
    default_repo: Option<&RepoKey>,
    repo_prefix_highlight: impl Fn(&str) -> Vec<Range<usize>>,
) -> Option<ScoredPick> {
    let words: Vec<Vec<char>> = filter
        .split_whitespace()
        .map(folded)
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return None;
    }

    let title_folded = folded(&candidate.title);
    let (secondary, branch, alt_title, number_str) = match &candidate.kind {
        CandidateKind::Subject {
            reference,
            branch,
            alt_title,
            number,
            ..
        } => (
            reference.as_str(),
            branch.as_deref(),
            alt_title.as_deref(),
            Some(number.to_string()),
        ),
        CandidateKind::Worktree { detail, branch, .. } => {
            (detail.as_str(), branch.as_deref(), None, None)
        }
    };
    let secondary_folded = folded(secondary);
    let branch_folded = branch.map(folded);
    let alt_folded = alt_title.map(folded);

    let mut title_matches: Vec<Range<usize>> = Vec::new();
    let mut secondary_matches: Vec<Range<usize>> = repo_prefix_highlight(secondary);
    let mut all_matched = true;
    let mut all_in_title = true;
    let mut exact_number = false;
    let mut sub_rank: usize = 0;

    for word in &words {
        // Check if this word is an exact `#123` / `!123` / `123` match on a subject number.
        let word_str: String = word.iter().collect();
        let bare_digits = word_str.strip_prefix(['#', '!']).unwrap_or(&word_str);
        if let Some(num) = number_str.as_deref() {
            if num == bare_digits {
                exact_number = true;
                if let Some(pos) = find(&secondary_folded, word, |_| true) {
                    secondary_matches.push(pos..pos + word.len());
                    all_in_title = false;
                    continue;
                }
            }
        }

        if let Some(i) = find(&title_folded, word, |i| word_start(&title_folded, i)) {
            title_matches.push(i..i + word.len());
            sub_rank += i;
        } else if let Some(i) = find(&title_folded, word, |_| true) {
            title_matches.push(i..i + word.len());
            sub_rank += 500 + i;
        } else if let Some(i) = find(&secondary_folded, word, |i| {
            word_start(&secondary_folded, i)
        }) {
            secondary_matches.push(i..i + word.len());
            all_in_title = false;
            sub_rank += 200 + i;
        } else if let Some(i) = find(&secondary_folded, word, |_| true) {
            secondary_matches.push(i..i + word.len());
            all_in_title = false;
            sub_rank += 700 + i;
        } else if alt_folded
            .as_ref()
            .is_some_and(|alt| find(alt, word, |_| true).is_some())
            || branch_folded
                .as_ref()
                .is_some_and(|b| find(b, word, |_| true).is_some())
        {
            all_in_title = false;
            sub_rank += 1000;
        } else {
            all_matched = false;
            break;
        }
    }

    if all_matched {
        let full = folded(filter);
        let tier = if exact_number && words.len() == 1 {
            0
        } else if find(&title_folded, &full, |i| word_start(&title_folded, i)).is_some() {
            1
        } else if all_in_title {
            2
        } else {
            3
        };
        return Some(build_scored(
            candidate,
            tier,
            sub_rank,
            default_repo,
            merged(title_matches),
            merged(secondary_matches),
        ));
    }

    // Keep items returned directly by the forge for this exact search query (e.g. word
    // stems or description matches).
    if candidate.from_exact_search {
        // Still highlight any individual words that did appear in title/reference.
        let mut partial_title = Vec::new();
        for word in &words {
            if let Some(i) = find(&title_folded, word, |i| word_start(&title_folded, i))
                .or_else(|| find(&title_folded, word, |_| true))
            {
                partial_title.push(i..i + word.len());
            }
        }
        return Some(build_scored(
            candidate,
            4,
            0,
            default_repo,
            merged(partial_title),
            merged(secondary_matches),
        ));
    }

    let _ = parsed;
    None
}

fn build_scored(
    candidate: Candidate,
    tier: u8,
    sub_rank: usize,
    default_repo: Option<&RepoKey>,
    title_matches: Vec<Range<usize>>,
    secondary_matches: Vec<Range<usize>>,
) -> ScoredPick {
    let in_default_repo = default_repo.is_some_and(|d| d == &candidate.repo);
    let pick = match candidate.kind {
        CandidateKind::Subject {
            item_id,
            kind,
            number,
            state,
            reference,
            ..
        } => Pick::Subject {
            item_id,
            repo: candidate.repo,
            kind,
            number,
            state,
            title: candidate.title,
            reference,
            title_matches,
            reference_matches: secondary_matches,
            section: candidate.section,
            comment_url: None,
        },
        CandidateKind::Worktree {
            item_id, detail, ..
        } => Pick::Worktree {
            item_id,
            title: candidate.title,
            detail,
            title_matches,
            detail_matches: secondary_matches,
            section: candidate.section,
        },
    };
    ScoredPick {
        tier,
        sub_rank,
        in_default_repo,
        order: candidate.order,
        pick,
    }
}

fn folded(text: &str) -> Vec<char> {
    text.chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect()
}

fn word_start(chars: &[char], i: usize) -> bool {
    i == 0 || !chars[i - 1].is_alphanumeric()
}

fn find(hay: &[char], needle: &[char], at_start: impl Fn(usize) -> bool) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    (0..=hay.len().checked_sub(needle.len())?)
        .find(|&i| at_start(i) && hay[i..i + needle.len()] == *needle)
}

fn single_span(range: Range<usize>) -> Vec<Range<usize>> {
    std::iter::once(range).collect()
}

fn merged(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_by_key(|r| r.start);
    let mut out: Vec<Range<usize>> = Vec::new();
    for r in ranges {
        if r.start >= r.end {
            continue;
        }
        match out.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

fn sigil_char_pos(reference: &str) -> Option<usize> {
    reference
        .chars()
        .enumerate()
        .filter(|(_, c)| matches!(c, '#' | '!'))
        .map(|(i, _)| i)
        .last()
}

/// Deduplicated, non-local configured and locally known repositories for query resolution.
pub(super) fn known_repos(
    declared: &[perch_core::DeclaredRepo],
    items: &[Item],
    notifications: &[Thread],
    default_repo: Option<&RepoKey>,
) -> Vec<RepoKey> {
    let mut repos: Vec<RepoKey> = Vec::new();
    let mut seen: HashSet<RepoKey> = HashSet::new();
    let mut add = |repo: &RepoKey| {
        if !repo.is_local() && seen.insert(repo.clone()) {
            repos.push(repo.clone());
        }
    };
    if let Some(repo) = default_repo {
        add(repo);
    }
    for repo in declared {
        add(&repo.identity);
    }
    for item in items {
        add(item.subject_repo());
    }
    for thread in notifications {
        add(&thread.repository.key);
    }
    repos
}

/// Collect all cached browse hits across `AppState::browse` without cloning the map.
pub(super) fn collect_browse_hits(
    browse: &HashMap<String, Arc<crate::state::BrowsePage>>,
) -> Vec<SearchHit> {
    let mut seen: HashSet<(RepoKey, ItemKind, u64)> = HashSet::new();
    let mut hits: Vec<SearchHit> = Vec::new();
    for page in browse.values() {
        for hit in &page.hits {
            if seen.insert((hit.repo.clone(), hit.kind, hit.number)) {
                hits.push(hit.clone());
            }
        }
    }
    hits
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;
    use jiff::Timestamp;
    use perch_core::{
        Issue, IssueReference, ItemCheckout, ItemSubject, PullRequest, Reason, Repository, Subject,
        SubjectKind, SubjectSnapshot,
    };

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn issue_item(id: &str, repo: &str, number: u64, title: &str, opened_at: &str) -> Item {
        let repo_key: RepoKey = repo.parse().unwrap();
        let at = ts(opened_at);
        let mut item = Item::new(&repo_key, at);
        item.id = id.into();
        item.last_opened_at = at;
        item.subject = Some(ItemSubject::Issue(Issue {
            number,
            remote_id: None,
            handle: None,
            title: title.into(),
            body: String::new(),
            reactions: Default::default(),
            viewer_can_update: false,
            state: "open".into(),
            state_reason: None,
            author_login: "alice".into(),
            author_avatar_url: String::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
            comments: 0,
            created_at: Some(at),
            html_url: None,
            updated_at: at,
            repo: repo_key,
        }));
        item
    }

    fn pr_item(id: &str, repo: &str, number: u64, title: &str, opened_at: &str) -> Item {
        let repo_key: RepoKey = repo.parse().unwrap();
        let at = ts(opened_at);
        let mut item = Item::new(&repo_key, at);
        item.id = id.into();
        item.last_opened_at = at;
        item.subject = Some(ItemSubject::PullRequest(PullRequest {
            number,
            title: title.into(),
            html_url: String::new(),
            author_login: "alice".into(),
            author_account: None,
            author_avatar_url: String::new(),
            diff_refs: None,
            head_sha: "abc".into(),
            head_ref: "feat".into(),
            base_sha: "def".into(),
            base_ref: "main".into(),
            draft: false,
            merged: false,
            state: "open".into(),
            additions: 0,
            deletions: 0,
            changed_files: 0,
            repo: repo_key.clone(),
            head_repo: Some(repo_key),
            updated_at: Some(at),
            review_requested: false,
            checks: None,
            review_decision: None,
            merged_at: None,
            merged_by: None,
            closed_at: None,
            requested_reviewers: Vec::new(),
            milestone: None,
            labels: Vec::new(),
            assignees: Vec::new(),
        }));
        item
    }

    fn worktree_item(id: &str, repo: &str, branch: &str, owned: bool, at: &str) -> Item {
        let repo_key: RepoKey = repo.parse().unwrap();
        let at = ts(at);
        let mut item = Item::new(&repo_key, at);
        item.id = id.into();
        item.last_opened_at = at;
        item.checkout = Some(ItemCheckout {
            branch: branch.into(),
            base_ref: "main".into(),
            head_sha: "abc".into(),
            path: "/tmp/wt".into(),
            owned,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        item
    }

    fn notification(id: &str, repo: &str, kind: SubjectKind, number: u64, title: &str) -> Thread {
        let repo_key: RepoKey = repo.parse().unwrap();
        let at = ts("2026-09-20T12:00:00Z");
        let state = match kind {
            SubjectKind::PullRequest => SubjectState::PrOpen,
            _ => SubjectState::IssueOpen,
        };
        Thread {
            id: id.into(),
            forge: None,
            unread: true,
            local_unread: false,
            local_read: false,
            restored_at: None,
            pinned_at: None,
            reason: Reason::Mention,
            updated_at: at,
            last_read_at: None,
            subject: Subject {
                title: title.into(),
                url: Some(format!(
                    "https://api.github.com/repos/{repo}/issues/{number}"
                )),
                latest_comment_url: None,
                kind,
            },
            repository: Repository {
                key: repo_key,
                owner_avatar_url: String::new(),
            },
            subject_snapshot: Some(SubjectSnapshot {
                author_login: "bob".into(),
                author_account: None,
                author_avatar_url: String::new(),
                state,
                churn: None,
                review_requested: false,
                participants: None,
                closed_at: None,
                closed_by: None,
                at,
            }),
            run_snapshot: None,
            check_verdict: None,
            snoozed_until: None,
        }
    }

    fn github_forge(_repo: &RepoKey) -> Option<ForgeKind> {
        Some(ForgeKind::GitHub)
    }

    fn pick_summary(pick: &Pick) -> (String, Section) {
        match pick {
            Pick::Subject {
                reference, section, ..
            } => (reference.clone(), *section),
            Pick::Worktree { title, section, .. } => (title.clone(), *section),
            Pick::Direct { label, .. } => (label.clone(), Section::Direct),
        }
    }

    #[test]
    fn empty_query_shows_recently_opened_then_inbox_then_worktrees_deduped() {
        let hosts = ForgeHosts::configured(&[], &[]);
        let default: RepoKey = "slatedb/slatedb".parse().unwrap();
        let items = vec![
            issue_item(
                "i1",
                "slatedb/slatedb",
                1147,
                "Support `DurabilityLevel::Remote`",
                "2026-09-20T12:00:00Z",
            ),
            pr_item(
                "i2",
                "slatedb/slatedb",
                2355,
                "DbState::try_modify",
                "2026-09-21T12:00:00Z",
            ),
            // Unopened root-scan worktree lands in Worktrees section.
            worktree_item(
                "w1",
                "slatedb/slatedb",
                "local-scratch",
                false,
                "2026-09-19T10:00:00Z",
            ),
        ];
        let notifications = vec![
            // Duplicate of i1: stays in Recent, not duplicated in Inbox.
            notification(
                "t1",
                "slatedb/slatedb",
                SubjectKind::Issue,
                1147,
                "Support `DurabilityLevel::Remote`",
            ),
            notification(
                "t2",
                "criccomini/perch",
                SubjectKind::PullRequest,
                88,
                "Add quick open search",
            ),
        ];
        let remote_cache = HashMap::new();
        let configured = vec![default.clone(), "criccomini/perch".parse().unwrap()];
        let res = results(
            "",
            &Sources {
                items: &items,
                open_item: None,
                notifications: &notifications,
                archived_notifications: &[],
                browse_hits: &[],
                remote_cache: &remote_cache,
                remote_searching: false,
                remote_finished: false,
                default_repo: Some(&default),
                hosts: &hosts,
                configured_repos: &configured,
                forge_kind_for_repo: &github_forge,
            },
        );
        let got: Vec<_> = res.picks.iter().map(pick_summary).collect();
        assert_eq!(
            got,
            [
                ("slatedb/slatedb#2355".into(), Section::Recent),
                ("slatedb/slatedb#1147".into(), Section::Recent),
                ("criccomini/perch#88".into(), Section::Inbox),
                ("local-scratch".into(), Section::Worktrees),
            ]
        );
        assert_eq!(res.note, None);
    }

    #[test]
    fn bare_number_and_scoped_reference_rank_exact_match_first_and_highlight() {
        let hosts = ForgeHosts::configured(&[], &[]);
        let default: RepoKey = "slatedb/slatedb".parse().unwrap();
        let other: RepoKey = "criccomini/perch".parse().unwrap();
        let items = vec![
            issue_item(
                "i-prefix",
                "slatedb/slatedb",
                11470,
                "Follow up",
                "2026-09-21T12:00:00Z",
            ),
            issue_item(
                "i-other",
                "criccomini/perch",
                1147,
                "Other repo 1147",
                "2026-09-21T12:00:00Z",
            ),
            issue_item(
                "i-exact",
                "slatedb/slatedb",
                1147,
                "Support `DurabilityLevel::Remote`",
                "2026-09-20T12:00:00Z",
            ),
        ];
        let remote_cache = HashMap::new();
        let configured = vec![default.clone(), other.clone()];

        // Bare `1147`: exact match in default repo first, then exact match in other repo, then prefix.
        let bare = results(
            "1147",
            &Sources {
                items: &items,
                open_item: None,
                notifications: &[],
                archived_notifications: &[],
                browse_hits: &[],
                remote_cache: &remote_cache,
                remote_searching: false,
                remote_finished: false,
                default_repo: Some(&default),
                hosts: &hosts,
                configured_repos: &configured,
                forge_kind_for_repo: &github_forge,
            },
        );
        let got: Vec<_> = bare.picks.iter().map(pick_summary).collect();
        assert_eq!(
            got,
            [
                ("slatedb/slatedb#1147".into(), Section::Recent),
                ("criccomini/perch#1147".into(), Section::Recent),
                ("slatedb/slatedb#11470".into(), Section::Recent),
            ]
        );
        // Highlights just `1147` in `slatedb/slatedb#1147`.
        let Pick::Subject {
            reference_matches, ..
        } = &bare.picks[0]
        else {
            panic!("expected subject");
        };
        assert_eq!(reference_matches, &[16..20]);

        // Scoped `slatedb/slatedb#1147`: excludes other repo and highlights full `slatedb/slatedb#1147`.
        let scoped = results(
            "slatedb/slatedb#1147",
            &Sources {
                items: &items,
                open_item: None,
                notifications: &[],
                archived_notifications: &[],
                browse_hits: &[],
                remote_cache: &remote_cache,
                remote_searching: false,
                remote_finished: false,
                default_repo: Some(&other),
                hosts: &hosts,
                configured_repos: &configured,
                forge_kind_for_repo: &github_forge,
            },
        );
        let got: Vec<_> = scoped.picks.iter().map(pick_summary).collect();
        assert_eq!(
            got,
            [
                ("slatedb/slatedb#1147".into(), Section::Recent),
                ("slatedb/slatedb#11470".into(), Section::Recent),
            ]
        );
        let Pick::Subject {
            reference_matches, ..
        } = &scoped.picks[0]
        else {
            panic!("expected subject");
        };
        assert_eq!(reference_matches, &[0..20]);
    }

    #[test]
    fn direct_row_leads_until_remote_confirms_absent_or_replaces_it() {
        let hosts = ForgeHosts::configured(&[], &[]);
        let repo: RepoKey = "slatedb/slatedb".parse().unwrap();
        let items = vec![issue_item(
            "i1",
            "slatedb/slatedb",
            1147,
            "Support `DurabilityLevel::Remote`",
            "2026-09-20T12:00:00Z",
        )];
        let configured = vec![repo.clone()];
        let remote_cache = HashMap::new();

        // While remote search for `114` is still pending, Direct sits at index 0 so fast Enter works.
        let pending = results(
            "114",
            &Sources {
                items: &items,
                open_item: None,
                notifications: &[],
                archived_notifications: &[],
                browse_hits: &[],
                remote_cache: &remote_cache,
                remote_searching: true,
                remote_finished: false,
                default_repo: Some(&repo),
                hosts: &hosts,
                configured_repos: &configured,
                forge_kind_for_repo: &github_forge,
            },
        );
        assert_eq!(
            pending.picks.iter().map(pick_summary).collect::<Vec<_>>(),
            [
                ("Open slatedb/slatedb#114".into(), Section::Direct),
                ("slatedb/slatedb#1147".into(), Section::Recent),
            ]
        );
        assert_eq!(pending.note.as_deref(), Some("Searching…"));

        // Once remote finishes without returning #114, #1147 rises to index 0.
        let mut cache = HashMap::new();
        let key = RemoteQueryKey {
            repos: vec![repo.clone()],
            kind: None,
            query: "114".into(),
        };
        cache.insert(key.clone(), Arc::new(Vec::new()));
        let finished_miss = results(
            "114",
            &Sources {
                items: &items,
                open_item: None,
                notifications: &[],
                archived_notifications: &[],
                browse_hits: &[],
                remote_cache: &cache,
                remote_searching: false,
                remote_finished: true,
                default_repo: Some(&repo),
                hosts: &hosts,
                configured_repos: &configured,
                forge_kind_for_repo: &github_forge,
            },
        );
        assert_eq!(
            finished_miss
                .picks
                .iter()
                .map(pick_summary)
                .collect::<Vec<_>>(),
            [
                ("slatedb/slatedb#1147".into(), Section::Recent),
                ("Open slatedb/slatedb#114".into(), Section::Direct),
            ]
        );

        // When remote DOES return #114, the real subject replaces Direct at index 0.
        cache.insert(
            key,
            Arc::new(vec![ScopedReference {
                repo: repo.clone(),
                reference: IssueReference {
                    number: 114,
                    title: "Initial WAL design".into(),
                    state: SubjectState::PrMerged,
                },
            }]),
        );
        let finished_hit = results(
            "114",
            &Sources {
                items: &items,
                open_item: None,
                notifications: &[],
                archived_notifications: &[],
                browse_hits: &[],
                remote_cache: &cache,
                remote_searching: false,
                remote_finished: true,
                default_repo: Some(&repo),
                hosts: &hosts,
                configured_repos: &configured,
                forge_kind_for_repo: &github_forge,
            },
        );
        assert_eq!(
            finished_hit
                .picks
                .iter()
                .map(pick_summary)
                .collect::<Vec<_>>(),
            [
                ("slatedb/slatedb#114".into(), Section::Results),
                ("slatedb/slatedb#1147".into(), Section::Recent),
            ]
        );
    }

    #[test]
    fn short_repo_alias_space_queries_and_non_repo_slashes_parse_cleanly() {
        let hosts = ForgeHosts::configured(&[], &[]);
        let slatedb: RepoKey = "slatedb/slatedb".parse().unwrap();
        let perch: RepoKey = "criccomini/perch".parse().unwrap();
        let configured = vec![slatedb.clone(), perch.clone()];

        // Short unique configured repo name `perch#42`.
        let parsed = parse_query(
            "perch#42",
            &hosts,
            Some(&slatedb),
            &configured,
            &github_forge,
        );
        assert_eq!(parsed.repo_scope, Some(perch.clone()));
        assert_eq!(parsed.filter, "42");
        assert_eq!(
            parsed.direct.as_ref().map(|d| d.open_text.as_str()),
            Some("criccomini/perch#42")
        );

        // `slatedb/slatedb durability` scopes to `slatedb/slatedb` with filter `"durability"`.
        let parsed = parse_query(
            "slatedb/slatedb durability",
            &hosts,
            Some(&perch),
            &configured,
            &github_forge,
        );
        assert_eq!(parsed.repo_scope, Some(slatedb.clone()));
        assert_eq!(parsed.filter, "durability");
        assert_eq!(
            parsed.remote,
            Some(RemoteQueryKey {
                repos: vec![slatedb.clone()],
                kind: None,
                query: "durability".into(),
            })
        );

        // `src/main` is not a configured repo, so it stays a free-text title query.
        let parsed = parse_query(
            "src/main",
            &hosts,
            Some(&slatedb),
            &configured,
            &github_forge,
        );
        assert_eq!(parsed.repo_scope, None);
        assert_eq!(parsed.filter, "src/main");

        // Partial URL does not trigger a remote search.
        let parsed = parse_query(
            "https://github.com/slatedb",
            &hosts,
            Some(&slatedb),
            &configured,
            &github_forge,
        );
        assert_eq!(parsed.remote, None);
    }

    #[test]
    fn gitlab_separates_hash_issues_and_bang_merge_requests_while_bare_matches_both() {
        let mut forges = vec![perch_forge::ForgeSummary {
            id: perch_core::ForgeId::new("lab").unwrap(),
            kind: ForgeKind::GitLab,
            host: "gitlab.example".into(),
            web_base_path: None,
            plain_http: false,
            capabilities: perch_forge::ForgeCapabilities::ISSUES
                | perch_forge::ForgeCapabilities::BROWSE_TEXT,
            experimental: false,
            auth_status: perch_forge::ForgeAuthStatus::Connected { viewer: None },
            viewer_identity: None,
        }];
        let hosts = ForgeHosts::configured(&[], &forges);
        let _ = forges.pop();
        let repo = RepoKey::new("gitlab.example", "team/app").unwrap();
        let items = vec![
            issue_item(
                "lab-issue",
                "gitlab.example/team/app",
                42,
                "Lab Issue 42",
                "2026-09-20T12:00:00Z",
            ),
            pr_item(
                "lab-mr",
                "gitlab.example/team/app",
                42,
                "Lab MR 42",
                "2026-09-21T12:00:00Z",
            ),
        ];
        let remote_cache = HashMap::new();
        let configured = vec![repo.clone()];
        let lab_forge = |_: &RepoKey| Some(ForgeKind::GitLab);
        let run = |q: &str| {
            results(
                q,
                &Sources {
                    items: &items,
                    open_item: None,
                    notifications: &[],
                    archived_notifications: &[],
                    browse_hits: &[],
                    remote_cache: &remote_cache,
                    remote_searching: false,
                    remote_finished: false,
                    default_repo: Some(&repo),
                    hosts: &hosts,
                    configured_repos: &configured,
                    forge_kind_for_repo: &lab_forge,
                },
            )
            .picks
            .into_iter()
            .map(|p| pick_summary(&p).0)
            .collect::<Vec<_>>()
        };

        assert_eq!(run("#42"), ["gitlab.example/team/app#42"]);
        assert_eq!(run("!42"), ["gitlab.example/team/app!42"]);
        assert_eq!(
            run("42"),
            ["gitlab.example/team/app!42", "gitlab.example/team/app#42",]
        );
    }

    #[test]
    fn url_with_comment_attaches_comment_url_and_unicode_highlights_by_char() {
        let hosts = ForgeHosts::configured(&[], &[]);
        let repo: RepoKey = "slatedb/slatedb".parse().unwrap();
        let items = vec![pr_item(
            "p1",
            "slatedb/slatedb",
            7,
            "Café — handle DurabilityLevel",
            "2026-09-20T12:00:00Z",
        )];
        let remote_cache = HashMap::new();
        let configured = vec![repo.clone()];

        let url = "https://github.com/slatedb/slatedb/pull/7#issuecomment-99";
        let res = results(
            url,
            &Sources {
                items: &items,
                open_item: None,
                notifications: &[],
                archived_notifications: &[],
                browse_hits: &[],
                remote_cache: &remote_cache,
                remote_searching: false,
                remote_finished: false,
                default_repo: Some(&repo),
                hosts: &hosts,
                configured_repos: &configured,
                forge_kind_for_repo: &github_forge,
            },
        );
        assert_eq!(res.picks.len(), 1);
        match &res.picks[0] {
            Pick::Subject {
                number: 7,
                comment_url,
                ..
            } => assert_eq!(comment_url.as_deref(), Some(url)),
            other => panic!("unexpected pick: {other:?}"),
        }

        // Unicode character indices: `"Café — handle DurabilityLevel"` -> `Durability` starts at char 14.
        let text_res = results(
            "durability",
            &Sources {
                items: &items,
                open_item: None,
                notifications: &[],
                archived_notifications: &[],
                browse_hits: &[],
                remote_cache: &remote_cache,
                remote_searching: false,
                remote_finished: false,
                default_repo: Some(&repo),
                hosts: &hosts,
                configured_repos: &configured,
                forge_kind_for_repo: &github_forge,
            },
        );
        match &text_res.picks[0] {
            Pick::Subject { title_matches, .. } => assert_eq!(title_matches, &[14..24]),
            other => panic!("unexpected pick: {other:?}"),
        }
    }

    #[test]
    fn prefix_cache_keeps_filtering_while_narrowing_query() {
        let hosts = ForgeHosts::configured(&[], &[]);
        let repo: RepoKey = "slatedb/slatedb".parse().unwrap();
        let configured = vec![repo.clone()];
        let mut cache = HashMap::new();
        cache.insert(
            RemoteQueryKey {
                repos: vec![repo.clone()],
                kind: None,
                query: String::new(),
            },
            Arc::new(vec![
                ScopedReference {
                    repo: repo.clone(),
                    reference: IssueReference {
                        number: 1147,
                        title: "Support `DurabilityLevel::Remote`".into(),
                        state: SubjectState::IssueOpen,
                    },
                },
                ScopedReference {
                    repo: repo.clone(),
                    reference: IssueReference {
                        number: 2355,
                        title: "Fix manifest writer".into(),
                        state: SubjectState::PrOpen,
                    },
                },
            ]),
        );

        let res = results(
            "slatedb/slatedb#114",
            &Sources {
                items: &[],
                open_item: None,
                notifications: &[],
                archived_notifications: &[],
                browse_hits: &[],
                remote_cache: &cache,
                remote_searching: true,
                remote_finished: false,
                default_repo: Some(&repo),
                hosts: &hosts,
                configured_repos: &configured,
                forge_kind_for_repo: &github_forge,
            },
        );
        assert_eq!(
            res.picks.iter().map(pick_summary).collect::<Vec<_>>(),
            [
                ("Open slatedb/slatedb#114".into(), Section::Direct),
                ("slatedb/slatedb#1147".into(), Section::Results),
            ]
        );
    }
}
