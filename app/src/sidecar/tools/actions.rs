//! expanded contracts are requested one action at a time and stay out of tools/list.
use super::Result;
use serde_json::{Value, json};

// validation only needs field names. build the sample (including any sdk
// digest) only for the requested guide.
type Example = fn(&str) -> Result<Value>;
type Fields = (&'static str, &'static str, Example, &'static str);

pub(super) struct Action {
    pub key: &'static str,
    pub required: &'static str,
    pub optional: &'static str,
    pub example: Example,
    pub output: &'static str,
}

fn run() -> Value {
    json!({"kind":"run","id":"R","view":"7"})
}
fn entry() -> Value {
    json!({"kind":"entry","id":"E","view":"7"})
}
fn empty(_: &str) -> Result<Value> {
    Ok(json!({}))
}

pub(super) fn branch(tool: &str, action: &str) -> Result<Action> {
    let (key, (required, optional, example, output)) = match tool {
        "hunin_open" => ("details", open(action)?),
        "hunin_publish" => ("details", publish(action)?),
        "hunin_save" => ("body", save(action)?),
        "hunin_measure" => ("intent", measure(action)?),
        "hunin_control" => ("details", control(action)?),
        "hunin_configure" => ("details", configure(action)?),
        "hunin_maintain" => ("details", maintain(action)?),
        _ => return Err("this tool has no action".into()),
    };
    Ok(Action {
        key,
        required,
        optional,
        example,
        output,
    })
}

fn open(action: &str) -> Result<Fields> {
    Ok(match action {
        "measurements" => (
            "",
            "name cursor",
            empty,
            "application output, checks, sdk events or native result. use next as details.cursor for the next sdk page",
        ),
        "functions" => (
            "",
            "offset limit",
            empty,
            "retained cpython self time or go and java sample weights. continue with next_offset",
        ),
        "callers" => (
            "function_id",
            "offset limit",
            |_| Ok(json!({"function_id":1})),
            "retained cpython caller edges for a function id",
        ),
        "http" => (
            "",
            "request offset start",
            empty,
            "node request summaries with next_start or calls for request with next_offset. capture with http enabled",
        ),
        "hotspots" => (
            "",
            "limit",
            empty,
            "node leaf sample ranking with sample identifiers",
        ),
        "evidence" => (
            "sample",
            "",
            |_| Ok(json!({"sample":"sample:0"})),
            "one observed node stack, leaf first",
        ),
        "detail" => (
            "",
            "",
            empty,
            "original evidence at its cited view and current qualifications",
        ),
        "resume" => (
            "",
            "section mode",
            |_| Ok(json!({"section":"questions"})),
            "open questions, effects, disputes and evidence for this inquiry",
        ),
        "refresh" => (
            "since",
            "",
            |_| Ok(json!({"since":"5"})),
            "publication changes after the supplied view",
        ),
        "assess" => (
            "",
            "",
            empty,
            "which conditions changed for the requested use",
        ),
        "targets" => ("", "", empty, "registered target identities and ownership"),
        "sources" => (
            "",
            "",
            empty,
            "source definitions, clock domains, readiness, coverage and cutoffs",
        ),
        "events" => (
            "source",
            "",
            |_| Ok(json!({"source":"S"})),
            "ready, gap and close events in publication order",
        ),
        "records" => (
            "",
            "source schema version filter subject function location operation time",
            |_| Ok(json!({"source":"S","schema":"cache_release","filter":{"cache":"images"}})),
            "typed rows in publication order. use each citation for a larger value",
        ),
        "value" => (
            "offset length",
            "",
            |_| Ok(json!({"offset":0,"length":4096})),
            "base64 bytes, total size and next byte offset for a record or source",
        ),
        "links" => (
            "",
            "direction",
            |_| Ok(json!({"direction":"forward"})),
            "linked records in the requested direction",
        ),
        "stack" => (
            "",
            "",
            empty,
            "observed V8 stack with leaf first, bounded to 64 frames",
        ),
        "mapping" => (
            "line column",
            "",
            |_| Ok(json!({"line":0,"column":2})),
            "original location for a pinned source map header and generated position",
        ),
        "select" => (
            "",
            "quantity spec",
            |_| Ok(json!({"quantity":"encodes"})),
            "selection descriptor, evidence membership, coverage and checks",
        ),
        "series" => (
            "by order inputs",
            "",
            |_| {
                Ok(
                    json!({"by":"input","order":["small","large"],"inputs":[entry(),{"kind":"entry","id":"F","view":"7"}]}),
                )
            },
            "identified measurements grouped by one varying condition",
        ),
        "ratio" => (
            "numerator denominator unit",
            "",
            |_| {
                Ok(
                    json!({"numerator":entry(),"denominator":{"kind":"entry","id":"F","view":"7"},"unit":"bytes/call"}),
                )
            },
            "ratio and qualifications for the selected inputs",
        ),
        "checks" => (
            "",
            "",
            empty,
            "effective contributed checks and available method outputs",
        ),
        "delivery" => (
            "source delivery",
            "",
            |_| Ok(json!({"source":"S","delivery":"D"})),
            "retained batch count and original publication revision",
        ),
        "storage" => (
            "",
            "",
            empty,
            "current project storage inventory and pending effects",
        ),
        "export" => (
            "",
            "refs",
            |_| Ok(json!({"refs":[run(),entry()]})),
            "inline evidence with qualifications, up to 64 references",
        ),
        _ => return Err("unknown open action".into()),
    })
}

fn publish(action: &str) -> Result<Fields> {
    Ok(match action {
        "target" => (
            "id identity",
            "",
            |_| Ok(json!({"id":"screen","identity":{"kind":"display"}})),
            "registration revision for a non-owned target",
        ),
        "source" => (
            "role schemas interpretation",
            "clocks target metadata",
            |_| {
                Ok(
                    json!({"role":"renderer","interpretation":"released cache","schemas":{"cache_release":{"$many":{"cache":"string"}}}}),
                )
            },
            "source identity and registration revision",
        ),
        "ready" => (
            "coverage",
            "",
            |_| Ok(json!({"coverage":{"population":"released caches","boundary":"one preview"}})),
            "readiness revision for this producer",
        ),
        "deliver" => (
            "delivery records",
            "",
            |_| {
                Ok(
                    json!({"delivery":"D","records":[{"id":"1","schema":"cache_release","subject":"preview","payload":{"cache":"images"}}]}),
                )
            },
            "delivery identity, insertion or replay counts and revision",
        ),
        "gap" => (
            "id detail",
            "schemas",
            |_| Ok(json!({"id":"gap1","detail":"buffer full"})),
            "loss notice for the affected schemas",
        ),
        "close" => (
            "outcome schemas",
            "",
            |_| {
                Ok(
                    json!({"outcome":"complete","schemas":{"cache_release":{"retained":1,"dropped":0,"complete":true}}}),
                )
            },
            "source cutoff and final producer status",
        ),
        "context" => (
            "id subject value",
            "corrects",
            |_| Ok(json!({"id":"note","subject":"preview","value":"fixed input"})),
            "contributed context revision",
        ),
        "relationship" => (
            "id kind from to",
            "metadata corrects",
            |_| {
                Ok(
                    json!({"id":"edge","kind":"parent","from":{"kind":"record","run":"R","source":"S","id":"1","view":"7"},"to":{"kind":"record","run":"R","source":"S","id":"2","view":"7"}}),
                )
            },
            "record relationship revision",
        ),
        "check" => (
            "id scope outcome",
            "oracle output corrects",
            |_| Ok(json!({"id":"check","scope":"preview","outcome":"missing"})),
            "independently contributed output verdict",
        ),
        _ => return Err("unknown publication action".into()),
    })
}

fn save(action: &str) -> Result<Fields> {
    Ok(match action {
        "inquiry" => (
            "name metadata",
            "",
            |_| Ok(json!({"name":"why was the export repeated?","metadata":{}})),
            "new investigation id",
        ),
        "note" => (
            "text",
            "",
            |_| Ok(json!({"text":"the fixture keeps both previews"})),
            "note citation",
        ),
        "question" => (
            "text state",
            "answer",
            |_| Ok(json!({"text":"does saving encode twice?","state":"open"})),
            "question and investigation citations",
        ),
        "requirement" => (
            "text scope",
            "",
            |_| Ok(json!({"text":"retain alpha","scope":"export"})),
            "requirement citation",
        ),
        "claim" => (
            "text requires basis",
            "",
            |_| {
                Ok(
                    json!({"text":"the caller may encode twice","basis":"hypothesis","requires":["caller"]}),
                )
            },
            "claim citation with its basis",
        ),
        "decision" => (
            "text requires state",
            "reason",
            |_| Ok(json!({"text":"reuse the preview","state":"proposed","requires":["input"]})),
            "decision citation and state",
        ),
        "association" => (
            "relation",
            "reason",
            |_| Ok(json!({"relation":"labels"})),
            "association and anchor citations",
        ),
        "snapshot" => (
            "subject point facts missing",
            "run definition case",
            |_| {
                Ok(
                    json!({"subject":{"kind":"test","key":"export"},"point":"target","facts":[],"missing":[{"key":"input","reason":"absent"}]}),
                )
            },
            "snapshot citation with unknown conditions preserved",
        ),
        "artifact" => (
            "format bytes",
            "range locator",
            |_| Ok(json!({"format":"text/plain","bytes":"YWJj"})),
            "artifact citation and digest",
        ),
        "materialize" => (
            "artifact bytes",
            "",
            |_| Ok(json!({"artifact":entry(),"bytes":"YWJj"})),
            "retained copy verified against the original digest",
        ),
        "selection" => (
            "view inputs meaning result",
            "method conditions checks evaluation version",
            |_| {
                Ok(
                    json!({"method":"value","version":1,"view":"7","inputs":[{"run":run()}],"conditions":{},"checks":[],"meaning":{"quantity":"encodes"},"result":{"value":1}}),
                )
            },
            "verified selection citation. replace the entire body with a pinned select result",
        ),
        "method" => (
            "origin previous",
            "method artifact bytes length sha256 key run request sources records additions",
            |_| {
                Ok(
                    json!({"origin":"direct","previous":null,"method":{"format":"measurement/1","key":"cache.clear","operation":"clear","driver":{"kind":"probe","name":"fixture","version":"1","collector":"metrics"},"cases":{"fixed":{"expected":{}}},"controls":[],"variables":[],"quantities":{},"schemas":{"released":{"cache":"string"}},"checks":[]}}),
                )
            },
            "new definition citation without execution authority",
        ),
        "retire_method" => (
            "key previous",
            "",
            |_| Ok(json!({"key":"cache.clear","previous":entry()})),
            "retirement citation for the expected head",
        ),
        "batch" => (
            "entries",
            "new_investigation",
            |_| {
                Ok(
                    json!({"entries":[{"kind":"note","version":1,"body":{"text":"fixed export fixture"}}]}),
                )
            },
            "ordered contribution identities in one commit",
        ),
        _ => return Err("unknown contribution kind".into()),
    })
}

fn measure(action: &str) -> Result<Fields> {
    Ok(match action {
        "method" => (
            "kind definition case binding_revision",
            "run investigation selectors lifetime release quantity need population boundary requirements observations limits label",
            |action| {
                Ok(
                    json!({"kind":action,"definition":entry(),"case":"fixed","binding_revision":"H"}),
                )
            },
            "request and run identity for the approved case",
        ),
        "custom" => (
            "kind name input",
            "collector function schemas quantities checks investigation selectors release lifetime digest",
            |_| Ok(json!({"kind":"custom","name":"resize-test","input":"image-set"})),
            "execute the current named SDK workspace once in its selected project context",
        ),
        "one_off" => (
            "kind producer binding_revision input",
            "boundary collector function verified schemas checks quantities build runtime population variable target run investigation selectors lifetime release quantity need requirements observations limits label",
            |action| {
                Ok(
                    json!({"kind":action,"producer":"P","binding_revision":"H","input":"fixture","boundary":"one export","schemas":{"preview":{"saved":"boolean"}}}),
                )
            },
            "request and run identity for the approved producer",
        ),
        "observe" => (
            "kind target observations schedule",
            "label investigation lifetime",
            |action| {
                Ok(
                    json!({"kind":action,"target":{"pid":123,"platform":"linux","name":"worker","start_identity":"instance"},"observations":[{"key":"cpu","need":"delta"}],"schedule":{"count":2,"interval_ms":50}}),
                )
            },
            "borrowed target observations without ownership transfer",
        ),
        "producer" => (
            "kind producer digest input",
            "collector function expected http",
            |_| {
                Ok(
                    json!({"kind":"producer","producer":"fixture","digest":"digest from hunin_find","input":"baseline"}),
                )
            },
            "run one configured producer. find its digest with catalog producers and filters.producer. sdk accepts collector and function. captures accept function and exact expected json, including null. node supports http. read native exit during finalization with lookup.request_id. open measurements for events and output",
        ),
        "profile" => (
            "kind ref mode",
            "source limit",
            |_| Ok(json!({"kind":"profile","ref":run(),"mode":"hotspots","limit":10})),
            "rank hotspots or stacks at the cited view without starting a workload. poll with hunin_open lookup.request_id. cancel with hunin_control using the run and request id as launch",
        ),
        "import" => (
            "kind artifact parser schemas",
            "quantities checks investigation lifetime",
            |action| {
                Ok(
                    json!({"kind":action,"artifact":entry(),"parser":super::super::import::parser(),"schemas":{"message":{"id":"string"}}}),
                )
            },
            "decoded evidence and parser identity without launching a workload",
        ),
        "ordered" => (
            "kind trials",
            "limits lifetime",
            |action| {
                Ok(
                    json!({"kind":action,"trials":[{"request_id":"00000000000000000000000000000002","intent":{"kind":"method","definition":entry(),"case":"fixed","binding_revision":"H"}}]}),
                )
            },
            "coordination receipt with child keys in approved order",
        ),
        _ => return Err("unknown intent kind".into()),
    })
}

fn control(action: &str) -> Result<Fields> {
    Ok(match action {
        "create_run" => (
            "",
            "label conditions investigation",
            |_| Ok(json!({"investigation":"I"})),
            "unused run identity",
        ),
        "stop_admission" => (
            "",
            "",
            empty,
            "stop admitting new trials, leaving admitted work alone",
        ),
        "continue" => (
            "",
            "",
            empty,
            "resume the identified group at the next confirmed position",
        ),
        "reconcile" => (
            "generation view evidence cleanup_complete",
            "",
            |_| Ok(json!({"generation":1,"view":"7","evidence":run(),"cleanup_complete":true})),
            "reconciliation receipt for an uncertain effect. set launch to that effect's request id, including an interrupted stop or cancel",
        ),
        "replay" => (
            "source",
            "",
            |_| Ok(json!({"source":"S"})),
            "import a sealed profile from an interrupted source into the same run without launching anything",
        ),
        "recover" => (
            "",
            "",
            empty,
            "current status, generation and view for the effect identified by launch. recover an interrupted control by its own request id",
        ),
        "release" => ("", "", empty, "release approved work once ready"),
        "sample" => ("", "", empty, "collect one sample from the selected target"),
        "finish" => ("", "", empty, "finish collection and retain the outcome"),
        "detach" => (
            "",
            "",
            empty,
            "stop observation and leave the target running",
        ),
        "cancel" => (
            "",
            "",
            empty,
            "cancel the owned work and report pending cleanup",
        ),
        _ => return Err("unknown control".into()),
    })
}

fn configure(action: &str) -> Result<Fields> {
    Ok(match action {
        "create_project" => (
            "id",
            "",
            |_| Ok(json!({"id":"example"})),
            "new project binding",
        ),
        "edit_project" => (
            "revision metadata",
            "",
            |_| Ok(json!({"revision":"7","metadata":{"fixture":"fixed"}})),
            "updated project metadata revision",
        ),
        "stage_sdk" => (
            "language bundle",
            "runtime browser context name",
            |_| {
                Ok(
                    json!({"language":"javascript","runtime":"node","bundle":hunin_runtimes::sdk::bundle_digest("javascript")?}),
                )
            },
            "editable workspace and helper identity",
        ),
        "edit_context" => (
            "name context revision",
            "",
            |_| {
                Ok(
                    json!({"name":"resize-test","revision":"local revision","context":{"root":"/project"}}),
                )
            },
            "change the local launch context for future uses of a named workspace",
        ),
        "release_sdk" => (
            "workspace",
            "digest",
            |_| Ok(json!({"workspace":"W"})),
            "release the staged workspace after use",
        ),
        "bind" => (
            "producer",
            "proposal definition case digest",
            |_| {
                Ok(
                    json!({"producer":"P","proposal":{"runtime":"node","boundary":"one export","details":{"producer":"P","input":"fixture"}}}),
                )
            },
            "approved local producer and binding revision",
        ),
        "unbind" => (
            "binding_revision",
            "",
            |_| Ok(json!({"binding_revision":"H"})),
            "withdraw local execution authority",
        ),
        _ => return Err("unknown configuration".into()),
    })
}

fn maintain(action: &str) -> Result<Fields> {
    Ok(match action {
        "advance_index" => ("", "", empty, "progress and last complete search cutoff"),
        "rebuild_index" => (
            "",
            "",
            empty,
            "start a replacement projection. advance to finish",
        ),
        "discard_scratch" => (
            "revision scratch",
            "",
            |_| Ok(json!({"revision":"7","scratch":{"name":"capture-1","files":1,"bytes":32}})),
            "discard one reviewed capture directory or verified staging file from a completed import",
        ),
        "retire_project" => (
            "revision",
            "",
            |_| Ok(json!({"revision":"7"})),
            "move the reviewed store out of discovery",
        ),
        "purge_retired" => (
            "revision retirement",
            "",
            |_| Ok(json!({"revision":"7","retirement":"retired-id"})),
            "irreversibly remove the reviewed retired store",
        ),
        _ => return Err("unknown maintenance action".into()),
    })
}
