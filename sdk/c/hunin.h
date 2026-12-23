#ifndef HUNIN_H
#define HUNIN_H

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef _WIN32
#include <process.h>
#define HUNIN_PID _getpid
#else
#include <unistd.h>
#define HUNIN_PID getpid
#endif

/* Supply an encoded, one-line JSON member list. Never concatenate unescaped user text. */
static inline int hunin_observe(const char *members) {
    const char *path = getenv("HUNIN_SDK");
    if (!path) return 0;
    if (strpbrk(members, "\r\n")) return -1;
    FILE *stream = fopen(path, "ab");
    if (!stream) return -1;
    int written = fprintf(stream, "{\"pid\":%ld,%s}\n", (long)HUNIN_PID(), members);
    return fclose(stream) == 0 && written > 0 ? 0 : -1;
}
#undef HUNIN_PID
#endif
