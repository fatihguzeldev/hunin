use super::{Calculation, arithmetic::Reduction, invalid};
use hunin_core::{
    project::{Error, Reference, Result},
    records::{FieldType, RecordSchema, SourceStatus},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

fn schema_check(schema: &RecordSchema, spec: &Value) -> Result<()> {
    for (name, expected) in spec["where"].as_object().unwrap() {
        if !schema
            .fields
            .get(name)
            .is_some_and(|f| f.kind.supports_equality() && f.kind.accepts(expected))
        {
            return Err(Error::Invalid(format!(
                "undeclared or mistyped predicate {name}"
            )));
        }
    }
    Ok(())
}

fn complete(status: &SourceStatus, launch: &Value, spec: &Value) -> bool {
    if !status.closed || !status.ready || status.gap_count != 0 {
        return false;
    }
    let Some(outcome) = &status.outcome else {
        return false;
    };
    if spec["schema"] == "sdk.event"
        && outcome.get("custom").is_some()
        && launch["result"]["collection_source"] == status.definition.id
    {
        return outcome["supported_retention_complete"] == true;
    }
    if launch["result"]["collection_complete"] == false {
        return false;
    }
    if spec["schema"] == "sdk.event"
        && launch["result"]["collection_source"] == status.definition.id
    {
        return launch["result"]["collection_complete"] == true
            && outcome["supported_retention_complete"] == true;
    }
    outcome["complete"] == true && outcome["exhaustive"] == true
}

pub(super) struct Slice {
    pub input: Value,
    pub result: Value,
    pub probe_conditions: Option<Value>,
}

// keep the prepared driver distinct from the local binding id and paths.
// these hashes pin preparation, not what the target loaded during execution.
fn probe_conditions(launch: &Value, status: &SourceStatus) -> Option<Value> {
    let args = &launch["arguments"];
    if args["sdk"] != 1
        || !args["measurement"].is_null()
        || launch["result"]["collection_source"] != status.definition.id
    {
        return None;
    }
    let hashes = &status.definition.producer_metadata()["preparation_artifacts"]["sha256"];
    let mut conditions = json!({"input":args["input"],"runtime":args["plan"]["runtime"]});
    for key in ["collector", "function"] {
        if !args[key].is_null() {
            conditions[key] = args[key].clone();
        }
    }
    for (role, digest) in hashes.as_object().into_iter().flatten() {
        let key = if role == "workload" { "driver" } else { role };
        conditions[key] = json!({"sha256":digest});
    }
    Some(conditions)
}

pub(super) enum MemberFilter {
    Page(std::ops::Range<usize>),
    Corrected(u64),
}

impl Calculation<'_> {
    /// return one page of exact record references after verifying the whole
    /// pinned slice, including the membership digest and coverage.
    pub fn members(&mut self, body: &Value, offset: usize, limit: usize) -> Result<Vec<Value>> {
        let end = offset
            .checked_add(limit)
            .filter(|_| (1..=256).contains(&limit))
            .ok_or_else(|| invalid("member range"))?;
        self.verified_members(body, MemberFilter::Page(offset..end))
    }

    pub(super) fn verified_members(
        &mut self,
        body: &Value,
        filter: MemberFilter,
    ) -> Result<Vec<Value>> {
        self.members = Some((filter, Vec::new()));
        let result = self.verify_scalar(body);
        let (_, rows) = self.members.take().unwrap();
        result.map(|_| rows)
    }

    pub(super) fn slice(
        &mut self,
        run: &Reference,
        launch: &Value,
        spec: &Value,
        view: u64,
        check: bool,
        ad_hoc: bool,
    ) -> Result<Slice> {
        let role = spec["source"].as_str().unwrap();
        let schema = spec["schema"].as_str().unwrap();
        let binding = &launch["arguments"]["measurement"]["roles"][role];
        let source = if ad_hoc {
            Some(role)
        } else if role == "import"
            && launch["arguments"]["measurement"].is_null()
            && launch["arguments"]["import"] == 1
        {
            launch["result"]["source"].as_str()
        } else if role == "probe"
            && launch["arguments"]["measurement"].is_null()
            && launch["arguments"]["sdk"] == 1
        {
            launch["result"]["collection_source"].as_str()
        } else {
            match binding.as_str() {
                Some("collection") => launch["result"]["collection_source"].as_str(),
                Some("source") => launch["result"]["source"].as_str(),
                Some(other) => Some(other),
                None => None,
            }
        };
        let mut input = json!({"run":{"kind":"run","id":run.id,"view":view},"spec":spec});
        let unobserved = |input| Slice {
            input,
            probe_conditions: None,
            result: json!({"coverage":"unobserved","reason":"missing producer","value":null,"included":0,"attempted":0}),
        };
        let Some(source) = source else {
            return Ok(unobserved(input));
        };
        let version = spec["version"].as_u64().unwrap_or(1);
        let mut selected = BTreeSet::new();
        if let Some(rows) = spec.get("records") {
            for r in rows
                .as_array()
                .filter(|a| !a.is_empty() && a.len() <= 256)
                .ok_or_else(|| invalid("records"))?
            {
                let id = r["id"].as_str().ok_or_else(|| invalid("record"))?;
                if *r != json!({"kind":"record","view":view,"id":id,"run":run.id,"source":source})
                    || !selected.insert(id)
                {
                    return Err(invalid("record scope or duplicate"));
                }
            }
        }
        let method = spec["derive"].as_str().unwrap_or("value");
        let field = spec["field"].as_str().unwrap_or("");
        let predicates = spec["where"].as_object().unwrap();
        let dynamic = schema == "sdk.event" && field == "value";
        let mut members = Sha256::new();
        let mut count = 0usize;
        let mut first = Value::Null;
        let mut values = Reduction::default();
        let mut problem = None;
        let mut attempted = 0;
        let control = self.remaining()?;
        let project = self.store.project().clone();
        self.authorize(&json!({"kind":"source","run":run.id,"id":source,"view":view}))?;
        // intersect the bounded correction index with the original membership
        // during replay so both operations use exactly the same row semantics.
        let corrected = match &self.members {
            Some((MemberFilter::Corrected(at), _)) if !check => self
                .store
                .corrected_records(&run.id, source, *at)?
                .into_iter()
                .collect::<BTreeSet<_>>(),
            _ => BTreeSet::new(),
        };
        let large = self.large;
        let read = |mut row: hunin_core::records::Record, bytes| {
            if self.authorization.is_some() {
                self.authorize(
                    &json!({"kind":"record","run":run.id,"source":source,"id":row.id,"view":view}),
                )?;
            }
            self.charge_record(bytes)?;
            if (!selected.is_empty() && !selected.contains(row.id.as_str()))
                || spec
                    .get("operation")
                    .is_some_and(|v| v.as_str() != row.operation.as_deref())
                || spec.get("subject").is_some_and(|v| *v != row.subject)
            {
                return Ok(());
            }
            if predicates
                .iter()
                .any(|(name, v)| !(dynamic && name == "unit") && row.payload.get(name) != Some(v))
            {
                return Ok(());
            }
            attempted += 1;
            if version != u64::from(row.schema_version) {
                problem = Some("schema mismatch");
                return Ok(());
            }
            if dynamic && predicates.get("unit") != row.payload.get("unit") {
                problem = Some("unit mismatch");
                return Ok(());
            }
            let reference =
                json!({"kind":"record","run":run.id,"source":source,"id":row.id,"view":view});
            let encoded = serde_json::to_vec(&reference)?;
            members.update((encoded.len() as u64).to_be_bytes());
            members.update(encoded);
            if !check
                && let Some((filter, rows)) = &mut self.members
                && match filter {
                    MemberFilter::Page(range) => range.contains(&count),
                    MemberFilter::Corrected(_) => corrected.contains(&row.id),
                }
            {
                rows.push(reference.clone());
            }
            if count == 0 {
                first = reference;
            }
            count += 1;
            if method != "count" {
                match row.payload.get_mut(field) {
                    Some(value) if check || value.is_number() => {
                        values.push(&project, method, value.take())?
                    }
                    _ => problem = Some("missing field"),
                }
            }
            Ok(())
        };
        let status = if large {
            project.profile_source(run, source, schema, view, read)
        } else {
            project.visit_source(run, source, schema, view, &control, read)
        };
        let status = match status {
            Err(Error::NotFound(_)) => return Ok(unobserved(input)),
            s => s?,
        };
        if (!selected.is_empty() && selected.len() != count)
            || spec.get("target").is_some_and(|v| {
                v.as_str() != status.definition.target.as_ref().map(|t| t.id.as_str())
            })
        {
            return Err(invalid("record or target outside the slice"));
        }
        self.charge(serde_json::to_vec(&status)?.len())?;
        let mut exact = complete(&status, launch, spec);
        let custom = status.definition.custom_schemas()?;
        if let Some(contract) = custom.get(schema) {
            if spec.get("version").is_some() {
                return Err(invalid("custom schema version"));
            }
            let coverage = project.custom_coverage(run, source, view)?;
            input["schema_version"] = json!(version);
            input["schema_digest"] = json!(contract.digest);
            input["coverage"] = coverage[schema].clone();
            exact = coverage[schema]["complete"] == true;
            if !ad_hoc {
                let args = &launch["arguments"];
                let planned = args
                    .get("schemas")
                    .unwrap_or(&args["measurement"]["custom_schemas"]);
                if planned.get(schema) != Some(&contract.declaration) {
                    problem = Some("custom schema mismatch");
                }
            }
        } else if spec.get("version").is_none() {
            problem = Some("missing custom schema");
        }
        if let Some(e) = spec.get("evidence") {
            exact &= e["coverage"] == "exhaustive" && selected.is_empty();
            if e["kind"] == "occurrence_total" && values.non_unsigned {
                problem = Some("expected a nonnegative integer total");
            }
            if status.definition.metadata["producer"]
                .get("external")
                .is_some()
                && status.ready
            {
                let ready=self.read(&json!({"kind":"source_event","event_kind":"ready","run":run.id,"id":"ready","source":source,"view":view}))?;
                exact &= ready["population"] == spec["population"]
                    && ready["boundary"] == spec["boundary"];
            }
        }
        let mut signed = false;
        if let Some(contract) = status
            .definition
            .schemas
            .iter()
            .find(|s| s.name == schema && version == u64::from(s.version))
        {
            schema_check(contract, spec)?;
            if method != "count" {
                if let Some(declared) = contract.fields.get(field) {
                    let kind = match &declared.kind {
                        FieldType::Nullable(t) => t.as_ref(),
                        t => t,
                    };
                    signed = *kind == FieldType::Signed;
                    if !check
                        && !matches!(
                            kind,
                            FieldType::Unsigned | FieldType::Signed | FieldType::Float
                        )
                    {
                        problem = Some("non-numeric field");
                    } else if !check
                        && !dynamic
                        && declared.unit.as_deref() != spec["unit"].as_str()
                    {
                        problem = Some("unit mismatch")
                    }
                    input["field"] = json!({"kind":declared.kind,"meaning":declared.meaning,"unit":declared.unit});
                } else {
                    problem = Some("undeclared field")
                }
            }
        } else {
            problem = Some("schema mismatch")
        }
        if spec["schema"] == "sdk.event"
            && matches!(method, "sum" | "p95" | "mean")
            && !matches!(spec["where"]["kind"].as_str(), Some("measure" | "span"))
        {
            problem = Some("individual measurements required");
        }
        if status.definition.producer_metadata()["aggregation"] == "cumulative"
            && matches!(method, "sum" | "mean" | "p95")
        {
            problem = Some("cumulative snapshots")
        }
        input["source"] = json!({"kind":"source","run":run.id,"id":source,"view":view});
        input["target"] = json!(
            status
                .definition
                .target
                .as_ref()
                .map(|t| json!({"kind":"target","run":run.id,"id":t.id,"view":view}))
        );
        if !input["target"].is_null() {
            self.authorize(&input["target"])?;
        }
        input["cutoff"] = json!(status.cutoff.unwrap_or(view));
        input["ready"] = json!(status.ready);
        input["closed"] = json!(status.closed);
        input["gaps"] = input["coverage"]
            .get("gaps")
            .cloned()
            .unwrap_or(json!(status.gap_count));
        input["count"] = json!(count);
        input["sha256"] = json!(format!("{:x}", members.finalize()));
        if count == 1 {
            input["record"] = first;
        }
        let included = if method == "count" { count } else { values.len };
        if problem.is_some() {
            exact = false;
        }
        if problem.is_none() {
            if included == 0 && (method != "count" || !exact) {
                problem = Some("missing")
            }
            if method == "value" && included > 1 {
                problem = Some("ambiguous")
            }
        }
        let value = match (problem, method) {
            (Some(_), _) => Value::Null,
            (None, "count") => json!(count),
            (None, _) => values.finish(method, signed)?,
        };
        let coverage = if exact { "complete" } else { "partial" };
        let result = json!({"value":value,"coverage":coverage,"attempted":attempted,"included":included,
            "reason":problem,"unit":spec["unit"]});
        self.remaining()?;
        Ok(Slice {
            input,
            result,
            probe_conditions: probe_conditions(launch, &status),
        })
    }
}
