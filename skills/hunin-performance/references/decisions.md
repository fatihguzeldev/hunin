# what would settle the question?

use the section that matches the user's decision. carry the same outcome, constraints and hunin evidence across changes of direction. a review can stop with a finding. a verified measurement can be the whole deliverable.

## design

before code exists, estimate demand, service capacity, peak live state and the cost of failure. separate measured inputs from assumptions. look in hunin for a comparable operation and check [which premises transfer](history.md). show a range if the input mix is uncertain.

a training job writes 2 GiB every 10 seconds. keeping every checkpoint requires at least 204.8 MiB/s of useful output on average. at 160 MiB/s, each period leaves 448 MiB unfinished. more [buffer space](queues.md) buys time. skipping generations changes the recovery guarantee. check that requirement before considering coalescing.

rule out an infeasible design with the limiting bound. if the alternatives overlap, identify the input or [capacity test](throughput.md) that would change the choice.

## implementation

trace one affected operation through callers, cancellation and cleanup. compare how often each step runs, which progress it blocks and how many owners stay live together. preserve the requested behavior first.

adding a format to a shared export path can invoke an encoder on every preview. if preview consumes raw pixels, keep encoding on the save path and check cancellation without a save. if preview promises an exact byte count, deferral may break it. look in hunin for the distribution of identical frames and options before considering [reuse](caching.md). count actual encoder entries when the relationship between callbacks and encodes is unknown.

finish with the feature and relevant test. avoid a separate performance report when nothing material remains.

## review

establish reachability before raising a cost. name the trigger, changed bound, existing limits and affected outcome. compare the prior and new paths, including error handling. check project evidence for the triggering workload.

a loop that scans a fixed palette on save has a different impact from scanning a growing document on every edit. quantify [visits per session](work.md) from the diff when possible. if frequency determines severity, cite a relevant hunin observation or specify a check that would settle it. label a prediction as such. drop a concern when the actual caller or guard rules it out.

## investigation

recover the last comparable result and the first known failure. locate their earliest meaningful divergence using the same [workload](workloads.md). separate launch, sustained work, overload and recovery when timing changes across them. for a regression range, [isolate the transition](comparisons.md#isolate-a-regression).

follow the evidence. if calls doubled, test the [multiplier](work.md). if calls held steady and CPU doubled, check [cost per operation](cpu.md). if both held steady while completion slipped, reconstruct [what the consumer waited for](latency.md). prefer an observation on which the remaining explanations disagree. distinguish a plausible mechanism from one demonstrated by intervention.

## optimization

bound the recoverable cost before changing the code. eliminating 4 ms from a 100 ms serial job cannot save 20 ms with everything else fixed. near saturation, a small service-time change can affect many waiting items. test the [queue](queues.md) under the actual arrival pattern.

predict a mechanism change, a user-visible gain and a case where the gain should disappear. try one reversible intervention in scope. if the mechanism improves but the outcome holds, identify the remaining dependency. include setup, misses, invalidation, retained resources and shifted costs when measuring a usable implementation.

## validation

use the exact hunin trials or selections. check equivalent inputs, accepted outputs, conditions, units and coverage before deciding which comparisons are meaningful. inspect excluded or missing cases. choose [the statistic](comparisons.md#statistical-inference) for the user's goal. confirm the original outcome outside diagnostic collection when [observer effects](observer.md) could alter the decision.

judge the result against the required magnitude, uncertainty and guardrails. a throughput gain can still fail a latency or recovery requirement. name the narrower claim the evidence supports and the remaining risk if the verdict is inconclusive.

## maintenance

choose a guard that fails when the original mechanism returns. a bound on encoder calls during a gesture can catch excess work even on a fast host. keep a timing case when the promise itself concerns delivery. check both ordinary and boundary inputs and verify that the guard catches a known failure.

leave the reason, case, independent check and conditions for reconsideration [in hunin](history.md#leave-a-usable-decision). when a build or workload changes, recheck affected assumptions before reusing the guard. confirm any recurring execution separately from saving a reusable method.
