# gpui_ce_macos 0.3.0, patched for Quarter

The Task Picker opens with `MacosWindowBackground::Blurred` (Spotlight's
blur). Upstream, the blurred view's `updateLayer` clears the layer background
with `setBackgroundColor: NIL`. CALayer expects a `CGColorRef` there, not an
object, so objc2's message check panics in debug builds and the app aborts as
soon as the palette opens. Release builds skip the check, which is why only
debug builds crash. The change is marked `QUARTER PATCH` in the source.

- `window.rs` `remove_layer_background`: passes a null pointer encoded as
  `^{CGColor=}` instead of `NIL`.

Drop this vendored copy once upstream fixes it. To update before then, copy
the new upstream release here and reapply the change.
