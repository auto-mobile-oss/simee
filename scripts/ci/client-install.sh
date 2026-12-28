#!/usr/bin/env bash
# The Python and Go clients on a machine without simee (#5622): each one's example program (clients/python/examples/install.py,
# clients/go/examples/install) installs the release its client is made for, starts it and lists the devices.
#
#   scripts/ci/client-install.sh <new directory>
#
# It downloads two archives from the GitHub release, and leaves two servers running: use a machine that is thrown away.
# What must hold, for each language:
#   - nothing of simee's is there before, and the first run says it installs;
#   - the simee in the directory named is the pinned version, the server answers, and the devices are listed;
#   - a second run downloads nothing and gets the same answer from the running server;
#   - nothing is in ~/.simee, since every directory was named.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
base=${1:?a new directory}
mkdir "$base"
base=$(cd "$base" && pwd)
fail() {
  echo "::error::$1"
  exit 1
}
if command -v simee >/dev/null || [[ -e ~/.simee ]]; then fail "simee is on this machine already"; fi
unset "${!SIMEE_@}"
# The preinstalled toolchain: a newer one is never downloaded.
export GOTOOLCHAIN=local PYTHONPATH=$PWD/clients/python/src
python3 --version
go version
example() {
  case $1 in
    python) python3 clients/python/examples/install.py "$2" ;;
    go) (cd clients/go && go run ./examples/install "$2") ;;
    *) fail "no example for $1" ;;
  esac
}
for language in python go; do
  if [[ $language == python ]]; then
    pinned=$(python3 -c 'import simee; print(simee.VERSION)')
  else
    pinned=$(sed -n 's/^const Version = "\(.*\)"$/\1/p' clients/go/install.go)
  fi
  [[ -n $pinned ]] || fail "$language: no pinned version"
  dir=$base/$language
  echo "== $language, $pinned"
  first=$(example "$language" "$dir")
  echo "$first"
  grep -qx "not installed: getting $pinned" <<<"$first" || fail "$language: the first run didn't install"
  grep -qx "simee: $dir/bin/simee $pinned" <<<"$first" || fail "$language: another simee than the one installed"
  grep -qE '^devices: [0-9]+$' <<<"$first" || fail "$language: no device list"
  [[ $("$dir/bin/simee" --version) == *"$pinned"* ]] || fail "$language: the installed simee is another version"
  [[ -S $dir/state/simee.sock ]] || fail "$language: no server in the state directory"
  touch "$base/$language.before"
  second=$(example "$language" "$dir")
  grep -qx "already installed: $pinned" <<<"$second" || fail "$language: the second run installed again"
  [[ $(grep '^devices:' <<<"$second") == "$(grep '^devices:' <<<"$first")" ]] || fail "$language: another device list: $second"
  [[ -z $(find "$dir/bin" "$dir/download" -type f -newer "$base/$language.before") ]] || fail "$language: the second run downloaded"
done
[[ ! -e ~/.simee ]] || fail "something was written in ~/.simee: $(ls -A ~/.simee)"
echo "both clients installed simee, started it and listed the devices"
