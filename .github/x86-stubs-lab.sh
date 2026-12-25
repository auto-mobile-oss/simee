#!/usr/bin/env bash
# What .github/workflows/x86-stubs-lab.yml runs. Each lab branch has its own.
# This one: Android to zygote, profiled and then counted with the trace, and the bench over the trace's windows, all on one CPU.
set -euo pipefail
if grep -q GenuineIntel /proc/cpuinfo; then echo "an Intel host: measured already"; exit 0; fi
rustc -O --edition 2024 -o "$RUNNER_TEMP/ways" docs/research/x86-stubs-lab/ways.rs
cargo build --locked --profile dist -p simee-emu 2>&1 | tail -2
mkdir -p bins/a out
cp target/dist/emu bins/a/timed
export ANDROID_HOME="$RUNNER_TEMP/sdk" ANDROID_SDK_ROOT="$RUNNER_TEMP/sdk" ANDROID_AVD_HOME="$RUNNER_TEMP/avd" SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1
sudo chmod 666 /dev/kvm
sudo apt-get update -q > /dev/null
sudo apt-get install -yq --no-install-recommends libx11-6 libxcb1 libpulse0 libgl1 libxkbfile1 libx11-xcb1 linux-tools-common "linux-tools-$(uname -r)" > /dev/null
sudo sysctl -q kernel.perf_event_paranoid=-1 kernel.kptr_restrict=0 kernel.perf_event_max_sample_rate=20000
{
  bins/a/timed -provision 36 -tag default -abi x86_64 -no-renderer
  bins/a/timed -create-avd bench -sysdir system-images/android-36/default/x86_64 -no-golden
  bins/a/timed -provision-renderer
} 2>&1 | tail -5
"$ANDROID_HOME/platform-tools/adb" start-server
export ARMS='[{"name":"a","ref":"lab","sha":"lab","merge":""}]'
export SETTINGS='{"refs":"lab","rounds":"1","until":"zygote","cpu":"soft","with":"lab","references":"none","counts":"yes"}'
python3 -I .github/x86-stubs-boot.py boot || true
for stub in miss indirect enter landing; do
  echo "=== annotated $stub"
  grep -vE '^ +0\.00 ' "out/a-profile.$stub.annotated" | cut -c1-110 || true
done
ls -l out/window-* || true
echo "=== ways"
"$RUNNER_TEMP/ways" out/window-*.bin
