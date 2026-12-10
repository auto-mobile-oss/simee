#!/usr/bin/env bash
# Install Ubuntu packages on a hosted runner with every download bounded, falling back from a slow
# mirror (#1716):
#
#   scripts/ci/apt-install.sh nasm ffmpeg
#
# The runner's apt reads its mirrors from /etc/apt/apt-mirrors.txt, azure.archive.ubuntu.com first.
# That mirror sometimes serves a runner at 60 kB/s for the whole download (actions/runner-images
# #14823, #15142): apt's own timeout fires only when no data arrives, so it never fails over, and
# `apt-get install nasm ffmpeg` (67 MB) took 14 and 17 minutes where it usually takes seconds. So:
#
# 1. The packages are downloaded (`--download-only`) under a time limit per attempt.
# 2. An attempt that runs out of time removes the mirror apt tries first from the mirror list (only
#    while another remains) and tries again; apt resumes its partial files. An attempt that fails
#    on its own (a stale index naming versions the mirror dropped) runs `apt-get update` first.
#    An attempt that can't even locate the package, where the update then fetched nothing from the
#    Ubuntu archive, finds the runner without a working Ubuntu source (#3040): the update and a
#    retry on the same list can't help, so it adds the archive for the release's codename
#    (`main universe`, its `-updates` and `-security`) and updates again.
# 3. The install itself runs with `--no-download`, so it never waits on a mirror.
#
# The install is also made cheaper on a throwaway runner (#2631): dpkg skips its fsyncs
# (`--force-unsafe-io`), needrestart's scan of every running process after the install is
# suspended (NEEDRESTART_SUSPEND; 9 s of the old ffmpeg install), and man-db's index rebuild trigger
# is turned off (APT_MANDB_AUTO_UPDATE names its flag file; the tests point it elsewhere).
#
# APT_INSTALL_TIMEOUTS is each attempt's limit in seconds, one word per attempt (default
# "90 180 180": the first is the usual mirror, which takes 1-20 s when it is well). The tests set
# APT_MIRRORS (the mirror list), APT_GET (the apt-get command), SUDO (empty for no sudo),
# APT_SOURCES_DIR (where the fallback source goes) and APT_CODENAME (the release).
set -euo pipefail

if [[ $# -eq 0 ]]; then
  echo "usage: scripts/ci/apt-install.sh <package>..." >&2
  exit 2
fi

mirrors=${APT_MIRRORS:-/etc/apt/apt-mirrors.txt}
read -ra timeouts <<<"${APT_INSTALL_TIMEOUTS:-90 180 180}"
read -ra sudo <<<"${SUDO-sudo}"
read -ra apt_get <<<"${APT_GET:-apt-get}"
apt=("${sudo[@]}" env NEEDRESTART_SUSPEND=1 DEBIAN_FRONTEND=noninteractive "${apt_get[@]}" -y --no-install-recommends
  -o Dpkg::Use-Pty=0 -o Dpkg::Options::=--force-unsafe-io)
sources_dir=${APT_SOURCES_DIR:-/etc/apt/sources.list.d}
mandb_flag=${APT_MANDB_AUTO_UPDATE:-/var/lib/man-db/auto-update}

# The mirror apt tries first: the lowest `priority:` in the list, or the first line without one.
first_mirror() {
  [[ -f $mirrors ]] || return 0
  awk '
    NF == 0 { next }
    { p = 0; for (i = 2; i <= NF; i++) if ($i ~ /^priority:/) p = substr($i, 10) + 0 }
    best == "" || p < bestp { best = $1; bestp = p }
    END { if (best != "") print best }
  ' "$mirrors"
}

mirror_count() {
  [[ -f $mirrors ]] || {
    echo 0
    return
  }
  awk 'NF > 0' "$mirrors" | wc -l | tr -d ' '
}

# Removes the first mirror, so the next attempt starts on the one after it.
drop_first_mirror() {
  local first=$1 kept
  kept=$(mktemp "${TMPDIR:-/tmp}/apt-mirrors.XXXXXX")
  awk -v drop="$first" 'NF == 0 || $1 != drop' "$mirrors" >"$kept"
  "${sudo[@]}" cp "$kept" "$mirrors"
  rm -f "$kept"
}

codename() {
  if [[ -n ${APT_CODENAME:-} ]]; then
    echo "$APT_CODENAME"
  else
    # shellcheck source=/dev/null # the runner's file; a Mac running the linter has none
    (. /etc/os-release && echo "${UBUNTU_CODENAME:-${VERSION_CODENAME:-}}")
  fi
}

# Adds the Ubuntu archive for this release as a source of its own. False when it is already there
# (a second try can't help) or the release is unknown.
add_ubuntu_source() {
  local name file
  name=$(codename)
  file="$sources_dir/simee-ubuntu.sources"
  [[ -n $name && ! -e $file ]] || return 1
  "${sudo[@]}" mkdir -p "$sources_dir"
  printf 'Types: deb\nURIs: http://archive.ubuntu.com/ubuntu\nSuites: %s %s-updates\nComponents: main universe\nSigned-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg\n\nTypes: deb\nURIs: http://security.ubuntu.com/ubuntu\nSuites: %s-security\nComponents: main universe\nSigned-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg\n' \
    "$name" "$name" "$name" | "${sudo[@]}" tee "$file" >/dev/null
}

dl_log=$(mktemp "${TMPDIR:-/tmp}/apt-install.XXXXXX")
trap 'rm -f "$dl_log"' EXIT

attempt=0
for limit in "${timeouts[@]}"; do
  attempt=$((attempt + 1))
  mirror=$(first_mirror)
  echo "apt-install: attempt $attempt: downloading $* from ${mirror:-the configured sources} (limit ${limit}s)"
  start=$SECONDS
  status=0
  set +o pipefail
  timeout --kill-after=10 "$limit" "${apt[@]}" install --download-only "$@" 2>&1 | tee "$dl_log"
  status=${PIPESTATUS[0]}
  set -o pipefail
  if [[ $status -eq 0 ]]; then
    echo "apt-install: downloaded in $((SECONDS - start))s"
    if [[ -e $mandb_flag ]]; then "${sudo[@]}" rm -f "$mandb_flag" || true; fi
    start=$SECONDS
    "${apt[@]}" install --no-download "$@"
    echo "apt-install: installed in $((SECONDS - start))s"
    exit 0
  fi
  [[ $attempt -lt ${#timeouts[@]} ]] || break
  if [[ $status -eq 124 || $status -eq 137 ]]; then
    if [[ -n $mirror && $(mirror_count) -gt 1 ]]; then
      echo "::warning::apt-install: $mirror was still downloading after ${limit}s; trying again without it"
      drop_first_mirror "$mirror"
    else
      echo "::warning::apt-install: the download was still running after ${limit}s and there is no other mirror; trying again"
    fi
  else
    echo "apt-install: the download failed (status $status); updating the package index and trying again"
    update_out=$(timeout --kill-after=10 "$limit" "${sudo[@]}" "${apt_get[@]}" update 2>&1) || true
    echo "$update_out"
    if grep -q 'Unable to locate package' "$dl_log" && ! grep -q 'ubuntu\.com/ubuntu\|apt-mirrors' <<<"$update_out" && add_ubuntu_source; then
      echo "::warning::apt-install: the update fetched nothing from the Ubuntu archive; added it for $(codename) and updating again"
      timeout --kill-after=10 "$limit" "${sudo[@]}" "${apt_get[@]}" update || true
    fi
  fi
done

if [[ $status -eq 124 || $status -eq 137 ]]; then
  echo "::error::apt-install: $* didn't download in $attempt attempt(s) (limits ${timeouts[*]} s; last mirror ${mirror:-the configured sources}). The Ubuntu mirrors are slow: re-run the job."
else
  echo "::error::apt-install: downloading $* failed with status $status after $attempt attempt(s)"
fi
exit 1
