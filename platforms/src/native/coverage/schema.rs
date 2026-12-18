use super::CoverageSnapshot;
use hunin_core::{
    project::TargetRef,
    records::{FieldSchema, FieldType, RecordSchema, SourceDefinition},
};
use serde_json::json;
use std::collections::BTreeMap;

fn required(kind: FieldType, unit: Option<&str>, meaning: &str) -> FieldSchema {
    FieldSchema {
        kind,
        required: true,
        unit: unit.map(str::to_owned),
        meaning: meaning.to_owned(),
    }
}

impl CoverageSnapshot {
    pub fn definition(&self, id: &str, target: TargetRef) -> SourceDefinition {
        let mut schemas = Vec::new();
        for kind in [
            "capture",
            "function",
            "region",
            "branch",
            "mcdc",
            "file",
            "segment",
            "file_branch",
            "file_mcdc",
            "expansion",
            "totals",
        ] {
            let mut fields = BTreeMap::from([
                (
                    "format_version".into(),
                    required(
                        FieldType::String,
                        None,
                        "actual llvm coverage export version; MC/DC details remain represented in the original versioned source value",
                    ),
                ),
                (
                    "phase".into(),
                    required(
                        FieldType::String,
                        None,
                        "owned capture snapshot phase; counters are cumulative, not interval durations",
                    ),
                ),
                (
                    "binary_sha256".into(),
                    required(
                        FieldType::String,
                        None,
                        "exact executable hash bound by the collector before launch and checked at export",
                    ),
                ),
            ]);
            if kind == "function" || kind == "region" {
                let meaning = if kind == "function" {
                    "compiler entry counter"
                } else {
                    "compiler coverage-region execution counter"
                };
                fields.insert(
                    "count".into(),
                    required(FieldType::Unsigned, Some("executions"), meaning),
                );
            }
            if kind == "function" {
                fields.insert(
                    "name".into(),
                    required(FieldType::String, None, "compiler-recorded function name"),
                );
            }
            if kind == "region" {
                for (name, unit) in [
                    ("start_line", "line"),
                    ("start_column", "column"),
                    ("end_line", "line"),
                    ("end_column", "column"),
                    ("file_id", "index"),
                    ("expanded_file_id", "index"),
                    ("kind", "llvm_region_kind"),
                ] {
                    fields.insert(
                        name.into(),
                        required(
                            FieldType::Unsigned,
                            Some(unit),
                            "llvm coverage source-region coordinate or discriminator",
                        ),
                    );
                }
            }
            let detail = match kind {
                "expansion" | "mcdc" | "file_mcdc" => Some(FieldType::Object),
                "branch" | "segment" | "file_branch" => Some(FieldType::Array),
                _ => None,
            };
            if let Some(field_type) = detail {
                let meaning = "versioned llvm source-detail value, retained exactly with its containing file/function reference";
                fields.insert("value".into(), required(field_type, None, meaning));
            }
            schemas.push(RecordSchema {
                name: format!("native.llvm_coverage.{kind}"),
                version: 1,
                fields,
                description: "llvm coverage evidence with the recorded source format version; no invocation timestamps, sampling weights, or per-function cpu attribution".into(),
            });
        }
        SourceDefinition {
            id: id.into(),
            target: Some(target),
            schemas,
            clocks: Vec::new(),
            interpretation: format!("hunin-platforms/llvm-coverage-{}/1", self.format_version),
            metadata: json!({
                "binary_sha256": self.binary_sha256,
                "declared_build_language": self.language,
                "producer": self.producer,
                "counter_scope": "compiler-instrumented functions; snapshots must not be summed",
                "clock": "none: aggregate counters only",
                "external_raw_inputs": "no capture provenance is inferred from filenames or llvm binary ids"
            }),
        }
    }
}
