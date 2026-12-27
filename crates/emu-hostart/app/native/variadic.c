// PROOF for simee#5573, not for merging. Android's variable arguments, which Apple passes differently: on arm64
// Android they come in registers first and then on the stack, and a va_list is a structure that says where.
#if defined(__APPLE__) && defined(__aarch64__)
typedef __uint128_t quad; // Android's long double, which is IEEE's 128-bit one. Apple's is a double.
struct arguments { uint8_t *stack, *ints, *floats; int32_t ints_at, floats_at; };
// What a call brought. A handler puts its answer in both results: which one the caller reads is up to its type.
struct registers { uint64_t x[8]; quad q[8]; int64_t result; union { double d; float f; } real; };
typedef void handler(struct registers *, uint8_t *stack, uint64_t which);

// x16 is the handler, x17 its last argument.
__attribute__((naked, used)) static void variadic(void) {
  __asm__("stp x29, x30, [sp, #-224]!\n mov x29, sp\n stp x0, x1, [sp, #16]\n stp x2, x3, [sp, #32]\n stp x4, x5, [sp, #48]\n"
          "stp x6, x7, [sp, #64]\n stp q0, q1, [sp, #80]\n stp q2, q3, [sp, #112]\n stp q4, q5, [sp, #144]\n stp q6, q7, [sp, #176]\n"
          "stp xzr, xzr, [sp, #208]\n add x0, sp, #16\n add x1, sp, #224\n mov x2, x17\n blr x16\n"
          "ldr x0, [sp, #208]\n ldr d0, [sp, #216]\n ldp x29, x30, [sp], #224\n ret\n");
}
#define VARIADIC(name) \
  static handler name##_with; \
  __attribute__((naked)) static void name(void) { \
    __asm__("adrp x16, %c0@PAGE\n add x16, x16, %c0@PAGEOFF\n b %c1\n" :: "i"(name##_with), "i"(variadic)); \
  } \
  static void name##_with(struct registers *r, uint8_t *stack, uint64_t which)

// The arguments after the first `fixed` of a call, which are integers or pointers.
static struct arguments after(struct registers *r, uint8_t *stack, int fixed) {
  return (struct arguments){stack, (uint8_t *)&r->x[8], (uint8_t *)&r->q[8], -8 * (8 - fixed), -128};
}
static uint64_t next_int(struct arguments *a) {
  uint8_t *p = a->ints_at < 0 ? a->ints + a->ints_at : a->stack;
  if (a->ints_at < 0) a->ints_at += 8; else a->stack += 8;
  return *(uint64_t *)p;
}
static double next_double(struct arguments *a) {
  uint8_t *p = a->floats_at < 0 ? a->floats + a->floats_at : a->stack;
  if (a->floats_at < 0) a->floats_at += 16; else a->stack += 8;
  return *(double *)p;
}
static quad next_quad(struct arguments *a) {
  if (a->floats_at >= 0) a->stack = (uint8_t *)(((uintptr_t)a->stack + 15) & ~15ull);
  uint8_t *p = a->floats_at < 0 ? a->floats + a->floats_at : a->stack;
  if (a->floats_at < 0) a->floats_at += 16; else a->stack += 16;
  return *(quad *)p;
}
#endif
