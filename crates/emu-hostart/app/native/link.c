// PROOF for simee#5573, not for merging. The libraries a library needs, whose symbol is whose, and Android's dl
// functions. The system's own libraries are bionic.c, whatever their names.
#if defined(__APPLE__) && defined(__aarch64__)
static uint64_t loads;
static struct library platform = {.name = "the system"}; // what dlopen answers for one of these
static int of_platform(const char *name) {
  static const char *const names[] = {"libc.so", "libm.so", "libdl.so", "liblog.so", "libandroid.so", "libz.so", "libjnigraphics.so", "libEGL.so", "libGLESv1_CM.so", "libGLESv2.so", "libGLESv3.so",
    "libvulkan.so", "libOpenSLES.so", "libaaudio.so", "libmediandk.so", "libcamera2ndk.so", "libnativewindow.so", "libsync.so"};
  for (size_t i = 0; i < sizeof names / sizeof *names; i++) if (!strcmp(name, names[i])) return 1;
  return 0;
}

// The symbols a library gives to others, by name: found[hash] is a symbol, next[symbol] another with that hash.
static uint32_t name_hash(const char *name) { uint32_t h = 5381; for (const uint8_t *p = (void *)name; *p; p++) h = h * 33 + *p; return h; }
static void index_names(struct library *l) {
  l->index = calloc(2ull * l->count, 4);
  uint32_t *next = l->index + l->count;
  for (uint32_t i = 1; i < l->count; i++) {
    const struct sym *y = &l->syms[i];
    int hidden = (y->other & 3) == 1 || (y->other & 3) == 2;
    if (!y->shndx || y->shndx >= 0xff00 || !(y->info >> 4) || hidden || y->name >= l->d[STRSZ] || y->value > l->mapped) continue;
    uint32_t h = name_hash(l->strings + y->name) % l->count;
    next[i] = l->index[h];
    l->index[h] = i;
  }
}
static const struct sym *own_symbol(struct library *l, const char *name, uint32_t hash) {
  for (uint32_t i = l->index[hash % l->count]; i; i = l->index[l->count + i]) if (!strcmp(l->strings + l->syms[i].name, name)) return &l->syms[i];
  return 0;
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
static uint64_t defined_by(struct library **all, int n, const char *name, struct library **where, const struct sym **symbol) {
  uint32_t h = name_hash(name);
  for (int i = 0; i < n; i++) {
    const struct sym *y = own_symbol(all[i], name, h);
    if (!y) continue;
    if (where) *where = all[i];
    if (symbol) *symbol = y;
    return (uint64_t)all[i]->base + y->value;
  }
  return 0;
}
static struct library *scope[GROUP]; // what is being loaded, with `loading` held
static int scope_n;
static uint64_t defined(const char *name, struct library **where, const struct sym **symbol) { return defined_by(scope, scope_n, name, where, symbol); }
static uint64_t defined_below(struct library *l, const char *name) {
  struct library *all[GROUP];
  return defined_by(all, group(l, all), name, 0, 0);
}

static struct library *mapped(const char *given, char *why) {
  char path[PATH_MAX], was[256];
  if (!realpath(given, path)) NO("%.200s: can't open it", given);
  for (struct library *l = libraries; l; l = l->next) if (!strcmp(l->path, path)) return l;
  struct library *l = map_elf(path, why);
  if (!l) return 0;
  l->next = libraries;
  libraries = l;
  loads++;
  index_names(l);
  if (!variables_of(l, why)) return 0;
  for (int i = 0; i < l->needed; i++) {
    if (of_platform(l->need[i])) continue;
    // Beside the one that needs it; one with that name elsewhere is the same library, as on Android.
    for (struct library *x = libraries; x; x = x->next) if (!strcmp(x->name, l->need[i])) l->needs[i] = x;
    if (l->needs[i]) continue;
    char beside[PATH_MAX + 256];
    snprintf(beside, sizeof beside, "%.*s%.250s", (int)(strrchr(path, '/') + 1 - path), path, l->need[i]);
    if (access(beside, F_OK)) NO("library \"%.100s\" not found: needed by %.100s", l->need[i], l->name);
    if (!(l->needs[i] = mapped(beside, why))) { snprintf(was, sizeof was, "%s", why); snprintf(why, 256, "%.80s: %.160s", l->need[i], was); return 0; }
  }
  return l;
}
static int linked(struct library *l, char *why) {
  if (l->linked) return 1;
  l->linked = 1;
  for (int i = 0; i < l->needed; i++) if (l->needs[i] && !linked(l->needs[i], why)) return 0;
  return relocate(l, why);
}
static void constructed(struct library *l) {
  static char *none[1];
  if (l->constructed) return;
  l->constructed = 1;
  for (int i = 0; i < l->needed; i++) if (l->needs[i]) constructed(l->needs[i]);
  for (int i = 0; i < l->init_n; i++) if ((uint64_t)l->init[i] + 1 > 1) l->init[i](0, none, none);
}
// A library with all it needs, ready but for its constructors. With `loading` held.
static struct library *load_elf(const char *path, char *why) {
  struct library *before = libraries, *l = mapped(path, why);
  if (l && !l->linked) {
    scope_n = group(l, scope);
    if (!linked(l, why)) l = 0;
    scope_n = 0;
  }
  if (!l) while (libraries != before) { // part of a group is no use to anyone
    struct library *half = libraries;
    libraries = half->next;
    if (half->tls_slot) module_n--;
    unload(half);
  }
  else for (struct library *x = libraries; x != before; x = x->next) {
    SAY("%s: %d libraries needed, %d relocations, %d imports answered, %d missing, %d reads of the thread pointer moved", x->name, x->needed, x->relocations, x->bound, x->missing_n, x->reads);
    for (int i = 0; i < x->missing_n; i++) SAY("%s: missing %s", x->name, x->missing[i]);
  }
  return l;
}
static struct library *load_group(const char *path, char *why) {
  pthread_mutex_lock(&loading);
  struct library *l = load_elf(path, why);
  if (l) constructed(l);
  pthread_mutex_unlock(&loading);
  return l;
}

// For Java: as ART does, a library starts once, for one class loader. `loading` is not held while its JNI_OnLoad runs,
// which may wait for another thread that loads another library; a thread that asks for this one waits for its end, but
// the one that runs it goes on.
enum { NOT_STARTED, STARTING, STARTED, FAILED };
static pthread_mutex_t starting = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t started = PTHREAD_COND_INITIALIZER;
static void bind_exports(struct guest_env *, struct library *); // jnivar.c
static void load_for(env e, const char *path, object loader, char *why) {
  struct library *l = load_group(path, why), *all[GROUP];
  if (!l) return;
  object own = JNI(e, 21, object, object)(e, loader);
  pthread_mutex_lock(&starting);
  int first = l->started == NOT_STARTED;
  if (first) { l->started = STARTING; l->starter = pthread_self(); l->loader = own; }
  else if (!JNI(e, 24, uint8_t, object, object)(e, l->loader, loader)) snprintf(why, 256, "another class loader already loaded it");
  else {
    while (l->started == STARTING && !pthread_equal(l->starter, pthread_self())) pthread_cond_wait(&started, &starting);
    if (l->started == FAILED) snprintf(why, 256, "its JNI_OnLoad failed before");
  }
  pthread_mutex_unlock(&starting);
  if (!first) { if (own) JNI(e, 22, void, object)(e, own); return; }

  struct guest_env *g = guest(e, l);
  g->starting = 1;
  bind_exports(g, l);
  int32_t (*on_load)(void *, void *) = 0;
  for (int i = 0, n = group(l, all); i < n && !on_load; i++) on_load = all[i]->on_load; // ART asks dlsym, which looks below too
  int32_t version = on_load ? on_load(l->vm, 0) : 0x10006;
  g->starting = 0;
  int failed = EXCEPTION_CHECK(e)(e) || version < 0x10001;
  if (failed) snprintf(why, 256, "JNI_OnLoad failed: it answered %d or threw", version);
  else SAY("%s: loaded, JNI version 0x%x", l->name, (unsigned)version);
  pthread_mutex_lock(&starting);
  l->started = failed ? FAILED : STARTED;
  pthread_cond_broadcast(&started);
  pthread_mutex_unlock(&starting);
}

static int g_dl_iterate_phdr(int (*each)(struct g_phdr_info *, size_t, void *), void *data) {
  int r = 0;
  pthread_mutex_lock(&loading);
  for (struct library *l = libraries; l && !r; l = l->next) {
    struct g_phdr_info i = {(uint64_t)l->base, l->path, l->ph, (uint16_t)l->phn, loads, 0, l->tls_slot ? (size_t)(l->tls_slot / 8 + SLOTS + 1) : 0, 0};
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
  const struct sym *syms = l->syms;
  uint64_t at = (uint64_t)address - (uint64_t)l->base;
  for (uint32_t i = 1; i < l->count; i++) {
    if (!syms[i].shndx || (syms[i].info & 15) == 6 || at < syms[i].value || at >= syms[i].value + syms[i].size || syms[i].name >= l->d[STRSZ]) continue;
    info->dli_sname = l->strings + syms[i].name;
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
    for (struct library *x = libraries; !l && !r && x; x = x->next) r = (void *)defined_below(x, name);
  } else if (!(r = (void *)defined_below(l, name))) r = bionic(name);
  if (!r) snprintf(dl_said, sizeof dl_said, "undefined symbol: %s", name);
  return r;
}
static int g_dlclose(void *l) { return 0; } // nothing is unloaded, as with a library Android keeps
#endif
