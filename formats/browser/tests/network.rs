use hunin_browser_formats::{chromium, firefox};
use serde_json::{Value, json, to_vec};

fn projected(rows: &[Value]) -> Vec<&Value> {
    let markers = rows
        .iter()
        .filter(|r| r["kind"] == "browser.network")
        .collect::<Vec<_>>();
    assert!(markers.iter().all(|r| r["additive"] == false));
    assert!(
        !String::from_utf8(to_vec(&markers).unwrap())
            .unwrap()
            .contains("secret")
    );
    markers
}

#[test]
fn trace_offsets_chunk_and_finish_have_distinct_boundaries() {
    let event =
        |name, data| json!({"name":name,"pid":41,"tid":5,"ph":"I","ts":32,"args":{"data":data}});
    let trace = [
        event(
            "ResourceSendRequest",
            json!({"url":"http://secret:secret@host/?secret","requestId":"41.3","requestMethod":"GET"}),
        ),
        event(
            "ResourceReceiveResponse",
            json!({
            "requestId":"41.3","headers":[{"name":"Set-Cookie","value":"secret"}],
            "timing":{"requestTime":3.125,"dnsStart":-1.0,"dnsEnd":-1.0,"connectStart":1,"connectEnd":12,
                "sslStart":2.125,"sslEnd":11,"sendStart":12.125,"sendEnd":12.5},
            "connectionId":7,"connectionReused":true,"statusCode":206,"encodedDataLength":102}),
        ),
        event(
            "ResourceReceivedData",
            json!({"requestId":"41.3","encodedDataLength":71}),
        ),
        event(
            "ResourceFinish",
            json!({"requestId":"41.3","didFail":true,"encodedDataLength":0,"decodedBodyLength":0}),
        ),
        event(
            "ResourceFinish",
            json!({"requestId":"42.3","didFail":false,"encodedDataLength":230,"decodedBodyLength":580}),
        ),
    ];
    let rows = chromium(&to_vec(&trace).unwrap()).unwrap();
    let n = projected(&rows);
    assert_eq!(n.len(), 5);
    for (i, r) in n.iter().enumerate() {
        assert_eq!(r["index"], i);
        assert_eq!(r["clock"], "chromium.trace");
        assert_eq!(r["time_ns"], 32_000);
        assert_eq!(r["request_id"], trace[i]["args"]["data"]["requestId"]);
        assert_eq!(rows[i]["native"], trace[i]);
    }
    assert_eq!(n[1]["timing"]["tls"]["start_ns"], 3_127_125_000u64);
    assert_eq!(n[1]["timing"]["tls"]["duration_ns"], 8_875_000);
    assert!(n[1]["timing"].get("dns").is_none());
    assert_eq!(n[1]["units"]["timing"]["send"]["duration_ns"], "ns");
    assert_eq!(n[1]["connection_reused"], true);
    assert_eq!(n[2]["reported_chunk_bytes"], 71);
    assert_eq!(n[3]["outcome"], "failed");
    assert!(n[3].get("encoded_total_bytes").is_none());
    assert!(n[3].get("decoded_body_bytes").is_none());
    assert_eq!(n[4]["encoded_total_bytes"], 230);
    assert_eq!(n[4]["decoded_body_bytes"], 580);
}

#[test]
fn invalid_and_missing_times_or_identities_do_not_turn_into_zeroes() {
    let response = |timing| {
        json!({"name":"ResourceReceiveResponse","ph":"I","ts":1,
        "args":{"data":{"requestId":"secret","connectionId":0,"encodedDataLength":-1,
            "protocol":"secret","timing":timing}}})
    };
    let rows = chromium(
        &to_vec(&[
            response(json!({"connectStart":0,"connectEnd":1})),
            response(json!({"requestTime":2,"sslStart":4,"sslEnd":3,"connectStart":123})),
            response(json!({"requestTime":9_223_372_036i64,"sendStart":1234,"sendEnd":2345})),
        ])
        .unwrap(),
    )
    .unwrap();
    let n = projected(&rows);
    assert_eq!(n.len(), 3);
    for row in &n {
        for absent in [
            "request_id",
            "timing",
            "encoded_at_response_bytes",
            "connection_id",
            "connection_reused",
        ] {
            assert!(row.get(absent).is_none());
        }
    }
    assert!(n[0]["timing_unresolved"]["base"].is_string());
    assert!(n[1]["timing_unresolved"]["tls"].is_string());
}

#[test]
fn gecko_channels_keep_process_specific_timings_and_counts() {
    let process = |role, pid, data| {
        json!({"meta":{"version":36,"sampleUnits":{"time":"ms"}},
        "threads":[{"processType":role,"tid":pid,"pid":pid,"stringTable":["Load 3: http://host/secret"],
            "markers":{"schema":{"name":0,"startTime":1,"endTime":2,"phase":3,"data":4},
                "data":[[0,1.1,3.5,1,data]]},"samples":{"data":[]}}]})
    };
    let mut profile = process(
        "default",
        7,
        json!({"type":"Network","id":31,"status":"STATUS_CANCEL",
        "requestStatus":"NS_BINDING_ABORTED","count":1000,"innerWindowID":33,"URI":"secret"}),
    );
    profile["processes"] = json!([process(
        "tab",
        9,
        json!({"type":"Network","id":31,"status":"STATUS_STOP",
        "requestStatus":"NS_BINDING_ABORTED","count":1169,"responseStatus":200,"URI":"secret",
        "requestStart":1.132,"responseStart":2.9,"responseEnd":3.1,"secureConnectionStart":1.0,"connectEnd":1.1})
    )]);
    let rows = firefox(&to_vec(&profile).unwrap()).unwrap();
    let n = projected(&rows);
    assert_eq!(n.len(), 2);
    assert_eq!(n[0]["request_id"], n[1]["request_id"]);
    assert_ne!(n[0]["target"], n[1]["target"]);
    assert_ne!(n[0]["clock"], n[1]["clock"]);
    assert_eq!(n[0]["outcome"], "cancelled");
    assert_eq!(n[0]["gecko_count_bytes"], 1000);
    assert_eq!(n[0]["units"]["gecko_count_bytes"], "bytes");
    assert_eq!(n[0]["context"], 33);
    assert_eq!(n[1]["outcome"], "aborted");
    assert_eq!(n[1]["gecko_count_bytes"], 1169);
    assert_eq!(n[1]["timing"]["tls"]["duration_ns"], 100_000);
    assert_eq!(
        n[1]["timing"]["request_to_response"]["duration_ns"],
        1_768_000
    );
    assert_eq!(n[1]["timing"]["response"]["start_ns"], 2_900_000);
    assert!(n[1].get("connection_reused").is_none());
}
