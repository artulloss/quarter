//! Tasks recognized by their own web page at the provider, such as
//! `https://acme.teamwork.com/app/tasks/123`.
//!
//! The provider reads the task's id from the address
//! ([`quarter_core::Provider::task_id_from_url`]; a provider without task
//! pages never does), which makes the page a [`ContextKind::Task`] key. From
//! there it is a context like any other, only certain: scoring, Smart
//! ordering, carryover, reminders and Review Time all treat it alike.
//!
//! This module finds the cached task behind such a key, and asks the provider
//! about tasks the cache does not have or may have out of date. Each task is
//! asked about once, then not again for a while, whatever the answer.

use std::collections::HashMap;

use gpui::Context as Cx;
use quarter_core::context::{Association, Context, ContextKey, ContextKind, assoc};
use quarter_core::{Millis, ProviderError, ProviderResult, TaskId, TaskLookup, now_ms};
use quarter_storage::Store;

use crate::model::AppModel;
use crate::sync::{OFFLINE_RETRY, SYNC_INTERVAL, off_thread};

/// When the provider may be asked about a task again, by its id there.
#[derive(Default)]
pub struct Lookups(HashMap<String, Millis>);

impl Lookups {
    /// Whether to ask about `id` now; if so, not again until [`Self::done`].
    fn begin(&mut self, id: &str, now: Millis) -> bool {
        self.0.retain(|_, until| *until > now);
        if self.0.contains_key(id) {
            return false;
        }
        self.0.insert(id.to_string(), Millis::MAX);
        true
    }

    fn done(&mut self, id: &str, until: Millis) {
        self.0.insert(id.to_string(), until);
    }
}

/// Whether the cache is not enough for a task whose page is open. `mine` is
/// `None` when the picker does not have it. Syncing keeps the user's own tasks
/// up to date, and a project's when its list was fetched (`synced`).
fn needs_lookup(mine: Option<bool>, synced: Option<Millis>, now: Millis) -> bool {
    match mine {
        Some(true) => false,
        Some(false) => synced.is_none_or(|at| now - at > SYNC_INTERVAL),
        None => true,
    }
}

/// How long to wait before asking about the same task again.
fn ask_again_after(result: &ProviderResult<TaskLookup>) -> Millis {
    match result {
        Err(ProviderError::RateLimited { retry_after_ms }) => (*retry_after_ms).max(OFFLINE_RETRY),
        Err(e) if e.is_transient() => OFFLINE_RETRY,
        _ => SYNC_INTERVAL,
    }
}

/// Brings the cache in line with what the provider said. Whether it may have
/// changed. An error changes nothing: what is cached still counts.
fn save(
    store: &mut Store,
    provider: &str,
    id: &str,
    found: &ProviderResult<TaskLookup>,
) -> Result<bool, String> {
    match found {
        Ok(TaskLookup::Open(task)) => store.add_remote_task(provider, task).map(|_| true),
        Ok(TaskLookup::Completed | TaskLookup::Unavailable) => {
            store.task_by_remote_id(provider, id).and_then(|task| match task {
                Some(task) => store.deactivate_task(task).map(|()| true),
                None => Ok(false),
            })
        }
        Err(_) => Ok(false),
    }
    .map_err(|e| format!("could not save the task: {e}"))
}

impl AppModel {
    /// The key of the task page at `url`, if it is one of the provider's.
    pub(crate) fn task_page_key(&self, url: Option<&str>) -> Option<ContextKey> {
        let provider = self.provider.as_ref()?;
        let id = provider.task_id_from_url(url?)?;
        Some(ContextKey::task_page(provider.key(), &id))
    }

    /// The task behind the key of a task page, if the picker has it: open, and
    /// in an active project.
    pub(crate) fn page_task(&self, key: &ContextKey) -> Option<TaskId> {
        let id = key.task_id(self.provider_key())?;
        let task = self.store.task_by_remote_id(self.provider_key(), id).ok().flatten()?;
        self.catalog.task(task).map(|t| t.id)
    }

    /// Adds what the task pages among `keys` say to what was learned.
    pub(crate) fn add_pages(
        &self,
        assocs: &mut Vec<Association>,
        keys: &[ContextKey],
        now: Millis,
    ) {
        for key in keys.iter().filter(|k| k.kind == ContextKind::Task) {
            if let Some(task) = self.page_task(key) {
                assoc::add_page(assocs, key, task, now);
            }
        }
    }

    /// Asks the provider about the task whose page is open, if the cache does
    /// not answer that.
    pub(crate) fn look_up_page(&mut self, context: &Context, cx: &mut Cx<Self>) {
        let Some(key) = context.key(ContextKind::Task) else { return };
        let Some(provider) = self.provider.clone() else { return };
        let Some(id) = key.task_id(provider.key()).map(str::to_string) else { return };
        let now = now_ms();
        let cached = self.page_task(key).and_then(|t| self.catalog.task(t));
        let synced =
            cached.and_then(|t| self.store.project_tasks_synced_at(t.project_id).ok().flatten());
        if !needs_lookup(cached.map(|t| t.mine), synced, now) || !self.work.lookups.begin(&id, now)
        {
            return;
        }
        let (epoch, key) = (self.work.epoch(), key.clone());
        cx.spawn(async move |this, cx| {
            let asked = id.clone();
            let found = off_thread(move || provider.find_task(&asked))
                .await
                .unwrap_or_else(|| Err(ProviderError::Network("no network thread".into())));
            let _ = this.update(cx, |this, cx| {
                if epoch == this.work.epoch() {
                    this.page_looked_up(&id, &key, found, cx);
                }
            });
        })
        .detach();
    }

    fn page_looked_up(
        &mut self,
        id: &str,
        key: &ContextKey,
        found: ProviderResult<TaskLookup>,
        cx: &mut Cx<Self>,
    ) {
        let now = now_ms();
        let mut wait = ask_again_after(&found);
        let provider = self.provider_key();
        match save(&mut self.store, provider, id, &found) {
            Ok(true) => self.reload_catalog(),
            Ok(false) => {}
            Err(e) => eprintln!("quarter: {e}"),
        }
        let known = self.page_task(key).is_some();
        self.debug_log(|| match &found {
            Ok(TaskLookup::Open(_)) if known => "task page: found its task".into(),
            Ok(TaskLookup::Open(_)) => "task page: its project is not in the picker".into(),
            Ok(TaskLookup::Completed) => "task page: the task is completed".into(),
            Ok(TaskLookup::Unavailable) => "task page: the task is deleted or not visible".into(),
            Err(e) => format!("task page: could not look up the task: {e}"),
        });
        if matches!(found, Ok(TaskLookup::Open(_))) && !known {
            // Perhaps a project created since the last sync.
            self.sync_if_stale(cx);
            wait = OFFLINE_RETRY;
        }
        self.work.lookups.done(id, now + wait);
        if let Some(context) = self.current_context().filter(|c| c.keys.contains(key)) {
            self.recognize_context(&context.keys, now);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use quarter_core::context::{Feedback, Target, score};
    use quarter_core::{MINUTE, MockProvider, Provider, RemoteTask};

    use super::*;

    const P: &str = "mock";

    /// A store with the mock's projects and none of its tasks.
    fn projects_only(provider: &MockProvider) -> Store {
        let mut store = Store::open_in_memory().unwrap();
        store.sync_projects(P, &provider.projects().unwrap()).unwrap();
        store
    }

    fn cached(store: &Store, id: &str) -> Option<TaskId> {
        let task = store.task_by_remote_id(P, id).unwrap()?;
        store.load_catalog(P).unwrap().task(task).map(|t| t.id)
    }

    #[test]
    fn a_task_is_asked_about_once_until_it_is_time_again() {
        let mut lookups = Lookups::default();
        assert!(lookups.begin("1", 0));
        assert!(!lookups.begin("1", HOURS), "still being asked about");
        assert!(lookups.begin("2", 0));
        lookups.done("1", 100);
        assert!(!lookups.begin("1", 99));
        assert!(lookups.begin("1", 100));
    }

    const HOURS: Millis = 600 * MINUTE;

    #[test]
    fn the_cache_answers_for_what_syncing_keeps_up_to_date() {
        assert!(!needs_lookup(Some(true), None, HOURS));
        assert!(!needs_lookup(Some(false), Some(HOURS - MINUTE), HOURS));
        assert!(needs_lookup(Some(false), Some(0), HOURS));
        assert!(needs_lookup(Some(false), None, HOURS));
        assert!(needs_lookup(None, Some(HOURS), HOURS));
    }

    #[test]
    fn failures_are_retried_sooner_than_answers() {
        let after = |r| ask_again_after(&r);
        assert_eq!(after(Ok(TaskLookup::Unavailable)), SYNC_INTERVAL);
        assert_eq!(after(Ok(TaskLookup::Completed)), SYNC_INTERVAL);
        assert_eq!(after(Err(ProviderError::Network("x".into()))), OFFLINE_RETRY);
        let limited = |ms| after(Err(ProviderError::RateLimited { retry_after_ms: ms }));
        assert_eq!(limited(1), OFFLINE_RETRY);
        assert_eq!(limited(HOURS), HOURS);
        assert_eq!(after(Err(ProviderError::Auth("x".into()))), SYNC_INTERVAL);
    }

    #[test]
    fn an_uncached_task_page_is_resolved_and_then_suggests_its_task() {
        let provider = MockProvider::new(20);
        let mut store = projects_only(&provider);
        let id = provider.task_id_from_url("https://mock.example/tasks/5").unwrap();
        assert_eq!(cached(&store, &id), None);
        let found = provider.find_task(&id);
        assert!(save(&mut store, P, &id, &found).unwrap());
        let task = cached(&store, &id).unwrap();

        let key = ContextKey::task_page(P, &id);
        let suggested = |store: &Store| {
            let keys = std::slice::from_ref(&key);
            let mut assocs = store.context_associations(P, keys).unwrap();
            assoc::add_page(&mut assocs, &key, task, 0);
            score(keys, &assocs, 0).first().map(|s| (s.target, s.score))
        };
        assert_eq!(suggested(&store), Some((Target::Task(task), 1.0)));
        let keys = std::slice::from_ref(&key);
        store.context_feedback(P, keys, Target::Task(task), Feedback::Wrong, 0).unwrap();
        assert_eq!(suggested(&store), None);
    }

    #[test]
    fn completed_and_unavailable_tasks_leave_the_picker_and_errors_change_nothing() {
        let provider = MockProvider::new(20);
        let mut store = projects_only(&provider);
        for (id, gone) in [("5", TaskLookup::Completed), ("6", TaskLookup::Unavailable)] {
            save(&mut store, P, id, &provider.find_task(id)).unwrap();
            let offline = Err(ProviderError::Network("offline".into()));
            assert!(!save(&mut store, P, id, &offline).unwrap());
            assert!(cached(&store, id).is_some());
            assert!(save(&mut store, P, id, &Ok(gone.clone())).unwrap());
            assert_eq!(cached(&store, id), None);
            assert!(!save(&mut store, P, "never-seen", &Ok(gone)).unwrap());
        }
        provider.complete_task("7").unwrap();
        assert_eq!(provider.find_task("7"), Ok(TaskLookup::Completed));
        assert_eq!(provider.find_task("404"), Ok(TaskLookup::Unavailable));
    }

    #[test]
    fn a_task_in_an_unknown_project_is_not_suggested() {
        let mut store = projects_only(&MockProvider::new(1));
        let task = RemoteTask {
            id: "9".into(),
            project_id: "archived".into(),
            name: "Old".into(),
            mine: true,
            billable: None,
        };
        save(&mut store, P, "9", &Ok(TaskLookup::Open(task))).unwrap();
        assert_eq!(cached(&store, "9"), None);
    }
}
