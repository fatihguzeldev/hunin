use crate::{
    Error, Extraction, Limits, Result, clr, jfr, php, pprof, python, record, ruby, schema, v8,
};
use hunin_core::{
    execution::PreparedLaunch,
    project::TargetRef,
    records::{Clock, FieldType, RecordSchema, SourceDefinition},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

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
    jfr: std::sync::Mutex<Option<JfrHelper>>,
}

impl BuildCache {
    fn go_cache(&self) -> Option<&Path> {
        let dir = self
            .go
            .get_or_init(|| {
                let mut builder = tempfile::Builder::new();
                builder.prefix("hunin-go-");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    builder.permissions(fs::Permissions::from_mode(0o700));
                }
                builder.tempdir().ok()
            })
            .as_ref()?;
        fs::symlink_metadata(dir.path())
            .ok()?
            .is_dir()
            .then_some(dir.path())
    }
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
    let program = if kind == RuntimeKind::Go {
        let source_name = workload.to_string_lossy();
        if source_name.contains(['\n', '\r']) {
            return Err(Error("Go source path contains a newline".into()));
        }
        let source = area.join("workload.go");
        let bytes = bounded_file(&workload, 4 * 1024 * 1024)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&source)
            .map_err(|e| Error(e.to_string()))?;
        writeln!(file, "//line {source_name}:1").map_err(|e| Error(e.to_string()))?;
        file.write_all(&bytes).map_err(|e| Error(e.to_string()))?;
        let output = area.join(if cfg!(windows) {
            "hunin-go.exe"
        } else {
            "hunin-go"
        });
        compile_go(&executable, &helper_path, &source, &output, &area, cache)?;
        args.extend([
            profile_path.to_string_lossy().into_owned(),
            report_path.to_string_lossy().into_owned(),
        ]);
        output
    } else if kind == RuntimeKind::HotSpot {
        if area.to_string_lossy().contains(',') {
            return Err(Error("JFR repository path cannot contain a comma".into()));
        }
        let compiler = executable.with_file_name(if cfg!(windows) { "javac.exe" } else { "javac" });
        let source_bytes = bounded_file(&workload, 4 * 1024 * 1024)?;
        let source_area = area.join("java-source");
        fs::create_dir(&source_area).map_err(|e| Error(e.to_string()))?;
        let snapshot = source_area.join(
            workload
                .file_name()
                .ok_or_else(|| Error("Java source filename missing".into()))?,
        );
        let mut source = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&snapshot)
            .map_err(|e| Error(e.to_string()))?;
        source
            .write_all(&source_bytes)
            .map_err(|e| Error(e.to_string()))?;
        source.sync_all().map_err(|e| Error(e.to_string()))?;
        compile_java(&compiler, &helper_path, &snapshot, &area, cache)?;
        let manifest = area.join("class-bindings.txt");
        let mut bindings = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&manifest)
            .map_err(|e| Error(e.to_string()))?;
        writeln!(bindings, "source {:x}", Sha256::digest(&source_bytes))
            .map_err(|e| Error(e.to_string()))?;
        for entry in fs::read_dir(&area).map_err(|e| Error(e.to_string()))? {
            let path = entry.map_err(|e| Error(e.to_string()))?.path();
            if path.extension().is_some_and(|ext| ext == "class") {
                let name = path
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .filter(|name| !name.chars().any(char::is_whitespace))
                    .ok_or_else(|| Error("invalid Java class manifest name".into()))?;
                writeln!(
                    bindings,
                    "class {name} {:x}",
                    Sha256::digest(bounded_file(&path, 1024 * 1024)?)
                )
                .map_err(|e| Error(e.to_string()))?;
            }
        }
        bindings.sync_all().map_err(|e| Error(e.to_string()))?;
        let class = workload
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| Error("invalid prepared Java class name".into()))?;
        if class.is_empty()
            || !class
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        {
            return Err(Error("invalid prepared Java class name".into()));
        }
        let repository = area.join("jfr-repository");
        fs::create_dir(&repository).map_err(|e| Error(e.to_string()))?;
        args.extend([
            "-XX:-UsePerfData".into(),
            format!("-Djava.io.tmpdir={}", area.display()),
            format!(
                "-XX:FlightRecorderOptions=repository={}",
                repository.display()
            ),
            "-cp".into(),
            area.to_string_lossy().into_owned(),
            "HuninJfr".into(),
            class.into(),
            workload.to_string_lossy().into_owned(),
            area.join("recording.jfr").to_string_lossy().into_owned(),
            profile_path.to_string_lossy().into_owned(),
            report_path.to_string_lossy().into_owned(),
            manifest.to_string_lossy().into_owned(),
        ]);
        executable.clone()
    } else {
        args.extend(
            [&helper_path, &workload, &profile_path, &report_path]
                .map(|p| p.to_string_lossy().into_owned()),
        );
        executable.clone()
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

#[derive(Clone, Debug, PartialEq)]
struct Jdk {
    compiler: PathBuf,
    digest: [u8; 32],
    module_size: u64,
    module_modified: std::time::SystemTime,
}

impl Jdk {
    fn identify(compiler: &Path) -> Option<Self> {
        if [
            "CLASSPATH",
            "JDK_JAVAC_OPTIONS",
            "JDK_JAVA_OPTIONS",
            "JAVA_TOOL_OPTIONS",
            "_JAVA_OPTIONS",
        ]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()))
        {
            return None;
        }
        Self::installed(compiler)
    }

    fn installed(compiler: &Path) -> Option<Self> {
        let home = compiler.parent()?.parent()?;
        // The JDK release identifies the build. Check large module images by stamp within the session.
        let modules = fs::metadata(home.join("lib/modules")).ok()?;
        if !modules.is_file() {
            return None;
        }
        let mut hash = Sha256::new();
        for file in [compiler, &home.join("release")] {
            hash.update(Sha256::digest(bounded_file(file, 4 * 1024 * 1024).ok()?));
        }
        Some(Self {
            compiler: compiler.to_owned(),
            digest: hash.finalize().into(),
            module_size: modules.len(),
            module_modified: modules.modified().ok()?,
        })
    }
}

struct JfrHelper {
    jdk: Jdk,
    classes: BTreeMap<PathBuf, Vec<u8>>,
}

fn compile_java(
    compiler: &Path,
    helper: &Path,
    workload: &Path,
    area: &Path,
    cache: Option<&BuildCache>,
) -> Result<()> {
    let one_shot = || javac(compiler, &[helper, workload], area);
    let Some(cache) = cache else {
        return one_shot();
    };
    let Some(jdk) = Jdk::identify(compiler) else {
        return one_shot();
    };
    // Only the embedded helper and fixed compiler options survive across workloads.
    let mut entry = cache
        .jfr
        .lock()
        .map_err(|_| Error("JFR helper cache poisoned".into()))?;
    if entry.as_ref().is_none_or(|h| h.jdk != jdk) {
        let output = area.join("jfr-helper");
        fs::create_dir(&output).map_err(|e| Error(e.to_string()))?;
        javac(compiler, &[helper], &output)?;
        let mut classes = BTreeMap::new();
        for file in fs::read_dir(&output).map_err(|e| Error(e.to_string()))? {
            let file = file.map_err(|e| Error(e.to_string()))?;
            let name = PathBuf::from(file.file_name());
            if name.extension().is_some_and(|ext| ext == "class") {
                if classes.len() >= 16 {
                    return Err(Error("unexpected JFR helper class count".into()));
                }
                classes.insert(name, bounded_file(&file.path(), 1024 * 1024)?);
            }
        }
        if !classes.contains_key(Path::new("HuninJfr.class"))
            || Jdk::identify(compiler).as_ref() != Some(&jdk)
        {
            return Err(Error("JFR helper build changed during preparation".into()));
        }
        *entry = Some(JfrHelper {
            jdk: jdk.clone(),
            classes,
        });
    }
    let classes = entry.as_ref().unwrap().classes.clone();
    drop(entry);
    for (name, bytes) in &classes {
        fs::File::create_new(area.join(name))
            .and_then(|mut file| file.write_all(bytes))
            .map_err(|e| Error(e.to_string()))?;
    }
    javac(compiler, &[workload], area)?;
    if Jdk::identify(compiler).as_ref() != Some(&jdk) {
        return Err(Error("JDK changed during workload preparation".into()));
    }
    for (name, bytes) in classes {
        if bounded_file(&area.join(name), 1024 * 1024)? != bytes {
            return Err(Error("workload replaced a JFR helper class".into()));
        }
    }
    Ok(())
}

fn javac(compiler: &Path, sources: &[&Path], area: &Path) -> Result<()> {
    let mut command = std::process::Command::new(compiler);
    command
        .args(["-g", "-proc:none", "-d"])
        .arg(area)
        .args(sources)
        .current_dir(area);
    let output = hunin_platforms::tools::run(
        &mut command,
        area,
        std::time::Duration::from_secs(30),
        64 * 1024,
    )
    .map_err(|e| Error(e.to_string()))?;
    hunin_platforms::tools::require_success(output)
        .map_err(|e| Error(format!("javac preparation failed: {e}")))?;
    Ok(())
}

pub(crate) fn bounded_file(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    if !fs::symlink_metadata(path)
        .map_err(|e| Error(e.to_string()))?
        .file_type()
        .is_file()
    {
        return Err(Error(
            "runtime output must be a regular file, not a symlink".into(),
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path).map_err(|e| Error(e.to_string()))?;
    if !file.metadata().map_err(|e| Error(e.to_string()))?.is_file() {
        return Err(Error("runtime output is not a regular file".into()));
    }
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Error(e.to_string()))?;
    if bytes.len() > limit {
        return Err(Error("runtime output byte budget exceeded".into()));
    }
    Ok(bytes)
}

fn compile_go(
    compiler: &Path,
    helper: &Path,
    workload: &Path,
    output: &Path,
    area: &Path,
    cache: Option<&BuildCache>,
) -> Result<()> {
    // Go owns the content keys, concurrent writers and trimming. Never share modules or scratch.
    let local = area.join("go-cache");
    let build_cache = match cache.and_then(BuildCache::go_cache) {
        Some(path) => path,
        None => {
            fs::create_dir(&local).map_err(|e| Error(e.to_string()))?;
            &local
        }
    };
    for name in ["go-mod-cache", "go-tmp"] {
        fs::create_dir(area.join(name)).map_err(|e| Error(e.to_string()))?;
    }
    let mut command = std::process::Command::new(compiler);
    command
        .args(["build", "-o"])
        .arg(output)
        .arg(helper)
        .arg(workload)
        .env("GOCACHE", build_cache)
        .env("GOMODCACHE", area.join("go-mod-cache"))
        .env("GOTMPDIR", area.join("go-tmp"))
        .env("GOENV", "off")
        .env("GOTOOLCHAIN", "local")
        .env("GO111MODULE", "off")
        .current_dir(area);
    let output = hunin_platforms::tools::run(
        &mut command,
        area,
        std::time::Duration::from_secs(60),
        64 * 1024,
    )
    .map_err(|e| Error(e.to_string()))?;
    hunin_platforms::tools::require_success(output)
        .map_err(|e| Error(format!("Go preparation failed: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jfr_helper_key_tracks_the_selected_jdk_installation() {
        let home = tempfile::tempdir().unwrap();
        let compiler = home.path().join("bin/javac");
        let release = home.path().join("release");
        let modules = home.path().join("lib/modules");
        fs::create_dir(home.path().join("bin")).unwrap();
        fs::create_dir(home.path().join("lib")).unwrap();
        fs::write(&compiler, "version a").unwrap();
        fs::write(&release, "version a").unwrap();
        assert!(Jdk::installed(&compiler).is_none());
        fs::write(&modules, "image").unwrap();
        for file in [compiler.as_path(), &release, &modules] {
            let before = Jdk::installed(&compiler).unwrap();
            fs::write(file, "version b").unwrap();
            assert_ne!(before, Jdk::installed(&compiler).unwrap());
        }
    }

    #[test]
    fn go_builds_share_a_directory_only_for_the_session() {
        let first = BuildCache::default();
        let second = BuildCache::default();
        let path = first.go_cache().unwrap().to_owned();
        std::thread::scope(|s| {
            s.spawn(|| assert_eq!(first.go_cache().unwrap(), path));
        });
        let other = second.go_cache().unwrap();
        assert_ne!(other, path);
        drop(first);
        assert!(!path.exists());
        assert!(other.is_dir());
        fs::remove_dir(other).unwrap();
        assert!(second.go_cache().is_none());
    }
}
