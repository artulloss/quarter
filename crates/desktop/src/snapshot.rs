//! Offscreen window snapshots for visual review (`--features snapshot`).
//!
//! With `QUARTER_SNAPSHOT=<dir>`, the app waits for its startup windows to
//! render, rasterizes each one with `Window::render_to_image` (no screen
//! recording permission needed, nothing is read from the display), writes
//! `<dir>/<title or index>.png` and quits. Pair it with `QUARTER_DEMO=1`,
//! `QUARTER_DATA_DIR` and a `QUARTER_OPEN_*` variable.
//! `QUARTER_DEMO_CONFLICTS=1` adds a conflict of each kind to the demo.
//!
//! `QUARTER_SNAPSHOT_KEYS` is a space-separated script run against each window
//! first: a keystroke (`cmd-2`, `tab`, `down`), `click:X,Y` (window points),
//! `double:X,Y`, `press:X,Y`, `drag:X,Y` (moves with the button held; `alt-drag:`
//! with ⌥) and `release:X,Y`, `type:TEXT` (`_` is a space),
//! `hold:shift-cmd` (the modifiers now held down; `hold:` releases them),
//! `to:NAME` (later steps go only to the window whose picture has that name:
//! `to:review-time`, `to:window-1`; `to:` is every window again),
//! `event:toggle` (what the global shortcut or the menu bar sends, by the names
//! of `demo::command`), `wait:MS` or `snap:NAME` (write
//! `<dir>/NAME-<title>.png` now). After every step the
//! Settings or setup window's state is printed as `[snapshot] <step> -> <state>`.

use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    App, AsyncApp, Modifiers, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PlatformInput, point, px,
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

thread_local! {
    /// The window steps go to ("to:NAME"); empty for all of them.
    static TARGET: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn name_of(ix: usize, title: &str) -> String {
    if title.is_empty() { format!("window-{ix}") } else { slug(title) }
}

fn targets(cx: &mut App) -> Vec<gpui::AnyWindowHandle> {
    let target = TARGET.with_borrow(|t| t.clone());
    let mut windows = cx.windows().into_iter().enumerate().collect::<Vec<_>>();
    windows.retain(|(ix, handle)| {
        target.is_empty()
            || handle
                .update(cx, |_, window, _| name_of(*ix, &window.window_title()) == target)
                .unwrap_or(false)
    });
    windows.into_iter().map(|(_, handle)| handle).collect()
}

fn run_step(step: &str, dir: &std::path::Path, cx: &mut App) -> anyhow::Result<()> {
    if let Some(name) = step.strip_prefix("snap:") {
        save_named(dir, name, cx)?;
        return Ok(());
    }
    if let Some(name) = step.strip_prefix("to:") {
        TARGET.set(name.to_string());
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
    } else if let Some((what, at)) = step.split_once(':').filter(|(what, _)| *what != "type") {
        let (x, y) = at.split_once(',').ok_or_else(|| anyhow::anyhow!("{what}:X,Y"))?;
        let position = point(px(x.parse()?), px(y.parse()?));
        let modifiers = Modifiers { alt: what == "alt-drag", ..Default::default() };
        let down = |click_count| {
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers,
                click_count,
                first_mouse: false,
            })
        };
        let up = |click_count| {
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers,
                click_count,
            })
        };
        match what {
            "click" => vec![down(1), up(1)],
            "double" => vec![down(1), up(1), down(2), up(2)],
            "press" => vec![down(1)],
            "release" => vec![up(1)],
            "drag" | "alt-drag" => vec![PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: Some(MouseButton::Left),
                modifiers,
            })],
            _ => anyhow::bail!("unknown step"),
        }
    } else if let Some(text) = step.strip_prefix("type:") {
        for handle in targets(cx) {
            for c in text.chars() {
                let c = if c == '_' { ' ' } else { c };
                let k = gpui::Keystroke {
                    key: if c == ' ' { "space".into() } else { c.to_lowercase().to_string() },
                    key_char: Some(c.to_string()),
                    ..Default::default()
                };
                let _ = handle.update(cx, |_, window, cx| window.dispatch_keystroke(k, cx));
            }
        }
        return Ok(());
    } else {
        let keystroke =
            crate::keymap::parse(step).map_err(|e| anyhow::anyhow!("bad keystroke: {e:?}"))?;
        for handle in targets(cx) {
            let k = keystroke.clone();
            let _ = handle.update(cx, |_, window, cx| window.dispatch_keystroke(k, cx));
        }
        return Ok(());
    };
    for handle in targets(cx) {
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
        let mut name = name_of(i, &title);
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
