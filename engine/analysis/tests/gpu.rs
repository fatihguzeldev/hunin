use hunin_analysis::{decode, query};
use serde_json::{Value, json};

#[test]
fn raw_units_and_repeated_names_keep_dispatch_identity() {
    let csv = r#""ID","Process ID","Process Name","Host Name","Kernel Name","Context","Stream","launch__grid_size","sm__warps_active.avg.pct_of_peak_sustained_active","new__counter"
"","","","","","","","","%","cycles"
"0","42","prog","h","add(int, int)","3","7","16","77.5","9007199254740993"
"1","42","prog","h","add(int, int)","3","9","4","N/A","0"
"#;
    let rows = decode("ncu-csv", csv.as_bytes()).unwrap();
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[2]["value"], 9007199254740993u64);
    assert_eq!(rows[5]["value"], 0);
    let selected = query(&rows, &json!({"op":"gpu","where":{"unit":"%"}})).unwrap();
    let reports = &selected["rows"];
    assert_eq!(reports[0]["kernel"], "add(int, int)");
    assert_eq!(reports[0]["result"]["value"], 77.5);
    assert!(reports[1]["result"]["value"].is_null());
    assert_eq!(reports[1]["result"]["reported"], "N/A");
    assert_ne!(reports[0]["dispatch"], reports[1]["dispatch"]);
    assert_ne!(reports[0]["stream"], reports[1]["stream"]);
    assert!(reports[1]["result"]["pass"].is_null());
    assert!(query(&rows, &json!({"op":"total","where":{"unit":"%"}})).is_err());
    for broken in [
        csv.replace("new__counter", "launch__grid_size"),
        csv.replace("\"4\",\"N/A\"", "\"4\""),
        csv.replace("\"1\",\"42\"", "\"0\",\"42\""),
    ] {
        assert!(decode("ncu-csv", broken.as_bytes()).is_err());
    }
}

#[test]
fn nsys_intervals_expose_correlation_and_transfer_denominator() {
    let csv = "Start (ns),Duration (ns),CorrId,Device,Ctx,Strm,Bytes (B),Name\n10,12,77,GPU,1,7,,foo\n15,10,,GPU,1,8,80,Copy\n";
    let rows = decode("nsys-csv", csv.as_bytes()).unwrap();
    let result = query(&rows, &json!({"op":"gpu"})).unwrap();
    assert_eq!(result["rows"][0]["result"]["correlation"], "77");
    assert!(result["rows"][1]["result"]["correlation"].is_null());
    assert_eq!(
        result["rows"][1]["result"]["elapsed_bandwidth"]["bytes_per_second"],
        8e9
    );
    let occupancy = query(&rows, &json!({"op":"occupancy"})).unwrap();
    assert_eq!(occupancy["rows"][0]["occupied"], 15);
    assert_eq!(occupancy["rows"][0]["overlap"], 7);
    assert!(decode("nsys-csv", csv.replace("(ns)", "(ms)").as_bytes()).is_err());
}

fn project(row: Value) -> Value {
    query(&[row], &json!({"op":"gpu"})).unwrap()["rows"][0]["result"].clone()
}

#[test]
fn theoretical_cuda_limits_do_not_supply_achieved_occupancy() {
    let result = project(
        json!({"name":"cuda_interval","scope":"stream","value":2.1,"unit":"ms",
        "theoretical_blocks_per_sm":8,"warp_size":32,"threads_per_block":128,"max_threads_per_sm":2048}),
    );
    assert_eq!(result["theoretical_occupancy"]["fraction"], 0.5);
    assert!(result["achieved_occupancy"].is_null());
    assert_eq!(result["stream_interval_ms"], 2.1);
}

#[test]
fn render_pass_endpoints_retain_stage_and_counter_scope() {
    let result = project(
        json!({"name":"gpu_execution","scope":"command_buffer","unit":"s","device":"apple",
        "operation":"render-1","counter_scope":"render_encoder","counter_set":"timestamp",
        "available_counter_sets":[{"name":"timestamp","counters":["time"]}],
        "raw_uint64_samples":[10,20,18,32],"gpu_start_s":3.,"gpu_end_s":4.,"wait_begin_s":1.,"wait_end_s":5.}),
    );
    assert_eq!(result["counter_pairs"][1]["stage"], "fragment");
    assert_eq!(result["counter_pairs"][0]["end"], 20);
    assert_eq!(result["device_execution_s"], 1.);
    assert_eq!(result["host_wait_s"], 4.);
    assert!(result["queue_delay"].is_null());
    assert!(result["draw_attribution"].is_null());
}
