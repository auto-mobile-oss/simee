#!/usr/bin/env bash
# Readies a CI job on one of the owner's `simee-mac` runners and cleans up after it; the
# `self-hosted-mac` action and, for the toolchain, the `rust-toolchain` action run it there.
# docs/development.md "Self-hosted macOS runners".
#
#   setup               refuses a run the routing doesn't allow (a second check of the workflow's
#                       expression: it guards against routing mistakes, not against a pull request,
#                       which can edit this file), brings the runner's directory under its cap when it
#                       is over (after dropping incremental state
#                       and older copies of test programs), and points everything the job writes away from the owner's: HOME,
#                       TMPDIR and simee's state under $RUNNER_TEMP, CARGO_HOME and
#                       CARGO_TARGET_DIR in the runner's directory ($RUNNER_WORKSPACE/simee-ci.noindex,
#                       kept between jobs, out of Spotlight's index; the target's doc/ is
#                       removed, so a truncated rustdoc file can't outlive its job), the owner's
#                       rustup read-only (RUSTUP_HOME, RUSTUP_AUTO_INSTALL=0), Xcode for this job
#                       only (DEVELOPER_DIR, never xcode-select). sign-run.sh's stamps live in the
#                       runner's directory. Incremental compilation is off, as in all of CI.
#   toolchain [comp...] checks that rust-toolchain.toml's toolchain, its components and these are
#                       in the owner's rustup, without installing anything; fails saying how to
#                       install what is missing.
#   cleanup             lists any process still running from the job's directories or its target
#                       directory, without signaling it (the runner stops what its job started),
#                       removes the job's home, and checks the cap again.
#
# Env: GITHUB_EVENT_NAME, GITHUB_REF, GITHUB_REPOSITORY, GITHUB_ACTOR, GITHUB_TRIGGERING_ACTOR, GITHUB_JOB,
#      GITHUB_ENV, RUNNER_WORKSPACE, RUNNER_TEMP, RUNNER_ARCH (Actions); HEAD_REPO, PR_AUTHOR
#      (setup); SIMEE_CI_TARGET_MAX_GB (default 20), from the runner's .env; RUSTUP_HOME (default
#      ~/.rustup).
# shellcheck disable=SC2154 # RUNNER_*, GITHUB_JOB and GITHUB_ENV come from Actions
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)

die() {
  echo "::error title=Self-hosted Mac::$1"
  exit 1
}

# The runner's directory: always $RUNNER_WORKSPACE/simee-ci.noindex, from the runner's own
# variables and nothing a step sets. Actions won't let a step overwrite RUNNER_* through
# GITHUB_ENV, so no step can point the cap's `rm -rf` anywhere else.
readonly runner_dir_name=simee-ci.noindex
runner_root() {
  local ws=${RUNNER_WORKSPACE:-}
  [[ $ws == /?* && /$ws/ != */../* && /$ws/ != */./* ]] ||
    die "RUNNER_WORKSPACE is not a plain absolute path: '${ws}'"
  echo "${ws%/}/$runner_dir_name"
}

# Prints the resolved path of directory $1 if it is a real directory under the resolved runner
# directory $2, else fails: a link anywhere in the path (target/<job>, ci, incremental) that leads
# outside is skipped, so nothing outside the runner's directory is ever removed.
inside_root() {
  local real
  [[ -d $1 && ! -L $1 ]] || return 1
  real=$(cd -P -- "$1" && pwd -P) || return 1
  [[ $real == "$2"/?* ]] || return 1
  echo "$real"
}

# Keeps the runner's directory small, as a job starts and after it: incremental/ goes (jobs build without it), then the older
# copies of each test program (drop-old-programs.py), which are most of what piles up: 40 GB of 55 on 2026-12-29, where the
# newest of each took 3. If it is still over SIMEE_CI_TARGET_MAX_GB, the whole directory goes, and the next build starts cold. Refuses any other
# path, a symbolic link included: it only ever removes inside $RUNNER_WORKSPACE/simee-ci.noindex.
# SIMEE_CI_TARGET_MAX_KB overrides the cap in KB (for the tests).
enforce_cap() { # when (for the notice)
  local when=$1 dir max_gb="${SIMEE_CI_TARGET_MAX_GB:-20}" max_kb used_kb root real ws
  [[ $max_gb =~ ^[0-9]+$ ]] || die "SIMEE_CI_TARGET_MAX_GB is not a whole number of GB: $max_gb"
  max_kb=${SIMEE_CI_TARGET_MAX_KB:-$((max_gb * 1048576))}
  [[ $max_kb =~ ^[0-9]+$ ]] || die "SIMEE_CI_TARGET_MAX_KB is not a whole number of KB: $max_kb"
  root=$(runner_root)
  [[ -e $root || -L $root ]] || return 0
  ws=$(cd -P -- "$RUNNER_WORKSPACE" && pwd) || die "can't resolve RUNNER_WORKSPACE"
  real=$(cd -P -- "$root" && pwd) || die "can't resolve $root"
  [[ ! -L $root && $real == "$ws/$runner_dir_name" ]] ||
    die "$root resolves to $real, outside $ws/$runner_dir_name: not emptying it"
  used_kb=$(du -sk "$root" | cut -f1)
  echo "$root: $((used_kb / 1048576)) GB (cap ${max_gb} GB)"
  # Paths below are $root (checked above) plus a glob under it; a link is never followed.
  for dir in "$root"/target/*/ci/incremental; do
    dir=$(inside_root "$dir" "$real") || continue
    rm -rf -- "$dir"
  done
  for dir in "$root"/target/*/ci/deps "$root"/target/*/ci/examples; do
    dir=$(inside_root "$dir" "$real") || continue
    python3 -I "$here/drop-old-programs.py" "$dir"
  done
  used_kb=$(du -sk "$root" | cut -f1)
  echo "$root: $((used_kb / 1048576)) GB kept"
  ((used_kb > max_kb)) && {
    echo "::notice::$root is over ${max_gb} GB $when: emptying it, so the next build there starts from scratch"
    # Bazel's output base (bazel/) holds read-only files and directories, which rm can't enter.
    chmod -R -- u+w "$root"
    rm -rf -- "$root"
  }
  return 0
}

setup() {
  # Only the owner's same-repository pull requests, pushed and started by the owner (the
  # workflow's expression).
  # The scheduled runs of this repository and a push to its main (post-merge-mac.yml, #4220: code that is
  # already merged) are the other eligible events.
  if [[ ${GITHUB_EVENT_NAME:-} == schedule && ${GITHUB_REPOSITORY:-} == auto-mobile-oss/simee ]]; then
    :
  elif [[ ${GITHUB_EVENT_NAME:-} == push && ${GITHUB_REPOSITORY:-} == auto-mobile-oss/simee && ${GITHUB_REF:-} == refs/heads/main ]]; then
    :
  elif [[ ${GITHUB_EVENT_NAME:-} != pull_request || ${GITHUB_REPOSITORY:-} != auto-mobile-oss/simee ||
    ${HEAD_REPO:-} != "${GITHUB_REPOSITORY:-}" || ${PR_AUTHOR:-} != kaeawc ||
    ${GITHUB_ACTOR:-} != kaeawc || ${GITHUB_TRIGGERING_ACTOR:-} != kaeawc ]]; then
    die "${GITHUB_EVENT_NAME:-?} from ${HEAD_REPO:-${GITHUB_REPOSITORY:-?}} opened by ${PR_AUTHOR:-?}, run by ${GITHUB_ACTOR:-?} (started by ${GITHUB_TRIGGERING_ACTOR:-?}) may not run on a self-hosted runner"
  fi

  # Dependencies stay built between this runner's jobs; one target directory per job, as each
  # builds its own profiles. Beside the checkout, outside Spotlight's index (`.noindex`).
  local root
  root=$(runner_root)
  [[ ${GITHUB_JOB:-} =~ ^[A-Za-z0-9_-]+$ ]] || die "GITHUB_JOB is not a plain job id: '${GITHUB_JOB:-}'"
  enforce_cap "as this job starts"
  mkdir -p "$root/cargo-home" "$root/target/$GITHUB_JOB" "$root/sign-run-stamps"
  # Rustdoc's output starts fresh each job (#1507). Rustdoc merges every run into cross-crate
  # files under doc/ (trait.impl/, type.impl/, search indexes), and a run stopped mid-write
  # leaves one truncated, which fails every later `cargo doc` in this directory ("invalid
  # template"). The jobs document with --no-deps, so dropping doc/ costs only the workspace's own
  # pages; compiled dependencies live elsewhere and stay.
  rm -rf -- "$root/target/$GITHUB_JOB/doc"

  # Xcode for this job only: scripts/xcode-env.sh picks as simee does (an explicit DEVELOPER_DIR,
  # else the selection if it can build for the simulator, else the newest installed Xcode); the
  # selection is then pinned, so the owner switching Xcode mid-job doesn't change this job's.
  # shellcheck source=/dev/null
  . "$here/../xcode-env.sh"
  DEVELOPER_DIR="${DEVELOPER_DIR:-$(/usr/bin/xcode-select -p)}"

  local job="$RUNNER_TEMP/simee-job"
  local state="$job/state"
  mkdir -p "$job/home" "$RUNNER_TEMP/t" "$state"
  # The owner's cargo-nextest, on the runner's PATH: the workflow downloads its own only when the versions differ.
  local nextest
  nextest=$(cargo-nextest nextest --version 2>/dev/null | sed -n '1s/^cargo-nextest \([0-9.]*\).*/\1/p') || nextest=
  {
    # The owner's toolchains, read-only: the `rust-toolchain` action checks them (`toolchain`
    # below) instead of installing, and rustup's proxies don't install a missing one.
    echo "RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}"
    echo "RUSTUP_AUTO_INSTALL=0"
    echo "CARGO_HOME=$root/cargo-home"
    echo "CARGO_TARGET_DIR=$root/target/$GITHUB_JOB"
    # Signing stamps outlive the job's TMPDIR, so sign-run.sh signs a test binary again only
    # when it changed.
    echo "SIGN_RUN_STAMPS=$root/sign-run-stamps"
    echo "DEVELOPER_DIR=$DEVELOPER_DIR"
    # The owner's build scheduler, which mac-grant.sh asks for cores: its socket is under the owner's HOME.
    echo "SIMEE_CI_WAAAGH_DIR=$HOME/.claude/orchestrate"
    echo "SIMEE_MAC_NEXTEST=cargo-nextest@$nextest"
    echo "HOME=$job/home"
    # As short as macOS's own (49 bytes): a Unix socket's path holds 103, and tests make theirs under it.
    echo "TMPDIR=$RUNNER_TEMP/t"
    echo "SIMEE_STATE_DIR=$state/state"
    echo "SIMEE_PERF_DIR=$state/perf"
    echo "SIMEE_SOCKET=$state/simee.sock"
    echo "SIMEE_DESKTOP_SETTINGS=$state/desktop-settings.json"
  } >>"$GITHUB_ENV"
  xcrun xcodebuild -version | sed -n 1p
}

toolchain() { # extra components...
  local toml=rust-toolchain.toml channel host rustup_home dir components c missing=()
  [[ -f $toml ]] || die "no $toml in $PWD"
  channel=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$toml")
  [[ -n $channel ]] || die "$toml names no channel"
  case "${RUNNER_ARCH:-}" in
    ARM64) host=aarch64-apple-darwin ;;
    X64) host=x86_64-apple-darwin ;;
    *) die "no host triple for macOS ${RUNNER_ARCH:-(unset)}" ;;
  esac
  [[ -n ${RUSTUP_HOME:-} ]] || die "RUSTUP_HOME is not set: run the self-hosted-mac action's setup first"
  rustup_home=$RUSTUP_HOME
  dir="$rustup_home/toolchains/$channel-$host"
  if [[ ! -f $dir/lib/rustlib/components ]]; then
    die "Rust $channel ($host) is not in the owner's rustup ($rustup_home), and jobs on the Mac never install into it. On the Mac, in a simee checkout, run: rustup toolchain install"
  fi
  components=$(sed -n 's/^components *= *\[\(.*\)\]/\1/p' "$toml" | tr -d '" ' | tr , ' ')
  # shellcheck disable=SC2086 # a word list
  for c in $components "$@"; do
    grep -qxF -e "$c-$host" -e "$c-preview-$host" "$dir/lib/rustlib/components" || missing+=("$c")
  done
  if ((${#missing[@]} > 0)); then
    die "Rust $channel in $rustup_home lacks ${missing[*]}, and jobs on the Mac never install into it. On the Mac, run: rustup component add --toolchain $channel ${missing[*]}"
  fi
  echo "Rust $channel ($host) from $rustup_home, read-only"
}

cleanup() {
  # Report only: never signal a process by pattern. The runner stops the processes its job
  # started when the job ends. Into a file, not $(...): a subshell would be one more copy of this
  # script. This script and the step's shell (whose script is in $RUNNER_TEMP) are left out.
  local left="$RUNNER_TEMP/simee-job-left.txt" dir root
  root=$(runner_root)
  : >"$left"
  for dir in "$RUNNER_TEMP" "$root"; do
    pgrep -fl -- "$dir/" >>"$left" 2>/dev/null || true
  done
  if grep -v -e "^$$ " -e "^$PPID " "$left" | sort -u | grep .; then
    echo "::warning::processes still running from this job's directories are listed above"
  fi
  rm -f -- "$left"
  # Writable first: a tool that left read-only files under HOME (Bazel's output base does) would
  # make rm fail the job.
  chmod -R -- u+w "$RUNNER_TEMP/simee-job" "$RUNNER_TEMP/t" 2>/dev/null || true
  rm -rf -- "$RUNNER_TEMP/simee-job" "$RUNNER_TEMP/t"
  # This job may have grown the directory past the cap: empty it now, not when the next job
  # starts, so two runners can't sit over their caps between jobs.
  enforce_cap "after this job"
}

case "${1:-}" in
  setup) setup ;;
  toolchain)
    shift
    toolchain "$@"
    ;;
  cleanup) cleanup ;;
  *)
    echo "usage: $0 setup|toolchain [component...]|cleanup" >&2
    exit 2
    ;;
esac
