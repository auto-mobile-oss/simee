// vkrace <others> <seconds>: one thread creates an image, allocates memory for it and binds the two, as ANGLE does for a pbuffer, while
// <others> threads create and destroy images and memory of their own. Every call by itself is right, so none may fail. Says how many did.
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <map>
#include <thread>
#include <vector>
#include <vulkan/vulkan.h>

static VkDevice device;
static uint32_t type;
static std::atomic<bool> stop{false};

static void must(VkResult r, const char* what) {
  if (r != VK_SUCCESS) { printf("SETUP %s %d\n", what, r); exit(2); }
}

static VkImageCreateInfo info() {
  VkImageCreateInfo i{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
  i.imageType = VK_IMAGE_TYPE_2D;
  i.format = VK_FORMAT_R8G8B8A8_UNORM;
  i.extent = {1, 1, 1};
  i.mipLevels = i.arrayLayers = 1;
  i.samples = VK_SAMPLE_COUNT_1_BIT;
  i.tiling = VK_IMAGE_TILING_OPTIMAL;
  i.usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
  return i;
}

struct Failed { std::map<int, long> create, allocate, bind; long rounds = 0, notypes = 0; };

static void rounds(Failed& f, bool binds) {
  const VkImageCreateInfo i = info();
  while (!stop) {
    VkImage image; VkDeviceMemory memory = VK_NULL_HANDLE;
    f.rounds++;
    VkResult r = vkCreateImage(device, &i, nullptr, &image);
    if (r) { f.create[r]++; continue; }
    VkMemoryRequirements need{};
    vkGetImageMemoryRequirements(device, image, &need);
    if (!need.memoryTypeBits) f.notypes++;
    VkMemoryAllocateInfo a{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, nullptr, need.size, type};
    r = vkAllocateMemory(device, &a, nullptr, &memory);
    if (r) f.allocate[r]++;
    else if (binds && (r = vkBindImageMemory(device, image, memory, 0))) f.bind[r]++;
    vkDestroyImage(device, image, nullptr);
    if (memory) vkFreeMemory(device, memory, nullptr);
  }
}

static void say(const char* who, const Failed& f) {
  printf("%s: %ld rounds, %ld without a memory type", who, f.rounds, f.notypes);
  for (auto& [n, m] : {std::pair<const char*, const std::map<int, long>*>{"create", &f.create}, {"allocate", &f.allocate}, {"bind", &f.bind}})
    for (auto& [code, count] : *m) printf(", %s failed with %d %ld times", n, code, count);
  printf("\n");
}

int main(int argc, char** argv) {
  const int others = atoi(argv[1]), seconds = atoi(argv[2]);
  (void)argc;
  VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO, nullptr, "vkrace", 1, "none", 1, VK_API_VERSION_1_1};
  VkInstanceCreateInfo ii{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, nullptr, 0, &app, 0, nullptr, 0, nullptr};
  VkInstance instance;
  must(vkCreateInstance(&ii, nullptr, &instance), "instance");
  uint32_t n = 1;
  VkPhysicalDevice physical;
  VkResult r = vkEnumeratePhysicalDevices(instance, &n, &physical);
  if (r != VK_INCOMPLETE) must(r, "physical");
  VkPhysicalDeviceProperties p;
  vkGetPhysicalDeviceProperties(physical, &p);
  printf("device %s\n", p.deviceName);
  float one = 1;
  VkDeviceQueueCreateInfo q{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, nullptr, 0, 0, 1, &one};
  VkDeviceCreateInfo di{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
  di.queueCreateInfoCount = 1;
  di.pQueueCreateInfos = &q;
  must(vkCreateDevice(physical, &di, nullptr, &device), "device");
  VkPhysicalDeviceMemoryProperties m;
  vkGetPhysicalDeviceMemoryProperties(physical, &m);
  const VkImageCreateInfo i = info();
  VkImage probe;
  must(vkCreateImage(device, &i, nullptr, &probe), "probe");
  VkMemoryRequirements need;
  vkGetImageMemoryRequirements(device, probe, &need);
  type = 99;
  for (int pass = 0; pass < 2 && type == 99; pass++)
    for (uint32_t t = 0; t < m.memoryTypeCount; t++) {
      const VkMemoryPropertyFlags has = m.memoryTypes[t].propertyFlags;
      if ((need.memoryTypeBits >> t & 1) && (pass || ((has & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT) && !(has & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)))) { type = t; break; }
    }
  printf("memory type %u of bits %x, flags %x\n", type, need.memoryTypeBits, m.memoryTypes[type].propertyFlags);
  std::vector<Failed> f(others + 1);
  std::vector<std::thread> ts;
  for (int t = 0; t <= others; t++) ts.emplace_back([&, t] { rounds(f[t], t == 0); });
  std::this_thread::sleep_for(std::chrono::seconds(seconds));
  stop = true;
  for (auto& t : ts) t.join();
  char name[32];
  for (int t = 0; t <= others; t++) { snprintf(name, sizeof name, "VKRACE others=%d thread %d", others, t); say(name, f[t]); }
}
