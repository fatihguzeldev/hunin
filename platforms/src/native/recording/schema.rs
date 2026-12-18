use crate::native::Profile;
use hunin_core::records::{FieldType, RecordSchema};

fn schema(name: &str, fields: &[(&str, FieldType, &str)]) -> RecordSchema {
    crate::recording::schema(
        name,
        &format!("{name}; source-specific evidence, not inferred operation ownership"),
        fields,
    )
}

impl Profile {
    pub fn schemas() -> Vec<RecordSchema> {
        vec![
            schema(
                "native.capture",
                &[
                    ("producer", FieldType::String, "actual recording producer"),
                    (
                        "format",
                        FieldType::String,
                        "source format and decoder interpretation",
                    ),
                    (
                        "issues",
                        FieldType::Array,
                        "loss, unsupported content and interpretation limits discovered during recording/extraction",
                    ),
                    (
                        "metadata",
                        FieldType::Object,
                        "final source-specific recording configuration and interpretation; lifecycle events have their own rows",
                    ),
                ],
            ),
            schema(
                "native.event",
                &[
                    (
                        "provider",
                        FieldType::String,
                        "source lifetime/event provider",
                    ),
                    (
                        "timestamp",
                        FieldType::Nullable(Box::new(FieldType::Unsigned)),
                        "original source clock timestamp when present; null means the ABI omitted event time",
                    ),
                    (
                        "properties",
                        FieldType::Object,
                        "source-decoded event properties with explicit unsupported-field entries",
                    ),
                ],
            ),
            schema(
                "native.image",
                &[(
                    "image",
                    FieldType::Object,
                    "loaded image mapping, architecture, identity and relocation",
                )],
            ),
            schema(
                "native.sample",
                &[
                    (
                        "producer_fields",
                        FieldType::Object,
                        "source payload fields, provider version and pointer layout without invented semantics",
                    ),
                    (
                        "instruction_pointer",
                        FieldType::Unsigned,
                        "sampled instruction pointer retained independently of callchain",
                    ),
                    ("process_id", FieldType::Unsigned, "sampled process id"),
                    ("thread_id", FieldType::Unsigned, "sampled thread id"),
                    (
                        "timestamp",
                        FieldType::Unsigned,
                        "exact source clock timestamp",
                    ),
                    ("weight", FieldType::Unsigned, "source sample weight"),
                    ("weight_unit", FieldType::String, "source weight definition"),
                    (
                        "frame_count",
                        FieldType::Unsigned,
                        "number of ordered frame records",
                    ),
                ],
            ),
            schema(
                "native.inline",
                &[
                    (
                        "physical_record",
                        FieldType::String,
                        "source-local frame/aggregate record being expanded",
                    ),
                    (
                        "inline_position",
                        FieldType::Unsigned,
                        "symbolizer inline context order after the physical record's first source site",
                    ),
                    (
                        "site",
                        FieldType::Object,
                        "build-matched inline function and source context; not an additional sample or invocation",
                    ),
                    (
                        "address",
                        FieldType::Unsigned,
                        "same recorded physical instruction pointer",
                    ),
                ],
            ),
            schema(
                "native.frame",
                &[
                    ("sample", FieldType::String, "source-local sample record id"),
                    (
                        "position",
                        FieldType::Unsigned,
                        "callchain order as emitted, including context markers",
                    ),
                    (
                        "frame",
                        FieldType::Object,
                        "address, matched build, source and unresolved reason",
                    ),
                ],
            ),
            schema(
                "native.aggregate",
                &[
                    ("node", FieldType::Unsigned, "producer tree node id"),
                    (
                        "count",
                        FieldType::Unsigned,
                        "inclusive producer count, not nanoseconds",
                    ),
                    (
                        "frame",
                        FieldType::Object,
                        "producer frame with source interpretation",
                    ),
                ],
            ),
        ]
    }
}
