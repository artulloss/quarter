//! Natural-language time edits, made safe.
//!
//! The AI never touches the database. It proposes a list of [`Op`]s (parsed
//! from JSON by [`parse_proposal`]); [`plan`] validates them against the
//! entries of the day, or week, under review and computes the result
//! deterministically. The app shows that
//! result as a preview and, once approved, storage applies it: every entry
//! that changes is *superseded* (kept, hidden, restorable) and replaced by new
//! rows, so the original tracking data is never modified or lost and an edit
//! can always be undone.
//!
//! The AI's times are local wall-clock `HH:MM` on a day ([`OnClock`]), which
//! [`plan`] turns into moments on that day; durations are whole minutes. Pieces
//! are always contiguous (`end = start + actual`), so a merged entry starts
//! where the first one started and lasts as long as the merged entries
//! together.

use std::collections::{BTreeSet, HashSet};

use serde_json::Value;

use crate::{Clock, HOUR, MINUTE, MergeCandidate, MergeRule, Millis, SECOND, Span, TaskId, format};

/// Pieces shorter than this are dropped (same floor as the tracker's
/// minimum session length).
pub const MIN_PIECE: Millis = 5 * SECOND;

/// One entry on the day under review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: i64,
    pub task_id: TaskId,
    pub started_at: Millis,
    pub ended_at: Millis,
    pub billable_ms: Millis,
    /// The billable time was set by hand.
    pub edited: bool,
    /// Start and end were set by hand: what comes of it is not rounded.
    pub placed: bool,
    pub note: String,
    /// Logged as billable.
    pub billable: bool,
    /// A request for it is in flight or queued: must not change. (Entries
    /// already at the provider can change; storage turns that into updates
    /// and deletions of the remote entries.)
    pub locked: bool,
    /// Already at the provider (sent), so replacing it updates or deletes
    /// the remote entry.
    pub remote: bool,
}

/// A time as the AI gives it: what the clock shows on a day. Only [`plan`]
/// turns it into a moment, so that each is taken on its own day, also across a
/// clock change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OnClock {
    /// Day number (days since 1970-01-01); `None` = not said.
    pub day: Option<i64>,
    /// Since that day's midnight, as the clock shows it.
    pub face: Millis,
}

/// What an operation's times can be: moments, or [`OnClock`].
pub trait OpTime: Copy {
    /// The moment meant. `entry_day` is the day the entry the operation is
    /// about is on; `None` if it isn't about one.
    fn moment(self, ctx: &Context<'_>, entry_day: Option<i64>) -> Result<Millis, String>;
}

impl OpTime for Millis {
    fn moment(self, _: &Context<'_>, _: Option<i64>) -> Result<Millis, String> {
        Ok(self)
    }
}

impl Context<'_> {
    /// `day`, if it is among those under review.
    fn reviewed(&self, day: i64) -> Result<i64, String> {
        let first = self.day_of(self.day_start);
        if (first..first + i64::from(self.days)).contains(&day) {
            return Ok(day);
        }
        let date = format::day_label(day);
        Err(match self.days {
            1 => format!("{date} is not the day under review"),
            _ => format!("{date} is outside the week under review"),
        })
    }
}

impl OpTime for OnClock {
    fn moment(self, ctx: &Context<'_>, entry_day: Option<i64>) -> Result<Millis, String> {
        let first = ctx.day_of(ctx.day_start);
        let day = match self.day {
            Some(d) => ctx.reviewed(d)?,
            None if ctx.days == 1 => first,
            None => entry_day.ok_or("give the \"date\": the week has several days")?,
        };
        let clock = Clock { utc_offset_ms: ctx.merge.utc_offset_ms };
        let midnight = if day == first {
            ctx.day_start
        } else {
            // From midday, which no clock change moves to another day.
            let noon = day * 24 * HOUR + 12 * HOUR;
            clock.midnight(noon - (ctx.merge.utc_offset_ms)(noon))
        };
        Ok(clock.at(midnight, self.face))
    }
}

/// How an operation names a task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskRef {
    Id(TaskId),
    /// Free text, resolved by the app (fuzzy search over the task catalog).
    Query(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op<T = Millis> {
    /// Remove a time range from whatever overlaps it (a break, lunch,
    /// "carve out 15 minutes"). `entries` limits it to those entries.
    RemoveRange {
        start: T,
        end: T,
        entries: Vec<i64>,
    },
    /// Reassign a time range to another task.
    MoveRange {
        start: T,
        end: T,
        entries: Vec<i64>,
        task: TaskRef,
        note: Option<String>,
    },
    /// Add time that was not tracked. Must not overlap other entries.
    Add {
        start: T,
        end: T,
        task: TaskRef,
        note: String,
    },
    /// Split an entry in two at `at`.
    Split {
        entry: i64,
        at: T,
    },
    /// Combine consecutive entries of the same task into one; [`MergeRule`]
    /// says how close together they must be.
    Merge {
        entries: Vec<i64>,
        note: Option<String>,
    },
    /// Change when an entry started and ended. It stays the same entry, so one
    /// already at the provider is updated there.
    SetTimes {
        entry: i64,
        start: T,
        end: T,
    },
    SetNote {
        entry: i64,
        note: String,
    },
    SetBillable {
        entry: i64,
        minutes: i64,
    },
    SetTask {
        entry: i64,
        task: TaskRef,
    },
    Remove {
        entry: i64,
    },
    /// An operation without times that names a date all the same, which has to
    /// fit: [`plan`] checks it.
    Dated {
        day: i64,
        op: Box<Op<T>>,
    },
}

impl<T: OpTime> Op<T> {
    /// The entry it is about: for a merge, the first one named.
    fn entry(&self) -> Option<i64> {
        match self {
            Op::Split { entry, .. }
            | Op::SetTimes { entry, .. }
            | Op::SetNote { entry, .. }
            | Op::SetBillable { entry, .. }
            | Op::SetTask { entry, .. }
            | Op::Remove { entry } => Some(*entry),
            Op::Merge { entries, .. } => entries.first().copied(),
            Op::Dated { op, .. } => op.entry(),
            Op::RemoveRange { .. } | Op::MoveRange { .. } | Op::Add { .. } => None,
        }
    }

    /// The operation with its times as moments, and no date left on it.
    /// `entry_day` is the day its [`Self::entry`] is on; `None` if it has none,
    /// or it is unknown.
    fn resolve(&self, ctx: &Context<'_>, entry_day: Option<i64>) -> Result<Op, String> {
        // An unknown entry is left for `apply` to say.
        let fallback = self.entry().map(|_| ctx.day_of(ctx.day_start));
        let at = |t: &T| t.moment(ctx, entry_day.or(fallback));
        Ok(match self {
            Op::RemoveRange { start, end, entries } => {
                Op::RemoveRange { start: at(start)?, end: at(end)?, entries: entries.clone() }
            }
            Op::MoveRange { start, end, entries, task, note } => Op::MoveRange {
                start: at(start)?,
                end: at(end)?,
                entries: entries.clone(),
                task: task.clone(),
                note: note.clone(),
            },
            Op::Add { start, end, task, note } => {
                Op::Add { start: at(start)?, end: at(end)?, task: task.clone(), note: note.clone() }
            }
            Op::Split { entry, at: t } => Op::Split { entry: *entry, at: at(t)? },
            Op::Merge { entries, note } => {
                Op::Merge { entries: entries.clone(), note: note.clone() }
            }
            Op::SetTimes { entry, start, end } => {
                Op::SetTimes { entry: *entry, start: at(start)?, end: at(end)? }
            }
            Op::SetNote { entry, note } => Op::SetNote { entry: *entry, note: note.clone() },
            Op::SetBillable { entry, minutes } => {
                Op::SetBillable { entry: *entry, minutes: *minutes }
            }
            Op::SetTask { entry, task } => Op::SetTask { entry: *entry, task: task.clone() },
            Op::Remove { entry } => Op::Remove { entry: *entry },
            Op::Dated { day, op } => {
                let day = ctx.reviewed(*day)?;
                // A merge's entries are on one day, so the first one tells.
                if let (Some(entry), Some(on)) = (op.entry(), entry_day)
                    && on != day
                {
                    return Err(format!(
                        "entry {entry} is on {}, not {}",
                        format::day_label(on),
                        format::day_label(day)
                    ));
                }
                return op.resolve(ctx, entry_day);
            }
        })
    }
}

impl Op {
    /// The first moment it names, if it names one.
    fn time(&self) -> Option<Millis> {
        match self {
            Op::RemoveRange { start, .. }
            | Op::MoveRange { start, .. }
            | Op::Add { start, .. }
            | Op::SetTimes { start, .. } => Some(*start),
            Op::Split { at, .. } => Some(*at),
            _ => None,
        }
    }
}

/// What the edit is evaluated against.
pub struct Context<'a> {
    pub entries: &'a [Entry],
    /// The time of live entries outside what is under review that an edit of it
    /// could run into. It only keeps that time from being taken.
    pub neighbours: &'a [Span],
    /// Local midnight of the first day under review, as UTC millis.
    pub day_start: Millis,
    /// How many days are under review: 1, or 7 for a week.
    pub days: u8,
    /// A running session (task, start) — its time cannot be edited.
    pub running: Option<(TaskId, Millis)>,
    /// Write times in error messages as `2:05 PM` rather than `14:05`.
    pub twelve_hour: bool,
    /// Which entries may be merged.
    pub merge: MergeRule<'a>,
    /// Resolves [`TaskRef`]s; `None` = no such task.
    pub resolve: &'a dyn Fn(&TaskRef) -> Option<TaskId>,
}

impl Context<'_> {
    /// Day number of the local day `t` is on.
    fn day_of(&self, t: Millis) -> i64 {
        (t + (self.merge.utc_offset_ms)(t)).div_euclid(24 * HOUR)
    }
}

/// A session the edit creates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewEntry {
    pub task_id: TaskId,
    pub started_at: Millis,
    pub ended_at: Millis,
    pub note: String,
    /// Billable override; `None` = round the new duration automatically.
    pub billable_ms: Option<Millis>,
    /// All of it comes from entries whose times were set by hand: these times
    /// are kept as they are.
    pub placed: bool,
    /// Ids of the entries this piece came from.
    pub sources: Vec<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowChange {
    Unchanged,
    /// Created by the edit (split, moved, merged, added or retouched).
    New,
    /// An existing entry the edit removes or replaces.
    Removed,
}

/// What a preview row does at the provider once submitted. Only set when
/// the edit replaces entries that are already there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteEffect {
    /// A new row that takes over a remote entry: it is updated.
    Update,
    /// A new row logged as a new remote entry.
    Log,
    /// A removed row whose remote entry is deleted.
    Delete,
}

/// One line of the preview, sorted by start time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewRow {
    pub change: RowChange,
    pub task_id: TaskId,
    pub started_at: Millis,
    pub ended_at: Millis,
    /// Billable override, if any (otherwise rounding applies).
    pub billable_ms: Option<Millis>,
    pub note: String,
    /// Existing entry id (unchanged and removed rows).
    pub id: Option<i64>,
    pub remote: Option<RemoteEffect>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Plan {
    /// Entries to supersede.
    pub superseded: Vec<i64>,
    pub created: Vec<NewEntry>,
    pub preview: Vec<PreviewRow>,
    /// The superseded entries the plan treats as already at the provider.
    /// Applying is refused if that changed meanwhile, so the result always
    /// matches the preview.
    pub remote: Vec<i64>,
    /// The superseded entries as they were when planned: see [`Plan::stale`].
    pub sources: Vec<Entry>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.superseded.is_empty() && self.created.is_empty()
    }

    /// Whether an entry it replaces changed since it was planned, or is gone,
    /// so that applying would overwrite that. `now` looks an entry up by id.
    pub fn stale(&self, now: impl Fn(i64) -> Option<Entry>) -> bool {
        stale(&self.sources, now)
    }

    /// The first of `others`, live entries it doesn't replace, that overlaps
    /// time it newly takes up. Time that the replaced entries had is not new.
    pub fn in_the_way(&self, others: &[Span]) -> Option<Span> {
        let had = times_of(self.sources.iter());
        others
            .iter()
            .copied()
            .find(|o| self.created.iter().any(|c| takes_of(&had, *o, c.started_at, c.ended_at)))
    }
}

/// The times of `entries`, earliest first.
fn times_of<'a>(entries: impl Iterator<Item = &'a Entry>) -> Vec<(Millis, Millis)> {
    let mut times: Vec<_> = entries.map(|e| (e.started_at, e.ended_at)).collect();
    times.sort_unstable();
    times
}

/// Whether `from`..`to` takes time of `other` that `had` ([`times_of`] the
/// entries it comes from) didn't: an overlap there already was is no new one.
fn takes_of(had: &[(Millis, Millis)], other: Span, from: Millis, to: Millis) -> bool {
    let (from, to) = (from.max(other.start), to.min(other.end()));
    let reached = had.iter().fold(from, |at, &(s, e)| if s <= at { at.max(e) } else { at });
    from < to && reached < to
}

/// Whether an entry of `was` changed since, or is gone. `now` looks one up by
/// id. What storage checks itself (`locked`, `remote`) doesn't count.
pub fn stale(was: &[Entry], now: impl Fn(i64) -> Option<Entry>) -> bool {
    was.iter().any(|was| {
        now(was.id).is_none_or(|e| Entry { locked: was.locked, remote: was.remote, ..e } != *was)
    })
}

/// Which new piece takes over each replaced remote entry: for every
/// `created` piece, the index into `remote` (`(entry id, task)`) it takes
/// over. Each remote entry goes to the earliest piece of the same task that
/// came from it; one with no such piece (merged away, moved to another task,
/// removed) has to be deleted. Storage applies exactly this mapping.
pub fn heirs(created: &[NewEntry], remote: &[(i64, TaskId)]) -> Vec<Option<usize>> {
    let mut heir: Vec<Option<usize>> = vec![None; created.len()];
    for (r, (id, task)) in remote.iter().enumerate() {
        let take = created
            .iter()
            .enumerate()
            .position(|(i, e)| heir[i].is_none() && e.task_id == *task && e.sources.contains(id));
        if let Some(i) = take {
            heir[i] = Some(r);
        }
    }
    heir
}

/// Working copy of one entry (or part of one) while operations apply.
#[derive(Clone, Debug)]
struct Piece {
    sources: Vec<i64>,
    task_id: TaskId,
    start: Millis,
    end: Millis,
    note: String,
    billable: Option<Millis>,
    /// All of it comes from entries whose times were set by hand.
    placed: bool,
    changed: bool,
    locked: bool,
}

/// Validates `ops` and computes the result. Operations apply in order; an
/// entry id refers to everything that entry has become so far (both halves
/// after a split, the merged entry after a merge). All problems are reported
/// together, each prefixed with the operation number, and with the day when
/// several are under review.
pub fn plan<T: OpTime>(ctx: &Context<'_>, ops: &[Op<T>]) -> Result<Plan, Vec<String>> {
    let mut pieces: Vec<Piece> = ctx
        .entries
        .iter()
        .map(|e| Piece {
            sources: vec![e.id],
            task_id: e.task_id,
            start: e.started_at,
            end: e.ended_at,
            note: e.note.clone(),
            billable: e.edited.then_some(e.billable_ms),
            placed: e.placed,
            changed: false,
            locked: e.locked,
        })
        .collect();
    let mut errors = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        // Where the entry it is about is by now.
        let entry_day = op.entry().and_then(|id| {
            let of_entry = pieces.iter().filter(|p| p.sources.contains(&id)).map(|p| p.start);
            of_entry.min().map(|t| ctx.day_of(t))
        });
        let done = op.resolve(ctx, entry_day).and_then(|op| {
            let unknown = op.entry().is_some() && entry_day.is_none();
            let day = op.time().filter(|_| !unknown).map(|t| ctx.day_of(t)).or(entry_day);
            apply(ctx, &mut pieces, &op, day).map_err(|e| match day {
                Some(d) if ctx.days > 1 => format!("{}: {e}", format::day_label(d)),
                _ => e,
            })
        });
        if let Err(e) = done {
            errors.push(format!("{}. {e}", i + 1));
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(finish(ctx, pieces))
}

/// `day` is the one the operation is about, if known.
fn apply(
    ctx: &Context<'_>,
    pieces: &mut Vec<Piece>,
    op: &Op,
    day: Option<i64>,
) -> Result<(), String> {
    // As the clock shows it, also after a clock change.
    let offset = ctx.merge.utc_offset_ms;
    let hm = |t: Millis| {
        let face = t - ctx.day_start + offset(t) - offset(ctx.day_start);
        let time = format::time_of_day(face, ctx.twelve_hour);
        // One on another day than the operation's says which.
        match day {
            Some(d) if ctx.days > 1 && ctx.day_of(t) != d => {
                format!("{time} on {}", format::day_label(ctx.day_of(t)))
            }
            _ => time,
        }
    };
    // A neighbour is on a day of its own, so it is named with it.
    let beside = |start: Millis, end: Millis, sources: &[i64]| {
        let had = times_of(ctx.entries.iter().filter(|e| sources.contains(&e.id)));
        let near = ctx.neighbours.iter().find(|n| takes_of(&had, **n, start, end))?;
        let clock = Clock { utc_offset_ms: offset };
        let time = |t| format::time_of_day(clock.face(t), ctx.twelve_hour);
        Some((
            format!("{}–{}", time(near.start), time(near.end())),
            format::day_label(ctx.day_of(near.start)),
        ))
    };
    let valid = |start: Millis, end: Millis| -> Result<(), String> {
        match end <= start {
            true => Err(format!("{}–{} is not a valid range", hm(start), hm(end))),
            false => Ok(()),
        }
    };
    let over_timer = |start: Millis, end: Millis, since: Millis| {
        // Also in a day's edit: the timer may have started on a later day.
        let mut started = hm(since);
        if ctx.days == 1 && day.is_some_and(|d| ctx.day_of(since) != d) {
            started = format!("{started} on {}", format::day_label(ctx.day_of(since)));
        }
        format!(
            "{}–{} overlaps the running timer (started {started}); stop it first",
            hm(start),
            hm(end),
        )
    };
    let check_range = |start: Millis, end: Millis| -> Result<(), String> {
        valid(start, end)?;
        match ctx.running {
            Some((_, since)) if end > since => Err(over_timer(start, end, since)),
            _ => Ok(()),
        }
    };
    let task = |r: &TaskRef| {
        (ctx.resolve)(r).ok_or_else(|| match r {
            TaskRef::Id(id) => format!("unknown task {}", id.0),
            TaskRef::Query(q) => format!("no task matches “{q}”"),
        })
    };
    match op {
        Op::RemoveRange { start, end, entries } | Op::MoveRange { start, end, entries, .. } => {
            check_range(*start, *end)?;
            let target = match op {
                Op::MoveRange { task: r, note, .. } => Some((task(r)?, note.clone())),
                _ => None,
            };
            check_ids(pieces, entries)?;
            // Times in an edit are whole minutes, but entries end on a second:
            // one that ends at 14:01:51 is shown as ending at 14:01. So a time
            // in an entry's last minute means the entry's end; taken literally
            // it would leave the odd seconds behind as an entry of their own.
            let at_end_of = |t: Millis, p: &Piece| {
                t < p.end
                    && (t - ctx.day_start).div_euclid(MINUTE)
                        == (p.end - ctx.day_start).div_euclid(MINUTE)
            };
            let mut hit: Vec<usize> = (0..pieces.len())
                .filter(|&i| {
                    let p = &pieces[i];
                    p.start < *end
                        && p.end > *start
                        && (entries.is_empty() || p.sources.iter().any(|s| entries.contains(s)))
                })
                .collect();
            // A range from an entry's end is about what follows it, if anything.
            let follows = |i: &usize| {
                let p = &pieces[*i];
                !(p.start < *start && at_end_of(*start, p))
            };
            if hit.iter().any(follows) {
                hit.retain(follows);
            }
            if hit.is_empty() {
                return Err(format!("no entry between {} and {}", hm(*start), hm(*end)));
            }
            if let Some(&i) = hit.iter().find(|&&i| pieces[i].locked) {
                return Err(locked_msg(&pieces[i]));
            }
            let mut out = Vec::new();
            for i in hit.iter().rev() {
                let p = pieces.remove(*i);
                let cut_start = p.start.max(*start);
                let cut_end = if at_end_of(*end, &p) { p.end } else { p.end.min(*end) };
                for (s, e) in [(p.start, cut_start), (cut_end, p.end)] {
                    if e - s >= MIN_PIECE {
                        out.push(Piece {
                            start: s,
                            end: e,
                            billable: None,
                            changed: true,
                            ..p.clone()
                        });
                    }
                }
                if let Some((task_id, note)) = &target {
                    out.push(Piece {
                        task_id: *task_id,
                        start: cut_start,
                        end: cut_end,
                        note: note.clone().unwrap_or_else(|| p.note.clone()),
                        billable: None,
                        changed: true,
                        ..p
                    });
                }
            }
            pieces.extend(out);
        }
        Op::Add { start, end, task: r, note } => {
            check_range(*start, *end)?;
            if end - start < MIN_PIECE {
                return Err("entry is too short".into());
            }
            let task_id = task(r)?;
            if let Some(p) = pieces.iter().find(|p| p.start < *end && p.end > *start) {
                return Err(format!(
                    "{}–{} overlaps an entry at {}–{}",
                    hm(*start),
                    hm(*end),
                    hm(p.start),
                    hm(p.end)
                ));
            }
            if let Some((time, on)) = beside(*start, *end, &[]) {
                return Err(format!(
                    "{}–{} overlaps an entry at {time} on {on}",
                    hm(*start),
                    hm(*end)
                ));
            }
            pieces.push(Piece {
                sources: Vec::new(),
                task_id,
                start: *start,
                end: *end,
                note: note.trim().to_string(),
                billable: None,
                placed: false,
                changed: true,
                locked: false,
            });
        }
        Op::Split { entry, at } => {
            let i = unlocked(pieces, *entry)?
                .into_iter()
                .find(|&i| pieces[i].start < *at && pieces[i].end > *at)
                .ok_or_else(|| format!("entry {entry} does not span {}", hm(*at)))?;
            if at - pieces[i].start < MIN_PIECE || pieces[i].end - at < MIN_PIECE {
                return Err(format!("splitting at {} leaves an empty part", hm(*at)));
            }
            let p = pieces.remove(i);
            pieces.push(Piece { end: *at, billable: None, changed: true, ..p.clone() });
            pieces.push(Piece { start: *at, billable: None, changed: true, ..p });
        }
        Op::Merge { entries, note } => {
            let set: BTreeSet<i64> = entries.iter().copied().collect();
            if set.len() < 2 {
                return Err("merge needs at least two entries".into());
            }
            check_ids(pieces, entries)?;
            let hit: Vec<usize> = (0..pieces.len())
                .filter(|&i| pieces[i].sources.iter().any(|s| set.contains(s)))
                .collect();
            if hit.len() < 2 {
                return Err("those entries are already one entry".into());
            }
            if let Some(&i) = hit.iter().find(|&&i| pieces[i].locked) {
                return Err(locked_msg(&pieces[i]));
            }
            let task_id = pieces[hit[0]].task_id;
            if hit.iter().any(|&i| pieces[i].task_id != task_id) {
                return Err(
                    "only entries of the same task can be merged; change the task first".into()
                );
            }
            let first_day = ctx.day_of(pieces[hit[0]].start);
            if ctx.days > 1 && hit.iter().any(|&i| ctx.day_of(pieces[i].start) != first_day) {
                return Err("only entries of the same day can be merged".into());
            }
            check_mergeable(ctx, pieces, &hit)?;
            let mut parts: Vec<Piece> = hit.iter().rev().map(|&i| pieces.remove(i)).collect();
            parts.sort_by_key(|p| p.start);
            let start = parts[0].start;
            let total: Millis = parts.iter().map(|p| p.end - p.start).sum();
            let mut sources: Vec<i64> = parts.iter().flat_map(|p| p.sources.clone()).collect();
            sources.sort_unstable();
            sources.dedup();
            let note = note.clone().unwrap_or_else(|| {
                let mut seen = HashSet::new();
                let notes: Vec<&str> = parts
                    .iter()
                    .map(|p| p.note.trim())
                    .filter(|n| !n.is_empty() && seen.insert(n.to_lowercase()))
                    .collect();
                notes.join("; ")
            });
            let placed = parts.iter().all(|p| p.placed);
            let end = start + total;
            // Contiguous by construction; it must not run into another entry.
            if let Some(p) = pieces.iter().find(|p| p.start < end && p.end > start) {
                let msg = format!(
                    "the merged entry ({}–{}) would overlap the entry at {}",
                    hm(start),
                    hm(end),
                    hm(p.start)
                );
                pieces.extend(parts);
                return Err(msg);
            }
            if let Some((time, on)) = beside(start, end, &sources) {
                let msg = format!(
                    "the merged entry ({}–{}) would overlap the entry at {time} on {on}",
                    hm(start),
                    hm(end)
                );
                pieces.extend(parts);
                return Err(msg);
            }
            pieces.push(Piece {
                sources,
                task_id,
                start,
                end,
                note,
                billable: None,
                placed,
                changed: true,
                locked: false,
            });
        }
        Op::SetTimes { entry, start, end } => {
            valid(*start, *end)?;
            let ix = unlocked(pieces, *entry)?;
            let [i] = ix[..] else {
                return Err(format!("entry {entry} is now several entries; set each separately"));
            };
            // Entries start and end on a second but are shown to the minute: a
            // time in the same minute as a recorded one means that one.
            let same_minute = |a: Millis, b: Millis| {
                (a - ctx.day_start).div_euclid(MINUTE) == (b - ctx.day_start).div_euclid(MINUTE)
            };
            let others = || pieces.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, p)| p);
            let old = &pieces[i];
            let start = if same_minute(*start, old.start) {
                old.start
            } else {
                let mut ends =
                    others().map(|p| p.end).chain(ctx.neighbours.iter().map(|n| n.end()));
                ends.find(|&e| same_minute(*start, e)).unwrap_or(*start)
            };
            let end = if same_minute(*end, old.end) { old.end } else { *end };
            if end - start < MIN_PIECE {
                return Err("entry is too short".into());
            }
            if let Some(p) = others().find(|p| p.start < end && p.end > start) {
                return Err(format!(
                    "{}–{} overlaps an entry at {}–{}",
                    hm(start),
                    hm(end),
                    hm(p.start),
                    hm(p.end)
                ));
            }
            // The timer has no end yet. As beside neighbours, only time the
            // entry didn't have counts.
            if let Some((_, since)) = ctx.running {
                let had = times_of(ctx.entries.iter().filter(|e| old.sources.contains(&e.id)));
                if takes_of(&had, Span::new(since, Millis::MAX / 4), start, end) {
                    return Err(over_timer(start, end, since));
                }
            }
            if let Some((time, on)) = beside(start, end, &old.sources) {
                return Err(format!(
                    "{}–{} overlaps an entry at {time} on {on}",
                    hm(start),
                    hm(end)
                ));
            }
            // Billable time set by hand holds only while the length does.
            let same_length = ((end - start) - (old.end - old.start)).abs() < MINUTE;
            let p = &mut pieces[i];
            (p.start, p.end, p.changed) = (start, end, true);
            if !same_length {
                p.billable = None;
            }
        }
        Op::SetNote { entry, note } => {
            for i in unlocked(pieces, *entry)? {
                pieces[i].note = note.trim().to_string();
                pieces[i].changed = true;
            }
        }
        Op::SetBillable { entry, minutes } => {
            if *minutes < 0 {
                return Err("billable time cannot be negative".into());
            }
            let ix = unlocked(pieces, *entry)?;
            if ix.len() != 1 {
                return Err(format!("entry {entry} is now several entries; set each separately"));
            }
            pieces[ix[0]].billable = Some(minutes * MINUTE);
            pieces[ix[0]].changed = true;
        }
        Op::SetTask { entry, task: r } => {
            let task_id = task(r)?;
            for i in unlocked(pieces, *entry)? {
                pieces[i].task_id = task_id;
                pieces[i].changed = true;
            }
        }
        Op::Remove { entry } => {
            let ix = unlocked(pieces, *entry)?;
            for i in ix.into_iter().rev() {
                pieces.remove(i);
            }
        }
        Op::Dated { op, .. } => return apply(ctx, pieces, op, day),
    }
    Ok(())
}

/// `hit` (indices into `pieces`) must be neighbours in one mergeable run.
fn check_mergeable(ctx: &Context<'_>, pieces: &[Piece], hit: &[usize]) -> Result<(), String> {
    let candidates: Vec<MergeCandidate> = pieces
        .iter()
        .map(|p| MergeCandidate {
            id: p.sources.first().copied().unwrap_or(0),
            task_id: p.task_id,
            started_at: p.start,
            ended_at: p.end,
            locked: p.locked,
        })
        .collect();
    let together = ctx
        .merge
        .runs(&candidates)
        .iter()
        .any(|run| run.windows(hit.len()).any(|w| w.iter().all(|i| hit.contains(i))));
    if together {
        return Ok(());
    }
    Err("only consecutive entries can be merged, with no other entry between them and at most \
         half the rounding interval between their tracked or rounded times"
        .into())
}

fn check_ids(pieces: &[Piece], ids: &[i64]) -> Result<(), String> {
    for id in ids {
        if !pieces.iter().any(|p| p.sources.contains(id)) {
            return Err(format!("unknown entry {id}"));
        }
    }
    Ok(())
}

/// Indices of the pieces that came from `entry`, all editable.
fn unlocked(pieces: &[Piece], entry: i64) -> Result<Vec<usize>, String> {
    let ix: Vec<usize> =
        (0..pieces.len()).filter(|&i| pieces[i].sources.contains(&entry)).collect();
    if ix.is_empty() {
        return Err(format!("unknown entry {entry}"));
    }
    if let Some(&i) = ix.iter().find(|&&i| pieces[i].locked) {
        return Err(locked_msg(&pieces[i]));
    }
    Ok(ix)
}

fn locked_msg(p: &Piece) -> String {
    format!(
        "entry {} is being submitted right now (or has a submitted change); wait for it, \
         or take the change back with U",
        p.sources[0]
    )
}

fn finish(ctx: &Context<'_>, mut pieces: Vec<Piece>) -> Plan {
    pieces.sort_by_key(|p| (p.start, p.end));
    for p in pieces.iter_mut().filter(|p| p.placed && p.billable.is_none()) {
        p.billable = Some(p.end - p.start);
    }
    let survivors: HashSet<i64> =
        pieces.iter().filter(|p| !p.changed).flat_map(|p| p.sources.clone()).collect();
    let superseded: Vec<i64> =
        ctx.entries.iter().map(|e| e.id).filter(|id| !survivors.contains(id)).collect();
    let mut created: Vec<NewEntry> = pieces
        .iter()
        .filter(|p| p.changed)
        .map(|p| NewEntry {
            task_id: p.task_id,
            started_at: p.start,
            ended_at: p.end,
            note: p.note.clone(),
            billable_ms: p.billable,
            placed: p.placed,
            sources: p.sources.clone(),
        })
        .collect();
    let remote: Vec<(i64, TaskId)> = ctx
        .entries
        .iter()
        .filter(|e| e.remote && superseded.contains(&e.id))
        .map(|e| (e.id, e.task_id))
        .collect();
    hand_over(ctx, &superseded, &mut created, &remote);
    let heir = heirs(&created, &remote);
    // `created` lists the changed pieces in the same order as `pieces`.
    let mut next_created = 0;
    let mut preview: Vec<PreviewRow> = pieces
        .iter()
        .map(|p| {
            let effect = if p.changed {
                let takes_over = heir[next_created].is_some();
                next_created += 1;
                match (remote.is_empty(), takes_over) {
                    (true, _) => None,
                    (false, true) => Some(RemoteEffect::Update),
                    (false, false) => Some(RemoteEffect::Log),
                }
            } else {
                None
            };
            PreviewRow {
                change: if p.changed { RowChange::New } else { RowChange::Unchanged },
                task_id: p.task_id,
                started_at: p.start,
                ended_at: p.end,
                billable_ms: p.billable,
                note: p.note.clone(),
                id: (!p.changed).then(|| p.sources[0]),
                remote: effect,
            }
        })
        .collect();
    preview.extend(ctx.entries.iter().filter(|e| superseded.contains(&e.id)).map(|e| {
        let r = remote.iter().position(|(id, _)| *id == e.id);
        let handed = r.is_some_and(|r| heir.contains(&Some(r)));
        PreviewRow {
            change: RowChange::Removed,
            task_id: e.task_id,
            started_at: e.started_at,
            ended_at: e.ended_at,
            billable_ms: e.edited.then_some(e.billable_ms),
            note: e.note.clone(),
            id: Some(e.id),
            remote: (r.is_some() && !handed).then_some(RemoteEffect::Delete),
        }
    }));
    // Removed rows sit just above whatever replaced them.
    preview.sort_by_key(|r| (r.started_at, r.change != RowChange::Removed));
    let remote = remote.into_iter().map(|(id, _)| id).collect();
    let sources = ctx.entries.iter().filter(|e| superseded.contains(&e.id)).cloned().collect();
    Plan { superseded, created, preview, remote, sources }
}

/// An entry removed and added again is the same entry: the added one takes over
/// the remote entry, as logging it anew and deleting the old one takes two
/// requests, and the time counts twice if only the first succeeds. The log and
/// the billable choice go with it, so only where it can be told which is which:
/// on one day the nearest in time; across days only a plain move, with one entry
/// of the task gone and one as long added.
fn hand_over(
    ctx: &Context<'_>,
    superseded: &[i64],
    created: &mut [NewEntry],
    remote: &[(i64, TaskId)],
) {
    let taken = heirs(created, remote);
    let old = |id: i64| ctx.entries.iter().find(|e| e.id == id);
    let left: Vec<(i64, &Entry)> = remote
        .iter()
        .enumerate()
        .filter(|(r, _)| !taken.contains(&Some(*r)))
        .filter_map(|(_, (id, _))| old(*id).map(|e| (*id, e)))
        .collect();
    let added = |e: &NewEntry, task: TaskId| e.sources.is_empty() && e.task_id == task;
    // One day under review is one day, also past midnight.
    let same_day = |a, b| ctx.days == 1 || ctx.day_of(a) == ctx.day_of(b);
    let mut pairs = Vec::new();
    for &(id, e) in &left {
        for (i, c) in created.iter().enumerate() {
            if added(c, e.task_id) && same_day(e.started_at, c.started_at) {
                pairs.push(((c.started_at - e.started_at).abs(), id, i));
            }
        }
    }
    pairs.sort_unstable();
    let mut paired = HashSet::new();
    for (_, id, i) in pairs {
        if created[i].sources.is_empty() && paired.insert(id) {
            created[i].sources.push(id);
        }
    }
    // Entries of which nothing is left, drafts too: any of them may be what
    // was added.
    let gone: Vec<&Entry> = superseded
        .iter()
        .filter(|id| !created.iter().any(|c| c.sources.contains(id)))
        .filter_map(|&id| old(id))
        .collect();
    for &(id, e) in &left {
        if !gone.iter().any(|g| g.id == id)
            || gone.iter().filter(|g| g.task_id == e.task_id).count() != 1
        {
            continue;
        }
        let mut news = created.iter_mut().filter(|c| added(c, e.task_id));
        if let (Some(new), None) = (news.next(), news.next())
            && ((new.ended_at - new.started_at) - (e.ended_at - e.started_at)).abs() < MINUTE
        {
            new.sources.push(id);
        }
    }
}

// ---- Extras -------------------------------------------------------------------

/// A proposal as offered: its operations and the extras that hold up on top of
/// them, any of which can be ticked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer<T = Millis> {
    ops: Vec<Op<T>>,
    extras: Vec<Extra<T>>,
    surplus: usize,
}

impl<T: OpTime> Offer<T> {
    /// `Err`: the main operations are invalid. An extra that after them is
    /// invalid or changes nothing is left out, as are those that hold up past
    /// the first [`MAX_EXTRAS`].
    pub fn new(
        ctx: &Context<'_>,
        ops: Vec<Op<T>>,
        extras: Vec<Extra<T>>,
    ) -> Result<Self, Vec<String>> {
        let main = plan(ctx, &ops)?;
        let without = outcome(&main);
        let mut offer = Offer { ops, extras: Vec::new(), surplus: 0 };
        let mut extras: Vec<_> = extras
            .into_iter()
            .filter(|e| plan(ctx, &offer.with([e])).is_ok_and(|p| outcome(&p) != without))
            .collect();
        offer.surplus = extras.len().saturating_sub(MAX_EXTRAS);
        extras.truncate(MAX_EXTRAS);
        offer.extras = extras;
        Ok(offer)
    }

    /// How many extras were left out only for the limit.
    pub fn surplus(&self) -> usize {
        self.surplus
    }

    pub fn extras(&self) -> &[Extra<T>] {
        &self.extras
    }

    /// The main operations, then the ticked extras in list order.
    pub fn plan(&self, ctx: &Context<'_>, ticked: &[bool]) -> Result<Plan, Vec<String>> {
        plan(ctx, &self.with(self.ticked(ticked)))
    }

    /// Why extra `i` can't be ticked along with those ticked now.
    pub fn clash(&self, ctx: &Context<'_>, ticked: &[bool], i: usize) -> Option<String> {
        let extra = self.extras.get(i)?;
        let mut others: Vec<&Extra<T>> =
            self.ticked(ticked).filter(|o| !std::ptr::eq(*o, extra)).collect();
        for other in &others {
            let ab = plan(ctx, &self.with([*other, extra]));
            let ba = plan(ctx, &self.with([extra, *other]));
            let (Ok(ab), Ok(ba)) = (ab, ba) else {
                return Some(format!("Can't be combined with “{}”.", other.label));
            };
            if (ab.superseded, ab.created) != (ba.superseded, ba.created) {
                return Some(format!("“{}” changes the same thing differently.", other.label));
            }
        }
        // Each pair can be fine and the whole set still not.
        let holds = |set: &[&Extra<T>]| {
            let in_order = self.extras.iter().enumerate().filter_map(|(j, e)| {
                (j == i || set.iter().any(|o| std::ptr::eq(*o, e))).then_some(e)
            });
            plan(ctx, &self.with(in_order)).is_ok()
        };
        if holds(&others) {
            return None;
        }
        // Name only those that are part of the problem.
        let mut k = 0;
        while k < others.len() {
            let mut fewer = others.clone();
            fewer.remove(k);
            if holds(&fewer) {
                k += 1;
            } else {
                others = fewer;
            }
        }
        let mut names: Vec<String> = others.iter().map(|o| format!("“{}”", o.label)).collect();
        let last = names.pop()?;
        Some(format!("Can't be combined with {} and {last} together.", names.join(", ")))
    }

    fn ticked<'a>(&'a self, ticked: &'a [bool]) -> impl Iterator<Item = &'a Extra<T>> {
        self.extras.iter().zip(ticked).filter_map(|(e, on)| on.then_some(e))
    }

    fn with<'a>(&'a self, extras: impl IntoIterator<Item = &'a Extra<T>>) -> Vec<Op<T>>
    where
        T: 'a,
    {
        let extra_ops = extras.into_iter().flat_map(|e| &e.ops);
        self.ops.iter().chain(extra_ops).cloned().collect()
    }
}

/// The day as a plan leaves it, to tell whether two plans differ in effect (an
/// entry rewritten as it was is no difference).
fn outcome(p: &Plan) -> Vec<(Millis, Millis, TaskId, Option<Millis>, &str)> {
    let mut rows: Vec<_> = p
        .preview
        .iter()
        .filter(|r| r.change != RowChange::Removed)
        .map(|r| (r.started_at, r.ended_at, r.task_id, r.billable_ms, r.note.as_str()))
        .collect();
    rows.sort();
    rows
}

// ---- Times --------------------------------------------------------------------

/// `HH:MM` for an offset from local midnight (may exceed 24h).
pub fn clock(since_midnight: Millis) -> String {
    let m = since_midnight.div_euclid(MINUTE);
    format!("{:02}:{:02}", m / 60, m % 60)
}

/// Parses a wall-clock time: `16:10`, `4:10 PM`, `4pm`, `12:00am`, `9`.
/// Returns milliseconds since local midnight.
pub fn parse_clock(s: &str) -> Option<Millis> {
    let s = s.trim().to_ascii_lowercase().replace([' ', '.'], "");
    let (s, meridiem) = if let Some(x) = s.strip_suffix("am").or_else(|| s.strip_suffix('a')) {
        (x.to_string(), Some(false))
    } else if let Some(x) = s.strip_suffix("pm").or_else(|| s.strip_suffix('p')) {
        (x.to_string(), Some(true))
    } else {
        (s, None)
    };
    let (h, m) = match s.split_once(':') {
        Some((h, m)) => (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?),
        None => (s.parse::<i64>().ok()?, 0),
    };
    if !(0..60).contains(&m) {
        return None;
    }
    let h = match meridiem {
        Some(pm) if (1..=12).contains(&h) => h % 12 + if pm { 12 } else { 0 },
        Some(_) => return None,
        None if (0..=24).contains(&h) && !(h == 24 && m > 0) => h,
        None => return None,
    };
    Some((h * 60 + m) * MINUTE)
}

/// An end as the AI may write it: past 24:00 is the next morning, which is how
/// the entry list writes one that ends there.
fn parse_end(s: &str) -> Option<Millis> {
    parse_clock(s).or_else(|| {
        let (h, m) = s.trim().split_once(':')?;
        let (h, m) = (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?);
        ((24..48).contains(&h) && (0..60).contains(&m)).then_some((h * 60 + m) * MINUTE)
    })
}

// ---- JSON ---------------------------------------------------------------------

/// The reply the AI must produce. `ops` is the *complete* proposal for the
/// conversation so far (each revision replaces the previous one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    pub reply: String,
    /// The request is about more than the day it was asked on.
    pub needs_week: bool,
    pub ops: Vec<Op<OnClock>>,
    /// Things the AI noticed but wasn't asked to do.
    pub extras: Vec<Extra<OnClock>>,
}

/// An optional change on top of the proposal, applied only if ticked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extra<T = Millis> {
    pub label: String,
    pub ops: Vec<Op<T>>,
}

/// Few enough to look at each. One per number key.
pub const MAX_EXTRAS: usize = 3;

/// JSON schema for [`Proposal`], strict-mode compatible (every field
/// required, nullable where optional).
pub fn proposal_schema() -> Value {
    let nullable = |t: &str| serde_json::json!({ "type": [t, "null"] });
    let operation = serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["op", "entry", "entries", "date", "start", "end", "at", "task_id",
                     "task_query", "note", "minutes"],
        "properties": {
            "op": { "type": "string", "enum": [
                "remove_range", "move_range", "add", "split", "merge",
                "set_times", "set_note", "set_billable", "set_task", "remove"] },
            "entry": nullable("integer"),
            "entries": { "type": ["array", "null"], "items": { "type": "integer" } },
            "date": nullable("string"),
            "start": nullable("string"),
            "end": nullable("string"),
            "at": nullable("string"),
            "task_id": nullable("integer"),
            "task_query": nullable("string"),
            "note": nullable("string"),
            "minutes": nullable("integer"),
        }
    });
    let operations = serde_json::json!({ "type": "array", "items": operation });
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["reply", "needs_week", "operations", "extras"],
        "properties": {
            "reply": { "type": "string" },
            "needs_week": { "type": "boolean" },
            "operations": operations,
            "extras": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["label", "operations"],
                    "properties": {
                        "label": { "type": "string" },
                        "operations": operations,
                    }
                }
            }
        }
    })
}

/// Parses the AI's JSON into a [`Proposal`]. Unknown or malformed operations
/// are errors, not skipped; a malformed extra is left out, as the rest stands
/// without it.
pub fn parse_proposal(v: &Value) -> Result<Proposal, String> {
    let reply = v.get("reply").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let ops = v
        .get("operations")
        .and_then(Value::as_array)
        .ok_or("the response has no operations list")?;
    let ops = parse_ops(ops)?;
    let extras = v
        .get("extras")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(parse_extra)
        .collect();
    let needs_week = v.get("needs_week").and_then(Value::as_bool).unwrap_or(false);
    Ok(Proposal { reply, needs_week, ops, extras })
}

fn parse_ops(ops: &[Value]) -> Result<Vec<Op<OnClock>>, String> {
    ops.iter()
        .enumerate()
        .map(|(i, o)| parse_op(o).map_err(|e| format!("operation {}: {e}", i + 1)))
        .collect()
}

fn parse_extra(e: &Value) -> Option<Extra<OnClock>> {
    let label = e.get("label")?.as_str()?.trim().to_string();
    let ops = parse_ops(e.get("operations")?.as_array()?).ok()?;
    (!label.is_empty() && !ops.is_empty()).then_some(Extra { label, ops })
}

fn parse_op(o: &Value) -> Result<Op<OnClock>, String> {
    let s = |k: &str| o.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let int = |k: &str| o.get(k).and_then(Value::as_i64);
    // Read for every operation, so that one meant for another day is never
    // taken as meant for this one.
    let day = match o.get("date") {
        None | Some(Value::Null) => None,
        Some(v) if v.as_str().is_some_and(|d| d.trim().is_empty()) => None,
        Some(v) => {
            Some(v.as_str().and_then(|d| format::parse_iso_date(d.trim())).ok_or_else(|| {
                let text = v.as_str().map_or_else(|| v.to_string(), str::to_string);
                format!("“{text}” is not a date (YYYY-MM-DD)")
            })?)
        }
    };
    let time = |k: &str| -> Result<OnClock, String> {
        let raw = s(k).ok_or_else(|| format!("missing {k}"))?;
        let parse = if k == "end" { parse_end } else { parse_clock };
        let face = parse(raw).ok_or_else(|| format!("“{raw}” is not a time"))?;
        Ok(OnClock { day, face })
    };
    let entry = || int("entry").ok_or("missing entry");
    let entries = || -> Vec<i64> {
        o.get("entries")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default()
    };
    let task = || -> Result<TaskRef, String> {
        match (int("task_id"), s("task_query")) {
            (Some(id), _) if id > 0 => Ok(TaskRef::Id(TaskId(id as u32))),
            (_, Some(q)) => Ok(TaskRef::Query(q.to_string())),
            _ => Err("missing task_id".into()),
        }
    };
    let note = || s("note").map(str::to_string);
    let op = match s("op").ok_or("missing op")? {
        "remove_range" => {
            Op::RemoveRange { start: time("start")?, end: time("end")?, entries: entries() }
        }
        "move_range" => Op::MoveRange {
            start: time("start")?,
            end: time("end")?,
            entries: entries(),
            task: task()?,
            note: note(),
        },
        "add" => Op::Add {
            start: time("start")?,
            end: time("end")?,
            task: task()?,
            note: note().unwrap_or_default(),
        },
        "split" => Op::Split { entry: entry()?, at: time("at")? },
        "merge" => Op::Merge { entries: entries(), note: note() },
        "set_times" => Op::SetTimes { entry: entry()?, start: time("start")?, end: time("end")? },
        "set_note" => Op::SetNote {
            entry: entry()?,
            // An explicit empty note clears it.
            note: o.get("note").and_then(Value::as_str).unwrap_or("").trim().to_string(),
        },
        "set_billable" => {
            Op::SetBillable { entry: entry()?, minutes: int("minutes").ok_or("missing minutes")? }
        }
        "set_task" => Op::SetTask { entry: entry()?, task: task()? },
        "remove" => Op::Remove { entry: entry()? },
        other => return Err(format!("unknown operation “{other}”")),
    };
    Ok(match (day, &op) {
        (
            Some(day),
            Op::Merge { .. }
            | Op::SetNote { .. }
            | Op::SetBillable { .. }
            | Op::SetTask { .. }
            | Op::Remove { .. },
        ) => Op::Dated { day, op: Box::new(op) },
        _ => op,
    })
}

/// Pulls the first JSON object out of a model reply that may wrap it in prose
/// or a code fence (for models/routes without structured output).
pub fn extract_json(text: &str) -> Option<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(text.trim()) {
        return Some(v);
    }
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    serde_json::from_str(text.get(start..=end)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RoundingMode, RoundingPolicy};

    const DAY: Millis = 1_796_256_000_000; // a UTC midnight
    const A: TaskId = TaskId(1);
    const B: TaskId = TaskId(2);

    const MERGE_15: MergeRule<'static> = MergeRule {
        rounding: RoundingPolicy { increment_ms: 15 * MINUTE, mode: RoundingMode::Up },
        align_ms: 15 * MINUTE,
        utc_offset_ms: &|_| 0,
    };

    fn at(h: i64, m: i64) -> Millis {
        DAY + h * HOUR + m * MINUTE
    }

    fn entry(id: i64, task: TaskId, from: (i64, i64), to: (i64, i64), note: &str) -> Entry {
        Entry {
            id,
            task_id: task,
            started_at: at(from.0, from.1),
            ended_at: at(to.0, to.1),
            billable_ms: 0,
            edited: false,
            placed: false,
            note: note.into(),
            billable: true,
            locked: false,
            remote: false,
        }
    }

    fn sent(id: i64, task: TaskId, from: (i64, i64), to: (i64, i64)) -> Entry {
        Entry { remote: true, ..entry(id, task, from, to, "") }
    }

    #[test]
    fn entries_go_stale_by_themselves_too() {
        let was = [entry(1, TaskId(1), (9, 0), (10, 0), "a")];
        assert!(!stale(&was, |_| Some(was[0].clone())));
        assert!(stale(&was, |_| Some(Entry { note: "b".into(), ..was[0].clone() })));
        assert!(stale(&was, |_| None), "gone");
        assert!(!stale(&[], |_| None), "one recorded since doesn't matter");
    }

    #[test]
    fn a_plan_goes_stale_when_a_replaced_entry_changes() {
        let es =
            [entry(1, TaskId(1), (9, 0), (10, 0), "a"), entry(2, TaskId(1), (11, 0), (12, 0), "b")];
        let p = run(&es, &[Op::SetNote { entry: 2, note: "c".into() }]).unwrap();
        let stale = |now: Entry| {
            p.stale(|id| {
                es.iter()
                    .find(|e| e.id == id)
                    .map(|e| if id == now.id { now.clone() } else { e.clone() })
            })
        };
        let was = es[1].clone();
        assert!(!stale(was.clone()));
        // Storage checks these itself.
        assert!(!stale(Entry { locked: true, remote: true, ..was.clone() }));
        for changed in [
            Entry { task_id: TaskId(2), ..was.clone() },
            Entry { started_at: was.started_at + MINUTE, ..was.clone() },
            Entry { ended_at: was.ended_at + MINUTE, ..was.clone() },
            Entry { billable_ms: MINUTE, ..was.clone() },
            Entry { note: "new".into(), ..was.clone() },
            Entry { edited: true, ..was.clone() },
            Entry { placed: true, ..was.clone() },
            Entry { billable: false, ..was.clone() },
        ] {
            assert!(stale(changed.clone()), "{changed:?}");
        }
        assert!(p.stale(|_| None), "gone");
        // Not one of its sources.
        assert!(!stale(Entry { note: "new".into(), ..es[0].clone() }));
    }

    /// (change, start, Teamwork effect) per preview row.
    fn effects(p: &Plan) -> Vec<(RowChange, String, Option<RemoteEffect>)> {
        p.preview.iter().map(|r| (r.change, clock(r.started_at - DAY), r.remote)).collect()
    }

    #[test]
    fn preview_says_what_happens_to_sent_entries() {
        use RemoteEffect::{Delete, Log, Update};
        use RowChange::{New, Removed, Unchanged};
        // Split: first half updates the sent entry, second half is new.
        let p =
            run(&[sent(1, A, (9, 0), (10, 0))], &[Op::Split { entry: 1, at: at(9, 30) }]).unwrap();
        assert_eq!(
            effects(&p),
            vec![
                (Removed, "09:00".into(), None),
                (New, "09:00".into(), Some(Update)),
                (New, "09:30".into(), Some(Log)),
            ]
        );
        assert_eq!(p.remote, vec![1]);

        // Merge two sent entries: one is updated, the other deleted; an
        // unrelated entry stays unlabelled.
        let es = [
            sent(1, A, (9, 0), (10, 0)),
            sent(2, A, (10, 0), (11, 0)),
            entry(3, B, (12, 0), (13, 0), ""),
        ];
        let p = run(&es, &[Op::Merge { entries: vec![1, 2], note: None }]).unwrap();
        assert_eq!(
            effects(&p),
            vec![
                (Removed, "09:00".into(), None),
                (New, "09:00".into(), Some(Update)),
                (Removed, "10:00".into(), Some(Delete)),
                (Unchanged, "12:00".into(), None),
            ]
        );

        // Another task can't take over the remote entry.
        let p =
            run(&[sent(1, A, (9, 0), (10, 0))], &[Op::SetTask { entry: 1, task: TaskRef::Id(B) }])
                .unwrap();
        assert_eq!(
            effects(&p),
            vec![(Removed, "09:00".into(), Some(Delete)), (New, "09:00".into(), Some(Log))]
        );
    }

    #[test]
    fn changing_a_sent_entrys_times_updates_it() {
        use RemoteEffect::Update;
        use RowChange::{New, Removed};
        let es = [Entry {
            edited: true,
            billable_ms: 45 * MINUTE,
            note: "standup".into(),
            ..sent(1, A, (8, 40), (9, 10))
        }];
        let p = run(&es, &[Op::SetTimes { entry: 1, start: at(8, 30), end: at(9, 0) }]).unwrap();
        assert_eq!(
            effects(&p),
            vec![(New, "08:30".into(), Some(Update)), (Removed, "08:40".into(), None)]
        );
        assert_eq!(exact_spans(&p), vec![(A, at(8, 30), at(9, 0))]);
        assert_eq!(p.created[0].note, "standup");
        // Same length: the billable time set by hand still applies.
        assert_eq!(p.created[0].billable_ms, Some(45 * MINUTE));

        let p = run(&es, &[Op::SetTimes { entry: 1, start: at(8, 30), end: at(9, 10) }]).unwrap();
        assert_eq!(p.created[0].billable_ms, None);
    }

    #[test]
    fn removing_a_sent_entry_and_adding_it_elsewhere_updates_it() {
        use RemoteEffect::{Delete, Log, Update};
        use RowChange::{New, Removed};
        let ops = |task| {
            [
                Op::Remove { entry: 1 },
                Op::Add {
                    start: at(8, 30),
                    end: at(9, 0),
                    task: TaskRef::Id(task),
                    note: String::new(),
                },
            ]
        };
        let es = [sent(1, A, (8, 40), (9, 10))];
        assert_eq!(
            effects(&run(&es, &ops(A)).unwrap()),
            vec![(New, "08:30".into(), Some(Update)), (Removed, "08:40".into(), None)]
        );
        // Another task still can't take the entry over.
        assert_eq!(
            effects(&run(&es, &ops(B)).unwrap()),
            vec![(New, "08:30".into(), Some(Log)), (Removed, "08:40".into(), Some(Delete))]
        );
    }

    #[test]
    fn changed_times_respect_other_entries_and_recorded_seconds() {
        let set = |start, end| [Op::SetTimes { entry: 2, start, end }];
        let es = [tracked(1, (8, 0, 0), (8, 30, 45)), tracked(2, (8, 40, 10), (9, 10, 20))];
        // 08:30 is where the previous entry is shown to end: start right there.
        let p = run(&es, &set(at(8, 30), at(9, 0))).unwrap();
        assert_eq!(p.superseded, vec![2]);
        assert_eq!(exact_spans(&p), vec![(A, es[0].ended_at, at(9, 0))]);
        // A time that stays the same keeps its seconds.
        let p = run(&es, &set(at(8, 35), at(9, 10))).unwrap();
        assert_eq!(exact_spans(&p), vec![(A, at(8, 35), es[1].ended_at)]);

        assert!(run(&es, &set(at(8, 20), at(9, 0))).unwrap_err()[0].contains("overlaps"));
        assert!(run(&es, &set(at(9, 0), at(8, 30))).unwrap_err()[0].contains("not a valid range"));
        let locked = [Entry { locked: true, ..es[1].clone() }];
        assert!(run(&locked, &set(at(8, 30), at(9, 0))).is_err());
    }

    /// An entry whose times have seconds, like tracked ones do.
    fn tracked(id: i64, from: (i64, i64, i64), to: (i64, i64, i64)) -> Entry {
        Entry {
            started_at: at(from.0, from.1) + from.2 * SECOND,
            ended_at: at(to.0, to.1) + to.2 * SECOND,
            ..entry(id, A, (0, 0), (0, 0), "")
        }
    }

    fn move_range(start: Millis, end: Millis) -> Op {
        Op::MoveRange { start, end, entries: vec![], task: TaskRef::Id(B), note: None }
    }

    fn exact_spans(p: &Plan) -> Vec<(TaskId, Millis, Millis)> {
        p.created.iter().map(|e| (e.task_id, e.started_at, e.ended_at)).collect()
    }

    #[test]
    fn a_range_to_the_end_of_an_entry_takes_its_last_seconds() {
        let e = tracked(1, (13, 17, 5), (14, 1, 51));
        let (start, end) = (e.started_at, e.ended_at);
        let es = [e];
        // The assistant sees the end as 14:01.
        let p = run(&es, &[move_range(at(13, 31), at(14, 1))]).unwrap();
        assert_eq!(exact_spans(&p), vec![(A, start, at(13, 31)), (B, at(13, 31), end)]);

        let remove = Op::RemoveRange { start: at(13, 31), end: at(14, 1), entries: vec![] };
        let p = run(&es, &[remove]).unwrap();
        assert_eq!(exact_spans(&p), vec![(A, start, at(13, 31))]);

        // A range that ends a minute earlier still leaves the rest.
        let p = run(&es, &[move_range(at(13, 31), at(14, 0))]).unwrap();
        assert_eq!(p.created.len(), 3);
        assert_eq!(exact_spans(&p)[2], (A, at(14, 0), end));
    }

    #[test]
    fn a_range_from_the_end_of_an_entry_leaves_that_entry_alone() {
        let es = [tracked(1, (9, 0, 0), (10, 15, 30)), tracked(2, (10, 15, 30), (11, 0, 10))];
        let (mid, end) = (es[1].started_at, es[1].ended_at);
        let p = run(&es, &[move_range(at(10, 15), at(11, 0))]).unwrap();
        assert_eq!(p.superseded, vec![2]);
        assert_eq!(exact_spans(&p), vec![(B, mid, end)]);

        // With nothing else in the range, the last seconds are what was meant.
        let p = run(&es[..1], &[move_range(at(10, 15), at(10, 16))]).unwrap();
        assert_eq!(exact_spans(&p), vec![(A, at(9, 0), at(10, 15)), (B, at(10, 15), mid)]);
    }

    #[test]
    fn edits_of_drafts_have_no_provider_labels() {
        let p = run(&[entry(1, A, (9, 0), (10, 0), "")], &[Op::Split { entry: 1, at: at(9, 30) }])
            .unwrap();
        assert!(p.preview.iter().all(|r| r.remote.is_none()));
        assert!(p.remote.is_empty());
    }

    fn resolve(r: &TaskRef) -> Option<TaskId> {
        match r {
            TaskRef::Id(id) if id.0 <= 2 => Some(*id),
            TaskRef::Query(q) if q.contains("login") => Some(B),
            _ => None,
        }
    }

    fn run(entries: &[Entry], ops: &[Op]) -> Result<Plan, Vec<String>> {
        let ctx = Context {
            entries,
            neighbours: &[],
            day_start: DAY,
            days: 1,
            running: None,
            twelve_hour: false,
            merge: MERGE_15,
            resolve: &resolve,
        };
        plan(&ctx, ops)
    }

    fn spans(p: &Plan) -> Vec<(TaskId, String, String)> {
        let mut v: Vec<_> = p
            .created
            .iter()
            .map(|e| (e.task_id, clock(e.started_at - DAY), clock(e.ended_at - DAY)))
            .collect();
        v.sort_by(|a, b| a.1.cmp(&b.1));
        v
    }

    #[test]
    fn lunch_cuts_a_hole_and_keeps_both_sides() {
        let es = [entry(1, A, (11, 0), (14, 0), "build")];
        let p = run(&es, &[Op::RemoveRange { start: at(12, 0), end: at(12, 45), entries: vec![] }])
            .unwrap();
        assert_eq!(p.superseded, vec![1]);
        assert_eq!(
            spans(&p),
            vec![(A, "11:00".into(), "12:00".into()), (A, "12:45".into(), "14:00".into())]
        );
        assert!(p.created.iter().all(|e| e.note == "build" && e.sources == vec![1]));
    }

    #[test]
    fn carve_out_and_move_part_to_another_task() {
        let es = [entry(1, A, (16, 0), (17, 0), "")];
        let p = run(
            &es,
            &[Op::MoveRange {
                start: at(16, 10),
                end: at(16, 25),
                entries: vec![],
                task: TaskRef::Query("fix login".into()),
                note: Some("hotfix".into()),
            }],
        )
        .unwrap();
        assert_eq!(
            spans(&p),
            vec![
                (A, "16:00".into(), "16:10".into()),
                (B, "16:10".into(), "16:25".into()),
                (A, "16:25".into(), "17:00".into())
            ]
        );
        assert_eq!(p.created.iter().find(|e| e.task_id == B).unwrap().note, "hotfix");
    }

    #[test]
    fn merge_makes_one_contiguous_entry_with_combined_notes() {
        let es = [entry(1, A, (9, 0), (9, 30), "a"), entry(2, A, (9, 37), (9, 57), "b")];
        let p = run(&es, &[Op::Merge { entries: vec![1, 2], note: None }]).unwrap();
        assert_eq!(p.superseded, vec![1, 2]);
        assert_eq!(p.created.len(), 1);
        let m = &p.created[0];
        assert_eq!((m.started_at, m.ended_at), (at(9, 0), at(9, 50)));
        assert_eq!((m.note.as_str(), m.sources.clone()), ("a; b", vec![1, 2]));
    }

    #[test]
    fn merge_keeps_the_tracked_duration_not_the_gap() {
        let es = [entry(1, A, (9, 0), (9, 7), ""), entry(2, A, (9, 22), (9, 30), "")];
        let p = run(&es, &[Op::Merge { entries: vec![1, 2], note: None }]).unwrap();
        assert_eq!(exact_spans(&p), vec![(A, at(9, 0), at(9, 15))]);
        assert_eq!(p.created[0].billable_ms, None);
    }

    #[test]
    fn merge_refuses_separate_sessions_and_skipped_entries() {
        let merge =
            |es: &[Entry], ids: &[i64]| run(es, &[Op::Merge { entries: ids.to_vec(), note: None }]);
        let far = [entry(1, A, (9, 0), (9, 7), ""), entry(2, A, (13, 0), (13, 30), "")];
        let err = merge(&far, &[1, 2]).unwrap_err();
        assert!(err[0].contains("only consecutive entries"), "{err:?}");

        // 9:00–9:05, 9:05–9:10, 9:10–9:20: close enough, but 2 is between.
        for between in [B, A] {
            let es = [
                entry(1, A, (9, 0), (9, 5), ""),
                entry(2, between, (9, 5), (9, 10), ""),
                entry(3, A, (9, 10), (9, 20), ""),
            ];
            let err = merge(&es, &[1, 3]).unwrap_err();
            assert!(err[0].contains("only consecutive entries"), "{err:?}");
        }
    }

    #[test]
    fn untouched_entries_stay_and_notes_apply_to_split_halves() {
        let es = [entry(1, A, (9, 0), (10, 0), "x"), entry(2, B, (10, 0), (11, 0), "y")];
        let p = run(
            &es,
            &[
                Op::Split { entry: 1, at: at(9, 20) },
                Op::SetNote { entry: 1, note: "Reviewed PRs".into() },
            ],
        )
        .unwrap();
        assert_eq!(p.superseded, vec![1]);
        assert_eq!(p.created.len(), 2);
        assert!(p.created.iter().all(|e| e.note == "Reviewed PRs"));
        let unchanged: Vec<_> =
            p.preview.iter().filter(|r| r.change == RowChange::Unchanged).collect();
        assert_eq!(unchanged.len(), 1);
        assert_eq!(unchanged[0].id, Some(2));
        assert_eq!(p.preview.iter().filter(|r| r.change == RowChange::Removed).count(), 1);
    }

    #[test]
    fn invalid_operations_are_all_reported_and_nothing_applies() {
        let mut locked = entry(2, B, (13, 0), (14, 0), "");
        locked.locked = true;
        let es = [entry(1, A, (9, 0), (10, 0), ""), locked];
        let err = run(
            &es,
            &[
                Op::RemoveRange { start: at(15, 0), end: at(16, 0), entries: vec![] },
                Op::SetNote { entry: 2, note: "x".into() },
                Op::SetTask { entry: 1, task: TaskRef::Query("nothing".into()) },
                Op::Merge { entries: vec![1, 2], note: None },
                Op::Add {
                    start: at(9, 30),
                    end: at(9, 45),
                    task: TaskRef::Id(A),
                    note: String::new(),
                },
            ],
        )
        .unwrap_err();
        assert_eq!(err.len(), 5, "{err:?}");
        assert!(err[0].starts_with("1. no entry between 15:00"));
        assert!(err[1].contains("being submitted"));
        assert!(err[2].contains("no task matches"));
        assert!(err[4].contains("overlaps"));
    }

    #[test]
    fn running_timer_is_off_limits() {
        let es = [entry(1, A, (9, 0), (10, 0), "")];
        let ctx = Context {
            entries: &es,
            neighbours: &[],
            day_start: DAY,
            days: 1,
            running: Some((A, at(10, 0))),
            twelve_hour: false,
            merge: MERGE_15,
            resolve: &resolve,
        };
        let add = Op::Add {
            start: at(10, 30),
            end: at(11, 0),
            task: TaskRef::Id(A),
            note: String::new(),
        };
        let err = plan(&ctx, &[add]).unwrap_err();
        assert!(err[0].contains("running timer"));
    }

    #[test]
    fn set_times_keeps_time_the_entry_had_under_the_running_timer() {
        let es = [entry(1, A, (9, 0), (12, 0), "")];
        let ctx = Context {
            entries: &es,
            neighbours: &[],
            day_start: DAY,
            days: 1,
            running: Some((A, at(10, 0))),
            twelve_hour: false,
            merge: MERGE_15,
            resolve: &resolve,
        };
        let set = |from, to| plan(&ctx, &[Op::SetTimes { entry: 1, start: from, end: to }]);
        assert!(set(at(9, 0), at(11, 0)).is_ok());
        assert!(set(at(8, 0), at(12, 0)).is_ok());
        assert!(set(at(9, 0), at(12, 30)).unwrap_err()[0].contains("running timer"));
    }

    #[test]
    fn billable_override_and_removal() {
        let es = [entry(1, A, (9, 0), (9, 50), ""), entry(2, A, (10, 0), (10, 5), "")];
        let p = run(&es, &[Op::SetBillable { entry: 1, minutes: 60 }, Op::Remove { entry: 2 }])
            .unwrap();
        assert_eq!(p.superseded, vec![1, 2]);
        assert_eq!(p.created.len(), 1);
        assert_eq!(p.created[0].billable_ms, Some(HOUR));
    }

    #[test]
    fn parses_clock_times() {
        let m = |h: i64, mm: i64| Some((h * 60 + mm) * MINUTE);
        assert_eq!(parse_clock("16:10"), m(16, 10));
        assert_eq!(parse_clock("4:10 PM"), m(16, 10));
        assert_eq!(parse_clock("4pm"), m(16, 0));
        assert_eq!(parse_clock("12:00 am"), m(0, 0));
        assert_eq!(parse_clock("12 p.m."), m(12, 0));
        assert_eq!(parse_clock("9"), m(9, 0));
        for bad in ["", "25:00", "13pm", "9:75", "noon"] {
            assert_eq!(parse_clock(bad), None, "{bad}");
        }
    }

    #[test]
    fn parses_ai_json_including_fenced_replies() {
        let text = r#"Sure:
```json
{"reply":"Removed lunch.","operations":[
  {"op":"remove_range","entry":null,"entries":null,"start":"12:00","end":"12:45","at":null,
   "task_id":null,"task_query":null,"note":null,"minutes":null},
  {"op":"set_task","entry":3,"entries":null,"start":null,"end":null,"at":null,
   "task_id":null,"task_query":"fix login","note":null,"minutes":null}]}
```"#;
        let v = extract_json(text).unwrap();
        let p = parse_proposal(&v).unwrap();
        assert_eq!(p.reply, "Removed lunch.");
        assert_eq!(
            p.ops,
            vec![
                Op::RemoveRange { start: face(12, 0), end: face(12, 45), entries: vec![] },
                Op::SetTask { entry: 3, task: TaskRef::Query("fix login".into()) },
            ]
        );
        let bad = serde_json::json!({"reply":"","operations":[{"op":"explode"}]});
        assert!(parse_proposal(&bad).unwrap_err().contains("unknown operation"));
        assert!(proposal_schema()["properties"]["operations"]["items"]["required"].is_array());
    }

    #[test]
    fn problems_name_times_as_the_clock_shows_them() {
        let spring = |t: Millis| if t < at(2, 0) { 0 } else { HOUR };
        let ctx = Context {
            entries: &[],
            neighbours: &[],
            day_start: DAY,
            days: 1,
            running: None,
            twelve_hour: false,
            merge: MergeRule { utc_offset_ms: &spring, ..MERGE_15 },
            resolve: &resolve,
        };
        let op = Op::RemoveRange { start: at(8, 0), end: at(9, 0), entries: vec![] };
        let problems = plan(&ctx, &[op]).unwrap_err();
        assert!(problems[0].contains("09:00 and 10:00"), "{problems:?}");
    }

    #[test]
    fn times_set_by_hand_are_not_rounded_again() {
        let by_hand = |id, from, to| Entry {
            placed: true,
            edited: true,
            billable_ms: at(to, 0) - at(from, 0),
            ..entry(id, A, (from, 0), (to, 0), "")
        };
        let cut = |entries: &[Entry]| {
            let ops = [Op::RemoveRange { start: at(9, 50), end: at(10, 0), entries: vec![] }];
            let p = run(entries, &ops).unwrap();
            p.created.iter().map(|e| e.billable_ms).collect::<Vec<_>>()
        };
        assert_eq!(cut(&[by_hand(1, 9, 10)]), [Some(50 * MINUTE)]);
        let kept = |entry| {
            let op = Op::SetNote { entry: 1, note: "x".into() };
            run(&[entry], &[op]).unwrap().created[0].placed
        };
        assert!(kept(by_hand(1, 9, 10)));
        assert!(!kept(entry(1, A, (9, 0), (10, 0), "")));
        assert_eq!(cut(&[entry(1, A, (9, 0), (10, 0), "")]), [None], "rounded as usual");
        // Merged with a recorded entry, the result is rounded as usual.
        let merge = |entries: &[Entry]| {
            let ops = [Op::Merge { entries: vec![1, 2], note: None }];
            run(entries, &ops).unwrap().created[0].billable_ms
        };
        assert_eq!(merge(&[by_hand(1, 9, 10), by_hand(2, 10, 12)]), Some(3 * HOUR));
        assert_eq!(merge(&[by_hand(1, 9, 10), entry(2, A, (10, 0), (12, 0), "")]), None);
    }

    fn context(entries: &[Entry]) -> Context<'_> {
        Context {
            entries,
            neighbours: &[],
            day_start: DAY,
            days: 1,
            running: None,
            twelve_hour: false,
            merge: MERGE_15,
            resolve: &resolve,
        }
    }

    fn extra<T: Copy>(label: &str, ops: &[Op<T>]) -> Extra<T> {
        Extra { label: label.into(), ops: ops.to_vec() }
    }

    fn set_note(entry: i64, note: &str) -> Op {
        Op::SetNote { entry, note: note.into() }
    }

    fn two_entries() -> [Entry; 2] {
        [entry(1, A, (9, 0), (10, 0), "a"), entry(2, B, (11, 0), (12, 0), "b")]
    }

    fn labels<T: OpTime>(o: &Offer<T>) -> Vec<&str> {
        o.extras().iter().map(|e| e.label.as_str()).collect()
    }

    #[test]
    fn the_schema_requires_extras_of_the_same_operations() {
        // Strict mode: every object lists all its properties as required.
        fn strict(v: &Value) {
            if let Some(props) = v.get("properties").and_then(Value::as_object) {
                assert_eq!(v["additionalProperties"], false, "{v}");
                let required: BTreeSet<&str> =
                    v["required"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
                assert_eq!(required, props.keys().map(String::as_str).collect());
            }
            match v {
                Value::Object(o) => o.values().for_each(strict),
                Value::Array(a) => a.iter().for_each(strict),
                _ => {}
            }
        }
        let schema = proposal_schema();
        strict(&schema);
        let item = &schema["properties"]["extras"]["items"];
        assert_eq!(item["properties"]["label"]["type"], "string");
        assert_eq!(item["properties"]["operations"], schema["properties"]["operations"]);
    }

    #[test]
    fn missing_or_malformed_extras_do_not_spoil_the_proposal() {
        let parse = |extras: Value| {
            let v = serde_json::json!({ "reply": "ok", "operations": [], "extras": extras });
            parse_proposal(&v).unwrap().extras
        };
        let without = serde_json::json!({ "reply": "ok", "operations": [] });
        assert_eq!(parse_proposal(&without).unwrap().extras, vec![]);
        assert_eq!(parse(Value::Null), vec![]);

        let remove = serde_json::json!({ "op": "remove", "entry": 1 });
        let good =
            |label: &str| serde_json::json!({ "label": label, "operations": [remove.clone()] });
        let kept = parse(serde_json::json!([
            good(" one "),
            "nonsense",
            { "label": "bad op", "operations": [{ "op": "explode" }] },
            { "label": "half bad", "operations": [remove, { "op": "remove" }] },
            { "label": "  ", "operations": [remove] },
            { "operations": [remove] },
            { "label": "nothing", "operations": [] },
            { "label": "no list" },
            good("two"),
        ]));
        assert_eq!(
            kept,
            vec![
                extra("one", &[Op::Remove { entry: 1 }]),
                extra("two", &[Op::Remove { entry: 1 }])
            ]
        );

        let many: Vec<Value> = (0..12).map(|i| good(&i.to_string())).collect();
        let kept = parse(Value::Array(many));
        assert_eq!(kept.len(), 12, "the offer keeps those that hold up");
    }

    #[test]
    fn needs_week_is_read_and_required() {
        let read = |v: Value| parse_proposal(&v).unwrap().needs_week;
        assert!(read(serde_json::json!({ "operations": [], "needs_week": true })));
        assert!(!read(serde_json::json!({ "operations": [] })));
        for other in [Value::Null, Value::from("yes"), Value::from(false)] {
            assert!(!read(serde_json::json!({ "operations": [], "needs_week": other })));
        }
        let schema = proposal_schema();
        let required = serde_json::json!(["reply", "needs_week", "operations", "extras"]);
        assert_eq!(schema["required"], required);
        assert_eq!(schema["properties"]["needs_week"]["type"], "boolean");
    }

    #[test]
    fn an_offer_keeps_the_first_three_that_hold_up() {
        let es = two_entries();
        let ctx = context(&es);
        let good = |label: &str| extra(label, &[set_note(1, label)]);
        let bad = || extra("bad", &[set_note(7, "x")]);
        let sent = vec![bad(), good("k"), good("l"), bad(), good("m"), good("n")];
        let offer = Offer::new(&ctx, vec![], sent).unwrap();
        assert_eq!(labels(&offer), ["k", "l", "m"]);
        assert_eq!(offer.surplus(), 1);
        let offer = Offer::new(&ctx, vec![], vec![good("k"), bad()]).unwrap();
        assert_eq!(offer.surplus(), 0);
    }

    #[test]
    fn an_offer_leaves_out_extras_that_are_invalid_or_change_nothing() {
        let es = two_entries();
        let ctx = context(&es);
        let main = vec![Op::Remove { entry: 2 }];
        let offer = Offer::new(
            &ctx,
            main.clone(),
            vec![
                extra("unknown entry", &[set_note(7, "x")]),
                // Fine by itself, but the main operations remove the entry.
                extra("gone", &[set_note(2, "x")]),
                extra("same note", &[set_note(1, "a")]),
                extra("same task", &[Op::SetTask { entry: 1, task: TaskRef::Id(A) }]),
                extra("empty", &[]),
                extra("new note", &[set_note(1, "c")]),
            ],
        )
        .unwrap();
        assert_eq!(labels(&offer), ["new note"]);
        assert_eq!(offer.plan(&ctx, &[false]).unwrap(), plan(&ctx, &main).unwrap());

        // Problems with the main operations are reported as before.
        let bad = vec![set_note(1, "x"), set_note(7, "x")];
        let extras = vec![extra("new note", &[set_note(1, "c")])];
        assert_eq!(Offer::new(&ctx, bad, extras).unwrap_err(), ["2. unknown entry 7"]);
    }

    #[test]
    fn ticked_extras_apply_after_the_main_operations() {
        let es = two_entries();
        let ctx = context(&es);
        let main = vec![Op::Split { entry: 1, at: at(9, 30) }];
        let offer = Offer::new(
            &ctx,
            main,
            vec![extra("note", &[set_note(1, "c")]), extra("remove", &[Op::Remove { entry: 2 }])],
        )
        .unwrap();
        let p = offer.plan(&ctx, &[true, false]).unwrap();
        assert_eq!(p.superseded, vec![1]);
        assert!(p.created.len() == 2 && p.created.iter().all(|e| e.note == "c"), "{p:?}");
        assert_eq!(offer.clash(&ctx, &[true, false], 1), None);
        let p = offer.plan(&ctx, &[true, true]).unwrap();
        assert_eq!(p.superseded, vec![1, 2]);
        assert_eq!(p.created.len(), 2);

        // Extras alone: nothing happens until one is ticked.
        let offer = Offer::new(&ctx, vec![], vec![extra("note", &[set_note(1, "c")])]).unwrap();
        assert!(offer.plan(&ctx, &[false]).unwrap().is_empty());
        assert_eq!(offer.plan(&ctx, &[true]).unwrap().superseded, vec![1]);
    }

    #[test]
    fn extras_that_overlap_or_disagree_clash() {
        let es = two_entries();
        let ctx = context(&es);
        let add =
            |from, to| Op::Add { start: from, end: to, task: TaskRef::Id(A), note: String::new() };
        let clash = |offer: &Offer, on: &[usize], i| {
            let ticked: Vec<bool> = (0..3).map(|j| on.contains(&j)).collect();
            offer.clash(&ctx, &ticked, i)
        };
        let early = extra("Early", &[add(at(14, 0), at(15, 0))]);
        let late = extra("Late", &[add(at(14, 30), at(15, 30))]);
        let x = extra("Say x", &[set_note(1, "x")]);
        let offer = Offer::new(&ctx, vec![], vec![early, late, x.clone()]).unwrap();
        let why = clash(&offer, &[0], 1).unwrap();
        assert_eq!(why, "Can't be combined with “Early”.");
        // A ticked one doesn't clash with itself, and unticking the other
        // frees it.
        assert_eq!(clash(&offer, &[0, 2], 0), None);
        assert_eq!(clash(&offer, &[], 1), None);

        let y = extra("Say y", &[set_note(1, "y")]);
        let also = extra("Also x", &[set_note(1, "x")]);
        let offer = Offer::new(&ctx, vec![], vec![x, y, also]).unwrap();
        let why = clash(&offer, &[0], 1).unwrap();
        assert_eq!(why, "“Say x” changes the same thing differently.");
        let why = clash(&offer, &[1], 0).unwrap();
        assert_eq!(why, "“Say y” changes the same thing differently.");
        // The same change twice is no clash.
        assert_eq!(clash(&offer, &[0], 2), None);
        assert_eq!(clash(&offer, &[], 1), None);
    }

    #[test]
    fn an_extra_can_clash_with_two_others_together() {
        let es = [entry(1, A, (9, 0), (10, 0), "")];
        let ctx = context(&es);
        let remove = |from, to| Op::RemoveRange { start: from, end: to, entries: vec![1] };
        let offer = Offer::new(
            &ctx,
            vec![],
            vec![
                extra("First half", &[remove(at(9, 0), at(9, 30))]),
                extra("Second half", &[remove(at(9, 30), at(10, 0))]),
                extra("Note", &[set_note(1, "x")]),
            ],
        )
        .unwrap();
        // Each pair is fine; with both halves gone there is nothing to describe.
        assert_eq!(offer.clash(&ctx, &[true, false, false], 2), None);
        assert_eq!(offer.clash(&ctx, &[false, true, false], 2), None);
        assert_eq!(offer.clash(&ctx, &[true, false, false], 1), None);
        assert_eq!(
            offer.clash(&ctx, &[true, true, false], 2).unwrap(),
            "Can't be combined with “First half” and “Second half” together."
        );
    }

    // ---- Days -------------------------------------------------------------------

    /// What the AI says: a time on the day under review.
    fn face(h: i64, m: i64) -> OnClock {
        OnClock { day: None, face: h * HOUR + m * MINUTE }
    }

    /// The date `d` days after the first of the week, as the AI writes it.
    fn date(d: i64) -> String {
        crate::format::iso_date(DAY / (24 * HOUR) + d)
    }

    fn label(d: i64) -> String {
        crate::format::day_label(DAY / (24 * HOUR) + d)
    }

    /// The moment the clock shows `h:m` on day `d` of a week without changes.
    fn on(d: i64, h: i64, m: i64) -> Millis {
        at(d * 24 + h, m)
    }

    fn worked(id: i64, d: i64, from: i64, to: i64) -> Entry {
        entry(id, A, (d * 24 + from, 0), (d * 24 + to, 0), "")
    }

    fn set_times(entry: i64, d: Option<i64>, from: (i64, i64), to: (i64, i64)) -> Value {
        serde_json::json!({ "op": "set_times", "entry": entry, "date": d.map(date),
            "start": format!("{}:{:02}", from.0, from.1), "end": format!("{}:{:02}", to.0, to.1) })
    }

    fn parsed(ops: &[Value]) -> Vec<Op<OnClock>> {
        parse_proposal(&serde_json::json!({ "operations": ops })).unwrap().ops
    }

    /// Plans what the AI sent for the `days` from [`DAY`] on, by `offset`.
    fn review(
        days: u8,
        offset: &dyn Fn(Millis) -> Millis,
        running: Option<(TaskId, Millis)>,
        entries: &[Entry],
        ops: &[Value],
    ) -> Result<Plan, Vec<String>> {
        let ctx = Context {
            entries,
            neighbours: &[],
            day_start: DAY,
            days,
            running,
            twelve_hour: false,
            merge: MergeRule { utc_offset_ms: offset, ..MERGE_15 },
            resolve: &resolve,
        };
        plan(&ctx, &parsed(ops))
    }

    fn week(entries: &[Entry], ops: &[Value]) -> Result<Plan, Vec<String>> {
        review(7, &|_| 0, None, entries, ops)
    }

    fn times(p: &Plan) -> Vec<(Millis, Millis)> {
        p.created.iter().map(|e| (e.started_at, e.ended_at)).collect()
    }

    #[test]
    fn a_days_proposal_without_dates_is_planned_as_before() {
        let es = [worked(1, 0, 9, 10)];
        let op =
            serde_json::json!({ "op": "set_times", "entry": 1, "start": "9:30", "end": "11:00" });
        assert_eq!(
            parsed(std::slice::from_ref(&op)),
            [Op::SetTimes { entry: 1, start: face(9, 30), end: face(11, 0) }]
        );
        let p = review(1, &|_| 0, None, &es, &[op]).unwrap();
        assert_eq!(times(&p), [(on(0, 9, 30), on(0, 11, 0))]);
        // Its own date may be given.
        let p = review(1, &|_| 0, None, &es, &[set_times(1, Some(0), (9, 30), (11, 0))]).unwrap();
        assert_eq!(times(&p), [(on(0, 9, 30), on(0, 11, 0))]);
    }

    #[test]
    fn a_date_outside_what_is_reviewed_is_refused() {
        let es = [worked(1, 0, 9, 10)];
        let day = review(1, &|_| 0, None, &es, &[set_times(1, Some(-1), (9, 0), (10, 0))]);
        let why = format!("1. {} is not the day under review", label(-1));
        assert_eq!(day.unwrap_err(), [why]);
        for d in [-1, 7] {
            let why = week(&es, &[set_times(1, Some(d), (9, 0), (10, 0))]).unwrap_err();
            assert_eq!(why, [format!("1. {} is outside the week under review", label(d))]);
        }
        let bad = serde_json::json!({ "op": "split", "entry": 1, "at": "9:30", "date": "Monday" });
        let why = parse_proposal(&serde_json::json!({ "operations": [bad] })).unwrap_err();
        assert_eq!(why, "operation 1: “Monday” is not a date (YYYY-MM-DD)");
    }

    #[test]
    fn a_week_needs_the_date_of_a_range_but_not_of_an_entry() {
        let es = [worked(1, 2, 9, 10)];
        for op in [
            serde_json::json!({ "op": "add", "start": "12:00", "end": "13:00", "task_id": 1 }),
            serde_json::json!({ "op": "remove_range", "start": "9:00", "end": "9:30" }),
            serde_json::json!({ "op": "move_range", "start": "9:00", "end": "9:30", "task_id": 2 }),
        ] {
            let why = week(&es, &[op]).unwrap_err();
            assert_eq!(why, ["1. give the \"date\": the week has several days"]);
        }
        let split = serde_json::json!({ "op": "split", "entry": 1, "at": "9:30" });
        let p = week(&es, &[split]).unwrap();
        assert_eq!(times(&p), [(on(2, 9, 0), on(2, 9, 30)), (on(2, 9, 30), on(2, 10, 0))]);
        let p = week(&es, &[set_times(1, None, (9, 0), (11, 0))]).unwrap();
        assert_eq!(times(&p), [(on(2, 9, 0), on(2, 11, 0))]);
        // An unknown entry is still what is said of one.
        let why = week(&es, &[set_times(9, None, (9, 0), (11, 0))]).unwrap_err();
        assert_eq!(why, ["1. unknown entry 9"]);
    }

    #[test]
    fn no_date_means_the_day_the_entry_is_on_by_then() {
        let es = [worked(1, 0, 9, 10)];
        let ops = [
            set_times(1, Some(3), (9, 0), (10, 0)),
            serde_json::json!({ "op": "split", "entry": 1, "at": "9:30" }),
        ];
        let p = week(&es, &ops).unwrap();
        assert_eq!(times(&p), [(on(3, 9, 0), on(3, 9, 30)), (on(3, 9, 30), on(3, 10, 0))]);
    }

    #[test]
    fn a_move_to_another_day_keeps_the_clock_across_a_clock_change() {
        // Clocks go forward, or back, at 2 AM on the fourth day.
        let change = on(3, 2, 0);
        for (before, after) in [(0, HOUR), (HOUR, 0)] {
            let offset = move |t: Millis| if t < change { before } else { after };
            let shown = |d, h, o: Millis| on(d, h, 0) - o;
            for (from, o_from, to, o_to) in [(1, before, 5, after), (5, after, 1, before)] {
                let mut e = worked(1, 0, 9, 10);
                (e.started_at, e.ended_at) = (shown(from, 9, o_from), shown(from, 10, o_from));
                let op = set_times(1, Some(to), (9, 0), (10, 0));
                let p = review(7, &offset, None, &[e], &[op]).unwrap();
                assert_eq!(times(&p), [(shown(to, 9, o_to), shown(to, 10, o_to))]);
            }
            // 24:00 is the midnight that ends a 23- or 25-hour day.
            let late = serde_json::json!({ "op": "add", "date": date(3), "start": "23:00",
                "end": "24:00", "task_id": 1 });
            let p = review(7, &offset, None, &[], &[late]).unwrap();
            assert_eq!(times(&p), [(shown(3, 23, after), shown(4, 0, after))]);
            // On the day of the change itself, each side of it.
            let add = serde_json::json!({ "op": "add", "date": date(3), "start": "0:30",
                "end": "1:00", "task_id": 1 });
            let later = serde_json::json!({ "op": "add", "date": date(3), "start": "9:00",
                "end": "10:00", "task_id": 1 });
            let p = review(7, &offset, None, &[], &[add, later]).unwrap();
            let half = 30 * MINUTE;
            assert_eq!(
                times(&p),
                [
                    (shown(3, 0, before) + half, shown(3, 1, before)),
                    (shown(3, 9, after), shown(3, 10, after)),
                ]
            );
        }
    }

    #[test]
    fn times_must_be_free_on_the_day_moved_to() {
        let es = [worked(1, 0, 9, 10), worked(2, 1, 9, 10)];
        let why = week(&es, &[set_times(1, Some(1), (9, 30), (10, 30))]).unwrap_err();
        let want = format!("1. {}: 09:30–10:30 overlaps an entry at 09:00–10:00", label(1));
        assert_eq!(why, [want]);
        let add = serde_json::json!({ "op": "add", "date": date(1), "start": "9:00",
            "end": "9:30", "task_id": 1 });
        let why = week(&es, &[add]).unwrap_err();
        assert!(why[0].starts_with(&format!("1. {}: 09:00–09:30 overlaps", label(1))), "{why:?}");
        // The same hours on a free day are fine.
        assert!(week(&es, &[set_times(1, Some(2), (9, 0), (10, 0))]).is_ok());
    }

    #[test]
    fn the_running_timer_says_which_day_it_started_if_another() {
        let running = Some((A, on(2, 14, 0)));
        let es = [worked(1, 0, 9, 10)];
        let op = set_times(1, Some(3), (9, 0), (10, 0));
        let why = review(7, &|_| 0, running, &es, &[op]).unwrap_err();
        assert_eq!(
            why,
            [format!(
                "1. {}: 09:00–10:00 overlaps the running timer (started 14:00 on {}); stop it \
                 first",
                label(3),
                label(2)
            )]
        );
    }

    #[test]
    fn a_days_edit_is_told_of_a_timer_started_the_next_day() {
        let running = Some((A, on(1, 0, 30)));
        let es = [worked(1, 0, 9, 10)];
        let add = serde_json::json!({ "op": "add", "start": "23:30", "end": "25:30",
            "task_id": 1 });
        let why = review(1, &|_| 0, running, &es, &[add]).unwrap_err();
        assert!(why[0].contains(&format!("(started 00:30 on {})", label(1))), "{why:?}");
    }

    #[test]
    fn only_entries_of_one_day_are_merged() {
        // Back to back over midnight, and a pair on one day.
        let es = [worked(1, 0, 23, 24), worked(2, 1, 0, 1), worked(3, 1, 1, 2)];
        let merge = |ids: [i64; 2]| serde_json::json!({ "op": "merge", "entries": ids });
        let why = week(&es, &[merge([1, 2])]).unwrap_err();
        assert_eq!(why, [format!("1. {}: only entries of the same day can be merged", label(0))]);
        assert!(week(&es, &[merge([2, 3])]).is_ok());
    }

    #[test]
    fn a_sent_entry_moved_to_another_day_keeps_its_remote_entry() {
        let es = [Entry { remote: true, ..worked(1, 0, 9, 10) }];
        let p = week(&es, &[set_times(1, Some(4), (9, 0), (10, 0))]).unwrap();
        assert_eq!(heirs(&p.created, &[(1, A)]), [Some(0)]);
        let rows: Vec<_> = p.preview.iter().map(|r| (r.change, r.started_at, r.remote)).collect();
        assert_eq!(
            rows,
            [
                (RowChange::Removed, on(0, 9, 0), None),
                (RowChange::New, on(4, 9, 0), Some(RemoteEffect::Update)),
            ]
        );
    }

    #[test]
    fn extras_may_be_on_other_days() {
        let es = [worked(1, 0, 9, 10), worked(2, 1, 9, 10)];
        let ctx = Context {
            entries: &es,
            neighbours: &[],
            day_start: DAY,
            days: 7,
            running: None,
            twelve_hour: false,
            merge: MERGE_15,
            resolve: &resolve,
        };
        let extra =
            |label: &str, op: Value| serde_json::json!({ "label": label, "operations": [op] });
        let v = serde_json::json!({
            "operations": [set_times(1, Some(2), (9, 0), (10, 0))],
            "extras": [
                extra("longer", set_times(2, None, (9, 0), (11, 0))),
                extra("outside", set_times(2, Some(9), (9, 0), (11, 0))),
                extra("earlier", set_times(1, None, (8, 0), (10, 0))),
            ],
        });
        let p = parse_proposal(&v).unwrap();
        let offer = Offer::new(&ctx, p.ops, p.extras).unwrap();
        assert_eq!(labels(&offer), ["longer", "earlier"]);
        let plan = offer.plan(&ctx, &[true, true]).unwrap();
        // The third follows the first entry to its new day.
        assert_eq!(times(&plan), [(on(1, 9, 0), on(1, 11, 0)), (on(2, 8, 0), on(2, 10, 0))]);
    }

    /// What each entry's remote log goes to: its id on the piece that takes it.
    fn takers(p: &Plan) -> Vec<(Millis, Vec<i64>)> {
        p.created.iter().map(|e| (e.started_at, e.sources.clone())).collect()
    }

    fn add(d: i64, from: &str, to: &str) -> Value {
        serde_json::json!({ "op": "add", "date": date(d), "start": from, "end": to, "task_id": 1 })
    }

    fn remove(entry: i64) -> Value {
        serde_json::json!({ "op": "remove", "entry": entry })
    }

    #[test]
    fn a_removed_sent_entry_goes_to_an_added_one_of_its_own_day() {
        let sent = |id, d, from, to| Entry { remote: true, ..worked(id, d, from, to) };
        let es = [sent(1, 0, 9, 10), sent(2, 2, 9, 10)];
        // Both removed, one added on the second's day.
        let p = week(&es, &[remove(1), remove(2), add(2, "14:00", "15:00")]).unwrap();
        assert_eq!(takers(&p), [(on(2, 14, 0), vec![2])]);
        // Added on two days: each day's own, or none.
        let p = week(&es[1..], &[remove(2), add(0, "14:00", "16:00"), add(2, "14:00", "15:00")])
            .unwrap();
        assert_eq!(takers(&p), [(on(0, 14, 0), vec![]), (on(2, 14, 0), vec![2])]);
        // Several of one day: the nearest in time.
        let day = [sent(1, 0, 9, 10), sent(2, 0, 15, 16)];
        let ops = [remove(1), remove(2), add(0, "8:00", "9:00"), add(0, "14:00", "15:00")];
        let p = week(&day, &ops).unwrap();
        assert_eq!(takers(&p), [(on(0, 8, 0), vec![1]), (on(0, 14, 0), vec![2])]);
        let p = week(&day, &[remove(1), remove(2), add(0, "14:00", "15:00")]).unwrap();
        assert_eq!(takers(&p), [(on(0, 14, 0), vec![2])]);
    }

    #[test]
    fn a_removed_sent_entry_follows_to_another_day_only_if_clearly_moved() {
        let sent = |id, d, from, to| Entry { remote: true, ..worked(id, d, from, to) };
        let one = [sent(1, 0, 9, 10)];
        let p = week(&one, &[remove(1), add(4, "14:00", "15:00")]).unwrap();
        assert_eq!(takers(&p), [(on(4, 14, 0), vec![1])], "same length");
        // Another length is other work: delete and log.
        let p = week(&one, &[remove(1), add(4, "14:00", "16:00")]).unwrap();
        assert_eq!(takers(&p), [(on(4, 14, 0), vec![])]);
        let effects: Vec<_> = p.preview.iter().map(|r| r.remote).collect();
        assert_eq!(effects, [Some(RemoteEffect::Delete), Some(RemoteEffect::Log)]);
        // Two removed, or two added: no telling which moved.
        let two = [sent(1, 0, 9, 10), worked(2, 1, 9, 10)];
        let p = week(&two, &[remove(1), remove(2), add(4, "14:00", "15:00")]).unwrap();
        assert_eq!(takers(&p), [(on(4, 14, 0), vec![])]);
        let ops = [remove(1), add(3, "14:00", "15:00"), add(4, "14:00", "15:00")];
        let p = week(&one, &ops).unwrap();
        assert_eq!(takers(&p), [(on(3, 14, 0), vec![]), (on(4, 14, 0), vec![])]);
    }

    #[test]
    fn a_date_on_an_operation_without_times_must_be_the_entrys_own() {
        let es = [worked(1, 0, 9, 10)];
        let dated = |op: &str, d: i64| {
            serde_json::json!({ "op": op, "entry": 1, "date": date(d), "note": "x",
                "minutes": 30, "task_id": 2 })
        };
        for op in ["remove", "set_note", "set_billable", "set_task"] {
            let why = review(1, &|_| 0, None, &es, &[dated(op, -1)]).unwrap_err();
            assert!(why[0].contains("is not the day under review"), "{op}: {why:?}");
            let why = week(&es, &[dated(op, 2)]).unwrap_err();
            assert_eq!(why, [format!("1. entry 1 is on {}, not {}", label(0), label(2))]);
            let why = week(&es, &[dated(op, 9)]).unwrap_err();
            assert!(why[0].contains("is outside the week"), "{why:?}");
            assert!(week(&es, &[dated(op, 0)]).is_ok(), "{op}");
            assert!(review(1, &|_| 0, None, &es, &[dated(op, 0)]).is_ok(), "{op}");
            // After a move it is the new day.
            let moved = [set_times(1, Some(2), (9, 0), (10, 0)), dated(op, 2)];
            assert!(week(&es, &moved).is_ok(), "{op}");
            let bad = serde_json::json!({ "op": op, "entry": 1, "date": "today" });
            let why = parse_proposal(&serde_json::json!({ "operations": [bad] })).unwrap_err();
            assert_eq!(why, "operation 1: “today” is not a date (YYYY-MM-DD)", "{op}");
        }
        let merge = serde_json::json!({ "op": "merge", "entries": [1, 2], "date": date(-1) });
        let why = review(1, &|_| 0, None, &es, &[merge]).unwrap_err();
        assert!(why[0].contains("is not the day under review"), "{why:?}");
    }

    #[test]
    fn a_dated_merge_is_on_its_entries_day() {
        let es = [entry(1, A, (9, 0), (10, 0), ""), entry(2, A, (10, 0), (11, 0), "")];
        let merge =
            |day| serde_json::json!({ "op": "merge", "entries": [1, 2], "date": date(day) });
        let why = week(&es, &[merge(2)]).unwrap_err();
        assert_eq!(why, [format!("1. entry 1 is on {}, not {}", label(0), label(2))]);
        assert!(week(&es, &[merge(0)]).is_ok());
    }

    #[test]
    fn an_end_past_midnight_is_the_next_morning() {
        let es = [entry(1, A, (23, 0), (25, 0), "")];
        let p = review(1, &|_| 0, None, &es, &[set_times(1, None, (22, 30), (25, 0))]).unwrap();
        assert_eq!(times(&p), [(on(0, 22, 30), on(1, 1, 0))]);
        let p = week(&es, &[set_times(1, Some(2), (23, 0), (25, 30))]).unwrap();
        assert_eq!(times(&p), [(on(2, 23, 0), on(3, 1, 30))]);
        let why = week(&es, &[set_times(1, None, (23, 0), (1, 0))]).unwrap_err();
        assert!(why[0].contains("not a valid range"), "{why:?}");
        let parse = |start: &str, end: &str| {
            let op =
                serde_json::json!({ "op": "set_times", "entry": 1, "start": start, "end": end });
            parse_proposal(&serde_json::json!({ "operations": [op] })).map(|_| ())
        };
        assert!(parse("23:00", "47:59").is_ok());
        for bad in ["48:00", "25:60", "25", "25:00 pm"] {
            assert!(parse("23:00", bad).is_err(), "{bad}");
        }
        assert!(parse("25:00", "26:00").is_err(), "a start stays within its day");
        // What people type elsewhere is as before.
        assert_eq!(parse_clock("25:00"), None);
    }

    #[test]
    fn skipped_and_repeated_times_are_planned_as_the_clock_reads_them() {
        // Clocks go forward, or back, at 2 AM on the fourth day.
        let change = on(3, 2, 0);
        let add = |from: &str, to: &str| add(3, from, to);
        let spring = |t: Millis| if t < change { 0 } else { HOUR };
        // 2:30 is skipped: the same distance after it.
        let p = review(7, &spring, None, &[], &[add("2:30", "4:00")]).unwrap();
        assert_eq!(times(&p), [(on(3, 2, 30), on(3, 3, 0))]);
        let fall = move |t: Millis| if t < change - HOUR { HOUR } else { 0 };
        // 1:30 comes twice: the first is meant.
        let p = review(7, &fall, None, &[], &[add("1:30", "3:00")]).unwrap();
        assert_eq!(times(&p), [(on(3, 0, 30), on(3, 3, 0))]);
    }

    // ---- Neighbours -------------------------------------------------------------

    fn span(from: Millis, to: Millis) -> Span {
        Span { start: from, ms: to - from }
    }

    /// Plans what the AI sent with `neighbours` outside what is under review.
    fn beside(
        days: u8,
        neighbours: &[Span],
        entries: &[Entry],
        ops: &[Value],
    ) -> Result<Plan, Vec<String>> {
        let ctx = Context {
            entries,
            neighbours,
            day_start: DAY,
            days,
            running: None,
            twelve_hour: false,
            merge: MERGE_15,
            resolve: &resolve,
        };
        plan(&ctx, &parsed(ops))
    }

    #[test]
    fn time_taken_by_a_neighbour_is_refused_and_named() {
        // Last night's, over the first midnight, and one early tomorrow.
        let near = [span(on(-1, 23, 0), on(0, 1, 0)), span(on(1, 0, 30), on(1, 1, 30))];
        let why = beside(1, &near, &[], &[add(0, "23:00", "25:00")]).unwrap_err();
        let want = format!("1. 23:00–01:00 overlaps an entry at 00:30–01:30 on {}", label(1));
        assert_eq!(why, [want]);
        let why = beside(1, &near, &[], &[add(0, "0:00", "0:30")]).unwrap_err();
        let want = format!("1. 00:00–00:30 overlaps an entry at 23:00–01:00 on {}", label(-1));
        assert_eq!(why, [want]);
        assert!(beside(1, &near, &[], &[add(0, "1:00", "24:30")]).is_ok(), "up to them is free");
        // Changing an entry, and merging.
        let es = [worked(1, 0, 9, 10)];
        let why = beside(1, &near, &es, &[set_times(1, None, (0, 45), (10, 0))]).unwrap_err();
        assert!(why[0].contains("overlaps an entry at 23:00–01:00"), "{why:?}");
        // The merged one runs on through the gap between them.
        let two = [worked(1, 0, 22, 23), entry(2, A, (23, 5), (24, 0), "")];
        let late = [span(on(0, 23, 0), on(1, 2, 0))];
        let merge = serde_json::json!({ "op": "merge", "entries": [1, 2] });
        let why = beside(1, &late, &two, &[merge]).unwrap_err();
        assert!(why[0].contains("would overlap the entry at 23:00–02:00 on"), "{why:?}");
    }

    #[test]
    fn a_neighbour_is_only_in_the_way() {
        let near = [span(on(-1, 23, 0), on(0, 1, 0))];
        let es = [worked(1, 0, 9, 10)];
        // Not listed, previewed or replaced, and a range takes none of it.
        let p = beside(1, &near, &es, &[set_times(1, None, (1, 0), (2, 0))]).unwrap();
        assert_eq!((p.superseded, p.preview.len()), (vec![1], 2));
        let cut = serde_json::json!({ "op": "remove_range", "start": "0:00", "end": "0:30" });
        let why = beside(1, &near, &es, &[cut]).unwrap_err();
        assert!(why[0].contains("no entry between"), "{why:?}");
        let why = beside(1, &near, &es, &[remove(9)]).unwrap_err();
        assert_eq!(why, ["1. unknown entry 9"]);
        // A minute one ends in is where the next may start.
        let near = [span(on(-1, 23, 0), on(0, 1, 0) + 30 * SECOND)];
        let p = beside(1, &near, &es, &[set_times(1, None, (1, 0), (2, 0))]).unwrap();
        assert_eq!(times(&p), [(on(0, 1, 0) + 30 * SECOND, on(0, 2, 0))]);
    }

    #[test]
    fn an_overnight_entry_does_not_clash_with_itself() {
        let es = [entry(1, A, (23, 0), (25, 0), "")];
        let p = beside(1, &[], &es, &[set_times(1, None, (23, 30), (25, 30))]).unwrap();
        assert_eq!(times(&p), [(on(0, 23, 30), on(1, 1, 30))]);
    }

    #[test]
    fn an_overlap_the_entry_already_had_is_no_clash() {
        // Last night's runs into this morning's, which did so before.
        let near = [span(on(-1, 23, 0), on(0, 1, 0))];
        let es = [entry(1, A, (0, 30), (2, 0), "")];
        let p = beside(1, &near, &es, &[set_times(1, None, (0, 30), (1, 30))]).unwrap();
        assert_eq!(times(&p), [(on(0, 0, 30), on(0, 1, 30))]);
        // Taking more of it is still refused.
        let why = beside(1, &near, &es, &[set_times(1, None, (0, 15), (1, 30))]).unwrap_err();
        assert!(why[0].contains("overlaps an entry at 23:00–01:00"), "{why:?}");
        // A merge takes no more than its entries had.
        let two = [entry(1, A, (0, 30), (1, 0), ""), entry(2, A, (1, 0), (2, 0), "")];
        let merge = serde_json::json!({ "op": "merge", "entries": [1, 2] });
        assert!(beside(1, &near, &two, &[merge]).is_ok());
    }

    #[test]
    fn only_time_newly_taken_up_clashes_at_apply() {
        let es = [worked(1, 0, 9, 10)];
        let longer = beside(1, &[], &es, &[set_times(1, None, (9, 0), (11, 0))]).unwrap();
        let at = |h, m, to_h, to_m| span(on(0, h, m), on(0, to_h, to_m));
        assert_eq!(longer.in_the_way(&[at(10, 30, 12, 0)]), Some(at(10, 30, 12, 0)));
        assert_eq!(longer.in_the_way(&[at(11, 0, 12, 0)]), None);
        // What was already so is left alone: a note on an overlapped entry.
        let note = serde_json::json!({ "op": "set_note", "entry": 1, "note": "x" });
        let p = beside(1, &[], &es, &[note]).unwrap();
        assert_eq!(p.in_the_way(&[at(9, 30, 12, 0)]), None);
        assert_eq!(longer.in_the_way(&[at(9, 15, 9, 45)]), None);
        // Added time is all new.
        let added = beside(1, &[], &[], &[add(0, "9:00", "10:00")]).unwrap();
        assert!(added.in_the_way(&[at(9, 59, 12, 0)]).is_some());
    }
}
