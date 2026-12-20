//! The "not tracking" reminder as a native notification with buttons.
//!
//! macOS: the UserNotifications framework. It aborts a process that does not
//! run from an `.app` bundle, so everything here does nothing unless
//! [`supported`]. A process has one notification delegate and it is the one
//! [`install`] sets; gpui's own `show_system_notification` would replace it
//! and must not be used next to this module.
//!
//! Text passed to [`show`] appears on screen and in Notification Center, so
//! it holds task and project names only, never URLs or window titles.

use std::sync::Arc;

/// Whether the user lets Quarter show notifications.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Permission {
    /// Not running from an app bundle, or no support on this platform.
    #[default]
    Unavailable,
    NotAsked,
    Denied,
    Allowed,
}

/// What the user did with a reminder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Start,
    PickProject,
    ChooseTask,
    /// Unpin or forget what led to the suggestion.
    Association,
    Dismiss,
}

pub(crate) const START: &str = "start";
pub(crate) const PROJECT: &str = "project";
pub(crate) const CHOOSE: &str = "choose";
pub(crate) const ASSOCIATION: &str = "association";
pub(crate) const DISMISS: &str = "dismiss";

/// The choice an action identifier stands for. Clicking the notification
/// itself opens the picker; anything unknown does nothing.
pub fn choice_for(action: &str) -> Choice {
    match action {
        START => Choice::Start,
        PROJECT => Choice::PickProject,
        CHOOSE | "com.apple.UNNotificationDefaultActionIdentifier" => Choice::ChooseTask,
        ASSOCIATION => Choice::Association,
        _ => Choice::Dismiss,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reminder {
    /// Comes back with the user's choice; unique across runs.
    pub id: String,
    pub title: String,
    pub body: String,
    /// Label of the start button; `None` leaves the button out.
    pub start: Option<String>,
    /// Label of the button for the project's tasks.
    pub project: String,
    /// Label of the button that unpins or forgets the association behind the suggestion.
    pub association: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotifyEvent {
    Permission(Permission),
    Chosen { id: String, choice: Choice },
}

/// Called on any thread.
pub type NotifySink = Arc<dyn Fn(NotifyEvent) + Send + Sync + 'static>;

#[cfg(target_os = "macos")]
pub use crate::notify_macos::{
    check_permission, install, open_system_settings, request_permission, show, supported, withdraw,
};

#[cfg(not(target_os = "macos"))]
mod fallback {
    use super::{NotifySink, Reminder};

    pub fn supported() -> bool {
        false
    }
    pub fn install(_sink: NotifySink) {}
    pub fn check_permission() {}
    pub fn request_permission() {}
    pub fn show(_reminder: &Reminder) {}
    pub fn withdraw(_id: &str) {}
    pub fn open_system_settings() {}
}

#[cfg(not(target_os = "macos"))]
pub use fallback::{
    check_permission, install, open_system_settings, request_permission, show, supported, withdraw,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_map_to_choices() {
        for (action, choice) in [
            ("start", Choice::Start),
            ("project", Choice::PickProject),
            ("choose", Choice::ChooseTask),
            ("association", Choice::Association),
            ("dismiss", Choice::Dismiss),
            ("com.apple.UNNotificationDefaultActionIdentifier", Choice::ChooseTask),
            ("com.apple.UNNotificationDismissActionIdentifier", Choice::Dismiss),
            ("something else", Choice::Dismiss),
        ] {
            assert_eq!(choice_for(action), choice, "{action}");
        }
    }

    #[test]
    fn unbundled_process_is_unsupported() {
        // Any call that reached UserNotifications would abort this process.
        assert!(!supported());
        install(Arc::new(|e| panic!("unexpected {e:?}")));
        check_permission();
        request_permission();
        show(&Reminder {
            id: "r".into(),
            title: "t".into(),
            body: "b".into(),
            start: None,
            project: "p".into(),
            association: "a".into(),
        });
        withdraw("r");
    }
}
