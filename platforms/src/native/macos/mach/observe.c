#include "channel.h"
#include <time.h>
#include <stdbool.h>
#include <mach/mach_vm.h>
#include <string.h>
#include <sys/wait.h>

mach_port_t hunin_listen(char *name) {
    mach_port_t server = inbox();
    if (!server)
        return 0;
    int kr = mach_port_insert_right(mach_task_self(), server, server, MACH_MSG_TYPE_MAKE_SEND);
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    if (!kr)
        kr = bootstrap_register(bootstrap_port, name, server);
#pragma clang diagnostic pop
    mach_port_deallocate(mach_task_self(), server);
    if (!kr)
        return server;
    mach_port_mod_refs(mach_task_self(), server, MACH_PORT_RIGHT_RECEIVE, -1);
    return 0;
}

// a successful receive may consume only a fraction of its requested wait.
// keep a single deadline for both exchanges, including sends.
static unsigned remaining_ms(uint64_t deadline, unsigned cap) {
    uint64_t now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    if (now >= deadline)
        return 0;
    uint64_t remaining = (deadline - now + 999999) / 1000000;
    return remaining < cap ? (unsigned)remaining : cap;
}

int hunin_accept(mach_port_t server, pid_t child, unsigned budget, const void *stop,
                 bool (*cancelled)(const void *), uint64_t *base, uint8_t *uuid, mach_port_t *task) {
    uint64_t deadline = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) + (uint64_t)budget * 1000000;
    Message msg = {0};
    int kr;
    // a protected executable may finish with no handshake. never reap it here.
    do {
        if (cancelled(stop))
            return KERN_ABORTED;
        kr = receive_from(&msg, HELLO, server, child, remaining_ms(deadline, 20));
        if (kr != MACH_RCV_TIMED_OUT)
            break;
        siginfo_t info = {0};
        if (waitid(P_PID, child, &info, WEXITED | WNOHANG | WNOWAIT) || info.si_pid)
            break;
    } while (remaining_ms(deadline, 20));
    if (kr)
        return kr;
    mach_port_t reply = msg.header.msgh_remote_port;
    mach_port_t private = inbox();
    if (!private)
        kr = KERN_RESOURCE_SHORTAGE;
    if (!kr)
        kr =
            post(&msg, ACCEPT, reply, private, MACH_MSG_TYPE_MAKE_SEND, remaining_ms(deadline, 50));
    if (!kr)
        kr = receive_from(&msg, IMAGE, private, child, remaining_ms(deadline, 500));
    if (!kr) {
        *base = msg.base;
        memcpy(uuid, msg.uuid, 16);
        *task = msg.header.msgh_remote_port;
        int owner = 0;
        if (pid_for_task(*task, &owner) != KERN_SUCCESS || owner != child)
            kr = KERN_INVALID_ARGUMENT;
        else
            kr = post(&msg, READY, reply, MACH_PORT_NULL, 0, remaining_ms(deadline, 50));
    }
    if (private)
        mach_port_mod_refs(mach_task_self(), private, MACH_PORT_RIGHT_RECEIVE, -1);
    if (reply)
        mach_port_deallocate(mach_task_self(), reply);
    return kr;
}

typedef struct {
    uint64_t id, cpu_us;
    thread_t port;
    int running;
} Worker;
static uint64_t micros(time_value_t t) { return (uint64_t)t.seconds * 1000000 + t.microseconds; }

typedef struct {
    unsigned count, unavailable, over_capacity;
} Scan;

// the caller owns the returned thread send rights. cap work per scan even if
// the process rapidly creates and retires threads.
int hunin_threads(task_t task, Worker *out, unsigned capacity, Scan *scan) {
    thread_act_array_t list = NULL;
    mach_msg_type_number_t count = 0;
    *scan = (Scan){0};
    int kr = task_threads(task, &list, &count);
    if (kr)
        return kr;
    scan->over_capacity = count > capacity ? count - capacity : 0;
    for (unsigned i = 0; i < count; i++) {
        thread_identifier_info_data_t id;
        thread_basic_info_data_t info;
        mach_msg_type_number_t a = THREAD_IDENTIFIER_INFO_COUNT, b = THREAD_BASIC_INFO_COUNT;
        if (i < capacity &&
            thread_info(list[i], THREAD_IDENTIFIER_INFO, (thread_info_t)&id, &a) == KERN_SUCCESS &&
            thread_info(list[i], THREAD_BASIC_INFO, (thread_info_t)&info, &b) == KERN_SUCCESS) {
            out[scan->count++] =
                (Worker){id.thread_id, micros(info.user_time) + micros(info.system_time), list[i],
                         info.run_state == TH_STATE_RUNNING};
        } else {
            // a thread may exit between task_threads and thread_info.
            if (i < capacity)
                scan->unavailable++;
            mach_port_deallocate(mach_task_self(), list[i]);
        }
    }
    mach_vm_deallocate(mach_task_self(), (mach_vm_address_t)list, count * sizeof(*list));
    return KERN_SUCCESS;
}

typedef struct {
    uint64_t pc, sp, fp, lr, bytes;
} Snapshot;

// no allocation, callbacks or symbol lookup while the thread is suspended.
// all paths after a successful suspend make exactly one resume attempt.
int hunin_snapshot(task_t task, thread_t thread, Snapshot *out, uint8_t *stack, size_t size) {
    int kr = thread_suspend(thread);
    if (kr)
        return kr;
#if defined(__arm64__)
    arm_thread_state64_t regs;
    mach_msg_type_number_t len = ARM_THREAD_STATE64_COUNT;
    kr = thread_get_state(thread, ARM_THREAD_STATE64, (thread_state_t)&regs, &len);
    if (!kr) {
        out->pc = arm_thread_state64_get_pc(regs);
        out->sp = arm_thread_state64_get_sp(regs);
        out->fp = arm_thread_state64_get_fp(regs);
        out->lr = arm_thread_state64_get_lr(regs);
    }
#elif defined(__x86_64__)
    x86_thread_state64_t regs;
    mach_msg_type_number_t len = x86_THREAD_STATE64_COUNT;
    kr = thread_get_state(thread, x86_THREAD_STATE64, (thread_state_t)&regs, &len);
    if (!kr) {
        out->pc = regs.__rip;
        out->sp = regs.__rsp;
        out->fp = regs.__rbp;
    }
#endif
    if (!kr) {
        mach_vm_size_t copied = 0;
        if (mach_vm_read_overwrite(task, out->sp, size, (mach_vm_address_t)stack, &copied)) {
            size_t rest = vm_page_size - (out->sp % vm_page_size);
            if (rest > size ||
                mach_vm_read_overwrite(task, out->sp, rest, (mach_vm_address_t)stack, &copied))
                copied = 0;
        }
        out->bytes = copied;
    }
    int resumed = thread_resume(thread);
    return resumed ? resumed : kr;
}
