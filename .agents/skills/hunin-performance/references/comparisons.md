# what difference would change the decision?

for existing results, start with [statistical inference](#statistical-inference). for a new experiment, recover cases and methods in hunin. choose the primary outcome, meaningful threshold, guardrails, repetition unit and stopping rule before seeing candidate results. if selecting among alternatives, reserve fresh trials for confirmation.

## test the proposed cause

suppose an incremental indexer reparses unchanged modules. count parses by module and input identity. replay a valid prior parse result for unchanged inputs only. check the output, elapsed time to visible diagnostics and downstream waits. repeat with reuse disabled through the same path. an edit invalidating every module should lose the benefit.

if parses fall from 18 to 2 while diagnostics arrive just as late, inspect [what gates delivery](latency.md). if latency falls only when preparation is free, the experiment shows potential. test the [real cache](caching.md) including lookup, invalidation, retained memory and misses.

## isolate a regression

reproduce both endpoints with the same workload, build mode and environment. when a toolchain upgrade coincides with a source change, cross old and new source with both toolchains where compatible. a slowdown confined to one combination suggests an interaction. report inseparable changes together.

bisect only with a repeatable classifier and a plausible single transition. keep noisy, incompatible or unbuildable revisions in the unresolved range. if the effect disappears and returns, sample the history to isolate separate transitions. verify adjacent revisions. to test cause, reverse or reapply the suspected change in isolation where possible and check the predicted mechanism.

## design independent repetitions

for a noisy effect, run the baseline under both labels (A/A) through the actual harness. check setup, outputs, order effects and drift. test [observer effects](observer.md) separately. repeat where variation enters, across machines, builds, launches or iterations. a thousand iterations in one process share one launch.

pair baseline A and candidate B on the same input and host close in time. randomize and balance order across blocks. restore [private state](workloads.md#control-prior-state) when caches or queued work carry over. if whichever arm runs second wins, check for residual state.

verify that the authorized hunin trial plan preserves intended cases, order, controls and limits. give each deliberate repeat its own identity. resolve a lost acknowledgment against the original request. keep the planned stopping rule even if early results look decisive.

## statistical inference

reopen the exact trials in hunin. reconcile intended and actual conditions, output checks, coverage and pairing. show failures, unstarted cases, missing arms and exclusions with reasons. a missing control leaves equality unknown. verify what the reported comparison computes.

for a typical multiplicative change on equal work, take each independent pair of positive durations and compute `r = time_B / time_A`. summarize equally weighted pairs with `exp(mean(log(r)))`. a ratio of 0.8 means 20% less time or 1.25× speedup.

jobs taking 10 and 100 seconds under A take 5 and 110 under B. the geometric mean ratio is `sqrt(0.5 × 1.1) ≈ 0.742`. running both jobs in sequence takes `115 / 110 ≈ 1.045` times as long. for that batch compare totals. for a workload mix weight the time in each arm by the intended frequencies. show regressions within groups.

with enough independent, representative blocks, bootstrap the chosen statistic. sample as many whole blocks as observed with replacement, keeping paired arms together and preserving fixed workload strata. recompute the statistic per draw. the 2.5th and 97.5th percentiles give an approximate 95% interval. if adjacent blocks still move together, resample independent sessions or restrict the claim to observed runs. show raw pairs when evidence is sparse. more draws cannot recover missing independent observations.

for a pooled p99 recompute it from the intended population within each draw. averaging run p99s answers a different question. if 2% of requests remain unfinished at a common timeout, the full completion p99 is unresolved beyond the cutoff. report timeouts and failures separately. for [deadlines](deadlines.md), report the miss rate and how many independent runs contained misses. one stall may account for hundreds of late items.

## stop against the original goal

if the goal requires at least 5% less time, a defensible ratio interval of 0.90–0.94 supports it, 0.97–0.99 suggests a smaller gain, and 0.93–1.02 leaves even the direction open. check agreed guardrails. keep causal claims conditional on the intervention and scope conclusions to the tested cases and hosts. if unresolved, name the missing comparison and whether it could change the decision.
