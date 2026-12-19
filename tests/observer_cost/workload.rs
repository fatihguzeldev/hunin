use super::{Client, Report, sha256};
use hunin_platforms::tools;
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

fn execute(command: &mut Command, root: &Path) -> String {
    let result = tools::run(
        command.current_dir(root),
        root,
        Duration::from_secs(60),
        65536,
    )
    .unwrap();
    tools::require_success(result).unwrap().stdout
}

struct Trial {
    mode: &'static str,
    path: PathBuf,
    client: Option<Client>,
}

impl Trial {
    fn direct(&self, exe: &Path, runtime: &str, root: &Path, steps: u32) -> Value {
        let mut command = Command::new(exe);
        match runtime {
            "python" => {
                command.arg("-B");
            }
            "deno" => {
                command.args(["run", "--no-prompt", "--no-config"]);
            }
            _ => {}
        }
        let mut result: Value =
            serde_json::from_str(&execute(command.arg(&self.path), root)).unwrap();
        if self.mode.starts_with("sdk") {
            assert_eq!(result["dropped"], 0);
            assert_eq!(
                result["events"],
                json!([["counter", "steps", steps, "count"]])
            );
            result["output"].take()
        } else {
            result
        }
    }

    fn capture(&mut self, schema: Option<&str>, steps: u32) -> (Value, Value) {
        let client = self.client.as_mut().unwrap();
        let (metrics, _, mut reply) = client.capture();
        let events = reply["events"].as_array().unwrap();
        if self.mode == "empty" {
            assert!(events.is_empty());
        } else {
            assert_eq!(events.len(), 1);
            assert_eq!(
                events[0]["measurement"],
                json!({"kind":"counter","name":"steps","value":steps,"unit":"count"})
            );
        }
        assert_eq!(reply["report"]["events"], events.len());
        if self.mode == "profile" {
            let page = client.tool(
                "hunin_open",
                json!({"action":"records","lookup":{"run":reply["run"]},"details":{"source":reply["source"],"schema":schema.unwrap()}}),
            );
            assert!(!page["data"]["records"].as_array().unwrap().is_empty());
        }
        (metrics, reply["report"]["output"].take())
    }
}

#[test]
#[ignore = "compare the same work directly, with the local recorder and through MCP"]
fn observer_effect() {
    let mut report = Report::new("observer_effect");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let runtime = env::var("HUNIN_BENCH_RUNTIME").unwrap();
    let exe = PathBuf::from(env::var_os("HUNIN_BENCH_EXECUTABLE").unwrap());
    assert!(exe.is_absolute());
    let (language, ext, template, comment, steps) = match runtime.as_str() {
        "node" | "deno" | "bun" => (
            "javascript",
            "mjs",
            include_str!("fixtures/work.mjs"),
            "//",
            2_000_000_u32,
        ),
        "python" => (
            "python",
            "py",
            include_str!("fixtures/work.py"),
            "#",
            200_000,
        ),
        "php" => (
            "php",
            "php",
            include_str!("fixtures/work.php"),
            "//",
            200_000,
        ),
        "ruby" => ("ruby", "rb", include_str!("fixtures/work.rb"), "#", 200_000),
        _ => panic!("unsupported benchmark runtime"),
    };
    let version = execute(Command::new(&exe).arg("--version"), root);
    let schema = match runtime.as_str() {
        "node" => Some("v8.sample"),
        "python" if !version.contains("PyPy") => Some("python.cprofile-function"),
        _ => None,
    };
    let checksum = (0..steps).fold(11_u32, |v, _| (33 * v + 17) & 65535);
    report.write(json!({"runtime":runtime,"version":version.trim(),"executable_sha256":sha256(&exe).unwrap(),"steps":steps,"checksum":checksum}));
    let probes = root.join("probes");
    hunin_runtimes::sdk::scaffold(language, &probes).unwrap();
    // remove comment prefixes before launch so plain work pays no per-step branch.
    let mut trials = Vec::new();
    for (mode, driver, counter) in [
        ("plain", "plain", ""),
        ("repeat", "plain", ""),
        ("sdk", "local", "once"),
        ("sdk_dense", "local", "dense"),
        ("empty", "", ""),
        ("capture", "", "once"),
        ("capture_dense", "", "dense"),
        ("profile", "", "once"),
    ] {
        if mode == "profile" && schema.is_none() {
            continue;
        }
        let path = probes.join(format!("{mode}.{ext}"));
        let mut code = template.replace("STEPS", &steps.to_string());
        for tag in [driver, counter] {
            if !tag.is_empty() {
                code = code.replace(&format!("{comment} {tag}: "), "");
            }
        }
        fs::write(&path, code).unwrap();
        let client = driver.is_empty().then(|| {
            Client::open(
                root,
                mode,
                mode,
                json!({
                    "runtime":runtime,"executable":exe,"workload":path,"profile":mode=="profile"
                }),
            )
        });
        trials.push(Trial { mode, path, client });
    }
    // one warmup block, then every mode gets each position once.
    for i in 0..=trials.len() {
        for trial in &mut trials {
            eprintln!("block {i} {}", trial.mode);
            let (mut row, output) = if trial.client.is_some() {
                trial.capture(schema, steps)
            } else {
                (json!({}), trial.direct(&exe, &runtime, root, steps))
            };
            assert_eq!(output["checksum"], checksum);
            let ns = output["work_ns"].as_u64().unwrap();
            assert!(ns > 0);
            row["work_ns"] = json!(ns);
            row["mode"] = json!(trial.mode);
            row["iteration"] = json!(i);
            row["warmup"] = json!(i == 0);
            report.write(row);
        }
        trials.rotate_left(1);
    }
    for trial in trials {
        if let Some(client) = trial.client {
            client.close();
        }
    }
    report.complete();
}
