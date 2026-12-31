//! Text input: single-line by default, or wrapping multi-line
//! ([`TextInput::multiline`]: ↵ inserts a line break, ↑/↓ move between lines).
//!
//! GPUI ships no text-input widget; Zed's editor is far too heavy to embed.
//! This is a trimmed adaptation of GPUI's own `examples/input.rs` (Apache-2.0):
//! IME composition via `EntityInputHandler`, keyboard editing and selection,
//! mouse click/drag selection (double-click selects a word, triple-click all),
//! clipboard, undo and redo, and its text and caret for VoiceOver. Cursor movement uses `char` boundaries rather than grapheme clusters (adequate for a search box,
//! avoids an extra dependency).

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, DispatchPhase, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    GlobalElementId, Hsla, KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PaintQuad, Pixels, Role, ShapedLine, SharedString, Style, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window, WrappedLine, accesskit, actions, div, fill, point,
    prelude::*, px, relative, size,
};

actions!(
    text_input,
    [
        Backspace,
        Delete,
        DeleteWordLeft,
        DeleteToStart,
        Left,
        Right,
        Home,
        End,
        SelectAll,
        Paste,
        Copy,
        Cut,
        Newline,
        Up,
        Down,
        WordLeft,
        WordRight,
        SelectLeft,
        SelectRight,
        SelectWordLeft,
        SelectWordRight,
        SelectHome,
        SelectEnd,
        SelectUp,
        SelectDown,
        DocStart,
        DocEnd,
        SelectDocStart,
        SelectDocEnd,
        Undo,
        Redo
    ]
);

const CONTEXT: &str = "TextInput";
const MULTILINE_CONTEXT: &str = "MultilineInput";
/// Visible lines of an empty multi-line input.
const MIN_LINES: usize = 3;
const MASK: char = '•';
/// Undo steps kept per input.
const MAX_UNDO: usize = 200;

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, Some(CONTEXT)),
        KeyBinding::new("delete", Delete, Some(CONTEXT)),
        KeyBinding::new("alt-backspace", DeleteWordLeft, Some(CONTEXT)),
        KeyBinding::new("cmd-backspace", DeleteToStart, Some(CONTEXT)),
        KeyBinding::new("left", Left, Some(CONTEXT)),
        KeyBinding::new("right", Right, Some(CONTEXT)),
        KeyBinding::new("cmd-left", Home, Some(CONTEXT)),
        KeyBinding::new("cmd-right", End, Some(CONTEXT)),
        KeyBinding::new("home", Home, Some(CONTEXT)),
        KeyBinding::new("end", End, Some(CONTEXT)),
        KeyBinding::new("ctrl-a", Home, Some(CONTEXT)),
        KeyBinding::new("ctrl-e", End, Some(CONTEXT)),
        KeyBinding::new("alt-left", WordLeft, Some(CONTEXT)),
        KeyBinding::new("alt-right", WordRight, Some(CONTEXT)),
        KeyBinding::new("shift-left", SelectLeft, Some(CONTEXT)),
        KeyBinding::new("shift-right", SelectRight, Some(CONTEXT)),
        KeyBinding::new("alt-shift-left", SelectWordLeft, Some(CONTEXT)),
        KeyBinding::new("alt-shift-right", SelectWordRight, Some(CONTEXT)),
        KeyBinding::new("cmd-shift-left", SelectHome, Some(CONTEXT)),
        KeyBinding::new("cmd-shift-right", SelectEnd, Some(CONTEXT)),
        KeyBinding::new("shift-home", SelectHome, Some(CONTEXT)),
        KeyBinding::new("shift-end", SelectEnd, Some(CONTEXT)),
        KeyBinding::new("cmd-a", SelectAll, Some(CONTEXT)),
        KeyBinding::new("cmd-v", Paste, Some(CONTEXT)),
        KeyBinding::new("cmd-c", Copy, Some(CONTEXT)),
        KeyBinding::new("cmd-x", Cut, Some(CONTEXT)),
        KeyBinding::new("cmd-z", Undo, Some(CONTEXT)),
        KeyBinding::new("cmd-shift-z", Redo, Some(CONTEXT)),
        KeyBinding::new("enter", Newline, Some(MULTILINE_CONTEXT)),
        KeyBinding::new("shift-enter", Newline, Some(MULTILINE_CONTEXT)),
        KeyBinding::new("up", Up, Some(MULTILINE_CONTEXT)),
        KeyBinding::new("down", Down, Some(MULTILINE_CONTEXT)),
        KeyBinding::new("shift-up", SelectUp, Some(MULTILINE_CONTEXT)),
        KeyBinding::new("shift-down", SelectDown, Some(MULTILINE_CONTEXT)),
        KeyBinding::new("cmd-up", DocStart, Some(MULTILINE_CONTEXT)),
        KeyBinding::new("cmd-down", DocEnd, Some(MULTILINE_CONTEXT)),
        KeyBinding::new("cmd-shift-up", SelectDocStart, Some(MULTILINE_CONTEXT)),
        KeyBinding::new("cmd-shift-down", SelectDocEnd, Some(MULTILINE_CONTEXT)),
    ]);
}

/// The text and selection before or after an edit.
#[derive(Clone)]
struct Snapshot {
    content: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
}

/// Edits that merge with the one before them into a single undo step.
#[derive(Clone, Copy, PartialEq)]
enum Run {
    Typing,
    Erasing,
}

#[derive(Default)]
struct UndoHistory {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The run the last edit belongs to, and where it left the caret. Typing
    /// elsewhere starts a new step.
    run: Option<(Run, usize)>,
}

/// Emitted whenever the text content changes.
pub struct InputChanged;

pub struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    /// What VoiceOver calls the field; the placeholder when there is none.
    label: Option<SharedString>,
    selected_range: Range<usize>,
    /// The cursor is at `selected_range.start` (selection grew leftwards).
    selection_reversed: bool,
    /// A left-button drag that started in this input is in progress.
    is_selecting: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    /// Single-line: how far the text is scrolled left to keep the caret visible.
    scroll_x: Pixels,
    pub colors: InputColors,
    /// Show `•` instead of the text (API keys). Copy/cut are disabled.
    pub masked: bool,
    /// Wraps, keeps line breaks, and grows with its content.
    pub multiline: bool,
    /// VoiceOver calls it a search field.
    search: bool,
    /// See [`Self::lend_focus`].
    lent: bool,
    /// Multi-line layout of the last frame: (byte start, paragraph, y).
    last_lines: Vec<(usize, WrappedLine, Pixels)>,
    /// Height the content needed in the last frame (multi-line).
    content_height: Option<Pixels>,
    /// Line height the last frame was laid out with. Event handlers run
    /// outside the element's text style, so `window.line_height()` there is
    /// the root style's and would not match the painted lines.
    line_height: Option<Pixels>,
    history: UndoHistory,
}

#[derive(Clone, Copy)]
pub struct InputColors {
    pub text: Hsla,
    pub placeholder: Hsla,
    pub cursor: Hsla,
    pub selection: Hsla,
}

impl EventEmitter<InputChanged> for TextInput {}

impl TextInput {
    pub fn new(
        placeholder: impl Into<SharedString>,
        colors: InputColors,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content: SharedString::default(),
            placeholder: placeholder.into(),
            label: None,
            selected_range: 0..0,
            selection_reversed: false,
            is_selecting: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            scroll_x: px(0.),
            colors,
            masked: false,
            multiline: false,
            search: false,
            lent: false,
            last_lines: Vec::new(),
            content_height: None,
            line_height: None,
            history: UndoHistory::default(),
        }
    }

    pub fn multiline(mut self) -> Self {
        self.multiline = true;
        self
    }

    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    pub fn search(mut self) -> Self {
        self.search = true;
        self
    }

    /// Names the field for VoiceOver, like the label drawn next to it.
    pub fn labelled(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// For a list picked from with the arrow keys while the keyboard stays
    /// here: until the caret moves again, this field no longer says it is
    /// focused, so that a row can (`aria_active_descendant`). Otherwise
    /// VoiceOver takes the arrows for the caret's and reads this field's text,
    /// "new line" when it is empty. An ancestor has to track this field's focus
    /// handle while [`Self::focus_lent`].
    pub fn lend_focus(&mut self, cx: &mut Context<Self>) {
        self.lent = true;
        cx.notify();
    }

    /// Ends [`Self::lend_focus`] without an edit, when the keyboard leaves the
    /// field or the list changes.
    pub fn reclaim_focus(&mut self, cx: &mut Context<Self>) {
        if self.lent {
            self.lent = false;
            cx.notify();
        }
    }

    pub fn focus_lent(&self) -> bool {
        self.lent
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    /// Replaces the whole text and puts the cursor at the end. Starts a new
    /// undo history: ⌘Z only takes back what the person did.
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.history = UndoHistory::default();
        if self.content.as_ref() != text {
            self.marked_range = None;
            self.set_content(text.to_string(), text.len(), cx);
        }
    }

    /// Replaces the whole text for the person, as one step ⌘Z takes back.
    pub fn replace_all(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.content.as_ref() != text {
            self.replace_range(0..self.content.len(), text, cx);
        }
    }

    /// Selects all of it, so that typing replaces it.
    pub fn select_text(&mut self, cx: &mut Context<Self>) {
        self.selected_range = 0..self.content.len();
        self.selection_reversed = false;
        cx.notify();
    }

    /// Text put in by VoiceOver or dictation: kept to one line like a paste.
    fn set_spoken_value(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.multiline {
            self.replace_all(text, cx);
        } else {
            self.replace_all(&text.replace(['\r', '\n'], " "), cx);
        }
    }

    pub fn set_placeholder(
        &mut self,
        placeholder: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.placeholder = placeholder.into();
        cx.notify();
    }

    /// Byte offset in the displayed string for a byte offset in `content`.
    fn display_offset(&self, offset: usize) -> usize {
        if self.masked { self.content[..offset].chars().count() * MASK.len_utf8() } else { offset }
    }

    /// Inverse of [`Self::display_offset`].
    fn content_offset(&self, display: usize) -> usize {
        if !self.masked {
            return display;
        }
        let chars = display / MASK.len_utf8();
        self.content.char_indices().nth(chars).map_or(self.content.len(), |(i, _)| i)
    }

    fn set_content(&mut self, content: String, cursor: usize, cx: &mut Context<Self>) {
        self.content = content.into();
        self.selected_range = cursor..cursor;
        self.lent = false;
        self.selection_reversed = false;
        cx.emit(InputChanged);
        cx.notify();
    }

    fn replace_range(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        // Ends an IME composition; its step was recorded when it began.
        let composing = self.marked_range.is_some();
        let run = if composing { None } else { self.run_of(&range, text) };
        if !composing && !(range.is_empty() && text.is_empty()) {
            self.record(run);
        }
        let content =
            format!("{}{}{}", &self.content[..range.start], text, &self.content[range.end..]);
        self.marked_range = None;
        let caret = range.start + text.len();
        self.set_content(content, caret, cx);
        self.history.run = run.map(|run| (run, caret));
    }

    /// The run an edit starts or joins: one typed or erased character.
    fn run_of(&self, range: &Range<usize>, text: &str) -> Option<Run> {
        let one = |s: &str| s.chars().count() == 1 && s != "\n";
        if one(text) {
            Some(Run::Typing)
        } else if text.is_empty()
            && self.selected_range.is_empty()
            && one(&self.content[range.clone()])
        {
            Some(Run::Erasing)
        } else {
            None
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            content: self.content.clone(),
            selected_range: self.selected_range.clone(),
            selection_reversed: self.selection_reversed,
        }
    }

    /// Saves the state before an edit, unless it continues the last step.
    /// Typing starts a step per word. Never for masked inputs: an API key
    /// should not linger in a history.
    fn record(&mut self, run: Option<Run>) {
        if self.masked {
            return;
        }
        self.history.redo.clear();
        let caret = self.selected_range.start;
        let new_word = run == Some(Run::Typing)
            && self.content[..caret].chars().next_back().is_some_and(char::is_whitespace);
        let joins = run.is_some() && self.history.run == run.map(|r| (r, caret));
        if joins && self.selected_range.is_empty() && !new_word {
            return;
        }
        if self.history.undo.len() == MAX_UNDO {
            self.history.undo.remove(0);
        }
        let before = self.snapshot();
        self.history.undo.push(before);
    }

    fn restore(&mut self, to: Snapshot, cx: &mut Context<Self>) {
        self.lent = false;
        self.content = to.content;
        self.selected_range = to.selected_range;
        self.selection_reversed = to.selection_reversed;
        self.marked_range = None;
        self.history.run = None;
        cx.emit(InputChanged);
        cx.notify();
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        while let Some(before) = self.history.undo.pop() {
            // A cancelled IME composition leaves a step that changes nothing.
            if before.content != self.content {
                let now = self.snapshot();
                self.history.redo.push(now);
                self.restore(before, cx);
                return;
            }
        }
        // Nothing typed to take back: the window may have its own ⌘Z.
        cx.propagate();
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        match self.history.redo.pop() {
            Some(after) => {
                let now = self.snapshot();
                self.history.undo.push(now);
                self.restore(after, cx);
            }
            None => cx.propagate(),
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.lent = false;
        self.selection_reversed = false;
        cx.notify();
    }

    /// The end of the selection that moves (where the caret is).
    fn cursor_offset(&self) -> usize {
        if self.selection_reversed { self.selected_range.start } else { self.selected_range.end }
    }

    /// Moves the caret to `offset`, keeping the selection's anchor.
    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.lent = false;
        if self.selection_reversed {
            self.selected_range.start = offset;
        } else {
            self.selected_range.end = offset;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        cx.notify();
    }

    fn prev_word(&self, offset: usize) -> usize {
        prev_word(&self.content, offset)
    }

    fn next_word(&self, offset: usize) -> usize {
        next_word(&self.content, offset)
    }

    fn word_range(&self, offset: usize) -> Range<usize> {
        word_range(&self.content, offset)
    }

    /// The line height of the last painted frame.
    fn lh(&self, window: &Window) -> Pixels {
        self.line_height.unwrap_or_else(|| window.line_height())
    }

    /// Byte offset under a window position, from the last frame's layout.
    fn index_for_mouse(&self, position: gpui::Point<Pixels>, lh: Pixels) -> usize {
        let Some(bounds) = self.last_bounds else { return 0 };
        if self.content.is_empty() || position.y < bounds.top() {
            return 0;
        }
        let mut local = position - bounds.origin;
        if self.multiline {
            return self.index_at(local, lh).unwrap_or(0);
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        local.x += self.scroll_x;
        self.last_layout
            .as_ref()
            .map_or(0, |line| self.content_offset(closest_index_for_x(line, local.x)))
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.lent = false;
        window.focus(&self.focus_handle, cx);
        let ix = self.index_for_mouse(event.position, self.lh(window));
        match event.click_count {
            2 if !self.masked => {
                self.selected_range = self.word_range(ix);
                self.selection_reversed = false;
                cx.notify();
            }
            n if n >= 3 => {
                self.selected_range = 0..self.content.len();
                self.selection_reversed = false;
                cx.notify();
            }
            _ => {
                self.is_selecting = true;
                if event.modifiers.shift {
                    self.select_to(ix, cx);
                } else {
                    self.move_to(ix, cx);
                }
            }
        }
    }

    fn on_mouse_drag(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_selecting {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.is_selecting = false;
            return;
        }
        let ix = self.index_for_mouse(event.position, self.lh(window));
        if ix != self.cursor_offset() {
            self.select_to(ix, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn prev_boundary(&self, offset: usize) -> usize {
        self.content[..offset].char_indices().next_back().map_or(0, |(i, _)| i)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content[offset..].chars().next().map_or(offset, |c| offset + c.len_utf8())
    }

    fn backspace(&mut self, _: &Backspace, _: &mut Window, cx: &mut Context<Self>) {
        let mut range = self.selected_range.clone();
        if range.is_empty() {
            range.start = self.prev_boundary(range.start);
        }
        self.replace_range(range, "", cx);
    }

    fn delete(&mut self, _: &Delete, _: &mut Window, cx: &mut Context<Self>) {
        let mut range = self.selected_range.clone();
        if range.is_empty() {
            range.end = self.next_boundary(range.end);
        }
        self.replace_range(range, "", cx);
    }

    fn delete_word_left(&mut self, _: &DeleteWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            self.replace_range(self.selected_range.clone(), "", cx);
            return;
        }
        let end = self.selected_range.end;
        let before = self.content[..end].trim_end();
        let start = before.rfind(char::is_whitespace).map_or(0, |i| i + 1);
        self.replace_range(start..end, "", cx);
    }

    fn delete_to_start(&mut self, _: &DeleteToStart, _: &mut Window, cx: &mut Context<Self>) {
        self.replace_range(0..self.selected_range.end, "", cx);
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        let r = &self.selected_range;
        let to = if r.is_empty() { self.prev_boundary(r.start) } else { r.start };
        self.move_to(to, cx);
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        let r = &self.selected_range;
        let to = if r.is_empty() { self.next_boundary(r.end) } else { r.end };
        self.move_to(to, cx);
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.line_edge(-1., window), cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.line_edge(1., window), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.lent = false;
        self.selected_range = 0..self.content.len();
        self.selection_reversed = false;
        cx.notify();
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        match cx.read_from_clipboard().and_then(|item| item.text()) {
            Some(text) => self.insert_pasted(&text, cx),
            // The web platform cannot read the clipboard synchronously.
            // Leaving the keystroke unhandled lets the browser fire its own
            // paste event, which arrives through `EntityInputHandler::paste`.
            None => cx.propagate(),
        }
    }

    fn insert_pasted(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = if self.multiline {
            text.replace("\r\n", "\n")
        } else {
            text.replace(['\r', '\n'], " ")
        };
        let range = self.marked_range.clone().unwrap_or(self.selected_range.clone());
        self.replace_range(range, &text, cx);
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() && !self.masked {
            let text = self.content[self.selected_range.clone()].to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn cut(&mut self, _: &Cut, w: &mut Window, cx: &mut Context<Self>) {
        if self.masked {
            return;
        }
        self.copy(&Copy, w, cx);
        self.replace_range(self.selected_range.clone(), "", cx);
    }

    fn newline(&mut self, _: &Newline, _: &mut Window, cx: &mut Context<Self>) {
        if self.multiline {
            self.replace_range(self.selected_range.clone(), "\n", cx);
        }
    }

    fn up(&mut self, _: &Up, window: &mut Window, cx: &mut Context<Self>) {
        self.vertical(-1., false, window, cx);
    }

    fn down(&mut self, _: &Down, window: &mut Window, cx: &mut Context<Self>) {
        self.vertical(1., false, window, cx);
    }

    /// Moves the cursor one visual line up or down.
    fn vertical(&mut self, dir: f32, select: bool, window: &Window, cx: &mut Context<Self>) {
        let lh = self.lh(window);
        let Some(pos) = self.position_for(self.cursor_offset(), lh) else { return };
        let target = point(pos.x, pos.y + lh * dir + lh / 2.);
        let to = if target.y < px(0.) {
            0
        } else {
            self.index_at(target, lh).unwrap_or(self.content.len())
        };
        if select { self.select_to(to, cx) } else { self.move_to(to, cx) }
    }

    /// Start (`dir < 0`) or end of the visual line holding the caret; the
    /// whole text for a single-line input.
    fn line_edge(&self, dir: f32, window: &Window) -> usize {
        let whole = if dir < 0. { 0 } else { self.content.len() };
        if !self.multiline {
            return whole;
        }
        let lh = self.lh(window);
        let Some(pos) = self.position_for(self.cursor_offset(), lh) else { return whole };
        let x = if dir < 0. { px(0.) } else { px(f32::MAX / 4.) };
        self.index_at(point(x, pos.y + lh / 2.), lh).unwrap_or(whole)
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.prev_word(self.selected_range.start), cx);
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.next_word(self.selected_range.end), cx);
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.prev_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.prev_word(self.cursor_offset()), cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_word(self.cursor_offset()), cx);
    }

    fn select_home(&mut self, _: &SelectHome, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.line_edge(-1., window), cx);
    }

    fn select_end(&mut self, _: &SelectEnd, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.line_edge(1., window), cx);
    }

    fn select_up(&mut self, _: &SelectUp, window: &mut Window, cx: &mut Context<Self>) {
        self.vertical(-1., true, window, cx);
    }

    fn select_down(&mut self, _: &SelectDown, window: &mut Window, cx: &mut Context<Self>) {
        self.vertical(1., true, window, cx);
    }

    fn doc_start(&mut self, _: &DocStart, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn doc_end(&mut self, _: &DocEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), cx);
    }

    fn select_doc_start(&mut self, _: &SelectDocStart, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(0, cx);
    }

    fn select_doc_end(&mut self, _: &SelectDocEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.content.len(), cx);
    }

    /// Position (relative to the input's origin) of a byte offset, from the
    /// last multi-line layout.
    fn position_for(&self, offset: usize, lh: Pixels) -> Option<gpui::Point<Pixels>> {
        let (start, line, y) =
            self.last_lines.iter().rev().find(|(start, _, _)| *start <= offset)?;
        let p = line.position_for_index((offset - start).min(line.len()), lh)?;
        Some(point(p.x, p.y + *y))
    }

    /// Byte offset closest to a position, from the last multi-line layout.
    fn index_at(&self, p: gpui::Point<Pixels>, lh: Pixels) -> Option<usize> {
        let (start, line, y) = self.last_lines.iter().rev().find(|(_, _, y)| *y <= p.y)?;
        let local = point(p.x, p.y - *y);
        let ix = line.closest_index_for_position(local, lh).unwrap_or_else(|i| i);
        let ix = match last_glyph_index(line.runs()) {
            Some(last) if ix == line.len() => {
                let (a, b) = (line.position_for_index(last, lh)?, line.position_for_index(ix, lh)?);
                let same_row = local.y >= a.y && local.y < a.y + lh;
                if same_row && local.x < (a.x + b.x) / 2. { last } else { ix }
            }
            _ => ix,
        };
        let ix = start + ix.min(line.len());
        Some(ix.min(self.content.len()))
    }

    // UTF-16 <-> UTF-8 offset conversion for the platform input handler.
    fn offset_from_utf16(&self, offset: usize) -> usize {
        let (mut utf8, mut utf16) = (0, 0);
        for ch in self.content.chars() {
            if utf16 >= offset {
                break;
            }
            utf16 += ch.len_utf16();
            utf8 += ch.len_utf8();
        }
        utf8
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        self.content[..offset.min(self.content.len())].chars().map(char::len_utf16).sum()
    }

    fn range_to_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(r.start)..self.offset_to_utf16(r.end)
    }

    fn range_from_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(r.start)..self.offset_from_utf16(r.end)
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Start of the word before `offset`, skipping separators first (⌥←).
fn prev_word(text: &str, offset: usize) -> usize {
    let before = text[..offset].trim_end_matches(|c| !is_word_char(c));
    before.trim_end_matches(is_word_char).len()
}

/// End of the word after `offset`, skipping separators first (⌥→).
fn next_word(text: &str, offset: usize) -> usize {
    let rest = &text[offset..];
    let after = rest.trim_start_matches(|c| !is_word_char(c));
    text.len() - after.trim_start_matches(is_word_char).len()
}

/// The word (or run of separators) touching `offset`, for double-click.
/// Never crosses a line break.
fn word_range(text: &str, offset: usize) -> Range<usize> {
    // On a boundary, a word on either side beats separators.
    let word = text[offset..].chars().next().is_some_and(is_word_char)
        || text[..offset].chars().next_back().is_some_and(is_word_char);
    let same = |c: char| is_word_char(c) == word && c != '\n';
    let start = text[..offset].trim_end_matches(same).len();
    let end = text.len() - text[offset..].trim_start_matches(same).len();
    start..end
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|r| self.range_to_utf16(r))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn paste(&mut self, item: ClipboardItem, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.insert_pasted(&text, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        self.replace_range(range, text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.lent = false;
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        // One step for the whole composition.
        if self.marked_range.is_none() {
            self.record(None);
        }
        self.history.run = None;
        let content =
            format!("{}{}{}", &self.content[..range.start], text, &self.content[range.end..]);
        self.content = content.into();
        self.marked_range = (!text.is_empty()).then(|| range.start..range.start + text.len());
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .map(|r| r.start + range.start..r.end + range.start)
            .unwrap_or_else(|| range.start + text.len()..range.start + text.len());
        self.selection_reversed = false;
        cx.emit(InputChanged);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.range_from_utf16(&range_utf16);
        if self.multiline {
            let lh = self.lh(window);
            let a = self.position_for(range.start, lh)?;
            return Some(Bounds::new(
                point(bounds.left() + a.x, bounds.top() + a.y),
                size(px(2.), lh),
            ));
        }
        let layout = self.last_layout.as_ref()?;
        let left = bounds.left() - self.scroll_x;
        Some(Bounds::from_corners(
            point(left + layout.x_for_index(self.display_offset(range.start)), bounds.top()),
            point(left + layout.x_for_index(self.display_offset(range.end)), bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        p: gpui::Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let local = self.last_bounds?.localize(&p)?;
        if self.multiline {
            let index = self.index_at(local, px(18.))?;
            return Some(self.offset_to_utf16(index));
        }
        let index = self.last_layout.as_ref()?.index_for_x(local.x + self.scroll_x)?;
        Some(self.offset_to_utf16(self.content_offset(index)))
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let role = match () {
            _ if self.masked => Role::PasswordInput,
            _ if self.multiline => Role::MultilineTextInput,
            _ if self.search => Role::SearchInput,
            _ => Role::TextInput,
        };
        let caret = if self.selection_reversed {
            (self.selected_range.end, self.selected_range.start)
        } else {
            (self.selected_range.start, self.selected_range.end)
        };
        // Never what a masked field holds, nor how long it is.
        let spoken = (window.is_a11y_active() && !self.masked).then(|| self.content.clone());
        div()
            .id("text-input")
            .role(role)
            .aria_label(self.label.clone().unwrap_or_else(|| self.placeholder.clone()))
            .aria_placeholder(self.placeholder.clone())
            .when_some(spoken, |d, text| {
                d.aria_value(text.clone())
                    .a11y_synthetic_children(move |node| push_text_runs(node, &text, caret))
            })
            .on_a11y_action(accesskit::Action::SetValue, {
                let input = cx.weak_entity();
                move |data, _, cx| {
                    if let Some(accesskit::ActionData::Value(text)) = data {
                        input.update(cx, |input, cx| input.set_spoken_value(text, cx)).ok();
                    }
                }
            })
            .flex()
            .flex_1()
            .key_context(if self.multiline { "TextInput MultilineInput" } else { CONTEXT })
            .when(!self.lent, |d| d.track_focus(&self.focus_handle))
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_to_start))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::newline))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::doc_start))
            .on_action(cx.listener(Self::doc_end))
            .on_action(cx.listener(Self::select_doc_start))
            .on_action(cx.listener(Self::select_doc_end))
            .child(
                // Without an id it has the keyboard but not VoiceOver's focus.
                div()
                    .flex()
                    .flex_1()
                    .when(self.lent, |d| d.track_focus(&self.focus_handle))
                    .child(TextElement { input: cx.entity() }),
            )
    }
}

/// A stretch of a field's text as VoiceOver reads it: AccessKit counts the
/// characters of a run in a `u8`, and a run ends with its line.
#[derive(Debug, Default, PartialEq)]
struct SpokenRun {
    bytes: Range<usize>,
    /// UTF-8 length of each character. Characters are what the caret moves by.
    lengths: Vec<u8>,
    /// Characters that start a word, except the first of the text.
    words: Vec<u8>,
}

/// The runs of `text`. The last one is never closed by a line break, so there
/// is always one for a caret at the end.
fn spoken_runs(text: &str) -> Vec<SpokenRun> {
    let mut runs = vec![SpokenRun::default()];
    let mut after_space = false;
    for (at, ch) in text.char_indices() {
        let full = runs.last().is_none_or(|r| {
            r.lengths.len() == usize::from(u8::MAX) || text[r.bytes.clone()].ends_with('\n')
        });
        if full {
            runs.push(SpokenRun { bytes: at..at, ..SpokenRun::default() });
        }
        let Some(run) = runs.last_mut() else { break };
        if after_space && !ch.is_whitespace() {
            run.words.push(run.lengths.len() as u8);
        }
        after_space = ch.is_whitespace();
        run.lengths.push(ch.len_utf8() as u8);
        run.bytes.end = at + ch.len_utf8();
    }
    if text.ends_with('\n') {
        runs.push(SpokenRun { bytes: text.len()..text.len(), ..SpokenRun::default() });
    }
    runs
}

/// The run and the character in it at byte `offset`; at the end of a run, the
/// start of the next.
fn spoken_position(runs: &[SpokenRun], text: &str, offset: usize) -> (usize, usize) {
    let run = runs.iter().rposition(|r| r.bytes.start <= offset).unwrap_or(0);
    let start = runs.get(run).map_or(0, |r| r.bytes.start);
    (run, text[start..offset].chars().count())
}

/// Gives VoiceOver a field's text and its selection, as byte offsets of where
/// it started and where the caret is.
fn push_text_runs(
    node: &mut gpui::A11ySubtreeBuilder,
    text: &str,
    (anchor, focus): (usize, usize),
) {
    let runs = spoken_runs(text);
    let ids: Vec<_> = (0..runs.len()).map(|ix| node.synthetic_node_id(("run", ix))).collect();
    let position = |offset| {
        let (run, character_index) = spoken_position(&runs, text, offset);
        accesskit::TextPosition { node: ids[run], character_index }
    };
    let selection = accesskit::TextSelection { anchor: position(anchor), focus: position(focus) };
    let same_line =
        |ix: usize| ix + 1 < runs.len() && !text[runs[ix].bytes.clone()].ends_with('\n');
    for (ix, run) in runs.iter().enumerate() {
        let mut child = accesskit::Node::new(Role::TextRun);
        child.set_text_direction(accesskit::TextDirection::LeftToRight);
        child.set_value(&text[run.bytes.clone()]);
        child.set_character_lengths(run.lengths.as_slice());
        child.set_word_starts(run.words.as_slice());
        if same_line(ix) {
            child.set_next_on_line(ids[ix + 1]);
        }
        if ix > 0 && same_line(ix - 1) {
            child.set_previous_on_line(ids[ix - 1]);
        }
        node.push_child(ids[ix], child);
    }
    node.parent_node().set_text_selection(selection);
}

/// Custom element: shapes the line once per frame and paints selection/cursor.
struct TextElement {
    input: Entity<TextInput>,
}

struct Prepaint {
    line: Option<ShapedLine>,
    /// Multi-line: paragraphs with their byte start and y offset.
    lines: Vec<(usize, WrappedLine, Pixels)>,
    height: Pixels,
    /// Single-line horizontal scroll.
    scroll: Pixels,
    cursor: Option<PaintQuad>,
    selection: Vec<PaintQuad>,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let lh = window.line_height();
        let input = self.input.read(cx);
        style.size.height = if input.multiline {
            input.content_height.unwrap_or(lh).max(lh * MIN_LINES as f32).into()
        } else {
            lh.into()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepaint {
        let input = self.input.read(cx);
        let style = window.text_style();
        let colors = input.colors;
        let (text, color) = if input.content.is_empty() {
            (input.placeholder.clone(), colors.placeholder)
        } else if input.masked {
            (MASK.to_string().repeat(input.content.chars().count()).into(), colors.text)
        } else {
            (input.content.clone(), colors.text)
        };
        let run = TextRun {
            len: text.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = match input.marked_range.as_ref() {
            Some(marked) if !input.content.is_empty() && !input.masked => [
                TextRun { len: marked.start, ..run.clone() },
                TextRun {
                    len: marked.end - marked.start,
                    underline: Some(UnderlineStyle {
                        color: Some(color),
                        thickness: px(1.),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun { len: text.len() - marked.end, ..run },
            ]
            .into_iter()
            .filter(|r| r.len > 0)
            .collect(),
            _ => vec![run],
        };
        let font_size = style.font_size.to_pixels(window.rem_size());
        if input.multiline {
            return prepaint_multiline(input, text, font_size, &runs, bounds, window);
        }
        let line = window.text_system().shape_line(text, font_size, &runs, None);

        let sel = input.display_offset(input.selected_range.start)
            ..input.display_offset(input.selected_range.end);
        let caret = if input.content.is_empty() {
            px(0.)
        } else {
            line.x_for_index(input.display_offset(input.cursor_offset()))
        };
        let scroll = scroll_to_show(input.scroll_x, caret, line.width(), bounds.size.width);
        let left = bounds.left() - scroll;
        let (selection, cursor) = if sel.is_empty() {
            let cursor = fill(
                Bounds::new(
                    point(left + caret, bounds.top() + px(2.)),
                    size(px(2.), bounds.size.height - px(4.)),
                ),
                colors.cursor,
            );
            (Vec::new(), Some(cursor))
        } else {
            let quad = fill(
                Bounds::from_corners(
                    point(left + line.x_for_index(sel.start), bounds.top()),
                    point(left + line.x_for_index(sel.end), bounds.bottom()),
                ),
                colors.selection,
            );
            (vec![quad], None)
        };
        Prepaint { line: Some(line), lines: Vec::new(), height: px(0.), scroll, cursor, selection }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut Prepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.input.read(cx).focus_handle.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.input.clone()), cx);
        // Drags keep selecting outside the input's bounds, so listen window-wide.
        let input = self.input.clone();
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                input.update(cx, |input, cx| input.on_mouse_drag(e, window, cx));
            }
        });
        let input = self.input.clone();
        window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && e.button == MouseButton::Left {
                input.update(cx, |input, cx| input.on_mouse_up(e, window, cx));
            }
        });
        if !prepaint.lines.is_empty() {
            for quad in prepaint.selection.drain(..) {
                window.paint_quad(quad);
            }
            let lh = window.line_height();
            for (_, line, y) in &prepaint.lines {
                let origin = point(bounds.left(), bounds.top() + *y);
                let _ = line.paint(origin, lh, TextAlign::Left, None, window, cx);
            }
            if focus.is_focused(window)
                && let Some(cursor) = prepaint.cursor.take()
            {
                window.paint_quad(cursor);
            }
            let lines = std::mem::take(&mut prepaint.lines);
            let height = prepaint.height;
            let grew = self.input.update(cx, |input, _| {
                // Placeholder layout is not kept: offsets refer to content.
                input.last_lines = if input.content.is_empty() { Vec::new() } else { lines };
                input.last_bounds = Some(bounds);
                input.line_height = Some(lh);
                let changed = input.content_height != Some(height);
                input.content_height = Some(height);
                changed
            });
            // The height is only known after layout, and `window.refresh()` is
            // ignored while drawing, so re-layout on the next frame.
            if grew {
                let input = self.input.clone();
                window.on_next_frame(move |_, cx| input.update(cx, |_, cx| cx.notify()));
            }
            return;
        }
        let Some(line) = prepaint.line.take() else {
            return;
        };
        let scroll = prepaint.scroll;
        // Text scrolled out of view must not spill past the field.
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for quad in prepaint.selection.drain(..) {
                window.paint_quad(quad);
            }
            let origin = point(bounds.left() - scroll, bounds.top());
            let _ = line.paint(origin, window.line_height(), TextAlign::Left, None, window, cx);
        });
        // No blinking: a blinking cursor would require a redraw timer, and an
        // idle palette should not redraw at all.
        if focus.is_focused(window)
            && let Some(cursor) = prepaint.cursor.take()
        {
            window.paint_quad(cursor);
        }
        self.input.update(cx, |input, _| {
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
            input.scroll_x = scroll;
        });
    }
}

/// The horizontal scroll that keeps the caret (at `caret` in a line `text_width`
/// wide) inside a field `width` wide, moving as little as possible from `scroll`.
fn scroll_to_show(scroll: Pixels, caret: Pixels, text_width: Pixels, width: Pixels) -> Pixels {
    // Room for the 2px caret at the end of the line.
    let room = (width - px(2.)).max(px(0.));
    let max = (text_width - room).max(px(0.));
    let scroll = if caret < scroll {
        caret
    } else if caret > scroll + room {
        caret - room
    } else {
        scroll
    };
    scroll.max(px(0.)).min(max)
}

fn last_glyph_index(runs: &[gpui::ShapedRun]) -> Option<usize> {
    runs.last()?.glyphs.last().map(|g| g.index)
}

/// Byte offset of the character boundary nearest `x`. gpui 0.3.0 gives the end
/// of the text for anywhere on the last character, so its left half is
/// corrected here (and in `TextInput::index_at`).
fn closest_index_for_x(line: &ShapedLine, x: Pixels) -> usize {
    let ix = line.closest_index_for_x(x);
    match last_glyph_index(&line.runs) {
        Some(last) if ix == line.len() && x < (line.x_for_index(last) + line.width()) / 2. => last,
        _ => ix,
    }
}

/// Lays out a multi-line input: wraps each paragraph to the input's width
/// and computes the cursor and selection.
fn prepaint_multiline(
    input: &TextInput,
    text: SharedString,
    font_size: Pixels,
    runs: &[TextRun],
    bounds: Bounds<Pixels>,
    window: &mut Window,
) -> Prepaint {
    let lh = window.line_height();
    let colors = input.colors;
    // One run for the whole text keeps paragraph splitting simple; the IME
    // underline is dropped in multi-line mode.
    let run = TextRun { len: text.len(), ..runs[0].clone() };
    let shaped = window
        .text_system()
        .shape_text(text.clone(), font_size, &[run], Some(bounds.size.width), None)
        .unwrap_or_default();
    let (mut lines, mut start, mut y) = (Vec::new(), 0, px(0.));
    for line in shaped {
        let len = line.len();
        let h = line.size(lh).height.max(lh);
        lines.push((start, line, y));
        start += len + 1; // the '\n' that separated paragraphs
        y += h;
    }
    let height = y.max(lh);
    let pos = |offset: usize| -> gpui::Point<Pixels> {
        if input.content.is_empty() {
            return point(px(0.), px(0.));
        }
        lines
            .iter()
            .rev()
            .find(|(s, _, _)| *s <= offset)
            .and_then(|(s, l, y)| {
                l.position_for_index((offset - s).min(l.len()), lh).map(|p| point(p.x, p.y + *y))
            })
            .unwrap_or(point(px(0.), px(0.)))
    };
    let at = |p: gpui::Point<Pixels>| point(bounds.left() + p.x, bounds.top() + p.y);
    let sel = &input.selected_range;
    let (cursor, selection) = if sel.is_empty() {
        let c = at(pos(sel.start));
        (
            Some(fill(
                Bounds::new(point(c.x, c.y + px(2.)), size(px(2.), lh - px(4.))),
                colors.cursor,
            )),
            Vec::new(),
        )
    } else {
        let (a, b) = (pos(sel.start), pos(sel.end));
        let w = bounds.size.width;
        let mut quads = Vec::new();
        let mut quad = |x0: Pixels, x1: Pixels, y0: Pixels, y1: Pixels| {
            quads.push(fill(
                Bounds::from_corners(at(point(x0, y0)), at(point(x1, y1))),
                colors.selection,
            ));
        };
        if a.y == b.y {
            quad(a.x, b.x, a.y, a.y + lh);
        } else {
            quad(a.x, w, a.y, a.y + lh);
            if b.y > a.y + lh {
                quad(px(0.), w, a.y + lh, b.y);
            }
            quad(px(0.), b.x, b.y, b.y + lh);
        }
        (None, quads)
    };
    Prepaint { line: None, lines, height, scroll: px(0.), cursor, selection }
}

#[cfg(test)]
mod tests {
    use super::*;

    use gpui::{AnyWindowHandle, HeadlessAppContext, WindowHandle, hsla};

    #[test]
    fn scroll_keeps_caret_in_view() {
        let s = |scroll: f32, caret: f32, text: f32| {
            scroll_to_show(px(scroll), px(caret), px(text), px(102.))
        };
        // Short text never scrolls.
        assert_eq!(s(0., 50., 80.), px(0.));
        // Caret at the end of a long line: the end sits at the right edge.
        assert_eq!(s(0., 300., 300.), px(200.));
        // Caret moved left of the view: scroll back just enough.
        assert_eq!(s(200., 150., 300.), px(150.));
        // Caret already visible: stay put.
        assert_eq!(s(150., 200., 300.), px(150.));
        // Text shrank (deleted): never scroll past the end.
        assert_eq!(s(200., 120., 120.), px(20.));
    }

    fn cursor_color() -> Hsla {
        hsla(0., 1., 0.5, 1.)
    }

    fn selection_color() -> Hsla {
        hsla(0.66, 1., 0.5, 1.)
    }

    /// Holds the input at a fixed width, as the views do.
    struct Host {
        input: Entity<TextInput>,
        width: Pixels,
        /// A text size unlike the window's, as the settings fields have.
        text_size: Option<Pixels>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let host = div().w(self.width).flex();
            let host = match self.text_size {
                Some(size) => host.text_size(size),
                None => host,
            };
            host.child(self.input.clone())
        }
    }

    // Fields drop in order: the entity handle must go before the app, whose
    // leak detector panics on handles still alive when it is dropped.
    struct Fixture {
        input: Entity<TextInput>,
        window: AnyWindowHandle,
        cx: HeadlessAppContext,
    }

    /// Lays out `text` with the real platform text system, focused, caret at the end.
    fn fixture(text: &str, multiline: bool, width: f32) -> Fixture {
        let mut f = fixture_undrawn(text, multiline, width, None);
        f.redraw();
        f
    }

    fn fixture_undrawn(
        text: &str,
        multiline: bool,
        width: f32,
        text_size: Option<Pixels>,
    ) -> Fixture {
        // The macOS platform must be built on the main thread; its text
        // system need not be.
        #[cfg(target_os = "macos")]
        let text_system = std::sync::Arc::new(gpui_apple::AppleTextSystem::new());
        #[cfg(not(target_os = "macos"))]
        let text_system = gpui_platform::current_platform(true).text_system();
        let mut cx = HeadlessAppContext::new(text_system);
        let colors = InputColors {
            text: hsla(0., 0., 0., 1.),
            placeholder: hsla(0., 0., 0.5, 1.),
            cursor: cursor_color(),
            selection: selection_color(),
        };
        let mut input = None;
        let window: WindowHandle<Host> = cx
            .open_window(size(px(width + 40.), px(400.)), |_, cx| {
                let entity = cx.new(|cx| {
                    let i = TextInput::new("", colors, cx);
                    if multiline { i.multiline() } else { i }
                });
                input = Some(entity.clone());
                cx.new(|_| Host { input: entity, width: px(width), text_size })
            })
            .unwrap();
        let input = input.unwrap();
        let window: AnyWindowHandle = window.into();
        let text = text.to_string();
        cx.update_window(window, |_, window, cx| {
            input.update(cx, |i, cx| {
                i.set_text(&text, cx);
                i.focus_handle.clone().focus(window, cx);
            });
        })
        .unwrap();
        Fixture { input, window, cx }
    }

    impl Fixture {
        /// Draws twice: a multi-line input learns its height in the first frame.
        fn redraw(&mut self) {
            for _ in 0..2 {
                self.cx.update_window(self.window, |_, w, _| w.refresh()).unwrap();
                self.cx.run_until_parked();
            }
        }

        fn line_height(&mut self) -> Pixels {
            self.cx.update_window(self.window, |_, w, _| w.line_height()).unwrap()
        }

        fn read<R>(&mut self, f: impl FnOnce(&TextInput) -> R) -> R {
            let input = self.input.clone();
            self.cx.update(|cx| f(input.read(cx)))
        }

        fn select(&mut self, range: Range<usize>) {
            let input = self.input.clone();
            self.cx.update(|cx| input.update(cx, |i, cx| i.move_to(range.start, cx)));
            self.cx.update(|cx| input.update(cx, |i, cx| i.select_to(range.end, cx)));
            self.redraw();
        }

        fn quads(&mut self, color: Hsla) -> Vec<Bounds<gpui::ScaledPixels>> {
            let color = color.into();
            self.cx
                .update_window(self.window, |_, w, _| {
                    let quads = w.painted_quads().into_iter();
                    quads.filter(|q| q.background == color).map(|q| q.bounds).collect()
                })
                .unwrap()
        }
    }

    fn boundaries(text: &str) -> Vec<usize> {
        text.char_indices().map(|(i, _)| i).chain([text.len()]).collect()
    }

    /// Clicking just right of each caret position lands back on that position.
    fn assert_click_round_trip(f: &mut Fixture, text: &str) {
        let lh = f.line_height();
        for ix in boundaries(text) {
            let (pos, back) = f.read(|i| {
                let p = i.position_for(ix, lh).expect("position for boundary");
                (p, i.index_at(point(p.x + px(0.5), p.y + lh / 2.), lh))
            });
            // Positions inside one glyph (👍🏽 is two chars) share an x, so compare
            // where the caret is drawn; everywhere else that means the same index.
            let drawn = back.and_then(|b| f.read(|i| i.position_for(b, lh)));
            assert_eq!(drawn, Some(pos), "{text:?}: caret {ix} at {pos:?} maps back to {back:?}");
        }
    }

    #[test]
    fn multiline_caret_round_trips_through_clicks() {
        for text in ["one\ntwo\nthree", "héllo wörld\n日本語テキスト\nemoji 🙂👍🏽 end"]
        {
            let mut f = fixture(text, true, 400.);
            assert_click_round_trip(&mut f, text);
        }
    }

    #[test]
    fn multiline_positions_follow_lines() {
        let text = "ab\ncd\n\nef";
        let mut f = fixture(text, true, 400.);
        let lh = f.line_height();
        let rows: Vec<_> = boundaries(text)
            .into_iter()
            .map(|ix| f.read(|i| i.position_for(ix, lh).unwrap().y / lh).round() as i32)
            .collect();
        // a b \n c d \n \n e f | end
        assert_eq!(rows, vec![0, 0, 0, 1, 1, 1, 2, 3, 3, 3]);
        let x0 = f.read(|i| i.position_for(3, lh).unwrap().x);
        assert_eq!(x0, px(0.), "a line's first caret is at its left edge");
    }

    #[test]
    fn trailing_newlines_get_their_own_lines() {
        for (text, lines) in [("abc\n", 2), ("abc\n\n", 3), ("\n", 2)] {
            let mut f = fixture(text, true, 400.);
            let lh = f.line_height();
            let end = f.read(|i| i.position_for(text.len(), lh).unwrap());
            assert_eq!(end.x, px(0.), "{text:?}: caret after the last newline is at the left");
            assert_eq!(
                (end.y / lh).round() as usize,
                lines - 1,
                "{text:?}: caret after the last newline is on the last line"
            );
            let height = f.read(|i| i.content_height.unwrap());
            assert!(
                height >= lh * lines as f32 - px(0.5),
                "{text:?}: content height {height:?} fits {lines} lines of {lh:?}"
            );
            assert_eq!(
                f.read(|i| i.index_at(point(px(5.), end.y + lh / 2.), lh)),
                Some(text.len())
            );
        }
    }

    /// The input's height in the last frame.
    fn painted_height(f: &mut Fixture) -> Pixels {
        f.read(|i| i.last_bounds.unwrap().size.height)
    }

    #[test]
    fn multiline_grows_to_fit_without_another_event() {
        let text = "one\ntwo\nthree\nfour\nfive\nsix";
        let mut f = fixture_undrawn(text, true, 400., None);
        // Setting the text draws once at the old height and learns the real
        // one; the next frame must re-layout on its own (no refresh, no input).
        f.cx.run_until_parked();
        f.cx.update_window(f.window, |_, w, cx| w.simulate_next_frame(cx)).unwrap();
        f.cx.run_until_parked();
        let need = f.read(|i| i.content_height.unwrap());
        let height = painted_height(&mut f);
        assert!(height >= need, "painted {height:?}, content needs {need:?}");
    }

    #[test]
    fn mouse_lands_on_its_line_under_a_custom_text_size() {
        let text = "l0\nl1\nl2\nl3\nl4\nl5\nl6\nl7";
        let mut f = fixture_undrawn(text, true, 400., Some(px(24.)));
        f.redraw();
        let root_lh = f.line_height();
        let lh = f.read(|i| i.line_height.unwrap());
        assert_ne!(lh, root_lh, "the fixture's text size must differ from the window's");
        let window = f.window;
        for row in 0..8 {
            let ix =
                f.cx.update_window(window, |_, w, cx| {
                    let i = f.input.read(cx);
                    let b = i.last_bounds.unwrap();
                    let at = point(b.left() + px(1.), b.top() + lh * (row as f32 + 0.5));
                    i.index_for_mouse(at, i.lh(w))
                })
                .unwrap();
            assert_eq!(ix, row * 3, "a click on line {row} puts the caret on that line");
        }
    }

    #[test]
    fn long_paragraph_wraps_and_still_round_trips() {
        let text = "The quick brown fox jumps over the lazy dog and keeps on running far away";
        let mut f = fixture(text, true, 120.);
        let lh = f.line_height();
        let last = f.read(|i| i.position_for(text.len(), lh).unwrap());
        assert!(last.y >= lh, "a long paragraph wraps at 120px (end caret at {last:?})");
        assert!(f.read(|i| i.content_height.unwrap()) >= lh * 2.);
        assert_click_round_trip(&mut f, text);
    }

    #[test]
    fn multiline_selection_paints_one_quad_per_line() {
        let text = "first line\nsecond\nthird line";
        let mut f = fixture(text, true, 400.);
        assert_eq!(f.quads(cursor_color()).len(), 1, "a focused input paints its caret");
        f.select(2..3);
        assert_eq!(f.quads(selection_color()).len(), 1);
        assert!(f.quads(cursor_color()).is_empty(), "no caret while text is selected");
        f.select(2..13); // "rst line\nse"
        assert_eq!(f.quads(selection_color()).len(), 2);
        f.select(2..text.len()); // spans all three lines
        let quads = f.quads(selection_color());
        assert_eq!(quads.len(), 3);
        assert!(quads.windows(2).all(|q| q[0].origin.y < q[1].origin.y));
    }

    #[test]
    fn single_line_click_to_place() {
        for text in ["plain search", "héllo 🙂 wörld 日本"] {
            let mut f = fixture(text, false, 400.);
            let xs: Vec<Pixels> = boundaries(text)
                .into_iter()
                .map(|ix| f.read(|i| i.last_layout.as_ref().unwrap().x_for_index(ix)))
                .collect();
            assert!(xs.windows(2).all(|w| w[0] < w[1]), "{text:?}: carets advance: {xs:?}");
            for (ix, x) in boundaries(text).into_iter().zip(xs) {
                let back =
                    f.read(|i| closest_index_for_x(i.last_layout.as_ref().unwrap(), x + px(0.5)));
                assert_eq!(back, ix, "{text:?}: click at {x:?}");
            }
            let past = f.read(|i| closest_index_for_x(i.last_layout.as_ref().unwrap(), px(1000.)));
            assert_eq!(past, text.len(), "a click past the end puts the caret at the end");
        }
    }

    impl Fixture {
        fn act(
            &mut self,
            f: impl FnOnce(&mut TextInput, &mut Window, &mut Context<TextInput>),
        ) -> String {
            let input = self.input.clone();
            self.cx
                .update_window(self.window, |_, w, cx| input.update(cx, |i, cx| f(i, w, cx)))
                .unwrap();
            self.read(|i| i.text().to_string())
        }

        fn type_text(&mut self, text: &str) -> String {
            for c in text.chars() {
                self.act(|i, w, cx| i.replace_text_in_range(None, &c.to_string(), w, cx));
            }
            self.read(|i| i.text().to_string())
        }

        fn undo(&mut self) -> String {
            self.act(|i, w, cx| i.undo(&Undo, w, cx))
        }

        fn redo(&mut self) -> String {
            self.act(|i, w, cx| i.redo(&Redo, w, cx))
        }
    }

    #[test]
    fn undo_takes_back_a_word_at_a_time() {
        let mut f = fixture("set ", false, 400.);
        assert_eq!(f.type_text("one two"), "set one two");
        assert_eq!(f.undo(), "set one ");
        assert_eq!(f.undo(), "set ");
        assert_eq!(f.undo(), "set ", "text set by the app is not undone");
        assert_eq!(f.redo(), "set one ");
        assert_eq!(f.redo(), "set one two");
        assert_eq!(f.redo(), "set one two");
        f.undo();
        assert_eq!(f.type_text("x"), "set one x");
        assert_eq!(f.redo(), "set one x", "typing drops what could be redone");
    }

    #[test]
    fn undo_restores_erased_and_replaced_text_with_its_selection() {
        let mut f = fixture("hello world", false, 400.);
        f.act(|i, w, cx| i.backspace(&Backspace, w, cx));
        f.act(|i, w, cx| i.backspace(&Backspace, w, cx));
        assert_eq!(f.undo(), "hello world", "backspaces in a row are one step");
        f.select(0..5);
        assert_eq!(f.type_text("bye"), "bye world");
        assert_eq!(f.undo(), "hello world");
        assert_eq!(f.read(|i| i.selected_range.clone()), 0..5);
    }

    #[test]
    fn undo_steps_split_where_the_caret_moved() {
        let mut f = fixture("", false, 400.);
        f.type_text("ab");
        f.act(|i, _, cx| i.move_to(0, cx));
        assert_eq!(f.type_text("cd"), "cdab");
        assert_eq!(f.undo(), "ab");
        assert_eq!(f.undo(), "");
    }

    #[test]
    fn an_ime_composition_is_one_undo_step() {
        let mut f = fixture("a", false, 400.);
        for text in ["n", "に", "にほ"] {
            f.act(|i, w, cx| i.replace_and_mark_text_in_range(None, text, None, w, cx));
        }
        let done = f.act(|i, w, cx| i.replace_text_in_range(None, "日本", w, cx));
        assert_eq!(done, "a日本");
        assert_eq!(f.undo(), "a");
        // Cancelled: nothing changed, so ⌘Z skips it.
        f.type_text("b");
        f.act(|i, w, cx| i.replace_and_mark_text_in_range(None, "n", None, w, cx));
        assert_eq!(f.act(|i, w, cx| i.replace_text_in_range(None, "", w, cx)), "ab");
        assert_eq!(f.undo(), "a");
    }

    actions!(text_input_tests, [WindowUndo]);

    /// A window with its own ⌘Z, such as a task's "Restore text".
    struct UndoHost {
        input: Entity<TextInput>,
        undone: usize,
    }

    impl Render for UndoHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .key_context("UndoHost")
                .on_action(cx.listener(|this, _: &WindowUndo, _, _| this.undone += 1))
                .child(self.input.clone())
        }
    }

    #[gpui::test]
    fn an_input_with_nothing_to_undo_leaves_the_key_to_the_window(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            bind_keys(cx);
            cx.bind_keys([KeyBinding::new("cmd-z", WindowUndo, Some("UndoHost"))]);
        });
        let c = cursor_color();
        let colors = InputColors { text: c, placeholder: c, cursor: c, selection: c };
        let (host, cx) = cx.add_window_view(|window, cx| {
            let input = cx.new(|cx| TextInput::new("", colors, cx));
            input.focus_handle(cx).focus(window, cx);
            UndoHost { input, undone: 0 }
        });
        let state = |cx: &mut gpui::VisualTestContext| {
            host.read_with(cx, |h, cx| (h.input.read(cx).text().to_string(), h.undone))
        };
        cx.simulate_input("a");
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(state(cx), (String::new(), 0));
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(state(cx), (String::new(), 1));
        cx.simulate_keystrokes("cmd-shift-z");
        assert_eq!(state(cx), ("a".to_string(), 1));
    }

    /// What VoiceOver can read, as JSON.
    fn spoken_tree(masked: bool, cx: &mut gpui::TestAppContext) -> String {
        let colors = InputColors {
            text: hsla(0., 0., 0., 1.),
            placeholder: hsla(0., 0., 0.5, 1.),
            cursor: cursor_color(),
            selection: selection_color(),
        };
        let (_, cx) = cx.add_window_view(|_, cx| {
            let mut input = TextInput::new("Paste it", colors, cx).labelled("API key");
            input.masked = masked;
            input.set_text("s3cret", cx);
            input
        });
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, _| window.debug_a11y_tree_json()).unwrap()
    }

    #[gpui::test]
    fn masked_inputs_never_say_their_value(cx: &mut gpui::TestAppContext) {
        let shown = spoken_tree(false, cx);
        assert!(shown.contains("TextInput") && shown.contains("API key"));
        assert!(shown.contains("s3cret"), "the check below would prove nothing: {shown}");
        let masked = spoken_tree(true, cx);
        assert!(masked.contains("PasswordInput") && masked.contains("API key"));
        assert!(!masked.contains("s3cret") && !masked.contains(MASK), "{masked}");
    }

    #[test]
    fn a_spoken_value_replaces_the_text() {
        let mut f = fixture("old", false, 300.);
        f.act(|i, _, cx| i.set_spoken_value("one\ntwo", cx));
        f.act(|i, _, _| assert_eq!(i.text(), "one two"));
        let mut f = fixture("old", true, 300.);
        f.act(|i, _, cx| i.set_spoken_value("one\ntwo", cx));
        f.act(|i, _, _| assert_eq!(i.text(), "one\ntwo"));
    }

    #[test]
    fn masked_inputs_keep_no_history() {
        let mut f = fixture("", false, 400.);
        f.act(|i, _, _| i.masked = true);
        assert_eq!(f.type_text("key"), "key");
        assert!(f.read(|i| i.history.undo.is_empty()));
        assert_eq!(f.undo(), "key");
    }

    #[test]
    fn spoken_runs_cover_the_text() {
        let text = format!("héllo wörld\n{}\n", "a".repeat(300));
        let runs = spoken_runs(&text);
        // The long line needs two runs, and the caret one after the last break.
        assert_eq!(runs.iter().map(|r| r.lengths.len()).collect::<Vec<_>>(), [12, 255, 46, 0]);
        let mut end = 0;
        for run in &runs {
            assert_eq!(run.bytes.start, end);
            end += run.lengths.iter().map(|l| usize::from(*l)).sum::<usize>();
            assert_eq!(run.bytes.end, end);
        }
        assert_eq!(end, text.len());
        assert_eq!(runs[0].words, [6]);
        assert_eq!(runs[1].words, [0]);
        assert_eq!(spoken_runs(""), [SpokenRun::default()]);
    }

    #[test]
    fn spoken_caret_is_in_characters() {
        let text = "héllo\nab";
        let runs = spoken_runs(text);
        assert_eq!(spoken_position(&runs, text, 0), (0, 0));
        assert_eq!(spoken_position(&runs, text, "hé".len()), (0, 2));
        assert_eq!(spoken_position(&runs, text, "héllo\n".len()), (1, 0));
        assert_eq!(spoken_position(&runs, text, text.len()), (1, 2));
        assert_eq!(spoken_position(&spoken_runs(""), "", 0), (0, 0));
        assert_eq!(spoken_position(&spoken_runs("a\n"), "a\n", 2), (1, 0));
    }

    #[test]
    fn word_jumps() {
        let t = "foo bar,  baz";
        assert_eq!(next_word(t, 0), 3);
        assert_eq!(next_word(t, 3), 7);
        assert_eq!(next_word(t, 7), 13);
        assert_eq!(next_word(t, 13), 13);
        assert_eq!(prev_word(t, 13), 10);
        assert_eq!(prev_word(t, 10), 4);
        assert_eq!(prev_word(t, 5), 4);
        assert_eq!(prev_word(t, 4), 0);
        assert_eq!(prev_word(t, 0), 0);
        assert_eq!(next_word("héllo wörld", 0), "héllo".len());
    }

    #[test]
    fn double_click_word() {
        let t = "foo bar,  baz\nqux";
        assert_eq!(word_range(t, 5), 4..7);
        assert_eq!(word_range(t, 4), 4..7);
        assert_eq!(word_range(t, 7), 4..7);
        assert_eq!(word_range(t, 8), 7..10);
        assert_eq!(word_range(t, 13), 10..13);
        assert_eq!(word_range(t, 14), 14..17);
        assert_eq!(word_range(t, 17), 14..17);
        assert_eq!(word_range("", 0), 0..0);
    }
}
