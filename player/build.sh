#!/usr/bin/env bash
# Builds the web player's package into player/js (docs/development.md "The web player"):
#
#   player/build.sh          # both wasm modules, the JavaScript, and the size check
#   player/build.sh --wasm   # the wasm modules and their size only: needs no npm package
#   player/build.sh --checks # the 3D module with what its browser test needs, beside cargo's output; prints the folder
#
# wasm/{core,scene}/ and dist/ are what the npm package carries; git ignores both. Needs the wasm32-unknown-unknown
# target, Node, and the wasm-bindgen CLI at exactly Cargo.lock's version. The JavaScript needs `npm ci --ignore-scripts`
# in player/js first. Nothing here downloads an npm package or publishes anything.
set -euo pipefail
cd "$(dirname "$0")"

wasm_only=0
checks=0
case "${1:-}" in
  --wasm) wasm_only=1 ;;
  --checks) checks=1 ;;
  "") ;;
  *)
    echo "usage: player/build.sh [--wasm|--checks]" >&2
    exit 2
    ;;
esac

target=wasm32-unknown-unknown
want=$(sed -n '/^name = "wasm-bindgen"$/{n;s/^version = "\(.*\)"$/\1/p;}' Cargo.lock)
have=$(wasm-bindgen --version 2>/dev/null | cut -d' ' -f2) || true
if [[ $have != "$want" ]]; then
  echo "player: needs wasm-bindgen $want, as Cargo.lock has it; found ${have:-none} (cargo install --locked wasm-bindgen-cli --version $want)" >&2
  exit 1
fi

# Rune's interface code must not reach the player: `core-web` draws nothing, `scene-web` uses only the GPU layer.
tree() { cargo tree --locked --target "$target" --edges normal,build --prefix none --format '{p}' --package "$1"; }
core_tree=$(tree simee-player-core-web)
scene_tree=$(tree simee-player-scene-web)
if grep -E '^rune' <<<"$core_tree"; then
  echo "player: core-web builds the Rune crates above; it must build none" >&2
  exit 1
fi
if grep -E '^(rune|rune-kit) v' <<<"$scene_tree"; then
  echo "player: scene-web builds the Rune crates above: leave simee-scene's \`compose\` feature off" >&2
  exit 1
fi

# No path of this machine in what a page downloads.
repo=$(cd .. && pwd)
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/home --remap-path-prefix=$repo=/simee"
# One package at a time: together, cargo would build the shared crates with both modules' features.
out=$(cargo metadata --locked --no-deps --format-version 1 | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
if [[ $checks == 1 ]]; then
  cargo build --locked --release --target "$target" --package simee-player-scene-web --features checks
  rm -rf "$out/scene-web-checks"
  wasm-bindgen --target web --out-dir "$out/scene-web-checks" "$out/$target/release/scene_web.wasm"
  echo "$out/scene-web-checks"
  exit
fi
rm -rf js/wasm js/dist
for module in core scene; do
  cargo build --locked --release --target "$target" --package "simee-player-$module-web"
  wasm-bindgen --target web --remove-name-section --out-dir "js/wasm/$module" "$out/$target/release/${module}_web.wasm"
done

if [[ $wasm_only == 1 ]]; then
  node test/size.mjs core scene
  exit
fi
if [[ ! -x js/node_modules/.bin/tsc ]]; then
  echo "player: run 'npm ci --ignore-scripts' in player/js first" >&2
  exit 1
fi
(cd js && npm run --silent build)
node test/size.mjs
