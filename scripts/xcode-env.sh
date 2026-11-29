#!/usr/bin/env bash
# Source this: sets DEVELOPER_DIR when the selected Xcode can't build for the simulator (no
# `xcode-select -s` yet, a dangling selection after renaming Xcode.app, or only the Command Line
# Tools) and an installed Xcode can. Same order as simee itself (sim_core::xcode): an explicit
# DEVELOPER_DIR wins, then the selection if it works, then the newest /Applications or
# ~/Applications Xcode*.app that has SimulatorKit (equal versions: not a beta app, then the
# lexically smaller path, as in sim_core::xcode). Changes nothing system-wide.

# A version as `major.minor.patch`, as sim_core::support::xcode_version reads it: a missing part
# is 0 (27.2 is 27.2.0) and a fourth part is dropped (27.2.0.1 is 27.2.0).
_simee_xcode_norm() {
  local a b c
  IFS=. read -r a b c _ <<<"$1"
  printf '%s.%s.%s' "${a:-0}" "${b:-0}" "${c:-0}"
}

# Is app A (version VA) a better pick than app B (version VB)? Newer version wins; at equal
# versions the app without "beta" in its name, then the lexically smaller path (sim_core::xcode).
_simee_xcode_better() {
  local a=$1 va=$2 b=$3 vb=$4 newest
  if [ "$va" != "$vb" ]; then
    newest=$(printf '%s\n%s\n' "$va" "$vb" | sort -V | tail -n 1)
    [ "$newest" = "$va" ]
    return
  fi
  local a_beta=0 b_beta=0
  case $(printf '%s' "${a##*/}" | tr '[:upper:]' '[:lower:]') in *beta*) a_beta=1 ;; *) ;; esac
  case $(printf '%s' "${b##*/}" | tr '[:upper:]' '[:lower:]') in *beta*) b_beta=1 ;; *) ;; esac
  if [ "$a_beta" != "$b_beta" ]; then
    [ "$a_beta" -lt "$b_beta" ]
    return
  fi
  [ "$a" \< "$b" ]
}

simee_xcode_env() {
  [ -z "${DEVELOPER_DIR:-}" ] || return 0
  [ "$(uname -s)" = Darwin ] || return 0
  local sel
  sel=$(/usr/bin/xcode-select -p 2>/dev/null || true)
  if [ -n "$sel" ] && {
    [ -e "${sel%/Contents/Developer}/Contents/SharedFrameworks/SimulatorKit.framework/SimulatorKit" ] ||
      [ -e "$sel/Library/PrivateFrameworks/SimulatorKit.framework/SimulatorKit" ]
  }; then
    return 0
  fi
  local best="" best_v="" app v
  for app in /Applications/Xcode*.app "${HOME:-/nonexistent}"/Applications/Xcode*.app; do
    [ -e "$app/Contents/SharedFrameworks/SimulatorKit.framework/SimulatorKit" ] ||
      [ -e "$app/Contents/Developer/Library/PrivateFrameworks/SimulatorKit.framework/SimulatorKit" ] || continue
    v=$(_simee_xcode_norm "$(/usr/bin/plutil -extract CFBundleShortVersionString raw "$app/Contents/version.plist" 2>/dev/null || echo 0)")
    if [ -z "$best" ] || _simee_xcode_better "$app" "$v" "$best" "$best_v"; then
      best=$app best_v=$v
    fi
  done
  if [ -n "$best" ]; then
    export DEVELOPER_DIR="$best/Contents/Developer"
    echo "xcode-env: using $best (the selected Xcode has no SimulatorKit)" >&2
  fi
}
simee_xcode_env
