// usage: vk MODE   one: everything on the main thread; gl: GL on a thread first, then all Vulkan on another;
// two: instance on one thread, the rest on a second; sub: device on one thread, a second one submits.
#include <EGL/egl.h>
#include <poll.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <vulkan/vulkan.h>

static VkInstance inst;
static VkPhysicalDevice pd;
static VkDevice dev;
static VkQueue queue;
#define CK(x) do { VkResult r_ = (x); if (r_) { printf("   %s = %d\n", #x, r_); return 0; } } while (0)
#define STEP(s) printf("   [%d] %s\n", gettid(), s)

static void maps(void *p) {
    FILE *f = fopen("/proc/self/maps", "r");
    char l[512];
    while (fgets(l, sizeof l, f)) {
        unsigned long a, b;
        if (sscanf(l, "%lx-%lx", &a, &b) == 2 && (unsigned long)p >= a && (unsigned long)p < b) printf("   mapped at %p: %s", p, l);
    }
    fclose(f);
}

static void *gl(void *w) {
    EGLDisplay d = eglGetDisplay(EGL_DEFAULT_DISPLAY);
    eglInitialize(d, 0, 0);
    EGLint at[] = {EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_NONE}, n;
    EGLConfig c;
    eglChooseConfig(d, at, &c, 1, &n);
    EGLint ca[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
    printf("   gl context %s\n", eglCreateContext(d, c, EGL_NO_CONTEXT, ca) ? "ok" : "none");
    return 0;
}

static void *instance(void *w) {
    VkApplicationInfo ai = {VK_STRUCTURE_TYPE_APPLICATION_INFO, 0, "t", 1, "t", 1, VK_API_VERSION_1_1};
    VkInstanceCreateInfo ci = {VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, 0, 0, &ai};
    CK(vkCreateInstance(&ci, 0, &inst));
    uint32_t n = 1;
    vkEnumeratePhysicalDevices(inst, &n, &pd);
    STEP("instance made");
    return 0;
}

static void *device(void *w) {
    float pr = 1;
    VkDeviceQueueCreateInfo q = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, 0, 0, 0, 1, &pr};
    VkDeviceCreateInfo di = {VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, 0, 0, 1, &q};
    CK(vkCreateDevice(pd, &di, 0, &dev));
    vkGetDeviceQueue(dev, 0, 0, &queue);
    STEP("device made");
    return 0;
}

static VkBuffer buffer(VkDeviceMemory *m, uint32_t **p, VkDeviceSize size, int want) {
    VkBufferCreateInfo bi = {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, 0, 0, size, VK_BUFFER_USAGE_TRANSFER_DST_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT};
    VkBuffer b;
    CK(vkCreateBuffer(dev, &bi, 0, &b));
    VkMemoryRequirements mr;
    vkGetBufferMemoryRequirements(dev, b, &mr);
    VkPhysicalDeviceMemoryProperties mp;
    vkGetPhysicalDeviceMemoryProperties(pd, &mp);
    uint32_t t = ~0u;
    for (uint32_t i = 0; i < mp.memoryTypeCount; i++)
        if ((mr.memoryTypeBits >> i & 1) && (mp.memoryTypes[i].propertyFlags & want) == want) { t = i; break; }
    if (t == ~0u) { printf("   no memory type with %x\n", want); return 0; }
    VkMemoryAllocateInfo ma = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, 0, mr.size, t};
    CK(vkAllocateMemory(dev, &ma, 0, m));
    CK(vkBindBufferMemory(dev, b, *m, 0));
    CK(vkMapMemory(dev, *m, 0, VK_WHOLE_SIZE, 0, (void **)p));
    printf("   type %u flags %x size %llu\n", t, mp.memoryTypes[t].propertyFlags, (unsigned long long)mr.size);
    maps(*p);
    return b;
}

static void *run(void *w) {
    for (VkDeviceSize size = 64 << 10; size <= 3 << 20; size *= 48) {
        VkDeviceMemory ma, mb;
        uint32_t *pa, *pb;
        VkBuffer a = buffer(&ma, &pa, size, 6), b = buffer(&mb, &pb, size, 6);
        if (!a || !b) return 0;
        for (size_t i = 0; i < size / 4; i++) pa[i] = 0x1000 + i, pb[i] = 7;
        VkCommandPoolCreateInfo pi = {VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
        VkCommandPool pool;
        CK(vkCreateCommandPool(dev, &pi, 0, &pool));
        VkCommandBufferAllocateInfo ca = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, 0, pool, 0, 1};
        VkCommandBuffer cb;
        CK(vkAllocateCommandBuffers(dev, &ca, &cb));
        VkEventCreateInfo ei = {VK_STRUCTURE_TYPE_EVENT_CREATE_INFO};
        VkEvent ev;
        CK(vkCreateEvent(dev, &ei, 0, &ev));
        VkCommandBufferBeginInfo be = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
        CK(vkBeginCommandBuffer(cb, &be));
        VkBufferCopy half = {0, 0, size / 2};
        vkCmdCopyBuffer(cb, a, b, 1, &half);
        vkCmdFillBuffer(cb, b, size / 2, size / 2, 0xabcd1234);
        VkMemoryBarrier mbar = {VK_STRUCTURE_TYPE_MEMORY_BARRIER, 0, VK_ACCESS_TRANSFER_WRITE_BIT, VK_ACCESS_HOST_READ_BIT};
        vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &mbar, 0, 0, 0, 0);
        vkCmdSetEvent(cb, ev, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT);
        CK(vkEndCommandBuffer(cb));
        VkFenceCreateInfo fi = {VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
        VkFence f;
        CK(vkCreateFence(dev, &fi, 0, &f));
        int before = vkGetEventStatus(dev, ev);
        VkSubmitInfo si = {VK_STRUCTURE_TYPE_SUBMIT_INFO, 0, 0, 0, 0, 1, &cb};
        CK(vkQueueSubmit(queue, 1, &si, f));
        int wait = vkWaitForFences(dev, 1, &f, 1, 3000000000ull);
        printf("   [%d] %lluK: fence=%d event %d->%d (3 = set) copied %x (want %x) filled %x (want abcd1234)\n", gettid(),
               (unsigned long long)size >> 10, wait, before, vkGetEventStatus(dev, ev), pb[10], 0x100a, pb[size / 8 + 10]);
        VkMappedMemoryRange mr = {VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, 0, mb, 0, VK_WHOLE_SIZE};
        vkInvalidateMappedMemoryRanges(dev, 1, &mr);
        printf("       after an invalidate: copied %x filled %x\n", pb[10], pb[size / 8 + 10]);
    }
    return 0;
}

static void *all(void *w) { instance(w); device(w); return run(w); }
static void *rest(void *w) { device(w); return run(w); }
static void *first(void *w) { instance(w); device(w); return 0; }

static void on(void *(*f)(void *)) {
    pthread_t t;
    pthread_create(&t, 0, f, 0);
    pthread_join(t, 0);
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IONBF, 0);
    const char *m = argc > 1 ? argv[1] : "one";
    if (!strcmp(m, "one")) all(0);
    if (!strcmp(m, "gl")) on(gl), on(all);
    if (!strcmp(m, "two")) instance(0), on(rest);
    if (!strcmp(m, "sub")) first(0), on(run);
    // GL first, so that the thread that makes the instance isn't the one whose context stays.
    if (!strcmp(m, "dead")) on(gl), on(first), printf("   its thread has ended; 6 s\n"), sleep(6), on(run);
    printf("   end\n");
    return 0;
}
