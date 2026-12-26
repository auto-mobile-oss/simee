// maprace <others> <seconds>: what the guest's Vulkan driver does with its maps, without the driver. One thread puts an entry into each of
// two maps under a lock, looks both up without it, and takes them out under it. <others> threads only put in and take out, under the lock.
// The lookup is a data race, so that it may miss an entry that is there is no fault of a CPU. How often it does is the question.
// Which entries share a bucket decides that, so every round has new keys: with the addresses of real objects a process has the same few
// for as long as it runs. An entry that a second look under the lock doesn't find either would be another matter: LOST.
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <memory>
#include <mutex>
#include <random>
#include <thread>
#include <unordered_map>
#include <vector>

struct Info { char bytes[200]; };
using Map = std::unordered_map<void*, Info>;
static std::mutex lock;
static Map images, memories;
static std::atomic<bool> stop{false};
struct Count { long rounds = 0, noImage = 0, noMemory = 0, lost = 0; };

static void* key(std::mt19937_64& r) { return reinterpret_cast<void*>(r() >> 17 << 4 | 1ull << 46); }

static void rounds(Count& c, bool looks) {
  std::mt19937_64 random{std::random_device{}()};
  while (!stop) {
    c.rounds++;
    void *image = key(random), *memory = key(random);
    { std::lock_guard<std::mutex> l(lock); images[image] = {}; }
    { std::lock_guard<std::mutex> l(lock); memories[memory] = {}; }
    if (looks) {
      bool a = memories.find(memory) == memories.end(), b = images.find(image) == images.end();
      c.noMemory += a;
      c.noImage += b;
      if (a || b) {
        std::lock_guard<std::mutex> l(lock);
        c.lost += memories.find(memory) == memories.end() || images.find(image) == images.end();
      }
    }
    { std::lock_guard<std::mutex> l(lock); images.erase(image); }
    { std::lock_guard<std::mutex> l(lock); memories.erase(memory); }
  }
}

int main(int argc, char** argv) {
  if (argc != 3) return 2;
  const int others = atoi(argv[1]);
  std::vector<Count> counts(others + 1);
  std::vector<std::thread> threads;
  // As many as a process has that draws.
  std::mt19937_64 random{std::random_device{}()};
  for (int i = 0; i < 40; i++) { images[key(random)] = {}; memories[key(random)] = {}; }
  for (int t = 0; t <= others; t++) threads.emplace_back([&, t] { rounds(counts[t], t == 0); });
  std::this_thread::sleep_for(std::chrono::seconds(atoi(argv[2])));
  stop = true;
  for (auto& t : threads) t.join();
  for (int t = 0; t <= others; t++)
    printf("MAPRACE others=%d thread %d: %ld rounds, image missed %ld times, memory %ld, LOST %ld\n", others, t, counts[t].rounds, counts[t].noImage, counts[t].noMemory, counts[t].lost);
}
