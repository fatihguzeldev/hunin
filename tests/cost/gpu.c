// Linked into the workload in every mode. No collector or driver calls.
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <time.h>
#include <unistd.h>

static uint64_t start, cpu;

static uint64_t ns(clockid_t clock) {
    struct timespec t;
    if (clock_gettime(clock, &t)) exit(2);
    return (uint64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

void gpu_begin(void) {
    FILE *log = fopen("attempts", "a");
    if (!log || fprintf(log, "%d\n", getpid()) < 0 || fclose(log)) exit(2);
    // Allow the same observer sampling window in every mode.
    usleep(80000);
    cpu = ns(CLOCK_PROCESS_CPUTIME_ID);
    start = ns(CLOCK_MONOTONIC);
}

void gpu_end(uint32_t first, uint32_t words, uint64_t pixels) {
    uint64_t elapsed = ns(CLOCK_MONOTONIC) - start;
    uint64_t used = ns(CLOCK_PROCESS_CPUTIME_ID) - cpu;
    struct rusage usage;
    if (getrusage(RUSAGE_SELF, &usage)) exit(2);
    uint64_t rss = usage.ru_maxrss;
#ifdef __linux__
    rss *= 1024;
#endif
    FILE *out = fopen("work.json", "wx");
    if (!out || fprintf(out, "{\"application_pid\":%d,\"parent_pid\":%d,\"first\":%" PRIu32
        ",\"checked_words\":%" PRIu32 ",\"rgba8_word_sum\":%" PRIu64
        ",\"application_ns\":%" PRIu64 ",\"application_cpu_ns\":%" PRIu64
        ",\"application_peak_rss_bytes\":%" PRIu64 "}\n",
        getpid(), getppid(), first, words, pixels, elapsed, used, rss) < 0 || fclose(out)) exit(2);
}
