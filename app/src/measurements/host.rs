use super::{condition_key, condition_value, finish_launch, name, text, validate};
use crate::{
    CapturePlan, Error,
    capture::{Backend, check_cancelled, prepare_capture},
    direct::NativeCommand,
    knowledge::artifact::artifact_bytes,
    probe::{Collector, ProbePlan},
};
use hunin_core::{
    control::{
        Controller, Investigation, NewRun, RequestOutcome, RunIntent, RunRequest, Submission,
    },
    knowledge::Store,
    project::{Error as CoreError, Project, ProjectBinding},
    records::{FieldType, Record, RecordSchema, SourceDefinition},
};
use hunin_runtimes::{RuntimeKind, sdk::Runtime};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool, mpsc},
    thread,
    time::{Duration, Instant, SystemTime},
};
type Result<T> = std::result::Result<T, Error>;

const IMPORT_TIMEOUT: Duration = Duration::from_secs(60);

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

#[derive(Clone)]
pub enum Plan {
    Probe(ProbePlan),
    Capture {
        runtime: RuntimeKind,
        executable: PathBuf,
        workload: PathBuf,
        xdebug_extension: Option<PathBuf>,
    },
    Native(NativeCommand),
    Import(Decoder),
}

/// Host configuration only. The host must keep these roots immutable and
/// enforce the approved effects for the entire lifetime of the borrowed grant.
/// A hash check alone is not an execution boundary.
#[derive(Clone)]
pub struct Grant {
    pub plan: Plan,
    /// The single primary output of the selected driver. A new role in a
    /// definition cannot implicitly select a different source.
    pub source_role: String,
    pub protected_roots: Vec<PathBuf>,
    pub inputs: BTreeMap<String, PathBuf>,
    pub conditions: BTreeMap<String, Value>,
    pub effects: String,
}

#[derive(Serialize)]
pub struct Invocation {
    pub definition: Value,
    pub case: String,
    pub binding_revision: String,
    pub investigation: Investigation,
    pub artifact: Option<Value>,
}

#[derive(Clone)]
pub struct Binding {
    project: ProjectBinding,
    host: String,
    entry: Value,
    case: String,
    grant: Grant,
    pinned: BTreeMap<String, (PathBuf, String)>,
    descriptor: Value,
}

fn ensure(test: bool, reason: &'static str) -> Result<()> {
    if !test {
        return Err(Error::Invalid(reason));
    }
    Ok(())
}

fn fingerprint(value: &Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}

fn metadata(path: &Path, roots: &[PathBuf]) -> Result<PathBuf> {
    let resolved = path.canonicalize()?;
    ensure(
        path.is_absolute() && roots.iter().any(|r| resolved.starts_with(r)) && resolved.is_file(),
        "outside protected files",
    )?;
    Ok(resolved)
}

fn schemas(plan: &Plan, driver: &Value) -> Result<Vec<RecordSchema>> {
    let kind = &driver["kind"];
    match plan {
        Plan::Probe(plan) => {
            ensure(
                kind == "probe" || (kind == "capture" && plan.browser.is_some()),
                "probe driver",
            )?;
            let mode = plan.select(
                if kind == "capture" {
                    None
                } else {
                    Some(serde_json::from_value(driver["collector"].clone())?)
                },
                driver["function"].as_str(),
            )?;
            ensure(
                plan.runtime != Runtime::Executable || plan.executable == plan.workload,
                "compiled workload",
            )?;
            Ok(plan.schemas(mode, kind == "probe"))
        }
        Plan::Capture {
            runtime,
            xdebug_extension,
            ..
        } => {
            ensure(
                kind == "capture" && (*runtime == RuntimeKind::PHP) == xdebug_extension.is_some(),
                "capture driver",
            )?;
            Ok(runtime.schemas(false, false))
        }
        Plan::Native(plan) => {
            ensure(
                kind == "native"
                    && plan.timeout_ms > 0
                    && plan.directory.is_absolute()
                    && Instant::now()
                        .checked_add(Duration::from_millis(plan.timeout_ms))
                        .is_some(),
                "native driver",
            )?;
            Ok(hunin_platforms::native::Profile::schemas())
        }
        Plan::Import(decoder) => {
            ensure(
                kind == "import" && driver["sha256"] == decoder.sha256,
                "decoder identity",
            )?;
            Ok(decoder.schemas.clone())
        }
    }
}

fn contract(def: &Value, schemas: &[RecordSchema]) -> Result<Vec<RecordSchema>> {
    let mut selected = vec![];
    let quantities = def["quantities"].as_object().unwrap().values();
    let checks = def["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["mode"] == "record_equals");
    for q in quantities.chain(checks) {
        if q.get("version").is_none() {
            // The full declaration has already checked predicates, units and expectations.
            continue;
        }
        let mut matched = schemas
            .iter()
            .filter(|s| q["schema"] == s.name && q["version"] == s.version);
        let schema = matched
            .next()
            .ok_or(Error::Invalid("unsupported source schema"))?;
        ensure(matched.next().is_none(), "ambiguous schema")?;
        if !selected.contains(schema) {
            selected.push(schema.clone());
        }
        for (field, value) in q["where"].as_object().unwrap() {
            let spec = schema
                .fields
                .get(field)
                .ok_or(Error::Invalid("unknown predicate field"))?;
            ensure(
                spec.kind.supports_equality() && spec.kind.accepts(value),
                "invalid predicate",
            )?;
        }
        if let Some(field) = q["field"].as_str() {
            let spec = schema
                .fields
                .get(field)
                .ok_or(Error::Invalid("unknown result field"))?;
            if q.get("derive").is_some() {
                ensure(
                    matches!(
                        spec.kind,
                        FieldType::Signed | FieldType::Unsigned | FieldType::Float
                    ),
                    "non-numeric field",
                )?;
                let valid = match (&spec.unit, schema.name.as_str(), field) {
                    (Some(unit), _, _) => q["unit"] == *unit,
                    (None, "sdk.event", "value") => q["where"]["unit"] == q["unit"],
                    (None, "native.sample", "weight") => q["where"]["weight_unit"] == q["unit"],
                    _ => false,
                };
                ensure(valid, "unit unavailable or incompatible")?;
            }
        }
    }
    Ok(selected)
}

pub fn validate_probe_outputs(
    plan: &ProbePlan,
    collector: Collector,
    intent: &Value,
) -> Result<()> {
    let custom = super::custom_schemas(intent)?;
    let outputs = json!({"quantities":intent.get("quantities").cloned().unwrap_or(json!({})), "checks":intent.get("checks").cloned().unwrap_or(json!([]))});
    // A one-off can check the application result without declaring a metric.
    if intent.get("quantities").is_none() && custom.is_empty() {
        super::validate_checks(&outputs, &custom)?;
    } else {
        super::validate_outputs(&outputs, &custom)?;
    }
    for spec in outputs["quantities"]
        .as_object()
        .unwrap()
        .values()
        .chain(outputs["checks"].as_array().unwrap())
    {
        ensure(
            spec.get("source").is_none_or(|v| v == "probe"),
            "unbound source role",
        )?;
    }
    contract(&outputs, &plan.schemas(collector, true))?;
    Ok(())
}

impl Grant {
    fn files(&self) -> Result<(BTreeMap<String, PathBuf>, Value)> {
        let mut files = BTreeMap::new();
        let mut pin = |k: &str, p: &Path| {
            files.insert(k.to_string(), p.to_owned());
        };
        let plan = match &self.plan {
            Plan::Probe(plan) => {
                pin("runtime", &plan.executable);
                pin("driver", &plan.workload);
                if let Some(p) = &plan.xdebug_extension {
                    pin("xdebug", p);
                }
                if let Some(b) = &plan.browser {
                    pin("browser", &b.executable);
                    if let Some(p) = &b.driver {
                        pin("browser_driver", p);
                    }
                    if let Some(p) = &b.babel_node {
                        pin("babel", p);
                    }
                    for (i, p) in b.safari_scripts.iter().enumerate() {
                        pin(&format!("script{i}"), p);
                    }
                    if let Some(p) = &b.babel_root {
                        self.directory(p)?;
                    }
                }
                json!(plan)
            }
            Plan::Capture {
                runtime,
                executable,
                workload,
                xdebug_extension,
            } => {
                pin("runtime", executable);
                pin("driver", workload);
                if let Some(p) = xdebug_extension {
                    pin("xdebug", p);
                }
                json!({"runtime":format!("{runtime:?}")})
            }
            Plan::Native(plan) => {
                pin("driver", &plan.executable);
                self.directory(&plan.directory)?;
                #[cfg(windows)]
                if let Some(p) = &plan.pdb {
                    pin("pdb", p);
                }
                json!(plan)
            }
            Plan::Import(decoder) => json!({"sha256":decoder.sha256,"format":decoder.format}),
        };
        for (role, p) in &self.inputs {
            ensure(
                condition_key(role) && !files.contains_key(role),
                "input condition role",
            )?;
            files.insert(role.clone(), p.clone());
        }
        Ok((files, plan))
    }

    fn directory(&self, path: &Path) -> Result<()> {
        ensure(
            path.is_absolute()
                && path.canonicalize()? == path
                && path.is_dir()
                && self.protected_roots.iter().any(|r| path.starts_with(r)),
            "unprotected working directory",
        )
    }
}

impl Binding {
    pub fn approve(
        store: &Store,
        host: &str,
        definition: &Value,
        case: &str,
        mut grant: Grant,
    ) -> Result<Self> {
        store.authorize(definition)?;
        let entry = store.resolve(definition)?;
        let def = &entry["body"]["definition"];
        validate(def)?;
        ensure(
            name(host, 256)
                && entry["kind"] == "capability"
                && def["cases"].get(case).is_some()
                && name(&grant.effects, 4096),
            "host, case or effects",
        )?;
        let mut available = schemas(&grant.plan, &def["driver"])?;
        let custom = super::custom_schemas(def)?;
        if !custom.is_empty() {
            ensure(name(&grant.source_role, 256), "source role")?;
            match &grant.plan {
                Plan::Probe(plan) if def["driver"]["kind"] == "probe" => {
                    plan.validate_schemas(
                        serde_json::from_value(def["driver"]["collector"].clone())?,
                        &def["schemas"],
                    )?;
                }
                Plan::Import(_) => {
                    for (name, contract) in custom.iter() {
                        ensure(
                            available.iter().filter(|s| &s.name == name).count() == 1
                                && available.contains(&contract.projection(name)),
                            "decoder projection",
                        )?;
                    }
                    available.retain(|s| custom.get(&s.name).is_none());
                    SourceDefinition {
                        id: "import".into(),
                        target: None,
                        schemas: available.clone(),
                        clocks: vec![],
                        interpretation: "measurement.import".into(),
                        metadata: json!({}),
                    }
                    .with_custom_schemas(custom.clone())?;
                }
                _ => return Err(Error::Invalid("unsupported custom recorder")),
            }
        }
        let mut schemas = contract(def, &available)?;
        schemas.extend(custom.iter().map(|(name, c)| c.projection(name)));
        for root in &mut grant.protected_roots {
            ensure(root.is_absolute() && root.is_dir(), "approved root")?;
            *root = root.canonicalize()?;
        }
        if let Plan::Native(plan) = &mut grant.plan {
            ensure(plan.directory.is_absolute(), "absolute working directory")?;
            plan.directory = plan.directory.canonicalize()?;
        }
        let (files, plan) = grant.files()?;
        let mut pinned = BTreeMap::new();
        let mut verified = json!({});
        for (key, path) in files {
            let resolved = metadata(&path, &grant.protected_roots)?;
            let digest = crate::inputs::file_digest(&resolved)?;
            if condition_key(&key) {
                verified[&key] = json!({"sha256":digest});
            }
            pinned.insert(key, (resolved, digest));
        }
        let mut conditions = def["cases"][case]["expected"].clone();
        for (key, value) in &grant.conditions {
            ensure(
                condition_key(key)
                    && condition_value(value)
                    && conditions.get(key).is_none_or(|v| v == value),
                "invalid host condition",
            )?;
            conditions[key] = value.clone();
        }
        for (key, value) in verified.as_object().unwrap() {
            ensure(
                conditions.get(key).is_none_or(|v| v == value),
                "file identity differs from case",
            )?;
            conditions[key] = value.clone();
        }
        for variable in def["variables"].as_array().unwrap() {
            ensure(
                conditions.get(variable.as_str().unwrap()).is_some(),
                "unbound variable",
            )?;
        }
        let mut roles = json!({});
        if !custom.is_empty() {
            roles[&grant.source_role] = json!(if matches!(grant.plan, Plan::Probe(_)) {
                "collection"
            } else {
                "source"
            });
        }
        for q in def["quantities"]
            .as_object()
            .unwrap()
            .values()
            .chain(def["checks"].as_array().unwrap())
        {
            if let Some(source) = q["source"].as_str() {
                ensure(source == grant.source_role, "unbound source role")?;
                roles[source] = json!(match grant.plan {
                    Plan::Probe(_) | Plan::Capture { .. } => "collection",
                    _ => "source",
                });
            }
        }
        let timeout = match &grant.plan {
            Plan::Native(p) => p.timeout_ms,
            Plan::Import(_) => IMPORT_TIMEOUT.as_millis() as u64,
            _ => 60000,
        };
        let mut effects = json!({"boundary":grant.effects,"timeout_ms":timeout,"cost":"unknown","preparation":"verify protected inputs","writes":"project evidence and scratch","cleanup":"release scratch or retain pending recovery","interference":"collector and workload dependent"});
        if matches!(grant.plan, Plan::Native(_)) {
            effects["timeout_scope"] =
                json!("spawn through application exit, excluding profile export");
            effects["cleanup"] = json!(
                "reap main process, stop owned process group or job and collector, release scratch or report pending cleanup. descendants escaping the group are outside scope"
            );
        }
        if matches!(grant.plan, Plan::Import(_)) {
            effects["timeout_scope"] =
                json!("decode and validate up to 256 records and 1 MiB. timeout discards output");
            effects["cleanup"] = json!(
                "wait for the trusted in-process decoder to return. cancellation and timeout cannot forcibly stop the callback"
            );
            effects["writes"] = json!("project evidence");
        }
        let mut frozen = json!({"plan":plan,"files":pinned,"effects":effects,"conditions":conditions,"schemas":schemas});
        if !custom.is_empty() {
            frozen["custom_schemas"] = custom.declarations();
            frozen["roles"] = roles.clone();
        }
        let digest = fingerprint(&frozen)?;
        let mut descriptor = json!({"version":1,"operation":def["operation"],"host":host,"driver":def["driver"],"binding_revision":Project::new_id()?,"plan_sha256":digest,"roles":roles,"schemas":schemas,"conditions":conditions,"verified":verified,"effects":effects,"checks":def["checks"],"case":case});
        if !custom.is_empty() {
            descriptor["custom_schemas"] = custom.declarations();
        }
        Ok(Self {
            project: store.project().binding(),
            host: host.to_owned(),
            entry,
            case: case.to_owned(),
            grant,
            pinned,
            descriptor,
        })
    }

    pub fn plan_sha256(&self) -> &str {
        self.descriptor["plan_sha256"].as_str().unwrap()
    }

    /// Restore only from the host's own durable approval for this exact case and plan.
    pub fn restore_revision(mut self, revision: &str, plan_sha256: &str) -> Result<Self> {
        ensure(
            name(revision, 256) && self.plan_sha256() == plan_sha256,
            "stale binding",
        )?;
        self.descriptor["binding_revision"] = json!(revision);
        Ok(self)
    }

    pub fn revision(&self) -> &str {
        self.descriptor["binding_revision"].as_str().unwrap()
    }

    fn verify(&self) -> Result<()> {
        for (role, path) in self.grant.files()?.0 {
            let resolved = metadata(&path, &self.grant.protected_roots)?;
            let (approved, digest) = &self.pinned[&role];
            ensure(
                approved == &resolved && *digest == crate::inputs::file_digest(&resolved)?,
                "stale file identity",
            )?;
        }
        Ok(())
    }
}

/// A borrowed grant is limited to one host, selected project and permitted plans.
/// Revoking execution removes bindings from this slice. It never removes history.
pub struct Host<'a> {
    pub store: &'a Store,
    pub project: &'a ProjectBinding,
    pub name: &'a str,
    pub execute: bool,
    /// Only this exact input is approved for a new decoder invocation.
    pub artifact: Option<&'a Value>,
    pub bindings: &'a [Binding],
}

impl Host<'_> {
    fn check(&self) -> Result<()> {
        if &self.store.project().binding() != self.project {
            return Err(CoreError::ForeignProject.into());
        }
        Ok(())
    }

    fn binding(&self, definition: &Value, case: &str) -> Result<&Binding> {
        self.store.authorize(definition)?;
        let entry = self.store.resolve(definition)?;
        let driver = &entry["body"]["definition"]["driver"];
        let mut choices = self.bindings.iter().filter(|b| {
            b.host == self.name
                && &b.project == self.project
                && b.case == case
                && b.descriptor["driver"]["name"] == driver["name"]
                && b.descriptor["driver"]["kind"] == driver["kind"]
                && b.descriptor["driver"]["version"] == driver["version"]
        });
        let b = choices.next().ok_or(Error::Invalid("missing"))?;
        ensure(choices.next().is_none(), "ambiguous")?;
        ensure(
            definition["kind"] == "entry"
                && entry["entry_id"] == b.entry["entry_id"]
                && b.descriptor["driver"] == *driver,
            "incompatible",
        )?;
        let head = self.store.head(
            text(&entry["body"]["definition"], "key", 256)?,
            self.store.project().revision()?,
        )?;
        ensure(
            head.is_some_and(|v| v["entry_id"] == entry["entry_id"]),
            "retired",
        )?;
        Ok(b)
    }

    pub fn discover(&self, definition: &Value, case: &str, check_files: bool) -> Result<Value> {
        self.check()?;
        self.store.authorize(definition)?;
        let entry = self.store.resolve(definition)?;
        ensure(
            entry["kind"] == "capability"
                && entry["body"]["definition"]["cases"].get(case).is_some(),
            "unknown case",
        )?;
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let mut response = json!({"access":self.execute,"host":self.name,"observed_ms":now,"readiness":"unchecked"});
        if self.execute {
            match self.binding(definition, case) {
                Ok(b) => {
                    response["binding"] = json!("bound");
                    response["binding_revision"] = json!(b.revision());
                    response["effects"] = b.descriptor["effects"].clone();
                    if check_files {
                        response["readiness"] = json!(match b.verify() {
                            Ok(()) => "verified",
                            Err(Error::Io(_)) => "unavailable",
                            Err(_) => "stale",
                        });
                    }
                }
                Err(Error::Invalid(reason)) => response["binding"] = json!(reason),
                Err(error) => return Err(error),
            }
        }
        self.store.authorize(definition)?;
        Ok(response)
    }

    pub fn invoke(&self, id: &str, request: &Invocation) -> Result<RequestOutcome> {
        let output = self.run(id, request, None)?;
        self.store
            .authorize(&json!({"kind":"run","id":output.run.id}))?;
        Ok(output)
    }

    pub(super) fn run(
        &self,
        id: &str,
        request: &Invocation,
        owner: Option<&super::owner::Background>,
    ) -> Result<RequestOutcome> {
        self.check()?;
        let project = self.store.project();
        let key = json!({"kind":"request","id":id});
        self.store.authorize(&key)?;
        self.store.authorize(&request.definition)?;
        if let Some(artifact) = &request.artifact {
            self.store.authorize(artifact)?;
        }
        if let Investigation::Existing(home) = &request.investigation {
            self.store
                .authorize(&json!({"kind":"investigation","id":home.id}))?;
        }
        let controller = Controller::new(project.clone());
        let replay = || -> Result<Option<RequestOutcome>> {
            match controller.lookup_request(id) {
                Ok(prior)
                    if prior.arguments["measurement"]["intent"] == json!(request)
                        && prior.arguments["measurement"]["background"] == owner.is_some() =>
                {
                    self.store
                        .authorize(&json!({"kind":"run","id":prior.run.id}))?;
                    Ok(Some(prior))
                }
                Ok(_) => Err(CoreError::Conflict("different measurement intent".into()).into()),
                Err(CoreError::NotFound(_)) => Ok(None),
                Err(e) => Err(e.into()),
            }
        };
        if let Some(prior) = replay()? {
            return Ok(prior);
        }
        let prepare = || -> Result<_> {
            ensure(self.execute, "execution denied")?;
            let b = self.binding(&request.definition, &request.case)?;
            ensure(b.revision() == request.binding_revision, "stale binding")?;
            b.verify()?;
            let input = match (&b.grant.plan, &request.artifact) {
                (Plan::Import(decoder), Some(reference)) => {
                    ensure(self.artifact == Some(reference), "unauthorized artifact")?;
                    self.store.authorize(reference)?;
                    let body = self.store.resolve(reference)?;
                    ensure(body["body"]["format"] == decoder.format, "artifact format")?;
                    Some((
                        artifact_bytes(self.store, reference)?,
                        body["body"]["mode"] == "retained",
                    ))
                }
                (Plan::Import(_), None) | (_, Some(_)) => {
                    return Err(Error::Invalid("import requires exactly one artifact"));
                }
                _ => None,
            };
            Ok((b, input))
        };
        let (b, input) = match prepare() {
            Ok(v) => v,
            Err(e) => return replay()?.ok_or(e),
        };
        let mut arguments = b.arguments(request);
        arguments["measurement"]["background"] = json!(owner.is_some());
        let conditions = arguments["measurement"]["conditions"].clone();
        self.store.authorize(&key)?;
        let submission = controller.submit(RunRequest {
            project: self.project.clone(),
            request_id: Some(id.into()),
            intent: RunIntent::Capture {
                run: NewRun {
                    investigation: request.investigation.clone(),
                    label: Some(request.case.clone()),
                    conditions,
                },
                arguments,
            },
        })?;
        let Submission::Accepted(accepted) = submission else {
            unreachable!("request supplied")
        };
        if !accepted.newly_accepted {
            return Ok(accepted.outcome);
        }
        let run_ref = json!({"kind":"run","id":accepted.outcome.run.id});
        let authorized = self.store.authorize(&run_ref);
        let stop = owner
            .filter(|_| authorized.is_ok())
            .map(|owner| owner.accept(&accepted.outcome));
        let dispatched = controller.dispatch(&accepted.outcome.request)?;
        if authorized.is_err()
            || self.store.authorize(&key).is_err()
            || request
                .artifact
                .as_ref()
                .is_some_and(|r| self.store.authorize(r).is_err())
            || b.verify().is_err()
        {
            return finish_launch(
                &controller,
                &dispatched,
                false,
                json!({"reason":"binding changed before execution","collection_complete":false,"cleanup_pending":false}),
            );
        }
        if controller.lookup(&dispatched.request)?.state != "dispatched" {
            return finish_launch(
                &controller,
                &dispatched,
                false,
                json!({"reason":"launch fenced before execution","collection_complete":false,"cleanup_pending":false}),
            );
        }
        match &b.grant.plan {
            Plan::Probe(plan) => {
                let driver = &b.descriptor["driver"];
                let mode = if driver["kind"] == "capture" {
                    Collector::Browser
                } else {
                    serde_json::from_value(driver["collector"].clone())?
                };
                plan.execute(
                    project,
                    &controller,
                    &dispatched,
                    stop,
                    mode,
                    driver["function"].as_str(),
                )
            }
            Plan::Native(plan) => plan.execute(project, &controller, &dispatched, stop, |_| {}),
            Plan::Capture {
                runtime,
                executable,
                workload,
                xdebug_extension,
            } => {
                let plan = CapturePlan {
                    request: dispatched.request.clone(),
                    run: dispatched.run.clone(),
                    runtime: runtime.to_owned(),
                    executable: executable.clone(),
                    workload: workload.clone(),
                    conditions: json!({}),
                    environment: Default::default(),
                    read_paths: vec![],
                    write_paths: vec![],
                    xdebug_extension: xdebug_extension.clone(),
                };
                let mut paths = vec![
                    ("executable", executable.clone()),
                    ("workload", workload.clone()),
                ];
                if let Some(p) = xdebug_extension {
                    paths.push(("xdebug", p.clone()));
                }
                let mut capture = prepare_capture(
                    project.clone(),
                    &controller,
                    &dispatched,
                    stop,
                    paths,
                    |area| Backend::runtime(&plan, area, None, None),
                )?;
                capture.release()?;
                Ok(capture.finish(Duration::from_secs(60))?.request)
            }
            Plan::Import(decoder) => decoder.import(
                project,
                &controller,
                &dispatched,
                input.unwrap(),
                &stop,
                IMPORT_TIMEOUT,
            ),
        }
    }
}

impl Binding {
    fn arguments(&self, request: &Invocation) -> Value {
        let mut measurement = self.descriptor.clone();
        measurement["intent"] = json!(request);
        measurement["definition"] = request.definition.clone();
        let facts:Vec<Value>=measurement["conditions"].as_object().unwrap().iter().map(|(key,value)|{
            let mut fact=json!({"key":key,"value":value,"basis":"declared","source":{"declaration":true}});
            if measurement["verified"].get(key).is_some(){
                fact["basis"]=json!("observed");
                fact["source"]=json!({"method":"file-sha256/1","role":key});
            }
            fact
        }).collect();
        measurement["preparation"] = json!({"subject":{"kind":"operation","key":measurement["operation"]},"case":request.case,"definition":request.definition,"point":"preparation","facts":facts,"missing":[]});
        let mut args = match &self.grant.plan {
            Plan::Probe(probe) => {
                json!({"sdk":1,"plan":{"runtime":probe.runtime,"profile":probe.profile},"collector":measurement["driver"]["collector"],"function":measurement["driver"]["function"]})
            }
            Plan::Native(plan) => json!({"native_command":1,"language":plan.language}),
            Plan::Capture { runtime, .. } => json!({"runtime":format!("{runtime:?}")}),
            Plan::Import(_) => json!({"import":1}),
        };
        args["input"] = json!(request.case);
        args["selectors"] = self.entry["selectors"].clone();
        args["measurement"] = measurement;
        args
    }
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
mod tests {
    use super::*;
    use hunin_core::control::{Action, RequestId};
    use std::sync::atomic::Ordering;

    #[test]
    fn overdue_decoder_stays_owned_until_return_and_never_publishes() {
        static RELEASE: AtomicBool = AtomicBool::new(false);
        let decoder = Decoder {
            sha256: "0".repeat(64),
            format: "test".into(),
            schemas: vec![],
            decode: |_| {
                let until = Instant::now() + Duration::from_secs(10);
                while !RELEASE.load(Ordering::Acquire) {
                    assert!(Instant::now() < until);
                    thread::sleep(Duration::from_millis(5));
                }
                Ok(vec![])
            },
        };
        let dir = tempfile::tempdir().unwrap();
        let project = Project::create(dir.path(), "deadline").unwrap();
        let owner = Controller::new(project.clone());
        let reader = Controller::new(Project::open_bound(dir.path(), &project.binding()).unwrap());
        let home = project
            .create_investigation("test", "decode", json!({}))
            .unwrap();
        let run = project.create_run(&home, "trial", json!({})).unwrap();
        let key = RequestId {
            project: project.id().into(),
            caller: "test".into(),
            id: "import".into(),
        };
        owner.accept(&key, &run, Action::Launch, json!({})).unwrap();
        let launch = owner.dispatch(&key).unwrap();
        thread::scope(|scope| {
            let task = scope.spawn(|| {
                decoder.import(
                    &project,
                    &owner,
                    &launch,
                    (vec![], true),
                    &None,
                    Duration::from_millis(30),
                )
            });
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                let state = reader.lookup(&key).unwrap();
                if state.state == "uncertain" {
                    assert_eq!(state.result.unwrap()["cleanup_pending"], true);
                    assert!(!task.is_finished());
                    break;
                }
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(5));
            }
            RELEASE.store(true, Ordering::Release);
            let out = task.join().unwrap().unwrap();
            assert_eq!(out.state, "reconciled");
            let report = out.result.unwrap();
            assert_eq!(report["cleanup_pending"], false);
            assert_eq!(report["reconciliation"]["timed_out"], true);
            assert!(
                project
                    .sources(&run, Default::default(), None)
                    .unwrap()
                    .items
                    .is_empty()
            );
        });
    }
}
