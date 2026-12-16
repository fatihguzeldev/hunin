#include "channel.h"
#include <mach/mach_time.h>
#include <mach/mach_vm.h>
#include <string.h>

mach_port_t hunin_listen(char *name) {
    mach_port_t server = inbox();
    if (!server) return 0;
    int kr = mach_port_insert_right(mach_task_self(),server,server,MACH_MSG_TYPE_MAKE_SEND);
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    if (!kr) kr = bootstrap_register(bootstrap_port,name,server);
#pragma clang diagnostic pop
    mach_port_deallocate(mach_task_self(), server);
    if (!kr) return server;
    mach_port_mod_refs(mach_task_self(), server, MACH_PORT_RIGHT_RECEIVE, -1);
    return 0;
}

int hunin_accept(mach_port_t server, pid_t child, uint64_t *base, uint8_t *uuid, mach_port_t *task) {
    Message msg = {0};
    int kr = receive_from(&msg,HELLO,server,child,500);
    if (kr) return kr;
    mach_port_t reply = msg.header.msgh_remote_port;
    mach_port_t private = inbox();
    if (!private) kr = KERN_RESOURCE_SHORTAGE;
    if (!kr) kr = post(&msg,ACCEPT,reply,private,MACH_MSG_TYPE_MAKE_SEND);
    if (!kr) kr = receive_from(&msg,IMAGE,private,child,500);
    if (!kr) {
        *base = msg.base;
        memcpy(uuid,msg.uuid,16);
        *task = msg.header.msgh_remote_port;
        post(&msg, READY, reply, MACH_PORT_NULL, 0);
    }
    if (private) mach_port_mod_refs(mach_task_self(), private, MACH_PORT_RIGHT_RECEIVE, -1);
    if (reply) mach_port_deallocate(mach_task_self(),reply);
    return kr;
}
