/* What does a texture cost, by where it lives and how it is laid out?
 *
 * uma-sample showed the card copies through our own allocation. The first version of this file
 * showed the texture unit samples it correctly. This is the third question, and the one that
 * decides whether the cold tail can be sampled where it lies:
 *
 *   ./uma-texel vram optimal 16   device-local, the ordinary fast path
 *   ./uma-texel vram linear  16   device-local but linear: the cost of the layout alone
 *   ./uma-texel host linear  16   our own RAM, linear: what the pool would actually pay
 *
 * Optimal tiling cannot be host-backed on this driver, so `host optimal` is refused by design.
 * The comparison that decides the tier is vram-linear against host-linear - residency with the
 * layout held fixed - and vram-optimal against vram-linear - layout with residency held fixed.
 * If linear costs little, the pool samples in place and no swizzle is ever needed; if it costs a
 * lot, the cold tail is not free and the tier has to be drawn somewhere else.
 *
 * The row pitch is taken from the driver and used for the staging copy and for the CPU writes
 * alike, so a padded layout is honoured rather than assumed. The pitch printed is the swizzle we
 * are trying to avoid paying for by hand.
 *
 * Build: glslc uma-texel.comp -o uma-texel.spv
 *        cc -O1 uma-texel.c -o uma-texel -lvulkan
 */
#include <vulkan/vulkan.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <sys/mman.h>
#include <errno.h>
#include <stdint.h>

#define ROUNDS 200

static uint32_t W = 1024, H = 1024;
static size_t BYTES = 1024u * 1024u * 4u;

static PFN_vkGetMemoryHostPointerPropertiesEXT host_ptr_props;
static VkInstance in;
static VkPhysicalDevice pd;
static VkPhysicalDeviceMemoryProperties mp;
static VkDevice device;
static VkQueue queue;
static uint32_t family;

static void
fail(const char *what, VkResult r)
{
	if (r == VK_SUCCESS)
		return;
	printf("FAIL %s: %d\n", what, (int) r);
	exit(1);
}

static double
now_ns(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return (double) t.tv_sec * 1e9 + (double) t.tv_nsec;
}

static uint32_t
pattern_word(size_t i)
{
	return (uint32_t) (i * 2654435761u + 7u);
}

static VkDeviceMemory
alloc(VkDeviceSize size, uint32_t bits, int want_host)
{
	VkMemoryAllocateInfo ai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO };
	ai.allocationSize = size;
	VkMemoryPropertyFlags prefer = want_host ? VK_MEMORY_PROPERTY_HOST_CACHED_BIT :
		VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;
	VkMemoryPropertyFlags need = want_host ? VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT : 0;
	for (int pass = 0; pass < 2; pass++)
		for (uint32_t i = 0; i < mp.memoryTypeCount; i++) {
			if (!((1u << i) & bits))
				continue;
			if ((mp.memoryTypes[i].propertyFlags & need) != need)
				continue;
			if (pass == 0 && (mp.memoryTypes[i].propertyFlags & prefer) != prefer)
				continue;
			ai.memoryTypeIndex = i;
			VkDeviceMemory m;
			if (vkAllocateMemory(device, &ai, NULL, &m) == VK_SUCCESS)
				return m;
		}
	fail("vkAllocateMemory", VK_ERROR_OUT_OF_DEVICE_MEMORY);
	return VK_NULL_HANDLE;
}

int
main(int argc, char **argv)
{
	int host = argc > 1 && (!strcmp(argv[1], "host") || !strcmp(argv[1], "hostthp"));
	int thp = argc > 1 && !strcmp(argv[1], "hostthp");
	int optimal = argc > 2 && !strcmp(argv[2], "optimal");
	size_t mb = argc > 3 ? (size_t) strtoul(argv[3], NULL, 10) : 4;
	if (mb == 0 || (mb & (mb - 1)) != 0)
		mb = 4;
	uint32_t side = 1u;
	while ((size_t) side * side * 4 < mb * 1024 * 1024)
		side *= 2;
	W = side;
	H = side;
	BYTES = (size_t) W * H * 4;
	if (host && optimal) {
		printf("REFUSED by the driver, not by us: optimal tiling cannot be host-backed - the "
			"memory types a host allocation offers and the ones an optimal image wants do not "
			"intersect.\n");
		return 3;
	}
	const char *spv_name = argc > 4 ? argv[4] : "uma-texel.spv";
	printf("%s %s tiling, %u x %u (%zu MB)\n", host ? "OUR HOST ALLOCATION," : "device-local,",
		optimal ? "optimal" : "linear", W, H, BYTES >> 20);

	VkApplicationInfo app = { VK_STRUCTURE_TYPE_APPLICATION_INFO };
	app.apiVersion = VK_API_VERSION_1_3;
	app.pApplicationName = "uma-texel";
	VkInstanceCreateInfo ici = { VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO };
	ici.pApplicationInfo = &app;
	fail("vkCreateInstance", vkCreateInstance(&ici, NULL, &in));
	uint32_t n = 1;
	fail("enumerate", vkEnumeratePhysicalDevices(in, &n, &pd));
	vkGetPhysicalDeviceMemoryProperties(pd, &mp);
	VkPhysicalDeviceProperties pp;
	vkGetPhysicalDeviceProperties(pd, &pp);
	printf("%s\n", pp.deviceName);

	const char *ext[] = { "VK_EXT_external_memory_host", "VK_KHR_dedicated_allocation" };
	VkQueueFamilyProperties qp[16];
	uint32_t qn = 16;
	vkGetPhysicalDeviceQueueFamilyProperties(pd, &qn, qp);
	for (uint32_t i = 0; i < qn; i++)
		if (qp[i].queueFlags & VK_QUEUE_COMPUTE_BIT) {
			family = i;
			break;
		}
	static const float prio = 1.0f;
	VkDeviceQueueCreateInfo qi = { VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO };
	qi.queueFamilyIndex = family;
	qi.queueCount = 1;
	qi.pQueuePriorities = &prio;
	VkDeviceCreateInfo di = { VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO };
	di.pQueueCreateInfos = &qi;
	di.queueCreateInfoCount = 1;
	di.enabledExtensionCount = 2;
	di.ppEnabledExtensionNames = ext;
	fail("vkCreateDevice", vkCreateDevice(pd, &di, NULL, &device));
	vkGetDeviceQueue(device, family, 0, &queue);
	host_ptr_props = (PFN_vkGetMemoryHostPointerPropertiesEXT) vkGetInstanceProcAddr(in,
		"vkGetMemoryHostPointerPropertiesEXT");

	VkExternalMemoryImageCreateInfo em = { VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO };
	em.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
	VkImageCreateInfo ci = { VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO };
	ci.imageType = VK_IMAGE_TYPE_2D;
	ci.format = VK_FORMAT_R32_UINT;
	ci.extent = (VkExtent3D){ W, H, 1 };
	ci.mipLevels = 1;
	ci.arrayLayers = 1;
	ci.samples = VK_SAMPLE_COUNT_1_BIT;
	ci.usage = VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT;
	ci.tiling = optimal ? VK_IMAGE_TILING_OPTIMAL : VK_IMAGE_TILING_LINEAR;
	if (host)
		ci.pNext = &em;
	VkImage img;
	fail("vkCreateImage", vkCreateImage(device, &ci, NULL, &img));
	VkMemoryRequirements req;
	vkGetImageMemoryRequirements(device, img, &req);

	/* The pitch a linear image actually gets. Padding here is the swizzle we would otherwise pay
	 * for by hand on every upload. */
	size_t pitch = (size_t) W * 4;
	if (!optimal) {
		VkSubresourceLayout sl = { 0 };
		vkGetImageSubresourceLayout(device, img,
			&(VkImageSubresource){ VK_IMAGE_ASPECT_COLOR_BIT, 0, 0 }, &sl);
		if (sl.rowPitch >= (size_t) W * 4)
			pitch = sl.rowPitch;
		printf("linear layout from the driver: rowPitch %zu, size %zu (%.2f%% padding)\n",
			sl.rowPitch, sl.size, sl.size > BYTES ? ((double) sl.size - (double) BYTES)
			/ (double) BYTES * 100.0 : 0.0);
	}

	/* The pool, sized for whichever is bigger: the packed pattern, the padded layout the driver
	 * asked for, or the allocation the import will demand. Getting this wrong writes past the end
	 * of the mapping the moment a pitch is padded, so it is computed, not assumed. */
	size_t pool_bytes = BYTES;
	if (pitch * H > pool_bytes)
		pool_bytes = pitch * H;
	if (req.size > pool_bytes)
		pool_bytes = req.size;
	pool_bytes = (pool_bytes + 0x1FFFFF) & ~(size_t) 0x1FFFFF;
	/* Two MB aligned when huge pages are wanted, because madvise only promotes whole pages that
	 * lie wholly inside the range. */
	size_t map_bytes = thp ? pool_bytes + (2u << 20) : pool_bytes;
	char *raw = mmap(NULL, map_bytes, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	if (raw == MAP_FAILED) {
		printf("mmap %zu MB refused\n", pool_bytes >> 20);
		return 1;
	}
	char *pool = raw;
	if (thp) {
		pool = (char *) (((uintptr_t) raw + (2u << 20) - 1) & ~(uintptr_t) ((2u << 20) - 1));
		if (madvise(pool, pool_bytes, MADV_HUGEPAGE) != 0)
			printf("MADV_HUGEPAGE refused: %s\n", strerror(errno));
	}
	uint32_t *packed = (uint32_t *) pool;
	for (size_t i = 0; i < BYTES / 4; i++)
		packed[i] = pattern_word(i);
	printf("pool: %zu MB mapped%s\n", pool_bytes >> 20, thp ? " with MADV_HUGEPAGE" : "");

	VkDeviceMemory mem;
	if (host) {
		VkMemoryHostPointerPropertiesEXT hp = {
			VK_STRUCTURE_TYPE_MEMORY_HOST_POINTER_PROPERTIES_EXT
		};
		fail("host pointer properties", host_ptr_props(device,
			VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT, pool, &hp));
		VkImportMemoryHostPointerInfoEXT imp = {
			VK_STRUCTURE_TYPE_IMPORT_MEMORY_HOST_POINTER_INFO_EXT
		};
		imp.handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
		imp.pHostPointer = pool;
		VkMemoryAllocateInfo ai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO };
		ai.allocationSize = req.size;
		ai.pNext = &imp;
		int done = 0;
		for (int pass = 0; pass < 2 && !done; pass++)
			for (uint32_t i = 0; i < 32 && !done; i++) {
				if (!((1u << i) & (hp.memoryTypeBits & req.memoryTypeBits)))
					continue;
				if (pass == 0 && !(mp.memoryTypes[i].propertyFlags &
					VK_MEMORY_PROPERTY_HOST_CACHED_BIT))
					continue;
				ai.memoryTypeIndex = i;
				if (vkAllocateMemory(device, &ai, NULL, &mem) == VK_SUCCESS) {
					printf("texture memory: our allocation, type #%u\n", i);
					done = 1;
				}
			}
		if (!done)
			fail("import host allocation", VK_ERROR_FEATURE_NOT_PRESENT);
	} else {
		mem = alloc(req.size, req.memoryTypeBits, 0);
		printf("texture memory: device-local\n");
	}
	fail("vkBindImageMemory", vkBindImageMemory(device, img, mem, 0));

	if (thp) { /* the kernel's own count, not our assumption about promotion */
		FILE *sm = fopen("/proc/self/smaps_rollup", "r");
		char line[256];
		while (sm && fgets(line, sizeof line, sm))
			if (!strncmp(line, "AnonHugePages:", 14)) {
				printf("kernel: %s", line);
				if (!strncmp(line + 14, "0", 1))
					printf("  -> no promotion: this sample runs on 4 KB pages\n");
				break;
		}
		if (sm)
			fclose(sm);
	}

	VkCommandPool cp;
	VkCommandPoolCreateInfo cpi = { VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO };
	cpi.flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;
	cpi.queueFamilyIndex = family;
	fail("command pool", vkCreateCommandPool(device, &cpi, NULL, &cp));
	VkCommandBuffer cb;
	VkCommandBufferAllocateInfo cbai = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO };
	cbai.commandPool = cp;
	cbai.commandBufferCount = 1;
	fail("command buffers", vkAllocateCommandBuffers(device, &cbai, &cb));
	VkCommandBufferBeginInfo bi = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO };
	VkSubmitInfo si = { VK_STRUCTURE_TYPE_SUBMIT_INFO };
	si.commandBufferCount = 1;
	si.pCommandBuffers = &cb;

	VkImageMemoryBarrier to_read = { VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER };
	to_read.image = img;
	to_read.subresourceRange = (VkImageSubresourceRange){ VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 };
	to_read.newLayout = VK_IMAGE_LAYOUT_GENERAL;
	to_read.dstAccessMask = VK_ACCESS_SHADER_READ_BIT;

	if (host) {
		/* Spread the pattern to the pitch the image wants, then let the CPU write it in place:
		 * there is no upload here, which is the whole claim under test. */
		if (pitch != (size_t) W * 4)
			for (uint32_t y = H; y-- > 0;)
				memmove((char *) pool + (size_t) y * pitch, packed + (size_t) y * W,
					(size_t) W * 4);
		to_read.oldLayout = VK_IMAGE_LAYOUT_GENERAL;
		to_read.srcAccessMask = VK_ACCESS_HOST_WRITE_BIT;
		fail("reset", vkResetCommandBuffer(cb, 0));
		fail("begin", vkBeginCommandBuffer(cb, &bi));
		vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_HOST_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
			0, 0, NULL, 0, NULL, 1, &to_read);
		fail("end", vkEndCommandBuffer(cb));
		fail("submit", vkQueueSubmit(queue, 1, &si, VK_NULL_HANDLE));
		fail("wait", vkQueueWaitIdle(queue));
	} else {
		/* The control is filled the ordinary way, through a staging buffer that honours pitch. */
		size_t stage_bytes = pitch * H;
		void *smap = NULL;
		VkBuffer sbuf;
		VkBufferCreateInfo bci = { VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO };
		bci.size = stage_bytes;
		bci.usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT;
		fail("vkCreateBuffer stage", vkCreateBuffer(device, &bci, NULL, &sbuf));
		VkMemoryRequirements sreq;
		vkGetBufferMemoryRequirements(device, sbuf, &sreq);
		VkDeviceMemory smem = alloc(sreq.size, sreq.memoryTypeBits, 1);
		fail("vkBindBufferMemory stage", vkBindBufferMemory(device, sbuf, smem, 0));
		fail("vkMapMemory stage", vkMapMemory(device, smem, 0, stage_bytes, 0, &smap));
		for (uint32_t y = 0; y < H; y++)
			memcpy((char *) smap + (size_t) y * pitch, packed + (size_t) y * W, (size_t) W * 4);
		VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE };
		range.memory = smem;
		range.size = stage_bytes;
		vkFlushMappedMemoryRanges(device, 1, &range);
		vkUnmapMemory(device, smem);

		fail("reset", vkResetCommandBuffer(cb, 0));
		fail("begin", vkBeginCommandBuffer(cb, &bi));
		VkBufferImageCopy region = { 0 };
		region.bufferRowLength = (uint32_t) (pitch / 4);
		region.bufferImageHeight = (uint32_t) H;
		region.imageSubresource = (VkImageSubresourceLayers){ VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 };
		region.imageExtent = (VkExtent3D){ W, H, 1 };
		vkCmdCopyBufferToImage(cb, sbuf, img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &region);
		to_read.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
		to_read.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
		vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TRANSFER_BIT,
			VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, 0, 0, NULL, 0, NULL, 1, &to_read);
		fail("end", vkEndCommandBuffer(cb));
		fail("submit", vkQueueSubmit(queue, 1, &si, VK_NULL_HANDLE));
		fail("wait", vkQueueWaitIdle(queue));
		vkDestroyBuffer(device, sbuf, NULL);
		vkFreeMemory(device, smem, NULL);
	}

	FILE *f = fopen(spv_name, "rb");
	if (!f) {
		printf("build it first: glslc uma-texel.comp -o uma-texel.spv\n");
		return 1;
	}
	static uint32_t spv[8192];
	size_t spv_len = fread(spv, 1, sizeof spv, f);
	fclose(f);
	VkShaderModuleCreateInfo smci = { VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO };
	smci.codeSize = spv_len;
	smci.pCode = spv;
	VkShaderModule sm;
	fail("vkCreateShaderModule", vkCreateShaderModule(device, &smci, NULL, &sm));

	VkSampler sampler;
	VkSamplerCreateInfo sci = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO };
	sci.magFilter = VK_FILTER_NEAREST;
	sci.minFilter = VK_FILTER_NEAREST;
	fail("vkCreateSampler", vkCreateSampler(device, &sci, NULL, &sampler));

	VkBuffer out;
	VkBufferCreateInfo oci = { VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO };
	oci.size = BYTES;
	oci.usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT;
	fail("vkCreateBuffer out", vkCreateBuffer(device, &oci, NULL, &out));
	VkMemoryRequirements oreq;
	vkGetBufferMemoryRequirements(device, out, &oreq);
	VkDeviceMemory omem = alloc(oreq.size, oreq.memoryTypeBits, 1);
	fail("vkBindBufferMemory out", vkBindBufferMemory(device, out, omem, 0));
	void *omap = NULL;
	fail("vkMapMemory out", vkMapMemory(device, omem, 0, BYTES, 0, &omap));

	VkDescriptorPoolSize sizes[2] = {
		{ VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 },
		{ VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 },
	};
	VkDescriptorPoolCreateInfo dpci = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO };
	dpci.maxSets = 1;
	dpci.poolSizeCount = 2;
	dpci.pPoolSizes = sizes;
	VkDescriptorPool dp;
	fail("descriptor pool", vkCreateDescriptorPool(device, &dpci, NULL, &dp));
	VkDescriptorSetLayoutBinding binds[2] = {
		{ 0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL },
		{ 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL },
	};
	VkDescriptorSetLayoutCreateInfo dlci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO };
	dlci.bindingCount = 2;
	dlci.pBindings = binds;
	VkDescriptorSetLayout dsl;
	fail("set layout", vkCreateDescriptorSetLayout(device, &dlci, NULL, &dsl));
	VkDescriptorSet set;
	VkDescriptorSetAllocateInfo dsai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO };
	dsai.descriptorPool = dp;
	dsai.descriptorSetCount = 1;
	dsai.pSetLayouts = &dsl;
	fail("alloc set", vkAllocateDescriptorSets(device, &dsai, &set));
	VkDescriptorImageInfo img_info = { 0 };
	img_info.sampler = sampler;
	img_info.imageLayout = VK_IMAGE_LAYOUT_GENERAL;
	VkDescriptorBufferInfo buf_info = { 0 };
	buf_info.buffer = out;
	buf_info.range = BYTES;
	VkWriteDescriptorSet writes[2] = {
		{ VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, set, 0, 0, 1,
			VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, &img_info, NULL, NULL },
		{ VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, set, 1, 0, 1,
			VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, NULL, &buf_info, NULL },
	};

	VkPipelineLayoutCreateInfo plci = { VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO };
	plci.setLayoutCount = 1;
	plci.pSetLayouts = &dsl;
	VkPipelineLayout pl;
	fail("pipeline layout", vkCreatePipelineLayout(device, &plci, NULL, &pl));
	VkComputePipelineCreateInfo cpci = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO };
	cpci.stage.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;
	cpci.stage.stage = VK_SHADER_STAGE_COMPUTE_BIT;
	cpci.stage.module = sm;
	cpci.stage.pName = "main";
	cpci.layout = pl;
	VkPipeline pipe;
	fail("vkCreateComputePipelines", vkCreateComputePipelines(device, VK_NULL_HANDLE, 1, &cpci,
		NULL, &pipe));

	VkImageView view;
	VkImageViewCreateInfo vvci = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO };
	vvci.image = img;
	vvci.viewType = VK_IMAGE_VIEW_TYPE_2D;
	vvci.format = VK_FORMAT_R32_UINT;
	vvci.subresourceRange = (VkImageSubresourceRange){ VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 };
	fail("vkCreateImageView", vkCreateImageView(device, &vvci, NULL, &view));
	img_info.imageView = view;
	vkUpdateDescriptorSets(device, 2, writes, 0, NULL);

	fail("reset", vkResetCommandBuffer(cb, 0));
	fail("begin", vkBeginCommandBuffer(cb, &bi));
	vkCmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
	vkCmdBindDescriptorSets(cb, VK_PIPELINE_BIND_POINT_COMPUTE, pl, 0, 1, &set, 0, NULL);
	vkCmdDispatch(cb, W / 16, H / 16, 1);
	fail("end", vkEndCommandBuffer(cb));

	/* One round to settle caches, then the measured ones. */
	fail("submit", vkQueueSubmit(queue, 1, &si, VK_NULL_HANDLE));
	fail("wait", vkQueueWaitIdle(queue));
	double start = now_ns();
	for (int r = 0; r < ROUNDS; r++)
		fail("submit", vkQueueSubmit(queue, 1, &si, VK_NULL_HANDLE));
	fail("wait", vkQueueWaitIdle(queue));
	double elapsed = now_ns() - start;

	uint32_t *back = (uint32_t *) omap;
	int shuffled = strstr(spv_name, "shuffle") != NULL;
	size_t same = 0;
	size_t first_bad = 0;
	for (size_t i = 0; i < BYTES / 4; i++) {
		size_t want = i;
		if (shuffled) { /* the same scramble the shader performs, in uint32 arithmetic */
			uint32_t j = (uint32_t) i * 2654435761u;
			want = (size_t) (j % W) + (size_t) ((j / W) % H) * W;
		}
		if (back[i] == pattern_word(want))
			same++;
		else if (!first_bad)
			first_bad = i;
	}
	if (same == BYTES / 4)
		printf("sampled %zu of %zu texels correct\n", same, BYTES / 4);
	else
		printf("sampled %zu of %zu texels correct, first wrong at texel %zu (row %zu)\n", same,
			BYTES / 4, first_bad, first_bad / W);
	printf("RATE %.3f ms per dispatch, %.2f Mtexel/s, %.2f GB/s\n", elapsed / ROUNDS / 1e6,
		(double) W * H * ROUNDS / elapsed * 1e3, (double) BYTES * ROUNDS / elapsed);
	vkDestroyDevice(device, NULL);
	vkDestroyInstance(in, NULL);
	return same == BYTES / 4 ? 0 : 2;
}
