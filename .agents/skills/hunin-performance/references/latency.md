# latency and the critical path

use this when one operation finishes late. pick a slow instance and a typical one with comparable inputs and load. mark the initiating event and the first instant the result is usable. for a shell command that launches a helper, process exit and a readable output file can be different events.

## work backward from completion

ask what had to happen immediately before each step could start. follow the result, wakeup, message, lock release or worker slot that allowed progress. carry operation and attempt IDs across handoffs. a thread may run many tasks while one task is suspended. a reused thread ID or two adjacent timestamps give weak evidence of a dependency.

- at a join, find the last required arrival. for a race or quorum, identify which results satisfied it and whether cleanup delayed delivery. mark any delay from readiness to actual execution separately.
- count each elapsed interval once. replace a parent's wait with the chain that explains it. leave gaps visible. summing CPU time across workers, nested spans or stage p99s cannot recover an operation's latency.
- use a monotonic clock within one clock domain. across hosts, use message order and local durations until clock alignment and uncertainty support finer claims. identify missing events and work already in flight when tracing began.

say two build branches start together, finish at 24 and 21 ms, then link for 3 ms. halving the longer branch saves only 3 ms overall, from 27 to 24 ms, if the rest stays fixed. the shorter branch now controls the join. recompute the path if the change also frees a shared worker or shifts I/O.

## resolve the unexplained interval

trace the smallest missing transition. distinguish the logical task from the thread executing it.

| observation | evidence to seek |
| --- | --- |
| submitted, waiting for a worker | timestamp eligibility, enqueue, dequeue and start. check priority, pool occupancy and which previous item freed a slot. |
| thread off CPU | match switch-out state, wakeup and next switch-in. separate blocked time from runnable delay. a preempted runnable thread can resume without a wakeup. check competing runnable work, affinity and quota throttling. |
| waiting for synchronization | identify the lock instance, holder and hold interval, or the producer that satisfies a condition. follow the holder into its own waits. distinguish spinning on CPU, sleeping, waking and reacquiring. |
| async operation pending | mark submission, dependency completion, callback enqueue and callback start. inspect work occupying the event loop after readiness. subtracting process CPU from elapsed time cannot identify this delay. |
| parent waiting for a child | follow spawn, pipe traffic, exit and collection of the result. if the child stalls writing a full pipe, check when the parent drains it. |
| storage request outstanding | match submission, dispatch, device completion and consumer wakeup. verify that the read reached the device. a cache hit may still wait for a page lock. |
| waiting on a remote call | split connection setup, transfer, peer handling, retries and backoff where observed. a socket read alone leaves the peer and transport unresolved. |

## test which dependency matters

suppose an editor's helper returns a completion list at 8 ms, the callback queues at 9 ms and runs at 43 ms. replay the same input while moving a competing indexing task out of that window. if dispatch advances and visible suggestions advance with it, check whether deferred indexing now delays the next edit. if the callback advances alone, follow the next dependency. if only the helper's send time is known, first observe receipt and enqueue.

for a suspected remote delay, replay a recorded reply locally with the same size, decoding and callback path. if the stall disappears, the bypassed stages merit investigation. distinguishing peer execution from transport still takes evidence on both sides.

repeat across slow instances. count how often the same dependency controls completion and how much of the excess delay it explains. when a trace ends at an opaque boundary, report the measured interval and the next event needed to split it.
