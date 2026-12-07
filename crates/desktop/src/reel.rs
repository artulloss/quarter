//! Scripted demo recordings for the README and website (`--features reel`).
//!
//! With `QUARTER_REEL=<dir>` and `QUARTER_REEL_SCRIPT=<file>`, the app plays
//! the script against its real windows, records what they show and quits.
//! Keys go through `Window::dispatch_keystroke`, the same keymap, action and
//! input path as hardware keys (as in `autopilot`); frames come from
//! `Window::render_to_image`, so nothing is read from the display and no
//! Screen Recording or Accessibility permission is needed.
//!
//! Each recorded frame is composed on a backdrop: the open windows (rounded,
//! with a shadow), a menu bar showing Quarter's real tray title, and the keys
//! being pressed. Frames are written only when something changed, as
//! `<dir>/NNNNN.png` with `<dir>/frames.txt`, an ffmpeg concat list holding
//! each frame's duration. `scripts/demo/record.sh` runs all of it.
//!
//! The script has one step per line (`#` starts a comment):
//!
//! | Step | Does |
//! | --- | --- |
//! | `wait <ms>` | Pause |
//! | `pace <ms>` | Delay between typed characters (default 90) |
//! | `hotkey <keys>` | Shows `<keys>` and opens the Task Picker, as the global hotkey does |
//! | `open palette\|history\|settings` | Opens a window without showing a key |
//! | `key <keys>…` | Presses each keystroke (`cmd-y`, `down`, `enter`) |
//! | `type <text>` | Types the rest of the line one character at a time |

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use gpui::{AnyWindowHandle, App, AppContext, AsyncApp, Keystroke, Modifiers};
use image::RgbaImage;
use resvg::{tiny_skia, usvg};

use crate::model::model;

/// The scene, in points; frames are rendered at the windows' scale factor.
const WIDTH: f32 = 1000.;
const HEIGHT: f32 = 700.;
/// Kept clear for the key labels at the bottom.
const LABEL_ZONE: f32 = 90.;
const MENU_BAR: f32 = 28.;
/// How often the windows are sampled.
const TICK: Duration = Duration::from_millis(33);
/// How long a key label stays up after its last press, and its fade.
const HOLD: Duration = Duration::from_millis(1300);
const FADE: Duration = Duration::from_millis(220);
/// Presses closer together than this extend the previous label.
const JOIN: Duration = Duration::from_millis(900);
/// At most this many labels at once; the oldest goes first.
const MAX_LABELS: usize = 3;
/// How long the last frame stays up before the GIF loops.
const LAST_HOLD: Duration = Duration::from_millis(1500);
const CORNER: f32 = 12.;

pub fn start(cx: &mut App) {
    let Some(dir) = std::env::var_os("QUARTER_REEL").map(PathBuf::from) else {
        return;
    };
    let script = match load_script() {
        Ok(steps) => steps,
        Err(e) => {
            eprintln!("[reel] {e:#}");
            std::process::exit(1);
        }
    };
    cx.spawn(async move |cx| {
        let code = match record(&dir, script, cx).await {
            Ok(frames) => {
                eprintln!("[reel] wrote {frames} frame(s) to {}", dir.display());
                0
            }
            Err(e) => {
                eprintln!("[reel] failed: {e:#}");
                1
            }
        };
        std::process::exit(code);
    })
    .detach();
}

#[derive(Debug, Clone)]
enum Step {
    Wait(Duration),
    Pace(Duration),
    Hotkey(String),
    Open(String),
    Keys(Vec<String>),
    Type(String),
}

fn load_script() -> anyhow::Result<Vec<Step>> {
    let path = std::env::var_os("QUARTER_REEL_SCRIPT").context("set QUARTER_REEL_SCRIPT")?;
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", Path::new(&path).display()))?;
    parse_script(&text)
}

fn parse_script(text: &str) -> anyhow::Result<Vec<Step>> {
    let mut steps = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let n = n + 1;
        // `type` keeps its text verbatim (it may contain `#`); other steps
        // drop a trailing comment.
        let line = raw.trim_start();
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = if word == "type" { rest } else { rest.split('#').next().unwrap_or("").trim() };
        let ms = || -> anyhow::Result<Duration> {
            let ms = rest.parse().with_context(|| format!("line {n}: expected milliseconds"))?;
            Ok(Duration::from_millis(ms))
        };
        let step = match word {
            "" => continue,
            w if w.starts_with('#') => continue,
            "wait" => Step::Wait(ms()?),
            "pace" => Step::Pace(ms()?),
            "hotkey" => {
                parse_key(rest).with_context(|| format!("line {n}"))?;
                Step::Hotkey(rest.to_string())
            }
            "open" => match rest {
                "palette" | "history" | "settings" => Step::Open(rest.to_string()),
                _ => anyhow::bail!("line {n}: open palette, history or settings"),
            },
            "key" | "keys" => {
                for key in rest.split_whitespace() {
                    parse_key(key).with_context(|| format!("line {n}"))?;
                }
                Step::Keys(rest.split_whitespace().map(str::to_string).collect())
            }
            "type" => Step::Type(rest.to_string()),
            other => anyhow::bail!("line {n}: unknown step {other:?}"),
        };
        steps.push(step);
    }
    Ok(steps)
}

fn parse_key(key: &str) -> anyhow::Result<Keystroke> {
    Keystroke::parse(key).map_err(|e| anyhow::anyhow!("bad keystroke {key:?}: {e:?}"))
}

/// What the overlay shows: the key labels, newest last.
#[derive(Default)]
struct Keycast {
    labels: Vec<Label>,
}

struct Label {
    text: String,
    typed: bool,
    repeat: usize,
    at: Instant,
}

impl Keycast {
    fn combo(&mut self, text: String) {
        let now = Instant::now();
        if let Some(last) = self.labels.last_mut()
            && !last.typed
            && last.text == text
            && now - last.at < JOIN
        {
            last.repeat += 1;
            last.at = now;
            return;
        }
        self.push(Label { text, typed: false, repeat: 1, at: now });
    }

    fn typed(&mut self, ch: char) {
        let now = Instant::now();
        if let Some(last) = self.labels.last_mut()
            && last.typed
            && now - last.at < JOIN
        {
            last.text.push(ch);
            last.at = now;
            return;
        }
        self.push(Label { text: ch.to_string(), typed: true, repeat: 1, at: now });
    }

    fn push(&mut self, label: Label) {
        self.labels.push(label);
        if self.labels.len() > MAX_LABELS {
            self.labels.remove(0);
        }
    }

    /// The labels to draw now, with their opacity in eighths (quantized, so
    /// a fade is a handful of distinct frames).
    fn visible(&mut self) -> Vec<(String, bool, u8)> {
        let now = Instant::now();
        self.labels.retain(|l| now - l.at < HOLD);
        self.labels
            .iter()
            .map(|l| {
                let left = HOLD.saturating_sub(now - l.at);
                let alpha = (left.as_secs_f32() / FADE.as_secs_f32()).min(1.);
                let text = if l.repeat > 1 {
                    format!("{} ×{}", l.text, l.repeat)
                } else {
                    l.text.clone()
                };
                (text, l.typed, (alpha * 8.).round() as u8)
            })
            .collect()
    }
}

async fn record(dir: &Path, script: Vec<Step>, cx: &mut AsyncApp) -> anyhow::Result<usize> {
    std::fs::create_dir_all(dir)?;
    let keycast = Rc::new(RefCell::new(Keycast::default()));
    let done = Rc::new(RefCell::new(false));
    let (tx, rx) = mpsc::channel::<Frame>();
    let out = dir.to_path_buf();
    let writer = std::thread::spawn(move || write_frames(&out, rx));

    // Before the clock starts: open and close each window once, so the first
    // open in the recording is not a cold one (fonts, caches) that lags the
    // keys shown for it.
    sleep(cx, Duration::from_millis(500)).await;
    cx.update(|cx| model(cx).update(cx, |m, cx| m.open_palette(cx)));
    sleep(cx, Duration::from_millis(600)).await;
    cx.update(|cx| {
        model(cx).update(cx, |m, cx| {
            m.close_palette(cx);
            m.open_history(cx);
        })
    });
    sleep(cx, Duration::from_millis(600)).await;
    cx.update(|cx| model(cx).update(cx, |m, cx| m.close_history(cx)));
    sleep(cx, Duration::from_millis(400)).await;

    let capture = {
        let keycast = keycast.clone();
        let done = done.clone();
        cx.spawn(async move |cx| {
            let started = Instant::now();
            let mut last: Option<FrameKey> = None;
            loop {
                let finished = *done.borrow();
                let overlay = Overlay {
                    labels: keycast.borrow_mut().visible(),
                    tray: crate::demo::tray_title(),
                    clock: clock(),
                };
                let layers = cx.update(collect_layers);
                let key = FrameKey::new(&layers, &overlay);
                if last.as_ref() != Some(&key) || finished {
                    let frame = Frame { at: started.elapsed(), layers, overlay, last: finished };
                    if tx.send(frame).is_err() {
                        break;
                    }
                    last = Some(key);
                }
                if finished {
                    break;
                }
                sleep(cx, TICK).await;
            }
        })
    };

    let mut pace = Duration::from_millis(90);
    let mut result = Ok(());
    for step in script {
        match step {
            Step::Wait(d) => sleep(cx, d).await,
            Step::Pace(d) => pace = d,
            Step::Hotkey(keys) => {
                let keystroke = parse_key(&keys)?;
                keycast.borrow_mut().combo(label(&keystroke));
                cx.update(|cx| model(cx).update(cx, |m, cx| m.open_palette(cx)));
                sleep(cx, Duration::from_millis(250)).await;
            }
            Step::Open(which) => {
                cx.update(|cx| {
                    model(cx).update(cx, |m, cx| match which.as_str() {
                        "palette" => m.open_palette(cx),
                        "history" => m.open_history(cx),
                        _ => m.open_settings(cx),
                    })
                });
                sleep(cx, Duration::from_millis(250)).await;
            }
            Step::Keys(keys) => {
                for key in keys {
                    let keystroke = parse_key(&key)?;
                    keycast.borrow_mut().combo(label(&keystroke));
                    if let Err(e) = press(cx, keystroke) {
                        result = Err(e);
                    }
                    sleep(cx, Duration::from_millis(220)).await;
                }
            }
            Step::Type(text) => {
                for ch in text.chars() {
                    keycast.borrow_mut().typed(ch);
                    if let Err(e) = press(cx, typed(ch)) {
                        result = Err(e);
                    }
                    sleep(cx, pace).await;
                }
            }
        }
        if result.is_err() {
            break;
        }
    }

    *done.borrow_mut() = true;
    capture.await;
    let frames = cx
        .background_executor()
        .spawn(async move { writer.join().map_err(|_| anyhow::anyhow!("frame writer panicked"))? })
        .await?;
    result?;
    Ok(frames)
}

/// Sends a keystroke to the focused Quarter window (the front one when
/// Quarter is not the active app).
fn press(cx: &mut AsyncApp, keystroke: Keystroke) -> anyhow::Result<()> {
    cx.update(|cx| {
        let target = cx
            .active_window()
            .or_else(|| cx.window_stack().and_then(|stack| stack.into_iter().next()))
            .or_else(|| cx.windows().into_iter().last());
        let handle = target.with_context(|| format!("key {keystroke}: no window to send it to"))?;
        let label = keystroke.to_string();
        let handled =
            cx.update_window(handle, |_, window, cx| window.dispatch_keystroke(keystroke, cx))?;
        if !handled {
            eprintln!("[reel] key {label} was not handled");
        }
        Ok(())
    })
}

/// The keystroke that types `ch` on a US layout.
fn typed(ch: char) -> Keystroke {
    let (key, shift) = match ch {
        ' ' => ("space".to_string(), false),
        c if c.is_ascii_uppercase() => (c.to_ascii_lowercase().to_string(), true),
        ':' => (";".into(), true),
        '@' => ("2".into(), true),
        '?' => ("/".into(), true),
        '!' => ("1".into(), true),
        c => (c.to_string(), false),
    };
    Keystroke {
        modifiers: Modifiers { shift, ..Default::default() },
        key,
        key_char: Some(ch.to_string()),
    }
}

/// How a keystroke reads on a Mac, modifiers in Apple's order: `⇧⌘Space`,
/// `↵`, `⌘Y`.
fn label(k: &Keystroke) -> String {
    let m = &k.modifiers;
    let mut s = String::new();
    for (on, glyph) in [(m.control, '⌃'), (m.alt, '⌥'), (m.shift, '⇧'), (m.platform, '⌘')] {
        if on {
            s.push(glyph);
        }
    }
    s.push_str(match k.key.as_str() {
        "enter" => "↵",
        "tab" => "⇥",
        "escape" => "esc",
        "space" => "Space",
        "backspace" => "⌫",
        "delete" => "⌦",
        "up" => "↑",
        "down" => "↓",
        "left" => "←",
        "right" => "→",
        other if other.chars().count() == 1 => return s + &other.to_uppercase(),
        other => other,
    });
    s
}

fn clock() -> String {
    let now = quarter_core::now_ms();
    let local = now / 1000 + i64::from(quarter_platform::utc_offset_secs(now));
    let minutes = local.div_euclid(60).rem_euclid(24 * 60);
    let (h, m) = (minutes / 60, minutes % 60);
    let h12 = if h % 12 == 0 { 12 } else { h % 12 };
    format!("{h12}:{m:02} {}", if h < 12 { "AM" } else { "PM" })
}

/// One window's last frame. The Task Picker has no title.
struct Layer {
    title: String,
    scale: f32,
    image: Arc<RgbaImage>,
}

/// The open windows, back to front: the Task Picker (a pop-up panel, which
/// the window stack leaves out) above the others, the active one above the
/// rest.
fn collect_layers(cx: &mut App) -> Vec<Layer> {
    let active = cx.active_window();
    let palette = model(cx).read(cx).palette_handle().map(AnyWindowHandle::from);
    let mut handles: Vec<AnyWindowHandle> = cx.windows();
    handles.sort_by_key(|h| (Some(*h) == palette, Some(*h) == active));
    handles
        .into_iter()
        .filter_map(|handle| {
            handle
                .update(cx, |_, window, cx| {
                    // Draw now: macOS stops presenting windows that are covered
                    // or off screen, and their last frame would go stale.
                    window.draw(cx).clear(cx);
                    let image = window.render_to_image().ok()?;
                    // Tiny helper windows have nothing to show.
                    (image.width() >= 100 && image.height() >= 100).then(|| Layer {
                        title: window.window_title(),
                        scale: window.scale_factor(),
                        image: Arc::new(image),
                    })
                })
                .ok()
                .flatten()
        })
        .collect()
}

#[derive(Clone, PartialEq)]
struct Overlay {
    labels: Vec<(String, bool, u8)>,
    tray: String,
    clock: String,
}

struct Frame {
    at: Duration,
    layers: Vec<Layer>,
    overlay: Overlay,
    last: bool,
}

/// Enough to tell whether a frame differs from the one before.
#[derive(PartialEq)]
struct FrameKey {
    layers: Vec<(String, u32, u32, u64)>,
    overlay: Overlay,
}

impl FrameKey {
    fn new(layers: &[Layer], overlay: &Overlay) -> Self {
        use std::hash::{Hash, Hasher};
        let layers = layers
            .iter()
            .map(|l| {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                l.image.as_raw().hash(&mut h);
                (l.title.clone(), l.image.width(), l.image.height(), h.finish())
            })
            .collect();
        Self { layers, overlay: overlay.clone() }
    }
}

/// Composes and writes frames as they arrive; returns how many were written.
fn write_frames(dir: &Path, rx: mpsc::Receiver<Frame>) -> anyhow::Result<usize> {
    let mut composer: Option<Composer> = None;
    let mut times: Vec<Duration> = Vec::new();
    let mut end = Duration::ZERO;
    for frame in rx {
        end = frame.at;
        if frame.last && !times.is_empty() {
            break; // only marks the end; the previous frame holds until it
        }
        let scale = frame.layers.first().map_or(2., |l| l.scale);
        let composer = composer.get_or_insert_with(|| Composer::new(scale));
        let pixmap = composer.compose(&frame.layers, &frame.overlay)?;
        save_png(&pixmap, &dir.join(format!("{:05}.png", times.len())))?;
        times.push(frame.at);
    }
    // ffmpeg's concat format: each file with how long it shows; the last
    // file is listed twice so its duration counts.
    let mut list = String::new();
    for (i, at) in times.iter().enumerate() {
        let next = times.get(i + 1).copied().unwrap_or(end.max(*at) + LAST_HOLD);
        list += &format!("file '{i:05}.png'\nduration {:.3}\n", (next - *at).as_secs_f64());
    }
    if let Some(i) = times.len().checked_sub(1) {
        list += &format!("file '{i:05}.png'\n");
    }
    std::fs::write(dir.join("frames.txt"), list)?;
    Ok(times.len())
}

fn save_png(pixmap: &tiny_skia::Pixmap, path: &Path) -> anyhow::Result<()> {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    // The scene is opaque, so premultiplied and straight alpha are the same.
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    PngEncoder::new_with_quality(file, CompressionType::Fast, FilterType::Adaptive).write_image(
        pixmap.data(),
        pixmap.width(),
        pixmap.height(),
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(())
}

/// Draws frames: backdrop and shadows (cached per window layout), windows,
/// then the overlay (menu bar, borders, key labels) as SVG.
struct Composer {
    scale: f32,
    fonts: usvg::Options<'static>,
    under: HashMap<Vec<Rect>, tiny_skia::Pixmap>,
    widths: HashMap<(String, bool), f32>,
}

#[derive(Clone, Copy, PartialEq)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Eq for Rect {}
impl std::hash::Hash for Rect {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        for v in [self.x, self.y, self.w, self.h] {
            v.to_bits().hash(state);
        }
    }
}

const FONTS: &[&[u8]] = &[
    include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../../../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../../../assets/fonts/DejaVuSans-Symbols.ttf"),
];

/// The logo (assets/quarter.svg) as a monochrome menu bar icon.
const LOGO: &str = r##"<path d="M82 50 A32 32 0 1 0 50 82" stroke="#ffffff" stroke-width="13" fill="none"/><path d="M52 52 L82 82" stroke="#ffffff" stroke-width="11"/>"##;

impl Composer {
    fn new(scale: f32) -> Self {
        let mut fonts = usvg::Options::default();
        let db = fonts.fontdb_mut();
        for data in FONTS {
            db.load_font_data(data.to_vec());
        }
        db.set_sans_serif_family("Inter");
        Self { scale, fonts, under: HashMap::new(), widths: HashMap::new() }
    }

    fn size(&self) -> (u32, u32) {
        ((WIDTH * self.scale).round() as u32, (HEIGHT * self.scale).round() as u32)
    }

    /// Where a window sits in the scene, in points: centred, the Task Picker
    /// in the upper third as on the Mac.
    fn place(&self, layer: &Layer) -> Rect {
        let w = layer.image.width() as f32 / layer.scale;
        let h = layer.image.height() as f32 / layer.scale;
        let x = ((WIDTH - w) / 2.).round();
        let y = if layer.title.is_empty() {
            (MENU_BAR + (HEIGHT - MENU_BAR) * 0.16).round()
        } else {
            (MENU_BAR + ((HEIGHT - MENU_BAR - LABEL_ZONE - h) / 2.).max(16.)).round()
        };
        Rect { x, y, w, h }
    }

    fn compose(
        &mut self,
        layers: &[Layer],
        overlay: &Overlay,
    ) -> anyhow::Result<tiny_skia::Pixmap> {
        let rects: Vec<Rect> = layers.iter().map(|l| self.place(l)).collect();
        if !self.under.contains_key(&rects) {
            let under = self.render_svg(&under_svg(&rects))?;
            self.under.insert(rects.clone(), under);
        }
        let mut canvas = self.under[&rects].clone();
        let s = self.scale;
        for (layer, rect) in layers.iter().zip(&rects) {
            let window = to_pixmap(&layer.image)?;
            let mut mask = tiny_skia::Mask::new(canvas.width(), canvas.height()).context("mask")?;
            mask.fill_path(
                &rounded(rect, s),
                tiny_skia::FillRule::Winding,
                true,
                Default::default(),
            );
            // Draw at the scene's scale even if a window reports another.
            let k = s / layer.scale;
            canvas.draw_pixmap(
                0,
                0,
                window.as_ref(),
                &tiny_skia::PixmapPaint {
                    quality: tiny_skia::FilterQuality::Bicubic,
                    ..Default::default()
                },
                tiny_skia::Transform::from_scale(k, k).post_translate(rect.x * s, rect.y * s),
                Some(&mask),
            );
        }
        let over = self.over_svg(&rects, overlay);
        let tree = usvg::Tree::from_str(&over, &self.fonts)?;
        resvg::render(&tree, tiny_skia::Transform::from_scale(s, s), &mut canvas.as_mut());
        Ok(canvas)
    }

    fn render_svg(&self, svg: &str) -> anyhow::Result<tiny_skia::Pixmap> {
        let (w, h) = self.size();
        let mut pixmap = tiny_skia::Pixmap::new(w, h).context("pixmap")?;
        let tree = usvg::Tree::from_str(svg, &self.fonts)?;
        let scale = tiny_skia::Transform::from_scale(self.scale, self.scale);
        resvg::render(&tree, scale, &mut pixmap.as_mut());
        Ok(pixmap)
    }

    /// The width of `text` in the given style, in points.
    fn text_width(&mut self, text: &str, style: &str) -> f32 {
        let key = (format!("{style}\u{0}{text}"), false);
        if let Some(&w) = self.widths.get(&key) {
            return w;
        }
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="2000" height="100"><text x="0" y="50" {style}>{}</text></svg>"#,
            escape(text)
        );
        let w = usvg::Tree::from_str(&svg, &self.fonts)
            .map(|t| t.root().abs_bounding_box().width())
            .unwrap_or(text.chars().count() as f32 * 12.);
        self.widths.insert(key, w);
        w
    }

    fn over_svg(&mut self, rects: &[Rect], overlay: &Overlay) -> String {
        let mut svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}" viewBox="0 0 {WIDTH} {HEIGHT}">"#
        );
        // Hairline window borders, as macOS draws them.
        for r in rects {
            svg += &format!(
                r##"<rect x="{}" y="{}" width="{}" height="{}" rx="{CORNER}" fill="none" stroke="#ffffff" stroke-opacity="0.13" stroke-width="1"/>"##,
                r.x + 0.5,
                r.y + 0.5,
                r.w - 1.,
                r.h - 1.
            );
        }
        // Menu bar: Quarter's item, then the clock, on the right.
        const BAR_TEXT: &str =
            r##"font-family="Inter" font-size="13" font-weight="500" fill="#ffffff""##;
        svg += &format!(
            r##"<rect width="{WIDTH}" height="{MENU_BAR}" fill="#000000" fill-opacity="0.35"/><text x="{}" y="18.5" text-anchor="end" {BAR_TEXT}>{}</text>"##,
            WIDTH - 14.,
            escape(&overlay.clock)
        );
        let clock_w = self.text_width(&overlay.clock, BAR_TEXT);
        let tray_right = WIDTH - 14. - clock_w - 20.;
        let tray_w = if overlay.tray.is_empty() {
            0.
        } else {
            svg += &format!(
                r#"<text x="{tray_right}" y="18.5" text-anchor="end" {BAR_TEXT}>{}</text>"#,
                escape(&overlay.tray)
            );
            self.text_width(&overlay.tray, BAR_TEXT) + 6.
        };
        svg += &format!(
            r#"<g transform="translate({} 6) scale(0.16)">{LOGO}</g>"#,
            tray_right - tray_w - 16.
        );
        // Key labels, centred along the bottom.
        let (pad, gap, h) = (18., 10., 48.);
        let widths: Vec<f32> = overlay
            .labels
            .iter()
            .map(|(t, typed, _)| self.text_width(t, label_font(*typed)) + pad * 2.)
            .collect();
        let total = widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
        let mut x = (WIDTH - total) / 2.;
        let y = HEIGHT - h - 26.;
        for ((t, typed, alpha), w) in overlay.labels.iter().zip(&widths) {
            svg += &format!(
                r##"<g opacity="{}"><rect x="{x}" y="{y}" width="{w}" height="{h}" rx="12" fill="#111114" fill-opacity="0.92" stroke="#ffffff" stroke-opacity="0.16"/><text x="{}" y="{}" text-anchor="middle" {}>{}</text></g>"##,
                *alpha as f32 / 8.,
                x + w / 2.,
                y + 31.5,
                label_font(*typed),
                escape(t)
            );
            x += w + gap;
        }
        svg + "</svg>"
    }
}

fn label_font(typed: bool) -> &'static str {
    if typed {
        r##"font-family="Inter" font-size="22" font-weight="500" fill="#ffffff""##
    } else {
        r##"font-family="Inter, DejaVu Sans" font-size="22" font-weight="600" fill="#ffffff""##
    }
}

/// The backdrop with a soft shadow under each window.
fn under_svg(rects: &[Rect]) -> String {
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}" viewBox="0 0 {WIDTH} {HEIGHT}"><defs><radialGradient id="glow" cx="0.5" cy="0" r="0.9"><stop offset="0" stop-color="#2b2850"/><stop offset="1" stop-color="#141418"/></radialGradient><filter id="shadow" x="-20%" y="-20%" width="140%" height="160%"><feGaussianBlur stdDeviation="22"/></filter></defs><rect width="{WIDTH}" height="{HEIGHT}" fill="url(#glow)"/>"##
    );
    for r in rects {
        svg += &format!(
            r##"<rect x="{}" y="{}" width="{}" height="{}" rx="{CORNER}" fill="#000000" fill-opacity="0.55" filter="url(#shadow)"/>"##,
            r.x,
            r.y + 14.,
            r.w,
            r.h
        );
    }
    svg + "</svg>"
}

fn rounded(r: &Rect, s: f32) -> tiny_skia::Path {
    let (x, y, w, h, c) = (r.x * s, r.y * s, r.w * s, r.h * s, CORNER * s);
    // Quadratic corners are close enough at this radius.
    let mut p = tiny_skia::PathBuilder::new();
    p.move_to(x + c, y);
    p.line_to(x + w - c, y);
    p.quad_to(x + w, y, x + w, y + c);
    p.line_to(x + w, y + h - c);
    p.quad_to(x + w, y + h, x + w - c, y + h);
    p.line_to(x + c, y + h);
    p.quad_to(x, y + h, x, y + h - c);
    p.line_to(x, y + c);
    p.quad_to(x, y, x + c, y);
    p.close();
    p.finish().expect("non-empty rect")
}

/// GPUI's image is straight RGBA; tiny-skia wants premultiplied.
fn to_pixmap(image: &RgbaImage) -> anyhow::Result<tiny_skia::Pixmap> {
    let mut data = image.as_raw().clone();
    for px in data.chunks_exact_mut(4) {
        let a = px[3] as u16;
        if a < 255 {
            for c in &mut px[..3] {
                *c = ((*c as u16 * a + 127) / 255) as u8;
            }
        }
    }
    let size =
        tiny_skia::IntSize::from_wh(image.width(), image.height()).context("empty window")?;
    tiny_skia::Pixmap::from_vec(data, size).context("window pixels")
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

async fn sleep(cx: &mut AsyncApp, d: Duration) {
    cx.background_executor().timer(d).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_script() {
        let steps = parse_script(
            "# intro\nwait 500\nhotkey cmd-shift-space # opens the picker\ntype a # b\nkey down enter\n",
        )
        .unwrap();
        assert_eq!(steps.len(), 4);
        assert!(matches!(&steps[2], Step::Type(t) if t == "a # b"));
        assert!(matches!(&steps[3], Step::Keys(k) if k == &["down", "enter"]));
        assert!(parse_script("jump 3").is_err());
        assert!(parse_script("key cmd-a-b").is_err());
        assert!(parse_script("open nothing").is_err());
    }

    #[test]
    fn labels_read_like_a_mac() {
        let l = |s: &str| label(&Keystroke::parse(s).unwrap());
        assert_eq!(l("cmd-shift-space"), "⇧⌘Space");
        assert_eq!(l("cmd-y"), "⌘Y");
        assert_eq!(l("enter"), "↵");
        assert_eq!(l("down"), "↓");
    }

    #[test]
    fn typing_joins_into_one_label() {
        let mut k = Keycast::default();
        for c in "abc".chars() {
            k.typed(c);
        }
        k.combo("↓".into());
        k.combo("↓".into());
        let v = k.visible();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].0, "abc");
        assert_eq!(v[1].0, "↓ ×2");
    }
}
