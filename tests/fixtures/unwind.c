#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#ifdef __linux__
#include <sys/syscall.h>
#endif
#include <stdint.h>
#include <time.h>
#include <unistd.h>

static void record_tid(const char *path) {
    FILE *file = fopen(path, "w");
    if (!file) abort();
#ifdef __APPLE__
    uint64_t tid;
    if (pthread_threadid_np(NULL, &tid)) abort();
#else
    uint64_t tid = syscall(SYS_gettid);
#endif
    fprintf(file, "%llu", (unsigned long long)tid);
    fclose(file);
}

static uint64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

static void *sleeper(void *unused) {
    (void)unused;
    record_tid("sleeper.tid");
    const uint64_t end = now_ns() + 2060000000;
    while (now_ns() < end) usleep(10000);
    return NULL;
}

static __attribute__((always_inline)) inline int arithmetic(void) {
    const uint64_t end = now_ns() + 2000000000;
    volatile unsigned n = 0;
    do {
        n = 0;
        for (unsigned i = 0; i < 100000; i++) n += i;
    } while (now_ns() < end);
    return n == 704982704U ? 1776 : 0;
}

__attribute__((noinline)) int hot_library(void) {
    pthread_t thread;
    record_tid("main.tid");
    if (pthread_create(&thread, NULL, sleeper, NULL)) return 0;
    int value = arithmetic();
    if (pthread_join(thread, NULL)) return 0;
    if (getenv("HOLD_NATIVE_PROBE") && getchar() != 'x') return 0;
    return value;
}
