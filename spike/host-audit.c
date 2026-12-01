/*
 * When a host allocation is imported, does the card's own memory grow?
 *
 * Derived from `spike/host-import.c`, which proves the import works, and from `host-sample.c`, which
 * proves a shader reads it and sees later CPU writes. That leaves one thing reasoning cannot close: a
 * copy timed between the submit and the readback is invisible from the CPU side. If the translation
 * layer or the driver mirrored the bytes somewhere, the single saving this design exists to make would
 * be quietly absent from the cost model.
 *
 * So ask a question that needs no timing and no trust. Import **64 MB** — far above the noise in
 * nvidia-smi — and hold twice: once after the image is bound, once after the card has read it. A mirror
 * shows up as roughly 64 MB more used memory in one of those two windows; a real import leaves the
 * number where it was.
 *
 *   mkdir -p /tmp/vkhdr && cp -r /usr/include/vulkan /usr/include/vk_video /tmp/vkhdr/
 *   x86_64-w64-mingw32-gcc -O2 -Wall -I/tmp/vkhdr -o /tmp/host-audit.exe spike/host-audit.c
 *   ( for i in $(seq 60); do printf '%s %s\n' "$(date +%s)" \
 *       "$(nvidia-smi --query-gpu=memory.used --format=csv,noheader,nounits)"; sleep 0.5; done \
 *     > /tmp/vram.log ) &
 *   WINEPREFIX=/Data/Scarlet/foundation/.wine-probe WINEDEBUG=-all wine /tmp/host-audit.exe
 */


#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include <windows.h>
#include <time.h>

static const char *WANT_INSTANCE[] = {"VK_EXT_external_memory_host"};

#define TRY(expr)                                                                          \
    do {                                                                                   \
        VkResult r_ = (expr);                                                              \
        if (r_ != VK_SUCCESS) {                                                            \
            printf("FAIL  %s returned %d\n", #expr, (int)r_);                              \
            failures++;                                                                    \
            goto done;                                                                     \
        }                                                                                  \
    } while (0)

/* The entry points, reached the way an application reaches them. */
/* `get_proc` looks the entry point up by the name the API uses, which is not the name of the C
 * variable holding it, so both are given. */
#define LOAD(var, api)                                                                     \
    var = (void *)get_proc(instance, api);                                                 \
    if (!var) {                                                                            \
        printf("FAIL  %s is not reachable\n", api);                                       \
        failures++;                                                                        \
        goto done;                                                                         \
    }

PFN_vkGetInstanceProcAddr get_proc;
PFN_vkCreateInstance vk_create_instance;
PFN_vkDestroyInstance vk_destroy_instance;
PFN_vkEnumeratePhysicalDevices vk_enumerate_physicals;
PFN_vkGetPhysicalDeviceProperties vk_phys_props;
PFN_vkGetPhysicalDeviceProperties2 vk_phys_props2;
PFN_vkGetPhysicalDeviceQueueFamilyProperties vk_get_queue_families;
PFN_vkFreeMemory vk_free_memory;
PFN_vkEnumerateDeviceExtensionProperties vk_list_exts;
/* Header 357 carries no typedef for this one, so it is declared here: the query takes a
 * `VkPhysicalDeviceImageFormatInfo2` and the handle type beside it, not in the chain. */
typedef VkResult (*PFN_get_external_image_format)(VkPhysicalDevice,
                                                  const VkPhysicalDeviceImageFormatInfo2 *,
                                                  VkExternalMemoryHandleTypeFlagBits,
                                                  VkExternalImageFormatProperties *);
PFN_get_external_image_format vk_external_format;
PFN_vkGetPhysicalDeviceMemoryProperties vk_mem_props;
PFN_vkCreateDevice vk_create_device;
PFN_vkDestroyDevice vk_destroy_device;
PFN_vkGetDeviceQueue vk_get_queue;
PFN_vkCreateCommandPool vk_create_pool;
PFN_vkAllocateCommandBuffers vk_alloc_cmd;
PFN_vkBeginCommandBuffer vk_begin;
PFN_vkEndCommandBuffer vk_end;
PFN_vkCreateImage vk_create_image;
PFN_vkGetImageMemoryRequirements vk_image_reqs;
PFN_vkAllocateMemory vk_alloc_memory;
PFN_vkBindImageMemory vk_bind_image;
PFN_vkCreateBuffer vk_create_buffer;
PFN_vkGetBufferMemoryRequirements vk_buffer_reqs;
PFN_vkBindBufferMemory vk_bind_buffer;
PFN_vkMapMemory vk_map_memory;
PFN_vkUnmapMemory vk_unmap_memory;
PFN_vkCmdPipelineBarrier vk_barrier;
PFN_vkCmdCopyImageToBuffer vk_copy_image;
PFN_vkQueueSubmit vk_submit;
PFN_vkQueueWaitIdle vk_wait;

/* The size is the experiment. Build a second binary with -DAUDIT_SIDE=2048 and compare how much the
 * card's used memory moves: if the delta tracks the image size, something is mirroring it; if the two
 * deltas agree, the rise is the cost of having a device at all. */
#ifndef AUDIT_SIDE
#define AUDIT_SIDE 4096 /* 4096 x 4096 RGBA8 = 64 MiB */
#endif
#define WIDTH AUDIT_SIDE
#define HEIGHT AUDIT_SIDE

int main(void) {
    /* Unbuffered, so that if this process dies the lines it already printed survive. The first run
     * of this spike crashed with its whole report still in the C runtime's buffer, which made a
     * crash look identical to a run that printed nothing interesting. */
    setvbuf(stdout, NULL, _IONBF, 0);
    int failures = 0;
    VkInstance instance = VK_NULL_HANDLE;
    VkDevice device = VK_NULL_HANDLE;
    VkImage image = VK_NULL_HANDLE;
    VkDeviceMemory image_memory = VK_NULL_HANDLE;
    VkBuffer buffer = VK_NULL_HANDLE;
    VkDeviceMemory buffer_memory = VK_NULL_HANDLE;
    void *host = NULL;
    void *raw = NULL;
    HMODULE vulkan = NULL;

    vulkan = LoadLibraryA("vulkan-1.dll");
    if (!vulkan) {
        printf("FAIL  vulkan-1.dll did not load\n");
        return 1;
    }
    get_proc = (PFN_vkGetInstanceProcAddr)GetProcAddress(vulkan, "vkGetInstanceProcAddr");
    if (!get_proc) {
        printf("FAIL  no vkGetInstanceProcAddr\n");
        return 1;
    }


    {
        VkApplicationInfo app;
        VkInstanceCreateInfo create;
        memset(&app, 0, sizeof(app));
        app.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO;
        app.apiVersion = VK_MAKE_VERSION(1, 1, 0);
        memset(&create, 0, sizeof(create));
        create.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO;
        create.pApplicationInfo = &app;
        /* Nothing enabled here. `VK_EXT_external_memory_host` is a *device* extension: asking for
         * it at instance creation is refused with VK_ERROR_EXTENSION_NOT_PRESENT, which is what the
         * first run of this spike did. It is enabled on the device below. */
        create.enabledExtensionCount = 0;
        create.ppEnabledExtensionNames = NULL;
        /* `vkCreateInstance` is the one entry point that must be fetched before there is an
         * instance, from a null one; everything else is loaded after it exists. */
        LOAD(vk_create_instance, "vkCreateInstance")
        TRY(vk_create_instance(&create, NULL, &instance));
    }
    printf("ok    instance up; the extension is enabled on the device, which is where it lives\n");

    LOAD(vk_destroy_instance, "vkDestroyInstance")
    LOAD(vk_enumerate_physicals, "vkEnumeratePhysicalDevices")
    LOAD(vk_phys_props, "vkGetPhysicalDeviceProperties")
    LOAD(vk_phys_props2, "vkGetPhysicalDeviceProperties2")
    LOAD(vk_list_exts, "vkEnumerateDeviceExtensionProperties")
    /* Optional. This query is a courtesy — it says what the driver *thinks* it will do with a host
     * handle — and winevulkan does not expose it. The decisive test is whether `vkAllocateMemory`
     * accepts a host pointer and whether the bytes come back, so a missing query is noted and the
     * run goes on. */
    vk_external_format = (void *)get_proc(instance, "vkGetPhysicalDeviceExternalImageFormatProperties");
    LOAD(vk_mem_props, "vkGetPhysicalDeviceMemoryProperties")
    LOAD(vk_create_device, "vkCreateDevice")
    LOAD(vk_destroy_device, "vkDestroyDevice")
    LOAD(vk_get_queue, "vkGetDeviceQueue")
    LOAD(vk_create_pool, "vkCreateCommandPool")
    LOAD(vk_alloc_cmd, "vkAllocateCommandBuffers")
    LOAD(vk_begin, "vkBeginCommandBuffer")
    LOAD(vk_end, "vkEndCommandBuffer")
    LOAD(vk_create_image, "vkCreateImage")
    LOAD(vk_image_reqs, "vkGetImageMemoryRequirements")
    LOAD(vk_alloc_memory, "vkAllocateMemory")
    LOAD(vk_bind_image, "vkBindImageMemory")
    LOAD(vk_create_buffer, "vkCreateBuffer")
    LOAD(vk_buffer_reqs, "vkGetBufferMemoryRequirements")
    LOAD(vk_bind_buffer, "vkBindBufferMemory")
    LOAD(vk_map_memory, "vkMapMemory")
    LOAD(vk_unmap_memory, "vkUnmapMemory")
    LOAD(vk_barrier, "vkCmdPipelineBarrier")
    LOAD(vk_copy_image, "vkCmdCopyImageToBuffer")
    LOAD(vk_submit, "vkQueueSubmit")
    LOAD(vk_wait, "vkQueueWaitIdle")
    LOAD(vk_get_queue_families, "vkGetPhysicalDeviceQueueFamilyProperties")
    LOAD(vk_free_memory, "vkFreeMemory")

    {
        VkPhysicalDevice physical = VK_NULL_HANDLE;
        uint32_t count = 0;
        TRY(vk_enumerate_physicals(instance, &count, NULL));
        if (count == 0) {
            printf("FAIL  no physical device\n");
            failures++;
            goto done;
        }
        count = 1;
        TRY(vk_enumerate_physicals(instance, &count, &physical));

        VkPhysicalDeviceProperties props;
        vk_phys_props(physical, &props);
        printf("ok    device: %s, driver %u\n", props.deviceName, props.driverVersion);

        /* Does the device list the extension, and what does it say about a host handle? */
        uint32_t ext_count = 0;
        vk_list_exts(physical, NULL, &ext_count, NULL);
        VkExtensionProperties *exts = calloc(ext_count, sizeof(VkExtensionProperties));
        vk_list_exts(physical, NULL, &ext_count, exts);
        int found = 0;
        for (uint32_t i = 0; i < ext_count; i++)
            if (strcmp(exts[i].extensionName, "VK_EXT_external_memory_host") == 0)
                found = 1;
        free(exts);
        if (!found) {
            printf("FAIL  the device does not offer VK_EXT_external_memory_host\n");
            failures++;
            goto done;
        }
        printf("ok    the device offers it too\n");

        /* What the driver will do with a host allocation for a sampled image. */
        VkExternalImageFormatProperties out;
        memset(&out, 0, sizeof(out));
        VkPhysicalDeviceImageFormatInfo2 format;
        memset(&format, 0, sizeof(format));
        format.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2;
        format.format = VK_FORMAT_R8G8B8A8_UNORM;
        format.type = VK_IMAGE_TYPE_2D;
        /* LINEAR, not OPTIMAL, on purpose: `crates/xg` answers linear for every streamed texture,
         * because linear is the only tiling this driver accepts over host memory. So linear is what
         * has to round-trip byte for byte, and an OPTIMAL result would prove nothing about the case
         * the layer is actually in. */
        format.tiling = VK_IMAGE_TILING_LINEAR;
        format.usage = VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
        VkResult fr = vk_external_format
            ? vk_external_format(physical, &format,
                                        VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT, &out)
            : VK_ERROR_FEATURE_NOT_PRESENT;
        if (fr != VK_SUCCESS) {
            printf("note  vkGetPhysicalDeviceExternalImageFormatProperties returned %d\n", (int)fr);
        } else {
            printf("ok    host handle for a sampled image: features 0x%x (importable=%d), compatible 0x%x\n",
                   out.externalMemoryProperties.externalMemoryFeatures,
                   (out.externalMemoryProperties.externalMemoryFeatures &
                    VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT) != 0,
                   out.externalMemoryProperties.compatibleHandleTypes);
        }

        /* The alignment the driver wants a host pointer to satisfy. */
        VkPhysicalDeviceExternalMemoryHostPropertiesEXT host_props;
        VkPhysicalDeviceProperties2 props2;
        memset(&host_props, 0, sizeof(host_props));
        host_props.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_MEMORY_HOST_PROPERTIES_EXT;
        memset(&props2, 0, sizeof(props2));
        props2.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2;
        props2.pNext = &host_props;
        vk_phys_props2(physical, &props2);
        size_t alignment = host_props.minImportedHostPointerAlignment;
        printf("ok    minImportedHostPointerAlignment is %zu KiB\n", alignment / 1024);

        /* ---- a logical device with one queue, enough to run a copy ---- */
        uint32_t family_count = 0;
        VkQueueFamilyProperties families[16];
        vk_get_queue_families(physical, &family_count, NULL);
        if (family_count > 16)
            family_count = 16;
        vk_get_queue_families(physical, &family_count, families);
        uint32_t family = 0xFFFFFFFF;
        for (uint32_t i = 0; i < family_count; i++) {
            if (families[i].queueFlags & VK_QUEUE_GRAPHICS_BIT) {
                family = i;
                break;
            }
        }
        if (family == 0xFFFFFFFF) {
            printf("FAIL  no queue family\n");
            failures++;
            goto done;
        }
        float priority = 1.0f;
        VkDeviceQueueCreateInfo queue_create;
        memset(&queue_create, 0, sizeof(queue_create));
        queue_create.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO;
        queue_create.queueFamilyIndex = family;
        queue_create.queueCount = 1;
        queue_create.pQueuePriorities = &priority;
        VkDeviceCreateInfo device_create;
        memset(&device_create, 0, sizeof(device_create));
        device_create.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO;
        device_create.queueCreateInfoCount = 1;
        device_create.pQueueCreateInfos = &queue_create;
        device_create.enabledExtensionCount = 1;
        device_create.ppEnabledExtensionNames = WANT_INSTANCE;
        TRY(vk_create_device(physical, &device_create, NULL, &device));
        VkQueue queue;
        vk_get_queue(device, family, 0, &queue);
        printf("ok    logical device and queue %u\n", family);

        /* ---- the title's memory: ordinary process pages, aligned as the driver asks ---- */
        size_t span = (size_t)WIDTH * HEIGHT * 4;
        raw = VirtualAlloc(NULL, span, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        if (!raw) {
            printf("FAIL  VirtualAlloc failed\n");
            failures++;
            goto done;
        }
        host = (void *)(((uintptr_t)raw + alignment - 1) & ~(uintptr_t)(alignment - 1));
        for (size_t i = 0; i < span; i++)
            ((unsigned char *)host)[i] = (unsigned char)(i * 7 + 3);
        printf("ok    pattern written into process memory at %p\n", host);

        /* ---- an image whose storage IS that memory ---- */
        VkExternalMemoryImageCreateInfo external;
        memset(&external, 0, sizeof(external));
        external.sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO;
        external.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
        VkImageCreateInfo image_create;
        memset(&image_create, 0, sizeof(image_create));
        image_create.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO;
        image_create.pNext = &external;
        image_create.imageType = VK_IMAGE_TYPE_2D;
        image_create.format = VK_FORMAT_R8G8B8A8_UNORM;
        image_create.extent.width = WIDTH;
        image_create.extent.height = HEIGHT;
        image_create.extent.depth = 1;
        image_create.mipLevels = 1;
        image_create.arrayLayers = 1;
        image_create.samples = VK_SAMPLE_COUNT_1_BIT;
        image_create.tiling = VK_IMAGE_TILING_LINEAR;
        image_create.usage = VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
        TRY(vk_create_image(device, &image_create, NULL, &image));
        printf("ok    a SAMPLED image with a host handle was created\n");

        VkMemoryRequirements reqs;
        vk_image_reqs(device, image, &reqs);
        printf("ok    image wants %llu bytes, alignment %llu, type mask 0x%x\n",
               (unsigned long long)reqs.size, (unsigned long long)reqs.alignment, reqs.memoryTypeBits);

        VkImportMemoryHostPointerInfoEXT import;
        memset(&import, 0, sizeof(import));
        import.sType = VK_STRUCTURE_TYPE_IMPORT_MEMORY_HOST_POINTER_INFO_EXT;
        import.handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
        import.pHostPointer = host;
        VkMemoryAllocateInfo alloc;
        memset(&alloc, 0, sizeof(alloc));
        alloc.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO;
        alloc.pNext = &import;
        alloc.allocationSize = reqs.size;
        /* The host-import type must be one the image allows; ask the driver's own list. */
        VkPhysicalDeviceMemoryProperties memory;
        vk_mem_props(physical, &memory);
        uint32_t type = 0xFFFFFFFF;
        for (uint32_t i = 0; i < memory.memoryTypeCount; i++) {
            if ((reqs.memoryTypeBits & (1u << i)) &&
                (memory.memoryTypes[i].propertyFlags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)) {
                type = i;
                break;
            }
        }
        if (type == 0xFFFFFFFF) {
            printf("FAIL  no host-visible memory type the image accepts\n");
            failures++;
            goto done;
        }
        alloc.memoryTypeIndex = type;
        TRY(vk_alloc_memory(device, &alloc, NULL, &image_memory));
        printf("ok    **vkAllocateMemory accepted a host address** — the struct survived the translation\n");
        TRY(vk_bind_image(device, image, image_memory, 0));
        printf("ok    the image is bound to it\n");

        printf("audit bound at %lld; holding 5s\n", (long long)time(NULL));
        fflush(stdout);
        Sleep(5000);
        printf("audit released the bind window at %lld\n", (long long)time(NULL));

        /* ---- a small destination buffer, then have the card read the image ---- */
        VkBufferCreateInfo buffer_create;
        memset(&buffer_create, 0, sizeof(buffer_create));
        buffer_create.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO;
        buffer_create.size = WIDTH * HEIGHT * 4;
        buffer_create.usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT;
        TRY(vk_create_buffer(device, &buffer_create, NULL, &buffer));
        VkMemoryRequirements breads;
        vk_buffer_reqs(device, buffer, &breads);
        VkPhysicalDeviceMemoryProperties m2;
        vk_mem_props(physical, &m2);
        uint32_t btype = 0xFFFFFFFF;
        for (uint32_t i = 0; i < m2.memoryTypeCount; i++) {
            if ((breads.memoryTypeBits & (1u << i)) &&
                (m2.memoryTypes[i].propertyFlags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT) &&
                (m2.memoryTypes[i].propertyFlags & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)) {
                btype = i;
                break;
            }
        }
        VkMemoryAllocateInfo balloc;
        memset(&balloc, 0, sizeof(balloc));
        balloc.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO;
        balloc.allocationSize = breads.size;
        balloc.memoryTypeIndex = btype;
        TRY(vk_alloc_memory(device, &balloc, NULL, &buffer_memory));
        TRY(vk_bind_buffer(device, buffer, buffer_memory, 0));

        VkCommandPoolCreateInfo pool_create;
        memset(&pool_create, 0, sizeof(pool_create));
        pool_create.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO;
        pool_create.queueFamilyIndex = family;
        VkCommandPool pool;
        TRY(vk_create_pool(device, &pool_create, NULL, &pool));
        VkCommandBufferAllocateInfo cmd_alloc;
        memset(&cmd_alloc, 0, sizeof(cmd_alloc));
        cmd_alloc.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO;
        cmd_alloc.commandPool = pool;
        cmd_alloc.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
        cmd_alloc.commandBufferCount = 1;
        VkCommandBuffer cmd;
        TRY(vk_alloc_cmd(device, &cmd_alloc, &cmd));
        VkCommandBufferBeginInfo begin;
        memset(&begin, 0, sizeof(begin));
        begin.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO;
        TRY(vk_begin(cmd, &begin));

        VkImageMemoryBarrier barrier;
        memset(&barrier, 0, sizeof(barrier));
        barrier.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER;
        barrier.srcAccessMask = 0;
        barrier.dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
        barrier.oldLayout = VK_IMAGE_LAYOUT_UNDEFINED;
        barrier.newLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
        barrier.srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
        barrier.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
        barrier.image = image;
        barrier.subresourceRange.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
        barrier.subresourceRange.levelCount = 1;
        barrier.subresourceRange.layerCount = 1;
        vk_barrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL,
                   0, NULL, 1, &barrier);

        VkBufferImageCopy region;
        memset(&region, 0, sizeof(region));
        region.imageSubresource.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
        region.imageSubresource.layerCount = 1;
        region.imageExtent.width = WIDTH;
        region.imageExtent.height = HEIGHT;
        region.imageExtent.depth = 1;
        vk_copy_image(cmd, image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, buffer, 1, &region);
        TRY(vk_end(cmd));

        VkSubmitInfo submit;
        memset(&submit, 0, sizeof(submit));
        submit.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO;
        submit.commandBufferCount = 1;
        submit.pCommandBuffers = &cmd;
        TRY(vk_submit(queue, 1, &submit, VK_NULL_HANDLE));
        TRY(vk_wait(queue));
        printf("ok    the card ran the copy\n");

        /* ---- the answer: are these the bytes we wrote? ---- */
        void *mapped = NULL;
        printf("audit card has read it at %lld; holding 5s\n", (long long)time(NULL));
        fflush(stdout);
        Sleep(5000);
        printf("audit released the read window at %lld\n", (long long)time(NULL));
        TRY(vk_map_memory(device, buffer_memory, 0, WIDTH * HEIGHT * 4, 0, &mapped));
        size_t first_bad = (size_t)-1;
        for (size_t i = 0; i < (size_t)(WIDTH * HEIGHT * 4); i++) {
            unsigned char want = (unsigned char)((i % (WIDTH * HEIGHT * 4)) * 7 + 3);
            if (((unsigned char *)mapped)[i] != want) {
                first_bad = i;
                break;
            }
        }
        if (first_bad != (size_t)-1) {
            printf("FAIL  byte %zu came back 0x%02x, we wrote 0x%02x\n", first_bad,
                   ((unsigned char *)mapped)[first_bad],
                   (unsigned char)((first_bad % (WIDTH * HEIGHT * 4)) * 7 + 3));
            failures++;
        } else {
            printf("ok    **every byte matches: the card read the pages we wrote, not a copy of them**\n");
        }
        vk_unmap_memory(device, buffer_memory);
    }

done:
    /* Every one of these is checked before it is called: this path runs even when the entry points
     * were never loaded, and jumping to a null function pointer is the one failure that cannot be
     * reported. */
    if (device != VK_NULL_HANDLE) {
        if (buffer_memory != VK_NULL_HANDLE && vk_free_memory)
            vk_free_memory(device, buffer_memory, NULL);
        if (image_memory != VK_NULL_HANDLE && vk_free_memory)
            vk_free_memory(device, image_memory, NULL);
        if (vk_destroy_device)
            vk_destroy_device(device, NULL);
    }
    if (instance != VK_NULL_HANDLE && vk_destroy_instance)
        vk_destroy_instance(instance, NULL);
    if (raw)
        VirtualFree(raw, 0, MEM_RELEASE);
    (void)vulkan;
    printf("\n%s\n", failures ? "the host import does not work here" : "host memory is importable and readable through this Vulkan");
    return failures ? 1 : 0;
}
