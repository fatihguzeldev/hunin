//! compact working indexes for one revision, shared by terminal and stdio reads.
use super::{Record, Result};
use crate::scratch::Scratch;
use hunin_core::project::{Project, Reference};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub(super) struct Index(Scratch);
impl std::ops::Deref for Index {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.0.db
    }
}
fn number(v: &Value) -> Result<u64> {
    v.as_u64().ok_or_else(|| "invalid profile identity".into())
}
pub(super) const JAVA: &str = "jfr execution samples";
pub(super) const GO: &str = "pprof samples";

impl Index {
    pub fn open(project: &Project) -> Result<Self> {
        let s = Self(Scratch::open(project)?);
        s.execute_batch("
        create table sources(id text primary key);
        create table scores(src text,unit text,k text,label text,weight numeric,inclusive integer,primary key(src,unit,k)) without rowid;
        create table pending(src text,kind text,body blob);
        create index by_source on pending(src);
        create table frames(src text,sample text,pos integer,body blob,primary key(src,sample,pos)) without rowid;
        create table parents(src text,child text,parent text,primary key(src,child)) without rowid;
        create table seen(src text,sample text,k text,primary key(src,sample,k)) without rowid;
        create table dictionary(src text,kind text,k text,body blob,primary key(src,kind,k)) without rowid;
        create table samples(src text,unit text,n integer,primary key(src,unit)) without rowid;")?;
        Ok(s)
    }
    pub fn load(
        project: &Project,
        run: &Reference,
        view: u64,
        source: Option<&str>,
        stacks: bool,
        progress: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Self> {
        let index = Self::open(project)?;
        let mut last = String::new();
        let mut selected = true;
        let mut count = 0u64;
        project.scan_profile(run, source, None, view, |id, row| -> Result<()> {
            if last != id {
                selected = source.is_some() || project.source(run, id)?.selected_import(view)?;
                if selected {
                    index
                        .prepare_cached("insert or ignore into sources values(?)")?
                        .execute([id])?;
                }
                id.clone_into(&mut last);
            }
            count += 1;
            if count.is_multiple_of(4096) {
                progress(count)?;
            }
            if count.is_multiple_of(65536) {
                crate::capacity::check_space(project.directory())?;
            }
            if !selected {
                return Ok(());
            }
            index.add(id, &row, stacks)
        })?;
        progress(count)?;
        Ok(index)
    }
    fn save(&self, id: &str, kind: &str, r: &Record) -> Result<()> {
        self.prepare_cached("insert into pending values(?,?,?)")?
            .execute(params![id, kind, serde_json::to_vec(r)?])?;
        Ok(())
    }
    fn dictionary(&self, id: &str, kind: &str, k: &str, p: &Value) -> Result<()> {
        self.prepare_cached("insert into dictionary values(?,?,?,?)")?
            .execute(params![id, kind, k, serde_json::to_vec(p)?])?;
        Ok(())
    }
    fn get(&self, id: &str, kind: &str, k: &str) -> Result<Value> {
        let bytes: Vec<u8> = self
            .prepare_cached("select body from dictionary where src=? and kind=? and k=?")?
            .query_row([id, kind, k], |r| r.get(0))?;
        Ok(serde_json::from_slice(&bytes)?)
    }
    pub fn add(&self, id: &str, r: &Record, stacks: bool) -> Result<()> {
        let p = &r.payload;
        let schema = r.schema.as_str();
        match schema {
            "v8.edge" if stacks => {
                self.prepare_cached("insert into parents values(?,?,?)")?
                    .execute(params![
                        id,
                        number(&p["child"])?.to_string(),
                        number(&p["parent"])?.to_string()
                    ])?;
                return Ok(());
            }
            "native.frame" | "jfr.frame" if stacks || schema == "native.frame" => {
                let (sample, pos) = if schema == "native.frame" {
                    (
                        p["sample"].as_str().ok_or("missing sample")?.to_owned(),
                        number(&p["position"])?,
                    )
                } else {
                    (
                        format!("sample:{}", number(&p["sample"])?),
                        number(&p["ordinal"])?,
                    )
                };
                if (stacks && pos <= 64) || pos == 0 {
                    self.prepare_cached("insert into frames values(?,?,?,?)")?
                        .execute(params![id, sample, pos, serde_json::to_vec(r)?])?;
                }
                return Ok(());
            }
            "v8.sample" | "native.sample" | "pprof.sample" | "jfr.sample" if stacks => {
                return self.save(id, "path", r);
            }
            "eventpipe.event" if stacks && p["stack"].is_number() => {
                return self.save(id, "path", r);
            }
            _ if stacks => return Ok(()),
            "native.sample" | "pprof.sample" => return self.save(id, schema, r),
            "jfr.recording" => return self.dictionary(id, JAVA, "header", &Value::Null),
            "jfr.sample" => return self.sample(id, JAVA, 1),
            "jfr.frame" => {
                let function = r.function.as_ref().ok_or("missing jfr method")?;
                let descriptor = p["descriptor"].as_str().ok_or("missing jfr descriptor")?;
                let class = p["class_id"].as_u64();
                let sample = number(&p["sample"])?;
                let key = json!([function, descriptor, class]).to_string();
                let leaf = number(&p["ordinal"])? == 0;
                if leaf {
                    self.dictionary(id, "jfr leaf", &sample.to_string(), &Value::Null)?;
                }
                let inclusive = self
                    .prepare_cached("insert or ignore into seen values(?,?,?)")?
                    .execute(params![id, sample.to_string(), key])?;
                return self.score(
                    id,
                    JAVA,
                    &key,
                    json!({"function":function,"descriptor":descriptor,"class_id":class}),
                    i64::from(leaf),
                    inclusive as i64,
                );
            }
            "pprof.profile" => return self.dictionary(id, GO, "header", &p["sample_types"]),
            "pprof.function" => {
                let key = format!("{:020}", number(&p["id"])?);
                self.dictionary(id, GO, &key, &Value::Null)?;
                return self.score(
                    id,
                    GO,
                    &key,
                    json!({"function":p["name"],"location":p["filename"],"id":p["id"]}),
                    0,
                    0,
                );
            }
            "pprof.location" => {
                return self.dictionary(
                    id,
                    "locations",
                    &number(&p["id"])?.to_string(),
                    &p["lines"],
                );
            }
            _ => (),
        }
        let (unit, weight) = match schema {
            "v8.sample" => ("v8 samples", 1.),
            "gecko.table-row" if p["table"] == "samples" => ("gecko samples", 1.),
            "safari.call" if p["kind"] == "entry" => ("safari body entries", 1.),
            "ruby.event" if matches!(p["event"].as_str(), Some("call" | "c_call" | "b_call")) => {
                ("ruby call events", 1.)
            }
            "eventpipe.event" if !p["stack"].is_null() => ("eventpipe events with stacks", 1.),
            "xdebug.cost" => (
                "xdebug 10ns ticks",
                p["time_10ns"].as_f64().ok_or("missing cost")?,
            ),
            "python.cprofile-function" => (
                "self seconds",
                p["self_seconds"].as_f64().ok_or("missing cost")?,
            ),
            _ => return Ok(()),
        };
        self.observation(id, r, Some(r), unit, weight)
    }
    fn sample(&self, id: &str, unit: &str, n: i64) -> Result<()> {
        self.prepare_cached(
            "insert into samples values(?,?,?) on conflict do update set n=n+excluded.n",
        )?
        .execute(params![id, unit, n])?;
        Ok(())
    }
    fn observation(
        &self,
        id: &str,
        r: &Record,
        frame: Option<&Record>,
        unit: &str,
        weight: f64,
    ) -> Result<()> {
        let name = frame.and_then(|f| f.function.as_deref());
        let location = frame.and_then(|f| f.location.as_deref());
        let image = frame.and_then(|f| f.payload.pointer("/frame/image")?.as_u64());
        self.score(
            id,
            unit,
            &json!([name, location, image]).to_string(),
            json!({"function":name,"location":location,"image":image,"record":r.id}),
            weight,
            0,
        )
    }
    fn score(
        &self,
        id: &str,
        unit: &str,
        key: &str,
        label: Value,
        weight: impl rusqlite::ToSql,
        inc: i64,
    ) -> Result<()> {
        self.prepare_cached("insert into scores values(?,?,?,?,?,?) on conflict do update set weight=weight+excluded.weight,inclusive=inclusive+excluded.inclusive")?.execute(params![id,unit,key,label.to_string(),weight,inc])?;
        Ok(())
    }
    pub fn finish(&self, id: &str, tick: &mut dyn FnMut() -> Result<()>) -> Result<()> {
        let mut st = self.prepare("select kind,body from pending where src=? order by rowid")?;
        let mut rows = st.query([id])?;
        let mut types = None;
        let mut processed = 0u64;
        while let Some(row) = rows.next()? {
            processed += 1;
            if processed.is_multiple_of(4096) {
                tick()?;
            }
            let r: Record = serde_json::from_slice(row.get_ref(1)?.as_blob()?)?;
            let p = &r.payload;
            if r.schema == "native.sample" {
                let frame: Option<Vec<u8>> = self
                    .prepare_cached("select body from frames where src=? and sample=? and pos=0")?
                    .query_row([id, &r.id], |r| r.get(0))
                    .optional()?;
                let leaf: Option<Record> = frame.map(|v| serde_json::from_slice(&v)).transpose()?;
                self.observation(
                    id,
                    &r,
                    leaf.as_ref(),
                    p["weight_unit"].as_str().ok_or("missing weight unit")?,
                    p["weight"].as_f64().ok_or("missing weight")?,
                )?;
                continue;
            }
            if types.is_none() {
                let table = self.get(id, GO, "header")?;
                let table = table.as_array().ok_or("missing pprof sample types")?;
                let positions: Vec<_> = table
                    .iter()
                    .enumerate()
                    .filter_map(|(i, t)| {
                        (t["type"] == "samples" && t["unit"] == "count").then_some(i)
                    })
                    .collect();
                if positions.len() != 1 {
                    return Err("ambiguous pprof sample types".into());
                }
                types = Some((positions[0], table.len()));
            }
            let (index, n) = types.unwrap();
            if p["values"].as_array().is_none_or(|v| v.len() != n) {
                return Err("invalid pprof sample".into());
            }
            let value = p["values"][index]
                .as_i64()
                .filter(|n| *n >= 0)
                .ok_or("invalid sample count")?;
            self.sample(id, GO, value)?;
            for (pos, location) in p["location_ids"]
                .as_array()
                .ok_or("missing pprof stack")?
                .iter()
                .enumerate()
            {
                let lines = self.get(id, "locations", &number(location)?.to_string())?;
                for (depth, line) in lines
                    .as_array()
                    .ok_or("missing pprof lines")?
                    .iter()
                    .enumerate()
                {
                    let key = format!("{:020}", number(&line["function_id"])?);
                    let new = self
                        .prepare_cached("insert or ignore into seen values(?,?,?)")?
                        .execute(params![id, r.id, key])?;
                    if new!=0 && self.prepare_cached("update scores set weight=weight+?, inclusive=inclusive+? where src=? and unit=? and k=?")?.execute(params![if pos==0 && depth==0 {value}else{0},value,id,GO,key])?!=1{return Err("missing pprof function".into());}
                }
            }
        }
        let mut samples = self.prepare("select unit,n from samples where src=?")?;
        let mut rows = samples.query([id])?;
        while let Some(r) = rows.next()? {
            let unit = r.get::<_, String>(0)?;
            let n: i64 = r.get(1)?;
            if unit == JAVA {
                self.get(id, JAVA, "header")?;
                let bad: bool = self.query_row(
                    "select exists(select 1 from seen where src=? and cast(sample as integer)>=?)",
                    params![id, n],
                    |r| r.get(0),
                )?;
                if bad {
                    return Err("missing jfr sample".into());
                }
            }
            let assigned: i64 = self.query_row(
                "select coalesce(sum(weight),0) from scores where src=? and unit=?",
                [id, &unit],
                |r| r.get(0),
            )?;
            if assigned > n {
                return Err("invalid sampled total".into());
            }
            if assigned < n {
                self.score(id, &unit, "", json!({}), n - assigned, 0)?;
            }
        }
        Ok(())
    }
}

impl Index {
    pub fn rankings(
        &self,
        id: &str,
        limit: usize,
        tick: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Vec<Value>> {
        self.finish(id, tick)?;
        let mut groups = Vec::new();
        let mut st = self.prepare(
            "select unit,count(*),sum(weight) from scores where src=? group by unit order by unit",
        )?;
        let mut rows = st.query([id])?;
        while let Some(r) = rows.next()? {
            let unit: String = r.get(0)?;
            let total: f64 = r.get(2)?;
            if !total.is_finite() {
                return Err("non-finite profile total".into());
            }
            let mut top=self.prepare("select label,weight from scores where src=? and unit=? order by weight desc,k limit ?")?;
            let mut records = top.query(params![id, unit, limit])?;
            let mut result = vec![];
            while let Some(row) = records.next()? {
                let mut v: Value = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
                v["value"] = json!(row.get::<_, f64>(1)?);
                result.push(v);
            }
            groups.push(
                json!({"unit":unit,"total":total,"count":r.get::<_,usize>(1)?,"rows":result}),
            );
        }
        Ok(groups)
    }
}

pub struct SamplePage {
    pub samples: u64,
    pub unresolved: u64,
    pub total: usize,
    pub items: Vec<Value>,
}
pub fn sampled(
    project: &Project,
    run: &Reference,
    view: u64,
    source: &str,
    go: bool,
    offset: usize,
    limit: usize,
) -> Result<SamplePage> {
    if !(1..=30).contains(&limit) {
        return Err("invalid page size".into());
    }
    let index = Index::load(project, run, view, Some(source), false, &mut |_| Ok(()))?;
    index.finish(source, &mut || Ok(()))?;
    let unit = if go { GO } else { JAVA };
    index.get(source, unit, "header")?;
    // materialize the ranking index incrementally, without a large temporary sort.
    index.execute_batch(
        "create table ranked(weight integer,k text,primary key(weight desc,k)) without rowid",
    )?;
    index.execute(
        "insert into ranked select weight,k from scores where src=? and unit=? and k<>''",
        [source, unit],
    )?;
    let total = index.query_row("select count(*) from ranked", [], |r| r.get(0))?;
    let unresolved = index
        .query_row(
            "select weight from scores where src=? and unit=? and k='' ",
            [source, unit],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let samples = index
        .query_row(
            "select n from samples where src=? and unit=?",
            [source, unit],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let mut st = index
        .prepare("select label,weight,inclusive from scores where src=?1 and unit=?2 and k=?3")?;
    let mut order =
        index.prepare("select k from ranked order by weight desc,k limit ? offset ?")?;
    let mut page = order.query(params![limit, offset])?;
    let mut items = vec![];
    while let Some(key) = page.next()? {
        let (label, weight, inclusive): (String, u64, u64) = st
            .query_row(params![source, unit, key.get_ref(0)?.as_str()?], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
        let mut label: Value = serde_json::from_str(&label)?;
        if go {
            label["file"] = label
                .as_object_mut()
                .unwrap()
                .remove("location")
                .unwrap_or_default();
        }
        label["self_samples"] = json!(weight);
        label["inclusive_samples"] = json!(inclusive);
        items.push(label);
    }
    Ok(SamplePage {
        items,
        unresolved,
        total,
        samples,
    })
}
