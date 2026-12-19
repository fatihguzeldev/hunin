use crate::schema;
use hunin_core::records::{FieldType, RecordSchema};

pub fn schemas() -> Vec<RecordSchema> {
    vec![
        schema(
            "pprof.string",
            "source dictionary entry for a profile with an externalized string table",
            &[
                ("index", FieldType::Unsigned, None, "zero-based table index"),
                ("text", FieldType::String, None, "exact source string"),
            ],
        ),
        schema(
            "pprof.profile",
            "pprof aggregate profile and its declared sample value units",
            &[
                (
                    "sample_types",
                    FieldType::Array,
                    None,
                    "ordered value types and units",
                ),
                (
                    "duration_nanos",
                    FieldType::Signed,
                    Some("ns"),
                    "source duration; not per-sample event time",
                ),
                (
                    "period",
                    FieldType::Signed,
                    None,
                    "period in declared period_type units",
                ),
            ],
        ),
        schema(
            "pprof.function",
            "pprof source function dictionary",
            &[
                (
                    "id",
                    FieldType::Unsigned,
                    None,
                    "source-local nonzero function id",
                ),
                ("name", FieldType::String, None, "source symbol name"),
                (
                    "filename",
                    FieldType::String,
                    None,
                    "source file from runtime symbolization",
                ),
            ],
        ),
        schema(
            "pprof.mapping",
            "pprof image mapping and build identity",
            &[
                ("id", FieldType::Unsigned, None, "source mapping id"),
                (
                    "build_id",
                    FieldType::String,
                    None,
                    "producer build identity; empty is unknown",
                ),
            ],
        ),
        schema(
            "pprof.location",
            "pprof instruction address with ordered inline frames",
            &[
                ("id", FieldType::Unsigned, None, "source location id"),
                (
                    "address",
                    FieldType::Unsigned,
                    None,
                    "source virtual address",
                ),
                (
                    "lines",
                    FieldType::Array,
                    None,
                    "inline callee first; preserves source line/column",
                ),
            ],
        ),
        schema(
            "pprof.sample",
            "pprof aggregate leaf-first stack with typed values and labels",
            &[
                (
                    "location_ids",
                    FieldType::Array,
                    None,
                    "ordered leaf-first location ids",
                ),
                (
                    "values",
                    FieldType::Array,
                    None,
                    "signed values in profile sample_types units",
                ),
                (
                    "labels",
                    FieldType::Array,
                    None,
                    "all string/numeric label values and units",
                ),
            ],
        ),
    ]
}
