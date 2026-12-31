//! The AI chat bar of Review Time: the conversation about a day, its proposed
//! edit and applying it.

use std::rc::Rc;
use std::time::Duration;

use gpui::{Animation, AnimationExt as _, WeakEntity, accesskit};
use gpui_kit::component::checkbox::Checkbox;
use quarter_ai::{AiError, Message, Request, Schema};
use quarter_core::timeedit::{Context as EditContext, Offer, OnClock};
use serde_json::{Value, json};

use super::*;
use crate::review_ai::{Note, Reviewed, Scope, outdated_preview};
use crate::text_input::TextInput;

/// An extra's line of label, which its checkbox is centred on.
const LABEL_LINE: f32 = 18.;

/// One pulse of "Thinking…", there and back.
const PULSE: Duration = Duration::from_millis(1400);
/// Enough for a slow fade.
const PULSE_FPS: f32 = 20.;

// The check: what it is called and says, all here.
/// Its button and shortcut, and what the edit log and notes call it.
pub(crate) const CHECK_NAME: &str = "Check my day";

/// What the AI is asked. The person never typed it, so it never reaches the
/// input.
fn check_request() -> String {
    format!(
        "{CHECK_NAME}. Look only for likely AM/PM mistakes, overlong or zero-minute entries and \
         unintelligible descriptions. Do not polish wording, and do not report gaps or missing \
         descriptions. For this answer only: leave \"operations\" empty and offer every fix as \
         its own extra, at most {}, most serious first. Never invent a description.",
        timeedit::MAX_EXTRAS
    )
}

/// What a check found, in place of the AI's own words: how many `suggestions`
/// it offers, and how many entries are `undescribed`, which Quarter counts.
fn check_line(suggestions: usize, undescribed: usize) -> String {
    let found = match suggestions {
        0 => "Nothing stands out".to_string(),
        1 => "1 thing to check".to_string(),
        n => format!("{n} things to check"),
    };
    match undescribed {
        0 => found,
        1 => format!("{found} · 1 entry has no description"),
        n => format!("{found} · {n} entries have no description"),
    }
}

/// Why ⌘D does nothing in an exchange about the week.
const CHECK_IN_WEEK: &str = "The check works on a day: discard this first (esc)";
/// Sent back once when a check answers with main operations.
const CHECK_REFUSED: &str = "The app rejected that answer: a check changes nothing by itself. \
     Leave \"operations\" empty and put each fix in \"extras\".";
/// Sent back once when a proposal can't be made.
/// `may_widen`: the week can be asked for instead.
fn retry_request(problems: &[String], may_widen: bool) -> String {
    let week = match may_widen {
        true => " If it is about another day, only set \"needs_week\" to true.",
        false => "",
    };
    format!(
        "The app rejected that proposal:\n- {}\nFix these problems and send the \
         complete answer again, extras included.{week}",
        problems.join("\n- ")
    )
}

/// The extra made of main operations a check insisted on: alone, or with others.
const CHECK_ONLY: &str = "Changes it suggested";
const CHECK_OTHERS: &str = "The other changes it suggested";
/// Instead of what a check found, when they can't even be offered.
const CHECK_IMPOSSIBLE: &str =
    "The AI suggested changes that can't be made, so nothing was changed";
const NO_EFFECT: &str = "They change nothing";

const NOTHING_TO_CHECK: &str = "Nothing to check: this day has no entries";

/// What the empty input says, and what VoiceOver calls it.
const PLACEHOLDER: &str = "Describe a change, e.g. “I took lunch from 12 to 12:45”";
const PROMPT: &str = "Ask AI to change your time";

/// Said while a request that turned out to need it is asked again.
const WIDENING: &str = "Looking at the whole week…";

/// What the bar says is being edited. A week's says that all of it is sent.
fn editing(scope: Scope) -> String {
    let day = |midnight: Millis| {
        let noon = midnight + 12 * quarter_core::HOUR;
        format::local_day_label(noon, utc_offset_secs(noon))
    };
    match scope {
        Scope::Day(start) => format!("AI · editing {}", day(start)),
        Scope::Week(start) => {
            // Without the weekdays: the line has little room.
            let date = |midnight: Millis| {
                let label = day(midnight);
                label.split_once(' ').map_or(label.clone(), |(_, date)| date.to_string())
            };
            let last = day_start(next_week(start) - 12 * quarter_core::HOUR);
            format!("AI · {} – {}, all entries sent", date(start), date(last))
        }
    }
}

/// The AI chat bar and its current proposal.
pub(super) struct Chat {
    pub(super) input: Entity<TextInput>,
    /// The day being edited, or the week once a request needed it.
    pub(super) scope: Scope,
    /// The day whose changes the timeline's preview shows: a day chat's own.
    pub(super) shown: Millis,
    /// Where that preview is scrolled to.
    pub(super) diff: ScrollHandle,
    /// Where the table's preview is scrolled to.
    pub(super) list: ScrollHandle,
    /// All of a long reply is shown, not its first two lines.
    whole_reply: bool,
    /// Where it is scrolled to then.
    reply_scroll: ScrollHandle,
    /// Conversation as sent to the AI (user text, assistant JSON).
    messages: Vec<Message>,
    /// What the person asked, for the edit log.
    requests: Vec<Asked>,
    /// Ticked extras still to be asked for: their offer, or the turn that
    /// told the AI of them, is gone.
    wanted: Vec<String>,
    reply: Option<String>,
    remarks: Remarks,
    pub(super) plan: Option<Plan>,
    extras: Option<Extras>,
    /// Validation problems with the latest proposal.
    pub(super) problems: Vec<String>,
    busy: bool,
    /// Busy getting current tasks and time, before the AI is asked.
    refreshing: bool,
    /// The latest request is out again with the whole week.
    widening: bool,
    /// The latest request went by cached data: current data was unavailable.
    outdated: bool,
    error: Option<String>,
    usage_limit: bool,
    /// The number of the request it awaits, 0 for none; other answers are
    /// stale.
    epoch: u64,
    /// What was applied, undone or redone since the chat was opened on this day.
    pub(super) notes: Vec<Note>,
}

/// A request the person made.
#[derive(Clone, Debug, PartialEq)]
struct Asked {
    /// Where its turn begins in the conversation.
    start: usize,
    text: String,
    /// The ticked extras the AI was told of with it.
    wanted: Vec<String>,
    /// It was [`CHECK_NAME`], not typed: its answer may only offer extras.
    check: bool,
    /// The day it was asked on, if it took the chat to the week.
    widened_from: Option<Millis>,
}

/// What ↵, ⌘↵ and the chat bar's button do.
#[derive(Debug, PartialEq)]
enum ChatStep {
    Send,
    Apply,
}

/// Text not sent yet is part of what is asked, such as "yes" to a question
/// that came with the proposal: it is sent, never dropped by applying a
/// proposal made without it.
fn chat_step(typed: &str, proposal: bool) -> Option<ChatStep> {
    match typed.trim() {
        "" => proposal.then_some(ChatStep::Apply),
        _ => Some(ChatStep::Send),
    }
}

/// The extras offered with the proposal on screen.
struct Extras {
    offer: Offer<OnClock>,
    /// The entries it was made for: ticks are planned against these.
    review: Rc<Reviewed>,
    /// What each would do, as the person sees it. The AI's label names it in
    /// the edit log and to the AI.
    shown: Vec<String>,
    ticked: Vec<bool>,
    /// Why each can't be ticked along with those ticked.
    clashes: Vec<Option<String>>,
    /// The proposal changes something without any of them.
    changes: bool,
    /// Where each stands in the AI's list, counted from 1.
    numbers: Vec<usize>,
    scroll: ScrollHandle,
}

impl Extras {
    /// Nothing ticked yet.
    fn new(
        offer: Offer<OnClock>,
        review: Reviewed,
        changes: bool,
        numbers: Vec<usize>,
        shown: Vec<String>,
    ) -> Self {
        let n = offer.extras().len();
        Self {
            offer,
            review: Rc::new(review),
            shown,
            ticked: vec![false; n],
            clashes: vec![None; n],
            changes,
            numbers,
            scroll: ScrollHandle::new(),
        }
    }

    /// Ticks or unticks extra `i` and plans the whole again. `Err`: why it
    /// can't be.
    fn toggle(&mut self, ctx: &EditContext<'_>, i: usize) -> Result<Plan, String> {
        if let Some(Some(why)) = self.clashes.get(i) {
            return Err(why.clone());
        }
        let mut ticked = self.ticked.clone();
        *ticked.get_mut(i).ok_or("no such extra")? ^= true;
        let plan = self.offer.plan(ctx, &ticked).map_err(|problems| problems.join("; "))?;
        // Several plans each, so worked out here and not while drawing.
        self.clashes = (0..ticked.len())
            .map(|j| (!ticked[j]).then(|| self.offer.clash(ctx, &ticked, j)).flatten())
            .map(|why| why.map(|why| self.as_shown(why)))
            .collect();
        self.ticked = ticked;
        Ok(plan)
    }

    /// `why`, which names extras by the AI's labels, with what is on screen.
    fn as_shown(&self, why: String) -> String {
        let named = self.offer.extras().iter().zip(&self.shown);
        named.fold(why, |why, (extra, shown)| {
            why.replace(&format!("“{}”", extra.label), &format!("“{shown}”"))
        })
    }

    /// Those ticked, or not, by number and label.
    fn named(&self, ticked: bool) -> Vec<(usize, String)> {
        let extras = self.offer.extras().iter().zip(&self.numbers).zip(&self.ticked);
        extras
            .filter(|(_, on)| **on == ticked)
            .map(|((e, n), _)| (*n, one_line(&e.label)))
            .collect()
    }

    /// The labels of those ticked, or of those not.
    fn labels(&self, ticked: bool) -> Vec<String> {
        let extras = self.offer.extras().iter().zip(&self.ticked);
        extras.filter(|(_, on)| **on == ticked).map(|(e, _)| one_line(&e.label)).collect()
    }
}

/// What each extra of the offer would do on top of the requested change, or the
/// AI's label for more than one entry.
fn suggestions<T: timeedit::OpTime>(
    ctx: &EditContext<'_>,
    offer: &Offer<T>,
    words: &diff::Words,
) -> Vec<String> {
    let without = offer.plan(ctx, &[]).unwrap_or_default();
    let shown = alone(ctx, offer).zip(offer.extras()).map(|(with, extra)| {
        diff::one_change(&without, &with, words).unwrap_or_else(|| one_line(&extra.label))
    });
    shown.collect()
}

/// The plan with each extra ticked by itself.
fn alone<'a, T: timeedit::OpTime>(
    ctx: &'a EditContext<'_>,
    offer: &'a Offer<T>,
) -> impl Iterator<Item = Plan> + 'a {
    let n = offer.extras().len();
    (0..n).map(move |i| {
        let only: Vec<bool> = (0..n).map(|j| j == i).collect();
        offer.plan(ctx, &only).unwrap_or_default()
    })
}

/// What the AI is told of the extras on screen along with the next request, so
/// that a tick is never lost. Numbered, as two may have the same label.
fn ticked_note(ticked: &[(usize, String)], not: &[(usize, String)]) -> String {
    let list = |named: &[(usize, String)]| {
        named.iter().map(|(n, l)| format!("#{n} “{l}”")).collect::<Vec<_>>().join(", ")
    };
    let mut note =
        String::from("(From the app, about the extras offered with your last proposal. ");
    if ticked.is_empty() {
        note.push_str("Ticked: none.");
    } else {
        note.push_str(&format!("Ticked, so make them part of \"operations\": {}.", list(ticked)));
    }
    if !not.is_empty() {
        note.push_str(&format!(" Not ticked: {}.", list(not)));
    }
    note.push(')');
    note
}

/// [`ticked_note`] once the offer is gone: only what is wanted, by name. A
/// `check` can't have them in its operations.
fn wanted_note(wanted: &[String], check: bool) -> String {
    let list = wanted.iter().map(|l| format!("“{l}”")).collect::<Vec<_>>().join(", ");
    let so = match check {
        false => "so make them part of \"operations\"",
        true => "so offer each again as an extra if it still applies",
    };
    format!("(From the app: the person also ticked these optional changes, {so}: {list}.)")
}

/// What the app says around a reply, kept apart from it: the reply also names
/// the edit.
#[derive(Debug, Default, PartialEq)]
struct Remarks {
    /// Extras the AI sent that aren't offered.
    unusable: usize,
}

impl Remarks {
    fn around(&self, reply: Option<&str>) -> Option<String> {
        let unusable = match self.unusable {
            0 => None,
            1 => Some("1 suggestion couldn't be used".to_string()),
            n => Some(format!("{n} suggestions couldn't be used")),
        };
        let parts = reply.map(str::to_string).into_iter().chain(unusable);
        parts.reduce(|said, more| then(&said, &more))
    }
}

/// Two sentences, the first of which may lack its full stop.
fn then(said: &str, more: &str) -> String {
    let stop = if said.ends_with(['.', '!', '?']) { "" } else { "." };
    format!("{said}{stop} {more}")
}

/// What became of a check's main operations.
#[derive(Debug, PartialEq)]
enum Folded {
    /// There were none to fold.
    No,
    /// Now the last extra, with this label.
    Offered(String),
    /// Why they can't be made.
    Impossible(Vec<String>),
}

/// An answer to go on with.
struct Answer {
    value: Value,
    folded: Folded,
    /// How many extras the AI sent.
    sent: usize,
    /// How many of those were left out only to make room for the folded one.
    surplus: usize,
    /// A check's main operations as sent, if they were folded; else null.
    operations: Value,
}

/// A proposal ready to be shown: its reply, what `offer_edit` gives, and what
/// its extras are shown as.
type Offered = (Option<String>, (Offer<OnClock>, Plan, Vec<usize>), Vec<String>);

/// What is to be said once it is known which extras are `kept`: the remarks,
/// and why a check's operations can't be made, if they can't. `surplus` of
/// those sent were left out only for the limit, which isn't said.
fn judge<T>(
    folded: Folded,
    sent: usize,
    surplus: usize,
    kept: &[timeedit::Extra<T>],
) -> (Remarks, Vec<String>) {
    // A folded extra is not one the AI sent.
    let (made, problems) = match folded {
        Folded::No => (false, Vec::new()),
        Folded::Offered(label) if kept.last().is_some_and(|e| e.label == label) => {
            (true, Vec::new())
        }
        // Left out of the offer all the same.
        Folded::Offered(_) => (false, vec![NO_EFFECT.to_string()]),
        Folded::Impossible(problems) => (false, problems),
    };
    let unusable = sent.saturating_sub(surplus + kept.len() - usize::from(made));
    (Remarks { unusable }, problems)
}

/// Main operations a check insisted on become one more extra. Rewritten in the
/// answer, so that the AI is later told of an extra it can read. `try_plan`
/// plans operations as sent. Also returns how many usable extras had to go for
/// it.
fn offer_operations(
    answer: &mut Value,
    try_plan: impl Fn(&Value) -> Result<Plan, Vec<String>>,
) -> (Folded, usize) {
    let ops = answer["operations"].take();
    answer["operations"] = json!([]);
    let plan = match try_plan(&ops) {
        Ok(plan) if !plan.is_empty() => plan,
        Ok(_) => return (Folded::Impossible(vec![NO_EFFECT.into()]), 0),
        Err(problems) => return (Folded::Impossible(problems), 0),
    };
    let mut extras = answer["extras"].as_array().cloned().unwrap_or_default();
    // Only those that hold up take room among the number keys.
    extras.retain(|e| {
        e["label"].as_str().is_some_and(|l| !l.trim().is_empty())
            && try_plan(&e["operations"]).is_ok_and(|p| !p.is_empty())
    });
    let surplus = extras.len().saturating_sub(timeedit::MAX_EXTRAS - 1);
    extras.truncate(timeedit::MAX_EXTRAS - 1);
    let what = if extras.is_empty() { CHECK_ONLY } else { CHECK_OTHERS };
    // Says in the footer, undo and the log what it did.
    let label = format!("{what} ({} replaced, {} new)", plan.superseded.len(), plan.created.len());
    extras.push(json!({ "label": label, "operations": ops }));
    answer["extras"] = extras.into();
    (Folded::Offered(label), surplus)
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The words for an applied edit: the reply, then the ticked extras; only
/// those if nothing else changed.
fn summary(reply: Option<&str>, request: &str, changes: bool, ticked: &[String]) -> String {
    let base = reply.unwrap_or(request);
    let ticked = ticked.iter().map(|l| one_line(l)).collect::<Vec<_>>().join("; ");
    match (ticked.as_str(), changes) {
        ("", _) => base.to_string(),
        (_, false) => ticked,
        _ => {
            let stop = if base.ends_with(['.', '!', '?']) { "" } else { "." };
            format!("{base}{stop} Also: {ticked}")
        }
    }
}

/// Takes the latest turn out of the conversation, with all the app added to
/// it, so that asking again doesn't ask for it twice. Returns what the input
/// should hold (the request, before anything `typed` since) and the ticked
/// extras the turn told of. A check's request is not the person's to send.
fn take_back(
    messages: &mut Vec<Message>,
    requests: &mut Vec<Asked>,
    typed: &str,
) -> Option<(String, Vec<String>)> {
    let Asked { start, text, wanted, check, .. } = requests.pop()?;
    messages.truncate(start);
    let text = match typed.trim() {
        // A check left what was typed in the input, and adds nothing to it.
        _ if check => typed.to_string(),
        "" => text,
        typed => format!("{text}; {typed}"),
    };
    Some((text, wanted))
}

/// Whether the chat holds the day: `M` waits while the AI is at work, or a
/// preview waits for an answer.
fn holds_the_day(busy: bool, proposal: bool, problems: bool) -> bool {
    busy || proposal || problems
}

/// Whether what the chat proposes is shown in place of the entries. Extras that
/// aren't ticked change nothing yet, so they leave them there.
pub(super) fn chat_previews(plan: Option<&Plan>, problems: &[String]) -> bool {
    plan.is_some_and(|p| !p.is_empty()) || !problems.is_empty()
}

/// Longest reply that surely fits in two lines of the smallest window.
const SHORT_REPLY: usize = 120;

/// Whether a reply is cut to two lines, with a button for the rest.
fn is_long(reply: &str) -> bool {
    reply.chars().count() > SHORT_REPLY || reply.lines().count() > 2
}

/// What an open chat holds that can't be had again.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Held {
    Nothing,
    /// A conversation, and nothing typed since.
    Said,
    /// Text not sent yet.
    Typed,
}

/// What becomes of an open chat once the app is elsewhere.
#[derive(Debug, PartialEq)]
enum Follow {
    Stay,
    /// A new chat on the day the app is on, keeping what was typed.
    Restart,
    Close,
}

/// Decides that for a chat about the day or week `from..to`. `here` is what its
/// start has to be in to stay, `selected` the day of the selected entry, and
/// `chosen` whether the person went there, not undo or a resolved conflict.
fn follow(
    (from, to): (Millis, Millis),
    (start, end): (Millis, Millis),
    selected: Option<Millis>,
    chosen: bool,
    held: Held,
) -> Follow {
    let gone = !(start..end).contains(&from);
    let moved = selected.is_some_and(|day| !(from..to).contains(&day));
    if moved && (gone || chosen || held == Held::Nothing) {
        Follow::Restart
    } else if !gone {
        Follow::Stay
    } else if held == Held::Typed {
        Follow::Restart
    } else {
        Follow::Close
    }
}

/// Why the chat can neither ask about `scope` nor change it, if it can't. Only
/// the `loaded` week's entries can be read: another day looks empty, and what
/// is added to it could overlap what is there.
fn not_loaded(scope: Scope, (start, end): (Millis, Millis)) -> Option<&'static str> {
    let (from, to) = scope.range();
    (from < start || to > end).then_some(match scope {
        Scope::Day(_) => "Go back to the week of that day first",
        Scope::Week(_) => "Go back to that week first",
    })
}

/// What a refused Apply says. The chat can be asked for another preview, which
/// `M` and suggestions can't.
fn refusal(error: String) -> String {
    match outdated_preview(&error) {
        true => format!("{error}; ask again for a fresh preview"),
        false => error,
    }
}

/// Why an extra can't be ticked once an entry it was offered with changed.
const CHANGED_SINCE: &str = "Some entries changed since. Check or ask again";

/// Said while ticks are on their way to the next request.
const TICKS_KEPT: &str = "What you ticked will be asked for again";

/// Shown for `M` while a request is out.
const WAIT: &str = "Wait for the AI or cancel it (esc) first";

impl Chat {
    /// A chat about the day starting at `day` with nothing said yet.
    fn new(input: Entity<TextInput>, day: Millis) -> Self {
        Self {
            input,
            scope: Scope::Day(day),
            shown: day,
            diff: ScrollHandle::new(),
            list: ScrollHandle::new(),
            whole_reply: false,
            reply_scroll: ScrollHandle::new(),
            messages: Vec::new(),
            requests: Vec::new(),
            wanted: Vec::new(),
            reply: None,
            remarks: Remarks::default(),
            plan: None,
            extras: None,
            problems: Vec::new(),
            busy: false,
            refreshing: false,
            widening: false,
            outdated: false,
            error: None,
            usage_limit: false,
            epoch: 0,
            notes: Vec::new(),
        }
    }

    /// Whether the latest request has to be asked again with `week`, the one on
    /// screen, as its `answer` says; if so the chat is about that week from here
    /// on. Once per exchange, and never for a check.
    fn widen(&mut self, answer: &Value, week: Millis) -> bool {
        let (Scope::Day(day), Some(asked)) = (self.scope, self.requests.last_mut()) else {
            return false;
        };
        if asked.check || answer["needs_week"] != true {
            return false;
        }
        asked.widened_from = Some(day);
        // Answers sent back before this one were about the day alone.
        self.messages.truncate(asked.start + 1);
        self.scope = Scope::Week(week);
        self.widening = true;
        true
    }

    /// Turns the timeline's preview to `day`, at its first change.
    fn show_preview_day(&mut self, day: Millis) {
        self.shown = day;
        if let Some(plan) = &self.plan {
            self.diff.set_offset(point(px(0.), px(-diff::first_change(plan, day))));
        }
    }

    /// A new proposal opens at its first change, or a week's first day with one.
    fn open_preview(&mut self) {
        self.list = ScrollHandle::new();
        let Some(plan) = &self.plan else { return };
        let day = match self.scope {
            Scope::Day(day) => day,
            Scope::Week(start) => diff::days_of(plan).first().copied().unwrap_or(start),
        };
        self.diff = ScrollHandle::new();
        self.show_preview_day(day);
    }

    /// After a tick: brings what it changed, from `before`, into view.
    fn show_ticked(&mut self, before: &Plan) {
        let Some(plan) = &self.plan else { return };
        let Some(row) = diff::ticked_row(before, plan, self.shown) else { return };
        let (start, end) = (row.started_at, row.ended_at);
        // The table's too, for when it is the view.
        let week = matches!(self.scope, Scope::Week(_));
        let lines = diff::lines(plan, week);
        if let Some((line, with)) = diff::ticked_lines(&lines, plan, row) {
            // Scrolling goes only as far as it must, so asking for the lower
            // of the two from above, or the upper from below, shows both.
            let above = lines_above(plan, &self.problems);
            let (upper, lower) = (above + line.min(with), above + line.max(with));
            let past = self.list.top_item() >= upper;
            self.list.scroll_to_item(if past { upper } else { lower });
        }
        let day = match self.scope {
            Scope::Day(day) => day,
            Scope::Week(_) => day_start(start),
        };
        if day != self.shown {
            self.show_preview_day(day);
        }
        // A preview that only now appears was opened at the change.
        if !before.is_empty() {
            timeline::reveal_in(&self.diff, day, Span::new(start, end - start));
        }
    }

    fn step(&self, cx: &App) -> Option<ChatStep> {
        chat_step(self.input.read(cx).text(), self.proposed().is_some())
    }

    /// What it would change. A proposal that only offers extras has nothing to
    /// preview or apply until one is ticked.
    pub(super) fn proposed(&self) -> Option<&Plan> {
        self.plan.as_ref().filter(|p| !p.is_empty())
    }

    pub(super) fn previews(&self) -> bool {
        chat_previews(self.plan.as_ref(), &self.problems)
    }

    /// Whether it stays where it is whatever is selected, `week` being loaded.
    /// Behind a preview the person can't see the selection, and suggestions
    /// about a day stand while they look at the others of its week, until a
    /// further request replaces them.
    fn stays(&self, (start, end): (Millis, Millis)) -> bool {
        let offers = self.extras.is_some() && (start..end).contains(&self.scope.start());
        self.previews() || (offers && !self.busy)
    }

    /// Whether it is about another day than `day`, the one on screen, so that
    /// something typed now can't be meant for it.
    fn is_elsewhere(&self, day: Millis) -> bool {
        matches!(self.scope, Scope::Day(about) if about != day) && !self.previews()
    }

    pub(super) fn holds_the_day(&self) -> bool {
        holds_the_day(self.busy, self.proposed().is_some(), !self.problems.is_empty())
    }

    /// Lets go of extras offered with entries that are no longer as they were
    /// then, and says so. `now` looks an entry up by id, `day` is where the
    /// chat goes on.
    fn drop_outdated(&mut self, now: impl Fn(i64) -> Option<timeedit::Entry>, day: Millis) -> bool {
        let outdated = |e: &Extras| timeedit::stale(&e.review.entries, now);
        if !self.extras.as_ref().is_some_and(outdated) {
            return false;
        }
        self.start_over(day);
        self.error = Some(CHANGED_SINCE.into());
        true
    }

    fn held(&self, cx: &App) -> Held {
        if !self.input.read(cx).text().trim().is_empty() {
            Held::Typed
        } else if self.messages.is_empty() {
            Held::Nothing
        } else {
            Held::Said
        }
    }

    /// Numbers a request to be answered. `last` counts them for the whole
    /// window: a chat closed or restarted leaves none another could take.
    fn expect_answer(&mut self, last: &mut u64) -> u64 {
        *last += 1;
        self.epoch = *last;
        *last
    }

    /// Why `M` has to wait, if it has.
    pub(super) fn merge_waits(&self) -> Option<&'static str> {
        self.holds_the_day().then_some(match self.busy {
            true => WAIT,
            false => PREVIEW_FIRST,
        })
    }

    /// Ends the exchange, leaving the bar ready for another about `day`. The
    /// notes stay.
    fn start_over(&mut self, day: Millis) {
        (self.scope, self.shown) = (Scope::Day(day), day);
        self.widening = false;
        self.whole_reply = false;
        self.messages.clear();
        self.requests.clear();
        self.wanted.clear();
        self.reply = None;
        self.remarks = Remarks::default();
        self.plan = None;
        self.extras = None;
        self.problems.clear();
        self.error = None;
        self.usage_limit = false;
        self.outdated = false;
    }

    /// Whether the check can be asked for: nothing is out or waits for an
    /// answer, and the chat is about a day.
    fn offers_check(&self) -> bool {
        let day = matches!(self.scope, Scope::Day(_));
        day && !self.holds_the_day() && self.extras.is_none()
    }

    /// The status line unless it is busy, if there is anything to say, and
    /// whether it is an error.
    fn said(&self) -> Option<(String, bool)> {
        let said = match &self.error {
            Some(e) => Some(e.clone()),
            None => self.remarks.around(self.reply.as_deref()),
        };
        let error = self.error.is_some();
        // On screen, the extras say what is ticked.
        if self.wanted.is_empty() || self.extras.is_some() {
            return said.map(|said| (said, error));
        }
        let said = match said {
            Some(said) => then(&said, TICKS_KEPT),
            None => TICKS_KEPT.to_string(),
        };
        Some((said, error))
    }

    /// Adds an answer to the conversation. A check changes nothing by itself:
    /// main operations are sent back once, as an invalid proposal is (`None`:
    /// ask again), then offered as an extra. In a week only what was asked for
    /// counts.
    fn take_answer(
        &mut self,
        mut value: Value,
        may_retry: bool,
        try_plan: impl Fn(&Value) -> Result<Plan, Vec<String>>,
    ) -> Option<Answer> {
        let unasked = self.requests.last().is_some_and(|a| a.check)
            && value["operations"].as_array().is_some_and(|ops| !ops.is_empty());
        if let (Scope::Week(_), Some(answer)) = (self.scope, value.as_object_mut()) {
            answer.insert("extras".into(), json!([]));
        }
        let sent = value["extras"].as_array().map_or(0, Vec::len);
        let ((folded, surplus), operations) = match unasked && !may_retry {
            true => {
                let operations = value["operations"].clone();
                (offer_operations(&mut value, try_plan), operations)
            }
            false => ((Folded::No, 0), Value::Null),
        };
        self.messages.push(Message::assistant(value.to_string()));
        if unasked && may_retry {
            self.messages.push(Message::user(CHECK_REFUSED));
            return None;
        }
        Some(Answer { value, folded, sent, surplus, operations })
    }

    /// Puts what became of an answer on screen: the offer, or why there is
    /// none. `review` is what it was planned against.
    fn show(
        &mut self,
        answer: Answer,
        outcome: Result<Offered, (Option<String>, Vec<String>)>,
        review: Reviewed,
    ) {
        self.widening = false;
        self.whole_reply = false;
        self.reply_scroll = ScrollHandle::new();
        match outcome {
            Ok((reply, (offer, plan, numbers), shown)) => {
                let surplus = answer.surplus + offer.surplus();
                let (remarks, problems) =
                    judge(answer.folded, answer.sent, surplus, offer.extras());
                let check = self.requests.last().is_some_and(|a| a.check);
                self.reply = match check {
                    _ if !problems.is_empty() => Some(CHECK_IMPOSSIBLE.into()),
                    // Something did stand out: the remark says what became of it.
                    true if offer.extras().is_empty() && remarks.unusable > 0 => None,
                    true => {
                        let blank = |e: &&timeedit::Entry| e.note.trim().is_empty();
                        let undescribed = review.entries.iter().filter(blank).count();
                        Some(check_line(offer.extras().len(), undescribed))
                    }
                    false => reply,
                };
                self.remarks = remarks;
                // So that "try that again" means something to the AI.
                if !problems.is_empty() {
                    self.messages.push(Message::user(format!(
                        "The app rejected the operations of that answer, so none of them was \
                         made or offered: {}\n- {}",
                        answer.operations,
                        problems.join("\n- ")
                    )));
                }
                self.problems = problems;
                let offered = !offer.extras().is_empty();
                self.extras =
                    offered.then(|| Extras::new(offer, review, !plan.is_empty(), numbers, shown));
                self.plan = (offered || !plan.is_empty()).then_some(plan);
                self.open_preview();
            }
            Err((reply, problems)) => {
                self.reply = reply;
                self.remarks = Remarks::default();
                self.plan = None;
                self.extras = None;
                self.problems = problems;
            }
        }
    }

    /// Adds `text` to the conversation as the next request.
    fn push_request(&mut self, text: String) {
        self.push_turn(text, false);
    }

    /// Adds [`check_request`] to the conversation as the next request.
    fn push_check(&mut self) {
        self.push_turn(CHECK_NAME.into(), true);
    }

    fn push_turn(&mut self, text: String, check: bool) {
        let kept = std::mem::take(&mut self.wanted);
        // Extras on screen say more than what was kept from before them.
        let (note, wanted) = match &self.extras {
            Some(e) => (Some(ticked_note(&e.named(true), &e.named(false))), e.labels(true)),
            None => ((!kept.is_empty()).then(|| wanted_note(&kept, check)), kept),
        };
        // Read by the AI only: taking the turn back drops it.
        let request = if check { check_request() } else { text.clone() };
        let told = match note {
            Some(note) => format!("{request}\n\n{note}"),
            None => request.to_string(),
        };
        self.requests.push(Asked {
            start: self.messages.len(),
            text,
            wanted,
            check,
            widened_from: None,
        });
        self.messages.push(Message::user(told));
    }

    /// The entries are no longer as previewed: the preview goes, the request
    /// comes back and what was ticked will be asked for again.
    fn refused(&mut self, cx: &mut App) {
        let screen = self.extras.take().map(|e| (e.labels(true), e.labels(false)));
        self.plan = None;
        self.reply = None;
        self.remarks = Remarks::default();
        self.problems.clear();
        // The turn taken back is the one whose answer was on screen.
        self.take_back_turn(cx);
        if let Some((ticked, not)) = screen {
            self.wanted.retain(|l| !not.contains(l) && !ticked.contains(l));
            self.wanted.extend(ticked);
        }
    }

    /// [`take_back`], with the request put back in the input and, if it took
    /// the chat to the week, the chat back on its day.
    fn take_back_turn(&mut self, cx: &mut App) {
        self.widening = false;
        if let Some(day) = self.requests.last().and_then(|a| a.widened_from) {
            (self.scope, self.shown) = (Scope::Day(day), day);
        }
        let typed = self.input.read(cx).text().to_string();
        if let Some((text, wanted)) = take_back(&mut self.messages, &mut self.requests, &typed) {
            self.wanted = wanted;
            self.input.update(cx, |i, cx| i.set_text(&text, cx));
        }
    }
}

impl HistoryView {
    // ---- AI chat -----------------------------------------------------------------

    /// A fresh chat bar for the day starting at `day`.
    fn new_chat(&self, day: Millis, cx: &mut Context<Self>) -> Chat {
        let colors = input_colors(&self.theme);
        let input = cx.new(|cx| TextInput::new(PLACEHOLDER, colors, cx).labelled(PROMPT));
        Chat::new(input, day)
    }

    /// Keeps an open chat on the selected entry's day; moving to another day
    /// starts a fresh conversation there, unless it [`Chat::stays`].
    /// With a window, focus moves to the new input if the old one had it.
    pub(super) fn sync_chat_day(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        // A conflict or a merge preview selects what it is about, not what the
        // person is chatting about.
        if self.merge.is_some() || self.conflict.is_some() {
            return;
        }
        let week = self.model.read(cx).history_week();
        if self.chat.as_ref().is_some_and(|c| c.stays(week)) {
            return;
        }
        self.follow_chat(true, window, cx);
    }

    /// Keeps an open chat, moves it or closes it, by [`follow`].
    fn follow_chat(&mut self, chosen: bool, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(chat) = &self.chat else { return };
        let week = self.model.read(cx).history_week();
        // What the person goes to is the timeline's one day. The app's own
        // moves, and any within a week chat's week, leave it where it is.
        let day_chat = matches!(chat.scope, Scope::Day(_));
        let here = if chosen && day_chat && self.in_timeline() {
            (self.timeline.day, self.timeline.day + 1)
        } else {
            week
        };
        let selected = self.selected_session(cx).is_some().then(|| self.current_day(cx));
        match follow(chat.scope.range(), here, selected, chosen, chat.held(cx)) {
            Follow::Stay => {}
            Follow::Restart => self.restart_chat(self.current_day(cx), window, cx),
            Follow::Close => self.close_chat(cx),
        }
    }

    /// Closes the chat bar, keeping what was typed and not sent.
    fn close_chat(&mut self, cx: &App) {
        let Some(chat) = self.chat.take() else { return };
        let typed = chat.input.read(cx).text();
        self.unsent = if typed.trim().is_empty() { String::new() } else { typed.to_string() };
    }

    /// Starts a new conversation about `day`, keeping what was typed and not
    /// sent.
    fn restart_chat(&mut self, day: Millis, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(old) = &self.chat else { return };
        let typed = old.input.read(cx).text().to_string();
        let had_focus = window.as_ref().is_some_and(|w| old.input.focus_handle(cx).is_focused(w));
        let chat = self.new_chat(day, cx);
        chat.input.update(cx, |i, cx| i.set_text(&typed, cx));
        if let (true, Some(window)) = (had_focus, window) {
            chat.input.focus_handle(cx).focus(window, cx);
        }
        self.chat = Some(chat);
    }

    /// After the app itself selected an entry, or none.
    pub(super) fn settle_chat_day(&mut self, cx: &mut Context<Self>) {
        self.follow_chat(false, None, cx);
    }

    pub(super) fn typing_in_chat(&self, window: &Window, cx: &App) -> bool {
        self.chat.as_ref().is_some_and(|c| c.input.focus_handle(cx).is_focused(window))
    }

    /// After a click that went to another day or view: gives the keyboard back
    /// to the chat input if it had it, so that typing goes on.
    pub(super) fn keep_typing(&self, typing: bool, window: &mut Window, cx: &mut App) {
        if let Some(chat) = self.chat.as_ref().filter(|_| typing) {
            chat.input.focus_handle(cx).focus(window, cx);
        }
    }

    /// Whether what the chat is about can be read; says why in the chat bar if
    /// not.
    fn chat_day_loaded(&mut self, cx: &mut Context<Self>) -> bool {
        let week = self.model.read(cx).history_week();
        let Some(chat) = &mut self.chat else { return false };
        let Some(why) = not_loaded(chat.scope, week) else { return true };
        chat.error = Some(why.into());
        cx.notify();
        false
    }

    /// Whether the chat is about a week.
    pub(super) fn week_chat(&self) -> bool {
        self.chat.as_ref().is_some_and(|c| matches!(c.scope, Scope::Week(_)))
    }

    /// The day on screen in the preview of a week's edit.
    pub(super) fn week_preview_day(&self) -> Option<Millis> {
        let chat = self.chat.as_ref().filter(|c| c.proposed().is_some() && self.week_chat())?;
        (self.merge.is_none() && self.conflict.is_none()).then_some(chat.shown)
    }

    /// Shows the changed day before or after in a week's preview. False if
    /// there is no such preview on screen.
    pub(super) fn step_change(&mut self, later: bool, cx: &mut Context<Self>) -> bool {
        if self.displayed_view(cx) != View::Timeline || self.week_preview_day().is_none() {
            return false;
        }
        let Some(chat) = &mut self.chat else { return false };
        let days = chat.plan.as_ref().map(diff::days_of).unwrap_or_default();
        if let Some(day) = diff::next_of(&days, chat.shown, later) {
            chat.show_preview_day(day);
            cx.notify();
        }
        true
    }

    pub(super) fn prev_change(&mut self, _: &PrevChange, _: &mut Window, cx: &mut Context<Self>) {
        self.step_change(false, cx);
    }

    pub(super) fn next_change(&mut self, _: &NextChange, _: &mut Window, cx: &mut Context<Self>) {
        self.step_change(true, cx);
    }

    /// `/`: opens the chat bar for the selected entry's day.
    pub(super) fn open_chat(&mut self, _: &OpenChat, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.read(cx).ai().is_none() {
            let problem = self.model.read(cx).ai_state.problem.as_deref().map(String::from);
            self.notice =
                Some(problem.unwrap_or_else(|| {
                    format!("Turn on AI in {}", crate::keymap::settings_token())
                }));
            cx.notify();
            return;
        }
        if !self.times_saved(cx) || !self.settle_editor(cx) {
            return;
        }
        // An open chat is only given the keyboard: it follows the selection
        // itself (`sync_chat_day`).
        if self.chat.is_none() {
            let chat = self.new_chat(self.current_day(cx), cx);
            let unsent = std::mem::take(&mut self.unsent);
            chat.input.update(cx, |i, cx| i.set_text(&unsent, cx));
            self.chat = Some(chat);
        }
        if let Some(chat) = &self.chat {
            chat.input.focus_handle(cx).focus(window, cx);
        }
        self.notice = None;
        cx.notify();
    }

    /// ↵: sends the request (or applies the proposal when the line is empty).
    pub(super) fn chat_send(&mut self, _: &ChatSend, window: &mut Window, cx: &mut Context<Self>) {
        self.chat_continue(window, cx);
    }

    /// ⌘↵: applies the previewed edit, once nothing typed is left to send.
    pub(super) fn chat_apply(
        &mut self,
        _: &ChatApply,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chat_continue(window, cx);
    }

    fn chat_continue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A merge preview or a conflict waits for its own answer.
        if self.merge.is_some() || self.conflict.is_some() {
            self.preview_settled(cx);
            return;
        }
        match self.chat.as_ref().and_then(|c| c.step(cx)) {
            Some(ChatStep::Send) => self.ask(false, window, cx),
            Some(ChatStep::Apply) => self.apply_proposal(window, cx),
            None => {}
        }
    }

    /// ⌘D: asks the AI to look the day over. What is typed stays where it is.
    pub(super) fn check_day(&mut self, _: &CheckDay, window: &mut Window, cx: &mut Context<Self>) {
        if self.merge.is_some() || self.conflict.is_some() {
            self.preview_settled(cx);
            return;
        }
        let Some(chat) = &self.chat else { return };
        if chat.offers_check() {
            self.ask(true, window, cx);
        } else if self.week_chat() && !chat.busy {
            self.notice = Some(CHECK_IN_WEEK.into());
            cx.notify();
        }
    }

    /// ⇧⌘M: all of a long reply, or its first lines again.
    pub(super) fn toggle_reply(&mut self, _: &ToggleReply, _: &mut Window, cx: &mut Context<Self>) {
        let folds =
            |c: &Chat| !c.busy && c.said().is_some_and(|(said, error)| !error && is_long(&said));
        let Some(chat) = self.chat.as_mut().filter(|c| folds(c)) else {
            // No button, so the key is not the chat's.
            cx.propagate();
            return;
        };
        chat.whole_reply = !chat.whole_reply;
        cx.notify();
    }

    /// Starts a turn: the check, or what is typed.
    fn ask(&mut self, check: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = &self.chat else { return };
        if chat.busy {
            return;
        }
        // The AI is told what is saved.
        if !self.chat_day_loaded(cx) || !self.times_saved(cx) || !self.settle_editor(cx) {
            return;
        }
        self.drop_clash_notice();
        // Suggestions, or an undo, can have kept it on a day that is no longer
        // the one on screen.
        let day = self.current_day(cx);
        let kept = |c: &Chat| c.extras.is_some() || self.in_timeline();
        if !check && self.chat.as_ref().is_some_and(|c| kept(c) && c.is_elsewhere(day)) {
            self.restart_chat(day, Some(window), cx);
        }
        let Some(chat) = &mut self.chat else { return };
        if check {
            chat.push_check();
        } else {
            let text = chat.input.read(cx).text().trim().to_string();
            chat.input.update(cx, |i, cx| i.set_text("", cx));
            chat.push_request(text);
        }
        self.refresh_and_ask_ai(cx);
    }

    /// Asks the AI once the tasks and the day's time are current, so that it
    /// knows what was just changed at the provider. If they can't be fetched,
    /// cached ones do.
    fn refresh_and_ask_ai(&mut self, cx: &mut Context<Self>) {
        let Some(chat) = &mut self.chat else { return };
        chat.busy = true;
        chat.refreshing = true;
        chat.error = None;
        chat.usage_limit = false;
        let (epoch, scope) = (chat.expect_answer(&mut self.chat_requests), chat.scope);
        cx.notify();
        let refresh = self.model.update(cx, |model, cx| model.refresh_for_ai(scope, cx));
        cx.spawn(async move |this, cx| {
            let result = refresh.await;
            let _ = this.update(cx, |this, cx| {
                // Cancelled, or moved to another day.
                let Some(chat) = this.chat.as_mut().filter(|c| c.epoch == epoch) else { return };
                if let Err(e) = &result {
                    eprintln!("quarter: asking the AI with cached data: {e}");
                }
                chat.outdated = result.is_err();
                chat.refreshing = false;
                chat.busy = false;
                this.ask_ai(true, cx);
            });
        })
        .detach();
    }

    /// Sends the conversation. `may_retry`: on an invalid proposal, tell the
    /// AI what was wrong and ask once more before showing the problems.
    fn ask_ai(&mut self, may_retry: bool, cx: &mut Context<Self>) {
        // The week can change while the current data is fetched.
        if !self.chat_day_loaded(cx) {
            if let Some(chat) = &mut self.chat {
                chat.take_back_turn(cx);
            }
            return;
        }
        // Read each time, so a retry names what is selected by then.
        let selected = self.selected_session(cx).map(|s| s.id);
        let Some(chat) = &mut self.chat else { return };
        let model = self.model.read(cx);
        let Some(ai) = model.ai() else {
            chat.error =
                Some(format!("AI is off. Turn it on in {}", crate::keymap::settings_token()));
            chat.take_back_turn(cx);
            cx.notify();
            return;
        };
        let review = model.review(chat.scope);
        // Known only now: the refresh may have brought in the day's time.
        if review.entries.is_empty() && chat.requests.last().is_some_and(|a| a.check) {
            chat.reply = Some(NOTHING_TO_CHECK.into());
            chat.remarks = Remarks::default();
            chat.take_back_turn(cx);
            if self.notice.as_deref() == Some(WAIT) {
                self.notice = None;
            }
            cx.notify();
            return;
        }
        // What it is asked about, to tell whether that changes meanwhile.
        let sent = review.entries.clone();
        let request = Request {
            instructions: model.review_instructions(&review, selected, &chat.notes),
            messages: chat.messages.clone(),
            schema: Some(Schema { name: "time_edit", schema: timeedit::proposal_schema() }),
        };
        chat.busy = true;
        chat.error = None;
        chat.usage_limit = false;
        let epoch = chat.expect_answer(&mut self.chat_requests);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = crate::ai::run_json(ai, request).await;
            let _ = this.update(cx, |this, cx| this.on_answer(epoch, may_retry, &sent, result, cx));
        })
        .detach();
    }

    fn on_answer(
        &mut self,
        epoch: u64,
        may_retry: bool,
        sent: &[timeedit::Entry],
        result: quarter_ai::AiResult<(Value, String)>,
        cx: &mut Context<Self>,
    ) {
        // A further answer keeps the view picked for the preview on screen.
        let was_previewing = self.previewing();
        let Some(chat) = &mut self.chat else { return };
        if chat.epoch != epoch {
            return;
        }
        chat.busy = false;
        if self.notice.as_deref() == Some(WAIT) {
            self.notice = None;
        }
        let value = match result {
            Ok((v, _via)) => v,
            Err(e) => {
                chat.usage_limit = e == AiError::UsageLimit;
                chat.error = Some(match e {
                    AiError::UsageLimit => "Usage limit reached. Review your plan or this \
                                           app's limit in ChatGPT settings"
                        .into(),
                    other => other.to_string(),
                });
                // Give the request back so it can be resent.
                chat.take_back_turn(cx);
                cx.notify();
                return;
            }
        };
        if timeedit::stale(sent, |id| self.model.read(cx).entry_now(id)) {
            // Its answer is about entries that are no longer so.
            chat.reply = None;
            chat.remarks = Remarks::default();
            chat.plan = None;
            chat.extras = None;
            chat.problems.clear();
            chat.take_back_turn(cx);
            chat.error = Some("Some entries changed while the AI was working. Ask again".into());
            cx.notify();
            return;
        }
        let week = self.model.read(cx).history_week().0;
        if chat.widen(&value, week) {
            self.refresh_and_ask_ai(cx);
            return;
        }
        let model = self.model.read(cx);
        let review = model.review(chat.scope);
        let answer = chat.take_answer(value, may_retry, |ops| {
            let proposal = json!({ "operations": ops });
            let ops = timeedit::parse_proposal(&proposal).map_err(|e| vec![e])?.ops;
            model.plan_edit(&review, &ops)
        });
        let Some(answer) = answer else {
            self.ask_ai(false, cx);
            return;
        };
        // The reply goes on screen only with the plan it belongs to.
        let outcome =
            timeedit::parse_proposal(&answer.value).map_err(|e| (None, vec![e])).and_then(|p| {
                let reply = Some(p.reply).filter(|r| !r.is_empty());
                match model.offer_edit(&review, &p.ops, &p.extras) {
                    Ok(offered) => {
                        let offer = &offered.0;
                        let shown = model.edit_context(&review, |ctx| {
                            let plans = alone(ctx, offer);
                            let tasks: Vec<TaskId> =
                                plans.flat_map(|p| p.preview).map(|r| r.task_id).collect();
                            with_words(model, &tasks, |words| suggestions(ctx, offer, words))
                        });
                        Ok((reply, offered, shown))
                    }
                    Err(problems) => Err((reply, problems)),
                }
            });
        if may_retry && let Err((_, problems)) = &outcome {
            let check = chat.requests.last().is_some_and(|a| a.check);
            let may_widen = matches!(chat.scope, Scope::Day(_)) && !check;
            chat.messages.push(Message::user(retry_request(problems, may_widen)));
            self.ask_ai(false, cx);
            return;
        }
        if !was_previewing {
            self.diff_view = None;
        }
        chat.show(answer, outcome, review);
        if chat.previews() {
            self.turn_to_chat(cx);
        }
        cx.notify();
    }

    fn apply_proposal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = &mut self.chat else { return };
        let Some(plan) = chat.plan.clone().filter(|p| !p.is_empty()) else { return };
        if chat.busy {
            return;
        }
        // Something may have been changed while the AI was working.
        if !self.chat_day_loaded(cx) || !self.times_saved(cx) || !self.settle_editor(cx) {
            return;
        }
        // What "this" meant, before the edit replaces it.
        let held = self.selected_session(cx);
        let Some(chat) = &self.chat else { return };
        let scope = chat.scope;
        // Where the selection stays if nothing takes the entry's place.
        let day = match scope {
            Scope::Day(day) => day,
            Scope::Week(_) => {
                held.as_ref().map_or(chat.shown, |s| day_start(self.shown_span(s).start))
            }
        };
        let selected = held.map(|s| s.id);
        let asked: Vec<&str> = chat.requests.iter().map(|a| a.text.as_str()).collect();
        let request = asked.join(" / ");
        let (changes, ticked, left_out) = match &chat.extras {
            Some(e) => (e.changes, e.labels(true), e.labels(false)),
            None => (true, Vec::new(), Vec::new()),
        };
        let summary = summary(chat.reply.as_deref(), &request, changes, &ticked);
        let result =
            self.model.update(cx, |m, cx| m.apply_time_edit(&request, &summary, &plan, cx));
        match result {
            Ok(()) => {
                self.drafts = Drafts::default(); // ⌘Z is for this edit now
                let before = self.selected;
                self.select_after_edit(selected, &plan, day, cx);
                self.show_selected(before, cx);
                // The next request starts with the day that is on screen now.
                let next = self.current_day(cx);
                if let Some(chat) = &mut self.chat {
                    chat.start_over(next);
                    chat.notes.push(Note::Applied {
                        asked: request,
                        reply: summary.clone(),
                        left_out,
                    });
                }
                // In the table an emptied day is off screen, and what is
                // highlighted would be another's. A week is, once it is empty.
                let emptied = match scope {
                    Scope::Day(day) => self.first_on(day, cx).is_none(),
                    Scope::Week(_) => self.sessions(cx).iter().all(|s| s.status.gone()),
                };
                if !self.in_timeline() && emptied {
                    self.close_chat(cx);
                }
                self.notice = Some(undoable(&summary));
                self.focus.focus(window, cx);
            }
            Err(e) => {
                if let Some(chat) = &mut self.chat {
                    // The preview is outdated: ↵ asks for another.
                    if outdated_preview(&e) {
                        chat.refused(cx);
                    }
                    chat.error = Some(refusal(e));
                }
            }
        }
        cx.notify();
    }

    /// ⌘1–⌘3, or a click: ticks or unticks an extra and previews the result.
    pub(super) fn toggle_extra(
        &mut self,
        &ToggleExtra(i): &ToggleExtra,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Typing goes on, however it was ticked.
        let Some(chat) = &self.chat else { return };
        chat.input.focus_handle(cx).focus(window, cx);
        // What was ticked is already on its way to the AI.
        if chat.busy || chat.extras.as_ref().is_none_or(|e| i >= e.ticked.len()) {
            return;
        }
        // The entries are there to work on until one is ticked: that waits for
        // what was begun with them.
        if self.merge.is_some() || self.conflict.is_some() {
            self.preview_settled(cx);
            return;
        }
        if !self.times_saved(cx) || !self.settle_editor(cx) {
            return;
        }
        let day = self.current_day(cx);
        let Some(chat) = &mut self.chat else { return };
        if chat.drop_outdated(|id| self.model.read(cx).entry_now(id), day) {
            self.notice = None;
            cx.notify();
            return;
        }
        let before = chat.plan.clone().unwrap_or_default();
        let Some(extras) = &mut chat.extras else { return };
        extras.scroll.scroll_to_item(i);
        let review = Rc::clone(&extras.review);
        match self.model.read(cx).edit_context(&review, |ctx| extras.toggle(ctx, i)) {
            Ok(plan) => {
                chat.plan = Some(plan);
                if before.is_empty() {
                    chat.open_preview();
                }
                chat.show_ticked(&before);
                chat.error = None;
                self.notice = None;
                // Also back to that day once nothing is ticked.
                self.turn_to_chat(cx);
            }
            Err(why) => self.notice = Some(why),
        }
        cx.notify();
    }

    /// Turns the timeline to the day of a day's chat, for its preview to be
    /// under the title of the day it is about.
    fn turn_to_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(Scope::Day(day)) = self.chat.as_ref().map(|c| c.scope)
            && self.in_timeline()
            && self.timeline.day != day
        {
            self.turn_to(day, cx);
        }
    }

    /// Why an extra couldn't be ticked says nothing once its offer goes.
    fn drop_clash_notice(&mut self) {
        let extras = self.chat.as_ref().and_then(|c| c.extras.as_ref());
        let said = |e: &Extras| self.notice.is_some() && e.clashes.contains(&self.notice);
        if extras.is_some_and(said) {
            self.notice = None;
        }
    }

    /// The extras offered with the proposal, each to tick.
    fn render_extras(
        &self,
        extras: &Extras,
        busy: bool,
        weak: &WeakEntity<Self>,
        window: &Window,
        cx: &App,
    ) -> Div {
        let theme = &self.theme;
        // Leaves the input and some of the day in view in the smallest window.
        let height = (f32::from(window.viewport_size().height) * 0.3).clamp(56., 220.);
        let rows = extras.shown.iter().enumerate().map(|(i, label)| {
            let on = extras.ticked[i];
            let why = extras.clashes[i].as_ref();
            let off = busy || why.is_some();
            let key = crate::keymap::glyphs(&format!("cmd-{}", i + 1));
            let mut spoken = format!("{}, {key}", label.replace('→', "to"));
            if let Some(why) = why {
                spoken.push_str(&format!(", unavailable: {why}"));
            }
            let toggle = {
                let weak = weak.clone();
                move |window: &mut Window, cx: &mut App| {
                    let tick = |this: &mut Self, cx: &mut Context<Self>| {
                        this.toggle_extra(&ToggleExtra(i), window, cx)
                    };
                    weak.update(cx, tick).ok();
                }
            };
            div()
                .id(("extra", i))
                .role(Role::CheckBox)
                .aria_label(spoken)
                .aria_toggled(if on { Toggled::True } else { Toggled::False })
                .on_a11y_action(accesskit::Action::Click, {
                    let toggle = toggle.clone();
                    move |_, window, cx| toggle(window, cx)
                })
                // Room for the scroll bar.
                .pr(px(12.))
                .py(px(2.))
                .flex_none()
                .flex()
                .items_start()
                .gap_2()
                .rounded(px(4.))
                .when(!off, |d| d.cursor_pointer().hover(|s| s.bg(theme.row_hover)))
                .on_click(move |_, window, cx| toggle(window, cx))
                .child(
                    div()
                        .id("drawn")
                        .unspoken()
                        .flex_none()
                        .h(px(LABEL_LINE))
                        .flex()
                        .items_center()
                        .child(
                            Checkbox::new("box").small().tab_stop(false).checked(on).disabled(off),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .line_height(px(LABEL_LINE))
                                .when(off, |d| d.text_color(theme.faint))
                                .child(label.clone()),
                        )
                        .when_some(why.cloned(), |d, why| {
                            d.child(div().text_size(px(11.)).text_color(theme.muted).child(why))
                        }),
                )
                .child(div().flex_none().text_size(px(11.)).text_color(theme.muted).child(key))
        });
        let list = div()
            .id("extras")
            .max_h(px(height))
            .overflow_y_scroll()
            .track_scroll(&extras.scroll)
            .flex()
            .flex_col()
            .children(rows);
        div().relative().child(list).child(crate::scroll::bar(&extras.scroll, window, cx))
    }

    /// esc: cancels a pending request, else discards the proposal, else
    /// closes the chat bar.
    pub(super) fn chat_escape(
        &mut self,
        _: &ChatEscape,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_clash_notice();
        if self.notice.as_deref() == Some(CHECK_IN_WEEK) {
            self.notice = None;
        }
        let day = self.current_day(cx);
        let Some(chat) = &mut self.chat else { return };
        if chat.busy {
            chat.busy = false;
            chat.epoch = 0;
            chat.take_back_turn(cx);
        } else if !chat.messages.is_empty() || chat.error.is_some() {
            chat.start_over(day);
        } else {
            self.close_chat(cx);
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    /// Whether the bar has its Manage usage button: for a ChatGPT plan.
    fn offers_usage(chat: &Chat, model: &AppModel) -> bool {
        chat.usage_limit || model.ai().is_some_and(|ai| ai.uses_chatgpt_plan())
    }

    pub(super) fn manage_usage(&mut self, _: &ManageUsage, _: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        if !self.chat.as_ref().is_some_and(|c| Self::offers_usage(c, model)) {
            // No button, so the key is not the chat's.
            cx.propagate();
            return;
        }
        let _ = crate::ai::open_url(quarter_ai::MANAGE_USAGE_URL);
    }

    pub(super) fn render_chat_bar(
        &self,
        chat: &Chat,
        weak: &WeakEntity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let theme = &self.theme;
        let model = self.model.read(cx);
        let plan_usage = model.ai().is_some_and(|ai| ai.uses_chatgpt_plan());
        let source = model.settings.provider.label();
        let mut folds = false;
        let (status, color): (String, Hsla) = if chat.busy && chat.widening {
            (WIDENING.into(), theme.muted)
        } else if chat.refreshing && chat.busy {
            (format!("Getting the latest tasks from {source}…"), theme.muted)
        } else if chat.busy {
            ("Thinking…".into(), theme.muted)
        } else if let Some((said, error)) = chat.said() {
            match error {
                true => (crate::keymap::resolve(&said, cx), theme.danger),
                false => {
                    folds = is_long(&said);
                    (said, theme.text)
                }
            }
        } else {
            let what = if self.week_chat() { "week" } else { "day" };
            let said = format!(
                "Breaks, moves, splits, merges, descriptions: changes to this {what}'s entries"
            );
            (said, theme.faint)
        };
        let focused = chat.input.focus_handle(cx).is_focused(window);
        let input = chat.input.focus_handle(cx);
        let button = |key: &str, name, action| key_button(key, name, action, &input, theme);
        let hints = if chat.plan.is_some() && !chat.busy {
            let next = chat.step(cx).map(|step| match step {
                ChatStep::Send => button("↵", "Send", Box::new(ChatSend) as Box<dyn Action>),
                ChatStep::Apply => {
                    let apply = crate::keymap::label("review.chat_apply", cx);
                    button(&apply, "Apply", Box::new(ChatApply))
                }
            });
            next.into_iter().chain([button("esc", "Discard", Box::new(ChatEscape))]).collect()
        } else if chat.busy {
            vec![button("esc", "Cancel", Box::new(ChatEscape))]
        } else {
            let check = chat.offers_check().then(|| {
                let key = crate::keymap::label("review.check_day", cx);
                button(&key, CHECK_NAME, Box::new(CheckDay))
            });
            check
                .into_iter()
                .chain([
                    button("↵", "Send", Box::new(ChatSend)),
                    button("esc", "Close", Box::new(ChatEscape)),
                ])
                .collect()
        };
        let manage = Self::offers_usage(chat, model).then(|| {
            let key = crate::keymap::label("review.manage_usage", cx);
            button(&key, "Manage usage", Box::new(ManageUsage))
        });
        let using = if chat.usage_limit {
            String::new()
        } else if plan_usage {
            "Using ChatGPT plan".to_string()
        } else {
            model.ai().map(|a| a.label()).unwrap_or_default().to_string()
        };
        let mut editing = editing(chat.scope);
        if chat.outdated {
            editing.push_str(&format!(" · couldn't reach {source}, using saved tasks"));
        }
        div()
            // Its buttons are named like a conflict's: the id keeps them apart
            // for assistive technology.
            .id("chat-bar")
            .key_context(CHAT_CONTEXT)
            .flex_none()
            .px(px(PAD_X))
            .py_2()
            .flex()
            .flex_col()
            .gap_1()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .text_size(px(13.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .gap_3()
                    .text_size(px(11.))
                    .text_color(theme.muted)
                    .items_center()
                    .child(div().id("editing").says(editing.clone()).min_w_0().child(editing))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(using)
                            .children(manage),
                    ),
            )
            .child(match folds {
                false => chat_status(status, chat.busy).text_color(color).into_any_element(),
                true => {
                    let key = crate::keymap::label("review.chat_more", cx);
                    let name = if chat.whole_reply { "Less" } else { "More" };
                    let room = f32::from(window.viewport_size().height) * 0.4;
                    let whole = chat.whole_reply.then_some((&chat.reply_scroll, room));
                    let bar = whole.map(|(scroll, _)| crate::scroll::bar(scroll, window, cx));
                    let reply = long_reply(status, whole).text_color(color);
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(div().relative().flex_1().min_w_0().child(reply).children(bar))
                        .child(
                            button(&key, name, Box::new(ToggleReply) as Box<dyn Action>)
                                .flex_none(),
                        )
                        .into_any_element()
                }
            })
            .children(
                chat.extras.as_ref().map(|e| self.render_extras(e, chat.busy, weak, window, cx)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(px(28.))
                            .px_2()
                            .flex()
                            .items_center()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(if focused { theme.accent } else { theme.border })
                            .bg(theme.bg)
                            .child(chat.input.clone()),
                    )
                    .child(div().flex_none().flex().gap(px(HINT_GAP)).children(hints)),
            )
            .into_any_element()
    }
}

/// The chat bar's status line, whose text pulses while a request runs.
///
/// A frame of the pulse draws the whole window: it can't be had for less, as
/// GPUI renders every view around the one that changed. Hence the frame cap.
fn chat_status(status: String, busy: bool) -> Stateful<Div> {
    // The pulse is inside what is announced, so that stays the same element
    // and is read out once.
    let line = div().id("reply").announces(status.clone());
    if !busy {
        return line.child(status);
    }
    let pulse = Animation::new(PULSE).repeat().with_max_fps(PULSE_FPS).with_easing(pulse_opacity);
    line.child(
        div().child(status).with_animation("pulse", pulse, |text, opacity| text.opacity(opacity)),
    )
}

/// A reply cut to two lines, or `whole`: scrolling where it is taller than
/// there is room for. Read out in full either way.
fn long_reply(reply: String, whole: Option<(&ScrollHandle, f32)>) -> Stateful<Div> {
    let line = div().id("reply").announces(reply.clone());
    match whole {
        Some((scroll, room)) => line.child(
            div()
                .id("whole-reply")
                .max_h(px(room))
                .overflow_y_scroll()
                .track_scroll(scroll)
                // Room for the scroll bar.
                .pr(px(12.))
                .child(reply),
        ),
        None => line
            .child(div().overflow_hidden().text_ellipsis().line_clamp(2).child(one_line(&reply))),
    }
}

/// 1 to 0.5 and back, easing in and out of each half.
fn pulse_opacity(progress: f32) -> f32 {
    1. - 0.5 * gpui::ease_in_out(1. - (2. * progress - 1.).abs())
}

#[cfg(test)]
mod chat_tests {
    use super::*;

    fn turn(messages: &mut Vec<Message>, requests: &mut Vec<Asked>, text: &str) {
        requests.push(Asked {
            start: messages.len(),
            text: text.into(),
            wanted: vec![],
            check: false,
            widened_from: None,
        });
        messages.push(Message::user(text));
        messages.push(Message::assistant("{}"));
    }

    #[test]
    fn an_answer_typed_beside_a_proposal_is_sent_before_applying() {
        assert_eq!(chat_step("yes", true), Some(ChatStep::Send));
        assert_eq!(chat_step("lunch at 12", false), Some(ChatStep::Send));
        assert_eq!(chat_step("  ", true), Some(ChatStep::Apply));
        assert_eq!(chat_step("  ", false), None);
    }

    fn entry(id: i64, hour: i64) -> timeedit::Entry {
        timeedit::Entry {
            id,
            task_id: TaskId(1),
            started_at: hour * quarter_core::HOUR,
            ended_at: (hour + 1) * quarter_core::HOUR,
            billable_ms: quarter_core::HOUR,
            edited: false,
            placed: false,
            note: String::new(),
            billable: true,
            locked: false,
            remote: false,
        }
    }

    /// Runs `f` with a day of two entries.
    fn with_day<R>(f: impl FnOnce(&EditContext<'_>, Reviewed) -> R) -> R {
        let entries = vec![entry(1, 9), entry(2, 11)];
        let resolve = |r: &timeedit::TaskRef| match r {
            timeedit::TaskRef::Id(id) => Some(*id),
            timeedit::TaskRef::Query(_) => None,
        };
        let ctx = EditContext {
            entries: &entries,
            day_start: 0,
            days: 1,
            neighbours: &[],
            running: None,
            twelve_hour: false,
            merge: quarter_core::MergeRule {
                rounding: Default::default(),
                align_ms: 0,
                utc_offset_ms: &|_| 0,
            },
            resolve: &resolve,
        };
        f(
            &ctx,
            Reviewed {
                scope: Scope::Day(0),
                entries: entries.clone(),
                running: None,
                neighbours: vec![],
            },
        )
    }

    fn extra(label: &str, op: timeedit::Op<OnClock>) -> timeedit::Extra<OnClock> {
        timeedit::Extra { label: label.into(), ops: vec![op] }
    }

    fn note_of(entry: i64, note: &str) -> timeedit::Op<OnClock> {
        timeedit::Op::SetNote { entry, note: note.into() }
    }

    #[test]
    fn ticking_plans_again_and_says_what_clashes() {
        with_day(|ctx, day| {
            let offered = vec![
                extra("Note", note_of(1, "a")),
                extra("Other note", note_of(1, "b")),
                extra("Second", note_of(2, "c")),
            ];
            let offer = Offer::new(ctx, vec![], offered).unwrap();
            let mut extras = Extras::new(offer, day, false, vec![1, 2, 3], numbered(3));
            assert_eq!(extras.toggle(ctx, 0).unwrap().created.len(), 1);
            // Named as it is on screen.
            assert!(extras.clashes[1].as_deref().unwrap().contains("“shown 1”"));
            assert_eq!(extras.clashes[0], None);
            let why = extras.clashes[1].clone().unwrap();
            assert_eq!(extras.toggle(ctx, 1), Err(why));
            assert_eq!(extras.toggle(ctx, 2).unwrap().created.len(), 2);
            assert_eq!(extras.labels(true), ["Note", "Second"]);
            assert_eq!(extras.labels(false), ["Other note"]);
            extras.toggle(ctx, 0).unwrap();
            assert!(extras.toggle(ctx, 2).unwrap().is_empty());
            assert_eq!(extras.clashes, [None, None, None]);
        });
    }

    #[gpui::test]
    fn extras_alone_have_nothing_to_apply_until_ticked(cx: &mut gpui::TestAppContext) {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        let input = cx.new(|cx| TextInput::new("", input_colors(&theme), cx));
        with_day(|ctx, day| {
            let offer = Offer::new(ctx, vec![], vec![extra("Note", note_of(1, "a"))]).unwrap();
            let mut chat = Chat::new(input.clone(), 0);
            chat.plan = Some(offer.plan(ctx, &[]).unwrap());
            chat.extras = Some(Extras::new(offer, day, false, vec![1], numbered(1)));
            // The entries are still there to work on, but it waits for an answer.
            assert!(!chat.holds_the_day() && chat.merge_waits().is_none() && !chat.offers_check());
            cx.update(|cx| {
                assert_eq!(chat.step(cx), None);
                chat.plan = Some(chat.extras.as_mut().unwrap().toggle(ctx, 0).unwrap());
                assert_eq!(chat.merge_waits(), Some(PREVIEW_FIRST));
                assert_eq!(chat.step(cx), Some(ChatStep::Apply));
                input.update(cx, |i, cx| i.set_text("and lunch", cx));
                assert_eq!(chat.step(cx), Some(ChatStep::Send));
            });
            chat.start_over(0);
            assert!(chat.extras.is_none() && !chat.holds_the_day());
        });
    }

    #[test]
    fn an_applied_edit_names_the_ticked_extras() {
        let ticked = ["Fix a typo".to_string(), "Round\nlunch".to_string()];
        assert_eq!(summary(Some("Added a note."), "add it", true, &[]), "Added a note.");
        assert_eq!(summary(None, "add it", true, &[]), "add it");
        assert_eq!(
            summary(Some("Added a note."), "add it", true, &ticked),
            "Added a note. Also: Fix a typo; Round lunch"
        );
        assert_eq!(
            summary(Some("Added a note"), "add it", true, &ticked[..1]),
            "Added a note. Also: Fix a typo"
        );
        assert_eq!(summary(Some("All fine."), "check", false, &ticked), "Fix a typo; Round lunch");
    }

    #[test]
    fn the_ai_is_told_what_was_ticked() {
        let a = vec![(1, "A".to_string()), (2, "B".to_string())];
        let note = ticked_note(&a, &[(3, "C".to_string())]);
        assert!(
            note.contains("Ticked, so make them part of \"operations\": #1 “A”, #2 “B”."),
            "{note}"
        );
        assert!(note.contains("Not ticked: #3 “C”."), "{note}");
        let none = ticked_note(&[], &a);
        assert!(!none.contains("part of") && none.contains("Ticked: none."), "{none}");
        assert!(ticked_note(&a, &[]).ends_with("#1 “A”, #2 “B”.)"));
    }

    #[test]
    fn a_note_about_ticks_is_not_put_back_in_the_input() {
        let (mut messages, mut requests) = (Vec::new(), Vec::new());
        requests.push(Asked {
            start: 0,
            text: "and lunch".into(),
            wanted: vec![],
            check: false,
            widened_from: None,
        });
        messages
            .push(Message::user(format!("and lunch\n\n{}", ticked_note(&[(1, "A".into())], &[]))));
        let text = take_back(&mut messages, &mut requests, "");
        assert_eq!(text.unwrap().0, "and lunch");
        assert!(messages.is_empty());
    }

    /// A chat whose first request was answered with an extra, which is ticked.
    fn ticked_chat(input: Entity<TextInput>, ctx: &EditContext<'_>, day: Reviewed) -> Chat {
        let mut chat = Chat::new(input, 0);
        chat.push_request("check".into());
        chat.messages.push(Message::assistant("{}"));
        let offer = Offer::new(ctx, vec![], vec![extra("Reword last", note_of(1, "a"))]).unwrap();
        chat.extras = Some(Extras::new(offer, day, false, vec![1], numbered(1)));
        chat.plan = Some(chat.extras.as_mut().unwrap().toggle(ctx, 0).unwrap());
        chat
    }

    fn asked_last(chat: &Chat) -> String {
        chat.messages.last().unwrap().text.clone()
    }

    #[gpui::test]
    fn a_tick_survives_a_turn_that_is_taken_back(cx: &mut gpui::TestAppContext) {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        let input = cx.new(|cx| TextInput::new("", input_colors(&theme), cx));
        with_day(|ctx, day| {
            let mut chat = ticked_chat(input.clone(), ctx, day);
            chat.push_request("and a call".into());
            // Answered, the tick now part of the proposal, then taken back.
            chat.messages.push(Message::assistant("{}"));
            chat.extras = None;
            cx.update(|cx| chat.take_back_turn(cx));
            cx.read(|cx| assert_eq!(input.read(cx).text(), "and a call"));
            chat.push_request("and a call".into());
            let told = asked_last(&chat);
            assert!(told.starts_with("and a call\n\n") && told.contains("“Reword last”"), "{told}");
            assert!(!told.contains("last proposal"), "{told}");
            // Once more, so it isn't lost on the second try either.
            cx.update(|cx| chat.take_back_turn(cx));
            chat.push_request("and a call".into());
            assert!(asked_last(&chat).contains("“Reword last”"));
            chat.start_over(0);
            chat.push_request("new".into());
            assert_eq!(asked_last(&chat), "new");
        });
    }

    #[gpui::test]
    fn a_refused_apply_asks_for_the_ticks_again(cx: &mut gpui::TestAppContext) {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        let input = cx.new(|cx| TextInput::new("", input_colors(&theme), cx));
        with_day(|ctx, day| {
            // Extras only: the offering turn itself is taken back.
            let mut chat = ticked_chat(input.clone(), ctx, day);
            cx.update(|cx| chat.refused(cx));
            assert!(chat.messages.is_empty() && chat.plan.is_none() && chat.extras.is_none());
            cx.read(|cx| assert_eq!(input.read(cx).text(), "check", "no retyping"));
            chat.push_request("check".into());
            let told = asked_last(&chat);
            assert!(told.contains("make them part of \"operations\": “Reword last”"), "{told}");
            assert!(!told.contains("last proposal"), "{told}");
        });
    }

    #[gpui::test]
    fn a_check_leaves_what_is_typed_in_the_input(cx: &mut gpui::TestAppContext) {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        let input = cx.new(|cx| TextInput::new("", input_colors(&theme), cx));
        let mut chat = Chat::new(input.clone(), 0);
        for typed in ["half a thought", ""] {
            cx.update(|cx| input.update(cx, |i, cx| i.set_text(typed, cx)));
            chat.push_check();
            assert_eq!(asked_last(&chat), check_request());
            assert_eq!(chat.requests.last().unwrap().text, "Check my day", "for the log");
            // Sent back for its operations, then the AI failed or esc.
            chat.messages.push(Message::assistant("{}"));
            chat.messages.push(Message::user(CHECK_REFUSED));
            cx.update(|cx| chat.take_back_turn(cx));
            cx.read(|cx| assert_eq!(input.read(cx).text(), typed));
            assert!(chat.messages.is_empty() && chat.requests.is_empty());
        }
    }

    #[gpui::test]
    fn a_check_offers_held_ticks_again_and_they_are_kept(cx: &mut gpui::TestAppContext) {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        let input = cx.new(|cx| TextInput::new("", input_colors(&theme), cx));
        with_day(|ctx, day| {
            let mut chat = ticked_chat(input.clone(), ctx, day);
            cx.update(|cx| chat.refused(cx));
            chat.push_check();
            let told = asked_last(&chat);
            assert!(told.starts_with(&check_request()), "{told}");
            assert!(told.contains("offer each again as an extra"), "{told}");
            assert!(told.contains("“Reword last”") && !told.contains("part of"), "{told}");
            cx.update(|cx| chat.take_back_turn(cx));
            assert_eq!(chat.wanted, ["Reword last"]);
        });
    }

    #[gpui::test]
    fn held_ticks_are_said_while_no_extras_show_them(cx: &mut gpui::TestAppContext) {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        let input = cx.new(|cx| TextInput::new("", input_colors(&theme), cx));
        with_day(|ctx, day| {
            let mut chat = ticked_chat(input.clone(), ctx, day);
            assert_eq!(chat.said(), None);
            cx.update(|cx| chat.refused(cx));
            chat.error = Some("Changed; ask again".into());
            assert_eq!(chat.said(), Some((format!("Changed; ask again. {TICKS_KEPT}"), true)));
            // Sent again, then cancelled.
            chat.push_request("check".into());
            chat.error = None;
            cx.update(|cx| chat.take_back_turn(cx));
            assert_eq!(chat.said(), Some((TICKS_KEPT.to_string(), false)));
            chat.push_request("check".into());
            cx.update(|cx| chat.take_back_turn(cx));
            chat.error = Some("It failed.".into());
            assert_eq!(chat.said(), Some((format!("It failed. {TICKS_KEPT}"), true)));
        });
    }

    fn set_note(entry: i64, note: &str) -> Value {
        json!({ "op": "set_note", "entry": entry, "note": note })
    }

    fn offered(label: &str, op: Value) -> Value {
        json!({ "label": label, "operations": [op] })
    }

    fn plan_in(ctx: &EditContext<'_>, ops: &Value) -> Result<Plan, Vec<String>> {
        let proposal = json!({ "operations": ops });
        let ops = timeedit::parse_proposal(&proposal).map_err(|e| vec![e])?.ops;
        timeedit::plan(ctx, &ops)
    }

    /// The answer of a check to go on with, its main operations sent twice.
    fn folded(chat: &mut Chat, ctx: &EditContext<'_>, value: Value) -> Answer {
        chat.take_answer(value, false, |ops| plan_in(ctx, ops)).unwrap()
    }

    #[gpui::test]
    fn a_checks_operations_are_refused_once_then_offered(cx: &mut gpui::TestAppContext) {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        let input = cx.new(|cx| TextInput::new("", input_colors(&theme), cx));
        with_day(|ctx, _| {
            let mut chat = Chat::new(input.clone(), 0);
            chat.push_check();
            let value = json!({ "reply": "Done.", "operations": [set_note(1, "a")] });
            assert!(chat.take_answer(value.clone(), true, |ops| plan_in(ctx, ops)).is_none());
            assert_eq!(asked_last(&chat), CHECK_REFUSED);
            let answer = folded(&mut chat, ctx, value.clone());
            let label = format!("{CHECK_ONLY} (1 replaced, 1 new)");
            assert_eq!(answer.folded, Folded::Offered(label.clone()));
            assert_eq!(answer.value["operations"], json!([]));
            assert_eq!(answer.value["extras"], json!([offered(&label, set_note(1, "a"))]));
            assert_eq!(asked_last(&chat), answer.value.to_string(), "what the AI is told");
            // The turn after is an ordinary one.
            chat.push_request("do it".into());
            let answer = chat.take_answer(value, true, |ops| plan_in(ctx, ops)).unwrap();
            assert_eq!(answer.folded, Folded::No);
            assert!(answer.value["operations"][0].is_object());
        });
    }

    #[gpui::test]
    fn a_checks_dated_operation_is_offered_only_for_its_own_day(cx: &mut gpui::TestAppContext) {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        let input = cx.new(|cx| TextInput::new("", input_colors(&theme), cx));
        with_day(|ctx, _| {
            let mut chat = Chat::new(input.clone(), 0);
            chat.push_check();
            // The day under review in these tests, then the next one.
            for (date, offered) in [("1970-01-01", true), ("1970-01-02", false)] {
                let mut op = set_note(1, "a");
                op["date"] = json!(date);
                let answer = folded(&mut chat, ctx, json!({ "operations": [op] }));
                match answer.folded {
                    Folded::Offered(_) => assert!(offered, "{date}"),
                    Folded::Impossible(why) => {
                        assert!(!offered && why[0].contains("not the day"), "{why:?}");
                    }
                    Folded::No => panic!("{date}: nothing folded"),
                }
            }
        });
    }

    #[gpui::test]
    fn only_extras_that_hold_up_take_a_number_key(cx: &mut gpui::TestAppContext) {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        let input = cx.new(|cx| TextInput::new("", input_colors(&theme), cx));
        with_day(|ctx, _| {
            let mut chat = Chat::new(input.clone(), 0);
            chat.push_check();
            let mut extras = vec![
                offered("malformed", json!({ "op": "dance" })),
                offered("unknown entry", set_note(9, "x")),
            ];
            extras.extend((0..9).map(|i| offered(&i.to_string(), set_note(2, &i.to_string()))));
            let value = json!({ "operations": [set_note(1, "a")], "extras": extras });
            let answer = folded(&mut chat, ctx, value);
            let kept = answer.value["extras"].as_array().unwrap();
            assert_eq!(kept.len(), timeedit::MAX_EXTRAS);
            assert_eq!((&kept[0]["label"], &kept[1]["label"]), (&json!("0"), &json!("1")));
            assert!(kept[2]["label"].as_str().unwrap().starts_with(CHECK_OTHERS));
            // Only the two that are wrong couldn't be used.
            assert_eq!((answer.sent, answer.surplus), (11, 7));
        });
    }

    #[gpui::test]
    fn operations_that_cant_be_made_are_not_offered(cx: &mut gpui::TestAppContext) {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        let input = cx.new(|cx| TextInput::new("", input_colors(&theme), cx));
        with_day(|ctx, _| {
            let mut chat = Chat::new(input.clone(), 0);
            chat.push_check();
            for op in [set_note(9, "x"), json!({ "op": "dance" })] {
                let extras = [offered("Note", set_note(2, "c"))];
                let value = json!({ "operations": [op], "extras": extras });
                let answer = folded(&mut chat, ctx, value);
                assert!(matches!(&answer.folded, Folded::Impossible(why) if !why.is_empty()));
                assert_eq!(answer.value["operations"], json!([]));
                assert_eq!(answer.value["extras"], json!(extras), "the rest stays");
            }
        });
    }

    #[gpui::test]
    fn an_answer_becomes_what_the_chat_shows(cx: &mut gpui::TestAppContext) {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        let input = cx.new(|cx| TextInput::new("", input_colors(&theme), cx));
        with_day(|ctx, day| {
            let day = || Reviewed { entries: day.entries.clone(), neighbours: vec![], ..day };
            let offered = |extras| {
                let offer = Offer::new(ctx, vec![], extras).unwrap();
                let plan = offer.plan(ctx, &[]).unwrap();
                let numbers = (1..=offer.extras().len()).collect();
                let shown = numbered(offer.extras().len());
                Ok((Some("Done.".to_string()), (offer, plan, numbers), shown))
            };
            let answer = |folded, operations| Answer {
                value: Value::Null,
                folded,
                sent: 0,
                surplus: 0,
                operations,
            };
            let mut chat = Chat::new(input.clone(), 0);
            chat.push_check();

            let extras = vec![extra("Note", note_of(1, "a"))];
            chat.show(answer(Folded::No, Value::Null), offered(extras), day());
            // A check says how much there is, not what the AI makes of it.
            let said = "1 thing to check · 2 entries have no description";
            assert_eq!(chat.reply.as_deref(), Some(said));
            assert!(chat.extras.is_some() && chat.plan.is_some() && chat.problems.is_empty());
            assert_eq!(chat.messages.len(), 1, "nothing to tell the AI");

            // What came was of no use: that isn't "nothing stands out".
            let unusable = Answer { sent: 2, ..answer(Folded::No, Value::Null) };
            chat.whole_reply = true;
            chat.show(unusable, offered(vec![]), day());
            assert_eq!(chat.said().unwrap().0, "2 suggestions couldn't be used");
            assert!(!chat.whole_reply, "a new answer is folded again");

            // A check's operations that can't be made: the AI is told what and why.
            let ops = json!([set_note(9, "x")]);
            let why = vec!["1. unknown entry 9".to_string()];
            chat.show(answer(Folded::Impossible(why.clone()), ops), offered(vec![]), day());
            assert_eq!(chat.reply.as_deref(), Some(CHECK_IMPOSSIBLE));
            assert_eq!(chat.problems, why);
            assert!(chat.plan.is_none() && chat.extras.is_none());
            let told = asked_last(&chat);
            assert!(told.contains("- 1. unknown entry 9"), "{told}");
            assert!(told.contains("\"entry\":9"), "{told}");
            // Part of its turn: kept when a later one is taken back.
            chat.push_request("try that again".into());
            cx.update(|cx| chat.take_back_turn(cx));
            assert_eq!(asked_last(&chat), told);

            let refused = Err((Some("No.".into()), why.clone()));
            chat.show(answer(Folded::No, Value::Null), refused, day());
            assert_eq!((chat.reply.as_deref(), &chat.problems), (Some("No."), &why));
            assert!(chat.plan.is_none() && chat.extras.is_none());
            assert_eq!(asked_last(&chat), told, "shown to the person only");
        });
    }

    #[test]
    fn what_was_sent_is_compared_with_what_is_offered() {
        let kept = [extra("a", note_of(1, "a")), extra("Changes", note_of(2, "b"))];
        let remarks = |unusable| (Remarks { unusable }, Vec::new());
        assert_eq!(judge(Folded::No, 2, 0, &kept), remarks(0));
        assert_eq!(judge(Folded::No, 5, 0, &kept), remarks(3));
        assert_eq!(judge(Folded::Offered("Changes".into()), 1, 0, &kept), remarks(0));
        assert_eq!(judge(Folded::Offered("Changes".into()), 3, 0, &kept), remarks(2));
        let dropped = judge(Folded::Offered("gone".into()), 3, 0, &kept);
        assert_eq!(dropped.0, Remarks { unusable: 1 });
        assert_eq!(dropped.1, [NO_EFFECT]);
        let why = vec!["unknown entry 9".to_string()];
        assert_eq!(judge::<Millis>(Folded::Impossible(why.clone()), 0, 0, &[]).1, why);
    }

    #[test]
    fn surplus_suggestions_are_not_called_unusable() {
        let kept = ["a", "b", "c"].map(|l| extra(l, note_of(1, l)));
        assert_eq!(judge(Folded::No, 6, 1, &kept).0.unusable, 2);
    }

    #[test]
    fn the_app_says_what_the_reply_cant() {
        let said = |unusable, reply| Remarks { unusable }.around(reply);
        assert_eq!(said(0, Some("Done")).unwrap(), "Done");
        assert_eq!(said(0, None), None);
        assert_eq!(said(1, None).unwrap(), "1 suggestion couldn't be used");
        assert_eq!(
            said(2, Some("I shortened it")).unwrap(),
            "I shortened it. 2 suggestions couldn't be used"
        );
    }

    #[test]
    fn extras_are_named_by_number_and_label() {
        let same = |on| (if on { 1 } else { 3 }, "Fix note".to_string());
        let note = ticked_note(&[same(true)], &[same(false)]);
        assert!(note.contains("#1 “Fix note”.") && note.contains("Not ticked: #3 “Fix note”."));
    }

    #[test]
    fn only_the_chat_says_to_ask_again() {
        use crate::review_ai::CHANGED_MEANWHILE;
        assert!(CHANGED_MEANWHILE.ends_with("so nothing was changed"));
        assert!(outdated_preview(CHANGED_MEANWHILE));
        assert_eq!(
            refusal(CHANGED_MEANWHILE.into()),
            format!("{CHANGED_MEANWHILE}; ask again for a fresh preview")
        );
        assert_eq!(refusal("could not save".into()), "could not save");
    }

    #[test]
    fn merging_waits_for_a_request_or_a_preview() {
        assert!(!holds_the_day(false, false, false));
        assert!(holds_the_day(true, false, false));
        assert!(holds_the_day(false, true, false));
        assert!(holds_the_day(false, false, true));
    }

    const WEEK: (Millis, Millis) = (10, 17);
    const TUE: (Millis, Millis) = (12, 13);

    #[test]
    fn a_chat_follows_the_day_the_person_goes_to() {
        for held in [Held::Nothing, Held::Said, Held::Typed] {
            assert_eq!(follow(TUE, WEEK, Some(12), true, held), Follow::Stay);
            assert_eq!(follow(TUE, WEEK, Some(14), true, held), Follow::Restart);
            assert_eq!(follow(TUE, (3, 10), Some(5), true, held), Follow::Restart);
            assert_eq!(follow(TUE, WEEK, None, true, held), Follow::Stay);
        }
    }

    #[test]
    fn typed_text_goes_to_an_empty_day_or_week() {
        // The next day of the timeline, then another week.
        for here in [(13, 14), (3, 10)] {
            assert_eq!(follow(TUE, here, None, true, Held::Typed), Follow::Restart);
            assert_eq!(follow(TUE, here, None, true, Held::Said), Follow::Close);
            assert_eq!(follow(TUE, here, None, true, Held::Nothing), Follow::Close);
        }
    }

    #[test]
    fn after_undo_or_a_conflict_a_chat_stays_only_while_its_day_is_loaded() {
        // Said or typed something: stays beside another day of the week.
        for held in [Held::Said, Held::Typed] {
            assert_eq!(follow(TUE, WEEK, Some(14), false, held), Follow::Stay);
        }
        // Nothing to lose: goes along.
        assert_eq!(follow(TUE, WEEK, Some(14), false, Held::Nothing), Follow::Restart);
        // Its week is no longer loaded: starts again on the entry's day.
        for held in [Held::Nothing, Held::Said, Held::Typed] {
            assert_eq!(follow(TUE, (3, 10), Some(5), false, held), Follow::Restart);
            assert_eq!(follow((17, 18), WEEK, Some(10), false, held), Follow::Restart);
        }
        // Nothing selected there.
        assert_eq!(follow(TUE, (3, 10), None, false, Held::Typed), Follow::Restart);
        assert_eq!(follow(TUE, (3, 10), None, false, Held::Nothing), Follow::Close);
    }

    #[test]
    fn a_week_chat_stays_while_the_selection_is_in_its_week() {
        for held in [Held::Nothing, Held::Said, Held::Typed] {
            for chosen in [true, false] {
                assert_eq!(follow(WEEK, WEEK, Some(14), chosen, held), Follow::Stay);
                assert_eq!(follow(WEEK, WEEK, None, chosen, held), Follow::Stay);
                // Another week: starts afresh there.
                assert_eq!(follow(WEEK, (3, 10), Some(5), chosen, held), Follow::Restart);
            }
        }
        // To an empty week: only typed text goes along.
        assert_eq!(follow(WEEK, (3, 10), None, true, Held::Typed), Follow::Restart);
        assert_eq!(follow(WEEK, (3, 10), None, true, Held::Said), Follow::Close);
    }

    /// A chat on its first day, with a request sent.
    fn asked_on_a_day(input: &Entity<TextInput>, text: &str) -> Chat {
        let mut chat = Chat::new(input.clone(), DAY_ASKED);
        chat.push_request(text.into());
        chat
    }

    const DAY_ASKED: Millis = 3 * 24 * quarter_core::HOUR;
    const WEEK_ASKED: Millis = 24 * quarter_core::HOUR;

    fn needs_week() -> Value {
        json!({ "reply": "", "needs_week": true, "operations": [], "extras": [] })
    }

    fn new_input(cx: &mut gpui::TestAppContext) -> Entity<TextInput> {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        cx.new(|cx| TextInput::new("", input_colors(&theme), cx))
    }

    #[gpui::test]
    fn a_day_request_widens_once(cx: &mut gpui::TestAppContext) {
        let mut chat = asked_on_a_day(&new_input(cx), "move it to Thursday");
        let answered = json!({ "reply": "ok", "needs_week": false, "operations": [] });
        assert!(!chat.widen(&answered, WEEK_ASKED));
        assert_eq!(chat.scope, Scope::Day(DAY_ASKED));
        // Sent back first for something else: that was about the day.
        chat.messages.push(Message::assistant("{}"));
        chat.messages.push(Message::user(retry_request(&["1. no".into()], true)));
        assert!(chat.widen(&needs_week(), WEEK_ASKED));
        assert!(chat.widening);
        assert_eq!(chat.scope, Scope::Week(WEEK_ASKED));
        assert!(!chat.widen(&needs_week(), WEEK_ASKED));
        assert_eq!(chat.messages, [Message::user("move it to Thursday")]);
    }

    #[gpui::test]
    fn a_check_never_widens(cx: &mut gpui::TestAppContext) {
        let mut chat = Chat::new(new_input(cx), DAY_ASKED);
        chat.push_check();
        assert!(!chat.widen(&needs_week(), WEEK_ASKED));
        assert_eq!(chat.scope, Scope::Day(DAY_ASKED));
    }

    #[gpui::test]
    fn a_widened_turn_taken_back_returns_to_its_day(cx: &mut gpui::TestAppContext) {
        let input = new_input(cx);
        let mut chat = asked_on_a_day(&input, "move it to Thursday");
        assert!(chat.widen(&needs_week(), WEEK_ASKED));
        cx.update(|cx| chat.take_back_turn(cx));
        assert_eq!((chat.scope, chat.shown), (Scope::Day(DAY_ASKED), DAY_ASKED));
        assert!(!chat.widening && chat.messages.is_empty());
        cx.read(|cx| assert_eq!(input.read(cx).text(), "move it to Thursday"));
    }

    #[gpui::test]
    fn a_follow_up_taken_back_stays_in_the_week(cx: &mut gpui::TestAppContext) {
        let input = new_input(cx);
        let mut chat = asked_on_a_day(&input, "move it to Thursday");
        assert!(chat.widen(&needs_week(), WEEK_ASKED));
        chat.messages.push(Message::assistant("{}"));
        chat.push_request("no, Friday".into());
        cx.update(|cx| chat.take_back_turn(cx));
        assert_eq!(chat.scope, Scope::Week(WEEK_ASKED));
        cx.read(|cx| assert_eq!(input.read(cx).text(), "no, Friday"));
    }

    #[gpui::test]
    fn starting_over_returns_to_the_day(cx: &mut gpui::TestAppContext) {
        let input = new_input(cx);
        let mut chat = asked_on_a_day(&input, "move it to Thursday");
        assert!(chat.widen(&needs_week(), WEEK_ASKED));
        chat.notes.push(Note::Undone("Split".into()));
        cx.update(|cx| input.update(cx, |i, cx| i.set_text("half a thought", cx)));
        chat.start_over(WEEK_ASKED);
        assert_eq!((chat.scope, chat.shown), (Scope::Day(WEEK_ASKED), WEEK_ASKED));
        assert!(!chat.widening && chat.messages.is_empty() && chat.requests.is_empty());
        assert_eq!(chat.notes, [Note::Undone("Split".into())]);
        cx.read(|cx| assert_eq!(input.read(cx).text(), "half a thought"));
    }

    /// What `n` suggestions are shown as, where that doesn't matter.
    fn numbered(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("shown {i}")).collect()
    }

    #[test]
    fn a_check_says_how_much_there_is() {
        for (suggestions, undescribed, said) in [
            (2, 4, "2 things to check · 4 entries have no description"),
            (1, 1, "1 thing to check · 1 entry has no description"),
            (0, 0, "Nothing stands out"),
            (0, 3, "Nothing stands out · 3 entries have no description"),
            (2, 0, "2 things to check"),
        ] {
            assert_eq!(check_line(suggestions, undescribed), said);
        }
    }

    #[test]
    fn a_suggestion_shows_its_change() {
        let hour = |h: i64| h * quarter_core::HOUR;
        let words = diff::Words {
            task: &|id| format!("Task {}", id.0),
            times: &|from, to| format!("{}–{}", from / hour(1), to / hour(1)),
            billable: &|r| format::human(r.billable_ms.unwrap_or(r.ended_at - r.started_at)),
        };
        let shown = |ops: Vec<timeedit::Op<Millis>>, extras: Vec<Vec<timeedit::Op<Millis>>>| {
            with_day(|ctx, _| {
                let extras = extras
                    .into_iter()
                    .map(|ops| timeedit::Extra { label: "Its\nlabel".into(), ops })
                    .collect();
                suggestions(ctx, &Offer::new(ctx, ops, extras).unwrap(), &words)
            })
        };
        use timeedit::Op::{Remove, SetNote, SetTimes};
        let times = |from, to| SetTimes { entry: 1, start: hour(from), end: hour(to) };
        let note = |entry, note: &str| SetNote { entry, note: note.into() };
        let one = |op| vec![vec![op]];
        let task = timeedit::Op::SetTask { entry: 1, task: timeedit::TaskRef::Id(TaskId(2)) };
        assert_eq!(shown(vec![], one(task)), ["9–10: Task 1 → Task 2"], "named once");
        assert_eq!(shown(vec![], one(times(7, 8))), ["Task 1: 9–10 → 7–8"]);
        assert_eq!(shown(vec![], one(note(2, "Call"))), ["11–12 Task 1: none → Call"]);
        assert_eq!(shown(vec![], one(Remove { entry: 2 })), ["11–12 Task 1: remove, 1h 00m"]);
        let several = vec![vec![Remove { entry: 1 }, Remove { entry: 2 }]];
        assert_eq!(shown(vec![], several), ["Its label"]);
        // Beside a requested change: only what it adds to that.
        let beside = shown(vec![times(7, 8), note(2, "a")], one(note(1, "Call")));
        assert_eq!(beside, ["7–8 Task 1: none → Call"]);
    }

    #[gpui::test]
    fn a_weeks_answer_offers_no_extras(cx: &mut gpui::TestAppContext) {
        let mut chat = asked_on_a_day(&new_input(cx), "move it to Thursday");
        assert!(chat.widen(&needs_week(), WEEK_ASKED));
        with_day(|ctx, _| {
            let extras = [offered("Note", set_note(2, "c"))];
            let value = json!({ "operations": [set_note(1, "a")], "extras": extras });
            let answer = chat.take_answer(value, true, |ops| plan_in(ctx, ops)).unwrap();
            assert_eq!(answer.value["extras"], json!([]));
            assert_eq!(answer.sent, 0, "nothing is said of them");
            assert_eq!(answer.value["operations"], json!([set_note(1, "a")]));
        });
    }

    #[gpui::test]
    fn a_tick_on_entries_changed_since_is_refused(cx: &mut gpui::TestAppContext) {
        let input = new_input(cx);
        with_day(|ctx, day| {
            let offer = Offer::new(ctx, vec![], vec![extra("Note", note_of(1, "a"))]).unwrap();
            let mut chat = Chat::new(input.clone(), 0);
            chat.push_check();
            chat.plan = Some(offer.plan(ctx, &[]).unwrap());
            chat.extras = Some(Extras::new(offer, day, false, vec![1], numbered(1)));
            let now = |id| ctx.entries.iter().find(|e| e.id == id).cloned();
            assert!(!chat.drop_outdated(now, 0));
            assert!(chat.extras.is_some());
            // Edited by hand, also one no suggestion is about.
            let edited = |id| now(id).map(|e| timeedit::Entry { note: "mine".into(), ..e });
            assert!(chat.drop_outdated(|id| if id == 2 { edited(id) } else { now(id) }, 0));
            assert!(chat.plan.is_none() && chat.extras.is_none());
            assert_eq!(chat.said(), Some((CHANGED_SINCE.to_string(), true)));
        });
    }

    #[gpui::test]
    fn suggestions_go_with_their_week(cx: &mut gpui::TestAppContext) {
        let input = new_input(cx);
        with_day(|ctx, day| {
            let offer = Offer::new(ctx, vec![], vec![extra("Note", note_of(1, "a"))]).unwrap();
            let mut chat = Chat::new(input.clone(), 12);
            assert!(!chat.stays(WEEK), "nothing on offer: it follows the selection");
            chat.plan = Some(offer.plan(ctx, &[]).unwrap());
            chat.extras = Some(Extras::new(offer, day, false, vec![1], numbered(1)));
            assert!(chat.stays(WEEK));
            assert!(!chat.stays((17, 24)));
            // Ticked: a preview hides the entries, so nothing can be selected.
            chat.plan = Some(chat.extras.as_mut().unwrap().toggle(ctx, 0).unwrap());
            assert!(chat.stays((17, 24)));
        });
    }

    #[gpui::test]
    fn a_typed_request_is_about_the_day_on_screen(cx: &mut gpui::TestAppContext) {
        let input = new_input(cx);
        with_day(|ctx, day| {
            let offer = Offer::new(ctx, vec![], vec![extra("Note", note_of(1, "a"))]).unwrap();
            let mut chat = Chat::new(input.clone(), 12);
            chat.plan = Some(offer.plan(ctx, &[]).unwrap());
            chat.extras = Some(Extras::new(offer, day, false, vec![1], numbered(1)));
            // Suggestions about one day, and the person went on to the next.
            assert!(chat.is_elsewhere(13));
            assert!(!chat.is_elsewhere(12));
            // While a request is out they hold it no longer than without them.
            chat.busy = true;
            assert!(!chat.stays(WEEK));
            chat.busy = false;
            // A preview is on screen instead of that day: this is about it.
            chat.plan = Some(chat.extras.as_mut().unwrap().toggle(ctx, 0).unwrap());
            assert!(!chat.is_elsewhere(13));
        });
        let mut week = Chat::new(input, 12);
        week.scope = Scope::Week(10);
        assert!(!week.is_elsewhere(13));
    }

    #[test]
    fn only_a_long_reply_is_folded() {
        assert!(!is_long("Moved lunch to 12:30."));
        assert!(!is_long(&"x".repeat(120)));
        assert!(is_long(&"x".repeat(121)));
        assert!(is_long("one\ntwo\nthree"));
    }

    #[test]
    fn a_weeks_bar_says_that_all_of_it_is_sent() {
        let monday = crate::review_ai::week_start(crate::review_ai::midnight(20_815), true);
        let said = editing(Scope::Week(monday));
        assert_eq!(said, "AI · 28 Dec – 3 Jan, all entries sent");
        assert!(editing(Scope::Day(monday)).starts_with("AI · editing Mon 28 Dec"));
    }

    #[gpui::test]
    fn a_late_answer_is_not_taken_by_a_chat_opened_again(cx: &mut gpui::TestAppContext) {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        let input = cx.new(|cx| TextInput::new("", input_colors(&theme), cx));
        let mut last = 0;
        let asked = Chat::new(input.clone(), 0).expect_answer(&mut last);
        // Closed, and opened on another day.
        let mut chat = Chat::new(input, 1);
        assert_ne!(chat.epoch, asked);
        assert_ne!(chat.expect_answer(&mut last), asked);
    }

    #[test]
    fn a_day_outside_the_loaded_week_is_neither_asked_about_nor_changed() {
        let day = |n: i64| Scope::Day(crate::review_ai::midnight(20_000 + n));
        let start = |n: i64| crate::review_ai::midnight(20_000 + n);
        let week = (start(0), start(7));
        assert_eq!(not_loaded(day(0), week), None);
        assert_eq!(not_loaded(day(6), week), None);
        assert!(not_loaded(day(-1), week).is_some());
        assert!(not_loaded(day(7), week).is_some());
    }

    #[gpui::test]
    fn an_exchange_ends_and_its_notes_stay(cx: &mut gpui::TestAppContext) {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        let input = cx.new(|cx| TextInput::new("", input_colors(&theme), cx));
        let mut chat = Chat::new(input, 0);
        chat.messages.push(Message::user("lunch at 12"));
        chat.requests.push(Asked {
            start: 0,
            text: "lunch at 12".into(),
            wanted: vec![],
            check: false,
            widened_from: None,
        });
        chat.reply = Some("Which day?".into());
        chat.problems.push("overlap".into());
        chat.error = Some("failed".into());
        chat.usage_limit = true;
        chat.outdated = true;
        chat.epoch = 3;
        chat.notes.push(Note::Undone("Split".into()));
        // What Apply and a discard do.
        chat.start_over(0);
        assert!(chat.messages.is_empty() && chat.requests.is_empty() && chat.problems.is_empty());
        assert!(chat.reply.is_none() && chat.plan.is_none() && chat.error.is_none());
        assert!(!chat.usage_limit && !chat.outdated);
        assert_eq!(chat.epoch, 3, "a late answer is still told apart");
        assert_eq!(chat.notes, [Note::Undone("Split".into())]);
    }

    #[test]
    fn a_turn_is_taken_back_whole() {
        let (mut messages, mut requests) = (Vec::new(), Vec::new());
        turn(&mut messages, &mut requests, "lunch at 12");
        let before = (messages.clone(), requests.clone());
        turn(&mut messages, &mut requests, "15 minutes off");
        let text = take_back(&mut messages, &mut requests, "  ");
        assert_eq!(text.unwrap().0, "15 minutes off");
        assert_eq!((messages, requests), before);
    }

    #[test]
    fn a_retry_asks_for_the_whole_answer_again() {
        let said = retry_request(&["1. no".into()], false);
        assert!(said.contains("complete answer again, extras included"), "{said}");
        assert!(!said.contains("needs_week"), "{said}");
    }

    #[test]
    fn a_retry_about_a_day_points_to_the_week() {
        let said = retry_request(&["1. no".into()], true);
        assert!(said.contains("set \"needs_week\" to true"), "{said}");
    }

    #[test]
    fn a_retried_turn_is_taken_back_whole() {
        let (mut messages, mut requests) = (Vec::new(), Vec::new());
        turn(&mut messages, &mut requests, "15 minutes off");
        messages.push(Message::user("The app rejected that proposal: …"));
        messages.push(Message::assistant("{}"));
        let text = take_back(&mut messages, &mut requests, "and add a note");
        assert_eq!(text.unwrap().0, "15 minutes off; and add a note", "both are kept");
        assert!(messages.is_empty() && requests.is_empty());
        assert_eq!(take_back(&mut messages, &mut requests, "x"), None);
    }
}

#[cfg(test)]
mod pulse_tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};

    /// Stands in for Review Time, also the root of its window.
    struct Host {
        busy: bool,
        renders: usize,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            let status = if self.busy { "Thinking…" } else { "Done" };
            div().child(chat_status(status.into(), self.busy))
        }
    }

    fn open(cx: &mut TestAppContext) -> (Entity<Host>, &mut VisualTestContext) {
        let (host, cx) = cx.add_window_view(|_, _| Host { busy: false, renders: 0 });
        cx.run_until_parked();
        (host, cx)
    }

    fn set_busy(host: &Entity<Host>, busy: bool, cx: &mut VisualTestContext) {
        host.update(cx, |host, cx| {
            host.busy = busy;
            cx.notify();
        });
        cx.run_until_parked();
    }

    /// How often the window is rendered in one second.
    fn renders_in_a_second(host: &Entity<Host>, cx: &mut VisualTestContext) -> usize {
        let before = host.read_with(cx, |host, _| host.renders);
        for _ in 0..100 {
            cx.executor().advance_clock(Duration::from_millis(10));
            cx.run_until_parked();
            // Nothing may ask for every frame of the display.
            assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
        }
        host.read_with(cx, |host, _| host.renders) - before
    }

    #[test]
    fn the_pulse_goes_to_half_and_back() {
        for (progress, opacity) in [(0., 1.), (0.25, 0.75), (0.5, 0.5), (0.75, 0.75), (1., 1.)] {
            assert_eq!(pulse_opacity(progress), opacity);
        }
    }

    #[gpui::test]
    fn frames_are_drawn_only_while_busy_and_not_many(cx: &mut TestAppContext) {
        let (host, cx) = open(cx);
        assert_eq!(renders_in_a_second(&host, cx), 0);
        set_busy(&host, true, cx);
        let renders = renders_in_a_second(&host, cx);
        assert!((15..=PULSE_FPS as usize).contains(&renders), "{renders} renders");
        set_busy(&host, false, cx);
        assert_eq!(renders_in_a_second(&host, cx), 0);
    }

    #[gpui::test]
    fn reduced_motion_keeps_the_text_still(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (host, cx) = open(cx);
        set_busy(&host, true, cx);
        assert_eq!(renders_in_a_second(&host, cx), 0);
    }

    /// The announced element, by its id in the tree.
    fn announced(cx: &mut VisualTestContext) -> (String, serde_json::Value) {
        let json = cx.update(|window, _| window.debug_a11y_tree_json()).unwrap();
        let tree: serde_json::Value = serde_json::from_str(&json).unwrap();
        let nodes = tree["nodes"].as_object().unwrap();
        let mut labels = nodes.iter().filter(|(_, node)| node["aria"]["role"] == "Label");
        let (id, node) = labels.next().expect("the status is announced");
        assert!(labels.next().is_none(), "{tree:#}");
        (id.clone(), node["aria"].clone())
    }

    /// VoiceOver reads out an element that appears or whose value changes: a
    /// pulse must do neither, and the answer must land in the same element.
    #[gpui::test]
    fn the_pulse_is_not_announced(cx: &mut TestAppContext) {
        let (host, cx) = open(cx);
        cx.simulate_accessibility_activation();
        set_busy(&host, true, cx);
        let thinking = announced(cx);
        assert_eq!(thinking.1["value"], "Thinking…");
        renders_in_a_second(&host, cx);
        assert_eq!(announced(cx), thinking);
        set_busy(&host, false, cx);
        let done = announced(cx);
        assert_eq!((done.0, &done.1["value"]), (thinking.0, &"Done".into()));
    }
}
