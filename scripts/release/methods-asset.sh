#!/usr/bin/env bash
# methods-asset.sh <simee> <out>: the release's methods.json (#4126, docs/clients.md): clients/methods.json with
# `table_hash`, the method table's hash as <simee>'s `identity` answers it after the `+` of `build`. The file in the
# repository has no hash: it changes with every method, so any two open changes to the table would conflict.
set -euo pipefail
simee=$1 out=$2
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
SIMEE_STATE_DIR="$tmp" "$simee" serve --socket "$tmp/s" >"$tmp/log" 2>&1 &
server=$!
trap 'kill -INT "$server" 2>/dev/null || true; wait "$server" || true; rm -rf "$tmp"' EXIT
for _ in $(seq 100); do
  [[ -S $tmp/s ]] && break
  sleep 0.1
done
SIMEE_STATE_DIR="$tmp" "$simee" call identity --socket "$tmp/s" >"$tmp/identity" || {
  cat "$tmp/log" >&2
  exit 1
}
python3 -I - "$tmp/identity" "$here/../../clients/methods.json" "$out" <<'PY'
import json, re, sys

identity, table, out = sys.argv[1:]
build = json.load(open(identity))["build"]
found = re.fullmatch(r"[^+]+\+([0-9a-f]{16})", build)
if not found:
    sys.exit(f"methods-asset.sh: identity's build has no table hash: {build}")
with open(table, encoding="utf-8") as f:
    asset = {"table_hash": found[1], **json.load(f)}
with open(out, "w", encoding="utf-8") as f:
    json.dump(asset, f, ensure_ascii=False, indent=2)
    f.write("\n")
PY
echo "methods-asset.sh: $out has table_hash $(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["table_hash"])' "$out")"
