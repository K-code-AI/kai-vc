// linear-footprint.c — how much space the driver says a linear image takes, per format and shape.
//
// `GetResourceAllocationInfo` is a slot the layer refuses, and refusing it is not neutral: the title calls it
// to decide how big an allocation to make, so a refusal is a crash or a silent fallback, not a shrug. The
// reason it was refused is honest — answering needs a footprint rule, and a footprint rule written from memory
// of how tiled console layouts work would be wrong in a way only a corrupted texture reveals.
//
// Since this layer answers "linear" for streamed textures, the footprint it must return is the footprint of a
// LINEAR image, and **the driver is the authority on that**: `vkGetImageMemoryRequirements` answers without
// binding, without allocating, and without a queue, so this file asks thousands of questions and moves no
// bytes. What it settles:
//
//   - whether `rowPitch` is `width × bytesPerTexel` for every block size, or padded for some (the 4-byte case
//     was measured at 1024/2048/4096; the rest is assumed, and assumptions about pitch are how the last row
//     of a texture lands in the next resource);
//   - what a width that is not a multiple of the block width, or of 4, does to the pitch — 127 and 129 are in
//     the table on purpose;
//   - how a mip chain is charged: is `size` the pitch of mip 0 times the sum of the heights, or the sum of
//     each mip's own pitch times its height? Those differ as soon as a pitch is padded, and a layer that
//     picks the wrong one under-allocates by exactly the amount nobody notices until a mip 4 reads garbage;
//   - the alignment the driver wants, which is what the pool's offsets must respect for a card-visible image.
//
// Block-compressed formats are the interesting row: a BC texture's texel size is not a thing, its unit is a
// 4x4 block, and a rule that multiplies width by a bytes-per-texel number is wrong by 16x on the pitch.
//
// Build and run:
//   gcc -O2 -Wall -I/tmp/vkhdr -o /tmp/linear-footprint spike/linear-footprint.c -ldl
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>

static PFN_vkGetInstanceProcAddr gpd;
static PFN_vkDestroyInstance vkDestroyInstance;
static PFN_vkDestroyDevice vkDestroyDevice;
static PFN_vkCreateImage vkCreateImage;
static PFN_vkDestroyImage vkDestroyImage;
static PFN_vkGetImageMemoryRequirements vkGetImageMemoryRequirements;
static PFN_vkGetImageSubresourceLayout vkGetImageSubresourceLayout;

#define G(var)                                                                                   \
    do {                                                                                         \
        *(void **)(&var) = (void *)gpd(instance, #var);                                           \
        if (!var) {                                                                              \
            printf("FAIL  no %s\n", #var);                                                        \
            return 1;                                                                            \
        }                                                                                        \
    } while (0)

/* One row of the table: a format, the block it is made of, and a name short enough to read in a column. */
struct Fmt {
    VkFormat f;
    const char *name;
    uint32_t block_w, block_h, block_bytes;
};

static const struct Fmt FMTS[] = {
    {VK_FORMAT_R8_UNORM, "r8", 1, 1, 1},
    {VK_FORMAT_R8G8B8A8_UNORM, "rgba8", 1, 1, 4},
    {VK_FORMAT_B8G8R8A8_UNORM, "bgra8", 1, 1, 4},
    {VK_FORMAT_R16_UNORM, "r16", 1, 1, 2},
    {VK_FORMAT_R16G16B16A16_SFLOAT, "rgba16f", 1, 1, 8},
    {VK_FORMAT_R32G32B32A32_SFLOAT, "rgba32f", 1, 1, 16},
    {VK_FORMAT_BC1_RGB_UNORM_BLOCK, "bc1", 4, 4, 8},
    {VK_FORMAT_BC3_UNORM_BLOCK, "bc3", 4, 4, 16},
    {VK_FORMAT_BC4_UNORM_BLOCK, "bc4", 4, 4, 8},
    {VK_FORMAT_BC5_UNORM_BLOCK, "bc5", 4, 4, 16},
    {VK_FORMAT_BC6H_UFLOAT_BLOCK, "bc6h", 4, 4, 16},
    {VK_FORMAT_BC7_UNORM_BLOCK, "bc7", 4, 4, 16},
};

/* Shapes worth asking about: powers of two, a width that is not a multiple of a BC block, a height that is,
 * and the resolution the title's render targets are near. */
/* Powers of two, a width that is not a multiple of a BC block, a height that is, the resolution the title's
 * render targets are near — and the small end, because a mip chain ends at 1x1 and 2x2 and the last levels
 * are charged by the same rule. A rule inferred from big textures alone guessed wrong about one of these. */
static const uint32_t DIMS[][2] = {
    {1, 1}, {4, 4}, {8, 8}, {16, 16}, {64, 64}, {127, 127}, {129, 65}, {256, 256}, {1920, 1080}, {3840, 2160}
};

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    void *lib = dlopen("libvulkan.so.1", RTLD_NOW);
    if (!lib) {
        printf("FAIL  no loader\n");
        return 1;
    }
    gpd = (PFN_vkGetInstanceProcAddr)dlsym(lib, "vkGetInstanceProcAddr");
    PFN_vkCreateInstance vkCreateInstance;
    *(void **)(&vkCreateInstance) = (void *)gpd(NULL, "vkCreateInstance");
    VkApplicationInfo app = {VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.apiVersion = VK_API_VERSION_1_1;
    VkInstanceCreateInfo ici = {VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    ici.pApplicationInfo = &app;
    VkInstance instance;
    if (vkCreateInstance(&ici, NULL, &instance) != VK_SUCCESS) {
        printf("FAIL  no instance\n");
        return 1;
    }
    G(vkDestroyInstance);
    PFN_vkEnumeratePhysicalDevices vkEnumeratePhysicalDevices;
    *(void **)(&vkEnumeratePhysicalDevices) = (void *)gpd(instance, "vkEnumeratePhysicalDevices");
    uint32_t ndev = 1;
    VkPhysicalDevice gpu;
    vkEnumeratePhysicalDevices(instance, &ndev, &gpu);
    VkDeviceCreateInfo d = {VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    float prio = 1.0f;
    VkDeviceQueueCreateInfo q = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    q.queueFamilyIndex = 0;
    q.queueCount = 1;
    q.pQueuePriorities = &prio;
    d.queueCreateInfoCount = 1;
    d.pQueueCreateInfos = &q;
    PFN_vkCreateDevice vkCreateDevice;
    *(void **)(&vkCreateDevice) = (void *)gpd(instance, "vkCreateDevice");
    VkDevice device;
    if (vkCreateDevice(gpu, &d, NULL, &device) != VK_SUCCESS) {
        printf("FAIL  no device\n");
        return 1;
    }
    G(vkDestroyDevice);
    G(vkCreateImage);
    G(vkDestroyImage);
    G(vkGetImageMemoryRequirements);
    G(vkGetImageSubresourceLayout);
    PFN_vkGetPhysicalDeviceFormatProperties2 p2;
    *(void **)(&p2) = (void *)gpd(instance, "vkGetPhysicalDeviceFormatProperties2");

    uint32_t refused = 0, asked = 0;
    printf("%-9s %10s %4s %12s %8s %10s %10s  %s\n", "format", "WxH", "mips", "size", "align", "pitch0",
           "pitch1", "size is pitch0 x sum(heights)?");
    for (size_t fi = 0; fi < sizeof(FMTS) / sizeof(FMTS[0]); fi++) {
        const struct Fmt *fm = &FMTS[fi];
        VkFormatProperties2 fp = {VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2};
        p2(gpu, fm->f, &fp);
        int linear_sampled =
            (fp.formatProperties.linearTilingFeatures & VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT) != 0;
        for (size_t di = 0; di < sizeof(DIMS) / sizeof(DIMS[0]); di++) {
            uint32_t w = DIMS[di][0], h = DIMS[di][1];
            for (int mip = 0; mip < 2; mip++) {
                uint32_t mips = mip == 0 ? 1u : (uint32_t)(32 - __builtin_clz(w > h ? w : h));
                VkImageCreateInfo ii = {VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
                ii.imageType = VK_IMAGE_TYPE_2D;
                ii.format = fm->f;
                ii.extent = (VkExtent3D){w, h, 1};
                ii.mipLevels = mips;
                ii.arrayLayers = 1;
                ii.samples = VK_SAMPLE_COUNT_1_BIT;
                ii.tiling = VK_IMAGE_TILING_LINEAR;
                ii.usage = VK_IMAGE_USAGE_SAMPLED_BIT;
                ii.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
                ii.initialLayout = VK_IMAGE_LAYOUT_GENERAL;
                VkImage img;
                asked++;
                VkResult r = vkCreateImage(device, &ii, NULL, &img);
                if (r != VK_SUCCESS) {
                    refused++;
                    printf("%-9s %4ux%-5u %4u  refused (%d)%*s", fm->name, w, h, mips, (int)r, 34, "");
                    printf("  linearSampled=%d\n", linear_sampled);
                    continue;
                }
                VkMemoryRequirements req = {0};
                vkGetImageMemoryRequirements(device, img, &req);
                VkSubresourceLayout l0 = {0}, l1 = {0};
                vkGetImageSubresourceLayout(device, img, &(VkImageSubresource){VK_IMAGE_ASPECT_COLOR_BIT, 0, 0},
                                            &l0);
                if (mips > 1)
                    vkGetImageSubresourceLayout(
                        device, img, &(VkImageSubresource){VK_IMAGE_ASPECT_COLOR_BIT, 1, 0}, &l1);
                /* The hypothesis a naive layer would write down: one pitch, all the rows of every mip under
                 * it. Sum the heights the way that hypothesis would. */
                uint64_t rows = 0;
                for (uint32_t m = 0; m < mips; m++) {
                    uint32_t hh = (h + (1u << m) - 1u) >> m;
                    rows += hh;
                }
                uint64_t naive = rows * l0.rowPitch;
                /* The other hypothesis: every mip has its own pitch, and the total is their sum. */
                uint64_t per_mip = 0;
                for (uint32_t m = 0; m < mips; m++) {
                    VkSubresourceLayout lm = {0};
                    vkGetImageSubresourceLayout(
                        device, img, &(VkImageSubresource){VK_IMAGE_ASPECT_COLOR_BIT, m, 0}, &lm);
                    uint32_t hh = (h + (1u << m) - 1u) >> m;
                    per_mip += (uint64_t)lm.rowPitch * hh;
                }
                printf("%-9s %4ux%-5u %4u %12llu %8llu %10llu %10llu  %s%s\n", fm->name, w, h, mips,
                       (unsigned long long)req.size, (unsigned long long)req.alignment,
                       (unsigned long long)l0.rowPitch, (unsigned long long)l1.rowPitch,
                       naive == req.size ? "one-pitch" : (per_mip == req.size ? "per-mip" : "NEITHER"),
                       l0.rowPitch == (uint64_t)((w + fm->block_w - 1u) / fm->block_w) * fm->block_bytes
                           ? ""
                           : "  pitch!=width*block");
                vkDestroyImage(device, img, NULL);
            }
        }
    }
    printf("\n%u of %u linear images were refused; a refusal with linearSampled=1 means the format may be\n",
           refused, asked);
    printf("sampled linearly but not at that mip count.\n");
    /* Every multi-mip linear image above was refused, which is a design constraint and not a detail: a
     * streamed texture arrives with a mip chain. Three things could be the cause and they demand different
     * answers — the mip count itself (then the pool holds one image per level), the `GENERAL` layout we set
     * so no transition is needed (then a transition is the price of host-backed textures), or the format
     * (then nothing to do). One variable at a time, with an OPTIMAL-tiled control that had better work. */
    printf("\nmipLevels, layout and tiling, one at a time (rgba8 64x64):\n");
    /* Sized with room: the first version of this list overran a [12] array by one entry,\n     * printed a `mips=0 OPTIMAL` line that never existed, and would have been believed. */
    struct Probe { uint32_t mips; VkImageLayout lay; VkImageTiling til; } probes[16];
    size_t np = 0;
    for (uint32_t m = 1; m <= 7; m++)
        probes[np++] = (struct Probe){m, VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_TILING_LINEAR};
    for (uint32_t m = 1; m <= 4; m++)
        probes[np++] = (struct Probe){m, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_TILING_LINEAR};
    probes[np++] = (struct Probe){7, VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_TILING_OPTIMAL};
    probes[np++] = (struct Probe){7, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, VK_IMAGE_TILING_LINEAR};
    for (size_t i = 0; i < np; i++) {
        VkImageCreateInfo ii = {VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
        ii.imageType = VK_IMAGE_TYPE_2D;
        ii.format = VK_FORMAT_R8G8B8A8_UNORM;
        ii.extent = (VkExtent3D){64, 64, 1};
        ii.mipLevels = probes[i].mips;
        ii.arrayLayers = 1;
        ii.samples = VK_SAMPLE_COUNT_1_BIT;
        ii.tiling = probes[i].til;
        ii.usage = VK_IMAGE_USAGE_SAMPLED_BIT;
        ii.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
        ii.initialLayout = probes[i].lay;
        VkImage img;
        VkResult r = vkCreateImage(device, &ii, NULL, &img);
        printf("  mips=%u %-26s %-8s -> %s", probes[i].mips,
               probes[i].til == VK_IMAGE_TILING_LINEAR ? "LINEAR" : "OPTIMAL",
               probes[i].lay == VK_IMAGE_LAYOUT_GENERAL
                   ? "GENERAL"
                   : (probes[i].lay == VK_IMAGE_LAYOUT_UNDEFINED ? "UNDEFINED" : "SRO"),
               r == VK_SUCCESS ? "ok" : "refused");
        if (r == VK_SUCCESS) {
            VkMemoryRequirements req = {0};
            vkGetImageMemoryRequirements(device, img, &req);
            VkSubresourceLayout l0 = {0}, ln = {0};
            vkGetImageSubresourceLayout(device, img,
                                        &(VkImageSubresource){VK_IMAGE_ASPECT_COLOR_BIT, 0, 0}, &l0);
            vkGetImageSubresourceLayout(
                device, img, &(VkImageSubresource){VK_IMAGE_ASPECT_COLOR_BIT, probes[i].mips - 1, 0}, &ln);
            printf("  size=%llu pitch0=%llu pitchLast=%llu\n", (unsigned long long)req.size,
                   (unsigned long long)l0.rowPitch, (unsigned long long)ln.rowPitch);
            vkDestroyImage(device, img, NULL);
        } else {
            printf("  (VkResult %d = %s)\n", (int)r,
                   r == VK_ERROR_FORMAT_NOT_SUPPORTED ? "FORMAT_NOT_SUPPORTED" : "other");
        }
    }
    vkDestroyDevice(device, NULL);
    vkDestroyInstance(instance, NULL);
    return 0;
}
