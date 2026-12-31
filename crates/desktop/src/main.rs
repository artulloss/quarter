//! Quarter — GPUI menu bar time tracker.

mod a11y;
mod activity;
mod ai;
mod autopilot;
mod context;
mod date_popup;
mod debug;
mod debug_view;
mod demo;
mod email;
mod email_view;
mod history;
mod keymap;
mod kit;
mod model;
mod motion;
mod onboarding;
mod palette;
mod reminder;
mod reveal;
mod review_ai;
mod review_list;
mod review_suggestions;
mod scroll;
mod settings;
mod settings_form;
mod settings_view;
#[cfg(feature = "snapshot")]
mod snapshot;
mod sync;
mod task_page;
mod task_view;
mod text_input;
mod theme;
mod time_sync;
mod update;
mod whats_new;

use std::sync::Arc;

use futures::StreamExt;
use gpui::{App, AppContext};
use quarter_platform::{EventSink, Integration, PlatformEvent};
use quarter_storage::Store;
use web_time::Instant;

use crate::model::{AppModel, Model};

/// Panics inside AppKit callbacks abort the process and stderr goes nowhere for
/// a bundled app, so record every panic (with a backtrace) to
/// `~/Library/Logs/Quarter/panic.log` before the default hook runs.
#[cfg(not(target_family = "wasm"))]
fn install_panic_log() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = (|| -> std::io::Result<()> {
            use std::io::Write;
            let dir = std::env::home_dir()
                .ok_or(std::io::ErrorKind::NotFound)?
                .join("Library/Logs/Quarter");
            std::fs::create_dir_all(&dir)?;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("panic.log"))?;
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let thread = std::thread::current();
            writeln!(
                f,
                "=== panic at unix {secs} (v{}) on thread {:?}\n{info}\n{}\n",
                env!("CARGO_PKG_VERSION"),
                thread.name().unwrap_or("?"),
                std::backtrace::Backtrace::force_capture()
            )
        })();
        default(info);
    }));
}

#[cfg(not(target_family = "wasm"))]
fn main() {
    install_panic_log();
    let launched = Instant::now();
    let data_dir = quarter_platform::data_dir();

    // One instance per database, so two processes can never track at once.
    let _lock = match quarter_platform::InstanceLock::acquire(&data_dir) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            eprintln!("quarter: already running (use the menu bar item or your global shortcut)");
            return;
        }
        Err(e) => {
            eprintln!("quarter: cannot create {}: {e}", data_dir.display());
            std::process::exit(1);
        }
    };
    let mut store = match Store::open(&data_dir.join("quarter.db")) {
        Ok(store) => store,
        Err(e) => {
            eprintln!("quarter: cannot open database: {e}");
            std::process::exit(1);
        }
    };
    let demo = demo::enabled();
    if demo {
        demo::seed(&mut store);
    }
    run(gpui_platform::application(), store, demo, launched);
}

/// The website's live demo (`website/`): always demo mode. The database runs
/// in memory and is saved in the browser after changes (see
/// `demo::autosave`), so the demo survives a reload until Reset Demo. An API
/// key pasted into Settings is kept there too, encrypted; both are read
/// before the app starts so settings can read the key synchronously.
#[cfg(target_family = "wasm")]
fn main() {
    use quarter_platform::web_store;
    gpui_platform::web_init();
    let launched = Instant::now();
    wasm_bindgen_futures::spawn_local(async move {
        quarter_platform::secrets::load().await;
        let saved = web_store::load_db().await.and_then(|bytes| {
            Store::open_from_snapshot(&bytes)
                .inspect_err(|e| log::warn!("quarter: saved demo unreadable, starting over: {e}"))
                .ok()
        });
        let store = match saved {
            Some(store) => store,
            None => match Store::open_in_memory() {
                Ok(mut store) => {
                    demo::seed(&mut store);
                    store
                }
                Err(e) => {
                    log::error!("quarter: cannot open database: {e}");
                    return;
                }
            },
        };
        run(gpui_platform::single_threaded_web(), store, true, launched);
    });
}

fn run(app: gpui::Application, store: Store, demo: bool, launched: Instant) {
    // A menu bar app keeps running with no windows open; only "Quit" ends it.
    app.with_assets(kit::Icons).with_quit_mode(gpui::QuitMode::Explicit).run(move |cx| {
        #[cfg(target_family = "wasm")]
        theme::load_web_fonts(cx);
        // GPUI sets the Regular activation policy just before calling us; switch
        // to Accessory so there is no Dock icon.
        quarter_platform::hide_from_dock();

        // OS callbacks arrive on the main thread; forward them into GPUI's
        // executor through a channel. The receiving task sleeps until woken.
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<PlatformEvent>();
        let sink: EventSink = Arc::new(move |event| {
            let _ = tx.unbounded_send(event);
        });
        activity::install(sink.clone());
        if demo {
            demo::listen(sink.clone());
        }
        let integration = match Integration::install(sink, &keymap::load(&store).hotkey) {
            Ok(integration) => integration,
            Err(e) => {
                eprintln!("quarter: desktop integration failed: {e}");
                cx.quit();
                return;
            }
        };

        let model = cx.new(|cx| AppModel::new(store, integration, cx));
        cx.set_global(Model(model.clone()));
        #[cfg(target_family = "wasm")]
        demo::autosave(model.clone(), cx);

        cx.spawn(async move |cx| {
            while let Some(event) = rx.next().await {
                model.update(cx, |model, cx| model.handle_event(event, cx));
            }
        })
        .detach();

        if std::env::var_os("QUARTER_BENCH_LOG").is_some() {
            eprintln!("[bench] startup_ready_ms={:.2}", launched.elapsed().as_secs_f64() * 1e3);
        }
        // On macOS the launch callback holds a platform lock that opening a
        // window also takes, so windows open from a task that runs after it.
        cx.spawn(async move |cx| cx.update(|cx| open_startup_windows(cx))).detach();
        if let Some(rounds) = autopilot::rounds() {
            autopilot::start(rounds, cx);
        }
        #[cfg(feature = "snapshot")]
        snapshot::start(cx);
    });
}

/// Windows to show at launch: first-launch setup until it is completed, and
/// any window requested through `QUARTER_OPEN_*`.
fn open_startup_windows(cx: &mut App) {
    let onboarding = std::env::var_os("QUARTER_OPEN_ONBOARDING").is_some() || {
        let model = crate::model::model(cx);
        let completed = model.read(cx).store.setting(onboarding::COMPLETED).ok().flatten();
        let scripted = demo::enabled()
            || ["QUARTER_BENCH_LOG", "QUARTER_AUTOPILOT"]
                .iter()
                .any(|v| std::env::var_os(v).is_some());
        onboarding::should_open(completed.as_deref(), scripted)
    };
    if onboarding {
        crate::model::model(cx).update(cx, |m, cx| m.open_onboarding(cx));
    }
    let scripted = demo::enabled()
        || ["QUARTER_BENCH_LOG", "QUARTER_AUTOPILOT"].iter().any(|v| std::env::var_os(v).is_some());
    if !scripted {
        crate::model::model(cx).update(cx, |m, cx| {
            let previous = m.store.setting(whats_new::LAST_VERSION).ok().flatten();
            if !onboarding && whats_new::should_open(previous.as_deref()) {
                m.open_whats_new(cx);
            } else if onboarding {
                // Setup introduces the app to new users; no release window afterward.
                let _ = m.store.set_setting(whats_new::LAST_VERSION, env!("CARGO_PKG_VERSION"));
            }
        });
    }
    if std::env::var_os("QUARTER_OPEN_WHATS_NEW").is_some() {
        crate::model::model(cx).update(cx, |m, cx| m.open_whats_new(cx));
    }
    // Without a menu bar item the picker is the way in, so show it (after
    // setup, if that is open).
    if std::env::var_os("QUARTER_OPEN_PALETTE").is_some()
        || (!cfg!(target_os = "macos") && !onboarding)
    {
        crate::model::model(cx).update(cx, |m, cx| m.open_palette(cx));
    }
    if std::env::var_os("QUARTER_OPEN_HISTORY").is_some() {
        crate::model::model(cx).update(cx, |m, cx| m.open_history(cx));
    }
    if std::env::var_os("QUARTER_OPEN_SETTINGS").is_some() {
        crate::model::model(cx).update(cx, |m, cx| m.open_settings(cx));
    }
    if let Some(path) = std::env::var_os("QUARTER_OPEN_EMAIL") {
        let path = (!path.is_empty()).then(|| std::path::PathBuf::from(path));
        crate::model::model(cx).update(cx, |m, cx| m.open_email(path, cx));
    }
    if std::env::var_os("QUARTER_OPEN_TASK").is_some() {
        crate::model::model(cx).update(cx, |m, cx| {
            let first = m.catalog.tasks.iter().find(|t| t.mine).map(|t| t.id);
            if let Some(task) = m.task_for_window(first) {
                m.open_task(task, cx);
            }
        });
    }
}
