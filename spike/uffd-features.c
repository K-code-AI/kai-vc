/* Which userfaultfd features does this kernel grant? The one that matters for a pool is the
 * asynchronous write-protect: with it the writer is not parked on a monitor thread at all, which
 * is where the 20 microseconds per watched write went.
 * cc -O1 uffd-features.c -o uffd-features */
#include <stdio.h>
#include <sys/ioctl.h>
#include <linux/userfaultfd.h>
#include <sys/syscall.h>
#include <fcntl.h>
#include <unistd.h>
int main(void)
{
	/* Asking for every bit at once is refused outright, so discovery is one fresh descriptor per
	 * bit: the kernel answers yes by accepting and no by EINVAL. */
	printf("feature bits this kernel accepts, tried one at a time:\n");
	unsigned long long accepted = 0;
	for (int bit = 0; bit < 64; bit++) {
		int fd = syscall(SYS_userfaultfd, O_CLOEXEC);
		if (fd < 0) { perror("userfaultfd (needs root or cap_sys_ptrace)"); return 1; }
		struct uffdio_api api = { .api = UFFD_API, .features = 1ull << bit };
		if (ioctl(fd, UFFDIO_API, &api) == 0) {
			accepted |= 1ull << bit;
			printf("  bit %-2d accepted (0x%08llx)\n", bit, 1ull << bit);
		}
		close(fd);
	}
	printf("accepted set: 0x%llx\n", accepted);
	printf("  WP_ASYNC           %s\n", accepted & UFFD_FEATURE_WP_ASYNC ? "yes" : "no");
#ifdef UFFD_FEATURE_WP_UNPOPULATED
	printf("  WP_UNPOPULATED     %s\n", accepted & UFFD_FEATURE_WP_UNPOPULATED ? "yes" : "no");
#endif
	printf("  EVENT_FORK         %s\n", accepted & UFFD_FEATURE_EVENT_FORK ? "yes" : "no");
	printf("  MISSING_SHMEM      %s\n", accepted & UFFD_FEATURE_MISSING_SHMEM ? "yes" : "no");
	return 0;
}
