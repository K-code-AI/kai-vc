/* host-sample.c — can a shader sample the title's own memory, correctly, and does a later CPU write
 * reach the GPU?
 *
 * `spike/host-import.c` proved the bytes are there: it imported a host allocation as an image, copied
 * it back with `vkCmdCopyImageToBuffer` and every byte matched. That is a copy engine reading memory.
 * The design this layer is built on needs more than that. Textures are *sampled*, from a fragment
 * shader, through a filter, at addresses the title chose — and the title writes to them with its CPU
 * at any moment, with no Vulkan call in between. So this asks the two questions that actually gate
 * the design:
 *
 *   1. Does a fragment shader sampling an image over host memory get the right texel — the right
 *      format, the right row pitch, the right addressing? A copy engine getting it right does not
 *      imply a texture unit does: they are different hardware paths with different layout rules.
 *   2. After the CPU rewrites the host memory, does a *later* submit see the new bytes without any
 *      flush, invalidate or copy? If it does not, "the copies are deleted, not shrunk" is false and
 *      the pool has to stage every write, which is the entire cost the design was meant to remove.
 *
 * The pattern is chosen so a wrong answer is unmistakable: R is the column, G is the row, B is a
 * constant. A row pitch that is not WIDTH*4 shows as a diagonal smear, a transposed image swaps R and
 * G, a half-texel offset shifts the gradient by one. Nothing here is measured for speed — this process
 * holds most of the card, so a timing from it would be void anyway. Only correctness.
 *
 * Build, and run from this directory (the shaders are compiled into a header first):
 *
 *   glslc -O host-sample.vert -o /tmp/vert.spv && glslc -O host-sample.frag -o /tmp/frag.spv
 *   { printf '#include <stdint.h>\n';
 *     xxd -i < /tmp/vert.spv | sed 's/^unsigned char /static const unsigned char /;s/^unsigned int /static const unsigned int /';
 *     xxd -i < /tmp/frag.spv | sed 's/^unsigned char /static const unsigned char /;s/^unsigned int /static const unsigned int /';
 *   } > spike/sample-shaders.h
 *   x86_64-w64-mingw32-gcc -O2 -Wall -I/tmp/vkhdr -o /tmp/host-sample.exe spike/host-sample.c
 *
 * /tmp/vkhdr holds copies of /usr/include/vulkan and /usr/include/vk_video; pointing -I at
 * /usr/include directly makes the Linux stdint.h win over MinGW's and uintptr_t comes in two widths.
 */

#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include <windows.h>

#include "sample-shaders.h"

#define WIDTH 64
#define HEIGHT 64
#define PIXELS (WIDTH * HEIGHT)

/* The pattern, as the four bytes of one texel. */
static void pattern(int which, int x, int y, unsigned char *rgba) {
    if (which == 0) {
        rgba[0] = (unsigned char)x;
        rgba[1] = (unsigned char)y;
        rgba[2] = 0x5A;
        rgba[3] = 0xFF;
    } else {
        rgba[0] = (unsigned char)(255 - x);
        rgba[1] = (unsigned char)(255 - y);
        rgba[2] = 0xA5;
        rgba[3] = 0xFF;
    }
}

#define TRY(expr)                                                                          \
    do {                                                                                   \
        VkResult r_ = (expr);                                                              \
        if (r_ != VK_SUCCESS) {                                                            \
            printf("FAIL  %s returned %d\n", #expr, (int)r_);                              \
            failures++;                                                                    \
            goto done;                                                                     \
        }                                                                                  \
    } while (0)

#define T(expr)                                                                            \
    do {                                                                                   \
        VkResult r_ = (expr);                                                              \
        if (r_ != VK_SUCCESS) {                                                            \
            printf("FAIL  %s returned %d\n", #expr, (int)r_);                              \
            failures++;                                                                    \
            return;                                                                        \
        }                                                                                  \
    } while (0)

#define LOAD(var, api)                                                                     \
    var = (void *)get_proc(instance, api);                                                 \
    if (!var) {                                                                            \
        printf("FAIL  %s is not reachable\n", api);                                        \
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
PFN_vkFreeMemory vk_free_memory;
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
PFN_vkCreateImageView vk_create_image_view;
PFN_vkCreateSampler vk_create_sampler;
PFN_vkCreateDescriptorSetLayout vk_create_dsl;
PFN_vkCreateDescriptorPool vk_create_pool_sets;
PFN_vkAllocateDescriptorSets vk_alloc_sets;
PFN_vkUpdateDescriptorSets vk_update_sets;
PFN_vkCreateShaderModule vk_create_shader;
PFN_vkCreateRenderPass vk_create_render_pass;
PFN_vkCreateFramebuffer vk_create_framebuffer;
PFN_vkCreatePipelineLayout vk_create_pipeline_layout;
PFN_vkCreateGraphicsPipelines vk_create_graphics;
PFN_vkCmdBeginRenderPass vk_begin_render;
PFN_vkCmdEndRenderPass vk_end_render;
PFN_vkCmdBindPipeline vk_bind_pipeline;
PFN_vkCmdBindDescriptorSets vk_bind_sets;
PFN_vkCmdPushConstants vk_push;
PFN_vkCmdDraw vk_draw;

static VkDevice device;
static VkQueue queue;
static VkCommandBuffer cmd;
static VkRenderPass render_pass;
static VkFramebuffer frame_buffer;
static VkPipeline pipeline;
static VkPipelineLayout pipeline_layout;
static VkDescriptorSet set;
static VkImage target;
static VkBuffer readback;
static void *readback_map;
static VkCommandPool cmd_pool;
static VkImageView target_view;
static VkImageView source_view;
static VkSampler sampler_nearest, sampler_linear, sampler_repeat;
static VkDescriptorSetLayout set_layout;
static VkDescriptorPool descriptor_pool;
static VkShaderModule vertex_module, fragment_module;
static int failures;

/* One frame: clear, sample the host-backed image, copy the result where the CPU can read it. */
static void render(int mode, float du, float dv) {
    VkCommandBufferBeginInfo begin;
    memset(&begin, 0, sizeof(begin));
    begin.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO;
    begin.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
    T(vk_begin(cmd, &begin));

    VkClearValue clear;
    clear.color.float32[0] = 0.0f;
    clear.color.float32[1] = 0.0f;
    clear.color.float32[2] = 0.0f;
    clear.color.float32[3] = 0.0f;
    VkRenderPassBeginInfo pass;
    memset(&pass, 0, sizeof(pass));
    pass.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO;
    pass.renderPass = render_pass;
    pass.framebuffer = frame_buffer;
    pass.renderArea.extent.width = WIDTH;
    pass.renderArea.extent.height = HEIGHT;
    pass.clearValueCount = 1;
    pass.pClearValues = &clear;
    vk_begin_render(cmd, &pass, VK_SUBPASS_CONTENTS_INLINE);

    vk_bind_pipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
    vk_bind_sets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline_layout, 0, 1, &set, 0, NULL);
    float push[4];
    push[0] = (float)mode; /* the shader reads it as an int, and only ever compares it to 0, 1 or 2 */
    push[1] = du;
    push[2] = dv;
    push[3] = (float)WIDTH; /* the image edge: one shader serves every size in the project */
    vk_push(cmd, pipeline_layout, VK_SHADER_STAGE_FRAGMENT_BIT, 0, sizeof(push), push);
    vk_draw(cmd, 3, 1, 0, 0);
    vk_end_render(cmd);

    VkBufferImageCopy region;
    memset(&region, 0, sizeof(region));
    region.bufferRowLength = WIDTH;
    region.bufferImageHeight = HEIGHT;
    region.imageSubresource.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
    region.imageSubresource.layerCount = 1;
    region.imageExtent.width = WIDTH;
    region.imageExtent.height = HEIGHT;
    vk_copy_image(cmd, target, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, readback, 1, &region);
    T(vk_end(cmd));

    T(vk_submit(queue, 1, &(VkSubmitInfo){
                                      .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
                                      .commandBufferCount = 1,
                                      .pCommandBuffers = &cmd,
                                  },
               VK_NULL_HANDLE));
    T(vk_wait(queue));
}

/* Compare what came back against the pattern, and say what the difference looks like. */
static int matches(const unsigned char *got, int which) {
    int bad = 0;
    int first_x = -1, first_y = -1;
    unsigned char want[4];
    for (int y = 0; y < HEIGHT; y++) {
        for (int x = 0; x < WIDTH; x++) {
            pattern(which, x, y, want);
            const unsigned char *p = got + ((size_t)y * WIDTH + x) * 4;
            if (memcmp(p, want, 4) != 0) {
                if (first_x < 0) {
                    first_x = x;
                    first_y = y;
                    printf("      at (%d,%d) wanted %02x %02x %02x %02x, got %02x %02x %02x %02x\n", x, y,
                           want[0], want[1], want[2], want[3], p[0], p[1], p[2], p[3]);
                }
                bad++;
            }
        }
    }
    if (bad)
        printf("      %d of %d texels differ, first at (%d,%d)\n", bad, PIXELS, first_x, first_y);
    return bad == 0;
}

int main(int argc, char **argv) {
    /* Which protection to strip from the imported host pages before the last frame is drawn. An
     * argument, not a loop: one variable per run, and each answer means something different. */
    const char *strip = argc > 1 ? argv[1] : NULL;
    /* Unbuffered, so a crash cannot swallow the report that came before it. */
    setvbuf(stdout, NULL, _IONBF, 0);
    VkInstance instance = VK_NULL_HANDLE;
    VkImage image = VK_NULL_HANDLE;
    VkDeviceMemory image_memory = VK_NULL_HANDLE;
    VkDeviceMemory target_memory = VK_NULL_HANDLE;
    VkDeviceMemory readback_memory = VK_NULL_HANDLE;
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
        LOAD(vk_create_instance, "vkCreateInstance")
        TRY(vk_create_instance(&create, NULL, &instance));
    }

    LOAD(vk_destroy_instance, "vkDestroyInstance")
    LOAD(vk_enumerate_physicals, "vkEnumeratePhysicalDevices")
    LOAD(vk_phys_props, "vkGetPhysicalDeviceProperties")
    LOAD(vk_phys_props2, "vkGetPhysicalDeviceProperties2")
    LOAD(vk_get_queue_families, "vkGetPhysicalDeviceQueueFamilyProperties")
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
    LOAD(vk_free_memory, "vkFreeMemory")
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
    LOAD(vk_create_image_view, "vkCreateImageView")
    LOAD(vk_create_sampler, "vkCreateSampler")
    LOAD(vk_create_dsl, "vkCreateDescriptorSetLayout")
    LOAD(vk_create_pool_sets, "vkCreateDescriptorPool")
    LOAD(vk_alloc_sets, "vkAllocateDescriptorSets")
    LOAD(vk_update_sets, "vkUpdateDescriptorSets")
    LOAD(vk_create_shader, "vkCreateShaderModule")
    LOAD(vk_create_render_pass, "vkCreateRenderPass")
    LOAD(vk_create_framebuffer, "vkCreateFramebuffer")
    LOAD(vk_create_pipeline_layout, "vkCreatePipelineLayout")
    LOAD(vk_create_graphics, "vkCreateGraphicsPipelines")
    LOAD(vk_begin_render, "vkCmdBeginRenderPass")
    LOAD(vk_end_render, "vkCmdEndRenderPass")
    LOAD(vk_bind_pipeline, "vkCmdBindPipeline")
    LOAD(vk_bind_sets, "vkCmdBindDescriptorSets")
    LOAD(vk_push, "vkCmdPushConstants")
    LOAD(vk_draw, "vkCmdDraw")

    VkPhysicalDevice physical = VK_NULL_HANDLE;
    {
        uint32_t count = 0;
        TRY(vk_enumerate_physicals(instance, &count, NULL));
        count = 1;
        TRY(vk_enumerate_physicals(instance, &count, &physical));
        VkPhysicalDeviceProperties props;
        vk_phys_props(physical, &props);
        printf("ok    device: %s, driver %u\n", props.deviceName, props.driverVersion);
    }

    VkPhysicalDeviceMemoryProperties mem;
    vk_mem_props(physical, &mem);

    size_t alignment = 4096;
    {
        VkPhysicalDeviceExternalMemoryHostPropertiesEXT host_props;
        VkPhysicalDeviceProperties2 props2;
        memset(&host_props, 0, sizeof(host_props));
        host_props.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_MEMORY_HOST_PROPERTIES_EXT;
        memset(&props2, 0, sizeof(props2));
        props2.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2;
        props2.pNext = &host_props;
        vk_phys_props2(physical, &props2);
        if (host_props.minImportedHostPointerAlignment)
            alignment = host_props.minImportedHostPointerAlignment;
    }

    /* ---- host memory, written by the CPU, which the GPU is about to be asked to read ---- */
    {
        size_t bytes = 2u << 20;
        raw = VirtualAlloc(NULL, bytes + alignment, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        if (!raw) {
            printf("FAIL  VirtualAlloc failed\n");
            failures++;
            goto done;
        }
        host = (void *)(((uintptr_t)raw + alignment - 1) & ~(uintptr_t)(alignment - 1));
        for (int y = 0; y < HEIGHT; y++)
            for (int x = 0; x < WIDTH; x++)
                pattern(0, x, y, (unsigned char *)host + ((size_t)y * WIDTH + x) * 4);
        printf("ok    %d x %d RGBA8 written by the CPU at %p, %zu-byte aligned\n", WIDTH, HEIGHT, host,
               alignment);
    }

    /* ---- the device, with the host-import extension ---- */
    {
        uint32_t family_count = 0;
        VkQueueFamilyProperties families[16];
        vk_get_queue_families(physical, &family_count, NULL);
        if (family_count > 16)
            family_count = 16;
        vk_get_queue_families(physical, &family_count, families);
        uint32_t family = 0xFFFFFFFF;
        for (uint32_t i = 0; i < family_count; i++)
            if (families[i].queueFlags & VK_QUEUE_GRAPHICS_BIT) {
                family = i;
                break;
            }
        if (family == 0xFFFFFFFF) {
            printf("FAIL  no graphics queue\n");
            failures++;
            goto done;
        }
        float priority = 1.0f;
        VkDeviceQueueCreateInfo qc;
        memset(&qc, 0, sizeof(qc));
        qc.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO;
        qc.queueFamilyIndex = family;
        qc.queueCount = 1;
        qc.pQueuePriorities = &priority;
        static const char *want[] = {"VK_EXT_external_memory_host"};
        VkDeviceCreateInfo dc;
        memset(&dc, 0, sizeof(dc));
        dc.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO;
        dc.queueCreateInfoCount = 1;
        dc.pQueueCreateInfos = &qc;
        dc.enabledExtensionCount = 1;
        dc.ppEnabledExtensionNames = want;
        TRY(vk_create_device(physical, &dc, NULL, &device));
        vk_get_queue(device, family, 0, &queue);
        printf("ok    device up on queue family %u with the host-import extension\n", family);

        VkCommandPoolCreateInfo pc;
        memset(&pc, 0, sizeof(pc));
        pc.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO;
        pc.queueFamilyIndex = family;
        TRY(vk_create_pool(device, &pc, NULL, &cmd_pool));
        VkCommandBufferAllocateInfo ca;
        memset(&ca, 0, sizeof(ca));
        ca.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO;
        ca.commandPool = cmd_pool;
        ca.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
        ca.commandBufferCount = 1;
        TRY(vk_alloc_cmd(device, &ca, &cmd));
    }

    /* ---- the image over the host allocation, which is the whole point ---- */
    {
        VkExternalMemoryImageCreateInfo ext;
        memset(&ext, 0, sizeof(ext));
        ext.sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO;
        ext.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
        VkImageCreateInfo ic;
        memset(&ic, 0, sizeof(ic));
        ic.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO;
        ic.pNext = &ext;
        ic.imageType = VK_IMAGE_TYPE_2D;
        ic.format = VK_FORMAT_R8G8B8A8_UNORM;
        ic.extent.width = WIDTH;
        ic.extent.height = HEIGHT;
        ic.extent.depth = 1;
        ic.mipLevels = 1;
        ic.arrayLayers = 1;
        ic.samples = VK_SAMPLE_COUNT_1_BIT;
        ic.tiling = VK_IMAGE_TILING_LINEAR;
        ic.usage = VK_IMAGE_USAGE_SAMPLED_BIT;
        /* GENERAL, not UNDEFINED, and deliberately: a transition out of UNDEFINED lets the
         * implementation *rearrange* the texels, which is legal and is exactly the thing this test
         * must not do — the memory is the title's, already holding what the title wrote. A linear
         * image may be sampled from GENERAL, so there is nothing to gain and a false negative to
         * lose by asking for a better layout here. */
        ic.initialLayout = VK_IMAGE_LAYOUT_GENERAL;
        TRY(vk_create_image(device, &ic, NULL, &image));

        VkMemoryRequirements reqs;
        vk_image_reqs(device, image, &reqs);
        VkImportMemoryHostPointerInfoEXT imp;
        memset(&imp, 0, sizeof(imp));
        imp.sType = VK_STRUCTURE_TYPE_IMPORT_MEMORY_HOST_POINTER_INFO_EXT;
        imp.handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
        imp.pHostPointer = host;
        VkMemoryAllocateInfo ai;
        memset(&ai, 0, sizeof(ai));
        ai.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO;
        ai.pNext = &imp;
        ai.allocationSize = reqs.size;
        int chosen = -1;
        for (uint32_t i = 0; i < mem.memoryTypeCount; i++)
            if ((reqs.memoryTypeBits & (1u << i)) &&
                (mem.memoryTypes[i].propertyFlags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)) {
                chosen = (int)i;
                break;
            }
        if (chosen < 0) {
            printf("FAIL  no host-visible memory type the sampled image will take\n");
            failures++;
            goto done;
        }
        ai.memoryTypeIndex = (uint32_t)chosen;
        TRY(vk_alloc_memory(device, &ai, NULL, &image_memory));
        TRY(vk_bind_image(device, image, image_memory, 0));
        printf("ok    SAMPLED linear image bound over the host allocation, memory type %d, %llu bytes\n",
               chosen, (unsigned long long)reqs.size);
    }

    /* ---- the colour target and the readback buffer, both ordinary device memory ---- */
    {
        VkImageCreateInfo ic;
        memset(&ic, 0, sizeof(ic));
        ic.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO;
        ic.imageType = VK_IMAGE_TYPE_2D;
        ic.format = VK_FORMAT_R8G8B8A8_UNORM;
        ic.extent.width = WIDTH;
        ic.extent.height = HEIGHT;
        ic.extent.depth = 1;
        ic.mipLevels = 1;
        ic.arrayLayers = 1;
        ic.samples = VK_SAMPLE_COUNT_1_BIT;
        ic.tiling = VK_IMAGE_TILING_OPTIMAL;
        ic.usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
        TRY(vk_create_image(device, &ic, NULL, &target));
        VkMemoryRequirements reqs;
        vk_image_reqs(device, target, &reqs);
        VkMemoryAllocateInfo ai;
        memset(&ai, 0, sizeof(ai));
        ai.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO;
        ai.allocationSize = reqs.size;
        int chosen = -1;
        for (uint32_t i = 0; i < mem.memoryTypeCount; i++)
            if ((reqs.memoryTypeBits & (1u << i)) &&
                (mem.memoryTypes[i].propertyFlags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)) {
                chosen = (int)i;
                break;
            }
        if (chosen < 0) {
            printf("FAIL  no device-local type for the target\n");
            failures++;
            goto done;
        }
        ai.memoryTypeIndex = (uint32_t)chosen;
        TRY(vk_alloc_memory(device, &ai, NULL, &target_memory));
        TRY(vk_bind_image(device, target, target_memory, 0));

        VkImageViewCreateInfo iv;
        memset(&iv, 0, sizeof(iv));
        iv.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO;
        iv.image = target;
        iv.viewType = VK_IMAGE_VIEW_TYPE_2D;
        iv.format = VK_FORMAT_R8G8B8A8_UNORM;
        iv.subresourceRange.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
        iv.subresourceRange.levelCount = 1;
        iv.subresourceRange.layerCount = 1;
        TRY(vk_create_image_view(device, &iv, NULL, &target_view));

        VkBufferCreateInfo bc;
        memset(&bc, 0, sizeof(bc));
        bc.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO;
        bc.size = PIXELS * 4;
        bc.usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT;
        TRY(vk_create_buffer(device, &bc, NULL, &readback));
        VkMemoryRequirements bread;
        vk_buffer_reqs(device, readback, &bread);
        VkMemoryAllocateInfo bai;
        memset(&bai, 0, sizeof(bai));
        bai.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO;
        bai.allocationSize = bread.size;
        int bchosen = -1;
        for (uint32_t i = 0; i < mem.memoryTypeCount; i++)
            if ((bread.memoryTypeBits & (1u << i)) &&
                (mem.memoryTypes[i].propertyFlags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)) {
                bchosen = (int)i;
                break;
            }
        bai.memoryTypeIndex = (uint32_t)bchosen;
        TRY(vk_alloc_memory(device, &bai, NULL, &readback_memory));
        TRY(vk_bind_buffer(device, readback, readback_memory, 0));
        TRY(vk_map_memory(device, readback_memory, 0, bread.size, 0, &readback_map));
        printf("ok    %dx%d target and readback in place\n", WIDTH, HEIGHT);
    }

    /* ---- the sampled image's view, and the three samplers over it ---- */
    {
        VkImageViewCreateInfo iv;
        memset(&iv, 0, sizeof(iv));
        iv.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO;
        iv.image = image;
        iv.viewType = VK_IMAGE_VIEW_TYPE_2D;
        iv.format = VK_FORMAT_R8G8B8A8_UNORM;
        iv.subresourceRange.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
        iv.subresourceRange.levelCount = 1;
        iv.subresourceRange.layerCount = 1;
        TRY(vk_create_image_view(device, &iv, NULL, &source_view));

        VkSamplerCreateInfo sc;
        memset(&sc, 0, sizeof(sc));
        sc.sType = VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO;
        sc.addressModeU = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
        sc.addressModeV = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
        sc.minFilter = VK_FILTER_NEAREST;
        sc.magFilter = VK_FILTER_NEAREST;
        TRY(vk_create_sampler(device, &sc, NULL, &sampler_nearest));
        sc.minFilter = VK_FILTER_LINEAR;
        sc.magFilter = VK_FILTER_LINEAR;
        TRY(vk_create_sampler(device, &sc, NULL, &sampler_linear));
        sc.minFilter = VK_FILTER_NEAREST;
        sc.magFilter = VK_FILTER_NEAREST;
        sc.addressModeU = VK_SAMPLER_ADDRESS_MODE_REPEAT;
        TRY(vk_create_sampler(device, &sc, NULL, &sampler_repeat));

        VkDescriptorSetLayoutBinding bindings[3];
        memset(bindings, 0, sizeof(bindings));
        for (int i = 0; i < 3; i++) {
            bindings[i].binding = (uint32_t)i;
            bindings[i].descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
            bindings[i].descriptorCount = 1;
            bindings[i].stageFlags = VK_SHADER_STAGE_FRAGMENT_BIT;
        }
        VkDescriptorSetLayoutCreateInfo dl;
        memset(&dl, 0, sizeof(dl));
        dl.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO;
        dl.bindingCount = 3;
        dl.pBindings = bindings;
        TRY(vk_create_dsl(device, &dl, NULL, &set_layout));

        VkDescriptorPoolSize sizes[2];
        sizes[0].type = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
        sizes[0].descriptorCount = 3;
        sizes[1].type = VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE;
        sizes[1].descriptorCount = 1;
        VkDescriptorPoolCreateInfo pl;
        memset(&pl, 0, sizeof(pl));
        pl.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO;
        pl.maxSets = 1;
        pl.poolSizeCount = 2;
        pl.pPoolSizes = sizes;
        TRY(vk_create_pool_sets(device, &pl, NULL, &descriptor_pool));

        VkDescriptorSetAllocateInfo sa;
        memset(&sa, 0, sizeof(sa));
        sa.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO;
        sa.descriptorPool = descriptor_pool;
        sa.descriptorSetCount = 1;
        sa.pSetLayouts = &set_layout;
        TRY(vk_alloc_sets(device, &sa, &set));

        VkSampler samplers[3] = {sampler_nearest, sampler_linear, sampler_repeat};
        VkDescriptorImageInfo infos[3];
        VkWriteDescriptorSet writes[3];
        memset(infos, 0, sizeof(infos));
        memset(writes, 0, sizeof(writes));
        for (int i = 0; i < 3; i++) {
            infos[i].sampler = samplers[i];
            infos[i].imageView = source_view;
            infos[i].imageLayout = VK_IMAGE_LAYOUT_GENERAL;
            writes[i].sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET;
            writes[i].dstSet = set;
            writes[i].dstBinding = (uint32_t)i;
            writes[i].descriptorCount = 1;
            writes[i].descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
            writes[i].pImageInfo = &infos[i];
        }
        vk_update_sets(device, 3, writes, 0, NULL);
        printf("ok    three samplers bound over the host-backed view\n");
    }

    /* ---- render pass, shaders, pipeline ---- */
    {
        VkAttachmentDescription colour;
        memset(&colour, 0, sizeof(colour));
        colour.format = VK_FORMAT_R8G8B8A8_UNORM;
        colour.samples = VK_SAMPLE_COUNT_1_BIT;
        colour.loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR;
        colour.storeOp = VK_ATTACHMENT_STORE_OP_STORE;
        colour.stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE;
        colour.stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE;
        colour.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
        colour.finalLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
        VkAttachmentReference ref = {0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
        VkSubpassDescription sub;
        memset(&sub, 0, sizeof(sub));
        sub.pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS;
        sub.colorAttachmentCount = 1;
        sub.pColorAttachments = &ref;
        VkRenderPassCreateInfo rp;
        memset(&rp, 0, sizeof(rp));
        rp.sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO;
        rp.attachmentCount = 1;
        rp.pAttachments = &colour;
        rp.subpassCount = 1;
        rp.pSubpasses = &sub;
        TRY(vk_create_render_pass(device, &rp, NULL, &render_pass));

        VkFramebufferCreateInfo fb;
        memset(&fb, 0, sizeof(fb));
        fb.sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO;
        fb.renderPass = render_pass;
        fb.attachmentCount = 1;
        fb.pAttachments = &target_view;
        fb.width = WIDTH;
        fb.height = HEIGHT;
        fb.layers = 1;
        TRY(vk_create_framebuffer(device, &fb, NULL, &frame_buffer));

        VkShaderModuleCreateInfo vert;
        memset(&vert, 0, sizeof(vert));
        vert.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO;
        vert.codeSize = vert_spv_len;
        vert.pCode = (const uint32_t *)vert_spv;
        TRY(vk_create_shader(device, &vert, NULL, &vertex_module));
        VkShaderModuleCreateInfo frag;
        memset(&frag, 0, sizeof(frag));
        frag.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO;
        frag.codeSize = frag_spv_len;
        frag.pCode = (const uint32_t *)frag_spv;
        TRY(vk_create_shader(device, &frag, NULL, &fragment_module));

        VkPushConstantRange pc;
        pc.stageFlags = VK_SHADER_STAGE_FRAGMENT_BIT;
        pc.offset = 0;
        pc.size = 16;
        VkPipelineLayoutCreateInfo pl;
        memset(&pl, 0, sizeof(pl));
        pl.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO;
        pl.setLayoutCount = 1;
        pl.pSetLayouts = &set_layout;
        pl.pushConstantRangeCount = 1;
        pl.pPushConstantRanges = &pc;
        TRY(vk_create_pipeline_layout(device, &pl, NULL, &pipeline_layout));

        VkPipelineShaderStageCreateInfo stages[2];
        memset(stages, 0, sizeof(stages));
        stages[0].sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;
        stages[0].stage = VK_SHADER_STAGE_VERTEX_BIT;
        stages[0].module = vertex_module;
        stages[0].pName = "main";
        stages[1].sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;
        stages[1].stage = VK_SHADER_STAGE_FRAGMENT_BIT;
        stages[1].module = fragment_module;
        stages[1].pName = "main";

        VkPipelineVertexInputStateCreateInfo vi;
        memset(&vi, 0, sizeof(vi));
        vi.sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO;
        VkPipelineInputAssemblyStateCreateInfo ia;
        memset(&ia, 0, sizeof(ia));
        ia.sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO;
        ia.topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST;
        VkViewport viewport = {0.0f, 0.0f, (float)WIDTH, (float)HEIGHT, 0.0f, 1.0f};
        VkRect2D scissor = {{0, 0}, {WIDTH, HEIGHT}};
        VkPipelineViewportStateCreateInfo vs;
        memset(&vs, 0, sizeof(vs));
        vs.sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO;
        vs.viewportCount = 1;
        vs.pViewports = &viewport;
        vs.scissorCount = 1;
        vs.pScissors = &scissor;
        VkPipelineRasterizationStateCreateInfo rs;
        memset(&rs, 0, sizeof(rs));
        rs.sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO;
        /* No culling: the triangle is built from gl_VertexIndex and its winding is the last thing
         * anyone should be asked to guess about a test of memory. */
        rs.cullMode = VK_CULL_MODE_NONE;
        rs.frontFace = VK_FRONT_FACE_COUNTER_CLOCKWISE;
        rs.lineWidth = 1.0f;
        VkPipelineMultisampleStateCreateInfo ms;
        memset(&ms, 0, sizeof(ms));
        ms.sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO;
        ms.rasterizationSamples = VK_SAMPLE_COUNT_1_BIT;
        VkPipelineColorBlendAttachmentState blend;
        memset(&blend, 0, sizeof(blend));
        blend.colorWriteMask = 0xF;
        VkPipelineColorBlendStateCreateInfo cb;
        memset(&cb, 0, sizeof(cb));
        cb.sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO;
        cb.attachmentCount = 1;
        cb.pAttachments = &blend;
        VkGraphicsPipelineCreateInfo pipe;
        memset(&pipe, 0, sizeof(pipe));
        pipe.sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO;
        pipe.stageCount = 2;
        pipe.pStages = stages;
        pipe.pVertexInputState = &vi;
        pipe.pInputAssemblyState = &ia;
        pipe.pTessellationState = NULL;
        pipe.pViewportState = &vs;
        pipe.pRasterizationState = &rs;
        pipe.pMultisampleState = &ms;
        pipe.pDepthStencilState = NULL;
        pipe.pColorBlendState = &cb;
        pipe.pDynamicState = NULL;
        pipe.layout = pipeline_layout;
        pipe.renderPass = render_pass;
        pipe.subpass = 0;
        TRY(vk_create_graphics(device, VK_NULL_HANDLE, 1, &pipe, NULL, &pipeline));
        printf("ok    pipeline built; the frame is one triangle sampling host memory\n");
    }

    /* ---- the questions ---- */
    {
        struct {
            const char *name;
            int mode;
            float du, dv;
        } tests[] = {
            {"nearest, clamp, texel centres", 0, 0.0f, 0.0f},
            {"linear, clamp, texel centres", 1, 0.0f, 0.0f},
            {"nearest, repeat, one width out", 2, 64.0f, 0.0f},
        };
        for (unsigned i = 0; i < sizeof(tests) / sizeof(tests[0]); i++) {
            render(tests[i].mode, tests[i].du, tests[i].dv);
            if (failures)
                goto done;
            if (matches((const unsigned char *)readback_map, 0))
                printf("ok    %s: the shader saw the CPU's bytes, exactly\n", tests[i].name);
            else {
                printf("FAIL  %s: the shader did not see what the CPU wrote\n", tests[i].name);
                failures++;
            }
        }

        /* The one the design stands on: the CPU rewrites the memory, and nothing is flushed,
         * invalidated or copied. If a later submit still shows the old texels, every write in the
         * title has to be staged and the pool saves nothing. */
        for (int y = 0; y < HEIGHT; y++)
            for (int x = 0; x < WIDTH; x++)
                pattern(1, x, y, (unsigned char *)host + ((size_t)y * WIDTH + x) * 4);
        render(0, 0.0f, 0.0f);
        if (failures)
            goto done;
        if (matches((const unsigned char *)readback_map, 1))
            printf("ok    after a CPU rewrite, with no flush and no copy, the next frame showed the new texels\n");
        else {
            printf("FAIL  the next frame still showed the old texels: writes would have to be staged\n");
            failures++;
        }

        /* The link the pool and the write-watch share, and the last one that was assumed rather than
         * measured: the driver pinned these pages when the memory was bound, so taking the CPU's access
         * away afterwards must not change what the card reads. If it does, then write-protecting a page
         * to learn who wrote it also blinds the GPU, and the two mechanisms cannot live in one pool —
         * which is the shape half the design is in.
         *
         * `readonly` is what a watch leaves a page as. `noaccess` asks the harsher question of whether
         * the card consults the CPU's page tables at all once a bind has happened. */
        if (strip != NULL && !failures) {
            size_t span = (size_t)WIDTH * HEIGHT * 4 + (size_t)alignment;
            DWORD want = strcmp(strip, "noaccess") == 0 ? PAGE_NOACCESS : PAGE_READONLY;
            DWORD was = 0;
            if (!VirtualProtect(host, span, want, &was)) {
                printf("FAIL  could not make the host pages %s: %lu\n", strip, GetLastError());
                failures++;
            } else {
                render(0, 0.0f, 0.0f);
                if (failures)
                    goto done;
                if (matches((const unsigned char *)readback_map, 1))
                    printf("ok    host pages %s to the CPU, and the card still read the same texels\n", strip);
                else {
                    printf("FAIL  making the host pages %s changed what the card read: the GPU follows the CPU's\n"
                           "      permissions, so a write-watch on a page would take it away from the shader too\n",
                           strip);
                    failures++;
                }
                /* Put it back whether or not the frame matched: the teardown writes through this
                 * memory, and leaving it inaccessible would fail the cleanup rather than the test. */
                if (!VirtualProtect(host, span, was, &was))
                    printf("note  could not restore the host pages' protection: %lu\n", GetLastError());
            }
        }
    }

done:
    if (raw)
        VirtualFree(raw, 0, MEM_RELEASE);
    if (device)
        vk_destroy_device(device, NULL);
    if (instance)
        vk_destroy_instance(instance, NULL);
    printf("\n%s\n", failures == 0 ? "PASS  a shader samples the title's memory and sees the CPU's later writes"
                                   : "FAIL  see above");
    return failures == 0 ? 0 : 1;
}
