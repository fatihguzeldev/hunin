mod schema;
pub(super) mod stream;
mod symbols;

use super::{Frame, Profile, Sample};
use crate::process::{Error, ErrorKind, Result};
use hunin_core::{
    project::TargetRef,
    records::{Clock, Record, RecordTime, SourceDefinition},
};
use serde_json::{Value, json};

#[derive(Default)]
pub(super) struct RecordBuffer {
    bytes: usize,
    records: Vec<Record>,
}

impl RecordBuffer {
    pub(super) fn push(&mut self, record: Record) -> Result<()> {
        let bytes = record.encoded_len().map_err(|error| match error {
            hunin_core::project::Error::Limit(reason) => {
                Error::new(ErrorKind::LimitExceeded, reason)
            }
            other => Error::invalid(other.to_string()),
        })?;
        if self.bytes + bytes > 64 * 1024 * 1024 || self.records.len() >= 1_000_000 {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "native extraction exceeds record or byte budget",
            ));
        }
        self.bytes += bytes;
        self.records.push(record);
        Ok(())
    }

    pub(super) fn finish(self) -> Vec<Record> {
        self.records
    }
}

impl Profile {
    fn source_metadata(&self) -> Value {
        match &self.metadata {
            Value::Object(fields) => Value::Object(
                fields
                    .iter()
                    .filter(|(name, _)| *name != "lifetime_events")
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    pub fn definition(&self, id: &str, target: TargetRef) -> SourceDefinition {
        let mut metadata = json!({
            "producer": self.producer,
            "language": self.language,
            "format": self.schema,
            "sample_clock": self.clock,
            "sample_weight": "per-record source unit; not exact function duration",
            "aggregate_count": "inclusive producer count; ancestors and descendants must not be summed",
            "issues": self.issues,
            "period": self.period,
            "start": self.start,
            "end": self.end
        });
        metadata["source_metadata"] = self.source_metadata();
        let clocks = self.clock.iter().map(|id| Clock {
            id: id.clone(),
            ticks_per_second: self.ticks_per_second,
            description: "source sample clock in declared ticks per second; no automatic relation to other clocks".into(),
        }).collect();
        SourceDefinition {
            id: id.into(),
            target: Some(target),
            interpretation: format!("hunin-platforms/{}/1", self.schema),
            metadata,
            clocks,
            schemas: Self::schemas(),
        }
    }

    pub fn records(&self, subject: &str) -> Result<Vec<Record>> {
        if self.samples.len() > 1_000_000
            || self.aggregates.len() > 1_000_000
            || self.images.len() > 100_000
        {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "native record count exceeds import budget",
            ));
        }
        let mut result = RecordBuffer::default();
        self.header(subject, &mut |r| result.push(r))?;
        self.write_samples(subject, &self.samples, 0, &mut |r| result.push(r))?;
        for node in &self.aggregates {
            result.push(record(
                format!("aggregate-{}", node.id),
                "native.aggregate",
                subject,
                None,
                Some(&node.frame),
                json!({
                    "node": node.id,
                    "parent": node.parent,
                    "thread_id": node.thread_id,
                    "count": node.count,
                    "frame": node.frame
                }),
            ))?;
            for (inline, site) in node.frame.inline_sites.iter().enumerate() {
                result.push(inline_record(
                    format!("aggregate-{}-inline-{inline}", node.id),
                    &format!("aggregate-{}", node.id),
                    inline,
                    site,
                    node.frame.address,
                    subject,
                    None,
                ))?;
            }
        }
        Ok(result.finish())
    }
    fn header(&self, subject: &str, push: &mut impl FnMut(Record) -> Result<()>) -> Result<()> {
        if let Some(events) = self
            .metadata
            .get("lifetime_events")
            .and_then(|v| v.as_array())
        {
            for (i, event) in events.iter().enumerate() {
                push(record(
                    format!("event-{i}"),
                    "native.event",
                    subject,
                    None,
                    None,
                    event.clone(),
                ))?;
            }
        }
        let mut capture = json!({
            "producer": self.producer,
            "format": self.schema,
            "declared_build_language": self.language,
            "clock": self.clock,
            "ticks_per_second": self.clock.as_ref().map(|_| self.ticks_per_second),
            "period": self.period,
            "start": self.start,
            "end": self.end,
            "issues": self.issues
        });
        capture["metadata"] = self.source_metadata();
        push(record(
            "capture".into(),
            "native.capture",
            subject,
            None,
            None,
            capture,
        ))?;
        for (i, image) in self.images.iter().enumerate() {
            push(record(
                format!("image-{i}"),
                "native.image",
                subject,
                None,
                None,
                json!({"image":image}),
            ))?;
        }
        Ok(())
    }
    fn write_samples(
        &self,
        subject: &str,
        samples: &[Sample],
        offset: usize,
        push: &mut impl FnMut(Record) -> Result<()>,
    ) -> Result<()> {
        for (i, sample) in samples.iter().enumerate() {
            let i = i + offset;
            if sample.frames.len() > 1024 {
                return Err(Error::new(
                    ErrorKind::LimitExceeded,
                    "native sample exceeds frame budget",
                ));
            }
            let time = self
                .clock
                .as_ref()
                .map(|clock| {
                    i64::try_from(sample.timestamp).map(|start| RecordTime {
                        clock: clock.clone(),
                        start,
                        end: None,
                        uncertainty: 0,
                    })
                })
                .transpose()
                .map_err(|_| Error::invalid("sample clock exceeds signed record range"))?;
            let id = format!("sample-{i}");
            push(record(
                id.clone(),
                "native.sample",
                subject,
                time.clone(),
                None,
                json!({
                    "process_id": sample.process_id,
                    "thread_id": sample.thread_id,
                    "timestamp": sample.timestamp,
                    "cpu": sample.cpu,
                    "weight": sample.weight,
                    "weight_unit": sample.weight_unit,
                    "frame_count": sample.frames.len(),
                    "instruction_pointer": sample.instruction_pointer,
                    "producer_fields": sample.producer_fields
                }),
            ))?;
            for (position, frame) in sample.frames.iter().enumerate() {
                push(record(
                    format!("frame-{i}-{position}"),
                    "native.frame",
                    subject,
                    time.clone(),
                    Some(frame),
                    json!({"sample":id,"position":position,"frame":frame}),
                ))?;
                for (inline, site) in frame.inline_sites.iter().enumerate() {
                    push(inline_record(
                        format!("frame-{i}-{position}-inline-{inline}"),
                        &format!("frame-{i}-{position}"),
                        inline,
                        site,
                        frame.address,
                        subject,
                        time.clone(),
                    ))?;
                }
            }
        }
        Ok(())
    }
}
fn record(
    id: String,
    schema: &str,
    subject: &str,
    time: Option<RecordTime>,
    frame: Option<&Frame>,
    payload: serde_json::Value,
) -> Record {
    Record {
        id,
        schema: schema.into(),
        schema_version: 1,
        subject: subject.into(),
        time,
        function: frame.and_then(|f| f.function.clone()),
        location: frame
            .and_then(|f| f.source.as_ref())
            .map(|s| format!("{}:{}", s.file, s.line)),
        operation: None,
        payload,
    }
}

fn inline_record(
    id: String,
    physical: &str,
    position: usize,
    site: &super::InlineSite,
    address: u64,
    subject: &str,
    time: Option<RecordTime>,
) -> Record {
    Record {
        id,
        schema: "native.inline".into(),
        schema_version: 1,
        subject: subject.into(),
        time,
        function: site.function.clone(),
        location: site
            .source
            .as_ref()
            .map(|source| format!("{}:{}", source.file, source.line)),
        operation: None,
        payload: json!({
            "physical_record": physical,
            "inline_position": position+1,
            "site": site,
            "address": address,
            "adds_sample_weight": false
        }),
    }
}
