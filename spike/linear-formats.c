/* linear-formats.c — which formats may be LINEAR, SAMPLED, and over the title's own memory?

   The design says: a texture the title streamed into its own memory is sampled there, through an image
   imported from that address, with no copy. `spike/host-sample.c` proved that for RGBA8. It also left a
   question that decides how much of a real game's texture set the sentence covers, because almost every
   texture in a shipped title is block-compressed:

     Is a LINEAR image even legal for a BC format, and is it legal over an imported host pointer?

   This is not hypothetical in the direction that matters. `spike/host-import.c` found that OPTIMAL tiling
   is refused over host memory on this driver, so if LINEAR is also refused for BC1–BC7, then compressed
   textures cannot be sampled in place at all and must be copied into VRAM — which is most of the traffic
   this layer exists to delete, and the per-kind table has to say so per kind rather than discover it in
   a play session.

   Three things are asked per format, and each separately, because a refusal that comes from LINEAR is a
   different design problem from a refusal that comes from the host import:

     1. what the driver reports for LINEAR tiling and for OPTIMAL tiling (a query, allocates nothing);
     2. whether a LINEAR + SAMPLED image can be created at all (no host pointer involved);
     3. whether one can be created with a host handle, imported and bound.

   It runs both natively and under Wine, because those are two different answers and the layer only gets
   the one it runs in.

     native: gcc -O2 -Wall -o /tmp/linear-formats-linux spike/linear-formats.c -ldl
     wine:   x86_64-w64-mingw32-gcc -O2 -Wall -I/tmp/vkhdr -o /tmp/linear-formats.exe spike/linear-formats.c
  */

#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>

#ifdef _WIN32
#include <windows.h>
static void *lib_open(const char *name) { return (void *)LoadLibraryA(name); }
static void *lib_sym(void *lib, const char *name) { return (void *)GetProcAddress((HMODULE)lib, name); }
#else
#include <dlfcn.h>
#include <sys/mman.h>
static void *lib_open(const char *name) { return dlopen(name, RTLD_NOW); }
static void *lib_sym(void *lib, const char *name) { return dlsym(lib, name); }
#endif

static PFN_vkGetInstanceProcAddr get_proc;
static PFN_vkCreateInstance vk_create_instance;
static PFN_vkDestroyInstance vk_destroy_instance;
static PFN_vkEnumeratePhysicalDevices vk_enumerate_physicals;
static PFN_vkGetPhysicalDeviceProperties vk_props;
static PFN_vkGetPhysicalDeviceFormatProperties2 vk_format_props2;
static PFN_vkCreateDevice vk_create_device;
static PFN_vkDestroyDevice vk_destroy_device;
static PFN_vkCreateImage vk_create_image;
static PFN_vkDestroyImage vk_destroy_image;
static PFN_vkGetImageMemoryRequirements vk_image_reqs;
static PFN_vkGetImageSubresourceLayout vk_subresource_layout;
static PFN_vkAllocateMemory vk_alloc_memory;
static PFN_vkFreeMemory vk_free_memory;
static PFN_vkBindImageMemory vk_bind_image;
static PFN_vkGetPhysicalDeviceMemoryProperties vk_mem_props;

/* What the title's texture stream actually contains, plus the formats that answer a different question:
 * R8G8B8A8 is the case already proven, a depth format is one the GPU writes rather than the CPU, and an
 * unsupported family shows the table is telling the truth about what it does not know. */
static struct {
    const char *name;
    VkFormat format;
} FORMATS[] = {
    {"R8G8B8A8_UNORM", VK_FORMAT_R8G8B8A8_UNORM},
    {"R8G8B8A8_SRGB", VK_FORMAT_R8G8B8A8_SRGB},
    {"B8G8R8A8_UNORM", VK_FORMAT_B8G8R8A8_UNORM},
    {"R16G16B16A16_SFLOAT", VK_FORMAT_R16G16B16A16_SFLOAT},
    {"R32_SFLOAT", VK_FORMAT_R32_SFLOAT},
    {"BC1_RGB_UNORM_BLOCK", VK_FORMAT_BC1_RGB_UNORM_BLOCK},
    {"BC1_RGBA_UNORM_BLOCK", VK_FORMAT_BC1_RGBA_UNORM_BLOCK},
    {"BC2_UNORM_BLOCK", VK_FORMAT_BC2_UNORM_BLOCK},
    {"BC3_UNORM_BLOCK", VK_FORMAT_BC3_UNORM_BLOCK},
    {"BC4_UNORM_BLOCK", VK_FORMAT_BC4_UNORM_BLOCK},
    {"BC5_UNORM_BLOCK", VK_FORMAT_BC5_UNORM_BLOCK},
    {"BC6H_UF16_BLOCK", VK_FORMAT_BC6H_UFLOAT_BLOCK},
    {"BC7_UNORM_BLOCK", VK_FORMAT_BC7_UNORM_BLOCK},
    {"D24_UNORM_S8_UINT", VK_FORMAT_D24_UNORM_S8_UINT},
    {"D32_SFLOAT", VK_FORMAT_D32_SFLOAT},
    {"ETC2_R8G8B8_UNORM_BLOCK", VK_FORMAT_ETC2_R8G8B8_UNORM_BLOCK},
};

#define FLAG(feat, bit) ((feat & (VkFormatFeatureFlags)(bit)) ? 'Y' : '.')

static void *host_block;

/* A page-aligned block of ordinary process memory, one per run, reused for every import attempt. */
static void *host_alloc(size_t bytes) {
#ifdef _WIN32
    void *raw = VirtualAlloc(NULL, bytes + 65536, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    if (!raw)
        return NULL;
    return (void *)(((uintptr_t)raw + 65535) & ~(uintptr_t)65535);
#else
    void *p = mmap(NULL, bytes, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    return p == MAP_FAILED ? NULL : p;
#endif
}

/* Try to create a LINEAR, SAMPLED image, and — when asked — to back it with the host block. The two
 * refusals mean different things, so they are tried and reported separately: "create -4" from the plain
 * attempt says the format cannot be linear at all, and "import -4" from the second says linear is fine
 * but the driver will not take our memory for it. */
static void try_create(VkDevice device, VkPhysicalDevice physical, VkFormat format, int with_host,
                       char *verdict, size_t room) {
    VkExternalMemoryImageCreateInfo external;
    memset(&external, 0, sizeof(external));
    external.sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO;
    external.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;

    VkImageCreateInfo info;
    memset(&info, 0, sizeof(info));
    info.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO;
    if (with_host)
        info.pNext = &external;
    info.imageType = VK_IMAGE_TYPE_2D;
    info.format = format;
    info.extent.width = 64; /* 16x16 blocks, a multiple of every block size in the table */
    info.extent.height = 64;
    info.extent.depth = 1;
    info.mipLevels = 1;
    info.arrayLayers = 1;
    info.samples = VK_SAMPLE_COUNT_1_BIT;
    info.tiling = VK_IMAGE_TILING_LINEAR;
    info.usage = VK_IMAGE_USAGE_SAMPLED_BIT;
    info.initialLayout = VK_IMAGE_LAYOUT_GENERAL;

    VkImage image = VK_NULL_HANDLE;
    VkResult created = vk_create_image(device, &info, NULL, &image);
    if (created != VK_SUCCESS) {
        snprintf(verdict, room, "create %d", (int)created);
        return;
    }
    if (!with_host) {
        vk_destroy_image(device, image, NULL);
        snprintf(verdict, room, "ok");
        return;
    }
    /* The row pitch the driver expects for a linear image of this format. The title computes a pitch
     * for a streamed texture and writes rows into the pool at that stride, so this is the number the
     * pool's layout has to agree with — a texture whose rows land half a block apart is not a texture.
     * For RGBA8 the answer was already measured (width x 4, exact); these are the compressed ones. */
    VkSubresourceLayout rows;
    memset(&rows, 0, sizeof(rows));
    VkImageSubresource sub;
    memset(&sub, 0, sizeof(sub));
    sub.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
    vk_subresource_layout(device, image, &sub, &rows);
    VkMemoryRequirements reqs;
    vk_image_reqs(device, image, &reqs);
    VkPhysicalDeviceMemoryProperties mem;
    vk_mem_props(physical, &mem);
    uint32_t type = 0xFFFFFFFF;
    for (uint32_t i = 0; i < mem.memoryTypeCount; i++)
        if ((reqs.memoryTypeBits & (1u << i)) &&
            (mem.memoryTypes[i].propertyFlags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)) {
            type = i;
            break;
        }
    if (type == 0xFFFFFFFF) {
        vk_destroy_image(device, image, NULL);
        snprintf(verdict, room, "no host type");
        return;
    }
    VkImportMemoryHostPointerInfoEXT import;
    memset(&import, 0, sizeof(import));
    import.sType = VK_STRUCTURE_TYPE_IMPORT_MEMORY_HOST_POINTER_INFO_EXT;
    import.handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
    import.pHostPointer = host_block;
    VkMemoryAllocateInfo alloc;
    memset(&alloc, 0, sizeof(alloc));
    alloc.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO;
    alloc.pNext = &import;
    alloc.allocationSize = reqs.size;
    alloc.memoryTypeIndex = type;
    VkDeviceMemory memory = VK_NULL_HANDLE;
    VkResult got = vk_alloc_memory(device, &alloc, NULL, &memory);
    if (got != VK_SUCCESS) {
        vk_destroy_image(device, image, NULL);
        snprintf(verdict, room, "import %d, row %llu", (int)got, (unsigned long long)rows.rowPitch);
        return;
    }
    VkResult bound = vk_bind_image(device, image, memory, 0);
    vk_free_memory(device, memory, NULL);
    vk_destroy_image(device, image, NULL);
    snprintf(verdict, room,
             bound == VK_SUCCESS ? "ok, %llu B, row %llu" : "bind %d, row %llu",
             (unsigned long long)reqs.size, (unsigned long long)rows.rowPitch);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
#ifdef _WIN32
    void *lib = lib_open("vulkan-1.dll");
#else
    void *lib = lib_open("libvulkan.so.1");
#endif
    if (!lib) {
        printf("FAIL  the Vulkan loader did not open\n");
        return 1;
    }
    get_proc = (PFN_vkGetInstanceProcAddr)lib_sym(lib, "vkGetInstanceProcAddr");
    if (!get_proc) {
        printf("FAIL  no vkGetInstanceProcAddr\n");
        return 1;
    }
    vk_create_instance = (PFN_vkCreateInstance)get_proc(NULL, "vkCreateInstance");
    host_block = host_alloc(1u << 20);
    if (!host_block) {
        printf("FAIL  no host memory to import\n");
        return 1;
    }

    VkApplicationInfo app;
    memset(&app, 0, sizeof(app));
    app.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO;
    app.apiVersion = VK_MAKE_VERSION(1, 1, 0);
    VkInstanceCreateInfo create;
    memset(&create, 0, sizeof(create));
    create.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO;
    create.pApplicationInfo = &app;
    VkInstance instance = VK_NULL_HANDLE;
    if (vk_create_instance(&create, NULL, &instance) != VK_SUCCESS) {
        printf("FAIL  no instance\n");
        return 1;
    }

#define LOAD(var, api)                                                                                   \
    var = (void *)get_proc(instance, api);                                                               \
    if (!var) {                                                                                          \
        printf("FAIL  %s is not reachable\n", api);                                                      \
        return 1;                                                                                        \
    }
    LOAD(vk_destroy_instance, "vkDestroyInstance")
    LOAD(vk_enumerate_physicals, "vkEnumeratePhysicalDevices")
    LOAD(vk_props, "vkGetPhysicalDeviceProperties")
    LOAD(vk_format_props2, "vkGetPhysicalDeviceFormatProperties2")
    LOAD(vk_create_device, "vkCreateDevice")
    LOAD(vk_destroy_device, "vkDestroyDevice")
    LOAD(vk_create_image, "vkCreateImage")
    LOAD(vk_destroy_image, "vkDestroyImage")
    LOAD(vk_image_reqs, "vkGetImageMemoryRequirements")
    LOAD(vk_subresource_layout, "vkGetImageSubresourceLayout")
    LOAD(vk_alloc_memory, "vkAllocateMemory")
    LOAD(vk_free_memory, "vkFreeMemory")
    LOAD(vk_bind_image, "vkBindImageMemory")
    LOAD(vk_mem_props, "vkGetPhysicalDeviceMemoryProperties")

    VkPhysicalDevice physical = VK_NULL_HANDLE;
    uint32_t count = 1;
    if (vk_enumerate_physicals(instance, &count, &physical) != VK_SUCCESS || count == 0) {
        printf("FAIL  no device\n");
        return 1;
    }
    VkPhysicalDeviceProperties device_props;
    vk_props(physical, &device_props);
    printf("device: %s\n\n", device_props.deviceName);
    printf("%-26s  lin  opt | linear image | with a host handle: size and row pitch\n", "format");
    printf("%-26s  samp samp | created      | import\n", "");

    for (size_t i = 0; i < sizeof(FORMATS) / sizeof(FORMATS[0]); i++) {
        VkFormatProperties2 props;
        memset(&props, 0, sizeof(props));
        props.sType = VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2;
        vk_format_props2(physical, FORMATS[i].format, &props);

        /* A device with the host-import extension, made once per format so a refusal on one format
         * cannot be an artefact of state left behind by another. */
        static const char *want[] = {"VK_EXT_external_memory_host"};
        float priority = 1.0f;
        VkDeviceQueueCreateInfo qc;
        memset(&qc, 0, sizeof(qc));
        qc.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO;
        qc.queueCount = 1;
        qc.pQueuePriorities = &priority;
        VkDeviceCreateInfo dc;
        memset(&dc, 0, sizeof(dc));
        dc.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO;
        dc.queueCreateInfoCount = 1;
        dc.pQueueCreateInfos = &qc;
        dc.enabledExtensionCount = 1;
        dc.ppEnabledExtensionNames = want;
        VkDevice device = VK_NULL_HANDLE;
        if (vk_create_device(physical, &dc, NULL, &device) != VK_SUCCESS) {
            printf("%-26s  (no device with the host-import extension)\n", FORMATS[i].name);
            continue;
        }

        char plain[64], imported[64];
        try_create(device, physical, FORMATS[i].format, 0, plain, sizeof(plain));
        try_create(device, physical, FORMATS[i].format, 1, imported, sizeof(imported));

        printf("%-26s   %c    %c   | %-11s | %s\n", FORMATS[i].name,
               FLAG(props.formatProperties.linearTilingFeatures, VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT),
               FLAG(props.formatProperties.optimalTilingFeatures, VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT),
               plain, imported);
        vk_destroy_device(device, NULL);
    }
    vk_destroy_instance(instance, NULL);
    return 0;
}
