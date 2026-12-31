//! Raw observation → [`Context`].
//!
//! Sanitizing happens here, before anything can be stored:
//!
//! * URLs keep only the host (and the port, for local development hosts)
//!   plus at most one or two *safe* path segments. Credentials, queries and
//!   fragments are dropped; segments that look like ids, tokens, emails or
//!   file names are dropped too.
//! * Generic sites and apps (search, Q&A, chat, mail, the provider's own
//!   web app, browsers, terminals, …) produce no identifiers of their own,
//!   so they can never establish an association by themselves. Code hosts
//!   are generic too, but a repository path on them is specific.
//! * A task's own page at the provider gives only that task, not its site.
//! * Paths give one folder name: the open project's, or for a folder named
//!   like `public` or `src` the project it is part of. The rest is dropped.
//! * Window titles are only used for apps with nothing better, are
//!   shortened, and long digit runs are masked.
//! * Private browser windows yield nothing but the app.

use super::{Context, ContextKey, ContextKind, RawObservation};

/// Apps, hosts and workspaces the user excluded. Matching is
/// case-insensitive; a host also excludes its subdomains.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Exclusions {
    pub apps: Vec<String>,
    pub hosts: Vec<String>,
    pub workspaces: Vec<String>,
}

impl Exclusions {
    pub fn is_empty(&self) -> bool {
        self.apps.is_empty() && self.hosts.is_empty() && self.workspaces.is_empty()
    }

    fn app(&self, bundle: &str, name: &str) -> bool {
        self.apps.iter().any(|a| a.eq_ignore_ascii_case(bundle) || a.eq_ignore_ascii_case(name))
    }

    fn host(&self, host: &str) -> bool {
        let host = host.split(':').next().unwrap_or(host);
        self.hosts.iter().any(|h| host_matches(host, &h.to_ascii_lowercase()))
    }

    fn workspace(&self, ws: &str) -> bool {
        self.workspaces.iter().any(|w| w.eq_ignore_ascii_case(ws))
    }
}

/// Browsers whose URL a provider may read; they never get an app key.
pub const BROWSERS: &[&str] = &[
    "com.apple.Safari",
    "com.apple.SafariTechnologyPreview",
    "com.google.Chrome",
    "com.google.Chrome.beta",
    "com.google.Chrome.canary",
    "com.brave.Browser",
    "com.microsoft.edgemac",
    "com.vivaldi.Vivaldi",
    "com.operasoftware.Opera",
    "company.thebrowser.Browser",
    "company.thebrowser.dia",
    "org.chromium.Chromium",
    "org.mozilla.firefox",
    "org.mozilla.firefoxdeveloperedition",
    "app.zen-browser.zen",
];

/// Apps too general to say anything about a project by themselves.
const GENERIC_APPS: &[&str] = &[
    "com.apple.finder",
    "com.apple.mail",
    "com.apple.MobileSMS",
    "com.apple.iCal",
    "com.apple.Notes",
    "com.apple.reminders",
    "com.apple.systempreferences",
    "com.apple.Preview",
    "com.apple.ActivityMonitor",
    "com.apple.Spotlight",
    "com.apple.loginwindow",
    "com.apple.dock",
    "com.apple.controlcenter",
    "com.tinyspeck.slackmacgap",
    "com.microsoft.teams2",
    "com.microsoft.Outlook",
    "us.zoom.xos",
    "com.hnc.Discord",
    "com.openai.chat",
    "com.anthropic.claudefordesktop",
    "com.spotify.client",
    "com.apple.Music",
    "com.1password.1password",
    "com.raycast.macos",
    "com.apple.Terminal",
    "com.googlecode.iterm2",
    "dev.warp.Warp-Stable",
    "com.mitchellh.ghostty",
    "net.kovidgoyal.kitty",
    "org.alacritty",
];

/// Sites too general to identify a project (suffix match: subdomains too).
const GENERIC_HOSTS: &[&str] = &[
    "google.com",
    "google.co.uk",
    "bing.com",
    "duckduckgo.com",
    "kagi.com",
    "stackoverflow.com",
    "stackexchange.com",
    "superuser.com",
    "serverfault.com",
    "askubuntu.com",
    "slack.com",
    "chatgpt.com",
    "openai.com",
    "claude.ai",
    "anthropic.com",
    "perplexity.ai",
    "gemini.google.com",
    "youtube.com",
    "wikipedia.org",
    "developer.mozilla.org",
    "reddit.com",
    "twitter.com",
    "x.com",
    "facebook.com",
    "linkedin.com",
    "instagram.com",
    "news.ycombinator.com",
    "medium.com",
    "teamwork.com",
    "eu.teamwork.com",
    "office.com",
    "live.com",
    "outlook.com",
    "icloud.com",
    "zoom.us",
    "notion.so",
    "figma.com",
    "docs.rs",
    "crates.io",
    "npmjs.com",
    "w3schools.com",
    "quarter.artulloss.dev",
];

/// Code hosts: generic hosts on which `owner/repo` is specific.
const CODE_HOSTS: &[&str] = &["github.com", "gitlab.com", "bitbucket.org", "codeberg.org"];

/// First path segments on code hosts that are not owners.
const CODE_HOST_RESERVED: &[&str] = &[
    "settings",
    "notifications",
    "orgs",
    "organizations",
    "explore",
    "marketplace",
    "pulls",
    "issues",
    "search",
    "login",
    "logout",
    "new",
    "features",
    "sponsors",
    "topics",
    "trending",
    "dashboard",
    "users",
    "projects",
    "api",
    "apps",
    "codespaces",
    "copilot",
];

/// Path segments too common to say anything beyond the host.
const BORING_SEGMENTS: &[&str] = &[
    "index.php",
    "index.html",
    "login",
    "logout",
    "signin",
    "sign-in",
    "auth",
    "oauth",
    "account",
    "accounts",
    "user",
    "users",
    "profile",
    "settings",
    "search",
    "home",
    "app",
    "dashboard",
    "admin",
    "en",
    "en-us",
    "wp-login.php",
];

/// Local-development host suffixes; their port is kept, since different
/// ports are usually different projects.
const LOCAL_SUFFIXES: &[&str] =
    &[".local", ".test", ".localhost", ".lndo.site", ".ddev.site", ".internal", ".wip"];

/// Longest window-title key kept.
const MAX_TITLE: usize = 80;

/// Whether `host` is `pattern` or a subdomain of it.
pub fn host_matches(host: &str, pattern: &str) -> bool {
    host == pattern || host.strip_suffix(pattern).is_some_and(|rest| rest.ends_with('.'))
}

fn is_generic_host(host: &str) -> bool {
    let host = host.split(':').next().unwrap_or(host);
    GENERIC_HOSTS.iter().any(|g| host_matches(host, g))
        || host.starts_with("mail.")
        || host.starts_with("accounts.")
        || host.starts_with("login.")
}

pub fn is_browser(bundle: &str) -> bool {
    BROWSERS.iter().any(|b| b.eq_ignore_ascii_case(bundle))
}

fn is_generic_app(bundle: &str) -> bool {
    GENERIC_APPS.iter().any(|b| b.eq_ignore_ascii_case(bundle)) || is_browser(bundle)
}

/// A local development host (keeps its port).
pub fn is_local_host(host: &str) -> bool {
    let name = host.split(':').next().unwrap_or(host);
    name == "localhost"
        || name == "0.0.0.0"
        || name == "[::1]"
        || name.starts_with("127.")
        || name.starts_with("10.")
        || name.starts_with("192.168.")
        || LOCAL_SUFFIXES.iter().any(|s| name.ends_with(s))
        || (name.starts_with("172.")
            && name
                .split('.')
                .nth(1)
                .and_then(|o| o.parse::<u8>().ok())
                .is_some_and(|o| (16..=31).contains(&o)))
}

/// A parsed, sanitized web address: lowercase host (port only for local
/// hosts, no `www.`) and decoded-free path segments. Query, fragment and
/// credentials are gone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanUrl {
    pub host: String,
    pub segments: Vec<String>,
}

/// Parses an http(s) URL without keeping anything sensitive. Other schemes
/// (file:, chrome:, about:, data:) give `None`.
pub fn clean_url(url: &str) -> Option<CleanUrl> {
    let url = url.trim();
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    // Fragment and query first: either may contain '/' or '@'.
    let rest = rest.split('#').next().unwrap_or("");
    let rest = rest.split('?').next().unwrap_or("");
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    // Credentials: everything before the last '@'.
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let authority = authority.to_ascii_lowercase();
    let (name, port) = match authority.rsplit_once(':') {
        Some((n, p)) if !n.ends_with(']') || authority.starts_with('[') => {
            if p.chars().all(|c| c.is_ascii_digit()) {
                (n.to_string(), Some(p))
            } else {
                (authority.clone(), None)
            }
        }
        _ => (authority.clone(), None),
    };
    let name = name.strip_prefix("www.").unwrap_or(&name).trim_end_matches('.').to_string();
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '[' | ']' | ':' | '_'))
    {
        return None;
    }
    let host = match port {
        Some(p) if is_local_host(&name) && p != "80" && p != "443" => format!("{name}:{p}"),
        _ => name,
    };
    let segments =
        path.split('/').filter(|s| !s.is_empty()).map(|s| s.to_ascii_lowercase()).collect();
    Some(CleanUrl { host, segments })
}

/// A path segment that is safe to keep and says something: short, plain
/// words, not an id, token, email, number or file.
fn safe_segment(seg: &str) -> bool {
    let len = seg.chars().count();
    if !(2..=40).contains(&len) {
        return false;
    }
    if !seg.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        return false; // percent-encoding, '@', '~', '+', '=', …
    }
    if seg.contains('.') && !seg.ends_with(".php") {
        return false; // file names, versions
    }
    let digits = seg.chars().filter(char::is_ascii_digit).count();
    let letters = seg.chars().filter(char::is_ascii_alphabetic).count();
    if letters < 2 || digits * 3 > len || digits >= 5 {
        return false; // ids, dates, hashes
    }
    // Long unbroken hex/base64-ish runs (tokens, hashes).
    let longest_run = seg.split(['-', '_']).map(str::len).max().unwrap_or(0);
    if longest_run > 24 {
        return false;
    }
    let hexlike = seg.len() >= 12 && seg.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    !hexlike
}

fn url_keys(url: &CleanUrl, keys: &mut Vec<ContextKey>) {
    let host = &url.host;
    let bare = host.split(':').next().unwrap_or(host);
    if CODE_HOSTS.iter().any(|h| host_matches(bare, h)) {
        if let [owner, repo, ..] = url.segments.as_slice()
            && !CODE_HOST_RESERVED.contains(&owner.as_str())
            && safe_segment(owner)
            && safe_segment(repo.trim_end_matches(".git"))
        {
            let repo = repo.trim_end_matches(".git");
            keys.push(ContextKey::new(ContextKind::Path, format!("{bare}/{owner}/{repo}")));
            keys.push(ContextKey::new(ContextKind::Repository, format!("{owner}/{repo}")));
            keys.push(ContextKey::new(ContextKind::Workspace, repo));
        }
        return;
    }
    if is_generic_host(host) {
        return;
    }
    if let Some(first) = url.segments.first()
        && safe_segment(first)
        && !BORING_SEGMENTS.contains(&first.as_str())
    {
        keys.push(ContextKey::new(ContextKind::Path, format!("{host}/{first}")));
    }
    keys.push(ContextKey::new(ContextKind::Host, host.clone()));
}

/// Editors whose title reads `file — folder — App` (VS Code and its forks).
const VSCODE_LIKE: &[&str] = &[
    "com.microsoft.VSCode",
    "com.microsoft.VSCodeInsiders",
    "com.vscodium",
    "com.todesktop.230313mzl4w4u92", // Cursor
    "com.exafunction.windsurf",
];

/// Editors whose title starts with the project: `project — file`.
const PROJECT_FIRST: &[&str] = &["dev.zed.Zed", "dev.zed.Zed-Preview", "com.apple.dt.Xcode"];

const TERMINALS: &[&str] = &[
    "com.apple.Terminal",
    "com.googlecode.iterm2",
    "dev.warp.Warp-Stable",
    "com.mitchellh.ghostty",
    "net.kovidgoyal.kitty",
    "org.alacritty",
];

/// Apps whose document or working directory says which project is open, apart
/// from the families in [`is_editor`].
pub const FOLDER_APPS: [&[&str]; 3] = [TERMINALS, VSCODE_LIKE, PROJECT_FIRST];

fn is_editor(bundle: &str) -> bool {
    VSCODE_LIKE.contains(&bundle)
        || PROJECT_FIRST.contains(&bundle)
        || bundle == "com.google.android.studio"
        || bundle.starts_with("com.jetbrains.")
        || bundle.starts_with("com.sublimetext.")
}

/// Whether [`RawObservation::document`] is used for this app.
pub fn shows_folder(bundle: &str) -> bool {
    TERMINALS.contains(&bundle) || is_editor(bundle)
}

/// Folders every other project has too.
const CONTAINERS: &[&str] =
    &["public", "html", "htdocs", "www", "app", "src", "wp-content", "themes", "theme"];

fn is_container(folder: &str) -> bool {
    CONTAINERS.iter().any(|c| c.eq_ignore_ascii_case(folder))
}

/// The folders of a path or `file:` URL, percent-decoded.
fn path_folders(path: &str) -> Vec<String> {
    let path = match path.strip_prefix("file://") {
        Some(url) => decode_percent(&url[url.find('/').unwrap_or(url.len())..]),
        None => path.to_string(),
    };
    path.split('/').filter(|p| !p.is_empty()).map(str::to_string).collect()
}

fn decode_percent(s: &str) -> String {
    let bytes = s.as_bytes();
    let hex = |i: usize| bytes.get(i).and_then(|b| (*b as char).to_digit(16));
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match (bytes[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                i += 3;
            }
            (b, ..) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Names for the folder that is open, from the one shown to the one that says
/// most: `name` (from the window title), then, for a container, the folders
/// it is in up to the first meaningful one. `document` is the file shown, or
/// the folder itself if `is_cwd`.
fn folder_names(name: Option<&str>, document: Option<&str>, is_cwd: bool) -> Vec<String> {
    let mut names: Vec<String> = name.and_then(plausible_workspace).into_iter().collect();
    if names.first().is_some_and(|n| !is_container(n)) {
        return names;
    }
    let folders = document.map(path_folders).unwrap_or_default();
    // Disks and home folders belong to no project.
    let roots = ["Users", "Volumes", "home"];
    let first = if folders.first().is_some_and(|f| roots.contains(&f.as_str())) { 2 } else { 0 };
    // Around the folder at `shown`, the nearest one that says something.
    let around = |shown: usize| {
        let at = (first..=shown).rev().find(|&i| !is_container(&folders[i]))?;
        Some(at..=shown)
    };
    let found = match names.first() {
        // The outermost: a project's parts (plugins, packages) may have
        // folders of the same name.
        Some(n) => {
            (first..folders.len()).filter(|&i| folders[i].eq_ignore_ascii_case(n)).find_map(around)
        }
        None if is_cwd && folders.len() > first => around(folders.len() - 1),
        None => None,
    };
    if let Some(range) = found {
        names.extend(folders[range].iter().rev().filter_map(|f| plausible_workspace(f)));
    }
    names
}

/// The most meaningful name of the open folder; see [`folder_names`].
pub fn resolve_folder(name: Option<&str>, document: Option<&str>, is_cwd: bool) -> Option<String> {
    folder_names(name, document, is_cwd).pop()
}

fn split_title(title: &str) -> Vec<&str> {
    let mut parts = vec![title];
    for sep in [" — ", " – ", " - ", " | "] {
        if title.contains(sep) {
            parts = title.split(sep).map(str::trim).filter(|p| !p.is_empty()).collect();
            break;
        }
    }
    parts
}

/// Drops markers editors add: unsaved dots, `[Extension Development Host]`,
/// unread counts like `(3)`.
fn strip_markers(title: &str) -> String {
    let mut t = title.trim();
    for prefix in ["● ", "• ", "* "] {
        t = t.strip_prefix(prefix).unwrap_or(t);
    }
    if let Some(rest) = t.strip_prefix('(')
        && let Some((n, rest)) = rest.split_once(") ")
        && n.chars().all(|c| c.is_ascii_digit())
    {
        t = rest;
    }
    t.replace(" [Extension Development Host]", "").replace(" (Workspace)", "").trim().to_string()
}

/// A workspace name if it looks like one (a folder name, not a sentence).
fn plausible_workspace(name: &str) -> Option<String> {
    let name = name.trim().trim_matches(['[', ']']);
    let n = name.chars().count();
    if !(2..=60).contains(&n) || name.contains('/') || name.starts_with('~') {
        return None;
    }
    if matches!(
        name.to_ascii_lowercase().as_str(),
        "welcome" | "untitled" | "settings" | "extensions" | "zsh" | "bash" | "fish" | "home"
    ) {
        return None;
    }
    Some(name.to_ascii_lowercase())
}

/// The last directory of a path in a terminal title (`~/Code/quarter`,
/// `user@host: /srv/app`), if any.
fn terminal_dir(title: &str) -> Option<String> {
    let start = title.find("~/").or_else(|| {
        title
            .char_indices()
            .find(|&(i, c)| c == '/' && (i == 0 || title[..i].ends_with([' ', ':'])))
            .map(|(i, _)| i)
    })?;
    let path = title[start..].split([' ', '\t']).next()?;
    let last = path.trim_end_matches('/').rsplit('/').next()?;
    if last.is_empty() || last == "~" {
        return None;
    }
    plausible_workspace(last)
}

/// The workspace an editor or terminal shows in its window title.
pub fn workspace_from_title(bundle: &str, app_name: &str, title: &str) -> Option<String> {
    let title = strip_markers(title);
    if title.is_empty() {
        return None;
    }
    if TERMINALS.contains(&bundle) {
        return terminal_dir(&title);
    }
    let parts = split_title(&title);
    if VSCODE_LIKE.contains(&bundle) {
        // `file — folder — App`; `folder — App`; customised titles vary, so
        // take the part just before the app name.
        let mut parts = parts;
        if parts.last().is_some_and(|p| {
            p.eq_ignore_ascii_case(app_name)
                || p.contains("Visual Studio Code")
                || p.eq_ignore_ascii_case("cursor")
                || p.eq_ignore_ascii_case("windsurf")
                || p.eq_ignore_ascii_case("vscodium")
        }) {
            parts.pop();
        }
        if parts.len() < 2 && parts.first().is_some_and(|p| p.contains('.')) {
            return None; // just a file name
        }
        return parts.last().and_then(|p| plausible_workspace(p));
    }
    if PROJECT_FIRST.contains(&bundle)
        || bundle.starts_with("com.jetbrains.")
        || bundle == "com.google.android.studio"
    {
        // JetBrains: `project [~/path] – file`.
        let first = parts.first()?;
        let first = first.split(" [").next().unwrap_or(first);
        if parts.len() < 2 && first.contains('.') {
            return None;
        }
        return plausible_workspace(first);
    }
    if bundle.starts_with("com.sublimetext.") {
        // `file (project) - Sublime Text`
        let open = title.rfind(" (")?;
        let close = title[open..].find(')')? + open;
        return plausible_workspace(&title[open + 2..close]);
    }
    None
}

/// A window title made safe and stable enough to remember: markers and the
/// app name removed, digit runs masked, shortened, lowercase.
pub fn normalize_title(app_name: &str, title: &str) -> Option<String> {
    let mut t = strip_markers(title);
    for sep in [" — ", " – ", " - "] {
        let suffix = format!("{sep}{app_name}");
        if !app_name.is_empty() && t.ends_with(&suffix) {
            t.truncate(t.len() - suffix.len());
        }
    }
    let mut out = String::new();
    let mut digits = 0;
    for c in t.chars() {
        if c.is_ascii_digit() {
            digits += 1;
            if digits == 4 {
                // Mask runs of four or more digits (ids, numbers, dates).
                let keep = out.len() - 3;
                out.truncate(keep);
                out.push('#');
            } else if digits < 4 {
                out.push(c);
            }
            continue;
        }
        digits = 0;
        if c.is_control() {
            continue;
        }
        if c.is_whitespace() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.extend(c.to_lowercase());
        }
    }
    let out: String = out.trim().chars().take(MAX_TITLE).collect();
    let out = out.trim().to_string();
    (out.chars().count() >= 3 && !out.eq_ignore_ascii_case(app_name)).then_some(out)
}

/// Firefox (and others) mark private windows in the title.
fn private_title(title: &str) -> bool {
    let t = title.to_ascii_lowercase();
    t.ends_with("private browsing") || t.ends_with("(private)") || t.ends_with("— incognito")
}

/// Normalizes an observation. `None` when the user excluded the app, the
/// site or the workspace: nothing about it is used or stored.
pub fn normalize(raw: &RawObservation, exclusions: &Exclusions) -> Option<Context> {
    let bundle = raw.bundle_id.trim();
    let app = if bundle.is_empty() { raw.app_name.trim() } else { bundle };
    if exclusions.app(bundle, raw.app_name.trim()) {
        return None;
    }
    let mut ctx = Context {
        app: app.to_string(),
        app_name: raw.app_name.trim().to_string(),
        keys: Vec::new(),
        label: String::new(),
    };
    let title = raw.window_title.as_deref().unwrap_or("").trim();
    let private = raw.private || (is_browser(bundle) && private_title(title));
    if !private {
        let url = raw.url.as_deref().and_then(clean_url);
        if let Some(url) = &url {
            if exclusions.host(&url.host) {
                return None;
            }
            match &raw.task {
                Some(task) => ctx.keys.push(task.clone()),
                None => url_keys(url, &mut ctx.keys),
            }
        }
        let workspace = raw
            .workspace
            .as_deref()
            .and_then(plausible_workspace)
            .or_else(|| workspace_from_title(bundle, &raw.app_name, title));
        let document = raw.document.as_deref().filter(|_| shows_folder(bundle));
        let mut names = folder_names(workspace.as_deref(), document, TERMINALS.contains(&bundle));
        if names.iter().any(|n| exclusions.workspace(n)) {
            return None;
        }
        if let Some(ws) = names.pop()
            && ctx.key(ContextKind::Workspace).is_none()
        {
            ctx.keys.push(ContextKey::new(ContextKind::Workspace, ws));
        }
        // A title only when nothing better identifies the window, never for
        // browsers (page titles are content) or generic apps.
        if ctx.keys.is_empty()
            && !is_generic_app(bundle)
            && let Some(t) = normalize_title(&raw.app_name, title)
        {
            ctx.keys.push(ContextKey::new(ContextKind::Title, t));
        }
    }
    if !is_generic_app(bundle) && !bundle.is_empty() {
        ctx.keys.push(ContextKey::new(ContextKind::App, bundle.to_ascii_lowercase()));
    }
    ctx.keys.sort_by_key(|k| k.kind);
    ctx.keys.dedup();
    ctx.label = ctx
        .keys
        .iter()
        .find(|k| k.kind != ContextKind::App)
        .map(|k| k.label().to_string())
        .unwrap_or_else(|| ctx.app_name.clone());
    Some(ctx)
}

/// Why a context has no identifiers (Debug tab). Says nothing about what was
/// in front.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Blank {
    GenericSite,
    /// Not a web page, such as a browser's settings or a local file.
    InternalPage,
    NoAddress,
    PermissionRefused,
    Private,
    /// A terminal whose window names no folder.
    NoFolder,
    GenericApp,
}

impl Blank {
    pub fn label(self) -> &'static str {
        match self {
            Blank::GenericSite => "browser: a site too general to tell",
            Blank::InternalPage => "browser: not a web page",
            Blank::NoAddress => "browser: no address received",
            Blank::PermissionRefused => "browser: access to its address refused",
            Blank::Private => "browser: private window",
            Blank::NoFolder => "terminal: no folder",
            Blank::GenericApp => "an app too general to tell",
        }
    }
}

/// Why `ctx`, normalized from `raw`, has no identifiers; `None` if it has.
/// `denied`: the browser refused to give its address.
pub fn why_blank(raw: &RawObservation, denied: bool, ctx: &Context) -> Option<Blank> {
    if !ctx.keys.is_empty() {
        return None;
    }
    let bundle = raw.bundle_id.trim();
    let private = raw.private || private_title(raw.window_title.as_deref().unwrap_or("").trim());
    Some(if is_browser(bundle) {
        match raw.url.as_deref() {
            _ if private => Blank::Private,
            None if denied => Blank::PermissionRefused,
            None => Blank::NoAddress,
            Some(url) if clean_url(url).is_none() => Blank::InternalPage,
            Some(_) => Blank::GenericSite,
        }
    } else if TERMINALS.contains(&bundle) {
        Blank::NoFolder
    } else {
        Blank::GenericApp
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(bundle: &str, name: &str, title: &str, url: Option<&str>) -> RawObservation {
        RawObservation {
            at: 0,
            bundle_id: bundle.into(),
            app_name: name.into(),
            window_title: Some(title.into()),
            url: url.map(Into::into),
            task: None,
            private: false,
            workspace: None,
            document: None,
        }
    }

    fn keys(ctx: &Context) -> Vec<String> {
        ctx.keys.iter().map(ContextKey::encode).collect()
    }

    fn chrome(url: &str) -> Context {
        normalize(
            &raw("com.google.Chrome", "Google Chrome", "Page", Some(url)),
            &Exclusions::default(),
        )
        .unwrap()
    }

    #[test]
    fn urls_lose_credentials_query_and_fragment() {
        let u = clean_url("https://bob:secret@WWW.Example.com/Clients/x?token=abc#frag").unwrap();
        assert_eq!(u.host, "example.com");
        assert_eq!(u.segments, ["clients", "x"]);
        let u = clean_url("https://example.com?next=/a/b@c").unwrap();
        assert!(u.segments.is_empty());
        assert!(clean_url("file:///Users/me/secret.txt").is_none());
        assert!(clean_url("chrome://settings").is_none());
        assert!(clean_url("not a url").is_none());
    }

    #[test]
    fn a_task_page_gives_only_its_task() {
        let page = |url: &str| RawObservation {
            task: Some(ContextKey::task_page("teamwork", "42")),
            ..raw("com.google.Chrome", "Google Chrome", "Design hero", Some(url))
        };
        // A custom domain is not a generic site, but still the provider's.
        for url in ["https://acme.teamwork.com/app/tasks/42", "https://pm.acme.com/app/tasks/42"] {
            let ctx = normalize(&page(url), &Exclusions::default()).unwrap();
            assert_eq!(keys(&ctx), ["task:teamwork:42"]);
            assert_eq!(ctx.label, "task page");
        }
        let url = "https://pm.acme.com/app/tasks/42";
        let private = RawObservation { private: true, ..page(url) };
        assert!(normalize(&private, &Exclusions::default()).unwrap().keys.is_empty());
        let excluded = Exclusions { hosts: vec!["acme.com".into()], ..Default::default() };
        assert_eq!(normalize(&page(url), &excluded), None);
    }

    #[test]
    fn local_development_hosts_keep_their_port() {
        assert_eq!(clean_url("http://localhost:3000/x").unwrap().host, "localhost:3000");
        assert_eq!(clean_url("http://wsp.local:8080/").unwrap().host, "wsp.local:8080");
        assert_eq!(clean_url("http://127.0.0.1:5173").unwrap().host, "127.0.0.1:5173");
        assert_eq!(clean_url("https://example.com:8443/").unwrap().host, "example.com");
        assert!(is_local_host("site.ddev.site"));
        assert!(is_local_host("172.20.0.4"));
        assert!(!is_local_host("172.40.0.4"));
        assert_eq!(
            keys(&chrome("http://wsp.local/wp-admin/post.php?post=12")),
            ["path:wsp.local/wp-admin", "host:wsp.local"]
        );
    }

    #[test]
    fn id_like_and_sensitive_segments_are_dropped() {
        for seg in [
            "12345",
            "a1b2c3d4e5f6a7b8",
            "550e8400-e29b-41d4-a716-446655440000",
            "me@example.com",
            "report.pdf",
            "%7euser",
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
            "2026-12-13",
        ] {
            assert!(!safe_segment(seg), "{seg} should be dropped");
        }
        for seg in ["clients", "wsp-theme", "projects_v2", "wp-admin"] {
            assert!(safe_segment(seg), "{seg} should be kept");
        }
        assert_eq!(
            keys(&chrome("https://amgardens.org/550e8400e29b41d4/edit")),
            ["host:amgardens.org"]
        );
    }

    #[test]
    fn generic_sites_establish_nothing() {
        for url in [
            "https://www.google.com/search?q=wsp",
            "https://stackoverflow.com/questions/1/how",
            "https://acme.slack.com/archives/C1",
            "https://chatgpt.com/c/123",
            "https://mail.example.com/inbox",
            "https://acme.teamwork.com/app/tasks/1",
        ] {
            assert!(chrome(url).keys.is_empty(), "{url}");
        }
    }

    #[test]
    fn code_hosts_give_repository_and_workspace() {
        assert_eq!(
            keys(&chrome("https://github.com/acme/wsp-theme/pull/12?x=1")),
            ["path:github.com/acme/wsp-theme", "repo:acme/wsp-theme", "workspace:wsp-theme"]
        );
        assert!(chrome("https://github.com/settings/tokens").keys.is_empty());
        assert!(chrome("https://github.com/").keys.is_empty());
    }

    #[test]
    fn private_windows_yield_only_the_app() {
        let mut r = raw("com.google.Chrome", "Chrome", "Secret", Some("https://wsp.local/"));
        r.private = true;
        let ctx = normalize(&r, &Exclusions::default()).unwrap();
        assert!(ctx.keys.is_empty());
        assert_eq!(ctx.label, "Chrome");
        let ff = raw(
            "org.mozilla.firefox",
            "Firefox",
            "Client site — Mozilla Firefox Private Browsing",
            None,
        );
        assert!(normalize(&ff, &Exclusions::default()).unwrap().keys.is_empty());
    }

    const SITE_FILE: &str =
        "file:///Volumes/Code/Local/wsp/app/public/wp-content/themes/wsp/blocks/a.php";

    #[test]
    fn container_folders_resolve_to_the_site_they_are_in() {
        let editor = |name, document| resolve_folder(Some(name), document, false).unwrap();
        assert_eq!(editor("public", Some(SITE_FILE)), "wsp");
        // A meaningful name stays, whatever the document is.
        assert_eq!(editor("emdr", Some(SITE_FILE)), "emdr");
        // A folder of the same name deeper inside is a part, not the project.
        let plugin = "/Volumes/Code/acme/app/public/wp-content/plugins/woo/public/a.php";
        assert_eq!(editor("public", Some(plugin)), "acme");
        assert_eq!(editor("src", Some("/Users/me/src/acme/src/a.rs")), "acme");
        // No document, or one from elsewhere: the name is all there is.
        assert_eq!(editor("public", None), "public");
        assert_eq!(editor("public", Some("/tmp/x/a.php")), "public");
        assert_eq!(editor("src", Some("/Users/me/src/a.rs")), "src");
        // A document alone does not name an editor's project.
        assert_eq!(resolve_folder(None, Some(SITE_FILE), false), None);
    }

    #[test]
    fn terminals_use_their_working_directory() {
        let cwd = |path| resolve_folder(None, Some(path), true);
        assert_eq!(cwd("file:///Users/me/Code/quarter/").as_deref(), Some("quarter"));
        assert_eq!(cwd("file://my-mac.local/Users/me/Code/quarter").as_deref(), Some("quarter"));
        assert_eq!(cwd("/Users/me/Local/acme/app/public").as_deref(), Some("acme"));
        assert_eq!(cwd("file:///Users/me/My%20Site").as_deref(), Some("my site"));
        for nothing in ["", "/", "/Users", "/Users/me", "/Users/me/src", "/Volumes/Code"] {
            assert_eq!(cwd(nothing), None, "{nothing}");
        }
        // Broken escapes are kept as they are, not a reason to panic.
        assert_eq!(cwd("/srv/a%2").as_deref(), Some("a%2"));
        assert_eq!(cwd("/srv/100%é").as_deref(), Some("100%é"));
    }

    fn storm() -> RawObservation {
        RawObservation {
            document: Some(SITE_FILE.into()),
            ..raw("com.jetbrains.PhpStorm", "PhpStorm", "public – a.php", None)
        }
    }

    #[test]
    fn excluding_the_container_or_the_resolved_name_excludes_both() {
        let ctx = normalize(&storm(), &Exclusions::default()).unwrap();
        assert_eq!(ctx.key(ContextKind::Workspace).unwrap().value, "wsp");
        for name in ["public", "wsp"] {
            let ex = Exclusions { workspaces: vec![name.into()], ..Exclusions::default() };
            assert!(normalize(&storm(), &ex).is_none(), "{name}");
        }
        let cwd = RawObservation {
            document: Some("/srv/acme/public".into()),
            ..raw("com.googlecode.iterm2", "iTerm2", "zsh", None)
        };
        let ex = Exclusions { workspaces: vec!["public".into()], ..Exclusions::default() };
        assert!(normalize(&cwd, &ex).is_none());
        let ctx = normalize(&cwd, &Exclusions::default()).unwrap();
        assert_eq!(keys(&ctx), ["workspace:acme"]);
    }

    #[test]
    fn paths_never_reach_the_context() {
        let ctx = normalize(&storm(), &Exclusions::default()).unwrap();
        let all = format!("{ctx:?}");
        assert!(!all.contains("Volumes") && !all.contains("blocks") && !all.contains("a.php"));
        // Other apps' documents are ignored altogether.
        let pages = RawObservation {
            document: Some("/Users/me/acme/Budget.pages".into()),
            ..raw("com.apple.iWork.Pages", "Pages", "Budget", None)
        };
        assert_eq!(
            keys(&normalize(&pages, &Exclusions::default()).unwrap()),
            ["title:budget", "app:com.apple.iwork.pages"]
        );
    }

    #[test]
    fn blank_contexts_have_a_reason() {
        let why = |o: RawObservation, denied| {
            why_blank(&o, denied, &normalize(&o, &Exclusions::default()).unwrap())
        };
        let chrome = |url| raw("com.google.Chrome", "Google Chrome", "Page", url);
        assert_eq!(why(chrome(Some("https://mail.google.com/x")), false), Some(Blank::GenericSite));
        assert_eq!(
            why(chrome(Some("https://github.com/settings")), false),
            Some(Blank::GenericSite)
        );
        assert_eq!(why(chrome(Some("chrome://settings")), false), Some(Blank::InternalPage));
        assert_eq!(why(chrome(None), false), Some(Blank::NoAddress));
        assert_eq!(why(chrome(None), true), Some(Blank::PermissionRefused));
        for denied in [false, true] {
            let private = RawObservation { private: true, ..chrome(Some("https://wsp.local/")) };
            assert_eq!(why(private, denied), Some(Blank::Private));
        }
        let iterm = raw("com.googlecode.iterm2", "iTerm2", "zsh", None);
        assert_eq!(why(iterm, false), Some(Blank::NoFolder));
        let slack = raw("com.tinyspeck.slackmacgap", "Slack", "general", None);
        assert_eq!(why(slack, false), Some(Blank::GenericApp));
        assert_eq!(why(chrome(Some("https://wsp.local/")), false), None);
    }

    #[test]
    fn editor_workspaces_from_titles() {
        let ws = |b: &str, n: &str, t: &str| workspace_from_title(b, n, t);
        assert_eq!(
            ws("com.microsoft.VSCode", "Code", "● style.css — wsp-theme — Visual Studio Code"),
            Some("wsp-theme".into())
        );
        assert_eq!(
            ws("com.todesktop.230313mzl4w4u92", "Cursor", "main.rs - quarter - Cursor"),
            Some("quarter".into())
        );
        assert_eq!(ws("com.microsoft.VSCode", "Code", "Welcome"), None);
        assert_eq!(
            ws("dev.zed.Zed", "Zed", "quarter-private — palette.rs"),
            Some("quarter-private".into())
        );
        assert_eq!(
            ws(
                "com.jetbrains.PhpStorm",
                "PhpStorm",
                "amgardens [~/Sites/amgardens] – functions.php"
            ),
            Some("amgardens".into())
        );
        assert_eq!(
            ws("com.apple.Terminal", "Terminal", "adam@mac: ~/Code/wsp-theme — zsh — 80×24"),
            Some("wsp-theme".into())
        );
        assert_eq!(ws("com.apple.Terminal", "Terminal", "~ — -zsh"), None);
        assert_eq!(
            ws("com.sublimetext.4", "Sublime Text", "notes.md (amgardens) - Sublime Text"),
            Some("amgardens".into())
        );
    }

    #[test]
    fn titles_are_masked_and_only_used_without_better_keys() {
        assert_eq!(
            normalize_title("Numbers", "Invoice 2026-12345 — Numbers").as_deref(),
            Some("invoice #-#")
        );
        assert_eq!(normalize_title("App", "App"), None);
        let figma_like = raw("com.example.Design", "Design", "WSP Homepage", None);
        assert_eq!(
            keys(&normalize(&figma_like, &Exclusions::default()).unwrap()),
            ["title:wsp homepage", "app:com.example.design"]
        );
        // Browsers never key on titles; terminals are generic.
        let page = raw("com.apple.Safari", "Safari", "My bank statement", None);
        assert!(normalize(&page, &Exclusions::default()).unwrap().keys.is_empty());
    }

    #[test]
    fn exclusions_drop_the_observation() {
        let ex = Exclusions {
            apps: vec!["com.example.Private".into()],
            hosts: vec!["bank.com".into()],
            workspaces: vec!["Personal".into()],
        };
        assert!(normalize(&raw("com.example.Private", "P", "x", None), &ex).is_none());
        assert!(
            normalize(&raw("com.apple.Safari", "Safari", "x", Some("https://my.bank.com/a")), &ex)
                .is_none()
        );
        assert!(normalize(&raw("dev.zed.Zed", "Zed", "personal — notes.md", None), &ex).is_none());
        assert!(normalize(&raw("dev.zed.Zed", "Zed", "work — notes.md", None), &ex).is_some());
    }

    #[test]
    fn label_is_the_most_specific_key() {
        assert_eq!(chrome("http://wsp.local/shop").label, "wsp.local/shop");
        assert_eq!(chrome("https://google.com").label, "Google Chrome");
    }
}
