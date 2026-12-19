# deadlines and pacing

which delivery opportunity did the consumer miss? recover the intended schedule in hunin across the last on-time item, first miss and recovery. use the consumer's clock and policy. an unchanged average output rate can hide a repeated frame, an audio underrun or a stale control input.

## reconstruct lost slack

link each scheduled opportunity to its input timestamp, sequence, release, actual start, readiness, acceptance cutoff and actual consumption. track replacements, skips and fallback. preserve opportunities during stalls even if the producer emitted nothing. if the schedule itself is missing, qualify the miss count.

compute `slack = cutoff - ready` where ready means available to the sink. compare that margin with clock alignment error. split the loss between late release, [dispatch delay](concurrency.md), extra execution, [dependencies](latency.md) and handoff. check for a moving cutoff too.

a display presents every 10 ms and latches 1 ms earlier. a frame ready at 18.8 ms can make the 20 ms presentation. one ready at 19.2 ms misses the latch and may wait until 30 ms. confirm actual presentation, compositing and replacement policy. if clock uncertainty spans the cutoff, leave the ordering open. follow [device work](gpu.md) only when linked to this frame.

## distinguish a shortfall from a late refill

at 48,000 samples/s per channel, 240 playable samples per channel buy 5 ms. a 7 ms refill gap leaves a 2 ms deficit if consumption continues and no other data arrives. reconcile samples available, added and consumed with the device's underrun count. even a short callback can start too late.

reduce one suspected delay in replay and predict which items cross the cutoff. vary [buffer depth](queues.md) separately. deeper buffering can cover jitter while increasing input age at actual consumption. check both against the contract.

report misses per scheduled opportunity, longest streak, recovery time and affected sessions. for rare glitches check event loss around the stall and compare against normal operation with tracing off. a percentile over completed work can hide every drop.
