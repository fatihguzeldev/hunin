# what difference would change the decision?

## test the proposed cause

predict both a mechanism and a user outcome. suppose an incremental indexer reparses unchanged modules. count parses by module and input identity. replay a valid prior parse result for unchanged inputs only. check the output, elapsed time to visible diagnostics and time spent waiting downstream. repeat with reuse disabled through the same path. an edit invalidating every module should lose the benefit.

if parses fall from 18 to 2 while diagnostics arrive just as late, the repeated work is real. inspect what gates delivery before investing in a cache. if latency falls only when preparation is free, the experiment shows potential. measure a usable implementation including lookup, invalidation, retained memory and misses. confirm the effect on fresh inputs and runs after choosing among candidates.

## locate a regression without assigning blame too early

reproduce both endpoints with the same workload, build mode and environment. when a toolchain upgrade coincides with a source change, cross old and new source with both toolchains where compatible. a slowdown confined to one combination suggests an interaction. report inseparable changes together.

bisect only with a repeatable classifier and a plausible single transition. reserve an inconclusive result for noisy, incompatible or unbuildable revisions. keep the unresolved range. if the effect disappears and returns, sample the history to isolate separate transitions. verify the boundary against adjacent revisions and reverse or reapply the suspected change in isolation where possible. a first slow revision locates a change in behavior. explain it with a mechanism test.

## spend repetitions where the variation enters

run the baseline under both labels (A/A) through the actual harness. look for order effects, unequal setup, output mismatches and drift. compare recording on and off separately. confirm the primary result without diagnostic instrumentation whenever feasible.

pilot variation across machines, builds, process launches and iterations. a thousand iterations in one process share one launch. repeat at the levels needed for the claim. if only one machine and build are available, keep the conclusion conditional on them.

pair baseline A and candidate B on the same input and host close in time. randomize order within blocks. restore starting state between arms when caches, temperature or queued work carry over. inspect results by order. if blocks still move together across time, use independent sessions as the resampling unit or limit the claim to observed runs.

## compute the effect that answers the question

for a typical multiplicative change on equal work, take each independent pair of positive durations and compute `r = time_B / time_A`. summarize equally weighted pairs with `exp(mean(log(r)))`. a ratio of 0.8 means 20% less time or 1.25× speedup.

the weighting matters. jobs taking 10 and 100 seconds under A take 5 and 110 under B. the geometric mean ratio is `sqrt(0.5 × 1.1) ≈ 0.742`. running both jobs in sequence takes `115 / 110 ≈ 1.045` times as long. for that batch compare total elapsed time. for a workload mix use the intended frequencies and show regressions within groups.

with enough independent, representative blocks, bootstrap the chosen statistic. draw as many whole blocks as observed with replacement, keeping both arms together. recompute the statistic per draw, preserving any fixed workload strata. for an approximate 95% percentile interval use the 2.5th and 97.5th percentiles across draws. more draws cannot recover missing independent observations. show raw pairs when evidence is sparse. for a pooled p99 recompute it from the underlying observations within each draw. averaging run p99s answers a different question. report timeouts separately and flag any tail the time limit obscures. for a deadline, report the miss rate and how many independent runs contained misses. one stall may account for hundreds of late items.

## stop against the original goal

set the primary metric, meaningful threshold, guardrails and confirmation budget before testing. finish a fixed sample plan even if early results look decisive. preserve failures, exclusions with reasons and all valid runs.

if the goal requires at least 5% less time, a ratio interval of 0.90–0.94 supports it, 0.97–0.99 suggests a smaller gain, and 0.93–1.02 leaves even the direction open. check correctness, peak memory, energy or other agreed limits before recommending adoption. if evidence runs out, name the uncertainty and which additional independent comparison could resolve it.
