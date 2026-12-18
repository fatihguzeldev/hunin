use super::*;
use hunin_app::knowledge::{Calculation, assess, save};
use hunin_core::{compare::CheckOutcome, knowledge::retrieval::Access, project::Reference};
struct Grant(ProjectBinding);
impl Access for Grant {
    fn generation(&self, b: &ProjectBinding) -> Option<u64> {
        (b == &self.0).then_some(7)
    }
    fn permits(&self, _: &Value) -> bool {
        true
    }
}
fn drain(store: &Store) {
    for _ in 0..64 {
        if store.maintain(false).unwrap().complete {
            return;
        }
    }
    panic!("projection did not catch up")
}
pub fn discover(store: &Store, a: &Reference) {
    let p = store.project();
    let v = p.revision().unwrap();
    drain(store);
    let grant = Grant(p.binding());
    let reader = store.reader([4; 32], &grant);
    let search = reader
        .search(&json!({"selector":{"kind":"operation","key":"export"}}))
        .unwrap();
    assert!(search["items"].to_string().contains(&a.id), "{search}");
    assert_eq!(p.revision().unwrap(), v);
    let other = tempfile::tempdir().unwrap();
    let foreign = Store::new(Project::create(other.path(), p.id()).unwrap());
    assert!(foreign.reader([4; 32], &grant).search(&json!({})).is_err());
    assert!(store.receipts(None, None, None, 10).unwrap().is_empty());
}

pub fn resume(store: &Store, a: &Reference, b: &Reference) {
    let p = store.project();
    let v = p.revision().unwrap();
    for run in [a, b] {
        let history = store.snapshots(run, v).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0]["body"]["point"], "preparation");
        let executed = &history[1]["body"];
        assert_eq!(executed["point"], "execution");
        assert!(
            executed["missing"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["key"] == "dependencies" && m["reason"] == "incomplete")
        );
        assert!(
            executed["missing"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["key"] == "build" && m["reason"] == "unverified")
        );
    }
    let mut q = manifest()["quantities"]["encodes"].clone();
    q["source"] = probe::read(p, &a.id, None, None).unwrap()["source"].clone();
    let first = select_ad_hoc(p, a, "encodes", &q, v).unwrap();
    let second = select(p, b, "encodes", v).unwrap();
    let batch = json!({"new_investigation":{"name":"canvas export","metadata":{}},"entries":[
    {"version":1,"kind":"selection","investigation":{"new":true},"body":first},
    {"version":1,"kind":"selection","investigation":{"new":true},"body":second},
    {"version":1,"kind":"decision","investigation":{"new":true},"body":{"state":"proposed","text":"delay encoding until save","requires":["consumer"]},"links":[{"role":"supports","ref":{"kind":"local","slot":0}},{"role":"supports","ref":{"kind":"local","slot":1}}]},
    {"version":1,"kind":"question","investigation":{"new":true},"body":{"state":"open","text":"are transparent pixels preserved?"}}
    ]});
    let receipt = save(store, &p.binding(), &id(), batch).unwrap();
    assert_eq!(receipt["revision"], v + 1);
    drain(store);
    // the next process gets only the selected project, without any run or entry identifiers.
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "journey::recover_export",
            "--nocapture",
        ])
        .env(
            "HUNIN_EXPORT_ROOT",
            p.directory().parent().unwrap().parent().unwrap(),
        )
        .env("HUNIN_EXPORT_SELECTION", json!(p.binding()).to_string())
        .output()
        .unwrap();
    assert!(
        child.status.success()
            && String::from_utf8_lossy(&child.stdout).contains("export verified"),
        "{} {}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    assert_eq!(p.revision().unwrap(), v + 1);
    let check = p
        .record_output_check(b, "rgba", "transparent-pixel", CheckOutcome::Failed)
        .unwrap();
    let revised = select(p, b, "encodes", check).unwrap();
    assert!(
        revised["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["scope"] == "saved" && c["outcome"] == "passed")
    );
    assert!(
        revised["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["scope"] == "transparent-pixel" && c["outcome"] == "failed"),
        "{revised}"
    );
    let answer = json!({"version":1,"kind":"question","investigation":receipt["investigation"],"body":{"state":"answered","text":"are transparent pixels preserved?","answer":"the transparent sample changed"},"links":[{"role":"supports","ref":{"kind":"context","run":b.id,"id":"rgba","view":check}}],"revision_reason":"pixel oracle","replaces":[{"kind":"entry","id":receipt["entries"][3]["id"],"view":v+1}]});
    store
        .write(&p.binding(), &id(), json!({"entries":[answer]}))
        .unwrap();
    let now = p.revision().unwrap();
    assert_eq!(
        store
            .leaves(receipt["entries"][2]["id"].as_str().unwrap(), now)
            .unwrap()[0]["body"]["state"],
        "proposed"
    );
    let snapshot = |value| json!({"point":"target","subject":{"kind":"operation","key":"export"},"facts":[{"key":"consumer","value":value,"basis":"declared","source":{"declaration":true}}],"missing":[]});
    let verdict = assess(
        &snapshot("canvas"),
        &snapshot("live encoded size"),
        &["constraint"],
        &[],
        now,
    )
    .unwrap();
    assert_eq!(verdict["changed"], json!(["consumer"]), "{verdict}");
    assert_eq!(
        store.resolve(&second["inputs"][0]["definition"]).unwrap()["kind"],
        "capability"
    );
    assert_eq!(select(p, b, "encodes", v).unwrap(), second);
}

#[test]
#[ignore = "child process for export recovery tests"]
fn recover_export() {
    let root = std::env::var_os("HUNIN_EXPORT_ROOT").expect("missing parent fixture");
    let binding: ProjectBinding =
        serde_json::from_str(&std::env::var("HUNIN_EXPORT_SELECTION").unwrap()).unwrap();
    let p = Project::open_read_only(root, &binding).unwrap();
    let store = Store::new(p.clone());
    let grant = Grant(binding);
    let reader = store.reader([4; 32], &grant);
    let homes = reader
        .search(&json!({"scope":"investigations","mode":"browse"}))
        .unwrap();
    let receipt = store
        .receipts(None, None, None, 10)
        .unwrap()
        .into_iter()
        .find(|r| r["entries"].as_array().unwrap().len() == 4)
        .unwrap();
    let home = &receipt["investigation"];
    assert!(
        homes.to_string().contains(home.as_str().unwrap()),
        "{homes}"
    );
    let summary = reader.resume(&json!({"investigation":home})).unwrap();
    assert!(summary.to_string().contains("proposed"), "{summary}");
    let questions = reader
        .resume(&json!({"investigation":home,"section":"questions","mode":"browse"}))
        .unwrap();
    assert!(
        questions
            .to_string()
            .contains(receipt["entries"][3]["id"].as_str().unwrap()),
        "{questions}"
    );
    let mut calc = Calculation::new(&p);
    for (slot, n) in [13, 1].into_iter().enumerate() {
        let entry = store
            .entry(
                receipt["entries"][slot]["id"].as_str().unwrap(),
                receipt["revision"].as_u64().unwrap(),
            )
            .unwrap();
        let body = &entry["body"];
        calc.verify(body).unwrap();
        assert_eq!(body["result"]["value"], n);
        assert_eq!(body["checks"].as_array().unwrap().len(), slot);
        assert!(
            body["conditions"]
                .to_string()
                .contains(&digest(if slot == 0 { b"A" } else { b"B" })),
            "{body}"
        );
    }
    println!("export verified");
}
