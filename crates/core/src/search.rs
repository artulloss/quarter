//! Fuzzy search over tasks and projects.
//!
//! Uses `nucleo-matcher` (the matcher behind Helix's picker). Each item gets a
//! single pre-computed haystack — `"<task>  <project>  <client>"` for tasks,
//! `"<project>  <client>"` for projects — so one query can match across fields
//! ("hero acme"). Space-separated words are matched independently, in any
//! order. Matches on the item's own name are boosted so that a query that
//! matches a task's name ranks above one that only matches its client.

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32String};

use crate::{Project, Task};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchHit {
    /// Index into the slice the index was built from (also for subsets).
    pub index: u32,
    pub score: u32,
}

pub struct FuzzyIndex {
    /// Combined haystacks, one per item.
    haystacks: Vec<Utf32String>,
    /// Name-only haystacks used for the ranking boost.
    names: Vec<Utf32String>,
    /// Position of each item in the original slice.
    source: Vec<u32>,
    matcher: Matcher,
    pattern: Pattern,
}

/// Kept for the existing call sites; tasks are the common case.
pub type TaskIndex = FuzzyIndex;

impl FuzzyIndex {
    fn build<'a>(items: impl Iterator<Item = (u32, String, &'a str)>) -> Self {
        let (mut haystacks, mut names, mut source) = (Vec::new(), Vec::new(), Vec::new());
        for (ix, haystack, name) in items {
            haystacks.push(Utf32String::from(haystack));
            names.push(Utf32String::from(name));
            source.push(ix);
        }
        Self {
            haystacks,
            names,
            source,
            matcher: Matcher::new(Config::DEFAULT),
            pattern: Pattern::default(),
        }
    }

    pub fn new(tasks: &[Task]) -> Self {
        Self::tasks_subset(tasks, 0..tasks.len() as u32)
    }

    /// Indexes only `tasks[i]` for each `i` in `subset` (e.g. one project's
    /// tasks); hits still refer to positions in `tasks`.
    pub fn tasks_subset(tasks: &[Task], subset: impl IntoIterator<Item = u32>) -> Self {
        Self::build(subset.into_iter().map(|i| {
            let t = &tasks[i as usize];
            (i, format!("{}  {}  {}", t.name, t.project, t.client), t.name.as_str())
        }))
    }

    pub fn projects(projects: &[Project]) -> Self {
        Self::build(
            projects
                .iter()
                .enumerate()
                .map(|(i, p)| (i as u32, format!("{}  {}", p.name, p.client), p.name.as_str())),
        )
    }

    /// Indexes plain labels, such as the palette's commands.
    pub fn labels<'a>(labels: impl IntoIterator<Item = &'a str>) -> Self {
        Self::build(labels.into_iter().enumerate().map(|(i, l)| (i as u32, l.to_string(), l)))
    }

    pub fn len(&self) -> usize {
        self.haystacks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.haystacks.is_empty()
    }

    /// Fills `out` with matching items, best first. An empty or whitespace-only
    /// query returns every item in its original order. `out` is cleared first
    /// and reused so repeated searches do not allocate once it has grown.
    pub fn search(&mut self, query: &str, out: &mut Vec<SearchHit>) {
        out.clear();
        self.pattern.reparse(query, CaseMatching::Ignore, Normalization::Smart);
        if self.pattern.atoms.is_empty() {
            out.extend(self.source.iter().map(|&index| SearchHit { index, score: 0 }));
            return;
        }
        for (i, haystack) in self.haystacks.iter().enumerate() {
            if let Some(score) = self.pattern.score(haystack.slice(..), &mut self.matcher) {
                let boost =
                    self.pattern.score(self.names[i].slice(..), &mut self.matcher).unwrap_or(0);
                out.push(SearchHit { index: self.source[i], score: score + boost });
            }
        }
        // Stable sort keeps the original order among equal scores, which makes
        // results deterministic.
        out.sort_by_key(|h| std::cmp::Reverse(h.score));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProjectId, TaskId, mock_tasks};

    fn task(id: u32, name: &str, project: &str, client: &str) -> Task {
        Task {
            id: TaskId(id),
            project_id: ProjectId(0),
            name: name.into(),
            project: project.into(),
            client: client.into(),
            mine: false,
            pending: false,
        }
    }

    fn ids(index: &mut TaskIndex, tasks: &[Task], q: &str) -> Vec<u32> {
        let mut out = Vec::new();
        index.search(q, &mut out);
        out.iter().map(|h| tasks[h.index as usize].id.0).collect()
    }

    fn fixture() -> Vec<Task> {
        vec![
            task(1, "Design homepage hero", "Website Redesign", "Acme Corporation"),
            task(2, "Fix login screen", "Mobile App", "Globex"),
            task(3, "Write release notes", "Documentation", "Cyberdyne"),
            task(4, "Review invoice template", "Annual Report", "Acme Corporation"),
        ]
    }

    #[test]
    fn empty_query_returns_all_in_order() {
        let tasks = fixture();
        let mut index = TaskIndex::new(&tasks);
        assert_eq!(ids(&mut index, &tasks, ""), vec![1, 2, 3, 4]);
        assert_eq!(ids(&mut index, &tasks, "   "), vec![1, 2, 3, 4]);
    }

    #[test]
    fn matches_task_project_and_client_names() {
        let tasks = fixture();
        let mut index = TaskIndex::new(&tasks);
        assert_eq!(ids(&mut index, &tasks, "login"), vec![2], "task name");
        assert_eq!(ids(&mut index, &tasks, "mobile app"), vec![2], "project name");
        assert_eq!(ids(&mut index, &tasks, "cyberdyne"), vec![3], "client name");
        // Fuzzy matching may also return weaker subsequence matches; the two
        // exact client matches must rank first.
        let mut acme = ids(&mut index, &tasks, "acme")[..2].to_vec();
        acme.sort();
        assert_eq!(acme, vec![1, 4]);
    }

    #[test]
    fn fuzzy_and_case_insensitive() {
        let tasks = fixture();
        let mut index = TaskIndex::new(&tasks);
        assert_eq!(ids(&mut index, &tasks, "dsgnhro")[0], 1);
        assert_eq!(ids(&mut index, &tasks, "RELEASE")[0], 3);
    }

    #[test]
    fn words_match_across_fields_in_any_order() {
        let tasks = fixture();
        let mut index = TaskIndex::new(&tasks);
        assert_eq!(ids(&mut index, &tasks, "acme invoice"), vec![4]);
        assert_eq!(ids(&mut index, &tasks, "invoice acme"), vec![4]);
    }

    #[test]
    fn name_matches_rank_above_client_only_matches() {
        let tasks = vec![
            task(1, "Prepare kickoff deck", "Q3 Campaign", "Globex"),
            task(2, "Globex onboarding", "Internal", "Internal"),
        ];
        let mut index = TaskIndex::new(&tasks);
        assert_eq!(ids(&mut index, &tasks, "globex"), vec![2, 1]);
    }

    #[test]
    fn no_match_returns_empty() {
        let tasks = fixture();
        let mut index = TaskIndex::new(&tasks);
        assert!(ids(&mut index, &tasks, "zzzzqqq").is_empty());
    }

    #[test]
    fn thousand_tasks_search_is_fast() {
        let tasks = mock_tasks(1000);
        let mut index = TaskIndex::new(&tasks);
        let mut out = Vec::new();
        index.search("des", &mut out);
        let start = web_time::Instant::now();
        for q in ["d", "de", "des", "desi", "design", "design hero", "acme", "zz"] {
            index.search(q, &mut out);
        }
        let per_query = start.elapsed() / 8;
        // Generous bound so debug builds pass; release numbers are reported by
        // the `search_bench` example.
        assert!(per_query.as_millis() < 50, "search took {per_query:?}");
    }

    #[test]
    fn subset_hits_refer_to_original_positions() {
        let tasks = fixture();
        let mut index = FuzzyIndex::tasks_subset(&tasks, [1, 3]);
        let mut out = Vec::new();
        index.search("", &mut out);
        assert_eq!(out.iter().map(|h| h.index).collect::<Vec<_>>(), vec![1, 3]);
        index.search("invoice", &mut out);
        assert_eq!(out.iter().map(|h| h.index).collect::<Vec<_>>(), vec![3]);
        index.search("release", &mut out);
        assert!(out.is_empty(), "task 2 is outside the subset");
    }

    #[test]
    fn projects_match_by_name_and_client() {
        let p = |id, name: &str, client: &str| Project {
            id: ProjectId(id),
            name: name.into(),
            client: client.into(),
        };
        let projects = vec![
            p(1, "Website Redesign", "Acme"),
            p(2, "Mobile App", "Globex"),
            p(3, "Intranet", "Initech"),
        ];
        let mut index = FuzzyIndex::projects(&projects);
        let mut out = Vec::new();
        index.search("globex", &mut out);
        assert_eq!(out[0].index, 1);
        index.search("acme web", &mut out);
        assert_eq!(out.iter().map(|h| h.index).collect::<Vec<_>>(), vec![0]);
    }

    #[test]
    fn labels_match_fuzzily() {
        let mut index = FuzzyIndex::labels(["Stop Timer", "Review Time…", "Settings…"]);
        let mut out = Vec::new();
        index.search("", &mut out);
        assert_eq!(out.iter().map(|h| h.index).collect::<Vec<_>>(), vec![0, 1, 2]);
        index.search("sett", &mut out);
        assert_eq!(out.iter().map(|h| h.index).collect::<Vec<_>>(), vec![2]);
        index.search("rvw", &mut out);
        assert_eq!(out[0].index, 1);
    }
}
