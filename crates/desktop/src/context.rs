//! Context awareness in the app (opt-in; see `quarter_core::context`).
//!
//! * Runs the platform monitor while Context Awareness is on and not paused,
//!   normalizes what it reports (dropping excluded apps, sites and
//!   workspaces) and keeps the activity timeline.
//! * Learns tasks from explicit choices and projects from tracked activity.
//!   Starting a task from the picker
//!   confirms the context the picker was opened in; passing over a
//!   suggestion counts against it. Completed tracked time reinforces projects.
//! * Feeds Smart ordering (frozen for as long as the picker is open) and
//!   Review Time's suggestions, which the user always confirms.
//! * Feeds the reminder to start tracking (`reminder.rs`).
//!
//! Nothing here starts, stops or switches a timer by itself: a timer starts
//! from context only when the user clicks a reminder's button or picks a
//! task. Nothing leaves the device.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};

use futures::StreamExt;
use gpui::{Context as Cx, Task};
use quarter_core::context::assoc::{Scored, TargetScores};
use quarter_core::context::guess::accuracy;
use quarter_core::context::normalize::why_blank;
use quarter_core::context::reminder::{Seen, Suggestion};
use quarter_core::context::tracked::{self, TimeEvidence};
use quarter_core::context::{
    Activity, Association, Carryover, Consolidator, Context, ContextKey, ContextKind, Exclusions,
    Feedback, Guess, GuessSource, RawObservation, ReviewSuggestion, SmartOrder, SuggestionKind,
    Target, TrackedSpan, Usage, decide, normalize, promote_carried, score, smart_order, suggest,
};
use quarter_core::timeedit::{NewEntry, Plan};
use quarter_core::{HOUR, MINUTE, Millis, ProjectId, TaskId, now_ms};
use quarter_platform::context::{ContextConfig, ContextEvent, ContextMonitor};
use quarter_storage::{AssociationRow, ExclusionKind, Store};

use crate::model::AppModel;

/// No input for this long counts as idle.
const IDLE_SECS: u64 = 5 * 60;
/// A context older than this is not "current" any more.
const FRESH_MS: Millis = 5 * MINUTE;
/// How far back "seen shortly before starting" reaches, and the least time
/// in a context to count.
const RECENT_MS: Millis = 10 * MINUTE;
const RECENT_DWELL_MS: Millis = MINUTE;
/// Usage counts sessions over this window.
const USAGE_WINDOW_MS: Millis = 30 * 24 * HOUR;
const DAY_MS: Millis = 24 * HOUR;
/// The Debug tab measures accuracy over this many days at most.
pub const ACCURACY_DAYS: i64 = 14;

#[derive(Default)]
pub struct ContextState {
    monitor: Option<ContextMonitor>,
    _events: Option<Task<()>>,
    config: Option<ContextConfig>,
    consolidator: Consolidator,
    pub exclusions: Exclusions,
    /// The latest context outside Quarter, and when it was seen.
    current: Option<(Context, Millis)>,
    away: bool,
    /// The browser in front refused Automation access (its name).
    pub browser_denied: Option<String>,
    last_prune: Millis,
    time_cache: EvidenceCache,
    /// The last recognized project. Cleared when the user leaves, the timer
    /// changes, or anything learned is corrected or forgotten.
    pub(crate) carry: Carryover,
    /// Review suggestions dismissed in this run, by (start, end).
    pub dismissed: HashSet<(Millis, Millis)>,
}

#[derive(Default)]
struct EvidenceCache {
    data: RefCell<Option<TimeCache>>,
}

struct TimeCache {
    revision: u64,
    privacy: u64,
    provider: String,
    at: Millis,
    evidence: Vec<TimeEvidence>,
}

impl EvidenceCache {
    pub fn lookup(
        &self,
        store: &Store,
        provider: &str,
        settings: (bool, i64),
        keys: &[ContextKey],
        now: Millis,
        refresh: bool,
    ) -> Vec<Association> {
        let (enabled, retention_days) = settings;
        let rows = store.context_associations(provider, keys).unwrap_or_default();
        if !enabled {
            self.data.replace(None);
            return rows;
        }
        let revision = store.context_revision().unwrap_or_default();

        let mut cache = self.data.borrow_mut();
        let privacy = store.context_privacy_revision().unwrap_or_default();
        if cache.as_ref().is_some_and(|c| c.provider != provider || c.privacy != privacy) {
            *cache = None;
        }
        if !refresh && cache.is_none() {
            return rows;
        }
        if cache
            .as_ref()
            .is_none_or(|c| refresh && (c.revision != revision || now - c.at >= MINUTE))
        {
            let since = now - retention_days.max(1) * DAY_MS;
            let intervals = store.intervals_between(provider, since, now).unwrap_or_default();
            let spans = tracked_spans(store, provider, since);
            *cache = Some(TimeCache {
                revision,
                privacy,
                provider: provider.to_string(),
                at: now,
                evidence: tracked::derive_since(
                    &intervals,
                    &spans,
                    now,
                    &store.context_cutoffs(provider).unwrap_or_default(),
                ),
            });
        }
        let times: Vec<_> = cache
            .as_ref()
            .unwrap()
            .evidence
            .iter()
            .filter(|t| keys.contains(&t.key))
            .cloned()
            .collect();
        tracked::merge(rows, &times, now)
    }
}

/// Finished sessions since `since`.
fn tracked_spans(store: &Store, provider: &str, since: Millis) -> Vec<TrackedSpan> {
    store
        .context_tracked_sessions(provider, since)
        .unwrap_or_default()
        .into_iter()
        .map(|(task, project, start, end)| TrackedSpan {
            task,
            project,
            start: start.max(since),
            end,
        })
        .collect()
}

/// Rows the Learned list shows, not counting pinned and "Not this" rows.
const LEARNED_ROWS: usize = 40;

/// The Learned list: stored associations together with what tracked time
/// teaches (`id` -1 when there is only that). Pinned rows come first, then
/// "Not this", then the strongest; ties are broken by key and target, so a
/// row never moves unless something about it changed.
fn learned_rows(
    stored: Vec<AssociationRow>,
    evidence: &[TimeEvidence],
    now: Millis,
) -> Vec<AssociationRow> {
    let mut ids: HashMap<(ContextKey, Target), i64> = HashMap::new();
    let mut by_key: BTreeMap<ContextKey, (Vec<Association>, Vec<TimeEvidence>)> = BTreeMap::new();
    for row in stored {
        let a = row.association;
        ids.insert((a.key.clone(), a.target), row.id);
        by_key.entry(a.key.clone()).or_default().0.push(a);
    }
    for t in evidence {
        by_key.entry(t.key.clone()).or_default().1.push(t.clone());
    }
    let mut rows: Vec<(f64, AssociationRow)> = by_key
        .into_values()
        .flat_map(|(stored, times)| tracked::merge(stored, &times, now))
        .map(|association| {
            let id = ids.get(&(association.key.clone(), association.target)).copied();
            (association.strength(now), AssociationRow { id: id.unwrap_or(-1), association })
        })
        .collect();
    rows.sort_by(|(x, a), (y, b)| {
        let (a, b) = (&a.association, &b.association);
        (b.pinned.cmp(&a.pinned))
            .then(b.wrong_block.cmp(&a.wrong_block))
            .then(y.total_cmp(x))
            .then_with(|| a.key.cmp(&b.key))
            .then(a.target.cmp(&b.target))
    });
    rows.into_iter().map(|(_, row)| row).collect()
}

/// The part of the Learned list to show. What the user decided (pins and
/// "Not this") is never cut, so it can always be undone.
pub fn shown_rows(rows: &[AssociationRow]) -> &[AssociationRow] {
    let decided =
        rows.iter().take_while(|r| r.association.pinned || r.association.wrong_block).count();
    &rows[..(decided + LEARNED_ROWS).min(rows.len())]
}

/// Pins or unpins a Learned row, which may exist only as tracked time.
fn pin_row(store: &mut Store, provider: &str, row: &AssociationRow, pinned: bool, now: Millis) {
    let a = &row.association;
    if row.id >= 0 {
        let _ = store.set_association_pinned(row.id, pinned, now);
    } else if pinned {
        let _ = store.pin_context(provider, &a.key, a.target, now);
    }
}

/// Forgets a Learned row, which may exist only as tracked time.
fn forget_row(store: &mut Store, provider: &str, row: &AssociationRow, now: Millis) {
    let a = &row.association;
    if row.id >= 0 {
        let _ = store.forget_association(row.id);
    } else {
        let _ = store.forget_time(provider, Some(&a.key), Some(a.target), now);
    }
}

/// The Learned rows that make a context with `keys` look like `suggestion`.
/// Rows that only count against it ("Not this") are not among them.
fn rows_behind(
    rows: Vec<AssociationRow>,
    keys: &[ContextKey],
    suggestion: Suggestion,
    now: Millis,
) -> Vec<AssociationRow> {
    let project = Target::Project(suggestion.project);
    let task = suggestion.task.map(Target::Task);
    rows.into_iter()
        .filter(|r| {
            let a = &r.association;
            keys.contains(&a.key)
                && (a.target == project || Some(a.target) == task)
                && a.strength(now) > 0.0
        })
        .collect()
}

/// Unpins the pinned rows, or forgets the ones that are not pinned.
fn drop_rows(store: &mut Store, provider: &str, rows: &[AssociationRow], unpin: bool, now: Millis) {
    for row in rows.iter().filter(|r| r.association.pinned == unpin) {
        if unpin {
            pin_row(store, provider, row, false, now);
        } else {
            forget_row(store, provider, row, now);
        }
    }
}

/// What starting a task from the picker teaches.
struct Choice<'a> {
    task: TaskId,
    project: ProjectId,
    /// Keys of the context the picker was opened in.
    keys: &'a [ContextKey],
    /// The suggestion passed over for another project.
    passed_over: Option<(Target, ContextKey)>,
    /// Whether the activity timeline may be read.
    timeline: bool,
}

/// Confirms the context for the task and its project, reinforces the
/// project's existing associations with what was seen shortly before, and
/// counts a passed-over suggestion against it.
fn learn_choice(store: &mut Store, provider: &str, choice: &Choice<'_>, now: Millis) {
    let project = Target::Project(choice.project);
    for target in [Target::Task(choice.task), project] {
        let _ = store.context_feedback(provider, choice.keys, target, Feedback::Confirmed, now);
    }
    if choice.timeline {
        let recent: Vec<ContextKey> = store
            .recent_context_keys(now - RECENT_MS, now)
            .unwrap_or_default()
            .into_iter()
            .filter(|(k, ms)| *ms >= RECENT_DWELL_MS && !choice.keys.contains(k))
            .map(|(k, _)| k)
            .collect();
        let _ = store.context_feedback(provider, &recent, project, Feedback::Observed, now);
    }
    if let Some((target, key)) = &choice.passed_over {
        let key = std::slice::from_ref(key);
        let _ = store.context_feedback(provider, key, *target, Feedback::Rejected, now);
    }
}

/// "Not this" for a project carried over from an earlier context: it is wrong
/// here, which says nothing about where it was recognized. An app by itself
/// says too little to learn from. Whether anything was learned.
fn reject_carried(
    store: &mut Store,
    provider: &str,
    keys: &[ContextKey],
    target: Target,
    now: Millis,
) -> bool {
    let keys: Vec<_> = keys.iter().filter(|k| k.kind != ContextKind::App).cloned().collect();
    !keys.is_empty()
        && store.context_feedback(provider, &keys, target, Feedback::Wrong, now).is_ok()
}

/// What the picker captures when it opens.
#[derive(Clone, Debug, Default)]
pub struct PickerContext {
    /// The context the user was in (`None` when unknown or off).
    pub context: Option<Context>,
    /// Smart ordering, when on.
    pub order: Option<SmartOrder>,
}

impl PickerContext {
    /// The suggestion the user would pass over by choosing something else:
    /// the suggested project row, else the first promoted task. A carried
    /// project is none: nothing here pointed at it.
    pub fn top_suggestion(&self, tasks: &[quarter_core::Task]) -> Option<(Target, ContextKey)> {
        let order = self.order.as_ref()?;
        if let Some((p, reason)) = &order.project {
            return (reason.source != GuessSource::Carry)
                .then(|| (Target::Project(*p), reason.key.clone()));
        }
        let first = order.order.first().and_then(|&i| tasks.get(i as usize))?;
        let reason = order.reasons.get(&first.id)?;
        if reason.source == GuessSource::Carry {
            return None;
        }
        let target = if reason.via_project {
            Target::Project(first.project_id)
        } else {
            Target::Task(first.id)
        };
        Some((target, reason.key.clone()))
    }
}

/// A context in one line: the app and its identifiers.
pub fn describe(context: &Context) -> String {
    let mut parts = vec![context.app_name.clone()];
    parts.extend(
        context
            .keys
            .iter()
            .filter(|k| k.kind != ContextKind::App)
            .map(|k| format!("{} {}", k.kind.label(), k.value)),
    );
    parts.join(" · ")
}

impl AppModel {
    /// Starts, reconfigures or stops observing to match the settings.
    pub(crate) fn sync_context(&mut self, cx: &mut Cx<Self>) {
        self.context.exclusions = self.store.context_exclusions().unwrap_or_default();
        self.sync_reminders();
        if !self.settings.collecting_context() {
            if self.context.monitor.take().is_some() {
                self.context._events = None;
                self.context.config = None;
                self.flush_context();
            }
            self.context.current = None;
            self.context.carry.clear();
            self.context.browser_denied = None;
            return;
        }
        let config = ContextConfig {
            poll_secs: self.settings.context_poll_secs,
            window_titles: self.settings.context_titles,
            browser_urls: self.settings.context_browser,
        };
        match &self.context.monitor {
            Some(monitor) if self.context.config != Some(config) => monitor.set_config(config),
            Some(_) => {}
            None => {
                let (tx, mut rx) = futures::channel::mpsc::unbounded::<ContextEvent>();
                let sink: quarter_platform::context::ContextSink = std::sync::Arc::new(move |e| {
                    let _ = tx.unbounded_send(e);
                });
                self.context._events = Some(cx.spawn(async move |this, cx| {
                    while let Some(event) = rx.next().await {
                        if this.update(cx, |m, cx| m.handle_context(event, cx)).is_err() {
                            break;
                        }
                    }
                }));
                self.context.monitor = Some(ContextMonitor::start(sink, config));
            }
        }
        self.context.config = Some(config);
        self.prune_activity(now_ms());
    }

    /// Asks the monitor for a fresh observation (the picker is opening).
    pub(crate) fn poke_context(&self) {
        if let Some(m) = &self.context.monitor {
            m.poke();
        }
    }

    fn handle_context(&mut self, event: ContextEvent, cx: &mut Cx<Self>) {
        let now = now_ms();
        self.learned_associations(&[], now, true);
        match event {
            ContextEvent::Away => {
                self.context.away = true;
                self.observed(now, 0, Some("away, asleep or locked"));
                self.context.current = None;
                self.record_activity(now, Activity::Away);
                self.end_stretch();
            }
            ContextEvent::Observed(o) => {
                self.context.away = false;
                let denied = o.browser_denied.then(|| o.app_name.clone());
                if denied != self.context.browser_denied {
                    self.context.browser_denied = denied;
                    cx.notify();
                }
                let idle = o.idle_secs as Millis * 1000;
                if o.own_app {
                    self.observed(now, idle, Some("Quarter"));
                    self.observe_for_reminder(now, idle, Seen::OwnApp, cx);
                    // Time in Quarter's own windows is not recorded; the
                    // context before it stays current.
                    return;
                }
                let is_idle = o.idle_secs >= IDLE_SECS;
                let raw = RawObservation {
                    at: now,
                    bundle_id: o.bundle_id,
                    app_name: o.app_name,
                    window_title: o.window_title,
                    url: o.url,
                    private: o.private,
                    workspace: None,
                    document: o.document,
                };
                let context = normalize(&raw, &self.context.exclusions);
                self.observed(now, idle, context.is_none().then_some("something excluded"));
                let last = self.context.current.as_ref();
                if let Some(c) = &context
                    && last.is_none_or(|(l, _)| !l.same_as(c))
                {
                    self.debug_log(|| format!("context: {}", describe(c)));
                }
                let seen = context.as_ref().map_or(Seen::Excluded, Seen::Active);
                self.observe_for_reminder(now, idle, seen, cx);
                if !is_idle
                    && crate::debug::enabled()
                    && let Some(why) =
                        context.as_ref().and_then(|c| why_blank(&raw, o.browser_denied, c))
                {
                    *self.debug.blanks.entry(why).or_default() += 1;
                }
                if is_idle {
                    self.context.carry.clear();
                    self.record_activity(now, Activity::Idle { since: now - idle });
                    return;
                }
                match context {
                    None => {
                        // Excluded: nothing about it is kept.
                        self.context.current = None;
                        self.context.carry.clear();
                        self.record_activity(now, Activity::Away);
                    }
                    Some(ctx) => {
                        let suggestion = self.guess(&ctx.keys, now);
                        if let Some(guess) = &suggestion
                            && let Some(project) = self.target_project(guess.target)
                        {
                            self.context.carry.note(project, guess, now);
                        }
                        self.context.current = Some((ctx.clone(), now));
                        self.record_activity(now, Activity::Active { context: ctx, suggestion });
                    }
                }
            }
        }
        if now - self.context.last_prune > HOUR {
            self.prune_activity(now);
        }
    }

    /// Remembers the observation for the Debug tab.
    fn observed(&mut self, at: Millis, idle: Millis, instead: Option<&'static str>) {
        if crate::debug::enabled() {
            self.debug.observed = Some(crate::debug::Observed { at, idle, instead });
        }
    }

    /// What the current context is taken for (Debug tab).
    pub(crate) fn current_guess(&self) -> Option<Guess> {
        let now = now_ms();
        let keys = self.current_context()?.keys;
        self.guess_from(&keys, &self.learned_associations(&keys, now, false), now)
    }

    /// Compares past guesses with what was tracked (Debug tab).
    pub(crate) fn measure_accuracy(&mut self) {
        let now = now_ms();
        let since = now - self.settings.context_retention_days.clamp(1, ACCURACY_DAYS) * DAY_MS;
        let provider = self.provider_key();
        let intervals = self.store.intervals_between(provider, since, now).unwrap_or_default();
        let spans = tracked_spans(&self.store, provider, since);
        let project_of = |t| self.catalog.task(t).map(|t| t.project_id);
        self.debug.accuracy = Some(accuracy(&intervals, &spans, project_of));
    }

    /// What the current context points to, best first (Debug tab).
    pub(crate) fn current_scores(&self) -> Vec<Scored> {
        let now = now_ms();
        let Some(context) = self.current_context() else { return Vec::new() };
        score(&context.keys, &self.learned_associations(&context.keys, now, false), now)
    }

    pub(crate) fn record_activity(&mut self, at: Millis, activity: Activity) {
        if !self.settings.context_timeline {
            return;
        }
        let provider = self.provider_key();
        for iv in self.context.consolidator.update(at, activity) {
            if let Err(e) = self.store.save_interval(provider, &iv) {
                eprintln!("quarter: could not save activity: {e}");
            }
        }
    }

    /// Closes the open activity interval (quit, context awareness off).
    pub(crate) fn flush_context(&mut self) {
        let provider = self.provider_key();
        for iv in self.context.consolidator.close(now_ms()) {
            let _ = self.store.save_interval(provider, &iv);
        }
    }

    fn prune_activity(&mut self, now: Millis) {
        self.context.last_prune = now;
        let keep = self.settings.context_retention_days.max(1) * DAY_MS;
        if let Err(e) = self.store.prune_activity(now - keep) {
            eprintln!("quarter: could not prune activity history: {e}");
        }
    }

    pub(crate) fn learned_associations(
        &self,
        keys: &[ContextKey],
        now: Millis,
        refresh: bool,
    ) -> Vec<Association> {
        self.context.time_cache.lookup(
            &self.store,
            self.provider_key(),
            (
                self.settings.context_enabled && self.settings.context_timeline,
                self.settings.context_retention_days,
            ),
            keys,
            now,
            refresh,
        )
    }

    /// What a context with `keys` points at; with Smart matching, also the
    /// last recognized project. Not for reminders: that is too weak a hint to
    /// interrupt for.
    fn guess(&self, keys: &[ContextKey], now: Millis) -> Option<Guess> {
        self.guess_from(keys, &self.learned_associations(keys, now, true), now)
    }

    fn guess_from(
        &self,
        keys: &[ContextKey],
        assocs: &[Association],
        now: Millis,
    ) -> Option<Guess> {
        let carry = self.settings.smart_matching.then_some(&self.context.carry);
        decide(keys, &score(keys, assocs, now), assocs, carry, now)
            // It may have been closed, or belong to another account.
            .filter(|g| g.source != GuessSource::Carry || self.target_label(g.target).is_some())
    }

    /// The context the user is in now, if known and recent.
    pub fn current_context(&self) -> Option<Context> {
        if !self.settings.collecting_context() || self.context.away {
            return None;
        }
        let (ctx, at) = self.context.current.as_ref()?;
        (now_ms() - at <= FRESH_MS).then(|| ctx.clone())
    }

    /// Captured when the picker opens: the current context, and the Smart
    /// order for it when Smart ordering is on.
    pub fn picker_context(&self) -> PickerContext {
        let mut picked = self.picker_context_for(self.current_context());
        if let (Some(context), Some(order)) = (&picked.context, &mut picked.order)
            && order.promoted() == 0
            && order.project.is_none()
        {
            let now = now_ms();
            let assocs = self.learned_associations(&context.keys, now, false);
            let guess = self.guess_from(&context.keys, &assocs, now);
            if let Some(guess) = guess.filter(|g| g.source == GuessSource::Carry) {
                *order = promote_carried(&self.catalog.tasks, &self.usage(now), &guess, now);
            }
        }
        picked
    }

    /// For a given context, without carryover.
    pub(crate) fn picker_context_for(&self, context: Option<Context>) -> PickerContext {
        let order = self.settings.smart_ordering().then(|| {
            let now = now_ms();
            let tasks = &self.catalog.tasks;
            let keys = context.as_ref().map_or(&[][..], |c| &c.keys[..]);
            if keys.is_empty() {
                return SmartOrder::most_recent(tasks);
            }
            let assocs = self.learned_associations(keys, now, false);
            self.smart_order_for(&TargetScores::from_scored(score(keys, &assocs, now)), now)
        });
        PickerContext { context, order }
    }

    /// The catalog's tasks in Smart order for these scores.
    pub(crate) fn smart_order_for(&self, scores: &TargetScores, now: Millis) -> SmartOrder {
        let tasks = &self.catalog.tasks;
        if scores.is_empty() {
            return SmartOrder::most_recent(tasks);
        }
        let mut order = smart_order(tasks, &self.usage(now), scores, now);
        // A project suggestion must be one the picker can show.
        if order.project.as_ref().is_some_and(|(p, _)| self.catalog.project(*p).is_none()) {
            order.project = None;
        }
        order
    }

    fn usage(&self, now: Millis) -> HashMap<TaskId, Usage> {
        self.store.task_usage(self.provider_key(), now - USAGE_WINDOW_MS).unwrap_or_default()
    }

    fn target_project(&self, target: Target) -> Option<ProjectId> {
        match target {
            Target::Project(p) => Some(p),
            Target::Task(t) => self.catalog.task(t).map(|t| t.project_id),
        }
    }

    /// The user started `task` from the picker opened in `picked.context`.
    pub fn learn_start(&mut self, task: TaskId, picked: &PickerContext) {
        if !self.settings.context_enabled {
            return;
        }
        let Some(project) = self.catalog.task(task).map(|t| t.project_id) else { return };
        let passed_over = picked
            .top_suggestion(&self.catalog.tasks)
            .filter(|(target, _)| self.target_project(*target) != Some(project));
        let choice = Choice {
            task,
            project,
            keys: picked.context.as_ref().map_or(&[], |c| &c.keys),
            passed_over,
            timeline: self.settings.context_timeline,
        };
        let provider = self.provider_key();
        learn_choice(&mut self.store, provider, &choice, now_ms());
    }

    /// "Not this": the suggestion of `target` for `key` is wrong.
    pub fn context_not_this(&mut self, target: Target, key: &ContextKey) {
        self.context.carry.clear();
        let _ = self.store.context_feedback(
            self.provider_key(),
            std::slice::from_ref(key),
            target,
            Feedback::Wrong,
            now_ms(),
        );
    }

    /// "Not this" for a carried suggestion, in a context with `keys`. Whether
    /// anything was learned.
    pub fn carry_not_this(&mut self, target: Target, keys: &[ContextKey]) -> bool {
        self.context.carry.clear();
        let provider = self.provider_key();
        reject_carried(&mut self.store, provider, keys, target, now_ms())
    }

    /// Pins `key` to `target`.
    pub fn pin_context(&mut self, key: &ContextKey, target: Target) -> Result<(), String> {
        self.context.carry.clear();
        self.store
            .pin_context(self.provider_key(), key, target, now_ms())
            .map_err(|e| format!("could not pin: {e}"))
    }

    /// The Learned list in Settings.
    pub fn associations(&self) -> Vec<AssociationRow> {
        let now = now_ms();
        self.learned_associations(&[], now, true);
        let stored = self.store.all_context_associations(self.provider_key()).unwrap_or_default();
        let cache = self.context.time_cache.data.borrow();
        learned_rows(stored, cache.as_ref().map_or(&[], |c| &c.evidence), now)
    }

    pub fn set_association_pinned(
        &mut self,
        row: &AssociationRow,
        pinned: bool,
        cx: &mut Cx<Self>,
    ) {
        self.context.carry.clear();
        let provider = self.provider_key();
        pin_row(&mut self.store, provider, row, pinned, now_ms());
        cx.notify();
    }

    pub fn forget_association(&mut self, row: &AssociationRow, cx: &mut Cx<Self>) {
        let provider = self.provider_key();
        forget_row(&mut self.store, provider, row, now_ms());
        self.end_stretch();
        cx.notify();
    }

    /// Whether a pin makes a context with `keys` look like `suggestion`.
    pub(crate) fn suggestion_pinned(&self, keys: &[ContextKey], suggestion: Suggestion) -> bool {
        rows_behind(self.associations(), keys, suggestion, now_ms())
            .iter()
            .any(|r| r.association.pinned)
    }

    /// Unpins, or else forgets, what makes a context with `keys` look like
    /// `suggestion`.
    pub(crate) fn drop_suggestion(
        &mut self,
        keys: &[ContextKey],
        suggestion: Suggestion,
        unpin: bool,
        cx: &mut Cx<Self>,
    ) {
        let now = now_ms();
        let rows = rows_behind(self.associations(), keys, suggestion, now);
        let provider = self.provider_key();
        drop_rows(&mut self.store, provider, &rows, unpin, now);
        self.end_stretch();
        cx.notify();
    }

    /// Forgets everything learned about these keys.
    pub fn forget_context(&mut self, keys: &[ContextKey], cx: &mut Cx<Self>) {
        for k in keys {
            let _ = self.store.forget_context(self.provider_key(), k);
        }
        self.end_stretch();
        self.debug.clear();
        cx.notify();
    }

    pub fn forget_all_associations(&mut self, cx: &mut Cx<Self>) {
        let _ = self.store.forget_all_associations();
        self.end_stretch();
        cx.notify();
    }

    /// Display name of an association's target, e.g. "Website · WSP".
    pub fn target_label(&self, target: Target) -> Option<String> {
        match target {
            Target::Project(p) => self.catalog.project(p).map(|p| {
                if p.client.is_empty() {
                    p.name.clone()
                } else {
                    format!("{} ({})", p.name, p.client)
                }
            }),
            Target::Task(t) => self.catalog.task(t).map(|t| format!("{} · {}", t.name, t.project)),
        }
    }

    /// Excludes an app, site or workspace and forgets what was recorded.
    pub fn exclude_context(&mut self, kind: ExclusionKind, value: &str, cx: &mut Cx<Self>) {
        if let Err(e) = self.store.add_exclusion(kind, value) {
            eprintln!("quarter: could not save exclusion: {e}");
        }
        self.context.exclusions = self.store.context_exclusions().unwrap_or_default();
        // The open interval may be in what was just excluded.
        self.context.consolidator = Consolidator::default();
        self.context.current = None;
        self.end_stretch();
        self.debug.clear();
        cx.notify();
    }

    pub fn remove_exclusion(&mut self, kind: ExclusionKind, value: &str, cx: &mut Cx<Self>) {
        let _ = self.store.remove_exclusion(kind, value);
        self.context.exclusions = self.store.context_exclusions().unwrap_or_default();
        cx.notify();
    }

    /// What the current context can be excluded as: (kind, value, label).
    pub fn exclusion_candidates(&self) -> Vec<(ExclusionKind, String, String)> {
        let Some(ctx) = self.current_context() else { return Vec::new() };
        let mut out = Vec::new();
        if let Some(k) = ctx.key(ContextKind::Host) {
            let host = k.value.split(':').next().unwrap_or(&k.value).to_string();
            out.push((ExclusionKind::Host, host.clone(), format!("site {host}")));
        }
        if let Some(k) = ctx.key(ContextKind::Workspace) {
            out.push((ExclusionKind::Workspace, k.value.clone(), format!("workspace {}", k.value)));
        }
        if !ctx.app.is_empty() {
            out.push((ExclusionKind::App, ctx.app.clone(), format!("app {}", ctx.app_name)));
        }
        out
    }

    pub fn clear_activity(&mut self, cx: &mut Cx<Self>) {
        self.context.consolidator = Consolidator::default();
        let _ = self.store.clear_activity();
        self.end_stretch();
        self.debug.clear();
        cx.notify();
    }

    pub fn activity_count(&self) -> i64 {
        self.store.activity_count().unwrap_or(0)
    }

    /// Pauses or resumes collection (saved like any setting).
    pub fn set_context_paused(&mut self, paused: bool, cx: &mut Cx<Self>) {
        if self.settings.context_paused == paused {
            return;
        }
        self.settings.context_paused = paused;
        let _ = self.store.set_setting("context.paused", if paused { "1" } else { "0" });
        self.sync_context(cx);
        cx.notify();
    }

    // ---- Review Time -------------------------------------------------------------

    /// Untracked or possibly misclassified time in `[start, end)`, from the
    /// activity timeline. Empty unless the timeline is on.
    pub fn review_suggestions(&self, start: Millis, end: Millis) -> Vec<ReviewSuggestion> {
        if !self.settings.context_enabled || !self.settings.context_timeline {
            return Vec::new();
        }
        let Ok(intervals) = self.store.intervals_between(self.provider_key(), start, end) else {
            return Vec::new();
        };
        if intervals.is_empty() {
            return Vec::new();
        }
        const UNKNOWN: ProjectId = ProjectId(u32::MAX);
        let mut tracked: Vec<TrackedSpan> = self
            .sessions
            .iter()
            .filter(|s| !s.status.gone())
            .map(|s| TrackedSpan {
                start: s.started_at,
                end: s.ended_at,
                task: s.task_id,
                project: self.catalog.task(s.task_id).map_or(UNKNOWN, |t| t.project_id),
            })
            .collect();
        if let Some(active) = self.state().running() {
            tracked.push(TrackedSpan {
                start: active.started_at,
                end: now_ms(),
                task: active.task_id,
                project: self.catalog.task(active.task_id).map_or(UNKNOWN, |t| t.project_id),
            });
        }
        let catalog = &self.catalog;
        suggest(
            &intervals,
            &tracked,
            |t| catalog.task(t).map(|t| t.project_id),
            quarter_core::context::review::MIN_SUGGESTION,
        )
        .into_iter()
        .filter(|s| {
            !matches!(s.kind, SuggestionKind::Misclassified { tracked, .. } if tracked == UNKNOWN)
                && self.catalog.project(s.project).is_some()
                && !self.context.dismissed.contains(&(s.start, s.end))
                && s.start >= start
        })
        .collect()
    }

    /// The task an untracked-time suggestion would be added to.
    pub fn suggestion_task(&self, s: &ReviewSuggestion) -> Option<TaskId> {
        match s.target {
            Target::Task(t) if self.catalog.task(t).is_some() => Some(t),
            _ => self
                .catalog
                .task_indices_in(s.project)
                .first()
                .map(|&i| self.catalog.tasks[i as usize].id),
        }
    }

    /// Adds an untracked-time suggestion as a draft entry (an undoable time
    /// edit). Only on the user's explicit confirmation.
    pub fn accept_suggestion(
        &mut self,
        s: &ReviewSuggestion,
        cx: &mut Cx<Self>,
    ) -> Result<String, String> {
        if s.kind != SuggestionKind::Untracked {
            return Err("Only untracked time can be added".into());
        }
        let task = self.suggestion_task(s).ok_or("No task to add this time to")?;
        let name = self.catalog.task(task).map(|t| t.name.clone()).unwrap_or_default();
        let plan = Plan {
            created: vec![NewEntry {
                task_id: task,
                started_at: s.start,
                ended_at: s.end,
                note: String::new(),
                billable_ms: None,
                sources: Vec::new(),
            }],
            ..Plan::default()
        };
        let summary = format!("Added {} to {name}", quarter_core::format::hm(s.end - s.start));
        self.apply_time_edit("context suggestion", &summary, &plan, cx)?;
        self.context.dismissed.insert((s.start, s.end));
        Ok(summary)
    }

    pub fn dismiss_suggestion(&mut self, s: &ReviewSuggestion, cx: &mut Cx<Self>) {
        self.context.dismissed.insert((s.start, s.end));
        cx.notify();
    }
}

#[cfg(test)]
mod learning_tests {
    use quarter_core::context::{ActivityState, Interval};
    use quarter_core::{Tracker, TrackerConfig};
    use quarter_storage::{EditInput, NewSessions, TaskLabel};

    use super::*;

    const P: &str = "mock";
    const NOW: Millis = HOUR;

    fn key(value: &str) -> ContextKey {
        ContextKey::new(ContextKind::Host, value)
    }

    fn studio() -> ContextKey {
        key("studio.example")
    }

    fn save(store: &mut Store, start: Millis, end: Millis, keys: &[ContextKey]) {
        let iv = Interval {
            start,
            end,
            state: ActivityState::Active,
            context: Context { keys: keys.to_vec(), ..Context::default() },
            suggestion: None,
            confidence: 0.0,
            source: Default::default(),
        };
        store.save_interval(P, &iv).unwrap();
    }

    /// An hour tracked on a project while `studio.example` was in front.
    fn tracked_hour() -> (Store, EvidenceCache, TaskId, ProjectId) {
        let mut store = Store::open_in_memory().unwrap();
        let project = store.create_local_project("Studio").unwrap();
        let task = store.create_local_task("local", project, "Design").unwrap();
        let label = |_| Some(TaskLabel { name: "Design", project: "Studio", client: "Example" });
        let mut tracker = Tracker::new(TrackerConfig::default(), quarter_core::TimerState::Idle);
        for t in [tracker.start(task, 0).unwrap(), tracker.stop(HOUR).unwrap()] {
            store.apply(&t, label, NewSessions::drafts("local")).unwrap();
        }
        save(&mut store, 0, HOUR, &[studio()]);
        (store, EvidenceCache::default(), task, project)
    }

    /// Time support of `studio.example` (0 when nothing is known about it).
    fn support(cache: &EvidenceCache, store: &Store, provider: &str, refresh: bool) -> f64 {
        let rows = cache.lookup(store, provider, (true, 30), &[studio()], NOW, refresh);
        rows.first().map_or(0.0, |a| a.tracked_support)
    }

    fn rows(cache: &EvidenceCache, store: &Store) -> Vec<AssociationRow> {
        support(cache, store, P, true);
        let evidence = cache.data.borrow().as_ref().unwrap().evidence.clone();
        learned_rows(store.all_context_associations(P).unwrap(), &evidence, NOW)
    }

    #[test]
    fn soft_changes_keep_totals_until_the_next_observation() {
        let (mut store, cache, task, _) = tracked_hour();
        assert_eq!(support(&cache, &store, P, false), 0.0, "the picker never builds totals");
        let hour = support(&cache, &store, P, true);
        assert!(hour > 0.0);
        store.set_setting("unrelated", "1").unwrap();
        assert_eq!(support(&cache, &store, P, false), hour);

        // Half of the session is removed.
        let id = store.recent_sessions(1).unwrap()[0].id;
        let half = NewEntry {
            task_id: task,
            started_at: 0,
            ended_at: 30 * MINUTE,
            note: String::new(),
            billable_ms: None,
            sources: vec![id],
        };
        store
            .apply_edit(&EditInput {
                request: "",
                summary: "",
                superseded: &[id],
                created: &[half],
                provider: "local",
                rounding: quarter_core::RoundingPolicy::default(),
                align_ms: 0,
                utc_offset_ms: &|_| 0,
                now: NOW,
                release: false,
                expect_remote: None,
            })
            .unwrap()
            .unwrap();
        assert_eq!(support(&cache, &store, P, false), hour);
        let halved = support(&cache, &store, P, true);
        assert!(halved > 0.0 && halved < hour);
    }

    #[test]
    fn privacy_changes_drop_totals_at_once() {
        type Change = fn(&mut Store, Target);
        let changes: [(&str, Change); 5] = [
            ("clear", |s, _| assert!(s.clear_activity().is_ok())),
            ("forget row", |s, t| s.forget_time(P, Some(&studio()), Some(t), NOW).unwrap()),
            ("forget key", |s, _| assert!(s.forget_context(P, &studio()).is_ok())),
            ("forget all", |s, _| assert!(s.forget_all_associations().is_ok())),
            ("exclude", |s, _| s.add_exclusion(ExclusionKind::Host, "studio.example").unwrap()),
        ];
        for (name, change) in changes {
            let (mut store, cache, _, project) = tracked_hour();
            assert!(support(&cache, &store, P, true) > 0.0, "{name}: before");
            change(&mut store, Target::Project(project));
            assert_eq!(support(&cache, &store, P, false), 0.0, "{name}: at once");
            assert!(cache.data.borrow().is_none(), "{name}: totals are dropped");
            assert_eq!(support(&cache, &store, P, true), 0.0, "{name}: after a rebuild");
        }
    }

    #[test]
    fn turning_the_timeline_off_or_changing_provider_drops_totals() {
        let (store, cache, ..) = tracked_hour();
        assert!(support(&cache, &store, P, true) > 0.0);
        assert_eq!(support(&cache, &store, "other", false), 0.0);
        assert!(cache.data.borrow().is_none());

        assert!(support(&cache, &store, P, true) > 0.0);
        assert!(cache.lookup(&store, P, (false, 30), &[studio()], NOW, true).is_empty());
        assert!(cache.data.borrow().is_none());
    }

    #[test]
    fn time_only_rows_can_be_pinned_and_forgotten() {
        let (mut store, cache, _, project) = tracked_hour();
        let row = rows(&cache, &store).remove(0);
        assert_eq!((row.id, row.association.target), (-1, Target::Project(project)));
        assert!(row.association.tracked_support > 0.0);

        pin_row(&mut store, P, &row, true, NOW);
        let pinned = rows(&cache, &store);
        assert_eq!(pinned.len(), 1, "the same row, now stored");
        assert!(pinned[0].association.pinned && pinned[0].id >= 0);
        pin_row(&mut store, P, &pinned[0], false, NOW);
        assert!(!rows(&cache, &store)[0].association.pinned);

        let (mut store, cache, ..) = tracked_hour();
        let row = rows(&cache, &store).remove(0);
        forget_row(&mut store, P, &row, NOW);
        assert!(rows(&cache, &store).is_empty());
        assert_eq!(store.activity_count().unwrap(), 1, "Review Time keeps the activity");
    }

    #[test]
    fn a_suggestion_is_unpinned_first_and_then_forgotten() {
        let (mut store, cache, task, project) = tracked_hour();
        let suggestion = Suggestion { task: Some(task), project };
        let keys = [studio()];
        let other_project = Target::Project(ProjectId(99));
        store.context_feedback(P, &keys, Target::Task(task), Feedback::Confirmed, NOW).unwrap();
        store.context_feedback(P, &keys, other_project, Feedback::Confirmed, NOW).unwrap();
        let elsewhere = [key("elsewhere.example")];
        let target = Target::Project(project);
        store.context_feedback(P, &elsewhere, target, Feedback::Confirmed, NOW).unwrap();
        store.pin_context(P, &studio(), target, NOW).unwrap();
        let behind = |store: &Store| rows_behind(rows(&cache, store), &keys, suggestion, NOW);

        let pinned = behind(&store);
        assert_eq!(pinned.len(), 2, "the task and its project, in this context only");
        drop_rows(&mut store, P, &pinned, true, NOW);
        let learned = behind(&store);
        assert_eq!(learned.len(), 2, "unpinning forgets nothing");
        assert!(learned.iter().all(|r| !r.association.pinned));

        drop_rows(&mut store, P, &learned, false, NOW);
        assert!(behind(&store).is_empty());
        assert_eq!(rows(&cache, &store).len(), 2, "other associations stay");
    }

    #[test]
    fn forgetting_a_suggestion_keeps_pins_and_not_this() {
        let mut store = Store::open_in_memory().unwrap();
        let suggestion = Suggestion { task: None, project: ProjectId(1) };
        let target = Target::Project(ProjectId(1));
        let keys = [key("pinned.example"), key("wrong.example")];
        store.pin_context(P, &keys[0], target, NOW).unwrap();
        store.context_feedback(P, &keys[1..], target, Feedback::Wrong, NOW).unwrap();
        let all = store.all_context_associations(P).unwrap();
        let behind = rows_behind(all, &keys, suggestion, NOW);
        assert_eq!(behind.len(), 1);
        // Pinned after the notification offered to forget it.
        drop_rows(&mut store, P, &behind, false, NOW);
        assert_eq!(store.all_context_associations(P).unwrap().len(), 2);
    }

    fn evidence(value: &str, project: u32) -> TimeEvidence {
        TimeEvidence {
            key: key(value),
            project: ProjectId(project),
            millis: HOUR,
            decayed_millis: HOUR as f64,
        }
    }

    #[test]
    fn equal_rows_always_come_in_the_same_order() {
        let mut times: Vec<_> =
            (0..20).rev().map(|i| evidence(&format!("{i:02}.example"), 1)).collect();
        times.extend([evidence("shared.example", 2), evidence("shared.example", 1)]);
        let order = |times: &[TimeEvidence]| -> Vec<_> {
            learned_rows(Vec::new(), times, NOW)
                .into_iter()
                .map(|r| (r.association.key.value, r.association.target))
                .collect()
        };
        let first = order(&times);
        assert_eq!(first[0].0, "00.example");
        times.reverse();
        assert_eq!(order(&times), first);
        let shared: Vec<_> =
            first.iter().filter(|r| r.0 == "shared.example").map(|r| r.1).collect();
        assert_eq!(shared, [Target::Project(ProjectId(1)), Target::Project(ProjectId(2))]);
    }

    #[test]
    fn not_this_rows_are_always_shown() {
        let mut store = Store::open_in_memory().unwrap();
        let target = Target::Project(ProjectId(1));
        let wrong: Vec<_> = (0..45).map(|i| key(&format!("wrong{i}.example"))).collect();
        store.context_feedback(P, &wrong, target, Feedback::Wrong, NOW).unwrap();
        store.pin_context(P, &key("pinned.example"), target, NOW).unwrap();
        let times: Vec<_> = (0..60).map(|i| evidence(&format!("t{i}.example"), 1)).collect();
        let all = learned_rows(store.all_context_associations(P).unwrap(), &times, NOW);
        assert_eq!(all.len(), 106);
        let shown = shown_rows(&all);
        assert!(shown[0].association.pinned);
        assert_eq!(shown.iter().filter(|r| r.association.wrong_block).count(), 45);
        assert_eq!(shown.len(), 1 + 45 + LEARNED_ROWS);
        assert_eq!(shown_rows(&all[..3]).len(), 3);
    }

    /// The platform layer knows nothing of `normalize`, so each has its list.
    #[test]
    fn folders_are_read_exactly_where_they_are_used() {
        use quarter_core::context::normalize::{BROWSERS, FOLDER_APPS, shows_folder};
        let others = ["com.jetbrains.PhpStorm", "com.sublimetext.4", "com.apple.Preview", ""];
        for bundle in FOLDER_APPS.iter().copied().flatten().chain(BROWSERS).copied().chain(others) {
            assert_eq!(
                quarter_platform::context::shows_folder(bundle),
                shows_folder(bundle),
                "{bundle}"
            );
        }
    }

    #[test]
    fn a_carried_suggestion_is_never_passed_over() {
        let task = |id, project| quarter_core::Task {
            id: TaskId(id),
            project_id: ProjectId(project),
            name: String::new(),
            project: String::new(),
            client: String::new(),
            mine: false,
            pending: false,
        };
        let tasks = [task(1, 7), task(2, 8)];
        let usage = HashMap::from([(TaskId(1), Usage { last_used: NOW, count: 1 })]);
        for (usage, promoted) in [(usage, 1), (HashMap::new(), 0)] {
            let guess = Guess {
                target: Target::Project(ProjectId(7)),
                confidence: 0.5,
                source: GuessSource::Carry,
                key: studio(),
            };
            let order = promote_carried(&tasks, &usage, &guess, NOW);
            assert_eq!(order.promoted(), promoted);
            let picker = PickerContext { context: None, order: Some(order) };
            assert_eq!(picker.top_suggestion(&tasks), None);
        }
    }

    #[test]
    fn not_this_on_a_carried_guess_blocks_the_context_not_its_origin() {
        let (mut store, _, _, project) = tracked_hour();
        let target = Target::Project(project);
        let origin = [studio()];
        store.context_feedback(P, &origin, target, Feedback::Confirmed, NOW).unwrap();
        let before = store.context_associations(P, &origin).unwrap();

        let app = ContextKey::new(ContextKind::App, "com.example.editor");
        let here = key("other.example");
        assert!(reject_carried(&mut store, P, &[here.clone(), app.clone()], target, NOW));
        let blocked = store.context_associations(P, &[here]).unwrap();
        assert!(blocked.iter().any(|a| a.target == target && a.wrong_block));
        assert_eq!(store.context_associations(P, &origin).unwrap(), before);

        // An app alone is in front for every project: nothing is learned.
        assert!(!reject_carried(&mut store, P, std::slice::from_ref(&app), target, NOW));
        assert!(!reject_carried(&mut store, P, &[], target, NOW));
        assert!(store.context_associations(P, &[app]).unwrap().is_empty());
    }

    #[test]
    fn a_choice_confirms_reinforces_and_rejects() {
        let mut store = Store::open_in_memory().unwrap();
        let (task, project) = (TaskId(1), Target::Project(ProjectId(1)));
        let other = Target::Project(ProjectId(2));
        let (front, known, unknown, brief) =
            (studio(), key("known.example"), key("unknown.example"), key("brief.example"));
        store
            .context_feedback(P, std::slice::from_ref(&known), project, Feedback::Confirmed, 0)
            .unwrap();
        store
            .context_feedback(P, std::slice::from_ref(&brief), project, Feedback::Confirmed, 0)
            .unwrap();
        let seen = [front.clone(), known.clone(), unknown.clone()];
        save(&mut store, NOW - 5 * MINUTE, NOW - MINUTE, &seen);
        save(&mut store, NOW - MINUTE, NOW - MINUTE / 2, std::slice::from_ref(&brief));
        let mut choice = Choice {
            task,
            project: ProjectId(1),
            keys: std::slice::from_ref(&front),
            passed_over: Some((other, front.clone())),
            timeline: false,
        };
        let find = |store: &Store, key: &ContextKey, target| {
            let rows = store.context_associations(P, std::slice::from_ref(key)).unwrap();
            rows.into_iter().find(|a| a.target == target)
        };

        learn_choice(&mut store, P, &choice, NOW);
        for target in [Target::Task(task), project] {
            let a = find(&store, &front, target).unwrap();
            assert_eq!((a.positive, a.observations), (1, 0));
        }
        let rejected = find(&store, &front, other).unwrap();
        assert_eq!((rejected.negative, rejected.wrong_block), (1, false));
        assert_eq!(find(&store, &known, project).unwrap().observations, 0, "timeline off");

        choice.timeline = true;
        choice.passed_over = None;
        learn_choice(&mut store, P, &choice, NOW);
        assert_eq!(find(&store, &known, project).unwrap().observations, 1);
        assert_eq!(find(&store, &brief, project).unwrap().observations, 0, "under a minute");
        assert!(find(&store, &unknown, project).is_none(), "seeing it creates nothing");
        assert_eq!(find(&store, &front, project).unwrap().observations, 0, "confirmed instead");
        assert_eq!(find(&store, &front, other).unwrap().negative, 1);
    }
}
