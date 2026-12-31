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
//! A sync that drops a task or project only hides it, and not while the timer
//! (running or suspended) is on it.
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
//! The provider is also read back (`remote.rs`). What changed there is merged
//! into the entry, which stays or becomes `sent` once it matches:
//!
//! ```text
//! sent ──deleted there──▶ discarded
//! edited, resync, update_failed, marked_delete, delete, delete_failed
//!     ──changed both ways──▶ conflict ──resolved, or no longer one──▶ …
//! ```
//!
//! A `conflict` waits for the user: it is not edited, sent or discarded. An
//! entry logged at the provider is added as `sent`.
//!
//! A deletion that a time edit led to waits for its current results to be
//! confirmed (`sent`) or deliberately discarded. Old replaced entries do not
//! hold their replacements. Submitted deletions of current results go first,
//! so discarding the whole edit can finish without a cycle. The outbox, badge
//! and Waiting explanation share this rule in `remote.rs`.
//!
//! Where an entry may not come to hold that time after all, the deletions of
//! its chain not gone out are staged again (`marked_delete`): when its change
//! is taken back ([`Store::revert`], or an edit back to what was sent), a
//! conflict over its time or deletion is resolved with the provider's version,
//! or another edit replaces it after an undo.
//!
//! A row left in `sending` (crash, timeout, 5xx) is never re-sent blindly: the
//! submitter first asks the provider whether the entry already exists.
//! Only the account it was sent to can say so: that is recorded before the
//! first request ([`Store::set_log_account`]), and from another one the row
//! waits.
//! `(provider, remote_id)` is unique. Once a row has a `remote_id` it never
//! goes back to `queued`: an edit of a sent entry updates the existing remote
//! entry (`resync`) and a discard deletes it (`delete`). Both are idempotent
//! (deleting an entry that is already gone succeeds), so neither needs
//! reconciliation. Only a completed deletion clears the remote id; a restored
//! entry is then a draft again and would be logged as a new entry.
//!
//! `sent_ms`, `sent_note` and the other `sent_*` columns record what the
//! provider has (the values of the last successful log or update, or read back
//! since). A sent entry whose local values match them
//! is `sent`, otherwise `resync`; [`Store::revert`] puts them back. While
//! `sent_unsure` is set (an update may or may not have landed) nothing counts
//! as matching, and reverting sends the values again. Only a read, an absorb
//! or a successful request settles it; a rejection does not.
//!
//! Reverting is refused where only undoing loses no time (an edit merged in
//! time that was never sent), and what a revert takes back of an edit is not
//! redone after that edit is undone.
//!
//! Times set by hand change what is submitted (`submit_start` and
//! `billable_ms`) and set `placed`; `started_at`, `ended_at`, `actual_ms` and
//! `rounded_ms` stay as recorded. An entry added by hand has no recording:
//! its end reason is `manual`, and those columns, which may not be empty,
//! repeat the submitted time ([`SessionRecord::manual`]).

use std::path::Path;

use quarter_core::timesync::Values;
use quarter_core::{
    ActiveTimer, Catalog, ClosedSession, EndReason, Millis, Project, ProjectId, RemoteProject,
    RemoteTask, Session, Span, Task, TaskId, TimeEntry, TimerChange, TimerState,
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

const SCHEMA_VERSION: i32 = 15;
/// v15: reading entries back from the provider. The bump makes older builds
/// refuse the database: they would read `conflict` as a draft and log the time
/// again. Its columns are in [`ADDED`].
const MIGRATE_V15: &str = "
CREATE TABLE IF NOT EXISTS time_conflicts (
    session_id INTEGER PRIMARY KEY REFERENCES sessions (id) ON DELETE CASCADE,
    was        TEXT    NOT NULL,   -- status before
    fields     TEXT    NOT NULL,   -- 'task time note billable'; '' if one side deleted it
    gone       INTEGER NOT NULL,   -- deleted at the provider; the rest is then NULL
    task_id    INTEGER, start INTEGER, ms INTEGER, note TEXT, billable INTEGER
);
";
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
/// on the task (NULL = unknown), for a local task the last choice made; `sessions.billable` the choice made in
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

/// Start and end were set by hand: the submitted time counts wherever times
/// are compared, and is never rounded, aligned or consolidated again. Added
/// without a new schema version, because older builds can ignore it: they
/// submit the same times. Such entries always store `billable_ms`, without
/// which 0.6.0 would consolidate them.
const ADD_PLACED: &str = "ALTER TABLE sessions ADD COLUMN placed INTEGER NOT NULL DEFAULT 0;";

/// An update may or may not have reached the provider, so what it has is
/// unknown until an update succeeds or a read settles it.
const ADD_SENT_UNSURE: &str =
    "ALTER TABLE sessions ADD COLUMN sent_unsure INTEGER NOT NULL DEFAULT 0;";

/// `placed` as last sent (NULL = not recorded).
const ADD_SENT_PLACED: &str = "
ALTER TABLE sessions ADD COLUMN sent_placed INTEGER;
UPDATE sessions SET sent_placed = placed WHERE status = 'sent';
";

/// The provider's task id last sent (NULL = the session's own).
const ADD_SENT_TASK: &str = "ALTER TABLE sessions ADD COLUMN sent_task TEXT;";

/// The account it was sent to (NULL = not known).
const ADD_SENT_ACCOUNT: &str = "ALTER TABLE sessions ADD COLUMN sent_account TEXT;";

/// When it last took something from the provider or came into conflict.
const ADD_PULLED_AT: &str = "ALTER TABLE sessions ADD COLUMN pulled_at INTEGER;";

/// A canceled deletion may already have landed, independently of any update.
/// Older staged rows used their error as this marker; preserve that on upgrade.
const ADD_DELETE_UNSURE: &str = "
ALTER TABLE sessions ADD COLUMN delete_unsure INTEGER NOT NULL DEFAULT 0;
UPDATE sessions SET delete_unsure = 1
WHERE status IN ('marked_delete', 'delete', 'deleting', 'delete_failed') AND error IS NOT NULL;
";

/// Columns added when missing, in order.
const ADDED: [(&str, &str); 7] = [
    ("placed", ADD_PLACED),
    ("sent_unsure", ADD_SENT_UNSURE),
    ("delete_unsure", ADD_DELETE_UNSURE),
    ("sent_placed", ADD_SENT_PLACED),
    ("sent_task", ADD_SENT_TASK),
    ("sent_account", ADD_SENT_ACCOUNT),
    ("pulled_at", ADD_PULLED_AT),
];

/// When a session (the row in scope) is submitted as having started.
const START: &str = "COALESCE(submit_start, started_at)";

/// When a session (the row in scope) starts wherever entries are listed: see
/// [`SessionRecord::span`].
const LISTED_START: &str =
    "CASE WHEN placed THEN COALESCE(submit_start, started_at) ELSE started_at END";

/// Whether a session (the `sessions` row in scope) is billable: the choice
/// made in review, else its task's default, else billable.
const BILLABLE: &str = "COALESCE(sessions.billable,
    (SELECT t.billable FROM tasks t WHERE t.id = sessions.task_id), 1)";

/// A sent session's values match what the provider has. `start`, `ms`, `note`
/// and `billable` are the SQL for the values to compare (current or new). An
/// unknown `sent_start` is the current one: [`update_entry`] records it before
/// changing that.
fn in_sync(start: &str, ms: &str, note: &str, billable: &str) -> String {
    format!("(NOT sent_unsure AND {})", as_sent(start, ms, note, billable))
}

/// [`in_sync`] with the values last sent, whether or not they are certain.
fn as_sent(start: &str, ms: &str, note: &str, billable: &str) -> String {
    format!(
        "(sent_ms IS NOT NULL
          AND (sent_ms + 30000) / 60000 = ({ms} + 30000) / 60000
          AND sent_note = {note}
          AND COALESCE(sent_billable, 1) = {billable}
          AND (sent_task IS NULL
               OR sent_task IS (SELECT t.remote_id FROM tasks t WHERE t.id = sessions.task_id))
          AND COALESCE(sent_start, {START}) = {start})"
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
    /// Changed here and at the provider in ways that can't be combined; waits
    /// for the user ([`Store::resolve_conflict`]).
    Conflict,
}

impl SubmitStatus {
    pub const ALL: [SubmitStatus; 16] = [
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
        SubmitStatus::Conflict,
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
            SubmitStatus::Conflict => "conflict",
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
            "conflict" => SubmitStatus::Conflict,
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

    /// A request for it is unanswered.
    pub fn in_flight(self) -> bool {
        matches!(self, SubmitStatus::Sending | SubmitStatus::Updating | SubmitStatus::Deleting)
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
                | SubmitStatus::Conflict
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
    /// Start and end were set by hand.
    pub placed: bool,
    /// Created by a time edit (split, merged, moved, …).
    pub from_edit: bool,
    /// What the provider has, for a session that exists there (unknown for
    /// sessions that had a pending change when this was first recorded).
    pub remote_values: Option<RemoteValues>,
    /// Set for a deletion that is not sent yet: see [`Held`].
    pub held: Option<Held>,
}

/// Why [`Store::next_submission`] holds a deletion back: its time edit has an
/// entry the provider doesn't have yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    /// One is in conflict.
    Conflict,
    /// One has to be submitted or fixed by the user.
    Stuck,
    /// They are on their way.
    Unsent,
}

impl SessionRecord {
    /// Added by hand: there is no recording, and `started_at`, `ended_at` and
    /// `actual_ms` only repeat the submitted time.
    pub fn manual(&self) -> bool {
        self.end_reason == Some(EndReason::Manual)
    }

    /// The submitted time.
    pub fn submitted(&self) -> Span {
        Span::new(self.submit_start, self.billable_ms)
    }

    /// The time that counts next to other entries: the submitted one if it
    /// was set by hand, else the recorded one.
    pub fn span(&self) -> Span {
        if self.placed && self.billable_ms > 0 {
            self.submitted()
        } else {
            Span::new(if self.placed { self.submit_start } else { self.started_at }, self.actual_ms)
        }
    }
}

/// The values a sent session has at the provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteValues {
    pub billable_ms: Millis,
    pub note: String,
    /// Submitted start; unknown for entries recorded before schema v9.
    pub started_at: Option<Millis>,
}

/// New values for an entry; see [`Store::edit_entries`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryEdit {
    pub id: i64,
    /// Submitted start. `Some` if the start or the duration was set by hand:
    /// both are then taken literally from here on.
    pub start: Option<Millis>,
    pub billable_ms: Millis,
    pub note: String,
    /// `None` keeps following the task's default.
    pub billable: Option<bool>,
}

/// An entry the user adds; see [`Store::add_entry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualEntry {
    pub task_id: TaskId,
    pub span: Span,
    pub note: String,
    pub billable: Option<bool>,
}

/// Outcome of [`Store::undo_last_edit`] and [`Store::redo_last_edit`], with
/// the edit's summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Undo {
    Nothing,
    Undone(String),
    Redone(String),
    /// A request for one of its entries is in flight, or may have landed;
    /// nothing was changed. Works once the outcome is known.
    Blocked(String),
    /// Its entries took something from the provider since, or are in conflict:
    /// that would be overwritten. Nothing was changed.
    Changed(String),
}

/// Outcome of [`Store::consolidate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Consolidation {
    /// The entries don't belong together; nothing was changed.
    None,
    /// They do, but a request for one of them is in flight. Works once the
    /// outcome is known.
    Blocked,
    Done {
        /// The new session, staged like any edit.
        session: i64,
        /// The sessions it replaced, older first.
        replaced: [i64; 2],
        /// The newer one had been submitted, so the result should be too.
        submit: bool,
    },
}

/// Setting that lists the undone edits that can be redone, the next one last:
/// `id:released`, separated by spaces.
const REDO: &str = "time_edits.redo";

/// What the provider has for a session, as recorded: length, note, start,
/// billable, when.
type SentValues = (Option<Millis>, Option<String>, Option<Millis>, Option<bool>, Option<Millis>);

/// A session on one side of a time edit: replaced by it or created by it.
struct EditRow {
    id: i64,
    task: u32,
    provider: String,
    status: String,
    prev_status: Option<String>,
    remote: Option<String>,
    prev_remote: Option<String>,
    sent: SentValues,
    billable_ms: Millis,
    delete_unsure: bool,
}

impl EditRow {
    /// Not in use: replaced, undone or gone at the provider (or about to be).
    fn hidden(&self) -> bool {
        matches!(
            self.status.as_str(),
            "superseded" | "discarded" | "marked_delete" | "delete" | "delete_failed"
        )
    }

    /// Its last request is unanswered or, for a deletion, may have landed, also
    /// one only staged since. (An update that may have landed doesn't count:
    /// the check before sending overwrites it or raises a conflict.)
    fn uncertain(&self) -> bool {
        matches!(self.status.as_str(), "sending" | "updating" | "deleting") || self.delete_unsure
    }
}

/// `side` is the column that ties sessions to the edit.
fn edit_rows(tx: &Transaction<'_>, side: &str, edit: i64) -> Result<Vec<EditRow>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT id, task_id, provider, status, prev_status, remote_id, prev_remote_id,
                sent_ms, sent_note, sent_start, sent_billable, sent_at,
                COALESCE(billable_ms, rounded_ms), delete_unsure
         FROM sessions WHERE {side} = ?1 ORDER BY started_at, id"
    ))?;
    stmt.query_map([edit], |r| {
        Ok(EditRow {
            id: r.get(0)?,
            task: r.get(1)?,
            provider: r.get(2)?,
            status: r.get(3)?,
            prev_status: r.get(4)?,
            remote: r.get(5)?,
            prev_remote: r.get(6)?,
            sent: (r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?),
            billable_ms: r.get(12)?,
            delete_unsure: r.get(13)?,
        })
    })?
    .collect()
}

/// Whether an entry on either side of the edit is in conflict, or took
/// something from the provider at `since` or later.
fn changed_there(tx: &Transaction<'_>, edit: i64, since: Millis) -> Result<bool> {
    tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM sessions
                        WHERE (superseded_by = ?1 OR edit_id = ?1)
                          AND (status = 'conflict' OR pulled_at >= ?2))",
        params![edit, since],
        |r| r.get(0),
    )
}

/// Statuses of a session that exists at the provider and is kept there.
fn kept_remotely(status: &str) -> bool {
    matches!(status, "sent" | "edited" | "resync" | "updating" | "update_failed")
}

/// Whether any of an applied edit was submitted, so that undoing it takes
/// requests too.
fn edit_submitted(before: &[EditRow], after: &[EditRow]) -> bool {
    after.iter().any(|a| {
        matches!(a.status.as_str(), "resync" | "update_failed" | "delete" | "delete_failed")
            // Its entry is not one it took over, or no longer as it was then.
            || (a.remote.is_some()
                && !before.iter().any(|b| b.prev_remote == a.remote && b.sent == a.sent))
    }) || before.iter().any(|b| {
        matches!(b.status.as_str(), "delete" | "delete_failed")
            // Its entry was deleted, here or after it was handed over.
            || (b.remote.is_none()
                && b.prev_status.as_deref().is_some_and(kept_remotely)
                && !after.iter().any(|a| a.remote.is_some() && a.remote == b.prev_remote))
    })
}

/// Swaps the two sides of an edit: hides `from` and brings `to` back.
///
/// Remote entries follow: each goes back to the session it was taken from,
/// else to one of the same task, and is updated. One that nobody takes is
/// deleted, through the session that has it. A session that had an entry (or,
/// with `release`, that stands in for submitted ones) and gets none is logged
/// anew. So each remote entry belongs to exactly one session throughout.
///
/// With `release` the changes are submitted, otherwise only staged.
fn swap_edit(tx: &Transaction<'_>, from: &[EditRow], to: &[EditRow], release: bool) -> Result<()> {
    // Which entry of `from` each session of `to` takes.
    let mut takes: Vec<Option<usize>> = vec![None; to.len()];
    for (t, take) in to.iter().zip(&mut takes) {
        if t.remote.is_none() && t.prev_remote.is_some() {
            *take = from.iter().position(|f| f.remote == t.prev_remote);
        }
    }
    for (i, f) in from.iter().enumerate() {
        if f.remote.is_none() || takes.contains(&Some(i)) {
            continue;
        }
        let heir = to.iter().zip(&takes).position(|(t, take)| {
            take.is_none()
                && t.hidden()
                && t.remote.is_none()
                && t.prev_status.as_deref() != Some("discarded")
                && (t.task, &t.provider) == (f.task, &f.provider)
                && t.billable_ms >= 30_000
        });
        if let Some(t) = heir {
            takes[t] = Some(i);
        }
    }

    for (i, f) in from.iter().enumerate() {
        let handed = takes.contains(&Some(i));
        let status = match (&f.remote, handed, release) {
            (None, ..) | (_, true, _) => "superseded",
            (_, _, true) => "delete",
            (_, _, false) => "marked_delete",
        };
        tx.execute(
            "UPDATE sessions
             SET prev_status = status, status = ?2, next_attempt_at = NULL,
                 error = CASE WHEN ?2 = 'superseded' THEN error END,
                 prev_remote_id = CASE WHEN ?3 THEN remote_id END,
                 remote_id = CASE WHEN ?3 THEN NULL ELSE remote_id END
             WHERE id = ?1",
            params![f.id, status, handed],
        )?;
    }

    for (t, take) in to.iter().zip(&takes) {
        if !t.hidden() {
            continue; // the user brought it back already
        }
        let holder = take.map(|i| &from[i]);
        if let Some(f) = holder {
            tx.execute(
                "UPDATE sessions SET (remote_id, sent_at, sent_ms, sent_note, sent_start,
                                      sent_billable, sent_placed, sent_unsure, sent_task,
                                      sent_account) =
                     (SELECT prev_remote_id, sent_at, sent_ms, sent_note, sent_start,
                             sent_billable, sent_placed, sent_unsure, sent_task, sent_account
                      FROM sessions WHERE id = ?2)
                 WHERE id = ?1",
                params![t.id, f.id],
            )?;
        }
        let linked = holder.is_some() || t.remote.is_some();
        // The recorded remote values are certain only without a pending change.
        let certain = holder.is_some_and(|f| f.status == "sent");
        let prev = t.prev_status.as_deref().unwrap_or("draft");
        let status = match prev {
            // Was discarded by the user before it was hidden.
            "discarded" | "marked_delete" | "delete" | "delete_failed" => match (linked, release) {
                (false, _) => "discarded",
                (true, true) => "delete",
                (true, false) => "marked_delete",
            },
            _ if linked && release => "resync",
            "edited" | "resync" | "update_failed" if linked => prev,
            _ if linked => "edited",
            _ if release && t.provider != LOCAL_PROVIDER && t.billable_ms >= 30_000 => "queued",
            "draft" | "queued" | "failed" => prev,
            _ => "draft",
        };
        tx.execute(
            &format!(
                "UPDATE sessions
                 SET status = CASE
                         WHEN ?2 = 'resync' AND ?3 AND {in_sync} THEN 'sent'
                         WHEN ?2 = 'edited' AND NOT ?4
                              AND ({in_sync} OR (sent_ms IS NULL AND prev_status = 'sent'))
                             THEN 'sent'
                         ELSE ?2 END,
                     error = CASE WHEN ?4 THEN NULL ELSE error END,
                     next_attempt_at = NULL, prev_status = NULL, prev_remote_id = NULL
                 WHERE id = ?1",
                in_sync = in_sync(START, "COALESCE(billable_ms, rounded_ms)", "note", BILLABLE)
            ),
            params![t.id, status, certain, release],
        )?;
        if !linked {
            tx.execute(
                "UPDATE sessions SET sent_at = NULL, sent_ms = NULL, sent_note = NULL,
                                     sent_start = NULL, sent_billable = NULL,
                                     sent_placed = NULL, sent_unsure = 0,
                                     sent_task = NULL, sent_account = NULL
                 WHERE id = ?1",
                [t.id],
            )?;
        }
    }
    Ok(())
}

/// Two descriptions as one, without repeating the same text.
fn join_notes(a: &str, b: &str) -> String {
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() || a.to_lowercase() == b.to_lowercase() {
        b.into()
    } else if b.is_empty() {
        a.into()
    } else {
        format!("{a}; {b}")
    }
}

/// Edits whose entries gave up what they made of them (see [`forget_redo`]):
/// undone, they can't be redone.
const REVERTED: &str = "time_edits.reverted";

/// The `sessions` row in scope was not sent since the edit that made it, so
/// its record of what the provider has is still that of the entry it was
/// taken from.
const SENT_AS_ITSELF: &str = "edit_id IS NULL
    OR (sent_at > (SELECT created_at FROM time_edits WHERE id = sessions.edit_id)
        AND NOT EXISTS (SELECT 1 FROM sessions o
                        WHERE o.prev_remote_id = sessions.remote_id
                          AND o.provider = sessions.provider
                          AND o.sent_at = sessions.sent_at))";

/// The `sessions` row in scope was made by a time edit and was not sent since:
/// going back to what the provider has gives up what the edit made of it.
fn inherited() -> String {
    format!("edit_id IS NOT NULL AND COALESCE(NOT ({SENT_AS_ITSELF}), 1)")
}

/// Whether going back to what the provider has for session `id` would drop
/// time that was never sent: the edit that made it, or one before that,
/// replaced an entry that only ever was here. Only undoing brings that back.
fn drops_unsent_time(conn: &Connection, id: i64) -> Result<bool> {
    let inherited = inherited();
    let recoverable = conn
        .prepare(
            "SELECT 1 FROM sessions s JOIN time_edits e ON e.id = s.superseded_by
         WHERE s.id = ?1 AND e.undone_at IS NOT NULL
           AND COALESCE(s.billable_ms, s.rounded_ms) > s.sent_ms",
        )?
        .exists([id])?
        && !redo_stack(conn)?.is_empty();
    if recoverable {
        return Ok(true);
    }
    conn.query_row(
        &format!(
            "WITH RECURSIVE held(edit) AS (
                 SELECT edit_id FROM sessions WHERE id = ?1 AND {inherited}
                 UNION
                 SELECT sessions.edit_id FROM held, sessions
                 WHERE sessions.superseded_by = held.edit AND {inherited}
             )
             SELECT EXISTS (
                 SELECT 1 FROM held, sessions old
                 WHERE old.superseded_by = held.edit AND old.status = 'superseded'
                   AND old.remote_id IS NULL AND (old.prev_remote_id IS NULL
                       OR NOT EXISTS (SELECT 1 FROM sessions holder WHERE holder.remote_id = old.prev_remote_id))
                   AND COALESCE(old.billable_ms, old.rounded_ms) >= 30000)"
        ),
        [id],
        |r| r.get(0),
    )
}

/// Session `id` has a change the provider doesn't have yet.
fn pending_change(conn: &Connection, id: i64) -> Result<bool> {
    conn.prepare_cached(
        "SELECT 1 FROM sessions
         WHERE id = ?1 AND status IN ('edited', 'resync', 'update_failed', 'marked_delete', 'delete', 'delete_failed')",
    )?
    .exists([id])
}

/// The pending change of session `id` was dropped: deletions waiting for it
/// are staged again, and what would now be wrong to redo is not.
fn change_dropped(tx: &Transaction<'_>, id: i64) -> Result<()> {
    remote::stage_deletions(tx, id)?;
    forget_redo(tx, id)
}

/// [`change_dropped`] if an edit by hand brought session `id` back to what was
/// sent: that is reverting it. `pending`: [`pending_change`] before the edit.
fn stage_if_taken_back(tx: &Transaction<'_>, id: i64, pending: bool) -> Result<()> {
    let back = format!(
        "SELECT 1 FROM sessions
         WHERE id = ?1 AND status IN ('sent', 'edited', 'resync') AND {}",
        as_sent(START, "COALESCE(billable_ms, rounded_ms)", "note", BILLABLE)
    );
    if pending && tx.prepare(&back)?.exists([id])? {
        change_dropped(tx, id)?;
    }
    Ok(())
}

/// Keeps redo from applying an edit with values that were reverted: it would
/// delete what the entry no longer holds. An undone edit that had replaced
/// session `id` can't be redone at once; the one that made it, once undone,
/// can't either. Edits made after one that can't be redone go with it.
fn forget_redo(tx: &Transaction<'_>, id: i64) -> Result<()> {
    let inherited = inherited();
    let (made, replaced, inherited): (Option<i64>, Option<i64>, bool) = tx.query_row(
        &format!(
            "SELECT edit_id, superseded_by, COALESCE({inherited}, 0)
             FROM sessions WHERE id = ?1"
        ),
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if redo_stack(tx)?.iter().any(|(edit, _)| Some(*edit) == replaced) {
        forget_undone_edits(tx)?;
    }
    if let Some(edit) = made.filter(|_| inherited) {
        let mut edits = reverted_edits(tx)?;
        if !edits.contains(&edit) {
            edits.push(edit);
            let value: Vec<String> = edits.iter().map(i64::to_string).collect();
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![REVERTED, value.join(" ")],
            )?;
        }
    }
    Ok(())
}

fn reverted_edits(tx: &Transaction<'_>) -> Result<Vec<i64>> {
    let value: Option<String> = tx
        .query_row("SELECT value FROM settings WHERE key = ?1", [REVERTED], |r| r.get(0))
        .optional()?;
    Ok(value.unwrap_or_default().split_whitespace().filter_map(|id| id.parse().ok()).collect())
}

fn redo_stack(tx: &Connection) -> Result<Vec<(i64, bool)>> {
    let value: Option<String> = tx
        .query_row("SELECT value FROM settings WHERE key = ?1", [REDO], |r| r.get(0))
        .optional()?;
    let entry = |s: &str| {
        let (id, released) = s.split_once(':')?;
        Some((id.parse().ok()?, released == "1"))
    };
    Ok(value.unwrap_or_default().split_whitespace().filter_map(entry).collect())
}

fn set_redo_stack(tx: &Transaction<'_>, stack: &[(i64, bool)]) -> Result<()> {
    let value: Vec<String> =
        stack.iter().map(|(id, released)| format!("{id}:{}", u8::from(*released))).collect();
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![REDO, value.join(" ")],
    )?;
    Ok(())
}

/// A new edit was made: the undone ones can't be redone any more. Sessions
/// they created are dropped, except ones whose remote entry is still to be
/// deleted.
fn forget_undone_edits(tx: &Transaction<'_>) -> Result<()> {
    for (edit, _) in redo_stack(tx)? {
        tx.execute(
            "DELETE FROM sessions
             WHERE edit_id = ?1 AND status = 'superseded' AND remote_id IS NULL",
            [edit],
        )?;
        // The link stays while something the edit made is left to delete: that
        // waits for what undoing it sends ([`remote::waits`]).
        tx.execute(
            "UPDATE sessions SET superseded_by = NULL
             WHERE superseded_by = ?1
               AND NOT EXISTS (SELECT 1 FROM sessions WHERE edit_id = ?1)",
            [edit],
        )?;
    }
    set_redo_stack(tx, &[])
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
    /// What was last sent; `None`: not recorded.
    pub base: Option<Values>,
    /// `entry`, to compare with that and with what the provider has.
    pub ours: Values,
    /// An update may have landed since `base`.
    pub unsure: bool,
    /// The account it was sent to; `None`: not recorded.
    pub account: Option<String>,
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
        if version < 15 {
            tx.execute_batch(MIGRATE_V15)?;
        }
        for (column, add) in ADDED {
            let find = "SELECT 1 FROM pragma_table_info('sessions') WHERE name = ?1";
            if !tx.prepare(find)?.exists([column])? {
                tx.execute_batch(add)?;
            }
        }
        // Entries whose time was set, found by the day they are on.
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS sessions_placed ON sessions (submit_start) WHERE placed;",
        )?;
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
                       AND billable IS NULL AND edit_id IS NULL AND NOT placed",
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
            &format!("WHERE status != 'superseded' ORDER BY {LISTED_START} DESC, id DESC LIMIT ?1"),
            [limit as i64],
        )
    }

    /// Sessions that started in `[start, end)` ([`SessionRecord::span`]),
    /// newest first. Discarded sessions are included, as in
    /// [`Store::recent_sessions`].
    pub fn sessions_between(&self, start: Millis, end: Millis) -> Result<Vec<SessionRecord>> {
        // Entries stay near their recorded start, unless their time was set
        // (by hand or at the provider), where the index on that one finds them.
        self.query_sessions(
            &format!(
                "WHERE status != 'superseded'
                   AND (started_at >= ?1 - 172800000 AND started_at < ?2 + 172800000
                        OR placed AND submit_start >= ?1 AND submit_start < ?2)
                   AND {LISTED_START} >= ?1 AND {LISTED_START} < ?2
                 ORDER BY {LISTED_START} DESC, id DESC"
            ),
            [start, end],
        )
    }

    /// Live sessions whose time ([`SessionRecord::span`]) overlaps
    /// `[start, end)`, however long before it they began.
    pub fn sessions_overlapping(&self, start: Millis, end: Millis) -> Result<Vec<SessionRecord>> {
        let mut found = self.query_sessions(
            "WHERE status != 'superseded'
               AND (started_at < ?2 AND ended_at > ?1 OR placed AND submit_start < ?2)",
            [start, end],
        )?;
        found.retain(|s| {
            let span = s.span();
            !s.status.gone() && span.start < end && span.end() > start
        });
        Ok(found)
    }

    /// Sessions whose submitted time falls in `[start, end)`, also partly,
    /// oldest first: what a day looks like at the provider. Discarded ones
    /// are included.
    pub fn sessions_on(&self, start: Millis, end: Millis) -> Result<Vec<SessionRecord>> {
        self.query_sessions(
            &format!(
                "WHERE status != 'superseded'
                   AND (started_at >= ?1 - 259200000 AND started_at < ?2 + 172800000
                        OR placed AND submit_start >= ?1 - 259200000 AND submit_start < ?2)
                   AND {START} < ?2
                   AND ({START} >= ?1 OR {START} + COALESCE(billable_ms, rounded_ms) > ?1)
                 ORDER BY {START}, id"
            ),
            [start, end],
        )
    }

    pub fn session(&self, id: i64) -> Result<Option<SessionRecord>> {
        Ok(self.query_sessions("WHERE id = ?1 AND status != 'superseded'", [id])?.pop())
    }

    fn query_sessions(
        &self,
        tail: &str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<SessionRecord>> {
        // As `next_submission` holds them; a claimed one is going out. Only
        // deletions cost a lookup.
        let held = format!(
            "CASE WHEN status != 'delete' THEN 0 WHEN {} THEN 1
                  WHEN {} THEN 2 WHEN {} THEN 3 ELSE 0 END",
            remote::waits("sessions", "other.status = 'conflict'"),
            remote::waits("sessions", remote::STUCK),
            remote::waits("sessions", remote::UNSETTLED),
        );
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT id, task_id, provider, task_name, project, client, started_at, ended_at,
                    actual_ms, rounded_ms, billable_ms, note, status, error, remote_id, end_reason,
                    COALESCE(submit_start, started_at), edit_id IS NOT NULL, sent_ms, sent_note,
                    sent_start, {BILLABLE}, placed, {held}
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
                placed: r.get(22)?,
                from_edit: r.get(17)?,
                remote_values: match (r.get::<_, Option<Millis>>(18)?, r.get(19)?) {
                    (Some(billable_ms), Some(note)) => {
                        Some(RemoteValues { billable_ms, note, started_at: r.get(20)? })
                    }
                    _ => None,
                },
                held: match r.get(23)? {
                    1 => Some(Held::Conflict),
                    2 => Some(Held::Stuck),
                    3 => Some(Held::Unsent),
                    _ => None,
                },
            })
        })?;
        rows.collect()
    }

    /// Whether there is such a task, open or not.
    pub fn task_exists(&self, task: TaskId) -> Result<bool> {
        task_exists(&self.conn, task)
    }

    /// Whether time on the task is billable unless said otherwise.
    pub fn task_billable(&self, task: TaskId) -> Result<bool> {
        let set: Option<Option<bool>> = self
            .conn
            .query_row("SELECT billable FROM tasks WHERE id = ?1", [task.0], |r| r.get(0))
            .optional()?;
        Ok(set.flatten().unwrap_or(true))
    }

    pub fn session_count(&self) -> Result<i64> {
        self.conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
    }

    // ---- Time edits ---------------------------------------------------------------

    /// Applies an approved edit in one transaction: supersedes the replaced
    /// sessions and inserts the new ones as drafts, rounded with `rounding`
    /// and aligned like freshly recorded sessions. What comes only from
    /// entries whose times were set by hand is not: it keeps the times it is
    /// given, and its recording too if they are the ones it had.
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
        let edit = apply_edit(&tx, input)?;
        if edit.is_some() {
            tx.commit()?;
        }
        Ok(edit) // `None`, dropped: rolls back
    }

    /// Moves an entry to another task and gives it `values`, as one time edit:
    /// undone and redone like one, and with the same consequences for what is
    /// at the provider (see [`Store::apply_edit`]). Unlike other time edits it
    /// keeps the recording and the submitted times, whatever the rounding is
    /// now; `values` change them as in [`Store::edit_entries`]. Without a
    /// choice in `values` the new task says whether it is billable.
    ///
    /// Returns the id of the entry that takes its place, or `None` (and changes
    /// nothing) if it can't be edited or the task is gone.
    pub fn move_entry(
        &mut self,
        to: TaskId,
        values: &EntryEdit,
        summary: &str,
        now: Millis,
        release: bool,
    ) -> Result<Option<i64>> {
        let tx = self.conn.transaction()?;
        let old = values.id;
        let known = task_exists(&tx, to)?;
        let times = tx
            .query_row("SELECT started_at, ended_at FROM sessions WHERE id = ?1", [old], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let (true, Some((started_at, ended_at))) = (known, times) else { return Ok(None) };
        let created = [quarter_core::timeedit::NewEntry {
            task_id: to,
            started_at,
            ended_at,
            note: values.note.clone(),
            billable_ms: Some(values.billable_ms),
            placed: false,
            sources: vec![old],
        }];
        let edit = apply_edit(
            &tx,
            &EditInput {
                request: "change task",
                summary,
                superseded: &[old],
                created: &created,
                provider: LOCAL_PROVIDER, // not used: the task says it
                rounding: quarter_core::RoundingPolicy::default(),
                align_ms: 0,
                utc_offset_ms: &|_| 0,
                now,
                release,
                expect_remote: None,
            },
        )?;
        let Some(edit) = edit else { return Ok(None) };
        let new: i64 =
            tx.query_row("SELECT id FROM sessions WHERE edit_id = ?1", [edit], |r| r.get(0))?;
        tx.execute(
            "UPDATE sessions
             SET (actual_ms, rounded_ms, billable_ms, submit_start, placed, end_reason) =
                     (SELECT actual_ms, rounded_ms, billable_ms, submit_start, placed, end_reason
                      FROM sessions WHERE id = ?2),
                 -- One that waited to go out still does.
                 status = CASE WHEN provider != ?3 AND ?4 > 0
                                    AND (SELECT prev_status FROM sessions WHERE id = ?2) = 'queued'
                               THEN 'queued' ELSE status END
             WHERE id = ?1",
            params![new, old, LOCAL_PROVIDER, values.billable_ms],
        )?;
        let ok = update_entry(&tx, new, values.start, values.billable_ms, &values.note, release)?
            && match values.billable {
                Some(billable) => update_billable(&tx, new, billable, release)?,
                None => true,
            };
        if !ok {
            return Ok(None); // dropped: rolls back
        }
        tx.commit()?;
        Ok(Some(new))
    }

    /// Replaces session `id` and the one just before it by one on `id`'s task,
    /// if both are in the same project and `rule` says they are billed as one
    /// ([`quarter_core::MergeRule::consolidates`]). Entries whose time was
    /// set by hand, or of which only one is billable, stay apart.
    /// An ordinary time edit: undone and redone like one.
    pub fn consolidate(
        &mut self,
        id: i64,
        rule: &quarter_core::MergeRule<'_>,
        now: Millis,
    ) -> Result<Consolidation> {
        struct Row {
            id: i64,
            task: TaskId,
            name: String,
            project: Option<i64>,
            provider: String,
            span: (Millis, Millis),
            status: SubmitStatus,
            note: String,
            by_hand: bool,
            billable: bool,
        }
        let row = |tail: &str, params: &[&dyn rusqlite::ToSql]| {
            self.conn
                .query_row(
                    &format!(
                        "SELECT id, task_id, task_name,
                                (SELECT project_id FROM tasks WHERE tasks.id = sessions.task_id),
                                provider, started_at, ended_at, status, note,
                                billable_ms IS NOT NULL OR placed, {BILLABLE}
                         FROM sessions WHERE {tail}"
                    ),
                    params,
                    |r| {
                        Ok(Row {
                            id: r.get(0)?,
                            task: TaskId(r.get(1)?),
                            name: r.get(2)?,
                            project: r.get(3)?,
                            provider: r.get(4)?,
                            span: (r.get(5)?, r.get(6)?),
                            status: SubmitStatus::parse(&r.get::<_, String>(7)?)
                                .unwrap_or(SubmitStatus::Discarded),
                            note: r.get(8)?,
                            by_hand: r.get(9)?,
                            billable: r.get(10)?,
                        })
                    },
                )
                .optional()
        };
        let Some(next) = row("id = ?1", &[&id])? else { return Ok(Consolidation::None) };
        let prev = row(
            "id != ?1 AND (started_at, id) < (?2, ?1)
               AND status NOT IN ('discarded', 'superseded', 'marked_delete', 'delete', 'deleting')
             ORDER BY started_at DESC, id DESC LIMIT 1",
            &[&id, &next.span.0],
        )?;
        let Some(prev) = prev else { return Ok(Consolidation::None) };
        let usable = |s: SubmitStatus| s.editable() || s.in_flight();
        if next.project.is_none()
            || prev.project != next.project
            || prev.by_hand
            || next.by_hand
            || prev.billable != next.billable
            || !usable(prev.status)
            || !usable(next.status)
            || !rule.consolidates(prev.span, next.span)
        {
            return Ok(Consolidation::None);
        }
        let waiting = |s: SubmitStatus| s.in_flight() || s == SubmitStatus::Resync;
        if waiting(prev.status) || waiting(next.status) {
            return Ok(Consolidation::Blocked);
        }
        let summary = if prev.task == next.task {
            format!("Consolidated 2 short entries of {}", next.name)
        } else {
            format!("Consolidated {} into {}", prev.name, next.name)
        };
        let created = [quarter_core::timeedit::NewEntry {
            task_id: next.task,
            started_at: prev.span.0,
            ended_at: next.span.1 - (next.span.0 - prev.span.1),
            note: join_notes(&prev.note, &next.note),
            billable_ms: None,
            placed: false,
            // Newer first: the result keeps its billable choice.
            sources: vec![next.id, prev.id],
        }];
        let edit = self.apply_edit(&EditInput {
            request: "consolidate",
            summary: &summary,
            superseded: &[prev.id, next.id],
            created: &created,
            provider: &next.provider,
            rounding: rule.rounding,
            align_ms: rule.align_ms,
            utc_offset_ms: rule.utc_offset_ms,
            now,
            release: false,
            expect_remote: None,
        })?;
        let Some(edit) = edit else { return Ok(Consolidation::None) };
        let session =
            self.conn
                .query_row("SELECT id FROM sessions WHERE edit_id = ?1", [edit], |r| r.get(0))?;
        Ok(Consolidation::Done {
            session,
            replaced: [prev.id, next.id],
            submit: !matches!(next.status, SubmitStatus::Draft | SubmitStatus::Failed),
        })
    }

    /// The session that stands in for `id` now: itself, or what edits merged
    /// it into. A session that was split or removed has none.
    pub fn successor(&self, id: i64) -> Result<i64> {
        let mut current = id;
        loop {
            // Both columns point at newer edits only, so this ends.
            let next: Option<i64> = self
                .conn
                .query_row(
                    "SELECT MAX(new.id) FROM sessions old
                     JOIN sessions new ON new.edit_id = old.superseded_by
                     JOIN time_edits e ON e.id = new.edit_id
                     WHERE old.id = ?1 AND old.superseded_by IS NOT NULL AND e.undone_at IS NULL
                     HAVING COUNT(*) = 1",
                    [current],
                    |r| r.get(0),
                )
                .optional()?;
            match next {
                Some(n) => current = n,
                None => return Ok(current),
            }
        }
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

    /// Undoes the most recent edit: hides the sessions it created (kept for
    /// [`Store::redo_last_edit`]) and restores the ones it replaced. If any of
    /// the edit was submitted, the reversal is submitted too (`swap_edit`);
    /// otherwise the originals return to their previous status and nothing
    /// is sent.
    pub fn undo_last_edit(&mut self, now: Millis) -> Result<Undo> {
        let Some((edit, summary)) = self.last_edit()? else {
            return Ok(Undo::Nothing);
        };
        let tx = self.conn.transaction()?;
        let made: Millis =
            tx.query_row("SELECT created_at FROM time_edits WHERE id = ?1", [edit], |r| r.get(0))?;
        if changed_there(&tx, edit, made)? {
            return Ok(Undo::Changed(summary));
        }
        let before = edit_rows(&tx, "superseded_by", edit)?;
        let after = edit_rows(&tx, "edit_id", edit)?;
        if before.iter().chain(&after).any(EditRow::uncertain) {
            return Ok(Undo::Blocked(summary));
        }
        let submitted = edit_submitted(&before, &after);
        swap_edit(&tx, &after, &before, submitted)?;
        tx.execute("UPDATE time_edits SET undone_at = ?2 WHERE id = ?1", params![edit, now])?;
        let mut stack = redo_stack(&tx)?;
        stack.push((edit, submitted));
        set_redo_stack(&tx, &stack)?;
        if reverted_edits(&tx)?.contains(&edit) {
            forget_undone_edits(&tx)?;
        }
        tx.commit()?;
        Ok(Undo::Undone(summary))
    }

    /// Applies the most recently undone edit again, unless another edit was
    /// made since. Submitted if the edit had been when it was undone,
    /// otherwise staged.
    pub fn redo_last_edit(&mut self) -> Result<Undo> {
        let tx = self.conn.transaction()?;
        let mut stack = redo_stack(&tx)?;
        let Some((edit, submitted)) = stack.pop() else {
            return Ok(Undo::Nothing);
        };
        let found: Option<(String, Millis)> = tx
            .query_row(
                "SELECT summary, undone_at FROM time_edits
                 WHERE id = ?1 AND undone_at IS NOT NULL
                   -- An older version doesn't clear the list when it edits.
                   AND NOT EXISTS (SELECT 1 FROM time_edits
                                   WHERE id > ?1 AND undone_at IS NULL)",
                [edit],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((summary, undone)) = found else {
            return Ok(Undo::Nothing);
        };
        if changed_there(&tx, edit, undone)? {
            return Ok(Undo::Changed(summary));
        }
        let before = edit_rows(&tx, "superseded_by", edit)?;
        let after = edit_rows(&tx, "edit_id", edit)?;
        if before.iter().chain(&after).any(EditRow::uncertain) {
            return Ok(Undo::Blocked(summary));
        }
        swap_edit(&tx, &before, &after, submitted)?;
        tx.execute("UPDATE time_edits SET undone_at = NULL WHERE id = ?1", [edit])?;
        set_redo_stack(&tx, &stack)?;
        tx.commit()?;
        Ok(Undo::Redone(summary))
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
        let tx = self.conn.transaction()?;
        let pending = pending_change(&tx, id)?;
        let ok = update_entry(&tx, id, None, billable_ms, note, release)?;
        stage_if_taken_back(&tx, id, pending)?;
        tx.commit()?;
        Ok(ok)
    }

    /// Saves changes to any number of entries together: [`Store::edit_session`]
    /// for each, plus its start and whether it is billable. The recording is
    /// not touched. If one of them can't be saved nothing is, and its id is
    /// returned.
    pub fn edit_entries(&mut self, edits: &[EntryEdit], release: bool) -> Result<Option<i64>> {
        let tx = self.conn.transaction()?;
        for e in edits {
            let pending = pending_change(&tx, e.id)?;
            let ok = match e.billable {
                Some(billable) => update_billable(&tx, e.id, billable, release)?,
                None => true,
            } && update_entry(&tx, e.id, e.start, e.billable_ms, &e.note, release)?;
            if !ok {
                return Ok(Some(e.id)); // dropped: rolls back
            }
            stage_if_taken_back(&tx, e.id, pending)?;
        }
        tx.commit()?;
        Ok(None)
    }

    /// Adds an entry that was not recorded, filed like a recorded one but with
    /// exactly the times given. Returns its id.
    pub fn add_entry(
        &mut self,
        entry: &ManualEntry,
        label: Option<TaskLabel<'_>>,
        new: NewSessions<'_>,
    ) -> Result<i64> {
        let Span { start, ms } = entry.span;
        let session = Session {
            task_id: entry.task_id,
            started_at: start,
            ended_at: entry.span.end(),
            actual_ms: ms,
            rounded_ms: ms,
            end_reason: EndReason::Manual,
        };
        let tx = self.conn.transaction()?;
        let id = insert_session(&tx, &session, label, NewSessions { align_ms: 0, ..new })?;
        tx.execute(
            "UPDATE sessions
             SET note = ?2, submit_start = started_at, billable_ms = rounded_ms, placed = 1
             WHERE id = ?1",
            params![id, entry.note.trim()],
        )?;
        if let Some(billable) = entry.billable {
            update_billable(&tx, id, billable, new.auto_submit)?;
        }
        tx.commit()?;
        Ok(id)
    }

    /// Logs the session as billable or not. Same status rules as
    /// [`Store::edit_session`]: a sent session is staged (`edited`), or
    /// `resync` with `release`, unless this puts it back in sync. A local task
    /// remembers the choice for its next entries.
    pub fn set_billable(&mut self, id: i64, billable: bool, release: bool) -> Result<bool> {
        let tx = self.conn.transaction()?;
        let pending = pending_change(&tx, id)?;
        let ok = update_billable(&tx, id, billable, release)?;
        stage_if_taken_back(&tx, id, pending)?;
        tx.commit()?;
        Ok(ok)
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

    /// Adds to the description of a session that is not sent, or whose change
    /// is still staged.
    pub fn add_note(&mut self, id: i64, note: &str) -> Result<bool> {
        let row: Option<(String, String)> = self
            .conn
            .query_row("SELECT note, status FROM sessions WHERE id = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let Some((old, status)) = row else { return Ok(false) };
        let joined = join_notes(&old, note);
        if status != "edited" {
            return self.set_note(id, &joined);
        }
        let n = self.conn.execute(
            "UPDATE sessions SET note = ?2 WHERE id = ?1 AND status = 'edited'",
            params![id, joined],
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
                 -- A staged deletion's error says it may have landed.
                 error = CASE WHEN status = 'marked_delete' THEN error END,
                 next_attempt_at = NULL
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
             SET delete_unsure = 0, sent_unsure = sent_unsure OR status = 'sending',
                 status = CASE WHEN status IN ('draft', 'queued', 'failed', 'sending') THEN 'discarded'
                               WHEN ?2 THEN 'delete'
                               ELSE 'marked_delete' END,
                 error = CASE WHEN status IN ('draft', 'queued', 'failed') THEN error END,
                 next_attempt_at = NULL
             WHERE id = ?1
               AND status IN ('draft', 'queued', 'failed', 'sent', 'edited', 'resync',
                              'update_failed', 'delete_failed')
                    OR id = ?1 AND status = 'sending' AND error IS NOT NULL
                       AND next_attempt_at IS NOT NULL",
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
                     WHEN status = 'discarded' AND sent_unsure AND remote_id IS NULL THEN 'sending'
                     WHEN status = 'discarded' THEN 'draft'
                     WHEN {} THEN 'sent'
                     WHEN ?2 THEN 'resync'
                     ELSE 'edited' END,
                 error = CASE WHEN status = 'discarded' THEN error END,
                 next_attempt_at = CASE WHEN status = 'discarded' THEN next_attempt_at END
             WHERE id = ?1
               AND status IN ('discarded', 'marked_delete', 'delete', 'delete_failed')",
                in_sync(START, "COALESCE(billable_ms, rounded_ms)", "note", BILLABLE)
            ),
        )
    }

    /// Whether [`Store::revert`] is refused because it would drop time that
    /// was never sent. Undoing the edit brings that back.
    pub fn revert_would_drop_time(&self, id: i64) -> Result<bool> {
        drops_unsent_time(&self.conn, id)
    }

    /// Drops a pending change to a sent session — an edit, a failed update or
    /// a deletion that has not gone out, staged or submitted — and puts back
    /// what the provider has. No request is needed, unless an update may have
    /// landed: then the values go out again (`resync`). Refused (`false`)
    /// while a request is in flight, if the provider's values are unknown, or
    /// if a time edit moved the entry (undo the edit instead). Dropping a
    /// change stages the deletions of its edit chain that haven't gone out. An entry moved
    /// by hand goes back to its submitted time, also one made by a time edit
    /// if it was sent as itself afterwards.
    ///
    /// Also refused if the entry holds time that was never sent, merged in by
    /// an edit ([`Store::revert_would_drop_time`]). What a revert takes back of
    /// an edit can't be redone once that edit is undone.
    pub fn revert(&mut self, id: i64) -> Result<bool> {
        let start = format!("COALESCE(sent_start, {START})");
        let placed = "COALESCE(sent_placed, placed)";
        let tx = self.conn.transaction()?;
        if drops_unsent_time(&tx, id)? {
            return Ok(false);
        }
        let pending = pending_change(&tx, id)?;
        let n = tx.execute(
            &format!(
                "UPDATE sessions
             SET {}, placed = {placed},
                 note = sent_note, billable = COALESCE(sent_billable, billable),
                 status = CASE WHEN sent_unsure THEN 'resync' ELSE 'sent' END,
                 error = NULL, next_attempt_at = NULL
             WHERE id = ?1 AND sent_ms IS NOT NULL AND sent_note IS NOT NULL
               AND ({start} = {START}
                    OR ((placed OR pulled_at IS NOT NULL) AND ({SENT_AS_ITSELF})))
               AND status IN ('edited', 'resync', 'update_failed', 'marked_delete', 'delete',
                              'delete_failed')",
                set_time(&start, "sent_ms", placed)
            ),
            [id],
        )?;
        if n == 1 {
            // Another task only if the provider has another one.
            tx.execute(
                "UPDATE sessions SET (task_id, task_name, project, client) =
                     (SELECT t.id, t.name, p.name, p.client
                      FROM tasks t JOIN projects p ON p.id = t.project_id
                      WHERE t.provider = sessions.provider AND t.remote_id = sessions.sent_task)
                 WHERE id = ?1
                   AND EXISTS (SELECT 1 FROM tasks t
                               WHERE t.provider = sessions.provider
                                 AND t.remote_id = sessions.sent_task AND t.id != sessions.task_id)",
                [id],
            )?;
            // The entry no longer holds what it was to take over.
            if pending {
                change_dropped(&tx, id)?;
            }
        }
        tx.commit()?;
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

    /// The next session due for submission (or an update or deletion) to
    /// `provider`: one not tried or longest due first, so those that keep
    /// backing off don't starve the rest; then by age, deletions last.
    /// Skips deletions that wait for the rest of their edit, sessions whose
    /// task has not been created remotely yet, and backed-off rows.
    pub fn next_submission(&self, provider: &str, now: Millis) -> Result<Option<Submission>> {
        let next = self
            .conn
            .query_row(
                &format!(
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
                   AND NOT {}
                 -- Time an edit moved is kept by holding its deletions back
                 -- (above), not by this order.
                 ORDER BY COALESCE(s.next_attempt_at, 0), s.status IN ('delete', 'deleting'),
                          s.started_at, s.id
                 LIMIT 1",
                    remote::waits("s", remote::UNSETTLED)
                ),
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
                    Ok((
                        r.get::<_, i64>(0)?,
                        TimeEntry {
                            task_id: r.get(1)?,
                            project_id: r.get(2)?,
                            started_at: r.get(3)?,
                            minutes: (ms + 30_000) / 60_000,
                            description: r.get(5)?,
                            billable: r.get(8)?,
                        },
                        action,
                    ))
                },
            )
            .optional()?;
        let Some((session_id, entry, action)) = next else { return Ok(None) };
        let Some(row) = remote::load_row(&self.conn, "id = ?1", [session_id])? else {
            return Ok(None);
        };
        Ok(Some(Submission {
            session_id,
            entry,
            action,
            base: row.base(row.status),
            ours: row.ours,
            // Still `updating`: claiming it says so too (`mark_sending`).
            unsure: row.unsure || row.status == SubmitStatus::Updating,
            account: row.account,
        }))
    }

    /// Sessions queued, waiting for an update or deletion, or in flight for
    /// `provider` (for the UI badge). A deletion waiting for something the user
    /// has to fix is not counted: nothing is being sent for it.
    pub fn outbox_len(&self, provider: &str) -> Result<i64> {
        self.conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM sessions
             WHERE provider = ?1
               AND status IN ('queued', 'sending', 'resync', 'updating', 'delete', 'deleting')
               AND NOT {}",
                remote::waits("sessions", remote::STUCK)
            ),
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
            // Also the edits that made the entries this one replaced: a
            // deletion staged by one of them belongs to the result too.
            "WITH RECURSIVE edits(id) AS (
                 SELECT e.id FROM sessions me
                 JOIN time_edits e ON e.id IN (me.edit_id, me.superseded_by)
                 WHERE me.id = ?1 AND e.undone_at IS NULL
                 UNION
                 SELECT e.id FROM edits
                 JOIN sessions old ON old.superseded_by = edits.id
                 JOIN time_edits e ON e.id = old.edit_id
                 WHERE e.undone_at IS NULL
             )
             SELECT s.id FROM sessions s
             WHERE s.status != 'superseded'
               AND (s.edit_id IN (SELECT id FROM edits)
                    OR s.superseded_by IN (SELECT id FROM edits))",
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
                 -- Still `updating`: the last attempt was cut off.
                 sent_unsure = sent_unsure OR status = 'updating',
                 attempts = attempts + 1, error = NULL
             WHERE id = ?1
               AND status IN ('queued', 'sending', 'resync', 'updating', 'delete', 'deleting')",
            [id],
        )?;
        Ok(n == 1)
    }

    /// The account a claimed first log is about to be sent to, so that one
    /// which may have landed is only retried there.
    pub fn set_log_account(&mut self, id: i64, account: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions SET sent_account = ?2 WHERE id = ?1 AND status = 'sending'",
            params![id, account],
        )?;
        Ok(())
    }

    /// Lets a backed-off session be tried at once.
    pub fn retry_at_once(&mut self, id: i64) -> Result<()> {
        self.conn.execute("UPDATE sessions SET next_attempt_at = NULL WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Logged as `remote_id` by `account` ([`quarter_core::Provider::account`]).
    pub fn mark_sent(
        &mut self,
        id: i64,
        remote_id: &str,
        account: &str,
        now: Millis,
    ) -> Result<()> {
        self.conn.execute(
            &format!(
                "UPDATE sessions SET status = 'sent', remote_id = ?2, sent_at = ?3, error = NULL,
                                 next_attempt_at = NULL,
                                 sent_ms = COALESCE(billable_ms, rounded_ms), sent_note = note,
                                 sent_start = COALESCE(submit_start, started_at),
                                 billable = {BILLABLE}, sent_billable = {BILLABLE},
                                 sent_placed = placed, sent_unsure = 0, sent_account = ?4,
                                 sent_task = (SELECT remote_id FROM tasks
                                              WHERE tasks.id = sessions.task_id)
             WHERE id = ?1 AND status = 'sending'"
            ),
            params![id, remote_id, now, account],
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
                                 billable = {BILLABLE}, sent_billable = {BILLABLE},
                                 sent_placed = placed, sent_unsure = 0, delete_unsure = 0,
                                 sent_task = (SELECT remote_id FROM tasks
                                              WHERE tasks.id = sessions.task_id)
             WHERE id = ?1 AND status = 'updating'"
            ),
            params![id, now],
        )?;
        Ok(())
    }

    /// The remote entry is gone: the session is discarded and no longer
    /// linked to it, so restoring it later logs a new entry. One that a time
    /// edit (or undoing it) replaced is hidden instead: its time is still
    /// there, in what replaced it, and undo or redo brings it back.
    pub fn mark_deleted(&mut self, id: i64) -> Result<()> {
        let tx = self.conn.transaction()?;
        // Also one staged again while its request was out
        // ([`remote::stage_deletions`]): the entry is gone all the same.
        let deleting = "SELECT 1 FROM sessions
                        WHERE id = ?1 AND status IN ('deleting', 'marked_delete')";
        if tx.prepare(deleting)?.exists([id])? {
            unlink_deleted(&tx, id)?;
        }
        tx.commit()
    }

    /// Definitive rejection, also of a request that was not made: the user
    /// has to fix something and re-queue. A rejected update or deletion keeps
    /// its remote id. Whether an earlier update may have landed stays as it
    /// was: only a read of the entry settles that.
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
    /// `delete` either way: sending it again is harmless. An update that may
    /// have been applied leaves the provider's values unknown.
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
                 sent_unsure = sent_unsure OR (status = 'updating' AND ?5),
                 delete_unsure = delete_unsure OR (status = 'deleting' AND ?5),
                 error = CASE WHEN status = 'deleting' AND NOT ?5 AND NOT delete_unsure THEN NULL ELSE ?3 END, next_attempt_at = ?4
             WHERE id = ?1 AND status IN ('sending', 'updating', 'deleting')",
            params![id, status, error, retry_at, maybe_applied],
        )?;
        Ok(())
    }

    /// Puts deletions claimed by a run that ended before their answer back
    /// to `delete`, as [`Store::mark_retry`] would: sending one again is
    /// harmless, and it is then held like any other. The error says it may
    /// have landed, so undo and redo leave it alone. Only with nothing in
    /// flight: when the app starts.
    pub fn requeue_cut_off_deletions(&mut self) -> Result<usize> {
        self.conn.execute(
            "UPDATE sessions SET status = 'delete', delete_unsure = 1, error = COALESCE(error, ?1)
             WHERE status = 'deleting'",
            ["Quarter quit while deleting this, so it may already be gone"],
        )
    }

    /// The task and start of an entry the held deletion `id` waits for: one
    /// in conflict first, then one the user has to deal with.
    pub fn held_by(&self, id: i64) -> Result<Option<(String, Millis)>> {
        self.conn.query_row(&remote::holding(), [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()
    }

    // ---- Catalog --------------------------------------------------------------------

    pub fn has_cached_projects(&self, provider: &str) -> Result<bool> {
        self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE provider = ?1)",
            [provider],
            |row| row.get(0),
        )
    }

    /// Active projects and tasks of `provider`, plus the timer's task and its
    /// project if a sync dropped them. Tasks come most recently tracked
    /// first, then assigned-to-me, then by client/project/name.
    pub fn load_catalog(&self, provider: &str) -> Result<Catalog> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, name, client, provider FROM projects
             WHERE provider = ?1 AND (active = 1 OR id IN
                   (SELECT t.project_id FROM tasks t JOIN active_timer a ON a.task_id = t.id))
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
             JOIN projects p ON p.id = t.project_id
             LEFT JOIN (SELECT task_id, MAX(started_at) AS last FROM sessions
                        WHERE provider = ?1 GROUP BY task_id) u ON u.task_id = t.id
             WHERE t.provider = ?1 AND (t.active = 1 AND p.active = 1
                   OR t.id IN (SELECT task_id FROM active_timer))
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

    /// The task's name and its project's, also if it is hidden.
    pub fn task_label(&self, task: TaskId) -> Result<Option<(String, String)>> {
        self.conn
            .query_row(
                "SELECT t.name, p.name FROM tasks t JOIN projects p ON p.id = t.project_id
                 WHERE t.id = ?1",
                [task.0],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
    }

    /// The cached task with this provider id, also if it is hidden.
    pub fn task_by_remote_id(&self, provider: &str, remote_id: &str) -> Result<Option<TaskId>> {
        self.conn
            .prepare_cached("SELECT id FROM tasks WHERE provider = ?1 AND remote_id = ?2")?
            .query_row(params![provider, remote_id], |r| r.get(0))
            .optional()
            .map(|id| id.map(TaskId))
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
                "UPDATE time_conflicts SET task_id = ?1 WHERE task_id = ?2",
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

    /// Whether Quarter was used with this database before: settings were
    /// saved (which always writes the provider) or time was tracked.
    pub fn used_before(&self) -> Result<bool> {
        self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM settings WHERE key = 'provider')
                 OR EXISTS (SELECT 1 FROM sessions)",
            [],
            |r| r.get(0),
        )
    }
}

/// The entry is gone at the provider: see [`Store::mark_deleted`].
fn unlink_deleted(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        // `sent`: its deletion was taken back, though it had landed. It stays
        // in view rather than going with the edit that replaced it.
        "UPDATE sessions SET status = CASE WHEN status != 'sent' AND EXISTS (
                                 SELECT 1 FROM time_edits e
                                 WHERE (e.id = superseded_by AND e.undone_at IS NULL)
                                    OR (e.id = edit_id AND e.undone_at IS NOT NULL))
                             THEN 'superseded' ELSE 'discarded' END,
                             remote_id = NULL, sent_at = NULL,
                             sent_ms = NULL, sent_note = NULL, sent_start = NULL,
                             sent_billable = NULL, sent_placed = NULL, sent_unsure = 0,
                             sent_task = NULL, sent_account = NULL, delete_unsure = 0,
                             error = NULL, next_attempt_at = NULL
         WHERE id = ?1",
        [id],
    )?;
    Ok(())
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

fn task_exists(conn: &Connection, task: TaskId) -> Result<bool> {
    conn.prepare_cached("SELECT 1 FROM tasks WHERE id = ?1")?.exists([task.0])
}

/// See [`Store::apply_edit`]. On `None` the transaction must be dropped.
fn apply_edit(tx: &Transaction<'_>, input: &EditInput<'_>) -> Result<Option<i64>> {
    forget_undone_edits(tx)?;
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
                "SELECT status, task_id, remote_id FROM sessions WHERE id = ?1 AND NOT delete_unsure",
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
        // Replaced once more, it loses its link to the edit that last
        // replaced it: deletions that one left can no longer wait for it.
        let linked = "SELECT 1 FROM sessions WHERE id = ?1 AND superseded_by IS NOT NULL";
        if tx.prepare(linked)?.exists([id])? {
            remote::stage_deletions(tx, *id)?;
        }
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
        let sources = e
            .sources
            .iter()
            .map(|id| source_times(tx, *id))
            .collect::<Result<Vec<SourceTimes>>>()?;
        let placed = e.placed;
        let manual = placed && !sources.is_empty() && sources.iter().all(|s| s.manual);
        // The recording of an entry set by hand stays with what comes of
        // it, unless it was split: two copies would count it twice.
        let kept = match (&e.sources[..], &sources[..]) {
            ([id], [s])
                if placed
                    && s.placed
                    && !s.manual
                    && input.created.iter().filter(|c| c.sources.contains(id)).count() == 1 =>
            {
                Some(*s)
            }
            _ => None,
        };
        let length = e.billable_ms.unwrap_or(e.ended_at - e.started_at);
        let (started_at, ended_at, actual, rounded) = match kept {
            Some(s) => (s.started_at, s.ended_at, s.actual_ms, s.rounded_ms),
            None => {
                // A manual entry repeats the submitted time, as there is
                // no recording.
                let end = if manual && length > 0 { e.started_at + length } else { e.ended_at };
                let actual = end - e.started_at;
                let rounded = if manual { actual } else { input.rounding.apply(actual) };
                (e.started_at, end, actual, rounded)
            }
        };
        let billable_ms =
            if placed { Some(length) } else { e.billable_ms.filter(|b| *b != rounded) };
        let submit_start = if placed {
            Some(e.started_at)
        } else {
            (provider != LOCAL_PROVIDER && input.align_ms > 0).then(|| {
                quarter_core::align_start(
                    e.started_at,
                    input.align_ms,
                    (input.utc_offset_ms)(e.started_at),
                )
            })
        };
        let status = match (heir[i], input.release) {
            (Some(_), false) => "edited",
            (Some(_), true) => "resync",
            (None, true)
                if provider != LOCAL_PROVIDER
                    && !remote.is_empty()
                    && billable_ms.unwrap_or(rounded) > 0 =>
            {
                "queued"
            }
            (None, _) => "draft",
        };
        tx.prepare_cached(
            "INSERT INTO sessions (task_id, task_name, project, client, started_at, ended_at,
                                   actual_ms, rounded_ms, billable_ms, note, end_reason,
                                   provider, status, submit_start, edit_id, billable, placed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?16, ?11, ?12, ?13, ?14,
                     -- A piece of the same task keeps the billable choice.
                     (SELECT billable FROM sessions WHERE id = ?15 AND task_id = ?1), ?17)",
        )?
        .execute(params![
            e.task_id.0,
            name,
            project,
            client,
            started_at,
            ended_at,
            actual,
            rounded,
            billable_ms,
            e.note.trim(),
            provider,
            status,
            submit_start,
            edit,
            source,
            if manual { EndReason::Manual.as_str() } else { "edited" },
            placed,
        ])?;
        if let Some(r) = heir[i] {
            // Take over the remote entry and the record of what it holds.
            let new_id = tx.last_insert_rowid();
            tx.execute(
                "UPDATE sessions SET (remote_id, sent_at, sent_ms, sent_note, sent_start,
                                      sent_billable, sent_placed, sent_unsure, sent_task,
                                      sent_account) =
                     (SELECT prev_remote_id, sent_at, sent_ms, sent_note, sent_start,
                             sent_billable, sent_placed, sent_unsure, sent_task, sent_account
                      FROM sessions WHERE id = ?2)
                 WHERE id = ?1",
                params![new_id, remote[r].0],
            )?;
        }
    }
    Ok(Some(edit))
}

/// What an edit needs to know about the times of an entry it replaces.
#[derive(Clone, Copy)]
struct SourceTimes {
    placed: bool,
    manual: bool,
    started_at: Millis,
    ended_at: Millis,
    actual_ms: Millis,
    rounded_ms: Millis,
}

fn source_times(tx: &Transaction<'_>, id: i64) -> Result<SourceTimes> {
    tx.prepare_cached(
        "SELECT placed, end_reason = 'manual', started_at, ended_at, actual_ms, rounded_ms
         FROM sessions WHERE id = ?1",
    )?
    .query_row([id], |r| {
        Ok(SourceTimes {
            placed: r.get(0)?,
            manual: r.get(1)?,
            started_at: r.get(2)?,
            ended_at: r.get(3)?,
            actual_ms: r.get(4)?,
            rounded_ms: r.get(5)?,
        })
    })
}

/// SQL that sets a session's submitted time to `start` and `ms`. One added by
/// hand has no recording to keep, so there the recorded columns follow.
/// `placed` is the SQL for whether the times are set by hand afterwards.
fn set_time(start: &str, ms: &str, placed: &str) -> String {
    let manual = "end_reason = 'manual'";
    format!(
        "submit_start = CASE WHEN {start} = {START} THEN submit_start ELSE {start} END,
         billable_ms = CASE WHEN {manual} OR {placed} OR {ms} != rounded_ms THEN {ms} END,
         rounded_ms = CASE WHEN {manual} THEN {ms} ELSE rounded_ms END,
         actual_ms = CASE WHEN {manual} THEN {ms} ELSE actual_ms END,
         started_at = CASE WHEN {manual} THEN {start} ELSE started_at END,
         ended_at = CASE WHEN {manual} THEN {start} + {ms} ELSE ended_at END"
    )
}

/// See [`Store::edit_session`] and [`Store::edit_entries`].
fn update_entry(
    conn: &Connection,
    id: i64,
    start: Option<Millis>,
    billable_ms: Millis,
    note: &str,
    release: bool,
) -> Result<bool> {
    let new_start = format!("COALESCE(?5, {START})");
    let n = conn.execute(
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
                       AND {START} = {new_start}
                       AND note = ?3) THEN 'sent'
                 WHEN status = 'resync' OR ?4 THEN 'resync'
                 ELSE 'edited' END,
             next_attempt_at = CASE WHEN status IN ('sent', 'edited', 'resync', 'update_failed')
                                    THEN NULL ELSE next_attempt_at END,
             {},
             -- Before the start can differ from it.
             sent_start = CASE WHEN remote_id IS NOT NULL THEN COALESCE(sent_start, {START}) END,
             placed = placed OR ?5 IS NOT NULL,
             note = ?3,
             error = NULL
         WHERE id = ?1
           -- Without a recording there is nothing left of an empty entry.
           AND (end_reason != 'manual' OR ?2 >= 60000)
           AND (status IN ('draft', 'queued', 'failed')
                OR (status IN ('sent', 'edited', 'resync', 'update_failed') AND ?2 >= 30000))",
            in_sync(&new_start, "?2", "?3", BILLABLE),
            set_time(&new_start, "?2", "(placed OR ?5 IS NOT NULL)")
        ),
        params![id, billable_ms.max(0), note.trim(), release, start],
    )?;
    Ok(n == 1)
}

/// See [`Store::set_billable`].
fn update_billable(conn: &Connection, id: i64, billable: bool, release: bool) -> Result<bool> {
    let n = conn.execute(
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
            in_sync(START, "COALESCE(billable_ms, rounded_ms)", "note", "?2")
        ),
        params![id, billable, release],
    )?;
    if n == 1 {
        remember_billable(conn, id, billable)?;
    }
    Ok(n == 1)
}

/// Makes the choice for local session `id` its task's default, for entries to
/// come: the task's other entries keep what they are now. Other providers'
/// tasks have the provider's default, which a sync would put back.
fn remember_billable(conn: &Connection, id: i64, billable: bool) -> Result<()> {
    let task: Option<u32> = conn
        .query_row(
            "SELECT t.id FROM sessions s JOIN tasks t ON t.id = s.task_id
             WHERE s.id = ?1 AND t.provider = ?2 AND t.billable IS NOT ?3",
            params![id, LOCAL_PROVIDER, billable],
            |r| r.get(0),
        )
        .optional()?;
    let Some(task) = task else { return Ok(()) };
    conn.execute(
        &format!(
            "UPDATE sessions SET billable = {BILLABLE} WHERE task_id = ?1 AND billable IS NULL"
        ),
        [task],
    )?;
    conn.execute("UPDATE tasks SET billable = ?2 WHERE id = ?1", params![task, billable])?;
    Ok(())
}

fn insert_session(
    tx: &Transaction<'_>,
    s: &Session,
    label: Option<TaskLabel<'_>>,
    new: NewSessions<'_>,
) -> Result<i64> {
    // Hidden tasks count: a sync may have dropped the one being timed.
    let row: Option<(String, String, String, bool)> = tx
        .query_row(
            "SELECT t.name, p.name, p.client, t.provider = ?2
             FROM tasks t JOIN projects p ON p.id = t.project_id WHERE t.id = ?1",
            params![s.task_id.0, LOCAL_PROVIDER],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let fallback = format!("Unknown task {}", s.task_id);
    let (label, provider) = match (&row, label) {
        (Some((name, project, _, true)), _) => {
            (TaskLabel { name, project, client: "" }, LOCAL_PROVIDER)
        }
        (_, Some(label)) => (label, new.provider),
        (Some((name, project, client, _)), None) => {
            (TaskLabel { name, project, client }, new.provider)
        }
        (None, None) => (TaskLabel { name: &fallback, project: "", client: "" }, new.provider),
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
mod remote;
pub use context::{AssociationRow, ExclusionKind, LinkChange};
pub use remote::{
    Conflict, ConflictKind, Keep, LinkedTime, Pulled, RemoteRead, SendCheck, Version,
};

#[cfg(test)]
mod remote_tests;
#[cfg(test)]
mod tests;
