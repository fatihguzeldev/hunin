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
fn partition_and_configuration_reports_do_not_grant_counter_access() {
    let partition = project(json!({"kind":"gpu.activity","scope":"visible device",
        "device":0,"gpu_instance":0,"compute_instance":3,"mig_uuid":"m","mig_enabled":true,
        "max_warps_per_sm":32,"nominal_global_bandwidth_kB_per_s":100}));
    assert_eq!(partition["gpu_instance"], 0);
    assert_eq!(partition["compute_instance"], 3);
    assert_eq!(partition["max_warps_per_sm"], 32);
    assert!(partition.get("elapsed_bandwidth").is_none());
    let report = project(
        json!({"kind":"gpu.activity","scope":"configuration","device":0,
        "context":2,"support":{"overall":"supported","wsl":"unknown"}}),
    );
    assert_eq!(report["support"]["overall"], "supported");
    assert!(report.get("range_profiler_enabled").is_none());
    let context = project(json!({"kind":"gpu.activity","scope":"context","device":0,
        "context":7,"green_context":true,"parent_context":2,"assigned_sm_count":10}));
    assert_eq!(context["assigned_sm_count"], 10);
    assert!(context.get("sm_count").is_none());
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

#[test]
fn nsys_host_api_launch_duration_and_queue_gaps_are_distinct() {
    let launches = "API Start (ns),API Dur (ns),Queue Start (ns),Queue Dur (ns),Kernel Start (ns),Kernel Dur (ns),Total Dur (ns),PID,TID,DevId,API Function,Kernel Name\n10,20,30,5,35,9,34,2,3,1,cudaLaunchKernel,work\n100,20,,,110,5,20,2,3,1,cudaLaunchKernel,work\n";
    let decoded = decode("nsys-csv", launches.as_bytes()).unwrap();
    let projected = query(&decoded, &json!({"op":"gpu"})).unwrap();
    let a = &projected["rows"][0]["result"];
    let b = &projected["rows"][1]["result"];
    assert_eq!(a["host_call_ns"], 20);
    assert_eq!(a["vendor_queue_interval_ns"], 5);
    assert_eq!(a["device_execution_ns"], 9);
    assert!(a["wait_cause"].is_null());
    assert!(b["vendor_queue_interval_ns"].is_null());
    assert_eq!(b["elapsed_ns"], 20);
    assert!(decode("nsys-csv", launches.replace("30,5", "30,9").as_bytes()).is_err());
    let api = "Start (ns),Duration (ns),Name,Result,CorrID,Pid,Tid\n22,42,cudaEventSynchronize,0,87,44,88\n";
    let api = decode("nsys-csv", api.as_bytes()).unwrap();
    let host = project(api[0].clone());
    assert_eq!(host["host_call_ns"], 42);
    assert!(host["host_wait_ns"].is_null());
    assert!(host["device_execution_ns"].is_null());
    assert_eq!(host["correlation"], "87");
}

#[test]
fn producer_links_require_unique_scoped_identity_and_honor_pass_boundaries() {
    let start = json!({"kind":"gpu.activity","role":"submission","device":"g","context":"c","target":"t","stream":9,"graph":7,"graph_launch":1,"node":3,"correlation":4,"clock":"trace","time_ns":10,"uncertainty_ns":1,"pass":0});
    let mut end = start.clone();
    end["role"] = json!("execution");
    end["time_ns"] = json!(20);
    let check = |rows: &[Value]| {
        query(rows, &json!({"op":"gpu"})).unwrap()["rows"][0]["submission_to_start"].clone()
    };
    let pair = check(&[start.clone(), end.clone()]);
    assert_eq!(pair["duration_bounds"], json!([8, 12]));
    assert!(pair["duration"].is_null());
    assert!(pair["wait_cause"].is_null());
    assert_eq!(
        check(&[start.clone(), end.clone(), end.clone()])["status"],
        "ambiguous"
    );
    for key in [
        "target",
        "pass",
        "context",
        "stream",
        "queue_id",
        "operation_id",
        "correlation",
        "node",
        "graph_launch",
        "execution",
    ] {
        let mut other = end.clone();
        other[key] = json!("different");
        assert_eq!(
            check(&[start.clone(), other])["status"],
            "incomplete",
            "{key}"
        );
    }
    end["clock"] = json!("device only");
    assert!(check(&[start, end])["duration_bounds"].is_null());
    let rows = [
        json!({"pass":0,"start_ns":0,"end_ns":10}),
        json!({"pass":1,"start_ns":0,"end_ns":10}),
    ];
    assert!(query(&rows, &json!({"op":"occupancy"})).is_err());
    assert_eq!(
        query(&rows, &json!({"op":"occupancy","group_by":"pass"})).unwrap()["total_rows"],
        2
    );
}

#[test]
fn resource_lifetimes_keep_useful_bytes_separate_from_boundary_traffic() {
    let alloc = json!({"kind":"gpu.resource","target":"client","device":"g","context":2,"resource":17,"resource_generation":3,"memory_event":"allocation","allocation_bytes":1000,"time_ns":5,"clock":"gpu"});
    let mut release = alloc.clone();
    release["time_ns"] = json!(100);
    release["memory_event"] = json!("release");
    let answer = query(&[alloc, release], &json!({"op":"gpu"})).unwrap();
    assert_eq!(answer["rows"][0]["resource_lifetime"]["duration"], 95);
    let mut transfer = json!({"kind":"gpu.activity","memory_event":"copy","direction":"device-to-host","duration_ns":20,"active_ns":10,"transfer_bytes":16,"requested_bytes":8,"traffic_bytes":32,"boundary":"L2"});
    let answer = project(transfer.clone());
    assert_eq!(answer["memory"]["requested"]["bytes"], 8);
    assert_eq!(
        answer["memory"]["traffic"]["elapsed_bandwidth"]["bytes_per_second"],
        1.6e9
    );
    assert_eq!(
        answer["memory"]["traffic"]["active_bandwidth"]["bytes_per_second"],
        3.2e9
    );
    transfer["lost"] = json!(true);
    assert!(project(transfer)["memory"]["traffic"]["elapsed_bandwidth"].is_null());
    let shared =
        project(json!({"kind":"gpu.activity","memory_event":"shared_access","requested_bytes":8}));
    assert!(shared["memory"].get("transfer").is_none());
    assert!(shared["memory"].get("traffic").is_none());
}

#[test]
fn metal_clock_endpoints_do_not_become_per_draw_time_or_traffic() {
    let row = json!({"name":"gpu_execution","unit":"s","scope":"command_buffer","operation":"copy",
        "gpu_start_s":3.0,"gpu_end_s":3.5,"submit_s":1.0,"wait_begin_s":1.5,"wait_end_s":4.0,
        "counter_set":"timestamp","counter_scope":"blit_encoder","raw_uint64_samples":[42,63],
        "available_counter_sets":[{"name":"timestamp","counters":["GPUTimestamp"]}],"requested_bytes":8192});
    let answer = project(row);
    assert_eq!(answer["host_commit_s"], 0.5);
    assert_eq!(answer["host_wait_s"], 2.5);
    assert_eq!(answer["commit_entry_to_device_start_s"], 2.);
    assert!(answer["queue_delay"].is_null());
    assert_eq!(answer["counter_pairs"][0]["observed_tick_difference"], 21);
    assert_eq!(
        answer["requested_command_bandwidth"]["bytes_per_second"],
        16384.
    );
    assert!(answer["memory"].get("traffic").is_none());
}

#[test]
fn metal_pairing_preserves_queue_identity_and_rejects_unbracketed_ticks() {
    let mut first = json!({"name":"gpu_execution","unit":"s","scope":"command_buffer","operation":"work",
        "gpu_start_s":3.0,"gpu_end_s":3.5,"submit_s":1.0,"wait_begin_s":1.5,"wait_end_s":4.0,
        "counter_set":"timestamp","counter_scope":"compute_encoder","raw_uint64_samples":[42,63],
        "available_counter_sets":[{"name":"timestamp","counters":["GPUTimestamp"]}],
        "queue":"probe","queue_id":"first","operation_id":"invocation-1","pipeline_id":"pipeline",
        "clock_samples":[{"host_before_ns":990,"host_after_ns":1001,"cpu":1000,"gpu":40},
                         {"host_before_ns":1057,"host_after_ns":1067,"cpu":1060,"gpu":70}]});
    let mut second = first.clone();
    second["queue_id"] = json!("second");
    second["operation_id"] = json!("invocation-2");
    second["clock_samples"][1]["gpu"] = json!(62);
    let output = query(&[first.clone(), second], &json!({"op":"gpu"})).unwrap();
    let rows = &output["rows"];
    assert_ne!(rows[0]["queue_id"], rows[1]["queue_id"]);
    assert_ne!(rows[0]["operation_id"], rows[1]["operation_id"]);
    assert_eq!(rows[0]["pipeline_id"], rows[1]["pipeline_id"]);
    assert_eq!(
        rows[0]["result"]["counter_pairs"][0]["estimated_duration_ns"],
        42.0
    );
    assert!(rows[1]["result"]["counter_pairs"][0]["estimated_duration_ns"].is_null());
    first["clock_samples"][0]["host_before_ns"] = json!(1001);
    assert!(project(first)["counter_pairs"][0]["estimated_duration_ns"].is_null());
}

#[test]
fn metal_command_duration_round_trips_through_json() {
    // Observed M4 Pro clock values. Parsing with a rounded mantissa changes
    // the derived command interval by one floating point step on reopen.
    let result = project(
        json!({"name":"gpu_execution","unit":"s","scope":"command_buffer",
        "gpu_start_s":1217594.933924,"gpu_end_s":1217594.9339331668,
        "wait_begin_s":1217594.932,"wait_end_s":1217594.934}),
    );
    let reopened: Value = serde_json::from_slice(&serde_json::to_vec(&result).unwrap()).unwrap();
    assert_eq!(reopened, result);
}

#[test]
fn instruments_counters_require_unique_run_and_accelerator_dictionary() {
    let info = r#"<row><event-time>0</event-time><uint32 id="1">0</uint32><gpu-counter-name>RT Unit Active</gpu-counter-name><uint64>100</uint64><uint64>4294968795</uint64><string>ray tracing activity</string><uint32>1</uint32><string>Percentage</string><uint32>1</uint32><boolean>0</boolean><uint32>0</uint32></row>"#;
    let value = r#"<row><event-time>102028542</event-time><uint32 ref="1"/><fixed-decimal fmt="0,0000">0.000000000</fixed-decimal><uint64>4294968795</uint64><uint32>0</uint32><uint32>0</uint32></row>"#;
    let input = format!(
        r#"<trace-query-result><node xpath="//trace-toc[1]/run[1]/data[1]/table[46]"><schema name="gpu-counter-info"/>{info}</node><node xpath="//trace-toc[1]/run[1]/data[1]/table[82]">{value}</node></trace-query-result>"#
    );
    let read = |s: &str| decode("metal-xml", s.as_bytes()).unwrap().pop().unwrap();
    let row = read(&input);
    assert_eq!(row["name"], "RT Unit Active");
    assert_eq!(row["raw"], "0.000000000");
    assert_eq!(row["value"], 0.0);
    assert_eq!(row["scope"], "device");
    assert!(row["pid"].is_null());
    assert_eq!(row["unit"], "Percentage");
    for other in [
        input.replace(value, &value.replace("4294968795", "4294968796")),
        input.replacen("run[1]", "run[2]", 1),
        input.replace(info, &format!("{}{}", info, info.replace(" id=\"1\"", ""))),
    ] {
        assert!(read(&other)["definition"].is_null());
    }
    for bad in [
        input.replace("ref=\"1\"", "ref=\"2\""),
        input.replace(value, "<row/>"),
        input.replace("uint32 ref", "uint64 ref"),
    ] {
        assert!(decode("metal-xml", bad.as_bytes()).is_err());
    }
}

#[test]
fn mixed_command_has_one_duration_and_independent_stage_samples() {
    let row = json!({"name":"gpu_execution","unit":"s","scope":"command_buffer","operation":"mixed",
        "gpu_start_s":1.0,"gpu_end_s":1.2,"wait_begin_s":0.5,"wait_end_s":1.25,
        "counter_set":"stageutilization","counter_scope":"render_encoder",
        "available_counter_sets":[{"name":"stageutilization","counters":["TotalCycles"]}],
        "counter_layout":["TotalCycles","TessellationCycles"],
        "raw_uint64_samples":[100,u64::MAX,110,u64::MAX,120,u64::MAX,145,u64::MAX],
        "additional_encoder":{"encoder":"c","counter_scope":"compute_encoder","pipeline":"add",
            "raw_uint64_samples":[130,u64::MAX,200,u64::MAX]}});
    let projected = project(row);
    assert_eq!(projected["counter_pairs"][0]["observed_difference"], 10);
    assert_eq!(projected["counter_pairs"][1]["valid"], false);
    assert_eq!(projected["counter_pairs"][2]["observed_difference"], 25);
    assert_eq!(
        projected["additional_encoder"]["counter_pairs"][0]["observed_difference"],
        70
    );
    assert_eq!(
        projected["additional_encoder"]["counter_pairs"][0]["stage"],
        "compute"
    );
    assert!(projected["additional_encoder"]["device_execution_s"].is_null());
    assert!(projected["draw_attribution"].is_null());
}

#[test]
fn cuda_graph_requires_external_launch_and_node_evidence() {
    let mut rows = vec![];
    for (token, correlation) in [(1, 40), (2, 42)] {
        rows.push(
            json!({"role":"application","scope":"graph","name":"application submission",
            "operation_id":token,"graph_launch":token,"graph":7,"graph_exec":8,"nodes":[10,11],
            "dependencies":[[10,11]],"device":0,"context":1,"grid":[2,1,1],"block":[128,1,1]}),
        );
        rows.push(
            json!({"name":"external correlation","correlation":correlation,"operation_id":token}),
        );
        rows.push(json!({"name":"cudaGraphLaunch","role":"api","scope":"host API","correlation":correlation,
            "api_result":0,"api_domain":"runtime","duration_ns":10,"worker":23}));
        for node in [20, 21] {
            rows.push(
                json!({"name":"add","role":"kernel","scope":"kernel","correlation":correlation,
                "graph":8,"node":node,"device":0,"context":1,"grid":[2,1,1],"block":[128,1,1],
                "queued_ns":6,"submitted_ns":10,"start_ns":17,"duration_ns":25}),
            );
        }
    }
    for node in [20, 21] {
        rows.push(json!({"name":"node cloned","node":node,"original_node":node-10}));
    }
    rows.push(
        json!({"role":"application","scope":"kernel","name":"application submission",
        "operation_id":3,"device":0,"context":1,"stream":9,"grid":[2,1,1],"block":[128,1,1]}),
    );
    rows.push(json!({"name":"external correlation","operation_id":3,"correlation":43}));
    rows.push(
        json!({"name":"add","role":"kernel","scope":"kernel","correlation":43,
        "device":0,"context":1,"stream":9,"grid":[2,1,1],"block":[128,1,1]}),
    );
    for (id, row) in rows.iter_mut().enumerate() {
        row.as_object_mut().unwrap().extend(
            json!({"kind":"gpu.activity","decoder":"cupti-12.9-v1",
            "target":"a","pid":33,"pass":0,"execution":1,"replay":false,"event_id":id})
            .as_object()
            .unwrap()
            .clone(),
        );
    }
    let read = |r: &[Value]| query(r, &json!({"op":"gpu"})).unwrap()["rows"].clone();
    let result = read(&rows);
    assert_eq!(result[3]["submission"]["graph_launch"], 1);
    assert_eq!(result[8]["submission"]["graph_launch"], 2);
    assert_eq!(result[8]["submission"]["node"], 10);
    assert_eq!(result[9]["submission"]["node"], 11);
    assert_eq!(result[8]["submission"]["host_call_ns"], 10);
    assert_eq!(result[8]["result"]["device_execution_ns"], 25);
    assert_eq!(result[8]["result"]["submission_gap_ns"], 7);
    assert!(result[8]["result"]["wait_cause"].is_null());
    assert_eq!(result[14]["submission"]["status"], "direct dispatch");
    rows[3]["node"] = Value::Null;
    assert_eq!(read(&rows)[3]["submission"]["status"], "graph only");
    for field in [
        "pass",
        "execution",
        "target",
        "pid",
        "correlation",
        "_generation",
    ] {
        let mut missing = rows.clone();
        missing[1][field] = json!(99);
        assert_eq!(read(&missing)[3]["submission"]["status"], "vendor API only");
    }
}

#[test]
fn replay_membership_needs_build_inputs_shape_execution_and_checks() {
    let mut rows = vec![];
    for pass in 0..2 {
        let mut row = json!({"kind":"gpu.metric","name":"sm__warps_active.avg.pct_of_peak_sustained_active",
            "target":"prepared","pid":1,"device":0,"context":7,"range":"r","decoder":"cupti-12.9-v1",
            "unit":"percent","value":50.0,"replay_key":"scope-1","workload_state":{"input":11,"state":"reset"},
            "pass_count":2,"program_sha256":"one","pass":pass,"pass_order":pass,"execution":pass+10,
            "replay":pass==1,"grid":[4,1,1],"block":[32,1,1],"checks":{"all_elements":true,"first":1777}});
        if pass == 1 {
            row["name"] = json!("dram__bytes.sum");
            row["unit"] = json!("byte");
            row["value"] = json!(256);
        }
        rows.push(row.clone());
        row["kind"] = json!("event");
        row["name"] = json!("gpu_pass_end");
        row["complete"] = json!(true);
        row.as_object_mut().unwrap().remove("replay_key");
        rows.push(row);
    }
    let read = |r: &[Value]| query(r, &json!({"op":"gpu"})).unwrap();
    let result = read(&rows);
    assert_eq!(result["pass_membership"][0]["execution_count"], 2);
    assert_eq!(result["pass_membership"][0]["independent_trials_added"], 0);
    assert_eq!(
        result["rows"][0]["result"]["achieved_occupancy_percent"],
        50.
    );
    assert_eq!(result["rows"][2]["result"]["traffic_bytes"], 256);
    assert_eq!(read(&rows[..3])["pass_membership"][0]["status"], "withheld");
    for (index, key, value) in [
        (2, "workload_state", json!({"input":12,"state":"reset"})),
        (2, "grid", json!([3, 1, 1])),
        (2, "program_sha256", json!("alt")),
        (2, "execution", json!(10)),
        (3, "checks", json!({"all_elements":true,"first":10})),
        (3, "dropped", json!(2)),
    ] {
        let mut divergent = rows.clone();
        divergent[index][key] = value;
        let result = read(&divergent);
        assert_eq!(result["pass_membership"][0]["status"], "withheld", "{key}");
        assert_eq!(result["rows"].as_array().unwrap().len(), 4);
    }
}

#[test]
fn cupti_memory_pairs_only_verified_counters_in_the_same_range_execution() {
    let base = json!({"kind":"gpu.metric","scope":"range","target":"p","pid":42,"device":0,
        "context":7,"range":"r","decoder":"cupti-12.9-v1","replay_key":"a",
        "workload_state":{"input":"u32","state":"reset"},"requested_bytes":512,
        "pass_count":1,"program_sha256":"one","pass":0,"pass_order":0,"execution":3,
        "replay":false,"grid":[4,1,1],"block":[32,1,1],"checks":{"all_elements":true}});
    let mut rows = Vec::new();
    for (name, unit, value) in [
        ("dram__bytes.sum", "byte", 256),
        ("gpu__time_duration.sum", "nanosecond", 64),
        ("dram__bytes.sum.per_cycle_active", "byte/dram_cycle", 8),
    ] {
        let mut metric = base.clone();
        metric["name"] = json!(name);
        metric["unit"] = json!(unit);
        metric["value"] = json!(value);
        rows.push(metric);
    }
    let mut end = base;
    end["name"] = json!("gpu_pass_end");
    end["kind"] = json!("event");
    end["complete"] = json!(true);
    rows.push(end);
    let read = |rows: &[Value]| query(rows, &json!({"op":"gpu"})).unwrap();
    let answer = read(&rows);
    let range = &answer["pass_membership"][0]["passes"][0]["range_memory"];
    assert_eq!(range["requested_per_dram_byte"], 2.);
    assert_eq!(range["elapsed_bandwidth"]["bytes_per_second"], 4e9);
    assert_eq!(
        answer["rows"][2]["result"]["reported_bandwidth"]["denominator"],
        "active DRAM cycles"
    );
    for (index, key, value) in [
        (1, "unit", json!("second")),
        (1, "range", json!("other")),
        (0, "lost", json!(true)),
        (0, "coverage", json!("partial")),
        (1, "pass", json!(1)),
        (1, "value", json!(0)),
        (0, "value", json!(9_007_199_254_740_993_u64)),
        (3, "dropped", json!(1)),
    ] {
        let mut bad = rows.clone();
        bad[index][key] = value;
        let result = read(&bad);
        assert!(
            result["pass_membership"][0]["passes"][0]["range_memory"]["elapsed_bandwidth"]
                .is_null(),
            "{key}"
        );
        assert_eq!(result["rows"].as_array().unwrap().len(), 4);
    }
    rows[0]["value"] = json!(-1);
    assert!(read(&rows)["rows"][0]["result"]["traffic_bytes"].is_null());
}
