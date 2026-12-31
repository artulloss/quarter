//! A button that opens a calendar, for one day (an email task's due date), a
//! range of days (Review Time's CSV export), or the week or day Review Time
//! shows, where the days with entries have a dot and a button below goes to the
//! current one.
//!
//! The calendar grid, paging and popover are GPUI Kit's, drawn in Quarter's
//! colours. The keys are handled here, because the kit moves a keyboard cursor
//! it never draws: the arrows move the selection itself, ⇞/⇟ by a month and
//! ↖/↘ to the ends of the week; in a range ⇧ extends it, and where weeks are
//! picked every arrow moves by one. ↵ or space takes it, esc (or clicking away)
//! leaves the date as it was.
//!
//! Days are day numbers (days since 1970-01-01), as in `quarter_core::format`.

use std::cell::Cell;
use std::collections::HashSet;

use gpui::{
    Anchor, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Hsla,
    KeyDownEvent, SharedString, StyleRefinement, Subscription, WeakEntity, Window, div, prelude::*,
    px,
};
use gpui_kit::base::{
    Calendar, CalendarEvent, CalendarItemKind, CalendarState, CalendarView, Date,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{IconName, Sizable as _};
use jiff::civil::{self, Weekday};
use jiff::{Span, ToSpan as _};
use quarter_core::{TimerState, format, now_ms};
use quarter_platform::utc_offset_secs;

use crate::model::AppModel;
use crate::review_ai::midnight;
use crate::theme::{Ellipsize as _, Theme};

/// The open calendar.
pub(crate) const CONTEXT: &str = "DatePopup";
/// The button that opens it.
pub(crate) const TRIGGER_CONTEXT: &str = "DatePopupTrigger";

/// The day picked, or the first one of a range ([`DatePopup::value`] has both).
pub struct Picked(pub i64);

/// The calendar was closed without picking a day.
pub struct Dismissed;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Day,
    Range,
    Week,
}

/// The width and height of a day.
const DAY: f32 = 28.;
/// The dot under a day with entries.
const DOT: f32 = 4.;
/// On each side of the title's text (the kit's extra-small button).
pub(crate) const TITLE_PAD: f32 = 4.;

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
    /// Review Time's: the week or day it shows, which is the button's text.
    title: Option<SharedString>,
    /// The last day that can be picked.
    last: Option<i64>,
    /// The month (year, month) whose entries were looked up, and its days with
    /// entries, along with those shown of the months around it.
    marked: Option<(i32, u8)>,
    marks: HashSet<i64>,
    /// The day under the pointer, where weeks are picked.
    hovered: Option<i64>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<Picked> for DatePopup {}
impl EventEmitter<Dismissed> for DatePopup {}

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

    /// The week or day Review Time shows, as a button that goes to another one.
    /// [`Self::set_period`] says which.
    pub fn period(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new(model, Mode::Week, None, window, cx);
        this.title = Some(SharedString::default());
        // Clicking elsewhere in the window closes every calendar; this one also
        // goes when another window or app gets the keyboard.
        this._subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            if this.open && !window.is_window_active() {
                this.set_open(false, window, cx);
            }
        }));
        let calendar = this.calendar.clone();
        this._subscriptions.push(cx.observe(&calendar, |this, calendar, cx| {
            if !this.open {
                return;
            }
            // For a week, one click is enough.
            if let (Mode::Week, Date::Range(Some(day), None)) =
                (this.mode, calendar.read(cx).date())
            {
                let first = this.week_of(day_number(day), cx);
                this.commit(first, first + 6, cx);
            } else {
                this.look_up_entries(cx);
            }
        }));
        this
    }

    /// What Review Time shows now: `title`, from the day `first` on, and whether
    /// that is a whole week.
    pub fn set_period(&mut self, title: String, first: i64, week: bool) {
        self.title = Some(title.into());
        self.mode = if week { Mode::Week } else { Mode::Day };
        self.value = Some((first, if week { first + 6 } else { first }));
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
            title: None,
            last: None,
            marked: None,
            marks: HashSet::new(),
            hovered: None,
            _subscriptions: vec![subscription],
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
            // Review Time goes no further than the current week.
            self.last = self.title.is_some().then(|| self.week_of(today(), cx) + 6);
            let last_day = self.last;
            self.calendar.update(cx, |c, cx| {
                c.set_view(CalendarView::Day);
                if let Some(last_day) = last_day {
                    let after = move |d: &civil::Date| day_number(*d) > last_day;
                    c.set_disabled_matcher(after, window, cx);
                }
            });
            self.select(first, last, window, cx);
            (self.marked, self.hovered) = (None, None);
            self.look_up_entries(cx);
        } else {
            cx.emit(Dismissed);
        }
        cx.notify();
    }

    /// First day of the week containing `day`.
    fn week_of(&self, day: i64, cx: &App) -> i64 {
        day - into_week(day, self.monday_first(cx))
    }

    /// Finds the days with entries in the month shown, unless it was the last
    /// one looked up. Only for Review Time's title.
    fn look_up_entries(&mut self, cx: &mut Context<Self>) {
        let calendar = self.calendar.read(cx);
        let month = (calendar.current_year(), calendar.current_month());
        if self.title.is_none() || self.marked == Some(month) {
            return;
        }
        self.marked = Some(month);
        self.marks.clear();
        if let Some(first) = first_shown(month, self.monday_first(cx)) {
            let model = self.model.read(cx);
            // Six weeks at most.
            let sessions = model.store.sessions_between(midnight(first), midnight(first + 42));
            let day_of = |ts| format::local_days(ts, utc_offset_secs(ts));
            self.marks = sessions
                .unwrap_or_default()
                .iter()
                .filter(|s| !s.status.gone())
                .map(|s| day_of(s.span().start))
                .collect();
            if let TimerState::Running(active) = model.state() {
                self.marks.insert(day_of(active.started_at));
            }
        }
        cx.notify();
    }

    /// Selects from `anchor` to `head` in the calendar and shows `head`.
    /// Where weeks are picked, the one `head` is in.
    fn select(&mut self, anchor: i64, head: i64, window: &mut Window, cx: &mut Context<Self>) {
        let (anchor, head) = match self.mode {
            // The month to show is that of the first day.
            Mode::Week => (self.week_of(anchor, cx) + 6, self.week_of(anchor, cx)),
            _ => (anchor, head),
        };
        let (Some(first), Some(last)) =
            (civil_date(anchor.min(head)), civil_date(anchor.max(head)))
        else {
            return;
        };
        (self.anchor, self.head) = (anchor, head);
        let date = match self.mode {
            Mode::Day => Date::Single(Some(first)),
            Mode::Range | Mode::Week => Date::Range(Some(first), Some(last)),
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

    /// Picks today, or this week where weeks are picked.
    fn commit_current(&mut self, cx: &mut Context<Self>) {
        let today = today();
        if self.mode == Mode::Week {
            let first = self.week_of(today, cx);
            self.commit(first, first + 6, cx);
        } else {
            self.commit(today, today, cx);
        }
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
        } else if let Some(to) = moved(self.head, self.step(key), self.monday_first(cx)) {
            let to = self.last.map_or(to, |last| to.min(last));
            self.calendar.update(cx, |c, _| c.set_view(CalendarView::Day));
            let extend = self.mode == Mode::Range && keys.shift;
            self.select(if extend { self.anchor } else { to }, to, window, cx);
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    /// The key that `key` stands for: where weeks are picked, ← and → would
    /// otherwise seem to do nothing.
    fn step<'a>(&self, key: &'a str) -> &'a str {
        match (self.mode, key) {
            (Mode::Week, "left") => "up",
            (Mode::Week, "right") => "down",
            _ => key,
        }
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

    /// The pointer moved onto `day`, or off it.
    fn hover(&mut self, day: i64, over: bool, cx: &mut Context<Self>) {
        // Between two days, the new one may come first.
        let hovered = if over { Some(day) } else { self.hovered.filter(|h| *h != day) };
        if self.hovered != hovered {
            self.hovered = hovered;
            cx.notify();
        }
    }

    fn render_popup(this: &WeakEntity<Self>, window: &mut Window, cx: &mut App) -> gpui::Div {
        let Some(entity) = this.upgrade() else { return div() };
        let theme = Theme::for_appearance(window.appearance());
        let view = entity.read(cx);
        let monday = view.monday_first(cx);
        let presets = match view.mode {
            Mode::Day | Mode::Week => Vec::new(),
            Mode::Range => presets(today(), monday).to_vec(),
        };
        let weeks = view.mode == Mode::Week;
        // Review Time's way back to the present.
        let current = view.title.is_some().then_some(if weeks { "This week" } else { "Today" });
        let marks = view.marks.clone();
        let hovered = view.hovered.map(|day| view.week_of(day, cx));
        let shown = view.calendar.read(cx);
        // The kit doesn't say which day it asks for, but goes through them in
        // order, once for each time this is drawn.
        let next_day = Cell::new(
            first_shown((shown.current_year(), shown.current_month()), monday).unwrap_or_default(),
        );
        let this_popup = this.clone();
        let calendar = Calendar::new("calendar", &view.calendar)
            .first_day_of_week(if monday { Weekday::Monday } else { Weekday::Sunday })
            .label(calendar_label)
            .item(move |item, state, _, _| {
                use CalendarItemKind::*;
                let kind = state.kind();
                let (day, quiet) = (kind == Day, kind == Weekday || state.is_disabled());
                let number = next_day.get();
                if day {
                    next_day.set(number + 1);
                }
                let week = number - into_week(number, monday);
                let picks_week = weeks && day && !quiet;
                // A picked week is one bar, the others when hovered too.
                let in_week = weeks && state.is_in_range();
                let filled =
                    in_week || (state.is_active() && !matches!(kind, MonthToggle | YearToggle));
                let marked = day && marks.contains(&number);
                let popup = this_popup.clone();
                item.relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(DAY))
                    .rounded(px(6.))
                    .text_size(px(12.))
                    .map(|d| match kind {
                        Day | Weekday | Previous | Next => d.w(px(DAY)),
                        MonthToggle | YearToggle => d.px_2().font_weight(FontWeight::SEMIBOLD),
                        Month | Year => d.w_full(),
                    })
                    .when(quiet || (day && state.is_muted()), |d| d.text_color(theme.faint))
                    .when(day && state.is_today(), |d| {
                        d.text_color(theme.accent).font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(state.is_in_range(), |d| d.bg(theme.row_selected))
                    .when(filled, |d| d.bg(theme.accent_fill).text_color(gpui::white()))
                    .when(!quiet && !filled, |d| {
                        d.cursor_pointer().hover(|s| s.bg(theme.row_hover))
                    })
                    .when(picks_week, |d| {
                        d.cursor_pointer()
                            .when(!filled && hovered == Some(week), |d| d.bg(theme.row_hover))
                            .on_hover(move |over, _, cx| {
                                let over = *over;
                                popup.update(cx, |this, cx| this.hover(number, over, cx)).ok();
                            })
                    })
                    .when(weeks && day, |d| {
                        d.rounded_none()
                            .when(number == week, |d| d.rounded_l(px(6.)))
                            .when(number == week + 6, |d| d.rounded_r(px(6.)))
                    })
                    .when(marked, |d| {
                        d.aria_label(format!("{}, has entries", long_label(number))).child(
                            div()
                                .absolute()
                                .bottom(px(2.))
                                .left(px((DAY - DOT) / 2.))
                                .size(px(DOT))
                                .rounded_full()
                                .bg(if filled { gpui::white() } else { theme.accent }),
                        )
                    })
                    .into_any_element()
            })
            .w(px(196.));
        let keys = this.clone();
        let this_current = this.clone();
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
            .child(div().flex().flex_col().gap_2().child(calendar).when_some(
                current,
                |d, label| {
                    d.child(div().pt_2().border_t_1().border_color(theme.border).child(
                        Button::new("current").ghost().small().w_full().label(label).on_click(
                            move |_, _, cx| {
                                this_current.update(cx, |this, cx| this.commit_current(cx)).ok();
                            },
                        ),
                    ))
                },
            ))
    }
}

impl Focusable for DatePopup {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.trigger.clone()
    }
}

impl Render for DatePopup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (this, changed) = (cx.weak_entity(), cx.weak_entity());
        let trigger = Button::new("date")
            .key_context(TRIGGER_CONTEXT)
            .track_focus(&self.trigger)
            .icon(IconName::Calendar)
            .on_click(crate::a11y::press);
        let trigger = match (&self.title, self.label()) {
            (Some(title), _) => {
                let (muted, what) = (
                    Theme::for_appearance(window.appearance()).muted,
                    if self.mode == Mode::Week { "week" } else { "day" },
                );
                trigger_title(title, what, muted, &self.trigger)
            }
            (None, Some(label)) => trigger
                .small()
                .accessibility_label(format!("Dates to export, {label}"))
                .label(label),
            (None, None) => trigger.ghost().xsmall().accessibility_label("Choose due date"),
        };
        Popover::new("date-popup")
            // Review Time's title is at the top; the others are near the bottom,
            // so above the button.
            .anchor(match self.mode {
                _ if self.title.is_some() => Anchor::TopCenter,
                Mode::Day => Anchor::BottomRight,
                _ => Anchor::BottomLeft,
            })
            // The title gives way when the window is narrow.
            .trigger_style(StyleRefinement::default().min_w_0())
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

/// Review Time's week or day (`what`) as a button.
fn trigger_title(title: &SharedString, what: &str, color: Hsla, focus: &FocusHandle) -> Button {
    Button::new("period")
        .key_context(TRIGGER_CONTEXT)
        .track_focus(focus)
        .on_click(crate::a11y::press)
        .ghost()
        .xsmall()
        .min_w_0()
        .max_w_full()
        .accessibility_label(format!("{title}, choose a {what}"))
        .child(
            div().min_w_0().ellipsize().text_size(px(13.)).text_color(color).child(title.clone()),
        )
}

/// The first day in the calendar of a month (year, month): the start of the
/// week that the 1st is in.
fn first_shown((year, month): (i32, u8), monday_first: bool) -> Option<i64> {
    let first = format::days_from_civil(year.into(), month.into(), 1)?;
    Some(first - into_week(first, monday_first))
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
    fn a_month_is_shown_from_the_week_of_its_first_day() {
        // 1 December 2026 is a Tuesday.
        assert_eq!(first_shown((2026, 12), true), Some(day(2026, 11, 30)));
        assert_eq!(first_shown((2026, 12), false), Some(day(2026, 11, 29)));
        // 1 February 2027 is a Monday, 1 November 2026 a Sunday.
        assert_eq!(first_shown((2027, 2), true), Some(day(2027, 2, 1)));
        assert_eq!(first_shown((2026, 11), false), Some(day(2026, 11, 1)));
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
