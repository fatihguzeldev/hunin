# which results can be reused safely?

identify what makes two results interchangeable. include input version, configuration, tenant or permission scope and freshness where they affect validity. check which effects must still happen on a hit. define who can publish, invalidate and release the result. if a caller needs an up-to-date access check, reusing computed data must preserve that check.

## explain the misses

look in hunin for an ordered request sequence with key identity, version, size, lookup outcome, fill and eviction. use opaque identities when key contents are sensitive. keep the order and concurrency that determine whether reuse is possible. a frequency table loses the distance between uses.

vary capacity at fixed invalidation policy. then vary the update pattern at fixed capacity. separate first encounters, evictions, expiry, version changes and bypasses. if doubling capacity removes evictions yet recomputation persists, inspect invalidations and simultaneous fills. a benefit lost across [restarts](startup.md) depends on state that may never survive long enough.

## weight hits by avoided cost

suppose 95 requests would each use 0.05 ms of CPU and five would use 20 ms each. hits on all 95 cheap requests save at most 4.75 ms. a 0.1 ms lookup on every request costs 10 ms. at this 95% hit rate the cache adds at least 5.25 ms of CPU before inserts or eviction.

compare with reuse disabled on the same ordered mix. include key construction, validation, copying, fills, eviction and [retained bytes](memory.md). try an all-new sequence to expose overhead. compare completion time and slow misses by class. a limit on entries may still admit several oversized values.

## challenge publication and expiry

replay a changed input of the same size and verify the actual value against fresh computation. pause a fill for version 1, publish version 2 and let the old fill finish. check that later readers receive the required version and that stale work cannot overwrite the current entry.

send concurrent requests for one absent key in a controlled replay. count actual computations as well as lookup misses. if callers share a fill, interrupt one waiter and check the others, then fail the fill and check recovery. compare wait times for unrelated keys to catch serialization across the cache. keep the invalidation case and the observed reuse distribution with the decision in hunin.
