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

pub(super) const FLOAT_SUM: &str =
    "Neumaier compensated binary64 sum in input order, no rounding error bound";

// Accumulate the low bits displaced by a larger operand. This also handles
// the case where the next operand is larger than the running total.
pub(super) fn compensated(terms: impl Iterator<Item = Result<f64>>) -> Result<f64> {
    let (mut sum, mut correction) = (0.0f64, 0.);
    for (i, term) in terms.enumerate() {
        let x = term.map_err(|err| anyhow::anyhow!("{err} at index {i}"))?;
        let next = sum + x;
        ensure!(next.is_finite(), "nonfinite sum at index {i}");
        correction += if sum.abs() >= x.abs() {
            (sum - next) + x
        } else {
            (x - next) + sum
        };
        sum = next;
    }
    let total = sum + correction;
    ensure!(total.is_finite(), "nonfinite corrected sum");
    Ok(total)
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
    finite(compensated(values.iter().map(numeric))?)
}

fn sample_stddev(sorted: &[Value]) -> Result<Value> {
    // Center integral ticks before conversion, so a one-tick variation near
    // a large epoch survives. A floating midpoint keeps both extremes finite.
    let first = &sorted[0];
    let mut offsets = if sorted.iter().all(|v| integer(v).is_some()) {
        let origin = integer(first).unwrap();
        sorted
            .iter()
            .map(|v| (integer(v).unwrap() - origin) as f64)
            .collect::<Vec<_>>()
    } else {
        let origin = numeric(first)?.midpoint(numeric(sorted.last().unwrap())?);
        sorted
            .iter()
            .map(|v| Ok(numeric(v)? - origin))
            .collect::<Result<Vec<_>>>()?
    };
    // Squaring unscaled values can underflow or overflow even when the
    // final standard deviation is representable.
    let scale = offsets[0].abs().max(offsets.last().unwrap().abs());
    if scale == 0. {
        return finite(0.);
    }
    for offset in &mut offsets {
        *offset /= scale;
    }
    let mean = compensated(offsets.iter().copied().map(Ok))? / offsets.len() as f64;
    let squares = compensated(offsets.iter().map(|x| Ok((x - mean).powi(2))))?;
    let deviation = scale * (squares / (offsets.len() - 1) as f64).sqrt();
    ensure!(
        deviation > 0.,
        "sample standard deviation below floating precision"
    );
    finite(deviation)
}

fn quotient(n: i128, count: usize) -> Result<Value> {
    let d = count as i128;
    if n % d == 0 {
        return number(n / d);
    }
    // Divide before converting. The total can exceed binary64's exact
    // integer range even when the fractional result fits.
    let x = (n / d) as f64 + (n % d) as f64 / count as f64;
    ensure!(
        x.abs() < (1u64 << 52) as f64,
        "fractional result would lose integer precision"
    );
    finite(x)
}

// Use the decimal percentile a client can read back. A binary64 product
// can cross an integral rank (e.g. 64.4% of 250) before ceil is applied.
fn rank(n: usize, p: f64) -> Result<usize> {
    ensure!(p > 0. && p <= 100., "percentile must be in (0, 100]");
    let decimal = format!("{p:e}");
    let (digits, power) = decimal
        .split_once('e')
        .context("expected decimal exponent")?;
    let scale = 2 - power.parse::<i32>()?
        + digits
            .split_once('.')
            .map_or(0, |(_, frac)| frac.len() as i32);
    // At most 17 significant digits times a usize fits in u128. A larger
    // denominator than u128 can hold therefore always selects rank one.
    let numerator = digits.replace('.', "").parse::<u128>()? * n as u128;
    Ok(10u128
        .checked_pow(scale as u32)
        .map_or(1, |denominator| numerator.div_ceil(denominator) as usize))
}

/// All reductions run on the full population before pagination.
pub fn distribution(values: &[Value], method: &Value) -> Result<Value> {
    describe(values, method, None)
}

pub(super) fn describe(
    values: &[Value],
    method: &Value,
    incomplete: Option<&str>,
) -> Result<Value> {
    let n = values.len();
    ensure!(
        values.iter().all(Value::is_number),
        "distribution requires numeric values"
    );
    let mut summary = json!({"count":n,"values":values,"sum":sum(values)?,"min":null,"max":null,"mean":null,"median":null,"sample_stddev":null,"percentiles":{},"percentile_method":"nearest-rank"});
    let mut sorted = values.to_vec();
    sorted.sort_by(order);
    if let Some(ps) = method.get("percentiles") {
        let ps = ps.as_array().context("expected percentiles array")?;
        for p in ps {
            let k = rank(n, numeric(p)?)?;
            if n != 0 {
                summary["percentiles"][p.to_string()] = sorted[k - 1].clone();
            }
        }
        summary["rank_method"] = json!("ceil(decimal percentile × count / 100), one-based");
    }
    if let Some(level) = method.get("confidence") {
        summary["interval"] = median_interval(&sorted, numeric(level)?, method, incomplete)?;
    }
    let iqr = method.get("iqr").map(numeric).transpose()?;
    ensure!(iqr.is_none_or(|m| m >= 0.), "negative IQR multiplier");
    if n == 0 {
        return Ok(summary);
    }
    summary["min"] = sorted[0].clone();
    summary["max"] = sorted[n - 1].clone();
    if summary["sum"].is_f64() {
        summary["sum_method"] = json!(FLOAT_SUM);
    }
    let sum = &summary["sum"];
    summary["mean"] = if let Some(i) = integer(sum) {
        quotient(i, n)?
    } else {
        finite(numeric(sum)? / n as f64)?
    };
    if summary["mean"].is_f64() {
        summary["mean_method"] =
            json!("sum divided by count, binary64 result, no rounding error bound");
    }
    let a = &sorted[(n - 1) / 2];
    let b = &sorted[n / 2];
    summary["median"] = match (integer(a), integer(b)) {
        (Some(x), Some(y)) => quotient(x + y, 2)?,
        _ => finite(numeric(a)?.midpoint(numeric(b)?))?,
    };
    if n > 1 {
        summary["sample_stddev"] = sample_stddev(&sorted)?;
        summary["sample_stddev_method"] = json!(
            "centered and scaled two-pass binary64, compensated in sorted order, n-1 divisor, no rounding error bound"
        );
    }
    if let Some(multiplier) = iqr {
        let q1 = &sorted[rank(n, 25.)? - 1];
        let q3 = &sorted[rank(n, 75.)? - 1];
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
    Ok(summary)
}

// For n <= 120, every intermediate C(n, k) * (n - k) fits in u128.
// Rounding the requested binary64 level up in units of 2^-n lets an
// attainable equality pass and rejects the very next representable level.
fn exact_interval(n: usize, level: f64) -> Option<(usize, [f64; 2])> {
    let total = 1u128 << n;
    let threshold = (level * total as f64).ceil() as u128;
    let mut mass = 1u128;
    let mut included = total;
    let mut best = None;
    for k in 1..=n / 2 {
        included -= 2 * mass;
        if included < threshold {
            break;
        }
        let rounded = included as f64;
        let p = rounded / total as f64;
        let coverage = match (rounded as u128).cmp(&included) {
            Ordering::Equal => [p, p],
            Ordering::Greater => [p.next_down(), p],
            Ordering::Less => [p, p.next_up()],
        };
        best = Some((k, coverage));
        mass = mass * (n + 1 - k) as u128 / k as u128;
    }
    best
}

// Beyond u128 use masses relative to the mode. Enclose each operation
// with outward rounding so a tiny tail or an ambiguous threshold can't
// promote an unsupported rank. Each prefix contains the two-sided tail.
fn bounded_interval(n: usize, level: f64) -> Option<(usize, [f64; 2])> {
    let mid = n / 2;
    let mut tails = vec![[0., 0.]; mid];
    let [mut lower, mut upper] = [1.0f64; 2];
    for i in (1..=mid).rev() {
        let denominator = (n + 1 - i) as f64;
        lower = ((lower * i as f64).next_down() / denominator)
            .next_down()
            .max(0.);
        upper = ((upper * i as f64).next_up() / denominator).next_up();
        tails[i - 1] = [2. * lower, 2. * upper];
    }
    let [mut lo, mut hi] = [0.0f64; 2];
    for tail in &mut tails {
        lo = (lo + tail[0]).next_down().max(0.);
        hi = (hi + tail[1]).next_up();
        *tail = [lo, hi];
    }
    let modes = if n.is_multiple_of(2) { 1. } else { 2. };
    let min_mass = (modes + lo).next_down();
    let max_mass = (modes + hi).next_up();
    let mut best = None;
    for (index, [low, high]) in tails.into_iter().enumerate() {
        let min_coverage = (1. - (high / min_mass).next_up()).next_down().max(0.);
        let max_coverage = (1. - (low / max_mass).next_down()).next_up().min(1.);
        if max_coverage < level {
            break;
        }
        if min_coverage < level {
            return None;
        }
        best = Some((index + 1, [min_coverage, max_coverage]));
    }
    best
}

fn median_interval(
    sorted: &[Value],
    level: f64,
    method: &Value,
    incomplete: Option<&str>,
) -> Result<Value> {
    ensure!(
        level > 0. && level < 1.,
        "confidence must be between zero and one"
    );
    for key in ["independent", "adaptive", "exclude_outliers"] {
        ensure!(
            method.get(key).is_none_or(Value::is_boolean),
            "expected boolean {key}"
        );
    }
    if let Some(resolution) = method.get("resolution") {
        ensure!(numeric(resolution)? > 0., "expected positive resolution");
    }
    let n = sorted.len();
    let ties = sorted.windows(2).any(|w| order(&w[0], &w[1]).is_eq());
    let mut result = json!({"method":"binomial-median-v1","confidence":level,"count":n,"ties":ties,
        "quantity":"population median","unit_of_independence":"observation",
        "coverage_kind":"exact for continuous draws with half the probability on each side, lower bound with mass at the median",
        "resolution":method["resolution"],
        "assumptions":"fixed sample of independent draws from one population with a common median","bounds":null});
    if let Some(reason) = incomplete {
        result["reason"] = json!(reason);
    } else if method["independent"] != true
        || method["adaptive"] == true
        || method["exclude_outliers"] == true
    {
        result["reason"] = json!("fixed independent sample not established");
    } else {
        let interval = if n <= 120 {
            result["arithmetic"] = json!("exact binomial counts, binary64 confidence level");
            exact_interval(n, level)
        } else {
            result["arithmetic"] = json!("relative binomial masses with outward binary64 rounding");
            bounded_interval(n, level)
        };
        if let Some((k, coverage)) = interval {
            result["rank"] = json!(k);
            result["bounds"] = json!([sorted[k - 1], sorted[n - k]]);
            result["coverage"] = json!(coverage[0]);
            result["coverage_bounds"] = json!(coverage);
            result["coverage_reporting"] = json!("lower endpoint of numerical bounds");
        } else if n > 120 {
            result["reason"] = json!("numerical bounds cannot establish the largest eligible rank");
        } else {
            result["reason"] = json!("insufficient evidence for finite interval");
        }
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
