//! Text input: single-line by default, or wrapping multi-line
//! ([`TextInput::multiline`]: ↵ inserts a line break, ↑/↓ move between lines).
//!
//! GPUI ships no text-input widget; Zed's editor is far too heavy to embed.
//! This is a trimmed adaptation of GPUI's own `examples/input.rs` (Apache-2.0):
//! IME composition via `EntityInputHandler`, keyboard editing and selection,
//! mouse click/drag selection (double-click selects a word, triple-click all),
//! clipboard. Cursor movement uses `char` boundaries rather than grapheme clusters (adequate for a search box,
//! avoids an extra dependency).

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, DispatchPhase, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    GlobalElementId, Hsla, KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PaintQuad, Pixels, ShapedText, SharedString, Style, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window, actions, div, point, prelude::*, px, relative, size,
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
        SelectDocEnd
    ]
);

const CONTEXT: &str = "TextInput";
const MULTILINE_CONTEXT: &str = "MultilineInput";
/// Visible lines of an empty multi-line input.
const MIN_LINES: usize = 3;
const MASK: char = '•';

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

/// Emitted whenever the text content changes.
pub struct InputChanged;

pub struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    selected_range: Range<usize>,
    /// The cursor is at `selected_range.start` (selection grew leftwards).
    selection_reversed: bool,
    /// A left-button drag that started in this input is in progress.
    is_selecting: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedText>,
    last_bounds: Option<Bounds<Pixels>>,
    /// Single-line: how far the text is scrolled left to keep the caret visible.
    scroll_x: Pixels,
    pub colors: InputColors,
    /// Show `•` instead of the text (API keys). Copy/cut are disabled.
    pub masked: bool,
    /// Wraps, keeps line breaks, and grows with its content.
    pub multiline: bool,
    /// Multi-line layout of the last frame: (byte start, paragraph, y).
    last_lines: Vec<(usize, ShapedText, Pixels)>,
    /// Height the content needed in the last frame (multi-line).
    content_height: Option<Pixels>,
    /// Line height the last frame was laid out with. Event handlers run
    /// outside the element's text style, so `window.line_height()` there is
    /// the root style's and would not match the painted lines.
    line_height: Option<Pixels>,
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
            last_lines: Vec::new(),
            content_height: None,
            line_height: None,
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

    pub fn text(&self) -> &str {
        &self.content
    }

    /// Replaces the whole text and puts the cursor at the end.
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.content.as_ref() != text {
            self.marked_range = None;
            self.set_content(text.to_string(), text.len(), cx);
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
        self.selection_reversed = false;
        cx.emit(InputChanged);
        cx.notify();
    }

    fn replace_range(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        let content =
            format!("{}{}{}", &self.content[..range.start], text, &self.content[range.end..]);
        self.marked_range = None;
        self.set_content(content, range.start + text.len(), cx);
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        cx.notify();
    }

    /// The end of the selection that moves (where the caret is).
    fn cursor_offset(&self) -> usize {
        if self.selection_reversed { self.selected_range.start } else { self.selected_range.end }
    }

    /// Moves the caret to `offset`, keeping the selection's anchor.
    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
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
        let p = line.visual_position_for_byte_index((offset - start).min(line.len()), lh)?;
        Some(point(p.x, p.y + *y))
    }

    /// Byte offset closest to a position, from the last multi-line layout.
    fn index_at(&self, p: gpui::Point<Pixels>, lh: Pixels) -> Option<usize> {
        let (start, line, y) = self.last_lines.iter().rev().find(|(_, _, y)| *y <= p.y)?;
        let local = point(p.x, p.y - *y);
        let ix = line.closest_byte_index_for_pixel_point(local, lh).unwrap_or_else(|i| i);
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
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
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
            point(left + x_for_index(layout, self.display_offset(range.start)), bounds.top()),
            point(left + x_for_index(layout, self.display_offset(range.end)), bounds.bottom()),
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
        let index = index_for_x(self.last_layout.as_ref()?, local.x + self.scroll_x)?;
        Some(self.offset_to_utf16(self.content_offset(index)))
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TextInput {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_1()
            .key_context(if self.multiline { "TextInput MultilineInput" } else { CONTEXT })
            .track_focus(&self.focus_handle)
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
            .child(TextElement { input: cx.entity() })
    }
}

/// Custom element: shapes the line once per frame and paints selection/cursor.
struct TextElement {
    input: Entity<TextInput>,
}

struct Prepaint {
    line: Option<ShapedText>,
    /// Multi-line: paragraphs with their byte start and y offset.
    lines: Vec<(usize, ShapedText, Pixels)>,
    height: Pixels,
    /// Single-line horizontal scroll.
    scroll: Pixels,
    cursor: Option<PaintQuad>,
    selection: Vec<PaintQuad>,
}

impl IntoElement for TextElement {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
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
            letter_spacing: None,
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
        let line = window
            .text_system()
            .shape_text(text, font_size, &runs, None, None)
            .expect("shape_text is infallible");

        let sel = input.display_offset(input.selected_range.start)
            ..input.display_offset(input.selected_range.end);
        let caret = if input.content.is_empty() {
            px(0.)
        } else {
            x_for_index(&line, input.display_offset(input.cursor_offset()))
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
                    point(left + x_for_index(&line, sel.start), bounds.top()),
                    point(left + x_for_index(&line, sel.end), bounds.bottom()),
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
        window.with_content_mask(Some(ContentMask { bounds, ..Default::default() }), |window| {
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

/// A filled quad with no border or rounding.
fn fill(bounds: Bounds<Pixels>, color: Hsla) -> PaintQuad {
    PaintQuad::new(bounds).background(color)
}

/// Caret x for a byte offset into single-line text; past the end is the line's width.
fn x_for_index(line: &ShapedText, ix: usize) -> Pixels {
    line.visual_position_for_byte_index(ix.min(line.len()), line.font_size())
        .map_or(line.width(), |p| p.x)
}

/// Byte offset of the cluster under `x`, or `None` outside the text.
fn index_for_x(line: &ShapedText, x: Pixels) -> Option<usize> {
    line.byte_index_for_pixel_point(point(x, px(0.)), line.font_size()).ok()
}

/// Byte offset of the cluster boundary nearest `x`, clamped to the line.
fn closest_index_for_x(line: &ShapedText, x: Pixels) -> usize {
    line.closest_byte_index_for_pixel_point(point(x, px(0.)), line.font_size())
        .unwrap_or_else(|ix| ix)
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
    // gpui-ce shapes the whole text as one block (paragraphs, wraps and all),
    // so byte offsets into it are offsets into the content.
    let shaped = window
        .text_system()
        .shape_text(text.clone(), font_size, &[run], Some(bounds.size.width), None)
        .expect("shape_text is infallible");
    let y = shaped.size(lh).height.max(lh);
    let lines = vec![(0, shaped, px(0.))];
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
                l.visual_position_for_byte_index((offset - s).min(l.len()), lh)
                    .map(|p| point(p.x, p.y + *y))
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
        let text_system = std::sync::Arc::new(gpui_apple::MacTextSystem::new());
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
            self.cx.solid_quad_bounds(self.window, color).unwrap()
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
            assert_eq!(back, Some(ix), "{text:?}: caret {ix} at {pos:?} maps back to {back:?}");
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
            let ix = f
                .cx
                .update_window(window, |_, w, cx| {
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
                .map(|ix| f.read(|i| x_for_index(i.last_layout.as_ref().unwrap(), ix)))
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
