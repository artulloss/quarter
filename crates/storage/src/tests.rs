use super::*;
use quarter_core::{HOUR, MINUTE, Tracker, TrackerConfig};

const T0: Millis = 1_764_000_000_000;
const DRAFTS: NewSessions<'static> = NewSessions::drafts("mock");
const AUTO: NewSessions<'static> = NewSessions { auto_submit: true, ..NewSessions::drafts("mock") };

fn label(id: TaskId) -> Option<TaskLabel<'static>> {
    Some(match id.0 {
        1 => TaskLabel { name: "Design hero", project: "Website", client: "Acme" },
        2 => TaskLabel { name: "Fix login", project: "Mobile", client: "Globex" },
        _ => return None,
    })
}

fn temp_db(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("quarter-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir.join("quarter.db")
}

fn rp(id: &str, name: &str, client: &str) -> RemoteProject {
    RemoteProject { id: id.into(), name: name.into(), client: client.into() }
}

fn rt(id: &str, project: &str, name: &str, mine: bool) -> RemoteTask {
    RemoteTask {
        id: id.into(),
        project_id: project.into(),
        name: name.into(),
        mine,
        billable: None,
    }
}

/// Everything about an entry but its start; `false` if it was refused.
fn edit_entry(
    store: &mut Store,
    id: i64,
    billable_ms: Millis,
    note: &str,
    billable: Option<bool>,
    release: bool,
) -> bool {
    let edit = EntryEdit { id, start: None, billable_ms, note: note.into(), billable };
    store.edit_entries(&[edit], release).unwrap().is_none()
}

/// Store with projects p1 "Website" (t1 mine, t2 not) and p2 "Empty" (no
/// tasks). Returns the store, t1's local id and p1's local id.
fn seeded() -> (Store, TaskId, ProjectId) {
    let mut store = Store::open_in_memory().unwrap();
    store
        .sync_projects("mock", &[rp("p1", "Website", "Acme"), rp("p2", "Empty", "Globex")])
        .unwrap();
    store.sync_my_tasks("mock", &[rt("t1", "p1", "Design hero", true)]).unwrap();
    store
        .sync_project_tasks(
            "mock",
            "p1",
            &[rt("t1", "p1", "Design hero", true), rt("t2", "p1", "Copy", false)],
            T0,
        )
        .unwrap();
    let cat = store.load_catalog("mock").unwrap();
    let t1 = cat.tasks.iter().find(|t| t.name == "Design hero").unwrap().id;
    let p1 = cat.projects.iter().find(|p| p.name == "Website").unwrap().id;
    (store, t1, p1)
}

fn record(store: &mut Store, task: TaskId, minutes: i64, new: NewSessions<'_>) -> i64 {
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(task, T0).unwrap(), label, new).unwrap();
    store.apply(&t.stop(T0 + minutes * MINUTE).unwrap(), label, new).unwrap().unwrap()
}

// ---- The timer's task, dropped by a sync -----------------------------------------

/// Everything a sync can do to drop `p1` and its task "Design hero".
fn drop_website(store: &mut Store) {
    store.sync_my_tasks("mock", &[]).unwrap();
    store.sync_project_tasks("mock", "p1", &[rt("t2", "p1", "Copy", false)], T0).unwrap();
    store.sync_projects("mock", &[rp("p2", "Empty", "Globex")]).unwrap();
}

#[test]
fn a_sync_keeps_the_running_task_until_the_timer_moves_on() {
    let (mut store, t1, p1) = seeded();
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(t1, T0).unwrap(), |_| None, DRAFTS).unwrap();
    let state = store.load_state().unwrap();
    drop_website(&mut store);

    let cat = store.load_catalog("mock").unwrap();
    let task = cat.task(t1).unwrap();
    assert_eq!(
        (task.name.as_str(), task.project.as_str(), task.client.as_str()),
        ("Design hero", "Website", "Acme")
    );
    assert_eq!(cat.project(p1).unwrap().name, "Website");
    // Nothing else from the dropped project comes back with it.
    assert_eq!(cat.tasks.len(), 1);
    assert_eq!(store.load_state().unwrap(), state);

    store.apply(&t.stop(T0 + HOUR).unwrap(), |_| None, DRAFTS).unwrap();
    let row = &store.recent_sessions(1).unwrap()[0];
    assert_eq!(
        (row.task_name.as_str(), row.project.as_str(), row.client.as_str()),
        ("Design hero", "Website", "Acme")
    );
    let cat = store.load_catalog("mock").unwrap();
    assert!(cat.task(t1).is_none());
    assert!(cat.project(p1).is_none());
}

#[test]
fn a_sync_keeps_the_suspended_task() {
    let (mut store, t1, p1) = seeded();
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(t1, T0).unwrap(), |_| None, DRAFTS).unwrap();
    store.apply(&t.suspend(T0 + HOUR).unwrap(), |_| None, DRAFTS).unwrap();
    drop_website(&mut store);

    let cat = store.load_catalog("mock").unwrap();
    assert_eq!(cat.task(t1).unwrap().name, "Design hero");
    assert_eq!(cat.project(p1).unwrap().name, "Website");

    store.apply(&t.stop(T0 + 2 * HOUR).unwrap(), |_| None, DRAFTS).unwrap();
    let cat = store.load_catalog("mock").unwrap();
    assert!(cat.task(t1).is_none());
    assert!(cat.project(p1).is_none());
}

#[test]
fn only_a_task_without_a_row_is_unknown() {
    let (mut store, t1, _) = seeded();
    store.deactivate_task(t1).unwrap();
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(TaskId(999), T0 + HOUR).unwrap(), |_| None, DRAFTS).unwrap();
    store.apply(&t.stop(T0 + 2 * HOUR).unwrap(), |_| None, DRAFTS).unwrap();

    let rows = store.recent_sessions(2).unwrap();
    assert_eq!(rows[0].task_name, format!("Unknown task {}", TaskId(999)));
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(t1, T0 + 3 * HOUR).unwrap(), |_| None, DRAFTS).unwrap();
    store.apply(&t.stop(T0 + 4 * HOUR).unwrap(), |_| None, DRAFTS).unwrap();
    let row = &store.recent_sessions(1).unwrap()[0];
    assert_eq!((row.task_name.as_str(), row.project.as_str()), ("Design hero", "Website"));
}

// ---- Timer persistence (unchanged behaviour) -----------------------------------

#[test]
fn start_stop_switch_persist_sessions() {
    let mut store = Store::open_in_memory().unwrap();
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(TaskId(1), T0).unwrap(), label, DRAFTS).unwrap();
    store.apply(&t.start(TaskId(2), T0 + HOUR).unwrap(), label, DRAFTS).unwrap();
    store.apply(&t.stop(T0 + HOUR + 20 * MINUTE).unwrap(), label, DRAFTS).unwrap();

    let rows = store.recent_sessions(10).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].task_name, "Fix login");
    assert_eq!((rows[0].actual_ms, rows[0].rounded_ms), (20 * MINUTE, 15 * MINUTE));
    assert_eq!(rows[0].billable_ms, 15 * MINUTE);
    assert_eq!(rows[0].end_reason, Some(EndReason::Stopped));
    assert_eq!(rows[0].status, SubmitStatus::Draft);
    assert_eq!(rows[1].task_name, "Design hero");
    assert_eq!(rows[1].end_reason, Some(EndReason::Switched));
    assert_eq!(store.load_state().unwrap(), TimerState::Idle);
}

#[test]
fn active_timer_survives_reopen() {
    let path = temp_db("recover");
    {
        let mut store = Store::open(&path).unwrap();
        let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
        store.apply(&t.start(TaskId(1), T0).unwrap(), label, DRAFTS).unwrap();
    } // dropped without stopping: simulates quit/crash
    let mut store = Store::open(&path).unwrap();
    let state = store.load_state().unwrap();
    assert_eq!(state, TimerState::Running(ActiveTimer { task_id: TaskId(1), started_at: T0 }));

    let mut t = Tracker::new(TrackerConfig::default(), state);
    store.apply(&t.stop(T0 + 2 * HOUR).unwrap(), label, DRAFTS).unwrap();
    assert_eq!(store.recent_sessions(1).unwrap()[0].actual_ms, 2 * HOUR);
    drop(store);
    assert_eq!(Store::open(&path).unwrap().load_state().unwrap(), TimerState::Idle);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn suspended_state_round_trips() {
    let mut store = Store::open_in_memory().unwrap();
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(TaskId(1), T0).unwrap(), label, DRAFTS).unwrap();
    store.apply(&t.suspend(T0 + HOUR).unwrap(), label, DRAFTS).unwrap();
    assert_eq!(
        store.load_state().unwrap(),
        TimerState::Suspended { task_id: TaskId(1), since: T0 + HOUR }
    );
    assert_eq!(store.recent_sessions(5).unwrap()[0].end_reason, Some(EndReason::SystemSleep));
    store.apply(&t.resume(T0 + 2 * HOUR).unwrap(), label, DRAFTS).unwrap();
    assert!(matches!(store.load_state().unwrap(), TimerState::Running(_)));
}

#[test]
fn discarded_sessions_are_not_written() {
    let mut store = Store::open_in_memory().unwrap();
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(TaskId(1), T0).unwrap(), label, DRAFTS).unwrap();
    store.apply(&t.start(TaskId(2), T0 + 1).unwrap(), label, DRAFTS).unwrap();
    store.apply(&t.stop(T0 + 2).unwrap(), label, DRAFTS).unwrap();
    assert_eq!(store.session_count().unwrap(), 0);
}

#[test]
fn failed_transition_rolls_back_entirely() {
    let mut store = Store::open_in_memory().unwrap();
    let running = TimerState::Running(ActiveTimer { task_id: TaskId(1), started_at: T0 });
    store.apply(&TimerChange { closed: None, state: running }, label, DRAFTS).unwrap();

    let bogus = Session {
        task_id: TaskId(1),
        started_at: T0,
        ended_at: T0,
        actual_ms: 0,
        rounded_ms: 0,
        end_reason: EndReason::Stopped,
    };
    let change =
        TimerChange { closed: Some(ClosedSession::Recorded(bogus)), state: TimerState::Idle };
    assert!(store.apply(&change, label, DRAFTS).is_err());
    assert_eq!(store.session_count().unwrap(), 0);
    assert_eq!(store.load_state().unwrap(), running);
}

#[test]
fn schema_allows_only_one_active_timer_row() {
    let store = Store::open_in_memory().unwrap();
    let sql = "INSERT INTO active_timer (id, task_id, state, since) VALUES (2, 1, 'running', 0)";
    assert!(store.conn.execute(sql, []).is_err());
}

#[test]
fn unknown_task_gets_fallback_label() {
    let mut store = Store::open_in_memory().unwrap();
    record(&mut store, TaskId(99), 60, DRAFTS);
    assert_eq!(store.recent_sessions(1).unwrap()[0].task_name, "Unknown task T-0099");
}

// ---- Migration ------------------------------------------------------------------

#[test]
fn v1_database_is_migrated_without_losing_sessions() {
    let path = temp_db("migrate");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute(
            "INSERT INTO sessions (task_id, task_name, project, client, started_at, ended_at,
                                   actual_ms, rounded_ms, end_reason)
             VALUES (7, 'Old task', 'Old project', 'Old client', ?1, ?2, ?3, ?4, 'stopped')",
            params![T0, T0 + HOUR, HOUR, HOUR],
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
    }
    let store = Store::open(&path).unwrap();
    let rows = store.recent_sessions(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].task_name, "Old task");
    assert_eq!((rows[0].provider.as_str(), rows[0].status), ("mock", SubmitStatus::Draft));
    assert_eq!(rows[0].billable_ms, HOUR);
    drop(store);
    // Re-opening an already-migrated database is a no-op.
    assert_eq!(Store::open(&path).unwrap().session_count().unwrap(), 1);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

// ---- Catalog ----------------------------------------------------------------------

#[test]
fn catalog_includes_projects_without_tasks() {
    let (store, _, _) = seeded();
    let cat = store.load_catalog("mock").unwrap();
    assert_eq!(
        cat.projects.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["Website", "Empty"]
    );
    assert_eq!(cat.tasks.len(), 2);
    let empty = cat.projects.iter().find(|p| p.name == "Empty").unwrap();
    assert!(cat.task_indices_in(empty.id).is_empty());
    // Mine first when nothing has been tracked yet.
    assert_eq!(cat.tasks[0].name, "Design hero");
    assert!(cat.tasks[0].mine && !cat.tasks[1].mine);
    assert!(store.load_catalog("teamwork").unwrap().projects.is_empty(), "providers are isolated");
}

#[test]
fn resync_keeps_local_ids_and_hides_removed_items() {
    let (mut store, t1, _) = seeded();
    store.sync_projects("mock", &[rp("p1", "Website v2", "Acme")]).unwrap();
    store
        .sync_project_tasks("mock", "p1", &[rt("t1", "p1", "Design hero!", true)], T0 + 1)
        .unwrap();
    let cat = store.load_catalog("mock").unwrap();
    assert_eq!(cat.projects.len(), 1, "p2 hidden");
    assert_eq!(cat.tasks.len(), 1, "t2 hidden");
    let task = cat.task(t1).expect("same local id after resync");
    assert_eq!((task.name.as_str(), task.project.as_str()), ("Design hero!", "Website v2"));
}

#[test]
fn unassigned_task_disappears_only_if_project_was_never_browsed() {
    let mut store = Store::open_in_memory().unwrap();
    store.sync_projects("mock", &[rp("p1", "A", ""), rp("p2", "B", "")]).unwrap();
    store
        .sync_my_tasks(
            "mock",
            &[rt("a", "p1", "In browsed", true), rt("b", "p2", "In unbrowsed", true)],
        )
        .unwrap();
    store.sync_project_tasks("mock", "p1", &[rt("a", "p1", "In browsed", true)], T0).unwrap();
    store.sync_my_tasks("mock", &[]).unwrap();
    let cat = store.load_catalog("mock").unwrap();
    assert_eq!(
        cat.tasks.iter().map(|t| (t.name.as_str(), t.mine)).collect::<Vec<_>>(),
        [("In browsed", false)]
    );
}

#[test]
fn recently_tracked_tasks_come_first() {
    let (mut store, _, _) = seeded();
    let cat = store.load_catalog("mock").unwrap();
    let copy = cat.tasks.iter().find(|t| t.name == "Copy").unwrap().id;
    record(&mut store, copy, 30, DRAFTS);
    assert_eq!(store.load_catalog("mock").unwrap().tasks[0].name, "Copy");
}

#[test]
fn local_task_is_pending_until_resolved() {
    let (mut store, _, p1) = seeded();
    let id = store.create_local_task("mock", p1, "  Brand new  ").unwrap();
    let cat = store.load_catalog("mock").unwrap();
    assert!(cat.task(id).unwrap().pending);
    assert_eq!(cat.task(id).unwrap().name, "Brand new");
    assert_eq!(
        store.pending_tasks("mock").unwrap(),
        [PendingTask { task_id: id, project_remote_id: "p1".into(), name: "Brand new".into() }]
    );

    store.resolve_task(id, &rt("t9", "p1", "Brand new", true)).unwrap();
    assert!(!store.load_catalog("mock").unwrap().task(id).unwrap().pending);
    assert!(store.pending_tasks("mock").unwrap().is_empty());
}

#[test]
fn resolve_merges_a_duplicate_brought_in_by_sync() {
    let (mut store, _, p1) = seeded();
    let local = store.create_local_task("mock", p1, "New").unwrap();
    // The timer runs on the local id while a project sync already fetched
    // the newly created task as a separate row.
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(local, T0).unwrap(), label, DRAFTS).unwrap();
    store
        .sync_project_tasks(
            "mock",
            "p1",
            &[rt("t1", "p1", "Design hero", true), rt("t9", "p1", "New", true)],
            T0,
        )
        .unwrap();
    assert_eq!(
        store.load_catalog("mock").unwrap().tasks.iter().filter(|t| t.name == "New").count(),
        2
    );

    store.resolve_task(local, &rt("t9", "p1", "New", true)).unwrap();
    let cat = store.load_catalog("mock").unwrap();
    assert_eq!(cat.tasks.iter().filter(|t| t.name == "New").count(), 1);
    assert!(cat.task(local).is_some(), "the timer's id survives");
    assert_eq!(store.load_state().unwrap().task_id(), Some(local));
}

#[test]
fn failed_task_creation_stops_retrying() {
    let (mut store, _, p1) = seeded();
    let id = store.create_local_task("mock", p1, "Nope").unwrap();
    store.task_create_failed(id, "permission denied").unwrap();
    assert!(store.pending_tasks("mock").unwrap().is_empty());
    assert!(store.load_catalog("mock").unwrap().task(id).is_some(), "still trackable locally");
}

// ---- Review & submission ---------------------------------------------------------

#[test]
fn edits_keep_actual_and_automatic_rounding() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 52, DRAFTS);
    assert!(store.edit_session(id, HOUR, " client call ", true).unwrap());
    let s = &store.recent_sessions(1).unwrap()[0];
    assert_eq!((s.actual_ms, s.rounded_ms, s.billable_ms), (52 * MINUTE, 45 * MINUTE, HOUR));
    assert!(s.edited);
    assert_eq!(s.note, "client call");
    // Setting it back to the automatic value clears the override.
    assert!(store.edit_session(id, 45 * MINUTE, "", true).unwrap());
    assert!(!store.recent_sessions(1).unwrap()[0].edited);
}

#[test]
fn auto_submit_queues_and_zero_time_stays_draft() {
    let (mut store, t1, _) = seeded();
    record(&mut store, t1, 30, AUTO);
    assert_eq!(store.recent_sessions(1).unwrap()[0].status, SubmitStatus::Queued);
    let zero = record(&mut store, t1, 5, AUTO); // rounds to 0m
    assert_eq!(store.recent_sessions(1).unwrap()[0].status, SubmitStatus::Draft);
    assert_eq!(store.queue(&[zero]).unwrap(), 0, "0m cannot be queued");
}

#[test]
fn submission_lifecycle_and_no_resend_after_sent() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 52, DRAFTS);
    assert_eq!(store.next_submission("mock", T0).unwrap(), None, "drafts are not sent");
    assert_eq!(store.queue(&[id]).unwrap(), 1);

    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!(sub.session_id, id);
    assert_eq!((sub.entry.task_id.as_str(), sub.entry.project_id.as_str()), ("t1", "p1"));
    assert_eq!((sub.entry.minutes, sub.entry.started_at), (45, T0));
    assert_eq!(sub.action, SubmitAction::Log { uncertain: false });

    assert!(store.mark_sending(id).unwrap());
    store.mark_sent(id, "r1", "acct", T0).unwrap();
    let s = &store.recent_sessions(1).unwrap()[0];
    assert_eq!((s.status, s.remote_id.as_deref()), (SubmitStatus::Sent, Some("r1")));
    assert_eq!(store.next_submission("mock", T0).unwrap(), None);
    assert_eq!(store.queue(&[id]).unwrap(), 0, "never logged twice");
    assert!(!store.mark_sending(id).unwrap(), "cannot be claimed again");
}

/// A sent session `minutes` long, logged as remote entry "r1".
fn sent(store: &mut Store, task: TaskId, minutes: i64) -> i64 {
    let id = record(store, task, minutes, AUTO);
    assert!(store.mark_sending(id).unwrap());
    store.mark_sent(id, "r1", "acct", T0).unwrap();
    id
}

fn status(store: &Store, id: i64) -> SubmitStatus {
    store.recent_sessions(50).unwrap().into_iter().find(|s| s.id == id).unwrap().status
}

#[test]
fn editing_a_sent_entry_updates_the_remote_entry() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    assert!(store.edit_session(id, HOUR, " reviewed copy ", true).unwrap());
    assert_eq!(status(&store, id), SubmitStatus::Resync);
    assert_eq!(store.outbox_len("mock").unwrap(), 1);

    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Update("r1".into()), "idempotent: nothing to reconcile");
    assert_eq!((sub.entry.minutes, sub.entry.description.as_str()), (60, "reviewed copy"));

    assert!(store.mark_sending(id).unwrap());
    assert_eq!(status(&store, id), SubmitStatus::Updating);
    assert!(!store.edit_session(id, 2 * HOUR, "", true).unwrap(), "no edits while in flight");

    store.mark_updated(id, T0 + HOUR).unwrap();
    let s = &store.recent_sessions(1).unwrap()[0];
    assert_eq!((s.status, s.remote_id.as_deref()), (SubmitStatus::Sent, Some("r1")));
    assert_eq!(store.next_submission("mock", T0).unwrap(), None);
}

#[test]
fn edit_that_changes_nothing_sent_stays_sent() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    // 30m10s rounds to the same 30 minutes that were sent.
    assert!(store.edit_session(id, 30 * MINUTE + 10_000, "", true).unwrap());
    assert_eq!(status(&store, id), SubmitStatus::Sent);
}

#[test]
fn sent_entry_cannot_be_edited_to_zero() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    assert!(!store.edit_session(id, 0, "", true).unwrap());
    assert!(!store.edit_session(id, 20_000, "", true).unwrap(), "rounds to 0 minutes");
    assert_eq!(status(&store, id), SubmitStatus::Sent);
}

fn remote_id(store: &Store, id: i64) -> Option<String> {
    store.recent_sessions(50).unwrap().into_iter().find(|s| s.id == id).unwrap().remote_id
}

#[test]
fn discarding_a_sent_entry_deletes_it_remotely() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    assert_eq!(store.discard(&[id], true).unwrap(), 1);
    assert_eq!(status(&store, id), SubmitStatus::Delete);
    assert_eq!(store.outbox_len("mock").unwrap(), 1);
    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Delete("r1".into()));

    assert!(store.mark_sending(id).unwrap());
    assert_eq!(status(&store, id), SubmitStatus::Deleting);
    assert!(!store.edit_session(id, HOUR, "", true).unwrap(), "no edits on the way out");
    assert_eq!(store.restore(&[id], true).unwrap(), 0, "can't cancel once in flight");

    store.mark_deleted(id).unwrap();
    assert_eq!((status(&store, id), remote_id(&store, id)), (SubmitStatus::Discarded, None));
    assert_eq!(store.next_submission("mock", T0).unwrap(), None);

    // Restored after deletion it is a fresh draft, logged as a new entry.
    assert_eq!(store.restore(&[id], true).unwrap(), 1);
    assert_eq!(status(&store, id), SubmitStatus::Draft);
    store.queue(&[id]).unwrap();
    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Log { uncertain: false });
}

#[test]
fn restoring_before_the_deletion_goes_out_keeps_the_entry() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    store.edit_session(id, HOUR, "", true).unwrap(); // edited, then discarded
    store.discard(&[id], true).unwrap();
    assert_eq!(store.restore(&[id], true).unwrap(), 1);
    assert_eq!(status(&store, id), SubmitStatus::Resync, "the edit still has to go out");
    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!((sub.action, sub.entry.minutes), (SubmitAction::Update("r1".into()), 60));
}

#[test]
fn rejected_deletion_keeps_the_remote_entry_until_retried_or_restored() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    store.discard(&[id], true).unwrap();
    store.mark_sending(id).unwrap();
    store.mark_failed(id, "time has been invoiced").unwrap();
    let s = &store.recent_sessions(1).unwrap()[0];
    assert_eq!((s.status, s.remote_id.as_deref()), (SubmitStatus::DeleteFailed, Some("r1")));
    assert_eq!(s.error.as_deref(), Some("time has been invoiced"));
    assert_eq!(store.next_submission("mock", T0).unwrap(), None, "waits for the user");
    assert!(!store.edit_session(id, HOUR, "", true).unwrap(), "restore it first");

    assert_eq!(store.discard(&[id], true).unwrap(), 1, "discarding again retries");
    assert_eq!(status(&store, id), SubmitStatus::Delete);
    store.mark_sending(id).unwrap();
    store.mark_failed(id, "still invoiced").unwrap();
    assert_eq!(store.queue(&[id]).unwrap(), 1, "so does submitting");
    assert_eq!(status(&store, id), SubmitStatus::Delete);
    store.mark_sending(id).unwrap();
    store.mark_failed(id, "still invoiced").unwrap();

    assert_eq!(store.restore(&[id], true).unwrap(), 1, "or keep it");
    assert_eq!(status(&store, id), SubmitStatus::Sent, "unchanged: nothing to send");
}

fn record_of(store: &Store, id: i64) -> SessionRecord {
    store.recent_sessions(50).unwrap().into_iter().find(|s| s.id == id).unwrap()
}

fn remote(ms: Millis, note: &str) -> Option<RemoteValues> {
    Some(RemoteValues { billable_ms: ms, note: note.into(), started_at: Some(T0) })
}

#[test]
fn sent_entry_remembers_what_the_provider_has() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 30, DRAFTS);
    assert_eq!(record_of(&store, id).remote_values, None, "drafts aren't at the provider");
    store.queue(&[id]).unwrap();
    store.mark_sending(id).unwrap();
    store.mark_sent(id, "r1", "acct", T0).unwrap();
    assert_eq!(record_of(&store, id).remote_values, remote(30 * MINUTE, ""));

    store.edit_session(id, HOUR, "brief", true).unwrap();
    assert_eq!(record_of(&store, id).remote_values, remote(30 * MINUTE, ""), "not yet sent");
    store.mark_sending(id).unwrap();
    store.mark_updated(id, T0).unwrap();
    assert_eq!(record_of(&store, id).remote_values, remote(HOUR, "brief"));

    store.discard(&[id], true).unwrap();
    store.mark_sending(id).unwrap();
    store.mark_deleted(id).unwrap();
    assert_eq!(record_of(&store, id).remote_values, None, "gone from the provider");
}

#[test]
fn editing_back_to_the_providers_values_needs_no_update() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    store.edit_session(id, HOUR, "x", true).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Resync);
    store.edit_session(id, 30 * MINUTE, "", true).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Sent);
    assert_eq!(store.next_submission("mock", T0).unwrap(), None);
}

#[test]
fn revert_drops_a_pending_change_without_a_request() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    assert!(!store.revert(id).unwrap(), "nothing pending");

    store.edit_session(id, HOUR, "x", true).unwrap();
    assert!(store.revert(id).unwrap());
    let s = record_of(&store, id);
    assert_eq!(
        (s.status, s.billable_ms, s.note.as_str(), s.edited),
        (SubmitStatus::Sent, 30 * MINUTE, "", false)
    );
    assert_eq!(store.next_submission("mock", T0).unwrap(), None);

    // A rejected update, and a deletion that hasn't gone out.
    store.edit_session(id, HOUR, "x", true).unwrap();
    store.mark_sending(id).unwrap();
    store.mark_failed(id, "invoiced").unwrap();
    assert!(store.revert(id).unwrap());
    let s = record_of(&store, id);
    assert_eq!((s.status, s.billable_ms, s.error), (SubmitStatus::Sent, 30 * MINUTE, None));
    store.discard(&[id], true).unwrap();
    assert!(store.revert(id).unwrap());
    assert_eq!(status(&store, id), SubmitStatus::Sent);

    // Not while a request is in flight.
    store.edit_session(id, HOUR, "x", true).unwrap();
    store.mark_sending(id).unwrap();
    assert!(!store.revert(id).unwrap());
}

#[test]
fn migration_backfills_remote_values_only_for_entries_in_sync() {
    let path = temp_db("v6-remote-values");
    let (in_sync, pending);
    {
        let mut store = Store::open(&path).unwrap();
        store.sync_projects("mock", &[rp("p1", "W", "")]).unwrap();
        store.sync_my_tasks("mock", &[rt("t1", "p1", "X", true)]).unwrap();
        let t = store.load_catalog("mock").unwrap().tasks[0].id;
        in_sync = sent(&mut store, t, 30);
        pending = record(&mut store, t, 45, AUTO);
        store.mark_sending(pending).unwrap();
        store.mark_sent(pending, "r2", "acct", T0).unwrap();
        store.edit_session(pending, HOUR, "", true).unwrap();
        // Back to a v6 database.
        store
            .conn
            .execute_batch(
                "DROP TRIGGER IF EXISTS context_revision_sessions_INSERT;
DROP TRIGGER IF EXISTS context_revision_sessions_UPDATE;
DROP TRIGGER IF EXISTS context_revision_sessions_DELETE;
DROP TRIGGER IF EXISTS context_revision_active_timer_INSERT;
DROP TRIGGER IF EXISTS context_revision_active_timer_UPDATE;
DROP TRIGGER IF EXISTS context_revision_active_timer_DELETE;
DROP TRIGGER IF EXISTS context_revision_context_forget_INSERT;
DROP TRIGGER IF EXISTS context_revision_context_forget_UPDATE;
DROP TRIGGER IF EXISTS context_revision_context_forget_DELETE;
DROP TRIGGER IF EXISTS context_revision_context_exclusions_INSERT;
DROP TRIGGER IF EXISTS context_revision_context_exclusions_UPDATE;
DROP TRIGGER IF EXISTS context_revision_context_exclusions_DELETE;
DROP TRIGGER IF EXISTS context_revision_settings_INSERT;
DROP TRIGGER IF EXISTS context_revision_settings_UPDATE;
DROP TRIGGER IF EXISTS context_revision_settings_DELETE;
DROP TABLE context_forget; DROP TABLE context_revision; DROP TABLE context_associations;
                 DROP TABLE activity_intervals;
                 DROP TABLE context_exclusions;
                 ALTER TABLE sessions DROP COLUMN sent_ms;
                 ALTER TABLE sessions DROP COLUMN sent_note;
                 ALTER TABLE sessions DROP COLUMN sent_start;
                 ALTER TABLE sessions DROP COLUMN prev_remote_id;
                 ALTER TABLE sessions DROP COLUMN billable;
                 ALTER TABLE sessions DROP COLUMN sent_billable;
                 ALTER TABLE tasks DROP COLUMN billable;
                 PRAGMA user_version = 6;",
            )
            .unwrap();
    }
    let mut store = Store::open(&path).unwrap();
    assert_eq!(record_of(&store, in_sync).remote_values, remote(30 * MINUTE, ""));
    assert_eq!(record_of(&store, pending).remote_values, None, "unknown");
    assert!(!store.revert(pending).unwrap(), "can't revert to unknown values");
    assert_eq!(status(&store, pending), SubmitStatus::Resync);
    assert!(record_of(&store, in_sync).billable, "sent so far: billable");
    assert!(record_of(&store, pending).billable);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn transient_deletion_failure_retries_the_deletion() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    store.discard(&[id], true).unwrap();
    store.mark_sending(id).unwrap();
    store.mark_retry(id, "timeout", T0 + MINUTE, true).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Delete);
    assert_eq!(store.next_submission("mock", T0).unwrap(), None, "backed off");
    let sub = store.next_submission("mock", T0 + MINUTE).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Delete("r1".into()));
}

#[test]
fn an_entry_whose_update_failed_can_be_discarded() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    store.edit_session(id, HOUR, "", true).unwrap();
    store.mark_sending(id).unwrap();
    store.mark_failed(id, "no time entry r1").unwrap(); // deleted in the provider
    assert_eq!(store.discard(&[id], true).unwrap(), 1);
    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Delete("r1".into()));
}

#[test]
fn rejected_update_waits_and_never_logs_again() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    store.edit_session(id, HOUR, "", true).unwrap();
    store.mark_sending(id).unwrap();
    store.mark_failed(id, "timelog is invoiced").unwrap();
    let s = &store.recent_sessions(1).unwrap()[0];
    assert_eq!((s.status, s.remote_id.as_deref()), (SubmitStatus::UpdateFailed, Some("r1")));
    assert_eq!(s.error.as_deref(), Some("timelog is invoiced"));
    assert_eq!(store.next_submission("mock", T0).unwrap(), None, "waits for the user");

    // Submitting again retries the update; it never becomes a new entry.
    assert_eq!(store.queue(&[id]).unwrap(), 1);
    assert_eq!(status(&store, id), SubmitStatus::Resync);
    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Update("r1".into()));

    // So does editing it.
    store.mark_sending(id).unwrap();
    store.mark_failed(id, "nope").unwrap();
    assert!(store.edit_session(id, 2 * HOUR, "", true).unwrap());
    assert_eq!(status(&store, id), SubmitStatus::Resync);
}

#[test]
fn transient_update_failure_retries_the_update() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    store.edit_session(id, HOUR, "", true).unwrap();
    store.mark_sending(id).unwrap();
    store.mark_retry(id, "timeout", T0 + MINUTE, true).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Resync);
    assert_eq!(store.next_submission("mock", T0).unwrap(), None, "backed off");
    let sub = store.next_submission("mock", T0 + MINUTE).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Update("r1".into()));
}

#[test]
fn crash_while_updating_retries_the_update() {
    let path = temp_db("crash-updating");
    let id;
    {
        let mut store = Store::open(&path).unwrap();
        store.sync_projects("mock", &[rp("p1", "W", "")]).unwrap();
        store.sync_my_tasks("mock", &[rt("t1", "p1", "X", true)]).unwrap();
        let t = store.load_catalog("mock").unwrap().tasks[0].id;
        id = sent(&mut store, t, 30);
        store.edit_session(id, HOUR, "", true).unwrap();
        store.mark_sending(id).unwrap();
    }
    let mut store = Store::open(&path).unwrap();
    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!((sub.session_id, sub.action), (id, SubmitAction::Update("r1".into())));
    assert!(store.mark_sending(id).unwrap(), "an in-flight update can be claimed again");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn aligned_start_is_fixed_at_record_time_and_submitted() {
    let (mut store, t1, _) = seeded();
    let align = NewSessions { align_ms: 15 * MINUTE, ..DRAFTS };
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    let start = T0 + 8 * MINUTE; // T0 is on a quarter hour
    store.apply(&t.start(t1, start).unwrap(), label, align).unwrap();
    let id = store.apply(&t.stop(start + 40 * MINUTE).unwrap(), label, align).unwrap().unwrap();
    let s = &store.recent_sessions(1).unwrap()[0];
    assert_eq!((s.id, s.started_at, s.submit_start), (id, start, T0 + 15 * MINUTE));
    store.queue(&[id]).unwrap();
    assert_eq!(
        store.next_submission("mock", T0).unwrap().unwrap().entry.started_at,
        s.submit_start
    );

    // Without alignment the actual start is submitted.
    let plain = record(&mut store, t1, 30, DRAFTS);
    let s = store.recent_sessions(5).unwrap().into_iter().find(|s| s.id == plain).unwrap();
    assert_eq!(s.submit_start, s.started_at);
}

#[test]
fn note_only_edit_keeps_billable_and_respects_read_only() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 52, DRAFTS);
    assert!(store.edit_session(id, HOUR, "", true).unwrap());
    assert!(store.set_note(id, "  wrote the brief ").unwrap());
    let s = &store.recent_sessions(1).unwrap()[0];
    assert_eq!((s.note.as_str(), s.billable_ms), ("wrote the brief", HOUR));
    store.queue(&[id]).unwrap();
    store.mark_sending(id).unwrap();
    assert!(!store.set_note(id, "late").unwrap(), "in-flight entries are read-only");
}

#[test]
fn ambiguous_failure_is_reconciled_not_resent_blindly() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 30, AUTO);
    store.mark_sending(id).unwrap();
    store.mark_retry(id, "timeout", T0 + MINUTE, true).unwrap();
    assert_eq!(store.next_submission("mock", T0).unwrap(), None, "backed off");
    let sub = store.next_submission("mock", T0 + MINUTE).unwrap().unwrap();
    assert!(sub.uncertain(), "next attempt must check for an existing entry first");

    // A definite "not applied" failure goes back to plain queued.
    store.mark_sending(id).unwrap();
    store.mark_retry(id, "rate limited", T0, false).unwrap();
    assert!(!store.next_submission("mock", T0).unwrap().unwrap().uncertain());
}

#[test]
fn crash_while_sending_is_treated_as_uncertain() {
    let path = temp_db("crash-sending");
    let id;
    {
        let mut store = Store::open(&path).unwrap();
        store.sync_projects("mock", &[rp("p1", "W", "")]).unwrap();
        store.sync_my_tasks("mock", &[rt("t1", "p1", "X", true)]).unwrap();
        let t = store.load_catalog("mock").unwrap().tasks[0].id;
        id = record(&mut store, t, 30, AUTO);
        store.mark_sending(id).unwrap();
    } // crash before the response arrived
    let store = Store::open(&path).unwrap();
    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!((sub.session_id, sub.uncertain()), (id, true));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn rejection_needs_user_action_and_edit_returns_it_to_draft() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 30, AUTO);
    store.mark_sending(id).unwrap();
    store.mark_failed(id, "task is locked").unwrap();
    assert_eq!(store.next_submission("mock", T0).unwrap(), None);
    let s = &store.recent_sessions(1).unwrap()[0];
    assert_eq!((s.status, s.error.as_deref()), (SubmitStatus::Failed, Some("task is locked")));
    assert!(store.edit_session(id, HOUR, "", true).unwrap());
    assert_eq!(store.recent_sessions(1).unwrap()[0].status, SubmitStatus::Draft);
}

#[test]
fn sessions_on_pending_tasks_wait_for_the_task() {
    let (mut store, _, p1) = seeded();
    let local = store.create_local_task("mock", p1, "New").unwrap();
    record(&mut store, local, 30, AUTO);
    assert_eq!(store.next_submission("mock", T0).unwrap(), None);
    store.resolve_task(local, &rt("t9", "p1", "New", true)).unwrap();
    assert_eq!(store.next_submission("mock", T0).unwrap().unwrap().entry.task_id, "t9");
}

#[test]
fn other_providers_sessions_are_not_submitted() {
    let (mut store, t1, _) = seeded();
    record(&mut store, t1, 30, AUTO);
    assert_eq!(store.outbox_len("mock").unwrap(), 1);
    assert_eq!(store.next_submission("teamwork", T0).unwrap(), None);
}

#[test]
fn remote_ids_are_unique_per_provider() {
    let (mut store, t1, _) = seeded();
    let a = record(&mut store, t1, 30, AUTO);
    let b = record(&mut store, t1, 45, AUTO);
    store.mark_sending(a).unwrap();
    store.mark_sent(a, "r1", "acct", T0).unwrap();
    store.mark_sending(b).unwrap();
    assert!(store.mark_sent(b, "r1", "acct", T0).is_err());
}

#[test]
fn discard_and_restore() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 30, AUTO);
    assert_eq!(store.discard(&[id], true).unwrap(), 1);
    assert_eq!(store.next_submission("mock", T0).unwrap(), None);
    assert_eq!(store.restore(&[id], true).unwrap(), 1);
    assert_eq!(store.recent_sessions(1).unwrap()[0].status, SubmitStatus::Draft);
}

#[test]
fn settings_round_trip() {
    let mut store = Store::open_in_memory().unwrap();
    assert_eq!(store.setting("x").unwrap(), None);
    store.set_setting("x", "1").unwrap();
    store.set_setting("x", "2").unwrap();
    assert_eq!(store.setting("x").unwrap().as_deref(), Some("2"));
}

// ---- Time edits ------------------------------------------------------------------

fn edit_input<'a>(
    superseded: &'a [i64],
    created: &'a [quarter_core::timeedit::NewEntry],
) -> EditInput<'a> {
    EditInput {
        request: "I took lunch from 12 to 12:45",
        summary: "Removed lunch",
        superseded,
        created,
        provider: "mock",
        rounding: quarter_core::RoundingPolicy::default(),
        align_ms: 0,
        utc_offset_ms: &|_| 0,
        now: T0 + 10 * HOUR,
        release: false,
        expect_remote: None,
    }
}

#[test]
fn edits_supersede_originals_and_undo_restores_them_exactly() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 180, AUTO); // queued, 3h
    store.set_note(id, "build").unwrap();
    let created = vec![
        quarter_core::timeedit::NewEntry {
            task_id: t1,
            started_at: T0,
            ended_at: T0 + 52 * MINUTE,
            note: "build".into(),
            billable_ms: None,
            placed: false,
            sources: vec![id],
        },
        quarter_core::timeedit::NewEntry {
            task_id: t1,
            started_at: T0 + 97 * MINUTE,
            ended_at: T0 + 180 * MINUTE,
            note: "build".into(),
            billable_ms: Some(120 * MINUTE),
            placed: false,
            sources: vec![id],
        },
    ];
    let edit = store.apply_edit(&edit_input(&[id], &created)).unwrap();
    assert!(edit.is_some());

    let rows = store.recent_sessions(10).unwrap();
    assert_eq!(rows.len(), 2, "the original is hidden, not deleted");
    assert!(rows.iter().all(|r| r.from_edit && r.status == SubmitStatus::Draft));
    let first = rows.iter().find(|r| r.started_at == T0).unwrap();
    // Rounding is recalculated for the new duration (52m → 45m nearest 15).
    assert_eq!(
        (first.actual_ms, first.rounded_ms, first.billable_ms),
        (52 * MINUTE, 45 * MINUTE, 45 * MINUTE)
    );
    let second = rows.iter().find(|r| r.started_at != T0).unwrap();
    assert!(second.edited && second.billable_ms == 120 * MINUTE);
    assert_eq!(store.outbox_len("mock").unwrap(), 0, "superseded rows leave the outbox");
    assert_eq!(store.session_count().unwrap(), 3);

    assert_eq!(store.undo_last_edit(T0 + 11 * HOUR).unwrap(), Undo::Undone("Removed lunch".into()));
    let rows = store.recent_sessions(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].id, rows[0].status, rows[0].actual_ms),
        (id, SubmitStatus::Queued, 180 * MINUTE)
    );
    assert_eq!(rows[0].note, "build");
    assert_eq!(store.undo_last_edit(T0).unwrap(), Undo::Nothing);
}

#[test]
fn edits_and_undo_refuse_sessions_in_flight() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 60, AUTO);
    let sub = store.next_submission("mock", T0 + 2 * HOUR).unwrap().unwrap();
    store.mark_sending(sub.session_id).unwrap();
    let created = vec![quarter_core::timeedit::NewEntry {
        task_id: t1,
        started_at: T0,
        ended_at: T0 + 30 * MINUTE,
        note: String::new(),
        billable_ms: None,
        placed: false,
        sources: vec![id],
    }];
    assert_eq!(store.apply_edit(&edit_input(&[id], &created)).unwrap(), None);
    assert_eq!(store.recent_sessions(10).unwrap().len(), 1, "rolled back");
    assert_eq!(store.last_edit().unwrap(), None);

    // Nor can an edit be undone while its result is being submitted.
    let draft = record(&mut store, t1, 60, DRAFTS);
    let mut c = created.clone();
    c[0].sources = vec![draft];
    store.apply_edit(&edit_input(&[draft], &c)).unwrap().unwrap();
    let new_id = store.recent_sessions(10).unwrap().iter().find(|r| r.from_edit).unwrap().id;
    store.queue(&[new_id]).unwrap();
    store.mark_sending(new_id).unwrap();
    assert!(matches!(store.undo_last_edit(T0).unwrap(), Undo::Blocked(_)));
}

#[test]
fn email_routes_learn_and_rank_by_address_then_domain() {
    let mut store = Store::open_in_memory().unwrap();
    store
        .sync_projects("mock", &[rp("p1", "Website", "Acme"), rp("p2", "Support", "Acme")])
        .unwrap();
    let cat = store.load_catalog("mock").unwrap();
    let id = |name: &str| cat.projects.iter().find(|p| p.name == name).unwrap().id;
    let (web, support) = (id("Website"), id("Support"));
    let ada = vec!["ada@acme.com".to_string(), "acme.com".to_string()];
    let bob = vec!["bob@acme.com".to_string(), "acme.com".to_string()];
    // Bob's mails went to Support twice; Ada's once to Website.
    store.learn_email_route("mock", &bob, support, Some("l2"), 1).unwrap();
    store.learn_email_route("mock", &bob, support, None, 2).unwrap();
    store.learn_email_route("mock", &ada, web, Some("l1"), 3).unwrap();
    // Ada's address beats the domain's overall preference for Support.
    let routes = store.email_routes("mock", &ada).unwrap();
    assert_eq!(routes[0], (web, Some("l1".into())));
    assert_eq!(routes[1], (support, Some("l2".into())));
    // A new colleague at the same domain gets the domain's favourite.
    let eve = vec!["eve@acme.com".to_string(), "acme.com".to_string()];
    assert_eq!(store.email_routes("mock", &eve).unwrap()[0].0, support);
    assert!(store.email_routes("mock", &["x@y.z".to_string()]).unwrap().is_empty());
}

#[test]
fn remote_tasks_can_be_added_and_deactivated() {
    let (mut store, _, _) = seeded();
    let task = rt("t-new", "p1", "From email", true);
    let id = store.add_remote_task("mock", &task).unwrap().unwrap();
    assert_eq!(store.task_remote_id(id).unwrap().as_deref(), Some("t-new"));
    assert!(store.load_catalog("mock").unwrap().task(id).is_some());
    store.deactivate_task(id).unwrap();
    assert!(store.load_catalog("mock").unwrap().task(id).is_none());
}

#[test]
fn cached_tasks_are_found_by_their_remote_id() {
    let (mut store, _, _) = seeded();
    let id = store.add_remote_task("mock", &rt("46782083", "p1", "Hero", false)).unwrap().unwrap();
    let find = |store: &Store, provider| store.task_by_remote_id(provider, "46782083").unwrap();
    assert_eq!(find(&store, "mock"), Some(id));
    assert_eq!(find(&store, "teamwork"), None);
    store.deactivate_task(id).unwrap();
    assert_eq!(find(&store, "mock"), Some(id), "hidden, but known");
}

#[test]
fn task_pages_teach_nothing_but_not_this() {
    use quarter_core::context::{ContextKey, Feedback, Target};
    let mut store = Store::open_in_memory().unwrap();
    let page = [ContextKey::task_page("teamwork", "42")];
    let task = Target::Task(TaskId(1));
    for feedback in [Feedback::Confirmed, Feedback::Observed, Feedback::Rejected] {
        store.context_feedback("teamwork", &page, task, feedback, T0).unwrap();
        assert!(store.context_associations("teamwork", &page).unwrap().is_empty());
    }
    store.context_feedback("teamwork", &page, task, Feedback::Wrong, T0).unwrap();
    assert!(store.context_associations("teamwork", &page).unwrap()[0].wrong_block);
    store.forget_task_pages("mock").unwrap();
    assert_eq!(store.context_associations("teamwork", &page).unwrap().len(), 1);
    store.forget_task_pages("teamwork").unwrap();
    assert!(store.context_associations("teamwork", &page).unwrap().is_empty());
}

#[test]
fn sessions_between_is_half_open_and_newest_first() {
    let mut store = Store::open_in_memory().unwrap();
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(TaskId(1), T0).unwrap(), label, DRAFTS).unwrap();
    store.apply(&t.start(TaskId(2), T0 + HOUR).unwrap(), label, DRAFTS).unwrap();
    store.apply(&t.start(TaskId(1), T0 + 2 * HOUR).unwrap(), label, DRAFTS).unwrap();
    store.apply(&t.stop(T0 + 3 * HOUR).unwrap(), label, DRAFTS).unwrap();

    let rows = store.sessions_between(T0, T0 + 2 * HOUR).unwrap();
    let starts: Vec<Millis> = rows.iter().map(|r| r.started_at).collect();
    assert_eq!(starts, vec![T0 + HOUR, T0]);
    assert!(store.sessions_between(T0 + 3 * HOUR, T0 + 4 * HOUR).unwrap().is_empty());
}

// ---- Staged changes to sent entries (auto-submit off) ------------------------

#[test]
fn staged_edit_waits_for_submit() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    assert!(store.edit_session(id, HOUR, "x", false).unwrap());
    assert_eq!(status(&store, id), SubmitStatus::Edited);
    assert_eq!(store.next_submission("mock", T0).unwrap(), None, "staged, not sent");
    assert_eq!(store.outbox_len("mock").unwrap(), 0);
    assert_eq!(store.unsubmitted_changes("mock").unwrap(), 1);

    // Editing a staged change keeps it staged; editing it back undoes it.
    store.edit_session(id, 2 * HOUR, "x", false).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Edited);
    store.edit_session(id, 30 * MINUTE, "", false).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Sent);
    assert_eq!(store.unsubmitted_changes("mock").unwrap(), 0);

    store.edit_session(id, HOUR, "x", false).unwrap();
    assert_eq!(store.queue(&[id]).unwrap(), 1);
    assert_eq!(status(&store, id), SubmitStatus::Resync);
    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Update("r1".into()));

    // A submitted change stays submitted when edited again…
    store.edit_session(id, 2 * HOUR, "x", false).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Resync);
    // …and can be taken back before it goes out.
    assert_eq!(store.unqueue(&[id]).unwrap(), 1);
    assert_eq!(status(&store, id), SubmitStatus::Edited);
}

#[test]
fn staged_deletion_waits_for_submit() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    assert_eq!(store.discard(&[id], false).unwrap(), 1);
    assert_eq!(status(&store, id), SubmitStatus::MarkedDelete);
    assert_eq!(store.next_submission("mock", T0).unwrap(), None);
    assert_eq!(store.unsubmitted_changes("mock").unwrap(), 1);
    assert!(!store.edit_session(id, HOUR, "", false).unwrap(), "restore it first");

    assert_eq!(store.queue(&[id]).unwrap(), 1);
    assert_eq!(status(&store, id), SubmitStatus::Delete);
    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Delete("r1".into()));
    assert_eq!(store.unqueue(&[id]).unwrap(), 1);
    assert_eq!(status(&store, id), SubmitStatus::MarkedDelete);

    assert_eq!(store.restore(&[id], false).unwrap(), 1);
    assert_eq!(status(&store, id), SubmitStatus::Sent, "unchanged: nothing to send");
}

#[test]
fn keeping_an_edited_entry_marked_for_deletion_keeps_the_edit_staged() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    store.edit_session(id, HOUR, "x", false).unwrap();
    store.discard(&[id], false).unwrap();
    store.restore(&[id], false).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Edited);
    store.discard(&[id], false).unwrap();
    store.restore(&[id], true).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Resync, "auto-submit sends it");
}

#[test]
fn staged_changes_can_be_reverted() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    store.edit_session(id, HOUR, "x", false).unwrap();
    assert!(store.revert(id).unwrap());
    assert_eq!(record_of(&store, id).billable_ms, 30 * MINUTE);
    store.discard(&[id], false).unwrap();
    assert!(store.revert(id).unwrap());
    assert_eq!(status(&store, id), SubmitStatus::Sent);
    assert_eq!(store.unsubmitted_changes("mock").unwrap(), 0);
}

// ---- Time edits of sent entries ------------------------------------------------

/// A sent session on `task` from `T0 + from` minutes, `minutes` long, logged
/// as `rid`.
fn sent_span(store: &mut Store, task: TaskId, from: i64, minutes: i64, rid: &str) -> i64 {
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    let start = T0 + from * MINUTE;
    store.apply(&t.start(task, start).unwrap(), label, DRAFTS).unwrap();
    let id =
        store.apply(&t.stop(start + minutes * MINUTE).unwrap(), label, DRAFTS).unwrap().unwrap();
    store.queue(&[id]).unwrap();
    assert!(store.mark_sending(id).unwrap());
    store.mark_sent(id, rid, "acct", T0).unwrap();
    id
}

fn piece(task: TaskId, from: i64, to: i64, sources: &[i64]) -> quarter_core::timeedit::NewEntry {
    quarter_core::timeedit::NewEntry {
        task_id: task,
        started_at: T0 + from * MINUTE,
        ended_at: T0 + to * MINUTE,
        note: String::new(),
        billable_ms: None,
        placed: false,
        sources: sources.to_vec(),
    }
}

/// The visible session created by the last edit that starts at `from`.
fn created_at(store: &Store, from: i64) -> SessionRecord {
    store
        .recent_sessions(50)
        .unwrap()
        .into_iter()
        .find(|s| s.from_edit && s.started_at == T0 + from * MINUTE)
        .unwrap()
}

#[test]
fn time_edit_of_a_sent_entry_updates_it_in_place() {
    let (mut store, t1, _) = seeded();
    let r = sent_span(&mut store, t1, 0, 60, "r1");
    let created = vec![piece(t1, 0, 30, &[r])];
    store.apply_edit(&edit_input(&[r], &created)).unwrap().unwrap();

    let c = created_at(&store, 0);
    assert_eq!((c.status, c.remote_id.as_deref()), (SubmitStatus::Edited, Some("r1")));
    assert_eq!(c.remote_values.as_ref().unwrap().billable_ms, HOUR, "still what r1 holds");
    assert_eq!(store.next_submission("mock", T0).unwrap(), None, "staged");
    assert!(store.recent_sessions(50).unwrap().iter().all(|s| s.id != r), "original hidden");

    store.queue(&store.with_edit_siblings(&[c.id]).unwrap()).unwrap();
    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!((sub.session_id, sub.action), (c.id, SubmitAction::Update("r1".into())));
    assert_eq!(sub.entry.minutes, 30);
}

#[test]
fn undoing_a_staged_edit_gives_the_remote_entry_back() {
    let (mut store, t1, _) = seeded();
    let r = sent_span(&mut store, t1, 0, 60, "r1");
    store.apply_edit(&edit_input(&[r], &[piece(t1, 0, 30, &[r])])).unwrap().unwrap();
    assert!(matches!(store.undo_last_edit(T0).unwrap(), Undo::Undone(_)));
    let s = record_of(&store, r);
    assert_eq!((s.status, s.remote_id.as_deref()), (SubmitStatus::Sent, Some("r1")));
    assert_eq!(store.recent_sessions(50).unwrap().len(), 1, "created piece gone");
}

#[test]
fn splitting_a_sent_entry_updates_one_half_and_logs_the_other() {
    let (mut store, t1, _) = seeded();
    let r = sent_span(&mut store, t1, 0, 60, "r1");
    let created = vec![piece(t1, 0, 30, &[r]), piece(t1, 30, 60, &[r])];
    store.apply_edit(&edit_input(&[r], &created)).unwrap().unwrap();
    let (first, second) = (created_at(&store, 0), created_at(&store, 30));
    assert_eq!((first.status, first.remote_id.as_deref()), (SubmitStatus::Edited, Some("r1")));
    assert_eq!((second.status, second.remote_id), (SubmitStatus::Draft, None));

    // Submitting either half submits the whole edit.
    let ids = store.with_edit_siblings(&[second.id]).unwrap();
    assert!(ids.contains(&first.id) && ids.contains(&second.id));
}

#[test]
fn merging_sent_entries_updates_one_and_deletes_the_other_last() {
    let (mut store, t1, _) = seeded();
    let a = sent_span(&mut store, t1, 0, 30, "r1");
    let b = sent_span(&mut store, t1, 30, 30, "r2");
    store.apply_edit(&edit_input(&[a, b], &[piece(t1, 0, 60, &[a, b])])).unwrap().unwrap();

    let merged = created_at(&store, 0);
    assert_eq!(merged.remote_id.as_deref(), Some("r1"));
    let gone = record_of(&store, b);
    assert_eq!((gone.status, gone.remote_id.as_deref()), (SubmitStatus::MarkedDelete, Some("r2")));
    assert_eq!(store.unsubmitted_changes("mock").unwrap(), 2);

    store.queue(&store.with_edit_siblings(&[merged.id]).unwrap()).unwrap();
    let first = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!(first.action, SubmitAction::Update("r1".into()), "update before delete");
    store.mark_sending(first.session_id).unwrap();
    store.mark_updated(first.session_id, T0).unwrap();
    let second = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!(second.action, SubmitAction::Delete("r2".into()));

    // Undone before the deletion goes out: r2 is kept, r1 gets its values back.
    assert!(matches!(store.undo_last_edit(T0).unwrap(), Undo::Undone(_)));
    for (id, rid) in [(a, "r1"), (b, "r2")] {
        let s = record_of(&store, id);
        assert_eq!((s.status, s.remote_id.as_deref()), (SubmitStatus::Resync, Some(rid)));
    }
}

#[test]
fn moving_a_sent_entry_to_another_task_deletes_and_logs_anew() {
    let (mut store, t1, _) = seeded();
    let t2 =
        store.load_catalog("mock").unwrap().tasks.iter().find(|t| t.name == "Copy").unwrap().id;
    let r = sent_span(&mut store, t1, 0, 60, "r1");
    store.apply_edit(&edit_input(&[r], &[piece(t2, 0, 60, &[r])])).unwrap().unwrap();
    assert_eq!(status(&store, r), SubmitStatus::MarkedDelete);
    let c = created_at(&store, 0);
    assert_eq!((c.task_id, c.status, c.remote_id), (t2, SubmitStatus::Draft, None));
}

/// The other task of [`seeded`].
fn copy_task(store: &Store) -> TaskId {
    store.load_catalog("mock").unwrap().tasks.iter().find(|t| t.name == "Copy").unwrap().id
}

/// The editor's values for an entry it only moves to another task.
fn unchanged(s: &SessionRecord) -> EntryEdit {
    EntryEdit {
        id: s.id,
        start: None,
        billable_ms: s.billable_ms,
        note: s.note.clone(),
        billable: None,
    }
}

#[test]
fn changing_the_task_keeps_recording_and_times_and_is_undone() {
    let (mut store, t1, _) = seeded();
    let t2 = copy_task(&store);
    // Rounded and aligned by settings that no longer hold.
    let up =
        quarter_core::RoundingPolicy { increment_ms: HOUR, mode: quarter_core::RoundingMode::Up };
    let mut t =
        Tracker::new(TrackerConfig { rounding: up, ..Default::default() }, TimerState::Idle);
    let new = NewSessions { align_ms: HOUR, ..DRAFTS };
    let start = T0 + 7 * MINUTE;
    store.apply(&t.start(t1, start).unwrap(), label, new).unwrap();
    let id = store.apply(&t.stop(start + 20 * MINUTE).unwrap(), label, new).unwrap().unwrap();
    store.set_note(id, "build").unwrap();
    let was = record_of(&store, id);
    assert_eq!(was.billable_ms, HOUR);
    assert_ne!(was.submit_start, was.started_at);

    let moved = store.move_entry(t2, &unchanged(&was), "Moved", T0, false).unwrap().unwrap();
    let now = record_of(&store, moved);
    assert_eq!((now.task_id, now.task_name.as_str()), (t2, "Copy"));
    let times = |s: &SessionRecord| {
        (s.started_at, s.ended_at, s.actual_ms, s.rounded_ms, s.billable_ms, s.submit_start)
    };
    assert_eq!(times(&now), times(&was));
    assert_eq!((now.placed, now.edited, now.note.as_str()), (false, false, "build"));
    assert_eq!(store.recent_sessions(50).unwrap().len(), 1);

    assert!(matches!(store.undo_last_edit(T0).unwrap(), Undo::Undone(_)));
    assert_eq!(store.recent_sessions(50).unwrap(), [was]);
    assert!(matches!(store.redo_last_edit().unwrap(), Undo::Redone(_)));
    assert_eq!(record_of(&store, moved).task_id, t2);
}

#[test]
fn changing_the_task_saves_the_other_fields_with_it() {
    let (mut store, t1, _) = seeded();
    let t2 = copy_task(&store);
    let id = record(&mut store, t1, 60, DRAFTS);
    store.set_billable(id, false, false).unwrap();
    let was = record_of(&store, id);
    let edit = EntryEdit {
        start: Some(T0 + 5 * MINUTE),
        billable_ms: 25 * MINUTE,
        note: "copy".into(),
        ..unchanged(&was)
    };
    let moved = store.move_entry(t2, &edit, "Moved", T0, false).unwrap().unwrap();
    let now = record_of(&store, moved);
    assert_eq!((now.submit_start, now.billable_ms), (T0 + 5 * MINUTE, 25 * MINUTE));
    assert_eq!((now.actual_ms, now.placed, now.note.as_str()), (HOUR, true, "copy"));
    assert!(now.billable, "the new task's default");

    let choice = EntryEdit { billable: Some(false), ..unchanged(&now) };
    let back = store.move_entry(t1, &choice, "Moved", T0, false).unwrap().unwrap();
    assert!(!record_of(&store, back).billable);
}

#[test]
fn changing_the_task_of_an_entry_added_by_hand_keeps_it_one() {
    let (mut store, t1, _) = seeded();
    let entry = ManualEntry {
        task_id: t1,
        span: Span::new(T0, 40 * MINUTE),
        note: String::new(),
        billable: None,
    };
    let id = store.add_entry(&entry, None, DRAFTS).unwrap();
    let edit = EntryEdit {
        start: Some(T0),
        billable_ms: 50 * MINUTE,
        ..unchanged(&record_of(&store, id))
    };
    let t2 = copy_task(&store);
    let moved = store.move_entry(t2, &edit, "Moved", T0, false).unwrap().unwrap();
    let now = record_of(&store, moved);
    assert!(now.manual());
    assert_eq!((now.actual_ms, now.billable_ms), (50 * MINUTE, 50 * MINUTE));
}

#[test]
fn changing_the_task_of_a_sent_entry_logs_it_anew_before_deleting() {
    for release in [false, true] {
        let (mut store, t1, _) = seeded();
        let t2 = copy_task(&store);
        let r = sent_span(&mut store, t1, 0, 60, "r1");
        let was = record_of(&store, r);
        let moved = store.move_entry(t2, &unchanged(&was), "Moved", T0, release).unwrap().unwrap();
        if !release {
            assert_eq!(status(&store, r), SubmitStatus::MarkedDelete);
            assert_eq!(status(&store, moved), SubmitStatus::Draft);
            assert_eq!(store.next_submission("mock", T0).unwrap(), None, "staged");
            store.queue(&store.with_edit_siblings(&[moved]).unwrap()).unwrap();
        }
        let first = store.next_submission("mock", T0).unwrap().unwrap();
        assert_eq!((first.session_id, first.entry.task_id.as_str()), (moved, "t2"));
        assert_eq!(first.action, SubmitAction::Log { uncertain: false });
        store.mark_sending(moved).unwrap();
        store.mark_sent(moved, "r2", "acct", T0).unwrap();
        let second = store.next_submission("mock", T0).unwrap().unwrap();
        assert_eq!(second.action, SubmitAction::Delete("r1".into()));
    }
}

#[test]
fn a_queued_entry_stays_queued_on_its_new_task() {
    let (mut store, t1, _) = seeded();
    let t2 = copy_task(&store);
    let id = record(&mut store, t1, 60, AUTO);
    let edit = unchanged(&record_of(&store, id));
    let moved = store.move_entry(t2, &edit, "Moved", T0, true).unwrap().unwrap();
    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!((sub.session_id, sub.entry.task_id.as_str()), (moved, "t2"));
    assert_eq!(store.outbox_len("mock").unwrap(), 1);
}

#[test]
fn an_entry_that_cannot_move_stays_as_it_is() {
    let (mut store, t1, _) = seeded();
    let t2 = copy_task(&store);
    let id = record(&mut store, t1, 60, AUTO);
    let was = record_of(&store, id);
    let gone = store.move_entry(TaskId(9999), &unchanged(&was), "Moved", T0, false).unwrap();
    assert_eq!(gone, None);
    assert_eq!(record_of(&store, id), was);
    assert!(store.mark_sending(id).unwrap());
    let was = record_of(&store, id);
    assert_eq!(store.move_entry(t2, &unchanged(&was), "Moved", T0, false).unwrap(), None);
    assert_eq!(store.recent_sessions(50).unwrap(), [was]);
}

#[test]
fn with_auto_submit_a_time_edit_goes_out_at_once() {
    let (mut store, t1, _) = seeded();
    let a = sent_span(&mut store, t1, 0, 30, "r1");
    let b = sent_span(&mut store, t1, 30, 30, "r2");
    let created = vec![piece(t1, 0, 45, &[a, b]), piece(t1, 45, 60, &[b])];
    let replaced = [a, b];
    let input = EditInput { release: true, ..edit_input(&replaced, &created) };
    store.apply_edit(&input).unwrap().unwrap();
    assert_eq!(created_at(&store, 0).status, SubmitStatus::Resync);
    assert_eq!(created_at(&store, 45).status, SubmitStatus::Resync, "takes over r2");
    assert_eq!(store.outbox_len("mock").unwrap(), 2);
}

#[test]
fn with_auto_submit_moving_a_sent_entry_is_one_update() {
    use quarter_core::timeedit::{self, Entry, Op, TaskRef};
    let set_times = |id| vec![Op::SetTimes { entry: id, start: T0 + 30 * MINUTE, end: T0 + HOUR }];
    let remove_and_add = |id, task| {
        let (start, end) = (T0 + 30 * MINUTE, T0 + HOUR);
        let add = Op::Add { start, end, task: TaskRef::Id(task), note: String::new() };
        vec![Op::Remove { entry: id }, add]
    };
    for again in [false, true] {
        let (mut store, t1, _) = seeded();
        let r = sent_span(&mut store, t1, 40, 30, "r1");
        let s = record_of(&store, r);
        let entries = [Entry {
            id: r,
            task_id: t1,
            started_at: s.started_at,
            ended_at: s.ended_at,
            billable_ms: s.billable_ms,
            edited: false,
            placed: false,
            note: String::new(),
            locked: false,
            remote: true,
            billable: true,
        }];
        let ctx = timeedit::Context {
            entries: &entries,
            neighbours: &[],
            day_start: T0,
            days: 1,
            running: None,
            twelve_hour: false,
            merge: quarter_core::MergeRule {
                rounding: quarter_core::RoundingPolicy::default(),
                align_ms: 0,
                utc_offset_ms: &|_| 0,
            },
            resolve: &|_| Some(t1),
        };
        let ops = if again { remove_and_add(r, t1) } else { set_times(r) };
        let plan = timeedit::plan(&ctx, &ops).unwrap();
        let input = EditInput {
            release: true,
            expect_remote: Some(&plan.remote),
            ..edit_input(&plan.superseded, &plan.created)
        };
        store.apply_edit(&input).unwrap().unwrap();

        let sub = store.next_submission("mock", T0).unwrap().unwrap();
        assert_eq!(sub.action, SubmitAction::Update("r1".into()));
        assert_eq!((sub.entry.started_at, sub.entry.minutes), (T0 + 30 * MINUTE, 30));
        assert_eq!(store.outbox_len("mock").unwrap(), 1, "nothing logged or deleted besides");
    }
}

#[test]
fn what_overlaps_a_range_is_found_however_long_ago_it_began() {
    let (mut store, t1, _) = seeded();
    let mut add = |from: i64, minutes: i64| {
        let entry = ManualEntry {
            task_id: t1,
            span: Span { start: T0 + from * MINUTE, ms: minutes * MINUTE },
            note: String::new(),
            billable: None,
        };
        store.add_entry(&entry, label(TaskId(1)), DRAFTS).unwrap()
    };
    // Four days long, ending inside; then before, inside and after.
    let long = add(-4 * 1440, 4 * 1440 + 10);
    let _before = add(-60, 60);
    let inside = add(20, 10);
    let _after = add(60, 10);
    let discarded = add(40, 10);
    store.discard(&[discarded], false).unwrap();
    let found = store.sessions_overlapping(T0, T0 + HOUR).unwrap();
    let mut ids: Vec<i64> = found.iter().map(|s| s.id).collect();
    ids.sort_unstable();
    assert_eq!(ids, [long, inside]);
}

#[test]
fn a_sent_entrys_billable_choice_stays_with_its_own_day() {
    use quarter_core::timeedit::{self, Entry, OnClock, Op, TaskRef};

    const DAY: Millis = 24 * 60 * MINUTE;
    let (mut store, t1, _) = seeded();
    let ids =
        [sent_span(&mut store, t1, 0, 60, "r1"), sent_span(&mut store, t1, 2 * 1440, 60, "r2")];
    assert!(store.set_billable(ids[0], false, false).unwrap());
    let entries = ids.map(|id| {
        let s = record_of(&store, id);
        Entry {
            id,
            task_id: t1,
            started_at: s.started_at,
            ended_at: s.ended_at,
            billable_ms: s.billable_ms,
            edited: false,
            placed: false,
            note: s.note.clone(),
            locked: false,
            remote: true,
            billable: s.billable,
        }
    });
    let ctx = timeedit::Context {
        entries: &entries,
        neighbours: &[],
        day_start: T0.div_euclid(DAY) * DAY,
        days: 7,
        running: None,
        twelve_hour: false,
        merge: quarter_core::MergeRule {
            rounding: quarter_core::RoundingPolicy::default(),
            align_ms: 0,
            utc_offset_ms: &|_| 0,
        },
        resolve: &|_| Some(t1),
    };
    // Both removed, and time added on the second one's day.
    let day = (T0 + 2 * DAY).div_euclid(DAY);
    let at = |face| OnClock { day: Some(day), face };
    let face = (T0 + 2 * DAY).rem_euclid(DAY).div_euclid(MINUTE) * MINUTE;
    let ops = [
        Op::Remove { entry: ids[0] },
        Op::Remove { entry: ids[1] },
        Op::Add {
            start: at(face + 30 * MINUTE),
            end: at(face + 90 * MINUTE),
            task: TaskRef::Id(t1),
            note: String::new(),
        },
    ];
    let plan = timeedit::plan(&ctx, &ops).unwrap();
    let input = EditInput {
        release: true,
        expect_remote: Some(&plan.remote),
        ..edit_input(&plan.superseded, &plan.created)
    };
    store.apply_edit(&input).unwrap().unwrap();

    let new = store
        .recent_sessions(50)
        .unwrap()
        .into_iter()
        .find(|s| s.from_edit && !s.status.gone())
        .unwrap();
    assert!(new.billable, "the choice for the other day's entry stays there");
    assert_eq!(new.remote_id.as_deref(), Some("r2"));
}

#[test]
fn a_moved_entry_reverts_by_undo_not_u() {
    let (mut store, t1, _) = seeded();
    let r = sent_span(&mut store, t1, 0, 60, "r1");
    store.apply_edit(&edit_input(&[r], &[piece(t1, 15, 60, &[r])])).unwrap().unwrap();
    let c = created_at(&store, 15);
    assert!(!store.revert(c.id).unwrap(), "Teamwork has another start");
    // Editing its duration back doesn't make it "in sync" either.
    store.edit_session(c.id, HOUR, "", false).unwrap();
    assert_eq!(status(&store, c.id), SubmitStatus::Edited);
}

#[test]
fn an_edit_refuses_entries_with_a_submitted_change() {
    let (mut store, t1, _) = seeded();
    let r = sent_span(&mut store, t1, 0, 60, "r1");
    store.edit_session(r, 30 * MINUTE, "", true).unwrap(); // resync: queued update
    assert_eq!(store.apply_edit(&edit_input(&[r], &[piece(t1, 0, 30, &[r])])).unwrap(), None);
}

#[test]
fn an_edit_previewed_before_its_entry_was_sent_is_refused() {
    let (mut store, t1, _) = seeded();
    let r = sent_span(&mut store, t1, 0, 60, "r1"); // sent after the preview
    let (created, replaced) = ([piece(t1, 0, 30, &[r])], [r]);
    let input = EditInput { expect_remote: Some(&[]), ..edit_input(&replaced, &created) };
    assert_eq!(store.apply_edit(&input).unwrap(), None);
    assert_eq!(status(&store, r), SubmitStatus::Sent, "unchanged");
    let input = EditInput { expect_remote: Some(&replaced), ..edit_input(&replaced, &created) };
    assert!(store.apply_edit(&input).unwrap().is_some());
}

#[test]
fn snapshot_round_trips_and_garbage_is_refused() {
    let mut store = Store::open_in_memory().unwrap();
    store.set_setting("ai.provider", "openai").unwrap();
    let bytes = store.snapshot().unwrap();
    let mut back = Store::open_from_snapshot(&bytes).unwrap();
    assert_eq!(back.setting("ai.provider").unwrap().as_deref(), Some("openai"));
    // The copy is writable and independent of the original.
    back.set_setting("ai.provider", "off").unwrap();
    assert_eq!(store.setting("ai.provider").unwrap().as_deref(), Some("openai"));
    assert!(Store::open_from_snapshot(b"not a database").is_err());
}

#[test]
fn standalone_catalog_is_separate_and_keeps_time_out_of_the_outbox() {
    let (mut store, remote_task, _) = seeded();
    let project = store.create_local_project("Operations").unwrap();
    let task = store.create_local_task(LOCAL_PROVIDER, project, "Administration").unwrap();
    let mock = store.load_catalog("mock").unwrap();
    assert!(mock.task(remote_task).is_some());
    assert!(mock.project(project).is_none());
    assert!(mock.task(task).is_none());
    let teamwork = store.load_catalog("teamwork").unwrap();
    assert!(teamwork.project(project).is_none());
    assert!(teamwork.task(task).is_none());
    let picker = store.load_catalog(LOCAL_PROVIDER).unwrap();
    assert!(picker.task(remote_task).is_none());
    assert!(picker.is_local_project(project));
    assert!(!picker.task(task).unwrap().pending);
    let project_timer = picker.tasks.iter().find(|t| picker.is_project_timer(t.id)).unwrap().id;

    let mut tracker = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&tracker.start(project_timer, T0).unwrap(), |_| None, AUTO).unwrap();
    let mut store = Store::open_from_snapshot(&store.snapshot().unwrap()).unwrap();
    assert_eq!(store.load_state().unwrap().task_id(), Some(project_timer));
    let switch = tracker.start(remote_task, T0 + 10 * MINUTE).unwrap();
    let local_entry = store.apply(&switch, |_| None, AUTO).unwrap().unwrap();
    let stop = tracker.stop(T0 + 20 * MINUTE).unwrap();
    let remote_entry = store.apply(&stop, label, AUTO).unwrap().unwrap();
    assert_eq!(store.queue(&[local_entry]).unwrap(), 0);
    assert_eq!(store.outbox_len("mock").unwrap(), 1);
    assert_eq!(store.outbox_len(LOCAL_PROVIDER).unwrap(), 0);
    assert!(store.pending_tasks(LOCAL_PROVIDER).unwrap().is_empty());

    assert!(store.change_local_item(LocalItem::Project(project), Some("Internal")).unwrap());
    assert!(store.change_local_item(LocalItem::Task(task), Some("Admin")).unwrap());
    let named_entry = record(&mut store, task, 15, AUTO);
    assert!(store.change_local_item(LocalItem::Task(task), None).unwrap());
    assert!(store.change_local_item(LocalItem::Project(project), None).unwrap());
    let picker = store.load_catalog(LOCAL_PROVIDER).unwrap();
    assert!(picker.project(project).is_none());
    assert!(picker.task(project_timer).is_none());
    assert!(store.load_catalog("mock").unwrap().task(remote_task).is_some());

    let entries = store.recent_sessions(10).unwrap();
    let find = |id| entries.iter().find(|entry| entry.id == id).unwrap();
    let local = find(local_entry);
    assert_eq!(local.provider, LOCAL_PROVIDER);
    assert_eq!(local.status, SubmitStatus::Draft);
    assert_eq!(local.project, "Operations");
    assert_eq!(local.task_name, "");
    assert_eq!(find(named_entry).project, "Internal");
    assert_eq!(find(named_entry).task_name, "Admin");
    assert_eq!(find(remote_entry).status, SubmitStatus::Queued);
}

// ---- Billable -------------------------------------------------------------------

fn submitted_billable(store: &Store) -> bool {
    store.next_submission("mock", T0).unwrap().unwrap().entry.billable
}

#[test]
fn billable_follows_the_task_default_until_set_in_review() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 30, DRAFTS);
    assert!(record_of(&store, id).billable, "unknown default: billable");

    let mut task = rt("t1", "p1", "Design hero", true);
    task.billable = Some(false);
    store.sync_my_tasks("mock", &[task]).unwrap();
    assert!(!record_of(&store, id).billable, "drafts follow the task's default");
    store.sync_my_tasks("mock", &[rt("t1", "p1", "Design hero", true)]).unwrap();
    assert!(!record_of(&store, id).billable, "an unknown default keeps the known one");

    assert!(store.set_billable(id, true, false).unwrap());
    assert!(record_of(&store, id).billable);
    store.queue(&[id]).unwrap();
    assert!(submitted_billable(&store), "the review choice is sent");
}

#[test]
fn changing_billable_on_a_sent_entry_is_an_update() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    assert!(store.set_billable(id, false, false).unwrap());
    assert_eq!(status(&store, id), SubmitStatus::Edited, "staged");
    assert!(store.set_billable(id, true, false).unwrap());
    assert_eq!(status(&store, id), SubmitStatus::Sent, "back in sync");

    store.set_billable(id, false, true).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Resync);
    assert!(!submitted_billable(&store));
    store.mark_sending(id).unwrap();
    store.mark_updated(id, T0).unwrap();

    // The task default changing later doesn't touch what was sent.
    let mut task = rt("t1", "p1", "Design hero", true);
    task.billable = Some(true);
    store.sync_my_tasks("mock", &[task]).unwrap();
    assert!(!record_of(&store, id).billable);
    store.edit_session(id, 30 * MINUTE, "", false).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Sent, "still in sync");

    store.set_billable(id, true, false).unwrap();
    assert!(store.revert(id).unwrap());
    assert!(!record_of(&store, id).billable, "revert restores what the provider has");
}

#[test]
fn local_entries_can_be_non_billable() {
    let mut store = Store::open_in_memory().unwrap();
    let project = store.create_local_project("Operations").unwrap();
    let task = store.create_local_task(LOCAL_PROVIDER, project, "Standup").unwrap();
    let id = record(&mut store, task, 30, AUTO);
    assert!(record_of(&store, id).billable, "billable to start with");
    assert!(store.set_billable(id, false, true).unwrap());
    assert!(!record_of(&store, id).billable);
    assert_eq!(status(&store, id), SubmitStatus::Draft, "nothing to send");
    assert!(edit_entry(&mut store, id, HOUR, "daily", Some(true), true));
    let entry = record_of(&store, id);
    assert_eq!((entry.billable, entry.billable_ms, entry.note.as_str()), (true, HOUR, "daily"));
    assert_eq!(entry.status, SubmitStatus::Draft);
}

#[test]
fn a_local_task_remembers_whether_it_is_billable() {
    let mut store = Store::open_in_memory().unwrap();
    let project = store.create_local_project("Operations").unwrap();
    let task = store.create_local_task(LOCAL_PROVIDER, project, "Standup").unwrap();
    let other = store.create_local_task(LOCAL_PROVIDER, project, "Support").unwrap();
    let old = record(&mut store, task, 30, DRAFTS);
    let id = record(&mut store, task, 30, DRAFTS);

    assert!(store.set_billable(id, false, false).unwrap());
    let new = record(&mut store, task, 30, DRAFTS);
    assert!(!record_of(&store, new).billable, "new entries start as the last choice");
    assert!(record_of(&store, old).billable, "earlier entries stay as they were");
    let elsewhere = record(&mut store, other, 30, DRAFTS);
    assert!(record_of(&store, elsewhere).billable, "other tasks are not affected");

    // From the edit bar too, and only when that is saved.
    assert!(edit_entry(&mut store, new, HOUR, "", Some(true), false));
    assert!(!record_of(&store, id).billable);
    let newest = record(&mut store, task, 30, DRAFTS);
    assert!(record_of(&store, newest).billable);
    store.discard(&[newest], false).unwrap();
    assert!(!store.set_billable(newest, false, false).unwrap(), "restore it first");
    let last = record(&mut store, task, 30, DRAFTS);
    assert!(record_of(&store, last).billable, "a refused change is not remembered");
}

#[test]
fn a_provider_task_keeps_the_provider_default() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 30, DRAFTS);
    assert!(store.set_billable(id, false, false).unwrap());
    let new = record(&mut store, t1, 30, DRAFTS);
    assert!(record_of(&store, new).billable);
}

#[test]
fn an_edit_saves_time_note_and_billable_together() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    // Too short for a submitted entry: none of it is saved.
    assert!(!edit_entry(&mut store, id, 0, "x", Some(false), true));
    let entry = record_of(&store, id);
    assert!(entry.billable && entry.note.is_empty());
    assert_eq!(entry.status, SubmitStatus::Sent);

    assert!(edit_entry(&mut store, id, HOUR, "x", Some(false), false));
    assert_eq!(status(&store, id), SubmitStatus::Edited);
    assert!(edit_entry(&mut store, id, 30 * MINUTE, "", Some(true), false));
    assert_eq!(status(&store, id), SubmitStatus::Sent, "back in sync");
}

#[test]
fn an_edit_that_leaves_billable_alone_keeps_following_the_task() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 30, DRAFTS);
    assert!(edit_entry(&mut store, id, HOUR, "x", None, false));
    let mut task = rt("t1", "p1", "Design hero", true);
    task.billable = Some(false);
    store.sync_my_tasks("mock", &[task]).unwrap();
    assert!(!record_of(&store, id).billable);
}

#[test]
fn a_sent_entry_pins_the_default_it_went_out_with() {
    let (mut store, t1, _) = seeded();
    let mut task = rt("t1", "p1", "Design hero", true);
    task.billable = Some(false);
    store.sync_my_tasks("mock", &[task]).unwrap();
    let id = record(&mut store, t1, 30, DRAFTS);
    store.queue(&[id]).unwrap();
    assert!(!submitted_billable(&store));
    store.mark_sending(id).unwrap();
    store.mark_sent(id, "r1", "acct", T0).unwrap();

    store.sync_my_tasks("mock", &[rt("t1", "p1", "Design hero", true)]).unwrap();
    let mut task = rt("t1", "p1", "Design hero", true);
    task.billable = Some(true);
    store.sync_my_tasks("mock", &[task]).unwrap();
    assert!(!record_of(&store, id).billable, "pinned when sent");
}

// ---- Context awareness ------------------------------------------------------

mod context_awareness {
    use super::*;
    use quarter_core::context::{
        ActivityState, Context, ContextKey, ContextKind, Feedback, Interval, Settled, Target,
    };

    fn host(v: &str) -> ContextKey {
        ContextKey::new(ContextKind::Host, v)
    }

    fn iv(start: Millis, end: Millis, keys: Vec<ContextKey>, target: Option<Target>) -> Interval {
        Interval {
            start,
            end,
            state: ActivityState::Active,
            context: Context {
                app: "com.google.Chrome".into(),
                app_name: "Chrome".into(),
                label: keys.first().map(|k| k.value.clone()).unwrap_or_default(),
                keys,
            },
            suggestion: target,
            confidence: if target.is_some() { 0.6 } else { 0.0 },
            source: Default::default(),
        }
    }

    #[test]
    fn guess_source_round_trips_and_old_rows_are_exact() {
        use quarter_core::context::GuessSource;
        let path = temp_db("guess-source");
        let target = Some(Target::Project(ProjectId(1)));
        let carried = Interval {
            source: GuessSource::Carry,
            ..iv(T0, T0 + MINUTE, vec![host("other.example")], target)
        };
        let source =
            |store: &Store| store.intervals_between("mock", T0, T0 + MINUTE).unwrap()[0].source;
        {
            let mut store = Store::open(&path).unwrap();
            store.save_interval("mock", &carried).unwrap();
            assert_eq!(source(&store), GuessSource::Carry);
            // Recognized after all: the checkpoint replaces the source too.
            let exact = Interval { source: GuessSource::Exact, ..carried.clone() };
            store.save_interval("mock", &exact).unwrap();
            assert_eq!(source(&store), GuessSource::Exact);
            store
                .conn
                .execute_batch(
                    "ALTER TABLE activity_intervals DROP COLUMN guess_source;
                     PRAGMA user_version = 12;",
                )
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(source(&store), GuessSource::Exact);
        let version: i32 =
            store.conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION);
    }

    fn settled(project: u32, start: Millis, end: Millis) -> Settled {
        Settled { project: ProjectId(project), start, end }
    }

    #[test]
    fn settled_reviews_survive_reopening() {
        let path = temp_db("settled");
        let range = settled(1, T0, T0 + HOUR);
        let id = Store::open(&path).unwrap().settle_review("mock", range).unwrap();
        let mut store = Store::open(&path).unwrap();
        let between = |store: &Store, provider, start, end| {
            store.settled_reviews(provider, start, end).unwrap()
        };
        assert_eq!(between(&store, "mock", T0 + MINUTE, T0 + 2 * MINUTE), [range]);
        assert_eq!(between(&store, "mock", T0 + HOUR, T0 + 2 * HOUR), [], "only touching");
        assert_eq!(between(&store, "mock", T0 - HOUR, T0), [], "only touching");
        assert_eq!(between(&store, "other", T0, T0 + HOUR), []);
        store.unsettle_review(id).unwrap();
        assert_eq!(between(&store, "mock", T0, T0 + HOUR), []);
    }

    #[test]
    fn settled_reviews_go_with_the_activity() {
        let mut store = Store::open_in_memory().unwrap();
        let before = T0 + HOUR;
        let old = settled(1, T0, before - 1);
        let kept = settled(1, T0, before);
        store.settle_review("mock", old).unwrap();
        store.settle_review("mock", kept).unwrap();
        store.prune_activity(before).unwrap();
        assert_eq!(store.settled_reviews("mock", 0, Millis::MAX).unwrap(), [kept]);
        store.clear_activity().unwrap();
        assert_eq!(store.settled_reviews("mock", 0, Millis::MAX).unwrap(), []);
    }

    #[test]
    fn restoring_links_undoes_feedback() {
        let mut store = Store::open_in_memory().unwrap();
        let target = Target::Project(ProjectId(1));
        let keys = [host("pinned.example"), host("new.example")];
        store.pin_context("mock", &keys[0], target, T0).unwrap();
        let before = store.context_associations("mock", &keys).unwrap();
        let links = keys.clone().map(|k| (k, target));
        let changes = store.link_feedback("mock", &links, Feedback::Wrong, T0 + 1).unwrap();
        let after = store.context_associations("mock", &keys).unwrap();
        assert_eq!(after.len(), 2);
        assert!(after.iter().all(|a| a.wrong_block && !a.pinned));
        assert_eq!(changes[0].before.as_ref(), Some(&before[0]));
        assert_eq!(changes[1].before, None);
        store.restore_links("mock", &changes).unwrap();
        assert_eq!(store.context_associations("mock", &keys).unwrap(), before);
    }

    #[test]
    fn restoring_links_keeps_newer_changes() {
        let mut store = Store::open_in_memory().unwrap();
        let target = Target::Project(ProjectId(1));
        let keys = [host("pinned.example"), host("forgotten.example")];
        store.context_feedback("mock", &keys, target, Feedback::Confirmed, T0).unwrap();
        let links = keys.clone().map(|k| (k, target));
        let changes = store.link_feedback("mock", &links, Feedback::Wrong, T0 + 1).unwrap();
        store.pin_context("mock", &keys[0], target, T0 + 2).unwrap();
        store.forget_context("mock", &keys[1]).unwrap();
        store.restore_links("mock", &changes).unwrap();
        let rows = store.context_associations("mock", &keys).unwrap();
        assert_eq!(rows.len(), 1, "what was forgotten since stays forgotten");
        assert!(rows[0].pinned);
    }

    #[test]
    fn migrates_v13_to_v14() {
        let path = temp_db("v13");
        Store::open(&path)
            .unwrap()
            .conn
            .execute_batch("DROP TABLE review_settled; PRAGMA user_version = 13;")
            .unwrap();
        let mut store = Store::open(&path).unwrap();
        let version: i32 =
            store.conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let range = settled(1, T0, T0 + HOUR);
        store.settle_review("mock", range).unwrap();
        assert_eq!(store.settled_reviews("mock", T0, T0 + HOUR).unwrap(), [range]);
    }

    #[test]
    fn migration_creates_empty_tables() {
        let store = Store::open_in_memory().unwrap();
        assert!(store.all_context_associations("mock").unwrap().is_empty());
        assert_eq!(store.activity_count().unwrap(), 0);
        assert!(store.context_exclusions().unwrap().is_empty());
    }

    #[test]
    fn confirmations_create_and_observations_only_reinforce() {
        let (mut store, t1, p1) = seeded();
        let keys = [host("wsp.local")];
        // Observing alone never creates an association.
        store.context_feedback("mock", &keys, Target::Project(p1), Feedback::Observed, T0).unwrap();
        assert!(store.context_associations("mock", &keys).unwrap().is_empty());
        store.context_feedback("mock", &keys, Target::Task(t1), Feedback::Confirmed, T0).unwrap();
        store
            .context_feedback("mock", &keys, Target::Task(t1), Feedback::Confirmed, T0 + 1)
            .unwrap();
        store
            .context_feedback("mock", &keys, Target::Task(t1), Feedback::Observed, T0 + 2)
            .unwrap();
        store
            .context_feedback("mock", &keys, Target::Task(t1), Feedback::Rejected, T0 + 3)
            .unwrap();
        let a = &store.context_associations("mock", &keys).unwrap()[0];
        assert_eq!((a.positive, a.observations, a.negative), (2, 1, 1));
        assert_eq!(a.last_confirmed, Some(T0 + 1));
        assert_eq!(a.last_seen, T0 + 3);
        // Scoped by provider.
        assert!(store.context_associations("teamwork", &keys).unwrap().is_empty());
    }

    #[test]
    fn several_targets_per_context_and_pins() {
        let (mut store, t1, p1) = seeded();
        let k = host("wsp.local");
        store
            .context_feedback(
                "mock",
                std::slice::from_ref(&k),
                Target::Task(t1),
                Feedback::Confirmed,
                T0,
            )
            .unwrap();
        store.pin_context("mock", &k, Target::Project(p1), T0 + 5).unwrap();
        let rows = store.all_context_associations("mock").unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].association.pinned, "pinned first");
        assert_eq!(rows[0].association.target, Target::Project(p1));
        assert!(store.set_association_pinned(rows[0].id, false, T0 + 6).unwrap());
        assert!(store.forget_association(rows[1].id).unwrap());
        assert_eq!(store.all_context_associations("mock").unwrap().len(), 1);
        assert_eq!(store.forget_context("mock", &k).unwrap(), 1);
        assert!(store.all_context_associations("mock").unwrap().is_empty());
    }

    #[test]
    fn exclusions_remove_what_was_learned_and_recorded() {
        let (mut store, _, p1) = seeded();
        let keys = [
            ContextKey::new(ContextKind::Path, "app.bank.com/accounts"),
            ContextKey::new(ContextKind::Host, "app.bank.com"),
        ];
        let other = [host("wsp.local")];
        store
            .context_feedback("mock", &keys, Target::Project(p1), Feedback::Confirmed, T0)
            .unwrap();
        store
            .context_feedback("mock", &other, Target::Project(p1), Feedback::Confirmed, T0)
            .unwrap();
        store.save_interval("mock", &iv(T0, T0 + MINUTE, keys.to_vec(), None)).unwrap();
        store
            .save_interval("mock", &iv(T0 + MINUTE, T0 + 2 * MINUTE, other.to_vec(), None))
            .unwrap();
        store.add_exclusion(ExclusionKind::Host, " Bank.com ").unwrap();
        assert_eq!(store.context_exclusions().unwrap().hosts, ["bank.com"]);
        let left = store.all_context_associations("mock").unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].association.key, other[0]);
        assert_eq!(store.activity_count().unwrap(), 1);
        assert!(store.remove_exclusion(ExclusionKind::Host, "bank.com").unwrap());
        assert!(store.context_exclusions().unwrap().is_empty());
    }

    #[test]
    fn intervals_checkpoint_by_start_and_prune_by_retention() {
        let (mut store, t1, _) = seeded();
        let keys = vec![host("wsp.local")];
        let mut a = iv(T0, T0 + MINUTE, keys.clone(), Some(Target::Task(t1)));
        store.save_interval("mock", &a).unwrap();
        a.end = T0 + 5 * MINUTE;
        store.save_interval("mock", &a).unwrap(); // a checkpoint replaces
        store.save_interval("mock", &iv(T0 + 5 * MINUTE, T0 + 9 * MINUTE, vec![], None)).unwrap();
        assert_eq!(store.activity_count().unwrap(), 2);
        let got = store.intervals_between("mock", T0, T0 + HOUR).unwrap();
        assert_eq!(got[0], a);
        // Another provider's ids are not suggestions there.
        let other = store.intervals_between("teamwork", T0, T0 + HOUR).unwrap();
        assert_eq!(other[0].suggestion, None);
        assert_eq!(
            store.recent_context_keys(T0, T0 + HOUR).unwrap(),
            [(keys[0].clone(), 5 * MINUTE)]
        );
        assert_eq!(store.prune_activity(T0 + 6 * MINUTE).unwrap(), 1);
        assert_eq!(store.clear_activity().unwrap(), 1);
    }

    #[test]
    fn task_usage_counts_recent_sessions() {
        let (mut store, t1, _) = seeded();
        let mut tracker = Tracker::new(TrackerConfig::default(), TimerState::Idle);
        for start in [T0, T0 + 10 * HOUR] {
            let c = tracker.start(t1, start).unwrap();
            store.apply(&c, label, DRAFTS).unwrap();
            let c = tracker.stop(start + HOUR).unwrap();
            store.apply(&c, label, DRAFTS).unwrap();
        }
        let usage = store.task_usage("mock", T0 + HOUR).unwrap();
        assert_eq!(usage[&t1].count, 1);
        assert_eq!(usage[&t1].last_used, T0 + 10 * HOUR);
    }
}

#[test]
fn tracked_context_sessions_follow_provider_moves_and_discard() {
    let (mut store, task, _) = seeded();
    let id = record(&mut store, task, 60, DRAFTS);
    assert_eq!(store.context_tracked_sessions("mock", T0).unwrap().len(), 1);
    assert!(store.context_tracked_sessions("elsewhere", T0).unwrap().is_empty());
    store.conn.execute("UPDATE tasks SET active = 0 WHERE id = ?1", [task.0]).unwrap();
    assert_eq!(store.context_tracked_sessions("mock", T0).unwrap()[0].0, task);
    store.conn.execute("UPDATE sessions SET status = 'discarded' WHERE id = ?1", [id]).unwrap();
    assert!(store.context_tracked_sessions("mock", T0).unwrap().is_empty());
    store.conn.execute("UPDATE sessions SET status = 'superseded' WHERE id = ?1", [id]).unwrap();
    assert!(store.context_tracked_sessions("mock", T0).unwrap().is_empty());
}

#[test]
fn migrate_context_v11_and_cache_revision() {
    let path = temp_db("context-v12");
    {
        let mut store = Store::open(&path).unwrap();
        let key = quarter_core::context::ContextKey::new(
            quarter_core::context::ContextKind::Host,
            "legacy.example",
        );
        store
            .context_feedback(
                "mock",
                &[key],
                quarter_core::context::Target::Project(ProjectId(1)),
                quarter_core::context::Feedback::Wrong,
                T0,
            )
            .unwrap();
        store.conn.execute_batch("DROP TRIGGER IF EXISTS context_revision_sessions_INSERT;
DROP TRIGGER IF EXISTS context_revision_sessions_UPDATE;
DROP TRIGGER IF EXISTS context_revision_sessions_DELETE;
DROP TRIGGER IF EXISTS context_revision_active_timer_INSERT;
DROP TRIGGER IF EXISTS context_revision_active_timer_UPDATE;
DROP TRIGGER IF EXISTS context_revision_active_timer_DELETE;
DROP TRIGGER IF EXISTS context_revision_context_forget_INSERT;
DROP TRIGGER IF EXISTS context_revision_context_forget_UPDATE;
DROP TRIGGER IF EXISTS context_revision_context_forget_DELETE;
DROP TRIGGER IF EXISTS context_revision_context_exclusions_INSERT;
DROP TRIGGER IF EXISTS context_revision_context_exclusions_UPDATE;
DROP TRIGGER IF EXISTS context_revision_context_exclusions_DELETE;
DROP TRIGGER IF EXISTS context_revision_settings_INSERT;
DROP TRIGGER IF EXISTS context_revision_settings_UPDATE;
DROP TRIGGER IF EXISTS context_revision_settings_DELETE;
DROP TABLE context_forget; DROP TABLE context_revision; ALTER TABLE context_associations DROP COLUMN wrong_block; ALTER TABLE activity_intervals DROP COLUMN guess_source; PRAGMA user_version=11;").unwrap();
    }
    let mut store = Store::open(&path).unwrap();
    assert!(store.all_context_associations("mock").unwrap()[0].association.wrong_block);
    assert!(store.context_cutoffs("mock").unwrap().is_empty());
    let revision = store.context_revision().unwrap();
    store.clear_activity().unwrap();
    assert!(store.context_revision().unwrap() > revision);
    let key = quarter_core::context::ContextKey::new(
        quarter_core::context::ContextKind::Host,
        "studio.example",
    );
    store.forget_time("mock", Some(&key), None, T0).unwrap();
    assert_eq!(store.context_cutoffs("mock").unwrap()[0].at, T0);
    assert!(store.context_cutoffs("elsewhere").unwrap().is_empty());
}

#[test]
fn tracked_learning_mutations_and_exclusion_are_persistent() {
    use quarter_core::context::{
        ActivityState, Context, ContextKey, ContextKind, Feedback, Interval, Target,
    };
    let (mut store, _, project) = seeded();
    let key = ContextKey::new(ContextKind::Host, "studio.example");
    let target = Target::Project(project);
    store
        .context_feedback("mock", std::slice::from_ref(&key), target, Feedback::Rejected, T0)
        .unwrap();
    let a = store.context_associations("mock", std::slice::from_ref(&key)).unwrap();
    assert_eq!(a[0].negative, 1);
    assert!(!a[0].wrong_block);
    let iv = Interval {
        start: T0,
        end: T0 + HOUR,
        state: ActivityState::Active,
        context: Context { keys: vec![key.clone()], ..Context::default() },
        suggestion: None,
        confidence: 0.0,
        source: Default::default(),
    };
    let revision = store.context_revision().unwrap();
    store.save_interval("mock", &iv).unwrap();
    assert_eq!(store.context_revision().unwrap(), revision);
    store.add_exclusion(ExclusionKind::Host, "studio.example").unwrap();
    assert!(store.context_revision().unwrap() > revision);
    store.remove_exclusion(ExclusionKind::Host, "studio.example").unwrap();
    assert!(store.intervals_between("mock", T0, T0 + HOUR).unwrap().is_empty());
    store
        .context_feedback("mock", std::slice::from_ref(&key), target, Feedback::Wrong, T0)
        .unwrap();
    let row = store.all_context_associations("mock").unwrap().remove(0);
    assert!(row.association.wrong_block);
    store.forget_association(row.id).unwrap();
    assert!(store.context_cutoffs("mock").unwrap()[0].at >= T0);
    assert!(store.context_associations("mock", &[key]).unwrap().is_empty());
}

#[test]
fn wrong_forget_covers_companion_keys_and_gone_sessions() {
    use quarter_core::context::{
        ActivityState, Context, ContextKey, ContextKind, Feedback, Interval, Target,
    };
    let (mut store, task, project) = seeded();
    let id = record(&mut store, task, 60, DRAFTS);
    for status in ["superseded", "discarded", "marked_delete", "delete", "deleting"] {
        store
            .conn
            .execute("UPDATE sessions SET status=?1 WHERE id=?2", rusqlite::params![status, id])
            .unwrap();
        assert!(store.context_tracked_sessions("mock", 0).unwrap().is_empty());
    }
    let moved_project = store.create_local_project("New studio").unwrap();
    let moved_task = store.create_local_task("local", moved_project, "Design").unwrap();
    store.conn.execute("UPDATE sessions SET status='superseded' WHERE id=?1", [id]).unwrap();
    store.conn.execute("INSERT INTO sessions (task_id,task_name,project,client,started_at,ended_at,actual_ms,rounded_ms,end_reason,provider,status)
        SELECT ?1,task_name,project,client,started_at,ended_at,actual_ms,rounded_ms,end_reason,provider,'draft' FROM sessions WHERE id=?2",rusqlite::params![moved_task.0,id]).unwrap();
    let spans = store.context_tracked_sessions("mock", 0).unwrap();
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].1, moved_project);
    let host = ContextKey::new(ContextKind::Host, "studio.example");
    let path = ContextKey::new(ContextKind::Path, "studio.example/design");
    let iv = Interval {
        start: T0,
        end: T0 + HOUR,
        state: ActivityState::Active,
        context: Context { keys: vec![host.clone(), path.clone()], ..Context::default() },
        suggestion: None,
        confidence: 0.0,
        source: Default::default(),
    };
    store.save_interval("mock", &iv).unwrap();
    store.context_feedback("mock", &[path], Target::Project(project), Feedback::Wrong, T0).unwrap();
    let row = store.all_context_associations("mock").unwrap().remove(0);
    store.forget_association(row.id).unwrap();
    assert!(store.context_cutoffs("mock").unwrap().iter().any(|c| c.key.as_ref() == Some(&host)));
    store.add_exclusion(ExclusionKind::Host, "studio.example").unwrap();
    assert!(store.context_cutoffs("mock").unwrap().is_empty());
}

#[test]
#[ignore = "SQL and derivation timing"]
fn tracked_rebuild_with_sql_timing() {
    use quarter_core::context::{
        ActivityState, Context, ContextKey, ContextKind, Interval, TrackedSpan,
    };
    let (mut store, task, _) = seeded();
    for i in 0..600 {
        store.conn.execute("INSERT INTO sessions (task_id,task_name,project,client,started_at,ended_at,actual_ms,rounded_ms,end_reason,provider,status) VALUES (?1,'Design','Studio','Example',?2,?3,?4,?4,'manual','mock','draft')",rusqlite::params![task.0,T0+i*18*MINUTE,T0+(i*18+17)*MINUTE,17*MINUTE]).unwrap();
    }
    for i in 0..10500 {
        store
            .save_interval(
                "mock",
                &Interval {
                    start: T0 + i * MINUTE,
                    end: T0 + (i + 1) * MINUTE,
                    state: ActivityState::Active,
                    context: Context {
                        keys: vec![
                            ContextKey::new(ContextKind::Host, "studio.example"),
                            ContextKey::new(ContextKind::Path, "studio.example/design"),
                            ContextKey::new(ContextKind::Workspace, "studio"),
                        ],
                        ..Context::default()
                    },
                    suggestion: None,
                    confidence: 0.0,
                    source: Default::default(),
                },
            )
            .unwrap();
    }
    let start = std::time::Instant::now();
    let intervals = store.intervals_between("mock", T0, T0 + 11000 * MINUTE).unwrap();
    let spans: Vec<_> = store
        .context_tracked_sessions("mock", T0)
        .unwrap()
        .into_iter()
        .map(|(task, project, start, end)| TrackedSpan { task, project, start, end })
        .collect();
    let result = quarter_core::context::tracked::derive(&intervals, &spans, T0 + 11000 * MINUTE);
    eprintln!("SQL + parsing + rebuild: {:?}, {} totals", start.elapsed(), result.len());
    assert_eq!(result.len(), 3);
}

#[test]
fn v12_migration_blocks_only_rejections_that_confirmations_do_not_outweigh() {
    let path = temp_db("context-v12-outweighed");
    {
        let store = Store::open(&path).unwrap();
        for (value, positive) in [("outweighed.example", 4), ("wrong.example", 3)] {
            store
                .conn
                .execute(
                    "INSERT INTO context_associations (provider, kind, value, target_kind,
                         target_id, positive, negative, observations, last_seen, pinned)
                     VALUES ('mock', 'host', ?1, 'project', 1, ?2, 3, 0, ?3, 0)",
                    rusqlite::params![value, positive, T0],
                )
                .unwrap();
        }
        for table in
            ["sessions", "active_timer", "context_forget", "context_exclusions", "settings"]
        {
            for op in ["INSERT", "UPDATE", "DELETE"] {
                store
                    .conn
                    .execute_batch(&format!("DROP TRIGGER IF EXISTS context_revision_{table}_{op}"))
                    .unwrap();
            }
        }
        store
            .conn
            .execute_batch(
                "DROP TABLE context_forget; DROP TABLE context_revision;
                 ALTER TABLE context_associations DROP COLUMN wrong_block;
                 ALTER TABLE activity_intervals DROP COLUMN guess_source;
                 PRAGMA user_version = 11;",
            )
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let blocked: Vec<_> = store
        .all_context_associations("mock")
        .unwrap()
        .into_iter()
        .filter(|r| r.association.wrong_block)
        .map(|r| r.association.key.value)
        .collect();
    assert_eq!(blocked, ["wrong.example"]);
}

mod tracked_learning {
    use super::*;
    use quarter_core::context::{
        ActivityState, Context, ContextKey, ContextKind, Feedback, Interval, Target,
    };

    fn host() -> ContextKey {
        ContextKey::new(ContextKind::Host, "studio.example")
    }

    fn path() -> ContextKey {
        ContextKey::new(ContextKind::Path, "studio.example/design")
    }

    fn active(start: Millis, keys: &[ContextKey]) -> Interval {
        Interval {
            start,
            end: start + MINUTE,
            state: ActivityState::Active,
            context: Context { keys: keys.to_vec(), ..Context::default() },
            suggestion: None,
            confidence: 0.0,
            source: Default::default(),
        }
    }

    #[test]
    fn forgetting_a_wrong_row_writes_each_companion_key_once() {
        let (mut store, _, project) = seeded();
        for i in 0..5 {
            store.save_interval("mock", &active(T0 + i * MINUTE, &[host(), path()])).unwrap();
        }
        store
            .context_feedback("mock", &[path()], Target::Project(project), Feedback::Wrong, T0)
            .unwrap();
        let row = store.all_context_associations("mock").unwrap().remove(0);
        let before = store.context_revision().unwrap();
        assert!(store.forget_association(row.id).unwrap());
        assert_eq!(store.context_revision().unwrap() - before, 2, "one write per key");
        assert_eq!(store.context_cutoffs("mock").unwrap().len(), 2);
    }

    #[test]
    fn forgetting_a_task_row_stores_no_cutoff() {
        let (mut store, task, _) = seeded();
        store
            .context_feedback("mock", &[host()], Target::Task(task), Feedback::Confirmed, T0)
            .unwrap();
        let row = store.all_context_associations("mock").unwrap().remove(0);
        assert!(store.forget_association(row.id).unwrap());
        let n: i64 =
            store.conn.query_row("SELECT COUNT(*) FROM context_forget", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn pruning_a_cutoff_keeps_cached_totals() {
        let (mut store, ..) = seeded();
        store.forget_time("mock", Some(&host()), None, T0).unwrap();
        let before = (store.context_revision().unwrap(), store.context_privacy_revision().unwrap());
        store.prune_activity(T0 + HOUR).unwrap();
        assert!(store.context_cutoffs("mock").unwrap().is_empty());
        let after = (store.context_revision().unwrap(), store.context_privacy_revision().unwrap());
        assert_eq!(after, before);
    }

    #[test]
    fn clearing_activity_removes_site_names_from_cutoffs() {
        let (mut store, ..) = seeded();
        store.save_interval("mock", &active(T0, &[host()])).unwrap();
        store.forget_time("mock", Some(&host()), None, T0).unwrap();
        store.forget_time("", None, None, T0).unwrap();
        let privacy = store.context_privacy_revision().unwrap();
        assert_eq!(store.clear_activity().unwrap(), 1);
        assert!(store.context_privacy_revision().unwrap() > privacy);
        let left = store.context_cutoffs("mock").unwrap();
        assert!(left.iter().all(|c| c.key.is_none()), "no identifiers are left");
    }

    #[test]
    fn moving_a_sent_session_teaches_only_the_new_project() {
        let (mut store, task, _) = seeded();
        let id = sent(&mut store, task, 60);
        let project = store.create_local_project("New studio").unwrap();
        let other = store.create_local_task("local", project, "Design").unwrap();
        store.apply_edit(&edit_input(&[id], &[piece(other, 0, 60, &[id])])).unwrap().unwrap();
        assert_eq!(status(&store, id), SubmitStatus::MarkedDelete);
        let spans = store.context_tracked_sessions("mock", 0).unwrap();
        assert_eq!(spans.iter().map(|s| (s.0, s.1)).collect::<Vec<_>>(), [(other, project)]);
    }
}

#[test]
fn last_tracked_end_ignores_gone_sessions_and_caps_at_now() {
    let (mut store, task, _) = seeded();
    let now = T0 + 10 * HOUR;
    assert_eq!(store.last_tracked_end(now).unwrap(), None);
    record(&mut store, task, 30, DRAFTS);
    let id = record(&mut store, task, 60, NewSessions::drafts("elsewhere"));
    assert_eq!(store.last_tracked_end(now).unwrap(), Some(T0 + HOUR), "any provider");
    assert_eq!(store.last_tracked_end(T0 + 45 * MINUTE).unwrap(), Some(T0 + 45 * MINUTE));
    for status in SubmitStatus::ALL.into_iter().filter(|s| s.gone()) {
        store
            .conn
            .execute("UPDATE sessions SET status = ?1 WHERE id = ?2", params![status.as_str(), id])
            .unwrap();
        assert_eq!(store.last_tracked_end(now).unwrap(), Some(T0 + 30 * MINUTE), "{status:?}");
    }
}

/// Task 1 from T0, switched to task 2 as of an hour later. Returns the
/// recorded session of task 1.
fn switched(store: &mut Store, new: NewSessions<'_>) -> i64 {
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(TaskId(1), T0).unwrap(), label, new).unwrap();
    store.apply(&t.start(TaskId(2), T0 + HOUR).unwrap(), label, new).unwrap().unwrap()
}

#[test]
fn undoing_a_switch_rejoins_an_untouched_session() {
    let from = ActiveTimer { task_id: TaskId(1), started_at: T0 };
    for new in [DRAFTS, AUTO] {
        let mut store = Store::open_in_memory().unwrap();
        let id = switched(&mut store, new);
        assert_eq!(store.undo_switch(Some(id), from, T0 + HOUR).unwrap(), from);
        assert_eq!(store.load_state().unwrap(), TimerState::Running(from));
        assert_eq!(store.session_count().unwrap(), 0);
    }
    // The first part was too short to be recorded.
    let mut store = Store::open_in_memory().unwrap();
    assert_eq!(store.undo_switch(None, from, T0 + 1).unwrap(), from);
}

#[test]
fn undoing_a_switch_keeps_a_session_that_was_changed_or_sent() {
    let from = ActiveTimer { task_id: TaskId(1), started_at: T0 };
    for change in [
        "note = 'Header'",
        "billable_ms = 60000",
        "billable = 0",
        "status = 'sending'",
        "status = 'sent', remote_id = '9'",
        "status = 'queued', attempts = 1",
        "status = 'discarded'",
    ] {
        let mut store = Store::open_in_memory().unwrap();
        let id = switched(&mut store, DRAFTS);
        store.conn.execute(&format!("UPDATE sessions SET {change}"), []).unwrap();
        let resumed = ActiveTimer { started_at: T0 + HOUR, ..from };
        assert_eq!(store.undo_switch(Some(id), from, T0 + HOUR).unwrap(), resumed, "{change}");
        assert_eq!(store.load_state().unwrap(), TimerState::Running(resumed));
        assert_eq!(store.session_count().unwrap(), 1, "{change}");
    }
}

// ---- Undo and redo of edits that reached the provider --------------------------

/// The provider's side: entry id → (task, start in minutes from `T0`, minutes).
#[derive(Default)]
struct Remote {
    entries: std::collections::BTreeMap<String, (String, i64, i64)>,
    logged: usize,
}

impl Remote {
    fn put(&mut self, id: &str, e: &quarter_core::TimeEntry) {
        let start = (e.started_at - T0) / MINUTE;
        self.entries.insert(id.into(), (e.task_id.clone(), start, e.minutes));
    }

    /// Answers one request as the app does.
    fn step(&mut self, store: &mut Store) -> bool {
        let Some(sub) = store.next_submission("mock", T0).unwrap() else { return false };
        assert!(store.mark_sending(sub.session_id).unwrap());
        match sub.action {
            SubmitAction::Log { .. } => {
                self.logged += 1;
                let id = format!("r{}", self.logged);
                self.put(&id, &sub.entry);
                store.mark_sent(sub.session_id, &id, "acct", T0).unwrap();
            }
            SubmitAction::Update(id) => {
                assert!(self.entries.contains_key(&id), "update of a missing entry {id}");
                self.put(&id, &sub.entry);
                store.mark_updated(sub.session_id, T0).unwrap();
            }
            SubmitAction::Delete(id) => {
                self.entries.remove(&id);
                store.mark_deleted(sub.session_id).unwrap();
            }
        }
        true
    }

    fn sync(&mut self, store: &mut Store) {
        while self.step(store) {}
    }

    /// (start, minutes) of every entry, in order.
    fn spans(&self) -> Vec<(i64, i64)> {
        let mut v: Vec<_> = self.entries.values().map(|(_, s, m)| (*s, *m)).collect();
        v.sort_unstable();
        v
    }
}

fn draft_span(store: &mut Store, task: TaskId, from: i64, minutes: i64) -> i64 {
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    let start = T0 + from * MINUTE;
    store.apply(&t.start(task, start).unwrap(), label, DRAFTS).unwrap();
    store.apply(&t.stop(start + minutes * MINUTE).unwrap(), label, DRAFTS).unwrap().unwrap()
}

/// (start, status) of every visible session, in order.
fn visible(store: &Store) -> Vec<(i64, SubmitStatus)> {
    let rows = store.recent_sessions(50).unwrap();
    rows.iter().rev().map(|s| ((s.started_at - T0) / MINUTE, s.status)).collect()
}

fn submit_edit(store: &mut Store, from: i64) {
    let id = created_at(store, from).id;
    store.queue(&store.with_edit_siblings(&[id]).unwrap()).unwrap();
}

const FIVE: [(i64, i64); 5] = [(0, 30), (30, 30), (60, 30), (90, 30), (120, 30)];

/// Five entries merged into one; `sent` before the merge.
fn merged_five(store: &mut Store, remote: &mut Remote, t: TaskId, sent: bool) -> Vec<i64> {
    let ids: Vec<i64> = FIVE.iter().map(|&(s, m)| draft_span(store, t, s, m)).collect();
    if sent {
        store.queue(&ids).unwrap();
        remote.sync(store);
    }
    store.apply_edit(&edit_input(&ids, &[piece(t, 0, 150, &ids)])).unwrap().unwrap();
    ids
}

#[test]
fn a_synced_merge_can_be_undone_and_redone_repeatedly() {
    for sent in [true, false] {
        let (mut store, t1, _) = seeded();
        let mut remote = Remote::default();
        let ids = merged_five(&mut store, &mut remote, t1, sent);
        submit_edit(&mut store, 0);
        remote.sync(&mut store);
        assert_eq!(remote.spans(), [(0, 150)]);

        for _ in 0..3 {
            assert!(matches!(store.undo_last_edit(T0).unwrap(), Undo::Undone(_)));
            remote.sync(&mut store);
            assert_eq!(remote.spans(), FIVE, "sent before: {sent}");
            assert_eq!(visible(&store), FIVE.map(|(s, _)| (s, SubmitStatus::Sent)));
            assert!(ids.iter().all(|id| status(&store, *id) == SubmitStatus::Sent));

            assert!(matches!(store.redo_last_edit().unwrap(), Undo::Redone(_)));
            remote.sync(&mut store);
            assert_eq!(remote.spans(), [(0, 150)]);
            assert_eq!(visible(&store), [(0, SubmitStatus::Sent)]);
        }
        assert_eq!(store.redo_last_edit().unwrap(), Undo::Nothing);
    }
}

#[test]
fn undo_and_redo_between_any_two_requests_leave_no_duplicates() {
    // Undo after `a` requests of the merge, redo after `b` of the undo.
    for a in 0..=5 {
        for b in 0..=6 {
            let (mut store, t1, _) = seeded();
            let mut remote = Remote::default();
            merged_five(&mut store, &mut remote, t1, true);
            submit_edit(&mut store, 0);
            (0..a).for_each(|_| _ = remote.step(&mut store));
            assert!(matches!(store.undo_last_edit(T0).unwrap(), Undo::Undone(_)), "{a} {b}");
            (0..b).for_each(|_| _ = remote.step(&mut store));
            assert!(matches!(store.redo_last_edit().unwrap(), Undo::Redone(_)), "{a} {b}");
            remote.sync(&mut store);
            assert_eq!(remote.spans(), [(0, 150)], "{a} {b}");
            store.undo_last_edit(T0).unwrap();
            remote.sync(&mut store);
            assert_eq!(remote.spans(), FIVE, "{a} {b}");
        }
    }
}

#[test]
fn a_synced_split_and_a_synced_move_can_be_undone_and_redone() {
    let (mut store, t1, _) = seeded();
    let t2 =
        store.load_catalog("mock").unwrap().tasks.iter().find(|t| t.name == "Copy").unwrap().id;
    let mut remote = Remote::default();
    let id = draft_span(&mut store, t1, 0, 60);
    store.queue(&[id]).unwrap();
    remote.sync(&mut store);
    let before = remote.entries.clone();
    let created = [piece(t1, 0, 30, &[id]), piece(t2, 30, 60, &[id])];
    store.apply_edit(&edit_input(&[id], &created)).unwrap().unwrap();
    submit_edit(&mut store, 0);
    remote.sync(&mut store);
    let tasks = |r: &Remote| r.entries.values().cloned().collect::<Vec<_>>();
    let after = tasks(&remote);
    assert_eq!(after.len(), 2);

    store.undo_last_edit(T0).unwrap();
    remote.sync(&mut store);
    assert_eq!(remote.entries, before, "the same remote entry, as it was");
    assert_eq!(visible(&store), [(0, SubmitStatus::Sent)], "the deleted half is hidden");
    store.redo_last_edit().unwrap();
    remote.sync(&mut store);
    assert_eq!(tasks(&remote), after);
}

#[test]
fn undoing_an_unsubmitted_edit_sends_nothing_and_redo_stages_it_again() {
    let (mut store, t1, _) = seeded();
    let mut remote = Remote::default();
    merged_five(&mut store, &mut remote, t1, true);
    let staged = visible(&store);
    store.undo_last_edit(T0).unwrap();
    assert_eq!(visible(&store), FIVE.map(|(s, _)| (s, SubmitStatus::Sent)));
    assert_eq!(store.outbox_len("mock").unwrap(), 0);
    store.redo_last_edit().unwrap();
    assert_eq!(visible(&store), staged);
    assert_eq!(store.outbox_len("mock").unwrap(), 0);
}

#[test]
fn undo_waits_for_a_request_in_flight() {
    let (mut store, t1, _) = seeded();
    let mut remote = Remote::default();
    merged_five(&mut store, &mut remote, t1, true);
    submit_edit(&mut store, 0);
    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    store.mark_sending(sub.session_id).unwrap();
    assert!(matches!(store.undo_last_edit(T0).unwrap(), Undo::Blocked(_)));
    // The answer never came: the update may have landed, so undo sends the
    // original values rather than assuming the old ones are still there.
    remote.put("r1", &sub.entry);
    store.mark_retry(sub.session_id, "timeout", T0, true).unwrap();
    assert!(matches!(store.undo_last_edit(T0).unwrap(), Undo::Undone(_)));
    remote.sync(&mut store);
    assert_eq!(remote.spans(), FIVE);

    // A deletion that may have landed has to be settled first.
    store.redo_last_edit().unwrap();
    remote.step(&mut store);
    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert!(matches!(sub.action, SubmitAction::Delete(_)));
    store.mark_sending(sub.session_id).unwrap();
    store.mark_retry(sub.session_id, "timeout", T0, true).unwrap();
    assert!(matches!(store.undo_last_edit(T0).unwrap(), Undo::Blocked(_)));
    remote.sync(&mut store);
    assert!(matches!(store.undo_last_edit(T0).unwrap(), Undo::Undone(_)));
    remote.sync(&mut store);
    assert_eq!(remote.spans(), FIVE);
}

#[test]
fn undo_sends_the_originals_when_the_submitted_result_was_edited_again() {
    let (mut store, t1, _) = seeded();
    let mut remote = Remote::default();
    merged_five(&mut store, &mut remote, t1, true);
    submit_edit(&mut store, 0);
    remote.sync(&mut store);
    let merged = created_at(&store, 0).id;
    store.edit_session(merged, HOUR, "later", false).unwrap();
    assert_eq!(status(&store, merged), SubmitStatus::Edited);
    store.undo_last_edit(T0).unwrap();
    remote.sync(&mut store);
    assert_eq!(remote.spans(), FIVE);
}

#[test]
fn chained_edits_undo_and_redo_in_order_and_a_new_edit_ends_redo() {
    let (mut store, t1, _) = seeded();
    let mut remote = Remote::default();
    let ids: Vec<i64> = FIVE[..3].iter().map(|&(s, m)| draft_span(&mut store, t1, s, m)).collect();
    store.queue(&ids).unwrap();
    remote.sync(&mut store);
    store.apply_edit(&edit_input(&ids[..2], &[piece(t1, 0, 60, &ids[..2])])).unwrap().unwrap();
    submit_edit(&mut store, 0);
    remote.sync(&mut store);
    let pair = [created_at(&store, 0).id, ids[2]];
    store.apply_edit(&edit_input(&pair, &[piece(t1, 0, 90, &pair)])).unwrap().unwrap();
    submit_edit(&mut store, 0);
    remote.sync(&mut store);

    let steps: [&[(i64, i64)]; 3] = [&[(0, 90)], &[(0, 60), (60, 30)], &FIVE[..3]];
    for want in &steps[1..] {
        store.undo_last_edit(T0).unwrap();
        remote.sync(&mut store);
        assert_eq!(remote.spans(), *want);
    }
    for want in [steps[1], steps[0]] {
        store.redo_last_edit().unwrap();
        remote.sync(&mut store);
        assert_eq!(remote.spans(), want);
    }
    store.undo_last_edit(T0).unwrap();
    store.undo_last_edit(T0).unwrap();
    // Undone while its reversal is still queued, then edited differently.
    remote.sync(&mut store);
    store.apply_edit(&edit_input(&ids[1..], &[piece(t1, 30, 90, &ids[1..])])).unwrap().unwrap();
    assert_eq!(store.redo_last_edit().unwrap(), Undo::Nothing);
    store.undo_last_edit(T0).unwrap();
    remote.sync(&mut store);
    assert_eq!(remote.spans(), FIVE[..3]);
}

#[test]
fn after_undo_restored_drafts_are_submitted_one_by_one() {
    let (mut store, t1, _) = seeded();
    let mut remote = Remote::default();
    let ids = merged_five(&mut store, &mut remote, t1, false);
    store.undo_last_edit(T0).unwrap();
    assert_eq!(store.with_edit_siblings(&ids[..1]).unwrap(), ids[..1]);
    store.queue(&ids[..1]).unwrap();
    remote.sync(&mut store);
    // Redo takes over what was sent meanwhile instead of logging it twice.
    store.redo_last_edit().unwrap();
    submit_edit(&mut store, 0);
    remote.sync(&mut store);
    assert_eq!(remote.spans(), [(0, 150)]);
}

#[test]
fn a_merge_synced_by_an_older_version_can_be_undone() {
    let (mut store, t1, _) = seeded();
    let mut remote = Remote::default();
    merged_five(&mut store, &mut remote, t1, true);
    submit_edit(&mut store, 0);
    remote.sync(&mut store);
    // Versions up to 0.4.1 showed originals deleted remotely as discarded.
    store
        .conn
        .execute(
            "UPDATE sessions SET status = 'discarded'
             WHERE superseded_by IS NOT NULL AND prev_remote_id IS NULL",
            [],
        )
        .unwrap();
    assert_eq!(visible(&store).len(), 5);
    assert!(matches!(store.undo_last_edit(T0).unwrap(), Undo::Undone(_)));
    remote.sync(&mut store);
    assert_eq!(remote.spans(), FIVE);
    store.redo_last_edit().unwrap();
    remote.sync(&mut store);
    assert_eq!(remote.spans(), [(0, 150)]);
    assert_eq!(visible(&store), [(0, SubmitStatus::Sent)]);
}

// ---- Consolidating short entries ---------------------------------------------------

const UP_15: quarter_core::MergeRule<'static> = quarter_core::MergeRule {
    rounding: quarter_core::RoundingPolicy {
        increment_ms: 15 * MINUTE,
        mode: quarter_core::RoundingMode::Up,
    },
    align_ms: 0,
    utc_offset_ms: &|_| 0,
};

/// [`seeded`] with a task in the other project: `(store, t1, t2, other)`.
fn two_projects() -> (Store, TaskId, TaskId, TaskId) {
    let (mut store, t1, _) = seeded();
    store.sync_project_tasks("mock", "p2", &[rt("t3", "p2", "Other", true)], T0).unwrap();
    let cat = store.load_catalog("mock").unwrap();
    let id = |name: &str| cat.tasks.iter().find(|t| t.name == name).unwrap().id;
    (store, t1, id("Copy"), id("Other"))
}

/// Tracks `task` for `minutes`, `from` minutes after T0, rounding up.
fn short(store: &mut Store, task: TaskId, from: i64, minutes: i64, new: NewSessions<'_>) -> i64 {
    let config = TrackerConfig { rounding: UP_15.rounding, ..TrackerConfig::default() };
    let mut t = Tracker::new(config, TimerState::Idle);
    let start = T0 + from * MINUTE;
    store.apply(&t.start(task, start).unwrap(), label, new).unwrap();
    store.apply(&t.stop(start + minutes * MINUTE).unwrap(), label, new).unwrap().unwrap()
}

fn send(store: &mut Store, id: i64, rid: &str) {
    store.queue(&[id]).unwrap();
    assert!(store.mark_sending(id).unwrap());
    store.mark_sent(id, rid, "acct", T0).unwrap();
}

fn consolidated(store: &mut Store, id: i64) -> i64 {
    match store.consolidate(id, &UP_15, T0).unwrap() {
        Consolidation::Done { session, .. } => session,
        other => panic!("not consolidated: {other:?}"),
    }
}

fn visible_ids(store: &Store) -> Vec<i64> {
    store.recent_sessions(50).unwrap().iter().map(|s| s.id).collect()
}

#[test]
fn short_entries_of_a_project_are_billed_once_on_the_newer_task() {
    let (mut store, t1, t2, _) = two_projects();
    let a = short(&mut store, t1, 0, 6, DRAFTS);
    let b = short(&mut store, t2, 6, 7, DRAFTS);
    store.set_note(a, "hero").unwrap();
    store.set_note(b, "copy").unwrap();
    let before = (record_of(&store, b), record_of(&store, a));
    let m = consolidated(&mut store, b);

    let r = record_of(&store, m);
    assert_eq!((r.task_id, r.task_name.as_str()), (t2, "Copy"));
    assert_eq!((r.started_at, r.actual_ms, r.billable_ms), (T0, 13 * MINUTE, 15 * MINUTE));
    assert_eq!((r.note.as_str(), r.status), ("hero; copy", SubmitStatus::Draft));
    assert_eq!(visible_ids(&store), [m]);
    assert_eq!((store.successor(a).unwrap(), store.successor(b).unwrap()), (m, m));

    assert!(matches!(store.undo_last_edit(T0).unwrap(), Undo::Undone(_)));
    assert_eq!((record_of(&store, b), record_of(&store, a)), before);
    assert_eq!(store.successor(a).unwrap(), a);
    assert!(matches!(store.redo_last_edit().unwrap(), Undo::Redone(_)));
    assert_eq!(visible_ids(&store), [m]);
}

#[test]
fn short_entries_that_do_not_belong_together_stay_apart() {
    let (mut store, t1, t2, other) = two_projects();
    let apart = |store: &mut Store, id| {
        assert_eq!(store.consolidate(id, &UP_15, T0).unwrap(), Consolidation::None);
    };
    short(&mut store, t1, 0, 6, DRAFTS);
    let x = short(&mut store, other, 6, 1, DRAFTS);
    apart(&mut store, x);
    let b = short(&mut store, t2, 7, 2, DRAFTS);
    apart(&mut store, b); // another project in between

    // Billable time set by hand.
    let c = short(&mut store, t1, 9, 2, DRAFTS);
    store.edit_session(b, 30 * MINUTE, "", false).unwrap();
    apart(&mut store, c);
    // Only one is billable.
    store.edit_session(b, 15 * MINUTE, "", false).unwrap();
    store.set_billable(b, false, false).unwrap();
    apart(&mut store, c);
    store.set_billable(b, true, false).unwrap();
    consolidated(&mut store, c);
}

#[test]
fn a_third_entry_joins_while_the_total_fits() {
    let (mut store, t1, t2, _) = two_projects();
    let a = short(&mut store, t1, 0, 4, DRAFTS);
    let b = short(&mut store, t2, 4, 5, DRAFTS);
    let ab = consolidated(&mut store, b);
    let c = short(&mut store, t1, 9, 6, DRAFTS);
    let abc = consolidated(&mut store, c);
    assert_eq!(record_of(&store, abc).billable_ms, 15 * MINUTE);
    assert_eq!(store.successor(a).unwrap(), abc);
    let d = short(&mut store, t2, 15, 1, DRAFTS);
    assert_eq!(store.consolidate(d, &UP_15, T0).unwrap(), Consolidation::None);
    // Undo takes back one step, and it is not repeated for the next entry.
    store.undo_last_edit(T0).unwrap();
    assert_eq!(visible_ids(&store), [d, c, ab]);
}

#[test]
fn consolidating_a_sent_entry_corrects_the_provider() {
    let (mut store, t1, t2, _) = two_projects();
    let a = short(&mut store, t1, 0, 4, AUTO);
    send(&mut store, a, "r1");
    let b = short(&mut store, t2, 4, 5, AUTO);
    let Consolidation::Done { session: m, replaced, submit } =
        store.consolidate(b, &UP_15, T0).unwrap()
    else {
        panic!()
    };
    assert_eq!((replaced, submit), ([a, b], true));
    // A third joins before any of that is submitted: the deletion of r1
    // still goes out with the result.
    let c = short(&mut store, t2, 9, 3, AUTO);
    let m2 = consolidated(&mut store, c);
    assert_eq!(store.successor(m).unwrap(), m2);
    store.queue(&store.with_edit_siblings(&[m2]).unwrap()).unwrap();

    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!((sub.session_id, sub.entry.minutes), (m2, 15));
    assert_eq!(sub.action, SubmitAction::Log { uncertain: false });
    send(&mut store, m2, "r2");
    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!((sub.session_id, sub.action), (a, SubmitAction::Delete("r1".into())));
}

#[test]
fn a_sent_entry_of_the_same_task_is_updated_and_takes_a_late_note() {
    let (mut store, t1, ..) = two_projects();
    let a = short(&mut store, t1, 0, 6, AUTO);
    send(&mut store, a, "r1");
    let b = short(&mut store, t1, 8, 6, DRAFTS);
    let m = consolidated(&mut store, b);
    assert_eq!(record_of(&store, m).status, SubmitStatus::Edited);
    assert!(store.add_note(m, "late").unwrap());
    assert!(store.add_note(m, "more").unwrap());
    store.queue(&[m]).unwrap();
    let sub = store.next_submission("mock", T0).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Update("r1".into()));
    assert_eq!(sub.entry.description, "late; more");
}

#[test]
fn consolidation_waits_for_a_request_in_flight() {
    let (mut store, t1, t2, _) = two_projects();
    let a = short(&mut store, t1, 0, 6, AUTO);
    assert!(store.mark_sending(a).unwrap());
    let b = short(&mut store, t2, 6, 7, AUTO);
    assert_eq!(store.consolidate(b, &UP_15, T0).unwrap(), Consolidation::Blocked);
    assert_eq!(visible_ids(&store), [b, a]);
    store.mark_sent(a, "r1", "acct", T0).unwrap();
    consolidated(&mut store, b);
}

#[test]
fn used_before_needs_settings_or_tracked_time() {
    let mut store = Store::open_in_memory().unwrap();
    assert!(!store.used_before().unwrap());
    store.set_setting("ai.host_id", "x").unwrap();
    assert!(!store.used_before().unwrap());
    store.set_setting("provider", "local").unwrap();
    assert!(store.used_before().unwrap());
}

#[test]
fn one_tracked_session_counts_as_used_before() {
    let (mut store, t1, _) = seeded();
    assert!(!store.used_before().unwrap());
    record(&mut store, t1, 30, DRAFTS);
    assert!(store.used_before().unwrap());
}

// ---- Times set by hand and manual entries ------------------------------------------

fn at(minutes: i64) -> Millis {
    T0 + minutes * MINUTE
}

/// Start and length as set in the editor or on the timeline.
fn times(id: i64, from: i64, minutes: i64) -> EntryEdit {
    EntryEdit {
        id,
        start: Some(at(from)),
        billable_ms: minutes * MINUTE,
        note: String::new(),
        billable: None,
    }
}

fn manual(task: TaskId, from: i64, minutes: i64) -> ManualEntry {
    ManualEntry {
        task_id: task,
        span: Span::new(at(from), minutes * MINUTE),
        note: "By hand".into(),
        billable: None,
    }
}

fn recording(s: &SessionRecord) -> (Millis, Millis, Millis, Millis) {
    (s.started_at, s.ended_at, s.actual_ms, s.rounded_ms)
}

#[test]
fn setting_times_keeps_the_recording() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 52, NewSessions { align_ms: 15 * MINUTE, ..DRAFTS });
    let before = record_of(&store, id);
    assert!(!before.placed);
    assert_eq!(before.span(), Span::new(T0, 52 * MINUTE), "recorded time counts");

    // Neither the length nor the start is rounded or aligned.
    assert_eq!(store.edit_entries(&[times(id, 67, 38)], false).unwrap(), None);
    let after = record_of(&store, id);
    assert_eq!(recording(&after), recording(&before));
    assert_eq!(after.submitted(), Span::new(at(67), 38 * MINUTE));
    assert!(after.placed && !after.manual());
    assert_eq!(after.span(), after.submitted(), "times set by hand count");

    store.queue(&[id]).unwrap();
    let sub = store.next_submission("mock", at(600)).unwrap().unwrap();
    assert_eq!((sub.entry.started_at, sub.entry.minutes), (at(67), 38));

    // Later changes to the rest leave the times alone.
    assert!(edit_entry(&mut store, id, 38 * MINUTE, "note", None, false));
    assert_eq!(record_of(&store, id).submitted(), after.submitted());
}

#[test]
fn several_changes_are_saved_together_or_not_at_all() {
    let (mut store, t1, _) = seeded();
    let a = record(&mut store, t1, 30, DRAFTS);
    let b = record(&mut store, t1, 30, DRAFTS);
    store.queue(&[b]).unwrap();
    store.mark_sending(b).unwrap();
    let before = record_of(&store, a);
    let edits = [times(a, 60, 30), times(b, 90, 30)];
    assert_eq!(store.edit_entries(&edits, false).unwrap(), Some(b), "being sent");
    assert_eq!(record_of(&store, a), before);

    store.mark_sent(b, "r1", "acct", T0).unwrap();
    assert_eq!(store.edit_entries(&edits, false).unwrap(), None);
    assert_eq!(record_of(&store, a).submit_start, at(60));
    assert_eq!(status(&store, b), SubmitStatus::Edited);
}

#[test]
fn moving_a_sent_entry_updates_it_under_its_id() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    let rid = remote_id(&store, id);
    assert_eq!(store.edit_entries(&[times(id, 45, 30)], false).unwrap(), None);
    assert_eq!(status(&store, id), SubmitStatus::Edited);
    assert!(store.next_submission("mock", at(600)).unwrap().is_none(), "staged only");

    // Moved back: nothing to send. And again, then submitted.
    store.edit_entries(&[times(id, 0, 30)], false).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Sent);
    store.edit_entries(&[times(id, 45, 30)], false).unwrap();
    store.queue(&[id]).unwrap();
    let sub = store.next_submission("mock", at(600)).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Update(rid.clone().unwrap()));
    assert_eq!(sub.entry.started_at, at(45));

    // Offline: the update is retried as an update.
    store.mark_sending(id).unwrap();
    store.mark_retry(id, "offline", at(601), true).unwrap();
    let sub = store.next_submission("mock", at(602)).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Update(rid.clone().unwrap()));
    store.mark_sending(id).unwrap();
    store.mark_updated(id, at(603)).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Sent);
    assert_eq!(remote_id(&store, id), rid);
}

#[test]
fn reverting_a_moved_entry_restores_the_submitted_time() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    let before = record_of(&store, id);
    store.edit_entries(&[times(id, 45, 60)], false).unwrap();
    assert!(store.revert(id).unwrap());
    let after = record_of(&store, id);
    assert_eq!(after.submitted(), before.submitted());
    assert_eq!(recording(&after), recording(&before));
    assert_eq!(after.status, SubmitStatus::Sent);
}

#[test]
fn a_move_is_noticed_when_the_submitted_start_was_never_recorded() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    store.conn.execute("UPDATE sessions SET sent_start = NULL", []).unwrap();
    store.edit_entries(&[times(id, 45, 30)], false).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Edited);
    assert!(edit_entry(&mut store, id, 30 * MINUTE, "", None, false));
    assert_eq!(status(&store, id), SubmitStatus::Edited, "still elsewhere");
    assert!(store.revert(id).unwrap());
    assert_eq!(record_of(&store, id).submit_start, T0);
}

#[test]
fn a_manual_entry_is_filed_like_any_other_but_not_as_recorded() {
    let (mut store, t1, _) = seeded();
    let aligned = NewSessions { align_ms: 30 * MINUTE, ..DRAFTS };
    let id = store.add_entry(&manual(t1, 7, 22), label(TaskId(1)), aligned).unwrap();
    let s = record_of(&store, id);
    assert!(s.manual() && s.placed && !s.edited && !s.from_edit);
    assert_eq!(s.submitted(), Span::new(at(7), 22 * MINUTE), "as entered");
    assert_eq!((s.task_name.as_str(), s.note.as_str()), ("Design hero", "By hand"));
    assert_eq!((s.status, s.billable), (SubmitStatus::Draft, true));

    // It has no recording for an edit to preserve.
    assert_eq!(store.edit_entries(&[times(id, 60, 45)], false).unwrap(), None);
    let s = record_of(&store, id);
    assert_eq!(recording(&s), (at(60), at(105), 45 * MINUTE, 45 * MINUTE));
    assert_eq!(store.edit_entries(&[times(id, 60, 0)], false).unwrap(), Some(id));

    // Tracking is not affected: not learned from, and a timer may start in it.
    assert_eq!(store.last_tracked_end(at(600)).unwrap(), None);
    assert!(store.context_tracked_sessions("mock", 0).unwrap().is_empty());
}

#[test]
fn a_manual_entry_is_submitted_once() {
    let (mut store, t1, _) = seeded();
    let id = store.add_entry(&manual(t1, 0, 30), label(TaskId(1)), AUTO).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Queued);
    let sub = store.next_submission("mock", at(600)).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Log { uncertain: false });
    assert_eq!((sub.entry.started_at, sub.entry.minutes), (T0, 30));
    // The connection drops after the request: looked up before it is resent.
    store.mark_sending(id).unwrap();
    store.mark_retry(id, "timeout", at(601), true).unwrap();
    let sub = store.next_submission("mock", at(602)).unwrap().unwrap();
    assert!(sub.uncertain());
    store.mark_sent(id, "r9", "acct", at(603)).unwrap();

    // Moved and reverted: back to what the provider has.
    store.edit_entries(&[times(id, 60, 15)], false).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Edited);
    assert!(store.revert(id).unwrap());
    assert_eq!(recording(&record_of(&store, id)), (T0, at(30), 30 * MINUTE, 30 * MINUTE));
    assert_eq!(remote_id(&store, id).as_deref(), Some("r9"));
}

#[test]
fn a_manual_entry_can_be_local_and_non_billable() {
    let mut store = Store::open_in_memory().unwrap();
    let project = store.create_local_project("Operations").unwrap();
    let task = store.create_local_task(LOCAL_PROVIDER, project, "Standup").unwrap();
    let entry = ManualEntry { billable: Some(false), ..manual(task, 5, 30) };
    let id = store.add_entry(&entry, None, AUTO).unwrap();
    let s = record_of(&store, id);
    assert_eq!((s.provider.as_str(), s.status), (LOCAL_PROVIDER, SubmitStatus::Draft));
    assert_eq!((s.submit_start, s.billable), (at(5), false));
}

#[test]
fn entries_set_by_hand_are_never_consolidated() {
    let rule = quarter_core::MergeRule {
        rounding: quarter_core::RoundingPolicy::minutes(15, quarter_core::RoundingMode::Up),
        align_ms: 0,
        utc_offset_ms: &|_| 0,
    };
    let (mut store, t1, _) = seeded();
    store.add_entry(&manual(t1, -5, 5), label(TaskId(1)), DRAFTS).unwrap();
    let id = record(&mut store, t1, 5, DRAFTS);
    assert_eq!(store.consolidate(id, &rule, at(5)).unwrap(), Consolidation::None);

    // Set to exactly what rounding gives, so there is no override to see.
    let (mut store, t1, _) = seeded();
    let a = record(&mut store, t1, 5, DRAFTS);
    let rounded = record_of(&store, a).rounded_ms / MINUTE;
    store.edit_entries(&[times(a, 0, rounded.max(1))], false).unwrap();
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(t1, at(5)).unwrap(), label, DRAFTS).unwrap();
    let b = store.apply(&t.stop(at(9)).unwrap(), label, DRAFTS).unwrap().unwrap();
    assert_eq!(store.consolidate(b, &rule, at(9)).unwrap(), Consolidation::None);
}

#[test]
fn a_switch_is_not_undone_over_times_set_by_hand() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 30, DRAFTS);
    store.edit_entries(&[times(id, 10, 30)], false).unwrap();
    let from = ActiveTimer { task_id: t1, started_at: T0 };
    assert_eq!(store.undo_switch(Some(id), from, at(30)).unwrap().started_at, at(30));
    assert!(store.session(id).unwrap().is_some());
}

#[test]
fn time_edits_leave_times_set_by_hand_exact() {
    use quarter_core::timeedit::NewEntry;
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 52, DRAFTS);
    let recorded = recording(&record_of(&store, id));
    store.edit_entries(&[times(id, 7, 38)], false).unwrap();
    let piece = |from: i64, to: i64, note: &str, sources: Vec<i64>| NewEntry {
        task_id: t1,
        started_at: at(from),
        ended_at: at(to),
        note: note.into(),
        billable_ms: Some((to - from) * MINUTE),
        placed: true,
        sources,
    };
    let apply = |store: &mut Store, old: i64, created: &[NewEntry]| {
        let old = [old];
        let input = EditInput { align_ms: 15 * MINUTE, ..edit_input(&old, created) };
        store.apply_edit(&input).unwrap().unwrap();
        store.sessions_between(at(-60), at(600)).unwrap()
    };
    // Only the note changes: the recording comes along.
    let rows = apply(&mut store, id, &[piece(7, 45, "x", vec![id])]);
    let [s] = &rows[..] else { panic!("one entry") };
    assert_eq!(recording(s), recorded);
    assert_eq!((s.submitted(), s.placed), (Span::new(at(7), 38 * MINUTE), true));
    // Split: both parts exactly as long as they are.
    let old = s.id;
    let rows = apply(&mut store, old, &[piece(7, 20, "", vec![old]), piece(20, 45, "", vec![old])]);
    let spans: Vec<_> = rows.iter().map(|s| s.submitted()).collect();
    assert_eq!(spans, [Span::new(at(20), 25 * MINUTE), Span::new(at(7), 13 * MINUTE)]);
    assert!(rows.iter().all(|s| s.placed));
}

#[test]
fn listed_by_the_time_that_counts() {
    let (mut store, t1, _) = seeded();
    let a = record(&mut store, t1, 30, DRAFTS);
    let b = store.add_entry(&manual(t1, 60, 30), None, DRAFTS).unwrap();
    let ids = |rows: Vec<SessionRecord>| rows.iter().map(|s| s.id).collect::<Vec<_>>();
    assert_eq!(ids(store.recent_sessions(9).unwrap()), [b, a]);
    store.edit_entries(&[times(a, 120, 30)], false).unwrap();
    assert_eq!(ids(store.recent_sessions(9).unwrap()), [a, b]);
    assert_eq!(ids(store.sessions_between(at(60), at(120)).unwrap()), [b]);
    // By submitted time, also when only part of it falls in the range.
    assert_eq!(ids(store.sessions_on(at(75), at(121)).unwrap()), [b, a]);
    assert_eq!(ids(store.sessions_on(at(90), at(120)).unwrap()), Vec::<i64>::new());
}

#[test]
fn a_database_from_a_released_build_gains_the_column_and_stays_openable() {
    let dir = temp_db("placed");
    let mut store = Store::open(&dir).unwrap();
    let id = record(&mut store, TaskId(1), 30, DRAFTS);
    store
        .conn
        .execute_batch("DROP INDEX sessions_placed; ALTER TABLE sessions DROP COLUMN placed")
        .unwrap();
    drop(store);
    let mut store = Store::open(&dir).unwrap();
    assert!(!record_of(&store, id).placed);
    assert_eq!(store.edit_entries(&[times(id, 5, 30)], false).unwrap(), None);
    drop(store);
    let store = Store::open(&dir).unwrap();
    assert!(record_of(&store, id).placed);
    let version: i32 = store.conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
    assert_eq!(version, SCHEMA_VERSION);
}

/// What is submitted and recorded for every entry, to compare across a reopen
/// or a refused change.
fn everything(store: &Store) -> Vec<SessionRecord> {
    store.recent_sessions(50).unwrap()
}

#[test]
fn a_manual_entry_survives_a_crash_while_sending_and_is_logged_once() {
    let path = temp_db("manual-crash");
    let (id, task) = {
        let mut store = Store::open(&path).unwrap();
        store.sync_projects("mock", &[rp("p1", "Website", "Acme")]).unwrap();
        store.sync_my_tasks("mock", &[rt("t1", "p1", "Design hero", true)]).unwrap();
        let task = store.load_catalog("mock").unwrap().tasks[0].id;
        let entry = ManualEntry { billable: Some(false), ..manual(task, 7, 22) };
        let id = store.add_entry(&entry, label(TaskId(1)), DRAFTS).unwrap();
        assert_eq!(status(&store, id), SubmitStatus::Draft);
        assert_eq!(store.next_submission("mock", at(600)).unwrap(), None);
        assert_eq!(store.queue(&[id]).unwrap(), 1);
        assert_eq!(status(&store, id), SubmitStatus::Queued);
        assert!(store.mark_sending(id).unwrap());
        (id, task)
    }; // quit with the request out

    let mut store = Store::open(&path).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Sending);
    assert_eq!(store.session_count().unwrap(), 1);
    assert_eq!(store.queue(&[id]).unwrap(), 0, "not queued as a second log");
    assert_eq!(store.edit_entries(&[times(id, 60, 30)], false).unwrap(), Some(id));
    let sub = store.next_submission("mock", at(600)).unwrap().unwrap();
    assert_eq!((sub.session_id, &sub.action), (id, &SubmitAction::Log { uncertain: true }));
    assert_eq!((sub.entry.started_at, sub.entry.minutes), (at(7), 22));
    assert_eq!((sub.entry.description.as_str(), sub.entry.billable), ("By hand", false));

    assert!(store.mark_sending(id).unwrap());
    store.mark_sent(id, "r1", "acct", at(601)).unwrap();
    let s = record_of(&store, id);
    assert_eq!(
        (s.status, s.task_id, s.remote_id.as_deref()),
        (SubmitStatus::Sent, task, Some("r1"))
    );
    assert_eq!(s.submitted(), Span::new(at(7), 22 * MINUTE));
    assert_eq!(store.next_submission("mock", at(700)).unwrap(), None);
    assert_eq!(store.outbox_len("mock").unwrap(), 0);
    drop(store);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn a_moved_entry_ends_with_the_latest_times_after_rejections_and_edits_in_flight() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);

    store.edit_entries(&[times(id, 45, 30)], true).unwrap();
    assert!(store.mark_sending(id).unwrap());
    // Moved again while the update is out: refused, nothing half applied.
    let in_flight = record_of(&store, id);
    assert_eq!(store.edit_entries(&[times(id, 90, 40)], true).unwrap(), Some(id));
    assert_eq!(record_of(&store, id), in_flight);

    // The provider rejects it; retrying is still an update of the same entry.
    store.mark_failed(id, "locked period").unwrap();
    assert_eq!(status(&store, id), SubmitStatus::UpdateFailed);
    assert_eq!(store.next_submission("mock", at(600)).unwrap(), None);
    store.queue(&[id]).unwrap();
    let sub = store.next_submission("mock", at(600)).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Update("r1".into()));
    assert_eq!((sub.entry.started_at, sub.entry.minutes), (at(45), 30));

    // A transient failure, then moved again before the retry goes out.
    store.mark_sending(id).unwrap();
    store.mark_retry(id, "offline", at(601), true).unwrap();
    assert_eq!(store.edit_entries(&[times(id, 90, 40)], false).unwrap(), None);
    assert_eq!(status(&store, id), SubmitStatus::Resync);
    let sub = store.next_submission("mock", at(600)).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Update("r1".into()));
    assert_eq!((sub.entry.started_at, sub.entry.minutes), (at(90), 40));
    store.mark_sending(id).unwrap();
    store.mark_updated(id, at(602)).unwrap();

    let s = record_of(&store, id);
    assert_eq!((s.status, s.remote_id.as_deref()), (SubmitStatus::Sent, Some("r1")));
    assert_eq!(
        s.remote_values,
        Some(RemoteValues {
            billable_ms: 40 * MINUTE,
            note: String::new(),
            started_at: Some(at(90))
        })
    );
    assert_eq!(store.session_count().unwrap(), 1);
    assert_eq!(store.next_submission("mock", at(700)).unwrap(), None);
}

#[test]
fn offline_edits_and_manual_entries_are_still_queued_after_reopening() {
    let path = temp_db("offline");
    let (recorded, added, moved, before) = {
        let mut store = Store::open(&path).unwrap();
        store.sync_projects("mock", &[rp("p1", "Website", "Acme")]).unwrap();
        store.sync_my_tasks("mock", &[rt("t1", "p1", "Design hero", true)]).unwrap();
        let t1 = store.load_catalog("mock").unwrap().tasks[0].id;
        let moved = sent(&mut store, t1, 30);
        let recorded = record(&mut store, t1, 52, AUTO);
        store.edit_entries(&[times(recorded, 120, 38)], false).unwrap();
        let added = store.add_entry(&manual(t1, 200, 15), label(TaskId(1)), AUTO).unwrap();
        store.edit_entries(&[times(moved, 300, 45)], true).unwrap();
        // The first attempt never left the machine.
        assert!(store.mark_sending(recorded).unwrap());
        store.mark_retry(recorded, "offline", at(10), false).unwrap();
        (recorded, added, moved, everything(&store))
    };

    let mut store = Store::open(&path).unwrap();
    assert_eq!(everything(&store), before);
    assert_eq!(status(&store, recorded), SubmitStatus::Queued);
    assert_eq!(status(&store, added), SubmitStatus::Queued);
    assert_eq!(status(&store, moved), SubmitStatus::Resync);
    assert_eq!(store.outbox_len("mock").unwrap(), 3);

    let mut out = Vec::new();
    while let Some(sub) = store.next_submission("mock", at(600)).unwrap() {
        assert!(store.mark_sending(sub.session_id).unwrap());
        match &sub.action {
            SubmitAction::Log { uncertain: false } => {
                let rid = format!("new-{}", sub.session_id);
                store.mark_sent(sub.session_id, &rid, "acct", at(600)).unwrap();
            }
            SubmitAction::Update(rid) => {
                assert_eq!(rid, "r1");
                store.mark_updated(sub.session_id, at(600)).unwrap();
            }
            other => panic!("unexpected {other:?}"),
        }
        out.push((sub.session_id, sub.entry.started_at, sub.entry.minutes));
        assert!(out.len() <= 3, "something is sent twice");
    }
    out.sort_unstable();
    assert_eq!(out, [(moved, at(300), 45), (recorded, at(120), 38), (added, at(200), 15)]);
    drop(store);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn moving_a_sent_entry_loses_neither_its_note_nor_billable_task_or_recording() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 52, DRAFTS);
    assert!(store.set_note(id, "client call").unwrap());
    assert!(store.set_billable(id, false, false).unwrap());
    store.queue(&[id]).unwrap();
    store.mark_sending(id).unwrap();
    store.mark_sent(id, "r1", "acct", at(60)).unwrap();
    let before = record_of(&store, id);
    let kept = |s: &SessionRecord| {
        assert_eq!((s.task_id, s.task_name.as_str()), (t1, "Design hero"));
        assert_eq!((s.note.as_str(), s.billable), ("client call", false));
        assert_eq!(recording(s), recording(&before));
        assert_eq!(s.remote_id.as_deref(), Some("r1"));
    };

    // As the editor saves it: the note unchanged, billable left alone.
    let edit = EntryEdit { note: "client call".into(), ..times(id, 70, 40) };
    assert_eq!(store.edit_entries(&[edit], true).unwrap(), None);
    kept(&record_of(&store, id));
    let sub = store.next_submission("mock", at(600)).unwrap().unwrap();
    assert_eq!(sub.action, SubmitAction::Update("r1".into()));
    assert_eq!((sub.entry.description.as_str(), sub.entry.billable), ("client call", false));
    assert_eq!(sub.entry.task_id, "t1");
    store.mark_sending(id).unwrap();
    store.mark_updated(id, at(601)).unwrap();
    let s = record_of(&store, id);
    kept(&s);
    assert_eq!((s.status, s.submitted()), (SubmitStatus::Sent, Span::new(at(70), 40 * MINUTE)));

    // A staged move and its revert keep them too.
    let edit = EntryEdit { note: "client call".into(), ..times(id, 200, 10) };
    store.edit_entries(&[edit], false).unwrap();
    assert!(store.revert(id).unwrap());
    let s = record_of(&store, id);
    kept(&s);
    assert_eq!((s.status, s.submitted()), (SubmitStatus::Sent, Span::new(at(70), 40 * MINUTE)));
}

#[test]
fn a_refused_entry_rolls_back_billable_and_notes_of_the_others() {
    let mut store = Store::open_in_memory().unwrap();
    let project = store.create_local_project("Operations").unwrap();
    let local = store.create_local_task(LOCAL_PROVIDER, project, "Standup").unwrap();
    let a = store.add_entry(&manual(local, 0, 30), None, DRAFTS).unwrap();
    let b = store.add_entry(&manual(local, 60, 30), None, DRAFTS).unwrap();
    let sent_one = sent(&mut store, TaskId(99), 30); // a provider task
    let before = everything(&store);

    let change = EntryEdit { note: "changed".into(), billable: Some(false), ..times(a, 120, 45) };
    // Emptying a manual or a sent entry is a deletion, and one that is gone
    // can't be saved.
    for refused in [times(b, 60, 0), times(sent_one, 0, 0), times(9999, 0, 30)] {
        let id = refused.id;
        let edits = [change.clone(), EntryEdit { billable: Some(false), ..refused }];
        assert_eq!(store.edit_entries(&edits, true).unwrap(), Some(id));
        assert_eq!(everything(&store), before);
        // Nor was the choice remembered for the local task.
        assert!(store.task_billable(local).unwrap());
    }
}

#[test]
fn every_row_of_a_database_without_the_placed_column_is_kept_and_usable() {
    let path = temp_db("placed-rows");
    let before = {
        let mut store = Store::open(&path).unwrap();
        store.sync_projects("mock", &[rp("p1", "Website", "Acme")]).unwrap();
        store.sync_my_tasks("mock", &[rt("t1", "p1", "Design hero", true)]).unwrap();
        let t1 = store.load_catalog("mock").unwrap().tasks[0].id;
        sent(&mut store, t1, 30);
        record(&mut store, t1, 45, AUTO);
        let noted = record(&mut store, t1, 52, DRAFTS);
        store.set_note(noted, "keep me").unwrap();
        let gone = record(&mut store, t1, 15, DRAFTS);
        store.discard(&[gone], false).unwrap();
        let before = everything(&store);
        store
            .conn
            .execute_batch("DROP INDEX sessions_placed; ALTER TABLE sessions DROP COLUMN placed")
            .unwrap();
        before
    };
    assert_eq!(before.len(), 4);
    // Opened twice with nothing done in between.
    for _ in 0..2 {
        let store = Store::open(&path).unwrap();
        assert_eq!(everything(&store), before);
        assert_eq!(store.session_count().unwrap(), 4);
    }
    let mut store = Store::open(&path).unwrap();
    let t1 = before[0].task_id;
    let added = store.add_entry(&manual(t1, 500, 30), label(TaskId(1)), AUTO).unwrap();
    assert!(record_of(&store, added).placed);
    assert_eq!(store.outbox_len("mock").unwrap(), 2);
    drop(store);
    assert_eq!(Store::open(&path).unwrap().session_count().unwrap(), 5);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn hand_set_entries_across_midnight_and_a_clock_change_stay_exact() {
    use quarter_core::timeedit::NewEntry;
    // UTC-5 until 07:00 UTC on the second day, UTC-4 from then on.
    const DAY: Millis = 24 * HOUR;
    let first_utc_midnight = T0 - T0.rem_euclid(DAY) + DAY;
    let change = first_utc_midnight + 7 * HOUR;
    let offset = move |t: Millis| if t < change { -5 * HOUR } else { -4 * HOUR };
    // Local midnight starting that day; the day is 23 hours long.
    let midnight = first_utc_midnight + 5 * HOUR;
    let next_midnight = midnight + 23 * HOUR;
    let new = NewSessions { align_ms: 15 * MINUTE, utc_offset_ms: -5 * HOUR, ..DRAFTS };

    let (mut store, t1, _) = seeded();
    let overnight = Span::new(midnight - 23 * MINUTE, 67 * MINUTE);
    let over_change = Span::new(change - 37 * MINUTE, 97 * MINUTE);
    let add = |store: &mut Store, span: Span| {
        let entry = ManualEntry { span, ..manual(t1, 0, 1) };
        store.add_entry(&entry, label(TaskId(1)), new).unwrap()
    };
    let a = add(&mut store, overnight);
    let b = add(&mut store, over_change);
    assert_eq!(record_of(&store, a).submitted(), overnight);
    assert_eq!(record_of(&store, b).submitted(), over_change);

    // Each is listed once by its start, and on every day it takes part of.
    let ids = |rows: Vec<SessionRecord>| rows.iter().map(|s| s.id).collect::<Vec<_>>();
    assert_eq!(ids(store.sessions_between(midnight, next_midnight).unwrap()), [b]);
    assert_eq!(ids(store.sessions_on(midnight, next_midnight).unwrap()), [a, b]);
    assert_eq!(ids(store.sessions_on(midnight - DAY, midnight).unwrap()), [a]);

    store.queue(&[a, b]).unwrap();
    for (id, span) in [(a, overnight), (b, over_change)] {
        let sub = store.next_submission("mock", change + DAY).unwrap().unwrap();
        assert_eq!((sub.session_id, sub.entry.started_at), (id, span.start));
        assert_eq!(sub.entry.minutes, span.ms / MINUTE);
        store.mark_sending(id).unwrap();
        store.mark_sent(id, &format!("r{id}"), "acct", change + DAY).unwrap();
    }

    // Split at the clock change, with alignment on: both parts stay exact.
    let part = |from: Millis, to: Millis| NewEntry {
        task_id: t1,
        started_at: from,
        ended_at: to,
        note: String::new(),
        billable_ms: Some(to - from),
        placed: true,
        sources: vec![b],
    };
    let created = [part(over_change.start, change), part(change, over_change.end())];
    let old = [b];
    let input =
        EditInput { align_ms: 15 * MINUTE, utc_offset_ms: &offset, ..edit_input(&old, &created) };
    store.apply_edit(&input).unwrap().unwrap();
    let parts: Vec<Span> = store
        .sessions_on(midnight, next_midnight)
        .unwrap()
        .iter()
        .filter(|s| s.id != a)
        .map(SessionRecord::submitted)
        .collect();
    assert_eq!(parts, [Span::new(over_change.start, 37 * MINUTE), Span::new(change, 60 * MINUTE)]);
}

#[test]
fn stopping_after_an_entry_set_by_hand_leaves_it_as_it_is() {
    let (mut store, t1, t2, _) = two_projects();
    // A manual entry is the newer of the two.
    let first = short(&mut store, t1, 0, 6, DRAFTS);
    let added = store.add_entry(&manual(t2, 8, 6), None, DRAFTS).unwrap();
    let before = everything(&store);
    assert_eq!(store.consolidate(added, &UP_15, at(20)).unwrap(), Consolidation::None);
    assert_eq!(everything(&store), before);
    assert_eq!(visible_ids(&store), [added, first]);

    // Already at the provider and moved by hand, then a short timer stops.
    let (mut store, t1, t2, _) = two_projects();
    let a = short(&mut store, t1, 0, 6, AUTO);
    send(&mut store, a, "r1");
    store.edit_entries(&[times(a, 1, 6)], false).unwrap();
    let placed = record_of(&store, a);
    let b = short(&mut store, t2, 8, 6, AUTO);
    assert_eq!(store.consolidate(b, &UP_15, at(20)).unwrap(), Consolidation::None);
    assert_eq!(record_of(&store, a), placed);
    assert_eq!(visible_ids(&store), [b, a]);

    // The newer one was moved by hand.
    let (mut store, t1, t2, _) = two_projects();
    short(&mut store, t1, 0, 6, DRAFTS);
    let b = short(&mut store, t2, 8, 6, DRAFTS);
    store.edit_entries(&[times(b, 9, 6)], false).unwrap();
    let before = everything(&store);
    assert_eq!(store.consolidate(b, &UP_15, at(20)).unwrap(), Consolidation::None);
    assert_eq!(everything(&store), before);
}

// ---- Updates that may have landed --------------------------------------------------

#[test]
fn an_update_that_may_have_landed_is_sent_again_after_moving_back() {
    // A timeout, and an update found in flight after a crash and then retried offline.
    for crashed in [false, true] {
        let (mut store, t1, _) = seeded();
        let id = sent(&mut store, t1, 30);
        let original = record_of(&store, id).submitted();
        store.edit_entries(&[times(id, 45, 30)], true).unwrap();
        assert!(store.mark_sending(id).unwrap());
        if crashed {
            assert!(store.mark_sending(id).unwrap(), "sent again");
        }
        store.mark_retry(id, "timeout", at(601), !crashed).unwrap();

        // Moved back: the provider may hold the other time.
        let back = EntryEdit { start: Some(original.start), ..times(id, 0, 30) };
        store.edit_entries(std::slice::from_ref(&back), false).unwrap();
        assert_eq!(status(&store, id), SubmitStatus::Resync);
        // Reverting restores the values, and they go out again.
        store.edit_entries(&[times(id, 90, 40)], false).unwrap();
        assert!(store.revert(id).unwrap());
        let s = record_of(&store, id);
        assert_eq!((s.status, s.submitted()), (SubmitStatus::Resync, original));
        // Neither staging nor toggling billable makes it look in sync.
        store.unqueue(&[id]).unwrap();
        store.set_billable(id, false, false).unwrap();
        store.set_billable(id, true, false).unwrap();
        assert_eq!(status(&store, id), SubmitStatus::Edited);

        store.queue(&[id]).unwrap();
        store.mark_sending(id).unwrap();
        store.mark_updated(id, at(602)).unwrap();
        store.edit_entries(&[times(id, 45, 30)], false).unwrap();
        store.edit_entries(&[back], false).unwrap();
        assert_eq!(status(&store, id), SubmitStatus::Sent, "known again");
    }
}

#[test]
fn a_rejected_update_leaves_an_earlier_one_in_doubt() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    store.edit_entries(&[times(id, 45, 30)], true).unwrap();
    store.mark_sending(id).unwrap();
    store.mark_retry(id, "timeout", at(601), true).unwrap();
    store.mark_sending(id).unwrap();
    store.mark_failed(id, "locked period").unwrap();
    assert!(store.revert(id).unwrap());
    // The update that timed out may have landed: the values go out again.
    assert_eq!(status(&store, id), SubmitStatus::Resync);
}

// ---- Reverting entries moved by hand -----------------------------------------------

#[test]
fn an_entry_from_a_time_edit_reverts_once_sent_as_itself() {
    let (mut store, t1, _) = seeded();
    let old = record(&mut store, t1, 60, DRAFTS);
    let created = [piece(t1, 0, 30, &[old])];
    store.apply_edit(&edit_input(&[old], &created)).unwrap().unwrap();
    let id = visible_ids(&store)[0];
    store.queue(&[id]).unwrap();
    store.mark_sending(id).unwrap();
    store.mark_sent(id, "r1", "acct", at(700)).unwrap(); // after the edit
    let sent_as = record_of(&store, id).submitted();
    store.edit_entries(&[times(id, 90, 40)], false).unwrap();
    assert!(store.revert(id).unwrap());
    assert_eq!(record_of(&store, id).submitted(), sent_as);
}

#[test]
fn a_remote_entry_taken_over_by_an_edit_is_not_reverted_to() {
    let (mut store, t1, _) = seeded();
    let old = record(&mut store, t1, 60, DRAFTS);
    store.queue(&[old]).unwrap();
    store.mark_sending(old).unwrap();
    store.mark_sent(old, "r1", "acct", at(700)).unwrap(); // later than the edit's time
    let created = [piece(t1, 15, 45, &[old])];
    store.apply_edit(&edit_input(&[old], &created)).unwrap().unwrap();
    let id = visible_ids(&store)[0];
    store.edit_entries(&[times(id, 90, 40)], false).unwrap();
    assert!(!store.revert(id).unwrap(), "the provider has the replaced entry");
    // Nor after the edit is undone and applied again.
    store.undo_last_edit(at(701)).unwrap();
    store.redo_last_edit().unwrap();
    store.edit_entries(&[times(id, 90, 40)], false).unwrap();
    assert!(!store.revert(id).unwrap());
}

#[test]
fn reverting_restores_whether_the_times_were_set_by_hand() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    let before = record_of(&store, id);
    store.edit_entries(&[times(id, 45, 40)], false).unwrap();
    assert!(store.revert(id).unwrap());
    assert_eq!(record_of(&store, id), before);

    // Sent with times set by hand: that stays.
    store.edit_entries(&[times(id, 45, 40)], true).unwrap();
    store.mark_sending(id).unwrap();
    store.mark_updated(id, at(600)).unwrap();
    store.edit_entries(&[times(id, 90, 30)], false).unwrap();
    assert!(store.revert(id).unwrap());
    let s = record_of(&store, id);
    assert_eq!((s.placed, s.submitted()), (true, Span::new(at(45), 40 * MINUTE)));
}

// ---- Edits of entries set by hand --------------------------------------------------

/// One piece replacing `old`, `minutes` long from `from`, as the planner makes it.
fn exact(task: TaskId, from: i64, minutes: i64, old: i64) -> quarter_core::timeedit::NewEntry {
    quarter_core::timeedit::NewEntry {
        billable_ms: Some(minutes * MINUTE),
        placed: true,
        ..piece(task, from, from + minutes, &[old])
    }
}

/// Applies `created` in place of `old` and returns the newest entry made.
fn replace(store: &mut Store, old: i64, created: &[quarter_core::timeedit::NewEntry]) -> i64 {
    store.apply_edit(&edit_input(&[old], created)).unwrap().unwrap();
    store.conn.query_row("SELECT MAX(id) FROM sessions", [], |r| r.get(0)).unwrap()
}

fn learned(store: &Store) -> usize {
    store.context_tracked_sessions("mock", 0).unwrap().len()
}

#[test]
fn editing_an_entry_set_by_hand_keeps_its_recording() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 52, DRAFTS);
    let recorded = recording(&record_of(&store, id));
    store.edit_entries(&[times(id, 67, 38)], false).unwrap();
    assert_eq!(learned(&store), 1, "the recording itself still counts");
    let new = replace(&mut store, id, &[exact(t1, 120, 20, id)]);
    let s = record_of(&store, new);
    assert_eq!(recording(&s), recorded);
    assert_eq!((s.placed, s.submitted()), (true, Span::new(at(120), 20 * MINUTE)));
    assert_eq!(learned(&store), 0);
    // Nor does anything made from it later.
    let again = replace(&mut store, new, &[piece(t1, 120, 140, &[new])]);
    assert!(!record_of(&store, again).placed);
    replace(&mut store, again, &[piece(t1, 120, 130, &[again])]);
    assert_eq!(learned(&store), 0);
}

#[test]
fn an_entry_with_nothing_billable_keeps_its_recording() {
    let (mut store, t1, _) = seeded();
    let id = record(&mut store, t1, 52, DRAFTS);
    let recorded = recording(&record_of(&store, id));
    store.edit_entries(&[times(id, 67, 0)], false).unwrap();
    let span = record_of(&store, id).span();
    let note = quarter_core::timeedit::NewEntry {
        started_at: span.start,
        ended_at: span.end(),
        billable_ms: Some(0),
        note: "x".into(),
        ..exact(t1, 0, 0, id)
    };
    let new = replace(&mut store, id, &[note]);
    assert_eq!(recording(&record_of(&store, new)), recorded);
}

#[test]
fn an_edit_is_saved_as_it_was_previewed() {
    // Removed and added at another time: the added piece takes the remote
    // entry over, but its time was not set by hand.
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    store.edit_entries(&[times(id, 0, 38)], false).unwrap();
    let new = replace(&mut store, id, &[piece(t1, 100, 152, &[id])]);
    let s = record_of(&store, new);
    assert_eq!((s.placed, s.billable_ms), (false, 45 * MINUTE));
}

#[test]
fn a_short_exact_piece_is_queued() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    let created = [exact(t1, 0, 30, id), {
        let mut p = exact(t1, 60, 5, id);
        p.sources.clear();
        p
    }];
    let old = [id];
    let input = EditInput { release: true, ..edit_input(&old, &created) };
    store.apply_edit(&input).unwrap().unwrap();
    let five = store
        .recent_sessions(9)
        .unwrap()
        .into_iter()
        .find(|s| s.billable_ms == 5 * MINUTE)
        .unwrap();
    assert_eq!(five.status, SubmitStatus::Queued);
}

/// Released builds consolidate any entry without `billable_ms`.
#[test]
fn entries_set_by_hand_always_store_their_billable_time() {
    let (mut store, t1, _) = seeded();
    let stored = |store: &Store, id: i64| -> Option<Millis> {
        let sql = "SELECT billable_ms FROM sessions WHERE id = ?1";
        store.conn.query_row(sql, [id], |r| r.get(0)).unwrap()
    };
    let added = store.add_entry(&manual(t1, 100, 30), None, DRAFTS).unwrap();
    assert_eq!(stored(&store, added), Some(30 * MINUTE));
    store.edit_entries(&[times(added, 100, 45)], false).unwrap();
    assert_eq!(stored(&store, added), Some(45 * MINUTE));
    assert!(!record_of(&store, added).edited);

    let id = record(&mut store, t1, 30, DRAFTS);
    store.edit_entries(&[times(id, 5, 30)], false).unwrap();
    assert_eq!(stored(&store, id), Some(30 * MINUTE));
    assert!(!record_of(&store, id).edited);
    // A piece exactly as long as its rounded time.
    let new = replace(&mut store, id, &[exact(t1, 5, 15, id), exact(t1, 30, 15, id)]);
    assert_eq!(stored(&store, new), Some(15 * MINUTE));
}

#[test]
fn entries_added_by_hand_are_not_task_usage() {
    let (mut store, t1, _) = seeded();
    store.add_entry(&manual(t1, 100, 30), None, DRAFTS).unwrap();
    assert!(store.task_usage("mock", 0).unwrap().is_empty());
}

#[test]
fn a_task_is_named_also_when_it_is_hidden() {
    let (mut store, t1, _) = seeded();
    let named = store.task_label(t1).unwrap().unwrap();
    store.deactivate_task(t1).unwrap();
    assert!(store.load_catalog("mock").unwrap().task(t1).is_none());
    assert_eq!(store.task_label(t1).unwrap(), Some(named));
    assert_eq!(store.task_label(TaskId(9999)).unwrap(), None);
}

#[test]
fn a_refusal_leaves_what_is_known_of_the_provider() {
    let (mut store, t1, _) = seeded();
    let id = sent(&mut store, t1, 30);
    let unsure = |store: &Store| -> bool {
        let sql = "SELECT sent_unsure FROM sessions WHERE id = ?1";
        store.conn.query_row(sql, [id], |r| r.get(0)).unwrap()
    };
    let claim_edit = |store: &mut Store, note: &str| {
        assert!(store.edit_session(id, 30 * MINUTE, note, true).unwrap());
        assert!(store.mark_sending(id).unwrap());
    };
    let refuse = |store: &mut Store| {
        store.mark_failed(id, "no").unwrap();
        assert_eq!(status(store, id), SubmitStatus::UpdateFailed);
    };

    claim_edit(&mut store, "certain");
    refuse(&mut store);
    assert!(!unsure(&store), "a certain one stays so");

    // An update with no answer, then a refusal.
    claim_edit(&mut store, "maybe");
    store.mark_retry(id, "cut off", T0, true).unwrap();
    assert!(store.mark_sending(id).unwrap());
    refuse(&mut store);
    assert!(unsure(&store));

    // Cut off by quitting: claiming it again says so.
    store.conn.execute("UPDATE sessions SET sent_unsure = 0, status = 'updating'", []).unwrap();
    assert!(store.mark_sending(id).unwrap());
    refuse(&mut store);
    assert!(unsure(&store));

    store.discard(&[id], true).unwrap();
    assert!(store.mark_sending(id).unwrap());
    store.mark_failed(id, "no").unwrap();
    assert_eq!(status(&store, id), SubmitStatus::DeleteFailed);
}
