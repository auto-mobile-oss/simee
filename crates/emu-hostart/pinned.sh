# shellcheck shell=bash
# The build tools and libraries of this crate's dex files, fetched once and checked: sourced by runner/build.sh and
# app/build.sh.

# Leaves each `name url sha256` given in the cache (SIMEE_RUNNER_CACHE, default ~/.cache/simee/runner), which `cache`
# names.
fetch_pinned() {
  cache=${SIMEE_RUNNER_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/simee/runner}
  mkdir -p "$cache"
  local p name url sha
  for p in "$@"; do
    read -r name url sha <<<"$p"
    if [[ ! -s $cache/$name ]] || [[ $(sha256sum "$cache/$name" | cut -d' ' -f1) != "$sha" ]]; then
      curl -fsSL --retry 3 -o "$cache/$name.part" "$url"
      [[ $(sha256sum "$cache/$name.part" | cut -d' ' -f1) == "$sha" ]] || {
        echo "$name: SHA-256 differs from the pin" >&2
        rm -f "$cache/$name.part"
        exit 1
      }
      mv "$cache/$name.part" "$cache/$name"
    fi
  done
}
