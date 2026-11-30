/* What can this driver do about unified memory?
 *
 * Asks three things and allocates nothing: which of the extensions that matter are present;
 * whether an image can be created SAMPLED over each kind of foreign memory (the question the
 * whole UMA design hangs on - a buffer that the GPU can read is not the same thing as a
 * texture it will sample); and which memory types exist, with their properties.
 *
 * Build: cc -O1 uma-probe.c -o uma-probe -lvulkan
 */
#include <vulkan/vulkan.h>
#include <stdio.h>
#include <string.h>
#include <stdlib.h>

static const char *want[] = {
	"VK_EXT_external_memory_host", "VK_EXT_external_memory_dma_buf",
	"VK_KHR_external_memory_fd", "VK_KHR_external_memory",
	"VK_KHR_external_memory_capabilities", "VK_EXT_import_memory_from_fd",
	"VK_EXT_map_memory_placed", "VK_KHR_buffer_device_address",
	"VK_EXT_buffer_device_address", "VK_KHR_dedicated_allocation",
	"VK_EXT_memory_budget", "VK_EXT_memory_priority",
	"VK_NV_coherent_host_memory", "VK_EXT_pageable_device_local_memory",
	"VK_EXT_descriptor_indexing", "VK_KHR_maintenance4", NULL
};

static const struct { VkExternalMemoryHandleTypeFlagBits f; const char *n; } handles[] = {
	{ VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT, "opaque fd" },
	{ VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT, "dma-buf" },
	{ VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT, "host allocation" },
	{ VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_MAPPED_FOREIGN_MEMORY_BIT_EXT, "host mapped foreign" },
};

static void
image_over(const VkPhysicalDevice pd, VkExternalMemoryHandleTypeFlagBits h, const char *name)
{
	VkPhysicalDeviceExternalImageFormatInfo ext = {
		VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO
	};
	ext.handleType = h;
	VkPhysicalDeviceImageFormatInfo2 fi = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2 };
	fi.format = VK_FORMAT_R8G8B8A8_UNORM;
	fi.type = VK_IMAGE_TYPE_2D;
	fi.tiling = VK_IMAGE_TILING_OPTIMAL;
	fi.usage = VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT |
		   VK_IMAGE_USAGE_TRANSFER_DST_BIT;
	/* The driver is told the handle type here and writes its answer into the
	 * VkExternalImageFormatProperties at the end of the output chain. */
	fi.pNext = &ext;
	VkExternalImageFormatProperties eifp = { VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES };
	VkImageFormatProperties2 props = { VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2 };
	props.pNext = &eifp;
	/* Whether the driver would accept such an image at all - no memory, no device, no
	 * allocation. */
	VkResult r = vkGetPhysicalDeviceImageFormatProperties2(pd, &fi, &props);
	printf("  image SAMPLED over %-21s : %s", name, r == VK_SUCCESS ? "yes" :
		r == VK_ERROR_FORMAT_NOT_SUPPORTED ? "no (format not supported)" : "no");
	if (r == VK_SUCCESS)
		printf("  [compatible: %s%s%s]",
			(eifp.externalMemoryProperties.compatibleHandleTypes & h) ? name : "none listed",
			(eifp.externalMemoryProperties.externalMemoryFeatures &
				VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT) ? ", importable" : "",
			(eifp.externalMemoryProperties.externalMemoryFeatures &
				VK_EXTERNAL_MEMORY_FEATURE_DEDICATED_ONLY_BIT) ? ", dedicated only" : "");
	printf("\n");
}

int
main(void)
{
	VkApplicationInfo app = { VK_STRUCTURE_TYPE_APPLICATION_INFO };
	app.apiVersion = VK_API_VERSION_1_3;
	app.pApplicationName = "uma-probe";
	VkInstanceCreateInfo ici = { VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO };
	ici.pApplicationInfo = &app;
	VkInstance in;
	if (vkCreateInstance(&ici, NULL, &in) != VK_SUCCESS) {
		printf("no Vulkan instance\n");
		return 1;
	}
	uint32_t n = 0;
	vkEnumeratePhysicalDevices(in, &n, NULL);
	printf("physical devices: %u\n\n", n);
	if (n == 0)
		return 1;
	VkPhysicalDevice pds[8];
	if (n > 8)
		n = 8;
	vkEnumeratePhysicalDevices(in, &n, pds);
	for (uint32_t i = 0; i < n; i++) {
		VkPhysicalDeviceProperties p;
		vkGetPhysicalDeviceProperties(pds[i], &p);
		printf("%s  (driver %u.%u.%u, Vulkan %u.%u)\n", p.deviceName,
			VK_VERSION_MAJOR(p.driverVersion), VK_VERSION_MINOR(p.driverVersion),
			VK_VERSION_PATCH(p.driverVersion), VK_VERSION_MAJOR(p.apiVersion),
			VK_VERSION_MINOR(p.apiVersion));

		uint32_t en = 0;
		vkEnumerateDeviceExtensionProperties(pds[i], NULL, &en, NULL);
		VkExtensionProperties *ep = calloc(en, sizeof *ep);
		vkEnumerateDeviceExtensionProperties(pds[i], NULL, &en, ep);
		printf("\n  extensions that matter:\n");
		for (const char **w = want; *w; w++) {
			int found = 0;
			for (uint32_t k = 0; k < en; k++)
				if (!strcmp(ep[k].extensionName, *w))
					found = 1;
			printf("    %-46s %s\n", *w, found ? "present" : "-");
		}
		free(ep);

		printf("\n  can a texture live in foreign memory?\n");
		for (size_t k = 0; k < sizeof handles / sizeof *handles; k++)
			image_over(pds[i], handles[k].f, handles[k].n);

		printf("\n  buffers (external handle support):\n");
		for (size_t k = 0; k < sizeof handles / sizeof *handles; k++) {
			VkPhysicalDeviceExternalBufferInfo bi = {
				VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_BUFFER_INFO
			};
			bi.usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT |
				 VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_VERTEX_BUFFER_BIT;
			bi.handleType = handles[k].f;
			VkExternalBufferProperties bp = {
				VK_STRUCTURE_TYPE_EXTERNAL_BUFFER_PROPERTIES
			};
			vkGetPhysicalDeviceExternalBufferProperties(pds[i], &bi, &bp);
			printf("    %-21s features:%s%s%s\n", handles[k].n,
				(bp.externalMemoryProperties.externalMemoryFeatures & VK_EXTERNAL_MEMORY_FEATURE_EXPORTABLE_BIT) ?
					" export" : "",
				(bp.externalMemoryProperties.externalMemoryFeatures & VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT) ?
					" import" : "",
				(bp.externalMemoryProperties.externalMemoryFeatures & VK_EXTERNAL_MEMORY_FEATURE_DEDICATED_ONLY_BIT) ?
					" dedicated-only" : "");
		}

		VkPhysicalDeviceMemoryProperties mp;
		vkGetPhysicalDeviceMemoryProperties(pds[i], &mp);
		printf("\n  heaps:\n");
		for (uint32_t k = 0; k < mp.memoryHeapCount; k++)
			printf("    #%u %8llu MB %s%s\n", k,
				(unsigned long long) (mp.memoryHeaps[k].size >> 20),
				(mp.memoryHeaps[k].flags & VK_MEMORY_HEAP_DEVICE_LOCAL_BIT) ?
					"device-local" : "system",
				(mp.memoryHeaps[k].flags & VK_MEMORY_HEAP_MULTI_INSTANCE_BIT) ?
					" multi-instance" : "");
		printf("  memory types (visible = the CPU can map it):\n");
		for (uint32_t k = 0; k < mp.memoryTypeCount; k++) {
			VkMemoryPropertyFlags f = mp.memoryTypes[k].propertyFlags;
			printf("    #%-2u heap %u  %s%s%s%s%s\n", k, mp.memoryTypes[k].heapIndex,
				(f & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT) ? "device-local " : "",
				(f & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT) ? "visible " : "",
				(f & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT) ? "coherent " : "",
				(f & VK_MEMORY_PROPERTY_HOST_CACHED_BIT) ? "cached " : "",
				(f & VK_MEMORY_PROPERTY_LAZILY_ALLOCATED_BIT) ? "lazy " : "");
		}
		printf("\n");
	}
	vkDestroyInstance(in, NULL);
	return 0;
}
