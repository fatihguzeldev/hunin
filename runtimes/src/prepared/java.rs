use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

use super::BuildCache;
use crate::{Error, Result, artifact::bounded_file};

pub(super) fn prepare(
    executable: &Path,
    helper_path: &Path,
    workload: &Path,
    area: &Path,
    profile_path: &Path,
    report_path: &Path,
    cache: Option<&BuildCache>,
) -> Result<(Vec<String>, &'static str, String)> {
    if area.to_string_lossy().contains(',') {
        return Err(Error("JFR repository path cannot contain a comma".into()));
    }
    let compiler = executable.with_file_name(if cfg!(windows) { "javac.exe" } else { "javac" });
    let source_bytes = bounded_file(workload, 4 * 1024 * 1024)?;
    let source_area = area.join("java-source");
    fs::create_dir(&source_area).map_err(|e| Error(e.to_string()))?;
    let snapshot = source_area.join(
        workload
            .file_name()
            .ok_or_else(|| Error("Java source filename missing".into()))?,
    );
    let mut source = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&snapshot)
        .map_err(|e| Error(e.to_string()))?;
    source
        .write_all(&source_bytes)
        .map_err(|e| Error(e.to_string()))?;
    source.sync_all().map_err(|e| Error(e.to_string()))?;
    let digest = format!("{:x}", Sha256::digest(&source_bytes));
    let status = compile_java(
        &compiler,
        helper_path,
        &snapshot,
        area,
        cache,
        workload,
        &digest,
    )?;
    let manifest = area.join("class-bindings.txt");
    let mut bindings = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&manifest)
        .map_err(|e| Error(e.to_string()))?;
    writeln!(bindings, "source {digest}").map_err(|e| Error(e.to_string()))?;
    let mut files = fs::read_dir(area)
        .and_then(|entries| {
            entries
                .map(|entry| entry.map(|item| item.path()))
                .collect::<std::io::Result<Vec<_>>>()
        })
        .map_err(|e| Error(e.to_string()))?;
    files.sort_unstable();
    for path in files {
        if path.extension().is_some_and(|ext| ext == "class") {
            let name = path
                .file_stem()
                .and_then(|name| name.to_str())
                .filter(|name| !name.chars().any(char::is_whitespace))
                .ok_or_else(|| Error("invalid Java class manifest name".into()))?;
            writeln!(
                bindings,
                "class {name} {:x}",
                Sha256::digest(bounded_file(&path, 1024 * 1024)?)
            )
            .map_err(|e| Error(e.to_string()))?;
        }
    }
    bindings.sync_all().map_err(|e| Error(e.to_string()))?;
    let class = workload
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| Error("invalid prepared Java class name".into()))?;
    if class.is_empty()
        || !class
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
    {
        return Err(Error("invalid prepared Java class name".into()));
    }
    let repository = area.join("jfr-repository");
    fs::create_dir(&repository).map_err(|e| Error(e.to_string()))?;
    Ok((
        vec![
            "-XX:-UsePerfData".into(),
            format!("-Djava.io.tmpdir={}", area.display()),
            format!(
                "-XX:FlightRecorderOptions=repository={}",
                repository.display()
            ),
            "-cp".into(),
            area.to_string_lossy().into_owned(),
            "HuninJfr".into(),
            class.into(),
            workload.to_string_lossy().into_owned(),
            area.join("recording.jfr").to_string_lossy().into_owned(),
            profile_path.to_string_lossy().into_owned(),
            report_path.to_string_lossy().into_owned(),
            manifest.to_string_lossy().into_owned(),
        ],
        status,
        digest,
    ))
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
struct Jdk {
    compiler: PathBuf,
    digest: [u8; 32],
    module_size: u64,
    module_modified: std::time::SystemTime,
}

impl Jdk {
    fn identify(compiler: &Path) -> Option<Self> {
        if [
            "CLASSPATH",
            "JDK_JAVAC_OPTIONS",
            "JDK_JAVA_OPTIONS",
            "JAVA_TOOL_OPTIONS",
            "_JAVA_OPTIONS",
        ]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()))
        {
            return None;
        }
        Self::installed(compiler)
    }

    fn installed(compiler: &Path) -> Option<Self> {
        let home = compiler.parent()?.parent()?;
        // the jdk release identifies the build. check large module images by stamp.
        let modules = fs::metadata(home.join("lib/modules")).ok()?;
        if !modules.is_file() {
            return None;
        }
        let mut hash = Sha256::new();
        for file in [compiler, &home.join("release")] {
            hash.update(Sha256::digest(bounded_file(file, 4 * 1024 * 1024).ok()?));
        }
        Some(Self {
            compiler: compiler.to_owned(),
            digest: hash.finalize().into(),
            module_size: modules.len(),
            module_modified: modules.modified().ok()?,
        })
    }
}

fn compile_java(
    compiler: &Path,
    helper: &Path,
    workload: &Path,
    area: &Path,
    cache: Option<&BuildCache>,
    original: &Path,
    digest: &str,
) -> Result<&'static str> {
    let one_shot = || {
        javac(compiler, &[helper, workload], area, None, cache)?;
        Ok("bypass")
    };
    let Some(cache) = cache else {
        return one_shot();
    };
    let Some(jdk) = Jdk::identify(compiler) else {
        return one_shot();
    };
    let output = area.join("jfr-helper");
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(&jdk).map_err(|e| Error(e.to_string()))?);
    hash.update(crate::helpers::JFR);
    for option in JAVAC_FLAGS {
        hash.update(option);
    }
    let helper_key = hash.finalize().into();
    super::cache::helper(Some(cache), "jfr", helper_key, &output, || {
        fs::create_dir(&output).map_err(|e| Error(e.to_string()))?;
        javac(compiler, &[helper], &output, None, Some(cache))?;
        if Jdk::identify(compiler).as_ref() != Some(&jdk)
            || !output.join("HuninJfr.class").is_file()
        {
            return Err(Error("JFR helper build changed during preparation".into()));
        }
        Ok(())
    })?;
    let mut classes = BTreeMap::new();
    for file in fs::read_dir(&output).map_err(|e| Error(e.to_string()))? {
        let file = file.map_err(|e| Error(e.to_string()))?;
        let name = PathBuf::from(file.file_name());
        if name.extension().is_some_and(|ext| ext == "class") {
            if classes.len() >= 16 {
                return Err(Error("unexpected JFR helper class count".into()));
            }
            classes.insert(name, bounded_file(&file.path(), 1024 * 1024)?);
        }
    }
    let mut hash = Sha256::new();
    hash.update(helper_key);
    for (name, bytes) in &classes {
        hash.update(Sha256::digest(name.as_os_str().as_encoded_bytes()));
        hash.update(Sha256::digest(bytes));
        install_class(area, name, bytes)?;
    }
    hash.update(original.as_os_str().as_encoded_bytes());
    hash.update(digest);
    let compiled = area.join("jfr-workload");
    let status = super::cache::workload(
        Some(cache),
        "java",
        hash.finalize().into(),
        &compiled,
        || {
            fs::create_dir(&compiled).map_err(|e| Error(e.to_string()))?;
            javac(compiler, &[workload], &compiled, Some(&output), Some(cache))?;
            if Jdk::identify(compiler).as_ref() != Some(&jdk)
                || format!(
                    "{:x}",
                    Sha256::digest(bounded_file(workload, 4 * 1024 * 1024)?)
                ) != digest
            {
                return Err(Error(
                    "Java inputs changed during workload preparation".into(),
                ));
            }
            // reject shadowing before publishing any of the emitted classes.
            for name in classes.keys() {
                if compiled.join(name).exists() {
                    return Err(Error("workload replaced a JFR helper class".into()));
                }
            }
            if !compiled
                .join(workload.with_extension("class").file_name().unwrap())
                .is_file()
            {
                return Err(Error("missing prepared Java entry class".into()));
            }
            Ok(())
        },
    )?;
    for entry in fs::read_dir(&compiled).map_err(|e| Error(e.to_string()))? {
        let path = entry.map_err(|e| Error(e.to_string()))?.path();
        if path.extension().is_none_or(|ext| ext != "class") {
            return Err(Error("unexpected Java workload output".into()));
        }
        install_class(
            area,
            Path::new(path.file_name().unwrap()),
            &bounded_file(&path, 1024 * 1024)?,
        )?;
    }
    Ok(status)
}

fn install_class(area: &Path, name: &Path, bytes: &[u8]) -> Result<()> {
    fs::File::create_new(area.join(name))
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|e| Error(e.to_string()))
}

const JAVAC_FLAGS: [&str; 5] = ["-g", "-proc:none", "-encoding", "UTF-8", "-d"];

fn javac(
    compiler: &Path,
    sources: &[&Path],
    area: &Path,
    classpath: Option<&Path>,
    cache: Option<&BuildCache>,
) -> Result<()> {
    let mut command = std::process::Command::new(compiler);
    if let Some(classpath) = classpath {
        command.arg("-classpath").arg(classpath);
    }
    command
        .args(JAVAC_FLAGS)
        .arg(area)
        .args(sources)
        .current_dir(area);
    let output = hunin_platforms::tools::run_cancellable(
        &mut command,
        area,
        std::time::Duration::from_secs(30),
        64 * 1024,
        cache.and_then(BuildCache::stop),
    )
    .map_err(|e| Error(e.to_string()))?;
    hunin_platforms::tools::require_success(output)
        .map_err(|e| Error(format!("javac preparation failed: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jfr_helper_key_tracks_the_selected_jdk_installation() {
        let home = tempfile::tempdir().unwrap();
        let compiler = home.path().join("bin/javac");
        let release = home.path().join("release");
        let modules = home.path().join("lib/modules");
        fs::create_dir(home.path().join("bin")).unwrap();
        fs::create_dir(home.path().join("lib")).unwrap();
        fs::write(&compiler, "version a").unwrap();
        fs::write(&release, "version a").unwrap();
        assert!(Jdk::installed(&compiler).is_none());
        fs::write(&modules, "image").unwrap();
        for file in [compiler.as_path(), &release, &modules] {
            let before = Jdk::installed(&compiler).unwrap();
            fs::write(file, "version b").unwrap();
            assert_ne!(before, Jdk::installed(&compiler).unwrap());
        }
    }
}
