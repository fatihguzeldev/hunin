# what made each operation cost more CPU?

compare CPU time per correct result over the same phase and process tree in hunin. split user and kernel time. distinguish application workers, helpers and collection overhead where possible. two CPU seconds in one elapsed second represent two busy cores on average. to explain a late result, establish [which work it waited for](latency.md).

check [operation counts and mix](work.md) before attributing a change to slower code. if work left the main thread, follow the handoff to the worker or child. a main-thread profile loses sight of that cost.

## read the weight behind a hotspot

check what the profile in hunin weights, over which interval and eligible threads. wall-clock samples can include sleepers. a profile weighted by cache misses shows where those events were attributed. count calls at an operation boundary if frequency matters.

- inspect stacks behind the reported name. a leaf identifies the innermost recorded frame. callers can reveal the operation requesting the work. inclusive shares overlap. keep unresolved symbols, truncated stacks and lost samples visible. a native call can leave a wrapper looking expensive.
- for representative CPU-time samples covering the same population as the CPU clock, a share rising from 20% of 10 s to 30% of 5 s suggests a fall from 2 s to 1.5 s. applying a main-thread share to a total that includes other workers breaks that estimate.
- if a periodic sampler keeps landing on the same part of a frame, vary its interval or start offset. a short path can escape sampling completely. for a disputed rare call, bracket the call after argument evaluation and before output handling. align samples to those intervals on the same thread and clock. keep an untouched comparison in case the probe alters inlining or attribution.

## separate instruction count from execution rate

compare retired instructions, cycles and CPU time per operation on comparable cores. check event definitions, kernel filters, migration and the fraction of time each counter ran. if multiplexing could miss a short phase, observe fewer events together. cycles per instruction can rise even as a vectorized loop finishes sooner.

| pattern | test on the executed path |
| --- | --- |
| more instructions per operation | inspect optimized code for an extra copy, lost inlining, repeated checks or a scalar fallback. vary alignment or length across a vector boundary. check vector lanes used, remainder work and actual entries into each path. |
| more cycles with similar instructions | for a branch hypothesis, vary outcome order at fixed frequencies and contiguous access. verify the generated code branches. expect misses and cycles per result to move together while work and traffic hold. |
| slowdown above a working set size | keep access count fixed and vary layout or stride. see if the threshold moves with cache or address translation misses. distinguish [latency from bandwidth](memory.md) before adding prefetches. |
| cycles hold but CPU time rises | check what the cycle event counts. compare effective frequency, core placement and throttling over the affected phase. |
| extra CPU appears only with more workers | count retries and time spent spinning. reduce contenders at fixed work and check [useful throughput](throughput.md) alongside CPU. |

a hotspot confined to early iterations calls for a [warmup check](startup.md). for an unexpected speedup, vary inputs at runtime, consume the full result and check optimized code for folded or hoisted work. report any CPU savings separately if the target outcome holds steady.
