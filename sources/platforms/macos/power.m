#import <Foundation/Foundation.h>

void hunin_power(int64_t *state, int64_t *low_power) {
    @autoreleasepool {
        NSProcessInfo *info = [NSProcessInfo processInfo];
        *state = info.thermalState;
        if (@available(macOS 12.0, *)) *low_power = info.lowPowerModeEnabled;
    }
}
