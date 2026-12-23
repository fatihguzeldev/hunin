// Link this object directly into the selected executable. No signal handler,
// remote task port or file containing stack memory is needed.
#include <fcntl.h>
#include <mach/mach.h>
#include <mach/mach_vm.h>
#include <mach-o/dyld.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#include "../arm.h"

__attribute__((used, section("__TEXT,__hunin_unwind")))
static const char version[] = "hunin-unwind-v1";

enum { REQUEST = 1, READY = 2, STOP = 3, IMAGES = 1024, THREADS = 64 };
struct image {
    uint8_t uuid[16];
    uint64_t base;
};
struct record {
    uint64_t tid, pc, sp, fp, lr, length, run_state;
    uint8_t stack[65536];
};
struct channel {
    _Atomic uint64_t state;
    uint64_t pid, generation, images, threads, unavailable, overflow, error;
    struct image image[IMAGES];
    struct record thread[THREADS];
};
_Static_assert(sizeof(struct channel) == 64 + 24 * IMAGES + (56 + 65536) * THREADS, "wire size");

// Serialize dyld notifications, never enumerate unloaded images by index.
// No loader or mutex operations while another thread is suspended.
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static struct image loaded[IMAGES];
static uint64_t generation, count, overflow;

static void add_image(const struct mach_header *header, intptr_t slide) {
    (void)slide;
    pthread_mutex_lock(&lock);
    generation++;
    uint64_t previous = count;
    if (header->magic == MH_MAGIC_64 && count < IMAGES) {
        const uint8_t *p = (const uint8_t *)header + sizeof(struct mach_header_64);
        size_t left = header->sizeofcmds;
        for (uint32_t i = 0; i < header->ncmds && left >= sizeof(struct load_command); i++) {
            const struct load_command *cmd = (const void *)p;
            if (cmd->cmdsize < sizeof(*cmd) || cmd->cmdsize > left) break;
            if (cmd->cmd == LC_UUID && cmd->cmdsize >= sizeof(struct uuid_command)) {
                const struct uuid_command *id = (const void *)p;
                memcpy(loaded[count].uuid, id->uuid, 16);
                loaded[count++].base = (uintptr_t)header;
                break;
            }
            p += cmd->cmdsize;
            left -= cmd->cmdsize;
        }
    }
    if (count == previous) overflow++;
    pthread_mutex_unlock(&lock);
}

static void remove_image(const struct mach_header *header, intptr_t slide) {
    (void)slide;
    pthread_mutex_lock(&lock);
    generation++;
    for (size_t i = 0; i < count; i++) {
        if (loaded[i].base == (uintptr_t)header) {
            loaded[i] = loaded[--count];
            break;
        }
    }
    pthread_mutex_unlock(&lock);
}

static int capture(thread_t thread, struct record *out) {
    thread_identifier_info_data_t info;
    thread_basic_info_data_t basic;
    mach_msg_type_number_t n = THREAD_IDENTIFIER_INFO_COUNT;
    if (thread_info(thread, THREAD_IDENTIFIER_INFO, (thread_info_t)&info, &n)) return 0;
    n = THREAD_BASIC_INFO_COUNT;
    if (thread_info(thread, THREAD_BASIC_INFO, (thread_info_t)&basic, &n)) return 0;
    out->tid = info.thread_id;
    out->run_state = basic.run_state;
    out->length = 0;
    if (thread_suspend(thread)) return 0;

#if defined(__aarch64__)
    arm_thread_state64_t state;
    n = ARM_THREAD_STATE64_COUNT;
    if (!thread_get_state(thread, ARM_THREAD_STATE64, (thread_state_t)&state, &n)) {
        out->pc = arm_thread_state64_get_pc(state);
        out->fp = arm_thread_state64_get_fp(state);
        out->lr = arm_thread_state64_get_lr(state);
        out->sp = arm_thread_state64_get_sp(state);
#elif defined(__x86_64__)
    x86_thread_state64_t state;
    n = x86_THREAD_STATE64_COUNT;
    if (!thread_get_state(thread, x86_THREAD_STATE64, (thread_state_t)&state, &n)) {
        out->pc = state.__rip;
        out->fp = state.__rbp;
        out->lr = 0;
        out->sp = state.__rsp;
#else
#error Unsupported architecture
#endif
        // Never read through the stack's upper boundary into a neighboring mapping.
        mach_vm_address_t base = out->sp;
        mach_vm_size_t size = 0;
        vm_region_basic_info_data_64_t region;
        mach_port_t object = MACH_PORT_NULL;
        n = VM_REGION_BASIC_INFO_COUNT_64;
        if (!mach_vm_region(mach_task_self(), &base, &size, VM_REGION_BASIC_INFO_64,
                            (vm_region_info_t)&region, &n, &object)) {
            if (object != MACH_PORT_NULL) mach_port_deallocate(mach_task_self(), object);
            if (base <= out->sp && out->sp - base < size && (region.protection & VM_PROT_READ)) {
                mach_vm_size_t copied = 0;
                size -= out->sp - base;
                if (size > sizeof(out->stack)) size = sizeof(out->stack);
                if (!mach_vm_read_overwrite(mach_task_self(), out->sp, size,
                                            (uintptr_t)out->stack, &copied)) out->length = copied;
            }
        }
    }
    kern_return_t resumed = thread_resume(thread);
    if (resumed != KERN_SUCCESS) return -1;
    return out->pc && out->length;
}

static void sample(struct channel *data, thread_t self) {
    pthread_mutex_lock(&lock);
    data->generation = generation;
    data->images = count;
    data->overflow = overflow;
    memcpy(data->image, loaded, count * sizeof(*loaded));
    pthread_mutex_unlock(&lock);

    thread_act_array_t threads;
    mach_msg_type_number_t n;
    data->threads = data->unavailable = 0;
    data->error = task_threads(mach_task_self(), &threads, &n);
    if (data->error) return;
    for (size_t i = 0; i < n; i++) {
        if (threads[i] != self && atomic_load(&data->state) == REQUEST) {
            if (data->threads == THREADS) data->unavailable++;
            else {
                int ok = capture(threads[i], &data->thread[data->threads]);
                if (ok > 0) data->threads++;
                else data->unavailable++;
                if (ok < 0) data->error = KERN_FAILURE;
            }
        }
        mach_port_deallocate(mach_task_self(), threads[i]);
    }
    vm_deallocate(mach_task_self(), (uintptr_t)threads, n * sizeof(*threads));
    pthread_mutex_lock(&lock);
    if (generation != data->generation) data->generation = 0;
    pthread_mutex_unlock(&lock);
}

static void *worker(void *arg) {
    struct channel *data = arg;
    pid_t owner = getppid();
    thread_t self = mach_thread_self();
    while (getppid() == owner && owner != 1) {
        uint64_t state = atomic_load(&data->state);
        if (state == STOP) break;
        if (state == REQUEST) {
            sample(data, self);
            atomic_compare_exchange_strong(&data->state, &state, READY);
        }
        usleep(1000);
    }
    mach_port_deallocate(mach_task_self(), self);
    munmap(data, sizeof(*data));
    return NULL;
}

__attribute__((constructor))
static void arm(void) {
    const char *value = getenv("HUNIN_UNWIND_FD");
    if (!value) return;
    int fd = atoi(value);
    struct stat info;
    if (fd < 3 || fstat(fd, &info) || info.st_size < (off_t)sizeof(struct channel)) _exit(125);
    struct channel *data = mmap(NULL, sizeof(*data), PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    close(fd);
    unsetenv("HUNIN_UNWIND_FD");
    if (data == MAP_FAILED || minherit(data, sizeof(*data), VM_INHERIT_NONE)) _exit(125);
    data->pid = getpid();
    _dyld_register_func_for_add_image(add_image);
    _dyld_register_func_for_remove_image(remove_image);
    pthread_t thread;
    if (pthread_create(&thread, NULL, worker, data)) _exit(125);
    pthread_detach(thread);
    await_release("macos.unwind");
}
