//! Integration for platforms without native menu bar glue yet (Linux, and the
//! web build behind the website's demo).
//!
//! The app keeps working; only OS-level features degrade:
//! * no menu bar / tray item: the app opens its own windows instead;
//! * no global shortcut: in-window shortcuts still work;
//! * no sleep/wake notifications: the timer simply keeps running;
//! * no open-at-login.

use crate::{EventSink, TrayStatus, parse_hotkey};

/// Why the global shortcut does nothing here, shown where macOS would show a
/// registration error.
const NO_GLOBAL_HOTKEY: &str = "global shortcuts are not available on this platform";

pub fn hide_from_dock() {}

pub fn show_in_dock() {}

/// Same surface as the macOS integration; every OS hook is a no-op.
pub struct Integration {
    pub hotkey_error: Option<String>,
}

impl Integration {
    pub fn install(_sink: EventSink, hotkey: &str) -> Result<Self, String> {
        // The web demo's page provides the shortcut (website/src/index.html).
        let missing = !hotkey.is_empty() && !cfg!(target_family = "wasm");
        let hotkey_error = missing.then(|| NO_GLOBAL_HOTKEY.to_string());
        Ok(Self { hotkey_error })
    }

    /// Validates `key` like macOS does, so stored settings stay portable.
    pub fn set_palette_hotkey(&mut self, key: &str) -> Result<(), String> {
        if !key.is_empty() {
            parse_hotkey(key)?;
        }
        self.hotkey_error = None;
        Ok(())
    }

    pub fn set_tracking(&mut self, _status: &TrayStatus) {}
    pub fn set_busy(&mut self, _busy: bool) {}
    pub fn set_sleeping(&mut self, _sleeping: bool) {}
    pub fn refresh_animation(&mut self) {}
    pub fn set_update_item(&mut self, _text: &str, _enabled: bool) {}
}

pub mod login_item {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum LoginItemStatus {
        Enabled,
        Disabled,
        RequiresApproval,
    }

    pub fn status() -> LoginItemStatus {
        LoginItemStatus::Disabled
    }

    pub fn set_enabled(_enabled: bool) -> Result<(), String> {
        Err("Open at login is not available on this platform".into())
    }

    pub fn open_system_settings() {}
}
