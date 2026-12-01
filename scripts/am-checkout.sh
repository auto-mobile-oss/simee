# shellcheck shell=bash
# Source this: `am_checkout <explicit path or empty>` prints the AutoMobile checkout's absolute path.
# Order: the explicit argument, then $AUTO_MOBILE_DIR, then ../auto-mobile next to this repository.
# A path that isn't a directory is an error that says how to set it (a git worktree, for one,
# has no ../auto-mobile beside it).
am_checkout() {
  local given=${1:-} src dir
  if [ -n "$given" ]; then
    src="the checkout argument"
    dir=$given
  elif [ -n "${AUTO_MOBILE_DIR:-}" ]; then
    src="AUTO_MOBILE_DIR"
    dir=$AUTO_MOBILE_DIR
  else
    src="the default ../auto-mobile"
    dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/../auto-mobile"
  fi
  [ -d "$dir" ] || {
    echo "no AutoMobile checkout at $dir ($src): clone it, then set AUTO_MOBILE_DIR=<path> or pass the path as the last argument" >&2
    return 1
  }
  (cd "$dir" && pwd)
}

# On macOS: stop with the fix when `xcode-select` points at an Xcode that is gone and DEVELOPER_DIR
# (scripts/xcode-env.sh sets it when it finds an installed Xcode) names none.
am_require_xcode() {
  [ "$(uname -s)" = Darwin ] || return 0
  [ -z "${DEVELOPER_DIR:-}" ] || return 0
  local sel
  sel=$(/usr/bin/xcode-select -p 2>/dev/null || true)
  [ -n "$sel" ] && [ ! -d "$sel" ] || return 0
  echo "xcode-select points at $sel, which doesn't exist: set DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer (your Xcode's path), or run \`sudo xcode-select -s <Xcode.app>\`" >&2
  return 1
}
