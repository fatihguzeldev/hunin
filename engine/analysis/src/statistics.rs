use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::cmp::Ordering;

pub(crate) fn integer(v: &Value) -> Option<i128> {
    v.as_i64()
        .map(i128::from)
        .or_else(|| v.as_u64().map(i128::from))
}

pub(crate) fn number(n: i128) -> Result<Value> {
    if let Ok(v) = i64::try_from(n) {
        Ok(json!(v))
    } else {
        Ok(json!(
            u64::try_from(n).context("integer result out of range")?
        ))
    }
}

pub fn numeric(v: &Value) -> Result<f64> {
    let x = v.as_f64().context("expected number")?;
    ensure!(
        integer(v).is_none_or(|i| i == x as i128),
        "integer cannot be represented exactly as a float: {v}"
    );
    Ok(x)
}

pub fn finite(x: f64) -> Result<Value> {
    ensure!(x.is_finite(), "nonfinite arithmetic result");
    Ok(json!(x))
}

pub(crate) fn order(a: &Value, b: &Value) -> Ordering {
    match (integer(a), integer(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(x), None) if b.is_number() => compare_mixed(x, b.as_f64().unwrap()),
        (None, Some(y)) if a.is_number() => compare_mixed(y, a.as_f64().unwrap()).reverse(),
        _ if a.is_number() && b.is_number() => a.as_f64().partial_cmp(&b.as_f64()).unwrap(),
        _ => a.to_string().cmp(&b.to_string()),
    }
}

fn compare_mixed(i: i128, f: f64) -> Ordering {
    i.cmp(&(f as i128))
        .then_with(|| 0.0_f64.partial_cmp(&f.fract()).unwrap())
}

pub fn difference(b: &Value, a: &Value) -> Result<Value> {
    match (integer(b), integer(a)) {
        (Some(b), Some(a)) => number(b - a),
        _ => finite(numeric(b)? - numeric(a)?),
    }
}

pub(crate) fn add(a: &Value, b: &Value) -> Result<Value> {
    match (integer(a), integer(b)) {
        (Some(x), Some(y)) => number(x + y),
        _ => finite(numeric(a)? + numeric(b)?),
    }
}

pub(crate) fn sum(values: &[Value]) -> Result<Value> {
    if values.is_empty() {
        return Ok(Value::Null);
    }
    if let Some(total) = values
        .iter()
        .try_fold(0i128, |a, v| a.checked_add(integer(v)?))
    {
        return number(total);
    }
    values.iter().try_fold(json!(0), |a, b| add(&a, b))
}

fn quotient(n: i128, count: usize) -> Result<Value> {
    let d = count as i128;
    if n % d == 0 {
        return number(n / d);
    }
    let x = n as f64 / count as f64;
    ensure!(
        x.abs() < (1u64 << 52) as f64,
        "fractional result would lose integer precision"
    );
    finite(x)
}

fn rank(values: &[Value], p: f64) -> Result<&Value> {
    ensure!(p > 0. && p <= 100., "percentile must be in (0, 100]");
    let rank = (values.len() as f64 * p / 100.).ceil() as usize;
    values
        .get(rank.saturating_sub(1))
        .context("percentile outside population")
}

/// All reductions run on the full population before pagination.
pub fn distribution(values: &[Value], method: &Value) -> Result<Value> {
    let n = values.len();
    ensure!(
        values.iter().all(Value::is_number),
        "distribution requires numeric values"
    );
    let mut summary = json!({"count":n,"values":values,"sum":sum(values)?,"min":null,"max":null,"mean":null,"median":null,"sample_stddev":null,"percentiles":{},"percentile_method":"nearest-rank"});
    if n == 0 {
        return Ok(summary);
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(order);
    summary["min"] = sorted[0].clone();
    summary["max"] = sorted[n - 1].clone();
    let sum = &summary["sum"];
    summary["mean"] = if let Some(i) = integer(sum) {
        quotient(i, n)?
    } else {
        finite(numeric(sum)? / n as f64)?
    };
    let a = &sorted[(n - 1) / 2];
    let b = &sorted[n / 2];
    summary["median"] = match (integer(a), integer(b)) {
        (Some(x), Some(y)) => quotient(x + y, 2)?,
        _ => finite(numeric(a)? / 2. + numeric(b)? / 2.)?,
    };
    if n > 1 {
        // Center before converting integral readings, including timestamps.
        let origin = &sorted[0];
        let distances = values
            .iter()
            .map(|v| match (integer(v), integer(origin)) {
                (Some(v), Some(o)) => Ok((v - o) as f64),
                _ => Ok(numeric(v)? - numeric(origin)?),
            })
            .collect::<Result<Vec<_>>>()?;
        let mean = distances.iter().sum::<f64>() / n as f64;
        let squares = distances.iter().map(|x| (x - mean).powi(2)).sum::<f64>();
        summary["sample_stddev"] = finite((squares / (n - 1) as f64).sqrt())?;
    }
    if let Some(ps) = method.get("percentiles") {
        for p in ps.as_array().context("expected percentiles array")? {
            summary["percentiles"][p.to_string()] = rank(&sorted, numeric(p)?)?.clone();
        }
    }
    if let Some(m) = method.get("iqr") {
        let multiplier = numeric(m)?;
        ensure!(multiplier >= 0., "negative IQR multiplier");
        let q1 = rank(&sorted, 25.)?;
        let q3 = rank(&sorted, 75.)?;
        let width = (numeric(q3)? - numeric(q1)?) * multiplier;
        let lo = finite(numeric(q1)? - width)?;
        let hi = finite(numeric(q3)? + width)?;
        let flags = values
            .iter()
            .enumerate()
            .filter(|(_, v)| order(v, &lo).is_lt() || order(v, &hi).is_gt())
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        summary["iqr"] = json!({"q1":q1,"q3":q3,"lower":lo,"upper":hi,"multiplier":multiplier,"flagged_indices":flags});
    }
    if let Some(level) = method.get("confidence") {
        summary["interval"] = median_interval(&sorted, numeric(level)?, method)?;
    }
    Ok(summary)
}

fn median_interval(sorted: &[Value], level: f64, method: &Value) -> Result<Value> {
    ensure!(
        level > 0. && level < 1.,
        "confidence must be between zero and one"
    );
    let n = sorted.len();
    let ties = sorted.windows(2).any(|w| order(&w[0], &w[1]).is_eq());
    let mut result = json!({"method":"binomial-median-v1","confidence":level,"count":n,"ties":ties,
        "coverage_kind":"lower bound with mass at the median","resolution":method["resolution"],
        "assumptions":"fixed sample of independent observations with a common median","bounds":null});
    if method["independent"] != true
        || method["adaptive"] == true
        || method["exclude_outliers"] == true
    {
        result["reason"] = json!("fixed independent sample not established");
        return Ok(result);
    }
    // Generate relative binomial masses from the mode, avoiding 2^-n underflow.
    let mid = n / 2;
    let mut mass = vec![1.; mid + 1];
    for i in (1..=mid).rev() {
        mass[i - 1] = mass[i] * i as f64 / (n + 1 - i) as f64;
    }
    let normalizer = 2. * mass.iter().sum::<f64>() - if n.is_multiple_of(2) { 1. } else { 0. };
    let mut tail = 0.;
    for (index, weight) in mass.into_iter().take(mid).enumerate() {
        tail += weight;
        let coverage = 1. - 2. * tail / normalizer;
        if coverage < level {
            break;
        }
        result["rank"] = json!(index + 1);
        result["bounds"] = json!([sorted[index], sorted[n - index - 1]]);
        result["coverage"] = json!(coverage);
    }
    if result["bounds"].is_null() {
        result["reason"] = json!("insufficient evidence for finite interval")
    }
    Ok(result)
}

pub fn deterioration(bounds: &Value, direction: &str, tolerance: &Value) -> Result<Value> {
    if bounds.is_null() {
        return Ok(json!({"decision":"inconclusive"}));
    }
    let (low, high) = (numeric(&bounds[0])?, numeric(&bounds[1])?);
    ensure!(low <= high, "reversed bounds");
    let (low, high) = match direction {
        "lower" => (low, high),
        "higher" => (-high, -low),
        _ => bail!("direction must be lower or higher"),
    };
    let threshold = numeric(tolerance)?;
    let decision = if low > threshold {
        "regression"
    } else if high <= threshold {
        "within tolerance"
    } else {
        "inconclusive"
    };
    Ok(json!({"decision":decision,"bounds":[low,high],"tolerance":tolerance}))
}
