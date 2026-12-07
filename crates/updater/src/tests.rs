use super::*;

fn v(s: &str) -> Version {
    Version::parse(s).unwrap()
}

#[test]
fn versions_parse_and_order() {
    assert_eq!(v("v1.2.3"), Version { major: 1, minor: 2, patch: 3 });
    assert_eq!(v("0.10.0").to_string(), "0.10.0");
    assert!(v("0.10.0") > v("0.9.9"));
    assert!(v("1.0.0") > v("0.99.99"));
    for bad in ["", "1.2", "1.2.3.4", "1.2.x", "v1.2.3-beta"] {
        assert_eq!(Version::parse(bad), None, "{bad}");
    }
}

#[test]
fn latest_release_picks_the_asset_for_this_arch() {
    let json = r#"{
        "tag_name": "v0.2.0",
        "assets": [
            {"name": "Quarter-0.2.0-x86_64.zip", "browser_download_url": "https://x/intel.zip"},
            {"name": "Quarter-0.2.0-aarch64.zip", "browser_download_url": "https://x/arm.zip"}
        ]
    }"#;
    let r = parse_latest(json, "aarch64").unwrap();
    assert_eq!(r.version, v("0.2.0"));
    assert_eq!(r.asset_url, "https://x/arm.zip");
    assert!(parse_latest(json, "riscv64").unwrap_err().contains("Quarter-0.2.0-riscv64.zip"));
    assert!(parse_latest(r#"{"tag_name":"nightly","assets":[]}"#, "aarch64").is_err());
}

#[test]
fn designated_requirement_is_read_and_classified() {
    let team = "Executable=/Applications/Quarter.app/Contents/MacOS/quarter\n\
        designated => identifier \"dev.quarter.app\" and anchor apple generic and \
        certificate 1[field.1.2.840.113635.100.6.2.6] /* exists */ and \
        certificate leaf[field.1.2.840.113635.100.6.1.13] /* exists */ and \
        certificate leaf[subject.OU] = ABCDE12345\n";
    let req = parse_designated_requirement(team).unwrap();
    assert!(req.starts_with("identifier \"dev.quarter.app\""));
    assert!(is_team_signed(&req));

    let adhoc = "designated => cdhash H\"0123abcd\"\n";
    assert!(!is_team_signed(&parse_designated_requirement(adhoc).unwrap()));
    assert_eq!(parse_designated_requirement("Executable=/x\n"), None);
}

#[test]
fn bundle_is_found_only_inside_an_app() {
    let app = bundle_of(Path::new("/Applications/Quarter.app/Contents/MacOS/quarter"));
    assert_eq!(app.as_deref(), Some(Path::new("/Applications/Quarter.app")));
    assert_eq!(bundle_of(Path::new("/repo/target/release/quarter")), None);
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("quarter-updater-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A minimal ad-hoc-signed bundle (macOS tools only).
fn fake_app(dir: &Path, version: &str) -> PathBuf {
    let app = dir.join("Quarter.app");
    std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
    std::fs::copy("/usr/bin/true", app.join("Contents/MacOS/quarter")).unwrap();
    std::fs::write(
        app.join("Contents/Info.plist"),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>dev.quarter.test</string>
<key>CFBundleExecutable</key><string>quarter</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>{version}</string>
</dict></plist>"#
        ),
    )
    .unwrap();
    run(Command::new("/usr/bin/codesign").args(["--force", "--sign", "-"]).arg(&app)).unwrap();
    app
}

#[cfg(target_os = "macos")]
#[test]
fn stage_checks_version_and_signature() {
    let dir = scratch("stage");
    let app = fake_app(&dir.join("build"), "0.2.0");
    let zip = dir.join("Quarter-0.2.0-aarch64.zip");
    run(Command::new("/usr/bin/ditto").args(["-c", "-k", "--keepParent"]).arg(&app).arg(&zip))
        .unwrap();

    let ok = r#"identifier "dev.quarter.test""#;
    let staged = stage(&zip, &dir.join("staged"), v("0.2.0"), ok).unwrap();
    assert!(staged.ends_with("Quarter.app"));

    let wrong_version = stage(&zip, &dir.join("staged"), v("0.3.0"), ok).unwrap_err();
    assert!(wrong_version.contains("expected 0.3.0"), "{wrong_version}");

    let other_team = r#"identifier "dev.quarter.test" and anchor apple generic"#;
    let rejected = stage(&zip, &dir.join("staged"), v("0.2.0"), other_team).unwrap_err();
    assert!(rejected.contains("signature"), "{rejected}");
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(target_os = "macos")]
#[test]
fn install_swaps_the_bundle_and_cleans_up() {
    let dir = scratch("install");
    let installed = fake_app(&dir.join("Applications"), "0.1.0");
    let staged = fake_app(&dir.join("staged"), "0.2.0");

    install(&staged, &installed).unwrap();

    assert_eq!(bundle_version(&installed).unwrap(), Some(v("0.2.0")));
    let left: Vec<_> = std::fs::read_dir(dir.join("Applications"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["Quarter.app"]);
    let _ = std::fs::remove_dir_all(dir);
}
