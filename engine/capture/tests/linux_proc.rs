#![cfg(target_os = "linux")]
use hunin_capture::{preview, record};
use serde_json::{Value, json};

fn attach(source: &str) -> Vec<Value> {
    let plan = json!({"pid":std::process::id(),"sources":["process",source],"duration_ms":130,"interval_ms":15});
    let mut rows = Vec::new();
    let result = record(
        &plan,
        &preview(&plan).unwrap(),
        &mut |_, row| {
            rows.push(row);
            Ok(())
        },
        &mut || Ok(None),
    )
    .unwrap();
    assert!(!rows.is_empty(), "{result}");
    rows
}

#[test]
fn host_totals_have_distinct_scope_and_real_process_limits() {
    let rows = attach("linux.host");
    let process = rows.iter().find(|r| r["name"] == "cpu_time").unwrap();
    let host = rows.iter().find(|r| r["name"] == "host_cpu").unwrap();
    assert_ne!(host["target"], process["target"]);
    assert!(host["pid"].is_null());
    assert_eq!(
        host["ticks_per_second"],
        process["native"]["ticks_per_second"]
    );
    assert!(host["ticks"]["user"].is_u64() && host["ticks"]["idle"].is_u64());
    assert!(host["logical_processors_online"].is_u64());
    let limits = rows.iter().find(|r| r["name"] == "process_limits").unwrap();
    assert_eq!(limits["target"], process["target"]);
    assert_eq!(limits["pid_namespace"], limits["observer_pid_namespace"]);
    assert!(limits["leader_allowed_cpus"].is_string());
    let mut raw = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut raw) }, 0);
    assert_eq!(
        limits["limits"]["Max open files"]["soft"], raw.rlim_cur,
        "{limits}"
    );
}

#[test]
fn writer_then_blocked_pipe_reader_keeps_io_totals_and_wait_evidence_separate() {
    use std::{
        fs::File,
        io::{Read, Write},
        os::fd::{AsRawFd, FromRawFd},
        sync::mpsc,
        thread,
    };
    let mut ends = [-1; 2];
    assert_eq!(
        unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) },
        0
    );
    let [mut read, mut write] = ends.map(|fd| unsafe { File::from_raw_fd(fd) });
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let tid = unsafe { libc::syscall(libc::SYS_gettid) } as u32;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&[17u8; 65536]).unwrap();
        file.as_file().sync_data().unwrap();
        tx.send((tid, file.as_raw_fd(), file.path().to_owned()))
            .unwrap();
        let mut byte = [0; 1];
        read.read_exact(&mut byte).unwrap();
        assert_eq!(byte, [99]);
    });
    let (tid, fd, path) = rx.recv().unwrap();
    let rows = attach("linux.io");
    write.write_all(&[99]).unwrap();
    worker.join().unwrap();
    let blocked = rows
        .iter()
        .find(|r| r["name"] == "thread_io" && r["tid"] == tid && r["state_after"] == "S")
        .unwrap();
    assert!(
        blocked["io"]["wchar"].as_u64().is_some_and(|n| n >= 65536),
        "{blocked}"
    );
    assert!(blocked["voluntary_switches"].is_u64());
    assert!(blocked["duration_ns"].is_null());
    let call = &blocked["syscall"];
    if !call["unavailable"].is_null() {
        eprintln!("syscall hidden: {}", call["unavailable"]);
    } else {
        assert_eq!(call["name"], "read", "{blocked}");
        assert_eq!(call["fd"], ends[0]);
        assert_eq!(call["requested_bytes"], 1);
        assert!(
            call["descriptor_at_read"]["path"]
                .as_str()
                .is_some_and(|p| p.starts_with("pipe:["))
        );
        eprintln!(
            "verified sampled read, state S, wchan {}",
            blocked["wait_channel"]
        );
    }
    let entry = rows
        .iter()
        .filter_map(|r| r["descriptors"].as_array())
        .flatten()
        .find(|d| d["fd"] == fd && d["path"] == json!(path))
        .unwrap();
    assert_eq!(entry["position"], 65536);
    assert!(entry["inode"].is_u64());
}

#[test]
fn late_observers_rejoin_with_fresh_image_membership_and_generation() {
    use std::{cell::Cell, process::Command};
    // Use a small independent image. Symbolizing this test executable can
    // itself take seconds in an unoptimized build.
    let mut child = Command::new("/bin/sleep").arg("10").spawn().unwrap();
    let plan = json!({"pid":child.id(),"interval_ms":30,"duration_ms":5000});
    let mut events = Vec::new();
    let step = Cell::new(0usize);
    let ready = Cell::new(false);
    let result = record(
        &plan,
        &preview(&plan).unwrap(),
        &mut |id, row| {
            // Require an actual published observation before the next
            // transition. A removal only publishes a control receipt.
            if id == "process" && step.get() == 0
                || id == "@control" && row["action"] == "remove_source"
                || row["source_generation"] == format!("ctl-{}", step.get())
            {
                ready.set(true);
            }
            events.push((id.to_owned(), row));
            Ok(())
        },
        &mut || {
            if !ready.replace(false) {
                return Ok(None);
            }
            let changes = [
                ("add_source", "linux.images"),
                ("remove_source", "linux.images"),
                ("add_source", "linux.images"),
                ("add_source", "linux.io"),
                ("add_source", "linux.host"),
            ];
            let Some((action, source)) = changes.get(step.get()) else {
                return Ok(Some("stop".into()));
            };
            step.set(step.get() + 1);
            Ok(Some(
                json!({"id":format!("ctl-{}",step.get()),"source":source,"action":action})
                    .to_string(),
            ))
        },
    );
    child.kill().unwrap();
    child.wait().unwrap();
    let result = result.unwrap();
    assert_eq!(result["execution"]["stop_reason"], "stop", "{result}");
    let controls: Vec<_> = events.iter().filter(|(id, _)| id == "@control").collect();
    assert_eq!(controls.len(), 5, "{result}");
    assert!(
        controls.iter().all(|(_, r)| r["status"] == "applied"),
        "{controls:?}"
    );
    for (id, generation) in [
        ("linux.images", "ctl-1"),
        ("linux.images", "ctl-3"),
        ("linux.io", "ctl-4"),
        ("linux.host", "ctl-5"),
    ] {
        assert!(
            events
                .iter()
                .any(|(source, row)| source == id && row["source_generation"] == generation),
            "{id} {generation}"
        );
    }
}
