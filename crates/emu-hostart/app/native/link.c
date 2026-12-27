// PROOF for simee#5573, not for merging. The libraries a library needs, whose symbol is whose, and Android's dl
// functions. The system's own libraries are bionic.c, whatever their names.
#if defined(__APPLE__) && defined(__aarch64__)
static struct library *libraries;
static pthread_mutex_t loading = PTHREAD_RECURSIVE_MUTEX_INITIALIZER; // as Android's: held while constructors run
static uint64_t loads;
static struct library platform = {.name = "the system"}; // what dlopen answers for one of these
static int of_platform(const char *name) {
  static const char *const names[] = {"libc.so", "libm.so", "libdl.so", "liblog.so", "libandroid.so", "libz.so", "libjnigraphics.so", "libEGL.so", "libGLESv1_CM.so", "libGLESv2.so", "libGLESv3.so",
    "libvulkan.so", "libOpenSLES.so", "libaaudio.so", "libmediandk.so", "libcamera2ndk.so", "libnativewindow.so", "libsync.so"};
  for (size_t i = 0; i < sizeof names / sizeof *names; i++) if (!strcmp(name, names[i])) return 1;
  return 0;
}

// A symbol a library defines, by its GNU hash table.
static const struct sym *own_symbol(struct library *l, const char *name) {
  const struct sym *syms = (void *)(l->base + l->d[SYMTAB]);
  const char *names = (char *)l->base + l->d[STRTAB];
  if (!l->hash) return 0;
  const uint32_t *t = (void *)(l->base + l->hash), buckets = t[0], first = t[1], bloom = t[2];
  const uint32_t *bucket = t + 4 + bloom * 2, *chain = bucket + buckets, *end = (void *)(l->base + l->mapped);
  uint32_t h = 5381;
  for (const uint8_t *p = (void *)name; *p; p++) h = h * 33 + *p;
  uint64_t filter = ((uint64_t *)(t + 4))[h / 64 % bloom];
  if (!(filter >> (h % 64) & 1) || !(filter >> ((h >> t[3]) % 64) & 1)) return 0;
  for (uint32_t i = bucket[h % buckets]; i >= first && chain + (i - first) < end; i++) {
    uint32_t c = chain[i - first];
    if ((c | 1) == (h | 1) && syms[i].shndx && syms[i].name < l->d[STRSZ] && !strcmp(names + syms[i].name, name)) return &syms[i];
    if (c & 1) break;
  }
  return 0;
}
static int hash_fits(struct library *l) {
  if (!l->hash) return 1;
  if (l->hash % 8 || l->hash > l->mapped || l->mapped - l->hash < 16) return 0;
  const uint32_t *t = (void *)(l->base + l->hash);
  return t[0] && t[2] && t[3] < 32 && 16 + 8ull * t[2] + 4ull * t[0] <= l->mapped - l->hash;
}
static uint32_t symbol_count(struct library *l) {
  if (!l->hash) return 0;
  const uint32_t *t = (void *)(l->base + l->hash), *bucket = t + 4 + t[2] * 2, *chain = bucket + t[0], *end = (void *)(l->base + l->mapped);
  uint32_t last = 0;
  for (uint32_t i = 0; i < t[0]; i++) if (bucket[i] > last) last = bucket[i];
  if (last < t[1]) return t[1];
  while (chain + (last - t[1]) < end && !(chain[last - t[1]] & 1)) last++;
  uint64_t room = (l->mapped - l->d[SYMTAB]) / sizeof(struct sym);
  return last + 1 < room ? last + 1 : (uint32_t)room;
}
// A library and all it needs, nearest first.
#define GROUP 256
static int group(struct library *l, struct library **out) {
  int n = 0;
  out[n++] = l;
  for (int i = 0; i < n; i++) for (int k = 0; k < out[i]->needed; k++) {
    struct library *x = out[i]->needs[k];
    for (int j = 0; x && j < n; j++) if (out[j] == x) x = 0;
    if (x && n < GROUP) out[n++] = x;
  }
  return n;
}
static uint64_t defined(struct library *from, const char *name, struct library **where, const struct sym **symbol) {
  struct library *all[GROUP];
  int n = group(from, all);
  for (int i = 0; i < n; i++) {
    const struct sym *y = own_symbol(all[i], name);
    if (!y) continue;
    if (where) *where = all[i];
    if (symbol) *symbol = y;
    return (uint64_t)all[i]->base + y->value;
  }
  return 0;
}

static struct library *mapped(const char *given, char *why) {
  char path[PATH_MAX];
  if (!realpath(given, path)) NO("%s: can't open it", given);
  for (struct library *l = libraries; l; l = l->next) if (!strcmp(l->path, path)) return l;
  struct library *l = load_elf(path, why);
  if (!l) { char was[256]; snprintf(was, sizeof was, "%s", why); snprintf(why, 256, "%.100s: %.140s", path, was); return 0; }
  if (!hash_fits(l)) NO("%s: its table of names is out of bounds", l->name);
  if (!variables_of(l, why)) return 0;
  l->next = libraries;
  libraries = l;
  loads++;
  for (int i = 0; i < l->needed; i++) {
    if (of_platform(l->need[i])) continue;
    // Beside the one that needs it; one with that name elsewhere is the same library, as on Android.
    for (struct library *x = libraries; x; x = x->next) if (!strcmp(x->name, l->need[i])) l->needs[i] = x;
    if (l->needs[i]) continue;
    char beside[1024];
    snprintf(beside, sizeof beside, "%.*s%s", (int)(strrchr(path, '/') ? strrchr(path, '/') + 1 - path : 0), path, l->need[i]);
    if (access(beside, F_OK)) NO("library \"%s\" not found: needed by %s", l->need[i], path);
    if (!(l->needs[i] = mapped(beside, why))) return 0;
  }
  return l;
}
static int relocated(struct library *l, char *why) {
  if (l->state) return 1;
  l->state = 1;
  for (int i = 0; i < l->needed; i++) if (l->needs[i] && !relocated(l->needs[i], why)) return 0;
  return relocate_elf(l, why);
}
static void constructed(struct library *l) {
  if (l->state == 2) return;
  l->state = 2;
  for (int i = 0; i < l->needed; i++) if (l->needs[i]) constructed(l->needs[i]);
  for (int i = 0; i < l->init_n; i++) if ((uint64_t)l->init[i] + 1 > 1) l->init[i](0, 0, 0);
}
static struct library *load_group(const char *path, char *why) {
  pthread_mutex_lock(&loading);
  struct library *before = libraries, *outer = root, *l = mapped(path, why);
  if (l) {
    root = l;
    if (!relocated(l, why)) l = 0;
    root = outer;
  }
  if (l) constructed(l);
  else libraries = before; // half a group is no use to anyone
  pthread_mutex_unlock(&loading);
  return l;
}

static int g_dl_iterate_phdr(int (*each)(struct g_phdr_info *, size_t, void *), void *data) {
  int r = 0;
  pthread_mutex_lock(&loading);
  for (struct library *l = libraries; l && !r; l = l->next) {
    struct g_phdr_info i = {(uint64_t)l->base, l->path, l->ph, (uint16_t)l->ph_n, loads, 0, l->tls_slot ? (size_t)(l->tls_slot / 8 + SLOTS + 1) : 0, 0};
    r = each(&i, sizeof i, data);
  }
  pthread_mutex_unlock(&loading);
  return r;
}
static struct library *containing(const void *address) {
  for (struct library *l = libraries; l; l = l->next) if ((uint8_t *)address >= l->base && (uint8_t *)address < l->base + l->mapped) return l;
  return 0;
}
static int g_dladdr(const void *address, Dl_info *info) {
  struct library *l = containing(address);
  if (!l) return dladdr(address, info); // the same structure on both
  *info = (Dl_info){l->path, l->base, 0, 0};
  const struct sym *syms = (void *)(l->base + l->d[SYMTAB]);
  uint64_t at = (uint64_t)address - (uint64_t)l->base;
  for (uint32_t i = 1, n = symbol_count(l); i < n; i++) {
    if (!syms[i].shndx || (syms[i].info & 15) == 6 || at < syms[i].value || at >= syms[i].value + syms[i].size || syms[i].name >= l->d[STRSZ]) continue;
    info->dli_sname = (char *)l->base + l->d[STRTAB] + syms[i].name;
    info->dli_saddr = l->base + syms[i].value;
    break;
  }
  return 1;
}
static _Thread_local char dl_said[512], dl_given[512];
static char *g_dlerror(void) {
  if (!*dl_said) return 0;
  memcpy(dl_given, dl_said, sizeof dl_given);
  *dl_said = 0;
  return dl_given;
}
static void *g_dlopen(const char *name, int flags) {
  struct library *from = containing(__builtin_return_address(0));
  if (!name) return &platform;
  const char *base = strrchr(name, '/') ? strrchr(name, '/') + 1 : name;
  if (of_platform(base)) return &platform;
  char path[1024], why[256] = "";
  if (base != name || !from) snprintf(path, sizeof path, "%s", name);
  else snprintf(path, sizeof path, "%.*s%s", (int)(strrchr(from->path, '/') + 1 - from->path), from->path, name);
  struct library *l = 0;
  if (access(path, F_OK)) snprintf(why, sizeof why, "library \"%.200s\" not found", name);
  else if (flags & 4) { for (l = libraries; l && strcmp(l->path, path); l = l->next) {} }
  else l = load_group(path, why);
  if (!l) snprintf(dl_said, sizeof dl_said, "dlopen failed: %s", *why ? why : "it isn't loaded");
  return l;
}
static void *g_dlsym(struct library *l, const char *name) {
  void *r = 0;
  if (l == (void *)-1l) unsupported("dlsym", "RTLD_NEXT", -1);
  if (!l || l == &platform) {
    r = bionic(name);
    for (struct library *x = libraries; !l && !r && x; x = x->next) r = (void *)defined(x, name, 0, 0);
  } else if (!(r = (void *)defined(l, name, 0, 0))) r = bionic(name);
  if (!r) snprintf(dl_said, sizeof dl_said, "undefined symbol: %s", name);
  return r;
}
static int g_dlclose(void *l) { return 0; } // nothing is unloaded, as with a library Android keeps
#endif
