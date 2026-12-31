//! Task window: a task's comments, a composer, and finishing the task.
//!
//! Opened with ⌘I from the palette (the selected task, else the running one)
//! or `T` in Review Time. Keyboard:
//!
//! * type a comment (↵ = new line) · ⌘↵ post · ⌘⇧↵ post, complete the task
//!   and stop its timer, all at once (also works with an empty comment)
//! * ⌘O attach files (or drop them on the window) · ⌘⌫ remove the last one
//! * ⌘E improve the wording with AI (⌘Z restores your text) · ⌘R reload
//! * esc / ⌘W close
//!
//! Quarter is not a project-management client: no editing of other people's
//! comments, assignees or task fields — just what closes the loop on the
//! work being timed.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, Entity, ExternalPaths, FocusHandle, Focusable, FontWeight, Hsla,
    PathPromptOptions, ScrollHandle, Subscription, Window, actions, div, prelude::*, px,
};
use quarter_ai::{Message, Request};
use quarter_core::{Attachment, Comment, Provider, TaskId, TimerState, format};
use quarter_platform::utc_offset_secs;

use crate::model::AppModel;
use crate::sync::off_thread;
use crate::text_input::{InputColors, TextInput};
use crate::theme::{Ellipsize, Theme};

actions!(
    task_view,
    [Close, Post, PostAndComplete, Attach, RemoveAttachment, Improve, RestoreText, Reload]
);

pub(crate) const CONTEXT: &str = "TaskView";
/// Largest file accepted as an attachment.
pub const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;

/// Reads files to upload. Fails on the first unreadable or oversized one.
pub fn read_attachments(paths: &[PathBuf]) -> Result<Vec<Attachment>, String> {
    paths
        .iter()
        .map(|p| {
            let name = p.file_name().map_or("file".into(), |n| n.to_string_lossy().into_owned());
            let size = std::fs::metadata(p).map_err(|e| format!("{name}: {e}"))?.len();
            if size > MAX_FILE_BYTES {
                return Err(format!("{name} is larger than {} MB", MAX_FILE_BYTES >> 20));
            }
            let bytes = std::fs::read(p).map_err(|e| format!("{name}: {e}"))?;
            Ok(Attachment { name, bytes })
        })
        .collect()
}

pub fn input_colors(theme: &Theme) -> InputColors {
    InputColors {
        text: theme.text,
        placeholder: theme.faint,
        cursor: theme.accent,
        selection: theme.selection,
    }
}

/// Small keyboard-hint chip, as in the other windows' footers.
pub fn kbd(text: &str, theme: &Theme) -> AnyElement {
    div()
        .flex_none()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(theme.kbd_bg)
        .text_size(px(11.))
        .text_color(theme.muted)
        .child(text.to_string())
        .into_any_element()
}

fn centered(text: &str, color: Hsla) -> AnyElement {
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .items_center()
        .justify_center()
        .px_6()
        .text_color(color)
        .child(text.to_string())
        .into_any_element()
}

enum Comments {
    Loading,
    Loaded(Vec<Comment>),
    Failed(String),
}

pub struct TaskView {
    model: Entity<AppModel>,
    task: TaskId,
    name: String,
    project: String,
    comments: Comments,
    composer: Entity<TextInput>,
    files: Vec<PathBuf>,
    /// The text before an AI rewrite (⌘Z restores it).
    before_rewrite: Option<String>,
    busy: Option<&'static str>,
    /// (text, is_error)
    message: Option<(String, bool)>,
    scroll: ScrollHandle,
    /// Bumped per comment load; stale results (another task) are dropped.
    load_epoch: u64,
    theme: Theme,
    _subscriptions: Vec<Subscription>,
}

impl TaskView {
    pub fn new(
        model: Entity<AppModel>,
        task: TaskId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let theme = Theme::for_appearance(window.appearance());
        let composer = cx.new(|cx| {
            TextInput::new("Write a comment…", input_colors(&theme), cx)
                .multiline()
                .labelled("Comment")
        });
        composer.focus_handle(cx).focus(window, cx);
        let (name, project) = model.read(cx).task_label(task);
        let release_model = model.clone();
        let subscriptions = vec![
            cx.observe(&model, |_, _, cx| cx.notify()),
            cx.observe_window_appearance(window, |this, window, cx| {
                this.theme = Theme::for_appearance(window.appearance());
                let colors = input_colors(&this.theme);
                this.composer.update(cx, |i, cx| {
                    i.colors = colors;
                    cx.notify();
                });
                cx.notify();
            }),
            cx.on_release(move |_, cx| {
                release_model.update(cx, |m, cx| m.task_window_closed(cx));
            }),
        ];
        let mut this = Self {
            model,
            task,
            name,
            project,
            comments: Comments::Loading,
            composer,
            files: Vec::new(),
            before_rewrite: None,
            busy: None,
            message: None,
            scroll: ScrollHandle::new(),
            load_epoch: 0,
            theme,
            _subscriptions: subscriptions,
        };
        this.load(cx);
        this
    }

    /// Shows another task in this window (the composer is cleared).
    pub fn switch_task(&mut self, task: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        if task == self.task || self.busy.is_some() {
            return;
        }
        let (name, project) = self.model.read(cx).task_label(task);
        window.set_window_title(&name);
        self.task = task;
        self.name = name;
        self.project = project;
        self.clear_composer(cx);
        self.message = None;
        self.busy = None;
        self.load(cx);
    }

    fn remote(&self, cx: &App) -> Result<(Arc<dyn Provider>, String), String> {
        let model = self.model.read(cx);
        let provider = model
            .provider()
            .ok_or_else(|| format!("Set up a provider in {}", crate::keymap::settings_token()))?;
        let remote = model
            .remote_task_id(self.task)
            .ok_or("This task hasn't been created in the provider yet. Try again after it syncs")?;
        Ok((provider, remote))
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let (provider, remote) = match self.remote(cx) {
            Ok(r) => r,
            Err(e) => {
                self.comments = Comments::Failed(e);
                return;
            }
        };
        self.comments = Comments::Loading;
        self.load_epoch += 1;
        let epoch = self.load_epoch;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = off_thread(move || provider.task_comments(&remote)).await;
            let _ = this.update(cx, |this, cx| {
                if this.load_epoch != epoch {
                    return;
                }
                this.comments = match result {
                    Some(Ok(c)) => Comments::Loaded(c),
                    Some(Err(e)) => Comments::Failed(e.to_string()),
                    None => Comments::Failed("could not start a thread".into()),
                };
                this.scroll.scroll_to_bottom();
                cx.notify();
            });
        })
        .detach();
    }

    fn reload(&mut self, _: &Reload, _: &mut Window, cx: &mut Context<Self>) {
        self.load(cx);
    }

    fn close(&mut self, _: &Close, window: &mut Window, _: &mut Context<Self>) {
        window.remove_window();
    }

    fn post(&mut self, _: &Post, _: &mut Window, cx: &mut Context<Self>) {
        self.submit(false, cx);
    }

    fn post_and_complete(&mut self, _: &PostAndComplete, _: &mut Window, cx: &mut Context<Self>) {
        self.submit(true, cx);
    }

    /// Posts the comment (if any) and, with `complete`, completes the task
    /// and stops its timer. Nothing local changes unless the provider agreed.
    fn submit(&mut self, complete: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let text = self.composer.read(cx).text().trim().to_string();
        if text.is_empty() && self.files.is_empty() && !complete {
            self.message = Some(("Write a comment or attach a file first".into(), true));
            cx.notify();
            return;
        }
        let (provider, remote) = match self.remote(cx) {
            Ok(r) => r,
            Err(e) => {
                self.message = Some((e, true));
                cx.notify();
                return;
            }
        };
        let paths = self.files.clone();
        let task = self.task;
        self.busy = Some(if complete { "Completing…" } else { "Posting…" });
        self.message = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = off_thread(move || -> Result<bool, String> {
                let files = read_attachments(&paths)?;
                let commented = !text.is_empty() || !files.is_empty();
                if commented {
                    provider.post_comment(&remote, &text, &files).map_err(|e| e.to_string())?;
                }
                if complete {
                    provider.complete_task(&remote).map_err(|e| {
                        if commented { format!("{POSTED_BUT}{e}") } else { e.to_string() }
                    })?;
                }
                Ok(commented)
            })
            .await
            .unwrap_or_else(|| Err("could not start a thread".into()));
            let _ = this.update(cx, |this, cx| this.finish_submit(task, complete, result, cx));
        })
        .detach();
    }

    fn finish_submit(
        &mut self,
        task: TaskId,
        complete: bool,
        result: Result<bool, String>,
        cx: &mut Context<Self>,
    ) {
        self.busy = None;
        match result {
            Ok(commented) => {
                if commented {
                    self.clear_composer(cx);
                }
                let msg = if complete {
                    let stopped = self.model.update(cx, |m, cx| m.task_completed(task, cx));
                    match (commented, stopped) {
                        (true, true) => "Posted, completed, timer stopped",
                        (true, false) => "Posted and completed",
                        (false, true) => "Completed, timer stopped",
                        (false, false) => "Completed",
                    }
                } else {
                    "Posted"
                };
                self.message = Some((msg.into(), false));
                self.load(cx);
            }
            Err(e) => {
                // The comment went through but completing failed: don't
                // leave it in the composer to be posted twice.
                if e.starts_with(POSTED_BUT) {
                    self.clear_composer(cx);
                    self.load(cx);
                }
                self.message = Some((e, true));
            }
        }
        cx.notify();
    }

    fn clear_composer(&mut self, cx: &mut Context<Self>) {
        self.composer.update(cx, |i, cx| i.set_text("", cx));
        self.files.clear();
        self.before_rewrite = None;
    }

    fn attach(&mut self, _: &Attach, _: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                let _ = this.update(cx, |this, cx| this.add_files(paths, cx));
            }
        })
        .detach();
    }

    fn add_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        for p in paths.into_iter().filter(|p| p.is_file()) {
            if !self.files.contains(&p) {
                self.files.push(p);
            }
        }
        cx.notify();
    }

    fn remove_attachment(&mut self, _: &RemoveAttachment, _: &mut Window, cx: &mut Context<Self>) {
        self.files.pop();
        cx.notify();
    }

    /// ⌘E: rewrites the comment with AI, keeping the original for ⌘Z.
    fn improve(&mut self, _: &Improve, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).text().trim().to_string();
        let Some(ai) = self.model.read(cx).ai() else {
            self.message = Some((
                format!("Turn on AI in {} to improve wording", crate::keymap::settings_token()),
                true,
            ));
            cx.notify();
            return;
        };
        if text.is_empty() || self.busy.is_some() {
            return;
        }
        let request = Request {
            instructions: format!(
                "Rewrite the user's comment on the task \"{}\" so it is clear, concise and \
                 professional. Keep the meaning, facts, names, numbers and the author's voice; \
                 fix spelling and grammar; keep line breaks for lists. Do not add information. \
                 Reply with the rewritten comment only.",
                self.name
            ),
            messages: vec![Message::user(text.clone())],
            schema: None,
        };
        self.busy = Some("Improving…");
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = crate::ai::run_text(ai, request).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                this.message = Some(match result {
                    Ok(new) if !new.trim().is_empty() => {
                        this.before_rewrite = Some(text);
                        this.composer.update(cx, |i, cx| i.set_text(new.trim(), cx));
                        let undo =
                            crate::keymap::token("task.restore", ", ", " restores your text");
                        (format!("Rewritten{undo}"), false)
                    }
                    Ok(_) => ("The AI returned nothing".into(), true),
                    Err(e) => (e.to_string(), true),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn restore_text(&mut self, _: &RestoreText, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.before_rewrite.take() {
            self.composer.update(cx, |i, cx| i.set_text(&text, cx));
            self.message = None;
            cx.notify();
        }
    }

    fn render_comment(&self, c: &Comment, cx: &App) -> AnyElement {
        let theme = &self.theme;
        let when = if c.posted_at > 0 {
            let off = utc_offset_secs(c.posted_at);
            format!(
                "{} {}",
                format::local_date(c.posted_at, off),
                self.model.read(cx).settings.time(c.posted_at)
            )
        } else {
            String::new()
        };
        let author = if c.author.is_empty() { "Someone".to_string() } else { c.author.clone() };
        div()
            .px_4()
            .py_2()
            .flex()
            .flex_col()
            .gap_1()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .text_size(px(11.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(author))
                    .child(div().text_color(theme.faint).child(when)),
            )
            .children(c.body.lines().map(|l| div().min_h(px(16.)).child(l.to_string())))
            .when(!c.files.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.muted)
                        .child(format!("📎 {}", c.files.join(", "))),
                )
            })
            .into_any_element()
    }
}

const POSTED_BUT: &str = "Comment posted, but completing failed: ";

impl Focusable for TaskView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.focus_handle(cx)
    }
}

impl Render for TaskView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let model = self.model.read(cx);
        let running_here =
            matches!(model.state(), TimerState::Running(a) if a.task_id == self.task);
        let ai_on = model.ai().is_some();
        let body: AnyElement = match &self.comments {
            Comments::Loading => centered("Loading comments…", theme.muted),
            Comments::Failed(e) => centered(&crate::keymap::resolve(e, cx), theme.danger),
            Comments::Loaded(c) if c.is_empty() => centered("No comments yet", theme.faint),
            Comments::Loaded(c) => {
                let list = div()
                    .id("comments")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .flex()
                    .flex_col()
                    .children(c.iter().map(|c| self.render_comment(c, cx)));
                crate::scroll::with_bar(list, &self.scroll, window, cx).into_any_element()
            }
        };
        let focused = self.composer.focus_handle(cx).is_focused(window);
        let (status, status_color) = match (&self.busy, &self.message) {
            (Some(b), _) => (b.to_string(), theme.muted),
            (None, Some((m, true))) => (crate::keymap::resolve(m, cx), theme.danger),
            (None, Some((m, false))) => (crate::keymap::resolve(m, cx), theme.muted),
            (None, None) if running_here => ("Timer running on this task".into(), theme.tracking),
            (None, None) => (String::new(), theme.muted),
        };
        let complete_text = if running_here { "Post, complete & stop" } else { "Complete" };
        let key = |id: &str, text: &str| crate::keymap::hint(id, text, cx);
        let hints: Vec<String> = [
            key("task.post", "Post"),
            key("task.post_complete", complete_text),
            key("task.attach", "Attach"),
            ai_on.then(|| key("task.improve", "Improve")).flatten(),
        ]
        .into_iter()
        .flatten()
        .collect();
        let files: Vec<String> = self
            .files
            .iter()
            .map(|p| p.file_name().map_or("file".into(), |n| n.to_string_lossy().into_owned()))
            .collect();

        div()
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::close))
            .on_action(cx.listener(Self::post))
            .on_action(cx.listener(Self::post_and_complete))
            .on_action(cx.listener(Self::attach))
            .on_action(cx.listener(Self::remove_attachment))
            .on_action(cx.listener(Self::improve))
            .on_action(cx.listener(Self::restore_text))
            .on_action(cx.listener(Self::reload))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.add_files(paths.paths().to_vec(), cx);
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
                    .pr_4()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .min_w_0()
                            .ellipsize()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.name.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(theme.muted)
                            .child(self.project.clone()),
                    ),
            )
            .child(body)
            .child(
                div()
                    .flex_none()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .child(
                        div()
                            .id("composer")
                            .max_h(px(220.))
                            .overflow_y_scroll()
                            .px_2()
                            .py_1()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(if focused { theme.accent } else { theme.border })
                            .bg(theme.bg)
                            .child(self.composer.clone()),
                    )
                    .when(!files.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_1()
                                .text_size(px(12.))
                                .children(files.into_iter().map(|name| {
                                    div()
                                        .px_2()
                                        .rounded(px(4.))
                                        .bg(theme.kbd_bg)
                                        .text_color(theme.muted)
                                        .child(format!("📎 {name}"))
                                }))
                                .children(
                                    crate::keymap::hint(
                                        "task.remove_attachment",
                                        "remove last",
                                        cx,
                                    )
                                    .map(|t| div().text_color(theme.faint).child(t)),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .text_size(px(12.))
                            .child(
                                div().min_w_0().ellipsize().text_color(status_color).child(status),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .gap_1()
                                    .children(hints.iter().map(|h| kbd(h, &theme))),
                            ),
                    ),
            )
    }
}

impl AppModel {
    pub fn remote_task_id(&self, task: TaskId) -> Option<String> {
        self.store.task_remote_id(task).ok().flatten()
    }

    pub fn provider(&self) -> Option<Arc<dyn Provider>> {
        self.provider.clone()
    }

    /// After the provider completed a task: stop its timer if it runs, and
    /// hide it from the picker. Returns whether a timer was stopped.
    pub fn task_completed(&mut self, task: TaskId, cx: &mut Context<Self>) -> bool {
        let running = matches!(self.state(), TimerState::Running(a) if a.task_id == task);
        if running {
            self.stop(cx);
        }
        let _ = self.store.deactivate_task(task);
        self.reload_catalog();
        cx.notify();
        running
    }

    /// The task ⌘I should open: the given one, else the running one.
    pub fn task_for_window(&self, preferred: Option<TaskId>) -> Option<TaskId> {
        preferred
            .or(match self.state() {
                TimerState::Running(a) => Some(a.task_id),
                _ => None,
            })
            .filter(|id| !self.is_local_task(*id))
    }
}
