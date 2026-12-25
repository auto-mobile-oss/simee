"""Run by gdb: steps from a guest's store to its next load, and counts what the interpreter does between them."""
import os
import re

import gdb

MAGIC = 0x1234567890ABCDEF
gdb.execute("set pagination off")
gdb.execute("set confirm off")
gdb.execute("set breakpoint pending on")
gdb.execute("rbreak stop_here")
gdb.execute("run")
gdb.execute("ignore 1 60")
gdb.execute("continue")
gdb.execute("set scheduler-locking on")
frame = gdb.selected_frame()
at = int(frame.read_register("rdi")) & (2**64 - 1)
memory = gdb.selected_inferior()
regs = "rax rbx rcx rdx rsi rdi rbp r8 r9 r10 r11 r12 r13 r14 r15".split()
trace, stored, loaded = [], None, None
while loaded is None and len(trace) < 20000:
    frame = gdb.selected_frame()
    pc = frame.pc()
    trace.append((frame.name(), frame.architecture().disassemble(pc)[0]["asm"]))
    gdb.execute("stepi", to_string=True)
    if stored is None:
        if bytes(memory.read_memory(at, 8)) == b"\xff" * 8:
            stored = len(trace)
    else:
        frame = gdb.selected_frame()
        if any(int(frame.read_register(r)) & (2**64 - 1) == MAGIC for r in regs):
            loaded = len(trace)
between = trace[stored:loaded]


def stores(asm):
    if re.match(r"(push|call)", asm):
        return True
    if re.match(r"(cmp|test|bt |prefetch|lea|nop|j)", asm):
        return False
    return re.search(r",(%[a-z]s:)?(-?0x[0-9a-f]+)?\([^()]*\)$", asm) is not None or re.match(r"(set|inc|dec|neg|not)\w* .*\)$", asm) is not None


locked = [asm for _, asm in between if re.match(r"(lock|xchg .*\(|mfence|cpuid|lfence|sfence)", asm)]
print(f"found steps {len(between)} instructions, {sum(stores(a) for _, a in between)} stores, locked {locked}")

if os.environ.get("GAP") == "Mfence":
    for name, asm in between:
        print("trace", "S" if stores(asm) else " ", (name or "")[-60:], "|", asm)
gdb.execute("kill")
gdb.execute("quit")
