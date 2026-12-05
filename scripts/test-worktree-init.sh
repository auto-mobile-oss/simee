#!/usr/bin/env bash
# Tests for scripts/worktree-init.sh (#1771): refusals, path handling (spaces), which
# fingerprints are stripped (workspace members only, split at the last `-`), and the stale-content
# case the strip exists for. `uname`, `cp` and `cargo` are fakes on PATH, so it runs on any host
# with bash, git and python3; the real clonefile is only exercised on a Mac.
#
#   scripts/test-worktree-init.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tool=$here/worktree-init.sh
work=$(mktemp -d "${TMPDIR:-/tmp}/test-worktree-init.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then
    echo "ok   $1"
  else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }
exists() { [ -e "$1" ]; }
gone() { [ ! -e "$1" ]; }

fakes=$work/fakes
mkdir -p "$fakes"
cat >"$fakes/uname" <<'F'
#!/bin/sh
echo "${FAKE_UNAME:-Darwin}"
F
# A cp that takes -c like macOS and copies; FAKE_CP_FAIL makes the clone fail like a non-APFS volume.
cat >"$fakes/cp" <<'F'
#!/bin/sh
[ -z "$FAKE_CP_FAIL" ] || exit 1
shift
exec /bin/cp "$@"
F
# `cargo metadata`: the packages of the workspace in the current directory, from its `members` file:
# a name alone is a path package (`"source":null`), `name registry` one from a registry.
cat >"$fakes/cargo" <<'F'
#!/bin/sh
printf '{"packages":['
sep=
while read -r n kind; do
  src=null
  [ -z "$kind" ] || src='"registry+x"'
  printf '%s{"name":"%s","source":%s}' "$sep" "$n" "$src"
  sep=,
done <members
printf ']}'
F
chmod +x "$fakes"/*
export PATH=$fakes:$PATH
export GIT_CONFIG_GLOBAL=/dev/null GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t

main="$work/main checkout"
mkdir -p "$main/desktop"
git -C "$main" init -q -b main
printf 'sim-core\nsimee\n' >"$main/members"
printf 'simee-desktop\nsim-core\nserde registry\n' >"$main/desktop/members"
git -C "$main" add -A
git -C "$main" commit -qm init

hash=0123456789abcdef
unit() { # debug dir, kind (deps|build|.fingerprint), name
  mkdir -p "$1/$2/$3-$hash"
  : >"$1/$2/$3-$hash/f"
}
donor_debug() { # root | desktop
  local d=$main/target/debug
  [ "$1" = desktop ] && d=$main/desktop/target/debug
  mkdir -p "$d/incremental/x"
  unit "$d" .fingerprint serde
  unit "$d" .fingerprint sim-core
  unit "$d" .fingerprint sim-core-extra
  unit "$d" .fingerprint simee
  unit "$d" .fingerprint simee-desktop
  unit "$d" build sim-core
  unit "$d" build serde
  mkdir -p "$d/deps"
  : >"$d/deps/libserde-$hash.rlib"
}
donor_debug root
donor_debug desktop

new() { # name -> a fresh worktree path in $work
  git -C "$main" worktree add -q "$work/$1" -b "b-${1/ /-}" >/dev/null 2>&1
  echo "$work/$1"
}

wt=$(new "wt one")
out=$("$tool" "$wt" 2>&1)
check "seeds a worktree whose path has spaces" "$(is exists "$wt/target/debug/deps/libserde-$hash.rlib")"
check "keeps a registry crate's fingerprint" "$(is exists "$wt/target/debug/.fingerprint/serde-$hash")"
check "keeps a registry crate's build output" "$(is exists "$wt/target/debug/build/serde-$hash")"
check "strips a member's fingerprint" "$(is gone "$wt/target/debug/.fingerprint/sim-core-$hash")"
check "strips a member's build output" "$(is gone "$wt/target/debug/build/sim-core-$hash")"
check "strips every member" "$(is gone "$wt/target/debug/.fingerprint/simee-$hash")"
check "keeps a crate whose name only starts with a member's" "$(is exists "$wt/target/debug/.fingerprint/sim-core-extra-$hash")"
check "leaves incremental out" "$(is gone "$wt/target/debug/incremental")"
check "seeds desktop/ and strips its member" "$(is exists "$wt/desktop/target/debug/.fingerprint/serde-$hash")"
check "strips desktop's member" "$(is gone "$wt/desktop/target/debug/.fingerprint/simee-desktop-$hash")"
check "strips desktop's path dependency fingerprint" "$(is gone "$wt/desktop/target/debug/.fingerprint/sim-core-$hash")"
check "strips desktop's path dependency build output" "$(is gone "$wt/desktop/target/debug/build/sim-core-$hash")"
check "keeps desktop's registry crate" "$(is exists "$wt/desktop/target/debug/.fingerprint/serde-$hash")"
check "the donor is untouched" "$(is exists "$main/target/debug/.fingerprint/sim-core-$hash")"
check "says it seeded" "$(is grep -q 'seeded from' <<<"$out")"

# Refusals.
out=$("$tool" "$wt" 2>&1)
check "refuses a worktree that already has a target" "$(is grep -q 'seed only a new worktree' <<<"$out")"
wt2=$(new two)
out=$("$tool" "$wt2" --from "$wt2" 2>&1)
check "refuses the donor as its own destination" "$(is grep -q 'same directory' <<<"$out")"
other="$work/other repo"
mkdir -p "$other"
git -C "$other" init -q
out=$("$tool" "$wt2" --from "$other" 2>&1)
check "refuses a donor of another repository" "$(is grep -q 'not worktrees of one repository' <<<"$out")"
out=$("$tool" "$work/missing" 2>&1)
check "refuses a path that isn't a directory" "$(is grep -q 'is not a directory' <<<"$out")"
check "a refusal writes nothing" "$(is gone "$wt2/target")"

# Fallbacks seed nothing and succeed.
out=$(FAKE_UNAME=Linux "$tool" "$wt2" 2>&1)
rc=$?
check "off macOS seeds nothing and exits 0" "$([ $rc = 0 ] && [ ! -e "$wt2/target" ] && echo ok || echo no)"
out=$(FAKE_CP_FAIL=1 "$tool" "$wt2" 2>&1)
rc=$?
check "a failed clone seeds nothing, leaves no target, exits 0" "$([ $rc = 0 ] && [ ! -e "$wt2/target" ] && [ ! -e "$wt2/desktop/target" ] && echo ok || echo no)"
out=$("$tool" "$wt2" --dry-run 2>&1)
check "--dry-run writes nothing" "$([ ! -e "$wt2/target" ] && grep -q 'would clone' <<<"$out" && echo ok || echo no)"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
