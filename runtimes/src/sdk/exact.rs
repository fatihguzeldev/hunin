//! sdk probes under the existing call, event and cost collectors.
use super::bundles;
use crate::{Error, PreparedRuntime, Result, RuntimeKind};
use std::path::Path;

pub fn prepare(
    kind: RuntimeKind,
    executable: &Path,
    workload: &Path,
    area: &Path,
    xdebug: Option<&Path>,
) -> Result<PreparedRuntime> {
    let library = match kind {
        RuntimeKind::CPython | RuntimeKind::PyPy => bundles::PYTHON,
        RuntimeKind::CRuby => bundles::RUBY,
        RuntimeKind::PHP => bundles::PHP,
        _ => return Err(Error("unsupported exact SDK profiler".into())),
    };
    let mut prepared = match (kind, xdebug) {
        (RuntimeKind::PHP, Some(extension)) => {
            crate::php::prepare(executable, extension, workload, area)?
        }
        (RuntimeKind::PHP, None) => {
            return Err(Error(
                "PHP profiling requires an explicit Xdebug extension".into(),
            ));
        }
        (_, Some(_)) => return Err(Error("Xdebug only applies to PHP".into())),
        (_, None) => crate::prepare(kind, executable, workload, area)?,
    };
    bundles::install(&prepared.launch.directory, library)?;
    prepared.launch.args.push("--sdk-v1".into());
    prepared.launch.environment.extend([
        ("HUNIN_SDK_V1".into(), "1".into()),
        ("HUNIN_FINALIZE_GATE".into(), "1".into()),
    ]);
    Ok(prepared)
}
