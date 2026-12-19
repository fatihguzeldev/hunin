#include "channel.h"
#include <stdbool.h>
#include <errno.h>
#include <mach/mach_vm.h>
#include <string.h>
#include <sys/wait.h>

mach_port_t hunin_listen(const char *name) {
    name_t service = {0};
    if (strlcpy(service, name, sizeof(service)) >= sizeof(service))
        return MACH_PORT_NULL;
    mach_port_t server = MACH_PORT_NULL;
    if (bootstrap_check_in(bootstrap_port, service, &server) != KERN_SUCCESS)
        return MACH_PORT_NULL;
    return server;
}

// never reap the command here. its owner must observe the actual exit status.
static int await_child(Message *msg, int kind, mach_port_t port, pid_t child, uint64_t deadline,
                       const void *stop, bool (*cancelled)(const void *)) {
    for (;;) {
        if (cancelled(stop))
            return KERN_ABORTED;
        unsigned wait = remaining_ms(deadline, 20);
        if (!wait)
            return MACH_RCV_TIMED_OUT;
        int kr = receive_from(msg, kind, port, child, wait);
        if (kr != MACH_RCV_TIMED_OUT)
            return kr;
        siginfo_t info = {0};
        if (waitid(P_PID, child, &info, WEXITED | WNOHANG | WNOWAIT)) {
            if (errno == EINTR)
                continue;
            return KERN_FAILURE;
        }
        if (info.si_pid)
            return KERN_TERMINATED;
    }
}

int hunin_hello(mach_port_t server, pid_t child, unsigned budget, const void *stop,
                bool (*cancelled)(const void *), mach_port_t *reply) {
    uint64_t deadline = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) + (uint64_t)budget * 1000000;
    Message msg = {0};
    int kr = await_child(&msg, HELLO, server, child, deadline, stop, cancelled);
    if (!kr)
        *reply = msg.header.msgh_remote_port;
    return kr;
}

// consumes the reply right, including on cancellation or deadline expiry.
int hunin_accept(mach_port_t reply, pid_t child, unsigned budget, const void *stop,
                 bool (*cancelled)(const void *), uint64_t *base, uint8_t *uuid, mach_port_t *task) {
    uint64_t deadline = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) + (uint64_t)budget * 1000000;
    Message msg = {0};
    int kr = cancelled(stop) ? KERN_ABORTED : (budget ? KERN_SUCCESS : MACH_RCV_TIMED_OUT);
    mach_port_t private = inbox();
    if (!private)
        kr = KERN_RESOURCE_SHORTAGE;
    if (!kr)
        kr =
            post(&msg, ACCEPT, reply, private, MACH_MSG_TYPE_MAKE_SEND, remaining_ms(deadline, 50));
    if (!kr)
        kr = await_child(&msg, IMAGE, private, child, deadline, stop, cancelled);
    if (!kr) {
        *base = msg.base;
        memcpy(uuid, msg.uuid, 16);
        *task = msg.header.msgh_remote_port;
        int owner = 0;
        if (pid_for_task(*task, &owner) != KERN_SUCCESS || owner != child)
            kr = KERN_INVALID_ARGUMENT;
        else if (cancelled(stop))
            kr = KERN_ABORTED;
        else if (!remaining_ms(deadline, 1))
            kr = MACH_RCV_TIMED_OUT;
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
