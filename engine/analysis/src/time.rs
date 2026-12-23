use super::{
    field,
    statistics::{difference, finite, integer, number, numeric},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::HashMap;

fn read(row: &Value, names: &[&str]) -> Result<Option<i128>> {
    for name in names {
        if let Some(value) = row.get(name).filter(|v| !v.is_null()) {
            return Ok(Some(
                integer(value).with_context(|| format!("integer required for {name}"))?,
            ));
        }
    }
    Ok(None)
}

pub(crate) fn bounds(spec: &Value) -> Result<Option<(i128, i128)>> {
    let Some(input) = spec.get("interval") else {
        return Ok(None);
    };
    ensure!(
        input.as_array().is_some_and(|a| a.len() == 2),
        "expected [start,end)"
    );
    let start = integer(&input[0]).context("invalid interval start")?;
    let end = integer(&input[1]).context("invalid interval end")?;
    ensure!(start <= end, "reversed interval");
    Ok(Some((start, end)))
}

// Choose clock, unit, precision and ticks from the same observed field.
// Producer-local and wall clocks may accompany a mapped timestamp.
fn timestamp(row: &Value) -> Option<&'static str> {
    [
        "time_ns",
        "start_ns",
        "time",
        "start",
        "source_ns",
        "unix_ns",
        "unix_ms",
    ]
    .into_iter()
    .find(|key| !row[*key].is_null())
}

pub(crate) fn has_timestamp(row: &Value) -> bool {
    timestamp(row).is_some() || row.get("time_bounds").is_some()
}

pub(crate) fn tick(row: &Value) -> Result<Option<i128>> {
    let Some(key) = timestamp(row) else {
        return Ok(None);
    };
    let n = integer(&row[key]).with_context(|| format!("integer required for {key}"))?;
    Ok(Some(if key == "unix_ms" { n * 1_000_000 } else { n }))
}

pub(crate) fn tick_unit(row: &Value) -> &'static str {
    match timestamp(row) {
        Some("time" | "start") | None => "ticks",
        _ => "ns",
    }
}

pub(crate) fn clock(row: &Value) -> Value {
    if let Some(clock) = row
        .get("clock_id")
        .filter(|v| !v.is_null())
        .or_else(|| row.get("clock"))
        .filter(|v| !v.is_null())
    {
        return clock.clone();
    }
    match timestamp(row) {
        Some("unix_ns" | "unix_ms") => json!("unix"),
        Some("source_ns") => json!("producer-local"),
        _ => Value::Null,
    }
}

pub(crate) fn same_domain(a: &Value, b: &Value) -> bool {
    let shared_generation = !a["_generation"].is_null()
        && a["_generation"] == b["_generation"]
        && a["_source"] == b["_source"]
        && !a["_origin"].is_null()
        && !b["_origin"].is_null();
    let domain = clock(a);
    domain == clock(b)
        && (domain != "producer-local"
            || [
                "_source",
                "_generation",
                "producer",
                "worker",
                "context",
                "target",
            ]
            .iter()
            .all(|key| a[*key] == b[*key]))
        && a["time_origin_ms"] == b["time_origin_ms"]
        && a["tick_unit"] == b["tick_unit"]
        && a["ticks_per_second"] == b["ticks_per_second"]
        && tick_unit(a) == tick_unit(b)
        && a["epoch"] == b["epoch"]
        && a["pass"] == b["pass"]
        && a["execution"] == b["execution"]
        && a["replay"] == b["replay"]
        && a["clock_origin_ns"] == b["clock_origin_ns"]
        && (a["_recording"] == b["_recording"] || shared_generation)
        && (!domain.is_null()
            || a["_source"] == b["_source"] && a["_generation"] == b["_generation"])
}

/// Inclusive bounds in the row's clock, retaining explicit mapping uncertainty.
pub fn point_bounds(row: &Value) -> Result<Option<(i128, i128)>> {
    if let Some(t) = row.get("time_bounds") {
        ensure!(
            t.as_array().is_some_and(|v| v.len() == 2),
            "expected two time bounds"
        );
        let a = integer(&t[0]).context("missing time lower bound")?;
        let b = integer(&t[1]).context("missing time upper bound")?;
        ensure!(a <= b, "reversed mapped time");
        ensure!(
            tick(row)?.is_none_or(|tick| (a..=b).contains(&tick)),
            "timestamp outside mapped bounds"
        );
        return Ok(Some((a, b)));
    }
    let Some(t) = tick(row)? else { return Ok(None) };
    let uncertainty = read(row, &["alignment_uncertainty_ns", "uncertainty_ns"])?.unwrap_or(0);
    ensure!(
        uncertainty == 0 || tick_unit(row) == "ns",
        "nanosecond uncertainty requires a nanosecond clock"
    );
    ensure!(uncertainty >= 0, "negative time uncertainty");
    let resolution = if timestamp(row) == Some("unix_ms") {
        999_999
    } else {
        0
    };
    Ok(Some((t - uncertainty, t + uncertainty + resolution)))
}

pub(super) fn span(row: &Value) -> Result<Option<(i128, i128)>> {
    let Some(start) = tick(row)? else {
        return Ok(None);
    };
    ensure!(
        (row["end"].is_null() || tick_unit(row) == "ticks")
            && (row["end_ns"].is_null() || tick_unit(row) == "ns"),
        "incompatible span clock units"
    );
    let end = read(row, &["end_ns", "end"])?;
    if end.is_none()
        && (row.get("end_ns").is_some() || row.get("end").is_some() || row["kind"] == "span")
    {
        return Ok(None);
    }
    let end = end.unwrap_or(start);
    ensure!(start <= end, "reversed observation span");
    Ok(Some((start, end)))
}

pub(crate) fn contains(row: &Value, (l, r): (i128, i128), contained: bool) -> Result<Option<bool>> {
    if l == r {
        return Ok(Some(false));
    }
    if let Some((a, b)) = point_bounds(row)?
        && (a != b || tick(row)?.is_none())
    {
        if row.get("end_ns").is_some() || row.get("end").is_some() {
            return Ok(None);
        }
        if b < l || a >= r {
            return Ok(Some(false));
        }
        if l <= a && b < r {
            return Ok(Some(true));
        }
        return Ok(None);
    }
    let Some((a, b)) = span(row)? else {
        return Ok(None);
    };
    Ok(Some(if a == b {
        l <= a && a < r
    } else if contained {
        l <= a && b <= r
    } else {
        a < r && b > l
    }))
}

pub(crate) fn occupancy(rows: &[&Value], spec: &Value) -> Result<Value> {
    let mut intervals = vec![];
    let mut total = 0;
    let requested = bounds(spec)?;
    for row in rows {
        ensure!(
            same_domain(row, rows[0])
                && row["device"] == rows[0]["device"]
                && row["registry_id"] == rows[0]["registry_id"],
            "unrelated clocks, epochs or device scopes"
        );
        ensure!(
            point_bounds(row)?.is_none_or(|(a, b)| a == b),
            "uncertain times cannot yield precise occupancy"
        );
        let (mut a, mut b) = span(row)?.context("missing interval endpoint")?;
        if let Some((l, r)) = requested {
            a = a.max(l);
            b = b.min(r)
        }
        if a < b {
            intervals.push((a, b));
            total += b - a;
        }
    }
    intervals.sort();
    let mut union = 0;
    let mut until = i128::MIN;
    for (a, b) in intervals {
        if b > until {
            union += b - a.max(until);
            until = b;
        }
    }
    Ok(
        json!({"value":number(union)?,"occupied":number(union)?,"summed":number(total)?,"overlap":number(total-union)?,"clock":rows.first().map(|r|clock(r)),"unit":rows.first().map(|r|tick_unit(r))}),
    )
}

// A predicate or display group chooses endpoints, never the continuity
// history. Index only the visible population and bound repeated group scans.
type Series<'a> = [&'a Value; 7];
fn series(row: &Value) -> Series<'_> {
    [
        &row["_source"],
        &row["_generation"],
        super::select::producer(row),
        &row["target"],
        &row["name"],
        &row["worker"],
        &row["selector"],
    ]
}

/// Independent retention must preserve intervening evidence even if the
/// current query only displays raw rows. A future counter definition can
/// choose any numeric field and must see the same continuity history.
pub fn check_retained_history(rows: &[Value], kept: &[bool]) -> Result<()> {
    ensure!(kept.len() == rows.len(), "missing retention membership");
    let mut ranges = HashMap::<Series<'_>, (i128, i128, usize)>::new();
    for (row, &keep) in rows.iter().zip(kept) {
        if keep && let Some((lo, hi)) = point_bounds(row)? {
            let range = ranges.entry(series(row)).or_insert((lo, hi, 0));
            *range = (lo.min(range.0), hi.max(range.1), range.2 + 1);
        }
    }
    for (row, &keep) in rows.iter().zip(kept) {
        if keep {
            continue;
        }
        if let Some(&(start, end, n)) = ranges.get(&series(row))
            && n >= 2
        {
            ensure!(
                point_bounds(row)?.is_some_and(|(a, b)| b < start || a > end),
                "omitting a reading inside this time range would remove counter history"
            );
        }
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct History<'a> {
    series: HashMap<Series<'a>, Vec<&'a Value>>,
    remaining: usize,
}

impl<'a> History<'a> {
    pub fn new(rows: &'a [Value], remaining: usize) -> Self {
        let mut index = Self {
            remaining,
            ..Self::default()
        };
        for row in rows {
            index.series.entry(series(row)).or_default().push(row);
        }
        index
    }
    fn readings(&mut self, first: &'a Value) -> Result<&[&'a Value]> {
        let Some(rows) = self.series.get(&series(first)) else {
            return Ok(&[]);
        };
        self.remaining = self
            .remaining
            .checked_sub(rows.len())
            .context("counter history work limit exceeded, narrow or regroup the input")?;
        Ok(rows)
    }
}

fn interrupted(row: &Value) -> bool {
    row.get("reset").is_some_and(|r| r != false)
        || row.get("continuous").is_some_and(|r| r != true)
        || row.get("valid").is_some_and(|r| r != true)
        || row.get("lost").is_some_and(|r| r != false)
        || row["time_order"] == "nonmonotonic"
}

pub(crate) fn change<'a>(
    rows: &[&'a Value],
    spec: &Value,
    key: &str,
    history: &mut History<'a>,
) -> Result<Value> {
    let mut points = rows
        .iter()
        .map(|r| Ok((tick(r)?.context("missing counter time")?, *r)))
        .collect::<Result<Vec<_>>>()?;
    points.sort_by_key(|p| p.0);
    ensure!(points.len() >= 2, "need two readings");
    let (t0, first) = points[0];
    let (t1, last) = points[points.len() - 1];
    ensure!(
        points.windows(2).all(|p| p[0].0 < p[1].0),
        "ambiguous time order"
    );
    let a = field(first, key).context("missing initial reading")?;
    let b = field(last, key).context("missing final reading")?;
    let mut out = json!({"from":a,"to":b,"interval":[number(t0)?,number(t1)?],"value":null,"change":null,"rate":null});
    out["clock"] = clock(first);
    out["time_unit"] = json!(tick_unit(first));
    let counter = spec.get("counter").unwrap_or(spec);
    let options = [
        "modulus",
        "wraps",
        "continuous",
        "max_increment",
        "extended",
    ];
    if spec.get("counter").is_some() {
        ensure!(
            counter
                .as_object()
                .is_some_and(|obj| obj.keys().all(|k| options.contains(&k.as_str())))
                && options.iter().all(|k| spec.get(*k).is_none()),
            "expected a single counter definition"
        );
    }
    for k in ["continuous", "extended"] {
        ensure!(
            counter.get(k).is_none_or(Value::is_boolean),
            "expected boolean {k}"
        );
    }
    for k in ["modulus", "wraps", "max_increment"] {
        ensure!(
            counter.get(k).is_none_or(Value::is_u64),
            "invalid counter {k}"
        );
    }
    ensure!(
        counter["extended"] != true
            || counter.get("modulus").is_none() && counter.get("wraps").is_none(),
        "extended counter cannot also count wraps"
    );
    let cumulative = spec.get("counter").is_some()
        || options.iter().any(|k| counter.get(*k).is_some())
        || first["quantity"] == "cumulative"
        || first["kind"] == "counter";
    const INSTANCE: &[&str] = &[
        "scope",
        "counter",
        "pid",
        "tid",
        "provider",
        "device",
        "context",
        "queue",
        "stream",
        "handle",
        "socket_cookie",
        "socket_generation",
        "network_namespace",
        "endpoint",
        "kernel_event_id",
        "cpu_filter",
        "pmu_cpus",
        "core_type",
        "pmu",
    ];
    if cumulative {
        let left = point_bounds(first)?.context("missing initial time")?.0;
        let right = point_bounds(last)?.context("missing final time")?.1;
        let mut extra = Vec::new();
        let mut references = Vec::new();
        for &row in history.readings(first)? {
            if !same_domain(first, row)
                || INSTANCE.iter().any(|&k| first[k] != row[k])
                || field(row, key).is_none() && !interrupted(row)
            {
                continue;
            }
            if let Some((lo, hi)) = point_bounds(row)?
                && (hi < left || lo > right)
            {
                continue;
            }
            let Some(t) = tick(row)? else {
                out["reason"] = json!("untimed counter history");
                out["continuity_refs"] = json!([super::reference(row)]);
                return Ok(out);
            };
            if let Ok(index) = points.binary_search_by_key(&t, |p| p.0)
                && (std::ptr::eq(points[index].1, row) || super::same_report(points[index].1, row))
            {
                continue;
            }
            references.push(super::reference(row));
            extra.push((t, row));
        }
        if !extra.is_empty() {
            out["continuity_refs"] = json!(references);
            points.extend(extra);
            points.sort_by_key(|p| p.0);
            points.dedup_by(|x, y| x.0 == y.0 && super::same_report(x.1, y.1));
            if points[0].0 < t0 || points[points.len() - 1].0 > t1 {
                out["reason"] = json!("uncertain counter order");
                return Ok(out);
            }
        }
    }
    for (_, row) in &points {
        ensure!(same_domain(first, row), "incompatible counter clocks");
        ensure!(
            series(first) == series(row) && INSTANCE.iter().all(|&k| first[k] == row[k]),
            "mismatched counter instance"
        );
        if interrupted(row) {
            out["reason"] = json!("counter continuity unknown");
            return Ok(out);
        }
        for prop in [
            "clock",
            "unit",
            "privilege_filter",
            "scaled",
            "definition",
            "counter_width",
            "group_ids",
        ] {
            ensure!(first[prop] == row[prop], "mismatched counter {prop}");
        }
        if cumulative && field(row, key).is_none_or(|v| !v.is_number()) {
            out["reason"] = json!("invalid counter reading");
            return Ok(out);
        }
    }
    for w in points.windows(2) {
        if let (Some((_, upper)), Some((lower, _))) = (point_bounds(w[0].1)?, point_bounds(w[1].1)?)
            && upper >= lower
        {
            out["reason"] = json!("uncertain counter order");
            return Ok(out);
        }
    }
    if first["provider"] == "perf_event_open"
        && points.iter().any(|(_, row)| row["mode"] == "counting")
    {
        if points.iter().any(|(_, row)| {
            row["mode"] != "counting"
                || row["running_ns"]
                    .as_u64()
                    .zip(row["enabled_ns"].as_u64())
                    .is_none_or(|(r, e)| r > e)
        }) {
            out["reason"] = json!("invalid perf counting mode or absolute scheduling times");
            return Ok(out);
        }
        let mut enabled = 0_u64;
        let mut running = 0_u64;
        let mut unscheduled = 0;
        for pair in points.windows(2) {
            let delta = |key: &str| {
                pair[1].1[key]
                    .as_u64()?
                    .checked_sub(pair[0].1[key].as_u64()?)
            };
            let (Some(e), Some(r)) = (delta("enabled_ns"), delta("running_ns")) else {
                out["reason"] = json!("missing or decreasing perf scheduling times");
                return Ok(out);
            };
            if r > e {
                out["reason"] = json!("invalid perf scheduling interval");
                return Ok(out);
            }
            enabled += e;
            running += r;
            unscheduled += usize::from(r == 0);
        }
        let restricted = !first["cpu_filter"].is_null() || !first["pmu_cpus"].is_null();
        let multiplexed = (!restricted || running == enabled).then_some(running < enabled);
        out["scheduling"] = json!({"enabled_ns":enabled,"running_ns":running,
             "cpu_filter":first["cpu_filter"],"pmu_cpus":first["pmu_cpus"],
             "multiplexed":multiplexed,"unscheduled_ns":enabled-running,"unscheduled_intervals":unscheduled,
             "basis":"unscaled count during scheduled periods only"});
        if multiplexed.is_none() {
            out["scheduling"]["coverage_limit"] = json!(
                "time outside the selected CPU or PMU mask and multiplexing are indistinguishable"
            );
        }
        if running == 0 && !matches!(key, "enabled_ns" | "running_ns") {
            out["reason"] = json!("no event running time in the selected interval");
            return Ok(out);
        }
    }
    if cumulative
        && counter["continuous"] != true
        && !points.iter().all(|(_, r)| r["continuous"] == true)
    {
        out["reason"] = json!("counter continuity unproven");
        return Ok(out);
    }
    if cumulative && counter["continuous"] == false {
        out["reason"] = json!("counter continuity unknown");
        return Ok(out);
    }
    let delta = if cumulative && counter["extended"] != true {
        let Some(m) = integer(&counter["modulus"]) else {
            out["reason"] = json!("unknown wrap count");
            return Ok(out);
        };
        ensure!(m > 0, "invalid modulus");
        let readings = points
            .iter()
            .map(|(_, row)| integer(field(row, key)?))
            .collect::<Option<Vec<_>>>()
            .context("counter requires integral readings")?;
        ensure!(
            readings.iter().all(|n| (0..m).contains(n)),
            "counter outside modulus"
        );
        let minimum = readings.windows(2).filter(|w| w[1] < w[0]).count() as i128;
        let raw = readings[readings.len() - 1] - readings[0];
        let limit = integer(&counter["max_increment"]);
        let wraps = if let Some(n) = integer(&counter["wraps"]) {
            n
        } else if limit.is_some_and(|limit| raw + (minimum + 1) * m > limit) {
            minimum
        } else {
            out["reason"] = json!("unknown wrap count");
            return Ok(out);
        };
        ensure!(wraps >= minimum, "contradictory wraps");
        let increment = wraps
            .checked_mul(m)
            .and_then(|n| n.checked_add(raw))
            .context("counter overflow")?;
        ensure!(
            limit.is_none_or(|limit| increment <= limit),
            "increment exceeds bound"
        );
        out["wraps"] = number(wraps)?;
        number(increment)?
    } else {
        let change = difference(b, a)?;
        if cumulative {
            for pair in points.windows(2) {
                let a = field(pair[0].1, key).context("missing reading")?;
                let b = field(pair[1].1, key).context("missing reading")?;
                if super::statistics::order(b, a).is_lt() {
                    out["reason"] = json!("extended counter decreased");
                    return Ok(out);
                }
            }
        }
        change
    };
    if let Some(max) = counter.get("max_increment") {
        ensure!(
            !super::statistics::order(&delta, max).is_gt(),
            "increment exceeds bound"
        );
    }
    out["change"] = delta.clone();
    if spec["op"] == "rate" {
        let scale = if tick_unit(first) == "ns" {
            1e9
        } else {
            numeric(&spec["ticks_per_second"])?
        };
        ensure!(scale > 0., "invalid clock rate");
        if let (Some((a, b)), Some((c, d))) = (point_bounds(first)?, point_bounds(last)?)
            && (a != b || c != d)
        {
            out["duration_bounds"] = json!([number(c - b)?, number(d - a)?]);
            out["reason"] = json!("uncertain counter duration");
            return Ok(out);
        }
        let numerator = numeric(&delta)?;
        let rate = numerator * scale / numeric(&number(t1 - t0)?)?;
        ensure!(rate != 0. || numerator == 0., "rate underflow");
        out["rate"] = finite(rate)?;
        out["division_method"] = json!("binary64 scaled quotient, no rounding error bound");
        out["rate_unit"] = json!("per second");
        if let Some(unit) = super::unit(first, key).and_then(Value::as_str) {
            out["input_unit"] = json!(unit);
            out["unit"] = json!(format!("{unit}/s"));
        }
        out["value"] = out["rate"].clone();
    } else if spec["op"] == "change" {
        out["value"] = delta
    } else {
        bail!("invalid counter operation")
    }
    Ok(out)
}
