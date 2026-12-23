// A separate native reader brackets a fixed number of branches and loads.
// Both permutations visit every element once and take each path equally often.
#include <assert.h>
#include <errno.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
#ifdef __linux__
#include <linux/perf_event.h>
#include <sys/ioctl.h>
#include <sys/syscall.h>
#else
#include <libproc.h>
#include <sys/resource.h>
#endif

#define N (1u << 21)
#define REPEATS 6
static volatile uint32_t data[N];
static volatile uint8_t choices[N];
static volatile uint64_t left, right;
__attribute__((noinline)) static void path_a(void) { ++left; }
__attribute__((noinline)) static void path_b(void) { ++right; }

#ifdef __linux__
static int open_event(uint64_t config, int leader) {
    struct perf_event_attr attr = {0};
    attr.size = sizeof(attr);
    attr.type = PERF_TYPE_HARDWARE;
    attr.config = config;
    attr.disabled = leader < 0;
    attr.exclude_kernel = attr.exclude_hv = 1;
    attr.read_format = PERF_FORMAT_TOTAL_TIME_ENABLED | PERF_FORMAT_TOTAL_TIME_RUNNING | PERF_FORMAT_GROUP;
    return syscall(SYS_perf_event_open, &attr, 0, -1, leader, PERF_FLAG_FD_CLOEXEC);
}
#endif

int main(int argc, char **argv) {
    assert(argc == 3);
    uint32_t stride = atoi(argv[2]) ? 4093 : 1;
    uint32_t ordering = atoi(argv[1]) ? 1 : 0;
    for (uint32_t i = 0; i < N; ++i) {
        data[i] = i;
        choices[i] = i >= N/2;
    }
    if (ordering) {
        uint32_t seed = 1777;
        for (uint32_t i = N-1; i > 0; --i) {
            seed = seed * 1664525 + 1013904223;
            uint32_t j = seed % (i+1);
            uint8_t saved = choices[i];
            choices[i] = choices[j];
            choices[j] = saved;
        }
    }
    uint64_t cycles = 0, instructions = 0, enabled = 0, running = 0;
    int error = 0;
    usleep(125000);
#ifdef __linux__
    int leader = open_event(PERF_COUNT_HW_CPU_CYCLES, -1);
    if (leader < 0 || open_event(PERF_COUNT_HW_INSTRUCTIONS, leader) < 0 ||
        ioctl(leader, PERF_EVENT_IOC_ENABLE, PERF_IOC_FLAG_GROUP) < 0) error = errno;
#else
    struct rusage_info_v4 before = {0}, after = {0};
    if (proc_pid_rusage(getpid(), RUSAGE_INFO_V4, (rusage_info_t *)&before) != 0) error = errno;
#endif
    uint64_t checksum = 0;
    for (int n = 0; n < REPEATS; ++n) {
        for (uint32_t i = 0; i < N; ++i) {
            if (choices[i]) path_a(); else path_b();
            checksum += data[(i*stride) & (N-1)];
        }
    }
#ifdef __linux__
    uint64_t result[5] = {0};
    if (!error) {
        if (ioctl(leader, PERF_EVENT_IOC_DISABLE, PERF_IOC_FLAG_GROUP) < 0) error = errno;
        else if (read(leader, result, sizeof result) != sizeof result || result[0] != 2) error = EIO;
        else {
            enabled = result[1]; running = result[2]; cycles = result[3]; instructions = result[4];
        }
    }
#else
    if (proc_pid_rusage(getpid(), RUSAGE_INFO_V4, (rusage_info_t *)&after) != 0) error = errno;
    if (!error && after.ri_cycles >= before.ri_cycles && after.ri_instructions >= before.ri_instructions) {
        cycles = after.ri_cycles - before.ri_cycles;
        instructions = after.ri_instructions - before.ri_instructions;
    }
#endif
    usleep(125000);
    printf("%"PRIu64" %"PRIu64" %"PRIu64" %d %"PRIu64" %"PRIu64" %"PRIu64" %"PRIu64"\n",
        checksum, left, right, error, cycles, instructions, enabled, running);
    return 0;
}
