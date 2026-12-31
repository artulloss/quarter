//! The command palette: a floating, keyboard-first picker for tasks and
//! projects.
//!
//! * Typing searches tasks across task, project and client names. Strong
//!   project matches appear above the tasks; `@` searches projects only.
//! * ↵ on a task starts it. ↵ or ⇥ on a project (⇥ on a task: its project)
//!   scopes the picker to that project: its full task list is fetched in the
//!   background while the cached tasks show immediately, and a "Create" row
//!   offers the typed text as a new task (↵ create & start, ⌘↵ create only).
//! * esc / ⇧⇥ / ⌫ on an empty query leave the project.
//! * ⌃O opens the selected task or project in the provider's web app.
//! * `>` lists commands: everything the menu bar offers (stop the timer,
//!   Review Time, Settings, …). ↵ runs the selected one.
//!
//! Navigation never touches the timer; only starting a task does.
//!
//! With Smart ordering (Settings › Context), an empty query lists the tasks
//! the current context points at first, each with a faint "◆ reason". The
//! order is computed when the picker opens and stays put while it is open.
//! ⌘P pins the current context to the selected task or project; ⌘⇧⌫ says a
//! suggestion is wrong. Starting a task teaches Quarter the context it was
//! started in. Typing searches exactly as before.
//!
//! Opened from a reminder (`reminder.rs`), what is picked or created starts
//! from when the work began, shown as "Starts from 10:42".
//!
//! For a time entry added by hand (Review Time, or `>` Add Time Entry) the
//! chosen or created task is handed to Review Time and nothing starts.
//!
//! When "Ask what you did" is on, ending a session (switch or stop) turns the
//! palette into a one-line prompt for that session's description: ↵ saves,
//! esc (or clicking away) skips. It can be filled in later in Review.
//!
//! Rendering is event-driven: the view re-renders only on input, selection
//! change, model change or appearance change. The list is a `uniform_list`, so
//! only visible rows are laid out and painted regardless of how many match.

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, PathBuilder, Role,
    ScrollStrategy, SharedString, Subscription, UniformListScrollHandle, Window, actions, canvas,
    div, point, prelude::*, px, uniform_list,
};
use quarter_core::context::{ContextKey, ContextKind, GuessSource, Reason, Target};
use quarter_core::{Catalog, FuzzyIndex, ProjectId, SearchHit, TaskId, TimerState, format};
use web_time::Instant;

use quarter_platform::PlatformEvent;

use quarter_storage::LocalItem;

use crate::a11y::Spoken as _;
use crate::context::PickerContext;
use crate::model::{AppModel, DescribeRequest, SyncState};
use crate::reminder::{Backdate, PickerRequest};
use crate::text_input::{self, InputChanged, InputColors, TextInput};
use crate::theme::{Ellipsize, GLASS, Theme};

actions!(
    palette,
    [
        SelectNext,
        SelectPrev,
        PageDown,
        PageUp,
        Confirm,
        CreateOnly,
        EnterProject,
        LeaveProject,
        Dismiss,
        StopTimer,
        ShowHistory,
        ShowSettings,
        OpenTask,
        OpenInBrowser,
        ImportEmail,
        PinContext,
        NotThis
    ]
);

pub(crate) const CONTEXT: &str = "Palette";
/// How long after opening the list may still change by itself.
const SETTLE: Duration = Duration::from_secs(1);
const ROW_HEIGHT: f32 = 48.;
const PAGE: usize = 7;
/// Project rows shown above task results in mixed search.
const MAX_PROJECT_ROWS: usize = 3;
const ROOT_PLACEHOLDER: &str = "Search tasks, projects, clients…";
const ENTRY_PLACEHOLDER: &str = "Which task did you work on?";
const DESCRIBE_PLACEHOLDER: &str = "What did you work on?  (optional)";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    /// Index into `catalog.projects`.
    Project(u32),
    /// Index into `catalog.tasks`.
    Task(u32),
    /// Create the typed text as a task in the scoped project.
    Create,
    /// Index into `commands`.
    Command(u32),
}

/// Row identity that survives a catalog refresh.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RowKey {
    Project(ProjectId),
    Task(TaskId),
    Create,
    Command(Command),
}

/// What `>` lists. Mirrors the menu bar's items; add new commands here and
/// in [`commands`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    NewLocalProject,
    StopTimer,
    UndoSwitch,
    OpenCurrentTask,
    ReviewTime,
    AddEntry,
    NewTaskFromEmail,
    Settings,
    Update,
    Quit,
    PauseContext,
    ResumeContext,
    /// Index into `AppModel::exclusion_candidates`.
    ExcludeContext(u8),
    /// Index into `ContextState::excluded`.
    UndoExclude(usize),
    ForgetContext,
    ClearActivity,
}

struct CommandItem {
    command: Command,
    title: String,
    detail: &'static str,
    /// Keymap entry whose shortcut does the same thing in the palette.
    shortcut: Option<&'static str>,
}

/// The commands available right now; unavailable ones (Stop Timer while
/// idle, …) are left out rather than shown disabled.
fn commands(model: &AppModel) -> Vec<CommandItem> {
    let item = |command, title: &str, detail, shortcut| CommandItem {
        command,
        title: title.to_string(),
        detail,
        shortcut,
    };
    let mut list = Vec::new();
    if model.can_create_local_project() {
        list.push(item(
            Command::NewLocalProject,
            "New Local Project…",
            "Create a project on this device",
            None,
        ));
    }
    if !matches!(model.state(), TimerState::Idle) {
        list.push(item(
            Command::StopTimer,
            "Stop Timer",
            "End the running session",
            Some("palette.stop"),
        ));
    }
    if let Some(task) = model.undo_switch_label() {
        let title = format!("Undo Switch (Back to {})", crate::model::truncate(task, 30));
        list.push(item(
            Command::UndoSwitch,
            &title,
            "Give the time since the switch back to it",
            None,
        ));
    }
    if let Some(title) = model.open_current_task_label() {
        list.push(item(Command::OpenCurrentTask, &title, "The running task, in the browser", None));
    }
    list.push(item(
        Command::ReviewTime,
        "Review Time…",
        "Check and send your entries",
        Some("palette.history"),
    ));
    list.push(item(Command::AddEntry, "Add Time Entry…", "Log time that wasn't tracked", None));
    list.push(item(
        Command::NewTaskFromEmail,
        "New Task from Email…",
        "Turn an email into a task",
        Some("palette.import_email"),
    ));
    list.push(item(
        Command::Settings,
        "Settings…",
        "Provider, shortcuts and preferences",
        Some("palette.settings"),
    ));
    if model.settings.context_enabled && quarter_platform::context::supported() {
        if model.settings.context_paused {
            list.push(item(
                Command::ResumeContext,
                "Resume Context Awareness",
                "Observe apps, windows and sites again",
                None,
            ));
        } else {
            list.push(item(
                Command::PauseContext,
                "Pause Context Awareness",
                "Stop observing until you resume",
                None,
            ));
        }
        for (i, (_, _, label)) in model.exclusion_candidates().iter().take(3).enumerate() {
            list.push(item(
                Command::ExcludeContext(i as u8),
                &format!("Exclude {label}"),
                "Never observe it; forget what was recorded",
                None,
            ));
        }
        // Nothing is learned about a task's own page.
        let learns =
            |c: &quarter_core::context::Context| c.keys.iter().any(|k| k.kind != ContextKind::Task);
        if let Some(ctx) = model.current_context().filter(learns) {
            list.push(item(
                Command::ForgetContext,
                &format!("Forget {}", ctx.label),
                "Forget what Quarter learned about it",
                None,
            ));
        }
        list.push(item(
            Command::ClearActivity,
            "Clear Activity History…",
            "Delete the local activity timeline",
            None,
        ));
        for (i, (_, _, label)) in model.context.excluded.iter().enumerate() {
            list.push(item(
                Command::UndoExclude(i),
                &format!("Undo Exclude {label}"),
                "Observe it again; what was forgotten is not restored",
                None,
            ));
        }
    }
    let (update, enabled) = model.update_menu_item();
    if enabled {
        list.push(item(Command::Update, &update, "Quarter updates", None));
    }
    list.push(item(Command::Quit, "Quit Quarter", "Stop tracking and close the app", None));
    list
}

#[derive(Clone, Copy)]
enum LocalForm {
    NewProject,
    Rename(LocalItem),
    Archive(LocalItem),
    /// Only a confirmation; not about a local item.
    ClearActivity,
}

pub struct PaletteView {
    model: Entity<AppModel>,
    input: Entity<TextInput>,
    catalog: Arc<Catalog>,
    /// All tasks, or the scoped project's tasks.
    task_index: FuzzyIndex,
    project_index: FuzzyIndex,
    scope: Option<ProjectId>,
    rows: Vec<Row>,
    task_hits: Vec<SearchHit>,
    project_hits: Vec<SearchHit>,
    /// What `>` offers; refreshed on every search.
    commands: Vec<CommandItem>,
    command_index: FuzzyIndex,
    command_hits: Vec<SearchHit>,
    selected: usize,
    scroll: UniformListScrollHandle,
    theme: Theme,
    bench: bool,
    /// The session being described; the palette is a prompt while set.
    describing: Option<DescribeRequest>,
    local_form: Option<LocalForm>,
    local_notice: Option<String>,
    /// Context and Smart order captured when the picker opened.
    picker: PickerContext,
    /// Until then, a task page noticed late still goes on top.
    settles_at: Instant,
    /// Start time for what is picked, when opened from a reminder.
    backdate: Option<Backdate>,
    /// Picking the task of an entry in Review Time: nothing starts.
    for_entry: bool,
    /// Result of a context action (pin, not this, exclude, …).
    context_notice: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl PaletteView {
    pub fn new(
        model: Entity<AppModel>,
        request: Option<PickerRequest>,
        opened_at: Instant,
        bench: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let theme = Theme::for_glass(window.appearance());
        let input =
            cx.new(|cx| TextInput::new(ROOT_PLACEHOLDER, input_colors(&theme), cx).search());
        input.focus_handle(cx).focus(window, cx);
        let catalog = model.read(cx).catalog.clone();
        let for_entry = matches!(request, Some(PickerRequest::Entry));
        let (scope, backdate, picker) = match request {
            Some(PickerRequest::Start { scope, backdate, picked }) => {
                (scope, Some(backdate), *picked)
            }
            // What is open now says nothing about earlier work.
            Some(PickerRequest::Entry) => (None, None, PickerContext::default()),
            None => (None, None, model.read(cx).picker_context()),
        };
        let scope = scope.filter(|p| catalog.project(*p).is_some());

        let keep_open_on_blur = crate::autopilot::rounds().is_some();
        let subscriptions = vec![
            cx.subscribe_in(&input, window, |this, _, _: &InputChanged, window, cx| {
                this.on_query_changed(window, cx)
            }),
            cx.observe_in(&model, window, |this, model, window, cx| {
                let latest = model.read(cx).catalog.clone();
                if !Arc::ptr_eq(&latest, &this.catalog) {
                    this.catalog_changed(latest, cx);
                    this.adopt_page(cx);
                } else if this.adopt_page(cx) {
                } else if this.in_commands(cx) {
                    // Stop Timer comes and goes with the timer, the update
                    // item with the updater.
                    this.rerun_keeping_selection(cx);
                }
                this.sync_describe(window, cx);
                cx.notify();
            }),
            // Closing the prompt any way other than ↵ (esc, clicking away)
            // skips the description.
            cx.on_release({
                let model = model.clone();
                move |this, cx| {
                    if this.describing.is_some() {
                        model.update(cx, |m, cx| m.finish_describe(None, cx));
                    }
                    if this.backdate.is_some() {
                        // Clicking a notification brings Quarter to the
                        // front; give the focus back.
                        model.update(cx, |m, cx| m.hide_if_no_windows(cx));
                    }
                    if this.for_entry {
                        model.update(cx, |m, cx| m.entry_task_dismissed(cx));
                    }
                    model.update(cx, |m, cx| m.palette_closed(cx));
                }
            }),
            // Dismiss when focus moves elsewhere (click outside, ⌘-Tab, …).
            // The autopilot keeps the palette open: another app re-taking key
            // status mid-run (e.g. the user clicking elsewhere) must not make
            // benchmark rounds flaky. Blurs are still logged.
            cx.observe_window_activation(window, move |this, window, _| {
                let active = window.is_window_active();
                if this.bench && !active {
                    eprintln!("[palette] lost key status");
                }
                if !active && !keep_open_on_blur {
                    window.remove_window();
                }
            }),
            cx.observe_window_appearance(window, |this, window, cx| {
                this.theme = Theme::for_glass(window.appearance());
                let colors = input_colors(&this.theme);
                this.input.update(cx, |input, cx| {
                    input.colors = colors;
                    cx.notify();
                });
                cx.notify();
            }),
        ];

        if bench {
            window.on_next_frame(move |_, _| {
                eprintln!("[bench] palette_open_ms={:.2}", opened_at.elapsed().as_secs_f64() * 1e3);
            });
        }

        let mut this = Self {
            model,
            input,
            task_index: FuzzyIndex::new(&catalog.tasks),
            project_index: FuzzyIndex::projects(&catalog.projects),
            catalog,
            scope: None,
            rows: Vec::new(),
            task_hits: Vec::new(),
            project_hits: Vec::new(),
            commands: Vec::new(),
            command_index: FuzzyIndex::labels([]),
            command_hits: Vec::new(),
            selected: 0,
            scroll: UniformListScrollHandle::new(),
            theme,
            bench,
            describing: None,
            local_form: None,
            local_notice: None,
            picker,
            settles_at: opened_at + SETTLE,
            backdate,
            for_entry,
            context_notice: None,
            _subscriptions: subscriptions,
        };
        this.update_placeholder(cx);
        match scope {
            Some(_) => this.set_scope(scope, cx),
            None => this.run_search(cx),
        }
        this.sync_describe(window, cx);
        this
    }

    /// Enters the description prompt when the model asks for one.
    fn sync_describe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let request = self.model.read(cx).describe.clone();
        if request.is_none() || request == self.describing {
            return;
        }
        self.local_form = None;
        self.describing = request;
        self.input.update(cx, |input, cx| {
            input.set_text("", cx);
            input.set_placeholder(DESCRIBE_PLACEHOLDER, cx);
        });
        self.input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// After starting/stopping: stay open if the model now wants a
    /// description, otherwise close.
    fn close_unless_describing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_describe(window, cx);
        if self.describing.is_none() {
            window.remove_window();
        }
    }

    fn query(&self, cx: &App) -> String {
        self.input.read(cx).text().to_owned()
    }

    /// Whether the query lists commands (`>`) rather than tasks.
    fn in_commands(&self, cx: &App) -> bool {
        self.scope.is_none()
            && !self.for_entry
            && self.input.read(cx).text().trim_start().starts_with('>')
    }

    /// Rebuilds the command list, re-indexing only when its titles changed.
    fn refresh_commands(&mut self, cx: &App) {
        let latest = commands(self.model.read(cx));
        let same = latest.len() == self.commands.len()
            && latest.iter().zip(&self.commands).all(|(a, b)| a.title == b.title);
        if !same {
            self.command_index = FuzzyIndex::labels(latest.iter().map(|c| c.title.as_str()));
        }
        self.commands = latest;
    }

    fn rebuild_task_index(&mut self) {
        self.task_index = match self.scope {
            None => FuzzyIndex::new(&self.catalog.tasks),
            Some(p) => {
                FuzzyIndex::tasks_subset(&self.catalog.tasks, self.catalog.task_indices_in(p))
            }
        };
    }

    /// Recomputes `rows` for the current query and scope.
    fn run_search(&mut self, cx: &App) {
        let query = self.query(cx);
        let q = query.trim();
        self.rows.clear();
        match self.scope {
            Some(p) => {
                self.task_index.search(q, &mut self.task_hits);
                match self.picker.order.as_ref().filter(|o| q.is_empty() && o.promoted() > 0) {
                    Some(order) => {
                        let tasks = &self.catalog.tasks;
                        self.rows.extend(
                            order
                                .order
                                .iter()
                                .filter(|&&i| tasks[i as usize].project_id == p)
                                .map(|&i| Row::Task(i)),
                        );
                    }
                    None => self.rows.extend(self.task_hits.iter().map(|h| Row::Task(h.index))),
                }
                let exists = self.task_hits.iter().any(|h| {
                    let task = &self.catalog.tasks[h.index as usize];
                    !self.catalog.is_project_timer(task.id)
                        && task.name.trim().eq_ignore_ascii_case(q)
                });
                if !q.is_empty() && !exists {
                    self.rows.push(Row::Create);
                }
            }
            None if q.starts_with('>') && !self.for_entry => {
                self.refresh_commands(cx);
                self.command_index.search(&q[1..], &mut self.command_hits);
                self.rows.extend(self.command_hits.iter().map(|h| Row::Command(h.index)));
            }
            None if q.starts_with('@') => {
                self.project_index.search(&q[1..], &mut self.project_hits);
                self.rows.extend(self.project_hits.iter().map(|h| Row::Project(h.index)));
            }
            None => {
                self.task_index.search(q, &mut self.task_hits);
                if !q.is_empty() {
                    // Only projects that match at least as well as the best
                    // task, so a task-name query is not crowded out.
                    self.project_index.search(q, &mut self.project_hits);
                    let best_task = self.task_hits.first().map_or(0, |h| h.score);
                    self.rows.extend(
                        self.project_hits
                            .iter()
                            .filter(|h| h.score >= best_task)
                            .take(MAX_PROJECT_ROWS)
                            .map(|h| Row::Project(h.index)),
                    );
                } else if let Some(order) = &self.picker.order {
                    // Smart ordering: frozen since the picker opened.
                    if let Some((p, _)) = &order.project
                        && let Some(ix) = self.catalog.projects.iter().position(|x| x.id == *p)
                    {
                        self.rows.push(Row::Project(ix as u32));
                    }
                    self.rows.extend(order.order.iter().map(|&i| Row::Task(i)));
                    return;
                }
                self.rows.extend(self.task_hits.iter().map(|h| Row::Task(h.index)));
            }
        }
    }

    fn row_key(&self, row: Row) -> RowKey {
        match row {
            Row::Project(i) => RowKey::Project(self.catalog.projects[i as usize].id),
            Row::Task(i) => RowKey::Task(self.catalog.tasks[i as usize].id),
            Row::Create => RowKey::Create,
            Row::Command(i) => RowKey::Command(self.commands[i as usize].command),
        }
    }

    /// Re-runs the search for unchanged input, keeping the same item selected
    /// where it is still listed.
    fn rerun_keeping_selection(&mut self, cx: &App) {
        let keep = self.rows.get(self.selected).map(|r| self.row_key(*r));
        self.run_search(cx);
        let found = keep.and_then(|k| self.rows.iter().position(|r| self.row_key(*r) == k));
        self.selected = found.unwrap_or(self.selected.min(self.rows.len().saturating_sub(1)));
    }

    /// New data arrived (sync, project fetch, task created): rebuild the
    /// indexes and keep the selection on the same item where possible.
    fn catalog_changed(&mut self, catalog: Arc<Catalog>, cx: &mut Context<Self>) {
        let keep = self.rows.get(self.selected).map(|r| self.row_key(*r));
        if let Some(order) = &self.picker.order {
            self.picker.order = Some(order.remap(&self.catalog.tasks, &catalog.tasks));
        }
        self.catalog = catalog;
        if self.scope.is_some_and(|p| self.catalog.project(p).is_none()) {
            self.scope = None;
            self.update_placeholder(cx);
        }
        self.project_index = FuzzyIndex::projects(&self.catalog.projects);
        self.rebuild_task_index();
        self.run_search(cx);
        let found = keep.and_then(|k| self.rows.iter().position(|r| self.row_key(*r) == k));
        self.selected = found.unwrap_or(self.selected.min(self.rows.len().saturating_sub(1)));
    }

    /// The page in front is read only as the picker opens, and its task may
    /// have to be fetched. Puts that task on top if it arrives before the user
    /// can have done anything here. Whether it did.
    fn adopt_page(&mut self, cx: &mut Context<Self>) -> bool {
        let untouched = Instant::now() < self.settles_at
            && self.selected == 0
            && self.backdate.is_none()
            && !self.for_entry
            && self.scope.is_none()
            && self.describing.is_none()
            && self.local_form.is_none()
            && self.input.read(cx).text().is_empty();
        if !untouched {
            return false;
        }
        let latest = self.model.read(cx).picker_context();
        let page = latest.open_page();
        if page.is_none() || page == self.picker.open_page() {
            return false;
        }
        self.picker = latest;
        self.run_search(cx);
        true
    }

    fn on_query_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.describing.is_some() || self.local_form.is_some() {
            cx.notify();
            return;
        }
        let t0 = Instant::now();
        self.context_notice = None;
        self.run_search(cx);
        let search_us = t0.elapsed().as_micros();
        self.selected = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        if self.bench {
            let hits = self.rows.len();
            window.on_next_frame(move |_, _| {
                let frame_ms = t0.elapsed().as_secs_f64() * 1e3;
                eprintln!(
                    "[bench] search_us={search_us} keystroke_to_frame_ms={frame_ms:.2} hits={hits}"
                );
            });
        }
        cx.notify();
    }

    fn update_placeholder(&mut self, cx: &mut Context<Self>) {
        // In a project the breadcrumb already names it.
        let text = match self.scope {
            Some(_) => "Search or create a task…",
            None if self.for_entry => ENTRY_PLACEHOLDER,
            None => ROOT_PLACEHOLDER,
        };
        self.input.update(cx, |input, cx| input.set_placeholder(text, cx));
    }

    fn set_scope(&mut self, scope: Option<ProjectId>, cx: &mut Context<Self>) {
        self.scope = scope;
        self.rebuild_task_index();
        self.update_placeholder(cx);
        self.input.update(cx, |input, cx| input.set_text("", cx));
        self.run_search(cx);
        self.selected = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        if let Some(project) = scope {
            // Time already worked may belong to a task created just now.
            let now = self.for_entry;
            self.model.update(cx, |m, cx| m.sync_project(project, now, cx));
        }
        cx.notify();
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let ix = ix.min(self.rows.len() - 1);
        if ix != self.selected {
            self.selected = ix;
            self.scroll.scroll_to_item(ix, ScrollStrategy::Top);
            cx.notify();
        }
    }

    /// Selects a row and has VoiceOver go to it, until the next edit.
    fn select_by_key(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.select(ix, cx);
        if !self.rows.is_empty() && self.describing.is_none() && self.local_form.is_none() {
            self.input.update(cx, |input, cx| input.lend_focus(cx));
        }
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        let next = if self.selected + 1 >= self.rows.len() { 0 } else { self.selected + 1 };
        self.select_by_key(next, cx);
    }

    fn select_prev(&mut self, _: &SelectPrev, _: &mut Window, cx: &mut Context<Self>) {
        let prev =
            if self.selected == 0 { self.rows.len().saturating_sub(1) } else { self.selected - 1 };
        self.select_by_key(prev, cx);
    }

    fn page_down(&mut self, _: &PageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.select_by_key(self.selected + PAGE, cx);
    }

    fn page_up(&mut self, _: &PageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.select_by_key(self.selected.saturating_sub(PAGE), cx);
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.describing.take().is_some() {
            let note = self.query(cx);
            self.model.update(cx, |m, cx| m.finish_describe(Some(&note), cx));
            window.remove_window();
            return;
        }
        if let Some(form) = self.local_form {
            self.save_local_form(form, cx);
            return;
        }
        self.activate(self.selected, window, cx);
    }

    /// Hands the task to the entry in Review Time's editor.
    fn choose_for_entry(&mut self, task: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        self.for_entry = false; // answered, not dismissed
        window.remove_window();
        self.model.update(cx, |m, cx| m.entry_task_chosen(task, cx));
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.rows.get(ix).copied() {
            Some(Row::Task(i)) if self.for_entry => {
                self.choose_for_entry(self.catalog.tasks[i as usize].id, window, cx);
            }
            Some(Row::Create) if self.for_entry => {
                if let Some(id) = self.create(false, cx) {
                    self.choose_for_entry(id, window, cx);
                }
            }
            Some(Row::Task(i)) => {
                let id = self.catalog.tasks[i as usize].id;
                let picked = self.picked(cx);
                let backdate = self.backdate;
                self.model.update(cx, |model, cx| match backdate {
                    Some(backdate) => model.start_from(id, backdate, &picked, cx),
                    None => {
                        model.start(id, cx);
                        model.learn_start(id, &picked);
                    }
                });
                self.close_unless_describing(window, cx);
            }
            Some(Row::Project(i)) => {
                let id = self.catalog.projects[i as usize].id;
                self.set_scope(Some(id), cx);
            }
            Some(Row::Create) => {
                let picked = PickerContext { order: None, ..self.picker.clone() };
                let backdate = self.backdate;
                if let Some(id) = self.create(backdate.is_none(), cx) {
                    self.model.update(cx, |model, cx| match backdate {
                        Some(backdate) => model.start_from(id, backdate, &picked, cx),
                        None => model.learn_start(id, &picked),
                    });
                    self.close_unless_describing(window, cx)
                }
            }
            Some(Row::Command(i)) => {
                let command = self.commands[i as usize].command;
                self.run_command(command, window, cx);
            }
            None => {}
        }
    }

    fn run_command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        let event = match command {
            Command::NewLocalProject => {
                self.begin_local_form(LocalForm::NewProject, "", cx);
                return;
            }
            // Like ⌘.: stay open if the model now asks what was done.
            Command::StopTimer => {
                self.input.update(cx, |input, cx| input.set_text("", cx));
                self.model.update(cx, |model, cx| model.stop(cx));
                self.close_unless_describing(window, cx);
                return;
            }
            Command::AddEntry => {
                self.for_entry = true;
                self.picker = PickerContext::default();
                self.model.update(cx, |m, _| {
                    (m.picking_entry_task, m.changing_entry_task) = (true, false)
                });
                self.set_scope(None, cx);
                return;
            }
            Command::UndoSwitch => {
                window.remove_window();
                self.model.update(cx, |model, cx| model.undo_switch(cx));
                return;
            }
            Command::PauseContext | Command::ResumeContext => {
                let pause = command == Command::PauseContext;
                self.model.update(cx, |m, cx| m.set_context_paused(pause, cx));
                self.context_notice = Some(
                    if pause { "Context awareness paused" } else { "Context awareness resumed" }
                        .into(),
                );
                self.rerun_keeping_selection(cx);
                cx.notify();
                return;
            }
            Command::ExcludeContext(i) => {
                let candidate =
                    self.model.read(cx).exclusion_candidates().into_iter().nth(i as usize);
                if let Some((kind, value, label)) = candidate {
                    self.model.update(cx, |m, cx| m.exclude_context(kind, &value, cx));
                    self.picker = PickerContext::default();
                    self.context_notice = Some(format!("Excluded {label}"));
                    self.rerun_keeping_selection(cx);
                    // Select the opposite, so ↵ again takes it back.
                    let undo =
                        self.model.read(cx).context.excluded.iter().position(|(k, v, _)| {
                            *k == kind && v.eq_ignore_ascii_case(value.trim())
                        });
                    let row = undo.and_then(|i| {
                        let key = RowKey::Command(Command::UndoExclude(i));
                        self.rows.iter().position(|r| self.row_key(*r) == key)
                    });
                    if let Some(row) = row {
                        self.select(row, cx);
                    }
                }
                cx.notify();
                return;
            }
            Command::UndoExclude(i) => {
                let excluded = self.model.read(cx).context.excluded.get(i).cloned();
                if let Some((kind, value, label)) = excluded {
                    self.model.update(cx, |m, cx| m.remove_exclusion(kind, &value, cx));
                    self.context_notice = Some(format!("No longer excluding {label}"));
                }
                self.rerun_keeping_selection(cx);
                cx.notify();
                return;
            }
            Command::ForgetContext => {
                if let Some(ctx) = self.model.read(cx).current_context() {
                    self.model.update(cx, |m, cx| m.forget_context(&ctx.keys, cx));
                    self.context_notice = Some(format!("Forgot {}", ctx.label));
                }
                self.rerun_keeping_selection(cx);
                cx.notify();
                return;
            }
            Command::ClearActivity => {
                self.begin_local_form(LocalForm::ClearActivity, "", cx);
                return;
            }
            Command::OpenCurrentTask => PlatformEvent::OpenCurrentTask,
            Command::ReviewTime => PlatformEvent::ShowHistory,
            Command::NewTaskFromEmail => PlatformEvent::ImportEmail,
            Command::Settings => PlatformEvent::ShowSettings,
            Command::Update => PlatformEvent::UpdateMenu,
            Command::Quit => PlatformEvent::Quit,
        };
        // Exactly what choosing the menu bar item does.
        window.remove_window();
        self.model.update(cx, |model, cx| model.handle_event(event, cx));
    }

    /// Creates the typed text as a task in the scoped project.
    fn create(&mut self, start: bool, cx: &mut Context<Self>) -> Option<TaskId> {
        let project = self.scope?;
        let name = self.query(cx).trim().to_string();
        if name.is_empty() {
            return None;
        }
        self.model.update(cx, |m, cx| m.create_task(project, &name, start, cx))
    }

    /// ⌘↵ in a project: create without starting, stay open on the new task.
    fn create_only(&mut self, _: &CreateOnly, _: &mut Window, cx: &mut Context<Self>) {
        if self.describing.is_some() || self.local_form.is_some() {
            return;
        }
        let Some(id) = self.create(false, cx) else {
            return;
        };
        self.input.update(cx, |input, cx| input.set_text("", cx));
        // The model has published a new catalog; make sure we are on it.
        let latest = self.model.read(cx).catalog.clone();
        if !Arc::ptr_eq(&latest, &self.catalog) {
            self.catalog_changed(latest, cx);
        }
        self.run_search(cx);
        if let Some(ix) = self.rows.iter().position(|r| self.row_key(*r) == RowKey::Task(id)) {
            self.selected = ix;
            self.scroll.scroll_to_item(ix, ScrollStrategy::Top);
        }
        cx.notify();
    }

    fn enter_project(&mut self, _: &EnterProject, _: &mut Window, cx: &mut Context<Self>) {
        if self.scope.is_some() || self.describing.is_some() || self.local_form.is_some() {
            return;
        }
        let project = match self.rows.get(self.selected) {
            Some(Row::Project(i)) => self.catalog.projects[*i as usize].id,
            Some(Row::Task(i)) => self.catalog.tasks[*i as usize].project_id,
            _ => return,
        };
        self.set_scope(Some(project), cx);
    }

    fn leave_project(&mut self, _: &LeaveProject, _: &mut Window, cx: &mut Context<Self>) {
        if self.scope.is_some() && self.local_form.is_none() {
            self.set_scope(None, cx);
        }
    }

    fn dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        if self.describing.take().is_some() {
            self.model.update(cx, |m, cx| m.finish_describe(None, cx));
            window.remove_window();
        } else if self.local_form.is_some() {
            self.finish_local_form(cx);
        } else if self.scope.is_some() {
            self.set_scope(None, cx);
        } else {
            window.remove_window();
        }
    }

    /// ⌫ on an empty query inside a project goes back, like a breadcrumb.
    fn backspace(&mut self, _: &text_input::Backspace, _: &mut Window, cx: &mut Context<Self>) {
        if self.scope.is_some()
            && self.describing.is_none()
            && self.local_form.is_none()
            && self.input.read(cx).text().is_empty()
        {
            self.set_scope(None, cx);
            cx.stop_propagation();
        }
    }

    /// ⌃O opens the selected task or project in the provider's web app.
    /// Rows without a web page (the Create row, tasks not synced yet) do
    /// nothing.
    fn open_in_browser(&mut self, _: &OpenInBrowser, window: &mut Window, cx: &mut Context<Self>) {
        if self.describing.is_some() {
            return;
        }
        let model = self.model.read(cx);
        let opened = match self.rows.get(self.selected) {
            Some(Row::Task(i)) => model.open_task_in_browser(self.catalog.tasks[*i as usize].id),
            Some(Row::Project(i)) => {
                model.open_project_in_browser(self.catalog.projects[*i as usize].id)
            }
            _ => false,
        };
        if opened {
            window.remove_window();
        }
    }

    /// What starting from the picker teaches: the captured context, and the
    /// suggestion passed over only when suggestions were on screen.
    fn picked(&self, cx: &App) -> PickerContext {
        if self.query(cx).trim().is_empty() {
            self.picker.clone()
        } else {
            PickerContext { order: None, ..self.picker.clone() }
        }
    }

    /// Why a row was suggested, if it was.
    fn row_reason(&self, row: Row) -> Option<&Reason> {
        let order = self.picker.order.as_ref()?;
        match row {
            Row::Task(i) => order.reasons.get(&self.catalog.tasks[i as usize].id),
            Row::Project(i) => order
                .project
                .as_ref()
                .filter(|(p, _)| *p == self.catalog.projects[i as usize].id)
                .map(|(_, r)| r),
            _ => None,
        }
    }

    /// The suggestion on a row as (target, key).
    fn row_suggestion(&self, row: Row) -> Option<(Target, ContextKey)> {
        let reason = self.row_reason(row)?;
        let target = match row {
            Row::Task(i) => {
                let t = &self.catalog.tasks[i as usize];
                if reason.via_project { Target::Project(t.project_id) } else { Target::Task(t.id) }
            }
            Row::Project(i) => Target::Project(self.catalog.projects[i as usize].id),
            _ => return None,
        };
        Some((target, reason.key.clone()))
    }

    /// The key a pin uses: the most meaningful identifier of the context.
    fn pin_key(&self) -> Option<ContextKey> {
        let ctx = self.picker.context.as_ref()?;
        [
            ContextKind::Workspace,
            ContextKind::Repository,
            ContextKind::Host,
            ContextKind::Path,
            ContextKind::Title,
            ContextKind::App,
        ]
        .into_iter()
        .find_map(|k| ctx.key(k).cloned())
    }

    /// ⌘P: pin the current context to the selected task or project.
    fn pin_context(&mut self, _: &PinContext, _: &mut Window, cx: &mut Context<Self>) {
        if self.describing.is_some() || self.local_form.is_some() {
            return;
        }
        let target = match self.rows.get(self.selected) {
            Some(Row::Task(i)) => Target::Task(self.catalog.tasks[*i as usize].id),
            Some(Row::Project(i)) => Target::Project(self.catalog.projects[*i as usize].id),
            _ => return,
        };
        self.context_notice = Some(match self.pin_key() {
            None if !self.model.read(cx).settings.context_enabled => {
                "Turn on Context Awareness in Settings to pin".into()
            }
            None => "Nothing here to pin (no site, workspace or app identified)".into(),
            Some(key) => match self.model.update(cx, |m, _| m.pin_context(&key, target)) {
                Ok(()) => {
                    let name = self.model.read(cx).target_label(target).unwrap_or_default();
                    format!("Pinned {} to {name}", key.value)
                }
                Err(e) => e,
            },
        });
        cx.notify();
    }

    /// ⌘⇧⌫: the selected suggestion is wrong. Its hint goes; the list
    /// stays where it is.
    fn not_this(&mut self, _: &NotThis, _: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(self.selected).copied() else { return };
        let Some((target, key)) = self.row_suggestion(row) else { return };
        let carried = self.row_reason(row).is_some_and(|r| r.source == GuessSource::Carry);
        let notice = if carried {
            let keys = self.picker.context.as_ref().map_or_else(Vec::new, |c| c.keys.clone());
            if self.model.update(cx, |m, _| m.carry_not_this(target, &keys)) {
                "Won't carry this over here again".into()
            } else {
                "Dismissed".into()
            }
        } else {
            self.model.update(cx, |m, _| m.context_not_this(target, &key));
            if key.kind == ContextKind::Task {
                "Won't suggest this for its page again".into()
            } else {
                format!("Won't suggest this for {} again", key.value)
            }
        };
        if let Some(order) = &mut self.picker.order {
            match row {
                Row::Task(i) => {
                    order.reasons.remove(&self.catalog.tasks[i as usize].id);
                }
                _ => order.project = None,
            }
        }
        self.context_notice = Some(notice);
        cx.notify();
    }

    fn stop_timer(&mut self, _: &StopTimer, window: &mut Window, cx: &mut Context<Self>) {
        if self.describing.is_some() {
            return;
        }
        self.model.update(cx, |model, cx| model.stop(cx));
        self.sync_describe(window, cx);
    }

    fn show_history(&mut self, _: &ShowHistory, window: &mut Window, cx: &mut Context<Self>) {
        window.remove_window();
        self.model.update(cx, |model, cx| model.open_history(cx));
    }

    /// ⌘I: comments and completion for the selected task (else the running
    /// one).
    fn open_task(&mut self, _: &OpenTask, window: &mut Window, cx: &mut Context<Self>) {
        if self.describing.is_some() {
            return;
        }
        let selected = match self.rows.get(self.selected) {
            Some(Row::Task(i)) => Some(self.catalog.tasks[*i as usize].id),
            _ => None,
        };
        let Some(task) = self.model.read(cx).task_for_window(selected) else { return };
        window.remove_window();
        self.model.update(cx, |model, cx| model.open_task(task, cx));
    }

    /// ⌘⇧E: New Task from Email.
    fn import_email(&mut self, _: &ImportEmail, window: &mut Window, cx: &mut Context<Self>) {
        window.remove_window();
        self.model.update(cx, |model, cx| model.open_email(None, cx));
    }

    fn show_settings(&mut self, _: &ShowSettings, window: &mut Window, cx: &mut Context<Self>) {
        window.remove_window();
        self.model.update(cx, |model, cx| model.open_settings(cx));
    }

    fn begin_local_form(&mut self, form: LocalForm, name: &str, cx: &mut Context<Self>) {
        self.local_form = Some(form);
        self.local_notice = None;
        let placeholder = match form {
            LocalForm::NewProject => "Local project name",
            LocalForm::Rename(_) => "New name",
            LocalForm::Archive(_) => "Press Return to archive",
            LocalForm::ClearActivity => "Press Return to clear",
        };
        self.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, cx);
            input.set_text(name, cx);
        });
        cx.notify();
    }

    fn finish_local_form(&mut self, cx: &mut Context<Self>) {
        self.local_form = None;
        self.local_notice = None;
        self.update_placeholder(cx);
        self.input.update(cx, |input, cx| input.set_text("", cx));
        self.run_search(cx);
        self.selected = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn save_local_form(&mut self, form: LocalForm, cx: &mut Context<Self>) {
        if matches!(form, LocalForm::ClearActivity) {
            self.model.update(cx, |m, cx| m.clear_activity(cx));
            self.finish_local_form(cx);
            // Emptying the input may report a change, which clears the notice.
            let this = cx.entity();
            cx.defer(move |cx| {
                this.update(cx, |this, cx| {
                    this.context_notice = Some("Activity history cleared".into());
                    cx.notify();
                })
            });
            return;
        }
        let query = self.query(cx);
        let name = query.trim();
        if name.is_empty() && !matches!(form, LocalForm::Archive(_)) {
            self.local_notice = Some("Enter a name.".into());
            cx.notify();
            return;
        }
        let result = self.model.update(cx, |m, cx| match form {
            LocalForm::NewProject => m.create_local_project(name, cx).map(Some),
            LocalForm::Rename(item) => m.change_local_item(item, Some(name), cx).map(|()| None),
            LocalForm::Archive(item) => m.change_local_item(item, None, cx).map(|()| None),
            LocalForm::ClearActivity => Ok(None), // handled above
        });
        match result {
            Ok(project) => {
                self.finish_local_form(cx);
                let catalog = self.model.read(cx).catalog.clone();
                if !Arc::ptr_eq(&catalog, &self.catalog) {
                    self.catalog_changed(catalog, cx);
                }
                if let Some(project) = project {
                    self.set_scope(Some(project), cx);
                }
            }
            Err(error) => {
                self.local_notice = Some(error);
                cx.notify();
            }
        }
    }

    fn local_button(
        &self,
        label: &'static str,
        form: LocalForm,
        name: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(label)
            .button(label, "")
            .px_2()
            .py(px(2.))
            .rounded_md()
            .text_size(px(12.))
            .text_color(self.theme.accent)
            .cursor_pointer()
            .hover(|d| d.bg(self.theme.row_hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.begin_local_form(form, &name, cx);
                this.input.focus_handle(cx).focus(window, cx);
            }))
            .child(label)
    }

    /// `spoken`: VoiceOver is on, so the row's label is worth building.
    fn render_row(&self, ix: usize, spoken: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = &self.theme;
        let selected = ix == self.selected;
        let model = self.model.read(cx);
        let tracked = model.state().running().map(|a| a.task_id);

        let (badge, badge_fg, badge_bg, title, subtitle, trailing): (
            String,
            _,
            _,
            String,
            String,
            AnyElement,
        ) = match self.rows[ix] {
            Row::Task(i) => {
                let task = &self.catalog.tasks[i as usize];
                let (fg, bg) = theme.badge(&task.client);
                let running = model.state().running().filter(|a| a.task_id == task.id);
                let trailing = if let Some(active) = running {
                    let elapsed = format::hm(quarter_core::now_ms() - active.started_at);
                    pill(format!("● {elapsed}"), theme.tracking, theme.tracking_bg)
                        .into_any_element()
                } else if selected {
                    kbd(if self.for_entry { "↵ Choose" } else { "↵ Start" }, theme)
                        .into_any_element()
                } else if task.pending {
                    pill("Not synced".into(), theme.muted, theme.kbd_bg).into_any_element()
                } else {
                    div().into_any_element()
                };
                let local = self.catalog.is_local_project(task.project_id);
                let project_timer = self.catalog.is_project_timer(task.id);
                let title = if project_timer && self.scope.is_some() {
                    "Project time".into()
                } else {
                    task.name.clone()
                };
                let subtitle = match self.scope {
                    Some(_) if local => String::new(),
                    None if project_timer => "Local project · Track time".into(),
                    None if local => format!("{} · Local", task.project),
                    Some(_) if task.mine => "Assigned to you".to_string(),
                    Some(_) => String::new(),
                    None => join(&task.project, &task.client),
                };
                let trailing = if local && self.scope.is_some() && !project_timer {
                    let item = LocalItem::Task(task.id);
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(trailing)
                        .child(self.local_button(
                            "Rename",
                            LocalForm::Rename(item),
                            task.name.clone(),
                            cx,
                        ))
                        .child(self.local_button(
                            "Archive",
                            LocalForm::Archive(item),
                            String::new(),
                            cx,
                        ))
                        .into_any_element()
                } else {
                    trailing
                };
                (initials(&task.client), fg, bg, title, subtitle, trailing)
            }
            Row::Project(i) => {
                let project = &self.catalog.projects[i as usize];
                let (fg, bg) = theme.badge(&project.client);
                let trailing = if selected {
                    kbd("⇥ Open project", theme).into_any_element()
                } else {
                    div().text_color(theme.faint).child("›").into_any_element()
                };
                let subtitle = if self.catalog.is_local_project(project.id) {
                    "Local project".to_string()
                } else if project.client.is_empty() {
                    "Project".to_string()
                } else {
                    format!("Project · {}", project.client)
                };
                (initials(&project.client), fg, bg, project.name.clone(), subtitle, trailing)
            }
            Row::Create => {
                let project = self
                    .scope
                    .and_then(|p| self.catalog.project(p))
                    .map_or("", |p| p.name.as_str());
                let trailing = if selected {
                    let verb =
                        if self.for_entry { "↵ Create & choose" } else { "↵ Create & start" };
                    kbd(verb, theme).into_any_element()
                } else {
                    div().into_any_element()
                };
                (
                    "+".into(),
                    theme.accent,
                    theme.kbd_bg,
                    format!("Create “{}”", self.query(cx).trim()),
                    match crate::keymap::label("palette.create_only", cx).as_str() {
                        _ if self.for_entry => format!("New task in {project}"),
                        "" => format!("New task in {project}"),
                        k => format!("New task in {project} · {k} create without starting"),
                    },
                    trailing,
                )
            }
            Row::Command(i) => {
                let item = &self.commands[i as usize];
                let shortcut = item.shortcut.map(|id| crate::keymap::label(id, cx));
                let trailing = match shortcut.filter(|k| !k.is_empty()) {
                    _ if selected => kbd("↵ Run", theme).into_any_element(),
                    Some(k) => kbd(&k, theme).into_any_element(),
                    None => div().into_any_element(),
                };
                (
                    ">".into(),
                    theme.accent,
                    theme.kbd_bg,
                    item.title.clone(),
                    item.detail.to_string(),
                    trailing,
                )
            }
        };

        let reason = self.row_reason(self.rows[ix]);
        let browsing = self.input.read(cx).focus_lent();
        let label = spoken.then(|| {
            let running = matches!(self.rows[ix], Row::Task(i)
                if tracked == Some(self.catalog.tasks[i as usize].id));
            let mut label = title.clone();
            if !subtitle.is_empty() {
                label.push_str(&format!(", {subtitle}"));
            }
            if let Some(r) = reason {
                label.push_str(&format!(", suggested: {}", r.label()));
            }
            if running {
                label.push_str(", running");
            }
            label
        });
        let hint = reason.map(|r| format!("◆ {}", r.label()));
        let subtitle_line = (!subtitle.is_empty() || hint.is_some()).then(|| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .min_w_0()
                .text_size(px(12.))
                .when(!subtitle.is_empty(), |d| {
                    d.child(div().min_w_0().text_color(theme.muted).ellipsize().child(subtitle))
                })
                .when_some(hint, |d, h| {
                    d.child(div().flex_none().text_color(theme.accent).child(h))
                })
        });
        div()
            .id(ix)
            .role(Role::ListBoxOption)
            // The keyboard stays in the search field. While typing, the
            // selection is read out (its value is); the arrow keys take
            // VoiceOver to it.
            .when_some(label, |d, label| {
                if selected && !browsing { d.aria_value(label).live() } else { d.aria_label(label) }
            })
            .when(selected && browsing, |d| d.aria_active_descendant())
            .aria_selected(selected)
            .h(px(ROW_HEIGHT))
            .px_2()
            .child(
                div()
                    .h_full()
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_3()
                    .rounded_md()
                    .when(selected, |d| d.bg(theme.row_selected))
                    .when(!selected, |d| d.hover(|s| s.bg(theme.row_hover)))
                    .child(
                        div()
                            .size(px(28.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .bg(badge_bg)
                            .text_color(badge_fg)
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(badge),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().text_size(px(14.)).ellipsize().child(title))
                            .children(subtitle_line),
                    )
                    .child(div().flex_none().child(trailing)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.selected = ix;
                this.activate(ix, window, cx);
            }))
            .into_any_element()
    }

    fn empty_message(&self, model: &AppModel, cx: &App) -> String {
        if let Some(p) = self.scope {
            return if model.loading_projects.contains(&p) {
                "Loading tasks…".into()
            } else {
                "No open tasks here. Type a name to create one".into()
            };
        }
        if self.catalog.tasks.is_empty() && self.catalog.projects.is_empty() {
            if model.can_create_local_project() {
                return "Create a local project to start tracking.".into();
            }
            return match &model.sync_state {
                SyncState::NeedsSetup(message) => crate::keymap::resolve(message, cx),
                SyncState::Syncing | SyncState::Idle => "Syncing tasks…".into(),
                SyncState::Offline(_) => "Offline, and nothing is cached yet".into(),
                SyncState::Error(m) => format!("Sync failed: {m}"),
                SyncState::Synced => "No tasks or projects yet".into(),
            };
        }
        let query = self.query(cx);
        if query.trim().starts_with('>') {
            "No matching commands".into()
        } else if query.trim().starts_with('@') {
            "No matching projects".into()
        } else {
            if self.for_entry {
                return "No matching tasks. Try @ for projects".into();
            }
            "No matching tasks. Try @ for projects, > for commands".into()
        }
    }

    fn footer_status(&self, model: &AppModel, cx: &App) -> String {
        if let Some(notice) = &self.context_notice {
            return notice.clone();
        }
        let query_empty = self.query(cx).trim().is_empty();
        let mut s = match self.scope.and_then(|p| self.catalog.project(p)) {
            Some(p) => {
                let n = self.task_index.len();
                let loading =
                    if model.loading_projects.contains(&p.id) { " · loading…" } else { "" };
                if query_empty {
                    format!("{n} open tasks{loading}")
                } else {
                    format!("{} of {n}{loading}", self.task_hits.len())
                }
            }
            None if self.in_commands(cx) => match self.rows.len() {
                1 => "1 command".into(),
                n => format!("{n} commands"),
            },
            None if query_empty => {
                format!(
                    "{} tasks · {} projects",
                    self.catalog.tasks.len(),
                    self.catalog.projects.len()
                )
            }
            None => format!("{} results", self.rows.len()),
        };
        s.push_str(match model.sync_state {
            SyncState::Syncing => " · syncing…",
            SyncState::Offline(_) => " · offline",
            SyncState::NeedsSetup(_) => "",
            SyncState::Error(_) => " · sync error",
            SyncState::Idle | SyncState::Synced => "",
        });
        s
    }
}

impl Focusable for PaletteView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for PaletteView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let model = self.model.read(cx);
        let backdate = self.backdate.filter(|b| b.applies(model.state()));
        let status: Option<(String, AnyElement)> = match model.state() {
            _ if backdate.is_some() => backdate.map(|b| {
                let verb = if b.from.is_some() { "Switches" } else { "Starts" };
                let text = format!("{verb} from {}", model.settings.time(b.since));
                (text.clone(), pill(text, theme.tracking, theme.tracking_bg).into_any_element())
            }),
            _ if self.for_entry => {
                let changing = self.model.read(cx).changing_entry_task;
                let text = if changing { "Change task" } else { "New time entry" }.to_string();
                Some((text.clone(), pill(text, theme.muted, theme.kbd_bg).into_any_element()))
            }
            TimerState::Running(active) => {
                let name = model.task(active.task_id).map_or("Tracking", |t| t.name.as_str());
                let elapsed = format::hm(quarter_core::now_ms() - active.started_at);
                Some((
                    format!("Tracking {name}, {elapsed}"),
                    pill(format!("● {name} · {elapsed}"), theme.tracking, theme.tracking_bg)
                        .into_any_element(),
                ))
            }
            TimerState::Suspended { .. } => {
                let pill = pill("Paused".into(), theme.muted, theme.kbd_bg);
                Some(("Timer paused".into(), pill.into_any_element()))
            }
            TimerState::Idle => None,
        };
        let crumb: Option<AnyElement> = self.scope.and_then(|p| self.catalog.project(p)).map(|p| {
            div()
                .id("project")
                .says(format!("In project {}", p.name))
                .flex_none()
                .max_w(px(200.))
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .py(px(2.))
                .rounded(px(6.))
                .bg(theme.kbd_bg)
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .child(div().min_w_0().ellipsize().child(p.name.clone()))
                .child(div().flex_none().text_color(theme.faint).child("›"))
                .into_any_element()
        });
        let footer_status = if self.local_form.is_some() {
            self.local_notice.clone().unwrap_or_default()
        } else {
            match &self.describing {
                Some(_) => {
                    let review = crate::keymap::label("palette.history", cx);
                    if review.is_empty() {
                        "Saved as the entry's description · edit any time in Review".into()
                    } else {
                        format!(
                            "Saved as the entry's description · edit any time in Review ({review})"
                        )
                    }
                }
                None => self.footer_status(model, cx),
            }
        };
        let local_project = self
            .scope
            .and_then(|id| self.catalog.project(id))
            .filter(|p| self.catalog.is_local_project(p.id))
            .map(|p| (p.id, p.name.clone()));
        let can_create_local_project = model.can_create_local_project();
        let empty = self.rows.is_empty().then(|| self.empty_message(model, cx));
        let key = |id: &str, text: &str| crate::keymap::hint(id, text, cx);
        let hints: Vec<String> = if self.describing.is_some() {
            vec!["↵ Save".into(), "esc Skip".into()]
        } else if let Some(form) = self.local_form {
            vec![
                match form {
                    LocalForm::Archive(_) => "↵ Archive",
                    LocalForm::ClearActivity => "↵ Clear",
                    LocalForm::NewProject | LocalForm::Rename(_) => "↵ Save",
                }
                .into(),
                "esc Cancel".into(),
            ]
        } else if self.in_commands(cx) {
            vec!["↵ Run".into(), "esc Close".into()]
        } else if self.for_entry {
            let back = if self.scope.is_some() { "esc Back" } else { "esc Cancel" };
            [Some("↵ Choose"), self.scope.is_none().then_some("⇥ Project"), Some(back)]
                .into_iter()
                .flatten()
                .map(String::from)
                .collect()
        } else if self.scope.is_some() {
            [
                Some("↵ Start".to_string()),
                key("palette.create_only", "Create"),
                local_project.is_none().then(|| key("palette.open_browser", "Web")).flatten(),
                local_project.is_none().then(|| key("palette.open_task", "Task")).flatten(),
                Some("esc Back".to_string()),
            ]
            .into_iter()
            .flatten()
            .collect()
        } else {
            let suggested =
                self.rows.get(self.selected).is_some_and(|r| self.row_reason(*r).is_some());
            [
                Some("↵ Start".to_string()),
                Some("⇥ Project".to_string()),
                suggested.then(|| key("palette.not_this", "Not this")).flatten(),
                key("palette.open_browser", "Web"),
                key("palette.open_task", "Task"),
                (!suggested).then(|| key("palette.stop", "Stop")).flatten(),
            ]
            .into_iter()
            .flatten()
            .collect()
        };

        let list: AnyElement = if let Some(req) = &self.describing {
            describe_panel(req, &theme)
        } else if let Some(form) = self.local_form {
            let text = match form {
                LocalForm::NewProject => "Create a local project",
                LocalForm::Rename(_) => "Rename local item",
                LocalForm::Archive(_) => {
                    "Archive this item? Its time logs will stay in Review Time."
                }
                LocalForm::ClearActivity => {
                    "Delete all recorded activity? Time entries stay. This can't be undone."
                }
            };
            div()
                .id("form")
                .announces(text)
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.muted)
                .child(text)
                .into_any_element()
        } else if let Some(message) = empty {
            div()
                .id("empty")
                .announces(message.clone())
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .px_6()
                .text_color(theme.muted)
                .text_size(px(14.))
                .child(message)
                .into_any_element()
        } else {
            let rows = uniform_list(
                "rows",
                self.rows.len(),
                cx.processor(|this, range: std::ops::Range<usize>, window, cx| {
                    let spoken = window.is_a11y_active();
                    range.map(|ix| this.render_row(ix, spoken, cx)).collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.scroll)
            .flex_1()
            .py_1();
            div()
                .id("results")
                .role(Role::ListBox)
                .aria_label("Results")
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(rows)
                .child(crate::scroll::bar(&self.scroll, window, cx))
                .into_any_element()
        };

        let browsing = self.input.read(cx).focus_lent();
        div()
            .id("picker")
            .passes_focus()
            // See `TextInput::lend_focus`.
            .when(browsing, |d| d.track_focus(&self.input.focus_handle(cx)))
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_prev))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::create_only))
            .on_action(cx.listener(Self::enter_project))
            .on_action(cx.listener(Self::leave_project))
            .on_action(cx.listener(Self::dismiss))
            .on_action(cx.listener(Self::stop_timer))
            .on_action(cx.listener(Self::show_history))
            .on_action(cx.listener(Self::show_settings))
            .on_action(cx.listener(Self::open_task))
            .on_action(cx.listener(Self::open_in_browser))
            .on_action(cx.listener(Self::import_email))
            .on_action(cx.listener(Self::pin_context))
            .on_action(cx.listener(Self::not_this))
            .capture_action(cx.listener(Self::backspace))
            .size_full()
            .flex()
            .flex_col()
            .bg(glass(theme.bg))
            .text_color(theme.text)
            .font(crate::theme::ui_font())
            .child(
                div()
                    .h(px(56.))
                    .flex_none()
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_3()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_size(px(18.))
                    .when(self.describing.is_none(), |d| d.child(search_glyph(&theme)))
                    .when(self.describing.is_none(), |d| d.children(crumb))
                    // Clip, so a long query or placeholder never runs under
                    // the tracking pill.
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .child(self.input.clone()),
                    )
                    .children(status.map(|(spoken, pill)| {
                        div().id("timer").says(spoken).flex_none().child(pill)
                    }))
                    .when(
                        self.describing.is_none()
                            && self.local_form.is_none()
                            && self.scope.is_none()
                            && can_create_local_project,
                        |d| {
                            d.child(self.local_button(
                                "New Local Project",
                                LocalForm::NewProject,
                                String::new(),
                                cx,
                            ))
                        },
                    ),
            )
            .when(self.describing.is_none() && self.local_form.is_none(), |d| {
                d.when_some(local_project, |d, (id, name)| {
                    let project = LocalItem::Project(id);
                    d.child(
                        div()
                            .flex()
                            .gap_2()
                            .px_3()
                            .py_1()
                            .child(self.local_button(
                                "Rename Project",
                                LocalForm::Rename(project),
                                name,
                                cx,
                            ))
                            .child(self.local_button(
                                "Archive Project",
                                LocalForm::Archive(project),
                                String::new(),
                                cx,
                            )),
                    )
                })
            })
            .child(list)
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
                    .bg(glass(theme.surface))
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .child(
                        div()
                            .id("status")
                            // Counts change with every letter; only notices are
                            // read out by themselves.
                            .map(|d| {
                                if self.local_notice.is_some() || self.context_notice.is_some() {
                                    d.announces(footer_status.clone())
                                } else {
                                    d.says(footer_status.clone())
                                }
                            })
                            .min_w_0()
                            .ellipsize()
                            .child(footer_status),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .gap_2()
                            .children(hints.iter().map(|h| kbd(h, &theme))),
                    ),
            )
    }
}

/// What the description prompt is about: the session that just ended.
fn describe_panel(req: &DescribeRequest, theme: &Theme) -> AnyElement {
    let detail = if req.project.is_empty() {
        format::human(req.actual_ms)
    } else {
        format!("{} · {}", req.project, format::human(req.actual_ms))
    };
    div()
        .id("finished")
        .announces(format!("Just finished {}, {detail}", req.task_name))
        .flex_1()
        .px_4()
        .py_4()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_size(px(12.)).text_color(theme.muted).child("JUST FINISHED"))
        .child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::MEDIUM)
                .ellipsize()
                .child(req.task_name.clone()),
        )
        .child(div().text_size(px(13.)).text_color(theme.muted).ellipsize().child(detail))
        .into_any_element()
}

fn initials(client: &str) -> String {
    let s: String = client.split_whitespace().filter_map(|w| w.chars().next()).take(2).collect();
    if s.is_empty() { "•".into() } else { s }
}

fn join(project: &str, client: &str) -> String {
    match (project.is_empty(), client.is_empty()) {
        (false, false) => format!("{project} · {client}"),
        (false, true) => project.to_string(),
        _ => client.to_string(),
    }
}

/// The palette's fills on macOS and in the web demo, where the window blurs what is behind it
/// (Spotlight's look): translucent, so the blur shows through. gpui strips
/// the vibrancy material's own tint, so this alpha is the whole tint; with
/// [`Theme::for_glass`] it keeps text legible over any wallpaper. Elsewhere
/// the window is opaque, so the fills are too.
fn glass(fill: gpui::Hsla) -> gpui::Hsla {
    if cfg!(any(target_os = "macos", target_family = "wasm")) { fill.opacity(GLASS) } else { fill }
}

fn input_colors(theme: &Theme) -> InputColors {
    InputColors {
        text: theme.text,
        placeholder: theme.faint,
        cursor: theme.accent,
        selection: theme.selection,
    }
}

fn kbd(label: &str, theme: &Theme) -> impl IntoElement {
    div()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(theme.kbd_bg)
        .text_size(px(11.))
        .text_color(theme.muted)
        .child(SharedString::from(label.to_string()))
}

fn pill(label: String, fg: gpui::Hsla, bg: gpui::Hsla) -> impl IntoElement {
    div()
        .flex_none()
        .max_w(px(240.))
        .truncate()
        .px_2()
        .py(px(2.))
        .rounded(px(6.))
        .bg(bg)
        .text_color(fg)
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .child(SharedString::from(label))
}

/// A magnifying glass stroked as vector paths, so no icon font or SVG is
/// needed. Divs can't rotate, so the diagonal handle has to be a path.
fn search_glyph(theme: &Theme) -> impl IntoElement {
    let color = theme.muted;
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let o = bounds.origin;
            let at = |x: f32, y: f32| point(o.x + px(x), o.y + px(y));
            // Lens: circle centred at (7.5, 7.5), radius 5.5, in an 18px box.
            let (cx, cy, r) = (7.5, 7.5, 5.5);
            let mut lens = PathBuilder::stroke(px(2.));
            lens.move_to(at(cx + r, cy));
            lens.arc_to(point(px(r), px(r)), px(0.), false, true, at(cx - r, cy));
            lens.arc_to(point(px(r), px(r)), px(0.), false, true, at(cx + r, cy));
            lens.close();
            if let Ok(path) = lens.build() {
                window.paint_path(path, color);
            }
            // Handle: from the lens edge at 45° out to the bottom-right corner.
            let edge = r * std::f32::consts::FRAC_1_SQRT_2;
            let mut handle = PathBuilder::stroke(px(2.));
            handle.move_to(at(cx + edge, cy + edge));
            handle.line_to(at(16., 16.));
            if let Ok(path) = handle.build() {
                window.paint_path(path, color);
            }
        },
    )
    .flex_none()
    .size(px(18.))
}
