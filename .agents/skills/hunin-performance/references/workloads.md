# what counts as the same work?

## choose the boundary that can change the decision

name the actor, trigger, useful result, deadline or budget, and evidence of completion. separate a compiler's first correct diagnostics after an edit, time to a runnable clean build, and valid builds per machine-hour. these need different prior state, stop events and denominators.

for asynchronous work, follow an item across the handoff. a renderer can cut submission from 4 ms to 1 ms while the last frame still appears at 30 ms. check presentation and frames in flight. forcing a device sync after each submission changes overlap. observe the normal completion signal or time a whole batch including drain if batch completion is the target. check whether deferred cleanup stalls the next batch.

choose what stays fixed.

- for elapsed time, replay the same emulator inputs at the same guest events through a fixed checkpoint. compare guest state and required audio or video output. wall-clock input injection can send the same key to different guest states.
- for capacity, fix the time window and resource budget. count verified progress within it. record work in flight at both edges, failed attempts and any accumulating backlog. a short burst funded by a prefilled queue can exceed sustainable throughput.

## make prior state reproducible

record what survives a trial. a fresh process can inherit warm file pages, compiled shaders and persistent indexes. try a small contrast on the same scene.

| run | question |
| --- | --- |
| fresh process with empty private shader cache | what does the first encounter cost? |
| fresh process with that cache populated | how much survives a restart? |
| same process, replayed scene | what else disappears with reuse? |
| same process, unseen scene of comparable complexity | does the hitch return on new content? |

check compilation events and reads before attributing a difference to shaders. file residency and asset decoding can change too. use isolated state where possible and report what could not be reset. keep startup when users pay it. for sustained work, inspect the series for compilation, thermal drift and periodic stalls. if it never settles, describe a defined interval and its variation.

## vary the input dimension behind the hypothesis

preserve a representative case and its actual input manifest, seed, order and mix. then build a contrast. for an archiver hold total bytes and content similarity roughly fixed while varying file count. track opens, metadata operations, bytes read and output size. next hold file count fixed and vary bytes. change repetition separately if compression seems responsible.

at 1, 2 and 4 thousand files, 14, 18 and 26 ms fit 10 ms fixed plus 4 µs per file. the added cost is 4 ms for the next thousand and 8 ms for the next two thousand. the fixed part can include all byte-dependent work held constant in this sweep. test the predicted 42 ms at 8 thousand and inspect counts. a sudden jump may coincide with a spill or working-set boundary. probe on either side before extrapolating. return to the original mix to measure the effect.

## preserve the arrival process

a closed loop fits a user who waits for each result before acting again. an audio source producing a buffer every 10 ms keeps going during an 80 ms stall. a driver that waits for completion suppresses roughly eight arrivals and hides their waits or losses (coordinated omission).

for independent arrivals retain the intended schedule, actual delivery, service start and completion per item. distinguish generator lag from queueing. count missed deadlines, drops and unfinished items against offered work. if the driver falls behind, fix or bound its contribution before interpreting the tail.

## try to break the correctness check

consume the result so the computation survives optimization. change one input while preserving its size and confirm the expected output changes. this catches stale reuse that a row count misses. compare against an independent oracle when possible. specify tolerances, order, side effects and failure behavior before comparing times. keep diagnostic checks outside timing unless users pay for them. preserve externally required results while allowing the implementation to eliminate internal work.
