#include <sys/ioctl.h>
#include <linux/userfaultfd.h>
#include <stdio.h>
#include <stddef.h>
int main(void){
  printf("UFFD_API=%llx\n", (unsigned long long)UFFD_API);
  printf("UFFDIO_API=%llx (sizeof uffdio_api=%zu)\n", (unsigned long long)UFFDIO_API, sizeof(struct uffdio_api));
  printf("UFFDIO_REGISTER=%llx (sizeof=%zu)\n", (unsigned long long)UFFDIO_REGISTER, sizeof(struct uffdio_register));
  printf("UFFDIO_UNREGISTER=%llx (sizeof range=%zu)\n", (unsigned long long)UFFDIO_UNREGISTER, sizeof(struct uffdio_range));
  printf("UFFDIO_WRITEPROTECT=%llx (sizeof=%zu)\n", (unsigned long long)UFFDIO_WRITEPROTECT, sizeof(struct uffdio_writeprotect));
  printf("uffd_msg size=%zu flags@%zu address@%zu\n", sizeof(struct uffd_msg), offsetof(struct uffd_msg, arg.pagefault.flags), offsetof(struct uffd_msg, arg.pagefault.address));
  return 0;
}
