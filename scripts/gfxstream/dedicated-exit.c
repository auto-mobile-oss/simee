// A guest process that allocates VkDeviceMemory dedicated to an image and exits before
// vkBindImageMemory, as an app force-stopped mid-frame can (#3878). The host's renderer then tears
// the process's Vulkan device down on its cleanup thread. MoltenVK records a dedicated image in its
// memory at allocation, and an image destroyed unbound never takes itself out, so a renderer that
// destroys a dead process's images before its memory calls through a freed object in
// vkFreeMemory and the emulator dies (SIGSEGV in MVKDeviceMemory::~MVKDeviceMemory).
// `bind` binds each image first: the control, which every renderer survives.
// Built and run by dedicated-exit.sh.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <vulkan/vulkan.h>

#define CHECK(x)                                  \
  do {                                            \
    VkResult r_ = (x);                            \
    if (r_ != VK_SUCCESS) {                       \
      fprintf(stderr, "%s failed: %d\n", #x, r_); \
      _exit(2);                                   \
    }                                             \
  } while (0)

int main(int argc, char** argv) {
  int bind = argc > 1 && strcmp(argv[1], "bind") == 0;
  VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO, .pApplicationName = "simee-3878", .apiVersion = VK_API_VERSION_1_1};
  VkInstanceCreateInfo ici = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app};
  VkInstance inst;
  CHECK(vkCreateInstance(&ici, NULL, &inst));
  uint32_t n = 1;
  VkPhysicalDevice pd;
  vkEnumeratePhysicalDevices(inst, &n, &pd);
  float prio = 1.0f;
  VkDeviceQueueCreateInfo qci = {.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueCount = 1, .pQueuePriorities = &prio};
  VkDeviceCreateInfo dci = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .queueCreateInfoCount = 1, .pQueueCreateInfos = &qci};
  VkDevice dev;
  CHECK(vkCreateDevice(pd, &dci, NULL, &dev));
  VkPhysicalDeviceMemoryProperties mp;
  vkGetPhysicalDeviceMemoryProperties(pd, &mp);
  int images = 4;
  for (int i = 0; i < images; i++) {
    VkImageCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                            .imageType = VK_IMAGE_TYPE_2D,
                            .format = VK_FORMAT_R8G8B8A8_UNORM,
                            .extent = {256, 256, 1},
                            .mipLevels = 1,
                            .arrayLayers = 1,
                            .samples = VK_SAMPLE_COUNT_1_BIT,
                            .tiling = VK_IMAGE_TILING_OPTIMAL,
                            .usage = VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT};
    VkImage image;
    CHECK(vkCreateImage(dev, &ci, NULL, &image));
    VkMemoryRequirements req;
    vkGetImageMemoryRequirements(dev, image, &req);
    uint32_t type = 0;
    while (type < mp.memoryTypeCount &&
           !((req.memoryTypeBits & (1u << type)) && (mp.memoryTypes[type].propertyFlags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)))
      type++;
    if (type == mp.memoryTypeCount) type = 0;
    VkMemoryDedicatedAllocateInfo dedicated = {.sType = VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO, .image = image};
    VkMemoryAllocateInfo ai = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .pNext = &dedicated, .allocationSize = req.size, .memoryTypeIndex = type};
    VkDeviceMemory mem;
    CHECK(vkAllocateMemory(dev, &ai, NULL, &mem));
    if (bind) CHECK(vkBindImageMemory(dev, image, mem, 0));
  }
  printf("allocated %d dedicated images (%s); exiting without cleanup\n", images, bind ? "bound" : "unbound");
  fflush(stdout);
  _exit(0);
}
