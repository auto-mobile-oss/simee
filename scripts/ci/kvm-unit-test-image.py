#!/usr/bin/env python3
"""Wraps a kvm-unit-tests program as a bzImage that simee's x86 board can boot (#4822).

    scripts/ci/kvm-unit-test-image.py <test.flat> <environment file> <out bzImage> <RAM MiB> [args...]

The programs are 32-bit multiboot ELFs, which QEMU's `-kernel` loads; the board's loader takes Linux's
64-bit entry only. The image is a stub at that entry which copies the program to where it was linked,
writes the multiboot information QEMU would (the environment file is its one module), leaves long mode
and jumps in. Needs `as`, `ld` and `objcopy`.
"""

import struct
import subprocess
import sys
import tempfile

LOAD = 0x600_0000
INFO = 0x9_0000  # Below the video window, above what the board's loader wrote.
STUB = """
    .code64
    .globl _start
_start:
    cld
    lea table(%rip), %rbx
1:  mov 16(%rbx), %rcx
    mov 24(%rbx), %rdx
    mov %rcx, %rax
    or %rdx, %rax
    jz 2f
    mov (%rbx), %rsi
    mov 8(%rbx), %rdi
    rep movsb
    xor %eax, %eax
    mov %rdx, %rcx
    rep stosb
    add $32, %rbx
    jmp 1b
2:  lgdt gdtr(%rip)
    pushq $8
    lea low(%rip), %rax
    push %rax
    lretq
    .code32
low:
    mov $0x10, %eax
    mov %eax, %ds
    mov %eax, %es
    mov %eax, %ss
    mov %eax, %fs
    mov %eax, %gs
    mov %cr0, %eax
    and $0x7fffffff, %eax
    mov %eax, %cr0
    mov $0xc0000080, %ecx
    rdmsr
    and $0xfffffeff, %eax
    wrmsr
    xor %eax, %eax
    mov %eax, %cr4
    mov %eax, %cr3
    mov $INFO, %ebx
    mov $0x2badb002, %eax
    mov $ENTRY, %ecx
    jmp *%ecx
    .align 8
gdt: .quad 0, 0x00cf9b000000ffff, 0x00cf93000000ffff
gdtr: .word 23
    .quad gdt
    .align 8
table:
"""


def segments(elf):
    """The program's entry and its (address, bytes, size in memory)."""
    assert elf[:5] == b"\x7fELF\x01", "not a 32-bit ELF"
    entry, phoff = struct.unpack_from("<II", elf, 24)
    size, count = struct.unpack_from("<HH", elf, 42)
    parts = []
    for i in range(count):
        kind, off, _, paddr, filesz, memsz = struct.unpack_from("<6I", elf, phoff + i * size)
        if kind == 1 and memsz:
            parts.append((paddr, elf[off : off + filesz], memsz))
    return entry, parts


def information(args, env, ram_mib):
    """The multiboot information at INFO, with what it points at."""
    ram = ram_mib << 20
    ranges = [(0, 0x9_0000, 1), (0x9_0000, 0x7_0000, 2), (0x10_0000, ram - 0x10_0000, 1)]
    memory = b"".join(struct.pack("<IQQI", 20, *r) for r in ranges)
    module = struct.pack("<4I", INFO + 0x200, INFO + 0x200 + len(env), 0, 0)
    flags = 1 | 4 | 8 | 64
    head = struct.pack("<13I", flags, 640, (ram >> 10) - 1024, 0, INFO + 0x800, 1, INFO + 0x100, 0, 0, 0, 0, len(memory), INFO + 0x180)
    out = bytearray(0x1000)
    for at, room, data in [(0, 0x100, head), (0x100, 0x80, module), (0x180, 0x80, memory), (0x200, 0x600, env), (0x800, 0x800, " ".join(args).encode() + b"\0")]:
        assert len(data) <= room, f"{len(data)} bytes at {at:#x}"
        out[at : at + len(data)] = data
    return bytes(out)


def link(entry, table):
    source = STUB + "".join("    .quad {:#x}, {:#x}, {:#x}, {:#x}\n".format(*row) for row in table)
    with tempfile.TemporaryDirectory() as d:
        subprocess.run(
            ["as", "--64", "--defsym", f"INFO={INFO}", "--defsym", f"ENTRY={entry}", "-o", f"{d}/stub.o", "-"], input=source.encode(), check=True
        )
        subprocess.run(["ld", "-Ttext", hex(LOAD + 0x200), "-o", f"{d}/stub", f"{d}/stub.o"], check=True)
        subprocess.run(["objcopy", "-O", "binary", "-j", ".text", f"{d}/stub", f"{d}/stub.bin"], check=True)
        with open(f"{d}/stub.bin", "rb") as f:
            return f.read()


def main():
    flat, env, out, ram_mib = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4])
    with open(flat, "rb") as f:
        entry, parts = segments(f.read())
    with open(env, "rb") as f:
        parts.append((INFO, information([flat.rsplit("/", 1)[-1], *sys.argv[5:]], f.read(), ram_mib), 0x1000))
    end = max(paddr + memsz for paddr, _, memsz in parts)
    assert end <= LOAD, f"the program reaches {end:#x}, over the image at {LOAD:#x}"
    body, table = b"", []
    for paddr, data, memsz in parts:
        table.append((LOAD + 0x1000 + len(body), paddr, len(data), memsz - len(data)))
        body += data + bytes(-len(data) % 16)
    stub = link(entry, [*table, (0, 0, 0, 0)])
    assert len(stub) <= 0xE00, f"a stub of {len(stub)} bytes"
    kernel = bytes(0x200) + stub + bytes(0xE00 - len(stub)) + body

    setup = bytearray(0x400)  # The boot sector and one setup sector; no real-mode code.
    struct.pack_into("<BHI", setup, 0x1F1, 1, 0, len(kernel) // 16 + 1)
    struct.pack_into("<HBB4sH", setup, 0x1FE, 0xAA55, 0xEB, 0x26C - 0x202, b"HdrS", 0x020F)
    setup[0x211] = 1  # Loaded high.
    struct.pack_into("<I", setup, 0x214, LOAD)
    struct.pack_into("<IIBBHI", setup, 0x22C, 0x7FFF_FFFF, 0x20_0000, 0, 21, 1, 2047)
    struct.pack_into("<QI", setup, 0x258, LOAD, len(kernel) + 0x1000)
    with open(out, "wb") as f:
        f.write(setup + kernel)


main()
