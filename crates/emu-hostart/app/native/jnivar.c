// PROOF for simee#5573, not for merging. JNI where Android and Apple pass arguments differently: the calls that take
// a method's arguments as `...` or a va_list, natives called with some on the stack, and narrow ones.
#if defined(__APPLE__) && defined(__aarch64__)
// --- What a method takes. The library named it in GetMethodID; for an id it got otherwise, Java is asked.
struct signature { void *id; struct signature *next; char kinds[]; };
static _Atomic(struct signature *) signatures[4096];
static _Atomic(struct signature *) *signature_list(void *id) { return &signatures[((uint64_t)id * 0x9e3779b97f4a7c15u) >> 52]; }
static void kinds_of(const char *signature, char *out) {
  for (const char *p = signature + 1; *p && *p != ')'; p++) {
    char k = *p;
    while (*p == '[') { k = 'L'; p++; }
    if (*p == 'L') while (*p && *p != ';') p++;
    *out++ = k;
  }
  *out = 0;
}
static const char *remember(void *id, const char *signature) {
  _Atomic(struct signature *) *list = signature_list(id);
  char kinds[260];
  if (strlen(signature) < sizeof kinds) kinds_of(signature, kinds);
  else { char *all = malloc(strlen(signature) + 1); kinds_of(signature, all); strlcpy(kinds, all, sizeof kinds); free(all); }
  struct signature *first = atomic_load(list);
  for (struct signature *s = first; s; s = s->next) if (s->id == id) { if (!strcmp(s->kinds, kinds)) return s->kinds; break; }
  struct signature *s = malloc(sizeof *s + strlen(kinds) + 1);
  s->id = id;
  strcpy(s->kinds, kinds);
  s->next = first;
  while (!atomic_compare_exchange_weak(list, &s->next, s)) {}
  return s->kinds;
}
static object ask(env e, const char *name, const char *signature, const int64_t *arguments) {
  void *id = JNI(e, 113, void *, object, const char *, const char *)(e, natives, name, signature);
  return id ? JNI(e, 116, object, object, void *, const int64_t *)(e, natives, id, arguments) : 0;
}
static const char *kinds_for(env e, object cls, void *id, int is_static) {
  for (struct signature *s = atomic_load(signature_list(id)); s; s = s->next) if (s->id == id) return s->kinds;
  int64_t method = (int64_t)JNI(e, 9, object, object, void *, uint8_t)(e, cls, id, (uint8_t)is_static);
  object text = method ? ask(e, "signatureOf", "(Ljava/lang/Object;)Ljava/lang/String;", &method) : 0;
  if (!text) die("a library", "a method by an id", "it did not get from GetMethodID");
  const char *c = GET_CHARS(e)(e, text, 0), *k = remember(id, c);
  RELEASE_CHARS(e)(e, text, c);
  JNI(e, 23, void, object)(e, text);
  JNI(e, 23, void, object)(e, (object)method);
  return k;
}
static void *get_method_id(struct guest_env *g, object cls, const char *name, const char *signature) {
  void *id = JNI(g->real, 33, void *, object, const char *, const char *)(g->real, cls, name, signature);
  if (id) remember(id, signature);
  return id;
}
static void *get_static_method_id(struct guest_env *g, object cls, const char *name, const char *signature) {
  void *id = JNI(g->real, 113, void *, object, const char *, const char *)(g->real, cls, name, signature);
  if (id) remember(id, signature);
  return id;
}

// --- Call<Type>Method and its relatives, with `...` or a va_list: the arguments go to the form that takes an array.
static void variable_call_with(struct registers *r, uint8_t *stack, uint64_t slot) {
  env e = ((struct guest_env *)r->x[0])->real;
  uint64_t base = slot < 34 ? 28 : slot < 64 ? 34 : slot < 114 ? 64 : 114, form = (slot - base) % 3, type = (slot - base) / 3;
  int fixed = base == 64 ? 4 : 3;
  void *id = (void *)r->x[fixed - 1];
  object cls = base == 34 ? JNI(e, 31, object, object)(e, (object)r->x[1]) : base == 64 ? (object)r->x[2] : (object)r->x[1];
  const char *k = kinds_for(e, cls, id, base == 114);
  if (base == 34) JNI(e, 23, void, object)(e, cls);
  struct arguments a = form ? *(struct arguments *)r->x[fixed] : after(r, stack, fixed);
  int64_t v[256];
  for (int i = 0; k[i]; i++) {
    if (k[i] == 'D') { double d = next_double(&a); memcpy(&v[i], &d, 8); }
    else if (k[i] == 'F') { float f = (float)next_double(&a); v[i] = 0; memcpy(&v[i], &f, 4); }
    else v[i] = (int64_t)next_int(&a);
  }
  uint64_t whole = slot - form + 2;
#define CALL(type) \
  (fixed == 4 ? ((type(*)(env, uint64_t, uint64_t, void *, int64_t *))(*e)[whole])(e, r->x[1], r->x[2], id, v) : ((type(*)(env, uint64_t, void *, int64_t *))(*e)[whole])(e, r->x[1], id, v))
  if (base != 28 && type == 7) r->real.f = CALL(float);
  else if (base != 28 && type == 8) r->real.d = CALL(double);
  else r->result = CALL(int64_t);
}
static void variable_call(struct code *c, int slot) {
  guest_table[slot] = c->at;
  address(c, 16, (void *)variable_call_with); address(c, 17, (void *)(uint64_t)slot); address(c, 15, (void *)variadic);
  word(c, 0xd61f01e0u); // br x15
}

// --- The JavaVM's functions.
static int32_t attach(void **vm, void **out, void *how, int slot) {
  void *real = 0;
  int32_t r = ((int32_t(*)(void *, void **, void *))(*(void ***)vm[1])[slot])(vm[1], &real, how);
  *out = r == 0 ? guest((env)real, vm[2]) : 0;
  return r;
}
static int32_t vm_attach(void **vm, void **out, void *how) { return attach(vm, out, how, 4); }
static int32_t vm_attach_daemon(void **vm, void **out, void *how) { return attach(vm, out, how, 7); }
static int32_t vm_detach(void **vm) { return ((int32_t(*)(void *))(*(void ***)vm[1])[5])(vm[1]); }

static void variable_table(struct code *c) {
  guest_table[33] = (void *)get_method_id;
  guest_table[113] = (void *)get_static_method_id;
  guest_vm_table[4] = (void *)vm_attach;
  guest_vm_table[5] = (void *)vm_detach;
  guest_vm_table[7] = (void *)vm_attach_daemon;
  // An argument narrower than a register: Apple's functions count on the caller to have extended it, and Android's
  // callers don't. Always the fourth.
  static const struct { int slot; uint32_t extend; } narrow[] = {{9, 0x53001c63}, {105, 0x53001c63}, {106, 0x13001c63}, {107, 0x53003c63}, {108, 0x13003c63},
    {155, 0x53001c63}, {156, 0x13001c63}, {157, 0x53003c63}, {158, 0x13003c63}};
  for (size_t i = 0; i < sizeof narrow / sizeof *narrow; i++) {
    void *plain = guest_table[narrow[i].slot];
    guest_table[narrow[i].slot] = c->at;
    word(c, narrow[i].extend);
    word(c, branch(c->at, plain));
  }
}

// --- A native with arguments on the stack. Apple puts each at its own size and alignment, Android each in eight bytes.
static void *stacked(struct code *c, struct library *l, const char *signature, int critical, void *function) {
  char kinds[260];
  if (strlen(signature) > 2000) die("a library", "a native whose signature is longer than 2000 characters,", signature);
  char all[2048];
  kinds_of(signature, all);
  if (strlcpy(kinds, all, sizeof kinds) >= sizeof kinds) die("a library", "a native with too many arguments,", signature);
  int ints = critical ? 0 : 2, floats = 0, n = 0;
  uint32_t from = 0;
  struct { uint32_t load, at; } moves[256];
  for (const char *k = kinds; *k; k++) {
    int real = *k == 'F' || *k == 'D';
    if (real ? floats++ < 8 : ints++ < 8) continue;
    uint32_t size = *k == 'Z' || *k == 'B' ? 1 : *k == 'C' || *k == 'S' ? 2 : *k == 'I' || *k == 'F' ? 4 : 8;
    // ldrb, ldrsb, ldrh, ldrsh, ldr w, ldr x: x15 from x29 and an offset counted in the size.
    uint32_t load = *k == 'Z' ? 0x394003afu : *k == 'B' ? 0x39c003afu : *k == 'C' ? 0x794003afu : *k == 'S' ? 0x79c003afu : size == 4 ? 0xb94003afu : 0xf94003afu;
    from = (from + size - 1) & ~(size - 1);
    moves[n].load = load | (16 + from) / size << 10;
    n++;
    from += size;
  }
  void *start = c->at;
  word(c, 0xa9bf7bfdu);                                         // stp x29, x30, [sp, #-16]!
  word(c, 0x910003fdu);                                         // mov x29, sp
  word(c, 0xd10003ffu | (uint32_t)((n * 8 + 15) & ~15) << 10);  // sub sp, sp, #room
  for (int i = 0; i < n; i++) { word(c, moves[i].load); word(c, 0xf90003efu | (uint32_t)i << 10); } // str x15, [sp, #i * 8]
  address(c, 16, function);
  address(c, 17, l);
  address(c, 15, critical ? function : (void *)enter);
  word(c, 0xd63f01e0u);                                         // blr x15
  word(c, 0x910003bfu);                                         // mov sp, x29
  word(c, 0xa8c17bfdu);                                         // ldp x29, x30, [sp], #16
  word(c, 0xd65f03c0u);                                         // ret
  return start;
}

// --- Natives found by their names, Java_package_Class_method: Android looks at the first call, this at loading.
static void bind_exports(struct guest_env *g, struct library *l) {
  env e = g->real;
  const struct sym *syms = l->syms;
  for (uint32_t i = 1; i < l->count; i++) {
    const char *name = syms[i].name < l->d[STRSZ] ? l->strings + syms[i].name : "";
    if (!syms[i].shndx || syms[i].value % 4 || runs(l->ph, l->phn, syms[i].value, 4) < 0 || strncmp(name, "Java_", 5)) continue;
    int64_t a[2] = {(int64_t)l->loader, (int64_t)JNI(e, 167, object, const char *)(e, name)};
    // Class, name, signature, and the number of the ArtMethod, as text.
    object found = ask(e, "exported", "(Ljava/lang/ClassLoader;Ljava/lang/String;)[Ljava/lang/Object;", a);
    if (EXCEPTION_CHECK(e)(e)) { JNI(e, 16, void)(e); EXCEPTION_CLEAR(e)(e); found = 0; }
    if (!found) { SAY("%s: no native method for %s", l->name, name); continue; }
    object at[4];
    for (int k = 0; k < 4; k++) at[k] = JNI(e, 173, object, object, int32_t)(e, found, k);
    const char *text[3];
    for (int k = 0; k < 3; k++) text[k] = GET_CHARS(e)(e, at[k + 1], 0);
    const uint32_t *art_method = (void *)strtoull(text[2], 0, 10);
    int critical = (art_method[1] & 0x00100000) && (art_method[1] & 0x100);
    struct code own = executable(PAGE), *c = &own; // one page each: a full version would share them
    uint32_t *first = c->at;
    method m = {text[0], text[1], l->base + syms[i].value};
    void *function = m.function;
    if (!in_registers(text[1], critical ? 0 : 2)) m.function = stacked(c, l, text[1], critical, function);
    else if (!critical) { m.function = first; address(c, 16, function); address(c, 17, l); address(c, 15, (void *)enter); word(c, 0xd61f01e0u); }
    mprotect(first, PAGE, PROT_READ | PROT_EXEC);
    sys_icache_invalidate(first, PAGE);
    if (!answer(e, at[0], &m, 1)) SAY("%s: %s was not taken", l->name, name);
    for (int k = 0; k < 3; k++) RELEASE_CHARS(e)(e, at[k + 1], text[k]);
    for (int k = 0; k < 4; k++) JNI(e, 23, void, object)(e, at[k]);
    JNI(e, 23, void, object)(e, found);
    JNI(e, 23, void, object)(e, (object)a[1]);
  }
}
#endif
