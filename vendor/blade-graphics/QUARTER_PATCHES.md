# Quarter patches to blade-graphics 0.7.1

Vendored from crates.io `blade-graphics = "0.7.1"` (the version gpui 0.2.2
uses) and wired in through `[patch.crates-io]` in the workspace `Cargo.toml`.
Only the Linux build uses blade (macOS renders with Metal). The `etc/` docs
and images of the published crate are left out.

## Vulkan without inline uniform blocks or debug utils

Upstream rejects any Vulkan device without `VK_EXT_inline_uniform_block` and
any instance without `VK_EXT_debug_utils`. Unkernel's WebGPU-backed Vulkan
driver (`kwvk`, used by the browser demo in `website/`) has neither.

* `src/vulkan/uniform_fallback.rs` (new): when inline uniform blocks are
  missing, plain shader data (`ShaderBinding::Plain`) is bound as a
  `UNIFORM_BUFFER` pointing into a per-command-buffer arena of host-coherent
  memory, reset when the command buffer restarts. Shaders are unchanged:
  SPIR-V decorates both kinds the same way.
* `init.rs`: inline uniform blocks are detected instead of required; debug
  utils are requested only when present.
* `pipeline.rs`, `descriptor.rs`, `command.rs`, `mod.rs`: layout, pool sizes,
  `bind()` and encoder lifecycle for the fallback; debug labels and object
  names are skipped without debug utils.

Drivers that have both extensions take exactly the upstream code paths.
Each change is marked with a `Quarter patch` comment.
