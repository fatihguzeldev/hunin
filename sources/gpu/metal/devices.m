// Passive observer-side enumeration. Never create a command queue,
// command buffer, counter sample buffer, pipeline, or profiler session.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

size_t hunin_metal_devices(unsigned char *out, size_t capacity) {
    @autoreleasepool {
        NSMutableArray *devices = [NSMutableArray array];
        for (id<MTLDevice> gpu in MTLCopyAllDevices()) {
            NSMutableArray *sets = [NSMutableArray array];
            NSArray *counterSets = gpu.counterSets;
            for (id<MTLCounterSet> set in counterSets) {
                NSMutableArray *names = [NSMutableArray array];
                for (id<MTLCounter> counter in set.counters) [names addObject:counter.name];
                [sets addObject:@{@"name":set.name, @"counters":names}];
            }
            NSMutableArray *families = [NSMutableArray array];
            for (NSUInteger i = 1; i <= 11; i++) {
                // Apple GPU family raw values are 1001 through 1011.
                if ([gpu supportsFamily:(MTLGPUFamily)(1000 + i)]) [families addObject:@(i)];
            }
            NSBundle *bundle = [NSBundle bundleForClass:[gpu class]];
            MTLSize limit = gpu.maxThreadsPerThreadgroup;
            NSMutableDictionary *properties = [@{
                @"registry_id":@(gpu.registryID), @"device":gpu.name,
                @"apple_families":families, @"available_counter_sets":sets,
                @"counter_sets_reported":@((BOOL)(counterSets != nil)),
                @"stage_sampling":@([gpu supportsCounterSampling:MTLCounterSamplingPointAtStageBoundary]),
                @"draw_sampling":@([gpu supportsCounterSampling:MTLCounterSamplingPointAtDrawBoundary]),
                @"tile_sampling":@([gpu supportsCounterSampling:MTLCounterSamplingPointAtTileDispatchBoundary]),
                @"blit_sampling":@([gpu supportsCounterSampling:MTLCounterSamplingPointAtBlitBoundary]),
                @"dispatch_sampling":@([gpu supportsCounterSampling:MTLCounterSamplingPointAtDispatchBoundary]),
                @"unified_memory":@(gpu.hasUnifiedMemory),
                @"max_threadgroup_bytes":@(gpu.maxThreadgroupMemoryLength),
                @"max_threads_per_threadgroup":@[@(limit.width),@(limit.height),@(limit.depth)],
                @"max_buffer_bytes":@(gpu.maxBufferLength),
                @"recommended_working_set_bytes":@(gpu.recommendedMaxWorkingSetSize)
            } mutableCopy];
            properties[@"implementation_bundle"] = bundle.bundleIdentifier;
            properties[@"implementation_version"] = [bundle objectForInfoDictionaryKey:@"CFBundleVersion"];
#if __MAC_OS_X_VERSION_MAX_ALLOWED >= 140000
            if (@available(macOS 14.0,*)) properties[@"architecture"] = gpu.architecture.name;
#endif
            [devices addObject:properties];
        }
        NSData *json = [NSJSONSerialization dataWithJSONObject:devices options:0 error:NULL];
        if (!json || json.length > capacity) return 0;
        [json getBytes:out length:json.length];
        return json.length;
    }
}
