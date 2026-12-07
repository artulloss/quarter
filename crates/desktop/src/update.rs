//! Self-update orchestration: when to check, what the menu and Settings show,
//! and restarting into a downloaded version. The mechanics (GitHub, download,
//! signature check, bundle swap) are in `quarter_updater`.
//!
//! Flow: a check runs 1 min after launch, then every 6 h (if "Updates" is on
//! in Settings), or when "Check for Updates…" is chosen. A newer release is
//! downloaded and verified in the background; the menu item then reads
//! "Restart to Update to X". Choosing it swaps the bundle, schedules a
//! relaunch and quits. Quitting normally with an update ready installs it,
//! without relaunching. A running timer survives either, like any restart.

use std::path::PathBuf;
use std::time::Duration;

use gpui::{App, Context, Task};
use quarter_updater::{self as updater, Release, Version};

use crate::model::AppModel;
use crate::sync::off_thread;

/// `owner/name` of the GitHub repository releases come from; set at build
/// time by `scripts/bundle.sh`. Unset = this build never checks.
const REPO: Option<&str> = option_env!("QUARTER_UPDATE_REPO");
const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);

pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("crate version is X.Y.Z")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateState {
    /// This build cannot update itself (why).
    Unavailable(String),
    Idle,
    Checking,
    UpToDate,
    Downloading(Version),
    Ready {
        version: Version,
        staged: PathBuf,
    },
    Failed(String),
}

impl UpdateState {
    /// One line for Settings.
    pub fn describe(&self, cx: &App) -> String {
        let current = current_version();
        match self {
            UpdateState::Unavailable(why) => format!("Version {current} · updates off: {why}"),
            UpdateState::Idle => {
                match crate::keymap::label("settings.check_updates", cx).as_str() {
                    "" => format!("Version {current}"),
                    k => format!("Version {current} · {k} checks now"),
                }
            }
            UpdateState::Checking => format!("Version {current} · checking…"),
            UpdateState::UpToDate => format!("Version {current} · up to date"),
            UpdateState::Downloading(v) => format!("Downloading {v}…"),
            UpdateState::Ready { version, .. } => {
                format!("{version} is ready. Restart to Update in the menu bar")
            }
            UpdateState::Failed(e) => format!("Update failed: {e}"),
        }
    }

    fn menu(&self) -> (String, bool) {
        match self {
            UpdateState::Unavailable(_) => ("Check for Updates…".into(), false),
            UpdateState::Idle | UpdateState::UpToDate | UpdateState::Failed(_) => {
                ("Check for Updates…".into(), true)
            }
            UpdateState::Checking => ("Checking for Updates…".into(), false),
            UpdateState::Downloading(v) => (format!("Downloading {v}…"), false),
            UpdateState::Ready { version, .. } => (format!("Restart to Update to {version}"), true),
        }
    }
}

pub struct Updater {
    pub state: UpdateState,
    bundle: Option<PathBuf>,
    repo: Option<&'static str>,
    /// Cached designated requirement of the running bundle.
    requirement: Option<String>,
    timer: Option<Task<()>>,
}

impl Updater {
    pub fn new() -> Self {
        let bundle = updater::running_bundle();
        let repo = REPO.filter(|r| !r.trim().is_empty());
        let state = if std::env::var_os("QUARTER_AUTOPILOT").is_some() {
            UpdateState::Unavailable("scripted run".into())
        } else if bundle.is_none() {
            UpdateState::Unavailable("not running from Quarter.app".into())
        } else if repo.is_none() {
            UpdateState::Unavailable("no release source in this build".into())
        } else {
            UpdateState::Idle
        };
        Self { state, bundle, repo, requirement: None, timer: None }
    }

    fn busy(&self) -> bool {
        matches!(self.state, UpdateState::Checking | UpdateState::Downloading(_))
    }
}

fn updates_dir() -> PathBuf {
    quarter_platform::data_dir().join("updates")
}

impl AppModel {
    /// The update menu item's text and whether it can be chosen.
    pub(crate) fn update_menu_item(&self) -> (String, bool) {
        self.updater.state.menu()
    }

    pub(crate) fn refresh_update_menu(&mut self) {
        let (text, enabled) = self.update_menu_item();
        self.integration.set_update_item(&text, enabled);
    }

    fn set_update_state(&mut self, state: UpdateState, cx: &mut Context<Self>) {
        self.updater.state = state;
        self.refresh_update_menu();
        cx.notify();
    }

    /// (Re)arms the periodic check according to Settings.
    pub(crate) fn schedule_update_checks(&mut self, first: bool, cx: &mut Context<Self>) {
        self.updater.timer = None;
        if !self.settings.auto_update || matches!(self.updater.state, UpdateState::Unavailable(_)) {
            return;
        }
        let delay = if first { FIRST_CHECK } else { CHECK_EVERY };
        self.updater.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                this.check_for_updates(cx);
                this.schedule_update_checks(false, cx);
            });
        }));
    }

    /// The menu item: restart into a ready update, or check now.
    pub fn update_menu_chosen(&mut self, cx: &mut Context<Self>) {
        if matches!(self.updater.state, UpdateState::Ready { .. }) {
            self.restart_to_update(cx);
        } else {
            self.check_for_updates(cx);
        }
    }

    pub fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        let state = &self.updater.state;
        if self.updater.busy()
            || matches!(state, UpdateState::Unavailable(_) | UpdateState::Ready { .. })
        {
            return;
        }
        let (Some(bundle), Some(repo)) = (self.updater.bundle.clone(), self.updater.repo) else {
            return;
        };
        let cached = self.updater.requirement.clone();
        self.set_update_state(UpdateState::Checking, cx);
        cx.spawn(async move |this, cx| {
            // Err(Ok(why)): this build cannot update at all; Err(Err(e)): this check failed.
            let result = off_thread(move || -> Result<_, Result<String, String>> {
                let req = match cached {
                    Some(r) => r,
                    None => updater::update_requirement(&bundle).map_err(Ok)?,
                };
                let release = updater::latest_release(repo, std::env::consts::ARCH).map_err(Err)?;
                Ok((req, release))
            })
            .await
            .unwrap_or_else(|| Err(Err("could not start a thread".into())));
            let _ = this.update(cx, |this, cx| match result {
                Ok((req, release)) => {
                    this.updater.requirement = Some(req.clone());
                    match release {
                        Some(r) if r.version > current_version() => {
                            this.download_update(r, req, cx)
                        }
                        _ => this.set_update_state(UpdateState::UpToDate, cx),
                    }
                }
                Err(Ok(why)) => {
                    this.updater.timer = None;
                    this.set_update_state(UpdateState::Unavailable(why), cx);
                }
                Err(Err(e)) => this.set_update_state(UpdateState::Failed(e), cx),
            });
        })
        .detach();
    }

    fn download_update(&mut self, release: Release, requirement: String, cx: &mut Context<Self>) {
        let version = release.version;
        self.set_update_state(UpdateState::Downloading(version), cx);
        cx.spawn(async move |this, cx| {
            let result = off_thread(move || {
                let dir = updates_dir();
                let zip = dir.join(&release.asset_name);
                updater::download(&release.asset_url, &zip)?;
                let staged = updater::stage(&zip, &dir.join("staged"), version, &requirement);
                let _ = std::fs::remove_file(&zip);
                staged
            })
            .await
            .unwrap_or_else(|| Err("could not start a thread".into()));
            let _ = this.update(cx, |this, cx| {
                let state = match result {
                    Ok(staged) => UpdateState::Ready { version, staged },
                    Err(e) => UpdateState::Failed(e),
                };
                this.set_update_state(state, cx);
            });
        })
        .detach();
    }

    fn restart_to_update(&mut self, cx: &mut Context<Self>) {
        let UpdateState::Ready { staged, .. } = self.updater.state.clone() else {
            return;
        };
        let Some(bundle) = self.updater.bundle.clone() else {
            return;
        };
        match updater::install(&staged, &bundle)
            .and_then(|()| updater::relaunch_after_exit(&bundle))
        {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(updates_dir());
                cx.quit();
            }
            Err(e) => self.set_update_state(UpdateState::Failed(e), cx),
        }
    }

    /// Called on Quit: installs a ready update so the next launch runs it.
    pub(crate) fn install_pending_update(&mut self) {
        if let (UpdateState::Ready { staged, .. }, Some(bundle)) =
            (&self.updater.state, &self.updater.bundle)
        {
            match updater::install(staged, bundle) {
                Ok(()) => {
                    let _ = std::fs::remove_dir_all(updates_dir());
                }
                Err(e) => eprintln!("quarter: could not install update: {e}"),
            }
        }
    }
}
