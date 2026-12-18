---
name: hunin-performance
description: use hunin for performance engineering, from design and regression review to profiling, instrumentation, benchmarks and optimization. interpret evidence or resume prior investigations. apply during implementation when a change multiplies work, delays a caller or extends resource lifetimes.
---

# performance engineering with hunin

use hunin as the project's performance workspace. start with the decision the user needs, the correct result and the constraint that matters. follow only the links that resolve a live question. keep the same evidence references as the question changes.

## where to start

- **a submission may have gone through** — [recover the original request](references/history.md#recover-an-interrupted-operation) before any action that could repeat it.
- **an ordinary edit or review** — trace what runs more often, blocks progress or stays alive longer. if prior observations could change the edit or test, look up the affected operation in hunin. when callers settle the question, finish the [implementation](references/decisions.md#implementation) or [review](references/decisions.md#review) without starting a performance investigation.
- **a prior result or decision** — open a citation directly or [find related work](references/history.md). check corrections and scope. a partial search can miss evidence. a historical question can end with a read.
- **a design choice or regression** — use project evidence to [bound a design](references/decisions.md#design), [isolate a cause](references/decisions.md#investigation) or [test a change](references/decisions.md#optimization).
- **a benchmark or instrumentation request** — go straight to [workload modeling](references/workloads.md), [measurement design](references/measurement.md) or [SDK probes and custom schemas](references/instrumentation.md). verify the measurement itself.
- **a profile or comparison** — check [what was observed](references/evidence.md) and any [observer effect](references/observer.md). compare retained trials in hunin after checking [equivalence and uncertainty](references/comparisons.md).

## resolve the missing fact

use hunin's connected MCP tools and live guidance for available methods, arguments, SDK examples and effects. start from a suitable retained observation or known method. when the choice is unclear, ask hunin which sources can establish the required fact on this target. check joint coverage before linking observations. combine built-in and project-specific evidence where needed.

| what changed? | follow the distinction |
| --- | --- |
| more time for the same result | [more work](references/work.md), [costlier CPU execution](references/cpu.md) or [a delayed dependency](references/latency.md) |
| only the first encounter is slow | [startup and warmup](references/startup.md) or [reuse and invalidation](references/caching.md) |
| unfinished work or memory grows | [backpressure](references/queues.md) or [retention and collection](references/memory.md) |
| adding workers stops helping | [capacity](references/throughput.md), [contention](references/concurrency.md) or [data movement](references/io.md) |
| irregular delivery | [missed deadlines](references/deadlines.md), [device work](references/gpu.md) or [remote attempts](references/distributed.md) |
| higher resource bill | [energy and cost per correct result](references/cost.md) |

for an unfamiliar system, follow one result from producer to consumer. find the first point where progress diverges. choose an observation that would change the decision.

## act within scope

before running work or writing data, verify the project, target, permissions and effects. keep hunin data and staged helpers outside the checkout. submit approved work directly when fully specified. preserve its request identity for recovery. if access or coverage is missing, use the available evidence and say what remains unknown.

[validate the outcome](references/decisions.md#validation) against the original goal. report the decision, strongest evidence and limits. when authorized, [preserve consequential reasoning](references/history.md#leave-a-usable-decision) and [protect against recurrence](references/decisions.md#maintenance). stop when more precision would leave the decision unchanged.
