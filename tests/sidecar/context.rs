use super::{invoke, python, stdio};
use hunin_core::project::Project;
use serde_json::{Value, json};
use std::{fs, path::Path};

#[test]
fn plans_and_bindings_pin_the_selected_checkout_without_running_the_probe() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let host = home.join("config.json");
    fs::write(
        &host,
        json!({"data_root":home,"runtimes":{"python":python::executable()}}).to_string(),
    )
    .unwrap();
    let client = || {
        let mut cmd = stdio::cli();
        cmd.arg(&host);
        cmd
    };
    let ask = |op: &str, args: &Value| invoke(client(), op, args);
    let reject = |op: &str, args: &Value| {
        let response = stdio::call(client(), op, args);
        let v: Value =
            serde_json::from_str(response["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(v["status"], "error", "{v}");
        v
    };
    let id = || Project::new_id().unwrap();
    let project = Project::create(home, "images").unwrap().binding();
    let checkout = home.join("checkout");
    for subdir in ["api", "worker"] {
        let dir = checkout.join(subdir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("pyproject.toml"), "").unwrap();
        fs::write(dir.join("src/images.py"), format!("origin='{subdir}'")).unwrap();
    }
    let context = |target: &str| json!({"root":checkout,"target":target,"modules":{"images":"src/images.py"}});
    let mut plan =
        json!({"project":project,"details":{"language":"python","context":{"root":checkout}}});
    assert_eq!(
        ask("hunin_plan", &plan)["missing"],
        json!(["verify_inputs"])
    );
    plan["verify_inputs"] = json!(true);
    assert_eq!(
        ask("hunin_plan", &plan)["data"]["choices"]["target"],
        json!(["api", "worker"])
    );
    let guide = ask(
        "hunin_guide",
        &json!({"language":"python","runtime":"python","topic":"execution"}),
    );
    let mut discovery = guide["data"]["project"]["preview"]["arguments"].clone();
    discovery["project"] = json!(project);
    discovery["details"]["context"]["root"] = json!(checkout);
    assert_eq!(
        ask("hunin_plan", &discovery)["data"]["choices"]["target"],
        json!(["api", "worker"])
    );
    let mut stage = guide["data"]["next"]["arguments"].clone();
    stage["project"] = json!(project);
    stage["request_id"] = json!(id());
    stage["details"]["context"] = context("api");
    stage["details"]["name"] = json!("resize");
    let w = &ask("hunin_configure", &stage)["data"];
    let root = Path::new(w["path"].as_str().unwrap());
    assert!(!root.starts_with(&checkout));
    fs::write(
        root.join("probe.py"),
        r#"from images import origin
def run(h):
    assert origin == 'worker'
    h.measure('result', 42, 'bytes')
    return True
"#,
    )
    .unwrap();
    let preview = json!({"project":project,"verify_inputs":true,"details":{"custom":"resize"}});
    let stale = ask("hunin_plan", &preview)["next"]["arguments"].clone();
    let bind_plan = json!({"project":project,"verify_inputs":true,"runtime":"python","boundary":"one resize","details":{"input":"image","producer":w["producer"]}});
    let bind = ask("hunin_plan", &bind_plan)["next"]["arguments"].clone();
    assert_eq!(
        ask("hunin_find", &json!({"project":project,"catalog":"custom"}))["data"]["custom"],
        json!(["resize"])
    );
    let mut edit = json!({"action":"edit_context","project":project,"request_id":id(),"details":{"name":"resize","revision":w["revision"],"context":context("worker")}});
    let updated = ask("hunin_configure", &edit);
    assert_eq!(updated["status"], "committed");
    edit["request_id"] = json!(id());
    assert_eq!(
        reject("hunin_configure", &edit)["error"]["code"],
        "conflict"
    );
    assert_eq!(
        reject("hunin_configure", &bind)["error"]["code"],
        "conflict"
    );
    assert_eq!(
        reject("hunin_measure", &stale)["error"]["code"],
        "stale_binding"
    );
    let mut frozen = bind_plan.clone();
    let bind = ask("hunin_plan", &frozen);
    let binding = ask("hunin_configure", &bind["next"]["arguments"]);
    frozen["details"]["producer"] = binding["receipt"]["producer"].clone();
    let current = ask("hunin_plan", &preview);
    let mut args = current["next"]["arguments"].clone();
    args["wait_ms"] = json!(2000);
    let mut result = ask("hunin_measure", &args);
    for _ in 0..12 {
        if result["status"] == "terminal" {
            break;
        }
        result = ask("hunin_measure", &args);
    }
    assert_eq!(result["phase"], "succeeded", "{result}");
    let run = &result["receipt"]["run"];
    let page = ask(
        "hunin_open",
        &json!({"project":project,"action":"measurements","lookup":{"run":run}}),
    );
    assert_eq!(
        page["data"]["events"][0]["measurement"]["name"], "result",
        "{page}"
    );
    let release = json!({"action":"release_sdk","project":project,"request_id":id(),"details":{"workspace":w["workspace"],"digest":current["data"]["digest"]}});
    assert_eq!(ask("hunin_configure", &release)["status"], "committed");
    assert!(!root.exists());
    assert_eq!(ask("hunin_measure", &args)["receipt"]["run"], *run);
    // releasing the editable files must keep the approved snapshot and its checkout.
    let ready = ask("hunin_plan", &frozen);
    let mut once = ready["next"]["arguments"].clone();
    once["wait_ms"] = json!(2000);
    let mut measured = ask("hunin_measure", &once);
    for _ in 0..12 {
        if measured["status"] == "terminal" {
            break;
        }
        measured = ask("hunin_measure", &once);
    }
    assert_eq!(measured["phase"], "succeeded", "{measured}");
    assert_ne!(measured["receipt"]["run"], *run);
    fs::write(checkout.join("worker/src/images.py"), "origin='edited'").unwrap();
    let changed = stdio::call(client(), "hunin_plan", &frozen);
    let reply: Value =
        serde_json::from_str(changed["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(reply["next"].is_null(), "{reply}");
    assert!(reply.to_string().contains("stale_binding"), "{reply}");
}
