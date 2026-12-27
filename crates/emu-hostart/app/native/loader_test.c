// Tests of loader.c outside ART (simee#5573's proof): hand-made libraries, one for each bug found, the register
// contract of the run-time code, seeded mutations of real libraries, and local timings. loader_test.sh builds it.
//
//   loader_test cases | abi | fuzz SEED COUNT LIBRARY... | perf LIBRARY...
//   FROM=N LOUD=1 loader_test fuzz SEED N+1 LIBRARY...    file N alone, with what is said about it
//
// Mutated libraries are only mapped and relocated here, never run.
#include <fcntl.h>
#include <libkern/OSCacheControl.h>
#include <mach/mach.h>
#include <mach/mach_vm.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

// What the loader maps lies between two pages nobody may touch; a file it maps is a heap block, so that
// AddressSanitizer sees a read past its end.
static struct { uint8_t *at; size_t size; int heap; } maps[4096];
static int maps_n, no_flush;
static size_t flushed;
static void *test_mmap(void *a, size_t n, int prot, int flags, int fd, off_t o) {
  if (maps_n == 4096) abort();
  if (fd >= 0) {
    uint8_t *p = n ? malloc(n) : 0;
    if (!p || pread(fd, p, n, o) != (ssize_t)n) return MAP_FAILED;
    maps[maps_n].at = p; maps[maps_n].size = n; maps[maps_n++].heap = 1;
    return p;
  }
  if (!n) return MAP_FAILED;
  size_t round = (n + 16383) & ~16383ul;
  uint8_t *p = mmap(0, round + 32768, PROT_NONE, flags, -1, 0);
  if (p == MAP_FAILED) return p;
  if (mprotect(p + 16384, round, prot)) abort();
  maps[maps_n].at = p + 16384; maps[maps_n].size = round; maps[maps_n++].heap = 0;
  return p + 16384;
}
static int test_munmap(void *a, size_t n) {
  for (int i = 0; i < maps_n; i++) if (maps[i].at == a) {
    if (maps[i].heap) free(a); else munmap((uint8_t *)a - 16384, maps[i].size + 32768);
    maps[i] = maps[--maps_n];
    return 0;
  }
  return -1;
}
static void test_flush(void *a, size_t n) { flushed += n; if (!no_flush) sys_icache_invalidate(a, n); }

#define mmap test_mmap
#define munmap test_munmap
#define sys_icache_invalidate test_flush
#include "hostapp.c"
#ifndef LOADER
#define LOADER "loader.c"
#endif
#include LOADER
#include "elftls.c"
#include "variadic.c"
#include "quad.c"
#include "errno_names.c"
#include "bionic.c"
#include "link.c"
#include "bionic_names.c"
#include "jnivar.c"
#undef mmap
#undef munmap
#undef sys_icache_invalidate

// --- A Java environment with just what the loader asks of one.
static void *fake_table[235];
static struct { char name[64]; void *function; } registered[4096];
static int registered_n, pending;
static char asked[1024], thrown[1024];
static object fake_loader_used;
static uint32_t fake_method[4] = {0, 0x108, 0, 0};
static int32_t j_register(env e, object c, const method *w, int32_t n) {
  for (int i = 0; i < n; i++) { snprintf(registered[registered_n].name, 64, "%s", w[i].name); registered[registered_n++].function = w[i].function; }
  return 0;
}
static uint8_t j_check(env e) { return pending != 0; }
static void j_clear(env e) { pending = 0; }
static int32_t j_throw(env e, object c, const char *s) { pending = 1; snprintf(thrown, sizeof thrown, "%s", s); return 0; }
static void *j_method(env e, object c, const char *n, const char *s) { return fake_method; }
static object j_class_of(env e, object o) { return (object)0x51; }
static object j_string(env e, const char *s) {
  if (pending) { fprintf(stderr, "NewStringUTF with an exception pending\n"); _exit(5); }
  snprintf(asked, sizeof asked, "%s", s);
  return asked;
}
static object j_call(env e, object o, void *id, const int64_t *a) { fake_loader_used = o; return (object)0x77; }
static object j_call_static(env e, object o, void *id, const int64_t *a) {
  fake_loader_used = (object)a[2];
  if (!strcmp(asked, "not.There")) { pending = 1; return 0; }
  return (object)0x78;
}
static object j_find(env e, const char *n) { return (object)0x79; }
static object j_same(env e, object o) { return o; }
static void j_drop(env e, object o) {}
static const char *j_chars(env e, object s, uint8_t *copy) { return s; }
static void j_release(env e, object s, const char *c) {}
static uint8_t j_is_same(env e, object a, object b) { return a == b; }
static void *fake_vm_table[8], *fake_vm = fake_vm_table;
static int32_t j_vm(env e, void **out) { *out = &fake_vm; return 0; }
static void *fake_env_memory[1] = {fake_table};
#define FAKE ((env)(void *)fake_env_memory)
static int32_t v_env(void *vm, void **out, int32_t version) { *out = FAKE; return 0; }
static object j_nothing(env e, object c, object f, object l, object k) { return 0; }
static void setup(void) {
  fake_table[6] = j_find; fake_table[14] = j_throw; fake_table[17] = j_clear; fake_table[21] = j_same; fake_table[22] = j_drop; fake_table[23] = j_drop;
  fake_table[24] = j_is_same; fake_table[31] = j_class_of; fake_table[33] = j_method; fake_table[36] = j_call; fake_table[113] = j_method; fake_table[116] = j_call_static;
  fake_table[167] = j_string; fake_table[169] = j_chars; fake_table[170] = j_release;
  fake_table[215] = j_register; fake_table[219] = j_vm; fake_table[228] = j_check;
  fake_vm_table[6] = v_env;
  if (!Java_simee_host_Natives_loader(FAKE, 0, 0, (int64_t)(uintptr_t)j_nothing)) abort();
  registered_n = 0; // nativeLoad itself
}

// --- A library made by hand: a readable and executable segment at 0, a writable one at 0x4000.
enum { SYMS = 0x400, NAMES = 0x600, HASHES = 0x700, RELAS = 0x800, TEXT = 0x1000, SECTIONS = 0x2000, DYNAMIC = 0x4000, INITS = 0x5000, DATA = 0x5100, IMAGE = 0x8000 };
static struct { uint8_t b[IMAGE]; int tags; } made;
#define EH ((struct ehdr *)made.b)
#define PH ((struct phdr *)(made.b + 64))
#define SYM ((struct sym *)(made.b + SYMS))
#define REL ((struct rela *)(made.b + RELAS))
#define CODE ((uint32_t *)(made.b + TEXT))
#define AT64(at) (*(uint64_t *)(made.b + (at)))
static void tag(int64_t t, uint64_t v) {
  int64_t *d = (int64_t *)(made.b + DYNAMIC);
  for (int i = 0; i < made.tags; i++) if (d[2 * i] == t) { d[2 * i + 1] = (int64_t)v; return; }
  d[2 * made.tags] = t; d[2 * made.tags + 1] = (int64_t)v; made.tags++;
}
static void relocations(int n) { tag(7, RELAS); tag(8, (uint64_t)n * 24); }
static void make(void) {
  memset(&made, 0, sizeof made);
  memcpy(EH->ident, "\177ELF\2\1\1", 7);
  EH->type = 3; EH->machine = 183; EH->phoff = 64; EH->phentsize = 56; EH->phnum = 3;
  PH[0] = (struct phdr){1, 5, 0, 0, 0, 0x4000, 0x4000, PAGE};
  PH[1] = (struct phdr){1, 6, 0x4000, 0x4000, 0, 0x4000, 0x4000, PAGE};
  PH[2] = (struct phdr){2, 6, DYNAMIC, DYNAMIC, 0, 0x200, 0x200, 8};
  memcpy(made.b + NAMES, "\0nowhere\0JNI_OnLoad\0data_sym\0atoi", 34);
  SYM[1] = (struct sym){1, 0x12, 0, 0, 0, 0};
  SYM[2] = (struct sym){9, 0x12, 0, 1, TEXT, 12};
  SYM[3] = (struct sym){20, 0x11, 0, 0, 0, 0};
  SYM[4] = (struct sym){29, 0x12, 0, 0, 0, 0};
  ((uint32_t *)(made.b + HASHES))[0] = 1; ((uint32_t *)(made.b + HASHES))[1] = 5; // one bucket, five symbols
  CODE[0] = 0x52800020; CODE[1] = 0x72a00020; CODE[2] = 0xd65f03c0; // mov w0, #1; movk w0, #1, lsl #16; ret
  tag(4, HASHES); tag(5, NAMES); tag(10, 34); tag(6, SYMS); tag(11, 24);
}
// Makes JNI_OnLoad `f`, a function of this program.
static void on_load_is(void *f) { CODE[0] = 0x58000050; CODE[1] = 0xd61f0200; AT64(TEXT + 8) = (uint64_t)f; } // ldr x16, .+8; br x16
static char path[] = "/tmp/simee-loader-test-XXXXXX", second[64], why[256];
static void put(const char *p, const void *b, size_t n) {
  int fd = open(p, O_WRONLY | O_TRUNC | O_CREAT, 0600);
  if (fd < 0 || write(fd, b, n) != (ssize_t)n) abort();
  close(fd);
}
static void forget(void) { libraries = 0; module_n = 0; } // the same path is another library next time
static struct library *load_bytes(const void *b, size_t n) { put(path, b, n); *why = 0; forget(); return load_elf(path, why); }
static struct library *load(void) { return load_bytes(made.b, IMAGE); }
static object load_java(void) { put(path, made.b, IMAGE); return native_load(FAKE, 0, path, (object)0x1000, 0); }

// Whether p is in the library and the kernel would run it.
static int is_code(const struct library *l, const void *p) {
  mach_vm_address_t at = (mach_vm_address_t)p;
  mach_vm_size_t n = 0;
  vm_region_basic_info_data_64_t info;
  mach_msg_type_number_t count = VM_REGION_BASIC_INFO_COUNT_64;
  mach_port_t port;
  if ((const uint8_t *)p < l->base || (const uint8_t *)p >= l->base + l->span) return 0;
  if (mach_vm_region(mach_task_self(), &at, &n, VM_REGION_BASIC_INFO_64, (vm_region_info_t)&info, &count, &port)) return 0;
  return at <= (mach_vm_address_t)p && (info.protection & VM_PROT_EXECUTE);
}

// Each case answers 0 when right. A crash or an exit is a failure, but where `ends` asks for the exit of a named
// missing piece (97).
#define CASE(name) static int name(void)
#define REFUSED (!load() && *why)
#define G(g, slot, result, ...) ((result(*)(void *, ##__VA_ARGS__))(*(void ***)(g))[slot])
static void (*inside)(void *g);
static int32_t run_inside(void **vm, void *r) {
  void *g = 0;
  ((int32_t(*)(void *, void **, int32_t))((void **)vm[0])[6])(vm, &g, 0x10006);
  inside(g);
  return 0x10006;
}
// Runs f as the library's JNI_OnLoad.
static object from_library(void (*f)(void *)) { inside = f; make(); on_load_is((void *)run_inside); return load_java(); }

CASE(plain_loads) { make(); return load_java() != 0; }
CASE(empty_file) { return load_bytes("", 0) || !*why; }
CASE(dynamic_wraps) { make(); PH[2].vaddr = -16ull; PH[2].memsz = 32; return !REFUSED; }
CASE(dynamic_misaligned) { make(); PH[2].vaddr = DYNAMIC + 1; return !REFUSED; }
CASE(relocation_eats_names_end) {
  // The names' last byte is checked, then a relocation writes over it, and a missing function's name runs on.
  make(); REL[0] = (struct rela){NAMES + 26, 1027, 0x4141414141414141}; REL[1] = (struct rela){DATA, (1ull << 32) | 1026, 0};
  memset(made.b + NAMES + 34, 'x', 64); SYM[1].name = 30; relocations(2);
  struct library *l = load();
  return l ? l->missing_n && strlen(l->missing[0]) > 34 : !*why;
}
CASE(code_and_data_share_a_page) {
  make(); PH[1].offset = PH[1].vaddr = 0x3000; PH[1].filesz = PH[1].memsz = 0x5000;
  struct library *l = load();
  return l ? l->on_load(0, 0) != 0x10001 : !*why;
}
CASE(on_load_outside) { make(); SYM[2].value = 0x7fff0000; struct library *l = load(); return l ? l->on_load && !is_code(l, (void *)l->on_load) : !*why; }
CASE(on_load_past_4_gb) { make(); SYM[2].value = (1ull << 32) + TEXT; return !REFUSED; }
CASE(on_load_is_data) { make(); SYM[2].value = DATA; return !REFUSED; }
CASE(names_before_symbols) { make(); memmove(made.b + 0x300, made.b + NAMES, 34); tag(5, 0x300); struct library *l = load(); return !(l && l->on_load); }
CASE(init_none) { make(); AT64(INITS) = 0; AT64(INITS + 8) = -1ull; tag(25, INITS); tag(27, 16); return load_java() != 0; }
CASE(init_outside) { make(); AT64(INITS) = 0x123456; tag(25, INITS); tag(27, 8); return load_java() == 0; }
static void one_code_section(uint32_t flags) {
  EH->shoff = SECTIONS; EH->shentsize = 64; EH->shnum = 2;
  uint32_t *s = (uint32_t *)(made.b + SECTIONS + 64); s[1] = 1; *(uint64_t *)(s + 2) = flags; *(uint64_t *)(s + 4) = TEXT; *(uint64_t *)(s + 6) = TEXT; *(uint64_t *)(s + 8) = 12;
}
CASE(constant_like_thread_pointer) {
  // A constant beside the code, in the same segment, that equals `mrs x3, TPIDR_EL0`.
  make(); one_code_section(6); CODE[3] = 0xd53bd043;
  struct library *l = load();
  return !(l && *(uint32_t *)(l->base + TEXT + 12) == 0xd53bd043);
}
CASE(read_into_zero_register) { make(); CODE[0] = 0xd53bd05f; CODE[1] = 0x52800020; struct library *l = load(); return !(l && l->on_load(0, 0) == 1); }
CASE(write_of_thread_pointer) { make(); CODE[0] = 0xd51bd040; struct library *l = load(); if (l) l->on_load(0, 0); return 1; }
CASE(supervisor_call) { make(); CODE[0] = 0xd4000001; struct library *l = load(); if (l) l->on_load(0, 0); return 1; }
CASE(missing_data) { make(); REL[0] = (struct rela){DATA, (3ull << 32) | 1025, 0}; relocations(1); return !(REFUSED && strstr(why, "data_sym")); }
CASE(androids_relr_tag) { make(); AT64(0x900) = DATA; tag(0x6fffe000, 0x900); tag(0x6fffe001, 8); struct library *l = load(); return l ? *(uint64_t *)(l->base + DATA) != (uint64_t)l->base : !*why; }
CASE(old_init_function) { make(); tag(12, TEXT); return !REFUSED; }
CASE(absolute_symbol) { make(); SYM[1].shndx = 0xfff1; SYM[1].value = 1234; REL[0] = (struct rela){DATA, (1ull << 32) | 1025, 0}; relocations(1); struct library *l = load(); return !(l && *(uint64_t *)(l->base + DATA) == 1234); }
CASE(loaded_twice) { make(); int a = maps_n; if (load_java()) return 1; int one = maps_n - a; if (load_java()) return 2; return maps_n - a != one; }
CASE(other_class_loader) { make(); if (load_java()) return 1; return native_load(FAKE, 0, path, (object)0x2000, 0) == 0; }
CASE(refusal_gives_memory_back) { make(); REL[0] = (struct rela){DATA, 1000, 0}; relocations(1); int before = maps_n; return !REFUSED || maps_n != before; }
CASE(large_bss) { make(); PH[1].memsz = 64 << 20; flushed = 0; struct library *l = load(); return !l || flushed > 1 << 20; }
CASE(many_missing) {
  make(); static uint8_t big[0x100000];
  relocations(5000); tag(7, 0x8000); memcpy(big, made.b, IMAGE);
  struct phdr *p = (void *)(big + 64); p[1].filesz = p[1].memsz = sizeof big - 0x4000;
  for (int i = 0; i < 5000; i++) ((struct rela *)(big + 0x8000))[i] = (struct rela){DATA, (1ull << 32) | 1026, 0};
  struct library *l = load_bytes(big, sizeof big);
  return !(l && l->missing_n == 1);
}
static int answer_got;
static void register_none(void *g) { method none = {0}; answer_got = G(g, 215, int32_t, object, const method *, int32_t)(g, 0, &none, 0); }
CASE(registers_no_natives) { answer_got = 9; return from_library(register_none) || answer_got; }
static const char *wanted;
static object found;
static void find_wanted(void *g) { found = G(g, 6, object, const char *)(g, wanted); }
CASE(finds_a_class) { wanted = "a/B"; return from_library(find_wanted) || !found || strcmp(asked, "a.B") || fake_loader_used != (object)0x1000; }
CASE(finds_an_array) { wanted = "[Ljava/lang/String;"; return from_library(find_wanted) || found != (object)0x78; } // loadClass knows no arrays, Class.forName does
CASE(finds_a_long_name) { static char n[701]; memset(n, 'a', 700); wanted = n; from_library(find_wanted); return strlen(asked) != 700; }
CASE(names_a_missing_class) { wanted = "not/There"; from_library(find_wanted); return !pending || strcmp(thrown, "not/There"); }
static int32_t throws(void *vm, void *r) { pending = 1; return -1; }
CASE(on_load_throws) { make(); on_load_is((void *)throws); return load_java() || !pending; }
static int64_t find_later(void *g, object c) { find_wanted(g); return 0; }
static void register_find(void *g) { method w = {"find", "()J", (void *)find_later}; G(g, 215, int32_t, object, const method *, int32_t)(g, 0, &w, 1); }
CASE(two_class_loaders) {
  // The first library's native looks a class up after another class loader's library was loaded.
  wanted = "a/B"; if (from_library(register_find)) return 1;
  make(); put(second, made.b, IMAGE); if (native_load(FAKE, 0, second, (object)0x2000, 0)) return 2;
  // ART's own FindClass has the calling method, and with it the right loader.
  ((int64_t(*)(void *, object))registered[0].function)((void *)FAKE, 0);
  return found != (object)0x79;
}
static int starts;
static int32_t count_start(void *vm, void *r) { __atomic_fetch_add(&starts, 1, __ATOMIC_RELAXED); usleep(20000); return 0x10006; }
static void *load_one(void *r) { return native_load(FAKE, 0, path, (object)0x1000, 0); }
CASE(loaded_by_8_threads) {
  pthread_t t[8];
  make(); on_load_is((void *)count_start); put(path, made.b, IMAGE);
  for (int i = 0; i < 8; i++) pthread_create(&t[i], 0, load_one, 0);
  int bad = 0;
  for (int i = 0; i < 8; i++) { void *r; pthread_join(t[i], &r); bad += r != 0; }
  return bad || starts != 1;
}
static void *load_second(void *r) { return native_load(FAKE, 0, second, (object)0x1000, 0); }
static int32_t waits_for_a_load(void *vm, void *r) { pthread_t t; void *bad; pthread_create(&t, 0, load_second, 0); pthread_join(t, &bad); return bad ? -1 : 0x10006; }
CASE(on_load_waits_for_another_load) { make(); put(second, made.b, IMAGE); make(); on_load_is((void *)waits_for_a_load); return load_java() != 0; } // ART holds no lock here
static int32_t loads_itself(void *vm, void *r) { return native_load(FAKE, 0, path, (object)0x1000, 0) ? -1 : 0x10006; }
CASE(on_load_loads_its_own_library) { make(); on_load_is((void *)loads_itself); return load_java() != 0; }
CASE(missing_without_a_type) { make(); SYM[3].info = 0x10; REL[0] = (struct rela){DATA, (3ull << 32) | 1025, 0}; relocations(1); return !(REFUSED && strstr(why, "data_sym")); }
CASE(missing_needed_library) { make(); tag(1, 20); return !(REFUSED && strstr(why, "data_sym")); }
static int64_t plain_native(void *g, object c) { return g != (void *)FAKE; }
static void register_plain(void *g) { method w = {"plain", "()J", (void *)plain_native}; G(g, 215, int32_t, object, const method *, int32_t)(g, 0, &w, 1); }
CASE(critical_flag) {
  // 0x200000 is another of ART's flags, on many natives; 0x100000 is @CriticalNative's.
  fake_method[1] = 0x200108; if (from_library(register_plain) || registered[0].function == (void *)plain_native) return 1;
  make(); put(second, made.b, IMAGE); fake_method[1] = 0x100108; registered_n = 0; inside = register_plain; on_load_is((void *)run_inside); put(second, made.b, IMAGE);
  return native_load(FAKE, 0, second, (object)0x1000, 0) || registered[0].function != (void *)plain_native;
}
CASE(misaligned_relr) { make(); AT64(0x900) = DATA + 4; tag(36, 0x900); tag(35, 8); return !REFUSED; }
CASE(relocation_into_code) { make(); REL[0] = (struct rela){TEXT, 1027, 0xd4000001}; relocations(1); return !REFUSED; }
CASE(relr_into_code) { make(); AT64(0x900) = TEXT; tag(36, 0x900); tag(35, 8); return !REFUSED; }
CASE(relr_starts_with_a_bitmap) { make(); AT64(0x900) = 3; tag(36, 0x900); tag(35, 8); return !(REFUSED && strstr(why, "bitmap")); }
CASE(relr_bitmap_into_code) { make(); AT64(0x900) = DATA; AT64(0x908) = ~0ull; tag(36, 0x900); tag(35, 16); struct library *l = load(); return l ? 0 : !*why; }
CASE(unreadable_init_table) {
  // Between the two segments, where nothing is mapped: no initializers there.
  make(); PH[1].offset = PH[1].vaddr = 0x4000; PH[1].filesz = PH[1].memsz = 0x4000; PH[0].flags = 1; AT64(0x900) = 0; tag(25, 0x900); tag(27, 8);
  return load_java() != 0;
}
static const struct { const char *name; int (*run)(void); int ends; } cases[] = {
#define C(n) {#n, n, 0}
#define ENDS(n) {#n, n, 1}
  C(plain_loads), C(empty_file), C(dynamic_wraps), C(dynamic_misaligned), C(relocation_eats_names_end), C(code_and_data_share_a_page), C(on_load_outside),
  C(on_load_past_4_gb), C(on_load_is_data), C(names_before_symbols), C(init_none), C(init_outside), C(constant_like_thread_pointer), C(read_into_zero_register),
  ENDS(write_of_thread_pointer), ENDS(supervisor_call), C(missing_data), C(androids_relr_tag), C(old_init_function), C(absolute_symbol), C(loaded_twice), C(other_class_loader),
  C(refusal_gives_memory_back), C(large_bss), C(many_missing), C(registers_no_natives), C(finds_a_class), C(finds_an_array), C(finds_a_long_name), C(names_a_missing_class),
  C(on_load_throws), C(two_class_loaders), C(loaded_by_8_threads), C(misaligned_relr), C(relocation_into_code), C(relr_into_code), C(relr_starts_with_a_bitmap), C(relr_bitmap_into_code), C(unreadable_init_table),
  C(on_load_waits_for_another_load), C(on_load_loads_its_own_library), C(missing_without_a_type), C(missing_needed_library), C(critical_flag)};
static int run_cases(void) {
  int bad = 0;
  for (size_t i = 0; i < sizeof cases / sizeof *cases; i++) {
    fflush(stdout);
    pid_t p = fork();
    if (!p) { alarm(20); if (!getenv("LOUD")) freopen("/dev/null", "w", stderr); setup(); _exit(cases[i].run() ? 1 : 0); }
    int s;
    waitpid(p, &s, 0);
    int ok = WIFEXITED(s) && WEXITSTATUS(s) == (cases[i].ends ? 97 : 0);
    bad += !ok;
    printf("%-30s %s", cases[i].name, ok ? "ok" : "FAILED");
    if (!ok) printf(WIFSIGNALED(s) ? " (signal %d)" : " (exit %d)", WIFSIGNALED(s) ? WTERMSIG(s) : WEXITSTATUS(s));
    printf("\n");
  }
  printf("cases: %d of %zu failed\n", bad, sizeof cases / sizeof *cases);
  return bad;
}

// --- The run-time code's contract: a read of the thread pointer is one instruction to compiled code, which keeps
// values in every other register over it.
struct regs { uint64_t x[31], flags, q[64]; };
#define PAIRS_X(op) op " x2, x3, [x0, #16]\n " op " x4, x5, [x0, #32]\n " op " x6, x7, [x0, #48]\n " op " x8, x9, [x0, #64]\n " op " x10, x11, [x0, #80]\n " op " x12, x13, [x0, #96]\n " op " x14, x15, [x0, #112]\n " op " x16, x17, [x0, #128]\n " op " x20, x21, [x0, #160]\n " op " x22, x23, [x0, #176]\n " op " x24, x25, [x0, #192]\n " op " x26, x27, [x0, #208]\n " op " x28, x29, [x0, #224]\n "
#define PAIRS_Q(op) op " q0, q1, [x0]\n " op " q2, q3, [x0, #32]\n " op " q4, q5, [x0, #64]\n " op " q6, q7, [x0, #96]\n " op " q8, q9, [x0, #128]\n " op " q10, q11, [x0, #160]\n " op " q12, q13, [x0, #192]\n " op " q14, q15, [x0, #224]\n " op " q16, q17, [x0, #256]\n " op " q18, q19, [x0, #288]\n " op " q20, q21, [x0, #320]\n " op " q22, q23, [x0, #352]\n " op " q24, q25, [x0, #384]\n " op " q26, q27, [x0, #416]\n " op " q28, q29, [x0, #448]\n " op " q30, q31, [x0, #480]\n "
extern const uint32_t probe_start[], probe_site[], probe_end[];
// probe(in, out): loads every register from in, does the instruction at probe_site, stores every register to out.
// Copied to pages of its own, one copy for each destination register.
__asm__(".text\n .p2align 2\n .globl _probe_start\n _probe_start:\n sub sp, sp, #192\n stp x19, x20, [sp]\n stp x21, x22, [sp, #16]\n stp x23, x24, [sp, #32]\n stp x25, x26, [sp, #48]\n"
        "stp x27, x28, [sp, #64]\n stp x29, x30, [sp, #80]\n stp d8, d9, [sp, #96]\n stp d10, d11, [sp, #112]\n stp d12, d13, [sp, #128]\n stp d14, d15, [sp, #144]\n str x1, [sp, #160]\n"
        "add x0, x0, #256\n " PAIRS_Q("ldp") "sub x0, x0, #256\n ldr x1, [x0, #248]\n msr nzcv, x1\n ldr x19, [x0, #152]\n ldr x30, [x0, #240]\n " PAIRS_X("ldp") "ldp x0, x1, [x0]\n"
        ".globl _probe_site\n _probe_site:\n nop\n"
        "str x0, [sp, #168]\n ldr x0, [sp, #160]\n " PAIRS_X("stp") "str x1, [x0, #8]\n str x19, [x0, #152]\n str x30, [x0, #240]\n ldr x1, [sp, #168]\n str x1, [x0]\n mrs x1, nzcv\n str x1, [x0, #248]\n"
        "add x0, x0, #256\n " PAIRS_Q("stp")
        "ldp x19, x20, [sp]\n ldp x21, x22, [sp, #16]\n ldp x23, x24, [sp, #32]\n ldp x25, x26, [sp, #48]\n ldp x27, x28, [sp, #64]\n ldp x29, x30, [sp, #80]\n"
        "ldp d8, d9, [sp, #96]\n ldp d10, d11, [sp, #112]\n ldp d12, d13, [sp, #128]\n ldp d14, d15, [sp, #144]\n add sp, sp, #192\n ret\n .globl _probe_end\n _probe_end:\n");
typedef void probe(const struct regs *, struct regs *);
static probe *probes[31];
static int abi_bad;
static void check_probe(int n, const char *when) {
  struct regs in, out;
  arc4random_buf(&in, sizeof in);
  in.flags = (in.flags & 0xf) << 28;
  probes[n](&in, &out);
  uint64_t tp = out.x[n];
  if (tp != (uint64_t)pthread_getspecific(tls_key) || ((uint64_t *)tp)[5] != guard) { abi_bad++; printf("x%d %s: wrong thread pointer\n", n, when); }
  for (int i = 0; i < 31; i++) if (i != n && i != 18 && in.x[i] != out.x[i]) { abi_bad++; printf("x%d %s: x%d changed\n", n, when, i); }
  if (in.flags != out.flags) { abi_bad++; printf("x%d %s: flags changed\n", n, when); }
  if (memcmp(in.q, out.q, sizeof in.q)) { abi_bad++; printf("x%d %s: vectors changed\n", n, when); }
}
static void *first_read(void *n) { check_probe((int)(intptr_t)n, "first"); check_probe((int)(intptr_t)n, "second"); return 0; }
static int late_reads;
static void late(void *v) { check_probe(3, "in a destructor"); late_reads++; }
static void *read_late(void *k) { check_probe(3, "first"); pthread_setspecific((pthread_key_t)k, (void *)1); return 0; }
// A native as a library has it, which keeps its argument registers and two words of the stack.
__asm__(".text\n .p2align 2\n .globl _dump_native\n _dump_native:\n adrp x9, _seen_words@PAGE\n add x9, x9, _seen_words@PAGEOFF\n stp x0, x1, [x9]\n stp x2, x3, [x9, #16]\n stp x4, x5, [x9, #32]\n stp x6, x7, [x9, #48]\n"
        "stp d0, d1, [x9, #64]\n stp d2, d3, [x9, #80]\n stp d4, d5, [x9, #96]\n stp d6, d7, [x9, #112]\n ldp x10, x11, [sp]\n stp x10, x11, [x9, #128]\n mov x0, #0x5a\n ret\n");
extern void dump_native(void);
uint64_t seen_words[24];
static void *dumped;
static void register_dump(void *g) {
  dumped = g;
  method w = {"dump", "(IIIIIIFFFFFFFF)J", (void *)dump_native};
  G(g, 215, int32_t, object, const method *, int32_t)(g, 0, &w, 1);
}
static int abi(void) {
  size_t words = (size_t)(probe_end - probe_start), at = (size_t)(probe_site - probe_start);
  struct code c = executable(1 << 20);
  uint32_t *first = c.at, *copy[31];
  for (int n = 0; n < 31; n++) { copy[n] = c.at; memcpy(c.at, probe_start, words * 4); c.at += words; probes[n] = (probe *)copy[n]; copy[n][at] = 0xd53bd040u | (uint32_t)n; }
  for (int n = 0; n < 31; n++) thread_pointer(&c, &copy[n][at]);
  mprotect(first, 1 << 20, PROT_READ | PROT_EXEC);
  sys_icache_invalidate(first, 1 << 20);
  for (int round = 0; round < 20; round++) for (int n = 0; n < 31; n++) {
    if (n == 18) continue; // Apple's own register: compiled code never uses it
    pthread_t t;
    pthread_create(&t, 0, first_read, (void *)(intptr_t)n);
    pthread_join(t, 0);
  }
  pthread_key_t k;
  pthread_key_create(&k, late);
  for (int i = 0; i < 200; i++) { pthread_t t; pthread_create(&t, 0, read_late, (void *)k); pthread_join(t, 0); }
  if (late_reads != 200) { abi_bad++; printf("reads in a destructor: %d of 200\n", late_reads); }

  if (from_library(register_dump)) { abi_bad++; printf("the native entry's library didn't load\n"); }
  typedef int64_t native(void *, int64_t, int64_t, int64_t, int64_t, int64_t, int64_t, int64_t, double, double, double, double, double, double, double, double, int64_t, int64_t);
  int64_t r = ((native *)registered[0].function)((void *)FAKE, 11, 12, 13, 14, 15, 16, 17, 1, 2, 3, 4, 5, 6, 7, 8, 21, 22);
  double want[8] = {1, 2, 3, 4, 5, 6, 7, 8};
  int ok = r == 0x5a && (void *)seen_words[0] == dumped && !memcmp(&seen_words[8], want, 64) && seen_words[16] == 21 && seen_words[17] == 22;
  for (int i = 1; i < 8; i++) ok &= seen_words[i] == (uint64_t)(10 + i);
  if (!ok) { abi_bad++; printf("native entry: arguments, environment or answer changed\n"); }
  printf("abi: %d problems\n", abi_bad);
  return abi_bad;
}

// --- Mutations.
static uint64_t state;
static uint64_t next(void) { state ^= state << 13; state ^= state >> 7; state ^= state << 17; return state; }
static const uint64_t odd[] = {0, 1, 7, 8, 0x3fff, 0x4000, 0x4001, 0x7fffffff, 0x80000000, 0xffffffff, 0x100000000, 0x7fffffffffffffff, 0x8000000000000000, -1ull, -8ull, -16ull, -0x4000ull};
static uint8_t *read_all(const char *p, size_t *n) {
  int fd = open(p, O_RDONLY);
  struct stat s;
  if (fd < 0 || fstat(fd, &s)) { printf("can't read %s\n", p); exit(2); }
  *n = (size_t)s.st_size;
  uint8_t *b = malloc(*n);
  if (read(fd, b, *n) != (ssize_t)*n) abort();
  close(fd);
  return b;
}
// One to four changes: a program header's field, a dynamic entry, a word of the tables, or a byte anywhere.
static void mutate(uint8_t *b, size_t *n) {
  uint64_t dynamic = 0, phs;
  struct ehdr h;
  memcpy(&h, b, sizeof h);
  phs = h.phnum;
  for (uint64_t i = 0; i < phs; i++) { struct phdr p; memcpy(&p, b + 64 + i * 56, sizeof p); if (p.type == 2) dynamic = p.offset; }
  for (int k = 1 + (int)(next() % 4); k--;) {
    size_t at, where = next() % 8;
    if (where < 2) at = 64 + next() % (phs * 7) * 8;
    else if (where < 5) at = dynamic + next() % 60 * 8;
    else if (where < 7) at = 0x238 + next() % 0x300 * 8;
    else { b[next() % *n] = (uint8_t)next(); continue; }
    if (at + 8 > *n) continue;
    uint64_t v;
    memcpy(&v, b + at, 8);
    switch (next() % 4) { case 0: v = odd[next() % (sizeof odd / 8)]; break; case 1: v ^= 1ull << next() % 64; break; case 2: v += next() % 64 * 8 - 256; break; default: v = next() % (*n * 2); }
    memcpy(b + at, &v, 8);
  }
  if (next() % 16 == 0) *n = 1 + next() % *n;
}
static int fuzz(uint64_t seed, int count, char **libs, int libs_n) {
  int crashed = 0, at = getenv("FROM") ? atoi(getenv("FROM")) : 0, kinds[256] = {0};
  size_t sizes[8], most = IMAGE;
  uint8_t *data[8];
  if (libs_n > 7) return 1;
  for (int i = 0; i < libs_n; i++) { data[i] = read_all(libs[i], &sizes[i]); if (sizes[i] > most) most = sizes[i]; }
  make(); REL[0] = (struct rela){DATA, 1027, 64}; REL[1] = (struct rela){DATA + 8, (1ull << 32) | 1026, 0}; REL[2] = (struct rela){DATA + 24, (4ull << 32) | 1026, 0}; relocations(3);
  AT64(0x900) = DATA + 16; AT64(0x908) = 0xff; tag(36, 0x900); tag(35, 16); AT64(INITS) = 0; tag(25, INITS); tag(27, 8);
  data[libs_n] = made.b; sizes[libs_n] = IMAGE;
  int *shared = mmap(0, 16384, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANON, -1, 0);
  while (at < count) {
    fflush(stdout);
    pid_t p = fork();
    if (!p) {
      if (!getenv("LOUD")) freopen("/dev/null", "w", stderr);
      setup();
      no_flush = 1;
      int keep = maps_n;
      uint8_t *b = malloc(most);
      for (int i = at; i < count; i++) {
        shared[0] = i;
        state = (seed << 32 | (uint32_t)i) * 0x9e3779b97f4a7c15ull | 1; next(); next();
        int k = i % (libs_n + 1);
        size_t n = sizes[k];
        memcpy(b, data[k], n);
        mutate(b, &n);
        alarm(5);
        struct library *l = load_bytes(b, n);
        if (!l && !*why) _exit(41);
        if (l) {
          shared[1]++;
          if (l->on_load && !is_code(l, (void *)l->on_load)) _exit(42);
          if (l->init_n < 0 || (uint64_t)l->init_n * 8 > l->span) _exit(43);
          for (int j = 0; j < l->init_n; j++) { uint64_t v = (uint64_t)l->init[j]; if (v && v + 1 && !is_code(l, (void *)v)) _exit(44); }
          for (int j = 0; j < l->missing_n; j++) if (strlen(l->missing[j]) > n) _exit(45);
        }
        while (maps_n > keep) test_munmap(maps[maps_n - 1].at, 0);
      }
      shared[0] = count;
      _exit(0);
    }
    int s;
    waitpid(p, &s, 0);
    if (WIFEXITED(s) && !WEXITSTATUS(s)) break;
    kinds[WIFSIGNALED(s) ? 128 + WTERMSIG(s) : WEXITSTATUS(s)]++;
    if (crashed++ < 12) printf("file %d: %s %d\n", shared[0], WIFSIGNALED(s) ? "signal" : "exit", WIFSIGNALED(s) ? WTERMSIG(s) : WEXITSTATUS(s));
    if (crashed == 300) { printf("stopped at 300 failures\n"); break; }
    at = shared[0] + 1;
  }
  for (int i = 0; i < 256; i++) if (kinds[i]) printf("%d times: %s %d\n", kinds[i], i > 128 ? "signal" : "exit", i > 128 ? i - 128 : i);
  printf("fuzz: seed %llu, %d of %d files, %d loaded, %d failures\n", seed, shared[0], count, shared[1], crashed);
  return crashed;
}

// --- Local timings.
static double now(void) { struct timespec t; clock_gettime(CLOCK_UPTIME_RAW, &t); return (double)t.tv_sec * 1e9 + (double)t.tv_nsec; }
static int by(const void *a, const void *b) { double d = *(const double *)a - *(const double *)b; return d < 0 ? -1 : d > 0; }
static double load_time(const uint8_t *b, size_t n, int rounds) {
  double t[64];
  int keep = maps_n;
  put(path, b, n);
  for (int i = 0; i < rounds; i++) {
    double s = now();
    *why = 0;
    forget();
    if (!load_elf(path, why)) { printf("refused: %s\n", why); return 0; }
    t[i] = now() - s;
    while (maps_n > keep) test_munmap(maps[maps_n - 1].at, 0);
  }
  qsort(t, (size_t)rounds, sizeof *t, by);
  return t[rounds / 2] / 1e3;
}
__attribute__((naked, noinline)) static uint64_t plain_read(void) { __asm__("mrs x0, TPIDRRO_EL0\n ret"); }
__attribute__((naked, noinline)) static uint64_t leaf(void) { __asm__("mov x0, #0x5a\n ret"); }
static void register_leaf(void *g) { method w = {"leaf", "()J", (void *)leaf}; G(g, 215, int32_t, object, const method *, int32_t)(g, 0, &w, 1); }
static void perf(char **libs, int libs_n) {
  for (int i = 0; i < libs_n; i++) { size_t n; uint8_t *b = read_all(libs[i], &n); printf("load %s (%zu KB): %.0f us\n", strrchr(libs[i], '/') + 1, n / 1024, load_time(b, n, 31)); free(b); }
  static const struct { int text, relative, imports; } big[] = {{1, 0, 0}, {8, 0, 0}, {32, 0, 0}, {1, 100000, 0}, {1, 400000, 0}, {1, 0, 500}, {1, 0, 2000}, {1, 0, 3500}};
  for (size_t k = 0; k < sizeof big / sizeof *big; k++) {
    size_t text = (size_t)big[k].text << 20, count = (size_t)(big[k].relative + big[k].imports), rel = (count * 24 + 16383) & ~16383ul, data = 0x200000 + text, n = data + 0x800000 + rel, r0 = data + 0x700000, at = 1;
    uint8_t *b = calloc(1, n);
    make(); memcpy(b, made.b, IMAGE);
    struct phdr *p = (void *)(b + 64);
    p[0].filesz = p[0].memsz = data; p[1].offset = p[1].vaddr = data; p[1].filesz = p[1].memsz = n - data; p[2].offset = p[2].vaddr = data;
    char *names = (char *)b + 0x80000;
    struct sym *s = (void *)(b + 0x20000);
    for (int i = 0; i < big[k].imports; i++) { s[i + 1] = (struct sym){(uint32_t)at, 0x12, 0, 0, 0, 0}; at += (size_t)sprintf(names + at, "function_number_%d", i) + 1; }
    *(uint32_t *)(b + 0x10000) = 1; *(uint32_t *)(b + 0x10004) = (uint32_t)big[k].imports + 1;
    int64_t tags[] = {4, 0x10000, 5, 0x80000, 10, (int64_t)at + 1, 6, 0x20000, 7, (int64_t)r0, 8, (int64_t)count * 24, 0, 0};
    memcpy(b + data, tags, sizeof tags);
    struct rela *r = (void *)(b + r0);
    for (int i = 0; i < big[k].relative; i++) r[i] = (struct rela){data + 0x1000 + (size_t)i % 700000 * 8, 1027, i};
    for (int i = 0; i < big[k].imports; i++) r[i] = (struct rela){data + 0x1000 + (size_t)i * 8, ((uint64_t)(i + 1) << 32) | 1026, 0};
    printf("load %d MB of code, %d relative, %d missing imports: %.0f us\n", big[k].text, big[k].relative, big[k].imports, load_time(b, n, 9));
    free(b);
  }
  // What a load is made of, for 32 MB.
  size_t much = 32 << 20;
  uint32_t *from = malloc(much); memset(from, 1, much);
  double copy[9], scan[9], flush[9]; volatile int hits = 0;
  for (int i = 0; i < 9; i++) {
    double a = now(); uint32_t *to = mmap(0, much, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0); memcpy(to, from, much);
    double b = now(); int n = 0; for (size_t k = 0; k < much / 4; k++) n += (to[k] & ~31u) == 0xd53bd040u; hits += n;
    double d = now(); sys_icache_invalidate(to, much); double e = now();
    copy[i] = b - a; scan[i] = d - b; flush[i] = e - d; munmap(to, much);
  }
  qsort(copy, 9, 8, by); qsort(scan, 9, 8, by); qsort(flush, 9, 8, by);
  printf("32 MB: copy to new pages %.0f us, scan %.0f us, instruction cache %.0f us\n", copy[4] / 1e3, scan[4] / 1e3, flush[4] / 1e3);
  struct code c = executable(16384);
  uint32_t *f = c.at;
  c.at += 2; f[0] = 0xd53bd040; f[1] = 0xd65f03c0;
  thread_pointer(&c, f);
  mprotect(f, 16384, PROT_READ | PROT_EXEC);
  sys_icache_invalidate(f, 16384);
  if (from_library(register_leaf)) { printf("leaf didn't load\n"); return; }
  uint64_t (*volatile thunk)(void *) = (uint64_t(*)(void *))registered[0].function;
  uint64_t (*volatile plain)(void) = leaf, (*volatile moved)(void) = (uint64_t(*)(void))f, (*volatile bare)(void) = plain_read;
  enum { N = 20000000 };
  uint64_t sink = 0;
  for (int round = 0; round < 3; round++) {
    double a = now(); for (int i = 0; i < N; i++) sink += bare();
    double b = now(); for (int i = 0; i < N; i++) sink += moved();
    double d = now(); for (int i = 0; i < N; i++) sink += plain();
    double e = now(); for (int i = 0; i < N; i++) sink += thunk((void *)FAKE);
    double g = now();
    printf("ns a call: thread pointer moved %.2f, one instruction %.2f; native through its entry %.2f, plain %.2f\n", (d - b) / N, (b - a) / N, (g - e) / N, (e - d) / N);
  }
  if (sink == 1) printf("\n");
}

int main(int n, char **a) {
  close(mkstemp(path));
  snprintf(second, sizeof second, "%s.b", path);
  setvbuf(stdout, 0, _IOLBF, 0);
  int r = 2;
  if (n > 1 && !strcmp(a[1], "cases")) r = run_cases();
  else if (n > 1 && !strcmp(a[1], "abi")) { if (!getenv("LOUD")) freopen("/dev/null", "w", stderr); setup(); r = abi(); }
  else if (n > 3 && !strcmp(a[1], "fuzz")) r = fuzz(strtoull(a[2], 0, 10), atoi(a[3]), a + 4, n - 4);
  else if (n > 1 && !strcmp(a[1], "perf")) { freopen("/dev/null", "w", stderr); setup(); perf(a + 2, n - 2); r = 0; }
  unlink(path);
  unlink(second);
  return r != 0;
}
