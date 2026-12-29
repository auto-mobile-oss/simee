#!/usr/bin/env bash
# prepare_ready.sh SIMEE APK INSTALLED_SDK READY_DIR [RUNTIME_FLAGS]
#
# A ready-to-run folder for one APK, built from an SDK that already has the runtime, layoutlib and system image installed
# (`simee host-app APK --no-sandbox --install` once). It holds:
#   sdk/        a hard-linked copy of the installed SDK whose dalvikvm64 is a wrapper adding RUNTIME_FLAGS (default
#               -Xusejit:false: see REPORT.md, it helps runs of a few steps and costs CPU in long ones)
#   app.apk     the copy simee itself makes of the APK so ART can map its code, from the SDK's cache (made by one warm-up
#               run). Running from it skips the read and SHA-256 of the whole APK that each run of the original makes
#               (about 170 ms of a start here), and the structure check note beside it is already written.
#   run.sh      simee host-app on app.apk with this folder's SDK; extra arguments are passed on (--step ...)
# The warm-up run also builds what a first run builds (the compiled native half, the framework read), so the first
# run after this is a later run. Nothing here weakens a check: the runtime still verifies each class, and the sandbox is
# a separate matter (these runs are --no-sandbox, REPORT.md says why).
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
simee=$(realpath "$1") apk=$(realpath "$2") src=$(realpath "$3") ready=$4 flags=${5--Xusejit:false}
mkdir -p "$ready"
ready=$(realpath "$ready")
"$here/make_flag_sdk.sh" "$src" "$ready/sdk" "$flags"
ANDROID_HOME=$ready/sdk "$simee" host-app "$apk" --no-sandbox >/dev/null   # warm-up: makes the APK's copy
copy=$(ls -t "$ready/sdk/simee/host-art/host-app/apks/"*-2.apk | head -1)
ln -sf "$copy" "$ready/app.apk"
cat >"$ready/run.sh" <<EOS
#!/usr/bin/env bash
exec env ANDROID_HOME="$ready/sdk" "$simee" host-app "$copy" --no-sandbox "\$@"
EOS
chmod +x "$ready/run.sh"
ANDROID_HOME=$ready/sdk "$simee" host-app "$copy" --no-sandbox >/dev/null   # second warm-up: the note for the copy's own path
# What a run reads, into the page cache (hard links share it with the original files): a cold cache costs a start about 0.6 s here
find "$ready/sdk/simee/host-art" -type f -exec cat {} + >/dev/null
cat "$copy" >/dev/null
echo "ready: $ready/run.sh (APK copy $copy)"
