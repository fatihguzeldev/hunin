#define _GNU_SOURCE
#include <dlfcn.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

// Build the measured translation units with -finstrument-functions. The
// callback path does not instrument itself, even in a single compiler command.
#define HOOK __attribute__((no_instrument_function))
#define DEPTH 128
static _Thread_local void *frames[DEPTH];
static _Thread_local unsigned depth;
static FILE *sink;
static unsigned long events, dropped;
static int owner;

static HOOK uint64_t now_ns(void) {
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now)) return 0;
    return (uint64_t)now.tv_sec * 1000000000 + now.tv_nsec;
}

static HOOK void write_name(const char *s) {
    if (!s) { fputs("null", sink); return; }
    fputc('"', sink);
    for (const unsigned char *p = (const unsigned char *)s; *p; ++p) {
        if (*p < 32 || *p == '"' || *p == '\\') fprintf(sink, "\\u%04x", *p);
        else fputc(*p, sink);
    }
    fputc('"', sink);
}

HOOK void __cyg_profile_func_enter(void *callee, void *caller) {
    if (!sink || getpid() != owner) return;
    const uint64_t stamp = now_ns();
    if (depth < DEPTH) frames[depth] = callee;
    ++depth;
    flockfile(sink);
    if (events >= 8192 || depth > DEPTH) {
        ++dropped;
    } else {
        ++events;
        fprintf(sink, "{\"kind\":\"sample\",\"name\":\"instrumented_calls\","
                "\"unit\":\"calls\",\"value\":1,\"source_ns\":%" PRIu64 ",\"pid\":%d,"
                "\"worker\":\"%ld\",\"caller\":\"%p\",\"stack\":[",
                stamp, owner, syscall(SYS_gettid), caller);
        for (unsigned i = 0; i < depth; ++i) {
            Dl_info info = {0};
            dladdr(frames[i], &info);
            if (i) fputc(',', sink);
            fprintf(sink, "{\"address\":\"%p\",\"image_base\":\"%p\",\"image\":",
                    frames[i], info.dli_fbase);
            write_name(info.dli_fname);
            fputs(",\"name\":", sink);
            write_name(info.dli_saddr == frames[i] ? info.dli_sname : NULL);
            fputc('}', sink);
        }
        fputs("]}\n", sink);
    }
    funlockfile(sink);
}

HOOK void __cyg_profile_func_exit(void *callee, void *caller) {
    (void)caller;
    if (!sink || getpid() != owner || depth == 0) return;
    --depth;
    if (depth < DEPTH && frames[depth] != callee) {
        flockfile(sink);
        ++dropped;
        funlockfile(sink);
        depth = 0;
    }
}

static HOOK __attribute__((constructor)) void open_trace(void) {
    const char *file = getenv("HUNIN_LINUX_CALLS");
    if (!file) return;
    const char *ready = getenv("HUNIN_READY"), *go = getenv("HUNIN_GO");
    const char *limit = getenv("HUNIN_PREPARATION_MS");
    if (!ready || !go || !limit || access(go, F_OK) == 0) _exit(125);
    long ms = strtol(limit, NULL, 10);
    if (ms <= 0 || ms > 86400000) _exit(125);
    uint64_t deadline = now_ns() + (uint64_t)ms * 1000000;
    owner = getpid();
    sink = fopen(file, "ae");
    if (!sink || setvbuf(sink, NULL, _IOLBF, 0)) _exit(125);
    FILE *flag = fopen(ready, "wx");
    if (!flag || fputs("cyg-profile", flag) < 0 || fclose(flag)) _exit(125);
    while (now_ns() < deadline && getppid() != 1 && !access(ready, F_OK)) {
        FILE *gate = fopen(go, "r");
        if (gate) {
            char line[16] = {0};
            int released = fgets(line, sizeof(line), gate) && !strcmp(line, "release");
            fclose(gate);
            if (released) return;
        }
        usleep(1000);
    }
    _exit(125);
}

static HOOK __attribute__((destructor)) void finish_trace(void) {
    if (!sink || getpid() != owner) return;
    fprintf(sink, "{\"kind\":\"event\",\"name\":\"calls_end\",\"pid\":%d,"
            "\"events\":%lu,\"dropped\":%lu,\"complete\":true}\n", owner, events, dropped);
    fclose(sink);
    sink = NULL;
}
