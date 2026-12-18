//! One bounded, end-of-work batch. Only explicit SDK launches interpret this format.
use crate::{Error, Extraction, Limits, Result, schema};
use hunin_core::{
    execution::PreparedLaunch,
    project::TargetRef,
    records::{FieldType, RecordSchema, SourceDefinition},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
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

mod batch;
pub(crate) use batch::project_output;
mod bundles;
pub use bundles::{bundle, bundle_digest, example, languages, scaffold};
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
            write(
                &area.join("hunin.mjs"),
                include_str!("../sdk/javascript/hunin.mjs"),
            )?;
            write(
                &area.join("driver.mjs"),
                include_str!("../sdk/javascript/driver.mjs"),
            )?;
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
            write(
                &area.join("hunin.py"),
                include_str!("../sdk/python/hunin.py"),
            )?;
            write(
                &area.join("driver.py"),
                include_str!("../sdk/python/driver.py"),
            )?;
            args.extend(["-B".into(), as_string(&area.join("driver.py"))?]);
        }
        Runtime::Ruby | Runtime::Php => {
            let (filename, helper, driver) = if runtime == Runtime::Ruby {
                (
                    "rb",
                    include_str!("../sdk/ruby/hunin.rb"),
                    include_str!("../sdk/ruby/driver.rb"),
                )
            } else {
                (
                    "php",
                    include_str!("../sdk/php/hunin.php"),
                    include_str!("../sdk/php/driver.php"),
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
    write(
        &area.join("hunin.mjs"),
        include_str!("../sdk/javascript/hunin.mjs"),
    )?;
    let entry = area.join("profile.cjs");
    write(&entry, include_str!("../sdk/javascript/profile.cjs"))?;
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
        let mut result = batch::read(&self.report, subject, limits)?;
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
