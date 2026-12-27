# gpui-component 1.0.0, patched for Quarter

Two gaps in what VoiceOver is told, also open in 1.1.0. Changes are marked
`QUARTER PATCH` in the source.

- `menu/menu_item.rs`: the highlighted item of an open menu is its active
  descendant. The keyboard focus stays on the menu, so without this moving
  through the items with the arrow keys is silent.
- `button/button.rs`: `Button::accessibility_value`, for a dropdown's current
  choice. macOS reads a changed value out, but not a changed name.

`tests/` and `Cargo.lock` are left out. To update, copy the new upstream
release here, then reapply the changes above, or drop this folder and its
`[patch.crates-io]` line if upstream has them.
