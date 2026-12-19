# GPU and accelerators

did this item's device work delay the consumer? open the linked submission, device and delivery evidence in hunin. match item, batch, stream, device context and synchronization point. identify earlier work already in flight and dependencies across streams. a long host fence wait can include work from several items.

## locate the first late boundary

compare ordinary and late items from input availability through host submission, device start, transfers, execution, completion signal and consumption. preserve overlap across compute and copy engines. kernel durations alone cannot locate an item in that sequence. bound host and device clock alignment error before ordering close events.

suppose a frame enters a single queue at 4 ms. earlier work runs until 11 ms, then this frame runs for 3 ms. meeting a 12 ms cutoff by computation alone requires cutting at least 2 ms from those 3 ms, even with instant handoff. moving an earlier upload may save more if the frame can run independently.

| observation | discriminating test |
| --- | --- |
| device idle before submission | follow [producer dependencies](latency.md). check whether input preparation, a buffer still in use or late host dispatch delayed submission. |
| submitted early, started late | inspect prior commands and dependency signals. vary [in-flight depth](queues.md) with the same work. if queue residence falls but idle gaps grow, compare throughput too. |
| transfer finishes late | vary [bytes moved](io.md) at fixed computation, for example by reusing an unchanged resident input. verify the transfer actually disappeared and whether it overlapped useful execution. |
| device finished before cutoff | locate signal delivery, [consumer wakeup](concurrency.md) and actual acceptance. check [presentation policy](deadlines.md) before blaming execution. |

## test execution cost

for a late frame, reduce render resolution with simulation, scene, submission order and presentation policy fixed. check which passes got cheaper, whether the frame became ready earlier and whether it made the cutoff. unchanged readiness despite shorter passes suggests overlap or another required dependency. resolution can change memory traffic too. inspect transfers before attributing a gain to arithmetic. restore required quality for the final comparison.

forcing a wait after every kernel can remove the overlap being tested. compare queue depth, overlap and delivery with ordinary execution. if timing changes the schedule, a probe can still verify identities. a whole batch timed through drain can answer a [throughput](throughput.md) question while leaving a particular missed frame unexplained.
