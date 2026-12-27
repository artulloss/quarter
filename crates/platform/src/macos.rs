//! macOS integration.
//!
//! * Menu bar item + menu: `tray-icon` (wraps `NSStatusItem`/`NSMenu`).
//! * Global shortcut: `global-hotkey` (Carbon `RegisterEventHotKey`; needs no
//!   Accessibility permission, unlike a CGEventTap).
//! * Sleep/wake: `NSWorkspace` notifications, observed on the main queue.
//! * Dock visibility: `NSApplicationActivationPolicyAccessory`.
//!
//! All callbacks are invoked by AppKit on the main thread as part of its run
//! loop. A native timer swaps cached template frames only during pending work;
//! there are no animation timers while idle and no animation worker threads.

use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use block2::RcBlock;
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, ProtocolObject, Sel};
use objc2::{msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSApplicationActivationPolicy, NSImage, NSView, NSWorkspace,
    NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification, NSWorkspaceDidWakeNotification,
    NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSObjectProtocol, NSOperationQueue, NSRunLoop,
    NSRunLoopCommonModes, NSTimer,
};
use tray_icon::menu::accelerator::Accelerator;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::{EventSink, PlatformEvent, TrayStatus, icon, parse_hotkey};

const ID_STATUS: &str = "status";
const ID_OPEN: &str = "open";
const ID_STOP: &str = "stop";
const ID_OPEN_TASK: &str = "open-task";
const ID_HISTORY: &str = "history";
const ID_SETTINGS: &str = "settings";
const ID_EMAIL: &str = "email";
const ID_UPDATE: &str = "update";
const ID_QUIT: &str = "quit";

/// Text of the (disabled) open-task item when no task can be opened.
const OPEN_TASK_IDLE: &str = "Open Current Task";

/// The menu item accelerator shown for a global hotkey.
fn accelerator(hotkey: HotKey) -> Accelerator {
    Accelerator::new(hotkey.mods, hotkey.key)
}

/// Switches the app to "accessory" mode: no Dock icon, no app menu, but windows
/// can still be shown. GPUI forces `Regular` in `applicationDidFinishLaunching`,
/// so this must run from inside the GPUI launch callback (i.e. afterwards).
pub fn hide_from_dock() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    NSApplication::sharedApplication(mtm)
        .setActivationPolicy(NSApplicationActivationPolicy::Accessory);
}

/// Switches the app to "regular" mode: Dock icon and a Cmd-Tab entry. Used
/// while a normal window is open, so it can be minimized to and restored
/// from the Dock, and reached with Cmd-Tab.
pub fn show_in_dock() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    NSApplication::sharedApplication(mtm)
        .setActivationPolicy(NSApplicationActivationPolicy::Regular);
}

/// Whether VoiceOver is on.
pub fn voice_over_running() -> bool {
    NSWorkspace::sharedWorkspace().isVoiceOverEnabled()
}

/// Has the window of `view` build its accessibility tree now, and say which
/// element in it has the keyboard focus. GPUI starts the tree when it is first
/// asked for, and answers that first question with an empty window: VoiceOver
/// then finds nothing inside a window that just opened.
///
/// # Safety
/// `view` must be a live `NSView`.
pub unsafe fn wake_accessibility(view: std::ptr::NonNull<std::ffi::c_void>) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: the caller's promise, and this is the main thread.
    let view = unsafe { view.cast::<NSView>().as_ref() };
    forward_focus(view.class());
    if let Some(content) = view.window().and_then(|w| w.contentView()) {
        let _ = content.accessibilityChildren();
    }
}

/// Has the window of `view`, if it has the keyboard, say so to VoiceOver.
///
/// A panel has the keyboard as soon as it is made, before GPUI listens for that
/// on VoiceOver's behalf, so nothing in it is ever said to be focused. An
/// ordinary window gets it later. GPUI may draw a frame: call it outside of any
/// update.
///
/// # Safety
/// `view` must be a live `NSView` of a GPUI window.
pub unsafe fn report_key_window(view: std::ptr::NonNull<std::ffi::c_void>) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: the caller's promise, and this is the main thread.
    let view = unsafe { view.cast::<NSView>().as_ref() };
    let Some(window) = view.window().filter(|w| w.isKeyWindow()) else { return };
    let changed = sel!(windowDidBecomeKey:);
    if let Some(delegate) = window.delegate()
        && delegate.respondsToSelector(changed)
    {
        // SAFETY: the delegate has the method. GPUI's ignores the notification.
        let _: () =
            unsafe { msg_send![&*delegate, windowDidBecomeKey: std::ptr::null_mut::<AnyObject>()] };
    }
}

/// Lets VoiceOver follow the keyboard focus. AppKit asks the view with the
/// keyboard, GPUI's, which element has the focus, but GPUI attaches its
/// accessibility tree to the content view around it. Unanswered, AppKit names
/// the whole window, and moving through a form is silent.
fn forward_focus(class: &AnyClass) {
    extern "C-unwind" fn focused(view: &NSView, _: Sel) -> *mut AnyObject {
        match view.window().and_then(|w| w.contentView()) {
            // SAFETY: a getter of every view, called on the main thread. The
            // view passed on to is another one: it never has GPUI's class.
            Some(content) => unsafe { msg_send![&*content, accessibilityFocusedUIElement] },
            None => std::ptr::null_mut(),
        }
    }
    let focused: extern "C-unwind" fn(&NSView, Sel) -> *mut AnyObject = focused;
    // SAFETY: the function matches the method's signature, `@@:`. Nothing
    // happens if the class has the method: from an earlier window, or from a
    // GPUI that answers for itself.
    unsafe {
        objc2::ffi::class_addMethod(
            std::ptr::from_ref(class).cast_mut(),
            sel!(accessibilityFocusedUIElement),
            std::mem::transmute::<
                extern "C-unwind" fn(&NSView, Sel) -> *mut AnyObject,
                unsafe extern "C-unwind" fn(),
            >(focused),
            c"@@:".as_ptr(),
        );
    }
}

/// Brings the app to the front for a menu item that shows a window.
///
/// This must run inside the menu item's action. macOS only lets an app take
/// focus while it is handling the user's click, and the application handles
/// menu events later, on its own executor. By then the request is ignored,
/// and an already open window stays behind the active app. Switching to
/// `Regular` first matters too: an `Accessory` app's request is refused.
/// The window that opens keeps the Dock icon (see the desktop crate's
/// `sync_dock`).
fn activate_app() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
}

/// Owns every OS resource; dropping it removes the menu bar item, unregisters
/// the hotkey and removes the notification observers.
pub struct Integration {
    tray: TrayIcon,
    status_item: MenuItem,
    stop_item: MenuItem,
    open_task_item: MenuItem,
    update_item: MenuItem,
    animation: TrayAnimation,
    open_item: MenuItem,
    hotkeys: GlobalHotKeyManager,
    /// The registered palette hotkey; `None` when unbound or the OS refused it.
    hotkey: Option<HotKey>,
    /// Id the event handler compares against; 0 when nothing is registered.
    hotkey_id: Arc<AtomicU32>,
    /// Why `install` could not register the stored hotkey.
    pub hotkey_error: Option<String>,
    observers: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    last: TrayStatus,
}

impl Integration {
    /// Must be called on the main thread after the application has finished
    /// launching (inside GPUI's `Application::run` callback).
    ///
    /// `hotkey` is a gpui keystroke string; `""` means no global hotkey. A
    /// refused registration does not fail the install: see `hotkey_error`.
    pub fn install(sink: EventSink, hotkey: &str) -> Result<Self, String> {
        let static_icon = icon(0.0)?;

        // ---- Menu -------------------------------------------------------------
        let status_item = MenuItem::with_id(ID_STATUS, "Not tracking", false, None);
        let parsed = if hotkey.is_empty() { None } else { Some(parse_hotkey(hotkey)) };
        let open_accel = parsed.as_ref().and_then(|p| p.as_ref().ok()).map(|h| accelerator(*h));
        let open_item = MenuItem::with_id(ID_OPEN, "Open Task Picker…", true, open_accel);
        let stop_item = MenuItem::with_id(ID_STOP, "Stop Timer", false, None);
        let open_task_item = MenuItem::with_id(ID_OPEN_TASK, OPEN_TASK_IDLE, false, None);
        let history_item = MenuItem::with_id(ID_HISTORY, "Review Time…", true, None);
        let email_item = MenuItem::with_id(ID_EMAIL, "New Task from Email…", true, None);
        let settings_item = MenuItem::with_id(ID_SETTINGS, "Settings…", true, None);
        let update_item = MenuItem::with_id(ID_UPDATE, "Check for Updates…", true, None);
        let quit_item = MenuItem::with_id(ID_QUIT, "Quit Quarter", true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &status_item,
            &open_task_item,
            &PredefinedMenuItem::separator(),
            &open_item,
            &stop_item,
            &history_item,
            &email_item,
            &settings_item,
            &PredefinedMenuItem::separator(),
            &update_item,
            &quit_item,
        ])
        .map_err(|e| e.to_string())?;

        let menu_sink = sink.clone();
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
            let ev = match event.id.0.as_str() {
                ID_OPEN => PlatformEvent::OpenPalette,
                ID_STOP => PlatformEvent::StopTimer,
                ID_OPEN_TASK => PlatformEvent::OpenCurrentTask,
                ID_HISTORY => PlatformEvent::ShowHistory,
                ID_SETTINGS => PlatformEvent::ShowSettings,
                ID_EMAIL => PlatformEvent::ImportEmail,
                ID_UPDATE => PlatformEvent::UpdateMenu,
                ID_QUIT => PlatformEvent::Quit,
                _ => return,
            };
            if matches!(
                ev,
                PlatformEvent::ShowHistory
                    | PlatformEvent::ShowSettings
                    | PlatformEvent::ImportEmail
            ) {
                activate_app();
            }
            menu_sink(ev);
        })));
        // We don't use tray click events, but without a handler tray-icon queues
        // them in an unbounded channel nobody drains — a slow leak.
        TrayIconEvent::set_event_handler(Some(|_| {}));

        let tray = TrayIconBuilder::new()
            .with_id("quarter")
            .with_icon_templated(static_icon)
            .with_tooltip("Quarter")
            .with_menu(Box::new(menu))
            .build()
            .map_err(|e| e.to_string())?;

        // ---- Global hotkey ------------------------------------------------------
        let hotkeys = GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
        // Another app (or a second Quarter on another database) may own the
        // shortcut; the menu bar item still opens the picker, so carry on.
        let mut registered = None;
        let mut hotkey_error = None;
        match parsed {
            None => {}
            Some(Err(e)) => hotkey_error = Some(e),
            Some(Ok(hk)) => match hotkeys.register(hk) {
                Ok(()) => registered = Some(hk),
                Err(e) => hotkey_error = Some(e.to_string()),
            },
        }
        let hotkey_id = Arc::new(AtomicU32::new(registered.map_or(0, |h| h.id())));
        let handler_id = hotkey_id.clone();
        let hk_sink = sink.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            let id = handler_id.load(Ordering::Relaxed);
            if id != 0 && event.id() == id && event.state() == HotKeyState::Pressed {
                hk_sink(PlatformEvent::TogglePalette);
            }
        }));

        let animation = TrayAnimation::new(&tray)?;

        // ---- Sleep / wake / accessibility -------------------------------------
        let observers = unsafe { observe_workspace(sink) };
        Ok(Self {
            tray,
            status_item,
            stop_item,
            open_task_item,
            update_item,
            animation,
            open_item,
            hotkeys,
            hotkey: registered,
            hotkey_id,
            hotkey_error,
            observers,
            last: TrayStatus::default(),
        })
    }

    /// Moves the global palette hotkey (and the menu item's accelerator) to
    /// `key`; `""` removes it. The new key is registered before the old one is
    /// released, so a refusal leaves the old hotkey working.
    pub fn set_palette_hotkey(&mut self, key: &str) -> Result<(), String> {
        let next = if key.is_empty() { None } else { Some(parse_hotkey(key)?) };
        let new_hotkey = next;
        if new_hotkey != self.hotkey {
            if let Some(hk) = new_hotkey {
                self.hotkeys.register(hk).map_err(|e| e.to_string())?;
            }
            if let Some(old) = self.hotkey.take() {
                let _ = self.hotkeys.unregister(old);
            }
            self.hotkey = new_hotkey;
            self.hotkey_id.store(new_hotkey.map_or(0, |h| h.id()), Ordering::Relaxed);
        }
        let _ = self.open_item.set_accelerator(next.map(accelerator));
        self.hotkey_error = None;
        Ok(())
    }

    /// Updates the menu bar title, icon and menu. Cheap no-op when unchanged.
    pub fn set_tracking(&mut self, status: &TrayStatus) {
        if *status == self.last {
            return;
        }
        if status.title != self.last.title {
            self.tray.set_title(status.title.as_deref());
        }
        if status.tracking != self.last.tracking {
            self.stop_item.set_enabled(status.tracking);
        }
        if status.open_task != self.last.open_task {
            self.open_task_item.set_text(status.open_task.as_deref().unwrap_or(OPEN_TASK_IDLE));
            self.open_task_item.set_enabled(status.open_task.is_some());
        }
        if status.detail != self.last.detail {
            self.status_item.set_text(status.detail.as_deref().unwrap_or("Not tracking"));
        }
        self.last = status.clone();
    }

    /// Activity is independent of the running time tracker.
    pub fn set_busy(&mut self, busy: bool) {
        self.animation.busy = busy;
        self.refresh_animation();
    }

    pub fn set_sleeping(&mut self, sleeping: bool) {
        self.animation.sleeping = sleeping;
        self.refresh_animation();
    }

    /// Called after activity, sleep/wake or accessibility preferences change.
    pub fn refresh_animation(&mut self) {
        self.animation.refresh(&self.tray);
    }

    /// Sets the text of the update menu item ("Check for Updates…",
    /// "Restart to Update to 0.2.0", …) and whether it can be chosen.
    pub fn set_update_item(&mut self, text: &str, enabled: bool) {
        self.update_item.set_text(text);
        self.update_item.set_enabled(enabled);
    }
}

/// Open at login, through `SMAppService.mainApp` (macOS 13+). The system
/// keeps this state (System Settings › General › Login Items), so it is read
/// from there rather than stored in our database. Only works from a signed
/// app bundle; a bare `cargo run` binary gets an error.
pub mod login_item {
    use objc2_service_management::{SMAppService, SMAppServiceStatus};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum LoginItemStatus {
        Enabled,
        Disabled,
        /// Registered, but the user switched it off in System Settings.
        RequiresApproval,
    }

    pub fn status() -> LoginItemStatus {
        // SAFETY: plain class/instance getters with no preconditions.
        let status = unsafe { SMAppService::mainAppService().status() };
        match status {
            SMAppServiceStatus::Enabled => LoginItemStatus::Enabled,
            SMAppServiceStatus::RequiresApproval => LoginItemStatus::RequiresApproval,
            _ => LoginItemStatus::Disabled,
        }
    }

    pub fn set_enabled(enabled: bool) -> Result<(), String> {
        // SAFETY: as above; errors come back as NSError.
        let service = unsafe { SMAppService::mainAppService() };
        let result = unsafe {
            if enabled {
                service.registerAndReturnError()
            } else {
                service.unregisterAndReturnError()
            }
        };
        result.map_err(|e| format!("could not change Open at login: {}", e.localizedDescription()))
    }

    /// Opens System Settings › Login Items (for `RequiresApproval`).
    pub fn open_system_settings() {
        // SAFETY: no preconditions.
        unsafe { SMAppService::openSystemSettingsLoginItems() };
    }
}

impl Drop for Integration {
    fn drop(&mut self) {
        self.animation.stop(&self.tray);
        if let Some(hk) = self.hotkey {
            let _ = self.hotkeys.unregister(hk);
        }
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        for observer in self.observers.drain(..) {
            unsafe { center.removeObserver(observer.as_ref()) };
        }
    }
}

fn icon(angle: f32) -> Result<Icon, String> {
    Icon::from_rgba_with_scale(icon::tray_rgba(angle), icon::SIZE, icon::SIZE, 2.0)
        .map_err(|e| e.to_string())
}

/// # Safety
/// Must be called on the main thread. The returned observer tokens must be
/// removed from the workspace notification center before being dropped.
unsafe fn observe_workspace(
    sink: EventSink,
) -> Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>> {
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let main_queue = NSOperationQueue::mainQueue();
    let mut observers = Vec::with_capacity(3);
    let names = unsafe {
        [
            (NSWorkspaceWillSleepNotification, PlatformEvent::WillSleep),
            (NSWorkspaceDidWakeNotification, PlatformEvent::DidWake),
            (
                NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
                PlatformEvent::AccessibilityChanged,
            ),
        ]
    };
    for (name, event) in names {
        let sink = sink.clone();
        let block = RcBlock::new(move |_: NonNull<NSNotification>| sink(event));
        // Delivered on the main queue. For WillSleep, macOS waits (up to ~30s)
        // for observers to return, so persisting synchronously here is safe.
        let token = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(name),
                None,
                Some(&main_queue),
                &block,
            )
        };
        observers.push(token);
    }
    observers
}

/// A small fixed cache (~304 KiB of RGBA pixels) avoids rasterizing or
/// allocating images per tick. Only the native button image changes; the
/// timer text and menu layout never rotate. All access is on the main thread.
struct TrayAnimation {
    static_image: Retained<NSImage>,
    frames: Rc<Vec<Retained<NSImage>>>,
    timer: Option<Retained<NSTimer>>,
    busy: bool,
    sleeping: bool,
}

impl TrayAnimation {
    const FRAMES: usize = 60;
    const FPS: f64 = 30.0;

    fn new(tray: &TrayIcon) -> Result<Self, String> {
        let mtm = MainThreadMarker::new().expect("menu bar must be on the main thread");
        let static_image = tray
            .ns_status_item()
            .and_then(|s| s.button(mtm))
            .and_then(|b| b.image())
            .ok_or("menu bar image unavailable")?;
        Ok(Self {
            static_image,
            frames: Rc::new(Vec::new()),
            timer: None,
            busy: false,
            sleeping: false,
        })
    }

    fn refresh(&mut self, tray: &TrayIcon) {
        let reduce_motion = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        if !self.busy || self.sleeping || reduce_motion {
            self.stop(tray);
            return;
        }
        if self.timer.is_some() {
            return; // Overlapping work must not restart the rotation.
        }
        let mtm = MainThreadMarker::new().expect("menu bar must be on the main thread");
        let Some(button) = tray.ns_status_item().and_then(|s| s.button(mtm)) else { return };
        if self.frames.is_empty() {
            // Reuse tray-icon's native image conversion once per angle. AppKit
            // does not draw until we return to the run loop. Keep native images
            // so animation ticks need no PNG encoding, decoding or Icon clones.
            let mut frames = Vec::with_capacity(Self::FRAMES);
            for frame in 0..Self::FRAMES {
                let angle = frame as f32 * std::f32::consts::TAU / Self::FRAMES as f32;
                let result = icon(angle).and_then(|image| {
                    tray.set_icon_templated(Some(image)).map_err(|e| e.to_string())
                });
                if let Err(e) = result {
                    eprintln!("quarter: could not prepare menu bar animation: {e}");
                    button.setImage(Some(&self.static_image));
                    return;
                }
                if let Some(image) = button.image() {
                    frames.push(image);
                }
            }
            button.setImage(Some(&self.static_image));
            if frames.len() != Self::FRAMES {
                return;
            }
            self.frames = Rc::new(frames);
        }
        let frames = self.frames.clone();
        let started = Instant::now();
        let block = RcBlock::new(move |_: NonNull<NSTimer>| {
            // Derive phase from monotonic time so delayed ticks never slow the
            // rotation or cause a burst of catch-up work.
            let frame = (started.elapsed().as_secs_f64() * Self::FPS) as usize % Self::FRAMES;
            button.setImage(Some(&frames[frame]));
        });
        // SAFETY: scheduled only on the main run loop; the block and its
        // AppKit captures are never accessed off the main thread. Common modes
        // keep the indicator moving while its menu is open.
        let timer = unsafe {
            let timer = NSTimer::timerWithTimeInterval_repeats_block(1.0 / Self::FPS, true, &block);
            timer.setTolerance(0.003);
            NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
            timer
        };
        self.timer = Some(timer);
    }

    fn stop(&mut self, tray: &TrayIcon) {
        if let Some(timer) = self.timer.take() {
            timer.invalidate(); // Releases the run-loop callback and captures.
            let mtm = MainThreadMarker::new().expect("menu bar must be on the main thread");
            if let Some(button) = tray.ns_status_item().and_then(|s| s.button(mtm)) {
                button.setImage(Some(&self.static_image));
            }
        }
    }
}

impl Drop for TrayAnimation {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.invalidate();
        }
    }
}
