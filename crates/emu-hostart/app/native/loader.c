// PROOF for simee#5573, not for merging: loads an Android arm64 library (ELF, bionic) into host ART on an Apple
// silicon Mac. Appended to hostapp.c. Maps the file, relocates it, binds its imports, points its reads of Android's
// thread pointer at a block of our own, and gives it a JNI table of our own. An import that nothing provides gets a
// function that ends the process and names it.
#if defined(__APPLE__) && defined(__aarch64__)
#include <dlfcn.h>
#include <fcntl.h>
#include <libkern/OSCacheControl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#define SAY(...) (fprintf(stderr, "loader: " __VA_ARGS__), fputc('\n', stderr))
static _Noreturn void die(const char *library, const char *kind, const char *name) {
  SAY("%s called %s %s, which the host doesn't have", library, kind, name);
  _exit(97);
}

// --- Android's thread pointer. macOS keeps its own meaning in TPIDR_EL0 and rewrites it at each context switch, so
// each `mrs xN, TPIDR_EL0` becomes a branch to code that reads a pthread key's slot instead.
#define PAGE 16384ull
#define SLOTS 64
static pthread_key_t tls_key;
static uint64_t guard;
static void variables_make(uint64_t *tp); // elftls.c
static void variables_free(uint64_t *tp);
static void *tls_make(void) {
  uint64_t *tp = pthread_getspecific(tls_key);
  if (!tp) {
    tp = (uint64_t *)calloc(SLOTS * 2, 8) + SLOTS;
    tp[1] = (uint64_t)pthread_self();
    tp[5] = guard;
    pthread_setspecific(tls_key, tp);
  }
  variables_make(tp);
  return tp;
}
static void tls_free(void *tp) { variables_free(tp); free((uint64_t *)tp - SLOTS); }
// Called with every register live but x30.
__attribute__((naked, used)) static void tls_slow(void) {
  __asm__("sub sp, sp, #720\n stp x0, x1, [sp]\n stp x2, x3, [sp, #16]\n stp x4, x5, [sp, #32]\n stp x6, x7, [sp, #48]\n"
          "stp x8, x9, [sp, #64]\n stp x10, x11, [sp, #80]\n stp x12, x13, [sp, #96]\n stp x14, x15, [sp, #112]\n"
          "stp x16, x17, [sp, #128]\n stp x29, x30, [sp, #144]\n mrs x0, nzcv\n str x0, [sp, #160]\n"
          "stp q0, q1, [sp, #176]\n stp q2, q3, [sp, #208]\n stp q4, q5, [sp, #240]\n stp q6, q7, [sp, #272]\n"
          "stp q8, q9, [sp, #304]\n stp q10, q11, [sp, #336]\n stp q12, q13, [sp, #368]\n stp q14, q15, [sp, #400]\n"
          "stp q16, q17, [sp, #432]\n stp q18, q19, [sp, #464]\n stp q20, q21, [sp, #496]\n stp q22, q23, [sp, #528]\n"
          "stp q24, q25, [sp, #560]\n stp q26, q27, [sp, #592]\n stp q28, q29, [sp, #624]\n stp q30, q31, [sp, #656]\n"
          "add x29, sp, #144\n bl %c0\n"
          "ldp q0, q1, [sp, #176]\n ldp q2, q3, [sp, #208]\n ldp q4, q5, [sp, #240]\n ldp q6, q7, [sp, #272]\n"
          "ldp q8, q9, [sp, #304]\n ldp q10, q11, [sp, #336]\n ldp q12, q13, [sp, #368]\n ldp q14, q15, [sp, #400]\n"
          "ldp q16, q17, [sp, #432]\n ldp q18, q19, [sp, #464]\n ldp q20, q21, [sp, #496]\n ldp q22, q23, [sp, #528]\n"
          "ldp q24, q25, [sp, #560]\n ldp q26, q27, [sp, #592]\n ldp q28, q29, [sp, #624]\n ldp q30, q31, [sp, #656]\n"
          "ldr x0, [sp, #160]\n msr nzcv, x0\n ldp x29, x30, [sp, #144]\n ldp x16, x17, [sp, #128]\n"
          "ldp x14, x15, [sp, #112]\n ldp x12, x13, [sp, #96]\n ldp x10, x11, [sp, #80]\n ldp x8, x9, [sp, #64]\n"
          "ldp x6, x7, [sp, #48]\n ldp x4, x5, [sp, #32]\n ldp x2, x3, [sp, #16]\n ldp x0, x1, [sp]\n add sp, sp, #720\n ret\n"
          :: "i"(tls_make));
}

// --- Code written at run time: thunks.
struct code { uint32_t *at, *end; };
static void word(struct code *c, uint32_t w) {
  if (c->at >= c->end) { SAY("out of room for thunks"); _exit(97); }
  *c->at++ = w;
}
static struct code executable(size_t bytes) {
  uint32_t *p = mmap(0, bytes, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
  if (p == MAP_FAILED) { SAY("no memory for thunks"); _exit(97); }
  return (struct code){p, p + bytes / 4};
}
static uint32_t branch(const uint32_t *from, const uint32_t *to) { return 0x14000000u | ((uint32_t)(to - from) & 0x3ffffff); }
static void address(struct code *c, int reg, const void *p) {
  uint64_t v = (uint64_t)p;
  for (int i = 0; i < 4; i++) word(c, (i ? 0xf2800000u : 0xd2800000u) | (uint32_t)i << 21 | (uint32_t)((v >> 16 * i) & 0xffff) << 5 | (uint32_t)reg);
}
// x0 and on: `a`, `b`, `d`, then a jump to `to`.
static void *constant_call(struct code *c, const void *a, const void *b, const void *d, void *to) {
  void *start = c->at;
  address(c, 0, a); address(c, 1, b); address(c, 2, d); address(c, 16, to);
  word(c, 0xd61f0200u);
  return start;
}
static void thread_pointer(struct code *c, uint32_t *site) {
  uint32_t n = *site & 31, *start = c->at;
  word(c, 0xd53bd060u | n);                                  // mrs xN, TPIDRRO_EL0
  word(c, 0x927df000u | n << 5 | n);                         // and xN, xN, #~7
  word(c, 0xf9400000u | (uint32_t)tls_key << 10 | n << 5 | n); // ldr xN, [xN, #key * 8]
  word(c, 0xb4000040u | n);                                  // cbz xN, .+8
  word(c, branch(c->at, site + 1));
  word(c, 0xf81f0ffeu);                                      // str x30, [sp, #-16]!
  address(c, 30, (void *)tls_slow);
  word(c, 0xd63f03c0u);                                      // blr x30
  word(c, 0xf84107feu);                                      // ldr x30, [sp], #16
  word(c, branch(c->at, start));
  *site = branch(site, start);
}

// --- JNI. A library gets its own environment: x0 of every call is swapped for the real one. The entries with
// variable arguments (`...` and va_list) differ between the two ABIs and are named when called.
struct phdr { uint32_t type, flags; uint64_t offset, vaddr, paddr, filesz, memsz, align; };
struct library { char name[128]; uint8_t *base; size_t span; struct code code; object loader; const char *missing[512]; int missing_n, bound, needed, relocations, reads, init_n; void (**init)(int, char **, char **);
  // What link.c needs of it once it is mapped.
  char path[1024]; struct library *next, *needs[64]; const char *need[64]; uint64_t d[40], relr, relrsz, hash, mapped; struct phdr *ph; int ph_n, state; int64_t tls_slot; };
struct guest_env { void **table; env real; struct library *loading; }; // `loading` while this thread runs its JNI_OnLoad
static void *guest_table[235];
static pthread_key_t env_key;
static struct guest_env *guest(env real) {
  struct guest_env *g = pthread_getspecific(env_key);
  if (!g) { g = calloc(1, sizeof *g); g->table = guest_table; pthread_setspecific(env_key, g); }
  g->real = real;
  return g;
}
static object find_class(struct guest_env *g, const char *name) {
  // ART takes the loader of the caller, and the caller here is ours: ask the library's own loader.
  env e = g->real;
  if (!g->loading) return FIND_CLASS(e)(e, name); // the calling method's class loader, as on Android
  object loader = g->loading->loader, cls = JNI(e, 31, object, object)(e, loader);
  void *id = JNI(e, 33, void *, object, const char *, const char *)(e, cls, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;");
  char dotted[512];
  snprintf(dotted, sizeof dotted, "%s", name);
  for (char *p = dotted; *p; p++) if (*p == '/') *p = '.';
  int64_t arg = (int64_t)JNI(e, 167, object, const char *)(e, dotted);
  return JNI(e, 36, object, object, void *, const int64_t *)(e, loader, id, &arg);
}
// A registered native's entry: x16 is the library's function, x17 is guest().
__attribute__((naked, used)) static void enter(void) {
  __asm__("stp x29, x30, [sp, #-160]!\n mov x29, sp\n stp x1, x2, [sp, #16]\n stp x3, x4, [sp, #32]\n stp x5, x6, [sp, #48]\n"
          "stp x7, x16, [sp, #64]\n stp d0, d1, [sp, #80]\n stp d2, d3, [sp, #96]\n stp d4, d5, [sp, #112]\n stp d6, d7, [sp, #128]\n"
          "bl %c0\n ldp d6, d7, [sp, #128]\n ldp d4, d5, [sp, #112]\n ldp d2, d3, [sp, #96]\n ldp d0, d1, [sp, #80]\n"
          "ldp x7, x16, [sp, #64]\n ldp x5, x6, [sp, #48]\n ldp x3, x4, [sp, #32]\n ldp x1, x2, [sp, #16]\n"
          "ldp x29, x30, [sp], #160\n br x16\n" :: "i"(guest));
}
static void *stacked(struct code *, const char *signature, int critical, void *function); // jnivar.c
#define STACKED (4 * 600ull)
// Whether Apple's and Android's calls agree: they do until arguments go on the stack, which Apple packs.
static int in_registers(const char *sig, int fixed) {
  int ints = fixed, floats = 0;
  for (const char *p = strchr(sig, '(') + 1; *p != ')'; p++) {
    if (*p == 'F' || *p == 'D') { floats++; continue; }
    while (*p == '[') p++;
    if (*p == 'L') p = strchr(p, ';');
    ints++;
  }
  return ints <= 8 && floats <= 8;
}
static int32_t register_natives(struct guest_env *g, object cls, const method *m, int32_t n) {
  env e = g->real;
  method *own = calloc((size_t)n, sizeof *own);
  size_t room = 0;
  for (int i = 0; i < n; i++) room += in_registers(m[i].signature, 2) ? 36 : STACKED;
  room = (room + PAGE - 1) & ~(PAGE - 1);
  struct code own_code = executable(room), *c = &own_code;
  uint32_t *first = c->at;
  for (int i = 0; i < n; i++) {
    const char *sig = m[i].signature + (*m[i].signature == '!');
    void *id = JNI(e, 113, void *, object, const char *, const char *)(e, cls, m[i].name, sig);
    if (EXCEPTION_CHECK(e)(e)) { EXCEPTION_CLEAR(e)(e); id = JNI(e, 33, void *, object, const char *, const char *)(e, cls, m[i].name, sig); }
    if (!id) return -1;
    // ArtMethod: the class, then the access flags, where 0x200000 is @CriticalNative (no environment, no class).
    int critical = !((uintptr_t)id & 1) && (((uint32_t *)id)[1] & 0x00200000) && (((uint32_t *)id)[1] & 0x100);
    own[i] = m[i];
    if (!in_registers(sig, critical ? 0 : 2)) own[i].function = stacked(c, sig, critical, m[i].function);
    else if (!critical) {
      own[i].function = c->at;
      address(c, 16, m[i].function); address(c, 17, (void *)enter);
      word(c, 0xd61f0220u);
    }
  }
  mprotect(first, room, PROT_READ | PROT_EXEC);
  sys_icache_invalidate(first, room);
  int32_t r = REGISTER(e)(e, cls, own, n);
  free(own);
  return r;
}
static int32_t vm_get_env(void **vm, void **out, int32_t version) {
  void *real;
  int32_t r = ((int32_t(*)(void *, void **, int32_t))(*(void ***)vm[1])[6])(vm[1], &real, version);
  *out = r == 0 ? guest((env)real) : 0;
  return r;
}
static void *guest_vm_table[8], *guest_vm[2] = {guest_vm_table, 0};
static int32_t get_vm(struct guest_env *g, void **out) { *out = guest_vm; return 0; }

static void variable_call(struct code *, int slot); // jnivar.c
static void variable_table(struct code *);
static void jni_table(struct code *c) {
  for (int i = 0; i < 235; i++) {
    // 28-29 NewObject, 34-141 and 143 Call*Method in threes (`...`, V, A), but for the Get*ID and field entries.
    int calls = (i >= 34 && i <= 93) ? (i - 34) % 3 : (i >= 114 && i <= 143) ? (i - 114) % 3 : (i == 28 || i == 29) ? i - 28 : 2;
    if (calls != 2) {
      variable_call(c, i);
      continue;
    }
    guest_table[i] = c->at;
    word(c, 0xf9400400u);                           // ldr x0, [x0, #8]
    word(c, 0xf9400010u);                           // ldr x16, [x0]
    word(c, 0xf9400210u | (uint32_t)i << 10);       // ldr x16, [x16, #i * 8]
    word(c, 0xd61f0200u);                           // br x16
  }
  guest_table[6] = (void *)find_class;
  guest_table[215] = (void *)register_natives;
  guest_table[219] = (void *)get_vm;
  for (int i = 0; i < 8; i++) guest_vm_table[i] = constant_call(c, "a library", "JNI", "a JavaVM function", (void *)die);
  guest_vm_table[6] = (void *)vm_get_env;
  variable_table(c);
}

// --- ELF.
struct ehdr { uint8_t ident[16]; uint16_t type, machine; uint32_t version; uint64_t entry, phoff, shoff; uint32_t flags; uint16_t ehsize, phentsize, phnum, shentsize, shnum, shstrndx; };
struct sym { uint32_t name; uint8_t info, other; uint16_t shndx; uint64_t value, size; };
struct rela { uint64_t offset, info; int64_t addend; };
#define THUNKS (256 * 1024ull)
#define NO(...) do { snprintf(why, 256, __VA_ARGS__); return 0; } while (0)

static void *bionic(const char *name); // bionic.c
static uint64_t defined(struct library *root, const char *name, struct library **where, const struct sym **symbol); // link.c
static void *variable(struct library *l, const char *name, int64_t addend); // elftls.c
static uint32_t *variable_address;
static struct library *root; // of the group being loaded
static void *import(struct library *l, const char *name, int weak) {
  void *known = bionic(name);
  if (known) { l->bound++; return known; }
  if (weak) return 0;
  if (l->missing_n < 512) l->missing[l->missing_n++] = name;
  return constant_call(&l->code, l->name, "the C function", name, (void *)die);
}

enum { STRTAB = 5, SYMTAB = 6, RELA = 7, RELASZ = 8, STRSZ = 10, PLTRELSZ = 2, JMPREL = 23, INIT = 25, INITSZ = 27 };
static struct library *load_elf(const char *path, char *why) {
  int fd = open(path, O_RDONLY);
  struct stat st;
  if (fd < 0 || fstat(fd, &st)) NO("can't open it");
  uint64_t size = (uint64_t)st.st_size;
  uint8_t *file = mmap(0, size, PROT_READ, MAP_PRIVATE, fd, 0);
  close(fd);
  const struct ehdr *h = (void *)file;
  if (file == MAP_FAILED || size < sizeof *h || memcmp(h->ident, "\177ELF\2\1", 6) || h->type != 3 || h->machine != 183) NO("not an arm64 library");
  if (h->phentsize != sizeof(struct phdr) || h->phoff > size || h->phnum * sizeof(struct phdr) > size - h->phoff) NO("bad program headers");
  const struct phdr *ph = (void *)(file + h->phoff), *dynamic = 0;
  uint64_t span = 0;
  for (int i = 0; i < h->phnum; i++) {
    if (ph[i].type == 2) dynamic = &ph[i];
    if (ph[i].type != 1) continue;
    if (ph[i].align % PAGE) NO("its segments are aligned to %llu bytes, and this Mac's pages are 16384", ph[i].align);
    if (ph[i].filesz > ph[i].memsz || ph[i].offset > size || ph[i].filesz > size - ph[i].offset || ph[i].vaddr > 1ull << 32 || ph[i].memsz > 1ull << 32) NO("a segment is out of bounds");
    if (ph[i].vaddr + ph[i].memsz > span) span = ph[i].vaddr + ph[i].memsz;
  }
  if (!dynamic || dynamic->vaddr + dynamic->memsz > span) NO("no dynamic section");
  span = (span + PAGE - 1) & ~(PAGE - 1);
  struct library *l = calloc(1, sizeof *l);
  snprintf(l->path, sizeof l->path, "%s", path);
  l->ph = calloc(h->phnum, sizeof *ph);
  memcpy(l->ph, ph, h->phnum * sizeof *ph);
  l->ph_n = h->phnum;
  l->mapped = span;
  snprintf(l->name, sizeof l->name, "%s", strrchr(path, '/') ? strrchr(path, '/') + 1 : path);
  l->span = span + THUNKS;
  l->base = mmap(0, l->span, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
  if (l->base == MAP_FAILED) NO("no memory");
  for (int i = 0; i < h->phnum; i++) if (ph[i].type == 1) memcpy(l->base + ph[i].vaddr, file + ph[i].offset, ph[i].filesz);
  l->code = (struct code){(void *)(l->base + span), (void *)(l->base + l->span)};

  uint64_t d[40] = {0}, relr = 0, relrsz = 0;
  for (const int64_t *t = (void *)(l->base + dynamic->vaddr); (uint8_t *)(t + 2) <= l->base + dynamic->vaddr + dynamic->memsz && t[0]; t += 2) {
    if (t[0] == 1 && l->needed == 64) NO("it needs more than 64 libraries");
    if (t[0] == 1) l->need[l->needed++] = (char *)t[1];
    if (t[0] > 0 && t[0] < 40) d[t[0]] = (uint64_t)t[1];
    if (t[0] == 36 || t[0] == 0x6fffe000) relr = (uint64_t)t[1];
    if (t[0] == 0x6ffffef5) l->hash = (uint64_t)t[1];
    if (t[0] == 35 || t[0] == 0x6fffe001) relrsz = (uint64_t)t[1];
    if (t[0] == 0x6000000f || t[0] == 0x60000011) NO("its relocations are in Android's packed form");
  }
#define IN(at, n) ((at) <= span && (n) <= span - (at))
  if (!IN(d[STRTAB], d[STRSZ]) || !d[STRSZ] || !IN(d[SYMTAB], 0) || !IN(d[RELA], d[RELASZ]) || !IN(d[JMPREL], d[PLTRELSZ]) || !IN(d[INIT], d[INITSZ]) || !IN(relr, relrsz)) NO("a table is out of bounds");
  const char *names = (char *)l->base + d[STRTAB];
  if (names[d[STRSZ] - 1]) NO("its names don't end");
  for (int i = 0; i < l->needed; i++) {
    if ((uint64_t)l->need[i] >= d[STRSZ]) NO("a name is out of bounds");
    l->need[i] = names + (uint64_t)l->need[i];
  }
  memcpy(l->d, d, sizeof d);
  l->relr = relr;
  l->relrsz = relrsz;
  l->init = (void (**)(int, char **, char **))(l->base + d[INIT]);
  l->init_n = (int)(d[INITSZ] / 8);
  munmap(file, size);
  return l;
}

// Once every library of the group is mapped: addresses, imports, the thread pointer, protections.
static int relocate_elf(struct library *l, char *why) {
  const uint64_t *d = l->d, span = l->mapped, relr = l->relr, relrsz = l->relrsz;
  const char *names = (char *)l->base + d[STRTAB];
  const struct phdr *ph = l->ph;
  const struct sym *syms = (void *)(l->base + d[SYMTAB]);
  uint64_t where = 0;
  for (uint64_t i = 0; i < relrsz / 8; i++) {
    uint64_t v = ((uint64_t *)(l->base + relr))[i];
    if (!(v & 1)) {
      if (!IN(v, 8)) NO("a relocation is out of bounds");
      *(uint64_t *)(l->base + v) += (uint64_t)l->base;
      where = v + 8;
    } else {
      for (int b = 1; b < 64; b++) if (v >> b & 1) {
        if (!IN(where + 8 * (uint64_t)(b - 1), 8)) NO("a relocation is out of bounds");
        *(uint64_t *)(l->base + where + 8 * (b - 1)) += (uint64_t)l->base;
      }
      where += 63 * 8;
    }
  }
  for (int plt = 0; plt < 2; plt++) {
    const struct rela *r = (void *)(l->base + d[plt ? JMPREL : RELA]), *end = r + d[plt ? PLTRELSZ : RELASZ] / sizeof *r;
    for (; r < end; r++) {
      uint32_t type = (uint32_t)r->info, n = (uint32_t)(r->info >> 32);
      if (!IN(r->offset, 8)) NO("a relocation is out of bounds");
      uint64_t value = (uint64_t)l->base;
      if (type != 1027) {
        if (type != 1025 && type != 1026 && type != 257 && type != 1031) NO("relocation type %u", type);
        if (!IN(d[SYMTAB] + n * sizeof *syms, sizeof *syms) || syms[n].name >= d[STRSZ]) NO("a symbol is out of bounds");
        const struct sym *y = &syms[n];
        if (type == 1031) {
          if (!IN(r->offset, 16)) NO("a relocation is out of bounds");
          void *v = variable(l, n ? names + y->name : 0, r->addend + (int64_t)(n ? y->value : 0));
          if (!v) NO("a thread-local variable isn't there: %s", n ? names + y->name : "its own");
          ((void **)(l->base + r->offset))[0] = (void *)variable_address;
          ((void **)(l->base + r->offset))[1] = v;
          l->relocations++;
          continue;
        }
        // By name even where this library has it: the first library of the group that does is everyone's.
        value = y->info >> 4 ? defined(root, names + y->name, 0, 0) : 0;
        if (!value) value = y->shndx ? (uint64_t)l->base + y->value : (uint64_t)import(l, names + y->name, y->info >> 4 == 2);
      }
      *(uint64_t *)(l->base + r->offset) = value + (uint64_t)r->addend;
      l->relocations++;
    }
  }
  // Every executable word that reads Android's thread pointer. Data among the code could look like one: a real
  // loader would have to tell them apart.
  for (int i = 0; i < l->ph_n; i++) {
    if (ph[i].type != 1 || !(ph[i].flags & 1)) continue;
    uint32_t *w = (uint32_t *)(l->base + ph[i].vaddr), *end = w + ph[i].filesz / 4;
    for (; w < end; w++) if ((*w & ~31u) == 0xd53bd040u) { thread_pointer(&l->code, w); l->reads++; }
  }
  for (int i = 0; i < l->ph_n; i++) {
    if (ph[i].type != 1) continue;
    int prot = (ph[i].flags & 4 ? PROT_READ : 0) | (ph[i].flags & 2 ? PROT_WRITE : 0) | (ph[i].flags & 1 ? PROT_EXEC : 0);
    uint64_t from = ph[i].vaddr & ~(PAGE - 1), to = (ph[i].vaddr + ph[i].memsz + PAGE - 1) & ~(PAGE - 1);
    if (mprotect(l->base + from, to - from, prot)) NO("mprotect failed");
  }
  if (mprotect(l->base + span, THUNKS, PROT_READ | PROT_EXEC)) NO("mprotect failed for the thunks");
  sys_icache_invalidate(l->base, l->span);
  SAY("%s: %d libraries needed, %d relocations, %d imports answered, %d missing, %d reads of the thread pointer moved, %ld bytes of thunks",
      l->name, l->needed, l->relocations, l->bound, l->missing_n, l->reads, (long)((uint8_t *)l->code.at - (l->base + span)));
  for (int i = 0; i < l->missing_n; i++) SAY("%s: missing %s", l->name, l->missing[i]);
  return 1;
}

// Runtime.nativeLoad, which System.loadLibrary ends in: ours for an ELF file, the runtime's own for the rest.
static struct library *load_group(const char *path, char *why); // link.c
static void bind_exports(struct guest_env *, struct library *); // jnivar.c
static object (*runtime_load)(env, object, object, object, object);
static object native_load(env e, object c, object file, object loader, object caller) {
  const char *path = GET_CHARS(e)(e, file, 0);
  char magic[4] = {0}, why[256] = "";
  int fd = open(path, O_RDONLY);
  if (fd >= 0) { (void)!read(fd, magic, 4); close(fd); }
  if (memcmp(magic, "\177ELF", 4)) { RELEASE_CHARS(e)(e, file, path); return runtime_load(e, c, file, loader, caller); }
  struct library *l = load_group(path, why);
  if (l && l->loader) {
    if (!JNI(e, 24, uint8_t, object, object)(e, l->loader, loader)) snprintf(why, sizeof why, "already loaded by another class loader");
  } else if (l) {
    l->loader = JNI(e, 21, object, object)(e, loader);
    struct guest_env *g = guest(e);
    struct library *outer = g->loading;
    g->loading = l;
    bind_exports(g, l);
    int32_t (*on_load)(void *, void *) = (void *)defined(l, "JNI_OnLoad", 0, 0);
    int32_t version = on_load ? on_load(guest_vm, 0) : 0;
    g->loading = outer;
    if (EXCEPTION_CHECK(e)(e)) snprintf(why, sizeof why, "JNI_OnLoad threw");
    else if (on_load && version < 0x10001) snprintf(why, sizeof why, "JNI_OnLoad answered %d", version);
    else SAY("%s: loaded, JNI version 0x%x", l->name, (unsigned)version);
  }
  if (*why) SAY("%s: not loaded: %s", path, why);
  RELEASE_CHARS(e)(e, file, path);
  return *why ? JNI(e, 167, object, const char *)(e, why) : 0;
}

static void bionic_start(void);
static void variable_code(struct code *); // elftls.c
static object natives; // the Kotlin side, simee.host.Natives
EXPORT uint8_t Java_simee_host_Natives_loader(env e, object c, object runtime, int64_t original) {
  bionic_start();
  natives = JNI(e, 21, object, object)(e, c);
  runtime_load = (object(*)(env, object, object, object, object))original;
  pthread_key_create(&tls_key, tls_free);
  pthread_key_create(&env_key, free);
  arc4random_buf(&guard, sizeof guard);
  ((int32_t(*)(env, void **))(*e)[219])(e, &guest_vm[1]);
  struct code k = executable(64 * 1024);
  variable_code(&k);
  jni_table(&k);
  mprotect(k.end - 16384, 64 * 1024, PROT_READ | PROT_EXEC);
  sys_icache_invalidate(k.end - 16384, 64 * 1024);
  method m = {"nativeLoad", "(Ljava/lang/String;Ljava/lang/ClassLoader;Ljava/lang/Class;)Ljava/lang/String;", (void *)native_load};
  return answer(e, runtime, &m, 1);
}
#endif
