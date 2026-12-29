// share <wait in ns> <seconds>: the guest graphics driver's race in small. Two threads put entries into one std::unordered_map and take them out, under
// a lock; the first also looks its own two up without it, as vkBindImageMemory does. Between those steps each waits by the clock, as a call waits for
// the renderer. Says how often an entry that is there wasn't found, and what share of the time a lookup and a change of the other's could meet.
#include <atomic>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <mutex>
#include <thread>
#include <unordered_map>
using Clock = std::chrono::steady_clock;
static double ns(Clock::duration d) { return std::chrono::duration<double, std::nano>(d).count(); }

// Freed nodes are used again at once and never unmapped, so a lookup that strays reads a node, as with a real heap most of the time.
template <class T> struct Pool {
  using value_type = T;
  Pool() = default;
  template <class U> Pool(const Pool<U>&) {}
  static inline void* head = nullptr;
  T* allocate(size_t n) {
    if (n == 1 && head) { void* p = head; head = *(void**)p; return (T*)p; }
    return (T*)malloc(n * sizeof(T) < 16 ? 16 : n * sizeof(T));
  }
  void deallocate(T* p, size_t n) { if (n == 1) { *(void**)p = head; head = p; } }  // An old bucket array stays.
  template <class U> bool operator==(const Pool<U>&) const { return true; }
};
struct Info { uint64_t words[12]; };
using Map = std::unordered_map<uint64_t, Info, std::hash<uint64_t>, std::equal_to<uint64_t>, Pool<std::pair<const uint64_t, Info>>>;
static Map map;
static std::mutex lock;
static std::atomic<bool> stop{false};

__attribute__((noinline)) static void put(uint64_t k) { std::lock_guard<std::mutex> l(lock); map[k] = Info{{k}}; }
__attribute__((noinline)) static void drop(uint64_t k) { std::lock_guard<std::mutex> l(lock); map.erase(k); }
__attribute__((noinline)) static bool there(uint64_t k) { std::atomic_signal_fence(std::memory_order_seq_cst); auto i = map.find(k); return i != map.end() && i->second.words[0] == k; }
static void wait(double d) { const auto t = Clock::now(); while (ns(Clock::now() - t) < d) {} }

struct Count { long cycles = 0, missed = 0; };
static void cycles(Count& c, int who, double d, bool looks) {
  uint64_t n = 0;
  while (!stop) {
    // Addresses, as a heap gives them: a few that come again.
    const uint64_t a = 0x7000'0000'0000ull + (uint64_t(who) << 20) + (n * 7 % 61) * 0x140, b = a + 0x8'0000;
    n++;
    put(a); wait(d); put(b); wait(d);
    if (looks) c.missed += !there(a) + !there(b);
    drop(a); wait(d); drop(b); wait(d);
    c.cycles++;
  }
}

int main(int, char** v) {
  const double d = atof(v[1]), seconds = atof(v[2]);
  for (uint64_t k = 0; k < 20; k++) put(0x6000'0000'0000ull + k * 0x140);
  // Alone, what a lookup and a change take.
  const int N = 200000;
  long found = 0;
  auto t = Clock::now();
  for (int i = 0; i < N; i++) found += there(0x6000'0000'0000ull + (i % 20) * 0x140);
  const double look = ns(Clock::now() - t) / N;
  t = Clock::now();
  for (int i = 0; i < N; i++) { put(0x5000'0000'0000ull + (i % 61) * 0x140); drop(0x5000'0000'0000ull + (i % 61) * 0x140); }
  const double change = ns(Clock::now() - t) / N / 2;
  if (found != N) { printf("SHARE alone %ld missed\n", N - found); return 3; }
  Count c[2];
  std::thread one([&] { cycles(c[0], 1, d, true); }), two([&] { cycles(c[1], 2, d, false); });
  std::this_thread::sleep_for(std::chrono::duration<double>(seconds));
  stop = true; one.join(); two.join();
  const double other = seconds * 1e9 / c[1].cycles, share = 4 * (look + change) / other;
  printf("SHARE wait=%.0f lookups=%ld missed=%ld look=%.1f change=%.1f cycle=%.0f share=%.6f\n", d, 2 * c[0].cycles, c[0].missed, look, change, other, share);
}
