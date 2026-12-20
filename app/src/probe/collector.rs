use super::{Error, ProbePlan, Runtime, sdk};
use crate::capture::Backend;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Collector {
    Metrics,
    Wall,
    Cpu,
    Calls,
    Events,
    Costs,
    Monitor,
    Browser,
}

impl Collector {
    pub fn describe(self) -> Value {
        let (use_for, limit) = match self {
            Self::Metrics => (
                "project measurements and process resources",
                "no code attribution",
            ),
            Self::Wall => ("where interpreter threads spend time", sdk::wall::SCOPE),
            Self::Cpu => (
                "sampled JavaScript execution",
                "short functions can be missed, samples are not counts",
            ),
            Self::Calls => (
                "cProfile call counts and caller edges",
                "thread coverage unknown, call hooks distort timing",
            ),
            Self::Events => (
                "ordered Ruby TracePoint calls, exceptions and fiber events",
                "expensive per event, bounded buffer",
            ),
            Self::Costs => (
                "Xdebug time and allocation costs",
                "instruments the entire request. rankings use only costs between workload markers",
            ),
            Self::Monitor => (
                "one PHP function's observed call count",
                "requires function, case sensitive, Xdebug buffers each match in memory. use an SDK counter for high volume",
            ),
            Self::Browser => (
                "configured browser recording",
                "target and stream coverage vary, inspect sources",
            ),
        };
        json!({"collector":self,"use_for":use_for,"limit":limit})
    }
}

impl ProbePlan {
    pub fn collectors(&self) -> &'static [Collector] {
        use Collector::*;
        if self.browser.is_some() {
            return &[Browser];
        }
        match self.runtime {
            Runtime::Python | Runtime::Pypy => &[Metrics, Wall, Calls],
            Runtime::Ruby => &[Metrics, Wall, Events],
            Runtime::Php if self.xdebug_extension.is_some() => &[Metrics, Monitor, Costs],
            Runtime::Node => &[Metrics, Cpu],
            _ => &[Metrics],
        }
    }

    pub fn default_collector(&self) -> Result<Collector, Error> {
        if self.browser.is_some() {
            if !self.profile || self.runtime != Runtime::Node {
                return Err(Error::Invalid(
                    "browser capture requires the Node driver and profile=true",
                ));
            }
            return Ok(Collector::Browser);
        }
        if !self.profile {
            return Ok(Collector::Metrics);
        }
        match self.runtime {
            Runtime::Node => Ok(Collector::Cpu),
            Runtime::Python | Runtime::Pypy => Ok(Collector::Calls),
            Runtime::Ruby => Ok(Collector::Events),
            Runtime::Php if self.xdebug_extension.is_some() => Ok(Collector::Costs),
            _ => Err(Error::Invalid(
                "no configured code profiler for this runtime",
            )),
        }
    }

    pub(crate) fn select(
        &self,
        requested: Option<Collector>,
        function: Option<&str>,
    ) -> Result<Collector, Error> {
        if self
            .xdebug_extension
            .as_ref()
            .is_some_and(|p| self.runtime != Runtime::Php || !p.is_absolute())
        {
            return Err(Error::Invalid(
                "expected an absolute Xdebug extension path for PHP only",
            ));
        }
        let mode = requested.unwrap_or(self.default_collector()?);
        if !self.collectors().contains(&mode) {
            return Err(Error::Invalid(
                "collector is unavailable for this probe. use prepare to list choices",
            ));
        }
        if function.is_some() && mode == Collector::Metrics {
            return Err(Error::Invalid("function requires a runtime code collector"));
        }
        if mode == Collector::Monitor {
            sdk::monitor::validate(function.ok_or(Error::Invalid("monitor requires function"))?)?;
        }
        if function.is_some_and(|f| f.trim().is_empty() || f.len() > 256) {
            return Err(Error::Invalid("function requires 1..256 nonblank bytes"));
        }
        Ok(mode)
    }

    pub(crate) fn schemas(
        &self,
        mode: Collector,
        sdk_output: bool,
    ) -> Vec<hunin_core::records::RecordSchema> {
        use hunin_runtimes::{RuntimeKind, sdk::Observation};
        match mode {
            Collector::Metrics => Observation::Metrics.schemas(),
            Collector::Monitor => Observation::Monitor.schemas(),
            Collector::Wall => Observation::Wall.schemas(),
            Collector::Calls => if self.runtime == Runtime::Pypy {
                RuntimeKind::PyPy
            } else {
                RuntimeKind::CPython
            }
            .schemas(false, true),
            Collector::Events => RuntimeKind::CRuby.schemas(false, true),
            Collector::Costs => RuntimeKind::PHP.schemas(false, true),
            Collector::Cpu => RuntimeKind::Node.schemas(false, true),
            Collector::Browser => {
                let mut s = hunin_runtimes::browser::collection_schemas();
                if sdk_output {
                    s.push(hunin_runtimes::sdk::event_schema());
                }
                s
            }
        }
    }

    pub(super) fn prepare_runtime(
        &self,
        collector: Collector,
        function: Option<&str>,
        area: &Path,
        stop: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Backend, Error> {
        use Collector::*;
        use hunin_runtimes::context::compiled;
        let mut exe = &self.executable;
        let mut work = &self.workload;
        let output;
        let copy;
        let mut language = None;
        if let Some(cx) = &self.context
            && cx.compiler.is_some()
        {
            let lang = match work.extension().and_then(|v| v.to_str()) {
                Some("rs") => "rust",
                Some("go") => "go",
                Some("cpp") => "cpp",
                Some("c") => "c",
                Some("java") => "java",
                Some("cs") => "csharp",
                _ => return Err(Error::Invalid("unknown compiled sdk entry")),
            };
            if !cx.build.is_empty() {
                let root = area.join("build");
                std::fs::create_dir(&root)?;
                crate::inputs::tree(
                    work.parent().ok_or(Error::Invalid("invalid workspace"))?,
                    Some(&root),
                )
                .map_err(|_| Error::Invalid("unable to copy build inputs"))?;
                copy = root.join(work.file_name().ok_or(Error::Invalid("missing entry"))?);
                work = &copy;
            }
            output = compiled::prepare(cx, lang, work, area, stop)?;
            language = Some(lang);
            work = &output;
            if self.runtime == Runtime::Executable {
                exe = work
            }
        }
        let mut backend = match collector {
            Metrics => Backend::Probe(sdk::prepare(self.runtime, exe, work, area)?),
            Wall => Backend::Probe(sdk::wall::prepare(self.runtime, exe, work, area)?),
            Monitor => Backend::Probe(sdk::monitor::prepare(
                exe,
                work,
                area,
                self.xdebug_extension
                    .as_deref()
                    .ok_or(Error::Invalid("missing Xdebug extension"))?,
                function.ok_or(Error::Invalid("missing function"))?,
            )?),
            Costs => Backend::Runtime(sdk::exact::prepare(
                hunin_runtimes::RuntimeKind::PHP,
                exe,
                work,
                area,
                self.xdebug_extension.as_deref(),
            )?),
            Calls | Events | Cpu => {
                Backend::Runtime(sdk::prepare_profile(self.runtime, exe, work, area)?)
            }
            Browser => return Err(Error::Invalid("missing browser configuration")),
        };
        if language.is_some()
            && let Backend::Probe(probe) = &mut backend
        {
            probe.compiled_entry = Some(work.to_owned());
        }
        if let Some(cx) = &self.context {
            let launch = backend.apply_context(cx)?;
            if let Some(lang) = language {
                compiled::configure(cx, lang, launch)?;
            } else if !matches!(
                self.runtime,
                Runtime::Executable | Runtime::Java | Runtime::Dotnet
            ) {
                hunin_runtimes::context::loader::configure(cx, self.runtime, launch, area)?;
            }
        }
        Ok(backend)
    }
}
