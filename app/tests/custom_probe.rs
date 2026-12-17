use hunin_app::probe::{self, ProbeInput, ProbePlan};
use hunin_core::project::Project;
use hunin_runtimes::sdk;
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

fn python() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .flat_map(|dir| {
            if cfg!(windows) {
                [dir.join("python.exe"), dir.join("python3.exe")]
            } else {
                [dir.join("python3"), dir.join("python")]
            }
        })
        .find(|path| path.is_file())
        .unwrap()
}
fn observe(project: &Project, plan: &ProbePlan) -> Value {
    let key = Project::new_id().unwrap();
    let run = || {
        plan.measure_custom(project,project.binding(),key.clone(),ProbeInput{
        input:"fixture".into(),collector:None,function:None,selectors:vec![],verified:Default::default()
    },json!({"schemas":{"summary":{"items":[["string"]]},"release":{"$many":{"bytes":"unsigned"}},"empty":{"$many":{"id":"unsigned"}}}})).unwrap()
    };
    let first = run();
    fs::remove_file(&plan.workload).unwrap();
    assert_eq!(run().run, first.run);
    let report = probe::read(project, &first.run.id, None, None).unwrap();
    assert_eq!(report["application_success"], true, "{report}");
    assert_eq!(report["events"][0]["measurement"]["value"], 0);
    assert_eq!(report["report"]["output"], json!({"done":true}));
    report
}

#[test]
fn malformed_or_incomplete_custom_deliveries_preserve_independent_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("probe.py");
    for (case, statement, valid) in [
        ("type", "h.record('release', {'bytes':'secret'})", false),
        (
            "invalid",
            "h.record('release', {'bytes':float('nan')})",
            false,
        ),
        ("duplicate", "h.record('summary', {'items':[]})", false),
        (
            "completed",
            "h.complete('release'); h.record('release', {'bytes':7})",
            false,
        ),
        ("twice", "h.complete('empty')", false),
        ("incomplete", "pass", true),
        (
            "loss",
            "for i in range(255): h.record('release', {'bytes':i})\n    h.complete('release')",
            true,
        ),
    ] {
        fs::write(
            &work,
            format!(
                r#"def run(h):
    h.counter("count", 0)
    items = [["a"], []]
    h.record("summary", {{"items":items}})
    items[0].clear()
    h.record("release", {{"bytes":0}})
    h.complete("empty")
    {statement}
    return {{"done":True}}
"#
            ),
        )
        .unwrap();
        let plan: ProbePlan = serde_json::from_value(
            json!({"runtime":"python","executable":python(),"workload":work}),
        )
        .unwrap();
        let report = observe(&Project::create(dir.path(), case).unwrap(), &plan);
        let p = Project::open(dir.path(), case).unwrap();
        let run = p.reference(report["run"].as_str().unwrap());
        let source = p.source(&run, report["source"].as_str().unwrap()).unwrap();
        assert_eq!(report["collection_complete"], false, "{case}");
        let view = p.revision().unwrap();
        let receipt = p.delivery(&run, source.id(), "sdk-custom-1", view);
        let row = p.record(&source.record_ref("sdk-custom-0"), None);
        let coverage = p.custom_coverage(&run, source.id(), view).unwrap();
        assert_eq!(coverage["release"]["complete"], false);
        if valid {
            assert_eq!(row.unwrap().payload, json!({"items":[["a"],[]]}));
            assert_eq!(coverage["summary"]["complete"], true);
            assert_eq!(coverage["empty"]["complete"], true);
            assert_eq!(
                coverage["release"]["dropped"],
                if case == "loss" { 1 } else { 0 }
            );
            assert_eq!(
                receipt.unwrap()["records"],
                if case == "loss" { 256 } else { 2 }
            );
        } else {
            assert!(row.is_err() && receipt.is_err(), "{case}");
            assert!(report["custom"]["error"].is_string());
            assert!(!report["custom"].to_string().contains("secret"));
        }
    }
}

#[test]
#[ignore = "requires HUNIN_NODE and HUNIN_CHROMIUM"]
fn node_profiles_and_browser_use_the_same_frozen_report() {
    let dir = tempfile::tempdir().unwrap();
    let node = std::env::var("HUNIN_NODE").unwrap();
    for lang in ["typescript", "browser"] {
        let work = dir.path().join(lang);
        sdk::scaffold(lang, &work).unwrap();
        let file = work.join(if lang == "browser" {
            "probe.html"
        } else {
            "probe.mts"
        });
        let mut options =
            json!({"runtime":"node","profile":true,"executable":node,"workload":file});
        let code = r#"export function run(h) {
            const items = [["original"]]
            h.record("summary", {items})
            items[0][0]="updated"
            h.record("release",{bytes:4096})
            h.complete("release")
            h.complete("empty")
            h.counter("count",0)
            return {done:true}
        }"#;
        if lang == "browser" {
            options["browser"] =
                json!({"kind":"chromium","executable":std::env::var("HUNIN_CHROMIUM").unwrap()});
            let body = fs::read_to_string(&file)
                .unwrap()
                .replace(include_str!("../../runtimes/sdk/probe.mjs"), code);
            fs::write(&file, body).unwrap();
        } else {
            fs::write(&file, code).unwrap();
        }
        let p = Project::create(dir.path(), &format!("p{lang}")).unwrap();
        let report = observe(&p, &serde_json::from_value(options).unwrap());
        let run = p.reference(report["run"].as_str().unwrap());
        let source = p.source(&run, report["source"].as_str().unwrap()).unwrap();
        assert_eq!(
            p.record(&source.record_ref("sdk-custom-0"), None)
                .unwrap()
                .payload,
            json!({"items":[["original"]]})
        );
        assert_eq!(report["custom"]["status"]["empty"]["complete"], true);
    }
}
