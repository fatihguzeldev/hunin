use super::process;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const CLR: &str = "Microsoft-Windows-DotNETRuntime";
const EMPTY: &str = "00000000-0000-0000-0000-000000000000";

// A symbolized address alone cannot select a tier, ReJIT or module
// generation. Require the exact loaded range and method in a live module.
type ModuleKey = (u64, u64);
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
    live: BTreeMap<u64, (u64, Lifetime)>,
}

#[derive(Default)]
struct Lifetime {
    modules: BTreeMap<ModuleKey, Module>,
    ranges: BTreeMap<u64, Code>,
    ambiguous: bool,
    suspensions: BTreeMap<u64, Suspension>,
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
        if event["provider"] == CLR {
            details(name, p, row);
        }
        if !ordered {
            return;
        }
        let gc = matches!(
            name,
            "GC/SuspendEEStart" | "GC/SuspendEEStop" | "GC/RestartEEStart" | "GC/RestartEEStop"
        );
        let code = matches!(
            name,
            "Loader/ModuleLoad"
                | "Loader/ModuleUnload"
                | "Method/LoadVerbose"
                | "Method/Load"
                | "Method/UnloadVerbose"
                | "Method/Unload"
        );
        // A boundary without a lifetime could have retired any live match
        // for this PID. Do not bridge the gap using its numeric ID alone.
        let Some((pid, index)) = process(event) else {
            if event["provider"] == CLR && (gc || code) {
                if let Some(pid) = event["process"].as_u64().filter(|n| *n > 0) {
                    self.live.remove(&pid);
                } else {
                    self.live.clear();
                }
            }
            return;
        };
        let (prior, state) = self
            .live
            .entry(pid)
            .or_insert_with(|| (index, Lifetime::default()));
        if *prior != index {
            *prior = index;
            *state = Lifetime::default();
        }
        let time = row["time_ns"].as_i64().unwrap();
        for frame in stack {
            if let Some(version) = state.version(time, frame) {
                frame["generation"] = json!(version);
            }
        }
        if event["provider"] != CLR || !(gc || code) {
            return;
        }
        let Some(clr) = p["ClrInstanceID"].as_u64() else {
            *state = Lifetime::default();
            return;
        };
        if gc {
            state.suspend(clr, name, p, row);
        } else if let Some(module) = p["ModuleID"].as_u64() {
            state.code((clr, module), name, p, event["id"].as_u64().unwrap(), time);
        } else {
            state.ambiguous = true;
        }
    }
}

impl Lifetime {
    fn suspend(&mut self, key: u64, name: &str, p: &Value, row: &mut Value) {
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
        match name {
            "Loader/ModuleLoad" | "Loader/ModuleUnload" => {
                if let Some(old) = self.modules.remove(&module) {
                    for start in old.starts {
                        self.ranges.remove(&start);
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
                let prior = self.ranges.range(..end).next_back();
                if prior.is_some_and(|(_, r)| r.end > start) {
                    // Missing unload, overlapping code or unobserved reuse.
                    self.ambiguous = true;
                    return;
                }
                if let (Some(owner), Some(token)) = (
                    self.modules.get_mut(&module),
                    p["MethodToken"].as_u64().filter(|t| *t != 0),
                ) {
                    owner.starts.insert(start);
                    self.ranges.insert(
                        start,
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
                    && let Some(current) = self.ranges.get(&start)
                    && current.module == module
                    && p["MethodToken"] == current.token
                    && p["MethodID"].as_u64() == current.method
                    && let Some(owner) = self.modules.get_mut(&module)
                {
                    self.ranges.remove(&start);
                    owner.starts.remove(&start);
                }
            }
            _ => {}
        }
    }

    fn version(&self, time: i64, frame: &Value) -> Option<u64> {
        if self.ambiguous {
            return None;
        }
        let address = frame["address"].as_u64()?;
        let (_, code) = self.ranges.range(..=address).next_back()?;
        let owner = self.modules.get(&code.module)?;
        (address < code.end
            && time > code.loaded_at
            && frame["module_pdb"] == owner.pdb
            && frame["token"] == code.token)
            .then_some(code.event)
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
