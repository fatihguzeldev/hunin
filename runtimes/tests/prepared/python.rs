use super::{run, run_to_exit};
use hunin_runtimes::{Limits, RuntimeKind, prepare, python};
use serde_json::Value;
use std::path::PathBuf;

#[test]
#[ignore = "requires selected HUNIN_PYTHON and HUNIN_PYPY"]
fn python_attributes_only_the_applications_readline() {
    for (kind, key) in [
        (RuntimeKind::CPython, "HUNIN_PYTHON"),
        (RuntimeKind::PyPy, "HUNIN_PYPY"),
    ] {
        let exe = PathBuf::from(std::env::var_os(key).unwrap());
        let area = tempfile::tempdir().unwrap();
        let path = area.path().join("work.py");
        std::fs::write(
            &path,
            "def run():\n    with open(__file__) as f: return f.readline()",
        )
        .unwrap();
        let prepared = prepare(kind, &exe, &path, area.path()).unwrap();
        let (profile, report) = run_to_exit(&prepared, "python");
        assert_eq!(report["output"], "def run():\n");
        let calls: u64 = profile
            .records
            .iter()
            .filter(|r| {
                r.schema == "python.cprofile-function"
                    && r.function
                        .as_deref()
                        .is_some_and(|f| f.contains("readline"))
            })
            .map(|r| r.payload["calls"].as_u64().unwrap())
            .sum();
        assert_eq!(calls, 1, "{key}");
    }
}

#[test]
#[ignore = "requires HUNIN_PYTHON absolute selected runtime"]
fn python_loads_the_selected_source_even_with_matching_cached_bytecode() {
    let exe = PathBuf::from(std::env::var_os("HUNIN_PYTHON").unwrap());
    let work = tempfile::tempdir().unwrap();
    let script = work.path().join("work.py");
    let cached = std::process::Command::new(&exe)
        .current_dir(work.path())
        .args(["-c", r#"
import os, py_compile
from pathlib import Path
source = Path('work.py')
source.write_bytes(b'def run(): return 41')
stamp = source.stat().st_mtime_ns
py_compile.compile(str(source), doraise=True, invalidation_mode=py_compile.PycInvalidationMode.TIMESTAMP)
source.write_bytes(b'def run(): return 42')
os.utime(source, ns=(stamp, stamp))
import work
assert work.run() == 41
"#])
        .output().unwrap();
    assert!(cached.status.success(), "{cached:?}");
    let area = tempfile::tempdir().unwrap();
    let prepared = prepare(RuntimeKind::CPython, &exe, &script, area.path()).unwrap();
    let (_, report) = run_to_exit(&prepared, "python");
    assert_eq!(report["output"], 42, "{report}");
}

#[test]
#[ignore = "requires HUNIN_PYTHON absolute selected runtime"]
fn real_python_profile_keeps_the_complete_caller_graph() {
    let (bytes, _) = run("HUNIN_PYTHON", "preview.py");
    let extracted = python::extract(&bytes, "python-process", Limits::default()).unwrap();
    let resize = extracted
        .records
        .iter()
        .find(|r| r.schema == "python.cprofile-function" && r.function.as_deref() == Some("resize"))
        .unwrap();
    assert_eq!(resize.payload["calls"], 7);
    assert!(
        extracted
            .records
            .iter()
            .any(|r| r.schema == "python.cprofile-edge"
                && r.payload["callee"] == resize.payload["id"]
                && r.payload["calls"] == 7)
    );
}

#[test]
#[ignore = "requires selected HUNIN_PYTHON and HUNIN_PYPY"]
fn python_thread_coverage_preserves_only_the_calls_observed_by_each_profiler() {
    let fixture = "threaded-preview.py";
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/preview")
        .join(fixture);
    for runtime in ["HUNIN_PYTHON", "HUNIN_PYPY"] {
        let control = std::process::Command::new(std::env::var_os(runtime).unwrap())
            .arg(&script)
            .output()
            .unwrap();
        assert!(control.status.success());
        let expected: u64 = serde_json::from_slice(&control.stdout).unwrap();

        let (bytes, report) = run(runtime, fixture);
        let output = &report["output"];
        assert_ne!(
            output["caller"].as_u64().unwrap(),
            output["worker"].as_u64().unwrap()
        );
        let raw: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(raw["thread_coverage"], "unknown");
        let extracted = python::extract(&bytes, "process", Limits::default()).unwrap();
        let observed: u64 = extracted
            .records
            .iter()
            .filter(|r| r.function.as_deref() == Some("worker_pixels"))
            .map(|r| r.payload["calls"].as_u64().unwrap())
            .sum();
        assert_eq!(observed, expected);
        let header = extracted
            .records
            .iter()
            .find(|r| r.id == "profile")
            .unwrap();
        assert_eq!(header.payload["thread_coverage"], "unknown");
        assert_eq!(header.schema_version, 2);
    }
}

#[test]
#[ignore = "requires HUNIN_PYPY absolute selected runtime"]
fn real_pypy_profile_retains_jit_runtime_identity_and_call_edges() {
    let (bytes, _) = run("HUNIN_PYPY", "preview.py");
    let extraction = python::extract(&bytes, "pypy-process", Limits::default()).unwrap();
    let profile = extraction
        .records
        .iter()
        .find(|r| r.id == "profile")
        .unwrap();
    assert_eq!(profile.payload["runtime"], "pypy");
    assert!(
        extraction
            .records
            .iter()
            .any(|r| r.function.as_deref() == Some("resize") && r.payload["calls"] == 7)
    );
}

#[test]
#[ignore = "requires selected HUNIN_PYTHON and HUNIN_PYPY"]
fn python_native_code_identity_disambiguates_same_line_lambdas() {
    for (kind, key) in [
        (RuntimeKind::CPython, "HUNIN_PYTHON"),
        (RuntimeKind::PyPy, "HUNIN_PYPY"),
    ] {
        let exe = PathBuf::from(std::env::var(key).unwrap());
        let area = tempfile::tempdir().unwrap();
        let workload =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/prepared/identities.py");
        let prepared = prepare(kind, &exe, &workload, area.path()).unwrap();
        let (extraction, _) = run_to_exit(&prepared, "python");
        assert!(extraction.capture_complete);
        let functions = extraction
            .records
            .iter()
            .filter(|r| {
                r.schema == "python.cprofile-function" && r.function.as_deref() == Some("<lambda>")
            })
            .collect::<Vec<_>>();
        assert_eq!(functions.len(), 2);
        assert_eq!(functions[0].payload["line"], functions[1].payload["line"]);
        assert_ne!(functions[0].payload["id"], functions[1].payload["id"]);
        for function in functions {
            assert!(
                extraction
                    .records
                    .iter()
                    .any(|r| r.schema == "python.cprofile-edge"
                        && r.payload["callee"] == function.payload["id"]
                        && r.payload["callee_resolution"] == "object_identity"
                        && r.payload["calls"] == 1)
            );
        }
    }
}
