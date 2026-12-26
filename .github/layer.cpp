// A Vulkan layer that says which images ANGLE binds memory to, and answers bind number `debug.simee.refuse` (from 1) itself, with the
// error that the guest's driver gives when it doesn't find the image or the memory.
#include <android/log.h>
#include <sys/system_properties.h>
#include <unistd.h>
#include <atomic>
#include <cstdlib>
#include <cstring>
#include <map>
#include <mutex>
#include <vulkan/vulkan.h>
#include <vulkan/vk_layer.h>

#define SAY(...) __android_log_print(ANDROID_LOG_INFO, "simee-refuse", __VA_ARGS__)
#define OUT extern "C" __attribute__((visibility("default")))

static const char* NAME = "VK_LAYER_SIMEE_refuse";
static std::mutex lock;
struct Dev { PFN_vkGetDeviceProcAddr next; bool angle; };
static std::map<VkInstance, PFN_vkGetInstanceProcAddr> instances;
static std::map<VkInstance, bool> angles;
static std::map<VkDevice, Dev> devices;
static std::map<VkImage, VkImageCreateInfo> images;
static std::atomic<int> binds{0};

static int wanted() {
  char v[PROP_VALUE_MAX] = "";
  __system_property_get("debug.simee.refuse", v);
  return atoi(v);
}

static Dev dev(VkDevice d) { std::lock_guard<std::mutex> l(lock); return devices[d]; }

static VKAPI_ATTR VkResult VKAPI_CALL CreateImage(VkDevice d, const VkImageCreateInfo* i, const VkAllocationCallbacks* a, VkImage* out) {
  Dev n = dev(d);
  VkResult r = reinterpret_cast<PFN_vkCreateImage>(n.next(d, "vkCreateImage"))(d, i, a, out);
  if (r == VK_SUCCESS && n.angle) { std::lock_guard<std::mutex> l(lock); images[*out] = *i; }
  return r;
}

static bool refuse(const Dev& n, VkImage image, const char* call) {
  if (!n.angle) return false;
  VkImageCreateInfo i{};
  { std::lock_guard<std::mutex> l(lock); auto at = images.find(image); if (at != images.end()) i = at->second; }
  const int which = ++binds, no = wanted();
  SAY("bind %d by %s: %ux%u format %d usage %x, thread %d%s", which, call, i.extent.width, i.extent.height, i.format, i.usage, gettid(), which == no ? ", REFUSED" : "");
  return which == no;
}

static VKAPI_ATTR VkResult VKAPI_CALL Bind(VkDevice d, VkImage image, VkDeviceMemory m, VkDeviceSize at) {
  Dev n = dev(d);
  if (refuse(n, image, "vkBindImageMemory")) return VK_ERROR_OUT_OF_DEVICE_MEMORY;
  return reinterpret_cast<PFN_vkBindImageMemory>(n.next(d, "vkBindImageMemory"))(d, image, m, at);
}

static VkResult bind2(VkDevice d, uint32_t count, const VkBindImageMemoryInfo* i, const char* name) {
  Dev n = dev(d);
  for (uint32_t k = 0; k < count; k++) if (refuse(n, i[k].image, name)) return VK_ERROR_OUT_OF_DEVICE_MEMORY;
  return reinterpret_cast<PFN_vkBindImageMemory2>(n.next(d, name))(d, count, i);
}
static VKAPI_ATTR VkResult VKAPI_CALL Bind2(VkDevice d, uint32_t count, const VkBindImageMemoryInfo* i) { return bind2(d, count, i, "vkBindImageMemory2"); }
static VKAPI_ATTR VkResult VKAPI_CALL Bind2KHR(VkDevice d, uint32_t count, const VkBindImageMemoryInfo* i) { return bind2(d, count, i, "vkBindImageMemory2KHR"); }

static VKAPI_ATTR VkResult VKAPI_CALL CreateDevice(VkPhysicalDevice p, const VkDeviceCreateInfo* i, const VkAllocationCallbacks* a, VkDevice* out) {
  auto* c = reinterpret_cast<VkLayerDeviceCreateInfo*>(const_cast<void*>(i->pNext));
  while (c && !(c->sType == VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO && c->function == VK_LAYER_LINK_INFO)) c = reinterpret_cast<VkLayerDeviceCreateInfo*>(const_cast<void*>(c->pNext));
  if (!c) return VK_ERROR_INITIALIZATION_FAILED;
  auto gipa = c->u.pLayerInfo->pfnNextGetInstanceProcAddr;
  auto gdpa = c->u.pLayerInfo->pfnNextGetDeviceProcAddr;
  c->u.pLayerInfo = c->u.pLayerInfo->pNext;
  VkInstance instance = VK_NULL_HANDLE;
  bool angle = false;
  {
    // A physical device doesn't say whose it is; its dispatch table does.
    std::lock_guard<std::mutex> l(lock);
    for (auto& [in, next] : instances) {
      uint32_t n = 8; VkPhysicalDevice all[8];
      reinterpret_cast<PFN_vkEnumeratePhysicalDevices>(next(in, "vkEnumeratePhysicalDevices"))(in, &n, all);
      for (uint32_t k = 0; k < n; k++) if (all[k] == p) { instance = in; angle = angles[in]; }
    }
  }
  VkResult r = reinterpret_cast<PFN_vkCreateDevice>(gipa(instance, "vkCreateDevice"))(p, i, a, out);
  if (r == VK_SUCCESS) { std::lock_guard<std::mutex> l(lock); devices[*out] = {gdpa, angle}; }
  SAY("device of %s: %d", angle ? "ANGLE" : "another", r);
  return r;
}

static VKAPI_ATTR VkResult VKAPI_CALL CreateInstance(const VkInstanceCreateInfo* i, const VkAllocationCallbacks* a, VkInstance* out) {
  auto* c = reinterpret_cast<VkLayerInstanceCreateInfo*>(const_cast<void*>(i->pNext));
  while (c && !(c->sType == VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO && c->function == VK_LAYER_LINK_INFO)) c = reinterpret_cast<VkLayerInstanceCreateInfo*>(const_cast<void*>(c->pNext));
  if (!c) return VK_ERROR_INITIALIZATION_FAILED;
  auto gipa = c->u.pLayerInfo->pfnNextGetInstanceProcAddr;
  c->u.pLayerInfo = c->u.pLayerInfo->pNext;
  VkResult r = reinterpret_cast<PFN_vkCreateInstance>(gipa(VK_NULL_HANDLE, "vkCreateInstance"))(i, a, out);
  const char* engine = i->pApplicationInfo && i->pApplicationInfo->pEngineName ? i->pApplicationInfo->pEngineName : "";
  if (r == VK_SUCCESS) { std::lock_guard<std::mutex> l(lock); instances[*out] = gipa; angles[*out] = strstr(engine, "ANGLE") != nullptr; }
  SAY("instance of '%s': %d, refuse %d", engine, r, wanted());
  return r;
}

OUT VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetDeviceProcAddr(VkDevice d, const char* n);
OUT VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetInstanceProcAddr(VkInstance in, const char* n);

static PFN_vkVoidFunction mine(const char* n) {
#define IS(name, f) if (!strcmp(n, name)) return reinterpret_cast<PFN_vkVoidFunction>(f)
  IS("vkGetDeviceProcAddr", vkGetDeviceProcAddr);
  IS("vkCreateImage", CreateImage);
  IS("vkBindImageMemory", Bind);
  IS("vkBindImageMemory2", Bind2);
  IS("vkBindImageMemory2KHR", Bind2KHR);
  return nullptr;
}

OUT VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetDeviceProcAddr(VkDevice d, const char* n) {
  Dev next = dev(d);
  PFN_vkVoidFunction theirs = next.next(d, n);
  PFN_vkVoidFunction own = mine(n);
  // What the driver doesn't have, this has neither.
  return own && theirs ? own : theirs;
}

OUT VKAPI_ATTR VkResult VKAPI_CALL vkEnumerateInstanceLayerProperties(uint32_t* n, VkLayerProperties* p) {
  if (!p) { *n = 1; return VK_SUCCESS; }
  if (!*n) return VK_INCOMPLETE;
  *n = 1;
  memset(p, 0, sizeof *p);
  strcpy(p->layerName, NAME);
  strcpy(p->description, "refuses one bind");
  p->specVersion = VK_API_VERSION_1_1;
  p->implementationVersion = 1;
  return VK_SUCCESS;
}
OUT VKAPI_ATTR VkResult VKAPI_CALL vkEnumerateDeviceLayerProperties(VkPhysicalDevice, uint32_t* n, VkLayerProperties* p) { return vkEnumerateInstanceLayerProperties(n, p); }
OUT VKAPI_ATTR VkResult VKAPI_CALL vkEnumerateInstanceExtensionProperties(const char*, uint32_t* n, VkExtensionProperties*) { *n = 0; return VK_SUCCESS; }
OUT VKAPI_ATTR VkResult VKAPI_CALL vkEnumerateDeviceExtensionProperties(VkPhysicalDevice p, const char* layer, uint32_t* n, VkExtensionProperties* e) {
  if (layer && !strcmp(layer, NAME)) { *n = 0; return VK_SUCCESS; }
  std::unique_lock<std::mutex> l(lock);
  for (auto& [in, next] : instances) {
    uint32_t c = 8; VkPhysicalDevice all[8];
    reinterpret_cast<PFN_vkEnumeratePhysicalDevices>(next(in, "vkEnumeratePhysicalDevices"))(in, &c, all);
    for (uint32_t k = 0; k < c; k++)
      if (all[k] == p) return reinterpret_cast<PFN_vkEnumerateDeviceExtensionProperties>(next(in, "vkEnumerateDeviceExtensionProperties"))(p, layer, n, e);
  }
  *n = 0;
  return VK_SUCCESS;
}

OUT VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetInstanceProcAddr(VkInstance in, const char* n) {
  IS("vkGetInstanceProcAddr", vkGetInstanceProcAddr);
  IS("vkCreateInstance", CreateInstance);
  IS("vkCreateDevice", CreateDevice);
  IS("vkEnumerateInstanceLayerProperties", vkEnumerateInstanceLayerProperties);
  IS("vkEnumerateDeviceLayerProperties", vkEnumerateDeviceLayerProperties);
  IS("vkEnumerateInstanceExtensionProperties", vkEnumerateInstanceExtensionProperties);
  IS("vkEnumerateDeviceExtensionProperties", vkEnumerateDeviceExtensionProperties);
  if (PFN_vkVoidFunction own = mine(n)) return own;
  PFN_vkGetInstanceProcAddr next = nullptr;
  { std::lock_guard<std::mutex> l(lock); auto at = instances.find(in); if (at != instances.end()) next = at->second; }
  return next ? next(in, n) : nullptr;
}
