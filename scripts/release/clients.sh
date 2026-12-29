#!/usr/bin/env bash
# The Python and Go clients as a release ships them (docs/release-packages.md "Client libraries").
#
#   scripts/release/clients.sh <version> <new directory>
#
# Puts the Python client's wheel and source archive in the directory, installs each into an empty environment and
# imports it, and checks the Go module at this commit. Uploads nothing. Fails when a client isn't <version>.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
version=${1:?the version} out=${2:?a new directory}
mkdir "$out"
out=$(cd "$out" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fail() {
  echo "::error::$1"
  exit 1
}

go_version=$(sed -n 's/^const Version = "\(.*\)"$/\1/p' clients/go/install.go)
[[ $go_version == "$version" ]] || fail "the Go client is made for ${go_version:-no version}, not $version"
(cd clients/go && go vet ./... && go build ./...)

python3 -m venv "$work/build"
"$work/build/bin/pip" install -q "build==1.6.1"
"$work/build/bin/python" -m build --outdir "$out" clients/python
wheel=$out/simee-$version-py3-none-any.whl
sdist=$out/simee-$version.tar.gz
for file in "$wheel" "$sdist"; do
  [[ -f $file ]] || fail "$(basename "$file") wasn't built: $(ls "$out")"
  python3 -m venv --clear "$work/try"
  "$work/try/bin/pip" install -q "$file"
  # From an empty directory, so that nothing of the checkout is imported.
  mkdir -p "$work/empty"
  imported=$(cd "$work/empty" && "$work/try/bin/python" -c 'import simee, importlib.metadata as m; print(simee.VERSION, m.version("simee"))')
  [[ $imported == "$version $version" ]] || fail "$(basename "$file") says it is $imported"
done
unzip -l "$wheel" >"$work/files"
for name in simee/py.typed simee/_methods.py licenses/LICENSE; do
  grep -q "$name" "$work/files" || fail "the wheel has no $name"
done
echo "both clients are $version"
