// An independent Mach view taken by the disposable process itself.
#include <assert.h>
#include <fcntl.h>
#include <mach/mach.h>
#include <stdio.h>
#include <sys/mman.h>
#include <unistd.h>

#define MIB (1024 * 1024)

static void snapshot(int stage, void *private, void *shared) {
    task_vm_info_data_t vm = {0};
    mach_msg_type_number_t n = TASK_VM_INFO_COUNT;
    assert(task_info(mach_task_self(), TASK_VM_INFO, (task_info_t)&vm, &n) == KERN_SUCCESS);
    assert(n >= TASK_VM_INFO_REV3_COUNT);
    task_events_info_data_t events = {0};
    n = TASK_EVENTS_INFO_COUNT;
    assert(task_info(mach_task_self(), TASK_EVENTS_INFO, (task_info_t)&events, &n) == KERN_SUCCESS);
    FILE *out = fopen("snapshot.tmp", "w");
    assert(out);
    fprintf(out, "%llu %llu %llu %lld %u %u %llu %llu\n", vm.virtual_size,
            vm.resident_size, vm.phys_footprint, vm.ledger_phys_footprint_peak,
            events.faults, vm.page_size, (unsigned long long)private, (unsigned long long)shared);
    assert(fclose(out) == 0);
    char path[16];
    snprintf(path, sizeof(path), "stage%d", stage);
    assert(rename("snapshot.tmp", path) == 0);
    snprintf(path, sizeof(path), "next%d", stage);
    for (int i = 0; i < 3000 && access(path, F_OK) != 0; i++) usleep(1000);
    assert(access(path, F_OK) == 0);
}

int main(void) {
    snapshot(0, NULL, NULL);
    char *private = mmap(NULL, 64 * MIB, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    assert(private != MAP_FAILED);
    snapshot(1, private, NULL);
    for (int i = 0; i < 16 * MIB; i += getpagesize()) private[i] = 1;
    int fd = open("shared", O_RDWR);
    assert(fd >= 0);
    char *shared = mmap(NULL, 8 * MIB, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    assert(shared != MAP_FAILED);
    close(fd);
    for (int i = 0; i < 4 * MIB; i += getpagesize()) shared[i] = 2;
    snapshot(2, private, shared);
    assert(munmap(private, 64 * MIB) == 0 && munmap(shared, 8 * MIB) == 0);
    snapshot(3, NULL, NULL);
    return 0;
}
