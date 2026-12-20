//! a fresh stdio process for every operation. the workload's own file is
//! independent of the control journal and tells us how many starts occurred.
mod observation;

use super::python;

use hunin_core::project::Project;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};

fn key() -> String {
    Project::new_id().unwrap()
}
fn invoke(config: &Path, name: &str, args: &Value) -> Value {
    let mut child = super::stdio::cli()
        .arg(config)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let request = json!({"jsonrpc":"2.0","id":key(),"method":"tools/call","params":{"name":name,"arguments":args,
        "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}});
    writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let msg: Value = serde_json::from_slice(&out.stdout).unwrap();
    let reply: Value = serde_json::from_str(
        msg["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{msg}")),
    )
    .unwrap();
    assert_eq!(msg["result"]["isError"], reply["status"] == "error");
    reply
}

struct Fixture {
    root: tempfile::TempDir,
    project: Value,
    intent: Value,
}
impl Fixture {
    fn setup(fail: usize) -> (tempfile::TempDir, Value) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let workload = dir.join("trial.py");
        fs::write(
            &workload,
            format!(
                r#"from pathlib import Path
import time
def run(h=None):
    log=Path(__file__).with_name('starts')
    with log.open('a') as f:
        f.write('x')
    deadline=time.monotonic()+20
    while log.with_name('gate').exists() and time.monotonic()<deadline:
        time.sleep(0.01)
    time.sleep(0.02)
    if len(log.read_text())=={fail}:
        raise ValueError('stop')
    if h is not None:
        h.record("sample",{{"ok":True}})
    return True
"#
            ),
        )
        .unwrap();
        let exe = python::executable();
        let config = dir.join("host.json");
        fs::write(
            &config,
            json!({"data_root":dir,"project":"jobs","producers":{
                "fixed":{"runtime":"python","executable":exe,"workload":workload},
                "capture":{"capture":"python","executable":exe,"workload":workload}
            }})
            .to_string(),
        )
        .unwrap();
        let p = Project::create(dir, "jobs").unwrap();
        (root, json!(p.binding()))
    }
    fn capture() -> Self {
        let (root, project) = Self::setup(0);
        let producer = invoke(
            &root.path().join("host.json"),
            "hunin_find",
            &json!({"project":project,"catalog":"producers","filters":{"producer":"capture"}}),
        );
        assert_eq!(producer["status"], "complete", "{producer}");
        let intent = json!({"kind":"producer","producer":"capture","digest":producer["data"]["digest"],"input":"sample"});
        Self {
            root,
            project,
            intent,
        }
    }
    fn new(fail: usize) -> Self {
        let (root, project) = Self::setup(fail);
        let config = root.path().join("host.json");
        let preview = invoke(
            &config,
            "hunin_plan",
            &json!({"project":project,"boundary":"one run","details":{"producer":"fixed","input":"sample","schemas":{"sample":{"ok":"boolean"}}}}),
        );
        assert_eq!(preview["next"]["name"], "hunin_configure", "{preview}");
        let binding = invoke(&config, "hunin_configure", &preview["next"]["arguments"]);
        assert_eq!(binding["status"], "committed", "{binding}");
        Self {
            root,
            project,
            intent: binding["data"]["intent"].clone(),
        }
    }
    fn call(&self, name: &str, mut a: Value) -> Value {
        a["project"] = self.project.clone();
        invoke(&self.root.path().join("host.json"), name, &a)
    }
    fn starts(&self) -> usize {
        fs::read(self.root.path().join("starts"))
            .unwrap_or_default()
            .len()
    }
    fn hold_first(&self, a: &Value) -> std::path::PathBuf {
        let gate = self.root.path().join("gate");
        fs::write(&gate, "hold").unwrap();
        let started = self.call("hunin_measure", a.clone());
        assert_ne!(started["status"], "error", "{started}");
        let end = Instant::now() + Duration::from_secs(15);
        while self.starts() == 0 {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5))
        }
        gate
    }
    fn until(&self, id: &Value, phase: &str) -> Value {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let r = self.call(
                "hunin_open",
                json!({"lookup":{"request_id":id},"wait_ms":100}),
            );
            if r["phase"] == phase {
                return r;
            }
            assert!(
                !matches!(r["status"].as_str(), Some("error" | "terminal"))
                    && Instant::now() < until,
                "{r}"
            );
        }
    }
    fn ordered(&self, n: usize) -> Value {
        let t = vec![json!({"intent":self.intent}); n];
        let v = self.call("hunin_plan", json!({"trials":t}));
        assert_eq!(v["next"]["name"], "hunin_measure", "{v}");
        v["next"]["arguments"].clone()
    }
}

#[test]
fn concurrent_submissions_recover_after_disconnect_and_file_loss() {
    let f = Fixture::new(0);
    let prepared = f.call("hunin_measure", json!({"intent":f.intent}));
    assert_eq!(
        prepared["error"]["code"], "request_id_required",
        "{prepared}"
    );
    assert_eq!(f.starts(), 0);
    let a = &prepared["next"]["arguments"];
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                let reply = f.call("hunin_measure", a.clone());
                assert_ne!(reply["status"], "error", "{reply}");
            });
        }
    });
    let first = f.until(&a["request_id"], "succeeded");
    assert_eq!(f.starts(), 1);
    let mut changed = a.clone();
    changed["intent"]["input"] = json!("replacement");
    assert_eq!(
        f.call("hunin_measure", changed)["error"]["code"],
        "conflict"
    );
    let second = f.call(
        "hunin_measure",
        json!({"intent":f.intent,"request_id":key()}),
    );
    let other = f.until(&second["receipt"]["request_id"], "succeeded");
    assert_ne!(other["receipt"]["run"], first["receipt"]["run"]);
    fs::remove_file(f.root.path().join("trial.py")).unwrap();
    assert_eq!(f.call("hunin_measure", a.clone()), first);
    assert_eq!(f.starts(), 2);
}

#[test]
fn group_child_collision_is_a_conflict_and_reserves_nothing() {
    let f = Fixture::new(0);
    let original = f.ordered(2);
    let mut invalid = original.clone();
    invalid["intent"]["trials"][1]["request_id"] = original["request_id"].clone();
    let rejected = f.call("hunin_measure", invalid);
    assert_eq!(rejected["error"]["code"], "conflict", "{rejected}");
    assert_eq!(rejected["error"]["commit"], "none");
    assert_eq!(f.starts(), 0);
    let groups = f.call("hunin_find", json!({"catalog":"groups"}));
    assert_eq!(groups["data"]["groups"], json!([]), "{groups}");
    let submitted = f.call("hunin_measure", original.clone());
    assert_ne!(submitted["status"], "error", "{submitted}");
    f.until(&original["request_id"], "succeeded");
    assert_eq!(f.starts(), 2);
}

#[test]
fn ordered_failure_is_a_barrier_and_children_cannot_escape() {
    let f = Fixture::new(4);
    let a = f.ordered(5);
    let id = &a["request_id"];
    let children = &a["intent"]["trials"];
    let submitted = f.call("hunin_measure", a.clone());
    assert_ne!(submitted["status"], "error", "{submitted}");
    assert_eq!(
        f.call("hunin_measure", children[4].clone())["error"]["code"],
        "conflict"
    );
    f.until(id, "stopped");
    assert_eq!(f.starts(), 4);
    let view = f.call("hunin_open", json!({"lookup":{"coordination":id}}));
    for n in 0..5 {
        assert_eq!(
            view["data"]["trials"][n]["request_id"], children[n]["request_id"],
            "{view}"
        );
    }
    assert_eq!(view["data"]["trials"][4]["phase"], "unstarted");
    assert_eq!(f.call("hunin_measure", a.clone())["phase"], "stopped");
    assert_eq!(
        f.call(
            "hunin_control",
            json!({"request_id":key(),"action":"continue","coordination":id})
        )["status"],
        "error"
    );
    assert_eq!(f.starts(), 4);
}

#[test]
fn ordered_capture_keeps_its_output_requirement_when_an_annotation_uses_the_same_name() {
    let f = Fixture::capture();
    let mut group = f.ordered(2);
    group["intent"]["trials"][0]["intent"]["expected"] = json!(false);
    let gate = f.hold_first(&group);
    let first = &group["intent"]["trials"][0]["request_id"];
    let running = f.until(first, "running");
    let run = &running["receipt"]["run"];
    let published = f.call(
        "hunin_publish",
        json!({"action":"context","run":run,
        "details":{"id":"expected","subject":"test","value":"review"}}),
    );
    fs::remove_file(gate).unwrap();
    assert_eq!(published["status"], "committed", "{published}");
    f.until(&group["request_id"], "stopped");
    let result = f.until(first, "succeeded");
    assert_eq!(result["data"]["application_success"], true);
    let check = &result["checks"]["outputs"]["checks"][0];
    assert_eq!(check["mechanism"], "computed", "{result}");
    assert_eq!(check["outcome"], "failed", "{result}");
    let opened = f.call(
        "hunin_open",
        json!({"action":"measurements","lookup":{"run":run}}),
    );
    assert_eq!(opened["data"]["output_check"], "failed", "{opened}");
    assert_eq!(f.call("hunin_measure", group)["phase"], "stopped");
    assert_eq!(f.starts(), 1);
}

#[test]
fn ordered_capture_verifies_workloads_at_planning_admission_and_each_start() {
    let f = Fixture::capture();
    let script = f.root.path().join("trial.py");
    let original = fs::read(&script).unwrap();
    let preview = || {
        f.call(
            "hunin_plan",
            json!({"verify_inputs":true,
        "trials":[{"intent":f.intent},{"intent":f.intent}]}),
        )
    };
    let plan = preview();
    assert_eq!(plan["data"]["effects"]["readiness"], "verified", "{plan}");
    let group = &plan["next"]["arguments"];
    let mut mixed = group.clone();
    mixed["intent"]["trials"][1]["intent"]["digest"] = json!("0".repeat(64));
    let rejected = f.call("hunin_measure", mixed);
    assert_eq!(rejected["error"]["code"], "stale_binding", "{rejected}");
    fs::remove_file(&script).unwrap();
    assert_eq!(preview()["status"], "incomplete");
    let mut changed = original.clone();
    changed.extend_from_slice(b"\n# changed\n");
    fs::write(&script, &changed).unwrap();
    assert_eq!(preview()["status"], "incomplete");
    let rejected = f.call("hunin_measure", group.clone());
    assert_eq!(rejected["error"]["code"], "stale_binding", "{rejected}");
    assert_eq!(f.starts(), 0);
    fs::write(&script, original).unwrap();
    let gate = f.hold_first(group);
    fs::write(&script, changed).unwrap();
    fs::remove_file(gate).unwrap();
    let result = f.until(&group["request_id"], "stopped");
    let trials = &group["intent"]["trials"];
    f.until(&trials[0]["request_id"], "succeeded");
    let second = f.call(
        "hunin_open",
        json!({"lookup":{"request_id":trials[1]["request_id"]}}),
    );
    assert_eq!(second["error"]["code"], "stale_binding", "{second}");
    assert!(second["receipt"].get("run").is_none());
    fs::remove_file(script).unwrap();
    assert_eq!(f.call("hunin_measure", group.clone()), result);
    assert_eq!(f.starts(), 1);
}

#[test]
fn stop_admission_then_resume_only_unstarted_trials() {
    let f = Fixture::new(0);
    let a = f.ordered(3);
    let id = &a["request_id"];
    let gate = f.hold_first(&a);
    let stop = f.call(
        "hunin_control",
        json!({"request_id":key(),"action":"stop_admission","coordination":id}),
    );
    fs::remove_file(gate).unwrap();
    assert_eq!(stop["status"], "committed", "{stop}");
    f.until(id, "stopped");
    assert!(f.starts() < 3);
    let attempts = std::thread::scope(|scope| {
        let handles = [(); 3].map(|_| {
            scope.spawn(|| {
                f.call(
                    "hunin_control",
                    json!({"request_id":key(),"action":"continue","coordination":id}),
                )
            })
        });
        handles.map(|handle| handle.join().unwrap())
    });
    assert_eq!(
        attempts
            .iter()
            .filter(|r| r["status"] == "committed")
            .count(),
        1,
        "{attempts:?}"
    );
    for r in attempts.iter().filter(|r| r["status"] != "committed") {
        assert!(
            matches!(r["error"]["code"].as_str(), Some("busy" | "conflict")),
            "{r}"
        );
    }
    f.until(id, "succeeded");
    assert_eq!(f.starts(), 3);
}

#[test]
fn borrowed_observation_pins_the_live_instance_only_on_explicit_verification() {
    let f = Fixture::new(0);
    let pid = std::process::id();
    let instance = hunin_app::borrowed::inspect_process(pid).unwrap();
    let mut q = json!({"target":{"pid":pid,"mode":"observe"},"need":"delta","requirements":{"unit":"ns","kind":"counter"}});
    let unchecked = f.call("hunin_plan", q.clone());
    assert_eq!(unchecked["status"], "incomplete");
    assert_eq!(unchecked["missing"], json!(["verify_inputs"]));
    assert!(!unchecked.to_string().contains(&instance.start_identity));
    q["verify_inputs"] = json!(true);
    let mut stale = q.clone();
    stale["target"]["start_identity"] = json!("previous-instance");
    assert_eq!(
        f.call("hunin_plan", stale)["error"]["code"],
        "stale_binding"
    );
    let plan = f.call("hunin_plan", q.clone());
    assert_eq!(plan["next"]["name"], "hunin_measure", "{plan}");
    let mut a = plan["next"]["arguments"].clone();
    assert_eq!(a["intent"]["target"], json!(instance));
    let mut bare = a.clone();
    bare["intent"]["target"] = json!({"pid":pid});
    assert_eq!(f.call("hunin_measure", bare)["error"]["commit"], "none");
    let mut replaced = a.clone();
    replaced["intent"]["target"]["start_identity"] = json!("previous-instance");
    let rejected = f.call("hunin_measure", replaced);
    assert_eq!(rejected["error"]["code"], "stale_binding", "{rejected}");
    assert_eq!(rejected["error"]["commit"], "none");
    a["wait_ms"] = json!(2000);
    let r = f.call("hunin_measure", a.clone());
    let r = if r["status"] == "terminal" {
        r
    } else {
        f.until(&r["receipt"]["request_id"], "succeeded")
    };
    assert_eq!(r["data"]["ownership"], "borrowed", "{r}");
    assert_eq!(r["observations"]["result"]["coverage"], "observed");
    assert_eq!(f.call("hunin_measure", a), r);
    assert!(instance.same_instance(&hunin_app::borrowed::inspect_process(pid).unwrap()));
    q["need"] = json!("profile");
    q["requirements"] = json!({"basis":"cpu_samples"});
    let unsupported = f.call("hunin_plan", q);
    assert_ne!(unsupported["next"]["name"], "hunin_measure");
    assert_eq!(f.starts(), 0);
}

#[test]
fn manual_release_requires_the_matching_run_and_project_and_replays_once() {
    let f = Fixture::new(0);
    let file = f.root.path().join("host.json");
    let mut i = f.intent.clone();
    i["release"] = json!("manual");
    let id = json!(key());
    let a = json!({"request_id":id,"intent":i});
    f.call("hunin_measure", a.clone());
    let live = f.until(&id, "ready");
    // the launch stays gated. a retry can wait longer without changing the intent.
    let mut retry = a.clone();
    retry["wait_ms"] = json!(100);
    let start = Instant::now();
    let replay = f.call("hunin_measure", retry);
    assert_eq!(replay["phase"], "ready");
    assert!(start.elapsed() >= Duration::from_millis(100));
    assert_eq!(f.starts(), 0);
    let mut release = live["data"]["controls"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["arguments"]["action"] == "release")
        .unwrap()["arguments"]
        .clone();
    release["request_id"] = json!(key());
    let mut unrelated = release.clone();
    unrelated["request_id"] = json!(key());
    unrelated["run"] = json!(key());
    let rejected = f.call("hunin_control", unrelated);
    assert_eq!(rejected["error"]["code"], "invalid_argument", "{rejected}");
    assert_eq!(f.starts(), 0);
    let ack = f.call("hunin_control", release.clone());
    assert_eq!(ack["phase"], "released", "{ack}");
    f.until(&id, "succeeded");
    assert_eq!(f.call("hunin_control", release), ack);
    assert_eq!(f.starts(), 1);
    let mut wrong = f.project.clone();
    wrong["store_id"] = json!(key());
    let mut wrong_call = a;
    wrong_call["project"] = wrong;
    assert_eq!(
        invoke(&file, "hunin_measure", &wrong_call)["error"]["code"],
        "stale_binding"
    );
    assert_eq!(f.starts(), 1);
}
