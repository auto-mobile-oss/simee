#!/usr/bin/env bash
# Shared by the gate's shims (scripts/automobile-gate.sh, #3346): record one call as a JSON line
# in $SIMEE_GATE_LOG and print the refusal. Sourced, never run.

gate_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

# gate_json <string>: the string as a JSON string literal (quotes, backslashes, control bytes).
gate_json() {
  local s=$1 out='' c i
  s=${s//\\/\\\\}
  s=${s//\"/\\\"}
  s=${s//$'\n'/\\n}
  s=${s//$'\r'/\\r}
  s=${s//$'\t'/\\t}
  for ((i = 0; i < ${#s}; i++)); do
    c=${s:i:1}
    if [[ $c < ' ' ]]; then
      out+=$(printf '\\u%04x' "'$c")
    else
      out+=$c
    fi
  done
  printf '"%s"' "$out"
}

# gate_parent: the command line of the process that ran the shim.
gate_parent() {
  if [ -r "/proc/$PPID/cmdline" ]; then
    tr '\0' ' ' <"/proc/$PPID/cmdline"
  else
    ps -o command= -p "$PPID" 2>/dev/null || true
  fi
}

# gate_from_simee: whether simee itself ran the shim. Its stock path may use adb and simctl (#2489
# gates AutoMobile's own calls), so those go to the real tool and are not recorded, unless the gate
# runs with --simee, which is there to catch them (#4749).
gate_from_simee() {
  local exe
  [ -z "${SIMEE_GATE_SIMEE:-}" ] || return 1
  exe=$(readlink "/proc/$PPID/exe" 2>/dev/null || ps -o comm= -p "$PPID" 2>/dev/null || true)
  case ${exe##*/} in
    simee | emu) return 0 ;;
    *) return 1 ;;
  esac
}

# gate_record <tool> <argv...>: `step` is what the harness was running (the file SIMEE_GATE_STEP_FILE
# names holds it), so the report can say which AutoMobile tool made the call.
gate_record() {
  local tool=$1 argv='' a step=''
  shift
  if [ -n "${SIMEE_GATE_STEP_FILE:-}" ] && [ -r "$SIMEE_GATE_STEP_FILE" ]; then
    step=$(<"$SIMEE_GATE_STEP_FILE")
  fi
  for a in "$@"; do
    argv+=${argv:+,}$(gate_json "$a")
  done
  [ -n "${SIMEE_GATE_LOG:-}" ] || return 0
  printf '{"tool":%s,"argv":[%s],"cwd":%s,"parent":%s,"step":%s}\n' \
    "$(gate_json "$tool")" "$argv" "$(gate_json "$PWD")" "$(gate_json "$(gate_parent)")" "$(gate_json "$step")" \
    >>"$SIMEE_GATE_LOG"
}

# gate_refuse <tool>: say which gate stopped the call and exit 127 (command not found).
gate_refuse() {
  echo "simee automobile gate: '$1' is not allowed here (#2489): nothing under the gate may shell out to it." \
    "The call was recorded in ${SIMEE_GATE_LOG:-<no SIMEE_GATE_LOG>}." >&2
  exit 127
}

# gate_real_path: PATH without the shim directory, for passing a call through.
gate_real_path() {
  local p out='' IFS=:
  for p in $PATH; do
    [ "$p" = "$gate_dir" ] || out+=${out:+:}$p
  done
  printf '%s' "$out"
}
