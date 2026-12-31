//! Demo mode, used by the website's live demo (the web build, where it is
//! always on) and natively with `QUARTER_DEMO=1`, with the mock provider.
//!
//! * [`seed`] fills an empty database with a believable working week, so
//!   Review Time has something to show.
//! * [`listen`] takes the menu commands: the page draws a stand-in for the
//!   menu bar, which the browser does not have. On the web the page calls the
//!   exported `quarterCommand`; natively they are lines on stdin.
//! * [`report_tray`] tells the page what the menu bar would show.

use quarter_core::{HOUR, MINUTE, Millis, RemoteTime, TaskId, Tracker, TrackerConfig, now_ms};
use quarter_platform::{EventSink, PlatformEvent, TrayStatus, utc_offset_secs};
use quarter_storage::{
    EntryEdit, NewSessions, RemoteRead, SessionRecord, Store, SubmitStatus, TaskLabel,
};

use crate::settings::MOCK_TASKS;

pub fn enabled() -> bool {
    cfg!(target_family = "wasm") || std::env::var_os("QUARTER_DEMO").is_some()
}

/// One working day: (start, minutes, task slot, note). Starts are minutes
/// after local midnight; slots index the user's tasks, or [`MEETING`].
type Day = &'static [(i64, i64, usize, &'static str)];

const DAYS: &[Day] = &[
    &[
        (9 * 60 + 5, 50, 0, "Kickoff call with the client"),
        (10 * 60, 95, 1, ""),
        (11 * 60 + 45, 30, MEETING, "Internal team meeting"),
        (12 * 60 + 45, 120, 2, "Second pass after feedback"),
        (15 * 60, 40, 3, ""),
        (15 * 60 + 50, 70, 0, "Follow-up notes"),
    ],
    &[
        (8 * 60 + 50, 35, 4, "Inbox and planning"),
        (9 * 60 + 30, 140, 5, ""),
        (13 * 60, 85, 1, "Pairing session"),
        (14 * 60 + 35, 110, 6, ""),
    ],
    &[
        (9 * 60 + 15, 60, 7, "Weekly sync"),
        (10 * 60 + 20, 100, 2, ""),
        (13 * 60 + 10, 45, 8, "Estimate for the change request"),
        (14 * 60, 125, 5, ""),
        (16 * 60 + 15, 25, 4, ""),
    ],
    &[
        (9 * 60, 115, 9, ""),
        (11 * 60 + 5, 50, 3, "Review with the team"),
        (13 * 60 + 30, 150, 6, "Implementation"),
    ],
    &[
        (8 * 60 + 45, 30, 4, "Plan the week"),
        (9 * 60 + 20, 90, 0, ""),
        (11 * 60, 55, 7, "Client call"),
        (13 * 60 + 15, 105, 9, ""),
        (15 * 60 + 10, 65, 8, ""),
    ],
];

/// How many of the user's tasks the week draws from.
const SLOTS: usize = 10;

/// The slot of an internal meeting: a task of the "Internal" client that is
/// billable by default, so the reel can show marking it non-billable (B).
const MEETING: usize = usize::MAX;

/// Seeds an empty database with the mock catalog and about a week of
/// recorded time: drafts for the last two working days and today, entries
/// already submitted before that. Does nothing once anything was tracked.
///
/// Today stops at the current time, but the latest work is the same at any
/// hour: the Task Picker lists it first, and the website shows a picture of
/// that list until the demo has loaded.
pub fn seed(store: &mut Store) {
    let now = now_ms();
    let mut seeded = try_seed(store, now);
    // For looking at the conflict views.
    if seeded.is_ok() && std::env::var_os("QUARTER_DEMO_CONFLICTS").is_some() {
        seeded = seed_conflicts(store, now).map(drop);
    }
    if let Err(e) = seeded {
        eprintln!("quarter: demo data not seeded: {e}");
    }
}

/// Sends the three latest drafts, then has each of them changed on both sides:
/// returns a conflict over the time and description, one deleted at the
/// provider and one deleted here.
pub(crate) fn seed_conflicts(
    store: &mut Store,
    now: Millis,
) -> Result<[i64; 3], Box<dyn std::error::Error>> {
    let drafts = store.recent_sessions(1000)?.into_iter();
    let drafts: Vec<_> = drafts.filter(|s| s.status == SubmitStatus::Draft).take(3).collect();
    let [fields, gone_there, gone_here] = &drafts[..] else {
        return Err("too few drafts for conflicts".into());
    };
    for s in &drafts {
        store.queue(&[s.id])?;
        store.mark_sending(s.id)?;
        store.mark_sent(s.id, &format!("demo-{}", s.id), "demo", now)?;
    }
    // What the provider has now: as sent, but for what `change` changes.
    let there = |store: &Store, s: &SessionRecord, change: &dyn Fn(&mut RemoteTime)| {
        let mut entry = RemoteTime {
            id: format!("demo-{}", s.id),
            task_id: store.task_remote_id(s.task_id)?.unwrap_or_default(),
            task_name: s.task_name.clone(),
            project_id: String::new(),
            project_name: s.project.clone(),
            client: s.client.clone(),
            started_at: Some(s.submit_start),
            minutes: (s.billable_ms + 30_000) / MINUTE,
            description: s.note.clone(),
            billable: s.billable,
        };
        change(&mut entry);
        Ok::<_, quarter_storage::Error>(entry)
    };
    let edit = |id, start, billable_ms, note: &str| EntryEdit {
        id,
        start: Some(start),
        billable_ms,
        note: note.into(),
        billable: None,
    };
    let entries = [
        there(store, fields, &|t| {
            t.started_at = Some(fields.submit_start + 30 * MINUTE);
            t.description = "Header and footer, as agreed".into();
        })?,
        there(store, gone_here, &|t| {
            t.minutes += 15;
            t.description = "Added the estimate".into();
        })?,
    ];
    store.edit_entries(
        &[
            edit(fields.id, fields.submit_start - 30 * MINUTE, fields.billable_ms, "Header rework"),
            edit(gone_there.id, gone_there.submit_start, gone_there.billable_ms, "Client notes"),
        ],
        false,
    )?;
    store.discard(&[gone_here.id], false)?;
    store.apply_remote_times(&RemoteRead {
        provider: "mock",
        account: "demo",
        entries: &entries,
        gone: &[format!("demo-{}", gone_there.id)],
        import: false,
        now,
    })?;
    Ok([fields.id, gone_there.id, gone_here.id])
}

/// [`seed`] as of `now`.
pub(crate) fn try_seed(store: &mut Store, now: Millis) -> Result<(), Box<dyn std::error::Error>> {
    if store.session_count()? > 0 {
        return Ok(());
    }
    let (projects, tasks) = quarter_core::mock::mock_remote(MOCK_TASKS);
    store.sync_projects("mock", &projects)?;
    let mine: Vec<_> = tasks.into_iter().filter(|t| t.mine).collect();
    store.sync_my_tasks("mock", &mine)?;
    let catalog = store.load_catalog("mock")?;
    let internal = |p: &str| projects.iter().any(|rp| rp.id == p && rp.client == "Internal");
    let meeting = mine
        .iter()
        .find(|t| t.billable == Some(true) && internal(&t.project_id))
        .and_then(|rt| catalog.tasks.iter().find(|t| t.client == "Internal" && t.name == rt.name))
        .map(|t| t.id);
    // Spread the slots over different clients so the week looks varied.
    let mut slots: Vec<TaskId> = Vec::new();
    let mut clients: Vec<&str> = Vec::new();
    for task in catalog.tasks.iter().filter(|t| t.mine) {
        if !clients.contains(&task.client.as_str()) {
            clients.push(&task.client);
            slots.push(task.id);
        }
        if slots.len() == SLOTS {
            break;
        }
    }
    if slots.is_empty() {
        return Err("no tasks in the mock catalog".into());
    }

    let mut days = working_days_before(now, DAYS.len());
    days.push(local_midnight(now)); // today, up to now
    let today = days.len() - 1;
    // When there was work (age in days, start, end), and what it was: both oldest first.
    let (mut times, mut work) = (Vec::new(), Vec::new());
    for (i, midnight) in days.iter().enumerate() {
        for &(start, minutes, slot, note) in DAYS[i % DAYS.len()] {
            let started = midnight + start * MINUTE;
            let jitter = (slot % SLOTS) as Millis * 37_000 % MINUTE;
            let ended = started + minutes * MINUTE + jitter;
            if ended <= now {
                times.push((today - i, started, ended));
            }
            work.push((slot, note));
        }
    }
    // Matched up from the latest back, so early in the day the oldest work is
    // left out rather than the newest.
    let skipped = work.len() - times.len();
    let mut tracker = Tracker::new(TrackerConfig::default(), Default::default());
    let mut submitted = Vec::new();
    for ((age, started, ended), &(slot, note)) in times.into_iter().zip(&work[skipped..]) {
        let task = match slot {
            MEETING => meeting.unwrap_or(slots[0]),
            _ => slots[slot % slots.len()],
        };
        let label = |id: TaskId| {
            catalog.task(id).map(|t| TaskLabel {
                name: &t.name,
                project: &t.project,
                client: &t.client,
            })
        };
        let new = NewSessions {
            provider: "mock",
            auto_submit: false,
            align_ms: 0,
            utc_offset_ms: Millis::from(utc_offset_secs(started)) * 1000,
        };
        store.apply(&tracker.start(task, started)?, label, new)?;
        if let Some(id) = store.apply(&tracker.stop(ended)?, label, new)? {
            if !note.is_empty() {
                store.set_note(id, note)?;
            }
            if age >= 3 {
                submitted.push(id);
            }
        }
    }
    // Older days were already submitted; the recent ones await review.
    store.queue(&submitted)?;
    for &id in &submitted {
        store.mark_sending(id)?;
        store.mark_sent(id, &format!("demo-{id}"), "demo", now)?;
    }
    Ok(())
}

/// Local midnight of the day containing `ts`.
fn local_midnight(ts: Millis) -> Millis {
    let offset = Millis::from(utc_offset_secs(ts)) * 1000;
    let day = 24 * HOUR;
    (ts + offset).div_euclid(day) * day - offset
}

/// The local midnights of the `count` working days before `ts`, oldest first.
fn working_days_before(ts: Millis, count: usize) -> Vec<Millis> {
    let mut days = Vec::with_capacity(count);
    let mut midnight = local_midnight(ts);
    while days.len() < count {
        // Step back a day; noon avoids landing on the wrong side of a DST change.
        midnight = local_midnight(midnight - 12 * HOUR);
        let weekday = (midnight + Millis::from(utc_offset_secs(midnight)) * 1000)
            .div_euclid(24 * HOUR)
            .rem_euclid(7); // 0 = Thursday (1970-01-01)
        if weekday != 2 && weekday != 3 {
            days.push(midnight); // not Saturday or Sunday
        }
    }
    days.reverse();
    days
}

/// What the menu bar shows now: (title, detail), as last reported.
static LAST: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);

/// Tells the page what the menu bar would show, whenever it changes: on the
/// web through `window.quarterTray(title, detail)`, natively as a stdout line
/// `tray<TAB><title><TAB><detail>` (both empty when idle).
pub fn report_tray(status: &TrayStatus) {
    let clean = |s: &Option<String>| s.as_deref().unwrap_or("").trim().replace(['\t', '\n'], " ");
    let next = (clean(&status.title), clean(&status.detail));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.as_ref() == Some(&next) {
        return;
    }
    #[cfg(target_family = "wasm")]
    let _ = web::tray(&next.0, &next.1); // no page listening is fine
    #[cfg(not(target_family = "wasm"))]
    println!("tray\t{}\t{}", next.0, next.1);
    *last = Some(next);
}

/// The event the menu bar would send for one of the page's commands.
pub(crate) fn command(name: &str) -> Option<PlatformEvent> {
    Some(match name.trim() {
        "palette" => PlatformEvent::OpenPalette,
        "toggle" => PlatformEvent::TogglePalette,
        "history" => PlatformEvent::ShowHistory,
        "settings" => PlatformEvent::ShowSettings,
        "email" => PlatformEvent::ImportEmail,
        "stop" => PlatformEvent::StopTimer,
        "quit" => PlatformEvent::Quit,
        _ => return None,
    })
}

#[cfg(not(target_family = "wasm"))]
pub fn listen(sink: EventSink) {
    use std::io::BufRead;
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            match command(&line) {
                Some(event) => sink(event),
                None => eprintln!("quarter: unknown demo command {line:?}"),
            }
        }
    });
}

#[cfg(target_family = "wasm")]
pub fn listen(sink: EventSink) {
    web::SINK.with(|s| *s.borrow_mut() = Some(sink));
}

/// The page bridge of the web build.
#[cfg(target_family = "wasm")]
mod web {
    use std::cell::RefCell;

    use quarter_platform::EventSink;
    use wasm_bindgen::prelude::*;

    thread_local! {
        pub static SINK: RefCell<Option<EventSink>> = const { RefCell::new(None) };
    }

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(catch, js_namespace = window, js_name = quarterTray)]
        pub fn tray(title: &str, detail: &str) -> Result<(), JsValue>;
    }

    /// Reset Demo: forgets the saved database and API key. The page reloads
    /// once the returned promise resolves.
    #[wasm_bindgen(js_name = quarterReset)]
    pub fn quarter_reset() -> js_sys::Promise {
        quarter_platform::web_store::reset()
    }

    /// A command from the page: `toggle` (the global shortcut), or a menu
    /// item: `palette`, `history`, `settings`, `email` or `stop`. Returns false for an unknown one, or before
    /// Quarter has started.
    #[wasm_bindgen(js_name = quarterCommand)]
    pub fn quarter_command(name: &str) -> bool {
        let Some(event) = super::command(name) else { return false };
        SINK.with(|s| s.borrow().as_ref().map(|sink| sink(event))).is_some()
    }
}

/// How often the web demo checks for changes to save.
#[cfg(target_family = "wasm")]
const AUTOSAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// The web demo's database is in memory; save a snapshot in the browser
/// whenever it has changed, checked every second (one cheap counter read,
/// whichever code path wrote).
#[cfg(target_family = "wasm")]
pub fn autosave(model: gpui::Entity<crate::model::AppModel>, cx: &mut gpui::App) {
    cx.spawn(async move |cx| {
        let mut saved = None;
        loop {
            cx.background_executor().timer(AUTOSAVE_EVERY).await;
            let snapshot = model.update(cx, |m, _| {
                let changes = m.store.total_changes();
                if saved == Some(changes) {
                    return None;
                }
                saved = Some(changes);
                m.store.snapshot().inspect_err(|e| log::warn!("quarter: demo not saved: {e}")).ok()
            });
            if let Some(bytes) = snapshot {
                quarter_platform::web_store::save_db(&bytes);
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_a_week_once() {
        let mut store = Store::open_in_memory().unwrap();
        seed(&mut store);
        let count = store.session_count().unwrap();
        assert!(count >= 20, "expected a week of sessions, got {count}");
        seed(&mut store);
        assert_eq!(store.session_count().unwrap(), count);
        assert_eq!(store.load_state().unwrap(), Default::default());
    }

    /// The website's picture of the Task Picker has to match at any hour.
    #[test]
    fn recent_tasks_are_the_same_at_any_hour() {
        let seeded = |now| {
            let mut store = Store::open_in_memory().unwrap();
            try_seed(&mut store, now).unwrap();
            let sessions = store.recent_sessions(1000).unwrap();
            assert!(sessions.len() >= 20);
            assert!(sessions.iter().any(|s| s.note == "Internal team meeting"));
            store
                .load_catalog("mock")
                .unwrap()
                .tasks
                .iter()
                .map(|t| t.name.clone())
                .collect::<Vec<_>>()
        };
        let monday = local_midnight(1_796_040_000_000);
        let evening = seeded(monday + 20 * HOUR);
        for day in 0..7 {
            for hour in [0, 8, 9, 10, 12, 13, 15, 16, 17, 23] {
                let now = monday + (day * 24 + hour) * HOUR + 30 * MINUTE;
                assert_eq!(seeded(now), evening, "day {day}, {hour}:30");
            }
        }
    }

    #[test]
    fn seeds_a_billable_internal_meeting() {
        let mut store = Store::open_in_memory().unwrap();
        seed(&mut store);
        let sessions = store.recent_sessions(1000).unwrap();
        let meeting = sessions.iter().find(|s| s.note == "Internal team meeting").unwrap();
        assert_eq!(meeting.client, "Internal");
        // Billable by default, so the reel can mark it non-billable.
        assert!(meeting.billable);
    }

    #[test]
    fn working_days_skip_weekends() {
        // Monday 2026-11-30 12:00 UTC: the five working days before it are
        // Mon 23 … Fri 27, never the weekend in between.
        let monday_noon = 1_796_040_000_000;
        let days = working_days_before(monday_noon, 5);
        assert_eq!(days.len(), 5);
        for d in days {
            let offset = Millis::from(utc_offset_secs(d)) * 1000;
            let weekday = (d + offset).div_euclid(24 * HOUR).rem_euclid(7);
            assert!(weekday != 2 && weekday != 3);
        }
    }
}
