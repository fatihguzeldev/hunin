// A separate SDK reader checks the stopped target's exact kernel values.
#include <assert.h>
#include <libproc.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <unistd.h>
int main(int argc, char **argv) {
    if (argc == 2) {
#ifdef RUSAGE_INFO_V6
        struct rusage_info_v6 r = {0};
        if (!proc_pid_rusage(atoi(argv[1]), RUSAGE_INFO_V6, (rusage_info_t *)&r)) {
            printf("%llu %llu %llu %llu\n", r.ri_cycles, r.ri_instructions,
                   r.ri_pcycles, r.ri_pinstructions);
            return 0;
        }
#endif
        struct rusage_info_v4 old = {0};
        assert(!proc_pid_rusage(atoi(argv[1]), RUSAGE_INFO_V4, (rusage_info_t *)&old));
        printf("%llu %llu\n", old.ri_cycles, old.ri_instructions);
        return 0;
    }
    for (volatile uint32_t i = 0; i < 8000000; ++i) {}
    puts("ready");
    assert(!fflush(stdout));
    return getchar() != 'x';
}
