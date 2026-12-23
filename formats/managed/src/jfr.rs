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

// java.time.Duration prints PT with optional hours, minutes and fractional
// seconds. Event durations are nonnegative and can have nanosecond precision.
fn nanos(value: &Value) -> Result<u64> {
    let mut text = value
        .as_str()
        .and_then(|s| s.strip_prefix("PT"))
        .filter(|s| !s.is_empty())
        .context("invalid JFR duration")?;
    let mut total = 0_u64;
    for (unit, scale) in [
        ('H', 3_600_000_000_000_u64),
        ('M', 60_000_000_000),
        ('S', 1_000_000_000),
    ] {
        let Some((number, tail)) = text.split_once(unit) else {
            continue;
        };
        let (integer, fraction) = match number.split_once('.') {
            None => (number, 0),
            Some((whole, part)) => {
                ensure!(
                    unit == 'S'
                        && (1..=9).contains(&part.len())
                        && part.bytes().all(|b| b.is_ascii_digit()),
                    "invalid fractional duration"
                );
                (
                    whole,
                    part.parse::<u64>()? * 10_u64.pow(9 - part.len() as u32),
                )
            }
        };
        ensure!(
            integer.bytes().all(|b| b.is_ascii_digit()),
            "invalid JFR duration"
        );
        total = integer
            .parse::<u64>()?
            .checked_mul(scale)
            .and_then(|v| total.checked_add(v))
            .and_then(|v| v.checked_add(fraction))
            .context("JFR duration overflow")?;
        text = tail;
    }
    ensure!(text.is_empty(), "invalid JFR duration suffix");
    Ok(total)
}

fn thread_id(value: &Value) -> Option<u64> {
    value.as_u64().filter(|&n| n != 0)
}

fn threads(row: &mut Value, v: &Value, ty: &str) {
    let thread = if matches!(ty, "jdk.ExecutionSample" | "jdk.NativeMethodSample") {
        &v["sampledThread"]
    } else if matches!(
        ty,
        "jdk.ThreadStart" | "jdk.ThreadEnd" | "jdk.ThreadAllocationStatistics"
    ) {
        &v["thread"]
    } else {
        &v["eventThread"]
    };
    if matches!(ty, "jdk.VirtualThreadStart" | "jdk.VirtualThreadEnd") {
        // eventThread reports the producer. The explicit ID identifies the
        // virtual thread whose lifetime the event describes.
        row["worker"] = json!(thread_id(&v["javaThreadId"]));
        row["virtual"] = json!(true);
        if !row["worker"].is_null() && row["worker"] == thread["javaThreadId"] {
            row["thread_name"] = thread["javaName"].clone();
        }
    } else if thread.is_object() {
        row["worker"] = json!(thread_id(&thread["javaThreadId"]));
        row["os_thread"] = json!(thread_id(&thread["osThreadId"]));
        row["virtual"] = thread["virtual"].clone();
        row["thread_name"] = thread["javaName"].clone();
    }
    let (key, relation) = match ty {
        "jdk.ThreadStart" => ("parentThread", "started thread"),
        "jdk.JavaMonitorEnter" => ("previousOwner", "previous monitor owner"),
        "jdk.JavaMonitorWait" => ("notifier", "notified waiter"),
        "jdk.VirtualThreadPinned" => ("carrierThread", "carried pinned virtual thread"),
        _ => return,
    };
    if let (Some(from), Some(to)) = (thread_id(&v[key]["javaThreadId"]), row["worker"].as_u64()) {
        row["links"] = json!([{"from":{"worker":from},"to":{"worker":to},"type":relation,"authority":"observed"}]);
    }
}

fn details(row: &mut Value, v: &Value, ty: &str) -> Result<()> {
    if let Some(id) = v.get("gcId") {
        row["gc_id"] = id.clone();
    }
    match ty {
        "jdk.DataLoss" => {
            row["lost_bytes"] = v["amount"].clone();
        }
        "jdk.CPUTimeSamplesLost" => {
            let n = v["lostSamples"]
                .as_u64()
                .context("invalid JFR CPU sample loss")?;
            row["lost"] = json!(n > 0);
            row["lost_samples"] = json!(n);
            row["units"]["lost_samples"] = json!("count");
        }
        "jdk.VirtualThreadSubmitFailed" => {
            row["submitted_thread"] = json!(thread_id(&v["javaThreadId"]));
        }
        "jdk.VirtualThreadPinned" => {
            row["carrier_worker"] = json!(thread_id(&v["carrierThread"]["javaThreadId"]));
            row["blocking_operation"] = v["blockingOperation"].clone();
            row["pinned_reason"] = v["pinnedReason"].clone();
            row["pinned_ns"] = row["duration_ns"].clone();
        }
        "jdk.GarbageCollection" => {
            row["cause"] = v["cause"].clone();
            if let Some(duration) = v.get("sumOfPauses") {
                row["reported_pause_total_ns"] = json!(nanos(duration)?);
            }
        }
        "jdk.GCPhasePause" => row["pause_ns"] = row["duration_ns"].clone(),
        "jdk.GCPhaseConcurrent" => row["concurrent_ns"] = row["duration_ns"].clone(),
        "jdk.GCHeapSummary" => {
            row["heap_used_bytes"] = v["heapUsed"].clone();
            row["phase"] = v["when"].clone();
        }
        "jdk.ObjectAllocationSample" => {
            row["sample_weight_bytes"] = v["weight"].clone();
            row["class"] = v["objectClass"]["name"].clone();
        }
        "jdk.ObjectAllocationInNewTLAB" | "jdk.ObjectAllocationOutsideTLAB" => {
            row["object_bytes"] = v["allocationSize"].clone();
            row["class"] = v["objectClass"]["name"].clone();
        }
        "jdk.ThreadAllocationStatistics" => {
            row["cumulative_allocated_bytes"] = v["allocated"].clone()
        }
        "jdk.Compilation" | "jdk.Deoptimization" => {
            row["method"] = frame(v)?;
            row["compile_id"] = v["compileId"].clone();
            row["compiler"] = v["compiler"].clone();
            if ty == "jdk.Compilation" {
                row["tier"] = v["compileLevel"].clone();
                row["code_bytes"] = v["codeSize"].clone();
                row["success"] = v.get("succeded").unwrap_or(&v["succeeded"]).clone();
            } else {
                row["reason"] = v["reason"].clone();
            }
        }
        "jdk.ClassLoad" | "jdk.ClassDefine" => {
            row["class"] = v.get("loadedClass").unwrap_or(&v["definedClass"])["name"].clone();
        }
        "jdk.JavaMonitorWait" | "jdk.JavaMonitorEnter" | "jdk.ThreadPark" | "jdk.ThreadSleep" => {
            row["wait_ns"] = row["duration_ns"].clone();
            row["monitor_address"] = v["address"].clone();
        }
        "jdk.FileRead" | "jdk.FileWrite" | "jdk.SocketRead" | "jdk.SocketWrite" => {
            let read = ty.ends_with("Read");
            row["direction"] = json!(if read { "read" } else { "write" });
            row["application_bytes"] = v[if read { "bytesRead" } else { "bytesWritten" }].clone();
            if let Some(path) = v.get("path") {
                row["path"] = path.clone();
            }
        }
        _ => {}
    }
    Ok(())
}

/// JDK jfr print --json output. A sampled appearance is one count, never an
/// exact invocation count or a measurement of the method's CPU duration.
pub fn jfr(bytes: &[u8]) -> Result<Vec<Value>> {
    let data: Value = serde_json::from_slice(bytes)?;
    let events = data["recording"]["events"]
        .as_array()
        .context("expected JFR JSON recording.events")?;
    let mut out = Rows::default();
    out.push(json!({"kind":"jfr.recording","decoder":"jfr-json-v3","events":events.len(),
        "samples":"one observation per sample. runtime thread state does not establish scheduled CPU time",
        "code_versions":"compile IDs refer to compiler events. stack frames without a compile ID have unknown version",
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
        if let Some(duration) = v.get("duration") {
            let elapsed = nanos(duration)?;
            let start = row["time_ns"]
                .as_i64()
                .context("JFR duration missing timestamp")?;
            row["duration_ns"] = json!(elapsed);
            row["end_ns"] = json!(
                start
                    .checked_add_unsigned(elapsed)
                    .context("JFR end timestamp overflow")?
            );
        }
        let sample = matches!(
            ty,
            "jdk.ExecutionSample" | "jdk.NativeMethodSample" | "jdk.CPUTimeSample"
        );
        let trace = &v["stackTrace"];
        if sample || !trace.is_null() {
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
            row[if sample { "stack" } else { "event_stack" }] = Value::Array(stack);
            row["truncated"] = trace["truncated"].clone();
        }
        threads(&mut row, v, ty);
        if sample {
            ensure!(row["time_ns"].is_i64(), "JFR sample missing timestamp");
            row["kind"] = json!("jfr.sample");
            row["state"] = v["state"].clone();
            row["name"] = json!(ty);
            row["value"] = json!(1);
            row["unit"] = json!("count");
            if ty == "jdk.CPUTimeSample" {
                let failed = v["failed"]
                    .as_bool()
                    .context("missing JFR CPU stack outcome")?;
                row["sample_failed"] = json!(failed);
                row["safepoint_biased"] = v["biased"].clone();
                row["sampling_period_ns"] = json!(nanos(&v["samplingPeriod"])?);
                if failed {
                    row["stack"] = json!([]);
                }
            }
        } else {
            details(&mut row, v, ty)?;
        }
        out.push(row)?;
    }
    Ok(out.rows)
}
