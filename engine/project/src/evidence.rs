use super::*;
pub const MAX_BYTES: usize = 64 * 1024 * 1024;
const IMPORTED: &str = "portable:v3:";

/// Producer-local event IDs are typed. Keep the original encoding for
/// unpartitioned streams so delivery retries can still match earlier rows.
pub fn event_origin(source: &str, generation: &str, row: &Value) -> Result<Option<String>> {
    let Some(event) = row.get("event_id") else {
        return Ok(None);
    };
    ensure!(
        event.is_u64() || event.as_str().is_some_and(|s| !s.is_empty()),
        "invalid event identity"
    );
    let producer = row
        .get("producer")
        .filter(|p| !p.is_null())
        .or_else(|| (row["scope"] == "browser_document").then_some(&row["context"]));
    let bytes = if let Some(producer) = producer {
        ensure!(
            producer.is_u64() || producer.as_str().is_some_and(|s| !s.is_empty()),
            "invalid event producer"
        );
        serde_json::to_vec(&(source, generation, producer, event))?
    } else {
        serde_json::to_vec(&(source, generation, event))?
    };
    Ok(Some(digest(&bytes)))
}

// A second transfer may have passed through another project. Validate
// every hop before recovering the original producer's namespace. Metadata
// describes reported history only and never grants a match to a live row.
fn restored_writer<'a>(
    source: &str,
    mut record: &'a Value,
    row: &Value,
    mut report: &'a Value,
) -> Result<(String, &'a str, &'a Value)> {
    let mut carried = None;
    loop {
        let project = record["project"]
            .as_str()
            .context("missing historical project")?;
        ensure!(
            Uuid::parse_str(project)?.to_string() == project
                && report["_recording"] == record["id"]
                && report["_source"] == source
                && report["_delivery"].is_string(),
            "invalid historical source"
        );
        let prior = key(report["_generation"]
            .as_str()
            .context("missing source generation")?)?;
        if let Some(expected) = event_origin(source, prior, row)? {
            // Early v3 writers scoped local IDs to source + generation alone.
            ensure!(
                report["_origin"] == expected
                    || report["_origin"]
                        == digest(&serde_json::to_vec(&(source, prior, &row["event_id"]))?),
                "inconsistent historical event identity"
            );
        } else {
            ensure!(
                report.get("_origin").is_none(),
                "unexpected historical event identity"
            );
        }
        if record["origin"] != "portable" {
            let generation = format!(
                "{IMPORTED}{}",
                digest(&serde_json::to_vec(&(project, prior))?)
            );
            ensure!(
                report.get("previous").is_none() && carried.is_none_or(|g| g == generation),
                "invalid imported generation"
            );
            return Ok((generation, project, report));
        }
        report = &report["previous"];
        ensure!(report.is_object(), "missing preceding delivery");
        if prior.starts_with(IMPORTED) {
            ensure!(
                *carried.get_or_insert(prior) == prior,
                "inconsistent imported generation"
            );
        } else {
            // Older restores derived an isolated generation per local copy.
            ensure!(
                prior
                    == digest(&serde_json::to_vec(&(
                        &record["id"],
                        &report["_generation"]
                    ))?),
                "invalid legacy generation"
            );
        }
        record = &record["historical"];
    }
}

struct Provenance<'a> {
    artifact: Option<&'a str>,
    imported: Option<&'a Value>,
}

impl View<'_> {
    pub fn deliveries(&self, recording: &str, source: &str) -> Result<Vec<Value>> {
        let mut stmt=self.db.prepare("SELECT receipt FROM deliveries d JOIN revisions r ON r.token=json_extract(d.receipt,'$.revision') WHERE d.recording=? AND d.source=? AND r.seq<=? ORDER BY r.seq LIMIT 10001")?;
        let receipts: Vec<Value> = stmt
            .query_map(params![recording, source, self.seq], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        ensure!(receipts.len() <= 10000, "external batch limit exceeded");
        Ok(receipts)
    }

    /// No partial aggregate. Clients may narrow the source before decoding.
    pub fn rows(&self, recording: &str, source: Option<&str>) -> Result<Vec<Value>> {
        self.rows_after(recording, source, 0, None)
    }
    pub fn rows_since(
        &self,
        recording: &str,
        source: Option<&str>,
        from: &str,
    ) -> Result<Vec<Value>> {
        self.rows_after(recording, source, self.at(from)?.seq, None)
    }

    // Looking up a citation or the first search match must not require
    // materializing an entire recording. Apply the source grant in SQL.
    pub fn find_observation(
        &self,
        recording: &str,
        source: Option<&str>,
        row: Option<&str>,
        mut select: impl FnMut(Value) -> Result<Option<Value>>,
    ) -> Result<Option<Value>> {
        let mut stmt = self.db.prepare(
            "SELECT body FROM observations WHERE recording=?1 AND rev<=?2
             AND (?3 IS NULL OR json_extract(body,'$._source')=?3)
             AND (?4 IS NULL OR json_extract(body,'$._row')=?4) ORDER BY seq",
        )?;
        let mut matches = stmt.query(params![recording, self.seq, source, row])?;
        while let Some(record) = matches.next()? {
            let raw = record.get_ref(0)?.as_str()?;
            ensure!(raw.len() <= MAX_BYTES * 2, "oversized observation");
            if let Some(found) = select(serde_json::from_str(raw)?)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }
    pub fn artifact_rows(
        &self,
        recording: &str,
        source: Option<&str>,
        artifact: &str,
    ) -> Result<Vec<Value>> {
        let meta: Value = self
            .db
            .query_row(
                "SELECT metadata FROM originals WHERE recording=? AND id=? AND rev<=?",
                params![recording, artifact, self.seq],
                |r| r.get(0),
            )
            .context("original unavailable")?;
        let owner = meta["source"]
            .as_str()
            .context("original source unavailable")?;
        ensure!(
            source.is_none_or(|s| s == owner),
            "original unavailable for this source"
        );
        let rows = self.rows_after(recording, Some(owner), 0, Some(artifact))?;
        match meta["delivery"]["rows"]
            .as_u64()
            .or_else(|| meta["projected_rows"].as_u64())
        {
            Some(count) => ensure!(count == rows.len() as u64, "incomplete original projection"),
            None => ensure!(!rows.is_empty(), "no interpretation of this original"),
        }
        Ok(rows)
    }
    fn rows_after(
        &self,
        recording: &str,
        source: Option<&str>,
        start: i64,
        artifact: Option<&str>,
    ) -> Result<Vec<Value>> {
        let mut q=self.db.prepare("SELECT body FROM observations WHERE recording=?1 AND rev<=?2 AND (?3 IS NULL OR json_extract(body,'$._source')=?3) AND rev>?4 AND (?5 IS NULL OR json_extract(body,'$._artifact')=?5) ORDER BY seq")?;
        let mut result = Vec::new();
        let mut bytes = 0;
        let mut rows = q.query(params![recording, self.seq, source, start, artifact])?;
        while let Some(row) = rows.next()? {
            let raw = row.get_ref(0)?.as_str()?;
            bytes += raw.len();
            ensure!(
                bytes <= MAX_BYTES * 2 && result.len() < 500_000,
                "read limit exceeded, narrow the source or original"
            );
            result.push(serde_json::from_str(raw)?);
        }
        Ok(result)
    }

    /// A portable copy must walk the whole pinned population, even when a
    /// query would need to select one source or artifact at a time.
    pub fn observation_size(&self, recording: &str) -> Result<(u64, u64)> {
        let (count,bytes):(i64,i64)=self.db.query_row(
            "SELECT count(*),coalesce(sum(length(CAST(body AS BLOB))),0) FROM observations WHERE recording=? AND rev<=?",
            params![recording,self.seq],|r|Ok((r.get(0)?,r.get(1)?)))?;
        Ok((count.try_into()?, bytes.try_into()?))
    }
    pub fn visit_observations(
        &self,
        recording: &str,
        mut visit: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut stmt = self
            .db
            .prepare("SELECT body FROM observations WHERE recording=? AND rev<=? ORDER BY seq")?;
        let mut rows = stmt.query(params![recording, self.seq])?;
        while let Some(row) = rows.next()? {
            visit(row.get_ref(0)?.as_str()?.as_bytes())?;
        }
        Ok(())
    }

    pub fn originals(&self, recording: &str) -> Result<Vec<Value>> {
        let mut q = self.db.prepare(
            "SELECT metadata FROM originals WHERE recording=? AND rev<=? ORDER BY rev,id",
        )?;
        Ok(q.query_map(params![recording, self.seq], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn original(&self, recording: &str, id: &str) -> Result<(Value, Vec<u8>)> {
        let (meta,bytes):(Value,Vec<u8>)=self.db.query_row("SELECT metadata,bytes FROM originals WHERE recording=? AND id=? AND rev<=? AND length(bytes)<=?",params![recording,id,self.seq,MAX_BYTES as i64],|r| Ok((r.get(0)?,r.get(1)?))).context("original unavailable")?;
        ensure!(
            meta.get("removed_at").is_none(),
            "original removed, decoded evidence retained"
        );
        ensure!(
            meta["sha256"] == digest(&bytes) && meta["size"] == bytes.len(),
            "original failed integrity check"
        );
        Ok((meta, bytes))
    }
}

impl Change<'_> {
    pub fn describe_delivery(&self, receipt: &Value) -> Result<()> {
        ensure!(receipt["revision"]==self.revision && self.db.execute("UPDATE deliveries SET receipt=? WHERE recording=? AND source=? AND key=? AND json_extract(receipt,'$.revision')=?",params![receipt,receipt["recording"].as_str(),receipt["source"].as_str(),receipt["delivery"].as_str(),self.revision])?==1,"unknown delivery");
        Ok(())
    }

    pub fn retain(
        &self,
        recording: &str,
        source: &str,
        format: &str,
        bytes: &[u8],
    ) -> Result<Value> {
        ensure!(bytes.len() <= MAX_BYTES, "original exceeds retention limit");
        let artifact = id();
        let meta = json!({"id":artifact,"source":source,"format":format,"size":bytes.len(),"sha256":digest(bytes),"revision":self.revision});
        self.db.execute(
            "INSERT INTO originals VALUES(?,?,?,?,?)",
            params![artifact, recording, self.seq, meta, bytes],
        )?;
        Ok(meta)
    }

    pub fn retain_missing(
        &self,
        recording: &str,
        source: &str,
        format: &str,
        prior: &Value,
    ) -> Result<Value> {
        ensure!(
            prior["removed_at"].is_string()
                && prior["sha256"]
                    .as_str()
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                && prior["size"]
                    .as_u64()
                    .is_some_and(|n| n <= MAX_BYTES as u64),
            "invalid removed original"
        );
        let artifact = id();
        let meta = json!({"id":artifact,"source":source,"format":format,"size":prior["size"],"sha256":prior["sha256"],"revision":self.revision,"removed_at":self.revision});
        self.db.execute(
            "INSERT INTO originals VALUES(?,?,?,?,zeroblob(0))",
            params![artifact, recording, self.seq, meta],
        )?;
        Ok(meta)
    }

    pub fn record_interpretation(&self, recording: &str, metadata: &Value) -> Result<()> {
        let artifact = metadata["id"].as_str().context("original id required")?;
        let mut published: Value = self
            .db
            .query_row(
                "SELECT metadata FROM originals WHERE recording=? AND id=? AND rev=?",
                params![recording, artifact, self.seq],
                |r| r.get(0),
            )
            .context("unpublished original required")?;
        for key in [
            "delivery",
            "interpretation",
            "reason",
            "tables",
            "required_event",
            "historical",
            "projected_rows",
        ] {
            if let Some(value) = metadata.get(key) {
                published[key] = value.clone();
            }
        }
        ensure!(
            self.db.execute(
                "UPDATE originals SET metadata=? WHERE recording=? AND id=? AND rev=?",
                params![published, recording, artifact, self.seq]
            )? == 1,
            "original metadata unavailable"
        );
        Ok(())
    }
    /// Preserve an admitted original even when its decoded projection fails
    /// validation or exceeds the remaining space. Never expose a row prefix.
    pub fn interpret(
        &self,
        recording: &str,
        source: &str,
        artifact: &str,
        rows: &[Value],
    ) -> Result<Value> {
        self.db.execute_batch("SAVEPOINT interpreting")?;
        let result = self
            .publish(recording, source, recording, &id(), rows, Some(artifact))
            .and_then(|receipt| {
                check_quota(self.db)?;
                Ok(receipt)
            });
        if result.is_err() {
            self.db.execute_batch("ROLLBACK TO interpreting")?;
        }
        self.db.execute_batch("RELEASE interpreting")?;
        result
    }

    pub fn publish(
        &self,
        recording: &str,
        source: &str,
        generation: &str,
        delivery: &str,
        rows: &[Value],
        artifact: Option<&str>,
    ) -> Result<Value> {
        self.publish_batch(
            recording,
            source,
            generation,
            delivery,
            rows,
            Provenance {
                artifact,
                imported: None,
            },
        )
    }

    pub fn publish_portable(
        &self,
        recording: &str,
        source: &str,
        history: &Value,
        row: &Value,
        artifact: Option<&str>,
        mut origin: Value,
    ) -> Result<Value> {
        let (generation, project, first) = restored_writer(source, history, row, &origin)?;
        // Each restored row gets a local receipt. Preserve the historical
        // batch for overlap checks, even through a second export.
        let delivery = first["_delivery"].clone();
        let local = (project == self.project).then(|| first["_origin"].clone());
        origin["reported_delivery"] = delivery;
        if let Some(key) = local.filter(Value::is_string) {
            origin["possible_local_origin"] = key;
        }
        self.publish_batch(
            recording,
            source,
            &generation,
            &id(),
            std::slice::from_ref(row),
            Provenance {
                artifact,
                imported: Some(&origin),
            },
        )
    }

    fn publish_batch(
        &self,
        recording: &str,
        source: &str,
        generation: &str,
        delivery: &str,
        rows: &[Value],
        provenance: Provenance<'_>,
    ) -> Result<Value> {
        let Provenance { artifact, imported } = provenance;
        key(source)?;
        key(delivery)?;
        key(generation)?;
        let fp = digest(&serde_json::to_vec(&(generation, rows, artifact))?);
        let prior=self.db.query_row("SELECT fingerprint,receipt FROM deliveries WHERE recording=? AND source=? AND key=?",params![recording,source,delivery],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Value>(1)?))).optional()?;
        if let Some((hash, receipt)) = prior {
            ensure!(hash == fp, "conflicting delivery");
            return Ok(receipt);
        }
        ensure!(
            imported.is_some() || !generation.starts_with(IMPORTED),
            "generation reserved for imported evidence"
        );
        let item = self.get(recording)?;
        ensure!(
            item["kind"] == "recording" && item["status"] == "active",
            "recording closed"
        );
        ensure!(rows.len() <= 500_000, "delivery too large");
        let mut stmt = self
            .db
            .prepare_cached("INSERT INTO observations(recording,rev,body) VALUES(?,?,?)")?;
        let mut bytes = 0;
        for (i, body) in rows.iter().enumerate() {
            let mut row = body.clone();
            let obj = row.as_object().context("expected observation object")?;
            ensure!(
                !obj.keys().any(|s| s.starts_with('_')),
                "reserved observation metadata"
            );
            if let Some(origin) = imported {
                row["_portable_origin"] = origin.clone();
            }
            row["_row"] = json!(id());
            row["_recording"] = json!(recording);
            row["_revision"] = json!(self.revision);
            row["_source"] = json!(source);
            row["_generation"] = json!(generation);
            row["_delivery"] = json!(delivery);
            row["_index"] = json!(i);
            if let Some(a) = artifact {
                row["_artifact"] = json!(a);
            }
            if let Some(origin) = event_origin(source, generation, &row)? {
                row["_origin"] = Value::String(origin);
            }
            let encoded = serde_json::to_string(&row)?;
            bytes += encoded.len();
            ensure!(bytes <= MAX_BYTES * 2, "delivery exceeds admission limit");
            stmt.execute(params![recording, self.seq, encoded])?;
        }
        let receipt = json!({"recording":recording,"source":source,"delivery":delivery,"revision":self.revision,"rows":rows.len()});
        self.db.execute(
            "INSERT INTO deliveries VALUES(?,?,?,?,?)",
            params![recording, source, delivery, fp, receipt],
        )?;
        Ok(receipt)
    }
}

impl View<'_> {
    /// Summarize committed positions without decoding whole profiles or
    /// requiring a bounded analysis query during ownership recovery.
    pub fn cutoffs(&self, recording: &str) -> Result<std::collections::BTreeMap<String, Value>> {
        let mut q = self.db.prepare(
            "SELECT d.source,count(*),sum(json_extract(d.receipt,'$.rows')),max(r.seq),r.token
            FROM deliveries d JOIN revisions r ON r.token=json_extract(d.receipt,'$.revision')
            WHERE d.recording=? AND r.seq<=? GROUP BY d.source",
        )?;
        Ok(q.query_map(params![recording,self.seq],|r|{
            Ok((r.get::<_,String>(0)?,json!({"deliveries":r.get::<_,i64>(1)?,"rows":r.get::<_,i64>(2)?,"revision":r.get::<_,String>(4)?})))
        })?.collect::<rusqlite::Result<_>>()?)
    }
}
