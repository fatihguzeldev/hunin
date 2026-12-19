mod image;

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use hunin_platforms::tools;
use sha2::{Digest, Sha256};

use super::{BuildCache, cache};
use crate::{Error, Result, artifact::bounded_file};

const BINARY: &str = if cfg!(windows) {
    "hunin-go.exe"
} else {
    "hunin-go"
};

const EXTERNAL_INPUTS: &str = concat!(
    "{{if or .CgoFiles .SwigFiles .SwigCXXFiles .SysoFiles ",
    "(and .DepOnly (not .Standard)) (and (not .DepOnly) .EmbedPatterns)}}external{{end}}",
);

type Prepared = (PathBuf, Option<fs::File>, &'static str, String);

pub(super) fn prepare(
    executable: &Path,
    helper_path: &Path,
    workload: &Path,
    area: &Path,
    cache: Option<&BuildCache>,
) -> Result<Prepared> {
    cache::check_cancelled(cache)?;
    let source_name = workload.to_string_lossy();
    if source_name.contains(['\n', '\r']) {
        return Err(Error("Go source path contains a newline".into()));
    }
    let source = area.join("workload.go");
    let bytes = bounded_file(workload, 4 * 1024 * 1024)?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let mut snapshot = format!("//line {source_name}:1\n").into_bytes();
    snapshot.extend_from_slice(&bytes);
    fs::File::create_new(&source)
        .and_then(|mut f| f.write_all(&snapshot))
        .map_err(|e| Error(e.to_string()))?;
    let output = area.join(BINARY);
    // go owns the package keys and trimming. never share modules or scratch.
    let build_cache = match cache.and_then(BuildCache::go_cache) {
        Some(path) => path,
        None => {
            let local = area.join("go-cache");
            fs::create_dir(&local).map_err(|e| Error(e.to_string()))?;
            local
        }
    };
    for name in ["go-mod-cache", "go-tmp"] {
        fs::create_dir(area.join(name)).map_err(|e| Error(e.to_string()))?;
    }
    let command = || {
        let mut cmd = Command::new(executable);
        cmd.env("GOCACHE", &build_cache)
            .env("GOMODCACHE", area.join("go-mod-cache"))
            .env("GOTMPDIR", area.join("go-tmp"))
            .env("GOENV", "off")
            .env("GOTOOLCHAIN", "local")
            .env("GO111MODULE", "off");
        cmd
    };
    let stop = cache.and_then(BuildCache::stop);
    let start = Instant::now();
    let images = cache.filter(|c| c.project.is_some()).and_then(|store| {
        // leave external inputs and custom tool hooks on the original private path.
        for name in ["GOFLAGS", "GOCACHEPROG"] {
            if std::env::var_os(name).is_some_and(|v| !v.is_empty()) {
                return None;
            }
        }
        let list = tools::run_cancellable(
            command()
                .args(["list", "-deps", "-f", EXTERNAL_INPUTS])
                .arg(helper_path)
                .arg(&source)
                .current_dir(area),
            area,
            Duration::from_secs(10),
            64 * 1024,
            stop,
        )
        .ok()?;
        if !list.status.success() || !list.stdout.trim().is_empty() {
            return None;
        }
        image::Images::open(store, executable, &snapshot)
    });
    let mut build = command();
    build.args(["build", "-o"]).arg(&output);
    if let Some(images) = &images {
        images.seed(&output).map_err(|e| Error(e.to_string()))?;
        build
            .current_dir(images.sources())
            .args(["hunin.go", "workload.go"]);
    } else {
        build.current_dir(area).arg(helper_path).arg(&source);
    }
    let result = tools::run_cancellable(
        &mut build,
        area,
        Duration::from_secs(60).saturating_sub(start.elapsed()),
        64 * 1024,
        stop,
    )
    .map_err(|e| Error(e.to_string()))?;
    tools::require_success(result).map_err(|e| Error(format!("Go preparation failed: {e}")))?;
    cache::check_cancelled(cache)?;
    if let Some((path, lease, status)) = images.and_then(|i| i.publish(&output)) {
        let _ = fs::remove_file(output);
        return Ok((path, Some(lease), status, digest));
    }
    Ok((output, None, "bypass", digest))
}
