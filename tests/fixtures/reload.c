// Compile twice as a shared library, once as its caller. Each image has a
// different function at the same file-relative location.
#define _GNU_SOURCE
#include <stdint.h>
#include <stdio.h>
#include <time.h>

#ifdef HOT
static uint64_t now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * UINT64_C(1000000000) + t.tv_nsec;
}

__attribute__((noinline)) int HOT(void) {
    volatile unsigned x = 3;
    uint64_t end = now() + UINT64_C(650000000);
    do {
        for (int i = 0; i < 16384; i++) x = 1664525u * x + 1013904223u;
    } while (now() < end);
    return RESULT;
}
#else
#include <dlfcn.h>
#include <unistd.h>

// A caller in the main executable independently identifies the phase even
// when the instruction pointer and the mapped path coincide.
typedef int (*spin)(void);
__attribute__((noinline)) int alpha_phase(spin call) {
    return call() == 1000 ? 1000 : -7;
}
__attribute__((noinline)) int bravo_phase(spin call) {
    return call() == 777 ? 777 : -8;
}

static int load(const char *file, const char *symbol, int (*phase)(spin)) {
    const char *slot = "./current";
    if (link(file, slot)) return -1;
    void *image = dlopen(slot, RTLD_NOW | RTLD_LOCAL);
    if (!image) return -2;
    spin call = dlsym(image, symbol);
    Dl_info info;
    if (!call || !dladdr((void *)call, &info)) return -3;
    FILE *witness = fopen("loaded", "a");
    if (!witness) return -4;
    fprintf(witness, "%s %p %p\n", symbol, info.dli_fbase, (void *)call);
    if (fclose(witness)) return -5;
    int result = phase(call);
    if (dlclose(image) || unlink(slot)) return -6;
    return result;
}

int main(void) {
    int a = load("first.so", "alpha_spin", alpha_phase);
    int b = load("other.so", "bravo_spin", bravo_phase);
    printf("%d\n", a + b);
    return a == 1000 && b == 777 ? 0 : 1;
}
#endif
