//! Platform-independent business logic for Quarter.
//!
//! Nothing in this crate depends on GPUI, SQLite or any OS API. Time is
//! represented as Unix epoch milliseconds (UTC) so that every function is a pure
//! function of its inputs and therefore trivially testable.

pub mod catalog;
pub mod context;
pub mod format;
pub mod merge;
pub mod mock;
pub mod provider;
pub mod rounding;
pub mod search;
pub mod span;
pub mod timeedit;
pub mod timer;
pub mod timesync;

/// Unix epoch milliseconds (UTC).
pub type Millis = i64;

pub const SECOND: Millis = 1_000;
pub const MINUTE: Millis = 60 * SECOND;
pub const HOUR: Millis = 60 * MINUTE;

pub use catalog::{Catalog, Project, ProjectId, Task, TaskId};
pub use merge::{MergeCandidate, MergeRule};
pub use mock::{MockProvider, mock_catalog, mock_tasks};
pub use provider::{
    Attachment, Comment, Identity, NewTask, Provider, ProviderError, ProviderResult, RemoteProject,
    RemoteTask, RemoteTime, TaskList, TaskLookup, TimeEntry,
};
pub use rounding::{RoundingMode, RoundingPolicy, align_start};
pub use search::{FuzzyIndex, SearchHit, TaskIndex};
pub use span::{Clock, Snap, Span};
pub use timer::{
    ActiveTimer, ClosedSession, DiscardReason, EndReason, Session, TimerChange, TimerError,
    TimerState, Tracker, TrackerConfig, reconcile_end,
};

/// Current wall-clock time as Unix epoch milliseconds.
pub fn now_ms() -> Millis {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map(|d| d.as_millis() as Millis)
        .unwrap_or(0)
}
