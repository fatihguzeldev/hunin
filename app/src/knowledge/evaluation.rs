use super::{Calculation, assess, invalid, limit};
use hunin_core::project::{Reference, Result};
use serde_json::{Value, json};
use std::collections::BTreeSet;

impl Calculation<'_> {
    fn authorize_changes(&mut self, changes: &[Value], view: u64) -> Result<()> {
        self.charge(serde_json::to_vec(changes)?.len())?;
        for entry in changes {
            self.authorize(&json!({"kind":"entry","id":entry["entry_id"],"view":view}))?;
            for link in entry["links"].as_array().into_iter().flatten() {
                self.authorize(&link["ref"])?;
            }
        }
        Ok(())
    }
    fn corrected(&mut self, reference: &Value, view: u64) -> Result<bool> {
        let corrections = self.store.corrections(reference, view)?;
        self.authorize_changes(&corrections, view)?;
        Ok(!corrections.is_empty())
    }

    /// evaluate a saved finding or transient selection without refreshing its
    /// membership. current corrections affect support, never the cited result.
    pub fn evaluate(
        &mut self,
        finding: &Value,
        target: &Value,
        uses: &[&str],
        view: u64,
    ) -> Result<Value> {
        if view > self.store.project().revision()? {
            return Err(invalid("evaluation view"));
        }
        let target_entry;
        let target_body = if target["kind"] == "entry" {
            target_entry = self.read(target)?;
            if target_entry["kind"] != "snapshot"
                || target["view"].as_u64().is_none_or(|v| v > view)
            {
                return Err(invalid("evaluation target"));
            }
            &target_entry["body"]
        } else {
            target
        };
        let mut work = vec![finding.clone()];
        let mut seen = BTreeSet::new();
        let mut required = BTreeSet::new();
        let mut reasons = BTreeSet::new();
        let mut corrections = vec![];
        let mut cells = vec![];
        while let Some(mut node) = work.pop() {
            self.remaining()?;
            if seen.len() > 256 || work.len() > 256 {
                return Err(limit("dependencies"));
            }
            if node["kind"].is_string() {
                if node["view"].as_u64().is_none_or(|v| v > view) {
                    return Err(invalid("premise view"));
                }
                if !seen.insert(node.to_string()) {
                    continue;
                }
                let entry = self.read(&node)?;
                match node["kind"].as_str() {
                    Some("entry") => {
                        let leaves = self.store.leaves(node["id"].as_str().unwrap(), view)?;
                        self.authorize_changes(&leaves, view)?;
                        if leaves.len() != 1
                            || leaves[0]["entry_id"] != node["id"]
                            || leaves[0]["withdrawn"] == true
                        {
                            reasons.insert("corrected or disputed premise");
                            corrections.push(json!({"premise":node,"leaves":leaves.iter().map(|l|&l["entry_id"]).collect::<Vec<_>>()}));
                        }
                        if entry["kind"] != "selection" {
                            for key in entry["body"]["requires"].as_array().into_iter().flatten() {
                                required.insert(
                                    key.as_str()
                                        .ok_or_else(|| invalid("requirement"))?
                                        .to_owned(),
                                );
                            }
                            for link in entry["links"].as_array().into_iter().flatten() {
                                match link["role"].as_str() {
                                    Some("supports" | "requires" | "on") => {
                                        work.push(link["ref"].clone())
                                    }
                                    Some("contradicts") => {
                                        reasons.insert("contrary evidence");
                                    }
                                    _ => {}
                                }
                            }
                            continue;
                        }
                        node = entry["body"].clone();
                    }
                    Some("record") => {
                        if self.corrected(&node, view)? {
                            corrections.push(node);
                        }
                        continue;
                    }
                    Some("context") => {
                        let run = Reference {
                            project: self.store.project().id().into(),
                            id: node["run"].as_str().unwrap().into(),
                        };
                        let effective = self.independent(&run, view)?;
                        if !effective.iter().any(|c| c["input"]["id"] == node["id"]) {
                            corrections.push(node);
                        }
                        continue;
                    }
                    _ => continue,
                }
            }
            if node["view"].as_u64().is_none_or(|v| v > view) {
                return Err(invalid("selection view"));
            }
            if matches!(
                node["method"].as_str(),
                Some("series" | "compare" | "ratio")
            ) {
                self.verify(&node)?;
                if node["method"] == "compare"
                    && (node["result"]["status"] != "compatible"
                        || node["result"]["incomplete"] == true)
                {
                    reasons.insert("qualified comparison");
                }
                work.extend(node["inputs"].as_array().unwrap().iter().cloned());
            } else {
                self.verify_scalar(&node)?;
                cells.push(node);
            }
        }
        let mut assessments = vec![];
        for cell in cells {
            let input = &cell["inputs"][0];
            let run = Reference {
                project: self.store.project().id().into(),
                id: input["run"]["id"].as_str().unwrap().into(),
            };
            if cell["result"]["coverage"] != "complete" || cell["result"]["reason"] != Value::Null {
                reasons.insert("incomplete selection");
            }
            let historical = cell["checks"].as_array().unwrap();
            if historical.is_empty() {
                reasons.insert("unchecked");
            }
            if historical.iter().any(|c| {
                c["outcome"] != "passed" || c["conflict"] == true || c["mechanism"] != "computed"
            }) {
                reasons.insert("failed, disputed or unverified checks");
            }
            let now = self.independent(&run, view)?;
            let ids = |checks: &[Value]| {
                checks
                    .iter()
                    .filter(|c| c["mechanism"] == "reported")
                    .map(|c| c["input"]["id"].to_string())
                    .collect::<Vec<_>>()
            };
            if ids(&now) != ids(historical) {
                corrections.push(json!({"run":input["run"],"effective_checks":now}));
            }
            for check in historical {
                let reference = if check["input"]["kind"] == "record" {
                    &check["input"]
                } else {
                    &check["input"]["record"]
                };
                if !reference.is_null() && self.corrected(reference, view)? {
                    corrections.push(reference.clone());
                }
            }
            if let Some(source) = input["source"]["id"].as_str() {
                let corrected = self.store.corrected_records(&run.id, source, view)?;
                for id in corrected {
                    let record = json!({"kind":"record","run":run.id,"source":source,"id":id,"view":cell["view"]});
                    let row = match self.read(&record) {
                        Err(hunin_core::project::Error::NotFound(_)) => continue,
                        v => v?,
                    };
                    let spec = &input["spec"];
                    if spec.get("subject").is_none_or(|s| *s == row["subject"])
                        && spec.get("operation").is_none_or(|s| *s == row["operation"])
                        && spec["records"]
                            .as_array()
                            .is_none_or(|r| r.contains(&record))
                        && row["schema"] == spec["schema"]
                        && row["schema_version"] == spec["version"]
                        && spec["where"]
                            .as_object()
                            .unwrap()
                            .iter()
                            .all(|(k, v)| row["payload"].get(k) == Some(v))
                        && self.corrected(&record, view)?
                    {
                        corrections.push(record);
                    }
                }
            }
            let mut contract = required.clone();
            for section in ["controls", "variables"] {
                for key in cell["conditions"][section].as_array().into_iter().flatten() {
                    contract.insert(key.as_str().unwrap().to_owned());
                }
            }
            let mut original = Value::Null;
            for reference in cell["conditions"]["snapshots"].as_array().unwrap() {
                let snapshot = self.read(reference)?;
                if snapshot["body"]["point"] == "execution" {
                    if !original.is_null() {
                        original = Value::Null;
                        break;
                    }
                    original = snapshot["body"].clone();
                }
            }
            let keys = contract.iter().map(String::as_str).collect::<Vec<_>>();
            let mut assessment = assess(&original, target_body, uses, &keys, view)?;
            if target["kind"] == "entry" {
                assessment["as_of"]["target"] = target.clone();
            }
            if assessment["state"] != "matched" {
                reasons.insert("unmatched conditions");
            }
            assessments.push(assessment);
        }
        if assessments.is_empty() {
            reasons.insert("no measured premise");
        }
        if !corrections.is_empty() {
            reasons.insert("changed or conflicting evidence");
        }
        Ok(
            json!({"as_of":{"view":view,"target":if target["kind"]=="entry"{target}else{&target["point"]}},
            "verified":reasons.is_empty(),"reasons":reasons,"corrections":corrections,"assessments":assessments}),
        )
    }
}
