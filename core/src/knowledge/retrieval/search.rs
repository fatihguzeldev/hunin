use super::page::{Key, Page, pack, partial, summary};
use super::*;
use crate::project::validate_id;

fn validate(q: &Value) -> Result<bool> {
    let short = summary(
        q,
        &[
            "scope",
            "selector",
            "match",
            "investigation",
            "run",
            "source",
            "schema",
            "target",
            "use",
        ],
    )?;
    if let Some(scope) = q.get("scope")
        && !matches!(
            scope.as_str(),
            Some("history" | "capabilities" | "investigations")
        )
    {
        return Err(invalid());
    }
    if let Some(pair) = q.get("selector") {
        validate_selector(pair)?;
    }
    match q.get("match").map(Value::as_str) {
        None | Some(Some("exact")) => {}
        Some(Some("text" | "fuzzy")) => super::spelling::validate(q)?,
        _ => return Err(invalid()),
    }
    for key in ["investigation", "run", "source", "schema"] {
        if let Some(value) = q.get(key) {
            if q.get("scope").is_some_and(|x| x != "history")
                || key != "investigation" && q.get("selector").is_none()
            {
                return Err(invalid());
            }
            if key == "schema" {
                if value.is_string() && q.get("source").is_some() {
                    validate_id(value.as_str().unwrap())?;
                    continue;
                }
                if q.get("source").is_none()
                    || value.as_object().is_none_or(|o| o.len() != 2)
                    || value["version"]
                        .as_u64()
                        .is_none_or(|v| v == 0 || v > u32::MAX as u64)
                {
                    return Err(invalid());
                }
                validate_id(value["name"].as_str().ok_or_else(invalid)?)?;
            } else {
                if key == "source" && q.get("run").is_none() {
                    return Err(invalid());
                }
                validate_id(value.as_str().ok_or_else(invalid)?)?;
            }
        }
    }
    if let Some(uses) = q.get("use") {
        let values = uses
            .as_array()
            .map_or_else(|| vec![uses], |a| a.iter().collect());
        if values.is_empty()
            || values.iter().any(|x| {
                !matches!(
                    x.as_str(),
                    Some(
                        "location"
                            | "operation"
                            | "frequency"
                            | "order"
                            | "cost"
                            | "output"
                            | "constraint"
                    )
                )
            })
        {
            return Err(invalid());
        }
    }
    Ok(short)
}

impl Reader<'_> {
    pub fn search(&self, request: &Value) -> Result<Value> {
        let short = validate(request)?;
        self.with_frame(short, |f| {
            if let Some(selector) = request.get("selector") {
                f.permit_input(selector)?;
            }
            if let Some(id) = request.get("investigation") {
                f.permit_input(&json!({"kind":"investigation","id":id}))?;
            }
            let mut normalized = request.clone();
            if let Some(schema) = request.get("schema") {
                let run = request["run"].as_str().ok_or_else(invalid)?;
                let source = request["source"].as_str().ok_or_else(invalid)?;
                f.permit_input(&json!({"kind":"source","run":run,"id":source}))?;
                let name = schema
                    .as_str()
                    .or_else(|| schema["name"].as_str())
                    .ok_or_else(invalid)?;
                let custom = index::contract(f.db, run, source, name)?.is_some();
                if schema.is_string() != custom {
                    return Err(invalid());
                }
                if custom {
                    normalized["schema"] = json!({"name":name,"version":1});
                }
            }
            let custom_name = request["schema"].as_str();
            let request = &normalized;
            let mut page = f.page(request)?;
            let mut reply = page.envelope(f, request)?;
            let result = f.begin_queries().and_then(|_| {
                f.authorize(&request["target"])?;
                if page.cutoff.is_some() {
                    f.find(request, &mut page, &mut reply)?;
                }
                if short {
                    f.check()?;
                }
                Ok(())
            });
            match f.query_result(result) {
                Err(Error::Limit(reason)) => {
                    partial(&mut reply, &reason);
                    reply["more"] = json!("unknown");
                }
                other => other?,
            }
            if !short && reply["more"] != "no" && reply.get("continuation").is_none() {
                reply["next"] = json!("retry or refine search");
            }
            // names are the public identity of custom contracts. keep the
            // storage projection version out of exact lookup suggestions.
            if let Some(name) = custom_name
                && matches!(request["match"].as_str(), Some("text" | "fuzzy"))
            {
                for item in reply["items"].as_array_mut().unwrap() {
                    item["next"]["arguments"]["filters"]["schema"] = json!(name);
                }
            }
            Ok(reply)
        })
    }
}

// bound every search by a publication tuple. the catalog and per-run fallback
// use authority even with no postings. all fragments are constant sql.
const CATALOG: &str = include_str!("search/catalog.sql");
const POSTINGS: &str = include_str!("search/postings.sql");
const LOCAL: &str = include_str!("search/local.sql");
const ACTIVE: &str = include_str!("search/active.sql");
const INQUIRIES: &str = include_str!("search/inquiries.sql");
const ASSOCIATIONS: &str = include_str!("search/associations.sql");
const LABELS: &str = include_str!("search/labels.sql");
const MEMBER: &str = include_str!("search/member.sql");
const BOUNDARY: &str = include_str!("search/boundary.sql");

impl Frame<'_> {
    pub(super) fn candidates(
        &self,
        q: &Value,
        p: &Page,
        stream: &str,
        max: usize,
    ) -> Result<Vec<Key>> {
        let keyed = q.get("selector").is_some();
        let base = if !keyed {
            CATALOG
        } else if p.generation == 0 {
            LOCAL
        } else {
            POSTINGS
        };
        let labels = if keyed && p.generation != 0 && self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM knowledge_entries WHERE kind='association' AND revision<=?)",[p.cutoff],|r|r.get::<_,bool>(0))? {
            LABELS
        } else {
            ""
        };
        let mut selection = String::from("SELECT * FROM hits h WHERE 1");
        if q["scope"] == "capabilities" {
            selection = ACTIVE.to_string();
        } else if q["scope"] == "investigations" {
            selection = INQUIRIES.to_string();
            if keyed {
                selection.push_str(&format!(
                    " AND EXISTS(SELECT 1 FROM hits h WHERE {})",
                    MEMBER.replace("?10", "investigations.id")
                ));
            }
        } else {
            if q.get("investigation").is_some() {
                selection.push_str(" AND ");
                selection.push_str(MEMBER);
            }
            if q.get("run").is_some() {
                selection.push_str(" AND ");
                selection.push_str(BOUNDARY);
            }
        }
        let sql = if keyed
            && p.generation != 0
            && labels.is_empty()
            && q.get("investigation").is_none()
            && q.get("run").is_none()
            && q.get("scope").is_none_or(|v| v == "history")
        {
            format!(
                "WITH hits(rev,kind,run,source,extra,id) AS ({POSTINGS})
                SELECT -rev,kind,run,source,extra,id FROM hits WHERE rev<=?18 {stream}
                AND (-rev,kind,run,source,extra,id)>(?11,?12,?13,?14,?15,?16)
                ORDER BY rev DESC,kind,run,source,id LIMIT ?17"
            )
        } else {
            format!("WITH base(rev,kind,run,source,extra,id) AS ({base}),assoc AS ({ASSOCIATIONS}),
        hits AS (SELECT * FROM base {labels}),selected(rev,kind,run,source,extra,id) AS ({selection})
        SELECT -rev,kind,run,source,extra,id FROM selected WHERE rev<=?18 {stream}
        AND (-rev,kind,run,source,extra,id)>(?11,?12,?13,?14,?15,?16)
        ORDER BY rev DESC,kind,run,source,extra,id LIMIT ?17")
        };
        let start = Key(
            i64::MIN,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        );
        let k = p.after.as_ref().unwrap_or(&start);
        let mut stmt = self.db.prepare_cached(&sql)?;
        let mut rows = stmt.query(params![
            p.cutoff,
            p.view,
            p.generation,
            q["selector"]["kind"].as_str(),
            q["selector"]["key"].as_str(),
            q["run"].as_str(),
            q["source"].as_str(),
            q["schema"]["name"].as_str(),
            q["schema"]["version"].as_u64(),
            q["investigation"].as_str(),
            k.0,
            k.1,
            k.2,
            k.3,
            k.4,
            k.5,
            max,
            p.after.as_ref().map(|k| k.0.unsigned_abs()).or(p.cutoff)
        ])?;
        let mut found = Vec::new();
        while let Some(r) = rows.next()? {
            let key = Key(
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            );
            self.permit(&key.reference(p.view))?;
            self.charge(key.1.len() + key.2.len() + key.3.len() + key.4.len() + key.5.len() + 8)?;
            found.push(key);
        }
        Ok(found)
    }
    fn find(&self, q: &Value, p: &mut Page, reply: &mut Value) -> Result<()> {
        if matches!(q["match"].as_str(), Some("text" | "fuzzy")) {
            return self.suggest(q, p, reply);
        }
        let catalog = q.get("scope").is_some_and(|x| x != "history");
        let max = if self.summary { 64 } else { 256 };
        let mut candidates = if self.summary && !catalog && q.get("selector").is_some() {
            let mut primary = self.candidates(q, p, " AND kind IN ('entry','run')", 64)?;
            let mut secondary = self.candidates(q, p, " AND kind NOT IN ('entry','run')", 64)?;
            let more = primary.len() + secondary.len() >= 64;
            primary.truncate(32.max(64usize.saturating_sub(secondary.len())));
            secondary.truncate(64 - primary.len());
            primary.extend(secondary);
            primary.sort();
            if more {
                reply["more"] = json!("unknown");
            }
            primary
        } else {
            self.candidates(q, p, "", max)?
        };
        let exhausted = candidates.len() < max;
        let mut items = Vec::new();
        let mut last = Vec::new();
        let mut consumed = 0;
        let mut limited = false;
        for k in candidates.drain(..) {
            if items.len() == if self.summary && catalog { 3 } else { 64 } {
                reply["more"] = json!("yes");
                break;
            }
            let item = match self.query_result(self.inspect(&k, q, p)) {
                Ok(v) => v,
                Err(Error::Limit(reason)) => {
                    partial(reply, &reason);
                    limited = true;
                    break;
                }
                Err(Error::NotFound(_)) => {
                    partial(reply, "projection mismatch");
                    None
                }
                Err(e) => return Err(e),
            };
            consumed += 1;
            if let Some(m) = item {
                last.push(k.clone());
                items.push(m);
            }
            if !self.summary {
                p.after = Some(k);
            }
        }
        if !exhausted && consumed == max {
            reply["more"] = json!("unknown");
            partial(reply, "candidates");
        }
        if self.summary && !catalog {
            if !limited && q.get("selector").is_some() {
                match self.query_result(self.expand(q, p, &mut items)) {
                    Err(Error::Limit(reason)) => {
                        partial(reply, &reason);
                        limited = true;
                    }
                    result => result?,
                }
            }
            super::rank::rank(reply, &mut items, q);
        }
        let len = items.len();
        let n = pack(reply, items, if self.summary { 4096 } else { 61000 });
        if n < len {
            reply["more"] = json!("yes");
            if !self.summary {
                p.after = n.checked_sub(1).map(|i| last[i].clone());
            }
        }
        if limited {
            reply["more"] = json!("unknown");
        }
        if !self.summary && reply["more"] != "no" && consumed > 0 && p.after.is_some() {
            reply["continuation"] = json!(self.encode(q, p)?);
        }
        Ok(())
    }
}

impl Frame<'_> {
    // keep the record citation and each distinct containing group. the
    // group can satisfy a quantity query even if its selector was omitted.
    fn expand(&self, q: &Value, p: &Page, items: &mut Vec<Value>) -> Result<()> {
        let mut seen: BTreeSet<_> = items
            .iter()
            .filter(|x| x["ref"]["kind"] == "entry")
            .map(|x| x["ref"]["id"].clone().to_string())
            .collect();
        let mut pending = Vec::new();
        for item in items.iter() {
            for link in item["related"].as_array().into_iter().flatten() {
                if link["kind"] == "selection"
                    && link["revision"].as_u64() <= p.cutoff
                    && seen.insert(link["ref"]["id"].to_string())
                {
                    pending.push(link["ref"].clone());
                }
            }
        }
        let mut criteria = q.clone();
        criteria.as_object_mut().unwrap().remove("selector");
        for r in pending {
            let entry = self.resolve(&r)?;
            let rev = entry["revision"].as_u64().ok_or_else(invalid)?;
            if let Some(mut item) = self.item(&r, &entry, rev, p.view, &criteria)? {
                item["match"] = json!("contains");
                items.push(item);
            }
        }
        Ok(())
    }
}

impl Reader<'_> {
    /// committed request identities, including attempts with no records.
    /// reads only the versioned journal, never the live controller.
    pub fn requests(&self, q: &Value) -> Result<Value> {
        let short = summary(q, &[])?;
        self.read(short,|f|{
            let mut p=f.page(q)?;
            let mut reply=p.envelope(f,q)?;
            let after=p.after.as_ref();
            let mut stmt=f.db.prepare_cached(include_str!("search/requests.sql"))?;
            let limit=if short{3}else{64};
            let mut rows=stmt.query(params![p.view,after.map_or(i64::MIN,|k|k.0),after.map_or("",|k|k.4.as_str()),after.map_or("",|k|k.5.as_str()),limit+1])?;
            let mut items=vec![];
            let mut positions=vec![];
            while let Some(row)=rows.next()?{
                let k=Key(-row.get::<_,i64>(0)?,"request".into(),String::new(),String::new(),row.get(1)?,row.get(2)?);
                let r=k.reference(p.view);
                f.authorize(&r)?;
                if items.len()==limit {reply["more"]=json!("yes");break}
                let item=json!({"ref":r,"revision":-k.0,"state":row.get::<_,String>(3)?,"run":row.get::<_,String>(4)?,"action":row.get::<_,String>(5)?});
                f.charge(size(&item))?;
                items.push(item);
                positions.push(k);
            }
            let count=pack(&mut reply,items,if short {4096}else{61000});
            if count<positions.len(){reply["more"]=json!("yes")}
            if !short && count>0 && reply["more"]!="no"{
                p.after=Some(positions[count-1].clone());
                reply["continuation"]=json!(f.encode(q,&p)?);
            }
            Ok(reply)
        })
    }
}
