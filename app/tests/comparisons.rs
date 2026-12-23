use anyhow::Result;
use hunin_app::run;
use hunin_project::Project;
use serde_json::{Value, json};
use std::path::Path;

fn selection(path: &Path, name: &str, rows: Value, query: Value) -> Result<(Value, Value)> {
    let recording = run(
        path,
        "contribute",
        json!({"request":format!("data-{name}"),"source":"metrics","rows":rows}),
    )?;
    let saved = run(
        path,
        "save",
        json!({"request":format!("save-{name}"),"id":recording["id"],"revision":recording["revision"],"query":query,"title":name,"dependencies":{"driver":"v1"}}),
    )?;
    Ok((saved, recording))
}

#[test]
fn reads_are_fixed_and_save_tracks_transitive_evidence() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path();
    run(path, "init", json!({}))?;
    let (a, recording) = selection(
        path,
        "a",
        json!([{"value":20,"unit":"ms"}]),
        json!({"op":"total"}),
    )?;
    let (b, _) = selection(
        path,
        "b",
        json!([{"value":18,"unit":"ms"}]),
        json!({"op":"total"}),
    )?;
    let args = json!({"a":[{"selection":a["id"]}],"b":[{"selection":b["id"]}],"method":{"planned":true,"independent":true},"revision":b["revision"]});
    let read = run(path, "compare_saved", args.clone())?;
    assert_eq!(read["difference"], -2);
    assert_eq!(read["retrospective"], true);
    assert_eq!(read["requested_method"]["planned"], true);
    assert_eq!(read["a"]["complete"], false);
    assert_eq!(read["inputs"][0]["view"], recording["revision"]);
    assert_eq!(run(path, "status", json!({}))?["revision"], b["revision"]);
    let mut write = args.clone();
    write["request"] = json!("compare");
    write["title"] = json!("old vs new");
    let saved = run(path, "save_comparison", write.clone())?;
    assert_eq!(run(path, "save_comparison", write)?, saved);
    assert_eq!(run(path, "compare_saved", args.clone())?, read);
    let get = json!({"id":saved["id"]});
    let reopened = run(path, "get", get.clone())?;
    assert_eq!(reopened["result"]["difference"], -2);
    assert_eq!(reopened["view"], b["revision"]);
    assert_eq!(reopened["result"]["inputs"], read["inputs"]);
    let preview = run(path, "remove_preview", json!({"id":recording["id"]}))?;
    assert!(
        preview["affected"]
            .as_array()
            .unwrap()
            .contains(&saved["id"])
    );
    run(
        path,
        "remove",
        json!({"request":"delete","id":recording["id"],"preview":preview}),
    )?;
    assert!(run(path, "get", get).is_err());
    assert!(run(path, "compare_saved", args).is_err());
    Ok(())
}

#[test]
fn rejects_forged_or_ambiguous_references_and_mismatched_quantities() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path();
    run(path, "init", json!({}))?;
    let (a, original) = selection(
        path,
        "a",
        json!([{"value":9,"unit":"count"},{"value":7,"unit":"count"}]),
        json!({"op":"rows"}),
    )?;
    let (b, _) = selection(
        path,
        "b",
        json!([{"value":18,"unit":"count"}]),
        json!({"op":"count"}),
    )?;
    let mut args = json!({"a":[{"selection":a["id"]}],"b":[{"selection":b["id"]}],"method":{}});
    assert!(run(path, "compare_saved", args.clone()).is_err());
    args["a"][0]["row"] = json!(1);
    let read = run(path, "compare_saved", args.clone())?;
    assert_eq!(read["a"]["summary"]["median"], 7);
    assert_eq!(read["b"]["summary"]["median"], 1);
    assert_eq!(read["comparable"], false);
    assert!(read["difference"].is_null());
    let second = run(
        path,
        "save",
        json!({"title":"same inputs", "request":"one-more", "id":original["id"], "revision":original["revision"], "query":{"op":"total"}}),
    )?;
    args["b"][0] = json!({"selection":second["id"]});
    assert!(
        run(path, "compare_saved", args.clone())
            .unwrap_err()
            .to_string()
            .contains("observation reused")
    );
    args["b"] = args["a"].clone();
    assert!(run(path, "compare_saved", args.clone()).is_err());
    args["b"][0]["row"] = json!(0);
    args["b"][0]["passed"] = json!(true);
    assert!(run(path, "compare_saved", args.clone()).is_err());
    args["b"][0] = json!({"selection":b["id"]});
    args["revision"] = a["revision"].clone();
    assert!(run(path, "compare_saved", args).is_err());
    Ok(())
}

#[test]
fn attempted_failed_checks_and_unstarted_positions_remain_distinct() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path();
    let mut db = Project::init(path, None)?;
    let schedule = hunin_experiments::schedule(
        &json!({"cases":[{"name":"a","plan":{"mode":"launch"}},{"name":"b","plan":{"mode":"launch"}}],"order":"alternating","repetitions":2,"budget":4}),
    )?;
    let mut history = vec![];
    db.change(|c|{
        let mut links=vec![];
        for (position,duration) in [18,15,21].into_iter().enumerate() {
            let recording=format!("trial-{position}");
            c.put(json!({"id":recording,"kind":"recording","status":"complete"}))?;
            let actual=json!({"recording":recording,"duration_ns":duration,"status":"completed","checks":[{"name":"stdout","passed":position!=2}],"measurement":"complete","preparation":"passed"});
            history.push(hunin_experiments::outcome(&schedule,position,&actual)?);
            links.push(recording);
        }
        c.put(json!({"id":"experiment","kind":"experiment","preview":schedule,"history":history,"status":"partial","links":links,"summary":{"reason":"check failed"}}))?;
        Ok(())
    })?;
    let args = json!({"a":[{"experiment":"experiment","case":"a"}],"b":[{"experiment":"experiment","case":"b"}],"method":{"field":"duration_ns","pair_by":"pair","required_checks":["stdout"]}});
    let read = run(path, "compare_saved", args.clone())?;
    assert_eq!(read["unit"], "ns");
    assert_eq!(read["checks_passed"], false);
    assert_eq!(read["a"]["counts"]["observed"], 2);
    assert_eq!(read["a"]["included"][1]["checks"][0]["passed"], false);
    assert_eq!(read["b"]["counts"]["unstarted"], 1);
    assert_eq!(read["b"]["excluded"][0]["row"]["position"], 3);
    assert_eq!(read["b"]["excluded"][0]["row"]["reason"], "check failed");
    assert_eq!(read["paired"]["pairs"][0]["difference"], -3);
    assert_eq!(read["paired"]["unmatched"].as_array().unwrap().len(), 1);
    assert_eq!(read["decision"], "inconclusive");
    let mut bad = args.clone();
    bad["a"][0]["position"] = json!(1);
    assert!(run(path, "compare_saved", bad).is_err());
    db.change(|c| {
        let mut item = c.get("experiment")?;
        item["status"] = json!("active");
        c.put(item)?;
        Ok(())
    })?;
    assert!(run(path, "compare_saved", args).is_err());
    Ok(())
}

#[test]
fn only_the_predeclared_method_and_exact_positions_can_use_the_interval() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path();
    let mut db = Project::init(path, None)?;
    let method = json!({"field":"duration_ns","unit":"ns","controls":["mode"],"vary":["argv"],
        "required_checks":["stdout"],"confidence":0.95,"pair_by":"pair","independent":true,
        "direction":"lower","tolerance":6,"tolerance_unit":"ns"});
    let case = |name: &str| json!({"name":name,"plan":{"mode":"launch","argv":["run",name],"checks":{"stdout":"verified"}}});
    let schedule =
        hunin_experiments::schedule(&json!({"cases":[case("a"),case("b")],"repetitions":6,
        "comparison":{"a":"a","b":"b","method":method}}))?;
    db.change(|c|{
        let mut links=vec![];
        let mut history=vec![];
        for i in 0..12 {
            let recording=format!("sample-{i}");
            c.put(json!({"id":recording,"kind":"recording","status":"complete"}))?;
            let actual=json!({"recording":recording,"status":"completed","duration_ns":if i%2==0 {10}else{11+i/2},
                "checks":[{"name":"stdout","expected":"verified","actual":"verified","passed":true}],
                "measurement":"complete","preparation":"passed"});
            history.push(hunin_experiments::outcome(&schedule,i,&actual)?);
            links.push(recording);
        }
        c.put(json!({"id":"paired","kind":"experiment","preview":schedule,"history":history,"status":"complete","links":links}))?;
        Ok(())
    })?;
    let args = json!({"a":[{"experiment":"paired","case":"a"}],"b":[{"experiment":"paired","case":"b"}],"method":method});
    let report = run(path, "compare_saved", args.clone())?;
    assert_eq!(
        report["declaration"]["positions"]["b"],
        json!([1, 3, 5, 7, 9, 11])
    );
    assert_eq!(
        report["paired"]["differences"]["interval"]["bounds"],
        json!([1, 6])
    );
    assert_eq!(report["decision"], "within tolerance");
    assert_eq!(report["retrospective"], false);
    let mut save = args.clone();
    save["request"] = json!("paired-result");
    save["revision"] = report["revision"].clone();
    let saved = run(path, "save_comparison", save)?;
    let get = json!({"id":saved["id"]});
    assert_eq!(
        run(path, "get", get.clone())?["result"]["decision"],
        "within tolerance"
    );
    let mut changed = args.clone();
    changed["method"]["tolerance"] = json!(9);
    let other = run(path, "compare_saved", changed)?;
    assert_eq!(other["retrospective"], true);
    assert_eq!(other["decision"], "inconclusive");
    let mut subset = args.clone();
    subset["b"][0]["position"] = json!(1);
    assert_eq!(run(path, "compare_saved", subset)?["retrospective"], true);
    db.change(|c| {
        let mut item = c.get("paired")?;
        item["history"][3]["actual"]["checks"][0]["passed"] = json!(false);
        c.put(item)?;
        Ok(())
    })?;
    let after = run(path, "compare_saved", args)?;
    assert_eq!(after["decision"], "inconclusive");
    assert_eq!(after["checks_passed"], false);
    assert_eq!(
        run(path, "get", get)?["result"]["decision"],
        "within tolerance"
    );
    Ok(())
}
