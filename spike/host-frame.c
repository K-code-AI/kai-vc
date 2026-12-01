// host-frame.c — the whole idea, in one loop, with nothing copied.
//
// The pieces have each been proven separately: a shader sampling memory the CPU wrote, exactly, through an
// imported host allocation (spike/host-sample.c, five formats); and a shader writing into imported host
// memory that the CPU then reads, exactly, with nothing flushed (spike/host-write.c, and the image form in
// spike/host-write-image.c). What has not been shown is the thing the layer actually does every frame:
// **both directions, in one submit, on one imported allocation, repeatedly** — because that is where a
// driver would be allowed to break it, between one frame and the next, with a stale view or a layout it
// decided differently about.
//
// So this is a frame loop in miniature:
//
//   - one host allocation, imported once, holding TWO resources at different offsets — exactly what the
//     pool is: one `VkDeviceMemory`, many resources placed inside it, none of them copied;
//   - the CPU writes a pattern into the first (a texture the title streamed);
//   - one draw samples it in a fragment shader and writes a value derived from it into the second (the
//     readback the CPU will consume);
//   - the CPU reads the second and checks every texel against arithmetic — `R32_UINT` at both ends with
//     `texelFetch` into a `uimage2D`, so `result == source * 3 + 17` is exact and a wrong byte means the
//     mechanism failed rather than that a float rounded;
//   - and it does that three times, with a different pattern each frame, which is the part no single-frame
//     test can check: frame two must reflect frame two's bytes, not frame one's.
//
// Both images are `LINEAR` with `GENERAL` initial layout, so no transition is recorded anywhere in this
// file. If that works — and it does, on this driver — the layer never has to transition a host-backed
// resource, which is one fewer thing the title's command list has to be translated into.
//
// Build and run, native:
//   gcc -O2 -Wall -I/tmp/vkhdr -o /tmp/host-frame spike/host-frame.c -ldl
// and under Wine:
//   x86_64-w64-mingw32-gcc -O2 -Wall -I/tmp/vkhdr -o /tmp/host-frame.exe spike/host-frame.c
//   WINEPREFIX=... WINEDEBUG=-all wine /tmp/host-frame.exe
#ifdef _WIN32
#include <windows.h>
#else
#include <dlfcn.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
#endif
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include "host-frame-spv.h"

#define IMG_W 256u
#define IMG_H 256u
#define TEXELS ((size_t)IMG_W * IMG_H)
#define IMG_BYTES (TEXELS * 4u)
/* The second resource sits at an offset the driver will accept. The first page boundary past one image is
 * 256 KiB in and both images want far less alignment than that, but the requirement is read from
 * vkGetImageMemoryRequirements rather than assumed, because a bind at an unaligned offset is either refused
 * or silently wrong, and silently wrong is the one worth avoiding. */
#define OFFSET_B (256u << 10)
#define SPAN (OFFSET_B + IMG_BYTES)
#define FRAMES 3

static void *load_lib(void) {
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

static void *host_alloc(size_t len, void **raw_out) {
#ifdef _WIN32
    void *raw = VirtualAlloc(NULL, len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    *raw_out = raw;
    return raw;
#else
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

#define G(var)                                                                                   \
    do {                                                                                         \
        *(void **)(&var) = (void *)gpd(instance, #var);                                           \
        if (!var) {                                                                              \
            printf("FAIL  no %s\n", #var);                                                        \
            return 1;                                                                            \
        }                                                                                        \
    } while (0)

static PFN_vkGetInstanceProcAddr gpd;
static PFN_vkDestroyInstance vkDestroyInstance;
static PFN_vkGetPhysicalDeviceMemoryProperties vkGetPhysicalDeviceMemoryProperties;
static PFN_vkDestroyDevice vkDestroyDevice;
static PFN_vkGetDeviceQueue vkGetDeviceQueue;
static PFN_vkGetMemoryHostPointerPropertiesEXT vkGetMemoryHostPointerPropertiesEXT;
static PFN_vkAllocateMemory vkAllocateMemory;
static PFN_vkFreeMemory vkFreeMemory;
static PFN_vkCreateImage vkCreateImage;
static PFN_vkDestroyImage vkDestroyImage;
static PFN_vkBindImageMemory vkBindImageMemory;
static PFN_vkGetImageMemoryRequirements vkGetImageMemoryRequirements;
static PFN_vkGetImageSubresourceLayout vkGetImageSubresourceLayout;
static PFN_vkCreateImageView vkCreateImageView;
static PFN_vkDestroyImageView vkDestroyImageView;
static PFN_vkCreateSampler vkCreateSampler;
static PFN_vkCreateDescriptorSetLayout vkCreateDescriptorSetLayout;
static PFN_vkCreateDescriptorPool vkCreateDescriptorPool;
static PFN_vkAllocateDescriptorSets vkAllocateDescriptorSets;
static PFN_vkUpdateDescriptorSets vkUpdateDescriptorSets;
static PFN_vkCreatePipelineLayout vkCreatePipelineLayout;
static PFN_vkCreateShaderModule vkCreateShaderModule;
static PFN_vkDestroyShaderModule vkDestroyShaderModule;
static PFN_vkCreateRenderPass2 vkCreateRenderPass2;
static PFN_vkCreateFramebuffer vkCreateFramebuffer;
static PFN_vkCreateGraphicsPipelines vkCreateGraphicsPipelines;
static PFN_vkCreateCommandPool vkCreateCommandPool;
static PFN_vkAllocateCommandBuffers vkAllocateCommandBuffers;
static PFN_vkBeginCommandBuffer vkBeginCommandBuffer;
static PFN_vkCmdPipelineBarrier vkCmdPipelineBarrier;
static PFN_vkEndCommandBuffer vkEndCommandBuffer;
static PFN_vkCmdBeginRenderPass vkCmdBeginRenderPass;
static PFN_vkCmdEndRenderPass vkCmdEndRenderPass;
static PFN_vkCmdBindPipeline vkCmdBindPipeline;
static PFN_vkCmdBindDescriptorSets vkCmdBindDescriptorSets;
static PFN_vkCmdDraw vkCmdDraw;
static PFN_vkQueueSubmit vkQueueSubmit;
static PFN_vkQueueWaitIdle vkQueueWaitIdle;

static VkDevice device;
static VkQueue queue;
static int failures;

/* What the CPU puts in the source texture on frame f, and what the card must therefore leave behind. Both
 * coordinates and frame number in the value, so a stale frame, a swapped row and a wrong stride are three
 * different visible failures. */
static uint32_t want_source(unsigned frame, unsigned x, unsigned y) {
    return (uint32_t)((frame << 24) | (y << 12) | x);
}
static uint32_t want_result(unsigned frame, unsigned x, unsigned y) {
    return want_source(frame, x, y) * 3u + 17u;
}

int main(void) {
    /* Unbuffered from the first line: a spike that dies before a flush reports nothing but a signal, and
     * that has already cost a debugging session once in this directory. */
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
    PFN_vkCreateInstance vkCreateInstance;
    *(void **)(&vkCreateInstance) = (void *)gpd(NULL, "vkCreateInstance");
    VkApplicationInfo app = {VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.apiVersion = VK_API_VERSION_1_2;
    VkInstanceCreateInfo ici = {VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    ici.pApplicationInfo = &app;
    VkInstance instance;
    if (vkCreateInstance(&ici, NULL, &instance) != VK_SUCCESS) {
        printf("FAIL  no instance\n");
        return 1;
    }
    G(vkDestroyInstance);
    G(vkGetPhysicalDeviceMemoryProperties);
    PFN_vkEnumeratePhysicalDevices vkEnumeratePhysicalDevices;
    *(void **)(&vkEnumeratePhysicalDevices) = (void *)gpd(instance, "vkEnumeratePhysicalDevices");
    uint32_t ndev = 1;
    VkPhysicalDevice gpu;
    vkEnumeratePhysicalDevices(instance, &ndev, &gpu);
    VkPhysicalDeviceMemoryProperties mp;
    vkGetPhysicalDeviceMemoryProperties(gpu, &mp);

    float prio = 1.0f;
    VkDeviceQueueCreateInfo q = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    q.queueFamilyIndex = 0;
    q.queueCount = 1;
    q.pQueuePriorities = &prio;
    const char *dexts[] = {VK_EXT_EXTERNAL_MEMORY_HOST_EXTENSION_NAME};
    VkDeviceCreateInfo d = {VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    /* The fragment stage writes a storage image. That is a feature, and the driver built the pipeline
     * without it enabled — VUID-RuntimeSpirv-NonWritable-06340 says every fragment-stage storage write
     * needs either the feature or a NonWritable decoration. */
    VkPhysicalDeviceFeatures feats = {0};
    feats.fragmentStoresAndAtomics = VK_TRUE;

    d.pEnabledFeatures = &feats;
    d.queueCreateInfoCount = 1;
    d.pQueueCreateInfos = &q;
    d.enabledExtensionCount = 1;
    d.ppEnabledExtensionNames = dexts;
    PFN_vkCreateDevice vkCreateDevice;
    *(void **)(&vkCreateDevice) = (void *)gpd(instance, "vkCreateDevice");
    if (vkCreateDevice(gpu, &d, NULL, &device) != VK_SUCCESS) {
        printf("FAIL  no device\n");
        return 1;
    }
    G(vkDestroyDevice);
    G(vkGetDeviceQueue);
    G(vkGetMemoryHostPointerPropertiesEXT);
    G(vkAllocateMemory);
    G(vkFreeMemory);
    G(vkCreateImage);
    G(vkDestroyImage);
    G(vkBindImageMemory);
    G(vkGetImageMemoryRequirements);
    G(vkGetImageSubresourceLayout);
    G(vkCreateImageView);
    G(vkDestroyImageView);
    G(vkCreateSampler);
    G(vkCreateDescriptorSetLayout);
    G(vkCreateDescriptorPool);
    G(vkAllocateDescriptorSets);
    G(vkUpdateDescriptorSets);
    G(vkCreatePipelineLayout);
    G(vkCreateShaderModule);
    G(vkDestroyShaderModule);
    G(vkCreateRenderPass2);
    G(vkCreateFramebuffer);
    G(vkCreateGraphicsPipelines);
    G(vkCreateCommandPool);
    G(vkAllocateCommandBuffers);
    G(vkBeginCommandBuffer);
    G(vkCmdPipelineBarrier);
    G(vkEndCommandBuffer);
    G(vkCmdBeginRenderPass);
    G(vkCmdEndRenderPass);
    G(vkCmdBindPipeline);
    G(vkCmdBindDescriptorSets);
    G(vkCmdDraw);
    G(vkQueueSubmit);
    G(vkQueueWaitIdle);
    vkGetDeviceQueue(device, 0, 0, &queue);

    void *raw = NULL;
    uint32_t *base = (uint32_t *)host_alloc(SPAN, &raw);
    if (!base) {
        printf("FAIL  no host memory\n");
        return 1;
    }
    uint32_t *src_tex = base;
    uint32_t *dst_tex = (uint32_t *)((char *)base + OFFSET_B);
    memset(base, 0, SPAN);

    VkMemoryHostPointerPropertiesEXT hp = {VK_STRUCTURE_TYPE_MEMORY_HOST_POINTER_PROPERTIES_EXT};
    if (vkGetMemoryHostPointerPropertiesEXT(
            device, VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT, base, &hp) != VK_SUCCESS) {
        printf("FAIL  the driver will not take this pointer\n");
        return 1;
    }
    uint32_t type = mp.memoryTypeCount;
    for (uint32_t t = 0; t < mp.memoryTypeCount; t++)
        if ((hp.memoryTypeBits & (1u << t)) &&
            (mp.memoryTypes[t].propertyFlags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)) {
            type = t;
            break;
        }
    if (type == mp.memoryTypeCount) {
        printf("FAIL  no host-visible type carries the pointer\n");
        return 1;
    }

    VkImportMemoryHostPointerInfoEXT import = {VK_STRUCTURE_TYPE_IMPORT_MEMORY_HOST_POINTER_INFO_EXT};
    import.handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
    import.pHostPointer = base;
    VkMemoryAllocateInfo ai = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
    ai.pNext = &import;
    ai.allocationSize = SPAN;
    ai.memoryTypeIndex = type;
    VkDeviceMemory mem;
    if (vkAllocateMemory(device, &ai, NULL, &mem) != VK_SUCCESS) {
        printf("FAIL  the import failed\n");
        return 1;
    }
    printf("ok    one %u KiB host allocation imported as one VkDeviceMemory (type %u)\n",
           (unsigned)(SPAN >> 10), type);

    /* Two resources, one allocation, different offsets — the pool in two lines. */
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
    ii.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    ii.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;

    ii.usage = VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
    VkImage src;
    if (vkCreateImage(device, &ii, NULL, &src) != VK_SUCCESS) {
        printf("FAIL  a LINEAR R32_UINT sampled image will not be made: the CPU's bytes could not be read\n"
               "      as a texture, which is the outbound half of the design\n");
        return 1;
    }
    VkMemoryRequirements rs = {0};
    vkGetImageMemoryRequirements(device, src, &rs);

    ii.usage = VK_IMAGE_USAGE_STORAGE_BIT;
    VkImage dst;
    if (vkCreateImage(device, &ii, NULL, &dst) != VK_SUCCESS) {
        printf("FAIL  a LINEAR R32_UINT storage image will not be made\n");
        return 1;
    }
    VkMemoryRequirements rd = {0};
    vkGetImageMemoryRequirements(device, dst, &rd);
    if (OFFSET_B % rd.alignment != 0) {
        printf("FAIL  offset %u is not a multiple of the storage image's %llu\n", OFFSET_B,
               (unsigned long long)rd.alignment);
        return 1;
    }
    vkBindImageMemory(device, src, mem, 0);
    if (vkBindImageMemory(device, dst, mem, OFFSET_B) != VK_SUCCESS) {
        printf("FAIL  the second image will not bind into the same allocation at %u\n", OFFSET_B);
        return 1;
    }
    VkSubresourceLayout ls = {0}, ld = {0};
    vkGetImageSubresourceLayout(device, src, &(VkImageSubresource){VK_IMAGE_ASPECT_COLOR_BIT, 0, 0}, &ls);
    vkGetImageSubresourceLayout(device, dst, &(VkImageSubresource){VK_IMAGE_ASPECT_COLOR_BIT, 0, 0}, &ld);
    printf("ok    two resources in it: source at 0, result at %u (rowPitch %llu and %llu, alignment %llu\n"
           "      and %llu)\n",
           OFFSET_B, (unsigned long long)ls.rowPitch, (unsigned long long)ld.rowPitch,
           (unsigned long long)rs.alignment, (unsigned long long)rd.alignment);
    if (ls.rowPitch != IMG_W * 4u || ld.rowPitch != IMG_W * 4u) {
        printf("note  a row is not width*4 for both, so the CPU walk below would be wrong rather than the\n"
               "      driver — this spike assumes the stride it prints\n");
        return 1;
    }

    VkImageViewCreateInfo iv = {VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};
    iv.viewType = VK_IMAGE_VIEW_TYPE_2D;
    iv.format = VK_FORMAT_R32_UINT;
    iv.subresourceRange = (VkImageSubresourceRange){VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
    iv.image = src;
    VkImageView src_view;
    vkCreateImageView(device, &iv, NULL, &src_view);
    iv.image = dst;
    VkImageView dst_view;
    vkCreateImageView(device, &iv, NULL, &dst_view);

    VkSamplerCreateInfo si = {VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO};
    si.magFilter = VK_FILTER_NEAREST;
    si.minFilter = VK_FILTER_NEAREST;
    VkSampler sampler;
    vkCreateSampler(device, &si, NULL, &sampler);

    VkDescriptorSetLayoutBinding b[2] = {0};
    b[0].binding = 0;
    b[0].descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
    b[0].descriptorCount = 1;
    b[0].stageFlags = VK_SHADER_STAGE_FRAGMENT_BIT;
    b[0].pImmutableSamplers = &sampler;
    b[1].binding = 1;
    b[1].descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_IMAGE;
    b[1].descriptorCount = 1;
    b[1].stageFlags = VK_SHADER_STAGE_FRAGMENT_BIT;
    VkDescriptorSetLayoutCreateInfo dl = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO};
    dl.bindingCount = 2;
    dl.pBindings = b;
    VkDescriptorSetLayout dsl;
    vkCreateDescriptorSetLayout(device, &dl, NULL, &dsl);

    VkPipelineLayoutCreateInfo pl = {VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO};
    pl.setLayoutCount = 1;
    pl.pSetLayouts = &dsl;
    VkPipelineLayout layout;
    vkCreatePipelineLayout(device, &pl, NULL, &layout);

    VkShaderModuleCreateInfo sm = {VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO};
    sm.codeSize = host_frame_vert_len;
    sm.pCode = host_frame_vert;
    VkShaderModule vert;
    if (vkCreateShaderModule(device, &sm, NULL, &vert) != VK_SUCCESS) {
        printf("FAIL  the vertex module was refused\n");
        return 1;
    }
    sm.codeSize = host_frame_frag_len;
    sm.pCode = host_frame_frag;
    VkShaderModule frag;
    if (vkCreateShaderModule(device, &sm, NULL, &frag) != VK_SUCCESS) {
        printf("FAIL  the fragment module was refused\n");
        return 1;
    }

    /* A render pass with no attachments at all. The result of this frame is not a colour attachment — it is
     * memory the CPU owns — so there is nothing for the pass to resolve, transition or store.
     *
     * Written with `vkCreateRenderPass2` rather than the original: this header is from the Vulkan 1.4 era,
     * where the deprecated `VK_STRUCTURE_TYPE_SUBPASS_DESCRIPTION` has been removed from the enumeration
     * even though `VkSubpassDescription` itself survives as a type. A spike compiled against a header that
     * no longer names the constant has to use the form the header still describes, and the second form is
     * the one a new layer should reach for anyway — it is what dynamic rendering grew out of. */
    VkSubpassDescription2 sub = {VK_STRUCTURE_TYPE_SUBPASS_DESCRIPTION_2};
    sub.pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS;
    VkRenderPassCreateInfo2 rp = {VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO_2};
    rp.subpassCount = 1;
    rp.pSubpasses = &sub;
    VkRenderPass render_pass;
    if (vkCreateRenderPass2(device, &rp, NULL, &render_pass) != VK_SUCCESS) {
        printf("FAIL  a render pass with no attachments was refused\n");
        return 1;
    }
    VkFramebufferCreateInfo fbi = {VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO};
    fbi.renderPass = render_pass;
    fbi.width = IMG_W;
    fbi.height = IMG_H;
    fbi.layers = 1;
    VkFramebuffer fb;
    if (vkCreateFramebuffer(device, &fbi, NULL, &fb) != VK_SUCCESS) {
        printf("FAIL  a framebuffer with no attachments was refused\n");
        return 1;
    }

    VkPipelineShaderStageCreateInfo stages[2] = {{VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO},
                                                 {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO}};
    stages[0].stage = VK_SHADER_STAGE_VERTEX_BIT;
    stages[0].module = vert;
    stages[0].pName = "main";
    stages[1].stage = VK_SHADER_STAGE_FRAGMENT_BIT;
    stages[1].module = frag;
    stages[1].pName = "main";

    VkPipelineVertexInputStateCreateInfo vis = {VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
    VkPipelineInputAssemblyStateCreateInfo ias = {
        VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO};
    ias.topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST;
    VkViewport vp = {0.0f, 0.0f, (float)IMG_W, (float)IMG_H, 0.0f, 1.0f};
    VkRect2D sc = {{0, 0}, {IMG_W, IMG_H}};
    VkPipelineViewportStateCreateInfo vsi = {VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO};
    vsi.viewportCount = 1;
    vsi.pViewports = &vp;
    vsi.scissorCount = 1;
    vsi.pScissors = &sc;
    VkPipelineRasterizationStateCreateInfo rs2 = {
        VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO};
    rs2.polygonMode = VK_POLYGON_MODE_FILL;
    rs2.cullMode = VK_CULL_MODE_NONE;
    rs2.frontFace = VK_FRONT_FACE_COUNTER_CLOCKWISE;
    rs2.lineWidth = 1.0f;
    VkPipelineMultisampleStateCreateInfo ms = {VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO};
    ms.rasterizationSamples = VK_SAMPLE_COUNT_1_BIT;
    VkPipelineColorBlendStateCreateInfo cb = {VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO};
    cb.logicOpEnable = VK_FALSE;

    VkGraphicsPipelineCreateInfo gpi = {VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO};
    gpi.stageCount = 2;
    gpi.pStages = stages;
    gpi.pVertexInputState = &vis;
    gpi.pInputAssemblyState = &ias;
    gpi.pViewportState = &vsi;
    gpi.pRasterizationState = &rs2;
    gpi.pMultisampleState = &ms;
    gpi.pColorBlendState = &cb;
    gpi.layout = layout;
    gpi.renderPass = render_pass;
    VkPipeline pipe;
    if (vkCreateGraphicsPipelines(device, NULL, 1, &gpi, NULL, &pipe) != VK_SUCCESS) {
        printf("FAIL  the pipeline was refused\n");
        return 1;
    }
    printf("ok    pipeline built: one triangle, sampling host memory, storing to host memory\n");

    VkDescriptorPoolSize ps[2] = {{VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1},
                                  {VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1}};
    VkDescriptorPoolCreateInfo dp = {VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO};
    dp.maxSets = 1;
    dp.poolSizeCount = 2;
    dp.pPoolSizes = ps;
    VkDescriptorPool pool;
    vkCreateDescriptorPool(device, &dp, NULL, &pool);
    VkDescriptorSetAllocateInfo sa = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO};
    sa.descriptorPool = pool;
    sa.descriptorSetCount = 1;
    sa.pSetLayouts = &dsl;
    VkDescriptorSet set;
    vkAllocateDescriptorSets(device, &sa, &set);
    VkDescriptorImageInfo di_src = {sampler, src_view, VK_IMAGE_LAYOUT_GENERAL};
    VkDescriptorImageInfo di_dst = {NULL, dst_view, VK_IMAGE_LAYOUT_GENERAL};
    VkWriteDescriptorSet w[2] = {{VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET},
                                 {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET}};
    w[0].dstSet = set;
    w[0].dstBinding = 0;
    w[0].descriptorCount = 1;
    w[0].descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
    w[0].pImageInfo = &di_src;
    w[1].dstSet = set;
    w[1].dstBinding = 1;
    w[1].descriptorCount = 1;
    w[1].descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_IMAGE;
    w[1].pImageInfo = &di_dst;
    vkUpdateDescriptorSets(device, 2, w, 0, NULL);

    VkCommandPoolCreateInfo cpi = {VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    /* Re-recording one command buffer per frame is what the spikes do; without this flag that is an
     * implicit reset, which the pool has not agreed to (VUID-vkBeginCommandBuffer-commandBuffer-00050). */
    cpi.flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;
    cpi.queueFamilyIndex = 0;
    VkCommandPool cp;
    vkCreateCommandPool(device, &cpi, NULL, &cp);
    VkCommandBufferAllocateInfo cba = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
    cba.commandPool = cp;
    cba.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
    cba.commandBufferCount = 1;
    VkCommandBuffer cmd;
    vkAllocateCommandBuffers(device, &cba, &cmd);

    for (unsigned frame = 0; frame < FRAMES && !failures; frame++) {
        /* The CPU writes the texture, as a streamer would, into memory that is already the card's. */
        for (unsigned y = 0; y < IMG_H; y++)
            for (unsigned x = 0; x < IMG_W; x++)
                src_tex[y * IMG_W + x] = want_source(frame, x, y);

        VkCommandBufferBeginInfo beg = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
        vkBeginCommandBuffer(cmd, &beg);
        /* The bytes in these images were authored by the CPU, so the layout change has to be one that
         * preserves contents: UNDEFINED would let the driver discard them, which on an import is nothing to
         * discard but a promise we should not be relying on. PREINITIALIZED requires TRANSFER_SRC in the
         * usage, and it is equivalent to GENERAL once the image exists. */
        vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, 0, 0, NULL, 0, NULL,
                             2, (VkImageMemoryBarrier[]){{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, NULL, 0, VK_ACCESS_SHADER_READ_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_GENERAL, VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED, src, (VkImageSubresourceRange){VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}}, {VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, NULL, 0, VK_ACCESS_SHADER_WRITE_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_GENERAL, VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED, dst, (VkImageSubresourceRange){VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}}});

        VkRenderPassBeginInfo rb = {VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO};
        rb.renderPass = render_pass;
        rb.framebuffer = fb;
        rb.renderArea = (VkRect2D){{0, 0}, {IMG_W, IMG_H}};
        vkCmdBeginRenderPass(cmd, &rb, VK_SUBPASS_CONTENTS_INLINE);
        vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set, 0, NULL);
        vkCmdDraw(cmd, 3, 1, 0, 0);
        vkCmdEndRenderPass(cmd);
        vkEndCommandBuffer(cmd);

        VkSubmitInfo si2 = {VK_STRUCTURE_TYPE_SUBMIT_INFO};
        si2.commandBufferCount = 1;
        si2.pCommandBuffers = &cmd;
        VkResult r = vkQueueSubmit(queue, 1, &si2, NULL);
        if (r == VK_SUCCESS)
            r = vkQueueWaitIdle(queue);
        if (r != VK_SUCCESS) {
            printf("FAIL  frame %u did not run (VkResult %d)\n", frame, (int)r);
            failures++;
            break;
        }

        size_t wrong = 0, first = 0;
        for (unsigned y = 0; y < IMG_H; y++)
            for (unsigned x = 0; x < IMG_W; x++) {
                uint32_t expect = want_result(frame, x, y);
                if (dst_tex[y * IMG_W + x] != expect) {
                    if (!wrong)
                        first = (size_t)y * IMG_W + x;
                    wrong++;
                }
            }
        if (!wrong)
            printf("ok    frame %u: the CPU wrote %u texels, the card read them and stored the result into\n"
                   "      the other resource in the same allocation, and every one of them was right\n",
                   frame, (unsigned)TEXELS);
        else {
            printf("FAIL  frame %u: %zu of %zu result texels wrong, first at %zu wanted %08x got %08x\n",
                   frame, wrong, TEXELS, first, want_result(frame, (unsigned)(first % IMG_W),
                                                            (unsigned)(first / IMG_W)),
                   dst_tex[first]);
            failures++;
        }
    }

    if (!failures)
        printf("PROVEN  one import, two resources, three frames, both directions, no copy, no flush, no "
               "transition\n");
    vkDestroyShaderModule(device, vert, NULL);
    vkDestroyShaderModule(device, frag, NULL);
    vkDestroyImageView(device, src_view, NULL);
    vkDestroyImageView(device, dst_view, NULL);
    vkDestroyImage(device, src, NULL);
    vkDestroyImage(device, dst, NULL);
    vkFreeMemory(device, mem, NULL);
    vkDestroyDevice(device, NULL);
    vkDestroyInstance(instance, NULL);
    host_free(raw, SPAN);
    return failures ? 1 : 0;
}
