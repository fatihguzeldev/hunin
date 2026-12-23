#ifndef HUNIN_H
#define HUNIN_H

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#ifdef _WIN32
#include <windows.h>
#define HUNIN_LOCAL __declspec(thread)
#else
#include <unistd.h>
#include <fcntl.h>
#ifdef __APPLE__
#include <pthread.h>
#else
#include <sys/syscall.h>
#endif
#ifdef __cplusplus
#define HUNIN_LOCAL thread_local
#else
#define HUNIN_LOCAL _Thread_local
#endif
#endif

/* Supply a one-line JSON member list from a trusted encoder. One append per
   event keeps concurrent writers from interleaving two encoded records. */
static inline int hunin_observe(const char *members) {
    static HUNIN_LOCAL unsigned long long sequence, origin;
    unsigned long long worker = 0, stamp;
    unsigned long pid;
#ifdef _WIN32
    const wchar_t *path = _wgetenv(L"HUNIN_SDK");
    if (!path) return 0;
    pid = GetCurrentProcessId();
    worker = GetCurrentThreadId();
    LARGE_INTEGER ticks, hz;
    if (!QueryPerformanceCounter(&ticks) || !QueryPerformanceFrequency(&hz)) return -1;
    stamp = (ticks.QuadPart / hz.QuadPart) * 1000000000ULL
        + (ticks.QuadPart % hz.QuadPart) * 1000000000ULL / hz.QuadPart;
#else
    const char *path = getenv("HUNIN_SDK");
    if (!path) return 0;
    pid = (unsigned long)getpid();
#ifdef __APPLE__
    if (pthread_threadid_np(NULL, &worker) != 0) return -1;
#else
    worker = (unsigned long long)syscall(SYS_gettid);
#endif
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) return -1;
    stamp = ts.tv_sec * 1000000000ULL + ts.tv_nsec;
#endif
    if (strpbrk(members, "\r\n") || strlen(members) > 16 * 1024 * 1024) return -1;
    if (!sequence) origin = stamp;
    size_t capacity = strlen(members) + 256;
    char *line = (char *)malloc(capacity);
    if (!line) return -1;
    int n = snprintf(line, capacity,
        "{\"pid\":%lu,\"worker\":\"%llu\",\"producer\":\"%llu-%llu\",\"sequence\":%llu,"
        "\"clock\":\"monotonic\",\"source_ns\":%llu,%s}\n",
        pid, worker, worker, origin, ++sequence, stamp, members);
    int ok = 0;
    if (n > 0 && (size_t)n < capacity) {
#ifdef _WIN32
        HANDLE file = CreateFileW(path, FILE_APPEND_DATA, FILE_SHARE_READ | FILE_SHARE_WRITE,
                                  NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
        if (file != INVALID_HANDLE_VALUE) {
            DWORD written = 0;
            ok = WriteFile(file, line, (DWORD)n, &written, NULL) && written == (DWORD)n;
            if (!CloseHandle(file)) ok = 0;
        }
#else
        int file = open(path, O_WRONLY | O_APPEND);
        if (file >= 0) {
            ok = write(file, line, (size_t)n) == n;
            if (close(file) != 0) ok = 0;
        }
#endif
    }
    free(line);
    return ok ? 0 : -1;
}
#undef HUNIN_LOCAL
#endif
