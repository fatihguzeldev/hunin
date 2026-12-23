// Keep the system's private union layout in the SDK header. Only copy
// numeric socket metadata. No kernel handles or target buffers cross the ABI.
#include <arpa/inet.h>
#include <errno.h>
#include <libproc.h>
#include <stdint.h>
#include <string.h>
#include <sys/proc_info.h>
#include <sys/socket.h>

struct hunin_socket {
    uint64_t generation;
    uint32_t queued_in, queued_out, limit_in, limit_out;
    int32_t protocol, family, tcp_state, error;
    uint16_t local_port, peer_port;
    uint8_t local[16], peer[16];
};

// IPv4 traffic on a dual-stack fd is stored without the mapped prefix.
// Leave an absent peer unspecified.
static void mapped_address(uint8_t dst[16], struct in_addr ip) {
    memset(dst, 0, 16);
    if (ip.s_addr != INADDR_ANY) {
        dst[10] = dst[11] = 0xff;
        memcpy(dst + 12, &ip, sizeof(ip));
    }
}

int hunin_read_socket(int pid, int fd, struct hunin_socket *out, size_t size) {
    if (size != sizeof(*out)) return -EINVAL;
    struct socket_fdinfo info = {0};
    int n = proc_pidfdinfo(pid, fd, PROC_PIDFDSOCKETINFO, &info, sizeof(info));
    if (n != sizeof(info)) return n <= 0 && errno ? -errno : -EIO;
    const struct socket_info *socket = &info.psi;
    if (socket->soi_family != AF_INET && socket->soi_family != AF_INET6) return 0;
    const struct in_sockinfo *ip;
    if (socket->soi_kind == SOCKINFO_TCP && socket->soi_protocol == IPPROTO_TCP) {
        ip = &socket->soi_proto.pri_tcp.tcpsi_ini;
        out->tcp_state = socket->soi_proto.pri_tcp.tcpsi_state;
    } else if (socket->soi_kind == SOCKINFO_IN && socket->soi_protocol == IPPROTO_UDP) {
        ip = &socket->soi_proto.pri_in;
        out->tcp_state = -1;
    } else {
        return 0;
    }
    out->protocol = socket->soi_protocol;
    out->family = socket->soi_family;
    out->generation = ip->insi_gencnt;
    out->local_port = ntohs((uint16_t)ip->insi_lport);
    out->peer_port = ntohs((uint16_t)ip->insi_fport);
    if (out->family == AF_INET) {
        memcpy(out->local, &ip->insi_laddr.ina_46.i46a_addr4, 4);
        memcpy(out->peer, &ip->insi_faddr.ina_46.i46a_addr4, 4);
    } else if (ip->insi_vflag == INI_IPV4) {
        mapped_address(out->local, ip->insi_laddr.ina_46.i46a_addr4);
        mapped_address(out->peer, ip->insi_faddr.ina_46.i46a_addr4);
    } else {
        memcpy(out->local, &ip->insi_laddr.ina_6, 16);
        memcpy(out->peer, &ip->insi_faddr.ina_6, 16);
    }
    out->queued_in = socket->soi_rcv.sbi_cc;
    out->queued_out = socket->soi_snd.sbi_cc;
    out->limit_in = socket->soi_rcv.sbi_hiwat;
    out->limit_out = socket->soi_snd.sbi_hiwat;
    out->error = socket->soi_error;
    return 1;
}
