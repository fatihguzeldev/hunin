//! Keep the declared population and the output that determined each verdict.
//! The stream stays independently inspectable. No second unbounded row list.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub fn scopes(plan: &Value) -> Result<Value> {
    let checks = &plan["checks"]["sdk"];
    let mut scopes = json!({});
    if let Some(fields) = checks.as_object() {
        for name in fields.keys() {
            ensure!(!name.is_empty(), "empty SDK check name");
            scopes[name] = json!("latest");
        }
    }
    if let Some(settings) = plan.get("sdk_check_scope") {
        for (name, scope) in settings
            .as_object()
            .context("expected a scope per SDK check")?
        {
            ensure!(scopes.get(name).is_some(), "undeclared SDK check {name}");
            ensure!(
                matches!(scope.as_str(), Some("one" | "all" | "latest")),
                "invalid SDK check scope for {name}"
            );
            scopes[name] = scope.clone();
        }
    }
    Ok(scopes)
}

#[derive(Default)]
pub(crate) struct Outputs(BTreeMap<String, Output>);

struct Output {
    expected: Value,
    scope: String,
    count: u64,
    mismatches: u64,
    selected: Option<Value>,
}

impl Outputs {
    pub(crate) fn declared(preview: &Value) -> Self {
        let mut outputs = Self::default();
        if let Some(fields) = preview["checks"]["sdk"].as_object() {
            for (name, value) in fields {
                outputs.0.insert(
                    name.clone(),
                    Output {
                        expected: value.clone(),
                        scope: preview["sdk_check_scope"][name]
                            .as_str()
                            .unwrap_or("latest")
                            .into(),
                        count: 0,
                        mismatches: 0,
                        selected: None,
                    },
                );
            }
        }
        outputs
    }

    // Only advance after the project accepted this row.
    pub(crate) fn reference(&self, row: &Value, ordinal: u64) -> Option<Value> {
        if !self.0.contains_key(row["name"].as_str()?) {
            return None;
        }
        Some(
            json!({"ordinal":ordinal,"event_id":row["event_id"],"kind":row["kind"],
            "producer":row["producer"],"sequence":row["sequence"],"unit":row["unit"],
            "worker":row["worker"],"task":row["task"],"operation":row["operation"]}),
        )
    }

    pub(crate) fn accept(&mut self, name: &str, value: Value, reference: Value) {
        let output = self
            .0
            .get_mut(name)
            .expect("reference is for a declared check");
        output.count += 1;
        if output.scope == "latest" || output.mismatches == 0 {
            output.selected = Some(json!({"value":value,"reference":reference}));
        }
        output.mismatches += u64::from(value != output.expected);
    }

    pub(crate) fn verdict(&self, key: &str, complete: bool) -> Value {
        let output = &self.0[key];
        let matched = output
            .selected
            .as_ref()
            .is_some_and(|v| v["value"] == output.expected);
        let verdict = match output.scope.as_str() {
            "one" if output.count > 1 => "conflicting",
            "one" | "all" if output.mismatches > 0 => "failed",
            "one" | "all" if !complete => "unavailable",
            _ if output.count == 0 => "unavailable",
            _ if matched => "passed",
            _ => "failed",
        };
        let selected = output.selected.as_ref().unwrap_or(&Value::Null);
        json!({"name":format!("sdk.{key}"),"expected":output.expected,"actual":selected["value"],
            "passed":verdict=="passed","verdict":verdict,"scope":output.scope,"rule":"sdk.value.equal/1",
            "source":"sdk","accepted_values":output.count,"unequal_values":output.mismatches,
            "selected":selected["reference"],"exited_with_clean_stream":complete})
    }
}
