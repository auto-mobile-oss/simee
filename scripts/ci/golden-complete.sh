#!/usr/bin/env bash
# Whether an AVD home's `.simee-golden` holds a complete golden user data, by the rule
# `emu-avd`'s `read_golden` applies: some `<name>/golden.ini` says `complete=yes`, lists
# `disks=<file>:<bytes>,...` with `userdata.img` among them, and every listed file is there at
# that size. The software-mode workflow checks it before it saves the golden cache and after it
# restores one, so a failed build never saves an empty entry (#1248).
#
#   bash scripts/ci/golden-complete.sh <avd home>     # exit 0 and the golden's name, or 1 and why
set -uo pipefail
home=${1:?usage: golden-complete.sh <avd home>}
root="$home/.simee-golden"
[ -d "$root" ] || {
  echo "no $root" >&2
  exit 1
}
found=0
why=""
for dir in "$root"/*/; do
  [ -d "$dir" ] || continue
  ini="$dir/golden.ini"
  if [ ! -f "$ini" ]; then
    why="${why}${dir}: no golden.ini; "
    continue
  fi
  if ! grep -qx 'complete=yes' "$ini"; then
    why="${why}${dir}: not marked complete; "
    continue
  fi
  disks=$(sed -n 's/^disks=//p' "$ini")
  ok=1
  has_userdata=0
  IFS=',' read -r -a list <<<"$disks"
  for d in "${list[@]}"; do
    f=${d%%:*}
    want=${d#*:}
    [ "$f" = userdata.img ] && has_userdata=1
    have=$(stat -c %s "$dir/$f" 2>/dev/null || stat -f %z "$dir/$f" 2>/dev/null || echo missing)
    if [ "$have" != "$want" ]; then
      why="${why}${dir}${f}: ${have} bytes, golden.ini says ${want}; "
      ok=0
    fi
  done
  if [ -z "$disks" ] || [ "$has_userdata" = 0 ]; then
    why="${why}${dir}: no userdata.img listed; "
    ok=0
  fi
  if [ "$ok" = 1 ]; then
    basename "$dir"
    found=1
  fi
done
if [ "$found" = 0 ]; then
  echo "no complete golden under $root: ${why:-nothing in it}" >&2
  exit 1
fi
