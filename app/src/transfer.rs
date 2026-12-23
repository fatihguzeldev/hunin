use super::*;
use hunin_project::{Change, MAX_BYTES, digest, id};
use std::io::Write;

// Export intent commits first. Never repeat the filesystem effect on an
// unconfirmed reply. Publication cannot replace a caller's existing file.
pub fn export(db: &mut Project, input: &Value) -> Result<Value> {
    let subject = text(input, "id")?;
    let dest = Path::new(text(input, "path")?);
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut bytes = vec![];
    let handle = id();
    let (receipt,fresh)=db.submit("export",input,|c|{
        let v=c.at(input["revision"].as_str().unwrap_or(&c.revision))?;
        let record=v.get(subject)?;
        ensure!(record["kind"]=="recording","select a recording for export");
        ensure!(!dest.exists(),"destination already exists");
        if let Some(artifact)=input["artifact"].as_str(){
            bytes=v.original(subject,artifact)?.1;
        }else{
            ensure!(!workspace::active(&record["status"]),"wait for closure before portable export");
            let mut originals=vec![];
            let mut size=0;
            for meta in v.originals(subject)?{
                let (_,data)=v.original(subject,text(&meta,"id")?)?;
                size+=data.len();
                ensure!(size<=MAX_BYTES,"export individual originals");
                originals.push(json!({"metadata":meta,"base64":STANDARD.encode(data)}));
            }
            let rows=v.rows(subject,None)?;
            bytes=serde_json::to_vec(&json!({"format":"hunin.recording/3","revision":v.revision,"recording":record,"rows":rows,"originals":originals}))?;
            ensure!(bytes.len()<=MAX_BYTES,"portable file exceeds 64 MiB, export individual originals");
        }
        hunin_project::require_space(parent, bytes.len() as u64)?;
        c.put(json!({"id":handle,"kind":"export","status":"uncertain","subject":subject,"sha256":digest(&bytes),"size":bytes.len()}))?;
        Ok(json!({"id":handle,"status":"accepted","sha256":digest(&bytes),"size":bytes.len()}))
    })?;
    if fresh {
        let result = (|| -> Result<()> {
            let mut f = tempfile::NamedTempFile::new_in(parent)?;
            f.write_all(&bytes)?;
            f.as_file().sync_all()?;
            f.persist_noclobber(dest)?;
            Ok(())
        })();
        db.finalize(|c| {
            let mut export = c.get(&handle)?;
            export["status"] = json!(if result.is_ok() { "complete" } else { "failed" });
            if let Err(e) = result {
                export["reason"] = json!(e.to_string());
            }
            c.put(export)
        })?;
    }
    db.read(None, |v| {
        let mut current = v.get(text(&receipt, "id")?)?;
        current["request"] = receipt["request"].clone();
        Ok(current)
    })
}

pub fn restore(c: &Change, args: &Value) -> Result<Value> {
    let bytes = workspace::file(args)?;
    let mut package: Value = serde_json::from_slice(&bytes)?;
    ensure!(
        package["format"] == "hunin.recording/3",
        "unsupported recording format"
    );
    let prior = &package["recording"];
    ensure!(
        prior["kind"] == "recording"
            && prior["version"].is_string()
            && prior["project"].is_string()
            && prior["status"].is_string()
            && !workspace::active(&prior["status"])
            && package["revision"].is_string(),
        "invalid or open recording"
    );
    let historic_id = text(prior, "id")?.to_owned();
    let mut identities = std::collections::BTreeSet::new();
    let subject = id();
    let mut item=c.put(json!({"kind":"recording","id":subject,"status":"active","origin":"portable","sha256":digest(&bytes),"historical":package["recording"],"imported_revision":package["revision"]}))?;
    let mut artifacts = std::collections::BTreeMap::new();
    for entry in package["originals"]
        .as_array()
        .context("missing originals")?
    {
        let meta = &entry["metadata"];
        let data = STANDARD.decode(text(entry, "base64")?)?;
        ensure!(
            meta["sha256"] == digest(&data) && meta["size"] == data.len(),
            "invalid original"
        );
        let original = c.retain(
            &subject,
            text(meta, "source")?,
            text(meta, "format")?,
            &data,
        )?;
        ensure!(
            artifacts
                .insert(
                    text(meta, "id")?.to_owned(),
                    text(&original, "id")?.to_owned()
                )
                .is_none(),
            "duplicate artifact"
        );
    }
    for row in package["rows"].as_array_mut().context("missing rows")? {
        let source = text(row, "_source")?.to_owned();
        ensure!(
            row["_recording"] == historic_id
                && identities.insert(text(row, "_row")?.to_owned())
                && row["_revision"].is_string()
                && row["_delivery"].is_string()
                && row["_index"].is_u64(),
            "invalid or duplicate portable observation"
        );
        ensure!(
            row.get("_artifact").is_none_or(Value::is_string),
            "invalid artifact identity"
        );
        let generation = digest(&serde_json::to_vec(&(&subject, text(row, "_generation")?))?);
        let artifact = row["_artifact"]
            .as_str()
            .map(|key| artifacts.get(key).context("unresolved original"))
            .transpose()?;
        let object = row.as_object_mut().context("invalid row")?;
        let mut provenance = json!({});
        object.retain(|k, v| {
            if k.starts_with('_') {
                provenance[k] = v.clone();
                false
            } else {
                true
            }
        });
        if let Some(prior) = provenance
            .as_object_mut()
            .unwrap()
            .remove("_portable_origin")
        {
            provenance["previous"] = prior;
        }
        c.publish_portable(
            &subject,
            &source,
            &generation,
            row,
            artifact.map(String::as_str),
            &provenance,
        )?;
    }
    item["status"] = json!("complete");
    item["summary"] = json!({"delivery":"complete","coverage":"unknown","provenance":"imported recording, no live control"});
    c.put(item)?;
    Ok(json!({"id":subject,"status":"complete"}))
}
