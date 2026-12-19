use super::{Calculation, invalid, validate_snapshot};
use hunin_core::{
    knowledge::Store,
    project::{Error, ProjectBinding, Reference, Result},
};
use serde_json::{Value, json};

impl Calculation<'_> {
    // evaluation context can be newer than the observation. never use it
    // as an evidence input when rebuilding the original membership.
    fn context(&mut self, body: &Value, prior: &[Value]) -> Result<Value> {
        let eval = &body["evaluation"];
        let target = &eval["target"];
        let use_ok = |v: &Value| {
            matches!(
                v.as_str(),
                Some(
                    "operation"
                        | "location"
                        | "frequency"
                        | "order"
                        | "output"
                        | "constraint"
                        | "cost"
                )
            )
        };
        let uses = &eval["use"];
        let as_of = &eval["as_of"];
        let view = as_of["view"]
            .as_u64()
            .ok_or_else(|| invalid("evaluation view"))?;
        if !eval.as_object().is_some_and(|v| v.len() == 3)
            || !(use_ok(uses)
                || uses
                    .as_array()
                    .is_some_and(|l| !l.is_empty() && l.iter().all(use_ok)))
            || !as_of.as_object().is_some_and(|v| v.len() == 2)
            || as_of["target"] != *target
            || view > self.store.project().revision()?
            || body["view"].as_u64().is_none_or(|v| v > view)
        {
            return Err(invalid("evaluation context"));
        }
        let snapshot = match target["kind"].as_str() {
            Some("local") => target["slot"]
                .as_u64()
                .and_then(|s| usize::try_from(s).ok())
                .and_then(|s| prior.get(s))
                .ok_or_else(|| invalid("target slot"))?
                .clone(),
            Some("entry") => self.read(target)?,
            _ => return Err(invalid("evaluation target")),
        };
        if snapshot["kind"] != "snapshot" {
            return Err(invalid("target snapshot"));
        }
        let mut bare = body.clone();
        bare.as_object_mut().unwrap().remove("evaluation");
        Ok(bare)
    }
    pub(super) fn verify_scalar(&mut self, body: &Value) -> Result<()> {
        if body.get("evaluation").is_some() {
            let bare = self.context(body, &[])?;
            return self.verify_scalar(&bare);
        }
        let input = &body["inputs"][0];
        let run = Reference {
            project: self.store.project().id().to_owned(),
            id: input["run"]["id"]
                .as_str()
                .ok_or_else(|| invalid("run"))?
                .into(),
        };
        let spec = input["ad_hoc"]
            .as_bool()
            .ok_or_else(|| invalid("source"))?
            .then_some(&input["spec"]);
        let view = body["view"].as_u64().ok_or_else(|| invalid("view"))?;
        let quantity = body["meaning"]["quantity"]
            .as_str()
            .ok_or_else(|| invalid("quantity"))?;
        let actual = self.select(&run, quantity, spec, view)?;
        if actual != *body {
            return Err(invalid("membership, conditions or result"));
        }
        Ok(())
    }

    /// reopen a saved descriptor using only its pinned inputs, never current heads.
    pub fn verify(&mut self, body: &Value) -> Result<()> {
        if body.get("evaluation").is_some() {
            let bare = self.context(body, &[])?;
            return self.verify(&bare);
        }
        if body["version"] != 1 {
            return Err(invalid("method version"));
        }
        let view = body["view"].as_u64().ok_or_else(|| invalid("view"))?;
        let inputs = body["inputs"].as_array().ok_or_else(|| invalid("inputs"))?;
        let c = &body["conditions"];
        let actual = match body["method"].as_str() {
            Some("ratio") if inputs.len() == 2 => self.ratio(
                &inputs[0],
                &inputs[1],
                body["meaning"]["unit"]
                    .as_str()
                    .ok_or_else(|| invalid("unit"))?,
                view,
            )?,
            Some("compare") => {
                let n = c["baseline"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|n| *n < inputs.len())
                    .ok_or_else(|| invalid("arm"))?;
                self.compare(&inputs[..n], &inputs[n..], view)?
            }
            Some("series") => self.series(
                c["by"].as_str().ok_or_else(|| invalid("condition"))?,
                c["order"].as_array().ok_or_else(|| invalid("order"))?,
                inputs,
                view,
            )?,
            Some("count" | "mean" | "p95" | "value" | "sum") => return self.verify_scalar(body),
            _ => return Err(invalid("method")),
        };
        if actual != *body {
            return Err(invalid("derived result"));
        }
        Ok(())
    }

    fn contribute_snapshot(&mut self, body: &Value) -> Result<()> {
        validate_snapshot(body, false)?;
        if let Some(reference) = body.get("definition") {
            let entry = self.read(reference)?;
            if entry["kind"] != "capability"
                || entry["body"]["definition"]["cases"]
                    .get(body["case"].as_str().unwrap())
                    .is_none()
            {
                return Err(invalid("snapshot case"));
            }
        }
        for fact in body["facts"].as_array().unwrap() {
            let source = &fact["source"];
            if let Some(reference) = source.get("ref") {
                let evidence = self.read(reference)?;
                let mut value = &evidence;
                for step in source["field"].as_array().unwrap() {
                    value = if let Some(k) = step.as_str() {
                        value.get(k)
                    } else {
                        step.as_u64()
                            .and_then(|n| usize::try_from(n).ok())
                            .and_then(|index| value.get(index))
                    }
                    .ok_or_else(|| invalid("snapshot field"))?;
                }
                if *value != fact["value"] {
                    return Err(invalid("snapshot fact"));
                }
            }
        }
        Ok(())
    }
}

/// admit contributions and independently recomputed selections in one keyed
/// write. hosts use dedicated registration and artifact paths for those grants.
pub fn save(store: &Store, binding: &ProjectBinding, id: &str, batch: Value) -> Result<Value> {
    let intent = json!({"action":"save","batch":batch});
    if let Some(receipt) = store.prepare_write(binding, id, &intent)? {
        return Ok(receipt);
    }
    let mut calc = Calculation::profile(store.project());
    let entries = batch["entries"]
        .as_array()
        .ok_or_else(|| invalid("entries"))?;
    for (slot, entry) in entries.iter().enumerate() {
        match entry["kind"].as_str() {
            Some("snapshot") => calc.contribute_snapshot(&entry["body"])?,
            Some("selection") if entry["body"].get("evaluation").is_some() => {
                let bare = calc.context(&entry["body"], &entries[..slot])?;
                calc.verify(&bare)?;
            }
            Some("selection") => calc.verify(&entry["body"])?,
            Some("artifact" | "capability") => {
                return Err(Error::Invalid(
                    "use the corresponding authorized publisher".into(),
                ));
            }
            _ => {}
        }
    }
    store.commit_write(binding, id, &intent, batch)
}
