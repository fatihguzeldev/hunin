//! SDK probes under the existing call, event and cost collectors.
use super::write;
use crate::{Error, PreparedRuntime, Result, RuntimeKind};
use std::path::Path;

pub fn prepare(
    kind: RuntimeKind,
    executable: &Path,
    workload: &Path,
    area: &Path,
    xdebug: Option<&Path>,
) -> Result<PreparedRuntime> {
    let (name, sdk) = match kind {
        RuntimeKind::CPython | RuntimeKind::PyPy => {
            ("hunin.py", include_str!("../../sdk/python/hunin.py"))
        }
        RuntimeKind::CRuby => ("hunin.rb", include_str!("../../sdk/ruby/hunin.rb")),
        RuntimeKind::PHP => ("hunin.php", include_str!("../../sdk/php/hunin.php")),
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
    write(&prepared.launch.directory.join(name), sdk)?;
    prepared.launch.args.push("--sdk-v1".into());
    prepared.launch.environment.extend([
        ("HUNIN_SDK_V1".into(), "1".into()),
        ("HUNIN_FINALIZE_GATE".into(), "1".into()),
    ]);
    Ok(prepared)
}
