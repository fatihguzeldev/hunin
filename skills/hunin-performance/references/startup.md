# when does the user pay for initialization?

find the real launch and the first useful result in hunin. check where observation began. a probe installed at application entry can miss loader work. a harness that calls an already imported module can miss initialization entirely. distinguish time the user waits from time spent preparing or exporting a recording.

## test the readiness signal

suppose a client sends a request as soon as a service announces readiness. the service starts in 300 ms and answers in 30 ms. after deferring index loading, it signals readiness at 120 ms and answers in 230 ms. the first correct response moved from 330 to 350 ms. trace the [dependencies](latency.md) from launch through the response. if clients arrive independently, replay their actual schedule. idle time before the first request may hide background work.

look for discovery, reads, initialization, compilation and data preparation on that path. check what repeats per launch, worker, connection or input shape. correlate each initialization with its owner. starting more workers can multiply a cost previously paid once.

## find which state matters

cross fresh and reused processes with [controlled private state](workloads.md). try a new input of comparable complexity in the reused process. keep the reset procedure and any inherited file residency or shared services with the trial in hunin. never clear shared caches just to manufacture a cold case.

- if a fresh process benefits from a populated index, verify reads and avoided construction. check [reuse after a version change](caching.md).
- if only a reused process benefits, inspect loaded modules, live connections and generated code. compare a newly created worker in that process with an existing worker to locate the lifetime.
- if a rare input shape brings the slowdown back, replay the transition after warming with the real mix. count compilation, tier changes, deoptimizations and slow-path entries. one recompilation followed by recovery differs from a fallback on every occurrence. disabling the entire JIT changes too many paths to isolate one failed specialization.

## does the workload run long enough?

inspect cost by iteration across independent launches. keep recurring stalls, invalidations and drift visible. if no stable phase appears, describe the measured interval. selecting the fastest suffix can discard most of a short session.

an extra 60 ms of preparation saving 2 ms per subsequent operation breaks even at 30 operations if the costs are serial and the saving persists. compare that threshold with observed session lengths. include shutdown and delayed cleanup when users wait for them. check the first interaction separately even if the full session improves.
