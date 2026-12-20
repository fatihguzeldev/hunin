use super::RuntimeCapturePlan;
use crate::Error;
use hunin_core::{
    execution::PreparedLaunch,
    project::TargetRef,
    records::{Record, SourceDefinition},
};
use hunin_platforms::{ProcessInstance, discover_processes, inspect_process};
use hunin_runtimes::{
    Extraction, Limits, PreparedRuntime, RuntimeKind,
    browser::{self, BrowserKind, BrowserStream, PreparedBrowser},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub struct BrowserCapturePlan {
    pub kind: BrowserKind,
    pub browser: PathBuf,
    pub node: PathBuf,
    pub driver: Option<PathBuf>,
    pub driver_script: Option<PathBuf>,
    pub workload: PathBuf,
    pub conditions: Value,
    pub environment: BTreeMap<String, String>,
    pub read_paths: Vec<PathBuf>,
    pub write_paths: Vec<PathBuf>,
    #[cfg(target_os = "macos")]
    pub safari_scripts: Vec<PathBuf>,
    #[cfg(target_os = "macos")]
    pub babel_root: Option<PathBuf>,
    #[cfg(target_os = "macos")]
    pub babel_node: Option<PathBuf>,
}

pub(crate) enum Backend {
    Runtime(PreparedRuntime),
    Probe(hunin_runtimes::sdk::Probe),
    Browser(PreparedBrowser),
    Native(Box<super::native::Native>),
}
pub(crate) struct Extracted {
    pub spill: Option<hunin_core::records::Spool>,
    pub records: Vec<Record>,
    pub custom: Option<hunin_runtimes::Result<hunin_runtimes::sdk::Delivery>>,
    pub capture_complete: bool,
    pub warnings: Vec<String>,
    pub metadata: Value,
    pub streams: Vec<BrowserStream>,
}

impl From<Extraction> for Extracted {
    fn from(collection: Extraction) -> Self {
        Self {
            spill: collection.spill,
            records: collection.records,
            custom: collection.custom,
            capture_complete: collection.capture_complete,
            warnings: collection.warnings,
            metadata: collection.metadata,
            streams: vec![],
        }
    }
}
impl Backend {
    pub fn project_runtime(
        project: &hunin_core::project::Project,
        plan: &RuntimeCapturePlan,
        area: &Path,
        stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Self, Error> {
        let mut runtime = if plan.runtime == RuntimeKind::PHP {
            hunin_runtimes::php::prepare(
                &plan.executable,
                plan.xdebug_extension.as_deref().ok_or(Error::Invalid(
                    "PHP capture requires its explicit Xdebug extension path",
                ))?,
                &plan.workload,
                area,
            )?
        } else {
            if plan.xdebug_extension.is_some() {
                return Err(Error::Invalid("Xdebug configuration only applies to PHP"));
            }
            hunin_runtimes::prepared::prepare_with_cache(
                plan.runtime,
                &plan.executable,
                &plan.workload,
                area,
                Some(&hunin_runtimes::prepared::BuildCache::for_project(project).with_stop(stop)),
            )?
        };
        runtime.configure(&plan.environment, &plan.read_paths, &plan.write_paths)?;
        if let Some((directory, arguments)) = &plan.python_script {
            runtime.launch.directory = directory.to_owned();
            runtime.launch.args.push("--script".into());
            runtime.launch.args.extend_from_slice(arguments);
        }
        runtime
            .launch
            .environment
            .insert("HUNIN_FINALIZE_GATE".into(), "1".into());
        Ok(Self::Runtime(runtime))
    }
    pub fn browser(
        plan: &BrowserCapturePlan,
        area: &Path,
        _stop: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Self, Error> {
        let mut browser = browser::prepare(
            plan.kind,
            &plan.browser,
            &plan.node,
            plan.driver.as_deref(),
            &plan.workload,
            area,
        )?;
        browser.configure(&plan.environment, &plan.read_paths, &plan.write_paths)?;
        if let Some(driver) = &plan.driver_script {
            browser.configure_driver(driver)?;
        }
        #[cfg(target_os = "macos")]
        if plan.kind == BrowserKind::Safari {
            let compiler = plan.babel_node.as_deref().ok_or(Error::Invalid(
                "Safari capture requires its explicit compiler Node executable",
            ))?;
            let babel = plan.babel_root.as_deref().ok_or(Error::Invalid(
                "Safari capture requires its explicit Babel root",
            ))?;
            if plan.safari_scripts.is_empty() {
                return Err(Error::Invalid(
                    "Safari capture requires an explicit script list",
                ));
            }
            for script in &plan.safari_scripts {
                browser.instrument_safari_script(script, compiler, babel, _stop)?;
            }
        } else if !plan.safari_scripts.is_empty()
            || plan.babel_root.is_some()
            || plan.babel_node.is_some()
        {
            return Err(Error::Invalid(
                "Safari instrumentation configuration only applies to Safari",
            ));
        }
        Ok(Self::Browser(browser))
    }
    pub fn configure_custom(
        &mut self,
        schemas: &hunin_core::records::CustomSchemas,
    ) -> Result<(), Error> {
        let launch = match self {
            Self::Runtime(source) if source.sdk_output => &mut source.launch,
            Self::Probe(source) => &mut source.launch,
            Self::Browser(source) if source.sdk_output => &mut source.launch,
            _ if schemas.is_empty() => return Ok(()),
            _ => return Err(Error::Invalid("custom schemas require an SDK probe")),
        };
        hunin_runtimes::sdk::configure_custom(launch, schemas);
        Ok(())
    }
    pub(crate) fn apply_context(
        &mut self,
        cx: &hunin_runtimes::context::Context,
    ) -> Result<&mut PreparedLaunch, Error> {
        let launch = match self {
            Self::Runtime(v) => &mut v.launch,
            Self::Probe(v) => &mut v.launch,
            Self::Browser(v) => {
                if let Some(path) = &cx.bootstrap {
                    v.configure_project(path)?;
                }
                &mut v.launch
            }
            Self::Native(_) => return Err(Error::Invalid("unexpected native context")),
        };
        launch.directory = cx.cwd().to_owned();
        launch.environment.extend(cx.environment()?);
        Ok(launch)
    }

    pub fn launch(&self) -> &PreparedLaunch {
        match self {
            Self::Runtime(source) => &source.launch,
            Self::Probe(source) => &source.launch,
            Self::Browser(source) => &source.launch,
            Self::Native(source) => &source.launch,
        }
    }
    pub fn profile_path(&self) -> Option<&Path> {
        match self {
            Self::Runtime(source) => Some(&source.profile_path),
            Self::Probe(source) => Some(&source.report),
            Self::Browser(source) => Some(&source.profile_path),
            Self::Native(source) => source.recording(),
        }
    }
    pub fn arm(
        &mut self,
        id: &str,
        target: &TargetRef,
        instance: &ProcessInstance,
    ) -> Result<(SourceDefinition, Option<hunin_core::records::Spool>), Error> {
        let definition = match self {
            Self::Runtime(source) => source.definition(id, target),
            Self::Probe(source) => source.definition(id, target),
            Self::Browser(source) => source.definition(id, target),
            Self::Native(source) => return source.arm(id, target, instance),
        };
        Ok((definition, None))
    }
    pub fn extract(&mut self, subject: &str) -> Result<Extracted, Error> {
        Ok(match self {
            Self::Runtime(source) => source.extract(subject, Limits::profile())?.into(),
            Self::Probe(source) => source.extract(subject, Limits::default())?.into(),
            Self::Browser(source) => {
                let extracted = source.extract(subject, Limits::profile())?;
                Extracted {
                    streams: extracted.streams,
                    ..extracted.collection.into()
                }
            }
            Self::Native(source) => return source.extract(subject),
        })
    }
    pub fn disarm(&mut self) {
        if let Self::Native(source) = self {
            source.disarm();
        }
    }
    pub fn is_browser(&self) -> bool {
        matches!(self, Self::Browser(_))
    }
    pub fn owns_resources(&self) -> bool {
        #[cfg(target_os = "macos")]
        if matches!(self, Self::Browser(source) if source.kind == BrowserKind::Safari) {
            return false;
        }
        true
    }
    pub fn instances(
        &self,
        helper: u32,
    ) -> Result<(Vec<ProcessInstance>, Vec<String>, Value), Error> {
        let Self::Browser(browser) = self else {
            return Ok((
                vec![inspect_process(helper)?],
                vec![],
                json!({
                    "scope": if matches!(self, Self::Native(_)) {
                        "one prepared native process"
                    } else {
                        "one prepared runtime process"
                    }
                }),
            ));
        };
        let targets = browser.targets()?;
        if targets.pid == 0 || targets.pid == helper {
            return Err(Error::Invalid(
                "browser target must be the actual browser process, not its observer helper",
            ));
        }
        let primary = inspect_process(targets.pid)?;
        let mut selected = BTreeSet::from([targets.pid]);
        let mut warnings = Vec::new();
        for process in &targets.processes {
            if let Some(pid) = process
                .get("id")
                .or_else(|| process.get("pid"))
                .and_then(Value::as_u64)
            {
                let pid = u32::try_from(pid)
                    .map_err(|_| Error::Invalid("reported browser pid exceeds platform range"))?;
                if pid != helper && pid != 0 {
                    selected.insert(pid);
                }
            }
        }
        let mut discovered = BTreeMap::new();
        match discover_processes() {
            Ok(result) => {
                for instance in result.processes {
                    discovered.insert(instance.pid, instance);
                }
                loop {
                    let before = selected.len();
                    for instance in discovered.values() {
                        if instance
                            .parent_pid
                            .is_some_and(|parent| selected.contains(&parent))
                        {
                            selected.insert(instance.pid);
                        }
                    }
                    if before == selected.len() {
                        break;
                    }
                }
            }
            Err(error) => {
                warnings.push(format!("browser descendant discovery unavailable: {error}"))
            }
        }
        if selected.len() > 128 {
            return Err(Error::Invalid(
                "browser pre-work resource population exceeds 128 processes",
            ));
        }
        let mut instances = vec![primary];
        for pid in selected.into_iter().filter(|pid| *pid != targets.pid) {
            match inspect_process(pid) {
                Ok(instance) => instances.push(instance),
                Err(error) => warnings.push(format!(
                    "reported pre-work process {pid} unavailable: {error}"
                )),
            }
        }
        let metadata = json!({
            "reported_targets": targets,
            "resource_scope": "explicit pre-work process instances from browser protocol and OS descendants; not page-owned cpu",
            "unavailable": warnings
        });
        Ok((instances, warnings, metadata))
    }
}
