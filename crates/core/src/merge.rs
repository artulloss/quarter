//! Which entries may be merged: work on one task that was fragmented by
//! stopping and restarting the timer, not separate sessions that happen to
//! share a task.

use crate::{HOUR, Millis, RoundingPolicy, TaskId, align_start};

/// The rounding settings that decide whether two entries belong together.
#[derive(Clone, Copy)]
pub struct MergeRule<'a> {
    pub rounding: RoundingPolicy,
    /// Start alignment; `0` = starts are not rounded.
    pub align_ms: Millis,
    /// Local UTC offset at a time, for aligning starts.
    pub utc_offset_ms: &'a dyn Fn(Millis) -> Millis,
}

/// What the rule looks at in an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergeCandidate {
    pub id: i64,
    pub task_id: TaskId,
    pub started_at: Millis,
    pub ended_at: Millis,
    /// Must not change (e.g. being submitted): never merged, and ends a run.
    pub locked: bool,
}

impl MergeRule<'_> {
    /// Start and end once the start is aligned and the duration rounded.
    fn rounded(&self, c: &MergeCandidate) -> (Millis, Millis) {
        let offset = (self.utc_offset_ms)(c.started_at);
        let start = align_start(c.started_at, self.align_ms, offset);
        (start, start + self.rounding.apply(c.ended_at - c.started_at))
    }

    /// Splits `entries` into maximal runs that may be merged, as indices into
    /// `entries`, oldest first. A run holds consecutive entries of one task,
    /// each starting at most half a rounding interval after the end of those
    /// before it, by either the rounded or the tracked times (rounding down
    /// can push apart entries tracked back to back). Locked entries are in no
    /// run.
    pub fn runs(&self, entries: &[MergeCandidate]) -> Vec<Vec<usize>> {
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_by_key(|&i| (entries[i].started_at, entries[i].id));
        let mut out: Vec<Vec<usize>> = Vec::new();
        // Task, latest rounded end and latest tracked end of the open run.
        let mut open: Option<(TaskId, Millis, Millis)> = None;
        for i in order {
            let e = &entries[i];
            if e.locked {
                open = None;
                continue;
            }
            let (start, end) = self.rounded(e);
            match (open, out.last_mut()) {
                (Some((task, run_end, tracked_end)), Some(run))
                    if task == e.task_id
                        && (self.close_enough(start - run_end)
                            || self.close_enough(e.started_at - tracked_end)) =>
                {
                    run.push(i);
                    open = Some((task, run_end.max(end), tracked_end.max(e.ended_at)));
                }
                _ => {
                    out.push(vec![i]);
                    open = Some((e.task_id, end, e.ended_at));
                }
            }
        }
        out
    }

    /// Whether two consecutive entries of one project, as tracked
    /// `(start, end)`, are billed as one: rounding up would charge an interval
    /// for each although together they fit in one. Not across local midnight,
    /// so time stays on its day.
    pub fn consolidates(&self, prev: (Millis, Millis), next: (Millis, Millis)) -> bool {
        let day = |ts: Millis| (ts + (self.utc_offset_ms)(ts)).div_euclid(24 * HOUR);
        let gap = next.0 - prev.1;
        self.rounding.rounds_up()
            && (prev.1 - prev.0) + (next.1 - next.0) <= self.rounding.increment_ms
            && gap >= 0
            && self.close_enough(gap)
            && day(prev.0) == day(next.0)
    }

    /// `gap` is negative for overlapping entries.
    fn close_enough(&self, gap: Millis) -> bool {
        gap.saturating_mul(2) <= self.rounding.increment_ms.max(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MINUTE, RoundingMode, SECOND};

    const A: TaskId = TaskId(1);
    const B: TaskId = TaskId(2);
    const UP_15: RoundingPolicy =
        RoundingPolicy { increment_ms: 15 * MINUTE, mode: RoundingMode::Up };

    /// `from`/`to` are minutes after 9:00 (UTC).
    fn entry(id: i64, task: TaskId, from: i64, to: i64) -> MergeCandidate {
        let nine = 9 * HOUR;
        MergeCandidate {
            id,
            task_id: task,
            started_at: nine + from * MINUTE,
            ended_at: nine + to * MINUTE,
            locked: false,
        }
    }

    fn runs(rounding: RoundingPolicy, align: i64, es: &[MergeCandidate]) -> Vec<Vec<i64>> {
        MergeRule { rounding, align_ms: align * MINUTE, utc_offset_ms: &|_| 0 }
            .runs(es)
            .into_iter()
            .map(|r| r.into_iter().map(|i| es[i].id).collect())
            .collect()
    }

    #[test]
    fn rounded_ranges_that_touch_are_one_run() {
        // 9:00–9:07 and 9:22–9:30 become 9:00–9:15 and 9:15–9:30.
        let es = [entry(1, A, 0, 7), entry(2, A, 22, 30)];
        assert_eq!(runs(UP_15, 15, &es), vec![vec![1, 2]]);
    }

    #[test]
    fn separate_sessions_of_a_task_are_not_merged() {
        let es = [entry(1, A, 0, 7), entry(2, A, 120, 150)];
        assert_eq!(runs(UP_15, 15, &es), vec![vec![1], vec![2]]);
        assert_eq!(runs(UP_15, 0, &es), vec![vec![1], vec![2]]);
    }

    #[test]
    fn gap_may_be_up_to_half_the_interval() {
        // The first entry ends at 9:15 rounded; half of 15 min is 7:30.
        let mut es = [entry(1, A, 0, 7), entry(2, A, 22, 30)];
        es[1].started_at += 30 * SECOND;
        assert_eq!(runs(UP_15, 0, &es), vec![vec![1, 2]]);
        es[1].started_at += 1;
        assert_eq!(runs(UP_15, 0, &es), vec![vec![1], vec![2]]);
    }

    #[test]
    fn start_alignment_counts() {
        let es = [entry(1, A, 0, 30), entry(2, A, 40, 50)];
        assert_eq!(runs(UP_15, 0, &es), vec![vec![1], vec![2]], "10 min gap as tracked");
        assert_eq!(runs(UP_15, 30, &es), vec![vec![1, 2]], "aligned to 9:30");
        // Alignment follows the local clock (UTC+5:45 puts 9:40 on 15:25).
        let rule = MergeRule {
            rounding: UP_15,
            align_ms: 30 * MINUTE,
            utc_offset_ms: &|_| 5 * HOUR + 45 * MINUTE,
        };
        assert_eq!(rule.rounded(&es[1]).0, 9 * HOUR + 45 * MINUTE);
    }

    #[test]
    fn rounding_mode_counts() {
        let down = RoundingPolicy { mode: RoundingMode::Down, ..UP_15 };
        let es = [entry(1, A, 0, 25), entry(2, A, 35, 45)];
        assert_eq!(runs(UP_15, 0, &es), vec![vec![1, 2]], "ends 9:30");
        assert_eq!(runs(down, 0, &es), vec![vec![1], vec![2]], "ends 9:15");
    }

    #[test]
    fn a_short_tracked_pause_merges_even_if_rounding_widens_it() {
        // 9:00–9:07 rounds to nothing and 9:08 aligns to 9:10: 10 min apart.
        let nearest = RoundingPolicy { mode: RoundingMode::Nearest, ..UP_15 };
        let mut es = [entry(1, A, 0, 7), entry(2, A, 8, 30)];
        assert_eq!(runs(nearest, 5, &es), vec![vec![1, 2]]);
        // The same limit applies: 7:30 after 9:07, and no more.
        es[1].started_at = es[0].ended_at + 7 * MINUTE + 30 * SECOND;
        assert_eq!(runs(nearest, 5, &es), vec![vec![1, 2]]);
        es[1].started_at += 1;
        assert_eq!(runs(nearest, 5, &es), vec![vec![1], vec![2]]);
        // Another task in between still separates them.
        let es = [entry(1, A, 0, 7), entry(2, B, 7, 8), entry(3, A, 8, 30)];
        assert_eq!(runs(nearest, 5, &es), vec![vec![1], vec![2], vec![3]]);
    }

    #[test]
    fn overlaps_merge_and_the_latest_end_counts() {
        // 2 lies inside 1; 3 follows 1, not 2.
        let es = [entry(1, A, 0, 60), entry(2, A, 5, 10), entry(3, A, 62, 75)];
        assert_eq!(runs(UP_15, 0, &es), vec![vec![1, 2, 3]]);
    }

    #[test]
    fn without_rounding_entries_must_touch() {
        let off = RoundingPolicy { increment_ms: 0, mode: RoundingMode::Nearest };
        let es = [entry(1, A, 0, 10), entry(2, A, 10, 20), entry(3, A, 21, 30)];
        assert_eq!(runs(off, 0, &es), vec![vec![1, 2], vec![3]]);
    }

    #[test]
    fn short_entries_consolidate_within_one_interval() {
        let rule = |rounding| MergeRule { rounding, align_ms: 0, utc_offset_ms: &|_| 0 };
        let span = |from: i64, to: i64| (9 * HOUR + from * MINUTE, 9 * HOUR + to * MINUTE);
        let up = rule(UP_15);
        assert!(up.consolidates(span(0, 6), span(6, 13)));
        assert!(up.consolidates(span(0, 6), span(6, 15)), "exactly one interval");
        assert!(!up.consolidates(span(0, 6), span(6, 16)));
        // The gap is not billed, but separate sessions stay separate.
        assert!(up.consolidates(span(0, 6), span(13, 20)));
        assert!(!up.consolidates(span(0, 6), span(14, 20)));
        assert!(!up.consolidates(span(0, 6), span(5, 10)), "overlap");
        // The interval is the configured one.
        let up_6 = rule(RoundingPolicy::minutes(6, RoundingMode::Up));
        assert!(up_6.consolidates(span(0, 2), span(2, 6)));
        assert!(!up_6.consolidates(span(0, 6), span(6, 13)));
        for off in [
            RoundingPolicy::minutes(15, RoundingMode::Nearest),
            RoundingPolicy::minutes(15, RoundingMode::Down),
            RoundingPolicy::minutes(0, RoundingMode::Up),
        ] {
            assert!(!rule(off).consolidates(span(0, 6), span(6, 13)));
        }
    }

    #[test]
    fn short_entries_stay_on_their_local_day() {
        let (a, b) = ((9 * HOUR - 6 * MINUTE, 9 * HOUR), (9 * HOUR, 9 * HOUR + 5 * MINUTE));
        let rule = |utc_offset_ms| MergeRule { rounding: UP_15, align_ms: 0, utc_offset_ms };
        assert!(rule(&|_| 0).consolidates(a, b));
        assert!(!rule(&|_| -9 * HOUR).consolidates(a, b), "9:00 UTC is local midnight");
    }

    #[test]
    fn never_across_another_task_or_a_locked_entry() {
        // Unordered input; 1 and 3 touch once rounded, 2 is in between.
        let es = [entry(3, A, 10, 20), entry(1, A, 0, 5), entry(2, B, 5, 10)];
        assert_eq!(runs(UP_15, 15, &es), vec![vec![1], vec![2], vec![3]]);
        let mut es = [entry(1, A, 0, 5), entry(2, A, 5, 10), entry(3, A, 10, 20)];
        es[1].locked = true;
        assert_eq!(runs(UP_15, 15, &es), vec![vec![1], vec![3]]);
    }
}
