// PROOF for simee#5573, not for merging. A library's own thread-local variables (PT_TLS): each thread's copy is made
// at its first use there, and the code asks for their place through descriptors (TLSDESC, the only form Android uses).
#if defined(__APPLE__) && defined(__aarch64__)
// Module n's copy is in tp[-SLOTS + n].
static struct { const uint8_t *image; uint64_t filled, size, align; } modules[SLOTS - 1];
static _Atomic int module_n;
struct variable { int64_t slot, offset; }; // the slot in bytes from the thread pointer
static void variables_make(uint64_t *tp) {
  for (int i = 0; i < module_n; i++) {
    if (tp[i - SLOTS]) continue;
    void *copy = 0;
    if (posix_memalign(&copy, modules[i].align < 16 ? 16 : modules[i].align, modules[i].size)) { SAY("no memory for thread-local variables"); _exit(97); }
    memcpy(copy, modules[i].image, modules[i].filled);
    memset((uint8_t *)copy + modules[i].filled, 0, modules[i].size - modules[i].filled);
    tp[i - SLOTS] = (uint64_t)copy;
  }
}
static void variables_free(uint64_t *tp) { for (int i = 0; i < module_n; i++) free((void *)tp[i - SLOTS]); }
static int variables_of(struct library *l, char *why) {
  for (int i = 0; i < l->phn; i++) {
    const struct phdr *p = &l->ph[i];
    if (p->type != 7 || !p->memsz) continue;
    if (module_n == SLOTS - 1) NO("more than %d libraries have thread-local variables", SLOTS - 1);
    if (p->vaddr > l->mapped || p->memsz > l->mapped - p->vaddr || p->filesz > p->memsz || (p->align & (p->align - 1)) || p->align > PAGE) NO("its thread-local variables are out of bounds");
    modules[module_n].image = l->base + p->vaddr;
    modules[module_n].filled = p->filesz;
    modules[module_n].size = p->memsz;
    modules[module_n].align = p->align;
    l->tls_slot = 8 * (int64_t)(module_n++ - SLOTS);
  }
  return 1;
}
static void *variable(struct library *l, const struct sym *y, const char *name, int64_t addend) {
  struct library *of = l;
  if (y && y->info >> 4) defined(name, &of, &y);
  if (!of->tls_slot || (y && (!y->shndx || (y->info & 15) != 6))) return 0;
  if (y) addend += (int64_t)y->value;
  struct variable *v = malloc(sizeof *v);
  *v = (struct variable){of->tls_slot, addend};
  return v;
}
// Given the descriptor in x0, answers the variable's distance from the thread pointer; every other register is kept.
static void variable_code(struct code *c) {
  uint32_t *start = variable_address = c->at;
  word(c, 0xa9bf0be1u);                                     // stp x1, x2, [sp, #-16]!
  word(c, 0xf9400401u);                                     // ldr x1, [x0, #8]
  word(c, 0xd53bd062u);                                     // mrs x2, TPIDRRO_EL0
  word(c, 0x927df042u);                                     // and x2, x2, #~7
  word(c, 0xf9400042u | (uint32_t)tls_key << 10);           // ldr x2, [x2, #key * 8]
  uint32_t *none = c->at; word(c, 0);                       // cbz x2, slow
  word(c, 0xf9400021u);                                     // ldr x1, [x1]
  word(c, 0xf8616841u);                                     // ldr x1, [x2, x1]
  uint32_t *none_yet = c->at; word(c, 0);                   // cbz x1, slow
  word(c, 0xcb020021u);                                     // sub x1, x1, x2
  word(c, 0xf9400400u);                                     // ldr x0, [x0, #8]
  word(c, 0xf9400400u);                                     // ldr x0, [x0, #8]
  word(c, 0x8b010000u);                                     // add x0, x0, x1
  word(c, 0xa8c10be1u);                                     // ldp x1, x2, [sp], #16
  word(c, 0xd65f03c0u);                                     // ret
  *none = 0xb4000002u | (uint32_t)(c->at - none) << 5;
  *none_yet = 0xb4000001u | (uint32_t)(c->at - none_yet) << 5;
  word(c, 0xa8c10be1u);                                     // ldp x1, x2, [sp], #16
  word(c, 0xf81f0ffeu);                                     // str x30, [sp, #-16]!
  address(c, 30, (void *)tls_slow);
  word(c, 0xd63f03c0u);                                     // blr x30
  word(c, 0xf84107feu);                                     // ldr x30, [sp], #16
  word(c, branch(c->at, start));
}
#endif
