# block 0.1.6, patched for Quarter

`cocoa`, `cocoa-foundation` and `metal` (via gpui) depend on `block` 0.1.6, the
last release of an unmaintained crate. It declares
`extern static _NSConcreteStackBlock: Class` where `Class` is an empty enum.
Rust warns that statics of uninhabited types will become a hard error
(rust-lang/rust#74840), so a future toolchain would stop building Quarter.

- `src/lib.rs`: `Class` is now a zero-sized `#[repr(C)]` opaque struct. Only the
  static's address is ever taken, so behaviour is unchanged. Marked
  `QUARTER PATCH`.
- `Cargo.toml`: dropped the `objc_test_utils` dev-dependency, whose path is not
  shipped in the published crate.

Drop this vendored copy once nothing in the tree depends on `block` 0.1.
