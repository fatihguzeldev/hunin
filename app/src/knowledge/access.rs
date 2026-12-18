//! connect the host's grants to the app's calculations on retained evidence.
use hunin_core::{
    knowledge::retrieval::{Access, CalculationBudget},
    project::{Error, Project, ProjectBinding, Reference, Result},
};
use serde_json::Value;
use std::sync::{Arc, atomic::AtomicBool};

pub struct Evaluator<'a> {
    pub project: &'a Project,
    pub grant: &'a dyn Access,
}

impl Access for Evaluator<'_> {
    fn generation(&self, binding: &ProjectBinding) -> Option<u64> {
        if self.project.binding() != *binding {
            return None;
        }
        self.grant.generation(binding)
    }
    fn permits(&self, item: &Value) -> bool {
        self.grant.permits(item)
    }
    fn cancellation(&self) -> Option<Arc<AtomicBool>> {
        self.grant.cancellation()
    }
    fn evaluate(
        &self,
        finding: &Value,
        target: &Value,
        uses: &[&str],
        view: u64,
        remaining: &mut CalculationBudget,
    ) -> Result<Value> {
        if target["kind"] != "entry" {
            super::validate_snapshot(target, false)?;
        }
        let mut result =
            self.calculate(remaining, |calc| calc.evaluate(finding, target, uses, view))?;
        let cells = result["assessments"].as_array().unwrap();
        let state = if cells.iter().any(|cell| cell["state"] == "changed") {
            "changed"
        } else if !cells.is_empty() && cells.iter().all(|cell| cell["state"] == "matched") {
            "matched"
        } else {
            "unknown"
        };
        result["state"] = Value::from(state);
        Ok(result)
    }
    fn quantities(
        &self,
        run: &Value,
        view: u64,
        remaining: &mut CalculationBudget,
    ) -> Result<Value> {
        let id = run["id"]
            .as_str()
            .ok_or_else(|| Error::Invalid("missing run id".into()))?;
        self.calculate(remaining, |calc| {
            calc.quantities(
                &Reference {
                    project: self.project.id().to_owned(),
                    id: id.to_owned(),
                },
                view,
            )
        })
    }
}

impl Evaluator<'_> {
    fn calculate(
        &self,
        remaining: &mut CalculationBudget,
        action: impl FnOnce(&mut super::Calculation<'_>) -> Result<Value>,
    ) -> Result<Value> {
        let authorize = |r: &Value| {
            if self.grant.permits(r) {
                Ok(())
            } else {
                Err(Error::Invalid("insufficient authorized scope".into()))
            }
        };
        let mut calc = super::Calculation::with_control(self.project, remaining.control.clone());
        calc.authorization = Some(&authorize);
        let max_bytes = 64 * 1024 * 1024usize;
        calc.records = 100_000usize.saturating_sub(remaining.rows);
        calc.bytes = max_bytes.saturating_sub(remaining.bytes);
        let result = action(&mut calc);
        remaining.rows = 100_000usize.saturating_sub(calc.records);
        remaining.bytes = max_bytes.saturating_sub(calc.bytes);
        result
    }
}
