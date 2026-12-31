//! The Debug tab in Settings (`QUARTER_DEBUG=1`): what context awareness
//! knows, why there is or isn't a reminder, and buttons to trigger one.
//!
//! "Remind now" shows a real reminder: its buttons start timers and teach
//! associations. A sample's buttons only write to the log.

use gpui::{AnyElement, App, Context as Cx, Entity, FontWeight, Hsla, div, prelude::*, px};
use quarter_core::context::GuessSource;
use quarter_core::context::guess::Tally;
use quarter_core::context::rank::MIN_CONFIDENCE;
use quarter_core::{MINUTE, Millis, TimerState, format, now_ms};
use quarter_platform::notify::{self, Permission};
use quarter_platform::utc_offset_secs;

use crate::context::{ACCURACY_DAYS, describe};
use crate::model::AppModel;
use crate::theme::Theme;

/// Matches shown for the current context.
const MATCHES: usize = 8;

/// `2:10`
fn min_sec(ms: Millis) -> String {
    let s = ms.max(0) / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

/// `2:42:07 PM` (or `14:42:07`) in local time.
fn time(at: Millis, twelve_hour: bool) -> String {
    let offset = utc_offset_secs(at);
    let local = at + Millis::from(offset) * 1000;
    let hm = format::local_time(at, offset, twelve_hour);
    let seconds = local.rem_euclid(MINUTE) / 1000;
    match hm.split_once(' ') {
        Some((hm, half)) => format!("{hm}:{seconds:02} {half}"),
        None => format!("{hm}:{seconds:02}"),
    }
}

fn line(text: impl Into<String>, color: Hsla) -> AnyElement {
    div().text_size(px(12.)).text_color(color).child(text.into()).into_any_element()
}

fn section(theme: &Theme, title: &'static str, lines: Vec<AnyElement>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted)
                .child(title),
        )
        .children(lines)
        .into_any_element()
}

/// A button that does nothing while not `enabled`.
fn button(
    theme: &Theme,
    model: &Entity<AppModel>,
    label: &'static str,
    enabled: bool,
    action: fn(&mut AppModel, &mut Cx<AppModel>) -> (String, bool),
) -> AnyElement {
    let model = model.clone();
    div()
        .id(label)
        .flex_none()
        .h(px(22.))
        .px_2()
        .flex()
        .items_center()
        .rounded(px(6.))
        .border_1()
        .border_color(theme.border)
        .text_size(px(12.))
        .text_color(if enabled { theme.text } else { theme.faint })
        .child(label)
        .when(enabled, |d| {
            d.cursor_pointer().on_click(move |_, _, cx| {
                model.update(cx, |m, cx| {
                    let result = action(m, cx);
                    m.debug_log(|| format!("{label}: {}", result.0));
                    m.debug.result = Some(result);
                    cx.notify();
                })
            })
        })
        .into_any_element()
}

fn now_lines(m: &AppModel, theme: &Theme, now: Millis) -> Vec<AnyElement> {
    let mut lines = Vec::new();
    match m.current_context() {
        Some(c) => lines.push(line(describe(&c), theme.text)),
        None => lines.push(line("No current context", theme.muted)),
    }
    if let Some(g) = m.current_guess() {
        let target = m.target_label(g.target).unwrap_or_default();
        let how = match g.source {
            GuessSource::Exact => "matched by",
            GuessSource::Carry => "carried over from",
        };
        lines.push(line(
            format!("Taken for {target} ({:.2}), {how} {}", g.confidence, g.key.value),
            theme.text,
        ));
    }
    lines.push(match m.debug.observed {
        Some(o) => {
            let front = o.instead.map(|w| format!(" · in front: {w}")).unwrap_or_default();
            let ago = (now - o.at).max(0) / 1000;
            let idle = o.idle / 1000;
            line(format!("Observed {ago}s ago · idle {idle}s{front}"), theme.muted)
        }
        None if m.settings.collecting_context() => line("Nothing observed yet", theme.muted),
        None => line("Context awareness is off or paused (Context tab)", theme.danger),
    });
    lines
}

fn match_lines(m: &AppModel, theme: &Theme) -> Vec<AnyElement> {
    if m.current_context().is_none() {
        return vec![line("No context to match", theme.muted)];
    }
    let scores = m.current_scores();
    if scores.is_empty() {
        return vec![line("Nothing learned about this context", theme.muted)];
    }
    let shown = scores.iter().take(MATCHES).map(|s| {
        let target = m.target_label(s.target).unwrap_or_else(|| "(no longer available)".into());
        let confident = s.score >= MIN_CONFIDENCE;
        let text = format!(
            "{:.2} {} {MIN_CONFIDENCE:.2} · {} {target} · best: {}{}",
            s.score,
            if confident { "≥" } else { "<" },
            s.target.kind_str(),
            s.best.key.value,
            if s.best.pinned { " (pinned)" } else { "" },
        );
        line(text, if confident { theme.text } else { theme.muted })
    });
    shown.collect()
}

fn reminder_lines(m: &AppModel, theme: &Theme) -> Vec<AnyElement> {
    let detector = m.reminder_detector();
    let state = match m.state() {
        TimerState::Idle => "Not tracking",
        TimerState::Running(_) => "Tracking",
        TimerState::Suspended { .. } => "Timer suspended",
    };
    let (active, delay) = (min_sec(detector.active()), min_sec(m.reminder_delay()));
    let mut lines = vec![line(format!("{state} · {active} of {delay} active"), theme.text)];
    lines.push(match m.reminder_hold() {
        Some(hold) => line(format!("No reminder: {}", hold.label()), theme.muted),
        None => line("No reason to hold back at the last observation", theme.muted),
    });
    // While tracking, the first one is the tracked project, not a reminder.
    let skip = usize::from(m.state().running().is_some());
    let reminded: Vec<_> = detector
        .reminded_topics()
        .iter()
        .skip(skip)
        .map(|t| match t.other_task {
            Some(task) => m.catalog.task(task).map(|t| t.name.as_str()),
            None => m.catalog.project(t.project).map(|p| p.name.as_str()),
        })
        .map(|name| name.unwrap_or("(unknown)"))
        .collect();
    if !reminded.is_empty() {
        lines.push(line(format!("Already reminded: {}", reminded.join(", ")), theme.muted));
    }
    lines.push(if notify::supported() {
        let permission = m.reminder.permission;
        let color = if permission == Permission::Allowed { theme.muted } else { theme.danger };
        line(format!("Notification permission: {permission:?}"), color)
    } else {
        line("Notifications need the app bundle (scripts/bundle.sh)", theme.danger)
    });
    lines
}

fn action_lines(model: &Entity<AppModel>, m: &AppModel, theme: &Theme) -> Vec<AnyElement> {
    let bundled = notify::supported();
    let row = |buttons: Vec<AnyElement>| {
        div().flex().flex_wrap().gap_2().children(buttons).into_any_element()
    };
    let b = |label, enabled, action| button(theme, model, label, enabled, action);
    let mut lines = vec![
        row(vec![
            b("Remind now", bundled, |m, cx| match m.remind_now(cx) {
                Ok(text) => (text, false),
                Err(hold) => (format!("No reminder: {}", hold.label()), true),
            }),
            b("Send sample", bundled, |m, _| match m.send_sample() {
                Ok(text) => (text, false),
                Err(text) => (format!("No sample: {text}"), true),
            }),
            b("Withdraw", bundled, |m, _| {
                let text = if m.withdraw_any() { "Withdrawn" } else { "Nothing to withdraw" };
                (text.into(), false)
            }),
        ]),
        row(vec![
            b("Reset reminders", true, |m, _| {
                m.reset_reminders();
                ("Stretch and reminded projects cleared".into(), false)
            }),
            b("Re-check context", m.settings.collecting_context(), |m, _| {
                m.poke_context();
                ("Asked for a new observation".into(), false)
            }),
            b("Check permission", bundled, |m, _| {
                // Reports the status too; macOS prompts only the first time.
                if m.reminder.permission == Permission::NotAsked {
                    notify::request_permission();
                } else {
                    notify::check_permission();
                }
                ("Asked macOS for the notification permission".into(), false)
            }),
        ]),
    ];
    if let Some((text, is_error)) = &m.debug.result {
        lines.push(line(text.clone(), if *is_error { theme.danger } else { theme.text }));
    }
    lines.push(line(
        "Remind now is real: its buttons start timers and teach associations. A sample's only \
         write to the log. Active time stands still while Quarter is in front; to watch it grow, \
         keep this window beside another app.",
        theme.faint,
    ));
    lines
}

fn blank_lines(m: &AppModel, theme: &Theme) -> Vec<AnyElement> {
    let mut blanks: Vec<_> = m.debug.blanks.iter().collect();
    blanks.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
    if blanks.is_empty() {
        return vec![line("Nothing yet", theme.faint)];
    }
    blanks.iter().map(|(why, n)| line(format!("{n} × {}", why.label()), theme.muted)).collect()
}

/// `2h 10m right, 20m wrong · 87%`
fn tally_text(t: Tally) -> String {
    let Some(precision) = t.precision() else { return "no guesses".into() };
    let (right, wrong) = (format::human(t.right), format::human(t.wrong));
    format!("{right} right, {wrong} wrong · {:.0}%", precision * 100.)
}

fn accuracy_lines(m: &AppModel, theme: &Theme) -> Vec<AnyElement> {
    let Some(a) = m.debug.accuracy else {
        return vec![line("Open this tab again to measure", theme.faint)];
    };
    let days = m.settings.context_retention_days.clamp(1, ACCURACY_DAYS);
    vec![
        line(format!("Matched: {}", tally_text(a.exact)), theme.text),
        line(format!("Carried over: {}", tally_text(a.carry)), theme.text),
        line(format!("No guess: {}", format::human(a.silent)), theme.muted),
        line(format!("Guesses made while a timer ran, last {days} days"), theme.faint),
    ]
}

fn log_lines(m: &AppModel, theme: &Theme) -> Vec<AnyElement> {
    let lines: Vec<_> = m
        .debug
        .entries()
        .map(|(at, text)| {
            line(format!("{}  {text}", time(*at, m.settings.twelve_hour)), theme.muted)
        })
        .collect();
    if lines.is_empty() { vec![line("Nothing yet", theme.faint)] } else { lines }
}

pub fn rows(model: &Entity<AppModel>, theme: &Theme, cx: &App) -> Vec<AnyElement> {
    let m = model.read(cx);
    vec![
        section(theme, "Now", now_lines(m, theme, now_ms())),
        section(theme, "Matches", match_lines(m, theme)),
        section(theme, "Not recognized", blank_lines(m, theme)),
        section(theme, "Accuracy", accuracy_lines(m, theme)),
        section(theme, "Reminder", reminder_lines(m, theme)),
        section(theme, "Actions", action_lines(model, m, theme)),
        section(theme, "Log", log_lines(m, theme)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_show_minutes_and_seconds() {
        assert_eq!(min_sec(130_000), "2:10");
        assert_eq!(min_sec(-5), "0:00");
    }

    #[test]
    fn accuracy_shows_time_and_share() {
        let t = Tally { right: 130 * MINUTE, wrong: 20 * MINUTE };
        assert_eq!(tally_text(t), "2h 10m right, 20m wrong · 87%");
        assert_eq!(tally_text(Tally::default()), "no guesses");
    }

    #[test]
    fn log_times_follow_the_clock_setting() {
        // 14:05:07 local, whatever the machine's zone.
        let utc = 1_796_306_707_000;
        let at = utc - Millis::from(utc_offset_secs(utc)) * 1000;
        assert_eq!(time(at, true), "2:05:07 PM");
        assert_eq!(time(at, false), "14:05:07");
    }
}
