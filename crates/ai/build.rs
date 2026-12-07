//! Builds the Apple Intelligence shim (`swift/AppleIntelligence.swift`) into a
//! static library on macOS. When the Swift toolchain or the FoundationModels
//! SDK (Xcode 26+) is missing, the build carries on without it and the
//! provider reports itself unavailable.

use std::env;
use std::path::PathBuf;
use std::process::Command;

const SOURCE: &str = "swift/AppleIntelligence.swift";

fn main() {
    println!("cargo::rustc-check-cfg=cfg(apple_intelligence)");
    println!("cargo::rerun-if-changed={SOURCE}");
    println!("cargo::rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    match build() {
        Ok(()) => println!("cargo::rustc-cfg=apple_intelligence"),
        Err(e) => println!("cargo::warning=Apple Intelligence left out: {e}"),
    }
}

fn build() -> Result<(), String> {
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default().as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => return Err(format!("unsupported architecture {other}")),
    };
    // Matches the bundle's LSMinimumSystemVersion (scripts/bundle.sh).
    let min_os = env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or_else(|_| "13.0".into());
    let out = PathBuf::from(env::var("OUT_DIR").map_err(|e| e.to_string())?);
    let lib = out.join("libquarter_apple_ai.a");

    let sdk = xcrun(&["--sdk", "macosx", "--show-sdk-path"])?;
    if !PathBuf::from(&sdk).join("System/Library/Frameworks/FoundationModels.framework").exists() {
        return Err("the macOS SDK has no FoundationModels (needs Xcode 26 or later)".into());
    }
    let swiftc = xcrun(&["--find", "swiftc"])?;
    let status = Command::new(&swiftc)
        .args(["-emit-library", "-static", "-parse-as-library", "-O", "-swift-version", "5"])
        .args(["-module-name", "QuarterAppleAI", "-sdk", &sdk])
        .arg("-target")
        .arg(format!("{arch}-apple-macosx{min_os}"))
        .arg("-o")
        .arg(&lib)
        .arg(SOURCE)
        .status()
        .map_err(|e| format!("could not run swiftc: {e}"))?;
    if !status.success() {
        return Err("swiftc failed".into());
    }

    println!("cargo::rustc-link-search=native={}", out.display());
    println!("cargo::rustc-link-lib=static=quarter_apple_ai");
    // The Swift runtime ships with macOS; the toolchain adds the static
    // back-deployment shims the object asks for.
    let toolchain_lib = PathBuf::from(&swiftc).join("../../lib/swift/macosx");
    println!("cargo::rustc-link-search=native={}", toolchain_lib.display());
    println!("cargo::rustc-link-search=native={sdk}/usr/lib/swift");
    // Below a macOS 13 deployment target (Rust's default is 11) the Swift
    // concurrency library is linked as `@rpath/…`; it lives in the OS.
    // Link args don't reach dependents: `crates/desktop/build.rs` repeats
    // this for the app.
    println!("cargo::rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    Ok(())
}

fn xcrun(args: &[&str]) -> Result<String, String> {
    let output = Command::new("xcrun")
        .args(args)
        .output()
        .map_err(|e| format!("could not run xcrun: {e}"))?;
    if !output.status.success() {
        return Err(format!("xcrun {} failed", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}
