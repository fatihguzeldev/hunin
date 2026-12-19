use super::{BoundMap, digest};
use crate::{Error, Extraction, Limits, Result, record, schema};
use hunin_core::records::{FieldType, Record};
use serde_json::{Value, json};

impl BoundMap {
    /// bun 1.4.4 remaps cpu-profile definitions to its loaded source before export.
    /// its debugger returns the wrapper bytes and an embedded map containing that source.
    pub fn project_bun(
        &self,
        report: &Value,
        records: &[Record],
        subject: &str,
    ) -> Result<Extraction> {
        if report["runtime"]["bun"].as_str() != Some("1.4.4") {
            return Err(Error(
                "Bun profile coordinate interpretation requires verified 1.4.4".into(),
            ));
        }
        let scripts = report["scripts"]
            .as_array()
            .ok_or_else(|| Error("missing executed Bun scripts".into()))?;
        let mut matching = vec![];
        for script in scripts {
            let text = script["source"]
                .as_str()
                .ok_or_else(|| Error("missing Bun wrapper source".into()))?;
            let hash = script["sha256"]
                .as_str()
                .ok_or_else(|| Error("missing Bun wrapper hash".into()))?;
            let wrapper = Self::embedded(text.as_bytes(), hash, self.limits)?;
            if wrapper.sources.iter().any(|s| {
                s.content.as_ref().is_some_and(|content| {
                    digest(content.as_bytes()) == self.binding.generated_sha256
                })
            }) {
                matching.push((script, wrapper.binding.map_sha256));
            }
        }
        if matching.len() != 1 {
            return Err(Error(
                "Bun wrapper does not bind one matching loaded source".into(),
            ));
        }
        let (script, runtime_map_sha256) = &matching[0];
        let id = script["scriptId"]
            .as_str()
            .ok_or_else(|| Error("missing Bun runtime script id".into()))?;
        let interpretation = "bun-1.4.4-original-source-definition";
        let mut projected =
            self.project_frames(id, records, Some(subject), self.limits, |row| {
                row.payload["runtime_script_sha256"] = script["sha256"].clone();
                row.payload["runtime_map_sha256"] = json!(runtime_map_sha256);
                row.payload["coordinate_interpretation"] = json!(interpretation);
            })?;
        projected.metadata = json!({
            "coordinate_interpretation": interpretation,
            "runtime_script_sha256": script["sha256"],
            "runtime_map_sha256": runtime_map_sha256,
            "loaded_source_sha256": self.binding.generated_sha256,
            "map_sha256": self.binding.map_sha256
        });
        Ok(projected)
    }
    /// preserves the generated records and returns separate source-mapping evidence.
    /// script id and hash must come from the profiled runtime's executed script.
    pub fn project_v8(
        &self,
        script_id: &str,
        executed_sha256: &str,
        records: &[Record],
        subject: &str,
    ) -> Result<Extraction> {
        if executed_sha256 != self.binding.generated_sha256 {
            return Err(Error(
                "executed script does not match source-map build".into(),
            ));
        }
        self.project_frames(script_id, records, Some(subject), self.limits, |_| {})
    }

    pub(crate) fn project_frames(
        &self,
        script_id: &str,
        records: &[Record],
        subject: Option<&str>,
        limits: Limits,
        decorate: impl Fn(&mut Record),
    ) -> Result<Extraction> {
        let mut result = self.frame_projection(limits);
        for node in records {
            if let Some(mut row) = self.project_frame(script_id, node, subject) {
                decorate(&mut row);
                result.push(row)?;
            }
        }
        Ok(result)
    }

    pub(crate) fn frame_projection(&self, limits: Limits) -> Extraction {
        let limits = Limits {
            max_records: self.limits.max_records.min(limits.max_records),
            max_string_bytes: self.limits.max_string_bytes.min(limits.max_string_bytes),
            max_output_bytes: self.limits.max_output_bytes.min(limits.max_output_bytes),
            ..limits
        };
        let mut result = Extraction::new(
            limits,
            json!({
                "interpretation": "source-map-v3",
                "generated_sha256": self.binding.generated_sha256,
                "map_sha256": self.binding.map_sha256,
            }),
        );
        result.schemas = vec![schema(
            "sourcemap.location",
            "original location derived from a build-bound generated runtime frame",
            &[
                (
                    "generated_record",
                    FieldType::String,
                    None,
                    "source-local original v8.node record id",
                ),
                (
                    "script_id",
                    FieldType::String,
                    None,
                    "runtime script id scoped to its code source",
                ),
                (
                    "generated_sha256",
                    FieldType::String,
                    None,
                    "hash of source bytes whose coordinates are mapped; runtime wrapper identity is retained separately",
                ),
                (
                    "map_sha256",
                    FieldType::String,
                    None,
                    "selected map hash from build binding",
                ),
                (
                    "source",
                    FieldType::String,
                    None,
                    "original source identity",
                ),
                (
                    "line",
                    FieldType::Unsigned,
                    None,
                    "zero-based original line",
                ),
                (
                    "column",
                    FieldType::Unsigned,
                    None,
                    "zero-based original utf-16 column",
                ),
            ],
        )];
        result
    }

    pub(crate) fn project_frame(
        &self,
        script_id: &str,
        node: &Record,
        subject: Option<&str>,
    ) -> Option<Record> {
        if node.schema != "v8.node" {
            return None;
        }
        let frame = &node.payload["callFrame"];
        if frame["scriptId"].as_str() != Some(script_id) {
            return None;
        }
        let line = u32::try_from(frame["lineNumber"].as_u64()?).ok()?;
        let column = u32::try_from(frame["columnNumber"].as_u64()?).ok()?;
        let original = self.lookup(line, column)?;
        let mut row = record(
            format!("original:{}", node.id),
            "sourcemap.location",
            subject.unwrap_or(&node.subject),
            json!({
                "generated_record": node.id,
                "script_id": script_id,
                "generated_sha256": self.binding.generated_sha256,
                "map_sha256": self.binding.map_sha256,
                "generated_line": line,
                "generated_column": column,
                "generated_url": frame["url"],
                "source": original.source,
                "line": original.line,
                "column": original.column,
                "name": original.name
            }),
        );
        row.function = original.name.or_else(|| node.function.clone());
        row.location = Some(format!(
            "{}:{}:{}",
            original.source,
            u64::from(original.line) + 1,
            u64::from(original.column) + 1
        ));
        Some(row)
    }
}
