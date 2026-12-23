// Keep the startup rendezvous finite even when the coordinator disappears.
static __attribute__((no_instrument_function)) uint64_t now_ns(void) {
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now)) return 0;
    return (uint64_t)now.tv_sec * 1000000000 + now.tv_nsec;
}

static __attribute__((no_instrument_function)) void await_release(const char *source) {
    const char *ready = getenv("HUNIN_READY"), *go = getenv("HUNIN_GO");
    const char *limit = getenv("HUNIN_PREPARATION_MS");
    if (!ready || !go || !limit || access(go, F_OK) == 0) _exit(125);
    long ms = strtol(limit, NULL, 10);
    if (ms <= 0 || ms > 86400000) _exit(125);
    uint64_t deadline = now_ns() + (uint64_t)ms * 1000000;
    FILE *flag = fopen(ready, "wx");
    if (!flag || fputs(source, flag) < 0 || fclose(flag)) _exit(125);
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
