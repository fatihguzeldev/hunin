//! Process membership is independent of control authority. Only the owned
//! Child in the session can be signalled.
use crate::{
    platforms::{self, Instance},
    stream::Source,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

#[derive(Default)]
pub(crate) struct Family {
    children: BTreeMap<u32, (String, u64)>,
    unresolved: u64,
    lost: u64,
    enumerations: u64,
}

fn bind_child(pid: u32, parent: &Instance) -> Result<Instance> {
    let child = platforms::sample(pid)?.instance;
    ensure!(
        child.parent == parent.pid,
        "parent changed during enumeration"
    );
    parent.verify(&platforms::sample(parent.pid)?.instance)?;
    // Toolhelp keeps the creator PID after the creator exits. That PID
    // may now refer to a different process, even during a stable read.
    #[cfg(windows)]
    platforms::verify_creation_order(parent, &child)?;
    Ok(child)
}

impl Family {
    pub fn follow(
        &mut self,
        instances: &mut BTreeMap<u32, Instance>,
        source: &mut Source,
        start: Instant,
    ) {
        let entries = match platforms::parents() {
            Ok(entries) => entries,
            Err(e) => {
                source.reject(e);
                return;
            }
        };
        self.enumerations += 1;
        let mut checked = BTreeSet::new();
        loop {
            let before = instances.len();
            for &(pid, parent) in &entries {
                if !instances.contains_key(&pid)
                    && let Some(known) = instances.get(&parent)
                    && checked.insert(pid)
                {
                    match bind_child(pid, known) {
                        Ok(child) => {
                            self.children
                                .insert(pid, (known.id(), start.elapsed().as_nanos() as u64));
                            instances.insert(pid, child);
                        }
                        Err(error) => {
                            self.unresolved += 1;
                            source.reject(format!(
                                "unverified descendant {pid} of {parent}: {error}"
                            ));
                        }
                    }
                }
            }
            if before == instances.len() {
                break;
            }
        }
    }
    pub fn annotate(&self, root: u32, pid: u32, row: &mut Value) {
        if let Some((parent, at)) = self.children.get(&pid) {
            row["process_role"] = json!("descendant");
            row["parent_at_discovery"] = json!(parent);
            row["discovered_ns"] = json!(at);
        } else {
            row["process_role"] = json!(if root == pid { "root" } else { "peer" });
        }
    }
    pub fn lost(&mut self, pid: u32) {
        self.children.remove(&pid);
        self.lost += 1;
    }
    pub fn summary(&self, instances: &BTreeMap<u32, Instance>) -> Value {
        json!({
            "enumerations":self.enumerations, "unverified_candidates":self.unresolved,
            "lost_members":self.lost, "population":"unknown",
            "descendants_at_last_poll":self.children.len(),
            "last_observed_descendants":self.children.keys().filter_map(|id|instances.get(id))
                .take(128).map(Instance::id).collect::<Vec<_>>(),
            "omitted_descendants":self.children.len().saturating_sub(128),
            "descendant_exit":"unverified after last poll",
        })
    }
}
