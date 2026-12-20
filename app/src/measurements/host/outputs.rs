use super::{Grant, Plan, Result, ensure};
use crate::{
    Error, measurements,
    probe::{Collector, ProbePlan},
};
use hunin_core::records::{CustomSchemas, FieldType, RecordSchema, SourceDefinition};
use hunin_runtimes::{RuntimeKind, sdk::Runtime};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn contract(def: &Value, schemas: &[RecordSchema]) -> Result<Vec<RecordSchema>> {
    let mut selected = vec![];
    let quantities = def["quantities"].as_object().unwrap().values();
    let checks = def["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["mode"] == "record_equals");
    for q in quantities.chain(checks) {
        if q.get("version").is_none() {
            // the full declaration has already checked predicates, units and expectations.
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
    // a one-off can check the application result without declaring a metric.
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

fn schemas(plan: &Plan, driver: &Value) -> Result<Vec<RecordSchema>> {
    let kind = &driver["kind"];
    match plan {
        Plan::Probe(plan) => {
            ensure(
                kind == "probe" || (kind == "capture" && plan.browser.is_some()),
                "probe driver",
            )?;
            let mode = plan.select(
                if kind == "capture" {
                    None
                } else {
                    Some(serde_json::from_value(driver["collector"].clone())?)
                },
                driver["function"].as_str(),
            )?;
            ensure(
                plan.runtime != Runtime::Executable
                    || plan.executable == plan.workload
                    || plan
                        .context
                        .as_ref()
                        .is_some_and(|cx| cx.compiler.is_some()),
                "compiled workload",
            )?;
            Ok(plan.schemas(mode, kind == "probe"))
        }
        Plan::Capture {
            runtime,
            xdebug_extension,
            ..
        } => {
            ensure(
                kind == "capture" && (*runtime == RuntimeKind::PHP) == xdebug_extension.is_some(),
                "capture driver",
            )?;
            Ok(runtime.schemas(false, false))
        }
        Plan::Native(plan) => {
            ensure(
                kind == "native"
                    && plan.timeout_ms > 0
                    && plan.directory.is_absolute()
                    && Instant::now()
                        .checked_add(Duration::from_millis(plan.timeout_ms))
                        .is_some(),
                "native driver",
            )?;
            Ok(hunin_platforms::native::Profile::schemas())
        }
        Plan::Import(decoder) => {
            ensure(
                kind == "import" && driver["sha256"] == decoder.sha256,
                "decoder identity",
            )?;
            Ok(decoder.schemas.clone())
        }
    }
}

impl Grant {
    pub(super) fn outputs(&self, def: &Value) -> Result<(Vec<RecordSchema>, CustomSchemas)> {
        let mut available = schemas(&self.plan, &def["driver"])?;
        let custom = measurements::custom_schemas(def)?;
        if !custom.is_empty() {
            ensure(measurements::name(&self.source_role, 256), "source role")?;
            match &self.plan {
                Plan::Probe(plan) if def["driver"]["kind"] == "probe" => {
                    plan.validate_schemas(
                        serde_json::from_value(def["driver"]["collector"].clone())?,
                        &def["schemas"],
                    )?;
                }
                Plan::Import(_) => {
                    for (name, contract) in custom.iter() {
                        ensure(
                            available.iter().filter(|s| &s.name == name).count() == 1
                                && available.contains(&contract.projection(name)),
                            "decoder projection",
                        )?;
                    }
                    available.retain(|s| custom.get(&s.name).is_none());
                    SourceDefinition {
                        id: "import".into(),
                        target: None,
                        schemas: available.clone(),
                        clocks: vec![],
                        interpretation: "measurement.import".into(),
                        metadata: json!({}),
                    }
                    .with_custom_schemas(custom.clone())?;
                }
                _ => return Err(Error::Invalid("unsupported custom recorder")),
            }
        }
        let mut schemas = contract(def, &available)?;
        schemas.extend(custom.iter().map(|(name, c)| c.projection(name)));
        Ok((schemas, custom))
    }

    pub(super) fn source_roles(&self, def: &Value, custom: &CustomSchemas) -> Result<Value> {
        let role = match self.plan {
            Plan::Probe(_) | Plan::Capture { .. } => "collection",
            Plan::Native(_) | Plan::Import(_) => "source",
        };
        let mut roles = json!({});
        if !custom.is_empty() {
            roles[&self.source_role] = json!(role);
        }
        for q in def["quantities"]
            .as_object()
            .unwrap()
            .values()
            .chain(def["checks"].as_array().unwrap())
        {
            if let Some(source) = q["source"].as_str() {
                ensure(source == self.source_role, "unbound source role")?;
                roles[source] = json!(role);
            }
        }
        Ok(roles)
    }
}
