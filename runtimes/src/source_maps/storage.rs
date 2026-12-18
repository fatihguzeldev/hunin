use super::{Binding, BoundMap, Segment, Source};
use crate::{Error, Extraction, Limits, Result, record, schema};
use hunin_core::records::{FieldType, Record};
use serde::Deserialize;
use serde_json::json;

impl BoundMap {
    pub fn records(&self, subject: &str) -> Result<Extraction> {
        let mut result = Extraction::new(
            self.limits,
            json!({"format":"source-map-v3","positions":"zero-based utf-16 columns and zero-based lines"}),
        );
        result.schemas = vec![
            schema(
                "sourcemap.header",
                "build binding and source-map metadata",
                &[
                    (
                        "binding",
                        FieldType::Object,
                        None,
                        "generated-script and map content digests",
                    ),
                    (
                        "metadata",
                        FieldType::Object,
                        None,
                        "source-native metadata excluding separately extracted sources/mappings",
                    ),
                ],
            ),
            schema(
                "sourcemap.source",
                "original source identity and available content",
                &[
                    ("id", FieldType::Unsigned, None, "source-map source index"),
                    (
                        "name",
                        FieldType::String,
                        None,
                        "source identity after sourceRoot resolution",
                    ),
                ],
            ),
            schema(
                "sourcemap.segment",
                "one mapping segment including explicit unmapped regions",
                &[
                    (
                        "generated_line",
                        FieldType::Unsigned,
                        None,
                        "zero-based generated line",
                    ),
                    (
                        "generated_column",
                        FieldType::Unsigned,
                        None,
                        "zero-based generated utf-16 column",
                    ),
                ],
            ),
        ];
        result.push(record(
            "header".into(),
            "sourcemap.header",
            subject,
            json!({
                "binding": self.binding,
                "metadata": self.header,
                "source_count": self.sources.len(),
                "segment_count": self.segments.len(),
            }),
        ))?;
        for source in &self.sources {
            result.push(record(
                format!("source:{}", source.id),
                "sourcemap.source",
                subject,
                serde_json::to_value(source).map_err(|e| Error(e.to_string()))?,
            ))?;
        }
        for (index, segment) in self.segments.iter().enumerate() {
            let mut segment = serde_json::to_value(segment).map_err(|e| Error(e.to_string()))?;
            segment["ordinal"] = json!(index);
            result.push(record(
                format!("segment:{index}"),
                "sourcemap.segment",
                subject,
                segment,
            ))?;
        }
        Ok(result)
    }

    pub fn from_records(records: &[Record]) -> Result<Self> {
        if records.len() > Limits::default().max_records {
            return Err(Error("source-map record budget exceeded".into()));
        }
        let mut headers = records
            .iter()
            .filter(|row| row.schema == "sourcemap.header");
        let (Some(row), None) = (headers.next(), headers.next()) else {
            return Err(Error("expected one source-map header".into()));
        };
        let header = &row.payload;
        let binding = Binding::deserialize(&header["binding"]).map_err(|e| Error(e.to_string()))?;
        let metadata = header["metadata"]
            .as_object()
            .cloned()
            .ok_or_else(|| Error("invalid source-map metadata".into()))?;
        let mut sources = vec![];
        let mut segments = vec![];
        for record in records {
            match record.schema.as_str() {
                "sourcemap.source" => sources
                    .push(Source::deserialize(&record.payload).map_err(|e| Error(e.to_string()))?),
                "sourcemap.segment" => {
                    let index = record.payload["ordinal"]
                        .as_u64()
                        .ok_or_else(|| Error("invalid mapping ordinal".into()))?;
                    let segment =
                        Segment::deserialize(&record.payload).map_err(|e| Error(e.to_string()))?;
                    segments.push((index, segment));
                }
                _ => {}
            }
        }
        // older captures have no counts. a contiguous prefix alone cannot prove
        // that the final unmapped segment survived a partial publication.
        match (header.get("source_count"), header.get("segment_count")) {
            (None, None) => {}
            (Some(source_count), Some(segment_count))
                if source_count.as_u64() == Some(sources.len() as u64)
                    && segment_count.as_u64() == Some(segments.len() as u64) => {}
            _ => {
                return Err(Error(
                    "source-map record counts do not match the header".into(),
                ));
            }
        }
        sources.sort_by_key(|s| s.id);
        segments.sort_by_key(|s| s.0);
        if segments
            .iter()
            .enumerate()
            .any(|(i, (id, _))| i as u64 != *id)
        {
            return Err(Error("missing or duplicate mapping ordinal".into()));
        }
        let result = Self {
            binding,
            sources,
            segments: segments.into_iter().map(|(_, s)| s).collect(),
            header: metadata,
            limits: Limits::default(),
        };
        result.validate()?;
        Ok(result)
    }
}
