//! Times set by hand: an entry's submitted start and length, how they snap,
//! where a new entry fits in a day, and how overlapping entries are laid out.
//!
//! An entry is kept as a start and a length, so its end can never disagree
//! with them. Snapping happens once, while times are being chosen; what comes
//! out is stored as it is and never rounded or aligned again.

use crate::timeedit::parse_clock;
use crate::{HOUR, MINUTE, Millis, align_start};

/// Longest entry that can be set by hand.
pub const MAX_LENGTH: Millis = 24 * HOUR;
/// How long an entry may run past midnight when an end time before the start
/// is typed. Beyond that it is taken for a slip.
const MAX_OVERNIGHT: Millis = 12 * HOUR;

/// The submitted time of an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: Millis,
    pub ms: Millis,
}

/// Why times can't be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanError {
    EndNotAfterStart,
    TooLong,
}

impl SpanError {
    pub fn message(self) -> &'static str {
        match self {
            SpanError::EndNotAfterStart => "The end has to be after the start.",
            SpanError::TooLong => "An entry can’t be longer than 24 hours.",
        }
    }
}

impl Span {
    pub fn new(start: Millis, ms: Millis) -> Self {
        Self { start, ms }
    }

    pub fn end(self) -> Millis {
        self.start + self.ms
    }

    /// Another start; the end stays.
    pub fn with_start(self, start: Millis) -> Result<Self, SpanError> {
        Self::between(start, self.end())
    }

    /// Another end; the start stays.
    pub fn with_end(self, end: Millis) -> Result<Self, SpanError> {
        Self::between(self.start, end)
    }

    /// Another length; the start stays.
    pub fn with_length(self, ms: Millis) -> Result<Self, SpanError> {
        if ms > MAX_LENGTH {
            return Err(SpanError::TooLong);
        }
        Ok(Self { ms: ms.max(0), ..self })
    }

    fn between(start: Millis, end: Millis) -> Result<Self, SpanError> {
        if end <= start {
            return Err(SpanError::EndNotAfterStart);
        }
        Self::new(start, 0).with_length(end - start)
    }

    /// Whether they share any time. Entries that only touch do not.
    pub fn overlaps(self, other: Span) -> bool {
        self.start < other.end() && other.start < self.end()
    }
}

/// The local clock: what a wall-clock time means on a given day. Offsets come
/// from the caller, so days with a clock change are handled in one place.
#[derive(Clone, Copy)]
pub struct Clock<'a> {
    /// Local UTC offset at a time, in milliseconds.
    pub utc_offset_ms: &'a dyn Fn(Millis) -> Millis,
}

impl Clock<'_> {
    /// Milliseconds since midnight on the clock's face at `ts`.
    pub fn face(&self, ts: Millis) -> Millis {
        (ts + (self.utc_offset_ms)(ts)).rem_euclid(24 * HOUR)
    }

    /// Local midnight of the day `ts` is on.
    pub fn midnight(&self, ts: Millis) -> Millis {
        self.at(ts, 0)
    }

    /// When the clock shows `face` (since midnight, up to 24 h) on the day of
    /// `ts`. A time a clock change skips means the same distance after it.
    pub fn at(&self, ts: Millis, face: Millis) -> Millis {
        let offset = (self.utc_offset_ms)(ts);
        let wall = (ts + offset).div_euclid(24 * HOUR) * 24 * HOUR + face;
        let guess = wall - (self.utc_offset_ms)(wall - offset);
        // The offset on the other side of a change may differ from the guess's.
        let exact = wall - (self.utc_offset_ms)(guess);
        if exact + (self.utc_offset_ms)(exact) == wall { exact } else { guess.max(exact) }
    }

    /// The end that `face` means for an entry from `start`: later that day,
    /// or early the next.
    pub fn end_at(&self, start: Millis, face: Millis) -> Result<Millis, SpanError> {
        let same_day = self.at(start, face);
        if same_day > start {
            return Ok(same_day);
        }
        let next_day = self.at(self.at(start, 24 * HOUR), face);
        if next_day > start && next_day - start <= MAX_OVERNIGHT {
            Ok(next_day)
        } else {
            Err(SpanError::EndNotAfterStart)
        }
    }

    /// The start that typed text means for `span`, on the day it is on: of
    /// "2" as 2 AM and 2 PM the one before its end, nearest to the start it
    /// has. `None` if the text is not a time.
    pub fn typed_start(&self, text: &str, twelve_hour: bool, span: Span) -> Option<Millis> {
        let starts = typed_faces(text, twelve_hour)?;
        starts
            .iter()
            .map(|face| self.at(span.start, face % (24 * HOUR)))
            .min_by_key(|start| (*start >= span.end(), (start - span.start).abs()))
    }

    /// The end that typed text means for an entry from `start`: the first such
    /// time after it. `None` if the text is not a time.
    pub fn typed_end(
        &self,
        text: &str,
        twelve_hour: bool,
        start: Millis,
    ) -> Option<Result<Millis, SpanError>> {
        let faces = typed_faces(text, twelve_hour)?;
        let first = faces.iter().filter_map(|face| self.end_at(start, *face).ok()).min();
        Some(first.ok_or(SpanError::EndNotAfterStart))
    }
}

/// The times since midnight that typed text can mean: `9:30`, `930`, `9:30 pm`.
/// With a twelve-hour clock and no AM or PM, either half of the day.
fn typed_faces(text: &str, twelve_hour: bool) -> Option<Vec<Millis>> {
    let text = text.trim();
    let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let colon = match digits {
        3 | 4 => format!("{}:{}", &text[..digits - 2], &text[digits - 2..]),
        _ => text.to_string(),
    };
    let face = parse_clock(&colon)?;
    let hour = face / HOUR;
    let marked = text.to_ascii_lowercase().contains(['a', 'p']);
    // "0:30" and "14:00" are 24-hour, and so is a leading zero.
    if twelve_hour && !marked && (1..=12).contains(&hour) && !text.starts_with('0') {
        let morning = face % (12 * HOUR);
        return Some(vec![morning, morning + 12 * HOUR]);
    }
    Some(vec![face])
}

/// How far times move at once: starts follow the start alignment, lengths the
/// rounding interval. Always at least a minute.
#[derive(Clone, Copy)]
pub struct Snap<'a> {
    pub align_ms: Millis,
    pub round_ms: Millis,
    pub clock: Clock<'a>,
}

impl<'a> Snap<'a> {
    /// `align_ms` and `round_ms` as in the settings; `0` (off) is one minute.
    pub fn new(align_ms: Millis, round_ms: Millis, clock: Clock<'a>) -> Self {
        Self { align_ms: align_ms.max(MINUTE), round_ms: round_ms.max(MINUTE), clock }
    }

    /// One-minute precision, whatever the settings.
    pub fn exact(self) -> Self {
        Self { align_ms: MINUTE, round_ms: MINUTE, ..self }
    }

    /// `ts` at the nearest aligned time.
    pub fn start(&self, ts: Millis) -> Millis {
        align_start(ts, self.align_ms, (self.clock.utc_offset_ms)(ts))
    }

    /// `ms` as the nearest number of whole intervals, at least one.
    pub fn length(&self, ms: Millis) -> Millis {
        let n = (ms.max(0) + self.round_ms / 2) / self.round_ms;
        // The longest that is still a whole number of intervals.
        n.clamp(1, MAX_LENGTH / self.round_ms) * self.round_ms
    }

    /// Dragged as a whole so that it starts near `start`: same length.
    pub fn move_to(&self, span: Span, start: Millis) -> Span {
        Span { start: self.start(start), ..span }
    }

    /// Top edge dragged to `start`: the end stays.
    pub fn drag_start(&self, span: Span, start: Millis) -> Span {
        let ms = self.length(span.end() - start);
        Span { start: span.end() - ms, ms }
    }

    /// Bottom edge dragged to `end`: the start stays.
    pub fn drag_end(&self, span: Span, end: Millis) -> Span {
        Span { ms: self.length(end - span.start), ..span }
    }

    /// Moves to the next aligned time earlier or later.
    pub fn step(&self, span: Span, later: bool) -> Span {
        let near = self.start(span.start);
        let start = match later {
            true if near > span.start => near,
            true => self.start(near + self.align_ms),
            false if near < span.start => near,
            false => self.start(near - self.align_ms),
        };
        Span { start, ..span }
    }

    /// Makes the length the next whole number of intervals longer or shorter,
    /// at least one. `from_start` moves the start, otherwise the end.
    pub fn step_length(&self, span: Span, longer: bool, from_start: bool) -> Span {
        let n = if longer {
            span.ms.div_euclid(self.round_ms) + 1
        } else {
            (span.ms - 1).div_euclid(self.round_ms)
        };
        let ms = n * self.round_ms;
        if ms > MAX_LENGTH || n < 1 {
            return span;
        }
        Span { start: if from_start { span.end() - ms } else { span.start }, ms }
    }
}

/// Where an entry of `ms` fits between the `busy` ones in `[from, to)`: the
/// free aligned start nearest to `near`. If alignment leaves no room, to the
/// minute; if nothing is free, at `near` over whatever is there.
pub fn free_span(
    busy: &[Span],
    (from, to): (Millis, Millis),
    ms: Millis,
    near: Millis,
    snap: &Snap<'_>,
) -> Span {
    let mut busy: Vec<Span> = busy.iter().copied().filter(|b| b.ms > 0).collect();
    busy.sort_by_key(|b| b.start);
    let mut gaps = Vec::new();
    let mut free = from;
    for b in busy {
        gaps.push((free, b.start.min(to)));
        free = free.max(b.end());
    }
    gaps.push((free, to));

    for snap in [*snap, snap.exact()] {
        // Nearest aligned start in the gap that still leaves `ms`.
        let fit = |&(lo, hi): &(Millis, Millis)| {
            let last = hi - ms;
            if last < lo {
                return None;
            }
            let mut start = snap.start(near.clamp(lo, last));
            if start < lo {
                start = snap.start(start + snap.align_ms);
            } else if start > last {
                start = snap.start(start - snap.align_ms);
            }
            (lo..=last).contains(&start).then_some(start)
        };
        if let Some(start) = gaps.iter().filter_map(fit).min_by_key(|s| (s - near).abs()) {
            return Span { start, ms };
        }
    }
    Span { start: snap.start(near.clamp(from, to.max(from))), ms }
}

/// Where an entry goes beside the ones it shares time with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lane {
    pub column: usize,
    /// Columns in its group; an entry on its own has one.
    pub columns: usize,
}

/// Puts entries side by side, as few columns as possible: each takes the first
/// column free at its start, and entries that overlap, directly or through
/// others, share one set of columns.
pub fn lanes(spans: &[Span]) -> Vec<Lane> {
    let mut order: Vec<usize> = (0..spans.len()).collect();
    order.sort_by_key(|&i| (spans[i].start, std::cmp::Reverse(spans[i].ms), i));
    let mut out = vec![Lane { column: 0, columns: 1 }; spans.len()];
    let mut group: Vec<usize> = Vec::new();
    // When each column of the group is free again.
    let mut ends: Vec<Millis> = Vec::new();
    let close = |group: &mut Vec<usize>, columns: usize, out: &mut Vec<Lane>| {
        for i in group.drain(..) {
            out[i].columns = columns;
        }
    };
    for i in order {
        let s = spans[i];
        if ends.iter().all(|end| *end <= s.start) {
            close(&mut group, ends.len(), &mut out);
            ends.clear();
        }
        let column = ends.iter().position(|end| *end <= s.start).unwrap_or_else(|| {
            ends.push(0);
            ends.len() - 1
        });
        ends[column] = s.end();
        out[i].column = column;
        group.push(i);
    }
    close(&mut group, ends.len(), &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2025-11-24 16:00 UTC.
    const T: Millis = 1_764_000_000_000;
    const UTC: Clock<'static> = Clock { utc_offset_ms: &|_| 0 };

    fn snap(align: i64, round: i64) -> Snap<'static> {
        Snap::new(align * MINUTE, round * MINUTE, UTC)
    }

    /// `from`/`to`: minutes after [`T`].
    fn span(from: i64, to: i64) -> Span {
        Span::new(T + from * MINUTE, (to - from) * MINUTE)
    }

    #[test]
    fn each_field_keeps_the_right_one() {
        let s = span(0, 60);
        assert_eq!(s.with_start(T + 15 * MINUTE), Ok(span(15, 60)), "the end stays");
        assert_eq!(s.with_end(T + 90 * MINUTE), Ok(span(0, 90)), "the start stays");
        assert_eq!(s.with_length(5 * MINUTE), Ok(span(0, 5)), "the start stays");
    }

    #[test]
    fn invalid_times_are_refused() {
        let s = span(0, 60);
        assert_eq!(s.with_start(s.end()), Err(SpanError::EndNotAfterStart));
        assert_eq!(s.with_start(s.end() + 1), Err(SpanError::EndNotAfterStart));
        assert_eq!(s.with_end(s.start), Err(SpanError::EndNotAfterStart));
        assert_eq!(s.with_length(MAX_LENGTH + 1), Err(SpanError::TooLong));
        assert_eq!(s.with_end(s.start + MAX_LENGTH + 1), Err(SpanError::TooLong));
        assert_eq!(s.with_length(-5).unwrap().ms, 0);
    }

    #[test]
    fn moving_keeps_the_length_and_follows_the_alignment() {
        // An odd length survives; only the start snaps.
        let s = Span::new(T, 37 * MINUTE + 12_000);
        for (to, want) in [(2, 0), (3, 5), (-2, 0), (-3, -5), (61, 60)] {
            let moved = snap(5, 15).move_to(s, T + to * MINUTE);
            assert_eq!(moved, Span { start: T + want * MINUTE, ..s }, "{to}");
        }
    }

    #[test]
    fn resizing_rounds_the_length_not_the_edge() {
        // Starts at :05, so quarter-hour lengths end at :20, :35, …
        let s = span(5, 35);
        let snap = snap(5, 15);
        assert_eq!(snap.drag_end(s, T + 41 * MINUTE), span(5, 35));
        assert_eq!(snap.drag_end(s, T + 43 * MINUTE), span(5, 50), "nearest, either way");
        assert_eq!(snap.drag_start(s, T - MINUTE), span(5, 35));
        assert_eq!(snap.drag_start(s, T - 4 * MINUTE), span(-10, 35), "the end stays");
        // Dragged past the other edge: one interval is left.
        assert_eq!(snap.drag_end(s, T - HOUR), span(5, 20));
        assert_eq!(snap.drag_start(s, T + 2 * HOUR), span(20, 35));
    }

    #[test]
    fn option_or_a_disabled_setting_is_one_minute() {
        let s = span(0, 30);
        for snap in [snap(5, 15).exact(), snap(0, 0)] {
            assert_eq!(snap.move_to(s, T + 7 * MINUTE + 20_000), span(7, 37));
            assert_eq!(snap.drag_end(s, T + 41 * MINUTE), span(0, 41));
            assert_eq!(snap.drag_start(s, T + 4 * MINUTE), span(4, 30));
            assert_eq!(snap.step(s, true), span(1, 31));
        }
        // Each setting on its own.
        assert_eq!(snap(0, 15).move_to(s, T + 7 * MINUTE), span(7, 37));
        assert_eq!(snap(5, 0).drag_end(s, T + 41 * MINUTE), span(0, 41));
    }

    #[test]
    fn steps_go_to_the_next_multiple() {
        let snap = snap(15, 15);
        assert_eq!(snap.step(span(0, 20), true), span(15, 35));
        assert_eq!(snap.step(span(0, 20), false), span(-15, 5));
        // Off the grid, the first step only gets back on it.
        assert_eq!(snap.step(span(4, 20), true), span(15, 31));
        assert_eq!(snap.step(span(4, 20), false), span(0, 16));
        assert_eq!(snap.step(span(11, 20), true), span(15, 24));
        assert_eq!(snap.step(span(11, 20), false), span(0, 9));

        assert_eq!(snap.step_length(span(0, 30), true, false), span(0, 45));
        assert_eq!(snap.step_length(span(0, 30), false, false), span(0, 15));
        assert_eq!(snap.step_length(span(0, 37), true, false), span(0, 45));
        assert_eq!(snap.step_length(span(0, 37), false, false), span(0, 30));
        assert_eq!(snap.step_length(span(0, 30), true, true), span(-15, 30));
        assert_eq!(snap.step_length(span(0, 30), false, true), span(15, 30));
        assert_eq!(snap.step_length(span(0, 15), false, false), span(0, 15), "one is left");
        assert_eq!(snap.step_length(span(0, 24 * 60), true, false), span(0, 24 * 60));
    }

    #[test]
    fn alignment_follows_the_local_clock() {
        // Nepal, UTC+5:45: 16:00 UTC is 21:45.
        let clock = Clock { utc_offset_ms: &|_| (5 * 60 + 45) * MINUTE };
        let snap = Snap::new(30 * MINUTE, 15 * MINUTE, clock);
        assert_eq!(snap.start(T), T + 15 * MINUTE);
        assert_eq!(clock.face(T), (21 * 60 + 45) * MINUTE);
        assert_eq!(clock.at(T, 9 * HOUR), T - (12 * 60 + 45) * MINUTE);
    }

    #[test]
    fn typed_ends_may_run_past_midnight() {
        let eleven_pm = T + 7 * HOUR;
        assert_eq!(UTC.end_at(eleven_pm, 23 * HOUR + 30 * MINUTE), Ok(T + 7 * HOUR + 30 * MINUTE));
        assert_eq!(UTC.end_at(eleven_pm, HOUR), Ok(T + 9 * HOUR));
        assert_eq!(UTC.end_at(eleven_pm, 24 * HOUR), Ok(T + 8 * HOUR));
        assert_eq!(UTC.end_at(eleven_pm, 0), Ok(T + 8 * HOUR));
        // 3 PM is not the end of something that began at 4 PM.
        assert_eq!(UTC.end_at(T, 15 * HOUR), Err(SpanError::EndNotAfterStart));
        assert_eq!(UTC.end_at(T, 16 * HOUR), Err(SpanError::EndNotAfterStart));
    }

    #[test]
    fn typed_times_are_read_like_people_write_them() {
        let at = |h: i64, m: i64| T + (h - 16) * HOUR + m * MINUTE;
        let pm = Span::new(at(13, 45), HOUR);
        for (text, want) in [
            ("13:30", Some(at(13, 30))),
            ("1330", Some(at(13, 30))),
            ("1:30 pm", Some(at(13, 30))),
            ("130p", Some(at(13, 30))),
            ("9", Some(at(9, 0))),
            ("24:00", Some(at(0, 0))),
            ("25:00", None),
            ("9:75", None),
            ("", None),
            ("soon", None),
        ] {
            assert_eq!(UTC.typed_start(text, false, pm), want, "{text}");
        }
        // Without AM or PM, the half of the day the entry is in.
        assert_eq!(UTC.typed_start("2:30", true, pm), Some(at(14, 30)));
        assert_eq!(UTC.typed_start("2:30 am", true, pm), Some(at(2, 30)));
        assert_eq!(UTC.typed_start("02:30", true, pm), Some(at(2, 30)));
        assert_eq!(UTC.typed_end("2:30", true, pm.start), Some(Ok(at(14, 30))));
        assert_eq!(UTC.typed_end("2:30", false, pm.start), Some(Err(SpanError::EndNotAfterStart)));
        assert_eq!(UTC.typed_end("12", true, at(9, 0)), Some(Ok(at(12, 0))));
        assert_eq!(UTC.typed_end("12", true, at(22, 0)), Some(Ok(at(24, 0))));
        assert_eq!(UTC.typed_end("x", true, pm.start), None);
    }

    /// US Eastern around the 2026 changes: 8 March 07:00 UTC and
    /// 1 November 06:00 UTC.
    fn eastern(ts: Millis) -> Millis {
        const SPRING: Millis = 1_772_953_200_000;
        const AUTUMN: Millis = 1_793_512_800_000;
        if (SPRING..AUTUMN).contains(&ts) { -4 * HOUR } else { -5 * HOUR }
    }

    #[test]
    fn days_with_a_clock_change() {
        let clock = Clock { utc_offset_ms: &eastern };
        let spring_midnight = 1_772_953_200_000 - 2 * HOUR;
        let noon = spring_midnight + 11 * HOUR; // 23-hour day
        assert_eq!(clock.midnight(noon), spring_midnight);
        assert_eq!(clock.at(noon, 9 * HOUR), spring_midnight + 8 * HOUR);
        assert_eq!(clock.at(noon, 24 * HOUR), spring_midnight + 23 * HOUR);
        assert_eq!(clock.at(noon, HOUR), spring_midnight + HOUR);
        // 2:30 does not exist: 3:30 is meant.
        assert_eq!(clock.at(noon, 2 * HOUR + 30 * MINUTE), spring_midnight + 150 * MINUTE);

        let autumn_midnight = 1_793_512_800_000 - 2 * HOUR;
        let noon = autumn_midnight + 13 * HOUR; // 25-hour day
        assert_eq!(clock.midnight(noon), autumn_midnight);
        assert_eq!(clock.midnight(autumn_midnight), autumn_midnight);
        assert_eq!(clock.at(noon, 9 * HOUR), autumn_midnight + 10 * HOUR);
        assert_eq!(clock.at(noon, 24 * HOUR), autumn_midnight + 25 * HOUR);
        assert_eq!(clock.at(autumn_midnight, 9 * HOUR), autumn_midnight + 10 * HOUR);
        // Across the change an hour of work stays an hour.
        let s = Span::new(autumn_midnight + 90 * MINUTE, HOUR);
        assert_eq!(clock.face(s.end()), HOUR + 30 * MINUTE);
    }

    #[test]
    fn a_new_entry_goes_to_the_nearest_gap_it_fits() {
        let day = (T, T + 8 * HOUR);
        let snap = snap(15, 15);
        let free = |busy: &[Span], near: i64| {
            let s = free_span(busy, day, 15 * MINUTE, T + near * MINUTE, &snap);
            (s.start - T) / MINUTE
        };
        assert_eq!(free(&[], 60), 60);
        assert_eq!(free(&[], 7), 0, "aligned");
        assert_eq!(free(&[span(60, 120)], 80), 45, "nearest before");
        assert_eq!(free(&[span(60, 120)], 90), 120, "nearest after");
        // Ten minutes are too few, and the gap from 125 starts aligned at 135.
        assert_eq!(free(&[span(0, 60), span(70, 125)], 60), 135);
        // Only an unaligned gap is left.
        assert_eq!(free(&[span(0, 50), span(70, 8 * 60)], 0), 50);
        // The whole day is taken: on top of it rather than nowhere.
        assert_eq!(free(&[span(0, 8 * 60)], 60), 60);
        // Never past the end.
        assert_eq!(free(&[], 9 * 60), 8 * 60 - 15);
        // Busy time that overlaps itself, or lies outside.
        assert_eq!(free(&[span(-60, 30), span(10, 20), span(500, 600)], 0), 30);
    }

    #[test]
    fn overlap_needs_shared_time() {
        assert!(span(0, 30).overlaps(span(29, 40)));
        assert!(span(0, 30).overlaps(span(10, 20)));
        assert!(!span(0, 30).overlaps(span(30, 40)));
    }

    #[test]
    fn overlapping_entries_share_columns() {
        let at = |column, columns| Lane { column, columns };
        assert_eq!(lanes(&[]), vec![]);
        assert_eq!(lanes(&[span(0, 30), span(30, 60)]), vec![at(0, 1), at(0, 1)]);
        // 3 starts after 2 has ended and reuses its column.
        assert_eq!(
            lanes(&[span(0, 60), span(10, 20), span(30, 40), span(60, 70)]),
            vec![at(0, 2), at(1, 2), at(1, 2), at(0, 1)]
        );
        // Order of the input does not matter; equal starts put the longer first.
        assert_eq!(lanes(&[span(0, 10), span(0, 60)]), vec![at(1, 2), at(0, 2)]);
        // Chained overlaps are one group.
        assert_eq!(
            lanes(&[span(0, 20), span(10, 40), span(30, 50)]),
            vec![at(0, 2), at(1, 2), at(0, 2)]
        );
    }
}
