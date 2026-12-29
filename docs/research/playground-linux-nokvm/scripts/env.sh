# Source me. Paths of this experiment; change them for another machine.
REPO=${REPO:-/workspaces/session-1798554744263-ef3a04-Goal-agent}
export ANDROID_HOME=${ANDROID_HOME:-/workspaces/sdk}
export ANDROID_AVD_HOME=${ANDROID_AVD_HOME:-/workspaces/avd}
export EMU=$REPO/target/release/emu SIMEE=$REPO/target/release/simee
export ADB=$ANDROID_HOME/platform-tools/adb
export APK=${APK:-/workspaces/apk/playground.apk}
export RES=$REPO/docs/research/playground-linux-nokvm/results
export PORT=${PORT:-5554}
export SERIAL=emulator-$PORT
export PKG=dev.jasonpearson.automobile.playground
now_ms() { date +%s%3N; }
# cpu_snap: "<user+nice+system+irq+softirq> <idle+iowait> <steal> <total>" jiffies of the whole host
cpu_snap() { awk '/^cpu /{u=$2+$3+$4+$7+$8; print u, $5+$6, $9, u+$5+$6+$9}' /proc/stat; }
# proc_cpu <pid>: utime+stime jiffies of a process
proc_cpu() { awk '{print $14+$15}' /proc/$1/stat 2>/dev/null; }
adbs() { timeout 60 "$ADB" -s "$SERIAL" "$@"; }
# What simee's native UI reader needs on the host (finding 1 in REPORT.md): a JDK with javac, build-tools and a platform.
export JAVA_HOME=${JAVA_HOME:-/workspaces/tools/jdk21}
# One `simee serve`, as a user's agent would run it; every call goes through it.
export SIMEE_STATE_DIR=${SIMEE_STATE_DIR:-/workspaces/simee-state}
