# concurrency and scheduling

what prevented the next unit of work from running? in hunin follow one delayed operation across tasks, pools and threads. locate the event that made it eligible, then match enqueue, dequeue, first execution, suspension and resumption. a task can wait in a runtime queue while its worker runs other tasks.

## account for the delay

| evidence | distinction to test |
| --- | --- |
| eligible task waits for a slot | find the work occupying each eligible worker. if all workers synchronously await children queued to the same pool, check whether any can release a slot independently. more workers can merely move the exhaustion point. |
| thread leaves the CPU | match switch-out state, wakeup and next switch-in. a preempted runnable thread can resume without a wakeup. for runnable delay, inspect competing work, affinity, priority and quota throttling. |
| waiter wakes but acquires late | follow the same lock instance through request, acquisition, release and reacquisition. another contender may win while the waiter is runnable. for a condition wait, find the producer that changed the predicate. |
| CPU rises without progress | distinguish useful execution from polling, spins and failed retries. match [CPU attribution](cpu.md) to completed work and contention counts. |

suppose a waiter requests a lock at 2 ms, wakes at release at 5 ms, runs at 12 ms and acquires immediately. 7 of its 10 ms went to runnable delay. shortening the critical section alone may leave dispatch unchanged.

follow a lock holder into its own waits. a long hold can include [blocked I/O](io.md) or preemption. for priority inversion, establish that a high-priority task needed the lock while competing work kept its lower-priority holder from running.

## vary who competes

hold total useful work and its mix fixed. vary contenders, then compare hold time, acquisition delay, runnable delay and completions by worker. rising wait with steady holds suggests more callers serializing. longer holds call for evidence of what changed inside them. inspect the oldest waiter even if aggregate output improves.

to test false sharing between independent counters, separate their storage onto distinct cache lines while preserving update counts. expect the benefit to fade with a single writer. check actual layout and coherence traffic where observable. extra padding can change the working set too.

if delays move upstream to admission, follow [backpressure](queues.md). if a shorter wait leaves delivery unchanged, find the [remaining dependency](latency.md) before changing synchronization.
