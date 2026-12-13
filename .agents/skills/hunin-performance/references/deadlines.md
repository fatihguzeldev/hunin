# why did this delivery miss its window?

a stream can deliver the right total output each second and still glitch. identify the consumer's clock and contract first. a display can repeat a previous frame, an audio device can run out of samples, and a controller can act on stale sensor data. record the fallback as well as the late work.

## reconstruct one miss

keep the intended schedule even when the producer stalls. for each item retain its sequence, input timestamp, release, actual start, ready time, deadline and actual consumption. link replacements to the item they displaced. where the sink has a latch or buffer cutoff, use the last instant it can accept the item for that delivery.

compute slack as `deadline - ready`. compare the last on-time item, first miss and recovery. split lost slack between a late start, extra execution, waiting for dependencies and downstream handoff. timestamps from different clocks need a mapping with error smaller than the distinction being made.

suppose a display presents every 10 ms and latches 1 ms earlier. a frame ready at 18.8 ms can make the 20 ms presentation. one ready at 19.2 ms misses the latch and may wait until 30 ms. that 0.4 ms difference can add a whole refresh interval. confirm the actual presentation and queue policy. variable refresh, replacement and compositing can change the result.

## which stage used the slack?

- **late release or dispatch.** compare the scheduled release with wakeup and first execution. inspect preemption, priority and the owner of a contended lock. if one thread waits on a lower priority holder, look for other work preventing the holder from running.
- **queued device work.** link host submission, device start and end, completion signal and presentation by item. a long fence wait can reflect earlier work in the queue. inspect the sequence already in flight. forcing a wait per kernel can destroy the overlap under investigation.
- **buffer depletion.** track the playable samples available at each callback, samples added and samples consumed. at 48,000 samples/s per channel, 240 queued samples per channel buy 5 ms. a 7 ms gap before a refill leaves a 2 ms deficit if consumption continues and no other data arrives. check the device's underrun counter. a short callback can still start too late.

## test without moving the problem

reduce one suspected cost in a replay and predict which items should cross the cutoff. for a suspected GPU bottleneck, lower rendering resolution at fixed simulation and scene complexity. check device duration, ready times and misses together. if device time falls while readiness barely changes, inspect CPU submission and dependencies. restore required quality for the final comparison.

try a bounded change in queued depth. more buffering may cover jitter while making controls feel slower. measure input age at actual consumption and report both effects. trace infrequent stalls with a bounded event buffer, check dropped events, and compare glitch rates with tracing off.

report misses per scheduled opportunity, longest consecutive streak, recovery time and affected sessions. include skipped or repeated items even when the producer reports only successful deliveries. a percentile over completed work alone can hide every dropped item.
