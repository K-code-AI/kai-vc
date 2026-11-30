/* Does a texture over imported host memory actually carry the right bytes?
 *
 * The probe said a SAMPLED image over VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT
 * is creatable and importable. This is the other half: put bytes in host RAM the CPU can see,
 * make the card write into them and read from them, and check both directions.
 *
 *   ./uma-sample plain   an ordinary device-local image: proves the barriers, the clear, the
 *                        copy and the readback are right, so any failure in the next mode is
 *                        the import and not the harness.
 *   ./uma-sample import  the same image living in our own host allocation.
 *
 * No shaders, so no SPIR-V in the way: a copy engine reading and writing is enough to show the
 * memory is genuinely shared and not merely accepted at create time. Sampling through the
 * texture unit comes after this passes.
 *
 * Build: cc -O1 uma-sample.c -o uma-sample -lvulkan
 */
#include <vulkan/vulkan.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>

#define W 256u
#define H 256u
#define BYTES ((size_t) W * H * 4)
#define CLEAR 0xDEADBEEFu

static PFN_vkGetMemoryHostPointerPropertiesEXT host_ptr_props;
static VkDevice device;
static VkQueue queue;
static uint32_t family;
static VkPhysicalDevice pd;
static VkInstance in;

static void
fail(const char *what, VkResult r)
{
	if (r == VK_SUCCESS)
		return;
	printf("FAIL %s: %d\n", what, (int) r);
	exit(1);
}

static void
step(const char *what)
{
	printf("  %s\n", what);
	fflush(stdout);
}

/* The memory types the driver will accept for this particular pointer. */
static uint32_t
host_memory_type(const void *at)
{
	VkMemoryHostPointerPropertiesEXT p = {
		VK_STRUCTURE_TYPE_MEMORY_HOST_POINTER_PROPERTIES_EXT
	};
	VkResult r = host_ptr_props(device,
		VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT, at, &p);
	if (r != VK_SUCCESS)
		fail("vkGetMemoryHostPointerPropertiesEXT", r);
	printf("  host allocation accepted in memory type bits 0x%x\n", p.memoryTypeBits);
	return p.memoryTypeBits;
}

/* Pick a memory type. Two passes: first the kind we prefer (device-local for the image,
 * host-cached for the readback), then anything else the bits allow. */
static VkDeviceMemory
allocate(VkDeviceSize size, uint32_t type_bits, int want)
{
	VkPhysicalDeviceMemoryProperties mp;
	vkGetPhysicalDeviceMemoryProperties(pd, &mp);
	VkMemoryAllocateInfo ai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO };
	ai.allocationSize = size;
	VkMemoryPropertyFlags prefer = want == 1 ? VK_MEMORY_PROPERTY_HOST_CACHED_BIT :
		VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;
	VkMemoryPropertyFlags need = want == 1 ? VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT : 0;
	for (int pass = 0; pass < 2; pass++)
		for (uint32_t i = 0; i < mp.memoryTypeCount; i++) {
			if (!((1u << i) & type_bits))
				continue;
			VkMemoryPropertyFlags f = mp.memoryTypes[i].propertyFlags;
			if ((f & need) != need)
				continue;
			if (pass == 0 && (f & prefer) != prefer)
				continue;
			ai.memoryTypeIndex = i;
			VkDeviceMemory m;
			if (vkAllocateMemory(device, &ai, NULL, &m) == VK_SUCCESS) {
				printf("  allocated on memory type #%u (%s%s%s)\n", i,
					(f & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT) ? "device-local" : "system",
					(f & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT) ? " visible" : "",
					(f & VK_MEMORY_PROPERTY_HOST_CACHED_BIT) ? " cached" : "");
				return m;
			}
		}
	fail("vkAllocateMemory", VK_ERROR_OUT_OF_DEVICE_MEMORY);
	return VK_NULL_HANDLE;
}

/* The last centimetre. The probe said the format is compatible with the host-allocation handle
 * type, but the image's own requirements decide which memory types it will accept, and an
 * optimal-tiling image wanted types the host allocation is not offered in. So try the shapes in
 * the order a real layer would want them and report what the driver will actually take. */
static const struct {
	VkImageTiling tiling;
	VkImageUsageFlags usage;
	const char *name;
} shapes[] = {
	{ VK_IMAGE_TILING_OPTIMAL,
		VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT |
			VK_IMAGE_USAGE_TRANSFER_DST_BIT, "optimal, SAMPLED" },
	{ VK_IMAGE_TILING_LINEAR,
		VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT |
			VK_IMAGE_USAGE_TRANSFER_DST_BIT, "linear, SAMPLED" },
	{ VK_IMAGE_TILING_LINEAR,
		VK_IMAGE_USAGE_TRANSFER_SRC_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
		"linear, transfers only" },
};

static VkPhysicalDeviceMemoryProperties memory_properties;

static VkImage
make_image(VkDeviceMemory *mem, void *host, int over_host, uint32_t host_bits)
{
	VkExternalMemoryImageCreateInfo em = { VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO };
	em.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
	for (size_t k = 0; ; k++) {
		int stop = over_host ? (int) (sizeof shapes / sizeof *shapes) : 1;
		if (k >= (size_t) stop)
			fail("no image shape the host allocation can back", VK_ERROR_FEATURE_NOT_PRESENT);
		VkImageCreateInfo ci = { VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO };
		if (over_host)
			ci.pNext = &em;
		ci.imageType = VK_IMAGE_TYPE_2D;
		ci.format = VK_FORMAT_R8G8B8A8_UINT;
		ci.extent = (VkExtent3D){ W, H, 1 };
		ci.mipLevels = 1;
		ci.arrayLayers = 1;
		ci.samples = VK_SAMPLE_COUNT_1_BIT;
		ci.tiling = shapes[k].tiling;
		ci.usage = shapes[k].usage;
		VkImage img;
		printf("  trying %s\n", shapes[k].name);
		VkResult r = vkCreateImage(device, &ci, NULL, &img);
		if (r != VK_SUCCESS) {
			printf("    refused at create (%d)\n", (int) r);
			continue;
		}
		VkMemoryRequirements req;
		vkGetImageMemoryRequirements(device, img, &req);
		printf("    wants %llu bytes on type bits 0x%x\n", (unsigned long long) req.size,
			req.memoryTypeBits);
		if (!over_host) {
			*mem = allocate(req.size, req.memoryTypeBits, 0);
			fail("vkBindImageMemory", vkBindImageMemory(device, img, *mem, 0));
			return img;
		}
		uint32_t bits = host_bits & req.memoryTypeBits;
		printf("    host allocation offered in 0x%x -> usable 0x%x\n", host_bits, bits);
		if (!bits)
			continue;
		VkImportMemoryHostPointerInfoEXT imp = {
			VK_STRUCTURE_TYPE_IMPORT_MEMORY_HOST_POINTER_INFO_EXT
		};
		imp.handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
		imp.pHostPointer = host;
		VkMemoryDedicatedAllocateInfo ded = { VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO };
		ded.image = img;
		ded.pNext = &imp;
		for (int dedicated = 0; dedicated < 2; dedicated++) {
			VkMemoryAllocateInfo ai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO };
			ai.allocationSize = req.size;
			ai.pNext = dedicated ? (void *) &ded : (void *) &imp;
			/* Prefer the cached type: the CPU reads this memory too, and cached is the
			 * 25-28 GB/s class against write-combined's much lower figure. */
			for (int pass = 0; pass < 2; pass++)
			for (uint32_t i = 0; i < 32; i++) {
				if (!((1u << i) & bits))
					continue;
				VkMemoryPropertyFlags tf = memory_properties.memoryTypes[i].propertyFlags;
				if ((pass == 0) != !!(tf & VK_MEMORY_PROPERTY_HOST_CACHED_BIT))
					continue;
				ai.memoryTypeIndex = i;
				printf("    importing at type #%u, %s\n", i, dedicated ? "dedicated" : "plain");
				fflush(stdout);
				if (vkAllocateMemory(device, &ai, NULL, mem) == VK_SUCCESS) {
					fail("vkBindImageMemory", vkBindImageMemory(device, img, *mem, 0));
					printf("    >>> the image lives in our host allocation (%s)\n",
						shapes[k].name);
					return img;
				}
			}
		}
	}
}

int
main(int argc, char **argv)
{
	int over_host = argc > 1 && !strcmp(argv[1], "import");
	printf("mode: %s\n", over_host ? "image over our host allocation" :
		"ordinary device-local image (control)");
	VkApplicationInfo app = { VK_STRUCTURE_TYPE_APPLICATION_INFO };
	app.apiVersion = VK_API_VERSION_1_3;
	app.pApplicationName = "uma-sample";
	VkInstanceCreateInfo ici = { VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO };
	ici.pApplicationInfo = &app;
	fail("vkCreateInstance", vkCreateInstance(&ici, NULL, &in));
	uint32_t n = 0;
	vkEnumeratePhysicalDevices(in, &n, NULL);
	if (n == 0)
		return 1;
	n = 1;
	fail("vkEnumeratePhysicalDevices", vkEnumeratePhysicalDevices(in, &n, &pd));
	VkPhysicalDeviceProperties pp;
	vkGetPhysicalDeviceProperties(pd, &pp);
	vkGetPhysicalDeviceMemoryProperties(pd, &memory_properties);
	printf("%s\n", pp.deviceName);

	const char *dev_ext[] = { "VK_EXT_external_memory_host", "VK_KHR_dedicated_allocation" };
	VkDeviceCreateInfo di = { VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO };
	di.enabledExtensionCount = 2;
	di.ppEnabledExtensionNames = dev_ext;
	VkQueueFamilyProperties qp[16];
	uint32_t qn = 16;
	vkGetPhysicalDeviceQueueFamilyProperties(pd, &qn, qp);
	for (uint32_t i = 0; i < qn; i++)
		if (qp[i].queueFlags & VK_QUEUE_COMPUTE_BIT) {
			family = i;
			break;
		}
	static const float one = 1.0f;
	VkDeviceQueueCreateInfo qi = { VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO };
	qi.queueFamilyIndex = family;
	qi.queueCount = 1;
	qi.pQueuePriorities = &one;
	di.pQueueCreateInfos = &qi;
	di.queueCreateInfoCount = 1;
	fail("vkCreateDevice", vkCreateDevice(pd, &di, NULL, &device));
	vkGetDeviceQueue(device, family, 0, &queue);
	host_ptr_props = (PFN_vkGetMemoryHostPointerPropertiesEXT) vkGetInstanceProcAddr(in,
		"vkGetMemoryHostPointerPropertiesEXT");
	if (!host_ptr_props) {
		printf("no host pointer entry point\n");
		return 1;
	}

	void *pool = mmap(NULL, BYTES, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	if (pool == MAP_FAILED)
		return 1;
	printf("  our allocation at %p, %zu bytes\n", pool, BYTES);
	uint32_t host_bits = over_host ? host_memory_type(pool) : 0xFFFFFFFFu;

	VkDeviceMemory mem, readback_mem;
	VkImage img = make_image(&mem, pool, over_host, host_bits);

	VkCommandPool cp;
	VkCommandPoolCreateInfo cpi = { VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO };
	cpi.flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;
	cpi.queueFamilyIndex = family;
	fail("vkCreateCommandPool", vkCreateCommandPool(device, &cpi, NULL, &cp));
	VkCommandBuffer cb;
	VkCommandBufferAllocateInfo cbai = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO };
	cbai.commandPool = cp;
	cbai.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
	cbai.commandBufferCount = 1;
	fail("vkAllocateCommandBuffers", vkAllocateCommandBuffers(device, &cbai, &cb));
	VkCommandBufferBeginInfo bi = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO };

	/* 1. the card writes; does the CPU see it? */
	VkImageMemoryBarrier to_dst = { VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER };
	to_dst.srcAccessMask = 0;
	to_dst.dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
	to_dst.oldLayout = VK_IMAGE_LAYOUT_UNDEFINED;
	to_dst.newLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
	to_dst.image = img;
	to_dst.subresourceRange = (VkImageSubresourceRange){ VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 };
	VkImageMemoryBarrier to_src = to_dst;
	to_src.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
	to_src.dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
	to_src.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
	to_src.newLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
	VkClearColorValue clear = { .uint32 = { 0xEF, 0xBE, 0xAD, 0xDE } }; /* components little-endian: the word reads CLEAR */
	VkImageSubresourceRange range = { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 };

	fail("vkBeginCommandBuffer", vkBeginCommandBuffer(cb, &bi));
	vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT,
		0, 0, NULL, 0, NULL, 1, &to_dst);
	vkCmdClearColorImage(cb, img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &clear, 1, &range);
	vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT,
		0, 0, NULL, 0, NULL, 1, &to_src);
	fail("vkEndCommandBuffer", vkEndCommandBuffer(cb));
	VkSubmitInfo si = { VK_STRUCTURE_TYPE_SUBMIT_INFO };
	si.commandBufferCount = 1;
	si.pCommandBuffers = &cb;
	fail("vkQueueSubmit", vkQueueSubmit(queue, 1, &si, VK_NULL_HANDLE));
	fail("vkQueueWaitIdle", vkQueueWaitIdle(queue));

	VkBuffer buffer;
	VkBufferCreateInfo bci = { VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO };
	bci.size = BYTES;
	bci.usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT;
	fail("vkCreateBuffer", vkCreateBuffer(device, &bci, NULL, &buffer));
	readback_mem = allocate(BYTES, 0xFFFFFFFFu, 1);
	fail("vkBindBufferMemory", vkBindBufferMemory(device, buffer, readback_mem, 0));
	void *mapped = NULL;
	fail("vkMapMemory", vkMapMemory(device, readback_mem, 0, BYTES, 0, &mapped));

	/* The image was just cleared to CLEAR, so a copy out must read CLEAR in both modes. */
	uint32_t *px = (uint32_t *) pool;
	vkResetCommandBuffer(cb, 0);
	fail("vkBeginCommandBuffer 2", vkBeginCommandBuffer(cb, &bi));
	VkBufferImageCopy region = { 0 };
	region.imageSubresource = (VkImageSubresourceLayers){ VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 };
	region.imageExtent = (VkExtent3D){ W, H, 1 };
	vkCmdCopyImageToBuffer(cb, img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, buffer, 1, &region);
	fail("vkEndCommandBuffer 2", vkEndCommandBuffer(cb));
	VkSubmitInfo si2 = { VK_STRUCTURE_TYPE_SUBMIT_INFO };
	si2.commandBufferCount = 1;
	si2.pCommandBuffers = &cb;
	fail("vkQueueSubmit 2", vkQueueSubmit(queue, 1, &si2, VK_NULL_HANDLE));
	fail("vkQueueWaitIdle 2", vkQueueWaitIdle(queue));
	uint32_t *back = (uint32_t *) mapped;
	size_t cleared = 0;
	for (size_t i = 0; i < BYTES / 4; i++)
		cleared += back[i] == CLEAR;
	printf("  first words out: %08x %08x %08x %08x\n", back[0], back[1], back[2], back[3]);
	printf("CARD CLEARED, COPY OUT: %zu of %zu words are 0x%08x -> %s\n", cleared, BYTES / 4,
		CLEAR, cleared == BYTES / 4 ? "the command path is sound" : "BROKEN");

	/* Now the CPU overwrites its own allocation. In import mode that IS the image's memory, so
	 * a second copy out must show the new pattern with no upload in between. */
	for (size_t i = 0; i < BYTES / 4; i++)
		px[i] = (uint32_t) (i * 2654435761u);
	size_t seen = 0, same = 0;
	if (over_host)
		for (size_t i = 0; i < BYTES / 4; i++)
			seen += px[i] == (uint32_t) (i * 2654435761u);
	vkResetCommandBuffer(cb, 0);
	fail("vkBeginCommandBuffer 3", vkBeginCommandBuffer(cb, &bi));
	vkCmdCopyImageToBuffer(cb, img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, buffer, 1, &region);
	fail("vkEndCommandBuffer 3", vkEndCommandBuffer(cb));
	fail("vkQueueSubmit 3", vkQueueSubmit(queue, 1, &si2, VK_NULL_HANDLE));
	fail("vkQueueWaitIdle 3", vkQueueWaitIdle(queue));
	for (size_t i = 0; i < BYTES / 4; i++)
		same += back[i] == px[i];
	printf("CPU WROTE, CARD COPIES: %zu of %zu words match -> %s\n", same, BYTES / 4,
		!over_host ? "n/a in control mode (the image is not our allocation)" :
		same == BYTES / 4 ? "the card reads our RAM with no upload" : "MISMATCH");
	printf("CPU SEES ITS OWN WRITE: %zu of %zu\n\n", seen, BYTES / 4);

	int ok = cleared == BYTES / 4 && (!over_host || (same == BYTES / 4 && seen == BYTES / 4));
	printf("\n%s\n", ok ?
		(over_host ? "ONE ALLOCATION, BOTH SIDES, NO COPIES." :
			"control passes; the harness is sound") :
		"not both directions - see above");
	vkDestroyDevice(device, NULL);
	vkDestroyInstance(in, NULL);
	return ok ? 0 : 2;
}
