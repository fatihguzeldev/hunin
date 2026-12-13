# throughput and scaling

use this when the question is how much useful work finishes under load. choose a unit the consumer accepts, such as verified archives per hour, samples processed per second or durable records per second. if item sizes vary, report both items and bytes or split by size. count a retried item once on success and track attempts separately.

## account for work

over the same window, count offered, admitted, rejected, completed, failed, cancelled and outstanding items. reconcile the population of admitted logical items.

```text
outstanding at end = outstanding at start + admissions
                     - successes - terminal failures - cancellations - post-admission drops
```

keep exits mutually exclusive. if a caller times out while work continues, track the two lifetimes separately. inspect buffer occupancy and oldest item age upstream as well. a bounded queue can stay flat while producers block or discard work.

## find the sustainable range

- sweep offered load in bounded steps with resources and workload mix fixed. record actual arrivals, useful completions, queue growth, tail latency, errors and resource cost per completion together. check that the producer can sustain the intended rate.
- bracket the highest tested rate that meets the target with bounded backlog and acceptable loss. a growing backlog invalidates a steady-state claim. return to lighter load and time recovery. include fill and drain in fixed-job completion time.
- separately vary the number of workers or in-flight items with enough work available. compare throughput and resource cost at each point. for a fixed batch compare elapsed times on the same input. increasing batch size with workers answers a different scaling question.

## locate the limit

for each stage, align arrivals, departures, busy time, time starved for input, time blocked on output and queue age. trace backpressure downstream from a blocked producer. trace starvation upstream from an idle consumer. inspect individual cores, workers and partitions when totals hide imbalance.

estimate each stage's ceiling by dividing available worker time per second by worker time consumed per final result, including repeat visits. measure service demand when the stage has input and can hand off output freely. if stages share workers, combine their demands before dividing.

suppose each image needs one of two decoder workers for 4 ms, then the sole encoder for 3 ms. with no other limits, the ceilings are 500 and about 333 images/s. feeding 400/s grows the encoder backlog by about 67/s until something blocks or drops. an extra 200 buffer slots buy about 3 seconds. adding a decoder should barely affect sustained output.

test this locally by increasing only encoder capacity if the budget permits. predict which queue should drain and where the next limit lies. restore the original setting to check reversibility. if the rate stays flat, inspect the sink, shared resource limits and per-image service demand under concurrency. report additional resources separately from efficiency gains.

## distinguish common plateaus

| pattern | discriminating test |
| --- | --- |
| more workers reduce output | step back one level and compare lock wait, spinning, runnable delay, retries and CPU time per completion. check whether one serialized section grows longer or simply attracts more waiters. |
| some workers idle while a queue grows | compare per-partition work and head item age. replay the same mix with a balanced assignment if ordering allows. check for a slow item holding back already finished results. |
| I/O rate flattens | vary outstanding depth at fixed transfer size, then size at fixed depth. compare operations/s, bytes/s, queue delay and completions. distinguish submission from device completion and consumer acknowledgment. |
| batching raises average output | measure batch fill time, oldest item latency, peak memory and final partial batches. test sparse arrivals too. preserve ordering, error handling and durability. if acknowledgment requires a successful flush, count only records covered by it. |

recheck the original load and the high end of the sweep. look for a faster headline rate purchased by starving one class, dropping difficult inputs or leaving the consumer with unfinished work.
