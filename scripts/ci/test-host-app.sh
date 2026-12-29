#!/usr/bin/env bash
# Tests scripts/ci/host-app.sh where it guards something: `run` starts no app while a file or a process may hold the
# remote cache's key, `forget-key` leaves none, and `wait` is red when `prepare` was. No app, download or Bazel here:
# `cargo`, `bazel` and `pgrep` are stand-ins.
set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.." || exit
script=$PWD/scripts/ci/host-app.sh
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fails=0
check() { if [[ $2 == ok ]]; then echo "ok: $1"; else
  echo "FAIL: $1: ${2:-no}"
  fails=$((fails + 1))
fi; }

repo=$work/repo base=$work/base
mkdir -p "$repo/scripts/ci" "$repo/crates/emu-sdk/src" "$work/bin" "$work/home/.cache/bazel/_bazel_me/other" "$base/execroot/_main/bazel-out"
cp "$script" "$repo/scripts/ci/"
cp crates/emu-sdk/src/hostart.rs "$repo/crates/emu-sdk/src/"
ln -s "$base/execroot/_main/bazel-out" "$repo/bazel-out"
echo apk >"$work/app.apk"
# shellcheck disable=SC2016 # the stand-in expands it
printf '#!/bin/sh\necho "$TEST_SAYS"\n' >"$work/bin/cargo"
# Bazel's shutdown leaves its logs, as the real one does (seen with 9.3.3).
printf '#!/bin/sh\necho "$@" >>"%s/bazel.calls"\n' "$work" >"$work/bin/bazel"
printf '#!/bin/sh\n[ -e "%s/server" ]\n' "$work" >"$work/bin/pgrep"
# macOS's realpath and mktemp serve; curl must never be asked.
printf '#!/bin/sh\nexit 22\n' >"$work/bin/curl"
# `start`'s background shell begins late, as on a busy runner, so that `wait` comes first.
printf '#!/bin/sh\nsleep 1\nexec "$@"\n' >"$work/bin/nohup"
chmod +x "$work"/bin/*

passes=$'test result: ok. 4 passed; 0 failed'
# host_app ENV... -- ARGS: the script in the scratch repository, its output in $out.
host_app() {
  local set=()
  while [[ $1 != -- ]]; do
    set+=("$1")
    shift
  done
  shift
  out=$(env -u GH_TOKEN -u GITHUB_TOKEN -u GROTZ_KEY PATH="$work/bin:$PATH" HOME="$work/home" ANDROID_HOME="$work/sdk" RUNNER_TEMP="$work" \
    TEST_SAYS="$passes" ${set[@]+"${set[@]}"} bash "$repo/scripts/ci/host-app.sh" "$@" 2>&1)
}
refuses() { # what, a word of the reason, then host_app's arguments
  local what=$1 word=$2
  shift 2
  if host_app "$@"; then check "$what" "it ran"; else check "$what" "$([[ $out == *"$word"* && $out != *"test result"* ]] && echo ok || echo "$out")"; fi
}

host_app -- run "$work/app.apk"
check "a clean checkout runs the tests" "$([[ $? == 0 && $out == *'4 passed'* ]] && echo ok || echo "$out")"
refuses "no APK" "no APK" -- run "$work/none.apk"
refuses "a token in the environment" "GH_TOKEN is set" GH_TOKEN=x -- run "$work/app.apk"
refuses "the cache's key in the environment" "GROTZ_KEY is set" GROTZ_KEY=x -- run "$work/app.apk"
for f in "$repo/user.bazelrc" "$base/java.log.host.me.log.java.20261228" "$base/java.log" "$base/command.log" "$work/home/.cache/bazel/_bazel_me/other/java.log"; do
  echo key >"$f"
  refuses "${f#"$work"/} is still there" "${f##*/}" -- run "$work/app.apk"
  rm "$f"
done
mkdir -p "$work/home/.config/simee"
echo key >"$work/home/.config/simee/grotz.bazelrc"
refuses "the user's own grotz key is there" "grotz.bazelrc" -- run "$work/app.apk"
rm "$work/home/.config/simee/grotz.bazelrc"
touch "$work/server"
refuses "Bazel's server still runs" "still runs" -- run "$work/app.apk"
rm "$work/server"

echo key | tee "$repo/user.bazelrc" "$base/java.log" "$base/java.log.old" "$base/command.log" "$work/home/.cache/bazel/_bazel_me/other/java.log" >/dev/null
echo kept >"$base/README"
host_app -- forget-key
check "forget-key ends Bazel" "$([[ $? == 0 && $(cat "$work/bazel.calls") == shutdown ]] && echo ok || echo "$out")"
check "forget-key deletes each file that may hold the key, and no other" "$(! grep -rq key "$repo/user.bazelrc" "$base" "$work/home" 2>/dev/null && [[ -e $base/README ]] && echo ok)"
rc=0
host_app -- run "$work/app.apk" || rc=$?
check "after forget-key the tests run" "$([[ $rc == 0 ]] && echo ok || echo "$out")"

host_app TEST_SAYS=$'skipped: no aapt2\ntest result: ok. 4 passed' -- run "$work/app.apk"
check "a test that skips itself is red" "$([[ $? != 0 && $out == *'skipped itself'* ]] && echo ok || echo "$out")"
host_app TEST_SAYS='test result: ok. 0 passed' -- run "$work/app.apk"
check "no test is red" "$([[ $? != 0 && $out == *'no test ran'* ]] && echo ok || echo "$out")"

refuses "waiting for what never started" "never started" -- wait
# curl fails, so `prepare` does.
rc=0
host_app -- start || rc=$?
check "start doesn't wait for it" "$([[ $rc == 0 ]] && echo ok || echo "$out")"
host_app -- wait
check "wait is red when prepare was, and says why" "$([[ $? != 0 && $out == *'failed: image runtime layoutlib'* ]] && echo ok || echo "$out")"

((fails == 0)) || {
  echo "$fails failed"
  exit 1
}
