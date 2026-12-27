//! Natural-language time edits, made safe.
//!
//! The AI never touches the database. It proposes a list of [`Op`]s (parsed
//! from JSON by [`parse_proposal`]); [`plan`] validates them against the day's
//! entries and computes the result deterministically. The app shows that
//! result as a preview and, once approved, storage applies it: every entry
//! that changes is *superseded* (kept, hidden, restorable) and replaced by new
//! rows, so the original tracking data is never modified or lost and an edit
//! can always be undone.
//!
//! Times are local wall-clock `HH:MM` on the day under review; durations are
//! whole minutes. Pieces are always contiguous (`end = start + actual`), so a
//! merged entry starts where the first one started and lasts as long as the
//! merged entries together.

use std::collections::{BTreeSet, HashSet};

use serde_json::Value;

use crate::{MINUTE, MergeCandidate, MergeRule, Millis, SECOND, TaskId};

/// Pieces shorter than this are dropped (same floor as the tracker's
/// minimum session length).
pub const MIN_PIECE: Millis = 5 * SECOND;

/// One recorded session on the day under review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: i64,
    pub task_id: TaskId,
    pub started_at: Millis,
    pub ended_at: Millis,
    pub billable_ms: Millis,
    /// The billable time was set by hand.
    pub edited: bool,
    pub note: String,
    /// A request for it is in flight or queued: must not change. (Entries
    /// already at the provider can change; storage turns that into updates
    /// and deletions of the remote entries.)
    pub locked: bool,
    /// Already at the provider (sent), so replacing it updates or deletes
    /// the remote entry.
    pub remote: bool,
}

/// How an operation names a task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskRef {
    Id(TaskId),
    /// Free text, resolved by the app (fuzzy search over the task catalog).
    Query(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Remove a time range from whatever overlaps it (a break, lunch,
    /// "carve out 15 minutes"). `entries` limits it to those entries.
    RemoveRange {
        start: Millis,
        end: Millis,
        entries: Vec<i64>,
    },
    /// Reassign a time range to another task.
    MoveRange {
        start: Millis,
        end: Millis,
        entries: Vec<i64>,
        task: TaskRef,
        note: Option<String>,
    },
    /// Add time that was not tracked. Must not overlap other entries.
    Add {
        start: Millis,
        end: Millis,
        task: TaskRef,
        note: String,
    },
    /// Split an entry in two at `at`.
    Split {
        entry: i64,
        at: Millis,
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
        start: Millis,
        end: Millis,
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
}

/// What the edit is evaluated against.
pub struct Context<'a> {
    pub entries: &'a [Entry],
    /// Local midnight of the day under review, as UTC millis.
    pub day_start: Millis,
    /// A running session (task, start) — its time cannot be edited.
    pub running: Option<(TaskId, Millis)>,
    /// Write times in error messages as `2:05 PM` rather than `14:05`.
    pub twelve_hour: bool,
    /// Which entries may be merged.
    pub merge: MergeRule<'a>,
    /// Resolves [`TaskRef`]s; `None` = no such task.
    pub resolve: &'a dyn Fn(&TaskRef) -> Option<TaskId>,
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
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.superseded.is_empty() && self.created.is_empty()
    }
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
    changed: bool,
    locked: bool,
}

/// Validates `ops` and computes the result. Operations apply in order; an
/// entry id refers to everything that entry has become so far (both halves
/// after a split, the merged entry after a merge). All problems are reported
/// together, each prefixed with the operation number.
pub fn plan(ctx: &Context<'_>, ops: &[Op]) -> Result<Plan, Vec<String>> {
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
            changed: false,
            locked: e.locked,
        })
        .collect();
    let mut errors = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        if let Err(e) = apply(ctx, &mut pieces, op) {
            errors.push(format!("{}. {e}", i + 1));
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(finish(ctx, pieces))
}

fn apply(ctx: &Context<'_>, pieces: &mut Vec<Piece>, op: &Op) -> Result<(), String> {
    let hm = |t: Millis| crate::format::time_of_day(t - ctx.day_start, ctx.twelve_hour);
    let check_range = |start: Millis, end: Millis| -> Result<(), String> {
        if end <= start {
            return Err(format!("{}–{} is not a valid range", hm(start), hm(end)));
        }
        if let Some((_, since)) = ctx.running
            && end > since
        {
            return Err(format!(
                "{}–{} overlaps the running timer (started {}); stop it first",
                hm(start),
                hm(end),
                hm(since)
            ));
        }
        Ok(())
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
            pieces.push(Piece {
                sources: Vec::new(),
                task_id,
                start: *start,
                end: *end,
                note: note.trim().to_string(),
                billable: None,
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
            pieces.push(Piece {
                sources,
                task_id,
                start,
                end,
                note,
                billable: None,
                changed: true,
                locked: false,
            });
        }
        Op::SetTimes { entry, start, end } => {
            check_range(*start, *end)?;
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
                others().map(|p| p.end).find(|&e| same_minute(*start, e)).unwrap_or(*start)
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
            sources: p.sources.clone(),
        })
        .collect();
    let remote: Vec<(i64, TaskId)> = ctx
        .entries
        .iter()
        .filter(|e| e.remote && superseded.contains(&e.id))
        .map(|e| (e.id, e.task_id))
        .collect();
    // An entry removed and added again at another time is the same entry: let
    // the added one take over the remote entry. Logging it anew and deleting
    // the old one takes two requests, and the time counts twice if only the
    // first succeeds.
    let taken = heirs(&created, &remote);
    for (r, (id, task)) in remote.iter().enumerate() {
        if !taken.contains(&Some(r))
            && let Some(e) = created.iter_mut().find(|e| e.sources.is_empty() && e.task_id == *task)
        {
            e.sources.push(*id);
        }
    }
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
    Plan { superseded, created, preview, remote }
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

// ---- JSON ---------------------------------------------------------------------

/// The reply the AI must produce. `ops` is the *complete* proposal for the
/// conversation so far (each revision replaces the previous one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    pub reply: String,
    pub ops: Vec<Op>,
}

/// JSON schema for [`Proposal`], strict-mode compatible (every field
/// required, nullable where optional).
pub fn proposal_schema() -> Value {
    let nullable = |t: &str| serde_json::json!({ "type": [t, "null"] });
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["reply", "operations"],
        "properties": {
            "reply": { "type": "string" },
            "operations": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["op", "entry", "entries", "start", "end", "at", "task_id",
                                 "task_query", "note", "minutes"],
                    "properties": {
                        "op": { "type": "string", "enum": [
                            "remove_range", "move_range", "add", "split", "merge",
                            "set_times", "set_note", "set_billable", "set_task", "remove"] },
                        "entry": nullable("integer"),
                        "entries": { "type": ["array", "null"], "items": { "type": "integer" } },
                        "start": nullable("string"),
                        "end": nullable("string"),
                        "at": nullable("string"),
                        "task_id": nullable("integer"),
                        "task_query": nullable("string"),
                        "note": nullable("string"),
                        "minutes": nullable("integer"),
                    }
                }
            }
        }
    })
}

/// Parses the AI's JSON into a [`Proposal`]. Times are resolved against
/// `day_start`. Unknown or malformed operations are errors, not skipped.
pub fn parse_proposal(v: &Value, day_start: Millis) -> Result<Proposal, String> {
    let reply = v.get("reply").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let ops = v
        .get("operations")
        .and_then(Value::as_array)
        .ok_or("the response has no operations list")?
        .iter()
        .enumerate()
        .map(|(i, o)| parse_op(o, day_start).map_err(|e| format!("operation {}: {e}", i + 1)))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Proposal { reply, ops })
}

fn parse_op(o: &Value, day: Millis) -> Result<Op, String> {
    let s = |k: &str| o.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let int = |k: &str| o.get(k).and_then(Value::as_i64);
    let time = |k: &str| -> Result<Millis, String> {
        let raw = s(k).ok_or_else(|| format!("missing {k}"))?;
        parse_clock(raw).map(|t| day + t).ok_or_else(|| format!("“{raw}” is not a time"))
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
    Ok(match s("op").ok_or("missing op")? {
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
    use crate::{HOUR, RoundingMode, RoundingPolicy};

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
            note: note.into(),
            locked: false,
            remote: false,
        }
    }

    fn sent(id: i64, task: TaskId, from: (i64, i64), to: (i64, i64)) -> Entry {
        Entry { remote: true, ..entry(id, task, from, to, "") }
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
            day_start: DAY,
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
            day_start: DAY,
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
        let p = parse_proposal(&v, DAY).unwrap();
        assert_eq!(p.reply, "Removed lunch.");
        assert_eq!(
            p.ops,
            vec![
                Op::RemoveRange { start: at(12, 0), end: at(12, 45), entries: vec![] },
                Op::SetTask { entry: 3, task: TaskRef::Query("fix login".into()) },
            ]
        );
        let bad = serde_json::json!({"reply":"","operations":[{"op":"explode"}]});
        assert!(parse_proposal(&bad, DAY).unwrap_err().contains("unknown operation"));
        assert!(proposal_schema()["properties"]["operations"]["items"]["required"].is_array());
    }
}
