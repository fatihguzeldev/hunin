# custom instrumentation

where does the application establish the missing fact? a wrapper that sees the training thread enqueue a checkpoint can time submission. proving recoverability requires evidence from storage and a restore check. look for an existing hook or [external signal](#external-evidence) at the relevant boundary.

## build a probe

use hunin's live SDK guidance for the language, runtime and target. check how inputs arrive, where callbacks may run and which values survive export. when authorized, adapt the example in hunin's managed workspace outside the checkout. preserve the real invocation. if an internal hook requires a code change, check its scope first.

for project imports, request the execution guide and preview the checkout. confirm the component, environment and actual module or library before running. declare the fixture files that matter. an input label alone supplies no data. use a named workspace while iterating and a reviewed binding for a fixed probe.

choose the smallest observation that preserves the [required distinction](measurement.md).

- for a total, count at the transition. four retries can yield one counter record with value four. emit a verified zero explicitly. combine worker totals after drain if individual identities are immaterial.
- for a duration, end the measurement once on success, error or cancellation. retain the outcome. overlap also requires identity and placement on compatible clocks.
- for order or attribution, carry operation and attempt identities across handoffs. record sequence at the producer when buffering can reorder delivery. estimate peak volume against the live limits before choosing one event per item.

review the probe, inputs, build products, dependencies and effects before binding for execution. after edits, verify which revision will run. an approved copy can outlive the editable workspace.

## custom schemas

decide what one record represents. distinguish a single result from a stream requiring explicit completion even when empty. define identities, units, clock origin, order and what absent or null values mean. version changes in meaning so earlier evidence remains interpretable.

suppose each checkpoint requires shards A and B with optional copy C. keep the generation, required set, verified members, bytes, completion and restore outcome together. link failures and retries to their attempts. derive requirements from an independent manifest.

| verified members | expected interpretation |
| --- | --- |
| A and B | required set present. check actual restore and recovered state. |
| A and C | same count, missing B. the generation fails the requirement. |
| A and A after a retry | two successes for one member. the generation still lacks B. |

read back these relationships in hunin. a well-formed record can still violate the recovery rule. retain the project checker and verdict. before deriving a fraction, check membership against the manifest and generations against the schedule. keep the derivation, denominator and links to the original records.

## external evidence

use one supported path into hunin per observation. for live delivery preserve producer identity, scope, readiness, gaps and final cutoff. resolve uncertain delivery against the original receipt before sending again.

for a file, verify format and decoder, preserve the original reference and record any conversion, filtering or rounding. reconcile a known record and totals across the conversion. when only a citation, excerpt or summary fits, state which checks it rules out. keep sensitive payloads out of labels and retain only authorized content.

## prove the measurement

exercise a known occurrence and a case where it should be absent. where loss matters, interrupt a disposable fixture before completion. the interrupted stream must remain distinguishable from a complete empty one. finish all contributing work before sealing a successful result. check rejected writes, drops and delivery for each relevant record type. a local acknowledgment can mean buffering alone.

reopen the exact run and source in hunin. compare retained values, identities, coverage and computed quantities to independent expectations. verify application output separately. if the probe changes the behavior, [bound the disturbance](observer.md). finish with the verified cases, evidence references and limits of the measurement.
