use crate::{MAX_DEPTH, Rows};
use anyhow::{Context, Result, ensure};
use chrono::DateTime;
use serde_json::{Value, json};

fn frame(info: &Value) -> Result<Value> {
    let method = &info["method"];
    if method.is_null() {
        return Ok(Value::Null);
    }
    let class = &method["type"];
    let class_name = class["name"].as_str().context("missing JFR class")?;
    let name = method["name"].as_str().context("missing JFR method")?;
    let descriptor = method["descriptor"]
        .as_str()
        .context("missing JFR overload descriptor")?;
    let module = &class["package"]["module"];
    let loader = &class["classLoader"];
    let identity = json!([
        loader["name"],
        loader["type"]["name"],
        module["name"],
        module["version"],
        module["location"],
        class_name,
        name,
        descriptor
    ]);
    Ok(
        json!({"name":format!("{}.{name}",class_name.replace('/',".")),"id":identity,
        "descriptor":descriptor,"module":module["name"],"loader":loader["name"],
        "line":info["lineNumber"],"bytecode_index":info["bytecodeIndex"],"frame_type":info["type"]}),
    )
}

/// JDK jfr print --json output. A sampled appearance is one count, never an
/// exact invocation count or a measurement of the method's CPU duration.
pub fn jfr(bytes: &[u8]) -> Result<Vec<Value>> {
    let data: Value = serde_json::from_slice(bytes)?;
    let events = data["recording"]["events"]
        .as_array()
        .context("expected JFR JSON recording.events")?;
    let mut out = Rows::default();
    out.push(json!({"kind":"jfr.recording","decoder":"jfr-json-v1","events":events.len(),
        "identity_scope":"recording-local class, module, loader label, method and descriptor. exported loader labels may alias"}))?;
    for (i, event) in events.iter().enumerate() {
        let ty = event["type"].as_str().context("missing JFR event type")?;
        let v = &event["values"];
        ensure!(v.is_object(), "missing event fields");
        let mut row = json!({"kind":"jfr.event","index":i,"type":ty,"native":event,
            "lost":ty=="jdk.DataLoss","clock":"jfr.instant"});
        if let Some(t) = v.get("startTime") {
            let stamp = DateTime::parse_from_rfc3339(t.as_str().context("missing JFR instant")?)?;
            row["time_ns"] = json!(
                stamp
                    .timestamp_nanos_opt()
                    .context("JFR timestamp outside i64 epoch range")?
            );
        }
        if matches!(ty, "jdk.ExecutionSample" | "jdk.NativeMethodSample") {
            ensure!(row["time_ns"].is_i64(), "JFR sample missing timestamp");
            let trace = &v["stackTrace"];
            let stack = if trace.is_null() {
                vec![]
            } else {
                let frames = trace["frames"].as_array().context("invalid JFR frames")?;
                ensure!(frames.len() <= MAX_DEPTH, "JFR stack too deep");
                ensure!(
                    trace["truncated"].is_boolean(),
                    "missing JFR stack truncation status"
                );
                frames.iter().rev().map(frame).collect::<Result<Vec<_>>>()?
            };
            row["kind"] = json!("jfr.sample");
            row["stack"] = Value::Array(stack);
            row["truncated"] = trace["truncated"].clone();
            row["worker"] = v["sampledThread"]["javaThreadId"].clone();
            row["os_thread"] = v["sampledThread"]["osThreadId"].clone();
            row["state"] = v["state"].clone();
            row["name"] = json!(ty);
            row["value"] = json!(1);
            row["unit"] = json!("count");
        }
        out.push(row)?;
    }
    Ok(out.rows)
}
