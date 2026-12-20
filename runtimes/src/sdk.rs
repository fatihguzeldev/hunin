//! one bounded, end-of-work batch. only explicit sdk launches interpret this format.
use crate::{Error, Extraction, Limits, Result, schema};
use hunin_core::{
    execution::PreparedLaunch,
    project::TargetRef,
    records::{FieldType, RecordSchema, SourceDefinition},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::PathBuf;

mod batch;
mod bundles;
mod delivery;
pub mod exact;
mod launch;
pub mod monitor;
mod target;
pub mod wall;

pub(crate) use batch::project_output;
pub use bundles::{bundle, bundle_digest, example, languages, scaffold};
pub use delivery::Delivery;
pub use launch::{configure_custom, prepare, prepare_profile};
pub use target::{Target, describe};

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
    pub compiled_entry: Option<PathBuf>,
    runtime: Runtime,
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
