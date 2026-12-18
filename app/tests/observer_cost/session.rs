use super::{Client, Report};
use hunin_platforms::{native::coverage::sha256, tools};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    env, fs,
    path::Path,
    process::Command,
    sync::Barrier,
    thread,
    time::{Duration, Instant},
};

fn rust_probe(root: &Path, report: &mut Report) -> Value {
    let dir = root.join("probe");
    hunin_runtimes::sdk::scaffold("rust", &dir).unwrap();
    let exe = dir.join(format!("probe{}", env::consts::EXE_SUFFIX));
    let rustc = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let build = tools::run(
        Command::new(rustc)
            .args(["--edition=2024", "-O"])
            .arg(dir.join("probe.rs"))
            .arg("-o")
            .arg(&exe),
        root,
        Duration::from_secs(60),
        65536,
    )
    .unwrap();
    tools::require_success(build).unwrap();
    report.write(json!({"probe_sha256":sha256(&exe).unwrap(),"fixture":"rust sdk scaffold"}));
    json!({"runtime":"executable","executable":exe,"workload":exe})
}

fn check(reply: &Value) {
    assert_eq!(reply["report"]["output"], true);
    assert_eq!(reply["report"]["events"], 1);
    let measurement = &reply["events"][0]["measurement"];
    assert_eq!(measurement["name"], "image.bytes");
    assert_eq!(measurement["unit"], "bytes");
    assert_eq!(measurement["value"].as_f64(), Some(4096.0));
}

// logical file lengths include the live wal and shared memory, which can be reused.
fn store_bytes(root: &Path, project: &str) -> u64 {
    fs::read_dir(root.join("projects").join(project))
        .unwrap()
        .map(|entry| entry.unwrap().metadata().unwrap())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

#[test]
#[ignore = "repeat captures and recover the first result after restart"]
fn repeated_captures() {
    let mut report = Report::new("repeated_captures");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let probe = rust_probe(root, &mut report);
    let mut client = Client::open(root, "session", "project", probe.clone());
    let mut seen = HashSet::new();
    let mut first = None;
    report.write(json!({"initial":client.snapshot(),"store_bytes":store_bytes(root,"project")}));
    let iterations = match env::var("HUNIN_BENCH_ITERATIONS") {
        Ok(value) => value.parse::<u32>().unwrap(),
        Err(env::VarError::NotPresent) => 32,
        Err(err) => panic!("{err}"),
    };
    assert!(iterations > 0);
    report.write(json!({"measured_iterations": iterations}));
    for i in 0..=iterations {
        let (mut metrics, key, reply) = client.capture();
        check(&reply);
        assert!(seen.insert(reply["run"].as_str().unwrap().to_owned()));
        let (key, expected) = first.get_or_insert((key, reply));
        let start = Instant::now();
        let recovered = client.tool("request", key.clone());
        metrics["lookup_ns"] = json!(start.elapsed().as_nanos());
        assert_eq!(&recovered, expected);
        metrics["iteration"] = json!(i);
        metrics["warmup"] = json!(i == 0);
        metrics["store_bytes"] = json!(store_bytes(root, "project"));
        report.write(metrics);
    }
    client.close();
    let (key, expected) = first.unwrap();
    let mut reopened = Client::open(root, "session", "project", probe);
    assert_eq!(reopened.tool("request", key), expected);
    report.write(json!({"reopened":reopened.snapshot(),"verified_runs":seen.len(),"store_bytes":store_bytes(root,"project")}));
    reopened.close();
    report.complete();
}

#[test]
#[ignore = "compare simultaneous measurements with shared and independent stores"]
fn concurrent_captures() {
    let mut report = Report::new("concurrent_captures");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let probe = rust_probe(root, &mut report);
    let mut shared = [
        Client::open(root, "one", "shared", probe.clone()),
        Client::open(root, "two", "shared", probe.clone()),
    ];
    let mut separate = [
        Client::open(root, "three", "left", probe.clone()),
        Client::open(root, "four", "right", probe),
    ];
    for i in 0..=8 {
        for same_store in [i % 2 == 0, i % 2 != 0] {
            let [a, b] = if same_store {
                &mut shared
            } else {
                &mut separate
            };
            let gate = Barrier::new(2);
            let ((left, key1, r1), (right, key2, r2)) = thread::scope(|scope| {
                let other = scope.spawn(|| {
                    gate.wait();
                    a.capture()
                });
                gate.wait();
                let second = b.capture();
                (other.join().unwrap(), second)
            });
            check(&r1);
            check(&r2);
            assert_eq!(key1["project"] == key2["project"], same_store);
            if same_store {
                assert_ne!(r1["run"], r2["run"]);
                assert_eq!(a.tool("request", key2), r2);
                assert_eq!(b.tool("request", key1), r1);
            } else {
                assert_eq!(a.tool("request", key1), r1);
                assert_eq!(b.tool("request", key2), r2);
            }
            report.write(
                json!({"iteration":i,"warmup":i==0,"shared":same_store,"clients":[left,right]}),
            );
        }
    }
    for client in shared.into_iter().chain(separate) {
        client.close();
    }
    report.complete();
}
