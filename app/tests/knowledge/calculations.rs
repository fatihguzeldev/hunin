use super::*;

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
