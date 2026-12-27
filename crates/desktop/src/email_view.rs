//! "New Task from Email": drop an `.eml` file (or ⌘O), review and edit the
//! task it suggests, create it.
//!
//! * The project is suggested from where earlier emails from the same sender
//!   (or domain) went; type to search any project, ↑/↓ and ↵ to pick.
//! * ←/→ on "List" steps through the task lists (providers that have them);
//!   ↵ or a click opens them.
//! * ↑/↓ and space (or a click) on "Files" include or leave out each file. Inline
//!   screenshots are included; tiny inline images (logos, signatures) aren't.
//! * Due takes `fri`, `tomorrow`, `+3d`, `12/15`, `15 Dec`, `2026-12-15`,
//!   and ↓ or its button opens a calendar;
//!   Estimate takes `90m`, `1h30`, `1.5h`, `1:30`. Both are optional.
//! * ⌘E (or opening an email, if Settings says so) drafts an actionable name and description with AI (optional), and a
//!   due date and estimate when those are turned on in Settings and empty.
//! * ⌘↵ creates the task · ⌘⇧↵ creates it and starts the timer · esc closes.
//!
//! Nothing is sent anywhere until ⌘↵ (or ⌘E, which sends the email's text
//! to the configured AI).

use std::path::PathBuf;

use gpui::{
    AnyElement, App, Context, Entity, ExternalPaths, FocusHandle, Focusable, FontWeight,
    PathPromptOptions, Role, Subscription, Window, actions, div, prelude::*, px,
};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use quarter_ai::{Message, Request, Schema};
use quarter_core::{Attachment, FuzzyIndex, MINUTE, NewTask, ProjectId, TaskList, format};
use quarter_platform::utc_offset_secs;
use serde_json::{Value, json};

use crate::a11y::Spoken as _;
use crate::date_popup::{DatePopup, Picked};
use crate::email::{self, Email};
use crate::model::AppModel;
use crate::reveal::Reveal;
use crate::sync::off_thread;
use crate::task_view::{input_colors, kbd};
use crate::text_input::{InputChanged, TextInput};
use crate::theme::{Ellipsize, Theme};

actions!(
    email_view,
    [
        Close,
        Create,
        CreateAndStart,
        OpenFile,
        Draft,
        NextField,
        PrevField,
        Up,
        Down,
        Pick,
        Toggle,
        ListNext,
        ListPrev,
        PickDate
    ]
);

pub(crate) const CONTEXT: &str = "EmailView";
pub(crate) const PROJECT_CONTEXT: &str = "EmailProject";
pub(crate) const LIST_CONTEXT: &str = "EmailList";
pub(crate) const DUE_CONTEXT: &str = "EmailDue";
pub(crate) const FILES_CONTEXT: &str = "EmailFiles";
const MATCHES: usize = 6;
/// Projects described to the AI when drafting.
const AI_PROJECTS: usize = 150;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Project,
    List,
    Name,
    Description,
    Due,
    Estimate,
    Files,
}

struct Loaded {
    email: Email,
    /// Per file: included?
    include: Vec<bool>,
    file_cursor: usize,
    /// Name and description as prefilled from the email, to tell the user's
    /// edits apart when drafting with AI.
    prefill: (String, String),
}

pub struct EmailView {
    model: Entity<AppModel>,
    loaded: Option<Loaded>,
    project_query: Entity<TextInput>,
    name: Entity<TextInput>,
    description: Entity<TextInput>,
    due: Entity<TextInput>,
    due_calendar: Entity<DatePopup>,
    estimate: Entity<TextInput>,
    list_focus: FocusHandle,
    files_focus: FocusHandle,
    empty_focus: FocusHandle,
    reveal: Reveal,
    project: Option<ProjectId>,
    /// Learned projects for this sender, best first.
    suggested: Vec<(ProjectId, Option<String>)>,
    /// Project search results.
    matches: Vec<ProjectId>,
    highlighted: usize,
    lists: Vec<TaskList>,
    list: Option<usize>,
    /// Task list the learned route prefers, applied once lists arrive.
    preferred_list: Option<String>,
    /// Bumped per task-list request; stale answers are dropped.
    lists_epoch: u64,
    busy: Option<&'static str>,
    message: Option<(String, bool)>,
    theme: Theme,
    _subscriptions: Vec<Subscription>,
}

impl EmailView {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::kit::ensure_init(cx);
        crate::kit::sync_theme(window.appearance(), cx);
        let theme = Theme::for_appearance(window.appearance());
        let colors = input_colors(&theme);
        let project_query = cx
            .new(|cx| TextInput::new("Search projects…", colors, cx).search().labelled("Project"));
        let name = cx.new(|cx| TextInput::new("Task name", colors, cx));
        let description = cx.new(|cx| TextInput::new("Description", colors, cx).multiline());
        let due = cx.new(|cx| TextInput::new("e.g. fri, +3d", colors, cx).labelled("Due date"));
        let estimate =
            cx.new(|cx| TextInput::new("e.g. 90m, 1h30", colors, cx).labelled("Estimate"));
        let due_calendar = {
            let model = model.clone();
            cx.new(|cx| DatePopup::day(model, window, cx))
        };
        let empty_focus = cx.focus_handle();
        empty_focus.focus(window, cx);
        let release_model = model.clone();
        let subscriptions = vec![
            // Footer hints follow rebinds made in Settings.
            cx.observe(&model, |_, _, cx| cx.notify()),
            cx.subscribe(&project_query, |this, _, _: &InputChanged, cx| this.search(cx)),
            // Their previews (weekday, duration) live in this view.
            cx.subscribe(&due, |this, due, _: &InputChanged, cx| {
                // The calendar opens on the typed date.
                let day = format::parse_date(due.read(cx).text(), today());
                this.due_calendar.update(cx, |c, _| c.set_day(day));
                cx.notify();
            }),
            cx.subscribe(&due_calendar, |this, _, &Picked(day), cx| {
                this.due.update(cx, |i, cx| i.replace_all(&format::iso_date(day), cx));
            }),
            cx.on_blur(&project_query.focus_handle(cx), window, |this, _, cx| {
                this.project_query.update(cx, |i, cx| i.reclaim_focus(cx));
            }),
            cx.subscribe(&estimate, |_, _, _: &InputChanged, cx| cx.notify()),
            cx.observe_window_appearance(window, |this, window, cx| {
                this.theme = Theme::for_appearance(window.appearance());
                crate::kit::sync_theme(window.appearance(), cx);
                let colors = input_colors(&this.theme);
                let inputs = [&this.project_query, &this.name, &this.description, &this.due];
                for input in inputs.into_iter().chain([&this.estimate]) {
                    input.update(cx, |i, cx| {
                        i.colors = colors;
                        cx.notify();
                    });
                }
                cx.notify();
            }),
            cx.on_release(move |_, cx| {
                release_model.update(cx, |m, cx| m.email_window_closed(cx));
            }),
        ];
        Self {
            model,
            loaded: None,
            project_query,
            name,
            description,
            due,
            due_calendar,
            estimate,
            list_focus: cx.focus_handle(),
            files_focus: cx.focus_handle(),
            empty_focus,
            reveal: Reveal::default(),
            project: None,
            suggested: Vec::new(),
            matches: Vec::new(),
            highlighted: 0,
            lists: Vec::new(),
            list: None,
            preferred_list: None,
            lists_epoch: 0,
            busy: None,
            message: None,
            theme,
            _subscriptions: subscriptions,
        }
    }

    /// Reads and shows an email file.
    pub fn load_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let parsed = std::fs::read(&path).map_err(|e| e.to_string()).and_then(|b| email::parse(&b));
        let mail = match parsed {
            Ok(m) => m,
            Err(e) => {
                self.message = Some((e, true));
                cx.notify();
                return;
            }
        };
        let date = mail.date.map_or(String::new(), |d| {
            let off = utc_offset_secs(d);
            format!("{} {}", format::local_date(d, off), self.model.read(cx).settings.time(d))
        });
        let name = mail.task_name();
        let description = mail.plain_description(&date);
        self.name.update(cx, |i, cx| i.set_text(&name, cx));
        self.description.update(cx, |i, cx| i.set_text(&description, cx));
        self.project_query.update(cx, |i, cx| i.set_text("", cx));
        self.due.update(cx, |i, cx| i.set_text("", cx));
        self.estimate.update(cx, |i, cx| i.set_text("", cx));
        self.suggested = self.model.read(cx).email_routes(&mail.route_keys());
        let include = mail.files.iter().map(|f| f.suggested).collect();
        let prefill = (name, description);
        self.loaded = Some(Loaded { email: mail, include, file_cursor: 0, prefill });
        self.project = None;
        self.lists.clear();
        self.list = None;
        self.message = None;
        match self.suggested.first().cloned() {
            Some((project, list)) => {
                self.preferred_list = list;
                self.choose_project(project, cx);
                self.name.focus_handle(cx).focus(window, cx);
            }
            None => {
                self.preferred_list = None;
                self.project_query.focus_handle(cx).focus(window, cx);
            }
        }
        self.search(cx);
        let model = self.model.read(cx);
        if model.settings.email_auto_draft && model.ai().is_some() {
            self.draft(&Draft, window, cx);
        }
        cx.notify();
    }

    fn open_file(&mut self, _: &OpenFile, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open Email".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = paths.await
                && let Some(path) = paths.pop()
            {
                let _ = this.update_in(cx, |this, window, cx| this.load_path(path, window, cx));
            }
        })
        .detach();
    }

    fn close(&mut self, _: &Close, window: &mut Window, _: &mut Context<Self>) {
        window.remove_window();
    }

    // ---- Project ---------------------------------------------------------------

    /// Updates the project matches for the query (suggestions when empty).
    fn search(&mut self, cx: &mut Context<Self>) {
        let query = self.project_query.read(cx).text().trim().to_string();
        let catalog = self.model.read(cx).catalog.clone();
        self.matches = if query.is_empty() {
            self.suggested.iter().map(|(p, _)| *p).take(MATCHES).collect()
        } else {
            let mut index = FuzzyIndex::projects(&catalog.projects);
            let mut hits = Vec::new();
            index.search(&query, &mut hits);
            hits.iter()
                .map(|h| catalog.projects[h.index as usize].id)
                .filter(|&id| !catalog.is_local_project(id))
                .take(MATCHES)
                .collect()
        };
        self.highlighted = 0;
        self.project_query.update(cx, |i, cx| i.reclaim_focus(cx));
        cx.notify();
    }

    fn choose_project(&mut self, project: ProjectId, cx: &mut Context<Self>) {
        if self.project == Some(project) {
            return;
        }
        self.project = Some(project);
        self.lists.clear();
        self.list = None;
        let model = self.model.read(cx);
        let (Some(provider), Some(remote)) = (model.provider(), model.project_remote_id(project))
        else {
            return;
        };
        self.lists_epoch += 1;
        let epoch = self.lists_epoch;
        cx.spawn(async move |this, cx| {
            let lists = off_thread(move || provider.task_lists(&remote)).await;
            let _ = this.update(cx, |this, cx| {
                if this.lists_epoch != epoch {
                    return;
                }
                this.lists = lists.and_then(Result::ok).unwrap_or_default();
                let preferred = this.preferred_list.as_deref();
                this.list = this
                    .lists
                    .iter()
                    .position(|l| Some(l.id.as_str()) == preferred)
                    .or((!this.lists.is_empty()).then_some(0));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn pick(&mut self, _: &Pick, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(&project) = self.matches.get(self.highlighted) {
            self.preferred_list =
                self.suggested.iter().find(|(p, _)| *p == project).and_then(|(_, l)| l.clone());
            self.choose_project(project, cx);
            self.project_query.update(cx, |i, cx| i.set_text("", cx));
            self.list_focus.focus(window, cx);
        }
    }

    fn up(&mut self, _: &Up, window: &mut Window, cx: &mut Context<Self>) {
        self.step(-1, window, cx);
    }

    fn down(&mut self, _: &Down, window: &mut Window, cx: &mut Context<Self>) {
        self.step(1, window, cx);
    }

    fn step(&mut self, delta: isize, window: &Window, cx: &mut Context<Self>) {
        if self.files_focus.is_focused(window) {
            if let Some(l) = &mut self.loaded {
                let n = l.email.files.len() as isize;
                if n > 0 {
                    l.file_cursor = (l.file_cursor as isize + delta).clamp(0, n - 1) as usize;
                }
            }
        } else if !self.matches.is_empty() {
            let n = self.matches.len() as isize;
            self.highlighted = (self.highlighted as isize + delta).clamp(0, n - 1) as usize;
            self.project_query.update(cx, |i, cx| i.lend_focus(cx));
        }
        cx.notify();
    }

    fn toggle(&mut self, _: &Toggle, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(l) = &mut self.loaded
            && let Some(inc) = l.include.get_mut(l.file_cursor)
        {
            *inc = !*inc;
            cx.notify();
        }
    }

    fn list_next(&mut self, _: &ListNext, _: &mut Window, cx: &mut Context<Self>) {
        self.cycle_list(1, cx);
    }

    fn list_prev(&mut self, _: &ListPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.cycle_list(-1, cx);
    }

    fn cycle_list(&mut self, delta: isize, cx: &mut Context<Self>) {
        let n = self.lists.len() as isize;
        if n > 0 {
            let i = self.list.unwrap_or(0) as isize + delta;
            self.list = Some(i.rem_euclid(n) as usize);
            cx.notify();
        }
    }

    fn pick_date(&mut self, _: &PickDate, window: &mut Window, cx: &mut Context<Self>) {
        self.due_calendar.update(cx, |c, cx| c.show(window, cx));
    }

    // ---- Focus -----------------------------------------------------------------

    fn handle(&self, f: Field, cx: &App) -> FocusHandle {
        match f {
            Field::Project => self.project_query.focus_handle(cx),
            Field::List => self.list_focus.clone(),
            Field::Name => self.name.focus_handle(cx),
            Field::Description => self.description.focus_handle(cx),
            Field::Due => self.due.focus_handle(cx),
            Field::Estimate => self.estimate.focus_handle(cx),
            Field::Files => self.files_focus.clone(),
        }
    }

    fn fields(&self) -> Vec<Field> {
        let mut f = vec![Field::Project];
        if !self.lists.is_empty() {
            f.push(Field::List);
        }
        f.extend([Field::Name, Field::Description, Field::Due, Field::Estimate]);
        if self.loaded.as_ref().is_some_and(|l| !l.email.files.is_empty()) {
            f.push(Field::Files);
        }
        f
    }

    fn focused(&self, window: &Window, cx: &App) -> Option<Field> {
        self.fields().into_iter().find(|f| self.handle(*f, cx).is_focused(window))
    }

    fn move_focus(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.loaded.is_none() {
            return;
        }
        let fields = self.fields();
        let i = self
            .focused(window, cx)
            .and_then(|f| fields.iter().position(|x| *x == f))
            .map_or(0, |i| (i as isize + delta).rem_euclid(fields.len() as isize) as usize);
        self.handle(fields[i], cx).focus(window, cx);
        cx.notify();
    }

    fn next_field(&mut self, _: &NextField, window: &mut Window, cx: &mut Context<Self>) {
        self.move_focus(1, window, cx);
    }

    fn prev_field(&mut self, _: &PrevField, window: &mut Window, cx: &mut Context<Self>) {
        self.move_focus(-1, window, cx);
    }

    // ---- AI draft --------------------------------------------------------------

    /// ⌘E: asks the AI for an actionable task name and description, and a
    /// project when none was learned or picked.
    fn draft(&mut self, _: &Draft, _: &mut Window, cx: &mut Context<Self>) {
        let Some(loaded) = &self.loaded else { return };
        let model = self.model.read(cx);
        let Some(ai) = model.ai() else {
            self.message = Some((
                format!("Turn on AI in {} to draft tasks", crate::keymap::settings_token()),
                true,
            ));
            cx.notify();
            return;
        };
        if self.busy.is_some() {
            return;
        }
        let catalog = model.catalog.clone();
        let (infer_due, infer_estimate) =
            (model.settings.email_infer_due, model.settings.email_infer_estimate);
        let prompt = model.settings.email_prompt().to_string();
        let mut projects = String::new();
        let suggested = self.suggested.iter().map(|(p, _)| *p);
        let ordered = suggested.chain(catalog.projects.iter().map(|p| p.id));
        let mut seen = Vec::new();
        for id in ordered {
            if seen.len() >= AI_PROJECTS || seen.contains(&id) || catalog.is_local_project(id) {
                continue;
            }
            seen.push(id);
            if let Some(p) = catalog.project(id) {
                projects.push_str(&format!("- {} \"{}\" [{}]\n", id.0, p.name, p.client));
            }
        }
        let mail = &loaded.email;
        let files: Vec<&str> = loaded.email.files.iter().map(|f| f.name.as_str()).collect();
        let today = today();
        let sent = mail.date.map_or("unknown".into(), |d| {
            let days = format::local_days(d, utc_offset_secs(d));
            format!("{} ({})", format::iso_date(days), format::day_label(days))
        });
        let text = format!(
            "From: {} <{}>\nSent: {sent}\nSubject: {}\nAttachments: {}\n\n{}",
            mail.from_name,
            mail.from_addr,
            mail.subject,
            if files.is_empty() { "none".into() } else { files.join(", ") },
            mail.body
        );
        // The user's own edits steer the draft instead of being overwritten blindly.
        let mut edits = String::new();
        let (name, desc) =
            (self.name.read(cx).text().trim(), self.description.read(cx).text().trim());
        if name != loaded.prefill.0.trim() {
            edits.push_str(&format!("Task name so far: {name}\n"));
        }
        if desc != loaded.prefill.1.trim() {
            edits.push_str(&format!("Description so far:\n{desc}\n"));
        }
        let (due, estimate) =
            (self.due.read(cx).text().trim(), self.estimate.read(cx).text().trim());
        if !due.is_empty() {
            edits.push_str(&format!("Due date (already set): {due}\n"));
        }
        if !estimate.is_empty() {
            edits.push_str(&format!("Estimate (already set): {estimate}\n"));
        }
        if let Some(p) = self.project.and_then(|id| catalog.project(id).map(|p| (id, p))) {
            edits.push_str(&format!(
                "Chosen project: {} \"{}\" [{}]\n",
                p.0.0, p.1.name, p.1.client
            ));
        }
        let text = if edits.is_empty() {
            text
        } else {
            format!(
                "{text}\n\n---\nTHE USER HAS ALREADY EDITED THE TASK. Treat their edits as \
                 authoritative: keep their wording, facts and intent, and only refine, \
                 complete or tidy them (an emptied field means they want it short or \
                 rewritten). If a project is chosen, return its id.\n{edits}"
            )
        };
        let mut extra = String::new();
        let mut required = vec!["name", "description", "project_id"];
        let mut properties = json!({
            "name": { "type": "string" },
            "description": { "type": "string" },
            "project_id": { "type": ["integer", "null"] }
        });
        if infer_due {
            extra.push_str(&format!(
                " \"due_date\": YYYY-MM-DD when the email states or clearly implies a \
                 deadline (resolve relative dates like 'by Friday' or 'end of next week' \
                 against the date it was sent; today is {} ({})), else null.",
                format::iso_date(today),
                format::day_label(today)
            ));
            required.push("due_date");
            properties["due_date"] = json!({ "type": ["string", "null"] });
        }
        if infer_estimate {
            extra.push_str(
                " \"estimate_minutes\": a realistic estimate of the hands-on time the task \
                 needs, in minutes (round to 15; null only if there is nothing to go on).",
            );
            required.push("estimate_minutes");
            properties["estimate_minutes"] = json!({ "type": ["integer", "null"] });
        }
        let request = Request {
            instructions: format!(
                "{prompt}{extra}\n\nPROJECTS (id \"name\" [client]):\n{projects}"
            ),
            messages: vec![Message::user(text)],
            schema: Some(Schema {
                name: "email_task",
                schema: json!({
                    "type": "object", "additionalProperties": false,
                    "required": required,
                    "properties": properties
                }),
            }),
        };
        self.busy = Some("Drafting…");
        self.message = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = crate::ai::run_json(ai, request).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok((v, _)) => this.apply_draft(&v, cx),
                    Err(e) => this.message = Some((e.to_string(), true)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_draft(&mut self, v: &Value, cx: &mut Context<Self>) {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::trim).unwrap_or("");
        if !s("name").is_empty() {
            let name = s("name").to_string();
            self.name.update(cx, |i, cx| i.set_text(&name, cx));
        }
        if !s("description").is_empty() {
            let desc = s("description").to_string();
            self.description.update(cx, |i, cx| i.set_text(&desc, cx));
        }
        // Only into empty fields: what the user typed wins.
        if self.due.read(cx).text().trim().is_empty()
            && let Some(due) = v.get("due_date").and_then(Value::as_str)
            && let Some(days) = format::parse_date(due, today())
        {
            let due = format::iso_date(days);
            self.due.update(cx, |i, cx| i.set_text(&due, cx));
        }
        if self.estimate.read(cx).text().trim().is_empty()
            && let Some(m) = v.get("estimate_minutes").and_then(Value::as_i64).filter(|m| *m > 0)
        {
            let text = format::human(m * MINUTE);
            self.estimate.update(cx, |i, cx| i.set_text(&text, cx));
        }
        let then = crate::keymap::token("email.create", ", then ", "");
        let mut note = format!("Drafted, edit anything{then}");
        if self.project.is_none()
            && let Some(id) = v.get("project_id").and_then(Value::as_u64)
        {
            let id = ProjectId(id as u32);
            if self.model.read(cx).catalog.project(id).is_some() {
                self.choose_project(id, cx);
                note = format!("Drafted with a suggested project. Check it{then}");
            }
        }
        self.message = Some((note, false));
    }

    // ---- Create ----------------------------------------------------------------

    fn create(&mut self, _: &Create, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(false, window, cx);
    }

    fn create_and_start(
        &mut self,
        _: &CreateAndStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit(true, window, cx);
    }

    fn submit(&mut self, start: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.loaded.is_none() {
            return;
        }
        let name = self.name.read(cx).text().trim().to_string();
        let due = parse_optional(self.due.read(cx).text(), |s| format::parse_date(s, today()));
        let estimate = parse_optional(self.estimate.read(cx).text(), format::parse_duration);
        let problem = match (self.project, name.is_empty()) {
            (None, _) => Some(("Pick a project first", Field::Project)),
            (_, true) => Some(("The task needs a name", Field::Name)),
            _ if due.is_err() => {
                Some(("Couldn't read the due date (try fri, +3d, 12/15)", Field::Due))
            }
            _ if estimate.is_err() => {
                Some(("Couldn't read the estimate (try 90m, 1h30)", Field::Estimate))
            }
            _ => None,
        };
        if let Some((msg, field)) = problem {
            self.message = Some((msg.into(), true));
            self.handle(field, cx).focus(window, cx);
            cx.notify();
            return;
        }
        let project = self.project.unwrap();
        let model = self.model.read(cx);
        let (Some(provider), Some(project_remote)) =
            (model.provider(), model.project_remote_id(project))
        else {
            self.message =
                Some((format!("Set up a provider in {}", crate::keymap::settings_token()), true));
            cx.notify();
            return;
        };
        let loaded = self.loaded.as_ref().unwrap();
        let attachments: Vec<Attachment> = loaded
            .email
            .files
            .iter()
            .zip(&loaded.include)
            .filter(|(_, inc)| **inc)
            .map(|(f, _)| Attachment { name: f.name.clone(), bytes: f.bytes.clone() })
            .collect();
        let tasklist = self.list.and_then(|i| self.lists.get(i)).map(|l| l.id.clone());
        let task = NewTask {
            project_id: project_remote,
            tasklist_id: tasklist.clone(),
            name,
            description: self.description.read(cx).text().trim().to_string(),
            attachments,
            due_date: due.ok().flatten().map(format::iso_date),
            estimate_minutes: estimate
                .ok()
                .flatten()
                .map(|ms| (ms / MINUTE).clamp(0, i64::from(u32::MAX)) as u32)
                .filter(|m| *m > 0),
        };
        let keys = loaded.email.route_keys();
        self.busy = Some("Creating…");
        self.message = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = off_thread(move || provider.create_full_task(&task))
                .await
                .unwrap_or_else(|| Err(quarter_core::ProviderError::Network("no thread".into())));
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match result {
                    Ok(remote) => {
                        this.model.update(cx, |m, cx| {
                            m.email_task_created(
                                &remote,
                                project,
                                tasklist.as_deref(),
                                &keys,
                                start,
                                cx,
                            )
                        });
                        window.remove_window();
                    }
                    Err(e) => {
                        this.message = Some((format!("Couldn't create the task: {e}"), true));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    // ---- Rendering -------------------------------------------------------------

    fn label(&self, text: &'static str) -> AnyElement {
        div()
            .w(px(72.))
            .flex_none()
            .pt(px(5.))
            .text_size(px(12.))
            .text_color(self.theme.muted)
            .child(text)
            .into_any_element()
    }

    /// Goes in the field's box, to scroll to it.
    fn marker(&self, field: Field, cx: &App) -> impl IntoElement + use<> {
        self.reveal.marker(&self.handle(field, cx), 0)
    }

    fn boxed(&self, focused: bool) -> gpui::Div {
        let theme = &self.theme;
        div()
            .flex_1()
            .min_w_0()
            .px_2()
            .py_1()
            .rounded(px(6.))
            .border_1()
            .border_color(if focused { theme.accent } else { theme.border })
            .bg(theme.bg)
    }

    fn project_label(&self, id: ProjectId, cx: &App) -> String {
        self.model.read(cx).catalog.project(id).map_or("Unknown project".into(), |p| {
            if p.client.is_empty() { p.name.clone() } else { format!("{} · {}", p.name, p.client) }
        })
    }

    fn render_form(&self, loaded: &Loaded, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let project_focused = self.project_query.focus_handle(cx).is_focused(window);
        let learned = self.project.is_some() && self.suggested.first().map(|s| s.0) == self.project;
        let chosen = match self.project {
            Some(p) => {
                let label = self.project_label(p, cx);
                if learned { format!("{label}  (learned from this sender)") } else { label }
            }
            None => "No project yet, type to search".into(),
        };
        let matches: Vec<String> = if project_focused {
            self.matches.iter().map(|p| self.project_label(*p, cx)).collect()
        } else {
            Vec::new()
        };
        let field = div()
            .key_context(PROJECT_CONTEXT)
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::pick))
            .child(
                self.boxed(project_focused)
                    .child(self.project_query.clone())
                    // Else the highlighted project has it.
                    .when(!self.project_query.read(cx).focus_lent(), |d| {
                        d.child(self.marker(Field::Project, cx))
                    }),
            );
        let chosen = div()
            .id("chosen-project")
            // Picking a project says which.
            .says(chosen.clone())
            .when(self.project.is_some(), |d| d.live())
            .ellipsize()
            .text_size(px(12.))
            .text_color(if self.project.is_some() { theme.text } else { theme.faint })
            .child(chosen);
        let project = div().flex().gap_3().child(self.label("Project")).child(project_picker(
            &self.project_query,
            field,
            chosen,
            matches,
            self.highlighted,
            self.reveal.clone(),
            theme,
            cx,
        ));

        let list = (!self.lists.is_empty()).then(|| {
            let name =
                self.list.and_then(|i| self.lists.get(i)).map_or("–".into(), |l| l.name.clone());
            let names: Vec<_> = self.lists.iter().map(|l| l.name.clone()).collect();
            let (view, current) = (cx.weak_entity(), self.list);
            div().flex().gap_3().child(self.label("List")).child(
                div()
                    .key_context(LIST_CONTEXT)
                    .on_action(cx.listener(Self::list_next))
                    .on_action(cx.listener(Self::list_prev))
                    .child(self.marker(Field::List, cx))
                    .child(
                        Button::new("list")
                            .track_focus(&self.list_focus)
                            .h(px(28.))
                            .role(Role::ComboBox)
                            .accessibility_label("List")
                            .accessibility_value(name.clone())
                            .label(name)
                            .dropdown_caret(true)
                            .on_click(crate::a11y::press)
                            .dropdown_menu(move |menu, _, _| {
                                let menu = menu.min_w(px(160.)).max_h(px(320.)).scrollable(true);
                                names.iter().enumerate().fold(menu, |menu, (i, name)| {
                                    let view = view.clone();
                                    menu.item(
                                        PopupMenuItem::new(name.clone())
                                            .checked(Some(i) == current)
                                            .on_click(move |_, window, cx| {
                                                view.update(cx, |this, cx| {
                                                    this.list = Some(i);
                                                    this.list_focus.focus(window, cx);
                                                    cx.notify();
                                                })
                                                .ok();
                                            }),
                                    )
                                })
                            }),
                    ),
            )
        });

        let name_focused = self.name.focus_handle(cx).is_focused(window);
        let desc_focused = self.description.focus_handle(cx).is_focused(window);
        let files_focused = self.files_focus.is_focused(window);
        let due_text = self.due.read(cx).text().trim().to_string();
        let due_hint = match parse_optional(&due_text, |s| format::parse_date(s, today())) {
            Ok(Some(days)) => (format::day_label(days), false),
            Ok(None) => (String::new(), false),
            Err(()) => ("?".into(), true),
        };
        let est_text = self.estimate.read(cx).text().trim().to_string();
        let est_hint = match parse_optional(&est_text, format::parse_duration) {
            // Echo only when it reads differently from what was typed.
            Ok(Some(ms)) if format::human(ms) != est_text => (format::human(ms), false),
            Ok(_) => (String::new(), false),
            Err(()) => ("?".into(), true),
        };
        let hint = |(text, bad): (String, bool)| {
            div()
                .flex_none()
                .min_w(px(64.))
                .pt(px(5.))
                .text_size(px(12.))
                .text_color(if bad { theme.danger } else { theme.muted })
                .child(text)
        };
        let schedule = div()
            .flex()
            .gap_3()
            .child(self.label("Due"))
            .child(
                self.boxed(self.due.focus_handle(cx).is_focused(window))
                    .key_context(DUE_CONTEXT)
                    .on_action(cx.listener(Self::pick_date))
                    .flex()
                    .items_center()
                    .child(self.due.clone())
                    .child(div().flex_none().child(self.due_calendar.clone()))
                    .child(self.marker(Field::Due, cx)),
            )
            .child(hint(due_hint))
            .child(
                div()
                    .flex_none()
                    .pt(px(5.))
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .child("Estimate"),
            )
            .child(
                self.boxed(self.estimate.focus_handle(cx).is_focused(window))
                    .child(self.estimate.clone())
                    .child(self.marker(Field::Estimate, cx)),
            )
            .child(hint(est_hint));
        let files = (!loaded.email.files.is_empty()).then(|| {
            let rows = loaded.email.files.iter().enumerate().map(|(i, f)| {
                let on = loaded.include[i];
                let row = div()
                    .text_size(px(12.))
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .ellipsize()
                            .when(!on, |d| d.text_color(theme.faint))
                            .child(f.name.clone()),
                    )
                    .child(div().flex_none().text_color(theme.faint).child(format!(
                        "{}{}",
                        if f.inline { "inline · " } else { "" },
                        human_size(f.bytes.len())
                    )));
                Checkbox::new(("file", i))
                    .small()
                    .w_full()
                    .tab_stop(false)
                    .checked(on)
                    .accessibility_label(f.name.clone())
                    .child(row)
                    .on_change(cx.listener(move |this, on: &bool, window, cx| {
                        if let Some(l) = &mut this.loaded {
                            l.file_cursor = i;
                            l.include[i] = *on;
                        }
                        this.files_focus.focus(window, cx);
                        cx.notify();
                    }))
            });
            let current = files_focused.then_some(loaded.file_cursor);
            let boxed = self
                .boxed(files_focused)
                .key_context(FILES_CONTEXT)
                .on_action(cx.listener(Self::up))
                .on_action(cx.listener(Self::down))
                .on_action(cx.listener(Self::toggle));
            div().flex().gap_3().child(self.label("Files")).child(file_list(
                boxed,
                &self.files_focus,
                rows.collect(),
                current,
                self.reveal.clone(),
                theme,
            ))
        });

        let form = div()
            .id("form")
            .flex_1()
            .min_h_0()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_size(px(12.)).text_color(theme.muted).ellipsize().child(format!(
                "From {} · {}",
                loaded.email.sender(),
                loaded.email.subject
            )))
            .child(project)
            .children(list)
            .child(
                div().flex().gap_3().child(self.label("Task")).child(
                    self.boxed(name_focused)
                        .child(self.name.clone())
                        .child(self.marker(Field::Name, cx)),
                ),
            )
            .child(
                div().flex().gap_3().child(self.label("Description")).child(
                    self.boxed(desc_focused)
                        .child(self.description.clone())
                        .child(self.marker(Field::Description, cx)),
                ),
            )
            .child(schedule)
            .children(files);
        self.reveal.area(form, 0, window).into_any_element()
    }
}

/// The project search `field`, the `chosen` project and the `matches` to pick
/// from with the arrow keys while the keyboard stays in `input`.
#[allow(clippy::too_many_arguments)]
fn project_picker(
    input: &Entity<TextInput>,
    field: impl IntoElement,
    chosen: impl IntoElement,
    matches: Vec<String>,
    highlighted: usize,
    reveal: Reveal,
    theme: Theme,
    cx: &App,
) -> impl IntoElement {
    let browsing = input.read(cx).focus_lent();
    let options = matches.into_iter().enumerate().map(|(i, label)| {
        let selected = i == highlighted;
        let spoken = label.clone();
        div()
            .id(i)
            .role(Role::ListBoxOption)
            // While typing, the best match is read out (its value is); the
            // arrow keys take VoiceOver to the option.
            .map(|d| {
                if selected && !browsing {
                    d.aria_value(spoken).live()
                } else {
                    d.aria_label(spoken)
                }
            })
            .when(selected && browsing, |d| {
                d.aria_active_descendant().child(reveal.marker(&input.focus_handle(cx), i + 1))
            })
            .aria_selected(selected)
            .px_2()
            .py(px(2.))
            .rounded(px(4.))
            .ellipsize()
            .text_size(px(12.))
            .when(selected, |d| d.bg(theme.row_selected))
            .child(label)
    });
    let options = (options.len() > 0).then(|| {
        div()
            .id("project-options")
            .role(Role::ListBox)
            .aria_label("Projects")
            .flex()
            .flex_col()
            .gap_1()
            .children(options)
    });
    div()
        .id("project-picker")
        .passes_focus()
        // See `TextInput::lend_focus`.
        .when(browsing, |d| d.track_focus(&input.focus_handle(cx)))
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1()
        .child(field)
        .child(chosen)
        .children(options)
}

/// The files in `boxed`, which has the keyboard; `current` is the one the arrow
/// keys are at while it does.
fn file_list(
    boxed: gpui::Div,
    focus: &FocusHandle,
    files: Vec<Checkbox>,
    current: Option<usize>,
    reveal: Reveal,
    theme: Theme,
) -> impl IntoElement {
    boxed.id("files").passes_focus().track_focus(focus).flex().flex_col().children(
        files.into_iter().enumerate().map(move |(i, file)| {
            let current = current == Some(i);
            div()
                .px_1()
                .py(px(2.))
                .rounded(px(4.))
                .when(current, |d| d.bg(theme.row_selected).child(reveal.marker(focus, i)))
                .child(file.when(current, |f| f.aria_active_descendant()))
        }),
    )
}

/// Today's local day number.
fn today() -> i64 {
    let now = quarter_core::now_ms();
    format::local_days(now, utc_offset_secs(now))
}

/// Empty → `Ok(None)`; otherwise the parsed value, or `Err` if unreadable.
fn parse_optional<T>(text: &str, parse: impl Fn(&str) -> Option<T>) -> Result<Option<T>, ()> {
    let text = text.trim();
    if text.is_empty() { Ok(None) } else { parse(text).map(Some).ok_or(()) }
}

fn human_size(bytes: usize) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / f64::from(1 << 20)),
        b if b >= 1 << 10 => format!("{} KB", b >> 10),
        b => format!("{b} B"),
    }
}

impl Focusable for EmailView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.empty_focus.clone()
    }
}

impl Render for EmailView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let ai_on = self.model.read(cx).ai().is_some();
        let body = match self.loaded.take() {
            Some(loaded) => {
                let form = self.render_form(&loaded, window, cx);
                self.loaded = Some(loaded);
                form
            }
            None => div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .track_focus(&self.empty_focus)
                .child(div().text_size(px(15.)).child("Drop an email here"))
                .child(div().text_color(theme.muted).child(
                    match crate::keymap::label("email.open_file", cx).as_str() {
                        "" => "an .eml file (drag it from Mail)".to_string(),
                        k => {
                            format!("an .eml file (drag it from Mail, or press {k} to choose one)")
                        }
                    },
                ))
                .into_any_element(),
        };
        let (status, color) = match (&self.busy, &self.message) {
            (Some(b), _) => (b.to_string(), theme.muted),
            (None, Some((m, err))) => {
                (crate::keymap::resolve(m, cx), if *err { theme.danger } else { theme.muted })
            }
            (None, None) => (String::new(), theme.muted),
        };
        let key = |id: &str, text: &str| crate::keymap::hint(id, text, cx);
        let hints: Vec<String> = [
            (ai_on && self.loaded.is_some()).then(|| key("email.draft", "Draft with AI")).flatten(),
            key("email.create", "Create"),
            key("email.create_start", "Create & start"),
            key("email.open_file", "Open"),
        ]
        .into_iter()
        .flatten()
        .collect();
        div()
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::close))
            .on_action(cx.listener(Self::create))
            .on_action(cx.listener(Self::create_and_start))
            .on_action(cx.listener(Self::open_file))
            .on_action(cx.listener(Self::draft))
            .on_action(cx.listener(Self::next_field))
            .on_action(cx.listener(Self::prev_field))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                if let Some(p) = paths.paths().first() {
                    this.load_path(p.clone(), window, cx);
                }
            }))
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(theme.row_selected))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg)
            .text_color(theme.text)
            .text_size(px(13.))
            .font(crate::theme::ui_font())
            .child(
                div()
                    .h(px(40.))
                    .flex_none()
                    .pl(px(84.))
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("New Task from Email"),
            )
            .child(body)
            .child(
                div()
                    .h(px(36.))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .border_t_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .text_size(px(12.))
                    .child(
                        div()
                            .id("status")
                            .announces(status.clone())
                            .min_w_0()
                            .ellipsize()
                            .text_color(color)
                            .child(status),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .gap_1()
                            .children(hints.iter().map(|h| kbd(h, &theme))),
                    ),
            )
    }
}

impl AppModel {
    pub fn project_remote_id(&self, project: ProjectId) -> Option<String> {
        self.store.project_remote_id(project).ok().flatten()
    }

    /// Learned projects for an email's route keys, best first.
    pub fn email_routes(&self, keys: &[String]) -> Vec<(ProjectId, Option<String>)> {
        if keys.is_empty() {
            return Vec::new();
        }
        self.store.email_routes(self.provider_key(), keys).unwrap_or_default()
    }

    /// The provider created a task from an email: cache it, remember where
    /// this sender's emails go, and optionally start its timer.
    pub fn email_task_created(
        &mut self,
        remote: &quarter_core::RemoteTask,
        project: ProjectId,
        tasklist: Option<&str>,
        keys: &[String],
        start: bool,
        cx: &mut Context<Self>,
    ) {
        let provider = self.provider_key();
        let id = self.store.add_remote_task(provider, remote).ok().flatten();
        let _ =
            self.store.learn_email_route(provider, keys, project, tasklist, quarter_core::now_ms());
        self.reload_catalog();
        if start && let Some(id) = id {
            self.start(id, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};

    struct Picker {
        input: Entity<TextInput>,
        highlighted: usize,
        reveal: Reveal,
    }

    impl Render for Picker {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            project_picker(
                &self.input,
                self.input.clone(),
                div(),
                vec!["Website · Acme".into(), "App · Acme".into()],
                self.highlighted,
                self.reveal.clone(),
                Theme::for_appearance(gpui::WindowAppearance::Light),
                cx,
            )
        }
    }

    fn tree(cx: &mut VisualTestContext) -> Value {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let json = cx.update(|window, _| window.debug_a11y_tree_json()).unwrap();
        serde_json::from_str(&json).unwrap()
    }

    /// The options are read: the best match while typing, and the one the
    /// arrow keys go to.
    #[gpui::test]
    fn voiceover_reads_the_project_options(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::kit::bind_keys(cx);
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            let colors = input_colors(&Theme::for_appearance(gpui::WindowAppearance::Light));
            let input = cx.new(|cx| TextInput::new("Search projects…", colors, cx).search());
            input.focus_handle(cx).focus(window, cx);
            Picker { input, highlighted: 0, reveal: Reveal::default() }
        });
        cx.simulate_accessibility_activation();

        let typing = tree(cx);
        let options: Vec<&Value> = typing["nodes"]
            .as_object()
            .unwrap()
            .values()
            .map(|n| &n["aria"])
            .filter(|a| a["role"] == "ListBoxOption")
            .collect();
        assert_eq!(options.len(), 2, "{typing:#}");
        assert!(options.iter().any(|o| o["value"] == "Website · Acme"), "{typing:#}");
        assert!(options.iter().any(|o| o["label"] == "App · Acme"), "{typing:#}");
        assert!(typing["active_descendant_focus"].is_null());

        view.update(cx, |v, cx| {
            v.highlighted = 1;
            v.input.update(cx, |i, cx| i.lend_focus(cx));
            cx.notify();
        });
        let browsing = tree(cx);
        let row = browsing["active_descendant_focus"].as_str().expect("the option is focused");
        assert_eq!(browsing["nodes"][row]["aria"]["label"], "App · Acme");

        // Leaving the field gives it its focus back.
        view.update(cx, |v, cx| v.input.update(cx, |i, cx| i.reclaim_focus(cx)));
        assert!(tree(cx)["active_descendant_focus"].is_null());
    }

    struct Files {
        focus: FocusHandle,
        current: usize,
        reveal: Reveal,
    }

    impl Render for Files {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let file = |i: usize, name: &'static str, on| {
                Checkbox::new(("file", i)).checked(on).accessibility_label(name)
            };
            file_list(
                div(),
                &self.focus,
                vec![file(0, "brief.pdf", true), file(1, "logo.png", false)],
                self.focus.is_focused(window).then_some(self.current),
                self.reveal.clone(),
                Theme::for_appearance(gpui::WindowAppearance::Light),
            )
        }
    }

    /// The list has the keyboard; VoiceOver goes to the file the arrows are at.
    #[gpui::test]
    fn voiceover_follows_the_arrow_keys_through_the_files(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (view, cx) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            Files { focus, current: 0, reveal: Reveal::default() }
        });
        cx.simulate_accessibility_activation();
        for (current, name, on) in [(0, "brief.pdf", "True"), (1, "logo.png", "False")] {
            view.update(cx, |v, cx| {
                v.current = current;
                cx.notify();
            });
            let tree = tree(cx);
            let file = tree["active_descendant_focus"].as_str().expect("a file is focused");
            let file = &tree["nodes"][file]["aria"];
            assert_eq!(file["role"], "CheckBox", "{file:#}");
            assert_eq!(file["label"], name);
            assert_eq!(file["toggled"], on, "{file:#}");
        }
    }

    struct ManyFiles(Files);

    impl Render for ManyFiles {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let list = file_list(
                div(),
                &self.0.focus,
                (0..25_usize).map(|i| Checkbox::new(("file", i)).label("brief.pdf")).collect(),
                Some(self.0.current),
                self.0.reveal.clone(),
                Theme::for_appearance(gpui::WindowAppearance::Light),
            );
            let form = div().id("form").size_full().child(list);
            div().h(px(200.)).child(self.0.reveal.area(form, 0, window))
        }
    }

    /// The whole list has the focus, so it is the current file that is
    /// scrolled to.
    #[gpui::test]
    fn the_arrow_keys_scroll_to_the_current_file(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (view, cx) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            ManyFiles(Files { focus, current: 0, reveal: Reveal::default() })
        });
        let mut offset_at = |current| {
            view.update(cx, |v, cx| {
                v.0.current = current;
                cx.notify();
            });
            cx.run_until_parked();
            view.read_with(cx, |v, _| v.0.reveal.offset())
        };
        assert_eq!(offset_at(0), px(0.));
        let middle = offset_at(12);
        assert!(middle < px(0.));
        assert!(offset_at(24) < middle);
        assert_eq!(offset_at(0), px(0.));
    }
}
