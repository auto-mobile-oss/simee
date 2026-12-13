#!/usr/bin/env bash
# Tests for scripts/ondevice-build.sh's Android half with a fake gradlew: the daemon is on for a
# local run and `--no-daemon` only when CI is set (#3678). Runs on any host, no SDK or JDK.
#
#   scripts/test-ondevice-build.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-ondevice-build.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() {
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}

# A copy of the script in a fake checkout whose gradlew records its command line and writes an APK.
mkdir -p "$work/scripts" "$work/ondevice/android" "$work/sdk"
cp "$here/ondevice-build.sh" "$work/scripts/"
printf '[workspace.package]\nversion = "1.2.3"\n' >"$work/Cargo.toml"
cat >"$work/ondevice/android/gradlew" <<'STUB'
#!/usr/bin/env bash
echo "$*" >"$FAKE_GRADLE_LOG"
mkdir -p app/build/outputs/apk/debug
: >app/build/outputs/apk/debug/app-debug.apk
STUB
chmod +x "$work/ondevice/android/gradlew"

# run <name> [CI value]: runs the build, leaving stdout in $work/stdout and the command line in $work/args.
run() {
  rm -f "$work/args"
  env -u CI ${2:+CI=$2} ANDROID_HOME="$work/sdk" FAKE_GRADLE_LOG="$work/args" \
    bash "$work/scripts/ondevice-build.sh" --out "$work/out" android >"$work/stdout" 2>"$work/stderr"
}

run local
check "local: the build succeeds" "$([ -f "$work/args" ] && echo ok)"
check "local: no --no-daemon" "$(grep -q -- '--no-daemon' "$work/args" && echo no || echo ok)"
check "local: the rest of the command line is unchanged" \
  "$(grep -qx -- '--console=plain -PVERSION_NAME=1.2.3 assembleDebug' "$work/args" && echo ok)"
check "local: prints the APK" "$(grep -q '^android-apk .*/android/app-debug.apk$' "$work/stdout" && echo ok)"

run ci 1
check "CI: --no-daemon first, as before" \
  "$(grep -qx -- '--no-daemon --console=plain -PVERSION_NAME=1.2.3 assembleDebug' "$work/args" && echo ok)"

exit $((fails > 0))
