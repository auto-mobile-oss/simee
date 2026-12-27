// What the library does and writes down. Nothing here may depend on the machine: a time or an address is only
// compared, never written.
#include <android/log.h>
#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <jni.h>
#include <link.h>
#include <locale.h>
#include <math.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <time.h>
#include <unistd.h>
#include <wchar.h>
#include <wctype.h>

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <filesystem>
#include <fstream>
#include <functional>
#include <iomanip>
#include <iostream>
#include <map>
#include <memory>
#include <mutex>
#include <random>
#include <regex>
#include <shared_mutex>
#include <sstream>
#include <thread>
#include <vector>

#include "part.h"

static JavaVM *vm;
static std::string text, last;
__attribute__((format(printf, 1, 2))) static void say(const char *f, ...) {
  char b[4096];
  va_list a;
  va_start(a, f);
  vsnprintf(b, sizeof b, f, a);
  va_end(a);
  text += b;
  text += '\n';
}
static std::string str(JNIEnv *e, jobject o) {
  if (!o) return "null";
  const char *c = e->GetStringUTFChars((jstring)o, nullptr);
  std::string s = c;
  e->ReleaseStringUTFChars((jstring)o, c);
  return s;
}

// --- Calls to Java.
static void calls(JNIEnv *e) {
  jclass peer = e->FindClass("loadertest/Peer"), child = e->FindClass("loadertest/Child");
  jmethodID make = e->GetMethodID(child, "<init>", "(Ljava/lang/String;)V");
  jobject kid = e->NewObject(child, make, e->NewStringUTF("kid"));
  jmethodID last = e->GetStaticMethodID(peer, "last", "()Ljava/lang/String;");
  jobject one = e->NewObject(peer, e->GetMethodID(peer, "<init>", "(Ljava/lang/String;)V"), e->NewStringUTF("one"));
  auto seen = [&](const char *how) { say("  %s: %s", how, str(e, e->CallStaticObjectMethod(peer, last)).c_str()); };
  const JNINativeInterface *t = e->functions;
  jstring s = e->NewStringUTF("s\xc3\xa9");
  jlong J = 0x123456789abcdefLL;
  jvalue v[5];
  v[0].i = 5; v[1].j = J; v[2].f = 1.25f; v[3].d = -2.5; v[4].l = s;
#define ARGS (jint)5, J, 1.25f, -2.5, s
#define TYPE(letter, sig, Name, type, show, cast)                                                                                \
  {                                                                                                                              \
    jmethodID m = e->GetMethodID(peer, "m" letter, "(IJFDLjava/lang/String;)" sig), st = e->GetStaticMethodID(peer, "s" letter, "(IJFDLjava/lang/String;)" sig); \
    say("%s " show, letter "...", cast(t->Call##Name##Method(e, one, m, ARGS))); seen("...");                                     \
    say("%s " show, letter "V", cast(e->Call##Name##Method(one, m, ARGS))); seen("V");                                            \
    say("%s " show, letter "A", cast(e->Call##Name##MethodA(one, m, v))); seen("A");                                              \
    say("%s " show, letter "static...", cast(t->CallStatic##Name##Method(e, peer, st, ARGS))); seen("static...");                 \
    say("%s " show, letter "staticV", cast(e->CallStatic##Name##Method(peer, st, ARGS))); seen("staticV");                        \
    say("%s " show, letter "staticA", cast(e->CallStatic##Name##MethodA(peer, st, v))); seen("staticA");                          \
    say("%s " show, letter "nonvirtual...", cast(t->CallNonvirtual##Name##Method(e, kid, peer, m, ARGS))); seen("nonvirtual..."); \
    say("%s " show, letter "nonvirtualV", cast(e->CallNonvirtual##Name##Method(kid, peer, m, ARGS))); seen("nonvirtualV");        \
    say("%s " show, letter "nonvirtualA", cast(e->CallNonvirtual##Name##MethodA(kid, peer, m, v))); seen("nonvirtualA");          \
  }
  TYPE("Z", "Z", Boolean, jboolean, "%d", (int))
  TYPE("B", "B", Byte, jbyte, "%d", (int))
  TYPE("C", "C", Char, jchar, "%d", (int))
  TYPE("S", "S", Short, jshort, "%d", (int))
  TYPE("I", "I", Int, jint, "%d", (int))
  TYPE("J", "J", Long, jlong, "%lld", (long long))
  TYPE("F", "F", Float, jfloat, "%g", (double))
  TYPE("D", "D", Double, jdouble, "%g", (double))
  auto text_of = [&](jobject o) { return str(e, o); };
#define C_STR(x) text_of(x).c_str()
  TYPE("L", "Ljava/lang/Object;", Object, jobject, "%s", C_STR)
#define NONE(x) ((x), "")
  TYPE("V", "V", Void, void, "%s", NONE)

  const char *all = "(Ljava/lang/String;)V", *big = "(IJFDLjava/lang/String;ZC)V";
  (void)all;
  jmethodID wide = e->GetMethodID(peer, "<init>", big), get = e->GetMethodID(peer, "getMade", "()Ljava/lang/String;");
  jvalue w[7];
  for (int i = 0; i < 5; i++) w[i] = v[i];
  w[5].z = 1; w[6].c = 'q';
  say("new... %s", C_STR(e->CallObjectMethod(t->NewObject(e, peer, wide, ARGS, JNI_TRUE, 'q'), get)));
  say("newV %s", C_STR(e->CallObjectMethod(e->NewObject(peer, wide, ARGS, JNI_TRUE, 'q'), get)));
  say("newA %s", C_STR(e->CallObjectMethod(e->NewObjectA(peer, wide, w), get)));
  jmethodID many = e->GetStaticMethodID(peer, "many", "(ZBCSIJFDLjava/lang/String;ZBCSIJFDFDFDFDFBLjava/lang/String;ZD)Ljava/lang/String;");
#define MANY JNI_TRUE, (jbyte)-3, (jchar)0xffee, (jshort)-300, (jint)-70000, -J, 1.5f, 2.5, s, JNI_FALSE, (jbyte)4, (jchar)'z', (jshort)5, (jint)6, J, 3.5f, 4.5, 5.5f, 6.5, 7.5f, 8.5, 9.5f, 10.5, 11.5f, (jbyte)-128, (jstring)nullptr, JNI_TRUE, 12.5
  say("many... %s", C_STR(t->CallStaticObjectMethod(e, peer, many, MANY)));
  say("manyV %s", C_STR(e->CallStaticObjectMethod(peer, many, MANY)));

  // An id that came by reflection, not from GetMethodID.
  jobject reflected = e->ToReflectedMethod(peer, many, JNI_TRUE);
  say("reflected %s", C_STR(e->CallStaticObjectMethod(peer, e->FromReflectedMethod(reflected), MANY)));

  e->CallStaticIntMethod(peer, e->GetStaticMethodID(peer, "boom", "()I"));
  say("exception %d", e->ExceptionCheck());
  e->ExceptionClear();
  e->ThrowNew(e->FindClass("java/lang/IllegalArgumentException"), "made here");
  jthrowable x = e->ExceptionOccurred();
  e->ExceptionClear();
  say("thrown %s", C_STR(e->CallObjectMethod(x, e->GetMethodID(e->GetObjectClass(x), "toString", "()Ljava/lang/String;"))));

  // Android leaves the upper bits of a narrow argument as they are; the Mac expects them extended.
#define DIRTY(Name, name, sig, put) \
  { jfieldID f = e->GetFieldID(peer, name, sig); ((void (*)(JNIEnv *, jobject, jfieldID, jint))t->Set##Name##Field)(e, one, f, put); say(name " %d", (int)e->Get##Name##Field(one, f)); }
  DIRTY(Byte, "bytes", "B", 0x123456f0)
  DIRTY(Char, "chars", "C", 0x1234fff0)
  DIRTY(Short, "shorts", "S", 0x1234fff0)
  DIRTY(Boolean, "flag", "Z", 0x12345601)
  jfloatArray fa = e->NewFloatArray(3);
  jfloat in[] = {1, 2, 3}, out[3] = {};
  e->SetFloatArrayRegion(fa, 0, 3, in);
  e->GetFloatArrayRegion(fa, 0, 3, out);
  say("array %g %g %g length %d", out[0], out[1], out[2], e->GetArrayLength(fa));
  JavaVM *again = nullptr;
  say("vm %d same %d version 0x%x", e->GetJavaVM(&again), again == vm, e->GetVersion());
}

// --- Threads.
struct Loud { std::atomic<int> *n; ~Loud() { if (n) ++*n; } };
static thread_local int counter = 100;
static thread_local Loud loud;
static pthread_mutex_t zero_mutex = PTHREAD_MUTEX_INITIALIZER, recursive = PTHREAD_RECURSIVE_MUTEX_INITIALIZER_NP, checked = PTHREAD_ERRORCHECK_MUTEX_INITIALIZER_NP;
static pthread_cond_t zero_cond = PTHREAD_COND_INITIALIZER;
static pthread_rwlock_t zero_rw = PTHREAD_RWLOCK_INITIALIZER;
static pthread_once_t zero_once = PTHREAD_ONCE_INIT;
static std::atomic<int> once_runs, key_ends;
static pthread_key_t key;
static void threads() {
  std::vector<std::thread> ts;
  auto run = [&](int n, auto f) { ts.clear(); for (int i = 0; i < n; i++) ts.emplace_back(f, i); for (auto &t : ts) t.join(); };
  {
    std::mutex m;
    int sum = 0;
    run(8, [&](int i) { for (int k = 0; k < 20000; k++) { std::lock_guard<std::mutex> l(m); sum += i; } });
    say("mutex %d", sum);
  }
  // Objects that start as zeros, first used by eight threads at once; many of them, since the race is short.
  int wrong = 0;
  for (int round = 0; round < 200; round++) {
    pthread_mutex_t m = PTHREAD_MUTEX_INITIALIZER;
    int sum = 0;
    std::atomic<int> ready{0};
    run(8, [&](int) { ready++; while (ready < 8) {} for (int k = 0; k < 50; k++) { pthread_mutex_lock(&m); sum++; pthread_mutex_unlock(&m); } });
    wrong += sum != 400;
    pthread_mutex_destroy(&m);
  }
  say("first use %d wrong", wrong);
  int got[7] = {pthread_mutex_lock(&recursive), pthread_mutex_lock(&recursive), pthread_mutex_unlock(&recursive), pthread_mutex_unlock(&recursive), pthread_mutex_lock(&checked), pthread_mutex_lock(&checked), pthread_mutex_unlock(&checked)};
  say("static kinds %d %d %d %d, checked %d %d %d", got[0], got[1], got[2], got[3], got[4], got[5], got[6]);
  pthread_mutex_lock(&zero_mutex);
  int busy = 0;
  std::thread([&] { busy = pthread_mutex_trylock(&zero_mutex); }).join();
  say("trylock %d destroy %d", busy, pthread_mutex_destroy(&zero_mutex));
  pthread_mutex_unlock(&zero_mutex);
  {
    pthread_mutexattr_t a;
    pthread_mutexattr_init(&a);
    int bad = pthread_mutexattr_settype(&a, 9);
    pthread_mutexattr_settype(&a, PTHREAD_MUTEX_RECURSIVE);
    pthread_mutex_t m;
    pthread_mutex_init(&m, &a);
    pthread_mutexattr_destroy(&a);
    int r = pthread_mutex_lock(&m) + pthread_mutex_lock(&m) + pthread_mutex_unlock(&m) + pthread_mutex_unlock(&m);
    say("attributes %d recursive %d over %d", bad, r, pthread_mutex_unlock(&m));
    std::recursive_mutex rm;
    rm.lock(); rm.lock(); rm.unlock(); rm.unlock();
    std::timed_mutex tm;
    tm.lock();
    bool took = true;
    std::thread([&] { took = tm.try_lock_for(std::chrono::milliseconds(20)); }).join();
    say("timed %d", took);
    tm.unlock();
  }
  {
    std::mutex m;
    std::condition_variable cv;
    std::vector<int> queue;
    long sum = 0;
    std::thread eater([&] { for (int n = 0; n < 3000; n++) { std::unique_lock<std::mutex> l(m); cv.wait(l, [&] { return !queue.empty(); }); sum += queue.back(); queue.pop_back(); } });
    for (int i = 0; i < 3000; i++) { { std::lock_guard<std::mutex> l(m); queue.push_back(i); } cv.notify_one(); }
    eater.join();
    std::unique_lock<std::mutex> l(m);
    auto at = std::chrono::steady_clock::now();
    auto r = cv.wait_for(l, std::chrono::milliseconds(50));
    auto r2 = cv.wait_until(l, std::chrono::system_clock::now() + std::chrono::milliseconds(50));
    auto took = std::chrono::steady_clock::now() - at;
    say("condition %ld, timeouts %d %d, long enough %d, not too long %d", sum, r == std::cv_status::timeout, r2 == std::cv_status::timeout, took >= std::chrono::milliseconds(95), took < std::chrono::seconds(5));
  }
  {
    bool go = false;
    std::thread t([&] { pthread_mutex_lock(&zero_mutex); while (!go) pthread_cond_wait(&zero_cond, &zero_mutex); pthread_mutex_unlock(&zero_mutex); });
    usleep(1000);
    pthread_mutex_lock(&zero_mutex); go = true; pthread_mutex_unlock(&zero_mutex);
    pthread_cond_broadcast(&zero_cond);
    t.join();
    timespec past = {1, 0};
    pthread_mutex_lock(&zero_mutex);
    int e = pthread_cond_timedwait(&zero_cond, &zero_mutex, &past);
    pthread_mutex_unlock(&zero_mutex);
    say("static condition, past deadline %d", e);
  }
  run(8, [&](int) { pthread_once(&zero_once, [] { usleep(2000); once_runs++; }); if (!once_runs) text += "once returned early\n"; });
  std::once_flag flag;
  int calls = 0;
  try { std::call_once(flag, [&] { calls++; throw 1; }); } catch (int) {}
  run(8, [&](int) { std::call_once(flag, [&] { calls++; }); });
  say("once %d call_once %d", once_runs.load(), calls);
  {
    std::shared_mutex rw;
    std::atomic<int> in{0}, most{0};
    int value = 0;
    run(8, [&](int i) {
      for (int k = 0; k < 200; k++) {
        if (i < 2) { std::unique_lock<std::shared_mutex> l(rw); value++; }
        else { std::shared_lock<std::shared_mutex> l(rw); int n = ++in; if (n > most) most = n; if (k < 5) usleep(200); in--; }
      }
    });
    pthread_rwlock_rdlock(&zero_rw);
    int r = pthread_rwlock_rdlock(&zero_rw), w = pthread_rwlock_trywrlock(&zero_rw);
    pthread_rwlock_unlock(&zero_rw);
    pthread_rwlock_unlock(&zero_rw);
    say("shared %d together %d, static %d %d", value, most > 1, r, w);
  }
  std::atomic<int> ends{0};
  int sums = 0;
  std::mutex m;
  run(8, [&](int i) { loud.n = &ends; counter += i; std::lock_guard<std::mutex> l(m); sums += counter; });
  say("thread_local %d, ends %d, here %d", sums, ends.load(), counter);
  // A destructor that puts its value back is called again, up to four times.
  int made = pthread_key_create(&key, [](void *p) { if (++key_ends % 100 < 3) pthread_setspecific(key, p); });
  run(1, [&](int) { pthread_setspecific(key, &key); });
  int deleted = pthread_key_delete(key);
  say("key %d ends %d, empty %d, delete %d again %d", made, key_ends.load(), pthread_getspecific(key) == nullptr, deleted, pthread_key_delete(key));
  std::atomic<int> state{0};
  std::thread waiter([&] { state.wait(0); state = 2; state.notify_all(); });
  usleep(2000);
  state = 1;
  state.notify_all();
  waiter.join();
  say("atomic wait %d", state.load());
  JNIEnv *here = nullptr;
  std::thread([&] {
    JNIEnv *e = nullptr;
    int before = vm->GetEnv((void **)&e, JNI_VERSION_1_6);
    JavaVMAttachArgs a = {JNI_VERSION_1_6, "from C++", nullptr};
    int at = vm->AttachCurrentThread(&e, &a);
    vm->GetEnv((void **)&here, JNI_VERSION_1_6);
    jclass thread = e->FindClass("java/lang/Thread");
    jobject self = e->CallStaticObjectMethod(thread, e->GetStaticMethodID(thread, "currentThread", "()Ljava/lang/Thread;"));
    std::string name = str(e, e->CallObjectMethod(self, e->GetMethodID(thread, "getName", "()Ljava/lang/String;")));
    // A thread of the library's own has no app class loader, on Android too.
    jclass own = e->FindClass("loadertest/Peer");
    bool threw = e->ExceptionCheck();
    e->ExceptionClear();
    int off = vm->DetachCurrentThread(), after = vm->GetEnv((void **)&here, JNI_VERSION_1_6);
    say("attach %d %d %s, own class %d threw %d, detach %d %d", before, at, name.c_str(), own != nullptr, threw, off, after);
  }).join();
  char name[] = "sixteen letters!";
  std::thread([] {}).detach();
  say("name %d %d", pthread_setname_np(pthread_self(), "loadertest"), pthread_setname_np(pthread_self(), name));
}

// --- Exceptions.
struct Trace { const char *n; ~Trace() { text += std::string("  left ") + n + "\n"; } };
__attribute__((noinline)) static int deep(int n) { Trace t{n ? "deep" : "bottom"}; if (!n) throw std::runtime_error("deep one"); return deep(n - 1) + 1; }
static void exceptions(bool shared) {
  try { deep(2); } catch (const std::exception &x) { say("caught %s", x.what()); }
  try { try { throw 42; } catch (int i) { say("int %d", i); throw; } } catch (...) { say("again %d", (int)(bool)std::current_exception()); }
  try { std::vector<int>().at(3); } catch (const std::out_of_range &) { say("out of range"); }
  try { (void)std::stoi("zz"); } catch (const std::invalid_argument &x) { say("invalid %s", x.what()); }
  try { (void)std::stoi("99999999999999"); } catch (const std::out_of_range &x) { say("range %s", x.what()); }
  try { throw std::system_error(EAGAIN, std::generic_category(), "again"); } catch (const std::system_error &x) { say("system %d %s", x.code().value(), x.what()); }
  std::exception_ptr p;
  std::thread([&] { try { throw std::logic_error("other thread"); } catch (...) { p = std::current_exception(); } }).join();
  try { std::rethrow_exception(p); } catch (const std::logic_error &x) { say("carried %s", x.what()); }
  try { std::filesystem::file_size("/nowhere/at all"); } catch (const std::filesystem::filesystem_error &x) { say("files %s", x.what()); }
  try { try { throw std::runtime_error("inner"); } catch (...) { std::throw_with_nested(std::runtime_error("outer")); } }
  catch (const std::exception &x) { try { std::rethrow_if_nested(x); } catch (const std::exception &y) { say("nested %s %s", x.what(), y.what()); } }
  say("other library %d, its constructor ran %d time", part_add(2, 3), part_loads);
  if (!shared) return;
  try { part_throw(0); } catch (const Odd &o) { say("across %d %s", o.code, o.what()); }
  try { part_throw(1); } catch (const std::logic_error &x) { say("across as its base %s", x.what()); }
  try { part_throw(5); } catch (int i) { say("across %d", i); }
  say("the other way %d %d %d", part_catch([] { throw Odd(9); }), part_catch([] { throw std::out_of_range("x"); }), part_catch([] { throw 11; }));
  std::unique_ptr<Shape> s(part_shape());
  say("dynamic_cast %d sides %d same type %d", dynamic_cast<Square *>(s.get()) != nullptr, s->sides(), typeid(static_cast<const Shape &>(*s.get())) == typeid(Square));
}

// --- Text.
static long double quad(unsigned long high, unsigned long low) { long double q; unsigned long w[2] = {low, high}; memcpy(&q, w, 16); return q; }
static std::string hex(const void *p, size_t n) { std::string s; for (size_t i = 0; i < n; i++) { char b[3]; snprintf(b, 3, "%02x", ((const unsigned char *)p)[n - 1 - i]); s += b; } return s; }
__attribute__((noinline)) static int gather(char *b, size_t n, const char *f, ...) { va_list a, c; va_start(a, f); va_copy(c, a); vsnprintf(b, n, f, a); int r = vsnprintf(b, n, f, c); va_end(a); va_end(c); return r; }
#pragma clang diagnostic ignored "-Wformat"
static void words() {
  char b[512];
#define P(...) { int r = snprintf(b, sizeof b, __VA_ARGS__); say("%d [%s]", r, b); }
  P("%d %i %u %x %X %o %c %%", -5, 6, 4000000000u, 0xbeef, 0xBEEF, 8, 'c')
  P("%hhd %hd %ld %lld %jd %zu %td", (signed char)-1, (short)-2, -3l, -4ll, (intmax_t)-5, (size_t)6, (ptrdiff_t)-7)
  P("%hhu %hu %hhx", 0x1ff, 0x1ffff, -1)
  P("[%5d] [%-5d] [%05d] [%+d] [% d] [%.3d] [%8.3d] [%*d] [%-*d] [%.*d]", 42, 42, 42, 42, 42, 42, 42, 6, 42, 6, 42, 4, 42)
  P("%#x %#o %#X %x", 255, 8, 255, 0)
  P("%f %.2f %e %g %G %a %A", 3.14159, 2.675, 12345.678, 1e-5, 1e20, 1.0, 0.1)
  P("%f %F %e %5.1f %05.1f %-8.2f|", (double)INFINITY, -(double)INFINITY, (double)NAN, 9.96, -2.5, 1.0)
  P("%.0f %.0f %.0f %#.0f %g %g", 0.5, 1.5, 2.5, 1.0, 100000.0, 1000000.0)
  P("%s %.3s %10s %-10s| %s", "text", "truncated", "right", "left", (char *)nullptr)
  P("%p %p", (void *)0x1234, (void *)nullptr)
  P("%d %d %d %d %d %d %d %d %d %f %f %f %f %f %f %f %f %f %f %s", 1, 2, 3, 4, 5, 6, 7, 8, 9, 1., 2., 3., 4., 5., 6., 7., 8., 9., 10., "end")
  P("%Lf %.30Lf %Le %Lg %La", 1.5L, 0.1L, 1e4000L, 1e-4000L, 0.1L)
  P("%.40Lg %Lg %LG %.0Lf %.0Lf %Lf", quad(0x3ffd555555555555ul, 0x5555555555555555ul), 1e100L, 1e-7L, 0.5L, 1.5L, -0.0L)
  P("[%20.5Lf] [%-20.5Le] [%020.5Lf] [%+Lf] [% Lf] [%#.0Lf]", 1234.56789L, 1234.56789L, -1234.56789L, 1.0L, 1.0L, 3.0L)
  P("%Lf %LF %Le %La %.3La %.0La %LA", (long double)INFINITY, -(long double)INFINITY, (long double)NAN, 1.0L, 1.99999L, 1.5L, 3.75L)
  P("%La %Le", quad(0, 1), quad(0, 1))
  P("%d %Lf %d %Lf %f %Lf %d %d %d %d %d %d %d %Lf %d %Lf %Lf %Lf %Lf", 1, 1.0L, 2, 2.0L, 3.0, 3.0L, 4, 5, 6, 7, 8, 9, 10, 4.0L, 11, 5.0L, 6.0L, 7.0L, 8.0L)
  P("%ls %lc %S [%6ls] [%.3ls]", L"wide \u00e9\u4e2d", (wint_t)0x1f600, L"S", L"\u00e9", L"\u00e9\u00e9")
  errno = EAGAIN; P("%m")
  errno = ENAMETOOLONG; P("%m")
  say("cut %d [%s]", snprintf(b, 5, "%s", "longer"), b);
  say("length only %d", snprintf(nullptr, 0, "%d", 12345));
  say("list %d [%s]", gather(b, sizeof b, "%d %s %Lf %f", 7, "seven", 7.0L, 7.5), b);
  char *made = nullptr;
  int n = asprintf(&made, "%s-%d", "made", 9);
  say("asprintf %d %s", n, made);
  free(made);
  wchar_t w[128];
  n = swprintf(w, 128, L"%d %ls %s %f %Lf \u00e9", 5, L"w\u00e9", "n\xc3\xa9", 1.5, 2.5L);
  std::string sum;
  for (int i = 0; i < n; i++) sum += std::to_string((unsigned)w[i]) + ",";
  say("swprintf %d %s", n, sum.c_str());
  errno = 0;
  n = swprintf(w, 3, L"%d", 12345);
  say("swprintf short %d errno %d", n, errno);

  int i = 0, k = 0;
  unsigned u = 0;
  long l = 0;
  short h = 0;
  float f = 0;
  double d = 0;
  long double q = 0, q2 = 0;
  char s[32] = "", c = 0;
  wchar_t ws[16] = {};
  say("sscanf %d", sscanf(" 12 0x1f -99999999999 7 1.5 2.5e3 word x [abc]", "%d %x %ld %hd %f %lf %31s %c [%4[a-c]", &i, &u, &l, &h, &f, &d, s, &c, b));
  say("  %d %u %ld %d %g %g %s %c %s", i, u, l, h, (double)f, d, s, c, b);
  n = sscanf("1.1 , 3e-4940 rest", "%Lf , %Lg %n", &q, &q2, &k);
  say("sscanf quad %d %s %s at %d", n, hex(&q, 16).c_str(), hex(&q2, 16).c_str(), k);
  say("sscanf none %d %d %d", sscanf("x", "%Lf", &q), sscanf("", "%Lf", &q), sscanf("", "%d", &i));
  n = sscanf("w\xc3\xa9 9", "%ls %d", ws, &i);
  say("sscanf wide %d %u %u %d", n, (unsigned)ws[0], (unsigned)ws[1], i);

  char *end;
  for (const char *t : {"0.1", "1", "-3.14159265358979323846264338327950288", "1e4932", "1.2e4932", "1e-4950", "6e-4966", "1e-5000", "0x1.8p3", "0x1p-16494", "0x.8p-16494", "inf", "nan", "1.18973149535723176508575932662800702e4932", "3.3621031431120935e-4932", "9007199254740993", "x", "1e", "0x", "10384593717069655257060992658440192.5"}) {
    errno = 0;
    q = strtold(t, &end);
    int err = errno;
    say("strtold %s: %s left %zu errno %d", t, hex(&q, 16).c_str(), strlen(end), err);
  }
  for (const char *t : {"0.1", "1e400", "1e-400", "-0x1.8p1", " 5x", "nan", ""}) { errno = 0; d = strtod(t, &end); int err = errno; say("strtod [%s]: %s left %zu errno %d", t, hex(&d, 8).c_str(), strlen(end), err); }
  for (const char *t : {"12", "-9223372036854775809", "99999999999999999999", "", "z", "0x1g", "077"}) for (int base : {0, 10, 16, 1}) { errno = 0; long long v = strtoll(t, &end, base); int err = errno; say("strtoll [%s] %d: %lld left %zu errno %d", t, base, v, strlen(end), err); }
  errno = 0;
  say("strtoull %llu wcstol %ld errno %d", strtoull("-1", nullptr, 10), wcstol(L"-77z", nullptr, 0), errno);
  q = wcstold(L"0.1", nullptr);
  say("wcstold %s wcstod %g", hex(&q, 16).c_str(), wcstod(L" 2.5", nullptr));
  std::ostringstream o;
  o << std::setprecision(25) << 0.1L << ' ' << std::hexfloat << 0.1L << ' ' << std::defaultfloat << std::setprecision(17) << 0.1 << ' ' << std::boolalpha << true << ' ' << std::put_time(std::gmtime(new time_t(86400 * 365)), "%c %x %X %A %B %j %U %p %Z");
  say("stream %s", o.str().c_str());
  std::istringstream is("3.25 77 word 0.1");
  is >> d >> i >> s >> q;
  say("read %g %d %s %s", d, i, s, hex(&q, 16).c_str());
  say("to_string %s %s stold %s", std::to_string(1.5L).c_str(), std::to_string(-7).c_str(), hex(&(q = std::stold("0.3")), 16).c_str());
  say("to_wstring %zu regex %d", std::to_wstring(2.5).size(), std::regex_match("ab12", std::regex("[a-z]+\\d+")));
  for (int e = 0; e < 134; e++) { char r[96]; strerror_r(e, r, sizeof r); say("errno %d %s", e, strcmp(strerror(e), r) ? "strerror differs" : r); }
  char small[4];
  say("strerror_r small %s", strerror_r(ENOENT, small, sizeof small));
}
static void locales() {
  say("max %zu setlocale %s %s", (size_t)MB_CUR_MAX, setlocale(LC_ALL, nullptr), setlocale(LC_ALL, "xx_XX") ? "known" : "unknown");
  say("C %s %zu", setlocale(LC_ALL, "C"), (size_t)MB_CUR_MAX);
  say("UTF-8 %s %zu", setlocale(LC_ALL, "en_US.UTF-8"), (size_t)MB_CUR_MAX);
  locale_t l = newlocale(LC_ALL_MASK, "C", nullptr), old = uselocale(l);
  say("uselocale %d max %zu", old == LC_GLOBAL_LOCALE, (size_t)MB_CUR_MAX);
  uselocale(old);
  errno = 0;
  locale_t none = newlocale(LC_ALL_MASK, "fr_FR", nullptr);
  say("newlocale %d errno %d", none == nullptr, errno);
  lconv *c = localeconv();
  say("lconv [%s] [%s] %d %d", c->decimal_point, c->thousands_sep, c->frac_digits, c->int_n_sign_posn);
  mbstate_t st = {};
  wchar_t w = 0;
  for (std::string s : {"a", "\xc3\xa9", "\xe4\xb8\xad", "\xf0\x9f\x98\x80", "\xc3", "\xff", "\xc0\x80", "\xed\xa0\x80", "\xf4\x90\x80\x80", "\xc3(", ""}) {
    st = {}; errno = 0; w = 0;
    ssize_t r = (ssize_t)mbrtowc(&w, s.c_str(), s.size(), &st);
    say("mbrtowc %s: %zd %u errno %d state %d", hex(s.data(), s.size()).c_str(), r, (unsigned)w, errno, mbsinit(&st));
  }
  st = {};
  int parts[] = {(int)mbrtowc(&w, "\xe4", 1, &st), (int)mbrtowc(&w, "\xb8", 1, &st), (int)mbrtowc(&w, "\xad", 1, &st)};
  say("in parts %d %d %d %u, none %zd", parts[0], parts[1], parts[2], (unsigned)w, (ssize_t)mbrtowc(&w, "", 0, &st));
  char b[16];
  for (unsigned v : {0u, 0x7fu, 0x80u, 0x7ffu, 0x800u, 0xd800u, 0xffffu, 0x10000u, 0x10ffffu, 0x110000u}) { st = {}; errno = 0; ssize_t r = (ssize_t)wcrtomb(b, (wchar_t)v, &st); say("wcrtomb %x: %zd %s errno %d", v, r, r > 0 ? hex(b, (size_t)r).c_str() : "", errno); }
  wchar_t many[16];
  const char *from = "a\xc3\xa9\xe4\xb8\xad";
  st = {};
  size_t n = mbsrtowcs(many, &from, 16, &st);
  const wchar_t *back = many;
  size_t k = wcsrtombs(b, &back, 16, &st);
  say("mbsrtowcs %zu end %d wcsrtombs %zu %s end %d", n, from == nullptr, k, b, back == nullptr);
  from = "\xc3\xa9x\xff"; errno = 0;
  say("counting %zd errno %d, short %zu", (ssize_t)mbsrtowcs(nullptr, &from, 0, &st), errno, (from = "abcd", mbsrtowcs(many, &from, 2, &st)));
  say("btowc %d %d wctob %d %d", (int)btowc('a'), (int)btowc(0xe9), wctob(L'a'), wctob(0xe9));
  say("mbtowc %d %d %d", mbtowc(&w, "\xc3\xa9", 2), mbtowc(&w, "\xc3", 1), mbtowc(nullptr, nullptr, 0));
  locale_t u = newlocale(LC_ALL_MASK, "C.UTF-8", nullptr);
  // Every character, by class: the two sides' Unicode tables are of different years.
  struct { const char *n; int (*f)(wint_t, locale_t); } classes[] = {{"alpha", iswalpha_l}, {"blank", iswblank_l}, {"cntrl", iswcntrl_l}, {"digit", iswdigit_l}, {"lower", iswlower_l}, {"print", iswprint_l}, {"punct", iswpunct_l}, {"space", iswspace_l}, {"upper", iswupper_l}, {"xdigit", iswxdigit_l}};
  for (auto &cl : classes) { int ascii = 0, latin = 0, all = 0; for (wint_t x = 0; x < 0x110000; x++) if (cl.f(x, u)) { all++; if (x < 0x80) ascii++; else if (x < 0x250) latin++; } say("class %s ascii %d latin %d all %d", cl.n, ascii, latin, all); }
  int up = 0, down = 0, ascii = 0;
  for (wint_t x = 0; x < 0x110000; x++) { if (towupper_l(x, u) != x) { up++; if (x < 0x80) ascii++; } if (towlower_l(x, u) != x) down++; }
  say("case up %d down %d ascii %d", up, down, ascii);
  say("collate %d %d", strcoll_l("a", "B", u) > 0, wcscoll_l(L"\u00e9", L"z", u) > 0);
  std::wstring ws = L"\u00e9\u4e2d";
  std::locale::global(std::locale("en_US.UTF-8"));
  say("std::locale %s", std::locale().name().c_str());
  std::locale::global(std::locale::classic());
}

// --- Files.
static void files(const std::string &dir) {
  namespace fs = std::filesystem;
  fs::path d = fs::path(dir) / "files";
  std::error_code ec;
  fs::remove_all(d, ec);
  say("made %d again %d", fs::create_directories(d / "a/b"), fs::create_directory(d / "a", ec));
  std::string f = (d / "one").string();
  auto err = [&](const char *what, long r) { say("%s %ld errno %d", what, r, r < 0 ? errno : 0); };
  umask(022);
  int fd = open(f.c_str(), O_CREAT | O_EXCL | O_RDWR | O_CLOEXEC, 0640);
  say("open %d write %zd", fd >= 0, write(fd, "hello world", 11));
  err("exists", open(f.c_str(), O_CREAT | O_EXCL | O_RDWR, 0640));
  struct stat s = {}, s2 = {};
  say("fstat %d mode %o size %lld links %d mine %d blocks %d", fstat(fd, &s), s.st_mode, (long long)s.st_size, (int)s.st_nlink, s.st_uid == getuid(), s.st_blocks > 0);
  time_t now = time(nullptr);
  say("time %d nanoseconds %d", s.st_mtime >= now - 5 && s.st_mtime <= now + 5, s.st_mtim.tv_nsec >= 0 && s.st_mtim.tv_nsec < 1000000000);
  say("same file %d", stat(f.c_str(), &s2) == 0 && s2.st_ino == s.st_ino && s2.st_dev == s.st_dev);
  lseek(fd, 0, SEEK_SET);
  char b[64] = "";
  say("read %zd %.5s", read(fd, b, 5), b);
  err("truncate", ftruncate(fd, 4));
  err("grow", truncate(f.c_str(), 9));
  close(fd);
  err("closed", (long)read(fd, b, 1));
  fd = open(f.c_str(), O_WRONLY | O_APPEND);
  err("append", (long)write(fd, "!", 1));
  err("read a write-only one", (long)read(fd, b, 1));
  close(fd);
  say("size %ju", (uintmax_t)fs::file_size(d / "one"));
  err("missing", open((d / "none").c_str(), O_RDONLY));
  err("not a directory", open((d / "one/x").c_str(), O_RDONLY));
  err("O_DIRECTORY", open(f.c_str(), O_RDONLY | O_DIRECTORY));
  err("long name", open((d / std::string(300, 'n')).c_str(), O_RDONLY));
  symlink("loop", (d / "loop").c_str());
  err("loop", open((d / "loop").c_str(), O_RDONLY));
  symlink("one", (d / "link").c_str());
  err("O_NOFOLLOW", open((d / "link").c_str(), O_RDONLY | O_NOFOLLOW));
  say("lstat link %d stat link %d", (lstat((d / "link").c_str(), &s), S_ISLNK(s.st_mode)), (stat((d / "link").c_str(), &s), S_ISREG(s.st_mode)));
  say("readlink %zd %s", readlink((d / "link").c_str(), b, sizeof b), std::string(b, 3).c_str());
  say("canonical %d %s", fs::canonical(d / "a/../link") == fs::canonical(d / "one"), fs::read_symlink(d / "link").c_str());
  err("not empty", rmdir((d / "a").c_str()));
  err("rename over", rename((d / "a").c_str(), (d / "one").c_str()));
  fs::create_directories(d / "c/x");
  err("rename not empty", rename((d / "a").c_str(), (d / "c").c_str()));
  err("chmod", chmod(f.c_str(), 0600));
  fs::permissions(d / "one", fs::perms::owner_read, fs::perm_options::replace);
  say("permissions %o", (unsigned)fs::status(d / "one").permissions());
  fs::permissions(d / "one", fs::perms::owner_all);
  fs::last_write_time(d / "one", fs::file_time_type(std::chrono::seconds(1000000)));
  stat(f.c_str(), &s);
  say("mtime %lld", (long long)s.st_mtime);
  timespec ts[2] = {{0, UTIME_OMIT}, {2000000, 5000}};
  err("utimensat", utimensat(AT_FDCWD, f.c_str(), ts, AT_SYMLINK_NOFOLLOW));
  stat(f.c_str(), &s);
  say("mtime %lld", (long long)s.st_mtime);
  say("copy %d %ju", fs::copy_file(d / "one", d / "two"), (uintmax_t)fs::file_size(d / "two"));
  fs::create_hard_link(d / "one", d / "hard", ec);
  if (ec) say("hard link: %s", ec.message().c_str());
  else say("hard links %ju equivalent %d", (uintmax_t)fs::hard_link_count(d / "one"), fs::equivalent(d / "one", d / "hard"));
  fs::remove(d / "hard", ec);
  std::map<std::string, int> names;
  for (auto &e : fs::recursive_directory_iterator(d)) names[e.path().lexically_relative(d).string()] = (int)e.symlink_status().type();
  for (auto &[k, v] : names) say("entry %s %d", k.c_str(), v);
  DIR *dp = opendir(d.c_str());
  int count = 0, types = 0;
  while (dirent *e = readdir(dp)) { count++; types += e->d_type == DT_LNK; }
  closedir(dp);
  say("readdir %d links %d, missing %d errno %d", count, types, opendir("/nowhere") == nullptr, errno);
  { std::ofstream o(d / "stream"); o << "line one\nline " << 2 << "\n" << 0.5 << std::endl; }
  { std::ifstream in(d / "stream"); std::string a, c; double x; std::getline(in, a); std::getline(in, c); in >> x; say("stream %s, %s, %g, end %d", a.c_str(), c.c_str(), x, in.eof() || in.peek() == '\n'); }
  FILE *p = fopen((d / "stdio").c_str(), "w+e");
  fprintf(p, "%d %s %.2Lf\n", 5, "five", 5.5L);
  fputs("second\n", p);
  fputc('x', p);
  fflush(p);
  say("ftell %ld seek %d", ftell(p), fseek(p, 0, SEEK_SET));
  say("fgets %s", fgets(b, sizeof b, p) ? std::string(b, strlen(b) - 1).c_str() : "none");
  say("getc %c ungetc %c getc %c", getc(p), ungetc('S', p), getc(p));
  size_t n = fread(b, 1, sizeof b, p);
  say("fread %zu eof %d error %d close %d", n, feof(p), ferror(p), fclose(p));
  p = fopen((d / "wide").c_str(), "w");
  say("fputwc %d %d", fputwc(0xe9, p) == 0xe9, fputwc(0x1f600, p) == 0x1f600);
  fclose(p);
  p = fopen((d / "wide").c_str(), "r");
  unsigned w1 = getwc(p), w2 = getwc(p);
  say("size %ju getwc %x %x %d", (uintmax_t)fs::file_size(d / "wide"), w1, w2, getwc(p) == WEOF);
  fclose(p);
  say("fopen missing %d errno %d", fopen("/nowhere/x", "r") == nullptr, errno);
  struct statvfs v = {};
  say("statvfs %d block %d names %lu space %d", statvfs(d.c_str(), &v), v.f_bsize >= 512, v.f_namemax, fs::space(d).capacity > 0);
  int pipes[2];
  if (!pipe2(pipes, O_NONBLOCK)) { err("empty pipe", (long)read(pipes[0], b, 1)); close(pipes[0]); close(pipes[1]); }
  say("pathconf %ld %ld", pathconf(d.c_str(), _PC_PATH_MAX), pathconf(d.c_str(), _PC_NAME_MAX));
  say("isatty %d errno %d", isatty(open("/dev/null", O_RDONLY)), errno);
  say("tmp %d cwd %d", !fs::temp_directory_path(ec).empty() || ec, !fs::current_path().empty());
  say("removed %ju left %d", (uintmax_t)fs::remove_all(d), fs::exists(d));
}

// --- Clocks, memory, the rest.
static void rest() {
  using namespace std::chrono;
  auto a = steady_clock::now();
  std::this_thread::sleep_for(milliseconds(30));
  auto took = steady_clock::now() - a;
  say("sleep %d %d", took >= milliseconds(30), took < seconds(3));
  timespec t = {}, m1 = {}, m2 = {}, c = {};
  for (int k : {CLOCK_REALTIME, CLOCK_MONOTONIC, CLOCK_PROCESS_CPUTIME_ID, CLOCK_THREAD_CPUTIME_ID, CLOCK_MONOTONIC_RAW, CLOCK_REALTIME_COARSE, CLOCK_MONOTONIC_COARSE, CLOCK_BOOTTIME}) say("clock %d %d %d", k, clock_gettime(k, &t), t.tv_sec > 0 || t.tv_nsec > 0);
  errno = 0;
  say("no clock %d errno %d", clock_gettime(999, &t), errno);
  clock_gettime(CLOCK_REALTIME, &t);
  say("real time %d", llabs(duration_cast<seconds>(system_clock::now().time_since_epoch()).count() - t.tv_sec) <= 1 && t.tv_sec > 1760000000);
  clock_gettime(CLOCK_MONOTONIC, &m1);
  clock_gettime(CLOCK_THREAD_CPUTIME_ID, &c);
  clock_gettime(CLOCK_MONOTONIC, &m2);
  say("forward %d, thread time is less %d", m2.tv_sec > m1.tv_sec || (m2.tv_sec == m1.tv_sec && m2.tv_nsec >= m1.tv_nsec), c.tv_sec < m1.tv_sec);
  void *p = nullptr;
  int r = posix_memalign(&p, 4096, 100);
  say("memalign %d %d bad %d", r, (int)((uintptr_t)p % 4096), posix_memalign(&p, 3, 1));
  p = malloc(10);
  say("realloc to nothing %d", realloc(p, 0) == nullptr);
  struct alignas(256) Wide { char x[256]; };
  std::vector<std::unique_ptr<Wide>> ws;
  int off = 0;
  for (int i = 0; i < 50; i++) { ws.push_back(std::make_unique<Wide>()); off += (uintptr_t)ws.back().get() % 256 != 0; }
  say("aligned new %d off", off);
  std::random_device rd;
  say("random %d entropy %g", rd() != rd() || rd() != rd(), rd.entropy());
  Dl_info info = {};
  int found = dladdr((void *)part_add, &info);
  say("dladdr %d %s", found, info.dli_sname ? info.dli_sname : "none");
  struct Seen { int own, headers; } seen = {};
  dl_iterate_phdr([](dl_phdr_info *i, size_t, void *d) { auto *s = (Seen *)d; if (strstr(i->dlpi_name, "libloadertest.so")) { s->own++; s->headers = i->dlpi_phnum > 3; } return 0; }, &seen);
  say("dl_iterate_phdr %d %d", seen.own, seen.headers);
  void *h = dlopen("libpart.so", RTLD_NOW), *y = h ? dlsym(h, "part_add") : nullptr;
  say("dlopen %d dlsym %d missing %d", h != nullptr, y == (void *)part_add, dlopen("libnowhere.so", RTLD_NOW) == nullptr);
  say("dlerror %d %d", dlerror() != nullptr, dlerror() == nullptr);
  volatile double one = 1; // so that the compiler doesn't work them out
  double x[] = {sin(one), cos(one), tan(one), exp(one), log(one * 10), pow(one * 2, 0.5), atan2(one, 2), cbrt(one * 3), tgamma(one * 4.5), sinh(one), erf(one / 2), fmod(one * 7, 2.5), log1p(one * 1e-10), hypot(one * 3, 4)};
  const char *names[] = {"sin", "cos", "tan", "exp", "log", "pow", "atan2", "cbrt", "tgamma", "sinh", "erf", "fmod", "log1p", "hypot"};
  for (int i = 0; i < 14; i++) say("math %s %s", names[i], hex(&x[i], 8).c_str());
  __android_log_print(ANDROID_LOG_INFO, "loadertest", "a line with %d and %Lf", 5, 1.5L);
  std::mt19937 g(5489);
  say("mt %u", (unsigned)g());
  __atomic_fetch_add(&part_loads, 0, __ATOMIC_SEQ_CST);
}

// --- What Java sees.
#define IN jboolean z, jbyte b, jchar c, jshort s, jint i, jlong j, jfloat f, jdouble d, jstring l, jboolean z2, jbyte b2, jchar c2, jshort s2, jint i2, jlong j2, jfloat f2, jdouble d2, \
  jfloat f3, jdouble d3, jfloat f4, jdouble d4, jfloat f5, jdouble d5, jfloat f6, jbyte b3, jstring l2, jboolean z3, jdouble d6
#define IN_NAMES z, b, c, s, i, j, f, d, l, z2, b2, c2, s2, i2, j2, f2, d2, f3, d3, f4, d4, f5, d5, f6, b3, l2, z3, d6
#define IN_SIG "(ZBCSIJFDLjava/lang/String;ZBCSIJFDFDFDFDFBLjava/lang/String;ZD)"
static void keep(JNIEnv *e, IN) {
  char t[1024];
  snprintf(t, sizeof t, "%d %d %d %d %d %lld %g %g %s %d %d %d %d %d %lld %g %g %g %g %g %g %g %g %g %d %s %d %g", z, b, c, s, i, (long long)j, f, d, str(e, l).c_str(), z2, b2, c2, s2, i2, (long long)j2,
           f2, d2, f3, d3, f4, d4, f5, d5, f6, b3, str(e, l2).c_str(), z3, d6);
  last = t;
}
static void inV(JNIEnv *e, jclass, IN) { keep(e, IN_NAMES); }
static jbyte inB(JNIEnv *e, jclass, IN) { keep(e, IN_NAMES); return b3; }
static jfloat inF(JNIEnv *e, jclass, IN) { keep(e, IN_NAMES); return f6; }
static jstring inL(JNIEnv *e, jobject, IN) { keep(e, IN_NAMES); return e->NewStringUTF(last.c_str()); }
static jdouble fast(JNIEnv *, jclass, jint a, jlong b, jint c, jlong d, jint e, jlong f, jint g, jlong h, jbyte i, jint j, jshort k) { return a + b * 10. + c * 100. + d * 1000. + e * 1e4 + f * 1e5 + g * 1e6 + h * 1e7 + i * 1e8 + j * 1e10 + k * 1e12; }
static jdouble critical(jint a, jlong b, jint c, jlong d, jint e, jlong f, jint g, jlong h, jbyte i, jint j, jshort k, jfloat x) { return fast(nullptr, nullptr, a, b, c, d, e, f, g, h, i, j, k) + x; }
__attribute__((naked)) static void dirty() { __asm__("movz w0, #0xff01\n movk w0, #0x1234, lsl #16\n ret"); }
static jint nothing(JNIEnv *, jclass, jint i) { return i + 1; }

extern "C" JNIEXPORT jboolean JNICALL Java_loadertest_Lib_named(JNIEnv *, jclass, jboolean z) { return !z; }
extern "C" JNIEXPORT jstring JNICALL Java_loadertest_Lib_under_1score(JNIEnv *e, jclass, jint i, jstring s) { return e->NewStringUTF((str(e, s) + std::to_string(i)).c_str()); }
extern "C" JNIEXPORT jint JNICALL Java_loadertest_Lib_over__I(JNIEnv *, jclass, jint i) { return i * 2; }
extern "C" JNIEXPORT jint JNICALL Java_loadertest_Lib_over__Ljava_lang_String_2(JNIEnv *e, jclass, jstring s) { return e->GetStringLength(s); }

__attribute__((noinline)) static void fill(volatile char *p, int n) { for (int i = 0; i < n; i++) p[i] = 1; }
__attribute__((noinline)) static int smashed(int n) { char b[16]; fill(b, n); return b[3]; }

static jstring run(JNIEnv *e, jclass, jstring group, jstring dir) {
  std::string g = str(e, group);
  text.clear();
  if (g == "last") return e->NewStringUTF(last.c_str());
  if (g == "calls") calls(e);
  else if (g == "threads") threads();
  else if (g == "exceptions") exceptions(SHARED);
  else if (g == "words") words();
  else if (g == "locales") locales();
  else if (g == "files") files(str(e, dir));
  else if (g == "rest") rest();
  else if (g == "uncaught") throw std::runtime_error("nobody catches this");
  else if (g == "uncaught thread") std::thread([] { throw Odd(3); }).join();
  else if (g == "smash") say("smashed %d", smashed(48));
  else if (g == "native throw") { e->ThrowNew(e->FindClass("java/lang/RuntimeException"), "from C++"); return nullptr; }
  else if (g == "missing") say("page %d", getpagesize() >= 4096); // one that the host layer doesn't have
  else say("no group %s", g.c_str());
  // Text outside UTF-8 or plain characters would end the run on Android.
  jbyteArray raw = e->NewByteArray((jsize)text.size());
  e->SetByteArrayRegion(raw, 0, (jsize)text.size(), (const jbyte *)text.data());
  jclass string = e->FindClass("java/lang/String");
  return (jstring)e->NewObject(string, e->GetMethodID(string, "<init>", "([BLjava/lang/String;)V"), raw, e->NewStringUTF("UTF-8"));
}

extern "C" JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *v, void *) {
  vm = v;
  JNIEnv *e;
  if (v->GetEnv((void **)&e, JNI_VERSION_1_6)) return -1;
  jclass lib = e->FindClass("loadertest/Lib");
  if (!lib) return -1;
  const JNINativeMethod m[] = {
    {"run", "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;", (void *)run},
    {"inV", IN_SIG "V", (void *)inV}, {"inB", IN_SIG "B", (void *)inB}, {"inF", IN_SIG "F", (void *)inF}, {"inL", IN_SIG "Ljava/lang/String;", (void *)inL},
    {"fast", "(IJIJIJIJBIS)D", (void *)fast}, {"critical", "(IJIJIJIJBISF)D", (void *)critical},
    {"dirtyZ", "()Z", (void *)dirty}, {"dirtyB", "()B", (void *)dirty}, {"dirtyC", "()C", (void *)dirty}, {"dirtyS", "()S", (void *)dirty},
    {"nothing", "(I)I", (void *)nothing}};
  return e->RegisterNatives(lib, m, sizeof m / sizeof *m) ? -1 : JNI_VERSION_1_6;
}
