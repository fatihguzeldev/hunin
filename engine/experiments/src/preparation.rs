//! Resolve the largest authorized sequence. The coordinator may skip remaining
//! readiness probes on success. A skipped probe cannot become another trial.
use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Preparation {
    seen: BTreeMap<String, (usize, Value)>,
    pub launches: usize,
    warmed: BTreeMap<(u64, String), (usize, Value)>,
    pub external_operations: usize,
    pub external_wait_ms: u64,
}

impl Preparation {
    // Each external boundary consumes an authorization for participant
    // work, even though it launches no process. Only a persistent process
    // can share a completed warmup. A reset retires its prior preparation.
    pub fn external(&mut self, trial: &mut Value) -> Result<()> {
        let Some(ext) = trial.get("external") else {
            return Ok(());
        };
        let pid = trial["plan"]["pid"].as_u64().context("external PID")?;
        let timeout = ext["timeout_ms"].as_u64().context("external deadline")?;
        let mut count = trial["warmups"].as_u64().context("warmups")? as usize;
        ensure!(
            count > 0 || (ext.get("warmup_scope").is_none() && ext.get("warmup_checks").is_none()),
            "warmup settings require a positive count"
        );
        if let Some(checks) = ext.get("warmup_checks") {
            ensure!(
                checks.as_object().is_some_and(
                    |m| !m.is_empty() && m.keys().all(|k| !k.is_empty() && k != "outcome")
                ),
                "warmup_checks must name expected report values, outcome must always pass"
            );
        }
        let share = match ext
            .get("warmup_scope")
            .map_or(Some("attempt"), Value::as_str)
        {
            Some("attempt") => None,
            Some("target") => Some("target".into()),
            Some("block") => Some(format!("block:{}", trial["block"])),
            Some("case") => Some(format!("case:{}", trial["case"])),
            _ => bail!("unknown warmup scope"),
        };
        if let Some(group) = share {
            let position = trial["position"].as_u64().context("missing position")? as usize;
            let recipe = json!([count, trial["plan"], ext]);
            if let Some((owner, prior)) = self.warmed.get(&(pid, group.clone())) {
                ensure!(*prior == recipe, "shared warmup differs within one scope");
                count = 0;
                trial["warmed_by"] = json!(owner);
                trial["warmups"] = json!(0);
            } else {
                self.warmed.insert((pid, group), (position, recipe));
            }
        }
        if count > 0 && trial.get("preparation").is_none() {
            trial["first_effect"] = json!("attach and wait for warmup");
        }
        self.external_operations += count + 1;
        ensure!(
            self.external_operations <= 10_000,
            "external operation limit exceeded"
        );
        self.external_wait_ms += (count as u64 + 1) * timeout;
        Ok(())
    }

    pub fn resolve(&mut self, case: &Value, trial: &mut Value) -> Result<()> {
        let Some(p) = case.get("preparation") else {
            return Ok(());
        };
        validate_keys(p, &["scope", "reset", "ready", "max_probes", "timeout_ms"])?;
        let scope = p
            .get("scope")
            .map_or(Some("attempt"), Value::as_str)
            .context("invalid preparation scope")?;
        let current = trial["position"].as_u64().unwrap() as usize;
        let group = match scope {
            "attempt" => json!(["attempt", current]),
            "case" => json!(["case", case["name"]]),
            "block" => json!(["block", trial["block"]]),
            "target" => json!([
                "target",
                case["plan"]["pid"]
                    .as_u64()
                    .context("target scope needs a persistent process")?
            ]),
            _ => bail!("unknown preparation scope"),
        }
        .to_string();
        if let Some((owner, prior)) = self.seen.get(&group) {
            ensure!(p == prior, "shared preparation differs within one scope");
            trial["prepared_by"] = json!(owner);
            return Ok(());
        }
        if p.get("reset").is_some() {
            // Commands do not declare which other processes or shared
            // resources they reset. Re-expand the affected preparation in
            // the preview, and charge the original launch limits again.
            self.warmed.clear();
            self.seen.clear();
        }
        self.seen.insert(group, (current, p.clone()));
        let mut phases = vec![];
        for key in ["reset", "ready"] {
            if let Some(plan) = p.get(key) {
                ensure!(
                    plan["argv"].is_array()
                        && plan.get("pid").is_none()
                        && plan.get("gpu").is_none()
                        && plan.get("rolling").is_none()
                        && plan["checks"].as_object().is_some_and(|m| !m.is_empty())
                        && plan["checks"].get("sdk").is_none_or(|checks| {
                            checks.as_object().is_some_and(|m| !m.is_empty())
                        }),
                    "each preparation command requires its own output checks and a fresh execution"
                );
                let attempts = if key == "ready" {
                    count(p, "max_probes", 1)?
                } else {
                    1
                };
                ensure!(attempts > 0, "at least one probe is required");
                if key == "ready" {
                    ensure!(
                        ["stdout", "stderr", "sdk"]
                            .iter()
                            .any(|k| plan["checks"].get(k).is_some()),
                        "readiness needs an observable property beyond exit"
                    );
                }
                self.launches += attempts;
                phases.push(json!({"phase":key,"plan":plan,"max_attempts":attempts}));
            }
        }
        ensure!(
            !phases.is_empty() && (p.get("ready").is_some() || p.get("max_probes").is_none()),
            "missing preparation command"
        );
        let timeout = p["timeout_ms"]
            .as_u64()
            .filter(|v| (1..=86_400_000).contains(v))
            .context("preparation needs a finite timeout_ms")?;
        trial["first_effect"] = phases[0]["phase"].clone();
        trial["preparation"] = json!({"scope":scope,"timeout_ms":timeout,"phases":phases,
            "timeout_effect":"stop observing and refuse admission. a released command may continue"});
        Ok(())
    }
}
