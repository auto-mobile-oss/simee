// SPDX-License-Identifier: GPL-2.0-or-later
//
// How often would simee's own x86-64 translator miss its inline TLB? A QEMU plugin that runs an x86-64
// guest's loads and stores through several shapes of the TLB in docs/design/x86-translator.md
// section 2, and writes the counts. A measuring tool only: no code of simee's links to it.
//
//   cc -O2 -shared -fPIC -I$QEMU/include $(pkg-config --cflags glib-2.0) -o tlb-trace.so tlb-trace.c
//   qemu-system-x86_64 ... -plugin tlb-trace.so,out=tlb.tsv       (a QEMU built with --enable-plugins)
//
// For each vCPU: a table for the kernel's half and one for each of the last 8 PCIDs' user half,
// direct-mapped; one kept entry for accesses through rsp, in front of the table; behind it a second
// table of 4,096 entries, 4 ways, tagged with the PCID. Entries go as the guest invalidates them: CR3
// and CR4 writes, INVLPG, INVPCID. Every 5 s a line for each vCPU, counts since the start.
//
// What it leaves out, so the misses are a little low: write tags (first write to a clean page, code
// pages), entries of 4 KiB dropped by INVLPG of a 2 MiB page, and what helpers read by themselves
// (interrupt delivery). String instructions are counted apart: the design runs them a page at a time.
#include <qemu-plugin.h>
#include <glib.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

QEMU_PLUGIN_EXPORT int qemu_plugin_version = QEMU_PLUGIN_VERSION;

enum { CPUS = 16, VIEWS = 8, SHAPES = 6, WAYS = 4, SETS = 1024, MAX = 2048, KERNEL = 0xfff };
// Entries, and whether the index also folds in the next bits of the page number.
static const struct { unsigned entries; bool fold; const char *name; } shape[SHAPES] = {
    {256, false, "256"}, {512, false, "512"}, {1024, false, "1024"}, {2048, false, "2048"}, {256, true, "256f"}, {512, true, "512f"},
};
enum { USER, KERN, KERN_USER, CTXS }; // user code; kernel code on kernel memory; kernel code on user memory
enum { F_KERNEL = 1, F_STACK = 2, F_STRING = 4 };

typedef struct { uint64_t tag[SHAPES][MAX]; } Table; // page | 1, or 0
typedef struct {
    Table kernel, view[VIEWS];
    unsigned pcid[VIEWS];
    uint64_t used[VIEWS], clock;
    int cur;
    uint64_t second[SHAPES][SETS][WAYS]; // page | pcid
    uint8_t turn[SHAPES][SETS];
    uint64_t stack[2], last[2];
    // Counts
    uint64_t access[CTXS], stack_hit[CTXS], cross, string, miss[CTXS][SHAPES], walk[CTXS][SHAPES];
    uint64_t cr3, cr3_flush, flush_all, invlpg, evicted;
    struct qemu_plugin_register *reg[16];
    GByteArray *buf;
} Cpu;

static Cpu *cpus[CPUS];
static struct qemu_plugin_scoreboard *insns;
static FILE *out;

static inline unsigned slot(int s, uint64_t page) {
    uint64_t n = page >> 12;
    if (shape[s].fold) n ^= n >> (shape[s].entries == 256 ? 8 : 9);
    return n & (shape[s].entries - 1);
}

static void access_page(Cpu *c, int ctx, bool high, uint64_t page) {
    if (c->last[high] == (page | 1)) return; // the latest page is in every shape
    c->last[high] = page | 1;
    Table *t = high ? &c->kernel : &c->view[c->cur];
    uint64_t key = page | (high ? KERNEL : c->pcid[c->cur]);
    unsigned set = (page >> 12) & (SETS - 1);
    for (int s = 0; s < SHAPES; s++) {
        uint64_t *e = &t->tag[s][slot(s, page)];
        if (*e == (page | 1)) continue;
        *e = page | 1;
        c->miss[ctx][s]++;
        uint64_t *w = c->second[s][set];
        if (w[0] == key || w[1] == key || w[2] == key || w[3] == key) continue;
        c->walk[ctx][s]++;
        w[c->turn[s][set]++ % WAYS] = key;
    }
}

static void on_mem(unsigned vcpu, qemu_plugin_meminfo_t info, uint64_t va, void *user) {
    unsigned f = (uintptr_t)user;
    Cpu *c = cpus[vcpu];
    bool high = va >> 63;
    int ctx = !(f & F_KERNEL) ? USER : high ? KERN : KERN_USER;
    if (f & F_STRING) {
        c->string++;
        return;
    }
    c->access[ctx]++;
    uint64_t page = va & ~0xfffull;
    if (((va + (1u << qemu_plugin_mem_size_shift(info)) - 1) & ~0xfffull) != page) c->cross++;
    if (f & F_STACK) {
        if (c->stack[high] == (page | 1)) {
            c->stack_hit[ctx]++;
            return;
        }
        c->stack[high] = page | 1;
    }
    access_page(c, ctx, high, page);
}

static void drop_second(Cpu *c, unsigned pcid, uint64_t page, bool all, bool one_page) {
    for (int s = 0; s < SHAPES; s++)
        for (int i = 0; i < SETS; i++)
            for (int w = 0; w < WAYS; w++) {
                uint64_t *e = &c->second[s][i][w];
                if (all || ((*e & 0xfff) == pcid && (!one_page || (*e & ~0xfffull) == page))) *e = 0;
            }
}

static void forget_latest(Cpu *c) { memset(c->stack, 0, sizeof c->stack), memset(c->last, 0, sizeof c->last); }

static void flush_all(Cpu *c) {
    c->flush_all++;
    memset(&c->kernel, 0, sizeof c->kernel);
    memset(c->view, 0, sizeof c->view);
    drop_second(c, 0, 0, true, false);
    forget_latest(c);
}

static void flush_pcid(Cpu *c, unsigned pcid) {
    for (int v = 0; v < VIEWS; v++)
        if (c->pcid[v] == pcid) memset(&c->view[v], 0, sizeof(Table));
    drop_second(c, pcid, 0, false, false);
    forget_latest(c);
}

static void flush_page(Cpu *c, uint64_t va, unsigned pcid) {
    uint64_t page = va & ~0xfffull;
    bool high = va >> 63;
    for (int v = 0; v < (high ? 1 : VIEWS); v++) {
        if (!high && c->pcid[v] != pcid) continue;
        Table *t = high ? &c->kernel : &c->view[v];
        for (int s = 0; s < SHAPES; s++) {
            uint64_t *e = &t->tag[s][slot(s, page)];
            if (*e == (page | 1)) *e = 0;
        }
    }
    unsigned set = (page >> 12) & (SETS - 1);
    for (int s = 0; s < SHAPES; s++)
        for (int w = 0; w < WAYS; w++)
            if (c->second[s][set][w] == (page | (high ? KERNEL : pcid))) c->second[s][set][w] = 0;
    forget_latest(c);
}

static uint64_t reg(Cpu *c, int n) {
    uint64_t v = 0;
    g_byte_array_set_size(c->buf, 0);
    if (!c->reg[n] || !qemu_plugin_read_register(c->reg[n], c->buf) || c->buf->len < 8) return 0;
    memcpy(&v, c->buf->data, 8);
    return v;
}

// The address of a ModRM operand when it is a base and a displacement: what the kernel uses here.
typedef struct { int kind, base, reg; int64_t disp; } Special;
enum { S_CR3, S_CR4, S_INVLPG, S_INVPCID };

static void on_special(unsigned vcpu, void *user) {
    Cpu *c = cpus[vcpu];
    Special *s = user;
    uint64_t v;
    switch (s->kind) {
    case S_CR3: {
        v = reg(c, s->reg);
        // With page-table isolation Linux gives a process two PCIDs, bit 11 apart; the design's guest has none.
        unsigned pcid = v & 0x7ff;
        c->cr3++;
        if (!(v >> 63)) c->cr3_flush++, flush_pcid(c, pcid);
        int found = -1, oldest = 0;
        for (int i = 0; i < VIEWS; i++) {
            if (c->pcid[i] == pcid) found = i;
            if (c->used[i] < c->used[oldest]) oldest = i;
        }
        if (found < 0) {
            found = oldest;
            c->evicted++;
            c->pcid[found] = pcid;
            memset(&c->view[found], 0, sizeof(Table));
            c->stack[0] = c->last[0] = 0;
        }
        if (found != c->cur) c->stack[0] = c->last[0] = 0;
        c->cur = found;
        c->used[found] = ++c->clock;
        break;
    }
    case S_CR4: flush_all(c); break;
    case S_INVLPG:
        c->invlpg++;
        if (s->base < 0) flush_all(c);
        else flush_page(c, reg(c, s->base) + s->disp, c->pcid[c->cur]);
        break;
    case S_INVPCID: {
        uint64_t type = reg(c, s->reg), d[2];
        g_byte_array_set_size(c->buf, 0);
        if (type >= 2 || s->base < 0) { flush_all(c); break; }
        uint64_t at = reg(c, s->base) + s->disp;
        if (!qemu_plugin_read_memory_vaddr(at, c->buf, 16)) { flush_all(c); break; }
        memcpy(d, c->buf->data, 16);
        if (type == 1) flush_pcid(c, d[0] & 0x7ff);
        else c->invlpg++, flush_page(c, d[1], d[0] & 0x7ff);
        break;
    }
    default: break;
    }
}

// What an instruction does that matters here. Fills `s` and returns true for the ones that change the TLB.
static bool classify(const uint8_t *b, size_t n, unsigned *flags, Special *s) {
    size_t i = 0;
    int rex = 0;
    bool opsize = false;
    while (i < n && (b[i] == 0x66 || b[i] == 0x67 || b[i] == 0xf2 || b[i] == 0xf3 || b[i] == 0xf0 || b[i] == 0x2e || b[i] == 0x36 ||
                     b[i] == 0x3e || b[i] == 0x26 || b[i] == 0x64 || b[i] == 0x65))
        opsize |= b[i++] == 0x66;
    if (i < n && (b[i] & 0xf0) == 0x40) rex = b[i++];
    if (i >= n) return false;
    int map = 0;
    uint8_t op = b[i++];
    if (op == 0x0f && i < n) {
        map = 1, op = b[i++];
        if ((op == 0x38 || op == 0x3a) && i < n) map = op == 0x38 ? 2 : 3, op = b[i++];
    }
    if (map == 0) {
        if ((op >= 0xa4 && op <= 0xa7) || (op >= 0xaa && op <= 0xaf)) { *flags |= F_STRING; return false; }
        if ((op >= 0x50 && op <= 0x5f) || op == 0x68 || op == 0x6a || op == 0xe8 || op == 0xc3 || op == 0xc2 || op == 0xc9 || op == 0x9c ||
            op == 0x9d) {
            *flags |= F_STACK;
            return false;
        }
        if (op >= 0xb0 && op <= 0xbf) return false; // an immediate, not a ModRM
    }
    if (i >= n) return false;
    uint8_t modrm = b[i++];
    int mod = modrm >> 6, r = (modrm >> 3 & 7) | (rex & 4) << 1, rm = modrm & 7, base = -1;
    bool index = false;
    if (mod != 3) {
        if (rm == 4 && i < n) {
            uint8_t sib = b[i++];
            index = (sib >> 3 & 7) != 4 || (rex & 2);
            if ((sib & 7) != 5 || mod) base = (sib & 7) | (rex & 1) << 3;
        } else if (rm != 5 || mod)
            base = rm | (rex & 1) << 3;
        if (base == 4) *flags |= F_STACK;
    }
    s->reg = map == 1 && op == 0x22 ? (rm | (rex & 1) << 3) : r;
    s->base = index ? -1 : base;
    s->disp = 0;
    if (mod == 1 && i < n) s->disp = (int8_t)b[i];
    if (mod == 2 && i + 4 <= n) { int32_t d; memcpy(&d, b + i, 4), s->disp = d; }
    if (map == 1 && op == 0x22 && (r == 3 || r == 4)) { s->kind = r == 3 ? S_CR3 : S_CR4; return true; }
    if (map == 1 && op == 0x01 && mod != 3 && (r & 7) == 7) { s->kind = S_INVLPG; return true; }
    if (map == 2 && op == 0x82 && opsize) { s->kind = S_INVPCID; return true; }
    return false;
}

static void on_tb(struct qemu_plugin_tb *tb, void *user) {
    size_t n = qemu_plugin_tb_n_insns(tb);
    qemu_plugin_register_vcpu_tb_exec_inline_per_vcpu(tb, QEMU_PLUGIN_INLINE_ADD_U64, qemu_plugin_scoreboard_u64(insns), n);
    for (size_t i = 0; i < n; i++) {
        struct qemu_plugin_insn *in = qemu_plugin_tb_get_insn(tb, i);
        uint8_t b[16] = {0};
        size_t len = qemu_plugin_insn_data(in, b, sizeof b);
        unsigned flags = qemu_plugin_insn_vaddr(in) >> 63 ? F_KERNEL : 0;
        Special s = {0};
        if (classify(b, len, &flags, &s)) {
            // Translations of the few instructions that change the TLB: never freed.
            Special *keep = g_new(Special, 1);
            *keep = s;
            qemu_plugin_register_vcpu_insn_exec_cb(in, on_special, QEMU_PLUGIN_CB_R_REGS, keep);
        }
        qemu_plugin_register_vcpu_mem_cb(in, on_mem, QEMU_PLUGIN_CB_NO_REGS, QEMU_PLUGIN_MEM_RW, (void *)(uintptr_t)flags);
    }
}

static void on_vcpu(unsigned vcpu, void *user) {
    static const char *const name[16] = {"rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15"};
    if (vcpu >= CPUS) abort();
    Cpu *c = g_new0(Cpu, 1);
    c->buf = g_byte_array_new();
    for (int v = 1; v < VIEWS; v++) c->pcid[v] = 0x800; // no process's
    g_autoptr(GArray) regs = qemu_plugin_get_registers();
    for (guint i = 0; i < regs->len; i++) {
        qemu_plugin_reg_descriptor *d = &g_array_index(regs, qemu_plugin_reg_descriptor, i);
        for (int r = 0; r < 16; r++)
            if (!strcmp(d->name, name[r])) c->reg[r] = d->handle;
    }
    for (int r = 0; r < 16; r++)
        if (!c->reg[r]) fprintf(stderr, "tlb-trace: no register %s\n", name[r]), abort();
    cpus[vcpu] = c;
}

static void line(void) {
    double now = (double)g_get_real_time() / 1e6;
    for (int i = 0; i < CPUS; i++) {
        Cpu *c = cpus[i];
        if (!c) continue;
        fprintf(out, "%.1f\t%d\t%" PRIu64 "\t%" PRIu64 "\t%" PRIu64 "\t%" PRIu64 "\t%" PRIu64 "\t%" PRIu64 "\t%" PRIu64 "\t%" PRIu64, now, i,
                qemu_plugin_u64_get(qemu_plugin_scoreboard_u64(insns), i), c->string, c->cross, c->cr3, c->cr3_flush, c->flush_all, c->invlpg, c->evicted);
        for (int x = 0; x < CTXS; x++) {
            fprintf(out, "\t%" PRIu64 "\t%" PRIu64, c->access[x], c->stack_hit[x]);
            for (int s = 0; s < SHAPES; s++) fprintf(out, "\t%" PRIu64 "\t%" PRIu64, c->miss[x][s], c->walk[x][s]);
        }
        fputc('\n', out);
    }
    fflush(out);
}

static gpointer writer(gpointer unused) {
    for (;;) g_usleep(5 * G_USEC_PER_SEC), line();
    return NULL;
}

QEMU_PLUGIN_EXPORT int qemu_plugin_install(qemu_plugin_id_t id, const qemu_info_t *info, int argc, char **argv) {
    const char *path = NULL;
    for (int i = 0; i < argc; i++)
        if (g_str_has_prefix(argv[i], "out=")) path = argv[i] + 4;
    if (!path || !info->system_emulation || strcmp(info->target_name, "x86_64") || !(out = fopen(path, "a"))) {
        fprintf(stderr, "tlb-trace: needs out=FILE it can write, and an x86_64 system\n");
        return -1;
    }
    fprintf(out, "time\tcpu\tinsns\tstring\tcross\tcr3\tcr3_flush\tflush_all\tinvlpg\tevicted");
    static const char *const ctx[CTXS] = {"user", "kern", "kuser"};
    for (int x = 0; x < CTXS; x++) {
        fprintf(out, "\t%s\t%s_stack_hit", ctx[x], ctx[x]);
        for (int s = 0; s < SHAPES; s++) fprintf(out, "\t%s_miss_%s\t%s_walk_%s", ctx[x], shape[s].name, ctx[x], shape[s].name);
    }
    fputc('\n', out);
    insns = qemu_plugin_scoreboard_new(sizeof(uint64_t));
    qemu_plugin_register_vcpu_init_cb(id, on_vcpu, NULL);
    qemu_plugin_register_vcpu_tb_trans_cb(id, on_tb, NULL);
    g_thread_new("tlb-trace", writer, NULL);
    return 0;
}
