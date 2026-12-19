use crate::{Error, Result};
use hunin_core::execution::PreparedLaunch;
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

pub fn prepare(
    executable: &Path,
    extension: &Path,
    workload: &Path,
    area: &Path,
) -> Result<crate::prepared::PreparedRuntime> {
    if ![executable, extension, workload, area]
        .iter()
        .all(|path| path.is_absolute())
    {
        return Err(Error("php preparation paths must be absolute".into()));
    }
    if !fs::symlink_metadata(area)
        .map_err(|error| Error(error.to_string()))?
        .file_type()
        .is_dir()
    {
        return Err(Error(
            "php preparation area must be an owned directory".into(),
        ));
    }
    let executable = fs::canonicalize(executable).map_err(|error| Error(error.to_string()))?;
    let extension = fs::canonicalize(extension).map_err(|error| Error(error.to_string()))?;
    let workload = fs::canonicalize(workload).map_err(|error| Error(error.to_string()))?;
    let area = fs::canonicalize(area).map_err(|error| Error(error.to_string()))?;
    for path in [&extension, &area] {
        if path.to_string_lossy().contains(['\n', '\r', '"']) {
            return Err(Error(
                "php ini path contains an unsupported delimiter".into(),
            ));
        }
    }
    let helper = area.join("xdebug.php");
    let mut output = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&helper)
        .map_err(|error| Error(error.to_string()))?;
    output
        .write_all(include_str!("../../helpers/php.php").as_bytes())
        .map_err(|error| Error(error.to_string()))?;
    let profile_path = area.join("runtime-profile.cachegrind");
    let report_path = area.join("runtime-report.json");
    if profile_path.exists() || report_path.exists() {
        return Err(Error("php prepared outputs already exist".into()));
    }
    let mut args = vec![
        "-n".into(),
        "-d".into(),
        format!("zend_extension={}", php_path(&extension)),
    ];
    for setting in [
        "xdebug.mode=profile".to_owned(),
        "xdebug.start_with_request=yes".into(),
        "xdebug.use_compression=0".into(),
        "xdebug.profiler_append=0".into(),
        "xdebug.profiler_output_name=runtime-profile.cachegrind".into(),
        "xdebug.control_socket=off".into(),
        format!("xdebug.output_dir={}", php_path(&area)),
        format!("sys_temp_dir={}", php_path(&area)),
    ] {
        args.extend(["-d".into(), setting]);
    }
    args.extend([&helper, &workload, &profile_path, &report_path].map(|path| php_path(path)));
    let environment = BTreeMap::from([
        ("HUNIN_CONTROL_PROTOCOL".into(), "nonce-start-lines".into()),
        ("TMPDIR".into(), area.to_string_lossy().into_owned()),
        ("TMP".into(), area.to_string_lossy().into_owned()),
        ("TEMP".into(), area.to_string_lossy().into_owned()),
        ("XDEBUG_MODE".into(), "profile".into()),
        ("XDEBUG_CONFIG".into(), String::new()),
    ]);
    Ok(crate::prepared::PreparedRuntime {
        sdk_output: false,
        artifact_lease: None,
        cache_status: None,
        compiled_source_sha256: None,
        launch: PreparedLaunch {
            program: executable,
            args,
            directory: area,
            environment,
            stdout_limit: 64 * 1024,
        },
        profile_path,
        report_path,
        kind: crate::prepared::RuntimeKind::PHP,
    })
}

pub(crate) fn php_path(path: &Path) -> String {
    let value = path.to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        // php's ini parser does not recognize verbatim windows paths as absolute.
        if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{rest}");
        }
        if let Some(rest) = value.strip_prefix(r"\\?\") {
            let bytes = rest.as_bytes();
            if bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && bytes[2] == b'\\'
            {
                return rest.to_owned();
            }
        }
    }
    value
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn ini_paths_preserve_drive_and_unc_locations_without_verbatim_prefixes() {
        for (input, expected) in [
            (r"\\?\C:\owned\xdebug.dll", r"C:\owned\xdebug.dll"),
            (r"\\?\UNC\server\share\profile", r"\\server\share\profile"),
            (r"C:\owned\profile", r"C:\owned\profile"),
            (
                r"\\?\Volume{d25c9aab-39d8-4e65-aacc-c506e5661df1}\profile",
                r"\\?\Volume{d25c9aab-39d8-4e65-aacc-c506e5661df1}\profile",
            ),
        ] {
            assert_eq!(php_path(Path::new(input)), expected);
        }
    }
}
