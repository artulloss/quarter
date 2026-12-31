//! Context awareness storage (schema v12): learned associations, the
//! activity timeline and exclusions. Nothing here leaves the device.

use std::collections::{HashMap, HashSet};

use quarter_core::context::{
    ActivityState, Association, Context, ContextKey, ContextKind, Exclusions, Feedback,
    GuessSource, Interval, Settled, Target, Usage,
};
use quarter_core::{Millis, ProjectId, TaskId};
use rusqlite::{OptionalExtension, Row, params};

use crate::{Result, Store, SubmitStatus};

/// An association with its row id, for the management list.
#[derive(Clone, Debug, PartialEq)]
pub struct AssociationRow {
    pub id: i64,
    pub association: Association,
}

/// A stored link before and after a change; `None`: no row.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkChange {
    pub key: ContextKey,
    pub target: Target,
    pub before: Option<Association>,
    pub after: Option<Association>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExclusionKind {
    App,
    Host,
    Workspace,
}

impl ExclusionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ExclusionKind::App => "app",
            ExclusionKind::Host => "host",
            ExclusionKind::Workspace => "workspace",
        }
    }
}

const ASSOC_COLUMNS: &str = "id, kind, value, target_kind, target_id, positive, negative,
    observations, last_confirmed, last_seen, pinned, wrong_block";

fn assoc_row(r: &Row<'_>) -> Result<Option<AssociationRow>> {
    let kind: String = r.get(1)?;
    let target_kind: String = r.get(3)?;
    let (Some(kind), Some(target)) =
        (ContextKind::parse(&kind), Target::from_parts(&target_kind, r.get(4)?))
    else {
        return Ok(None);
    };
    Ok(Some(AssociationRow {
        id: r.get(0)?,
        association: Association {
            key: ContextKey::new(kind, r.get::<_, String>(2)?),
            target,
            positive: r.get(5)?,
            negative: r.get(6)?,
            observations: r.get(7)?,
            last_confirmed: r.get(8)?,
            last_seen: r.get(9)?,
            pinned: r.get(10)?,
            tracked_support: 0.0,
            wrong_block: r.get(11)?,
        },
    }))
}

impl Store {
    /// Changes when cached time totals must be dropped at once.
    pub fn context_privacy_revision(&self) -> Result<u64> {
        self.conn.query_row("SELECT revision FROM context_privacy_revision", [], |r| {
            Ok(r.get::<_, i64>(0)? as u64)
        })
    }

    /// Changes when cached time totals are out of date.
    pub fn context_revision(&self) -> Result<u64> {
        self.conn.query_row("SELECT revision FROM context_revision", [], |r| {
            Ok(r.get::<_, i64>(0)? as u64)
        })
    }

    /// Makes time learning ignore activity up to `now` for a key and target
    /// (`None`: any). The activity itself stays for Review Time.
    pub fn forget_time(
        &self,
        provider: &str,
        key: Option<&ContextKey>,
        target: Option<Target>,
        now: Millis,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO context_forget VALUES (?1,?2,?3,?4,?5,?6)
            ON CONFLICT DO UPDATE SET cutoff = MAX(cutoff, excluded.cutoff)",
            params![
                provider,
                key.map_or("", |k| k.kind.as_str()),
                key.map_or("", |k| k.value.as_str()),
                target.map_or("", Target::kind_str),
                target.map_or(0, Target::id),
                now
            ],
        )?;
        Ok(())
    }

    pub fn context_cutoffs(
        &self,
        provider: &str,
    ) -> Result<Vec<quarter_core::context::tracked::Cutoff>> {
        let mut stmt = self.conn.prepare(
            "SELECT kind,value,target_kind,target_id,cutoff FROM context_forget
             WHERE provider IN (?1,'') AND target_kind IN ('','project')",
        )?;
        stmt.query_map([provider], |r| {
            let kind: String = r.get(0)?;
            let target: String = r.get(2)?;
            Ok(quarter_core::context::tracked::Cutoff {
                key: ContextKind::parse(&kind)
                    .map(|k| ContextKey::new(k, r.get::<_, String>(1).unwrap_or_default())),
                project: if target == "project" { Some(ProjectId(r.get(3)?)) } else { None },
                at: r.get(4)?,
            })
        })?
        .collect()
    }

    // ---- Associations -------------------------------------------------------------

    /// Associations of `provider` for any of `keys`.
    pub fn context_associations(
        &self,
        provider: &str,
        keys: &[ContextKey],
    ) -> Result<Vec<Association>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {ASSOC_COLUMNS} FROM context_associations
             WHERE provider = ?1 AND kind = ?2 AND value = ?3"
        ))?;
        let mut out = Vec::new();
        for key in keys {
            let rows =
                stmt.query_map(params![provider, key.kind.as_str(), key.value], assoc_row)?;
            for row in rows {
                if let Some(row) = row? {
                    out.push(row.association);
                }
            }
        }
        Ok(out)
    }

    /// Every association of `provider`: pinned first, then most recently
    /// seen.
    pub fn all_context_associations(&self, provider: &str) -> Result<Vec<AssociationRow>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {ASSOC_COLUMNS} FROM context_associations WHERE provider = ?1
             ORDER BY pinned DESC, COALESCE(last_confirmed, last_seen) DESC, id DESC"
        ))?;
        let rows = stmt.query_map([provider], assoc_row)?;
        let mut out = Vec::new();
        for row in rows {
            if let Some(row) = row? {
                out.push(row);
            }
        }
        Ok(out)
    }

    /// Applies feedback for `target` to the associations of each key.
    /// Observations only reinforce existing rows. Choices and rejections
    /// create rows, including feedback on suggestions learned only from time.
    /// A task's own page needs no learning: only "Not this" is kept for it.
    pub fn context_feedback(
        &mut self,
        provider: &str,
        keys: &[ContextKey],
        target: Target,
        feedback: Feedback,
        now: Millis,
    ) -> Result<()> {
        let links: Vec<_> = keys.iter().map(|k| (k.clone(), target)).collect();
        self.link_feedback(provider, &links, feedback, now).map(|_| ())
    }

    /// Like [`Self::context_feedback`], for exact links; returns what changed.
    pub fn link_feedback(
        &mut self,
        provider: &str,
        links: &[(ContextKey, Target)],
        feedback: Feedback,
        now: Millis,
    ) -> Result<Vec<LinkChange>> {
        let create = matches!(feedback, Feedback::Confirmed | Feedback::Wrong | Feedback::Rejected);
        let mut changes = Vec::new();
        let tx = self.conn.transaction()?;
        for (key, target) in links {
            if key.kind == ContextKind::Task && feedback != Feedback::Wrong {
                continue;
            }
            let before = read_assoc(&tx, provider, key, *target)?;
            let mut assoc = match &before {
                Some(assoc) => assoc.clone(),
                None if create => Association::new(key.clone(), *target, now),
                None => continue,
            };
            assoc.apply(feedback, now);
            write_assoc(&tx, provider, &assoc)?;
            changes.push(LinkChange {
                key: key.clone(),
                target: *target,
                before,
                after: Some(assoc),
            });
        }
        tx.commit()?;
        Ok(changes)
    }

    /// Puts `before` back, except for links that no longer match `after`:
    /// something newer changed them.
    pub fn restore_links(&mut self, provider: &str, changes: &[LinkChange]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for c in changes.iter().rev() {
            if read_assoc(&tx, provider, &c.key, c.target)? != c.after {
                continue;
            }
            match &c.before {
                Some(assoc) => write_assoc(&tx, provider, assoc)?,
                None => {
                    tx.execute(
                        "DELETE FROM context_associations
                         WHERE provider = ?1 AND kind = ?2 AND value = ?3
                           AND target_kind = ?4 AND target_id = ?5",
                        params![
                            provider,
                            c.key.kind.as_str(),
                            c.key.value,
                            c.target.kind_str(),
                            c.target.id()
                        ],
                    )?;
                }
            }
        }
        tx.commit()
    }

    /// Pins `key` to `target` (creating the association).
    pub fn pin_context(
        &mut self,
        provider: &str,
        key: &ContextKey,
        target: Target,
        now: Millis,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        let existing = read_assoc(&tx, provider, key, target)?;
        let mut assoc = existing.unwrap_or_else(|| Association::new(key.clone(), target, now));
        assoc.pinned = true;
        assoc.wrong_block = false;
        assoc.negative = 0;
        assoc.last_confirmed = Some(now);
        assoc.last_seen = now;
        write_assoc(&tx, provider, &assoc)?;
        tx.commit()
    }

    pub fn set_association_pinned(&mut self, id: i64, pinned: bool, now: Millis) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE context_associations
             SET pinned = ?2, last_seen = ?3,
                 wrong_block = CASE WHEN ?2 THEN 0 ELSE wrong_block END,
                 last_confirmed = CASE WHEN ?2 THEN ?3 ELSE last_confirmed END
             WHERE id = ?1",
            params![id, pinned, now],
        )? > 0)
    }

    /// Forgets one association. For a project, activity up to now stops
    /// teaching it too; after "Not this", which blocks time on every key of
    /// the context, that covers the keys seen together with this one.
    pub fn forget_association(&mut self, id: i64) -> Result<bool> {
        let tx = self.conn.unchecked_transaction()?;
        let provider: Option<String> = self
            .conn
            .query_row("SELECT provider FROM context_associations WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        let row = self
            .conn
            .query_row(
                &format!("SELECT {ASSOC_COLUMNS} FROM context_associations WHERE id = ?1"),
                [id],
                assoc_row,
            )
            .optional()?
            .flatten();
        if let (Some(provider), Some(row)) = (provider, row)
            && let Target::Project(_) = row.association.target
        {
            let a = row.association;
            let mut keys = HashSet::from([a.key.clone()]);
            if a.wrong_block {
                for iv in self.intervals_between(&provider, i64::MIN, i64::MAX)? {
                    if iv.context.keys.contains(&a.key) {
                        keys.extend(iv.context.keys);
                    }
                }
            }
            let now = quarter_core::now_ms();
            for key in &keys {
                self.forget_time(&provider, Some(key), Some(a.target), now)?;
            }
        }
        let changed =
            self.conn.execute("DELETE FROM context_associations WHERE id = ?1", [id])? > 0;
        tx.commit()?;
        Ok(changed)
    }

    /// Forgets everything learned about one key, including what its activity
    /// so far would teach.
    pub fn forget_context(&mut self, provider: &str, key: &ContextKey) -> Result<usize> {
        let tx = self.conn.unchecked_transaction()?;
        self.forget_time(provider, Some(key), None, quarter_core::now_ms())?;
        let changed = self.conn.execute(
            "DELETE FROM context_associations WHERE provider = ?1 AND kind = ?2 AND value = ?3",
            params![provider, key.kind.as_str(), key.value],
        )?;
        tx.commit()?;
        Ok(changed)
    }

    /// Forgets every association of every provider, including what activity
    /// so far would teach.
    pub fn forget_all_associations(&mut self) -> Result<usize> {
        let tx = self.conn.unchecked_transaction()?;
        self.forget_time("", None, None, quarter_core::now_ms())?;
        let changed = self.conn.execute("DELETE FROM context_associations", [])?;
        tx.commit()?;
        Ok(changed)
    }

    // ---- Exclusions ---------------------------------------------------------------

    pub fn context_exclusions(&self) -> Result<Exclusions> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT kind, value FROM context_exclusions ORDER BY kind, value")?;
        let mut ex = Exclusions::default();
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let value: String = r.get(1)?;
            match r.get::<_, String>(0)?.as_str() {
                "app" => ex.apps.push(value),
                "host" => ex.hosts.push(value),
                "workspace" => ex.workspaces.push(value),
                _ => {}
            }
        }
        Ok(ex)
    }

    /// Excludes an app (bundle id), a host (and its subdomains) or a
    /// workspace. Associations and activity already recorded for it are
    /// removed too.
    pub fn add_exclusion(&mut self, kind: ExclusionKind, value: &str) -> Result<()> {
        let value = value.trim().to_ascii_lowercase();
        if value.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO context_exclusions (kind, value) VALUES (?1, ?2)",
            params![kind.as_str(), value],
        )?;
        let host_of = |v: &str| v.split(['/', ':']).next().unwrap_or("").to_string();
        let covered = |host: &str| host == value || host.ends_with(&format!(".{value}"));
        // Learned associations for what is now excluded.
        let mut doomed = Vec::new();
        {
            let mut stmt = tx.prepare("SELECT id, kind, value FROM context_associations")?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let (k, v): (String, String) = (r.get(1)?, r.get(2)?);
                let hit = match kind {
                    ExclusionKind::App => k == "app" && v == value,
                    ExclusionKind::Host => (k == "host" || k == "path") && covered(&host_of(&v)),
                    ExclusionKind::Workspace => k == "workspace" && v == value,
                };
                if hit {
                    doomed.push(r.get::<_, i64>(0)?);
                }
            }
        }
        for id in doomed {
            tx.execute("DELETE FROM context_associations WHERE id = ?1", [id])?;
        }
        // Cutoffs contain identifiers too. Activity covered by these is deleted below.
        let mut cutoffs = Vec::new();
        {
            let mut stmt = tx.prepare("SELECT rowid, kind, value FROM context_forget")?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let k: String = r.get(1)?;
                let v: String = r.get(2)?;
                let hit = match kind {
                    ExclusionKind::Host => {
                        matches!(k.as_str(), "host" | "path") && covered(&host_of(&v))
                    }
                    ExclusionKind::Workspace => k == "workspace" && v == value,
                    ExclusionKind::App => k == "app" && v == value,
                };
                if hit {
                    cutoffs.push(r.get::<_, i64>(0)?);
                }
            }
        }
        for id in cutoffs {
            tx.execute("DELETE FROM context_forget WHERE rowid=?1", [id])?;
        }
        // Recorded activity in it.
        let mut doomed = Vec::new();
        {
            let mut stmt = tx.prepare("SELECT id, app, keys FROM activity_intervals")?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let app: String = r.get(1)?;
                let keys = ContextKey::parse_all(&r.get::<_, String>(2)?);
                let hit = match kind {
                    ExclusionKind::App => app.eq_ignore_ascii_case(&value),
                    ExclusionKind::Host => keys.iter().any(|k| {
                        matches!(k.kind, ContextKind::Host | ContextKind::Path)
                            && covered(&host_of(&k.value))
                    }),
                    ExclusionKind::Workspace => {
                        keys.iter().any(|k| k.kind == ContextKind::Workspace && k.value == value)
                    }
                };
                if hit {
                    doomed.push(r.get::<_, i64>(0)?);
                }
            }
        }
        for id in doomed {
            tx.execute("DELETE FROM activity_intervals WHERE id = ?1", [id])?;
        }
        let mut retained = std::collections::HashSet::new();
        {
            let mut stmt = tx.prepare("SELECT keys FROM activity_intervals")?;
            for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
                retained.extend(ContextKey::parse_all(&row?));
            }
        }
        let mut removed = Vec::new();
        {
            let mut stmt =
                tx.prepare("SELECT rowid,kind,value FROM context_forget WHERE kind != ''")?;
            for row in stmt.query_map([], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })? {
                let (id, kind, value) = row?;
                if ContextKind::parse(&kind)
                    .is_some_and(|kind| !retained.contains(&ContextKey::new(kind, value)))
                {
                    removed.push(id);
                }
            }
        }
        for id in removed {
            tx.execute("DELETE FROM context_forget WHERE rowid=?1", [id])?;
        }
        tx.commit()
    }

    /// Deletes activity on `provider`'s task pages, and "Not this" for them:
    /// its site was excluded, which these identifiers don't name.
    pub fn forget_task_pages(&mut self, provider: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM context_associations WHERE provider = ?1 AND kind = 'task'",
            [provider],
        )?;
        // Always the first key, being the most specific.
        tx.execute(
            "DELETE FROM activity_intervals WHERE keys LIKE 'task:' || ?1 || ':%'",
            [provider],
        )?;
        tx.commit()
    }

    pub fn remove_exclusion(&mut self, kind: ExclusionKind, value: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM context_exclusions WHERE kind = ?1 AND value = ?2",
            params![kind.as_str(), value],
        )? > 0)
    }

    // ---- Activity timeline --------------------------------------------------------

    /// Inserts an interval, or replaces the one with the same start (a
    /// checkpoint of an interval that is still open). `provider` scopes the
    /// suggestion's local id.
    pub fn save_interval(&mut self, provider: &str, iv: &Interval) -> Result<()> {
        let (target_kind, target_id) =
            iv.suggestion.map_or((None, None), |t| (Some(t.kind_str()), Some(t.id())));
        self.conn
            .prepare_cached(
                "INSERT INTO activity_intervals (started_at, ended_at, state, app, app_name, label,
                                                 keys, provider, target_kind, target_id, confidence,
                                                 guess_source)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT (started_at) DO UPDATE SET
                    ended_at = excluded.ended_at, state = excluded.state, app = excluded.app,
                    app_name = excluded.app_name, label = excluded.label, keys = excluded.keys,
                    provider = excluded.provider, target_kind = excluded.target_kind,
                    target_id = excluded.target_id, confidence = excluded.confidence,
                    guess_source = excluded.guess_source",
            )?
            .execute(params![
                iv.start,
                iv.end.max(iv.start),
                iv.state.as_str(),
                iv.context.app,
                iv.context.app_name,
                iv.context.label,
                ContextKey::encode_all(&iv.context.keys),
                iv.suggestion.map(|_| provider),
                target_kind,
                target_id,
                iv.confidence,
                iv.source.as_str(),
            ])?;
        Ok(())
    }

    /// Intervals overlapping `[start, end)`, oldest first. Suggestions made
    /// under another provider are left out (their ids mean nothing here).
    pub fn intervals_between(
        &self,
        provider: &str,
        start: Millis,
        end: Millis,
    ) -> Result<Vec<Interval>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT started_at, ended_at, state, app, app_name, label, keys,
                    provider, target_kind, target_id, confidence, guess_source
             FROM activity_intervals WHERE ended_at > ?1 AND started_at < ?2
             ORDER BY started_at",
        )?;
        let rows = stmt.query_map(params![start, end], |r| {
            let same = r.get::<_, Option<String>>(7)?.is_some_and(|p| p == provider);
            let target = match (same, r.get::<_, Option<String>>(8)?, r.get::<_, Option<u32>>(9)?) {
                (true, Some(k), Some(id)) => Target::from_parts(&k, id),
                _ => None,
            };
            Ok(Interval {
                start: r.get(0)?,
                end: r.get(1)?,
                state: ActivityState::parse(&r.get::<_, String>(2)?),
                context: Context {
                    app: r.get(3)?,
                    app_name: r.get(4)?,
                    label: r.get(5)?,
                    keys: ContextKey::parse_all(&r.get::<_, String>(6)?),
                },
                suggestion: target,
                confidence: if target.is_some() { r.get(10)? } else { 0.0 },
                source: GuessSource::parse(&r.get::<_, String>(11)?),
            })
        })?;
        rows.collect()
    }

    // ---- Answered review suggestions ------------------------------------------------

    /// Remembers that a suggestion was answered; returns the row's id.
    pub fn settle_review(&mut self, provider: &str, s: Settled) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO review_settled (provider, project_id, started_at, ended_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![provider, s.project.0, s.start, s.end],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn unsettle_review(&mut self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM review_settled WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Answered ranges overlapping `[start, end)`, oldest first.
    pub fn settled_reviews(
        &self,
        provider: &str,
        start: Millis,
        end: Millis,
    ) -> Result<Vec<Settled>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT project_id, started_at, ended_at FROM review_settled
             WHERE provider = ?1 AND ended_at > ?2 AND started_at < ?3 ORDER BY started_at, id",
        )?;
        stmt.query_map(params![provider, start, end], |r| {
            Ok(Settled { project: ProjectId(r.get(0)?), start: r.get(1)?, end: r.get(2)? })
        })?
        .collect()
    }

    /// Context keys seen while active in `[start, end)`, with how long.
    pub fn recent_context_keys(
        &self,
        start: Millis,
        end: Millis,
    ) -> Result<Vec<(ContextKey, Millis)>> {
        let mut totals: HashMap<ContextKey, Millis> = HashMap::new();
        for iv in self.intervals_between("", start, end)? {
            if iv.state != ActivityState::Active {
                continue;
            }
            let ms = iv.end.min(end) - iv.start.max(start);
            for k in iv.context.keys {
                *totals.entry(k).or_default() += ms.max(0);
            }
        }
        let mut out: Vec<_> = totals.into_iter().collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        Ok(out)
    }

    /// Deletes activity that ended before `before`, and the cutoffs and
    /// answered ranges that only concerned it. Associations stay.
    pub fn prune_activity(&mut self, before: Millis) -> Result<usize> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM context_forget WHERE cutoff < ?1", [before])?;
        tx.execute("DELETE FROM review_settled WHERE ended_at < ?1", [before])?;
        let pruned = tx.execute("DELETE FROM activity_intervals WHERE ended_at < ?1", [before])?;
        tx.commit()?;
        Ok(pruned)
    }

    /// Deletes the whole activity timeline and the ranges answered in Review
    /// Time. Cutoffs naming a site, folder or
    /// app go too: there is no earlier activity left for them to hold back.
    pub fn clear_activity(&mut self) -> Result<usize> {
        let tx = self.conn.transaction()?;
        tx.execute("UPDATE context_revision SET revision = revision + 1", [])?;
        tx.execute("UPDATE context_privacy_revision SET revision = revision + 1", [])?;
        tx.execute("DELETE FROM context_forget WHERE kind != ''", [])?;
        tx.execute("DELETE FROM review_settled", [])?;
        let cleared = tx.execute("DELETE FROM activity_intervals", [])?;
        tx.commit()?;
        Ok(cleared)
    }

    pub fn activity_count(&self) -> Result<i64> {
        self.conn.query_row("SELECT COUNT(*) FROM activity_intervals", [], |r| r.get(0))
    }

    /// Live tracked spans, resolving even inactive tasks through the stored
    /// catalog. Left out: entries added by hand, and everything that came of a
    /// time edit of such an entry or of one whose times were set by hand.
    pub fn context_tracked_sessions(
        &self,
        provider: &str,
        since: Millis,
    ) -> Result<Vec<(TaskId, ProjectId, Millis, Millis)>> {
        let gone = gone_statuses();
        let mut stmt = self.conn.prepare_cached(&format!(
            "WITH RECURSIVE by_hand(edit) AS (
                 SELECT superseded_by FROM sessions
                 WHERE superseded_by IS NOT NULL AND (placed OR end_reason = 'manual')
                 UNION
                 SELECT s.superseded_by FROM by_hand JOIN sessions s ON s.edit_id = by_hand.edit
                 WHERE s.superseded_by IS NOT NULL
             )
             SELECT s.task_id, t.project_id, s.started_at, s.ended_at
             FROM sessions s JOIN tasks t ON t.id = s.task_id
             WHERE s.provider IN (?1, 'local')
               AND status NOT IN ({gone})
               AND end_reason != 'manual'
               AND (s.edit_id IS NULL OR s.edit_id NOT IN (SELECT edit FROM by_hand))
               AND ended_at > ?2",
        ))?;
        stmt.query_map(params![provider, since], |r| {
            Ok((TaskId(r.get(0)?), ProjectId(r.get(1)?), r.get(2)?, r.get(3)?))
        })?
        .collect()
    }

    /// When tracked time last ended, on any provider, but at most `now`: a
    /// timer started in the past must not begin before it.
    pub fn last_tracked_end(&self, now: Millis) -> Result<Option<Millis>> {
        let gone = gone_statuses();
        let end: Option<Millis> = self.conn.query_row(
            &format!(
                "SELECT MAX(ended_at) FROM sessions
                 WHERE status NOT IN ({gone}) AND end_reason != 'manual'"
            ),
            [],
            |r| r.get(0),
        )?;
        Ok(end.map(|end| end.min(now)))
    }

    // ---- Usage ----------------------------------------------------------------------

    /// Per task of `provider`: last tracked, and sessions since `since`. Entries
    /// added by hand were not tracked.
    pub fn task_usage(&self, provider: &str, since: Millis) -> Result<HashMap<TaskId, Usage>> {
        let gone = gone_statuses();
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT task_id, MAX(started_at), SUM(started_at >= ?2) FROM sessions
             WHERE provider IN (?1, 'local')
               AND status NOT IN ({gone})
               AND end_reason != 'manual'
             GROUP BY task_id",
        ))?;
        let rows = stmt.query_map(params![provider, since], |r| {
            Ok((TaskId(r.get(0)?), Usage { last_used: r.get(1)?, count: r.get(2)? }))
        })?;
        rows.collect()
    }
}

/// [`SubmitStatus::gone`] as a SQL list.
fn gone_statuses() -> String {
    let gone: Vec<_> = SubmitStatus::ALL
        .into_iter()
        .filter(|s| s.gone())
        .map(|s| format!("'{}'", s.as_str()))
        .collect();
    gone.join(", ")
}

fn read_assoc(
    tx: &rusqlite::Transaction<'_>,
    provider: &str,
    key: &ContextKey,
    target: Target,
) -> Result<Option<Association>> {
    let row = tx
        .prepare_cached(&format!(
            "SELECT {ASSOC_COLUMNS} FROM context_associations
             WHERE provider = ?1 AND kind = ?2 AND value = ?3
               AND target_kind = ?4 AND target_id = ?5"
        ))?
        .query_row(
            params![provider, key.kind.as_str(), key.value, target.kind_str(), target.id()],
            assoc_row,
        )
        .optional()?
        .flatten();
    Ok(row.map(|r| r.association))
}

fn write_assoc(tx: &rusqlite::Transaction<'_>, provider: &str, a: &Association) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO context_associations (provider, kind, value, target_kind, target_id,
             positive, negative, observations, last_confirmed, last_seen, pinned, wrong_block)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT (provider, kind, value, target_kind, target_id) DO UPDATE SET
             positive = excluded.positive, negative = excluded.negative,
             observations = excluded.observations, last_confirmed = excluded.last_confirmed,
             last_seen = excluded.last_seen, pinned = excluded.pinned,
             wrong_block = excluded.wrong_block",
    )?
    .execute(params![
        provider,
        a.key.kind.as_str(),
        a.key.value,
        a.target.kind_str(),
        a.target.id(),
        a.positive,
        a.negative,
        a.observations,
        a.last_confirmed,
        a.last_seen,
        a.pinned,
        a.wrong_block,
    ])?;
    Ok(())
}
