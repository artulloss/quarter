//! A button that opens a calendar, for one day (an email task's due date) or a
//! range of days (Review Time's CSV export).
//!
//! The calendar grid, paging and popover are GPUI Kit's, drawn in Quarter's
//! colours. The keys are handled here, because the kit moves a keyboard cursor
//! it never draws: the arrows move the selection itself, ⇞/⇟ by a month and
//! ↖/↘ to the ends of the week; in a range ⇧ extends it. ↵ or space takes it,
//! esc (or clicking away) leaves the date as it was.
//!
//! Days are day numbers (days since 1970-01-01), as in `quarter_core::format`.

use gpui::{
    Anchor, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    SharedString, Subscription, WeakEntity, Window, div, prelude::*, px,
};
use gpui_kit::base::{
    Calendar, CalendarEvent, CalendarItemKind, CalendarState, CalendarView, Date,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{IconName, Sizable as _};
use jiff::civil::{self, Weekday};
use jiff::{Span, ToSpan as _};
use quarter_core::{format, now_ms};
use quarter_platform::utc_offset_secs;

use crate::model::AppModel;
use crate::theme::Theme;

/// The open calendar.
pub(crate) const CONTEXT: &str = "DatePopup";
/// The button that opens it.
pub(crate) const TRIGGER_CONTEXT: &str = "DatePopupTrigger";

/// The day picked, or the first one of a range ([`DatePopup::value`] has both).
pub struct Picked(pub i64);

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Day,
    Range,
}

pub struct DatePopup {
    model: Entity<AppModel>,
    mode: Mode,
    calendar: Entity<CalendarState>,
    /// What was picked last, first and last day.
    value: Option<(i64, i64)>,
    /// The open calendar's selection: where it started and the end that moves.
    anchor: i64,
    head: i64,
    open: bool,
    trigger: FocusHandle,
    _subscription: Subscription,
}

impl EventEmitter<Picked> for DatePopup {}

impl DatePopup {
    /// A small calendar button for one day. The date itself is shown elsewhere.
    pub fn day(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new(model, Mode::Day, None, window, cx)
    }

    /// A button showing a range of days.
    pub fn range(
        model: Entity<AppModel>,
        first: i64,
        last: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(model, Mode::Range, Some((first, last)), window, cx)
    }

    fn new(
        model: Entity<AppModel>,
        mode: Mode,
        value: Option<(i64, i64)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::kit::ensure_init(cx);
        let calendar = cx.new(|cx| CalendarState::new(window, cx));
        // The mouse picked a day, or the second end of a range.
        let subscription = cx.subscribe(&calendar, |this, _, event: &CalendarEvent, cx| {
            let CalendarEvent::Selected(date) = event;
            if let Some(first) = date.start().map(day_number) {
                this.commit(first, date.end().map_or(first, day_number), cx);
            }
        });
        Self {
            model,
            mode,
            calendar,
            value,
            anchor: 0,
            head: 0,
            open: false,
            trigger: cx.focus_handle(),
            _subscription: subscription,
        }
    }

    pub fn value(&self) -> Option<(i64, i64)> {
        self.value
    }

    /// The day the calendar opens on; `None` is today.
    pub fn set_day(&mut self, day: Option<i64>) {
        self.value = day.map(|d| (d, d));
    }

    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_open(true, window, cx);
    }

    fn set_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.open = open;
        if open {
            let (first, last) = self.value.unwrap_or((today(), today()));
            self.calendar.update(cx, |c, _| c.set_view(CalendarView::Day));
            self.select(first, last, window, cx);
        }
        cx.notify();
    }

    /// Selects from `anchor` to `head` in the calendar and shows `head`.
    fn select(&mut self, anchor: i64, head: i64, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(first), Some(last)) =
            (civil_date(anchor.min(head)), civil_date(anchor.max(head)))
        else {
            return;
        };
        (self.anchor, self.head) = (anchor, head);
        let date = match self.mode {
            Mode::Day => Date::Single(Some(first)),
            Mode::Range => Date::Range(Some(first), Some(last)),
        };
        self.calendar.update(cx, |c, cx| {
            // Turns to the month of the first day.
            c.set_date(date, window, cx);
            if head > anchor {
                c.set_view(CalendarView::Day);
                c.select_year(last.year().into());
                c.select_month(last.month() as u8);
            }
        });
    }

    fn commit(&mut self, first: i64, last: i64, cx: &mut Context<Self>) {
        self.value = Some((first, last));
        self.open = false;
        cx.emit(Picked(first));
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keys = event.keystroke.modifiers;
        if keys.control || keys.alt || keys.platform || keys.function {
            return;
        }
        let key = event.keystroke.key.as_str();
        // One end of a range clicked: the keys go on from there.
        if let Date::Range(Some(start), None) = self.calendar.read(cx).date() {
            (self.anchor, self.head) = (day_number(start), day_number(start));
        }
        if matches!(key, "enter" | "space") {
            let (first, last) = (self.anchor.min(self.head), self.anchor.max(self.head));
            self.commit(first, last, cx);
        } else if let Some(to) = moved(self.head, key, self.monday_first(cx)) {
            self.calendar.update(cx, |c, _| c.set_view(CalendarView::Day));
            let extend = self.mode == Mode::Range && keys.shift;
            self.select(if extend { self.anchor } else { to }, to, window, cx);
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn monday_first(&self, cx: &App) -> bool {
        self.model.read(cx).settings.week_starts_monday
    }

    fn label(&self) -> Option<SharedString> {
        let (first, last) = self.value.filter(|_| self.mode == Mode::Range)?;
        Some(if first == last {
            long_label(first).into()
        } else {
            format!("{} – {}", long_label(first), long_label(last)).into()
        })
    }

    fn render_popup(this: &WeakEntity<Self>, window: &mut Window, cx: &mut App) -> gpui::Div {
        let Some(entity) = this.upgrade() else { return div() };
        let theme = Theme::for_appearance(window.appearance());
        let view = entity.read(cx);
        let monday = view.monday_first(cx);
        let presets = match view.mode {
            Mode::Day => Vec::new(),
            Mode::Range => presets(today(), monday).to_vec(),
        };
        let calendar = Calendar::new("calendar", &view.calendar)
            .first_day_of_week(if monday { Weekday::Monday } else { Weekday::Sunday })
            .label(calendar_label)
            .item(move |item, state, _, _| {
                use CalendarItemKind::*;
                let kind = state.kind();
                let (day, quiet) = (kind == Day, kind == Weekday || state.is_disabled());
                item.flex()
                    .items_center()
                    .justify_center()
                    .h(px(28.))
                    .rounded(px(6.))
                    .text_size(px(12.))
                    .map(|d| match kind {
                        Day | Weekday | Previous | Next => d.w(px(28.)),
                        MonthToggle | YearToggle => d.px_2().font_weight(FontWeight::SEMIBOLD),
                        Month | Year => d.w_full(),
                    })
                    .when(quiet || (day && state.is_muted()), |d| d.text_color(theme.faint))
                    .when(day && state.is_today(), |d| {
                        d.text_color(theme.accent).font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(state.is_in_range(), |d| d.bg(theme.row_selected))
                    .when(state.is_active() && !matches!(kind, MonthToggle | YearToggle), |d| {
                        d.bg(theme.accent_fill).text_color(gpui::white())
                    })
                    .when(!quiet && !state.is_active(), |d| {
                        d.cursor_pointer().hover(|s| s.bg(theme.row_hover))
                    })
                    .into_any_element()
            })
            .w(px(196.));
        let keys = this.clone();
        div()
            .key_context(CONTEXT)
            .capture_key_down(move |event, window, cx| {
                keys.update(cx, |this, cx| this.on_key(event, window, cx)).ok();
            })
            .flex()
            .gap_3()
            .text_color(theme.text)
            .when(!presets.is_empty(), |d| {
                d.child(div().flex().flex_col().gap_1().children(presets.into_iter().map(
                    |(label, first, last)| {
                        let this = this.clone();
                        Button::new(label).ghost().small().label(label).on_click(move |_, _, cx| {
                            this.update(cx, |this, cx| this.commit(first, last, cx)).ok();
                        })
                    },
                )))
            })
            .child(calendar)
    }
}

impl Focusable for DatePopup {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.trigger.clone()
    }
}

impl Render for DatePopup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (this, changed) = (cx.weak_entity(), cx.weak_entity());
        let trigger = Button::new("date")
            .key_context(TRIGGER_CONTEXT)
            .track_focus(&self.trigger)
            .icon(IconName::Calendar)
            .on_click(crate::a11y::press);
        let trigger = match self.label() {
            Some(label) => trigger
                .small()
                .accessibility_label(format!("Dates to export, {label}"))
                .label(label),
            None => trigger.ghost().xsmall().accessibility_label("Choose due date"),
        };
        Popover::new("date-popup")
            // Above the button: both places it is used are near the bottom.
            .anchor(if self.mode == Mode::Day { Anchor::BottomRight } else { Anchor::BottomLeft })
            .open(self.open)
            .on_open_change(move |open, window, cx| {
                let open = *open;
                changed.update(cx, |this, cx| this.set_open(open, window, cx)).ok();
            })
            .track_focus(&self.calendar.read(cx).focus_handle)
            .trigger(trigger)
            .content(move |_, window, cx| Self::render_popup(&this, window, cx))
    }
}

fn today() -> i64 {
    let now = now_ms();
    format::local_days(now, utc_offset_secs(now))
}

fn civil_date(day: i64) -> Option<civil::Date> {
    civil::date(1970, 1, 1).checked_add(Span::new().try_days(day).ok()?).ok()
}

fn day_number(date: civil::Date) -> i64 {
    format::days_from_civil(date.year().into(), date.month() as u32, date.day() as u32)
        .unwrap_or_default()
}

/// Days since the week containing `day` began.
fn into_week(day: i64, monday_first: bool) -> i64 {
    // 1970-01-01 was a Thursday.
    (day + if monday_first { 3 } else { 4 }).rem_euclid(7)
}

/// Where `key` moves the selection from `day`, or `None` if it isn't a
/// movement key.
fn moved(day: i64, key: &str, monday_first: bool) -> Option<i64> {
    let months = |n: i64| {
        let to = civil_date(day)?.checked_add(n.months()).ok()?;
        Some(day_number(to))
    };
    match key {
        "left" => Some(day - 1),
        "right" => Some(day + 1),
        "up" => Some(day - 7),
        "down" => Some(day + 7),
        "pageup" => months(-1),
        "pagedown" => months(1),
        "home" => Some(day - into_week(day, monday_first)),
        "end" => Some(day - into_week(day, monday_first) + 6),
        _ => None,
    }
}

/// The ranges offered beside the calendar: name, first and last day.
fn presets(today: i64, monday_first: bool) -> [(&'static str, i64, i64); 4] {
    let week = today - into_week(today, monday_first);
    let month = civil_date(today).map_or(today, |d| day_number(d.first_of_month()));
    let next = moved(month, "pagedown", monday_first).unwrap_or(month);
    let previous = moved(month, "pageup", monday_first).unwrap_or(month);
    [
        ("This week", week, week + 6),
        ("Last week", week - 7, week - 1),
        ("This month", month, next - 1),
        ("Last month", previous, month - 1),
    ]
}

/// `Fri 4 Dec 2026`.
fn long_label(day: i64) -> String {
    let iso = format::iso_date(day);
    format!("{} {}", format::day_label(day), iso.split('-').next().unwrap_or_default())
}

fn calendar_label(kind: CalendarItemKind, value: i32) -> SharedString {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const WEEKDAYS: [&str; 7] = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];
    let month = || MONTHS.get(value as usize - 1).copied().unwrap_or_default();
    match kind {
        CalendarItemKind::Previous => "‹".into(),
        CalendarItemKind::Next => "›".into(),
        CalendarItemKind::MonthToggle => month().into(),
        // Three to a row.
        CalendarItemKind::Month => month().get(..3).unwrap_or_default().into(),
        CalendarItemKind::Weekday => {
            WEEKDAYS.get(value as usize).copied().unwrap_or_default().into()
        }
        CalendarItemKind::Day | CalendarItemKind::Year | CalendarItemKind::YearToggle => {
            value.to_string().into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i64, m: u32, d: u32) -> i64 {
        format::days_from_civil(y, m, d).unwrap()
    }

    #[test]
    fn day_numbers_round_trip() {
        for d in [day(1970, 1, 1), day(1969, 12, 31), day(2024, 2, 29), day(2026, 12, 19)] {
            assert_eq!(day_number(civil_date(d).unwrap()), d);
        }
    }

    #[test]
    fn keys_move_the_selection() {
        let sat = day(2026, 12, 19);
        assert_eq!(moved(sat, "left", true), Some(sat - 1));
        assert_eq!(moved(sat, "down", true), Some(sat + 7));
        assert_eq!(moved(sat, "home", true), Some(day(2026, 12, 14)));
        assert_eq!(moved(sat, "end", true), Some(day(2026, 12, 20)));
        assert_eq!(moved(sat, "home", false), Some(day(2026, 12, 13)));
        assert_eq!(moved(sat, "end", false), Some(sat));
        assert_eq!(moved(sat, "pagedown", true), Some(day(2027, 1, 19)));
        // A shorter month takes its last day.
        assert_eq!(moved(day(2026, 3, 31), "pageup", true), Some(day(2026, 2, 28)));
        assert_eq!(moved(sat, "a", true), None);
    }

    #[test]
    fn presets_follow_the_week_start() {
        let today = day(2026, 12, 20); // a Sunday
        let [this, last, month, previous] = presets(today, true);
        assert_eq!((this.1, this.2), (day(2026, 12, 14), today));
        assert_eq!((last.1, last.2), (day(2026, 12, 7), day(2026, 12, 13)));
        assert_eq!((month.1, month.2), (day(2026, 12, 1), day(2026, 12, 31)));
        assert_eq!((previous.1, previous.2), (day(2026, 11, 1), day(2026, 11, 30)));
        let [this, last, ..] = presets(today, false);
        assert_eq!((this.1, this.2), (today, day(2026, 12, 26)));
        assert_eq!((last.1, last.2), (day(2026, 12, 13), day(2026, 12, 19)));
    }

    #[test]
    fn labels_name_the_year() {
        assert_eq!(long_label(day(2026, 12, 4)), "Fri 4 Dec 2026");
    }
}
