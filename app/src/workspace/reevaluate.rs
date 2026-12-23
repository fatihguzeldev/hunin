// Reevaluate a saved question at one authorized view. The original answer
// is compared as stored, never reconstructed using the new interpretation.
use super::*;
use std::collections::BTreeSet;

fn inputs(answer: &Value) -> Result<BTreeSet<&str>> {
    answer["result"]["inputs"]
        .as_array()
        .context("selection membership unavailable")?
        .iter()
        .map(|row| text(row, "_row"))
        .collect()
}

fn mappings(rows: &[Value]) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for row in rows {
        let frames = row
            .get("frame")
            .into_iter()
            .chain(row["stack"].as_array().into_iter().flatten());
        for frame in frames.filter(|f| f.is_object()) {
            found.insert(
                json!([
                    frame["id"],
                    frame["build"],
                    frame["generation"],
                    frame["mapping"],
                    frame["mapping_generation"],
                    frame["image_sha256"],
                    frame["debug_sha256"],
                    frame["debug_die"],
                    frame["pdb_sha256"],
                    frame["module"],
                    frame["descriptor"],
                    frame["execution_context"],
                    frame["script_hash"],
                    frame["engine_sha256"],
                    frame["module_pdb"],
                    frame["resolution"],
                    frame["name"],
                    frame["file"],
                    frame["original"]
                ])
                .to_string(),
            );
        }
    }
    found
}

fn delta(prior: &Value, current: &Value) -> Result<Value> {
    let before = &prior["result"];
    let old = inputs(before)?;
    let new = inputs(current)?;
    let removed = old.difference(&new);
    let added = new.difference(&old);
    let before_rows = before["rows"]
        .as_array()
        .context("saved rows unavailable")?;
    let after_rows = current["rows"]
        .as_array()
        .context("current rows unavailable")?;
    let first = (0..before_rows.len().max(after_rows.len()))
        .find(|&i| before_rows.get(i) != after_rows.get(i));
    let method = |answer: &Value| {
        json!({"operation":answer["result"]["op"],
        "version":answer["result"]["version"],"query":answer["result"]["selection"]})
    };
    let coverage = |answer: &Value| {
        json!({"recordings":answer["subjects"],"provisional":answer["provisional"],
        "coverage":answer["result"]["coverage"],"indeterminate":answer["result"]["indeterminate"],
        "lost":answer["result"]["lost"],"conflicts":answer["result"]["conflicts"]})
    };
    let old_map = mappings(before_rows);
    let new_map = mappings(after_rows);
    Ok(
        json!({"previous":prior["id"],"previous_version":prior["version"],"previous_view":prior["view"],
        "current_view":current["revision"],"method_changed":method(before)!=method(current),
        "inputs":{"before":old.len(),"after":new.len(),"added":added.clone().count(),"removed":removed.clone().count(),
            "first_added":added.take(8).collect::<Vec<_>>(),"first_removed":removed.take(8).collect::<Vec<_>>()},
        "source_outcomes_changed":coverage(before)!=coverage(current),
        "frame_mappings":if old_map.is_empty() && new_map.is_empty() {"not reported"}
            else if old_map==new_map {"unchanged"}else{"changed"},
        "output":{"before":before_rows.len(),"after":after_rows.len(),"first_changed_row":first,
            "changed":first.is_some(),"includes":"values, labels, order and supporting references"},
        "result_details_changed":before["result"]!=current["result"]}),
    )
}

pub(super) fn evaluate(v: &View, args: &Value, scope: Option<&Scope>) -> Result<Value> {
    let id = text(args, "id")?;
    let prior = if let Some(policy) = scope {
        policy.item(v, id)?
    } else {
        get(v, id)?
    };
    ensure!(prior["kind"] == "selection", "expected a saved selection");
    let recordings = prior
        .get("recordings")
        .unwrap_or(&prior["links"])
        .as_array()
        .context("missing recording identities")?;
    ensure!(
        recordings.first() == Some(&prior["input"]),
        "invalid selection input"
    );
    let mut input = json!({"id":prior["input"],"also":recordings[1..],"revision":v.revision,
        "query":args.get("query").unwrap_or(&prior["query"])});
    for key in ["artifact", "source"] {
        if !prior[key].is_null() {
            input[key] = prior[key].clone();
        }
    }
    let answer = query(v, &input, scope, true)?;
    let changes = delta(&prior, &answer)?;
    Ok(json!({"input":input,"changes":changes,"answer":answer,"revision":v.revision}))
}

pub fn save(c: &Change, args: &Value) -> Result<Value> {
    let v = c.at(text(args, "revision")?)?;
    let mut review = evaluate(&v, args, None)?;
    let mut input = review["input"].take();
    input["title"] = args["title"].clone();
    if let Some(dependencies) = args.get("dependencies") {
        input["dependencies"] = dependencies.clone();
    }
    let mut answer = review["answer"].take();
    answer["changes"] = review["changes"].take();
    put_selection(c, &input, &v.revision, answer)
}
