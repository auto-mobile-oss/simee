#!/usr/bin/env bash
# Makes cargo's mtime check correct for workspace crates restored from a CI cache (#2629).
#
#   scripts/ci/cache-mtimes.sh --stamp <dir> [--save-if true|false] [--target <triple>]... <target dir>...
#   scripts/ci/cache-mtimes.sh --purge [--target <triple>]... <target dir>...
#
# rust-cache (`cache-workspace-crates: true`) restores the workspace's own artifacts too, but cargo
# decides whether a path dependency is fresh by comparing its sources' mtimes with the artifact's,
# and `actions/checkout` gives every file the checkout time, so every workspace crate looks dirty.
# Giving every file one old date instead (or its commit date) would be wrong: a pull request's
# changed file could then carry an mtime older than main's cached artifact, and cargo would reuse a
# stale build without a word. So the cache records the commit it was built from, and:
#
# - With `--save-if true` (main, when rust-cache is going to save a new entry: its restore was not
#   an exact hit, and rust-cache never saves over an entry it restored by its exact key), the workspace crates' artifacts are deleted from each target dir (`cargo clean -p`), so
#   the entry holds only what this run builds from HEAD, every tracked file gets the old mtime
#   restores use (below), so a build script with no `rerun-if-changed` line (cargo then records
#   its package's newest mtime) matches later runs, and HEAD's sha is written to
#   `<stamp>/sha`, which the workflow caches beside the target dir (rust-cache's `cache-directories`;
#   a file inside `target/` would not survive rust-cache's cleaning). Without the purge, artifacts
#   restored from an older entry that this run doesn't build again (a unit another feature set
#   needed, a test target since removed) would be saved under HEAD's sha though built from older
#   sources, and a later run would take them as fresh.
# - Otherwise, the commit in `<stamp>/sha` is fetched (one commit, `--depth 1`) if the clone lacks
#   it, every tracked file gets one old mtime (2000-01-01), and the files `git diff <sha> HEAD`
#   names get the current time: a crate rebuilds exactly when a file it reads changed since the
#   artifacts were built. Every compile-time input of a workspace crate is a tracked file:
#   `include_str!`/`include_bytes!` name tracked files, the build scripts' `rerun-if-changed`
#   names only `build.rs` (emu-vmm's, emu-gfxstream's and simee's print none on Linux, so cargo
#   watches every file in their packages), and generated files live in OUT_DIR, inside the cached
#   target dir.
# - It falls back to deleting the workspace crates' artifacts (a full workspace build, what every
#   run did before) when there is no stamp, its commit can't be fetched or diffed, or the change
#   since it touches a manifest, `Cargo.lock`, `.cargo/` or the toolchain file (which can rename a
#   unit and leave the old one behind), or removes or renames a file that roots a target (`lib.rs`,
#   `main.rs`, `build.rs`, `src/bin/`, `tests/`, `examples/`, `benches/`), whose stale binary
#   `cargo llvm-cov report` would still count as an object. Deleting rather than only touching
#   every file keeps such leftovers out of the coverage report.
#
# `--purge` only deletes the workspace crates' artifacts and touches no file (and leaves the target dir
# as it is when `cargo clean` fails): for a job whose cache holds dependencies alone. The desktop jobs need it although rust-cache drops workspace
# crates itself: it knows a crate by its path, and the root's crates, which `desktop/` builds from
# `../crates`, look like dependencies to it (#1977).
#
# A target dir named `<dir>/target` (`desktop/target`) belongs to the workspace in `<dir>`, whose
# own crates and path dependencies are purged and whose manifests count like the root's. `--target <triple>` (repeatable)
# names the cross targets the job built for: `cargo clean` cleans only the host's directories
# without it (`target/<triple>/ci` is left, then stale).
#
# CARGO is the cargo command (the tests set a fake one). Exits 0 whenever it could leave the
# target dirs correct, 2 on a usage error.
set -euo pipefail

usage() {
  echo "usage: scripts/ci/cache-mtimes.sh (--stamp <dir> [--save-if true|false] | --purge) [--target <triple>]... <target dir>..." >&2
  exit 2
}

stamp=""
save=0
purge_only=0
targets=()
triples=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --stamp)
      [[ $# -ge 2 ]] || usage
      stamp=$2
      shift 2
      ;;
    --save-if)
      [[ $# -ge 2 ]] || usage
      case "$2" in
        true) save=1 ;;
        false) save=0 ;;
        *) usage ;;
      esac
      shift 2
      ;;
    --target)
      [[ $# -ge 2 ]] || usage
      triples+=(--target "$2")
      shift 2
      ;;
    --purge)
      purge_only=1
      shift
      ;;
    -*) usage ;;
    *)
      targets+=("$1")
      shift
      ;;
  esac
done
[[ ${#targets[@]} -gt 0 ]] || usage
if [[ $purge_only -eq 1 ]]; then
  [[ -z $stamp && $save -eq 0 ]] || usage
else
  [[ -n $stamp ]] || usage
fi

cargo=${CARGO:-cargo}
# The first line of every CACHEDIR.TAG (https://bford.info/cachedir/).
cachedir_tag="Signature: 8a477f597d28d172789f06886806bc55"
root=$(git rev-parse --show-toplevel)
cd "$root"
# Target dirs are taken relative to the checkout's root, where the workflow names them.

# Deletes every artifact of the workspace's packages (all their units: each profile's `deps`,
# `.fingerprint` and `build` entries) from each target dir that exists.
purge() {
  echo "cache-mtimes: $1: removing the workspace crates' artifacts (the next build makes them all again)"
  local dir ws manifest packages name names
  for dir in "${targets[@]}"; do
    [[ -d $dir ]] || continue
    ws=$(dirname "$dir")
    manifest=()
    if [[ $ws != . && -f $ws/Cargo.toml ]]; then manifest=(--manifest-path "$ws/Cargo.toml"); fi
    packages=()
    # The root workspace's members; another workspace's own crates and the path dependencies it
    # builds from here (`desktop/` builds the root's crates into `desktop/target`): the packages
    # of its `Cargo.lock` that have no `source`. Read from the file, which needs no registry.
    if [[ ${#manifest[@]} -gt 0 && -f $ws/Cargo.lock ]]; then
      names=$(awk '
        function flush() { if (name != "" && !src) print name; name = ""; src = 0 }
        /^\[\[package\]\]/ { flush() }
        /^name = / { gsub(/"/, "", $3); name = $3 }
        /^source = / { src = 1 }
        END { flush() }' "$ws/Cargo.lock")
    else
      names=$("$cargo" metadata --no-deps --format-version 1 --offline ${manifest[@]+"${manifest[@]}"} | jq -r '.packages[].name')
    fi
    while IFS= read -r name; do
      [[ -n $name ]] && packages+=(-p "$name")
    done <<<"$names"
    if [[ ${#packages[@]} -eq 0 ]]; then
      echo "cache-mtimes: cargo metadata named no packages" >&2
      exit 1
    fi
    # cargo makes this marker only when it makes the directory, and `clean` refuses a directory
    # without it. A restored entry that lost it would lose its dependencies below on every run, and
    # be saved without it again. The directory is a target dir: the workflow names it.
    if ! grep -qs "^$cachedir_tag" "$dir/CACHEDIR.TAG"; then
      echo "cache-mtimes: $dir has no CACHEDIR.TAG, which cargo clean needs: writing it"
      echo "$cachedir_tag" >"$dir/CACHEDIR.TAG"
    fi
    # Not --offline: when Cargo.lock changed, `clean` resolves crates the restored registry may
    # not hold yet. If it still fails, the whole profile goes: a full build, never a stale one.
    if ! "$cargo" clean ${manifest[@]+"${manifest[@]}"} --profile ci --target-dir "$dir" "${packages[@]}" ${triples[@]+"${triples[@]}"}; then
      # Only a smaller entry was wanted: without the profile it would hold no dependencies at all.
      if [[ $purge_only -eq 1 ]]; then
        echo "::warning::cache-mtimes: cargo clean failed; $dir keeps the workspace crates"
        continue
      fi
      echo "cache-mtimes: cargo clean failed; removing $dir/ci instead (a full build)"
      rm -rf "${dir:?}/ci"
      local t
      for t in ${triples[@]+"${triples[@]}"}; do [[ $t == --target ]] || rm -rf "${dir:?}/$t/ci"; done
    fi
  done
}

if [[ $purge_only -eq 1 ]]; then
  purge "the cache entry holds dependencies only"
  exit 0
fi

if [[ $save -eq 1 ]]; then
  purge "saving a new cache entry"
  # The same old date restores give unchanged files. A build script that prints no
  # `rerun-if-changed` line makes cargo record the newest mtime in its package; built from
  # checkout times, that would never match a later run's 2000 dates and the package would rebuild
  # every run.
  git ls-files -z | TZ=UTC xargs -0 touch -h -t 200001010000.00
  mkdir -p "$stamp"
  git rev-parse HEAD >"$stamp/sha"
  echo "cache-mtimes: the entry will record $(cat "$stamp/sha")"
  exit 0
fi

sha=""
if [[ -f $stamp/sha ]]; then
  sha=$(tr -d '[:space:]' <"$stamp/sha")
fi
if ! [[ $sha =~ ^[0-9a-f]{40}$ ]]; then
  purge "no cached commit in $stamp/sha"
  exit 0
fi
if ! git cat-file -e "$sha^{commit}" 2>/dev/null; then
  fetch=(git fetch --quiet --no-tags --depth=1 origin "$sha")
  if command -v timeout >/dev/null; then fetch=(timeout 120 "${fetch[@]}"); fi
  if ! "${fetch[@]}" || ! git cat-file -e "$sha^{commit}" 2>/dev/null; then
    purge "the cached commit $sha could not be fetched"
    exit 0
  fi
fi

diff=$(mktemp "${TMPDIR:-/tmp}/cache-mtimes.XXXXXX")
trap 'rm -f "$diff"' EXIT
if ! git diff --no-renames --name-status -z "$sha" HEAD >"$diff"; then
  purge "git diff $sha HEAD failed"
  exit 0
fi
# Why a changed path (status from `git diff --name-status`) rules out reusing the cache, if it does.
# `desktop/`, `website/`, `player/` and `tear/` are workspaces of their own, which no job caching here builds
# unless a `desktop/target` is among the target dirs: then it builds `desktop/` and `player/scene`.
desktop_cached=0
for dir in "${targets[@]}"; do
  [[ $dir == desktop/target ]] && desktop_cached=1
done
disqualifies() {
  case "$2" in
    # The desktop builds the 3D scene of player/scene too, which inherits from player/Cargo.toml.
    desktop/* | player/scene/* | player/Cargo.toml) [[ $desktop_cached -eq 1 ]] || return 0 ;;
    website/* | player/* | tear/*) return ;;
    *) ;;
  esac
  case "$2" in
    Cargo.lock | */Cargo.lock | Cargo.toml | */Cargo.toml | .cargo/* | */.cargo/* | rust-toolchain | rust-toolchain.toml)
      echo "$2 changed since the cached commit"
      return
      ;;
    *) ;;
  esac
  [[ $1 == D && $2 == *.rs ]] || return 0
  case "/$2" in
    */src/lib.rs | */src/main.rs | */build.rs | */src/bin/* | */tests/* | */examples/* | */benches/*)
      echo "$2, which roots a target, was removed since the cached commit"
      ;;
    *) ;;
  esac
}
changed=()
reason=""
while IFS= read -r -d '' status && IFS= read -r -d '' path; do
  reason=$(disqualifies "$status" "$path")
  [[ -z $reason ]] || break
  if [[ $status != D ]]; then changed+=("$path"); fi
done <"$diff"
if [[ -n $reason ]]; then
  purge "$reason"
  exit 0
fi

# One old date for every tracked file, then the current time for those changed since the cache.
git ls-files -z | TZ=UTC xargs -0 touch -h -t 200001010000.00
if [[ ${#changed[@]} -gt 0 ]]; then
  printf '%s\0' "${changed[@]}" | xargs -0 touch -h
fi
echo "cache-mtimes: cached at $sha; ${#changed[@]} files changed since, the rest dated 2000-01-01"
