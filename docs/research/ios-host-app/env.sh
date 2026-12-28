#!/bin/bash
# shellcheck disable=SC2034 # the scripts that source this use the variables
# Sourced by the commands in ../ios-host-app.md: the runtime, the toolchain and the output directory.
export DEVELOPER_DIR=${DEVELOPER_DIR:-/Applications/Xcode-27.2.0.app/Contents/Developer}
for R in /private/var/run/com.apple.security.cryptexd/mnt/com.apple.iPhoneOS.SimulatorRuntime-*/Library/Developer/CoreSimulator/Profiles/Runtimes/"${RUNTIME:-iOS 27.2}".simruntime/Contents/Resources/RuntimeRoot; do break; done
O=${OUT:-${TMPDIR:-/tmp}/ios-host-app}
H=$O/home
mkdir -p "$H/tmp" "$H/Library/Preferences" "$H/Library/Caches" "$H/Documents"
T=arm64-apple-ios18.0-simulator
