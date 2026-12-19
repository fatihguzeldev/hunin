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
    let config = json!({
        "data_root": dir.path(),
        "project": "test",
        "probe": {
            "runtime": runtime,
            "profile": true,
            "executable": std::env::var(env).unwrap(),
            "workload": probe.join(file)
        }
    });
    fs::write(&path, config.to_string()).unwrap();
    let key = call(&path, "prepare", json!({}))["structuredContent"].clone();
    let result = call(
        &path,
        "measure",
        json!({"project":key["project"],"request_id":key["request_id"],"input":"image","function":"never_called_by_probe"}),
    );
    assert_eq!(result["isError"], false, "{result}");
    let data = &result["structuredContent"];
    assert_eq!(data["events"][0]["measurement"]["value"], 4096);
    assert_eq!(data["collection_complete"], true);
    let quality = &data["evidence_quality"];
    assert_eq!(quality["schema"], schema);
    assert_eq!(quality["status"], "target_not_observed", "{data}");
    assert_eq!(quality["matches"], 0);
    let sources = call(&path, "sources", json!({"run":data["run"]}));
    assert!(
        sources["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len()
            >= 2
    );
    let records = call(
        &path,
        "records",
        json!({"run":data["run"],"source":data["source"],"schema":schema}),
    );
    assert_eq!(records["isError"], false, "{records}");
    assert!(
        !records["structuredContent"]["records"]
            .as_array()
            .unwrap()
            .is_empty()
    );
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
    fs::write(
        &config,
        json!({"data_root":area.path(),"project":"real","probe":{
            "language":"c","executable":exe,"directory":area.path(),"arguments":["host argument"]
        }})
        .to_string(),
    )
    .unwrap();
    let prepared = call(&config, "prepare", json!({}))["structuredContent"].clone();
    assert!(prepared["probe"].get("arguments").is_none());
    let request = json!({"project":prepared["project"],"request_id":prepared["request_id"]});
    let mut args = request.clone();
    args["input"] = json!("label");
    args["arguments"] = json!(["ignored"]);
    assert_eq!(call(&config, "measure", args.clone())["isError"], true);
    args.as_object_mut().unwrap().remove("arguments");
    let measured = call(&config, "measure", args.clone());
    let result = &measured["structuredContent"];
    assert_eq!(result["exit_code"], 17, "{result}");
    assert_eq!(result["application_success"], false);
    // the last scan may race process exit. check the report against the
    // stored scan count instead of requiring a particular exit schedule.
    let capture = call(
        &config,
        "records",
        json!({"run":result["run"],"source":result["source"],"schema":"native.capture"}),
    );
    let metadata = &capture["structuredContent"]["records"][0]["record"]["payload"]["metadata"];
    let missed = metadata["incomplete_scans"].as_u64().unwrap();
    assert!(missed < metadata["scans"].as_u64().unwrap());
    assert_eq!(result["collection_complete"], missed == 0, "{result}");
    assert_eq!(
        result["warnings"].as_array().unwrap().len(),
        usize::from(missed != 0),
        "{result}"
    );
    assert_eq!(measured["isError"], true);
    fs::remove_file(exe).unwrap();
    assert_eq!(call(&config, "measure", args), measured);
    assert_eq!(call(&config, "request", request), measured);
    assert_eq!(
        fs::read_to_string(area.path().join("calls")).unwrap(),
        "once\n"
    );
    let frames = call(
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
