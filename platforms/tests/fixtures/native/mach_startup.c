#include "channel.h"
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

__attribute__((noinline)) static unsigned long calculate(unsigned long x) {
    for (unsigned i = 0; i < 180000000; ++i) {
        x = x * 1664525 + 1013904223;
        __asm__ volatile("" : "+r"(x));
    }
    return x;
}

int main(int argc, char **argv) {
    if (argc != 2)
        return 1;
    if (!strcmp(argv[1], "stall")) {
        mach_port_t server;
        if (bootstrap_look_up(bootstrap_port, getenv("DYLD_HUNIN_LAUNCH"), &server))
            return 2;
        mach_port_t reply = inbox();
        Message msg = {0};
        if (post(&msg, HELLO, server, reply, MACH_MSG_TYPE_MAKE_SEND, 50) ||
            receive_from(&msg, ACCEPT, reply, getppid(), 5000))
            return 3;
        sleep(30);
        return 4;
    }
    // load the real helper late without instrumenting its production constructor.
    sleep(6);
    if (!dlopen(argv[1], RTLD_NOW))
        return 5;
    FILE *out = fopen("calls", "a");
    if (!out)
        return 6;
    fputs("once\n", out);
    fclose(out);
    return calculate(3) ? 17 : 7;
}
