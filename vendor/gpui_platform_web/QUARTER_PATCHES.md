# gpui_platform_web 0.3.0, patched for Quarter

Upstream gpui_platform_web draws one top-level window into one canvas and
refuses a second window or reopening a closed one. Quarter is a menu bar app
whose windows (Task Picker, Review Time, Settings, task, email import) come and
go, so the website's demo needs several at once. Changes are marked
`QUARTER PATCH` in the source.

- `platform.rs` `open_window`: any number of windows and every window kind
  (anchored popups still fail). The first window takes the canvas graphics
  started with; later ones get a new canvas. With WebGPU its surface comes
  from the same `wgpu::Instance`, so all windows share one device. A WebGL2
  device can only draw to its own canvas, so there every window gets its own.
- `window.rs`: each window lives in a host `<div data-gpui-window>` holding
  its canvas and IME mirror, absolutely positioned and sized to the window's
  content, inside the page's `[data-gpui-windows]` element (or the body).
  - A resizable window's host carries `data-min-size="<width> <height>"`; the
    page draws the zoom button and resize edges, which act on the host's size.
  - Active status follows DOM focus inside the host (and page focus), so only
    one window is active; changes are reported after the focus event, never
    from inside a GPUI call such as `activate`, which would re-enter GPUI.
  - `activate` focuses the window's IME mirror; `set_title` sets the host's
    `data-title` (the page frames windows) instead of `document.title`;
    `resize` acts on the host; dropping the window removes it and releases its
    WebGL2 context, if it has one (browsers allow only a few at a time).
  - A `gpui-close` event on the host asks `should_close` and then closes the
    window, like a native close button.
- `events.rs`: focus listeners are `focusin`/`focusout` (plus window `blur`)
  and only schedule the active-status refresh.
- `viewport.rs`: `set_canvas_height` is unused, since `resize` sizes the host.
- `text_system.rs` `font_id`: a family the page has not added resolves to the
  first added family that can be a primary font. GPUI panics when neither the
  family nor one of its fixed fallbacks resolves, and the page has none of
  those (its DejaVu Sans is a symbols subset, which GPUI will not use as a
  primary font), so GPUI Kit checking for its monospace default ended the app.

The page must not transform a host or its ancestors: the IME mirror inside is
`position: fixed`. To update, copy the new upstream release here, then reapply
the changes above (`git log -p` on this folder shows them as one diff: the
unchanged release was committed first).
