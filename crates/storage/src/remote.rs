//! What the provider has now: merging what changed there into entries
//! ([`quarter_core::timesync`]), importing new ones, conflicts, and the check
//! before an update or deletion goes out. Nothing here touches `active_timer`.
//!
//! A conflict leaves the session as it was: the provider's version is kept in
//! `time_conflicts`, and both sides are worked out from the two when asked, so
//! every read can merge the entry again.
//!
//! What is taken here also counts for context awareness: a task changed at the
//! provider moves that entry's recorded span to the new task. Nothing else
//! learned changes, and an imported entry teaches nothing.

use quarter_core::timesync::{Base, Field, Merged, Values, merge, same, with_fields};
use quarter_core::{MINUTE, Millis, RemoteTime, TaskId};
use rusqlite::{Connection, OptionalExtension, params};

use super::{
    BILLABLE, LISTED_START, Result, START, Store, Submission, SubmitAction, SubmitStatus,
    project_row, set_time, unlink_deleted,
};

const EVERY_FIELD: [Field; 4] = [Field::Task, Field::Time, Field::Note, Field::Billable];

const OTHER_ACCOUNT: &str = "This entry isn't in the connected account";

/// An entry at the provider that Quarter has a session for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedTime {
    pub remote_id: String,
    /// `None`: not recorded.
    pub account: Option<String>,
}

/// What was read from the provider; see [`Store::apply_remote_times`].
pub struct RemoteRead<'a> {
    pub provider: &'a str,
    pub account: &'a str,
    pub entries: &'a [RemoteTime],
    /// Looked up by id and not there.
    pub gone: &'a [String],
    /// Add entries Quarter doesn't have.
    pub import: bool,
    /// When this is applied, not when it was fetched: edits are compared with
    /// it. A read begun before the last outbox write must not be applied (the
    /// caller sees to that), as it would undo what was just sent.
    pub now: Millis,
}

/// How many entries a read changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pulled {
    pub updated: usize,
    pub imported: usize,
    /// Deleted at the provider.
    pub discarded: usize,
    /// Newly in conflict.
    pub conflicts: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictKind {
    /// Changed on both sides, differently.
    Fields(Vec<Field>),
    /// Deleted at the provider, changed here.
    GoneThere,
    /// Deleted here, changed at the provider.
    GoneHere,
}

/// An entry as one side of a conflict leaves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub task_id: TaskId,
    pub start: Millis,
    pub ms: Millis,
    pub note: String,
    pub billable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub session_id: i64,
    pub kind: ConflictKind,
    /// What keeping Quarter's / using the provider's gives; `None`: no entry.
    pub quarter: Option<Version>,
    pub provider: Option<Version>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    Quarter,
    Provider,
}

/// What to do with a claimed update or deletion, given the entry as the
/// provider has it now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendCheck {
    Send,
    /// The deletion is done.
    AlreadyGone,
    /// [`Store::absorb_before_send`] first.
    Absorb,
    /// Fail it with this message.
    Refuse(&'static str),
}

impl Submission {
    pub fn decide(&self, account: &str, remote: Option<&RemoteTime>) -> SendCheck {
        let delete = match self.action {
            SubmitAction::Log { .. } => return SendCheck::Send,
            SubmitAction::Update(_) => false,
            SubmitAction::Delete(_) => true,
        };
        let recorded = self.account.as_deref();
        let Some(remote) = remote else {
            return match recorded {
                Some(a) if a == account && !delete => SendCheck::Absorb,
                // Another account can't say that it is gone.
                Some(a) if a != account => SendCheck::Refuse(OTHER_ACCOUNT),
                None if !delete => SendCheck::Refuse(OTHER_ACCOUNT),
                _ => SendCheck::AlreadyGone,
            };
        };
        let theirs = Values::from(remote);
        if other_account(recorded, account, self.base.as_ref(), &self.ours, &theirs) {
            return SendCheck::Refuse(OTHER_ACCOUNT);
        }
        // Nothing is logged there to lose (and it is never taken: see
        // `apply_remote_times`).
        if theirs.minutes <= 0 {
            return SendCheck::Send;
        }
        let send = if delete {
            unchanged_there(self.base.as_ref(), &self.ours, self.unsure, &theirs)
        } else {
            let base = Base { sent: self.base.as_ref(), unsure: self.unsure };
            let m = merge(base, &self.ours, &theirs);
            m.taken.is_empty() && m.conflicts.is_empty()
        };
        if send { SendCheck::Send } else { SendCheck::Absorb }
    }
}

/// Whether an entry to be deleted is still as it was sent. After an update that
/// may have landed, Quarter's own values are no change either.
fn unchanged_there(base: Option<&Values>, ours: &Values, unsure: bool, theirs: &Values) -> bool {
    same(base.unwrap_or(ours), theirs) || unsure && same(ours, theirs)
}

/// The fields in which `theirs` differs from `ours`. With [`with_fields`] those
/// are replaced and the rest stays exactly ours, also its seconds.
fn differing(ours: &Values, theirs: &Values) -> Vec<Field> {
    let differs = |f: &Field| !same(&with_fields(ours, theirs, &[*f]), ours);
    EVERY_FIELD.into_iter().filter(differs).collect()
}

/// `select` from `chain`: the edits of the chain the sessions matching `seed`
/// (on `me`) belong to, that is the edits that made or replaced them and every
/// edit linked to those by a session that one made and another replaced.
/// Undone edits count too, as undoing one can leave changes to send.
fn chain(seed: &str, select: &str) -> String {
    format!(
        "WITH RECURSIVE chain(edit) AS (
             SELECT e.id FROM sessions me
             JOIN time_edits e ON e.id IN (me.edit_id, me.superseded_by) WHERE {seed}
             UNION
             SELECT CASE WHEN link.edit_id = chain.edit THEN link.superseded_by
                         ELSE link.edit_id END
             FROM chain JOIN sessions link
               ON link.edit_id = chain.edit OR link.superseded_by = chain.edit
             WHERE link.edit_id IS NOT NULL AND link.superseded_by IS NOT NULL
         )
         {select}"
    )
}

/// SQL: the session (`sessions` in scope) is of the chain of one matching
/// `seed`.
fn in_chain(seed: &str) -> String {
    let chain = chain(seed, "SELECT edit FROM chain");
    format!("COALESCE(sessions.edit_id IN ({chain}) OR sessions.superseded_by IN ({chain}), 0)")
}

/// Filters of unsettled results, shared by the outbox and its Waiting label.
pub(crate) const UNSETTLED: &str = "1";
pub(crate) const STUCK: &str =
    "other.status NOT IN ('queued', 'sending', 'resync', 'updating', 'delete', 'deleting')";

/// A current result of the edit chain, rather than an old entry the edit
/// replaced. Undo reverses which side is current. Only confirmed or discarded
/// results settle their time; every other state waits, including new states.
/// A result being deleted goes first; the replaced entries do not hold it, so
/// submitting a deliberate deletion of the whole edit cannot deadlock.
fn current_result(table: &str) -> String {
    format!(
        "({table}.superseded_by IS NULL OR EXISTS (SELECT 1 FROM time_edits e WHERE e.id = {table}.superseded_by AND e.undone_at IS NOT NULL)) AND ({table}.edit_id IS NULL OR EXISTS (SELECT 1 FROM time_edits e WHERE e.id = {table}.edit_id AND e.undone_at IS NULL))"
    )
}

fn unsettled() -> String {
    format!(
        "(other.status NOT IN ('sent', 'discarded', 'superseded')
              OR other.status = 'sent' AND (other.delete_unsure OR other.sent_unsure)) AND ({})",
        current_result("other")
    )
}

/// Stages the deletions not gone out of the edit chain of session `id` again,
/// for the user to see and submit: what was to hold their time may not. One
/// that was `deleting` (cut off, or still out) is finished all the same if the
/// request does succeed ([`Store::mark_deleted`]).
pub(crate) fn stage_deletions(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE sessions
             SET status = 'marked_delete', next_attempt_at = NULL,
                 delete_unsure = delete_unsure OR status = 'deleting',
                 -- An error says it may have landed; one that is out may yet.
                 error = CASE WHEN status = 'deleting'
                              THEN COALESCE(error, 'This was being deleted, so it may be gone')
                              ELSE error END
             WHERE id != ?1 AND status IN ('delete', 'deleting') AND {}",
            in_chain("me.id = ?1")
        ),
        [id],
    )?;
    Ok(())
}

/// SQL: the session in `table` is a deletion whose edit chain has an entry in
/// an unsettled current result matching `filter`. Only edit deletions cost a lookup.
pub(crate) fn waits(table: &str, filter: &str) -> String {
    let others = format!(
        "SELECT 1 FROM chain c
         JOIN sessions other ON other.edit_id = c.edit OR other.superseded_by = c.edit
         WHERE other.id != {table}.id AND {} AND ({filter})
           AND NOT (({}) AND other.status IN ('delete', 'deleting'))",
        unsettled(),
        current_result(table)
    );
    format!(
        "({table}.status IN ('delete', 'deleting') AND EXISTS ({}))",
        chain(&format!("me.id = {table}.id"), &others)
    )
}

/// SQL: the task and start of an entry that holds the deletion `?1`.
pub(crate) fn holding() -> String {
    chain(
        "me.id = ?1 AND me.status = 'delete'",
        &format!(
            "SELECT other.task_name, {listed_start}
             FROM chain c JOIN sessions candidate ON candidate.id = ?1
             JOIN sessions other ON other.edit_id = c.edit OR other.superseded_by = c.edit
             WHERE other.id != ?1 AND {}
               AND NOT (({}) AND other.status IN ('delete', 'deleting'))
             ORDER BY other.status != 'conflict', NOT ({STUCK}),
                      other.started_at, other.id
             LIMIT 1",
            unsettled(),
            current_result("candidate"),
            listed_start = LISTED_START
                .replace("placed", "other.placed")
                .replace("submit_start", "other.submit_start")
                .replace("started_at", "other.started_at")
        ),
    )
}

/// Whether the entry read is another account's: the recorded account says so,
/// or none is recorded and neither its task nor its start is one we know.
fn other_account(
    recorded: Option<&str>,
    account: &str,
    base: Option<&Values>,
    ours: &Values,
    theirs: &Values,
) -> bool {
    if let Some(recorded) = recorded {
        return recorded != account;
    }
    let minute = |v: &Values| v.start.map(|s| s.div_euclid(MINUTE));
    !base.into_iter().chain([ours]).any(|known| {
        (!theirs.task.is_empty() && known.task == theirs.task)
            || (theirs.start.is_some() && minute(known) == minute(theirs))
    })
}

/// A session with what was last sent of it.
pub(crate) struct Row {
    pub id: i64,
    pub status: SubmitStatus,
    task_id: u32,
    /// What would be sent now.
    pub ours: Values,
    ms: Millis,
    /// `sent_ms` onwards; `None`: not recorded.
    sent: Option<Values>,
    pub unsure: bool,
    pub account: Option<String>,
}

impl Row {
    /// What the merge compares with. A `sent` entry without a record counts as
    /// its own.
    pub fn base(&self, status: SubmitStatus) -> Option<Values> {
        self.sent.clone().or_else(|| (status == SubmitStatus::Sent).then(|| self.ours.clone()))
    }
}

/// The session matching `tail`.
pub(crate) fn load_row(
    conn: &Connection,
    tail: &str,
    params: impl rusqlite::Params,
) -> Result<Option<Row>> {
    let sql = format!(
        "SELECT sessions.id, sessions.status, sessions.task_id,
                (SELECT remote_id FROM tasks WHERE id = sessions.task_id),
                {START}, COALESCE(billable_ms, rounded_ms), note, {BILLABLE},
                sent_ms, sent_note, sent_start, sent_billable, sent_task, sent_account, sent_unsure
         FROM sessions WHERE {tail}"
    );
    conn.prepare_cached(&sql)?
        .query_row(params, |r| {
            let ms: Millis = r.get(5)?;
            let ours = Values {
                task: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                start: Some(r.get(4)?),
                minutes: minutes(ms),
                note: r.get(6)?,
                billable: r.get(7)?,
            };
            let sent_ms: Option<Millis> = r.get(8)?;
            let sent = match (sent_ms, r.get::<_, Option<String>>(9)?) {
                (Some(sent_ms), Some(note)) => Some(Values {
                    // Unrecorded ones are the session's own.
                    task: r.get::<_, Option<String>>(12)?.unwrap_or_else(|| ours.task.clone()),
                    start: r.get::<_, Option<Millis>>(10)?.or(ours.start),
                    minutes: minutes(sent_ms),
                    note,
                    billable: r.get::<_, Option<bool>>(11)?.unwrap_or(true),
                }),
                _ => None,
            };
            Ok(Row {
                id: r.get(0)?,
                status: SubmitStatus::parse(&r.get::<_, String>(1)?).unwrap_or(SubmitStatus::Draft),
                task_id: r.get(2)?,
                ours,
                ms,
                sent,
                unsure: r.get(14)?,
                account: r.get(13)?,
            })
        })
        .optional()
}

fn minutes(ms: Millis) -> i64 {
    (ms + 30_000) / 60_000
}

/// The stored side of a conflict.
#[derive(PartialEq, Eq)]
struct Stored {
    was: SubmitStatus,
    fields: Vec<Field>,
    gone: bool,
    task_id: Option<u32>,
    start: Option<Millis>,
    ms: Option<Millis>,
    note: Option<String>,
    billable: Option<bool>,
}

fn field_name(field: Field) -> &'static str {
    match field {
        Field::Task => "task",
        Field::Time => "time",
        Field::Note => "note",
        Field::Billable => "billable",
    }
}

fn stored(conn: &Connection, id: i64) -> Result<Option<Stored>> {
    conn.query_row(
        "SELECT was, fields, gone, task_id, start, ms, note, billable
         FROM time_conflicts WHERE session_id = ?1",
        [id],
        |r| {
            let fields: String = r.get(1)?;
            Ok(Stored {
                was: SubmitStatus::parse(&r.get::<_, String>(0)?).unwrap_or(SubmitStatus::Edited),
                fields: EVERY_FIELD
                    .into_iter()
                    .filter(|f| fields.split(' ').any(|name| name == field_name(*f)))
                    .collect(),
                gone: r.get(2)?,
                task_id: r.get(3)?,
                start: r.get(4)?,
                ms: r.get(5)?,
                note: r.get(6)?,
                billable: r.get(7)?,
            })
        },
    )
    .optional()
}

/// The provider's values kept with a conflict.
fn stored_values(conn: &Connection, s: &Stored) -> Result<Values> {
    let task: Option<String> = match s.task_id {
        Some(id) => {
            conn.query_row("SELECT remote_id FROM tasks WHERE id = ?1", [id], |r| r.get(0))?
        }
        None => None,
    };
    Ok(Values {
        task: task.unwrap_or_default(),
        start: s.start,
        minutes: minutes(s.ms.unwrap_or(0)),
        note: s.note.clone().unwrap_or_default(),
        billable: s.billable.unwrap_or(true),
    })
}

/// A description as it is kept: without outer space or `\r`, which an edit
/// here would drop and so look like a change.
fn tidy(note: &str) -> String {
    note.replace("\r\n", "\n").trim().to_string()
}

/// The local task with the provider id `values` names.
fn local_task(conn: &Connection, provider: &str, task: &str) -> Result<u32> {
    conn.query_row(
        "SELECT id FROM tasks WHERE provider = ?1 AND remote_id = ?2",
        params![provider, task],
        |r| r.get(0),
    )
}

/// Adds the entry's task and project, hidden, unless they are known.
fn ensure_task(conn: &rusqlite::Transaction<'_>, provider: &str, t: &RemoteTime) -> Result<()> {
    if t.task_id.is_empty() || local_task(conn, provider, &t.task_id).optional()?.is_some() {
        return Ok(());
    }
    let project = match project_row(conn, provider, &t.project_id)? {
        Some(id) => id,
        None => {
            conn.execute(
                "INSERT INTO projects (provider, remote_id, name, client, active)
                 VALUES (?1, ?2, ?3, ?4, 0)",
                params![provider, t.project_id, t.project_name, t.client],
            )?;
            conn.last_insert_rowid() as u32
        }
    };
    conn.execute(
        "INSERT INTO tasks (provider, remote_id, project_id, name, mine, active)
         VALUES (?1, ?2, ?3, ?4, 0, 0)",
        params![provider, t.task_id, project, t.task_name],
    )?;
    Ok(())
}

/// Puts `values` into the session, for the `fields` named.
fn write_values(conn: &Connection, row: &Row, values: &Values, fields: &[Field]) -> Result<()> {
    if fields.is_empty() {
        return Ok(());
    }
    // A task with another default must not change whether it is billable.
    conn.execute(
        "UPDATE sessions SET note = ?2, billable = ?3 WHERE id = ?1",
        params![row.id, values.note, values.billable],
    )?;
    if fields.contains(&Field::Time) {
        // Literal from here on, like a time set by hand; the recording stays.
        conn.execute(
            &format!("UPDATE sessions SET {}, placed = 1 WHERE id = ?1", set_time("?2", "?3", "1")),
            params![row.id, values.start, values.minutes * MINUTE],
        )?;
    }
    if fields.contains(&Field::Task) {
        conn.execute(
            "UPDATE sessions SET (task_id, task_name, project, client) =
                 (SELECT t.id, t.name, p.name, p.client
                  FROM tasks t JOIN projects p ON p.id = t.project_id
                  WHERE t.provider = sessions.provider AND t.remote_id = ?2)
             WHERE id = ?1",
            params![row.id, values.task],
        )?;
    }
    Ok(())
}

/// What the provider has, to compare with from here on: its values, with the
/// last known start and task where it says none, and written as `ours` has
/// them where they are the same.
fn new_base(theirs: &Values, base: Option<&Values>, ours: &Values) -> Values {
    let mut new = theirs.clone();
    if new.task.is_empty() {
        new.task = base.map_or(&ours.task, |b| &b.task).clone();
    }
    new.start = new.start.or_else(|| base.and_then(|b| b.start)).or(ours.start);
    if new.start.zip(ours.start).is_some_and(|(a, b)| a.div_euclid(MINUTE) == b.div_euclid(MINUTE))
    {
        new.start = ours.start;
    }
    if same(&Values { note: new.note.clone(), ..ours.clone() }, ours) {
        new.note = ours.note.clone();
    }
    new
}

/// Records `new` as what the provider has. A time that moved there is literal.
fn write_base(conn: &Connection, row: &Row, new: &Values, moved: bool) -> Result<()> {
    let ms = if new.minutes == row.ours.minutes { row.ms } else { new.minutes * MINUTE };
    conn.execute(
        "UPDATE sessions SET sent_ms = ?2, sent_note = ?3, sent_start = ?4, sent_billable = ?5,
                             sent_task = NULLIF(?6, ''),
                             sent_placed = CASE WHEN ?7 THEN 1 ELSE sent_placed END
         WHERE id = ?1",
        params![row.id, ms, new.note, new.start, new.billable, new.task, moved],
    )?;
    Ok(())
}

/// Whether the time differs between two records of what the provider has.
fn moved(old: Option<&Values>, new: &Values) -> bool {
    old.is_none_or(|old| !same(&with_fields(old, new, &[Field::Time]), old))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    None,
    Updated,
    Discarded,
    Conflict,
}

/// Brings one session up to date with `theirs` (`None`: deleted there). The
/// caller has checked the account.
fn reconcile(
    tx: &rusqlite::Transaction<'_>,
    provider: &str,
    row: &Row,
    theirs: Option<&RemoteTime>,
    account: &str,
    now: Millis,
) -> Result<Change> {
    use SubmitStatus::*;
    let conflict = if row.status == Conflict { stored(tx, row.id)? } else { None };
    // The status outside a conflict or a request.
    let was = match row.status {
        Conflict => conflict.as_ref().map_or(Edited, |c| c.was),
        Updating => Resync,
        Deleting => Delete,
        status => status,
    };
    let deleting = matches!(was, MarkedDelete | Delete | DeleteFailed);
    let base = row.base(was);
    let found = |fields: &[Field], theirs: Option<&RemoteTime>| -> Result<Change> {
        let task_id = match theirs {
            Some(t) if !t.task_id.is_empty() => {
                ensure_task(tx, provider, t)?;
                Some(local_task(tx, provider, &t.task_id)?)
            }
            _ => None,
        };
        let new = Stored {
            was,
            fields: fields.to_vec(),
            gone: theirs.is_none(),
            task_id,
            start: theirs.and_then(|t| t.started_at),
            ms: theirs.map(|t| t.minutes * MINUTE),
            note: theirs.map(|t| tidy(&t.description)),
            billable: theirs.map(|t| t.billable),
        };
        if conflict.as_ref() == Some(&new) {
            return Ok(Change::None);
        }
        let names: Vec<_> = new.fields.iter().map(|f| field_name(*f)).collect();
        tx.execute(
            "INSERT OR REPLACE INTO time_conflicts
                 (session_id, was, fields, gone, task_id, start, ms, note, billable)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                row.id,
                was.as_str(),
                names.join(" "),
                new.gone,
                new.task_id,
                new.start,
                new.ms,
                new.note,
                new.billable
            ],
        )?;
        if conflict.is_some() {
            return Ok(Change::Updated); // another version, or another kind
        }
        tx.execute(
            "UPDATE sessions SET status = 'conflict', pulled_at = ?2, next_attempt_at = NULL,
                                 sent_account = COALESCE(sent_account, ?3)
             WHERE id = ?1",
            params![row.id, now, account],
        )?;
        Ok(Change::Conflict)
    };

    let Some(remote) = theirs else {
        if !deleting && was != Sent {
            return found(&[], None);
        }
        tx.execute("DELETE FROM time_conflicts WHERE session_id = ?1", [row.id])?;
        unlink_deleted(tx, row.id)?;
        // A deletion that is merely done takes nothing.
        if was == Sent || row.status == Conflict {
            tx.execute("UPDATE sessions SET pulled_at = ?2 WHERE id = ?1", params![row.id, now])?;
        }
        return Ok(Change::Discarded);
    };
    // The entry is there, so no deletion of it landed. A rejected one's error
    // says why.
    let settled = tx.execute(
        "UPDATE sessions SET delete_unsure = 0 WHERE id = ?1 AND delete_unsure",
        [row.id],
    )? > 0;
    let settled = (matches!(was, MarkedDelete | Delete)
        && tx.execute(
            "UPDATE sessions SET error = NULL WHERE id = ?1 AND error IS NOT NULL",
            [row.id],
        )? > 0)
        || settled;
    let theirs = Values { note: tidy(&remote.description), ..Values::from(remote) };
    let merged = if deleting {
        if !unchanged_there(base.as_ref(), &row.ours, row.unsure, &theirs) {
            return found(&[], Some(remote));
        }
        None
    } else {
        let m = merge(Base { sent: base.as_ref(), unsure: row.unsure }, &row.ours, &theirs);
        if !m.conflicts.is_empty() {
            return found(&m.conflicts, Some(remote));
        }
        Some(m)
    };

    let claimed = row.status.in_flight();
    let mut status = was;
    let mut taken = false;
    // Changed there, though to what Quarter has too.
    let mut moved_there = false;
    if let Some(Merged { values, taken: fields, .. }) = merged {
        let new = new_base(&theirs, base.as_ref(), &values);
        taken = !fields.is_empty();
        let learned = base.as_ref().is_none_or(|old| !same(old, &new));
        // Not after an update that may have landed: that is Quarter's own.
        moved_there = learned && base.is_some() && !row.unsure;
        if taken || learned || row.unsure || claimed {
            status = match was {
                _ if same(&new, &values) => Sent,
                Sent => Edited,
                was => was,
            };
        }
        if taken {
            ensure_task(tx, provider, remote)?;
            write_values(tx, row, &values, &fields)?;
        }
        if learned {
            write_base(tx, row, &new, moved(base.as_ref(), &new))?;
        }
        if row.unsure {
            tx.execute("UPDATE sessions SET sent_unsure = 0 WHERE id = ?1", [row.id])?;
        }
    }
    if row.account.is_none() {
        tx.execute(
            "UPDATE sessions SET sent_account = ?2 WHERE id = ?1",
            params![row.id, account],
        )?;
    }
    let resolved = row.status == Conflict;
    if resolved {
        tx.execute("DELETE FROM time_conflicts WHERE session_id = ?1", [row.id])?;
    }
    if status != row.status {
        tx.execute(
            "UPDATE sessions SET status = ?2, next_attempt_at = NULL,
                                 error = CASE WHEN ?2 != 'sent' THEN error END
             WHERE id = ?1",
            params![row.id, status.as_str()],
        )?;
    }
    if taken || moved_there || resolved {
        tx.execute("UPDATE sessions SET pulled_at = ?2 WHERE id = ?1", params![row.id, now])?;
    }
    let changed = taken || settled || status != row.status;
    Ok(if changed { Change::Updated } else { Change::None })
}

/// Adds an entry logged at the provider, as sent. `false`: it is left out.
fn import(tx: &rusqlite::Transaction<'_>, read: &RemoteRead<'_>, t: &RemoteTime) -> Result<bool> {
    let Some(start) = t.started_at else { return Ok(false) };
    if t.task_id.is_empty() || t.minutes <= 0 {
        return Ok(false);
    }
    // Known already, or what a request without an answer may have logged.
    let known = tx
        .prepare_cached(
            "SELECT 1 FROM sessions s
             WHERE s.provider = ?1
               AND (s.remote_id = ?2
                    OR (s.status = 'sending' OR s.status = 'discarded' AND s.sent_unsure)
                       AND (SELECT remote_id FROM tasks WHERE id = s.task_id) = ?3
                       AND (COALESCE(s.billable_ms, s.rounded_ms) + 30000) / 60000 = ?4
                       AND ABS(COALESCE(s.submit_start, s.started_at) - ?5) < 60000)",
        )?
        .exists(params![read.provider, t.id, t.task_id, t.minutes, start])?;
    if known {
        return Ok(false);
    }
    ensure_task(tx, read.provider, t)?;
    let note = tidy(&t.description);
    let task = local_task(tx, read.provider, &t.task_id)?;
    let ms = t.minutes * MINUTE;
    tx.execute(
        "INSERT INTO sessions (task_id, task_name, project, client, started_at, ended_at,
                               actual_ms, rounded_ms, billable_ms, note, billable, end_reason,
                               provider, status, submit_start, placed, remote_id, sent_at, sent_ms,
                               sent_note, sent_start, sent_billable, sent_placed, sent_task,
                               sent_account, pulled_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5 + ?6, ?6, ?6, ?6, ?7, ?8, 'manual',
                 ?9, 'sent', ?5, 1, ?10, ?11, ?6, ?7, ?5, ?8, 1, ?12, ?13, ?11)",
        params![
            task,
            t.task_name,
            t.project_name,
            t.client,
            start,
            ms,
            note,
            t.billable,
            read.provider,
            t.id,
            read.now,
            t.task_id,
            read.account
        ],
    )?;
    Ok(true)
}

impl Store {
    /// Entries at the provider that started in `[from, to)`, by what was last
    /// sent or what Quarter has now. Ones with a request in flight are left
    /// out.
    pub fn linked_times(
        &self,
        provider: &str,
        from: Millis,
        to: Millis,
    ) -> Result<Vec<LinkedTime>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT remote_id, sent_account FROM sessions
             WHERE provider = ?1 AND remote_id IS NOT NULL
               AND status NOT IN ('sending', 'updating', 'deleting')
               AND ({START} >= ?2 AND {START} < ?3
                    OR COALESCE(sent_start, {START}) >= ?2 AND COALESCE(sent_start, {START}) < ?3)
             ORDER BY {START}, id"
        ))?;
        stmt.query_map(params![provider, from, to], |r| {
            Ok(LinkedTime { remote_id: r.get(0)?, account: r.get(1)? })
        })?
        .collect()
    }

    /// Merges what was read into the sessions, in one transaction. Ones with a
    /// request in flight are left alone.
    pub fn apply_remote_times(&mut self, read: &RemoteRead<'_>) -> Result<Pulled> {
        let tx = self.conn.transaction()?;
        let mut pulled = Pulled::default();
        let linked = |id: &str| {
            load_row(
                &tx,
                "provider = ?1 AND remote_id = ?2
                   AND status IN ('sent', 'edited', 'resync', 'update_failed', 'marked_delete',
                                  'delete', 'delete_failed', 'conflict')",
                params![read.provider, id],
            )
        };
        let mut count = |change| match change {
            Change::None => {}
            Change::Updated => pulled.updated += 1,
            Change::Discarded => pulled.discarded += 1,
            Change::Conflict => pulled.conflicts += 1,
        };
        for id in read.gone {
            if read.entries.iter().any(|t| &t.id == id) {
                continue;
            }
            let Some(row) = linked(id)? else { continue };
            if row.account.as_deref() == Some(read.account) {
                count(reconcile(&tx, read.provider, &row, None, read.account, read.now)?);
            }
        }
        let mut imported = 0;
        // Ones with a request in flight are not loaded above, and `import`
        // knows them, so they are left alone.
        for t in read.entries {
            let Some(row) = linked(&t.id)? else {
                if read.import && import(&tx, read, t)? {
                    imported += 1;
                }
                continue;
            };
            let base = row.base(row.status);
            let account = row.account.as_deref();
            // An entry without any time would leave nothing of one added by
            // hand, which the table refuses; the provider never makes one.
            if t.minutes <= 0
                || other_account(account, read.account, base.as_ref(), &row.ours, &t.into())
            {
                continue;
            }
            count(reconcile(&tx, read.provider, &row, Some(t), read.account, read.now)?);
        }
        pulled.imported = imported;
        tx.commit()?;
        Ok(pulled)
    }

    /// What the check before sending found, for the entry claimed with
    /// `mark_sending`: merges it, and puts it back in the outbox unless that
    /// ends in a conflict or leaves nothing to send. `None`: it was deleted.
    pub fn absorb_before_send(
        &mut self,
        id: i64,
        account: &str,
        now_remote: Option<&RemoteTime>,
        now: Millis,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        let claimed = "id = ?1 AND status IN ('updating', 'deleting')";
        let Some(row) = load_row(&tx, claimed, [id])? else { return Ok(()) };
        let provider: String =
            tx.query_row("SELECT provider FROM sessions WHERE id = ?1", [id], |r| r.get(0))?;
        reconcile(&tx, &provider, &row, now_remote, account, now)?;
        tx.commit()
    }

    /// The conflict of session `id`, if it is in one.
    pub fn conflict(&self, id: i64) -> Result<Option<Conflict>> {
        let in_conflict = "id = ?1 AND status = 'conflict'";
        let Some(row) = load_row(&self.conn, in_conflict, [id])? else { return Ok(None) };
        let Some(c) = stored(&self.conn, id)? else { return Ok(None) };
        let version = |v: &Values| -> Result<Version> {
            let task_id = if v.task == row.ours.task {
                row.task_id
            } else {
                self.conn.query_row(
                    "SELECT id FROM tasks WHERE remote_id = ?2
                       AND provider = (SELECT provider FROM sessions WHERE id = ?1)",
                    params![id, v.task],
                    |r| r.get(0),
                )?
            };
            Ok(Version {
                task_id: TaskId(task_id),
                start: v.start.or(row.ours.start).unwrap_or_default(),
                ms: if v.minutes == row.ours.minutes { row.ms } else { v.minutes * MINUTE },
                note: v.note.clone(),
                billable: v.billable,
            })
        };
        let deleting = matches!(
            c.was,
            SubmitStatus::MarkedDelete | SubmitStatus::Delete | SubmitStatus::DeleteFailed
        );
        let (kind, quarter, provider) = if c.gone {
            (ConflictKind::GoneThere, Some(version(&row.ours)?), None)
        } else {
            let theirs = stored_values(&self.conn, &c)?;
            if deleting {
                let theirs = with_fields(&row.ours, &theirs, &differing(&row.ours, &theirs));
                (ConflictKind::GoneHere, None, Some(version(&theirs)?))
            } else {
                let (quarter, theirs) = sides(&row, &c, &theirs);
                (
                    ConflictKind::Fields(c.fields.clone()),
                    Some(version(&quarter)?),
                    Some(version(&theirs)?),
                )
            }
        };
        Ok(Some(Conflict { session_id: id, kind, quarter, provider }))
    }

    /// Ends the conflict the way chosen. `release`: submit what that leaves to
    /// send. `false`, changing nothing: it is no longer as `shown`.
    ///
    /// Using the provider's time, or its deletion, stages the deletions of the
    /// same edits again: the entry may no longer include their time.
    pub fn resolve_conflict(
        &mut self,
        shown: &Conflict,
        keep: Keep,
        release: bool,
        now: Millis,
    ) -> Result<bool> {
        use SubmitStatus::*;
        let id = shown.session_id;
        if self.conflict(id)?.as_ref() != Some(shown) {
            return Ok(false);
        }
        let tx = self.conn.transaction()?;
        let in_conflict = "id = ?1 AND status = 'conflict'";
        let Some(row) = load_row(&tx, in_conflict, [id])? else { return Ok(false) };
        let Some(c) = stored(&tx, id)? else { return Ok(false) };
        let deleting = matches!(c.was, MarkedDelete | Delete | DeleteFailed);
        if keep == Keep::Provider && (c.gone || c.fields.contains(&Field::Time)) {
            stage_deletions(&tx, id)?;
        }
        let status = if c.gone {
            unlink_deleted(&tx, id)?;
            match keep {
                Keep::Quarter if release || c.was == Resync => Queued,
                Keep::Quarter => Draft,
                Keep::Provider => Discarded,
            }
        } else {
            let theirs = stored_values(&tx, &c)?;
            let base = row.base(c.was);
            let (chosen, status) = match (deleting, keep) {
                (true, Keep::Quarter) => (row.ours.clone(), if release { Delete } else { c.was }),
                (true, Keep::Provider) => (theirs.clone(), Sent),
                (false, keep) => {
                    let (quarter, provider) = sides(&row, &c, &theirs);
                    let chosen = if keep == Keep::Quarter { quarter } else { provider };
                    let after = with_fields(&row.ours, &chosen, &differing(&row.ours, &chosen));
                    let new = new_base(&theirs, base.as_ref(), &after);
                    let status = match () {
                        () if same(&new, &after) => Sent,
                        () if release || c.was == Resync => Resync,
                        () => Edited,
                    };
                    (chosen, status)
                }
            };
            let fields = differing(&row.ours, &chosen);
            let after = with_fields(&row.ours, &chosen, &fields);
            write_values(&tx, &row, &after, &fields)?;
            let new = new_base(&theirs, base.as_ref(), &after);
            write_base(&tx, &row, &new, moved(base.as_ref(), &new))?;
            tx.execute("UPDATE sessions SET sent_unsure = 0 WHERE id = ?1", [id])?;
            status
        };
        tx.execute("DELETE FROM time_conflicts WHERE session_id = ?1", [id])?;
        // Unlinking above may have hidden it behind a time edit instead.
        tx.execute(
            "UPDATE sessions
             SET status = CASE WHEN status = 'superseded' AND ?2 = 'discarded'
                               THEN status ELSE ?2 END,
                 pulled_at = ?3, next_attempt_at = NULL,
                 error = CASE WHEN ?2 IN ('delete_failed', 'update_failed') THEN error END
             WHERE id = ?1",
            params![id, status.as_str(), now],
        )?;
        tx.commit()?;
        Ok(true)
    }
}

/// Both sides of a conflict over fields: what didn't conflict is combined.
fn sides(row: &Row, c: &Stored, theirs: &Values) -> (Values, Values) {
    let base = row.base(c.was);
    let quarter = merge(Base { sent: base.as_ref(), unsure: row.unsure }, &row.ours, theirs).values;
    let provider = with_fields(&quarter, theirs, &c.fields);
    (quarter, provider)
}
