use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct Key(
    pub i64,
    pub String,
    pub String,
    pub String,
    pub String,
    pub String,
);
impl Key {
    pub fn reference(&self, view: u64) -> Value {
        let mut r = json!({"kind":self.1,"id":self.5,"view":view});
        if !self.2.is_empty() {
            r["run"] = json!(self.2);
        }
        if !self.3.is_empty() {
            r["source"] = json!(self.3);
        }
        if !self.4.is_empty() {
            r[if self.1 == "request" {
                "caller"
            } else {
                "event_kind"
            }] = json!(self.4);
        }
        r
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Page {
    pub view: u64,
    pub cutoff: Option<u64>,
    pub generation: u64,
    pub after: Option<Key>,
}

impl Frame<'_> {
    fn signer(&self, request: &Value) -> Result<Hmac<Sha256>> {
        let mut normalized = request.clone();
        let fields = normalized.as_object_mut().ok_or_else(invalid)?;
        fields.remove("continuation");
        fields.remove("mode");
        let mut signer = Hmac::<Sha256>::new_from_slice(&self.reader.key).map_err(|_| invalid())?;
        signer.update(b"hunin.browse/1\0");
        signer.update(&serde_json::to_vec(&(
            &self.binding,
            self.grant,
            normalized,
        ))?);
        Ok(signer)
    }
    pub fn encode(&self, request: &Value, page: &Page) -> Result<String> {
        let mut signer = self.signer(request)?;
        let mut bytes = serde_json::to_vec(page)?;
        signer.update(&bytes);
        bytes.extend(signer.finalize().into_bytes());
        Ok(B64.encode(bytes))
    }
    pub fn page(&self, q: &Value) -> Result<Page> {
        let (generation, cutoff): (u64, u64) = if index::available(self.db)? {
            self.db
                .query_row("SELECT generation,cutoff FROM search_state", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
        } else {
            (0, 0)
        };
        if let Some(c) = q.get("continuation") {
            let token = c
                .as_str()
                .filter(|t| !self.summary && t.len() <= 8192)
                .ok_or_else(invalid)?;
            let bytes = B64.decode(token).map_err(|_| invalid())?;
            let (data, mac) = bytes.split_at(bytes.len().checked_sub(32).ok_or_else(invalid)?);
            let mut signer = self.signer(q)?;
            signer.update(data);
            signer.verify_slice(mac).map_err(|_| invalid())?;
            let p: Page = serde_json::from_slice(data)?;
            if p.view > self.view
                || p.generation != 0 && (generation != p.generation || p.cutoff > Some(cutoff))
            {
                return Err(Error::Conflict(
                    "browse view unavailable, restart search".into(),
                ));
            }
            return Ok(p);
        }
        let view = match q.get("view") {
            Some(v) => v
                .as_u64()
                .filter(|v| *v <= self.view)
                .ok_or_else(|| Error::NotFound("view unavailable".into()))?,
            None => self.view,
        };
        let indexed = matches!(q["match"].as_str(), Some("text" | "fuzzy"))
            || q.get("selector").is_some()
                && (generation > 0 && cutoff >= view || q.get("run").is_none());
        Ok(Page {
            view,
            cutoff: if !indexed {
                Some(view)
            } else if generation == 0 {
                None
            } else {
                Some(cutoff.min(view))
            },
            generation: if indexed { generation } else { 0 },
            after: None,
        })
    }
}

pub(super) fn summary(q: &Value, allowed: &[&str]) -> Result<bool> {
    let fields = q.as_object().ok_or_else(invalid)?;
    if fields.keys().any(|k| {
        !["mode", "continuation", "view"].contains(&k.as_str()) && !allowed.contains(&k.as_str())
    }) {
        return Err(invalid());
    }
    match q.get("mode") {
        None => Ok(!fields.contains_key("continuation")),
        Some(m) if m == "summary" => Ok(true),
        Some(m) if m == "browse" => Ok(false),
        _ => Err(invalid()),
    }
}

impl Page {
    pub fn envelope(&self, f: &Frame, q: &Value) -> Result<Value> {
        let mut reply = json!({"view":self.view,"cutoff":self.cutoff,"scope":q.get("scope").cloned().unwrap_or(json!("history")),"items":[],"more":"no","search":"complete","reasons":[]});
        if let Some(pair) = q.get("selector") {
            reply["selector"] = pair.clone();
        }
        if self.cutoff.is_none() {
            partial(&mut reply, "index unavailable");
            reply["next"] = json!("browse catalog");
        } else if self.cutoff != Some(self.view) {
            partial(&mut reply, "index lag");
        }
        if f.summary && self.cutoff.is_some() {
            reply["browse"] = json!(f.encode(q, self)?);
        }
        Ok(reply)
    }
}

pub(super) fn partial(reply: &mut Value, reason: &str) {
    reply["search"] = json!("partial");
    let reasons = reply["reasons"].as_array_mut().unwrap();
    if !reasons.iter().any(|v| v == reason) {
        reasons.push(json!(reason));
    }
}

pub(super) fn compact(item: &mut Value) {
    if let Some(obj) = item.as_object_mut() {
        obj.retain(|k, _| {
            matches!(
                k.as_str(),
                "ref"
                    | "revision"
                    | "status"
                    | "disputed"
                    | "withdrawn"
                    | "kind"
                    | "limited"
                    | "uncertain"
                    | "state"
                    | "coverage"
                    | "applicability"
                    | "incomplete"
                    | "failed"
                    | "pending"
                    | "invalidated"
            )
        });
        if let Some(evaluation) = obj.get_mut("applicability") {
            *evaluation = json!({"state":evaluation["state"],"verified":evaluation["verified"]});
        }
        obj.insert("details".into(), json!("open"));
    }
}

pub(super) fn pack(reply: &mut Value, items: Vec<Value>, limit: usize) -> usize {
    let mut used = size(reply) + 370;
    let mut output = Vec::new();
    for mut item in items {
        if size(&item) + used + 1 > limit || size(&item) > limit / 2 {
            compact(&mut item);
        }
        used += size(&item) + 1;
        if used > limit {
            break;
        }
        output.push(item);
    }
    let n = output.len();
    reply["items"] = Value::Array(output);
    n
}

impl Reader<'_> {
    // wrap the adapter's normalized arguments and the underlying page
    // position together so a client needs only one continuation.
    fn route(&self, tool: &str) -> Result<Hmac<Sha256>> {
        let binding = self.store.project().binding();
        let generation = self.access.generation(&binding).ok_or_else(invalid)?;
        let mut signer = Hmac::<Sha256>::new_from_slice(&self.key).map_err(|_| invalid())?;
        signer.update(b"hunin.route/1\0");
        signer.update(&serde_json::to_vec(&(binding, generation, tool))?);
        Ok(signer)
    }
    pub fn cursor(&self, tool: &str, value: &Value) -> Result<String> {
        let mut bytes = serde_json::to_vec(value)?;
        let mut signer = self.route(tool)?;
        signer.update(&bytes);
        bytes.extend(signer.finalize().into_bytes());
        Ok(B64.encode(bytes))
    }
    pub fn resume_cursor(&self, tool: &str, token: &str) -> Result<Value> {
        let bytes = B64.decode(token).map_err(|_| invalid())?;
        let (data, mac) = bytes.split_at(bytes.len().checked_sub(32).ok_or_else(invalid)?);
        let mut signer = self.route(tool)?;
        signer.update(data);
        signer.verify_slice(mac).map_err(|_| invalid())?;
        Ok(serde_json::from_slice(data)?)
    }
}
