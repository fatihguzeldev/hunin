use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

use super::BuildCache;
use crate::{Error, Result, artifact::bounded_file};

impl BuildCache {
    fn go_cache(&self) -> Option<&Path> {
        let dir = self
            .go
            .get_or_init(|| {
                let mut builder = tempfile::Builder::new();
                builder.prefix("hunin-go-");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    builder.permissions(fs::Permissions::from_mode(0o700));
                }
                builder.tempdir().ok()
            })
            .as_ref()?;
        fs::symlink_metadata(dir.path())
            .ok()?
            .is_dir()
            .then_some(dir.path())
    }
}

pub(super) fn prepare(
    executable: &Path,
    helper_path: &Path,
    workload: &Path,
    area: &Path,
    cache: Option<&BuildCache>,
) -> Result<PathBuf> {
    let source_name = workload.to_string_lossy();
    if source_name.contains(['\n', '\r']) {
        return Err(Error("Go source path contains a newline".into()));
    }
    let source = area.join("workload.go");
    let bytes = bounded_file(workload, 4 * 1024 * 1024)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&source)
        .map_err(|e| Error(e.to_string()))?;
    writeln!(file, "//line {source_name}:1").map_err(|e| Error(e.to_string()))?;
    file.write_all(&bytes).map_err(|e| Error(e.to_string()))?;
    let output = area.join(if cfg!(windows) {
        "hunin-go.exe"
    } else {
        "hunin-go"
    });
    compile_go(executable, helper_path, &source, &output, area, cache)?;
    Ok(output)
}

fn compile_go(
    compiler: &Path,
    helper: &Path,
    workload: &Path,
    output: &Path,
    area: &Path,
    cache: Option<&BuildCache>,
) -> Result<()> {
    // go owns the content keys, concurrent writers and trimming. never share modules or scratch.
    let local = area.join("go-cache");
    let build_cache = match cache.and_then(BuildCache::go_cache) {
        Some(path) => path,
        None => {
            fs::create_dir(&local).map_err(|e| Error(e.to_string()))?;
            &local
        }
    };
    for name in ["go-mod-cache", "go-tmp"] {
        fs::create_dir(area.join(name)).map_err(|e| Error(e.to_string()))?;
    }
    let mut command = std::process::Command::new(compiler);
    command
        .args(["build", "-o"])
        .arg(output)
        .arg(helper)
        .arg(workload)
        .env("GOCACHE", build_cache)
        .env("GOMODCACHE", area.join("go-mod-cache"))
        .env("GOTMPDIR", area.join("go-tmp"))
        .env("GOENV", "off")
        .env("GOTOOLCHAIN", "local")
        .env("GO111MODULE", "off")
        .current_dir(area);
    let output = hunin_platforms::tools::run(
        &mut command,
        area,
        std::time::Duration::from_secs(60),
        64 * 1024,
    )
    .map_err(|e| Error(e.to_string()))?;
    hunin_platforms::tools::require_success(output)
        .map_err(|e| Error(format!("Go preparation failed: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_builds_share_a_directory_only_for_the_session() {
        let first = BuildCache::default();
        let second = BuildCache::default();
        let path = first.go_cache().unwrap().to_owned();
        std::thread::scope(|s| {
            s.spawn(|| assert_eq!(first.go_cache().unwrap(), path));
        });
        let other = second.go_cache().unwrap();
        assert_ne!(other, path);
        drop(first);
        assert!(!path.exists());
        assert!(other.is_dir());
        fs::remove_dir(other).unwrap();
        assert!(second.go_cache().is_none());
    }
}
