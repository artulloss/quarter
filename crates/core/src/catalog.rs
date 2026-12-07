//! Provider-neutral projects and tasks.
//!
//! Every project and task has a small *local* id assigned by the storage layer
//! (its SQLite row id). The timer, search and UI only ever see local ids; the
//! mapping to a provider's own ids (Teamwork, Linear, …) lives in storage and
//! in the provider adapter. That keeps the timer working for tasks that exist
//! only locally (created offline, not yet pushed) and makes providers swappable.

use std::collections::{HashMap, HashSet};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TaskId(pub u32);

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "T-{:04}", self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProjectId(pub u32);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    /// Client / company name; empty when the provider has none.
    pub client: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub id: TaskId,
    pub project_id: ProjectId,
    pub name: String,
    /// Denormalised from the project so search and rows need no lookup.
    pub project: String,
    pub client: String,
    /// Assigned to the signed-in user.
    pub mine: bool,
    /// Created locally and not yet confirmed by the provider.
    pub pending: bool,
}

/// An immutable snapshot of everything the picker can show. Replaced wholesale
/// after a sync, so views can hold an `Arc<Catalog>` without locking.
#[derive(Debug, Default)]
pub struct Catalog {
    pub projects: Vec<Project>,
    /// Display order for an empty query (storage sorts recently used first).
    pub tasks: Vec<Task>,
    task_ix: HashMap<TaskId, u32>,
    project_ix: HashMap<ProjectId, u32>,
    local_projects: HashSet<ProjectId>,
    project_timers: HashSet<TaskId>,
}

impl Catalog {
    pub fn new(projects: Vec<Project>, tasks: Vec<Task>) -> Self {
        let task_ix = tasks.iter().enumerate().map(|(i, t)| (t.id, i as u32)).collect();
        let project_ix = projects.iter().enumerate().map(|(i, p)| (p.id, i as u32)).collect();
        Self {
            projects,
            tasks,
            task_ix,
            project_ix,
            local_projects: HashSet::new(),
            project_timers: HashSet::new(),
        }
    }

    pub fn with_local_targets(
        mut self,
        projects: impl IntoIterator<Item = ProjectId>,
        project_timers: impl IntoIterator<Item = TaskId>,
    ) -> Self {
        self.local_projects.extend(projects);
        self.project_timers.extend(project_timers);
        self
    }

    pub fn is_project_timer(&self, id: TaskId) -> bool {
        self.project_timers.contains(&id)
    }

    pub fn is_local_project(&self, id: ProjectId) -> bool {
        self.local_projects.contains(&id)
    }

    pub fn task(&self, id: TaskId) -> Option<&Task> {
        self.task_ix.get(&id).map(|&i| &self.tasks[i as usize])
    }

    pub fn project(&self, id: ProjectId) -> Option<&Project> {
        self.project_ix.get(&id).map(|&i| &self.projects[i as usize])
    }

    /// Indices (into `tasks`) of the tasks in `project`, in display order.
    pub fn task_indices_in(&self, project: ProjectId) -> Vec<u32> {
        (0..self.tasks.len() as u32)
            .filter(|&i| self.tasks[i as usize].project_id == project)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookups_and_project_filter() {
        let p =
            |id, name: &str| Project { id: ProjectId(id), name: name.into(), client: "C".into() };
        let t = |id, pid, name: &str| Task {
            id: TaskId(id),
            project_id: ProjectId(pid),
            name: name.into(),
            project: String::new(),
            client: String::new(),
            mine: false,
            pending: false,
        };
        let cat = Catalog::new(
            vec![p(7, "Web"), p(9, "App")],
            vec![t(1, 7, "a"), t(5, 9, "b"), t(3, 7, "c")],
        );
        assert_eq!(cat.task(TaskId(5)).unwrap().name, "b");
        assert!(cat.task(TaskId(2)).is_none());
        assert_eq!(cat.project(ProjectId(9)).unwrap().name, "App");
        assert_eq!(cat.task_indices_in(ProjectId(7)), vec![0, 2]);
        assert!(cat.task_indices_in(ProjectId(1)).is_empty());
    }
}
