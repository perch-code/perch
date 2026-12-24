//! Each configured account owns an independently validated inbox.
use std::collections::BTreeMap;

use perch_core::ForgeId;
use perch_forge::{Conditional, ForgeError};

use super::*;

#[derive(Clone)]
pub(super) struct Schedule {
    since: tokio::time::Instant,
    delay: Duration,
    rate_limited: bool,
    reconcile: bool,
    pub(super) auth: Option<perch_forge::CredentialVersion>,
    failure: Option<Status>,
}

impl Schedule {
    #[cfg(test)]
    pub(super) fn elapse(&mut self, elapsed: Duration) {
        self.since -= elapsed;
    }
    fn floor(&self, now: tokio::time::Instant) -> Duration {
        self.delay
            .saturating_sub(now.saturating_duration_since(self.since))
    }
    fn wait(&self, now: tokio::time::Instant, interval: Duration) -> Duration {
        if self.rate_limited {
            self.floor(now)
        } else {
            self.delay
                .max(interval)
                .saturating_sub(now.saturating_duration_since(self.since))
        }
    }
}

// A pending viewer probe is inconclusive. Report setup or access failures only
// after every remaining configured account has given a definitive answer.
pub(super) fn probe_failure(registry: &perch_forge::ForgeRegistry) -> Option<Status> {
    use perch_forge::ForgeAuthStatus;
    let mut failure = None;
    for summary in registry.summaries() {
        match &summary.auth_status {
            ForgeAuthStatus::Connected { .. } => return None,
            ForgeAuthStatus::AccessExpired { remediation } => {
                failure = Some(remediation.clone());
            }
            ForgeAuthStatus::Error { message } => {
                failure.get_or_insert_with(|| message.clone());
            }
            ForgeAuthStatus::Unauthorized | ForgeAuthStatus::Unconfigured => {}
        }
    }
    Some(match failure {
        Some(message) => Status::Error { message },
        None => Status::NoToken {
            detail: NO_TOKEN.into(),
        },
    })
}

/// The earliest eligible inbox in the current registry. A newly configured
/// account without a prior observation is immediately eligible.
fn next_inbox(
    state: &ForgeState,
    now: tokio::time::Instant,
    interval: Duration,
) -> Option<Duration> {
    state
        .registry
        .iter()
        .filter(|f| f.notifications().is_some())
        .map(|f| {
            state
                .inbox_schedule
                .get(f.id())
                .map_or(Duration::ZERO, |s| s.wait(now, interval))
        })
        .min()
}

pub(super) fn current_delay(ctx: &Ctx) -> Option<Duration> {
    let state = ctx.forges.read().unwrap_or_else(|p| p.into_inner());
    next_inbox(
        &state,
        tokio::time::Instant::now(),
        Duration::from_secs(ctx.config().poll_interval_secs.max(1)),
    )
}

pub(super) fn defer_account(ctx: &Ctx, owner: &Arc<dyn perch_forge::Forge>, error: &ForgeError) {
    if let ForgeError::RateLimited {
        forge,
        reset_epoch,
        retry_after_secs,
    } = error
    {
        let mut state = ctx.forges.write().unwrap_or_else(|p| p.into_inner());
        if !state
            .registry
            .by_id(forge)
            .is_some_and(|registered| Arc::ptr_eq(&registered, owner))
        {
            return;
        }
        let now = tokio::time::Instant::now();
        let delay = backoff_until(*reset_epoch, *retry_after_secs);
        let entry = state
            .inbox_schedule
            .entry(forge.clone())
            .or_insert(Schedule {
                since: now,
                delay,
                rate_limited: true,
                reconcile: false,
                auth: None,
                failure: Some(describe_error(error)),
            });
        entry.delay = delay.max(entry.floor(now));
        entry.since = now;
        entry.rate_limited = true;
    }
}
pub(super) async fn refresh(ctx: &Ctx, mode: NotificationPollMode) -> PollAfter {
    poll(ctx, mode, true).await
}
pub(super) async fn poll(ctx: &Ctx, mode: NotificationPollMode, manual: bool) -> PollAfter {
    let connections = ctx.forge_connections();
    if ctx
        .with_current_forges(&connections, || ctx.send_status(Status::Refreshing))
        .is_none()
    {
        return PollAfter::superseded();
    }
    let routes = NotificationRoutes::new(&connections.config, ctx.drivers.as_ref());
    let mut pending = tokio::task::JoinSet::new();
    let schedule = {
        let mut state = ctx.forges.write().unwrap_or_else(|p| p.into_inner());
        if state.generation != connections.generation {
            return PollAfter::superseded();
        }
        if mode == NotificationPollMode::Reconcile {
            for s in state.inbox_schedule.values_mut() {
                s.reconcile = true;
            }
        }
        state.inbox_schedule.clone()
    };
    let now = tokio::time::Instant::now();
    for forge in connections
        .registry
        .iter()
        .filter(|f| f.notifications().is_some())
    {
        let entry = schedule.get(forge.id());
        if entry.is_some_and(|s| {
            let due = if manual {
                s.floor(now)
            } else {
                s.wait(
                    now,
                    Duration::from_secs(connections.config.poll_interval_secs.max(1)),
                )
            };
            !due.is_zero()
        }) {
            continue;
        }
        let reconcile =
            mode == NotificationPollMode::Reconcile || entry.is_some_and(|s| s.reconcile);
        let forge = forge.clone();
        let previous = entry.map(|schedule| schedule.auth);
        let cursor = if !reconcile && !connections.ignore_cached_validator {
            ctx.with_cache(|c| c.notifications_cursor(forge.id()))
                .and_then(Result::ok)
                .flatten()
        } else {
            None
        };
        pending.spawn(async move {
            let inbox = forge.notifications().expect("account has an inbox");
            let version = forge.credential_version();
            let cursor = cursor.filter(|_| {
                previous.is_none_or(|accepted| accepted.is_some() && accepted == version)
            });
            let mut answer = inbox.poll_notifications(cursor.as_deref()).await;
            let mut current = forge.credential_version();
            // A refreshed credential cannot reuse the previous user's validator.
            if answer.is_ok() && current != version {
                answer = inbox.poll_notifications(None).await;
                if forge.credential_version() != current {
                    answer = Err(ForgeError::Conflict(
                        "Credentials changed during the inbox poll".into(),
                    ));
                }
                current = forge.credential_version();
            }
            (forge.id().clone(), current, answer)
        });
    }
    let mut changed = BTreeMap::new();
    let mut rows = Vec::new();
    let mut error = None;
    let mut successful = false;
    let mut updates = BTreeMap::new();
    while let Some(result) = pending.join_next().await {
        let (id, version, result) = match result {
            Ok(result) => result,
            Err(e) => {
                error = Some(ForgeError::Network(e.to_string()));
                continue;
            }
        };
        match result {
            Ok(poll) => {
                successful = true;
                let wait = Duration::from_secs(poll.poll_interval_secs.unwrap_or(30));
                updates.insert(
                    id.clone(),
                    Schedule {
                        since: tokio::time::Instant::now(),
                        delay: wait.max(Duration::from_secs(1)),
                        rate_limited: false,
                        reconcile: false,
                        auth: version,
                        failure: None,
                    },
                );
                if let Conditional::Changed { value, validator } = poll.threads {
                    rows.extend(value.into_iter().filter_map(|row| routes.polled(row, &id)));
                    changed.insert(
                        id,
                        InboxRevision {
                            cursor: validator,
                            version,
                            legacy_ids: poll.legacy_ids,
                        },
                    );
                }
            }
            Err(e) => {
                if !matches!(e, ForgeError::Unconfigured { .. }) {
                    tracing::warn!(forge = %id, error = %e, "forge inbox poll failed");
                }
                let (delay, limited) = match &e {
                    ForgeError::RateLimited {
                        reset_epoch,
                        retry_after_secs,
                        ..
                    } => (backoff_until(*reset_epoch, *retry_after_secs), true),
                    _ => (Duration::from_secs(30), false),
                };
                updates.insert(
                    id.clone(),
                    Schedule {
                        since: tokio::time::Instant::now(),
                        delay,
                        rate_limited: limited,
                        reconcile: mode == NotificationPollMode::Reconcile
                            || schedule.get(&id).is_some_and(|s| s.reconcile),
                        auth: None,
                        failure: Some(describe_error(&e)),
                    },
                );
                // A signed-out ambient account must not mask an active account's failure.
                if error.is_none() || matches!(error, Some(ForgeError::Unconfigured { .. })) {
                    error = Some(e);
                }
            }
        }
    }
    if ctx.with_current_forges(&connections, || ()).is_none() {
        return PollAfter::superseded();
    }
    if !changed.is_empty() {
        let Some(visible) = ctx.publish_verified_inboxes(&connections, rows, &changed) else {
            return PollAfter::superseded();
        };
        attend(ctx, &visible).await;
    }
    let interval = Duration::from_secs(connections.config.poll_interval_secs.max(1));
    let now = tokio::time::Instant::now();
    let (registry, wait, active, last_failure, succeeded_ids) = {
        let mut state = ctx.forges.write().unwrap_or_else(|p| p.into_inner());
        if state.generation != connections.generation {
            return PollAfter::superseded();
        }
        let mut succeeded_ids = Vec::new();
        // A concurrent mutation can have imposed a newer rate limit while
        // the inbox request was running. Preserve the later deadline.
        for (id, mut update) in updates {
            if update.auth.is_some() {
                succeeded_ids.push(id.clone());
            }
            if let Some(old) = state
                .inbox_schedule
                .get(&id)
                .filter(|s| s.rate_limited && s.floor(now) > update.floor(now))
            {
                update.since = now;
                update.delay = old.floor(now);
                update.rate_limited = true;
            }
            state.inbox_schedule.insert(id, update);
        }
        for id in &succeeded_ids {
            if state.registry.verified_login(id).is_none() {
                if let Some(forge) = state.registry.by_id(id) {
                    ctx.start_viewer_probe(&mut state, forge);
                }
            }
        }
        let active = state.inbox_authenticated();
        let wait =
            next_inbox(&state, now, interval).unwrap_or(interval.max(Duration::from_secs(30)));
        let last_failure = state
            .inbox_schedule
            .values()
            .filter_map(|s| s.failure.clone())
            .max_by_key(|s| u8::from(!matches!(s, Status::NoToken { .. })));
        (
            state.registry.clone(),
            wait,
            active,
            last_failure,
            succeeded_ids,
        )
    };
    let authenticated = active
        || registry
            .iter()
            .any(|f| f.notifications().is_none() && registry.verified_login(f.id()).is_some());
    let pending_other = registry.summaries().iter().any(|s| {
        matches!(
            s.auth_status,
            perch_forge::ForgeAuthStatus::Connected { viewer: None }
        ) && registry
            .by_id(&s.id)
            .is_some_and(|f| f.notifications().is_none())
    });
    let idle = || {
        let source = succeeded_ids
            .iter()
            .find_map(|id| registry.by_id(id).and_then(|f| f.credential_source()))
            .or_else(|| {
                registry
                    .iter()
                    .filter(|f| registry.verified_login(f.id()).is_some())
                    .find_map(|f| f.credential_source())
            })
            .or_else(|| registry.iter().find_map(|f| f.credential_source()))
            .unwrap_or_else(|| "forge".into());
        Status::Idle {
            at: Timestamp::now(),
            source,
        }
    };
    let other_failure = probe_failure(&registry);
    let status = if successful || active || (authenticated && error.is_none()) {
        idle()
    } else if let Some(unconfigured @ ForgeError::Unconfigured { .. }) = &error {
        // An unsigned account can be due while another inbox is still
        // backing off. Keep showing the actionable error from that inbox.
        last_failure
            .filter(|status| !matches!(status, Status::NoToken { .. }))
            .or(other_failure)
            .unwrap_or_else(|| {
                if pending_other || authenticated {
                    idle()
                } else {
                    describe_error(unconfigured)
                }
            })
    } else if let Some(error) = error {
        if matches!(error, ForgeError::Unauthorized { .. }) && (authenticated || pending_other) {
            Status::Error {
                message: error.to_string(),
            }
        } else {
            describe_error(&error)
        }
    } else if let Some(last) = last_failure.filter(|_| !pending_other && !authenticated) {
        if matches!(last, Status::NoToken { .. })
            && other_failure
                .as_ref()
                .is_some_and(|status| !matches!(status, Status::NoToken { .. }))
        {
            other_failure.unwrap_or(last)
        } else {
            last
        }
    } else {
        other_failure.unwrap_or_else(idle)
    };
    if ctx
        .with_current_forges(&connections, || ctx.send_status(status))
        .is_none()
    {
        return PollAfter::superseded();
    }
    if successful {
        let background = ctx.clone();
        tokio::spawn(async move {
            look_at_subjects(&background).await;
            done_closed_notifications(&background, Timestamp::now()).await;
            look_for_runs(&background).await;
            description_rewrite::schedule_inbox_summaries(&background);
        });
        spawn_sweep(ctx);
    }
    PollAfter {
        wait: wait.max(Duration::from_millis(1)),
        completed: successful,
    }
}

pub(super) type ChangedInboxes = BTreeMap<ForgeId, InboxRevision>;

pub(super) struct InboxRevision {
    pub(super) cursor: Option<String>,
    pub(super) version: Option<perch_forge::CredentialVersion>,
    pub(super) legacy_ids: BTreeMap<String, String>,
}
