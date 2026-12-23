// Independent per-thread software event and rusage over one first-touch pass.
#define _GNU_SOURCE
#include <assert.h>
#include <errno.h>
#include <inttypes.h>
#include <linux/perf_event.h>
#include <stdio.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <unistd.h>

int main(void) {
    struct perf_event_attr attr = {
        .size = sizeof attr,
        .type = PERF_TYPE_SOFTWARE,
        .config = PERF_COUNT_SW_PAGE_FAULTS_MIN,
        .exclude_hv = 1, .exclude_kernel = 1, .disabled = 1
    };
    int fd = syscall(SYS_perf_event_open, &attr, 0, -1, -1, PERF_FLAG_FD_CLOEXEC);
    int error = fd < 0 ? errno : 0;
    const size_t stride = sysconf(_SC_PAGESIZE);
    const size_t pages = 8 * 1024 * 1024 / stride;
    void *base = mmap(NULL, pages * stride, PROT_READ | PROT_WRITE,
                      MAP_ANONYMOUS | MAP_PRIVATE, -1, 0);
    assert(base != MAP_FAILED);
    // Without THP this produces one minor fault per page. Use the measured
    // reference if this mapping does use larger pages.
    madvise(base, pages * stride, MADV_NOHUGEPAGE);
    volatile unsigned char *data = base;
    struct rusage before, after;
    uint64_t count = 0, checksum = 0;
    usleep(350000);
    if (!error) assert(ioctl(fd, PERF_EVENT_IOC_ENABLE, 0) == 0);
    assert(getrusage(RUSAGE_THREAD, &before) == 0);
    for (size_t i = 0; i < pages; i++) data[i * stride] = (i % 251) + 1;
    assert(getrusage(RUSAGE_THREAD, &after) == 0);
    if (!error) {
        assert(ioctl(fd, PERF_EVENT_IOC_DISABLE, 0) == 0);
        assert(read(fd, &count, sizeof count) == sizeof count);
        close(fd);
    }
    for (size_t i = 0; i < pages; i++) checksum += data[i * stride];
    assert(munmap(base, pages * stride) == 0);
    usleep(350000);
    printf("%zu %" PRIu64 " %ld %d %" PRIu64 "\n",
           pages, checksum, after.ru_minflt - before.ru_minflt, error, count);
    return 0;
}
