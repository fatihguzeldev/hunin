// Read only the block driver's Statistics property. Do not open any media.
#include <CoreFoundation/CFNumber.h>
#include <IOKit/IOKitLib.h>
#include <IOKit/storage/IOBlockStorageDriver.h>
#include <stdint.h>

struct disk {
    uint64_t registry_id;
    uint64_t values[12];
    uint64_t valid;
};

static void snapshot(io_service_t driver, struct disk *out) {
    if (IORegistryEntryGetRegistryEntryID(driver, &out->registry_id) != KERN_SUCCESS) return;
    CFTypeRef stats = IORegistryEntryCreateCFProperty(
        driver, CFSTR(kIOBlockStorageDriverStatisticsKey), kCFAllocatorDefault, 0);
    if (!stats) return;
    if (CFGetTypeID(stats) == CFDictionaryGetTypeID()) {
        CFStringRef keys[] = {
            CFSTR(kIOBlockStorageDriverStatisticsBytesReadKey), CFSTR(kIOBlockStorageDriverStatisticsBytesWrittenKey),
            CFSTR(kIOBlockStorageDriverStatisticsReadsKey), CFSTR(kIOBlockStorageDriverStatisticsWritesKey),
            CFSTR(kIOBlockStorageDriverStatisticsReadErrorsKey), CFSTR(kIOBlockStorageDriverStatisticsWriteErrorsKey),
            CFSTR(kIOBlockStorageDriverStatisticsReadRetriesKey), CFSTR(kIOBlockStorageDriverStatisticsWriteRetriesKey),
            CFSTR(kIOBlockStorageDriverStatisticsTotalReadTimeKey), CFSTR(kIOBlockStorageDriverStatisticsTotalWriteTimeKey),
            CFSTR(kIOBlockStorageDriverStatisticsLatentReadTimeKey), CFSTR(kIOBlockStorageDriverStatisticsLatentWriteTimeKey)
        };
        for (size_t i = 0; i < sizeof(keys) / sizeof(keys[0]); i++) {
            CFTypeRef number = CFDictionaryGetValue(stats, keys[i]);
            int64_t value;
            if (number && CFGetTypeID(number) == CFNumberGetTypeID() && !CFNumberIsFloatType(number) &&
                CFNumberGetValue(number, kCFNumberSInt64Type, &value) && value >= 0) {
                out->values[i] = value;
                out->valid |= UINT64_C(1) << i;
            }
        }
    }
    CFRelease(stats);
}

size_t hunin_disks(struct disk *out, size_t capacity, int *partial) {
    io_iterator_t iterator;
    CFMutableDictionaryRef match = IOServiceMatching(kIOBlockStorageDriverClass);
    if (!match || IOServiceGetMatchingServices(MACH_PORT_NULL, match, &iterator) != KERN_SUCCESS) return 0;
    size_t count = 0;
    io_service_t service;
    while ((service = IOIteratorNext(iterator))) {
        if (count >= capacity) {
            IOObjectRelease(service);
            *partial = 1;
            break;
        }
        snapshot(service, &out[count++]);
        IOObjectRelease(service);
    }
    if (!IOIteratorIsValid(iterator)) *partial = 1;
    IOObjectRelease(iterator);
    return count;
}
