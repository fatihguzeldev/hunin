//! Bind an analysis to scheduled positions before any preparation or launch.
use super::{compare::key_list, validate_keys, workload};
use anyhow::{Context, Result, ensure};
use hunin_analysis::{distribution, numeric};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn check_count(trial: &Value, checks: &[Value], name: &str) -> usize {
    let actual = &trial["plan"]["checks"];
    let from_plan = match name.strip_prefix("sdk.") {
        Some(key) => actual["sdk"].get(key).is_some(),
        None => name != "sdk" && actual.get(name).is_some(),
    };
    usize::from(from_plan)
        + checks
            .iter()
            .filter(|check| {
                check["field"] == name && check.get("case").is_none_or(|c| c == &trial["case"])
            })
            .count()
}

pub(crate) fn bind(declaration: &Value, schedule: &Value) -> Result<Value> {
    validate_keys(declaration, &["a", "b", "method"])?;
    let method = &declaration["method"];
    validate_keys(
        method,
        &[
            "field",
            "unit",
            "summary",
            "confidence",
            "independent",
            "resolution",
            "percentiles",
            "iqr",
            "exclude_outliers",
            "pair_by",
            "block_by",
            "direction",
            "tolerance",
            "tolerance_unit",
            "scale",
            "controls",
            "vary",
            "required_checks",
            "completed_work",
            "budget_ns",
        ],
    )?;
    ensure!(
        declaration["a"] != declaration["b"],
        "comparison requires distinct cases"
    );
    let measured = workload::requested(method);
    let unit = if method["field"] == "workload.units_per_second" {
        "units/s"
    } else {
        "ns"
    };
    ensure!(
        measured || method["field"] == "duration_ns" || method["field"] == "external.interval_ns",
        "unsupported trial measurement"
    );
    ensure!(
        method.get("unit").is_none_or(|u| u == unit),
        "expected {unit}"
    );
    for (key, field) in [
        ("completed_work", "workload.elapsed_ns"),
        ("budget_ns", "workload.units_per_second"),
    ] {
        if method["field"] == field {
            ensure!(
                method[key].as_u64().is_some_and(|n| n > 0),
                "expected positive {key}"
            );
        } else {
            ensure!(method.get(key).is_none(), "{key} requires {field}");
        }
    }
    ensure!(
        method
            .get("summary")
            .is_none_or(|s| matches!(s.as_str(), Some("median" | "mean" | "sum" | "min" | "max"))),
        "invalid summary"
    );
    ensure!(
        method
            .get("direction")
            .is_none_or(|s| s == "higher" || s == "lower"),
        "invalid comparison direction"
    );
    ensure!(
        method.get("scale").is_none_or(|s| s == "absolute"),
        "expected absolute scale for trial comparison"
    );
    ensure!(
        method
            .get("resolution")
            .is_none_or(|v| v.as_u64().is_some_and(|n| n > 0)),
        "expected a positive integral resolution"
    );
    for key in ["independent", "exclude_outliers"] {
        ensure!(
            method.get(key).is_none_or(Value::is_boolean),
            "expected boolean {key}"
        );
    }
    ensure!(
        method["exclude_outliers"] != true || method.get("iqr").is_some(),
        "exclusion needs an IQR rule"
    );
    ensure!(
        method.get("pair_by").is_none_or(|k| k == "pair")
            && method
                .get("block_by")
                .is_none_or(|k| k == "block" && method["pair_by"] == "pair"),
        "expected schedule pair and block fields"
    );
    let controls = key_list(method, "controls")?;
    let vary = key_list(method, "vary")?;
    let checks = key_list(method, "required_checks")?;
    ensure!(
        !controls.iter().any(|k| vary.contains(k)),
        "cannot vary a required control"
    );
    let adaptive = !schedule["stop_when"].is_null();
    if let Some(tol) = method.get("tolerance") {
        ensure!(
            numeric(tol)? >= 0. && method.get("tolerance_unit").is_none_or(|u| u == unit),
            "expected nonnegative tolerance in {unit}"
        );
        ensure!(
            method["pair_by"] == "pair"
                && method["independent"] == true
                && method["confidence"].is_number()
                && method["direction"].is_string()
                && method.get("summary").is_none_or(|s| s == "median")
                && !adaptive
                && method["exclude_outliers"] != true,
            "a tolerance requires a fixed independent sample of paired differences and a median interval"
        );
        ensure!(
            !controls.is_empty() && !checks.is_empty(),
            "a decision rule needs declared controls and required output checks"
        );
    } else {
        ensure!(method.get("tolerance_unit").is_none(), "missing tolerance");
    }
    // Use the same percentile, IQR and confidence validation as the read.
    distribution(&[json!(0)], method)?;
    let mut positions = json!({});
    let mut pairs = BTreeSet::new();
    let scheduled = schedule["checks"].as_array().context("missing checks")?;
    for side in ["a", "b"] {
        let case = declaration[side].as_str().context("expected case name")?;
        let mut arm = vec![];
        let mut matches = BTreeSet::new();
        for trial in schedule["trials"]
            .as_array()
            .context("missing trials")?
            .iter()
            .filter(|t| t["case"] == case)
        {
            arm.push(trial["position"].clone());
            let external = trial.get("external").is_some();
            ensure!(
                external == (method["field"] == "external.interval_ns"),
                "external.interval_ns requires an acknowledged external operation in both cases"
            );
            ensure!(
                !external || method["independent"] != true,
                "persistent operations cannot assume independent process starts"
            );
            if measured {
                ensure!(
                    trial["plan"]["sources"].as_array().is_some_and(|ss| ss
                        .iter()
                        .any(|s| s == "sdk" || (s["id"] == "sdk" && s["optional"] != true))),
                    "application measurements require a mandatory sdk source"
                );
                ensure!(
                    checks
                        .iter()
                        .any(|name| name == "stdout" || name == "stderr"),
                    "application measurements require a declared stdout or stderr check"
                );
            }
            ensure!(
                trial["replays"] == 0,
                "replay passes do not measure a single execution"
            );
            if method["pair_by"] == "pair" {
                let id = trial["pair"]
                    .as_u64()
                    .context("unpaired schedule position")?;
                let block = method.get("block_by").map(|_| trial["block"].as_u64());
                ensure!(matches.insert((id, block)), "repeated pair key");
            }
            for check in checks {
                ensure!(
                    check_count(trial, scheduled, check.as_str().unwrap()) == 1,
                    "check {check} missing or ambiguous for {case}"
                );
            }
        }
        ensure!(
            !arm.is_empty(),
            "unknown or unscheduled comparison case {case}"
        );
        ensure!(
            side == "a" || matches == pairs,
            "unmatched planned pairs or blocks"
        );
        pairs = matches;
        positions[side] = json!(arm);
    }
    let mut bound = json!({"version":1,"a":declaration["a"],"b":declaration["b"],"method":method,
        "positions":positions,"adaptive":adaptive});
    if measured {
        bound["measurement"] = json!({"source":"sdk","kind":"custom","name":"workload","reports_per_trial":1,
            "unit":unit,"timing":"application-reported elapsed_ns, excluding capture and controller time unless included by the producer",
            "basis":"completed_work and elapsed_ns are producer reports. Hunin compares the declared output separately.",
            "formula":if unit=="ns" {"elapsed_ns at the declared completed_work"}else{"completed_work * 1000000000 / elapsed_ns at the declared budget_ns"}});
    }
    Ok(bound)
}
