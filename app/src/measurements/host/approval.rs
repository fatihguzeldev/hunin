use super::{Binding, Grant, PinnedInputs, Plan, Result, decoder::IMPORT_TIMEOUT, ensure};
use crate::measurements::{condition_key, condition_value, name, validate};
use hunin_core::{knowledge::Store, project::Project};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn fingerprint(value: &Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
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
        let (schemas, custom) = grant.outputs(def)?;
        let pinned = grant.pin_inputs()?;
        let plan = grant.plan.identity();
        let (conditions, verified) = grant.resolve_conditions(def, case, &pinned)?;
        let roles = grant.source_roles(def, &custom)?;
        let effects = grant.effects();
        let mut frozen = json!({
            "plan": plan,
            "files": pinned,
            "effects": effects,
            "conditions": conditions,
            "schemas": schemas
        });
        if let Plan::Probe(plan) = &grant.plan
            && let Some(cx) = &plan.context
        {
            frozen["context_sha256"] = json!(crate::inputs::context_digest(cx)?);
        }
        if !custom.is_empty() {
            frozen["custom_schemas"] = custom.declarations();
            frozen["roles"] = roles.clone();
        }
        let digest = fingerprint(&frozen)?;
        let mut descriptor = json!({
            "version": 1,
            "operation": def["operation"],
            "host": host,
            "driver": def["driver"],
            "binding_revision": Project::new_id()?,
            "plan_sha256": digest,
            "roles": roles,
            "schemas": schemas,
            "conditions": conditions,
            "verified": verified,
            "effects": effects,
            "checks": def["checks"],
            "case": case
        });
        if let Some(digest) = frozen.get("context_sha256") {
            descriptor["context_sha256"] = digest.clone();
        }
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

    /// restore only from the host's own durable approval for this exact case and plan.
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

impl Grant {
    fn resolve_conditions(
        &self,
        def: &Value,
        case: &str,
        pinned: &PinnedInputs,
    ) -> Result<(Value, Value)> {
        let mut verified = json!({});
        for (key, (_, digest)) in pinned {
            if condition_key(key) {
                verified[key] = json!({"sha256":digest});
            }
        }
        let mut conditions = def["cases"][case]["expected"].clone();
        for (key, value) in &self.conditions {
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
        Ok((conditions, verified))
    }

    fn effects(&self) -> Value {
        let timeout = match &self.plan {
            Plan::Native(p) => p.timeout_ms,
            Plan::Import(_) => IMPORT_TIMEOUT.as_millis() as u64,
            _ => 60000,
        };
        let mut effects = json!({
            "boundary": self.effects,
            "timeout_ms": timeout,
            "cost": "unknown",
            "preparation": "verify protected inputs",
            "writes": "project evidence and scratch",
            "cleanup": "release scratch or retain pending recovery",
            "interference": "collector and workload dependent"
        });
        if let Plan::Probe(plan) = &self.plan
            && let Some(cx) = &plan.context
        {
            effects["preparation"] = json!(if cx.compiler.is_some() {
                "verify declared inputs and build in private scratch"
            } else {
                "verify declared inputs and load project code"
            });
        }
        if matches!(self.plan, Plan::Native(_)) {
            effects["timeout_scope"] =
                json!("spawn through application exit, excluding profile export");
            effects["cleanup"] = json!(
                "reap main process, stop owned process group or job and collector, release scratch or report pending cleanup. descendants escaping the group are outside scope"
            );
        }
        if matches!(self.plan, Plan::Import(_)) {
            effects["timeout_scope"] =
                json!("decode and validate up to 256 records and 1 MiB. timeout discards output");
            effects["cleanup"] = json!(
                "wait for the trusted in-process decoder to return. cancellation and timeout cannot forcibly stop the callback"
            );
            effects["writes"] = json!("project evidence");
        }
        effects
    }
}
