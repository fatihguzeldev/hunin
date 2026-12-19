//! per-request stdio client. all assertions use the public tool result.
use hunin_core::{
    control::{Controller, RunIntent},
    project::Project,
    records::{FieldSchema, FieldType, Record, RecordSchema, SourceDefinition},
};
use hunin_runtimes::source_maps::{Binding, BoundMap, digest};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdout, Command, Stdio},
};

const CONFIG: &str = "read-config.json";

struct Client {
    child: Child,
    replies: BufReader<ChildStdout>,
    seq: u32,
    project: Value,
}
impl Client {
    fn new(root: &Path, project: &Value) -> Self {
        let config = root.join(CONFIG);
        std::fs::write(
            &config,
            json!({"data_root":root,"project":project["project"]}).to_string(),
        )
        .unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_hunin"))
            .args(["mcp"])
            .arg(config)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let replies = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            replies,
            seq: 0,
            project: project.clone(),
        }
    }
    fn rpc(&mut self, method: &str, mut params: Value) -> Value {
        self.seq += 1;
        params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}});
        let request = json!({"jsonrpc":"2.0","id":self.seq,"method":method,"params":params});
        writeln!(self.child.stdin.as_mut().unwrap(), "{request}").unwrap();
        let mut line = String::new();
        self.replies.read_line(&mut line).unwrap();
        let result: Value =
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e} after {request}"));
        assert_eq!(result["id"], self.seq, "{result}");
        assert_eq!(result["result"]["resultType"], "complete", "{result}");
        result["result"].clone()
    }
    fn call(&mut self, name: &str, mut a: Value) -> Value {
        a["project"] = self.project.clone();
        let result = self.rpc("tools/call", json!({"name":name,"arguments":a}));
        assert!(result.get("structuredContent").is_none());
        let v: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(result["isError"], v["status"] == "error", "{v}");
        v
    }
    fn ok(&mut self, name: &str, a: Value) -> Value {
        let result = self.call(name, a.clone());
        assert_ne!(result["status"], "error", "{name} {a} returned {result}");
        result
    }
    fn example(&mut self, tool: &str) -> Value {
        let guide = self.ok("hunin_guide", json!({"tool":tool}));
        let example = &guide["data"]["example"];
        assert_eq!(example["name"], tool);
        example["arguments"].clone()
    }
    fn save(&mut self, mut a: Value) -> Value {
        a["request_id"] = json!(id());
        let reply = self.ok("hunin_save", a.clone());
        assert_eq!(reply["status"], "committed");
        assert_eq!(self.ok("hunin_save", a)["receipt"], reply["receipt"]);
        reply["receipt"].clone()
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}
fn id() -> String {
    Project::new_id().unwrap()
}
fn ref_entry(receipt: &Value) -> Value {
    json!({"kind":"entry","id":receipt["entries"][0]["id"],"view":receipt["revision"]})
}

#[test]
fn planning_matches_active_definitions_beyond_compact_rows_and_page_boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    let project = Project::create(tmp.path(), "abc").unwrap();
    let mut client = Client::new(tmp.path(), &json!(project.binding()));
    let schema: Value = (0..95)
        .map(|i| (format!("field_{i:03}"), json!("string")))
        .collect();
    let save = |client: &mut Client, i: usize, operation: &str| {
        let fields = if i < 24 {
            schema.clone()
        } else {
            json!({"cache":"string"})
        };
        let method = json!({"format":"measurement/1","key":format!("cache.{i:03}"),"operation":operation,
            "selectors":[{"kind":"test","key":format!("case{i}")}],
            "driver":{"kind":"probe","name":"fixture","version":"1","collector":"metrics"},
            "cases":{"fixed":{"expected":{}}},"controls":[],"variables":[],"quantities":{},
            "schemas":{"cache_retention":fields},"checks":[]});
        ref_entry(&client.save(
            json!({"kind":"method","body":{"origin":"direct","previous":null,"method":method}}),
        ))
    };
    let browse = json!({"catalog":"capabilities","mode":"browse"});
    let mut refs = Vec::new();
    for i in 0..24 {
        refs.push(save(&mut client, i, &format!("clear{i}")));
    }
    let compact = client.ok("hunin_find", browse.clone());
    let items = compact["data"]["items"].as_array().unwrap();
    assert!(items.iter().any(|i| i["definition"].is_null()));
    for i in 24..38 {
        refs.push(save(&mut client, i, &format!("clear{i}")));
    }
    let view = project.revision().unwrap().to_string();
    for (i, reference) in refs.iter().enumerate() {
        let plan = client.ok(
            "hunin_plan",
            json!({"target":{"operation":format!("clear{i}")}}),
        );
        let candidates = &plan["data"]["observations"]["result"]["candidates"];
        assert_eq!(plan["status"], "complete", "{plan}");
        assert_eq!(plan["view"], view);
        assert!(
            candidates
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["ref"]["id"] == reference["id"]
                    && c["ref"]["view"] == view
                    && c["match"] == "eligible"),
            "{plan}"
        );
    }
    let exact = client.ok("hunin_plan", json!({"target":{"test":"case0"}}));
    assert_eq!(exact["data"]["joint"]["eligible"], true, "{exact}");
    client.save(json!({"kind":"retire_method","body":{"key":"cache.000","previous":refs[0]}}));
    for request in [
        json!({"target":{"operation":"clear0"}}),
        json!({"method":refs[0]}),
        json!({"method":"cache.000"}),
    ] {
        let plan = client.ok("hunin_plan", request);
        assert_eq!(plan["data"]["joint"]["eligible"], false, "{plan}");
    }
    for i in 38..102 {
        save(&mut client, i, "shared");
    }
    let page = client.ok("hunin_find", browse);
    assert!(page["cursor"].is_string(), "{page}");
    let first_page = page["data"]["items"].as_array().unwrap();
    let i = (1..38)
        .find(|&i| {
            !first_page
                .iter()
                .any(|item| item["ref"]["id"] == refs[i]["id"])
        })
        .unwrap();
    let beyond = client.ok("hunin_plan", json!({"target":{"test":format!("case{i}")}}));
    assert_eq!(beyond["data"]["joint"]["eligible"], true, "{beyond}");
    let shared = json!({"target":{"operation":"shared"}});
    let full = client.ok("hunin_plan", shared.clone());
    assert_eq!(full["status"], "complete", "{full}");
    assert!(full["data"].get("more").is_none());
    save(&mut client, 102, "shared");
    let limited = client.ok("hunin_plan", shared);
    assert_eq!(limited["status"], "incomplete", "{limited}");
    assert_eq!(limited["next"]["name"], "hunin_find");
    assert_eq!(limited["missing"], json!(["method"]));
    let selected = client.ok("hunin_plan", json!({"method":"cache.102"}));
    assert_eq!(selected["data"]["joint"]["eligible"], true, "{selected}");
}

#[test]
fn publishing_context_activates_search_but_reading_does_not() {
    let tmp = tempfile::tempdir().unwrap();
    let project = Project::create(tmp.path(), "abc").unwrap();
    let inquiry = project
        .create_investigation("i", "display", json!({}))
        .unwrap();
    project.create_run(&inquiry, "r", json!({})).unwrap();
    let binding = json!(project.binding());
    let connect = || Client::new(tmp.path(), &binding);
    // omitting run prevents a per-run scan from masking an absent index.
    let find = json!({"selector":{"kind":"subject","key":"frame"},"mode":"browse"});
    for _ in 0..2 {
        let reply = connect().ok("hunin_find", find.clone());
        assert_eq!(reply["status"], "incomplete", "{reply}");
        assert_eq!(reply["reasons"], json!(["index unavailable"]), "{reply}");
        assert!(reply["cutoff"].is_null(), "{reply}");
    }
    let mut client = connect();
    let published = client.ok(
        "hunin_publish",
        json!({
            "run":"r","action":"context","details":{"id":"note","subject":"frame","value":1}
        }),
    );
    assert_eq!(published["status"], "committed", "{published}");
    let reply = super::wait_for_index(|| client.ok("hunin_find", find.clone()));
    assert_eq!(
        reply["data"]["items"][0]["ref"],
        json!({
            "kind":"context","run":"r","id":"note","view":published["receipt"]["revision"]
        }),
        "{reply}"
    );
}

#[test]
fn selector_index_tracks_live_writes_and_drains_on_stdin_close() {
    let tmp = tempfile::tempdir().unwrap();
    let project = Project::create(tmp.path(), "abc").unwrap();
    let binding = json!(project.binding());
    let connect = || Client::new(tmp.path(), &binding);
    let selector = json!({"kind":"test","key":"clear"});
    let find = json!({"selector":selector,"mode":"browse"});
    let mut client = connect();
    let inquiry =
        client.save(json!({"kind":"inquiry","body":{"name":"cache clear","metadata":{}}}));
    let question = |text: &str| {
        json!({
            "kind":"question","investigation":inquiry["investigation"],
            "text":text,"selectors":[selector]
        })
    };
    let mut ids = Vec::new();
    for text in ["are images released?", "are fonts released?"] {
        let saved = client.save(question(text));
        ids.insert(0, saved["entries"][0]["id"].clone());
        let reply = super::wait_for_index(|| client.ok("hunin_find", find.clone()));
        assert_eq!(reply["view"], saved["revision"], "{reply}");
        assert_eq!(
            reply["data"]["items"][0]["ref"],
            ref_entry(&saved),
            "{reply}"
        );
    }
    drop(client);

    // this exchange closes stdin before reading the save response.
    let mut cmd = super::stdio::cli();
    cmd.arg(tmp.path().join(CONFIG));
    let mut args = question("are styles released?");
    args["project"] = binding.clone();
    args["request_id"] = json!(id());
    let saved = super::invoke(cmd, "hunin_save", &args);
    assert_eq!(saved["status"], "committed", "{saved}");
    ids.insert(0, saved["receipt"]["entries"][0]["id"].clone());

    let reply = connect().ok("hunin_find", find);
    assert_eq!(reply["status"], "complete", "{reply}");
    assert_eq!(reply["cutoff"], saved["receipt"]["revision"], "{reply}");
    let items = reply["data"]["items"].as_array().unwrap();
    let found: Vec<_> = items.iter().map(|item| item["ref"]["id"].clone()).collect();
    assert_eq!(found, ids, "{reply}");
}

#[test]
fn reopen_contributions_and_reject_stale_reviews_without_relabeling_history() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Project::create(tmp.path(), "abc").unwrap();
    let binding = json!(p.binding());
    let mut c = Client::new(tmp.path(), &binding);
    let tools = c.rpc("tools/list", json!({}));
    assert_eq!(tools["tools"].as_array().unwrap().len(), 11);
    let inquiry = c.save(json!({"kind":"inquiry","body":{"name":"cache clear","metadata":{}}}));
    let home = &inquiry["investigation"];
    assert!(home.is_string(), "{inquiry}");
    let question=c.save(json!({"kind":"question","investigation":home,"text":"are images released?","selectors":[{"kind":"test","key":"clear"}]}));
    let q = ref_entry(&question);
    let note = c.save(json!({"kind":"note","text":"fixture only","on":q}));
    let method = json!({"format":"measurement/1","key":"cache.clear","operation":"clear","driver":{"kind":"probe","name":"fixture","version":"1","collector":"metrics"},"cases":{"fixed":{"expected":{}}},"controls":[],"variables":[],"quantities":{},"schemas":{"cache_retention":{"cache":"string"}},"checks":[]});
    let registered =
        c.save(json!({"kind":"method","body":{"origin":"direct","previous":null,"method":method}}));
    assert_eq!(tools, c.rpc("tools/list", json!({})));
    drop(c);
    let mut c = Client::new(tmp.path(), &binding);
    let old = p.revision().unwrap();
    for action in ["rebuild_index", "advance_index"] {
        let request = json!({"request_id":id(),"action":action});
        let r = c.ok("hunin_maintain", request.clone());
        assert_eq!(r["receipt"]["index"]["complete"], true);
        assert_eq!(r["receipt"], c.ok("hunin_maintain", request)["receipt"]);
    }
    let mut search = c.example("hunin_find");
    search["selector"]["key"] = json!("clear");
    let history = c.ok("hunin_find", search);
    assert_eq!(history["data"]["items"][0]["ref"]["id"], q["id"]);
    let proposal = c.example("hunin_plan");
    let preview = c.ok("hunin_plan", proposal);
    assert_eq!(preview["data"]["joint"]["eligible"], false);
    assert!(preview.get("receipt").is_none());
    let fuzzy = json!({"selector":{"kind":"schema","key":"cache_retentoin"},"scope":"capabilities","match":"fuzzy"});
    let keys = c.ok("hunin_find", fuzzy);
    let exact = &keys["data"]["items"][0]["next"]["arguments"];
    assert_eq!(exact["selector"]["key"], "cache_retention", "{keys}");
    let found = c.ok("hunin_find", exact.clone());
    let head = &found["data"]["items"][0]["ref"];
    assert_eq!(head["id"], ref_entry(&registered)["id"]);
    let pinned = c.ok("hunin_plan", json!({"method":head,"case":"fixed"}));
    assert_eq!(pinned["status"], "incomplete", "{pinned}");
    assert_eq!(
        pinned["data"]["observations"]["result"]["candidates"][0]["match"],
        "eligible"
    );
    for (action, extra) in [
        ("resume", json!({})),
        ("refresh", json!({"since":inquiry["revision"]})),
    ] {
        let v = c.ok(
            "hunin_open",
            json!({"action":action,"lookup":{"investigation":home},"details":extra}),
        );
        assert!(v.to_string().contains(q["id"].as_str().unwrap()), "{v}");
    }
    let opened = c.ok("hunin_open", json!({"ref":ref_entry(&note)}));
    assert_eq!(opened["data"]["original"]["body"]["text"], "fixture only");
    let export = c.ok(
        "hunin_open",
        json!({"action":"export","details":{"refs":[q,ref_entry(&note)]}}),
    );
    assert_eq!(export["data"]["items"].as_array().unwrap().len(), 2);
    assert_eq!(p.revision().unwrap(), old);
    let edit = json!({"action":"edit_project","request_id":id(),"details":{"revision":old.to_string(),"metadata":{"name":"changed"}}});
    c.ok("hunin_configure", edit.clone());
    let mut stale = edit;
    stale["request_id"] = json!(id());
    stale["details"]["metadata"]["name"] = json!("stale");
    assert_eq!(c.call("hunin_configure", stale)["status"], "error");
    assert_eq!(p.metadata().unwrap()["name"], "changed");
    c.save(json!({"kind":"retire_method","body":{"key":"cache.clear","previous":ref_entry(&registered)}}));
    assert_eq!(
        c.ok("hunin_open", json!({"ref":head}))["data"]["status"],
        "superseded"
    );
    let view =
        c.ok("hunin_open", json!({"action":"storage"}))["data"]["storage"]["revision"].clone();
    drop(p);
    let retired = c.ok(
        "hunin_maintain",
        json!({"action":"retire_project","request_id":id(),"details":{"revision":view}}),
    );
    let purge = json!({"action":"purge_retired","request_id":id(),"details":{"revision":view,"retirement":retired["receipt"]["retirement"]}});
    let result = c.ok("hunin_maintain", purge.clone());
    assert_eq!(result["receipt"], c.ok("hunin_maintain", purge)["receipt"]);
}

#[test]
fn frozen_and_run_selections_compare_without_executing_or_changing_the_project() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Project::create(tmp.path(), "abc").unwrap();
    let b = json!(p.binding());
    let i = p.create_investigation("i", "duration", json!({})).unwrap();
    let controller = Controller::new(p.clone());
    let duration = json!({
        "source": "trace", "schema": "event", "version": 1, "where": {},
        "derive": "sum", "population": "observed events", "boundary": "one run",
        "field": "n", "unit": "ns"
    });
    for (r, n) in [("a", 10), ("b", 14), ("c", 6), ("d", 12), ("range", 20)] {
        let run = p
            .create_run(
                &i,
                r,
                json!({"input":"fixed","project.tier":matches!(r,"a"|"c")}),
            )
            .unwrap();
        let request = controller
            .submit_known(
                &Project::new_id().unwrap(),
                RunIntent::Launch {
                    run: run.clone(),
                    arguments: json!({
                        "measurement": {"version": 1, "roles": {"trace": "source"}},
                        "intent": {"quantities": {"duration": duration}}
                    }),
                },
            )
            .unwrap()
            .outcome
            .request;
        let effect = controller.dispatch(&request).unwrap();
        let source = p
            .register_source(
                &run,
                SourceDefinition {
                    id: "trace".into(),
                    target: None,
                    schemas: vec![RecordSchema {
                        name: "event".into(),
                        version: 1,
                        fields: BTreeMap::from([(
                            "n".into(),
                            FieldSchema {
                                kind: FieldType::Unsigned,
                                required: true,
                                unit: Some("ns".into()),
                                meaning: "duration".into(),
                            },
                        )]),
                        description: "one event".into(),
                    }],
                    clocks: vec![],
                    interpretation: "trace/1".into(),
                    metadata: json!({}),
                },
            )
            .unwrap();
        source.ready(json!({})).unwrap();
        let rows = (if r == "range" { 1 } else { n }..=n)
            .map(|x| Record {
                id: x.to_string(),
                schema: "event".into(),
                schema_version: 1,
                subject: "test".into(),
                time: None,
                function: None,
                location: None,
                operation: None,
                payload: json!({"n":x}),
            })
            .collect::<Vec<_>>();
        source.append_batch("batch", &rows).unwrap();
        source
            .close(json!({"complete":true,"exhaustive":true}))
            .unwrap();
        controller
            .complete(
                &request,
                effect.generation,
                true,
                json!({
                    "source": "trace", "collection_complete": true, "application_success": true,
                    "elapsed_ns": n
                }),
            )
            .unwrap();
    }
    let view = p.revision().unwrap().to_string();
    let mut c = Client::new(tmp.path(), &b);
    let select = |r: &str, method: &str| {
        let mut spec = json!({"source":"trace","schema":"event","version":1,"where":{},"derive":method,"population":"observed events","boundary":"one run","unit":"count"});
        if method != "count" {
            spec["field"] = json!("n");
            spec["unit"] = json!("ns");
        }
        json!({"action":"select","ref":{"kind":"run","id":r,"view":view},"details":{"quantity":"duration","spec":spec}})
    };
    for (method, expected) in [("count", 20.), ("mean", 10.5), ("sum", 210.), ("p95", 19.)] {
        let v = c.ok("hunin_open", select("range", method));
        assert_eq!(v["data"]["result"]["value"].as_f64(), Some(expected), "{v}");
    }
    for (key, bad) in [
        ("ref", json!({"kind":"entry","id":"a","view":view})),
        (
            "ref",
            json!({"kind":"run","id":"a","view":view,"project":{"project":"abc","store":"other"}}),
        ),
        ("lookup", json!({"run":"b"})),
    ] {
        let mut query = select("a", "sum");
        query[key] = bad;
        assert_eq!(c.call("hunin_open", query)["status"], "error");
    }
    let mut entries = vec![];
    for r in ["a", "b", "c", "d"] {
        let v = c.ok("hunin_open", select(r, "sum"));
        let receipt = c.save(json!({"kind":"selection","body":v["data"]}));
        entries.push(ref_entry(&receipt));
    }
    drop(c);
    let mut c = Client::new(tmp.path(), &b);
    let before = p.revision().unwrap();
    let assessment = c.ok("hunin_open",json!({"action":"assess","ref":entries[0],"use":"cost","target":{"point":"target","subject":{"kind":"test","key":"fixture"},"facts":[],"missing":[]}}));
    assert!(assessment["data"]["assessment"].is_object(), "{assessment}");
    let mut compare = c.example("hunin_compare");
    compare["baseline"] = json!(entries[..2]);
    compare["changed"] = json!(entries[2..]);
    let answer = c.ok("hunin_compare", compare.clone());
    let result = &answer["data"]["result"];
    for (k, n) in [
        ("baseline_mean", 12.),
        ("changed_mean", 9.),
        ("difference", -3.),
        ("ratio", 0.75),
    ] {
        assert_eq!(
            result[k]
                .as_f64()
                .or_else(|| result[k].as_str()?.parse().ok()),
            Some(n),
            "{answer}"
        );
    }
    let run_ref = |id: &str| json!({"kind": "run", "id": id, "view": before.to_string()});
    let mut live = compare.clone();
    live["baseline"] = json!([run_ref("a"), run_ref("b")]);
    live["changed"] = json!([run_ref("c"), run_ref("d")]);
    let fresh = c.ok("hunin_compare", live.clone());
    assert_eq!(
        fresh["data"]["result"]["difference"], result["difference"],
        "{fresh}"
    );
    let mut mixed = live.clone();
    mixed["changed"] = compare["changed"].clone();
    let answer = c.ok("hunin_compare", mixed.clone());
    assert_eq!(answer["data"]["result"]["difference"], result["difference"]);
    mixed["changed"][0] = entries[0].clone();
    assert_eq!(c.call("hunin_compare", mixed)["status"], "error");
    let mut wrong = compare.clone();
    wrong["quantity"] = json!("other");
    assert_eq!(c.call("hunin_compare", wrong)["status"], "error");
    live["changed"][1]["view"] = json!(view);
    assert_eq!(c.call("hunin_compare", live)["status"], "error");
    let mut grouped = compare.clone();
    grouped["group_by"] = json!("project.tier");
    grouped["controls"] = json!(["host", "input"]);
    let groups = c.ok("hunin_compare", grouped.clone());
    let groups = groups["data"]["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0]["comparison"]["result"]["difference"], "-2.0");
    assert_eq!(groups[1]["comparison"]["result"]["difference"], "-4.0");
    assert_eq!(groups[1]["controls"]["host"], "unobserved");
    grouped["changed"] = json!([entries[2]]);
    let missing = c.ok("hunin_compare", grouped);
    assert_eq!(missing["data"]["groups"][0]["missing"], "changed");
    let mut repeated = compare;
    repeated["changed"][0] = entries[0].clone();
    assert_eq!(c.call("hunin_compare", repeated)["status"], "error");
    // reopen the selections committed over stdio in independent terminal sessions.
    let cli = |args: &[&str]| -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_hunin"))
            .current_dir(tmp.path())
            .args(["--config", "read-config.json", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?} {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    std::fs::write(
        tmp.path().join("sum.json"),
        select("range", "sum")["details"]["spec"].to_string(),
    )
    .unwrap();
    let selected = cli(&[
        "inspect",
        "range",
        "--quantity",
        "duration",
        "--spec",
        "sum.json",
    ]);
    assert_eq!(selected["data"]["result"]["value"].as_f64(), Some(210.));
    let entry = entries[0]["id"].as_str().unwrap();
    std::fs::write(tmp.path().join("order.json"), r#"["fixed","absent"]"#).unwrap();
    std::fs::write(
        tmp.path().join("target.json"),
        json!({"point":"target","subject":{"kind":"test","key":"fixture"},"facts":[],"missing":[]})
            .to_string(),
    )
    .unwrap();
    assert!(
        cli(&[
            "assess",
            &format!("entry:{entry}"),
            "--use",
            "cost",
            "--target",
            "target.json"
        ])["data"]["assessment"]
            .is_object()
    );
    assert_eq!(
        cli(&["ratio", entry, entry, "--unit", "1"])["data"]["result"]["value"].as_f64(),
        Some(1.)
    );
    let grouped = cli(&["series", entry, "--by", "input", "--order", "order.json"]);
    assert_eq!(
        grouped["data"]["result"]["groups"][0]["points"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let ratio=c.ok("hunin_open",json!({"action":"ratio","details":{"numerator":entries[0],"denominator":entries[0],"unit":"1"}}));
    assert!(!ratio["data"]["result"]["value"].is_null());
    let series=c.ok("hunin_open",json!({"action":"series","details":{"by":"input","order":["fixed","absent"],"inputs":entries}}));
    assert_eq!(
        series["data"]["result"]["groups"][0]["points"][1]["replicates"],
        json!([])
    );
    assert_eq!(p.revision().unwrap(), before);
}

#[test]
fn pinned_sample_stack_and_map_do_not_require_a_live_target() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Project::create(tmp.path(), "abc").unwrap();
    let i = p.create_investigation("i", "location", json!({})).unwrap();
    let run = p.create_run(&i, "run", json!({})).unwrap();
    let publish = |id: &str, extraction: &hunin_runtimes::Extraction| {
        let source = p
            .register_source(
                &run,
                SourceDefinition {
                    id: id.into(),
                    target: None,
                    schemas: extraction.schemas.clone(),
                    clocks: extraction.clocks.clone(),
                    interpretation: "fixture".into(),
                    metadata: json!({}),
                },
            )
            .unwrap();
        source.ready(json!({})).unwrap();
        source.append_batch("batch", &extraction.records).unwrap();
        source.close(json!({})).unwrap();
    };
    let node = |id, name: &str, children: &[i32]| {
        json!({
            "id": id, "children": children, "callFrame": {
                "functionName": name, "scriptId": "1", "url": "work.js",
                "lineNumber": 0, "columnNumber": 0
            }
        })
    };
    let profile = json!({
        "nodes": [node(1, "run", &[2]), node(2, "draw", &[])],
        "samples": [2], "timeDeltas": [1], "startTime": 0, "endTime": 1
    });
    let mut sample =
        hunin_runtimes::v8::extract(profile.to_string().as_bytes(), "target", Default::default())
            .unwrap();
    publish("code", &sample);
    let mut edge = sample
        .records
        .iter()
        .find(|r| r.schema == "v8.edge")
        .unwrap()
        .clone();
    edge.id = "extra".into();
    sample.records.push(edge);
    publish("duplicate-parent", &sample);
    sample.records.last_mut().unwrap().payload = json!({"parent": 2, "child": 1, "ordinal": 0});
    publish("cycle", &sample);
    sample.records.pop();
    let node = sample
        .records
        .iter_mut()
        .find(|r| r.id == "node:2")
        .unwrap();
    node.payload["id"] = json!(3);
    publish("wrong-node", &sample);

    let js = b"draw()";
    let map=br#"{"version":3,"file":"work.js","sources":["source.ts"],"names":["draw"],"mappings":"AAAAA"}"#;
    let bound = BoundMap::parse(
        js,
        map,
        &Binding {
            generated_sha256: digest(js),
            map_sha256: digest(map),
        },
        Default::default(),
    )
    .unwrap();
    publish("map", &bound.records("script").unwrap());
    let mut c = Client::new(tmp.path(), &json!(p.binding()));
    let view = p.revision().unwrap().to_string();
    let row = json!({"kind":"record","id":"sample:0","source":"code","run":"run","view":view});
    let proof = c.ok("hunin_open", json!({"action":"stack","ref":row}));
    assert_eq!(proof["data"]["stack"][0]["function"], "draw");
    assert_eq!(proof["data"]["stack"][1]["function"], "run");
    assert_eq!(proof["data"]["truncated"], false);
    for source in ["cycle", "wrong-node", "duplicate-parent"] {
        let mut bad = row.clone();
        bad["source"] = json!(source);
        let reply = c.call("hunin_open", json!({"action":"stack","ref":bad}));
        assert_eq!(reply["status"], "error", "{source}");
    }
    let mapped = c.ok(
        "hunin_open",
        json!({
            "action": "mapping",
            "ref": {"kind": "record", "id": "header", "source": "map", "run": "run", "view": view},
            "details": {"line": 0, "column": 0}
        }),
    );
    assert_eq!(
        mapped["data"]["position"]["source"], "source.ts",
        "{mapped}"
    );
    for (action, details) in [
        ("sources", json!({})),
        ("targets", json!({})),
        ("checks", json!({})),
        ("records", json!({"source":"code","schema":"v8.sample"})),
        ("events", json!({"source":"code"})),
        ("delivery", json!({"source":"code","delivery":"batch"})),
    ] {
        c.ok(
            "hunin_open",
            json!({"action":action,"lookup":{"run":"run"},"details":details}),
        );
    }
    c.ok("hunin_open", json!({"action":"links","ref":row}));
    c.ok(
        "hunin_open",
        json!({"action":"value","ref":row,"details":{"offset":0,"length":10}}),
    );
    assert_eq!(p.revision().unwrap().to_string(), view);
}

#[test]
fn zero_baseline_uses_the_same_undefined_ratio_status_for_run_comparisons() {
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "comparison").unwrap();
    let investigation = project
        .create_investigation("i", "elapsed", json!({}))
        .unwrap();
    let controller = Controller::new(project.clone());
    for (id, elapsed) in [("baseline", 0), ("changed", 42)] {
        let run = project.create_run(&investigation, id, json!({})).unwrap();
        let request = controller
            .submit_known(
                &Project::new_id().unwrap(),
                RunIntent::Launch {
                    run: run.clone(),
                    arguments: json!({
                        "native_command": 1, "language": "rust"
                    }),
                },
            )
            .unwrap()
            .outcome
            .request;
        let effect = controller.dispatch(&request).unwrap();
        let source = project
            .register_source(
                &run,
                SourceDefinition {
                    id: "code".into(),
                    target: None,
                    schemas: vec![],
                    clocks: vec![],
                    interpretation: "fixture".into(),
                    metadata: json!({}),
                },
            )
            .unwrap();
        source.close(json!({"complete": true})).unwrap();
        controller
            .complete(
                &request,
                effect.generation,
                true,
                json!({
                    "elapsed_ns": elapsed, "source": "code", "application_success": true,
                    "collection_complete": true
                }),
            )
            .unwrap();
    }
    let mut client = Client::new(dir.path(), &json!(project.binding()));
    let view = project.revision().unwrap().to_string();
    let result = client.ok(
        "hunin_compare",
        json!({
            "quantity": "capture_elapsed",
            "baseline": [{"kind": "run", "id": "baseline", "view": view}],
            "changed": [{"kind": "run", "id": "changed", "view": view}]
        }),
    );
    assert_eq!(result["data"]["result"]["status"], "undefined_ratio");
    assert_eq!(result["data"]["result"]["ratio"], Value::Null);
}
