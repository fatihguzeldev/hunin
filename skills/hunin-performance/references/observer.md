# did collection change the result?

recover the measurement boundaries and trial conditions in hunin. distinguish three costs.

- **workload disturbance** changes what the application does or when the consumer gets a correct result. include a final flush if it blocks that result.
- **time to usable evidence** includes setup, drain, export and publication along the path to the required evidence. work after delivery can delay the next trial or compete with it.
- **agent time** also depends on when the agent requests, receives and interprets that evidence. a late status check can add wait after publication.

place these intervals on a timeline where clocks permit. they can overlap. if an operation takes 100 ms and the report arrives 2 s later, check the ordinary operation against the same completion signal. report latency alone says little about application slowdown. to isolate conversion or publication cost, replay the same retained input through that stage where supported.

## test the comparison that matters

when a decision is sensitive to collection, compare equivalent ordinary repetitions, the lightest useful observer and the proposed probe. preserve inputs, output checks, worker topology, phase and load. use a common independent outcome signal. [balance order](comparisons.md) and allow prior recording work to drain. if the observer cannot be removed, state the reference condition.

suppose baseline and candidate take 100 and 90 ms on the ordinary path. with tracing they take 105 and 115 ms. the candidate emits more events per result. subtracting 5 ms from both hides the interaction. vary event volume while preserving application work. check whether the reversal follows record count, buffer stalls or loss. repeat the original contrast with a lower-volume source.

look beyond average time when the explanation depends on scheduling or rare events. a sampler can wake an idle thread. a forced [device wait](gpu.md) can erase overlap. a full buffer can discard exactly the burst needed to explain a missed deadline. compare queue age, throughput, memory, tails and coverage where relevant.

## keep the usable evidence

reduce collection to the disputed phase, aggregate off the hot path or separate diagnostic and outcome trials. recheck [what the lighter source can prove](measurement.md). a sampled trace may locate work while losing the exact count. use separate trials for population comparisons and reserve event-level joins for linked observations of the same execution.

confirm the outcome on the ordinary path when feasible. keep the source settings, workload, host, measured disturbance and remaining limits with the hunin evidence. if uncertainty could reverse the decision, qualify the result. otherwise stop at the precision the question requires.
