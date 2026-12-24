/*
 * What a guest's user space can't reach: a kernel of its own that changes page tables under QEMU's
 * soft TLB and looks for stale translations. scripts/qemu/bare-test.sh builds and runs it.
 *
 * global   A global page is remapped and dropped with INVLPG while other PCIDs have it cached. INVLPG
 *          drops a global translation whatever the PCID, so each of them must read, and run, the
 *          new page (Intel SDM volume 3A, "Operations that Invalidate TLBs").
 * walk     A page table sits in the shadow RAM at 0xD0000. Switching that RAM off takes the page
 *          table away with no CR3 write and no INVLPG: only the machine's memory map changed.
 *
 * Boots by multiboot, on the i440FX board emu uses. Prints one line per test on the first serial
 * port, and leaves through isa-debug-exit: status 33 is a pass, 35 a failure.
 */
typedef unsigned char u8;
typedef unsigned int u32;
typedef unsigned long u64;

#define PAGE 4096
#define ALIGNED __attribute__((aligned(PAGE), used))
#define PCIDS 6
#define ROUNDS 50
#define FAULT 0xdeadUL
#define NOFLUSH (1UL << 63)

u64 pml4[512] ALIGNED, pdpt[512] ALIGNED, pd[512] ALIGNED, pd_test[512] ALIGNED, pt_test[512] ALIGNED;
u8 boot_stack[4 * PAGE] ALIGNED;
static u8 pages[2][PAGE] ALIGNED;
u64 recover;

/* In .text, so that the multiboot header is in the file's first 8 kB, where the loader looks. */
asm(".text\n"
    ".align 4\n"
    ".long 0x1badb002, 0, -0x1badb002\n"
    ".code32\n"
    ".globl _start\n"
    "_start:\n"
    "  cli\n"
    "  cld\n"
    "  mov $boot_stack + 4 * 4096, %esp\n"
    "  movl $pdpt + 3, pml4\n"
    "  movl $pd + 3, pdpt\n"
    "  movl $0x83, pd\n" /* the first 4 MB, one to one */
    "  movl $0x200083, pd + 8\n"
    "  mov $pml4, %eax\n"
    "  mov %eax, %cr3\n"
    "  mov %cr4, %eax\n"
    "  or $0x20, %eax\n" /* PAE */
    "  mov %eax, %cr4\n"
    "  mov $0xc0000080, %ecx\n"
    "  rdmsr\n"
    "  or $0x100, %eax\n" /* long mode */
    "  wrmsr\n"
    "  mov %cr0, %eax\n"
    "  or $0x80000001, %eax\n"
    "  mov %eax, %cr0\n"
    "  lgdt gdt_desc\n"
    "  ljmp $8, $start64\n"
    ".code64\n"
    "start64:\n"
    "  mov $16, %eax\n"
    "  mov %eax, %ds\n"
    "  mov %eax, %es\n"
    "  mov %eax, %ss\n"
    "  call kmain\n"
    "1: hlt\n"
    "  jmp 1b\n"
    /* A page fault goes on at `recover`. */
    ".globl page_fault\n"
    "page_fault:\n"
    "  add $8, %rsp\n"
    "  push %rax\n"
    "  mov recover(%rip), %rax\n"
    "  mov %rax, 8(%rsp)\n"
    "  pop %rax\n"
    "  iretq\n"
    ".align 8\n"
    "gdt: .quad 0, 0x00af9a000000ffff, 0x00cf92000000ffff\n"
    "gdt_desc: .word 23\n"
    "  .long gdt, 0\n");

extern void page_fault(void);

static void outb(int port, u8 v) { asm volatile("outb %0, %w1" : : "a"(v), "Nd"(port)); }
static void outl(int port, u32 v) { asm volatile("outl %0, %w1" : : "a"(v), "Nd"(port)); }

static void print(const char *s)
{
    while (*s) {
        outb(0x3f8, *s++);
    }
}

static void print_n(u64 n)
{
    char b[21];
    int i = 20;

    b[i] = 0;
    do {
        b[--i] = '0' + n % 10;
        n /= 10;
    } while (n);
    print(b + i);
}

/* The word at @va, or FAULT when reading it faults. */
static u64 peek(u64 va)
{
    u64 v = FAULT;

    asm volatile("lea 1f(%%rip), %%rax\n"
                 "mov %%rax, recover(%%rip)\n"
                 "mov (%1), %0\n"
                 "1:"
                 : "+r"(v) : "r"(va) : "rax", "memory");
    return v;
}

static u32 run(u64 va) { return ((u32(*)(void))va)(); }
static void invlpg(u64 va) { asm volatile("invlpg (%0)" : : "r"(va) : "memory"); }

static int has_pcid;

/* Make @pcid current and keep what is cached for it. */
static void use(int pcid)
{
    u64 v = (u64)pml4 | (has_pcid ? (u64)pcid | NOFLUSH : 0);

    asm volatile("mov %0, %%cr3" : : "r"(v) : "memory");
}

/* The shadow RAM at 0xD0000 to 0xD3FFF: RAM, or what the bus has there. */
static void shadow(int on)
{
    outl(0xcf8, 0x8000005c);
    outb(0xcfc, on ? 3 : 0);
}

static u64 test_global(void)
{
    const u64 va = 0x40000000;
    u64 wrong = 0;

    pt_test[0] = (u64)pages[0] | 0x103;
    invlpg(va);
    for (int r = 0; r < ROUNDS; r++) {
        int now = r & 1, next = !now;

        for (int p = 1; p <= PCIDS; p++) {
            use(p);
            wrong += peek(va + 64) != (u64)(100 + now);
            wrong += run(va) != (u32)(1 + now);
        }
        pt_test[0] = (u64)pages[next] | 0x103;
        invlpg(va);
        for (int p = 1; p <= PCIDS; p++) {
            use(p);
            wrong += peek(va + 64) != (u64)(100 + next);
            wrong += run(va) != (u32)(1 + next);
        }
    }
    return wrong;
}

/* @ok: the page table was really there with the RAM on, and gone with it off. */
static u64 test_walk(int *ok)
{
    const u64 va = 0x40200000;
    volatile u64 *table = (volatile u64 *)0xd0000;
    u64 wrong = 0;

    pd_test[1] = (u64)table | 3;
    *ok = 1;
    for (int r = 0; r < ROUNDS; r++) {
        shadow(1);
        table[0] = (u64)pages[r & 1] | 3;
        invlpg(va);
        /* More than once, so that nothing after the last switch reads a page table anew. */
        for (int i = 0; i < 8; i++) {
            use(1 + (i & 1));
            *ok &= peek(va + 64) == (u64)(100 + (r & 1));
        }
        shadow(0);
        wrong += peek(va + 64) != FAULT;
        *ok &= !(table[0] & 1);
    }
    return wrong;
}

static int report(const char *name, u64 wrong, int ok)
{
    print(name);
    print(": ");
    print_n(wrong);
    print(" wrong answers");
    print(ok ? "\n" : ", and the test did not run as meant\n");
    return wrong == 0 && ok;
}

void kmain(void)
{
    static struct { u64 lo, hi; } idt[32] __attribute__((aligned(16)));
    static struct __attribute__((packed)) { unsigned short limit; u64 base; } idtr;
    u64 h = (u64)page_fault, cr4;
    u32 a = 1, b, c = 0, d;
    int pass, ok = 1;

    idt[14].lo = (h & 0xffff) | 8UL << 16 | 0x8eUL << 40 | (h >> 16 & 0xffff) << 48;
    idt[14].hi = h >> 32;
    idtr.limit = sizeof(idt) - 1;
    idtr.base = (u64)idt;
    asm volatile("lidt %0" : : "m"(idtr));

    asm volatile("cpuid" : "+a"(a), "=b"(b), "+c"(c), "=d"(d));
    has_pcid = c >> 17 & 1;
    asm volatile("mov %%cr4, %0" : "=r"(cr4));
    cr4 |= 1 << 7 | (has_pcid ? 1 << 17 : 0);
    asm volatile("mov %0, %%cr4" : : "r"(cr4));
    print(has_pcid ? "PCID: yes\n" : "PCID: no\n");

    for (int i = 0; i < 2; i++) {
        u8 *p = pages[i];

        p[0] = 0xb8; /* mov $1 + i, %eax; ret */
        p[1] = 1 + i;
        p[2] = p[3] = p[4] = 0;
        p[5] = 0xc3;
        *(u64 *)(p + 64) = 100 + i;
    }
    pdpt[1] = (u64)pd_test | 3;
    pd_test[0] = (u64)pt_test | 3;

    pass = report("global", test_global(), 1);
    h = test_walk(&ok);
    pass &= report("walk", h, ok);
    outb(0xf4, pass ? 0x10 : 0x11);
}
