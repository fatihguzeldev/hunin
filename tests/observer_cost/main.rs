//! external measurements of the release stdio server. run with --ignored.
mod client;
mod session;
mod workload;

use client::{BINARY, Client};
use hunin_platforms::native::coverage::sha256;
use serde_json::{Value, json};
use std::{
    env,
    fs::File,
    io::Write,
    path::Path,
    thread,
    time::{Duration, Instant},
};

struct Report(File);

impl Report {
    fn new(case: &str) -> Self {
        if cfg!(debug_assertions) {
            panic!("run benchmarks with --release");
        }
        let path = env::var_os("HUNIN_BENCH_OUTPUT")
            .expect("set HUNIN_BENCH_OUTPUT to an output directory or a new file");
        let mut path = std::path::PathBuf::from(path);
        if path.is_dir() {
            path.push(format!("{case}.jsonl"));
        }
        let mut report = Self(File::create_new(path).unwrap());
        report.write(json!({
            "case":case,"os":env::consts::OS,"arch":env::consts::ARCH,
            "server_sha256":sha256(Path::new(BINARY)).unwrap(),
            "benchmark_sha256":sha256(&env::current_exe().unwrap()).unwrap(),
        }));
        report
    }

    fn write(&mut self, row: Value) {
        writeln!(self.0, "{row}").unwrap();
    }

    fn complete(mut self) {
        self.write(json!({"complete":true}));
    }
}

fn idle_probe(root: &Path) -> Value {
    let missing = root.join("never-launched");
    json!({"runtime":"node","executable":missing,"workload":missing})
}

#[test]
fn persistent_connection_does_not_create_runs_on_lookup() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut client = Client::open(root, "idle", "project", idle_probe(root));
    let first = client.tool("prepare", json!({}));
    let second = client.tool("prepare", json!({}));
    assert_eq!(first["project"], second["project"]);
    assert_ne!(first["request_id"], second["request_id"]);
    assert_eq!(client.tool("runs", json!({}))["items"], json!([]));
    client.close();
}

#[test]
#[ignore = "measure an idle release server from a second process"]
fn idle() {
    let mut report = Report::new("idle");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let start = Instant::now();
    let mut client = Client::open(root, "idle", "project", idle_probe(root));
    report.write(json!({"startup_ns":start.elapsed().as_nanos()}));
    assert_eq!(client.tool("runs", json!({}))["items"], json!([]));
    for window in 0..5 {
        let before = client.snapshot();
        let start = Instant::now();
        thread::sleep(Duration::from_secs(1));
        let elapsed = start.elapsed();
        let after = client.snapshot();
        report.write(json!({"window":window,"elapsed_ns":elapsed.as_nanos(),
            "server_cpu_ns":after.cpu_ns.checked_sub(before.cpu_ns).unwrap(),
            "before":before,"after":after}));
    }
    assert_eq!(client.tool("runs", json!({}))["items"], json!([]));
    client.close();
    report.complete();
}
