# throughput and scaling

what rate of correct results can the system sustain within its limits? recover hunin trials with actual arrivals, admissions, useful completions, latency, losses, backlog and resource use over the same windows. count a retried item once on success. when sizes vary, split by class or report both items and useful bytes.

## bracket capacity

hold resources and the input mix fixed. step offered load up, then back down. check [the driver](workloads.md) against the intended schedule. a client waiting for replies can silently reduce demand during a stall.

report the highest tested rate meeting latency, loss and resource limits without accumulating work, and the next failing rate if observed. include recovery time. a burst can consume prefilled buffers or leave a [backlog](queues.md) that the next window must absorb.

vary resources separately with enough demand to expose the limit. for a fixed batch compare time through fill and drain on the same input. growing the batch with worker count tests whether constant work per worker still finishes on time. compare [cost per result](cost.md) alongside speedup.

## predict the limiting stage

divide available worker time per second by worker time consumed per final result. include repeat visits and combine demands on shared pools. estimate service demand with input available and output unblocked. check whether it changes under contention.

each image occupies one of two decoders for 4 ms and the sole encoder for 3 ms. their ceilings are 500 and about 333 images/s. at 400/s the encoder backlog grows by about 67/s. 200 extra slots buy about 3 seconds. another decoder should barely help.

increase only encoder capacity. at 400/s, doubling it should drain the backlog if no other limit intervenes. restore the setting to test reversibility. if output stays flat, follow workers blocked on output toward the sink and workers starved for input toward the producer.

- idle workers beside a growing queue suggest partition skew or ordering. compare the oldest work on each partition. replay a balanced assignment if ordering allows.
- if output falls with more workers, step back one level and compare [contention and runnable delay](concurrency.md). if the byte rate flattens, vary [transfer size and depth](io.md).
- if batching helps, test sparse arrivals, partial batches and the oldest item's latency. recheck that every class still gets correct results within budget.
