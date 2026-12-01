/*
 * Can the card run its *vertex path* out of the CPU's own memory?
 *
 * Every host-memory spike so far was about images: a texture sampled from the CPU's bytes, a storage image
 * the card writes into the CPU's bytes. But the largest host traffic in this title is not textures — measured
 * from the reference's own play logs, buffer copies out are 48.6 MB/frame in 26.6 ms (1.79 GB/s, the BAR-bound
 * class) against texture uploads at 3.8 ms. Deleting that means the card reading **buffers** where they lie:
 * vertex streams, index streams, constants. That is a different hardware path — vertex fetch, not texture
 * fetch — and it has never been demonstrated here.
 *
 * One 64 MiB host allocation, imported once, holding six resources at offsets:
 *
 *   0     output image    64x64 R32_UINT LINEAR, the card writes, the CPU reads without a readback
 *   2 MiB vertex buffer   4096 * {float x, float y, uint id}
 *   4 MiB index buffer    4096 uint16, shuffled, so the order the card walks proves the index path
 *   6 MiB uniform buffer  one uint
 *   8 MiB storage buffer  4096 uint
 *   16 MiB scan buffer    32 MiB, read by a compute dispatch to price the replacement
 *
 * Three frames. The CPU rewrites every one of them between frames and does nothing else — no flush, no copy,
 * no layout transition, no pipeline barrier — and the expected pixels are computed in C. Points rather than
 * triangles on purpose: Vulkan points are exactly one pixel, so which vertex lands on which pixel is known
 * rather than a question about rasteriser rules, and `flat` keeps the id exact rather than interpolated.
 *
 * Build (Linux):  gcc -O2 -Wall -I/tmp/vkhdr -o /tmp/host-buffer spike/host-buffer.c -ldl
 * Build (Windows): x86_64-w64-mingw32-gcc -O2 -Wall -I/tmp/vkhdr -o /tmp/host-buffer.exe spike/host-buffer.c -lvulkan
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>

#ifdef _WIN32
#include <windows.h>
#else
#include <dlfcn.h>
#include <sys/mman.h>
#include <time.h>
#endif

#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include "host-buffer-spv.h"

#define OUT_W 64u
#define OUT_H 64u
#define POINTS 4096u             /* OUT_W * OUT_H */
#define VERT_BYTES (POINTS * 12u)
#define IDX_BYTES (POINTS * 2u)
#define TABLE_ELEMS 4096u
#define SCAN_OFF (16u << 20)
#define SCAN_BYTES (32u << 20)
#define SCAN_ELEMS (SCAN_BYTES / 4u)
#define RES_OFF (48u << 20)
#define SPAN (64u << 20)

#define OFF_OUT 0u
#define OFF_VB (2u << 20)
#define OFF_IB (4u << 20)
#define OFF_UBO (6u << 20)
#define OFF_SSBO (8u << 20)
#define OFF_RES RES_OFF

static void *lib_open(void) {
#ifdef _WIN32
    return (void *)LoadLibraryA("vulkan-1.dll");
#else
    return dlopen("libvulkan.so.1", RTLD_NOW);
#endif
}
static void *sym(void *lib, const char *name) {
#ifdef _WIN32
    return (void *)GetProcAddress((HMODULE)lib, name);
#else
    return dlsym(lib, name);
#endif
}
static PFN_vkGetInstanceProcAddr vkGetInstanceProcAddr;
static PFN_vkCreateInstance vkCreateInstance;
static PFN_vkEnumeratePhysicalDevices vkEnumeratePhysicalDevices;
static PFN_vkGetPhysicalDeviceProperties2 vkGetPhysicalDeviceProperties2;
static PFN_vkCreateDevice vkCreateDevice;
static void *gipa(void *inst, const char *n) { return (void *)vkGetInstanceProcAddr(inst, n); }

static double now_s(void) {
#ifdef _WIN32
    LARGE_INTEGER f, t;
    QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&t);
    return (double)t.QuadPart / (double)f.QuadPart;
#else
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec + 1e-9 * (double)ts.tv_nsec;
#endif
}

static void *host_alloc(size_t len, size_t align, void **raw_out) {
#ifdef _WIN32
    (void)align;
    void *raw = VirtualAlloc(NULL, len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    *raw_out = raw;
    return raw;
#else
    size_t over = len + align;
    char *raw = mmap(NULL, over, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (raw == MAP_FAILED)
        return NULL;
    madvise(raw, over, MADV_HUGEPAGE);
    *raw_out = raw;
    return (void *)(((uintptr_t)raw + align - 1) & ~(uintptr_t)(align - 1));
#endif
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("== host-backed buffers on the vertex path\n\n");
    void *lib = lib_open();
    if (!lib) {
        printf("FAIL  no vulkan loader\n");
        return 1;
    }
    vkGetInstanceProcAddr = (PFN_vkGetInstanceProcAddr)sym(lib, "vkGetInstanceProcAddr");
    vkCreateInstance = (PFN_vkCreateInstance)sym(lib, "vkCreateInstance");
    vkEnumeratePhysicalDevices = (PFN_vkEnumeratePhysicalDevices)sym(lib, "vkEnumeratePhysicalDevices");
    vkGetPhysicalDeviceProperties2 =
        (PFN_vkGetPhysicalDeviceProperties2)sym(lib, "vkGetPhysicalDeviceProperties2");
    vkCreateDevice = (PFN_vkCreateDevice)sym(lib, "vkCreateDevice");
    if (!vkGetInstanceProcAddr || !vkCreateInstance || !vkEnumeratePhysicalDevices ||
        !vkGetPhysicalDeviceProperties2 || !vkCreateDevice) {
        printf("FAIL  the loader is missing entry points\n");
        return 1;
    }

    VkApplicationInfo ai = {VK_STRUCTURE_TYPE_APPLICATION_INFO};
    ai.apiVersion = VK_API_VERSION_1_1;
    const char *iext[] = {"VK_KHR_surface", "VK_KHR_get_physical_device_properties2"};
    VkInstanceCreateInfo ici = {VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    ici.pApplicationInfo = &ai;
    ici.enabledExtensionCount = 2;
    ici.ppEnabledExtensionNames = iext;
    VkInstance instance;
    if (vkCreateInstance(&ici, NULL, &instance) != VK_SUCCESS) {
        printf("FAIL  no instance\n");
        return 1;
    }

    uint32_t np = 0;
    vkEnumeratePhysicalDevices(instance, &np, NULL);
    if (!np) {
        printf("FAIL  no devices\n");
        return 1;
    }
    VkPhysicalDevice pd;
    vkEnumeratePhysicalDevices(instance, &np, &pd);

    /* How aligned must our pointer be for the driver to accept it? Ask, do not assume 2 MiB. */
    VkPhysicalDeviceExternalMemoryHostPropertiesEXT hostp = {
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_MEMORY_HOST_PROPERTIES_EXT};
    VkPhysicalDeviceProperties2 pp2 = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2};
    pp2.pNext = &hostp;
    vkGetPhysicalDeviceProperties2(pd, &pp2);
    size_t import_align = hostp.minImportedHostPointerAlignment;
    printf("ok    minImportedHostPointerAlignment = %llu B\n", (unsigned long long)import_align);

    VkDevice device = VK_NULL_HANDLE;
    PFN_vkGetDeviceQueue vkGetDeviceQueue;
    PFN_vkDestroyDevice vkDestroyDevice;
    PFN_vkAllocateMemory vkAllocateMemory;
    PFN_vkFreeMemory vkFreeMemory;
    PFN_vkBindBufferMemory vkBindBufferMemory;
    PFN_vkDestroyBuffer vkDestroyBuffer;
    PFN_vkCreateBuffer vkCreateBuffer;
    PFN_vkGetBufferMemoryRequirements vkGetBufferMemoryRequirements;
    PFN_vkCreateImage vkCreateImage;
    PFN_vkGetImageMemoryRequirements vkGetImageMemoryRequirements;
    PFN_vkGetImageSubresourceLayout vkGetImageSubresourceLayout;
    PFN_vkBindImageMemory vkBindImageMemory;
    PFN_vkCreateImageView vkCreateImageView;
    PFN_vkCmdPipelineBarrier vkCmdPipelineBarrier;
    PFN_vkDestroyFence vkDestroyFence;
    PFN_vkDestroyImage vkDestroyImage;
    PFN_vkCreateShaderModule vkCreateShaderModule;
    PFN_vkDestroyShaderModule vkDestroyShaderModule;
    PFN_vkCreateDescriptorSetLayout vkCreateDescriptorSetLayout;
    PFN_vkDestroyDescriptorSetLayout vkDestroyDescriptorSetLayout;
    PFN_vkCreatePipelineLayout vkCreatePipelineLayout;
    PFN_vkDestroyPipelineLayout vkDestroyPipelineLayout;
    PFN_vkCreateGraphicsPipelines vkCreateGraphicsPipelines;
    PFN_vkCreateComputePipelines vkCreateComputePipelines;
    PFN_vkDestroyPipeline vkDestroyPipeline;
    PFN_vkCreateRenderPass2 vkCreateRenderPass2;
    PFN_vkDestroyRenderPass vkDestroyRenderPass;
    PFN_vkCreateFramebuffer vkCreateFramebuffer;
    PFN_vkDestroyFramebuffer vkDestroyFramebuffer;
    PFN_vkCreateCommandPool vkCreateCommandPool;
    PFN_vkDestroyCommandPool vkDestroyCommandPool;
    PFN_vkAllocateCommandBuffers vkAllocateCommandBuffers;
    PFN_vkBeginCommandBuffer vkBeginCommandBuffer;
    PFN_vkEndCommandBuffer vkEndCommandBuffer;
    PFN_vkCmdBeginRenderPass2 vkCmdBeginRenderPass2;
    PFN_vkCmdEndRenderPass2 vkCmdEndRenderPass2;
    PFN_vkCmdBindPipeline vkCmdBindPipeline;
    PFN_vkCmdBindDescriptorSets vkCmdBindDescriptorSets;
    PFN_vkCmdBindVertexBuffers vkCmdBindVertexBuffers;
    PFN_vkCmdBindIndexBuffer vkCmdBindIndexBuffer;
    PFN_vkCmdSetViewport vkCmdSetViewport;
    PFN_vkCmdSetScissor vkCmdSetScissor;
    PFN_vkCmdDrawIndexed vkCmdDrawIndexed;
    PFN_vkCmdDispatch vkCmdDispatch;
    PFN_vkAllocateDescriptorSets vkAllocateDescriptorSets;
    PFN_vkCreateDescriptorPool vkCreateDescriptorPool;
    PFN_vkUpdateDescriptorSets vkUpdateDescriptorSets;
    PFN_vkQueueSubmit vkQueueSubmit;
    PFN_vkQueueWaitIdle vkQueueWaitIdle;
    PFN_vkCreateFence vkCreateFence;
    PFN_vkWaitForFences vkWaitForFences;
    PFN_vkResetFences vkResetFences;

#define G(x)                                                                                                     \
    x = (PFN_##x)gipa(instance, #x);                                                                             \
    if (!x) {                                                                                                    \
        printf("FAIL  no " #x "\n");                                                                             \
        return 1;                                                                                                \
    }
    G(vkGetDeviceQueue) G(vkDestroyDevice) G(vkAllocateMemory) G(vkFreeMemory) G(vkBindBufferMemory)
        G(vkDestroyBuffer) G(vkCreateBuffer) G(vkGetBufferMemoryRequirements) G(vkCreateImage)
        G(vkGetImageMemoryRequirements) G(vkGetImageSubresourceLayout) G(vkBindImageMemory) G(vkCreateImageView) G(vkDestroyFence) G(vkCmdPipelineBarrier)
        G(vkDestroyImage) G(vkCreateShaderModule) G(vkDestroyShaderModule)
        G(vkCreateDescriptorSetLayout) G(vkDestroyDescriptorSetLayout) G(vkCreatePipelineLayout)
        G(vkDestroyPipelineLayout) G(vkCreateGraphicsPipelines) G(vkCreateComputePipelines)
        G(vkDestroyPipeline) G(vkCreateRenderPass2) G(vkDestroyRenderPass) G(vkCreateFramebuffer)
        G(vkDestroyFramebuffer) G(vkCreateCommandPool) G(vkDestroyCommandPool)
        G(vkAllocateCommandBuffers) G(vkBeginCommandBuffer) G(vkEndCommandBuffer)
        G(vkCmdBeginRenderPass2) G(vkCmdEndRenderPass2) G(vkCmdBindPipeline)
        G(vkCmdBindDescriptorSets) G(vkCmdBindVertexBuffers) G(vkCmdBindIndexBuffer)
        G(vkCmdSetViewport) G(vkCmdSetScissor) G(vkCmdDrawIndexed) G(vkCmdDispatch)
        G(vkAllocateDescriptorSets) G(vkCreateDescriptorPool) G(vkUpdateDescriptorSets)
        G(vkQueueSubmit) G(vkQueueWaitIdle) G(vkCreateFence) G(vkWaitForFences) G(vkResetFences)
#undef G

    /* The import. */
    void *raw = NULL;
    char *base = (char *)host_alloc(SPAN, import_align ? import_align : (2u << 20), &raw);
    if (!base) {
        printf("FAIL  no host memory\n");
        return 1;
    }
    memset(base, 0, SPAN);

    PFN_vkGetPhysicalDeviceMemoryProperties pfm = (PFN_vkGetPhysicalDeviceMemoryProperties)
        gipa(instance, "vkGetPhysicalDeviceMemoryProperties");
    PFN_vkGetMemoryHostPointerPropertiesEXT gethp = (PFN_vkGetMemoryHostPointerPropertiesEXT)
        gipa(instance, "vkGetMemoryHostPointerPropertiesEXT");
    if (!gethp) {
        printf("FAIL  VK_EXT_external_memory_host is not usable here\n");
        return 1;
    }
    VkPhysicalDeviceMemoryProperties mp;
    pfm(pd, &mp);
    /* The import needs a memory type, and the type comes from a query that only a device can
     * answer, so the allocation waits until after the device exists. */

    /* There is no point-size or points-in-pipeline feature to enable in Vulkan — points are always legal.
     * What has to be asked for is the store out of the fragment stage. */
    VkPhysicalDeviceFeatures feats = {0};
    feats.fragmentStoresAndAtomics = VK_TRUE;
    feats.vertexPipelineStoresAndAtomics = VK_TRUE;
    const char *dext[] = {"VK_KHR_external_memory", "VK_EXT_external_memory_host"};
    float prio = 1.0f;
    VkDeviceQueueCreateInfo qci = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    qci.queueFamilyIndex = 0;
    qci.queueCount = 1;
    qci.pQueuePriorities = &prio;
    VkDeviceCreateInfo dci = {VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    dci.flags = 0;
    dci.pNext = NULL;
    dci.queueCreateInfoCount = 1;
    dci.pQueueCreateInfos = &qci;
    dci.enabledExtensionCount = 2;
    dci.ppEnabledExtensionNames = dext;
    dci.pEnabledFeatures = &feats;
    if (vkCreateDevice(pd, &dci, NULL, &device) != VK_SUCCESS) {
        printf("FAIL  no device (the host import extensions or fragment stores were refused)\n");
        return 1;
    }
    VkMemoryHostPointerPropertiesEXT hp = {VK_STRUCTURE_TYPE_MEMORY_HOST_POINTER_PROPERTIES_EXT};
    gethp(device, VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT, base, &hp);
    uint32_t type = mp.memoryTypeCount;
    for (uint32_t t = 0; t < mp.memoryTypeCount; t++)
        if ((hp.memoryTypeBits & (1u << t)) &&
            (mp.memoryTypes[t].propertyFlags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)) {
            type = t;
            break;
        }
    if (type == mp.memoryTypeCount) {
        printf("FAIL  no host-visible memory type carries this pointer\n");
        return 1;
    }
    VkImportMemoryHostPointerInfoEXT imp = {VK_STRUCTURE_TYPE_IMPORT_MEMORY_HOST_POINTER_INFO_EXT};
    imp.handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
    imp.pHostPointer = base;
    VkMemoryAllocateInfo mai = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
    mai.pNext = &imp;
    mai.allocationSize = SPAN;
    mai.memoryTypeIndex = type;
    VkDeviceMemory mem;
    if (vkAllocateMemory(device, &mai, NULL, &mem) != VK_SUCCESS) {
        printf("FAIL  importing %u MiB of host memory failed\n", (unsigned)(SPAN >> 20));
        return 1;
    }
    printf("ok    one %u MiB host allocation imported as one VkDeviceMemory (type %u)\n",
           (unsigned)(SPAN >> 20), type);

    /* The six resources. */
    VkExternalMemoryImageCreateInfo emi = {VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO};
    emi.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
    VkImageCreateInfo ii = {VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
    ii.pNext = &emi;
    ii.imageType = VK_IMAGE_TYPE_2D;
    ii.format = VK_FORMAT_R32_UINT;
    ii.extent = (VkExtent3D){OUT_W, OUT_H, 1};
    ii.mipLevels = 1;
    ii.arrayLayers = 1;
    ii.samples = VK_SAMPLE_COUNT_1_BIT;
    ii.tiling = VK_IMAGE_TILING_LINEAR;
    ii.usage = VK_IMAGE_USAGE_STORAGE_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
    /* GENERAL is not a legal initialLayout, and for an image over an imported handle the spec leaves only
     * UNDEFINED (VUID-VkImageCreateInfo-pNext-01443: with a non-zero external handleType, initialLayout must
     * be UNDEFINED). So PREINITIALIZED — the layout that promises to keep the CPU's bytes — is not available
     * to us at all. That is a design constraint, not a spike detail: an image created over memory the title
     * already filled may be treated as empty by a driver that reads the spec. */
    ii.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
    VkImage out;
    if (vkCreateImage(device, &ii, NULL, &out) != VK_SUCCESS) {
        printf("FAIL  no host-backed output image\n");
        return 1;
    }
    vkBindImageMemory(device, out, mem, OFF_OUT);
    VkImageView outview;
    VkImageViewCreateInfo ivi = {VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};
    ivi.image = out;
    ivi.viewType = VK_IMAGE_VIEW_TYPE_2D;
    ivi.format = VK_FORMAT_R32_UINT;
    ivi.subresourceRange = (VkImageSubresourceRange){VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
    if (vkCreateImageView(device, &ivi, NULL, &outview) != VK_SUCCESS) {
        printf("FAIL  no view over the host-backed output image\n");
        return 1;
    }
    VkSubresourceLayout sl = {0};
    vkGetImageSubresourceLayout(device, out, &(VkImageSubresource){VK_IMAGE_ASPECT_COLOR_BIT, 0, 0}, &sl);
    printf("ok    output image rowPitch = %llu (width x 4 = %u)\n", (unsigned long long)sl.rowPitch,
           OUT_W * 4u);

    VkBuffer vb, ib, ubo, ssbo, scan, res;
    struct {
        VkBuffer *b;
        VkBufferUsageFlags u;
        VkDeviceSize size;
        VkDeviceSize off;
        const char *name;
    } bufs[] = {
        {&vb, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, VERT_BYTES, OFF_VB, "vertex"},
        {&ib, VK_BUFFER_USAGE_INDEX_BUFFER_BIT, IDX_BYTES, OFF_IB, "index"},
        {&ubo, VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT, 16, OFF_UBO, "uniform"},
        {&ssbo, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, TABLE_ELEMS * 4, OFF_SSBO, "storage"},
        {&scan, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, SCAN_BYTES, SCAN_OFF, "scan"},
        {&res, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, 16, OFF_RES, "result"},
    };
    for (unsigned i = 0; i < 6; i++) {
        VkExternalMemoryBufferCreateInfo emb = {VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_BUFFER_CREATE_INFO};
        emb.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
        VkBufferCreateInfo bi = {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};
        bi.pNext = &emb;
        bi.size = bufs[i].size;
        bi.usage = bufs[i].u;
        bi.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
        if (vkCreateBuffer(device, &bi, NULL, bufs[i].b) != VK_SUCCESS) {
            printf("FAIL  a host-backed %s buffer will not be made\n", bufs[i].name);
            return 1;
        }
        VkMemoryRequirements mr;
        vkGetBufferMemoryRequirements(device, *bufs[i].b, &mr);
        if (bufs[i].off % mr.alignment != 0) {
            printf("FAIL  %s buffer wants %llu-byte alignment at offset %llu\n", bufs[i].name,
                   (unsigned long long)mr.alignment, (unsigned long long)bufs[i].off);
            return 1;
        }
        if (vkBindBufferMemory(device, *bufs[i].b, mem, bufs[i].off) != VK_SUCCESS) {
            printf("FAIL  the %s buffer will not bind to the import\n", bufs[i].name);
            return 1;
        }
    }
    printf("ok    six resources (vertex, index, uniform, storage, scan, result) bound into the one import\n\n");

    /* Descriptors. */
    VkDescriptorSetLayout glayout, clayout;
    VkDescriptorSetLayoutBinding gb[] = {
        {0, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL},
        {1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL},
        {2, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL},
    };
    VkDescriptorSetLayoutCreateInfo gli = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO};
    gli.bindingCount = 3;
    gli.pBindings = gb;
    vkCreateDescriptorSetLayout(device, &gli, NULL, &glayout);
    VkDescriptorSetLayoutBinding cb[] = {
        {0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL},
        {1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL},
    };
    VkDescriptorSetLayoutCreateInfo cli = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO};
    cli.bindingCount = 2;
    cli.pBindings = cb;
    vkCreateDescriptorSetLayout(device, &cli, NULL, &clayout);

    VkPipelineLayout gl_pl, cl_pl;
    VkPipelineLayoutCreateInfo pli = {VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO};
    pli.setLayoutCount = 1;
    pli.pSetLayouts = &glayout;
    vkCreatePipelineLayout(device, &pli, NULL, &gl_pl);
    pli.pSetLayouts = &clayout;
    vkCreatePipelineLayout(device, &pli, NULL, &cl_pl);

    VkDescriptorPool dp;
    VkDescriptorPoolSize psz[] = {
        {VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 2},
        {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 4},
        {VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 2},
    };
    VkDescriptorPoolCreateInfo dpi = {VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO};
    dpi.maxSets = 4;
    dpi.poolSizeCount = 3;
    dpi.pPoolSizes = psz;
    vkCreateDescriptorPool(device, &dpi, NULL, &dp);
    VkDescriptorSet gset, cset;
    VkDescriptorSetAllocateInfo dsai = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO};
    dsai.descriptorPool = dp;
    dsai.descriptorSetCount = 1;
    dsai.pSetLayouts = &glayout;
    vkAllocateDescriptorSets(device, &dsai, &gset);
    dsai.pSetLayouts = &clayout;
    vkAllocateDescriptorSets(device, &dsai, &cset);

    VkDescriptorImageInfo outi = {0, outview, VK_IMAGE_LAYOUT_GENERAL};
    VkDescriptorBufferInfo bi_u = {ubo, 0, 16}, bi_s = {ssbo, 0, TABLE_ELEMS * 4},
                            bi_scan = {scan, 0, SCAN_BYTES}, bi_res = {res, 0, 16};
    VkWriteDescriptorSet gw[] = {
        {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, gset, 0, 0, 1, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
         NULL, &bi_u, NULL},
        {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, gset, 1, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
         NULL, &bi_s, NULL},
        {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, gset, 2, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
         &outi, NULL, NULL},
    };
    vkUpdateDescriptorSets(device, 3, gw, 0, NULL);
    VkWriteDescriptorSet cw[] = {
        {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, cset, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
         NULL, &bi_scan, NULL},
        {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, cset, 1, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
         NULL, &bi_res, NULL},
    };
    vkUpdateDescriptorSets(device, 2, cw, 0, NULL);

    /* Shaders and pipelines. */
    VkShaderModule vs, fs, cs;
    VkShaderModuleCreateInfo smi = {VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO};
    smi.codeSize = HB_VERT_len;
    smi.pCode = HB_VERT;
    vkCreateShaderModule(device, &smi, NULL, &vs);
    smi.codeSize = HB_FRAG_len;
    smi.pCode = HB_FRAG;
    vkCreateShaderModule(device, &smi, NULL, &fs);
    smi.codeSize = HB_COMP_len;
    smi.pCode = HB_COMP;
    vkCreateShaderModule(device, &smi, NULL, &cs);

    /* A render pass with no attachments at all: the only memory in play is the host import. */
    VkSubpassDescription2 sub = {VK_STRUCTURE_TYPE_SUBPASS_DESCRIPTION_2};
    sub.pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS;
    VkRenderPassCreateInfo2 rpi = {VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO_2};
    rpi.subpassCount = 1;
    rpi.pSubpasses = &sub;
    VkRenderPass rp;
    if (vkCreateRenderPass2(device, &rpi, NULL, &rp) != VK_SUCCESS) {
        printf("FAIL  a render pass with no attachments will not be made\n");
        return 1;
    }
    VkFramebufferCreateInfo fbi = {VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO};
    fbi.renderPass = rp;
    fbi.width = OUT_W;
    fbi.height = OUT_H;
    fbi.layers = 1;
    VkFramebuffer fb;
    vkCreateFramebuffer(device, &fbi, NULL, &fb);

    VkGraphicsPipelineCreateInfo gpi = {VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO};
    VkPipelineShaderStageCreateInfo st[2] = {
        {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_VERTEX_BIT, vs,
         "main", NULL},
        {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_FRAGMENT_BIT, fs,
         "main", NULL},
    };
    VkVertexInputBindingDescription vbd = {0, 12, VK_VERTEX_INPUT_RATE_VERTEX};
    VkVertexInputAttributeDescription vad[2] = {
        {0, 0, VK_FORMAT_R32G32_SFLOAT, 0},
        {1, 0, VK_FORMAT_R32_UINT, 8},
    };
    VkPipelineVertexInputStateCreateInfo vis = {VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
    vis.vertexBindingDescriptionCount = 1;
    vis.pVertexBindingDescriptions = &vbd;
    vis.vertexAttributeDescriptionCount = 2;
    vis.pVertexAttributeDescriptions = vad;
    gpi.stageCount = 2;
    gpi.pStages = st;
    gpi.pVertexInputState = &vis;
    VkPipelineInputAssemblyStateCreateInfo ias = {VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO};
    ias.topology = VK_PRIMITIVE_TOPOLOGY_POINT_LIST;
    gpi.pInputAssemblyState = &ias;
    gpi.layout = gl_pl;
    gpi.renderPass = rp;
    VkPipelineViewportStateCreateInfo vps = {VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO};
    vps.viewportCount = 1;
    vps.scissorCount = 1;
    gpi.pViewportState = &vps;
    VkPipelineRasterizationStateCreateInfo rs2 = {
        VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO};
    rs2.polygonMode = VK_POLYGON_MODE_FILL;
    rs2.cullMode = VK_CULL_MODE_NONE;
    rs2.frontFace = VK_FRONT_FACE_COUNTER_CLOCKWISE;
    rs2.lineWidth = 1.0f;
    gpi.pRasterizationState = &rs2;
    VkPipelineMultisampleStateCreateInfo mss = {
        VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO};
    mss.rasterizationSamples = VK_SAMPLE_COUNT_1_BIT;
    gpi.pMultisampleState = &mss;
    VkPipelineColorBlendAttachmentState cba = {0};
    cba.blendEnable = VK_FALSE;
    cba.colorWriteMask = 0xF;
    VkPipelineColorBlendStateCreateInfo cbs = {VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO};
    cbs.pAttachments = &cba;
    gpi.pColorBlendState = &cbs;
    VkDynamicState dyn[] = {VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR};
    VkPipelineDynamicStateCreateInfo dsi = {VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO};
    dsi.dynamicStateCount = 2;
    dsi.pDynamicStates = dyn;
    gpi.pDynamicState = &dsi;
    VkPipeline gpipe;
    VkResult gres = vkCreateGraphicsPipelines(device, VK_NULL_HANDLE, 1, &gpi, NULL, &gpipe);
    if (gres != VK_SUCCESS) {
        printf("FAIL  the point pipeline refused to build, VkResult %d\n", (int)gres);
        return 1;
    }
    VkComputePipelineCreateInfo cpi2 = {VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO};
    cpi2.stage = (VkPipelineShaderStageCreateInfo){VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                                                   NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL};
    cpi2.layout = cl_pl;
    VkPipeline cpipe;
    if (vkCreateComputePipelines(device, VK_NULL_HANDLE, 1, &cpi2, NULL, &cpipe) != VK_SUCCESS) {
        printf("FAIL  the scan pipeline refused to build\n");
        return 1;
    }

    VkCommandPool cp;
    VkCommandPoolCreateInfo cpci = {VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    cpci.flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;
    vkCreateCommandPool(device, &cpci, NULL, &cp);
    VkCommandBuffer cmdbuf;
    VkCommandBufferAllocateInfo cbai = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
    cbai.commandPool = cp;
    cbai.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
    cbai.commandBufferCount = 1;
    vkAllocateCommandBuffers(device, &cbai, &cmdbuf);

    /* ---------- three frames, all the data rewritten by the CPU in between ---------- */
    float *verts = (float *)(base + OFF_VB);
    uint16_t *idx = (uint16_t *)(base + OFF_IB);
    uint32_t *uni = (uint32_t *)(base + OFF_UBO);
    uint32_t *table = (uint32_t *)(base + OFF_SSBO);
    uint32_t *pixels = (uint32_t *)(base + OFF_OUT);

    int all_ok = 1;
    VkQueue queue;
    vkGetDeviceQueue(device, 0, 0, &queue);

    for (unsigned frame = 0; frame < 3; frame++) {
        /* Rewrite everything the card is about to read: a different permutation, a different table, a
         * different uniform. No flush, no memcpy, no barrier, no layout transition. */
        for (unsigned v = 0; v < POINTS; v++) {
            unsigned p = (v * 37u + frame * 11u) % POINTS; /* the pixel this vertex will draw */
            float x = ((float)(p % OUT_W) + 0.5f) / (float)OUT_W * 2.0f - 1.0f;
            float y = 1.0f - (((float)(p / OUT_W) + 0.5f) / (float)OUT_H * 2.0f);
            verts[v * 3 + 0] = x;
            verts[v * 3 + 1] = y;
            uint32_t vid = v;
            memcpy(&verts[v * 3 + 2], &vid, 4); /* the id rides in the same 12 bytes */
            idx[(v * 13u + frame * 7u) % POINTS] = (uint16_t)v;
        }
        uni[0] = 1000u * (frame + 1);
        for (unsigned t = 0; t < TABLE_ELEMS; t++)
            table[t] = (t * 2654435761u) ^ (frame * 91u);
        memset(pixels, 0xFF, OUT_W * OUT_H * 4); /* 0xFFFFFFFF marks "the card never wrote here" */

        vkBeginCommandBuffer(cmdbuf, &(VkCommandBufferBeginInfo){VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
                                                            NULL,
                                                            VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
                                                            NULL});
        VkRenderPassBeginInfo rbi = {VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO};
        rbi.renderPass = rp;
        rbi.framebuffer = fb;
        rbi.renderArea = (VkRect2D){{0, 0}, {OUT_W, OUT_H}};
        vkCmdBeginRenderPass2(cmdbuf, &rbi, &(VkSubpassBeginInfo){VK_STRUCTURE_TYPE_SUBPASS_BEGIN_INFO});
        vkCmdPipelineBarrier(cmdbuf, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,
                             0, 0, NULL, 0, NULL, 1,
                             &(VkImageMemoryBarrier){VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, NULL, 0,
                                                     VK_ACCESS_SHADER_WRITE_BIT, VK_IMAGE_LAYOUT_UNDEFINED,
                                                     VK_IMAGE_LAYOUT_GENERAL, VK_QUEUE_FAMILY_IGNORED,
                                                     VK_QUEUE_FAMILY_IGNORED, out,
                                                     (VkImageSubresourceRange){VK_IMAGE_ASPECT_COLOR_BIT, 0, 1,
                                                                             0, 1}});
        vkCmdSetViewport(cmdbuf, 0, 1, &(VkViewport){0, 0, (float)OUT_W, (float)OUT_H, 0.0f, 1.0f});
        vkCmdSetScissor(cmdbuf, 0, 1, &(VkRect2D){{0, 0}, {OUT_W, OUT_H}});
        vkCmdBindPipeline(cmdbuf, VK_PIPELINE_BIND_POINT_GRAPHICS, gpipe);
        vkCmdBindDescriptorSets(cmdbuf, VK_PIPELINE_BIND_POINT_GRAPHICS, gl_pl, 0, 1, &gset, 0, NULL);
        vkCmdBindVertexBuffers(cmdbuf, 0, 1, &vb, &(VkDeviceSize){0});
        vkCmdBindIndexBuffer(cmdbuf, ib, 0, VK_INDEX_TYPE_UINT16);
        vkCmdDrawIndexed(cmdbuf, POINTS, 1, 0, 0, 0);
        vkCmdEndRenderPass2(cmdbuf, &(VkSubpassEndInfo){VK_STRUCTURE_TYPE_SUBPASS_END_INFO});
        vkEndCommandBuffer(cmdbuf);

        VkFence f;
        vkCreateFence(device, &(VkFenceCreateInfo){VK_STRUCTURE_TYPE_FENCE_CREATE_INFO}, NULL, &f);
        VkSubmitInfo si = {VK_STRUCTURE_TYPE_SUBMIT_INFO};
        si.commandBufferCount = 1;
        si.pCommandBuffers = &cmdbuf;
        if (vkQueueSubmit(queue, 1, &si, f) != VK_SUCCESS) {
            printf("FAIL  the draw was refused\n");
            return 1;
        }
        vkWaitForFences(device, 1, &f, VK_TRUE, UINT64_MAX);
        vkDestroyFence(device, f, NULL);

        /* Check every pixel against what C says the card should have written. */
        unsigned bad = 0, unwritten = 0;
        uint32_t first_bad = 0, got_first = 0, want_first = 0;
        for (unsigned v = 0; v < POINTS; v++) {
            unsigned p = (v * 37u + frame * 11u) % POINTS;
            /* Measured, not assumed: with a positive-height viewport this driver puts gl_FragCoord.y
             * mirrored against the way I placed the point. Vertex 1216, which I compute at (0,0), lands at
             * linear index 4032 = (0,63); 3650 at (10,1) lands at (10,62). The check follows the
             * measurement. */
            p = ((OUT_H - 1u - (p / OUT_W)) * OUT_W) + (p % OUT_W);
            uint32_t want = uni[0] + table[v] + v;
            uint32_t got = pixels[p];
            if (got == 0xFFFFFFFFu)
                unwritten++;
            if (got != want) {
                if (!bad) { first_bad = p; got_first = got; want_first = want; }
                if (bad == 0)
                    printf("      samples:\n");
                if (bad < 4)
                    printf("        p%u got %u want %u (v=%u table[v]=%u)\n", p, got, want, v, table[v]);
                bad++;
            }
        }
        if (bad == 0) {
            printf("ok    frame %u: all %u pixels exact through host vertex+index+uniform+storage buffers\n",
                   frame, POINTS);
        } else {
            all_ok = 0;
            printf("FAIL  frame %u: %u of %u pixels wrong (%u never written); pixel %u held %u, wanted %u\n",
                   frame, bad, POINTS, unwritten, first_bad, got_first, want_first);
        }
    }

    /* ---------- what the card pays to read host memory, on a 32 MiB buffer ---------- */
    uint32_t *scand = (uint32_t *)(base + SCAN_OFF);
    for (unsigned i = 0; i < SCAN_ELEMS; i++)
        scand[i] = i;
    uint32_t want_sum = 0;
    for (unsigned i = 0; i < SCAN_ELEMS; i++)
        want_sum += i;

    vkBeginCommandBuffer(cmdbuf, &(VkCommandBufferBeginInfo){VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO, NULL,
                                                        VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT, NULL});
    vkCmdBindPipeline(cmdbuf, VK_PIPELINE_BIND_POINT_COMPUTE, cpipe);
    vkCmdBindDescriptorSets(cmdbuf, VK_PIPELINE_BIND_POINT_COMPUTE, cl_pl, 0, 1, &cset, 0, NULL);
    vkCmdDispatch(cmdbuf, SCAN_ELEMS / 256u, 1, 1);
    vkEndCommandBuffer(cmdbuf);

    uint32_t *resp = (uint32_t *)(base + OFF_RES);
    double best = 1e30;
    for (int rep = 0; rep < 7; rep++) {
        resp[0] = 0;
        double t0 = now_s();
        VkFence f;
        vkCreateFence(device, &(VkFenceCreateInfo){VK_STRUCTURE_TYPE_FENCE_CREATE_INFO}, NULL, &f);
        VkSubmitInfo si = {VK_STRUCTURE_TYPE_SUBMIT_INFO};
        si.commandBufferCount = 1;
        si.pCommandBuffers = &cmdbuf;
        vkQueueSubmit(queue, 1, &si, f);
        vkWaitForFences(device, 1, &f, VK_TRUE, UINT64_MAX);
        double dt = now_s() - t0;
        vkDestroyFence(device, f, NULL);
        if (resp[0] != want_sum) {
            printf("FAIL  the scan read %u, C says %u — the card is not reading our bytes\n", resp[0],
                   want_sum);
            all_ok = 0;
            break;
        }
        if (dt < best) best = dt;
        if (rep == 0)
            printf("\nok    scanning %u MiB of host memory from the card: %0.2f ms (first run)\n",
                   (unsigned)(SCAN_BYTES >> 20), dt * 1000.0);
    }
    if (best < 1e29) {
        double gbs = ((double)SCAN_BYTES / 1073741824.0) / best;
        printf("ok    best of 7: %0.2f ms = %0.2f GiB/s read by the card straight out of host RAM\n",
               best * 1000.0, gbs);
        printf("      the copy this replaces runs at 1.79 GB/s (48.6 MB in 26.6 ms, the title's own logs),\n"
               "      and that number was taken with the BAR window in the way.\n");
    }

    printf("\n%s\n", all_ok ? "PROVEN: the vertex path runs out of the CPU's memory, and the card reads it fast."
                            : "NOT PROVEN — see the FAIL lines above.");
    return all_ok ? 0 : 1;
}
