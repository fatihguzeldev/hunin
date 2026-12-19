# what counts as the same work?

recover the case, inputs and output checks for the operation in hunin. identify the actor, trigger, useful result and completion boundary. first correct diagnostics after an edit, a runnable clean build and valid builds per machine-hour require different starting states, stop events and denominators.

## check the driver against the workload

- for a **fixed job**, replay the same emulator inputs at the same guest events through a fixed checkpoint. wall-clock injection can send the same key to different guest states. compare guest state and required audio or video output. include drain if the job must deliver all output.
- for **clients that wait**, preserve concurrency, think time and the condition that releases the next request. a slower server can reduce the arrival rate. report actual demand and completed work.
- **independent arrivals** continue through stalls. an audio source producing a buffer every 10 ms offers about eight during an 80 ms stall. a waiting driver can omit them and hide their waits or losses (coordinated omission). record intended release, actual arrival, service start and outcome. distinguish driver lag from queueing and count drops and unfinished work against offered load.

for [capacity](throughput.md), fix the time window and resource budget. check verified progress and [unfinished work](queues.md) at both edges. a short burst funded by a prefilled queue can exceed sustainable throughput.

## control prior state

a fresh process can inherit warm file pages, compiled shaders and persistent indexes. try a small contrast with isolated state.

| run | question |
| --- | --- |
| fresh process with empty private shader cache | what does the first encounter cost? |
| fresh process with that cache populated | how much survives a restart? |
| same process, replayed scene | what else disappears with reuse? |
| same process, unseen scene of comparable complexity | does the hitch return on new content? |

check compilation events and reads before attributing a difference to shaders. file residency and asset decoding can change too. report what could not be reset. keep [startup](startup.md) when users pay it. if the series never settles, describe a defined interval and its variation.

## vary the input dimension behind the hypothesis

keep a reproducible manifest or authorized reference in hunin with the input identity, order, seed and mix. confirm the driver actually loaded it. a case label alone cannot supply fixture data. preserve size skew, bursts, key reuse and failures that occur together. compare the replay's distribution to the target population.

for an archiver hold total bytes and content similarity roughly fixed while varying file count. track opens, metadata operations, bytes read and output size. next hold file count fixed and vary bytes. change repetition separately if compression seems responsible.

at 1, 2 and 4 thousand files, 14, 18 and 26 ms fit 10 ms fixed plus 4 µs per file. the fixed part can include byte-dependent work held constant in this sweep. test the predicted 42 ms at 8 thousand and inspect [counts](work.md). probe either side of a jump for a spill or working-set boundary. a change targeting per-file work should save little on one large file. return to the original mix to measure the effect.

## challenge the output check

consume the result so the computation survives optimization. specify tolerances, order, side effects and failure behavior before [comparing](comparisons.md). change a file's contents without changing its size. verify that the checker rejects the old archive by extracting and comparing against the independent manifest. keep diagnostic checks outside timing unless users pay for them.

if the replay omits the expensive phase, narrows the input mix or misses the intended arrival pattern, name the smaller question it can answer. change the workload only if the gap matters to the decision.
