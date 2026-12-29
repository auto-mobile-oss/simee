# Sourced, not run. How many jobs a script here starts at once.
#
#   . "$here/cores.sh"
#   jobs=$(cores)      # the cores of the waaagh grant this runs in, else one per CPU
#   jobs=$(cores 4)    # the granted cores, else 4
#
# `waaagh build run` sets WAAAGH_BUILD_CORES to the cores it granted, on a machine that several
# builds share. Anything but a positive whole number there counts as no grant.
# shellcheck shell=bash
cores() {
  if [[ ${WAAAGH_BUILD_CORES:-} =~ ^[1-9][0-9]*$ ]]; then
    echo "$WAAAGH_BUILD_CORES"
  else
    echo "${1:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 2)}"
  fi
}
