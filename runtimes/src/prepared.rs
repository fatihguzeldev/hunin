use crate::artifact::bounded_file;
use crate::{
    Error, Extraction, Limits, Result, clr, jfr, php, pprof, python, record, ruby, schema, v8,
};
use hunin_core::{
    execution::PreparedLaunch,
    project::TargetRef,
    records::{Clock, FieldType, RecordSchema, SourceDefinition},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

mod go;
mod java;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeKind {
    Node,
    Deno,
    Bun,
    #[serde(alias = "python")]
    CPython,
    PyPy,
    #[serde(alias = "ruby")]
    CRuby,
    #[serde(alias = "java")]
    HotSpot,
    Go,
    PHP,
    #[serde(alias = "csharp")]
    CoreCLR,
}

#[derive(Debug)]
pub struct PreparedRuntime {
    pub launch: PreparedLaunch,
    pub profile_path: PathBuf,
    pub report_path: PathBuf,
    pub kind: RuntimeKind,
}

/// Reuse compiler outputs only within one project session. Drop ends reuse.
#[derive(Default)]
pub struct BuildCache {
    go: std::sync::OnceLock<Option<tempfile::TempDir>>,
    jfr: std::sync::Mutex<Option<java::JfrHelper>>,
}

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
        return clr::prepare(executable, workload, area);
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
    // Python locates pyvenv.cfg relative to the invoked executable, including a venv symlink.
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
            "--allow-env=HUNIN_FINALIZE_GATE,HUNIN_SCRIPT_SOURCES,HUNIN_CONTROL_TOKEN".into(),
            format!(
                "--allow-read={},{}",
                area.display(),
                workload.parent().unwrap().display()
            ),
            format!("--allow-write={}", area.display()),
        ]);
    }
    let program = match kind {
        RuntimeKind::Go => {
            let output = go::prepare(&executable, &helper_path, &workload, &area, cache)?;
            args.extend([
                profile_path.to_string_lossy().into_owned(),
                report_path.to_string_lossy().into_owned(),
            ]);
            output
        }
        RuntimeKind::HotSpot => {
            args = java::prepare(
                &executable,
                &helper_path,
                &workload,
                &area,
                &profile_path,
                &report_path,
                cache,
            )?;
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
        ("HUNIN_CONTROL_PROTOCOL".into(), "nonce-lines-v1".into()),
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

impl RuntimeKind {
    fn python_name(self) -> &'static str {
        match self {
            Self::CPython => "cpython",
            Self::PyPy => "pypy",
            _ => unreachable!(),
        }
    }
}

impl PreparedRuntime {
    /// grants only the caller's explicit target environment and filesystem paths.
    pub fn configure(
        &mut self,
        environment: &BTreeMap<String, String>,
        read_paths: &[PathBuf],
        write_paths: &[PathBuf],
    ) -> Result<()> {
        let same_key = |left: &str, right: &str| {
            if cfg!(windows) {
                left.eq_ignore_ascii_case(right)
            } else {
                left == right
            }
        };
        for (key, value) in environment {
            if [
                "HUNIN_FINALIZE_GATE",
                "HUNIN_CONTROL_PROTOCOL",
                "HUNIN_CONTROL_TOKEN",
            ]
            .iter()
            .any(|owned| key.eq_ignore_ascii_case(owned))
            {
                return Err(Error(
                    "control environment is owned by the prepared process lifecycle".into(),
                ));
            }
            if self
                .launch
                .environment
                .iter()
                .any(|(owned, current)| same_key(owned, key) && current != value)
            {
                return Err(Error(format!(
                    "prepared environment {key} is owned by its collector"
                )));
            }
        }
        if environment.iter().any(|(key, value)| {
            key.is_empty()
                || key.contains(['=', '\0'])
                || (self.kind == RuntimeKind::Deno && key.contains(','))
                || value.contains('\0')
        }) {
            return Err(Error("invalid prepared environment key/value".into()));
        }
        let mut reads = vec![];
        let mut writes = vec![];
        for (paths, grants) in [(read_paths, &mut reads), (write_paths, &mut writes)] {
            for path in paths {
                if !path.is_absolute() {
                    return Err(Error("prepared filesystem grants must be absolute".into()));
                }
                if self.kind == RuntimeKind::Deno {
                    let lexical = path
                        .to_str()
                        .ok_or_else(|| Error("prepared permission path is not UTF-8".into()))?;
                    if lexical.contains(',') {
                        return Err(Error("Deno permission paths containing commas need a separately encoded grant".into()));
                    }
                    grants.push(lexical.to_string());
                }
                let path = fs::canonicalize(path).map_err(|e| Error(e.to_string()))?;
                let text = path
                    .to_str()
                    .ok_or_else(|| Error("prepared permission path is not UTF-8".into()))?;
                if self.kind == RuntimeKind::Deno && text.contains(',') {
                    return Err(Error(
                        "Deno permission paths containing commas need a separately encoded grant"
                            .into(),
                    ));
                }
                grants.push(text.to_string());
            }
        }
        if self.kind == RuntimeKind::Deno {
            let mut args = self.launch.args.clone();
            for (prefix, additional) in [
                (
                    "--allow-env=",
                    environment.keys().cloned().collect::<Vec<_>>(),
                ),
                ("--allow-read=", reads),
                ("--allow-write=", writes),
            ] {
                let arg = args
                    .iter_mut()
                    .find(|arg| arg.starts_with(prefix))
                    .ok_or_else(|| Error("missing prepared Deno permission declaration".into()))?;
                let mut all = arg[prefix.len()..]
                    .split(',')
                    .map(str::to_string)
                    .collect::<Vec<_>>();
                all.extend(additional);
                all.sort();
                all.dedup();
                *arg = format!("{prefix}{}", all.join(","));
            }
            self.launch.args = args;
        }
        if self.kind == RuntimeKind::Node
            && !self.observes_requests()
            && environment
                .get("HUNIN_HTTP_REQUESTS")
                .is_some_and(|v| v == "1")
        {
            for (name, source) in [
                (
                    "requests.cjs",
                    include_bytes!("../helpers/requests.cjs").as_slice(),
                ),
                (
                    "callsite.cjs",
                    include_bytes!("../helpers/callsite.cjs").as_slice(),
                ),
            ] {
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(self.report_path.with_file_name(name))
                    .and_then(|mut file| file.write_all(source))
                    .map_err(|e| Error(e.to_string()))?;
            }
        }
        self.launch.environment.extend(environment.clone());
        Ok(())
    }
    fn sdk_output(&self) -> bool {
        self.launch
            .environment
            .get("HUNIN_SDK_V1")
            .is_some_and(|v| v == "1")
    }

    fn observes_requests(&self) -> bool {
        self.launch
            .environment
            .get("HUNIN_HTTP_REQUESTS")
            .is_some_and(|v| v == "1")
    }

    pub fn schemas(&self) -> Vec<RecordSchema> {
        self.kind
            .schemas(self.observes_requests(), self.sdk_output())
    }
}

impl RuntimeKind {
    pub fn schemas(self, requests: bool, sdk: bool) -> Vec<RecordSchema> {
        let mut schemas = match self {
            RuntimeKind::Node | RuntimeKind::Deno | RuntimeKind::Bun => v8::schemas(),
            RuntimeKind::CPython | RuntimeKind::PyPy => python::schemas(),
            RuntimeKind::CRuby => ruby::schemas(),
            RuntimeKind::HotSpot => jfr::schemas(),
            RuntimeKind::Go => pprof::schemas(),
            RuntimeKind::PHP => php::schemas(),
            RuntimeKind::CoreCLR => clr::schemas(),
        };
        if self == RuntimeKind::Node && requests {
            schemas.push(schema(
                "node.http.request",
                "incoming http request and client dispatches in its async context",
                &[
                    (
                        "id",
                        FieldType::Unsigned,
                        None,
                        "capture-local request sequence number",
                    ),
                    ("method", FieldType::String, None, "http method"),
                    (
                        "route",
                        FieldType::Nullable(Box::new(FieldType::String)),
                        None,
                        "route template when available",
                    ),
                    (
                        "status",
                        FieldType::Nullable(Box::new(FieldType::Unsigned)),
                        None,
                        "completed response status",
                    ),
                    (
                        "elapsed_ms",
                        FieldType::Float,
                        Some("milliseconds"),
                        "server entry to finish, close or end of observation",
                    ),
                    (
                        "complete",
                        FieldType::Boolean,
                        None,
                        "response emitted finish",
                    ),
                    (
                        "calls",
                        FieldType::Array,
                        None,
                        "client calls with request-relative offsets, observed completions, direct continuations and workload sites",
                    ),
                    (
                        "client_time",
                        FieldType::Object,
                        None,
                        "union and overlap of retained client intervals with observed ends, in milliseconds",
                    ),
                    ("pg", FieldType::Unsigned, None, "pg client query calls"),
                    (
                        "redis",
                        FieldType::Unsigned,
                        None,
                        "ioredis command dispatches",
                    ),
                    (
                        "dropped_calls",
                        FieldType::Unsigned,
                        None,
                        "call details omitted by the observer",
                    ),
                ],
            ));
        }
        if sdk {
            schemas.push(crate::sdk::event_schema());
        }
        schemas.push(schema(
            "prepared.report",
            "prepared application outcome and actual runtime identity",
            &[(
                "outcome",
                FieldType::String,
                None,
                "application completion distinct from collection success",
            )],
        ));
        schemas
    }
}
impl PreparedRuntime {
    pub fn clocks(&self) -> Vec<Clock> {
        match self.kind {
            RuntimeKind::Node | RuntimeKind::Deno | RuntimeKind::Bun => v8::clocks(),
            RuntimeKind::CPython | RuntimeKind::PyPy => vec![],
            RuntimeKind::CRuby => ruby::clocks(),
            RuntimeKind::HotSpot => jfr::clocks(),
            RuntimeKind::Go => vec![],
            RuntimeKind::PHP => vec![],
            RuntimeKind::CoreCLR => clr::clocks(),
        }
    }

    pub fn definition(&self, id: &str, target: &TargetRef) -> SourceDefinition {
        let (scope, interpretation) = match self.kind {
            RuntimeKind::CPython | RuntimeKind::PyPy => {
                (python::THREAD_SCOPE, "python-cprofile-v2")
            }
            _ => (
                "prepared process bootstrap; additional threads/isolates require explicit coverage",
                "runtime-extractor-v1",
            ),
        };
        SourceDefinition {
            id: id.into(),
            target: Some(target.clone()),
            schemas: self.schemas(),
            clocks: self.clocks(),
            interpretation: interpretation.into(),
            metadata: json!({"runtime_kind":format!("{:?}", self.kind),
                "selected_executable": self.launch.program, "scope":scope}),
        }
    }

    pub fn extract(&self, subject: &str, limits: Limits) -> Result<Extraction> {
        let bytes = bounded_file(&self.profile_path, limits.max_input_bytes)?;
        let report_bytes = bounded_file(&self.report_path, limits.max_input_bytes)?;
        let mut report: Value =
            serde_json::from_slice(&report_bytes).map_err(|e| Error(e.to_string()))?;
        if !report["outcome"].is_string() {
            return Err(Error("prepared report has no application outcome".into()));
        }
        let mut extraction = match self.kind {
            RuntimeKind::Node | RuntimeKind::Deno | RuntimeKind::Bun => {
                let runtime = &report["runtime"];
                let matches = match self.kind {
                    RuntimeKind::Node => {
                        runtime["node"].is_string()
                            && runtime["deno"].is_null()
                            && runtime["bun"].is_null()
                    }
                    RuntimeKind::Deno => runtime["deno"].is_string(),
                    RuntimeKind::Bun => runtime["bun"].is_string(),
                    _ => unreachable!(),
                };
                if !matches {
                    return Err(Error(
                        "actual runtime does not match requested support".into(),
                    ));
                }
                v8::extract(&bytes, subject, limits)?
            }
            RuntimeKind::CPython | RuntimeKind::PyPy => {
                let extracted = python::extract(&bytes, subject, limits)?;
                let profile = extracted
                    .records
                    .iter()
                    .find(|r| r.id == "profile")
                    .unwrap();
                if python::profile_metadata(profile)?["runtime"] != self.kind.python_name() {
                    return Err(Error(
                        "actual python implementation differs from request".into(),
                    ));
                }
                extracted
            }
            RuntimeKind::CRuby => ruby::extract(&bytes, subject, limits)?,
            RuntimeKind::HotSpot => jfr::extract(&bytes, subject, limits)?,
            RuntimeKind::Go => pprof::extract(&bytes, subject, limits)?,
            RuntimeKind::PHP => php::extract(&bytes, subject, limits)?,
            RuntimeKind::CoreCLR => clr::extract(&bytes, subject, limits)?,
        };
        extraction.schemas = self.schemas();
        if self.kind == RuntimeKind::Node
            && self.observes_requests()
            && let Some(http) = report.get_mut("http").and_then(Value::as_object_mut)
        {
            let rows = http
                .remove("requests")
                .ok_or_else(|| Error("missing http observations".into()))?;
            let Value::Array(rows) = rows else {
                return Err(Error("invalid http observations".into()));
            };
            http.insert("retained_requests".into(), json!(rows.len()));
            for row in rows {
                let id = row["id"]
                    .as_u64()
                    .ok_or_else(|| Error("missing http request id".into()))?;
                let mut entry = record(format!("http:{id}"), "node.http.request", subject, row);
                entry.operation = Some(entry.id.clone());
                extraction.push(entry)?;
            }
        }
        if self.sdk_output() {
            crate::sdk::project_output(&report_bytes, subject, &mut report, &mut extraction)?;
        }
        extraction.push(record(
            "prepared-report".into(),
            "prepared.report",
            subject,
            report,
        ))?;
        Ok(extraction)
    }
}
