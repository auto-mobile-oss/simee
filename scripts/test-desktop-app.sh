#!/usr/bin/env bash
# Tests for scripts/desktop-app.sh with stub cargo, codesign and shim build (any host): the bundle
# carries the iOS camera shim beside its executable, where sim-api's find_shim looks, is signed
# after the shim is in, a shim that doesn't build fails the bundle with a clear message, and the
# bundle's build has its own target directory, leaving desktop/target/release's binary alone.
#
#   scripts/test-desktop-app.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-desktop-app.XXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd) # the script prints its root as pwd does: no doubled slash from TMPDIR
fails=0
check() {
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }

# A fake checkout: the script under test, the files it copies, a stub shim build and stub tools.
fake=$work/root
mkdir -p "$fake/scripts" "$fake/desktop" "$fake/assets/brand/macos" "$fake/assets/macos" "$fake/shims/ios-camera" "$work/bin"
cp "$here/desktop-app.sh" "$fake/scripts/desktop-app.sh"
printf '[package]\nname = "simee-desktop"\nversion = "1.2.3"\n' >"$fake/desktop/Cargo.toml"
printf '[workspace.package]\nversion = "1.2.3"\n' >"$fake/Cargo.toml"
echo icns >"$fake/assets/brand/macos/simee.icns"
echo '<string>@VERSION@</string>' >"$fake/assets/macos/Info.plist.in"
cat >"$fake/shims/ios-camera/build.sh" <<'STUB'
#!/usr/bin/env bash
[ -n "${FAKE_SHIM_FAIL:-}" ] && { echo "xcrun: error: SDK \"iphonesimulator\" cannot be located" >&2; exit 1; }
mkdir -p "$1"
echo shim >"$1/libsimee-camera.dylib"
echo hooks >"$1/libsimee-camera-hooks.dylib"
echo "$1"
STUB
# cargo writes where --target-dir says (target/ without one), as the real one does.
cat >"$work/bin/cargo" <<STUB
#!/usr/bin/env bash
echo "\$*" >>"$work/cargo.log"
dir=$fake/desktop/target
while [ \$# -gt 0 ]; do
  [ "\$1" = --target-dir ] && dir=\$2
  shift
done
mkdir -p "\$dir/release" "\$dir/t-1/release"
echo app-exe | tee "\$dir/t-1/release/simee-desktop" >"\$dir/release/simee-desktop"
STUB
# codesign records what it signed and whether the shim was in the bundle by then.
cat >"$work/bin/codesign" <<STUB
#!/usr/bin/env bash
app=\${!#}
[ -f "\$app/Contents/MacOS/ios-camera/libsimee-camera.dylib" ] && echo "shim-in \$*" >>"$work/codesign.log"
echo "\$*" >>"$work/codesign.log"
STUB
chmod +x "$fake/shims/ios-camera/build.sh" "$work/bin/cargo" "$work/bin/codesign"

# A `--features tooling` build already in desktop/target/release.
mkdir -p "$fake/desktop/target/release"
echo tooling-exe >"$fake/desktop/target/release/simee-desktop"
app=$fake/desktop/target/app/release/simee.app
out=$(PATH="$work/bin:$PATH" bash "$fake/scripts/desktop-app.sh" 2>"$work/err")
status=$?
check "builds and prints the bundle" "$(is [ "$status:$out" = "0:$app" ])"
check "the executable is in Contents/MacOS" "$(is [ "$(cat "$app/Contents/MacOS/simee-desktop" 2>/dev/null)" = app-exe ])"
check "it is built in its own target directory" "$(is grep -q -- "--target-dir $fake/desktop/target/app" "$work/cargo.log")"
check "the tooling build in target/release survives" "$(is [ "$(cat "$fake/desktop/target/release/simee-desktop")" = tooling-exe ])"
# sim-api's find_shim looks in ios-camera/ beside the executable: Contents/MacOS/ios-camera.
check "the shim is beside the executable" "$(is [ "$(cat "$app/Contents/MacOS/ios-camera/libsimee-camera.dylib" 2>/dev/null)" = shim ])"
check "its hooks are beside it" "$(is [ "$(cat "$app/Contents/MacOS/ios-camera/libsimee-camera-hooks.dylib" 2>/dev/null)" = hooks ])"
check "no fixture app in the bundle" "$(is [ ! -e "$app/Contents/MacOS/ios-camera/CameraFixture.app" ])"
check "Info.plist carries the version" "$(is grep -q '<string>1.2.3</string>' "$app/Contents/Info.plist")"
check "the bundle is signed ad hoc with the shim inside" "$(is grep -qx "shim-in -f -s - $app" "$work/codesign.log" 2>/dev/null)"

# release.yml's bundle, which is what users get, carries the notices before it is signed.
mkdir -p "$fake/scripts/release"
echo license >"$fake/LICENSE"
echo 'import sys; open(sys.argv[1], "w").write("notices of " + " ".join(sys.argv[2:4]))' >"$fake/scripts/release/licenses.py"
PATH="$work/bin:$PATH" bash "$fake/scripts/desktop-app.sh" --target t-1 >/dev/null 2>"$work/err"
resources=$fake/desktop/target/app/t-1/release/simee.app/Contents/Resources
check "a release's bundle carries the notices" "$(is [ "$(cat "$resources/THIRD_PARTY_LICENSES.txt" 2>/dev/null)" = "notices of --target t-1" ])"
check "and simee's license" "$(is [ -f "$resources/LICENSE" ])"

rm -rf "$fake/desktop/target" "$work/codesign.log"
out=$(FAKE_SHIM_FAIL=1 PATH="$work/bin:$PATH" bash "$fake/scripts/desktop-app.sh" 2>"$work/err")
status=$?
check "a shim that doesn't build fails the bundle" "$(is [ "$status" != 0 ])"
check "and says what it needs" "$(is grep -q 'iOS camera shim.*iOS simulator SDK' "$work/err")"
check "and builds no bundle" "$(is [ ! -e "$app" ])"

printf '[workspace.package]\nversion = "1.3.0"\n' >"$fake/Cargo.toml"
out=$(PATH="$work/bin:$PATH" bash "$fake/scripts/desktop-app.sh" 2>"$work/err")
status=$?
check "another version than the release's fails the bundle" "$(is [ "$status" != 0 ])"
check "and says both" "$(is grep -q "'1.2.3'.*'1.3.0'" "$work/err")"
check "and leaves no bundle" "$(is [ ! -e "$app" ])"

if [ "$fails" -gt 0 ]; then
  echo "test-desktop-app: $fails failed"
  exit 1
fi
echo "test-desktop-app: all passed"
