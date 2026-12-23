//! An attached operation starts only after the caller sees a durable waiting
//! state. Its endpoints are controller acknowledgements, never inferred CPU time.
use super::*;

pub(crate) fn signal(c: &Change, args: &Value) -> Result<Value> {
    let owner = text(args, "id")?;
    let mut item = c.get(owner)?;
    let recording = text(args, "trial")?;
    ensure!(
        item["kind"] == "experiment"
            && item["status"] == "active"
            && item["external"]["recording"] == recording
            && c.control(owner)?.is_none(),
        "no matching external operation"
    );
    let trial = c.get(recording)?;
    ensure!(
        trial["experiment"] == owner
            && trial["status"] == "active"
            && preview(&trial["plan"])?["binding"] == trial["preview"]["binding"],
        "external target or inputs changed"
    );
    let ext = &mut item["external"];
    let now = hunin_capture::host_monotonic_ns().context("host clock unavailable")?;
    ensure!(
        now >= ext["waiting_ns"].as_u64().context("missing start")?
            && now < ext["deadline_ns"].as_u64().context("missing deadline")?,
        "external deadline expired"
    );
    match (text(args, "boundary")?, text(ext, "state")?) {
        ("begin", "waiting") => {
            ensure!(
                args.get("report").is_none(),
                "only completion can report results"
            );
            ext["state"] = json!("working");
            ext["begin_ns"] = json!(now);
            ext["begin_request"] = args["request"].clone();
        }
        ("finish", "working") => {
            let report = args
                .get("report")
                .context("an explicit completion report is required")?;
            ensure!(
                report["completed_work"].as_u64().is_some() && report["outcome"].is_boolean(),
                "report needs completed_work and a boolean outcome"
            );
            ensure!(
                serde_json::to_vec(report)?.len() <= 65536,
                "report exceeds 64 KiB"
            );
            ext["state"] = json!("finished");
            ext["finish_ns"] = json!(now);
            ext["interval_ns"] = json!(
                now.checked_sub(ext["begin_ns"].as_u64().context("missing begin")?)
                    .context("clock moved backwards")?
            );
            ext["finish_request"] = args["request"].clone();
            ext["report"] = report.clone();
        }
        _ => bail!("operation is not at the requested boundary"),
    }
    let response = json!({"id":owner,"trial":recording,"status":"acknowledged","state":ext["state"],"host_monotonic_ns":now});
    c.put(item)?;
    Ok(response)
}

impl Worker<'_> {
    pub(super) fn waiting(&self, recording: &str, external: &Value) -> Result<()> {
        self.db.borrow_mut().change(|c|{
            c.authorized(self.owner,self.secret)?;
            ensure!(c.control(self.owner)?.is_none(),"observation stopped");
            let mut item=c.get(self.owner)?;
            let step=c.get(recording)?;
            let now=hunin_capture::host_monotonic_ns().context("host clock unavailable")?;
            let deadline=now.checked_add(external["timeout_ms"].as_u64().context("no deadline")?*1_000_000).context("deadline overflow")?;
            item["external"]=json!({"recording":recording,"definition":external,"state":"waiting",
                "phase":step["phase"],"phase_attempt":step["phase_attempt"],"position":step["trial"],"case":step["case"],
                "waiting_ns":now,"deadline_ns":deadline,"scope":"participant acknowledgements on the observer monotonic clock"});
            c.put(item)?;
            Ok(())
        })
    }
    pub(super) fn boundary(&self, recording: &str) -> Result<Option<String>> {
        self.db.borrow().read(None, |v| {
            let item = v.get(self.owner)?;
            let ext = &item["external"];
            ensure!(ext["recording"] == recording, "external operation replaced");
            if ext["state"] == "finished" {
                return Ok(Some("external completion".into()));
            }
            let now = hunin_capture::host_monotonic_ns().context("host clock unavailable")?;
            Ok(
                (now >= ext["deadline_ns"].as_u64().context("missing deadline")?)
                    .then(|| "external timeout".to_owned()),
            )
        })
    }
    pub(super) fn close_external(&self, recording: &str, summary: &mut Value) -> Result<()> {
        let item = self.db.borrow().read(None, |v| v.get(self.owner))?;
        if item["external"]["recording"] != recording {
            return Ok(());
        }
        let mut ext = item["external"].clone();
        let reason = summary["execution"]["stop_reason"].clone();
        if reason == "external completion" && ext["state"] == "finished" {
            let ok = ext["report"]["outcome"] == true;
            let measured = summary["sources"].as_array().is_some_and(|sources| {
                sources
                    .iter()
                    .all(|s| s["required"] == false || s["status"] == "complete")
            });
            summary["status"] = json!(if !ok {
                "failed"
            } else if !measured {
                "partial"
            } else {
                "complete"
            });
            summary["checks"] = json!([{"name":"external.outcome","producer":"participant","expected":true,"actual":ok,"passed":ok}]);
            if ext["phase"] == "warmup"
                && let Some(checks) = ext["definition"]["warmup_checks"].as_object()
            {
                for (key, expected) in checks {
                    let got = ext["report"].get(key);
                    let passed = got == Some(expected);
                    summary["checks"].as_array_mut().context("missing check results")?.push(json!({
                        "name":format!("external.report.{key}"),"producer":"participant","expected":expected,"actual":got,
                        "passed":passed,"available":got.is_some()}));
                    if !passed {
                        summary["status"] = json!("failed");
                    }
                }
            }
        } else {
            ext["state"] = json!(if reason == "external timeout" {
                "expired"
            } else {
                "interrupted"
            });
        }
        summary["execution"]["external"] = ext;
        Ok(())
    }
}
