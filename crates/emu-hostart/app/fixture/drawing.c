// The library of the fixture's NativeActivity: it says what it is told, a line each in the log, and draws in its window by
// itself. The same on a phone. Built with the NDK's clang, and checked in as libdrawing.so:
//   clang --target=aarch64-linux-android26 -O1 -fvisibility=hidden -shared -s -Wl,--build-id=none -o libdrawing.so drawing.c -landroid -llog
// and again for x86-64 Linux, as libdrawing.x86_64.so:
//   clang --target=x86_64-linux-android26 -O1 -fvisibility=hidden -shared -s -Wl,--build-id=none -o libdrawing.x86_64.so drawing.c -landroid -llog
#include <android/configuration.h>
#include <android/input.h>
#include <android/log.h>
#include <android/looper.h>
#include <android/native_activity.h>
#include <android/native_window_jni.h>
#include <stdint.h>

#define SAY(...) __android_log_print(ANDROID_LOG_INFO, "simee.drawing", __VA_ARGS__)

static ANativeWindow *window;

static void fill(ANativeWindow *w, uint32_t color, const char *what) {
  ANativeWindow_Buffer b = {0};
  ARect r = {10, 20, 30, 40};
  int locked = ANativeWindow_lock(w, &b, &r), again = ANativeWindow_lock(w, &b, 0);
  SAY("%s: lock %d %d, %dx%d format %d, all %d", what, locked, again != 0, b.width, b.height, b.format,
      r.left == 0 && r.top == 0 && r.right == b.width && r.bottom == b.height);
  if (locked) return;
  for (int y = 0; y < b.height; y++)
    for (int x = 0; x < b.width; x++) {
      if (b.format == AHARDWAREBUFFER_FORMAT_R5G6B5_UNORM)
        ((uint16_t *)b.bits)[y * b.stride + x] = (color & 0xf8) << 8 | (color >> 8 & 0xfc) << 3 | (color >> 16 & 0xff) >> 3;
      else
        ((uint32_t *)b.bits)[y * b.stride + x] = color;
    }
  int posted = ANativeWindow_unlockAndPost(w);
  SAY("%s: posted %d %d", what, posted, ANativeWindow_unlockAndPost(w) != 0);
}

static void started(ANativeActivity *a) { SAY("start"); }
static void resumed(ANativeActivity *a) { SAY("resume"); }
static void paused(ANativeActivity *a) { SAY("pause"); }
static void focused(ANativeActivity *a, int f) { SAY("focus %d", f); }
static void resized(ANativeActivity *a, ANativeWindow *w) { SAY("resized: the same %d", w == window); }
static void redraw(ANativeActivity *a, ANativeWindow *w) { SAY("redraw: the same %d", w == window); }

static void created(ANativeActivity *a, ANativeWindow *w) {
  window = w;
  SAY("window: %d %d format %d", ANativeWindow_getWidth(w) > 0, ANativeWindow_getHeight(w) > 0, ANativeWindow_getFormat(w));
  fill(w, 0xff0000ff, "first");
  SAY("geometry: %d", ANativeWindow_setBuffersGeometry(w, 300, 200, AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM));
  SAY("then: %d format %d", ANativeWindow_getWidth(w) != 300, ANativeWindow_getFormat(w));
  fill(w, 0xffff0000, "small");
  SAY("bad geometry: %d", ANativeWindow_setBuffersGeometry(w, 300, 0, 1) != 0);
  JNIEnv *e = a->env;
  jobject surface = ANativeWindow_toSurface(e, w);
  ANativeWindow *same = ANativeWindow_fromSurface(e, surface);
  SAY("surface: %d the same %d", surface != 0, same == w);
  ANativeWindow_release(same);
}

static int input(int fd, int events, void *data) {
  AInputQueue *q = data;
  AInputEvent *e;
  while (AInputQueue_getEvent(q, &e) >= 0) {
    if (AInputQueue_preDispatchEvent(q, e)) continue;
    int motion = AInputEvent_getType(e) == AINPUT_EVENT_TYPE_MOTION;
    if (motion && AMotionEvent_getAction(e) != AMOTION_EVENT_ACTION_MOVE)
      SAY("motion %d: %zu at %.0f,%.0f tool %d", AMotionEvent_getAction(e), AMotionEvent_getPointerCount(e), AMotionEvent_getX(e, 0),
          AMotionEvent_getRawY(e, 0), AMotionEvent_getToolType(e, 0));
    if (!motion) SAY("key %d: %d", AKeyEvent_getAction(e), AKeyEvent_getKeyCode(e));
    AInputQueue_finishEvent(q, e, motion);
  }
  return 1;
}
static void queue(ANativeActivity *a, AInputQueue *q) { AInputQueue_attachLooper(q, ALooper_forThread(), 0, input, q); }
static void queue_gone(ANativeActivity *a, AInputQueue *q) { AInputQueue_detachLooper(q); }

__attribute__((visibility("default"))) void ANativeActivity_onCreate(ANativeActivity *a, void *saved, size_t size) {
  AConfiguration *c = AConfiguration_new();
  AConfiguration_fromAssetManager(c, a->assetManager);
  SAY("create: sdk %d saved %d, the configuration's %d, touch %d", a->sdkVersion, saved != 0, AConfiguration_getSdkVersion(c), AConfiguration_getTouchscreen(c));
  AConfiguration_delete(c);
  *a->callbacks = (ANativeActivityCallbacks){.onStart = started, .onResume = resumed, .onPause = paused, .onWindowFocusChanged = focused,
    .onNativeWindowCreated = created, .onNativeWindowResized = resized, .onNativeWindowRedrawNeeded = redraw,
    .onInputQueueCreated = queue, .onInputQueueDestroyed = queue_gone};
}
