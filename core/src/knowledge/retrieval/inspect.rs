use super::page::{Key, Page};
use super::*;
use crate::{control::CALLER, project::ProjectBinding};
use rusqlite::OptionalExtension;

fn pair_matches(pairs: &Keys, q: &Value) -> bool {
    let s = &q["selector"];
    s.is_null()
        || pairs
            .iter()
            .any(|(kind, key)| s["kind"] == *kind && s["key"] == *key)
}

fn slice_matches(body: &Value, r: &Value, data: &Value, rev: u64) -> bool {
    body["inputs"].as_array().is_some_and(|inputs| {
        inputs.iter().any(|i| {
            let spec = &i["spec"];
            i["source"]["id"] == r["source"]
                && i["run"]["id"] == r["run"]
                && i["cutoff"].as_u64().is_some_and(|c| rev <= c)
                && spec["schema"] == data["schema"]
                && spec["version"] == data["schema_version"]
                && spec["where"].as_object().is_some_and(|fields| {
                    fields
                        .iter()
                        .all(|(k, v)| data["payload"].get(k) == Some(v))
                })
        })
    })
}

// The reverse index omits caller and event_kind. Check these candidates
// against the typed citations before following an unrelated item's links.
fn cites(value: &Value, r: &Value) -> bool {
    match value {
        Value::Object(_)
            if value["kind"].is_string() && value["id"].is_string() && value["view"].is_u64() =>
        {
            value["kind"] == r["kind"]
                && value["id"] == r["id"]
                && value["run"] == r["run"]
                && value["source"] == r["source"]
                && value["event_kind"] == r["event_kind"]
                && value["caller"].as_str().unwrap_or(CALLER)
                    == r["caller"].as_str().unwrap_or(CALLER)
        }
        Value::Object(map) => map.values().any(|v| cites(v, r)),
        Value::Array(items) => items.iter().any(|v| cites(v, r)),
        _ => false,
    }
}

impl Frame<'_> {
    pub fn disposition(&self, r: &Value, data: &Value, view: u64, out: &mut Value) -> Result<()> {
        if data["kind"] == "capability" {
            let key = data["body"]["definition"]
                .get("key")
                .unwrap_or(&data["body"]["key"])
                .as_str()
                .ok_or_else(invalid)?;
            let current = super::super::head(self.db, key, view)?.ok_or_else(invalid)?;
            self.charge(size(&current))?;
            let head = json!({"kind":"entry","id":current["entry_id"],"view":view});
            self.permit(&head)?;
            self.authorize(&current)?;
            out["status"] = json!(if data["entry_id"] != current["entry_id"] {
                "superseded"
            } else if current["body"]["action"] == "retire" {
                "retired"
            } else {
                "active"
            });
            out["head"] = head;
            out["availability"] = json!("unchecked");
            return Ok(());
        }
        let leaves=self.collect("SELECT json_object('ref',json_object('kind','entry','id',e.id,'view',?2),'withdrawn',json_extract(e.body,'$.withdrawn'),'reason',json_extract(e.body,'$.revision_reason')) FROM knowledge_entries e WHERE e.root=(SELECT root FROM knowledge_entries WHERE id=?1) AND e.revision<=?2
            AND NOT EXISTS(SELECT 1 FROM knowledge_edges p JOIN knowledge_entries n ON n.id=p.entry WHERE p.role='replaces' AND p.kind='entry' AND p.id=e.id AND n.revision<=?2) ORDER BY e.id",
            params![r["id"].as_str(),view])?;
        let conflict = leaves.len() != 1;
        let state = if conflict {
            "disputed"
        } else if leaves[0]["withdrawn"] == 1 {
            "withdrawn"
        } else if leaves[0]["ref"]["id"] != r["id"] {
            "superseded"
        } else {
            "current"
        };
        if state != "current" {
            out["corrections"] = json!(leaves);
        }
        if conflict {
            out["disputed"] = json!(true);
        }
        out["status"] = json!(state);
        Ok(())
    }

    pub fn related(
        &self,
        r: &Value,
        data: &Value,
        rev: u64,
        view: u64,
        out: &mut Value,
    ) -> Result<Keys> {
        let run = r["run"].as_str().unwrap_or_default();
        let source = r["source"].as_str().unwrap_or_default();
        let mut keys = Keys::new();
        let scoped = matches!(r["kind"].as_str(), Some("request" | "source_event"));
        let mut links = self.collect_matching(
            "SELECT DISTINCT e.body FROM knowledge_edges x JOIN knowledge_entries e ON x.entry=e.id
             WHERE x.kind=?1 AND x.run=?2 AND x.source=?3 AND x.id=?4 AND e.revision<=?5
               AND x.role!='replaces' ORDER BY e.revision DESC,e.id",
            params![r["kind"].as_str(), run, source, r["id"].as_str(), view],
            |entry| !scoped || cites(&entry["links"], r) || cites(&entry["body"], r),
        )?;
        if r["kind"] == "record" {
            for group in self.collect("SELECT e.body FROM knowledge_edges x JOIN knowledge_entries e ON x.entry=e.id WHERE x.kind='source' AND x.run=?1 AND x.id=?2 AND e.kind='selection' AND e.revision<=?3 AND x.view>=?4",params![run,source,view,rev])?{
                if slice_matches(&group["body"],r,data,rev){links.push(group);}
            }
        }
        let mut related = Vec::new();
        let mut seen = BTreeSet::new();
        let mut pending = std::collections::VecDeque::from(links);
        while let Some(e) = pending.pop_front() {
            let id = e["entry_id"].as_str().ok_or_else(invalid)?;
            if !seen.insert(id.to_owned()) {
                continue;
            }
            let er = json!({"kind":"entry","id":id,"view":view});
            self.permit(&er)?;
            let mut link = json!({"ref":er,"kind":e["kind"],"revision":e["revision"]});
            self.disposition(&er, &e, view, &mut link)?;
            if link["status"] == "current" {
                if e["body"]["relation"] == "labels" {
                    keys.extend(super::keys("entry", &e));
                }
                if e["body"]["relation"] == "correction"
                    || e["links"].as_array().is_some_and(|a| {
                        a.iter()
                            .any(|l| l["role"] == "contradicts" && (!scoped || cites(&l["ref"], r)))
                    })
                {
                    out["disputed"] = json!(true);
                }
            } else if link["status"] == "disputed" {
                out["disputed"] = json!(true);
            }
            if e["kind"] == "selection" && self.summary {
                pending.extend(self.collect("SELECT e.body FROM knowledge_edges x JOIN knowledge_entries e ON e.id=x.entry WHERE x.kind='entry' AND x.id=?1 AND e.revision<=?2 AND x.role!='replaces'",params![id,view])?);
            }
            related.push(link);
        }
        if !related.is_empty() {
            out["related"] = json!(related);
        }
        Ok(keys)
    }

    pub fn effects(&self, run: &str, view: u64) -> Result<Vec<Value>> {
        self.collect(
            "SELECT json_object(
                 'ref',json_object('kind','request','id',c.id,'caller',c.caller,'view',?2),
                 'revision',c.revision,
                 'state',json_extract(c.body,'$.state'),
                 'action',json_extract(c.body,'$.action'),
                 'cleanup',json_extract(c.body,'$.result.cleanup'),
                 'cleanup_pending',json(CASE json_type(c.body,'$.result.cleanup_pending')
                     WHEN 'true' THEN 'true' WHEN 'false' THEN 'false' END),
                 'measurement',json_extract(c.body,'$.arguments.measurement.definition'),
                 'selectors',json_extract(c.body,'$.arguments.selectors')
             )
             FROM knowledge_controls c
             WHERE json_extract(c.body,'$.run_id')=?1 AND c.revision<=?2
               AND c.revision=(
                   SELECT max(revision) FROM knowledge_controls
                   WHERE caller=c.caller AND id=c.id AND revision<=?2
               )
             ORDER BY c.revision DESC,c.caller,c.id",
            params![run, view],
        )
    }

    pub fn assessment(&self, r: &Value, q: &Value, view: u64) -> Result<Value> {
        if q.get("target").is_none() {
            return Ok(json!({"state":"unknown","missing":["target"]}));
        }
        let uses = q["use"]
            .as_array()
            .map_or_else(|| vec![&q["use"]], |l| l.iter().collect());
        let uses: Vec<_> = uses.into_iter().filter_map(Value::as_str).collect();
        self.calculate(|remaining| {
            self.access()
                .evaluate(r, &q["target"], &uses, view, remaining)
        })
    }

    pub fn item(
        &self,
        r: &Value,
        data: &Value,
        rev: u64,
        view: u64,
        q: &Value,
    ) -> Result<Option<Value>> {
        let kind = r["kind"].as_str().ok_or_else(invalid)?;
        let mut out = json!({"ref":r,"revision":rev,"kind":kind});
        let mut pairs = keys(kind, data);
        match kind {
            "entry" => {
                self.disposition(r, data, view, &mut out)?;
                out["kind"] = data["kind"].clone();
                out["origin"] = data["origin"].clone();
                let body = &data["body"];
                if data["kind"] == "selection" {
                    let mut excluded = false;
                    for input in body["inputs"].as_array().into_iter().flatten() {
                        excluded |= q.get("run").is_some_and(|v| *v != input["run"]["id"])
                            || q.get("source").is_some_and(|v| *v != input["source"]["id"])
                            || q.get("schema").is_some_and(|v| {
                                v["name"] != input["spec"]["schema"]
                                    || v["version"] != input["spec"]["version"]
                            });
                    }
                    if excluded {
                        out["limited"] = json!("controls outside requested scope");
                    } else {
                        for name in ["checks", "meaning", "result", "method"] {
                            out[name] = body[name].clone();
                        }
                        out["coverage"] = body["result"]["coverage"].clone();
                        if body["checks"]
                            .as_array()
                            .is_some_and(|a| a.iter().any(|x| x["outcome"] == "failed"))
                        {
                            out["failed"] = json!(true);
                        }
                    }
                } else if data["kind"] == "capability" {
                    out["definition"] = body["definition"].clone();
                } else if let Some(t) = body.get("text") {
                    out["text"] = t.clone();
                    if let Some(state) = body.get("state") {
                        out["state"] = state.clone();
                    }
                }
                if self.summary && data["links"].as_array().is_some_and(|a| !a.is_empty()) {
                    out["links"] = data["links"].clone();
                }
                if data["kind"] == "association" {
                    out["relation"] = body["relation"].clone();
                    out["links"] = data["links"].clone();
                }
            }
            "source" => {
                out["origin"] = json!("declaration");
                out["closed"] = data["closed"].clone();
                if q["selector"]["kind"] == "schema" {
                    out["schema"] = q["selector"]["key"].clone();
                    out["contract"] = data["definition"]["metadata"]["hunin_custom_schemas"]
                        [q["selector"]["key"].as_str().ok_or_else(invalid)?]
                    .clone();
                }
            }
            "record" => {
                if let Some(digest) = index::contract(
                    self.db,
                    r["run"].as_str().ok_or_else(invalid)?,
                    r["source"].as_str().ok_or_else(invalid)?,
                    data["schema"].as_str().ok_or_else(invalid)?,
                )? {
                    self.charge(digest.len())?;
                    out["digest"] = json!(digest);
                    pairs.insert(("schema".into(), data["schema"].as_str().unwrap().into()));
                }
                for name in [
                    "schema",
                    "schema_version",
                    "subject",
                    "time",
                    "payload",
                    "value_ref",
                ] {
                    if let Some(v) = data.get(name) {
                        out[name] = v.clone();
                    }
                }
                out["origin"] = json!("record");
                out["source"] =
                    json!({"kind":"source","id":r["source"],"run":r["run"],"view":view});
                self.permit(&out["source"])?;
            }
            "run" => {
                pairs = index::pinned_keys(self.db, &data["conditions"], view)?;
                let effects = self.effects(r["id"].as_str().ok_or_else(invalid)?, view)?;
                for effect in &effects {
                    if effect["action"] == "launch" {
                        pairs.extend(index::pinned_keys(self.db,&json!({"capability":effect["measurement"],"selectors":effect["selectors"]}),view)?);
                        if self.summary && !effect["measurement"].is_null() {
                            let quantities = self.calculate(|remaining| {
                                self.access().quantities(r, view, remaining)
                            })?;
                            self.charge(size(&quantities))?;
                            self.authorize(&quantities)?;
                            out["quantities"] = quantities;
                        }
                    }
                    let state = effect["state"].as_str();
                    if matches!(state, Some("failed" | "cancelled")) {
                        out["failed"] = json!(true);
                    }
                    if matches!(state, Some("accepted" | "dispatched" | "uncertain"))
                        || effect["cleanup_pending"] == true
                    {
                        out["pending"] = json!(true);
                    }
                }
                out["effects"] = json!(effects);
                out["investigation"] = data["investigation"].clone();
            }
            "investigation" => {
                out["name"] = data["name"].clone();
                out["history"] = json!({"investigation":r["id"],"view":view});
            }
            _ => {}
        }
        if kind != "investigation" {
            let labels = self.related(r, data, rev, view, &mut out)?;
            if !pair_matches(&pairs, q) && !pair_matches(&labels, q) {
                return Ok(None);
            }
            if q.get("selector").is_none() {
                out["selectors"] = json!(
                    pairs
                        .into_iter()
                        .map(|(kind, key)| json!({"kind":kind,"key":key}))
                        .collect::<Vec<_>>()
                );
                self.authorize(&out["selectors"])?;
            } else {
                out["match"] = json!(if pair_matches(&pairs, q) {
                    "direct"
                } else {
                    "labels"
                });
            }
        }
        if q.get("use").is_some() {
            out["applicability"] = self.assessment(r, q, view)?;
        }
        Ok(Some(out))
    }

    pub fn inspect(&self, k: &Key, q: &Value, p: &Page) -> Result<Option<Value>> {
        let r = k.reference(p.view);
        let data = self.data(&r)?;
        self.item(&r, &data, k.0.unsigned_abs(), p.view, q)
    }
    pub fn data(&self, r: &Value) -> Result<Value> {
        self.permit(r)?;
        if r["kind"] == "record" {
            let sql="SELECT seq,body_bytes,revision,subject,function,operation,location,schema_name,schema_version,
                CASE WHEN body_bytes>32768 AND json_type(body,'$.payload.file')='text'
                    AND length(CAST(json_extract(body,'$.payload.file') AS BLOB))<=512 THEN json_extract(body,'$.payload.file') END,
                CASE WHEN body_bytes>32768 AND schema_name='sdk.event' AND json_type(body,'$.payload.name')='text'
                    AND length(CAST(json_extract(body,'$.payload.name') AS BLOB))<=512 THEN json_extract(body,'$.payload.name') END
                FROM records WHERE run=?1 AND source=?2 AND id=?3 AND revision<=?4";
            let id = r["id"].as_str().ok_or_else(invalid)?;
            let run = r["run"].as_str().ok_or_else(invalid)?;
            let source = r["source"].as_str().ok_or_else(invalid)?;
            let view = r["view"].as_u64().ok_or_else(invalid)?;
            let header=self.db.query_row(sql,params![run,source,id,view],|row|{
                let bytes:usize=row.get(1)?;
                let value=crate::query::ValueRef::record(&self.binding,run,source,id,bytes,row.get(2)?,row.get(0)?);
                Ok(json!({"value_ref":value,"subject":row.get::<_,String>(3)?,"function":row.get::<_,Option<String>>(4)?,
                    "operation":row.get::<_,Option<String>>(5)?,"location":row.get::<_,Option<String>>(6)?,"schema":row.get::<_,String>(7)?,
                    "schema_version":row.get::<_,u32>(8)?,"payload":{"file":row.get::<_,Option<String>>(9)?,"name":row.get::<_,Option<String>>(10)?}}))
            }).optional()?.ok_or_else(super::super::unavailable)?;
            self.charge(size(&header))?;
            if header["value_ref"]["bytes"].as_u64().unwrap_or_default() > 32768 {
                self.authorize(r)?;
                return Ok(header);
            }
        }
        self.resolve(r)
    }
}

impl Reader<'_> {
    pub fn open(&self, reference: &Value) -> Result<Value> {
        self.read(false, |f| f.open(reference, true))
    }

    /// export 1–64 exact citations in order, with their original evidence and
    /// current qualifications in one read. the entire JSON must fit 64 KiB.
    /// linked evidence stays referenced unless selected separately. records
    /// over 32 KiB require a separate bounded value read.
    pub fn export(&self, binding: &ProjectBinding, references: &[Value]) -> Result<Value> {
        if *binding != self.store.project().binding() {
            return Err(Error::ForeignProject);
        }
        if references.is_empty() {
            return Err(invalid());
        }
        if references.len() > 64 {
            return Err(Error::Limit("export at most 64 references".into()));
        }
        self.read(false, |f| {
            let mut items = Vec::with_capacity(references.len());
            for reference in references {
                items.push(f.open(reference, false)?);
            }
            f.check()?;
            let mut answer = json!({"version":1});
            answer["items"] = Value::Array(items);
            Ok(answer)
        })
    }
}

impl Frame<'_> {
    fn open(&self, reference: &Value, allow_deferred: bool) -> Result<Value> {
        let fields = reference.as_object().ok_or_else(invalid)?;
        if fields
            .get("project")
            .is_some_and(|b| *b != json!(self.binding))
        {
            return Err(Error::ForeignProject);
        }
        let keys: &[&str] = match fields.get("kind").and_then(Value::as_str) {
            Some("record") => &["run", "source"],
            Some("source_event") => &["run", "source", "event_kind"],
            Some("source" | "target" | "context" | "relationship") => &["run"],
            Some("request") => &["caller"],
            Some("entry" | "run" | "investigation") => &[],
            _ => return Err(invalid()),
        };
        for (key, value) in fields.iter() {
            if key == "view" || key == "kind" || key == "project" {
                continue;
            }
            if key != "id" && !keys.contains(&key.as_str()) {
                return Err(invalid());
            }
            crate::project::validate_id(value.as_str().ok_or_else(invalid)?)?;
        }
        let cited = match fields.get("view") {
            None if allow_deferred => self.view,
            None => return Err(invalid()),
            Some(view) => view
                .as_u64()
                .filter(|v| *v <= self.view)
                .ok_or_else(invalid)?,
        };
        let mut r = fields.clone();
        r.remove("project");
        r.insert("view".into(), json!(cited));
        let r = Value::Object(r);
        if r.get("source").is_some() {
            self.authorize(&r)?;
        }
        let data = self.data(&r)?;
        let rev = if r["kind"] == "record" {
            if !allow_deferred && data.get("value_ref").is_some() {
                return Err(Error::Limit("open oversized records separately".into()));
            }
            self.charge(8)?;
            self.db.query_row(
                "SELECT revision FROM records WHERE run=? AND source=? AND id=?",
                params![r["run"].as_str(), r["source"].as_str(), r["id"].as_str()],
                |row| row.get(0),
            )?
        } else {
            data["revision"].as_u64().unwrap_or_default()
        };
        let mut reply = json!({"ref":r,"original":data,"as_of":self.view});
        if r["kind"] == "entry" {
            self.disposition(&r, &data, self.view, &mut reply)?;
            let mut then = json!({});
            self.disposition(&r, &data, cited, &mut then)?;
            reply["at_citation"] = then;
        } else if r["kind"] == "record" {
            let source = json!({"kind":"source","id":r["source"],"run":r["run"],"view":cited});
            reply["source"] = json!({"ref":source,"item":self.resolve(&source)?});
            if allow_deferred && size(&reply) > 63000 {
                reply["source"] = json!({"ref":source,"details":"open"});
            }
        } else if r["kind"] == "run" {
            let id = r["id"].as_str().ok_or_else(invalid)?;
            reply["effects"] = json!(self.effects(id, cited)?);
            reply["owner_liveness"] = json!("unchecked");
            let sources = self.collect(
                "SELECT json_object('kind','source','id',id,'run',run,'view',?2) FROM sources WHERE run=?1 AND created_revision<=?2 ORDER BY id LIMIT ?3",
                params![id, cited, if allow_deferred { 64 } else { 65 }],
            )?;
            if sources.len() > 64 {
                return Err(Error::Limit(
                    "export individual sources for this run".into(),
                ));
            }
            reply["sources"] = Value::Array(sources);
        }
        self.related(&r, &data, rev, self.view, &mut reply)?;
        if allow_deferred && size(&reply) > 64800 {
            reply["related"] = json!("browse related evidence");
        }
        Ok(reply)
    }
}
