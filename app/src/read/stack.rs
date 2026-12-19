//! reconstruct one sampled path from retained v8 records. callers choose
//! the edge scan budget and render their own evidence references.
use hunin_core::{
    project::{Error, Project, Result},
    query::RecordRef,
    records::Record,
};
use std::collections::BTreeMap;

const FRAME_LIMIT: usize = 64;

#[derive(Default)]
pub struct Callers(BTreeMap<u64, u64>);

pub struct Frame {
    pub id: String,
    pub function: Option<String>,
    pub location: Option<String>,
}

pub struct Stack {
    pub frames: Vec<Frame>,
    pub truncated: bool,
}

fn invalid() -> Error {
    Error::Invalid("invalid v8 call tree".into())
}

impl Callers {
    pub fn push(&mut self, edge: &Record) -> Result<()> {
        let child = edge.payload["child"].as_u64().ok_or_else(invalid)?;
        let parent = edge.payload["parent"].as_u64().ok_or_else(invalid)?;
        if edge.schema != "v8.edge" || self.0.insert(child, parent).is_some() {
            return Err(invalid());
        }
        Ok(())
    }

    pub fn resolve(
        &self,
        project: &Project,
        reference: RecordRef,
        sample: &Record,
        view: u64,
    ) -> Result<Stack> {
        resolve(project, reference, sample, view, self.0.len(), |node| {
            Ok(self.0.get(&node).copied())
        })
    }
}
pub(super) fn resolve(
    project: &Project,
    mut reference: RecordRef,
    sample: &Record,
    view: u64,
    count: usize,
    mut parent: impl FnMut(u64) -> Result<Option<u64>>,
) -> Result<Stack> {
    if sample.schema != "v8.sample" {
        return Err(invalid());
    }
    let mut node = sample.payload["node"].as_u64().ok_or_else(invalid)?;
    let mut frames = Vec::new();
    // a path with n edges visits at most n + 1 nodes. check the tail for
    // cycles even when the display limit stops further record reads.
    for depth in 0..=count {
        if depth < FRAME_LIMIT {
            reference.id = format!("node:{node}");
            let frame = project.record(&reference, Some(view))?;
            if frame.schema != "v8.node" || frame.payload["id"].as_u64() != Some(node) {
                return Err(invalid());
            }
            frames.push(Frame {
                id: frame.id,
                function: frame.function,
                location: frame.location,
            });
        }
        let Some(parent) = parent(node)? else {
            return Ok(Stack {
                frames,
                truncated: depth >= FRAME_LIMIT,
            });
        };
        node = parent;
    }
    Err(invalid())
}
