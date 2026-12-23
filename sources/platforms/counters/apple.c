// Use the installed SDK's exact layout. Older systems still expose V4 totals.
#include <errno.h>
#include <libproc.h>
#include <sys/resource.h>

int hunin_rusage_v6(int pid, uint64_t fields[4]) {
#ifdef RUSAGE_INFO_V6
    struct rusage_info_v6 usage = {0};
    if (proc_pid_rusage(pid, RUSAGE_INFO_V6, (rusage_info_t *)&usage) != 0)
        return errno ? errno : EIO;
    fields[0] = usage.ri_cycles;
    fields[1] = usage.ri_instructions;
    fields[2] = usage.ri_pcycles;
    fields[3] = usage.ri_pinstructions;
    return 0;
#else
    return ENOTSUP;
#endif
}
