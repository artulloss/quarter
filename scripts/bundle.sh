#!/usr/bin/env bash
# Builds a release Quarter.app (menu bar only: LSUIElement) into dist/.
# Usage: scripts/bundle.sh
#
# Optional environment:
#   QUARTER_SIGN_IDENTITY  codesign identity, e.g. "Developer ID Application: Name (TEAMID)".
#                          Unset = the first "Developer ID Application" certificate in the
#                          keychain, else the first "Apple Development" one, else ad-hoc.
#                          "-" forces ad-hoc (the app will not self-update).
#
# A real certificate matters for the Keychain: macOS recognises a certificate-signed
# app across rebuilds, so "Always Allow" on the password prompt sticks. An ad-hoc
# build is a new app to the Keychain every time and asks again.
#   QUARTER_UPDATE_REPO    GitHub owner/name to take updates from. Defaults to the
#                          public release repo artulloss/quarter; empty = no updates.
#   QUARTER_PROVISIONING_PROFILE
#                          Developer ID provisioning profile for dev.quarter.app with the
#                          Time Sensitive Notifications capability. Defaults to
#                          signing/Quarter.provisionprofile (not in git). Without one,
#                          reminders are ordinary notifications: macOS refuses to launch
#                          an app that claims the entitlement with no profile behind it.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

export QUARTER_UPDATE_REPO="${QUARTER_UPDATE_REPO-artulloss/quarter}"

cargo build --release -p quarter

version="$(cargo metadata --no-deps --format-version 1 \
  | python3 -I -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"]=="quarter"))')"

app="dist/Quarter.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/quarter "$app/Contents/MacOS/quarter"
cp assets/Quarter.icns "$app/Contents/Resources/Quarter.icns"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>dev.quarter.app</string>
  <key>CFBundleName</key><string>Quarter</string>
  <key>CFBundleDisplayName</key><string>Quarter</string>
  <key>CFBundleExecutable</key><string>quarter</string>
  <key>CFBundleIconFile</key><string>Quarter.icns</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${version}</string>
  <key>CFBundleVersion</key><string>${version}</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict>
</plist>
PLIST

time_sensitive="off, no provisioning profile"
identity="${QUARTER_SIGN_IDENTITY-}"
if [[ -z "$identity" ]]; then
  identities="$(security find-identity -v -p codesigning 2>/dev/null || true)"
  identity="$(sed -nE 's/.*"(Developer ID Application: [^"]+)".*/\1/p' <<<"$identities" | head -1)"
  [[ -n "$identity" ]] || identity="$(sed -nE 's/.*"(Apple Development: [^"]+)".*/\1/p' <<<"$identities" | head -1)"
fi

if [[ -n "$identity" && "$identity" != "-" ]]; then
  # Hardened runtime, as for release. Notarization requires a secure timestamp
  # (needs the network), so release.sh sets QUARTER_SIGN_TIMESTAMP=1; local
  # builds skip it.
  timestamp="--timestamp=none"
  [[ "${QUARTER_SIGN_TIMESTAMP:-0}" == 1 ]] && timestamp="--timestamp"
  sign_args=(--force --options runtime "$timestamp" --sign "$identity")
  profile="${QUARTER_PROVISIONING_PROFILE:-$root/signing/Quarter.provisionprofile}"
  if [[ -n "${QUARTER_PROVISIONING_PROFILE:-}" && ! -f "$profile" ]]; then
    echo "error: no provisioning profile at $profile" >&2
    exit 1
  fi
  if [[ -f "$profile" && "$identity" == "Developer ID Application: "* ]]; then
    entitlements="$(mktemp)"
    trap 'rm -f "$entitlements"' EXIT
    # Claims only what the profile grants; fails if it is for another app or
    # lacks the capability.
    security cms -D -i "$profile" | python3 -I -c '
import plistlib, sys
granted = plistlib.loads(sys.stdin.buffer.read())["Entitlements"]
time_sensitive = "com.apple.developer.usernotifications.time-sensitive"
app_id = granted.get("com.apple.application-identifier", "")
if not app_id.endswith(".dev.quarter.app"):
    sys.exit(f"error: the provisioning profile is for {app_id!r}, not dev.quarter.app")
if not granted.get(time_sensitive):
    sys.exit("error: the provisioning profile lacks Time Sensitive Notifications")
keys = ("com.apple.application-identifier", "com.apple.developer.team-identifier", time_sensitive)
plistlib.dump({k: granted[k] for k in keys}, sys.stdout.buffer)
' > "$entitlements"
    cp "$profile" "$app/Contents/embedded.provisionprofile"
    sign_args+=(--entitlements "$entitlements")
    time_sensitive="on"
  fi
  codesign "${sign_args[@]}" "$app"
  signed="$identity"
else
  # Ad-hoc signature so Gatekeeper/TCC can identify the bundle locally.
  codesign --force --sign - --timestamp=none "$app" >/dev/null
  signed="ad-hoc"
fi

size="$(du -sh "$app" | cut -f1)"
echo "built $app ($size, v$version, signed: $signed, updates: ${QUARTER_UPDATE_REPO:-off}, time-sensitive notifications: $time_sensitive)"
