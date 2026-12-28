#!/usr/bin/env python3
"""Compares what a guest sees of two x86 machines (#4822).

    python3 -I scripts/ci/x86-guest-diff.py <results dir> <accepted.toml> <machine> <other machine>...

<results dir> is scripts/ci/x86-guest-compare.sh's: <machine>/facts holds what
scripts/ci/x86-guest-collect.sh wrote in that guest. Each file becomes a set of facts without what
differs from boot to boot (counts, times, slots, loop numbers). A fact only one machine has must match
an entry of <accepted.toml>, which says why; one that matches none fails, and so does an entry that
matches nothing with every machine compared, so the list can't go stale.
"""

import collections
import pathlib
import re
import sys
import tomllib

# Properties that name a boot, not a machine.
VOLATILE_PROPS = re.compile(
    r"^(cache_key|ro\.boottime|init\.svc|debug\.tracing|persist\.sys\.boot|persist\.adb\.wifi|sys\.system_server"
    r"|sys\.boot\.|dev\.mnt|ro\.runtime|service\.sf|persist\.log|log\.tag|.*[._]pid\b|.*uptime|.*timestamp"
    r"|ro\.boot\.qemu\.(avd_name|adb\.pubkey)|ro\.boot\.boottime|sys\.usb|selinux\.|apexd\.|persist\.netd\.stable_secret)"
)
KERNEL_TROUBLE = re.compile(r"\b(error|errors|fail|failed|warning|bug|unable|timeout|timed out|invalid|firmware bug|stall|lockup)\b", re.I)
# Android's own userspace, which logs to the kernel's buffer too.
USERSPACE = re.compile(
    r"^(init|ueventd|servicemanager|hwservicemanager|vndservicemanager|selinux|SELinux|libprocessgroup|audit|type=|\w*BpfLoad"
    r"|binder|apexd|vold|logd|lmkd|healthd|linkerconfig|btf|capability|netd|bpfloader|update_verifier)"
)


def lines(path):
    return path.read_text(errors="replace").replace("\r", "").splitlines() if path.exists() else []


def squeeze(s):
    return re.sub(r"\s+", " ", s).strip()


def count(facts):
    """The same fact n times becomes one fact that says so."""
    return {f if n == 1 else f"{f} (x{n})" for f, n in collections.Counter(facts).items()}


def cpuinfo(rows):
    for row in {squeeze(r) for r in rows if ":" in r}:
        key, _, value = row.partition(":")
        key, value = key.strip(), value.strip()
        if key in ("processor", "core id", "apicid", "initial apicid", "cpu MHz", "bogomips"):
            continue
        if key in ("flags", "bugs", "vmx flags"):
            yield from (f"{key} {v}" for v in value.split())
        else:
            yield f"{key}: {value}"


def interrupts(rows):
    for row in rows[1:]:
        fields = row.split()
        rest = [f for f in fields[1:] if not f.isdigit()]
        # A named line (NMI, LOC) is the kernel's own list; an I/O line says its chip, pin and user.
        if fields and fields[0].rstrip(":").isdigit() and rest:
            text = re.sub(r"PCI-MSIX-\S+", "PCI-MSIX", " ".join(rest))
            yield re.sub(r"virtio\d+", "virtio", text)


def resources(rows):
    for row in rows:
        what = squeeze(row.partition(" : ")[2])
        if what and not re.match(r"Kernel |System RAM", what):
            yield re.sub(r"virtio\d+|0000:00:\S+", lambda m: "virtio" if m[0].startswith("v") else "a PCI function", what)


def devices(rows):
    kind = ""
    for row in rows:
        if row.endswith("devices:"):
            kind = row.split()[0].lower()
        elif row.strip():
            yield f"{kind} {row.split()[1]}"


def dev(rows):
    for row in rows:
        f = row.split()
        if len(f) > 6 and f[0][0] in "bcl":
            mode, owner, group = f[0], f[2], f[3]
            name = row.split(" -> ")[0].split()[-1]
            if not re.match(r"loop\d+|dm-\d+|tty\d*$|ptyp|ttyp|ashmem", name):
                yield f"{name} {mode} {owner} {group}"


def props(rows):
    for row in rows:
        m = re.match(r"\[(.*?)\]: \[(.*)", row)
        if m and not VOLATILE_PROPS.match(m[1]):
            yield f"{m[1]}={m[2].rstrip(']')}"


def mounts(rows):
    for row in rows:
        f = row.split()
        if len(f) >= 4:
            source = re.sub(r"(loop|dm-)\d+", r"\1N", f[0])
            yield f"{source} {f[1]} {f[2]}"


def dmesg(rows):
    for row in rows:
        text = squeeze(re.sub(r"^(<\d+>)?\[[^\]]*\](\[[^\]]*\])? ?", "", row))
        if KERNEL_TROUBLE.search(text) and not USERSPACE.match(text):
            yield re.sub(r"0x[0-9a-f]+|\b\d+\b", "N", text)


def links(rows):
    for row in rows:
        m = re.match(r"\d+: ([^:@]+)\S*:? <([^>]*)>.* mtu (\d+)", row)
        if m:
            yield f"{m[1]} <{m[2]}> mtu {m[3]}"


def inputs(rows):
    """A device a line: its name and every event kind and range it says it has."""
    name, bits = None, []
    for row in [*rows, "add device"]:
        if row.startswith("add device"):
            if name:
                yield f"{name}: {squeeze(' '.join(bits))}"
            name, bits = None, []
        elif "name:" in row:
            name = row.split('"')[1]
        elif re.search(r"[A-Z]{2,}", row):
            bits.append(re.sub(r"value -?\d+, ", "", row.strip()))


def pci(directory):
    for f in sorted(directory.iterdir()) if directory.exists() else []:
        v = dict(r.split(" ", 1) for r in lines(f) if " " in r and not r.startswith(("resource", "config")))
        config = next((r.split()[1] for r in lines(f) if r.startswith("config ")), "")
        yield " ".join([
            f"{v.get('vendor')}:{v.get('device')}", f"subsystem {v.get('subsystem_vendor')}:{v.get('subsystem_device')}",
            f"revision {v.get('revision')}", f"class {v.get('class')}", f"driver {v.get('driver')}", f"msi {v.get('msi')}",
            f"capabilities {' '.join(capabilities(bytes.fromhex(config)))}",
        ])  # fmt: skip


def capabilities(config):
    if len(config) < 256 or not config[6] & 0x10:
        return ["none"]
    at, seen = config[0x34], []
    while at >= 0x40 and len(seen) < 48:
        seen.append({0x01: "pm", 0x05: "msi", 0x09: f"virtio{config[at + 3]}", 0x10: "pcie", 0x11: "msix"}.get(config[at], f"{config[at]:#x}"))
        at = config[at + 1]
    return sorted(seen) or ["none"]


def acpi(directory):
    for f in sorted(directory.iterdir()) if directory.exists() else []:
        if f.suffix != ".dsl":
            yield f.name


def plain(drop="", sub=()):
    def read(rows):
        for row in rows:
            row = squeeze(row)
            for pattern, to in sub:
                row = re.sub(pattern, to, row)
            if row and not (drop and re.search(drop, row)):
                yield row

    return read


def sensors(rows):
    """Each sensor in use, its clients' periods in order: Android lists them as the clients came."""
    for r in rows:
        if re.match(r"^\s*0x[0-9a-f]+\)", r):
            r = squeeze(re.sub(r"^\s*0x\S+\)", "", r))
            yield re.sub(r"\{([^{}]*)\}", lambda m: "{" + ", ".join(sorted(m[1].split(", "), key=lambda v: (len(v), v))) + "}", r)


READERS = {
    "acpi-devices": plain(sub=[(r":\S+ \S+ ", " "), (r"^device .*", "")]),
    "block": plain(sub=[(r"(zram0) sectors \d+", r"\1")]),
    "bootconfig": plain(r"avd_name|adb\.pubkey|boottime"),
    "classes": plain(),
    "clocks": plain(),
    "cmdline": lambda rows: iter(" ".join(rows).split()),
    "cpu-topology": plain(sub=[("^/sys/devices/system/cpu/", "")]),
    "cpuinfo": cpuinfo,
    "crash": plain("beginning of"),
    "dev": dev,
    "devices": devices,
    "dmesg": dmesg,
    "features": plain(),
    "getevent": inputs,
    "getprop": props,
    "interrupts": interrupts,
    "iomem": resources,
    "ioports": resources,
    "ip-addr": plain(sub=[(r"^\d+: ", ""), (r"\\.*", ""), (r"inet6 fe80\S+", "inet6 link-local")]),
    "ip-link": links,
    "misc": plain(sub=[(r"^\d+ ", "")]),
    "modules": lambda rows: (r.split()[0] for r in rows if r.strip()),
    "mounts": mounts,
    "platform": plain(),
    "sensors": sensors,
    "virtio": plain(sub=[(r"^virtio\d+ \S+ ", "")]),
    "virtio-ports": plain(sub=[(r"^vport\S+ ?", ""), (r"^cat: .*", "a port without a name")]),
    "vulnerabilities": plain(sub=[("^/sys/devices/system/cpu/vulnerabilities/", "")]),
}


def read(facts):
    if not (facts / "getprop").exists():
        sys.exit(f"{facts}: no facts were collected there")
    found = {f"{name}: {f}" for name, reader in READERS.items() for f in count(reader(lines(facts / name)))}
    found |= {f"pci: {f}" for f in count(pci(facts / "pci"))}
    return found | {f"acpi: table {f}" for f in acpi(facts / "acpi")}


def main():
    if len(sys.argv) < 5:
        sys.exit(__doc__)
    results, rules = pathlib.Path(sys.argv[1]), tomllib.loads(pathlib.Path(sys.argv[2]).read_text())["accept"]
    ours, others = sys.argv[3], sys.argv[4:]
    used, bad = set(), 0
    mine = read(results / ours / "facts")
    for other in others:
        theirs = read(results / other / "facts")
        diffs = [(ours, f) for f in mine - theirs] + [(other, f) for f in theirs - mine]
        reasons = collections.Counter()
        print(f"## {ours} and {other}: {len(mine & theirs)} facts in common, {len(diffs)} differences")
        for machine, fact in sorted(diffs, key=lambda d: (d[1], d[0])):
            hit = next((i for i, r in enumerate(rules) if other in r.get("with", others) and re.search(r["fact"], fact)), None)
            if hit is None:
                bad += 1
                print(f"::error::only {machine} has {fact}")
            else:
                used.add(hit)
                reasons[rules[hit]["why"]] += 1
        for why, n in reasons.most_common():
            print(f"  {n:4} accepted: {why}")
    stale = [r["fact"] for i, r in enumerate(rules) if i not in used and not r.get("sometimes") and set(r.get("with", others)) <= set(others)]
    for fact in stale:
        print(f"::error::nothing matches {fact!r} any more: take it out of {sys.argv[2]}")
    print(f"{bad} unexplained, {len(stale)} stale")
    return 1 if bad or stale else 0


if __name__ == "__main__":
    sys.exit(main())
