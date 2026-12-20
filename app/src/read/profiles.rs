//! rank retained observations within one source and unit at a time.
mod index;
use hunin_core::{
    project::{Project, Reference},
    records::Record,
};
use index::Index;
pub use index::{SamplePage, sampled};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// read at a single revision, refusing to rank a truncated scan.
pub fn profiles(
    project: &Project,
    run: &Reference,
    view: u64,
    source: Option<&str>,
    stacks: bool,
    limit: usize,
) -> Result<Value> {
    profiles_with_progress(project, run, view, source, stacks, limit, &mut |_| Ok(()))
}

pub fn profiles_with_progress(
    project: &Project,
    run: &Reference,
    view: u64,
    source: Option<&str>,
    stacks: bool,
    limit: usize,
    progress: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<Value> {
    if !(1..=100).contains(&limit) {
        return Err("expected a limit between 1 and 100".into());
    }
    let mut scanned = 0;
    let index = Index::load(project, run, view, source, stacks, &mut |n| {
        scanned = n;
        progress(n)
    })?;
    let store = hunin_core::knowledge::Store::new(project.clone());
    let mut sources = Vec::new();
    let mut st = index.prepare("select id from sources order by id")?;
    let mut ids = st.query([])?;
    let mut size = 0;
    while let Some(row) = ids.next()? {
        let id: String = row.get(0)?;
        let data = if stacks {
            paths(project, run, &id, view, &index, limit)?
        } else {
            index.rankings(&id, limit, &mut || progress(scanned))?
        };
        size += serde_json::to_vec(&data)?.len();
        if size > 16 * 1024 * 1024 {
            return Err("profile reply exceeds 16 MiB, narrow --source or --limit".into());
        }
        if !data.is_empty() {
            let state =
                store.resolve(&json!({"kind":"source","run":run.id,"id":id,"view":view}))?;
            let outcome = &state["outcome"];
            sources.push(json!({
                "source":id,"items":data,"closed":state["closed"],"cutoff":state["cutoff"],
                "retention_complete":outcome["supported_retention_complete"],
                "warnings":outcome["warnings"]
            }));
        }
    }
    project.check_binding(&project.binding())?;
    if sources.is_empty() {
        return Err(
            "no supported observations for this view, inspect --sources or --records".into(),
        );
    }
    Ok(
        json!({"status":"complete","view":view,"project":project.binding(),"data":{"run":run.id,"mode":if stacks{"stacks"}else{"hotspots"},"sources":sources}}),
    )
}

fn paths(
    project: &Project,
    run: &Reference,
    source: &str,
    view: u64,
    index: &Index,
    limit: usize,
) -> Result<Vec<Value>> {
    let mut paths = Vec::new();
    let handle = project.source(run, source)?;
    let lookup = |schema: &str, prefix: &str, id: &Value| -> Result<Record> {
        let key = format!("{prefix}:{}", id.as_u64().ok_or("invalid stack identity")?);
        let r = project.record(&handle.record_ref(key), Some(view))?;
        if r.schema != schema {
            return Err("missing stack record".into());
        }
        Ok(r)
    };
    let frame = |f: &Record| json!({"record":f.id,"function":f.function,"location":f.location});
    let mut st =
        index.prepare("select body from pending where src=? and kind='path' order by rowid")?;
    let mut rows = st.query([source])?;
    while let Some(row) = rows.next()? {
        let r: Record = serde_json::from_slice(row.get_ref(0)?.as_blob()?)?;
        let (path, truncated) = match r.schema.as_str() {
            "v8.sample" => {
                let stack = resolve(index, project, source, handle.record_ref(&r.id), &r, view)?;
                (
                    stack
                        .frames
                        .into_iter()
                        .map(|f| json!({"record":f.id,"function":f.function,"location":f.location}))
                        .collect::<Vec<_>>(),
                    stack.truncated,
                )
            }
            "pprof.sample" => {
                let locations = r.payload["location_ids"]
                    .as_array()
                    .ok_or("missing location list")?;
                let path = locations
                    .iter()
                    .take(64)
                    .map(|id| lookup("pprof.location", "location", id).map(|r| frame(&r)))
                    .collect::<Result<Vec<_>>>()?;
                (path, locations.len() > 64)
            }
            "eventpipe.event" if r.payload["stack"].is_number() => {
                let mut stack = r.payload["stack"].clone();
                let mut path = Vec::new();
                while !stack.is_null() && path.len() < 64 {
                    let part = lookup("eventpipe.stack", "stack", &stack)?;
                    path.push(frame(&lookup(
                        "eventpipe.frame",
                        "frame",
                        &part.payload["frame"],
                    )?));
                    stack = part.payload["caller"].clone();
                }
                (path, !stack.is_null())
            }
            "native.sample" | "jfr.sample" => {
                let mut frames = index.prepare(
                    "select body from frames where src=? and sample=? order by pos limit 65",
                )?;
                let mut rows = frames.query(params![source, r.id])?;
                let mut path = vec![];
                while let Some(row) = rows.next()? {
                    let f = serde_json::from_slice(row.get_ref(0)?.as_blob()?)?;
                    path.push(frame(&f));
                }
                if path.is_empty() {
                    continue;
                }
                let truncated = path.len() > 64 || r.payload["truncated"] == true;
                path.truncate(64);
                (path, truncated)
            }
            _ => continue,
        };
        paths.push(json!({"sample":r.id,"frames":path,"truncated":truncated}));
        if paths.len() == limit {
            break;
        }
    }
    Ok(paths)
}

fn resolve(
    index: &Index,
    project: &Project,
    source: &str,
    reference: hunin_core::query::RecordRef,
    sample: &Record,
    view: u64,
) -> Result<super::stack::Stack> {
    let count = index.query_row("select count(*) from parents where src=?", [source], |r| {
        r.get(0)
    })?;
    let mut st = index.prepare_cached("select parent from parents where src=? and child=?")?;
    Ok(super::stack::resolve(
        project,
        reference,
        sample,
        view,
        count,
        |node| {
            let parent: Option<String> = st
                .query_row(params![source, node.to_string()], |r| r.get(0))
                .optional()?;
            parent
                .map(|v| {
                    v.parse()
                        .map_err(|_| hunin_core::project::Error::Invalid("bad parent".into()))
                })
                .transpose()
        },
    )?)
}

pub fn sampled_path(
    project: &Project,
    reference: hunin_core::query::RecordRef,
    sample: &Record,
    view: u64,
) -> Result<super::stack::Stack> {
    let run = project.reference(&reference.run);
    let source = reference.source.clone();
    let index = Index::open(project)?;
    project.scan_profile(&run, Some(&source), Some("v8.edge"), view, |id, row| {
        index.add(id, &row, true)
    })?;
    resolve(&index, project, &source, reference, sample, view)
}

/// exact page order without retaining all python edges or functions in memory.
pub fn python_page(
    source: &hunin_core::records::SourceHandle,
    view: u64,
    callee: Option<u64>,
    offset: usize,
    limit: usize,
) -> Result<(usize, usize, Vec<Record>)> {
    if !(1..=30).contains(&limit) {
        return Err("invalid python page size".into());
    }
    let scratch = crate::scratch::Scratch::open(source.project())?;
    let db = &scratch.db;
    db.execute_batch(include_str!("profiles/ordered.sql"))?;
    let mut write = db.prepare("insert into ordered values(?,?,?,?)")?;
    let mut unresolved = 0;
    let mut total = 0;
    let schema = if callee.is_some() {
        "python.cprofile-edge"
    } else {
        "python.cprofile-function"
    };
    source.project().scan_profile(
        &source.run(),
        Some(source.id()),
        Some(schema),
        view,
        |_, row| -> Result<()> {
            let p = &row.payload;
            if let Some(id) = callee {
                match p["callee"].as_u64() {
                    None => {
                        unresolved += 1;
                        return Ok(());
                    }
                    Some(target) if target != id => return Ok(()),
                    _ => (),
                }
                let calls = p["calls"].as_u64().ok_or("missing calls")?;
                let caller = p["caller"].as_u64().ok_or("missing caller")?;
                write.execute(params![
                    format!("{calls:020}"),
                    format!("{caller:020}"),
                    row.id,
                    serde_json::to_vec(&row)?
                ])?;
            } else {
                write.execute(params![
                    p["self_seconds"].as_f64().unwrap_or(-1.),
                    row.id,
                    row.id,
                    serde_json::to_vec(&row)?
                ])?;
            }
            total += 1;
            Ok(())
        },
    )?;
    if offset > total {
        return Err("offset exceeds retained rows".into());
    }
    let mut st =
        db.prepare("select body from ordered order by cost desc,tie,id limit ? offset ?")?;
    let mut page = st.query(params![limit, offset])?;
    let mut result = vec![];
    while let Some(row) = page.next()? {
        result.push(serde_json::from_slice(row.get_ref(0)?.as_blob()?)?);
    }
    Ok((total, unresolved, result))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, schema: &str, function: Option<&str>, payload: Value) -> Record {
        Record {
            id: id.into(),
            schema: schema.into(),
            schema_version: 1,
            subject: "worker".into(),
            time: None,
            function: function.map(str::to_owned),
            location: None,
            operation: None,
            payload,
        }
    }

    #[test]
    fn eventpipe_rankings_and_paths_count_only_workload_thread_samples() {
        let dir = tempfile::tempdir().unwrap();
        let project = Project::create(dir.path(), "p").unwrap();
        let index = Index::open(&project).unwrap();
        let sampler = "Microsoft-DotNETCore-SampleProfiler";
        for (name, provider, during_work) in [
            ("before", sampler, false),
            ("jit", "Microsoft-Windows-DotNETRuntime", true),
            ("inside", sampler, true),
        ] {
            let event = row(
                name,
                "eventpipe.event",
                Some(name),
                json!({
                    "stack": 0, "provider":provider, "during_work":during_work
                }),
            );
            index.add("stacks", &event, true).unwrap();
            index.add("s", &event, false).unwrap();
        }
        let ranking = index.rankings("s", 10, &mut || Ok(())).unwrap();
        assert_eq!(ranking[0]["total"], 1.);
        assert_eq!(ranking[0]["rows"][0]["function"], "inside");
        let (count, path): (u64, Vec<u8>) = index
            .query_row(
                "select count(*),min(body) from pending where kind='path'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(
            serde_json::from_slice::<Record>(&path).unwrap().id,
            "inside"
        );
    }

    #[test]
    fn native_cost_is_weighted_once_per_sample_and_includes_unresolved_work() {
        let samples = [
            row(
                "frame-1",
                "native.frame",
                Some("draw"),
                json!({"position":0,"sample":"a"}),
            ),
            row(
                "frame-2",
                "native.frame",
                Some("parent"),
                json!({"position":1,"sample":"a"}),
            ),
            row(
                "a",
                "native.sample",
                None,
                json!({"weight":80,"weight_unit":"ns"}),
            ),
            row(
                "b",
                "native.sample",
                None,
                json!({"weight":20,"weight_unit":"ns"}),
            ),
            row(
                "c",
                "native.sample",
                None,
                json!({"weight":5,"weight_unit":"snapshot"}),
            ),
        ];
        let dir = tempfile::tempdir().unwrap();
        let project = Project::create(dir.path(), "p").unwrap();
        let index = Index::open(&project).unwrap();
        for row in &samples {
            index.add("a", row, false).unwrap();
        }
        let ranking = index.rankings("a", 1, &mut || Ok(())).unwrap();
        assert_eq!(ranking.len(), 2);
        assert_eq!(ranking[0]["total"], 100.);
        assert_eq!(ranking[0]["count"], 2);
        assert_eq!(ranking[0]["rows"][0]["function"], "draw");
        assert_eq!(ranking[0]["rows"][0]["value"], 80.);
        assert_eq!(ranking[1]["total"], 5.);
    }
}
