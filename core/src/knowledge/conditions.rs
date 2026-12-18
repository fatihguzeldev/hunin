use super::invalid;
use crate::project::{Result, validate_id};

/// The same condition identifies a measurement control and a premise of a claim.
pub fn validate_condition_key(s: &str) -> Result<()> {
    if !matches!(
        s,
        "build"
            | "mapping"
            | "driver"
            | "dependencies"
            | "input"
            | "config"
            | "runtime"
            | "collector"
            | "caller"
            | "clock"
            | "host"
            | "warmup"
            | "oracle"
            | "consumer"
    ) && !s
        .strip_prefix("project.")
        .is_some_and(|suffix| !suffix.trim().is_empty())
    {
        return Err(invalid("condition"));
    }
    validate_id(s)
}

#[test]
fn project_conditions_share_the_identifier_byte_limit() {
    assert!(validate_condition_key("consumer").is_ok());
    assert!(validate_condition_key("project.consumer").is_ok());
    assert!(validate_condition_key(&format!("project.{}", "ö".repeat(124))).is_ok());
    assert!(validate_condition_key(&format!("project.{}x", "ö".repeat(124))).is_err());
    for key in ["unknown", "project.", "project.  ", "project.a\nb"] {
        assert!(validate_condition_key(key).is_err(), "{key:?}");
    }
}
