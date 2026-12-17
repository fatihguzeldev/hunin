//! One bounded, end-of-work batch. Only explicit SDK launches interpret this format.
use crate::{Error, Extraction, Limits, Result, prepared::bounded_file, record, schema};
use hunin_core::{
    execution::PreparedLaunch,
    project::TargetRef,
    records::{FieldType, RecordSchema, SourceDefinition},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Node,
    Bun,
    Deno,
    Python,
    Pypy,
    Ruby,
    Php,
    Executable,
    Java,
    Dotnet,
}

mod delivery;
pub use delivery::Delivery;
pub mod exact;
pub mod monitor;
pub mod wall;

#[derive(Clone, Copy)]
pub enum Observation {
    Metrics,
    Wall,
    Monitor,
}

pub struct Probe {
    observation: Observation,
    pub launch: PreparedLaunch,
    pub report: PathBuf,
    runtime: Runtime,
}

fn as_string(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| Error("SDK paths must be UTF-8".into()))
}

fn write(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    fs::File::create_new(path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| Error(e.to_string()))
}

pub fn bundle(language: &str) -> Result<&'static [(&'static str, &'static str)]> {
    let files: &[(&str, &str)] = match language {
        "browser" => &[
            (
                "probe.html",
                concat!(
                    "<!doctype html><meta charset=utf-8><script type=module>\n",
                    include_str!("../sdk/hunin.mjs"),
                    include_str!("../sdk/probe.mjs"),
                    include_str!("../sdk/browser.mjs"),
                    "</script>\n"
                ),
            ),
            ("hunin.mjs", include_str!("../sdk/hunin.mjs")),
            ("hunin.d.mts", include_str!("../sdk/hunin.d.mts")),
        ],
        "typescript" => &[
            ("hunin.mjs", include_str!("../sdk/hunin.mjs")),
            ("hunin.d.mts", include_str!("../sdk/hunin.d.mts")),
            ("probe.mts", include_str!("../sdk/probe.mts")),
        ],
        "python" => &[
            ("hunin.py", include_str!("../sdk/hunin.py")),
            ("probe.py", include_str!("../sdk/probe.py")),
        ],
        "javascript" => &[
            ("hunin.mjs", include_str!("../sdk/hunin.mjs")),
            ("probe.mjs", include_str!("../sdk/probe.mjs")),
        ],
        "php" => &[
            ("hunin.php", include_str!("../sdk/hunin.php")),
            ("probe.php", include_str!("../sdk/probe.php")),
        ],
        "ruby" => &[
            ("hunin.rb", include_str!("../sdk/hunin.rb")),
            ("probe.rb", include_str!("../sdk/probe.rb")),
        ],
        "go" => &[
            ("hunin.go", include_str!("../sdk/hunin.go")),
            ("probe.go", include_str!("../sdk/probe.go")),
        ],
        "rust" => &[
            ("hunin.rs", include_str!("../sdk/hunin.rs")),
            ("probe.rs", include_str!("../sdk/probe.rs")),
        ],
        "java" => &[
            ("Hunin.java", include_str!("../sdk/Hunin.java")),
            ("Probe.java", include_str!("../sdk/Probe.java")),
        ],
        "csharp" => &[
            ("Hunin.cs", include_str!("../sdk/Hunin.cs")),
            ("Probe.cs", include_str!("../sdk/Probe.cs")),
            ("Probe.csproj", include_str!("../sdk/Probe.csproj")),
        ],
        "c" => &[
            ("hunin.h", include_str!("../sdk/hunin.h")),
            ("probe.c", include_str!("../sdk/probe.c")),
        ],
        "cpp" => &[
            ("hunin.h", include_str!("../sdk/hunin.h")),
            ("probe.cpp", include_str!("../sdk/probe.c")),
        ],
        _ => return Err(Error("unsupported SDK language".into())),
    };
    Ok(files)
}

pub fn scaffold(language: &str, directory: &Path) -> Result<()> {
    let files = bundle(language)?;
    fs::create_dir(directory).map_err(|e| Error(e.to_string()))?;
    for (name, contents) in files {
        write(&directory.join(name), contents)?;
    }
    Ok(())
}

pub fn prepare(runtime: Runtime, executable: &Path, workload: &Path, area: &Path) -> Result<Probe> {
    let report = area.join("sdk.json");
    let script_path = |path: &Path| {
        let value = as_string(path)?;
        // PHP fopen cannot create reports through verbatim Windows paths.
        Ok::<_, Error>(if runtime == Runtime::Php {
            crate::php::php_path(path)
        } else {
            value
        })
    };
    let mut launch = PreparedLaunch {
        program: executable.to_owned(),
        args: vec![],
        directory: area.to_owned(),
        stdout_limit: 64 * 1024,
        environment: [
            ("HUNIN_CONTROL_PROTOCOL".into(), "nonce-lines-v1".into()),
            ("HUNIN_SDK_REPORT".into(), script_path(&report)?),
        ]
        .into(),
    };
    if matches!(runtime, Runtime::Python | Runtime::Pypy | Runtime::Ruby) {
        launch
            .environment
            .insert("HUNIN_STACK_SAMPLING".into(), "0".into());
    }
    if matches!(runtime, Runtime::Python | Runtime::Pypy) {
        launch.environment.insert(
            "HUNIN_PYTHON_IMPLEMENTATION".into(),
            if runtime == Runtime::Pypy { "pypy" } else { "" }.into(),
        );
    }
    if runtime == Runtime::Php {
        launch
            .environment
            .insert("HUNIN_PHP_MONITOR".into(), String::new());
    }
    let args = &mut launch.args;
    match runtime {
        Runtime::Node | Runtime::Bun | Runtime::Deno => {
            write(&area.join("hunin.mjs"), include_str!("../sdk/hunin.mjs"))?;
            write(&area.join("driver.mjs"), include_str!("../sdk/driver.mjs"))?;
            if runtime == Runtime::Deno {
                let root = workload
                    .parent()
                    .ok_or_else(|| Error("probe directory missing".into()))?;
                let read = as_string(root)?;
                let scratch = as_string(area)?;
                if read.contains(',') || scratch.contains(',') {
                    return Err(Error("Deno grants cannot contain commas".into()));
                }
                args.extend([
                    "run".into(),
                    "--no-prompt".into(),
                    "--no-config".into(),
                    "--allow-env=HUNIN_CONTROL_TOKEN,HUNIN_RECORDS".into(),
                    format!("--allow-read={scratch},{read}"),
                    format!("--allow-write={scratch}"),
                ]);
            } else if runtime == Runtime::Node
                && workload
                    .extension()
                    .is_some_and(|e| e == "mts" || e == "ts")
            {
                args.push("--experimental-strip-types".into());
            }
            args.push(as_string(&area.join("driver.mjs"))?);
        }
        Runtime::Python | Runtime::Pypy => {
            write(&area.join("hunin.py"), include_str!("../sdk/hunin.py"))?;
            write(&area.join("driver.py"), include_str!("../sdk/driver.py"))?;
            args.extend(["-B".into(), as_string(&area.join("driver.py"))?]);
        }
        Runtime::Ruby | Runtime::Php => {
            let (filename, helper, driver) = if runtime == Runtime::Ruby {
                (
                    "rb",
                    include_str!("../sdk/hunin.rb"),
                    include_str!("../sdk/driver.rb"),
                )
            } else {
                (
                    "php",
                    include_str!("../sdk/hunin.php"),
                    include_str!("../sdk/driver.php"),
                )
            };
            let path = area.join(format!("driver.{filename}"));
            write(&area.join(format!("hunin.{filename}")), helper)?;
            write(&path, driver)?;
            args.extend([script_path(&path)?, script_path(workload)?]);
        }
        Runtime::Java => {
            let parent = workload
                .parent()
                .ok_or_else(|| Error("missing class directory".into()))?;
            let class = workload
                .file_stem()
                .and_then(|p| p.to_str())
                .ok_or_else(|| Error("invalid class".into()))?;
            args.extend(["-cp".into(), as_string(parent)?, class.into()]);
        }
        Runtime::Dotnet => args.push(as_string(workload)?),
        Runtime::Executable => launch.program = workload.to_owned(),
    }
    if matches!(
        runtime,
        Runtime::Node | Runtime::Bun | Runtime::Deno | Runtime::Python | Runtime::Pypy
    ) {
        args.extend([as_string(workload)?, as_string(&report)?]);
    }
    Ok(Probe {
        observation: Observation::Metrics,
        launch,
        report,
        runtime,
    })
}

pub fn prepare_profile(
    runtime: Runtime,
    executable: &Path,
    workload: &Path,
    area: &Path,
) -> Result<crate::PreparedRuntime> {
    if matches!(runtime, Runtime::Python | Runtime::Pypy | Runtime::Ruby) {
        let kind = match runtime {
            Runtime::Python => crate::RuntimeKind::CPython,
            Runtime::Pypy => crate::RuntimeKind::PyPy,
            _ => crate::RuntimeKind::CRuby,
        };
        return exact::prepare(kind, executable, workload, area, None);
    }
    if runtime != Runtime::Node {
        return Err(Error("unsupported SDK profile".into()));
    }
    write(&area.join("hunin.mjs"), include_str!("../sdk/hunin.mjs"))?;
    let entry = area.join("profile.cjs");
    write(&entry, include_str!("../sdk/profile.cjs"))?;
    let mut prepared = crate::prepare(crate::RuntimeKind::Node, executable, &entry, area)?;
    if workload
        .extension()
        .is_some_and(|e| e == "mts" || e == "ts")
    {
        prepared
            .launch
            .args
            .insert(0, "--experimental-strip-types".into());
    }
    prepared.launch.environment.extend([
        ("HUNIN_PROBE_PATH".into(), as_string(workload)?),
        ("HUNIN_SDK_V1".into(), "1".into()),
        ("HUNIN_FINALIZE_GATE".into(), "1".into()),
    ]);
    Ok(prepared)
}

/// The launch owns this value even when empty. A schema name cannot contain
/// a newline. Each line starts with the cardinality marker, then the exact name.
pub fn configure_custom(launch: &mut PreparedLaunch, schemas: &hunin_core::records::CustomSchemas) {
    let declarations = schemas
        .iter()
        .map(|(name, schema)| format!("{}{name}", if schema.many() { '+' } else { '1' }))
        .collect::<Vec<_>>();
    launch
        .environment
        .insert("HUNIN_RECORDS".into(), declarations.join("\n"));
}

pub fn event_schema() -> RecordSchema {
    schema(
        "sdk.event",
        "project instrumentation, one invocation",
        &[
            (
                "name",
                FieldType::String,
                None,
                "project-defined measurement name",
            ),
            (
                "kind",
                FieldType::String,
                None,
                "measure, counter, mark or span",
            ),
            (
                "value",
                FieldType::Float,
                None,
                "reported number, aggregated count, offset or duration",
            ),
            (
                "unit",
                FieldType::String,
                None,
                "project unit, count, or ns relative to probe start",
            ),
        ],
    )
}

impl Observation {
    pub fn schemas(self) -> Vec<RecordSchema> {
        let mut schemas = vec![
            event_schema(),
            schema(
                "prepared.report",
                "probe output and export status",
                &[
                    ("outcome", FieldType::String, None, "application status"),
                    (
                        "duration_ns",
                        FieldType::Unsigned,
                        Some("ns"),
                        "probe execution before batch export",
                    ),
                    (
                        "dropped",
                        FieldType::Unsigned,
                        None,
                        "events omitted by the SDK",
                    ),
                ],
            ),
        ];
        match self {
            Self::Metrics => {}
            Self::Monitor => schemas.push(monitor::schema()),
            Self::Wall => schemas.push(wall::schema()),
        }
        schemas
    }
}

impl Probe {
    pub fn observation(&self) -> Observation {
        self.observation
    }

    pub fn definition(&self, id: &str, target: &TargetRef) -> SourceDefinition {
        let mut source = SourceDefinition {
            id: id.into(),
            target: Some(target.clone()),
            clocks: vec![],
            interpretation: "sdk-v1".into(),
            metadata: json!({"runtime":self.runtime,"origin":"project instrumentation","scope":"one probe, in-memory aggregation, no code profiler"}),
            schemas: self.observation.schemas(),
        };
        match self.observation {
            Observation::Metrics => {}
            Observation::Monitor => {
                source.metadata["scope"] =
                    json!("Xdebug function monitor during run(), named calls only");
            }
            Observation::Wall => {
                source.metadata["scope"] = json!(wall::SCOPE);
            }
        }
        source
    }
    pub fn extract(&self, subject: &str, limits: Limits) -> Result<Extraction> {
        let bytes = bounded_file(&self.report, limits.max_input_bytes.min(1024 * 1024))?;
        let mut result = decode(&bytes, subject, limits)?;
        match self.observation {
            Observation::Metrics => {}
            Observation::Monitor => monitor::extract(
                &self.report.with_file_name("monitor.json"),
                subject,
                &mut result,
                self.launch
                    .environment
                    .get("HUNIN_PHP_MONITOR")
                    .ok_or_else(|| Error("missing monitor function".into()))?,
            )?,
            Observation::Wall => wall::extract(
                &self.report.with_file_name("stacks.json"),
                self.runtime,
                subject,
                &mut result,
            )?,
        }
        Ok(result)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch<'a> {
    version: u32,
    duration_ns: u64,
    dropped: u64,
    #[serde(borrow)]
    events: &'a serde_json::value::RawValue,
    #[serde(borrow)]
    output: &'a serde_json::value::RawValue,
    #[serde(default, borrow, deserialize_with = "present")]
    custom: Option<&'a serde_json::value::RawValue>,
}

fn present<'a, D: serde::Deserializer<'a>>(
    d: D,
) -> std::result::Result<Option<&'a serde_json::value::RawValue>, D::Error> {
    Deserialize::deserialize(d).map(Some)
}

fn parse_batch(bytes: &[u8]) -> Result<Batch<'_>> {
    if bytes.len() > 1024 * 1024 {
        return Err(Error("SDK report exceeds 1 MiB".into()));
    }
    serde_json::from_slice(bytes).map_err(|_| Error("invalid SDK batch".into()))
}

fn decode(bytes: &[u8], subject: &str, limits: Limits) -> Result<Extraction> {
    let batch = parse_batch(bytes)?;
    let mut result = Extraction::new(
        limits,
        json!({"origin":"project instrumentation","version":1}),
    );
    let mut report = json!({"outcome":"completed"});
    project_batch(batch, subject, &mut report, &mut result)?;
    result.push(record(
        "prepared-report".into(),
        "prepared.report",
        subject,
        report,
    ))?;
    Ok(result)
}

pub(crate) fn project_output(
    bytes: &[u8],
    subject: &str,
    report: &mut Value,
    result: &mut Extraction,
) -> Result<()> {
    if report["outcome"] != "completed" {
        result.capture_complete = false;
        result
            .warnings
            .push("probe failed before returning its SDK batch".into());
        return Ok(());
    }
    #[derive(Deserialize)]
    struct Envelope<'a> {
        #[serde(borrow)]
        output: &'a serde_json::value::RawValue,
    }
    let envelope: Envelope =
        serde_json::from_slice(bytes).map_err(|_| Error("invalid SDK envelope".into()))?;
    let batch = parse_batch(envelope.output.get().as_bytes())?;
    project_batch(batch, subject, report, result)
}

fn project_batch(
    batch: Batch,
    subject: &str,
    report: &mut Value,
    result: &mut Extraction,
) -> Result<()> {
    let strict = |raw: &serde_json::value::RawValue| {
        hunin_core::knowledge::parse(raw.get().as_bytes())
            .map_err(|_| Error("invalid SDK data, duplicate key or out-of-range number".into()))
    };
    let oversized = || Error("SDK output exceeds 64 KiB, return a summary or digest".into());
    if batch.output.get().len() > 64 * 1024 {
        return Err(oversized());
    }
    let output = strict(batch.output)?;
    if serde_json::to_vec(&output)
        .map_err(|e| Error(e.to_string()))?
        .len()
        > 64 * 1024
    {
        return Err(oversized());
    }
    let events: Vec<(String, String, serde_json::Number, String)> =
        serde_json::from_value(strict(batch.events)?)
            .map_err(|_| Error("invalid SDK events".into()))?;
    if batch.version != 1 || events.len() > 1024 {
        return Err(Error("unsupported SDK version or event count".into()));
    }
    let count = events.len();
    for (index, (kind, name, value, unit)) in events.into_iter().enumerate() {
        let valid = match kind.as_str() {
            "mark" | "span" => {
                unit == "ns" && value.as_u64().is_some_and(|t| t <= batch.duration_ns)
            }
            "counter" => unit == "count" && value.as_i64().is_some(),
            "measure" => value.as_f64().is_some_and(f64::is_finite),
            _ => false,
        };
        if !valid
            || name.trim().is_empty()
            || name.chars().count() > 128
            || unit.trim().is_empty()
            || unit.chars().count() > 32
        {
            return Err(Error(format!("invalid SDK event {index}")));
        }
        result.push(record(
            format!("sdk-{index}"),
            "sdk.event",
            subject,
            json!({"kind":kind,"name":name,"value":value,"unit":unit}),
        ))?;
    }
    if batch.dropped > 0 {
        result.capture_complete = false;
        result
            .warnings
            .push(format!("SDK omitted {} events", batch.dropped));
    }
    result.custom = batch
        .custom
        .map(|raw| Delivery::decode(raw.get().as_bytes(), subject));
    report["duration_ns"] = json!(batch.duration_ns);
    report["events"] = json!(count);
    report["dropped"] = json!(batch.dropped);
    report["output"] = output;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch(events: Value) -> Value {
        json!({"version":1,"duration_ns":10,"events":events,"dropped":0,"output":{"count":2}})
    }

    #[test]
    fn validates_the_whole_batch_before_publication() {
        for row in [
            json!(["counter", "n", 0.5, "count"]),
            json!(["counter", "n", 1, "bytes"]),
            json!(["mark", "ready", 11, "ns"]),
            json!(["span", "operation", -1, "ns"]),
            json!(["measure", "", 0, "bytes"]),
            json!(["measure", "invalid", null, "bytes"]),
            json!(["measure", "name", 1, ""]),
            json!(["other", "n", 0, "ns"]),
        ] {
            let input = batch(json!([["measure", "ok", 0, "bytes"], row]));
            assert!(
                decode(
                    &serde_json::to_vec(&input).unwrap(),
                    "target",
                    Limits::default()
                )
                .is_err()
            );
        }
        let mut input = batch(json!([]));
        input["version"] = json!(2);
        assert!(
            decode(
                &serde_json::to_vec(&input).unwrap(),
                "target",
                Limits::default()
            )
            .is_err()
        );
    }

    #[test]
    fn profiled_reports_keep_the_same_limits_and_number_checks() {
        let check = |body: &str, valid: bool| {
            assert_eq!(
                decode(body.as_bytes(), "target", Limits::default()).is_ok(),
                valid,
                "standalone batch of {} bytes",
                body.len()
            );
            let data = format!(r#"{{"outcome":"completed","output":{body}}}"#);
            let mut report = serde_json::from_str(&data).unwrap();
            let mut result = Extraction::new(Limits::default(), json!({}));
            assert_eq!(
                project_output(data.as_bytes(), "target", &mut report, &mut result).is_ok(),
                valid,
                "embedded batch of {} bytes",
                body.len()
            );
        };
        let mut value = batch(json!([]));
        value["custom"] =
            json!({"rows":[],"status":{"empty":{"retained":0,"dropped":0,"complete":true}}});
        let body = value.to_string();
        let with_output =
            |output: &str, valid| check(&body.replace(r#"{"count":2}"#, output), valid);
        for invalid in [r#"{"key":1,"key":2}"#, "18446744073709551616"] {
            with_output(invalid, false);
        }
        for extra in 0..=2 {
            let valid = extra < 2;
            let events = batch(json!(vec![json!(["mark", "m", 1, "ns"]); 1023 + extra]));
            check(&events.to_string(), valid);
            let padding = " ".repeat(1024 * 1024 - 1 + extra - body.len());
            check(&format!("{{{padding}{}", &body[1..]), valid);
            // Both strings occupy 65,535–65,537 bytes on the wire, including quotes.
            let tail = "x".repeat(1 + extra);
            for prefix in ["é".repeat(32766), r"\u0061".repeat(10922)] {
                with_output(&format!(r#""{prefix}{tail}""#), valid);
            }
        }
    }

    #[test]
    fn explicit_loss_is_not_measured_zero() {
        let mut input = batch(json!([["measure", "items", 0, "count"]]));
        input["dropped"] = json!(2);
        let bytes = serde_json::to_vec(&input).unwrap();
        let result = decode(&bytes, "target", Limits::default()).unwrap();
        assert!(!result.capture_complete);
        assert_eq!(result.records[0].payload["value"], 0);
        assert_eq!(result.records[1].payload["dropped"], 2);
        assert_eq!(result.records[1].payload["output"], json!({"count":2}));
        assert!(
            decode(
                &bytes,
                "target",
                Limits {
                    max_records: 1,
                    ..Default::default()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn scaffold_never_overwrites_existing_work() {
        let dir = tempfile::tempdir().unwrap();
        for language in [
            "typescript",
            "javascript",
            "browser",
            "python",
            "php",
            "ruby",
            "java",
            "csharp",
            "go",
            "rust",
            "cpp",
            "c",
        ] {
            let dst = dir.path().join(language);
            scaffold(language, &dst).unwrap();
            assert!(scaffold(language, &dst).is_err());
        }
        let bad = dir.path().join("unknown");
        assert!(scaffold("unknown", &bad).is_err());
        assert!(!bad.exists());
    }
}
