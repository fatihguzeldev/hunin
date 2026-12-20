use crate::schema;
use hunin_core::records::{FieldType, RecordSchema};

pub fn schemas() -> Vec<RecordSchema> {
    let nullable = |kind| FieldType::Nullable(Box::new(kind));
    vec![
        schema(
            "eventpipe.profile",
            "pinned TraceEvent extraction, source clock, loss and build identity",
            &[
                (
                    "format",
                    FieldType::String,
                    None,
                    "structured extraction protocol",
                ),
                (
                    "traceevent",
                    FieldType::String,
                    None,
                    "required extractor package version",
                ),
                (
                    "runtime",
                    FieldType::String,
                    None,
                    "actual CoreCLR runtime version",
                ),
                (
                    "frequency",
                    FieldType::Unsigned,
                    Some("ticks/second"),
                    "original trace-header QPC frequency",
                ),
                (
                    "origin_qpc",
                    FieldType::Signed,
                    Some("source ticks"),
                    "original trace-header clock origin",
                ),
                (
                    "events_lost",
                    FieldType::Unsigned,
                    Some("events"),
                    "loss count supplied by TraceEvent",
                ),
                (
                    "source_binding",
                    FieldType::Object,
                    None,
                    "executable/portable-pdb identity and original source binding",
                ),
                (
                    "warnings",
                    FieldType::Array,
                    None,
                    "explicit extraction and source-resolution limitations",
                ),
            ],
        ),
        schema(
            "eventpipe.frame",
            "code addresses and method/build/source evidence",
            &[
                (
                    "id",
                    FieldType::Unsigned,
                    None,
                    "source-local code address identity",
                ),
                (
                    "address",
                    FieldType::Unsigned,
                    Some("virtual address"),
                    "recorded instruction address",
                ),
                (
                    "function",
                    nullable(FieldType::String),
                    None,
                    "method name supplied by runtime rundown, if available",
                ),
                (
                    "module",
                    nullable(FieldType::String),
                    None,
                    "recorded module file path, if available",
                ),
                (
                    "module_pdb",
                    nullable(FieldType::String),
                    None,
                    "module PDB identity supplied by runtime rundown",
                ),
                (
                    "token",
                    nullable(FieldType::Unsigned),
                    None,
                    "managed method token, if available",
                ),
                (
                    "il_offset",
                    FieldType::Signed,
                    Some("IL bytes"),
                    "TraceEvent native-to-IL mapping; negative means unavailable",
                ),
                (
                    "source_file",
                    nullable(FieldType::String),
                    None,
                    "original source path only after matched portable-pdb and source-checksum checks",
                ),
                (
                    "source_line",
                    nullable(FieldType::Unsigned),
                    Some("source line"),
                    "matched sequence point or explicitly named method association",
                ),
                (
                    "source_mapping",
                    FieldType::String,
                    None,
                    "meaning or unavailability of the source association",
                ),
            ],
        ),
        schema(
            "eventpipe.stack",
            "source-local stack graph",
            &[
                (
                    "id",
                    FieldType::Unsigned,
                    None,
                    "source-local stack node identity",
                ),
                (
                    "frame",
                    FieldType::Unsigned,
                    None,
                    "source-local code address identity",
                ),
                (
                    "caller",
                    nullable(FieldType::Unsigned),
                    None,
                    "source-local caller stack or root",
                ),
            ],
        ),
        schema(
            "eventpipe.event",
            "events with original payload, timestamps, thread and stack identity",
            &[
                (
                    "id",
                    FieldType::Unsigned,
                    None,
                    "source-local event identity",
                ),
                (
                    "provider",
                    FieldType::String,
                    None,
                    "original provider name",
                ),
                ("name", FieldType::String, None, "original event name"),
                (
                    "provider_guid",
                    FieldType::String,
                    None,
                    "original provider GUID",
                ),
                ("event_id", FieldType::Unsigned, None, "original event id"),
                (
                    "version",
                    FieldType::Unsigned,
                    None,
                    "original event version",
                ),
                (
                    "activity",
                    FieldType::String,
                    None,
                    "original activity GUID; no operation ownership inferred",
                ),
                (
                    "related_activity",
                    FieldType::String,
                    None,
                    "original related-activity GUID",
                ),
                (
                    "process",
                    FieldType::Signed,
                    None,
                    "recorded process id within this process instance",
                ),
                ("thread", FieldType::Signed, None, "recorded thread id"),
                (
                    "during_work",
                    nullable(FieldType::Boolean),
                    None,
                    "timestamp inside the prepared workload interval, null without aligned bounds",
                ),
                (
                    "time_qpc",
                    FieldType::Signed,
                    Some("source ticks"),
                    "original timestamp in the retained frequency/origin domain",
                ),
                (
                    "time_ns",
                    FieldType::Signed,
                    Some("nanoseconds"),
                    "checked integer projection relative to the trace header origin",
                ),
                (
                    "uncertainty_ns",
                    FieldType::Unsigned,
                    Some("nanoseconds"),
                    "projection resolution; does not bound alignment to another source",
                ),
                (
                    "stack",
                    nullable(FieldType::Unsigned),
                    None,
                    "source-local stack graph root",
                ),
                (
                    "payload",
                    FieldType::Object,
                    None,
                    "all supported decoded event payload fields",
                ),
            ],
        ),
    ]
}
