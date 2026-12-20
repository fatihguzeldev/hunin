use hunin_platforms::{
    native::{Language, perf::PerfCollector, symbols::resolve_elf_profile},
    process::ErrorKind,
    process::control::{OwnedProcess, OwnedScope},
    tools,
};
use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[test]
#[ignore = "requires an explicitly provisioned perf_event_open environment; denial is not native baseline success"]
fn perf_is_armed_before_work_and_resolves_real_matched_code() {
    for (language, extension) in [
        (Language::C, "c"),
        (Language::Cpp, "cpp"),
        (Language::Rust, "rs"),
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let dir = temporary.path();
        let binary = dir.join("native");
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("tests/fixtures/native/native.{extension}"));
        let mut command = Command::new(if language == Language::Rust {
            "rustc"
        } else if language == Language::C {
            "clang"
        } else {
            "clang++"
        });
        if language == Language::Rust {
            command.args([
                "-g",
                "-C",
                "opt-level=1",
                "-C",
                "force-frame-pointers=yes",
                "-C",
                "link-arg=-Wl,--build-id=sha1",
            ]);
        } else {
            command.args([
                "-O1",
                "-g",
                "-fno-inline",
                "-fno-omit-frame-pointer",
                "-Wl,--build-id=sha1",
            ]);
            if language == Language::Cpp {
                command.arg("-std=c++17");
            }
        }
        tools::require_success(
            tools::run(
                command.arg(source).arg("-o").arg(&binary),
                dir,
                Duration::from_secs(20),
                65536,
            )
            .unwrap(),
        )
        .unwrap();
        let mut process = OwnedProcess::spawn(
            Command::new(&binary).stdout(Stdio::piped()),
            OwnedScope::ProcessGroup,
        )
        .unwrap();
        let mut stdout = BufReader::new(process.take_stdout().unwrap());
        let mut ready = String::new();
        stdout.read_line(&mut ready).unwrap();
        assert_eq!(ready, "ready\n");
        let mut collector =
            PerfCollector::start(process.instance(), language, 99, 100000, 128).unwrap();
        process.release(b"g\n").unwrap();
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(50));
            collector.drain().unwrap();
        }
        let mut profile = collector.stop().unwrap();
        assert!(!profile.samples.is_empty());
        let captured = profile.clone();
        let index = profile
            .images
            .iter()
            .position(|image| image.path == binary)
            .unwrap();
        assert!(!profile.images[index].identity.is_empty());
        resolve_elf_profile(&mut profile, &binary, dir).unwrap();
        assert!(profile.samples.iter().flat_map(|s| &s.frames).any(|frame| {
            frame
                .function
                .as_ref()
                .is_some_and(|f| f.contains("render_block"))
                && frame
                    .source
                    .as_ref()
                    .is_some_and(|s| s.file.ends_with(&format!("native.{extension}")) && s.line > 0)
        }));
        let stripped = dir.join("native-without-debug");
        std::fs::copy(&binary, &stripped).unwrap();
        tools::require_success(
            tools::run(
                Command::new("llvm-strip")
                    .arg("--strip-debug")
                    .arg(&stripped),
                dir,
                Duration::from_secs(10),
                65536,
            )
            .unwrap(),
        )
        .unwrap();
        let mut absent_debug = captured.clone();
        resolve_elf_profile(&mut absent_debug, &stripped, dir).unwrap();
        let justified_names: Vec<_> = absent_debug
            .samples
            .iter()
            .flat_map(|sample| &sample.frames)
            .filter(|frame| {
                frame
                    .function
                    .as_ref()
                    .is_some_and(|name| name.contains("render_block"))
            })
            .collect();
        assert!(
            !justified_names.is_empty(),
            "stripping debug must preserve remaining symbol-table names"
        );
        assert!(
            justified_names.iter().all(|frame| frame.source.is_none()),
            "removed debug information cannot retain source locations"
        );

        let wrong_source = dir.join("wrong.c");
        std::fs::write(&wrong_source,"__attribute__((noinline)) unsigned long render_block(unsigned long n){return n+1;} int main(void){return (int)render_block(8);}").unwrap();
        let wrong_binary = dir.join("native-wrong-build");
        tools::require_success(
            tools::run(
                Command::new("clang")
                    .args(["-g", "-O1", "-Wl,--build-id=sha1"])
                    .arg(&wrong_source)
                    .arg("-o")
                    .arg(&wrong_binary),
                dir,
                Duration::from_secs(20),
                65536,
            )
            .unwrap(),
        )
        .unwrap();
        let mut wrong_build = captured.clone();
        assert_eq!(
            resolve_elf_profile(&mut wrong_build, &wrong_binary, dir)
                .unwrap_err()
                .kind,
            ErrorKind::SymbolMismatch
        );
        assert_eq!(
            serde_json::to_value(&wrong_build.samples).unwrap(),
            serde_json::to_value(&captured.samples).unwrap(),
            "rejected symbols must leave captured frames unchanged"
        );
        assert!(process.wait(Duration::from_secs(5)).unwrap().success());
        let project = hunin_core::project::Project::create(dir, "native-storage").unwrap();
        let investigation = project
            .create_investigation("i", "native", serde_json::json!({}))
            .unwrap();
        let run = project
            .create_run(&investigation, "r", serde_json::json!({}))
            .unwrap();
        let target = project
            .register_target(
                &run,
                "t",
                serde_json::to_value(process.instance()).unwrap(),
                true,
            )
            .unwrap();
        let source = project
            .register_source(&run, profile.definition("code", target))
            .unwrap();
        let records = profile.records("t").unwrap();
        for chunk in records.chunks(128) {
            source.append(chunk).unwrap();
        }
        let expected = records
            .iter()
            .find(|record| {
                record
                    .function
                    .as_ref()
                    .is_some_and(|f| f.contains("render_block"))
            })
            .unwrap()
            .clone();
        let reference = source.record_ref(&expected.id);
        drop(source);
        drop(project);
        std::fs::remove_file(&binary).unwrap();
        let reopened = hunin_core::project::Project::open(dir, "native-storage").unwrap();
        assert_eq!(reopened.record(&reference, None).unwrap(), expected);

        assert!(
            profile
                .samples
                .iter()
                .all(|sample| sample.timestamp >= profile.start.unwrap())
        );
    }
}

#[test]
#[ignore = "requires perf_event_open for existing threads and inherited workers"]
fn perf_shares_one_ring_per_cpu_without_dropping_workers() {
    fn busy() -> u64 {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(150) {
            std::hint::spin_loop();
        }
        unsafe { libc::gettid() as u64 }
    }

    let (go, wait) = std::sync::mpsc::channel();
    let existing = std::thread::spawn(move || {
        wait.recv().unwrap();
        busy()
    });
    let current = hunin_platforms::inspect_process(std::process::id()).unwrap();
    let collector = PerfCollector::start(&current, Language::Rust, 250, 100000, 128).unwrap();
    let allocated = collector.recording_buffer_bytes();
    go.send(()).unwrap();
    let late = std::thread::spawn(busy);
    let workers = [existing.join().unwrap(), late.join().unwrap()];
    let profile = collector.stop().unwrap();
    let cpus = profile.metadata["cpus"].as_array().unwrap().len() as u64;
    let page = profile.metadata["mapping_page_size"].as_u64().unwrap();
    let data = profile.metadata["ring_data_bytes_per_cpu"]
        .as_u64()
        .unwrap();
    assert_eq!(profile.metadata["ring_count"], cpus);
    assert!(profile.metadata["event_count"].as_u64().unwrap() >= 2 * cpus);
    assert_eq!(allocated, cpus * (page + data));
    assert!(allocated <= 128 * 1024 * 1024);
    for tid in workers {
        assert!(profile.samples.iter().any(|s| s.thread_id == tid));
    }
}

#[test]
#[ignore = "requires clang, perf_event_open and two schedulable cpus"]
fn perf_samples_workers_pinned_outside_the_leader_mask() {
    let area = tempfile::tempdir().unwrap();
    let binary = area.path().join("affinity");
    let source =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/native/affinity.c");
    tools::require_success(
        tools::run(
            Command::new("clang")
                .arg("-pthread")
                .arg(source)
                .arg("-o")
                .arg(&binary),
            area.path(),
            Duration::from_secs(20),
            65536,
        )
        .unwrap(),
    )
    .unwrap();
    let mut process = OwnedProcess::spawn(
        Command::new(&binary).stdout(Stdio::piped()),
        OwnedScope::ProcessGroup,
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(process.take_stdout().unwrap())
        .read_line(&mut line)
        .unwrap();
    let mut fields = line.split_whitespace().map(|v| v.parse::<u32>().unwrap());
    let worker = fields.next().unwrap();
    let first = fields.next().unwrap();
    let last = fields.next().unwrap();
    assert_ne!(first, last, "disjoint masks need two schedulable cpus");
    let leader = process.instance().pid;
    let collector =
        PerfCollector::start(process.instance(), Language::C, 250, 100000, 128).unwrap();
    process.release(b"go\n").unwrap();
    assert!(process.wait(Duration::from_secs(5)).unwrap().success());
    let profile = collector.stop().unwrap();
    for (tid, cpu) in [(leader, first), (worker, last)] {
        assert!(
            profile
                .samples
                .iter()
                .any(|sample| sample.thread_id == u64::from(tid) && sample.cpu == Some(cpu)),
            "no samples for tid {tid} on cpu {cpu}, observed cpus {}",
            profile.metadata["cpus"]
        );
    }
    assert_eq!(profile.metadata["cpus"], serde_json::json!([first, last]));
    assert_eq!(profile.metadata["event_count"], 2);
    assert_eq!(profile.metadata["ring_count"], 2);
}

#[test]
#[ignore = "requires clang, perf_event_open and llvm-symbolizer"]
fn direct_launch_retains_profile_and_nonzero_status_after_exit() {
    let area = tempfile::tempdir().unwrap();
    let dir = area.path();
    let source = dir.join("existing.c");
    let binary = dir.join("existing program");
    let stdout = dir.join("stdout");
    std::fs::write(
        &source,
        r#"#include <stdio.h>
#include <time.h>
__attribute__((noinline)) static unsigned work(unsigned value) {
    for (unsigned i=0; i<1000000; i++)
        value = (value * 1664525u + 1013904223u) ^ i;
    return value;
}
int main(void) {
    puts("once");
    clock_t start = clock();
    volatile unsigned value = 42;
    do { value = work(value); } while (clock() - start < CLOCKS_PER_SEC / 3);
    return 17;
}
"#,
    )
    .unwrap();
    tools::require_success(
        tools::run(
            Command::new("clang")
                .args([
                    "-O1",
                    "-g",
                    "-fno-omit-frame-pointer",
                    "-Wl,--build-id=sha1",
                ])
                .arg(source)
                .arg("-o")
                .arg(&binary),
            dir,
            Duration::from_secs(20),
            65536,
        )
        .unwrap(),
    )
    .unwrap();
    let bytes = std::fs::read(&binary).unwrap();
    let result = hunin_platforms::native::direct::run(
        Command::new(&binary)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&stdout).unwrap()),
        Language::C,
        Duration::from_secs(10),
        dir,
        None,
    )
    .unwrap();
    assert_eq!(result.status.code(), Some(17));
    assert!(!result.timed_out);
    assert_eq!(std::fs::read_to_string(stdout).unwrap(), "once\n");
    assert_eq!(std::fs::read(&binary).unwrap(), bytes);
    let profile = result.profile.unwrap();
    let pid = result.instance.unwrap().pid;
    let launch = &profile.metadata["direct_launch"];
    assert_eq!(launch["startup_boundary"], "linux_post_spawn");
    assert!(launch.get("handshake_ns").is_none());
    let ns = |key: &str| launch[key].as_str().unwrap().parse::<u128>().unwrap();
    assert!(
        ns("startup_ns") + ns("collector_arm_ns") <= ns("spawn_through_arm_ns"),
        "{launch}"
    );
    assert_eq!(profile.metadata["lost_records"], 0);
    let mut frames = profile
        .samples
        .iter()
        .filter(|sample| sample.process_id == pid)
        .flat_map(|sample| &sample.frames);
    assert!(
        frames.any(|frame| {
            frame.function.as_deref() == Some("work")
                && frame.source.as_ref().is_some_and(|location| {
                    location.file.ends_with("existing.c") && location.line > 0
                })
        }),
        "{:?}",
        profile.issues
    );
}
