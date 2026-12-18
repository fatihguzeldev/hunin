# networking and distributed execution

which attempt satisfied the logical operation? recover the request and its attempts in hunin. match caller and peer by identity, including shard, destination, retries, hedges and cancellation. identify the success rule and the reply that released the caller. a timed-out attempt may still consume capacity or commit an effect.

## localize the interval

separate pool checkout, connection setup, request transmission, first response byte, body consumption and callback execution. on the peer, separate receive, queue, service and reply. compare local durations on each clock. rely on message order across hosts unless a clock mapping bounds the ordering error.

suppose the caller waits 80 ms and the matched peer spends 25 ms handling the request. if that interval lies entirely inside the wait and clock rates are comparable, 55 ms remain unexplained. proxies, local queues, transfer and resumption can all contribute. subtracting overlapping peer intervals can count the same time twice.

- compare fresh and reused connections at fixed payload and destination. if only checkout grows, inspect pool occupancy, release and [waiting callers](queues.md).
- replay an equivalent local reply with the same size, decoding and callback path. a disappearing stall implicates the bypassed stages collectively. if it persists after receipt, trace [local dispatch](concurrency.md).
- with one endpoint missing, retain the measured interval. identify the peer receipt or reply event needed to split it. arrival order at the recorder cannot match concurrent attempts.

## test fan-out and retries

for a slow all-shard query, compare shard placement and per-shard load across ordinary and slow requests. vary parallelism over the same required shards. if the same shard repeatedly arrives last, advance it in a controlled replay and check the [next required reply](latency.md). a slow reply after a quorum may have no effect on delivery.

compare attempts, bytes and residual work after cancellation per logical result. in a replay safe for duplicate effects, vary retry timing at fixed original demand. if fewer overlapping attempts reduce peer queue age and improve completion, test that policy under actual failures too. count lost successes and missed [deadlines](deadlines.md) before recommending it.
