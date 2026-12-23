mod limits;
use crate::{platforms, sources};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
};

pub fn discover() -> Value {
    candidates(&json!({})).expect("unfiltered inventory")
}
pub fn candidates(args: &Value) -> Result<Value> {
    let mut inventory = sources::inventory();
    inventory["sdk_languages"] = json!(crate::bindings::LANGUAGES);
    inventory["host"] = json!({"os":env::consts::OS,"architecture":env::consts::ARCH,"logical_parallelism":std::thread::available_parallelism().ok().map(|n|n.get()),"ci":env::var_os("CI").is_some()});
    inventory["host"]["system"] = platforms::environment::details();
    let mut selection = args.clone();
    inventory["targets"] = if let Some(value) = args.get("pid") {
        ensure!(
            args.get("mode").is_none_or(|m| m == "attach")
                && args.get("node_heap_recording").is_none(),
            "a running process requires attach discovery without historical heap lookup"
        );
        selection["mode"] = json!("attach");
        platforms::selected_target(pid(value)?, args.get("lifetime"))?
    } else {
        ensure!(
            args.get("lifetime").is_none(),
            "process lifetime requires a pid"
        );
        platforms::targets()
    };
    #[cfg(target_os = "macos")]
    {
        inventory["host"]["profile_sources"] = platforms::counters::apple::inventory();
    }
    #[cfg(target_os = "linux")]
    {
        inventory["host"]["profile_sources"] = platforms::events::inventory();
    }
    #[cfg(windows)]
    {
        inventory["host"]["profile_sources"] = platforms::profiles::discover();
    }
    inventory["effects"] =
        json!("passive OS process, system and counter definition inspection only");
    sources::capabilities::select(&mut inventory, &selection)?;
    Ok(inventory)
}
pub(crate) fn file_binding(path: &Path) -> Result<Value> {
    let path = path
        .canonicalize()
        .with_context(|| format!("cannot resolve input {}", path.display()))?;
    ensure!(path.is_file(), "input must be a regular file");
    let mut hash = Sha256::new();
    let bytes = std::io::copy(&mut fs::File::open(&path)?, &mut hash)?;
    Ok(json!({"path":path,"bytes":bytes,"sha256":format!("{:x}",hash.finalize())}))
}
fn executable(program: &str, cwd: &Path, plan: &Value) -> Result<PathBuf> {
    let paths = plan["env"]["PATH"]
        .as_str()
        .map(Into::into)
        .or_else(|| env::var_os("PATH"))
        .unwrap_or_default();
    let dirs = if Path::new(program).components().count() > 1 {
        vec![cwd.to_owned()]
    } else {
        env::split_paths(&paths).collect()
    };
    for dir in dirs {
        let path = cwd.join(dir).join(program);
        #[cfg(windows)]
        let path = if path.extension().is_none() {
            path.with_extension("exe")
        } else {
            path
        };
        if path.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if path.metadata()?.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
            return Ok(path);
        }
    }
    bail!("executable missing or not runnable: {program}")
}
fn pid(v: &Value) -> Result<u32> {
    Ok(v.as_u64()
        .filter(|&n| n > 0 && n <= i32::MAX as u64)
        .context("expected positive PID")? as u32)
}
fn millis(plan: &Value, key: &str, default: u64) -> Result<u64> {
    match plan.get(key) {
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=86_400_000).contains(n))
            .with_context(|| format!("{key} should be 1..86400000 ms")),
        None => Ok(default),
    }
}
fn bind_helper(offer: &mut Value, binding: &mut Value, name: &str, path: &Path) -> Result<()> {
    match file_binding(path) {
        Ok(file) => binding[name] = file,
        Err(error) if error.is::<std::io::Error>() => {
            offer["available"] = json!(false);
            offer["reason"] = json!(format!("{name} unavailable: {error:#}"));
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

pub fn preview(plan: &Value) -> Result<Value> {
    for key in plan.as_object().context("expected plan")?.keys() {
        ensure!(
            matches!(
                key.as_str(),
                "mode"
                    | "argv"
                    | "redact_args"
                    | "cwd"
                    | "env"
                    | "stdin"
                    | "pid"
                    | "lifetime"
                    | "sources"
                    | "max_instrumentation"
                    | "interval_ms"
                    | "duration_ms"
                    | "preparation_ms"
                    | "peers"
                    | "descendants"
                    | "inputs"
                    | "checks"
                    | "sdk_check_scope"
                    | "rolling"
                    | "jfr_events"
                    | "jfr_metadata"
                    | "node_heap_fields"
                    | "eventpipe_providers"
                    | "jfr_tool"
                    | "eventpipe_tool"
                    | "xdebug"
                    | "gpu"
                    | "linux_events"
                    | "linux_sample"
                    | "etw_io"
                    | "etw_pmcs"
                    | "etw_scope"
                    | "instruments"
                    | "instruments_tables"
                    | "metal_set"
                    | "browser_context"
                    | "bun_scripts"
                    | "browser_page"
                    | "browser_script"
                    | "browser_wait"
                    | "browser_worker"
                    | "browser_frame"
                    | "browser_instrument"
                    | "function"
            ),
            "unknown recording setting {key}"
        );
    }
    if let Some(rolling) = plan.get("rolling") {
        for (key, v) in rolling.as_object().context("rolling must be an object")? {
            ensure!(
                matches!(key.as_str(), "max_rows" | "max_bytes")
                    && v.as_u64().is_some_and(|n| n > 0),
                "invalid rolling setting {key}"
            )
        }
    }
    let attach = plan.get("pid").is_some();
    ensure!(
        attach || plan.get("lifetime").is_none(),
        "process lifetime requires a pid"
    );
    let mode = if let Some(m) = plan.get("mode") {
        m.as_str().context("invalid mode")?
    } else if attach {
        "attach"
    } else {
        "launch"
    };
    ensure!(
        matches!(mode, "attach" | "launch" | "prepared") && attach == (mode == "attach"),
        "attach requires pid. Launch and prepared work require argv without pid"
    );
    let cwd = if let Some(dir) = plan.get("cwd") {
        PathBuf::from(dir.as_str().context("invalid cwd")?).canonicalize()?
    } else {
        env::current_dir()?
    };
    ensure!(cwd.is_dir(), "invalid working directory");
    let mut binding =
        json!({"plan_sha256":format!("{:x}",Sha256::digest(serde_json::to_vec(plan)?)),"cwd":cwd});
    binding["host_system"] = platforms::environment::details();
    if let Some(vars) = plan.get("env") {
        for (key, v) in vars.as_object().context("invalid env")? {
            ensure!(
                !key.is_empty()
                    && !key.contains(['=', '\0'])
                    && !key.to_uppercase().starts_with("HUNIN_")
                    && v.as_str().is_some_and(|s| !s.contains('\0')),
                "invalid or reserved environment setting"
            );
        }
    }
    let mut inputs = vec![];
    if let Some(paths) = plan.get("inputs") {
        for path in paths
            .as_array()
            .context("inputs must be an array of paths")?
        {
            inputs.push(file_binding(
                &cwd.join(path.as_str().context("invalid input path")?),
            )?);
        }
    }
    let mut args = vec![];
    if attach {
        for key in ["argv", "redact_args", "env", "stdin", "cwd"] {
            ensure!(
                plan.get(key).is_none(),
                "cannot set {key} on a running process"
            )
        }
        let instance = platforms::sample(pid(&plan["pid"])?)?.instance;
        ensure!(
            plan.get("lifetime").is_none_or(|s| s == &instance.lifetime),
            "selected process lifetime changed"
        );
        binding["target"] = json!(instance);
    } else {
        for a in plan["argv"].as_array().context("argv must be an array")? {
            args.push(
                a.as_str()
                    .filter(|s| !s.contains('\0'))
                    .context("invalid argument")?,
            );
        }
        if let Some(indices) = plan.get("redact_args") {
            ensure!(
                indices.as_array().is_some_and(|values| values
                    .iter()
                    .all(|i| i.as_u64().is_some_and(|i| i > 0 && i < args.len() as u64))),
                "redact_args expects argument positions after the executable"
            );
        }
        let program = args.first().context("empty argv")?;
        let resolved = executable(program, &cwd, plan)?;
        binding["program"] = file_binding(&resolved)?;
        binding["launch_path"] = json!(resolved);
        if let Some(arg) = args
            .get(1)
            .filter(|a| !a.starts_with('-') && cwd.join(a).is_file())
        {
            let mut input = file_binding(&cwd.join(arg))?;
            if plan["redact_args"]
                .as_array()
                .is_some_and(|indices| indices.contains(&json!(1)))
            {
                input["path"] = json!("[redacted]");
            }
            inputs.push(input);
        }
        if let Some(stdin) = plan.get("stdin") {
            ensure!(stdin.is_string(), "stdin must be a string")
        }
    }
    binding["inputs"] = json!(inputs);
    let mut peers = vec![];
    if let Some(p) = plan.get("peers") {
        let mut selected = BTreeSet::new();
        for item in p.as_array().context("peers must be a PID array")? {
            let peer = pid(item)?;
            ensure!(
                plan["pid"] != peer && selected.insert(peer),
                "peers must be distinct from each other and the root"
            );
            peers.push(platforms::sample(peer)?.instance);
        }
    }
    binding["peers"] = json!(peers);
    if let Some(follow) = plan.get("descendants") {
        ensure!(follow.is_boolean(), "descendants must be boolean")
    }
    if let Some(checks) = plan.get("checks") {
        ensure!(!attach, "output checks require a launch");
        for (k, v) in checks.as_object().context("checks must be an object")? {
            ensure!(
                match k.as_str() {
                    "exit_code" => v.is_i64(),
                    "stdout" | "stderr" => v.is_string(),
                    "sdk" => v.is_object(),
                    _ => false,
                },
                "unknown or invalid output check {k}"
            );
        }
    }
    let mut offers = vec![];
    let mut seen = BTreeSet::new();
    let defaults = json!(["process"]);
    let mut admission = sources::Admission::default();
    let requests = plan
        .get("sources")
        .unwrap_or(&defaults)
        .as_array()
        .context("sources must be an array")?;
    // Optional launch helpers cannot claim an exclusive hook ahead of a
    // required one. Preserve the caller's ordering in the public inventory.
    let mut ordered: Vec<_> = requests.iter().enumerate().collect();
    ordered.sort_by_key(|(_, r)| r["optional"] == true);
    for (index, request) in ordered {
        let id = request
            .as_str()
            .or_else(|| request["id"].as_str())
            .context("source needs id")?;
        ensure!(
            !id.is_empty() && seen.insert(id),
            "duplicate or empty source {id}"
        );
        if let Some(opts) = request.as_object() {
            ensure!(
                opts.keys().all(|k| matches!(k.as_str(), "id" | "optional")),
                "unsupported source setting for {id}"
            )
        }
        let required = match request.get("optional") {
            Some(v) => !v.as_bool().context("optional must be boolean")?,
            None => true,
        };
        let mut offer = json!({"id":id});
        let mut reason = if let Some(p) = sources::provider(id) {
            offer = p.describe();
            if plan.get("rolling").is_some() {
                offer["monitoring"] = p.monitoring();
            }
            offer["launch_instrumentation"] = json!(p.launch_instrumentation());
            admission.check(&p, mode, plan, &binding, &args, &cwd)
        } else {
            Some("unimplemented source")
        };
        if reason.is_none() {
            match sources::conversion(id, plan, &cwd) {
                Ok(Some(spec)) => {
                    binding["conversion"] = spec.clone();
                    offer["conversion"] = spec;
                }
                Err(error) if error.is::<std::io::Error>() => {
                    reason = Some("converter or converter input unavailable");
                }
                Err(error) => return Err(error),
                Ok(None) => {}
            }
        }
        offer["available"] = json!(reason.is_none());
        offer["required"] = json!(required);
        offer["reason"] = json!(reason);
        offers.push((index, offer));
    }
    offers.sort_by_key(|&(index, _)| index);
    let mut offers: Vec<_> = offers.into_iter().map(|(_, offer)| offer).collect();
    if !peers.is_empty() || plan["descendants"] == true {
        let process = offers
            .iter_mut()
            .find(|s| s["id"] == "process")
            .context("peers and descendants require the process source")?;
        process["membership"] = json!({
            "peers":peers.iter().map(|p|p.id()).collect::<Vec<_>>(),
            "follow_descendants":plan["descendants"] == true,
            "population":"observed process lifetimes only. Short-lived or inaccessible members can be missed",
            "attribution":"parentage and explicit selection do not establish request ownership",
        });
    }
    ensure!(
        plan["checks"].get("sdk").is_none()
            || offers
                .iter()
                .any(|s| s["id"] == "sdk" && s["required"] == true),
        "SDK checks require a required sdk source"
    );
    for (key, source) in [
        ("jfr_events", "hotspot.jfr"),
        ("jfr_metadata", "hotspot.jfr"),
        ("node_heap_fields", "node.memory"),
        ("eventpipe_providers", "coreclr.eventpipe"),
        ("jfr_tool", "hotspot.jfr"),
        ("eventpipe_tool", "coreclr.eventpipe"),
        ("xdebug", "php.calls"),
    ] {
        ensure!(
            plan.get(key).is_none() || seen.contains(source),
            "{key} requires {source}"
        );
    }
    if let Some(offer) = offers.iter_mut().find(|s| s["id"] == "node.memory") {
        sources::node_heap::selection(plan, offer)?;
    }
    ensure!(
        plan.get("linux_events").is_none()
            || (cfg!(target_os = "linux") && seen.contains("hardware")),
        "linux_events requires hardware on Linux"
    );
    ensure!(
        plan.get("linux_sample").is_none()
            || (cfg!(target_os = "linux") && seen.contains("linux.perf")),
        "linux_sample requires linux.perf on Linux"
    );
    #[cfg(target_os = "linux")]
    for offer in &mut offers {
        let (key, selected) = match offer["id"].as_str() {
            Some("hardware") => (
                "events",
                platforms::events::selection(plan).map(|s| {
                    if offer["monitoring"].is_object() {
                        sources::capabilities::selected_counters(&mut offer["monitoring"], &s);
                    }
                    json!(s)
                }),
            ),
            Some("linux.perf") if plan.get("linux_sample").is_some() => (
                "sampling",
                platforms::events::sampling(&plan["linux_sample"]).map(|s| json!(s)),
            ),
            _ => continue,
        };
        match selected {
            Ok(definition) => offer[key] = definition,
            Err(error) if error.is::<std::io::Error>() => {
                offer["available"] = json!(false);
                offer["reason"] = json!(format!("{error:#}"));
            }
            Err(error) => return Err(error),
        }
    }
    #[cfg(any(target_os = "macos", windows))]
    if let Some(offer) = offers.iter_mut().find(|o| o["id"] == "hardware") {
        offer["events"] = platforms::counters::events();
    }
    if let Some(path) = plan.get("xdebug") {
        let extension = Path::new(path.as_str().context("expected absolute Xdebug path")?);
        ensure!(extension.is_absolute(), "Xdebug extension must be absolute");
        if let Some(offer) = offers
            .iter_mut()
            .find(|o| o["id"] == "php.calls" && o["available"] == true)
        {
            bind_helper(offer, &mut binding, "xdebug", extension)?;
        }
    }
    ensure!(
        plan.get("etw_scope").is_none()
            || (plan["etw_scope"] == "system" && seen.contains("windows.etw")),
        "etw_scope=system requires windows.etw"
    );
    if let Some(io) = plan.get("etw_io") {
        ensure!(
            io.is_boolean() && plan["etw_scope"] == "system",
            "etw_io requires a boolean and etw_scope=system"
        );
    }
    if let Some(offer) = offers.iter_mut().find(|o| o["id"] == "windows.etw") {
        offer["etw_io"] = json!(plan["etw_io"] == true);
    }
    if let Some(pmcs) = plan.get("etw_pmcs") {
        let ids: Vec<u32> =
            serde_json::from_value(pmcs.clone()).context("expected ETW source numbers")?;
        ensure!(
            plan["etw_scope"] == "system"
                && (1..=64).contains(&ids.len())
                && ids.iter().collect::<BTreeSet<_>>().len() == ids.len(),
            "etw_pmcs requires etw_scope=system and 1 to 64 distinct source numbers"
        );
        #[cfg(windows)]
        if let Some(offer) = offers.iter_mut().find(|o| o["id"] == "windows.etw") {
            limits::pmcs(offer, &platforms::profiles::discover(), &ids);
        }
    }
    ensure!(
        plan["etw_scope"] != "system"
            || !plan["redact_args"]
                .as_array()
                .is_some_and(|a| !a.is_empty()),
        "system ETW retains raw command lines and cannot honor private argument indices"
    );
    let instruments = if seen.contains("macos.instruments") {
        let mode = match plan.get("instruments") {
            None => "time",
            Some(v) => v.as_str().context("expected Instruments mode")?,
        };
        ensure!(
            matches!(mode, "time" | "system" | "metal" | "counters"),
            "unknown Instruments mode"
        );
        ensure!(
            !plan["redact_args"]
                .as_array()
                .is_some_and(|a| !a.is_empty()),
            "Instruments retains raw command lines"
        );
        let mut tables = Vec::new();
        if let Some(extra) = plan.get("instruments_tables") {
            for value in extra
                .as_array()
                .filter(|items| (1..=8).contains(&items.len()))
                .context("expected 1 to 8 Instruments table names")?
            {
                let name = value.as_str().context("expected Instruments table name")?;
                ensure!(
                    (1..=256).contains(&name.len())
                        && !name.chars().any(char::is_control)
                        && !name.trim().is_empty()
                        && !tables.contains(&name),
                    "invalid or duplicate Instruments table"
                );
                tables.push(name);
            }
        }
        let settings = json!({"mode":mode,"tables":tables,"template": if mode == "counters" {"CPU Counters"} else {"Time Profiler"},"limit_ms":60000,"shared_activity":mode!="time" || !tables.is_empty(),"original":"trace bundle and exported XML"});
        for source in offers.iter_mut().filter(|s| s["id"] == "macos.instruments") {
            source["instruments"] = settings.clone();
            #[cfg(target_os = "macos")]
            if source["available"] == true {
                bind_helper(
                    source,
                    &mut binding,
                    "xctrace",
                    &platforms::instruments::executable(),
                )?;
            }
        }
        settings
    } else {
        ensure!(
            plan.get("instruments").is_none() && plan.get("instruments_tables").is_none(),
            "instruments requires macos.instruments"
        );
        Value::Null
    };
    if let Some(set) = plan.get("metal_set") {
        ensure!(
            seen.contains("metal.compute")
                && set
                    .as_str()
                    .is_some_and(|v| !v.is_empty() && !v.contains('\0')),
            "metal_set requires a native counter name and metal.compute"
        );
    }
    if plan.get("bun_scripts").is_some() {
        ensure!(
            mode == "prepared",
            "bun_scripts requires a prepared recording"
        );
        let source = offers
            .iter_mut()
            .find(|offer| offer["id"] == "bun.cpu" && offer["required"] == true)
            .context("bun_scripts requires a required bun.cpu source")?;
        let modules = sources::javascript::bun::select(plan, &binding)?;
        source["bun_scripts"] = modules.clone();
        binding["bun_scripts"] = modules;
    }
    sources::browsers::bind(plan, mode, &args, &cwd, &seen, &offers, &mut binding)?;
    let gpu = sources::gpu::plan(plan, &seen)?;
    if !gpu.is_null() {
        for offer in &mut offers {
            if offer["id"] == gpu["source"] {
                offer["gpu"] = gpu.clone();
                offer["gpu"]["program_sha256"] = binding["program"]["sha256"].clone();
            }
        }
    }
    limits::instrumentation(plan, &mut offers)?;
    // Preserve requested groups on a declined offer. Only an enabled GPU
    // helper receives a pass schedule or consumes extra execution budget.
    let gpu = offers
        .iter()
        .find(|s| s["available"] == true && s["id"] == gpu["source"])
        .map_or(Value::Null, |_| gpu);
    let passes = gpu["passes"].as_u64().unwrap_or(1);
    let admissible = offers
        .iter()
        .all(|s| s["required"] == false || s["available"] == true);
    Ok(
        json!({"binding":binding,"admissible":admissible,"mode":mode,"sources":offers,"checks":plan["checks"],"sdk_check_scope":crate::bindings::checks::scopes(plan)?,
        "interval_ms":millis(plan,"interval_ms",50)?,"duration_ms":millis(plan,"duration_ms",0)?,"preparation_ms":millis(plan,"preparation_ms",5000)?,
        "max_instrumentation":plan["max_instrumentation"],
        "effects":{"launches":if attach{0}else{1},"attach":attach,"stop":"detach without termination","terminate":if attach{"denied"}else{"launched root only"},"passes":passes,"gpu":gpu,"instruments":instruments,"browser_context":binding["browser_context"],"bun_scripts":binding["bun_scripts"],
        "stdio":"explicit stdin or EOF. stdout and stderr drained into bounded 1 MiB prefixes, up to 100 ms close wait per pipe. Inherited HUNIN_* transport variables removed","sensitive":["output","paths","workload records","native profiles"],"storage":"64 MiB per original, 16 MiB per stream. Producer disk usage unbounded. Exit profiles after early stop remain in private staging for separate import. No automatic conversion after closure.","clock":"recording relative monotonic nanoseconds. SDK source timestamps kept separately.","overhead":"unmeasured"}}),
    )
}
