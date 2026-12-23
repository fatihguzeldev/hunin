//! A trial reports one application interval. Neither launch time nor an
//! output checksum supplies a missing workload measurement.
use anyhow::{Result, ensure};
use hunin_analysis::{finite, numeric};
use serde_json::{Value, json};

pub fn requested(method: &Value) -> bool {
    matches!(
        method["field"].as_str(),
        Some("workload.elapsed_ns" | "workload.units_per_second")
    )
}

fn measure(method: &Value, report: &mut Value) -> Result<()> {
    let elapsed = &report["elapsed_ns"];
    ensure!(
        elapsed.as_u64().is_some_and(|n| n > 0),
        "expected positive application elapsed_ns"
    );
    let completed = &report["completed_work"];
    ensure!(completed.is_u64(), "missing or invalid completed_work");
    if method["field"] == "workload.elapsed_ns" {
        ensure!(
            completed == &method["completed_work"],
            "completed_work differs from the fixed amount"
        );
    } else {
        ensure!(
            report["budget_ns"] == method["budget_ns"],
            "fixed time budget changed"
        );
        ensure!(
            elapsed.as_u64() >= method["budget_ns"].as_u64(),
            "reported interval ended before the budget"
        );
        report["units_per_second"] = finite(numeric(completed)? * 1e9 / numeric(elapsed)?)?;
    }
    Ok(())
}

pub fn observe(method: &Value, rows: &[Value], actual: &mut Value) {
    let mut candidates = rows
        .iter()
        .filter(|r| r["kind"] == "custom" && r["name"] == "workload");
    let mut report = json!({"source":"sdk","name":"workload"});
    let result = match (candidates.next(), candidates.next()) {
        (Some(row), None) => {
            report["row"] = row["_row"].clone();
            for key in ["completed_work", "elapsed_ns", "budget_ns"] {
                if let Some(value) = row["value"].get(key).filter(|v| v.is_number()) {
                    report[key] = value.clone();
                }
            }
            measure(method, &mut report)
        }
        _ => Err(anyhow::anyhow!("expected exactly one sdk workload report")),
    };
    if let Err(error) = result {
        actual["measurement"] = json!("partial");
        report["reason"] = json!(error.to_string());
    }
    actual["workload"] = report;
}
