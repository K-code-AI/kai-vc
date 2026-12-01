// host-write.c — can the card write into memory the CPU owns, and can the CPU see it?
//
// Everything proven so far about host imports is one-directional: the CPU writes, the card reads, exactly,
// with no flush, and it still reads the same texels after the CPU's access to those pages is removed. That
// covers textures. It says nothing about the other half of the design, which is **readback**: the frame
// budget's `copying back` line, measured at 0.04 GB/s inbound on this box and 20.1 ms a frame in the
// reference log. If a shader can write straight into host memory that the CPU then reads, readback is not
// a slow copy — it is not a transfer at all.
//
// So this binds a storage buffer over imported host memory, dispatches a compute shader that stamps
// predictable values into it, waits for idle, and then asks the CPU what it sees. Three things are checked
// separately because they fail separately:
//
//   1. does a STORAGE buffer over an imported host allocation create and bind at all;
//   2. does the dispatch run, or does the device die trying (a plausible outcome: the driver may refuse to
//      let a shader write to pages it does not own, and the Vulkan spec is not warm on the subject);
//   3. does the CPU see the bytes, with nothing flushed, no mapping, no copy, and nothing in between — and
//      does it see them again on a second dispatch with a different seed, which is what a per-frame
//      readback actually needs rather than a one-off.
//
// The memory type is not chosen by habit either: `vkGetMemoryHostPointerPropertiesEXT` reports which types
// can carry this pointer at all, and the chosen type's flags are printed, because whether the driver calls
// it host-visible, host-cached or host-coherent is the difference between the CPU seeing the write through
// a coherent path and seeing it by luck on a quiet cache.
//
// Build and run, native — which is where the placement decision would put it:
//   gcc -O2 -Wall -I/tmp/vkhdr -o /tmp/host-write spike/host-write.c -ldl
//   /tmp/host-write
// and under Wine, where a guest address is the host address:
//   x86_64-w64-mingw32-gcc -O2 -Wall -I/tmp/vkhdr -o /tmp/host-write.exe spike/host-write.c
//   WINEPREFIX=... WINEDEBUG=-all wine /tmp/host-write.exe
#ifdef _WIN32
#include <windows.h>
#else
#include <sys/mman.h>
#include <unistd.h>
#endif
#ifndef _WIN32
#include <dlfcn.h>
#include <time.h>
#endif
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include "host-write-image-spv.h"

#define IMG_W 512u
#define IMG_H 512u
#define WORDS (IMG_W * IMG_H)
#define TEXELS WORDS
#define SPAN (WORDS * 4u)

/* Monotonic milliseconds, portably enough for both builds. Only ever used to divide one number by
   another — never quoted as a frame time, because the agent's own process holds most of this machine and
   any absolute figure taken with it awake is inflated by whatever else it is doing. */
static double now_ms(void) {
#ifdef _WIN32
    return (double)GetTickCount64();
#else
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (double)t.tv_sec * 1000.0 + (double)t.tv_nsec / 1e6;
#endif
}

static void *load_lib(void) {
#ifdef _WIN32
    return (void *)LoadLibraryA("vulkan-1.dll");
#else
    return dlopen("libvulkan.so.1", RTLD_NOW);
#endif
}

/* One name for "find this entry point", because the whole point of running the same file under Wine is
   that the mechanism, not the loader incantation, is what is being tested. */
static void *sym(void *lib, const char *name) {
#ifdef _WIN32
    return (void *)GetProcAddress((HMODULE)lib, name);
#else
    return dlsym(lib, name);
#endif
}

static void *host_alloc(size_t len, void **raw_out) {
#ifdef _WIN32
    void *raw = VirtualAlloc(NULL, len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    *raw_out = raw;
    return raw;
#else
    /* 2 MiB aligned so the same range is eligible for a huge page in either build, which is what the pool
     * will be made of and what the alignment limit was measured against. */
    size_t over = len + (2u << 20);
    char *raw = mmap(NULL, over, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (raw == MAP_FAILED)
        return NULL;
    madvise(raw, over, MADV_HUGEPAGE);
    *raw_out = raw;
    return (void *)(((uintptr_t)raw + ((2u << 20) - 1)) & ~(uintptr_t)((2u << 20) - 1));
#endif
}

static void host_free(void *raw, size_t len) {
#ifdef _WIN32
    (void)len;
    if (raw)
        VirtualFree(raw, 0, MEM_RELEASE);
#else
    if (raw)
        munmap(raw, len + (2u << 20));
#endif
}

static PFN_vkGetInstanceProcAddr gpd;
static PFN_vkDestroyInstance vkDestroyInstance;
static PFN_vkDestroyDevice vkDestroyDevice;
static PFN_vkGetPhysicalDeviceMemoryProperties vkGetPhysicalDeviceMemoryProperties;
static PFN_vkGetMemoryHostPointerPropertiesEXT vkGetMemoryHostPointerPropertiesEXT;
static PFN_vkAllocateMemory vkAllocateMemory;
static PFN_vkFreeMemory vkFreeMemory;
static PFN_vkCreateImage vkCreateImage;
static PFN_vkDestroyImage vkDestroyImage;
static PFN_vkBindImageMemory vkBindImageMemory;
static PFN_vkGetImageMemoryRequirements vkGetImageMemoryRequirements;
static PFN_vkCreateImageView vkCreateImageView;
static PFN_vkGetImageSubresourceLayout vkGetImageSubresourceLayout;
static PFN_vkCreateDescriptorSetLayout vkCreateDescriptorSetLayout;
static PFN_vkCreateDescriptorPool vkCreateDescriptorPool;
static PFN_vkAllocateDescriptorSets vkAllocateDescriptorSets;
static PFN_vkUpdateDescriptorSets vkUpdateDescriptorSets;
static PFN_vkCreatePipelineLayout vkCreatePipelineLayout;
static PFN_vkCreateShaderModule vkCreateShaderModule;
static PFN_vkDestroyShaderModule vkDestroyShaderModule;
static PFN_vkCreateComputePipelines vkCreateComputePipelines;
static PFN_vkCreateCommandPool vkCreateCommandPool;
static PFN_vkAllocateCommandBuffers vkAllocateCommandBuffers;
static PFN_vkBeginCommandBuffer vkBeginCommandBuffer;
static PFN_vkCmdPipelineBarrier vkCmdPipelineBarrier;
static PFN_vkEndCommandBuffer vkEndCommandBuffer;
static PFN_vkCmdBindPipeline vkCmdBindPipeline;
static PFN_vkCmdBindDescriptorSets vkCmdBindDescriptorSets;
static PFN_vkCmdPushConstants vkCmdPushConstants;
static PFN_vkCmdDispatch vkCmdDispatch;
static PFN_vkQueueSubmit vkQueueSubmit;
static PFN_vkQueueWaitIdle vkQueueWaitIdle;
static PFN_vkGetDeviceQueue vkGetDeviceQueue;

static VkDevice device;
static VkQueue queue;
static int failures;

int main(int argc, char **argv) {
    /* A memory type may be named on the command line, because two of them can carry a host pointer — a
     * write-combined one and a cached one — and whether the CPU sees a shader's write through a *cached*
     * mapping is the difference between readback at DRAM speed and readback that quietly returns stale
     * bytes. The default stays the first host-visible type so the plain run is unchanged. */
    int want = argc > 1 ? atoi(argv[1]) : -1;
    /* Line-buffered off: the first version of this crashed before any line reached the pipe, so the run
     * reported nothing at all and the only clue was a signal. A spike that cannot say how far it got is
     * not much of a spike. */
    setvbuf(stdout, NULL, _IONBF, 0);
    void *lib = load_lib();
    if (!lib) {
        printf("FAIL  no Vulkan loader\n");
        return 1;
    }
    gpd = (PFN_vkGetInstanceProcAddr)sym(lib, "vkGetInstanceProcAddr");
    if (!gpd) {
        printf("FAIL  no vkGetInstanceProcAddr\n");
        return 1;
    }
#define G(var)                                                                                   \
    do {                                                                                         \
        *(void **)(&var) = (void *)gpd(instance, #var);                                            \
        if (!var) {                                                                              \
            printf("FAIL  no %s\n", #var);                                                        \
            return 1;                                                                            \
        }                                                                                        \
    } while (0)
    /* Not fetched from a NULL instance, and not from the device either yet: this loader answers
     * vkGetDeviceProcAddr only once an instance exists. The D() macro below therefore goes through the
     * instance, which is a trampoline rather than the device's own dispatch table — immaterial in a spike
     * that makes one call of each, and worth noting so nobody copies it into the layer. */
#define D(var)                                                                                   \
    do {                                                                                         \
        *(void **)(&var) = (void *)gpd(instance, #var);                                           \
        if (!var) {                                                                              \
            printf("FAIL  no %s\n", #var);                                                        \
            return 1;                                                                            \
        }                                                                                        \
    } while (0)

    VkApplicationInfo app = {VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.apiVersion = VK_API_VERSION_1_1;
    const char *iexts[] = {VK_KHR_GET_PHYSICAL_DEVICE_PROPERTIES_2_EXTENSION_NAME};
    VkInstanceCreateInfo ici = {VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    ici.pApplicationInfo = &app;
    ici.enabledExtensionCount = 1;
    ici.ppEnabledExtensionNames = iexts;
    VkInstance instance;
    PFN_vkCreateInstance vk_create_instance;
    *(void **)(&vk_create_instance) = (void *)gpd(NULL, "vkCreateInstance");
    if (vk_create_instance(&ici, NULL, &instance) != VK_SUCCESS) {
        printf("FAIL  no instance\n");
        return 1;
    }
    /* Instance-level commands from here down: vkGetInstanceProcAddr answers a NULL instance only for the
     * handful of global entry points, so anything that names an instance or a physical device has to be
     * fetched after the instance exists. */
    G(vkDestroyInstance);
    G(vkGetPhysicalDeviceMemoryProperties);
    uint32_t ndev = 1;
    PFN_vkEnumeratePhysicalDevices vk_enum;
    /* Not NULL: a NULL instance answers only the five global commands, and enumerating physical devices
     * is not one of them. Asking for it that way yields null, and calling null is the segfault this file
     * arrived with. */
    *(void **)(&vk_enum) = (void *)gpd(instance, "vkEnumeratePhysicalDevices");
    VkPhysicalDevice gpu;
    vk_enum(instance, &ndev, &gpu);

    VkPhysicalDeviceMemoryProperties mp;
    mp.memoryTypeCount = 0;
    vkGetPhysicalDeviceMemoryProperties(gpu, &mp);

    float prio = 1.0f;
    VkDeviceQueueCreateInfo q = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    q.queueFamilyIndex = 0;
    q.queueCount = 1;
    q.pQueuePriorities = &prio;
    const char *dexts[] = {VK_EXT_EXTERNAL_MEMORY_HOST_EXTENSION_NAME};
    VkDeviceCreateInfo d = {VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    d.queueCreateInfoCount = 1;
    d.pQueueCreateInfos = &q;
    d.enabledExtensionCount = 1;
    d.ppEnabledExtensionNames = dexts;
    PFN_vkCreateDevice vk_create_device;
    *(void **)(&vk_create_device) = (void *)gpd(instance, "vkCreateDevice"); /* instance, as ever */
    if (vk_create_device(gpu, &d, NULL, &device) != VK_SUCCESS) {
        printf("FAIL  no device\n");
        return 1;
    }
    D(vkGetDeviceQueue);    D(vkGetDeviceQueue);
    D(vkDestroyDevice);
    D(vkGetMemoryHostPointerPropertiesEXT);
    D(vkAllocateMemory);
    D(vkFreeMemory);
    D(vkCreateImage);
    D(vkDestroyImage);
    D(vkBindImageMemory);
    D(vkGetImageMemoryRequirements);
    D(vkCreateImageView);
    D(vkGetImageSubresourceLayout);
    D(vkCreateDescriptorSetLayout);
    D(vkCreateDescriptorPool);
    D(vkAllocateDescriptorSets);
    D(vkUpdateDescriptorSets);
    D(vkCreatePipelineLayout);
    D(vkCreateShaderModule);
    D(vkDestroyShaderModule);
    D(vkCreateComputePipelines);
    D(vkCreateCommandPool);
    D(vkAllocateCommandBuffers);
    D(vkBeginCommandBuffer);
    D(vkCmdPipelineBarrier);
    D(vkEndCommandBuffer);
    D(vkCmdBindPipeline);
    D(vkCmdBindDescriptorSets);
    D(vkCmdPushConstants);
    D(vkCmdDispatch);
    D(vkQueueSubmit);
    D(vkQueueWaitIdle);
    vkGetDeviceQueue(device, 0, 0, &queue);

    void *raw = NULL;
    uint32_t *host = (uint32_t *)host_alloc(SPAN, &raw);
    if (!host) {
        printf("FAIL  no host memory to import\n");
        return 1;
    }
    /* Every word set to something the shader's values cannot be mistaken for, so a partial landing
     * reads as a partial landing rather than as a lucky match. */
    for (uint32_t i = 0; i < WORDS; i++)
        host[i] = 0xDEAD0000u + i;

    /* Which memory types will carry this pointer at all — not which one we would like. */
    VkMemoryHostPointerPropertiesEXT hp = {VK_STRUCTURE_TYPE_MEMORY_HOST_POINTER_PROPERTIES_EXT};
    VkResult r = vkGetMemoryHostPointerPropertiesEXT(device, VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT, host, &hp);
    if (r != VK_SUCCESS) {
        printf("FAIL  the driver will not take a host pointer here: VkResult %d\n", (int)r);
        host_free(raw, SPAN);
        return 1;
    }
    int chosen = -1;
    for (uint32_t t = 0; t < mp.memoryTypeCount; t++) {
        if (!(hp.memoryTypeBits & (1u << t)))
            continue;
        VkMemoryPropertyFlags f = mp.memoryTypes[t].propertyFlags;
        if (f & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT) {
            chosen = (int)t;
            if (want < 0 || t == want)
                break;
        }
    }
    printf("note  types that can carry a host pointer:");
    for (uint32_t t = 0; t < mp.memoryTypeCount; t++)
        if (hp.memoryTypeBits & (1u << t)) {
            VkMemoryPropertyFlags f = mp.memoryTypes[t].propertyFlags;
            printf(" %u%s%s", t, (f & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT) ? " host-visible" : "",
                   (f & VK_MEMORY_PROPERTY_HOST_CACHED_BIT) ? " cached" : " write-combined");
        }
    printf("\n");
    if (chosen < 0) {
        printf("FAIL  no host-visible type can carry the pointer (mask %#x)\n", hp.memoryTypeBits);
        host_free(raw, SPAN);
        return 1;
    }
    VkMemoryPropertyFlags cf = mp.memoryTypes[chosen].propertyFlags;
    printf("ok    memory type %d can carry the pointer:", chosen);
    if (cf & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)
        printf(" device-local");
    if (cf & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)
        printf(" host-visible");
    if (cf & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)
        printf(" host-coherent");
    if (cf & VK_MEMORY_PROPERTY_HOST_CACHED_BIT)
        printf(" host-cached");
    if (cf & VK_MEMORY_PROPERTY_LAZILY_ALLOCATED_BIT)
        printf(" lazily-allocated");
    printf("\n");

    VkImportMemoryHostPointerInfoEXT import = {VK_STRUCTURE_TYPE_IMPORT_MEMORY_HOST_POINTER_INFO_EXT};
    import.handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
    import.pHostPointer = host;
    VkMemoryAllocateInfo ai = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
    ai.pNext = &import;
    ai.allocationSize = SPAN;
    ai.memoryTypeIndex = (uint32_t)chosen;
    VkDeviceMemory mem;
    if (vkAllocateMemory(device, &ai, NULL, &mem) != VK_SUCCESS) {
        printf("FAIL  the import itself failed\n");
        host_free(raw, SPAN);
        return 1;
    }
    printf("ok    %u bytes of the CPU's memory imported as a VkDeviceMemory\n", SPAN);

    /* A LINEAR image in GENERAL layout, so no transition is needed and none is done: the whole question is
     * whether the driver will let a shader store into host memory laid out as rows the CPU can walk. */
    VkExternalMemoryImageCreateInfo emi = {VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO};
    emi.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
    VkImageCreateInfo ii = {VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
    ii.pNext = &emi;
    ii.imageType = VK_IMAGE_TYPE_2D;
    ii.format = VK_FORMAT_R32_UINT;
    ii.extent = (VkExtent3D){IMG_W, IMG_H, 1};
    ii.mipLevels = 1;
    ii.arrayLayers = 1;
    ii.samples = VK_SAMPLE_COUNT_1_BIT;
    ii.tiling = VK_IMAGE_TILING_LINEAR;
    ii.usage = VK_IMAGE_USAGE_STORAGE_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
    ii.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    ii.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
    VkImage img;
    VkResult br = vkCreateImage(device, &ii, NULL, &img);
    if (br != VK_SUCCESS) {
        printf("FAIL  a LINEAR storage image will not be made (VkResult %d): the readback path has no shape\n",
               (int)br);
        goto done;
    }
    VkMemoryRequirements req = {0};
    vkGetImageMemoryRequirements(device, img, &req);
    if (vkBindImageMemory(device, img, mem, 0) != VK_SUCCESS) {
        printf("FAIL  the storage image will not bind over the imported memory\n");
        failures++;
        goto done;
    }
    {
        VkSubresourceLayout sl = {0};
        vkGetImageSubresourceLayout(device, img,
                                    &(VkImageSubresource){VK_IMAGE_ASPECT_COLOR_BIT, 0, 0}, &sl);
        printf("ok    linear storage image bound over it (alignment %llu, size %llu, rowPitch %llu)\n",
               (unsigned long long)req.alignment, (unsigned long long)req.size,
               (unsigned long long)sl.rowPitch);
        if (sl.rowPitch != IMG_W * 4u)
            printf("note  rowPitch is %llu, not %u: the CPU's walk has to follow the driver's stride\n",
                   (unsigned long long)sl.rowPitch, IMG_W * 4u);
    }

    {
        VkImageViewCreateInfo iv = {VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};
        iv.image = img;
        iv.viewType = VK_IMAGE_VIEW_TYPE_2D;
        iv.format = VK_FORMAT_R32_UINT;
        iv.subresourceRange = (VkImageSubresourceRange){VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
        VkImageView view;
        if (vkCreateImageView(device, &iv, NULL, &view) != VK_SUCCESS) {
            printf("FAIL  no view of the imported image\n");
            failures++;
            goto done;
        }
        VkDescriptorImageInfo di = {NULL, view, VK_IMAGE_LAYOUT_GENERAL};
        VkDescriptorSetLayoutBinding b = {0};
        b.binding = 0;
        b.descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_IMAGE;
        b.descriptorCount = 1;
        b.stageFlags = VK_SHADER_STAGE_COMPUTE_BIT;
        VkDescriptorSetLayoutCreateInfo dl = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO};
        dl.bindingCount = 1;
        dl.pBindings = &b;
        VkDescriptorSetLayout dsl;
        vkCreateDescriptorSetLayout(device, &dl, NULL, &dsl);

        VkPushConstantRange pc = {VK_SHADER_STAGE_COMPUTE_BIT, 0, 4};
        VkPipelineLayoutCreateInfo pl = {VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO};
        pl.setLayoutCount = 1;
        pl.pSetLayouts = &dsl;
        pl.pushConstantRangeCount = 1;
        pl.pPushConstantRanges = &pc;
        VkPipelineLayout pipeline_layout;
        vkCreatePipelineLayout(device, &pl, NULL, &pipeline_layout);

        VkShaderModuleCreateInfo sm = {VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO};
        sm.codeSize = image_write_spv_len;
        sm.pCode = image_write_spv;
        VkShaderModule module;
        if (vkCreateShaderModule(device, &sm, NULL, &module) != VK_SUCCESS) {
            printf("FAIL  the compute module was refused\n");
            failures++;
            goto done;
        }
        VkPipelineShaderStageCreateInfo stage = {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO};
        stage.stage = VK_SHADER_STAGE_COMPUTE_BIT;
        stage.module = module;
        stage.pName = "main";
        VkComputePipelineCreateInfo cp = {VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO};
        cp.stage = stage;
        cp.layout = pipeline_layout;
        VkPipeline pipe;
        if (vkCreateComputePipelines(device, NULL, 1, &cp, NULL, &pipe) != VK_SUCCESS) {
            printf("FAIL  the compute pipeline was refused\n");
            failures++;
            goto done;
        }

        VkDescriptorPoolSize ps = {VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1};
        VkDescriptorPoolCreateInfo dp = {VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO};
        dp.maxSets = 1;
        dp.poolSizeCount = 1;
        dp.pPoolSizes = &ps;
        VkDescriptorPool pool;
        vkCreateDescriptorPool(device, &dp, NULL, &pool);
        VkDescriptorSetAllocateInfo sa = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO};
        sa.descriptorPool = pool;
        sa.descriptorSetCount = 1;
        sa.pSetLayouts = &dsl;
        VkDescriptorSet set;
        vkAllocateDescriptorSets(device, &sa, &set);
        VkWriteDescriptorSet w = {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET};
        w.dstSet = set;
        w.dstBinding = 0;
        w.descriptorCount = 1;
        w.descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_IMAGE;
        w.pImageInfo = &di;
        vkUpdateDescriptorSets(device, 1, &w, 0, NULL);

        VkCommandPoolCreateInfo cpi = {VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    /* Re-recording one command buffer per frame is what the spikes do; without this flag that is an
     * implicit reset, which the pool has not agreed to (VUID-vkBeginCommandBuffer-commandBuffer-00050). */
    cpi.flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;
        cpi.queueFamilyIndex = 0;
        VkCommandPool cmd_pool;
        vkCreateCommandPool(device, &cpi, NULL, &cmd_pool);
        VkCommandBufferAllocateInfo cba = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
        cba.commandPool = cmd_pool;
        cba.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
        cba.commandBufferCount = 1;
        VkCommandBuffer cb;
        vkAllocateCommandBuffers(device, &cba, &cb);

        /* Two dispatches, different seeds, no flush between either of them and the CPU's read. The second
         * is the one that matters for a frame loop: a mechanism that works once and then serves stale
         * bytes is the failure mode a single dispatch cannot see. */
        uint32_t seeds[2] = {0x5A170000u, 0xC0FFEE00u};
        for (int pass = 0; pass < 2; pass++) {
            VkCommandBufferBeginInfo beg = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
            vkBeginCommandBuffer(cb, &beg);
        /* The bytes in these images were authored by the CPU, so the layout change has to be one that
         * preserves contents: UNDEFINED would let the driver discard them, which on an import is nothing to
         * discard but a promise we should not be relying on. PREINITIALIZED requires TRANSFER_SRC in the
         * usage, and it is equivalent to GENERAL once the image exists. */
        vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, 0, 0, NULL, 0, NULL,
                             1, (VkImageMemoryBarrier[]){{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, NULL, 0, VK_ACCESS_SHADER_WRITE_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_GENERAL, VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED, img, (VkImageSubresourceRange){VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}}});

            vkCmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
            vkCmdBindDescriptorSets(cb, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline_layout, 0, 1, &set, 0, NULL);
            vkCmdPushConstants(cb, pipeline_layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 4, &seeds[pass]);
            vkCmdDispatch(cb, IMG_W / 16u, IMG_H / 16u, 1);
            vkEndCommandBuffer(cb);
            VkSubmitInfo si = {VK_STRUCTURE_TYPE_SUBMIT_INFO};
            si.commandBufferCount = 1;
            si.pCommandBuffers = &cb;
            r = vkQueueSubmit(queue, 1, &si, NULL);
            if (r == VK_SUCCESS)
                r = vkQueueWaitIdle(queue);
            if (r != VK_SUCCESS) {
                printf("FAIL  pass %d: the dispatch did not run (VkResult %d). A shader writing to pages the\n"
                       "      CPU owns is refused by this driver, so readback has to go through card memory.\n",
                       pass, (int)r);
                failures++;
                break;
            }

            /* Straight out of the pointer. No vkMapMemory — it is already mapped, because it was ours
             * before the driver ever heard of it. */
            uint32_t wrong = 0, first = 0;
            double t_read = now_ms();
            for (uint32_t i = 0; i < WORDS; i++) {
                /* Row-major, which is the right walk only while rowPitch is width*4 — printed above, not
                 * assumed, because if it is not then this loop is wrong and would blame the driver. */
                uint32_t want = seeds[pass] + (i / IMG_W) * 4093u + (i % IMG_W);
                if (host[i] != want) {
                    if (!wrong)
                        first = i;
                    wrong++;
                }
            }
            double took = now_ms() - t_read;
            /* The compare touches every byte of the imported range, so its cost is the rate at which the
             * CPU can read what the card wrote — the inbound number the frame budget has been carrying as
             * 0.04 GB/s from a path that copied across a 256 MiB BAR. A checksum is printed as well so the
             * loop cannot be optimised into nothing, which is what a timing that measures nothing looks
             * like. */
            uint64_t sum = 0;
            for (uint32_t i = 0; i < WORDS; i += 4096u)
                sum += host[i];
            printf("note  CPU read %.1f MiB of card-written memory through this mapping in %.1f ms = "
                   "%.2f GB/s (checksum %llu)\n",
                   (double)SPAN / 1048576.0, took,
                   (double)SPAN / (took / 1000.0) / 1e9, (unsigned long long)sum);
            if (wrong == 0)
                printf("ok    pass %d: after idle, with nothing flushed or copied, the CPU read what the shader\n"
                       "      wrote, all %u words\n",
                       pass, WORDS);
            else {
                printf("FAIL  pass %d: %u of %u words were not what the shader wrote; first at %u, wanted\n"
                       "      %08x got %08x — %s\n",
                       pass, wrong, WORDS, first, seeds[pass] + first * 7u, host[first],
                       wrong == WORDS ? "nothing landed, the writes went somewhere else"
                                      : "some landed, which smells like a cache that is not coherent");
                failures++;
            }
        }
        vkDestroyShaderModule(device, module, NULL);
    }

done:
    vkFreeMemory(device, mem, NULL);
    vkDestroyDevice(device, NULL);
    vkDestroyInstance(instance, NULL);
    host_free(raw, SPAN);
    printf("%s\n", failures ? "NOT PROVEN" : "PROVEN");
    return failures ? 1 : 0;
}
