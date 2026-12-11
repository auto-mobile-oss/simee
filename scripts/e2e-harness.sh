#!/usr/bin/env bash
# The end-to-end method matrix on real devices (docs/development.md "End-to-end harness"):
# creates an iOS simulator and an Android AVD, calls every API method on each platform and
# backend (native, stock), then a smoke set through the CLI and the MCP server and the desktop's
# scriptable flags, deletes the devices, and writes report.json and report.md. Exits 1 on a
# regression from scripts/e2e/baseline.json, 2 on a setup error.
#
#   scripts/e2e-harness.sh --smoke                       # the smoke set (about 6 minutes)
#   scripts/e2e-harness.sh                               # every method (about 11 minutes)
#   scripts/e2e-harness.sh --simee dist/simee --platform android --only 'screenshot|tap'
#   scripts/e2e-harness.sh --update-baseline             # record this run as the baseline
#
# Needs an Apple-silicon Mac with Xcode (an iOS runtime) and the Android SDK (an API 36 arm64
# image; --android-image picks another), or Linux with KVM for Android only. Test apps: built by
# `scripts/ondevice-build.sh` into ondevice/out (or --ios-app / --android-apk); without them the
# rows that need one are skipped. Everything else: `--help`.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
# The Xcode simee uses, for simctl (the iOS stock backend) and the iOS runtimes.
if [ "$(uname -s)" = Darwin ]; then
  # shellcheck source=xcode-env.sh
  . "$here/xcode-env.sh"
fi
exec python3 -I "$here/e2e/harness.py" "$@"
