use super::{
    field,
    statistics::{difference, finite, integer, number, numeric},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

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

pub(crate) fn tick(row: &Value) -> Result<Option<i128>> {
    read(row, &["time_ns", "start_ns", "time", "start"])
}

fn span(row: &Value) -> Result<Option<(i128, i128)>> {
    let Some(start) = tick(row)? else {
        return Ok(None);
    };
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
    if let Some(t) = row.get("time_bounds") {
        let a = integer(&t[0]).context("missing time lower bound")?;
        let b = integer(&t[1]).context("missing time upper bound")?;
        ensure!(a <= b, "reversed mapped time");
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
            row["clock"] == rows[0]["clock"] && row["epoch"] == rows[0]["epoch"],
            "unrelated clocks or epochs"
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
        json!({"value":number(union)?,"occupied":number(union)?,"summed":number(total)?,"overlap":number(total-union)?,"clock":rows.first().map(|r|&r["clock"])}),
    )
}

pub(crate) fn change(rows: &[&Value], spec: &Value, key: &str) -> Result<Value> {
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
    for (_, row) in &points {
        for prop in [
            "clock",
            "epoch",
            "target",
            "scope",
            "counter",
            "name",
            "unit",
            "_source",
            "_generation",
            "_recording",
        ] {
            ensure!(first[prop] == row[prop], "mismatched counter {prop}");
        }
        if row["reset"] == true || row["reset"] == "unknown" || row["continuous"] == false {
            out["reason"] = json!("counter continuity unknown");
            return Ok(out);
        }
    }
    let counter = spec.get("counter").unwrap_or(spec);
    let cumulative = counter.get("modulus").is_some()
        || counter.get("extended").is_some()
        || first["kind"] == "counter";
    if cumulative
        && counter["continuous"] != true
        && !points.iter().all(|(_, r)| r["continuous"] == true)
    {
        out["reason"] = json!("counter continuity unproven");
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
                ensure!(
                    !super::statistics::order(b, a).is_lt(),
                    "extended counter decreased"
                );
            }
        }
        change
    };
    out["change"] = delta.clone();
    if spec["op"] == "rate" {
        let scale = if first.get("time_ns").is_some() {
            1e9
        } else {
            numeric(&spec["ticks_per_second"])?
        };
        ensure!(scale > 0., "invalid clock rate");
        out["rate"] = finite(numeric(&delta)? * scale / numeric(&number(t1 - t0)?)?)?;
        out["rate_unit"] = json!("per second");
        out["value"] = out["rate"].clone();
    } else if spec["op"] == "change" {
        out["value"] = delta
    } else {
        bail!("invalid counter operation")
    }
    Ok(out)
}
