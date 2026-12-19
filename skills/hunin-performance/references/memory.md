# which memory limit matters?

match the hunin evidence to the failure. for a worker killed under a group limit, look for the group's usage, peak and limit events, including siblings and charged file cache. for a [missed frame](deadlines.md), align pauses, faults and reclaim with that frame. a slow scan can allocate nothing and still saturate a memory channel.

## what survives a cycle?

compare the same process over repeated cycles such as opening, editing and closing a project. mark outstanding work at close and measure again after drain. match input size, concurrency, cache state and collection phase. if growth vanishes during drain, follow the [unfinished work](throughput.md). forced collection, heap snapshots and allocator purges can change pauses and peaks. keep their effects separate from ordinary behavior.

| observation | discriminating check |
| --- | --- |
| high allocation rate | compare bytes and object count per result as well as per second. faster throughput alone can raise the rate. |
| live bytes grow across comparable collections | group survivors by creation cycle and follow retaining paths. repeat identical keys, then rotate through new keys of equal size. growth confined to new keys suggests a [cache or index](caching.md). |
| native outstanding bytes grow | match allocations to releases across ownership transfers, cancellation and failure. check reference counts, arenas and external buffers. a lost allocation may have no reachable owner. |
| live bytes fall but residency stays high | separate anonymous and file-backed pages and check which are shared. inspect stacks, generated code and pools outside the managed heap. compare allocator bytes in use with active and resident pages. |

a leak claim needs a lifetime violation. if a listener retains a closed project, test whether unsubscribing at close releases that generation while active projects keep receiving events. a small view can pin its entire backing store. test copying just the view when ownership changes.

repeat the same batch after drain. a high plateau with no new mappings supports reuse. if purging lowers residency, check faults and latency on the next batch. if a few long-lived objects keep many otherwise empty pages active, try grouping allocations by lifetime.

## did garbage collection delay progress?

a converter allocating 8 GiB across 1,024 images allocates 8 MiB per image even if live memory returns to 90 MiB after each batch. rank temporary buffers by allocated bytes. separate concurrent collector CPU, application threads assisting collection and pauses that interrupt required work. check survivor volume and promotion when later collections grow more expensive.

try bounded buffer reuse. predict a drop in allocations and check whether collection work and completion time follow. an oversized image followed by small ones can expose an idle buffer retained by every worker.

## what overlaps at the peak?

four decoders each holding a 64 MiB input and a 192 MiB output can overlap by 1 GiB before scratch space. draw the lifetimes. reduce concurrency or stream tiles and check the predicted overlap, throughput and output at tile boundaries.

distinguish reserved address space, committed memory and resident pages. adding worker RSS can count shared pages repeatedly. proportional set size apportions shared pages where available. individual peaks may happen at different times. seek simultaneous readings or a group peak in hunin. a maximum from periodic samples only bounds the true peak from below.

## is the limit traffic or dependency latency?

measure bytes crossing the suspected memory level per output. compare against sustained bandwidth for the same access pattern, worker count and placement. at 0.5 operations per byte of DRAM traffic and 60 GB/s sustained, the estimated ceiling is 30 billion operations/s. near it, try fusing passes or reusing tiles and check whether traffic falls. far below it, interleave independent pointer chains at equal total work. higher throughput with similar bytes per result suggests that dependent loads previously left bandwidth idle.
