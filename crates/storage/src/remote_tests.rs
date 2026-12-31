//! Reading time entries back: merging, importing, conflicts and the check
//! before sending.

use quarter_core::timesync::{Field, Values};
use quarter_core::{
    HOUR, MINUTE, RemoteTime, TimeEntry, Tracker, TrackerConfig, timeedit::NewEntry,
};

use super::*;

const T0: Millis = 1_764_000_000_000;
const DRAFTS: NewSessions<'static> = NewSessions::drafts("mock");
const ME: &str = "acct";
/// When reads happen: after anything else in these tests.
const LATER: Millis = T0 + 100 * HOUR;

fn at(minutes: i64) -> Millis {
    T0 + minutes * MINUTE
}

fn rt(id: &str, project: &str, name: &str) -> RemoteTask {
    RemoteTask {
        id: id.into(),
        project_id: project.into(),
        name: name.into(),
        mine: true,
        billable: None,
    }
}

fn catalog(store: &mut Store) {
    let p = RemoteProject { id: "p1".into(), name: "Website".into(), client: "Acme".into() };
    store.sync_projects("mock", &[p]).unwrap();
    store.sync_my_tasks("mock", &[rt("t1", "p1", "Design hero"), rt("t2", "p1", "Copy")]).unwrap();
}

fn store() -> (Store, TaskId, TaskId) {
    let mut store = Store::open_in_memory().unwrap();
    catalog(&mut store);
    let task = |store: &Store, id| store.task_by_remote_id("mock", id).unwrap().unwrap();
    let (t1, t2) = (task(&store, "t1"), task(&store, "t2"));
    (store, t1, t2)
}

fn draft(store: &mut Store, task: TaskId, from: i64, minutes: i64) -> i64 {
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(task, at(from)).unwrap(), |_| None, DRAFTS).unwrap();
    store.apply(&t.stop(at(from + minutes)).unwrap(), |_| None, DRAFTS).unwrap().unwrap()
}

/// Logged by `ME` as entry `rid`.
fn sent(store: &mut Store, task: TaskId, from: i64, minutes: i64, rid: &str) -> i64 {
    let id = draft(store, task, from, minutes);
    store.queue(&[id]).unwrap();
    assert!(store.mark_sending(id).unwrap());
    store.mark_sent(id, rid, ME, T0).unwrap();
    id
}

/// What the provider has: billable, without a note.
fn entry(rid: &str, task: &str, from: i64, minutes: i64) -> RemoteTime {
    RemoteTime {
        id: rid.into(),
        task_id: task.into(),
        task_name: format!("Task {task}"),
        project_id: "p1".into(),
        project_name: "Website".into(),
        client: "Acme".into(),
        started_at: Some(at(from)),
        minutes,
        description: String::new(),
        billable: true,
    }
}

fn noted(mut e: RemoteTime, note: &str) -> RemoteTime {
    e.description = note.into();
    e
}

fn read_as(
    store: &mut Store,
    account: &str,
    entries: &[RemoteTime],
    gone: &[&str],
    import: bool,
) -> Pulled {
    let gone: Vec<String> = gone.iter().map(|s| s.to_string()).collect();
    let read = RemoteRead { provider: "mock", account, entries, gone: &gone, import, now: LATER };
    store.apply_remote_times(&read).unwrap()
}

fn read(store: &mut Store, entries: &[RemoteTime]) -> Pulled {
    read_as(store, ME, entries, &[], false)
}

fn gone(store: &mut Store, rid: &str) -> Pulled {
    read_as(store, ME, &[], &[rid], false)
}

fn pulled(updated: usize, imported: usize, discarded: usize, conflicts: usize) -> Pulled {
    Pulled { updated, imported, discarded, conflicts }
}

/// A read that must not write anything.
fn unchanged(store: &mut Store, entries: &[RemoteTime], gone: &[&str]) {
    let before = store.total_changes();
    assert_eq!(read_as(store, ME, entries, gone, true), pulled(0, 0, 0, 0));
    assert_eq!(store.total_changes(), before);
}

fn row(store: &Store, id: i64) -> SessionRecord {
    store.session(id).unwrap().unwrap()
}

fn status(store: &Store, id: i64) -> SubmitStatus {
    row(store, id).status
}

/// (start in minutes, minutes, note, billable) as it would be sent.
fn values(store: &Store, id: i64) -> (i64, i64, String, bool) {
    let s = row(store, id);
    ((s.submit_start - T0) / MINUTE, s.billable_ms / MINUTE, s.note, s.billable)
}

fn set(store: &mut Store, id: i64, minutes: i64, note: &str) {
    assert!(store.edit_session(id, minutes * MINUTE, note, false).unwrap());
}

fn conflict(store: &Store, id: i64) -> Conflict {
    store.conflict(id).unwrap().unwrap()
}

fn version(task: TaskId, from: i64, minutes: i64, note: &str) -> Version {
    Version {
        task_id: task,
        start: at(from),
        ms: minutes * MINUTE,
        note: note.into(),
        billable: true,
    }
}

/// Resolves the conflict as it is now.
fn resolve(store: &mut Store, id: i64, keep: Keep, release: bool, now: Millis) -> bool {
    let Some(shown) = store.conflict(id).unwrap() else { return false };
    store.resolve_conflict(&shown, keep, release, now).unwrap()
}

/// Sent, then given a note here and another one there.
fn note_conflict(store: &mut Store, task: TaskId) -> i64 {
    let id = sent(store, task, 0, 60, "r1");
    set(store, id, 60, "mine");
    assert_eq!(read(store, &[noted(entry("r1", "t1", 0, 60), "theirs")]), pulled(0, 0, 0, 1));
    id
}

/// Sent, then edited here and deleted there.
fn gone_there(store: &mut Store, task: TaskId) -> i64 {
    let id = sent(store, task, 0, 60, "r1");
    set(store, id, 90, "");
    assert_eq!(gone(store, "r1"), pulled(0, 0, 0, 1));
    id
}

/// Sent, then discarded here and changed there.
fn gone_here(store: &mut Store, task: TaskId) -> i64 {
    let id = sent(store, task, 0, 60, "r1");
    store.discard(&[id], false).unwrap();
    assert_eq!(read(store, &[entry("r1", "t1", 0, 45)]), pulled(0, 0, 0, 1));
    id
}

/// The row's update is in flight.
fn claim(store: &mut Store, id: i64) {
    store.queue(&[id]).unwrap();
    assert!(store.mark_sending(id).unwrap());
}

fn next(store: &Store) -> Submission {
    store.next_submission("mock", LATER).unwrap().unwrap()
}

fn unsure(store: &Store, id: i64) -> bool {
    store
        .conn
        .query_row("SELECT sent_unsure FROM sessions WHERE id = ?1", [id], |r| r.get(0))
        .unwrap()
}

fn account_of(store: &Store, id: i64) -> Option<String> {
    store
        .conn
        .query_row("SELECT sent_account FROM sessions WHERE id = ?1", [id], |r| r.get(0))
        .unwrap()
}

// ---- Schema -----------------------------------------------------------------------

#[test]
fn a_database_of_schema_14_keeps_its_rows() {
    let dir = std::env::temp_dir().join(format!("quarter-test-{}-v14", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("quarter.db");
    let mut store = Store::open(&path).unwrap();
    catalog(&mut store);
    let t1 = store.task_by_remote_id("mock", "t1").unwrap().unwrap();
    let id = sent(&mut store, t1, 0, 60, "r1");
    store
        .conn
        .execute_batch(
            "DROP TABLE time_conflicts;
             DROP INDEX sessions_placed;
             ALTER TABLE sessions DROP COLUMN sent_task;
             ALTER TABLE sessions DROP COLUMN sent_account;
             ALTER TABLE sessions DROP COLUMN pulled_at;
             PRAGMA user_version = 14;",
        )
        .unwrap();
    let before = row_without_new_columns(&store);
    drop(store);
    let mut store = Store::open(&path).unwrap();
    let version: i32 = store.conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
    assert_eq!(version, 15);
    assert_eq!(row_without_new_columns(&store), before);
    assert_eq!(account_of(&store, id), None);
    // Read back, the old entry is matched and its account recorded.
    assert_eq!(read(&mut store, &[entry("r1", "t1", 0, 45)]), pulled(1, 0, 0, 0));
    assert_eq!(account_of(&store, id).as_deref(), Some(ME));
}

fn row_without_new_columns(store: &Store) -> (String, i64, String) {
    store
        .conn
        .query_row("SELECT status, sent_ms, remote_id FROM sessions", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap()
}

#[test]
fn reopening_keeps_a_conflict() {
    let dir = std::env::temp_dir().join(format!("quarter-test-{}-conflict", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("quarter.db");
    let mut store = Store::open(&path).unwrap();
    catalog(&mut store);
    let t1 = store.task_by_remote_id("mock", "t1").unwrap().unwrap();
    let id = note_conflict(&mut store, t1);
    let before = conflict(&store, id);
    drop(store);
    let store = Store::open(&path).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Conflict);
    assert_eq!(conflict(&store, id), before);
}

// ---- Merging ----------------------------------------------------------------------

#[test]
fn an_entry_read_back_unchanged_writes_nothing() {
    let (mut store, t1, _) = store();
    // Recorded with seconds; the provider returns whole minutes.
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(t1, at(0) + 42_000).unwrap(), |_| None, DRAFTS).unwrap();
    let id = store.apply(&t.stop(at(60) + 42_000).unwrap(), |_| None, DRAFTS).unwrap().unwrap();
    set(&mut store, id, 60, "a\nb");
    claim(&mut store, id);
    store.mark_sent(id, "r1", ME, T0).unwrap();
    unchanged(&mut store, &[noted(entry("r1", "t1", 0, 60), "a\r\nb ")], &[]);
    // Nor with a start or task the provider doesn't say.
    let bare = RemoteTime { started_at: None, ..noted(entry("r1", "", 0, 60), "a\nb") };
    unchanged(&mut store, &[bare], &[]);
}

#[test]
fn changes_made_there_are_taken_and_the_recording_kept() {
    let (mut store, t1, t2) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    let recording = |s: &SessionRecord| (s.started_at, s.ended_at, s.actual_ms, s.rounded_ms);
    let before = recording(&row(&store, id));
    let mut theirs = noted(entry("r1", "t2", 30, 45), "there");
    theirs.billable = false;
    assert_eq!(read(&mut store, std::slice::from_ref(&theirs)), pulled(1, 0, 0, 0));
    let s = row(&store, id);
    assert_eq!(s.status, SubmitStatus::Sent);
    assert_eq!(values(&store, id), (30, 45, "there".into(), false));
    assert_eq!((s.task_id, s.task_name.as_str()), (t2, "Copy"));
    assert_eq!(recording(&s), before);
    assert!(s.placed);
    unchanged(&mut store, &[theirs], &[]);
}

#[test]
fn a_task_and_project_unknown_here_are_added_hidden() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    let mut theirs = entry("r1", "t9", 0, 60);
    theirs.project_id = "p9".into();
    theirs.project_name = "Elsewhere".into();
    assert_eq!(read(&mut store, &[theirs]), pulled(1, 0, 0, 0));
    let s = row(&store, id);
    assert_eq!((s.task_name.as_str(), s.project.as_str()), ("Task t9", "Elsewhere"));
    assert_eq!(s.status, SubmitStatus::Sent);
    let cat = store.load_catalog("mock").unwrap();
    assert_eq!((cat.tasks.len(), cat.projects.len()), (2, 1));
    // An existing task keeps what it is.
    let t1_row = |store: &Store| -> (String, bool, bool) {
        store
            .conn
            .query_row("SELECT name, active, mine FROM tasks WHERE id = ?1", [t1.0], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap()
    };
    let before = t1_row(&store);
    assert_eq!(read(&mut store, &[entry("r1", "t1", 0, 60)]), pulled(1, 0, 0, 0));
    assert_eq!(t1_row(&store), before);
}

#[test]
fn different_fields_are_combined_and_revert_gives_what_is_there_now() {
    for release in [false, true] {
        let (mut store, t1, _) = store();
        let id = sent(&mut store, t1, 0, 60, "r1");
        assert!(store.edit_session(id, 60 * MINUTE, "mine", release).unwrap());
        let before = status(&store, id);
        assert_eq!(read(&mut store, &[entry("r1", "t1", 30, 45)]), pulled(1, 0, 0, 0));
        assert_eq!(status(&store, id), before);
        assert_eq!(values(&store, id), (30, 45, "mine".into(), true));
        assert!(store.revert(id).unwrap());
        assert_eq!(status(&store, id), SubmitStatus::Sent);
        assert_eq!(values(&store, id), (30, 45, String::new(), true));
        unchanged(&mut store, &[entry("r1", "t1", 30, 45)], &[]);
    }
}

#[test]
fn a_rejected_update_stays_rejected_after_a_merge() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    set(&mut store, id, 60, "mine");
    claim(&mut store, id);
    store.mark_failed(id, "no").unwrap();
    assert_eq!(read(&mut store, &[entry("r1", "t1", 0, 45)]), pulled(1, 0, 0, 0));
    let s = row(&store, id);
    assert_eq!((s.status, s.error.as_deref()), (SubmitStatus::UpdateFailed, Some("no")));
}

#[test]
fn the_same_change_on_both_sides_is_in_sync() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    set(&mut store, id, 45, "both");
    assert_eq!(read(&mut store, &[noted(entry("r1", "t1", 0, 45), "both")]), pulled(1, 0, 0, 0));
    assert_eq!(status(&store, id), SubmitStatus::Sent);
    // And edits are compared with that from here on.
    set(&mut store, id, 60, "");
    assert_eq!(status(&store, id), SubmitStatus::Edited);
    set(&mut store, id, 45, "both");
    assert_eq!(status(&store, id), SubmitStatus::Sent);
}

#[test]
fn a_missing_start_or_task_keeps_the_last_known_one() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    let bare = RemoteTime { started_at: None, ..entry("r1", "", 0, 45) };
    assert_eq!(read(&mut store, &[bare]), pulled(1, 0, 0, 0));
    assert_eq!(values(&store, id), (0, 45, String::new(), true));
    // The start added later is a change made there, not a conflict.
    assert_eq!(read(&mut store, &[entry("r1", "t1", 30, 45)]), pulled(1, 0, 0, 0));
    assert_eq!(values(&store, id), (30, 45, String::new(), true));
}

#[test]
fn an_unsure_update_is_settled_by_reading() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    set(&mut store, id, 60, "mine");
    claim(&mut store, id);
    store.mark_retry(id, "timeout", T0, true).unwrap();
    assert!(unsure(&store, id));
    // It did not land.
    assert_eq!(read(&mut store, &[entry("r1", "t1", 0, 60)]), pulled(0, 0, 0, 0));
    assert!(!unsure(&store, id));
    assert_eq!(status(&store, id), SubmitStatus::Resync);
    // It did.
    claim_again(&mut store, id);
    assert_eq!(read(&mut store, &[noted(entry("r1", "t1", 0, 60), "mine")]), pulled(1, 0, 0, 0));
    assert!(!unsure(&store, id));
    assert_eq!(status(&store, id), SubmitStatus::Sent);
}

fn claim_again(store: &mut Store, id: i64) {
    assert!(store.mark_sending(id).unwrap());
    store.mark_retry(id, "timeout", T0, true).unwrap();
}

#[test]
fn an_unsure_update_and_something_else_there_is_a_conflict() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    set(&mut store, id, 60, "mine");
    claim(&mut store, id);
    store.mark_retry(id, "timeout", T0, true).unwrap();
    assert!(store.revert(id).unwrap());
    // Quarter's equals the last known one, and still nothing is taken.
    assert_eq!(read(&mut store, &[noted(entry("r1", "t1", 0, 60), "other")]), pulled(0, 0, 0, 1));
    assert_eq!(conflict(&store, id).kind, ConflictKind::Fields(vec![Field::Note]));
    assert!(unsure(&store, id));
}

// ---- Conflicts --------------------------------------------------------------------

#[test]
fn a_field_changed_both_ways_is_a_conflict_that_touches_nothing() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    set(&mut store, id, 60, "mine");
    let before = row(&store, id);
    let theirs = noted(entry("r1", "t1", 30, 45), "theirs");
    assert_eq!(read(&mut store, std::slice::from_ref(&theirs)), pulled(0, 0, 0, 1));
    assert_eq!(row(&store, id), SessionRecord { status: SubmitStatus::Conflict, ..before });
    let c = conflict(&store, id);
    assert_eq!(c.session_id, id);
    assert_eq!(c.kind, ConflictKind::Fields(vec![Field::Note]));
    // The time changed there only, so both sides have it.
    assert_eq!(c.quarter, Some(version(t1, 30, 45, "mine")));
    assert_eq!(c.provider, Some(version(t1, 30, 45, "theirs")));
    unchanged(&mut store, &[theirs], &[]);
}

#[test]
fn a_conflict_follows_the_provider_and_goes_when_it_no_longer_is_one() {
    let (mut store, t1, _) = store();
    let id = note_conflict(&mut store, t1);
    let newer = noted(entry("r1", "t1", 0, 60), "newer");
    assert_eq!(read(&mut store, std::slice::from_ref(&newer)), pulled(1, 0, 0, 0));
    assert_eq!(conflict(&store, id).provider.unwrap().note, "newer");
    unchanged(&mut store, &[newer], &[]);
    // Back to what was sent: the edit made here is simply waiting again.
    assert_eq!(read(&mut store, &[entry("r1", "t1", 0, 45)]), pulled(1, 0, 0, 0));
    assert_eq!(status(&store, id), SubmitStatus::Edited);
    assert_eq!(values(&store, id), (0, 45, "mine".into(), true));
    assert_eq!(store.conflict(id).unwrap(), None);
}

#[test]
fn a_conflict_is_left_alone_by_everything_else() {
    let (mut store, t1, _) = store();
    let id = note_conflict(&mut store, t1);
    let before = row(&store, id);
    let writes = store.total_changes();
    assert_eq!(store.queue(&[id]).unwrap(), 0);
    assert_eq!(store.unqueue(&[id]).unwrap(), 0);
    assert_eq!(store.discard(&[id], true).unwrap(), 0);
    assert_eq!(store.restore(&[id], true).unwrap(), 0);
    assert!(!store.revert(id).unwrap());
    assert!(!store.edit_session(id, HOUR, "x", true).unwrap());
    assert!(!store.set_note(id, "x").unwrap());
    assert!(!store.add_note(id, "x").unwrap());
    assert!(!store.set_billable(id, false, true).unwrap());
    assert!(!store.mark_sending(id).unwrap());
    assert_eq!(store.total_changes(), writes);
    let created = [piece(t1, 0, 30, &[id])];
    assert_eq!(store.apply_edit(&edit_input(&[id], &created)).unwrap(), None);
    assert_eq!(row(&store, id), before);
    assert_eq!(store.next_submission("mock", LATER).unwrap(), None);
    assert_eq!(store.outbox_len("mock").unwrap(), 0);
    assert_eq!(store.unsubmitted_changes("mock").unwrap(), 0);
    assert_eq!(store.successor(id).unwrap(), id);
    assert!(SubmitStatus::Conflict.remote());
    let s = SubmitStatus::Conflict;
    assert!(!(s.editable() || s.local() || s.in_flight() || s.gone() || s.to_submit()));
}

#[test]
fn a_conflict_is_not_consolidated() {
    let rule = quarter_core::MergeRule {
        rounding: quarter_core::RoundingPolicy {
            increment_ms: 15 * MINUTE,
            mode: quarter_core::RoundingMode::Up,
        },
        align_ms: 0,
        utc_offset_ms: &|_| 0,
    };
    // With either of the two in conflict; without, they would be.
    for which in [Some(0), Some(1), None] {
        let (mut store, t1, _) = store();
        let ids = [sent(&mut store, t1, 0, 8, "r1"), draft(&mut store, t1, 8, 5)];
        if let Some(i) = which {
            let sql = "UPDATE sessions SET status = 'conflict' WHERE id = ?1";
            store.conn.execute(sql, [ids[i]]).unwrap();
        }
        let done = store.consolidate(ids[1], &rule, LATER).unwrap();
        assert_eq!(done == Consolidation::None, which.is_some(), "{which:?}");
    }
}

#[test]
fn resolving_fields() {
    let cases = [
        (Keep::Quarter, false, false, SubmitStatus::Edited, "mine"),
        (Keep::Quarter, true, false, SubmitStatus::Resync, "mine"),
        (Keep::Quarter, false, true, SubmitStatus::Resync, "mine"),
        (Keep::Provider, false, false, SubmitStatus::Sent, "theirs"),
        (Keep::Provider, true, true, SubmitStatus::Sent, "theirs"),
    ];
    for (keep, release, submitted, expected, note) in cases {
        let (mut store, t1, _) = store();
        let id = sent(&mut store, t1, 0, 60, "r1");
        assert!(store.edit_session(id, 60 * MINUTE, "mine", submitted).unwrap());
        let theirs = noted(entry("r1", "t1", 30, 45), "theirs");
        assert_eq!(read(&mut store, std::slice::from_ref(&theirs)), pulled(0, 0, 0, 1));
        assert!(resolve(&mut store, id, keep, release, LATER));
        assert_eq!(status(&store, id), expected, "{keep:?} {release} {submitted}");
        assert_eq!(values(&store, id), (30, 45, note.into(), true));
        assert_eq!(store.conflict(id).unwrap(), None);
        assert!(!resolve(&mut store, id, keep, release, LATER));
        // What was chosen is not asked about again.
        unchanged(&mut store, &[theirs], &[]);
        if expected != SubmitStatus::Sent {
            assert!(store.revert(id).unwrap());
            assert_eq!(values(&store, id), (30, 45, "theirs".into(), true));
        }
    }
}

#[test]
fn using_the_providers_field_keeps_what_only_changed_here() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    set(&mut store, id, 90, "mine");
    assert_eq!(read(&mut store, &[entry("r1", "t1", 0, 45)]), pulled(0, 0, 0, 1));
    assert_eq!(conflict(&store, id).kind, ConflictKind::Fields(vec![Field::Time]));
    assert!(resolve(&mut store, id, Keep::Provider, false, LATER));
    assert_eq!(status(&store, id), SubmitStatus::Edited);
    assert_eq!(values(&store, id), (0, 45, "mine".into(), true));
}

#[test]
fn descriptions_are_kept_without_outer_space() {
    let (mut store, ..) = store();
    let e = noted(entry("r7", "t1", 0, 45), "a\r\nb\n");
    assert_eq!(read_as(&mut store, ME, std::slice::from_ref(&e), &[], true), pulled(0, 1, 0, 0));
    let s = store.recent_sessions(1).unwrap().remove(0);
    assert_eq!(s.note, "a\nb");
    unchanged(&mut store, &[e], &[]);
    // So editing and editing back needs no update.
    set(&mut store, s.id, 60, "a\nb");
    set(&mut store, s.id, 45, "a\nb");
    assert_eq!(status(&store, s.id), SubmitStatus::Sent);
}

#[test]
fn keeping_a_task_changed_here_is_still_to_be_sent_and_can_be_reverted() {
    let (mut store, t1, t2) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    let theirs = entry("r1", "t2", 0, 60);
    assert_eq!(read(&mut store, std::slice::from_ref(&theirs)), pulled(1, 0, 0, 0));
    assert_eq!(row(&store, id).task_id, t2);
    // Moved back here, moved on there.
    store
        .conn
        .execute(
            "UPDATE sessions SET task_id = ?2, status = 'edited' WHERE id = ?1",
            [id, i64::from(t1.0)],
        )
        .unwrap();
    assert_eq!(read(&mut store, &[entry("r1", "t3", 0, 60)]), pulled(0, 0, 0, 1));
    assert_eq!(conflict(&store, id).kind, ConflictKind::Fields(vec![Field::Task]));
    assert_eq!(conflict(&store, id).quarter.unwrap().task_id, t1);
    assert!(resolve(&mut store, id, Keep::Quarter, false, LATER));
    assert_eq!(status(&store, id), SubmitStatus::Edited);
    // Same time and text, another task: not in sync.
    set(&mut store, id, 60, "");
    assert_eq!(status(&store, id), SubmitStatus::Edited);
    assert!(store.revert(id).unwrap());
    let s = row(&store, id);
    assert_eq!((s.status, s.task_name.as_str()), (SubmitStatus::Sent, "Task t3"));
}

#[test]
fn deleted_there_and_unedited_is_discarded() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    assert_eq!(gone(&mut store, "r1"), pulled(0, 0, 1, 0));
    let s = row(&store, id);
    assert_eq!((s.status, s.remote_id, s.remote_values), (SubmitStatus::Discarded, None, None));
    assert_eq!(account_of(&store, id), None);
    unchanged(&mut store, &[], &["r1"]);
    // Restoring logs it anew.
    store.restore(&[id], false).unwrap();
    store.queue(&[id]).unwrap();
    assert_eq!(next(&store).action, SubmitAction::Log { uncertain: false });
}

#[test]
fn deleted_there_and_here_is_finished() {
    for release in [false, true] {
        let (mut store, t1, _) = store();
        let id = sent(&mut store, t1, 0, 60, "r1");
        store.discard(&[id], release).unwrap();
        assert_eq!(gone(&mut store, "r1"), pulled(0, 0, 1, 0));
        assert_eq!(
            (status(&store, id), row(&store, id).remote_id),
            (SubmitStatus::Discarded, None)
        );
    }
}

#[test]
fn only_the_account_an_entry_was_sent_to_can_say_it_is_gone() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    let before = store.total_changes();
    assert_eq!(read_as(&mut store, "other", &[], &["r1"], false), pulled(0, 0, 0, 0));
    // Nor is its entry one of ours.
    let theirs = [entry("r1", "t1", 0, 45)];
    assert_eq!(read_as(&mut store, "other", &theirs, &[], true), pulled(0, 0, 0, 0));
    assert_eq!(store.total_changes(), before);
    assert_eq!(status(&store, id), SubmitStatus::Sent);
}

#[test]
fn an_entry_of_an_unknown_account_is_matched_by_task_or_start() {
    let forget = |store: &Store| {
        store.conn.execute("UPDATE sessions SET sent_account = NULL", []).unwrap();
    };
    // Neither: left alone, and it can't look deleted.
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    forget(&store);
    let before = store.total_changes();
    assert_eq!(read(&mut store, &[entry("r1", "t2", 30, 60)]), pulled(0, 0, 0, 0));
    assert_eq!(gone(&mut store, "r1"), pulled(0, 0, 0, 0));
    assert_eq!(store.total_changes(), before);
    // The same task, or the same start.
    for theirs in [entry("r1", "t1", 30, 60), entry("r1", "t2", 0, 60)] {
        forget(&store);
        assert_eq!(read(&mut store, std::slice::from_ref(&theirs)), pulled(1, 0, 0, 0));
        assert_eq!(account_of(&store, id).as_deref(), Some(ME));
        read(&mut store, &[entry("r1", "t1", 0, 60)]);
    }
    // Unchanged still records the account, once.
    forget(&store);
    assert_eq!(read(&mut store, &[entry("r1", "t1", 0, 60)]), pulled(0, 0, 0, 0));
    assert_eq!(account_of(&store, id).as_deref(), Some(ME));
    unchanged(&mut store, &[entry("r1", "t1", 0, 60)], &[]);
}

#[test]
fn gone_there_after_an_edit_here_is_a_conflict() {
    let (mut store, t1, _) = store();
    let id = gone_there(&mut store, t1);
    let c = conflict(&store, id);
    assert_eq!((c.kind, c.provider), (ConflictKind::GoneThere, None));
    assert_eq!(c.quarter, Some(version(t1, 0, 90, "")));
    unchanged(&mut store, &[], &["r1"]);
    // It is there after all.
    assert_eq!(read(&mut store, &[entry("r1", "t1", 0, 60)]), pulled(1, 0, 0, 0));
    assert_eq!(status(&store, id), SubmitStatus::Edited);
}

#[test]
fn resolving_gone_there() {
    let cases = [
        (Keep::Quarter, false, SubmitStatus::Draft),
        (Keep::Quarter, true, SubmitStatus::Queued),
        (Keep::Provider, true, SubmitStatus::Discarded),
    ];
    for (keep, release, expected) in cases {
        let (mut store, t1, _) = store();
        let id = gone_there(&mut store, t1);
        assert!(resolve(&mut store, id, keep, release, LATER));
        let s = row(&store, id);
        assert_eq!((s.status, s.remote_id, s.remote_values), (expected, None, None));
        assert_eq!(s.billable_ms, 90 * MINUTE);
    }
    // Submitted when it was found gone.
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    assert!(store.edit_session(id, 90 * MINUTE, "", true).unwrap());
    assert_eq!(gone(&mut store, "r1"), pulled(0, 0, 0, 1));
    assert!(resolve(&mut store, id, Keep::Quarter, false, LATER));
    assert_eq!(status(&store, id), SubmitStatus::Queued);
}

#[test]
fn deleted_here_and_changed_there_is_a_conflict() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    store.discard(&[id], false).unwrap();
    unchanged(&mut store, &[entry("r1", "t1", 0, 60)], &[]);
    assert_eq!(read(&mut store, &[entry("r1", "t1", 0, 45)]), pulled(0, 0, 0, 1));
    let c = conflict(&store, id);
    assert_eq!((c.kind, c.quarter), (ConflictKind::GoneHere, None));
    assert_eq!(c.provider, Some(version(t1, 0, 45, "")));
    unchanged(&mut store, &[entry("r1", "t1", 0, 45)], &[]);
    assert_eq!(read(&mut store, &[entry("r1", "t1", 0, 60)]), pulled(1, 0, 0, 0));
    assert_eq!(status(&store, id), SubmitStatus::MarkedDelete);
}

#[test]
fn resolving_gone_here() {
    let cases = [
        (Keep::Quarter, false, SubmitStatus::MarkedDelete, 60),
        (Keep::Quarter, true, SubmitStatus::Delete, 60),
        (Keep::Provider, false, SubmitStatus::Sent, 45),
    ];
    for (keep, release, expected, minutes) in cases {
        let (mut store, t1, _) = store();
        let id = gone_here(&mut store, t1);
        assert!(resolve(&mut store, id, keep, release, LATER));
        assert_eq!(status(&store, id), expected);
        assert_eq!(values(&store, id).1, minutes);
        unchanged(&mut store, &[entry("r1", "t1", 0, 45)], &[]);
    }
}

#[test]
fn requests_in_flight_are_left_alone() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    set(&mut store, id, 90, "");
    claim(&mut store, id);
    unchanged(&mut store, &[entry("r1", "t1", 0, 45)], &[]);
    unchanged(&mut store, &[], &["r1"]);
}

// ---- Importing --------------------------------------------------------------------

#[test]
fn an_entry_logged_there_is_imported_as_sent() {
    let (mut store, t1, _) = store();
    let mut theirs = noted(entry("r7", "t1", 0, 45), "there");
    theirs.billable = false;
    assert_eq!(
        read_as(&mut store, ME, std::slice::from_ref(&theirs), &[], false),
        pulled(0, 0, 0, 0)
    );
    assert_eq!(
        read_as(&mut store, ME, std::slice::from_ref(&theirs), &[], true),
        pulled(0, 1, 0, 0)
    );
    let s = store.recent_sessions(1).unwrap().remove(0);
    assert_eq!((s.status, s.task_id, s.remote_id.as_deref()), (SubmitStatus::Sent, t1, Some("r7")));
    assert_eq!(values(&store, s.id), (0, 45, "there".into(), false));
    assert_eq!((s.task_name.as_str(), s.client.as_str()), ("Task t1", "Acme"));
    assert!(s.manual() && s.placed);
    assert_eq!((s.started_at, s.actual_ms), (at(0), 45 * MINUTE));
    assert_eq!(account_of(&store, s.id).as_deref(), Some(ME));
    unchanged(&mut store, &[theirs], &[]);
    // It teaches nothing.
    assert!(store.context_tracked_sessions("mock", 0).unwrap().is_empty());
    assert!(store.task_usage("mock", 0).unwrap().is_empty());
    assert_eq!(store.last_tracked_end(LATER).unwrap(), None);
    // Edits work as on any sent entry.
    set(&mut store, s.id, 60, "there");
    assert!(store.revert(s.id).unwrap());
    assert_eq!(values(&store, s.id), (0, 45, "there".into(), false));
}

#[test]
fn entries_without_a_start_task_or_time_are_not_imported() {
    let (mut store, ..) = store();
    let entries = [
        RemoteTime { started_at: None, ..entry("a", "t1", 0, 45) },
        entry("b", "", 0, 45),
        entry("c", "t1", 0, 0),
    ];
    unchanged(&mut store, &entries, &[]);
}

#[test]
fn an_entry_listed_twice_is_imported_once() {
    let (mut store, ..) = store();
    let e = entry("r7", "t1", 0, 45);
    assert_eq!(read_as(&mut store, ME, &[e.clone(), e], &[], true), pulled(0, 1, 0, 0));
    assert_eq!(store.session_count().unwrap(), 1);
}

#[test]
fn what_an_unanswered_log_may_have_made_is_not_imported() {
    let (mut store, t1, _) = store();
    let id = draft(&mut store, t1, 0, 45);
    claim(&mut store, id);
    store.mark_retry(id, "timeout", T0, true).unwrap();
    unchanged(&mut store, &[entry("r7", "t1", 0, 45)], &[]);
    // Another task, length or start is another entry.
    let others = [entry("a", "t2", 0, 45), entry("b", "t1", 0, 30), entry("c", "t1", 1, 45)];
    assert_eq!(read_as(&mut store, ME, &others, &[], true), pulled(0, 3, 0, 0));
}

#[test]
fn an_unknown_task_is_imported_hidden() {
    let (mut store, ..) = store();
    let mut e = entry("r7", "t9", 0, 45);
    e.project_id = "p9".into();
    assert_eq!(read_as(&mut store, ME, &[e], &[], true), pulled(0, 1, 0, 0));
    let cat = store.load_catalog("mock").unwrap();
    assert_eq!((cat.tasks.len(), cat.projects.len()), (2, 1));
}

#[test]
fn linked_times_are_those_at_the_provider_in_the_range() {
    let (mut store, t1, _) = store();
    let a = sent(&mut store, t1, 0, 60, "r1");
    let moved = sent(&mut store, t1, 600, 60, "r2");
    let entry_edit = EntryEdit {
        id: moved,
        start: Some(at(60)),
        billable_ms: HOUR,
        note: "".into(),
        billable: None,
    };
    assert_eq!(store.edit_entries(&[entry_edit], false).unwrap(), None);
    let flying = sent(&mut store, t1, 120, 60, "r3");
    set(&mut store, flying, 90, "");
    claim(&mut store, flying);
    draft(&mut store, t1, 180, 60);
    store.conn.execute("UPDATE sessions SET sent_account = NULL WHERE id = ?1", [a]).unwrap();
    let ids = |from, to| {
        let mut v: Vec<(String, Option<String>)> = store
            .linked_times("mock", from, to)
            .unwrap()
            .into_iter()
            .map(|l| (l.remote_id, l.account))
            .collect();
        v.sort();
        v
    };
    let me = Some(ME.to_string());
    assert_eq!(ids(at(0), at(240)), [("r1".into(), None), ("r2".into(), me.clone())]);
    // By what was last sent.
    assert_eq!(ids(at(600), at(660)), [("r2".into(), me)]);
    assert!(store.linked_times("other", at(0), at(9999)).unwrap().is_empty());
}

#[test]
fn an_entry_moved_to_another_week_is_listed_there() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    let day = 24 * 60;
    assert_eq!(read(&mut store, &[entry("r1", "t1", 10 * day, 60)]), pulled(1, 0, 0, 0));
    let found = store.sessions_between(at(10 * day), at(11 * day)).unwrap();
    assert_eq!(found.iter().map(|s| s.id).collect::<Vec<_>>(), [id]);
    assert_eq!(store.sessions_on(at(10 * day), at(11 * day)).unwrap().len(), 1);
    assert!(store.sessions_between(at(0), at(day)).unwrap().is_empty());
}

#[test]
fn the_timer_is_never_touched() {
    let (mut store, t1, _) = store();
    let a = sent(&mut store, t1, 0, 60, "r1");
    sent(&mut store, t1, 60, 60, "r2");
    set(&mut store, a, 90, "");
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(t1, at(300)).unwrap(), |_| None, DRAFTS).unwrap();
    let state = store.load_state().unwrap();
    let entries = [entry("r2", "t2", 60, 45), entry("r7", "t9", 0, 45)];
    assert_eq!(read_as(&mut store, ME, &entries, &["r1"], true), pulled(1, 1, 0, 1));
    assert_eq!(store.load_state().unwrap(), state);
    assert_eq!(gone(&mut store, "r2"), pulled(0, 0, 1, 0));
    resolve(&mut store, a, Keep::Provider, false, LATER);
    assert_eq!(store.load_state().unwrap(), state);
    assert!(store.load_catalog("mock").unwrap().task(t1).is_some());
}

// ---- Before sending ---------------------------------------------------------------

/// Sent, edited to `mine`, and its update claimed.
fn updating(store: &mut Store, task: TaskId) -> (i64, Submission) {
    let id = sent(store, task, 0, 60, "r1");
    set(store, id, 60, "mine");
    store.queue(&[id]).unwrap();
    let sub = next(store);
    assert!(store.mark_sending(id).unwrap());
    (id, sub)
}

#[test]
fn what_the_check_before_sending_says() {
    let (mut store, t1, _) = store();
    let (_, sub) = updating(&mut store, t1);
    let same = entry("r1", "t1", 0, 60);
    let moved = entry("r1", "t1", 30, 60);
    let mine = noted(entry("r1", "t1", 0, 60), "mine");
    let clash = noted(entry("r1", "t1", 0, 60), "theirs");
    let refuse = SendCheck::Refuse("This entry isn't in the connected account");
    assert_eq!(sub.account.as_deref(), Some(ME));
    assert_eq!(sub.ours, Values::from(&mine));
    assert_eq!(sub.base, Some(Values::from(&same)));
    assert_eq!(sub.decide(ME, Some(&same)), SendCheck::Send);
    assert_eq!(sub.decide(ME, Some(&mine)), SendCheck::Send);
    assert_eq!(sub.decide(ME, Some(&moved)), SendCheck::Absorb);
    assert_eq!(sub.decide(ME, Some(&clash)), SendCheck::Absorb);
    assert_eq!(sub.decide(ME, None), SendCheck::Absorb);
    assert_eq!(sub.decide("other", None), refuse);
    assert_eq!(sub.decide("other", Some(&same)), refuse);

    let unknown = Submission { account: None, ..sub.clone() };
    assert_eq!(unknown.decide(ME, Some(&same)), SendCheck::Send);
    assert_eq!(unknown.decide(ME, Some(&entry("r1", "t2", 30, 60))), refuse);
    assert_eq!(unknown.decide(ME, None), refuse);

    let delete = Submission { action: SubmitAction::Delete("r1".into()), ..sub.clone() };
    assert_eq!(delete.decide(ME, Some(&same)), SendCheck::Send);
    assert_eq!(delete.decide(ME, Some(&mine)), SendCheck::Absorb);
    assert_eq!(delete.decide(ME, Some(&moved)), SendCheck::Absorb);
    assert_eq!(delete.decide(ME, None), SendCheck::AlreadyGone);
    assert_eq!(delete.decide("other", None), refuse);
    assert_eq!(delete.decide("other", Some(&same)), refuse);
    let legacy = Submission { account: None, ..delete.clone() };
    assert_eq!(legacy.decide(ME, None), SendCheck::AlreadyGone);

    let log = Submission { action: SubmitAction::Log { uncertain: false }, ..sub };
    assert_eq!(log.decide(ME, None), SendCheck::Send);
}

#[test]
fn absorbing_a_change_puts_the_update_back() {
    let (mut store, t1, _) = store();
    let (id, _) = updating(&mut store, t1);
    store.absorb_before_send(id, ME, Some(&entry("r1", "t1", 30, 45)), LATER).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Resync);
    assert_eq!(values(&store, id), (30, 45, "mine".into(), true));
    // Nothing was sent, so nothing is in doubt.
    assert!(!unsure(&store, id));
    let sub = next(&store);
    assert_eq!(sub.action, SubmitAction::Update("r1".into()));
    assert_eq!(sub.decide(ME, Some(&entry("r1", "t1", 30, 45))), SendCheck::Send);
}

#[test]
fn absorbing_can_leave_nothing_to_send_or_a_conflict() {
    let (mut store, t1, _) = store();
    let (id, _) = updating(&mut store, t1);
    let mine = noted(entry("r1", "t1", 0, 60), "mine");
    store.absorb_before_send(id, ME, Some(&mine), LATER).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Sent);
    assert_eq!(store.outbox_len("mock").unwrap(), 0);

    for theirs in [Some(noted(entry("r1", "t1", 0, 60), "theirs")), None] {
        let (mut store, t1, _) = self::store();
        let (id, _) = updating(&mut store, t1);
        store.absorb_before_send(id, ME, theirs.as_ref(), LATER).unwrap();
        assert_eq!(status(&store, id), SubmitStatus::Conflict);
        assert_eq!(store.outbox_len("mock").unwrap(), 0);
        assert!(resolve(&mut store, id, Keep::Quarter, false, LATER));
        let expected = if theirs.is_some() { SubmitStatus::Resync } else { SubmitStatus::Queued };
        assert_eq!(status(&store, id), expected);
    }
}

#[test]
fn absorbing_before_a_deletion() {
    let deleting = |store: &mut Store, task| {
        let id = sent(store, task, 0, 60, "r1");
        store.discard(&[id], true).unwrap();
        assert!(store.mark_sending(id).unwrap());
        id
    };
    let (mut store, t1, _) = store();
    let id = deleting(&mut store, t1);
    store.absorb_before_send(id, ME, Some(&entry("r1", "t1", 0, 45)), LATER).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Conflict);
    assert_eq!(conflict(&store, id).kind, ConflictKind::GoneHere);
    assert!(resolve(&mut store, id, Keep::Quarter, false, LATER));
    assert_eq!(status(&store, id), SubmitStatus::Delete);

    assert!(store.mark_sending(id).unwrap());
    store.absorb_before_send(id, ME, None, LATER).unwrap();
    assert_eq!((status(&store, id), row(&store, id).remote_id), (SubmitStatus::Discarded, None));
}

#[test]
fn a_cut_off_update_is_absorbed_as_unsure() {
    let (mut store, t1, _) = store();
    let (id, _) = updating(&mut store, t1);
    // Claimed again while still `updating`.
    let sub = next(&store);
    assert!(sub.unsure);
    assert!(store.mark_sending(id).unwrap());
    let other = noted(entry("r1", "t1", 0, 60), "other");
    assert_eq!(sub.decide(ME, Some(&other)), SendCheck::Absorb);
    store.absorb_before_send(id, ME, Some(&other), LATER).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Conflict);
}

// ---- Undo -------------------------------------------------------------------------

fn piece(task: TaskId, from: i64, to: i64, sources: &[i64]) -> NewEntry {
    NewEntry {
        task_id: task,
        started_at: at(from),
        ended_at: at(to),
        note: String::new(),
        billable_ms: None,
        placed: false,
        sources: sources.to_vec(),
    }
}

fn edit_input<'a>(superseded: &'a [i64], created: &'a [NewEntry]) -> EditInput<'a> {
    EditInput {
        request: "shorten",
        summary: "Shortened",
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

/// A sent entry shortened by a time edit; returns the replacement.
fn shortened(store: &mut Store, task: TaskId) -> i64 {
    let old = sent(store, task, 0, 60, "r1");
    let created = [piece(task, 0, 30, &[old])];
    let edit = store.apply_edit(&edit_input(&[old], &created)).unwrap().unwrap();
    store
        .conn
        .query_row("SELECT id FROM sessions WHERE edit_id = ?1", [edit], |r| r.get(0))
        .unwrap()
}

#[test]
fn an_edit_takes_the_task_and_account_along() {
    let (mut store, t1, _) = store();
    let new = shortened(&mut store, t1);
    assert_eq!(account_of(&store, new).as_deref(), Some(ME));
    store.undo_last_edit(T0 + 11 * HOUR).unwrap();
    let old = store.recent_sessions(1).unwrap().remove(0);
    assert_eq!(account_of(&store, old.id).as_deref(), Some(ME));
    assert_eq!(old.status, SubmitStatus::Sent);
}

#[test]
fn undo_and_redo_work_when_nothing_was_taken() {
    let (mut store, t1, _) = store();
    shortened(&mut store, t1);
    read(&mut store, &[entry("r1", "t1", 0, 60)]);
    assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
    read(&mut store, &[entry("r1", "t1", 0, 60)]);
    assert!(matches!(store.redo_last_edit().unwrap(), Undo::Redone(_)));
}

#[test]
fn an_edit_is_not_undone_over_a_change_made_there() {
    for theirs in [entry("r1", "t1", 0, 45), noted(entry("r1", "t1", 0, 45), "x")] {
        let (mut store, t1, _) = store();
        let new = shortened(&mut store, t1);
        read(&mut store, &[theirs]);
        let before = (row(&store, new), store.total_changes());
        let refused = store.undo_last_edit(LATER).unwrap();
        assert_eq!(refused, Undo::Changed("Shortened".into()));
        assert_eq!((row(&store, new), store.total_changes()), before);
    }
}

#[test]
fn an_edit_with_an_entry_in_conflict_is_not_undone() {
    let (mut store, t1, _) = store();
    let new = shortened(&mut store, t1);
    store.conn.execute("UPDATE sessions SET status = 'conflict' WHERE id = ?1", [new]).unwrap();
    assert_eq!(store.undo_last_edit(LATER).unwrap(), Undo::Changed("Shortened".into()));
}

#[test]
fn an_undone_edit_is_not_redone_over_a_change_made_there() {
    let (mut store, t1, _) = store();
    shortened(&mut store, t1);
    assert!(matches!(store.undo_last_edit(T0 + 11 * HOUR).unwrap(), Undo::Undone(_)));
    assert_eq!(read(&mut store, &[entry("r1", "t1", 0, 45)]), pulled(1, 0, 0, 0));
    let before = store.total_changes();
    assert_eq!(store.redo_last_edit().unwrap(), Undo::Changed("Shortened".into()));
    assert_eq!(store.total_changes(), before);
}

#[test]
fn a_change_taken_before_an_edit_does_not_stop_undo() {
    let (mut store, t1, _) = store();
    let old = sent(&mut store, t1, 0, 60, "r1");
    let read_at = RemoteRead {
        provider: "mock",
        account: ME,
        entries: &[entry("r1", "t1", 0, 45)],
        gone: &[],
        import: false,
        now: T0 + HOUR,
    };
    store.apply_remote_times(&read_at).unwrap();
    let created = [piece(t1, 0, 30, &[old])];
    store.apply_edit(&edit_input(&[old], &created)).unwrap().unwrap();
    assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
}

#[test]
fn another_version_or_kind_of_a_conflict_counts_as_updated_and_is_not_resolved_blindly() {
    let (mut store, t1, _) = store();
    let id = note_conflict(&mut store, t1);
    for theirs in [Some(noted(entry("r1", "t1", 0, 60), "newer")), None] {
        let shown = conflict(&store, id);
        let changed = match &theirs {
            Some(t) => read(&mut store, std::slice::from_ref(t)),
            None => gone(&mut store, "r1"),
        };
        assert_eq!(changed, pulled(1, 0, 0, 0));
        let writes = store.total_changes();
        for keep in [Keep::Quarter, Keep::Provider] {
            assert!(!store.resolve_conflict(&shown, keep, true, LATER).unwrap());
        }
        assert_eq!(store.total_changes(), writes);
        assert_eq!(status(&store, id), SubmitStatus::Conflict);
    }
}

// ---- Undo over the same change -----------------------------------------------------

#[test]
fn an_edit_is_not_undone_over_the_same_change_made_there() {
    for release in [false, true] {
        let (mut store, t1, _) = store();
        let old = sent(&mut store, t1, 0, 60, "r1");
        let created = [piece(t1, 0, 30, &[old])];
        store.apply_edit(&EditInput { release, ..edit_input(&[old], &created) }).unwrap().unwrap();
        assert_eq!(read(&mut store, &[entry("r1", "t1", 0, 30)]), pulled(1, 0, 0, 0));
        let writes = store.total_changes();
        assert_eq!(store.undo_last_edit(LATER).unwrap(), Undo::Changed("Shortened".into()));
        assert_eq!(store.total_changes(), writes);
    }
}

#[test]
fn an_undone_edit_is_not_redone_over_the_same_change_made_there() {
    for release in [false, true] {
        let (mut store, t1, _) = store();
        let old = sent(&mut store, t1, 0, 60, "r1");
        let created = [piece(t1, 0, 30, &[old])];
        store.apply_edit(&EditInput { release, ..edit_input(&[old], &created) }).unwrap().unwrap();
        if release {
            let sub = next(&store);
            assert!(store.mark_sending(sub.session_id).unwrap());
            store.mark_updated(sub.session_id, T0).unwrap();
        }
        assert!(matches!(store.undo_last_edit(T0 + 11 * HOUR).unwrap(), Undo::Undone(_)));
        // What undoing leaves to be sent, or (staged) nothing, is there already.
        let there = if release { 60 } else { 30 };
        read(&mut store, &[entry("r1", "t1", 0, there)]);
        assert_eq!(store.redo_last_edit().unwrap(), Undo::Changed("Shortened".into()));
    }
}

#[test]
fn an_edit_whose_own_update_turns_out_to_have_landed_can_be_undone() {
    let (mut store, t1, _) = store();
    let new = shortened(&mut store, t1);
    claim(&mut store, new);
    store.mark_retry(new, "timeout", T0, true).unwrap();
    assert_eq!(read(&mut store, &[entry("r1", "t1", 0, 30)]), pulled(1, 0, 0, 0));
    assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
}

// ---- Deletions of an edit in conflict ----------------------------------------------

/// Two sent hours merged into one, submitted: returns it and the one to delete.
fn merged(store: &mut Store, task: TaskId) -> (i64, i64) {
    let a = sent(store, task, 0, 60, "r1");
    let b = sent(store, task, 60, 60, "r2");
    let created = [piece(task, 0, 120, &[a, b])];
    let ids = [a, b];
    let input = EditInput { release: true, ..edit_input(&ids, &created) };
    let edit = store.apply_edit(&input).unwrap().unwrap();
    let sql = "SELECT id FROM sessions WHERE edit_id = ?1";
    (store.conn.query_row(sql, [edit], |r| r.get(0)).unwrap(), b)
}

/// The update of the merged entry is checked and ends in a conflict.
fn merge_conflict(store: &mut Store, new: i64, theirs: Option<&RemoteTime>) {
    let sub = next(store);
    assert_eq!(sub.session_id, new);
    assert!(store.mark_sending(new).unwrap());
    store.absorb_before_send(new, ME, theirs, LATER).unwrap();
    assert_eq!(status(store, new), SubmitStatus::Conflict);
}

#[test]
fn a_deletion_waits_while_its_edit_is_in_conflict() {
    for theirs in [Some(entry("r1", "t1", 0, 75)), None] {
        let (mut store, t1, _) = store();
        let (new, b) = merged(&mut store, t1);
        merge_conflict(&mut store, new, theirs.as_ref());
        assert_eq!(status(&store, b), SubmitStatus::Delete);
        assert_eq!(store.next_submission("mock", LATER).unwrap(), None);
        assert_eq!(store.outbox_len("mock").unwrap(), 0);
        // Submitting it again does not send it.
        assert_eq!(store.unqueue(&[b]).unwrap(), 1);
        let siblings = store.with_edit_siblings(&[new]).unwrap();
        assert!(siblings.contains(&b));
        assert_eq!(store.queue(&siblings).unwrap(), 1);
        assert_eq!(status(&store, b), SubmitStatus::Delete);
        assert_eq!(store.next_submission("mock", LATER).unwrap(), None);
    }
}

#[test]
fn a_deletion_already_cut_off_waits_too() {
    let (mut store, t1, _) = store();
    let (new, b) = merged(&mut store, t1);
    merge_conflict(&mut store, new, None);
    store.conn.execute("UPDATE sessions SET status = 'deleting' WHERE id = ?1", [b]).unwrap();
    assert_eq!(store.next_submission("mock", LATER).unwrap(), None);
    assert_eq!(store.outbox_len("mock").unwrap(), 0);
}

#[test]
fn resolving_with_the_providers_time_stages_the_deletions_again() {
    let time = Some(entry("r1", "t1", 0, 75));
    let cases = [
        (time.clone(), Keep::Provider, SubmitStatus::MarkedDelete),
        (None, Keep::Provider, SubmitStatus::MarkedDelete),
        (time, Keep::Quarter, SubmitStatus::Delete),
        (None, Keep::Quarter, SubmitStatus::Delete),
    ];
    for (theirs, keep, expected) in cases {
        let (mut store, t1, _) = store();
        let (new, b) = merged(&mut store, t1);
        merge_conflict(&mut store, new, theirs.as_ref());
        assert!(resolve(&mut store, new, keep, true, LATER));
        assert_eq!(status(&store, b), expected, "{keep:?} {theirs:?}");
        // What the user sees can be restored.
        if expected == SubmitStatus::MarkedDelete {
            assert_eq!(store.restore(&[b], false).unwrap(), 1);
            assert_eq!(status(&store, b), SubmitStatus::Sent);
        }
    }
}

#[test]
fn another_field_resolved_with_the_providers_lets_deletions_go_on() {
    let (mut store, t1, _) = store();
    let (new, b) = merged(&mut store, t1);
    store.conn.execute("UPDATE sessions SET note = 'mine' WHERE id = ?1", [new]).unwrap();
    merge_conflict(&mut store, new, Some(&noted(entry("r1", "t1", 0, 60), "theirs")));
    assert!(resolve(&mut store, new, Keep::Provider, true, LATER));
    assert_eq!(status(&store, b), SubmitStatus::Delete);
}

/// Undoing a split deletes the second half: an undone edit is a chain too.
#[test]
fn a_deletion_from_an_undone_edit_waits_as_well() {
    let (mut store, t1, _) = store();
    let a = sent(&mut store, t1, 0, 120, "r1");
    let created = [piece(t1, 0, 60, &[a]), piece(t1, 60, 120, &[a])];
    store.apply_edit(&EditInput { release: true, ..edit_input(&[a], &created) }).unwrap().unwrap();
    for rid in ["r1", "r2"] {
        let sub = next(&store);
        assert!(store.mark_sending(sub.session_id).unwrap());
        match sub.action {
            SubmitAction::Log { .. } => store.mark_sent(sub.session_id, rid, ME, T0).unwrap(),
            _ => store.mark_updated(sub.session_id, T0).unwrap(),
        }
    }
    store.undo_last_edit(LATER).unwrap();
    merge_conflict(&mut store, a, Some(&entry("r1", "t1", 0, 75)));
    assert_eq!(store.next_submission("mock", LATER).unwrap(), None);
}

#[test]
fn a_new_log_of_an_edit_in_conflict_still_goes_out() {
    let (mut store, t1, _) = store();
    let a = sent(&mut store, t1, 0, 120, "r1");
    let created = [piece(t1, 0, 60, &[a]), piece(t1, 60, 120, &[a])];
    store.apply_edit(&EditInput { release: true, ..edit_input(&[a], &created) }).unwrap().unwrap();
    let sql = "SELECT id FROM sessions WHERE status = 'resync'";
    let new = store.conn.query_row(sql, [], |r| r.get(0)).unwrap();
    store
        .conn
        .execute("UPDATE sessions SET next_attempt_at = ?1 WHERE status = 'queued'", [LATER])
        .unwrap();
    merge_conflict(&mut store, new, None);
    assert_eq!(next(&store).action, SubmitAction::Log { uncertain: false });
    assert_eq!(store.outbox_len("mock").unwrap(), 1);
}

// ---- Minor cases -------------------------------------------------------------------

#[test]
fn deleting_after_an_update_that_landed_is_no_conflict() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    set(&mut store, id, 90, "");
    claim(&mut store, id);
    store.mark_retry(id, "timeout", T0, true).unwrap();
    store.discard(&[id], true).unwrap();
    let theirs = entry("r1", "t1", 0, 90);
    assert_eq!(next(&store).decide(ME, Some(&theirs)), SendCheck::Send);
    unchanged(&mut store, &[theirs], &[]);
    // Something else there still is one.
    assert_eq!(next(&store).decide(ME, Some(&entry("r1", "t1", 0, 45))), SendCheck::Absorb);
    assert_eq!(read(&mut store, &[entry("r1", "t1", 0, 45)]), pulled(0, 0, 0, 1));
}

#[test]
fn using_the_providers_entry_keeps_the_seconds_of_its_start() {
    let (mut store, t1, _) = store();
    let mut t = Tracker::new(TrackerConfig::default(), TimerState::Idle);
    store.apply(&t.start(t1, at(0) + 45_000).unwrap(), |_| None, DRAFTS).unwrap();
    let id = store.apply(&t.stop(at(60) + 45_000).unwrap(), |_| None, DRAFTS).unwrap().unwrap();
    claim(&mut store, id);
    store.mark_sent(id, "r1", ME, T0).unwrap();
    store.discard(&[id], false).unwrap();
    read(&mut store, &[noted(entry("r1", "t1", 0, 60), "x")]);
    assert_eq!(conflict(&store, id).provider.unwrap().start, at(0) + 45_000);
    assert!(resolve(&mut store, id, Keep::Provider, false, LATER));
    store.discard(&[id], false).unwrap();
    store.restore(&[id], true).unwrap();
    assert_eq!(status(&store, id), SubmitStatus::Sent);
}

#[test]
fn a_removed_entry_also_deleted_there_leaves_undo_alone() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    store.apply_edit(&edit_input(&[id], &[])).unwrap().unwrap();
    assert_eq!(gone(&mut store, "r1"), pulled(0, 0, 1, 0));
    assert!(matches!(store.undo_last_edit(LATER + 1).unwrap(), Undo::Undone(_)));
}

#[test]
fn a_task_taken_from_the_provider_moves_only_that_span_in_learning() {
    let (mut store, t1, t2) = store();
    sent(&mut store, t1, 0, 60, "r1");
    sent(&mut store, t1, 60, 60, "r2");
    let spans = |store: &Store| {
        let mut v = store.context_tracked_sessions("mock", 0).unwrap();
        v.sort_by_key(|s| s.2);
        v
    };
    let before = spans(&store);
    assert_eq!(read(&mut store, &[entry("r1", "t2", 30, 45)]), pulled(1, 0, 0, 0));
    let mut expected = before;
    expected[0].0 = t2;
    assert_eq!(spans(&store), expected);
    assert!(store.all_context_associations("mock").unwrap().is_empty());
    assert_eq!(store.activity_count().unwrap(), 0);
    for table in ["context_forget", "context_exclusions", "review_settled", "email_routes"] {
        let sql = format!("SELECT COUNT(*) FROM {table}");
        let n: i64 = store.conn.query_row(&sql, [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "{table}");
    }
}

// ---- Deletions wait for the rest of their edit -------------------------------------

/// The session and action sent next, at `now`.
fn due(store: &Store, now: Millis) -> Option<(i64, SubmitAction)> {
    store.next_submission("mock", now).unwrap().map(|s| (s.session_id, s.action))
}

/// The update of the merged entry is backed off until [`LATER`].
fn back_off(store: &mut Store, id: i64) {
    assert!(store.mark_sending(id).unwrap());
    store.mark_retry(id, "timeout", LATER, false).unwrap();
}

#[test]
fn a_deletion_waits_for_an_update_that_is_backed_off() {
    let (mut store, t1, _) = store();
    let (new, b) = merged(&mut store, t1);
    back_off(&mut store, new);
    assert_eq!(due(&store, T0), None);
    // It is on its way, so both count.
    assert_eq!(store.outbox_len("mock").unwrap(), 2);
    // Later it turns out to be in conflict; the provider's time is kept.
    assert!(store.mark_sending(new).unwrap());
    store.absorb_before_send(new, ME, Some(&entry("r1", "t1", 0, 75)), LATER).unwrap();
    assert_eq!((due(&store, LATER), store.outbox_len("mock").unwrap()), (None, 0));
    assert!(resolve(&mut store, new, Keep::Provider, true, LATER));
    // Both entries are still there, and the hour can be kept.
    assert_eq!(due(&store, LATER), None);
    assert_eq!(status(&store, b), SubmitStatus::MarkedDelete);
    assert_eq!(values(&store, new).1 + values(&store, b).1, 135);
}

#[test]
fn a_freed_deletion_is_sent_next() {
    let (mut store, t1, _) = store();
    let (new, b) = merged(&mut store, t1);
    back_off(&mut store, new);
    assert!(store.mark_sending(new).unwrap());
    store.mark_updated(new, LATER).unwrap();
    assert_eq!(due(&store, T0), Some((b, SubmitAction::Delete("r2".into()))));
}

#[test]
fn a_deletion_waits_for_a_rejected_update_until_it_is_dealt_with() {
    let (mut store, t1, _) = store();
    let (new, b) = merged(&mut store, t1);
    assert!(store.mark_sending(new).unwrap());
    store.mark_failed(new, "no").unwrap();
    // The user has to fix it, so nothing is on its way.
    assert_eq!((due(&store, LATER), store.outbox_len("mock").unwrap()), (None, 0));
    // Fixed and submitted, it goes first.
    set(&mut store, new, 105, "");
    assert_eq!(store.queue(&[new]).unwrap(), 1);
    assert_eq!((due(&store, LATER).unwrap().0, store.outbox_len("mock").unwrap()), (new, 2));
    // Taken back instead, the change still waits, and so does the deletion.
    assert_eq!(store.unqueue(&[new]).unwrap(), 1);
    assert_eq!((due(&store, LATER), store.outbox_len("mock").unwrap()), (None, 0));
    assert_eq!(status(&store, b), SubmitStatus::Delete);
}

#[test]
fn a_deletion_waits_for_a_new_log_until_that_is_dealt_with() {
    let (mut store, t1, t2) = store();
    let a = sent(&mut store, t1, 0, 60, "r1");
    let created = [piece(t2, 0, 60, &[a])];
    store.apply_edit(&EditInput { release: true, ..edit_input(&[a], &created) }).unwrap().unwrap();
    let (log, action) = due(&store, LATER).unwrap();
    assert_eq!(action, SubmitAction::Log { uncertain: false });
    for (maybe, count) in [(false, 2), (true, 2)] {
        assert!(store.mark_sending(log).unwrap());
        store.mark_retry(log, "timeout", LATER + 1, maybe).unwrap();
        assert_eq!((due(&store, LATER), store.outbox_len("mock").unwrap()), (None, count));
    }
    assert!(store.mark_sending(log).unwrap());
    store.mark_failed(log, "no").unwrap();
    assert_eq!((due(&store, LATER), store.outbox_len("mock").unwrap()), (None, 0));
    store.discard(&[log], true).unwrap();
    assert_eq!(due(&store, LATER), Some((a, SubmitAction::Delete("r1".into()))));
}

#[test]
fn a_deletion_waits_through_a_chain_of_edits() {
    let (mut store, t1, _) = store();
    let (new, b) = merged(&mut store, t1);
    assert!(store.mark_sending(new).unwrap());
    store.mark_updated(new, T0).unwrap();
    // Split again before the deletion went out.
    let created = [piece(t1, 0, 60, &[new]), piece(t1, 60, 120, &[new])];
    let ids = [new];
    store.apply_edit(&EditInput { release: true, ..edit_input(&ids, &created) }).unwrap().unwrap();
    for _ in 0..2 {
        let (id, action) = due(&store, T0).unwrap();
        assert_ne!(id, b, "{action:?}");
        assert!(store.mark_sending(id).unwrap());
        match action {
            SubmitAction::Log { .. } => store.mark_sent(id, "r3", ME, T0).unwrap(),
            _ => {
                store.mark_retry(id, "timeout", LATER, false).unwrap();
                // The other piece goes on; the deletion still waits.
                let log = due(&store, T0).unwrap().0;
                assert!(log != b && log != id);
                assert!(store.mark_sending(log).unwrap());
                store.mark_sent(log, "r3", ME, T0).unwrap();
                assert_eq!(due(&store, T0), None);
                assert!(store.mark_sending(id).unwrap());
                store.mark_updated(id, T0).unwrap();
                break;
            }
        }
    }
    assert_eq!(due(&store, T0), Some((b, SubmitAction::Delete("r2".into()))));
}

#[test]
fn drafts_hold_deletions_and_submitted_results_go_first() {
    // A piece moved to another task is a new entry; taken back to a draft, the
    // time is still to be seen here.
    let (mut store, t1, t2) = store();
    let a = sent(&mut store, t1, 0, 60, "r1");
    let created = [piece(t2, 0, 60, &[a])];
    store.apply_edit(&EditInput { release: true, ..edit_input(&[a], &created) }).unwrap().unwrap();
    let log = due(&store, T0).unwrap().0;
    assert_eq!(store.unqueue(&[log]).unwrap(), 1);
    assert_eq!(status(&store, log), SubmitStatus::Draft);
    assert_eq!(due(&store, T0), None);

    let (mut store, t1, _) = self::store();
    let (new, _) = merged(&mut store, t1);
    store.discard(&[new], true).unwrap();
    assert_eq!(status(&store, new), SubmitStatus::Delete);
    let (id, _) = due(&store, T0).unwrap();
    assert_eq!(id, new);
    back_off(&mut store, id);
    assert_eq!(due(&store, T0), None);
}

#[test]
fn a_plain_deletion_is_not_held() {
    let (mut store, t1, _) = store();
    let (new, _) = merged(&mut store, t1);
    assert!(store.mark_sending(new).unwrap());
    store.mark_failed(new, "no").unwrap();
    let c = sent(&mut store, t1, 300, 60, "r3");
    store.discard(&[c], true).unwrap();
    assert_eq!(due(&store, T0), Some((c, SubmitAction::Delete("r3".into()))));
    assert_eq!(store.outbox_len("mock").unwrap(), 1);
}

/// A new edit forgets the undone ones, but not what they still have to send.
#[test]
fn a_deletion_from_a_forgotten_undone_edit_still_waits() {
    let (mut store, t1, _) = store();
    let a = sent(&mut store, t1, 0, 120, "r1");
    let created = [piece(t1, 0, 60, &[a]), piece(t1, 60, 120, &[a])];
    store.apply_edit(&EditInput { release: true, ..edit_input(&[a], &created) }).unwrap().unwrap();
    for rid in ["r1", "r2"] {
        let sub = next(&store);
        assert!(store.mark_sending(sub.session_id).unwrap());
        match sub.action {
            SubmitAction::Log { .. } => store.mark_sent(sub.session_id, rid, ME, T0).unwrap(),
            _ => store.mark_updated(sub.session_id, T0).unwrap(),
        }
    }
    store.undo_last_edit(LATER).unwrap();
    back_off(&mut store, a);
    assert_eq!(due(&store, T0), None);
    let other = draft(&mut store, t1, 300, 60);
    let ids = [other];
    store.apply_edit(&edit_input(&ids, &[piece(t1, 300, 330, &ids)])).unwrap().unwrap();
    assert_eq!(due(&store, T0), None);
}

// ---- A change taken back -----------------------------------------------------------

/// The ways a submitted merge can stop being submitted before it is taken back.
#[derive(Clone, Copy, Debug)]
enum TakenBack {
    /// Rejected, then reverted.
    Rejected,
    /// Backed off, taken out of the outbox, then reverted.
    Unqueued,
    /// Rejected, edited without submitting, then reverted.
    Edited,
}

#[test]
fn taking_a_merged_entry_back_does_not_delete_what_it_was_to_hold() {
    for way in [TakenBack::Rejected, TakenBack::Unqueued, TakenBack::Edited] {
        let (mut store, t1, _) = store();
        let (new, b) = merged(&mut store, t1);
        assert!(store.mark_sending(new).unwrap());
        match way {
            TakenBack::Unqueued => {
                store.mark_retry(new, "timeout", LATER, false).unwrap();
                assert_eq!(store.unqueue(&[new]).unwrap(), 1);
            }
            _ => store.mark_failed(new, "no").unwrap(),
        }
        if let TakenBack::Edited = way {
            assert!(store.edit_session(new, 120 * MINUTE, "x", false).unwrap());
        }
        assert_eq!(due(&store, LATER), None, "{way:?}");
        assert!(store.revert(new).unwrap());
        assert_eq!(status(&store, new), SubmitStatus::Sent);
        assert_eq!(status(&store, b), SubmitStatus::MarkedDelete, "{way:?}");
        assert_eq!(due(&store, LATER), None);
        // Submitting it again brings the deletion along.
        let ids = store.with_edit_siblings(&[new]).unwrap();
        assert_eq!(store.queue(&ids).unwrap(), 1);
        assert_eq!(due(&store, LATER), Some((b, SubmitAction::Delete("r2".into()))));
    }
}

#[test]
fn editing_a_merged_entry_back_to_what_was_sent_does_the_same() {
    for billable in [false, true] {
        let (mut store, t1, _) = store();
        let (new, b) = merged(&mut store, t1);
        assert!(store.mark_sending(new).unwrap());
        store.mark_failed(new, "no").unwrap();
        if billable {
            // Only the billable choice differs once the time is back.
            assert!(store.set_billable(new, false, false).unwrap());
            assert!(store.edit_session(new, HOUR, "", false).unwrap());
            assert_eq!(status(&store, b), SubmitStatus::Delete);
            assert!(store.set_billable(new, true, false).unwrap());
        } else {
            assert!(store.edit_session(new, HOUR, "", false).unwrap());
        }
        assert_eq!(status(&store, new), SubmitStatus::Sent);
        assert_eq!(status(&store, b), SubmitStatus::MarkedDelete);
        assert_eq!(due(&store, LATER), None);
    }
}

/// A split, sent and undone, with the update back to the whole rejected.
fn undone_split(store: &mut Store, task: TaskId) -> (i64, i64) {
    let a = sent(store, task, 0, 60, "r1");
    let created = [piece(task, 0, 30, &[a]), piece(task, 30, 60, &[a])];
    store.apply_edit(&EditInput { release: true, ..edit_input(&[a], &created) }).unwrap().unwrap();
    for rid in ["r1", "r2"] {
        let sub = next(store);
        assert!(store.mark_sending(sub.session_id).unwrap());
        match sub.action {
            SubmitAction::Log { .. } => store.mark_sent(sub.session_id, rid, ME, T0).unwrap(),
            _ => store.mark_updated(sub.session_id, T0).unwrap(),
        }
    }
    let second =
        store.conn.query_row("SELECT id FROM sessions WHERE remote_id = 'r2'", [], |r| r.get(0));
    store.undo_last_edit(T0 + 11 * HOUR).unwrap();
    claim(store, a);
    store.mark_failed(a, "no").unwrap();
    assert_eq!(due(store, LATER), None);
    (a, second.unwrap())
}

#[test]
fn a_second_edit_keeps_the_first_ones_deletion() {
    for conflicting in [false, true] {
        let (mut store, t1, _) = store();
        let (a, second) = undone_split(&mut store, t1);
        let created = [piece(t1, 0, 60, &[a])];
        let ids = [a];
        let input = EditInput { release: true, now: T0 + 12 * HOUR, ..edit_input(&ids, &created) };
        let edit = store.apply_edit(&input).unwrap();
        assert!(edit.is_some());
        assert_eq!(status(&store, second), SubmitStatus::MarkedDelete);
        let sub = next(&store);
        assert!(store.mark_sending(sub.session_id).unwrap());
        if conflicting {
            let theirs = entry("r1", "t1", 0, 45);
            store.absorb_before_send(sub.session_id, ME, Some(&theirs), LATER).unwrap();
        } else {
            store.mark_failed(sub.session_id, "no").unwrap();
        }
        assert_eq!(due(&store, LATER), None, "{conflicting}");
        if conflicting {
            assert!(resolve(&mut store, sub.session_id, Keep::Provider, true, LATER));
            assert_eq!(due(&store, LATER), None);
        }
        assert_eq!(status(&store, second), SubmitStatus::MarkedDelete);
    }
}

#[test]
fn a_deletion_staged_while_in_flight_is_still_finished() {
    let (mut store, t1, _) = store();
    let (new, b) = merged(&mut store, t1);
    merge_conflict(&mut store, new, None);
    // Cut off, or still out.
    store.conn.execute("UPDATE sessions SET status = 'deleting' WHERE id = ?1", [b]).unwrap();
    assert!(resolve(&mut store, new, Keep::Provider, true, LATER));
    assert_eq!(status(&store, b), SubmitStatus::MarkedDelete);
    store.mark_deleted(b).unwrap();
    let left: Option<String> = store
        .conn
        .query_row("SELECT remote_id FROM sessions WHERE id = ?1", [b], |r| r.get(0))
        .unwrap();
    assert_eq!(left, None);
}

// ---- The order of the outbox -------------------------------------------------------

#[test]
fn rows_that_keep_backing_off_do_not_starve_the_rest() {
    let (mut store, t1, _) = store();
    let ids = [0, 60, 120].map(|from| draft(&mut store, t1, from, 30));
    store.queue(&ids).unwrap();
    // Each pass over the first two takes longer than their back-off.
    for (at_ms, expected) in [(0, ids[0]), (1, ids[1]), (2, ids[2])] {
        let sub = store.next_submission("mock", T0 + at_ms * HOUR).unwrap().unwrap();
        assert_eq!(sub.session_id, expected);
        assert!(store.mark_sending(expected).unwrap());
        store.mark_retry(expected, "refused", T0 + at_ms * HOUR + MINUTE, false).unwrap();
    }
    // All due: the one that has waited longest, not the oldest entry.
    store
        .conn
        .execute("UPDATE sessions SET next_attempt_at = ?1 WHERE id = ?2", [T0 + 3 * HOUR, ids[0]])
        .unwrap();
    let sub = store.next_submission("mock", T0 + 5 * HOUR).unwrap().unwrap();
    assert_eq!(sub.session_id, ids[1]);
}

// ---- Reverting what an edit made ---------------------------------------------------

#[test]
fn a_reverted_edit_is_not_redone() {
    let (mut store, t1, _) = store();
    let (new, b) = merged(&mut store, t1);
    assert!(store.revert(new).unwrap());
    assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
    assert_eq!(store.redo_last_edit().unwrap(), Undo::Nothing);
    assert_eq!(status(&store, b), SubmitStatus::Sent);
}

#[test]
fn an_edit_made_after_a_reverted_one_is_redone_only_while_that_one_stands() {
    let (mut store, t1, _) = store();
    let (new, _) = merged(&mut store, t1);
    let other = draft(&mut store, t1, 200, 60);
    let created = [piece(t1, 200, 230, &[other])];
    store.apply_edit(&edit_input(&[other], &created)).unwrap().unwrap();
    assert!(store.revert(new).unwrap());
    // The later edit alone comes and goes.
    assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
    assert!(matches!(store.redo_last_edit().unwrap(), Undo::Redone(_)));
    // Both undone, the reverted one can't come back, so neither can what was
    // made after it.
    for _ in 0..2 {
        assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
    }
    assert_eq!(store.redo_last_edit().unwrap(), Undo::Nothing);
    assert_eq!(status(&store, other), SubmitStatus::Draft);
}

#[test]
fn reverting_an_entry_an_undone_edit_had_replaced_drops_the_redo() {
    let (mut store, t1, _) = store();
    let id = sent(&mut store, t1, 0, 60, "r1");
    set(&mut store, id, 45, "");
    let created = [piece(t1, 0, 30, &[id])];
    store.apply_edit(&edit_input(&[id], &created)).unwrap().unwrap();
    assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
    assert!(store.revert(id).unwrap());
    assert_eq!(store.redo_last_edit().unwrap(), Undo::Nothing);
}

#[test]
fn a_merge_holding_time_never_sent_is_undone_not_reverted() {
    for again in [false, true] {
        let (mut store, t1, _) = store();
        let a = sent(&mut store, t1, 0, 60, "r1");
        let d = draft(&mut store, t1, 60, 30);
        let created = [piece(t1, 0, 90, &[a, d])];
        store.apply_edit(&edit_input(&[a, d], &created)).unwrap().unwrap();
        let by_edit = |store: &Store| {
            let sql = "SELECT id FROM sessions WHERE status = 'edited' AND edit_id IS NOT NULL";
            store.conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap()
        };
        let mut new = by_edit(&store);
        if again {
            // The draft is one merge further back.
            let b = sent(&mut store, t1, 90, 60, "r2");
            let created = [piece(t1, 0, 150, &[new, b])];
            store.apply_edit(&edit_input(&[new, b], &created)).unwrap().unwrap();
            new = by_edit(&store);
        }
        let before = store.total_changes();
        assert!(store.revert_would_drop_time(new).unwrap());
        assert!(!store.revert(new).unwrap());
        assert_eq!(store.total_changes(), before);
        for _ in 0..=u8::from(again) {
            assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
        }
        assert_eq!(status(&store, d), SubmitStatus::Draft);
    }
}

#[test]
fn once_sent_as_itself_a_merge_with_a_draft_reverts() {
    let (mut store, t1, _) = store();
    let a = sent(&mut store, t1, 0, 60, "r1");
    let d = draft(&mut store, t1, 60, 30);
    let created = [piece(t1, 0, 90, &[a, d])];
    let ids = [a, d];
    let input = EditInput { release: true, ..edit_input(&ids, &created) };
    store.apply_edit(&input).unwrap().unwrap();
    let id = next(&store).session_id;
    assert!(store.mark_sending(id).unwrap());
    store.mark_updated(id, T0 + 11 * HOUR).unwrap();
    set(&mut store, id, 45, "");
    assert!(!store.revert_would_drop_time(id).unwrap());
    assert!(store.revert(id).unwrap());
    assert_eq!(values(&store, id).1, 90);
}

// ---- Random sequences --------------------------------------------------------------

/// xorshift: the same sequences every run.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// The provider's side of two sent hours.
struct Provider {
    entries: std::collections::BTreeMap<String, RemoteTime>,
    made: usize,
    /// Minutes of the two hours deleted there by someone else, or given up by
    /// the user: an entry shown as "Will delete" submitted, its deletion kept in
    /// a conflict, or the provider's version chosen over more time here.
    deleted: Vec<(i64, i64)>,
    deliberate: std::collections::HashSet<i64>,
}

impl Provider {
    fn span(e: &RemoteTime) -> (i64, i64) {
        let from = (e.started_at.unwrap() - T0).div_euclid(MINUTE);
        (from, from + e.minutes)
    }

    fn take(&mut self, id: &str, sent: &TimeEntry) {
        let mut e = entry(id, &sent.task_id, 0, sent.minutes);
        e.started_at = Some(sent.started_at);
        e.description = sent.description.clone();
        e.billable = sent.billable;
        self.entries.insert(id.into(), e);
    }

    fn read(&self, store: &mut Store) {
        let entries: Vec<RemoteTime> = self.entries.values().cloned().collect();
        let linked = store.linked_times("mock", at(-1000), at(1000)).unwrap();
        let gone: Vec<&str> = linked
            .iter()
            .map(|l| l.remote_id.as_str())
            .filter(|id| !self.entries.contains_key(*id))
            .collect();
        read_as(store, ME, &entries, &gone, false);
    }

    /// Sends what is due, some of it failing.
    fn pump(&mut self, store: &mut Store, random: &mut Random, now: Millis, fail: bool) {
        for _ in 0..100 {
            let Some(sub) = store.next_submission("mock", now).unwrap() else { return };
            let id = sub.session_id;
            assert!(store.mark_sending(id).unwrap());
            let remote = match &sub.action {
                SubmitAction::Log { .. } => None,
                SubmitAction::Update(r) | SubmitAction::Delete(r) => self.entries.get(r).cloned(),
            };
            match sub.decide(ME, remote.as_ref()) {
                SendCheck::Send => {}
                SendCheck::Absorb => {
                    store.absorb_before_send(id, ME, remote.as_ref(), now).unwrap();
                    continue;
                }
                SendCheck::AlreadyGone => {
                    store.mark_deleted(id).unwrap();
                    continue;
                }
                SendCheck::Refuse(why) => panic!("refused: {why}"),
            }
            // A log that may have landed is looked for first.
            if sub.action == (SubmitAction::Log { uncertain: true }) {
                let rows = store.recent_sessions(100).unwrap();
                let found = self.entries.values().find(|e| {
                    !rows.iter().any(|s| s.remote_id.as_ref() == Some(&e.id))
                        && e.started_at == Some(sub.entry.started_at)
                        && e.minutes == sub.entry.minutes
                        && e.description == sub.entry.description
                });
                if let Some(found) = found {
                    let found = found.id.clone();
                    store.mark_sent(id, &found, ME, now).unwrap();
                    continue;
                }
            }
            let outcome = if fail { random.below(12) } else { 11 };
            match outcome {
                // Not sent.
                0 => {
                    store.mark_retry(id, "x", now + 1500, false).unwrap();
                    return;
                }
                // Rejected, or refused before it was sent.
                1 => {
                    store.mark_failed(id, "x").unwrap();
                    continue;
                }
                // No answer, and it did not arrive.
                2 => {
                    store.mark_retry(id, "t", now + 1500, true).unwrap();
                    return;
                }
                // The app quits with a deletion out, which may or may not
                // have arrived.
                4 if matches!(sub.action, SubmitAction::Delete(_)) => {
                    if let SubmitAction::Delete(r) = &sub.action
                        && random.below(2) == 0
                    {
                        self.entries.remove(r);
                    }
                    assert_eq!(store.requeue_cut_off_deletions().unwrap(), 1);
                    return;
                }
                _ => {}
            }
            let mut logged = String::new();
            match &sub.action {
                SubmitAction::Update(r) => self.take(r, &sub.entry),
                SubmitAction::Delete(r) => _ = self.entries.remove(r),
                SubmitAction::Log { .. } => {
                    self.made += 1;
                    logged = format!("r{}", self.made);
                    self.take(&logged, &sub.entry);
                }
            }
            // It arrived, but no answer did.
            if outcome == 3 {
                store.mark_retry(id, "t", now + 1500, true).unwrap();
                return;
            }
            match sub.action {
                SubmitAction::Update(_) => store.mark_updated(id, now).unwrap(),
                SubmitAction::Delete(_) => store.mark_deleted(id).unwrap(),
                SubmitAction::Log { .. } => store.mark_sent(id, &logged, ME, now).unwrap(),
            }
        }
        panic!("the outbox does not drain");
    }

    /// The user takes the provider's version of an entry: they give up what of
    /// it is in no entry there.
    fn give_up(&mut self, s: &SessionRecord) {
        let from = (s.submit_start - T0).div_euclid(MINUTE);
        // Only this entry's chosen version counts. Another entry can still
        // overlap these minutes while its own shortening is waiting to send.
        let there: Vec<_> = s
            .remote_id
            .as_ref()
            .and_then(|id| self.entries.get(id))
            .map(Self::span)
            .into_iter()
            .collect();
        let unsent = (from..from + s.billable_ms / MINUTE)
            .filter(|m| !there.iter().any(|(a, b)| (*a..*b).contains(m)));
        self.deleted.extend(unsent.map(|m| (m, m + 1)));
    }

    /// The first minute of the two hours that is neither here, in an entry that
    /// is not on its way out, nor there.
    fn lost(&self, store: &Store) -> Option<i64> {
        let here = store.recent_sessions(100).unwrap();
        let here = here.iter().filter(|s| !s.status.gone()).map(|s| {
            let from = (s.submit_start - T0).div_euclid(MINUTE);
            (from, from + s.billable_ms / MINUTE)
        });
        let spans: Vec<_> = here
            .chain(self.entries.values().map(Self::span))
            .chain(self.deleted.iter().copied())
            .collect();
        (0..120).find(|m| !spans.iter().any(|(from, to)| (*from..*to).contains(m)))
    }
}

/// One random step: a time edit, undo or redo, U on an entry, an edit that
/// takes a change back, something done at the provider, a conflict resolved, or
/// the outbox sent with some requests failing.
fn step(store: &mut Store, provider: &mut Provider, random: &mut Random, now: Millis) -> String {
    let rows = store.recent_sessions(100).unwrap();
    let mut live: Vec<_> = rows.iter().filter(|s| !s.status.gone()).collect();
    live.sort_by_key(|s| (s.submit_start, s.id));
    if live.is_empty() {
        return String::new();
    }
    let i = random.below(live.len());
    let s = live[i];
    let (from, long) = ((s.submit_start - T0) / MINUTE, s.billable_ms / MINUTE);
    let other = |t: TaskId| {
        let ids = ["t1", "t2"].map(|r| store.task_by_remote_id("mock", r).unwrap().unwrap());
        if ids[0] == t { ids[1] } else { ids[0] }
    };
    match random.below(14) {
        kind @ 0..=2 => {
            let (ids, created) = match kind {
                0 if i + 1 < live.len() => {
                    let next = live[i + 1];
                    if from + long != (next.submit_start - T0) / MINUTE {
                        return String::new();
                    }
                    let ids = vec![s.id, next.id];
                    let to = from + long + next.billable_ms / MINUTE;
                    let created = vec![piece(s.task_id, from, to, &ids)];
                    (ids, created)
                }
                1 if long >= 30 => {
                    let (mid, to) = (from + long / 2, from + long);
                    let halves = [(from, mid), (mid, to)];
                    let created = halves.map(|(a, b)| piece(s.task_id, a, b, &[s.id]));
                    (vec![s.id], created.to_vec())
                }
                _ => (vec![s.id], vec![piece(other(s.task_id), from, from + long, &[s.id])]),
            };
            // To the minute: rounding would change how much time there is.
            let created: Vec<NewEntry> = created
                .into_iter()
                .map(|p| NewEntry { billable_ms: Some(p.ended_at - p.started_at), ..p })
                .collect();
            let release = random.below(3) > 0;
            let input = EditInput { release, now, ..edit_input(&ids, &created) };
            let done = store.apply_edit(&input).unwrap();
            format!("edit {ids:?} into {} release {release}: {done:?}", created.len())
        }
        3 => {
            let done = store.undo_last_edit(now).unwrap();
            format!("{done:?}")
        }
        4 => format!("{:?}", store.redo_last_edit().unwrap()),
        5 => {
            let done = store.revert(s.id).unwrap();
            if done {
                provider.give_up(s);
            }
            format!("revert {}: {done}", s.id)
        }
        6 => format!("unqueue {}: {}", s.id, store.unqueue(&[s.id]).unwrap()),
        7 => {
            // Back to what was sent, or another description.
            let (ms, note) = match &s.remote_values {
                Some(v) if random.below(2) == 0 => (v.billable_ms, v.note.clone()),
                _ => (s.billable_ms, format!("note {}", random.below(3))),
            };
            let release = random.below(2) == 0;
            let ok = store.edit_session(s.id, ms, &note, release).unwrap();
            // Typing less gives the rest up. Typing what was sent is taking
            // the change back, which gives up only what is not there.
            if ok && ms < s.billable_ms {
                if status(store, s.id) == SubmitStatus::Sent {
                    provider.give_up(s);
                } else {
                    let from = (s.submit_start - T0).div_euclid(MINUTE);
                    let cut = (from + ms / MINUTE, from + s.billable_ms / MINUTE);
                    provider.deleted.push(cut);
                }
            }
            format!("save {} {}m {note:?} release {release}: {ok}", s.id, ms / MINUTE)
        }
        8 => {
            let n = provider.entries.len();
            if n == 0 {
                return String::new();
            }
            let id = provider.entries.keys().nth(random.below(n)).unwrap().clone();
            let what = match random.below(3) {
                0 => {
                    provider.entries.get_mut(&id).unwrap().description =
                        format!("there {}", random.below(3));
                    "describe"
                }
                // Not lengthened: it would stand in for other minutes.
                1 => {
                    let e = provider.entries.get_mut(&id).unwrap();
                    if e.minutes <= 15 {
                        return String::new();
                    }
                    e.minutes -= 15;
                    let (_, end) = Provider::span(e);
                    provider.deleted.push((end, end + 15));
                    "shorten"
                }
                _ => {
                    let e = provider.entries.remove(&id).unwrap();
                    provider.deleted.push(Provider::span(&e));
                    "delete"
                }
            };
            provider.read(store);
            format!("there: {what} {id}")
        }
        9 => resolve_one(store, provider, random, now),
        12 => {
            let release = random.below(2) == 0;
            let done = store.discard(&[s.id], release).unwrap();
            if done > 0 {
                provider.deliberate.insert(s.id);
            }
            if done > 0 && (release || status(store, s.id) == SubmitStatus::Discarded) {
                provider.deleted.push((from, from + long));
            }
            format!("discard {} release {release}: {done}", s.id)
        }
        13 => {
            let candidates: Vec<_> = rows
                .iter()
                .filter(|s| {
                    matches!(
                        s.status,
                        SubmitStatus::Discarded
                            | SubmitStatus::MarkedDelete
                            | SubmitStatus::Delete
                            | SubmitStatus::DeleteFailed
                    )
                })
                .collect();
            if candidates.is_empty() {
                return String::new();
            }
            let id = candidates[random.below(candidates.len())].id;
            provider.deliberate.remove(&id);
            format!("restore {id}: {}", store.restore(&[id], false).unwrap())
        }
        kind => {
            if kind == 10 {
                queue_all(store, provider);
            }
            provider.pump(store, random, now, true);
            format!("send (submit all: {})", kind == 10)
        }
    }
}

fn queue_all(store: &mut Store, provider: &mut Provider) {
    let rows = store.recent_sessions(100).unwrap();
    let staged = rows.iter().filter(|s| {
        s.status == SubmitStatus::MarkedDelete
            || s.status == SubmitStatus::Delete && provider.deliberate.contains(&s.id)
    });
    for s in staged {
        let from = (s.submit_start - T0).div_euclid(MINUTE);
        provider.deleted.push((from, from + s.billable_ms / MINUTE));
        // The whole entry, which may be longer than what the row shows.
        let there = s.remote_id.as_ref().and_then(|r| provider.entries.get(r));
        provider.deleted.extend(there.map(Provider::span));
    }
    let ids: Vec<i64> = rows.iter().map(|s| s.id).collect();
    let ids = store.with_edit_siblings(&ids).unwrap();
    // Submit all: what is discarded or staged for deletion goes with it.
    store.queue(&ids).unwrap();
}

fn resolve_one(
    store: &mut Store,
    provider: &mut Provider,
    random: &mut Random,
    now: Millis,
) -> String {
    let rows = store.recent_sessions(100).unwrap();
    let Some(s) = rows.iter().find(|s| s.status == SubmitStatus::Conflict) else {
        return String::new();
    };
    let keep = if random.below(2) == 0 { Keep::Quarter } else { Keep::Provider };
    let release = random.below(2) == 0;
    assert!(resolve(store, s.id, keep, release, now));
    // Keeping a deletion made here over what changed there is a choice too.
    if keep == Keep::Provider {
        provider.give_up(s);
    } else if status(store, s.id) == SubmitStatus::Delete {
        let from = (s.submit_start - T0).div_euclid(MINUTE);
        provider.deleted.push((from, from + s.billable_ms / MINUTE));
        let there = s.remote_id.as_ref().and_then(|r| provider.entries.get(r));
        provider.deleted.extend(there.map(Provider::span));
    }
    format!("resolve {} {keep:?} release {release}", s.id)
}

/// Whatever happens, time that was sent is still to be seen here or is at the
/// provider, and once everything is submitted the outbox drains.
fn random_sequences(seed: u64, runs: usize) {
    let mut random = Random(seed);
    for run in 0..runs {
        let (mut store, t1, _) = store();
        sent(&mut store, t1, 0, 60, "r1");
        sent(&mut store, t1, 60, 60, "r2");
        let mut provider = Provider {
            entries: Default::default(),
            made: 2,
            deleted: Vec::new(),
            deliberate: Default::default(),
        };
        for (id, from) in [("r1", 0), ("r2", 60)] {
            provider.entries.insert(id.into(), entry(id, "t1", from, 60));
        }
        let mut now = LATER;
        let mut log = Vec::new();
        for _ in 0..16 {
            now += 2000;
            log.push(step(&mut store, &mut provider, &mut random, now));
            assert_eq!(provider.lost(&store), None, "run {run}: {log:#?}");
        }
        for _ in 0..8 {
            now += 2000;
            while !resolve_one(&mut store, &mut provider, &mut random, now).is_empty() {}
            log.push(format!(
                "settle before: {:?}",
                store
                    .recent_sessions(100)
                    .unwrap()
                    .iter()
                    .map(|s| (s.id, s.status, s.billable_ms / MINUTE))
                    .collect::<Vec<_>>()
            ));
            queue_all(&mut store, &mut provider);
            provider.pump(&mut store, &mut random, now, false);
            provider.read(&mut store);
            assert_eq!(
                provider.lost(&store),
                None,
                "seed {seed} run {run}, settling: {log:#?}\nrows: {:#?}\nthere: {:#?}",
                store.recent_sessions(100).unwrap(),
                provider.entries
            );
        }
        let settled =
            |s: &SessionRecord| matches!(s.status, SubmitStatus::Sent | SubmitStatus::Discarded);
        let rows = store.recent_sessions(100).unwrap();
        assert!(rows.iter().all(settled), "run {run}: {rows:#?}\n{log:#?}");
    }
}

#[test]
fn random_sequences_lose_no_time() {
    random_sequences(0x2545_f491_4f6c_dd1d, 60);
}

#[test]
fn a_held_deletion_says_what_it_waits_for() {
    let held = |store: &Store, id| row(store, id).held;
    let (mut store, t1, _) = store();
    let (new, b) = merged(&mut store, t1);
    assert_eq!((held(&store, new), held(&store, b)), (None, Some(Held::Unsent)));
    assert!(store.mark_sending(new).unwrap());
    assert_eq!(held(&store, b), Some(Held::Unsent));
    store.mark_failed(new, "no").unwrap();
    assert_eq!(held(&store, b), Some(Held::Stuck));
    assert_eq!(store.queue(&[new]).unwrap(), 1);
    merge_conflict(&mut store, new, None);
    assert_eq!(held(&store, b), Some(Held::Conflict));
    // Named: the one that holds it.
    let (name, start) = store.held_by(b).unwrap().unwrap();
    let other = row(&store, new);
    assert_eq!((name, start), (other.task_name, other.submit_start));
    assert_eq!(store.held_by(new).unwrap(), None);
    // As a week is loaded.
    let week = store.sessions_between(0, i64::MAX / 2).unwrap();
    assert_eq!(week.iter().find(|s| s.id == b).unwrap().held, Some(Held::Conflict));

    let (mut store, t1, _) = self::store();
    let (new, b) = merged(&mut store, t1);
    assert!(store.mark_sending(new).unwrap());
    store.mark_updated(new, LATER).unwrap();
    assert_eq!(held(&store, b), None);
}

/// Two sent hours merged and the merge sent: the deletion of the second is
/// claimed.
fn deletion_out(store: &mut Store, task: TaskId) -> (i64, i64) {
    let (new, b) = merged(store, task);
    assert!(store.mark_sending(new).unwrap());
    store.mark_updated(new, LATER).unwrap();
    assert!(store.mark_sending(b).unwrap());
    (new, b)
}

#[test]
fn a_deletion_whose_request_is_out_is_not_waiting() {
    let (mut store, t1, _) = store();
    let (new, b) = deletion_out(&mut store, t1);
    set(&mut store, new, 105, "");
    assert_eq!(status(&store, b), SubmitStatus::Deleting);
    assert_eq!((row(&store, b).held, store.held_by(b).unwrap()), (None, None));
}

#[test]
fn a_deletion_cut_off_by_quitting_waits_again_and_can_be_kept() {
    let (mut store, t1, _) = store();
    let (new, b) = deletion_out(&mut store, t1);
    set(&mut store, new, 105, "");
    assert_eq!(store.requeue_cut_off_deletions().unwrap(), 1);
    assert_eq!(status(&store, b), SubmitStatus::Delete);
    assert_eq!(row(&store, b).held, Some(Held::Stuck));
    // It may have landed: undoing the merge could lose the hour.
    assert!(row(&store, b).error.is_some());
    assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Blocked(_)));
    assert_eq!(store.restore(&[b], false).unwrap(), 1);
    assert_eq!(status(&store, b), SubmitStatus::Sent);

    // With nothing to wait for, it is simply sent again.
    let (mut store, t1, _) = self::store();
    let (_, b) = deletion_out(&mut store, t1);
    assert_eq!(store.requeue_cut_off_deletions().unwrap(), 1);
    assert_eq!(due(&store, T0), Some((b, SubmitAction::Delete("r2".into()))));
    assert_eq!(store.requeue_cut_off_deletions().unwrap(), 0);
}

/// The request got no answer, but the entry is gone.
#[test]
fn a_kept_entry_whose_deletion_had_landed_stays_in_view() {
    for reverted in [false, true] {
        let (mut store, t1, _) = store();
        let (_, b) = deletion_out(&mut store, t1);
        store.mark_retry(b, "timeout", LATER, true).unwrap();
        if reverted {
            assert!(store.revert(b).unwrap());
        } else {
            assert_eq!(store.restore(&[b], false).unwrap(), 1);
        }
        assert_eq!(status(&store, b), SubmitStatus::Sent);
        assert_eq!(gone(&mut store, "r2"), pulled(0, 0, 1, 0));
        assert_eq!(status(&store, b), SubmitStatus::Discarded, "reverted: {reverted}");
    }
}

/// The day said for a held deletion's other entry is the one it is listed on.
#[test]
fn the_entry_holding_a_deletion_is_dated_as_listed() {
    let (mut store, t1, _) = store();
    let (new, b) = merged(&mut store, t1);
    let sql = "UPDATE sessions SET submit_start = ?2, placed = 0 WHERE id = ?1";
    store.conn.execute(sql, params![new, at(3000)]).unwrap();
    assert_eq!(store.held_by(b).unwrap().unwrap().1, row(&store, new).started_at);
}

/// An edit saved and not submitted holds the deletion as much as a failed one.
#[test]
fn a_deletion_held_by_an_entry_only_to_be_submitted_says_so() {
    let (mut store, t1, _) = store();
    let (new, b) = merged(&mut store, t1);
    assert_eq!(store.unqueue(&[new]).unwrap(), 1);
    assert_eq!(status(&store, new), SubmitStatus::Edited);
    assert_eq!((due(&store, LATER), row(&store, b).held), (None, Some(Held::Stuck)));
}

/// One that goes through goes with the edit; one the user kept stays listed,
/// also if it then turns out to be gone.
#[test]
fn a_finished_deletion_is_hidden_and_a_kept_entry_is_not() {
    let (mut store, t1, _) = store();
    let (_, b) = deletion_out(&mut store, t1);
    store.mark_deleted(b).unwrap();
    assert_eq!(store.session(b).unwrap(), None);

    let (mut store, t1, _) = self::store();
    let (_, b) = deletion_out(&mut store, t1);
    assert_eq!(store.requeue_cut_off_deletions().unwrap(), 1);
    assert_eq!(store.restore(&[b], false).unwrap(), 1);
    // A late answer to the old request changes nothing.
    store.mark_deleted(b).unwrap();
    assert_eq!(status(&store, b), SubmitStatus::Sent);
    gone(&mut store, "r2");
    assert_eq!(status(&store, b), SubmitStatus::Discarded);
}

/// B's deletion went out and got no answer, by `quit` or by a failed request;
/// taken back with U, it is only staged.
fn unanswered_then_unqueued(store: &mut Store, task: TaskId, quit: bool) -> (i64, i64) {
    let (new, b) = deletion_out(store, task);
    if quit {
        assert_eq!(store.requeue_cut_off_deletions().unwrap(), 1);
    } else {
        store.mark_retry(b, "timeout", LATER, true).unwrap();
    }
    assert_eq!(store.unqueue(&[b]).unwrap(), 1);
    assert_eq!(status(store, b), SubmitStatus::MarkedDelete);
    (new, b)
}

#[test]
fn a_staged_deletion_that_may_have_landed_blocks_undo_and_redo() {
    for quit in [true, false] {
        let (mut store, t1, _) = store();
        let (new, b) = unanswered_then_unqueued(&mut store, t1, quit);
        let blocked = |store: &mut Store| {
            assert!(row(store, b).error.is_some(), "quit: {quit}");
            assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Blocked(_)));
        };
        blocked(&mut store);
        // Staged again, and submitted again, it is as doubtful.
        crate::remote::stage_deletions(&store.conn, new).unwrap();
        blocked(&mut store);
        assert_eq!(store.queue(&[b]).unwrap(), 1);
        blocked(&mut store);
    }
}

/// One staged while its request is out has had an attempt too.
#[test]
fn staging_a_deletion_that_is_out_leaves_it_doubtful() {
    let (mut store, t1, _) = store();
    let (new, b) = deletion_out(&mut store, t1);
    crate::remote::stage_deletions(&store.conn, new).unwrap();
    assert_eq!(status(&store, b), SubmitStatus::MarkedDelete);
    assert!(row(&store, b).error.is_some());
}

#[test]
fn a_read_that_finds_the_entry_unchanged_lets_the_edit_be_undone() {
    for (quit, unqueued) in [(true, true), (false, true), (false, false)] {
        let (mut store, t1, _) = store();
        let (_, b) = deletion_out(&mut store, t1);
        store.mark_retry(b, "timeout", LATER, true).unwrap();
        if quit || unqueued {
            assert_eq!(store.unqueue(&[b]).unwrap(), 1);
        }
        let there = [entry("r2", "t1", 60, 60)];
        assert_eq!(read(&mut store, &there), pulled(1, 0, 0, 0));
        assert_eq!(row(&store, b).error, None);
        // Once: the next one writes nothing.
        let changes = store.conn.total_changes();
        assert_eq!(read(&mut store, &there), pulled(0, 0, 0, 0));
        assert_eq!(store.conn.total_changes(), changes);
        assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
    }
}

#[test]
fn a_staged_deletion_never_tried_does_not_block() {
    let (mut store, t1, _) = store();
    let (new, b) = merged(&mut store, t1);
    assert!(store.mark_sending(new).unwrap());
    store.mark_updated(new, LATER).unwrap();
    assert_eq!(store.unqueue(&[b]).unwrap(), 1);
    assert_eq!(row(&store, b).error, None);
    assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
}

#[test]
fn discarding_then_reverting_a_rejected_merge_keeps_the_other_hour() {
    let (mut store, t1, _) = store();
    let (new, b) = merged(&mut store, t1);
    assert!(store.mark_sending(new).unwrap());
    store.mark_failed(new, "rejected").unwrap();
    store.discard(&[new], false).unwrap();
    assert_eq!(due(&store, LATER), None);
    assert!(store.revert(new).unwrap());
    assert_eq!(status(&store, b), SubmitStatus::MarkedDelete);
    assert_eq!(due(&store, LATER), None);
}

#[test]
fn submitting_a_discarded_merge_deletes_it_before_its_sources() {
    let (mut store, t1, _) = store();
    let (new, b) = merged(&mut store, t1);
    assert!(store.mark_sending(new).unwrap());
    store.mark_failed(new, "rejected").unwrap();
    store.discard(&[new], true).unwrap();
    assert_eq!(due(&store, LATER), Some((new, SubmitAction::Delete("r1".into()))));
    assert!(store.mark_sending(new).unwrap());
    store.mark_deleted(new).unwrap();
    assert_eq!(due(&store, LATER), Some((b, SubmitAction::Delete("r2".into()))));
}

#[test]
fn keeping_an_uncertain_deletion_preserves_the_undo_guard_until_a_read() {
    let (mut store, t1, _) = store();
    let (new, b) = unanswered_then_unqueued(&mut store, t1, true);
    assert_eq!(store.restore(&[b], false).unwrap(), 1);
    assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Blocked(_)));
    read(&mut store, &[entry("r2", "t1", 60, 60)]);
    assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
    assert!(store.recent_sessions(10).unwrap().iter().all(|s| s.id != new));
}

#[test]
fn a_deletion_not_sent_does_not_block_undo() {
    let (mut store, t1, _) = store();
    let (_, b) = deletion_out(&mut store, t1);
    store.mark_retry(b, "offline before sending", LATER, false).unwrap();
    store.unqueue(&[b]).unwrap();
    assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
}

#[test]
fn a_result_deleted_after_a_split_does_not_deadlock_another_deletion() {
    let (mut store, t1, _) = store();
    let a = sent(&mut store, t1, 0, 60, "r1");
    let created = [piece(t1, 0, 30, &[a]), piece(t1, 30, 60, &[a])];
    store.apply_edit(&EditInput { release: true, ..edit_input(&[a], &created) }).unwrap();
    for r in ["r1", "r2"] {
        let sub = next(&store);
        store.mark_sending(sub.session_id).unwrap();
        if matches!(sub.action, SubmitAction::Log { .. }) {
            store.mark_sent(sub.session_id, r, ME, LATER).unwrap();
        } else {
            store.mark_updated(sub.session_id, LATER).unwrap();
        }
    }
    let ids: Vec<_> = store.recent_sessions(10).unwrap().iter().map(|s| s.id).collect();
    store.discard(&ids, true).unwrap();
    for _ in 0..2 {
        let sub = next(&store);
        store.mark_sending(sub.session_id).unwrap();
        store.mark_deleted(sub.session_id).unwrap();
    }
    assert_eq!(due(&store, LATER), None);
}

#[test]
#[ignore = "longer deterministic coverage for branch review"]
fn stress_remote_edit_sequences() {
    for seed in 1..=20 {
        random_sequences(0x2545_f491_4f6c_dd1d ^ seed, 150);
    }
}

#[test]
fn reverting_an_undone_split_preserves_the_piece_redo_can_recover() {
    let (mut store, t1, _) = store();
    let a = sent(&mut store, t1, 0, 60, "r1");
    let created = [piece(t1, 0, 30, &[a]), piece(t1, 30, 60, &[a])];
    store.apply_edit(&edit_input(&[a], &created)).unwrap();
    let first: i64 = store
        .conn
        .query_row("SELECT id FROM sessions WHERE remote_id = 'r1'", [], |r| r.get(0))
        .unwrap();
    claim(&mut store, first);
    store.mark_updated(first, T0 + HOUR).unwrap();
    store.undo_last_edit(T0 + 12 * HOUR).unwrap();
    claim(&mut store, a);
    store.mark_failed(a, "rejected").unwrap();
    let before = store.total_changes();
    assert!(store.revert_would_drop_time(a).unwrap());
    assert!(!store.revert(a).unwrap());
    assert_eq!(store.total_changes(), before);
    assert!(matches!(store.redo_last_edit().unwrap(), Undo::Redone(_)));
}

#[test]
fn a_merge_cannot_revert_away_time_whose_original_was_deleted() {
    let (mut store, t1, _) = store();
    let (new, b) = merged(&mut store, t1);
    store.mark_sending(new).unwrap();
    store.mark_updated(new, T0 + 11 * HOUR).unwrap();
    store.mark_sending(b).unwrap();
    store.mark_deleted(b).unwrap();
    // A later edit inherits the confirmed 120 minutes. Its own inherited
    // base is safe to restore; the first merge no longer depends on r2.
    let created = [piece(t1, 0, 90, &[new])];
    store.apply_edit(&edit_input(&[new], &created)).unwrap();
    let id: i64 = store
        .conn
        .query_row("SELECT id FROM sessions WHERE remote_id = 'r1'", [], |r| r.get(0))
        .unwrap();
    assert!(!store.revert_would_drop_time(id).unwrap());
    assert!(store.revert(id).unwrap());
    assert_eq!(values(&store, id).1, 120);
}

#[test]
fn upgrading_an_older_staged_deletion_keeps_its_doubt() {
    let dir =
        std::env::temp_dir().join(format!("quarter-test-{}-deletion-doubt", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("quarter.db");
    let mut store = Store::open(&path).unwrap();
    catalog(&mut store);
    let task = store.task_by_remote_id("mock", "t1").unwrap().unwrap();
    let (_, b) = unanswered_then_unqueued(&mut store, task, true);
    store.conn.execute_batch("ALTER TABLE sessions DROP COLUMN delete_unsure").unwrap();
    drop(store);
    let mut store = Store::open(&path).unwrap();
    store.restore(&[b], false).unwrap();
    assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Blocked(_)));
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

// ---- Sent entries moved to another day ---------------------------------------------

/// Minutes from one day to the next.
const DAY: i64 = 24 * 60;

/// A sent hour moved one day on by a time edit: returns it and its replacement.
fn moved_a_day(store: &mut Store, task: TaskId, release: bool) -> (i64, i64) {
    let old = sent(store, task, 0, 60, "r1");
    let created = [piece(task, DAY, DAY + 60, &[old])];
    let edit =
        store.apply_edit(&EditInput { release, ..edit_input(&[old], &created) }).unwrap().unwrap();
    let sql = "SELECT id FROM sessions WHERE edit_id = ?1";
    (old, store.conn.query_row(sql, [edit], |r| r.get(0)).unwrap())
}

/// The sessions that have an entry at the provider.
fn holders(store: &Store) -> Vec<(i64, String)> {
    let mut stmt = store
        .conn
        .prepare("SELECT id, remote_id FROM sessions WHERE remote_id IS NOT NULL ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect()
}

/// Replaced or undone, so not listed.
fn hidden(store: &Store, id: i64) -> bool {
    let sql = "SELECT status = 'superseded' FROM sessions WHERE id = ?1";
    store.conn.query_row(sql, [id], |r| r.get(0)).unwrap()
}

/// The next thing to send updates `r1`, for session `id`, to start at `from`.
fn update_due(store: &Store, id: i64, from: i64) -> Submission {
    let sub = next(store);
    assert_eq!((sub.session_id, &sub.action), (id, &SubmitAction::Update("r1".into())));
    assert_eq!((sub.entry.started_at, sub.entry.minutes), (at(from), 60));
    sub
}

/// Sends that update; nothing else is left to do.
fn deliver_update(store: &mut Store, id: i64, from: i64) {
    let sub = update_due(store, id, from);
    assert_eq!(sub.decide(ME, sub.base.as_ref().map(as_entry).as_ref()), SendCheck::Send);
    assert!(store.mark_sending(id).unwrap());
    store.mark_updated(id, T0).unwrap();
    assert_eq!(status(store, id), SubmitStatus::Sent);
    assert_eq!(due(store, LATER), None);
    assert_eq!(holders(store), [(id, "r1".to_string())]);
}

/// The provider's `r1` with these values.
fn as_entry(v: &Values) -> RemoteTime {
    RemoteTime {
        started_at: v.start,
        minutes: v.minutes,
        description: v.note.clone(),
        billable: v.billable,
        ..entry("r1", &v.task, 0, 0)
    }
}

#[test]
fn a_sent_entry_moved_to_another_day_is_updated_there_and_back() {
    for release in [false, true] {
        let (mut store, t1, _) = store();
        let (old, new) = moved_a_day(&mut store, t1, release);
        assert_eq!(holders(&store), [(new, "r1".to_string())]);
        assert!(hidden(&store, old));
        if !release {
            assert_eq!(status(&store, new), SubmitStatus::Edited);
            assert_eq!(due(&store, LATER), None);
            store.queue(&[new]).unwrap();
        }
        deliver_update(&mut store, new, DAY);

        assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
        assert!(hidden(&store, new));
        deliver_update(&mut store, old, 0);

        // What was sent is redone as sent.
        assert!(matches!(store.redo_last_edit().unwrap(), Undo::Redone(_)));
        assert!(hidden(&store, old));
        deliver_update(&mut store, new, DAY);
    }
}

#[test]
fn undoing_a_move_before_it_was_sent_sends_nothing() {
    let (mut store, t1, _) = store();
    let (old, new) = moved_a_day(&mut store, t1, false);
    assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
    assert_eq!((status(&store, old), due(&store, LATER)), (SubmitStatus::Sent, None));
    assert_eq!(holders(&store), [(old, "r1".to_string())]);
    assert!(matches!(store.redo_last_edit().unwrap(), Undo::Redone(_)));
    assert_eq!((status(&store, new), due(&store, LATER)), (SubmitStatus::Edited, None));
    assert_eq!(holders(&store), [(new, "r1".to_string())]);
}

#[test]
fn a_failed_move_is_retried_as_an_update() {
    // No answer (it may have landed or not), a refusal before writing, and a
    // rejection.
    for failure in ["cut off", "not sent", "rejected"] {
        let (mut store, t1, _) = store();
        let (_, new) = moved_a_day(&mut store, t1, true);
        assert!(store.mark_sending(new).unwrap());
        match failure {
            "rejected" => {
                store.mark_failed(new, "no").unwrap();
                assert_eq!(status(&store, new), SubmitStatus::UpdateFailed);
                assert_eq!(due(&store, LATER), None);
                store.queue(&[new]).unwrap();
            }
            _ => store.mark_retry(new, "timeout", T0, failure == "cut off").unwrap(),
        }
        assert_eq!(holders(&store), [(new, "r1".to_string())], "{failure}");
        let sub = update_due(&store, new, DAY);
        assert_eq!(sub.decide(ME, Some(&entry("r1", "t1", 0, 60))), SendCheck::Send);
        if failure == "cut off" {
            assert_eq!(sub.decide(ME, Some(&entry("r1", "t1", DAY, 60))), SendCheck::Send);
        }
        deliver_update(&mut store, new, DAY);
    }
}

#[test]
fn undoing_a_rejected_move_updates_the_entry_back() {
    let (mut store, t1, _) = store();
    let (old, new) = moved_a_day(&mut store, t1, true);
    assert!(store.mark_sending(new).unwrap());
    store.mark_failed(new, "no").unwrap();
    assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
    assert!(hidden(&store, new));
    deliver_update(&mut store, old, 0);
}

#[test]
fn undoing_a_move_that_may_have_landed_never_logs_again() {
    let (mut store, t1, _) = store();
    let (old, new) = moved_a_day(&mut store, t1, true);
    assert!(store.mark_sending(new).unwrap());
    store.mark_retry(new, "timeout", T0, true).unwrap();
    assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
    let sub = update_due(&store, old, 0);
    assert_eq!(sub.decide(ME, Some(&entry("r1", "t1", 0, 60))), SendCheck::Send);
    // It had landed: the old day can't be told from a change made there, so
    // the user chooses.
    let there = entry("r1", "t1", DAY, 60);
    assert_eq!(sub.decide(ME, Some(&there)), SendCheck::Absorb);
    assert!(store.mark_sending(old).unwrap());
    store.absorb_before_send(old, ME, Some(&there), LATER).unwrap();
    assert_eq!(status(&store, old), SubmitStatus::Conflict);
    assert!(resolve(&mut store, old, Keep::Quarter, true, LATER));
    update_due(&store, old, 0);
    assert_eq!(holders(&store), [(old, "r1".to_string())]);
}

#[test]
fn a_move_across_a_clock_change_is_aligned_by_the_new_day() {
    // Clocks go half an hour forward between the two days.
    let offset = |t: Millis| if t < at(DAY / 2) { 0 } else { 30 * MINUTE };
    for placed in [false, true] {
        let (mut store, t1, _) = store();
        // Off the hour, so aligning it again would show.
        let old = sent(&mut store, t1, 7, 60, "r1");
        let was = row(&store, old).submit_start;
        let created = [NewEntry { placed, ..piece(t1, DAY + 7, DAY + 67, &[old]) }];
        let ids = [old];
        let input = EditInput {
            release: true,
            align_ms: HOUR,
            utc_offset_ms: &offset,
            ..edit_input(&ids, &created)
        };
        store.apply_edit(&input).unwrap().unwrap();
        let new = holders(&store)[0].0;
        let to = if placed {
            at(DAY + 7)
        } else {
            quarter_core::align_start(at(DAY + 7), HOUR, 30 * MINUTE)
        };
        assert_ne!(to, quarter_core::align_start(at(DAY + 7), HOUR, 0));
        assert_eq!(next(&store).entry.started_at, to);
        assert!(store.mark_sending(new).unwrap());
        store.mark_updated(new, T0).unwrap();
        // Back to exactly what was there, not aligned anew.
        store.undo_last_edit(LATER).unwrap();
        let sub = next(&store);
        assert_eq!((sub.action, sub.entry.started_at), (SubmitAction::Update("r1".into()), was));
    }
}

#[test]
fn an_unsent_entry_moved_to_another_day_is_logged_once_there() {
    for release in [false, true] {
        let (mut store, t1, _) = store();
        let old = draft(&mut store, t1, 0, 60);
        let created = [piece(t1, DAY, DAY + 60, &[old])];
        let ids = [old];
        let input = EditInput { release, ..edit_input(&ids, &created) };
        store.apply_edit(&input).unwrap().unwrap();
        assert_eq!((due(&store, LATER), holders(&store).len()), (None, 0));
        let new = store.recent_sessions(1).unwrap()[0].id;
        assert_eq!(status(&store, new), SubmitStatus::Draft);

        assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
        assert_eq!(status(&store, old), SubmitStatus::Draft);
        assert!(matches!(store.redo_last_edit().unwrap(), Undo::Redone(_)));
        store.queue(&[old, new]).unwrap();
        let sub = next(&store);
        assert_eq!(sub.action, SubmitAction::Log { uncertain: false });
        assert_eq!((sub.session_id, sub.entry.started_at), (new, at(DAY)));
        assert!(store.mark_sending(new).unwrap());
        store.mark_sent(new, "r1", ME, T0).unwrap();
        assert_eq!(due(&store, LATER), None);

        // Now that it is there, undo and redo update it.
        assert!(matches!(store.undo_last_edit(LATER).unwrap(), Undo::Undone(_)));
        deliver_update(&mut store, old, 0);
        assert!(matches!(store.redo_last_edit().unwrap(), Undo::Redone(_)));
        deliver_update(&mut store, new, DAY);
    }
}

/// Which of the days, the old and the new one, look `r1` up.
fn linked_on(store: &Store) -> [bool; 2] {
    [0, DAY].map(|from| {
        let found = store.linked_times("mock", at(from), at(from + DAY)).unwrap();
        found.iter().any(|l| l.remote_id == "r1")
    })
}

/// A read of one day, as the app makes it: what is listed there, and `r1`
/// looked up by id if linked there but not listed.
fn read_day(store: &mut Store, there: i64, day: i64) {
    let listed = (day..day + DAY).contains(&there);
    let linked = linked_on(store)[(day / DAY) as usize];
    let entries: Vec<_> =
        (listed || linked).then(|| entry("r1", "t1", there, 60)).into_iter().collect();
    let rows = store.session_count().unwrap();
    assert_eq!(read_as(store, ME, &entries, &[], true), pulled(0, 0, 0, 0));
    assert_eq!(store.session_count().unwrap(), rows, "nothing imported");
}

#[test]
fn reading_either_day_after_a_move_neither_duplicates_nor_deletes() {
    let both_days = |store: &mut Store, there: i64| {
        for day in [0, DAY] {
            read_day(store, there, day);
        }
    };
    let (mut store, t1, _) = store();
    let (old, new) = moved_a_day(&mut store, t1, false);
    // Staged, submitted, in flight: the provider still has the old day.
    assert_eq!(linked_on(&store), [true, true]);
    both_days(&mut store, 0);
    assert_eq!(status(&store, new), SubmitStatus::Edited);
    store.queue(&[new]).unwrap();
    both_days(&mut store, 0);
    assert_eq!(status(&store, new), SubmitStatus::Resync);
    assert!(store.mark_sending(new).unwrap());
    both_days(&mut store, 0);
    both_days(&mut store, DAY);
    assert_eq!(status(&store, new), SubmitStatus::Updating);
    store.mark_updated(new, T0).unwrap();
    // Delivered.
    assert_eq!(linked_on(&store), [false, true]);
    both_days(&mut store, DAY);
    assert_eq!(status(&store, new), SubmitStatus::Sent);
    // Undone, not yet delivered.
    store.undo_last_edit(LATER).unwrap();
    assert_eq!(linked_on(&store), [true, true]);
    both_days(&mut store, DAY);
    assert_eq!(status(&store, old), SubmitStatus::Resync);
    assert_eq!(holders(&store), [(old, "r1".to_string())]);
}
