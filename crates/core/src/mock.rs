//! Deterministic mock data and an in-memory [`Provider`] for development,
//! tests and benchmarks.

use std::sync::Mutex;
use std::time::Duration;

use crate::provider::{
    Attachment, Comment, Identity, NewTask, Provider, ProviderError, ProviderResult, RemoteProject,
    RemoteTask, TaskList, TimeEntry,
};
use crate::{Catalog, Project, ProjectId, Task, TaskId};

/// SplitMix64: tiny, well-distributed and — crucially — deterministic across
/// platforms and Rust versions (unlike `std`'s hasher or `rand` defaults).
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[(self.next() % items.len() as u64) as usize]
    }
}

const CLIENTS: &[(&str, &[&str])] = &[
    ("Acme Corporation", &["Website Redesign", "Brand Refresh", "Q3 Campaign"]),
    ("Globex", &["Mobile App", "Customer Portal"]),
    ("Initech", &["TPS Reporting", "Legacy Migration", "Intranet"]),
    ("Umbrella Health", &["Patient Portal", "Compliance Audit"]),
    ("Stark Industries", &["Product Launch", "Investor Deck", "Trade Show"]),
    ("Wayne Enterprises", &["Annual Report", "Foundation Website"]),
    ("Hooli", &["Platform Integration", "Search Ads", "Design System"]),
    ("Soylent", &["Packaging", "E-commerce Store"]),
    ("Cyberdyne", &["Documentation", "Support Center", "Onboarding Flow"]),
    ("Northwind Traders", &["Inventory Dashboard", "Supplier Portal"]),
    ("Blue Sun", &["Social Media", "Video Series"]),
    ("Internal", &["Operations", "Recruiting", "Professional Development"]),
];

/// Projects that never receive generated tasks: they must still be
/// discoverable in the picker.
const EMPTY_PROJECTS: &[(&str, &str)] =
    &[("Massive Dynamic", "Discovery Workshop"), ("Acme Corporation", "Holiday Microsite")];

const VERBS: &[&str] = &[
    "Design",
    "Review",
    "Implement",
    "Write",
    "Update",
    "Fix",
    "Plan",
    "Research",
    "Test",
    "Refactor",
    "Draft",
    "Prepare",
    "Audit",
    "Migrate",
    "Optimize",
    "Document",
    "Present",
    "Estimate",
    "Coordinate",
    "Deploy",
];

const NOUNS: &[&str] = &[
    "homepage hero",
    "pricing page",
    "checkout flow",
    "login screen",
    "onboarding emails",
    "API client",
    "analytics events",
    "release notes",
    "style guide",
    "navigation menu",
    "search results",
    "invoice template",
    "status report",
    "kickoff deck",
    "wireframes",
    "user interviews",
    "accessibility fixes",
    "performance budget",
    "database schema",
    "content calendar",
    "landing page copy",
    "QA checklist",
    "sprint backlog",
    "error states",
    "footer links",
    "contact form",
    "newsletter signup",
    "SEO metadata",
    "image assets",
    "permissions model",
];

/// `(projects, tasks)` in provider terms. Project ids are `"p1"…`, task ids
/// `"1"…`. Every third task is assigned to the user. The same `count` always
/// yields identical output.
pub fn mock_remote(count: usize) -> (Vec<RemoteProject>, Vec<RemoteTask>) {
    let mut projects: Vec<RemoteProject> = CLIENTS
        .iter()
        .flat_map(|(client, names)| names.iter().map(move |n| (*client, *n)))
        .chain(EMPTY_PROJECTS.iter().copied())
        .enumerate()
        .map(|(i, (client, name))| RemoteProject {
            id: format!("p{}", i + 1),
            name: name.to_string(),
            client: client.to_string(),
        })
        .collect();
    let with_tasks = projects.len() - EMPTY_PROJECTS.len();

    let mut rng = SplitMix64(0x5155_4152_5445_5221); // "QUARTER!"
    let tasks = (0..count)
        .map(|i| {
            let project = &projects[(rng.next() % with_tasks as u64) as usize];
            let verb = rng.pick(VERBS);
            let noun = rng.pick(NOUNS);
            RemoteTask {
                id: (i + 1).to_string(),
                project_id: project.id.clone(),
                name: format!("{verb} {noun}"),
                mine: i % 3 == 0,
                // Some internal work, so non-billable shows up in the demo.
                billable: Some(i % 7 != 3),
            }
        })
        .collect();
    projects.sort_by(|a, b| a.client.cmp(&b.client).then(a.name.cmp(&b.name)));
    (projects, tasks)
}

/// A ready-made catalog with dense local ids (tasks `1..=count`), for tests
/// and benchmarks that do not need storage.
pub fn mock_catalog(count: usize) -> Catalog {
    let (rp, rt) = mock_remote(count);
    let projects: Vec<Project> = rp
        .iter()
        .enumerate()
        .map(|(i, p)| Project {
            id: ProjectId(i as u32 + 1),
            name: p.name.clone(),
            client: p.client.clone(),
        })
        .collect();
    let tasks = rt
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let (pi, p) = rp.iter().enumerate().find(|(_, p)| p.id == t.project_id).unwrap();
            Task {
                id: TaskId(i as u32 + 1),
                project_id: projects[pi].id,
                name: t.name.clone(),
                project: p.name.clone(),
                client: p.client.clone(),
                mine: t.mine,
                pending: false,
            }
        })
        .collect();
    Catalog::new(projects, tasks)
}

/// Just the tasks of [`mock_catalog`].
pub fn mock_tasks(count: usize) -> Vec<Task> {
    mock_catalog(count).tasks
}

#[derive(Default)]
struct MockState {
    created: Vec<RemoteTask>,
    logged: Vec<(String, TimeEntry)>,
    /// (task id, comment)
    comments: Vec<(String, Comment)>,
    /// (task id, file name)
    files: Vec<(String, String)>,
    completed: Vec<String>,
    descriptions: Vec<(String, String)>,
}

/// In-memory provider. `QUARTER_MOCK_OFFLINE=1` makes every call fail with a
/// network error and `QUARTER_MOCK_LATENCY_MS` adds a delay, so offline
/// behaviour and progress states can be exercised without a real account.
pub struct MockProvider {
    projects: Vec<RemoteProject>,
    tasks: Vec<RemoteTask>,
    state: Mutex<MockState>,
    pub offline: bool,
    latency: Duration,
    /// Distinguishes ids across runs: like a real service, the mock must
    /// never hand out an id it already returned to a previous process.
    run: crate::Millis,
}

impl MockProvider {
    pub fn new(task_count: usize) -> Self {
        let (projects, tasks) = mock_remote(task_count);
        Self {
            projects,
            tasks,
            state: Mutex::default(),
            offline: false,
            latency: Duration::ZERO,
            run: crate::now_ms(),
        }
    }

    pub fn from_env(task_count: usize) -> Self {
        let mut p = Self::new(task_count);
        p.offline = std::env::var_os("QUARTER_MOCK_OFFLINE").is_some();
        p.latency = std::env::var("QUARTER_MOCK_LATENCY_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .map(Duration::from_millis)
            .unwrap_or_default();
        p
    }

    /// Entries logged so far: `(entry id, entry)`.
    pub fn logged(&self) -> Vec<(String, TimeEntry)> {
        self.state.lock().unwrap().logged.clone()
    }

    fn call(&self) -> ProviderResult<()> {
        if !self.latency.is_zero() {
            std::thread::sleep(self.latency);
        }
        if self.offline {
            return Err(ProviderError::Network("mock provider is offline".into()));
        }
        Ok(())
    }

    fn project_exists(&self, id: &str) -> bool {
        self.projects.iter().any(|p| p.id == id)
    }
}

impl Provider for MockProvider {
    fn key(&self) -> &'static str {
        "mock"
    }

    fn label(&self) -> String {
        "Mock data".into()
    }

    fn identity(&self) -> ProviderResult<Identity> {
        self.call()?;
        Ok(Identity { user_id: "me".into(), name: "Mock User".into() })
    }

    fn projects(&self) -> ProviderResult<Vec<RemoteProject>> {
        self.call()?;
        Ok(self.projects.clone())
    }

    fn my_tasks(&self) -> ProviderResult<Vec<RemoteTask>> {
        self.call()?;
        let state = self.state.lock().unwrap();
        Ok(self.tasks.iter().chain(&state.created).filter(|t| t.mine).cloned().collect())
    }

    fn project_tasks(&self, project_id: &str) -> ProviderResult<Vec<RemoteTask>> {
        self.call()?;
        if !self.project_exists(project_id) {
            return Err(ProviderError::Rejected(format!("no project {project_id}")));
        }
        let state = self.state.lock().unwrap();
        Ok(self
            .tasks
            .iter()
            .chain(&state.created)
            .filter(|t| t.project_id == project_id)
            .cloned()
            .collect())
    }

    fn create_task(&self, project_id: &str, name: &str) -> ProviderResult<RemoteTask> {
        self.call()?;
        if !self.project_exists(project_id) {
            return Err(ProviderError::Rejected(format!("no project {project_id}")));
        }
        let mut state = self.state.lock().unwrap();
        let task = RemoteTask {
            id: format!("new-{}-{}", self.run, state.created.len() + 1),
            project_id: project_id.into(),
            name: name.into(),
            mine: true,
            billable: None,
        };
        state.created.push(task.clone());
        Ok(task)
    }

    fn log_time(&self, entry: &TimeEntry) -> ProviderResult<String> {
        self.call()?;
        if entry.minutes <= 0 {
            return Err(ProviderError::Rejected("time must be greater than zero".into()));
        }
        let mut state = self.state.lock().unwrap();
        let id = format!("log-{}-{}", self.run, state.logged.len() + 1);
        state.logged.push((id.clone(), entry.clone()));
        Ok(id)
    }

    fn find_logged_time(&self, entry: &TimeEntry) -> ProviderResult<Option<String>> {
        self.call()?;
        let state = self.state.lock().unwrap();
        Ok(state.logged.iter().find(|(_, e)| e == entry).map(|(id, _)| id.clone()))
    }

    fn update_time(&self, remote_id: &str, entry: &TimeEntry) -> ProviderResult<()> {
        self.call()?;
        if entry.minutes <= 0 {
            return Err(ProviderError::Rejected("time must be greater than zero".into()));
        }
        let mut state = self.state.lock().unwrap();
        let Some((_, logged)) = state.logged.iter_mut().find(|(id, _)| id == remote_id) else {
            return Err(ProviderError::Rejected(format!("no time entry {remote_id}")));
        };
        *logged = entry.clone();
        Ok(())
    }

    fn delete_time(&self, remote_id: &str) -> ProviderResult<()> {
        self.call()?;
        self.state.lock().unwrap().logged.retain(|(id, _)| id != remote_id);
        Ok(())
    }

    fn task_comments(&self, task_id: &str) -> ProviderResult<Vec<Comment>> {
        self.call()?;
        let state = self.state.lock().unwrap();
        Ok(state.comments.iter().filter(|(t, _)| t == task_id).map(|(_, c)| c.clone()).collect())
    }

    fn post_comment(
        &self,
        task_id: &str,
        body: &str,
        files: &[Attachment],
    ) -> ProviderResult<String> {
        self.call()?;
        if body.trim().is_empty() && files.is_empty() {
            return Err(ProviderError::Rejected("the comment is empty".into()));
        }
        let mut state = self.state.lock().unwrap();
        let id = format!("comment-{}-{}", self.run, state.comments.len() + 1);
        let comment = Comment {
            id: id.clone(),
            author: "Mock User".into(),
            body: body.into(),
            posted_at: crate::now_ms(),
            files: files.iter().map(|f| f.name.clone()).collect(),
        };
        state.comments.push((task_id.into(), comment));
        Ok(id)
    }

    fn attach_files(&self, task_id: &str, files: &[Attachment]) -> ProviderResult<()> {
        self.call()?;
        let mut state = self.state.lock().unwrap();
        state.files.extend(files.iter().map(|f| (task_id.to_string(), f.name.clone())));
        Ok(())
    }

    fn complete_task(&self, task_id: &str) -> ProviderResult<()> {
        self.call()?;
        self.state.lock().unwrap().completed.push(task_id.into());
        Ok(())
    }

    fn task_lists(&self, project_id: &str) -> ProviderResult<Vec<TaskList>> {
        self.call()?;
        if !self.project_exists(project_id) {
            return Err(ProviderError::Rejected(format!("no project {project_id}")));
        }
        Ok(["General", "Design", "Development"]
            .iter()
            .enumerate()
            .map(|(i, n)| TaskList { id: format!("{project_id}-list-{i}"), name: (*n).into() })
            .collect())
    }

    fn create_full_task(&self, task: &NewTask) -> ProviderResult<RemoteTask> {
        let created = self.create_task(&task.project_id, &task.name)?;
        let mut state = self.state.lock().unwrap();
        if !task.description.is_empty() {
            state.descriptions.push((created.id.clone(), task.description.clone()));
        }
        state.files.extend(task.attachments.iter().map(|f| (created.id.clone(), f.name.clone())));
        Ok(created)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn mock_supports_comments_files_and_completion() {
        let p = MockProvider::new(50);
        let file = Attachment { name: "shot.png".into(), bytes: vec![1, 2, 3] };
        let id = p.post_comment("t1", "Done, see screenshot", std::slice::from_ref(&file)).unwrap();
        let comments = p.task_comments("t1").unwrap();
        assert_eq!((comments.len(), comments[0].id.as_str()), (1, id.as_str()));
        assert_eq!(comments[0].files, vec!["shot.png".to_string()]);
        assert!(p.task_comments("t2").unwrap().is_empty());
        assert!(p.post_comment("t1", "  ", &[]).is_err());
        p.complete_task("t1").unwrap();
        let project = p.projects().unwrap()[0].id.clone();
        assert_eq!(p.task_lists(&project).unwrap().len(), 3);
        let task = p
            .create_full_task(&NewTask {
                project_id: project,
                name: "From email".into(),
                description: "Body".into(),
                attachments: vec![file],
                ..Default::default()
            })
            .unwrap();
        assert!(p.my_tasks().unwrap().iter().any(|t| t.id == task.id));
    }

    #[test]
    fn mock_data_is_deterministic() {
        assert_eq!(mock_remote(1000), mock_remote(1000));
        assert_eq!(mock_tasks(1000), mock_tasks(1000));
    }

    #[test]
    fn mock_tasks_have_unique_ids_and_span_projects() {
        let cat = mock_catalog(1000);
        assert_eq!(cat.tasks.len(), 1000);
        let ids: HashSet<_> = cat.tasks.iter().map(|t| t.id).collect();
        assert_eq!(ids.len(), 1000);
        let clients: HashSet<_> = cat.tasks.iter().map(|t| t.client.as_str()).collect();
        assert_eq!(clients.len(), CLIENTS.len());
        assert!(cat.projects.len() > 20);
        assert!(cat.tasks.iter().any(|t| t.mine) && cat.tasks.iter().any(|t| !t.mine));
    }

    #[test]
    fn some_projects_have_no_tasks() {
        let cat = mock_catalog(1000);
        let empty = cat.projects.iter().filter(|p| cat.task_indices_in(p.id).is_empty()).count();
        assert_eq!(empty, EMPTY_PROJECTS.len());
    }

    #[test]
    fn provider_creates_tasks_and_finds_logged_time() {
        let p = MockProvider::new(10);
        let t = p.create_task("p1", "New thing").unwrap();
        assert!(p.project_tasks("p1").unwrap().contains(&t));
        assert!(p.my_tasks().unwrap().contains(&t));
        assert!(matches!(p.create_task("nope", "x"), Err(ProviderError::Rejected(_))));

        let entry = TimeEntry {
            task_id: t.id,
            project_id: "p1".into(),
            started_at: 1_764_000_000_000,
            minutes: 15,
            description: String::new(),
            billable: true,
        };
        assert_eq!(p.find_logged_time(&entry).unwrap(), None);
        let id = p.log_time(&entry).unwrap();
        assert_eq!(p.find_logged_time(&entry).unwrap(), Some(id));
    }

    #[test]
    fn offline_provider_reports_network_errors() {
        let mut p = MockProvider::new(10);
        p.offline = true;
        let err = p.projects().unwrap_err();
        assert!(err.is_transient() && err.maybe_applied());
    }
}
