// The driver independently checks the sum of squares modulo 2^64.
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <time.h>
#include <unistd.h>

#ifdef __APPLE__
#include <libproc.h>
#include <mach/mach_time.h>
#endif

static uint64_t ns(clockid_t clock) {
    struct timespec t;
    if (clock_gettime(clock, &t)) exit(2);
    return (uint64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

int main(int argc, char **argv) {
    if (argc != 2 && argc != 3) return 2;
    uint64_t n = strtoull(argv[1], NULL, 10), i = 0;
    volatile uint64_t sum = 0;
    FILE *ready = fopen("started", "wx");
    if (!ready || fclose(ready)) return 2;
    uint64_t cpu = ns(CLOCK_PROCESS_CPUTIME_ID), start = ns(CLOCK_MONOTONIC);
    for (; i < n; i++) sum += i * i;
    uint64_t elapsed = ns(CLOCK_MONOTONIC) - start;
    cpu = ns(CLOCK_PROCESS_CPUTIME_ID) - cpu;

    struct rusage usage;
    if (getrusage(RUSAGE_SELF, &usage)) return 2;
    uint64_t rss = usage.ru_maxrss;
#ifdef __linux__
    rss *= 1024;
#endif
    FILE *out = fopen("work.tmp", "wx");
    if (!out) return 2;
    fprintf(out, "{\"completed\":%" PRIu64 ",\"checksum\":\"%" PRIu64
                 "\",\"application_ns\":%" PRIu64 ",\"application_cpu_ns\":%" PRIu64
                 ",\"application_peak_rss_bytes\":%" PRIu64, i, sum, elapsed, cpu, rss);
#ifdef __APPLE__
    // The launch worker is our parent. A snapshot here excludes final drain.
    struct rusage_info_v4 worker;
    mach_timebase_info_data_t scale;
    if (argc == 3 && !mach_timebase_info(&scale) &&
        !proc_pid_rusage(getppid(), RUSAGE_INFO_V4, (rusage_info_t *)&worker)) {
        uint64_t ticks = worker.ri_user_time + worker.ri_system_time;
        fprintf(out, ",\"worker_cpu_ns\":%" PRIu64 ",\"worker_peak_footprint_bytes\":%" PRIu64,
                ticks * scale.numer / scale.denom, worker.ri_lifetime_max_phys_footprint);
    }
#endif
    if (fputs("}\n", out) < 0 || fclose(out) || rename("work.tmp", "work.json")) return 2;
    return 0;
}
