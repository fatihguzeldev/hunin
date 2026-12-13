---
name: hunin-performance
description: Investigate performance regressions, plan or interpret benchmarks, explain profiles, and optimize across runtimes and hardware. Use for slow startup, stalls, missed deadlines, scaling, CPU, memory, I/O or cost per result. Also use during implementation and review when a change plausibly multiplies work, serializes a critical path, or extends resource lifetimes. Works with ordinary project tools and optionally Hunin MCP.
---

# performance engineering

start with the decision the user needs to make. keep review, diagnosis and permission to change code separate.

## when nobody asked about speed

trace one affected operation through the change. check what runs more often, what now waits, and what stays alive longer. look for a multiplier or a lost bound. moving a full document scan from open to every edit changes the cost of a typing session. moving it into an error path may leave ordinary edits untouched.

check reachability, existing reuse, input limits and frequency before raising a concern. quantify the extra work from the diff if possible. if there is no concrete risk, continue the original task. skip speculative warnings and profiling. if there is a material risk, give the triggering conditions and the smallest check that would settle it. label a source prediction as such.

## choose the next observation

1. define one useful result, its start and completion, the population and the constraint that matters. recover a representative input and the behavior to preserve. keep startup, steady work and drain distinguishable.
2. reproduce the symptom on the normal path when possible. identify the scale of the gap. for a proposed optimization, bound what it could save. removing 4 ms of serial work from a 100 ms job cannot by itself save 20 ms if everything else stays fixed.
3. name two plausible explanations and one observation on which they disagree. use existing evidence first. if the data cannot distinguish them, collect the cheapest missing event, count or controlled replay within scope. check the unit, clock, phase, covered workers and missing data before interpreting a measurement.

read the guide that resolves the current uncertainty. follow another when the evidence changes the question.

| question | guide |
| --- | --- |
| are we doing equivalent work under realistic conditions? | [inputs, state and scaling](references/workloads.md) |
| what kept this result from arriving sooner? | [latency and dependencies](references/latency.md) |
| why did we miss a particular delivery window? | [deadlines and pacing](references/deadlines.md) |
| why does adding resources stop helping? | [throughput and queues](references/throughput.md) |
| more operations or higher cost per operation? | [CPU and profiles](references/cpu.md) |
| what grows, survives, peaks or consumes bandwidth? | [memory and ownership](references/memory.md) |
| where did data wait, move or get copied? | [I/O and completion](references/io.md) |
| is a change real, causal and large enough to keep? | [experiments and uncertainty](references/comparisons.md) |
| can a configured Hunin capture answer this question? | [optional MCP tools](references/hunin.md) |

use the project's own tests, counters, traces and profilers as needed. if the domain is unfamiliar, follow one unit from producer to consumer and measure at the boundary where progress diverges. for a resource budget, account for the whole cost over that interval per correct result, including retries and idle capacity.

## test the explanation and decide

change one suspected cause reversibly. predict what should move in both the mechanism and the outcome, and where the effect should disappear. if the count falls but completion stays late, revisit what gates delivery. a bypass that skips required work only estimates potential.

when a fix is in scope, verify behavior independently and repeat the original workload without diagnostic overhead. check for costs shifted to another phase, input class or resource. keep raw comparisons and enough detail to reproduce them.

report the decision, strongest evidence, and what remains uncertain. stop when further precision would not change the decision. if blocked, identify the observation that would change it. never claim a measured gain from inspection alone.
