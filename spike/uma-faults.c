/* What a page fault costs, and which way of catching one is affordable.
 *
 * The pool only pays for itself if watching it is cheaper than the copies it removes. Two ways
 * to watch: a SIGSEGV handler, which every thread in the process shares and which the reference
 * line's notes say caused lock contention; and userfaultfd, which hands faults to one dedicated
 * thread. This measures both, plus the cost of the aliasing the pool depends on, plus what huge
 * pages do to the count.
 *
 *   ./uma-faults alias    one memfd, two mappings at chosen addresses: writes through one must
 *                         be visible through the other, and the copy rate between them.
 *   ./uma-faults sigsegv  PROT_NONE, touch, handler resolves. ns per fault.
 *   ./uma-faults uffd     userfaultfd missing-mode, one monitor thread. ns per fault.
 *   ./uma-faults wp       userfaultfd write-protect mode - the mechanism the pool wants.
 *   ./uma-faults huge     the same as uffd on 2 MB pages, if they are reserved.
 *
 * Build: cc -O1 -D_GNU_SOURCE uma-faults.c -o uma-faults -lpthread
 */
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <pthread.h>
#include <time.h>
#include <unistd.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <linux/memfd.h>
#include <linux/userfaultfd.h>

#define PAGE 4096u
#define HUGE_PAGE (2u * 1024u * 1024u)
#define MB (1024u * 1024u)

static double
now_ns(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return (double) t.tv_sec * 1e9 + (double) t.tv_nsec;
}

static void *
reserve(void *at, size_t len, int prot)
{
	return mmap(at, len, prot, MAP_PRIVATE | MAP_ANONYMOUS | (at ? MAP_FIXED : 0), -1, 0);
}

/* ---- SIGSEGV ---- */
static volatile sig_atomic_t segv_faults;
static uintptr_t segv_next;

static void
segv_handler(int sig, siginfo_t *si, void *uc)
{
	(void) sig;
	(void) uc;
	void *page = (void *) ((uintptr_t) si->si_addr & ~(uintptr_t) (PAGE - 1));
	if (mprotect(page, PAGE, PROT_READ | PROT_WRITE) != 0)
		_exit(1);
	segv_faults++;
}

static void
sigsegv_test(size_t n_pages, size_t page)
{
	size_t len = n_pages * page;
	char *p = reserve(NULL, len, PROT_READ | PROT_WRITE);
	if (p == MAP_FAILED)
		return (void) perror("mmap");
	struct sigaction sa = { 0 };
	sa.sa_sigaction = segv_handler;
	sa.sa_flags = SA_SIGINFO;
	sigaction(SIGSEGV, &sa, NULL);
	for (size_t i = 0; i < n_pages; i++)
		mprotect(p + i * page, page, PROT_NONE);
	double start = now_ns();
	for (size_t i = 0; i < n_pages; i++)
		p[i * page] = 1; /* faults, handler resolves */
	double elapsed = now_ns() - start;
	printf("sigsegv: %zu faults, %.0f ns each (%.1f us per 2 MB page's worth of 4 KB faults)\n",
		n_pages, elapsed / n_pages, elapsed / n_pages / 1e3);
	printf("  -> a 10 GB pool at 4 KB pages is %zu faults; at 2 MB pages it is %zu\n",
		(size_t) 10 * 1024 * 1024 * 1024 / PAGE, (size_t) 10 * 1024 * 1024 * 1024 / HUGE_PAGE);
	munmap(p, len);
}

/* ---- userfaultfd ---- */
struct monitor {
	int uffd;
	volatile int stop;
	volatile unsigned long handled;
	void *src;
	size_t page;
};

static void *
monitor_run(void *arg)
{
	struct monitor *m = arg;
	for (;;) {
		struct uffd_msg msg;
		ssize_t r = read(m->uffd, &msg, sizeof msg);
		if (r == 0) {
			if (m->stop)
				break;
			continue;
		}
		if (r < 0) {
			if (errno == EAGAIN || errno == EINTR) {
				if (m->stop)
					break;
				continue;
			}
			break;
		}
		if (msg.event != UFFD_EVENT_PAGEFAULT)
			continue;
		uintptr_t at = msg.arg.pagefault.address & ~(uintptr_t) (m->page - 1);
		if (msg.arg.pagefault.flags & UFFD_PAGEFAULT_FLAG_WP) {
			struct uffdio_writeprotect wp = { 0 };
			wp.range.start = at;
			wp.range.len = m->page;
			wp.mode = 0; /* write-enable it again */
			if (ioctl(m->uffd, UFFDIO_WRITEPROTECT, &wp) < 0)
				break;
		} else {
			struct uffdio_copy c = { 0 };
			c.dst = at;
			c.src = (uintptr_t) m->src;
			c.len = m->page;
			if (ioctl(m->uffd, UFFDIO_COPY, &c) < 0)
				break;
		}
		m->handled++;
	}
	return NULL;
}

static int
uffd_open(int wp)
{
	int uffd = (int) syscall(SYS_userfaultfd, O_CLOEXEC | O_NONBLOCK);
	if (uffd < 0) {
		perror("userfaultfd");
		return -1;
	}
	struct uffdio_api api = { .api = UFFD_API, .features = 0 };
	if (ioctl(uffd, UFFDIO_API, &api) < 0) {
		perror("UFFDIO_API");
		close(uffd);
		return -1;
	}
	(void) wp;
	return uffd;
}

static void
uffd_test(size_t n_pages, size_t page, int wp_mode, int huge)
{
	size_t len = n_pages * page;
	/* Aliasing needs a shared mapping, and MAP_SHARED | MAP_HUGETLB | MAP_ANONYMOUS is refused
	 * with EINVAL. The shared huge route is a memfd created with MFD_HUGETLB, which is also the
	 * only one that gives a descriptor to hand to another view, or to a device. */
	int fd = (int) syscall(SYS_memfd_create, "pool", MFD_CLOEXEC | (huge ? MFD_HUGETLB : 0));
	if (fd < 0) {
		printf("memfd_create %s: %s\n", huge ? "(huge)" : "", strerror(errno));
		return;
	}
	if (ftruncate(fd, (off_t) len) != 0) {
		printf("ftruncate %zu MB: %s\n", len / MB, strerror(errno));
		return;
	}
	char *p = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
	if (p == MAP_FAILED) {
		printf("%s: mmap refused (%s)%s\n", huge ? "huge" : "uffd", strerror(errno),
			huge ? " - needs vm.nr_hugepages reserved" : "");
		return;
	}
	int uffd = uffd_open(wp_mode);
	if (uffd < 0)
		return;
	struct uffdio_register reg = { 0 };
	reg.range.start = (uintptr_t) p;
	reg.range.len = len;
	reg.mode = wp_mode ? UFFDIO_REGISTER_MODE_WP : UFFDIO_REGISTER_MODE_MISSING;
	if (ioctl(uffd, UFFDIO_REGISTER, &reg) < 0) {
		printf("uffd %s registration refused: %s (uffd_ioctls offered 0x%x)\n",
			wp_mode ? "write-protect" : "missing", strerror(errno), reg.ioctls);
		printf("  -> write-watch needs privilege: CAP_SYS_PTRACE, or root\n");
		return;
	}
	void *src = reserve(NULL, page, PROT_READ | PROT_WRITE);
	memset((char *) src, 0xA5, page);
	struct monitor m = { .uffd = uffd, .src = src, .page = page };
	pthread_t th;
	pthread_create(&th, NULL, monitor_run, &m);

	if (wp_mode) { /* populate first, then write-protect: WP only fires on writes */
		memset(p, 1, len);
		struct uffdio_writeprotect arm = { 0 };
		arm.range.start = (uintptr_t) p;
		arm.range.len = len;
		arm.mode = UFFDIO_WRITEPROTECT_MODE_WP;
		if (ioctl(uffd, UFFDIO_WRITEPROTECT, &arm) < 0) {
			printf("UFFDIO_WRITEPROTECT refused: %s\n", strerror(errno));
			return;
		}
	}
	double start = now_ns();
	for (size_t i = 0; i < n_pages; i++)
		p[i * page] = 2;
	double elapsed = now_ns() - start;
	m.stop = 1;
	close(uffd);
	pthread_join(th, NULL);
	printf("uffd %s%s: %zu faults handled, %.0f ns each\n", wp_mode ? "write-protect" : "missing",
		huge ? " on 2 MB pages" : "", (size_t) m.handled, elapsed / (double) (n_pages));
	munmap(p, len);
}

static void
alias_test(void)
{
	size_t len = 256 * MB;
	int fd = (int) syscall(SYS_memfd_create, "pool", MFD_CLOEXEC);
	if (fd < 0)
		return (void) perror("memfd_create");
	if (ftruncate(fd, (off_t) len) != 0)
		return (void) perror("ftruncate");
	/* The title's addresses are not ours to choose freely, so the pool must land where it is
	 * told to: MAP_FIXED over a reservation is how that is done. */
	void *guess = reserve(NULL, len, PROT_NONE);
	void *a = mmap(guess, len, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, 0);
	void *b = mmap((char *) guess + len + 64 * MB, len, PROT_READ | PROT_WRITE,
		MAP_SHARED | MAP_FIXED, fd, 0);
	if (a == MAP_FAILED || b == MAP_FAILED)
		return (void) printf("alias: mmap refused (%s)\n", strerror(errno));
	printf("alias: one memfd, views at %p and %p (%zu MB each)\n", a, b, len / MB);
	*(uint32_t *) a = 0xC0FFEEu;
	*(uint32_t *) ((char *) b + len - PAGE) = 0xFEEDu;
	int ok1 = *(uint32_t *) ((char *) b) == 0xC0FFEEu;
	int ok2 = *(uint32_t *) ((char *) a + len - PAGE) == 0xFEEDu;
	printf("  write through A seen at B: %s; write through B seen at A: %s\n",
		ok1 ? "yes" : "NO", ok2 ? "yes" : "NO");
	/* Throughput between two views of the same backing, which is what a swizzle or a copy-in
	 * inside the pool costs. Populate first: measured cold, this would be the cost of faulting
	 * the pool in rather than of moving bytes through it, and the first version of this printed
	 * 3 MB/s and looked like a discovery. */
	memset(a, 0, len);
	memset(b, 0, len);
	volatile uint64_t sink = 0;
	double start = now_ns();
	for (size_t i = 0; i < len; i += 64)
		sink += ((volatile uint64_t *) a)[i / 8];
	double read_ns = now_ns() - start;
	start = now_ns();
	memcpy(b, a, len);
	double copy_ns = now_ns() - start;
	printf("  populated: read %.1f GB/s, copy view-to-view %.1f GB/s\n",
		(double) len / read_ns, (double) len / copy_ns);
	(void) sink;
	munmap(a, len);
	munmap(b, len);
	close(fd);
}

int
main(int argc, char **argv)
{
	const char *mode = argc > 1 ? argv[1] : "alias";
	if (!strcmp(mode, "alias"))
		alias_test();
	else if (!strcmp(mode, "sigsegv"))
		sigsegv_test(20000, PAGE);
	else if (!strcmp(mode, "uffd"))
		uffd_test(20000, PAGE, 0, 0);
	else if (!strcmp(mode, "wp"))
		uffd_test(20000, PAGE, 1, 0);
	else if (!strcmp(mode, "huge"))
		uffd_test(256, HUGE_PAGE, 0, 1);
	else if (!strcmp(mode, "wphuge"))
		uffd_test(256, HUGE_PAGE, 1, 1);
	else
		printf("unknown mode %s\n", mode);
	return 0;
}
