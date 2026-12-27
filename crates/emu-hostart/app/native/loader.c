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
#define NEEDS 64
struct phdr { uint32_t type, flags; uint64_t offset, vaddr, paddr, filesz, memsz, align; };
struct library {
  char name[128], *path, *strings;
  uint8_t *base;
  size_t span, stubs_size;
  struct code code, stubs;
  uint32_t *stubs_at;
  object loader;
  void *vm[3]; // its JavaVM: a table, the real one, this library
  const char **missing;
  int missing_n, bound, needed, relocations, reads, init_n, failed;
  int32_t (*on_load)(void *, void *);
  void (**init)(int, char **, char **);
  struct library *next;
  // Between the two halves of a load, fill() and relocate(), and for link.c.
  uint64_t d[40], mapped;
  struct phdr *ph;
  struct sym *syms;
  uint32_t *sites, *index, count, absent;
  size_t sites_n;
  int phn, linked, constructed, started; // `started` is link.c's enum
  pthread_t starter;
  const char *need[NEEDS];
  struct library *needs[NEEDS];
  int64_t tls_slot;
};
// One for each thread and library: a library may keep its own, and FindClass needs to know which library asks.
struct guest_env { void **table; env real; struct library *library; struct guest_env *next; int starting; }; // in its JNI_OnLoad
static void *guest_table[235];
static struct library *libraries;
static pthread_mutex_t loading;
static pthread_key_t env_key;
static struct guest_env *guest(env real, struct library *l) {
  struct guest_env *first = pthread_getspecific(env_key), *g = first;
  while (g && g->library != l) g = g->next;
  if (!g) {
    g = calloc(1, sizeof *g);
    *g = (struct guest_env){guest_table, real, l, first};
    pthread_setspecific(env_key, g);
  }
  g->real = real;
  return g;
}
static void guests_free(void *p) { for (struct guest_env *g = p, *next; g; g = next) { next = g->next; free(g); } }
static object find_class(struct guest_env *g, const char *name) {
  // In JNI_OnLoad ART takes the loader the library is loaded for, which only its own nativeLoad tells it: ask that
  // one. Class.forName, for ClassLoader.loadClass knows no arrays.
  env e = g->real;
  // Below a native method, ART's own FindClass has the caller: that method's class, whose loader it takes. On a thread
  // of the library's own there is none, and it takes the system's, as on Android.
  if (!g->starting) return FIND_CLASS(e)(e, name);
  char *dotted = strdup(name);
  for (char *p = dotted; *p; p++) if (*p == '/') *p = '.';
  object s = JNI(e, 167, object, const char *)(e, dotted), found = 0;
  free(dotted);
  if (!s) return 0;
  object c = FIND_CLASS(e)(e, "java/lang/Class");
  void *id = JNI(e, 113, void *, object, const char *, const char *)(e, c, "forName", "(Ljava/lang/String;ZLjava/lang/ClassLoader;)Ljava/lang/Class;");
  int64_t args[3] = {(int64_t)s, 0, (int64_t)g->library->loader};
  if (id) found = JNI(e, 116, object, object, void *, const int64_t *)(e, c, id, args);
  if (EXCEPTION_CHECK(e)(e)) {
    EXCEPTION_CLEAR(e)(e);
    found = 0;
    THROW_NEW(e)(e, FIND_CLASS(e)(e, "java/lang/NoClassDefFoundError"), name);
  } else {
    JNI(e, 23, void, object)(e, s);
    JNI(e, 23, void, object)(e, c);
  }
  return found;
}
// A registered native's entry: x16 is the library's function, x17 the library.
__attribute__((naked, used)) static void enter(void) {
  __asm__("stp x29, x30, [sp, #-160]!\n mov x29, sp\n stp x1, x2, [sp, #16]\n stp x3, x4, [sp, #32]\n stp x5, x6, [sp, #48]\n"
          "stp x7, x16, [sp, #64]\n stp d0, d1, [sp, #80]\n stp d2, d3, [sp, #96]\n stp d4, d5, [sp, #112]\n stp d6, d7, [sp, #128]\n"
          "mov x1, x17\n bl %c0\n ldp d6, d7, [sp, #128]\n ldp d4, d5, [sp, #112]\n ldp d2, d3, [sp, #96]\n ldp d0, d1, [sp, #80]\n"
          "ldp x7, x16, [sp, #64]\n ldp x5, x6, [sp, #48]\n ldp x3, x4, [sp, #32]\n ldp x1, x2, [sp, #16]\n"
          "ldp x29, x30, [sp], #160\n br x16\n" :: "i"(guest));
}
// Whether Apple's and Android's calls agree: they do until arguments go on the stack, which Apple packs.
static int in_registers(const char *sig, int fixed) {
  int ints = fixed, floats = 0;
  const char *p = strchr(sig, '(');
  if (!p || !strchr(p, ')')) return 0;
  for (p++; *p != ')'; p++) {
    if (*p == 'F' || *p == 'D') { floats++; continue; }
    while (*p == '[') p++;
    if (*p == 'L') p = strchr(p, ';');
    ints++;
  }
  return ints <= 8 && floats <= 8;
}
static void *stacked(struct code *, struct library *, const char *signature, int critical, void *function); // jnivar.c
#define STACKED 2400
static int32_t register_natives(struct guest_env *g, object cls, const method *m, int32_t n) {
  env e = g->real;
  if (n <= 0) return 0;
  struct library *l = g->library;
  method *own = calloc((size_t)n, sizeof *own);
  size_t room = 0;
  for (int i = 0; i < n; i++) room += in_registers(m[i].signature, 2) ? 52 : STACKED;
  room = (room + PAGE - 1) & ~(PAGE - 1);
  struct code own_code = executable(room), *c = &own_code;
  uint32_t *first = c->at;
  for (int i = 0; i < n; i++) {
    const char *sig = m[i].signature + (*m[i].signature == '!');
    void *id = JNI(e, 113, void *, object, const char *, const char *)(e, cls, m[i].name, sig);
    if (EXCEPTION_CHECK(e)(e)) { EXCEPTION_CLEAR(e)(e); id = JNI(e, 33, void *, object, const char *, const char *)(e, cls, m[i].name, sig); }
    if (!id) { free(own); munmap(first, room); return -1; }
    // ArtMethod: the class, then the access flags, where 0x100000 on a native is @CriticalNative (no environment, no class).
    int critical = !((uintptr_t)id & 1) && (((uint32_t *)id)[1] & 0x00100000) && (((uint32_t *)id)[1] & 0x100);
    own[i] = m[i];
    if (!in_registers(sig, critical ? 0 : 2)) own[i].function = stacked(c, l, sig, critical, m[i].function);
    else if (!critical) {
      own[i].function = c->at;
      address(c, 16, m[i].function); address(c, 17, l); address(c, 15, (void *)enter);
      word(c, 0xd61f01e0u);
    }
    SAY("%s registers %s%s%s", l->name, m[i].name, sig, critical ? " (critical)" : "");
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
  *out = r == 0 ? guest((env)real, vm[2]) : 0;
  return r;
}
static void *guest_vm_table[8], *real_vm;
static int32_t get_vm(struct guest_env *g, void **out) { *out = g->library->vm; return 0; }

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
struct shdr { uint32_t name, type; uint64_t flags, addr, offset, size; uint32_t link, info; uint64_t align, entsize; };
struct range { uint64_t at, size; };
#define PHS 64
#define RANGES 256
#define LARGEST (1ull << 30)
#define NO(...) do { snprintf(why, 256, __VA_ARGS__); return 0; } while (0)
#define DOWN(x) ((x) & ~(PAGE - 1))
#define UP(x) DOWN((x) + PAGE - 1)

static void *bionic(const char *name); // bionic_names.c
static uint64_t defined(const char *name, struct library **where, const struct sym **symbol); // link.c
static void *variable(struct library *l, const struct sym *y, const char *name, int64_t addend); // elftls.c
static uint32_t *variable_address;
static void *import(struct library *l, const char *name) {
  void *known = bionic(name);
  if (known) l->bound++;
  return known;
}

// Where the file's segment that runs holds this address, or -1.
static int runs(const struct phdr *ph, int n, uint64_t at, uint64_t size) {
  for (int i = 0; i < n; i++)
    if (ph[i].type == 1 && ph[i].flags & 1 && at >= ph[i].vaddr && at - ph[i].vaddr <= ph[i].filesz && size <= ph[i].filesz - (at - ph[i].vaddr)) return i;
  return -1;
}
// The code: the sections that say so, as constants may lie beside them in the same segment, and one of those can look
// like an instruction. Without section headers, all of each segment that runs.
static int code_ranges(const uint8_t *file, uint64_t size, const struct phdr *ph, int phn, struct range *out) {
  const struct ehdr *h = (void *)file;
  int n = 0;
  if (h->shentsize == sizeof(struct shdr) && h->shoff && !(h->shoff % 8) && h->shoff <= size && h->shnum * sizeof(struct shdr) <= size - h->shoff) {
    const struct shdr *s = (void *)(file + h->shoff);
    for (int i = 0; i < h->shnum && n < RANGES; i++)
      if (s[i].type == 1 && s[i].flags & 4 && !(s[i].addr % 4) && runs(ph, phn, s[i].addr, s[i].size) >= 0) out[n++] = (struct range){s[i].addr, s[i].size};
  }
  if (!n) for (int i = 0; i < phn; i++) if (ph[i].type == 1 && ph[i].flags & 1) out[n++] = (struct range){ph[i].vaddr, ph[i].filesz};
  return n;
}
// What can't stay as it is: 1 a read of the thread pointer, 2 a write of it, 3 a Linux system call, which macOS would
// take for one of its own.
static int foreign(uint32_t w) {
  if ((w & ~31u) == 0xd53bd040u) return (w & 31) != 31;
  if ((w & ~31u) == 0xd51bd040u) return 2;
  return (w & 0xffe0001fu) == 0xd4000001u ? 3 : 0;
}
static uint32_t symbols(const uint8_t *base, uint64_t span, uint64_t hash, uint64_t gnu) {
#define IN(at, n) ((at) <= span && (n) <= span - (at))
  if (hash && !(hash % 4) && IN(hash, 8)) return ((const uint32_t *)(base + hash))[1];
  if (!gnu || gnu % 4 || !IN(gnu, 16)) return 0;
  const uint32_t *h = (void *)(base + gnu);
  uint64_t buckets = gnu + 16 + 8ull * h[2], chain = buckets + 4ull * h[0], last = 0;
  if (!IN(buckets, 4ull * h[0])) return 0;
  for (uint32_t i = 0; i < h[0]; i++) if (((uint32_t *)(base + buckets))[i] > last) last = ((uint32_t *)(base + buckets))[i];
  if (last < h[1]) return h[1];
  for (;; last++) {
    uint64_t at = chain + 4 * (last - h[1]);
    if (!IN(at, 4)) return 0;
    if (*(uint32_t *)(base + at) & 1) return (uint32_t)last + 1;
  }
}

// Where a relocation may write: eight bytes of a segment that is written. The code was looked through for foreign
// instructions in the file, so nothing may change it afterwards.
static int relocatable(const struct phdr *ph, int phn, uint64_t at) {
  if (at % 8) return 0;
  for (int i = 0; i < phn; i++)
    if (ph[i].type == 1 && ph[i].flags & 2 && at >= ph[i].vaddr && ph[i].memsz >= 8 && at - ph[i].vaddr <= ph[i].memsz - 8) return 1;
  return 0;
}

enum { PLTRELSZ = 2, HASH = 4, STRTAB = 5, SYMTAB = 6, RELA = 7, RELASZ = 8, STRSZ = 10, INIT_ONE = 12, REL = 17, JMPREL = 23, INIT = 25, INITSZ = 27, RELRSZ = 35, RELR = 36 };
static int fill(struct library *l, const uint8_t *file, uint64_t size, char *why) {
  const struct ehdr *h = (void *)file;
  if (size < sizeof *h || memcmp(h->ident, "\177ELF\2\1", 6) || h->type != 3 || h->machine != 183) NO("not an arm64 library");
  if (h->phentsize != sizeof(struct phdr) || h->phnum > PHS || h->phoff % 8 || h->phoff > size || h->phnum * sizeof(struct phdr) > size - h->phoff) NO("bad program headers");
  const struct phdr *ph = (void *)(file + h->phoff), *dynamic = 0;
  int phn = h->phnum;
  uint64_t span = 0;
  for (int i = 0; i < phn; i++) {
    if (ph[i].type == 2) dynamic = &ph[i];
    if (ph[i].type != 1) continue;
    if (ph[i].align % PAGE) NO("its segments are aligned to %llu bytes, and this Mac's pages are 16384", ph[i].align);
    if (ph[i].filesz > ph[i].memsz || ph[i].offset > size || ph[i].filesz > size - ph[i].offset) NO("a segment is out of bounds");
    if (ph[i].vaddr > LARGEST || ph[i].memsz > LARGEST - ph[i].vaddr) NO("it is larger than 1 GB");
    if ((ph[i].flags & 3) == 3) NO("a segment can be both written and run");
    if (ph[i].flags & 1 && (ph[i].vaddr % 4 || ph[i].offset % 4)) NO("its code is misaligned");
    // One page has one protection.
    for (int j = 0; j < i; j++)
      if (ph[j].type == 1 && DOWN(ph[i].vaddr) < UP(ph[j].vaddr + ph[j].memsz) && DOWN(ph[j].vaddr) < UP(ph[i].vaddr + ph[i].memsz)) NO("two segments share one of this Mac's pages");
    if (ph[i].vaddr + ph[i].memsz > span) span = ph[i].vaddr + ph[i].memsz;
  }
  span = UP(span);
  if (!dynamic || dynamic->vaddr % 8 || !IN(dynamic->vaddr, dynamic->memsz)) NO("no dynamic section");

  // The instructions to replace, found first: their thunks lie behind the library, in a branch's reach.
  struct range code[RANGES];
  int ranges = code_ranges(file, size, ph, phn, code);
  size_t sites = 0, room = 0;
  for (int pass = 0; pass < 2; pass++) {
    if (pass) { if (!sites) break; l->sites = malloc(sites * 4); sites = 0; }
    for (int i = 0; i < ranges; i++) {
      const struct phdr *p = &ph[runs(ph, phn, code[i].at, code[i].size)];
      const uint32_t *w = (void *)(file + p->offset + (code[i].at - p->vaddr));
      for (uint64_t k = 0; k < code[i].size / 4; k++) if (foreign(w[k])) {
        if (pass) l->sites[sites] = (uint32_t)(code[i].at + 4 * k);
        sites++;
      }
    }
  }
  room = UP(sites * 68);
  if (sites && span + room > 127ull << 20) NO("its code is too far from what replaces %zu instructions", sites);
  l->span = span + room;
  if (!l->span) NO("nothing to load");
  l->base = mmap(0, l->span, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
  if (l->base == MAP_FAILED) { l->base = 0; NO("no memory"); }
  for (int i = 0; i < phn; i++) if (ph[i].type == 1) memcpy(l->base + ph[i].vaddr, file + ph[i].offset, ph[i].filesz);
  l->mapped = span;
  l->sites_n = sites;
  l->phn = phn;
  l->ph = malloc((size_t)phn * sizeof *ph + 1);
  memcpy(l->ph, ph, (size_t)phn * sizeof *ph);
  l->code = (struct code){(void *)(l->base + span), (void *)(l->base + l->span)};

  uint64_t *d = l->d, gnu = 0;
  const int64_t *t = (void *)(l->base + dynamic->vaddr);
  for (uint64_t i = 0; i < dynamic->memsz / 16 && t[0]; i++, t += 2) {
    uint64_t v = (uint64_t)t[1];
    if (t[0] == 1 && l->needed == NEEDS) NO("it needs more than %d libraries", NEEDS);
    if (t[0] == 1) l->need[l->needed++] = (char *)v;
    if (t[0] > 0 && t[0] < 40) d[t[0]] = v;
    if (t[0] == 0x6fffe000) d[36] = v; // Android's own names for DT_RELR and DT_RELRSZ
    if (t[0] == 0x6fffe001) d[35] = v;
    if (t[0] == 0x6ffffef5) gnu = v;
    if (t[0] == 0x6000000f || t[0] == 0x60000011) NO("its relocations are in Android's packed form");
  }
  if (d[INIT_ONE]) NO("it has a DT_INIT function");
  if (d[REL]) NO("its relocations have no addends (DT_REL)");
#define TABLE(at, n, align) (IN(d[at], (n)) && (n) <= size && !(d[at] % (align)))
  if (!TABLE(STRTAB, d[STRSZ], 1) || !d[STRSZ] || !TABLE(RELA, d[RELASZ], 8) || !TABLE(JMPREL, d[PLTRELSZ], 8) || !TABLE(INIT, d[INITSZ], 8) || !TABLE(RELR, d[RELRSZ], 8)) NO("a table is out of bounds");
  uint32_t count = symbols(l->base, span, d[HASH], gnu);
  if (!count || !TABLE(SYMTAB, count * sizeof(struct sym), 8)) NO("its symbols can't be counted");
  // Copied before any relocation could write over their end, and what `missing` points at.
  const char *names = l->strings = malloc(d[STRSZ]);
  memcpy(l->strings, l->base + d[STRTAB], d[STRSZ]);
  if (names[d[STRSZ] - 1]) NO("its names don't end");
  for (int i = 0; i < l->needed; i++) {
    if ((uint64_t)l->need[i] >= d[STRSZ]) NO("a needed library's name is out of bounds");
    l->need[i] = names + (uint64_t)l->need[i];
  }
  struct sym *syms = l->syms = malloc(count * sizeof *syms);
  memcpy(syms, l->base + d[SYMTAB], count * sizeof *syms);
  l->count = count;
  uint32_t absent = 0;
  for (uint32_t i = 1; i < count; i++) absent += !syms[i].shndx;
  if (absent) {
    l->stubs_size = UP(absent * 68ull);
    l->stubs = executable(l->stubs_size);
    l->stubs_at = l->stubs.at;
    l->missing = calloc(absent, sizeof *l->missing);
  }
  l->absent = absent;
  return 1;
}

// The second half, once every library of the group is mapped and its names can be looked up.
static int relocate(struct library *l, char *why) {
  const uint64_t *d = l->d, span = l->mapped, room = l->span - span;
  const uint32_t count = l->count, absent = l->absent;
  const char *names = l->strings;
  const struct sym *syms = l->syms;
  const struct phdr *ph = l->ph;
  const int phn = l->phn;
  uint64_t where = 0;
  if (d[RELRSZ] >= 8 && *(uint64_t *)(l->base + d[RELR]) & 1) NO("its RELR relocations begin with a bitmap");
  for (uint64_t i = 0; i < d[RELRSZ] / 8; i++) {
    uint64_t v = ((uint64_t *)(l->base + d[RELR]))[i];
    if (!(v & 1)) {
      if (!relocatable(ph, phn, v)) NO("a relocation is not in the library's data");
      *(uint64_t *)(l->base + v) += (uint64_t)l->base;
      where = v + 8;
    } else {
      for (int b = 1; b < 64; b++) if (v >> b & 1) {
        if (!relocatable(ph, phn, where + 8 * (uint64_t)(b - 1))) NO("a relocation is not in the library's data");
        *(uint64_t *)(l->base + where + 8 * (uint64_t)(b - 1)) += (uint64_t)l->base;
      }
      where += 63 * 8;
    }
  }
  void **found = calloc(count, sizeof *found);
#define STOP(...) do { free(found); NO(__VA_ARGS__); } while (0)
  for (int plt = 0; plt < 2; plt++) {
    const struct rela *r = (void *)(l->base + d[plt ? JMPREL : RELA]), *end = r + d[plt ? PLTRELSZ : RELASZ] / sizeof *r;
    for (; r < end; r++) {
      uint32_t type = (uint32_t)r->info, n = (uint32_t)(r->info >> 32);
      if (!relocatable(ph, phn, r->offset)) STOP("a relocation is not in the library's data");
      uint64_t to = r->offset, value = (uint64_t)l->base + (uint64_t)r->addend;
      if (type != 1027) {
        if (type != 1025 && type != 1026 && type != 257 && type != 1031) STOP("relocation type %u", type);
        if (n >= count || syms[n].name >= d[STRSZ]) STOP("a symbol is out of bounds");
        const struct sym y = syms[n];
        const char *name = names + y.name;
        int kind = y.info & 15;
        if (type == 1031) {
          if (!relocatable(ph, phn, to + 8)) STOP("a relocation is not in the library's data");
          void *v = variable(l, n ? &y : 0, name, r->addend);
          if (!v) STOP("the thread-local variable %.100s isn't there", name);
          ((void **)(l->base + to))[0] = variable_address;
          ((void **)(l->base + to))[1] = v;
          l->relocations++;
          continue;
        }
        // By name even where this library has it: the first library of the group that does is everyone's.
        uint64_t shared = 0;
        const struct sym *of = 0;
        if (y.info >> 4 && y.shndx != 0xfff1 && kind != 6 && (shared = defined(name, 0, &of)) && ((of->info & 15) == 6 || (of->info & 15) == 10)) STOP("symbol %.100s: its kind (%d)", name, of->info & 15);
        if (shared) value = shared;
        else if (y.shndx == 0xfff1) value = y.value;
        else if (y.shndx) {
          if (y.value > span || kind == 6 || kind == 10) STOP("symbol %.100s: its value or kind (%d)", name, kind);
          value = (uint64_t)l->base + y.value;
        } else {
          if (!found[n] && !(found[n] = import(l, name)) && y.info >> 4 != 2) {
            // Nothing can stop a read of data that isn't there, as it stops a call.
            // A symbol without a type is a function only where it is called through the linkage table.
            if (kind == 1 || kind == 6 || (!kind && type != 1026)) STOP("it needs the C library's data %.100s, which the host doesn't have", name);
            if ((uint32_t)l->missing_n >= absent) STOP("its symbols changed while it was relocated");
            l->missing[l->missing_n++] = name;
            found[n] = constant_call(&l->stubs, l->name, "the C function", name, (void *)die);
          }
          value = (uint64_t)found[n];
        }
        value += (uint64_t)r->addend;
      }
      *(uint64_t *)(l->base + to) = value;
      l->relocations++;
    }
  }
  free(found);

  for (size_t i = 0; i < l->sites_n; i++) {
    uint32_t *w = (uint32_t *)(l->base + l->sites[i]), *start = l->code.at;
    int kind = foreign(*w);
    if (kind == 1) { thread_pointer(&l->code, w); l->reads++; }
    if (kind < 2) continue;
    constant_call(&l->code, l->name, "the instruction", kind == 2 ? "msr TPIDR_EL0 (a write of the thread pointer)" : "svc (a Linux system call)", (void *)die);
    *w = branch(w, start);
  }
  // A copy: the table may lie where the library itself may not read.
  l->init_n = (int)(d[INITSZ] / 8);
  l->init = malloc(d[INITSZ] + 1);
  memcpy(l->init, l->base + d[INIT], (size_t)l->init_n * 8);
  for (int i = 0; i < l->init_n; i++) {
    uint64_t f = (uint64_t)l->init[i];
    if (f && f + 1 && (f % 4 || runs(ph, phn, f - (uint64_t)l->base, 4) < 0)) NO("an initializer is not in its code");
  }
  for (uint32_t i = 1; i < count; i++) {
    if (!syms[i].shndx || syms[i].name >= d[STRSZ] || strcmp(names + syms[i].name, "JNI_OnLoad")) continue;
    if (syms[i].value % 4 || runs(ph, phn, syms[i].value, 4) < 0) NO("JNI_OnLoad is not in its code");
    l->on_load = (int32_t(*)(void *, void *))(l->base + syms[i].value);
  }

  if (mprotect(l->base, span, PROT_NONE)) NO("mprotect failed");
  for (int i = 0; i < phn; i++) {
    if (ph[i].type != 1 || !ph[i].memsz) continue;
    int prot = (ph[i].flags & 4 ? PROT_READ : 0) | (ph[i].flags & 2 ? PROT_WRITE : 0) | (ph[i].flags & 1 ? PROT_EXEC : 0);
    uint64_t from = DOWN(ph[i].vaddr), to = UP(ph[i].vaddr + ph[i].memsz);
    if (mprotect(l->base + from, to - from, prot)) NO("mprotect failed");
    if (prot & PROT_EXEC) sys_icache_invalidate(l->base + from, to - from);
  }
  // Read-only from here on: the tables of functions the relocations filled.
  for (int i = 0; i < phn; i++) {
    if (ph[i].type != 0x6474e552 || !IN(ph[i].vaddr, ph[i].memsz) || !ph[i].memsz) continue;
    uint64_t from = DOWN(ph[i].vaddr), to = UP(ph[i].vaddr + ph[i].memsz);
    for (int j = 0; j < phn; j++)
      if (ph[j].type == 1 && ph[j].flags & 2 && from >= DOWN(ph[j].vaddr) && to <= UP(ph[j].vaddr + ph[j].memsz)) mprotect(l->base + from, to - from, PROT_READ);
  }
  if (room) { mprotect(l->base + span, room, PROT_READ | PROT_EXEC); sys_icache_invalidate(l->base + span, room); }
  if (absent) { mprotect(l->stubs_at, l->stubs_size, PROT_READ | PROT_EXEC); sys_icache_invalidate(l->stubs_at, l->stubs_size); }
  return 1;
}

static void unload(struct library *l) {
  if (l->base) munmap(l->base, l->span);
  if (l->stubs_at) munmap(l->stubs_at, l->stubs_size);
  free(l->strings); free(l->missing); free(l->init); free(l->ph); free(l->syms); free(l->sites); free(l->index); free(l->path); free(l);
}
static struct library *map_elf(const char *path, char *why) {
  int fd = open(path, O_RDONLY);
  struct stat st;
  if (fd < 0) NO("can't open it");
  if (fstat(fd, &st) || st.st_size <= 0) { close(fd); NO("not an arm64 library"); }
  uint64_t size = (uint64_t)st.st_size;
  uint8_t *file = mmap(0, size, PROT_READ, MAP_PRIVATE, fd, 0);
  close(fd);
  if (file == MAP_FAILED) NO("can't map it");
  struct library *l = calloc(1, sizeof *l);
  snprintf(l->name, sizeof l->name, "%s", strrchr(path, '/') ? strrchr(path, '/') + 1 : path);
  l->path = strdup(path);
  l->vm[0] = guest_vm_table; l->vm[1] = real_vm; l->vm[2] = l;
  int ok = fill(l, file, size, why);
  munmap(file, size);
  if (ok) return l;
  unload(l);
  return 0;
}

// Runtime.nativeLoad, which System.loadLibrary ends in: ours for an ELF file (link.c), the runtime's own for the rest.
static object (*runtime_load)(env, object, object, object, object);
static void load_for(env e, const char *path, object loader, char *why);
static object native_load(env e, object c, object file, object loader, object caller) {
  const char *path = GET_CHARS(e)(e, file, 0);
  if (!path) return 0;
  char magic[4] = {0}, why[256] = "";
  int fd = open(path, O_RDONLY);
  if (fd >= 0) { (void)!read(fd, magic, 4); close(fd); }
  if (memcmp(magic, "\177ELF", 4)) { RELEASE_CHARS(e)(e, file, path); return runtime_load(e, c, file, loader, caller); }
  load_for(e, path, loader, why);
  if (*why) SAY("%s: not loaded: %s", path, why);
  RELEASE_CHARS(e)(e, file, path);
  // What JNI_OnLoad threw goes on to the caller of System.loadLibrary.
  return *why && !EXCEPTION_CHECK(e)(e) ? JNI(e, 167, object, const char *)(e, why) : 0;
}

static void bionic_start(void); // bionic.c
static void variable_code(struct code *); // elftls.c
static object natives; // the Kotlin side, simee.host.Natives
EXPORT uint8_t Java_simee_host_Natives_loader(env e, object c, object runtime, int64_t original) {
  bionic_start();
  natives = JNI(e, 21, object, object)(e, c);
  runtime_load = (object(*)(env, object, object, object, object))original;
  pthread_mutexattr_t again;
  pthread_mutexattr_init(&again);
  pthread_mutexattr_settype(&again, PTHREAD_MUTEX_RECURSIVE); // a library's JNI_OnLoad may load another
  pthread_mutex_init(&loading, &again);
  if (pthread_key_create(&tls_key, tls_free) || pthread_key_create(&env_key, guests_free)) return 0;
  arc4random_buf(&guard, sizeof guard);
  ((int32_t(*)(env, void **))(*e)[219])(e, &real_vm);
  struct code k = executable(64 * 1024);
  uint32_t *first = k.at;
  variable_code(&k);
  jni_table(&k);
  mprotect(first, 64 * 1024, PROT_READ | PROT_EXEC);
  sys_icache_invalidate(first, 64 * 1024);
  method m = {"nativeLoad", "(Ljava/lang/String;Ljava/lang/ClassLoader;Ljava/lang/Class;)Ljava/lang/String;", (void *)native_load};
  return answer(e, runtime, &m, 1);
}
#endif
