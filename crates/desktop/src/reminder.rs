//! The reminders to start tracking and to switch to another task (Settings ›
//! Context; each off by default).
//!
//! Feeds what Context Awareness observes to the detector in
//! `quarter_core::context::reminder`. When a stretch of untracked work looks
//! like a known task or project, shows one native notification for it; its
//! buttons start the task from when the work began, or open the picker with
//! that start time. Another button unpins or forgets the association that
//! led to the suggestion. Nothing starts without a click, and a click on a
//! reminder that no longer applies does nothing.
//!
//! While a timer runs, the same happens for work that looks like another
//! project than the tracked one and not like the tracked one too. Switching
//! then ends the running timer when that work began; "Undo Switch" in the
//! picker takes it back.

use futures::StreamExt;
use gpui::{Context as Cx, Task};
use quarter_core::context::assoc::TargetScores;
use quarter_core::context::reminder::{
    Detector, Seen, Segment, Suggestion, Topic, Wait, blend, dominant, follow_pages, other_tasks,
    suggestion, supports,
};
use quarter_core::context::{Context, ContextKey, Target, score};
use quarter_core::{ActiveTimer, MINUTE, Millis, ProjectId, TaskId, TimerState, now_ms};
use quarter_platform::notify::{self, Choice, NotifyEvent, Permission, Reminder};

use crate::context::PickerContext;
use crate::model::{AppModel, truncate};
use crate::settings::Settings;

/// Longest project name on a notification button.
const BUTTON_PROJECT_CHARS: usize = 22;
/// Longest name of the running task in a notification title.
const TITLE_TASK_CHARS: usize = 22;

fn start_label(since: &str, switching: bool) -> String {
    format!("{} from {since}", if switching { "Switch" } else { "Start" })
}

#[derive(Default)]
pub struct ReminderState {
    detector: Detector,
    /// The task the detector was set up for; `None` when nothing is tracked.
    tracked: Option<(TaskId, ProjectId)>,
    /// The reminder on screen or in Notification Center.
    pending: Option<Pending>,
    pub permission: Permission,
    /// Why the last observation led to no reminder; `None` after one.
    hold: Option<Hold>,
    /// The sample notification on screen (Debug tab). Its clicks do nothing.
    sample: Option<String>,
    _events: Option<Task<()>>,
}

/// Why there is no reminder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// The setting for this reminder (to track, or to switch) is off.
    Off,
    /// Context awareness is off or paused.
    NotCollecting,
    /// Not running from an app bundle.
    Unbundled,
    /// The timer is suspended, or tracks something unknown.
    UnclearTimer,
    Waiting(Wait),
    NoPermission,
    Unrecognized,
    /// Looks like what is being tracked.
    Tracked,
    /// All of the stretch looks like what is tracked or was reminded of.
    Covered,
    AlreadyReminded,
    /// Too little is left after the last tracked session.
    JustTracked,
    PickerOpen,
    /// The suggested project is not in the catalog.
    ProjectGone,
    /// Nothing to go by: no recent context outside Quarter.
    NoContext,
}

impl Hold {
    pub fn label(self) -> &'static str {
        match self {
            Hold::Off => "this reminder is off in Settings › Context",
            Hold::NotCollecting => "context awareness is off or paused",
            Hold::Unbundled => "notifications need the app bundle (scripts/bundle.sh)",
            Hold::UnclearTimer => "the timer is suspended or its task is unknown",
            Hold::Waiting(Wait::NoStretch) => "no untracked activity yet",
            Hold::Waiting(Wait::NotInFront) => "Quarter or something excluded is in front",
            Hold::Waiting(Wait::NoInput) => "no input just now",
            Hold::Waiting(Wait::TooShort) => "not enough active time yet",
            Hold::NoPermission => "macOS does not allow notifications for Quarter",
            Hold::Unrecognized => "nothing recognized with enough confidence",
            Hold::Tracked => "it looks like what is being tracked",
            Hold::Covered => "it looks like what is tracked or was already reminded of",
            Hold::AlreadyReminded => "already reminded of this",
            Hold::JustTracked => "too little time since the last tracked session",
            Hold::PickerOpen => "the picker is open",
            Hold::ProjectGone => "the suggested project is no longer available",
            Hold::NoContext => "no recent context: use another app, then come back",
        }
    }
}

/// The delay when reminders are possible at all, else why they are not.
fn ready(
    settings: &Settings,
    state: TimerState,
    tracked_known: bool,
    supported: bool,
) -> Result<Millis, Hold> {
    let delay = settings.remind_after(state != TimerState::Idle).ok_or(Hold::Off)?;
    possible(settings, state, tracked_known, supported)?;
    Ok(delay)
}

/// The same whether or not the reminder is turned on.
fn possible(
    settings: &Settings,
    state: TimerState,
    tracked_known: bool,
    supported: bool,
) -> Result<(), Hold> {
    let unclear = match state {
        TimerState::Idle => false,
        TimerState::Running(_) => !tracked_known,
        TimerState::Suspended { .. } => true,
    };
    if !settings.collecting_context() {
        Err(Hold::NotCollecting)
    } else if !supported {
        Err(Hold::Unbundled)
    } else if unclear {
        Err(Hold::UnclearTimer)
    } else {
        Ok(())
    }
}

/// What "Remind now" goes by: the stretch, or if it has no active time, the
/// context the user was last in, as if they had been there for `delay`.
fn segments_now(
    stretch: &[Segment],
    current: Option<Context>,
    now: Millis,
    delay: Millis,
) -> Vec<Segment> {
    if stretch.iter().any(|s| s.active > 0) {
        return stretch.to_vec();
    }
    current
        .map(|context| Segment { context, start: now - delay, active: delay })
        .into_iter()
        .collect()
}

/// The part of a stretch after the last segment that looks like the tracked
/// project.
fn after_tracked<'a>(
    segments: &'a [Segment],
    looks: &[Option<Topic>],
    tracked: ProjectId,
) -> &'a [Segment] {
    &segments[looks.iter().rposition(|t| *t == Some(tracked.into())).map_or(0, |i| i + 1)..]
}

/// What a suggestion is about, for reminding of it once.
fn topic(tracked: Option<(TaskId, ProjectId)>, suggestion: Suggestion) -> Topic {
    let Suggestion { task, project } = suggestion;
    let other_task = tracked
        .filter(|(_, tracked)| *tracked == project)
        .and_then(|(tracked, _)| task.filter(|t| *t != tracked));
    Topic { project, other_task }
}

/// A start time in the past.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backdate {
    /// When the work began.
    pub since: Millis,
    /// The timer that ran then and is cut short; `None` if there was none.
    pub from: Option<ActiveTimer>,
}

impl Backdate {
    /// Whether the timer is still what it was.
    pub fn applies(&self, state: TimerState) -> bool {
        state == self.from.map_or(TimerState::Idle, TimerState::Running)
    }
}

struct Pending {
    id: String,
    backdate: Backdate,
    suggestion: Suggestion,
    /// The stretch's main context, confirmed by starting a task.
    context: Option<Context>,
    /// Keys of everything seen in the stretch.
    keys: Vec<ContextKey>,
    link: Link,
}

/// What led to a suggestion, and so what the association button offers.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Link {
    Learned,
    Pinned,
    /// The task's own page. Nothing was learned that could be forgotten.
    Page(ContextKey),
}

impl Link {
    fn button(&self) -> &'static str {
        match self {
            Link::Learned => "Forget This Association",
            Link::Pinned => "Unpin Association",
            Link::Page(_) => "Don't Suggest This Task",
        }
    }
}

/// What the picker is opened for, other than to start a task.
pub enum PickerRequest {
    /// A reminder: what is chosen starts from `backdate`.
    Start { scope: Option<ProjectId>, backdate: Backdate, picked: Box<PickerContext> },
    /// Review Time: the task of an entry added by hand. Starts nothing.
    Entry,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Ignore,
    Start(TaskId),
    Pick(Option<ProjectId>),
    /// Unpin, forget or block the association; also once the timer has changed.
    DropAssociation,
}

/// What a click does, given what is true at the time of the click.
fn resolve(
    pending: Option<&Pending>,
    id: &str,
    choice: Choice,
    state: TimerState,
    task_exists: bool,
) -> Action {
    let Some(pending) = pending.filter(|p| p.id == id) else { return Action::Ignore };
    if choice == Choice::Association {
        return Action::DropAssociation;
    }
    if !pending.backdate.applies(state) {
        return Action::Ignore;
    }
    let Suggestion { task, project } = pending.suggestion;
    match (choice, task) {
        (Choice::Start, Some(task)) if task_exists => Action::Start(task),
        (Choice::Start | Choice::PickProject, _) => Action::Pick(Some(project)),
        (Choice::ChooseTask, _) => Action::Pick(None),
        (Choice::Association | Choice::Dismiss, _) => Action::Ignore,
    }
}

/// `tracking` is the running timer's task, for a reminder to switch.
fn notice(
    id: String,
    since: &str,
    tracking: Option<&str>,
    task: Option<&str>,
    project: &str,
    client: &str,
    link: &Link,
) -> Reminder {
    let place =
        if client.is_empty() { project.to_string() } else { format!("{project} ({client})") };
    Reminder {
        id,
        title: match tracking {
            Some(t) => {
                format!("Tracking {} · elsewhere since {since}", truncate(t, TITLE_TASK_CHARS))
            }
            None => format!("Not tracking · active since {since}"),
        },
        body: match task {
            Some(task) => format!("Looks like \"{task}\" · {place}"),
            None => format!("Looks like {place}"),
        },
        start: task.map(|_| start_label(since, tracking.is_some())),
        project: format!(
            "Pick in {}…",
            truncate(project, BUTTON_PROJECT_CHARS).trim_end_matches('…')
        ),
        association: link.button().into(),
    }
}

impl Settings {
    /// Active time before a reminder while idle or `tracking`; `None` when
    /// that reminder is off.
    fn remind_after(&self, tracking: bool) -> Option<Millis> {
        let on = if tracking { self.remind_switch_enabled } else { self.remind_enabled };
        on.then_some(self.remind_delay(tracking))
    }

    /// The same, also when the reminder is off.
    fn remind_delay(&self, tracking: bool) -> Millis {
        MINUTE * if tracking { self.remind_switch_minutes } else { self.remind_minutes }
    }

    /// Whether reminders can be shown at all right now.
    fn can_remind(&self) -> bool {
        self.collecting_context() && notify::supported()
    }
}

impl AppModel {
    /// Listens for clicks on reminders. Once, at launch.
    pub(crate) fn install_reminders(&mut self, cx: &mut Cx<Self>) {
        if !notify::supported() {
            return;
        }
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<NotifyEvent>();
        notify::install(std::sync::Arc::new(move |event| {
            let _ = tx.unbounded_send(event);
        }));
        self.reminder._events = Some(cx.spawn(async move |this, cx| {
            while let Some(event) = rx.next().await {
                if this.update(cx, |m, cx| m.handle_notify(event, cx)).is_err() {
                    break;
                }
            }
        }));
        notify::check_permission();
    }

    /// Brings reminders in line with the settings.
    pub(crate) fn sync_reminders(&mut self) {
        if self.settings.remind_after(self.state() != TimerState::Idle).is_none() {
            self.reset_reminders();
        } else if !self.settings.can_remind() {
            self.end_stretch();
        }
    }

    /// Forgets everything, including which projects were reminded of.
    pub(crate) fn reset_reminders(&mut self) {
        self.reminder.detector = Detector::default();
        self.reminder.tracked = None;
        self.withdraw_reminder();
        self.follow_timer();
    }

    /// The user left, or what was seen must not be used any more.
    pub(crate) fn end_stretch(&mut self) {
        if !self.reminder.detector.segments().is_empty() {
            self.debug_log(|| "stretch ended: away, or its context was changed".into());
        }
        self.context.carry.clear();
        self.reminder.detector.away();
        self.withdraw_reminder();
    }

    /// Starts over when the tracked task is another one, or none any more.
    /// Sleep does not change it.
    pub(crate) fn follow_timer(&mut self) {
        let task = self.state().task_id().and_then(|t| self.catalog.task(t));
        let tracked = task.map(|t| (t.id, t.project_id));
        if self.reminder.tracked != tracked {
            self.reminder.tracked = tracked;
            self.context.carry.clear();
            self.debug_log(|| match tracked {
                Some(_) => "timer changed: watching for other work".into(),
                None => "timer stopped: watching for untracked work".into(),
            });
            self.reminder.detector =
                tracked.map_or_else(Detector::default, |(_, p)| Detector::tracking(p));
            self.withdraw_reminder();
        }
    }

    /// Stays quiet about `task`, or its project if that is not the tracked
    /// one, as if it had been reminded of.
    pub(crate) fn reminder_declined(&mut self, task: TaskId, project: ProjectId) {
        let topic = topic(self.reminder.tracked, Suggestion { task: Some(task), project });
        self.reminder.detector.reminded(topic);
    }

    pub(crate) fn withdraw_reminder(&mut self) {
        if let Some(pending) = self.reminder.pending.take() {
            notify::withdraw(&pending.id);
        }
    }

    /// Takes an observation, and reminds if it is time to.
    pub(crate) fn observe_for_reminder(
        &mut self,
        now: Millis,
        idle: Millis,
        seen: Seen<'_>,
        cx: &mut Cx<Self>,
    ) {
        self.follow_timer();
        let delay = match self.reminders_ready() {
            Ok(delay) => delay,
            Err(hold) => return self.set_hold(Some(hold)),
        };
        if self.reminder.detector.observe(now, idle, seen) {
            self.debug_log(|| format!("stretch ended: no usable activity (idle {}s)", idle / 1000));
            self.withdraw_reminder();
        }
        match self.decide(now, delay, cx) {
            Ok((pending, reminder)) => {
                let topic = topic(self.reminder.tracked, pending.suggestion);
                self.set_hold(None);
                self.present(pending, &reminder);
                self.reminder.detector.reminded(topic);
            }
            Err(hold) => self.set_hold(Some(hold)),
        }
    }

    /// The delay, or why no reminder is possible right now.
    fn reminders_ready(&self) -> Result<Millis, Hold> {
        let tracked = self.reminder.tracked.is_some();
        ready(&self.settings, self.state(), tracked, notify::supported())
    }

    /// Why there is no reminder at the moment (Debug tab).
    pub(crate) fn reminder_hold(&self) -> Option<Hold> {
        self.reminders_ready().err().or(self.reminder.hold)
    }

    fn set_hold(&mut self, hold: Option<Hold>) {
        if self.reminder.hold != hold {
            self.reminder.hold = hold;
            // Waiting is the normal state, shown live.
            if let Some(hold) = hold.filter(|h| !matches!(h, Hold::Waiting(_))) {
                self.debug_log(|| format!("no reminder: {}", hold.label()));
            }
        }
    }

    /// The reminder that is due, or why there is none.
    fn decide(
        &mut self,
        now: Millis,
        delay: Millis,
        cx: &mut Cx<Self>,
    ) -> Result<(Pending, Reminder), Hold> {
        if let Some(wait) = self.reminder.detector.wait(now, delay) {
            return Err(Hold::Waiting(wait));
        }
        if self.reminder.permission != Permission::Allowed {
            // It may have been granted in System Settings meanwhile.
            notify::check_permission();
            self.reminder.detector.trim(delay);
            return Err(Hold::NoPermission);
        }
        if self.reminder.detector.has_reminded_any() {
            let segments = self.reminder.detector.segments();
            let looks = self.looks_like(segments, now);
            self.reminder.detector.skip_reminded(&looks);
        }
        match self.reminder.detector.wait(now, delay) {
            Some(Wait::NoStretch) => return Err(Hold::Covered),
            Some(wait) => return Err(Hold::Waiting(wait)),
            None => {}
        }
        let segments = self.reminder.detector.segments().to_vec();
        let found = self.recognize_stretch(&segments, now);
        let reminded =
            |s: &Suggestion| self.reminder.detector.has_reminded(topic(self.reminder.tracked, *s));
        let Some(suggestion) = found.filter(|s| !reminded(s)) else {
            self.reminder.detector.trim(delay);
            return Err(found.map_or(Hold::Unrecognized, |_| Hold::AlreadyReminded));
        };
        let backdate = self.backdate_to(segments[0].start, now);
        // Part of the stretch was added by hand, or a task is being picked.
        if now - backdate.since < delay {
            return Err(Hold::JustTracked);
        }
        if self.palette_alive(cx) {
            return Err(Hold::PickerOpen);
        }
        self.compose(&segments, suggestion, backdate, now).ok_or(Hold::ProjectGone)
    }

    fn recognize_stretch(&self, segments: &[Segment], now: Millis) -> Option<Suggestion> {
        let mut scores: Vec<_> = segments.iter().map(|s| self.scores_for(s, now)).collect();
        follow_pages(&mut scores, |t| self.catalog.task(t).map(|t| t.project_id));
        self.recognize(&blend(segments, &scores), now)
    }

    fn backdate_to(&self, since: Millis, now: Millis) -> Backdate {
        let from = self.state().running();
        Backdate { since: self.backdated_start(Backdate { since, from }, now), from }
    }

    /// The notification for a stretch; `None` if its project is gone.
    fn compose(
        &self,
        segments: &[Segment],
        suggestion: Suggestion,
        backdate: Backdate,
        now: Millis,
    ) -> Option<(Pending, Reminder)> {
        let project = self.catalog.project(suggestion.project)?;
        let mut keys: Vec<ContextKey> =
            segments.iter().flat_map(|s| s.context.keys.iter().cloned()).collect();
        keys.sort();
        keys.dedup();
        let task = suggestion
            .task
            .filter(|t| !self.catalog.is_project_timer(*t))
            .and_then(|t| self.catalog.task(t));
        let page = suggestion.task.and_then(|t| {
            let is_page = |k: &&ContextKey| self.page_task(k) == Some(t);
            keys.iter().find(is_page).cloned()
        });
        let link = match page {
            Some(key) => Link::Page(key),
            None if self.suggestion_pinned(&keys, suggestion) => Link::Pinned,
            None => Link::Learned,
        };
        let id = format!("reminder-{now}");
        let Backdate { since, from } = backdate;
        let mut reminder = notice(
            id.clone(),
            &self.settings.time(since),
            from.and_then(|f| self.catalog.task(f.task_id)).map(|t| t.name.as_str()),
            task.map(|t| t.name.as_str()),
            &project.name,
            &project.client,
            &link,
        );
        if suggestion.task.is_some() {
            // A local project's own timer has no task name to show.
            reminder.start = Some(start_label(&self.settings.time(since), from.is_some()));
        }
        let context = dominant(segments).cloned();
        Some((Pending { id, backdate, suggestion, context, keys, link }, reminder))
    }

    /// Shows the reminder in place of any other notification.
    fn present(&mut self, pending: Pending, reminder: &Reminder) {
        self.withdraw_reminder();
        self.withdraw_sample();
        notify::show(reminder);
        self.debug_log(|| format!("reminder shown: {} / {}", reminder.title, reminder.body));
        self.reminder.pending = Some(pending);
    }

    // ---- Debug tab -----------------------------------------------------------

    /// Shows the reminder for what the user is or was just doing, without
    /// waiting for it. Its buttons work like any reminder's. It does not count
    /// as reminding of the project.
    pub(crate) fn remind_now(&mut self, cx: &mut Cx<Self>) -> Result<String, Hold> {
        self.follow_timer();
        let state = self.state();
        let tracked = self.reminder.tracked;
        possible(&self.settings, state, tracked.is_some(), notify::supported())?;
        if self.reminder.permission != Permission::Allowed {
            notify::check_permission();
            return Err(Hold::NoPermission);
        }
        if self.palette_alive(cx) {
            return Err(Hold::PickerOpen);
        }
        let now = now_ms();
        let delay = self.settings.remind_delay(state != TimerState::Idle);
        let stretch = self.reminder.detector.segments();
        let all = segments_now(stretch, self.current_context(), now, delay);
        if all.is_empty() {
            return Err(Hold::NoContext);
        }
        let mut segments = &all[..];
        if let Some((_, project)) = tracked {
            let looks = self.looks_like(&all, now);
            segments = after_tracked(&all, &looks, project);
            if segments.is_empty() {
                return Err(Hold::Tracked);
            }
        }
        let suggestion = self.recognize_stretch(segments, now).ok_or(Hold::Unrecognized)?;
        if tracked.is_some_and(|(_, p)| topic(tracked, suggestion) == p.into()) {
            return Err(Hold::Tracked);
        }
        let backdate = self.backdate_to(segments[0].start, now);
        let (pending, reminder) =
            self.compose(segments, suggestion, backdate, now).ok_or(Hold::ProjectGone)?;
        self.present(pending, &reminder);
        Ok(format!("Reminder shown: {}", reminder.body))
    }

    /// Shows a notification for the picker's first task. Clicks on it are
    /// logged and do nothing else.
    pub(crate) fn send_sample(&mut self) -> Result<String, String> {
        if !notify::supported() {
            return Err(Hold::Unbundled.label().into());
        }
        if self.reminder.permission != Permission::Allowed {
            notify::check_permission();
            return Err(Hold::NoPermission.label().into());
        }
        let first = self.picker_context().order.and_then(|o| o.order.first().copied());
        let task = self.catalog.tasks.get(first.unwrap_or(0) as usize).ok_or("no tasks to use")?;
        let now = now_ms();
        let id = format!("sample-{now}");
        let since = self.settings.time(now - self.settings.remind_delay(false));
        let (name, project, client) = (Some(task.name.as_str()), &task.project, &task.client);
        let mut sample = notice(id.clone(), &since, None, name, project, client, &Link::Learned);
        sample.title = format!("Sample · {}", sample.title);
        self.withdraw_reminder();
        self.withdraw_sample();
        notify::show(&sample);
        self.reminder.sample = Some(id);
        self.debug_log(|| format!("sample shown: {}", sample.body));
        Ok("Sample sent: its buttons only write to the log".into())
    }

    fn withdraw_sample(&mut self) {
        if let Some(id) = self.reminder.sample.take() {
            notify::withdraw(&id);
        }
    }

    /// Removes the reminder or sample on screen; false if there was none.
    pub(crate) fn withdraw_any(&mut self) -> bool {
        let any = self.reminder.pending.is_some() || self.reminder.sample.is_some();
        self.withdraw_reminder();
        self.withdraw_sample();
        any
    }

    pub(crate) fn reminder_detector(&self) -> &Detector {
        &self.reminder.detector
    }

    /// The delay that applies now, whether or not the reminder is on.
    pub(crate) fn reminder_delay(&self) -> Millis {
        self.settings.remind_delay(self.state() != TimerState::Idle)
    }

    fn scores_for(&self, segment: &Segment, now: Millis) -> TargetScores {
        let keys = &segment.context.keys;
        let assocs = self.learned_associations(keys, now, false);
        TargetScores::from_scored(score(keys, &assocs, now))
    }

    /// What each segment looks like: another task of the tracked project if its
    /// page says so, the tracked project if it may well be that, else the
    /// recognized one.
    fn looks_like(&self, segments: &[Segment], now: Millis) -> Vec<Option<Topic>> {
        let scores: Vec<_> = segments.iter().map(|s| self.scores_for(s, now)).collect();
        let recognized = |s: &TargetScores| self.recognize(s, now).map(|s| s.project.into());
        let Some((task, project)) = self.reminder.tracked else {
            return scores.iter().map(recognized).collect();
        };
        let project_of = |t| self.catalog.task(t).map(|t| t.project_id);
        let others = other_tasks(segments, &scores, (task, project), project_of);
        let look = |(scores, other): (&TargetScores, Option<TaskId>)| match other {
            Some(_) => Some(Topic { project, other_task: other }),
            None if supports(scores, task, project) => Some(project.into()),
            None => recognized(scores),
        };
        scores.iter().zip(others).map(look).collect()
    }

    /// The task or project the scores point to, if confident.
    fn recognize(&self, scores: &TargetScores, now: Millis) -> Option<Suggestion> {
        let order = self.smart_order_for(scores, now);
        suggestion(&order, &self.catalog.tasks)
    }

    fn handle_notify(&mut self, event: NotifyEvent, cx: &mut Cx<Self>) {
        match event {
            NotifyEvent::Permission(permission) => {
                if self.reminder.permission != permission {
                    self.reminder.permission = permission;
                    self.debug_log(|| format!("notification permission: {permission:?}"));
                    cx.notify();
                }
            }
            NotifyEvent::Chosen { id, choice } => {
                if self.reminder.sample.take_if(|s| *s == id).is_some() {
                    self.debug_log(|| format!("sample clicked: {choice:?}"));
                    cx.notify();
                    return;
                }
                let pending = self.reminder.pending.as_ref();
                let task = pending.and_then(|p| p.suggestion.task);
                let exists = task.is_some_and(|t| self.catalog.task(t).is_some());
                let action = resolve(pending, &id, choice, self.state(), exists);
                self.debug_log(|| format!("reminder clicked: {choice:?} → {action:?}"));
                let Some(pending) = self.reminder.pending.take_if(|p| p.id == id) else { return };
                let since = self.backdated_start(pending.backdate, now_ms());
                let backdate = Backdate { since, ..pending.backdate };
                match action {
                    Action::Ignore => {}
                    Action::DropAssociation => {
                        let Pending { keys, suggestion, link, .. } = pending;
                        match (link, suggestion.task) {
                            (Link::Page(key), Some(task)) => {
                                self.context_not_this(Target::Task(task), &key);
                                self.end_stretch();
                                cx.notify();
                            }
                            (link, _) => {
                                self.drop_suggestion(&keys, suggestion, link == Link::Pinned, cx);
                            }
                        }
                    }
                    Action::Start(task) => {
                        let picked = PickerContext { context: pending.context, order: None };
                        self.start_from(task, backdate, &picked, cx);
                    }
                    Action::Pick(scope) => {
                        let picked = self.picker_context_for(pending.context);
                        self.open_palette_for(
                            PickerRequest::Start { scope, backdate, picked: Box::new(picked) },
                            cx,
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TASK: TaskId = TaskId(2);
    const PROJECT: ProjectId = ProjectId(7);

    fn segment(name: &str, start: Millis, active: Millis) -> Segment {
        Segment { context: Context { app: name.into(), ..Context::default() }, start, active }
    }

    #[test]
    fn ready_says_why_reminders_are_impossible() {
        let on = Settings {
            context_enabled: true,
            context_paused: false,
            remind_enabled: true,
            remind_minutes: 3,
            remind_switch_enabled: false,
            ..Settings::default()
        };
        let idle = TimerState::Idle;
        assert_eq!(ready(&on, idle, false, true), Ok(3 * MINUTE));
        assert_eq!(ready(&on, idle, false, false), Err(Hold::Unbundled));
        assert_eq!(ready(&on, running(1, 0), true, true), Err(Hold::Off));
        let paused = Settings { context_paused: true, ..on.clone() };
        assert_eq!(ready(&paused, idle, false, true), Err(Hold::NotCollecting));
        let both = Settings { remind_switch_enabled: true, ..on.clone() };
        assert!(ready(&both, running(1, 0), true, true).is_ok());
        assert_eq!(ready(&both, running(1, 0), false, true), Err(Hold::UnclearTimer));
        let asleep = TimerState::Suspended { task_id: TaskId(1), since: 0 };
        assert_eq!(ready(&both, asleep, true, true), Err(Hold::UnclearTimer));
        let off = Settings { remind_enabled: false, ..on };
        assert_eq!(ready(&off, idle, false, true), Err(Hold::Off));
        assert_eq!(possible(&off, idle, false, true), Ok(()), "remind now works while off");
    }

    #[test]
    fn remind_now_uses_the_stretch_or_else_the_last_context() {
        let current = Some(segment("last", 0, 0).context);
        let stretch = [segment("a", 10, 5), segment("b", 15, 0)];
        assert_eq!(segments_now(&stretch, current.clone(), 100, 30), stretch);
        // Just arrived: no active time yet, so it would weigh nothing.
        let fresh = [segment("a", 99, 0)];
        assert_eq!(segments_now(&fresh, current, 100, 30), [segment("last", 70, 30)]);
        assert!(segments_now(&[], None, 100, 30).is_empty());
    }

    #[test]
    fn remind_now_ignores_work_up_to_the_tracked_project() {
        let s = [segment("a", 0, 5), segment("b", 5, 5), segment("c", 10, 5)];
        let (t, o) = (Some(PROJECT.into()), Some(ProjectId(8).into()));
        assert_eq!(after_tracked(&s, &[o, t, o], PROJECT), &s[2..]);
        assert_eq!(after_tracked(&s, &[o, None, o], PROJECT), &s[..]);
        assert!(after_tracked(&s, &[o, o, t], PROJECT).is_empty());
    }

    #[test]
    fn a_task_is_a_topic_of_its_own_only_within_the_tracked_project() {
        let on = |tracked, task, project| topic(tracked, Suggestion { task, project });
        let tracked = Some((TASK, PROJECT));
        let other = Some(TaskId(99));
        assert_eq!(on(tracked, other, PROJECT), Topic { project: PROJECT, other_task: other });
        assert_eq!(on(tracked, Some(TASK), PROJECT), PROJECT.into());
        assert_eq!(on(tracked, None, PROJECT), PROJECT.into());
        assert_eq!(on(tracked, other, ProjectId(8)), ProjectId(8).into());
        assert_eq!(on(None, other, PROJECT), PROJECT.into());
    }

    fn pending() -> Pending {
        Pending {
            id: "r1".into(),
            backdate: Backdate { since: 0, from: None },
            suggestion: Suggestion { task: Some(TASK), project: PROJECT },
            context: None,
            keys: Vec::new(),
            link: Link::Learned,
        }
    }

    #[test]
    fn remind_actions_need_the_current_reminder_and_no_timer() {
        let p = pending();
        for choice in [Choice::Start, Choice::PickProject, Choice::ChooseTask, Choice::Dismiss] {
            let idle = TimerState::Idle;
            assert_eq!(resolve(Some(&p), "old", choice, idle, true), Action::Ignore);
            assert_eq!(resolve(None, "r1", choice, idle, true), Action::Ignore);
            assert_eq!(resolve(Some(&p), "r1", choice, running(1, 0), true), Action::Ignore);
        }
    }

    fn running(task: u32, started_at: Millis) -> TimerState {
        TimerState::Running(ActiveTimer { task_id: TaskId(task), started_at })
    }

    #[test]
    fn remind_to_switch_needs_the_same_timer_still_running() {
        let from = running(1, 5).running();
        let p = Pending { backdate: Backdate { since: 9, from }, ..pending() };
        let act = |state| resolve(Some(&p), "r1", Choice::Start, state, true);
        assert_eq!(act(running(1, 5)), Action::Start(TASK));
        let asleep = TimerState::Suspended { task_id: TaskId(1), since: 9 };
        for state in [running(1, 6), running(3, 5), TimerState::Idle, asleep] {
            assert_eq!(act(state), Action::Ignore, "{state:?}");
        }
    }

    #[test]
    fn remind_text_to_switch_names_the_running_task() {
        let task = Some("Payment plans");
        let r =
            notice("r1".into(), "11:44", Some("Build Website"), task, "EMDR", "", &Link::Learned);
        assert_eq!(r.title, "Tracking Build Website · elsewhere since 11:44");
        assert_eq!(r.body, "Looks like \"Payment plans\" · EMDR");
        assert_eq!(r.start.as_deref(), Some("Switch from 11:44"));
    }

    #[test]
    fn remind_choices_resolve_to_actions() {
        let p = pending();
        let act = |choice, exists| resolve(Some(&p), "r1", choice, TimerState::Idle, exists);
        assert_eq!(act(Choice::Start, true), Action::Start(TASK));
        assert_eq!(act(Choice::Start, false), Action::Pick(Some(PROJECT)));
        assert_eq!(act(Choice::PickProject, true), Action::Pick(Some(PROJECT)));
        assert_eq!(act(Choice::ChooseTask, true), Action::Pick(None));
        assert_eq!(act(Choice::Dismiss, true), Action::Ignore);
        assert_eq!(act(Choice::Association, true), Action::DropAssociation);
        let late = |id| resolve(Some(&p), id, Choice::Association, running(1, 0), true);
        assert_eq!(late("r1"), Action::DropAssociation, "whatever the timer does");
        assert_eq!(late("old"), Action::Ignore);
    }

    #[test]
    fn remind_text_names_the_task_and_project() {
        let r = notice(
            "r1".into(),
            "10:42",
            None,
            Some("Design hero"),
            "Website",
            "Acme",
            &Link::Learned,
        );
        assert_eq!(r.title, "Not tracking · active since 10:42");
        assert_eq!(r.body, "Looks like \"Design hero\" · Website (Acme)");
        assert_eq!(r.start.as_deref(), Some("Start from 10:42"));
        assert_eq!(r.project, "Pick in Website…");
        assert_eq!(r.association, "Forget This Association");
    }

    #[test]
    fn remind_button_for_a_task_page_does_not_speak_of_associations() {
        let link = Link::Page(ContextKey::task_page("teamwork", "42"));
        let r = notice("r1".into(), "10:42", None, Some("Hero"), "Website", "", &link);
        assert_eq!(r.start.as_deref(), Some("Start from 10:42"));
        assert_eq!(r.association, "Don't Suggest This Task");
    }

    #[test]
    fn remind_text_without_a_task_or_client() {
        let r = notice("r1".into(), "10:42", None, None, "Website", "Acme", &Link::Learned);
        assert_eq!(r.body, "Looks like Website (Acme)");
        assert_eq!(r.start, None);
        let r = notice(
            "r1".into(),
            "10:42",
            None,
            None,
            "An extraordinarily long project",
            "",
            &Link::Pinned,
        );
        assert_eq!(r.body, "Looks like An extraordinarily long project");
        assert_eq!(r.project, "Pick in An extraordinarily lo…");
        assert_eq!(r.association, "Unpin Association");
    }
}
