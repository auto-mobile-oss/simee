# shellcheck shell=sh disable=SC2012 # `ls` counts names the kernel makes; Android has no find -printf
# Run by `sh` as root inside an Android guest: writes what the guest sees of its machine to the
# directory $1, a file a subject (scripts/ci/x86-guest-compare.sh compares them between machines).
out=$1
rm -rf "$out"
mkdir -p "$out/acpi" "$out/pci"
for f in cpuinfo interrupts iomem ioports cmdline bootconfig meminfo modules mounts devices misc; do
  cat "/proc/$f" >"$out/$f" 2>&1
done
cat /proc/bus/input/devices >"$out/input"
getevent -pl >"$out/getevent" 2>&1
dmesg >"$out/dmesg"
getprop >"$out/getprop"
pm list features | sort >"$out/features"
dumpsys sensorservice >"$out/sensors" 2>&1
ip -o link >"$out/ip-link"
ip -o addr >"$out/ip-addr"
for d in /sys/devices/system/clocksource/clocksource0 /sys/devices/system/clockevents/*; do
  for f in available_clocksource current_clocksource current_device; do
    [ ! -f "$d/$f" ] || echo "${d##*/} $f: $(cat "$d/$f")"
  done
done >"$out/clocks"
for d in /sys/bus/pci/devices/*; do
  n=${d##*/}
  {
    for f in vendor device subsystem_vendor subsystem_device revision class irq; do echo "$f $(cat "$d/$f")"; done
    echo "driver $(basename "$(readlink "$d/driver")")"
    echo "msi $(ls "$d/msi_irqs" 2>/dev/null | wc -l)"
    sed 's/^/resource /' "$d/resource"
    echo "config $(od -An -v -tx1 "$d/config" | tr -d ' \n')"
  } >"$out/pci/$n"
done
for d in /sys/bus/virtio/devices/*; do
  echo "${d##*/} $(readlink -f "$d" | sed 's|.*/\([0-9a-f:.]*\)/virtio.*|\1|') device $(cat "$d/device") vendor $(cat "$d/vendor") driver $(basename "$(readlink "$d/driver")") features $(cat "$d/features")"
done >"$out/virtio"
for d in /sys/class/virtio-ports/*; do echo "${d##*/} $(cat "$d/name")"; done >"$out/virtio-ports" 2>&1
for d in /sys/block/vd* /sys/block/zram0; do
  q=$d/queue
  echo "${d##*/} sectors $(cat "$d/size") ro $(cat "$d/ro") serial $(cat "$d/serial" 2>/dev/null)" \
    "queues $(ls "$d/mq" | wc -l) depth $(cat "$q/nr_requests") rotational $(cat "$q/rotational") cache $(cat "$q/write_cache")" \
    "logical $(cat "$q/logical_block_size") physical $(cat "$q/physical_block_size") segments $(cat "$q/max_segments")" \
    "discard $(cat "$q/discard_max_bytes") zeroes $(cat "$q/write_zeroes_max_bytes")"
done >"$out/block"
for t in /sys/firmware/acpi/tables/*; do [ ! -f "$t" ] || cat "$t" >"$out/acpi/${t##*/}"; done
for d in /sys/bus/acpi/devices/*; do echo "${d##*/} $(cat "$d/path" 2>/dev/null) status $(cat "$d/status" 2>/dev/null)"; done >"$out/acpi-devices"
for d in /sys/bus/platform/devices/*; do echo "${d##*/} $(basename "$(readlink "$d/driver")")"; done >"$out/platform"
ls -l /dev >"$out/dev" 2>&1
for d in /sys/class/power_supply/* /sys/class/thermal/* /sys/class/rtc/* /sys/class/sound/*; do echo "${d#/sys/class/}"; done >"$out/classes"
grep -r . /sys/devices/system/cpu/vulnerabilities >"$out/vulnerabilities" 2>&1
grep . /sys/devices/system/cpu/cpu0/cache/index*/* /sys/devices/system/cpu/cpu*/topology/*_list /sys/devices/system/cpu/cpu0/cpuidle/state*/name >"$out/cpu-topology" 2>/dev/null
logcat -d -b crash >"$out/crash" 2>&1
true
