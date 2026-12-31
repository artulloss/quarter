//! The project-management provider boundary.
//!
//! A [`Provider`] is a small, blocking adapter around one remote service
//! (Teamwork, the in-memory mock, later Linear/Asana/ClickUp). It speaks only
//! in provider ids (`String`s) and plain DTOs; it never sees local ids, the
//! database, the timer or the UI. The app calls it from background threads and
//! applies the results to the local cache itself.
//!
//! Provider-specific rules stay inside the adapter. For example Teamwork needs
//! a task list for every task; [`Provider::create_task`] takes only a project
//! and the Teamwork adapter decides which list to use.

use std::fmt;

use crate::Millis;

/// The signed-in user, as reported by the provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub user_id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteProject {
    pub id: String,
    pub name: String,
    pub client: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteTask {
    pub id: String,
    pub project_id: String,
    pub name: String,
    /// Assigned to the signed-in user.
    pub mine: bool,
    /// Whether time logged on it is billable by default (Teamwork: the task
    /// list's setting, else the project's). `None` = unknown; billable.
    pub billable: Option<bool>,
}

/// What [`Provider::find_task`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskLookup {
    Open(RemoteTask),
    Completed,
    /// Deleted, never existed, or not visible to the user.
    Unavailable,
}

/// A time entry to be logged against a task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeEntry {
    pub task_id: String,
    pub project_id: String,
    /// Start of the work, UTC.
    pub started_at: Millis,
    /// Billable (rounded or edited) duration in whole minutes, > 0.
    pub minutes: i64,
    pub description: String,
    pub billable: bool,
}

/// A time entry as the provider has it now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteTime {
    pub id: String,
    /// Empty: logged on a project without a task.
    pub task_id: String,
    pub task_name: String,
    pub project_id: String,
    pub project_name: String,
    pub client: String,
    /// `None`: logged without a start time.
    pub started_at: Option<Millis>,
    pub minutes: i64,
    pub description: String,
    pub billable: bool,
}

/// A comment on a task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    pub id: String,
    pub author: String,
    /// Plain text (HTML converted by the adapter).
    pub body: String,
    pub posted_at: Millis,
    /// Names of attached files.
    pub files: Vec<String>,
}

/// A file to upload with a comment or task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub name: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskList {
    pub id: String,
    pub name: String,
}

/// A task with everything an email import can fill in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewTask {
    pub project_id: String,
    /// Provider task list (Teamwork); `None` lets the adapter choose.
    pub tasklist_id: Option<String>,
    pub name: String,
    /// Plain text; may be empty.
    pub description: String,
    pub attachments: Vec<Attachment>,
    /// `YYYY-MM-DD`.
    pub due_date: Option<String>,
    pub estimate_minutes: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderError {
    /// Credentials missing, wrong or revoked. Retrying will not help.
    Auth(String),
    /// The request was rejected (validation, permissions, not found). The
    /// remote side did not create anything.
    Rejected(String),
    /// Too many requests; wait at least this long.
    RateLimited { retry_after_ms: Millis },
    /// No usable response: DNS, TLS, timeout, connection reset. For writes the
    /// request *may* have been applied.
    Network(String),
    /// 5xx or an unreadable response. For writes the request *may* have been
    /// applied.
    Server(String),
}

impl ProviderError {
    /// Whether a write that failed this way might nevertheless have succeeded
    /// remotely — then it must be reconciled before it is retried, or it could
    /// be logged twice.
    pub fn maybe_applied(&self) -> bool {
        matches!(self, ProviderError::Network(_) | ProviderError::Server(_))
    }

    /// Whether the same request may succeed later without user action.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            ProviderError::Network(_)
                | ProviderError::Server(_)
                | ProviderError::RateLimited { .. }
        )
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderError::Auth(m) => write!(f, "authentication failed: {m}"),
            ProviderError::Rejected(m) => write!(f, "rejected: {m}"),
            ProviderError::RateLimited { retry_after_ms } => {
                write!(f, "rate limited; retry in {}s", retry_after_ms / 1000)
            }
            ProviderError::Network(m) => write!(f, "offline or unreachable: {m}"),
            ProviderError::Server(m) => write!(f, "server error: {m}"),
        }
    }
}

impl std::error::Error for ProviderError {}

impl ProviderError {
    /// For optional capabilities an adapter does not implement.
    pub fn unsupported(what: &str) -> Self {
        ProviderError::Rejected(format!("{what} is not supported by this provider"))
    }
}

pub type ProviderResult<T> = Result<T, ProviderError>;

pub trait Provider: Send + Sync {
    /// Stable key stored with cached rows and sessions, e.g. `"teamwork"`.
    fn key(&self) -> &'static str;

    /// Human-readable name for the UI, e.g. `"Teamwork · acme"`.
    fn label(&self) -> String;

    /// Name of the provider's web app for menu text, e.g. `"Teamwork"`.
    fn web_name(&self) -> &'static str {
        "Browser"
    }

    /// Web page for a task (by the provider's id), if the provider has one.
    fn task_url(&self, _task_id: &str) -> Option<String> {
        None
    }

    /// Web page for a project (by the provider's id), if the provider has one.
    fn project_url(&self, _project_id: &str) -> Option<String> {
        None
    }

    /// The id of the task whose own page `url` is, for providers that have
    /// such pages: the inverse of [`Provider::task_url`]. Must accept only
    /// addresses on the configured account's site, and must not do any I/O.
    fn task_id_from_url(&self, _url: &str) -> Option<String> {
        None
    }

    /// Looks up one task by id, whoever it is assigned to.
    fn find_task(&self, _task_id: &str) -> ProviderResult<TaskLookup> {
        Err(ProviderError::unsupported("Looking up a task"))
    }

    /// Verifies the credentials and returns the signed-in user.
    fn identity(&self) -> ProviderResult<Identity>;

    /// Every active project the user can see, whether or not they have tasks
    /// assigned in it.
    fn projects(&self) -> ProviderResult<Vec<RemoteProject>>;

    /// Open tasks assigned to the user, across all projects.
    fn my_tasks(&self) -> ProviderResult<Vec<RemoteTask>>;

    /// Every open task in one project (assigned to anyone or no one).
    fn project_tasks(&self, project_id: &str) -> ProviderResult<Vec<RemoteTask>>;

    /// Creates a task in `project_id`, assigned to the user. The adapter
    /// handles any intermediate containers (e.g. Teamwork task lists).
    fn create_task(&self, project_id: &str, name: &str) -> ProviderResult<RemoteTask>;

    /// Logs time; returns the provider's id for the new entry.
    fn log_time(&self, entry: &TimeEntry) -> ProviderResult<String>;

    /// Looks for an entry matching `entry` that the user already logged —
    /// used after an ambiguous failure so the same time is never logged twice.
    fn find_logged_time(&self, entry: &TimeEntry) -> ProviderResult<Option<String>>;

    /// Overwrites an entry logged earlier (by the id [`Provider::log_time`]
    /// returned) with `entry`'s start, minutes, description and billability.
    /// Must be idempotent: the app resends it after an ambiguous failure.
    fn update_time(&self, _remote_id: &str, _entry: &TimeEntry) -> ProviderResult<()> {
        Err(ProviderError::unsupported("Editing submitted time"))
    }

    /// Deletes an entry logged earlier. An entry that no longer exists counts
    /// as deleted, so a resent deletion succeeds.
    fn delete_time(&self, _remote_id: &str) -> ProviderResult<()> {
        Err(ProviderError::unsupported("Deleting submitted time"))
    }

    // ---- Optional: reading time entries back ------------------------------

    /// Names the signed-in account: entries of one are never looked for in
    /// another.
    fn account(&self) -> ProviderResult<String> {
        Ok(format!("{}:{}", self.key(), self.identity()?.user_id))
    }

    /// The user's entries that started in `[from, to)`, and any without a
    /// start time the provider returns with them.
    fn time_entries(&self, _from: Millis, _to: Millis) -> ProviderResult<Vec<RemoteTime>> {
        Err(ProviderError::unsupported("Reading time entries"))
    }

    /// One entry; `None` if it was deleted.
    fn time_entry(&self, _remote_id: &str) -> ProviderResult<Option<RemoteTime>> {
        Err(ProviderError::unsupported("Reading time entries"))
    }

    // ---- Optional: working with a task (comments, files, completion) -------

    /// Comments on a task, oldest first.
    fn task_comments(&self, _task_id: &str) -> ProviderResult<Vec<Comment>> {
        Err(ProviderError::unsupported("Comments"))
    }

    /// Posts a comment (with optional files); returns its id.
    fn post_comment(
        &self,
        _task_id: &str,
        _body: &str,
        _files: &[Attachment],
    ) -> ProviderResult<String> {
        Err(ProviderError::unsupported("Comments"))
    }

    /// Attaches files to the task itself.
    fn attach_files(&self, _task_id: &str, _files: &[Attachment]) -> ProviderResult<()> {
        Err(ProviderError::unsupported("Attachments"))
    }

    fn complete_task(&self, _task_id: &str) -> ProviderResult<()> {
        Err(ProviderError::unsupported("Completing tasks"))
    }

    /// Task lists in a project, for providers that have them (else empty).
    fn task_lists(&self, _project_id: &str) -> ProviderResult<Vec<TaskList>> {
        Ok(Vec::new())
    }

    /// Creates a task with a description, list and files. The default covers
    /// providers that only support a name.
    fn create_full_task(&self, task: &NewTask) -> ProviderResult<RemoteTask> {
        if !task.description.is_empty()
            || !task.attachments.is_empty()
            || task.due_date.is_some()
            || task.estimate_minutes.is_some()
        {
            return Err(ProviderError::unsupported("Task descriptions, dates and files"));
        }
        self.create_task(&task.project_id, &task.name)
    }
}
