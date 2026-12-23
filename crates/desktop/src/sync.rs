//! Background work against the provider: catalog sync, per-project task
//! fetches, pushing locally created tasks and submitting time.
//!
//! Every provider call runs on a short-lived thread (the calls block on
//! network I/O); the result is applied to the store back on the main thread.
//! Each kind of work is single-flight, so there is never more than one
//! submission in progress — together with the outbox states in storage that
//! is what keeps a session from being logged twice.

use std::collections::HashSet;
use std::time::Duration;

use gpui::{Context, Task};
use quarter_core::{
    MINUTE, Millis, ProjectId, ProviderError, ProviderResult, SECOND, TaskId, now_ms,
};
use quarter_storage::{Submission, SubmitAction};

use crate::model::{AppModel, SyncState};

/// Full refresh of projects and assigned tasks.
const SYNC_INTERVAL: Millis = 15 * MINUTE;
/// Opening the picker refreshes data older than this.
const STALE_AFTER: Millis = 2 * MINUTE;
/// Browsing a project refreshes its task list when older than this.
const PROJECT_STALE_AFTER: Millis = 5 * MINUTE;
const OFFLINE_RETRY: Millis = 2 * MINUTE;
const SUBMIT_RETRY: Millis = 60 * SECOND;
const AUTH_RETRY: Millis = 30 * MINUTE;

#[derive(Default)]
pub struct Work {
    /// Bumped when the provider changes; results from older calls are dropped.
    epoch: u64,
    syncing: bool,
    pushing_tasks: bool,
    submitting: bool,
    /// Tasks whose creation may have reached the provider without us seeing
    /// the answer; looked up before they are created again.
    uncertain_tasks: HashSet<TaskId>,
    sync_timer: Option<Task<()>>,
    submit_timer: Option<Task<()>>,
}

impl Work {
    /// Forgets in-flight catalog work for the previous provider.
    pub fn reset_for_new_provider(&mut self) {
        self.epoch += 1;
        self.syncing = false;
        self.sync_timer = None;
    }
}

/// Runs a blocking closure on its own thread and awaits the result without
/// blocking GPUI's executors.
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn off_thread<R: Send + 'static>(
    f: impl FnOnce() -> R + Send + 'static,
) -> Option<R> {
    let operation = crate::activity::begin();
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::Builder::new()
        .name("quarter-net".into())
        .spawn(move || {
            let _operation = operation;
            let _ = tx.send(f());
        })
        .ok()?;
    rx.await.ok()
}

/// The browser has no threads: run the closure in place. Only the demo's
/// mock provider runs there, and it answers without blocking.
#[cfg(target_family = "wasm")]
pub(crate) async fn off_thread<R: Send + 'static>(
    f: impl FnOnce() -> R + Send + 'static,
) -> Option<R> {
    let _operation = crate::activity::begin();
    Some(f())
}

fn no_thread() -> ProviderError {
    ProviderError::Network("could not start a network thread".into())
}

fn state_for(e: &ProviderError) -> SyncState {
    match e {
        ProviderError::Network(_) => SyncState::Offline("Offline, using cached tasks".into()),
        ProviderError::Auth(_) => SyncState::NeedsSetup(format!(
            "API key was rejected. Update it in {}",
            crate::keymap::settings_token()
        )),
        ProviderError::RateLimited { .. } => {
            SyncState::Offline("Rate limited, retrying shortly".into())
        }
        ProviderError::Rejected(m) | ProviderError::Server(m) => SyncState::Error(m.clone()),
    }
}

impl AppModel {
    pub(crate) fn start_background(&mut self, cx: &mut Context<Self>) {
        self.sync_all(cx);
        // Picks up anything left queued or in flight by a previous run.
        self.pump_outbox(cx);
    }

    fn schedule_sync(&mut self, delay: Millis, cx: &mut Context<Self>) {
        self.work.sync_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(delay as u64)).await;
            let _ = this.update(cx, |this, cx| this.sync_all(cx));
        }));
    }

    /// Refreshes projects and assigned tasks unless that happened recently.
    pub fn sync_if_stale(&mut self, cx: &mut Context<Self>) {
        let stale = self.last_synced.is_none_or(|t| now_ms() - t > STALE_AFTER);
        if stale && !matches!(self.sync_state, SyncState::NeedsSetup(_)) {
            self.sync_all(cx);
        }
    }

    /// Fetches identity, projects and assigned tasks, then pushes pending
    /// tasks and submits queued time.
    pub fn sync_all(&mut self, cx: &mut Context<Self>) {
        let Some(provider) = self.provider.clone() else {
            return;
        };
        if self.work.syncing {
            return;
        }
        self.work.syncing = true;
        self.sync_state = SyncState::Syncing;
        cx.notify();
        let epoch = self.work.epoch;
        cx.spawn(async move |this, cx| {
            let result = off_thread(move || -> ProviderResult<_> {
                let me = provider.identity()?;
                let projects = provider.projects()?;
                let mine = provider.my_tasks()?;
                Ok((me, projects, mine))
            })
            .await
            .unwrap_or_else(|| Err(no_thread()));
            let _ = this.update(cx, |this, cx| {
                if epoch != this.work.epoch {
                    return; // provider changed meanwhile
                }
                this.work.syncing = false;
                match result {
                    Ok((me, projects, mine)) => {
                        let key = this.provider_key();
                        let saved = this
                            .store
                            .sync_projects(key, &projects)
                            .and_then(|_| this.store.sync_my_tasks(key, &mine));
                        match saved {
                            Ok(()) => {
                                this.sync_state = SyncState::Synced;
                                this.last_synced = Some(now_ms());
                                this.signed_in_as = Some(me.name);
                            }
                            Err(e) => {
                                this.sync_state =
                                    SyncState::Error(format!("could not save tasks: {e}"))
                            }
                        }
                        this.reload_catalog();
                        this.push_pending_tasks(cx);
                        this.pump_outbox(cx);
                        this.schedule_sync(SYNC_INTERVAL, cx);
                    }
                    Err(e) => {
                        eprintln!("quarter: sync failed: {e}");
                        this.sync_state = state_for(&e);
                        let retry = if e.is_transient() { OFFLINE_RETRY } else { SYNC_INTERVAL };
                        this.schedule_sync(retry, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Fetches every open task of `project` (not only the user's) if the
    /// cached list is missing or old. The picker shows the cache meanwhile.
    pub fn sync_project(&mut self, project: ProjectId, cx: &mut Context<Self>) {
        let Some(provider) = self.provider.clone() else {
            return;
        };
        if self.loading_projects.contains(&project) {
            return;
        }
        let synced = self.store.project_tasks_synced_at(project).ok().flatten();
        if synced.is_some_and(|t| now_ms() - t < PROJECT_STALE_AFTER) {
            return;
        }
        let Some(remote) = self.store.project_remote_id(project).ok().flatten() else {
            return;
        };
        self.loading_projects.insert(project);
        cx.notify();
        let (epoch, key) = (self.work.epoch, self.provider_key());
        cx.spawn(async move |this, cx| {
            let fetch_id = remote.clone();
            let result = off_thread(move || provider.project_tasks(&fetch_id))
                .await
                .unwrap_or_else(|| Err(no_thread()));
            let _ = this.update(cx, |this, cx| {
                this.loading_projects.remove(&project);
                if epoch != this.work.epoch {
                    return;
                }
                match result {
                    Ok(tasks) => {
                        if let Err(e) =
                            this.store.sync_project_tasks(key, &remote, &tasks, now_ms())
                        {
                            eprintln!("quarter: could not save project tasks: {e}");
                        }
                        this.reload_catalog();
                    }
                    Err(e) => {
                        eprintln!("quarter: could not load project tasks: {e}");
                        this.sync_state = state_for(&e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Creates locally created tasks at the provider.
    pub(crate) fn push_pending_tasks(&mut self, cx: &mut Context<Self>) {
        let Some(provider) = self.provider.clone() else {
            return;
        };
        if self.work.pushing_tasks {
            return;
        }
        let pending = self.store.pending_tasks(self.provider_key()).unwrap_or_default();
        if pending.is_empty() {
            return;
        }
        self.work.pushing_tasks = true;
        let uncertain = self.work.uncertain_tasks.clone();
        cx.spawn(async move |this, cx| {
            let results = off_thread(move || {
                let mut out = Vec::new();
                for p in pending {
                    let result = (|| {
                        // A previous attempt may have created it: look first.
                        if uncertain.contains(&p.task_id) {
                            let existing = provider.project_tasks(&p.project_remote_id)?;
                            if let Some(t) =
                                existing.into_iter().find(|t| t.mine && t.name == p.name)
                            {
                                return Ok(t);
                            }
                        }
                        provider.create_task(&p.project_remote_id, &p.name)
                    })();
                    let stop = result
                        .as_ref()
                        .is_err_and(|e| e.is_transient() || matches!(e, ProviderError::Auth(_)));
                    out.push((p.task_id, result));
                    if stop {
                        break; // offline or unauthorised: the rest would fail too
                    }
                }
                out
            })
            .await
            .unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.work.pushing_tasks = false;
                for (id, result) in results {
                    match result {
                        Ok(task) => {
                            this.work.uncertain_tasks.remove(&id);
                            if let Err(e) = this.store.resolve_task(id, &task) {
                                eprintln!("quarter: could not record created task: {e}");
                            }
                        }
                        Err(ProviderError::Rejected(m)) => {
                            let _ = this.store.task_create_failed(id, &m);
                        }
                        Err(e) => {
                            if e.maybe_applied() {
                                this.work.uncertain_tasks.insert(id);
                            }
                            this.sync_state = state_for(&e);
                        }
                    }
                }
                this.reload_catalog();
                this.pump_outbox(cx); // sessions waiting for these tasks
                cx.notify();
            });
        })
        .detach();
    }

    fn schedule_submit(&mut self, delay: Millis, cx: &mut Context<Self>) {
        self.work.submit_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(delay as u64)).await;
            let _ = this.update(cx, |this, cx| this.pump_outbox(cx));
        }));
    }

    /// Sends queued sessions (and updates and deletions of sent ones) one at a
    /// time until the outbox is empty or a failure says to wait.
    pub(crate) fn pump_outbox(&mut self, cx: &mut Context<Self>) {
        let Some(provider) = self.provider.clone() else {
            return;
        };
        if self.work.submitting {
            return;
        }
        self.work.submitting = true;
        let key = self.provider_key();
        cx.spawn(async move |this, cx| {
            loop {
                // Claim on the main thread; the claim is committed before the
                // request goes out.
                let claimed = this
                    .update(cx, |this, _| {
                        let sub = this.store.next_submission(key, now_ms()).ok().flatten()?;
                        this.store.mark_sending(sub.session_id).ok()?.then_some(sub)
                    })
                    .ok()
                    .flatten();
                let Some(sub) = claimed else { break };
                let (p, entry, action) = (provider.clone(), sub.entry.clone(), sub.action.clone());
                let result = off_thread(move || -> ProviderResult<String> {
                    match action {
                        SubmitAction::Update(id) => p.update_time(&id, &entry).map(|()| id),
                        SubmitAction::Delete(id) => p.delete_time(&id).map(|()| id),
                        SubmitAction::Log { uncertain } => {
                            if uncertain && let Some(id) = p.find_logged_time(&entry)? {
                                return Ok(id); // the earlier attempt did land
                            }
                            p.log_time(&entry)
                        }
                    }
                })
                .await
                .unwrap_or_else(|| Err(no_thread()));
                let go_on = this
                    .update(cx, |this, cx| this.finish_submission(&sub, result, cx))
                    .unwrap_or(false);
                if !go_on {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.work.submitting = false;
                this.reload_sessions();
                cx.notify();
            });
        })
        .detach();
    }

    /// Records the outcome of one submission. Returns whether to continue
    /// with the next queued session.
    fn finish_submission(
        &mut self,
        sub: &Submission,
        result: ProviderResult<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let (id, now) = (sub.session_id, now_ms());
        let go_on = match result {
            // An update or deletion that could not be recorded stays in
            // flight and is simply sent again next time (harmless), as after
            // a crash.
            Ok(_) if !matches!(sub.action, SubmitAction::Log { .. }) => {
                let recorded = match sub.action {
                    SubmitAction::Delete(_) => self.store.mark_deleted(id),
                    _ => self.store.mark_updated(id, now),
                };
                match recorded {
                    Ok(()) => true,
                    Err(e) => {
                        eprintln!(
                            "quarter: changed entry {id} remotely but could not record it: {e}"
                        );
                        self.schedule_submit(SUBMIT_RETRY, cx);
                        false
                    }
                }
            }
            Ok(remote_id) => match self.store.mark_sent(id, &remote_id, now) {
                Ok(()) => true,
                Err(e) => {
                    // The provider has the entry but we could not record that.
                    // Keep the session uncertain (so the next attempt looks it
                    // up instead of logging again) and back off: retrying
                    // immediately would spin on the same failure.
                    let msg = format!("logged as {remote_id} but could not record it: {e}");
                    eprintln!("quarter: {msg}");
                    let _ = self.store.mark_retry(id, &msg, now + SUBMIT_RETRY, true);
                    self.schedule_submit(SUBMIT_RETRY, cx);
                    false
                }
            },
            Err(ProviderError::Rejected(m)) => {
                let _ = self.store.mark_failed(id, &m);
                true
            }
            Err(e @ ProviderError::Auth(_)) => {
                let _ =
                    self.store.mark_retry(id, &e.to_string(), now + AUTH_RETRY, sub.uncertain());
                self.sync_state = state_for(&e);
                false
            }
            Err(e) => {
                let wait = match e {
                    ProviderError::RateLimited { retry_after_ms } => retry_after_ms,
                    _ => SUBMIT_RETRY,
                };
                let maybe_applied = sub.uncertain() || e.maybe_applied();
                let _ = self.store.mark_retry(id, &e.to_string(), now + wait, maybe_applied);
                self.sync_state = state_for(&e);
                self.schedule_submit(wait, cx);
                false
            }
        };
        self.consolidate_waiting();
        self.reload_sessions();
        cx.notify();
        go_on
    }
}
