//! One case-sensitive Xdebug function or method during the SDK entry point.
use super::{Observation, Probe, Runtime};
use crate::{Error, Extraction, Result, php::php_path, prepared::bounded_file, record};
use hunin_core::records::{FieldType, RecordSchema};
use serde::Deserialize;
use serde_json::json;
use std::path::Path;

pub fn validate(function: &str) -> Result<()> {
    fn identifier(s: &str) -> bool {
        !s.is_empty()
            && !s.as_bytes()[0].is_ascii_digit()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || !b.is_ascii())
            && !s.chars().any(char::is_control)
    }
    let (name, method) = function
        .split_once("::")
        .or_else(|| function.split_once("->"))
        .map_or((function, None), |(name, method)| (name, Some(method)));
    if function.len() > 256
        || !name.split('\\').all(identifier)
        || method.is_some_and(|m| !identifier(m))
        || function.starts_with("xdebug_")
        || function == "hunin_monitor_boundary"
    {
        return Err(Error("expected a case-sensitive PHP function, Class::method or Class->method up to 256 bytes".into()));
    }
    Ok(())
}

pub fn prepare(
    executable: &Path,
    workload: &Path,
    area: &Path,
    xdebug: &Path,
    function: &str,
) -> Result<Probe> {
    validate(function)?;
    if !xdebug.is_absolute()
        || !xdebug.is_file()
        || super::launch::as_string(xdebug)?.contains(['\n', '\r', '"'])
    {
        return Err(Error(
            "expected an absolute Xdebug extension file path without quotes or line breaks".into(),
        ));
    }
    let mut probe = super::prepare(Runtime::Php, executable, workload, area)?;
    probe.observation = Observation::Monitor;
    probe.launch.args.splice(
        0..0,
        [
            "-n".into(),
            "-d".into(),
            format!("zend_extension={}", php_path(xdebug)),
            "-d".into(),
            "xdebug.control_socket=off".into(),
        ],
    );
    probe.launch.environment.extend([
        ("XDEBUG_MODE".into(), "develop".into()),
        ("HUNIN_PHP_MONITOR".into(), function.into()),
    ]);
    Ok(probe)
}

pub fn schema() -> RecordSchema {
    crate::schema(
        "php.monitor",
        "Xdebug named-call count during run(h), case-sensitive and buffered per hit",
        &[
            ("function", FieldType::String, None, "selected Xdebug name"),
            (
                "calls",
                FieldType::Unsigned,
                Some("count"),
                "observed matching calls",
            ),
        ],
    )
}

pub fn extract(path: &Path, subject: &str, result: &mut Extraction, function: &str) -> Result<()> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Count {
        function: String,
        calls: u64,
    }
    let bytes = bounded_file(path, result.limits.max_input_bytes.min(2048))?;
    let data: Count = serde_json::from_slice(&bytes)
        .map_err(|e| Error(format!("invalid PHP monitor report: {e}")))?;
    if data.function != function {
        return Err(Error("PHP monitor function mismatch".into()));
    }
    let mut row = record(
        "php-monitor".into(),
        "php.monitor",
        subject,
        json!({"function":function,"calls":data.calls}),
    );
    row.function = Some(function.into());
    result.push(row)
}
