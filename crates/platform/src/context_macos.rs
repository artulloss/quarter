//! macOS context provider (see `context.rs` for what it reads and why).
//!
//! The main thread only records which app is in front (from `NSWorkspace`
//! notifications) and whether the session is locked or asleep. A single
//! worker thread does everything that can block: Accessibility queries
//! (with a short messaging timeout) and `osascript` for browser URLs (with
//! a hard timeout). It sleeps on a condition variable between polls and is
//! woken early by app switches, so it costs nothing while idle.

use std::collections::HashSet;
use std::ffi::c_void;
use std::io::Read;
use std::process::{Command, Stdio};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSWorkspace, NSWorkspaceDidActivateApplicationNotification, NSWorkspaceDidWakeNotification,
    NSWorkspaceSessionDidBecomeActiveNotification, NSWorkspaceSessionDidResignActiveNotification,
    NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{
    MainThreadMarker, NSDictionary, NSDistributedNotificationCenter, NSNotification,
    NSNotificationCenter, NSNumber, NSObjectProtocol, NSOperationQueue, NSProcessInfo, NSString,
};

use crate::context::{
    ContextConfig, ContextEvent, ContextSink, Observation, browser_script, parse_browser_output,
    shows_folder,
};

/// Longest wait for a browser's AppleScript answer.
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(3);
/// The first request to a browser may wait on macOS's Automation prompt;
/// killing the script would dismiss it.
const FIRST_SCRIPT_TIMEOUT: Duration = Duration::from_secs(120);
/// Longest wait for an app's Accessibility answer.
const AX_TIMEOUT: f32 = 0.25;
/// AppleScript error: the user refused Automation access.
const NOT_AUTHORIZED: &str = "-1743";

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    fn AXUIElementCreateApplication(pid: i32) -> *const c_void;
    fn AXUIElementCopyAttributeValue(
        element: *const c_void,
        attribute: *const c_void,
        value: *mut *const c_void,
    ) -> i32;
    fn AXUIElementSetMessagingTimeout(element: *const c_void, seconds: f32) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
    fn CFGetTypeID(cf: *const c_void) -> usize;
    fn CFStringGetTypeID() -> usize;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
}

/// Context awareness is implemented on this platform.
pub fn supported() -> bool {
    true
}

/// Whether Quarter may read window titles (System Settings › Privacy &
/// Security › Accessibility). Never prompts.
pub fn accessibility_trusted() -> bool {
    // SAFETY: no arguments, no preconditions.
    unsafe { AXIsProcessTrusted() }
}

/// This macOS's version: (major, minor).
pub fn os_version() -> (isize, isize) {
    let v = NSProcessInfo::processInfo().operatingSystemVersion();
    (v.majorVersion, v.minorVersion)
}

/// The page that lists apps with Accessibility access. Its name differs
/// between versions (see [`crate::context::access_page`]), its address not.
const ACCESS_PAGE_URL: &str =
    "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Accessibility";

/// Asks macOS to list Quarter among the apps with Accessibility access and
/// opens that list. Only on an explicit user request.
pub fn request_accessibility() {
    let key = NSString::from_str("AXTrustedCheckOptionPrompt");
    let yes = NSNumber::new_bool(true);
    let options: Retained<NSDictionary<NSString, NSNumber>> =
        NSDictionary::from_slices(&[&*key], &[&*yes]);
    // SAFETY: a valid CFDictionary (toll-free bridged NSDictionary) that
    // outlives the call.
    unsafe { AXIsProcessTrustedWithOptions(Retained::as_ptr(&options).cast()) };
    if let Err(e) = crate::open_url(ACCESS_PAGE_URL) {
        eprintln!("quarter: could not open System Settings: {e}");
    }
}

#[derive(Clone, Debug, Default)]
struct FrontApp {
    pid: i32,
    bundle_id: String,
    name: String,
}

#[derive(Default)]
struct Flags {
    /// The worker should observe now.
    wake: bool,
    stop: bool,
}

struct Shared {
    front: Mutex<Option<FrontApp>>,
    locked: AtomicBool,
    asleep: AtomicBool,
    config: Mutex<ContextConfig>,
    flags: Mutex<Flags>,
    signal: Condvar,
    /// Browsers that refused Automation access; not asked again until the
    /// configuration changes.
    denied: Mutex<HashSet<String>>,
    /// Browsers that answered before (so no permission prompt is pending).
    granted: Mutex<HashSet<String>>,
}

impl Shared {
    fn wake(&self) {
        self.flags.lock().unwrap().wake = true;
        self.signal.notify_one();
    }
}

type Observer = Retained<ProtocolObject<dyn NSObjectProtocol>>;

/// Runs while context awareness is on; dropping it stops observing.
pub struct ContextMonitor {
    shared: Arc<Shared>,
    workspace_observers: Vec<Observer>,
    distributed_observers: Vec<Observer>,
}

impl ContextMonitor {
    /// Must be called on the main thread.
    pub fn start(sink: ContextSink, config: ContextConfig) -> Self {
        let shared = Arc::new(Shared {
            front: Mutex::new(None),
            locked: AtomicBool::new(false),
            asleep: AtomicBool::new(false),
            config: Mutex::new(config),
            flags: Mutex::new(Flags { wake: true, stop: false }),
            signal: Condvar::new(),
            denied: Mutex::new(HashSet::new()),
            granted: Mutex::new(HashSet::new()),
        });
        if MainThreadMarker::new().is_some() {
            *shared.front.lock().unwrap() = front_app();
        }
        let workspace_observers = observe_workspace(&shared);
        let distributed_observers = observe_lock(&shared);
        let worker = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("quarter-context".into())
            .spawn(move || run_worker(worker, sink));
        if let Err(e) = spawned {
            eprintln!("quarter: context awareness could not start: {e}");
        }
        Self { shared, workspace_observers, distributed_observers }
    }

    pub fn set_config(&self, config: ContextConfig) {
        *self.shared.config.lock().unwrap() = config;
        self.shared.denied.lock().unwrap().clear();
        self.shared.wake();
    }

    /// Observe now (e.g. right before the picker opens).
    pub fn poke(&self) {
        self.shared.wake();
    }
}

impl Drop for ContextMonitor {
    fn drop(&mut self) {
        {
            let mut flags = self.shared.flags.lock().unwrap();
            flags.stop = true;
        }
        self.shared.signal.notify_one();
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        for o in self.workspace_observers.drain(..) {
            // SAFETY: tokens returned by this center's addObserver.
            unsafe { center.removeObserver(o.as_ref()) };
        }
        let center = NSDistributedNotificationCenter::defaultCenter();
        for o in self.distributed_observers.drain(..) {
            // SAFETY: as above, for the distributed center.
            unsafe { center.removeObserver(o.as_ref()) };
        }
    }
}

/// The name of the installed app with this bundle id (any case), from its
/// file name.
pub fn installed_app_name(bundle_id: &str) -> Option<String> {
    let url = NSWorkspace::sharedWorkspace()
        .URLForApplicationWithBundleIdentifier(&NSString::from_str(bundle_id))?;
    let path = url.path()?.to_string();
    Some(std::path::Path::new(&path).file_stem()?.to_str()?.to_string())
}

fn front_app() -> Option<FrontApp> {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    Some(FrontApp {
        pid: app.processIdentifier(),
        bundle_id: app.bundleIdentifier().map(|s| s.to_string()).unwrap_or_default(),
        name: app.localizedName().map(|s| s.to_string()).unwrap_or_default(),
    })
}

fn add_observer(
    center: &NSNotificationCenter,
    name: &NSString,
    shared: &Arc<Shared>,
    on: impl Fn(&Shared) + 'static,
) -> Observer {
    let shared = shared.clone();
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        on(&shared);
        shared.wake();
    });
    // SAFETY: called on the main thread; delivered on the main queue; the
    // token is removed in `Drop`.
    unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(name),
            None,
            Some(&NSOperationQueue::mainQueue()),
            &block,
        )
    }
}

fn observe_workspace(shared: &Arc<Shared>) -> Vec<Observer> {
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: reading extern statics provided by AppKit.
    let (activate, sleep, wake, resign, become_active) = unsafe {
        (
            NSWorkspaceDidActivateApplicationNotification,
            NSWorkspaceWillSleepNotification,
            NSWorkspaceDidWakeNotification,
            NSWorkspaceSessionDidResignActiveNotification,
            NSWorkspaceSessionDidBecomeActiveNotification,
        )
    };
    vec![
        add_observer(&center, activate, shared, |s| *s.front.lock().unwrap() = front_app()),
        add_observer(&center, sleep, shared, |s| s.asleep.store(true, Ordering::Relaxed)),
        add_observer(&center, wake, shared, |s| s.asleep.store(false, Ordering::Relaxed)),
        add_observer(&center, resign, shared, |s| s.locked.store(true, Ordering::Relaxed)),
        add_observer(&center, become_active, shared, |s| {
            s.locked.store(false, Ordering::Relaxed);
            *s.front.lock().unwrap() = front_app();
        }),
    ]
}

fn observe_lock(shared: &Arc<Shared>) -> Vec<Observer> {
    let center = NSDistributedNotificationCenter::defaultCenter();
    let locked = NSString::from_str("com.apple.screenIsLocked");
    let unlocked = NSString::from_str("com.apple.screenIsUnlocked");
    vec![
        add_observer(&center, &locked, shared, |s| s.locked.store(true, Ordering::Relaxed)),
        add_observer(&center, &unlocked, shared, |s| {
            s.locked.store(false, Ordering::Relaxed);
            *s.front.lock().unwrap() = front_app();
        }),
    ]
}

fn run_worker(shared: Arc<Shared>, sink: ContextSink) {
    let own_pid = std::process::id() as i32;
    let mut was_away = false;
    loop {
        let poll = Duration::from_secs(shared.config.lock().unwrap().poll_secs.max(1));
        {
            let flags = shared.flags.lock().unwrap();
            let (mut flags, _) =
                shared.signal.wait_timeout_while(flags, poll, |f| !f.wake && !f.stop).unwrap();
            if flags.stop {
                return;
            }
            flags.wake = false;
        }
        if shared.locked.load(Ordering::Relaxed) || shared.asleep.load(Ordering::Relaxed) {
            if !was_away {
                sink(ContextEvent::Away);
                was_away = true;
            }
            continue;
        }
        was_away = false;
        let Some(front) = shared.front.lock().unwrap().clone() else { continue };
        let config = *shared.config.lock().unwrap();
        let mut obs = Observation {
            bundle_id: front.bundle_id.clone(),
            app_name: front.name.clone(),
            idle_secs: idle_secs(),
            own_app: front.pid == own_pid,
            ..Observation::default()
        };
        if !obs.own_app {
            if config.window_titles && accessibility_trusted() {
                (obs.window_title, obs.document) =
                    window_info(front.pid, shows_folder(&front.bundle_id));
            }
            if config.browser_urls
                && let Some(script) = browser_script(&front.bundle_id)
            {
                if shared.denied.lock().unwrap().contains(&front.bundle_id) {
                    obs.browser_denied = true;
                } else {
                    let timeout = if shared.granted.lock().unwrap().contains(&front.bundle_id) {
                        SCRIPT_TIMEOUT
                    } else {
                        FIRST_SCRIPT_TIMEOUT
                    };
                    match run_script(&script, timeout) {
                        Ok(out) => {
                            shared.granted.lock().unwrap().insert(front.bundle_id.clone());
                            if let Some((url, private)) = parse_browser_output(&out) {
                                obs.url = Some(url);
                                obs.private = private;
                            }
                        }
                        Err(denied) => {
                            if denied {
                                shared.denied.lock().unwrap().insert(front.bundle_id.clone());
                                obs.browser_denied = true;
                            }
                        }
                    }
                }
            }
            if obs.private {
                obs.window_title = None;
            }
        }
        if shared.flags.lock().unwrap().stop {
            return;
        }
        sink(ContextEvent::Observed(obs));
    }
}

fn idle_secs() -> u64 {
    // kCGEventSourceStateCombinedSessionState, kCGAnyInputEventType.
    // SAFETY: plain query, no preconditions.
    let secs = unsafe { CGEventSourceSecondsSinceLastEventType(0, u32::MAX) };
    if secs.is_finite() && secs > 0.0 { secs as u64 } else { 0 }
}

/// Copies a string attribute of an AX element; `None` if missing.
///
/// # Safety
/// `element` must be a valid AXUIElementRef.
unsafe fn ax_copy(element: *const c_void, attribute: &str) -> Option<*const c_void> {
    let name = NSString::from_str(attribute);
    let mut value: *const c_void = std::ptr::null();
    // SAFETY: valid element and toll-free bridged CFString; `value` receives a
    // +1 reference on success.
    let err = unsafe {
        AXUIElementCopyAttributeValue(element, Retained::as_ptr(&name).cast(), &mut value)
    };
    (err == 0 && !value.is_null()).then_some(value)
}

/// A string attribute of an element.
///
/// # Safety
/// `element` must be a valid AXUIElementRef.
unsafe fn ax_string(element: *const c_void, attribute: &str) -> Option<String> {
    // SAFETY: the value is checked to be a string before it is read as one,
    // and its +1 reference is released.
    unsafe {
        let value = ax_copy(element, attribute)?;
        let s = (CFGetTypeID(value) == CFStringGetTypeID())
            .then(|| (*(value as *const NSString)).to_string());
        CFRelease(value);
        s.filter(|s| !s.trim().is_empty())
    }
}

/// The focused window's title and, if asked for, its document.
fn window_info(pid: i32, document: bool) -> (Option<String>, Option<String>) {
    // SAFETY: AX calls on references we own; every +1 reference is released.
    unsafe {
        let app = AXUIElementCreateApplication(pid);
        if app.is_null() {
            return (None, None);
        }
        AXUIElementSetMessagingTimeout(app, AX_TIMEOUT);
        let info = ax_copy(app, "AXFocusedWindow").map(|window| {
            let title = ax_string(window, "AXTitle");
            let document = document.then(|| ax_string(window, "AXDocument")).flatten();
            CFRelease(window);
            (title, document)
        });
        CFRelease(app);
        info.unwrap_or_default()
    }
}

/// Runs an AppleScript with a timeout. `Err(true)`: Automation refused.
fn run_script(script: &str, timeout: Duration) -> Result<String, bool> {
    let mut child = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| false)?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                let mut err = String::new();
                if let Some(mut s) = child.stdout.take() {
                    let _ = s.read_to_string(&mut out);
                }
                if let Some(mut s) = child.stderr.take() {
                    let _ = s.read_to_string(&mut err);
                }
                return if status.success() { Ok(out) } else { Err(err.contains(NOT_AUTHORIZED)) };
            }
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(15));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(false);
            }
        }
    }
}
