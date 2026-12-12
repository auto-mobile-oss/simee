#!/usr/bin/env bash
# Publish every publishable workspace crate (`simee` and the `simee-*` crates) whose current
# version is not yet on crates.io. Safe to rerun after a partial failure (rate limit, network):
# crates already uploaded are skipped. .github/workflows/release.yml runs it with a trusted
# publishing token.
#   scripts/publish.sh            # publish what is missing
#   scripts/publish.sh --dry-run  # package + verify what is missing, upload nothing
set -euo pipefail
cd "$(dirname "$0")/.."

# crates.io sparse index path for a crate name (https://doc.rust-lang.org/cargo/reference/registry-index.html).
index_path() {
  local n="$1"
  case ${#n} in
    1) echo "1/$n" ;;
    2) echo "2/$n" ;;
    3) echo "3/${n:0:1}/$n" ;;
    *) echo "${n:0:2}/${n:2:2}/$n" ;;
  esac
}

# Prints "name version" for each workspace crate that is publishable (publish != []).
# Stops first on metadata crates.io refuses at upload, which a dry run doesn't check: at most 5
# keywords of at most 20 characters each, at most 5 categories. Found mid-publish, it would leave
# the release half uploaded.
crates="$(cargo metadata --no-deps --format-version 1 --locked | python3 -c '
import json, sys
bad = []
for p in json.load(sys.stdin)["packages"]:
    if p["publish"] is None or p["publish"]:
        kw, cat = p.get("keywords") or [], p.get("categories") or []
        if len(kw) > 5 or len(cat) > 5 or any(len(k) > 20 for k in kw):
            name, path = p["name"], p["manifest_path"]
            bad.append(f"{name}: crates.io takes at most 5 keywords of 20 characters and 5 categories ({path})")
        print(p["name"], p["version"])
for b in bad:
    print(b, file=sys.stderr)
sys.exit(1 if bad else 0)
')"

args=()
while read -r name version; do
  if curl -fsS "https://index.crates.io/$(index_path "$name")" 2>/dev/null |
    python3 -c 'import json,sys; v=sys.argv[1]; sys.exit(0 if any(json.loads(l)["vers"]==v for l in sys.stdin if l.strip()) else 1)' "$version"; then
    echo "skip    $name $version (already on crates.io)"
  else
    echo "publish $name $version"
    args+=(-p "$name")
  fi
done <<<"$crates"

if [ ${#args[@]} -eq 0 ]; then
  echo "nothing to publish"
  exit 0
fi
# With several -p, cargo publishes in dependency order and waits for each to reach the index.
cargo publish --locked "${args[@]}" "$@"
