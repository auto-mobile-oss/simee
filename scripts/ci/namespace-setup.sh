#!/usr/bin/env bash
# Namespace trial runners (.github/workflows/namespace-trial.yml): make the cache volume writable,
# install the apt packages named, ffmpeg, and the toolchain rust-toolchain.toml pins, into the
# volume (RUSTUP_HOME and CARGO_HOME point there), so a warm run installs nothing.
set -euo pipefail
: "${GITHUB_PATH:?}" "${GITHUB_STEP_SUMMARY:?}" "${CARGO_HOME:?}"
start=$(date +%s)
sudo mkdir -p /cache
sudo chown "$(id -u):$(id -g)" /cache
mkdir -p /cache/tmp
if [ "$#" -gt 0 ]; then
  scripts/ci/apt-install.sh "$@"
fi
if bin=$(scripts/ci/ffmpeg-fetch.sh "${RUNNER_TEMP:-/tmp}/ffmpeg"); then
  dirname "$bin" >>"$GITHUB_PATH"
else
  scripts/ci/apt-install.sh ffmpeg
fi
if [ ! -x "$CARGO_HOME/bin/rustup" ]; then
  curl -sSf --proto '=https' --tlsv1.2 https://sh.rustup.rs | sh -s -- -y --no-modify-path --default-toolchain none
fi
echo "$CARGO_HOME/bin" >>"$GITHUB_PATH"
"$CARGO_HOME/bin/rustup" show active-toolchain || "$CARGO_HOME/bin/rustup" toolchain install
echo "| setup | $(($(date +%s) - start)) s |" >>"$GITHUB_STEP_SUMMARY"
