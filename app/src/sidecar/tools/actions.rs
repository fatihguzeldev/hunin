//! Expanded contracts are requested one action at a time and stay out of tools/list.
use super::Result;
use serde_json::{Value, json};

pub(super) struct Action {
    pub key: &'static str,
    pub required: &'static str,
    pub optional: &'static str,
    pub example: Value,
    pub output: &'static str,
}

pub(super) fn branch(tool: &str, action: &str) -> Result<Action> {
    let run = json!({"kind":"run","id":"R","view":"7"});
    let record = json!({"kind":"record","run":"R","source":"S","id":"1","view":"7"});
    let entry = json!({"kind":"entry","id":"E","view":"7"});
    let key = match tool {
        "hunin_measure" => "intent",
        "hunin_save" => "body",
        _ => "details",
    };
    let (required, optional, example, output) = match tool {
        "hunin_open" => match action {
            "detail" => (
                "",
                "",
                json!({}),
                "original evidence at its cited view and current qualifications",
            ),
            "resume" => (
                "",
                "section mode",
                json!({"section":"questions"}),
                "open questions, effects, disputes and evidence for this inquiry",
            ),
            "refresh" => (
                "since",
                "",
                json!({"since":"5"}),
                "publication changes after the supplied view",
            ),
            "assess" => (
                "",
                "",
                json!({}),
                "which conditions changed for the requested use",
            ),
            "targets" => (
                "",
                "",
                json!({}),
                "registered target identities and ownership",
            ),
            "sources" => (
                "",
                "",
                json!({}),
                "source definitions, clock domains, readiness, coverage and cutoffs",
            ),
            "events" => (
                "source",
                "",
                json!({"source":"S"}),
                "ready, gap and close events in publication order",
            ),
            "records" => (
                "",
                "source schema version filter subject function location operation time",
                json!({"source":"S","schema":"cache_release","filter":{"cache":"images"}}),
                "typed rows in publication order. use each citation for a larger value",
            ),
            "value" => (
                "offset length",
                "",
                json!({"offset":0,"length":4096}),
                "base64 bytes, total size and next byte offset for a record or source",
            ),
            "links" => (
                "",
                "direction",
                json!({"direction":"forward"}),
                "linked records in the requested direction",
            ),
            "stack" => (
                "",
                "",
                json!({}),
                "observed V8 stack with leaf first, bounded to 64 frames",
            ),
            "mapping" => (
                "line column",
                "",
                json!({"line":0,"column":2}),
                "original location for a pinned source map header and generated position",
            ),
            "select" => (
                "",
                "quantity spec",
                json!({"quantity":"encodes"}),
                "selection descriptor, evidence membership, coverage and checks",
            ),
            "series" => (
                "by order inputs",
                "",
                json!({"by":"input","order":["small","large"],"inputs":[entry,{"kind":"entry","id":"F","view":"7"}]}),
                "identified measurements grouped by one varying condition",
            ),
            "ratio" => (
                "numerator denominator unit",
                "",
                json!({"numerator":entry,"denominator":{"kind":"entry","id":"F","view":"7"},"unit":"bytes/call"}),
                "ratio and qualifications for the selected inputs",
            ),
            "checks" => (
                "",
                "",
                json!({}),
                "effective contributed checks and available method outputs",
            ),
            "delivery" => (
                "source delivery",
                "",
                json!({"source":"S","delivery":"D"}),
                "retained batch count and original publication revision",
            ),
            "storage" => (
                "",
                "",
                json!({}),
                "current project storage inventory and pending effects",
            ),
            "export" => (
                "",
                "refs",
                json!({"refs":[run,entry]}),
                "inline evidence with qualifications, up to 64 references",
            ),
            _ => return Err("unknown open action".into()),
        },
        "hunin_publish" => match action {
            "target" => (
                "id identity",
                "",
                json!({"id":"screen","identity":{"kind":"display"}}),
                "registration revision for a non-owned target",
            ),
            "source" => (
                "role schemas interpretation",
                "clocks target metadata",
                json!({"role":"renderer","interpretation":"released cache","schemas":{"cache_release":{"$many":{"cache":"string"}}}}),
                "source identity and registration revision",
            ),
            "ready" => (
                "coverage",
                "",
                json!({"coverage":{"population":"released caches","boundary":"one preview"}}),
                "readiness revision for this producer",
            ),
            "deliver" => (
                "delivery records",
                "",
                json!({"delivery":"D","records":[{"id":"1","schema":"cache_release","subject":"preview","payload":{"cache":"images"}}]}),
                "delivery identity, insertion or replay counts and revision",
            ),
            "gap" => (
                "id detail",
                "schemas",
                json!({"id":"gap1","detail":"buffer full"}),
                "loss notice for the affected schemas",
            ),
            "close" => (
                "outcome schemas",
                "",
                json!({"outcome":"complete","schemas":{"cache_release":{"retained":1,"dropped":0,"complete":true}}}),
                "source cutoff and final producer status",
            ),
            "context" => (
                "id subject value",
                "corrects",
                json!({"id":"note","subject":"preview","value":"fixed input"}),
                "contributed context revision",
            ),
            "relationship" => (
                "id kind from to",
                "metadata corrects",
                json!({"id":"edge","kind":"parent","from":record,"to":{"kind":"record","run":"R","source":"S","id":"2","view":"7"}}),
                "record relationship revision",
            ),
            "check" => (
                "id scope outcome",
                "oracle output corrects",
                json!({"id":"check","scope":"preview","outcome":"missing"}),
                "independently contributed output verdict",
            ),
            _ => return Err("unknown publication action".into()),
        },
        "hunin_save" => match action {
            "inquiry" => (
                "name metadata",
                "",
                json!({"name":"why was the export repeated?","metadata":{}}),
                "new investigation id",
            ),
            "note" => (
                "text",
                "",
                json!({"text":"the fixture keeps both previews"}),
                "note citation",
            ),
            "question" => (
                "text state",
                "answer",
                json!({"text":"does saving encode twice?","state":"open"}),
                "question and investigation citations",
            ),
            "requirement" => (
                "text scope",
                "",
                json!({"text":"retain alpha","scope":"export"}),
                "requirement citation",
            ),
            "claim" => (
                "text requires basis",
                "",
                json!({"text":"the caller may encode twice","basis":"hypothesis","requires":["caller"]}),
                "claim citation with its basis",
            ),
            "decision" => (
                "text requires state",
                "reason",
                json!({"text":"reuse the preview","state":"proposed","requires":["input"]}),
                "decision citation and state",
            ),
            "association" => (
                "relation",
                "reason",
                json!({"relation":"labels"}),
                "association and anchor citations",
            ),
            "snapshot" => (
                "subject point facts missing",
                "run definition case",
                json!({"subject":{"kind":"test","key":"export"},"point":"target","facts":[],"missing":[{"key":"input","reason":"absent"}]}),
                "snapshot citation with unknown conditions preserved",
            ),
            "artifact" => (
                "format bytes",
                "range locator",
                json!({"format":"text/plain","bytes":"YWJj"}),
                "artifact citation and digest",
            ),
            "materialize" => (
                "artifact bytes",
                "",
                json!({"artifact":entry,"bytes":"YWJj"}),
                "retained copy verified against the original digest",
            ),
            "selection" => (
                "view inputs meaning result",
                "method conditions checks evaluation version",
                json!({"method":"value","version":1,"view":"7","inputs":[{"run":run}],"conditions":{},"checks":[],"meaning":{"quantity":"encodes"},"result":{"value":1}}),
                "verified selection citation. replace the entire body with a pinned select result",
            ),
            "method" => (
                "origin previous",
                "method artifact bytes length sha256 key run request sources records additions",
                json!({"origin":"direct","previous":null,"method":{"format":"measurement/1","key":"cache.clear","operation":"clear","driver":{"kind":"probe","name":"fixture","version":"1","collector":"metrics"},"cases":{"fixed":{"expected":{}}},"controls":[],"variables":[],"quantities":{},"schemas":{"released":{"cache":"string"}},"checks":[]}}),
                "new definition citation without execution authority",
            ),
            "retire_method" => (
                "key previous",
                "",
                json!({"key":"cache.clear","previous":entry}),
                "retirement citation for the expected head",
            ),
            "batch" => (
                "entries",
                "new_investigation",
                json!({"entries":[{"kind":"note","version":1,"body":{"text":"fixed export fixture"}}]}),
                "ordered contribution identities in one commit",
            ),
            _ => return Err("unknown contribution kind".into()),
        },
        "hunin_measure" => match action {
            "method" => (
                "kind definition case binding_revision",
                "run investigation selectors lifetime release quantity need population boundary requirements observations limits label",
                json!({"kind":action,"definition":entry,"case":"fixed","binding_revision":"H"}),
                "request and run identity for the approved case",
            ),
            "one_off" => (
                "kind producer binding_revision input",
                "boundary collector function verified schemas checks quantities build runtime population variable target run investigation selectors lifetime release quantity need requirements observations limits label",
                json!({"kind":action,"producer":"P","binding_revision":"H","input":"fixture","boundary":"one export","schemas":{"preview":{"saved":"boolean"}}}),
                "request and run identity for the approved producer",
            ),
            "observe" => (
                "kind target observations schedule",
                "label investigation lifetime",
                json!({"kind":action,"target":{"pid":123,"platform":"linux","name":"worker","start_identity":"instance"},"observations":[{"key":"cpu","need":"delta"}],"schedule":{"count":2,"interval_ms":50}}),
                "borrowed target observations without ownership transfer",
            ),
            "import" => (
                "kind artifact parser schemas",
                "quantities checks investigation lifetime",
                json!({"kind":action,"artifact":entry,"parser":super::super::import::parser(),"schemas":{"message":{"id":"string"}}}),
                "decoded evidence and parser identity without launching a workload",
            ),
            "ordered" => (
                "kind trials",
                "limits lifetime",
                json!({"kind":action,"trials":[{"request_id":"00000000000000000000000000000002","intent":{"kind":"method","definition":entry,"case":"fixed","binding_revision":"H"}}]}),
                "coordination receipt with child keys in approved order",
            ),
            _ => return Err("unknown intent kind".into()),
        },
        "hunin_control" => match action {
            "create_run" => (
                "",
                "label conditions investigation",
                json!({"investigation":"I"}),
                "unused run identity",
            ),
            "stop_admission" => (
                "",
                "",
                json!({}),
                "stop admitting new trials, leaving admitted work alone",
            ),
            "continue" => (
                "",
                "",
                json!({}),
                "resume the identified group at the next confirmed position",
            ),
            "reconcile" => (
                "generation view evidence cleanup_complete",
                "",
                json!({"generation":1,"view":"7","evidence":run,"cleanup_complete":true}),
                "reconciliation receipt for an uncertain effect",
            ),
            "recover" => (
                "",
                "",
                json!({}),
                "recovery receipt for the specified launch",
            ),
            "release" => ("", "", json!({}), "release approved work once ready"),
            "sample" => (
                "",
                "",
                json!({}),
                "collect one sample from the selected target",
            ),
            "finish" => (
                "",
                "",
                json!({}),
                "finish collection and retain the outcome",
            ),
            "detach" => (
                "",
                "",
                json!({}),
                "stop observation and leave the target running",
            ),
            "cancel" => (
                "",
                "",
                json!({}),
                "cancel the owned work and report pending cleanup",
            ),
            _ => return Err("unknown control".into()),
        },
        "hunin_configure" => match action {
            "create_project" => ("id", "", json!({"id":"example"}), "new project binding"),
            "edit_project" => (
                "revision metadata",
                "",
                json!({"revision":"7","metadata":{"fixture":"fixed"}}),
                "updated project metadata revision",
            ),
            "stage_sdk" => (
                "language bundle",
                "runtime browser",
                json!({"language":"javascript","runtime":"node","bundle":hunin_runtimes::sdk::bundle_digest("javascript")?}),
                "editable workspace and helper identity",
            ),
            "release_sdk" => (
                "workspace",
                "digest",
                json!({"workspace":"W"}),
                "release the staged workspace after use",
            ),
            "bind" => (
                "producer",
                "proposal definition case digest",
                json!({"producer":"P","proposal":{"runtime":"node","boundary":"one export","details":{"producer":"P","input":"fixture"}}}),
                "approved local producer and binding revision",
            ),
            "unbind" => (
                "binding_revision",
                "",
                json!({"binding_revision":"H"}),
                "withdraw local execution authority",
            ),
            _ => return Err("unknown configuration".into()),
        },
        "hunin_maintain" => match action {
            "advance_index" => (
                "",
                "",
                json!({}),
                "progress and last complete search cutoff",
            ),
            "rebuild_index" => (
                "",
                "",
                json!({}),
                "start a replacement projection. advance to finish",
            ),
            "discard_scratch" => (
                "revision scratch",
                "",
                json!({"revision":"7","scratch":{"name":"capture-1","files":1,"bytes":32}}),
                "discard only the reviewed scratch inventory",
            ),
            "retire_project" => (
                "revision",
                "",
                json!({"revision":"7"}),
                "move the reviewed store out of discovery",
            ),
            "purge_retired" => (
                "revision retirement",
                "",
                json!({"revision":"7","retirement":"retired-id"}),
                "irreversibly remove the reviewed retired store",
            ),
            _ => return Err("unknown maintenance action".into()),
        },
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
