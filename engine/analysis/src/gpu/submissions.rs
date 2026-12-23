//! CUPTI external correlation ties a particular application graph launch to
//! its CUDA API. Graph, node and execution identifiers have distinct scopes.
use super::{identity, owner, reference};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn key(row: &Value, id: &str) -> Option<String> {
    if !identity(row, id)
        || !identity(row, "pid")
        || !identity(row, "target")
        || !identity(row, "execution")
        || !identity(row, "pass")
        || row.get("native_pid").is_some_and(|v| v != &row["pid"])
        || row["valid"] == false
        || row["lost"] == true
    {
        return None;
    }
    Some(
        json!([
            owner(row),
            row["execution"],
            row["pass"],
            row["replay"],
            row[id]
        ])
        .to_string(),
    )
}

fn insert<'a>(index: &mut BTreeMap<String, Option<&'a Value>>, row: &'a Value, id: &str) {
    if let Some(k) = key(row, id) {
        index
            .entry(k)
            .and_modify(|item| *item = None)
            .or_insert(Some(row));
    }
}

pub(super) fn connect(rows: &[&Value], output: &mut [Value]) {
    let mut launches = BTreeMap::new();
    let mut clones = BTreeMap::new();
    let mut external = BTreeMap::new();
    let mut runtime = BTreeMap::new();
    let mut driver = BTreeMap::new();
    for &row in rows.iter().filter(|r| r["decoder"] == "cupti-12.9-v1") {
        if row["role"] == "application" {
            insert(&mut launches, row, "operation_id");
        } else if row["name"] == "node cloned" {
            insert(&mut clones, row, "node");
        } else if row["name"] == "external correlation" {
            insert(&mut external, row, "correlation");
        } else if row["role"] == "api" && row["api_result"] == 0 {
            match row["api_domain"].as_str() {
                Some("runtime") => insert(&mut runtime, row, "correlation"),
                Some("driver") => insert(&mut driver, row, "correlation"),
                _ => {}
            }
        }
    }
    for (row, event) in rows.iter().zip(output) {
        if row["decoder"] != "cupti-12.9-v1" || row["role"] != "kernel" {
            continue;
        }
        let Some(id) = key(row, "correlation") else {
            continue;
        };
        let mut link = json!({"status":"unlinked","wait_cause":null});
        if let Some(api) = runtime
            .get(&id)
            .or_else(|| driver.get(&id))
            .copied()
            .flatten()
        {
            link["api"] = reference(api);
            link["host_call_ns"] = api["duration_ns"].clone();
            link["status"] = json!("vendor API only");
        }
        if let Some(external) = external.get(&id).copied().flatten()
            && let Some(action) = key(external, "operation_id")
            && let Some(launch) = launches.get(&action).copied().flatten()
            && identity(row, "device")
            && identity(row, "context")
            && launch["device"] == row["device"]
            && launch["context"] == row["context"]
            && launch["grid"] == row["grid"]
            && launch["block"] == row["block"]
        {
            if launch["scope"] == "graph"
                && identity(row, "graph")
                && (launch["graph"] == row["graph"] || launch["graph_exec"] == row["graph"])
            {
                link["status"] = json!("graph only");
                link["graph_launch"] = launch["graph_launch"].clone();
                let clone = key(row, "node").and_then(|key| clones.get(&key).copied().flatten());
                let original = clone.map_or(&row["node"], |c| &c["original_node"]);
                if identity(row, "node")
                    && !original.is_null()
                    && launch["nodes"]
                        .as_array()
                        .is_some_and(|nodes| nodes.contains(original))
                {
                    link["status"] = json!("graph node");
                    link["node"] = original.clone();
                    if let Some(clone) = clone {
                        link["clone"] = reference(clone);
                    }
                }
            } else if launch["scope"] == "kernel"
                && row["graph"].is_null()
                && row["node"].is_null()
                && identity(row, "stream")
                && launch["stream"] == row["stream"]
            {
                link["status"] = json!("direct dispatch");
            }
            if matches!(
                link["status"].as_str(),
                Some("graph only" | "graph node" | "direct dispatch")
            ) {
                link["submission"] = reference(launch);
                link["external_correlation"] = reference(external);
                link["operation_id"] = launch["operation_id"].clone();
            }
        }
        event["submission"] = link;
    }
}
