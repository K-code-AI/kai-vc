// import-scale.c — what a host import costs, as a function of how much it covers.
//
// Why this exists. `Gpu::import` covers the whole pool with one `VkDeviceMemory`, and the design's worst
// recorded risk is a protection change inside an import splitting it: the other project re-imported about
// 1 GB and the card sat idle for a second, while this title refreshes one 174 MB view about 20 times a
// frame. Whether that trade is a disaster or a non-event depends entirely on a number nobody has measured
// on this driver: **milliseconds per megabyte of import**. Two bytes of it also decide the shape of the
// pool — if one 7 GB import works and costs the same fixed overhead as a 16 MB one, the pool stays one
// object and there is nothing to split; if cost or failure scales with size, the pool must be imported in
// pieces and the teardown machinery becomes real code.
//
// What it does NOT do: it allocates no device-local memory. Every allocation here is host memory handed to
// the driver, which is the mechanism under test. The card's used-memory counter is read before and after
// each size so that claim is checked rather than asserted — the same counter that showed 16 MiB and 64 MiB
// imports both costing a flat 45 MiB.
//
// Build (native; this is the host-import path, and the placed/dma-buf variants are native-only anyway):
//   gcc -O2 -w -o /tmp/import-scale spike/import-scale.c -I/tmp/vkhdr -ldl
// Run:  /tmp/import-scale [max_GiB]     (default 4; the machine needs the RAM free, and it pins it)
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <sys/mman.h>

static PFN_vkCreateInstance pCreateInstance;
static PFN_vkDestroyInstance pDestroyInstance;
static PFN_vkEnumeratePhysicalDevices pEnumeratePhysicalDevices;
static PFN_vkGetPhysicalDeviceMemoryProperties pGetPhysicalDeviceMemoryProperties;
static PFN_vkCreateDevice pCreateDevice;
static PFN_vkDestroyDevice pDestroyDevice;
static PFN_vkGetDeviceProcAddr pGetDeviceProcAddr;
static PFN_vkAllocateMemory pAllocateMemory;
static PFN_vkFreeMemory pFreeMemory;
#define LOAD(x) p##x = (PFN_vk##x)dlsym(lib, "vk" #x)

static VkDevice pDev;
static PFN_vkGetDeviceProcAddr pf;

static double now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (double)t.tv_sec * 1000.0 + (double)t.tv_nsec / 1e6;
}

// The card's own idea of how much of it is in use, in MiB. Parsed from nvidia-smi rather than from
// VK_EXT_memory_budget because the question is what the *driver* took, and the budget extension reports
// what the driver is willing to admit to.
static long used_mib(void) {
    FILE *f = popen("nvidia-smi --query-gpu=memory.used --format=csv,noheader,nounits", "r");
    if (!f)
        return -1;
    long v = -1;
    if (fscanf(f, "%ld", &v) != 1)
        v = -1;
    pclose(f);
    return v;
}

int main(int argc, char **argv) {
    double max_gib = argc > 1 ? atof(argv[1]) : 4.0;
    void *lib = dlopen("libvulkan.so.1", RTLD_NOW);
    if (!lib) {
        printf("no vulkan loader\n");
        return 1;
    }
    LOAD(CreateInstance);
    LOAD(DestroyInstance);
    LOAD(EnumeratePhysicalDevices);
    LOAD(GetPhysicalDeviceMemoryProperties);
    LOAD(CreateDevice);
    LOAD(DestroyDevice);
    LOAD(GetDeviceProcAddr);
    LOAD(AllocateMemory);
    LOAD(FreeMemory);

    VkApplicationInfo app = {VK_STRUCTURE_TYPE_APPLICATION_INFO};
    VkInstanceCreateInfo ici = {VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, &app};
    VkInstance inst;
    if (pCreateInstance(&ici, NULL, &inst) != VK_SUCCESS) {
        printf("no instance\n");
        return 1;
    }
    uint32_t n = 1;
    VkPhysicalDevice gpu;
    pEnumeratePhysicalDevices(inst, &n, &gpu);
    pf = pGetDeviceProcAddr;
    float one = 1.0f;
    VkDeviceQueueCreateInfo q = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    q.queueFamilyIndex = 0;
    q.queueCount = 1;
    q.pQueuePriorities = &one;
    const char *want[] = {VK_EXT_EXTERNAL_MEMORY_HOST_EXTENSION_NAME};
    VkDeviceCreateInfo d = {VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    d.queueCreateInfoCount = 1;
    d.pQueueCreateInfos = &q;
    d.enabledExtensionCount = 1;
    d.ppEnabledExtensionNames = want;
    if (pCreateDevice(gpu, &d, NULL, &pDev) != VK_SUCCESS) {
        printf("no device (is something else holding the card?)\n");
        return 1;
    }

    VkPhysicalDeviceMemoryProperties mp;
    pGetPhysicalDeviceMemoryProperties(gpu, &mp);
    uint32_t type = mp.memoryTypeCount;
    for (uint32_t i = 0; i < mp.memoryTypeCount; i++)
        if (!(mp.memoryTypes[i].propertyFlags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)) {
            type = i;
            break;
        }

    // The alignment the driver wants for an imported host pointer was measured separately at 4 KiB
    // (`spike/uma-probe.c`); it is a physical-device property, not a per-pointer one, and every mapping
    // here is 2 MiB aligned anyway, which is far past it.

    printf("%10s  %10s  %10s  %12s  %s\n", "size", "touch ms", "import ms", "card delta", "result");
    for (double gib = 0.015625; gib <= max_gib + 1e-9; gib *= (gib < 0.5 ? 4.0 : 2.0)) {
        size_t len = (size_t)(gib * 1024.0 * 1024.0 * 1024.0);
        len = (len + 0x1fffff) & ~(size_t)0x1fffff; // huge-page aligned, and far past the driver's ask
        if (len < 2u << 20)
            len = 2u << 20;

        char *p = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p == MAP_FAILED) {
            printf("%10.0f MB  mmap failed: no RAM to test with\n", (double)len / 1048576.0);
            break;
        }
        madvise(p, len, MADV_HUGEPAGE);

        // Materialise the pages. An import pins what exists; leaving most of the range untouched would
        // measure the cost of a mapping the driver never had to find pages for, which is not the case the
        // pool is in — by the time a texture is sampled in place its bytes are there.
        double t0 = now_ms();
        for (size_t off = 0; off < len; off += 2u << 20)
            p[off] = (char)(off >> 21);
        double t_touch = now_ms() - t0;

        long before = used_mib();
        double t1 = now_ms();
        // The host-pointer import info goes on the pNext chain directly; the ExternalMemory wrapper
        // belongs to the external-format path and this header does not even name it.
        VkImportMemoryHostPointerInfoEXT host = {VK_STRUCTURE_TYPE_IMPORT_MEMORY_HOST_POINTER_INFO_EXT};
        host.handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
        host.pHostPointer = p;
        VkMemoryAllocateInfo ai = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
        ai.pNext = &host;
        ai.allocationSize = len;
        ai.memoryTypeIndex = type;
        VkDeviceMemory mem;
        VkResult r = pAllocateMemory(pDev, &ai, NULL, &mem);
        double t_import = now_ms() - t1;
        long after = used_mib();

        if (r == VK_SUCCESS) {
            printf("%10.0f MB  %10.1f  %10.1f  %10ld MiB  imported (%.1f us per MiB)\n",
                   (double)len / 1048576.0, t_touch, t_import, after - before, t_import * 1000.0 * 1048576.0 / (double)len);
            pFreeMemory(pDev, mem, NULL);
        } else {
            printf("%10.0f MB  %10.1f  %10.1f  %10ld MiB  FAILED, VkResult %d\n",
                   (double)len / 1048576.0, t_touch, t_import, after - before, (int)r);
        }
        fflush(stdout);
        munmap(p, len);
    }
    printf("\ncard used at exit: %ld MiB\n", used_mib());
    pDestroyDevice(pDev, NULL);
    pDestroyInstance(inst, NULL);
    return 0;
}
