/* Which usages does a linear image accept, for the formats we care about?
 * vkGetPhysicalDeviceImageFormatProperties answers per usage combination, so ask each one.
 * cc -O1 usage-probe.c -o usage-probe -lvulkan */
#include <vulkan/vulkan.h>
#include <stdio.h>
int main(void) {
	VkApplicationInfo a = {VK_STRUCTURE_TYPE_APPLICATION_INFO}; a.apiVersion = VK_API_VERSION_1_3;
	VkInstance i; if (vkCreateInstance(&(VkInstanceCreateInfo){VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO}, NULL, &i) != VK_SUCCESS) return 1;
	uint32_t n = 1; VkPhysicalDevice p; vkEnumeratePhysicalDevices(i, &n, &p);
	VkFormat fmts[] = {VK_FORMAT_R32_UINT, VK_FORMAT_R8G8B8A8_UNORM, VK_FORMAT_B8G8R8A8_UNORM, VK_FORMAT_R16G16B16A16_SFLOAT};
	VkImageUsageFlags us[] = {VK_IMAGE_USAGE_SAMPLED_BIT, VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
		VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_IMAGE_USAGE_SAMPLED_BIT|VK_IMAGE_USAGE_TRANSFER_DST_BIT,
		VK_IMAGE_USAGE_SAMPLED_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
		VK_IMAGE_USAGE_SAMPLED_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT|VK_IMAGE_USAGE_TRANSFER_DST_BIT,
		VK_IMAGE_USAGE_STORAGE_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT};
	const char *un[] = {"SAMPLED","TRANSFER_SRC","TRANSFER_DST","SAMPLED|DST","SAMPLED|SRC","SAMPLED|SRC|DST","STORAGE|SRC"};
	for (size_t f = 0; f < 4; f++) {
		printf("format %u:\n", fmts[f]);
		for (int t = 0; t < 2; t++) {
			printf("  tiling=%s: ", t ? "OPTIMAL" : "LINEAR ");
			for (size_t u = 0; u < 7; u++) {
				VkImageFormatProperties fp;
				VkResult r = vkGetPhysicalDeviceImageFormatProperties(p, fmts[f], VK_IMAGE_TYPE_2D,
					t ? VK_IMAGE_TILING_OPTIMAL : VK_IMAGE_TILING_LINEAR, us[u], 0, &fp);
				printf("%s=%s ", un[u], r == VK_SUCCESS ? "ok" : "NO");
			}
			printf("\n");
		}
	}
	return 0;
}
