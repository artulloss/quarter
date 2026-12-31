//! Three-way merge of one time entry: what was last sent to the provider, what
//! Quarter has now and what the provider has now.

use crate::{MINUTE, Millis, RemoteTime};

/// What is merged on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Field {
    Task,
    /// Start and duration together.
    Time,
    Note,
    Billable,
}

const FIELDS: [Field; 4] = [Field::Task, Field::Time, Field::Note, Field::Billable];

/// One side's version of an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Values {
    /// The provider's task id.
    pub task: String,
    /// `None`: unknown or without one.
    pub start: Option<Millis>,
    pub minutes: i64,
    pub note: String,
    pub billable: bool,
}

impl From<&RemoteTime> for Values {
    fn from(t: &RemoteTime) -> Self {
        Self {
            task: t.task_id.clone(),
            start: t.started_at,
            minutes: t.minutes,
            note: t.description.clone(),
            billable: t.billable,
        }
    }
}

/// What both sides are compared against.
#[derive(Clone, Copy, Debug)]
pub struct Base<'a> {
    /// `None`: what was last sent is not known. An empty task in it is not
    /// known either, nor is a missing start once the provider has one.
    pub sent: Option<&'a Values>,
    /// An update may have landed since.
    pub unsure: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Merged {
    /// Conflicting fields hold Quarter's value.
    pub values: Values,
    /// Taken from the provider: ours changes.
    pub taken: Vec<Field>,
    pub conflicts: Vec<Field>,
}

/// Combines what changed on either side; a field changed differently on both
/// is a conflict.
pub fn merge(base: Base<'_>, ours: &Values, theirs: &Values) -> Merged {
    let mut taken = Vec::new();
    let mut conflicts = Vec::new();
    for field in FIELDS {
        if equal(field, ours, theirs) {
            continue;
        }
        // A base that lacks what the provider now has can't say who changed it.
        let sent = base.sent.filter(|sent| match field {
            Field::Task => !sent.task.is_empty(),
            Field::Time => sent.start.is_some() || theirs.start.is_none(),
            Field::Note | Field::Billable => true,
        });
        match sent {
            Some(sent) if equal(field, theirs, sent) => {}
            Some(sent) if equal(field, ours, sent) && !base.unsure => taken.push(field),
            _ => conflicts.push(field),
        }
    }
    Merged { values: with_fields(ours, theirs, &taken), taken, conflicts }
}

/// `ours` with `fields` replaced by `theirs`' value. A start or task `theirs`
/// doesn't have leaves ours.
pub fn with_fields(ours: &Values, theirs: &Values, fields: &[Field]) -> Values {
    let mut out = ours.clone();
    for field in fields {
        match field {
            Field::Task if theirs.task.is_empty() => {}
            Field::Task => out.task = theirs.task.clone(),
            Field::Time => {
                out.start = theirs.start.or(ours.start);
                out.minutes = theirs.minutes;
            }
            Field::Note => out.note = theirs.note.clone(),
            Field::Billable => out.billable = theirs.billable,
        }
    }
    out
}

/// Whether nothing differs that the provider can say.
pub fn same(a: &Values, b: &Values) -> bool {
    FIELDS.into_iter().all(|field| equal(field, a, b))
}

/// Starts count to the whole minute (none are sent with seconds), and notes
/// without their line ending style or outer space. A missing start or an empty
/// task says nothing: it matches any value. That is meant for the provider's
/// side; `merge` doesn't use it to fill in what its base lacks.
fn equal(field: Field, a: &Values, b: &Values) -> bool {
    let note = |v: &Values| v.note.replace("\r\n", "\n").trim().to_string();
    match field {
        Field::Task => a.task.is_empty() || b.task.is_empty() || a.task == b.task,
        Field::Time => {
            a.minutes == b.minutes
                && a.start
                    .zip(b.start)
                    .is_none_or(|(a, b)| a.div_euclid(MINUTE) == b.div_euclid(MINUTE))
        }
        Field::Note => note(a) == note(b),
        Field::Billable => a.billable == b.billable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NINE: Millis = 9 * crate::HOUR;

    fn base_values() -> Values {
        Values {
            task: "1".into(),
            start: Some(NINE),
            minutes: 60,
            note: "a\nb".into(),
            billable: true,
        }
    }

    fn change(mut v: Values, field: Field, n: i64) -> Values {
        match field {
            Field::Task => v.task = (1 + n).to_string(),
            Field::Time => v.minutes = 60 + n,
            Field::Note => v.note = format!("note {n}"),
            Field::Billable => v.billable = n % 2 == 0,
        }
        v
    }

    fn known(sent: &Values) -> Base<'_> {
        Base { sent: Some(sent), unsure: false }
    }

    fn merged(values: Values, taken: &[Field], conflicts: &[Field]) -> Merged {
        Merged { values, taken: taken.into(), conflicts: conflicts.into() }
    }

    #[test]
    fn nothing_changed() {
        let b = base_values();
        assert_eq!(merge(known(&b), &b, &b), merged(b.clone(), &[], &[]));
    }

    #[test]
    fn a_change_on_their_side_is_taken() {
        let b = base_values();
        for f in FIELDS {
            let theirs = change(b.clone(), f, 1);
            assert_eq!(merge(known(&b), &b, &theirs), merged(theirs.clone(), &[f], &[]), "{f:?}");
        }
        // Start alone is a change of the time too.
        let theirs = Values { start: Some(NINE + MINUTE), ..b.clone() };
        assert_eq!(merge(known(&b), &b, &theirs), merged(theirs.clone(), &[Field::Time], &[]));
    }

    #[test]
    fn a_change_on_our_side_is_kept() {
        let b = base_values();
        for f in FIELDS {
            let ours = change(b.clone(), f, 1);
            assert_eq!(merge(known(&b), &ours, &b), merged(ours.clone(), &[], &[]), "{f:?}");
        }
    }

    #[test]
    fn different_changes_to_one_field_conflict_and_keep_ours() {
        // Billable has only two values, so both sides can't change it apart.
        let b = base_values();
        for f in [Field::Task, Field::Time, Field::Note] {
            let ours = change(b.clone(), f, 1);
            let theirs = change(b.clone(), f, 2);
            assert_eq!(merge(known(&b), &ours, &theirs), merged(ours.clone(), &[], &[f]), "{f:?}");
        }
    }

    #[test]
    fn changes_to_different_fields_are_combined() {
        let b = base_values();
        let ours = change(change(b.clone(), Field::Note, 1), Field::Task, 1);
        let theirs = change(change(b.clone(), Field::Time, 1), Field::Billable, 1);
        let both = change(change(ours.clone(), Field::Time, 1), Field::Billable, 1);
        assert_eq!(
            merge(known(&b), &ours, &theirs),
            merged(both, &[Field::Time, Field::Billable], &[])
        );
        // Taken, kept and conflicting fields at once.
        let theirs = change(change(b.clone(), Field::Note, 2), Field::Time, 1);
        assert_eq!(
            merge(known(&b), &ours, &theirs),
            merged(change(ours.clone(), Field::Time, 1), &[Field::Time], &[Field::Note])
        );
    }

    #[test]
    fn the_same_new_value_is_nothing_to_do() {
        let b = base_values();
        for f in FIELDS {
            let new = change(b.clone(), f, 1);
            assert_eq!(merge(known(&b), &new, &new), merged(new.clone(), &[], &[]), "{f:?}");
        }
    }

    #[test]
    fn seconds_line_endings_and_outer_space_are_ignored() {
        let b = base_values();
        let ours = Values { start: Some(NINE + 42_000), note: "a\nb\n".into(), ..b.clone() };
        let theirs = Values { note: " a\r\nb".into(), ..b.clone() };
        assert!(same(&ours, &theirs));
        assert_eq!(merge(known(&b), &ours, &theirs), merged(ours.clone(), &[], &[]));
        assert_eq!(
            merge(Base { sent: None, unsure: true }, &ours, &theirs),
            merged(ours.clone(), &[], &[])
        );
        // What is kept stays exactly ours when something else is taken.
        let theirs = change(theirs, Field::Billable, 1);
        let got = merge(known(&b), &ours, &theirs);
        assert_eq!(got.values, change(ours.clone(), Field::Billable, 1));
    }

    #[test]
    fn an_unsure_update_never_takes_theirs() {
        let b = base_values();
        let unsure = Base { sent: Some(&b), unsure: true };
        for f in FIELDS {
            let other = change(b.clone(), f, 1);
            // Neither the last known value nor ours.
            assert_eq!(merge(unsure, &b, &other), merged(b.clone(), &[], &[f]), "{f:?}");
            // Theirs is still the last known value: ours is a change.
            assert_eq!(merge(unsure, &other, &b), merged(other.clone(), &[], &[]), "{f:?}");
            assert_eq!(merge(unsure, &other, &other), merged(other.clone(), &[], &[]), "{f:?}");
        }
    }

    #[test]
    fn without_a_known_base_every_difference_conflicts() {
        let b = base_values();
        let unknown = Base { sent: None, unsure: false };
        for f in FIELDS {
            let other = change(b.clone(), f, 1);
            assert_eq!(merge(unknown, &b, &other), merged(b.clone(), &[], &[f]), "{f:?}");
        }
        assert_eq!(merge(unknown, &b, &b), merged(b.clone(), &[], &[]));
    }

    #[test]
    fn a_missing_start_compares_by_minutes_and_keeps_ours() {
        let b = base_values();
        let ours = Values { start: Some(NINE + 42_000), ..b.clone() };
        let theirs = Values { start: None, ..b.clone() };
        assert!(same(&ours, &theirs) && same(&theirs, &ours));
        assert_eq!(merge(known(&b), &ours, &theirs), merged(ours.clone(), &[], &[]));
        // Ours moved, theirs says nothing about it.
        let moved = Values { start: Some(NINE + MINUTE), ..b.clone() };
        assert_eq!(merge(known(&b), &moved, &theirs), merged(moved.clone(), &[], &[]));

        let longer = Values { minutes: 90, ..theirs.clone() };
        let taken = Values { minutes: 90, ..ours.clone() };
        assert!(!same(&ours, &longer));
        assert_eq!(merge(known(&b), &ours, &longer), merged(taken.clone(), &[Field::Time], &[]));
        assert_eq!(with_fields(&ours, &longer, &[Field::Time]), taken);
        // Ours moved and theirs changed the length: both changed the time.
        assert_eq!(merge(known(&b), &moved, &longer), merged(moved, &[], &[Field::Time]));
    }

    #[test]
    fn an_empty_task_counts_as_unchanged() {
        let b = base_values();
        let theirs = Values { task: String::new(), ..b.clone() };
        let ours = change(b.clone(), Field::Task, 1);
        assert!(same(&ours, &theirs) && same(&theirs, &ours));
        for base in
            [known(&b), Base { sent: Some(&b), unsure: true }, Base { sent: None, unsure: false }]
        {
            assert_eq!(merge(base, &ours, &theirs), merged(ours.clone(), &[], &[]));
        }
        assert_eq!(with_fields(&ours, &theirs, &FIELDS), ours);
    }

    #[test]
    fn a_base_without_a_start_cannot_say_who_moved_it() {
        let sent = Values { start: None, ..base_values() };
        let ours = base_values();
        let theirs = Values { start: Some(NINE + crate::HOUR), ..ours.clone() };
        for unsure in [false, true] {
            let base = Base { sent: Some(&sent), unsure };
            assert_eq!(merge(base, &ours, &theirs), merged(ours.clone(), &[], &[Field::Time]));
        }
        // Ours moved, theirs has another length: neither is dropped.
        let moved = Values { start: Some(NINE + 2 * crate::HOUR), ..ours.clone() };
        let longer = Values { minutes: 90, ..ours.clone() };
        assert_eq!(
            merge(known(&sent), &moved, &longer),
            merged(moved.clone(), &[], &[Field::Time])
        );
        // Theirs has no start either: the length still tells.
        let theirs = Values { start: None, ..longer };
        let taken = Values { minutes: 90, ..ours.clone() };
        assert_eq!(merge(known(&sent), &ours, &theirs), merged(taken, &[Field::Time], &[]));
    }

    #[test]
    fn a_base_without_a_task_cannot_say_who_moved_it() {
        let sent = Values { task: String::new(), ..base_values() };
        let ours = change(base_values(), Field::Task, 2);
        let theirs = change(base_values(), Field::Task, 4);
        for unsure in [false, true] {
            let base = Base { sent: Some(&sent), unsure };
            assert_eq!(merge(base, &ours, &theirs), merged(ours.clone(), &[], &[Field::Task]));
        }
    }

    #[test]
    fn with_fields_replaces_only_those_named() {
        let b = base_values();
        let theirs = FIELDS.iter().fold(b.clone(), |v, &f| change(v, f, 1));
        assert_eq!(with_fields(&b, &theirs, &[]), b);
        assert_eq!(with_fields(&b, &theirs, &FIELDS), theirs);
        for f in FIELDS {
            assert_eq!(with_fields(&b, &theirs, &[f]), change(b.clone(), f, 1), "{f:?}");
        }
    }

    #[test]
    fn same_sees_every_field() {
        let b = base_values();
        for f in FIELDS {
            assert!(!same(&b, &change(b.clone(), f, 1)), "{f:?}");
        }
        assert!(!same(&b, &Values { start: Some(NINE + MINUTE), ..b.clone() }));
    }

    #[test]
    fn values_of_a_remote_entry() {
        let t = RemoteTime {
            id: "9".into(),
            task_id: "1".into(),
            task_name: "Task".into(),
            project_id: "p1".into(),
            project_name: "Project".into(),
            client: "Client".into(),
            started_at: Some(NINE),
            minutes: 60,
            description: "a\nb".into(),
            billable: true,
        };
        assert_eq!(Values::from(&t), base_values());
    }

    /// Every base, ours and theirs, with three values per field (two for
    /// billable): what changed on one side only is never lost or in conflict,
    /// and what changed on both is a conflict unless it changed the same way.
    #[test]
    fn a_change_on_one_side_only_always_survives() {
        let times = [(NINE, 60), (NINE + MINUTE, 60), (NINE, 90)];
        let all: Vec<Values> = (0..3 * 3 * 3 * 2)
            .map(|n| {
                let (start, minutes) = times[n / 3 % 3];
                Values {
                    task: (n % 3).to_string(),
                    start: Some(start),
                    minutes,
                    note: (n / 9 % 3).to_string(),
                    billable: n / 27 == 1,
                }
            })
            .collect();
        for base in &all {
            for ours in &all {
                for theirs in &all {
                    let got = merge(known(base), ours, theirs);
                    for f in FIELDS {
                        let of = |v: &Values| with_fields(base, v, &[f]);
                        let (o, t) = (of(ours) != *base, of(theirs) != *base);
                        let differ = of(ours) != of(theirs);
                        let expected = if t && !o { theirs } else { ours };
                        let case = format!("{f:?} {base:?} {ours:?} {theirs:?}");
                        assert_eq!(of(&got.values), of(expected), "{case}");
                        assert_eq!(got.taken.contains(&f), t && !o, "{case}");
                        assert_eq!(got.conflicts.contains(&f), o && t && differ, "{case}");
                    }
                }
            }
        }
    }
}
