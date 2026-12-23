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
