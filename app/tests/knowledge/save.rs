use super::*;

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
    assert!(calc.members(&subset, usize::MAX, 1).is_err());
    q["records"][0] = page[1].clone();
    assert!(select_ad_hoc(&p, &run, "duration", &q, view).is_err());
    q["records"][0] = page[0].clone();
    q["records"][0]["source"] = json!("foreign");
    assert!(select_ad_hoc(&p, &run, "duration", &q, view).is_err());
    let mut tampered = selected;
    tampered["inputs"][0]["sha256"] = json!("invalid");
    assert!(calc.members(&tampered, 0, 1).is_err());
}
