//! Scripted driver for reproducible benchmarks (`QUARTER_AUTOPILOT=<rounds>`).
//!
//! Drives the real UI in-process: windows are opened through the model and
//! keys go through `Window::dispatch_keystroke`, i.e. the same keymap, action
//! and input-handler path as hardware keys (only the OS event tap is skipped;
//! the global hotkey is exercised separately via System Events). Timings are
//! reported by the existing `[bench]` probes, so `QUARTER_BENCH_LOG` should be
//! set as well. Each round:
//!
//! 1. open the palette, type a query one key at a time, move the selection,
//!    press enter (starts tracking and closes the palette);
//! 2. reopen the palette, ⌘. (stop), escape;
//!
//! then one project-navigation round (start a task, scope into a project,
//! create a task there; the timer must keep running), the review window is
//! opened and closed once and the app quits.

use std::time::Duration;

use gpui::{App, AppContext, AsyncApp, Keystroke};

use crate::model::model;

const QUERIES: &[&str] =
    &["design", "api refactor", "acme", "inv", "zz", "meeting notes", "q4", "bug"];
const KEY_GAP: Duration = Duration::from_millis(40);
const SETTLE: Duration = Duration::from_millis(250);

pub fn rounds() -> Option<usize> {
    let raw = std::env::var("QUARTER_AUTOPILOT").ok()?;
    Some(raw.parse().unwrap_or(10).max(1))
}

pub fn start(rounds: usize, cx: &mut App) {
    cx.spawn(async move |cx| {
        if let Err(e) = run(rounds, cx).await {
            eprintln!("[autopilot] aborted: {e}");
            std::process::exit(2);
        }
        eprintln!("[autopilot] done rounds={rounds}");
        // Give the last frame and any pending disk write a moment, then quit.
        // `QUARTER_AUTOPILOT_HOLD=<secs>` keeps the process alive (idle, all
        // windows closed) so an external sampler can measure post-use memory.
        sleep(cx, SETTLE).await;
        let hold = std::env::var("QUARTER_AUTOPILOT_HOLD").ok().and_then(|s| s.parse::<u64>().ok());
        if let Some(secs) = hold {
            eprintln!("[autopilot] holding pid={} secs={secs}", std::process::id());
            sleep(cx, Duration::from_secs(secs)).await;
        }
        cx.update(|cx| cx.quit());
    })
    .detach();
}

async fn run(rounds: usize, cx: &mut AsyncApp) -> anyhow::Result<()> {
    sleep(cx, Duration::from_millis(500)).await;
    for round in 0..rounds {
        let query = QUERIES[round % QUERIES.len()];

        open_palette(cx).await?;
        type_text(cx, query).await?;
        for _ in 0..(round % 4) {
            press(cx, "down")?;
            sleep(cx, KEY_GAP).await;
        }
        // Enter starts a task, or on a project row scopes into it; an empty
        // result list leaves the palette open. Escape backs out of a project
        // first, so press it until the palette is gone.
        press(cx, "enter")?;
        sleep(cx, KEY_GAP).await;
        dismiss(cx).await?;
        sleep(cx, SETTLE).await;
        eprintln!("[autopilot] round={round} query={query:?} state={}", state(cx)?);

        open_palette(cx).await?;
        press(cx, "cmd-.")?;
        sleep(cx, KEY_GAP).await;
        dismiss(cx).await?;
        sleep(cx, SETTLE).await;
        let after = state(cx)?;
        anyhow::ensure!(after == "idle", "round {round}: expected idle after ⌘., got {after}");
    }

    navigate_while_tracking(cx).await?;

    cx.update(|cx| model(cx).update(cx, |m, cx| m.open_history(cx)));
    sleep(cx, Duration::from_secs(1)).await;
    cx.update(|cx| model(cx).update(cx, |m, cx| m.close_history(cx)));
    Ok(())
}

/// Starts a task, then browses into a project and creates a task there
/// (⌘↵, create without starting): the running timer must be untouched.
async fn navigate_while_tracking(cx: &mut AsyncApp) -> anyhow::Result<()> {
    const NAME: &str = "Autopilot created task";
    open_palette(cx).await?;
    press(cx, "enter")?;
    sleep(cx, SETTLE).await;
    dismiss(cx).await?;
    let before = running_task(cx)?;
    anyhow::ensure!(before.is_some(), "expected a running timer before navigating");

    open_palette(cx).await?;
    type_text(cx, "@").await?;
    press(cx, "tab")?; // scope into the first project
    sleep(cx, SETTLE).await; // its task list is fetched in the background
    type_text(cx, NAME).await?;
    press(cx, "cmd-enter")?;
    sleep(cx, SETTLE).await;
    if let Some(secs) = std::env::var("QUARTER_AUTOPILOT_PAUSE").ok().and_then(|s| s.parse().ok()) {
        eprintln!("[autopilot] paused in project scope");
        sleep(cx, Duration::from_secs(secs)).await;
    }
    dismiss(cx).await?;

    let created = cx.update(|cx| model(cx).read(cx).catalog.tasks.iter().any(|t| t.name == NAME));
    anyhow::ensure!(created, "task created in project scope is missing from the catalog");
    let after = running_task(cx)?;
    anyhow::ensure!(
        after == before,
        "navigation changed the running timer: {before:?} -> {after:?}"
    );
    eprintln!("[autopilot] project navigation kept timer running, created {NAME:?}");

    open_palette(cx).await?;
    press(cx, "cmd-.")?;
    sleep(cx, KEY_GAP).await;
    dismiss(cx).await?;
    Ok(())
}

async fn type_text(cx: &mut AsyncApp, text: &str) -> anyhow::Result<()> {
    for ch in text.chars() {
        let key = match ch {
            ' ' => "space".to_string(),
            '@' => "shift-2->@".to_string(),
            c if c.is_ascii_uppercase() => format!("shift-{}", c.to_ascii_lowercase()),
            c => c.to_string(),
        };
        press(cx, &key)?;
        sleep(cx, KEY_GAP).await;
    }
    Ok(())
}

fn running_task(cx: &mut AsyncApp) -> anyhow::Result<Option<quarter_core::TaskId>> {
    Ok(cx.update(|cx| model(cx).read(cx).state().running().map(|a| a.task_id)))
}

async fn open_palette(cx: &mut AsyncApp) -> anyhow::Result<()> {
    cx.update(|cx| model(cx).update(cx, |m, cx| m.open_palette(cx)));
    // The window is opened in a deferred callback; wait for it to exist.
    for _ in 0..100 {
        sleep(cx, Duration::from_millis(10)).await;
        if palette_open(cx)? {
            // Let the first frame land so typing starts on a visible window.
            sleep(cx, SETTLE).await;
            return Ok(());
        }
    }
    anyhow::bail!("palette did not open within 1s")
}

async fn dismiss(cx: &mut AsyncApp) -> anyhow::Result<()> {
    for _ in 0..3 {
        if !palette_open(cx)? {
            return Ok(());
        }
        press(cx, "escape")?;
        sleep(cx, KEY_GAP).await;
    }
    anyhow::ensure!(!palette_open(cx)?, "palette still open after escape");
    Ok(())
}

fn palette_open(cx: &mut AsyncApp) -> anyhow::Result<bool> {
    Ok(cx.update(|cx| model(cx).update(cx, |m, cx| m.palette_alive(cx))))
}

/// Sends one keystroke to the palette. Returns whether a palette was there.
fn press(cx: &mut AsyncApp, key: &str) -> anyhow::Result<bool> {
    let keystroke =
        Keystroke::parse(key).map_err(|e| anyhow::anyhow!("bad keystroke {key:?}: {e:?}"))?;
    let delivered = cx.update(|cx| {
        let Some(handle) = model(cx).read(cx).palette_handle() else {
            return false;
        };
        // `update_window`, not `handle.update`: the latter leases the root view
        // for the whole call, so the view's own action handlers could not run.
        cx.update_window(handle.into(), |_, window, cx| window.dispatch_keystroke(keystroke, cx))
            .is_ok()
    });
    if !delivered && key != "escape" {
        eprintln!("[autopilot] key {key:?} dropped: no palette window");
    }
    Ok(delivered)
}

fn state(cx: &mut AsyncApp) -> anyhow::Result<&'static str> {
    Ok(cx.update(|cx| match model(cx).read(cx).state() {
        quarter_core::TimerState::Idle => "idle",
        quarter_core::TimerState::Running(_) => "running",
        quarter_core::TimerState::Suspended { .. } => "suspended",
    }))
}

async fn sleep(cx: &mut AsyncApp, d: Duration) {
    cx.background_executor().timer(d).await;
}
