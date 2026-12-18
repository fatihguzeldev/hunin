use super::{Result, ensure};
use crate::{
    Error, measurements,
    probe::{Collector, ProbePlan},
};
use hunin_core::records::{FieldType, RecordSchema};
use serde_json::{Value, json};

pub(super) fn contract(def: &Value, schemas: &[RecordSchema]) -> Result<Vec<RecordSchema>> {
    let mut selected = vec![];
    let quantities = def["quantities"].as_object().unwrap().values();
    let checks = def["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["mode"] == "record_equals");
    for q in quantities.chain(checks) {
        if q.get("version").is_none() {
            // The full declaration has already checked predicates, units and expectations.
            continue;
        }
        let mut matched = schemas
            .iter()
            .filter(|s| q["schema"] == s.name && q["version"] == s.version);
        let schema = matched
            .next()
            .ok_or(Error::Invalid("unsupported source schema"))?;
        ensure(matched.next().is_none(), "ambiguous schema")?;
        if !selected.contains(schema) {
            selected.push(schema.clone());
        }
        for (field, value) in q["where"].as_object().unwrap() {
            let spec = schema
                .fields
                .get(field)
                .ok_or(Error::Invalid("unknown predicate field"))?;
            ensure(
                spec.kind.supports_equality() && spec.kind.accepts(value),
                "invalid predicate",
            )?;
        }
        if let Some(field) = q["field"].as_str() {
            let spec = schema
                .fields
                .get(field)
                .ok_or(Error::Invalid("unknown result field"))?;
            if q.get("derive").is_some() {
                ensure(
                    matches!(
                        spec.kind,
                        FieldType::Signed | FieldType::Unsigned | FieldType::Float
                    ),
                    "non-numeric field",
                )?;
                let valid = match (&spec.unit, schema.name.as_str(), field) {
                    (Some(unit), _, _) => q["unit"] == *unit,
                    (None, "sdk.event", "value") => q["where"]["unit"] == q["unit"],
                    (None, "native.sample", "weight") => q["where"]["weight_unit"] == q["unit"],
                    _ => false,
                };
                ensure(valid, "unit unavailable or incompatible")?;
            }
        }
    }
    Ok(selected)
}

pub fn validate_probe_outputs(
    plan: &ProbePlan,
    collector: Collector,
    intent: &Value,
) -> Result<()> {
    let custom = measurements::custom_schemas(intent)?;
    let outputs = json!({"quantities":intent.get("quantities").cloned().unwrap_or(json!({})), "checks":intent.get("checks").cloned().unwrap_or(json!([]))});
    // A one-off can check the application result without declaring a metric.
    if intent.get("quantities").is_none() && custom.is_empty() {
        measurements::validate_checks(&outputs, &custom)?;
    } else {
        measurements::validate_outputs(&outputs, &custom)?;
    }
    for spec in outputs["quantities"]
        .as_object()
        .unwrap()
        .values()
        .chain(outputs["checks"].as_array().unwrap())
    {
        ensure(
            spec.get("source").is_none_or(|v| v == "probe"),
            "unbound source role",
        )?;
    }
    contract(&outputs, &plan.schemas(collector, true))?;
    Ok(())
}
