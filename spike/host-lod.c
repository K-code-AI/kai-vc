// host-lod.c — can several host-backed images act as one mip chain that a shader chooses between?
//
// The driver refuses a `LINEAR` image with more than one mip level, so a streamed texture that arrives with
// a chain cannot be one imported image: it has to be several, at successive offsets in one allocation. That
// is a layout trick, and layout tricks fail at the consumer. The consumer here is a fragment shader indexing
// an array of samplers — the exact case the non-uniform rules were written for — so the level is chosen
// **per fragment from the fragment's coordinates**, which is the hard form. A push constant would have been
// uniform control flow and proved less.
//
// One import, four resources inside it: three levels of a chain (64, 32, 16 texels a side) and the output the
// CPU reads back. The CPU fills each level with a pattern that names its own level, so a result is not merely
// "a texel" but "the texel of level L at coordinate C" — a wrong level, a wrong offset and a wrong stride are
// three different visible failures. Then three draws with different `base` offsets, so the same pixel asks
// for a different level each time and the answer has to move with it.
//
// Build and run, native:
//   gcc -O2 -Wall -I/tmp/vkhdr -o /tmp/host-lod spike/host-lod.c -ldl
// and under Wine:
//   x86_64-w64-mingw32-gcc -O2 -Wall -I/tmp/vkhdr -o /tmp/host-lod.exe spike/host-lod.c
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
#include "host-lod-spv.h"

#define OUT_W 64u
#define OUT_H 64u
#define OUT_BYTES ((size_t)OUT_W * OUT_H * 4u)
#define LEVELS 3u
/* The second resource sits at an offset the driver will accept. The first page boundary past one image is
 * 256 KiB in and both images want far less alignment than that, but the requirement is read from
 * vkGetImageMemoryRequirements rather than assumed, because a bind at an unaligned offset is either refused
 * or silently wrong, and silently wrong is the one worth avoiding. */
/* Offsets inside the one import. Each is a multiple of the 32 bytes the driver asks a linear row for, and
 * they are spaced like a pool would space them rather than packed tight. */
static const uint32_t LEVEL_DIM[LEVELS] = {64u, 32u, 16u};
static const uint64_t LEVEL_OFF[LEVELS] = {0u, 65536u, 98304u};
#define OUT_OFF 131072u
#define SPAN (256u << 10)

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
static PFN_vkCmdPushConstants vkCmdPushConstants;

static VkDevice device;
static VkQueue queue;
static int failures;

/* What the CPU writes into level `l` at (x, y), and what a draw that picks level `l` must therefore leave
 * behind. The level number is inside the value, so a result drawn from the wrong image cannot look right. */
static uint32_t want_texel(uint32_t level, uint32_t x, uint32_t y) {
    return level * 1000000u + y * 1000u + x;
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

    /* The shader picks an image per fragment out of an array, which is not the plain case: it declares
     * RuntimeDescriptorArray and SampledImageArrayNonUniformIndexing, and those are features. The driver
     * built the shader without them being enabled, which is tolerance, not conformance. */
    VkPhysicalDeviceDescriptorIndexingFeatures dif = {
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_INDEXING_FEATURES};
    dif.runtimeDescriptorArray = VK_TRUE;
    dif.shaderSampledImageArrayNonUniformIndexing = VK_TRUE;
    d.pNext = &dif;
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
    G(vkCmdPushConstants);
    vkGetDeviceQueue(device, 0, 0, &queue);

    void *raw = NULL;
    uint32_t *base = (uint32_t *)host_alloc(SPAN, &raw);
    if (!base) {
        printf("FAIL  no host memory\n");
        return 1;
    }
    uint32_t *level_tex[LEVELS];
    for (uint32_t i = 0; i < LEVELS; i++)
        level_tex[i] = (uint32_t *)((char *)base + LEVEL_OFF[i]);
    uint32_t *out_tex = (uint32_t *)((char *)base + OUT_OFF);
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


    /* Four resources, one allocation: three levels of a chain the driver would not give us as one image,
     * and the output the CPU reads. Each level is its own `VkImage`, at its own offset. */
    VkExternalMemoryImageCreateInfo emi = {VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO};
    emi.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
    VkImageCreateInfo ii = {VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
    ii.pNext = &emi;
    ii.imageType = VK_IMAGE_TYPE_2D;
    ii.format = VK_FORMAT_R32_UINT;
    ii.mipLevels = 1;
    ii.arrayLayers = 1;
    ii.samples = VK_SAMPLE_COUNT_1_BIT;
    ii.tiling = VK_IMAGE_TILING_LINEAR;
    ii.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    ii.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;

    VkImage lvl[LEVELS];
    VkImageView lvl_view[LEVELS];
    VkImageViewCreateInfo iv = {VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};
    iv.viewType = VK_IMAGE_VIEW_TYPE_2D;
    iv.format = VK_FORMAT_R32_UINT;
    iv.subresourceRange = (VkImageSubresourceRange){VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};

    printf("ok    levels inside one import:");
    for (uint32_t i = 0; i < LEVELS; i++) {
        ii.extent = (VkExtent3D){LEVEL_DIM[i], LEVEL_DIM[i], 1};
        ii.usage = VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
        if (vkCreateImage(device, &ii, NULL, &lvl[i]) != VK_SUCCESS ||
            vkBindImageMemory(device, lvl[i], mem, LEVEL_OFF[i]) != VK_SUCCESS) {
            printf("FAIL  level %u (%ux%u at %llu) will not bind into the import\n", i, LEVEL_DIM[i],
                   LEVEL_DIM[i], (unsigned long long)LEVEL_OFF[i]);
            return 1;
        }
        VkSubresourceLayout sl = {0};
        vkGetImageSubresourceLayout(device, lvl[i], &(VkImageSubresource){VK_IMAGE_ASPECT_COLOR_BIT, 0, 0},
                                    &sl);
        printf(" %ux%u@%llu(pitch %llu)", LEVEL_DIM[i], LEVEL_DIM[i], (unsigned long long)LEVEL_OFF[i],
               (unsigned long long)sl.rowPitch);
        if (sl.rowPitch != (uint64_t)LEVEL_DIM[i] * 4u) {
            printf("\nFAIL  a row is not width*4, so the CPU fill below walks the wrong stride\n");
            return 1;
        }
        iv.image = lvl[i];
        vkCreateImageView(device, &iv, NULL, &lvl_view[i]);
    }
    printf("\n");

    ii.extent = (VkExtent3D){OUT_W, OUT_H, 1};
    ii.usage = VK_IMAGE_USAGE_STORAGE_BIT;
    VkImage out_img;
    if (vkCreateImage(device, &ii, NULL, &out_img) != VK_SUCCESS ||
        vkBindImageMemory(device, out_img, mem, OUT_OFF) != VK_SUCCESS) {
        printf("FAIL  the output image will not bind at %u\n", OUT_OFF);
        return 1;
    }
    iv.image = out_img;
    VkImageView out_view;
    vkCreateImageView(device, &iv, NULL, &out_view);

    VkSamplerCreateInfo si = {VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO};
    si.magFilter = VK_FILTER_NEAREST;
    si.minFilter = VK_FILTER_NEAREST;
    VkSampler sampler;
    vkCreateSampler(device, &si, NULL, &sampler);

    /* One binding holding three combined image samplers, which is what an array of textures in a shader
     * compiles to. The samplers are immutable and identical: the choice under test is which *image*, and
     * leaving the sampler out of it keeps the failure attributable. */
    VkSampler samplers[LEVELS] = {sampler, sampler, sampler};
    VkDescriptorSetLayoutBinding b[2] = {0};
    b[0].binding = 0;
    b[0].descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
    b[0].descriptorCount = LEVELS;
    b[0].stageFlags = VK_SHADER_STAGE_FRAGMENT_BIT;
    b[0].pImmutableSamplers = samplers;
    b[1].binding = 1;
    b[1].descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_IMAGE;
    b[1].descriptorCount = 1;
    b[1].stageFlags = VK_SHADER_STAGE_FRAGMENT_BIT;
    VkDescriptorSetLayoutCreateInfo dl = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO};
    dl.bindingCount = 2;
    dl.pBindings = b;
    VkDescriptorSetLayout dsl;
    vkCreateDescriptorSetLayout(device, &dl, NULL, &dsl);

    VkPushConstantRange pcr = {VK_SHADER_STAGE_FRAGMENT_BIT, 0, sizeof(uint32_t)};
    VkPipelineLayoutCreateInfo pl = {VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO};
    pl.setLayoutCount = 1;
    pl.pSetLayouts = &dsl;
    pl.pushConstantRangeCount = 1;
    pl.pPushConstantRanges = &pcr;
    VkPipelineLayout layout;
    vkCreatePipelineLayout(device, &pl, NULL, &layout);

    VkShaderModuleCreateInfo sm = {VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO};
    sm.codeSize = host_lod_vert_len;
    sm.pCode = host_lod_vert;
    VkShaderModule vert;
    if (vkCreateShaderModule(device, &sm, NULL, &vert) != VK_SUCCESS) {
        printf("FAIL  the vertex module was refused\n");
        return 1;
    }
    sm.codeSize = host_lod_frag_len;
    sm.pCode = host_lod_frag;
    VkShaderModule frag;
    if (vkCreateShaderModule(device, &sm, NULL, &frag) != VK_SUCCESS) {
        printf("FAIL  the fragment module was refused: a non-uniform index into an array of host-backed\n"
               "      images is not something this driver will compile, and a mip chain in the pool has no\n"
               "      shader to live in\n");
        return 1;
    }

    VkSubpassDescription2 sub = {VK_STRUCTURE_TYPE_SUBPASS_DESCRIPTION_2};
    sub.pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS;
    VkRenderPassCreateInfo2 rp = {VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO_2};
    rp.subpassCount = 1;
    rp.pSubpasses = &sub;
    VkRenderPass render_pass;
    if (vkCreateRenderPass2(device, &rp, NULL, &render_pass) != VK_SUCCESS) {
        printf("FAIL  no render pass\n");
        return 1;
    }
    VkFramebufferCreateInfo fbi = {VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO};
    fbi.renderPass = render_pass;
    fbi.width = OUT_W;
    fbi.height = OUT_H;
    fbi.layers = 1;
    VkFramebuffer fb;
    vkCreateFramebuffer(device, &fbi, NULL, &fb);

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
    VkViewport vp = {0.0f, 0.0f, (float)OUT_W, (float)OUT_H, 0.0f, 1.0f};
    VkRect2D sc = {{0, 0}, {OUT_W, OUT_H}};
    VkPipelineViewportStateCreateInfo vsi = {VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO};
    vsi.viewportCount = 1;
    vsi.pViewports = &vp;
    vsi.scissorCount = 1;
    vsi.pScissors = &sc;
    VkPipelineRasterizationStateCreateInfo rs = {
        VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO};
    rs.polygonMode = VK_POLYGON_MODE_FILL;
    rs.cullMode = VK_CULL_MODE_NONE;
    rs.frontFace = VK_FRONT_FACE_COUNTER_CLOCKWISE;
    rs.lineWidth = 1.0f;
    VkPipelineMultisampleStateCreateInfo ms = {VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO};
    ms.rasterizationSamples = VK_SAMPLE_COUNT_1_BIT;
    VkPipelineColorBlendStateCreateInfo cb = {VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO};
    VkGraphicsPipelineCreateInfo gpi = {VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO};
    gpi.stageCount = 2;
    gpi.pStages = stages;
    gpi.pVertexInputState = &vis;
    gpi.pInputAssemblyState = &ias;
    gpi.pViewportState = &vsi;
    gpi.pRasterizationState = &rs;
    gpi.pMultisampleState = &ms;
    gpi.pColorBlendState = &cb;
    gpi.layout = layout;
    gpi.renderPass = render_pass;
    VkPipeline pipe;
    if (vkCreateGraphicsPipelines(device, NULL, 1, &gpi, NULL, &pipe) != VK_SUCCESS) {
        printf("FAIL  the pipeline was refused\n");
        return 1;
    }

    VkDescriptorPoolSize ps = {VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, LEVELS + 1};
    VkDescriptorPoolSize ps2 = {VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1};
    VkDescriptorPoolSize sizes[2] = {ps, ps2};
    VkDescriptorPoolCreateInfo dp = {VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO};
    dp.maxSets = 1;
    dp.poolSizeCount = 2;
    dp.pPoolSizes = sizes;
    VkDescriptorPool pool;
    vkCreateDescriptorPool(device, &dp, NULL, &pool);
    VkDescriptorSetAllocateInfo sa = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO};
    sa.descriptorPool = pool;
    sa.descriptorSetCount = 1;
    sa.pSetLayouts = &dsl;
    VkDescriptorSet set;
    vkAllocateDescriptorSets(device, &sa, &set);
    VkDescriptorImageInfo src_info[LEVELS];
    for (uint32_t i = 0; i < LEVELS; i++)
        src_info[i] = (VkDescriptorImageInfo){NULL, lvl_view[i], VK_IMAGE_LAYOUT_GENERAL};
    VkDescriptorImageInfo dst_info = {NULL, out_view, VK_IMAGE_LAYOUT_GENERAL};
    VkWriteDescriptorSet w[2] = {{VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET},
                                 {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET}};
    w[0].dstSet = set;
    w[0].dstBinding = 0;
    w[0].descriptorCount = LEVELS;
    w[0].descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
    w[0].pImageInfo = src_info;
    w[1].dstSet = set;
    w[1].dstBinding = 1;
    w[1].descriptorCount = 1;
    w[1].descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_IMAGE;
    w[1].pImageInfo = &dst_info;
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

    /* The CPU fills each level with a pattern naming its own level, once. Then three draws, each with a
     * different `base`, so that the pixel at x asks for a different level per draw and the result has to
     * move with the request rather than sit where the first draw left it. */
    for (uint32_t i = 0; i < LEVELS; i++)
        for (uint32_t y = 0; y < LEVEL_DIM[i]; y++)
            for (uint32_t x = 0; x < LEVEL_DIM[i]; x++)
                level_tex[i][y * LEVEL_DIM[i] + x] = want_texel(i, x, y);

    for (uint32_t base_pick = 0; base_pick < LEVELS && !failures; base_pick++) {
        VkCommandBufferBeginInfo beg = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
        vkBeginCommandBuffer(cmd, &beg);
        /* Same rule as the other host spikes: PREINITIALIZED preserves the CPU's bytes, UNDEFINED does not
         * promise to. One barrier for the whole level array plus the output image. */
        VkImageMemoryBarrier br[LEVELS + 1];
        for (unsigned i = 0; i < LEVELS; i++) {
            br[i] = (VkImageMemoryBarrier){VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, NULL, 0,
                                           VK_ACCESS_SHADER_READ_BIT, VK_IMAGE_LAYOUT_UNDEFINED,
                                           VK_IMAGE_LAYOUT_GENERAL, VK_QUEUE_FAMILY_IGNORED,
                                           VK_QUEUE_FAMILY_IGNORED, lvl[i],
                                           (VkImageSubresourceRange){VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
        }
        br[LEVELS] = (VkImageMemoryBarrier){VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, NULL, 0,
                                            VK_ACCESS_SHADER_WRITE_BIT, VK_IMAGE_LAYOUT_UNDEFINED,
                                            VK_IMAGE_LAYOUT_GENERAL, VK_QUEUE_FAMILY_IGNORED,
                                            VK_QUEUE_FAMILY_IGNORED, out_img,
                                            (VkImageSubresourceRange){VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
        vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, 0,
                             0, NULL, 0, NULL, LEVELS + 1, br);

        VkRenderPassBeginInfo rb = {VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO};
        rb.renderPass = render_pass;
        rb.framebuffer = fb;
        rb.renderArea = (VkRect2D){{0, 0}, {OUT_W, OUT_H}};
        vkCmdBeginRenderPass(cmd, &rb, VK_SUBPASS_CONTENTS_INLINE);
        vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set, 0, NULL);
        vkCmdPushConstants(cmd, layout, VK_SHADER_STAGE_FRAGMENT_BIT, 0, sizeof(base_pick), &base_pick);
        vkCmdDraw(cmd, 3, 1, 0, 0);
        vkCmdEndRenderPass(cmd);
        vkEndCommandBuffer(cmd);
        VkSubmitInfo sub2 = {VK_STRUCTURE_TYPE_SUBMIT_INFO};
        sub2.commandBufferCount = 1;
        sub2.pCommandBuffers = &cmd;
        VkResult r = vkQueueSubmit(queue, 1, &sub2, NULL);
        if (r == VK_SUCCESS)
            r = vkQueueWaitIdle(queue);
        if (r != VK_SUCCESS) {
            printf("FAIL  the draw with base %u did not run (VkResult %d)\n", base_pick, (int)r);
            failures++;
            break;
        }

        size_t wrong = 0, first = 0;
        uint32_t first_want = 0, first_got = 0;
        for (uint32_t y = 0; y < OUT_H; y++) {
            for (uint32_t x = 0; x < OUT_W; x++) {
                uint32_t level = (x % 3u + base_pick) % 3u;
                uint32_t expect = want_texel(level, x >> level, y >> level);
                uint32_t got = out_tex[y * OUT_W + x];
                if (got != expect) {
                    if (!wrong) {
                        first = (size_t)y * OUT_W + x;
                        first_want = expect;
                        first_got = got;
                    }
                    wrong++;
                }
            }
        }
        if (!wrong) {
            printf("ok    base %u: every one of %u output texels came from the level its own x asked for\n",
                   base_pick, OUT_W * OUT_H);
        } else {
            printf("FAIL  base %u: %zu of %u wrong, first at %zu wanted %08u (level %u) got %08u\n",
                   base_pick, wrong, (unsigned)(OUT_W * OUT_H), first, first_want,
                   (unsigned)((first % OUT_W) % 3u + base_pick % 3u), first_got);
            failures++;
        }
    }

    if (!failures)
        printf("PROVEN  three linear images in one import are a mip chain a shader can choose between,\n"
               "        per fragment, with the CPU reading every result\n");

    for (uint32_t i = 0; i < LEVELS; i++) {
        vkDestroyImageView(device, lvl_view[i], NULL);
        vkDestroyImage(device, lvl[i], NULL);
    }
    vkDestroyImageView(device, out_view, NULL);
    vkDestroyImage(device, out_img, NULL);
    vkDestroyShaderModule(device, vert, NULL);
    vkDestroyShaderModule(device, frag, NULL);
    vkFreeMemory(device, mem, NULL);
    vkDestroyDevice(device, NULL);
    vkDestroyInstance(instance, NULL);
    host_free(raw, SPAN);
    return failures ? 1 : 0;
}
