#!/bin/bash
# shellcheck disable=SC2034 # the scripts that source this use the variables
# Sourced by the commands in ../ios-host-app.md: the runtime, the toolchain and the output directory.
export DEVELOPER_DIR=${DEVELOPER_DIR:-/Applications/Xcode-27.2.0.app/Contents/Developer}
for R in /private/var/run/com.apple.security.cryptexd/mnt/*/Library/Developer/CoreSimulator/Profiles/Runtimes/"${RUNTIME:-iOS 27.2}".simruntime/Contents/Resources/RuntimeRoot; do break; done
RUNTIME_VERSION=$(plutil -extract ProductVersion raw "$R/System/Library/CoreServices/SystemVersion.plist")
RUNTIME_BUILD=$(plutil -extract ProductBuildVersion raw "$R/System/Library/CoreServices/SystemVersion.plist")
export RUNTIME_VERSION RUNTIME_BUILD
# iOS 27's runtime brings its shared library cache; for iOS 26 CoreSimulator makes one on the Mac. Without it an app takes 170 MB more.
unset SHARED_CACHE
if [ ! -d "$R/System/Library/Caches/com.apple.dyld" ]; then
  for SHARED_CACHE in /Library/Developer/CoreSimulator/Caches/dyld/"$(sw_vers -buildVersion)"/*."$RUNTIME_BUILD"; do export SHARED_CACHE; done
fi
O=${OUT:-${TMPDIR:-/tmp}/ios-host-app}
H=$O/home
mkdir -p "$H/tmp" "$H/Library/Preferences" "$H/Library/Caches" "$H/Documents"
T=arm64-apple-ios18.0-simulator
