//! SQLite persistence: sessions, the active timer, the cached project/task
//! catalog, the time-submission outbox and settings.
//!
//! * One file, WAL journal, `synchronous=FULL`: a committed transition survives
//!   an app crash or power loss.
//! * `active_timer` holds at most one row (`CHECK (id = 1)`), so two active
//!   timers cannot exist on disk even if the in-memory state were wrong.
//! * [`Store::apply`] writes a [`TimerChange`] — closed session + new state — in
//!   a single transaction. Either both land or neither does.
//! * Table CHECK constraints reject zero/negative durations as a last line of
//!   defence behind the core state machine.
//!
//! Catalog: `projects` / `tasks` cache what the provider returned, keyed by
//! `(provider, remote_id)`. Their row ids are the local [`ProjectId`] /
//! [`TaskId`] used everywhere else. A task created in the app is inserted with
//! `remote_id = NULL` (pending) so it can be timed immediately, even offline.
//!
//! Submission outbox (see `docs/decisions.md`): each session has a `status`.
//!
//! ```text
//! draft ──queue──▶ queued ──claim──▶ sending ──ok──▶ sent
//!   ▲                ▲                  │ rejected ──▶ failed ──queue──▶ queued
//!   └──restore── discarded ◀──discard── │ maybe applied: stays `sending`
//!
//! sent ──edit──▶ edited ──queue──▶ resync ──claim──▶ updating ──ok──▶ sent
//!                  ▲ └────unqueue─────┘ ▲                │ transient ──▶ resync
//!                  └────edit──── update_failed ◀──queue── rejected
//!
//! sent ──discard──▶ marked_delete ──queue──▶ delete ──claim──▶ deleting ──ok──▶ discarded
//!                        ▲ └──────unqueue──────┘ ▲              │ transient ──▶ delete
//!                        └──discard── delete_failed ◀──queue─── rejected
//! ```
//!
//! Changes to sent entries are staged like drafts: `edited` / `marked_delete`
//! wait for the user to submit them. With auto-submit on they skip straight to
//! `resync` / `delete`. Restoring a deletion, or editing an entry back to what
//! the provider has, returns it to `sent` (or `edited` if it still differs).
//!
//! A row left in `sending` (crash, timeout, 5xx) is never re-sent blindly: the
//! submitter first asks the provider whether the entry already exists.
//! `(provider, remote_id)` is unique. Once a row has a `remote_id` it never
//! goes back to `queued`: an edit of a sent entry updates the existing remote
//! entry (`resync`) and a discard deletes it (`delete`). Both are idempotent
//! (deleting an entry that is already gone succeeds), so neither needs
//! reconciliation. Only a completed deletion clears the remote id; a restored
//! entry is then a draft again and would be logged as a new entry.
//!
//! `sent_ms` / `sent_note` record what the provider has (the values of the
//! last successful log or update). A sent entry whose local values match them
//! is `sent`, otherwise `resync`; [`Store::revert`] puts them back.

use std::path::Path;

use quarter_core::{
    ActiveTimer, Catalog, ClosedSession, EndReason, Millis, Project, ProjectId, RemoteProject,
    RemoteTask, Session, Task, TaskId, TimeEntry, TimerChange, TimerState,
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

pub use rusqlite::Error;
pub type Result<T> = rusqlite::Result<T>;

pub const LOCAL_PROVIDER: &str = "local";

#[derive(Clone, Copy)]
pub enum LocalItem {
    Project(ProjectId),
    Task(TaskId),
}

const SCHEMA_VERSION: i32 = 14;
/// v14: ranges answered in Review Time, per project (deleted along with the
/// activity they concern).
const MIGRATE_V14: &str = "
CREATE TABLE IF NOT EXISTS review_settled (
    id         INTEGER PRIMARY KEY,
    provider   TEXT    NOT NULL,
    project_id INTEGER NOT NULL,
    started_at INTEGER NOT NULL,
    ended_at   INTEGER NOT NULL CHECK (ended_at > started_at)
);
";
const MIGRATE_V13: &str =
    "ALTER TABLE activity_intervals ADD COLUMN guess_source TEXT NOT NULL DEFAULT 'exact';";
const MIGRATE_V12: &str = "
ALTER TABLE context_associations ADD COLUMN wrong_block INTEGER NOT NULL DEFAULT 0;
UPDATE context_associations SET wrong_block = 1
 WHERE negative >= 3 AND pinned = 0 AND 2.0 * positive <= 2.5 * negative;
CREATE TABLE context_forget (
 provider TEXT NOT NULL, kind TEXT NOT NULL, value TEXT NOT NULL,
 target_kind TEXT NOT NULL, target_id INTEGER NOT NULL, cutoff INTEGER NOT NULL,
 PRIMARY KEY(provider, kind, value, target_kind, target_id)
);
CREATE TABLE context_revision (revision INTEGER NOT NULL);
INSERT INTO context_revision VALUES (0);
";

const SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS sessions (
    id          INTEGER PRIMARY KEY,
    task_id     INTEGER NOT NULL,
    task_name   TEXT    NOT NULL,
    project     TEXT    NOT NULL,
    client      TEXT    NOT NULL,
    started_at  INTEGER NOT NULL,
    ended_at    INTEGER NOT NULL,
    actual_ms   INTEGER NOT NULL CHECK (actual_ms > 0),
    rounded_ms  INTEGER NOT NULL CHECK (rounded_ms >= 0),
    end_reason  TEXT    NOT NULL,
    CHECK (ended_at > started_at),
    CHECK (actual_ms = ended_at - started_at)
);
CREATE INDEX IF NOT EXISTS sessions_started_at ON sessions (started_at DESC);

CREATE TABLE IF NOT EXISTS active_timer (
    id       INTEGER PRIMARY KEY CHECK (id = 1),
    task_id  INTEGER NOT NULL,
    state    TEXT    NOT NULL CHECK (state IN ('running', 'suspended')),
    since    INTEGER NOT NULL
);
"#;

/// v2: provider catalog, submission outbox, settings. `actual_ms` and the
/// automatic `rounded_ms` stay untouched; a user edit goes to `billable_ms`.
const MIGRATE_V2: &str = r#"
CREATE TABLE projects (
    id               INTEGER PRIMARY KEY,
    provider         TEXT    NOT NULL,
    remote_id        TEXT    NOT NULL,
    name             TEXT    NOT NULL,
    client           TEXT    NOT NULL DEFAULT '',
    active           INTEGER NOT NULL DEFAULT 1,
    tasks_synced_at  INTEGER,
    UNIQUE (provider, remote_id)
);
CREATE TABLE tasks (
    id            INTEGER PRIMARY KEY,
    provider      TEXT    NOT NULL,
    remote_id     TEXT,
    project_id    INTEGER NOT NULL REFERENCES projects (id),
    name          TEXT    NOT NULL,
    mine          INTEGER NOT NULL DEFAULT 0,
    active        INTEGER NOT NULL DEFAULT 1,
    create_error  TEXT,
    UNIQUE (provider, remote_id)
);
CREATE INDEX tasks_project ON tasks (project_id);
CREATE TABLE settings (
    key    TEXT PRIMARY KEY,
    value  TEXT NOT NULL
);
ALTER TABLE sessions ADD COLUMN provider        TEXT    NOT NULL DEFAULT 'mock';
ALTER TABLE sessions ADD COLUMN billable_ms     INTEGER CHECK (billable_ms >= 0);
ALTER TABLE sessions ADD COLUMN note            TEXT    NOT NULL DEFAULT '';
ALTER TABLE sessions ADD COLUMN status          TEXT    NOT NULL DEFAULT 'draft';
ALTER TABLE sessions ADD COLUMN remote_id       TEXT;
ALTER TABLE sessions ADD COLUMN error           TEXT;
ALTER TABLE sessions ADD COLUMN attempts        INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN next_attempt_at INTEGER;
ALTER TABLE sessions ADD COLUMN sent_at         INTEGER;
CREATE UNIQUE INDEX sessions_remote ON sessions (provider, remote_id) WHERE remote_id IS NOT NULL;
CREATE INDEX sessions_outbox ON sessions (status) WHERE status IN ('queued', 'sending');
"#;

/// v3: the start time sent to the provider, aligned to the configured grid
/// when the session was recorded (NULL = the actual start).
const MIGRATE_V3: &str = "ALTER TABLE sessions ADD COLUMN submit_start INTEGER;";

/// v4: AI/conversational time edits. An edit never changes a session: the
/// sessions it replaces get status `superseded` (their previous status kept
/// in `prev_status`) and the replacement rows carry the edit's id, so an edit
/// can be undone exactly and the original tracking data is never lost.
/// v4 also adds learned email → project associations.
const MIGRATE_V4: &str = r#"
CREATE TABLE time_edits (
    id          INTEGER PRIMARY KEY,
    created_at  INTEGER NOT NULL,
    request     TEXT    NOT NULL,
    summary     TEXT    NOT NULL,
    undone_at   INTEGER
);
ALTER TABLE sessions ADD COLUMN edit_id       INTEGER REFERENCES time_edits (id);
ALTER TABLE sessions ADD COLUMN superseded_by INTEGER REFERENCES time_edits (id);
ALTER TABLE sessions ADD COLUMN prev_status   TEXT;
CREATE INDEX sessions_edit ON sessions (edit_id) WHERE edit_id IS NOT NULL;
CREATE INDEX sessions_superseded ON sessions (superseded_by) WHERE superseded_by IS NOT NULL;
CREATE TABLE email_routes (
    provider    TEXT    NOT NULL,
    key         TEXT    NOT NULL,
    project_id  INTEGER NOT NULL REFERENCES projects (id),
    tasklist    TEXT,
    uses        INTEGER NOT NULL DEFAULT 1,
    last_used   INTEGER NOT NULL,
    PRIMARY KEY (provider, key, project_id)
);
"#;

/// v5: edits of sent entries (`resync` / `updating` / `update_failed`). The
/// version bump matters more than the index: an older build would read the
/// new statuses as drafts and could log the time a second time, so it must
/// refuse this database.
const MIGRATE_V5: &str = r#"
DROP INDEX IF EXISTS sessions_outbox;
CREATE INDEX sessions_outbox ON sessions (status)
    WHERE status IN ('queued', 'sending', 'resync', 'updating');
"#;

/// v6: discarding sent entries (`delete` / `deleting` / `delete_failed`).
/// Again the bump is what matters: older builds must refuse the database.
const MIGRATE_V6: &str = r#"
DROP INDEX IF EXISTS sessions_outbox;
CREATE INDEX sessions_outbox ON sessions (status)
    WHERE status IN ('queued', 'sending', 'resync', 'updating', 'delete', 'deleting');
"#;

/// v7: what the provider has for a sent session, so an edit can be compared
/// with it and reverted. Sessions that are in sync now are backfilled; for
/// ones with a pending change the remote values are unknown (NULL).
const MIGRATE_V7: &str = r#"
ALTER TABLE sessions ADD COLUMN sent_ms   INTEGER;
ALTER TABLE sessions ADD COLUMN sent_note TEXT;
UPDATE sessions SET sent_ms = COALESCE(billable_ms, rounded_ms), sent_note = note
WHERE status = 'sent';
"#;

/// v9: time edits of sent sessions. `sent_start` completes the record of
/// what the provider has (an edit can move an entry); `prev_remote_id` keeps
/// the remote id a superseded session handed to its replacement, so undoing
/// the edit can give it back.
const MIGRATE_V9: &str = r#"
ALTER TABLE sessions ADD COLUMN sent_start     INTEGER;
ALTER TABLE sessions ADD COLUMN prev_remote_id TEXT;
UPDATE sessions SET sent_start = COALESCE(submit_start, started_at)
WHERE status = 'sent' AND sent_ms IS NOT NULL;
"#;

/// v10: billable or not. `tasks.billable` is the provider's default for time
/// on the task (NULL = unknown); `sessions.billable` the choice made in
/// review (NULL = the task's default, see [`BILLABLE`]); `sent_billable` what
/// the provider has. Everything sent so far went out billable.
const MIGRATE_V10: &str = r#"
ALTER TABLE tasks    ADD COLUMN billable      INTEGER;
ALTER TABLE sessions ADD COLUMN billable      INTEGER;
ALTER TABLE sessions ADD COLUMN sent_billable INTEGER;
UPDATE sessions SET billable = 1
WHERE remote_id IS NOT NULL OR prev_remote_id IS NOT NULL
   OR status NOT IN ('draft', 'queued', 'failed', 'discarded', 'superseded');
UPDATE sessions SET sent_billable = 1 WHERE sent_ms IS NOT NULL;
"#;

/// v11: context awareness (opt-in, local only). Learned context → project/
/// task associations (kept until forgotten), the activity timeline (pruned
/// to the retention setting) and the user's exclusions. Targets are local
/// ids of `provider`.
const MIGRATE_V11: &str = r#"
CREATE TABLE context_associations (
    id              INTEGER PRIMARY KEY,
    provider        TEXT    NOT NULL,
    kind            TEXT    NOT NULL,
    value           TEXT    NOT NULL,
    target_kind     TEXT    NOT NULL CHECK (target_kind IN ('project', 'task')),
    target_id       INTEGER NOT NULL,
    positive        INTEGER NOT NULL DEFAULT 0,
    negative        INTEGER NOT NULL DEFAULT 0,
    observations    INTEGER NOT NULL DEFAULT 0,
    last_confirmed  INTEGER,
    last_seen       INTEGER NOT NULL,
    pinned          INTEGER NOT NULL DEFAULT 0,
    UNIQUE (provider, kind, value, target_kind, target_id)
);
CREATE INDEX context_associations_key ON context_associations (provider, kind, value);
CREATE TABLE activity_intervals (
    id           INTEGER PRIMARY KEY,
    started_at   INTEGER NOT NULL UNIQUE,
    ended_at     INTEGER NOT NULL CHECK (ended_at >= started_at),
    state        TEXT    NOT NULL CHECK (state IN ('active', 'idle')),
    app          TEXT    NOT NULL DEFAULT '',
    app_name     TEXT    NOT NULL DEFAULT '',
    label        TEXT    NOT NULL DEFAULT '',
    keys         TEXT    NOT NULL DEFAULT '',
    provider     TEXT,
    target_kind  TEXT,
    target_id    INTEGER,
    confidence   REAL    NOT NULL DEFAULT 0
);
CREATE INDEX activity_intervals_end ON activity_intervals (ended_at);
CREATE TABLE context_exclusions (
    kind   TEXT NOT NULL CHECK (kind IN ('app', 'host', 'workspace')),
    value  TEXT NOT NULL,
    PRIMARY KEY (kind, value)
);
"#;

/// Whether a session (the `sessions` row in scope) is billable: the choice
/// made in review, else its task's default, else billable.
const BILLABLE: &str = "COALESCE(sessions.billable,
    (SELECT t.billable FROM tasks t WHERE t.id = sessions.task_id), 1)";

/// A sent session's values match what the provider has. `ms`, `note` and
/// `billable` are the SQL for the values to compare (current or new).
fn in_sync(ms: &str, note: &str, billable: &str) -> String {
    format!(
        "(sent_ms IS NOT NULL
          AND (sent_ms + 30000) / 60000 = ({ms} + 30000) / 60000
          AND sent_note = {note}
          AND COALESCE(sent_billable, 1) = {billable}
          AND (sent_start IS NULL OR sent_start = COALESCE(submit_start, started_at)))"
    )
}

/// Denormalised task labels stored with each session, so history stays readable
/// even if the task later disappears from the provider.
#[derive(Clone, Copy, Debug)]
pub struct TaskLabel<'a> {
    pub name: &'a str,
    pub project: &'a str,
    pub client: &'a str,
}

/// How newly recorded sessions are filed.
#[derive(Clone, Copy, Debug)]
pub struct NewSessions<'a> {
    pub provider: &'a str,
    /// Queue for submission straight away instead of leaving a draft.
    pub auto_submit: bool,
    /// Align the submitted start to this grid (ms; 0 = submit the actual start).
    pub align_ms: Millis,
    /// Local UTC offset at the session's start, so the grid follows the local clock.
    pub utc_offset_ms: Millis,
}

impl<'a> NewSessions<'a> {
    pub const fn drafts(provider: &'a str) -> Self {
        Self { provider, auto_submit: false, align_ms: 0, utc_offset_ms: 0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmitStatus {
    Draft,
    Queued,
    Sending,
    Sent,
    Failed,
    Discarded,
    /// Replaced by a time edit; hidden, restored if the edit is undone.
    Superseded,
    /// Sent, then edited; the change waits for the user to submit it.
    Edited,
    /// Sent, then edited, and submitted: the remote entry has to be updated.
    Resync,
    /// The update is in flight.
    Updating,
    /// The provider rejected the update; the remote entry still has the old
    /// values. Editing or submitting again retries.
    UpdateFailed,
    /// Sent, then discarded; the deletion waits for the user to submit it.
    MarkedDelete,
    /// Discarded and submitted: the remote entry has to be deleted.
    Delete,
    /// The deletion is in flight.
    Deleting,
    /// The provider refused the deletion; the remote entry still exists.
    /// Discarding or submitting again retries; restoring keeps it.
    DeleteFailed,
}

impl SubmitStatus {
    pub const ALL: [SubmitStatus; 15] = [
        SubmitStatus::Draft,
        SubmitStatus::Queued,
        SubmitStatus::Sending,
        SubmitStatus::Sent,
        SubmitStatus::Failed,
        SubmitStatus::Discarded,
        SubmitStatus::Superseded,
        SubmitStatus::Edited,
        SubmitStatus::Resync,
        SubmitStatus::Updating,
        SubmitStatus::UpdateFailed,
        SubmitStatus::MarkedDelete,
        SubmitStatus::Delete,
        SubmitStatus::Deleting,
        SubmitStatus::DeleteFailed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SubmitStatus::Draft => "draft",
            SubmitStatus::Queued => "queued",
            SubmitStatus::Sending => "sending",
            SubmitStatus::Sent => "sent",
            SubmitStatus::Failed => "failed",
            SubmitStatus::Discarded => "discarded",
            SubmitStatus::Superseded => "superseded",
            SubmitStatus::Edited => "edited",
            SubmitStatus::Resync => "resync",
            SubmitStatus::Updating => "updating",
            SubmitStatus::UpdateFailed => "update_failed",
            SubmitStatus::MarkedDelete => "marked_delete",
            SubmitStatus::Delete => "delete",
            SubmitStatus::Deleting => "deleting",
            SubmitStatus::DeleteFailed => "delete_failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "draft" => SubmitStatus::Draft,
            "queued" => SubmitStatus::Queued,
            "sending" => SubmitStatus::Sending,
            "sent" => SubmitStatus::Sent,
            "failed" => SubmitStatus::Failed,
            "discarded" => SubmitStatus::Discarded,
            "superseded" => SubmitStatus::Superseded,
            "edited" => SubmitStatus::Edited,
            "resync" => SubmitStatus::Resync,
            "updating" => SubmitStatus::Updating,
            "update_failed" => SubmitStatus::UpdateFailed,
            "marked_delete" => SubmitStatus::MarkedDelete,
            "delete" => SubmitStatus::Delete,
            "deleting" => SubmitStatus::Deleting,
            "delete_failed" => SubmitStatus::DeleteFailed,
            _ => return None,
        })
    }

    /// Whether the user may change duration/note. Sent entries may: the
    /// change is pushed to the provider as an update.
    pub fn editable(self) -> bool {
        self.local()
            || matches!(
                self,
                SubmitStatus::Sent
                    | SubmitStatus::Edited
                    | SubmitStatus::Resync
                    | SubmitStatus::UpdateFailed
            )
    }

    /// Not at the provider and not being sent: may be discarded, merged or
    /// replaced by a time edit.
    pub fn local(self) -> bool {
        matches!(self, SubmitStatus::Draft | SubmitStatus::Queued | SubmitStatus::Failed)
    }

    /// Exists at the provider (has a remote id).
    pub fn remote(self) -> bool {
        matches!(
            self,
            SubmitStatus::Sent
                | SubmitStatus::Edited
                | SubmitStatus::Resync
                | SubmitStatus::Updating
                | SubmitStatus::UpdateFailed
                | SubmitStatus::MarkedDelete
                | SubmitStatus::Delete
                | SubmitStatus::Deleting
                | SubmitStatus::DeleteFailed
        )
    }

    /// Discarded, or on its way out: left out of totals.
    pub fn gone(self) -> bool {
        matches!(
            self,
            SubmitStatus::Discarded
                | SubmitStatus::Superseded
                | SubmitStatus::MarkedDelete
                | SubmitStatus::Delete
                | SubmitStatus::Deleting
        )
    }

    /// Waiting for the user to submit it: a draft, a staged change to a sent
    /// entry, or something the provider rejected.
    pub fn to_submit(self) -> bool {
        matches!(
            self,
            SubmitStatus::Draft
                | SubmitStatus::Failed
                | SubmitStatus::Edited
                | SubmitStatus::MarkedDelete
                | SubmitStatus::UpdateFailed
                | SubmitStatus::DeleteFailed
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRecord {
    pub id: i64,
    pub task_id: TaskId,
    pub provider: String,
    pub task_name: String,
    pub project: String,
    pub client: String,
    pub started_at: Millis,
    pub ended_at: Millis,
    /// Start time sent to the provider (aligned, or `started_at`).
    pub submit_start: Millis,
    /// Measured duration; never modified.
    pub actual_ms: Millis,
    /// Automatic rounding at record time; never modified.
    pub rounded_ms: Millis,
    /// What will be submitted: the user's edit, else `rounded_ms`.
    pub billable_ms: Millis,
    pub edited: bool,
    /// Logged as billable: the choice made in review, else the task's default.
    pub billable: bool,
    pub note: String,
    pub status: SubmitStatus,
    pub error: Option<String>,
    pub remote_id: Option<String>,
    pub end_reason: Option<EndReason>,
    /// Created by a time edit (split, merged, moved, …).
    pub from_edit: bool,
    /// What the provider has, for a session that exists there (unknown for
    /// sessions that had a pending change when this was first recorded).
    pub remote_values: Option<RemoteValues>,
}

/// The values a sent session has at the provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteValues {
    pub billable_ms: Millis,
    pub note: String,
    /// Submitted start; unknown for entries recorded before schema v9.
    pub started_at: Option<Millis>,
}

/// Outcome of [`Store::undo_last_edit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Undo {
    Nothing,
    /// The edit's summary.
    Undone(String),
    /// Some of its entries were submitted since; nothing was changed.
    Blocked(String),
}

/// Everything needed to file the sessions an edit creates.
pub struct EditInput<'a> {
    pub request: &'a str,
    pub summary: &'a str,
    pub superseded: &'a [i64],
    pub created: &'a [quarter_core::timeedit::NewEntry],
    /// Provider for entries with no source (added time).
    pub provider: &'a str,
    pub rounding: quarter_core::RoundingPolicy,
    pub align_ms: Millis,
    pub utc_offset_ms: &'a dyn Fn(Millis) -> Millis,
    pub now: Millis,
    /// Auto-submit: send the changes to sent sessions (and the new pieces
    /// that go with them) straight away instead of staging them.
    pub release: bool,
    /// The replaced sessions the previewed plan treated as already at the
    /// provider ([`quarter_core::timeedit::Plan::remote`]). If that no longer
    /// holds, the edit is refused so the result can't differ from the
    /// preview. `None` skips the check.
    pub expect_remote: Option<&'a [i64]>,
}

/// What a [`Submission`] asks the provider to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitAction {
    /// Log a new entry. `uncertain`: a previous attempt may have reached the
    /// provider; reconcile first.
    Log { uncertain: bool },
    /// Overwrite this remote entry with the session's values.
    Update(String),
    /// Delete this remote entry.
    Delete(String),
}

/// A session ready to be sent, with everything resolved to provider ids.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Submission {
    pub session_id: i64,
    pub entry: TimeEntry,
    pub action: SubmitAction,
}

impl Submission {
    /// A previous attempt to log it may have reached the provider.
    pub fn uncertain(&self) -> bool {
        matches!(self.action, SubmitAction::Log { uncertain: true })
    }
}

/// A task created locally that still has to be created at the provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingTask {
    pub task_id: TaskId,
    pub project_remote_id: String,
    pub name: String,
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    /// The whole database as bytes (the web demo saves this in the browser).
    pub fn snapshot(&mut self) -> Result<Vec<u8>> {
        Ok(self.conn.serialize(rusqlite::MAIN_DB)?.to_vec())
    }

    /// Rows changed since the database was opened; a cheap "anything new
    /// to save?" check.
    pub fn total_changes(&self) -> u64 {
        self.conn.total_changes()
    }

    /// An in-memory database from [`snapshot`](Self::snapshot) bytes,
    /// migrated like any other database, so an older snapshot still opens.
    pub fn open_from_snapshot(bytes: &[u8]) -> Result<Self> {
        let mut conn = Connection::open_in_memory()?;
        conn.deserialize_read_exact(rusqlite::MAIN_DB, bytes, bytes.len(), false)?;
        conn.query_row("SELECT COUNT(*) FROM sqlite_schema", [], |_| Ok(()))?;
        Self::init(conn)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "busy_timeout", 2000)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let version: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(Error::InvalidQuery); // written by a newer build; refuse to touch it
        }
        let tx = conn.transaction()?;
        tx.execute_batch(SCHEMA_V1)?;
        if version < 2 {
            tx.execute_batch(MIGRATE_V2)?;
        }
        if version < 3 {
            tx.execute_batch(MIGRATE_V3)?;
        }
        if version < 4 {
            tx.execute_batch(MIGRATE_V4)?;
        }
        if version < 5 {
            tx.execute_batch(MIGRATE_V5)?;
        }
        if version < 6 {
            tx.execute_batch(MIGRATE_V6)?;
        }
        if version < 7 {
            tx.execute_batch(MIGRATE_V7)?;
        }
        // v8: staged changes to sent entries (`edited`, `marked_delete`). No
        // table change; the bump makes older builds refuse the database.
        if version < 9 {
            tx.execute_batch(MIGRATE_V9)?;
        }
        if version < 10 {
            tx.execute_batch(MIGRATE_V10)?;
        }
        if version < 11 {
            tx.execute_batch(MIGRATE_V11)?;
        }
        if version < 12 {
            tx.execute_batch(MIGRATE_V12)?;
        }
        if version < 13 {
            tx.execute_batch(MIGRATE_V13)?;
        }
        if version < 14 {
            tx.execute_batch(MIGRATE_V14)?;
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS context_privacy_revision (revision INTEGER NOT NULL);
             INSERT INTO context_privacy_revision SELECT 0
              WHERE NOT EXISTS (SELECT 1 FROM context_privacy_revision);",
        )?;
        // What the learned time totals depend on. Dropping a cutoff changes
        // nothing by itself: it only happens along with the activity it
        // covered, and whoever deletes that bumps the revisions when needed.
        let revisions: [(&str, &str, &[&str]); 2] = [
            (
                "context_revision",
                "context_revision",
                &["sessions", "active_timer", "context_forget", "context_exclusions", "settings"],
            ),
            ("context_privacy_revision", "privacy", &["context_forget", "context_exclusions"]),
        ];
        for (revision, prefix, tables) in revisions {
            for table in tables {
                for operation in ["INSERT", "UPDATE", "DELETE"] {
                    if *table == "context_forget" && operation == "DELETE" {
                        continue;
                    }
                    tx.execute_batch(&format!(
                        "CREATE TRIGGER IF NOT EXISTS {prefix}_{table}_{operation}
                         AFTER {operation} ON {table}
                         BEGIN UPDATE {revision} SET revision = revision + 1; END;"
                    ))?;
                }
            }
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
        Ok(Self { conn })
    }

    // ---- Timer ----------------------------------------------------------------

    /// Loads the persisted timer state (used for crash/restart recovery).
    /// An unrecognised state value is treated as idle rather than failing startup.
    pub fn load_state(&self) -> Result<TimerState> {
        let row = self
            .conn
            .query_row("SELECT task_id, state, since FROM active_timer WHERE id = 1", [], |r| {
                Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
            })
            .optional()?;
        Ok(match row {
            None => TimerState::Idle,
            Some((task, state, since)) => match state.as_str() {
                "running" => {
                    TimerState::Running(ActiveTimer { task_id: TaskId(task), started_at: since })
                }
                "suspended" => TimerState::Suspended { task_id: TaskId(task), since },
                _ => TimerState::Idle,
            },
        })
    }

    /// Persists a state transition atomically. Returns the id of the session
    /// it recorded, if any.
    pub fn apply<'a>(
        &mut self,
        change: &TimerChange,
        label: impl Fn(TaskId) -> Option<TaskLabel<'a>>,
        new: NewSessions<'_>,
    ) -> Result<Option<i64>> {
        let tx = self.conn.transaction()?;
        let id = match &change.closed {
            Some(ClosedSession::Recorded(session)) => {
                Some(insert_session(&tx, session, label(session.task_id), new)?)
            }
            _ => None,
        };
        write_state(&tx, &change.state)?;
        tx.commit()?;
        Ok(id)
    }

    /// Undoes a switch made at `at`: `from` runs again. The `session` the
    /// switch recorded for it (`None`: too short to keep) is removed and the
    /// timer continues from its start, unless that session was changed or may
    /// have reached the provider; then it stays and the timer continues from
    /// `at`. Returns the running timer.
    pub fn undo_switch(
        &mut self,
        session: Option<i64>,
        from: ActiveTimer,
        at: Millis,
    ) -> Result<ActiveTimer> {
        let tx = self.conn.transaction()?;
        let rejoined = match session {
            None => true,
            Some(id) => {
                tx.execute(
                    "DELETE FROM sessions
                     WHERE id = ?1 AND status IN ('draft', 'queued') AND attempts = 0
                       AND remote_id IS NULL AND note = '' AND billable_ms IS NULL
                       AND billable IS NULL AND edit_id IS NULL",
                    [id],
                )? == 1
            }
        };
        let timer = if rejoined { from } else { ActiveTimer { started_at: at, ..from } };
        write_state(&tx, &TimerState::Running(timer))?;
        tx.commit()?;
        Ok(timer)
    }

    // ---- Sessions / review ------------------------------------------------------

    /// Most recent sessions first. Discarded sessions are included (the UI
    /// shows them dimmed so a discard can be undone).
    pub fn recent_sessions(&self, limit: usize) -> Result<Vec<SessionRecord>> {
        self.query_sessions(
            "WHERE status != 'superseded' ORDER BY started_at DESC, id DESC LIMIT ?1",
            [limit as i64],
        )
    }

    /// Sessions that started in `[start, end)`, newest first. Discarded
    /// sessions are included, as in [`Store::recent_sessions`].
    pub fn sessions_between(&self, start: Millis, end: Millis) -> Result<Vec<SessionRecord>> {
        self.query_sessions(
            "WHERE status != 'superseded' AND started_at >= ?1 AND started_at < ?2
             ORDER BY started_at DESC, id DESC",
            [start, end],
        )
    }

    fn query_sessions(
        &self,
        tail: &str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<SessionRecord>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT id, task_id, provider, task_name, project, client, started_at, ended_at,
                    actual_ms, rounded_ms, billable_ms, note, status, error, remote_id, end_reason,
                    COALESCE(submit_start, started_at), edit_id IS NOT NULL, sent_ms, sent_note,
                    sent_start, {BILLABLE}
             FROM sessions {tail}"
        ))?;
        let rows = stmt.query_map(params, |r| {
            let rounded_ms: Millis = r.get(9)?;
            let billable: Option<Millis> = r.get(10)?;
            Ok(SessionRecord {
                id: r.get(0)?,
                task_id: TaskId(r.get(1)?),
                provider: r.get(2)?,
                task_name: r.get(3)?,
                project: r.get(4)?,
                client: r.get(5)?,
                started_at: r.get(6)?,
                ended_at: r.get(7)?,
                submit_start: r.get(16)?,
                actual_ms: r.get(8)?,
                rounded_ms,
                billable_ms: billable.unwrap_or(rounded_ms),
                edited: billable.is_some_and(|b| b != rounded_ms),
                billable: r.get(21)?,
                note: r.get(11)?,
                status: SubmitStatus::parse(&r.get::<_, String>(12)?)
                    .unwrap_or(SubmitStatus::Draft),
                error: r.get(13)?,
                remote_id: r.get(14)?,
                end_reason: EndReason::parse(&r.get::<_, String>(15)?),
                from_edit: r.get(17)?,
                remote_values: match (r.get::<_, Option<Millis>>(18)?, r.get(19)?) {
                    (Some(billable_ms), Some(note)) => {
                        Some(RemoteValues { billable_ms, note, started_at: r.get(20)? })
                    }
                    _ => None,
                },
            })
        })?;
        rows.collect()
    }

    pub fn session_count(&self) -> Result<i64> {
        self.conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
    }

    // ---- Time edits ---------------------------------------------------------------

    /// Applies an approved edit in one transaction: supersedes the replaced
    /// sessions and inserts the new ones as drafts, rounded with `rounding`
    /// and aligned like freshly recorded sessions.
    ///
    /// A replaced session that is already at the provider (sent, edited or
    /// with a rejected update) hands its remote entry to the earliest new
    /// piece of the same task, which becomes `edited` — an update of that
    /// entry. If no piece takes it (merged away, moved to another task,
    /// removed) the session stays visible as `marked_delete`. With `release`
    /// these go out at once (`resync` / `delete`, new pieces `queued`).
    ///
    /// Returns `None` (and changes nothing) if any replaced session can't be
    /// edited — e.g. it was submitted while the edit was being reviewed.
    pub fn apply_edit(&mut self, input: &EditInput<'_>) -> Result<Option<i64>> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO time_edits (created_at, request, summary) VALUES (?1, ?2, ?3)",
            params![input.now, input.request, input.summary],
        )?;
        let edit = tx.last_insert_rowid();
        // Replaced sessions at the provider: (id, task, remote id).
        let mut remote: Vec<(i64, u32, String)> = Vec::new();
        for id in input.superseded {
            let row: Option<(String, u32, Option<String>)> = tx
                .query_row(
                    "SELECT status, task_id, remote_id FROM sessions WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            match row {
                Some((st, ..)) if matches!(st.as_str(), "draft" | "queued" | "failed") => {}
                Some((st, task, Some(rid)))
                    if matches!(st.as_str(), "sent" | "edited" | "update_failed") =>
                {
                    remote.push((*id, task, rid));
                }
                _ => return Ok(None), // dropped: rolls back
            }
        }
        if let Some(expected) = input.expect_remote {
            let mut now: Vec<i64> = remote.iter().map(|(id, ..)| *id).collect();
            let mut was = expected.to_vec();
            now.sort_unstable();
            was.sort_unstable();
            if now != was {
                return Ok(None); // submitted (or not) meanwhile: preview is stale
            }
        }
        // Which new piece takes over each remote entry — the same mapping the
        // preview showed.
        let keys: Vec<(i64, quarter_core::TaskId)> =
            remote.iter().map(|(id, task, _)| (*id, quarter_core::TaskId(*task))).collect();
        let heir = quarter_core::timeedit::heirs(input.created, &keys);
        let handed: Vec<bool> = (0..remote.len()).map(|r| heir.contains(&Some(r))).collect();
        for id in input.superseded {
            let r = remote.iter().position(|(rid, ..)| rid == id);
            let n = match r {
                None => tx.execute(
                    "UPDATE sessions SET prev_status = status, status = 'superseded',
                                         superseded_by = ?2
                     WHERE id = ?1",
                    params![id, edit],
                )?,
                // Hands its remote entry over: hidden, id kept for undo.
                Some(r) if handed[r] => tx.execute(
                    "UPDATE sessions SET prev_status = status, status = 'superseded',
                                         superseded_by = ?2, prev_remote_id = remote_id,
                                         remote_id = NULL
                     WHERE id = ?1",
                    params![id, edit],
                )?,
                // Nobody takes it: the remote entry has to be deleted.
                Some(_) => tx.execute(
                    "UPDATE sessions SET prev_status = status, superseded_by = ?2,
                                         status = CASE WHEN ?3 THEN 'delete'
                                                       ELSE 'marked_delete' END,
                                         error = NULL, next_attempt_at = NULL
                     WHERE id = ?1",
                    params![id, edit, input.release],
                )?,
            };
            if n != 1 {
                return Ok(None);
            }
        }
        for (i, e) in input.created.iter().enumerate() {
            // Labels and provider come from the first source; added time is
            // labelled from the task row.
            let source = e.sources.first().copied().unwrap_or(-1);
            let label: Option<(String, String, String, String)> = tx
                .query_row(
                    "SELECT t.name, p.name, p.client, t.provider FROM tasks t
                     JOIN projects p ON p.id = t.project_id WHERE t.id = ?1",
                    [e.task_id.0],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let fallback: Option<(String, String, String, String)> = tx
                .query_row(
                    "SELECT task_name, project, client, provider FROM sessions WHERE id = ?1",
                    [source],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let (name, project, client, provider) = label.or(fallback).unwrap_or_else(|| {
                (
                    format!("Unknown task {}", e.task_id),
                    String::new(),
                    String::new(),
                    input.provider.into(),
                )
            });
            let actual = e.ended_at - e.started_at;
            let rounded = input.rounding.apply(actual);
            let submit_start = (provider != LOCAL_PROVIDER && input.align_ms > 0).then(|| {
                quarter_core::align_start(
                    e.started_at,
                    input.align_ms,
                    (input.utc_offset_ms)(e.started_at),
                )
            });
            let status = match (heir[i], input.release) {
                (Some(_), false) => "edited",
                (Some(_), true) => "resync",
                (None, true) if provider != LOCAL_PROVIDER && !remote.is_empty() && rounded > 0 => {
                    "queued"
                }
                (None, _) => "draft",
            };
            tx.prepare_cached(
                "INSERT INTO sessions (task_id, task_name, project, client, started_at, ended_at,
                                       actual_ms, rounded_ms, billable_ms, note, end_reason,
                                       provider, status, submit_start, edit_id, billable)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'edited', ?11, ?12, ?13, ?14,
                         -- A piece of the same task keeps the billable choice.
                         (SELECT billable FROM sessions WHERE id = ?15 AND task_id = ?1))",
            )?
            .execute(params![
                e.task_id.0,
                name,
                project,
                client,
                e.started_at,
                e.ended_at,
                actual,
                rounded,
                e.billable_ms.filter(|b| *b != rounded),
                e.note.trim(),
                provider,
                status,
                submit_start,
                edit,
                source,
            ])?;
            if let Some(r) = heir[i] {
                // Take over the remote entry and the record of what it holds.
                let new_id = tx.last_insert_rowid();
                tx.execute(
                    "UPDATE sessions SET (remote_id, sent_at, sent_ms, sent_note, sent_start,
                                          sent_billable) =
                         (SELECT prev_remote_id, sent_at, sent_ms, sent_note, sent_start,
                                 sent_billable
                          FROM sessions WHERE id = ?2)
                     WHERE id = ?1",
                    params![new_id, remote[r].0],
                )?;
            }
        }
        tx.commit()?;
        Ok(Some(edit))
    }

    /// The most recent edit that can still be undone: `(id, summary)`.
    pub fn last_edit(&self) -> Result<Option<(i64, String)>> {
        self.conn
            .query_row(
                "SELECT id, summary FROM time_edits WHERE undone_at IS NULL ORDER BY id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
    }

    /// Undoes the most recent edit: deletes the sessions it created and
    /// restores the ones it replaced to their previous status. Refused if any
    /// created session has been submitted (or is being submitted) since.
    pub fn undo_last_edit(&mut self, now: Millis) -> Result<Undo> {
        let Some((edit, summary)) = self.last_edit()? else {
            return Ok(Undo::Nothing);
        };
        let tx = self.conn.transaction()?;
        // Refused once any of it reached the provider: a created session was
        // logged or its update/deletion submitted, or a replaced session's
        // deletion was submitted. Staged changes are fine.
        let locked: i64 = tx.query_row(
            "SELECT COUNT(*) FROM sessions
             WHERE (edit_id = ?1
                    AND status NOT IN ('draft', 'queued', 'failed', 'discarded', 'superseded',
                                       'edited', 'marked_delete'))
                OR (superseded_by = ?1
                    AND status IN ('delete', 'deleting', 'delete_failed', 'discarded'))",
            [edit],
            |r| r.get(0),
        )?;
        if locked > 0 {
            return Ok(Undo::Blocked(summary));
        }
        // Created rows that a later edit superseded in turn: that later edit
        // was undone first (edits undo newest-first), so none remain here.
        tx.execute("DELETE FROM sessions WHERE edit_id = ?1", [edit])?;
        tx.execute(
            "UPDATE sessions SET status = COALESCE(prev_status, 'draft'), prev_status = NULL,
                                 superseded_by = NULL,
                                 remote_id = COALESCE(prev_remote_id, remote_id),
                                 prev_remote_id = NULL
             WHERE superseded_by = ?1",
            [edit],
        )?;
        tx.execute("UPDATE time_edits SET undone_at = ?2 WHERE id = ?1", params![edit, now])?;
        tx.commit()?;
        Ok(Undo::Undone(summary))
    }

    /// Edits the billable duration and note. Setting the duration back to
    /// the automatic value clears the override. Editing a failed session turns
    /// it back into a draft. A sent session becomes `sent` if it now matches
    /// what the provider has, otherwise `edited` (staged) — or `resync` if
    /// `release` (auto-submit) or the change was already submitted.
    ///
    /// Refused (returns `false`) while a request for the session is in flight,
    /// and for a sent session whose duration would round to zero minutes —
    /// that is a deletion, not an edit.
    pub fn edit_session(
        &mut self,
        id: i64,
        billable_ms: Millis,
        note: &str,
        release: bool,
    ) -> Result<bool> {
        let n = self.conn.execute(
            &format!(
                "UPDATE sessions
             SET status = CASE
                     WHEN status = 'failed' THEN 'draft'
                     WHEN status NOT IN ('sent', 'edited', 'resync', 'update_failed') THEN status
                     -- In sync with the provider: known remote values match, or
                     -- (unknown) a sent entry keeps its current values.
                     WHEN {}
                       OR (sent_ms IS NULL AND status = 'sent'
                           AND (COALESCE(billable_ms, rounded_ms) + 30000) / 60000
                                   = (?2 + 30000) / 60000
                           AND note = ?3) THEN 'sent'
                     WHEN status = 'resync' OR ?4 THEN 'resync'
                     ELSE 'edited' END,
                 next_attempt_at = CASE WHEN status IN ('sent', 'edited', 'resync', 'update_failed')
                                        THEN NULL ELSE next_attempt_at END,
                 billable_ms = CASE WHEN ?2 = rounded_ms THEN NULL ELSE ?2 END,
                 note = ?3,
                 error = NULL
             WHERE id = ?1
               AND (status IN ('draft', 'queued', 'failed')
                    OR (status IN ('sent', 'edited', 'resync', 'update_failed') AND ?2 >= 30000))",
                in_sync("?2", "?3", BILLABLE)
            ),
            params![id, billable_ms.max(0), note.trim(), release],
        )?;
        Ok(n == 1)
    }

    /// Logs the session as billable or not. Same status rules as
    /// [`Store::edit_session`]: a sent session is staged (`edited`), or
    /// `resync` with `release`, unless this puts it back in sync.
    pub fn set_billable(&mut self, id: i64, billable: bool, release: bool) -> Result<bool> {
        let n = self.conn.execute(
            &format!(
                "UPDATE sessions
             SET status = CASE
                     WHEN status = 'failed' THEN 'draft'
                     WHEN status NOT IN ('sent', 'edited', 'resync', 'update_failed') THEN status
                     WHEN {}
                       OR (sent_ms IS NULL AND status = 'sent' AND {BILLABLE} = ?2) THEN 'sent'
                     WHEN status = 'resync' OR ?3 THEN 'resync'
                     ELSE 'edited' END,
                 next_attempt_at = CASE WHEN status IN ('sent', 'edited', 'resync', 'update_failed')
                                        THEN NULL ELSE next_attempt_at END,
                 billable = ?2,
                 error = NULL
             WHERE id = ?1
               AND status IN ('draft', 'queued', 'failed', 'sent', 'edited', 'resync',
                              'update_failed')",
                in_sync("COALESCE(billable_ms, rounded_ms)", "note", "?2")
            ),
            params![id, billable, release],
        )?;
        Ok(n == 1)
    }

    /// Sets only the description. Same editability rules as
    /// [`Store::edit_session`].
    pub fn set_note(&mut self, id: i64, note: &str) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE sessions
             SET note = ?2, error = NULL,
                 status = CASE WHEN status = 'failed' THEN 'draft' ELSE status END
             WHERE id = ?1 AND status IN ('draft', 'queued', 'failed')",
            params![id, note.trim()],
        )?;
        Ok(n == 1)
    }

    /// Queues drafts/failed sessions for submission, submits staged changes
    /// to sent sessions, and retries rejected updates and deletions. Sessions whose billable time is zero are left as drafts.
    /// Returns how many were queued.
    pub fn queue(&mut self, ids: &[i64]) -> Result<usize> {
        self.transition(
            ids,
            "UPDATE sessions
             SET status = CASE status WHEN 'edited' THEN 'resync'
                                      WHEN 'update_failed' THEN 'resync'
                                      WHEN 'marked_delete' THEN 'delete'
                                      WHEN 'delete_failed' THEN 'delete'
                                      ELSE 'queued' END,
                 error = NULL, next_attempt_at = NULL
             WHERE id = ?1 AND provider != 'local'
               AND status IN ('draft', 'failed', 'edited', 'update_failed', 'marked_delete',
                              'delete_failed')
               AND COALESCE(billable_ms, rounded_ms) > 0",
        )
    }

    /// Takes back a submission that has not gone out: queued sessions become
    /// drafts, submitted changes to sent sessions are staged again.
    pub fn unqueue(&mut self, ids: &[i64]) -> Result<usize> {
        self.transition(
            ids,
            "UPDATE sessions
             SET status = CASE status WHEN 'queued' THEN 'draft'
                                      WHEN 'resync' THEN 'edited'
                                      ELSE 'marked_delete' END,
                 next_attempt_at = NULL
             WHERE id = ?1 AND status IN ('queued', 'resync', 'delete')",
        )
    }

    /// Discards sessions. A session that exists at the provider is marked for
    /// deletion (`marked_delete`, staged; `delete` if `release`) so the remote
    /// entry is deleted first. Sessions with a request in flight are left
    /// alone.
    pub fn discard(&mut self, ids: &[i64], release: bool) -> Result<usize> {
        self.transition_with(
            ids,
            release,
            "UPDATE sessions
             SET status = CASE WHEN status IN ('draft', 'queued', 'failed') THEN 'discarded'
                               WHEN ?2 THEN 'delete'
                               ELSE 'marked_delete' END,
                 error = CASE WHEN status IN ('draft', 'queued', 'failed') THEN error END,
                 next_attempt_at = NULL
             WHERE id = ?1
               AND status IN ('draft', 'queued', 'failed', 'sent', 'edited', 'resync',
                              'update_failed', 'delete_failed')",
        )
    }

    /// Restores discarded sessions as drafts, and cancels deletions that have
    /// not gone out. A kept entry is `sent` if it matches what the provider
    /// has; otherwise (edited before it was discarded, or unknown) its values
    /// still have to go out: `edited`, or `resync` if `release`.
    pub fn restore(&mut self, ids: &[i64], release: bool) -> Result<usize> {
        self.transition_with(
            ids,
            release,
            &format!(
                "UPDATE sessions
             SET status = CASE
                     WHEN status = 'discarded' THEN 'draft'
                     WHEN {} THEN 'sent'
                     WHEN ?2 THEN 'resync'
                     ELSE 'edited' END,
                 error = CASE WHEN status = 'discarded' THEN error END,
                 next_attempt_at = CASE WHEN status = 'discarded' THEN next_attempt_at END
             WHERE id = ?1
               AND status IN ('discarded', 'marked_delete', 'delete', 'delete_failed')",
                in_sync("COALESCE(billable_ms, rounded_ms)", "note", BILLABLE)
            ),
        )
    }

    /// Drops a pending change to a sent session — an edit, a failed update or
    /// a deletion that has not gone out, staged or submitted — and puts back
    /// what the provider has. No request is needed. Refused (`false`) while a
    /// request is in flight, if the provider's values are unknown, or if a
    /// time edit moved the entry (undo the edit instead).
    pub fn revert(&mut self, id: i64) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE sessions
             SET billable_ms = CASE WHEN sent_ms = rounded_ms THEN NULL ELSE sent_ms END,
                 note = sent_note, billable = COALESCE(sent_billable, billable),
                 status = 'sent', error = NULL, next_attempt_at = NULL
             WHERE id = ?1 AND sent_ms IS NOT NULL AND sent_note IS NOT NULL
               AND (sent_start IS NULL OR sent_start = COALESCE(submit_start, started_at))
               AND status IN ('edited', 'resync', 'update_failed', 'marked_delete', 'delete',
                              'delete_failed')",
            [id],
        )?;
        Ok(n == 1)
    }

    /// [`Store::transition`] with a second parameter (`?2`).
    fn transition_with(&mut self, ids: &[i64], arg: bool, sql: &str) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let mut n = 0;
        {
            let mut stmt = tx.prepare(sql)?;
            for id in ids {
                n += stmt.execute(params![id, arg])?;
            }
        }
        tx.commit()?;
        Ok(n)
    }

    fn transition(&mut self, ids: &[i64], sql: &str) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let mut n = 0;
        {
            let mut stmt = tx.prepare(sql)?;
            for id in ids {
                n += stmt.execute([id])?;
            }
        }
        tx.commit()?;
        Ok(n)
    }

    // ---- Submission outbox --------------------------------------------------------

    /// The oldest session due for submission (or an update or deletion) to
    /// `provider`.
    /// Skips sessions whose task has not been created remotely yet, and
    /// backed-off rows.
    pub fn next_submission(&self, provider: &str, now: Millis) -> Result<Option<Submission>> {
        self.conn
            .query_row(
                "SELECT s.id, t.remote_id, p.remote_id, COALESCE(s.submit_start, s.started_at),
                        COALESCE(s.billable_ms, s.rounded_ms), s.note, s.status, s.remote_id,
                        COALESCE(s.billable, t.billable, 1)
                 FROM sessions s
                 JOIN tasks t ON t.id = s.task_id AND t.provider = s.provider
                 JOIN projects p ON p.id = t.project_id
                 WHERE s.status IN ('queued', 'sending', 'resync', 'updating', 'delete', 'deleting')
                   AND s.provider = ?1
                   AND t.remote_id IS NOT NULL
                   AND (s.next_attempt_at IS NULL OR s.next_attempt_at <= ?2)
                 -- Deletions last: if a time edit's changes only partly go
                 -- out, time is briefly counted twice rather than lost.
                 ORDER BY s.status IN ('delete', 'deleting'), s.started_at, s.id LIMIT 1",
                params![provider, now],
                |r| {
                    let ms: Millis = r.get(4)?;
                    let status: String = r.get(6)?;
                    let remote: Option<String> = r.get(7)?;
                    let action = match (status.as_str(), remote) {
                        ("resync" | "updating", Some(id)) => SubmitAction::Update(id),
                        ("delete" | "deleting", Some(id)) => SubmitAction::Delete(id),
                        (s, _) => SubmitAction::Log { uncertain: s == "sending" },
                    };
                    Ok(Submission {
                        session_id: r.get(0)?,
                        entry: TimeEntry {
                            task_id: r.get(1)?,
                            project_id: r.get(2)?,
                            started_at: r.get(3)?,
                            minutes: (ms + 30_000) / 60_000,
                            description: r.get(5)?,
                            billable: r.get(8)?,
                        },
                        action,
                    })
                },
            )
            .optional()
    }

    /// Sessions queued, waiting for an update or deletion, or in flight for
    /// `provider` (for the UI badge).
    pub fn outbox_len(&self, provider: &str) -> Result<i64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM sessions
             WHERE provider = ?1
               AND status IN ('queued', 'sending', 'resync', 'updating', 'delete', 'deleting')",
            [provider],
            |r| r.get(0),
        )
    }

    /// `ids` plus every session that belongs to the same time edits (created
    /// by them, or replaced by them and still visible), so a submission never
    /// sends half of an edit — e.g. the merged entry without the deletion of
    /// the entry merged into it.
    pub fn with_edit_siblings(&self, ids: &[i64]) -> Result<Vec<i64>> {
        let mut out: Vec<i64> = ids.to_vec();
        let mut stmt = self.conn.prepare_cached(
            "SELECT s.id FROM sessions s
             JOIN sessions me ON me.id = ?1
             WHERE s.status != 'superseded'
               AND ((me.edit_id IS NOT NULL
                     AND (s.edit_id = me.edit_id OR s.superseded_by = me.edit_id))
                 OR (me.superseded_by IS NOT NULL
                     AND (s.edit_id = me.superseded_by OR s.superseded_by = me.superseded_by)))",
        )?;
        for id in ids {
            for row in stmt.query_map([id], |r| r.get::<_, i64>(0))? {
                let sib = row?;
                if !out.contains(&sib) {
                    out.push(sib);
                }
            }
        }
        Ok(out)
    }

    /// Changes to sent sessions of `provider` that wait for the user to
    /// submit them (staged, or rejected by the provider), across all weeks.
    pub fn unsubmitted_changes(&self, provider: &str) -> Result<i64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM sessions
             WHERE provider = ?1
               AND status IN ('edited', 'marked_delete', 'update_failed', 'delete_failed')",
            [provider],
            |r| r.get(0),
        )
    }

    /// Claims a session before the request goes out (`sending`, `updating`
    /// or `deleting`). Committed *before* the network call, so a
    /// crash mid-request leaves it marked, and edits wait for the outcome.
    pub fn mark_sending(&mut self, id: i64) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE sessions
             SET status = CASE WHEN status IN ('resync', 'updating') THEN 'updating'
                               WHEN status IN ('delete', 'deleting') THEN 'deleting'
                               ELSE 'sending' END,
                 attempts = attempts + 1
             WHERE id = ?1
               AND status IN ('queued', 'sending', 'resync', 'updating', 'delete', 'deleting')",
            [id],
        )?;
        Ok(n == 1)
    }

    pub fn mark_sent(&mut self, id: i64, remote_id: &str, now: Millis) -> Result<()> {
        self.conn.execute(
            &format!(
                "UPDATE sessions SET status = 'sent', remote_id = ?2, sent_at = ?3, error = NULL,
                                 next_attempt_at = NULL,
                                 sent_ms = COALESCE(billable_ms, rounded_ms), sent_note = note,
                                 sent_start = COALESCE(submit_start, started_at),
                                 billable = {BILLABLE}, sent_billable = {BILLABLE}
             WHERE id = ?1 AND status = 'sending'"
            ),
            params![id, remote_id, now],
        )?;
        Ok(())
    }

    /// The remote entry now has the session's values.
    pub fn mark_updated(&mut self, id: i64, now: Millis) -> Result<()> {
        self.conn.execute(
            &format!(
                "UPDATE sessions SET status = 'sent', sent_at = ?2, error = NULL,
                                 next_attempt_at = NULL,
                                 sent_ms = COALESCE(billable_ms, rounded_ms), sent_note = note,
                                 sent_start = COALESCE(submit_start, started_at),
                                 billable = {BILLABLE}, sent_billable = {BILLABLE}
             WHERE id = ?1 AND status = 'updating'"
            ),
            params![id, now],
        )?;
        Ok(())
    }

    /// The remote entry is gone: the session is discarded and no longer
    /// linked to it, so restoring it later logs a new entry.
    pub fn mark_deleted(&mut self, id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions SET status = 'discarded', remote_id = NULL, sent_at = NULL,
                                 sent_ms = NULL, sent_note = NULL, sent_start = NULL,
                                 sent_billable = NULL,
                                 error = NULL, next_attempt_at = NULL
             WHERE id = ?1 AND status = 'deleting'",
            [id],
        )?;
        Ok(())
    }

    /// Definitive rejection: the user has to fix something and re-queue.
    /// A rejected update or deletion keeps its remote id.
    pub fn mark_failed(&mut self, id: i64, error: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions
             SET status = CASE status WHEN 'updating' THEN 'update_failed'
                                      WHEN 'deleting' THEN 'delete_failed'
                                      ELSE 'failed' END,
                 error = ?2, next_attempt_at = NULL
             WHERE id = ?1 AND status IN ('sending', 'updating', 'deleting')",
            params![id, error],
        )?;
        Ok(())
    }

    /// Transient failure. If the request may have been applied the row stays
    /// `sending` (so the next attempt reconciles first); otherwise it goes
    /// back to `queued`. An update or deletion goes back to `resync` /
    /// `delete` either way: sending it again is harmless.
    pub fn mark_retry(
        &mut self,
        id: i64,
        error: &str,
        retry_at: Millis,
        maybe_applied: bool,
    ) -> Result<()> {
        let status = if maybe_applied { "sending" } else { "queued" };
        self.conn.execute(
            "UPDATE sessions
             SET status = CASE status WHEN 'updating' THEN 'resync'
                                      WHEN 'deleting' THEN 'delete'
                                      ELSE ?2 END,
                 error = ?3, next_attempt_at = ?4
             WHERE id = ?1 AND status IN ('sending', 'updating', 'deleting')",
            params![id, status, error, retry_at],
        )?;
        Ok(())
    }

    // ---- Catalog --------------------------------------------------------------------

    pub fn has_cached_projects(&self, provider: &str) -> Result<bool> {
        self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE provider = ?1)",
            [provider],
            |row| row.get(0),
        )
    }

    /// Active projects and tasks of `provider`. Tasks come most recently
    /// tracked first, then assigned-to-me, then by client/project/name.
    pub fn load_catalog(&self, provider: &str) -> Result<Catalog> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, name, client, provider FROM projects
             WHERE provider = ?1 AND active = 1
             ORDER BY client COLLATE NOCASE, name COLLATE NOCASE",
        )?;
        let mut projects = Vec::new();
        let mut local_projects = Vec::new();
        let mut rows = stmt.query([provider])?;
        while let Some(row) = rows.next()? {
            let id = ProjectId(row.get(0)?);
            if row.get::<_, String>(3)? == LOCAL_PROVIDER {
                local_projects.push(id);
            }
            projects.push(Project { id, name: row.get(1)?, client: row.get(2)? });
        }

        let mut stmt = self.conn.prepare_cached(
            "SELECT t.id, t.project_id, t.name, p.name, p.client, t.mine,
                    t.remote_id IS NULL AND t.provider != 'local',
                    t.provider = 'local' AND t.name = ''
             FROM tasks t
             JOIN projects p ON p.id = t.project_id AND p.active = 1
             LEFT JOIN (SELECT task_id, MAX(started_at) AS last FROM sessions
                        WHERE provider = ?1 GROUP BY task_id) u ON u.task_id = t.id
             WHERE t.provider = ?1 AND t.active = 1
             ORDER BY u.last IS NULL, u.last DESC, t.mine DESC,
                      p.client COLLATE NOCASE, p.name COLLATE NOCASE, t.name COLLATE NOCASE",
        )?;
        let mut tasks = Vec::new();
        let mut project_timers = Vec::new();
        let mut rows = stmt.query([provider])?;
        while let Some(row) = rows.next()? {
            let id = TaskId(row.get(0)?);
            let project: String = row.get(3)?;
            let name = if row.get::<_, bool>(7)? {
                project_timers.push(id);
                project.clone()
            } else {
                row.get(2)?
            };
            tasks.push(Task {
                id,
                project_id: ProjectId(row.get(1)?),
                name,
                project,
                client: row.get(4)?,
                mine: row.get(5)?,
                pending: row.get(6)?,
            });
        }
        Ok(Catalog::new(projects, tasks).with_local_targets(local_projects, project_timers))
    }

    /// Replaces the project list. Projects missing from `projects` are hidden
    /// (not deleted: sessions and tasks may still refer to them).
    pub fn sync_projects(&mut self, provider: &str, projects: &[RemoteProject]) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("UPDATE projects SET active = 0 WHERE provider = ?1", [provider])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO projects (provider, remote_id, name, client, active) VALUES (?1, ?2, ?3, ?4, 1)
                 ON CONFLICT (provider, remote_id) DO UPDATE
                 SET name = excluded.name, client = excluded.client, active = 1",
            )?;
            for p in projects {
                stmt.execute(params![provider, p.id, p.name, p.client])?;
            }
        }
        tx.commit()
    }

    /// Replaces the set of tasks assigned to the user. A task that is no
    /// longer assigned stays visible only if its project's full task list has
    /// been fetched (then that fetch is the authority on whether it exists).
    pub fn sync_my_tasks(&mut self, provider: &str, tasks: &[RemoteTask]) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE tasks SET mine = 0,
                 active = CASE WHEN (SELECT tasks_synced_at FROM projects WHERE id = tasks.project_id)
                                    IS NULL THEN 0 ELSE active END
             WHERE provider = ?1 AND mine = 1 AND remote_id IS NOT NULL",
            [provider],
        )?;
        upsert_tasks(&tx, provider, tasks)?;
        tx.commit()
    }

    /// Replaces one project's full task list.
    pub fn sync_project_tasks(
        &mut self,
        provider: &str,
        project_remote_id: &str,
        tasks: &[RemoteTask],
        now: Millis,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        let Some(project) = project_row(&tx, provider, project_remote_id)? else {
            return Ok(()); // project vanished meanwhile
        };
        tx.execute(
            "UPDATE tasks SET active = 0 WHERE project_id = ?1 AND remote_id IS NOT NULL",
            [project],
        )?;
        upsert_tasks(&tx, provider, tasks)?;
        tx.execute(
            "UPDATE projects SET tasks_synced_at = ?2 WHERE id = ?1",
            params![project, now],
        )?;
        tx.commit()
    }

    pub fn project_tasks_synced_at(&self, project: ProjectId) -> Result<Option<Millis>> {
        self.conn
            .query_row("SELECT tasks_synced_at FROM projects WHERE id = ?1", [project.0], |r| {
                r.get(0)
            })
            .optional()
            .map(Option::flatten)
    }

    pub fn project_remote_id(&self, project: ProjectId) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT remote_id FROM projects WHERE id = ?1 AND provider != 'local'",
                [project.0],
                |r| r.get(0),
            )
            .optional()
    }

    pub fn task_remote_id(&self, task: TaskId) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT remote_id FROM tasks WHERE id = ?1", [task.0], |r| r.get(0))
            .optional()
            .map(Option::flatten)
    }

    /// Adds (or refreshes) a task the provider just created, e.g. from an
    /// email; returns its local id.
    pub fn add_remote_task(&mut self, provider: &str, task: &RemoteTask) -> Result<Option<TaskId>> {
        let tx = self.conn.transaction()?;
        upsert_tasks(&tx, provider, std::slice::from_ref(task))?;
        let id = tx
            .query_row(
                "SELECT id FROM tasks WHERE provider = ?1 AND remote_id = ?2",
                params![provider, task.id],
                |r| r.get(0),
            )
            .optional()?
            .map(TaskId);
        tx.commit()?;
        Ok(id)
    }

    /// Hides a task completed from Quarter (a later sync agrees).
    pub fn deactivate_task(&mut self, task: TaskId) -> Result<()> {
        self.conn.execute("UPDATE tasks SET active = 0, mine = 0 WHERE id = ?1", [task.0])?;
        Ok(())
    }

    /// Remembers that emails matching `keys` (sender address, domain) went
    /// to `project` (and task list).
    pub fn learn_email_route(
        &mut self,
        provider: &str,
        keys: &[String],
        project: ProjectId,
        tasklist: Option<&str>,
        now: Millis,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        for key in keys {
            tx.execute(
                "INSERT INTO email_routes (provider, key, project_id, tasklist, uses, last_used)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5)
                 ON CONFLICT (provider, key, project_id) DO UPDATE SET
                     uses = uses + 1, last_used = excluded.last_used,
                     tasklist = COALESCE(excluded.tasklist, tasklist)",
                params![provider, key, project.0, tasklist, now],
            )?;
        }
        tx.commit()
    }

    /// Projects previously chosen for emails matching `keys`, best first.
    /// Earlier keys (the exact address) outweigh later ones (the domain).
    pub fn email_routes(
        &self,
        provider: &str,
        keys: &[String],
    ) -> Result<Vec<(ProjectId, Option<String>)>> {
        let mut scored: Vec<(ProjectId, Option<String>, i64, Millis)> = Vec::new();
        let mut stmt = self.conn.prepare_cached(
            "SELECT r.project_id, r.tasklist, r.uses, r.last_used FROM email_routes r
             JOIN projects p ON p.id = r.project_id AND p.active = 1
             WHERE r.provider = ?1 AND r.key = ?2",
        )?;
        for (rank, key) in keys.iter().enumerate() {
            let weight = 10_i64.pow((keys.len() - rank) as u32);
            let rows = stmt.query_map(params![provider, key], |r| {
                Ok((
                    ProjectId(r.get(0)?),
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get(3)?,
                ))
            })?;
            for row in rows {
                let (project, list, uses, last) = row?;
                match scored.iter_mut().find(|(p, ..)| *p == project) {
                    Some(e) => {
                        e.2 += uses * weight;
                        e.3 = e.3.max(last);
                        if e.1.is_none() {
                            e.1 = list;
                        }
                    }
                    None => scored.push((project, list, uses * weight, last)),
                }
            }
        }
        scored.sort_by(|a, b| b.2.cmp(&a.2).then(b.3.cmp(&a.3)));
        Ok(scored.into_iter().map(|(p, l, ..)| (p, l)).collect())
    }

    /// Creates a task locally (pending until the provider confirms it).
    pub fn create_local_project(&mut self, name: &str) -> Result<ProjectId> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO projects (provider, remote_id, name) VALUES (?1, hex(randomblob(16)), ?2)",
            params![LOCAL_PROVIDER, name],
        )?;
        let id = ProjectId(tx.last_insert_rowid() as u32);
        // The timer uses a task ID for every target. An empty task name represents
        // time recorded directly against this local project.
        tx.execute(
            "INSERT INTO tasks (provider, project_id, name, mine) VALUES (?1, ?2, '', 1)",
            params![LOCAL_PROVIDER, id.0],
        )?;
        tx.commit()?;
        Ok(id)
    }

    pub fn change_local_item(&mut self, item: LocalItem, name: Option<&str>) -> Result<bool> {
        let (table, id, condition) = match item {
            LocalItem::Project(id) => ("projects", id.0, ""),
            LocalItem::Task(id) => ("tasks", id.0, "AND name != ''"),
        };
        let changed = self.conn.execute(
            &format!(
                "UPDATE {table} SET name = COALESCE(?1, name), active = (?1 IS NOT NULL)
                      WHERE id = ?2 AND provider = ?3 AND active = 1 {condition}"
            ),
            params![name, id, LOCAL_PROVIDER],
        )?;
        Ok(changed == 1)
    }

    pub fn create_local_task(
        &mut self,
        provider: &str,
        project: ProjectId,
        name: &str,
    ) -> Result<TaskId> {
        let changed = self.conn.execute(
            "INSERT INTO tasks (provider, remote_id, project_id, name, mine, active)
             SELECT ?1, NULL, id, ?3, 1, 1 FROM projects
             WHERE id = ?2 AND provider = ?1 AND active = 1 AND ?3 != ''",
            params![provider, project.0, name.trim()],
        )?;
        if changed != 1 {
            return Err(Error::QueryReturnedNoRows);
        }
        Ok(TaskId(self.conn.last_insert_rowid() as u32))
    }

    pub fn pending_tasks(&self, provider: &str) -> Result<Vec<PendingTask>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT t.id, p.remote_id, t.name FROM tasks t JOIN projects p ON p.id = t.project_id
             WHERE t.provider = ?1 AND t.provider != 'local'
               AND t.remote_id IS NULL AND t.active = 1 AND t.create_error IS NULL
             ORDER BY t.id",
        )?;
        let rows = stmt.query_map([provider], |r| {
            Ok(PendingTask {
                task_id: TaskId(r.get(0)?),
                project_remote_id: r.get(1)?,
                name: r.get(2)?,
            })
        })?;
        rows.collect()
    }

    /// Records the provider id of a task created locally. If a sync already
    /// brought the same remote task in as a separate row, that duplicate is
    /// merged into the local row (whose id the timer may be using).
    pub fn resolve_task(&mut self, task: TaskId, remote: &RemoteTask) -> Result<()> {
        let tx = self.conn.transaction()?;
        let provider: String =
            tx.query_row("SELECT provider FROM tasks WHERE id = ?1", [task.0], |r| r.get(0))?;
        let dup: Option<u32> = tx
            .query_row(
                "SELECT id FROM tasks WHERE provider = ?1 AND remote_id = ?2 AND id != ?3",
                params![provider, remote.id, task.0],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(dup) = dup {
            tx.execute(
                "UPDATE sessions SET task_id = ?1 WHERE task_id = ?2",
                params![task.0, dup],
            )?;
            tx.execute(
                "UPDATE active_timer SET task_id = ?1 WHERE task_id = ?2",
                params![task.0, dup],
            )?;
            tx.execute("DELETE FROM tasks WHERE id = ?1", [dup])?;
        }
        tx.execute(
            "UPDATE tasks SET remote_id = ?2, name = ?3, create_error = NULL WHERE id = ?1",
            params![task.0, remote.id, remote.name],
        )?;
        tx.commit()
    }

    /// The provider refused to create the task; it stays local so recorded
    /// time is not lost, and is no longer retried automatically.
    pub fn task_create_failed(&mut self, task: TaskId, error: &str) -> Result<()> {
        self.conn
            .execute("UPDATE tasks SET create_error = ?2 WHERE id = ?1", params![task.0, error])?;
        Ok(())
    }

    // ---- Settings -----------------------------------------------------------------------

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0))
            .optional()
    }

    pub fn set_setting(&mut self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
}

fn project_row(tx: &Transaction<'_>, provider: &str, remote_id: &str) -> Result<Option<u32>> {
    tx.prepare_cached("SELECT id FROM projects WHERE provider = ?1 AND remote_id = ?2")?
        .query_row(params![provider, remote_id], |r| r.get(0))
        .optional()
}

/// Inserts or refreshes tasks. Tasks whose project is unknown (e.g. archived)
/// are skipped.
fn upsert_tasks(tx: &Transaction<'_>, provider: &str, tasks: &[RemoteTask]) -> Result<()> {
    let mut stmt = tx.prepare_cached(
        "INSERT INTO tasks (provider, remote_id, project_id, name, mine, active, billable)
         VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)
         ON CONFLICT (provider, remote_id) DO UPDATE
         SET project_id = excluded.project_id, name = excluded.name, mine = excluded.mine,
             active = 1, billable = COALESCE(excluded.billable, billable)",
    )?;
    for t in tasks {
        if let Some(project) = project_row(tx, provider, &t.project_id)? {
            stmt.execute(params![provider, t.id, project, t.name, t.mine, t.billable])?;
        }
    }
    Ok(())
}

fn insert_session(
    tx: &Transaction<'_>,
    s: &Session,
    label: Option<TaskLabel<'_>>,
    new: NewSessions<'_>,
) -> Result<i64> {
    let local: Option<(String, String)> = tx
        .query_row(
            "SELECT t.name, p.name FROM tasks t JOIN projects p ON p.id = t.project_id
         WHERE t.id = ?1 AND t.provider = ?2",
            params![s.task_id.0, LOCAL_PROVIDER],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let fallback = format!("Unknown task {}", s.task_id);
    let (label, provider) = match &local {
        Some((name, project)) => (TaskLabel { name, project, client: "" }, LOCAL_PROVIDER),
        None => {
            (label.unwrap_or(TaskLabel { name: &fallback, project: "", client: "" }), new.provider)
        }
    };
    // Zero billable time is never auto-submitted: it would be rejected, and it
    // usually means the user wants to look at it.
    let status = if provider != LOCAL_PROVIDER && new.auto_submit && s.rounded_ms > 0 {
        "queued"
    } else {
        "draft"
    };
    let submit_start = (provider != LOCAL_PROVIDER && new.align_ms > 0)
        .then(|| quarter_core::align_start(s.started_at, new.align_ms, new.utc_offset_ms));
    tx.prepare_cached(
        "INSERT INTO sessions (task_id, task_name, project, client, started_at, ended_at,
                               actual_ms, rounded_ms, end_reason, provider, status, submit_start)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )?
    .execute(params![
        s.task_id.0,
        label.name,
        label.project,
        label.client,
        s.started_at,
        s.ended_at,
        s.actual_ms,
        s.rounded_ms,
        s.end_reason.as_str(),
        provider,
        status,
        submit_start,
    ])?;
    Ok(tx.last_insert_rowid())
}

fn write_state(tx: &Transaction<'_>, state: &TimerState) -> Result<()> {
    let (task, kind, since) = match *state {
        TimerState::Idle => {
            tx.execute("DELETE FROM active_timer WHERE id = 1", [])?;
            return Ok(());
        }
        TimerState::Running(a) => (a.task_id, "running", a.started_at),
        TimerState::Suspended { task_id, since } => (task_id, "suspended", since),
    };
    tx.execute(
        "INSERT INTO active_timer (id, task_id, state, since) VALUES (1, ?1, ?2, ?3)
         ON CONFLICT (id) DO UPDATE SET task_id = excluded.task_id, state = excluded.state,
                                        since = excluded.since",
        params![task.0, kind, since],
    )?;
    Ok(())
}

mod context;
pub use context::{AssociationRow, ExclusionKind, LinkChange};

#[cfg(test)]
mod tests;
