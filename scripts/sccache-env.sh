#!/usr/bin/env bash
# Opt-in shared sccache for local builds (#2595): one local-disk compiler cache that every worktree
# on this host uses. Nothing changes unless you ask, and ~/.cargo/config.toml is never touched:
#
#   eval "$(scripts/sccache-env.sh)"                  # this shell: dependencies shared, incremental kept
#   eval "$(scripts/sccache-env.sh --lane)"           # also CARGO_INCREMENTAL=0: workspace crates shared too
#   scripts/sccache-env.sh [--lane] run -- cargo build  # one command
#   scripts/sccache-env.sh status                     # the server's cache location, size and hits
#
# It sets, each only when you haven't set it:
#   RUSTC_WRAPPER=sccache
#   SCCACHE_DIR       ~/Library/Caches/simee-sccache on macOS, ${XDG_CACHE_HOME:-~/.cache}/simee-sccache elsewhere
#   SCCACHE_BASEDIRS  this checkout's root, so a crate compiled in one worktree hits in another
#                     (without it every path under the worktree, target/ included, is part of the key)
#   CARGO_INCREMENTAL=0 with --lane only: sccache never caches an incremental compile, and cargo
#                     builds the workspace's own crates incrementally in the dev profile. It makes a
#                     fresh worktree's build mostly cache hits and an edit's rebuild several times
#                     slower (docs/development.md "Shared sccache"), so use it for build-and-check
#                     lanes, not an edit loop.
# The sccache server reads SCCACHE_DIR when it starts; one already running keeps its own directory
# (`status` says which). Test overrides: SIMEE_SCCACHE_OS, SIMEE_SCCACHE_ROOT.
set -uo pipefail

usage() {
  echo "usage: scripts/sccache-env.sh [--lane] [env | run -- CMD... | status]" >&2
  exit 2
}

lane=0
mode="env"
while [[ $# -gt 0 ]]; do
  case $1 in
    --lane) lane=1 ;;
    env | status) mode=$1 ;;
    run)
      mode=run
      shift
      [[ ${1:-} == -- ]] && shift
      [[ $# -gt 0 ]] || usage
      break
      ;;
    *) usage ;;
  esac
  shift
done

if ! command -v sccache >/dev/null 2>&1; then
  echo "sccache-env: sccache is not on PATH (brew install sccache, or cargo install sccache --locked)" >&2
  exit 1
fi

if [[ $mode == status ]]; then
  sccache --show-stats
  exit
fi

os=${SIMEE_SCCACHE_OS:-$(uname -s)}
if [[ $os == Darwin ]]; then
  default_dir=$HOME/Library/Caches/simee-sccache
else
  default_dir=${XDG_CACHE_HOME:-$HOME/.cache}/simee-sccache
fi
# The physical path: rustc sees cargo's getcwd, which resolves symlinks.
root=${SIMEE_SCCACHE_ROOT:-$(cd "$(dirname "$0")/.." && pwd -P)}

vars=(RUSTC_WRAPPER SCCACHE_DIR SCCACHE_BASEDIRS)
: "${RUSTC_WRAPPER:=sccache}"
: "${SCCACHE_DIR:=$default_dir}"
: "${SCCACHE_BASEDIRS:=$root}"
if [[ $lane == 1 ]]; then
  vars+=(CARGO_INCREMENTAL)
  : "${CARGO_INCREMENTAL:=0}"
fi

if [[ $mode == run ]]; then
  for v in "${vars[@]}"; do export "${v?}"; done
  exec "$@"
fi
for v in "${vars[@]}"; do
  printf 'export %s=%q\n' "$v" "${!v}"
done
