//! Context awareness: what the user is looking at, reduced to a few
//! privacy-safe identifiers, and what Quarter has learned about them.
//!
//! Everything here is pure and platform-independent. A platform *provider*
//! (macOS: `quarter_platform::context`) produces [`RawObservation`]s;
//! [`normalize`] turns one into a [`Context`] of [`ContextKey`]s (host,
//! repository, workspace, …) with URL credentials, queries, fragments and
//! id-like path segments already stripped. Only normalized contexts are ever
//! stored.
//!
//! A task's own web page is the exception to learning: the provider reads the
//! task from the address ([`crate::Provider::task_id_from_url`]), so it needs
//! no association and outweighs all of them ([`ContextKind::Task`]).
//!
//! * [`assoc`] scores remembered context → project/task associations.
//! * [`guess`] picks what a context points at, or carries the last project over.
//! * [`rank`] orders the picker's tasks ("Smart" ordering).
//! * [`timeline`] consolidates observations into activity intervals.
//! * [`tracked`] derives project evidence from activity overlapping tracked time.
//! * [`review`] finds time that looks worked but untracked (or tracked on
//!   another project) for Review Time.
//! * [`reminder`] notices work without a timer and what it looks like.
//!
//! None of it starts, stops or changes a timer by itself: suggestions always
//! wait for the user's explicit choice.

pub mod assoc;
pub mod guess;
pub mod normalize;
pub mod rank;
pub mod reminder;
pub mod review;
pub mod timeline;
pub mod tracked;

use std::fmt;

use crate::{Millis, ProjectId, TaskId};

pub use assoc::{Association, Feedback, Match, Scored, score};
pub use guess::{Carryover, Guess, GuessSource, decide};
pub use normalize::{Exclusions, normalize};
pub use rank::{Ordering, Reason, SmartOrder, Usage, promote_carried, smart_order};
pub use review::{
    Evidence, ReviewSuggestion, Settled, SuggestionKind, TrackedSpan, evidence, reguess, suggest,
    without_settled,
};
pub use timeline::{Activity, ActivityState, Consolidator, Interval};

/// What kind of identifier a [`ContextKey`] holds, from most to least specific.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ContextKind {
    /// A task's own page at the provider, as `provider:task id`. Says which
    /// task it is by itself, so nothing is learned about it (except "Not
    /// this").
    Task,
    /// `host/first-segment`, or `github.com/owner/repo` on code hosts.
    Path,
    /// `owner/repo` from a code host.
    Repository,
    /// IDE project / folder name, or a terminal's working directory name.
    Workspace,
    /// Browser hostname (`wsp.local`, `localhost:3000`).
    Host,
    /// Normalized window title (apps without a better identifier).
    Title,
    /// Application bundle identifier.
    App,
}

impl ContextKind {
    pub const ALL: [ContextKind; 7] = [
        Self::Task,
        Self::Path,
        Self::Repository,
        Self::Workspace,
        Self::Host,
        Self::Title,
        Self::App,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Path => "path",
            Self::Repository => "repo",
            Self::Workspace => "workspace",
            Self::Host => "host",
            Self::Title => "title",
            Self::App => "app",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// Word for the UI ("site", "workspace", …).
    pub fn label(self) -> &'static str {
        match self {
            Self::Task => "task page",
            Self::Path => "page",
            Self::Repository => "repository",
            Self::Workspace => "workspace",
            Self::Host => "site",
            Self::Title => "window",
            Self::App => "app",
        }
    }
}

/// One normalized identifier, e.g. `host:wsp.local`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ContextKey {
    pub kind: ContextKind,
    /// Lowercase, single line, no credentials or query strings.
    pub value: String,
}

impl ContextKey {
    pub fn new(kind: ContextKind, value: impl Into<String>) -> Self {
        Self { kind, value: value.into() }
    }

    /// The key of a task's own page: the provider's key and its task id.
    pub fn task_page(provider: &str, task_id: &str) -> Self {
        Self::new(ContextKind::Task, format!("{provider}:{task_id}"))
    }

    /// The provider's task id, if this is a task page of `provider`.
    pub fn task_id(&self, provider: &str) -> Option<&str> {
        let (key, id) = self.value.split_once(':')?;
        (self.kind == ContextKind::Task && key == provider).then_some(id)
    }

    /// Short text for the UI. A task's id would say nothing.
    pub fn label(&self) -> &str {
        if self.kind == ContextKind::Task { self.kind.label() } else { &self.value }
    }

    /// `kind:value`; the inverse of [`ContextKey::parse`].
    pub fn encode(&self) -> String {
        format!("{}:{}", self.kind.as_str(), self.value)
    }

    pub fn parse(s: &str) -> Option<Self> {
        let (kind, value) = s.split_once(':')?;
        Some(Self::new(ContextKind::parse(kind)?, value))
    }

    /// Several keys as one text column (one `kind:value` per line).
    pub fn encode_all(keys: &[ContextKey]) -> String {
        keys.iter().map(ContextKey::encode).collect::<Vec<_>>().join("\n")
    }

    pub fn parse_all(s: &str) -> Vec<ContextKey> {
        s.lines().filter_map(ContextKey::parse).collect()
    }
}

impl fmt::Display for ContextKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.value)
    }
}

/// A project or a task an association points at (local ids).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Target {
    Project(ProjectId),
    Task(TaskId),
}

impl Target {
    pub fn kind_str(self) -> &'static str {
        match self {
            Target::Project(_) => "project",
            Target::Task(_) => "task",
        }
    }

    pub fn id(self) -> u32 {
        match self {
            Target::Project(p) => p.0,
            Target::Task(t) => t.0,
        }
    }

    pub fn from_parts(kind: &str, id: u32) -> Option<Self> {
        match kind {
            "project" => Some(Target::Project(ProjectId(id))),
            "task" => Some(Target::Task(TaskId(id))),
            _ => None,
        }
    }
}

/// What a context provider saw at one moment. Lives only in memory: it is
/// normalized (and sanitized) before anything is stored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawObservation {
    pub at: Millis,
    /// Bundle identifier (`com.google.Chrome`); may be empty.
    pub bundle_id: String,
    pub app_name: String,
    pub window_title: Option<String>,
    /// The active tab's URL, for browsers the provider supports.
    pub url: Option<String>,
    /// The task whose own page `url` is, as the provider recognized it.
    pub task: Option<ContextKey>,
    /// The front browser window is private / incognito (where detectable).
    pub private: bool,
    /// A workspace reported directly by an integration (future: editor or
    /// browser extensions); takes precedence over parsing the title.
    pub workspace: Option<String>,
    /// The file an editor's window shows, or a terminal's working directory,
    /// as a path or `file:` URL. Only ever reduced to one folder name.
    pub document: Option<String>,
}

/// A normalized observation: what is matched, learned from and stored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Context {
    /// Bundle identifier, or the app name when there is none.
    pub app: String,
    pub app_name: String,
    /// Identifiers, most specific first. Empty for generic apps and sites
    /// that should not establish associations on their own.
    pub keys: Vec<ContextKey>,
    /// Short human label: the most specific key, else the app name.
    pub label: String,
}

impl Context {
    /// Same app and identifiers (the label follows from them).
    pub fn same_as(&self, other: &Context) -> bool {
        self.app == other.app && self.keys == other.keys
    }

    pub fn key(&self, kind: ContextKind) -> Option<&ContextKey> {
        self.keys.iter().find(|k| k.kind == kind)
    }
}
