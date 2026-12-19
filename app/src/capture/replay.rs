//! an interrupted publication may be reconstructed as evidence of the same run.
//! replay cannot assert anything about missing producer data or workload success.
use crate::{
    Error,
    capacity::{Grant, check_space},
};
use hunin_core::records::SourceHandle;
use serde_json::{Value, json};

pub(crate) fn replay(source: &SourceHandle) -> Result<Value, Error> {
    let project = source.project();
    let prior = source.status()?;
    if !prior.closed {
        return Err(Error::Invalid("recover the original owner before replay"));
    }
    let seal = source
        .sealed_input(project.revision()?)?
        .ok_or(Error::Invalid("no sealed profile for this source"))?;
    let mut def = prior.definition;
    def.id = seal.attempt();
    if !def.metadata.is_object() {
        return Err(Error::Invalid("expected profile metadata"));
    }
    def.metadata["replay_of"] =
        json!({"source":source.id(),"cutoff":prior.cutoff,"sha256":seal.sha256});
    let run = source.run();
    let receipt = json!({"status":"committed","receipt":{"run":run.id,"source":def.id},"data":{"replay_of":source.id(),"rows":seal.rows,"import_complete":true,"collection_complete":false}});
    if let Ok(existing) = project.source(&run, &def.id)
        && existing.definition()? == def
        && existing.status()?.closed
    {
        seal.remove(project)?;
        return Ok(receipt);
    }
    if prior
        .outcome
        .as_ref()
        .is_some_and(|v| v["profile_import_complete"] == true)
    {
        return Err(Error::Invalid("original import already completed"));
    }
    let _grant = Grant::acquire()?;
    let mut snapshot = seal.reopen(project, check_space)?;
    let attempt = project.register_source(&run, def)?;
    attempt.ready(json!({"basis":"verified staged rows","source":source.id()}))?;
    super::delivery::ingest(&attempt, Some(&mut snapshot), &[], "replay", None)?;
    attempt.close(json!({"profile_import_complete":true,"supported_retention_complete":false,
        "replay_of":source.id(),"warnings":["replayed sealed rows only, original collection interrupted"]}))?;
    seal.remove(project)?;
    Ok(receipt)
}

#[test]
fn replay_refuses_mutations_and_replaces_only_the_interrupted_prefix() {
    use hunin_core::{
        project::Project,
        records::{Record, SourceDefinition, Spool},
    };
    use std::{fs::OpenOptions, io::Write};
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "demo").unwrap();
    let i = p.create_investigation("i", "demo", json!({})).unwrap();
    let run = p.create_run(&i, "r", json!({})).unwrap();
    let s = p
        .register_source(
            &run,
            SourceDefinition {
                id: "samples".into(),
                target: None,
                schemas: vec![hunin_runtimes::sdk::event_schema()],
                clocks: vec![],
                interpretation: "test".into(),
                metadata: json!({}),
            },
        )
        .unwrap();
    s.ready(json!({})).unwrap();
    let mut spool = Spool::new(dir.path()).unwrap();
    let rows: Vec<_> = (0..300)
        .map(|n| Record {
            id: n.to_string(),
            subject: "work".into(),
            schema: "sdk.event".into(),
            schema_version: 1,
            function: None,
            operation: None,
            location: None,
            time: None,
            payload: json!({"name":"size","value":n,"kind":"measure","unit":"bytes"}),
        })
        .collect();
    for r in &rows {
        spool.push(r).unwrap();
    }
    let seal = spool.seal(&s).unwrap();
    drop(spool);
    s.append_batch("extraction-0", &rows[..256]).unwrap();
    assert!(replay(&s).is_err());
    let pinned = s.close(json!({"interrupted":true})).unwrap();
    let path = p
        .directory()
        .join("tmp")
        .join(seal.attempt().replacen("replay-", "sealed-", 1));
    let original = std::fs::read(&path).unwrap();
    OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .write_all(&[0xff])
        .unwrap();
    assert!(replay(&s).is_err());
    assert!(p.source(&run, &seal.attempt()).is_err());
    std::fs::write(path, &original).unwrap();
    let receipt = replay(&s).unwrap();
    assert_eq!(receipt["data"]["collection_complete"], false);
    let view = p.revision().unwrap();
    assert_eq!(replay(&s).unwrap(), receipt);
    assert_eq!(p.revision().unwrap(), view);
    assert!(s.selected_import(pinned).unwrap());
    assert!(!s.selected_import(view).unwrap());
    assert!(!seal.available(&p).unwrap());
    assert_eq!(s.published_profile_rows(view).unwrap(), 256);
    let attempt = p.source(&run, &seal.attempt()).unwrap();
    assert_eq!(attempt.published_profile_rows(view).unwrap(), 300);
    assert!(attempt.selected_import(view).unwrap());
    assert!(attempt.status().unwrap().closed);
}
