//! build the sdk entry in per-capture scratch. the project's own compiler
//! owns dependency resolution. a probe binary is never reused across builds.
mod cmake;
mod go;
mod managed;
mod rust;

use super::Context;
use crate::{Error, Result, sdk};
use hunin_core::execution::PreparedLaunch;
use hunin_platforms::tools;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

pub fn compiler(language: &str) -> &'static str {
    match language {
        "c" => "cc",
        "cpp" => "c++",
        "go" => "go",
        "rust" => "cargo",
        "java" => "javac",
        "csharp" => "dotnet",
        _ => "",
    }
}

fn io(e: std::io::Error) -> Error {
    Error(e.to_string())
}

/// discovery reads local metadata only. explicit paths win even if a different
/// build or package is available beside them.
pub fn discover(cx: &mut Context, language: &str) -> Result<()> {
    if compiler(language).is_empty() {
        return Err(Error("not a compiled sdk language".into()));
    }
    if !cx.modules.is_empty() || cx.bootstrap.is_some() || cx.config.is_some() {
        return Err(Error(
            "loader settings cannot be used by a compiled sdk target".into(),
        ));
    }
    #[cfg(windows)]
    for path in cx.libraries.iter_mut().chain(&mut cx.sources) {
        *path = tool_path(path)?;
    }
    if !cx.build.is_empty() {
        return Ok(());
    }
    if !cx.sources.is_empty() && !matches!(language, "c" | "cpp" | "java") {
        return Err(Error("use libraries to select a compiled project".into()));
    }
    if cx.sources.iter().any(|p| !p.is_dir()) {
        return Err(Error("expected source directories".into()));
    }
    match language {
        "c" | "cpp" => {
            if cx.libraries.is_empty() {
                cmake::discover(cx)?;
            }
            if cx.sources.is_empty() {
                let include = cx.root.join("include");
                cx.sources.push(if include.is_dir() {
                    include
                } else {
                    cx.root.clone()
                });
            }
        }
        "java" | "csharp" => managed::discover(cx, language)?,
        "go" | "rust" => {
            if cx.libraries.is_empty() {
                let names: &[&str] = if language == "go" {
                    &["go.work", "go.mod"]
                } else {
                    &["Cargo.toml"]
                };
                if let Some(path) = names
                    .iter()
                    .map(|name| cx.root.join(name))
                    .find(|p| p.is_file())
                {
                    cx.libraries.push(path);
                }
            }
            if language == "go" && cx.libraries.len() > 1 {
                return Err(Error("select one go.mod or go.work".into()));
            }
        }
        _ => {}
    }
    let metadata: &[&str] = match language {
        "go" => &["go.mod", "go.sum", "go.work", "go.work.sum"],
        "rust" => &[
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            ".cargo/config.toml",
        ],
        "java" => &[
            "pom.xml",
            "build.gradle",
            "build.gradle.kts",
            "gradle.lockfile",
        ],
        "csharp" => &[
            "packages.lock.json",
            "global.json",
            "Directory.Build.props",
            "Directory.Packages.props",
        ],
        _ => &["CMakeLists.txt", "Makefile"],
    };
    for file in metadata {
        let path = cx.root.join(file);
        if path.is_file() && !cx.inputs.contains(&path) && !cx.libraries.contains(&path) {
            cx.inputs.push(path);
        }
    }
    Ok(())
}

// compilers such as mingw reject verbatim windows paths. use a shorter spelling
// only if it still identifies the exact file or directory selected by the host.
#[cfg(windows)]
fn tool_path(path: &Path) -> Result<PathBuf> {
    let Some(raw) = path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) else {
        return Ok(path.to_owned());
    };
    let short = match raw.strip_prefix(r"UNC\") {
        Some(share) => PathBuf::from(format!(r"\\{share}")),
        None => PathBuf::from(raw),
    };
    if !short.is_absolute()
        || short.canonicalize().map_err(io)? != path.canonicalize().map_err(io)?
    {
        return Err(Error("unusable windows compiler path".into()));
    }
    Ok(short)
}

struct Build<'a> {
    cx: &'a Context,
    tool: &'a Path,
    dir: &'a Path,
    entry: &'a Path,
    start: Instant,
    stop: Option<&'a AtomicBool>,
}

impl Build<'_> {
    fn command(&self) -> Result<Command> {
        let mut cmd = Command::new(self.tool);
        cmd.current_dir(self.dir)
            .env_clear()
            .envs(self.cx.environment()?)
            .env("HUNIN_WORKSPACE", self.dir);
        #[cfg(windows)]
        for key in [
            "SystemRoot",
            "ComSpec",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramData",
            "WINDIR",
        ] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        Ok(cmd)
    }

    fn run(&self, cmd: &mut Command) -> Result<String> {
        let timeout = Duration::from_secs(120).saturating_sub(self.start.elapsed());
        let output = tools::run_cancellable(cmd, self.dir, timeout, 4 * 1024 * 1024, self.stop)
            .map_err(|e| Error(format!("probe preparation failed: {e}")))?;
        // build logs may contain environment values or project paths.
        if !output.status.success() {
            return Err(Error(format!("probe build failed ({})", output.status)));
        }
        Ok(output.stdout)
    }

    fn native(&self, out: &Path) -> Result<()> {
        let mut cmd = self.command()?;
        for directory in &self.cx.sources {
            cmd.arg("-I").arg(directory);
        }
        cmd.arg(self.entry)
            .args(&self.cx.libraries)
            .args(&self.cx.build_args)
            .arg("-o")
            .arg(out);
        self.run(&mut cmd)?;
        Ok(())
    }
}

/// for a custom build the caller supplies a writable copy of the approved
/// source tree. built-ins consume the immutable source and write only in area.
pub fn prepare(
    cx: &Context,
    language: &str,
    entry: &Path,
    area: &Path,
    stop: Option<&AtomicBool>,
) -> Result<PathBuf> {
    #[cfg(windows)]
    let (short_entry, short_area) = (tool_path(entry)?, tool_path(area)?);
    #[cfg(windows)]
    let (entry, area) = (short_entry.as_path(), short_area.as_path());
    let target = sdk::describe(language, None, None)?;
    let tool = cx
        .compiler
        .as_deref()
        .ok_or_else(|| Error("missing compiler path".into()))?;
    let source = entry
        .parent()
        .ok_or_else(|| Error("missing probe directory".into()))?;
    if !tool.is_absolute()
        || compiler(language).is_empty()
        || entry.file_name().is_none_or(|n| n != target.entry)
    {
        return Err(Error(
            "expected a compiled sdk source entry and an absolute compiler".into(),
        ));
    }
    let dir = if cx.build.is_empty() {
        let scratch = area.join("compiled");
        fs::create_dir(&scratch).map_err(io)?;
        scratch
    } else {
        if !source
            .canonicalize()
            .map_err(io)?
            .starts_with(area.canonicalize().map_err(io)?)
        {
            return Err(Error("custom builds require a private workspace".into()));
        }
        source.to_owned()
    };
    let build = Build {
        cx,
        tool,
        dir: &dir,
        entry,
        start: Instant::now(),
        stop,
    };
    let out = dir.join(target.binding_entry);
    if let Some((_, args)) = cx.build.split_first() {
        if out.exists() {
            return Err(Error(
                "remove existing output from custom build inputs".into(),
            ));
        }
        build.run(build.command()?.args(args).args(&cx.build_args))?;
    } else {
        match language {
            "c" | "cpp" => build.native(&out)?,
            "go" => go::compile(&build, &out)?,
            "rust" => rust::compile(&build, &out)?,
            "java" => managed::java(&build)?,
            "csharp" => managed::csharp(&build, &out)?,
            _ => unreachable!(),
        }
    }
    if !out.symlink_metadata().is_ok_and(|m| m.is_file())
        || !out
            .canonicalize()
            .map_err(io)?
            .starts_with(dir.canonicalize().map_err(io)?)
    {
        return Err(Error(format!(
            "build must produce {}",
            target.binding_entry
        )));
    }
    Ok(out)
}

pub fn configure(cx: &Context, language: &str, launch: &mut PreparedLaunch) -> Result<()> {
    if language == "java" && !cx.libraries.is_empty() {
        let [flag, directory, ..] = launch.args.as_mut_slice() else {
            return Err(Error("missing java class path".into()));
        };
        if flag != "-cp" {
            return Err(Error("invalid java class path".into()));
        }
        *directory = managed::classpath(Path::new(directory), &cx.libraries)?;
    }
    Ok(())
}
