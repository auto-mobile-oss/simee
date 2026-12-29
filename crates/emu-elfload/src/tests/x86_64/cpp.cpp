// A library built with the NDK's C++ runtime, as an app's is: libc++ and its unwinder are inside it (-static-libstdc++), so
// what it needs of the host is what that runtime asks of the C library. Built by build.sh as libcpp.so.
#include <map>
#include <stdexcept>
#include <string>
#include <vector>

#define EXPORT extern "C" __attribute__((visibility("default")))

static std::map<std::string, int> seen;
static thread_local int calls = 0;

struct Guard {
  int *flag;
  explicit Guard(int *f) : flag(f) {}
  ~Guard() { ++*flag; }
};

static int work(int n, int *cleaned) {
  Guard g(cleaned);
  if (n > 5) throw std::runtime_error("too big: " + std::to_string(n));
  std::vector<int> v;
  for (int i = 0; i < n; i++) v.push_back(i * i);
  int sum = 0;
  for (int x : v) sum += x;
  return sum;
}

// A C++ exception thrown and caught inside the library, which needs the unwinder to find the library's exception tables.
// -1 and the number of cleanups that ran when it was thrown; the sum of squares when it wasn't.
EXPORT int run(int n, int *cleaned) {
  ++calls;
  try {
    return work(n, cleaned);
  } catch (const std::exception &e) {
    seen[e.what()] += 1;
    return -1;
  }
}

EXPORT int distinct_messages() { return (int)seen.size(); }
EXPORT int calls_on_this_thread() { return calls; }

// A double as text, which libc++ does with snprintf.
EXPORT int to_text(double v, char *out, int size) {
  std::string s = std::to_string(v);
  int n = (int)s.size() < size - 1 ? (int)s.size() : size - 1;
  for (int i = 0; i < n; i++) out[i] = s[i];
  out[n] = 0;
  return n;
}
