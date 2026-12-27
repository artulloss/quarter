//! Offscreen window snapshots for visual review (`--features snapshot`).
//!
//! With `QUARTER_SNAPSHOT=<dir>`, the app waits for its startup windows to
//! render, rasterizes each one with `Window::render_to_image` (no screen
//! recording permission needed, nothing is read from the display), writes
//! `<dir>/<title or index>.png` and quits. Pair it with `QUARTER_DEMO=1`,
//! `QUARTER_DATA_DIR` and a `QUARTER_OPEN_*` variable.
//!
//! `QUARTER_SNAPSHOT_KEYS` is a space-separated script run against each window
//! first: a keystroke (`cmd-2`, `tab`, `down`), `click:X,Y` (window points),
//! `hold:shift-cmd` (the modifiers now held down; `hold:` releases them),
//! `event:toggle` (what the global shortcut or the menu bar sends, by the names
//! of `demo::command`), `wait:MS` or `snap:NAME` (write
//! `<dir>/NAME-<title>.png` now). After every step the
//! Settings or setup window's state is printed as `[snapshot] <step> -> <state>`.

use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    App, AsyncApp, Modifiers, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseUpEvent,
    PlatformInput, point, px,
};

pub fn start(cx: &mut App) {
    let Some(dir) = std::env::var_os("QUARTER_SNAPSHOT").map(PathBuf::from) else {
        return;
    };
    cx.spawn(async move |cx: &mut AsyncApp| {
        // Windows open from a deferred task; give them a few frames.
        cx.background_executor().timer(Duration::from_millis(1500)).await;
        let keys = std::env::var("QUARTER_SNAPSHOT_KEYS").unwrap_or_default();
        for step in keys.split_whitespace() {
            if let Some(ms) = step.strip_prefix("wait:").and_then(|ms| ms.parse().ok()) {
                cx.background_executor().timer(Duration::from_millis(ms)).await;
                continue;
            }
            if let Err(e) = cx.update(|cx| run_step(step, &dir, cx)) {
                eprintln!("[snapshot] step {step:?} failed: {e:#}");
                std::process::exit(1);
            }
            cx.background_executor().timer(Duration::from_millis(150)).await;
            cx.update(|cx| {
                for handle in cx.windows() {
                    // macOS stops drawing a covered window, and the next key
                    // goes to whatever the last frame showed.
                    let _ = handle.update(cx, |_, window, cx| window.draw(cx).clear(cx));
                    if let Ok(Some(state)) = handle.update(cx, |root, window, cx| {
                        use crate::{onboarding::OnboardingView, settings_view::SettingsView};
                        match root.downcast::<SettingsView>() {
                            Ok(view) => Some(view.read(cx).debug_state(window, cx)),
                            Err(root) => root
                                .downcast::<OnboardingView>()
                                .ok()
                                .map(|view| view.read(cx).debug_state(window, cx)),
                        }
                    }) {
                        eprintln!("[snapshot] {step} -> {state}");
                    }
                }
            });
        }
        cx.background_executor().timer(Duration::from_millis(300)).await;
        let code = cx.update(|cx| match save_all(&dir, cx) {
            Ok(0) => {
                eprintln!("[snapshot] no windows to capture");
                1
            }
            Ok(n) => {
                eprintln!("[snapshot] wrote {n} image(s) to {}", dir.display());
                0
            }
            Err(e) => {
                eprintln!("[snapshot] failed: {e:#}");
                1
            }
        });
        std::process::exit(code);
    })
    .detach();
}

fn run_step(step: &str, dir: &std::path::Path, cx: &mut App) -> anyhow::Result<()> {
    if let Some(name) = step.strip_prefix("snap:") {
        save_named(dir, name, cx)?;
        return Ok(());
    }
    if let Some(name) = step.strip_prefix("event:") {
        let event = crate::demo::command(name).ok_or_else(|| anyhow::anyhow!("unknown event"))?;
        crate::model::model(cx).update(cx, |m, cx| m.handle_event(event, cx));
        return Ok(());
    }
    let input: Vec<PlatformInput> = if let Some(held) = step.strip_prefix("hold:") {
        let on = |name| held.split('-').any(|m| m == name);
        vec![PlatformInput::ModifiersChanged(ModifiersChangedEvent {
            modifiers: Modifiers {
                control: on("ctrl"),
                alt: on("alt"),
                shift: on("shift"),
                platform: on("cmd"),
                function: false,
            },
            capslock: Default::default(),
        })]
    } else if let Some(at) = step.strip_prefix("click:") {
        let (x, y) = at.split_once(',').ok_or_else(|| anyhow::anyhow!("click:X,Y"))?;
        let position = point(px(x.parse()?), px(y.parse()?));
        let modifiers = Modifiers::default();
        vec![
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers,
                click_count: 1,
            }),
        ]
    } else {
        let keystroke =
            crate::keymap::parse(step).map_err(|e| anyhow::anyhow!("bad keystroke: {e:?}"))?;
        for handle in cx.windows() {
            let k = keystroke.clone();
            let _ = handle.update(cx, |_, window, cx| window.dispatch_keystroke(k, cx));
        }
        return Ok(());
    };
    for handle in cx.windows() {
        for event in &input {
            let event = event.clone();
            let _ = handle.update(cx, |_, window, cx| window.dispatch_event(event, cx));
        }
    }
    Ok(())
}

fn save_all(dir: &std::path::Path, cx: &mut App) -> anyhow::Result<usize> {
    save_named(dir, "", cx)
}

fn save_named(dir: &std::path::Path, prefix: &str, cx: &mut App) -> anyhow::Result<usize> {
    std::fs::create_dir_all(dir)?;
    let mut written = 0;
    for (i, handle) in cx.windows().into_iter().enumerate() {
        let (image, title) =
            handle.update(cx, |_, window, _| (window.render_to_image(), window.window_title()))?;
        let image = image?;
        if image.width() < 100 || image.height() < 100 {
            continue; // a tiny helper window, nothing to show
        }
        let mut name = if title.is_empty() { format!("window-{i}") } else { slug(&title) };
        if !prefix.is_empty() {
            name = format!("{prefix}-{name}");
        }
        image.save(dir.join(format!("{name}.png")))?;
        written += 1;
    }
    Ok(written)
}

fn slug(title: &str) -> String {
    title
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect()
}
