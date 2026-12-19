use super::*;

fn sampled_capture(runtime: &str, env: &str, file: &str, source: &str) {
    let dir = tempfile::tempdir().unwrap();
    let workload = dir.path().join(file);
    std::fs::write(&workload, source).unwrap();
    let call = |name: &str, args: Value| {
        let path = settings(
            &dir,
            runtime,
            Path::new(&std::env::var_os(env).unwrap()),
            file,
        );
        let reply = query(&path, name, args);
        assert_eq!(reply["status"], "complete", "{reply}");
        reply["data"].clone()
    };
    let capture = call(
        "capture",
        json!({"input":"cpu","expected":true,"function":"absent_from_workload"}),
    );
    let preparation = &capture["preparation"];
    assert_eq!(preparation["cache"], "miss", "{capture}");
    for stage in [
        "preparation_ms",
        "startup_ms",
        "collector_setup_ms",
        "registration_ms",
    ] {
        assert!(preparation[stage].is_u64(), "{capture}");
    }
    let quality = &capture["evidence_quality"];
    assert_eq!(quality["status"], "target_not_observed", "{capture}");
    assert_eq!(quality["matches"], 0);
    assert!(quality["observed"].as_u64().unwrap() > 0);
    assert_eq!(capture["output_check"], "passed");
    let run = &capture["run"];
    let project = hunin_core::project::Project::open(dir.path(), "example").unwrap();
    let cache = project.build_cache_directory();
    if runtime == "go" {
        assert!(cache.join("go").is_dir());
    }
    std::fs::write(&workload, source.replace("return true", "return false")).unwrap();
    let next = call("capture", json!({"input":"edited","expected":false}));
    assert_eq!(next["output_check"], "passed", "{next}");
    assert_ne!(&next["run"], run);
    assert_eq!(next["preparation"]["cache"], "miss", "{next}");
    assert_ne!(
        next["preparation"]["compiled_source_sha256"],
        preparation["compiled_source_sha256"]
    );
    std::fs::write(&workload, source).unwrap();
    let restored = call("capture", json!({"input":"original","expected":true}));
    assert_eq!(restored["preparation"]["cache"], "hit", "{restored}");
    assert_eq!(
        restored["preparation"]["compiled_source_sha256"],
        preparation["compiled_source_sha256"]
    );
    let artifacts = &preparation["compiled_artifacts_sha256"];
    assert_eq!(artifacts.as_object().unwrap().len(), 1);
    assert_eq!(
        restored["preparation"]["compiled_artifacts_sha256"],
        *artifacts
    );
    assert_ne!(next["preparation"]["compiled_artifacts_sha256"], *artifacts);
    assert_eq!(restored["output_check"], "passed");
    assert_ne!(restored["run"], *run);
    drop(project);
    std::fs::write(&workload, "not a valid program").unwrap();
    let result = call("functions", json!({"run":run,"limit":30}));
    let rows = result["functions"].as_array().unwrap();
    assert_eq!(
        result["unit"],
        if runtime == "java" {
            "events"
        } else {
            "samples"
        }
    );
    let page = call("functions", json!({"run":run,"limit":1}));
    assert_eq!(page["functions"][0], rows[0]);
    if rows.len() > 1 {
        assert_eq!(page["next_offset"], 1);
        assert_eq!(
            call("functions", json!({"run":run,"offset":1,"limit":1}))["functions"][0],
            rows[1]
        );
    }
    assert!(result["total_samples"].as_u64().unwrap() > 0, "{result}");
    assert!(
        rows.windows(2)
            .all(|pair| pair[0]["self_samples"].as_u64() >= pair[1]["self_samples"].as_u64())
    );
    let method = rows
        .iter()
        .find(|r| {
            r["function"]
                == if runtime == "java" {
                    "Workload.run"
                } else {
                    "main.run"
                }
        })
        .unwrap();
    assert!(method["inclusive_samples"].as_u64().unwrap() > 0);
    assert!(method["self_samples"].as_u64() <= method["inclusive_samples"].as_u64());
    if runtime == "java" {
        assert_eq!(method["descriptor"], "()Ljava/lang/Object;");
    }
}

#[test]
#[ignore = "requires HUNIN_GO"]
fn go_sample_weights_survive_reopening() {
    sampled_capture(
        "go",
        "HUNIN_GO",
        "workload.go",
        r#"package main
import "time"
var sink uint64
func run() any {
    end:=time.Now().Add(500*time.Millisecond)
    for time.Now().Before(end) { for i:=0;i<100000;i++ { sink=sink*7+1 } }
    return true
}"#,
    );
}

#[test]
#[ignore = "requires HUNIN_JAVA from a full jdk"]
fn java_sample_weights_survive_reopening() {
    sampled_capture(
        "java",
        "HUNIN_JAVA",
        "Workload.java",
        r#"public class Workload {
    static volatile long sink;
    public static Object run(){
        long end=System.nanoTime()+500000000L;
        while(System.nanoTime()<end) for(int i=0;i<100000;i++) sink=sink*7+1;
        return true;
    }
}"#,
    );
}

#[test]
#[ignore = "requires selected HUNIN_DOTNET SDK 10.0.404 and runtime 10.0.15"]
fn clr_reuses_the_collector_with_fresh_workload_symbols_across_workers() {
    let dir = if cfg!(unix) {
        tempfile::Builder::new()
            .prefix("h")
            .rand_bytes(3)
            .tempdir_in("/tmp")
            .unwrap()
    } else {
        tempfile::tempdir().unwrap()
    };
    let exe = std::env::var_os("HUNIN_DOTNET").unwrap();
    let path = settings(&dir, "csharp", Path::new(&exe), "Work.cs");
    let cache = hunin_core::project::Project::open(dir.path(), "example")
        .unwrap()
        .build_cache_directory()
        .join("clr");
    let stamp = cache.join("stamp");
    let capture = |value, cache| {
        std::fs::write(
            dir.path().join("Work.cs"),
            format!("public class Sample {{ public static int Run() => {value}; }}"),
        )
        .unwrap();
        let reply = query(&path, "capture", json!({"input":"edit","expected":value}));
        assert_eq!(reply["data"]["output_check"], "passed", "{reply}");
        assert_eq!(reply["data"]["preparation"]["cache"], cache, "{reply}");
        let pair = &reply["data"]["preparation"]["compiled_artifacts_sha256"];
        assert!(pair["assembly"].is_string() && pair["symbols"].is_string());
        reply["data"]["run"].clone()
    };
    let first = capture(1, "miss");
    // a cold rebuild replaces this file. the second worker must use the same entry.
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    std::fs::File::options()
        .write(true)
        .open(&stamp)
        .unwrap()
        .set_modified(time)
        .unwrap();
    assert_ne!(first, capture(2, "miss"));
    assert_ne!(first, capture(1, "hit"));
    assert_eq!(std::fs::metadata(stamp).unwrap().modified().unwrap(), time);
}
