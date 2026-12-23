use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn stage_sets(device: &Value, groups: &[Value]) -> Value {
    let available = device["available_counter_sets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|set| set["name"].as_str())
        .collect::<BTreeSet<_>>();
    let stage = device["stage_sampling"].as_bool();
    let supported = groups
        .iter()
        .map(|group| match stage {
            Some(true) if device["counter_sets_reported"] == true => {
                Some(available.contains(group[0].as_str().unwrap()))
            }
            Some(false) => Some(false),
            _ => None,
        })
        .collect::<Vec<_>>();
    json!({"device":device["device"],"registry_id":device["registry_id"],
        "stage_sampling":stage,"advertised_by_pass":supported,"counter_sets":available})
}

pub(crate) fn plan(plan: &Value, seen: &BTreeSet<&str>) -> Result<Value> {
    let metal = seen.contains("metal.compute");
    let cuda = seen.contains("cuda.events");
    let config = plan.get("gpu");
    if !(metal || cuda) {
        ensure!(config.is_none(), "gpu requires a prepared GPU source");
        return Ok(Value::Null);
    }
    ensure!(metal != cuda, "select one GPU profiler per prepared launch");
    let source = if metal {
        "metal.compute"
    } else {
        "cuda.events"
    };
    let default = if metal {
        json!([[plan["metal_set"].as_str().unwrap_or("timestamp")]])
    } else {
        json!([[]])
    };
    let mut limit = 1;
    let mut allow = false;
    let mut passes = &default;
    if let Some(config) = config {
        ensure!(
            plan.get("metal_set").is_none(),
            "use gpu.passes or metal_set"
        );
        for (key, value) in config.as_object().context("expected gpu options")? {
            match key.as_str() {
                "allow_replay" => {
                    allow = value.as_bool().context("expected boolean allow_replay")?
                }
                "max_passes" => {
                    limit = value
                        .as_u64()
                        .filter(|v| (1..=32).contains(v))
                        .context("max_passes should be 1..32")?
                }
                "passes" => passes = value,
                _ => anyhow::bail!("unknown gpu option {key}"),
            }
        }
    }
    let groups = passes
        .as_array()
        .filter(|v| !v.is_empty())
        .context("expected gpu.passes as non-empty list of metric groups")?;
    ensure!(
        groups.len() == 1 || allow,
        "GPU replay denied, select a single group or authorize replay"
    );
    ensure!(
        groups.len() <= limit as usize,
        "GPU passes exceed max_passes, select a smaller subset"
    );
    for group in groups {
        let names = group.as_array().context("expected GPU metric group")?;
        ensure!(
            if metal {
                names.len() == 1
            } else {
                names.len() <= 128 && (groups.len() == 1 || !names.is_empty())
            },
            "one Metal counter set or up to 128 CUDA metrics per pass"
        );
        let mut unique = BTreeSet::new();
        for name in names {
            let name = name
                .as_str()
                .filter(|s| {
                    !s.trim().is_empty() && s.len() <= 512 && !s.contains(['\0', '\n', '\r'])
                })
                .context("expected native counter name")?;
            ensure!(
                unique.insert(name) && (metal || !name.contains([',', ';'])),
                "duplicate metric or invalid CUDA delimiter"
            );
        }
    }
    ensure!(
        passes.to_string().len() <= 16384,
        "GPU configuration exceeds 16 KiB"
    );
    let count = groups.len();
    let visible = metal.then(super::metal_devices).flatten().map(|devices| {
        devices
            .iter()
            .map(|device| stage_sets(device, groups))
            .collect::<Vec<_>>()
    });
    Ok(json!({
        "source":source,"passes":count,"max_passes":limit,"replay":count>1,"metric_groups":passes,
        "scope":"one prepared program, one measurement, each group executes its range once in the specified order",
        "observer_devices":visible,
        "preflight":if metal {"observer visibility does not establish target access. validate all counter sets and allocate stage buffers on the selected device before release"} else {"CUPTI must schedule each requested group in one pass before release. Split incompatible groups explicitly. An empty group requests only activity and CUDA events."},
        "effects":"the target restores inputs and checks outputs on each pass. synchronization may serialize work. caches and clocks are not reset. writes the source stream and retained original. no automatic retries.",
        "additional_executions":count-1,"independent_trials_added":0,
        "exclusive_access":if metal {
            "no exclusive device access requested. existing encoder counters can conflict"
        } else if groups[0] == json!([]) {
            "requires the process CUPTI subscriber slot, checked during preparation"
        } else {
            "requires the process CUPTI subscriber slot and range profiler access on the selected context, checked during preparation"
        },
        "if_unavailable":"the bundled probe does not enter the workload if required setup fails. if optional and setup can be unwound it runs once without GPU collection or replay."
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn observer_distinguishes_missing_sets_from_unreported_sets_and_stage_denial() {
        let groups = [json!(["timestamp"]), json!(["statistic"])];
        let mut gpu = json!({"stage_sampling":true,"counter_sets_reported":true,
            "available_counter_sets":[{"name":"timestamp"}]});
        assert_eq!(
            stage_sets(&gpu, &groups)["advertised_by_pass"],
            json!([true, false])
        );
        gpu["counter_sets_reported"] = json!(false);
        gpu["available_counter_sets"] = json!([]);
        assert_eq!(
            stage_sets(&gpu, &groups)["advertised_by_pass"],
            json!([null, null])
        );
        gpu["stage_sampling"] = json!(false);
        assert_eq!(
            stage_sets(&gpu, &groups)["advertised_by_pass"],
            json!([false, false])
        );
    }

    #[test]
    fn only_explicit_bounded_groups_enable_replay() {
        let sources = BTreeSet::from(["cuda.events"]);
        let trace = plan(&json!({}), &sources).unwrap();
        assert!(
            trace["exclusive_access"]
                .as_str()
                .unwrap()
                .contains("subscriber")
        );
        let mut request = json!({"gpu":{"passes":[["sm__cycles_active.sum"],["dram__bytes.sum"]]}});
        assert!(plan(&request, &sources).is_err());
        request["gpu"]["allow_replay"] = json!(true);
        assert!(plan(&request, &sources).is_err());
        request["gpu"]["max_passes"] = json!(2);
        let effects = plan(&request, &sources).unwrap();
        assert!(
            effects["exclusive_access"]
                .as_str()
                .unwrap()
                .contains("range profiler")
        );
        assert_eq!(effects["passes"], 2);
        assert_eq!(effects["additional_executions"], 1);
        assert_eq!(effects["independent_trials_added"], 0);
        assert!(plan(&request, &BTreeSet::new()).is_err());
        for bad in [
            json!([]),
            json!([[], []]),
            json!([["x", "x"]]),
            json!([["x;y"]]),
            json!([["x,y"]]),
        ] {
            request["gpu"]["passes"] = bad;
            assert!(plan(&request, &sources).is_err());
        }
        assert!(
            plan(
                &json!({"gpu":{"passes":[["a","b"]]}}),
                &BTreeSet::from(["metal.compute"])
            )
            .is_err()
        );
    }
}
