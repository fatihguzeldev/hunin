use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

use hunin_core::execution::PreparedLaunch;

use super::{BuildCache, PreparedRuntime, RuntimeKind, go, java};
use crate::{Error, Result, clr};

pub fn prepare(
    kind: RuntimeKind,
    executable: &Path,
    workload: &Path,
    area: &Path,
) -> Result<PreparedRuntime> {
    prepare_with_cache(kind, executable, workload, area, None)
}

pub fn prepare_with_cache(
    kind: RuntimeKind,
    executable: &Path,
    workload: &Path,
    area: &Path,
    cache: Option<&BuildCache>,
) -> Result<PreparedRuntime> {
    if kind == RuntimeKind::CoreCLR {
        return clr::prepare_with_cache(executable, workload, area, cache);
    }
    if ![executable, workload, area].iter().all(|p| p.is_absolute()) {
        return Err(Error("prepared runtime paths must be absolute".into()));
    }
    if !fs::symlink_metadata(area)
        .map_err(|e| Error(e.to_string()))?
        .file_type()
        .is_dir()
    {
        return Err(Error(
            "prepared area must be an owned directory, not a symlink".into(),
        ));
    }
    let area = fs::canonicalize(area).map_err(|e| Error(e.to_string()))?;
    // python locates pyvenv.cfg relative to the invoked executable, including a venv symlink.
    let executable = if matches!(kind, RuntimeKind::CPython | RuntimeKind::PyPy) {
        executable.to_path_buf()
    } else {
        fs::canonicalize(executable).map_err(|e| Error(e.to_string()))?
    };
    let workload = fs::canonicalize(workload).map_err(|e| Error(e.to_string()))?;
    if [area.as_path(), workload.as_path()]
        .iter()
        .any(|path| path.to_str().is_none())
    {
        return Err(Error("prepared helper paths must be UTF-8".into()));
    }
    let (name, helper) = match kind {
        RuntimeKind::Node | RuntimeKind::Deno | RuntimeKind::Bun => {
            ("inspector.cjs", crate::helpers::INSPECTOR)
        }
        RuntimeKind::CPython | RuntimeKind::PyPy => ("cprofile.py", crate::helpers::PYTHON),
        RuntimeKind::CRuby => ("tracepoint.rb", crate::helpers::RUBY),
        RuntimeKind::HotSpot => ("HuninJfr.java", crate::helpers::JFR),
        RuntimeKind::Go => ("hunin.go", crate::helpers::GO),
        RuntimeKind::PHP => {
            return Err(Error(
                "PHP preparation requires an explicit Xdebug extension path; use php::prepare"
                    .into(),
            ));
        }
        RuntimeKind::CoreCLR => {
            return Err(Error(
                "CoreCLR preparation must use its diagnostic bootstrap".into(),
            ));
        }
    };
    let helper_path = area.join(name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&helper_path)
        .map_err(|e| Error(e.to_string()))?;
    file.write_all(helper.as_bytes())
        .map_err(|e| Error(e.to_string()))?;
    let profile_path = area.join(if kind == RuntimeKind::Go {
        "runtime-profile.pprof"
    } else {
        "runtime-profile.json"
    });
    let report_path = area.join("runtime-report.json");
    if profile_path.exists() || report_path.exists() {
        return Err(Error("prepared output paths already exist".into()));
    }
    let mut args = vec![];
    if kind == RuntimeKind::Deno {
        if [area.as_path(), workload.parent().unwrap()]
            .iter()
            .any(|path| path.to_string_lossy().contains(','))
        {
            return Err(Error(
                "Deno permission paths containing commas need a separately encoded grant".into(),
            ));
        }
        args.extend([
            "run".into(),
            "--allow-sys=inspector".into(),
            "--allow-env=HUNIN_FINALIZE_GATE,HUNIN_SCRIPT_SOURCES,HUNIN_CONTROL_TOKEN,HUNIN_CONTROL_PROTOCOL".into(),
            format!(
                "--allow-read={},{}",
                area.display(),
                workload.parent().unwrap().display()
            ),
            format!("--allow-write={}", area.display()),
        ]);
    }
    let mut artifact_lease = None;
    let mut cache_status = None;
    let mut compiled_source_sha256 = None;
    let program = match kind {
        RuntimeKind::Go => {
            let (output, lease, status, digest) =
                go::prepare(&executable, &helper_path, &workload, &area, cache)?;
            artifact_lease = lease;
            cache_status = Some(status);
            compiled_source_sha256 = Some(digest);
            args.extend([
                profile_path.to_string_lossy().into_owned(),
                report_path.to_string_lossy().into_owned(),
            ]);
            output
        }
        RuntimeKind::HotSpot => {
            let (java_args, status, digest) = java::prepare(
                &executable,
                &helper_path,
                &workload,
                &area,
                &profile_path,
                &report_path,
                cache,
            )?;
            args = java_args;
            cache_status = Some(status);
            compiled_source_sha256 = Some(digest);
            executable
        }
        _ => {
            args.extend(
                [&helper_path, &workload, &profile_path, &report_path]
                    .map(|p| p.to_string_lossy().into_owned()),
            );
            executable
        }
    };
    let mut environment = BTreeMap::from([
        ("HUNIN_CONTROL_PROTOCOL".into(), "nonce-start-lines".into()),
        ("TMPDIR".into(), area.to_string_lossy().into_owned()),
        ("TEMP".into(), area.to_string_lossy().into_owned()),
        ("TMP".into(), area.to_string_lossy().into_owned()),
    ]);
    match kind {
        RuntimeKind::CPython | RuntimeKind::PyPy => {
            environment.insert("PYTHONDONTWRITEBYTECODE".into(), "1".into());
            environment.insert(
                "HUNIN_PYTHON_IMPLEMENTATION".into(),
                kind.python_name().into(),
            );
        }
        RuntimeKind::Deno => {
            let cache = area.join("deno-cache");
            fs::create_dir(&cache).map_err(|e| Error(e.to_string()))?;
            environment.insert("DENO_DIR".into(), cache.to_string_lossy().into_owned());
        }
        RuntimeKind::Bun => {
            let cache = area.join("bun-cache");
            fs::create_dir(&cache).map_err(|e| Error(e.to_string()))?;
            environment.insert(
                "BUN_RUNTIME_TRANSPILER_CACHE_PATH".into(),
                cache.to_string_lossy().into_owned(),
            );
        }
        _ => {}
    }
    Ok(PreparedRuntime {
        sdk_output: false,
        artifact_lease,
        cache_status,
        compiled_source_sha256,
        launch: PreparedLaunch {
            program,
            args,
            directory: area.to_path_buf(),
            environment,
            stdout_limit: 64 * 1024,
        },
        profile_path,
        report_path,
        kind,
    })
}
