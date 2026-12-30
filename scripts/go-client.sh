#!/usr/bin/env bash
# The Go client (clients/go, #4126): gofmt, go vet, and its tests against a fake server. Without Go it says so and
# passes; `--require` (CI) fails.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../clients/go"
if ! command -v go >/dev/null 2>&1; then
  echo "go-client: go isn't installed; nothing checked"
  [[ ${1:-} != --require ]]
  exit
fi
export GOTOOLCHAIN=local # Never downloads another Go.
unformatted=$(gofmt -l .)
if [[ -n $unformatted ]]; then
  echo "go-client: gofmt would change these (generated ones come from crates/sim-mcp/src/client_go.rs):" >&2
  echo "$unformatted" >&2
  exit 1
fi
go vet ./...
go test ./...
