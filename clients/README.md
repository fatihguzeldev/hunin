# using the workspace

build with `cargo build --locked -p hunin`. the examples below use `hunin` for the executable in `target/debug`. use the same project directory for every client.

```sh
hunin --project .hunin init
hunin help
hunin help query
hunin completion re
hunin --project .hunin status --json
hunin --project .hunin gui
```

open the private link printed by `gui` in a modern browser. the server binds only to loopback. anyone who holds the link and can reach the server can use its permissions, including local execution if enabled. keep the link private. stop serving with ctrl-c. closing a tab or stopping the interface leaves accepted work running.

`help`, `completion`, MCP discovery and the GUI show the operations permitted by the host. `completion` prints one operation per line for a shell, or an array with `--json`. for example, `HUNIN_PERMISSIONS=read hunin gui` allows local inspection, including supported local files and host discovery. for delegated evidence access, provide the narrower project policy in `HUNIN_SCOPE_FILE`.

field grants allow provisional views of the selected values, field discovery, filters, references and counts of reported rows. safe unit labels and non-additive restrictions travel with the fields. free-form definitions and unrelated declarations require their own grant. event identity, losses and other conditions can be outside the grant, so calculations such as totals and rates require complete source access. when a policy grants a whole source alongside individual fields from another, select the whole source explicitly to calculate over it.

use **sdk guidance** in the project overview to choose a language. inspect and copy the supplied files, run the indicated build in a new directory if needed, then use **prepare preview** to set the working directory and inspect the recording plan. the displayed checks describe the expected output. after recording, choose the sdk source to inspect its reported signals.

choose **discover capabilities** to filter sources by runtime, observation and start mode. inspect host inventory, defaults and reasons for blocked alternatives. **plan with** opens an editable draft. in a recording plan, **choose sources on this machine** keeps existing choices when a filter changes. choose required or optional sources, linux hardware events, an Instruments mode and tables, or an [authorized Chromium document](../sources/README.md#attach-to-a-running-chromium-document). discovery and preview start no work. recording requires a separate confirmation.

for an already authorized Chromium page, use **choose a Chromium process** under **discover capabilities**. choose the browser process and enter the existing DevTools port and page target id. optionally include dedicated workers. review the access and confirm `browser_contexts` to store a [page inspection](../sources/README.md#attach-to-a-running-chromium-document). choose a document or worker to prepare a preview. reopening the inspection reads the saved snapshot. the browser is contacted again only if you confirm a new inspection or start recording.

in prepared mode, selecting JFR or EventPipe shows the built-in defaults. supply the converter path to export after exit. choose event names and timing settings or provider names, keyword masks and levels. check the converter arguments and requested settings in the preview before confirming. custom selections can affect overhead and replace the default export filter.

`status` searches the visible project items and their decoded observations at one revision. `match.pointer` identifies the first matching JSON key or value in each item. for an observation it also supplies `row` and `source`. use **matching observation** to open the cited row, or **read match** for the field itself. repeat the same search with `cursor` for the next page. after a grant or membership change that invalidates the cursor, start a fresh search.

pass `{"active_only":true}` to `status` to list recordings and experiments active at the requested revision. repeat the filter when continuing with a cursor. the GUI keeps current work visible while you search or page through history. historical items show their earlier status. choose **open latest status** to see current controls.

## inspect a recording

a `timeline` query returns `_timeline.track` on each mark. copy that object unchanged into `query.track` with a half-open `interval` in the track's time unit. this keeps the source generation, worker, task, device and clock identity, including composite identifiers. other predicates still apply. a track with `time_unit: "ticks"` uses the producer's scale. without a rate, those ticks cannot be converted to seconds.

`_timeline.bounds` gives inclusive bounds. `at` is null when only a range was observed. choosing a point includes its full uncertainty range. an interval cutting that range reports indeterminate membership. for a span, `end` remains the original endpoint and `intersection` identifies the selected portion. the timeline shows individual marks from the current page on independent axes. inspect a hatched gap for its reported bounds and missed count. an empty region alone cannot establish inactivity.

choose **relationships** to inspect an edge and follow either endpoint in its reported scope. **find from across scopes** and **find to across scopes** list other candidates within the selected recordings and source. each row cites its reporting observation. reports that reuse a link `id` in the same scope with contradictory endpoints or types are marked conflicting. the CLI and MCP accept the returned `scope` as `relation_scope` with `op` of `relations` and an optional `from`, `to` or `node`.

on a recorded span choose **check temporal overlap**. the equivalent query is `{"op":"overlap","anchor":"<span _row>"}`. the anchor needs precise endpoints. results distinguish definite and possible intersections, missing timing, unrelated clocks and disjoint work. the original costs remain with their own observations.

open a recording from the left pane. select a view and inspect it. for a flame graph with multiple weights, enter the exact type and unit, such as `cpu/nanoseconds`. the graph uses the paths on the current page. use the table to inspect overlapping marks and small frames. edit the query to restrict a source or field, for example `{"op":"count","where":{"queue.delay":{"min":7,"unit":"ns"}},"group_by":"queue.delay"}`.

a `count` query returns the full count with up to 64 kib of inline references per group, subject to the page budget. `omitted_count` gives the number left out. to read all references, repeat the same selection with `op` set to `references` and pass the count's `revision`. use each returned `cursor` until it is null. saved counts include every reference and fail if the selection exceeds its storage budget.

in the GUI, select a count to page through its inline references. choose **references for this group** or **all input references** to reach omitted inputs at the same revision. select a reference to open its observation. **read field bytes** opens a draft bound to that row, with a JSON pointer for the field.

to divide changes in two cumulative fields, declare each counter separately. for example, when the producer guarantees continuity, counts no wraps in an 8-bit `cycles` field and supplies an extended `bytes` field, use the following query.

```json
{"op":"ratio","field":"cycles","denominator":"bytes","counter":{"continuous":true,"modulus":256,"wraps":0},"denominator_counter":{"continuous":true,"extended":true}}
```

each change includes its readings, interval and any additional references used to check continuity. unknown wrap counts, resets or a zero divisor prevent a numeric ratio. use `share` with `subset:true` only with evidence that the numerator is a subset and both fields have the same unit.

use **recording inputs** to open multiple recordings at one revision. the **fields** view shows declarations, reported types, units and missing counts separately for each recording, source and visible generation. field actions keep that scope and any earlier filters. use `{"eq":{"pid":5,"start":7}}` to match an entire object, or `{"eq":[1,2]}` for one array. a bare list denotes alternatives. inspect a field to group its values or find rows where it is present, missing or explicitly null. select an observation reference to open its row, then use **back** to return to the calculation.

the displayed evidence stays at the indicated revision. use **inspect latest** for a fresh read or **follow publications** for an active recording. monitoring the project updates its sidebar independently. save a selection after applying the intended filters. **copy citation** copies arguments for `get` in the CLI or MCP. paste the citation into the search box and choose **open** to use it in another browser session.

use **all operations** for the complete catalog. review the selected project, arguments and effect before confirming. a rolling session requires an explicit window save before analysis.

### save from a temporary file

**inspect a file** leaves the project unchanged. the table shows one page. changing a filter or continuing to the next page checks the file digest. **review import** keeps the entire file and every decoded observation without saving a selection.

open a frame or a calculation to follow its **file observation** links. each link opens a draft for the corresponding ordinal in this file. **read field bytes** on a timeline mark opens the same draft for that mark. the read checks both file contents and interpretation.

**save with original** keeps the verified file, including observations outside the selection, and pins the filtered result across all pages. **save selected rows only** keeps the matching inputs, their original positions, the query and result. exporting the original or decoding it again requires the caller’s file. if an omitted report, stack dictionary or other dependency prevents replay, the temporary view explains why that option is unavailable. confirm the project, size and scope before writing.

in the CLI or MCP, repeat `inspect` with its `cursor` and the same query to continue a temporary read. pass `sha256` to change filters on the same file. for an oversized observation use `op` of `references`, then `read_inspection` with its `_index` as `index`, both `sha256` and `decoded` from the page, and a JSON pointer. an empty pointer reads the decoded observation. `offset` and `limit` count bytes of JSON before base64 encoding. for `save_inspection`, supply the unchanged `inspection` object, `path`, destination `project` from `status`, a fresh `request` and explicit `retention` of `original` or `selected`. the receipt identifies both the saved selection and its recording. changed input requires a fresh inspection. retry the same request after a lost reply.

## keep and challenge a result

**reopen selection** displays the stored answer. **apply to latest** runs the same calculation on a fresh view. **change calculation** replaces the query. both show changes in input membership, source outcomes, frame mappings, calculation and output. **save** on that review creates a separate selection linked to its predecessor. it stays at the reviewed revision even if new observations arrived while the dialog was open.

use `reevaluate` with the saved selection `id` in the CLI or MCP. an optional `query` replaces the whole calculation. this read returns `answer`, `changes` and the resolved input. to store it, call `save_reevaluation` with that same selection id, revision, query if supplied, a title and a new request. record any current `dependencies` explicitly.

to add symbols later, import the matching debug file with format `elf-debug`, `macho-debug` (the individual Mach-O file inside the dSYM) or `pdb`. open **change calculation** on a saved selection and choose **retained debug file**. in the CLI or MCP, add `"symbols":{"recording":"IMPORT_ID","artifact":"ORIGINAL_ID"}` to the query, using `id` and `original.id` from the import receipt. the project must grant full access to the selected recordings and the debug input. the lookup reads only the retained bytes. it uses recorded image identities and mappings, never a matching filename. a frame with several possible addresses stays unresolved. the summary reports matches before filtering. open a frame to compare its `prior_frame` and resolved location. saving this answer retains a link to both inputs. it leaves the captured evidence and previous answer intact.

use the complete `frame` from a ranking when requesting callers or callees. a name can match multiple builds, overloads or inline instances. a name filter such as `anywhere` selects all matches while retaining separate costs.

start a **new investigation** with a question. use **add linked knowledge** on a selection or a saved comparison to record a finding. a finding without a linked recording, selection, experiment or comparison is labeled a hypothesis. link a decision to its premises and record its limitations in the notes. an author name is a supplied label.

```sh
hunin knowledge --request first-choice '{"category":"decision","title":"keep the existing parser","notes":"pending a second run","links":["FINDING_ID"],"dependencies":{"build":"a"}}'
hunin related '{"id":"FINDING_ID"}'
hunin knowledge --request narrower-scope '{"id":"FINDING_ID","expected_version":"VERSION","state":"corrected","reason":"only tested small requests","notes":"payloads under 4 KiB"}'
hunin relevance '{"id":"DECISION_ID","purpose":"reuse","target":"release build","current":{"build":"b"}}'
hunin changes '{"from":"EARLIER_REVISION","revision":"LATER_REVISION","limit":50}'
```

use **related work** for incoming and outgoing citations. editing a title or note keeps the cited versions. to change a citation, include a `versions` object mapping linked ids to their exact item versions. inspect the current and proposed edits on a conflict before resubmitting with the latest `expected_version` and a fresh request. the original judgment stays available through **history**. a separate **dispute** appears beside dependent conclusions. resolve it by revising the disagreement with a reason, state `resolved` and a `resolution` array of reviewed linked ids.

on a related item, **open cited version** follows the citation in its original direction. **open related item** shows that item at the revision of the list. **check historical relevance** uses the opened revision, including only corrections known then. use **check latest relevance** to compare the same requirements against later changes.

`changes` returns publications after `from` through the selected revision, including late observations with their original acquisition times. to continue, repeat the arguments with the returned `cursor`. `related` supports the same paging. delegated readers see only authorized evidence. a relevance check considers the named use and declared dependencies. undisclosed evidence or unresolved problems limit what the check can establish.

### check whether a result still applies

`relevance` compares declared facts about a saved result with facts supplied for a new target. **check relevance** opens this operation. select a purpose, identify the target and supply a `current` object. a missing requirement makes the assessment inconclusive. a mismatch shows both values. failed checks, contrary evidence and withdrawn premises prevent endorsement. this operation checks the supplied facts and the linked project evidence. it cannot establish that a participant reported the correct target or covered every dependency.

| purpose | required facts in both the cited dependencies and current input |
| --- | --- |
| `locate_code` | module, image_sha256 (the image or script digest), generation, mapping |
| `occurrence` | operation, caller, input, links, population |
| `order` | occurrence facts and clock |
| `transfer_cost` | work, implementation, dependencies, input, environment, device, preparation, clock, mode |
| `reuse_decision` | constraint, consumer, output and all declared facts |

add requirements with `required`, an array of keys. for a custom purpose it selects the exact keys, defaulting to all declared and current facts. `outside_rule` lists facts excluded from that calculation. a failed validity condition still blocks endorsement. linked premises with their own dependencies are checked separately. supply their current facts by item id in `premises` when they differ from the main target. **save assessment** links the reviewed version and stores the question and answer as a new contribution.

## remove an original file

**review original removal** targets one retained file. **review removal** on the recording targets the entire recording. in the CLI or MCP, use `remove_preview` with `id` and `artifact` for one file. supply the recording `id`, the unchanged `preview` and a fresh `request` to `remove`. both operations require read and removal access across the full project. review again if the impact changed.

removing the file preserves the digest, decoded observations and saved results. a portable recording carries the missing-file notice. further decoding and export of the original bytes are unavailable, including through earlier revisions. the input file outside the project is untouched. decoded observations can contain the same sensitive information as the original.

## compare and control experiments

use **compare saved results** to select both sides. inspect the JSON to choose a zero-based row of a multirow selection, a trial position or a named case. review the comparison inputs and exclusions before choosing **save comparison** at the returned revision.

```sh
hunin compare_saved '{"a":[{"selection":"A","row":0}],"b":[{"selection":"B","row":0}],"method":{"field":"value","summary":"median"}}'
hunin control --request intermission '{"id":"EXPERIMENT_ID","action":"pause","timeout_ms":60000}'
hunin get '{"id":"EXPERIMENT_ID"}'
hunin resume --request continue-run '{"id":"EXPERIMENT_ID","expected_version":"PAUSED_VERSION"}'
```

**pause after trial** lets admitted work finish, including warmups. resume from the paused experiment before the timeout, using its current version. **end after trial** sends `stop_admission` to close the remaining schedule. **cancel trial** targets the current owned recording with `{"id":"EXPERIMENT_ID","trial":"RECORDING_ID","action":"cancel"}` and may terminate the workload. check the resulting control and experiment separately.

## scripts and agents

provide an argument object directly or use `-` for standard input. the CLI writes JSON to redirected output or with `--json`. diagnostics and submission identities go to standard error.

```sh
hunin --project .hunin contribute --request demo-1 '{"source":"example","rows":[{"value":7,"unit":"ns"}]}'
hunin --project .hunin request '{"request":"demo-1"}'
hunin --project .hunin query '{"id":"RECORDING_ID","query":{"op":"rows"}}'
```

choose a fresh request identity for deliberate new work. keep it for recovery after a lost response. `record`, `experiment`, `resume` and `control` return after acceptance. `--wait` follows for up to 30 seconds, or specify `--wait-ms N` up to the app limit. exit 0 covers completed reads and accepted submissions. inspect the returned status, checks and coverage separately. exit 1 indicates failure, 2 invalid command syntax and 3 an expired wait or uncertain outcome.

closing a pending GUI operation releases the editor for other work. a submitted change or export can still finish. if the reply is lost, choose **look up request** to check its outcome or **review submitted inputs** to recover the original arguments in this window. neither action repeats the effect.

after an interrupted worker, use `get` to inspect the last committed work and `request` to look up the accepted identity. `recover` requires control permission. it checks the worker lock before revoking a claimed owner. it never retries the launch or signals a saved pid. an uncertain result can include confirmed observations. unconfirmed controls need separate review.

stopping observation can leave the target running. check `cleanup` on the recording. after exit, a later revision reports released working files, an unresolved cleanup or retained late profiles. `space` shows their last reported size without opening saved paths. for a retained profile, review the file and any work beyond the original interval. to save it separately use `import` with the full path, `format`, `sha256` from `cleanup.late_files` and `late_for` set to the recording id. the import keeps the original bytes even if they cannot be decoded. no converter runs. keep the private staging directory until you have verified the saved copy. importing a file leaves the input in place.

configure an MCP client to run the absolute binary path with arguments `["--project","/absolute/project/path","mcp"]`. use `tools/list` for static discovery, `help` for one operation and `status` to browse. the text in tool results preserves exact integer digits even when a client rounds JSON numbers. use `read` or `original` for byte ranges. `read_response` pages large read results. for project evidence each page repeats the authorized read and verifies its digest. a changing result requires a fixed revision or a fresh read.

processes may start and stop during discovery. MCP keeps the last large host inventory, up to 8 MiB, in the current session. continue with the same arguments. the next large discovery replaces it. refresh before choosing a target to attach to. historical node heap fields always require a fresh authorized read.

if the original arguments are large or contain redacted inputs, supply them again in `next.arguments.arguments` before calling `read_response`.

## verify delivery from an external producer

the producer numbers batches from zero within a recording and supplies a unique `delivery` key per batch. an unchanged retry uses the same delivery key. each measured event needs its own stable `event_id`. `close` defaults to true, so leave it false while expecting more batches.

use a unique `generation` for each source lifetime. when independent writers share a source generation, supply their stable `producer` on each event. use a nonempty string or unsigned integer. the number `7` and the string `"7"` identify different writers. for browser document observations without a producer, the document context identifies the writer. a shared `session` alone cannot identify an occurrence. for overlapping reports without stable IDs, use `population: "rows"` for delivery statistics.

try receiving the final declaration first. replace `RECORDING_ID` below with the first reply's id.

```sh
hunin contribute --request last-arrived '{"source":"requests","delivery":"last","sequence":1,"close":false,"rows":[{"event_id":"b","time_ns":155,"name":"completed","target":"worker-1","clock":"producer"}],"completion":{"name":"completed","target":"worker-1","clock":"producer","start_ns":100,"end_ns":200,"batches":2,"method":"exact","collection":"complete"}}'
hunin query '{"id":"RECORDING_ID","query":{"op":"exact_count","completion":"last"}}'
hunin contribute --request first-arrived '{"id":"RECORDING_ID","source":"requests","delivery":"first","sequence":0,"close":true,"rows":[{"event_id":"a","time_ns":145,"name":"completed","target":"worker-1","clock":"producer"}]}'
hunin query '{"id":"RECORDING_ID","query":{"op":"exact_count","completion":"last"}}'
```

the first query returns no count and reports `result.coverage.missing` as `[0]`. the second returns `result.exact` true and `rows` equal to `[{"count":2}]`. the producer declares complete collection for the named signal, target and clock in the half-open interval `[100,200)` ns. hunin checks delivery membership and event identities. reported loss, missing batches or conflicting reports can prevent an exact result. use one recording with full access and no extra filters.

run `python3 tests/workspace.py Workspace.test_out_of_order_delivery_and_later_contradiction` to exercise missing, repeated and conflicting deliveries and verify that the earlier saved count remains readable.

## checks

run `cargo test --locked -p hunin`. after building the binary, run `python3 tests/knowledge.py` for citation, conflict, paging and access tests. for the browser test, make `playwright-core` available to node, set `HUNIN_CHROMIUM` to a Chromium executable and run `node --test clients/gui/test.cjs`. the test uses a temporary project and a local server.

with Go on `PATH`, run `node --test --test-concurrency=1 clients/gui/test.cjs clients/gui/handoff.cjs` after building. the handoff test adds a test-only work log and finalization barrier to the generated Go example. it checks live process and SDK observations before profile delivery, keeps a selection and investigation in the browser, closes the GUI, then follows the references in a fresh MCP session. it compares the same query through the CLI and the retained weights against `go tool pprof -raw`. this checks agreement with the original instrument and a single entry into the measured loop.

when the host delegates access with `HUNIN_SCOPE_FILE`, the GUI checks the current scope even with monitoring paused. a policy change clears the displayed workspace on the next check and reloads the permitted view. data already copied outside the workspace stays with its recipient.

## repeat an experiment

`save_method` records the method without starting a process or running its preparation. supply `method` and a request id. to revise it, include `id` and `expected_version`. the returned `definition` can be passed directly to `save_method` in another project. it carries the method and calculation version. supply private inputs again before use.

`schedule` accepts the method or the pair `method_id` and `method_version`. check the proposed order, preparation commands, warmups, upper bounds and outputs. send those same inputs and the returned `preview` to `experiment` with a fresh request id. a pinned version selects that revision even when a later edit exists.

a case can include `preparation` with its own `timeout_ms`, a `reset` plan and a `ready` plan. the readiness probe must check an observable output. specify `max_probes` to bound attempts. use `scope` of `attempt`, `block`, `case` or `target` to control sharing. each command has a separate recording. inspect failed checks before authorizing any additional work.

## measure work on a persistent target

use a case with a `plan.pid`, a required process source and `external` containing a named `boundary` and a finite `timeout_ms`. the case's `warmups` count applies to operations in the same process. each one has a separate recording and deadline. `external.warmup_scope` defaults to `attempt` and can be `case`, `block` or `target` for a shared preparation. reuse requires an identical plan and boundary, the same process lifetime and unchanged reviewed inputs. a reset invalidates prior warmups. set `external.warmup_checks` to expected report fields such as `{"completed_work":1}`. a missing or failed value, failed outcome or lost required source stops the experiment before measurement. the schedule shows the maximum operation count and total time allowed after the waiting signals. the caller supplies the trigger and the completion report.

1. after starting the experiment, wait for `get` to show `external.state` as `waiting`. check `external.case` and `external.phase` (warmup or measure), then take `trial` from `external.recording`. repeat for each new recording.
2. call `signal` with a request id, the experiment `id`, `trial` and `boundary` set to `begin`. wait for acknowledgement before issuing the work.
3. call `signal` with a new request id for the same trial, `boundary` set to `finish` and a `report` containing `completed_work`, a boolean `outcome` and any fields required by the checks. verify the recorded result before continuing.

`external.interval_ns` measures elapsed time between controller acknowledgements, including coordination costs. use checks against `external.report` for participant-reported results. comparisons on a shared process report the target and withhold independent-sample decisions. expiry, stop and target loss preserve the attempt without terminating the borrowed process.
