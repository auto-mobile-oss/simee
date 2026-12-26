// How a new process starts the device's graphics, and what each of its threads is told of them. dev.simee.soak.Start calls `start` on two
// threads at once, or on one. It is built without the NDK (build.sh), so what it needs of Android's headers stands here.
//
// What it looks for: Android's Vulkan driver for this device may fill its list of extensions once for the whole process and without a lock.
// A thread that comes while another one fills it would see a short list, or one without VK_KHR_swapchain, and eglInitialize fails without that.
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>

long write(int, const void *, size_t);
int vsnprintf(char *, size_t, const char *, va_list);
void *dlopen(const char *, int);
void *dlsym(void *, const char *);
int usleep(unsigned);
struct timespec {
  int64_t tv_sec;
  long tv_nsec;
};
int clock_gettime(int, struct timespec *);

enum { ROOM = 256 << 10, MOST = 1024 };
enum { NOT_ASKED = -9999 };
// What Start.java reads with `get`, in this order.
enum Field { INSTANCE, DEVICES, COUNTED, COUNT, FILLED, GOT, SWAPCHAIN, EGL, EGL_ERROR, EGL_STEP, VULKAN_BEGAN, VULKAN_ENDED, EGL_BEGAN, EGL_ENDED, VULKAN_SUM, EGL_SUM, EGL_LENGTH, FIELDS };

struct Extension {
  char name[256];
  uint32_t version;
};

static struct Thread {
  int64_t field[FIELDS];
  struct Extension list[MOST];
  char text[ROOM];
  size_t at;
} threads[2];
static int ready;

// What goes wrong on purpose, on the first thread.
enum { SHORT_LIST = 1, NO_SWAPCHAIN, FAILED_EGL, WRONG_STRING, CRASH, SILENT };

static int64_t now(void) {
  struct timespec t;
  clock_gettime(7 /* CLOCK_BOOTTIME, Java's elapsedRealtimeNanos */, &t);
  return t.tv_sec * 1000000000 + t.tv_nsec;
}

// Whatever is there: a wrong string may be anything.
static void say(struct Thread *my, const char *what, const char *value) {
  static const char hex[] = "0123456789abcdef";
  size_t at = my->at;
  if (at > ROOM - 128) return;
  while (*what) my->text[at++] = *what++;
  my->text[at++] = '=';
  if (!value) value = "(null)";
  for (; *value && at < ROOM - 8; value++) {
    unsigned char c = (unsigned char)*value;
    if (c >= ' ' && c < 127 && c != '\\') {
      my->text[at++] = (char)c;
    } else {
      my->text[at++] = '\\';
      my->text[at++] = hex[c >> 4];
      my->text[at++] = hex[c & 15];
    }
  }
  my->text[at++] = '\n';
  my->at = at;
}

static void say_number(struct Thread *my, const char *what, const char *format, ...) {
  char text[64];
  va_list list;
  va_start(list, format);
  vsnprintf(text, sizeof text, format, list);
  va_end(list);
  say(my, what, text);
}

// Of what was said since `from`.
static int64_t length(const char *text) {
  int64_t n = 0;
  while (text && text[n]) n++;
  return n;
}

static int64_t sum(struct Thread *my, size_t from) {
  uint64_t hash = 0xcbf29ce484222325;
  for (; from < my->at; from++) hash = (hash ^ (unsigned char)my->text[from]) * 0x100000001b3;
  return (int64_t)(hash >> 2) + 1;
}

static int same(const char *a, const char *b) {
  while (*a && *a == *b) a++, b++;
  return *a == *b;
}

static struct {
  int (*create_instance)(const void *, const void *, void **);
  int (*devices)(void *, uint32_t *, void **);
  void (*properties)(void *, void *);
  int (*extensions)(void *, const char *, uint32_t *, struct Extension *);
} vk;

static struct {
  void *(*GetDisplay)(void *);
  unsigned (*Initialize)(void *, int *, int *);
  int (*GetError)(void);
  const char *(*QueryString)(void *, int);
  unsigned (*ChooseConfig)(void *, const int *, void **, int, int *);
  void *(*CreatePbufferSurface)(void *, void *, const int *);
  void *(*CreateContext)(void *, void *, void *, const int *);
  unsigned (*MakeCurrent)(void *, void *, void *, void *);
  const char *(*GetString)(unsigned);
  void (*ClearColor)(float, float, float, float);
  void (*Clear)(unsigned);
  void (*ReadPixels)(int, int, int, int, unsigned, unsigned, void *);
} egl;

// Before the threads begin, so that neither waits for the other's libraries. 0 if something isn't there.
__attribute__((visibility("default"))) int Java_dev_simee_soak_Start_load(void *env, void *class) {
  (void)env, (void)class;
  void *vulkan = dlopen("libvulkan.so", 2), *lib = dlopen("libEGL.so", 2), *gl = dlopen("libGLESv2.so", 2);
  if (!vulkan || !lib || !gl) return 0;
  vk.create_instance = dlsym(vulkan, "vkCreateInstance");
  vk.devices = dlsym(vulkan, "vkEnumeratePhysicalDevices");
  vk.properties = dlsym(vulkan, "vkGetPhysicalDeviceProperties");
  vk.extensions = dlsym(vulkan, "vkEnumerateDeviceExtensionProperties");
  egl.GetDisplay = dlsym(lib, "eglGetDisplay");
  egl.Initialize = dlsym(lib, "eglInitialize");
  egl.GetError = dlsym(lib, "eglGetError");
  egl.QueryString = dlsym(lib, "eglQueryString");
  egl.ChooseConfig = dlsym(lib, "eglChooseConfig");
  egl.CreatePbufferSurface = dlsym(lib, "eglCreatePbufferSurface");
  egl.CreateContext = dlsym(lib, "eglCreateContext");
  egl.MakeCurrent = dlsym(lib, "eglMakeCurrent");
  egl.GetString = dlsym(gl, "glGetString");
  egl.ClearColor = dlsym(gl, "glClearColor");
  egl.Clear = dlsym(gl, "glClear");
  egl.ReadPixels = dlsym(gl, "glReadPixels");
  for (void **f = (void **)&vk; f < (void **)(&vk + 1); f++) if (!*f) return 0;
  for (void **f = (void **)&egl; f < (void **)(&egl + 1); f++) if (!*f) return 0;
  return 1;
}

// An instance of its own, its devices, and the first one's extensions with both calls, as every user of Vulkan begins.
static void start_vulkan(struct Thread *my, int plant) {
  const struct {
    uint32_t type;
    const void *next;
    const char *name;
    uint32_t version;
    const char *engine;
    uint32_t engine_version, api;
  } app = {.name = "simee soak", .api = 1u << 22 | 1u << 12};
  const char *const with[] = {"VK_KHR_surface", "VK_KHR_android_surface"};
  const struct {
    uint32_t type;
    const void *next;
    uint32_t flags;
    const void *app;
    uint32_t layers;
    const char *const *layer;
    uint32_t extensions;
    const char *const *extension;
  } info = {.type = 1, .app = &app, .extensions = 2, .extension = with};
  size_t from = my->at;
  void *instance = 0, *device[8] = {0};
  my->field[VULKAN_BEGAN] = now();
  my->field[INSTANCE] = vk.create_instance(&info, 0, &instance);
  if (my->field[INSTANCE]) return;
  uint32_t devices = 8, count = 0;
  my->field[DEVICES] = vk.devices(instance, &devices, device);
  my->field[VULKAN_ENDED] = now();
  if (my->field[DEVICES] || !devices) {
    if (!my->field[DEVICES]) my->field[DEVICES] = NOT_ASKED;
    return;
  }
  my->field[COUNTED] = vk.extensions(device[0], 0, &count, 0);
  my->field[COUNT] = count;
  if (count > MOST) count = MOST;
  my->field[FILLED] = vk.extensions(device[0], 0, &count, my->list);
  if (plant == SHORT_LIST) count /= 2;
  my->field[GOT] = count;
  my->field[SWAPCHAIN] = 0;
  for (uint32_t i = 0; i < count; i++) {
    my->list[i].name[255] = 0;
    if (same(my->list[i].name, "VK_KHR_swapchain")) {
      if (plant == NO_SWAPCHAIN) my->list[i].name[0] = 'X';
      else my->field[SWAPCHAIN] = 1;
    }
    say(my, "extension", my->list[i].name);
    say_number(my, "its version", "%u", my->list[i].version);
  }
  // Its last fields are limits, and none here.
  struct {
    uint32_t api, driver, vendor, id, type;
    char name[256];
    char rest[4096];
  } what;
  vk.properties(device[0], &what);
  what.name[255] = 0;
  say(my, "device", what.name);
  say_number(my, "versions", "%x %x %x %x %u", what.api, what.driver, what.vendor, what.id, what.type);
  my->field[VULKAN_SUM] = sum(my, from);
}

static void start_egl(struct Thread *my, int plant) {
  size_t from = my->at;
  int major = 0, minor = 0, count = 0;
  void *config = 0, *surface, *context;
  my->field[EGL] = 0;
  my->field[EGL_STEP] = 1;
  my->field[EGL_BEGAN] = now();
  void *display = egl.GetDisplay(0);
  if (!display) goto failed;
  my->field[EGL_STEP] = 2;
  if (!egl.Initialize(display, &major, &minor)) goto failed;
  my->field[EGL_ENDED] = now();
  say_number(my, "egl", "%d.%d", major, minor);
  say(my, "vendor", egl.QueryString(display, 0x3053));
  say(my, "version", egl.QueryString(display, 0x3054));
  say(my, "extensions", egl.QueryString(display, 0x3055));
  say(my, "apis", egl.QueryString(display, 0x308d));
  // Pbuffers, OpenGL ES 2, 8 bits for each color.
  const int wanted[] = {0x3033, 1, 0x3040, 4, 0x3024, 8, 0x3023, 8, 0x3022, 8, 0x3021, 8, 0x3038};
  my->field[EGL_STEP] = 3;
  if (!egl.ChooseConfig(display, wanted, &config, 1, &count) || !count) goto failed;
  const int size[] = {0x3057, plant == FAILED_EGL ? -1 : 16, 0x3056, 16, 0x3038}, version[] = {0x3098, 2, 0x3038};
  my->field[EGL_STEP] = 4;
  if (!(surface = egl.CreatePbufferSurface(display, config, size))) goto failed;
  my->field[EGL_STEP] = 5;
  if (!(context = egl.CreateContext(display, config, 0, version))) goto failed;
  my->field[EGL_STEP] = 6;
  if (!egl.MakeCurrent(display, surface, surface, context)) goto failed;
  say(my, "gl vendor", egl.GetString(0x1f00));
  say(my, "gl renderer", egl.GetString(0x1f01));
  say(my, "gl version", egl.GetString(0x1f02));
  say(my, "gl extensions", egl.GetString(0x1f03));
  // ANGLE offers less where Vulkan told it of less.
  my->field[EGL_LENGTH] = length(egl.QueryString(display, 0x3055)) + length(egl.GetString(0x1f03));
  unsigned char pixel[4] = {0};
  egl.ClearColor(200 / 255.0f, 100 / 255.0f, 50 / 255.0f, 1);
  egl.Clear(0x4000);
  egl.ReadPixels(8, 8, 1, 1, 0x1908, 0x1401, pixel);
  say_number(my, "pixel", "%d,%d,%d,%d", pixel[0], pixel[1], pixel[2], pixel[3]);
  if (plant == WRONG_STRING) my->text[from + 20] ^= 1;
  my->field[EGL] = 1;
  my->field[EGL_SUM] = sum(my, from);
  return;
failed:
  my->field[EGL_ERROR] = egl.GetError();
}

// Thread `who` of `count`: once all are here, and `late` microseconds after, EGL and then Vulkan, or the other way round. `count` 2 with
// one thread of these: the other is HWUI's, which calls `arrive`.
static void arrive(int count) {
  __atomic_add_fetch(&ready, 1, __ATOMIC_SEQ_CST);
  // Not asleep, or the two would be apart by a wake-up. A CPU short of time goes to the other one after a while.
  for (int i = 0; __atomic_load_n(&ready, __ATOMIC_SEQ_CST) < count; i++) if (i > 20000) usleep(50);
}

__attribute__((visibility("default"))) void Java_dev_simee_soak_Start_arrive(void *env, void *class, int count) {
  (void)env, (void)class;
  arrive(count);
}

__attribute__((visibility("default"))) void Java_dev_simee_soak_Start_start(void *env, void *class, int who, int count, int late, int egl_first, int plant) {
  (void)env, (void)class;
  struct Thread *my = &threads[who];
  for (int i = 0; i < FIELDS; i++) my->field[i] = i < EGL ? NOT_ASKED : 0;
  arrive(count);
  if (late > 0) usleep((unsigned)late);
  if (egl_first) start_egl(my, plant);
  start_vulkan(my, plant);
  if (!egl_first) start_egl(my, plant);
  if (plant == SILENT) usleep(600000000);
  if (plant == CRASH) *(volatile int *)0x51 = who;
}

__attribute__((visibility("default"))) int64_t Java_dev_simee_soak_Start_get(void *env, void *class, int who, int field) {
  (void)env, (void)class;
  return threads[who].field[field];
}

// Writes what thread `who` was told to a file that is open already.
__attribute__((visibility("default"))) void Java_dev_simee_soak_Start_write(void *env, void *class, int who, int to) {
  (void)env, (void)class;
  for (size_t at = 0; at < threads[who].at;) {
    long n = write(to, threads[who].text + at, threads[who].at - at);
    if (n <= 0) break;
    at += (size_t)n;
  }
}
