//! A narrow projection of native network markers. The original trace is sensitive.
//! Never copy its URL-bearing labels, headers, payloads or arbitrary protocol text.
use super::nanos;
use serde_json::{Value, json};

fn network(event: &Value, provider: &str, stage: &str) -> Value {
    let mut row = json!({"kind":"browser.network","decoder":"browser-network-v1",
        "provider":provider,"stage":stage,
        "index":event["index"],"clock":event["clock"],"additive":false,
        "scope":"browser resource marker. Wire and application totals unresolved."});
    for key in [
        "pid", "tid", "worker", "time_ns", "start_ns", "end_ns", "context",
    ] {
        if let Some(value) = event.get(key).filter(|v| v.is_i64() || v.is_u64()) {
            row[key] = value.clone();
        }
    }
    row
}

fn headers(row: &mut Value, data: &Value, status: &str, protocol: &str) {
    if let Some(code @ 100..=599) = data[status].as_u64() {
        row["http_status"] = json!(code);
    }
    if let Some(value @ ("http/1.0" | "http/1.1" | "h2" | "h3")) = data[protocol].as_str() {
        row["protocol"] = json!(value);
    }
    if let Some(method @ ("GET" | "HEAD" | "POST" | "PUT" | "DELETE" | "OPTIONS" | "PATCH")) =
        data["requestMethod"].as_str()
    {
        row["method"] = json!(method);
    }
}

fn bytes(row: &mut Value, name: &str, value: &Value) {
    if value.is_u64() {
        row[name] = value.clone();
        row["units"][name] = json!("bytes");
    }
}

// Chromium reports millisecond offsets from requestTime (seconds). Gecko
// reports times directly in the process-relative millisecond clock.
fn timings(row: &mut Value, timing: &Value, base: i64, phases: &[(&str, &str, &str)]) {
    for &(key, start, end) in phases {
        let stamp = |name: &str| {
            let t = timing.get(name)?;
            (t.as_f64()? >= 0.0).then_some(())?;
            base.checked_add(nanos(t, 1_000_000).ok()?)
        };
        let (Some(start), Some(end)) = (stamp(start), stamp(end)) else {
            continue;
        };
        if end < start {
            row["timing_unresolved"][key] = json!("end precedes start");
            continue;
        }
        row["timing"][key] = json!({"start_ns":start,"end_ns":end,"duration_ns":end-start});
        row["units"]["timing"][key] = json!({"start_ns":"ns","end_ns":"ns","duration_ns":"ns"});
    }
}

pub(super) fn chromium(event: &Value, data: &Value) -> Option<Value> {
    let stage = match event["name"].as_str()? {
        "ResourceWillSendRequest" => "will_send",
        "ResourceSendRequest" => "dispatch",
        "ResourceReceiveResponse" => "response",
        "ResourceReceivedData" => "data",
        "ResourceFinish" => "finish",
        _ => return None,
    };
    let mut row = network(event, "chromium", stage);
    row["native_event"] = event["name"].clone();
    let id = &event["request_id"];
    let token = |s: &str| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if id.is_u64()
        || id.as_str().is_some_and(|s| {
            token(s)
                || (s.len() <= 48
                    && s.split_once('.').is_some_and(|(pid, n)| {
                        [pid, n].iter().all(|part| {
                            !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
                        })
                    }))
        })
    {
        row["request_id"] = id.clone();
    }
    if event["frame"].as_str().is_some_and(token) {
        row["frame"] = event["frame"].clone();
    }
    headers(&mut row, data, "statusCode", "protocol");
    let encoded = &data["encodedDataLength"];
    match stage {
        "response" => {
            if data["connectionId"].as_u64().is_some_and(|n| n > 0) {
                row["connection_id"] = data["connectionId"].clone();
            }
            for (key, field) in [
                ("connectionReused", "connection_reused"),
                ("fromCache", "from_cache"),
                ("fromServiceWorker", "from_service_worker"),
            ] {
                if data[key].is_boolean() {
                    row[field] = data[key].clone();
                }
            }
            bytes(&mut row, "encoded_at_response_bytes", encoded);
            let timing = &data["timing"];
            if let Ok(base @ 0..) = nanos(&timing["requestTime"], 1_000_000_000) {
                timings(
                    &mut row,
                    timing,
                    base,
                    &[
                        ("dns", "dnsStart", "dnsEnd"),
                        ("connect", "connectStart", "connectEnd"),
                        ("tls", "sslStart", "sslEnd"),
                        ("send", "sendStart", "sendEnd"),
                        (
                            "response_headers",
                            "receiveHeadersStart",
                            "receiveHeadersEnd",
                        ),
                    ],
                );
            } else if timing.is_object() {
                row["timing_unresolved"]["base"] = json!("missing or invalid requestTime");
            }
        }
        // Chromium 146 reports decoded bytes here for a gzip response.
        "data" => bytes(&mut row, "reported_chunk_bytes", encoded),
        "finish" => match data["didFail"].as_bool() {
            // A failed finish can report zero after a nonempty transfer. It also
            // does not establish whether the user or the network interrupted it.
            Some(true) => row["outcome"] = json!("failed"),
            Some(false) => {
                row["outcome"] = json!("complete");
                bytes(&mut row, "encoded_total_bytes", encoded);
                bytes(&mut row, "decoded_body_bytes", &data["decodedBodyLength"]);
            }
            None => {}
        },
        _ => {}
    }
    Some(row)
}

pub(super) fn gecko(marker: &Value, data: &Value, thread: &Value) -> Option<Value> {
    if data["type"] != "Network" {
        return None;
    }
    let stage = match data["status"].as_str()? {
        "STATUS_START" => "dispatch",
        "STATUS_STOP" => "finish",
        "STATUS_CANCEL" => "cancel",
        "STATUS_REDIRECT" => "redirect",
        _ => return None,
    };
    let mut row = network(marker, "gecko", stage);
    row["native_event"] = data["status"].clone();
    // Gecko observes a channel in several processes. The reported count can
    // include response headers in one and exclude them in another.
    row["worker"] = marker["worker"].clone();
    row["target"] = marker["target"].clone();
    if let Some(role @ ("default" | "tab" | "socket" | "gpu")) = thread["processType"].as_str() {
        row["process_type"] = json!(role);
    }
    if data["id"].is_u64() {
        row["request_id"] = data["id"].clone();
    }
    if let Some(cache @ ("Missed" | "Hit" | "Unresolved" | "Revalidated")) = data["cache"].as_str()
    {
        row["cache"] = json!(cache);
    }
    headers(&mut row, data, "responseStatus", "httpVersion");
    bytes(&mut row, "gecko_count_bytes", &data["count"]);
    let result = data["requestStatus"].as_str();
    if let Some(
        code @ ("NS_OK"
        | "NS_BINDING_ABORTED"
        | "NS_ERROR_NET_TIMEOUT"
        | "NS_ERROR_NET_RESET"
        | "NS_ERROR_CONNECTION_REFUSED"
        | "NS_ERROR_UNKNOWN_HOST"),
    ) = result
    {
        row["request_status"] = json!(code);
    }
    match (stage, result) {
        ("cancel", _) => row["outcome"] = json!("cancelled"),
        ("finish", Some("NS_BINDING_ABORTED")) => row["outcome"] = json!("aborted"),
        ("finish", Some("NS_OK")) => row["outcome"] = json!("complete"),
        ("finish", Some(code)) if code.starts_with("NS_ERROR_") => row["outcome"] = json!("failed"),
        _ => {}
    }
    timings(
        &mut row,
        data,
        0,
        &[
            ("dns", "domainLookupStart", "domainLookupEnd"),
            ("connect", "connectStart", "connectEnd"),
            ("tcp", "connectStart", "tcpConnectEnd"),
            ("tls", "secureConnectionStart", "connectEnd"),
            ("request_to_response", "requestStart", "responseStart"),
            ("response", "responseStart", "responseEnd"),
        ],
    );
    Some(row)
}
