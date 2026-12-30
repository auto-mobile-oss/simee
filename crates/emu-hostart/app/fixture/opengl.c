// The library of the fixture's OpenGl activity: it draws in its window with OpenGL ES 3, on a thread of its own, and says
// what came of it, a line each in the log. The same on a phone. Built with the NDK's clang, and checked in as libopengl.so:
//   clang --target=aarch64-linux-android26 -O1 -fvisibility=hidden -shared -s -Wl,--build-id=none -o libopengl.so opengl.c -landroid -llog -lEGL -lGLESv3
// and again for x86-64 Linux, as libopengl.x86_64.so, with no NDK: opengl-x86_64.sh builds it with the host's clang.
#if __has_include(<EGL/egl.h>)
#include <EGL/egl.h>
#include <GLES3/gl3.h>
#include <android/log.h>
#include <android/native_activity.h>
#include <pthread.h>
#include <string.h>
#else
// With no NDK at hand: opengl_declarations.h has what this file takes of its headers (opengl-x86_64.sh builds it so).
#include "opengl_declarations.h"
#endif

#define SAY(...) __android_log_print(ANDROID_LOG_INFO, "simee.opengl", __VA_ARGS__)

static const char *VERTEX = "#version 300 es\nin vec2 at;\nvoid main() { gl_Position = vec4(at, 0.0, 1.0); }\n";
static const char *FRAGMENT = "#version 300 es\nprecision mediump float;\nuniform vec4 color;\nout vec4 o;\nvoid main() { o = color; }\n";

static GLuint shader(GLenum kind, const char *text) {
  GLuint s = glCreateShader(kind);
  glShaderSource(s, 1, &text, 0);
  glCompileShader(s);
  GLint done = 0;
  glGetShaderiv(s, GL_COMPILE_STATUS, &done);
  SAY("shader: %d", done);
  return s;
}

// Functions with more arguments than registers: the second layer of a texture, read back through a framebuffer.
static void layers(void) {
  GLuint t, f[2], r;
  unsigned char two[2][4][4], back[4] = {0};
  memset(two[0], 10, sizeof two[0]);
  memset(two[1], 200, sizeof two[1]);
  glGenTextures(1, &t);
  glBindTexture(GL_TEXTURE_2D_ARRAY, t);
  glTexImage3D(GL_TEXTURE_2D_ARRAY, 0, GL_RGBA8, 2, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, two);
  unsigned char one[4] = {1, 2, 3, 4};
  glTexSubImage3D(GL_TEXTURE_2D_ARRAY, 0, 1, 1, 1, 1, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, one);
  glGenFramebuffers(2, f);
  glBindFramebuffer(GL_READ_FRAMEBUFFER, f[0]);
  glFramebufferTextureLayer(GL_READ_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, t, 0, 1);
  glReadPixels(0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, back);
  SAY("a layer: %d", back[0]);
  glReadPixels(1, 1, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, back);
  SAY("a part: %d %d %d %d", back[0], back[1], back[2], back[3]);
  glGenRenderbuffers(1, &r);
  glBindRenderbuffer(GL_RENDERBUFFER, r);
  glRenderbufferStorage(GL_RENDERBUFFER, GL_RGBA8, 4, 4);
  glBindFramebuffer(GL_DRAW_FRAMEBUFFER, f[1]);
  glFramebufferRenderbuffer(GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, r);
  glBlitFramebuffer(0, 0, 1, 1, 0, 0, 4, 4, GL_COLOR_BUFFER_BIT, GL_NEAREST);
  glBindFramebuffer(GL_READ_FRAMEBUFFER, f[1]);
  glReadPixels(3, 3, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, back);
  SAY("blitted: %d", back[0]);
  // The window's picture has to be read right whatever is bound when it is swapped.
  glPixelStorei(GL_PACK_ROW_LENGTH, 7);
}

static void *draw(void *w) {
  EGLDisplay d = eglGetDisplay(EGL_DEFAULT_DISPLAY);
  EGLint n = 0, width = 0, height = 0, format = 0;
  SAY("initialize: %d", eglInitialize(d, 0, 0));
  EGLint want[] = {EGL_SURFACE_TYPE, EGL_WINDOW_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT, EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8, EGL_NONE};
  EGLConfig c;
  SAY("config: %d %d", eglChooseConfig(d, want, &c, 1, &n), n);
  SAY("visual: %d %d", eglGetConfigAttrib(d, c, EGL_NATIVE_VISUAL_ID, &format), format);
  ANativeWindow_setBuffersGeometry(w, 0, 0, format);
  EGLSurface s = eglCreateWindowSurface(d, c, w, 0);
  EGLint three[] = {EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE};
  EGLContext x = eglCreateContext(d, c, 0, three);
  SAY("current: %d, error %x", eglMakeCurrent(d, s, s, x), eglGetError());
  SAY("the same: %d", eglGetCurrentSurface(EGL_DRAW) == s);
  eglQuerySurface(d, s, EGL_WIDTH, &width);
  eglQuerySurface(d, s, EGL_HEIGHT, &height);
  SAY("size: %d", width == ANativeWindow_getWidth(w) && height == ANativeWindow_getHeight(w));
  SAY("version: %.13s", (const char *)glGetString(GL_VERSION));
  SAY("a function: %d %d", eglGetProcAddress("glClear") != 0, eglGetProcAddress("simee") != 0);

  GLuint p = glCreateProgram();
  glAttachShader(p, shader(GL_VERTEX_SHADER, VERTEX));
  glAttachShader(p, shader(GL_FRAGMENT_SHADER, FRAGMENT));
  glBindAttribLocation(p, 0, "at");
  glLinkProgram(p);
  glUseProgram(p);
  glViewport(0, 0, width, height);
  // Blue, and the upper half green: row 0 is the lowest.
  glClearColor(0, 0, 1, 1);
  glClear(GL_COLOR_BUFFER_BIT);
  float upper[] = {-1, 0, 1, 0, -1, 1, 1, 1};
  glEnableVertexAttribArray(0);
  glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, upper);
  glUniform4f(glGetUniformLocation(p, "color"), 0, 1, 0, 1);
  glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
  layers();
  SAY("swap: %d", eglSwapBuffers(d, s));
  GLint read = 0, row = 0;
  glGetIntegerv(GL_READ_FRAMEBUFFER_BINDING, &read);
  glGetIntegerv(GL_PACK_ROW_LENGTH, &row);
  SAY("left as it was: %d %d", read != 0, row);
  SAY("errors: %x %x", glGetError(), eglGetError());
  eglMakeCurrent(d, 0, 0, 0);
  SAY("gone: %d", eglDestroySurface(d, s));
  return 0;
}

static void created(ANativeActivity *a, ANativeWindow *w) {
  pthread_t t;
  pthread_create(&t, 0, draw, w);
  pthread_join(t, 0);
}

__attribute__((visibility("default"))) void ANativeActivity_onCreate(ANativeActivity *a, void *saved, size_t size) {
  a->callbacks->onNativeWindowCreated = created;
}
