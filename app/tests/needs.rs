use hunin_app::needs::*;
use serde_json::{Value, json};

fn one_off() -> Value {
    json!({"quantity":"encodes","need":"exact_count","details":{"producer":"H","quantities":{"encodes":{"source":"probe","schema":"sdk.event","version":1,"field":"value","derive":"value","unit":"count","where":{"name":"encodes","kind":"counter","unit":"count"},"population":"exports","boundary":"one launch","evidence":{"kind":"occurrence_total","coverage":"exhaustive","scope":"all exports","zero":"explicit"}}}}})
}

#[test]
fn proposal_is_stateless_and_reports_nested_conflicts() {
    let p = proposal(&json!({"project":"P","verify_inputs":true,"details":{"input":"F"}})).unwrap();
    assert_eq!(p, json!({"details":{"input":"F"}}));
    let merged = proposal(&json!({"proposal":p,"details":{"producer":"H"}})).unwrap();
    assert_eq!(merged["details"], json!({"input":"F","producer":"H"}));
    let err = proposal(&json!({"proposal":p,"details":{"input":"other"}})).unwrap_err();
    assert_eq!(err.field, [json!("details"), json!("input")]);
    for invalid in [
        json!({"need":"count"}),
        json!({"need":"value","requirements":{"basis":"elapsed"}}),
        json!({"requirements":{}}),
        json!({"observations":[]}),
        json!({"observations":[{"key":"e","need":"events"}],"boundary":"mixed"}),
        json!({"observations":[{"key":"e","need":"events"},{"key":"e","quantity":"Q"}]}),
        json!({"need":"events","requirements":{"fields":["f","f"]}}),
    ] {
        assert!(proposal(&invalid).is_err(), "{invalid}");
    }
}

#[test]
fn no_quantity_guess_or_upgrade_from_samples_and_no_direct_bypass() {
    let q = one_off();
    let mut intent = q["details"].clone();
    intent["quantity"] = q["quantity"].clone();
    intent["need"] = q["need"].clone();
    assert!(check(&intent, None).is_ok());
    intent["quantities"]["encodes"]
        .as_object_mut()
        .unwrap()
        .remove("evidence");
    assert!(check(&intent, None).is_err());
    let request = json!({"runtime":"node","need":"exact_count","quantity":"encodes","target":{"test":"export"}});
    let c = &plan(&request, &[]).unwrap()["data"]["observations"]["result"]["candidates"][0];
    assert_eq!(c["source"], "v8.sample");
    assert_eq!(c["match"], "incompatible");
    let mut method = json!({"ref":{"kind":"entry","id":"m","view":3},"definition":{"key":"method","cases":{"A":{}},"quantities":intent["quantities"]}});
    let pinned =
        json!({"method":method["ref"],"case":"A","need":"exact_count","quantity":"encodes"});
    for (coverage, expected) in [
        ("unknown", "unknown"),
        ("partial", "incompatible"),
        ("exhaustive", "eligible"),
    ] {
        method["definition"]["quantities"]["encodes"]["evidence"] =
            q["details"]["quantities"]["encodes"]["evidence"].clone();
        method["definition"]["quantities"]["encodes"]["evidence"]["coverage"] = json!(coverage);
        let answer = plan(&pinned, &[method.clone()]).unwrap();
        let candidate = &answer["data"]["observations"]["result"]["candidates"][0];
        assert_eq!(candidate["match"], expected);
        assert_eq!(candidate["binding"], "missing");
        assert_eq!(
            check(&pinned, Some(&method["definition"])).is_ok(),
            expected == "eligible"
        );
    }
}

#[test]
fn structured_only_and_multi_question_plans() {
    let mut q = json!({"runtime":"node","details":{"producer":"H","schemas":{"table":{"nested":["boolean"]}}}});
    assert_eq!(plan(&q, &[]).unwrap()["data"]["joint"]["eligible"], true);
    q["observations"] = json!([{"key":"cost","need":"profile","requirements":{"basis":"cpu_samples","group_by":"function"}},{"key":"calls","quantity":"encodes","need":"exact_count"}]);
    q["details"]["quantities"] = one_off()["details"]["quantities"].clone();
    let answer = plan(&q, &[]).unwrap();
    assert_eq!(answer["data"]["joint"]["eligible"], false);
    for (collector, expected) in [("metrics", false), ("cpu", true)] {
        q["details"]["collector"] = json!(collector);
        let p = proposal(&q).unwrap();
        assert_eq!(
            plan(&p, &[]).unwrap()["data"]["joint"]["eligible"],
            expected
        );
    }
    q["details"]["collector"] = json!("made_up");
    assert_eq!(
        proposal(&q).unwrap_err().field,
        [json!("details"), json!("collector")]
    );
    for k in ["calls", "cost"] {
        assert!(
            answer["data"]["observations"][k]["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["match"] == "eligible")
        );
    }
}

#[test]
fn runtime_catalog_cannot_substitute_for_a_bound_collector() {
    let mut i = one_off()["details"].clone();
    i["kind"] = json!("one_off");
    i["runtime"] = json!("node");
    i["observations"] = json!([{"key":"cost","need":"profile","requirements":{"basis":"cpu_samples","group_by":"function"}},{"key":"calls","quantity":"encodes","need":"exact_count"}]);
    for collector in ["metrics", "wall", "calls"] {
        i["collector"] = json!(collector);
        assert!(check(&i, None).is_err());
    }
    i["collector"] = json!("cpu");
    check(&i, None).unwrap();
    i["observations"][0]["requirements"]["basis"] = json!("elapsed");
    assert!(check(&i, None).is_err());
    let method = json!({"driver":{"collector":"calls"}});
    check(
        &json!({"need":"profile","requirements":{"unit":"seconds","basis":"elapsed"}}),
        Some(&method),
    )
    .unwrap();
    assert!(
        check(
            &json!({"need":"profile","requirements":{"unit":"calls","basis":"elapsed"}}),
            Some(&method)
        )
        .is_err()
    );
    assert!(
        check(
            &json!({"need":"profile","requirements":{"group_by":"thread"}}),
            Some(&json!({"driver":{"collector":"wall"}}))
        )
        .is_err()
    );
    assert!(
        check(
            &json!({"need":"events","requirements":{"fields":["thread"],"order":"time"}}),
            Some(&json!({"driver":{"collector":"events"}}))
        )
        .is_ok()
    );
}

fn candidate(q: &Value, source: &str) -> Value {
    let reply = plan(&proposal(q).unwrap(), &[]).unwrap();
    reply["data"]["observations"]["result"]["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| candidate["source"] == source)
        .unwrap_or_else(|| panic!("missing {source} in {reply}"))
        .clone()
}

#[test]
fn only_launch_can_offer_a_runtime_profile_or_release_timer() {
    for (runtime, source) in [
        ("node", "v8.sample"),
        ("bun", "v8.sample"),
        ("deno", "v8.sample"),
        ("python", "python.cprofile-function"),
        ("pypy", "wall.stack"),
        ("ruby", "wall.stack"),
        ("php", "xdebug.cost"),
        ("go", "pprof.sample"),
        ("dotnet", "eventpipe.stack"),
        ("java", "jfr.sample"),
        ("native", "native.sample"),
    ] {
        let q = json!({"runtime":runtime,"need":"profile"});
        assert_eq!(candidate(&q, source)["match"], "eligible", "{runtime}");
        for target in [
            json!({"mode":"observe"}),
            json!({"mode":"attach"}),
            json!({"pid":42}),
            json!({"mode":"import"}),
        ] {
            for need in ["profile", "elapsed", "snapshot"] {
                let request = json!({"runtime":runtime,"target":target,"need":need});
                let answer = plan(&proposal(&request).unwrap(), &[]).unwrap();
                let options = answer["data"]["observations"]["result"]["candidates"]
                    .as_array()
                    .unwrap();
                if need == "snapshot" && target["mode"] != "import" {
                    assert_eq!(options.len(), 1, "{request}");
                    assert_eq!(options[0]["source"], "platform.process_resources");
                } else {
                    assert!(options.is_empty(), "{request}: {options:?}");
                }
            }
        }
    }
}

#[test]
fn all_eight_needs_keep_scope_separate_from_semantic_fit_and_host_readiness() {
    let declared = one_off();
    for need in ["value", "exact_count"] {
        let mut q = declared.clone();
        q["need"] = json!(need);
        assert_eq!(candidate(&q, "probe")["match"], "eligible");
        q["population"] = json!("different subject");
        assert_eq!(candidate(&q, "probe")["match"], "unknown");
        if need == "value" {
            q["requirements"] = json!({"unit":"ns"});
        } else {
            q["details"]["quantities"]["encodes"]["evidence"]["coverage"] = json!("partial");
        }
        assert_eq!(candidate(&q, "probe")["match"], "incompatible");
    }
    for (need, runtime, source, good, bad) in [
        (
            "snapshot",
            "node",
            "platform.process_resources",
            json!({"unit":"bytes"}),
            json!({"unit":"count"}),
        ),
        (
            "delta",
            "node",
            "platform.process_resources",
            json!({"unit":"ns","kind":"counter"}),
            json!({"kind":"gauge"}),
        ),
        (
            "elapsed",
            "node",
            "launch.timer",
            json!({"unit":"ns"}),
            json!({"unit":"ticks"}),
        ),
        (
            "profile",
            "python",
            "wall.stack",
            json!({"basis":"wall_samples","group_by":"function"}),
            json!({"basis":"cpu_samples"}),
        ),
        (
            "events",
            "ruby",
            "ruby.event",
            json!({"fields":["thread"],"order":"time"}),
            json!({"fields":["misspelled"]}),
        ),
        (
            "intervals",
            "node",
            "node.http.request",
            json!({"fields":["id","driver","at_ms","end_ms"],"order":"time"}),
            json!({"fields":["bytes"]}),
        ),
    ] {
        let mut q = json!({"runtime":runtime,"need":need,"requirements":good});
        let c = candidate(&q, source);
        assert_eq!(c["match"], "eligible", "{c}");
        assert_eq!(c["readiness"], "unchecked");
        q["population"] = json!("all requests");
        let c = candidate(&q, source);
        assert_eq!(c["match"], "unknown", "{c}");
        assert!(
            c["missing"]
                .as_array()
                .unwrap()
                .contains(&json!("population"))
        );
        q["requirements"] = bad;
        let c = candidate(&q, source);
        assert_eq!(c["match"], "incompatible", "{c}");
        assert!(c["reason"].is_string());
    }
}

#[test]
fn totals_are_not_events_and_an_sdk_span_has_no_position() {
    let mut i = one_off()["details"].clone();
    i["quantity"] = json!("encodes");
    for need in [
        "events",
        "snapshot",
        "delta",
        "profile",
        "intervals",
        "elapsed",
    ] {
        i["need"] = json!(need);
        assert!(check(&i, None).is_err(), "{need}");
    }
    i["quantities"]["encodes"] = json!({"source":"probe","schema":"sdk.event","version":1,"where":{"kind":"span","unit":"ns","name":"encode"},"field":"value","derive":"value","unit":"ns","population":"exports","boundary":"one launch"});
    check(&i, None).unwrap();
    i["need"] = json!("intervals");
    assert!(check(&i, None).is_err());
    i["need"] = json!("events");
    i["requirements"] = json!({"fields":["kind","value"],"order":"source"});
    i["quantities"]["encodes"] = json!({"source":"probe","schema":"sdk.event","version":1,"where":{"kind":"span","name":"encode"},"derive":"count","unit":"count","population":"exports","boundary":"one launch","evidence":{"kind":"one_per_occurrence","coverage":"partial","scope":"all exports","zero":"empty_stream"}});
    check(&i, None).unwrap();
    i["requirements"]["order"] = json!("time");
    assert!(check(&i, None).is_err());
    i["requirements"]["order"] = json!("source");
    i["requirements"]["coverage"] = json!("exhaustive");
    assert!(check(&i, None).is_err());
}
