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
cp "$repo/scripts/lint.sh" "$fixture/scripts/lint.sh"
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

check "lint.sh refuses a linter it doesn't know" "$(
  not lint nonesuch
  echo $?
)"

if [[ $failures -gt 0 ]]; then
  echo "test-lint: $failures check(s) failed" >&2
  exit 1
fi
echo "test-lint: every installed linter passes a clean tree and fails its seeded defect"
