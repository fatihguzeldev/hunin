#include <stddef.h>
// only the freshly launched child and its parent participate. never accept a
// port from a sender identified solely by application-supplied message data.
#include <mach/mach.h>
#include <servers/bootstrap.h>
#include <unistd.h>
#include <stdint.h>
#include <time.h>

enum { HELLO = 0x485501, ACCEPT, IMAGE, READY };
typedef struct {
    mach_msg_header_t header;
    uint64_t base;
    uint8_t uuid[16];
    mach_msg_audit_trailer_t audit;
} Message;
#define BODY ((mach_msg_size_t)offsetof(Message, audit))

static mach_port_t inbox(void) {
    mach_port_t port = MACH_PORT_NULL;
    if (mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &port) != KERN_SUCCESS)
        return MACH_PORT_NULL;
    return port;
}
static int post(Message *msg, int kind, mach_port_t to, mach_port_t reply, int disposition,
                unsigned timeout) {
    msg->header =
        (mach_msg_header_t){.msgh_bits = MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, disposition),
                            .msgh_size = BODY,
                            .msgh_remote_port = to,
                            .msgh_local_port = reply,
                            .msgh_id = kind};
    return mach_msg(&msg->header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, BODY, 0, 0, timeout, 0);
}
static int receive_from(Message *msg, int kind, mach_port_t port, pid_t pid, unsigned timeout) {
    int options = MACH_RCV_MSG | MACH_RCV_TIMEOUT |
                  MACH_RCV_TRAILER_TYPE(MACH_MSG_TRAILER_FORMAT_0) |
                  MACH_RCV_TRAILER_ELEMENTS(MACH_RCV_TRAILER_AUDIT);
    int kr = mach_msg(&msg->header, options, 0, sizeof(*msg), port, timeout, 0);
    if (kr != KERN_SUCCESS)
        return kr;
    if (msg->header.msgh_id != kind || msg->header.msgh_size != BODY ||
        (msg->header.msgh_bits & MACH_MSGH_BITS_COMPLEX) ||
        (kind == READY ? msg->header.msgh_remote_port != MACH_PORT_NULL
                       : !MACH_PORT_VALID(msg->header.msgh_remote_port)) ||
        msg->audit.msgh_trailer_size < sizeof(msg->audit) ||
        (pid_t)msg->audit.msgh_audit.val[5] != pid) {
        mach_msg_destroy(&msg->header);
        return KERN_INVALID_ARGUMENT;
    }
    return KERN_SUCCESS;
}

// a successful receive may consume only a fraction of its requested wait.
// keep a single deadline for both exchanges, including sends.
static inline unsigned remaining_ms(uint64_t deadline, unsigned cap) {
    uint64_t now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    if (now >= deadline)
        return 0;
    uint64_t remaining = (deadline - now + 999999) / 1000000;
    return remaining < cap ? (unsigned)remaining : cap;
}
