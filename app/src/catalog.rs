use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

struct Operation {
    name: &'static str,
    effect: &'static str,
    description: &'static str,
    required: &'static str,
    optional: &'static str,
}
macro_rules! operations {
    ($($name:literal,$effect:literal,$description:literal,$required:literal,$optional:literal;)+) => {
        const OPERATIONS:&[Operation]=&[$(Operation{name:$name,effect:$effect,description:$description,required:$required,optional:$optional},)+];
    }
}
operations! {
"init","write","create a new project at the selected directory without replacing an existing store","","quota_bytes";
"space","read","show current filesystem capacity, quota, retained bytes and pending owners","","";
"status","read","browse a current or frozen project. active_only selects recordings and experiments active at that revision. reuse cursor with the same search and filter for the next page","","revision search active_only offset limit cursor";
"discover","read","list candidates and alternatives without starting a probe. pid selects one live process and its visible modules for attachment. node_heap_recording shows observed fields from one prior Node build","","observation runtime mode source node_heap_recording pid lifetime";
"browser_contexts","execute","actively inspect one authorized Chromium page for up to two seconds. use the PID and lifetime from discover and an existing IPv4 loopback DevTools port and page identifier. reads frame metadata and browser versions, and briefly connects to dedicated workers only if workers is true. may perturb work. stores the result. no navigation, script execution, profiling or other tabs","request pid lifetime port page","loader workers";
"sdk","read","show the selected instrumentation source and preparation instructions","language","";
"preview","read","resolve target identity, required sources, limits and effects without executing work","plan","";
"record","execute","authorize one recording and return its id. reuse the same request after a lost reply","request plan","preview";
"signal","control","acknowledge begin or finish for a waiting external operation. finish requires a participant report","request id trial boundary","report";
"control","control","add_source or remove_source, pause or stop_admission between trials, cancel an owned trial, stop observation, terminate an owned launch or save a rolling interval [start_ns,end_ns)","request id action","start_ns end_ns source optional timeout_ms trial";
"resume","execute","resume the same paused owner at the next unstarted position","request id expected_version","";
"get","read","open a recording, selection, experiment, control or investigation by stable identity","id","revision";
"wait","read","follow a known id for up to timeout_ms without cancelling its work","id","timeout_ms";
"request","read","recover acceptance and latest status by the original request identity","request","";
"monitor","read","read current metrics and available rolling bounds without saving a window","id","";
"inspect","read","decode a local file without retaining it. pass cursor with the same query for another page or sha256 to change filters on the same bytes. pass the returned inspection to save_inspection","path format","query limit sha256 cursor";
"read_inspection","read","read a temporary observation or field as base64 JSON bytes. use inspect with op references to get _index, sha256 and decoded","path format sha256 decoded index pointer","offset limit";
"save_inspection","write","save an inspected selection across all pages. original copies the full file, including excluded data. selected keeps only matching rows when self-contained. supply the destination project identity from status","request project path inspection retention","title";
"import","write","keep verified original bytes and decode as pprof, cpuprofile, bun-sampling, cprofile, chromium-trace, firefox-profiler, jfr-json, jfr-metadata, jfr-configuration, instruments-toc, eventpipe-json, macos-sample, elf-debug, macho-debug, pdb, instruments-xml, metal-xml, windows-etl (on Windows), ncu-csv, nsys-csv, json or jsonl. late_for requires the digest and format of a retained late file. it creates separate evidence without running a converter","request path format","sha256 title late_for";
"contribute","write","publish external rows without launching a producer. omit id to start a new recording","request source rows","id delivery generation close title sequence completion loss late_for";
"query","read","select evidence at a fixed revision. repeat the same query with cursor for another page","id","revision query limit cursor source artifact also";
"read","read","read a JSON pointer as bounded UTF-8 bytes encoded in base64. specify row to address a raw observation","id pointer","revision offset limit row";
"original","read","read verified original bytes as base64 at a byte offset","id artifact","offset limit revision";
"save","write","save selection membership, calculation and references at a pinned recording revision","request id revision query title","source artifact also dependencies";
"investigate","write","create or update a question and linked evidence. updates require expected_version","request title","id links notes expected_version entries author reason versions";
"knowledge","write","add a finding, question, correction, disagreement or decision. edits require the previous version and reason","request","id expected_version category title notes author reason links versions details resolution state dependencies";
"changes","read","list changes since a fixed revision up to the selected view","from","revision id limit cursor";
"related","read","find linked items and citations at a fixed view","id","revision limit cursor";
"reevaluate","read","recompute a saved selection against this view. optional query replaces the entire calculation. report changes against the stored answer","id","query revision";
"save_reevaluation","write","save a new assessment linked to the old selection, using the revision and optional replacement query reviewed with reevaluate","request id revision title","query dependencies";
"relevance","read","compare current facts with cited dependencies. locate_code, occurrence, order, transfer_cost and reuse_decision set minimum requirements. other purposes compare all facts unless required names a subset. premises can override current facts for a linked item by id","id purpose target current","revision required premises";
"history","read","read earlier versions of one item","id","revision limit offset";
"compare_saved","read","compare selection rows or experiment positions at a fixed view","a b method","revision";
"save_comparison","write","pin comparison inputs, result, method and exclusions","request a b method revision","title dependencies";
"compare","read","evaluate retained values with an explicit comparison method. does not run trials","a b method","";
"save_method","write","store or revise a portable experiment definition without preparing or executing work","request","title id expected_version method definition";
"schedule","read","expand a method or pinned method_id and method_version and preview effects","","method method_id method_version";
"experiment","execute","execute an authorized finite schedule, including approved warmups and checks","request","method method_id method_version preview";
"export","export","write a verified original or portable recording to a new path. never replace a file","request id path","artifact revision";
"restore","write","import a portable recording as evidence. no execution rights transfer","request path","sha256";
"remove_preview","read","show all potentially affected references. specify artifact to remove only that original and retain decoded observations","id","artifact";
"remove","remove","remove the material named by preview only if the full impact still matches","request id preview","";
"quota","write","set the project byte limit","request quota_bytes","";
"recover","control","settle interrupted ownership without retrying or signalling a process","request id","";
}

fn browser_context() -> Value {
    let id = json!({"type":"string","pattern":"^[0-9A-F]{32}$"});
    let selectors = |base: u8| {
        json!({"oneOf":[
                {"maxProperties":base},
                {"required":["frame","frame_loader"],"maxProperties":base+2},
                {"required":["worker"],"maxProperties":base+1},
                {"required":["follow_workers"],"maxProperties":base+1}
        ]})
    };
    json!({
        "type":"object","required":["port","target","loader"],"additionalProperties":false,
        "description":"Select a Chromium page and top loader. Optionally select one nested frame and its loader, one dedicated worker target, or follow page workers.",
        "properties":{
            "port":{"type":"integer","minimum":1,"maximum":65535},
            "lifetime":property("lifetime"),"target":id,"loader":id,"frame":id,"frame_loader":id,"worker":id,
            "follow_workers":{"type":"boolean"}
        },
        "if":{"required":["lifetime"]},"then":selectors(4),"else":selectors(3)
    })
}

fn linux_event(sample: bool) -> Value {
    let name = json!({"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9_-][A-Za-z0-9_.-]*$"});
    let mut fields = json!({"name":name,"pmu":name,"terms":{"type":"object","additionalProperties":{"type":"integer","minimum":0}},
        "privilege_filter":{"enum":["user"]}});
    if !sample {
        fields["privilege_filter"]["enum"] = json!(["user", "kernel", "user_kernel"]);
        fields["group"] = name.clone();
        fields["cpu"] = json!({"type":"integer","minimum":0,"maximum":i32::MAX,"description":"optional logical CPU filter for leader-thread counting. does not pin the task. all group members require the same filter"});
    }
    json!({"description":"select a hardware name or a software_events name from host.profile_sources. sw_ clock periods use ns. scheduler counters require explicit kernel or user_kernel and support counting only","oneOf":[name,{"type":"object","required":["name"],"additionalProperties":false,"properties":fields}]})
}

fn gpu() -> Value {
    json!({"type":"object","additionalProperties":false,"properties":{
        "passes":{"type":"array","minItems":1,"maxItems":32,
            "description":"one Metal stage counter set per pass or comma-free CUDA metric names. a single empty CUDA group requests activity only. additional passes repeat work and require both replay options.",
            "items":{"type":"array","maxItems":128,"uniqueItems":true,"items":{"type":"string","minLength":1,"maxLength":512}}},
        "allow_replay":{"type":"boolean","default":false},
        "max_passes":{"type":"integer","minimum":1,"maximum":32,"default":1}}})
}

fn property(key: &str) -> Value {
    match key {
        "pid" => json!({"type":"integer","minimum":1,"maximum":i32::MAX}),
        "port" => json!({"type":"integer","minimum":1,"maximum":65535}),
        "lifetime" => {
            json!({"type":"string","description":"exact process lifetime from discover.targets.processes"})
        }
        "page" => {
            json!({"type":"string","pattern":"^[0-9A-F]{32}$","description":"one authorized DevTools page target id"})
        }
        "loader" => {
            json!({"type":"string","pattern":"^[0-9A-F]{32}$","description":"optional expected top document loader id. omit to inspect the current document"})
        }
        "workers" => {
            json!({"type":"boolean","description":"allow page-local temporary auto-attachment to dedicated workers without pausing them"})
        }
        "language" => json!({"type":"string","enum":hunin_capture::LANGUAGES}),
        "plan" => {
            let mut plan = json!({"type":"object","description":"mode launch or prepared with argv, or attach with pid. use discover for source ids. rolling accepts max_rows and max_bytes.",
          "properties":{"node_heap_fields":{"type":"array","minItems":1,"maxItems":128,"uniqueItems":true,"items":{"type":"string","pattern":"^[A-Za-z0-9_]{1,128}$"},"description":"native getHeapStatistics fields for node.memory. each is checked on the main isolate before work"},"max_instrumentation":{"type":"integer","minimum":0,"description":"optional caller limit on simultaneous launch instrumentation sources. one slot per launch_instrumentation source. required first then optional in request order. no automatic replay."},"bun_scripts":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":32,"uniqueItems":true,"description":"opt in to Bun loader instrumentation of exact paths in inputs. prepared bun.cpu only. retains source and appends a script ID probe in memory"},"eventpipe_providers":{"type":"array","items":{"type":"object","required":["name","keywords","level"],"properties":{"name":{"type":"string"},"keywords":{"type":"string"},"level":{"type":"integer"}}}},"browser_context":browser_context(),"browser_wait":{"type":"string"},"browser_worker":{"type":"string"},"browser_frame":{"type":"string"},"browser_instrument":{"type":"string"},"gpu":gpu(),"metal_set":{"type":"string","minLength":1,"maxLength":512,"description":"one Metal stage counter set instead of gpu.passes"},"etw_scope":{"enum":["system"]},"etw_io":{"type":"boolean"},"etw_pmcs":{"type":"array","minItems":1,"maxItems":64,"uniqueItems":true,"items":{"type":"integer","minimum":0,"maximum":u32::MAX},"description":"ordered ETW profile source numbers for logical processor counters on CSwitch events. requires etw_scope=system"},"linux_events":{"type":"array","minItems":1,"maxItems":64,"uniqueItems":true,"items":linux_event(false)},"linux_sample":{"type":"object","required":["event","period"],"additionalProperties":false,"properties":{"event":linux_event(true),"period":{"type":"integer","minimum":1,"maximum":9223372036854775807u64},"precise_ip":{"type":"integer","minimum":0,"maximum":3}}},"instruments_tables":{"type":"array","items":{"type":"string","minLength":1,"maxLength":256},"minItems":1,"maxItems":8,"uniqueItems":true},"instruments":{"enum":["time","system","metal","counters"]},"mode":{"enum":["launch","prepared","attach"]},"argv":{"type":"array","items":{"type":"string"}},"redact_args":{"type":"array","items":{"type":"integer","minimum":1}},"pid":{"type":"integer"},"sources":{"type":"array","items":{"oneOf":[{"type":"string"},{"type":"object","required":["id"],"properties":{"id":{"type":"string"},"optional":{"type":"boolean"}}}]}},"interval_ms":{"type":"integer"},"duration_ms":{"type":"integer"},"preparation_ms":{"type":"integer"},"checks":{"type":"object"},"sdk_check_scope":{"type":"object","additionalProperties":{"enum":["latest","one","all"]},"description":"keys must be present in checks.sdk. latest compares the last accepted value. one requires one matching value. all requires every accepted value to match. one and all also require a clean stream at exit"},"env":{"type":"object"},"inputs":{"type":"array"},"browser_page":{"type":"string"},"browser_script":{"type":"string"},"cwd":{"type":"string"},"rolling":{"type":"object"}}});
            plan["properties"]["jfr_metadata"] = json!({"type":"boolean","description":"also invoke jfr metadata after exit to preserve native definitions"});
            plan["properties"]["jfr_tool"] = json!({"type":"string"});
            plan["properties"]["lifetime"] = property("lifetime");
            plan["properties"]["jfr_events"] = json!({"oneOf":[{"enum":["recorded"],"description":"export all recorded events without changing startup settings"},{"type":"array","minItems":1,"maxItems":64,"items":{"oneOf":[{"type":"string"},{"type":"object","required":["name"],"properties":{"name":{"type":"string"},"threshold_ns":{"type":"integer","minimum":0},"period_ns":{"type":"integer","minimum":1},"stackTrace":{"type":"boolean"}},"additionalProperties":false}]}}]});
            plan["properties"]["peers"] = json!({"type":"array","uniqueItems":true,"items":{"type":"integer","minimum":1,"maximum":i32::MAX},"description":"additional PIDs for process accounting"});
            plan["properties"]["descendants"] = json!({"type":"boolean","description":"include observed descendants of the root and peers in process accounting"});
            plan
        }
        "query" => {
            json!({"type":"object","description":"op rows, fields, count, references, exact_count, total, distribution, ranking, paths, gpu, operations, relations, overlap, change, rate, ratio, share, weighted_mean or timeline. relations accepts from, to, node and a returned scope as relation_scope. overlap requires anchor equal to a published span _row. repeat a count selection with op references at its revision to page the full membership. ratios of cumulative fields require separate counter and denominator_counter definitions. select field, unit, where, group_by, interval, measure as applicable. timeline returns _timeline.track, inclusive bounds and span endpoints. pass track unchanged to restrict a query to that track. interval is [start,end) in its time unit. symbols {recording, artifact} selects a retained ELF, dSYM Mach-O or PDB debug file for offline frame lookup"})
        }
        "method" => {
            json!({"type":"object","description":"for execution supply cases [{name,plan}], order, repetitions, budget, optional warmups and checks. for comparisons specify the statistical method"})
        }
        "inspection" => {
            json!({"type":"object","description":"unchanged inspection object from inspect"})
        }
        "retention" => json!({"type":"string","enum":["original","selected"]}),
        "boundary" => json!({"type":"string","enum":["begin","finish"]}),
        "action" => {
            json!({"enum":["stop","terminate","save","add_source","remove_source","pause","stop_admission","cancel"]})
        }
        "required" => json!({"type":"array","items":{"type":"string"},"maxItems":128}),
        "resolution" | "also" | "rows" | "links" | "entries" | "a" | "b" => json!({"type":"array"}),
        "index" | "sequence" | "timeout_ms" | "start_ns" | "end_ns" | "quota_bytes" | "limit"
        | "offset" => {
            json!({"type":"integer","minimum":0})
        }
        "close" | "optional" | "active_only" => json!({"type":"boolean"}),
        "premises" | "completion" | "loss" | "details" | "versions" | "current"
        | "dependencies" | "preview" | "definition" | "report" => {
            json!({"type":"object"})
        }
        "request" => {
            json!({"type":"string","description":"choose a unique id before submission. retry only with identical arguments and the same id"})
        }
        _ => json!({"type":"string"}),
    }
}
pub fn catalog() -> Value {
    Value::Array(OPERATIONS.iter().map(|op|{
        let mut properties=json!({"project":{"type":"string","description":"reject a replaced project when its identity differs"}});
        for k in op.required.split_whitespace().chain(op.optional.split_whitespace()){
            properties[k]=property(k);
        }
        json!({"name":op.name,"effect":op.effect,"description":op.description,"inputSchema":{"type":"object","properties":properties,"required":op.required.split_whitespace().collect::<Vec<_>>(),"additionalProperties":false}})
    }).collect())
}

pub fn validate(name: &str, args: &Value) -> Result<&'static str> {
    let op = OPERATIONS
        .iter()
        .find(|o| o.name == name)
        .context("unknown operation")?;
    for k in op.required.split_whitespace() {
        ensure!(args.get(k).is_some(), "missing {k}");
    }
    for (k, v) in args.as_object().context("expected object")? {
        ensure!(
            k == "project"
                || op
                    .required
                    .split_whitespace()
                    .chain(op.optional.split_whitespace())
                    .any(|s| s == k),
            "unknown argument {k}"
        );
        let valid = match property(k)["type"].as_str() {
            Some("integer") => v.is_u64(),
            Some("object") => v.is_object(),
            Some("array") => v.is_array(),
            Some("boolean") => v.is_boolean(),
            _ => v.is_string(),
        };
        ensure!(valid, "invalid {k}");
    }
    Ok(op.effect)
}
