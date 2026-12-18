//! A refresh walks publication transitions rather than diffing two summaries.
use super::page::{Key, Page, pack, partial, summary};
use super::*;

const SECTIONS: [&str; 5] = [
    "effects",
    "disputes",
    "disposition",
    "questions",
    "evidence",
];
const MEMBERS:&str="
WITH includes AS (
 SELECT l.kind,l.run,l.source,l.id,e.revision FROM knowledge_entries e
 JOIN knowledge_edges l ON l.entry=e.id AND l.role='on'
 WHERE e.home=?1 AND e.kind='association' AND e.revision<=?2 AND json_extract(e.body,'$.body.relation')='includes'
 AND NOT coalesce(json_extract(e.body,'$.withdrawn'),0)
 AND NOT EXISTS(SELECT 1 FROM knowledge_edges p JOIN knowledge_entries n ON n.id=p.entry WHERE p.role='replaces' AND p.kind='entry' AND p.id=e.id AND n.revision<=?2)),
 members AS (
 SELECT id,created_revision FROM runs WHERE created_revision<=?2 AND (investigation=?1 OR id IN (SELECT id FROM includes WHERE kind='run'))),
 entries AS (
 SELECT * FROM knowledge_entries e WHERE e.revision<=?2 AND (e.home=?1 OR e.id IN (SELECT id FROM includes WHERE kind='entry'))),
 effective AS (
 SELECT * FROM entries e WHERE NOT coalesce(json_extract(e.body,'$.withdrawn'),0)
 AND NOT EXISTS(SELECT 1 FROM knowledge_edges p JOIN knowledge_entries n ON n.id=p.entry WHERE p.role='replaces' AND p.kind='entry' AND p.id=e.id AND n.revision<=?2)),
 controls AS (
 SELECT * FROM knowledge_controls WHERE revision<=?2 AND json_extract(body,'$.run_id') IN (SELECT id FROM members))";
const EFFECTS:&str="
 SELECT revision,'request','','',caller,id FROM controls c WHERE
 revision=(SELECT max(revision) FROM knowledge_controls WHERE caller=c.caller AND id=c.id AND revision<=?2)
 AND (json_extract(body,'$.state') IN ('accepted','dispatched','uncertain') OR json_extract(body,'$.result.cleanup_pending')=1)
 UNION ALL SELECT created_revision,'run','','','',id FROM members m WHERE NOT EXISTS(
 SELECT 1 FROM controls c WHERE json_extract(c.body,'$.run_id')=m.id AND json_extract(c.body,'$.action') IN ('launch','attach'))";
const DISPUTES:&str="
 SELECT revision,'entry','','','',id FROM effective e WHERE
 (SELECT count(*) FROM effective b WHERE b.root=e.root)>1
 OR EXISTS(SELECT 1 FROM knowledge_edges l WHERE l.entry=e.id AND l.role IN ('contradicts','corrects_record'))
 OR EXISTS(SELECT 1 FROM knowledge_edges l JOIN knowledge_edges r ON r.kind='entry' AND l.id=r.id AND r.role='replaces'
 JOIN knowledge_entries n ON n.id=r.entry WHERE l.entry=e.id AND l.kind='entry' AND l.role IN ('supports','requires','body') AND n.revision<=?2)";
const DISPOSITION: &str =
    "SELECT revision,'entry','','','',id FROM effective WHERE kind='decision'";
const QUESTIONS:&str="SELECT revision,'entry','','','',id FROM effective WHERE
 (kind='question' AND json_extract(body,'$.body.state')='open') OR
 (kind='selection' AND (json_extract(body,'$.body.result.coverage')!='complete' OR
 EXISTS(SELECT 1 FROM json_each(body,'$.body.checks') c WHERE coalesce(json_extract(c.value,'$.outcome'),'unknown')!='passed')))";
const EVIDENCE:&str="
 SELECT revision,'entry','','','',id FROM effective WHERE kind NOT IN ('decision','question')
 UNION SELECT created_revision,'run','','','',id FROM members
 UNION SELECT revision,'record',run,source,'',id FROM records WHERE run IN (SELECT id FROM members) AND revision<=?2
 UNION SELECT revision,kind,run,source,'',id FROM includes WHERE kind NOT IN ('entry','run','request','source_event')";
const CHANGES:&str="
 SELECT revision,'entry','','','',id FROM entries
 UNION SELECT created_revision,'run','','','',id FROM members
 UNION SELECT revision,'record',run,source,'',id FROM records WHERE run IN (SELECT id FROM members)
 UNION SELECT revision,'request','','',caller,id FROM controls
 UNION SELECT revision,'source_event',run,source,kind,id FROM source_events WHERE run IN (SELECT id FROM members)
 UNION SELECT created_revision,'source',run,'','',id FROM sources WHERE run IN (SELECT id FROM members)
 UNION SELECT cutoff,'source',run,'','',id FROM sources WHERE run IN (SELECT id FROM members) AND cutoff IS NOT NULL
 UNION SELECT revision,'context',run,'','',id FROM contexts WHERE run IN (SELECT id FROM members)
 UNION SELECT revision,'relationship',run,'','',id FROM relationships WHERE run IN (SELECT id FROM members)
 UNION SELECT created_revision,'target',run,'','',id FROM targets WHERE run IN (SELECT id FROM members)
 UNION SELECT h.revision,'entry','','','',h.entry FROM knowledge_heads h WHERE h.key IN (
 SELECT old.key FROM knowledge_heads old WHERE old.entry IN (SELECT id FROM entries)
 OR old.entry IN (SELECT json_extract(body,'$.arguments.measurement.definition.id') FROM controls))";

impl Reader<'_> {
    /// Opens a durable inquiry or one independently pageable section.
    pub fn resume(&self, request: &Value) -> Result<Value> {
        let mut q = request.clone();
        if q["kind"] == "investigation" {
            let fields = q.as_object_mut().ok_or_else(invalid)?;
            fields.remove("kind");
            let id = fields.remove("id").ok_or_else(invalid)?;
            fields.insert("investigation".into(), id);
        }
        let short = summary(&q, &["investigation", "section", "target", "use"])?;
        let section = q
            .get("section")
            .map(|s| {
                s.as_str()
                    .filter(|s| SECTIONS.contains(s))
                    .ok_or_else(invalid)
            })
            .transpose()?;
        if !short && section.is_none() {
            return Err(invalid());
        }
        self.read(short, |frame| frame.resume(&q, section))
    }

    /// `since` is exclusive. The destination view is pinned on the first page.
    pub fn refresh(&self, q: &Value) -> Result<Value> {
        summary(q, &["investigation", "since"])?;
        self.read(false, |f| {
            let p = f.page(q)?;
            let since = q["since"]
                .as_u64()
                .filter(|x| *x <= p.view)
                .ok_or_else(invalid)?;
            f.resolve(&json!({"kind":"investigation","id":q["investigation"],"view":since}))?;
            f.section(q, p, "changes")
        })
    }
}

impl Frame<'_> {
    fn resume(&self, q: &Value, section: Option<&str>) -> Result<Value> {
        self.authorize(q)?;

        let p = self.page(q)?;
        let r = json!({"kind":"investigation","id":q["investigation"],"view":p.view});
        let home = self.resolve(&r)?;
        let mut answer = json!({"ref":r,"view":p.view,"name":home["name"],"liveness":"unchecked","order":SECTIONS});
        if size(&answer) > 1300 && self.summary {
            answer["name"] = json!({"details":"open"});
        }
        if let Some(s) = section {
            return self.section(q, p, s);
        }
        let mut left = 3;
        for s in SECTIONS {
            let mut sub = q.clone();
            sub["section"] = json!(s);
            let route = self.encode(&sub, &p)?;
            let mut part = match self.section(&sub, p.clone(), s) {
                Ok(v) => v,
                Err(Error::Limit(reason)) => {
                    json!({"search":"partial","reasons":[reason],"more":"unknown","items":[]})
                }
                Err(Error::Sqlite(rusqlite::Error::SqliteFailure(e, _)))
                    if e.code == rusqlite::ErrorCode::OperationInterrupted =>
                {
                    if let Err(Error::Interrupted(s)) = self.check() {
                        return Err(Error::Interrupted(s));
                    }
                    json!({"search":"partial","reasons":["deadline"],"more":"unknown","items":[]})
                }
                Err(e) => return Err(e),
            };
            part["browse"] = json!(route);
            let items = part["items"].as_array_mut().unwrap();
            let old = items.len();
            items.truncate(left);
            for item in items.iter_mut() {
                if size(item) > 490 {
                    page::compact(item);
                }
            }
            left -= items.len();
            if items.len() != old {
                part["more"] = json!("yes");
            }
            answer[s] = part;
        }
        if size(&answer) > 3700 {
            for section in SECTIONS.into_iter().rev() {
                if size(&answer) <= 3700 {
                    break;
                }
                if !answer[section]["items"].as_array().unwrap().is_empty() {
                    answer[section]["items"] = json!([]);
                    answer[section]["more"] = json!("yes");
                }
            }
        }
        Ok(answer)
    }

    fn section(&self, q: &Value, mut page: Page, s: &str) -> Result<Value> {
        let changes = s == "changes";
        let query = match s {
            "effects" => EFFECTS,
            "disputes" => DISPUTES,
            "disposition" => DISPOSITION,
            "questions" => QUESTIONS,
            "evidence" => EVIDENCE,
            "changes" => CHANGES,
            _ => return Err(invalid()),
        };
        let sign = if changes { "" } else { "-" };
        let sql = format!(
            "{MEMBERS}, hits(rev,kind,run,source,extra,id) AS ({query})
         SELECT {sign}rev,kind,run,source,extra,id FROM hits WHERE rev>?3 AND rev<=?2
         AND ({sign}rev,kind,run,source,extra,id)>(?4,?5,?6,?7,?8,?9)
         ORDER BY 1,2,3,4,5,6 LIMIT ?10"
        );
        let start = Key(
            i64::MIN,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        );
        let k = page.after.as_ref().unwrap_or(&start);
        let n = if self.summary { 3 } else { 64 };
        let mut stmt = self.db.prepare_cached(&sql)?;
        let mut rows = stmt.query(params![
            q["investigation"].as_str(),
            page.view,
            q["since"].as_i64().unwrap_or(-1),
            k.0,
            k.1,
            k.2,
            k.3,
            k.4,
            k.5,
            n + 1
        ])?;
        let mut answer =
            json!({"view":page.view,"items":[],"more":"no","search":"complete","reasons":[]});
        if changes {
            answer["since"] = q["since"].clone();
        }
        if self.summary {
            answer["browse"] = json!(self.encode(q, &page)?);
        }
        let mut items = Vec::new();
        let mut keys = Vec::new();
        while let Some(row) = rows.next()? {
            let key = Key(
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            );
            self.charge(serde_json::to_vec(&key)?.len())?;
            let revision = key.0.unsigned_abs();
            let view = if changes { revision } else { page.view };
            let r = key.reference(view);
            self.permit(&r)?;
            if items.len() == n {
                answer["more"] = json!("yes");
                break;
            }
            let (data, _) = self.data(&r)?;
            let mut item = if changes {
                let mut change = json!({"revision":revision,"ref":r});
                for field in ["kind", "state", "replaces", "closed", "cutoff", "corrects"] {
                    if let Some(v) = data.get(field) {
                        change[field] = v.clone();
                    }
                }
                if data["kind"] == "capability" {
                    change["action"] = data["body"]["action"].clone();
                }
                change
            } else if s == "effects" {
                json!({"revision":revision,"ref":r,"state":data.get("state").cloned().unwrap_or(json!("unclaimed")),"cleanup_pending":data["result"]["cleanup_pending"],"as_of":view})
            } else {
                self.item(&r, &data, revision, view, q)?
                    .ok_or_else(invalid)?
            };
            if !changes {
                if let Some(links) = data.get("links") {
                    item["links"] = links.clone();
                }
                let action = if s == "effects" {
                    "inspect effect"
                } else if s == "disputes" || item["disputed"] == true {
                    "inspect conflict"
                } else if item["coverage"] == "unobserved" {
                    "obtain missing input"
                } else {
                    "open evidence"
                };
                item["action"] = json!({"kind":action,"ref":r});
            }
            keys.push(key);
            items.push(item);
        }
        let total = items.len();
        let count = pack(&mut answer, items, if self.summary { 4096 } else { 61000 });
        if count < total {
            answer["more"] = json!("yes");
        }
        if !self.summary && answer["more"] != "no" && count > 0 {
            page.after = Some(keys[count - 1].clone());
            answer["continuation"] = json!(self.encode(q, &page)?);
        }
        if answer["more"] != "no" && count == 0 {
            partial(&mut answer, "result size");
        }
        if s == "disposition" && total == 0 && page.after.is_none() {
            answer["state"] = json!("undecided");
        }
        Ok(answer)
    }
}
