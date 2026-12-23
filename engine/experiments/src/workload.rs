//! A trial reports one application interval. Neither launch time nor an
//! output checksum supplies a missing workload measurement.
use anyhow::{Context, Result, ensure};
use hunin_analysis::{finite, numeric};
use serde_json::{Value, json};

pub fn requested(method: &Value) -> bool {
    matches!(
        method["field"].as_str(),
        Some("workload.elapsed_ns" | "workload.units_per_second")
    )
}

/// Subtract before dividing. Two u64 counts and durations make exact
/// cross-products in u128, including when the rounded rates coincide.
pub(super) fn pair(a: &Value, b: &Value, method: &Value) -> Result<(Value, Option<bool>)> {
    let terms = |trial: &Value| -> Result<(u128, u128)> {
        let report = &trial["workload"];
        let count = report["completed_work"]
            .as_u64()
            .context("missing workload count")?;
        let elapsed = report["elapsed_ns"]
            .as_u64()
            .filter(|&x| x > 0)
            .context("invalid workload time")?;
        Ok((count.into(), elapsed.into()))
    };
    let (ca, ta) = terms(a)?;
    let (cb, tb) = terms(b)?;
    let (a, b) = (ca * tb, cb * ta);
    let mut magnitude = a.abs_diff(b);
    let mut denominator = ta * tb;
    let (mut x, mut y) = (magnitude, denominator);
    while y != 0 {
        (x, y) = (y, x % y);
    }
    magnitude /= x;
    denominator /= x;
    let units_per_second = magnitude as f64 * 1e9 / denominator as f64;
    let delta = finite(if b < a {
        -units_per_second
    } else {
        units_per_second
    })?;
    let Some(tolerance) = method.get("tolerance") else {
        return Ok((delta, None));
    };
    let limit = numeric(tolerance)?;
    ensure!(limit >= 0., "negative rate tolerance");
    let worse = match method["direction"].as_str() {
        Some("higher") => b < a,
        Some("lower") => b > a,
        _ => anyhow::bail!("expected rate direction"),
    };
    let above = if !worse {
        Some(false)
    } else if limit == 0. {
        Some(true)
    } else {
        exceeds(magnitude, denominator, limit)
    };
    Ok((delta, above))
}

// Compare the exact rate difference to the declared decimal tolerance.
// An overflow on both sides cannot settle this pair's threshold test.
fn exceeds(n: u128, d: u128, limit: f64) -> Option<bool> {
    let decimal = limit.to_string();
    let (whole, fraction) = decimal.split_once('.').unwrap_or((&decimal, ""));
    let digits = format!("{whole}{fraction}").parse::<u128>().ok()?;
    let left = 10u128
        .checked_pow(9 + fraction.len() as u32)
        .and_then(|scale| n.checked_mul(scale));
    match (left, d.checked_mul(digits)) {
        (Some(lhs), Some(rhs)) => Some(lhs > rhs),
        (Some(_), None) => Some(false),
        (None, Some(_)) => Some(true),
        (None, None) => None,
    }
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
