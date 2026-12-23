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
static unsigned long events, dropped, active;
static int finished;
static int owner;

#include "../arm.h"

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
    if (finished) { funlockfile(sink); return; }
    ++active;
    long bytes = ftell(sink);
    if (events >= 8192 || depth > DEPTH || bytes < 0 || bytes > 15 * 1024 * 1024) {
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
    flockfile(sink);
    if (finished) { funlockfile(sink); return; }
    if (active) --active;
    if (depth < DEPTH && frames[depth] != callee) {
        ++dropped;
        active = active >= depth ? active - depth : 0;
        depth = 0;
    }
    funlockfile(sink);
}

static HOOK __attribute__((constructor)) void open_trace(void) {
    const char *file = getenv("HUNIN_LINUX_CALLS");
    if (!file) return;
    owner = getpid();
    sink = fopen(file, "ae");
    if (!sink || setvbuf(sink, NULL, _IOLBF, 0)) _exit(125);
    await_release("cyg-profile");
}

static HOOK __attribute__((destructor)) void finish_trace(void) {
    if (!sink || getpid() != owner || ftrylockfile(sink)) return;
    // Concurrent callbacks can outlive the process destructor. The descriptor
    // belongs to libc until exit. No worker sees a closed or replaced stream.
    finished = 1;
    int complete = !dropped && !active && !ferror(sink);
    fprintf(sink, "{\"kind\":\"event\",\"name\":\"calls_end\",\"pid\":%d,"
            "\"events\":%lu,\"dropped\":%lu,\"open_frames\":%lu,\"complete\":%s}\n",
            owner, events, dropped, active, complete ? "true" : "false");
    funlockfile(sink);
}
