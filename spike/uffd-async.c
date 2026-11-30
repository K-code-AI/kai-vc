/* Does WP_ASYNC really keep the writer moving? If it does not, a write to a watched page blocks
 * until some thread resolves it, and a pool watched this way deadlocks the thread that wrote.
 * Written in C with an alarm so a hang reports itself instead of eating a run.
 * cc -O1 uffd-async.c -o uffd-async ; sudo ./uffd-async [async|blocking] */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <signal.h>
#include <fcntl.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <linux/userfaultfd.h>

static void on_alarm(int s) { (void)s; write(STDERR_FILENO, "STALLED: the write is blocked and nothing is resolving it\n", 57); _exit(3); }

#define DIE(m) do { perror(m); return 1; } while (0)

int main(int argc, char **argv)
{
	const char *mode = argc < 2 ? "async" : argv[1];
	int async = strcmp(mode, "blocking") != 0;
	int unpop = strcmp(mode, "unpop") == 0;
	unsigned long long want = async ? UFFD_FEATURE_WP_ASYNC : 0;
	if (unpop) want |= UFFD_FEATURE_WP_UNPOPULATED;
	size_t mb = (size_t)(argc > 2 ? atoi(argv[2]) : 16);
	size_t len = mb << 20;
	void *p = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	if (p == MAP_FAILED) DIE("mmap");
	madvise(p, len, MADV_HUGEPAGE);
	/* "populate" selects when pages are made present relative to registration, and which call
	 * does it - the two orders behave differently and only one of them deadlocks. */
	int populate = strcmp(mode, "populate") == 0 || strcmp(mode, "populate-touch") == 0;
	int via_madvise = strcmp(mode, "populate") == 0;
	int after_register = strcmp(mode, "populate") == 0;
	if (!populate || !after_register) memset(p, 1, len);

	int uffd = syscall(SYS_userfaultfd, O_CLOEXEC);
	if (uffd < 0) DIE("userfaultfd (root or cap_sys_ptrace)");
	struct uffdio_api api = { .api = UFFD_API, .features = want };
	if (ioctl(uffd, UFFDIO_API, &api) < 0) DIE("UFFDIO_API");
	printf("mode=%s  size=%zu MB  asked=0x%llx granted=0x%llx\n", mode, len >> 20,
	       (unsigned long long)want,
	       (unsigned long long)api.features);

	struct uffdio_register reg = { .range = { (unsigned long long)p, len }, .mode = UFFDIO_REGISTER_MODE_WP };
	if (ioctl(uffd, UFFDIO_REGISTER, &reg) < 0) DIE("REGISTER");
	if (populate && after_register) {
		if (via_madvise && madvise(p, len, MADV_POPULATE_WRITE) < 0)
			printf("  MADV_POPULATE_WRITE refused: %m\n");
		else if (!via_madvise) memset(p, 1, len);
		printf("  populated after register\n");
	}
	struct uffdio_writeprotect arm = { .range = { (unsigned long long)p, len }, .mode = UFFDIO_WRITEPROTECT_MODE_WP };
	if (ioctl(uffd, UFFDIO_WRITEPROTECT, &arm) < 0) DIE("arm");
	printf("armed write-protect over %zu MB; writing one byte now\n", len >> 20);
	fflush(stdout);

	signal(SIGALRM, on_alarm);
	alarm(5);
	*(volatile char *)p = 42;
	alarm(0);
	printf("write completed, byte is %d - the writer was not parked\n", *(char *)p);

	/* What does pagemap say about protection now? */
	int pm = open("/proc/self/pagemap", O_RDONLY);
	unsigned long long word = 0;
	if (pread(pm, &word, 8, (off_t)((unsigned long long)p / 4096) * 8) == 8)
		printf("pagemap: present=%d uffd-wp=%d\n", (int)(word >> 63 & 1), (int)(word >> 57 & 1));
	else
		printf("pagemap read failed\n");
	return 0;
}
