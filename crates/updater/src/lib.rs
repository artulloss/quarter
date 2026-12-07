//! Self-update from GitHub Releases (macOS).
//!
//! A release is tagged `vX.Y.Z` and carries one zip per architecture,
//! `Quarter-X.Y.Z-<arch>.zip`, containing a Developer ID–signed, notarized
//! `Quarter.app` (built by `scripts/release.sh`).
//!
//! Trust: the downloaded app must satisfy the *running* app's designated
//! code-signing requirement (same bundle id, same Apple Team ID), checked with
//! `codesign --verify -R`. A build without a Developer ID signature (`cargo
//! run`, ad-hoc `scripts/bundle.sh`) has no such requirement and never
//! updates itself. GitHub is only the transport.
//!
//! Every function here blocks (network, `ditto`, `codesign`); callers run
//! them off the main thread.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Largest download accepted (the app zip is a few MB).
const MAX_DOWNLOAD: u64 = 200 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    /// Parses `1.2.3` or `v1.2.3`. Pre-release suffixes are not supported
    /// (GitHub's "latest release" never returns pre-releases anyway).
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let mut parts = s.split('.').map(|p| p.parse::<u64>().ok());
        let v = Version { major: parts.next()??, minor: parts.next()??, patch: parts.next()?? };
        parts.next().is_none().then_some(v)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub asset_name: String,
    pub asset_url: String,
}

/// Name of the zip for `arch` (`std::env::consts::ARCH`: `aarch64`, `x86_64`).
pub fn asset_name(version: Version, arch: &str) -> String {
    format!("Quarter-{version}-{arch}.zip")
}

/// Reads a `GET /repos/{repo}/releases/latest` response.
pub fn parse_latest(json: &str, arch: &str) -> Result<Release, String> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("unreadable release info: {e}"))?;
    let tag = v["tag_name"].as_str().ok_or("release has no tag")?;
    let version =
        Version::parse(tag).ok_or_else(|| format!("release tag “{tag}” is not vX.Y.Z"))?;
    let want = asset_name(version, arch);
    let url = v["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["name"].as_str() == Some(want.as_str()))
        .and_then(|a| a["browser_download_url"].as_str())
        .ok_or_else(|| format!("release {tag} has no {want}"))?;
    Ok(Release { version, asset_name: want, asset_url: url.to_string() })
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .user_agent(concat!("Quarter/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// The latest published release of `repo` (`owner/name`). `Ok(None)` when the
/// repository has no releases yet.
pub fn latest_release(repo: &str, arch: &str) -> Result<Option<Release>, String> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let mut resp = agent(Duration::from_secs(30))
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(|e| format!("could not reach GitHub: {e}"))?;
    let status = resp.status().as_u16();
    let body = resp.body_mut().read_to_string().unwrap_or_default();
    match status {
        200 => parse_latest(&body, arch).map(Some),
        404 => Ok(None),
        403 | 429 => Err("GitHub rate limit reached; will try again later".into()),
        _ => Err(format!("GitHub answered HTTP {status}")),
    }
}

/// Downloads `url` to `dest` (via `dest.part`, renamed when complete).
pub fn download(url: &str, dest: &Path) -> Result<(), String> {
    let mut resp = agent(Duration::from_secs(600))
        .get(url)
        .call()
        .map_err(|e| format!("download failed: {e}"))?;
    let status = resp.status().as_u16();
    if status != 200 {
        return Err(format!("download failed: HTTP {status}"));
    }
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let part = dest.with_extension("part");
    let mut file = std::fs::File::create(&part).map_err(|e| format!("{}: {e}", part.display()))?;
    let mut reader = resp.body_mut().with_config().limit(MAX_DOWNLOAD).reader();
    std::io::copy(&mut reader, &mut file).map_err(|e| format!("download failed: {e}"))?;
    file.sync_all().map_err(|e| format!("download failed: {e}"))?;
    drop(file);
    std::fs::rename(&part, dest).map_err(|e| format!("{}: {e}", dest.display()))
}

/// The `.app` bundle containing `exe` (`…/X.app/Contents/MacOS/x`), if any.
pub fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    let ok = macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && app.extension()? == "app";
    ok.then(|| app.to_path_buf())
}

/// The bundle this process runs from, if it runs from one.
pub fn running_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    bundle_of(&exe)
}

fn run(cmd: &mut Command) -> Result<String, String> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let out =
        cmd.stdin(Stdio::null()).output().map_err(|e| format!("could not run {name}: {e}"))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    if out.status.success() { Ok(text) } else { Err(format!("{name} failed: {}", text.trim())) }
}

/// Extracts the requirement from `codesign -d -r-` output.
pub fn parse_designated_requirement(output: &str) -> Option<String> {
    output
        .lines()
        .find_map(|l| l.trim().strip_prefix("designated => "))
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
}

/// True for a requirement that pins an Apple-issued certificate to a team
/// (Developer ID), as opposed to an ad-hoc `cdhash` one.
pub fn is_team_signed(requirement: &str) -> bool {
    requirement.contains("anchor apple generic") && requirement.contains("subject.OU")
}

/// The designated requirement of `app`, but only if it is team-signed;
/// otherwise why this build cannot update itself.
pub fn update_requirement(app: &Path) -> Result<String, String> {
    let out = run(Command::new("/usr/bin/codesign").arg("-d").arg("-r-").arg(app))
        .map_err(|_| "this build is not code-signed".to_string())?;
    let req = parse_designated_requirement(&out)
        .ok_or_else(|| "this build has no code-signing requirement".to_string())?;
    if is_team_signed(&req) {
        Ok(req)
    } else {
        Err("this build is not signed with a Developer ID".into())
    }
}

fn bundle_version(app: &Path) -> Result<Option<Version>, String> {
    let plist = app.join("Contents/Info.plist");
    let out = run(Command::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleShortVersionString", "raw", "-o", "-"])
        .arg(&plist))?;
    Ok(Version::parse(out.trim()))
}

/// Unpacks `zip` into a fresh `dir` and checks the app inside: it must be
/// `expected`'s version and satisfy `requirement`. Returns the staged app.
pub fn stage(
    zip: &Path,
    dir: &Path,
    expected: Version,
    requirement: &str,
) -> Result<PathBuf, String> {
    if dir.exists() {
        std::fs::remove_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    run(Command::new("/usr/bin/ditto").args(["-x", "-k"]).arg(zip).arg(dir))?;
    let apps: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "app"))
        .collect();
    let [app] = apps.as_slice() else {
        return Err("the update does not contain exactly one app".into());
    };
    match bundle_version(app)? {
        Some(v) if v == expected => {}
        other => {
            let found = other.map_or("unknown".into(), |v| v.to_string());
            return Err(format!("the update is version {found}, expected {expected}"));
        }
    }
    run(Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(format!("-R={requirement}"))
        .arg(app))
    .map_err(|e| format!("the update's signature does not match this app: {e}"))?;
    Ok(app.clone())
}

/// Replaces the bundle at `target` with `staged`. The running process keeps
/// working from the files it already has open; the old bundle is restored if
/// the swap fails half-way.
pub fn install(staged: &Path, target: &Path) -> Result<(), String> {
    let parent = target.parent().ok_or("app has no parent folder")?;
    let name = target.file_name().ok_or("app has no name")?.to_string_lossy().into_owned();
    let incoming = parent.join(format!(".{name}.update"));
    let outgoing = parent.join(format!(".{name}.previous"));
    for p in [&incoming, &outgoing] {
        if p.exists() {
            let _ = std::fs::remove_dir_all(p);
        }
    }
    // Copy next to the target first so the swap is a same-volume rename.
    run(Command::new("/usr/bin/ditto").arg(staged).arg(&incoming)).map_err(|e| {
        let _ = std::fs::remove_dir_all(&incoming);
        if e.contains("Permission denied") {
            format!(
                "Quarter can't replace itself in {}. Move it to Applications",
                parent.display()
            )
        } else {
            e
        }
    })?;
    if let Err(e) = std::fs::rename(target, &outgoing) {
        let _ = std::fs::remove_dir_all(&incoming);
        return Err(format!("could not move the old version aside: {e}"));
    }
    if let Err(e) = std::fs::rename(&incoming, target) {
        let _ = std::fs::rename(&outgoing, target);
        let _ = std::fs::remove_dir_all(&incoming);
        return Err(format!("could not move the new version into place: {e}"));
    }
    let _ = std::fs::remove_dir_all(&outgoing);
    Ok(())
}

/// Starts a detached shell that waits (up to 30 s) for this process to exit,
/// then opens `app`. The single-instance lock means the new process must not
/// start before this one is gone.
pub fn relaunch_after_exit(app: &Path) -> Result<(), String> {
    const SCRIPT: &str = r#"i=0
while /bin/kill -0 "$1" 2>/dev/null && [ "$i" -lt 150 ]; do /bin/sleep 0.2; i=$((i+1)); done
exec /usr/bin/open "$2""#;
    Command::new("/bin/sh")
        .args(["-c", SCRIPT, "quarter-relaunch"])
        .arg(std::process::id().to_string())
        .arg(app)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("could not schedule the relaunch: {e}"))
}

#[cfg(test)]
mod tests;
