// simee's Compose inspector agent: counts, per composable, how often its restart group started
// and how often it skipped, inside a running app, with no change to the app.
//
// It is a JVMTI agent that ART loads into the app (`cmd activity attach-agent <process>
// <this.so>=<command>,<file>`). It puts a breakpoint on the first instruction of the Compose
// runtime's `startRestartGroup(int)` and `skipToGroupEnd()` (in `ComposerImpl`, or from Compose
// 1.13 in `GapComposer` and `LinkComposer`). The Compose compiler makes every restartable
// composable call the first on entry and the second when it skips its body, so the caller's
// frame names the composable. Nothing is rewritten: ART runs just those two methods in its
// interpreter while the breakpoints are set.
//
// A composable lambda is different: `ComposableLambdaImpl.invoke` starts the group and then
// calls the lambda, so the caller's frame is the same for every lambda. For those the agent
// reads the frame's receiver and its `_block` (the lambda object), counts by the lambda's class,
// and learns the lambda's body method from the stack of the next event that happens inside it.
//
// Commands (each is one attach; ART calls Agent_OnAttach again for an agent already loaded):
//   start,<file>  set the breakpoints (first time), zero the counts, start the window
//   read,<file>   write the counts so far to <file>; counting goes on
//   stop,<file>   write the counts, clear the breakpoints and stop counting
// `start` takes three more fields for an app whose Compose runtime R8 renamed:
//   start,<file>,<composer class signature>,<startRestartGroup's name>,<skipToGroupEnd's name>
// <file> is written through java.io.FileOutputStream as <file>.tmp and renamed, so a reader never
// sees half a report. sim-guest's `compose_inspector.rs` documents and parses the format.
//
// Freestanding on purpose: no libc, no NDK headers, no imports. It talks to the runtime only
// through the JVMTI and JNI function tables, whose slot numbers are fixed by their
// specifications (JVMTI 1.2 "Function Index"; JNI "Interface Function Table"). That lets any
// clang with an AArch64 or x86-64 ELF backend plus any ld.lld build it, with no sysroot.
//
// Every global is zero-initialized on purpose (no .data section; the defaults are filled in at
// the first attach). With a .data section this library's .bss began mid-page after it, and the
// guest's loader (API 36, 4 KiB pages, a 16 KiB-aligned library) left the rest of that file page
// as it was on disk: "zeroed" globals held symbol-table bytes and the first use of one crashed
// the app.

typedef signed char jbyte;
typedef int jint;
typedef long long jlong;
typedef jlong jlocation;
typedef unsigned char jboolean;
typedef void *jobject;
typedef jobject jclass;
typedef jobject jthread;
typedef jobject jstring;
typedef jobject jbyteArray;
typedef void *jmethodID;
typedef void *jfieldID;
typedef unsigned long usize;

typedef void *const *JavaVM;   // -> JNIInvokeInterface
typedef void *const *JNIEnv;   // -> JNINativeInterface
typedef void *const *jvmtiEnv; // -> jvmtiInterface_1

#define JNI_VERSION_1_6 0x00010006
#define JVMTI_VERSION_1_2 0x30010200
#define ART_TI_VERSION_1_2 0x70010200 // ART's kArtTiVersion: JVMTI 1.2 with the ART bit set
#define JVMTI_ENABLE 1
#define JVMTI_DISABLE 0
#define JVMTI_EVENT_BREAKPOINT 62
#define JVMTI_ERROR_DUPLICATE 66

// JVMTI functions are numbered from 1; slot n-1 of the table holds function n.
#define TI(env, n, type) ((type)(*(env))[(n) - 1])
// JNI functions are numbered from 0.
#define NI(env, n, type) ((type)(*(env))[(n)])

// jvmtiCapabilities is 128 bits of one-bit fields; these are the ones asked for.
typedef struct {
  unsigned int bits[4];
} caps_t;
#define CAP_TAG_OBJECTS (1u << 0)
#define CAP_GET_SOURCE_FILE_NAME (1u << 11)
#define CAP_GET_LINE_NUMBERS (1u << 12)
#define CAP_ACCESS_LOCAL_VARIABLES (1u << 14)
#define CAP_GENERATE_BREAKPOINT_EVENTS (1u << 19)

typedef struct {
  jlocation start_location;
  jint line_number;
} line_entry_t;

typedef struct {
  jmethodID method;
  jlocation location;
} frame_t;

// ---- JVMTI calls -------------------------------------------------------------------------------

static jint ti_set_event_mode(jvmtiEnv *e, jint mode, jint event) {
  return TI(e, 2, jint (*)(jvmtiEnv *, jint, jint, jthread, ...))(e, mode, event, (jthread)0);
}
static jint ti_frame_location(jvmtiEnv *e, jthread t, jint depth, jmethodID *m, jlocation *l) {
  return TI(e, 19, jint (*)(jvmtiEnv *, jthread, jint, jmethodID *, jlocation *))(e, t, depth, m, l);
}
static jint ti_set_breakpoint(jvmtiEnv *e, jmethodID m, jlocation l) {
  return TI(e, 38, jint (*)(jvmtiEnv *, jmethodID, jlocation))(e, m, l);
}
static jint ti_clear_breakpoint(jvmtiEnv *e, jmethodID m, jlocation l) {
  return TI(e, 39, jint (*)(jvmtiEnv *, jmethodID, jlocation))(e, m, l);
}
static jint ti_allocate(jvmtiEnv *e, jlong size, unsigned char **out) {
  return TI(e, 46, jint (*)(jvmtiEnv *, jlong, unsigned char **))(e, size, out);
}
static void ti_free(jvmtiEnv *e, void *p) {
  if (p) TI(e, 47, jint (*)(jvmtiEnv *, unsigned char *))(e, (unsigned char *)p);
}
static jint ti_class_signature(jvmtiEnv *e, jclass c, char **sig) {
  return TI(e, 48, jint (*)(jvmtiEnv *, jclass, char **, char **))(e, c, sig, (char **)0);
}
static jint ti_source_file(jvmtiEnv *e, jclass c, char **name) {
  return TI(e, 50, jint (*)(jvmtiEnv *, jclass, char **))(e, c, name);
}
static jint ti_class_methods(jvmtiEnv *e, jclass c, jint *n, jmethodID **methods) {
  return TI(e, 52, jint (*)(jvmtiEnv *, jclass, jint *, jmethodID **))(e, c, n, methods);
}
static jint ti_method_name(jvmtiEnv *e, jmethodID m, char **name, char **sig) {
  return TI(e, 64, jint (*)(jvmtiEnv *, jmethodID, char **, char **, char **))(e, m, name, sig, (char **)0);
}
static jint ti_method_class(jvmtiEnv *e, jmethodID m, jclass *c) {
  return TI(e, 65, jint (*)(jvmtiEnv *, jmethodID, jclass *))(e, m, c);
}
static jint ti_line_table(jvmtiEnv *e, jmethodID m, jint *n, line_entry_t **table) {
  return TI(e, 70, jint (*)(jvmtiEnv *, jmethodID, jint *, line_entry_t **))(e, m, n, table);
}
static jint ti_method_location(jvmtiEnv *e, jmethodID m, jlocation *start, jlocation *end) {
  return TI(e, 71, jint (*)(jvmtiEnv *, jmethodID, jlocation *, jlocation *))(e, m, start, end);
}
static jint ti_loaded_classes(jvmtiEnv *e, jint *n, jclass **classes) {
  return TI(e, 78, jint (*)(jvmtiEnv *, jint *, jclass **))(e, n, classes);
}
static jint ti_stack_trace(jvmtiEnv *e, jthread t, jint max, frame_t *frames, jint *count) {
  return TI(e, 104, jint (*)(jvmtiEnv *, jthread, jint, jint, frame_t *, jint *))(e, t, 0, max, frames, count);
}
static jint ti_get_tag(jvmtiEnv *e, jobject o, jlong *tag) {
  return TI(e, 106, jint (*)(jvmtiEnv *, jobject, jlong *))(e, o, tag);
}
static jint ti_set_tag(jvmtiEnv *e, jobject o, jlong tag) {
  return TI(e, 107, jint (*)(jvmtiEnv *, jobject, jlong))(e, o, tag);
}
static jint ti_set_callbacks(jvmtiEnv *e, void *const *callbacks, jint size) {
  return TI(e, 122, jint (*)(jvmtiEnv *, void *const *, jint))(e, callbacks, size);
}
static jint ti_time(jvmtiEnv *e, jlong *nanos) {
  return TI(e, 139, jint (*)(jvmtiEnv *, jlong *))(e, nanos);
}
static jint ti_potential_caps(jvmtiEnv *e, caps_t *caps) {
  return TI(e, 140, jint (*)(jvmtiEnv *, caps_t *))(e, caps);
}
static jint ti_add_caps(jvmtiEnv *e, const caps_t *caps) {
  return TI(e, 142, jint (*)(jvmtiEnv *, const caps_t *))(e, caps);
}
static jint ti_local_instance(jvmtiEnv *e, jthread t, jint depth, jobject *out) {
  return TI(e, 155, jint (*)(jvmtiEnv *, jthread, jint, jobject *))(e, t, depth, out);
}

// ---- JNI calls ---------------------------------------------------------------------------------

static jclass ni_find_class(JNIEnv *e, const char *name) {
  return NI(e, 6, jclass (*)(JNIEnv *, const char *))(e, name);
}
static void ni_exception_clear(JNIEnv *e) { NI(e, 17, void (*)(JNIEnv *))(e); }
static jboolean ni_exception_check(JNIEnv *e) { return NI(e, 228, jboolean (*)(JNIEnv *))(e); }
static jobject ni_global(JNIEnv *e, jobject o) { return NI(e, 21, jobject (*)(JNIEnv *, jobject))(e, o); }
static void ni_delete_local(JNIEnv *e, jobject o) {
  if (o) NI(e, 23, void (*)(JNIEnv *, jobject))(e, o);
}
static jclass ni_object_class(JNIEnv *e, jobject o) { return NI(e, 31, jclass (*)(JNIEnv *, jobject))(e, o); }
static jmethodID ni_method(JNIEnv *e, jclass c, const char *name, const char *sig) {
  return NI(e, 33, jmethodID (*)(JNIEnv *, jclass, const char *, const char *))(e, c, name, sig);
}
static jfieldID ni_field(JNIEnv *e, jclass c, const char *name, const char *sig) {
  return NI(e, 94, jfieldID (*)(JNIEnv *, jclass, const char *, const char *))(e, c, name, sig);
}
static jobject ni_object_field(JNIEnv *e, jobject o, jfieldID f) {
  return NI(e, 95, jobject (*)(JNIEnv *, jobject, jfieldID))(e, o, f);
}
static jstring ni_string(JNIEnv *e, const char *s) {
  return NI(e, 167, jstring (*)(JNIEnv *, const char *))(e, s);
}
static jbyteArray ni_byte_array(JNIEnv *e, jint n) {
  return NI(e, 176, jbyteArray (*)(JNIEnv *, jint))(e, n);
}
static void ni_set_bytes(JNIEnv *e, jbyteArray a, jint n, const jbyte *bytes) {
  NI(e, 208, void (*)(JNIEnv *, jbyteArray, jint, jint, const jbyte *))(e, a, 0, n, bytes);
}
#define NI_NEW_OBJECT(e) NI(e, 28, jobject (*)(JNIEnv *, jclass, jmethodID, ...))
#define NI_CALL_VOID(e) NI(e, 61, void (*)(JNIEnv *, jobject, jmethodID, ...))
#define NI_CALL_BOOLEAN(e) NI(e, 37, jboolean (*)(JNIEnv *, jobject, jmethodID, ...))

// ---- no libc -----------------------------------------------------------------------------------

__attribute__((visibility("hidden"))) void *memset(void *dst, int c, usize n) {
  volatile unsigned char *d = (volatile unsigned char *)dst;
  while (n--) *d++ = (unsigned char)c;
  return dst;
}
__attribute__((visibility("hidden"))) void *memcpy(void *dst, const void *src, usize n) {
  volatile unsigned char *d = (volatile unsigned char *)dst;
  const unsigned char *s = (const unsigned char *)src;
  while (n--) *d++ = *s++;
  return dst;
}

static usize str_len(const char *s) {
  usize n = 0;
  while (s[n]) n++;
  return n;
}
static int str_eq(const char *a, const char *b) {
  while (*a && *a == *b) a++, b++;
  return *a == *b;
}
static int starts_with(const char *s, const char *prefix) {
  while (*prefix)
    if (*s++ != *prefix++) return 0;
  return 1;
}
static int contains(const char *s, const char *needle) {
  for (; *s; s++)
    if (starts_with(s, needle)) return 1;
  return 0;
}
static void set_name(char *out, usize cap, const char *value) {
  usize n = str_len(value);
  if (n >= cap) n = cap - 1;
  memcpy(out, value, n);
  out[n] = 0;
}

// ---- state -------------------------------------------------------------------------------------

#define SLOTS 16384 // a power of two; the table never fills past 3/4
#define MAX_TARGETS 16
#define MAX_LAMBDAS 4096
#define MAX_LAMBDA_INVOKES 64
#define LINK_FRAMES 64
#define LINK_TRIES 8
#define LAMBDA_IMPL "Landroidx/compose/runtime/internal/ComposableLambdaImpl;"

// One counted composable. `key` is the composable's method, or for a composable lambda the
// lambda class's tag. The two can't share one number space: a debuggable runtime's method ids
// are small indices, not pointers.
typedef struct {
  usize key; // 0 = empty
  int is_lambda;
  jlong starts;
  jlong skips;
} slot_t;

typedef struct {
  jmethodID method;
  jlocation location;
  int is_skip;
  int set; // its breakpoint is set
} target_t;

// One composable lambda class, tagged with its index + 1.
typedef struct {
  jclass cls;     // a global reference
  jmethodID body; // the method holding the lambda's code, once learned
  int linked;     // the body was found, or looked for LINK_TRIES times
  int tries;
} lambda_t;

static jvmtiEnv *g_ti;
static slot_t g_slots[SLOTS];
static int g_used;
static jlong g_dropped;
static target_t g_targets[MAX_TARGETS];
static int g_target_count;
static lambda_t g_lambdas[MAX_LAMBDAS];
static int g_lambda_count;
static jmethodID g_lambda_invokes[MAX_LAMBDA_INVOKES]; // ComposableLambdaImpl's invoke overloads
static int g_lambda_invoke_count;
static jfieldID g_block_field; // ComposableLambdaImpl._block; null: lambdas are not told apart
static int g_can_read_frames;
static jlong g_pending;     // the tag of a lambda that started and whose body is not known yet
static jlong g_unresolved;  // lambda starts whose lambda could not be read
static jlong g_callback_ns; // time spent in on_breakpoint in this window
static jlong g_events;
static int g_caps;
static int g_best_effort;
static int g_armed;
static jlong g_window_start;
static volatile char g_lock;
static char g_runtime[200];
// What to look for (the defaults, or the names R8 gave them).
static char g_class_prefix[200];
static char g_start_name[64];
static char g_skip_name[64];
static int g_exact_class;
static char g_path[512];

static void lock(void) {
  while (__atomic_test_and_set(&g_lock, __ATOMIC_ACQUIRE)) {
  }
}
static void unlock(void) { __atomic_clear(&g_lock, __ATOMIC_RELEASE); }

static slot_t *slot_for(usize key, int is_lambda) {
  usize h = key * 2 + (usize)is_lambda;
  h ^= h >> 17;
  h *= 0x9E3779B97F4A7C15ul;
  h ^= h >> 29;
  for (usize i = 0; i < SLOTS; i++) {
    slot_t *s = &g_slots[(h + i) & (SLOTS - 1)];
    if (s->key == key && s->is_lambda == is_lambda) return s;
    if (!s->key) {
      if (g_used >= SLOTS / 4 * 3) return 0;
      s->key = key;
      s->is_lambda = is_lambda;
      g_used++;
      return s;
    }
  }
  return 0;
}

static int is_lambda_invoke(jmethodID method) {
  for (int i = 0; i < g_lambda_invoke_count; i++)
    if (g_lambda_invokes[i] == method) return 1;
  return 0;
}

// The tag of the lambda class behind the ComposableLambdaImpl.invoke frame at `depth`, giving
// the class a tag the first time it is seen. 0 when it can't be read.
static jlong lambda_tag(jvmtiEnv *ti, JNIEnv *jni, jthread thread, jint depth) {
  jobject impl = 0;
  jlong tag = 0;
  if (ti_local_instance(ti, thread, depth, &impl) != 0 || !impl) return 0;
  jobject block = ni_object_field(jni, impl, g_block_field);
  if (block) {
    jclass cls = ni_object_class(jni, block);
    if (cls && ti_get_tag(ti, cls, &tag) == 0 && tag == 0) {
      lock();
      if (g_lambda_count < MAX_LAMBDAS) {
        jclass kept = ni_global(jni, cls);
        if (kept && ti_set_tag(ti, cls, g_lambda_count + 1) == 0) {
          g_lambdas[g_lambda_count].cls = kept;
          g_lambdas[g_lambda_count].body = 0;
          g_lambdas[g_lambda_count].linked = 0;
          g_lambdas[g_lambda_count].tries = 0;
          tag = ++g_lambda_count;
        }
      }
      unlock();
    }
    ni_delete_local(jni, cls);
  }
  ni_delete_local(jni, block);
  ni_delete_local(jni, impl);
  return tag;
}

static jlong method_class_tag(jvmtiEnv *ti, JNIEnv *jni, jmethodID method) {
  jclass cls = 0;
  jlong tag = 0;
  if (ti_method_class(ti, method, &cls) == 0 && cls) ti_get_tag(ti, cls, &tag);
  ni_delete_local(jni, cls);
  return tag;
}

// The event after a lambda's start happens inside the lambda's body when the body calls a
// composable or skips. Its stack then has, from the top: the hooked method, ..., the body, the
// lambda class's own `invoke` frames (a desugared lambda's class only forwards to a static
// method that holds the body; an ordinary lambda class's `invoke` is the body), and
// ComposableLambdaImpl.invoke. Finds the body for the pending lambda there. A lambda whose body
// calls no restartable composable and never skips is never seen this way; after LINK_TRIES events
// it is left named by its class.
static void link_pending(jvmtiEnv *ti, JNIEnv *jni, jthread thread) {
  jlong pending = g_pending;
  g_pending = 0;
  lambda_t *lambda = &g_lambdas[pending - 1];
  frame_t frames[LINK_FRAMES];
  jint count = 0;
  if (++lambda->tries >= LINK_TRIES) lambda->linked = 1;
  if (ti_stack_trace(ti, thread, LINK_FRAMES, frames, &count) != 0) return;
  for (jint i = 2; i < count; i++) {
    if (!is_lambda_invoke(frames[i].method)) continue;
    if (lambda_tag(ti, jni, thread, i) != pending) continue; // a lambda nested in ours, or unrelated
    jint j = i - 1;
    jmethodID in_class = 0;
    while (j >= 1 && method_class_tag(ti, jni, frames[j].method) == pending) in_class = frames[j--].method;
    char *sig = 0;
    int forwards = ti_class_signature(ti, lambda->cls, &sig) == 0 && sig &&
                   (contains(sig, "$$ExternalSyntheticLambda") || contains(sig, "$$Lambda"));
    ti_free(ti, sig);
    // frames[0] is the hooked method; frames[1] is a composable called from the body, or the body
    // itself when it skipped. A forwarding class's body is the frame under its `invoke`.
    if (forwards) {
      if (j >= 1 && in_class) lambda->body = frames[j].method;
    } else {
      lambda->body = in_class;
    }
    lambda->linked = 1;
    return;
  }
}

// The breakpoint event. `method` is the hooked runtime method; frame 1 is the composable.
static void on_breakpoint(jvmtiEnv *ti, JNIEnv *jni, jthread thread, jmethodID method, jlocation location) {
  (void)location;
  jlong t0 = 0, t1 = 0;
  ti_time(ti, &t0);
  int is_skip = -1;
  for (int i = 0; i < g_target_count; i++) {
    if (g_targets[i].method == method) {
      is_skip = g_targets[i].is_skip;
      break;
    }
  }
  if (is_skip < 0) return;
  jmethodID caller = 0;
  jlocation at = 0;
  if (ti_frame_location(ti, thread, 1, &caller, &at) != 0 || !caller) return;
  usize key = (usize)caller;
  int unresolved = 0, is_lambda = 0;
  if (g_pending) link_pending(ti, jni, thread);
  if (!is_skip && is_lambda_invoke(caller)) {
    jlong tag = g_block_field ? lambda_tag(ti, jni, thread, 1) : 0;
    if (tag) {
      key = (usize)tag;
      is_lambda = 1;
      if (!g_lambdas[tag - 1].linked) g_pending = tag;
    } else {
      unresolved = 1;
    }
    if (ni_exception_check(jni)) ni_exception_clear(jni);
  }
  ti_time(ti, &t1);
  lock();
  slot_t *s = slot_for(key, is_lambda);
  if (s) {
    if (is_skip) {
      s->skips++;
    } else {
      s->starts++;
    }
  } else {
    g_dropped++;
  }
  g_events++;
  g_unresolved += unresolved;
  g_callback_ns += t1 - t0;
  unlock();
}

// ---- report ------------------------------------------------------------------------------------

typedef struct {
  char *data;
  usize len;
  usize cap;
} out_t;

static void put(out_t *o, const char *s) {
  while (*s && o->len + 1 < o->cap) o->data[o->len++] = *s++;
}
// Text from the app (names, files): spaces and control bytes would break the line format.
static void put_word(out_t *o, const char *s, usize max) {
  if (!s || !*s) {
    put(o, "-");
    return;
  }
  for (usize i = 0; s[i] && i < max && o->len + 1 < o->cap; i++) {
    unsigned char c = (unsigned char)s[i];
    o->data[o->len++] = (c <= ' ' || c == 0x7f) ? '_' : (char)c;
  }
}
static void put_num(out_t *o, jlong v) {
  char tmp[24];
  int n = 0;
  if (v < 0) {
    put(o, "-");
    v = -v;
  }
  do {
    tmp[n++] = (char)('0' + v % 10);
    v /= 10;
  } while (v);
  while (n && o->len + 1 < o->cap) o->data[o->len++] = tmp[--n];
}

static int write_file(JNIEnv *jni, const char *path, const out_t *o) {
  char tmp_path[520];
  usize n = str_len(path);
  if (n + 5 > sizeof tmp_path) return 0;
  memcpy(tmp_path, path, n);
  memcpy(tmp_path + n, ".tmp", 5);
  int ok = 0;
  jclass stream_class = ni_find_class(jni, "java/io/FileOutputStream");
  jclass file_class = ni_find_class(jni, "java/io/File");
  if (stream_class && file_class) {
    jmethodID open = ni_method(jni, stream_class, "<init>", "(Ljava/lang/String;)V");
    jmethodID write = ni_method(jni, stream_class, "write", "([B)V");
    jmethodID close = ni_method(jni, stream_class, "close", "()V");
    jmethodID new_file = ni_method(jni, file_class, "<init>", "(Ljava/lang/String;)V");
    jmethodID rename = ni_method(jni, file_class, "renameTo", "(Ljava/io/File;)Z");
    jstring tmp_name = ni_string(jni, tmp_path);
    jstring final_name = ni_string(jni, path);
    jbyteArray bytes = ni_byte_array(jni, (jint)o->len);
    if (open && write && close && new_file && rename && tmp_name && final_name && bytes) {
      ni_set_bytes(jni, bytes, (jint)o->len, (const jbyte *)o->data);
      jobject stream = NI_NEW_OBJECT(jni)(jni, stream_class, open, tmp_name);
      if (stream && !ni_exception_check(jni)) {
        NI_CALL_VOID(jni)(jni, stream, write, bytes);
        NI_CALL_VOID(jni)(jni, stream, close);
        if (!ni_exception_check(jni)) {
          jobject from = NI_NEW_OBJECT(jni)(jni, file_class, new_file, tmp_name);
          jobject to = NI_NEW_OBJECT(jni)(jni, file_class, new_file, final_name);
          if (from && to) ok = NI_CALL_BOOLEAN(jni)(jni, from, rename, to) != 0;
          ni_delete_local(jni, from);
          ni_delete_local(jni, to);
        }
      }
      ni_delete_local(jni, stream);
    }
    ni_delete_local(jni, tmp_name);
    ni_delete_local(jni, final_name);
    ni_delete_local(jni, bytes);
  }
  ni_delete_local(jni, stream_class);
  ni_delete_local(jni, file_class);
  if (ni_exception_check(jni)) {
    ni_exception_clear(jni);
    ok = 0;
  }
  return ok;
}

#define HEADER "simee-compose-inspector 1\n"

static int report_error(JNIEnv *jni, const char *path, const char *message, jlong code) {
  char buf[512];
  out_t o = {buf, 0, sizeof buf};
  put(&o, HEADER "status error ");
  put(&o, message);
  if (code) {
    put(&o, " (jvmti error ");
    put_num(&o, code);
    put(&o, ")");
  }
  put(&o, "\nend\n");
  write_file(jni, path, &o);
  return 0; // the attach itself succeeded; the host reads the reason from the file
}

static void put_header(out_t *o) {
  put(o, HEADER "status ok\nruntime ");
  put_word(o, g_runtime, sizeof g_runtime);
  put(o, g_best_effort ? "\nenv best_effort" : "\nenv full");
  put(o, g_block_field ? "\nlambdas by_class" : "\nlambdas merged");
  put(o, "\n");
}

// The line of a method's first instruction: where the function is declared, for the code the
// Compose compiler emits (its first call is startRestartGroup, on the declaration's line).
static jint first_line(jvmtiEnv *ti, jmethodID method) {
  jint line = 0, lines = 0;
  line_entry_t *table = 0;
  if (ti_line_table(ti, method, &lines, &table) == 0 && table && lines > 0) {
    jlocation at = table[0].start_location;
    line = table[0].line_number;
    for (jint i = 1; i < lines; i++) {
      if (table[i].start_location < at) {
        at = table[i].start_location;
        line = table[i].line_number;
      }
    }
  }
  ti_free(ti, table);
  return line;
}

// node <fn|lambda> <starts> <skips> <line> <class signature> <method> <method signature> <file>
static void put_node(jvmtiEnv *ti, JNIEnv *jni, out_t *o, const slot_t *s) {
  char *name = 0, *sig = 0, *class_sig = 0, *file = 0;
  jclass owner = 0;
  jint line = 0;
  int is_lambda = s->is_lambda;
  jmethodID method = is_lambda ? g_lambdas[s->key - 1].body : (jmethodID)s->key;
  if (method) {
    ti_method_name(ti, method, &name, &sig);
    line = first_line(ti, method);
    if (ti_method_class(ti, method, &owner) == 0 && owner) {
      ti_class_signature(ti, owner, &class_sig);
      ti_source_file(ti, owner, &file);
    }
  } else {
    // A lambda whose body was never seen: all that is known is its class.
    jclass cls = g_lambdas[s->key - 1].cls;
    ti_class_signature(ti, cls, &class_sig);
    ti_source_file(ti, cls, &file);
  }
  put(o, is_lambda ? "node lambda " : "node fn ");
  put_num(o, s->starts);
  put(o, " ");
  put_num(o, s->skips);
  put(o, " ");
  put_num(o, line);
  put(o, " ");
  put_word(o, class_sig, 300);
  put(o, " ");
  put_word(o, name, 200);
  put(o, " ");
  put_word(o, sig, 300);
  put(o, " ");
  put_word(o, file, 100);
  put(o, "\n");
  ti_free(ti, name);
  ti_free(ti, sig);
  ti_free(ti, class_sig);
  ti_free(ti, file);
  ni_delete_local(jni, owner);
}

static int report(jvmtiEnv *ti, JNIEnv *jni, const char *path) {
  jlong now = 0;
  ti_time(ti, &now);
  // A copy of the live rows, taken under the lock; names are looked up outside it.
  lock();
  int count = g_used;
  jlong dropped = g_dropped, unresolved = g_unresolved, callback_ns = g_callback_ns, events = g_events;
  unlock();
  unsigned char *rows_mem = 0, *text = 0;
  usize cap = (usize)count * 1024 + 1024;
  if (ti_allocate(ti, (jlong)(sizeof(slot_t) * (usize)(count + 1)), &rows_mem) != 0 ||
      ti_allocate(ti, (jlong)cap, &text) != 0) {
    ti_free(ti, rows_mem);
    return report_error(jni, path, "out of memory", 0);
  }
  slot_t *rows = (slot_t *)rows_mem;
  int n = 0;
  lock();
  for (int i = 0; i < SLOTS && n < count; i++)
    if (g_slots[i].key) rows[n++] = g_slots[i];
  unlock();
  // A lambda's skips were counted under its body method (the caller of skipToGroupEnd); its
  // starts under its class. Fold the body's row into the lambda's.
  for (int l = 0; l < n; l++) {
    if (!rows[l].is_lambda) continue;
    jmethodID body = g_lambdas[rows[l].key - 1].body;
    if (!body) continue;
    for (int m = 0; m < n; m++) {
      if (rows[m].is_lambda || rows[m].key != (usize)body) continue;
      rows[l].starts += rows[m].starts;
      rows[l].skips += rows[m].skips;
      rows[m].starts = rows[m].skips = 0;
    }
  }

  out_t o = {(char *)text, 0, cap};
  put_header(&o);
  put(&o, "window_ns ");
  put_num(&o, now - g_window_start);
  put(&o, "\nevents ");
  put_num(&o, events);
  put(&o, "\ncallback_ns ");
  put_num(&o, callback_ns);
  put(&o, "\ndropped ");
  put_num(&o, dropped);
  put(&o, "\nlambda_unresolved ");
  put_num(&o, unresolved);
  put(&o, "\n");
  for (int i = 0; i < n; i++)
    if (rows[i].starts || rows[i].skips) put_node(ti, jni, &o, &rows[i]);
  put(&o, "end\n");
  write_file(jni, path, &o);
  ti_free(ti, rows_mem);
  ti_free(ti, text);
  return 0;
}

// ---- finding the Compose runtime ---------------------------------------------------------------

// Adds `cls`'s restart-group methods that have code as breakpoint targets. Returns how many are
// new.
static int add_targets(jvmtiEnv *ti, jclass cls) {
  jint count = 0;
  jmethodID *methods = 0;
  int added = 0;
  if (ti_class_methods(ti, cls, &count, &methods) != 0 || !methods) return 0;
  // Only a composer: the slot reader and writer have a `skipToGroupEnd` of their own.
  int is_composer = 0;
  for (jint i = 0; i < count && !is_composer; i++) {
    char *name = 0, *sig = 0;
    if (ti_method_name(ti, methods[i], &name, &sig) == 0 && name && sig)
      is_composer = str_eq(name, g_start_name) && starts_with(sig, "(I)");
    ti_free(ti, name);
    ti_free(ti, sig);
  }
  for (jint i = 0; is_composer && i < count && g_target_count < MAX_TARGETS; i++) {
    char *name = 0, *sig = 0;
    if (ti_method_name(ti, methods[i], &name, &sig) == 0 && name && sig) {
      int is_start = str_eq(name, g_start_name) && starts_with(sig, "(I)");
      int is_skip = str_eq(name, g_skip_name) && str_eq(sig, "()V");
      jlocation start = -1, end = -1;
      int known = 0;
      for (int t = 0; t < g_target_count; t++) known |= g_targets[t].method == methods[i];
      // An abstract method (the interface's declaration, InternalComposer's) has no code and so
      // no location to break on: ART reports -1.
      if ((is_start || is_skip) && !known && ti_method_location(ti, methods[i], &start, &end) == 0 && start >= 0 &&
          end >= start) {
        target_t *t = &g_targets[g_target_count++];
        t->method = methods[i];
        t->location = start;
        t->is_skip = is_skip;
        t->set = 0;
        added++;
      }
    }
    ti_free(ti, name);
    ti_free(ti, sig);
  }
  ti_free(ti, methods);
  return added;
}

// Remembers ComposableLambdaImpl's `invoke` overloads and its `_block` field.
static void find_lambda_impl(jvmtiEnv *ti, JNIEnv *jni, jclass cls) {
  jint count = 0;
  jmethodID *methods = 0;
  if (g_lambda_invoke_count) return;
  if (ti_class_methods(ti, cls, &count, &methods) != 0 || !methods) return;
  for (jint i = 0; i < count && g_lambda_invoke_count < MAX_LAMBDA_INVOKES; i++) {
    char *name = 0;
    if (ti_method_name(ti, methods[i], &name, (char **)0) == 0 && name && str_eq(name, "invoke"))
      g_lambda_invokes[g_lambda_invoke_count++] = methods[i];
    ti_free(ti, name);
  }
  ti_free(ti, methods);
  if (g_can_read_frames) {
    g_block_field = ni_field(jni, cls, "_block", "Ljava/lang/Object;");
    if (ni_exception_check(jni)) {
      ni_exception_clear(jni);
      g_block_field = 0;
    }
  }
}

// Finds the loaded Compose runtime classes that carry code for the two methods: `ComposerImpl`
// up to Compose 1.12, `GapComposer` and `LinkComposer` from 1.13. Called on every start, since a
// composer class the app had not loaded at the last start may be loaded now. Returns the number
// of targets.
static int find_targets(jvmtiEnv *ti, JNIEnv *jni) {
  jint count = 0;
  jclass *classes = 0;
  if (ti_loaded_classes(ti, &count, &classes) != 0 || !classes) return g_target_count;
  for (jint i = 0; i < count; i++) {
    char *sig = 0;
    if (ti_class_signature(ti, classes[i], &sig) == 0 && sig) {
      if (str_eq(sig, LAMBDA_IMPL)) find_lambda_impl(ti, jni, classes[i]);
      if ((g_exact_class ? str_eq(sig, g_class_prefix) : starts_with(sig, g_class_prefix)) &&
          add_targets(ti, classes[i]) > 0) {
        usize have = str_len(g_runtime), n = str_len(sig);
        if (have + n + 2 < sizeof g_runtime) {
          if (have) g_runtime[have++] = ',';
          memcpy(g_runtime + have, sig, n + 1);
        }
      }
    }
    ti_free(ti, sig);
    ni_delete_local(jni, classes[i]);
  }
  ti_free(ti, classes);
  return g_target_count;
}

// ---- commands ----------------------------------------------------------------------------------

static int arm(jvmtiEnv *ti, JNIEnv *jni, const char *path) {
  jint err;
  if (!g_caps) {
    caps_t potential = {{0, 0, 0, 0}};
    ti_potential_caps(ti, &potential);
    if (!(potential.bits[0] & CAP_GENERATE_BREAKPOINT_EVENTS))
      return report_error(jni, path, "this runtime gives agents no breakpoints", 0);
    unsigned int optional =
        CAP_GET_SOURCE_FILE_NAME | CAP_GET_LINE_NUMBERS | CAP_TAG_OBJECTS | CAP_ACCESS_LOCAL_VARIABLES;
    caps_t wanted = {{CAP_GENERATE_BREAKPOINT_EVENTS | (potential.bits[0] & optional), 0, 0, 0}};
    err = ti_add_caps(ti, &wanted);
    if (err) return report_error(jni, path, "could not get the breakpoint capability", err);
    g_can_read_frames = (wanted.bits[0] & CAP_TAG_OBJECTS) && (wanted.bits[0] & CAP_ACCESS_LOCAL_VARIABLES);
    void *callbacks[13] = {0};
    callbacks[JVMTI_EVENT_BREAKPOINT - 50] = (void *)on_breakpoint;
    err = ti_set_callbacks(ti, callbacks, (jint)sizeof callbacks);
    if (err) return report_error(jni, path, "could not set the event callbacks", err);
    g_caps = 1;
  }
  if (find_targets(ti, jni) == 0)
    return report_error(jni, path, "no Compose runtime found: no loaded androidx.compose.runtime class has startRestartGroup", 0);
  for (int i = 0; i < g_target_count; i++) {
    if (g_targets[i].set) continue;
    err = ti_set_breakpoint(ti, g_targets[i].method, g_targets[i].location);
    if (err && err != JVMTI_ERROR_DUPLICATE) return report_error(jni, path, "could not set a breakpoint", err);
    g_targets[i].set = 1;
  }
  if (!g_armed) {
    err = ti_set_event_mode(ti, JVMTI_ENABLE, JVMTI_EVENT_BREAKPOINT);
    if (err) return report_error(jni, path, "could not enable breakpoint events", err);
    g_armed = 1;
  }
  lock();
  memset(g_slots, 0, sizeof g_slots);
  g_used = 0;
  g_dropped = 0;
  g_unresolved = 0;
  g_callback_ns = 0;
  g_events = 0;
  unlock();
  ti_time(ti, &g_window_start);
  char buf[700];
  out_t o = {buf, 0, sizeof buf};
  put_header(&o);
  put(&o, "end\n");
  write_file(jni, path, &o);
  return 0;
}

static void disarm(jvmtiEnv *ti) {
  if (!g_armed) return;
  ti_set_event_mode(ti, JVMTI_DISABLE, JVMTI_EVENT_BREAKPOINT);
  for (int i = 0; i < g_target_count; i++) {
    if (g_targets[i].set) ti_clear_breakpoint(ti, g_targets[i].method, g_targets[i].location);
    g_targets[i].set = 0;
  }
  g_armed = 0;
  g_pending = 0;
}

// Copies the field at `p` (up to a comma or the end) into `out`; returns where it stopped.
static const char *take_field(const char *p, char *out, usize cap) {
  usize n = 0;
  while (*p && *p != ',') {
    if (n + 1 < cap) out[n++] = *p;
    p++;
  }
  out[n] = 0;
  return p;
}

__attribute__((visibility("default"))) jint Agent_OnAttach(JavaVM *vm, char *options, void *reserved) {
  (void)reserved;
  JNIEnv *jni = 0;
  jint (*get_env)(JavaVM *, void **, jint) = (jint (*)(JavaVM *, void **, jint))(*vm)[6];
  if (get_env(vm, (void **)&jni, JNI_VERSION_1_6) != 0 || !jni) return 1;
  if (!options) return 1;
  // <command>,<file>[,<class signature>,<start method>,<skip method>]
  const char *p = options;
  while (*p && *p != ',') p++;
  if (*p != ',' || !p[1]) return 1;
  p = take_field(p + 1, g_path, sizeof g_path);
  if (!g_start_name[0]) {
    set_name(g_class_prefix, sizeof g_class_prefix, "Landroidx/compose/runtime/");
    set_name(g_start_name, sizeof g_start_name, "startRestartGroup");
    set_name(g_skip_name, sizeof g_skip_name, "skipToGroupEnd");
  }
  if (*p == ',') {
    p = take_field(p + 1, g_class_prefix, sizeof g_class_prefix);
    if (*p == ',') p = take_field(p + 1, g_start_name, sizeof g_start_name);
    if (*p == ',') p = take_field(p + 1, g_skip_name, sizeof g_skip_name);
    g_exact_class = 1;
  }
  // A debuggable app's runtime gives a full JVMTI 1.2 environment. A non-debuggable one (an app
  // on a userdebug image whose zygote started with persist.debug.dalvik.vm.jdwp.enabled=1) gives
  // only ART's best-effort environment, which is asked for by its own version number.
  if (!g_ti && (get_env(vm, (void **)&g_ti, JVMTI_VERSION_1_2) != 0 || !g_ti)) {
    g_ti = 0;
    if (get_env(vm, (void **)&g_ti, ART_TI_VERSION_1_2) != 0 || !g_ti) {
      g_ti = 0;
      return report_error(jni, g_path, "the runtime gave no JVMTI environment", 0);
    }
    g_best_effort = 1;
  }
  if (starts_with(options, "start,")) return arm(g_ti, jni, g_path);
  if (starts_with(options, "read,")) {
    if (!g_armed) return report_error(jni, g_path, "not started", 0);
    return report(g_ti, jni, g_path);
  }
  if (starts_with(options, "stop,")) {
    if (!g_armed) return report_error(jni, g_path, "not started", 0);
    report(g_ti, jni, g_path);
    disarm(g_ti);
    return 0;
  }
  return report_error(jni, g_path, "unknown command", 0);
}

// ART also loads agents at startup (`-agentpath`); this one only attaches.
__attribute__((visibility("default"))) jint Agent_OnLoad(JavaVM *vm, char *options, void *reserved) {
  (void)vm;
  (void)options;
  (void)reserved;
  return 0;
}
