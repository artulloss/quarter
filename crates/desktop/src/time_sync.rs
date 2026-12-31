//! Reading time back from the provider, and checking an entry there before it
//! is changed or deleted.
//!
//! The requests run off the main thread and only the main thread writes to the
//! store, as in `sync.rs`. A read that began before the last outbox write is
//! never applied: it could put back old values, or import an entry just
//! deleted. So it is checked and applied in one main-thread step.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::{Either, LocalBoxFuture, Shared, join, select};
use gpui::{AsyncApp, Context, Task, WeakEntity};
use quarter_core::{Millis, Provider, ProviderError, ProviderResult, RemoteTime, now_ms};
use quarter_storage::{LinkedTime, Pulled, RemoteRead, SendCheck, Store, Submission, SubmitAction};

use crate::model::AppModel;
use crate::review_ai::{Scope, next_week, week_start};
use crate::sync::{
    AUTH_RETRY, FetchOrder, REFRESH_TIMEOUT, SUBMIT_RETRY, no_thread, off_thread, state_for,
};

/// How often a read is repeated that could not be applied, before it is left
/// for the next sync.
const REPEATS: usize = 3;

/// The reads of time, and the outbox writes they must not overlap.
#[derive(Default)]
pub(crate) struct Reads {
    pub(crate) writes: Writes,
    order: FetchOrder,
    /// Reads under way, by range.
    running: HashMap<(Millis, Millis), Shared<Task<ProviderResult<()>>>>,
}

/// Outbox requests, counted to tell whether a read began before the last one.
#[derive(Default)]
pub(crate) struct Writes {
    count: u64,
    in_flight: bool,
    waiting: Vec<oneshot::Sender<()>>,
}

/// What was true when a read began.
struct Ticket {
    epoch: u64,
    writes: u64,
    order: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Apply,
    /// Something was written, or a newer read applied, since it began.
    Repeat,
    /// The provider changed.
    Drop,
}

/// What a read does next.
enum Next {
    /// Something is being sent: nothing read meanwhile would be applied.
    Wait(oneshot::Receiver<()>),
    Read(Ticket),
    GiveUp,
}

/// What the provider has of a range.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Fetched {
    account: String,
    entries: Vec<RemoteTime>,
    gone: Vec<String>,
}

/// How one submission ended.
#[derive(Debug)]
pub(crate) enum Outcome {
    Logged {
        remote_id: String,
        account: String,
    },
    /// Updated, or deleted (also if it was already gone).
    Written,
    /// Who is signed in could not be asked: nothing was sent.
    NoAccount(ProviderError),
    /// An earlier log may have landed in another account: it waits for that
    /// one.
    OtherAccount(String),
    /// Failed before anything was written.
    NotSent(ProviderError),
    /// The write failed.
    Failed(ProviderError),
    /// Changed at the provider: merge that before sending.
    Absorb {
        account: String,
        remote: Option<RemoteTime>,
    },
    Refused(&'static str),
}

/// What the outbox does after an [`Outcome`] was recorded.
#[derive(Debug, Default)]
pub(crate) struct Step {
    /// With the next queued session.
    pub go_on: bool,
    /// Try the outbox again after this long.
    pub wait: Option<Millis>,
    /// To show in the sync state.
    pub error: Option<ProviderError>,
}

impl Writes {
    pub(crate) fn claimed(&mut self) {
        self.count += 1;
        self.in_flight = true;
    }

    pub(crate) fn finished(&mut self) {
        self.count += 1;
        self.in_flight = false;
        for waiting in self.waiting.drain(..) {
            let _ = waiting.send(());
        }
    }

    /// `None` with nothing in flight, else told when that ends.
    fn idle(&mut self) -> Option<oneshot::Receiver<()>> {
        self.in_flight.then(|| {
            let (tx, rx) = oneshot::channel();
            self.waiting.push(tx);
            rx
        })
    }
}

impl Reads {
    pub(crate) fn forget_running(&mut self) {
        self.running.clear();
    }

    fn start(&mut self, epoch: u64) -> Ticket {
        Ticket { epoch, writes: self.writes.count, order: self.order.start() }
    }

    /// What a read that has fetched `fetched` times so far does.
    fn next(&mut self, fetched: usize, epoch: u64) -> Next {
        if fetched > REPEATS {
            Next::GiveUp
        } else if let Some(sent) = self.writes.idle() {
            Next::Wait(sent)
        } else {
            Next::Read(self.start(epoch))
        }
    }

    /// Whether to apply what the read of `ticket` got. Call only to apply it
    /// there and then: it counts as the newest from here on.
    fn verdict(&mut self, ticket: &Ticket, epoch: u64) -> Verdict {
        if ticket.epoch != epoch {
            Verdict::Drop
        } else if self.writes.in_flight
            || self.writes.count != ticket.writes
            || !self.order.may_save(ticket.order)
        {
            Verdict::Repeat
        } else {
            Verdict::Apply
        }
    }
}

/// The provider's answer to reading entries back when it can't at all.
fn unsupported(e: &ProviderError) -> bool {
    *e == ProviderError::unsupported("Reading time entries")
}

/// The user's entries of the range, and those `linked` ones of this account
/// that are not among them, looked up one by one. `None`: the provider can't
/// read entries back.
fn fetch(
    provider: &dyn Provider,
    from: Millis,
    to: Millis,
    linked: &[LinkedTime],
) -> ProviderResult<Option<Fetched>> {
    let account = provider.account()?;
    let mut entries = match provider.time_entries(from, to) {
        Err(e) if unsupported(&e) => return Ok(None),
        entries => entries?,
    };
    let listed: HashSet<String> = entries.iter().map(|e| e.id.clone()).collect();
    let mut gone = Vec::new();
    // One of another or an unknown account can't be missing from this one.
    let ours = linked.iter().filter(|l| l.account.as_ref() == Some(&account));
    for LinkedTime { remote_id, .. } in ours.filter(|l| !listed.contains(&l.remote_id)) {
        match provider.time_entry(remote_id) {
            Ok(Some(entry)) => entries.push(entry),
            Ok(None) => gone.push(remote_id.clone()),
            // Not one the user may see: nothing is known about it.
            Err(e @ ProviderError::Rejected(_)) => {
                eprintln!("quarter: could not read time entry {remote_id}: {e}");
            }
            Err(e) => return Err(e),
        }
    }
    Ok(Some(Fetched { account, entries, gone }))
}

fn apply(
    store: &mut Store,
    key: &str,
    read: &Fetched,
    now: Millis,
) -> quarter_storage::Result<Pulled> {
    store.apply_remote_times(&RemoteRead {
        provider: key,
        account: &read.account,
        entries: &read.entries,
        gone: &read.gone,
        import: true,
        now,
    })
}

/// Records the account a first log is about to go to (see
/// [`Store::set_log_account`]). A retry keeps the one of the first attempt.
pub(crate) fn note_account(
    store: &mut Store,
    sub: &Submission,
    account: &str,
) -> quarter_storage::Result<()> {
    match sub.action {
        SubmitAction::Log { uncertain: false } => store.set_log_account(sub.session_id, account),
        _ => Ok(()),
    }
}

/// Sends a claimed submission as `account`; an update or deletion only once
/// the entry has been read again and nothing there would be lost.
pub(crate) fn send_as(provider: &dyn Provider, sub: &Submission, account: String) -> Outcome {
    let written = |result: ProviderResult<()>| match result {
        Ok(()) => Outcome::Written,
        Err(e) => Outcome::Failed(e),
    };
    match &sub.action {
        SubmitAction::Log { uncertain } => {
            if *uncertain {
                // Not to be found, and so logged twice, from another account.
                if sub.account.as_ref().is_some_and(|was| *was != account) {
                    let web = provider.web_name();
                    return Outcome::OtherAccount(format!(
                        "May already be in {web} under another account. \
                         It goes on when that account is back"
                    ));
                }
                match provider.find_logged_time(&sub.entry) {
                    // The earlier attempt did land.
                    Ok(Some(remote_id)) => return Outcome::Logged { remote_id, account },
                    Ok(None) => {}
                    Err(e) => return Outcome::NotSent(e),
                }
            }
            match provider.log_time(&sub.entry) {
                Ok(remote_id) => Outcome::Logged { remote_id, account },
                Err(e) => Outcome::Failed(e),
            }
        }
        SubmitAction::Update(id) | SubmitAction::Delete(id) => {
            match provider.time_entry(id) {
                // Sent unchecked, as before entries could be read.
                Err(e) if unsupported(&e) => {}
                Err(e) => return Outcome::NotSent(e),
                Ok(remote) => match sub.decide(&account, remote.as_ref()) {
                    SendCheck::Send => {}
                    SendCheck::AlreadyGone => return Outcome::Written,
                    SendCheck::Absorb => return Outcome::Absorb { account, remote },
                    SendCheck::Refuse(message) => return Outcome::Refused(message),
                },
            }
            if matches!(sub.action, SubmitAction::Delete(_)) {
                written(provider.delete_time(id))
            } else {
                written(provider.update_time(id, &sub.entry))
            }
        }
    }
}

/// Stores the outcome of one submission.
pub(crate) fn record(store: &mut Store, sub: &Submission, outcome: Outcome, now: Millis) -> Step {
    let id = sub.session_id;
    let next = Step { go_on: true, ..Step::default() };
    // Not stored: try again later rather than spin on the same failure.
    let later = Step { wait: Some(SUBMIT_RETRY), ..Step::default() };
    match outcome {
        Outcome::Logged { remote_id, account } => {
            match store.mark_sent(id, &remote_id, &account, now) {
                Ok(()) => next,
                Err(e) => {
                    // The provider has the entry but we could not record that.
                    // Keep the session uncertain, so the next attempt looks it
                    // up instead of logging again.
                    let msg = format!("logged as {remote_id} but could not record it: {e}");
                    eprintln!("quarter: {msg}");
                    let _ = store.mark_retry(id, &msg, now + SUBMIT_RETRY, true);
                    later
                }
            }
        }
        // An update or deletion that could not be recorded stays in flight
        // and is simply sent again next time (harmless), as after a crash.
        Outcome::Written => {
            let recorded = match sub.action {
                SubmitAction::Delete(_) => store.mark_deleted(id),
                _ => store.mark_updated(id, now),
            };
            match recorded {
                Ok(()) => next,
                Err(e) => {
                    eprintln!("quarter: changed entry {id} remotely but could not record it: {e}");
                    later
                }
            }
        }
        Outcome::Absorb { account, remote } => {
            match store.absorb_before_send(id, &account, remote.as_ref(), now) {
                Ok(()) => next,
                Err(e) => {
                    let msg = format!("could not merge what changed: {e}");
                    eprintln!("quarter: {msg}");
                    let _ = store.mark_retry(id, &msg, now + SUBMIT_RETRY, false);
                    later
                }
            }
        }
        Outcome::Refused(message) => {
            let _ = store.mark_failed(id, message);
            next
        }
        Outcome::Failed(ProviderError::Rejected(message)) => {
            let _ = store.mark_failed(id, &message);
            next
        }
        // The next ones would get the same answer.
        Outcome::NoAccount(e) => retry(store, sub, e, sub.uncertain(), now),
        Outcome::OtherAccount(message) => {
            let _ = store.mark_retry(id, &message, now + SUBMIT_RETRY, true);
            Step { go_on: true, wait: Some(SUBMIT_RETRY), error: None }
        }
        // Nothing was written, so only an earlier attempt leaves it in doubt.
        Outcome::NotSent(e) => {
            // A refusal to read one entry says nothing about the others. It is
            // backed off, so it is not picked again at once.
            let go_on = matches!(e, ProviderError::Rejected(_));
            Step { go_on, ..retry(store, sub, e, sub.uncertain(), now) }
        }
        Outcome::Failed(e) => {
            let maybe_applied = sub.uncertain() || e.maybe_applied();
            retry(store, sub, e, maybe_applied, now)
        }
    }
}

/// [`record`] for an answer that came after the provider or account changed:
/// it says nothing about the one now connected, so nothing is shown or waited
/// for, and the session may be tried again at once.
pub(crate) fn record_stale(
    store: &mut Store,
    sub: &Submission,
    outcome: Outcome,
    now: Millis,
) -> Step {
    record(store, sub, outcome, now);
    let _ = store.retry_at_once(sub.session_id);
    Step::default()
}

fn retry(
    store: &mut Store,
    sub: &Submission,
    e: ProviderError,
    maybe_applied: bool,
    now: Millis,
) -> Step {
    let wait = match e {
        ProviderError::Auth(_) => AUTH_RETRY,
        ProviderError::RateLimited { retry_after_ms } => retry_after_ms,
        _ => SUBMIT_RETRY,
    };
    let _ = store.mark_retry(sub.session_id, &e.to_string(), now + wait, maybe_applied);
    // Credentials are fixed in Settings, which syncs again.
    let wait = (!matches!(e, ProviderError::Auth(_))).then_some(wait);
    Step { go_on: false, wait, error: Some(e) }
}

fn closed<E>(_: E) -> ProviderError {
    ProviderError::Network("closed".into())
}

/// One read of `[from, to)`, repeated while it can't be applied. It is applied
/// only once `after` is done.
async fn read_range(
    this: &WeakEntity<AppModel>,
    cx: &mut AsyncApp,
    provider: Arc<dyn Provider>,
    epoch: u64,
    (from, to): (Millis, Millis),
    mut after: Option<LocalBoxFuture<'static, ()>>,
) -> ProviderResult<()> {
    let mut fetches = 0;
    loop {
        let (next, linked) = this
            .update(cx, |this, _| {
                let linked = this.store.linked_times(this.provider_key(), from, to);
                (this.work.time.next(fetches, epoch), linked)
            })
            .map_err(closed)?;
        let ticket = match next {
            Next::Read(ticket) => ticket,
            Next::Wait(sent) => {
                let _ = sent.await;
                continue;
            }
            Next::GiveUp => break,
        };
        fetches += 1;
        let linked =
            linked.map_err(|e| ProviderError::Server(format!("could not read time: {e}")))?;
        let provider = provider.clone();
        let fetched = off_thread(move || fetch(provider.as_ref(), from, to, &linked))
            .await
            .unwrap_or_else(|| Err(no_thread()))?;
        if let Some(after) = after.take() {
            after.await;
        }
        let done = this
            .update(cx, |this, cx| this.apply_time(&ticket, fetched.as_ref(), cx))
            .map_err(closed)?;
        if let Some(done) = done {
            return done;
        }
    }
    Err(ProviderError::Network("time was being sent meanwhile".into()))
}

impl AppModel {
    /// Brings the entries of `[from, to)` up to date with the provider.
    pub(crate) fn refresh_time(
        &mut self,
        from: Millis,
        to: Millis,
        cx: &mut Context<Self>,
    ) -> Task<ProviderResult<()>> {
        self.refresh_time_after((from, to), None, cx)
    }

    /// Several requests for a range at once are one read. A later one, such as
    /// the AI asking about its day or week, may so join a read of that range
    /// that is already running, and get what was there when it started.
    fn refresh_time_after(
        &mut self,
        range: (Millis, Millis),
        after: Option<LocalBoxFuture<'static, ()>>,
        cx: &mut Context<Self>,
    ) -> Task<ProviderResult<()>> {
        let Some(provider) = self.provider.clone() else {
            return Task::ready(Ok(())); // only local tasks, or not set up yet
        };
        let read = match self.work.time.running.get(&range) {
            Some(read) => read.clone(),
            None => {
                let epoch = self.work.epoch();
                let read = cx
                    .spawn(async move |this, cx| {
                        let result = read_range(&this, cx, provider, epoch, range, after).await;
                        let _ =
                            this.update(cx, |this, cx| this.read_ended(epoch, range, &result, cx));
                        result
                    })
                    .shared();
                self.work.time.running.insert(range, read.clone());
                read
            }
        };
        cx.spawn(async move |_, _| read.await)
    }

    fn read_ended(
        &mut self,
        epoch: u64,
        range: (Millis, Millis),
        result: &ProviderResult<()>,
        cx: &mut Context<Self>,
    ) {
        let current = epoch == self.work.epoch();
        if current {
            self.work.time.running.remove(&range);
        }
        if let Err(e) = result {
            eprintln!("quarter: could not read time: {e}");
            if current && matches!(e, ProviderError::Auth(_)) {
                self.sync_state = state_for(e);
                cx.notify();
            }
        }
    }

    /// Checks and applies a read in one step. `None`: read again.
    fn apply_time(
        &mut self,
        ticket: &Ticket,
        fetched: Option<&Fetched>,
        cx: &mut Context<Self>,
    ) -> Option<ProviderResult<()>> {
        let epoch = self.work.epoch();
        match self.work.time.verdict(ticket, epoch) {
            Verdict::Apply => {}
            Verdict::Repeat => return None,
            Verdict::Drop => {
                return Some(Err(ProviderError::Network("the provider changed meanwhile".into())));
            }
        }
        let Some(read) = fetched else { return Some(Ok(())) };
        let key = self.provider_key();
        Some(match apply(&mut self.store, key, read, now_ms()) {
            // Nothing to show, so nothing on screen moves.
            Ok(pulled) if pulled == Pulled::default() => Ok(()),
            Ok(_) => {
                self.reload_catalog();
                self.reload_sessions();
                self.pump_outbox(cx); // what is no longer in conflict or held back
                cx.notify();
                Ok(())
            }
            Err(e) => Err(ProviderError::Server(format!("could not save time: {e}"))),
        })
    }

    /// Reads the current week and, if it is another one, the week shown.
    pub(crate) fn sync_time(&mut self, cx: &mut Context<Self>) {
        let current = week_start(now_ms(), self.settings.week_starts_monday);
        let mut weeks = vec![(current, next_week(current))];
        if self.history_week() != weeks[0] {
            weeks.push(self.history_week());
        }
        cx.spawn(async move |this, cx| {
            for (from, to) in weeks {
                let Ok(read) = this.update(cx, |this, cx| this.refresh_time(from, to, cx)) else {
                    return;
                };
                let _ = read.await; // a failure is logged where it happens
            }
        })
        .detach();
    }

    pub(crate) fn refresh_shown_week(&mut self, cx: &mut Context<Self>) {
        let (from, to) = self.history_week();
        self.refresh_time(from, to, cx).detach();
    }

    /// Before the AI is asked about `day`: current tasks, then current time,
    /// both within the same [`REFRESH_TIMEOUT`]. On `Err` either may be old.
    pub(crate) fn refresh_for_ai(
        &mut self,
        scope: Scope,
        cx: &mut Context<Self>,
    ) -> Task<ProviderResult<()>> {
        let projects = self.projects_of(&self.review(scope));
        let tasks = self.refresh_tasks(&projects, cx).shared();
        let tasks_saved = tasks.clone().map(|_| ()).boxed_local();
        let time = self.refresh_time_after(scope.range(), Some(tasks_saved), cx);
        let timeout = cx.background_executor().timer(REFRESH_TIMEOUT);
        cx.spawn(async move |_, _| {
            let time = async {
                match select(time, timeout).await {
                    Either::Left((read, _)) => read,
                    Either::Right(_) => {
                        Err(ProviderError::Network("took too long to answer".into()))
                    }
                }
            };
            let (tasks, time) = join(tasks, time).await;
            tasks.and(time)
        })
    }
}

#[cfg(test)]
mod tests {
    use quarter_core::{
        Identity, MINUTE, MockProvider, RemoteProject, RemoteTask, Span, TimeEntry,
    };
    use quarter_storage::{EntryEdit, ManualEntry, NewSessions, SubmitStatus, TaskLabel};

    use super::*;

    const P: &str = "mock";
    const T: Millis = 1_764_000_000_000;
    const DAY: (Millis, Millis) = (T - 600 * MINUTE, T + 600 * MINUTE);

    fn synced(provider: &dyn Provider) -> Store {
        let mut store = Store::open_in_memory().unwrap();
        store.sync_projects(P, &provider.projects().unwrap()).unwrap();
        store.sync_my_tasks(P, &provider.my_tasks().unwrap()).unwrap();
        store
    }

    /// Half an hour at `T` plus `hour` hours, queued.
    fn add(store: &mut Store, hour: i64, note: &str) -> i64 {
        let catalog = store.load_catalog(P).unwrap();
        let t = &catalog.tasks[0];
        let label = TaskLabel { name: &t.name, project: &t.project, client: &t.client };
        let entry = ManualEntry {
            task_id: t.id,
            span: Span { start: T + hour * 60 * MINUTE, ms: 30 * MINUTE },
            note: note.into(),
            billable: None,
        };
        let new = NewSessions { auto_submit: true, ..NewSessions::drafts(P) };
        store.add_entry(&entry, Some(label), new).unwrap()
    }

    /// The outbox, as `pump_outbox` works through it. The last step.
    fn pump(store: &mut Store, provider: &dyn Provider) -> Step {
        let mut last = Step::default();
        for _ in 0..20 {
            let Some(sub) = store.next_submission(P, now_ms()).unwrap() else { return last };
            assert!(store.mark_sending(sub.session_id).unwrap());
            let outcome = attempt(store, provider, &sub);
            last = record(store, &sub, outcome, now_ms());
            if !last.go_on {
                return last;
            }
        }
        panic!("the outbox does not empty");
    }

    /// One claimed submission, as `pump_outbox` sends it.
    fn attempt(store: &mut Store, provider: &dyn Provider, sub: &Submission) -> Outcome {
        match provider.account() {
            Ok(account) => {
                note_account(store, sub, &account).unwrap();
                send_as(provider, sub, account)
            }
            Err(e) => Outcome::NoAccount(e),
        }
    }

    fn read(store: &mut Store, provider: &dyn Provider) -> ProviderResult<Pulled> {
        let linked = store.linked_times(P, DAY.0, DAY.1).unwrap();
        let read = fetch(provider, DAY.0, DAY.1, &linked)?;
        Ok(read.map_or_else(Pulled::default, |r| apply(store, P, &r, now_ms()).unwrap()))
    }

    /// The session and its entry at the provider, sent.
    fn sent(store: &mut Store, mock: &MockProvider, hour: i64, note: &str) -> (i64, String) {
        let id = add(store, hour, note);
        pump(store, mock);
        let entry = mock.logged().into_iter().find(|(_, e)| e.description == note).unwrap();
        (id, entry.0)
    }

    fn status(store: &Store, id: i64) -> SubmitStatus {
        store.session(id).unwrap().unwrap().status
    }

    fn note(store: &Store, id: i64) -> String {
        store.session(id).unwrap().unwrap().note
    }

    /// Changes the note here, to be sent straight away with `release`.
    fn edit(store: &mut Store, id: i64, note: &str, ms: Millis, release: bool) {
        let edit =
            EntryEdit { id, start: None, billable_ms: ms, note: note.into(), billable: None };
        assert_eq!(store.edit_entries(&[edit], release).unwrap(), None);
    }

    fn logged(mock: &MockProvider, remote: &str) -> TimeEntry {
        mock.logged().into_iter().find(|(id, _)| id == remote).unwrap().1
    }

    fn pulled(updated: usize, imported: usize, discarded: usize, conflicts: usize) -> Pulled {
        Pulled { updated, imported, discarded, conflicts }
    }

    /// The demo's mock can't read entries it didn't issue; its seeded
    /// conflicts stay as they are.
    #[test]
    fn a_read_leaves_the_demo_conflicts_alone() {
        let mut demo = MockProvider::new(crate::settings::MOCK_TASKS);
        demo.only_issued_readable = true;
        let mut store = Store::open_in_memory().unwrap();
        crate::demo::seed(&mut store);
        let ids = crate::demo::seed_conflicts(&mut store, now_ms()).unwrap();
        let before = ids.map(|id| store.conflict(id).unwrap().unwrap());
        let (from, to) = (0, now_ms() + 7 * 24 * 60 * MINUTE);
        let linked = store.linked_times(P, from, to).unwrap();
        assert!(linked.len() >= 3);
        let read = fetch(&demo, from, to, &linked).unwrap().unwrap();
        assert_eq!(apply(&mut store, P, &read, now_ms()).unwrap(), Pulled::default());
        assert_eq!(ids.map(|id| store.conflict(id).unwrap().unwrap()), before);
    }

    #[test]
    fn a_full_read_merges_imports_discards_and_finds_conflicts() {
        let mock = MockProvider::new(20);
        let mut store = synced(&mock);
        let (changed, changed_there) = sent(&mut store, &mock, 0, "changed");
        let (gone, gone_there) = sent(&mut store, &mock, 1, "gone");
        let (both, both_there) = sent(&mut store, &mock, 2, "both");
        assert_eq!(read(&mut store, &mock), Ok(Pulled::default()), "unchanged");

        mock.change_logged(&changed_there, |e| e.description = "from the website".into());
        mock.remove_logged(&gone_there);
        mock.change_logged(&both_there, |e| e.description = "theirs".into());
        edit(&mut store, both, "ours", 30 * MINUTE, false);
        let direct = TimeEntry { description: "direct".into(), ..logged(&mock, &changed_there) };
        mock.log_time(&TimeEntry { started_at: T + 180 * MINUTE, ..direct }).unwrap();

        assert_eq!(read(&mut store, &mock), Ok(pulled(1, 1, 1, 1)));
        assert_eq!(note(&store, changed), "from the website");
        assert_eq!(status(&store, gone), SubmitStatus::Discarded);
        assert_eq!(status(&store, both), SubmitStatus::Conflict);
        let all = store.sessions_between(DAY.0, DAY.1).unwrap();
        assert!(all.iter().any(|s| s.note == "direct" && s.status == SubmitStatus::Sent));
        assert_eq!(read(&mut store, &mock), Ok(Pulled::default()), "once only");
    }

    #[test]
    fn an_entry_moved_out_of_the_range_is_read_by_its_id() {
        let mock = MockProvider::new(20);
        let mut store = synced(&mock);
        let (id, remote) = sent(&mut store, &mock, 0, "moved");
        mock.change_logged(&remote, |e| e.started_at = DAY.1 + MINUTE);
        assert_eq!(read(&mut store, &mock), Ok(pulled(1, 0, 0, 0)));
        assert_eq!(store.session(id).unwrap().unwrap().span().start, DAY.1 + MINUTE);
    }

    #[test]
    fn another_account_leaves_sent_entries_alone() {
        let mock = MockProvider::new(20);
        let mut store = synced(&mock);
        let (id, _) = sent(&mut store, &mock, 0, "theirs");
        let other = MockProvider::new(20);
        assert_eq!(read(&mut store, &other), Ok(Pulled::default()));
        assert_eq!(status(&store, id), SubmitStatus::Sent);
        // Nor is it changed or deleted through this one.
        edit(&mut store, id, "new", 30 * MINUTE, true);
        assert!(pump(&mut store, &other).go_on);
        assert_eq!(status(&store, id), SubmitStatus::UpdateFailed);
        store.discard(&[id], true).unwrap();
        pump(&mut store, &other);
        assert_eq!(status(&store, id), SubmitStatus::DeleteFailed);
        assert_eq!(mock.logged().len(), 1);
    }

    #[test]
    fn a_refused_retry_still_remembers_the_update_that_may_have_landed() {
        let mut mock = MockProvider::new(20);
        let mut store = synced(&mock);
        let (id, remote) = sent(&mut store, &mock, 0, "old");
        edit(&mut store, id, "new", 30 * MINUTE, true);
        // It landed, but no answer came.
        store.mark_sending(id).unwrap();
        mock.change_logged(&remote, |e| e.description = "new".into());
        store.mark_retry(id, "cut off", 0, true).unwrap();
        // Another account is connected for the retry.
        let other = MockProvider::new(20);
        pump(&mut store, &other);
        assert_eq!(status(&store, id), SubmitStatus::UpdateFailed);
        // Back again, and reverted here.
        mock.offline = false;
        edit(&mut store, id, "old", 30 * MINUTE, false);
        assert_eq!(read(&mut store, &mock), Ok(pulled(0, 0, 0, 1)));
        assert_eq!(note(&store, id), "old");
    }

    #[test]
    fn a_change_made_since_the_last_read_is_merged_before_sending() {
        let mock = MockProvider::new(20);
        let mut store = synced(&mock);
        let (id, remote) = sent(&mut store, &mock, 0, "notes");
        edit(&mut store, id, "notes", 45 * MINUTE, true);
        mock.change_logged(&remote, |e| e.description = "from the website".into());
        assert!(pump(&mut store, &mock).go_on);
        let there = logged(&mock, &remote);
        assert_eq!((there.minutes, there.description.as_str()), (45, "from the website"));
        assert_eq!(note(&store, id), "from the website");
        assert_eq!(status(&store, id), SubmitStatus::Sent);
    }

    #[test]
    fn a_conflict_found_before_sending_sends_nothing_and_the_rest_goes_on() {
        let mock = MockProvider::new(20);
        let mut store = synced(&mock);
        let (id, remote) = sent(&mut store, &mock, 0, "notes");
        edit(&mut store, id, "ours", 30 * MINUTE, true);
        mock.change_logged(&remote, |e| e.description = "theirs".into());
        let next = add(&mut store, 1, "next");
        pump(&mut store, &mock);
        assert_eq!(logged(&mock, &remote).description, "theirs");
        assert_eq!(status(&store, id), SubmitStatus::Conflict);
        assert_eq!(status(&store, next), SubmitStatus::Sent);
    }

    #[test]
    fn a_deletion_is_checked_first() {
        let mock = MockProvider::new(20);
        let mut store = synced(&mock);
        let (changed, changed_there) = sent(&mut store, &mock, 0, "changed");
        let (gone, gone_there) = sent(&mut store, &mock, 1, "gone");
        mock.change_logged(&changed_there, |e| e.minutes = 90);
        mock.remove_logged(&gone_there);
        store.discard(&[changed, gone], true).unwrap();
        pump(&mut store, &mock);
        assert_eq!(logged(&mock, &changed_there).minutes, 90, "not deleted");
        assert_eq!(status(&store, changed), SubmitStatus::Conflict);
        assert_eq!(status(&store, gone), SubmitStatus::Discarded);
    }

    #[test]
    fn offline_nothing_is_taken_for_sent() {
        let mut mock = MockProvider::new(20);
        let mut store = synced(&mock);
        let (id, _) = sent(&mut store, &mock, 0, "sent");
        edit(&mut store, id, "new", 30 * MINUTE, true);
        mock.offline = true;
        assert!(read(&mut store, &mock).is_err());

        let step = pump(&mut store, &mock);
        assert_eq!((step.go_on, step.wait), (false, Some(SUBMIT_RETRY)));
        assert!(matches!(step.error, Some(ProviderError::Network(_))));
        let later = now_ms() + 2 * SUBMIT_RETRY;
        let sub = store.next_submission(P, later).unwrap().unwrap();
        assert!(matches!(sub.action, SubmitAction::Update(_)) && !sub.unsure);

        // Without the account nothing is logged, so it is not uncertain.
        let new = add(&mut store, 1, "unsent");
        pump(&mut store, &mock);
        assert_eq!(status(&store, new), SubmitStatus::Queued);
    }

    #[test]
    fn a_log_that_may_have_landed_stays_uncertain_offline() {
        let mut mock = MockProvider::new(20);
        let mut store = synced(&mock);
        let id = add(&mut store, 0, "maybe");
        store.mark_sending(id).unwrap(); // and the app quit
        mock.offline = true;
        pump(&mut store, &mock);
        assert_eq!(status(&store, id), SubmitStatus::Sending);
    }

    /// The mock, but reading entries back fails with `error`; with `list`
    /// only reading one by its id does.
    struct Unreadable {
        mock: MockProvider,
        error: ProviderError,
        list: bool,
        /// Who is signed in can't be said.
        no_account: bool,
    }

    impl Unreadable {
        fn new(error: ProviderError) -> Self {
            Self { mock: MockProvider::new(20), error, list: false, no_account: false }
        }
    }

    impl Provider for Unreadable {
        fn key(&self) -> &'static str {
            P
        }
        fn label(&self) -> String {
            self.mock.label()
        }
        fn identity(&self) -> ProviderResult<Identity> {
            self.mock.identity()
        }
        fn projects(&self) -> ProviderResult<Vec<RemoteProject>> {
            self.mock.projects()
        }
        fn my_tasks(&self) -> ProviderResult<Vec<RemoteTask>> {
            self.mock.my_tasks()
        }
        fn project_tasks(&self, id: &str) -> ProviderResult<Vec<RemoteTask>> {
            self.mock.project_tasks(id)
        }
        fn create_task(&self, project: &str, name: &str) -> ProviderResult<RemoteTask> {
            self.mock.create_task(project, name)
        }
        fn log_time(&self, entry: &TimeEntry) -> ProviderResult<String> {
            self.mock.log_time(entry)
        }
        fn find_logged_time(&self, entry: &TimeEntry) -> ProviderResult<Option<String>> {
            self.mock.find_logged_time(entry)
        }
        fn update_time(&self, id: &str, entry: &TimeEntry) -> ProviderResult<()> {
            self.mock.update_time(id, entry)
        }
        fn delete_time(&self, id: &str) -> ProviderResult<()> {
            self.mock.delete_time(id)
        }
        fn account(&self) -> ProviderResult<String> {
            if self.no_account { Err(self.error.clone()) } else { self.mock.account() }
        }
        fn time_entries(&self, _: Millis, _: Millis) -> ProviderResult<Vec<RemoteTime>> {
            if self.list { Ok(Vec::new()) } else { Err(self.error.clone()) }
        }
        fn time_entry(&self, _id: &str) -> ProviderResult<Option<RemoteTime>> {
            Err(self.error.clone())
        }
    }

    #[test]
    fn a_provider_that_cannot_read_works_as_before() {
        let provider = Unreadable::new(ProviderError::unsupported("Reading time entries"));
        let mut store = synced(&provider);
        let id = add(&mut store, 0, "old");
        pump(&mut store, &provider);
        assert_eq!(read(&mut store, &provider), Ok(Pulled::default()));
        edit(&mut store, id, "new", 30 * MINUTE, true);
        pump(&mut store, &provider);
        assert_eq!(status(&store, id), SubmitStatus::Sent);
        assert_eq!(provider.mock.logged()[0].1.description, "new");
    }

    #[test]
    fn an_entry_that_may_not_be_read_is_neither_changed_nor_gone() {
        let mut provider = Unreadable::new(ProviderError::Rejected("HTTP 403".into()));
        let mut store = synced(&provider);
        let id = add(&mut store, 0, "old");
        pump(&mut store, &provider);
        assert!(read(&mut store, &provider).is_err(), "a refused list is a failure");

        provider.list = true;
        assert_eq!(read(&mut store, &provider), Ok(Pulled::default()));
        assert_eq!(status(&store, id), SubmitStatus::Sent);

        edit(&mut store, id, "new", 30 * MINUTE, true);
        let newer = add(&mut store, 1, "newer");
        let sub = store.next_submission(P, now_ms()).unwrap().unwrap();
        assert_eq!(sub.session_id, id, "the older one first");
        store.mark_sending(id).unwrap();
        let outcome = attempt(&mut store, &provider, &sub);
        let step = record(&mut store, &sub, outcome, now_ms());
        assert_eq!((step.go_on, step.wait), (true, Some(SUBMIT_RETRY)));
        pump(&mut store, &provider);
        assert_eq!(status(&store, id), SubmitStatus::Resync);
        assert_eq!(status(&store, newer), SubmitStatus::Sent);
        assert_eq!(provider.mock.logged()[0].1.description, "old", "not sent unchecked");
    }

    #[test]
    fn a_read_that_fails_part_way_gives_nothing() {
        let mut provider = Unreadable::new(ProviderError::Network("cut off".into()));
        let mut store = synced(&provider);
        add(&mut store, 0, "old");
        pump(&mut store, &provider);
        provider.list = true;
        assert_eq!(read(&mut store, &provider), Err(ProviderError::Network("cut off".into())));
    }

    #[test]
    fn a_read_overlapping_a_send_is_not_applied() {
        let mut reads = Reads::default();
        let ticket = reads.start(1);
        assert_eq!(reads.verdict(&ticket, 1), Verdict::Apply);

        let ticket = reads.start(1);
        reads.writes.claimed();
        assert_eq!(reads.verdict(&ticket, 1), Verdict::Repeat, "in flight");
        reads.writes.finished();
        assert_eq!(reads.verdict(&ticket, 1), Verdict::Repeat, "sent since it began");

        // Begun while one was in flight.
        reads.writes.claimed();
        let ticket = reads.start(1);
        assert_eq!(reads.verdict(&ticket, 1), Verdict::Repeat);
        reads.writes.finished();
        assert_eq!(reads.verdict(&ticket, 1), Verdict::Repeat);
    }

    #[test]
    fn newer_reads_win_and_an_old_providers_are_dropped() {
        let mut reads = Reads::default();
        let (slow, quick) = (reads.start(1), reads.start(1));
        assert_eq!(reads.verdict(&quick, 1), Verdict::Apply);
        assert_eq!(reads.verdict(&slow, 1), Verdict::Repeat);
        let ticket = reads.start(1);
        assert_eq!(reads.verdict(&ticket, 2), Verdict::Drop);
    }

    #[test]
    fn a_read_waits_out_sends_and_is_repeated_three_times() {
        let mut reads = Reads::default();
        reads.writes.claimed();
        // Waiting uses up no attempt, however long the outbox takes.
        for _ in 0..10 {
            assert!(matches!(reads.next(0, 1), Next::Wait(_)));
        }
        reads.writes.finished();
        for fetched in 0..4 {
            assert!(matches!(reads.next(fetched, 1), Next::Read(_)), "{fetched}");
        }
        assert!(matches!(reads.next(4, 1), Next::GiveUp));
        reads.writes.claimed();
        assert!(matches!(reads.next(4, 1), Next::GiveUp), "not waited for");
    }

    #[test]
    fn the_demo_can_still_delete_what_it_seeded() {
        let mut demo = MockProvider::new(crate::settings::MOCK_TASKS);
        demo.only_issued_readable = true;
        let mut store = Store::open_in_memory().unwrap();
        crate::demo::seed(&mut store);
        let all = store.sessions_between(0, Millis::MAX / 2).unwrap();
        let mut seeded = all.iter().filter(|s| s.status == SubmitStatus::Sent).map(|s| s.id);
        let (edited, deleted) = (seeded.next().unwrap(), seeded.next().unwrap());
        store.discard(&[deleted], true).unwrap();
        assert!(pump(&mut store, &demo).go_on);
        assert_eq!(status(&store, deleted), SubmitStatus::Discarded);
        // The mock never had it, so an edit is rejected as before, not refused.
        let ms = store.session(edited).unwrap().unwrap().billable_ms + 15 * MINUTE;
        edit(&mut store, edited, "new", ms, true);
        pump(&mut store, &demo);
        let error = store.session(edited).unwrap().unwrap().error.unwrap();
        assert!(error.starts_with("no time entry"), "{error}");
        // And reading skips them.
        let linked = store.linked_times(P, 0, Millis::MAX / 2).unwrap();
        let read = fetch(&demo, 0, Millis::MAX / 2, &linked).unwrap().unwrap();
        assert!(read.gone.is_empty());
    }

    #[test]
    fn a_waiting_read_is_told_when_the_send_ends() {
        let mut writes = Writes::default();
        assert!(writes.idle().is_none());
        writes.claimed();
        let mut idle = writes.idle().unwrap();
        assert_eq!(idle.try_recv(), Ok(None));
        writes.finished();
        assert_eq!(idle.try_recv(), Ok(Some(())));
    }

    #[test]
    fn a_refused_account_stops_the_outbox() {
        let mut provider = Unreadable::new(ProviderError::Rejected("HTTP 403".into()));
        let mut store = synced(&provider);
        let first = add(&mut store, 0, "first");
        let second = add(&mut store, 1, "second");
        provider.no_account = true;
        assert!(!pump(&mut store, &provider).go_on);
        assert_eq!(status(&store, first), SubmitStatus::Queued);
        assert_eq!(store.session(second).unwrap().unwrap().error, None, "not tried");
    }

    /// A log that landed with no answer: cut off by quitting, or timed out.
    fn lost_log(store: &mut Store, mock: &MockProvider, timed_out: bool) -> i64 {
        let id = add(store, 0, "maybe");
        let sub = store.next_submission(P, now_ms()).unwrap().unwrap();
        assert!(store.mark_sending(id).unwrap());
        note_account(store, &sub, &mock.account().unwrap()).unwrap();
        mock.log_time(&sub.entry).unwrap();
        if timed_out {
            store.mark_retry(id, "timeout", 0, true).unwrap();
        }
        id
    }

    #[test]
    fn a_log_that_may_have_landed_waits_for_its_account() {
        for timed_out in [false, true] {
            let mock = MockProvider::new(20);
            let mut store = synced(&mock);
            let id = lost_log(&mut store, &mock, timed_out);
            let other = MockProvider::new(20);
            let next = add(&mut store, 1, "next");
            pump(&mut store, &other);
            assert_eq!(other.logged().len(), 1, "only the next one");
            assert_eq!(status(&store, next), SubmitStatus::Sent);
            assert_eq!(status(&store, id), SubmitStatus::Sending);
            let why = store.session(id).unwrap().unwrap().error.unwrap();
            assert!(why.contains("another account"), "{why}");

            store.retry_at_once(id).unwrap();
            pump(&mut store, &mock);
            assert_eq!(status(&store, id), SubmitStatus::Sent);
            assert_eq!(mock.logged().len(), 1, "found, not logged again");
        }
    }

    #[test]
    fn a_log_that_never_landed_goes_to_the_account_now_connected() {
        let mock = MockProvider::new(20);
        let mut store = synced(&mock);
        let id = add(&mut store, 0, "not yet");
        let sub = store.next_submission(P, now_ms()).unwrap().unwrap();
        store.mark_sending(id).unwrap();
        note_account(&mut store, &sub, &mock.account().unwrap()).unwrap();
        store.mark_retry(id, "refused", 0, false).unwrap();

        // Cut off in the next one: that is the account it may be in.
        let other = MockProvider::new(20);
        let sub = store.next_submission(P, now_ms()).unwrap().unwrap();
        store.mark_sending(id).unwrap();
        note_account(&mut store, &sub, &other.account().unwrap()).unwrap();
        pump(&mut store, &other);
        assert_eq!(status(&store, id), SubmitStatus::Sent);
        assert_eq!(other.logged().len(), 1);
    }

    #[test]
    fn an_uncertain_log_from_before_accounts_were_kept_goes_on() {
        let mock = MockProvider::new(20);
        let mut store = synced(&mock);
        let id = add(&mut store, 0, "old row");
        store.mark_sending(id).unwrap();
        pump(&mut store, &mock);
        assert_eq!(status(&store, id), SubmitStatus::Sent);
    }

    #[test]
    fn a_late_answer_for_the_provider_before_backs_nothing_off() {
        let mock = MockProvider::new(20);
        let mut store = synced(&mock);
        let id = add(&mut store, 0, "late");
        let sub = store.next_submission(P, now_ms()).unwrap().unwrap();
        store.mark_sending(id).unwrap();
        let outcome = Outcome::Failed(ProviderError::Auth("401".into()));
        let step = record_stale(&mut store, &sub, outcome, now_ms());
        assert_eq!((step.go_on, step.wait, step.error), (false, None, None));
        assert_eq!(store.next_submission(P, now_ms()).unwrap().unwrap().session_id, id);
    }
    /// The production read/send/record functions, with both choices of each
    /// conflict kind. The running timer must survive every step unchanged.
    #[test]
    fn resolving_each_kind_each_way_converges_without_touching_the_timer() {
        use quarter_core::{Tracker, TrackerConfig};
        use quarter_storage::{ConflictKind, Keep};
        for kind in 0..3 {
            for keep in [Keep::Quarter, Keep::Provider] {
                let mock = MockProvider::new(20);
                let mut store = synced(&mock);
                let (id, remote) = sent(&mut store, &mock, 0, "base");
                let task = store.session(id).unwrap().unwrap().task_id;
                let mut timer = Tracker::new(TrackerConfig::default(), store.load_state().unwrap());
                store
                    .apply(
                        &timer.start(task, T + MINUTE).unwrap(),
                        |_| None,
                        NewSessions::drafts(P),
                    )
                    .unwrap();
                let running = store.load_state().unwrap();
                match kind {
                    0 => {
                        edit(&mut store, id, "ours", 30 * MINUTE, false);
                        mock.change_logged(&remote, |e| e.description = "theirs".into());
                    }
                    1 => {
                        edit(&mut store, id, "ours", 30 * MINUTE, false);
                        mock.remove_logged(&remote);
                    }
                    _ => {
                        store.discard(&[id], false).unwrap();
                        mock.change_logged(&remote, |e| e.description = "theirs".into());
                    }
                }
                assert_eq!(read(&mut store, &mock).unwrap().conflicts, 1);
                assert_eq!(store.load_state().unwrap(), running);
                let shown = store.conflict(id).unwrap().unwrap();
                assert!(matches!(
                    (&shown.kind, kind),
                    (ConflictKind::Fields(_), 0)
                        | (ConflictKind::GoneThere, 1)
                        | (ConflictKind::GoneHere, 2)
                ));
                assert!(store.resolve_conflict(&shown, keep, true, now_ms()).unwrap());
                pump(&mut store, &mock);
                assert_eq!(store.load_state().unwrap(), running);
                assert_eq!(read(&mut store, &mock).unwrap(), Pulled::default());
                assert_eq!(store.load_state().unwrap(), running);
                let row = store.session(id).unwrap().unwrap();
                if let Some(remote) = &row.remote_id {
                    let there = logged(&mock, remote);
                    assert_eq!(there.description, row.note);
                    assert_eq!(there.minutes, row.billable_ms / MINUTE);
                    assert_eq!(there.started_at, row.submit_start);
                    assert_eq!(there.billable, row.billable);
                    assert_eq!(row.status, SubmitStatus::Sent);
                    assert_eq!(mock.logged().len(), 1);
                } else {
                    assert_eq!(row.status, SubmitStatus::Discarded);
                    assert!(mock.logged().is_empty());
                }
            }
        }
    }

    #[test]
    fn a_discarded_uncertain_log_is_found_once_when_restored() {
        let mock = MockProvider::new(20);
        let mut store = synced(&mock);
        let id = lost_log(&mut store, &mock, true);
        let other = MockProvider::new(20);
        pump(&mut store, &other);
        assert_eq!(store.discard(&[id], false).unwrap(), 1);
        assert_eq!(status(&store, id), SubmitStatus::Discarded);
        assert_eq!(store.restore(&[id], false).unwrap(), 1);
        assert_eq!(status(&store, id), SubmitStatus::Sending);
        pump(&mut store, &mock);
        assert_eq!(status(&store, id), SubmitStatus::Sent);
        assert_eq!(mock.logged().len(), 1);
    }
}
