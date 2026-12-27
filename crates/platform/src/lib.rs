//! Operating-system integration: menu bar / tray, global hotkey, sleep/wake
//! events, reminder notifications, app activation policy, data paths and local time.
//!
//! The desktop crate only sees [`PlatformEvent`]s and a small control surface
//! ([`Integration::set_tracking`]). Everything OS-specific lives here.

use std::path::PathBuf;
use std::sync::Arc;

pub mod context;
#[cfg(target_os = "macos")]
mod context_macos;
mod hotkey;
mod icon;
#[cfg(target_os = "macos")]
mod keychain;
#[cfg(target_os = "macos")]
mod macos;
pub mod notify;
#[cfg(target_os = "macos")]
mod notify_macos;
#[cfg(not(target_os = "macos"))]
mod unsupported;

pub use hotkey::parse_hotkey;
#[cfg(target_os = "macos")]
pub use macos::{
    Integration, hide_from_dock, login_item, report_key_window, show_in_dock, voice_over_running,
    wake_accessibility,
};
#[cfg(not(target_os = "macos"))]
pub use unsupported::{Integration, hide_from_dock, login_item, show_in_dock};

/// Events forwarded to the application through its event sink, without polling.
/// OS callbacks originate on the main thread; activity can change on workers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlatformEvent {
    /// Background work changed between idle and pending.
    BusyChanged(bool),
    /// System accessibility display preferences changed.
    AccessibilityChanged,
    /// Global shortcut pressed.
    TogglePalette,
    /// "Open Task Picker" chosen from the menu bar.
    OpenPalette,
    StopTimer,
    /// Open the running task in the provider's web app.
    OpenCurrentTask,
    ShowHistory,
    ShowSettings,
    /// "New Task from Email…"
    ImportEmail,
    /// The update menu item: check for updates, or restart into one that is
    /// ready.
    UpdateMenu,
    Quit,
    /// The system is about to sleep.
    WillSleep,
    /// The system woke from sleep.
    DidWake,
}

pub type EventSink = Arc<dyn Fn(PlatformEvent) + Send + Sync + 'static>;

/// What the menu bar should show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayStatus {
    /// Short text next to the icon, e.g. `"Design hero · 0:42"`. `None` = icon only.
    pub title: Option<String>,
    /// Descriptive first line of the menu, e.g. `"Design hero — Website (Acme)"`.
    pub detail: Option<String>,
    pub tracking: bool,
    /// Text of the "open the running task" item, e.g. `"Open in Teamwork"`;
    /// `None` disables it (idle, or a task the provider does not know yet).
    pub open_task: Option<String>,
}

/// Secrets (provider API keys) in the OS credential store — the login
/// Keychain on macOS, an encrypted IndexedDB store in the browser (see
/// `web_store.js`). Never written to the database or to logs.
pub mod secrets {
    #[cfg(target_family = "wasm")]
    pub use super::web_store::{delete, get, load, set};

    #[cfg(target_os = "macos")]
    pub use super::keychain::{delete, get, set};

    // TODO(windows/linux): Credential Manager / Secret Service.
    #[cfg(not(any(target_os = "macos", target_family = "wasm")))]
    pub fn get(_account: &str) -> Option<String> {
        None
    }

    #[cfg(not(any(target_os = "macos", target_family = "wasm")))]
    pub fn set(_account: &str, _secret: &str) -> Result<(), String> {
        Err("no secure credential store on this platform yet".into())
    }

    #[cfg(not(any(target_os = "macos", target_family = "wasm")))]
    pub fn delete(_account: &str) {}
}

/// The web build's storage in IndexedDB (`web_store.js`): the secret store
/// and the demo's database snapshot.
///
/// Web Crypto and IndexedDB are async but [`secrets::get`] is not, so
/// [`secrets::load`] decrypts everything once at startup into a cache;
/// `set`/`delete` update the cache at once and write through in the
/// background.
#[cfg(target_family = "wasm")]
pub mod web_store {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;

    #[wasm_bindgen(module = "/src/web_store.js")]
    extern "C" {
        #[wasm_bindgen(js_name = loadDb)]
        fn load_db_js() -> js_sys::Promise;
        #[wasm_bindgen(js_name = saveDb)]
        fn save_db_js(bytes: &[u8]) -> js_sys::Promise;
        #[wasm_bindgen(js_name = resetAll)]
        fn reset_all() -> js_sys::Promise;
        #[wasm_bindgen(js_name = loadSecrets)]
        fn load_secrets() -> js_sys::Promise;
        #[wasm_bindgen(js_name = putSecret)]
        fn put_secret(account: &str, secret: &str) -> js_sys::Promise;
        #[wasm_bindgen(js_name = deleteSecret)]
        fn delete_secret(account: &str) -> js_sys::Promise;
    }

    thread_local! {
        static CACHE: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
        /// Set by [`reset`]: nothing more is written before the page reloads.
        static RESET: Cell<bool> = const { Cell::new(false) };
    }

    /// The saved database snapshot, if any.
    pub async fn load_db() -> Option<Vec<u8>> {
        match JsFuture::from(load_db_js()).await {
            Ok(v) if !v.is_undefined() => Some(js_sys::Uint8Array::new(&v).to_vec()),
            Ok(_) => None,
            Err(e) => {
                log(&format!("quarter: could not read the saved demo ({e:?})"));
                None
            }
        }
    }

    /// Saves a database snapshot in the background.
    pub fn save_db(bytes: &[u8]) {
        if !RESET.get() {
            write_through(save_db_js(bytes));
        }
    }

    /// Forgets everything saved (Reset Demo) and stops saving; the page
    /// reloads next. Resolves once the stores are cleared.
    pub fn reset() -> js_sys::Promise {
        RESET.set(true);
        CACHE.with_borrow_mut(HashMap::clear);
        reset_all()
    }

    /// Reads and decrypts the saved secrets. Call once, before the app runs.
    /// If the browser store is unavailable (private mode, blocked storage)
    /// the app runs without saved secrets.
    pub async fn load() {
        let pairs = match JsFuture::from(load_secrets()).await {
            Ok(v) => js_sys::Array::from(&v),
            Err(e) => {
                log(&format!("quarter: no saved secrets ({e:?})"));
                return;
            }
        };
        CACHE.with_borrow_mut(|cache| {
            for pair in pairs.iter() {
                let pair = js_sys::Array::from(&pair);
                if let (Some(k), Some(v)) = (pair.get(0).as_string(), pair.get(1).as_string()) {
                    cache.insert(k, v);
                }
            }
        });
    }

    pub fn get(account: &str) -> Option<String> {
        CACHE.with_borrow(|c| c.get(account).filter(|s| !s.is_empty()).cloned())
    }

    pub fn set(account: &str, secret: &str) -> Result<(), String> {
        if secret.is_empty() {
            delete(account);
            return Ok(());
        }
        CACHE.with_borrow_mut(|c| c.insert(account.into(), secret.into()));
        if !RESET.get() {
            write_through(put_secret(account, secret));
        }
        Ok(())
    }

    pub fn delete(account: &str) {
        CACHE.with_borrow_mut(|c| c.remove(account));
        if !RESET.get() {
            write_through(delete_secret(account));
        }
    }

    fn write_through(promise: js_sys::Promise) {
        wasm_bindgen_futures::spawn_local(async move {
            if let Err(e) = JsFuture::from(promise).await {
                log(&format!("quarter: could not save in this browser ({e:?})"));
            }
        });
    }

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_namespace = console, js_name = warn)]
        fn log(msg: &str);
    }
}

/// Opens a URL in the default browser (`xdg-open` outside macOS).
#[cfg(not(target_family = "wasm"))]
pub fn open_url(url: &str) -> Result<(), String> {
    let opener = if cfg!(target_os = "macos") { "/usr/bin/open" } else { "xdg-open" };
    std::process::Command::new(opener)
        .arg(url)
        .status()
        .map_err(|e| format!("could not open the browser: {e}"))
        .and_then(|s| if s.success() { Ok(()) } else { Err("could not open the browser".into()) })
}

/// Opens a URL in a new tab (the web build).
#[cfg(target_family = "wasm")]
pub fn open_url(url: &str) -> Result<(), String> {
    use wasm_bindgen::JsCast;
    let global = js_sys::global();
    let open = js_sys::Reflect::get(&global, &"open".into())
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
        .ok_or("could not open a new tab")?;
    open.call3(&global, &url.into(), &"_blank".into(), &"noopener".into())
        .map(drop)
        .map_err(|_| "could not open a new tab".into())
}

/// Per-user application data directory. Overridable with `QUARTER_DATA_DIR`
/// (used by tests and benchmarks to run against a scratch database).
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("QUARTER_DATA_DIR") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| ".".into());
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Quarter")
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or(home).join("Quarter")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"))
            .join("quarter")
    }
}

/// Offset of local time from UTC, in seconds, at the given instant (DST-aware).
#[cfg(unix)]
pub fn utc_offset_secs(ts_ms: i64) -> i32 {
    let t = (ts_ms / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `localtime_r` is the re-entrant variant and writes only into `tm`.
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return 0;
    }
    tm.tm_gmtoff as i32
}

/// The browser's time zone (`Date#getTimezoneOffset` is UTC minus local, in
/// minutes).
#[cfg(target_family = "wasm")]
pub fn utc_offset_secs(ts_ms: i64) -> i32 {
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ts_ms as f64));
    -(date.get_timezone_offset() * 60.0) as i32
}

#[cfg(not(any(unix, target_family = "wasm")))]
pub fn utc_offset_secs(_ts_ms: i64) -> i32 {
    0 // TODO(windows): GetTimeZoneInformationForYear / SystemTimeToTzSpecificLocalTime
}

/// Whether the system shows times as `2:05 PM` rather than `14:05`: the
/// region's custom, or the user's own choice in System Settings.
#[cfg(target_os = "macos")]
pub fn prefers_twelve_hour() -> bool {
    use objc2_foundation::{NSDateFormatter, NSLocale, NSString};
    // "j" stands for the hour in the locale's preferred format.
    NSDateFormatter::dateFormatFromTemplate_options_locale(
        &NSString::from_str("j"),
        0,
        Some(&NSLocale::currentLocale()),
    )
    .is_none_or(|f| is_twelve_hour_pattern(&f.to_string()))
}

/// The browser's locale decides in the web build.
#[cfg(target_family = "wasm")]
pub fn prefers_twelve_hour() -> bool {
    let options = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&options, &"hour".into(), &"numeric".into());
    let format = js_sys::Intl::DateTimeFormat::new(&js_sys::Array::new(), &options);
    js_sys::Reflect::get(&format.resolved_options(), &"hour12".into())
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

#[cfg(not(any(target_os = "macos", target_family = "wasm")))]
pub fn prefers_twelve_hour() -> bool {
    true // TODO(windows/linux): GetLocaleInfoEx / nl_langinfo
}

/// Whether a Unicode date pattern has a 12-hour hour (`h` or `K`), ignoring
/// quoted text such as the `h` in French `HH 'h'`.
#[cfg(any(target_os = "macos", test))]
fn is_twelve_hour_pattern(pattern: &str) -> bool {
    pattern.split('\'').step_by(2).any(|part| part.contains(['h', 'K']))
}

/// An exclusive advisory lock that prevents two app instances from tracking
/// time against the same database at once. Released when dropped or when the
/// process exits (including crashes).
pub struct InstanceLock {
    _file: std::fs::File,
}

impl InstanceLock {
    /// Returns `None` if another instance holds the lock.
    #[cfg(unix)]
    pub fn acquire(dir: &std::path::Path) -> std::io::Result<Option<Self>> {
        use std::os::fd::AsRawFd;
        std::fs::create_dir_all(dir)?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("quarter.lock"))?;
        // SAFETY: plain syscall on a file descriptor we own.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        Ok((rc == 0).then_some(Self { _file: file }))
    }

    #[cfg(not(unix))]
    pub fn acquire(dir: &std::path::Path) -> std::io::Result<Option<Self>> {
        // TODO(windows): CreateMutexW / LockFileEx.
        std::fs::create_dir_all(dir)?;
        let file = std::fs::File::create(dir.join("quarter.lock"))?;
        Ok(Some(Self { _file: file }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_lock_is_refused_until_first_is_dropped() {
        let dir = std::env::temp_dir().join(format!("quarter-lock-{}", std::process::id()));
        let first = InstanceLock::acquire(&dir).unwrap();
        assert!(first.is_some());
        // flock locks are per open file description, so a second open in the
        // same process conflicts just like a second process would.
        assert!(InstanceLock::acquire(&dir).unwrap().is_none());
        drop(first);
        assert!(InstanceLock::acquire(&dir).unwrap().is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hour_patterns_tell_the_clock() {
        for twelve in ["h a", "h\u{202f}a", "a h", "Bh時", "aK時"] {
            assert!(is_twelve_hour_pattern(twelve), "{twelve}");
        }
        for twenty_four in ["HH", "H", "HH 'h'", "HH 'Uhr'", "H時"] {
            assert!(!is_twelve_hour_pattern(twenty_four), "{twenty_four}");
        }
    }

    #[test]
    fn utc_offset_is_plausible() {
        let off = utc_offset_secs(1_796_306_700_000);
        assert!((-14 * 3600..=14 * 3600).contains(&off));
    }
}
