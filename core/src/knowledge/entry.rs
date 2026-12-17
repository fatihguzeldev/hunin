use super::*;
use crate::project::{ProjectBinding, encode_bounded, validate_id};
use std::collections::BTreeSet;

pub(super) fn fields(v: &Value, allowed: &[&str]) -> Result<()> {
    let map = v.as_object().ok_or_else(|| invalid("object"))?;
    if let Some(k) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid(k));
    }
    Ok(())
}
fn list<'a>(v: &'a Value, k: &str) -> Result<&'a Vec<Value>> {
    v[k].as_array().ok_or_else(|| invalid(k))
}
fn text(v: &Value, k: &str) -> Result<()> {
    let s = string(v, k)?;
    if s.trim().is_empty() || s.len() > 4096 {
        return Err(invalid(k));
    }
    Ok(())
}
fn condition(v: &Value) -> Result<()> {
    let s = v.as_str().ok_or_else(|| invalid("condition"))?;
    if !matches!(
        s,
        "build"
            | "mapping"
            | "driver"
            | "dependencies"
            | "input"
            | "config"
            | "runtime"
            | "collector"
            | "caller"
            | "clock"
            | "host"
            | "warmup"
            | "oracle"
            | "consumer"
    ) && !s
        .strip_prefix("project.")
        .is_some_and(|suffix| !suffix.trim().is_empty())
    {
        return Err(invalid("condition"));
    }
    validate_id(s)
}
fn statement(item: &Value) -> Result<()> {
    let b = &item["body"];
    let kind = string(item, "kind")?;
    let links = list(item, "links")?;
    let count = |role: &str| links.iter().filter(|l| l["role"] == role).count();
    if matches!(kind, "decision" | "question") && !item["investigation"].is_string() {
        return Err(invalid("home"));
    }
    if matches!(kind, "decision" | "claim") {
        let mut seen = BTreeSet::new();
        for k in list(b, "requires")? {
            condition(k)?;
            if !seen.insert(k.as_str()) {
                return Err(invalid("duplicate condition"));
            }
        }
    }
    if kind != "association" {
        text(b, "text")?
    }
    match kind {
        "note" => fields(b, &["text"]),
        "requirement" => {
            fields(b, &["text", "scope"])?;
            text(b, "scope")?;
            validate_id(string(b, "scope")?)
        }
        "claim" => {
            fields(b, &["text", "requires", "basis"])?;
            match string(b, "basis")? {
                "hypothesis" => Ok(()),
                "interpretation" if count("supports") > 0 => Ok(()),
                _ => Err(invalid("claim basis or support")),
            }
        }
        "question" => match string(b, "state")? {
            "open" => fields(b, &["text", "state"]),
            "answered" if count("supports") == 0 => Err(invalid("answer support")),
            "answered" | "withdrawn" => {
                fields(b, &["text", "state", "answer"])?;
                text(b, "answer")
            }
            _ => Err(invalid("question state")),
        },
        "decision" => match string(b, "state")? {
            "proposed" => fields(b, &["text", "state", "requires"]),
            "accepted" | "rejected" | "withdrawn" => {
                fields(b, &["text", "state", "reason", "requires"])?;
                text(b, "reason")
            }
            _ => Err(invalid("decision state")),
        },
        "association" => {
            if count("on") != 1 {
                return Err(invalid("association target"));
            }
            if b["relation"] == "correction" {
                fields(b, &["relation", "reason"])?;
                text(b, "reason")?
            } else {
                fields(b, &["relation"])?
            }
            match (string(b, "relation")?, links.len()) {
                ("labels", 1) if !list(item, "selectors")?.is_empty() => Ok(()),
                ("includes", 1) if item["investigation"].is_string() => Ok(()),
                ("related", 2) if count("related") == 1 => Ok(()),
                ("correction", 2) if count("corrects_record") == 1 => Ok(()),
                _ => Err(invalid("association")),
            }
        }
        _ => Err(invalid("statement kind")),
    }
}

fn identity(r: &Value) -> Value {
    let mut key = r.clone();
    if let Some(m) = key.as_object_mut() {
        m.remove("view");
        m.remove("project");
    }
    key
}

struct Admission<'a> {
    db: &'a Connection,
    binding: &'a ProjectBinding,
    revision: u64,
    local: &'a [Value],
    observed: bool,
    edges: Vec<(String, Value)>,
}
impl Admission<'_> {
    fn reference(&mut self, r: &mut Value, role: &str) -> Result<Value> {
        if self.edges.len() >= 256 {
            return Err(Error::Limit("outgoing references".into()));
        }
        let local = r["kind"] == "local";
        if local {
            fields(r, &["kind", "slot"])?;
            let slot = r["slot"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .and_then(|i| self.local.get(i))
                .ok_or_else(|| invalid("local slot"))?;
            *r = json!({"kind":"entry","id":slot["id"],"view":self.revision});
        }
        if let Some(p) = r.get("project")
            && p != &json!(self.binding)
        {
            return Err(Error::ForeignProject);
        }
        let mut keys = vec!["kind", "project", "id", "view"];
        match string(r, "kind")? {
            "request" => {
                if r.get("caller").is_some() {
                    keys.push("caller");
                    validate_id(string(r, "caller")?)?
                }
            }
            "record" | "source_event" => {
                keys.extend(["run", "source"]);
                if r["kind"] == "source_event" {
                    keys.push("event_kind")
                }
            }
            "context" | "source" | "target" | "relationship" => keys.push("run"),
            "entry" | "investigation" | "run" => {}
            _ => return Err(invalid("reference kind")),
        }
        fields(r, &keys)?;
        let view = r["view"].as_u64().ok_or_else(|| invalid("view"))?;
        if !local && !(self.observed && r["kind"] == "run") && view >= self.revision {
            return Err(unavailable());
        }
        let target = resolve(self.db, r)?;
        if role == "requires"
            && !(r["kind"] == "entry"
                && matches!(target["kind"].as_str(), Some("requirement" | "selection"))
                || r["kind"] == "context"
                    && (target["subject"] == "hunin.output-check"
                        || target["id"] == "output-check"))
        {
            return Err(invalid("prerequisite"));
        }
        self.edges.push((role.into(), r.clone()));
        Ok(target)
    }
    fn body(&mut self, v: &mut Value) -> Result<()> {
        if v["kind"] == "local"
            || v.get("view").is_some() && v.get("id").is_some() && v["kind"].is_string()
        {
            self.reference(v, "body")?;
        } else if let Some(m) = v.as_object_mut() {
            for x in m.values_mut() {
                self.body(x)?
            }
        } else if let Some(a) = v.as_array_mut() {
            for x in a {
                self.body(x)?
            }
        }
        Ok(())
    }
    fn links(&mut self, item: &mut Value) -> Result<()> {
        let association = item["kind"] == "association";
        let mut seen = BTreeSet::new();
        let links = item["links"]
            .as_array_mut()
            .ok_or_else(|| invalid("links"))?;
        for link in links.iter_mut() {
            fields(link, &["ref", "role"])?;
            let role = string(link, "role")?.to_owned();
            match role.as_str() {
                "on" | "related" => {}
                "supports" | "contradicts" | "requires" if !association => {}
                "corrects_record" if association => {}
                _ => return Err(invalid("role")),
            }
            self.reference(&mut link["ref"], &role)?;
            if !seen.insert(link.to_string()) {
                return Err(invalid("duplicate link"));
            }
        }
        if association && links.len() == 2 {
            if identity(&links[0]["ref"]) == identity(&links[1]["ref"]) {
                return Err(invalid("same endpoint"));
            }
            if item["body"]["relation"] == "correction" {
                let published = |role| -> Result<u64> {
                    let r = endpoint(item, role)?;
                    if r["kind"] != "record" {
                        return Err(invalid("record correction"));
                    }
                    Ok(self.db.query_row(
                        "SELECT revision FROM records WHERE run=? AND source=? AND id=?",
                        params![string(r, "run")?, string(r, "source")?, string(r, "id")?],
                        |row| row.get(0),
                    )?)
                };
                if published("on")? <= published("corrects_record")? {
                    return Err(invalid("correction order"));
                }
            }
        }
        Ok(())
    }
    fn root(&mut self, item: &mut Value, id: &str) -> Result<String> {
        let withdrawn = item["withdrawn"]
            .as_bool()
            .ok_or_else(|| invalid("withdrawn"))?;
        if list(item, "replaces")?.is_empty() {
            if withdrawn || item.get("revision_reason").is_some() {
                return Err(invalid("revision without predecessor"));
            }
            return Ok(id.into());
        }
        text(item, "revision_reason")?;
        let mut root = None;
        let mut parents = std::collections::BTreeMap::new();
        for r in item["replaces"].as_array_mut().unwrap() {
            if r["kind"] != "entry" {
                return Err(invalid("predecessor"));
            }
            let prior = self.reference(r, "replaces")?;
            let pid = string(r, "id")?.to_owned();
            let name: String = self.db.query_row(
                "SELECT root FROM knowledge_entries WHERE id=?",
                [&pid],
                |row| row.get(0),
            )?;
            if root.as_ref().is_some_and(|old| old != &name) || parents.insert(pid, prior).is_some()
            {
                return Err(invalid("predecessor root"));
            }
            root = Some(name);
        }
        for old in parents.values() {
            if old["kind"] != item["kind"] || old["investigation"] != item["investigation"] {
                return Err(invalid("predecessor kind or home"));
            }
            if item["kind"] == "association" {
                let role = if item["body"]["relation"] == "correction" {
                    "corrects_record"
                } else {
                    "on"
                };
                if old["body"]["relation"] != item["body"]["relation"]
                    || identity(endpoint(old, role)?) != identity(endpoint(item, role)?)
                {
                    return Err(invalid("association scope"));
                }
            }
        }
        if withdrawn && parents.first_key_value().unwrap().1["body"] != item["body"] {
            return Err(invalid("withdrawal body"));
        }
        let root = root.unwrap();
        if parents.len() > 1 {
            let current = leaves(self.db, &root, self.revision)?;
            if current.len() != parents.len()
                || current
                    .iter()
                    .any(|v| !parents.contains_key(v["entry_id"].as_str().unwrap_or_default()))
            {
                return Err(Error::Conflict("merge requires all current leaves".into()));
            }
        }
        Ok(root)
    }
}
fn endpoint<'a>(item: &'a Value, role: &str) -> Result<&'a Value> {
    list(item, "links")?
        .iter()
        .find(|l| l["role"] == role)
        .map(|l| &l["ref"])
        .ok_or_else(|| invalid("endpoint"))
}

fn advance(db: &Connection, item: &Value, revision: u64) -> Result<()> {
    let b = &item["body"];
    let retiring = b["action"] == "retire";
    let key = if retiring {
        string(b, "key")?
    } else {
        string(&b["definition"], "key")?
    };
    let current = head(db, key, revision)?;
    let previous = b.get("previous").ok_or_else(|| invalid("previous"))?;
    let ok = match &current {
        None => previous.is_null() && !retiring,
        Some(old) => {
            previous["kind"] == "entry"
                && previous["id"] == old["entry_id"]
                && old["revision"] != revision
                && if retiring {
                    old["body"]["action"] == "register" && list(item, "selectors")?.is_empty()
                } else {
                    old["body"]["definition"] != b["definition"]
                        || old["selectors"] != item["selectors"]
                }
        }
    };
    if !ok {
        return Err(Error::Conflict(
            "capability head changed or definition unchanged".into(),
        ));
    }
    db.execute(
        "INSERT INTO knowledge_heads VALUES(?,?,?)",
        params![key, revision, string(item, "entry_id")?],
    )?;
    Ok(())
}

pub(super) fn insert(
    db: &Connection,
    binding: &ProjectBinding,
    item: &mut Value,
    revision: u64,
    local: &[Value],
    trusted: bool,
    observed: bool,
) -> Result<()> {
    fields(
        item,
        &[
            "version",
            "kind",
            "body",
            "investigation",
            "selectors",
            "links",
            "replaces",
            "revision_reason",
            "withdrawn",
            "attributes",
        ],
    )?;
    if item["version"] != 1
        || !item["body"].is_object()
        || item.get("attributes").is_some_and(|x| !x.is_object())
    {
        return Err(invalid("envelope"));
    }
    if item.get("investigation").is_some() {
        project::require_id(db, "investigations", string(item, "investigation")?)?
    }
    let selectors = list(item, "selectors")?;
    if selectors.len() > 16 {
        return Err(Error::Limit("selectors".into()));
    }
    let mut seen = BTreeSet::new();
    for s in selectors {
        retrieval::validate_selector(s)?;
        if !seen.insert(s.to_string()) {
            return Err(invalid("duplicate selector"));
        }
    }
    let mut admission = Admission {
        db,
        binding,
        revision,
        local,
        observed,
        edges: vec![],
    };
    let kind = string(item, "kind")?.to_owned();
    let origin = match kind.as_str() {
        "snapshot" | "artifact" | "selection" | "capability" if trusted => {
            if !list(item, "links")?.is_empty() || !list(item, "replaces")?.is_empty() {
                return Err(invalid("immutable entry"));
            }
            if kind == "capability" {
                let body = &mut item["body"];
                for field in ["previous", "provenance"] {
                    if let Some(v) = body.get_mut(field) {
                        admission.body(v)?
                    }
                }
            } else if kind != "artifact" {
                admission.body(&mut item["body"])?
            }
            if kind == "selection" {
                "derived"
            } else if observed {
                "observed"
            } else {
                "contributed"
            }
        }
        _ => {
            statement(item)?;
            admission.links(item)?;
            if kind == "claim" {
                "inferred"
            } else {
                "contributed"
            }
        }
    };
    if encode_bounded(&item["body"])?.len() > 65536 {
        return Err(Error::Limit("entry body".into()));
    }
    let id = Project::new_id()?;
    let root = admission.root(item, &id)?;
    if !item["investigation"].is_string()
        && list(item, "selectors")?.is_empty()
        && admission.edges.is_empty()
        && !matches!(kind.as_str(), "capability" | "snapshot" | "artifact")
    {
        return Err(invalid("no anchor"));
    }
    item["entry_id"] = json!(id);
    item["revision"] = json!(revision);
    item["slot"] = json!(local.len());
    item["origin"] = json!(origin);
    db.execute(
        "INSERT INTO knowledge_entries(id,revision,slot,kind,home,root,body) VALUES(?,?,?,?,?,?,?)",
        params![
            id,
            revision,
            local.len(),
            kind,
            item["investigation"].as_str(),
            root,
            encode_bounded(item)?
        ],
    )?;
    for (ordinal, (role, r)) in admission.edges.iter().enumerate() {
        db.execute(
            "INSERT INTO knowledge_edges VALUES(?,?,?,?,?,?,?,?)",
            params![
                id,
                ordinal,
                role,
                string(r, "kind")?,
                r["run"].as_str().unwrap_or_default(),
                r["source"].as_str().unwrap_or_default(),
                string(r, "id")?,
                r["view"].as_u64()
            ],
        )?;
    }
    if kind == "capability" {
        advance(db, item, revision)?
    }
    Ok(())
}
