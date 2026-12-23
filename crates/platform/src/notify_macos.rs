//! Reminder notifications through `UNUserNotificationCenter` (see
//! `notify.rs`).

use std::sync::OnceLock;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{Bool, ProtocolObject};
use objc2::{AnyThread, define_class, msg_send};
use objc2_foundation::{NSArray, NSBundle, NSError, NSObject, NSObjectProtocol, NSSet, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification,
    UNNotificationAction, UNNotificationActionOptions, UNNotificationCategory,
    UNNotificationCategoryOptions, UNNotificationInterruptionLevel,
    UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
    UNNotificationSettings, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};

use crate::notify::{
    ASSOCIATION, CHOOSE, DISMISS, NotifyEvent, NotifySink, PROJECT, Permission, Reminder, START,
    choice_for,
};

static SINK: OnceLock<NotifySink> = OnceLock::new();

fn send(event: NotifyEvent) {
    if let Some(sink) = SINK.get() {
        sink(event);
    }
}

fn bundle_id() -> Option<String> {
    let bundle = NSBundle::mainBundle();
    let id = bundle.bundleIdentifier()?.to_string();
    bundle.bundlePath().to_string().ends_with(".app").then_some(id)
}

/// Whether notifications can be used at all: only from an app bundle.
pub fn supported() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| bundle_id().is_some())
}

/// The notification center; `None` where asking for it would abort.
fn center() -> Option<Retained<UNUserNotificationCenter>> {
    supported().then(UNUserNotificationCenter::currentNotificationCenter)
}

/// Starts reporting to `sink` and clears what an earlier run left behind.
/// Call once, on the main thread, while the app launches. Never prompts.
pub fn install(sink: NotifySink) {
    let Some(center) = center() else { return };
    if SINK.set(sink).is_err() {
        return;
    }
    let delegate = Delegate::new();
    center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    // The center keeps only a weak reference; ours lives as long as the app.
    std::mem::forget(delegate);
    center.removeAllPendingNotificationRequests();
    center.removeAllDeliveredNotifications();
}

/// Reports the current permission through the sink. Never prompts.
pub fn check_permission() {
    let Some(center) = center() else { return };
    let done = RcBlock::new(|settings: std::ptr::NonNull<UNNotificationSettings>| {
        // SAFETY: valid for the duration of the callback.
        let status = unsafe { settings.as_ref() }.authorizationStatus();
        send(NotifyEvent::Permission(match status {
            UNAuthorizationStatus::NotDetermined => Permission::NotAsked,
            UNAuthorizationStatus::Denied => Permission::Denied,
            _ => Permission::Allowed,
        }));
    });
    center.getNotificationSettingsWithCompletionHandler(&done);
}

/// Asks for permission (macOS prompts only the first time) and reports the
/// outcome through the sink.
pub fn request_permission() {
    let Some(center) = center() else { return };
    let done = RcBlock::new(|_granted: Bool, error: *mut NSError| {
        log_error("notification permission", error);
        check_permission();
    });
    center.requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert, &done);
}

fn log_error(what: &str, error: *mut NSError) {
    // SAFETY: null, or valid for the duration of the callback it came from.
    if let Some(error) = unsafe { error.as_ref() } {
        eprintln!("quarter: {what}: {}", error.localizedDescription());
    }
}

/// Shows the reminder now.
pub fn show(reminder: &Reminder) {
    let Some(center) = center() else { return };
    let action = |id: &str, title: &str| {
        UNNotificationAction::actionWithIdentifier_title_options(
            &NSString::from_str(id),
            &NSString::from_str(title),
            UNNotificationActionOptions::empty(),
        )
    };
    let mut actions = Vec::new();
    if let Some(start) = &reminder.start {
        actions.push(action(START, start));
    }
    actions.push(action(PROJECT, &reminder.project));
    actions.push(action(CHOOSE, "Choose Task…"));
    actions.push(action(ASSOCIATION, &reminder.association));
    // Last: the one to lose if macOS shows fewer buttons.
    actions.push(action(DISMISS, "Dismiss"));

    // Button labels belong to a category, so each reminder has its own. Only
    // the latest reminder is ever on screen, so it replaces the one before.
    let id = NSString::from_str(&reminder.id);
    let category = UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
        &id,
        &NSArray::from_retained_slice(&actions),
        &NSArray::new(),
        UNNotificationCategoryOptions::CustomDismissAction,
    );
    center.setNotificationCategories(&NSSet::from_retained_slice(&[category]));

    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&reminder.title));
    content.setBody(&NSString::from_str(&reminder.body));
    content.setCategoryIdentifier(&id);
    // Breaks through Focus. Only honoured when the app is signed with the
    // time-sensitive entitlement (see scripts/bundle.sh); otherwise macOS
    // treats it as an ordinary notification.
    content.setInterruptionLevel(UNNotificationInterruptionLevel::TimeSensitive);
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
    let done = RcBlock::new(|error: *mut NSError| log_error("could not show reminder", error));
    center.addNotificationRequest_withCompletionHandler(&request, Some(&done));
}

/// Removes a reminder from the screen and from Notification Center.
pub fn withdraw(id: &str) {
    let Some(center) = center() else { return };
    let ids = NSArray::from_retained_slice(&[NSString::from_str(id)]);
    center.removePendingNotificationRequestsWithIdentifiers(&ids);
    center.removeDeliveredNotificationsWithIdentifiers(&ids);
}

/// Opens System Settings › Notifications, at Quarter where macOS allows it.
pub fn open_system_settings() {
    let id = bundle_id().unwrap_or_default();
    let url =
        format!("x-apple.systempreferences:com.apple.Notifications-Settings.extension?id={id}");
    if let Err(e) = crate::open_url(&url) {
        eprintln!("quarter: {e}");
    }
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements and `Delegate` does
    // not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "QuarterNotificationDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        // May run on any thread.
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            done: &DynBlock<dyn Fn()>,
        ) {
            send(NotifyEvent::Chosen {
                id: response.notification().request().identifier().to_string(),
                choice: choice_for(&response.actionIdentifier().to_string()),
            });
            done.call(());
        }

        // Without this, nothing shows while Quarter is in front.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            done.call((
                UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List,
            ));
        }
    }
);

impl Delegate {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(());
        // SAFETY: `NSObject`'s `init` is its designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}
