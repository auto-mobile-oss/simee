#!/usr/bin/env python3
"""What a sampled boot on simee's arm64 interpreter ran (docs/research/arm64-boot-profile.md).

    scripts/soft-arm-profile.py <dir> [--top N]

<dir> holds what scripts/soft-arm-android.sh leaves under EMU_ARM_SAMPLE: samples (and samples.n
for vCPU n), kallsyms, modules and android.log. Shares are given by instructions (samples) and by host time (the time
each sampled instruction took, less the clock's own cost).
"""

import argparse
import bisect
import collections
import json
import pathlib
import re

# The first of these that matches a name anywhere in the stack, from the leaf up, is the sample's
# activity. Order matters: what a caller is for comes after what the leaf is plainly doing.
ACTIVITIES = [
    ("page clearing and copying", r"^(__pi_)?(clear_page|copy_page|clear_highpage|copy_highpage)|^__pi_memset|^__memset|^memset"),
    ("memcpy and user copies", r"^(__pi_)?mem(c(py|mp|hr)|move)|^__arch_(copy|clear)|copy_(from|to)_(iter|user)|^str(n?cmp|len|nlen|scpy)"),
    ("verity and hashing", r"verity|sha(1|256|512)|crc32|dm_bufio|fsverity"),
    ("decompression", r"lz4|z_erofs|zstd|inflate|LZ4|decompress"),
    ("disk and block", r"virtio_?blk|virtblk|blk_|bio_|submit_bio|dm_|scsi|^bdev"),
    ("filesystems", r"erofs|ext4|f2fs|jbd2|vfs_|filemap|path_(openat|lookup)|do_sys_open|lookup_|d_alloc|__d_|readdir|fuse|sysfs|kernfs|proc_"),
    ("page faults", r"do_mem_abort|do_page_fault|handle_mm_fault|do_translation_fault|do_anonymous|filemap_map|do_fault|wp_page"),
    ("mmap, fork, exec and exit", r"do_mmap|vm_mmap|mprotect|munmap|copy_process|kernel_clone|do_exit|do_execve|load_elf|unmap_|zap_|free_pgtables|dup_mm|madvise|do_vmi"),
    ("memory allocation and reclaim", r"alloc_pages|free_pages|kmem_cache|kmalloc|kfree|slab|vmalloc|rmqueue|shrink_|kswapd|lru_|compaction|khugepaged"),
    ("locking and RCU", r"_raw_spin|spin_lock|mutex|rwsem|futex|rcu|percpu_(down|up)"),
    ("scheduler and idle", r"schedule|pick_next|enqueue_|dequeue_|try_to_wake|load_balance|update_(curr|load|rq)|cpuidle|do_idle|context_switch|__switch_to"),
    ("timers and clock", r"hrtimer|arch_timer|tick_|timekeep|ktime|run_timer|delay"),
    ("interrupts and softirq", r"irq|gic_|softirq|tasklet|ipi_"),
    ("binder", r"binder"),
    ("networking and sockets", r"sock|unix_|netlink|tcp_|udp_|skb|vsock"),
    ("BPF, SELinux, audit and seccomp", r"bpf|selinux|avc_|security_|audit|seccomp"),
    ("module loading", r"load_module|finit_module|apply_relocat|module_"),
    ("tracing, printing and console", r"trace_|ftrace|printk|vsnprintf|console|pl011|uart|hvc_|tty"),
    ("graphics and input drivers", r"drm_|virtio_gpu|goldfish|dma_buf|input_"),
    ("system call entry and return", r"el0|ret_to_user|invoke_syscall|do_el|el1|kernel_entry|^vectors|ret_to_kernel"),
]


class Symbols:
    def __init__(self, text):
        rows = []
        for line in text.splitlines():
            parts = line.split()
            if len(parts) < 3 or parts[1] not in "tTwW":
                continue
            address = int(parts[0], 16)
            module = parts[3].strip("[]") if len(parts) > 3 else "vmlinux"
            if address and not parts[2].startswith("$"):
                rows.append((address, parts[2], module))
        rows.sort()
        self.addresses = [r[0] for r in rows]
        self.rows = rows
        named = {name: address for address, name, module in rows if module == "vmlinux"}
        self.end = max((a for a, _, m in rows if m == "vmlinux"), default=0)
        self.start = named.get("_stext", named.get("_text", 0))

    def look(self, address):
        i = bisect.bisect_right(self.addresses, address) - 1
        if i < 0 or address - self.addresses[i] > 1 << 20:
            return ("[no symbol]", "?")
        _, name, module = self.rows[i]
        # A compiler's clones are the function they came from.
        return (re.sub(r"\.(llvm|cfi_jt|constprop|isra|part|cold)\b.*$", "", name), module)


def activity(names):
    for name in names:
        for title, pattern in ACTIVITIES:
            if re.search(pattern, name):
                return title
    return "other kernel"


def scan(path):
    """The run's settings and the (end seconds, instructions) of each of a file's 30 s windows."""
    settings, ends = {}, []
    with open(path, encoding="ascii", errors="replace") as file:
        for line in file:
            if line.startswith("#"):
                _, key, value = line.split()
                settings[key] = float(value)
            elif line.startswith("B "):
                parts = line.split()
                ends.append((float(parts[1]), int(parts[2])))
    return settings, ends


def samples_of(path):
    """(window, sample) for each sample of a file; samples after the last window are dropped."""
    window = 0
    with open(path, encoding="ascii", errors="replace") as file:
        for line in file:
            if line.startswith("B "):
                window += 1
            elif line.startswith("S "):
                parts = line.split()
                if len(parts) >= 9:
                    yield window, (int(parts[1]), int(parts[2]), int(parts[3]), int(parts[4]), parts[5], int(parts[6], 16),
                                   [int(a, 16) for a in parts[7:]])


def phases(log, end):
    """(name, from, to) by the guest's own times of its services' starts."""
    marks = []
    for name, service in (("zygote", "zygote"), ("surfaceflinger", "surfaceflinger"), ("boot animation", "bootanim")):
        found = re.search(r"\[\s*([\d.]+)\][^\n]*starting service '%s'" % service, log)
        if found:
            marks.append((name, float(found.group(1))))
    done = re.search(r"boot completed in ([\d.]+)s", log)
    if done:
        end = float(done.group(1))
    names = ["kernel and init"] + ["from " + n for n, _ in marks]
    times = [0.0] + [t for _, t in marks] + [end]
    return [(names[i], times[i], times[i + 1]) for i in range(len(names))], end


def context(stack):
    """Whom the kernel was working for, and the system call or work function: `stack` is from the leaf up."""
    names = set(stack)
    call = next((n for n in stack if n.startswith("__arm64_sys_")), None)
    work = None
    if "process_scheduled_works" in names:
        below = stack[: stack.index("process_scheduled_works")]
        work = next((n for n in reversed(below) if n != "process_one_work"), None)
    if any(n.startswith("el1h_64_irq") for n in names):
        kind = "an interrupt and its softirqs"
    elif "el0_svc" in names:
        kind = "a system call"
    elif names & {"el0_da", "el0_ia"}:
        kind = "a program's page fault"
    elif "kthread" in names:
        kind = "a kernel thread"
    elif "do_idle" in names:
        kind = "the idle loop"
    else:
        kind = "other (boot, or a chain cut short)"
    return kind, call, work


# The system registers the translator reads and writes itself: (op0, op1, CRn, CRm, op2) of SP_EL0,
# TPIDR_EL1, TPIDR_EL0, TPIDRRO_EL0, DAIF, NZCV and CurrentEL.
TRANSLATED_REGISTERS = {(3, 0, 4, 1, 0), (3, 0, 13, 0, 4), (3, 3, 13, 0, 2), (3, 3, 13, 0, 3), (3, 3, 4, 2, 1),
                        (3, 3, 4, 2, 0), (3, 0, 4, 2, 2)}


def left_to_interpreter(kind, word):
    """Why EMU_ARM_TRANSLATE would hand this kernel instruction to the interpreter, or `None`
    (docs/design/arm64-translator.md "What is the interpreter's still"; devices and TLB misses, which
    a word doesn't show, are not counted)."""
    fields = ((word >> 19) & 3, (word >> 16) & 7, (word >> 12) & 15, (word >> 8) & 15, (word >> 5) & 7)
    if kind == "fp-simd-crypto":
        return "floating point, SIMD and crypto"
    if kind == "atomic-ordered" and (word >> 24) & 0x3F == 0x08 and not word & (1 << 23):
        return "exclusives and CASP"
    if kind == "system-register" and fields not in TRANSLATED_REGISTERS:
        return "other system registers"
    if kind == "cache-tlb-at" and fields != (1, 3, 7, 4, 1):
        return "TLBI, IC, DC but ZVA, AT"
    if kind == "barrier" and (word >> 5) & 7 == 4:
        return "DSB"
    if kind == "pstate" and not (fields[1] == 3 and fields[4] in (6, 7)):
        return "MSR to PSTATE but DAIF"
    if kind in ("eret", "exception-call"):
        return "ERET, SVC, HVC"
    if word & 0xFFFFFFDF == 0xD503205F:
        return "WFE, WFI"
    return None


class Totals:
    def __init__(self, clock):
        self.clock = clock
        self.count = 0
        self.ns = 0.0
        self.by = collections.defaultdict(lambda: collections.defaultdict(lambda: [0, 0.0]))

    def add(self, keys, count, ns):
        ns = ns - count * self.clock
        self.count += count
        self.ns += ns
        for table, key in keys:
            row = self.by[table][key]
            row[0] += count
            row[1] += ns

    def table(self, name, top=None):
        # By instructions: one preempted step, scaled up, would top a table ordered by time.
        rows = sorted(self.by[name].items(), key=lambda kv: -kv[1][0])
        print(f"\n{name}\n{'time':>7} {'instr':>7} {'ns/instr':>9}")
        for key, (count, ns) in rows[:top]:
            print(f"{100 * ns / self.ns:6.2f}% {100 * count / self.count:6.2f}% {ns / count:9.1f}  {key}")


def system_name(word):
    """The register or operation of an MRS, MSR or SYS word, by its fields."""
    op0, op1, crn, crm, op2 = (word >> 19) & 3, (word >> 16) & 7, (word >> 12) & 15, (word >> 8) & 15, (word >> 5) & 7
    kind = "mrs" if word & (1 << 21) else ("msr" if op0 >= 2 else "sys")
    return f"{kind} S{op0}_{op1}_C{crn}_C{crm}_{op2}"


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("dir", type=pathlib.Path)
    parser.add_argument("--top", type=int, default=40)
    args = parser.parse_args()
    symbols = Symbols((args.dir / "kallsyms").read_text(errors="replace"))
    log = (args.dir / "android.log").read_text(errors="replace")
    paths = sorted(args.dir.glob("samples*"))
    scans = [scan(path) for path in paths]
    settings = scans[0][0]
    spans, end = phases(log, max(ends[-1][0] for _, ends in scans if ends))
    clock = settings.get("clock_ns", 0.0)
    boot = Totals(clock)
    phase = {name: Totals(clock) for name, _, _ in spans}
    pcs = collections.Counter()
    instructions = 0
    for path, (_, ends) in zip(paths, scans):
        # Each window's phase, by its middle; `None` past the boot.
        previous, names = 0.0, []
        for seconds, so_far in ends:
            middle, previous = (previous + seconds) / 2, seconds
            names.append(next((n for n, a, b in spans if a <= middle < b), spans[-1][0]) if middle <= end else None)
        instructions += max((so_far for (_, so_far), name in zip(ends, names) if name), default=0)
        for window, (count, ns, el, burst, kind, word, addresses) in samples_of(path):
            current = names[window] if window < len(names) else None
            if not current:
                continue
            pc, lr, callers = addresses[0], addresses[1], addresses[2:]
            keys = [("instruction class", kind if el == 1 else "EL0 " + kind)]
            if el == 0:
                where = "EL0 after a fault on memory no stub maps" if burst else "EL0, single instructions (svc, the guest's faults)"
                keys += [("level", where), ("activity", where), ("module", "[user code]")]
            else:
                name, module = symbols.look(pc)
                # The link register names a leaf's caller, which the frame chain skips.
                stack = [name] + [symbols.look(a - 4)[0] for a in callers]
                what = activity(stack)
                keys += [("level", "EL1"), ("activity", what), ("module", module), ("function", f"{name} [{module}]")]
                whom, call, work = context(stack)
                keys.append(("context", whom))
                if call:
                    keys.append(("system call", call.removeprefix("__arm64_sys_")))
                if work:
                    keys.append(("work item", work))
                for above in set(stack):
                    keys.append(("function with its callees", above))
                why = left_to_interpreter(kind, word)
                keys.append(("kernel instructions under the translator", why or "translated"))
                if why:
                    keys.append(("left to the interpreter, where", f"{why}: {name}"))
                if kind in ("system-register", "cache-tlb-at"):
                    keys.append(("system instructions", f"{system_name(word)} in {name}"))
                if kind in ("atomic-ordered", "barrier", "pstate", "eret", "hint", "exception-call"):
                    keys.append(("helper instructions", f"{kind} in {name}"))
                pcs[pc] += count
            boot.add(keys, count, ns)
            phase[current].add(keys, count, ns)
    every = settings.get("every", 32768)
    print(f"boot: {end:.0f} s, {instructions / 1e9:.1f} billion instructions interpreted, {boot.count} samples (one in {every:.0f})")
    print(f"time in the sampled steps, scaled: {boot.ns * every / 1e9:.0f} s; mean {boot.ns / boot.count:.1f} ns an instruction")
    print(f"symbols: {len(symbols.rows)}; clock cost taken off each sample: {clock:.1f} ns")
    boot.table("level")
    boot.table("instruction class")
    boot.table("kernel instructions under the translator")
    boot.table("left to the interpreter, where", 25)
    boot.table("context")
    boot.table("system call", 20)
    boot.table("work item", 20)
    boot.table("activity")
    boot.table("module", args.top)
    boot.table("function", args.top)
    boot.table("function with its callees", args.top)
    boot.table("system instructions", 25)
    boot.table("helper instructions", 25)
    ordered = sorted(pcs.values(), reverse=True)
    total, running, out = sum(ordered), 0, {}
    for i, count in enumerate(ordered, 1):
        running += count
        for share in (0.5, 0.9, 0.99):
            if share not in out and running >= share * total:
                out[share] = i
    print(f"\nEL1 addresses sampled: {len(ordered)}; that hold 50, 90, 99 % of EL1 samples: {json.dumps(list(out.values()))}")
    for name, a, b in spans:
        totals = phase[name]
        if not totals.count:
            continue
        print(f"\n==== phase: {name}, {a:.0f} to {b:.0f} s, {100 * totals.count / boot.count:.1f} % of instructions")
        totals.table("level")
        totals.table("activity", 12)
        totals.table("function", 15)


if __name__ == "__main__":
    main()
