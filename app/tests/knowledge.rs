use hunin_app::knowledge::{assess, condition_identity, validate_snapshot};
use serde_json::{Value, json};

fn snapshot() -> Value {
    let keys = [
        "build",
        "mapping",
        "driver",
        "dependencies",
        "input",
        "config",
        "runtime",
        "collector",
        "caller",
        "clock",
        "host",
        "warmup",
        "oracle",
        "consumer",
    ];
    json!({"subject":{"kind":"operation","key":"preview"},"point":"execution",
    "run":{"kind":"run","id":"1","view":1},
    "facts":keys.iter().map(|key|json!({"key":key,"value":"A","basis":"observed","source":{"method":"closure/1","role":key}})).collect::<Vec<_>>(),
    "missing":[]})
}

#[test]
fn transfer_is_per_use_and_preserves_all_missing_controls() {
    let original = snapshot();
    let check = |target: &Value, usage: &str| assess(&original, target, &[usage], &[], 5).unwrap();
    let mut now = original.clone();
    now["facts"][8]["value"] = json!("debounce");
    assert_eq!(check(&now, "frequency")["changed"], json!(["caller"]));
    assert_eq!(check(&now, "cost")["state"], "matched");
    now["facts"][3]["value"] = json!("new generated library");
    now["facts"].as_array_mut().unwrap().remove(10);
    let answer = check(&now, "cost");
    assert_eq!(answer["state"], "changed");
    assert_eq!(answer["changed"], json!(["dependencies"]));
    assert_eq!(answer["missing"], json!(["host"]));
    now["facts"][12]["value"] = json!("live_size");
    assert_eq!(check(&now, "constraint")["changed"], json!(["consumer"]));
    for (index, reason, usage) in [
        (3, "incomplete", "operation"),
        (1, "ambiguous", "location"),
        (1, "unstable", "location"),
    ] {
        let mut now = original.clone();
        let key = now["facts"].as_array_mut().unwrap().remove(index)["key"].clone();
        now["missing"] = json!([{"key":key,"reason":reason}]);
        let answer = assess(&now, &now, &[usage], &[], 6).unwrap();
        assert_eq!(answer["state"], "unknown");
        assert_eq!(answer["reasons"][key.as_str().unwrap()], reason);
    }
    let mut prepared = original.clone();
    prepared["point"] = json!("preparation");
    assert_eq!(check(&prepared, "operation")["state"], "unknown");
    assert_eq!(check(&Value::Null, "cost")["state"], "unknown");
    assert_eq!(
        assess(&original, &original, &[], &[], 5).unwrap()["missing"],
        json!(["use"])
    );
}

#[test]
fn facts_are_typed_and_no_client_can_attest_a_host_observation() {
    let mut body = snapshot();
    assert!(validate_snapshot(&body, false).is_err());
    body["facts"][0]["source"] = json!({"declaration":true});
    assert!(validate_snapshot(&body, true).is_err());
    body["facts"][0]["basis"] = json!("declared");
    assert_eq!(
        assess(&body, &body, &["location"], &[], 1).unwrap()["state"],
        "unknown"
    );
    body["missing"] = json!([{"key":"build","reason":"absent"}]);
    assert!(validate_snapshot(&body, true).is_err());
    assert_ne!(
        condition_identity(&[("build".into(), json!(1))].into()).unwrap(),
        condition_identity(&[("build".into(), json!("1"))].into()).unwrap()
    );
}

use hunin_app::knowledge::{Calculation, select_ad_hoc};
use hunin_core::{
    compare::CheckOutcome,
    project::{Project, Reference},
    query::QueryControl,
    records::{FieldSchema, FieldType, Record, RecordSchema, SourceDefinition, SourceHandle},
};
use std::collections::BTreeMap;

fn project() -> (tempfile::TempDir, Project, Reference) {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "performance").unwrap();
    let i = p
        .create_investigation("i", "measurement", json!({}))
        .unwrap();
    (dir, p, i)
}

fn source(p: &Project, run: &Reference, id: &str) -> SourceHandle {
    let source = p
        .register_source(
            run,
            SourceDefinition {
                id: id.into(),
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
                    description: "one row per event".into(),
                }],
                clocks: vec![],
                interpretation: "trace/1".into(),
                metadata: json!({}),
            },
        )
        .unwrap();
    source.ready(json!({})).unwrap();
    source
}

fn record(n: u64) -> Record {
    Record {
        id: n.to_string(),
        schema: "event".into(),
        schema_version: 1,
        subject: "event".into(),
        time: None,
        function: None,
        location: None,
        operation: None,
        payload: json!({"n":n}),
    }
}

fn spec(method: &str) -> Value {
    let mut q = json!({"derive":method,"source":"trace","schema":"event","version":1,"where":{},
        "population":"one observed interval","boundary":"start to end","unit":"count"});
    if method != "count" {
        q["field"] = json!("n");
        q["unit"] = json!("ns");
    }
    q
}

fn close(s: &SourceHandle) -> u64 {
    s.close(json!({"complete":true,"exhaustive":true})).unwrap()
}

#[test]
fn historical_membership_and_calculations_are_independent_of_later_sources() {
    let (_dir, p, i) = project();
    let run = p.create_run(&i, "a", json!({})).unwrap();
    let a = source(&p, &run, "trace");
    let b = source(&p, &run, "late");
    a.append(&(1..=20).map(record).collect::<Vec<_>>()).unwrap();
    let view = close(&a);
    b.append(&[record(41)]).unwrap();
    let end = close(&b);
    for (method, expected) in [
        ("count", json!(20)),
        ("sum", json!(210)),
        ("mean", json!(10.5)),
        ("p95", json!(19)),
        ("value", Value::Null),
    ] {
        let answer = select_ad_hoc(&p, &run, "duration", &spec(method), view).unwrap();
        assert_eq!(answer["result"]["value"], expected);
        assert_eq!(answer["result"]["coverage"], "complete");
        assert_eq!(answer["result"]["included"], 20);
        assert_eq!(answer["inputs"][0]["count"], 20);
        assert_eq!(answer["inputs"][0]["cutoff"], view);
    }
    let mut q = spec("count");
    q["source"] = json!("late");
    let old = select_ad_hoc(&p, &run, "events", &q, view).unwrap();
    assert!(old["result"]["value"].is_null());
    assert_eq!(
        old["inputs"][0]["sha256"],
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        select_ad_hoc(&p, &run, "events", &q, end).unwrap()["result"]["value"],
        1
    );
    q["where"] = json!({"n":"41"});
    assert!(select_ad_hoc(&p, &run, "events", &q, end).is_err());
    assert_eq!(p.revision().unwrap(), end);
}

#[test]
fn audio_deadlines_require_observed_coverage_even_at_zero() {
    let (_dir, p, i) = project();
    let mut runs = Vec::new();
    for (id, buffer, misses, gap) in [
        ("a", 128, 3, false),
        ("b", 256, 0, false),
        ("lost", 256, 0, true),
        ("other", 256, 1, false),
    ] {
        let run = p
            .create_run(
                &i,
                id,
                json!({"project.rate":48000,"project.seconds":60,"project.buffer":buffer,"driver":if id=="other"{"B"}else{"A"}}),
            )
            .unwrap();
        let s = source(&p, &run, "trace");
        if misses != 0 {
            s.append(&(1..=misses).map(record).collect::<Vec<_>>())
                .unwrap();
        }
        if gap {
            s.report_gap("gap", json!({"start":22,"end":25})).unwrap();
        }
        let view = close(&s);
        let selection = select_ad_hoc(&p, &run, "missed deadlines", &spec("count"), view).unwrap();
        assert_eq!(
            selection["result"]["value"],
            if gap { Value::Null } else { json!(misses) }
        );
        assert_eq!(
            selection["result"]["coverage"],
            if gap { "partial" } else { "complete" }
        );
        runs.push(run);
    }
    let view = p.revision().unwrap();
    let trials = runs
        .iter()
        .map(|r| select_ad_hoc(&p, r, "missed deadlines", &spec("count"), view).unwrap())
        .collect::<Vec<_>>();
    let series = Calculation::new(&p)
        .series("project.buffer", &[json!(128), json!(256)], &trials, view)
        .unwrap();
    let groups = series["result"]["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0]["controls"]["driver"], "A");
    assert_eq!(groups[1]["controls"]["driver"], "B");
    assert_eq!(
        groups[0]["points"][0]["replicates"][0]["result"]["value"],
        3
    );
    assert_eq!(
        groups[0]["points"][1]["replicates"][0]["result"]["value"],
        0
    );
    assert!(groups[0]["points"][1]["replicates"][1]["result"]["value"].is_null());
    assert_eq!(series["meaning"]["quantity"], "missed deadlines");
}

#[test]
fn competing_output_checks_and_cancellation_never_certify_a_prefix() {
    let (_dir, p, i) = project();
    let run = p.create_run(&i, "r", json!({})).unwrap();
    let s = source(&p, &run, "trace");
    close(&s);
    p.record_output_check(&run, "one", "pixels", CheckOutcome::Passed)
        .unwrap();
    let view = p
        .record_output_check(&run, "two", "pixels", CheckOutcome::Failed)
        .unwrap();
    let answer = select_ad_hoc(&p, &run, "events", &spec("count"), view).unwrap();
    assert_eq!(answer["checks"].as_array().unwrap().len(), 2);
    assert!(
        answer["checks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["conflict"] == true)
    );
    for elapsed in [false, true] {
        let mut control = QueryControl::default();
        if elapsed {
            control.timeout = std::time::Duration::ZERO
        } else {
            control
                .cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        assert!(
            Calculation::with_control(&p, control)
                .select(&run, "events", Some(&spec("count")), view)
                .is_err()
        );
    }
}

use hunin_app::knowledge::save;
use hunin_core::knowledge::Store;

#[test]
fn trials_preserve_arithmetic_checks_missing_cases_and_unplanned_controls() {
    let (_dir, p, i) = project();
    let mut runs = vec![];
    for (index, n) in [10, 14, 6, 12, 0, 5].into_iter().enumerate() {
        let cache = if index == 3 { "cold" } else { "warm" };
        let edits = if index < 2 { 1 } else { 8 };
        let run=p.create_run(&i,&format!("t{index}"),json!({"project.edits":edits,"project.cache":cache,"project.graph":"g","project.flags":"release","project.output":"digest"})).unwrap();
        let s = source(&p, &run, "trace");
        s.append(&[record(n)]).unwrap();
        close(&s);
        if index == 3 {
            p.record_output_check(&run, "independent", "hash", CheckOutcome::Failed)
                .unwrap();
        }
        runs.push(run);
    }
    let view = p.revision().unwrap();
    let cells = runs
        .iter()
        .map(|r| select_ad_hoc(&p, r, "duration", &spec("value"), view).unwrap())
        .collect::<Vec<_>>();
    let mut calc = Calculation::new(&p);
    let comparison = calc.compare(&cells[..2], &cells[2..4], view).unwrap();
    let result = &comparison["result"];
    assert_eq!(result["baseline_mean"], 12.);
    assert_eq!(result["changed_mean"], 9.);
    assert_eq!(result["difference"], -3.);
    assert_eq!(result["ratio"], 0.75);
    assert_eq!(result["status"], "conditional");
    assert_eq!(comparison["checks"][3][0]["outcome"], "failed");
    assert!(calc.compare(&cells[..2], &cells[1..3], view).is_err());
    let series = calc
        .series(
            "project.edits",
            &[json!(1), json!(4), json!(8)],
            &cells[..4],
            view,
        )
        .unwrap();
    let groups = series["result"]["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(
        groups[0]["points"][0]["replicates"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(groups[0]["points"][1]["replicates"], json!([]));
    assert_eq!(groups[1]["controls"]["project.cache"], "cold");
    calc.verify(&series).unwrap();
    let with_count = |r: &Reference, match_n| {
        let mut q = spec("count");
        q["where"] = json!({"n":match_n});
        select_ad_hoc(&p, r, "count", &q, view).unwrap()
    };
    let empty = with_count(&runs[5], 0);
    let ratio = calc.ratio(&empty, &cells[5], "per ns", view).unwrap();
    assert_eq!(ratio["result"]["value"], 0.);
    let reverse = calc.ratio(&cells[5], &empty, "ns per event", view).unwrap();
    assert!(reverse["result"]["value"].is_null());
    assert_eq!(reverse["result"]["denominator"], 0);
    assert!(calc.ratio(&cells[0], &cells[1], "factor", view).is_err());
    let incompatible = calc.compare(&cells[..2], &[empty], view).unwrap();
    assert_eq!(incompatible["result"]["status"], "incompatible");
    assert!(incompatible["result"]["difference"].is_null());
}

#[test]
fn saved_selection_replays_exact_membership_and_rejects_tampering_atomically() {
    let (_dir, p, i) = project();
    let run = p.create_run(&i, "a", json!({})).unwrap();
    let s = source(&p, &run, "trace");
    let view = s.append(&[record(1), record(2)]).unwrap().revision;
    let answer = select_ad_hoc(&p, &run, "duration", &spec("sum"), view).unwrap();
    s.append(&[record(3)]).unwrap();
    let end = close(&s);
    let store = Store::new(p.clone());
    let batch = json!({"entries":[{"version":1,"kind":"selection","body":answer},
        {"version":1,"kind":"note","links":[{"role":"on","ref":{"kind":"local","slot":0}}],"body":{"text":"Only the first two records were observed."}}]});
    for path in [
        "/entries/0/body/result/value",
        "/entries/0/body/inputs/0/sha256",
        "/entries/0/body/view",
    ] {
        let mut bad = batch.clone();
        *bad.pointer_mut(path).unwrap() = json!(9999);
        assert!(save(&store, &p.binding(), &Project::new_id().unwrap(), bad).is_err());
        assert_eq!(p.revision().unwrap(), end);
    }
    let id = Project::new_id().unwrap();
    let receipt = save(&store, &p.binding(), &id, batch.clone()).unwrap();
    assert_eq!(save(&store, &p.binding(), &id, batch).unwrap(), receipt);
    let body = store
        .entry(
            receipt["entries"][0]["id"].as_str().unwrap(),
            p.revision().unwrap(),
        )
        .unwrap()["body"]
        .clone();
    Calculation::new(&p).verify(&body).unwrap();
    assert_eq!(body["result"]["value"], 3);
    assert_eq!(
        select_ad_hoc(&p, &run, "duration", &spec("sum"), end).unwrap()["result"]["value"],
        6
    );
}

#[test]
fn current_check_branches_and_record_corrections_block_a_saved_comparison() {
    use hunin_core::query::{Context, Origin};
    let (_dir, p, i) = project();
    let store = Store::new(p.clone());
    let mut runs = vec![];
    for name in ["a", "b"] {
        let r = p.create_run(&i, name, json!({})).unwrap();
        let s = source(&p, &r, "trace");
        s.append(&[record(1), record(2)]).unwrap();
        close(&s);
        p.record_output_check(&r, "output", "pixels", CheckOutcome::Passed)
            .unwrap();
        runs.push(r);
    }
    let at = p.revision().unwrap();
    let cells = runs
        .iter()
        .map(|r| select_ad_hoc(&p, r, "per-frame", &spec("sum"), at).unwrap())
        .collect::<Vec<_>>();
    let comparison = Calculation::new(&p)
        .compare(&cells[..1], &cells[1..], at)
        .unwrap();
    let receipt = save(
        &store,
        &p.binding(),
        &Project::new_id().unwrap(),
        json!({"entries":[{"version":1,"kind":"selection","body":comparison}]}),
    )
    .unwrap();
    let initial = receipt["revision"].as_u64().unwrap();
    let saved = json!({"kind":"entry","id":receipt["entries"][0]["id"],"view":initial});
    for (id, result) in [("first", "failed"), ("second", "passed")] {
        p.add_context(
            &runs[0],
            Context {
                id: id.into(),
                subject: "hunin.output-check".into(),
                origin: Origin::Contributed,
                value: json!({"scope":"pixels","outcome":result}),
                corrects: Some("output".into()),
            },
        )
        .unwrap();
    }
    let corrected = source(&p, &runs[0], "replacement");
    corrected.append(&[record(42)]).unwrap();
    let end = close(&corrected);
    let record_ref = |source: &str, id: &str| json!({"kind":"record","run":"a","source":source,"id":id,"view":end});
    store.write(&p.binding(),&Project::new_id().unwrap(),json!({"entries":[{"version":1,"kind":"association",
        "body":{"relation":"correction","reason":"clock recalibrated"},
        "links":[{"role":"on","ref":record_ref("replacement","42")},{"role":"corrects_record","ref":record_ref("trace","2")}]}]})).unwrap();
    let evaluate = |view| {
        Calculation::new(&p)
            .evaluate(&saved, &Value::Null, &["cost"], view)
            .unwrap()
    };
    assert_eq!(evaluate(initial)["corrections"], json!([]));
    let now = evaluate(p.revision().unwrap());
    assert_eq!(now["verified"], false);
    assert_eq!(
        now["corrections"][0]["effective_checks"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(now["corrections"][1]["id"], "2");
    assert_eq!(store.resolve(&saved).unwrap()["body"], comparison);
}

#[test]
fn an_evaluation_target_can_be_published_in_the_same_write_without_moving_the_evidence_view() {
    let (_dir, p, i) = project();
    let store = Store::new(p.clone());
    let run = p.create_run(&i, "run", json!({})).unwrap();
    let s = source(&p, &run, "trace");
    let view = close(&s);
    let mut answer = select_ad_hoc(&p, &run, "events", &spec("count"), view).unwrap();
    let target = json!({"kind":"local","slot":0});
    answer["evaluation"] =
        json!({"use":"constraint","target":target,"as_of":{"view":view,"target":target}});
    let snapshot = json!({"subject":{"kind":"operation","key":"export"},"point":"target","facts":[
        {"key":"consumer","basis":"declared","source":{"declaration":true},"value":"live"}],"missing":[]});
    let batch = json!({"entries":[{"kind":"snapshot","version":1,"body":snapshot},{"kind":"selection","version":1,"body":answer}]});
    let mut bad = batch.clone();
    bad["entries"][1]["body"]["evaluation"]["as_of"]["view"] = json!(view + 1);
    assert!(save(&store, &p.binding(), &Project::new_id().unwrap(), bad).is_err());
    let saved = save(&store, &p.binding(), &Project::new_id().unwrap(), batch).unwrap();
    let entry = store
        .entry(saved["entries"][1]["id"].as_str().unwrap(), view + 1)
        .unwrap();
    assert_eq!(entry["body"]["view"], view);
    let target = &entry["body"]["evaluation"]["target"];
    assert_eq!(target["view"], view + 1);
    assert_eq!(store.resolve(target).unwrap()["body"], snapshot);
    Calculation::new(&p).verify(&entry["body"]).unwrap();
}

#[test]
fn reopening_a_member_page_verifies_all_rows_and_never_broadens_the_scope() {
    let (_dir, p, i) = project();
    let run = p.create_run(&i, "r", json!({})).unwrap();
    let s = source(&p, &run, "trace");
    s.append(&[record(3), record(1), record(2)]).unwrap();
    let view = close(&s);
    let mut q = spec("sum");
    q["subject"] = json!("event");
    let selected = select_ad_hoc(&p, &run, "duration", &q, view).unwrap();
    let mut calc = Calculation::new(&p);
    let page = calc.members(&selected, 1, 2).unwrap();
    assert_eq!(page[0]["id"], "1");
    assert_eq!(page[1]["id"], "2");
    q["records"] = json!(page);
    let subset = select_ad_hoc(&p, &run, "duration", &q, view).unwrap();
    assert_eq!(subset["result"]["value"], 3);
    assert_eq!(calc.members(&subset, 0, 256).unwrap(), page);
    assert!(calc.members(&subset, 0, 257).is_err());
    q["records"][0] = page[1].clone();
    assert!(select_ad_hoc(&p, &run, "duration", &q, view).is_err());
    q["records"][0] = page[0].clone();
    q["records"][0]["source"] = json!("foreign");
    assert!(select_ad_hoc(&p, &run, "duration", &q, view).is_err());
    let mut tampered = selected;
    tampered["inputs"][0]["sha256"] = json!("invalid");
    assert!(calc.members(&tampered, 0, 1).is_err());
}
