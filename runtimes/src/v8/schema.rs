use crate::schema;
use hunin_core::records::{Clock, FieldType};

pub fn schemas() -> Vec<hunin_core::records::RecordSchema> {
    vec![
        schema(
            "v8.profile",
            "profile header and source-native extension fields",
            &[
                (
                    "startTime",
                    FieldType::Float,
                    Some("microseconds"),
                    "profile source clock start",
                ),
                (
                    "endTime",
                    FieldType::Float,
                    Some("microseconds"),
                    "profile source clock end",
                ),
            ],
        ),
        schema(
            "v8.node",
            "profile call-tree node; not a call invocation",
            &[
                (
                    "id",
                    FieldType::Unsigned,
                    None,
                    "source-local node identity",
                ),
                (
                    "callFrame",
                    FieldType::Object,
                    None,
                    "original function, script, and generated position",
                ),
            ],
        ),
        schema(
            "v8.edge",
            "call-tree structure; no inferred invocation count",
            &[
                ("parent", FieldType::Unsigned, None, "parent node"),
                ("child", FieldType::Unsigned, None, "child node"),
            ],
        ),
        schema(
            "v8.sample",
            "one retained sampling observation",
            &[
                ("node", FieldType::Unsigned, None, "sampled leaf node"),
                (
                    "delta_us",
                    FieldType::Signed,
                    Some("microseconds"),
                    "source delta from preceding sample or profile start",
                ),
            ],
        ),
        schema(
            "v8.position-tick",
            "source-native line sampling weights",
            &[
                ("node", FieldType::Unsigned, None, "profile node"),
                (
                    "line",
                    FieldType::Unsigned,
                    None,
                    "source-native line convention",
                ),
                (
                    "ticks",
                    FieldType::Unsigned,
                    Some("ticks"),
                    "sampling ticks, not invocation count",
                ),
            ],
        ),
    ]
}

pub fn clocks() -> Vec<Clock> {
    vec![Clock {
        id: "v8-profile".into(),
        ticks_per_second: 1_000_000,
        description: "producer profile clock; origin is producer-specific, with no implicit controller-clock alignment"
            .into(),
    }]
}
