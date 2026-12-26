#!/usr/bin/env bash
# The coherence run of work/4840-one-check (05fb7f255), and reclaim.rs with its mistakes on it, on an x86-64 Linux machine without KVM:
# everything from a fresh checkout. For a Hive worker (Ubuntu 22.04, 4 vCPUs, 16 GB), as root or with sudo.
#
#   .github/x86-use/checks.sh start PART   start PART in the background; it goes on when the shell that started it ends
#   .github/x86-use/checks.sh wait PART    wait up to 9 minutes for its end and print the summary; 0 once it is done
#   .github/x86-use/checks.sh PART         the same as start, in the foreground
#
# PART is check (the coherence run, reclaim.rs, and the ten mistakes that reclaim.rs has to find) or mistakes (all the others).
# One at a time. Every step has its own log, and one that fails doesn't stop the next. A second start runs what hasn't passed yet.
# Everything is below $X86_HIVE_DIR (~/x86-hive): PART.summary, whose last line is `HIVE DONE <steps that failed>`, and logs/.
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
work=${X86_HIVE_DIR:-$HOME/x86-hive}
command=${1:-}
case $command in
  start | wait) part=${2:-} ;;
  *) part=$command command=run ;;
esac
case $part in
  check | mistakes) ;;
  *)
    awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"
    exit 2
    ;;
esac
summary=$work/$part.summary
mkdir -p "$work/logs" "$work/passed"
case $command in
  start)
    # The lock says whether one runs.
    if ! flock -n "$work/checks.lock" true; then
      echo "already running: $(tail -n 1 "$work"/*.summary)"
      exit 1
    fi
    rm -f "$summary"
    setsid nohup "$0" "$part" >/dev/null 2>&1 </dev/null &
    echo "started $part: $summary"
    exit 0
    ;;
  wait)
    for _ in $(seq 27); do
      if [[ $(tail -n 1 "$summary" 2>/dev/null) == 'HIVE DONE'* ]]; then
        cat "$summary"
        exit 0
      fi
      sleep 20
    done
    tail -n 3 "$summary"
    echo "not done yet: run the same command again"
    exit 1
    ;;
  *) ;;
esac

exec 9>"$work/checks.lock"
flock -n 9 || {
  echo "another part is running here" >&2
  exit 1
}
cd "$root" || exit 1
exec >"$summary" 2>&1
failed=0
trap 'echo "HIVE DONE $failed"' EXIT
# A start that was killed may have left a mistake in the code.
git diff --quiet -- crates || git checkout -q -- crates
echo "$part of $(git rev-parse HEAD) on $(sed -n 's/^model name.*: //p' /proc/cpuinfo | head -n 1), $(nproc) CPUs"

# step NAME [VARIABLE=VALUE ...] COMMAND...
step() {
  local name=$1 log=$work/logs/$1.log began=$SECONDS code=0
  shift
  if [ -e "$work/passed/$name" ]; then
    echo "$name: passed before, $(cat "$work/passed/$name")"
    return
  fi
  # Without the lock: what a test leaves behind must not hold it.
  env "$@" >"$log" 2>&1 9>&- || code=$?
  # From the last line of each test program: with --nocapture and one thread the `ok` of a test is on a line after its output.
  local said ok bad
  read -r ok bad < <(awk '/^test result: / { for (i = 2; i <= NF; i++) { if ($i ~ /^passed/) ok += $(i - 1); if ($i ~ /^failed/) bad += $(i - 1) } }
    END { print ok + 0, bad + 0 }' "$log")
  said="$((SECONDS - began)) s; $ok tests ok, $bad failed"
  if [ "$code" = 0 ] && [ "$ok" = 0 ] && [[ " $* " == *" cargo test "* ]] && [[ " $* " != *" --no-run "* ]]; then
    code="0, but no test ran"
  fi
  if [ "$code" = 0 ]; then
    echo "$name: passed, $said"
    echo "$said" >"$work/passed/$name"
  else
    failed=$((failed + 1))
    echo "$name: FAILED (exit $code), $said: $log"
    grep -nE 'panicked at|^error|FAILED|still pass|doesn.t' "$log" | head -n 8 | cut -c1-300
  fi
  # What a run of mistakes found.
  grep '^| ' "$log" | tail -n +3
}

export PATH=${CARGO_HOME:-$HOME/.cargo}/bin:$PATH CARGO_TERM_COLOR=never CARGO_INCREMENTAL=0 RUST_BACKTRACE=short
sudo=()
[ "$(id -u)" = 0 ] || sudo=(sudo -n)
if ! command -v cc >/dev/null || ! command -v pkg-config >/dev/null; then
  "${sudo[@]}" env DEBIAN_FRONTEND=noninteractive apt-get update -q >"$work/logs/apt.log" 2>&1
  "${sudo[@]}" env DEBIAN_FRONTEND=noninteractive apt-get install -yq --no-install-recommends build-essential pkg-config clang cmake nasm curl ca-certificates \
    >>"$work/logs/apt.log" 2>&1
fi
if ! command -v rustup >/dev/null; then curl -fsSL --retry 3 https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain none; fi
rustup toolchain install --profile minimal "$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)" >"$work/logs/rustup.log" 2>&1

soft=(cargo test --locked --release --no-fail-fast -p simee-emu-x86soft)
ten=(both-stays shortcuts-stay string-to-a-clean-page walk-stores-its-bits pushed-out-copies-stay second-page-as-read
  dirty-bit-late invlpg-nothing pcid-flush-nothing invpcid-one-of-its-own)
if [ "$part" = check ]; then
  step build "${soft[@]}" --no-run
  # Everything once, a tenth of the rounds.
  step quick "${soft[@]}"
  step coherence SIMEE_X86_FULL=1 "${soft[@]}" --test coherence -- --nocapture --test-threads=1
  step others SIMEE_X86_FULL=1 "${soft[@]}" --test litmus --test mmstress --test smp --test unmap --test groups -- --test-threads=1
  step invalidate SIMEE_X86_FULL=1 SIMEE_X86_INVALIDATE_SEED=77000000 SIMEE_X86_INVALIDATE_SEEDS=3000 "${soft[@]}" --test invalidate --test invalidate_smp -- --nocapture
  step eight SIMEE_X86_FULL=1 SIMEE_X86_CPUS=8 SIMEE_X86_ROUNDS=100 "${soft[@]}" --test coherence -- --nocapture --test-threads=1 --ignored long_
  step checked EMU_X86_CHECK=1 "${soft[@]}" --test coherence --test mmstress --test smp --test groups --test invalidate --test invalidate_smp -- --test-threads=1
  step reclaim SIMEE_X86_FULL=1 "${soft[@]}" --test reclaim -- --nocapture
  step reclaim-checked EMU_X86_CHECK=1 "${soft[@]}" --test reclaim -- --nocapture
  step reclaim-long SIMEE_X86_ENGINE=translate SIMEE_X86_ROUNDS=8000000 "${soft[@]}" --test reclaim -- --nocapture --ignored
  step reclaim-mistakes scripts/x86-coherence-mistakes.sh "${ten[@]}"
else
  others=()
  for patch in crates/emu-x86soft/tests/mistakes/*.patch; do
    name=$(basename "$patch" .patch)
    [[ " ${ten[*]} " == *" $name "* ]] || others+=("$name")
  done
  for ((i = 0; i < ${#others[@]}; i += 9)); do step "mistakes-$((i / 9 + 1))" scripts/x86-coherence-mistakes.sh "${others[@]:i:9}"; done
fi
