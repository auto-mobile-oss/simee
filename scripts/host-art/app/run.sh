#!/usr/bin/env bash
# Runs an Android app's Activity on host ART: no emulator, no KVM, no binder driver.
#
#   scripts/host-art/app/run.sh [runner options] --apk <app.apk>
#
# Runner options (Config.java): --activity <class>, --size 1080x2400, --density 420, --shot <png>
# (draw the first frame, write it and exit), --sock <path> (serve the control socket), --out <dir>,
# --data <dir>, --unpaced, --timeout-ms <n>.
#
# It builds what it needs in $SIMEE_HART_APP_WORK (default /tmp/simee-hart-app): the runner's dex
# (runner/src, compiled against the framework class files and dexed with the D8 of the host ART
# build), libsimee_host.so (native/) and, through scripts/host-art/lib.sh, the probe and the
# framework's boot classpath. Environment:
#   SIMEE_HART_OUT      the out dir of scripts/host-art/build/build.sh (required)
#   SIMEE_HART_FW       scripts/host-art/extract-framework.sh's output for the image (required)
#   SIMEE_HART_NATIVE   layoutlib-runtime's libandroid_runtime.so for the image's release (required)
#   SIMEE_HART_CLASSES  a jar of the framework's class files (Robolectric's android-all of the
#                       same release): the runner compiles against it (required)
#   SIMEE_HART_APP_WORK build directory
# Stdout and stderr are the run's log; the runner prints its own lines as "host-art: ...".
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
art=${SIMEE_HART_OUT:?set SIMEE_HART_OUT to the out dir of scripts/host-art/build/build.sh}
fw=${SIMEE_HART_FW:?set SIMEE_HART_FW to the extract-framework.sh output}
native=${SIMEE_HART_NATIVE:?set SIMEE_HART_NATIVE to layoutlib-runtime\'s libandroid_runtime.so}
classes=${SIMEE_HART_CLASSES:?set SIMEE_HART_CLASSES to a jar of the framework class files}
work=${SIMEE_HART_APP_WORK:-/tmp/simee-hart-app}
mkdir -p "$work"

# shellcheck source=../lib.sh
. "$here/../lib.sh"
hart_setup "$art" "$fw" "$classes" "$work/probe" "$native" >&2

# The runner's dex, rebuilt when a source is newer.
runner=$work/runner.jar
if [[ ! -f $runner || -n $(find "$here/runner/src" -name '*.java' -newer "$runner" | head -1) ]]; then
  rm -rf "$work/runner-classes" && mkdir -p "$work/runner-classes"
  javac --release 17 -nowarn -proc:none -cp "$classes" -d "$work/runner-classes" "$here"/runner/src/dev/simee/hostart/*.java
  java -cp "$art/framework/d8.jar" com.android.tools.r8.D8 --min-api 35 --lib "$classes" \
    --output "$runner" "$work"/runner-classes/dev/simee/hostart/*.class
fi

# The natives library, rebuilt when its sources or the generator's inputs change.
lib=$work/natives/libsimee_host.so
if [[ ! -f $lib || -n $(find "$here/native" -type f -newer "$lib" | head -1) ]]; then
  "$here/native/build.sh" "$classes" "$work/natives" >&2
fi
export SIMEE_HOST_NATIVES=$lib

hart_main "$runner" dev.simee.hostart.Boot "$@"
