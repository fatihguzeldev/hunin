//! a local file is a repeatable producer. validate one immutable snapshot
//! before allocating a run, then use normal, independently durable deliveries.
use super::super::{Result, Server, State, state::fingerprint};
use crate::{capacity::check_space, publication::publish, scratch::Scratch};
use hunin_core::{
    control::{Controller, Investigation, NewRun, RunIntent},
    project::{Project, ProjectBinding},
    records::{CustomSchemas, MAX_BATCH_BYTES, MAX_BATCH_RECORDS, MAX_RECORD_BYTES},
};
use hunin_runtimes::Export;
use serde::de::{Error as _, SeqAccess, Visitor};
use serde_json::{Value, json, value::RawValue};
use std::{
    cell::Cell,
    collections::BTreeMap,
    fmt,
    io::{self, BufReader, Read},
    path::Path,
};

struct Input<'a> {
    file: BufReader<Export>,
    left: &'a Cell<usize>,
}
impl Read for Input<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.left.get().min(b.len());
        if n == 0 {
            return Err(io::Error::other("custom record exceeds input budget"));
        }
        let n = self.file.read(&mut b[..n])?;
        self.left.set(self.left.get() - n);
        Ok(n)
    }
}

struct Stage<'a> {
    project: &'a Project,
    scratch: &'a Scratch,
    schemas: &'a CustomSchemas,
    counts: BTreeMap<String, usize>,
    left: &'a Cell<usize>,
}
impl Stage<'_> {
    fn row(&mut self, index: usize, raw: &str) -> Result<()> {
        if index.is_multiple_of(MAX_BATCH_RECORDS) {
            check_space(self.project.directory())?;
        }
        // use the same strict decoder and allowed fields as atomic imports.
        let decoded = super::decode::decode(format!("[{raw}]").as_bytes())?;
        let row = &decoded[0];
        for key in [&row.id, &row.subject] {
            if key.is_empty() || key.len() > 256 || key.chars().any(char::is_control) {
                return Err("invalid record id or subject".into());
            }
        }
        let schema = self
            .schemas
            .get(&row.schema)
            .ok_or("undeclared custom schema")?;
        let n = self.counts.entry(row.schema.clone()).or_default();
        schema.validate(&row.schema, *n, &row.payload)?;
        *n += 1;
        if !schema.many() && *n > 1 {
            return Err("repeated singleton schema".into());
        }
        let size = row.encoded_len()?;
        self.scratch
            .db
            .prepare_cached("insert into input values(?,?,?)")?
            .execute((&row.id, raw, size))?;
        Ok(())
    }
}
impl<'de> Visitor<'de> for &mut Stage<'_> {
    type Value = usize;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("array of hunin records")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<usize, A::Error> {
        let mut count = 0;
        while let Some(raw) = seq.next_element::<Box<RawValue>>()? {
            self.row(count, raw.get())
                .map_err(|e| A::Error::custom(format!("record {count}: {e}")))?;
            count += 1;
            self.left.set(MAX_RECORD_BYTES);
        }
        Ok(count)
    }
}

impl Server {
    // the close may commit before its host acknowledgement. a prepared close
    // alone does not prove completion and must never skip a partial delivery.
    pub(in crate::sidecar) fn closed_import(
        &self,
        state: &State,
        binding: &ProjectBinding,
        key: &str,
    ) -> Result<Option<Value>> {
        let Some(proof) = state.get("closing", key)? else {
            return Ok(None);
        };
        let Some(host) = state.digest("import_file", key)? else {
            return Ok(None);
        };
        if proof["host"] != host {
            return Ok(None);
        }
        let project = self.reader(binding)?;
        let controller = Controller::new(project.clone());
        let digest = serde_json::from_value(proof["submission"].clone())?;
        let Some(request) = controller.matching_submission(key, &digest)? else {
            return Ok(None);
        };
        let status = project.source(&request.run, "import")?.status()?;
        let (true, Some(view), Some(outcome)) = (status.closed, status.cutoff, status.outcome)
        else {
            return Ok(None);
        };
        if proof["close"] != fingerprint(&outcome) || request.action != "create_run" {
            return Ok(None);
        }
        Ok(Some(
            json!({"status":"committed","project":binding,"view":view,"receipt":proof["receipt"]}),
        ))
    }

    pub fn import_file(
        &self,
        binding: &ProjectBinding,
        key: &str,
        path: &Path,
        schema_path: &Path,
        investigation: Option<String>,
        read_schemas: impl FnOnce(&Path) -> Result<Value>,
    ) -> Result<Value> {
        if !hunin_core::control::is_sidecar_request_id(key) {
            return Err("invalid request id".into());
        }
        let project = self.reader(binding)?;
        let publisher = self.config.publisher.as_deref().unwrap_or("local");
        let root = &self.config.data_root;
        let mut frozen = json!({
            "request_id":key, "schema_path":std::path::absolute(schema_path)?, "path":std::path::absolute(path)?,
            "investigation":investigation, "producer":publisher,
        });
        if let Some(state) = State::reader(root, Some(binding))?
            && let Some(prior) = state.replay_input("import_file", &mut frozen)?
            && let Some(prior) = if prior["status"] == "committed" {
                Some(prior)
            } else {
                self.closed_import(&state, binding, key)?
            }
        {
            // no scratch space, decoding or deliveries on a completed retry.
            // a supplied replacement must still agree with the original bytes.
            if schema_path == Path::new("-") || schema_path.try_exists()? {
                let schemas = CustomSchemas::parse(&read_schemas(schema_path)?)?;
                if frozen["signature"]["schemas_sha256"] != fingerprint(&schemas.declarations()) {
                    return Err("conflict: import schemas changed".into());
                }
            }
            if path.try_exists()? {
                let mut file = Export::new(hunin_runtimes::open_regular(path)?);
                io::copy(&mut file, &mut io::sink())?;
                let (_, digest) = file.finish()?;
                if frozen["signature"]["sha256"] != digest {
                    return Err("conflict: import inputs changed".into());
                }
            }
            return Ok(prior);
        }
        let schemas = CustomSchemas::parse(&read_schemas(schema_path)?)?;
        check_space(project.directory())?;
        let scratch = Scratch::open(&project)?;
        scratch.db.execute_batch(include_str!("input.sql"))?;
        let left = Cell::new(MAX_RECORD_BYTES);
        let mut stage = Stage {
            project: &project,
            scratch: &scratch,
            schemas: &schemas,
            counts: BTreeMap::new(),
            left: &left,
        };
        let file = hunin_runtimes::open_regular(path)?;
        let expected = file.metadata()?.len();
        let mut input = Input {
            file: BufReader::new(Export::new(file)),
            left: &left,
        };
        let mut de = serde_json::Deserializer::from_reader(&mut input);
        let count = serde::Deserializer::deserialize_seq(&mut de, &mut stage)?;
        de.end()?;
        let (bytes, sha256) = input.file.into_inner().finish()?;
        if bytes != expected {
            return Err("file size changed during import".into());
        }
        let mut statuses = json!({});
        for (name, schema) in schemas.iter() {
            let n = stage.counts.get(name).copied().unwrap_or(0);
            if n == 0 && !schema.many() {
                return Err(format!("missing singleton {name}").into());
            }
            statuses[name] = json!({"retained":n,"dropped":0,"complete":true});
        }
        let declarations = schemas.declarations();
        let signature = json!({
            "parser": super::parser(), "bytes": bytes, "records": count,
            "sha256": sha256, "schemas_sha256":fingerprint(&declarations)
        });
        frozen["signature"] = signature.clone();
        let writer = self.writer(binding)?;
        let project = writer.project();
        let mut state = State::writer(root, Some(binding))?;
        if let Some(prior) = state.reserve("import_file", &frozen)?
            && prior["status"] == "committed"
        {
            return Ok(prior);
        }
        let investigation = match investigation {
            Some(id) => Investigation::Existing(project.reference(&id)),
            None => Investigation::New {
                name: "Record import".into(),
                metadata: json!({}),
            },
        };
        let intent = RunIntent::Create {
            run: NewRun {
                investigation,
                label: Some(super::FORMAT.into()),
                conditions: signature.clone(),
            },
        };
        let digest = intent.digest()?;
        let run = Controller::new(project.clone())
            .submit_known(key, intent)?
            .outcome
            .run;
        let send = |action: &str, details: Value| -> Result<Value> {
            let mut request = json!({"run":run.id,"source":"import","action":action});
            request["details"] = details;
            Ok(publish(project, &request, publisher)?)
        };
        send(
            "source",
            json!({"role":"file","interpretation":super::FORMAT,"schemas":declarations,"metadata":signature}),
        )?;
        let source = project.source(&run, "import")?;
        if !source.status()?.ready {
            send(
                "ready",
                json!({"coverage":{"boundary":"validated file","population":"all supplied records"}}),
            )?;
        }
        let mut statement = scratch
            .db
            .prepare("select body,bytes from input order by rowid")?;
        let mut rows = statement.query([])?;
        let mut batch = Vec::new();
        let mut bytes = 0;
        let mut deliveries = 0;
        let mut flush = |batch: &mut Vec<Value>| -> Result<()> {
            if !batch.is_empty() {
                check_space(project.directory())?;
                let mut details = json!({"delivery":format!("rows-{deliveries}")});
                details["records"] = Value::Array(std::mem::take(batch));
                send("deliver", details)?;
                deliveries += 1;
            }
            Ok(())
        };
        while let Some(row) = rows.next()? {
            let size = row.get::<_, usize>(1)?;
            if batch.len() == MAX_BATCH_RECORDS || bytes + size > MAX_BATCH_BYTES {
                flush(&mut batch)?;
                bytes = 0;
            }
            batch.push(serde_json::from_str(&row.get::<_, String>(0)?)?);
            bytes += size;
        }
        flush(&mut batch)?;
        let receipt = json!({"request_id":key,"run":run.id,"source":"import","records":count,"deliveries":deliveries,"input":signature});
        let outcome = json!({"outcome":"complete","schemas":statuses});
        state.put(
            "closing",
            key,
            &json!({
                "host":state.digest("import_file", key)?, "submission":digest,
                "close":fingerprint(&outcome), "receipt":receipt,
            }),
        )?;
        let close = send("close", outcome)?;
        let reply = json!({"status":"committed","project":binding,"view":close["revision"],"receipt":receipt});
        Ok(state.acknowledge(key, reply))
    }
}

#[test]
fn lost_acknowledgement_replays_deliveries_against_the_closed_source() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("data");
    let binding = Project::create(&root, "demo").unwrap().binding();
    let config = dir.path().join("host.json");
    std::fs::write(&config, json!({"data_root":root}).to_string()).unwrap();
    let server = Server::new(Some(config), Default::default()).unwrap();
    let key = Project::new_id().unwrap();
    let path = dir.path().join("data.json");
    let rows = (0..258)
        .map(|id| json!({"id":id.to_string(),"schema":"hits","subject":"demo","payload":{"n":id}}))
        .collect();
    std::fs::write(&path, Value::Array(rows).to_string()).unwrap();
    let schemas = dir.path().join("schemas.json");
    std::fs::write(
        &schemas,
        json!({"hits":{"$many":{"n":"unsigned"}}}).to_string(),
    )
    .unwrap();
    let submit = || {
        server.import_file(&binding, &key, &path, &schemas, None, |path| {
            Ok(serde_json::from_slice(&std::fs::read(path)?)?)
        })
    };
    let import = || submit().unwrap();
    let reply = import();
    assert_eq!(reply["receipt"]["deliveries"], 2);
    let state = State::writer(&root, Some(&binding)).unwrap();
    state
        .record(
            &key,
            &json!({"status":"uncertain","receipt":{"request_id":key,"kind":"import_file"}}),
        )
        .unwrap();
    let moved = dir.path().join("moved.json");
    std::fs::rename(&path, &moved).unwrap();
    assert_eq!(import(), reply);
    assert_eq!(
        server.request(
            "open",
            json!({"project":binding,"lookup":{"request_id":key}})
        ),
        reply
    );
    state.remove("closing", &key).unwrap();
    assert!(submit().is_err());
    std::fs::rename(moved, &path).unwrap();
    assert_eq!(import(), reply);
    assert_eq!(
        server.reader(&binding).unwrap().revision().unwrap(),
        reply["view"]
    );
}
