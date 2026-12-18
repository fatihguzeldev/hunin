use super::{Binding, Grant, Plan, Result, decoder::IMPORT_TIMEOUT, ensure, outputs::contract};
use crate::{
    Error,
    measurements::{condition_key, condition_value, custom_schemas, name, validate},
};
use hunin_core::{
    knowledge::Store,
    project::Project,
    records::{RecordSchema, SourceDefinition},
};
use hunin_runtimes::{RuntimeKind, sdk::Runtime};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

fn fingerprint(value: &Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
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
                plan.runtime != Runtime::Executable || plan.executable == plan.workload,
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

impl Plan {
    fn identity(&self) -> Value {
        match self {
            Plan::Probe(plan) => json!(plan),
            Plan::Capture { runtime, .. } => json!({"runtime": format!("{runtime:?}")}),
            Plan::Native(plan) => json!(plan),
            Plan::Import(decoder) => json!({"sha256": decoder.sha256, "format": decoder.format}),
        }
    }
}

impl Binding {
    pub fn approve(
        store: &Store,
        host: &str,
        definition: &Value,
        case: &str,
        mut grant: Grant,
    ) -> Result<Self> {
        store.authorize(definition)?;
        let entry = store.resolve(definition)?;
        let def = &entry["body"]["definition"];
        validate(def)?;
        ensure(
            name(host, 256)
                && entry["kind"] == "capability"
                && def["cases"].get(case).is_some()
                && name(&grant.effects, 4096),
            "host, case or effects",
        )?;
        let mut available = schemas(&grant.plan, &def["driver"])?;
        let custom = custom_schemas(def)?;
        if !custom.is_empty() {
            ensure(name(&grant.source_role, 256), "source role")?;
            match &grant.plan {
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
        let pinned = grant.pin_inputs()?;
        let plan = grant.plan.identity();
        let mut verified = json!({});
        for (key, (_, digest)) in &pinned {
            if condition_key(key) {
                verified[key] = json!({"sha256":digest});
            }
        }
        let mut conditions = def["cases"][case]["expected"].clone();
        for (key, value) in &grant.conditions {
            ensure(
                condition_key(key)
                    && condition_value(value)
                    && conditions.get(key).is_none_or(|v| v == value),
                "invalid host condition",
            )?;
            conditions[key] = value.clone();
        }
        for (key, value) in verified.as_object().unwrap() {
            ensure(
                conditions.get(key).is_none_or(|v| v == value),
                "file identity differs from case",
            )?;
            conditions[key] = value.clone();
        }
        for variable in def["variables"].as_array().unwrap() {
            ensure(
                conditions.get(variable.as_str().unwrap()).is_some(),
                "unbound variable",
            )?;
        }
        let mut roles = json!({});
        if !custom.is_empty() {
            roles[&grant.source_role] = json!(if matches!(grant.plan, Plan::Probe(_)) {
                "collection"
            } else {
                "source"
            });
        }
        for q in def["quantities"]
            .as_object()
            .unwrap()
            .values()
            .chain(def["checks"].as_array().unwrap())
        {
            if let Some(source) = q["source"].as_str() {
                ensure(source == grant.source_role, "unbound source role")?;
                roles[source] = json!(match grant.plan {
                    Plan::Probe(_) | Plan::Capture { .. } => "collection",
                    _ => "source",
                });
            }
        }
        let timeout = match &grant.plan {
            Plan::Native(p) => p.timeout_ms,
            Plan::Import(_) => IMPORT_TIMEOUT.as_millis() as u64,
            _ => 60000,
        };
        let mut effects = json!({"boundary":grant.effects,"timeout_ms":timeout,"cost":"unknown","preparation":"verify protected inputs","writes":"project evidence and scratch","cleanup":"release scratch or retain pending recovery","interference":"collector and workload dependent"});
        if matches!(grant.plan, Plan::Native(_)) {
            effects["timeout_scope"] =
                json!("spawn through application exit, excluding profile export");
            effects["cleanup"] = json!(
                "reap main process, stop owned process group or job and collector, release scratch or report pending cleanup. descendants escaping the group are outside scope"
            );
        }
        if matches!(grant.plan, Plan::Import(_)) {
            effects["timeout_scope"] =
                json!("decode and validate up to 256 records and 1 MiB. timeout discards output");
            effects["cleanup"] = json!(
                "wait for the trusted in-process decoder to return. cancellation and timeout cannot forcibly stop the callback"
            );
            effects["writes"] = json!("project evidence");
        }
        let mut frozen = json!({"plan":plan,"files":pinned,"effects":effects,"conditions":conditions,"schemas":schemas});
        if !custom.is_empty() {
            frozen["custom_schemas"] = custom.declarations();
            frozen["roles"] = roles.clone();
        }
        let digest = fingerprint(&frozen)?;
        let mut descriptor = json!({"version":1,"operation":def["operation"],"host":host,"driver":def["driver"],"binding_revision":Project::new_id()?,"plan_sha256":digest,"roles":roles,"schemas":schemas,"conditions":conditions,"verified":verified,"effects":effects,"checks":def["checks"],"case":case});
        if !custom.is_empty() {
            descriptor["custom_schemas"] = custom.declarations();
        }
        Ok(Self {
            project: store.project().binding(),
            host: host.to_owned(),
            entry,
            case: case.to_owned(),
            grant,
            pinned,
            descriptor,
        })
    }

    pub fn plan_sha256(&self) -> &str {
        self.descriptor["plan_sha256"].as_str().unwrap()
    }

    /// Restore only from the host's own durable approval for this exact case and plan.
    pub fn restore_revision(mut self, revision: &str, plan_sha256: &str) -> Result<Self> {
        ensure(
            name(revision, 256) && self.plan_sha256() == plan_sha256,
            "stale binding",
        )?;
        self.descriptor["binding_revision"] = json!(revision);
        Ok(self)
    }

    pub fn revision(&self) -> &str {
        self.descriptor["binding_revision"].as_str().unwrap()
    }
}
