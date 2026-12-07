# Quarter patches to gpui 0.2.2

Vendored from crates.io `gpui = "0.2.2"` and wired in through `[patch.crates-io]`
in the workspace `Cargo.toml`. Drop this directory when upstream ships the fix.

## src/platform/mac/window.rs: `window_did_change_key_status`

When a window becomes key while the app is inactive (normal for a menu bar app
opening Settings/History from a global shortcut), Cocoa sends a spurious
`windowDidBecomeKey:`. gpui answers with `resignKeyWindow` *while holding the
window-state mutex*; `resignKeyWindow` synchronously posts `windowDidResignKey:`,
which re-enters the same function and blocks on that non-reentrant mutex. The
main thread waits on itself forever (app frozen, 0% CPU, no crash report).

Fix: copy `native_window`, drop the lock, then send `resignKeyWindow`.

## src/platform/blade/blade_renderer.rs: instance buffer alignment (Linux)

GPUI sub-allocates per-draw instance data at 64-byte offsets, which is enough
for most desktop GPUs but not for WebGPU, whose storage buffer offsets must be
multiples of 256 (Unkernel's `kwvk` Vulkan driver, used by the browser demo,
reports a lost device). 256 is the largest `minStorageBufferOffsetAlignment`
Vulkan allows, so it is valid everywhere. macOS renders with Metal and does
not use this code.
