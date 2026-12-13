# explain a change in CPU cost

start with CPU time per correct result for the same phase and process tree. split user and kernel time, then separate the threads doing useful work from helpers, collectors and spinning workers. 2 CPU seconds in 1 wall second averages two cores. if the target is latency, establish which of those threads the result waited for.

## did the program do more work?

choose a logical operation upstream of the hot code. for a compiler, count visits to intermediate representation nodes per build, distinct nodes and passes to convergence. break visits down by node kind. a shift toward expensive nodes raises the average cost per visit even if every implementation stayed equally fast.

suppose an emulator replays the same input to the same state after a million guest instructions. the decoder uses 12 ms of CPU across 1,000 translations in one run and 24 ms across 3,000 in another. mean cost fell from 12 to 8 µs per translation. investigate why translation repeated. group by guest address, code generation and execution mode. count misses after writes separately from capacity evictions. if a larger translation cache cuts evictions but translations stay high, trace invalidations before changing the cache again. check execution after code changes as well as ordinary cache hits.

use counts from the operation boundary and time from the same scope. dividing whole-process CPU by translations gives a workload ratio that also includes execution. avoid counting nested intervals twice.

## what did the profile actually sample?

- identify the event, unit, weight, eligible threads and interval. a sampled stack records one observation. use a call counter for frequency. wall-clock samples can include sleepers. an event profile weighted by cache misses measures the distribution of those misses.
- a leaf identifies the innermost recorded frame. inspect callers to find who requested that work. inclusive shares overlap across frames. keep missing symbols, truncated stacks, lost events and excluded workers visible. an unresolved native call can leave its wrapper looking expensive.
- with representative CPU-time samples covering the same population as the CPU clock, a share rising from 20% of 10 s to 30% of 5 s suggests a fall from 2 s to 1.5 s. a main-thread profile cannot allocate a process-wide CPU total this way.
- split startup, compilation and steady execution using observed phase boundaries. if a periodic sampler repeatedly lands on the same part of a frame, vary the interval or start offset. check a disputed path with a counter or independent trace. zero hits leave short or ineligible paths unresolved.

when a rarely called function dominates samples, distinguish a few slow calls from misleading attribution. time the calls with arguments already evaluated and output handling outside the interval. align those intervals with sample timestamps on the same thread and clock. if the apparent hotspot moves to the timing wrapper, inspect the exact instruction or inlined frame reported. keep an untouched recording for comparison. inserting a probe can change generated code.

## if operation counts hold, what got more expensive?

compare retired instructions per result, cycles per result and CPU time together on comparable cores. check event definitions, user and kernel filters and how long each counter ran. collect fewer events together if multiplexing could hide a short phase. if instructions and cycles per result hold steady while CPU time rises, check effective frequency, core migration and throttling in the same intervals. cycles per instruction alone can rise when vectorization removes instructions and finishes sooner.

| lead | discriminating experiment | follow the result |
| --- | --- | --- |
| more instructions | inspect optimized code for an extra copy, lost inlining, scalar fallback or repeated bounds checks. count entries into that path. | if only early iterations regress, align JIT compilation, tier changes and deoptimizations with the slow interval. keep startup in a cold CLI comparison. |
| more branch misses | vary outcome order at a fixed distribution on a contiguous input. verify that the generated code branches and the work per outcome holds. | if misses per result and cycles move together with stable data traffic, test a predictable fast path on the original mix. |
| slower memory access | sweep working set size with fixed access count, then vary stride or layout at fixed size. track cache and translation misses per result. | a size threshold that moves with layout suggests a locality problem. before adding prefetches, check whether bandwidth is already saturated. |

if a JIT specializes on one input shape, warm it with the real mixture and replay the transition to a rare shape. distinguish a single recompilation from repeated exits to a slower path by counting both per transition. disabling the JIT changes code generation across the program and cannot isolate one failed specialization.

for a surprising speedup, vary inputs at runtime, consume the full result and inspect the optimized loop for constant folding or hoisted work. if CPU savings leave the target unchanged, report the savings separately and reopen the latency or capacity question.
