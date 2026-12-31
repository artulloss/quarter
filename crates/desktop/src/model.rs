//! Application state and orchestration.
//!
//! `AppModel` is a GPUI entity that owns the tracker, the store, the provider
//! and the OS integration. Views observe it and re-render when it calls
//! `cx.notify()`. Every timer transition goes through [`AppModel::transition`],
//! which persists the change *before* updating the UI, so what is on screen
//! never runs ahead of what is on disk.
//!
//! The picker reads only [`AppModel::catalog`], an immutable snapshot of the
//! local cache. Network work (sync, task creation, time submission) lives in
//! `sync.rs`, runs off the main thread and only ever writes to the store from
//! the main thread, so the timer never waits for the network.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, AppContext, Bounds, Context, Entity, Global, Task, TitlebarOptions, WindowBounds,
    WindowHandle, WindowKind, WindowOptions, point, px, size,
};
use quarter_core::{
    ActiveTimer, Catalog, ClosedSession, EndReason, HOUR, MINUTE, Millis, ProjectId, Provider,
    SECOND, Task as TodoTask, TaskId, TimerChange, TimerError, TimerState, Tracker, TrackerConfig,
    format, now_ms, reconcile_end,
};
use quarter_platform::{Integration, PlatformEvent, TrayStatus, secrets, utc_offset_secs};
use quarter_storage::{
    Conflict, Consolidation, EntryEdit, Keep, LOCAL_PROVIDER, LocalItem, ManualEntry, NewSessions,
    SessionRecord, Store, TaskLabel,
};
use web_time::Instant;

use crate::context::PickerContext;
use crate::email_view::EmailView;
use crate::history::HistoryView;
use crate::onboarding::OnboardingView;
use crate::palette::PaletteView;
use crate::reminder::{Backdate, PickerRequest};
use crate::review_ai::{next_week, week_start};
use crate::settings::{self, Settings};
use crate::settings_view::{Leave, SettingsView};
use crate::task_view::TaskView;

/// Wall-clock vs monotonic disagreement that counts as a clock adjustment.
const CLOCK_TOLERANCE: Millis = 60 * SECOND;

/// What the UI shows about the connection to the provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncState {
    /// Nothing attempted yet in this run.
    Idle,
    Syncing,
    Synced,
    /// Network unreachable; working from the cache.
    Offline(String),
    /// The user has to fix something in Settings.
    NeedsSetup(String),
    Error(String),
}

/// A session that just ended and is waiting for "what did you work on?".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DescribeRequest {
    pub session_id: i64,
    pub task_name: String,
    pub project: String,
    pub actual_ms: Millis,
    /// Auto-submit is on: queue the session once the description is in (or
    /// skipped), so it is not sent before the user had a chance to add one.
    pub queue_after: bool,
}

/// How long a held-back Quit waits for the second one.
pub const QUIT_AGAIN_MS: Millis = 60_000;

pub struct AppModel {
    /// Snapshot of the cached projects/tasks for the active provider.
    pub catalog: Arc<Catalog>,
    pub settings: Settings,
    /// `None` when the provider is not configured (e.g. no API key yet).
    pub(crate) provider: Option<Arc<dyn Provider>>,
    pub sync_state: SyncState,
    pub last_synced: Option<Millis>,
    pub signed_in_as: Option<String>,
    /// Projects whose task list is being fetched right now.
    pub loading_projects: HashSet<ProjectId>,
    /// Sessions of the week shown in Review Time, newest first.
    pub sessions: Vec<SessionRecord>,
    /// Start of the week Review Time shows; `None` follows the current week.
    history_week: Option<Millis>,
    /// Sessions queued or being sent.
    pub outbox: i64,
    /// Staged or rejected changes to sent sessions, across all weeks.
    pub unsubmitted: i64,
    /// When Quit was held back because of unsubmitted changes; a second Quit
    /// within [`QUIT_AGAIN_MS`] quits.
    pub quit_warned_at: Option<Millis>,
    /// Set when the palette should ask what the last session was about.
    pub describe: Option<DescribeRequest>,
    /// The picker is open for the task of an entry added by hand.
    pub(crate) picking_entry_task: bool,
    /// The task it was answered with, until Review Time takes it.
    pub(crate) entry_task: Option<TaskId>,
    /// The picker chooses another task for an entry that has one.
    pub(crate) changing_entry_task: bool,
    pub bench: bool,
    pub(crate) tracker: Tracker,
    pub(crate) store: Store,
    pub(crate) integration: Integration,
    /// Monotonic start of the running session if it began in this process.
    mono_anchor: Option<Instant>,
    tick: Option<Task<()>>,
    palette: Option<WindowHandle<PaletteView>>,
    history: Option<WindowHandle<HistoryView>>,
    settings_window: Option<WindowHandle<SettingsView>>,
    task_window: Option<WindowHandle<TaskView>>,
    email_window: Option<WindowHandle<EmailView>>,
    onboarding: Option<WindowHandle<OnboardingView>>,
    whats_new: Option<WindowHandle<crate::whats_new::WhatsNewView>>,
    /// The last normal window closed under the open palette: leave the Dock
    /// and give the focus back once the palette closes too.
    hide_after_palette: bool,
    /// Windows asked for but not open yet: gpui opens them in a later task.
    opening: Vec<OpeningWindow>,
    /// Opens the picker once setup has shown that the shortcut worked.
    palette_soon: Option<gpui::Task<()>>,
    pub(crate) work: crate::sync::Work,
    pub(crate) updater: crate::update::Updater,
    /// AI backend; `None` when AI is off or not set up.
    pub(crate) ai: Option<Arc<dyn quarter_ai::AiProvider>>,
    pub ai_state: crate::ai::AiState,
    /// Context awareness (opt-in): monitor, activity timeline, learning.
    pub(crate) context: crate::context::ContextState,
    /// Review Time's suggestions and their answers.
    pub(crate) review: crate::review_suggestions::ReviewState,
    /// Sessions to consolidate once a request in flight is answered.
    unconsolidated: Vec<i64>,
    /// The last backdated switch, while it can be undone.
    switch: Option<Switch>,
    /// The reminders to start tracking and to switch (opt-in).
    pub(crate) reminder: crate::reminder::ReminderState,
    /// What the Debug tab shows (`QUARTER_DEBUG`).
    pub(crate) debug: crate::debug::DebugState,
}

/// A switch that took time from the timer before it. Undone with "Undo
/// Switch" in the picker until the new timer changes.
struct Switch {
    from: ActiveTimer,
    to: ActiveTimer,
    /// What was recorded for `from`; `None` if it was too short.
    session: Option<i64>,
    /// Learned from only once the switch can no longer be undone.
    picked: PickerContext,
}

/// Global handle so platform events and views can reach the model.
pub struct Model(pub Entity<AppModel>);
impl Global for Model {}

pub fn model(cx: &App) -> Entity<AppModel> {
    cx.global::<Model>().0.clone()
}

impl AppModel {
    pub fn new(store: Store, integration: Integration, cx: &mut Context<Self>) -> Self {
        let restored = store.load_state().unwrap_or_else(|e| {
            eprintln!("quarter: could not read active timer, starting idle: {e}");
            TimerState::Idle
        });
        let mut keymap = crate::keymap::load(&store);
        if let Some(raw) = &integration.hotkey_error {
            eprintln!("quarter: global hotkey unavailable: {raw}");
            keymap.hotkey_error = Some(crate::keymap::hotkey_refusal(&keymap.hotkey));
        }
        cx.set_global(keymap);
        crate::keymap::apply(cx);
        let settings = Settings::load(&store);
        let (provider, sync_state) =
            match settings::build_provider(&settings, &crate::keymap::settings_token()) {
                Ok(p) => (p, SyncState::Idle),
                Err(msg) => (None, SyncState::NeedsSetup(msg)),
            };
        let tracker_config =
            TrackerConfig { rounding: settings.rounding, ..TrackerConfig::default() };
        let mut this = Self {
            catalog: Arc::new(Catalog::default()),
            settings,
            provider,
            sync_state,
            last_synced: None,
            signed_in_as: None,
            loading_projects: HashSet::new(),
            sessions: Vec::new(),
            history_week: None,
            outbox: 0,
            unsubmitted: 0,
            quit_warned_at: None,
            describe: None,
            picking_entry_task: false,
            entry_task: None,
            changing_entry_task: false,
            bench: std::env::var_os("QUARTER_BENCH_LOG").is_some(),
            tracker: Tracker::new(tracker_config, restored),
            store,
            integration,
            mono_anchor: None,
            tick: None,
            palette: None,
            history: None,
            settings_window: None,
            task_window: None,
            email_window: None,
            onboarding: None,
            whats_new: None,
            hide_after_palette: false,
            opening: Vec::new(),
            palette_soon: None,
            work: Default::default(),
            updater: crate::update::Updater::new(),
            ai: None,
            ai_state: Default::default(),
            context: Default::default(),
            review: Default::default(),
            unconsolidated: Vec::new(),
            switch: None,
            reminder: Default::default(),
            debug: Default::default(),
        };
        this.rebuild_ai();
        this.reload_catalog();
        this.reload_sessions();
        this.install_reminders(cx);
        this.sync_context(cx);
        this.after_state_change(cx);
        this.start_background(cx);
        this.refresh_update_menu();
        this.schedule_update_checks(true, cx);
        this
    }

    pub fn state(&self) -> TimerState {
        self.tracker.state()
    }

    pub fn task(&self, id: TaskId) -> Option<&TodoTask> {
        self.catalog.task(id)
    }

    pub fn provider_key(&self) -> &'static str {
        self.settings.provider.key()
    }

    pub fn provider_label(&self) -> String {
        self.provider
            .as_ref()
            .map_or_else(|| self.settings.provider.label().to_string(), |p| p.label())
    }

    pub(crate) fn reload_catalog(&mut self) {
        match self.store.load_catalog(self.provider_key()) {
            Ok(catalog) => {
                let old = &self.catalog;
                if catalog.projects != old.projects || catalog.tasks != old.tasks {
                    self.review.refresh();
                }
                self.catalog = Arc::new(catalog);
            }
            Err(e) => eprintln!("quarter: could not load cached tasks: {e}"),
        }
    }

    /// `[start, end)` of the week Review Time shows.
    pub fn history_week(&self) -> (Millis, Millis) {
        let start = self
            .history_week
            .unwrap_or_else(|| week_start(now_ms(), self.settings.week_starts_monday));
        (start, next_week(start))
    }

    /// Shows the week starting at `start` (`None`: the current week).
    pub fn set_history_week(&mut self, start: Option<Millis>, cx: &mut Context<Self>) {
        let current = week_start(now_ms(), self.settings.week_starts_monday);
        let shown = self.history_week();
        self.history_week = start.filter(|s| *s < current);
        self.reload_sessions();
        if self.history_week() != shown {
            self.refresh_shown_week(cx);
        }
        cx.notify();
    }

    pub(crate) fn reload_sessions(&mut self) {
        let (start, end) = self.history_week();
        self.sessions = self.store.sessions_between(start, end).unwrap_or_default();
        self.outbox = self.store.outbox_len(self.provider_key()).unwrap_or(0);
        self.unsubmitted = self.store.unsubmitted_changes(self.provider_key()).unwrap_or(0);
    }

    // ---- Timer transitions ---------------------------------------------------

    pub fn start(&mut self, id: TaskId, cx: &mut Context<Self>) {
        let now = self.end_time();
        let result = self.tracker.start(id, now);
        if result.is_ok() {
            self.mono_anchor = Some(Instant::now());
        }
        self.transition(result, cx);
    }

    /// Starts `id` as if it had been started at `backdate.since`, ending the
    /// timer that ran then at that time, and learns from the choice. If the
    /// timer has changed since, this is an ordinary start or switch.
    pub fn start_from(
        &mut self,
        id: TaskId,
        backdate: Backdate,
        picked: &PickerContext,
        cx: &mut Context<Self>,
    ) {
        if !backdate.applies(self.tracker.state()) {
            self.start(id, cx);
            self.learn_start(id, picked);
            return;
        }
        let now = self.end_time();
        let start = self.backdated_start(backdate, now);
        let result = self.tracker.start(id, start);
        if result.is_ok() {
            // Backdated too, or stopping would see a clock jump.
            self.mono_anchor =
                Instant::now().checked_sub(Duration::from_millis((now - start) as u64));
        }
        let switched = result.is_ok();
        let session = self.transition(result, cx);
        let to = ActiveTimer { task_id: id, started_at: start };
        match backdate.from {
            Some(from) if switched && self.tracker.state() == TimerState::Running(to) => {
                self.switch = Some(Switch { from, to, session, picked: picked.clone() });
            }
            _ => self.learn_start(id, picked),
        }
    }

    /// The name of the task "Undo Switch" goes back to, if it can.
    pub(crate) fn undo_switch_label(&self) -> Option<&str> {
        let switch = self.switch.as_ref()?;
        self.catalog.task(switch.from.task_id).map(|t| t.name.as_str())
    }

    /// Gives the time since a backdated switch back to the timer before it.
    pub fn undo_switch(&mut self, cx: &mut Context<Self>) {
        let Some(Switch { from, to, session, .. }) =
            self.switch.take_if(|s| self.tracker.state() == TimerState::Running(s.to))
        else {
            return;
        };
        let timer = match self.store.undo_switch(session, from, to.started_at) {
            Ok(timer) => timer,
            Err(e) => {
                eprintln!("quarter: could not undo the switch: {e}");
                return;
            }
        };
        if session.is_some() && self.describe.as_ref().map(|d| d.session_id) == session {
            self.describe = None;
        }
        let earlier = Duration::from_millis((to.started_at - timer.started_at).max(0) as u64);
        self.mono_anchor = self.mono_anchor.and_then(|a| a.checked_sub(earlier));
        self.tracker = Tracker::new(*self.tracker.config(), TimerState::Running(timer));
        self.reload_sessions();
        self.reload_catalog();
        self.after_state_change(cx);
        // The suggestion was wrong: not again during this timer.
        if let Some(project) = self.catalog.task(to.task_id).map(|t| t.project_id) {
            self.reminder_declined(to.task_id, project);
        }
    }

    /// Where a backdated timer begins: inside the timer it cuts short, if
    /// any, and after everything else tracked.
    pub(crate) fn backdated_start(&self, backdate: Backdate, now: Millis) -> Millis {
        let since = backdate.from.map_or(backdate.since, |f| backdate.since.max(f.started_at));
        self.earliest_start(since, now)
    }

    /// `since`, moved to where a new session may begin: after the last
    /// tracked one, and not in the future.
    fn earliest_start(&self, since: Millis, now: Millis) -> Millis {
        let end = self.store.last_tracked_end(now).unwrap_or_else(|e| {
            eprintln!("quarter: could not read the last session: {e}");
            // Unknown: don't backdate rather than risk an overlap.
            Some(now)
        });
        since.max(end.unwrap_or(since)).min(now)
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        let now = self.end_time();
        let result = self.tracker.stop(now);
        self.transition(result, cx);
    }

    fn sleep(&mut self, cx: &mut Context<Self>) {
        let now = self.end_time();
        let result = self.tracker.suspend(now);
        self.transition(result, cx);
    }

    fn wake(&mut self, cx: &mut Context<Self>) {
        let result = self.tracker.resume(now_ms());
        if result.is_ok() {
            self.mono_anchor = Some(Instant::now());
        }
        self.transition(result, cx);
        // The network may need a moment after wake; a failed sync retries.
        self.sync_all(cx);
    }

    /// End timestamp for the running session, corrected for wall-clock jumps
    /// when a monotonic anchor is available.
    fn end_time(&self) -> Millis {
        let wall = now_ms();
        let Some(active) = self.tracker.state().running() else {
            return wall;
        };
        let mono = self.mono_anchor.map(|a| a.elapsed().as_millis() as Millis);
        let (end, adjusted) = reconcile_end(active.started_at, wall, mono, CLOCK_TOLERANCE);
        if adjusted {
            eprintln!(
                "quarter: wall clock moved {}ms during session; using monotonic duration",
                wall - end
            );
        }
        end
    }

    /// Saves and shows a timer change. Returns the session it recorded.
    fn transition(
        &mut self,
        result: Result<TimerChange, TimerError>,
        cx: &mut Context<Self>,
    ) -> Option<i64> {
        let change = match result {
            Ok(change) => change,
            Err(TimerError::AlreadyTracking) => return None,
            Err(e) => {
                eprintln!("quarter: ignored timer command: {e}");
                return None;
            }
        };
        // The timer moves on, so the switch to it was right.
        if let Some(switch) = self.switch.take() {
            self.learn_start(switch.to.task_id, &switch.picked);
        }
        let catalog = self.catalog.clone();
        let label = |id: TaskId| {
            catalog.task(id).map(|t| TaskLabel {
                name: &t.name,
                project: &t.project,
                client: &t.client,
            })
        };
        let recorded = change.recorded().copied();
        let ask = self.settings.ask_description
            && recorded
                .is_some_and(|s| matches!(s.end_reason, EndReason::Stopped | EndReason::Switched));
        let new = NewSessions {
            provider: self.settings.provider.key(),
            auto_submit: self.settings.auto_submit && !ask,
            align_ms: self.settings.align_minutes * MINUTE,
            utc_offset_ms: recorded
                .map_or(0, |s| Millis::from(utc_offset_secs(s.started_at)) * SECOND),
        };
        let t0 = Instant::now();
        let mut session = None;
        match self.store.apply(&change, label, new) {
            Err(e) => {
                // Persisting failed: roll the in-memory state back so memory and
                // disk agree, and surface the error.
                eprintln!("quarter: failed to save timer change, reverting: {e}");
                let restored = self.store.load_state().unwrap_or(TimerState::Idle);
                self.tracker = Tracker::new(*self.tracker.config(), restored);
            }
            Ok(id) => {
                session = id;
                if self.bench {
                    eprintln!("[bench] persist_us={}", t0.elapsed().as_micros());
                }
                if let (Some(id), Some(session)) = (id, recorded) {
                    if ask {
                        // The prompt still open belongs to an earlier session.
                        self.finish_describe(None, cx);
                    }
                    let id = self.consolidate(id);
                    if ask {
                        self.request_description(id, &session, cx);
                    }
                }
                let closed = matches!(change.closed, Some(ClosedSession::Recorded(_)));
                if closed {
                    self.reload_sessions();
                }
                // Recently tracked tasks sort first in the picker, and one a
                // sync dropped is listed only while the timer is on it.
                self.reload_catalog();
                if closed && self.settings.auto_submit {
                    self.pump_outbox(cx);
                }
            }
        }
        if !matches!(self.tracker.state(), TimerState::Running(_)) {
            self.mono_anchor = None;
        }
        self.after_state_change(cx);
        session
    }

    /// Bills a new session together with the one before it if they are short
    /// entries of one project. Returns the session that now holds its time.
    fn consolidate(&mut self, id: i64) -> i64 {
        if !self.settings.consolidate_short {
            return id;
        }
        match self.store.consolidate(id, &self.settings.merge_rule(), now_ms()) {
            Ok(Consolidation::Done { session, replaced, submit }) => {
                let waiting = self.unconsolidated.len();
                self.unconsolidated.retain(|w| !replaced.contains(w));
                if self.unconsolidated.len() < waiting {
                    self.unconsolidated.push(session);
                }
                // A description still being typed is submitted with it.
                let describing = self
                    .describe
                    .as_ref()
                    .is_some_and(|d| self.store.successor(d.session_id).ok() == Some(session));
                if submit && !describing {
                    self.queue_with_edit(session);
                }
                session
            }
            Ok(Consolidation::Blocked) => {
                if !self.unconsolidated.contains(&id) {
                    self.unconsolidated.push(id);
                }
                id
            }
            Ok(Consolidation::None) => id,
            Err(e) => {
                eprintln!("quarter: could not consolidate short entries: {e}");
                id
            }
        }
    }

    /// Consolidates what had to wait for a request.
    pub(crate) fn consolidate_waiting(&mut self) {
        for id in std::mem::take(&mut self.unconsolidated) {
            self.consolidate(id);
        }
    }

    /// Queues a session with the rest of the edit it came from.
    fn queue_with_edit(&mut self, id: i64) {
        let ids = self.store.with_edit_siblings(&[id]).unwrap_or_else(|_| vec![id]);
        let _ = self.store.queue(&ids);
    }

    /// Refreshes the menu bar and (re)schedules the once-a-minute tick.
    fn after_state_change(&mut self, cx: &mut Context<Self>) {
        self.withdraw_reminder();
        self.follow_timer();
        self.refresh_tray();
        self.tick = self.tracker.state().running().map(|active| {
            cx.spawn(async move |this, cx| {
                loop {
                    // Sleep until the displayed H:MM value next changes.
                    let elapsed = (now_ms() - active.started_at).max(0);
                    let wait = MINUTE - elapsed % MINUTE + 50;
                    cx.background_executor().timer(Duration::from_millis(wait as u64)).await;
                    let alive = this.update(cx, |this, cx| {
                        this.refresh_tray();
                        cx.notify();
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
        });
        cx.notify();
    }

    fn refresh_tray(&mut self) {
        let status = match self.tracker.state() {
            TimerState::Running(active) => {
                let elapsed = format::hm(now_ms() - active.started_at);
                let task = self.task(active.task_id);
                let name = task.map_or("Unknown task", |t| t.name.as_str());
                TrayStatus {
                    title: Some(format!(" {} · {elapsed}", truncate(name, 22))),
                    detail: Some(match task {
                        Some(t) => format!("{} · {} · {elapsed}", t.name, t.project),
                        None => format!("Tracking · {elapsed}"),
                    }),
                    tracking: true,
                    open_task: self.open_current_task_label(),
                }
            }
            TimerState::Suspended { .. } => TrayStatus {
                title: Some(" Paused (sleep)".into()),
                detail: Some("Paused while the Mac was asleep".into()),
                tracking: true,
                open_task: None,
            },
            TimerState::Idle => TrayStatus::default(),
        };
        if crate::demo::enabled() {
            crate::demo::report_tray(&status);
        }
        self.integration.set_tracking(&status);
    }

    /// Text of the "open the running task" menu item, e.g. "Open Task in
    /// Teamwork"; `None` when idle or the running task has no web page.
    pub(crate) fn open_current_task_label(&self) -> Option<String> {
        let TimerState::Running(active) = self.tracker.state() else { return None };
        self.task_web_url(active.task_id)
            .and(self.provider.as_ref())
            .map(|p| format!("Open Task in {}", p.web_name()))
    }

    // ---- Tasks ---------------------------------------------------------------------

    /// The provider's web page for a task; `None` while it exists only
    /// locally, or when the provider has no web pages.
    pub fn task_web_url(&self, task: TaskId) -> Option<String> {
        let remote = self.store.task_remote_id(task).ok().flatten()?;
        self.provider.as_ref()?.task_url(&remote)
    }

    pub fn project_web_url(&self, project: ProjectId) -> Option<String> {
        let remote = self.store.project_remote_id(project).ok().flatten()?;
        self.provider.as_ref()?.project_url(&remote)
    }

    /// Opens the task in the browser; `false` if it has no web page.
    pub fn open_task_in_browser(&self, task: TaskId) -> bool {
        self.task_web_url(task).is_some_and(|url| open_in_browser(&url))
    }

    pub fn open_project_in_browser(&self, project: ProjectId) -> bool {
        self.project_web_url(project).is_some_and(|url| open_in_browser(&url))
    }

    /// Creates a task in `project`. It exists locally at once (so it can be
    /// timed offline) and is pushed to the provider in the background.
    pub fn create_task(
        &mut self,
        project: ProjectId,
        name: &str,
        start: bool,
        cx: &mut Context<Self>,
    ) -> Option<TaskId> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let local = self.catalog.is_local_project(project);
        let provider = if local { LOCAL_PROVIDER } else { self.provider_key() };
        let id = match self.store.create_local_task(provider, project, name) {
            Ok(id) => id,
            Err(e) => {
                eprintln!("quarter: could not create task: {e}");
                return None;
            }
        };
        self.reload_catalog();
        if start {
            self.start(id, cx);
        }
        if !local {
            self.push_pending_tasks(cx);
        }
        cx.notify();
        Some(id)
    }

    pub fn is_local_task(&self, id: TaskId) -> bool {
        self.task(id).is_some_and(|t| self.catalog.is_local_project(t.project_id))
    }

    pub fn can_create_local_project(&self) -> bool {
        self.provider_key() == LOCAL_PROVIDER
    }

    pub fn create_local_project(
        &mut self,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Result<ProjectId, String> {
        if !self.can_create_local_project() {
            return Err(
                "Switch the provider to Local in Settings to create a local project.".into()
            );
        }
        let id = self.store.create_local_project(name).map_err(|e| e.to_string())?;
        self.reload_catalog();
        cx.notify();
        Ok(id)
    }

    pub fn change_local_item(
        &mut self,
        item: LocalItem,
        name: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if name.is_none()
            && self.state().task_id().and_then(|id| self.task(id)).is_some_and(|t| match item {
                LocalItem::Project(id) => t.project_id == id,
                LocalItem::Task(id) => t.id == id,
            })
        {
            return Err("Stop the timer before archiving this item.".into());
        }
        if !self.store.change_local_item(item, name).map_err(|e| e.to_string())? {
            return Err("This item is no longer available.".into());
        }
        self.reload_catalog();
        cx.notify();
        Ok(())
    }

    // ---- Review ----------------------------------------------------------------------

    /// Saves edited entries, all or none. `Err` has the one that can't be
    /// edited right now (a request for it is in flight). An edit of a sent
    /// session is staged until submitted, or sent straight away with
    /// auto-submit on.
    pub fn save_entries(
        &mut self,
        edits: &[EntryEdit],
        cx: &mut Context<Self>,
    ) -> Result<(), Option<i64>> {
        let result = match self.store.edit_entries(edits, self.settings.auto_submit) {
            Ok(None) => Ok(()),
            Ok(refused) => Err(refused),
            Err(e) => {
                eprintln!("quarter: could not save entries: {e}");
                Err(None)
            }
        };
        self.reload_sessions();
        if result.is_ok() {
            self.pump_outbox(cx);
        }
        cx.notify();
        result
    }

    /// Moves an entry to another task, with the other values of the editor, as
    /// one time edit. Returns the id of the entry that takes its place.
    pub(crate) fn move_entry(
        &mut self,
        to: TaskId,
        values: &EntryEdit,
        summary: &str,
        cx: &mut Context<Self>,
    ) -> Result<i64, String> {
        let release = self.settings.auto_submit;
        let result = self.store.move_entry(to, values, summary, now_ms(), release);
        self.reload_sessions();
        self.reload_catalog();
        self.pump_outbox(cx);
        cx.notify();
        match result {
            Ok(Some(id)) => Ok(id),
            Ok(None) if self.store.task_exists(to).unwrap_or(true) => {
                Err("This entry can't be edited right now".into())
            }
            Ok(None) => Err("The chosen task is gone. Choose another".into()),
            Err(e) => Err(format!("Could not save the entry: {e}")),
        }
    }

    /// Adds an entry that was not recorded: a draft like a recorded one, or
    /// queued straight away with auto-submit on. Returns its id.
    pub fn add_entry(
        &mut self,
        entry: &ManualEntry,
        cx: &mut Context<Self>,
    ) -> Result<i64, String> {
        let catalog = self.catalog.clone();
        let label = catalog.task(entry.task_id).map(|t| TaskLabel {
            name: &t.name,
            project: &t.project,
            client: &t.client,
        });
        let new = NewSessions {
            auto_submit: self.settings.auto_submit,
            ..NewSessions::drafts(self.settings.provider.key())
        };
        let id = self
            .store
            .add_entry(entry, label, new)
            .map_err(|e| format!("Could not save the entry: {e}"))?;
        self.reload_sessions();
        self.reload_catalog();
        self.pump_outbox(cx);
        cx.notify();
        Ok(id)
    }

    /// Logs a session as billable or not. Same rules as
    /// [`AppModel::save_entries`].
    pub fn set_billable(&mut self, id: i64, billable: bool, cx: &mut Context<Self>) -> bool {
        let release = self.settings.auto_submit;
        let ok = self.store.set_billable(id, billable, release).unwrap_or(false);
        self.reload_sessions();
        if ok {
            self.pump_outbox(cx);
        }
        cx.notify();
        ok
    }

    /// Asks for a description of a session that just ended. The palette
    /// shows the prompt: an open palette switches to it, otherwise one is
    /// opened (deferred, because the palette may be mid-update right now).
    fn request_description(
        &mut self,
        id: i64,
        session: &quarter_core::Session,
        cx: &mut Context<Self>,
    ) {
        // Only one prompt at a time; an unanswered one counts as skipped.
        self.finish_describe(None, cx);
        let task = self.catalog.task(session.task_id);
        self.describe = Some(DescribeRequest {
            session_id: id,
            task_name: task.map_or_else(|| "Unknown task".into(), |t| t.name.clone()),
            project: task.map_or_else(String::new, |t| t.project.clone()),
            actual_ms: session.actual_ms,
            queue_after: self.settings.auto_submit
                && !task.is_some_and(|t| self.catalog.is_local_project(t.project_id)),
        });
        cx.defer(|cx| {
            let model = model(cx);
            model.update(cx, |m, cx| {
                if m.describe.is_some() && !m.palette_window_alive(cx) {
                    m.open_palette(cx);
                }
            });
        });
    }

    /// Ends the description prompt: saves `note` if one was typed and, with
    /// auto-submit on, queues the session.
    pub fn finish_describe(&mut self, note: Option<&str>, cx: &mut Context<Self>) {
        let Some(req) = self.describe.take() else {
            return;
        };
        // It may have been consolidated while the prompt was open.
        let id = self.store.successor(req.session_id).unwrap_or(req.session_id);
        if let Some(note) = note.map(str::trim).filter(|n| !n.is_empty())
            && let Err(e) = self.store.add_note(id, note)
        {
            eprintln!("quarter: could not save description: {e}");
        }
        if req.queue_after {
            self.queue_with_edit(id);
            self.pump_outbox(cx);
        }
        self.reload_sessions();
        cx.notify();
    }

    /// Queues sessions for submission and starts sending. A session from a
    /// time edit brings the rest of that edit with it, so an edit never goes
    /// out half-done.
    pub fn submit(&mut self, ids: &[i64], cx: &mut Context<Self>) {
        let ids = self.store.with_edit_siblings(ids).unwrap_or_else(|_| ids.to_vec());
        let _ = self.store.queue(&ids);
        self.reload_sessions();
        self.pump_outbox(cx);
        cx.notify();
    }

    /// Drops a pending change to a sent session, putting back what the
    /// provider has. Returns `false` if there is nothing to revert to.
    pub fn revert(&mut self, id: i64, cx: &mut Context<Self>) -> bool {
        let ok = self.store.revert(id).unwrap_or(false);
        self.reload_sessions();
        // It goes out again if the last update may have landed.
        self.pump_outbox(cx);
        cx.notify();
        ok
    }

    pub fn unqueue(&mut self, ids: &[i64], cx: &mut Context<Self>) {
        let _ = self.store.unqueue(ids);
        self.reload_sessions();
        // A deletion may have been waiting for one of them.
        self.pump_outbox(cx);
        cx.notify();
    }

    /// Discards sessions; sent ones are marked for deletion from the
    /// provider (deleted straight away with auto-submit on).
    pub fn discard(&mut self, ids: &[i64], cx: &mut Context<Self>) {
        let _ = self.store.discard(ids, self.settings.auto_submit);
        self.reload_sessions();
        self.pump_outbox(cx);
        cx.notify();
    }

    /// Restores discarded sessions, or keeps sent ones whose deletion has not
    /// gone out (re-sent as an update).
    pub fn restore(&mut self, ids: &[i64], cx: &mut Context<Self>) {
        let _ = self.store.restore(ids, self.settings.auto_submit);
        self.reload_sessions();
        self.pump_outbox(cx);
        cx.notify();
    }

    /// Ends a conflict the way chosen. `false`: it is no longer as `shown`,
    /// and nothing changed.
    pub fn resolve_conflict(
        &mut self,
        shown: &Conflict,
        keep: Keep,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        let release = self.settings.auto_submit;
        let result = self.store.resolve_conflict(shown, keep, release, now_ms());
        self.reload_sessions();
        // Also when nothing was chosen to send: deletions of the same edit may
        // have waited for this.
        self.pump_outbox(cx);
        cx.notify();
        result.map_err(|e| e.to_string())
    }

    /// The provider's name, for text about what is there.
    pub(crate) fn web_name(&self) -> &'static str {
        self.provider.as_ref().map_or("the provider", |p| p.web_name())
    }

    // ---- Settings ----------------------------------------------------------------------

    /// Change (`Some(key)`), unbind (`Some("")`) or revert (`None`) one shortcut slot.
    /// Returns the confirmation to show, or the reason it was refused.
    pub fn set_shortcut(
        &mut self,
        id: &str,
        slot: usize,
        key: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        use crate::keymap::{self, GLOBAL_PALETTE, Keymap};
        let cur = cx.global::<Keymap>();
        let mut km = Keymap {
            overrides: cur.overrides.clone(),
            hotkey: cur.hotkey.clone(),
            hotkey_error: cur.hotkey_error.clone(),
        };
        let change = keymap::plan_change(&km, id, slot, key)?;
        let previous_hotkey = km.hotkey.clone();
        let is_global = id == GLOBAL_PALETTE;
        km.overrides = change.overrides;
        if is_global {
            km.hotkey = change.hotkey;
            self.integration
                .set_palette_hotkey(&km.hotkey)
                .map_err(|_| keymap::hotkey_refusal(&km.hotkey))?;
            km.hotkey_error = None;
        }
        if let Err(e) = self
            .store
            .set_setting("keymap.overrides", &km.overrides.to_json())
            .and_then(|_| self.store.set_setting("hotkey.palette", &km.hotkey))
        {
            if is_global {
                // Keep the live hotkey in step with what is stored.
                let _ = self.integration.set_palette_hotkey(&previous_hotkey);
            }
            return Err(format!("could not save shortcuts: {e}"));
        }
        cx.set_global(km);
        keymap::apply(cx);
        cx.notify();
        Ok(change.message)
    }

    /// Drop every override and put the global hotkey back to its default.
    /// `Ok(Some(text))` means the defaults are restored but macOS refused the
    /// default hotkey, so the previous one was kept; show `text` as an error.
    pub fn restore_default_shortcuts(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<Option<String>, String> {
        use crate::keymap::{self, GLOBAL_DEFAULT, Keymap};
        let cur = cx.global::<Keymap>();
        let current = Keymap {
            overrides: cur.overrides.clone(),
            hotkey: cur.hotkey.clone(),
            hotkey_error: cur.hotkey_error.clone(),
        };
        let accepted = match self.integration.set_palette_hotkey(GLOBAL_DEFAULT) {
            Ok(()) => true,
            Err(raw) => {
                // The old hotkey stays registered when a new one is refused.
                eprintln!("quarter: global hotkey unavailable: {raw}");
                false
            }
        };
        let (km, warning) = keymap::plan_restore(&current, accepted);
        self.store
            .set_setting("keymap.overrides", &km.overrides.to_json())
            .and_then(|_| self.store.set_setting("hotkey.palette", &km.hotkey))
            .map_err(|e| format!("could not save shortcuts: {e}"))?;
        cx.set_global(km);
        keymap::apply(cx);
        cx.notify();
        Ok(warning)
    }

    /// Saves settings (and the API key, if one was entered), rebuilds the
    /// provider and resyncs. Switching provider stops a running timer first
    /// so its session is filed under the provider it was started with.
    pub fn apply_settings(
        &mut self,
        new: Settings,
        api_key: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some(key) = api_key.filter(|k| !k.trim().is_empty()) {
            let account = settings::teamwork_account(&new.teamwork_site).ok_or_else(|| {
                format!("“{}” is not a valid Teamwork site", new.teamwork_site.trim())
            })?;
            secrets::set(&account, key.trim())?;
        }
        if new.provider != self.settings.provider && self.tracker.state().task_id().is_some() {
            self.stop(cx);
        }
        new.save(&mut self.store).map_err(|e| format!("could not save settings: {e}"))?;
        let provider_changed = new.provider != self.settings.provider
            || new.teamwork_site != self.settings.teamwork_site;
        let updates_changed = new.auto_update != self.settings.auto_update;
        if provider_changed || !new.collecting_context() || !new.context_timeline {
            // Its suggestion ids belong to the old provider.
            self.flush_context();
        }
        self.tracker.set_config(TrackerConfig { rounding: new.rounding, ..*self.tracker.config() });
        if new.week_starts_monday != self.settings.week_starts_monday {
            // Keep showing the week around the same days under the new start.
            self.history_week =
                self.history_week.map(|w| week_start(w + 24 * HOUR, new.week_starts_monday));
        }
        self.settings = new;
        self.rebuild_ai();
        if provider_changed {
            self.reset_reminders();
            self.review.forget_answers();
        }
        self.sync_context(cx);
        if self.settings.context_enabled
            && (self.settings.remind_enabled || self.settings.remind_switch_enabled)
        {
            // macOS prompts only the first time.
            quarter_platform::notify::request_permission();
        }
        // Results of in-flight syncs for the old provider are dropped.
        self.work.reset_for_new_provider();
        match settings::build_provider(&self.settings, &crate::keymap::settings_token()) {
            Ok(p) => {
                self.provider = p;
                self.sync_state = SyncState::Idle;
            }
            Err(msg) => {
                self.provider = None;
                self.sync_state = SyncState::NeedsSetup(msg);
            }
        }
        if provider_changed {
            self.signed_in_as = None;
            self.last_synced = None;
            self.loading_projects.clear();
        }
        if updates_changed {
            self.schedule_update_checks(true, cx);
        }
        self.reload_catalog();
        self.reload_sessions();
        self.sync_all(cx);
        cx.notify();
        Ok(())
    }

    // ---- Windows ---------------------------------------------------------------

    pub fn handle_event(&mut self, event: PlatformEvent, cx: &mut Context<Self>) {
        match event {
            PlatformEvent::BusyChanged(busy) => self.integration.set_busy(busy),
            PlatformEvent::AccessibilityChanged => {
                self.integration.refresh_animation();
                crate::motion::refresh_reduced(cx);
            }
            PlatformEvent::TogglePalette => {
                if self.palette_window_alive(cx) || self.opening.contains(&OpeningWindow::Palette) {
                    self.close_palette(cx);
                } else if self.palette_soon.is_none() {
                    let wait = self.try_from_setup(true, cx);
                    if wait.is_zero() {
                        self.open_palette(cx);
                        return;
                    }
                    self.palette_soon = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(wait).await;
                        let _ = this.update(cx, |m, cx| {
                            m.palette_soon = None;
                            m.open_palette(cx);
                        });
                    }));
                }
            }
            PlatformEvent::OpenPalette => {
                self.try_from_setup(false, cx);
                self.open_palette(cx);
            }
            PlatformEvent::StopTimer => self.stop(cx),
            PlatformEvent::OpenCurrentTask => {
                if let TimerState::Running(active) = self.tracker.state() {
                    self.open_task_in_browser(active.task_id);
                }
            }
            PlatformEvent::ShowHistory => self.open_history(cx),
            PlatformEvent::ShowSettings => self.open_settings(cx),
            PlatformEvent::ImportEmail => self.open_email(None, cx),
            PlatformEvent::UpdateMenu => {
                let ready = matches!(self.updater.state, crate::update::UpdateState::Ready { .. });
                if !(ready && (self.settings_hold(Leave::Update, cx) || self.review_hold(cx))) {
                    self.update_menu_chosen(cx);
                }
            }
            PlatformEvent::Quit => {
                if self.settings_hold(Leave::Quit, cx) || self.review_hold(cx) {
                    return;
                }
                // Changes to sent entries that were never submitted would be
                // easy to forget: the first Quit shows them instead.
                let pending = self.store.unsubmitted_changes(self.provider_key()).unwrap_or(0);
                let now = now_ms();
                if pending > 0 && !self.quit_warned_at.is_some_and(|t| now - t < QUIT_AGAIN_MS) {
                    self.quit_warned_at = Some(now);
                    self.reload_sessions();
                    self.open_history(cx);
                    cx.notify();
                    return;
                }
                self.flush_context();
                self.withdraw_reminder();
                self.install_pending_update();
                cx.quit()
            }
            PlatformEvent::WillSleep => {
                self.record_activity(now_ms(), quarter_core::context::Activity::Away);
                self.end_stretch();
                self.integration.set_sleeping(true);
                self.sleep(cx);
            }
            PlatformEvent::DidWake => {
                self.integration.set_sleeping(false);
                self.wake(cx);
            }
        }
    }

    pub fn palette_handle(&self) -> Option<WindowHandle<PaletteView>> {
        self.palette
    }

    pub fn palette_alive(&mut self, cx: &mut Context<Self>) -> bool {
        self.palette_window_alive(cx)
    }

    pub fn close_history(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.history.take() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }

    fn palette_window_alive(&mut self, cx: &mut Context<Self>) -> bool {
        let alive = self.palette.is_some_and(|h| h.update(cx, |_, _, _| ()).is_ok());
        if !alive {
            self.palette = None;
        }
        alive
    }

    pub fn open_palette(&mut self, cx: &mut Context<Self>) {
        self.open_palette_with(None, cx);
    }

    /// Opens the picker for a reminder, in place of one that is open.
    pub(crate) fn open_palette_for(&mut self, request: PickerRequest, cx: &mut Context<Self>) {
        // Closing a description prompt skips it.
        self.finish_describe(None, cx);
        self.close_palette(cx);
        self.open_palette_with(Some(request), cx);
    }

    /// Asks for the task of an entry in the picker: one added by hand, or with
    /// `changing` one that has a task. The answer goes to Review Time through
    /// [`Self::entry_task`]. Tasks are fetched however recent the cache is, as
    /// the one wanted may just have been created.
    pub(crate) fn pick_entry_task(&mut self, changing: bool, cx: &mut Context<Self>) {
        self.refresh_catalog(cx);
        self.open_palette_for(PickerRequest::Entry, cx);
        self.picking_entry_task = true;
        self.changing_entry_task = changing;
    }

    pub(crate) fn entry_task_chosen(&mut self, task: TaskId, cx: &mut Context<Self>) {
        self.picking_entry_task = false;
        self.entry_task = Some(task);
        self.open_history(cx);
        cx.notify();
    }

    pub(crate) fn entry_task_dismissed(&mut self, cx: &mut Context<Self>) {
        self.picking_entry_task = false;
        cx.notify();
    }

    fn open_palette_with(&mut self, request: Option<PickerRequest>, cx: &mut Context<Self>) {
        self.palette_soon = None;
        if self.opening.contains(&OpeningWindow::Palette) {
            return;
        }
        if self.palette_window_alive(cx) {
            // Never create a second palette; just bring the existing one forward.
            if let Some(handle) = self.palette {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }
            return;
        }
        self.sync_if_stale(cx);
        self.poke_context();
        let opened_at = Instant::now();
        let size = size(px(640.), px(424.));
        let bounds = cx
            .primary_display()
            .map(|d| {
                let b = d.bounds();
                // Horizontally centred, upper third — where Spotlight/Raycast sit.
                let origin =
                    point(b.center().x - size.width / 2., b.origin.y + b.size.height * 0.22);
                Bounds::new(origin, size)
            })
            .unwrap_or_else(|| Bounds::centered(None, size, cx));
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: true,
            show: true,
            // PopUp = non-activating NSPanel at pop-up level: it takes keyboard
            // focus without activating the app, so the previously focused app
            // stays frontmost and regains focus when the panel closes.
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            // Blur whatever is behind the palette, like Spotlight. The
            // palette paints translucent fills over it (`palette::glass`).
            // In the web demo the page does the blurring (website/src/mac.css).
            #[cfg(any(target_os = "macos", target_family = "wasm"))]
            window_background: gpui::WindowBackgroundAppearance::Blurred,
            ..Default::default()
        };
        let model = cx.entity();
        let bench = self.bench;
        self.opening.push(OpeningWindow::Palette);
        // Opening a window renders it, and rendering reads this model, which is
        // locked while we are inside its update — so open it right after.
        cx.defer(move |cx| {
            let view_model = model.clone();
            let opening = cx.open_window(options, move |window, cx| {
                // The picker opens and redraws too often to always pay for it.
                if crate::a11y::voice_over_running() {
                    crate::a11y::wake_panel(window, cx);
                }
                cx.new(|cx| PaletteView::new(view_model, request, opened_at, bench, window, cx))
            });
            when_open(opening, cx, move |result, cx| match result {
                Ok(handle) => {
                    let wanted = model.update(cx, |m, _| {
                        let wanted = m.finish_opening(OpeningWindow::Palette);
                        if wanted {
                            m.palette = Some(handle);
                        }
                        wanted
                    });
                    if !wanted {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                    Self::tried_from_setup(&model, true, cx);
                }
                Err(e) => {
                    model.update(cx, |m, _| m.finish_opening(OpeningWindow::Palette));
                    eprintln!("quarter: failed to open palette: {e}");
                    Self::tried_from_setup(&model, false, cx);
                }
            });
        });
    }

    pub fn close_palette(&mut self, cx: &mut Context<Self>) {
        // One still opening closes itself when it finds it is no longer wanted.
        self.opening.retain(|w| *w != OpeningWindow::Palette);
        if let Some(handle) = self.palette.take() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }

    pub fn open_history(&mut self, cx: &mut Context<Self>) {
        self.close_palette(cx);
        self.refresh_shown_week(cx);
        if self.opening.contains(&OpeningWindow::History) {
            return;
        }
        if let Some(handle) = self.history
            && handle.update(cx, |_, window, _| window.activate_window()).is_ok()
        {
            cx.activate(true);
            return;
        }
        self.review.refresh();
        // QUARTER_HISTORY_WIDTH lets visual checks open the window at other widths.
        let width = std::env::var("QUARTER_HISTORY_WIDTH")
            .ok()
            .and_then(|w| w.parse::<f32>().ok())
            .unwrap_or(900.);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(width.max(560.)), px(560.)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("Review Time".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(12.), px(12.))),
            }),
            focus: true,
            show: true,
            kind: WindowKind::Normal,
            is_minimizable: true,
            window_min_size: Some(size(px(560.), px(320.))),
            ..Default::default()
        };
        let model = cx.entity();
        self.opening.push(OpeningWindow::History);
        cx.defer(move |cx| {
            // Activate first: a window made key while the app is inactive takes
            // a fragile AppKit path (spurious key-status events).
            cx.activate(true);
            let view_model = model.clone();
            let opening = open_titled(cx, options, move |window, cx| {
                cx.new(|cx| HistoryView::new(view_model, window, cx))
            });
            when_open(opening, cx, move |result, cx| match result {
                Ok(handle) => {
                    model.update(cx, |m, _| {
                        m.finish_opening(OpeningWindow::History);
                        m.history = Some(handle);
                        m.sync_dock();
                    });
                    // Accessory apps are not activated automatically.
                    cx.activate(true);
                }
                Err(e) => {
                    model.update(cx, |m, _| m.finish_opening(OpeningWindow::History));
                    eprintln!("quarter: failed to open history: {e}");
                }
            });
        });
    }

    /// Opens the task window (comments, complete). One at a time: opening
    /// another task switches the open window to it.
    pub fn open_task(&mut self, task: TaskId, cx: &mut Context<Self>) {
        self.close_palette(cx);
        if self.opening.contains(&OpeningWindow::Task) {
            return;
        }
        if let Some(handle) = self.task_window
            && handle
                .update(cx, |view, window, cx| {
                    view.switch_task(task, window, cx);
                    window.activate_window();
                })
                .is_ok()
        {
            cx.activate(true);
            return;
        }
        let title = self.task_label(task).0;
        let options = aux_window_options(&title, size(px(560.), px(620.)), cx);
        let model = cx.entity();
        self.opening.push(OpeningWindow::Task);
        cx.defer(move |cx| {
            // Activate first: a window made key while the app is inactive takes
            // a fragile AppKit path (spurious key-status events).
            cx.activate(true);
            let view_model = model.clone();
            let opening = open_titled(cx, options, move |window, cx| {
                cx.new(|cx| TaskView::new(view_model, task, window, cx))
            });
            when_open(opening, cx, move |result, cx| match result {
                Ok(handle) => {
                    model.update(cx, |m, _| {
                        m.finish_opening(OpeningWindow::Task);
                        m.task_window = Some(handle);
                        m.sync_dock();
                    });
                    cx.activate(true);
                }
                Err(e) => {
                    model.update(cx, |m, _| m.finish_opening(OpeningWindow::Task));
                    eprintln!("quarter: failed to open task: {e}");
                }
            });
        });
    }

    /// Opens "New Task from Email" (or brings it to the front).
    pub fn open_email(&mut self, path: Option<std::path::PathBuf>, cx: &mut Context<Self>) {
        self.close_palette(cx);
        if self.opening.contains(&OpeningWindow::Email) {
            return;
        }
        if let Some(handle) = self.email_window
            && handle
                .update(cx, |view, window, cx| {
                    if let Some(p) = path.clone() {
                        view.load_path(p, window, cx);
                    }
                    window.activate_window()
                })
                .is_ok()
        {
            cx.activate(true);
            return;
        }
        let options = aux_window_options("New Task from Email", size(px(620.), px(680.)), cx);
        let model = cx.entity();
        self.opening.push(OpeningWindow::Email);
        cx.defer(move |cx| {
            // Activate first: a window made key while the app is inactive takes
            // a fragile AppKit path (spurious key-status events).
            cx.activate(true);
            let view_model = model.clone();
            let opening = open_titled(cx, options, move |window, cx| {
                cx.new(|cx| EmailView::new(view_model, window, cx))
            });
            when_open(opening, cx, move |result, cx| match result {
                Ok(handle) => {
                    model.update(cx, |m, _| {
                        m.finish_opening(OpeningWindow::Email);
                        m.email_window = Some(handle);
                        m.sync_dock();
                    });
                    if let Some(p) = path {
                        let _ = handle.update(cx, |v, window, cx| v.load_path(p, window, cx));
                    }
                    cx.activate(true);
                }
                Err(e) => {
                    model.update(cx, |m, _| m.finish_opening(OpeningWindow::Email));
                    eprintln!("quarter: failed to open email import: {e}");
                }
            });
        });
    }

    pub fn email_window_closed(&mut self, cx: &mut Context<Self>) {
        self.email_window = None;
        self.hide_if_no_windows(cx);
    }

    pub fn task_window_closed(&mut self, cx: &mut Context<Self>) {
        self.task_window = None;
        self.hide_if_no_windows(cx);
    }

    pub fn history_closed(&mut self, cx: &mut Context<Self>) {
        self.history = None;
        self.history_week = None;
        self.reload_sessions();
        self.hide_if_no_windows(cx);
    }

    pub(crate) fn open_whats_new(&mut self, cx: &mut Context<Self>) {
        if self.opening.contains(&OpeningWindow::WhatsNew) {
            return;
        }
        if let Some(handle) = self.whats_new
            && handle.update(cx, |_, window, _| window.activate_window()).is_ok()
        {
            cx.activate(true);
            return;
        }
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(600.), px(640.)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("What’s New in Quarter".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(12.), px(12.))),
            }),
            focus: true,
            show: true,
            is_minimizable: true,
            window_min_size: Some(size(px(420.), px(320.))),
            ..Default::default()
        };
        let model = cx.entity();
        self.opening.push(OpeningWindow::WhatsNew);
        cx.defer(move |cx| {
            cx.activate(true);
            let view_model = model.clone();
            let opening = open_titled(cx, options, move |window, cx| {
                cx.new(|cx| crate::whats_new::WhatsNewView::new(view_model, window, cx))
            });
            when_open(opening, cx, move |result, cx| {
                model.update(cx, |m, _| {
                    m.finish_opening(OpeningWindow::WhatsNew);
                    match result {
                        Ok(handle) => {
                            m.whats_new = Some(handle);
                            if let Err(e) = m.store.set_setting(
                                crate::whats_new::LAST_VERSION,
                                env!("CARGO_PKG_VERSION"),
                            ) {
                                eprintln!("quarter: could not remember release notes: {e}");
                            }
                        }
                        Err(e) => eprintln!("quarter: failed to open release notes: {e}"),
                    }
                    m.sync_dock();
                });
            });
        });
    }

    pub(crate) fn whats_new_closed(&mut self, cx: &mut Context<Self>) {
        self.whats_new = None;
        self.hide_if_no_windows(cx);
    }

    pub fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.close_palette(cx);
        if self.opening.contains(&OpeningWindow::Settings) || self.show_onboarding(cx) {
            return;
        }
        if let Some(handle) = self.settings_window
            && handle.update(cx, |_, window, _| window.activate_window()).is_ok()
        {
            cx.activate(true);
            return;
        }
        // `centered` keeps it within the display's usable area. The rows scroll,
        // so a short window still shows Save.
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(600.), px(760.)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("Settings".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(12.), px(12.))),
            }),
            focus: true,
            show: true,
            kind: WindowKind::Normal,
            is_minimizable: true,
            window_min_size: Some(size(px(600.), px(320.))),
            ..Default::default()
        };
        let model = cx.entity();
        self.opening.push(OpeningWindow::Settings);
        cx.defer(move |cx| {
            // Activate first: a window made key while the app is inactive takes
            // a fragile AppKit path (spurious key-status events).
            cx.activate(true);
            let view_model = model.clone();
            let opening = open_titled(cx, options, move |window, cx| {
                cx.new(|cx| SettingsView::new(view_model, window, cx))
            });
            when_open(opening, cx, move |result, cx| match result {
                Ok(handle) => {
                    model.update(cx, |m, _| {
                        m.finish_opening(OpeningWindow::Settings);
                        m.settings_window = Some(handle);
                        m.sync_dock();
                    });
                    cx.activate(true);
                }
                Err(e) => {
                    model.update(cx, |m, _| m.finish_opening(OpeningWindow::Settings));
                    eprintln!("quarter: failed to open settings: {e}");
                }
            });
        });
    }

    /// Whether Settings has unsaved changes and asks about them first. It goes
    /// on with `leave` by itself once they are saved or discarded.
    fn settings_hold(&mut self, leave: Leave, cx: &mut Context<Self>) -> bool {
        let held = self.settings_window.is_some_and(|handle| {
            handle
                .update(cx, |view, window, cx| {
                    let held = view.hold(leave, window, cx);
                    if held {
                        window.activate_window();
                    }
                    held
                })
                .unwrap_or(false)
        });
        if held {
            cx.activate(true);
        }
        held
    }

    /// Whether Review Time has changes that were never saved, and shows them
    /// first. Asking again soon after goes on without them.
    fn review_hold(&mut self, cx: &mut Context<Self>) -> bool {
        let held = self.history.is_some_and(|handle| {
            handle
                .update(cx, |view, window, cx| {
                    // Not to read this model, which is locked here.
                    let held = view.warn_unsaved("Quit", cx);
                    if held {
                        window.activate_window();
                    }
                    held
                })
                .unwrap_or(false)
        });
        if held {
            cx.activate(true);
        }
        held
    }

    pub fn settings_closed(&mut self, cx: &mut Context<Self>) {
        self.settings_window = None;
        self.hide_if_no_windows(cx);
    }

    /// Brings first-launch setup to the front if it is open or opening. It
    /// edits the same settings as the Settings window, so only one of them
    /// is open at a time.
    fn show_onboarding(&mut self, cx: &mut Context<Self>) -> bool {
        if self.opening.contains(&OpeningWindow::Onboarding) {
            return true;
        }
        let shown = self.onboarding.is_some_and(|handle| {
            handle.update(cx, |_, window, _| window.activate_window()).is_ok()
        });
        if shown {
            cx.activate(true);
        }
        shown
    }

    /// Opens first-launch setup in place of Settings.
    pub fn open_onboarding(&mut self, cx: &mut Context<Self>) {
        self.close_palette(cx);
        if self.show_onboarding(cx) {
            return;
        }
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(560.), px(620.)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("Welcome to Quarter".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(12.), px(12.))),
            }),
            focus: true,
            show: true,
            kind: WindowKind::Normal,
            is_resizable: false,
            is_minimizable: true,
            ..Default::default()
        };
        let model = cx.entity();
        self.opening.push(OpeningWindow::Onboarding);
        cx.defer(move |cx| {
            // Activate first: a window made key while the app is inactive takes
            // a fragile AppKit path (spurious key-status events).
            cx.activate(true);
            if let Some(settings) = model.read(cx).settings_window {
                let held = settings.update(cx, |view, window, cx| {
                    let held = view.hold(Leave::Setup, window, cx);
                    if !held {
                        window.remove_window();
                    }
                    held
                });
                if held.unwrap_or(false) {
                    // Setup opens once the unsaved changes are dealt with.
                    model.update(cx, |m, _| m.finish_opening(OpeningWindow::Onboarding));
                    return;
                }
            }
            let view_model = model.clone();
            let opening = open_titled(cx, options, move |window, cx| {
                cx.new(|cx| OnboardingView::new(view_model, window, cx))
            });
            when_open(opening, cx, move |result, cx| match result {
                Ok(handle) => {
                    model.update(cx, |m, _| {
                        m.finish_opening(OpeningWindow::Onboarding);
                        m.onboarding = Some(handle);
                        m.sync_dock();
                    });
                    cx.activate(true);
                }
                Err(e) => {
                    model.update(cx, |m, _| m.finish_opening(OpeningWindow::Onboarding));
                    eprintln!("quarter: failed to open setup: {e}");
                }
            });
        });
    }

    /// The picker was asked for, by its shortcut or from the menu bar. On its
    /// last step setup asks for just that, and may want to be seen first: this
    /// returns for how long.
    fn try_from_setup(&mut self, by_shortcut: bool, cx: &mut Context<Self>) -> Duration {
        self.onboarding
            .and_then(|handle| handle.update(cx, |view, _, cx| view.trying(by_shortcut, cx)).ok())
            .unwrap_or_default()
    }

    /// The picker opened, or failed to. Setup reads the model, so this must
    /// run outside its updates.
    fn tried_from_setup(model: &Entity<Self>, opened: bool, cx: &mut App) {
        if let Some(handle) = model.read(cx).onboarding {
            let _ = handle.update(cx, |view, window, cx| view.tried(opened, window, cx));
        }
    }

    pub fn onboarding_closed(&mut self, cx: &mut Context<Self>) {
        self.onboarding = None;
        // Without a menu bar item the picker is the way in.
        if !cfg!(target_os = "macos") && !self.has_normal_window() {
            self.open_palette(cx);
        }
        self.hide_if_no_windows(cx);
    }

    /// First-launch setup is done and no longer opens by itself.
    pub fn finish_onboarding(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        self.store
            .set_setting(crate::onboarding::COMPLETED, "1")
            .map_err(|e| format!("could not save: {e}"))?;
        cx.notify();
        Ok(())
    }

    /// Return focus to whatever app was active before, unless another of our
    /// normal windows is still open or the palette (which never activated
    /// us) is up.
    pub(crate) fn hide_if_no_windows(&mut self, cx: &mut Context<Self>) {
        let palette =
            self.palette_window_alive(cx) || self.opening.contains(&OpeningWindow::Palette);
        // Leaving the Dock deactivates the app, which would take the keyboard
        // from the palette and so dismiss it.
        self.hide_after_palette = palette && !self.has_normal_window();
        if self.hide_after_palette {
            return;
        }
        self.sync_dock();
        if !self.has_normal_window() {
            cx.hide();
        }
    }

    pub(crate) fn palette_closed(&mut self, cx: &mut Context<Self>) {
        if self.hide_after_palette {
            self.hide_if_no_windows(cx);
        }
    }

    /// Whether the window was still wanted (see [`Self::opening`]).
    fn finish_opening(&mut self, window: OpeningWindow) -> bool {
        let before = self.opening.len();
        self.opening.retain(|w| *w != window);
        self.opening.len() != before
    }

    fn has_normal_window(&self) -> bool {
        self.opening.iter().any(|w| *w != OpeningWindow::Palette)
            || self.history.is_some()
            || self.settings_window.is_some()
            || self.task_window.is_some()
            || self.email_window.is_some()
            || self.onboarding.is_some()
            || self.whats_new.is_some()
    }

    /// Show the Dock icon (and a Cmd-Tab entry) only while a normal window is
    /// open, so minimized windows have somewhere to go and can be reached
    /// again. The menu bar item is the app's home the rest of the time.
    fn sync_dock(&self) {
        if self.has_normal_window() {
            quarter_platform::show_in_dock();
        } else {
            quarter_platform::hide_from_dock();
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum OpeningWindow {
    WhatsNew,
    Palette,
    History,
    Task,
    Email,
    Settings,
    Onboarding,
}

/// Runs `done` once a window is open or has failed to.
fn when_open<V: 'static>(
    opening: Task<anyhow::Result<WindowHandle<V>>>,
    cx: &mut App,
    done: impl FnOnce(anyhow::Result<WindowHandle<V>>, &mut App) + 'static,
) {
    cx.spawn(async move |cx| {
        let result = opening.await;
        cx.update(|cx| done(result, cx));
    })
    .detach();
}

/// `cx.open_window` that also applies the titlebar title once the window is
/// open: gpui on Linux ignores it at creation, and the website demo
/// lists windows by title.
fn open_titled<V: 'static + gpui::Render>(
    cx: &mut App,
    options: WindowOptions,
    build: impl FnOnce(&mut gpui::Window, &mut App) -> Entity<V> + 'static,
) -> Task<anyhow::Result<WindowHandle<V>>> {
    let title = options.titlebar.as_ref().and_then(|t| t.title.clone());
    cx.open_window(options, move |window, cx| {
        if let Some(title) = &title {
            window.set_window_title(title);
        }
        crate::a11y::wake(window);
        build(window, cx)
    })
}

/// Options for a normal, resizable secondary window (task, email import).
pub(crate) fn aux_window_options(
    title: &str,
    initial: gpui::Size<gpui::Pixels>,
    cx: &App,
) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, initial, cx))),
        titlebar: Some(TitlebarOptions {
            title: Some(title.to_string().into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(12.), px(12.))),
        }),
        focus: true,
        show: true,
        kind: WindowKind::Normal,
        is_minimizable: true,
        window_min_size: Some(size(px(420.), px(360.))),
        ..Default::default()
    }
}

pub(crate) fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

fn open_in_browser(url: &str) -> bool {
    crate::ai::open_url(url).inspect_err(|e| eprintln!("quarter: {e}")).is_ok()
}
