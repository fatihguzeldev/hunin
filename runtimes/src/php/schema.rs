use crate::schema;
use hunin_core::records::{FieldType, RecordSchema};

pub fn schemas() -> Vec<RecordSchema> {
    vec![
        schema(
            "xdebug.profile",
            "xdebug cachegrind header and finalization evidence",
            &[
                (
                    "creator",
                    FieldType::String,
                    None,
                    "producer identity supplied by the profile",
                ),
                (
                    "events",
                    FieldType::Array,
                    None,
                    "ordered original event definitions",
                ),
                (
                    "headers",
                    FieldType::Array,
                    None,
                    "original header keys and values",
                ),
                (
                    "summary",
                    FieldType::Array,
                    None,
                    "original summary costs; not a sum of self costs",
                ),
                (
                    "complete",
                    FieldType::Boolean,
                    None,
                    "summary and all pending call associations were present",
                ),
            ],
        ),
        schema(
            "xdebug.file",
            "source-owned compressed file identities",
            &[
                (
                    "id",
                    FieldType::Unsigned,
                    None,
                    "source-local file reference",
                ),
                (
                    "name",
                    FieldType::String,
                    None,
                    "original file name or php:internal",
                ),
            ],
        ),
        schema(
            "xdebug.function",
            "source-owned compressed function identities",
            &[
                (
                    "id",
                    FieldType::Unsigned,
                    None,
                    "source-local function reference",
                ),
                ("name", FieldType::String, None, "original function name"),
            ],
        ),
        schema(
            "xdebug.cost",
            "per-entry exclusive profile costs at the supplied declaration line",
            &[
                (
                    "during_work",
                    FieldType::Nullable(Box::new(FieldType::Boolean)),
                    None,
                    "self cost returned between helper boundaries, null without boundaries",
                ),
                ("file", FieldType::String, None, "supplied source file"),
                (
                    "function",
                    FieldType::String,
                    None,
                    "supplied function name",
                ),
                (
                    "line",
                    FieldType::Unsigned,
                    Some("source line"),
                    "one-based declaration position supplied by xdebug",
                ),
                (
                    "time_10ns",
                    FieldType::Unsigned,
                    Some("10ns"),
                    "exclusive profiler elapsed cost, not process cpu time",
                ),
                (
                    "memory_bytes",
                    FieldType::Unsigned,
                    Some("bytes"),
                    "nonnegative Zend allocation cost supplied by xdebug, not process rss",
                ),
            ],
        ),
        schema(
            "xdebug.call",
            "call counts and inclusive costs supplied by xdebug",
            &[
                (
                    "caller_file",
                    FieldType::String,
                    None,
                    "supplied caller file",
                ),
                (
                    "caller_function",
                    FieldType::String,
                    None,
                    "supplied caller function",
                ),
                (
                    "caller_cost",
                    FieldType::String,
                    None,
                    "source-local exclusive record belonging to this call list",
                ),
                (
                    "callee_file",
                    FieldType::String,
                    None,
                    "supplied callee file",
                ),
                (
                    "callee_function",
                    FieldType::String,
                    None,
                    "supplied callee function",
                ),
                (
                    "line",
                    FieldType::Unsigned,
                    Some("source line"),
                    "supplied caller-side call position",
                ),
                (
                    "calls",
                    FieldType::Unsigned,
                    Some("calls"),
                    "call count supplied by the association",
                ),
                (
                    "target_positions",
                    FieldType::Array,
                    None,
                    "all original target-position values; zero does not identify a source statement",
                ),
                (
                    "time_10ns",
                    FieldType::Unsigned,
                    Some("10ns"),
                    "inclusive profiler elapsed cost of the association",
                ),
                (
                    "memory_bytes",
                    FieldType::Unsigned,
                    Some("bytes"),
                    "inclusive nonnegative Zend allocation cost supplied by xdebug",
                ),
            ],
        ),
    ]
}
