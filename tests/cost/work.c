// The driver independently checks the sum of squares modulo 2^64.
#include <inttypes.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/socket.h>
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

#ifdef __linux__
static void peak_rss(FILE *out, pid_t pid, const char *key) {
    char path[64], line[512];
    snprintf(path, sizeof(path), "/proc/%d/status", pid);
    FILE *status = fopen(path, "r");
    if (!status) return;
    unsigned long long kib;
    while (fgets(line, sizeof(line), status)) {
        if (sscanf(line, "VmHWM: %llu kB", &kib) == 1) {
            fprintf(out, ",\"%s\":%llu", key, kib * 1024);
            break;
        }
    }
    fclose(status);
}

static void worker_snapshot(FILE *out, pid_t worker) {
    // The launched program is a direct child of the capture worker.
    char path[64], line[4096];
    snprintf(path, sizeof(path), "/proc/%d/stat", worker);
    FILE *stat = fopen(path, "r");
    if (stat) {
        if (fgets(line, sizeof(line), stat)) {
            char *comm_end = strrchr(line, ')');
            unsigned long long user, kernel;
            long hz = sysconf(_SC_CLK_TCK);
            if (comm_end && hz > 0 && sscanf(comm_end + 1,
                " %*c %*d %*d %*d %*d %*d %*u %*u %*u %*u %*u %llu %llu",
                &user, &kernel) == 2)
                fprintf(out, ",\"worker_cpu_ns\":%llu,\"worker_ticks_per_second\":%ld",
                        (user + kernel) * 1000000000ull / hz, hz);
        }
        fclose(stat);
    }
    peak_rss(out, worker, "worker_peak_rss_bytes");
}
#endif

int main(int argc, char **argv) {
    int network = argc > 2 && !strcmp(argv[2], "loopback");
    int observed = argc == 3 + network && !strcmp(argv[2 + network], "worker");
    if (argc != 2 + network + observed) return 2;
    uint64_t n = strtoull(argv[1], NULL, 10), i = 0;
    volatile uint64_t sum = 0;
    FILE *log = fopen("attempts", "a");
    if (!log || fprintf(log, "%d\n", getpid()) < 0 || fclose(log)) return 2;
    pid_t worker_pid = getppid();
    // In the platform suite every execution, including direct, keeps the
    // same pair of owned sockets and one datagram queued during the loop.
    int sender = -1, receiver = -1;
    unsigned char payload[1024];
    if (network) {
        struct sockaddr_in local = {.sin_family = AF_INET,
                                    .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
        socklen_t size = sizeof(local);
        sender = socket(AF_INET, SOCK_DGRAM, 0);
        receiver = socket(AF_INET, SOCK_DGRAM, 0);
        memset(payload, 77, sizeof(payload));
        if (sender < 0 || receiver < 0 ||
            bind(receiver, (struct sockaddr *)&local, size) ||
            getsockname(receiver, (struct sockaddr *)&local, &size) ||
            connect(sender, (struct sockaddr *)&local, size) ||
            send(sender, payload, sizeof(payload), 0) != sizeof(payload)) return 2;
    }
    // Keep a known resident allocation alive through the CPU interval.
    size_t resident_bytes = 8u << 20;
    volatile unsigned char *data = malloc(resident_bytes);
    if (!data) return 2;
    for (size_t page = 0; page < resident_bytes; page += 4096) data[page] = 1;
    FILE *ready = fopen("started", "wx");
    if (!ready || fclose(ready)) return 2;
    uint64_t cpu = ns(CLOCK_PROCESS_CPUTIME_ID), start = ns(CLOCK_MONOTONIC);
    for (; i < n; i++) sum += i * i;
    uint64_t elapsed = ns(CLOCK_MONOTONIC) - start;
    cpu = ns(CLOCK_PROCESS_CPUTIME_ID) - cpu;
    for (size_t page = 0; page < resident_bytes; page += 4096)
        if (data[page] != 1) return 2;
    free((void *)data);
    if (network) {
        unsigned char received[sizeof(payload)];
        if (recv(receiver, received, sizeof(received), MSG_DONTWAIT) != sizeof(payload) ||
            memcmp(received, payload, sizeof(payload))) return 2;
        close(sender);
        close(receiver);
    }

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
    fprintf(out, ",\"work_start_ns\":%" PRIu64 ",\"work_end_ns\":%" PRIu64
                 ",\"application_pid\":%d", start, start + elapsed, getpid());
    if (network) fprintf(out, ",\"loopback_payload_bytes\":%zu", sizeof(payload));
    if (observed && getppid() == worker_pid)
        fprintf(out, ",\"worker_pid\":%d", worker_pid);
#ifdef __linux__
    // ru_maxrss may include the launcher image before exec. Also report
    // the kernel's approximate peak for this executable's own address space.
    peak_rss(out, getpid(), "application_image_peak_rss_bytes");
    if (observed && getppid() == worker_pid) worker_snapshot(out, worker_pid);
#endif
#ifdef __APPLE__
    // The launch worker is our parent. A snapshot here excludes final drain.
    struct rusage_info_v4 worker;
    mach_timebase_info_data_t scale;
    if (observed && getppid() == worker_pid && !mach_timebase_info(&scale) &&
        !proc_pid_rusage(getppid(), RUSAGE_INFO_V4, (rusage_info_t *)&worker)) {
        uint64_t ticks = worker.ri_user_time + worker.ri_system_time;
        fprintf(out, ",\"worker_cpu_ns\":%" PRIu64 ",\"worker_peak_footprint_bytes\":%" PRIu64,
                ticks * scale.numer / scale.denom, worker.ri_lifetime_max_phys_footprint);
        uint64_t child_ticks = worker.ri_child_user_time + worker.ri_child_system_time;
        fprintf(out, ",\"worker_completed_children_cpu_ns\":%" PRIu64,
                child_ticks * scale.numer / scale.denom);
    }
#endif
    if (fputs("}\n", out) < 0 || fclose(out) || rename("work.tmp", "work.json")) return 2;
    return 0;
}
