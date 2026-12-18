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

/* Views are borrowed for the duration of hunin_record only. */
typedef struct hunin_field hunin_field;
typedef struct hunin_value {
    char kind;
    union {
        const char *text;
        uint64_t u;
        int64_t i;
        double f;
        const struct hunin_value *items;
        const hunin_field *fields;
    } data;
    size_t count;
} hunin_value;
struct hunin_field {
    const char *name;
    hunin_value value;
};
static inline hunin_value hunin_null(void) {
    hunin_value v;
    memset(&v, 0, sizeof v);
    return v;
}
static inline hunin_value hunin_unsigned(uint64_t n) {
    hunin_value v = hunin_null();
    v.kind = 'u';
    v.data.u = n;
    return v;
}
static inline hunin_value hunin_signed(int64_t n) {
    hunin_value v = hunin_null();
    v.kind = 'i';
    v.data.i = n;
    return v;
}
static inline hunin_value hunin_boolean(int b) {
    hunin_value v = hunin_null();
    v.kind = 'b';
    v.data.i = b;
    return v;
}
static inline hunin_value hunin_float(double f) {
    hunin_value v = hunin_null();
    v.kind = 'f';
    v.data.f = f;
    return v;
}
static inline hunin_value hunin_string(const char *s) {
    hunin_value v = hunin_null();
    v.kind = 's';
    v.data.text = s;
    return v;
}
static inline hunin_value hunin_array(const hunin_value *items, size_t count) {
    hunin_value v = hunin_null();
    v.kind = 'a';
    v.data.items = items;
    v.count = count;
    return v;
}
static inline hunin_value hunin_object(const hunin_field *fields, size_t count) {
    hunin_value v = hunin_null();
    v.kind = 'o';
    v.data.fields = fields;
    v.count = count;
    return v;
}

typedef struct {
    char name[129];
    uint64_t dropped;
    int retained, many, complete;
} hunin_status;
typedef struct {
    hunin_status status[64];
    size_t count, rows, used;
    int invalid, finished;
    char *buffer;
} hunin_custom;
typedef struct {
    char *bytes;
    size_t used, capacity;
} hunin_writer;

static inline int hunin_put(hunin_writer *w, const char *bytes, size_t n) {
    if (n > w->capacity - w->used)
        return 0;
    memcpy(w->bytes + w->used, bytes, n);
    w->used += n;
    return 1;
}
static inline int hunin_quote(hunin_writer *w, const char *s) {
    if (!s || !hunin_put(w, "\"", 1))
        return 0;
    while (*s) {
        unsigned char c = (unsigned char)*s;
        if (c < 32) {
            char code[7];
            const char *short_codes = "\b\f\n\r\t";
            const char *pos = strchr(short_codes, c);
            if (pos) {
                code[0] = '\\';
                code[1] = "bfnrt"[pos - short_codes];
                if (!hunin_put(w, code, 2))
                    return 0;
            } else {
                snprintf(code, sizeof code, "\\u%04x", (unsigned)c);
                if (!hunin_put(w, code, 6))
                    return 0;
            }
            s++;
        } else if (c < 128) {
            if ((c == '"' || c == '\\') && !hunin_put(w, "\\", 1))
                return 0;
            if (!hunin_put(w, s++, 1))
                return 0;
        } else {
            /* Validate UTF-8 before copying, excluding surrogates and overlong forms. */
            if (c < 0xc2 || c > 0xf4)
                return 0;
            size_t n = c < 0xe0 ? 2 : (c < 0xf0 ? 3 : 4);
            for (size_t i = 1; i < n; i++)
                if (((unsigned char)s[i] & 0xc0) != 0x80)
                    return 0;
            unsigned char second = (unsigned char)s[1];
            if ((c == 0xe0 && second < 0xa0) || (c == 0xed && second >= 0xa0) ||
                (c == 0xf0 && second < 0x90) || (c == 0xf4 && second >= 0x90))
                return 0;
            if (!hunin_put(w, s, n))
                return 0;
            s += n;
        }
    }
    return hunin_put(w, "\"", 1);
}
static inline int hunin_encode(hunin_writer *w, hunin_value v, int depth) {
    char num[64];
    int n;
    switch (v.kind) {
    case 0:
        return hunin_put(w, "null", 4);
    case 'b':
        return v.data.i ? hunin_put(w, "true", 4) : hunin_put(w, "false", 5);
    case 's':
        return hunin_quote(w, v.data.text);
    case 'i':
        n = snprintf(num, sizeof num, "%" PRId64, v.data.i);
        break;
    case 'u':
        n = snprintf(num, sizeof num, "%" PRIu64, v.data.u);
        break;
    case 'f':
        if (!isfinite(v.data.f))
            return 0;
        n = snprintf(num, sizeof num, "%.16e", v.data.f);
        if (!strchr(num, '.'))
            return 0;
        break;
    case 'a':
        if (depth > 8 || (v.count && !v.data.items) || !hunin_put(w, "[", 1))
            return 0;
        for (size_t i = 0; i < v.count; i++) {
            if ((i && !hunin_put(w, ",", 1)) || !hunin_encode(w, v.data.items[i], depth + 1))
                return 0;
        }
        return hunin_put(w, "]", 1);
    case 'o':
        if (depth > 8 || v.count > 256 || (v.count && !v.data.fields) || !hunin_put(w, "{", 1))
            return 0;
        for (size_t i = 0; i < v.count; i++) {
            const hunin_field *f = &v.data.fields[i];
            if ((i && !hunin_put(w, ",", 1)) || !hunin_quote(w, f->name) || !hunin_put(w, ":", 1))
                return 0;
            for (size_t j = 0; j < i; j++)
                if (!strcmp(v.data.fields[j].name, f->name))
                    return 0;
            if (!hunin_encode(w, f->value, depth + 1))
                return 0;
        }
        return hunin_put(w, "}", 1);
    default:
        return 0;
    }
    return n > 0 && (size_t)n < sizeof num && hunin_put(w, num, (size_t)n);
}
static inline void hunin_declarations(hunin_custom *c) {
    const char *s = getenv("HUNIN_RECORDS");
    while (s && *s) {
        size_t n = strcspn(s + 1, "\n");
        if (c->count == 64 || n > 128 || !n) {
            c->invalid = 1;
            return;
        }
        hunin_status *r = &c->status[c->count++];
        r->many = *s == '+';
        memcpy(r->name, s + 1, n);
        s += n + 1;
        if (*s)
            s++;
    }
}
static inline hunin_status *hunin_lookup(hunin_custom *c, const char *name) {
    if (c->invalid || c->finished)
        return NULL;
    if (name)
        for (size_t i = 0; i < c->count; i++) {
            hunin_status *s = &c->status[i];
            if (!strcmp(name, s->name) && !s->complete && (s->many || !s->dropped))
                return s;
        }
    c->invalid = 1;
    return NULL;
}

/* One recorder per probe. Name and unit strings must outlive the run. */
typedef struct {
    const char *kind, *name, *unit;
    int64_t integer;
    double number;
} hunin_event;
typedef struct {
    hunin_custom custom;
    hunin_event events[1024];
    size_t used;
    size_t last_counter;
    uint64_t dropped;
    int64_t origin;
} hunin;

static inline int hunin_complete(hunin *h, const char *name) {
    hunin_status *s = hunin_lookup(&h->custom, name);
    if (!s)
        return 0;
    if (!s->many) {
        h->custom.invalid = 1;
        return 0;
    }
    s->complete = 1;
    return 1;
}
static inline int hunin_record(hunin *h, const char *name, hunin_value value) {
    hunin_custom *c = &h->custom;
    hunin_status *s = hunin_lookup(c, name);
    if (!s)
        return 0;
    if (!c->buffer)
        c->buffer = (char *)malloc(960 * 1024 + 66000);
    if (!c->buffer) {
        c->invalid = 1;
        return 0;
    }
    hunin_writer w = {c->buffer + c->used, 0, 66000};
    if (value.kind != 'o' || !hunin_put(&w, c->rows ? ",[" : "[", c->rows ? 2 : 1) ||
        !hunin_quote(&w, s->name) || !hunin_put(&w, ",", 1)) {
        c->invalid = 1;
        return 0;
    }
    size_t start = w.used;
    if (!hunin_encode(&w, value, 1) || w.used - start > 65536 || !hunin_put(&w, "]", 1)) {
        c->invalid = 1;
        return 0;
    }
    /* Every row costs one separator, including the first one omitted on export. */
    if (c->rows == 256 || c->used + w.used + 1 > 960 * 1024) {
        if (++s->dropped == 0)
            c->invalid = 1;
        return 0;
    }
    c->used += w.used;
    c->rows++;
    s->retained++;
    s->complete = !s->many;
    return 1;
}
static inline void hunin_export_custom(FILE *out, hunin_custom *c) {
    if (c->invalid) {
        fputs(",\"custom\":null", out);
        return;
    }
    if (!c->count)
        return;
    fputs(",\"custom\":{\"rows\":[", out);
    if (c->used)
        fwrite(c->buffer, 1, c->used, out);
    fputs("],\"status\":{", out);
    for (size_t i = 0; i < c->count; i++) {
        hunin_status *s = &c->status[i];
        char key[260];
        hunin_writer w = {key, 0, sizeof key};
        if (i)
            fputc(',', out);
        if (!hunin_quote(&w, s->name))
            return;
        fwrite(key, 1, w.used, out);
        fprintf(out, ":{\"retained\":%d,\"dropped\":%" PRIu64 ",\"complete\":%s}", s->retained,
                s->dropped, s->complete ? "true" : "false");
    }
    fputs("}}", out);
}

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
    memset(&h.custom, 0, sizeof h.custom);
    hunin_declarations(&h.custom);
    h.origin = hunin_now();
    int ok = work(&h);
    int64_t duration = hunin_now() - h.origin;
    h.custom.finished = 1;
    FILE *out = fopen(path, "wbx");
    if (!out) {
        free(h.custom.buffer);
        return 1;
    }
    fprintf(out,
            "{\"version\":1,\"duration_ns\":%" PRId64 ",\"output\":%s,\"dropped\":%" PRIu64
            ",\"events\":[",
            duration, ok ? "true" : "false", h.dropped);
    for (size_t i = 0; i < h.used; i++) {
        hunin_event *e = &h.events[i];
        if (!hunin_label(e->name) || !hunin_label(e->unit) || !isfinite(e->number)) {
            free(h.custom.buffer);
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
    fputc(']', out);
    hunin_export_custom(out, &h.custom);
    free(h.custom.buffer);
    fputc('}', out);
    int failed = ferror(out);
    if (fclose(out) || failed)
        return 1;
    return !hunin_gate("HUNIN_WORK_COMPLETE", "HUNIN_EXIT");
}
#endif
