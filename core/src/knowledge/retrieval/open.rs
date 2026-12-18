//! opening a citation may defer large values. export requires every selected
//! original and its qualifications to fit in one response.
use super::{Frame, Reader, invalid, size};
use crate::{
    project::{Error, ProjectBinding, Result},
    query::ValueRef,
};
use rusqlite::params;
use serde_json::{Value, json};

const INLINE_BYTES: usize = 32 * 1024;
const RECORD_AT_VIEW: &str = "
    SELECT seq,body_bytes,revision,subject,function,operation,location,schema_name,schema_version,
           CASE WHEN body_bytes<=?5 THEN body END AS inline_body,
           CASE WHEN body_bytes>?5 AND json_type(body,'$.payload.file')='text'
             AND length(CAST(json_extract(body,'$.payload.file') AS BLOB))<=512
             THEN json_extract(body,'$.payload.file') END AS file,
           CASE WHEN body_bytes>?5 AND schema_name='sdk.event' AND json_type(body,'$.payload.name')='text'
             AND length(CAST(json_extract(body,'$.payload.name') AS BLOB))<=512
             THEN json_extract(body,'$.payload.name') END AS name
    FROM records WHERE run=?1 AND source=?2 AND id=?3 AND revision<=?4";

impl Frame<'_> {
    /// each citation keeps the publication revision even if its body is deferred.
    pub(super) fn data(&self, r: &Value) -> Result<(Value, u64)> {
        if r["kind"] != "record" {
            let body = self.resolve(r)?;
            let revision = body["revision"].as_u64().unwrap_or_default();
            return Ok((body, revision));
        }
        self.permit(r)?;
        let id = r["id"].as_str().ok_or_else(invalid)?;
        let run = r["run"].as_str().ok_or_else(invalid)?;
        let source = r["source"].as_str().ok_or_else(invalid)?;
        let view = r["view"].as_u64().ok_or_else(invalid)?;
        if view > self.view {
            return Err(invalid());
        }
        self.authorize(r)?;
        let mut statement = self.db.prepare_cached(RECORD_AT_VIEW)?;
        let mut rows = statement.query(params![run, source, id, view, INLINE_BYTES])?;
        let row = rows.next()?.ok_or_else(super::super::unavailable)?;
        let revision = row.get("revision")?;
        let bytes = row.get("body_bytes")?;
        if bytes <= INLINE_BYTES {
            let raw: String = row.get("inline_body")?;
            self.charge(raw.len())?;
            let body = serde_json::from_str(&raw)?;
            self.authorize(&body)?;
            return Ok((body, revision));
        }
        let value = ValueRef::record(
            &self.binding,
            run,
            source,
            id,
            bytes,
            revision,
            row.get("seq")?,
        );
        let header = json!({
            "value_ref": value,
            "subject": row.get::<_, String>("subject")?,
            "function": row.get::<_, Option<String>>("function")?,
            "operation": row.get::<_, Option<String>>("operation")?,
            "location": row.get::<_, Option<String>>("location")?,
            "schema": row.get::<_, String>("schema_name")?,
            "schema_version": row.get::<_, u32>("schema_version")?,
            "payload": {
                "file": row.get::<_, Option<String>>("file")?,
                "name": row.get::<_, Option<String>>("name")?
            }
        });
        self.charge(size(&header))?;
        Ok((header, revision))
    }
}

impl Reader<'_> {
    pub fn open(&self, reference: &Value) -> Result<Value> {
        self.read(false, |f| f.open(reference, true))
    }

    /// export 1–64 exact citations in order, with their original evidence and
    /// current qualifications in one read. the entire json must fit 64 KiB.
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
        let (data, rev) = self.data(&r)?;
        if !allow_deferred && r["kind"] == "record" && data.get("value_ref").is_some() {
            return Err(Error::Limit("open oversized records separately".into()));
        }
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
