//! Background work against the provider: catalog sync, per-project task
//! fetches, pushing locally created tasks and submitting time.
//!
//! Every provider call runs on a short-lived thread (the calls block on
//! network I/O); the result is applied to the store back on the main thread.
//! Each kind of work is single-flight, so there is never more than one
//! submission in progress — together with the outbox states in storage that
//! is what keeps a session from being logged twice.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures::future::{Either, join, join_all, select};
use gpui::{Context, Task};
use quarter_core::{
    MINUTE, Millis, ProjectId, Provider, ProviderError, ProviderResult, RemoteProject, RemoteTask,
    SECOND, TaskId, now_ms,
};
use quarter_storage::{Store, Submission};

use crate::model::{AppModel, SyncState};
use crate::time_sync::{self, Outcome};

/// Full refresh of projects and assigned tasks.
pub(crate) const SYNC_INTERVAL: Millis = 15 * MINUTE;
/// Opening the picker refreshes data older than this.
const STALE_AFTER: Millis = 2 * MINUTE;
/// Browsing a project refreshes its task list when older than this.
const PROJECT_STALE_AFTER: Millis = 5 * MINUTE;
pub(crate) const OFFLINE_RETRY: Millis = 2 * MINUTE;
pub(crate) const SUBMIT_RETRY: Millis = 60 * SECOND;
pub(crate) const AUTH_RETRY: Millis = 30 * MINUTE;
/// How long an AI request waits for current tasks before using cached ones.
pub(crate) const REFRESH_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct Work {
    /// Bumped when the provider changes; results from older calls are dropped.
    epoch: u64,
    catalog_order: FetchOrder,
    pub(crate) time: crate::time_sync::Reads,
    syncing: bool,
    pushing_tasks: bool,
    submitting: bool,
    /// Tasks whose creation may have reached the provider without us seeing
    /// the answer; looked up before they are created again.
    uncertain_tasks: HashSet<TaskId>,
    /// Tasks looked up because their page was open.
    pub(crate) lookups: crate::task_page::Lookups,
    sync_timer: Option<Task<()>>,
    submit_timer: Option<Task<()>>,
}

/// Keeps a slow fetch of the catalog from overwriting one started after it.
#[derive(Default)]
pub(crate) struct FetchOrder {
    started: u64,
    saved: u64,
}

impl FetchOrder {
    pub(crate) fn start(&mut self) -> u64 {
        self.started += 1;
        self.started
    }

    /// Whether to save what fetch `n` got: nothing newer was saved.
    pub(crate) fn may_save(&mut self, n: u64) -> bool {
        let newest = n > self.saved;
        if newest {
            self.saved = n;
        }
        newest
    }
}

/// Projects and the user's tasks, as the provider has them.
struct RemoteCatalog {
    projects: Vec<RemoteProject>,
    mine: Vec<RemoteTask>,
}

impl RemoteCatalog {
    fn fetch(provider: &dyn Provider) -> ProviderResult<Self> {
        Ok(Self { projects: provider.projects()?, mine: provider.my_tasks()? })
    }

    fn save(&self, store: &mut Store, key: &str) -> quarter_storage::Result<()> {
        store.sync_projects(key, &self.projects)?;
        store.sync_my_tasks(key, &self.mine)
    }
}

/// Saves the full task lists that were fetched, by the project's id at the
/// provider. Returns the first failure that says the cache may be out of date;
/// a refusal (the project is gone or not visible) does not.
fn save_task_lists(
    store: &mut Store,
    key: &str,
    lists: &[(String, ProviderResult<Vec<RemoteTask>>)],
    now: Millis,
) -> ProviderResult<()> {
    let mut outcome = Ok(());
    for (project, tasks) in lists {
        let saved = match tasks {
            Ok(tasks) => store.sync_project_tasks(key, project, tasks, now).map_err(not_saved),
            Err(ProviderError::Rejected(_)) => Ok(()),
            Err(e) => Err(e.clone()),
        };
        outcome = outcome.and(saved);
    }
    outcome
}

/// Claims the next submission of an outbox run begun at epoch `started`;
/// nothing more once the provider or account has changed, as it would go to
/// the one before.
fn claim(store: &mut Store, work: &mut Work, started: u64, key: &str) -> Option<Submission> {
    if work.epoch != started {
        return None;
    }
    let sub = store.next_submission(key, now_ms()).ok().flatten()?;
    store.mark_sending(sub.session_id).ok()?.then(|| {
        work.time.writes.claimed();
        sub
    })
}

fn not_saved(e: quarter_storage::Error) -> ProviderError {
    ProviderError::Server(format!("could not save tasks: {e}"))
}

impl Work {
    /// Forgets in-flight catalog work for the previous provider.
    pub fn reset_for_new_provider(&mut self) {
        self.epoch += 1;
        self.syncing = false;
        self.lookups = Default::default();
        self.time.forget_running();
        self.sync_timer = None;
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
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

pub(crate) fn no_thread() -> ProviderError {
    ProviderError::Network("could not start a network thread".into())
}

pub(crate) fn state_for(e: &ProviderError) -> SyncState {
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
        // Only here: no request is out yet, so these are of a previous run.
        match self.store.requeue_cut_off_deletions() {
            Ok(0) => {}
            Ok(_) => self.reload_sessions(),
            Err(e) => eprintln!("quarter: could not requeue deletions: {e}"),
        }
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
        if self.last_synced.is_none_or(|t| now_ms() - t > STALE_AFTER) {
            self.refresh_catalog(cx);
        }
    }

    /// Refreshes projects and assigned tasks, however recent they are.
    pub(crate) fn refresh_catalog(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.sync_state, SyncState::NeedsSetup(_)) {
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
        let order = self.work.catalog_order.start();
        cx.spawn(async move |this, cx| {
            let result = off_thread(move || -> ProviderResult<_> {
                Ok((provider.identity()?, RemoteCatalog::fetch(provider.as_ref())?))
            })
            .await
            .unwrap_or_else(|| Err(no_thread()));
            let _ = this.update(cx, |this, cx| {
                if epoch != this.work.epoch {
                    return; // provider changed meanwhile
                }
                this.work.syncing = false;
                match result {
                    Ok((me, catalog)) => {
                        let key = this.provider_key();
                        let saved = if this.work.catalog_order.may_save(order) {
                            catalog.save(&mut this.store, key)
                        } else {
                            Ok(())
                        };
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
                        if this.sync_state == SyncState::Synced {
                            this.sync_time(cx);
                        }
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

    /// Fetches projects, the user's tasks and every open task of `projects`
    /// now, however recent the cache is, for work that must not go by old
    /// data. On `Err` (also when it takes too long) the cache may be out of date.
    pub(crate) fn refresh_tasks(
        &mut self,
        projects: &[ProjectId],
        cx: &mut Context<Self>,
    ) -> Task<ProviderResult<()>> {
        let Some(provider) = self.provider.clone() else {
            return Task::ready(Ok(())); // only local tasks, or not set up yet
        };
        let remote: Vec<String> = projects
            .iter()
            .filter_map(|p| self.store.project_remote_id(*p).ok().flatten())
            .collect();
        let epoch = self.work.epoch;
        let order = self.work.catalog_order.start();
        cx.spawn(async move |this, cx| {
            let lists = join_all(remote.into_iter().map(|id| {
                let provider: Arc<dyn Provider> = provider.clone();
                async move {
                    let project = id.clone();
                    let tasks = off_thread(move || provider.project_tasks(&project)).await;
                    (id, tasks.unwrap_or_else(|| Err(no_thread())))
                }
            }));
            let catalog = {
                let provider = provider.clone();
                off_thread(move || RemoteCatalog::fetch(provider.as_ref()))
            };
            let timeout = cx.background_executor().timer(REFRESH_TIMEOUT);
            let fetch = std::pin::pin!(join(catalog, lists));
            let (catalog, lists) = match select(fetch, timeout).await {
                Either::Left((fetched, _)) => fetched,
                Either::Right(_) => {
                    return Err(ProviderError::Network("took too long to answer".into()));
                }
            };
            let catalog = catalog.unwrap_or_else(|| Err(no_thread()));
            this.update(cx, |this, cx| {
                if epoch != this.work.epoch {
                    return Err(ProviderError::Network("the provider changed meanwhile".into()));
                }
                let (key, now) = (this.provider_key(), now_ms());
                let result = catalog
                    .and_then(|c| {
                        if !this.work.catalog_order.may_save(order) {
                            return Ok(());
                        }
                        c.save(&mut this.store, key).map_err(not_saved)
                    })
                    .and(save_task_lists(&mut this.store, key, &lists, now));
                if result.is_ok() {
                    this.last_synced = Some(now);
                }
                if !this.work.syncing {
                    this.sync_state =
                        result.as_ref().map_or_else(state_for, |()| SyncState::Synced);
                }
                this.reload_catalog();
                cx.notify();
                result
            })
            .unwrap_or_else(|_| Err(ProviderError::Network("closed".into())))
        })
    }

    /// Fetches every open task of `project` (not only the user's) if the
    /// cached list is missing or old, or in any case with `now`. The picker
    /// shows the cache meanwhile.
    pub fn sync_project(&mut self, project: ProjectId, now: bool, cx: &mut Context<Self>) {
        let Some(provider) = self.provider.clone() else {
            return;
        };
        if self.loading_projects.contains(&project) {
            return;
        }
        let synced = self.store.project_tasks_synced_at(project).ok().flatten();
        if !now && synced.is_some_and(|t| now_ms() - t < PROJECT_STALE_AFTER) {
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
        let (key, started) = (self.provider_key(), self.work.epoch);
        cx.spawn(async move |this, cx| {
            loop {
                // Claim on the main thread; the claim is committed before the
                // request goes out.
                let claimed = this
                    .update(cx, |this, _| claim(&mut this.store, &mut this.work, started, key))
                    .ok()
                    .flatten();
                let Some(sub) = claimed else { break };
                let p = provider.clone();
                // Asked first, so a failure sends nothing.
                let account = off_thread(move || p.account()).await;
                let outcome = match account.unwrap_or_else(|| Err(no_thread())) {
                    Err(e) => Outcome::NoAccount(e),
                    Ok(account) => {
                        let noted = this.update(cx, |this, _| {
                            time_sync::note_account(&mut this.store, &sub, &account)
                        });
                        match noted {
                            Err(_) => break,
                            Ok(Err(e)) => Outcome::NoAccount(ProviderError::Server(format!(
                                "could not record the submission: {e}"
                            ))),
                            Ok(Ok(())) => {
                                let (p, request) = (provider.clone(), sub.clone());
                                off_thread(move || {
                                    time_sync::send_as(p.as_ref(), &request, account)
                                })
                                .await
                                .unwrap_or_else(|| Outcome::Failed(no_thread()))
                            }
                        }
                    }
                };
                let go_on = this
                    .update(cx, |this, cx| this.finish_submission(&sub, outcome, started, cx))
                    .unwrap_or(false);
                if !go_on {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.work.submitting = false;
                this.reload_sessions();
                // The provider or account changed: go on with the new one.
                if this.work.epoch != started {
                    this.pump_outbox(cx);
                }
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
        outcome: Outcome,
        started: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        let step = if started == self.work.epoch {
            time_sync::record(&mut self.store, sub, outcome, now_ms())
        } else {
            time_sync::record_stale(&mut self.store, sub, outcome, now_ms())
        };
        self.work.time.writes.finished();
        if let Some(wait) = step.wait {
            self.schedule_submit(wait, cx);
        }
        if let Some(e) = &step.error {
            self.sync_state = state_for(e);
        }
        self.consolidate_waiting();
        self.reload_sessions();
        cx.notify();
        step.go_on
    }
}

#[cfg(test)]
mod tests {
    use quarter_core::{HOUR, MockProvider, Span};
    use quarter_storage::{ManualEntry, NewSessions};

    use super::*;

    const P: &str = "mock";

    fn synced(provider: &MockProvider) -> Store {
        let mut store = Store::open_in_memory().unwrap();
        RemoteCatalog::fetch(provider).unwrap().save(&mut store, P).unwrap();
        store
    }

    fn has(store: &Store, name: &str) -> bool {
        store.load_catalog(P).unwrap().tasks.iter().any(|t| t.name == name)
    }

    #[test]
    fn a_refresh_brings_in_a_task_just_created_at_the_provider() {
        let provider = MockProvider::new(20);
        let mut store = synced(&provider);
        provider.create_task("p1", "Brand new").unwrap();
        assert!(!has(&store, "Brand new"));
        RemoteCatalog::fetch(&provider).unwrap().save(&mut store, P).unwrap();
        assert!(has(&store, "Brand new"));
    }

    #[test]
    fn a_projects_list_brings_in_tasks_of_others_and_drops_closed_ones() {
        let mut store = synced(&MockProvider::new(20));
        let task = |id: &str, name: &str| RemoteTask {
            id: id.into(),
            project_id: "p1".into(),
            name: name.into(),
            mine: false,
            billable: None,
        };
        let list = |tasks| [("p1".to_string(), Ok(tasks))];
        save_task_lists(&mut store, P, &list(vec![task("x", "Old name"), task("y", "Closed")]), 1)
            .unwrap();
        assert!(has(&store, "Old name") && has(&store, "Closed"));
        save_task_lists(&mut store, P, &list(vec![task("x", "Renamed")]), 2).unwrap();
        assert!(has(&store, "Renamed") && !has(&store, "Old name") && !has(&store, "Closed"));
    }

    #[test]
    fn a_failed_list_is_reported_and_the_others_are_saved() {
        let provider = MockProvider::new(20);
        let mut store = synced(&provider);
        let all = provider.project_tasks("p2").unwrap();
        let offline = ProviderError::Network("offline".into());
        let lists = [("p1".to_string(), Err(offline.clone())), ("p2".to_string(), Ok(all))];
        assert_eq!(save_task_lists(&mut store, P, &lists, 7), Err(offline));
        let synced: Vec<_> = store
            .load_catalog(P)
            .unwrap()
            .projects
            .iter()
            .filter_map(|p| store.project_tasks_synced_at(p.id).unwrap())
            .collect();
        assert_eq!(synced, [7]);
        // A project that is gone is no reason to doubt the rest.
        let gone = [("p1".to_string(), Err(ProviderError::Rejected("not found".into())))];
        assert_eq!(save_task_lists(&mut store, P, &gone, 8), Ok(()));
    }

    #[test]
    fn nothing_more_is_claimed_after_the_provider_changed() {
        let mut store = synced(&MockProvider::new(20));
        let task = store.load_catalog(P).unwrap().tasks[0].id;
        for hour in 0..2 {
            let entry = ManualEntry {
                task_id: task,
                span: Span { start: hour * HOUR, ms: 30 * MINUTE },
                note: String::new(),
                billable: None,
            };
            let new = NewSessions { auto_submit: true, ..NewSessions::drafts(P) };
            store.add_entry(&entry, None, new).unwrap();
        }
        let mut work = Work::default();
        let started = work.epoch();
        let first = claim(&mut store, &mut work, started, P).unwrap();
        work.reset_for_new_provider();
        store.mark_sent(first.session_id, "r1", "old account", 0).unwrap();
        work.time.writes.finished();
        assert!(claim(&mut store, &mut work, started, P).is_none());
        let started = work.epoch();
        let next = claim(&mut store, &mut work, started, P).unwrap();
        assert_ne!(next.session_id, first.session_id);
    }

    #[test]
    fn a_slow_fetch_does_not_overwrite_a_newer_one() {
        let mut order = FetchOrder::default();
        let (slow, quick) = (order.start(), order.start());
        assert!(order.may_save(quick));
        assert!(!order.may_save(slow));
        let next = order.start();
        assert!(order.may_save(next));
    }
}
