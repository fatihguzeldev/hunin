//! A fresh stdio process for every operation. The workload's own file is
//! independent of the control journal and tells us how many starts occurred.
use hunin_core::project::Project;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn key() -> String {
    Project::new_id().unwrap()
}
fn invoke(config: &Path, name: &str, args: &Value) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_hunin-mcp"))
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
    fn new(fail: usize) -> Self {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let workload = dir.join("trial.py");
        fs::write(
            &workload,
            format!(
                r#"from pathlib import Path
import time
def run(h):
    log=Path(__file__).with_name('starts')
    with log.open('a') as f:
        f.write('x')
    deadline=time.monotonic()+20
    while log.with_name('gate').exists() and time.monotonic()<deadline:
        time.sleep(0.01)
    time.sleep(0.02)
    if len(log.read_text())=={fail}:
        raise ValueError('stop')
    h.record("sample",{{"ok":True}})
    return True
"#
            ),
        )
        .unwrap();
        let exe = std::env::var_os("HUNIN_PYTHON")
            .map(Into::into)
            .or_else(|| {
                std::env::split_paths(&std::env::var_os("PATH")?)
                    .map(|dir| {
                        dir.join(if cfg!(windows) {
                            "python.exe"
                        } else {
                            "python3"
                        })
                    })
                    .find(|p| p.is_file())
            })
            .unwrap();
        let config = dir.join("host.json");
        fs::write(&config,json!({"data_root":dir,"project":"jobs","grants":["*"],"producers":{"fixed":{"runtime":"python","executable":exe,"workload":workload}}}).to_string()).unwrap();
        let p = Project::create(dir, "jobs").unwrap();
        let project = json!(p.binding());
        let preview = invoke(
            &config,
            "hunin_plan",
            &json!({"project":project,"boundary":"one run","details":{"producer":"fixed","input":"sample","schemas":{"sample":{"ok":"boolean"}}}}),
        );
        assert_eq!(preview["next"]["name"], "hunin_configure", "{preview}");
        let grant = invoke(&config, "hunin_configure", &preview["next"]["arguments"]);
        assert_eq!(grant["status"], "committed", "{grant}");
        Self {
            root,
            project,
            intent: grant["data"]["intent"].clone(),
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
fn stop_admission_then_resume_only_unstarted_trials() {
    let f = Fixture::new(0);
    let gate = f.root.path().join("gate");
    fs::write(&gate, "hold").unwrap();
    let a = f.ordered(3);
    let id = &a["request_id"];
    f.call("hunin_measure", a.clone());
    let end = Instant::now() + Duration::from_secs(15);
    while f.starts() == 0 {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5))
    }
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
fn borrowed_identity_is_inspected_only_when_authorized_and_never_launched() {
    let f = Fixture::new(0);
    let file = f.root.path().join("host.json");
    let pid = std::process::id();
    let instance = hunin_app::borrowed::inspect_process(pid).unwrap();
    let mut config: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    config["targets"] = json!([instance]);
    fs::write(&file, config.to_string()).unwrap();
    let mut q = json!({"target":{"pid":pid,"mode":"observe"},"need":"delta","requirements":{"unit":"ns","kind":"counter"}});
    let unchecked = f.call("hunin_plan", q.clone());
    assert_eq!(unchecked["status"], "incomplete");
    assert!(!unchecked.to_string().contains(&instance.start_identity));
    q["verify_inputs"] = json!(true);
    let plan = f.call("hunin_plan", q.clone());
    assert_eq!(plan["next"]["name"], "hunin_measure", "{plan}");
    let mut a = plan["next"]["arguments"].clone();
    a["wait_ms"] = json!(2000);
    let r = f.call("hunin_measure", a);
    let r = if r["status"] == "terminal" {
        r
    } else {
        f.until(&r["receipt"]["request_id"], "succeeded")
    };
    assert_eq!(r["data"]["ownership"], "borrowed", "{r}");
    assert_eq!(r["observations"]["result"]["coverage"], "observed");
    assert!(instance.same_instance(&hunin_app::borrowed::inspect_process(pid).unwrap()));
    q["need"] = json!("profile");
    q["requirements"] = json!({"basis":"cpu_samples"});
    let unsupported = f.call("hunin_plan", q);
    assert_ne!(unsupported["next"]["name"], "hunin_measure");
    assert_eq!(f.starts(), 0);
}

#[test]
fn manual_approval_is_checked_again_on_release_and_stale_projects_are_rejected() {
    let f = Fixture::new(0);
    let file = f.root.path().join("host.json");
    let original = fs::read(&file).unwrap();
    let mut cfg: Value = serde_json::from_slice(&original).unwrap();
    let mut i = f.intent.clone();
    i["release"] = json!("manual");
    let id = json!(key());
    let a = json!({"request_id":id,"intent":i});
    f.call("hunin_measure", a.clone());
    let live = f.until(&id, "ready");
    // The launch stays gated. A retry can wait longer without changing the intent.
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
    cfg["grants"] = json!(["hunin_open"]);
    fs::write(&file, cfg.to_string()).unwrap();
    let restricted = f.call("hunin_open", json!({"lookup":{"request_id":id}}));
    assert!(restricted.get("control").is_none());
    assert_eq!(restricted["data"]["controls"], json!([]));
    let denied = f.call("hunin_control", release.clone());
    assert_eq!(denied["error"]["code"], "unavailable", "{denied}");
    assert_eq!(f.starts(), 0);
    fs::write(&file, original).unwrap();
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
