#!/usr/bin/env bash
# The script and docs linters, each reading its config at the repository root:
#
#   scripts/lint.sh                 # every linter installed here; a missing one prints a skip line
#   scripts/lint.sh --require       # every linter; a missing one fails (CI)
#   scripts/lint.sh shfmt typos     # just these
#   scripts/lint.sh --changed       # shellcheck only over the scripts this change can affect (the
#                                   # pre-push gate's way; CI checks every script)
#
# Each tool, and what it reads:
#   - shellcheck: every shell script in the tree (.shellcheckrc). With --changed, the scripts
#     changed since the merge base and those that `source` one of the changed files (so a changed
#     library still checks its users); every script when .shellcheckrc, the shfmt-ignore list or
#     this script changed, or when git can't say what changed
#   - shfmt: the same scripts, as a diff against the style .editorconfig sets. When the local
#     version differs from the one CI pins, only the scripts changed since the merge base
#   - lychee: the Markdown's links to files in the tree and their anchors, offline (lychee.toml)
#   - typos: code and docs (_typos.toml)
#   - actionlint: the workflows, with shellcheck over their `run:` blocks when it is installed
#   - yamllint: every YAML file (.yamllint.yml)
#   - provenance: every fixture directory has a provenance.jsonc, bar the baseline's (#4111;
#     scripts/check-fixture-provenance.py)
#   - cmd-enum: rustfmt over simee's `Cmd` enum, which `cargo fmt` leaves alone because it is in a macro
#     call (apps/simee/src/cmd_parts.rs)
#
# Shell scripts are the tracked and new files shfmt takes for shell (*.sh, a sh or bash
# shebang), minus those .editorconfig marks `ignore = true`, so listing them needs shfmt.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1
# shellcheck source=cores.sh
. scripts/cores.sh

all=(shellcheck shfmt lychee typos actionlint yamllint provenance cmd-enum)
require=0
changed_only=0
tools=()
for a in "$@"; do
  case $a in
    --require) require=1 ;;
    --changed) changed_only=1 ;;
    shellcheck | shfmt | lychee | typos | actionlint | yamllint | provenance | cmd-enum) tools+=("$a") ;;
    *)
      echo "usage: scripts/lint.sh [--require] [--changed] [${all[*]}]..." >&2
      exit 2
      ;;
  esac
done
[[ ${#tools[@]} -gt 0 ]] || tools=("${all[@]}")

# Tracked and new (unignored) files that exist; shfmt keeps the shell ones. Listed once per run:
# the shellcheck and shfmt runs both read the list, and walking 11k tracked files twice is most of shfmt's
# time. `load_shell_list` runs in the main shell, since a pipeline's subshell would lose the cache.
shell_list=
shell_list_loaded=0
load_shell_list() {
  [[ $shell_list_loaded == 1 ]] && return
  shell_list=$(git ls-files -z --cached --others --exclude-standard | while IFS= read -r -d '' f; do
    [[ -f $f ]] && printf '%s\0' "$f"
  done | xargs -0 shfmt --apply-ignore -f)
  shell_list_loaded=1
}
shell_files() {
  printf '%s\n' "$shell_list"
}

# Each script is checked with its `source`d files followed (.shellcheckrc), about a second of CPU
# apiece, so the scripts go to one shellcheck per CPU (per granted core in a waaagh grant), a few
# files each.
run_shellcheck() {
  local jobs files
  jobs=$(cores)
  files=$(shell_files)
  if [[ $changed_only == 1 ]]; then
    files=$(shellcheck_scope)
    if [[ -z $files ]]; then
      echo "lint: shellcheck: no shell script changed, and none sources a changed file (CI checks them all)"
      return 0
    fi
  fi
  printf '%s\n' "$files" | xargs -P "$jobs" -n 4 shellcheck
}

# The shfmt version CI pins (.github/actions/lint-tools/action.yml). A different local one
# formats some constructs differently (3.15 wants `;` before a one-line function's `}`), so on a
# mismatch shfmt only judges the scripts this change touches, and says so (#2322).
pinned_shfmt() {
  sed -n 's/.*shfmt@\([0-9][0-9.]*\).*/\1/p' .github/actions/lint-tools/action.yml | head -n 1
}
# Files changed since the merge base with origin/main, plus uncommitted and new ones; empty when
# git can't say. No renames: a moved file is its old path and its new one.
changed_paths() {
  local base
  base=$(git merge-base HEAD origin/main 2>/dev/null || git rev-parse HEAD~1 2>/dev/null || echo HEAD)
  (
    git diff --no-renames --name-only "$base"...HEAD
    git diff --no-renames --name-only HEAD
    git ls-files --others --exclude-standard
  ) 2>/dev/null | sort -u
}
# Shell scripts changed since the merge base with origin/main, plus uncommitted and new ones.
changed_shell_files() {
  local changed
  changed=$(changed_paths)
  shell_files | while IFS= read -r f; do
    grep -qxF "$f" <<<"$changed" && printf '%s\n' "$f"
  done
}
# What shellcheck has to read for this change: the scripts it changed, and every script that
# sources a changed file (a script's findings can change only through what it reads, and it reads
# what it `source`s: .shellcheckrc's external-sources). All of them when the config or the list of
# ignored scripts changed (they change what every script says), or when git named no change.
shellcheck_scope() {
  local changed names
  changed=$(changed_paths)
  if [[ -z $changed ]] || grep -qxE '\.shellcheckrc|\.editorconfig|scripts/lint\.sh' <<<"$changed"; then
    shell_files
    return
  fi
  names=$(while IFS= read -r f; do basename "$f"; done <<<"$changed" | sort -u)
  shell_files | while IFS= read -r f; do
    # `source x`, `. x`, or a `# shellcheck source=x` directive that names a changed file. The
    # lines are taken first: grep -q on the end of a pipe can end it early (a pipefail failure).
    local sourced
    sourced=$(grep -E '(^|[;&|[:space:]])(source|\.)[[:space:]]|shellcheck[[:space:]]+source=' "$f" 2>/dev/null)
    if grep -qxF "$f" <<<"$changed" || grep -qFf <(printf '%s\n' "$names") <<<"$sourced"; then
      printf '%s\n' "$f"
    fi
  done
}

run_shfmt() {
  local pin have files
  pin=$(pinned_shfmt)
  have=$(shfmt --version 2>/dev/null | sed 's/^v//')
  if [[ -z $pin || $pin == "$have" ]]; then
    shell_files | xargs shfmt -d
    return
  fi
  echo "lint: shfmt: local $have, CI pins $pin; checking only the scripts changed since the merge base (CI checks them all)" >&2
  files=$(changed_shell_files)
  [[ -z $files ]] || printf '%s\n' "$files" | xargs shfmt -d
}

# The enum alone, from its first line to the `}` in the first column, formatted as the tree is (rustfmt.toml).
run_cmd_enum() {
  local file=apps/simee/src/main.rs first body diff status
  first=$(grep -n -m 1 '^enum Cmd {$' "$file" | cut -d: -f1)
  if [[ -z $first ]]; then
    echo "lint: cmd-enum: no line \`enum Cmd {\` in $file: if the enum moved or was renamed, change run_cmd_enum in scripts/lint.sh" >&2
    return 1
  fi
  body=$(tail -n "+$first" "$file" | sed '/^}$/q')
  # From stdin, `rustfmt --check` prints a diff and still exits 0: any output is a finding.
  diff=$(rustfmt --check --edition 2024 --config-path . <<<"$body" 2>&1)
  status=$?
  if [[ $status != 0 || -n $diff ]]; then
    printf '%s\n' "$diff"
    echo "lint: cmd-enum: make the changes above in $file by hand (\`cargo fmt\` doesn't reach this enum); line 1 there is line $first of the file" >&2
    return 1
  fi
}

failed=0
for tool in "${tools[@]}"; do
  needs=("$tool")
  [[ $tool == provenance ]] && needs=(python3 git)
  [[ $tool == cmd-enum ]] && needs=(rustfmt)
  [[ $tool == shellcheck ]] && needs+=(shfmt)
  missing=
  for bin in "${needs[@]}"; do
    command -v "$bin" >/dev/null 2>&1 || missing+="$bin "
  done
  if [[ -n $missing ]]; then
    if [[ $require == 1 ]]; then
      echo "lint: $tool: ${missing}not installed" >&2
      failed=1
    else
      echo "lint: $tool: skipped (${missing}not installed)"
    fi
    continue
  fi
  case $tool in
    shellcheck | shfmt) load_shell_list ;;
    *) ;;
  esac
  case $tool in
    shellcheck) run_shellcheck ;;
    shfmt) run_shfmt ;;
    lychee) lychee . ;;
    typos) typos ;;
    actionlint) actionlint ;;
    yamllint) yamllint --strict . ;;
    provenance) python3 -I scripts/check-fixture-provenance.py ;;
    cmd-enum) run_cmd_enum ;;
    *) false ;;
  esac
  status=$?
  if [[ $status == 0 ]]; then
    echo "lint: $tool: ok"
  else
    echo "lint: $tool: FAILED" >&2
    failed=1
  fi
done
exit "$failed"
