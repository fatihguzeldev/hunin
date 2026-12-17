//! Connect the host's grants to the app's calculations on retained evidence.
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
    fn assess(
        &self,
        original: &Value,
        target: &Value,
        uses: &[&str],
        required: &[&str],
        view: u64,
    ) -> Result<Value> {
        super::assess(original, target, uses, required, view)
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
        let result = calc.quantities(
            &Reference {
                project: self.project.id().to_owned(),
                id: id.to_owned(),
            },
            view,
        );
        remaining.rows = 100_000usize.saturating_sub(calc.records);
        remaining.bytes = max_bytes.saturating_sub(calc.bytes);
        result
    }
}
