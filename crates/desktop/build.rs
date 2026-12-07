//! The Apple Intelligence shim in `quarter-ai` links Swift's concurrency
//! library as `@rpath/…` (see `crates/ai/build.rs`); it ships in the OS
//! under /usr/lib/swift, so the app looks there.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo::rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
}
