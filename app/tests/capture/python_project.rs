use hunin_app::{BeginCapture, CapturePlan};
use hunin_core::{control::Controller, project::Project};
use hunin_runtimes::RuntimeKind;
use serde_json::json;
use std::{fs, path::PathBuf, process::Command, time::Duration};

#[test]
#[ignore = "requires selected HUNIN_PYTHON with venv"]
fn python_project_preserves_imports_interpreter_arguments_and_working_directory() {
    project_entries(RuntimeKind::CPython, "HUNIN_PYTHON");
}

#[test]
#[ignore = "requires selected HUNIN_PYPY with venv"]
fn pypy_project_preserves_imports_interpreter_arguments_and_working_directory() {
    project_entries(RuntimeKind::PyPy, "HUNIN_PYPY");
}

fn project_entries(runtime: RuntimeKind, variable: &str) {
    let python = std::env::var_os(variable).unwrap();
    let area = tempfile::tempdir().unwrap();
    let root = area.path().canonicalize().unwrap();
    let venv = root.join("venv");
    assert!(
        Command::new(python)
            .args(["-m", "venv", "--without-pip"])
            .arg(&venv)
            .status()
            .unwrap()
            .success()
    );
    let interpreter = venv.join(if cfg!(windows) {
        "Scripts/python.exe"
    } else {
        "bin/python"
    });
    let scripts = root.join("scripts");
    fs::create_dir(&scripts).unwrap();
    fs::write(root.join("input.txt"), "real input").unwrap();
    fs::write(
        scripts.join("adjacent.py"),
        "def normalize(s): return s.upper()\n",
    )
    .unwrap();
    let prepared = scripts.join("prepared.py");
    fs::write(
        &prepared,
        "from adjacent import normalize\ndef run(): return normalize('prepared')\n",
    )
    .unwrap();
    let script = scripts.join("existing.py");
    fs::write(
        &script,
        r#"from adjacent import normalize
import sys
from pathlib import Path
if __name__ == "__main__":
    assert sys.prefix != sys.base_prefix
    assert Path(sys.argv[0]).samefile(__file__)
    Path(sys.argv[2]).write_text(normalize(Path(sys.argv[1]).read_text()))
    sys.exit(0)
"#,
    )
    .unwrap();
    let project = Project::create(&root, "p").unwrap();
    let i = project
        .create_investigation("i", "two project entries", json!({}))
        .unwrap();
    let plan = |id: &str, workload: PathBuf, python_script| CapturePlan {
        request: Controller::new(project.clone())
            .request_key(&if id == "script" { "b" } else { "a" }.repeat(32))
            .unwrap(),
        run: project.create_run(&i, id, json!({})).unwrap(),
        target: hunin_app::CaptureTarget::Runtime(hunin_app::RuntimeCapturePlan {
            python_script,
            runtime,
            executable: interpreter.clone(),
            workload,
            conditions: json!({}),
            environment: Default::default(),
            read_paths: vec![],
            write_paths: vec![],
            xdebug_extension: None,
        }),
    };
    let BeginCapture::Started(mut capture) =
        hunin_app::begin(project.clone(), plan("prepared", prepared, None)).unwrap()
    else {
        panic!("fresh prepared entry")
    };
    capture.release().unwrap();
    let report = capture.finish(Duration::from_secs(15)).unwrap();
    assert_eq!(
        report.application["output"], "PREPARED",
        "{:?}",
        report.application
    );
    let args = vec!["input.txt".into(), "result.txt".into()];
    let BeginCapture::Started(mut capture) = hunin_app::begin(
        project.clone(),
        plan("script", script.clone(), Some((root.clone(), args))),
    )
    .unwrap() else {
        panic!("fresh script entry")
    };
    capture.release().unwrap();
    let report = capture.finish(Duration::from_secs(15)).unwrap();
    assert!(
        report.application_success && report.collection_complete,
        "{:?}",
        report.application
    );
    assert_eq!(
        fs::read_to_string(root.join("result.txt")).unwrap(),
        "REAL INPUT"
    );
    assert!(
        hunin_app::begin(
            project.clone(),
            plan("script", script, Some((root.clone(), vec![])))
        )
        .is_err()
    );
}
