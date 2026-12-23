use hunin_capture::{preview, record, sdk};
use serde_json::{Value, json};
use std::{fs, process::Command, time::Duration};

fn run(plan: &Value) -> (Value, Vec<(String, Value)>) {
    let mut events = vec![];
    let review = preview(plan).unwrap();
    assert_eq!(review["admissible"], true, "{review}");
    let result = record(
        plan,
        &review,
        &mut |id, row| {
            events.push((id.to_string(), row));
            Ok(())
        },
        &mut || Ok(None),
    )
    .unwrap();
    (result, events)
}
#[test]
fn borrowed_process_survives_stop_and_rejects_stale_binding() {
    let id = std::process::id();
    let plan = json!({"pid":id,"duration_ms":70,"interval_ms":10});
    let (result, events) = run(&plan);
    assert_eq!(result["status"], "stopped");
    assert!(
        events
            .iter()
            .any(|(_, r)| r["pid"] == id && r["name"] == "cpu_time")
    );
    assert!(events.iter().any(|(_, r)| r["pid"] == id
        && r["name"] == "resident_memory"
        && r["value"].as_u64().unwrap() > 0));
    let mut reviewed = preview(&plan).unwrap();
    reviewed["binding"]["target"]["lifetime"] = json!("stale");
    assert!(record(&plan, &reviewed, &mut |_, _| panic!(), &mut || Ok(None)).is_err());
}
#[test]
fn delayed_publication_leaves_a_gap() {
    let plan = json!({"pid":std::process::id(),"duration_ms":180,"interval_ms":10});
    let mut first = true;
    let result = record(
        &plan,
        &preview(&plan).unwrap(),
        &mut |_, _| {
            if first {
                std::thread::sleep(Duration::from_millis(80));
                first = false;
            }
            Ok(())
        },
        &mut || Ok(None),
    )
    .unwrap();
    assert!(
        result["sources"][0]["missed_intervals"].as_u64().unwrap() >= 5,
        "{result}"
    );
}
#[cfg(unix)]
#[test]
fn preview_revalidation_and_required_source_never_launch() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("job.sh");
    fs::write(&file, "echo entry > launched").unwrap();
    let mut plan = json!({"argv":["/bin/sh","job.sh"],"cwd":dir.path(),"sources":["missing"]});
    let denied = preview(&plan).unwrap();
    assert_eq!(denied["admissible"], false);
    assert!(record(&plan, &denied, &mut |_, _| panic!(), &mut || Ok(None)).is_err());
    plan["sources"] = json!([{"id":"missing","optional":true}]);
    let review = preview(&plan).unwrap();
    fs::write(&file, "echo changed > launched").unwrap();
    assert!(record(&plan, &review, &mut |_, _| panic!(), &mut || Ok(None)).is_err());
    assert!(!dir.path().join("launched").exists());
    let (out, _) = run(&plan);
    assert_eq!(out["sources"][0]["status"], "unavailable");
    assert_eq!(
        fs::read_to_string(dir.path().join("launched")).unwrap(),
        "changed\n"
    );
    plan["extra_effect"] = json!(true);
    assert!(preview(&plan).is_err());
}
#[cfg(unix)]
#[test]
fn held_launch_deadline_and_stopped_detach() {
    let plan = json!({"argv":["/bin/sleep","5"],"mode":"prepared","sources":["go.cpu"],"preparation_ms":100});
    let (out, _) = run(&plan);
    assert_eq!(out["execution"]["released"], false);
    assert_eq!(out["execution"]["stop_reason"], "preparation timeout");
    assert_eq!(out["execution"]["exited"], true);
    let dir = tempfile::tempdir().unwrap();
    let regular = json!({"argv":["/bin/sh","-c","sleep 0.15; echo done > result"],"cwd":dir.path(),"duration_ms":40});
    let (out, _) = run(&regular);
    assert_eq!(out["execution"]["exited"], false);
    hunin_capture::drain_cleanup();
    assert!(dir.path().join("result").exists());
}
#[test]
#[ignore = "requires Go toolchain"]
fn go_profile_and_sdk_are_independent() {
    let dir = tempfile::tempdir().unwrap();
    let sdk = sdk("go").unwrap();
    for (k, v) in sdk["files"].as_object().unwrap() {
        fs::write(dir.path().join(k), v.as_str().unwrap()).unwrap()
    }
    let status = Command::new("go")
        .current_dir(dir.path())
        .args(
            sdk["build"]
                .as_array()
                .unwrap()
                .iter()
                .skip(1)
                .map(|s| s.as_str().unwrap()),
        )
        .status()
        .unwrap();
    assert!(status.success());
    let mut plan = sdk["plan"].clone();
    plan["cwd"] = json!(dir.path());
    for bad in ["none", "go.cpu", "sdk"] {
        let mut seen = vec![];
        let result = record(
            &plan,
            &preview(&plan).unwrap(),
            &mut |source, row| {
                if source == bad {
                    anyhow::bail!("controlled delivery failure")
                }
                if source == "go.cpu" {
                    assert!(
                        row["artifact"]["base64"]
                            .as_str()
                            .unwrap()
                            .starts_with("H4sI")
                    )
                }
                seen.push(source.to_string());
                Ok(())
            },
            &mut || Ok(None),
        )
        .unwrap();
        assert_eq!(result["execution"]["stdout"], "1777\n", "{result}");
        assert_eq!(result["execution"]["exit_code"], 0);
        for id in ["go.cpu", "sdk", "process"] {
            assert_eq!(seen.iter().any(|s| s == id), id != bad)
        }
        assert_eq!(result["status"] == "complete", bad == "none", "{result}");
    }
}
#[test]
#[ignore = "requires Python, Ruby and Node"]
fn call_counters_and_stacks() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("probe.py"),"import threading, time\ndef foo(n): return foo(n-1) if n else 0\nfoo(8)\ndef blocked(): time.sleep(0.3)\nt=threading.Thread(target=blocked)\nt.start()\nblocked()\nt.join()\n").unwrap();
    fs::write(
        dir.path().join("probe.rb"),
        "def foo(n); foo(n-1) if n>0; end; foo(8)",
    )
    .unwrap();
    fs::write(dir.path().join("probe.js"), "setTimeout(()=>{},100)").unwrap();
    for (runtime, script, id) in [
        ("python3", "probe.py", "python.calls"),
        ("ruby", "probe.rb", "ruby.calls"),
    ] {
        for (name, expected) in [("foo", 9), ("absent", 0)] {
            let (out, events) = run(
                &json!({"cwd":dir.path(),"argv":[runtime,script],"mode":"prepared","sources":[id],"function":name}),
            );
            assert_eq!(out["status"], "complete", "{out}");
            assert_eq!(events[0].1["value"], expected);
        }
    }
    let (out, events) = run(
        &json!({"cwd":dir.path(),"argv":["python3","probe.py"],"mode":"prepared","sources":["python.wall"],"interval_ms":20}),
    );
    assert_eq!(out["status"], "complete", "{out}");
    assert!(
        events
            .iter()
            .filter(|(_, row)| row.get("artifact").is_none())
            .all(|(_, row)| row["time_ns"].is_u64()
                && row["time_ns"].as_u64() <= row["received_ns"].as_u64())
    );
    let workers: std::collections::BTreeSet<_> = events
        .iter()
        .filter(|(_, row)| row.get("artifact").is_none())
        .filter(|(_, row)| {
            row["stack"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["name"] == "blocked")
        })
        .map(|(_, row)| row["worker"].to_string())
        .collect();
    assert_eq!(workers.len(), 2);
    let (out, events) = run(
        &json!({"cwd":dir.path(),"argv":["node","probe.js"],"mode":"prepared","sources":["node.cpu"]}),
    );
    assert_eq!(out["status"], "complete", "{out}");
    assert_eq!(events[0].1["artifact"]["format"], "cpuprofile");
}

#[test]
#[ignore = "requires the configured SDK language toolchains"]
fn installed_bundles() {
    let selection = std::env::var("HUNIN_TEST_SDK")
        .unwrap_or_else(|_| "c,cpp,rust,node,python,ruby,php".into());
    for language in selection.split(',') {
        let dir = tempfile::tempdir().unwrap();
        let bundle = sdk(language).unwrap();
        for (name, contents) in bundle["files"].as_object().unwrap() {
            fs::write(dir.path().join(name), contents.as_str().unwrap()).unwrap();
        }
        if let Some(command) = bundle["build"].as_array() {
            let mut args = command.iter().map(|a| a.as_str().unwrap());
            let status = Command::new(args.next().unwrap())
                .args(args)
                .current_dir(dir.path())
                .status()
                .unwrap();
            assert!(status.success(), "{language}");
        }
        let mut plan = bundle["plan"].clone();
        if matches!(language, "python" | "pypy") {
            let expected = if language == "python" {
                "CPython"
            } else {
                "PyPy"
            };
            let check = Command::new(plan["argv"][0].as_str().unwrap())
                .args([
                    "-c",
                    "import platform; print(platform.python_implementation())",
                ])
                .output()
                .unwrap();
            assert!(check.status.success());
            assert_eq!(String::from_utf8(check.stdout).unwrap().trim(), expected);
        }
        plan["cwd"] = json!(dir.path());
        let (out, events) = run(&plan);
        let signals: Vec<_> = events
            .iter()
            .filter(|(id, _)| id == "sdk")
            .map(|(_, e)| e)
            .collect();
        assert_eq!(signals.len(), 4, "{language} {out}");
        for (i, kind) in ["start", "end", "custom", "value"].iter().enumerate() {
            assert_eq!(signals[i]["kind"], *kind, "{language}");
            assert_eq!(signals[i]["sequence"], i + 1);
            assert!(signals[i]["source_ns"].is_number());
            assert!(signals[i]["clock"].is_string());
            assert_eq!(signals[i]["producer"], signals[0]["producer"]);
        }
        assert_eq!(signals[0]["operation"], "work-1");
        assert_eq!(signals[1]["operation"], "work-1");
        assert_eq!(
            signals[2]["fields"]["value.items"],
            json!({"unit":"count","meaning":"completed items"})
        );
        assert_eq!(signals[2]["value"]["items"], 1);
        assert!(
            out["checks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|c| c["passed"] == true),
            "{language} {out}"
        );
        assert!(
            events
                .iter()
                .any(|(id, row)| id == "sdk" && row["name"] == "checksum" && row["value"] == 1777),
            "{language} {out}"
        );
    }
}

#[cfg(unix)]
#[test]
fn exec_keeps_one_process_lifetime_and_binds_each_observed_image() {
    let (out, events) =
        run(&json!({"argv":["/bin/sh","-c","sleep 0.12; exec /bin/sleep 0.18"],"interval_ms":20}));
    let cpu: Vec<_> = events
        .iter()
        .filter(|(_, row)| row["name"] == "cpu_time")
        .collect();
    assert!(cpu.len() > 6, "{out}");
    assert!(cpu.iter().all(|(_, r)| r["target"] == cpu[0].1["target"]));
    assert_ne!(cpu[0].1["image"], cpu.last().unwrap().1["image"]);
    assert!(events.iter().any(|(_, r)| r["name"] == "image_changed"));
    assert!(out["sources"][0]["missed_intervals"].as_u64().unwrap() < 4);
}

#[test]
fn thread_cpu_accounting() {
    let (result, rows) = run(
        &json!({"pid":std::process::id(),"sources":["threads"],"interval_ms":25,"duration_ms":75}),
    );
    assert!(
        rows.iter().any(|(_, r)| r["name"] == "thread_cpu_time"
            && r["scope"] == "thread"
            && r["unit"] == "ns"),
        "{result}"
    );
}
#[test]
#[ignore = "requires hardware counter permissions"]
fn hardware_counters() {
    let (result, rows) = run(
        &json!({"pid":std::process::id(),"sources":["hardware","process"],"interval_ms":25,"duration_ms":80}),
    );
    assert!(
        rows.iter().any(|(id, r)| id == "hardware"
            && r["name"] == "cycles"
            && r["value"].as_u64().unwrap() > 0),
        "{result}"
    );
}

#[test]
fn live_removal_and_readdition_separate_generations() {
    let plan =
        json!({"pid":std::process::id(),"sources":["process"],"interval_ms":5,"duration_ms":180});
    let mut calls = 0;
    let mut events = vec![];
    let out = record(
        &plan,
        &preview(&plan).unwrap(),
        &mut |id, row| {
            events.push((id.to_string(), row));
            Ok(())
        },
        &mut || {
            calls += 1;
            Ok(match calls {
                4 => {
                    Some(json!({"action":"remove_source","id":"a","source":"process"}).to_string())
                }
                6 => Some(json!({"action":"add_source","id":"b","source":"process"}).to_string()),
                8 => Some(json!({"action":"add_source","id":"c","source":"go.cpu"}).to_string()),
                _ => None,
            })
        },
    )
    .unwrap();
    assert_eq!(out["sources"][0]["status"], "partial");
    assert_eq!(out["sources"][1]["generation"], "b");
    assert!(
        events
            .iter()
            .any(|(id, r)| id == "process" && r["source_generation"] == "b")
    );
    assert!(
        events
            .iter()
            .any(|(id, r)| id == "@control" && r["id"] == "c" && r["status"] == "refused")
    );
    assert!(
        events
            .iter()
            .any(|(id, r)| id == "@control" && r["id"] == "b" && r["status"] == "applied")
    );
}

#[cfg(unix)]
#[test]
fn owned_exit_between_accounting_reads_is_not_a_lost_binding() {
    let plan =
        json!({"argv":["/bin/sleep","0.16"],"sources":["threads","process"],"interval_ms":30});
    let mut ticks = 0;
    let result = record(
        &plan,
        &preview(&plan).unwrap(),
        &mut |id, _| {
            if id == "threads" {
                ticks += 1;
                if ticks == 2 {
                    std::thread::sleep(Duration::from_millis(180));
                }
            }
            Ok(())
        },
        &mut || Ok(None),
    )
    .unwrap();
    assert_eq!(result["execution"]["exit_code"], 0);
    assert_eq!(result["sources"][1]["rejected"], 0, "{result}");
}

#[cfg(target_os = "linux")]
#[test]
fn elf_symbols_belong_to_the_observed_executable() {
    use sha2::{Digest, Sha256};
    // A debug test runner can itself exceed the 64 MiB symbolization limit.
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("fixture");
    let file = dir.path().join("fixture.c");
    fs::write(&file, "#include <unistd.h>\nint known_work(void) {return usleep(180000);}\nint main(void) {return known_work();}\n").unwrap();
    assert!(
        Command::new("cc")
            .arg(&file)
            .arg("-o")
            .arg(&binary)
            .status()
            .unwrap()
            .success()
    );
    let plan = json!({"argv":[binary],"sources":["linux.images"],"interval_ms":50});
    let (out, rows) = run(&plan);
    let row = &rows.first().unwrap_or_else(|| panic!("{out}")).1;
    assert!(
        row["maps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line.as_str().unwrap().contains(binary.to_str().unwrap()))
    );
    assert!(
        row["elf"]["symbols"]
            .as_array()
            .is_some_and(|s| s.iter().any(|sym| sym["name"] == "known_work")),
        "{out}"
    );
    assert_eq!(
        row["image_sha256"],
        format!("{:x}", Sha256::digest(fs::read(&binary).unwrap()))
    );
    // Mapping discovery must survive when a file at the same path exceeds the limit.
    fs::OpenOptions::new()
        .write(true)
        .open(&binary)
        .unwrap()
        .set_len((64 << 20) + 1)
        .unwrap();
    let (out, rows) = run(&plan);
    let large = &rows.first().unwrap_or_else(|| panic!("{out}")).1;
    assert_eq!(large["symbols_unavailable"], "image exceeds 64 MiB");
    assert!(large.get("elf").is_none() && large.get("image_sha256").is_none());
}

#[cfg(unix)]
#[test]
fn incompatible_interpreter_and_privileged_modes_are_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("python3");
    std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
    fs::write(dir.path().join("main.py"), "exit 0").unwrap();
    let review=preview(&json!({"mode":"prepared","argv":[program,"main.py"],"cwd":dir.path(),"sources":["python.wall"]})).unwrap();
    assert_eq!(review["admissible"], false);
    assert!(
        review["sources"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("executable")
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires Linux with cc"]
fn instrumented_recursive_calls() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = sdk("linux-calls").unwrap();
    for (name, data) in bundle["files"].as_object().unwrap() {
        fs::write(dir.path().join(name), data.as_str().unwrap()).unwrap();
    }
    let mut args = bundle["build"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap());
    assert!(
        Command::new(args.next().unwrap())
            .args(args)
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let mut plan = bundle["plan"].clone();
    plan["cwd"] = json!(dir.path());
    let (result, rows) = run(&plan);
    assert_eq!(result["execution"]["stdout"], "1777\n", "{result}");
    let samples: Vec<_> = rows
        .iter()
        .filter(|(_, r)| r["name"] == "instrumented_calls")
        .collect();
    assert!(
        samples
            .iter()
            .all(|(_, r)| r["stack"].as_array().unwrap().iter().all(|f| {
                f["resolution"] == "DWARF"
                    && f["file"].as_str().is_some_and(|p| p.ends_with("probe.c"))
                    && f["line"].is_u64()
                    && f["debug_sha256"] == f["image_sha256"]
                    && f["mapping"].is_u64()
            })),
        "{:?}",
        samples.first()
    );
    assert_eq!(
        samples
            .iter()
            .filter(|(_, r)| r["stack"].as_array().unwrap().last().unwrap()["name"] == "recurse")
            .count(),
        8,
        "{result}"
    );
    assert_eq!(
        samples
            .iter()
            .map(|(_, r)| r["stack"].as_array().unwrap().len())
            .max(),
        Some(9)
    );
}

#[cfg(unix)]
#[test]
fn stale_transport_and_large_output_are_isolated() {
    if std::env::var_os("HUNIN_TEST_PARENT").is_none() {
        let status = Command::new(std::env::current_exe().unwrap())
            .arg("stale_transport_and_large_output_are_isolated")
            .arg("--exact")
            .env("HUNIN_TEST_PARENT", "parent")
            .env("HUNIN_SDK", "stale")
            .env("HUNIN_READY", "stale")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let plan = json!({"argv":["/bin/sh","-c","test -z \"$HUNIN_SDK$HUNIN_READY\" || exit 7; dd if=/dev/zero bs=65536 count=32 2>/dev/null; echo done >&2"],"sources":[]});
    let (out, _) = run(&plan);
    assert_eq!(out["execution"]["exit_code"], 0);
    assert_eq!(out["execution"]["stdout_omitted_bytes"], 1048576);
    assert_eq!(out["execution"]["stderr"], "done\n");
    assert_eq!(out["status"], "partial");
    let invalid = json!({"argv":["/bin/sh"],"stdin":42});
    assert!(preview(&invalid).is_err());
}

#[cfg(unix)]
#[test]
fn pre_dispatch_cancellation_is_confirmed_unstarted() {
    let dir = tempfile::tempdir().unwrap();
    let plan = json!({"argv":["/bin/sh","-c","echo started > marker"],"cwd":dir.path()});
    let review = preview(&plan).unwrap();
    for action in ["stop", "terminate"] {
        let result = record(&plan, &review, &mut |_, _| panic!(), &mut || {
            Ok(Some(action.into()))
        })
        .unwrap();
        assert_eq!(result["status"], "stopped");
        assert_eq!(result["execution"]["started"], false);
        assert_eq!(result["execution"]["released"], false);
        assert_eq!(result["execution"]["stop_reason"], action);
        assert!(!dir.path().join("marker").exists());
    }
}

#[cfg(unix)]
#[test]
fn explicit_control_takes_priority_over_a_simultaneous_deadline() {
    let plan = json!({"argv":["/bin/sleep","0.25"],"duration_ms":20});
    let review = preview(&plan).unwrap();
    for action in ["stop", "terminate"] {
        let mut before_launch = true;
        let result = record(&plan, &review, &mut |_, _| Ok(()), &mut || {
            if std::mem::take(&mut before_launch) {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(30));
            Ok(Some(action.into()))
        })
        .unwrap();
        assert_eq!(result["execution"]["stop_reason"], action);
        assert_eq!(result["execution"]["started"], true);
        assert_eq!(result["execution"]["exited"], action == "terminate");
        if action == "terminate" {
            assert_eq!(result["execution"]["signal"], libc::SIGKILL);
        }
    }
    hunin_capture::drain_cleanup();
}

#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
#[test]
#[ignore = "requires Linux glibc, cc and rustc"]
fn sampled_rust_stacks_are_bound_to_the_running_elf() {
    let dir = tempfile::tempdir().unwrap();
    let guide = sdk("linux-wall").unwrap();
    for (name, text) in guide["files"].as_object().unwrap() {
        fs::write(dir.path().join(name), text.as_str().unwrap()).unwrap();
    }
    for action in ["prepare", "build"] {
        let mut args = guide[action]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap());
        assert!(
            Command::new(args.next().unwrap())
                .args(args)
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success()
        );
    }
    let mut plan = guide["plan"].clone();
    plan["cwd"] = json!(dir.path());
    let (out, rows) = run(&plan);
    assert_eq!(out["execution"]["stdout"], "1777\n", "{out}");
    let samples = rows
        .iter()
        .filter(|(_, row)| row["name"] == "wall")
        .collect::<Vec<_>>();
    assert!(samples.len() >= 3, "{out}");
    assert!(
        samples
            .iter()
            .any(|(_, row)| row["stack"]
                .as_array()
                .unwrap()
                .windows(2)
                .any(|p| p[0]["name"] == "measured_parent"
                    && p[1]["name"] == "measured_leaf"
                    && p[1]["image_id"].is_string()
                    && p[1]["file"]
                        .as_str()
                        .is_some_and(|s| s.ends_with("probe.rs"))
                    && p[1]["line"].is_u64()
                    && p[1]["image_sha256"].is_string()
                    && p[1]["debug_sha256"] == p[1]["image_sha256"]
                    && row["time_ns"].is_u64())),
        "{out} {:?}",
        samples.first()
    );
    let summary = rows
        .iter()
        .find(|(_, row)| row["name"] == "wall_end")
        .unwrap();
    assert_eq!(summary.1["samples"], samples.len());
}

#[cfg(unix)]
#[test]
fn a_pending_source_change_cannot_hide_a_queued_stop() {
    let dir = tempfile::tempdir().unwrap();
    let plan = json!({"argv":["/bin/sh","-c","echo started > marker"],"cwd":dir.path()});
    let review = preview(&plan).unwrap();
    let change =
        json!({"action":"add_source","source":"threads","id":"source-change","optional":false});
    let mut commands = [change.to_string(), "stop".to_owned()].into_iter();
    let mut refused = false;
    let result = record(
        &plan,
        &review,
        &mut |source, row| {
            assert_eq!(source, "@control");
            assert_eq!(row["status"], "refused");
            refused = true;
            Ok(())
        },
        &mut || Ok(commands.next()),
    )
    .unwrap();
    assert!(refused);
    assert_eq!(result["execution"]["started"], false);
    assert!(!dir.path().join("marker").exists());
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a readable unified cgroup hierarchy"]
fn cgroup_totals_belong_to_the_group() {
    let cgroup = fs::read_to_string("/proc/self/cgroup").unwrap();
    let dir = std::path::Path::new("/sys/fs/cgroup")
        .join(cgroup.lines().find_map(|s| s.strip_prefix("0::/")).unwrap());
    let usage = || {
        fs::read_to_string(dir.join("cpu.stat"))
            .unwrap()
            .lines()
            .find_map(|s| s.strip_prefix("usage_usec "))
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    let before = usage();
    let (result, events) = run(
        &json!({"pid":std::process::id(),"sources":["process","linux.cgroup"],"interval_ms":50,"duration_ms":240}),
    );
    let after = usage();
    let hits: Vec<_> = events
        .iter()
        .filter(|(s, r)| s == "linux.cgroup" && r["name"] == "usage_usec")
        .collect();
    assert!(hits.len() >= 2, "{result}");
    for (_, row) in hits {
        assert_ne!(row["target"], result["execution"]["target"]);
        assert_eq!(row["member"], result["execution"]["target"]);
        assert!((before..=after).contains(&row["value"].as_u64().unwrap()));
        if let Ok(limit) = fs::read_to_string(dir.join("cpu.max")) {
            assert_eq!(row["cpu_max"], limit.trim());
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires cc and objcopy on Linux"]
fn separate_debug_file_follows_the_build_not_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = sdk("linux-calls").unwrap();
    for (name, data) in bundle["files"].as_object().unwrap() {
        fs::write(dir.path().join(name), data.as_str().unwrap()).unwrap();
    }
    let compile = |output: &str| {
        assert!(
            Command::new("cc")
                .args([
                    "-g",
                    "-rdynamic",
                    "-Wl,--build-id",
                    "-finstrument-functions",
                    "calls.c",
                    "probe.c",
                    "-ldl",
                    "-o",
                    output
                ])
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("objcopy")
                .args(["--only-keep-debug", output, "probe.debug"])
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success()
        );
    };
    compile("probe");
    assert!(
        Command::new("objcopy")
            .args(["--strip-debug", "probe"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let mut plan = bundle["plan"].clone();
    plan["cwd"] = json!(dir.path());
    plan["inputs"] = json!(["probe.debug"]);
    let capture = || {
        let (out, rows) = run(&plan);
        assert_eq!(out["execution"]["stdout"], "1777\n", "{out}");
        rows.iter()
            .filter_map(|(_, r)| r["stack"].as_array()?.last())
            .find(|f| f["name"] == "recurse")
            .unwrap()
            .clone()
    };
    let frame = capture();
    assert!(frame["line"].is_u64(), "{frame}");
    assert_ne!(frame["debug_sha256"], frame["image_sha256"]);
    let replacement = bundle["files"]["probe.c"]
        .as_str()
        .unwrap()
        .replace("1770", "1980");
    fs::write(dir.path().join("probe.c"), replacement).unwrap();
    compile("replacement");
    let unmatched = capture();
    assert!(unmatched["line"].is_null(), "{unmatched}");
    assert!(unmatched["debug_input_issue"].is_string());
    assert_eq!(unmatched["image_sha256"], frame["image_sha256"]);
}

#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
#[test]
#[ignore = "requires Linux glibc, cc and binutils"]
fn mapped_shared_library_needs_live_identity_and_matching_debug_bytes() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    for name in ["linux-calls", "linux-wall"] {
        let sdk = sdk(name).unwrap();
        for (file, data) in sdk["files"].as_object().unwrap() {
            fs::write(dir.path().join(file), data.as_str().unwrap()).unwrap();
        }
    }
    let execute = |tool: &str, args: &[&str]| {
        let result = Command::new(tool)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{tool}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    fs::write(
        dir.path().join("main.c"),
        r#"
#include <stdio.h>
#include <unistd.h>
extern int measured(void);
int main(int argc, char **argv) {
    if (argc > 1 && rename("alternate.so","libpayload.so")) return 2;
    printf("%d\n", measured());
    usleep(220000);
}
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("payload.c"),
        r#"
#ifndef ANSWER
#define ANSWER 1777
#endif
__attribute__((noinline)) int measured(void) {
    volatile unsigned long long sum = 0;
    for (int i=0; i<60000000; ++i) sum += i;
    return sum==1799999970000000ull ? ANSWER : 0;
}
"#,
    )
    .unwrap();
    let compile = |file: &str, answer: &str| {
        execute(
            "cc",
            &[
                "-g",
                "-fno-omit-frame-pointer",
                "-fPIC",
                "-shared",
                "-finstrument-functions",
                "-Wl,--build-id",
                answer,
                "payload.c",
                "-o",
                file,
            ],
        );
        execute("objcopy", &["--only-keep-debug", file, "payload.debug"]);
        execute("objcopy", &["--strip-debug", file]);
    };
    compile("libpayload.so", "-DANSWER=1777");
    let meta = fs::metadata(dir.path().join("libpayload.so")).unwrap();
    let expected_id = format!("{}:{}", meta.dev(), meta.ino());
    let notes = execute("readelf", &["-n", "libpayload.so"]);
    let build = notes
        .split("Build ID: ")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    let capture = |source: &str, replace: bool| {
        let hooks = if source == "linux.calls" {
            "calls.c"
        } else {
            "wall.c"
        };
        execute(
            "cc",
            &[
                "-g",
                "-rdynamic",
                "-fno-omit-frame-pointer",
                "main.c",
                hooks,
                "-L.",
                "-lpayload",
                "-Wl,-rpath,$ORIGIN",
                "-ldl",
                "-lrt",
                "-o",
                "probe",
            ],
        );
        let mut plan = json!({"mode":"prepared","argv":["./probe"],"cwd":dir.path(),"interval_ms":5,
            "inputs":["libpayload.so","payload.debug"],"sources":[source]});
        if replace {
            plan["argv"] = json!(["./probe", "replace"]);
        }
        let (summary, events) = run(&plan);
        assert_eq!(summary["execution"]["stdout"], "1777\n", "{summary}");
        events
            .iter()
            .filter_map(|(_, row)| row["stack"].as_array()?.last())
            .find(|f| f["name"] == "measured")
            .unwrap_or_else(|| panic!("{summary} {:?}", events.first()))
            .clone()
    };
    for source in ["linux.calls", "linux.wall"] {
        let frame = capture(source, false);
        assert_eq!(frame["image_id"], expected_id, "{frame}");
        assert_eq!(frame["image_role"], "shared_object");
        assert_eq!(frame["image_binding"], "reviewed input");
        assert_eq!(frame["build"], build);
        assert!(frame["debug_sha256"].is_string());
        assert_ne!(frame["debug_sha256"], frame["image_sha256"]);
        let address = format!("0x{:x}", frame["virtual_address"].as_u64().unwrap());
        let check = execute("addr2line", &["-f", "-e", "payload.debug", &address]);
        assert_eq!(check.lines().next(), Some("measured"));
        assert!(
            check.contains(&format!("payload.c:{}", frame["line"])),
            "{check} {frame}"
        );
    }
    compile("alternate.so", "-DANSWER=1778");
    let mismatch = capture("linux.calls", false);
    assert_eq!(mismatch["build"], build);
    assert!(
        mismatch["line"].is_null() && mismatch["debug_input_issue"].is_string(),
        "{mismatch}"
    );
    let replaced = capture("linux.calls", true);
    assert!(
        replaced["image_sha256"].is_null() && replaced["line"].is_null(),
        "{replaced}"
    );
    assert!(
        replaced["unavailable_shared_objects"].is_u64(),
        "{replaced}"
    );
    assert!(
        replaced["mapping_issue"]
            .as_str()
            .is_some_and(|s| s.contains("no longer verifiable")),
        "{replaced}"
    );
}
