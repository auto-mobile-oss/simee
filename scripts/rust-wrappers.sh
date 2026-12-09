# shellcheck shell=bash
# Sourced by scripts/cloud-env-setup.sh and scripts/hive-repair.sh: the /usr/local/bin wrappers for
# the toolchain, written the same way by both so setup and repair never drift.
#
# Shells that never read ~/.bashrc (Ubuntu's returns early when non-interactive) find the toolchain
# through these: small wrappers that carry RUSTUP_HOME and CARGO_HOME, which a relocated toolchain
# (/workspaces) needs, then run rustup's proxy of the same name.

# The tools that get a wrapper (read by the scripts that source this file).
# shellcheck disable=SC2034
SIMEE_RUST_WRAPPED=(cargo rustc rustup rustfmt cargo-clippy cargo-fmt rustdoc)

# Prints the wrapper for one tool: simee_rust_wrapper RUSTUP_HOME CARGO_HOME TOOL
simee_rust_wrapper() {
  # shellcheck disable=SC2016 # the wrapper expands these when it runs
  printf '#!/bin/sh\nexport RUSTUP_HOME="${RUSTUP_HOME:-%s}" CARGO_HOME="${CARGO_HOME:-%s}"\nexec "%s/bin/%s" "$@"\n' \
    "$1" "$2" "$2" "$3"
}

# Installs one wrapper (mode 0755), replacing whatever is there, a dangling link included:
# simee_install_rust_wrapper RUSTUP_HOME CARGO_HOME TOOL BIN [SUDO]
simee_install_rust_wrapper() {
  local tmp
  tmp=$(mktemp "${TMPDIR:-/tmp}/simee-wrap.XXXXXX") || return 1
  simee_rust_wrapper "$1" "$2" "$3" >"$tmp" &&
    ${5:-} rm -f "$4/$3" &&
    ${5:-} install -m 0755 "$tmp" "$4/$3"
  local rc=$?
  rm -f "$tmp"
  return "$rc"
}
