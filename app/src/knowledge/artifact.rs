//! retain only explicitly selected material. no path or locator is executable.
use base64::{Engine, engine::general_purpose::STANDARD};
use hunin_core::{
    knowledge::Store,
    project::{Error, ProjectBinding, Result},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const MAX_BYTES: usize = 40 * 1024;
const MAX_INPUT: usize = 16 * 1024 * 1024;
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn unavailable() -> Error {
    Error::NotFound("artifact unavailable".into())
}

pub fn artifact_bytes(store: &Store, reference: &Value) -> Result<Vec<u8>> {
    if reference["kind"] != "entry" {
        return Err(unavailable());
    }
    let item = store.resolve(reference)?;
    let body = &item["body"];
    if item["kind"] != "artifact" || !matches!(body["mode"].as_str(), Some("retained" | "excerpt"))
    {
        return Err(unavailable());
    }
    let bytes = STANDARD
        .decode(body["bytes"].as_str().ok_or_else(unavailable)?)
        .map_err(|_| unavailable())?;
    if bytes.len() > MAX_BYTES
        || bytes.len() != body["length"].as_u64().unwrap_or(u64::MAX) as usize
        || body["sha256"] != digest(&bytes)
    {
        return Err(unavailable());
    }
    Ok(bytes)
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "snake_case", tag = "mode")]
pub enum Retention {
    Retained,
    Excerpt { range: [usize; 2] },
    External { locator: String },
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Import {
    pub length: u64,
    pub sha256: String,
    pub format: String,
    pub retention: Retention,
    pub investigation: Option<String>,
    pub selectors: Vec<Value>,
}

impl Import {
    pub fn new(bytes: &[u8], format: &str, retention: Retention) -> Self {
        Self {
            length: bytes.len() as u64,
            sha256: digest(bytes),
            format: format.into(),
            retention,
            investigation: None,
            selectors: vec![],
        }
    }

    /// the host grants access to one pinned object, never a participant path.
    /// keep the grant for the entire call, including a receipt replay. resolve
    /// the handle lazily so a retry does not require a surviving input.
    pub fn retain<'a>(
        &self,
        store: &Store,
        binding: &ProjectBinding,
        id: &str,
        load: impl FnOnce() -> Result<&'a [u8]>,
    ) -> Result<Value> {
        let intent = json!({"action":"retain","input":self});
        let prior = || store.prepare_write(binding, id, &intent);
        if let Some(receipt) = prior()? {
            return Ok(receipt);
        }
        let material = if self.length > MAX_INPUT as u64 {
            Err(Error::Limit("artifact input".into()))
        } else {
            load().and_then(|bytes| self.material(bytes))
        };
        let body = match material {
            Ok(body) => body,
            Err(e) => return prior()?.ok_or(e),
        };
        let mut item =
            json!({"kind":"artifact","version":1,"body":body,"selectors":self.selectors});
        if let Some(home) = &self.investigation {
            item["investigation"] = json!(home)
        }
        store.commit_write(binding, id, &intent, json!({"entries":[item]}))
    }

    fn material(&self, bytes: &[u8]) -> Result<Value> {
        if self.format.trim().is_empty()
            || self.format.len() > 128
            || self.format.contains(char::is_control)
        {
            return Err(Error::Invalid("artifact format".into()));
        }
        if bytes.len() as u64 != self.length || digest(bytes) != self.sha256 {
            return Err(Error::Conflict("artifact content changed".into()));
        }
        let mut b = json!({"length":self.length,"sha256":self.sha256,"format":self.format});
        let selected = match &self.retention {
            Retention::External { locator } => {
                if locator.trim().is_empty() || locator.contains(char::is_control) {
                    return Err(Error::Invalid("artifact locator".into()));
                }
                b["mode"] = json!("external");
                b["locator"] = json!(locator);
                return Ok(b);
            }
            Retention::Retained => {
                b["mode"] = json!("retained");
                bytes
            }
            Retention::Excerpt {
                range: [start, end],
            } => {
                let slice = bytes
                    .get(*start..*end)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Error::Invalid("artifact range".into()))?;
                b["mode"] = json!("excerpt");
                b["range"] = json!([start, end]);
                b["original_length"] = json!(self.length);
                b["original_sha256"] = json!(self.sha256);
                b["sha256"] = json!(digest(slice));
                b["length"] = json!(slice.len());
                slice
            }
        };
        if selected.len() > MAX_BYTES {
            return Err(Error::Limit("retained bytes".into()));
        }
        b["bytes"] = json!(STANDARD.encode(selected));
        Ok(b)
    }
}

/// explicitly pin the external identity. later locator contents cannot
/// replace the original. this operation never fetches a locator itself.
pub fn materialize<'a>(
    store: &Store,
    binding: &ProjectBinding,
    id: &str,
    reference: &Value,
    load: impl FnOnce(&str) -> Result<&'a [u8]>,
) -> Result<Value> {
    let intent = json!({"action":"materialize","artifact":reference});
    let prior = || store.prepare_write(binding, id, &intent);
    if let Some(receipt) = prior()? {
        return Ok(receipt);
    }
    let prepare = || {
        let item = store.resolve(reference)?;
        let b = &item["body"];
        if item["kind"] != "artifact" || b["mode"] != "external" {
            return Err(unavailable());
        }
        let input = Import {
            length: b["length"].as_u64().ok_or_else(unavailable)?,
            sha256: b["sha256"].as_str().ok_or_else(unavailable)?.into(),
            format: b["format"].as_str().ok_or_else(unavailable)?.into(),
            retention: Retention::Retained,
            investigation: None,
            selectors: vec![],
        };
        input.material(load(b["locator"].as_str().ok_or_else(unavailable)?)?)
    };
    let body = match prepare() {
        Ok(b) => b,
        Err(e) => return prior()?.ok_or(e),
    };
    store.commit_write(
        binding,
        id,
        &intent,
        json!({"entries":[{"kind":"artifact","version":1,"body":body}]}),
    )
}
