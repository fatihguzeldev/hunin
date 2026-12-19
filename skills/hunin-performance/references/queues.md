# queues and backpressure

where does unfinished work accumulate? use hunin observations from the same window to reconcile one population of admitted items, including work already in service.

```text
outstanding at end = outstanding at start + admissions
                     - successes - terminal failures - cancellations - post-admission drops
```

count each exit once. track offers, pre-admission rejections and blocked producers separately. a caller can time out while an accepted job still owns a worker. follow that job until release. count [attempts](distributed.md) separately from logical jobs. resolve a mismatch in identities, window boundaries or missing exits before inferring growth.

## follow pressure across boundaries

step arrivals up, then return to the original rate. compare admissions, departures, occupancy, oldest age, time blocked on handoff and time to drain at each stage. include bytes when item sizes vary.

| observation | next test |
| --- | --- |
| depth stays at the limit | look upstream for rising producer waits, missed offers or dropped items. if adding slots only postpones the same stall, check [sustained capacity](throughput.md). |
| one old item survives while newer ones finish | compare service order with release order. check for [starvation](concurrency.md) if it never starts, or an earlier missing sequence number if it finished but cannot leave. |
| short bursts cause losses | hold mean demand fixed and spread the burst. test whether a bounded buffer absorbs it and drains before the next burst. check [input age at delivery](deadlines.md). |
| memory grows after arrivals stop | follow in-flight work through completion and cleanup. if all owners released their slots, inspect [retained memory](memory.md). |

## check what asynchronous progress means

moving checkpoint writes off a training thread can raise steps per second while recoverable progress falls behind. match each required generation to its bytes, [write completion](io.md), verified shards and recovery point. compare the oldest outstanding generation and peak retained bytes under a slower sink and a short burst.

cap in-flight generations and predict where the producer will wait. compare training progress through drain and the worst recovery gap. a successful final restore leaves earlier recovery points untested. coalescing is valid only if the contract permits skipping those generations.
