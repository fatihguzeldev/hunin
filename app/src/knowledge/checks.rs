use super::{Calculation, invalid, limit};
use hunin_core::{
    compare::CheckOutcome,
    project::{Reference, Result},
    query::{Context, Origin, QueryLimits},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

impl Calculation<'_> {
    pub(super) fn checks(
        &mut self,
        run: &Reference,
        launch: &Value,
        definition: &Value,
        view: u64,
    ) -> Result<Vec<Value>> {
        let mut checks = Vec::new();
        let report = &launch["result"]["application_report"];
        for check in definition["checks"].as_array().into_iter().flatten() {
            let (input, actual, reason) = if check["mode"] == "record_equals" {
                let slice = self.slice(run, launch, check, view, true, false)?;
                let reason =
                    if slice.result["coverage"] != "complete" && slice.result["reason"].is_null() {
                        json!("incomplete")
                    } else {
                        slice.result["reason"].clone()
                    };
                (slice.input, Some(slice.result["value"].clone()), reason)
            } else if report["run"] == run.id && launch["result"].get("parser_success").is_none() {
                let r = json!({"kind":"record","run":run.id,"source":report["source"],"id":report["id"],"view":view});
                let record = self.read(&r)?;
                let output = record["payload"].get("output").cloned();
                let reason = if launch["result"]["application_success"] == true {
                    Value::Null
                } else {
                    json!("application did not succeed")
                };
                (r, output, reason)
            } else {
                (Value::Null, None, json!("missing report"))
            };
            let reason = if actual.is_none() {
                json!("missing output")
            } else {
                reason
            };
            let outcome = if !reason.is_null() {
                "missing"
            } else if actual.as_ref() == Some(&check["expected"]) {
                "passed"
            } else {
                "failed"
            };
            let mut expectation = launch["arguments"]["measurement"]["definition"].clone();
            if expectation.is_null() {
                // one-off checks have no method entry. bind the rule to its declared
                // record contract, without using the actual output or run identity.
                let rule = json!([check, input["schema_digest"], input["field"]]);
                let digest = Sha256::digest(serde_json::to_vec(&rule)?);
                expectation = json!({"sha256":format!("{digest:x}")});
            }
            checks.push(
                json!({"scope":check["scope"],"outcome":outcome,"reason":reason,"input":input,
                "expectation":expectation,"mechanism":"computed"}),
            );
        }
        checks.extend(self.independent(run, view)?);
        let mut scopes = BTreeMap::new();
        for check in &checks {
            let scope = check["scope"]
                .as_str()
                .ok_or_else(|| invalid("check scope"))?
                .to_owned();
            let (outcomes, count) = scopes.entry(scope).or_insert((BTreeSet::new(), 0));
            outcomes.insert(check["outcome"].clone().to_string());
            if check["mechanism"] == "reported" {
                *count += 1;
            }
        }
        for check in &mut checks {
            let (outcomes, count) = &scopes[check["scope"].as_str().unwrap()];
            check["conflict"] = json!(outcomes.len() > 1 || *count > 1);
        }
        Ok(checks)
    }

    pub(super) fn independent(&mut self, run: &Reference, view: u64) -> Result<Vec<Value>> {
        let mut leaves = BTreeMap::new();
        let mut cursor = None;
        loop {
            let page = self.store.project().contexts(
                run,
                Some(view),
                QueryLimits {
                    max_rows: 256,
                    max_bytes: 4 * 1024 * 1024,
                },
                cursor.as_ref(),
            )?;
            for row in page.contexts {
                self.authorize(
                    &json!({"kind":"context","run":run.id,"id":row.value.id,"view":view}),
                )?;
                self.charge(row.value.bytes)?;
                let ctx = row.context.ok_or_else(|| limit("check size"))?;
                // context pages contain effective leaves only. the original
                // check owns the scope even when a correction changes its name.
                let mut root = ctx.clone();
                let mut valid = true;
                while let Some(id) = &root.corrects {
                    let r = json!({"kind":"context","run":run.id,"id":id,"view":view});
                    let parent: Context = serde_json::from_value(self.read(&r)?)?;
                    valid &= parent.origin == Origin::Contributed
                        && parent.value["scope"] == root.value["scope"];
                    root = parent;
                }
                if root.subject != "hunin.output-check" {
                    continue;
                }
                let scope = root.value["scope"].as_str().unwrap_or("invalid check");
                let outcome = if valid
                    && ctx.origin == Origin::Contributed
                    && ctx.value["scope"] == scope
                    && matches!(
                        ctx.value["outcome"].as_str(),
                        Some("passed" | "failed" | "missing")
                    ) {
                    ctx.value["outcome"].clone()
                } else {
                    json!("missing")
                };
                leaves.insert(
                    ctx.id.clone(),
                    json!({"scope":scope,"outcome":outcome,"mechanism":"reported",
                    "input":{"kind":"context","run":run.id,"id":ctx.id,"view":view}}),
                );
                if leaves.len() > 256 {
                    return Err(limit("checks"));
                }
            }
            cursor = page.continuation;
            if cursor.is_none() {
                break;
            }
        }
        Ok(leaves.into_values().collect())
    }
}

impl Calculation<'_> {
    pub(crate) fn capture_checks(
        &mut self,
        run: &Reference,
        view: u64,
    ) -> Result<BTreeMap<String, CheckOutcome>> {
        let launch = self.launch(run, view)?;
        let definition = self.definition(&launch)?;
        let checks = self.checks(run, &launch, &definition, view)?;
        Ok(trial_checks(&checks))
    }
}
pub(super) fn trial_checks(checks: &[Value]) -> BTreeMap<String, CheckOutcome> {
    let mut required_output_checks = BTreeMap::new();
    for check in checks {
        let expectation = &check["expectation"];
        let scope = json!([check["scope"], expectation["id"], expectation["sha256"]]).to_string();
        let verdict = match check["outcome"].as_str() {
            Some("failed") => CheckOutcome::Failed,
            Some("passed") if check["mechanism"] == "computed" && check["conflict"] == false => {
                CheckOutcome::Passed
            }
            _ => CheckOutcome::Missing,
        };
        required_output_checks.insert(scope, verdict);
    }
    required_output_checks
}
