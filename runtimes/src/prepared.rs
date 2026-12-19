use std::path::PathBuf;

use hunin_core::{
    execution::PreparedLaunch,
    project::TargetRef,
    records::{Clock, FieldType, RecordSchema, SourceDefinition},
};
use serde_json::json;

use crate::{clr, jfr, php, pprof, python, ruby, schema, v8};

pub(crate) mod cache;
pub use cache::BuildCache;
mod configure;
mod extract;
mod go;
mod java;
mod launch;

pub use launch::{prepare, prepare_with_cache};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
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
    /// keep the selected executable generation pinned until the owner is done.
    pub artifact_lease: Option<std::fs::File>,
    pub cache_status: Option<&'static str>,
    pub compiled_source_sha256: Option<String>,
    pub launch: PreparedLaunch,
    pub profile_path: PathBuf,
    pub report_path: PathBuf,
    pub kind: RuntimeKind,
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
    /// the jfr manifest binds the complete class set, including inner classes.
    pub fn compiled_artifacts(&self) -> Vec<(&'static str, PathBuf)> {
        let area = &self.launch.directory;
        match self.kind {
            RuntimeKind::Go => vec![("go_binary", self.launch.program.clone())],
            RuntimeKind::HotSpot => vec![("class_bindings", area.join("class-bindings.txt"))],
            RuntimeKind::CoreCLR => vec![
                ("assembly", area.join(clr::OUTPUT).join("Workload.dll")),
                ("symbols", area.join(clr::OUTPUT).join("Workload.pdb")),
            ],
            _ => vec![],
        }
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
}
