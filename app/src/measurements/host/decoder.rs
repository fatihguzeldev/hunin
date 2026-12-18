use super::{Result, ensure};
use crate::{Error, capture::check_cancelled, measurements::finish_launch};
use hunin_core::{
    control::{Controller, RequestOutcome},
    project::Project,
    records::{Record, RecordSchema, SourceDefinition},
};
use serde_json::json;
use std::{
    sync::{Arc, atomic::AtomicBool, mpsc},
    thread,
    time::{Duration, Instant},
};

pub(super) const IMPORT_TIMEOUT: Duration = Duration::from_secs(60);

/// Installed by the host. A decoder is a trusted pure function of bounded bytes.
/// It must return on its own. The deadline fences publication and a worker
/// retains ownership until even an overdue callback has actually returned.
#[derive(Clone)]
pub struct Decoder {
    pub sha256: String,
    pub format: String,
    pub schemas: Vec<RecordSchema>,
    pub decode: fn(&[u8]) -> hunin_core::project::Result<Vec<Record>>,
}

impl Decoder {
    fn rows(&self, bytes: &[u8]) -> Result<Vec<Record>> {
        let rows = (self.decode)(bytes)?;
        ensure(
            rows.len() <= 256 && serde_json::to_vec(&rows)?.len() <= 1024 * 1024,
            "decoded batch limit",
        )?;
        for record in &rows {
            let schema = self
                .schemas
                .iter()
                .find(|s| s.name == record.schema && s.version == record.schema_version)
                .ok_or(Error::Invalid("decoder schema"))?;
            schema.validate_payload(&record.payload)?;
            ensure(
                record
                    .payload
                    .as_object()
                    .unwrap()
                    .keys()
                    .all(|k| schema.fields.contains_key(k)),
                "unknown decoded field",
            )?;
        }
        Ok(rows)
    }

    // The callback can only return data. The owner retains the project and
    // joins the scoped decoder even after a deadline fences its output.
    fn decode_until(
        &self,
        bytes: &[u8],
        controller: &Controller,
        launch: &RequestOutcome,
        stop: &Option<Arc<AtomicBool>>,
        until: Instant,
    ) -> Result<Option<Vec<Record>>> {
        thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let task = thread::Builder::new()
                .name("hunin-decode".into())
                .spawn_scoped(scope, move || {
                    check_cancelled(stop)?;
                    let rows = self.rows(bytes);
                    let _ = tx.send(());
                    rows
                })?;
            let _ = rx.recv_timeout(until.saturating_duration_since(Instant::now()));
            let timeout = Instant::now() >= until;
            let fence = timeout.then(|| controller.interrupted(&launch.request));
            let rows = task.join();
            if let Some(result) = fence {
                result?;
                return Ok(None);
            }
            rows.map_err(|_| Error::Invalid("decoder panicked"))?
                .map(Some)
        })
    }

    pub(crate) fn import(
        &self,
        project: &Project,
        controller: &Controller,
        launch: &RequestOutcome,
        (bytes, full): (Vec<u8>, bool),
        stop: &Option<Arc<AtomicBool>>,
        timeout: Duration,
    ) -> Result<RequestOutcome> {
        let descriptor = launch
            .arguments
            .get("measurement")
            .unwrap_or(&launch.arguments);
        let mut report = json!({
            "artifact":descriptor["intent"]["artifact"],"sha256":self.sha256,
            "parser_success":false,"collection_complete":false,"cleanup_pending":false,"timed_out":false
        });
        let mut source = None;
        let result = (|| -> Result<()> {
            let until = Instant::now() + timeout;
            let Some(rows) = self.decode_until(&bytes, controller, launch, stop, until)? else {
                report["timed_out"] = json!(true);
                return Err(Error::Invalid("decoder deadline exceeded"));
            };
            check_cancelled(stop)?;
            let custom = descriptor
                .get("custom_schemas")
                .or_else(|| launch.arguments.get("schemas"))
                .map(hunin_core::records::CustomSchemas::parse)
                .transpose()?
                .unwrap_or_default();
            let definition = SourceDefinition {
                id: format!("import-{}", launch.request.id),
                target: None,
                clocks: vec![],
                schemas: self.schemas.iter().filter(|s|custom.get(&s.name).is_none()).cloned().collect(),
                interpretation: "measurement.import".into(),
                metadata: json!({"artifact":descriptor["intent"]["artifact"],"parser":descriptor["driver"],"format":self.format}),
            }.with_custom_schemas(custom.clone())?;
            let handle = source.insert(project.register_capture_source(
                &launch.run,
                definition,
                &launch.request,
            )?);
            report["source"] = json!(handle.id());
            handle.ready(json!({"validated":true}))?;
            if !rows.is_empty() || !custom.is_empty() {
                handle.append_batch("decoded", &rows)?;
            }
            check_cancelled(stop)?;
            let mut outcome = json!({"complete":full,"exhaustive":full,"rows":rows.len(),"empty":rows.is_empty()});
            if !custom.is_empty() {
                let mut status = json!({});
                for (name, c) in custom.iter() {
                    let retained = rows.iter().filter(|r| &r.schema == name).count();
                    status[name] = json!({"complete":full && (c.many()||retained==1),"retained":retained,"dropped":0});
                }
                outcome["custom"] = json!({"delivery":"decoded","status":status});
            }
            handle.close(outcome)?;
            report["parser_success"] = json!(true);
            report["collection_complete"] = json!(full);
            Ok(())
        })();
        if result.is_err() {
            report["reason"] = json!(if report["timed_out"] == true {
                "decoder deadline exceeded"
            } else {
                "decoder or publication failed"
            });
            if let Some(handle) = source
                && handle
                    .close(
                        json!({"complete":false,"exhaustive":false,"reason":"import interrupted"}),
                    )
                    .is_err()
            {
                report["cleanup_pending"] = json!(true);
            }
        }
        finish_launch(controller, launch, result.is_ok(), report)
    }
}

#[cfg(test)]
mod tests;
