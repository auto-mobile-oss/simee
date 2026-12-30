#!/usr/bin/env bash
# Source this: sets DEVELOPER_DIR when the selected Xcode can't build for the simulator (no
# `xcode-select -s` yet, a dangling selection after renaming Xcode.app, or only the Command Line
# Tools) and an installed Xcode can. Same order as simee itself (sim_core::xcode): an explicit
# DEVELOPER_DIR wins, then the release the working directory's project names (`.xcode-version`, or
# `xcode` in `.simee/tooling.toml`; sim_apple_tooling::project_xcode), then simee's own pin (`simee tooling xcode <path>`, the file `xcode-pin` in
# simee's state directory) if it still has SimulatorKit, then the selection if it works, then the newest /Applications or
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

# Does developer directory $1 have SimulatorKit (Xcode 27 keeps it in the app's SharedFrameworks)?
_simee_xcode_has_kit() {
  [ -e "${1%/Contents/Developer}/Contents/SharedFrameworks/SimulatorKit.framework/SimulatorKit" ] ||
    [ -e "$1/Library/PrivateFrameworks/SimulatorKit.framework/SimulatorKit" ]
}

# simee's pinned developer directory (sim_core::xcode_host::read_pin): the first line of
# `<state dir>/xcode-pin`, trailing slashes dropped; prints nothing when there is none.
_simee_xcode_pin() {
  local dir pin=""
  if [ -n "${SIMEE_STATE_DIR:-}" ]; then
    dir=$SIMEE_STATE_DIR
  elif [ -n "${HOME:-}" ]; then
    dir="$HOME/Library/Application Support/simee"
  else
    return 0
  fi
  [ -r "$dir/xcode-pin" ] || return 0
  IFS= read -r pin <"$dir/xcode-pin" || true
  while [ "${pin%/}" != "$pin" ]; do pin=${pin%/}; done
  printf '%s' "$pin"
}

# Is app $1 a beta by its name?
_simee_xcode_beta() {
  case $(printf '%s' "${1##*/}" | tr '[:upper:]' '[:lower:]') in *beta*) echo 1 ;; *) echo 0 ;; esac
}

# Is $1 a regular file of at most 64 KB that can be read, as xcode_version::read_small wants it?
_simee_xcode_small() {
  [ -f "$1" ] && [ -r "$1" ] && [ "$(wc -c <"$1")" -le 65536 ]
}

# The project's file and what it says, as `<file><tab><release>`; the release is empty when the file
# doesn't say one. The nearest directory at or above the working one decides, up to the home folder or a
# repository's root. Of a TOML file only the top-level `xcode = "..."` line is read, so one that is
# broken elsewhere, which simee passes over, still selects here.
_simee_xcode_project() {
  local dir home="" file line
  dir=$(pwd -P 2>/dev/null) || return 0
  [ -z "${HOME:-}" ] || home=$(CDPATH='' cd -- "$HOME" 2>/dev/null && pwd -P) || home=""
  while :; do
    file="${dir%/}/.xcode-version"
    if [ -e "$file" ]; then
      line=""
      if _simee_xcode_small "$file"; then
        line=$(LC_ALL=C awk '{ sub(/^\357\273\277/, ""); gsub(/^[ \t\r]+|[ \t\r]+$/, "") }
          $0 != "" && !/^#/ { print; exit }' "$file")
      fi
      printf '%s\t%s\n' "$file" "$line"
      return 0
    fi
    file="${dir%/}/.simee/tooling.toml"
    if [ -e "$file" ]; then
      line="xcode"
      if _simee_xcode_small "$file"; then
        line=$(LC_ALL=C awk '/^[ \t]*\[/ { exit } /^[ \t]*xcode[ \t]*=/ { print; exit }' "$file")
      fi
      if [ -n "$line" ]; then # a file with no `xcode` says nothing: look further up
        line=$(printf '%s\n' "$line" | LC_ALL=C sed -n -e 's/^[^=]*=[ \t]*"\([^"]*\)".*/\1/p' -e "s/^[^=]*=[ \t]*'\([^']*\)'.*/\1/p")
        printf '%s\t%s\n' "$file" "$line"
        return 0
      fi
    fi
    if [ "$dir" = "$home" ] || [ "$dir" = / ] || [ -e "$dir/.git" ]; then return 0; fi
    dir=${dir%/*}
    dir=${dir:-/}
  done
}

# The developer directory for release $1, as `<directory><tab><version><tab><1 if a beta is had for a
# final release or the reverse, else 0>`, from simee's pin $2, the
# selection $3 and the installed apps; nothing when there is none. The release itself, else the
# newest installed one of its major that is newer, a beta only when no final one is.
_simee_xcode_for() {
  local release=$1 want wants_beta=0 rank=0 dir app v off list="" betas newest=""
  want=$(_simee_xcode_norm "${release%%[[:space:]]*}")
  case $(printf '%s' "$release" | tr '[:upper:]' '[:lower:]') in *beta*) wants_beta=1 ;; *) ;; esac
  for dir in "$2" "$3" /Applications/Xcode*.app "${HOME:-/nonexistent}"/Applications/Xcode*.app "${SIMEE_XCODE_DIR:-/nonexistent}"/Xcode*.app; do
    rank=$((rank < 3 ? rank + 1 : 3)) # the pin, the selection, then every app alike
    [ "$rank" -lt 3 ] || dir="$dir/Contents/Developer"
    dir=${dir%/}
    app=${dir%/Contents/Developer}
    if [ -z "$dir" ] || ! _simee_xcode_has_kit "$dir"; then continue; fi
    v=$(/usr/bin/plutil -extract CFBundleShortVersionString raw "$app/Contents/version.plist" 2>/dev/null) || continue
    list+="$(_simee_xcode_norm "$v")"$'\t'"$(_simee_xcode_beta "$app")"$'\t'"$rank"$'\t'"$dir"$'\n'
  done
  if ! printf '%s' "$list" | cut -f1 | grep -qxF "$want"; then
    for betas in 0 1; do
      newest=$(printf '%s' "$list" | awk -F '[.\t]' -v major="${want%%.*}" -v betas="$betas" '$1 == major && $4 <= betas' | cut -f1 | sort -V | tail -n 1)
      if [ -n "$newest" ] && [ "$(printf '%s\n%s\n' "$want" "$newest" | sort -V | tail -n 1)" = "$newest" ]; then break; fi
      newest=""
    done
    [ -n "$newest" ] || return 0
    want=$newest wants_beta=0
  fi
  while IFS=$'\t' read -r v off rank dir; do
    [ "$v" != "$want" ] || printf '%s\t%s\t%s\t%s\n' "$((off != wants_beta))" "$rank" "$dir" "$v"
  done <<<"$list" | LC_ALL=C sort -t $'\t' -k1,1n -k2,2n -k3,3 | awk -F '\t' 'NR == 1 { print $3 "\t" $4 "\t" $1 }'
}

# Sets DEVELOPER_DIR to the Xcode the project names (simee's pin is $1, the selection $2). Fails
# when no file names one or it can't be had, which it says.
_simee_xcode_use_project() {
  local found file release got v off dir
  found=$(_simee_xcode_project)
  [ -n "$found" ] || return 1
  file=${found%%$'\t'*}
  release=${found#*$'\t'}
  if ! [[ ${release%%[[:space:]]*} =~ ^[0-9]+(\.[0-9]+){0,2}$ ]]; then
    echo "xcode-env: warning: $file doesn't name an Xcode release like 27.2: passed over" >&2
    return 1
  fi
  got=$(_simee_xcode_for "$release" "$1" "$2")
  if [ -z "$got" ]; then
    echo "xcode-env: warning: $file pins Xcode $release, and neither it nor a newer ${release%%.*}.x is installed: passed over" >&2
    return 1
  fi
  IFS=$'\t' read -r dir v off <<<"$got"
  export DEVELOPER_DIR="$dir"
  if [ "$v" = "$(_simee_xcode_norm "${release%%[[:space:]]*}")" ] && [ "$off" = 1 ]; then
    echo "xcode-env: warning: $file pins Xcode $release, and by its name $DEVELOPER_DIR is a beta for a final release or the reverse" >&2
  elif [ "$v" = "$(_simee_xcode_norm "${release%%[[:space:]]*}")" ]; then
    echo "xcode-env: using $DEVELOPER_DIR ($file pins Xcode $release)" >&2
  else
    echo "xcode-env: warning: $file pins Xcode $release, which isn't installed: using $v at $DEVELOPER_DIR" >&2
  fi
}

simee_xcode_env() {
  [ -z "${DEVELOPER_DIR:-}" ] || return 0
  [ "$(uname -s)" = Darwin ] || return 0
  local pin sel
  pin=$(_simee_xcode_pin)
  sel=$(/usr/bin/xcode-select -p 2>/dev/null || true)
  if _simee_xcode_use_project "$pin" "$sel"; then return 0; fi
  if [ -n "$pin" ] && _simee_xcode_has_kit "$pin"; then
    export DEVELOPER_DIR="$pin"
    echo "xcode-env: using $pin (simee's Xcode pin)" >&2
    return 0
  fi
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
