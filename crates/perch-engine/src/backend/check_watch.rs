//! Following an open pull request's checks until they stop moving.
//!
//! Each watch follows the owning forge's CI at the exact head shown in the
//! window. The forge can revalidate an earlier observation cheaply. When
//! checks change, the overview is read again to update the merge panel.
//!
//! Checks turn up after others finish: a workflow started by another's
//! `workflow_run`, a CI service that reports late. So nothing running is
//! not the end of it. Probing goes on until the checks have stood still
//! for `QUIET`, and a required check that has not reported holds the
//! rollup at pending for as long as it is missing.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use perch_core::{CheckState, Checks, ItemKind, PullRequest, SubjectKey};
use perch_forge::{Conditional, CredentialVersion};
use tokio::time::Instant;

use super::{publish_pull_request_overview, Ctx, Event};

/// How often the open items are looked over. Each has its own pace.
const TICK: Duration = Duration::from_secs(5);
/// The pace after a change, and to start with.
const FASTEST: Duration = Duration::from_secs(10);
/// The pace a commit that keeps still slows to.
const SLOWEST: Duration = Duration::from_secs(60);
/// How long settled checks must stand still before probing stops.
const QUIET: Duration = Duration::from_secs(3 * 60);

/// One open pull request's head, as followed so far.
struct Watch {
    head: String,
    /// `None` until the first probe.
    validator: Option<String>,
    account: Option<(u64, Option<CredentialVersion>)>,
    /// The checks as last read from the cache.
    seen: Option<Checks>,
    /// When the checks were last seen to move. Starts at the open.
    moved: Timestamp,
    every: Duration,
    due: Instant,
    /// The navigations showing this item at the last tick. One that is
    /// none of them is a fresh open, however soon after the last.
    navs: HashSet<u64>,
}

impl Watch {
    fn new(head: &str) -> Self {
        Self {
            head: head.to_string(),
            validator: None,
            account: None,
            seen: None,
            moved: Timestamp::now(),
            every: FASTEST,
            due: Instant::now(),
            navs: HashSet::new(),
        }
    }
}

/// The watch on `item_id` as it is shown now, by `navs` at `head`. A new
/// head starts afresh, and so does an item none of whose navigations last
/// seen are still showing it: closed and opened again between two ticks.
/// Another window keeping it open keeps its watch.
fn watch_for<'a>(
    watches: &'a mut HashMap<String, Watch>,
    item_id: &str,
    head: &str,
    navs: &HashSet<u64>,
) -> &'a mut Watch {
    let watch = watches
        .entry(item_id.to_string())
        .or_insert_with(|| Watch::new(head));
    if watch.head != head || (!watch.navs.is_empty() && watch.navs.is_disjoint(navs)) {
        *watch = Watch::new(head);
    }
    watch.navs = navs.clone();
    watch
}

/// Follow every window's open pull request for as long as Perch runs.
pub(super) fn spawn(ctx: &Ctx) {
    let ctx = ctx.clone();
    tokio::spawn(async move {
        let mut watches = HashMap::new();
        let mut clock = tokio::time::interval(TICK);
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            clock.tick().await;
            tick(&ctx, &mut watches).await;
        }
    });
}

async fn tick(base: &Ctx, watches: &mut HashMap<String, Watch>) {
    let open: Vec<(Ctx, String, u64, Arc<PullRequest>)> = base
        .views()
        .into_iter()
        .filter_map(|ctx| {
            let (item_id, nav, pr) = ctx.slot.lock().ok().and_then(|slot| {
                slot.as_ref().and_then(|c| {
                    Some((c.item_id.clone(), c.navigation_id, c.pull_request.clone()?))
                })
            })?;
            ctx.forge_for_repo(&pr.repo)?.0.ci()?;
            Some((ctx, item_id, nav, pr))
        })
        .collect();
    // Closing an item ends its watch, so opening it again starts afresh.
    // An open between two ticks is told by its navigation; see `watch_for`.
    watches.retain(|item_id, _| open.iter().any(|(_, id, _, _)| id == item_id));
    let mut showing: HashMap<String, HashSet<u64>> = HashMap::new();
    for (_, item_id, nav, _) in &open {
        showing.entry(item_id.clone()).or_default().insert(*nav);
    }

    for (ctx, item_id, _, pr) in open {
        let watch = watch_for(watches, &item_id, &pr.head_sha, &showing[&item_id]);
        let connections = ctx.forge_connections();
        let Some((forge, repo)) = connections.for_repo(&pr.repo) else {
            continue;
        };
        let Some(ci) = forge.ci() else { continue };
        let subject = SubjectKey::new(repo, ItemKind::PullRequest, pr.number);
        let account = Some((connections.generation, forge.credential_version()));
        if watch.account != account {
            *watch = Watch::new(&pr.head_sha);
            watch.navs = showing[&item_id].clone();
            watch.account = account;
        }
        if Instant::now() < watch.due {
            continue;
        }
        // Nothing until the open's own read of the checks is in.
        let Some(checks) = ctx
            .with_cache(|c| c.load_checks(&item_id, &pr.head_sha).ok().flatten())
            .flatten()
        else {
            continue;
        };
        // Whoever read them, this watch or a CI notification.
        if watch.seen.as_ref() != Some(&checks) {
            if watch.seen.is_some() {
                watch.moved = Timestamp::now();
                watch.every = FASTEST;
            }
            watch.seen = Some(checks.clone());
        }
        if !may_move(&checks, watch.moved, Timestamp::now()) {
            continue;
        }
        let probe = ci
            .probe_checks(&subject, &pr.head_sha, watch.validator.as_deref())
            .await;
        if ctx.with_current_forges(&connections, || ()).is_none()
            || account != Some((connections.generation, forge.credential_version()))
        {
            continue;
        }
        match probe {
            Ok(Conditional::Unchanged) if watch.validator.is_some() => {
                watch.every = (watch.every * 2).min(SLOWEST);
            }
            Ok(Conditional::Unchanged) => {
                watch.every = SLOWEST;
            }
            Ok(Conditional::Changed { value, validator }) => {
                watch.every = FASTEST;
                if value.agrees_with(&checks) || read_again(&ctx, &item_id, &pr).await {
                    watch.validator = validator;
                }
            }
            Err(e) => {
                tracing::info!(item = item_id, error = %e, "could not probe the checks");
                watch.every = SLOWEST;
            }
        }
        watch.due = Instant::now() + watch.every;
    }
}

/// Whether checks may still change: one is pending, a required one has
/// not reported, or they moved within `QUIET`. A commit with no rollup at
/// all is given `QUIET` for its first check to turn up, so a repository
/// without CI is not probed for as long as it is open.
fn may_move(checks: &Checks, moved: Timestamp, now: Timestamp) -> bool {
    if checks.state == CheckState::Running || checks.runs.iter().any(|run| run.state.is_pending()) {
        return true;
    }
    // A check that finished shortly before the open is still recent.
    let last = checks
        .runs
        .iter()
        .filter_map(|run| run.completed_at)
        .fold(moved, Timestamp::max);
    now.duration_since(last).as_secs() < QUIET.as_secs() as i64
}

/// The rollup again, without the loading state an open shows: the panel
/// keeps what it has until the new answer replaces it, and a failure is
/// only logged. A head that has moved on is news the view offers to fetch.
/// False when GitHub could not be asked.
async fn read_again(ctx: &Ctx, item_id: &str, pr: &PullRequest) -> bool {
    let connections = ctx.forge_connections();
    let Some((forge, repo)) = connections.for_repo(&pr.repo) else {
        return false;
    };
    let key = SubjectKey::new(repo, ItemKind::PullRequest, pr.number);
    // A watch can fail silently or find another head. Supersede a
    // visible refresh only once we have an overview to put in its place.
    let seen = ctx.status_requests.current(item_id);
    let version = forge.credential_version();
    let result = forge.fetch_change_overview(&key).await;
    let view = ctx.view_for(item_id);
    let ctx = &view;
    if version != forge.credential_version()
        || ctx.with_current_forges(&connections, || ()).is_none()
        || !ctx.shows_pull_request(item_id, pr)
    {
        return false;
    }
    match result {
        Ok(overview) if overview.head_sha == pr.head_sha => {
            let Some(status_generation) = ctx.status_requests.advance(item_id, Some(seen)) else {
                return false;
            };
            publish_pull_request_overview(ctx, item_id, pr, status_generation, overview);
        }
        Ok(_) => {
            if ctx.status_requests.current(item_id) != seen {
                return false;
            }
            let _ = ctx.events.send(Event::OpenItemChanged {
                item_id: item_id.to_string(),
            });
        }
        Err(e) => {
            tracing::info!(item = item_id, error = %e, "could not read the checks again");
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use perch_core::{Check, CheckKind, CheckRunState};

    fn run(state: CheckRunState, completed_at: Option<Timestamp>) -> Check {
        Check {
            name: "tests".into(),
            workflow: None,
            event: None,
            state,
            description: None,
            url: None,
            started_at: None,
            completed_at,
            kind: CheckKind::CheckRun,
        }
    }

    fn checks(state: CheckState, runs: Vec<Check>) -> Checks {
        Checks {
            state,
            url: None,
            runs,
        }
    }

    fn ago(now: Timestamp, secs: i64) -> Timestamp {
        now - jiff::SignedDuration::from_secs(secs)
    }

    #[test]
    fn running_checks_keep_the_watch_however_long_ago_they_moved() {
        let now = Timestamp::now();
        let running = checks(CheckState::Running, vec![run(CheckRunState::Pending, None)]);
        assert!(may_move(&running, ago(now, 3600), now));
    }

    #[test]
    fn a_required_check_not_yet_reported_keeps_the_watch() {
        // An EXPECTED rollup reads as running with nothing pending in it.
        let now = Timestamp::now();
        let expected = checks(
            CheckState::Running,
            vec![run(CheckRunState::Success, Some(ago(now, 3600)))],
        );
        assert!(may_move(&expected, ago(now, 3600), now));
    }

    #[test]
    fn no_rollup_is_waited_on_a_while_then_left() {
        let none = checks(CheckState::Unknown, vec![]);
        let now = Timestamp::now();
        assert!(may_move(&none, ago(now, 60), now));
        assert!(!may_move(&none, ago(now, 600), now));
    }

    #[test]
    fn settled_checks_are_watched_a_while_for_late_ones_then_left() {
        let now = Timestamp::now();
        let green = checks(
            CheckState::Passing,
            vec![run(CheckRunState::Success, Some(ago(now, 3600)))],
        );
        assert!(may_move(&green, ago(now, 60), now));
        assert!(!may_move(&green, ago(now, 600), now));
    }

    fn navs(ids: &[u64]) -> HashSet<u64> {
        ids.iter().copied().collect()
    }

    /// A watch that has stood still a while, as one long open has.
    fn settle(watch: &mut Watch) {
        watch.moved = ago(Timestamp::now(), 3600);
        watch.every = SLOWEST;
    }

    #[test]
    fn opening_an_item_again_between_two_ticks_starts_its_watch_afresh() {
        let mut watches = HashMap::new();
        settle(watch_for(&mut watches, "a", "head", &navs(&[1])));

        // Still showing under the same open: the watch goes on.
        let watch = watch_for(&mut watches, "a", "head", &navs(&[1]));
        assert_eq!(watch.every, SLOWEST);

        // Left for another item and back before the next tick: a new open.
        let watch = watch_for(&mut watches, "a", "head", &navs(&[3]));
        assert_eq!(watch.every, FASTEST);
        assert!(Timestamp::now().duration_since(watch.moved).as_secs() < 60);
    }

    #[test]
    fn another_window_opening_an_item_keeps_the_watch_one_still_shows() {
        let mut watches = HashMap::new();
        settle(watch_for(&mut watches, "a", "head", &navs(&[1])));
        let watch = watch_for(&mut watches, "a", "head", &navs(&[1, 7]));
        assert_eq!(watch.every, SLOWEST);
        let watch = watch_for(&mut watches, "a", "head", &navs(&[7]));
        assert_eq!(watch.every, SLOWEST);
    }

    #[test]
    fn a_new_head_starts_the_watch_afresh() {
        let mut watches = HashMap::new();
        settle(watch_for(&mut watches, "a", "one", &navs(&[1])));
        let watch = watch_for(&mut watches, "a", "two", &navs(&[1]));
        assert_eq!(watch.head, "two");
        assert_eq!(watch.every, FASTEST);
    }

    #[test]
    fn a_check_finished_just_before_the_open_counts_as_a_move() {
        let now = Timestamp::now();
        let red = checks(
            CheckState::Failing {
                workflow: "CI".into(),
            },
            vec![run(CheckRunState::Failure, Some(ago(now, 30)))],
        );
        assert!(may_move(&red, ago(now, 3600), now));
    }

    #[tokio::test]
    async fn a_gitlab_pull_never_enters_the_github_check_watch() {
        use crate::backend::tests::{ctx, nowhere, open_in_slot, store_pull};
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = ctx(dir.path(), &nowhere(), &[]);
        let mut item = store_pull(&ctx, 51);
        let Some(perch_core::ItemSubject::PullRequest(pr)) = &mut item.subject else {
            unreachable!()
        };
        pr.repo = "gitlab.example/acme/service".parse().unwrap();
        open_in_slot(&ctx, &item);
        let mut watches = HashMap::new();
        tick(&ctx, &mut watches).await;
        assert!(watches.is_empty());
    }

    #[tokio::test]
    async fn gitlab_watch_publishes_the_head_pipeline_and_backs_off_on_unchanged_checks() {
        use crate::backend::tests::{ctx, nowhere, open_in_slot, serve_by_method, store_pull};
        let dir = tempfile::tempdir().unwrap();
        let (base, requests) = serve_by_method(|method, path, headers| {
            assert!(headers
                .iter()
                .any(|h| h.eq_ignore_ascii_case("private-token: glpat-watch-test")));
            if path == "/api/graphql" {
                assert_eq!(method, "POST");
                return ("200 OK", r#"{"data":{"project":{"mergeRequest":{"userPermissions":{"updateMergeRequest":false}}}}}"#.into());
            }
            assert_eq!(method, "GET");
            let path = path.split('?').next().unwrap();
            let body = if path == "/user" {
                r#"{"id":1,"username":"viewer"}"#
            } else if path.ends_with("/merge_requests/51/pipelines") {
                r#"[{"id":32,"project_id":17,"sha":"head51","status":"success"}]"#
            } else if path.ends_with("/projects/17/pipelines/32/jobs") {
                r#"[{"name":"build","status":"success"}]"#
            } else if path.ends_with("/merge_requests/51") {
                r#"{"iid":51,"sha":"head51","state":"opened"}"#
            } else if path.ends_with("/approvals") {
                r#"{"approved":false}"#
            } else if path.ends_with("/reviewers") || path.ends_with("/bridges") {
                "[]"
            } else {
                return ("404 Not Found", "{}".into());
            };
            ("200 OK", body.into())
        });
        let (ctx, events) = ctx(dir.path(), &nowhere(), &[]);
        ctx.replace_config(
            perch_core::Config::parse(&format!(
                r#"
            [forge.providers.work]
            kind = "gitlab"
            host = "gitlab.example"
            api_url = "{base}"
            graphql_url = "{base}/api/graphql"
            [forge.providers.work.auth]
            token = "glpat-watch-test"
        "#
            ))
            .unwrap(),
        );
        let mut item = store_pull(&ctx, 51);
        item.repo = "gitlab.example/team/service".parse().unwrap();
        let Some(perch_core::ItemSubject::PullRequest(pr)) = &mut item.subject else {
            unreachable!()
        };
        pr.repo = item.repo.clone();
        pr.head_sha = "head51".into();
        ctx.with_cache(|cache| {
            cache.update_item(&item)?;
            cache.store_checks(&item.id, "head51", &checks(CheckState::Running, Vec::new()))
        })
        .unwrap()
        .unwrap();
        open_in_slot(&ctx, &item);
        let mut watches = HashMap::new();
        // The first authenticated read may initialize the client's credential revision.
        for _ in 0..3 {
            tick(&ctx, &mut watches).await;
            let watch = watches
                .get_mut(&item.id)
                .expect("watch registered for GitLab");
            if watch.validator.is_some() {
                break;
            }
            watch.due = Instant::now();
        }
        assert!(events
            .try_iter()
            .any(|e| matches!(e, Event::ChecksReady { checks, .. }
            if checks.state == CheckState::Passing && checks.runs[0].name == "build")));
        let overview_reads = || {
            requests
                .lock()
                .unwrap()
                .iter()
                .filter(|p| p.ends_with("/merge_requests/51"))
                .count()
        };
        assert_eq!(overview_reads(), 1);
        watches.get_mut(&item.id).unwrap().due = Instant::now();
        tick(&ctx, &mut watches).await;
        assert_eq!(overview_reads(), 1);
        assert_eq!(watches[&item.id].every, FASTEST * 2);
    }

    #[tokio::test]
    #[ignore = "requires a seeded GitLab CE project with a completed fixture pipeline"]
    async fn live_ce_watch_replaces_stale_checks_and_reuses_the_pipeline_validator() {
        use crate::backend::tests::{ctx, nowhere, open_in_slot};
        use crate::backend::ForgeReader;
        use std::env;
        let dir = tempfile::tempdir().unwrap();
        let (ctx, events) = ctx(dir.path(), &nowhere(), &[]);
        let url = env::var("GITLAB_TEST_URL").expect("set GITLAB_TEST_URL");
        let address = url.split_once("://").unwrap().1;
        let (host, subpath) = address.split_once('/').unwrap_or((address, ""));
        let key =
            perch_core::RepoKey::new(host, &env::var("GITLAB_TEST_PROJECT").unwrap()).unwrap();
        let token_file = env::var("GITLAB_TEST_TOKEN_FILE").expect("set a private token file path");
        ctx.replace_config(perch_core::Config::parse(&format!(
            "[forge.providers.live]\nkind = 'gitlab'\nhost = {}\napi_url = {}\nweb_base_path = {}\n[forge.providers.live.auth]\ntoken_command = ['cat', {}]\n",
            toml::Value::String(host.into()), toml::Value::String(format!("{}/api/v4", url.trim_end_matches('/'))),
            toml::Value::String(format!("/{}", subpath.trim_matches('/'))), toml::Value::String(token_file)
        )).unwrap());
        let reader = ForgeReader::new(&ctx, &key, ItemKind::PullRequest, 1).unwrap();
        let pull = reader.pull().await.unwrap();
        assert_eq!(
            reader.forge.parse_web_url(&pull.html_url).unwrap().subject,
            reader.key,
            "the watch's configured adapter must recognize CE's subpath-mounted MR URL"
        );
        let sha = pull.head_sha.clone();
        let mut item = perch_core::Item::new(&key, Timestamp::now());
        item.subject = Some(perch_core::ItemSubject::PullRequest(pull));
        ctx.with_cache(|cache| {
            cache.insert_item(&item)?;
            cache.store_checks(&item.id, &sha, &checks(CheckState::Running, Vec::new()))
        })
        .unwrap()
        .unwrap();
        open_in_slot(&ctx, &item);
        let mut watches = HashMap::new();
        tick(&ctx, &mut watches).await;
        assert!(events
            .try_iter()
            .any(|e| matches!(e, Event::ChecksReady { checks, .. }
            if checks.runs.iter().any(|run| run.name == "perch-bridge"))));
        assert!(watches[&item.id].validator.is_some());
        watches.get_mut(&item.id).unwrap().due = Instant::now();
        tick(&ctx, &mut watches).await;
        assert_eq!(watches[&item.id].every, FASTEST * 2);
    }

    #[tokio::test]
    async fn a_failed_watch_read_leaves_the_open_status_request_current() {
        use crate::backend::tests::{ctx, nowhere, open_in_slot, store_pull};
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = ctx(dir.path(), &nowhere(), &[]);
        let item = store_pull(&ctx, 51);
        let pr = item.pull_request().unwrap().clone();

        // Not open anywhere -> must return false so the watch validator is not advanced.
        assert!(!read_again(&ctx, &item.id, &pr).await);

        // The watch logs a failure without sending an event. The open's
        // read must still be able to settle the loading state.
        open_in_slot(&ctx, &item);
        let generation = crate::backend::begin_pull_request_status(&ctx, &item.id, &pr);
        assert!(!read_again(&ctx, &item.id, &pr).await);
        assert!(ctx.status_requests.is_current(&item.id, generation));
    }
}
