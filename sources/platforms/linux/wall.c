#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <link.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <time.h>
#include <ucontext.h>
#include <unistd.h>
#include "../arm.h"

// One process timer targets the initial thread only. Reserve SIGRTMIN+7
// throughout the run. The handler only snapshots numeric machine state.
// Symbolization happens outside the target against its bound ELF bytes.
enum { DEPTH = 64, MAX_SAMPLES = 8192 };
static int sink = -1;
static int owner;
static timer_t timer;
static uintptr_t load_bias;
static volatile sig_atomic_t samples, dropped;

static int main_image(struct dl_phdr_info *info, size_t size, void *data) {
    (void)size; (void)data;
    if (info->dlpi_name && *info->dlpi_name) return 0;
    load_bias = info->dlpi_addr;
    return 1;
}

// Keep stdio, allocation and dynamic loader locks out of signal context.
static char *number(char *out, uint64_t n) {
    char digits[20];
    int count = 0;
    do { digits[count++] = (char)('0' + n % 10); n /= 10; } while (n);
    while (count) *out++ = digits[--count];
    return out;
}

static void sample(int signo, siginfo_t *info, void *raw) {
    (void)signo;
    int saved = errno;
    if (info->si_code != SI_TIMER || info->si_value.sival_ptr != &timer || getpid() != owner)
        goto done;
    if (info->si_overrun > 0)
        dropped = dropped > INT32_MAX - info->si_overrun ? INT32_MAX : dropped + info->si_overrun;
    if (samples >= MAX_SAMPLES) goto loss;
    uint64_t stamp = now_ns();
    const ucontext_t *context = raw;
#if defined(__aarch64__)
    uintptr_t pc = context->uc_mcontext.pc;
    uintptr_t sp = context->uc_mcontext.sp;
    uintptr_t fp = context->uc_mcontext.regs[29];
#elif defined(__x86_64__)
    uintptr_t pc = context->uc_mcontext.gregs[REG_RIP];
    uintptr_t sp = context->uc_mcontext.gregs[REG_RSP];
    uintptr_t fp = context->uc_mcontext.gregs[REG_RBP];
#else
#error "linux.wall requires aarch64 or x86_64"
#endif
    uintptr_t addresses[DEPTH] = {pc};
    unsigned count = 1;
    // Never dereference an untrusted frame link. The kernel returns EFAULT
    // on guard pages and on omitted or corrupt frame chains.
    while (fp && count < DEPTH && fp >= sp && fp - sp < 16 * 1024 * 1024 && !(fp & 7)) {
        uintptr_t frame[2];
        struct iovec local = {frame,sizeof(frame)}, source = {(void *)fp,sizeof(frame)};
        if (syscall(SYS_process_vm_readv,owner,&local,1,&source,1,0) != sizeof(frame)) break;
        if (!frame[1]) { fp = 0; break; }
        addresses[count++] = frame[1];
        if (!frame[0]) { fp = 0; break; }
        if (frame[0] <= fp) break;
        fp = frame[0];
    }
    // One bounded JSON tuple per write. Fields are pid, monotonic timestamp,
    // main load bias, incomplete-chain flag, root through leaf addresses.
    char line[2 + 21 * (4 + DEPTH)];
    char *p = line;
    *p++ = '[';
    p = number(p, owner); *p++ = ',';
    p = number(p, stamp); *p++ = ',';
    p = number(p, load_bias); *p++ = ',';
    p = number(p, fp != 0);
    while (count) { *p++ = ','; p = number(p, addresses[--count]); }
    *p++ = ']'; *p++ = '\n';
    if (write(sink,line,p-line) != p-line) goto loss;
    ++samples;
    goto done;
loss:
    if (dropped < INT32_MAX) ++dropped;
done:
    errno = saved;
}

static __attribute__((constructor)) void start_wall(void) {
    const char *file = getenv("HUNIN_LINUX_WALL");
    if (!file) return;
    const char *period = getenv("HUNIN_INTERVAL_MS");
    long ms = period ? strtol(period,NULL,10) : 0;
    if (ms <= 0 || ms > 86400000) _exit(125);
    owner = getpid();
    if (syscall(SYS_gettid) != owner || !dl_iterate_phdr(main_image,NULL)) _exit(125);
    sink = open(file,O_WRONLY|O_APPEND|O_CLOEXEC|O_NOFOLLOW);
    if (sink < 0) _exit(125);
    int sig = SIGRTMIN + 7;
    struct sigaction old = {0};
    sigset_t blocked;
    if (sigaction(sig,NULL,&old) || old.sa_handler != SIG_DFL ||
        sigprocmask(SIG_SETMASK,NULL,&blocked) || sigismember(&blocked,sig)) _exit(125);
    struct sigaction action = {.sa_sigaction=sample, .sa_flags=SA_SIGINFO|SA_RESTART};
    sigemptyset(&action.sa_mask);
    if (sigaction(sig,&action,NULL)) _exit(125);
    struct sigevent notify = {.sigev_notify=SIGEV_THREAD_ID,.sigev_signo=sig};
    notify._sigev_un._tid = owner;
    notify.sigev_value.sival_ptr = &timer;
    if (timer_create(CLOCK_MONOTONIC,&notify,&timer)) _exit(125);
    await_release("linux-wall-v1");
    struct timespec delta = {ms/1000,(ms%1000)*1000000};
    struct itimerspec spec = {.it_value=delta, .it_interval=delta};
    if (timer_settime(timer,0,&spec,NULL)) _exit(125);
}

static __attribute__((destructor)) void stop_wall(void) {
    if (sink < 0 || getpid() != owner || syscall(SYS_gettid) != owner) return;
    sigset_t signals;
    sigemptyset(&signals);
    sigaddset(&signals,SIGRTMIN + 7);
    if (sigprocmask(SIG_BLOCK,&signals,NULL) || timer_delete(timer)) return;
    dprintf(sink,"{\"kind\":\"event\",\"name\":\"wall_end\",\"pid\":%d,"
            "\"samples\":%d,\"dropped\":%d,\"complete\":%s}\n",
            owner,samples,dropped,samples && !dropped ? "true" : "false");
    close(sink);
}
