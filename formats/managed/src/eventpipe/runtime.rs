use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const CLR: &str = "Microsoft-Windows-DotNETRuntime";
const TPL: &str = "System.Threading.Tasks.TplEventSource";
const EMPTY: &str = "00000000-0000-0000-0000-000000000000";

// A symbolized address alone cannot select a tier, ReJIT or module
// generation. Require the exact loaded range and method in a live module.
type ModuleKey = (u64, u64, u64);
struct Module {
    pdb: String,
    starts: BTreeSet<u64>,
}

struct Code {
    end: u64,
    loaded_at: i64,
    event: u64,
    module: ModuleKey,
    token: u64,
    method: Option<u64>,
}
enum Suspension {
    Requested(i64),
    Stopped(u64, i64),
}

#[derive(Default)]
pub(super) struct Runtime {
    modules: BTreeMap<ModuleKey, Module>,
    ranges: BTreeMap<(u64, u64), Code>,
    ambiguous: BTreeSet<u64>,
    suspensions: BTreeMap<(u64, u64), Suspension>,
}

impl Runtime {
    pub fn project(&mut self, event: &Value, row: &mut Value, stack: &mut [Value], ordered: bool) {
        let name = event["name"].as_str().unwrap_or_default();
        let p = &event["payload"];
        for key in ["activity", "related_activity"] {
            if event[key]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s != EMPTY)
            {
                row[key] = event[key].clone();
            }
        }
        if event["provider"] == TPL {
            task(name, p, row);
        }
        if event["provider"] == CLR {
            details(name, p, row);
        }
        let Some(pid) = event["process"].as_u64().filter(|_| ordered) else {
            return;
        };
        let time = row["time_ns"].as_i64().unwrap();
        for frame in stack {
            if let Some(version) = self.version(pid, time, frame) {
                frame["generation"] = json!(version);
            }
        }
        if event["provider"] != CLR {
            return;
        }
        let Some(clr) = p["ClrInstanceID"].as_u64() else {
            return;
        };
        let id = event["id"].as_u64().unwrap();
        match name {
            "GC/SuspendEEStart" | "GC/SuspendEEStop" | "GC/RestartEEStart" | "GC/RestartEEStop" => {
                self.suspend((pid, clr), name, p, row);
            }
            _ => {
                if let Some(module) = p["ModuleID"].as_u64() {
                    self.code((pid, clr, module), name, p, id, time);
                }
            }
        }
    }

    fn suspend(&mut self, key: (u64, u64), name: &str, p: &Value, row: &mut Value) {
        let time = row["time_ns"].as_i64().unwrap();
        match name {
            "GC/SuspendEEStart" => {
                if self.suspensions.remove(&key).is_none() && p["Reason"] == 1 {
                    self.suspensions.insert(key, Suspension::Requested(time));
                }
            }
            "GC/SuspendEEStop" => {
                if let Some(Suspension::Requested(requested)) = self.suspensions.remove(&key)
                    && requested < time
                {
                    self.suspensions.insert(
                        key,
                        Suspension::Stopped(row["event_id"].as_u64().unwrap(), time),
                    );
                }
            }
            "GC/RestartEEStart" => {
                if let Some(Suspension::Stopped(start_id, stopped)) = self.suspensions.remove(&key)
                    && let Some(elapsed) = time.checked_sub(stopped).filter(|v| *v > 0)
                {
                    row["pause_ns"] = json!(elapsed);
                    row["suspended_event"] = json!(start_id);
                }
            }
            "GC/RestartEEStop" => {
                self.suspensions.remove(&key);
            }
            _ => {}
        }
    }

    fn code(&mut self, module: ModuleKey, name: &str, p: &Value, id: u64, time: i64) {
        let pid = module.0;
        match name {
            "Loader/ModuleLoad" | "Loader/ModuleUnload" => {
                if let Some(old) = self.modules.remove(&module) {
                    for start in old.starts {
                        self.ranges.remove(&(pid, start));
                    }
                }
                if name == "Loader/ModuleLoad"
                    && let Some(pdb) = p["ManagedPdbSignature"]
                        .as_str()
                        .filter(|s| !s.is_empty() && *s != EMPTY)
                {
                    self.modules.insert(
                        module,
                        Module {
                            pdb: pdb.to_owned(),
                            starts: BTreeSet::new(),
                        },
                    );
                }
            }
            "Method/LoadVerbose" | "Method/Load" => {
                let Some(start) = p["MethodStartAddress"].as_u64() else {
                    return;
                };
                let Some(end) = p["MethodSize"]
                    .as_u64()
                    .and_then(|n| start.checked_add(n))
                    .filter(|&e| e > start)
                else {
                    return;
                };
                let prior = self.ranges.range((pid, 0)..(pid, end)).next_back();
                if prior.is_some_and(|(_, r)| r.end > start) {
                    // Missing unload, overlapping code or unobserved reuse.
                    self.ambiguous.insert(pid);
                    return;
                }
                if let (Some(owner), Some(token)) = (
                    self.modules.get_mut(&module),
                    p["MethodToken"].as_u64().filter(|t| *t != 0),
                ) {
                    owner.starts.insert(start);
                    self.ranges.insert(
                        (pid, start),
                        Code {
                            end,
                            loaded_at: time,
                            event: id,
                            module,
                            method: p["MethodID"].as_u64(),
                            token,
                        },
                    );
                }
            }
            "Method/UnloadVerbose" | "Method/Unload" => {
                if let Some(start) = p["MethodStartAddress"].as_u64()
                    && let Some(current) = self.ranges.get(&(pid, start))
                    && current.module == module
                    && p["MethodToken"] == current.token
                    && p["MethodID"].as_u64() == current.method
                    && let Some(owner) = self.modules.get_mut(&module)
                {
                    self.ranges.remove(&(pid, start));
                    owner.starts.remove(&start);
                }
            }
            _ => {}
        }
    }

    fn version(&self, pid: u64, time: i64, frame: &Value) -> Option<u64> {
        if self.ambiguous.contains(&pid) {
            return None;
        }
        let address = frame["address"].as_u64()?;
        let (_, code) = self.ranges.range((pid, 0)..=(pid, address)).next_back()?;
        let owner = self.modules.get(&code.module)?;
        (address < code.end
            && time > code.loaded_at
            && frame["module_pdb"] == owner.pdb
            && frame["token"] == code.token)
            .then_some(code.event)
    }
}

fn task(name: &str, p: &Value, row: &mut Value) {
    let Some(id) = p["TaskID"].as_u64().filter(|x| *x != 0) else {
        return;
    };
    row["task"] = json!(id);
    row["scheduler"] = p["OriginatingTaskSchedulerID"].clone();
    let mut links = vec![];
    if name == "TaskScheduled/Send"
        && let Some(parent) = p["OriginatingTaskID"].as_u64().filter(|x| *x != 0)
    {
        links.push(json!({"from":{"task":parent},"to":{"task":id},"type":"scheduled task","authority":"observed"}));
    }
    if let Some(thread) = row["worker"].as_u64() {
        let ty = match name {
            "TaskScheduled/Send" => Some("scheduled task"),
            "TaskExecute/Start" => Some("started task"),
            "TaskWait/Send" => Some("wait requested"),
            _ => None,
        };
        if let Some(ty) = ty {
            links.push(
                json!({"from":{"worker":thread},"to":{"task":id},"type":ty,"authority":"observed"}),
            );
        }
    }
    if !links.is_empty() {
        row["links"] = Value::Array(links);
    }
}

fn details(name: &str, p: &Value, row: &mut Value) {
    if let Some(v) = p.get("ClrInstanceID") {
        row["context"] = v.clone();
    }
    match name {
        "GC/AllocationTick" => {
            row["sample_weight_bytes"] = p
                .get("AllocationAmount64")
                .unwrap_or(&p["AllocationAmount"])
                .clone();
            row["trigger_object_bytes"] = p["ObjectSize"].clone();
            row["trigger_type"] = p["TypeName"].clone();
            row["heap"] = p["HeapIndex"].clone();
        }
        "GC/HeapStats" => {
            row["heap_size_bytes"] = p["TotalHeapSize"].clone();
            row["promoted_bytes"] = p["TotalPromoted"].clone();
            row["generation_sizes_bytes"] = Value::Array(
                (0..5)
                    .map(|i| p[format!("GenerationSize{i}")].clone())
                    .collect(),
            );
        }
        "GC/Start" | "GC/Stop" => {
            row["gc_id"] = p["Count"].clone();
            row["generation_collected"] = p["Depth"].clone();
            row["reason"] = p["Reason"].clone();
        }
        "Method/LoadVerbose"
        | "Method/UnloadVerbose"
        | "Method/Load"
        | "Method/Unload"
        | "Method/JittingStarted" => {
            row["method_id"] = p["MethodID"].clone();
            row["module_id"] = p["ModuleID"].clone();
            row["method_name"] = p["MethodName"].clone();
            row["signature"] = p["MethodSignature"].clone();
            row["tier"] = p["OptimizationTier"].clone();
            row["rejit_id"] = p["ReJITID"].clone();
            row["code_address"] = p["MethodStartAddress"].clone();
            row["code_bytes"] = p["MethodSize"].clone();
        }
        "Loader/ModuleLoad" | "Loader/ModuleUnload" => {
            row["module_id"] = p["ModuleID"].clone();
            row["module"] = p["ModuleILPath"].clone();
            row["module_pdb"] = p["ManagedPdbSignature"].clone();
        }
        "Contention/Stop" => row["contention_ns"] = p["DurationNs"].clone(),
        _ => {}
    }
}
