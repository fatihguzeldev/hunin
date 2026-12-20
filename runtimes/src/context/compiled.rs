//! build the sdk entry in per-capture scratch. the project's own compiler
//! owns dependency resolution. a probe binary is never reused across builds.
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
    if !cx.build.is_empty() {
        return Ok(());
    }
    match language {
        "c" | "cpp" if cx.sources.is_empty() => {
            let include = cx.root.join("include");
            cx.sources.push(if include.is_dir() {
                include
            } else {
                cx.root.clone()
            });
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
    Ok(())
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
