#include <pthread.h>
#include <stdint.h>
#include <time.h>
#include <unistd.h>

static uint64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

static void *sleeper(void *unused) {
    (void)unused;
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
    if (pthread_create(&thread, NULL, sleeper, NULL)) return 0;
    int value = arithmetic();
    if (pthread_join(thread, NULL)) return 0;
    return value;
}
