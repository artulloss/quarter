//! Desktop context provider: which app is in front, its window title, the
//! browser's active URL and whether the user is idle, asleep or locked.
//!
//! Opt-in and local: the app starts a [`ContextMonitor`] only when the user
//! turns Context Awareness on, and observations go nowhere but the app's
//! own event sink. No screenshots, screen recording, keystrokes, clipboard
//! or page contents are ever read.
//!
//! macOS:
//! * The front app comes from `NSWorkspace` activation notifications (event
//!   driven; no permission).
//! * A low-frequency poll (configurable) catches tab and window changes
//!   inside the same app.
//! * Window titles use the Accessibility API, only if the user has granted
//!   Quarter Accessibility access. Without it, titles are simply missing.
//! * Editors and terminals also say which file or folder the window shows,
//!   through the same API and permission.
//! * Browser URLs use AppleScript (`osascript`) for Safari and Chromium
//!   browsers, which asks for Automation permission once per browser. A
//!   refusal is remembered and not asked again until settings change.
//!   Firefox has no scripting interface; a browser extension could feed
//!   [`Observation::url`] later through the same sink.
//! * Idle time: `CGEventSourceSecondsSinceLastEventType` (no permission).
//! * Locked screen / switched-out session / sleep: notifications; nothing is
//!   observed meanwhile.

use std::sync::Arc;

/// What the monitor saw. Raw: the app normalizes and sanitizes it before
/// anything is stored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Observation {
    pub bundle_id: String,
    pub app_name: String,
    pub window_title: Option<String>,
    pub url: Option<String>,
    /// The file an editor's window shows, or a terminal's working directory
    /// (path or `file:` URL).
    pub document: Option<String>,
    /// The browser window is private / incognito (Chromium browsers).
    pub private: bool,
    /// Seconds since the last keyboard or mouse input.
    pub idle_secs: u64,
    /// The front app is Quarter itself.
    pub own_app: bool,
    /// The browser in front refused Automation access (so no URLs from it).
    pub browser_denied: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextEvent {
    Observed(Observation),
    /// Locked, asleep or the session was switched out.
    Away,
}

pub type ContextSink = Arc<dyn Fn(ContextEvent) + Send + Sync + 'static>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextConfig {
    /// Seconds between polls (app switches are reported at once).
    pub poll_secs: u64,
    pub window_titles: bool,
    pub browser_urls: bool,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self { poll_secs: 10, window_titles: true, browser_urls: true }
    }
}

/// What System Settings › Privacy & Security calls the page for Accessibility
/// access on macOS `(major, minor)`. The 27.3 name is as reported, for apps
/// that are not assistive technology.
pub fn access_page(version: (isize, isize)) -> &'static str {
    match version {
        (..27, _) => "Accessibility",
        (27, ..3) => "Device Control and Data Access",
        _ => "System & App Protection Override",
    }
}

/// Editors and terminals, whose window's document or working directory tells
/// the open project. Other apps' documents are never read.
pub fn shows_folder(bundle: &str) -> bool {
    const APPS: &[&str] = &[
        "com.apple.Terminal",
        "com.googlecode.iterm2",
        "dev.warp.Warp-Stable",
        "com.mitchellh.ghostty",
        "net.kovidgoyal.kitty",
        "org.alacritty",
        "com.microsoft.VSCode",
        "com.microsoft.VSCodeInsiders",
        "com.vscodium",
        "com.todesktop.230313mzl4w4u92", // Cursor
        "com.exafunction.windsurf",
        "dev.zed.Zed",
        "dev.zed.Zed-Preview",
        "com.apple.dt.Xcode",
        "com.google.android.studio",
    ];
    APPS.contains(&bundle)
        || bundle.starts_with("com.jetbrains.")
        || bundle.starts_with("com.sublimetext.")
}

/// Browsers whose active tab URL can be read, and the AppleScript for it.
/// The script prints the window mode (`normal` / `incognito`) and the URL on
/// two lines, or nothing without a window.
pub fn browser_script(bundle: &str) -> Option<String> {
    const CHROMIUM: &[&str] = &[
        "com.google.Chrome",
        "com.google.Chrome.beta",
        "com.google.Chrome.canary",
        "com.brave.Browser",
        "com.microsoft.edgemac",
        "com.vivaldi.Vivaldi",
        "org.chromium.Chromium",
        "company.thebrowser.Browser",
    ];
    const SAFARI: &[&str] = &["com.apple.Safari", "com.apple.SafariTechnologyPreview"];
    if CHROMIUM.contains(&bundle) {
        Some(format!(
            "tell application id \"{bundle}\"\n\
             if (count of windows) is 0 then return \"\"\n\
             set m to \"normal\"\n\
             try\n set m to (mode of front window) as text\n end try\n\
             return m & linefeed & (URL of active tab of front window)\n\
             end tell"
        ))
    } else if SAFARI.contains(&bundle) {
        Some(format!(
            "tell application id \"{bundle}\"\n\
             if (count of documents) is 0 then return \"\"\n\
             return \"normal\" & linefeed & (URL of front document)\n\
             end tell"
        ))
    } else {
        None
    }
}

/// Parses [`browser_script`] output into (url, private).
pub fn parse_browser_output(out: &str) -> Option<(String, bool)> {
    let mut lines = out.trim().lines();
    let mode = lines.next()?.trim();
    let url = lines.next()?.trim();
    (!url.is_empty() && url != "missing value").then(|| (url.to_string(), mode == "incognito"))
}

#[cfg(target_os = "macos")]
pub use crate::context_macos::{
    ContextMonitor, accessibility_trusted, installed_app_name, os_version, request_accessibility,
    supported,
};

#[cfg(not(target_os = "macos"))]
mod fallback {
    use super::{ContextConfig, ContextSink};

    /// No context provider on this platform yet; nothing is observed.
    pub struct ContextMonitor;

    impl ContextMonitor {
        pub fn start(_sink: ContextSink, _config: ContextConfig) -> Self {
            ContextMonitor
        }
        pub fn set_config(&self, _config: ContextConfig) {}
        pub fn poke(&self) {}
    }

    pub fn supported() -> bool {
        false
    }

    pub fn installed_app_name(_bundle_id: &str) -> Option<String> {
        None
    }

    pub fn accessibility_trusted() -> bool {
        false
    }

    pub fn request_accessibility() {}

    pub fn os_version() -> (isize, isize) {
        (0, 0)
    }
}

#[cfg(not(target_os = "macos"))]
pub use fallback::{
    ContextMonitor, accessibility_trusted, installed_app_name, os_version, request_accessibility,
    supported,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_access_page_is_named_as_this_macos_names_it() {
        for (version, name) in [
            ((15, 6), "Accessibility"),
            ((26, 4), "Accessibility"),
            ((27, 0), "Device Control and Data Access"),
            ((27, 2), "Device Control and Data Access"),
            ((27, 3), "System & App Protection Override"),
            ((28, 0), "System & App Protection Override"),
        ] {
            assert_eq!(access_page(version), name, "{version:?}");
        }
    }

    #[test]
    fn only_editors_and_terminals_show_a_folder() {
        for b in ["com.googlecode.iterm2", "dev.zed.Zed", "com.jetbrains.PhpStorm"] {
            assert!(shows_folder(b), "{b}");
        }
        for b in ["com.apple.Preview", "com.google.Chrome", "com.apple.iWork.Pages", ""] {
            assert!(!shows_folder(b), "{b}");
        }
    }

    #[test]
    fn browser_output_parses_mode_and_url() {
        assert_eq!(
            parse_browser_output("normal\nhttps://wsp.local/\n"),
            Some(("https://wsp.local/".into(), false))
        );
        assert_eq!(
            parse_browser_output("incognito\nhttps://x.test/"),
            Some(("https://x.test/".into(), true))
        );
        assert_eq!(parse_browser_output(""), None);
        assert_eq!(parse_browser_output("normal\nmissing value"), None);
    }

    #[test]
    fn scripts_only_for_supported_browsers() {
        assert!(browser_script("com.google.Chrome").unwrap().contains("active tab"));
        assert!(browser_script("com.apple.Safari").unwrap().contains("front document"));
        assert!(browser_script("org.mozilla.firefox").is_none());
        assert!(browser_script("com.apple.Terminal").is_none());
    }
}
