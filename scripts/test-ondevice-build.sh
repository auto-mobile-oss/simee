#!/usr/bin/env bash
# Tests for scripts/ondevice-build.sh's Android half with a fake bazel: what it builds and tests, the
# APKs' names, and which ones a configured release key signs, never naming a password (#4732). Runs on
# any host, no SDK or JDK.
#
#   scripts/test-ondevice-build.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-ondevice-build.XXXXXX")
work=$(cd "$work" && pwd) # as the script prints it: macOS's TMPDIR ends in a slash
trap 'rm -rf "$work"' EXIT
fails=0
check() {
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}

# A copy of the script in a fake checkout. The fake bazel records its command lines, and whether a
# signing run was given the passwords in its environment.
mkdir -p "$work/scripts" "$work/ondevice/android" "$work/bin" "$work/home" "$work/apks"
cp "$here/ondevice-build.sh" "$work/scripts/"
cat >"$work/bin/bazel" <<'STUB'
#!/usr/bin/env bash
echo "$*" >>"$FAKE_BAZEL_LOG"
case " $* " in
  *" cquery "*)
    for m in control-proxy playground/app prototype-app-shell wear-fixture; do
      mkdir -p "bazel-out/x/bin/ondevice/android/$m"
      : >"bazel-out/x/bin/ondevice/android/$m/${m##*/}.apk"
      echo "bazel-out/x/bin/ondevice/android/$m/${m##*/}_unsigned.apk"
      echo "bazel-out/x/bin/ondevice/android/$m/${m##*/}.apk"
    done
    ;;
  *" sign "*) [[ $SIMEE_KS_PASS == 'store secret' && $SIMEE_KEY_PASS == key=secret ]] && echo "passwords in the environment" >>"$FAKE_BAZEL_LOG" ;;
esac
STUB
chmod +x "$work/bin/bazel"

# run [NAME=VALUE...] -- ARGS: runs the script with those in its environment.
run() {
  local vars=()
  while [ "$1" != -- ]; do
    vars+=("$1")
    shift
  done
  shift
  rm -f "$work/log"
  env -u RELEASE_KEYSTORE_PATH -u RELEASE_KEYSTORE_PASSWORD -u RELEASE_KEY_ALIAS -u RELEASE_KEY_PASSWORD -u GRADLE_USER_HOME \
    HOME="$work/home" PATH="$work/bin:$PATH" FAKE_BAZEL_LOG="$work/log" ${vars[@]+"${vars[@]}"} \
    bash "$work/scripts/ondevice-build.sh" --out "$work/out" "$@" >"$work/stdout" 2>"$work/stderr"
}

run -- android
check "builds the APKs with Bazel" "$(grep -qx 'build --config=android //ondevice/android:apks' "$work/log" && echo ok)"
check "prints each APK under its module's path, the unsigned ones left out" "$([ "$(sed "s,$work/out/android/,," "$work/stdout" | tr '\n' ' ')" = \
  'android-apk control-proxy-debug.apk android-apk playground-app-debug.apk android-apk prototype-app-shell-base-debug.apk android-apk wear-fixture-debug.apk ' ] && echo ok)"
check "no release key: nothing is signed" "$(grep -q ' sign ' "$work/log" || echo ok)"

run BAZEL_FLAGS=--config=cache -- --bazel --test android
check "--test runs the modules' tests, with BAZEL_FLAGS" \
  "$(grep -q '^test --config=android --config=cache //ondevice/android:apks .*//ondevice/android/protocol:tests .*//ondevice/android/control-proxy:tests$' "$work/log" && echo ok)"

: >"$work/ondevice/android/release.jks"
key=("RELEASE_KEYSTORE_PATH=release.jks" "RELEASE_KEYSTORE_PASSWORD=store secret" "RELEASE_KEY_ALIAS=upload" "RELEASE_KEY_PASSWORD=key=secret")
run "${key[@]}" -- android
signed=$(grep -c "sign --ks $work/ondevice/android/release.jks --ks-key-alias upload .*/\(control-proxy\|playground-app\)-debug.apk$" "$work/log")
check "a release key in the environment signs CtrlProxy and the playground" "$([ "$signed" = 2 ] && [ "$(grep -c ' sign ' "$work/log")" = 2 ] && echo ok)"
check "the passwords go in apksigner's environment" "$([ "$(grep -c '^passwords in the environment$' "$work/log")" = 2 ] && echo ok)"
check "no output or command line has a password" "$(grep -q secret "$work/log" "$work/stdout" "$work/stderr" || echo ok)"

run "${key[@]:0:3}" -- android
check "half a release key signs nothing" "$(grep -q ' sign ' "$work/log" || echo ok)"

mkdir -p "$work/home/.gradle"
printf '%s\n' "# comment" "${key[@]/=/ = }" >"$work/home/.gradle/gradle.properties"
run -- android
check "a release key in ~/.gradle/gradle.properties signs them too" "$([ "$(grep -c '^passwords in the environment$' "$work/log")" = 2 ] && echo ok)"

exit $((fails > 0))
