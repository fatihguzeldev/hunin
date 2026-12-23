//! Pure expansion and admission. The app persists each position before
//! dispatch, runs the approved capture and records its independent outcomes.
mod compare;
mod declaration;
mod preparation;
pub mod workload;
use anyhow::{Context, Result, bail, ensure};
pub use compare::{compare, compare_trials};
use hunin_analysis::field;
use rand::{SeedableRng, seq::SliceRandom};
use rand_chacha::ChaCha8Rng;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn validate_keys(value: &Value, allowed: &[&str]) -> Result<()> {
    for key in value
        .as_object()
        .context("expected experiment object")?
        .keys()
    {
        ensure!(
            allowed.contains(&key.as_str()),
            "unsupported experiment setting {key}"
        );
    }
    Ok(())
}

fn count(v: &Value, key: &str, default: usize) -> Result<usize> {
    let Some(n) = v.get(key) else {
        return Ok(default);
    };
    let x = n
        .as_u64()
        .filter(|&n| n <= 10_000)
        .with_context(|| format!("{key} must be 0..10000"))?;
    Ok(x as usize)
}

fn validate_case(case: &Value, method: &Value) -> Result<()> {
    validate_keys(
        case,
        &[
            "plan",
            "name",
            "warmups",
            "replays",
            "preparation",
            "external",
        ],
    )?;
    let plan = &case["plan"];
    ensure!(plan.is_object(), "case plan required");
    ensure!(
        plan.get("pid").is_none() || case.get("external").is_some(),
        "a persistent target requires a bounded external operation"
    );
    if let Some(sources) = method.get("required_sources") {
        let default = json!(["process"]);
        let available = plan
            .get("sources")
            .unwrap_or(&default)
            .as_array()
            .context("invalid plan sources")?;
        for id in sources
            .as_array()
            .context("expected required_sources array")?
        {
            ensure!(
                id.is_string()
                    && available
                        .iter()
                        .any(|s| s == id || (&s["id"] == id && s["optional"] != true)),
                "required measurement needs a mandatory source {id}"
            );
        }
    }
    Ok(())
}

pub fn schedule(method: &Value) -> Result<Value> {
    validate_keys(
        method,
        &[
            "cases",
            "comparison",
            "order",
            "repetitions",
            "budget",
            "seed",
            "checks",
            "continue_on",
            "warmups",
            "max_launches",
            "max_device_executions",
            "required_sources",
            "stop_when",
            "replays",
        ],
    )?;
    ensure!(
        method.get("seed").is_none() || method["order"] == "random",
        "seed only valid with random order"
    );
    if let Some(stop) = method.get("stop_when") {
        validate_keys(stop, &["field", "equals"])?;
        ensure!(
            stop["field"].as_str().is_some_and(|s| !s.is_empty()) && stop.get("equals").is_some(),
            "stopping rule needs a field and expected value"
        );
    }
    let cases = method["cases"]
        .as_array()
        .filter(|c| !c.is_empty())
        .context("nonempty cases required")?;
    let mut names = vec![];
    let mut by_name = BTreeMap::new();
    for case in cases {
        validate_case(case, method)?;
        let name = case["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("case name required")?;
        ensure!(
            by_name.insert(name, case).is_none(),
            "duplicate case {name}"
        );
        names.push(name);
    }
    let repetitions = count(method, "repetitions", 1)?;
    ensure!(repetitions > 0, "repetitions must be positive");
    let default = json!("alternating");
    let order = method.get("order").unwrap_or(&default);
    let width = order.as_array().map_or(names.len(), Vec::len);
    let n = width
        .checked_mul(repetitions)
        .context("schedule overflow")?;
    let budget = count(method, "budget", n)?;
    ensure!(
        (1..=10000).contains(&n) && n <= budget,
        "trial count exceeds authorized budget or schedule limit"
    );
    let mut resolved = vec![];
    match order {
        Value::Array(sequence) => {
            for _ in 0..repetitions {
                for key in sequence {
                    let name = key
                        .as_str()
                        .filter(|&s| by_name.contains_key(s))
                        .context("unknown case in order")?;
                    resolved.push(name);
                }
            }
        }
        Value::String(mode) => match mode.as_str() {
            "repeated" => {
                for name in &names {
                    resolved.extend(std::iter::repeat_n(*name, repetitions))
                }
            }
            "alternating" => resolved = names.repeat(repetitions),
            "balanced" => {
                ensure!(
                    repetitions.is_multiple_of(names.len()),
                    "balanced order needs a whole number of rotations"
                );
                for block in 0..repetitions {
                    for i in 0..names.len() {
                        resolved.push(names[(i + block) % names.len()]);
                    }
                }
            }
            "random" => {
                let seed = method["seed"]
                    .as_u64()
                    .context("random order requires seed")?;
                resolved = names.repeat(repetitions);
                resolved.shuffle(&mut ChaCha8Rng::seed_from_u64(seed));
            }
            _ => bail!("unsupported order"),
        },
        _ => bail!("order must be a sequence or a named method"),
    }
    let checks = method.get("checks").cloned().unwrap_or_else(|| json!([]));
    for check in checks.as_array().context("checks must be an array")? {
        validate_keys(check, &["field", "equals", "due", "available", "case"])?;
        ensure!(
            check["field"].as_str().is_some_and(|s| !s.is_empty()) && check.get("equals").is_some(),
            "check needs a field and expected value"
        );
        let due = check
            .get("due")
            .unwrap_or(&json!("trial"))
            .as_str()
            .context("invalid check boundary")?
            .to_owned();
        ensure!(
            matches!(due.as_str(), "trial" | "pair" | "block"),
            "unknown decision boundary"
        );
        ensure!(
            due != "pair"
                || (names.len() == 2 && resolved.chunks(2).all(|p| p.len() == 2 && p[0] != p[1])),
            "pair checks require complete distinct pairs"
        );
        if let Some(available) = check.get("available") {
            ensure!(
                available == "trial" || available == &due,
                "check not available by its decision boundary"
            );
        }
        if let Some(case) = check.get("case") {
            ensure!(
                case.as_str().is_some_and(|s| resolved.contains(&s)),
                "unknown or unscheduled check target"
            );
        }
    }
    if let Some(rules) = method.get("continue_on") {
        for rule in rules.as_array().context("expected continuation list")? {
            ensure!(
                matches!(
                    rule.as_str(),
                    Some(
                        "failed"
                            | "unavailable"
                            | "measurement"
                            | "preparation"
                            | "cancelled"
                            | "skipped"
                            | "conflicting"
                    )
                ),
                "unsupported continuation outcome"
            );
        }
    }
    let mut preparation = preparation::Preparation::default();
    let mut trials = vec![];
    let mut attempts = 0;
    let mut device_executions = 0;
    let mut remaining = 16usize * 1024 * 1024;
    let warmups = count(method, "warmups", 0)?;
    for (i, name) in resolved.iter().enumerate() {
        let case = by_name[name];
        let warmups = count(case, "warmups", warmups)?;
        if let Some(external) = case.get("external") {
            validate_keys(
                external,
                &["boundary", "timeout_ms", "warmup_scope", "warmup_checks"],
            )?;
            ensure!(
                external["boundary"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
                    && external["timeout_ms"]
                        .as_u64()
                        .is_some_and(|v| (1..=86_400_000).contains(&v)),
                "external operation needs a named boundary and finite timeout_ms"
            );
            let plan = &case["plan"];
            ensure!(
                plan["pid"].is_u64()
                    && plan.get("checks").is_none()
                    && plan.get("duration_ms").is_none()
                    && plan
                        .get("sources")
                        .is_none_or(|sources| sources.as_array().is_some_and(|ss| ss.iter().any(
                            |s| s == "process" || s["id"] == "process" && s["optional"] != true
                        ))),
                "external operations need a borrowed target, mandatory process source and explicit boundaries"
            );
        } else {
            attempts += 1 + warmups;
        }
        let replay = count(case, "replays", count(method, "replays", 0)?)?;
        if case.get("external").is_none() {
            device_executions += (1 + replay) * (1 + warmups);
        } else {
            ensure!(replay == 0, "external operations cannot request replay");
        }
        let pair = (cases.len() == 2
            && resolved
                .chunks(2)
                .nth(i / 2)
                .is_some_and(|p| p.len() == 2 && p[0] != p[1]))
        .then_some(i / 2);
        let mut trial = json!({"position":i,"case":name,"pair":pair,"block":i/width,"warmups":warmups,
            "first_effect":if warmups>0{"warmup"}else{"capture"},"replays":replay,"plan":case["plan"]});
        if let Some(external) = case.get("external") {
            trial["external"] = external.clone();
            trial["first_effect"] = json!("attach and wait for begin");
        }
        preparation.resolve(case, &mut trial)?;
        preparation.external(&mut trial)?;
        remaining = remaining
            .checked_sub(serde_json::to_vec(&trial)?.len())
            .context("expanded schedule exceeds limit")?;
        trials.push(trial);
    }
    attempts += preparation.launches;
    ensure!(
        attempts <= count(method, "max_launches", 10_000)?,
        "warmup and trial launch budget exceeded"
    );
    ensure!(
        device_executions <= count(method, "max_device_executions", 10_000)?,
        "device execution budget exceeded"
    );
    let mut plan = json!({"version":1,"order":order,"seed":method["seed"],"random_method":"ChaCha8-v1",
        "budget":budget,"max_launches":attempts,"device_executions":device_executions,"preparations":preparation.launches+trials.iter().map(|trial|trial["warmups"].as_u64().unwrap() as usize).sum::<usize>(),
        "checks":checks,"continue_on":method["continue_on"],"trials":trials,"stop_when":method["stop_when"]});
    if preparation.external_operations > 0 {
        plan["external_operations"] = json!(preparation.external_operations);
        plan["external_wait_budget_ms"] = json!(preparation.external_wait_ms);
        plan["external_effects"] = json!(
            "one begin and finish per warmup and measurement. the deadline covers waiting and work after each ready signal. timeout stops observation and admission, not the borrowed target"
        );
    }
    if let Some(comparison) = method.get("comparison") {
        plan["comparison"] = declaration::bind(comparison, &plan)?;
    }
    Ok(plan)
}

// A retained prefix is useful evidence but cannot establish an equality or
// justify continuing because the program did not print a stop value.
fn observation<'a>(actual: &'a Value, key: &str) -> Option<&'a Value> {
    let path = key.strip_prefix("execution.").unwrap_or(key);
    let lookup = |record| match path {
        "exit" => field(record, "exit").or_else(|| field(record, "exit_code")),
        _ => field(record, path),
    };
    let (subject, value) = [actual, &actual["execution"]]
        .into_iter()
        .skip(usize::from(path != key))
        .find_map(|record| lookup(record).map(|value| (record, value)))?;
    match path.split('.').next()? {
        stream @ ("stdout" | "stderr")
            if subject["exited"] == false || subject[format!("{stream}_truncated")] == true =>
        {
            None
        }
        "exit" | "exit_code" if subject["exited"] == false || value.is_null() => None,
        _ => Some(value),
    }
}

pub fn outcome(schedule: &Value, position: usize, actual: &Value) -> Result<Value> {
    let trial = schedule["trials"]
        .get(position)
        .context("invalid trial position")?;
    let mut verdicts = vec![];
    for check in schedule["checks"].as_array().context("invalid checks")? {
        if check.get("case").is_some_and(|name| name != &trial["case"]) {
            continue;
        }
        let key = check["field"].as_str().context("missing check field")?;
        let observed = observation(actual, key);
        let verdict = match observed {
            None => "unavailable",
            Some(v) if v == &check["equals"] => "passed",
            Some(_) => "failed",
        };
        verdicts.push(json!({"check":check,"verdict":verdict,"observed":observed,
            "rule":"trial.field.equal/1","source":"trial","due":check["due"].as_str().unwrap_or("trial")}));
    }
    let mut blockers = Vec::new();
    let results = actual["checks"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    // The capture's failed status combines check failures and process failure.
    // Keep the actual check verdict for continuation decisions.
    for result in results {
        let reason = if result["invalidated"] == true || result["withdrawn"] == true {
            "unavailable"
        } else {
            match result["verdict"].as_str() {
                Some("conflicting") => "conflicting",
                Some("skipped") => "skipped",
                Some("unavailable") => "unavailable",
                Some("passed") | None if result["passed"] == true => continue,
                Some("failed") | None if result["passed"] == false => "failed",
                _ => "unavailable",
            }
        };
        if !blockers.contains(&reason) {
            blockers.push(reason);
        }
    }
    let failed_output = !blockers.is_empty();
    if let Some(expected) = trial["plan"]["checks"].as_object() {
        for (key, want) in expected {
            let required = if key == "sdk" {
                want.as_object()
                    .context("invalid SDK check")?
                    .keys()
                    .map(|s| format!("sdk.{s}"))
                    .collect()
            } else {
                vec![key.clone()]
            };
            if required
                .iter()
                .any(|name| !results.iter().any(|r| r["name"] == *name))
                && !blockers.contains(&"unavailable")
            {
                blockers.push("unavailable");
            }
        }
    }
    if actual.get("measurement").is_some_and(|m| m != "complete")
        || actual["sources"].as_array().is_some_and(|ss| {
            ss.iter()
                .any(|s| s["required"] == true && s["status"] != "complete")
        })
    {
        blockers.push("measurement");
    }
    if actual
        .get("preparation")
        .is_some_and(|p| p != "passed" && p != "complete" && p != "none")
    {
        blockers.push("preparation");
    }
    match actual["status"].as_str() {
        Some("complete" | "completed") => {}
        Some("failed") => {
            let unexpected_exit = actual["exited"] == true
                && actual["exit_code"] != 0
                && trial["plan"]["checks"].get("exit_code").is_none();
            if !failed_output || (unexpected_exit && !blockers.contains(&"failed")) {
                blockers.push("failed")
            }
        }
        Some("cancelled" | "stopped") => blockers.push("cancelled"),
        Some("partial") => blockers.push("measurement"),
        _ => blockers.push("uncertain"),
    }
    Ok(
        json!({"case":trial["case"],"position":position,"pair":trial["pair"],"block":trial["block"],
        "status":actual["status"],"actual":actual,"checks":verdicts,"blockers":blockers,
        "passed":blockers.is_empty()&&verdicts.iter().all(|v|v["verdict"]=="passed")}),
    )
}

/// Validate every due check, including deferred checks on earlier positions.
pub fn admit(schedule: &Value, history: &[Value]) -> Result<()> {
    let next = schedule["trials"]
        .get(history.len())
        .context("schedule exhausted")?;
    ensure!(
        history.len() < schedule["budget"].as_u64().context("missing budget")? as usize,
        "trial budget exhausted"
    );
    let allowed = |reason: &Value| {
        schedule["continue_on"]
            .as_array()
            .is_some_and(|list| list.contains(reason))
    };
    for (i, item) in history.iter().enumerate() {
        ensure!(item["position"] == i, "unsettled schedule position {i}");
        for blocker in item["blockers"]
            .as_array()
            .context("unknown trial outcome")?
        {
            ensure!(allowed(blocker), "trial {i} blocks admission: {blocker}");
        }
        for check in item["checks"].as_array().context("missing trial checks")? {
            let due = check["due"].as_str().context("missing check boundary")?;
            if due != "trial" && item[due] == next[due] {
                continue;
            }
            ensure!(
                check["verdict"] == "passed" || allowed(&check["verdict"]),
                "trial {i} check {} blocks admission",
                check["verdict"]
            );
        }
        if let Some(key) = schedule["stop_when"]["field"].as_str() {
            let value = observation(&item["actual"], key)
                .with_context(|| format!("missing stopping observation {key}"))?;
            ensure!(
                Some(value) != schedule["stop_when"].get("equals"),
                "stop condition reached at trial {i}"
            );
        }
    }
    Ok(())
}
