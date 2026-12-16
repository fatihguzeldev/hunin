use hunin_core::execution::PreparedProcess;
use hunin_runtimes::{RuntimeKind, prepare};
use std::{fs, path::PathBuf, time::Duration};

fn selected(key: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(key).expect(key))
}

#[test]
#[ignore = "requires selected HUNIN_PYTHON and HUNIN_PYPY"]
fn mismatched_python_rejects_readiness_before_work() {
    for (kind, key) in [
        (RuntimeKind::PyPy, "HUNIN_PYTHON"),
        (RuntimeKind::CPython, "HUNIN_PYPY"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let workload = dir.path().join("work.py");
        fs::write(&workload, "open('entered', 'x').close()").unwrap();
        let prepared = prepare(kind, &selected(key), &workload, dir.path()).unwrap();
        let mut process = PreparedProcess::spawn(&prepared.launch).unwrap();
        let error = process.await_ready(Duration::from_secs(10)).unwrap_err();
        assert!(error.to_string().contains("expected "), "{error}");
        assert!(!dir.path().join("entered").exists());
    }
}
