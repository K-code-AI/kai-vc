/* The Rust binding's create_image said FORMAT_NOT_SUPPORTED while the C spike's worked.
 * Create the same image six ways and print which single difference matters.
 * cc -O1 create-bisect.c -o create-bisect -lvulkan */
#include <vulkan/vulkan.h>
#include <stdio.h>
#include <string.h>
static VkDevice dev; static VkInstance inst;
static int try_create(const char *what, VkImageUsageFlags usage, VkImageLayout init, int with_ext, unsigned side)
{
	VkExternalMemoryImageCreateInfo em = { VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO };
	em.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
	VkImageCreateInfo ci = { VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO };
	ci.imageType = VK_IMAGE_TYPE_2D; ci.format = VK_FORMAT_R32_UINT;
	ci.extent = (VkExtent3D){ side, side, 1 }; ci.mipLevels = 1; ci.arrayLayers = 1;
	ci.samples = VK_SAMPLE_COUNT_1_BIT; ci.tiling = VK_IMAGE_TILING_LINEAR;
	ci.usage = usage; ci.initialLayout = init; ci.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
	if (with_ext) ci.pNext = &em;
	VkImage img; VkResult r = vkCreateImage(dev, &ci, NULL, &img);
	printf("  %-46s %s\n", what, r == VK_SUCCESS ? "ok" : "REFUSED");
	if (r == VK_SUCCESS) vkDestroyImage(dev, img, NULL);
	else printf("      (result %d)\n", (int) r);
	return r == VK_SUCCESS;
}
int main(void)
{
	VkApplicationInfo a = { VK_STRUCTURE_TYPE_APPLICATION_INFO }; a.apiVersion = VK_API_VERSION_1_3;
	if (vkCreateInstance(&(VkInstanceCreateInfo){ VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO }, NULL, &inst) != VK_SUCCESS) return 1;
	uint32_t n = 1; VkPhysicalDevice p; vkEnumeratePhysicalDevices(inst, &n, &p);
	VkQueueFamilyProperties q[8]; uint32_t qn = 8;
	vkGetPhysicalDeviceQueueFamilyProperties(p, &qn, q);
	uint32_t fam = 0; for (uint32_t i = 0; i < qn; i++) if (q[i].queueFlags & VK_QUEUE_GRAPHICS_BIT) { fam = i; break; }
	const char *names[] = { "VK_EXT_external_memory_host" };
	const float prio = 1.0f;
	VkDeviceQueueCreateInfo qi = { VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO };
	qi.queueFamilyIndex = fam; qi.queueCount = 1; qi.pQueuePriorities = &prio;
	VkDeviceCreateInfo di = { VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO };
	di.pQueueCreateInfos = &qi; di.queueCreateInfoCount = 1; di.enabledExtensionCount = 1;
	di.ppEnabledExtensionNames = names;
	if (vkCreateDevice(p, &di, NULL, &dev) != VK_SUCCESS) return 1;
	printf("which difference makes the create fail?\n");
	try_create("spike shape: SAMPLED|DST, UNDEFINED, ext info", VK_IMAGE_USAGE_SAMPLED_BIT|VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_IMAGE_LAYOUT_UNDEFINED, 1, 256);
	try_create("no ext info", VK_IMAGE_USAGE_SAMPLED_BIT|VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_IMAGE_LAYOUT_UNDEFINED, 0, 256);
	try_create("initial layout GENERAL", VK_IMAGE_USAGE_SAMPLED_BIT|VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_IMAGE_LAYOUT_GENERAL, 1, 256);
	try_create("usage SAMPLED|SRC", VK_IMAGE_USAGE_SAMPLED_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_IMAGE_LAYOUT_UNDEFINED, 1, 256);
	try_create("64 x 64", VK_IMAGE_USAGE_SAMPLED_BIT|VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_IMAGE_LAYOUT_UNDEFINED, 1, 64);
	try_create("exactly what the Rust binding asks for", VK_IMAGE_USAGE_SAMPLED_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_IMAGE_LAYOUT_GENERAL, 0, 64);
	return 0;
}
