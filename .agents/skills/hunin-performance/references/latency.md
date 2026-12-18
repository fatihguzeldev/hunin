# critical paths and tails

which dependency kept this result from arriving earlier? in hunin find a slow instance and ordinary ones with comparable input, load and prior state. locate the initiating event and the first instant the consumer could use the result. a command can exit while its helper is still writing the output.

## work backward from the consumer

at each handoff, find what made progress possible and when execution actually resumed. follow operation and attempt identities across messages, workers and callbacks. a thread can run unrelated work while a task waits. adjacent timestamps alone cannot establish a dependency.

- for an all-input join, find the last required arrival. for a race or quorum, identify which valid replies satisfied it. check whether cancellation, timeout handling or cleanup delayed release.
- replace a parent's wait with the chain that explains it. count elapsed intervals once and leave gaps visible, including work already in flight at the start of observation. across clocks, use causal order and local durations until alignment error permits finer claims.
- estimate what advancing one branch could save. two build branches start together, finish at 24 and 21 ms, then link for 3 ms. halving the longer branch moves completion from 27 to 24 ms. recompute if this also frees a shared worker or changes I/O.

## split the first unexplained delay

suppose an editor receives suggestions at 8 ms. the callback queues at 9 ms and runs at 43 ms. replay with competing indexing deferred. if dispatch and visible suggestions both advance, check the cost to the next edit. if only dispatch advances, follow the remaining handoff. if only the helper's send time is known, locate receipt and enqueue first.

trace a ready callback through [scheduling](concurrency.md), a helper stalled on a full pipe through [the receiving side](io.md), and a gap between request and reply through [the matched attempt](distributed.md).

## explain the tail

count how often each dependency controls completion in slow and ordinary instances and compare its excess delay. a long stage common to both may explain little of the difference. compute percentiles from whole operations. stage percentiles can come from different instances. if timeouts remove slow results, keep those outcomes in the [comparison](comparisons.md) and state which tail remains unknown.
