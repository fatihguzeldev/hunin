#define _GNU_SOURCE
#include <assert.h>
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>

static int first = -1, last;

static void pin(int cpu) {
    cpu_set_t mask;
    CPU_ZERO(&mask);
    CPU_SET(cpu, &mask);
    if (sched_setaffinity(0, sizeof(mask), &mask)) _exit(2);
}

static void busy(void) {
    clock_t start = clock();
    volatile unsigned value = 1;
    while (clock() - start < CLOCKS_PER_SEC / 6)
        for (int i = 0; i < 100000; i++) value = value * 1664525u + 1013904223u;
}

static void *worker(void *arg) {
    pin(last);
    printf("%d %d %d\n", gettid(), first, last);
    fflush(stdout);
    if (getchar() != 'g') _exit(3);
    busy();
    return NULL;
}

int main(void) {
    cpu_set_t allowed;
    if (sched_getaffinity(0, sizeof(allowed), &allowed)) return 1;
    for (int cpu = 0; cpu < CPU_SETSIZE; cpu++) {
        if (!CPU_ISSET(cpu, &allowed)) continue;
        if (first < 0) first = cpu;
        last = cpu;
    }
    assert(first >= 0);
    pin(first);
    pthread_t thread;
    if (pthread_create(&thread, NULL, worker, NULL)) return 4;
    if (pthread_join(thread, NULL)) return 5;
    busy();
}
