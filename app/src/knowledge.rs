//! calculations and decisions over authorized, revision-pinned project evidence.
pub mod access;
mod arithmetic;
pub mod artifact;
mod validity;

pub use validity::{assess, condition_identity, validate_snapshot};
mod checks;
mod evaluation;
mod groups;
mod save;
pub use save::save;
mod selection;

use crate::measurements::validate_quantity_with_schemas;
use hunin_core::{
    knowledge::Store,
    project::{Error, Project, Reference, Result},
    query::QueryControl,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

type Authorization<'a> = dyn Fn(&Value) -> Result<()> + 'a;

/// a budget spans every cell and every dependency of one calculation.
pub struct Calculation<'a> {
    authorization: Option<&'a Authorization<'a>>,
    store: Store,
    member_page: Option<(std::ops::Range<usize>, Vec<Value>)>,
    control: QueryControl,
    deadline: Instant,
    cells: usize,
    runs: BTreeSet<String>,
    large: bool,
    records: usize,
    bytes: usize,
}

fn limit(dimension: &str) -> Error {
    Error::Limit(format!(
        "calculation {dimension} limit; narrow the selection"
    ))
}
fn invalid(field: &str) -> Error {
    Error::Invalid(format!("invalid selection {field}"))
}

impl Calculation<'_> {
    fn authorize(&self, reference: &Value) -> Result<()> {
        if let Some(grant) = self.authorization {
            grant(reference)?;
        }
        Ok(())
    }
    pub fn new(project: &Project) -> Self {
        Self::with_control(
            project,
            QueryControl {
                timeout: Duration::from_secs(5),
                ..Default::default()
            },
        )
    }
    /// an explicit profile reduction can scan beyond interactive discovery limits.
    pub(crate) fn profile(project: &Project) -> Self {
        Self {
            large: true,
            ..Self::new(project)
        }
    }
    pub fn with_control(project: &Project, control: QueryControl) -> Self {
        let deadline = Instant::now() + control.timeout.min(Duration::from_secs(5));
        Self {
            store: Store::new(project.clone()),
            authorization: None,
            member_page: None,
            control,
            deadline,
            cells: 0,
            runs: BTreeSet::new(),
            large: false,
            records: 0,
            bytes: 0,
        }
    }
    fn remaining(&self) -> Result<QueryControl> {
        if self
            .control
            .cancel
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(Error::Interrupted("calculation cancelled".into()));
        }
        if self.large {
            return Ok(self.control.clone());
        }
        let timeout = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| limit("elapsed time"))?;
        Ok(QueryControl {
            timeout,
            cancel: self.control.cancel.clone(),
        })
    }
    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.bytes += bytes;
        if self.bytes > 64 * 1024 * 1024 {
            return Err(limit("input bytes"));
        }
        self.remaining().map(|_| ())
    }
    fn reserve_cell(&mut self, run: &str) -> Result<()> {
        self.remaining()?;
        self.runs.insert(run.to_owned());
        if self.runs.len() > 256 {
            return Err(limit("runs"));
        }
        self.cells += 1;
        if self.cells > 256 {
            return Err(limit("cells"));
        }
        Ok(())
    }
    fn charge_record(&mut self, bytes: usize) -> Result<()> {
        if self.large {
            return self.remaining().map(|_| ());
        }
        self.records += 1;
        if self.records > 100_000 {
            return Err(limit("records"));
        }
        self.charge(bytes)
    }
    fn read(&mut self, reference: &Value) -> Result<Value> {
        self.authorize(reference)?;
        let value = self.store.resolve(reference)?;
        self.charge(serde_json::to_vec(&value)?.len())?;
        Ok(value)
    }
    fn launch(&mut self, run: &Reference, view: u64) -> Result<Value> {
        let launch = self.store.launch(run, view)?.unwrap_or(Value::Null);
        if let Some(request) = launch.get("request") {
            self.authorize(request)?;
        }
        self.charge(serde_json::to_vec(&launch)?.len())?;
        Ok(launch)
    }
    /// supplying a quantity descriptor selects a concrete source on an ad hoc run.
    /// otherwise the accepted capability definition owns source and quantity.
    pub fn select(
        &mut self,
        run: &Reference,
        quantity: &str,
        adhoc: Option<&Value>,
        view: u64,
    ) -> Result<Value> {
        self.reserve_cell(&run.id)?;
        let run_body = self.read(&json!({"kind":"run","id":run.id,"view":view}))?;
        let launch = self.launch(run, view)?;
        let measurement = &launch["arguments"]["measurement"];
        let reference = &measurement["definition"];
        let definition = if reference.is_null() {
            launch["arguments"]["intent"].clone()
        } else {
            self.read(reference)?["body"]["definition"].take()
        };
        let spec = adhoc.unwrap_or(&definition["quantities"][quantity]);
        if adhoc.is_some() {
            let mut portable = spec.clone();
            let m = portable
                .as_object_mut()
                .ok_or_else(|| invalid("quantity"))?;
            for key in ["subject", "operation", "target"] {
                if let Some(v) = m.remove(key)
                    && !v
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty() && s.len() <= 4096)
                {
                    return Err(invalid("scope"));
                }
            }
            m.remove("records");
            let mut schemas = Default::default();
            if portable.get("version").is_none() {
                let source = portable["source"]
                    .as_str()
                    .ok_or_else(|| invalid("source"))?;
                let body =
                    self.read(&json!({"kind":"source","run":run.id,"id":source,"view":view}))?;
                let def: hunin_core::records::SourceDefinition =
                    serde_json::from_value(body["definition"].clone())?;
                schemas = def.custom_schemas()?;
            }
            validate_quantity_with_schemas(quantity, &portable, &schemas)?;
        } else {
            let schemas = definition
                .get("schemas")
                .map(hunin_core::records::CustomSchemas::parse)
                .transpose()?
                .unwrap_or_default();
            validate_quantity_with_schemas(quantity, spec, &schemas)?;
        }
        self.charge(serde_json::to_vec(spec)?.len())?;
        let mut slice = self.slice(run, &launch, spec, view, false, adhoc.is_some())?;
        let checks = self.checks(run, &launch, &definition, view)?;
        let snapshots = self.store.snapshots(run, view)?;
        self.charge(serde_json::to_vec(&snapshots)?.len())?;
        let mut observed = json!({});
        for s in &snapshots {
            if s["origin"] == "observed"
                && s["body"]["point"] == "execution"
                && s["body"]["run"]["id"] == run.id
            {
                for fact in s["body"]["facts"].as_array().into_iter().flatten() {
                    if fact["basis"] == "observed"
                        && let Some(k) = fact["key"].as_str()
                    {
                        observed[k] = fact["value"].clone();
                    }
                }
            }
        }
        let snapshots = snapshots
            .iter()
            .filter(|s| s["origin"] == "observed" && s["body"]["run"]["id"] == run.id)
            .map(|s| json!({"kind":"entry","id":s["entry_id"],"view":view}))
            .collect::<Vec<_>>();
        for snapshot in &snapshots {
            self.authorize(snapshot)?;
        }
        let conditions = json!({"observed":observed,"declared":run_body["conditions"],"snapshots":snapshots,
            "expected":measurement["conditions"],"controls":definition["controls"],"variables":definition["variables"],
            "application_success":launch["result"]["application_success"],"parser_success":launch["result"]["parser_success"]});
        let mut meaning = json!({"quantity":quantity,"unit":spec["unit"],"method":spec["schema"],
            "version":spec["version"],"aggregation":spec["derive"],"boundary":spec["boundary"],
            "population":spec["population"],"denominator":"one case","driver":definition["driver"]});
        if let Some(digest) = slice.input.get("schema_digest") {
            meaning["schema_digest"] = digest.clone();
            meaning["version"] = json!(1);
        }
        if let Some(e) = spec.get("evidence") {
            meaning["evidence"] = e.clone();
        }
        slice.input["case"] = measurement["case"].clone();
        slice.input["request"] = launch["request"].clone();
        slice.input["definition"] = reference.clone();
        slice.input["ad_hoc"] = json!(adhoc.is_some());
        Ok(
            json!({"method":spec["derive"],"version":1,"view":view,"inputs":[slice.input],
            "meaning":meaning,"conditions":conditions,"checks":checks,"result":slice.result}),
        )
    }
}

pub fn select(project: &Project, run: &Reference, quantity: &str, view: u64) -> Result<Value> {
    Calculation::new(project).select(run, quantity, None, view)
}

pub fn select_ad_hoc(
    project: &Project,
    run: &Reference,
    quantity: &str,
    spec: &Value,
    view: u64,
) -> Result<Value> {
    Calculation::new(project).select(run, quantity, Some(spec), view)
}

pub fn quantities(project: &Project, run: &Reference, view: u64) -> Result<Value> {
    Calculation::new(project).quantities(run, view)
}
impl Calculation<'_> {
    pub fn quantities(&mut self, run: &Reference, view: u64) -> Result<Value> {
        self.authorize(&json!({"kind":"run","id":run.id,"view":view}))?;
        let launch = self.launch(run, view)?;
        let reference = &launch["arguments"]["measurement"]["definition"];
        let mut values = json!({});
        let definition = if reference.is_null() {
            launch["arguments"]["intent"].clone()
        } else {
            self.read(reference)?["body"]["definition"].take()
        };
        if let Some(quantities) = definition["quantities"].as_object() {
            for key in quantities.keys() {
                values[key] = self.select(run, key, None, view)?;
            }
        }
        Ok(values)
    }

    pub fn outputs(&mut self, run: &Reference, view: u64) -> Result<Value> {
        let quantities = self.quantities(run, view)?;
        let launch = self.launch(run, view)?;
        let reference = &launch["arguments"]["measurement"]["definition"];
        let definition = if reference.is_null() {
            launch["arguments"]["intent"].clone()
        } else {
            self.read(reference)?["body"]["definition"].take()
        };
        let checks = self.checks(run, &launch, &definition, view)?;
        let mut result = json!({"quantities":quantities,"checks":checks});
        if let Some(schemas) = definition.get("schemas") {
            let custom = hunin_core::records::CustomSchemas::parse(schemas)?;
            let mut coverage = json!({});
            if let Some(source) = launch["result"]["collection_source"]
                .as_str()
                .or_else(|| launch["result"]["source"].as_str())
            {
                result["source"] = json!({"kind":"source","run":run.id,"id":source,"view":view});
                self.authorize(&result["source"])?;
                coverage = self.store.project().custom_coverage(run, source, view)?;
            }
            for (name, contract) in custom.iter() {
                if coverage[name]["digest"] != contract.digest {
                    coverage[name] = json!({"digest":contract.digest,"version":1,"many":contract.many(),"complete":false,"reason":"missing matching producer"});
                }
            }
            result["schemas"] = coverage;
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_budget_spans_cells_runs_rows_bytes_and_elapsed_time() {
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "limits").unwrap();
        let mut cells = Calculation::new(&p);
        let mut runs = Calculation::new(&p);
        for i in 0..256 {
            cells.reserve_cell("same").unwrap();
            runs.reserve_cell(&i.to_string()).unwrap();
        }
        assert!(
            cells
                .reserve_cell("same")
                .unwrap_err()
                .to_string()
                .contains("cells")
        );
        assert!(
            runs.reserve_cell("new")
                .unwrap_err()
                .to_string()
                .contains("runs")
        );
        let mut rows = Calculation::new(&p);
        for _ in 0..100_000 {
            rows.charge_record(128).unwrap();
        }
        assert!(
            rows.charge_record(0)
                .unwrap_err()
                .to_string()
                .contains("records")
        );
        let mut bytes = Calculation::new(&p);
        bytes.charge(64 * 1024 * 1024).unwrap();
        assert!(bytes.charge(1).unwrap_err().to_string().contains("bytes"));
        let start = Instant::now();
        let calc = Calculation::with_control(
            &p,
            QueryControl {
                timeout: Duration::MAX,
                ..Default::default()
            },
        );
        assert!(calc.deadline >= start + Duration::from_secs(5));
        assert!(calc.deadline <= Instant::now() + Duration::from_secs(5));
    }
}
