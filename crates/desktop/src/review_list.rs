//! Review Time list layout: sessions grouped under a header per local day,
//! and the run of consecutive same-task drafts that `M` merges.

use quarter_core::Millis;
use quarter_storage::{SessionRecord, SubmitStatus};

/// Summary shown in a day's header.
#[derive(Clone, Debug, PartialEq)]
pub struct DayHeader {
    /// Local midnight of the day.
    pub day: Millis,
    pub actual_ms: Millis,
    pub billable_ms: Millis,
    /// Unsubmitted entries with billable time.
    pub drafts: usize,
    /// Entries that belong to a mergeable run (two or more).
    pub mergeable: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Header(DayHeader),
    /// Index into the sessions slice.
    Session(usize),
}

/// `sessions` newest-first (as loaded). A header precedes each day's sessions.
pub fn group_by_day(sessions: &[SessionRecord], day_of: impl Fn(Millis) -> Millis) -> Vec<Item> {
    let mut items = Vec::with_capacity(sessions.len() + 8);
    let mut ix = 0;
    while ix < sessions.len() {
        let day = day_of(sessions[ix].started_at);
        let end = sessions[ix..]
            .iter()
            .position(|s| day_of(s.started_at) != day)
            .map_or(sessions.len(), |n| ix + n);
        let group = &sessions[ix..end];
        let counted = group.iter().filter(|s| !s.status.gone());
        items.push(Item::Header(DayHeader {
            day,
            actual_ms: counted.clone().map(|s| s.actual_ms).sum(),
            billable_ms: counted.filter(|s| s.billable).map(|s| s.billable_ms).sum(),
            drafts: group.iter().filter(|s| s.status.to_submit() && s.billable_ms > 0).count(),
            mergeable: runs(group).into_iter().filter(|r| r.len() >= 2).map(|r| r.len()).sum(),
        }));
        items.extend((ix..end).map(Item::Session));
        ix = end;
    }
    items
}

/// Ids (oldest first) of the run containing `selected`; fewer than two means
/// there is nothing to merge.
pub fn merge_run(
    sessions: &[SessionRecord],
    selected: i64,
    day_of: impl Fn(Millis) -> Millis,
) -> Vec<i64> {
    let Some(sel) = sessions.iter().find(|s| s.id == selected) else { return Vec::new() };
    let day = day_of(sel.started_at);
    let same_day: Vec<SessionRecord> =
        sessions.iter().filter(|s| day_of(s.started_at) == day).cloned().collect();
    runs(&same_day).into_iter().find(|r| r.contains(&selected)).unwrap_or_else(|| vec![selected])
}

/// Drafts, and sent entries without a pending request (merging those
/// updates one remote entry and deletes the others).
fn mergeable(status: SubmitStatus) -> bool {
    matches!(
        status,
        SubmitStatus::Draft
            | SubmitStatus::Failed
            | SubmitStatus::Sent
            | SubmitStatus::Edited
            | SubmitStatus::UpdateFailed
    )
}

/// Maximal runs (ids, oldest first) of consecutive same-task mergeable
/// entries among one day's sessions. Discarded and superseded entries are
/// ignored; any other entry ends a run.
fn runs(day: &[SessionRecord]) -> Vec<Vec<i64>> {
    let mut live: Vec<&SessionRecord> = day
        .iter()
        .filter(|s| !matches!(s.status, SubmitStatus::Discarded | SubmitStatus::Superseded))
        .collect();
    live.sort_by_key(|s| (s.started_at, s.id));
    let mut out: Vec<Vec<i64>> = Vec::new();
    let mut prev: Option<&SessionRecord> = None;
    for s in live {
        if !mergeable(s.status) {
            prev = None;
            continue;
        }
        match (prev, out.last_mut()) {
            (Some(p), Some(run)) if p.task_id == s.task_id => run.push(s.id),
            _ => out.push(vec![s.id]),
        }
        prev = Some(s);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use quarter_core::TaskId;

    const MIN: Millis = 60_000;
    const DAY: Millis = 24 * 60 * MIN;
    const D0: Millis = 20_000 * DAY;
    const D1: Millis = D0 + DAY;

    fn day_of(t: Millis) -> Millis {
        t - t.rem_euclid(DAY)
    }

    /// A one-minute session starting at `start`.
    fn s(id: i64, task: u32, start: Millis, status: SubmitStatus) -> SessionRecord {
        SessionRecord {
            id,
            task_id: TaskId(task),
            provider: String::new(),
            task_name: String::new(),
            project: String::new(),
            client: String::new(),
            started_at: start,
            ended_at: start + MIN,
            submit_start: start,
            actual_ms: MIN,
            rounded_ms: 15 * MIN,
            billable_ms: 15 * MIN,
            edited: false,
            billable: true,
            note: String::new(),
            status,
            error: None,
            remote_id: None,
            end_reason: None,
            from_edit: false,
            remote_values: None,
        }
    }

    /// Newest first, as the store loads them.
    fn newest_first(mut v: Vec<SessionRecord>) -> Vec<SessionRecord> {
        v.sort_by_key(|s| std::cmp::Reverse(s.started_at));
        v
    }

    fn header_days(items: &[Item]) -> Vec<Millis> {
        items
            .iter()
            .filter_map(|i| match i {
                Item::Header(h) => Some(h.day),
                Item::Session(_) => None,
            })
            .collect()
    }

    use SubmitStatus::{Discarded, Draft, Queued, Sent};

    #[test]
    fn groups_newest_first_with_header_per_day() {
        let v = newest_first(vec![
            s(1, 1, D1 + 600 * MIN, Draft),
            s(2, 1, D1 + 540 * MIN, Draft),
            s(3, 1, D0 + 1439 * MIN, Draft),
        ]);
        let items = group_by_day(&v, day_of);
        assert_eq!(items.len(), 5);
        assert!(matches!(&items[0], Item::Header(h) if h.day == D1));
        assert_eq!(items[1], Item::Session(0));
        assert_eq!(items[2], Item::Session(1));
        assert!(matches!(&items[3], Item::Header(h) if h.day == D0));
        assert_eq!(items[4], Item::Session(2));
    }

    #[test]
    fn midnight_splits_days() {
        let v = newest_first(vec![s(1, 1, D0 + 1439 * MIN, Draft), s(2, 1, D1 + MIN, Draft)]);
        assert_eq!(header_days(&group_by_day(&v, day_of)), vec![D1, D0]);
    }

    #[test]
    fn header_totals_skip_discarded_and_count_drafts() {
        let mut zero = s(4, 3, D0 + 40 * MIN, Draft);
        zero.billable_ms = 0;
        let v = newest_first(vec![
            s(1, 1, D0 + 10 * MIN, Draft),
            s(2, 2, D0 + 20 * MIN, Sent),
            s(3, 1, D0 + 30 * MIN, Discarded),
            zero,
        ]);
        let Item::Header(h) = &group_by_day(&v, day_of)[0] else { panic!("no header") };
        assert_eq!(h.actual_ms, 3 * MIN);
        assert_eq!(h.billable_ms, 30 * MIN);
        assert_eq!(h.drafts, 1);
    }

    #[test]
    fn run_joins_adjacent_same_task_drafts() {
        let v = newest_first(vec![
            s(1, 1, D0 + 10 * MIN, Draft),
            s(2, 1, D0 + 20 * MIN, Draft),
            s(3, 1, D0 + 30 * MIN, Draft),
        ]);
        assert_eq!(merge_run(&v, 2, day_of), vec![1, 2, 3]);
    }

    #[test]
    fn run_skips_discarded_between() {
        let v = newest_first(vec![
            s(1, 1, D0 + 10 * MIN, Draft),
            s(2, 2, D0 + 20 * MIN, Discarded),
            s(3, 1, D0 + 30 * MIN, Draft),
        ]);
        assert_eq!(merge_run(&v, 3, day_of), vec![1, 3]);
    }

    #[test]
    fn run_breaks_on_pending_request_or_other_task() {
        let queued_between = newest_first(vec![
            s(1, 1, D0 + 10 * MIN, Draft),
            s(2, 1, D0 + 20 * MIN, Queued),
            s(3, 1, D0 + 30 * MIN, Draft),
        ]);
        assert_eq!(merge_run(&queued_between, 3, day_of), vec![3]);
        let other_task = newest_first(vec![
            s(1, 1, D0 + 10 * MIN, Draft),
            s(2, 2, D0 + 20 * MIN, Draft),
            s(3, 1, D0 + 30 * MIN, Draft),
        ]);
        assert_eq!(merge_run(&other_task, 1, day_of), vec![1]);
    }

    #[test]
    fn run_never_crosses_days() {
        let v = newest_first(vec![s(1, 1, D0 + 1439 * MIN, Draft), s(2, 1, D1 + MIN, Draft)]);
        assert_eq!(merge_run(&v, 2, day_of), vec![2]);
    }

    #[test]
    fn locked_selection_has_no_run() {
        let v = newest_first(vec![s(1, 1, D0 + 10 * MIN, Draft), s(2, 1, D0 + 20 * MIN, Queued)]);
        assert!(merge_run(&v, 2, day_of).len() < 2);
    }

    #[test]
    fn sent_entries_merge_with_drafts() {
        let v = newest_first(vec![s(1, 1, D0 + 10 * MIN, Sent), s(2, 1, D0 + 20 * MIN, Draft)]);
        assert_eq!(merge_run(&v, 2, day_of), vec![1, 2]);
    }

    #[test]
    fn header_counts_mergeable() {
        let v = newest_first(vec![
            s(1, 1, D0 + 10 * MIN, Draft),
            s(2, 1, D0 + 20 * MIN, Draft),
            s(3, 2, D0 + 30 * MIN, Draft),
        ]);
        let Item::Header(h) = &group_by_day(&v, day_of)[0] else { panic!("no header") };
        assert_eq!(h.mergeable, 2);
    }
}
