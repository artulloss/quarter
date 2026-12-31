//! Teamwork.com adapter for the [`Provider`] trait (Teamwork Projects API v3,
//! plus one v1 call for creating task lists, which v3 does not offer).
//!
//! * Auth: HTTP Basic with the user's API key as the username (password is
//!   ignored by Teamwork). The key never leaves this struct and the keychain.
//! * Base URL: `https://{site}.teamwork.com`, `…eu.teamwork.com`, or a custom
//!   domain — see [`normalize_site`].
//! * Task lists: Teamwork requires every task to live in a task list. That is
//!   handled here: [`Provider::create_task`] picks a list in the project
//!   (preferring one named like "General"/"Tasks"), or creates a "Tasks" list
//!   when the project has none. The rest of the app only knows projects.
//! * Time: logged with `isUtc: true` and the UTC start date/time, so the
//!   user's time zone setting in Teamwork does not matter. Read back, an entry
//!   left out would look deleted, so anything unreadable or incomplete is an
//!   error.
//!
//! * Files: uploaded first as "pending files" (presigned S3 PUT), then their
//!   refs are attached to a comment, a task or a new task.
//! * Comments are posted as plain text through v1 (`content-type: TEXT`) and
//!   read through v3; completion uses v1 `PUT /tasks/{id}/complete.json`.
//!
//! Reference: <https://apidocs.teamwork.com/docs/teamwork/v3/> (OpenAPI spec
//! checked 2026-12-03; see `docs/decisions.md`).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use quarter_core::context::normalize::clean_url;
use quarter_core::{
    Attachment, Comment, Identity, Millis, NewTask, Provider, ProviderError, ProviderResult,
    RemoteProject, RemoteTask, RemoteTime, TaskList, TaskLookup, TimeEntry, format,
};
use serde_json::{Value, json};

const PAGE_SIZE: u32 = 500;
/// Safety valve against a server that keeps saying `hasMore`.
const MAX_PAGES: u32 = 200;
const DAY: Millis = 86_400_000;
/// For both time requests: what names an entry's task, project and client, and
/// time on archived and tentative projects and on deleted tasks and task lists,
/// which may be left out unless asked for.
const TIME_QUERY: &str = "include=tasks,projects,projects.companies\
     &includeArchivedProjects=true&includeTentativeProjects=true&useFallbackMethod=true";
/// Task-list names preferred, in order, when creating a task in a project.
const PREFERRED_LISTS: &[&str] = &["general tasks", "general", "tasks", "to do", "todo"];
const NEW_LIST_NAME: &str = "Tasks";

pub struct TeamworkProvider {
    base: String,
    auth: String,
    agent: ureq::Agent,
    me: OnceLock<Identity>,
    /// project id → task list id chosen for new tasks.
    lists: Mutex<HashMap<String, String>>,
}

/// Turns what a user might type — `acme`, `acme.teamwork.com`,
/// `https://acme.eu.teamwork.com/app/home`, `pm.example.com` — into a base
/// URL. Returns `None` for input that cannot be a host name.
pub fn normalize_site(input: &str) -> Option<String> {
    let s = input.trim();
    let s = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")).unwrap_or(s);
    let host = s.split(['/', '?', '#']).next()?.trim_end_matches('.').to_ascii_lowercase();
    let valid = !host.is_empty()
        && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        && !host.starts_with(['-', '.']);
    if !valid {
        return None;
    }
    Some(if host.contains('.') {
        format!("https://{host}")
    } else {
        format!("https://{host}.teamwork.com")
    })
}

impl TeamworkProvider {
    /// `site` is anything [`normalize_site`] accepts.
    pub fn new(site: &str, api_key: &str) -> Result<Self, String> {
        let base =
            normalize_site(site).ok_or_else(|| format!("“{site}” is not a valid Teamwork site"))?;
        if api_key.trim().is_empty() {
            return Err("API key is empty".into());
        }
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .user_agent(concat!("Quarter/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Ok(Self {
            base,
            auth: format!("Basic {}", base64(format!("{}:x", api_key.trim()).as_bytes())),
            agent,
            me: OnceLock::new(),
            lists: Mutex::default(),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    // ---- HTTP -----------------------------------------------------------------

    fn get(&self, path: &str) -> ProviderResult<Value> {
        let url = format!("{}{path}", self.base);
        let result = self
            .agent
            .get(&url)
            .header("Authorization", &self.auth)
            .header("Accept", "application/json")
            .call();
        read(result)
    }

    fn post(&self, path: &str, body: &Value) -> ProviderResult<Value> {
        let url = format!("{}{path}", self.base);
        let result = self
            .agent
            .post(&url)
            .header("Authorization", &self.auth)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .send(body.to_string());
        read(result)
    }

    fn put(&self, path: &str, body: &Value) -> ProviderResult<Value> {
        let url = format!("{}{path}", self.base);
        let result = self
            .agent
            .put(&url)
            .header("Authorization", &self.auth)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .send(body.to_string());
        read(result)
    }

    /// GET that gives `None` for what is gone or not for this user to see.
    fn get_visible(&self, path: &str) -> ProviderResult<Option<Value>> {
        self.get_unless(path, &[403, 404, 410])
    }

    /// GET that gives `None` for the statuses in `gone`.
    fn get_unless(&self, path: &str, gone: &[u16]) -> ProviderResult<Option<Value>> {
        let url = format!("{}{path}", self.base);
        let result = self
            .agent
            .get(&url)
            .header("Authorization", &self.auth)
            .header("Accept", "application/json")
            .call();
        if matches!(&result, Ok(r) if gone.contains(&r.status().as_u16())) {
            return Ok(None);
        }
        read(result).map(Some)
    }

    /// DELETE that treats 404 as success: whatever it was is gone.
    fn delete(&self, path: &str) -> ProviderResult<()> {
        let url = format!("{}{path}", self.base);
        let result = self
            .agent
            .delete(&url)
            .header("Authorization", &self.auth)
            .header("Accept", "application/json")
            .call();
        if matches!(&result, Ok(r) if r.status().as_u16() == 404) {
            return Ok(());
        }
        read(result).map(|_| ())
    }

    /// Uploads a file as a pending file; returns its ref (`tf_…`).
    fn upload(&self, file: &Attachment) -> ProviderResult<String> {
        let resp = self.get(&format!(
            "/projects/api/v1/pendingfiles/presignedurl.json?fileName={}&fileSize={}",
            url_encode(&file.name),
            file.bytes.len()
        ))?;
        let reference = str_of(&resp, "ref").to_string();
        let url = str_of(&resp, "url").to_string();
        if reference.is_empty() || url.is_empty() {
            return Err(ProviderError::Server("no upload URL returned".into()));
        }
        // Presigned: no Authorization header (it would be rejected).
        let result = self
            .agent
            .put(&url)
            .header("X-Amz-Acl", "public-read")
            .header("Content-Type", "application/octet-stream")
            .send(&file.bytes[..]);
        let mut resp = result.map_err(|e| ProviderError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let body = resp.body_mut().read_to_string().unwrap_or_default();
            let msg = format!("upload of {} failed: HTTP {status} {}", file.name, body.trim());
            return Err(if status >= 500 {
                ProviderError::Server(msg)
            } else {
                ProviderError::Rejected(msg)
            });
        }
        Ok(reference)
    }

    fn upload_all(&self, files: &[Attachment]) -> ProviderResult<Vec<String>> {
        files.iter().map(|f| self.upload(f)).collect()
    }

    /// Follows `meta.page.hasMore`, calling `each` for every page. Gives
    /// whether the server said there is no more; false also when it was still
    /// saying `hasMore` at [`MAX_PAGES`].
    fn pages(
        &self,
        path_and_query: &str,
        mut each: impl FnMut(&Value) -> ProviderResult<()>,
    ) -> ProviderResult<bool> {
        let sep = if path_and_query.contains('?') { '&' } else { '?' };
        for page in 1..=MAX_PAGES {
            let body =
                self.get(&format!("{path_and_query}{sep}page={page}&pageSize={PAGE_SIZE}"))?;
            each(&body)?;
            match body.pointer("/meta/page/hasMore").and_then(Value::as_bool) {
                Some(true) => {}
                Some(false) => return Ok(true),
                None => return Ok(false),
            }
        }
        Ok(false)
    }

    /// [`Self::pages`] for lists that may be cut short.
    fn paged(&self, path_and_query: &str, mut each: impl FnMut(&Value)) -> ProviderResult<()> {
        self.pages(path_and_query, |body| {
            each(body);
            Ok(())
        })
        .map(drop)
    }

    fn me(&self) -> ProviderResult<&Identity> {
        if let Some(me) = self.me.get() {
            return Ok(me);
        }
        let body = self.get("/projects/api/v3/me.json")?;
        let me = parse_me(&body)
            .ok_or_else(|| ProviderError::Server("unexpected /me response".into()))?;
        Ok(self.me.get_or_init(|| me))
    }

    fn tasks(&self, path: &str, filter: &str, mine: bool) -> ProviderResult<Vec<RemoteTask>> {
        let mut out = Vec::new();
        // Task lists come whole: their billable default (`isBillable`) is not
        // in the sparse fieldset. The project's is the fallback.
        let query = format!(
            "{path}?{filter}includeCompletedTasks=false&include=tasklists,projects\
             &fields[tasks]=id,name,tasklistId&fields[projects]=id,isBillable"
        );
        self.paged(&query, |body| out.extend(parse_tasks(body, mine)))?;
        Ok(out)
    }

    /// The task list new tasks in `project_id` go into (created if needed).
    fn tasklist_for(&self, project_id: &str) -> ProviderResult<String> {
        if let Some(id) = self.lists.lock().unwrap().get(project_id) {
            return Ok(id.clone());
        }
        let mut lists = Vec::new();
        self.paged(
            &format!(
                "/projects/api/v3/projects/{project_id}/tasklists.json?fields[tasklists]=id,name"
            ),
            |b| lists.extend(parse_tasklists(b)),
        )?;
        let id = match choose_tasklist(&lists) {
            Some(id) => id,
            None => {
                // v3 has no "create task list" endpoint; v1 does.
                let body = json!({ "todo-list": { "name": NEW_LIST_NAME } });
                let resp = self.post(&format!("/projects/{project_id}/tasklists.json"), &body)?;
                id_string(resp.get("TASKLISTID").or_else(|| resp.get("id"))).ok_or_else(|| {
                    ProviderError::Server("task list created but no id returned".into())
                })?
            }
        };
        self.lists.lock().unwrap().insert(project_id.to_string(), id.clone());
        Ok(id)
    }
}

impl Provider for TeamworkProvider {
    fn key(&self) -> &'static str {
        "teamwork"
    }

    fn label(&self) -> String {
        let host = self.base.trim_start_matches("https://");
        format!("Teamwork · {}", host.strip_suffix(".teamwork.com").unwrap_or(host))
    }

    fn web_name(&self) -> &'static str {
        "Teamwork"
    }

    fn task_url(&self, task_id: &str) -> Option<String> {
        Some(format!("{}/app/tasks/{}", self.base, url_encode(task_id)))
    }

    fn project_url(&self, project_id: &str) -> Option<String> {
        Some(format!("{}/app/projects/{}", self.base, url_encode(project_id)))
    }

    fn task_id_from_url(&self, url: &str) -> Option<String> {
        let (site, page) = (clean_url(&self.base)?, clean_url(url)?);
        (page.host == site.host).then(|| task_id_in(&page.segments)).flatten()
    }

    fn find_task(&self, task_id: &str) -> ProviderResult<TaskLookup> {
        let me = self.me()?.user_id.clone();
        let body = self.get_visible(&format!(
            "/projects/api/v3/tasks/{}.json?includeCompletedTasks=true&include=tasklists,projects",
            url_encode(task_id)
        ))?;
        body.map_or(Ok(TaskLookup::Unavailable), |body| {
            parse_task(&body, &me)
                .ok_or_else(|| ProviderError::Server("unexpected task response".into()))
        })
    }

    fn identity(&self) -> ProviderResult<Identity> {
        self.me().cloned()
    }

    fn projects(&self) -> ProviderResult<Vec<RemoteProject>> {
        let mut out = Vec::new();
        self.paged(
            "/projects/api/v3/projects.json?projectStatuses=active&include=companies\
             &fields[projects]=id,name,companyId&fields[companies]=id,name",
            |body| out.extend(parse_projects(body)),
        )?;
        Ok(out)
    }

    fn my_tasks(&self) -> ProviderResult<Vec<RemoteTask>> {
        let me = self.me()?.user_id.clone();
        self.tasks("/projects/api/v3/tasks.json", &format!("responsiblePartyIds={me}&"), true)
    }

    fn project_tasks(&self, project_id: &str) -> ProviderResult<Vec<RemoteTask>> {
        let me = self.me()?.user_id.clone();
        let path = format!("/projects/api/v3/projects/{project_id}/tasks.json");
        // The sparse fieldset cannot return assignees, so ask which are mine.
        let mine: Vec<String> = self
            .tasks(&path, &format!("responsiblePartyIds={me}&"), true)?
            .into_iter()
            .map(|t| t.id)
            .collect();
        let mut all = self.tasks(&path, "", false)?;
        for t in &mut all {
            t.mine = mine.contains(&t.id);
            if t.project_id.is_empty() {
                t.project_id = project_id.to_string();
            }
        }
        Ok(all)
    }

    fn create_task(&self, project_id: &str, name: &str) -> ProviderResult<RemoteTask> {
        let me = self.me()?.user_id.clone();
        let list = self.tasklist_for(project_id)?;
        let body = json!({
            "task": {
                "name": name,
                "tasklistId": list.parse::<i64>().unwrap_or_default(),
                "assignees": { "userIds": [me.parse::<i64>().unwrap_or_default()] },
            }
        });
        let resp = self.post(&format!("/projects/api/v3/tasklists/{list}/tasks.json"), &body)?;
        let id = id_string(resp.pointer("/task/id"))
            .or_else(|| id_string(resp.pointer("/affected/taskIds/0")))
            .ok_or_else(|| ProviderError::Server("task created but no id returned".into()))?;
        Ok(RemoteTask {
            id,
            project_id: project_id.into(),
            name: name.into(),
            mine: true,
            billable: None,
        })
    }

    fn log_time(&self, entry: &TimeEntry) -> ProviderResult<String> {
        let me = self.me()?.user_id.clone();
        let body = timelog_body(entry, &me);
        let resp =
            self.post(&format!("/projects/api/v3/tasks/{}/time.json", entry.task_id), &body)?;
        id_string(resp.pointer("/timelog/id"))
            .ok_or_else(|| ProviderError::Server("time logged but no id returned".into()))
    }

    fn update_time(&self, remote_id: &str, entry: &TimeEntry) -> ProviderResult<()> {
        let me = self.me()?.user_id.clone();
        // v3 PUT on a timelog behaves like PATCH: the fields sent are replaced.
        self.put(&format!("/projects/api/v3/time/{remote_id}.json"), &timelog_body(entry, &me))?;
        Ok(())
    }

    fn delete_time(&self, remote_id: &str) -> ProviderResult<()> {
        self.delete(&format!("/projects/api/v3/time/{remote_id}.json"))
    }

    fn find_logged_time(&self, entry: &TimeEntry) -> ProviderResult<Option<String>> {
        let me = self.me()?.user_id.clone();
        // A day either side of the UTC start date covers any time zone.
        let from = format::local_date(entry.started_at - DAY, 0);
        let to = format::local_date(entry.started_at + DAY, 0);
        let mut found = None;
        self.paged(
            &format!(
                "/projects/api/v3/time.json?taskIds={}&assignedToUserIds={me}&startDate={from}&endDate={to}",
                entry.task_id
            ),
            |body| found = found.take().or_else(|| match_timelog(body, entry)),
        )?;
        Ok(found)
    }

    fn account(&self) -> ProviderResult<String> {
        Ok(format!("{}#{}", self.base, self.me()?.user_id))
    }

    fn time_entries(&self, from: Millis, to: Millis) -> ProviderResult<Vec<RemoteTime>> {
        let me = self.me()?.user_id.clone();
        let mut out = Vec::new();
        let complete = self.pages(&time_entries_path(&me, from, to), |body| {
            out.extend(parse_times(body, &me, from, to)?);
            Ok(())
        })?;
        if !complete {
            return Err(ProviderError::Server("could not read every time entry".into()));
        }
        Ok(out)
    }

    fn time_entry(&self, remote_id: &str) -> ProviderResult<Option<RemoteTime>> {
        // Not `get_visible`: an entry the user may not see is not a deleted one.
        match self.get_unless(&time_entry_path(remote_id), &[404, 410])? {
            Some(body) => parse_time_entry(&body),
            None => Ok(None),
        }
    }

    fn task_comments(&self, task_id: &str) -> ProviderResult<Vec<Comment>> {
        let mut out = Vec::new();
        self.paged(
            &format!(
                "/projects/api/v3/tasks/{task_id}/comments.json?include=users,files\
                 &orderBy=date&orderMode=asc"
            ),
            |body| out.extend(parse_comments(body)),
        )?;
        out.sort_by_key(|c| c.posted_at);
        Ok(out)
    }

    fn post_comment(
        &self,
        task_id: &str,
        body: &str,
        files: &[Attachment],
    ) -> ProviderResult<String> {
        let refs = self.upload_all(files)?;
        let resp =
            self.post(&format!("/tasks/{task_id}/comments.json"), &comment_body(body, &refs))?;
        id_string(resp.get("id").or_else(|| resp.pointer("/comment/id")))
            .ok_or_else(|| ProviderError::Server("comment posted but no id returned".into()))
    }

    fn attach_files(&self, task_id: &str, files: &[Attachment]) -> ProviderResult<()> {
        if files.is_empty() {
            return Ok(());
        }
        let refs = self.upload_all(files)?;
        self.post(&format!("/tasks/{task_id}/files.json"), &attach_body(&refs)).map(|_| ())
    }

    fn complete_task(&self, task_id: &str) -> ProviderResult<()> {
        self.put(&format!("/tasks/{task_id}/complete.json"), &json!({})).map(|_| ())
    }

    fn task_lists(&self, project_id: &str) -> ProviderResult<Vec<TaskList>> {
        let mut lists = Vec::new();
        self.paged(
            &format!(
                "/projects/api/v3/projects/{project_id}/tasklists.json?fields[tasklists]=id,name"
            ),
            |b| lists.extend(parse_tasklists(b)),
        )?;
        Ok(lists.into_iter().map(|(id, name)| TaskList { id, name }).collect())
    }

    fn create_full_task(&self, task: &NewTask) -> ProviderResult<RemoteTask> {
        let me = self.me()?.user_id.clone();
        let list = match task.tasklist_id.as_deref().filter(|l| !l.is_empty()) {
            Some(l) => l.to_string(),
            None => self.tasklist_for(&task.project_id)?,
        };
        let refs = self.upload_all(&task.attachments)?;
        let body = full_task_body(task, &list, &me, &refs);
        let resp = self.post(&format!("/projects/api/v3/tasklists/{list}/tasks.json"), &body)?;
        let id = id_string(resp.pointer("/task/id"))
            .or_else(|| id_string(resp.pointer("/affected/taskIds/0")))
            .ok_or_else(|| ProviderError::Server("task created but no id returned".into()))?;
        Ok(RemoteTask {
            id,
            project_id: task.project_id.clone(),
            name: task.name.clone(),
            mine: true,
            billable: None,
        })
    }
}

// ---- Request / response mapping (pure, unit-tested) -------------------------

fn read(result: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> ProviderResult<Value> {
    let mut resp = result.map_err(|e| ProviderError::Network(e.to_string()))?;
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<i64>().ok());
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    classify(status, retry_after, &text)
}

/// Maps a status code and body to a value or a [`ProviderError`].
fn classify(status: u16, retry_after_secs: Option<i64>, body: &str) -> ProviderResult<Value> {
    match status {
        200..=299 => {
            if body.trim().is_empty() {
                return Ok(Value::Null);
            }
            serde_json::from_str(body)
                .map_err(|e| ProviderError::Server(format!("unreadable response: {e}")))
        }
        401 => Err(ProviderError::Auth("Teamwork rejected the API key".into())),
        429 => Err(ProviderError::RateLimited {
            retry_after_ms: retry_after_secs.unwrap_or(60).max(1) * 1000,
        }),
        400..=499 => {
            Err(ProviderError::Rejected(format!("HTTP {status}: {}", error_message(body))))
        }
        _ => Err(ProviderError::Server(format!("HTTP {status}: {}", error_message(body)))),
    }
}

/// Best-effort human message from a Teamwork error body (v3 `errors[]`, v1
/// `MESSAGE`).
fn error_message(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let msg = v
        .pointer("/errors/0/detail")
        .or_else(|| v.pointer("/errors/0/title"))
        .or_else(|| v.get("MESSAGE"))
        .or_else(|| v.get("message"))
        .and_then(Value::as_str);
    match msg {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => body.chars().take(160).collect::<String>().trim().to_string(),
    }
}

/// Ids arrive as numbers in v3 and as strings in v1.
fn id_string(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The task id in the path of a task's own page: `/app/tasks/{id}`, or
/// `/tasks/{id}` as in older links, with anything after it.
fn task_id_in(path: &[String]) -> Option<String> {
    let path = path.strip_prefix(&["app".to_string()]).unwrap_or(path);
    let [tasks, id, ..] = path else { return None };
    let valid = tasks == "tasks"
        && id.len() <= 18
        && id.bytes().all(|b| b.is_ascii_digit())
        && !id.starts_with('0');
    valid.then(|| id.clone())
}

fn parse_me(body: &Value) -> Option<Identity> {
    let p = body.get("person")?;
    let name = format!("{} {}", str_of(p, "firstName"), str_of(p, "lastName")).trim().to_string();
    Some(Identity { user_id: id_string(p.get("id"))?, name })
}

fn parse_projects(body: &Value) -> Vec<RemoteProject> {
    let companies = body.pointer("/included/companies");
    let Some(projects) = body.get("projects").and_then(Value::as_array) else {
        return Vec::new();
    };
    projects
        .iter()
        .filter_map(|p| {
            let company_id = id_string(p.get("companyId"))
                .or_else(|| id_string(p.pointer("/company/id")))
                .unwrap_or_default();
            let client = companies
                .and_then(|c| c.get(&company_id))
                .map(|c| str_of(c, "name").to_string())
                .unwrap_or_default();
            Some(RemoteProject {
                id: id_string(p.get("id"))?,
                name: str_of(p, "name").to_string(),
                client,
            })
        })
        .collect()
}

fn parse_tasks(body: &Value, mine: bool) -> Vec<RemoteTask> {
    let Some(tasks) = body.get("tasks").and_then(Value::as_array) else {
        return Vec::new();
    };
    tasks.iter().filter_map(|t| remote_task(body, t, mine)).collect()
}

/// `t`, a task in `body`, whose `included` has its task list and project.
fn remote_task(body: &Value, t: &Value, mine: bool) -> Option<RemoteTask> {
    let list_id = id_string(t.get("tasklistId"))
        .or_else(|| id_string(t.pointer("/tasklist/id")))
        .unwrap_or_default();
    let list = included(body, "tasklists", &list_id);
    let project_id = list
        .and_then(|l| id_string(l.get("projectId")).or_else(|| id_string(l.pointer("/project/id"))))
        .unwrap_or_default();
    // The task list's default overrides the project's; a list set to
    // "use project setting" has none.
    let billable = list.and_then(|l| l.get("isBillable")).and_then(Value::as_bool).or_else(|| {
        included(body, "projects", &project_id)
            .and_then(|p| p.get("isBillable"))
            .and_then(Value::as_bool)
    });
    Some(RemoteTask {
        id: id_string(t.get("id"))?,
        project_id,
        name: str_of(t, "name").to_string(),
        mine,
        billable,
    })
}

/// A single-task response, for the user `me`.
fn parse_task(body: &Value, me: &str) -> Option<TaskLookup> {
    let t = body.get("task")?;
    let status = str_of(t, "status");
    if status == "deleted" || !str_of(t, "deletedAt").is_empty() {
        return Some(TaskLookup::Unavailable);
    }
    if status == "completed" || !str_of(t, "completedAt").is_empty() {
        return Some(TaskLookup::Completed);
    }
    let mine = t
        .get("assigneeUserIds")
        .and_then(Value::as_array)
        .is_some_and(|ids| ids.iter().any(|id| id_string(Some(id)).as_deref() == Some(me)));
    remote_task(body, t, mine).map(TaskLookup::Open)
}

fn parse_tasklists(body: &Value) -> Vec<(String, String)> {
    let Some(lists) = body.get("tasklists").and_then(Value::as_array) else {
        return Vec::new();
    };
    lists
        .iter()
        .filter_map(|l| Some((id_string(l.get("id"))?, str_of(l, "name").to_string())))
        .collect()
}

/// Prefers a conventional "general" list; otherwise the first (lists come in
/// the project's display order). `None` when the project has no lists.
fn choose_tasklist(lists: &[(String, String)]) -> Option<String> {
    PREFERRED_LISTS
        .iter()
        .find_map(|want| lists.iter().find(|(_, name)| name.trim().eq_ignore_ascii_case(want)))
        .or_else(|| lists.first())
        .map(|(id, _)| id.clone())
}

/// v1 comment: plain text, no notifications, attached pending files.
fn comment_body(text: &str, refs: &[String]) -> Value {
    json!({
        "comment": {
            "body": text,
            "notify": "",
            "isprivate": false,
            "pendingFileAttachments": refs.join(","),
            "content-type": "TEXT",
        }
    })
}

/// v1 "add files to task": keeps the task's existing files.
fn attach_body(refs: &[String]) -> Value {
    json!({
        "task": {
            "pendingFileAttachments": refs,
            "updateFiles": true,
            "removeOtherFiles": false,
            "attachments": "",
            "attachmentsCategoryIds": "",
            "pendingFileAttachmentsCategoryIds": vec!["0"; refs.len()].join(","),
        }
    })
}

fn full_task_body(task: &NewTask, list: &str, user_id: &str, refs: &[String]) -> Value {
    let mut body = json!({
        "task": {
            "name": task.name,
            "tasklistId": list.parse::<i64>().unwrap_or_default(),
            "assignees": { "userIds": [user_id.parse::<i64>().unwrap_or_default()] },
        }
    });
    if !task.description.is_empty() {
        body["task"]["description"] = json!(task.description);
    }
    if let Some(due) = &task.due_date {
        body["task"]["dueAt"] = json!(due);
    }
    if let Some(minutes) = task.estimate_minutes.filter(|m| *m > 0) {
        body["task"]["estimateMinutes"] = json!(minutes);
    }
    if !refs.is_empty() {
        let pending: Vec<Value> =
            refs.iter().map(|r| json!({ "reference": r, "categoryId": 0 })).collect();
        body["attachments"] = json!({ "pendingFiles": pending });
    }
    body
}

/// Looks up an `included` record, which v3 returns as a map keyed by id (or,
/// in some responses, an array).
fn included<'a>(body: &'a Value, kind: &str, id: &str) -> Option<&'a Value> {
    match body.pointer(&format!("/included/{kind}"))? {
        Value::Object(map) => map.get(id),
        Value::Array(items) => items.iter().find(|v| id_string(v.get("id")).as_deref() == Some(id)),
        _ => None,
    }
}

fn parse_comments(body: &Value) -> Vec<Comment> {
    let Some(comments) = body.get("comments").and_then(Value::as_array) else {
        return Vec::new();
    };
    comments
        .iter()
        .filter(|c| !c.get("deleted").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|c| {
            let id = id_string(c.get("id"))?;
            let html = str_of(c, "htmlBody");
            let raw = str_of(c, "body");
            let text = if raw.is_empty() || raw.contains('<') && !html.is_empty() {
                html_to_text(if html.is_empty() { raw } else { html })
            } else {
                raw.trim().to_string()
            };
            let author = id_string(c.get("postedByUserId").or_else(|| c.pointer("/postedBy/id")))
                .and_then(|uid| included(body, "users", &uid))
                .map(|u| {
                    format!("{} {}", str_of(u, "firstName"), str_of(u, "lastName"))
                        .trim()
                        .to_string()
                })
                .unwrap_or_default();
            let posted = ["postedDateTime", "postedAt", "dateCreated", "createdAt"]
                .iter()
                .find_map(|k| parse_utc(str_of(c, k)))
                .unwrap_or(0);
            let file_ids: Vec<String> = c
                .get("fileIds")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| id_string(Some(v))).collect())
                .or_else(|| {
                    c.get("files").and_then(Value::as_array).map(|a| {
                        a.iter().filter_map(|f| id_string(f.get("id").or(Some(f)))).collect()
                    })
                })
                .unwrap_or_default();
            let files = file_ids
                .iter()
                .map(|fid| {
                    included(body, "files", fid)
                        .map(|f| {
                            ["originalName", "displayName", "name"]
                                .iter()
                                .map(|k| str_of(f, k))
                                .find(|n| !n.is_empty())
                                .unwrap_or("file")
                                .to_string()
                        })
                        .unwrap_or_else(|| "file".into())
                })
                .collect();
            Some(Comment { id, author, body: text, posted_at: posted, files })
        })
        .collect()
}

/// Minimal HTML → text for comment bodies: line breaks for block ends, tags
/// dropped, common entities decoded.
fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('>') else {
            rest = &rest[start..];
            break;
        };
        let tag = rest[start + 1..start + end].trim().to_ascii_lowercase();
        let name = tag.trim_start_matches('/').split([' ', '/']).next().unwrap_or("");
        if matches!(name, "br" | "p" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "blockquote")
            && (name == "br" || tag.starts_with('/'))
        {
            out.push('\n');
        }
        if name == "li" && !tag.starts_with('/') {
            out.push_str("• ");
        }
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    let mut lines: Vec<&str> = decoded.lines().map(str::trim_end).collect();
    lines.dedup_by(|a, b| a.is_empty() && b.is_empty());
    lines.join("\n").trim().to_string()
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn timelog_body(entry: &TimeEntry, user_id: &str) -> Value {
    let minutes = entry.minutes.max(0);
    json!({
        "timelog": {
            "date": format::local_date(entry.started_at, 0),
            "time": format!("{}:00", format::local_hm(entry.started_at, 0)),
            "isUtc": true,
            "hasStartTime": true,
            "hours": minutes / 60,
            "minutes": minutes % 60,
            "description": entry.description,
            "isBillable": entry.billable,
            "taskId": entry.task_id.parse::<i64>().unwrap_or_default(),
            "userId": user_id.parse::<i64>().unwrap_or_default(),
        },
        "tags": [],
        "timelogOptions": {},
    })
}

/// Finds a timelog in a `/time.json` page that is the same entry: same task,
/// same total minutes, and a start time within a minute of ours.
fn match_timelog(body: &Value, entry: &TimeEntry) -> Option<String> {
    body.get("timelogs")?.as_array()?.iter().find_map(|log| {
        let same_task = id_string(log.get("taskId")).as_deref() == Some(entry.task_id.as_str());
        let same_minutes = log.get("minutes").and_then(Value::as_i64) == Some(entry.minutes);
        let start = parse_utc(str_of(log, "timeLogged"));
        let same_start = start.is_some_and(|s| (s - entry.started_at).abs() < 60_000);
        (same_task && same_minutes && same_start).then(|| id_string(log.get("id"))).flatten()
    })
}

/// The user's time entries around `[from, to)`: a day either side of the UTC
/// dates covers any time zone.
fn time_entries_path(user_id: &str, from: Millis, to: Millis) -> String {
    format!(
        "/projects/api/v3/time.json?assignedToUserIds={user_id}&startDate={}&endDate={}&{TIME_QUERY}",
        format::local_date(from - DAY, 0),
        format::local_date(to + DAY, 0),
    )
}

fn time_entry_path(remote_id: &str) -> String {
    format!("/projects/api/v3/time/{}.json?{TIME_QUERY}", url_encode(remote_id))
}

fn unreadable_time(what: &str) -> ProviderError {
    ProviderError::Server(format!("unreadable time entry: {what}"))
}

/// A timelog's relation, which comes as `taskId` or as `task: {id}`.
fn relation(log: &Value, name: &str) -> Option<String> {
    id_string(log.get(format!("{name}Id")))
        .or_else(|| id_string(log.get(name).and_then(|r| r.get("id"))))
}

fn time_deleted(log: &Value) -> bool {
    log.get("deleted")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| ["dateDeleted", "deletedAt"].iter().any(|k| !str_of(log, k).is_empty()))
}

/// `log`, a timelog in `body`, whose `included` has the names.
fn remote_time(body: &Value, log: &Value) -> ProviderResult<RemoteTime> {
    let id = id_string(log.get("id")).ok_or_else(|| unreadable_time("no id"))?;
    let minutes =
        log.get("minutes").and_then(Value::as_i64).ok_or_else(|| unreadable_time("no minutes"))?;
    let billable = ["billable", "isBillable"]
        .iter()
        .find_map(|k| log.get(k).and_then(Value::as_bool))
        .ok_or_else(|| unreadable_time("billable or not"))?;
    let has_start = log.get("hasStartTime").and_then(Value::as_bool).unwrap_or(true);
    let started_at = has_start
        .then(|| {
            parse_utc(str_of(log, "timeLogged")).ok_or_else(|| unreadable_time("no start time"))
        })
        .transpose()?;
    // Time logged on a project has no task, or task 0.
    let task_id = relation(log, "task").filter(|id| id != "0").unwrap_or_default();
    let project_id = relation(log, "project").unwrap_or_default();
    let name_of = |kind, id: &str| {
        included(body, kind, id).map(|v| str_of(v, "name").to_string()).unwrap_or_default()
    };
    let company_id = included(body, "projects", &project_id)
        .and_then(|p| relation(p, "company"))
        .unwrap_or_default();
    Ok(RemoteTime {
        task_name: name_of("tasks", &task_id),
        project_name: name_of("projects", &project_id),
        client: name_of("companies", &company_id),
        id,
        task_id,
        project_id,
        started_at,
        minutes,
        description: str_of(log, "description").to_string(),
        billable,
    })
}

/// A page of `/time.json`: `me`'s entries that started in `[from, to)` or have
/// no start time.
fn parse_times(
    body: &Value,
    me: &str,
    from: Millis,
    to: Millis,
) -> ProviderResult<Vec<RemoteTime>> {
    let logs =
        body.get("timelogs").and_then(Value::as_array).ok_or_else(|| unreadable_time("no list"))?;
    let mut out = Vec::new();
    for log in logs.iter().filter(|log| !time_deleted(log)) {
        if relation(log, "user").ok_or_else(|| unreadable_time("no user"))? != me {
            continue;
        }
        let time = remote_time(body, log)?;
        if time.started_at.is_none_or(|at| (from..to).contains(&at)) {
            out.push(time);
        }
    }
    Ok(out)
}

/// A single-timelog response; `None` if it was deleted.
fn parse_time_entry(body: &Value) -> ProviderResult<Option<RemoteTime>> {
    let log = body.get("timelog").ok_or_else(|| unreadable_time("not in the response"))?;
    if time_deleted(log) {
        return Ok(None);
    }
    remote_time(body, log).map(Some)
}

/// Parses `YYYY-MM-DDTHH:MM[:SS][.fff](Z|±HH:MM)` to epoch milliseconds.
fn parse_utc(s: &str) -> Option<Millis> {
    let b = s.as_bytes();
    if b.len() < 16 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?);
    let sec = if b.get(16) == Some(&b':') { num(17..19)? } else { 0 };
    let tz = s[16..].find(['Z', '+', '-']).map(|i| &s[16 + i..]);
    let offset_min = match tz {
        None | Some("Z") => 0,
        Some(z) if z.starts_with(['+', '-']) => {
            let sign = if z.starts_with('-') { -1 } else { 1 };
            let hh: i64 = z.get(1..3)?.parse().ok()?;
            let mm: i64 = z.get(4..6).and_then(|m| m.parse().ok()).unwrap_or(0);
            sign * (hh * 60 + mm)
        }
        Some(_) => return None,
    };
    // Days from civil (Howard Hinnant), the inverse of format::local_date.
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 86_400 + h * 3600 + mi * 60 + sec) - offset_min * 60) * 1000)
}

fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for c in input.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests;
