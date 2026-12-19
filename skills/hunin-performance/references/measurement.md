# measurement design

suppose preview should never encode a document. one verified encoder call caused by a preview disproves the claim. a profile with no matching samples leaves it open. to establish zero for one gesture, cover every path from that gesture into the encoder, including deferred work through cancellation or drain.

look in hunin for the operation, [workload](workloads.md) and methods that could settle the question. describe the population, boundary, unit and acceptable error in terms the connected project supports.

| question | what to require |
| --- | --- |
| how much per correct result? | cost and results over the same work. include retry cost and count each correct result once. |
| exactly how many? | an exhaustive total or one record per occurrence with verified coverage. require explicit zero or a completed empty traversal for absence. |
| what existed at this point? | the instance, reading definition and acquisition window. a sampled maximum can miss a peak. |
| how much changed? | ordered endpoints for the same instance. distinguish net change in a gauge from increments of a counter. check resets and wraparound. |
| how long did it take? | paired start and finish for that operation on compatible clocks. check setup, waits and drain against the intended boundary. |
| where did the cost go? | the [profile's basis](cpu.md), weights, grouping, denominator, covered workers and unresolved share. |
| which events happened first? | identities, sequence guarantees and gaps. buffered publication can reorder events from different workers. |
| did two operations overlap? | both intervals on a shared timeline with combined uncertainty smaller than the apparent overlap. durations alone leave placement open. |
| what did the application produce? | a [structured result](instrumentation.md#custom-schemas) when membership or relationships matter, plus an independent check. |

## automatic collection

open a known method and case directly. otherwise ask hunin what fits the target and purpose. if suggestions fall short, inspect the project catalog and the live explanation of missing guarantees.

- **preserve the incident.** use retained evidence when it suffices. for a running target, verify the instance, workers and observation window. relaunching can lose the state that caused a stall. for a new launch, check executable, inputs, environment, topology and completion signal.
- **check joint coverage.** ask about related observations together. two suitable sources may require separate invocations. even in one run, linking a sample to a gesture needs a shared identity or verified isolation. separate trials can compare populations but cannot reconstruct one gesture.
- **verify readiness separately.** a method may promise the right evidence yet lack a local binding or permission. resolve the specific prerequisite or find [another source](instrumentation.md) that meets the same need.

choose the least [disruptive](observer.md) adequate method. after an authorized run, reopen the relevant sources in hunin. check actual target, phase, sampling basis, resolution, gaps, completion and output. resolve namesakes by build and call path. if the source only covered the main thread, preserve that finding and identify the missing worker.

for a measurement request, finish with the behavior demonstrated on known cases and its limits. distinguish a design, a verified probe, a method saved in hunin and an executable binding on this host.
