#ifndef _WIN32
#define _POSIX_C_SOURCE 200809L
#endif
#include "hunin.h"

static int run(hunin *h) {
    hunin_measure(h, "image.bytes", 4096, "bytes");
    return 1;
}

int main(void) { return hunin_run(run); }
