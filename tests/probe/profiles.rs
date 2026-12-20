use super::*;

#[test]
#[ignore = "requires HUNIN_NODE with TypeScript type stripping"]
fn node_profile_and_project_measurements_share_one_capture() {
    profile_with_measurement("node", "HUNIN_NODE", "typescript", "probe.mts", "v8.sample");
}

#[test]
#[ignore = "requires HUNIN_PYTHON"]
fn python_profile_and_project_measurements_share_one_capture() {
    profile_with_measurement(
        "python",
        "HUNIN_PYTHON",
        "python",
        "probe.py",
        "python.cprofile-function",
    );
}

fn profile_with_measurement(runtime: &str, env: &str, language: &str, file: &str, schema: &str) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let probe = dir.path().join(runtime);
    hunin_runtimes::sdk::scaffold(language, &probe).unwrap();
    producer::fixture(
        &path,
        dir.path(),
        "test",
        json!({
                "runtime": runtime,
                "profile": true,
                "executable": std::env::var(env).unwrap(),
                "workload": probe.join(file)
        }),
    );
    let key = discover(&path);
    let result = measure(
        &path,
        json!({"project":key["project"],"request_id":key["request_id"],"input":"image","function":"never_called_by_probe"}),
    );
    assert_eq!(result["status"], "complete", "{result}");
    let data = &result["data"];
    assert_eq!(data["events"][0]["measurement"]["value"], 4096);
    assert_eq!(data["collection_complete"], true);
    let quality = &data["evidence_quality"];
    assert_eq!(quality["schema"], schema);
    assert_eq!(quality["status"], "target_not_observed", "{data}");
    assert_eq!(quality["matches"], 0);
    let sources = open(&path, "sources", json!({"run":data["run"]}));
    assert!(sources["data"]["sources"].as_array().unwrap().len() >= 2);
    let reports = open(
        &path,
        "records",
        json!({"run":data["run"],"source":data["source"],"schema":"prepared.report"}),
    );
    let report = &reports["data"]["records"][0]["payload"];
    let elapsed = if runtime == "node" {
        let nanos = |key: &str| report[key].as_str().unwrap().parse::<u64>().unwrap();
        nanos("workEndNs") - nanos("workStartNs")
    } else {
        report["work_end_ns"].as_u64().unwrap() - report["work_start_ns"].as_u64().unwrap()
    };
    assert_eq!(data["capture_elapsed_ns"], elapsed.to_string(), "{data}");
    let records = open(
        &path,
        "records",
        json!({"run":data["run"],"source":data["source"],"schema":schema}),
    );
    assert_eq!(records["status"], "complete", "{records}");
    assert!(!records["data"]["records"].as_array().unwrap().is_empty());
}

#[cfg(target_os = "macos")]
#[test]
fn native_launch_persists_hot_frames_and_never_replays_after_exit() {
    let area = tempfile::tempdir().unwrap();
    let source = area.path().join("work.c");
    let exe = area.path().join("existing binary");
    let config = area.path().join("native.json");
    fs::write(
        &source,
        r#"
        #include <stdio.h>
        #include <string.h>
        __attribute__((noinline)) unsigned long calculate(unsigned long x) {
          for (unsigned i=0;i<150000000;i++){
            x=x*1664525+1013904223;
            __asm__ volatile("" : "+r"(x));
          }
          return x;
        }
        int main(int argc,char** argv){
          if(argc!=2 || strcmp(argv[1],"host argument"))return 3;
          FILE *f=fopen("calls","a");
          fprintf(f,"once\n");
          fclose(f);
          puts("not a protocol message");
          return calculate(2)==0?2:17;
        }
    "#,
    )
    .unwrap();
    assert!(
        Command::new("cc")
            .args(["-g", "-O2"])
            .arg(&source)
            .arg("-o")
            .arg(&exe)
            .status()
            .unwrap()
            .success()
    );
    producer::fixture(
        &config,
        area.path(),
        "real",
        json!({
            "language":"c","executable":exe,"directory":area.path(),"arguments":["host argument"]
        }),
    );
    let prepared = discover(&config);
    assert!(prepared["probe"].get("arguments").is_none());
    let request = json!({"project":prepared["project"],"request_id":prepared["request_id"]});
    let mut args = request.clone();
    args["digest"] = prepared["digest"].clone();
    args["input"] = json!("label");
    args["arguments"] = json!(["ignored"]);
    assert_eq!(measure(&config, args.clone())["status"], "error");
    args.as_object_mut().unwrap().remove("arguments");
    let measured = measure(&config, args.clone());
    let result = &measured["data"];
    assert_eq!(result["exit_code"], 17, "{result}");
    assert_eq!(result["application_success"], false);
    // the last scan may race process exit. check the report against the
    // stored scan count instead of requiring a particular exit schedule.
    assert!(
        result["source"].is_string(),
        "missing native source: {measured}"
    );
    let capture = open(
        &config,
        "records",
        json!({"run":result["run"],"source":result["source"],"schema":"native.capture"}),
    );
    let metadata = &capture["data"]["records"][0]["payload"]["metadata"];
    assert_eq!(
        capture["status"], "complete",
        "{capture}, measurement: {measured}"
    );
    let launch = &metadata["direct_launch"];
    assert_eq!(
        launch["startup_boundary"], "macos_helper_hello",
        "{capture}, measurement: {measured}"
    );
    let ns = |key: &str| launch[key].as_str().unwrap().parse::<u128>().unwrap();
    assert!(
        ns("startup_ns") + ns("handshake_ns") + ns("collector_arm_ns")
            <= ns("spawn_through_arm_ns"),
        "{launch}"
    );
    let missed = metadata["incomplete_scans"].as_u64().unwrap();
    assert!(missed < metadata["scans"].as_u64().unwrap());
    assert_eq!(result["collection_complete"], missed == 0, "{result}");
    assert_eq!(
        result["warnings"].as_array().unwrap().len(),
        usize::from(missed != 0),
        "{result}"
    );
    assert_eq!(measured["status"], "complete");
    fs::remove_file(exe).unwrap();
    assert_eq!(measure(&config, args), measured);
    assert_eq!(recover(&config, request), measured);
    assert_eq!(
        fs::read_to_string(area.path().join("calls")).unwrap(),
        "once\n"
    );
    let frames = open(
        &config,
        "records",
        json!({"run":result["run"],"source":result["source"],"schema":"native.frame"}),
    );
    assert!(
        frames.to_string().contains("calculate"),
        "{}",
        frames.to_string().chars().take(400).collect::<String>()
    );
}
