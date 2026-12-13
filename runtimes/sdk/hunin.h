#ifndef HUNIN_H
#define HUNIN_H
#include <inttypes.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#ifdef _WIN32
#include <windows.h>
#endif

/* One recorder per probe. Name and unit strings must outlive the run. */
typedef struct {
    const char *kind, *name, *unit;
    int64_t integer;
    double number;
} hunin_event;
typedef struct {
    hunin_event events[1024];
    size_t used;
    size_t last_counter;
    uint64_t dropped;
    int64_t origin;
} hunin;

static inline int64_t hunin_now(void) {
#ifdef _WIN32
    LARGE_INTEGER ticks, hz;
    if (!QueryPerformanceFrequency(&hz) || !QueryPerformanceCounter(&ticks))
        abort();
    return (ticks.QuadPart / hz.QuadPart) * 1000000000LL +
           (ticks.QuadPart % hz.QuadPart) * 1000000000LL / hz.QuadPart;
#else
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t))
        abort();
    return (int64_t)t.tv_sec * 1000000000LL + t.tv_nsec;
#endif
}
static inline void hunin_add(hunin *h, const char *kind, const char *name, const char *unit,
                             int64_t n, double value) {
    if (h->used == 1024) {
        h->dropped++;
        return;
    }
    hunin_event e = {kind, name, unit, n, value};
    h->events[h->used++] = e;
}
static inline void hunin_measure(hunin *h, const char *name, double value, const char *unit) {
    hunin_add(h, "measure", name, unit, 0, value);
}
static inline void hunin_mark(hunin *h, const char *name) {
    hunin_add(h, "mark", name, "ns", hunin_now() - h->origin, 0);
}
static inline void hunin_span(hunin *h, const char *name, int64_t start) {
    hunin_add(h, "span", name, "ns", hunin_now() - start, 0);
}
static inline void hunin_counter(hunin *h, const char *name, int64_t delta) {
    for (size_t step = 0; step < h->used; step++) {
        size_t i = h->last_counter + step;
        if (i >= h->used)
            i -= h->used;
        hunin_event *e = &h->events[i];
        if (strcmp(e->kind, "counter") == 0 && strcmp(e->name, name) == 0) {
            h->last_counter = i;
            if ((delta > 0 && e->integer > INT64_MAX - delta) ||
                (delta < 0 && e->integer < INT64_MIN - delta)) {
                h->dropped++;
                return;
            }
            e->integer += delta;
            return;
        }
    }
    if (h->used < 1024)
        h->last_counter = h->used;
    hunin_add(h, "counter", name, "count", delta, 0);
}
static inline int hunin_gate(const char *label, const char *expected) {
    char command[64];
    const char *token = getenv("HUNIN_CONTROL_TOKEN");
    if (!token || printf("%s %s\n", label, token) < 0 || fflush(stdout) ||
        !fgets(command, sizeof command, stdin))
        return 0;
    command[strcspn(command, "\r\n")] = 0;
    return strcmp(command, expected) == 0;
}
static inline int hunin_label(const char *s) {
    for (; *s; s++)
        if ((unsigned char)*s < 32 || *s == '"' || *s == '\\')
            return 0;
    return 1;
}
static inline int hunin_run(int (*work)(hunin *)) {
    const char *path = getenv("HUNIN_SDK_REPORT");
    hunin h;
    h.used = 0;
    h.last_counter = 0;
    h.dropped = 0;
    if (!path || !hunin_gate("HUNIN_READY", "HUNIN_GO"))
        return 1;
    h.origin = hunin_now();
    int ok = work(&h);
    int64_t duration = hunin_now() - h.origin;
    FILE *out = fopen(path, "wbx");
    if (!out)
        return 1;
    fprintf(out,
            "{\"version\":1,\"duration_ns\":%" PRId64 ",\"output\":%s,\"dropped\":%" PRIu64
            ",\"events\":[",
            duration, ok ? "true" : "false", h.dropped);
    for (size_t i = 0; i < h.used; i++) {
        hunin_event *e = &h.events[i];
        if (!hunin_label(e->name) || !hunin_label(e->unit) || !isfinite(e->number)) {
            fclose(out);
            return 1;
        }
        fprintf(out, "%s[\"%s\",\"%s\",", i ? "," : "", e->kind, e->name);
        if (strcmp(e->kind, "measure") == 0)
            fprintf(out, "%.17g", e->number);
        else
            fprintf(out, "%" PRId64, e->integer);
        fprintf(out, ",\"%s\"]", e->unit);
    }
    fputs("]}", out);
    int failed = ferror(out);
    if (fclose(out) || failed)
        return 1;
    return !hunin_gate("HUNIN_WORK_COMPLETE", "HUNIN_EXIT");
}
#endif
