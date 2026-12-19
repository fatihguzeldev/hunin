// this initializer runs only for an explicitly profiled launch. leave all
// workload descriptors alone and fail open if the parent has disappeared.
#include "channel.h"
#include <mach-o/dyld.h>
#include <stdlib.h>
#include <string.h>

static int await_parent(Message *msg, int kind, mach_port_t reply, pid_t owner,
                        uint64_t deadline) {
    while (getppid() == owner) {
        unsigned wait = remaining_ms(deadline, 20);
        if (!wait)
            return MACH_RCV_TIMED_OUT;
        int kr = receive_from(msg, kind, reply, owner, wait);
        if (kr != MACH_RCV_TIMED_OUT)
            return kr;
    }
    return KERN_TERMINATED;
}

__attribute__((constructor)) static void announce(void) {
    const char *name = getenv("DYLD_HUNIN_LAUNCH");
    if (!name || strncmp(name, "hunin.", 6) || strlen(name) != 38)
        return;
    char service[BOOTSTRAP_MAX_NAME_LEN] = {0};
    memcpy(service, name, 38);
    unsetenv("DYLD_HUNIN_LAUNCH");
    unsetenv("DYLD_INSERT_LIBRARIES");
    const pid_t owner = getppid();
    if (owner <= 1)
        return;
    mach_port_t startup = MACH_PORT_NULL;
    if (bootstrap_look_up(bootstrap_port, service, &startup))
        return;
    mach_port_t reply = inbox();
    Message msg = {0};
    if (!reply || post(&msg, HELLO, startup, reply, MACH_MSG_TYPE_MAKE_SEND, 50))
        goto done;
    uint64_t deadline = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) + 5000000000ull;
    if (await_parent(&msg, ACCEPT, reply, owner, deadline))
        goto done;
    // the public rendezvous only receives a reply address. the kernel
    // authenticated our parent on a fresh channel before this transfer.
    mach_port_t observer = msg.header.msgh_remote_port;
    const struct mach_header_64 *header = NULL;
    for (uint32_t i = 0; i < _dyld_image_count(); i++) {
        const struct mach_header *image = _dyld_get_image_header(i);
        if (image && image->filetype == MH_EXECUTE) {
            header = (const void *)image;
            break;
        }
    }
    if (observer && header && header->magic == MH_MAGIC_64 && owner == getppid()) {
        const struct load_command *cmd = (const void *)(header + 1);
        for (unsigned i = 0; i < header->ncmds; i++) {
            if (cmd->cmd == LC_UUID) {
                memcpy(msg.uuid, ((const struct uuid_command *)cmd)->uuid, 16);
                msg.base = (uintptr_t)header;
                if (!post(&msg, IMAGE, observer, mach_task_self(), MACH_MSG_TYPE_COPY_SEND,
                          remaining_ms(deadline, 50)))
                    await_parent(&msg, READY, reply, owner, deadline);
                break;
            }
            cmd = (const void *)((const char *)cmd + cmd->cmdsize);
        }
    }
    if (observer)
        mach_port_deallocate(mach_task_self(), observer);
done:
    mach_port_deallocate(mach_task_self(), startup);
    if (reply)
        mach_port_mod_refs(mach_task_self(), reply, MACH_PORT_RIGHT_RECEIVE, -1);
}
