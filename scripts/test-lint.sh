#!/usr/bin/env bash
# scripts/lint.sh against a fixture repository (any host): each linter passes a clean tree and
# fails a tree with one seeded defect, so a speed-up of lint.sh (the shell list read once, the
# scripts split over every CPU) can't turn a linter into a no-op. A linter not installed here is
# a skip line, as it is in lint.sh.
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/.." && pwd)"
work=$(mktemp -d "${TMPDIR:-/tmp}/simee-test-lint.XXXXXX")
trap 'rm -rf "$work"' EXIT

failures=0
check() {
  if [[ $2 == 0 ]]; then
    echo "ok: $1"
  else
    echo "FAIL: $1"
    failures=$((failures + 1))
  fi
}
ok() { "$@" >/dev/null 2>&1; }
not() { ! "$@" >/dev/null 2>&1; }

fixture="$work/repo"
mkdir -p "$fixture/scripts" "$fixture/docs" "$fixture/.github/workflows"
cp "$repo/scripts/lint.sh" "$repo/scripts/cores.sh" "$fixture/scripts/"
for config in .shellcheckrc .editorconfig _typos.toml .yamllint.yml lychee.toml; do
  [[ -f $repo/$config ]] && cp "$repo/$config" "$fixture/$config"
done
cat >"$fixture/scripts/ok.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
name=${1:-world}
echo "hello $name"
SH
cat >"$fixture/docs/a.md" <<'MD'
# A

See [b](b.md).
MD
printf '# B\n' >"$fixture/docs/b.md"
cat >"$fixture/.github/workflows/ci.yml" <<'YML'
---
name: ci
"on": push
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: echo hello
YML
# .yamllint.yml reads both of these.
printf '' >"$fixture/.gitignore"
printf '' >"$fixture/.yamllint-ignore"
git -C "$fixture" init -q
git -C "$fixture" add -A

lint() { (cd "$fixture" && bash scripts/lint.sh "$@"); }

# Seeds one defect, runs one linter, takes the defect out again.
seed() { # tool, file, content
  local tool=$1 file=$2 content=$3 status=0
  mkdir -p "$(dirname "$fixture/$file")"
  printf '%s' "$content" >"$fixture/$file"
  git -C "$fixture" add -A
  not lint "$tool" || status=1
  rm -f "$fixture/$file"
  git -C "$fixture" add -A
  return $status
}

for tool in shellcheck shfmt lychee typos actionlint yamllint; do
  needs=$tool
  [[ $tool == shellcheck ]] && needs="$tool shfmt"
  missing=
  for bin in $needs; do command -v "$bin" >/dev/null 2>&1 || missing="$missing$bin "; done
  if [[ -n $missing ]]; then
    echo "skip: $tool (${missing}not installed)"
    continue
  fi
  check "$tool passes the clean fixture" "$(
    ok lint "$tool"
    echo $?
  )"
done

have() { command -v "$1" >/dev/null 2>&1; }
if have shellcheck && have shfmt; then
  # SC2086: an unquoted variable.
  check "shellcheck fails an unquoted expansion" "$(
    seed shellcheck scripts/bad.sh $'#!/usr/bin/env bash\nset -euo pipefail\nname=${1:-world}\necho $name\n'
    echo $?
  )"
  # A style problem only: shellcheck has nothing to say about indentation.
  check "shfmt fails a script off the editorconfig style" "$(
    seed shfmt scripts/ugly.sh $'#!/usr/bin/env bash\nset -euo pipefail\nif true; then\n        echo hi\nfi\n'
    echo $?
  )"
  # Scripts go to shellcheck in batches over several processes: the bad one is found in whichever
  # batch it lands.
  extra=()
  for i in 1 2 3 4 5 6 7 8 9; do
    cp "$fixture/scripts/ok.sh" "$fixture/scripts/ok$i.sh"
    extra+=("$fixture/scripts/ok$i.sh")
  done
  git -C "$fixture" add -A
  check "shellcheck finds the one bad script among ten" "$(
    seed shellcheck scripts/zzz-bad.sh $'#!/usr/bin/env bash\nset -euo pipefail\nname=${1:-world}\necho $name\n'
    echo $?
  )"
  rm -f "${extra[@]}"
  git -C "$fixture" add -A
fi
have lychee && check "lychee fails a link to a file that isn't there" "$(
  seed lychee docs/c.md $'# C\n\nSee [gone](nowhere.md).\n'
  echo $?
)"
# The misspelling is built here, in two pieces, so typos doesn't flag this file.
misspelled=rec"ieve"
have typos && check "typos fails a misspelling" "$(
  seed typos docs/typo.md "# Typo

This will $misspelled the value.
"
  echo $?
)"
have actionlint && check "actionlint fails an undefined context" "$(
  seed actionlint .github/workflows/bad.yml $'---\nname: bad\n"on": push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ${{ nothing.here }}\n'
  echo $?
)"
have yamllint && check "yamllint fails bad indentation and trailing spaces" "$(
  seed yamllint config.yml $'---\nkey:\n      - a   \n  - b\n'
  echo $?
)"

# The gate's `lint.sh --changed shellcheck`: it reads the scripts the change touches and the
# ones that source a changed file, and every script when the config changed. The skip never hides a
# script whose inputs changed.
if have shellcheck && have shfmt; then
  cat >"$fixture/scripts/lib.sh" <<'SH'
#!/usr/bin/env bash
LIB_NAME=world
SH
  cat >"$fixture/scripts/user.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
echo "hello ${LIB_NAME}"
SH
  # Committed before the change, so `--changed` doesn't read it: only a full run finds it.
  printf '%s' $'#!/usr/bin/env bash\nset -euo pipefail\nname=${1:-world}\necho $name\n' >"$fixture/scripts/old-bad.sh"
  # Names lib.sh without sourcing it: a changed lib.sh can't change what shellcheck says of it.
  printf '%s' $'#!/usr/bin/env bash\nset -euo pipefail\nname=${1:-world}\n# see lib.sh\necho $name\n' >"$fixture/scripts/mention.sh"
  git -C "$fixture" add -A
  git -C "$fixture" -c user.name=test -c user.email=test@example.com commit -q -m baseline
  git -C "$fixture" update-ref refs/remotes/origin/main HEAD
  # Whether lint.sh's output (stdout and stderr) has a word: the output is captured whole first,
  # so grep -q's early exit can't break the pipe.
  says() { # word, lint.sh arguments
    local word=$1 captured
    shift
    captured=$(cd "$fixture" && bash scripts/lint.sh "$@" 2>&1)
    grep -q -- "$word" <<<"$captured"
  }

  # A change that no script names: a doc. (With no change at all, git can't say, and every script is read.)
  printf '\nmore\n' >>"$fixture/docs/a.md"
  check "shellcheck --changed reads nothing when no script changed or sources a changed file" "$(
    says "no shell script changed" --changed shellcheck
    echo $?
  )"
  check "a full shellcheck still finds the committed defect" "$(
    not lint shellcheck
    echo $?
  )"
  printf '%s' $'#!/usr/bin/env bash\nset -euo pipefail\nname=${1:-world}\necho $name\n' >"$fixture/scripts/new-bad.sh"
  check "shellcheck --changed fails a changed script with a defect" "$(
    says "new-bad.sh" --changed shellcheck
    echo $?
  )"
  rm "$fixture/scripts/new-bad.sh"
  # Removing what lib.sh defines makes user.sh, which is unchanged, read an unset name (SC2154).
  printf '#!/usr/bin/env bash\n' >"$fixture/scripts/lib.sh"
  check "shellcheck --changed also reads the script that sources a changed one" "$(
    says "user.sh" --changed shellcheck
    echo $?
  )"
  check "shellcheck --changed leaves a script that only mentions the changed file" "$(
    says "mention.sh" --changed shellcheck
    echo $((1 - $?))
  )"
  git -C "$fixture" checkout -q -- scripts/lib.sh
  printf '# edited\n' >>"$fixture/.shellcheckrc"
  check "shellcheck --changed reads every script when .shellcheckrc changed" "$(
    says "old-bad.sh" --changed shellcheck
    echo $?
  )"
  git -C "$fixture" checkout -q -- .shellcheckrc docs/a.md

  # A local shfmt other than CI's pin judges only the changed scripts. The pin is read from the real
  # lint-tools action, given a version nobody has: the check fails when the pin moves elsewhere.
  mkdir -p "$fixture/.github/actions/lint-tools"
  sed 's/shfmt@[0-9.]*/shfmt@0.0.1/' "$repo/.github/actions/lint-tools/action.yml" >"$fixture/.github/actions/lint-tools/action.yml"
  printf '%s' $'#!/usr/bin/env bash\nif true; then\n        echo hi\nfi\n' >"$fixture/scripts/old-ugly.sh"
  git -C "$fixture" add -A
  git -C "$fixture" -c user.name=test -c user.email=test@example.com commit -q -m ugly
  git -C "$fixture" update-ref refs/remotes/origin/main HEAD
  check "lint.sh finds the shfmt version CI pins" "$(
    says "CI pins 0.0.1" shfmt
    echo $?
  )"
  check "shfmt at another version leaves an unchanged script" "$(
    ok lint shfmt
    echo $?
  )"
  printf '# edited\n' >>"$fixture/scripts/old-ugly.sh"
  check "shfmt at another version still fails a changed script" "$(
    not lint shfmt
    echo $?
  )"
fi

# rustfmt over the `Cmd` enum, which sits in a macro call.
if have rustfmt; then
  cp "$repo/rustfmt.toml" "$fixture/rustfmt.toml"
  mkdir -p "$fixture/apps/simee/src"
  cmd_enum() { # the enum's name, a field's indentation
    printf 'split! {\nenum %s {\n    /// Lists.\n    List {\n        /// As JSON.\n%sjson: bool,\n    },\n}\n}\n' "$1" "$2" >"$fixture/apps/simee/src/main.rs"
  }
  refuses() { # what lint.sh says when it fails
    local out
    ! out=$(lint cmd-enum 2>&1) && [[ $out == *"$1"* ]]
  }
  cmd_enum Cmd '        '
  check "cmd-enum passes a formatted enum" "$(
    ok lint cmd-enum
    echo $?
  )"
  cmd_enum Cmd '  '
  check "cmd-enum fails a badly indented field and says where it is" "$(
    refuses "line 1 there is line 2 of the file"
    echo $?
  )"
  cmd_enum Command '        '
  check "cmd-enum fails when there is no such enum" "$(
    refuses "no line"
    echo $?
  )"
else
  echo "skip: cmd-enum (rustfmt not installed)"
fi

check "lint.sh refuses a linter it doesn't know" "$(
  not lint nonesuch
  echo $?
)"

if [[ $failures -gt 0 ]]; then
  echo "test-lint: $failures check(s) failed" >&2
  exit 1
fi
echo "test-lint: every installed linter passes a clean tree and fails its seeded defect"
