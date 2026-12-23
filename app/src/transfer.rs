use super::*;
use hunin_project::{Change, MAX_BYTES, digest, id};
use std::io::Write;
mod stream;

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
    let mut streaming = false;
    let (receipt, fresh) = db.submit("export", input, |c| -> Result<Value> {
        let view = c.at(input["revision"].as_str().unwrap_or(&c.revision))?;
        let record = view.get(subject)?;
        ensure!(
            record["kind"] == "recording",
            "select a recording for export"
        );
        ensure!(!dest.exists(), "destination already exists");
        let (hash, size, encoding) = if let Some(artifact) = input.get("artifact") {
            let key = artifact.as_str().context("invalid original id")?;
            bytes = view.original(subject, key)?.1;
            (digest(&bytes), bytes.len() as u64, "original")
        } else {
            ensure!(
                !workspace::active(&record["status"]),
                "wait for closure before portable export"
            );
            let inventory = view.originals(subject)?;
            streaming = stream::large(&view, subject, &record, &inventory)?;
            if streaming {
                // Hash the pinned view before committing intent. The second
                // pass must match it before publication, even after removal.
                let (hash, size) = stream::encode(&view, subject, std::io::sink())?;
                (hash, size, "hunin.recording/3-stream")
            } else {
                let mut originals = vec![];
                for meta in inventory {
                    let data = portable_bytes(&view, subject, &meta)?;
                    originals.push(json!({"metadata":meta,"base64":STANDARD.encode(data)}));
                }
                let rows = view.rows(subject, None)?;
                let projection = stream::projection(&record, &rows)?;
                bytes = serde_json::to_vec(&json!({
                    "format":"hunin.recording/3", "revision":view.revision, "recording":record,
                    "rows":rows, "originals":originals,"projection_sha256":projection
                }))?;
                ensure!(bytes.len() <= MAX_BYTES, "portable JSON size mismatch");
                (digest(&bytes), bytes.len() as u64, "hunin.recording/3")
            }
        };
        hunin_project::require_space(parent, size)?;
        c.put(json!({
            "id":handle,"kind":"export","status":"uncertain","subject":subject,
            "sha256":hash,"size":size,"encoding":encoding,"view":view.revision
        }))?;
        Ok(json!({"id":handle,"status":"accepted","sha256":hash,"size":size,"view":view.revision}))
    })?;
    if fresh {
        let result = (|| -> Result<()> {
            let mut f = tempfile::NamedTempFile::new_in(parent)?;
            if streaming {
                let (hash, size) = db.read(Some(text(&receipt, "view")?), |v| {
                    stream::encode(v, subject, std::io::BufWriter::new(&mut f))
                })?;
                ensure!(
                    receipt["sha256"] == hash && receipt["size"] == size,
                    "portable recording changed before publication"
                );
            } else {
                f.write_all(&bytes)?;
            }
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

struct ImportedOriginal {
    local: Value,
    rows: u64,
}

impl ImportedOriginal {
    fn bind(&mut self, row: &Value) -> Result<&str> {
        ensure!(
            row["_source"] == self.local["source"],
            "original belongs to a different source"
        );
        let history = &self.local["historical"];
        ensure!(
            history.get("delivery").is_some() || history.get("projected_rows").is_some(),
            "raw original has no projection"
        );
        if let Some(delivery) = history.get("delivery") {
            ensure!(
                row["_delivery"] == delivery["delivery"]
                    && row["_revision"] == delivery["revision"]
                    && row["_index"] == self.rows,
                "observation differs from the original delivery"
            );
        }
        ensure!(
            history["interpretation"] != "unavailable",
            "unavailable projection has rows"
        );
        self.rows += 1;
        text(&self.local, "id")
    }

    fn finish(mut self, c: &Change, subject: &str) -> Result<()> {
        let history = &self.local["historical"];
        for expected in [
            history.get("projected_rows"),
            history["delivery"].get("rows"),
        ]
        .into_iter()
        .flatten()
        {
            ensure!(
                expected == self.rows,
                "original projection row count changed"
            );
        }
        // A raw-only original without a delivery cannot establish a zero.
        if self.rows > 0
            || history.get("delivery").is_some()
            || history.get("projected_rows").is_some()
        {
            self.local["projected_rows"] = json!(self.rows);
        }
        c.record_interpretation(subject, &self.local)
    }
}

// A verified transfer says nothing about the original observer's coverage.
// Keep the first reported execution visible through repeated transfers.
// Historical paths, process IDs and cleanup reports confer no local ownership.
fn historical_outcome(mut record: &Value) -> Value {
    while record["origin"] == "portable" && record["historical"].is_object() {
        record = &record["historical"];
    }
    let summary = &record["summary"];
    let mut outcome = json!({
        "project":record["project"], "recording":record["id"], "version":record["version"],
        "status":record["status"], "coverage":summary["coverage"], "cleanup":record["cleanup"]["status"],
        "stop_reason":summary["execution"]["stop_reason"], "sources":[]
    });
    for source in summary["sources"].as_array().into_iter().flatten() {
        let mut state = json!({});
        for field in [
            "id",
            "status",
            "required",
            "coverage",
            "reason",
            "confirmed",
            "possible_loss",
            "pending_exit_output",
        ] {
            if let Some(value) = source.get(field) {
                state[field] = value.clone();
            }
        }
        outcome["sources"].as_array_mut().unwrap().push(state);
    }
    outcome
}

// Removed originals travel as a provenance record and an empty payload.
// Never reconstruct a verified empty file from a missing original.
fn portable_bytes(view: &hunin_project::View, subject: &str, meta: &Value) -> Result<Vec<u8>> {
    if meta.get("removed_at").is_some() {
        return Ok(vec![]);
    }
    Ok(view.original(subject, text(meta, "id")?)?.1)
}

pub fn restore(c: &Change, args: &Value) -> Result<Value> {
    let mut package = stream::Package::open(args)?;
    let prior = package.record.take();
    ensure!(
        prior["kind"] == "recording"
            && prior["version"].is_string()
            && prior["project"].is_string()
            && prior["status"].is_string()
            && !workspace::active(&prior["status"]),
        "invalid or open recording"
    );
    let historic_id = text(&prior, "id")?.to_owned();
    hunin_project::key(text(&prior, "project")?)?;
    let mut identities = std::collections::BTreeSet::new();
    let subject = id();
    let mut item=c.put(json!({"kind":"recording","id":subject,"status":"active","origin":"portable","historical":prior,"imported_revision":package.revision}))?;
    let mut artifacts = std::collections::BTreeMap::new();
    while let Some((metadata, data)) = package.original()? {
        let meta = &metadata;
        let source = hunin_project::key(text(meta, "source")?)?;
        let format = text(meta, "format")?;
        let mut original = if meta.get("removed_at").is_some() {
            ensure!(data.is_empty(), "unexpected payload for missing original");
            c.retain_missing(&subject, source, format, meta)?
        } else {
            ensure!(
                meta["sha256"] == digest(&data) && meta["size"] == data.len(),
                "invalid original"
            );
            c.retain(&subject, source, format, &data)?
        };
        let key = hunin_project::key(text(meta, "id")?)?;
        ensure!(
            meta.get("interpretation")
                .is_none_or(|status| match status.as_str() {
                    Some("unavailable") =>
                        meta.get("delivery").is_none() && meta.get("projected_rows").is_none(),
                    Some("complete" | "partial") => meta.get("delivery").is_some(),
                    _ => false,
                })
                && meta
                    .get("projected_rows")
                    .is_none_or(|n| n.is_u64() && meta["historical"].is_object()),
            "invalid original interpretation"
        );
        if let Some(delivery) = meta.get("delivery") {
            ensure!(
                delivery["recording"] == historic_id
                    && delivery["source"] == meta["source"]
                    && delivery["revision"] == meta["revision"]
                    && delivery["rows"].is_u64()
                    && delivery["delivery"].is_string(),
                "invalid original delivery"
            );
        }
        // Local publications receive fresh identities. Foreign receipts describe
        // the exporting project and cannot authorize a delivery here.
        let mut history = json!({"project":prior["project"],"recording":historic_id,
            "artifact":key,"source":meta["source"],"revision":text(meta, "revision")?});
        for field in [
            "interpretation",
            "reason",
            "tables",
            "required_event",
            "delivery",
            "projected_rows",
            "removed_at",
        ] {
            if let Some(value) = meta.get(field) {
                history[field] = value.clone();
            }
        }
        if let Some(previous) = meta.get("historical") {
            history["previous"] = previous.clone();
        }
        original["historical"] = history;
        ensure!(
            artifacts
                .insert(
                    key.to_owned(),
                    ImportedOriginal {
                        local: original,
                        rows: 0
                    }
                )
                .is_none(),
            "duplicate artifact"
        );
    }
    while let Some(mut observation) = package.row()? {
        let row = &mut observation;
        let source = text(row, "_source")?.to_owned();
        ensure!(
            row["_recording"] == historic_id
                && identities.insert(hunin_project::key(text(row, "_row")?)?.to_owned())
                && row["_revision"].is_string()
                && row["_delivery"].is_string()
                && row["_index"].is_u64(),
            "invalid or duplicate portable observation"
        );
        ensure!(
            row.get("_artifact").is_none_or(Value::is_string),
            "invalid artifact identity"
        );
        let artifact = match row["_artifact"].as_str() {
            Some(key) => Some(
                artifacts
                    .get_mut(key)
                    .context("unresolved original")?
                    .bind(row)?,
            ),
            None => None,
        };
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
        c.publish_portable(&subject, &source, &prior, row, artifact, provenance)?;
    }
    item["sha256"] = json!(package.finish(args)?);
    for artifact in artifacts.into_values() {
        artifact.finish(c, &subject)?;
    }
    let historical = historical_outcome(&item["historical"]);
    item["status"] = json!(if historical["status"] == "complete" {
        "complete"
    } else {
        "partial"
    });
    item["summary"] = json!({"delivery":"complete","coverage":"unknown","provenance":"imported recording, no live control","historical":historical});
    c.put(item)?;
    Ok(json!({"id":subject,"status":"complete","historical_status":historical["status"]}))
}
