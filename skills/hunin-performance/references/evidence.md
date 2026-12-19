# how far does this evidence reach?

open the observation in hunin at the cited view. identify the subject, producer, unit, interval, input and source of the expected outcome. distinguish the application's result from the recorder's state and the checker's verdict.

## test the inference

| observation | supported interpretation | check before going further |
| --- | --- | --- |
| the program exited successfully | the process reported success | did all required work finish and pass an independent output check? |
| the requested source closed | collection ended | inspect gaps, truncation, dropped records, coverage and the final boundary for this source |
| a name appears on a sampled stack | that frame was reported in the sample | resolve identity and [weight](cpu.md). one sampled thread can be waiting while another does the work |
| a count is zero | the producer reported zero | did recording start in time, include every relevant worker and survive through drain? |
| two records share a label | they may refer to the same operation | match instance, attempt and causal links. bound clock error before ordering events |
| a comparison reports a difference | these retained values differ under the stated calculation | inspect membership, exclusions, checks, controls and [uncertainty](comparisons.md#statistical-inference) |

a capture can contain a complete output check, a usable CPU profile and a truncated stream of frame events. retain each supported conclusion. if the first missing item precedes a stall, a miss rate over that stream cannot describe the entire session. an independently verified miss before the gap can still disprove a claim that every frame was on time.

## test a proposed explanation

suppose a profile shows decoding dominates CPU during a slow export. first check that those samples belong to the export. the decoder may serve previews concurrently. find whether the exporter waited on those decodes or competed for a resource they held.

predict what will move if decoding gets cheaper. in a controlled replay, reuse equivalent decoded data and verify the output. a shorter decode with unchanged export completion sends you back to [the required dependencies](latency.md). a gain estimates potential until the real change includes preparation, retention and invalidation costs.

## follow external evidence

keep original source and transformation distinct in hunin. verify the workload and provenance independently of a file's digest. if a trace was filtered, check the denominator before interpreting percentages. a 60% share of the selected worker's samples may cover a small fraction of the whole job. record any conversion or loss when [bringing in a report](instrumentation.md#external-evidence).

report the decision with the strongest relevant observation and its scope. label estimates, source predictions and causal interpretations. if uncertainty could change the answer, name the smallest missing [measurement](measurement.md). if evidence conflicts with a prior decision, preserve both accounts in the [project history](history.md#leave-a-usable-decision).
