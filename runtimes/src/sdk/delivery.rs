//! Custom rows are validated and committed together, separately from the probe output.
use crate::{Error, Result, record};
use hunin_core::records::{CustomSchemas, Record};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Status {
    retained: u64,
    dropped: u64,
    complete: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Section {
    rows: Vec<(String, Value)>,
    status: BTreeMap<String, Status>,
}

#[derive(Debug)]
pub struct Delivery {
    pub records: Vec<Record>,
    status: BTreeMap<String, Status>,
}

impl Delivery {
    pub(super) fn decode(bytes: &[u8], subject: &str) -> Result<Self> {
        let value = hunin_core::knowledge::parse(bytes).map_err(|_| {
            Error("invalid custom JSON, duplicate key or out-of-range number".into())
        })?;
        let section: Section = serde_json::from_value(value)
            .map_err(|_| Error("invalid custom call or report layout".into()))?;
        if section.rows.len() > 256 || section.status.is_empty() || section.status.len() > 64 {
            return Err(Error("custom report count limit".into()));
        }
        let mut counts = BTreeMap::new();
        let mut records = Vec::with_capacity(section.rows.len());
        for (i, (name, payload)) in section.rows.into_iter().enumerate() {
            if !section.status.contains_key(&name) {
                return Err(Error(format!("missing custom status for row {i}")));
            }
            *counts.entry(name.clone()).or_insert(0u64) += 1;
            records.push(record(format!("sdk-custom-{i}"), &name, subject, payload));
        }
        for (name, status) in &section.status {
            if counts.get(name).copied().unwrap_or_default() != status.retained
                || status.retained.checked_add(status.dropped).is_none()
            {
                return Err(Error("inconsistent custom row count".into()));
            }
        }
        Ok(Self {
            records,
            status: section.status,
        })
    }

    pub fn validate(&self, schemas: &CustomSchemas) -> Result<()> {
        if schemas.iter().count() != self.status.len() {
            return Err(Error("unexpected custom schema count".into()));
        }
        for (name, schema) in schemas.iter() {
            let status = self
                .status
                .get(name)
                .ok_or_else(|| Error(format!("missing custom status for {name}")))?;
            if !schema.many()
                && (status.retained + status.dropped > 1
                    || status.complete != (status.retained == 1))
            {
                return Err(Error(format!("inconsistent singleton status for {name}")));
            }
        }
        for (index, row) in self.records.iter().enumerate() {
            let schema = schemas
                .get(&row.schema)
                .ok_or_else(|| Error("undeclared custom schema".into()))?;
            schema
                .validate(&row.schema, index, &row.payload)
                .map_err(|e| Error(e.to_string()))?;
        }
        Ok(())
    }

    pub fn status(&self) -> Value {
        serde_json::json!(self.status)
    }

    pub fn complete(&self) -> bool {
        self.status.values().all(|s| s.complete && s.dropped == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_all_rows_and_status_against_the_approved_contract() {
        let schemas = CustomSchemas::parse(
            &json!({"one":{"a":"unsigned"},"stream":{"$many":{"flag":"boolean"}}}),
        )
        .unwrap();
        let mut report = json!({
            "rows":[["one",{"a":0}],["stream",{"flag":true}]],
            "status":{"one":{"retained":1,"dropped":0,"complete":true},"stream":{"retained":1,"dropped":0,"complete":false}}
        });
        let read = |value: &Value| {
            let delivery = Delivery::decode(&serde_json::to_vec(value).unwrap(), "test")?;
            delivery.validate(&schemas)?;
            Ok::<_, Error>(delivery)
        };
        assert!(!read(&report).unwrap().complete());
        report["status"]["stream"]["complete"] = json!(true);
        assert!(read(&report).unwrap().complete());
        for (path, value) in [
            ("/rows/1/1/flag", json!(0)),
            ("/rows/1/0", json!("other")),
            ("/status/one/retained", json!(0)),
            ("/status/one/dropped", json!(1)),
            ("/status/stream/dropped", json!(u64::MAX)),
            ("/status/one/complete", json!(false)),
        ] {
            let mut invalid = report.clone();
            *invalid.pointer_mut(path).unwrap() = value;
            assert!(read(&invalid).is_err(), "{path}");
        }
    }

    #[test]
    fn custom_parse_errors_preserve_the_application_result() {
        for payload in [r#"{"a":1,"a":2}"#, r#"{"a":18446744073709551616}"#] {
            let input=r#"{"version":1,"duration_ns":0,"dropped":0,"events":[],"output":true,"custom":{"rows":[["one",PAYLOAD]],"status":{"one":{"retained":1,"dropped":0,"complete":true}}}}"#.replace("PAYLOAD",payload);
            let extraction =
                super::super::decode(input.as_bytes(), "subject", Default::default()).unwrap();
            assert!(extraction.custom.unwrap().is_err());
            assert_eq!(extraction.records[0].payload["output"], true);
        }
    }
}
