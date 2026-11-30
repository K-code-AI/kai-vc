/* Does the texture unit sample from host RAM, and what does it cost?
 *
 * uma-sample proved the copy engine reads and writes our own allocation. That is not the same
 * claim as "a shader can read it", and it is certainly not the same claim as "reading it is not
 * ruinously slow". This one runs a compute shader that texelFetches every texel once, in two
 * modes:
 *
 *   host   the texture lives in memory the CPU allocated, linear tiling, cached system type
 *   vram   the same texture in device-local optimal tiling, the ordinary fast path
 *
 * and prints correctness for both plus the sampling rate of each. The ratio between the two is
 * what decides how much of the working set may live in the unified pool: if host-resident
 * sampling is only a little slower, the copies go; if it is an order of magnitude slower, the
 * pool is only good for the cold tail and the tiering is not optional.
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

#define W 1024u
#define H 1024u
#define BYTES ((size_t) W * H * 4)
#define ROUNDS 200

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

static VkDeviceMemory
alloc(VkDeviceSize size, uint32_t bits, int want_cached)
{
	VkMemoryAllocateInfo ai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO };
	ai.allocationSize = size;
	VkMemoryPropertyFlags prefer = want_cached ? VK_MEMORY_PROPERTY_HOST_CACHED_BIT :
		VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;
	VkMemoryPropertyFlags need = want_cached ? VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT : 0;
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

static VkBuffer
stage(void **mapped_out, const void *src)
{
	VkBuffer b;
	VkBufferCreateInfo ci = { VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO };
	ci.size = BYTES;
	ci.usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT;
	fail("vkCreateBuffer", vkCreateBuffer(device, &ci, NULL, &b));
	VkMemoryRequirements req;
	vkGetBufferMemoryRequirements(device, b, &req);
	VkDeviceMemory m = alloc(req.size, req.memoryTypeBits, 1);
	fail("vkBindBufferMemory", vkBindBufferMemory(device, b, m, 0));
	void *p = NULL;
	fail("vkMapMemory", vkMapMemory(device, m, 0, BYTES, 0, &p));
	memcpy(p, src, BYTES);
	VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE };
	range.memory = m;
	range.size = BYTES;
	vkFlushMappedMemoryRanges(device, 1, &range);
	*mapped_out = p;
	return b;
}

static uint32_t
pattern_word(size_t i)
{
	return (uint32_t) (i * 2654435761u + 7u);
}

int
main(int argc, char **argv)
{
	int host = argc > 1 && !strcmp(argv[1], "host");
	printf("mode: %s\n", host ? "texture in our host allocation (linear)" :
		"texture in device-local VRAM (optimal, the control)");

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

	void *pool = mmap(NULL, BYTES, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	uint32_t *words = (uint32_t *) pool;
	for (size_t i = 0; i < BYTES / 4; i++)
		words[i] = pattern_word(i);

	/* The texture. */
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
	if (host) {
		ci.tiling = VK_IMAGE_TILING_LINEAR;
		ci.pNext = &em;
	} else {
		ci.tiling = VK_IMAGE_TILING_OPTIMAL;
	}
	VkImage img;
	fail("vkCreateImage", vkCreateImage(device, &ci, NULL, &img));
	VkMemoryRequirements req;
	vkGetImageMemoryRequirements(device, img, &req);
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

	VkImageMemoryBarrier to_read = { VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER };
	to_read.image = img;
	to_read.subresourceRange = (VkImageSubresourceRange){ VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 };
	to_read.oldLayout = VK_IMAGE_LAYOUT_UNDEFINED;
	to_read.newLayout = VK_IMAGE_LAYOUT_GENERAL;
	to_read.srcAccessMask = 0;
	to_read.dstAccessMask = VK_ACCESS_SHADER_READ_BIT;

	if (!host) {
		/* The control has to be filled the ordinary way: through a staging buffer. */
		void *staged = NULL;
		VkBuffer sbuf = stage(&staged, pool);
		fail("reset", vkResetCommandBuffer(cb, 0));
		fail("begin", vkBeginCommandBuffer(cb, &bi));
		VkBufferImageCopy region = { 0 };
		region.imageSubresource = (VkImageSubresourceLayers){ VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 };
		region.imageExtent = (VkExtent3D){ W, H, 1 };
		to_read.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
		to_read.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
		vkCmdCopyBufferToImage(cb, sbuf, img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &region);
		vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TRANSFER_BIT,
			VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, 0, 0, NULL, 0, NULL, 1, &to_read);
		fail("end", vkEndCommandBuffer(cb));
		VkSubmitInfo si = { VK_STRUCTURE_TYPE_SUBMIT_INFO };
		si.commandBufferCount = 1;
		si.pCommandBuffers = &cb;
		fail("submit", vkQueueSubmit(queue, 1, &si, VK_NULL_HANDLE));
		fail("wait", vkQueueWaitIdle(queue));
	} else {
		/* The CPU wrote these bytes; the card has never seen them. */
		to_read.oldLayout = VK_IMAGE_LAYOUT_GENERAL;
		to_read.srcAccessMask = VK_ACCESS_HOST_WRITE_BIT;
		fail("begin", vkBeginCommandBuffer(cb, &bi));
		vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_HOST_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
			0, 0, NULL, 0, NULL, 1, &to_read);
		fail("end", vkEndCommandBuffer(cb));
		VkSubmitInfo si = { VK_STRUCTURE_TYPE_SUBMIT_INFO };
		si.commandBufferCount = 1;
		si.pCommandBuffers = &cb;
		fail("submit", vkQueueSubmit(queue, 1, &si, VK_NULL_HANDLE));
		fail("wait", vkQueueWaitIdle(queue));
	}

	/* The shader. */
	const char *spv_name = argc > 2 ? argv[2] : "uma-texel.spv";
	FILE *f = fopen(spv_name, "rb");
	if (!f) {
		printf("build it first: glslc <name>.comp -o <name>.spv\n");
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

	VkDescriptorPool dp;
	VkDescriptorPoolSize sizes[2] = {
		{ VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 },
		{ VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 },
	};
	VkDescriptorPoolCreateInfo dpci = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO };
	dpci.maxSets = 1;
	dpci.poolSizeCount = 2;
	dpci.pPoolSizes = sizes;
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
	img_info.imageView = VK_NULL_HANDLE;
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
	vkUpdateDescriptorSets(device, 2, writes, 0, NULL);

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

	/* One image view, because GLSL's sampler2D is a combined image sampler. */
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
	VkSubmitInfo si = { VK_STRUCTURE_TYPE_SUBMIT_INFO };
	si.commandBufferCount = 1;
	si.pCommandBuffers = &cb;

	double start = now_ns();
	for (int r = 0; r < ROUNDS; r++)
		fail("submit", vkQueueSubmit(queue, 1, &si, VK_NULL_HANDLE));
	fail("wait", vkQueueWaitIdle(queue));
	double elapsed = now_ns() - start;

	uint32_t *back = (uint32_t *) omap;
	size_t same = 0;
	for (size_t i = 0; i < BYTES / 4; i++)
		same += back[i] == pattern_word(i);
	double per_round_ms = elapsed / ROUNDS / 1e6;
	double texels_per_s = (double) W * H * ROUNDS / elapsed * 1e9;
	printf("\n  output words: %08x %08x %08x %08x\n", back[0], back[1], back[2], back[3]);
	printf("  expected pat: %08x %08x %08x %08x\n", pattern_word(0), pattern_word(1),
		pattern_word(2), pattern_word(3));
	printf("SAMPLER READ: %zu of %zu texels correct\n", same, BYTES / 4);
	printf("%.3f ms per dispatch of %u texelFetches -> %.2f Mtexel/s\n", per_round_ms, W * H,
		texels_per_s / 1e6);
	printf("%s\n", same == BYTES / 4 ? "the texture unit reads our allocation correctly" :
		"INCORRECT - the texture unit does not read it faithfully");
	vkDestroyDevice(device, NULL);
	vkDestroyInstance(in, NULL);
	return same == BYTES / 4 ? 0 : 2;
}
