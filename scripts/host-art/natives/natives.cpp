// Framework natives layoutlib's library leaves out. Its macOS build has none for
// android.os.MessageQueue (so Looper and Handler), android.os.Parcel (so Bundle, Intent and anything
// else that is parceled) and android.os.Binder (whose caller's identity every Looper clears), which
// its Linux build has. 16.0.1 has none for android.os.Trace
// (which SQLite asks) and android.os.Process (which HandlerThread asks) on either: here tracing is
// off and a thread's priority stays as it is. lib.sh builds this when the library's accepted class
// list lacks one of these, and FrameworkProbe loads it after that library.
//
// JNI_OnLoad registers the classes named by -Dsimee_native_classes, method by method: one that an
// API level lacks is skipped, and one missing here stays an UnsatisfiedLinkError that names it.
// Every native takes (JNIEnv*, jclass, ...), @CriticalNative ones too: uncritical.py has ART call
// them so.
//
// What a Parcel holds: ints, longs, floats, doubles, strings, byte arrays and blobs in the layout a
// device uses (little endian, each padded to four bytes), and binders and file descriptors as
// objects of this process. There is no binder driver here: nothing crosses a process.
#include <fcntl.h>
#include <jni.h>
#include <poll.h>
#include <unistd.h>

#include <atomic>
#include <cerrno>
#include <cstdint>
#include <cstring>
#include <map>
#include <mutex>
#include <string>
#include <vector>

namespace {

void Throw(JNIEnv* env, const char* cls, const char* message) {
  if (env->ExceptionCheck()) return;
  if (jclass c = env->FindClass(cls)) env->ThrowNew(c, message);
}

// ---- android.os.MessageQueue: a pipe to wake poll(2), and the descriptors a queue watches.

// MessageQueue.OnFileDescriptorEventListener's events.
constexpr int kInput = 1, kOutput = 2, kError = 4;

jmethodID g_dispatch_events;

struct Queue {
  int wake_read = -1, wake_write = -1;
  std::atomic<bool> polling{false};
  std::mutex lock;  // guards watched: other threads add and remove descriptors
  std::map<int, int> watched;
};

Queue* AsQueue(jlong p) { return reinterpret_cast<Queue*>(p); }

jlong QueueInit(JNIEnv* env, jclass) {
  int fds[2];
  if (pipe(fds) != 0) {
    Throw(env, "java/lang/RuntimeException", "MessageQueue: no pipe to wake it with");
    return 0;
  }
  for (int fd : fds) {
    fcntl(fd, F_SETFL, O_NONBLOCK);
    fcntl(fd, F_SETFD, FD_CLOEXEC);
  }
  auto* q = new Queue;
  q->wake_read = fds[0];
  q->wake_write = fds[1];
  return reinterpret_cast<jlong>(q);
}

void QueueDestroy(JNIEnv*, jclass, jlong p) {
  Queue* q = AsQueue(p);
  close(q->wake_read);
  close(q->wake_write);
  delete q;
}

void QueueWake(JNIEnv*, jclass, jlong p) {
  // A full pipe means a wake is already waiting.
  while (write(AsQueue(p)->wake_write, "w", 1) == -1 && errno == EINTR) {
  }
}

jboolean QueueIsPolling(JNIEnv*, jclass, jlong p) { return AsQueue(p)->polling; }

void QueueSetEvents(JNIEnv* env, jclass, jlong p, jint fd, jint events) {
  Queue* q = AsQueue(p);
  {
    std::lock_guard<std::mutex> hold(q->lock);
    if (events == 0) {
      q->watched.erase(fd);
    } else {
      q->watched[fd] = events;
    }
  }
  QueueWake(env, nullptr, p);  // a poll under way watches the old set
}

void QueuePollOnce(JNIEnv* env, jobject self, jlong p, jint timeout_ms) {
  Queue* q = AsQueue(p);
  std::vector<pollfd> fds{{q->wake_read, POLLIN, 0}};
  {
    std::lock_guard<std::mutex> hold(q->lock);
    for (auto [fd, events] : q->watched) {
      short want = 0;
      if (events & kInput) want |= POLLIN;
      if (events & kOutput) want |= POLLOUT;
      fds.push_back({fd, want, 0});
    }
  }
  q->polling = true;
  int ready = poll(fds.data(), static_cast<nfds_t>(fds.size()), timeout_ms);
  q->polling = false;
  if (ready <= 0) return;  // timed out or interrupted: MessageQueue.next asks again
  if (fds[0].revents != 0) {
    char drained[64];
    while (read(q->wake_read, drained, sizeof drained) > 0) {
    }
  }
  for (size_t i = 1; i < fds.size(); i++) {
    int events = 0;
    if (fds[i].revents & POLLIN) events |= kInput;
    if (fds[i].revents & POLLOUT) events |= kOutput;
    if (fds[i].revents & (POLLERR | POLLHUP | POLLNVAL)) events |= kError;
    if (events == 0) continue;
    int fd = fds[i].fd;
    {
      std::lock_guard<std::mutex> hold(q->lock);
      auto it = q->watched.find(fd);
      if (it == q->watched.end()) continue;  // an earlier listener removed it
    }
    int next = env->CallIntMethod(self, g_dispatch_events, fd, events);
    if (env->ExceptionCheck()) return;
    std::lock_guard<std::mutex> hold(q->lock);
    if (next == 0) {
      q->watched.erase(fd);
    } else if (auto it = q->watched.find(fd); it != q->watched.end()) {
      it->second = next;
    }
  }
}

// ---- android.os.Parcel

constexpr size_t kObjectSize = 24;                // flat_binder_object
constexpr size_t kBinderSize = kObjectSize + 4;   // and its stability
constexpr jint kInterfaceHeader = 0x53595354;     // 'SYST'
constexpr jint kNoWorkSource = -1;

std::atomic<jlong> g_parcels{0};

// A binder (a global reference) or a file descriptor written at an offset.
struct Object {
  jobject binder = nullptr;
  int fd = -1;
};

struct Parcel {
  std::vector<uint8_t> data;
  size_t pos = 0;
  std::map<size_t, Object> objects;
  bool allow_fds = true;
  bool has_header = false;  // starts with an interface token
};

Parcel* AsParcel(jlong p) { return reinterpret_cast<Parcel*>(p); }

size_t Pad(size_t n) { return (n + 3) & ~size_t{3}; }

size_t Available(const Parcel* p) { return p->pos < p->data.size() ? p->data.size() - p->pos : 0; }

void Drop(JNIEnv* env, Object& o) {
  if (o.binder != nullptr) env->DeleteGlobalRef(o.binder);
  if (o.fd >= 0) close(o.fd);
}

void Clear(JNIEnv* env, Parcel* p) {
  for (auto& [at, o] : p->objects) Drop(env, o);
  p->objects.clear();
  p->data.clear();
  p->pos = 0;
  p->has_header = false;
}

// Room for `n` bytes (padded, the padding zero) at the position, which moves past them; what was
// there is overwritten, an object included.
uint8_t* Reserve(JNIEnv* env, Parcel* p, size_t n) {
  size_t at = p->pos, end = at + Pad(n);
  if (end > p->data.size()) p->data.resize(end);
  for (auto it = p->objects.lower_bound(at); it != p->objects.end() && it->first < end;) {
    Drop(env, it->second);
    it = p->objects.erase(it);
  }
  memset(p->data.data() + at, 0, end - at);
  p->pos = end;
  return p->data.data() + at;
}

// The next `n` bytes, the position moving past them and their padding; null when there are fewer.
const uint8_t* Take(Parcel* p, size_t n) {
  if (n > Available(p) || Pad(n) > Available(p)) return nullptr;
  const uint8_t* at = p->data.data() + p->pos;
  p->pos += Pad(n);
  return at;
}

template <typename T>
void Put(JNIEnv* env, Parcel* p, T v) {
  memcpy(Reserve(env, p, sizeof v), &v, sizeof v);
}

template <typename T>
T Get(Parcel* p) {
  T v{};
  if (const uint8_t* at = Take(p, sizeof v)) memcpy(&v, at, sizeof v);
  return v;
}

template <typename T>
jint ParcelWrite(JNIEnv* env, jclass, jlong p, T v) {
  Put(env, AsParcel(p), v);
  return 0;  // OK
}

template <typename T>
T ParcelRead(JNIEnv*, jclass, jlong p) {
  return Get<T>(AsParcel(p));
}

jlong ParcelCreate(JNIEnv*, jclass) {
  g_parcels++;
  return reinterpret_cast<jlong>(new Parcel);
}

void ParcelFreeBuffer(JNIEnv* env, jclass, jlong p) { Clear(env, AsParcel(p)); }

void ParcelDestroy(JNIEnv* env, jclass, jlong p) {
  Clear(env, AsParcel(p));
  delete AsParcel(p);
  g_parcels--;
}

jlong ParcelGlobalCount(JNIEnv*, jclass) { return g_parcels; }
jlong ParcelZero(JNIEnv*, jclass) { return 0; }
jlong ParcelNoAshmem(JNIEnv*, jclass, jlong) { return 0; }
void ParcelMarkSensitive(JNIEnv*, jclass, jlong) {}
void ParcelMarkForBinder(JNIEnv*, jclass, jlong, jobject) {}
jboolean ParcelIsForRpc(JNIEnv*, jclass, jlong) { return JNI_FALSE; }

jint ParcelSize(JNIEnv*, jclass, jlong p) { return static_cast<jint>(AsParcel(p)->data.size()); }
jint ParcelAvail(JNIEnv*, jclass, jlong p) { return static_cast<jint>(Available(AsParcel(p))); }
jint ParcelPosition(JNIEnv*, jclass, jlong p) { return static_cast<jint>(AsParcel(p)->pos); }
jint ParcelCapacity(JNIEnv*, jclass, jlong p) { return static_cast<jint>(AsParcel(p)->data.capacity()); }

void ParcelSetPosition(JNIEnv*, jclass, jlong p, jint pos) { AsParcel(p)->pos = pos < 0 ? 0 : pos; }

void ParcelSetCapacity(JNIEnv*, jclass, jlong p, jint n) {
  if (n > 0) AsParcel(p)->data.reserve(n);
}

void ParcelSetSize(JNIEnv* env, jclass, jlong ptr, jint n) {
  Parcel* p = AsParcel(ptr);
  size_t size = n < 0 ? 0 : n;
  for (auto it = p->objects.lower_bound(size); it != p->objects.end();) {
    Drop(env, it->second);
    it = p->objects.erase(it);
  }
  p->data.resize(size);
  if (p->pos > size) p->pos = size;
}

jboolean ParcelPushAllowFds(JNIEnv*, jclass, jlong p, jboolean allow) {
  bool before = AsParcel(p)->allow_fds;
  if (!allow) AsParcel(p)->allow_fds = false;
  return before;
}

void ParcelRestoreAllowFds(JNIEnv*, jclass, jlong p, jboolean before) { AsParcel(p)->allow_fds = before; }

// Whether b[off, off + len) is inside the array; an exception is pending when it isn't.
bool InArray(JNIEnv* env, jbyteArray b, jint off, jint len) {
  if (off >= 0 && len >= 0 && off <= env->GetArrayLength(b) - len) return true;
  Throw(env, "java/lang/ArrayIndexOutOfBoundsException", "Parcel: range outside the array");
  return false;
}

void ParcelWriteByteArray(JNIEnv* env, jclass, jlong ptr, jbyteArray b, jint off, jint len) {
  Parcel* p = AsParcel(ptr);
  if (b == nullptr) return Put<jint>(env, p, -1);
  if (!InArray(env, b, off, len)) return;
  Put(env, p, len);
  env->GetByteArrayRegion(b, off, len, reinterpret_cast<jbyte*>(Reserve(env, p, len)));
}

void ParcelWriteBlob(JNIEnv* env, jclass, jlong ptr, jbyteArray b, jint off, jint len) {
  Parcel* p = AsParcel(ptr);
  if (b == nullptr) return Put<jint>(env, p, -1);
  if (!InArray(env, b, off, len)) return;
  Put(env, p, len);
  Put<jint>(env, p, 0);  // BLOB_INPLACE
  env->GetByteArrayRegion(b, off, len, reinterpret_cast<jbyte*>(Reserve(env, p, len)));
}

// The next `len` bytes as an array; null when there are fewer.
jbyteArray TakeArray(JNIEnv* env, Parcel* p, jint len) {
  const uint8_t* at = len < 0 ? nullptr : Take(p, len);
  if (at == nullptr) return nullptr;
  jbyteArray out = env->NewByteArray(len);
  if (out != nullptr) env->SetByteArrayRegion(out, 0, len, reinterpret_cast<const jbyte*>(at));
  return out;
}

jbyteArray ParcelCreateByteArray(JNIEnv* env, jclass, jlong ptr) {
  Parcel* p = AsParcel(ptr);
  return TakeArray(env, p, Get<jint>(p));
}

jbyteArray ParcelReadBlob(JNIEnv* env, jclass, jlong ptr) {
  Parcel* p = AsParcel(ptr);
  jint len = Get<jint>(p);
  if (len < 0) return nullptr;
  Get<jint>(p);
  return TakeArray(env, p, len);
}

jboolean ParcelReadByteArray(JNIEnv* env, jclass, jlong ptr, jbyteArray dest, jint dest_len) {
  Parcel* p = AsParcel(ptr);
  jint len = Get<jint>(p);
  if (dest == nullptr || len < 0 || len != dest_len || env->GetArrayLength(dest) < len) return JNI_FALSE;
  const uint8_t* at = Take(p, len);
  if (at == nullptr) return JNI_FALSE;
  env->SetByteArrayRegion(dest, 0, len, reinterpret_cast<const jbyte*>(at));
  return JNI_TRUE;
}

void ParcelWriteString8(JNIEnv* env, jclass, jlong ptr, jstring s) {
  Parcel* p = AsParcel(ptr);
  if (s == nullptr) return Put<jint>(env, p, -1);
  jsize bytes = env->GetStringUTFLength(s);
  Put<jint>(env, p, bytes);
  env->GetStringUTFRegion(s, 0, env->GetStringLength(s), reinterpret_cast<char*>(Reserve(env, p, size_t(bytes) + 1)));
}

jstring ParcelReadString8(JNIEnv* env, jclass, jlong ptr) {
  Parcel* p = AsParcel(ptr);
  jint bytes = Get<jint>(p);
  const uint8_t* at = bytes < 0 ? nullptr : Take(p, size_t(bytes) + 1);
  if (at == nullptr || at[bytes] != 0) return nullptr;
  return env->NewStringUTF(reinterpret_cast<const char*>(at));
}

void ParcelWriteString16(JNIEnv* env, jclass, jlong ptr, jstring s) {
  Parcel* p = AsParcel(ptr);
  if (s == nullptr) return Put<jint>(env, p, -1);
  jsize chars = env->GetStringLength(s);
  Put<jint>(env, p, chars);
  env->GetStringRegion(s, 0, chars, reinterpret_cast<jchar*>(Reserve(env, p, (size_t(chars) + 1) * 2)));
}

jstring ParcelReadString16(JNIEnv* env, jclass, jlong ptr) {
  Parcel* p = AsParcel(ptr);
  jint chars = Get<jint>(p);
  const uint8_t* at = chars < 0 ? nullptr : Take(p, (size_t(chars) + 1) * 2);
  return at == nullptr ? nullptr : env->NewString(reinterpret_cast<const jchar*>(at), chars);
}

void ParcelWriteBinder(JNIEnv* env, jclass, jlong ptr, jobject binder) {
  Parcel* p = AsParcel(ptr);
  size_t at = p->pos;
  Reserve(env, p, kBinderSize);
  if (binder != nullptr) p->objects[at] = {env->NewGlobalRef(binder), -1};
}

jobject ParcelReadBinder(JNIEnv* env, jclass, jlong ptr) {
  Parcel* p = AsParcel(ptr);
  auto it = p->objects.find(p->pos);
  if (Take(p, kBinderSize) == nullptr || it == p->objects.end() || it->second.binder == nullptr) return nullptr;
  return env->NewLocalRef(it->second.binder);
}

void ParcelWriteFd(JNIEnv* env, jclass, jlong ptr, jobject file) {
  Parcel* p = AsParcel(ptr);
  if (!p->allow_fds) return Throw(env, "java/lang/RuntimeException", "Not allowed to write file descriptors here");
  jfieldID field = env->GetFieldID(env->GetObjectClass(file), "descriptor", "I");
  if (field == nullptr) return;
  int fd = fcntl(env->GetIntField(file, field), F_DUPFD_CLOEXEC, 0);
  if (fd < 0) return Throw(env, "java/lang/RuntimeException", "Parcel: can't duplicate the file descriptor");
  size_t at = p->pos;
  Reserve(env, p, kObjectSize);
  p->objects[at] = {nullptr, fd};
}

jobject ParcelReadFd(JNIEnv* env, jclass, jlong ptr) {
  Parcel* p = AsParcel(ptr);
  auto it = p->objects.find(p->pos);
  if (Take(p, kObjectSize) == nullptr || it == p->objects.end() || it->second.fd < 0) return nullptr;
  int fd = fcntl(it->second.fd, F_DUPFD_CLOEXEC, 0);
  jclass cls = env->FindClass("java/io/FileDescriptor");
  jobject file = env->NewObject(cls, env->GetMethodID(cls, "<init>", "()V"));
  if (file == nullptr || fd < 0) return nullptr;
  env->SetIntField(file, env->GetFieldID(cls, "descriptor", "I"), fd);
  return file;
}

jboolean HasObjects(const Parcel* p, bool fds, size_t from, size_t to) {
  for (auto it = p->objects.lower_bound(from); it != p->objects.end() && it->first < to; ++it) {
    if ((it->second.fd >= 0) == fds) return JNI_TRUE;
  }
  return JNI_FALSE;
}

template <bool kFds>
jboolean ParcelHas(JNIEnv*, jclass, jlong p) {
  return HasObjects(AsParcel(p), kFds, 0, SIZE_MAX);
}

// Whether [off, off + len) is inside the parcel; an exception is pending when it isn't.
bool InParcel(JNIEnv* env, const Parcel* p, jint off, jint len) {
  if (off >= 0 && len >= 0 && size_t(off) + size_t(len) <= p->data.size()) return true;
  Throw(env, "java/lang/IllegalArgumentException", "Parcel: range outside the parcel");
  return false;
}

template <bool kFds>
jboolean ParcelHasInRange(JNIEnv* env, jclass, jlong p, jint off, jint len) {
  if (!InParcel(env, AsParcel(p), off, len)) return JNI_FALSE;
  return HasObjects(AsParcel(p), kFds, off, size_t(off) + size_t(len));
}

jbyteArray ParcelMarshall(JNIEnv* env, jclass, jlong ptr) {
  Parcel* p = AsParcel(ptr);
  if (!p->objects.empty()) {
    Throw(env, "java/lang/RuntimeException", "Tried to marshall a Parcel that contains objects (binders or FDs).");
    return nullptr;
  }
  auto size = static_cast<jsize>(p->data.size());
  jbyteArray out = env->NewByteArray(size);
  if (out != nullptr) env->SetByteArrayRegion(out, 0, size, reinterpret_cast<const jbyte*>(p->data.data()));
  return out;
}

void ParcelUnmarshall(JNIEnv* env, jclass, jlong ptr, jbyteArray b, jint off, jint len) {
  Parcel* p = AsParcel(ptr);
  if (b == nullptr || !InArray(env, b, off, len)) return;
  Clear(env, p);
  p->data.resize(len);
  env->GetByteArrayRegion(b, off, len, reinterpret_cast<jbyte*>(p->data.data()));
  p->pos = p->data.size();
}

jint ParcelCompare(JNIEnv*, jclass, jlong a, jlong b) {
  const auto &x = AsParcel(a)->data, &y = AsParcel(b)->data;
  if (x.size() != y.size()) return x.size() < y.size() ? -1 : 1;
  return x.empty() ? 0 : memcmp(x.data(), y.data(), x.size());
}

jboolean ParcelCompareInRange(JNIEnv* env, jclass, jlong a, jint a_off, jlong b, jint b_off, jint len) {
  Parcel *x = AsParcel(a), *y = AsParcel(b);
  if (!InParcel(env, x, a_off, len) || !InParcel(env, y, b_off, len)) return JNI_FALSE;
  return len == 0 || memcmp(x->data.data() + a_off, y->data.data() + b_off, len) == 0;
}

void ParcelAppendFrom(JNIEnv* env, jclass, jlong to_ptr, jlong from_ptr, jint off, jint len) {
  Parcel *to = AsParcel(to_ptr), *from = AsParcel(from_ptr);
  if (!InParcel(env, from, off, len) || len == 0) return;
  // Copied out first: a parcel can be appended to itself.
  std::vector<uint8_t> bytes(from->data.begin() + off, from->data.begin() + off + len);
  std::map<size_t, Object> objects;
  size_t at = to->pos;
  for (auto it = from->objects.lower_bound(off); it != from->objects.end() && it->first < size_t(off) + size_t(len); ++it) {
    const Object& o = it->second;
    objects[at + it->first - off] = {o.binder == nullptr ? nullptr : env->NewGlobalRef(o.binder),
                                     o.fd < 0 ? -1 : fcntl(o.fd, F_DUPFD_CLOEXEC, 0)};
  }
  memcpy(Reserve(env, to, bytes.size()), bytes.data(), bytes.size());
  to->objects.insert(objects.begin(), objects.end());
}

// The header: a strict mode policy, the work source's uid and a marker, then the interface's name.
void ParcelWriteToken(JNIEnv* env, jclass cls, jlong ptr, jstring name) {
  Parcel* p = AsParcel(ptr);
  p->has_header = p->pos == 0;
  Put<jint>(env, p, 0);
  Put<jint>(env, p, kNoWorkSource);
  Put<jint>(env, p, kInterfaceHeader);
  ParcelWriteString16(env, cls, ptr, name);
}

void ParcelEnforce(JNIEnv* env, jclass cls, jlong ptr, jstring name) {
  Parcel* p = AsParcel(ptr);
  Get<jint>(p);
  Get<jint>(p);
  if (Get<jint>(p) == kInterfaceHeader) {
    jstring got = ParcelReadString16(env, cls, ptr);
    jmethodID equals = env->GetMethodID(env->FindClass("java/lang/Object"), "equals", "(Ljava/lang/Object;)Z");
    if (got != nullptr && env->CallBooleanMethod(got, equals, name)) return;
  }
  Throw(env, "java/lang/SecurityException", "Binder invocation to an incorrect interface");
}

jint ParcelWorkSource(JNIEnv*, jclass, jlong ptr) {
  Parcel* p = AsParcel(ptr);
  jint uid = kNoWorkSource;
  if (p->has_header && p->data.size() >= 8) memcpy(&uid, p->data.data() + 4, sizeof uid);
  return uid;
}

jboolean ParcelReplaceWorkSource(JNIEnv*, jclass, jlong ptr, jint uid) {
  Parcel* p = AsParcel(ptr);
  if (!p->has_header || p->data.size() < 8) return JNI_FALSE;
  memcpy(p->data.data() + 4, &uid, sizeof uid);
  return JNI_TRUE;
}

void ParcelSignalError(JNIEnv* env, jclass, jint error) {
  if (error != 0) Throw(env, "java/lang/RuntimeException", ("Parcel error " + std::to_string(error)).c_str());
}

// ---- android.os.Binder: this process is every call's caller, and an identity is only remembered.

struct Caller {
  jint uid = static_cast<jint>(getuid());
  jint pid = getpid();
  jint work_source = kNoWorkSource;
  jint strict_mode = 0;
  bool is_explicit = false;
};
thread_local Caller t_caller;

jint CallingPid(JNIEnv*, jclass) { return t_caller.pid; }
jint CallingUid(JNIEnv*, jclass) { return t_caller.uid; }
jboolean NotInTransaction(JNIEnv*, jclass) { return JNI_FALSE; }

// The token as IPCThreadState packs it, without its SELinux bit: uid, whether it was set, pid.
constexpr jlong kExplicit = jlong{1} << 30;

jlong ClearIdentity(JNIEnv*, jclass) {
  jlong token = (jlong{t_caller.uid} << 32) | (t_caller.is_explicit ? kExplicit : 0) | t_caller.pid;
  t_caller.uid = static_cast<jint>(getuid());
  t_caller.pid = getpid();
  t_caller.is_explicit = true;
  return token;
}

void RestoreIdentity(JNIEnv*, jclass, jlong token) {
  t_caller.uid = static_cast<jint>(token >> 32);
  t_caller.is_explicit = (token & kExplicit) != 0;
  t_caller.pid = static_cast<jint>(token & (kExplicit - 1));
}

jboolean HasExplicitIdentity(JNIEnv*, jclass) { return t_caller.is_explicit; }

jint StrictMode(JNIEnv*, jclass) { return t_caller.strict_mode; }
void SetStrictMode(JNIEnv*, jclass, jint policy) { t_caller.strict_mode = policy; }

jint WorkSource(JNIEnv*, jclass) { return t_caller.work_source; }

jlong SetWorkSource(JNIEnv*, jclass, jint uid) {
  jlong before = t_caller.work_source;
  t_caller.work_source = uid;
  return before;
}

jlong ClearWorkSource(JNIEnv* env, jclass cls) { return SetWorkSource(env, cls, kNoWorkSource); }
void RestoreWorkSource(JNIEnv*, jclass, jlong token) { t_caller.work_source = static_cast<jint>(token); }

void BinderNothing(JNIEnv*, jclass) {}
void BinderNothingInstance(JNIEnv*, jobject) {}
void BinderSetExtension(JNIEnv*, jobject, jobject) {}

// What a Binder object owns natively: here only an address, freed with the object.
jlong BinderHolder(JNIEnv*, jclass) { return reinterpret_cast<jlong>(new char); }
void FreeHolder(void* holder) { delete static_cast<char*>(holder); }
jlong BinderFinalizer(JNIEnv*, jclass) { return reinterpret_cast<jlong>(FreeHolder); }

// ---- android.os.Trace and android.os.Process

jboolean TraceIsEnabled(JNIEnv*, jclass, jlong) { return JNI_FALSE; }
void TraceSet(JNIEnv*, jclass, jboolean) {}
jboolean CategoryIsEnabled(JNIEnv*, jclass, jlong) { return JNI_FALSE; }
void CategoryRegister(JNIEnv*, jclass, jlong) {}
jlong CategoryExtra(JNIEnv*, jclass, jlong) { return 0; }
jlong CategoryInit(JNIEnv* env, jclass cls, jstring, jstring, jstring) { return BinderHolder(env, cls); }
void SetMyPriority(JNIEnv*, jclass, jint) {}
void SetPriority(JNIEnv*, jclass, jint, jint) {}

template <typename F>
void* P(F* f) {
  return reinterpret_cast<void*>(f);
}

const JNINativeMethod kMessageQueue[] = {
    {"nativeInit", "()J", P(QueueInit)},
    {"nativeDestroy", "(J)V", P(QueueDestroy)},
    {"nativePollOnce", "(JI)V", P(QueuePollOnce)},
    {"nativeWake", "(J)V", P(QueueWake)},
    {"nativeIsPolling", "(J)Z", P(QueueIsPolling)},
    {"nativeSetFileDescriptorEvents", "(JII)V", P(QueueSetEvents)},
};

const JNINativeMethod kBinder[] = {
    {"blockUntilThreadAvailable", "()V", P(BinderNothing)},
    {"clearCallingIdentity", "()J", P(ClearIdentity)},
    {"clearCallingWorkSource", "()J", P(ClearWorkSource)},
    {"flushPendingCommands", "()V", P(BinderNothing)},
    {"forceDowngradeToSystemStability", "()V", P(BinderNothingInstance)},
    {"getCallingPid", "()I", P(CallingPid)},
    {"getCallingUid", "()I", P(CallingUid)},
    {"getCallingWorkSourceUid", "()I", P(WorkSource)},
    {"getNativeBBinderHolder", "()J", P(BinderHolder)},
    {"getNativeFinalizer", "()J", P(BinderFinalizer)},
    {"getThreadStrictModePolicy", "()I", P(StrictMode)},
    {"hasExplicitIdentity", "()Z", P(HasExplicitIdentity)},
    {"isDirectlyHandlingTransactionNative", "()Z", P(NotInTransaction)},
    {"markVintfStability", "()V", P(BinderNothingInstance)},
    {"restoreCallingIdentity", "(J)V", P(RestoreIdentity)},
    {"restoreCallingWorkSource", "(J)V", P(RestoreWorkSource)},
    {"setCallingWorkSourceUid", "(I)J", P(SetWorkSource)},
    {"setExtensionNative", "(Landroid/os/IBinder;)V", P(BinderSetExtension)},
    {"setThreadStrictModePolicy", "(I)V", P(SetStrictMode)},
};

// The rest are only called with a tag enabled.
const JNINativeMethod kTrace[] = {
    {"nativeIsTagEnabled", "(J)Z", P(TraceIsEnabled)},
    {"nativeSetAppTracingAllowed", "(Z)V", P(TraceSet)},
    {"nativeSetTracingEnabled", "(Z)V", P(TraceSet)},
};

// MessageQueue's categories in API 36: made, never enabled, so no event is.
const JNINativeMethod kPerfettoCategory[] = {
    {"native_delete", "()J", P(BinderFinalizer)},
    {"native_get_extra_ptr", "(J)J", P(CategoryExtra)},
    {"native_init", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)J", P(CategoryInit)},
    {"native_is_enabled", "(J)Z", P(CategoryIsEnabled)},
    {"native_register", "(J)V", P(CategoryRegister)},
    {"native_unregister", "(J)V", P(CategoryRegister)},
};

// The event's extras: its static initializer asks for the finalizer.
const JNINativeMethod kPerfettoExtra[] = {
    {"native_delete", "()J", P(BinderFinalizer)},
};

const JNINativeMethod kProcess[] = {
    {"setThreadPriority", "(I)V", P(SetMyPriority)},
    {"setThreadPriority", "(II)V", P(SetPriority)},
};

const JNINativeMethod kParcel[] = {
    {"getGlobalAllocCount", "()J", P(ParcelGlobalCount)},
    {"getGlobalAllocSize", "()J", P(ParcelZero)},
    {"nativeAppendFrom", "(JJII)V", P(ParcelAppendFrom)},
    {"nativeCompareData", "(JJ)I", P(ParcelCompare)},
    {"nativeCompareDataInRange", "(JIJII)Z", P(ParcelCompareInRange)},
    {"nativeCreate", "()J", P(ParcelCreate)},
    {"nativeCreateByteArray", "(J)[B", P(ParcelCreateByteArray)},
    {"nativeDataAvail", "(J)I", P(ParcelAvail)},
    {"nativeDataCapacity", "(J)I", P(ParcelCapacity)},
    {"nativeDataPosition", "(J)I", P(ParcelPosition)},
    {"nativeDataSize", "(J)I", P(ParcelSize)},
    {"nativeDestroy", "(J)V", P(ParcelDestroy)},
    {"nativeEnforceInterface", "(JLjava/lang/String;)V", P(ParcelEnforce)},
    {"nativeFreeBuffer", "(J)V", P(ParcelFreeBuffer)},
    {"nativeGetOpenAshmemSize", "(J)J", P(ParcelNoAshmem)},
    {"nativeHasBinders", "(J)Z", P(ParcelHas<false>)},
    {"nativeHasBindersInRange", "(JII)Z", P(ParcelHasInRange<false>)},
    {"nativeHasFileDescriptors", "(J)Z", P(ParcelHas<true>)},
    {"nativeHasFileDescriptorsInRange", "(JII)Z", P(ParcelHasInRange<true>)},
    {"nativeIsForRpc", "(J)Z", P(ParcelIsForRpc)},
    {"nativeMarkForBinder", "(JLandroid/os/IBinder;)V", P(ParcelMarkForBinder)},
    {"nativeMarkSensitive", "(J)V", P(ParcelMarkSensitive)},
    {"nativeMarshall", "(J)[B", P(ParcelMarshall)},
    {"nativePushAllowFds", "(JZ)Z", P(ParcelPushAllowFds)},
    {"nativeReadBlob", "(J)[B", P(ParcelReadBlob)},
    {"nativeReadByteArray", "(J[BI)Z", P(ParcelReadByteArray)},
    {"nativeReadCallingWorkSourceUid", "(J)I", P(ParcelWorkSource)},
    {"nativeReadDouble", "(J)D", P(ParcelRead<jdouble>)},
    {"nativeReadFileDescriptor", "(J)Ljava/io/FileDescriptor;", P(ParcelReadFd)},
    {"nativeReadFloat", "(J)F", P(ParcelRead<jfloat>)},
    {"nativeReadInt", "(J)I", P(ParcelRead<jint>)},
    {"nativeReadLong", "(J)J", P(ParcelRead<jlong>)},
    {"nativeReadString16", "(J)Ljava/lang/String;", P(ParcelReadString16)},
    {"nativeReadString8", "(J)Ljava/lang/String;", P(ParcelReadString8)},
    {"nativeReadStrongBinder", "(J)Landroid/os/IBinder;", P(ParcelReadBinder)},
    {"nativeReplaceCallingWorkSourceUid", "(JI)Z", P(ParcelReplaceWorkSource)},
    {"nativeRestoreAllowFds", "(JZ)V", P(ParcelRestoreAllowFds)},
    {"nativeSetDataCapacity", "(JI)V", P(ParcelSetCapacity)},
    {"nativeSetDataPosition", "(JI)V", P(ParcelSetPosition)},
    {"nativeSetDataSize", "(JI)V", P(ParcelSetSize)},
    {"nativeSignalExceptionForError", "(I)V", P(ParcelSignalError)},
    {"nativeUnmarshall", "(J[BII)V", P(ParcelUnmarshall)},
    {"nativeWriteBlob", "(J[BII)V", P(ParcelWriteBlob)},
    {"nativeWriteByteArray", "(J[BII)V", P(ParcelWriteByteArray)},
    {"nativeWriteDouble", "(JD)I", P(ParcelWrite<jdouble>)},
    {"nativeWriteFileDescriptor", "(JLjava/io/FileDescriptor;)V", P(ParcelWriteFd)},
    {"nativeWriteFloat", "(JF)I", P(ParcelWrite<jfloat>)},
    {"nativeWriteInt", "(JI)I", P(ParcelWrite<jint>)},
    {"nativeWriteInterfaceToken", "(JLjava/lang/String;)V", P(ParcelWriteToken)},
    {"nativeWriteLong", "(JJ)I", P(ParcelWrite<jlong>)},
    {"nativeWriteString16", "(JLjava/lang/String;)V", P(ParcelWriteString16)},
    {"nativeWriteString8", "(JLjava/lang/String;)V", P(ParcelWriteString8)},
    {"nativeWriteStrongBinder", "(JLandroid/os/IBinder;)V", P(ParcelWriteBinder)},
};

template <size_t N>
bool Register(JNIEnv* env, const std::string& wanted, const char* name, const char* path, const JNINativeMethod (&methods)[N]) {
  if (wanted.find("," + std::string(name) + ",") == std::string::npos) return true;
  jclass cls = env->FindClass(path);
  if (cls == nullptr) {
    env->ExceptionClear();  // a class this API level lacks
    return true;
  }
  if (path == std::string("android/os/MessageQueue")) {
    g_dispatch_events = env->GetMethodID(cls, "dispatchEvents", "(II)I");
    if (g_dispatch_events == nullptr) return false;
  }
  for (const JNINativeMethod& m : methods) {
    if (env->RegisterNatives(cls, &m, 1) != 0) env->ExceptionClear();  // not in this API level
  }
  return true;
}

}  // namespace

extern "C" JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM* vm, void*) {
  JNIEnv* env;
  if (vm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_6) != JNI_OK) return JNI_ERR;
  jclass system = env->FindClass("java/lang/System");
  jmethodID get = env->GetStaticMethodID(system, "getProperty", "(Ljava/lang/String;)Ljava/lang/String;");
  auto value = static_cast<jstring>(env->CallStaticObjectMethod(system, get, env->NewStringUTF("simee_native_classes")));
  if (value == nullptr) return env->ExceptionCheck() ? JNI_ERR : JNI_VERSION_1_6;
  const char* chars = env->GetStringUTFChars(value, nullptr);
  std::string wanted = "," + std::string(chars) + ",";
  env->ReleaseStringUTFChars(value, chars);
  if (!Register(env, wanted, "android.os.Binder", "android/os/Binder", kBinder) ||
      !Register(env, wanted, "android.os.MessageQueue", "android/os/MessageQueue", kMessageQueue) ||
      !Register(env, wanted, "android.os.Parcel", "android/os/Parcel", kParcel) ||
      !Register(env, wanted, "android.os.PerfettoTrace$Category", "android/os/PerfettoTrace$Category", kPerfettoCategory) ||
      !Register(env, wanted, "android.os.PerfettoTrackEventExtra", "android/os/PerfettoTrackEventExtra", kPerfettoExtra) ||
      !Register(env, wanted, "android.os.Process", "android/os/Process", kProcess) ||
      !Register(env, wanted, "android.os.Trace", "android/os/Trace", kTrace)) {
    return JNI_ERR;
  }
  return JNI_VERSION_1_6;
}
