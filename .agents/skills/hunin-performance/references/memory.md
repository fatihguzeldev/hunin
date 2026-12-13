# separate allocation, retention, footprint and traffic

choose the boundary that experiences the failure. for a worker killed under a group limit, read the group's usage, peak and limit events, including sibling workers and charged file cache where applicable. for a frame stall, align pauses, faults and reclaim with the missed frame. for slow scans, measure bytes crossing the suspected memory level per result.

## compare equivalent points in the lifetime

mark the start, peak and end of a repeatable cycle such as opening, editing and closing a project. record pending work and cache state at the natural end of each cycle. measure again after draining to separate a growing backlog from memory that survives completed work. compare the first cycle with later cycles in the same process. keep collection phase, input size and concurrency comparable. a forced collection or allocator purge is a separate diagnostic experiment. snapshots can extend pauses and change the peak.

| observation | next distinction |
| --- | --- |
| cumulative allocated bytes grow rapidly | measure allocated bytes and object count per result as well as per second. distinguish higher throughput from extra temporary objects. |
| live bytes grow after equivalent collections | identify surviving cohorts by creation cycle. follow references to the owner that keeps them reachable. |
| native outstanding bytes grow | pair allocations with releases across success, failure and cancellation. check ownership transfers, reference counts, arenas and external buffers. |
| live bytes fall but resident memory stays high | split private anonymous pages, shared and file mappings. compare allocator bytes in use with active and resident pages. check stacks, JIT code and pools outside the managed heap. |

separate address space reserved, storage committed and pages resident. adding worker RSS can count shared pages repeatedly. proportional set size apportions shared pages where available. summing individual high-water marks also combines peaks that may occur at different times. use simultaneous measurements or a group peak for capacity decisions.

if resident pages stay high, repeat the same batch. flat residency with no new mappings supports reuse. if purging free pages lowers residency, check the cost of refaulting on the next batch. if active pages stay large relative to live allocations, look for long-lived objects scattered through otherwise empty pages. test grouping allocations by lifetime before changing allocators.

## churn or retention?

suppose a converter allocates 8 GiB over 1,024 images and returns to 90 MiB live after every batch. that is 8 MiB allocated per image. rank sites by allocated bytes to find temporary buffers. check collector CPU per image, application time spent assisting collection, and pauses on the critical path separately. if reuse cuts allocation but increases the idle footprint by one large buffer per worker, test a bounded pool against both sustained load and a single oversized image followed by small ones.

for suspected retention, replay identical keys, then rotate through new keys with the same sizes and request count. growth confined to new keys suggests a cache or index. exceed its intended byte budget in a controlled run and check eviction, hit rate, recomputation and whether evicted values become collectible. a limit on entries can still admit a few huge values.

if closing the same project repeatedly leaves another generation alive, inspect a retaining path from a root such as a listener registry. a tiny view may pin a whole backing buffer. test releasing the subscription or copying the small slice at the ownership boundary. confirm the old generation disappears and active projects still work. for native code, check for lost allocations even when no root reaches them. a leak claim needs evidence of a lifetime violation.

## peak or bandwidth?

four concurrent decoders each holding a 64 MiB input and a 192 MiB output can overlap by 1 GiB before scratch space. draw the lifetimes. reduce concurrency or stream tiles and predict which allocations stop overlapping. verify the peak, throughput and output, including tile boundaries. a coarse sampling interval can miss the overlap entirely.

an allocation-free kernel can repeatedly move the same data. compare measured traffic per output and achieved bandwidth with a sustained baseline for the same memory level, access pattern, worker count and placement. at 0.5 operations per byte of DRAM traffic and 60 GB/s sustained, the implied ceiling is about 30 billion operations/s. near that ceiling, test fusing passes or reusing tiles. far below it, try independent access streams at equal total work to expose dependency latency. a pointer chain can stall a core while leaving most bandwidth idle.
