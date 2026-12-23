//! bun:jsc worker traces use a leaf-first stack and seconds on the JSC
//! sampling clock. Bun's main CLI profile uses a different time domain.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

fn nanos(seconds: &Value) -> Result<i64> {
    let value = seconds.as_f64().context("missing JSC sample time")?;
    ensure!((0.0..9e9).contains(&value), "invalid JSC sample time");
    Ok((value.trunc() as i64) * 1_000_000_000 + (value.fract() * 1e9).round() as i64)
}

pub fn sampling(input: &[u8], binding: Option<&Value>) -> Result<Vec<Value>> {
    ensure!(input.len() <= 32 << 20, "profile exceeds byte limit");
    let profile: Value = serde_json::from_slice(input)?;
    let traces = profile["traces"].as_array().context("missing JSC traces")?;
    let sources = profile
        .get("sources")
        .map(|v| v.as_array().context("invalid JSC script list"))
        .transpose()?;
    ensure!(
        traces.len() + sources.map_or(0, Vec::len) < 500_000,
        "JSC record limit exceeded"
    );
    let mut identity = json!({"runtime":"bun","engine":"javascriptcore"});
    if let Some(info) = binding {
        let worker = info["worker"]
            .as_u64()
            .filter(|id| *id > 0)
            .context("missing worker")?;
        ensure!(
            info["engine"] == "javascriptcore"
                && info["runtime"] == "bun"
                && info["pid"].as_u64().is_some_and(|pid| pid > 0),
            "invalid JSC profile identity"
        );
        identity["pid"] = info["pid"].clone();
        identity["worker"] = json!(worker.to_string());
        identity["context"] = json!(format!("worker-{worker}"));
    }
    let mut header = identity.clone();
    header["kind"] = json!("cpuprofile");
    header["decoder"] = json!("javascriptcore-sampling-v1");
    header["interval_s"] = profile["interval"].clone();
    header["version"] = binding.map_or(Value::Null, |b| b["version"].clone());
    let mut rows = vec![header];
    let mut budget = 128usize << 20;
    for source in sources.into_iter().flatten() {
        let mut item = identity.clone();
        item["kind"] = json!("cpuprofile.script");
        item["scriptId"] = source["sourceID"].clone();
        item["url"] = source["url"].clone();
        item["reason"] = json!("worker metadata only");
        rows.push(item);
    }
    let mut previous = None;
    for (index, trace) in traces.iter().enumerate() {
        let time = nanos(&trace["timestamp"])?;
        let frames = trace["frames"].as_array().context("missing JSC frames")?;
        ensure!(frames.len() <= 4096, "stack depth exceeds limit");
        let mut stack = Vec::with_capacity(frames.len());
        for frame in frames.iter().rev() {
            ensure!(frame.is_object(), "invalid JSC frame");
            let mut f = json!({"name":frame["name"],"file":frame["sourceURL"],"url":frame["sourceURL"],
                "scriptId":frame["sourceID"], "category":frame["category"], "flags":frame["flags"],
                "location":frame["location"], "generation":[identity["pid"],identity["worker"]],
                "id":[frame["sourceID"],frame["sourceURL"],frame["location"],frame["name"]]});
            // UINT32_MAX marks a missing position in JSC. Preserve it in the
            // native artifact without producing a fictitious source location.
            for (field, key) in [("line", "lineNumber"), ("column", "columnNumber")] {
                if let Some(n) = frame[field]
                    .as_u64()
                    .filter(|n| (1..u32::MAX as u64).contains(n))
                {
                    f[key] = json!(n - 1);
                }
            }
            budget = budget
                .checked_sub(serde_json::to_vec(&f)?.len())
                .context("JSC expansion exceeds limit")?;
            stack.push(f);
        }
        let mut row = identity.clone();
        row["kind"] = json!("cpuprofile.sample");
        row["name"] = json!("samples");
        row["value"] = json!(1);
        row["unit"] = json!("count");
        row["index"] = json!(index);
        row["clock"] = json!("javascriptcore.sampling");
        row["time_ns"] = json!(time);
        if let Some(last) = previous {
            row["delta_ns"] = json!(time - last);
            if time < last {
                row["time_order"] = json!("nonmonotonic");
            }
        }
        previous = Some(time);
        if stack.is_empty() {
            row["stack_status"] = json!("missing");
        }
        row["stack"] = Value::Array(stack);
        rows.push(row);
    }
    Ok(rows)
}

#[test]
fn worker_missing_samples_and_positions_are_not_repaired() {
    let traces = json!({"interval":0.001,"traces":[
       {"timestamp":1.5,"frames":[{"name":"native","line":u32::MAX},{"name":"caller","line":5,"column":1}]},
       {"timestamp":1.49,"frames":[]}
    ]});
    let bytes = serde_json::to_vec(&traces).unwrap();
    let rows = sampling(&bytes, None).unwrap();
    assert!(rows[0].get("pid").is_none());
    assert_eq!(rows[1]["time_ns"], 1_500_000_000);
    assert_eq!(rows[1]["stack"][0]["name"], "caller");
    assert_eq!(rows[1]["stack"][0]["lineNumber"], 4);
    assert_eq!(rows[1]["stack"][0]["columnNumber"], 0);
    assert!(rows[1]["stack"][1].get("lineNumber").is_none());
    assert_eq!(rows[2]["stack_status"], "missing");
    assert_eq!(rows[2]["delta_ns"], -10_000_000);
    assert_eq!(rows[2]["time_order"], "nonmonotonic");
    assert!(
        sampling(
            &bytes,
            Some(&json!({"pid":24,"runtime":"bun","engine":"javascriptcore","worker":0}))
        )
        .is_err()
    );
}
