# where does the work multiply?

in hunin, find the input and completion check for one operation. look for counts along the path to that result. a build can visit many modules, run several passes per module and revisit the same nodes on each pass. compare visits per build, distinct nodes touched and passes to convergence. split by node kind if some nodes are much more expensive.

## locate the first multiplier

for a batch with retries, include discarded attempts in the cost of producing the accepted results. use totals over the same cases and phase.

```text
bytes per result = (attempts / accepted results) × (visits / attempts) × (bytes / visits)
```

if attempts per result rise, group by logical request and inspect the failures or timeouts that triggered retries. if visits per attempt rise, check fan-out and repeated traversal. account for work in flight at either end of a timed window before applying this breakdown.

suppose two emulator replays reach the same guest state after a million instructions. one spends 12 ms of decoder CPU on 1,000 translations, the other 24 ms on 3,000. decoder cost per translation fell from 12 to 8 µs. the extra translations explain the increase. a whole-process CPU measurement would include execution and could leave translation cost unresolved.

group translations by address, code generation and execution mode. distinguish new code, invalidation after writes and [eviction](caching.md). if more capacity removes evictions but leaves the count high, follow the writes. verify execution of modified code before accepting fewer translations.

## predict growth in counts

vary one dimension while holding the others as steady as possible. at fixed byte size, vary object count. at fixed node count, vary edge density. check upper bounds, early exits and amortized work across the sequence a user actually triggers.

if every insertion in an initially empty list scans all earlier entries, a batch of `n` insertions makes `n × (n - 1) / 2` comparisons. 100 and 200 entries predict 4,950 and 19,900 comparisons. reserve 400 entries to test the prediction of 79,800. try a case with early matches if the scan can stop. a single doubling in elapsed time cannot establish the growth law.

compare counts and elapsed time separately at each size. a sudden jump warrants a check just below and above that capacity for a resize, spill or fallback. keep the input order and the count definition with the hunin evidence so another agent can test a different distribution.

when counts and mix hold but CPU rises, inspect [execution](cpu.md). if a reduction in work leaves delivery unchanged, trace the [dependency that still gates completion](latency.md).
