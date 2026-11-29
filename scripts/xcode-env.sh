#!/usr/bin/env bash
# Source this: sets DEVELOPER_DIR when the selected Xcode can't build for the simulator (no
# `xcode-select -s` yet, a dangling selection after renaming Xcode.app, or only the Command Line
# Tools) and an installed Xcode can. Same order as simee itself (sim_core::xcode): an explicit
# DEVELOPER_DIR wins, then the selection if it works, then the newest /Applications or
# ~/Applications Xcode*.app that has SimulatorKit. Changes nothing system-wide.

simee_xcode_env() {
  [ -z "${DEVELOPER_DIR:-}" ] || return 0
  [ "$(uname -s)" = Darwin ] || return 0
  local sel
  sel=$(/usr/bin/xcode-select -p 2>/dev/null || true)
  if [ -n "$sel" ] && [ -e "${sel%/Contents/Developer}/Contents/SharedFrameworks/SimulatorKit.framework/SimulatorKit" ] ||
    [ -n "$sel" ] && [ -e "$sel/Library/PrivateFrameworks/SimulatorKit.framework/SimulatorKit" ]; then
    return 0
  fi
  local best="" best_v="" app v
  for app in /Applications/Xcode*.app "$HOME"/Applications/Xcode*.app; do
    [ -e "$app/Contents/SharedFrameworks/SimulatorKit.framework/SimulatorKit" ] ||
      [ -e "$app/Contents/Developer/Library/PrivateFrameworks/SimulatorKit.framework/SimulatorKit" ] || continue
    v=$(/usr/bin/plutil -extract CFBundleShortVersionString raw "$app/Contents/version.plist" 2>/dev/null || echo 0)
    if [ -z "$best" ] || [ "$(printf '%s\n%s\n' "$best_v" "$v" | sort -V | tail -n 1)" = "$v" ]; then
      best=$app best_v=$v
    fi
  done
  if [ -n "$best" ]; then
    export DEVELOPER_DIR="$best/Contents/Developer"
    echo "xcode-env: using $best (the selected Xcode has no SimulatorKit)" >&2
  fi
}
simee_xcode_env
