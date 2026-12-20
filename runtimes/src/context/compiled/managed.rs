use super::{Build, Context, Error, Result, io};
use crate::artifact::bounded_file;
use std::{
    env, fs,
    path::{Path, PathBuf},
};

pub(super) fn discover(cx: &mut Context, language: &str) -> Result<()> {
    if !cx.libraries.is_empty() || !cx.sources.is_empty() {
        return Ok(());
    }
    if language == "java" {
        for name in ["target/classes", "build/classes/java/main"] {
            let path = cx.root.join(name);
            if path.is_dir() {
                cx.libraries.push(path);
            }
        }
        if cx.libraries.len() > 1 {
            return Err(Error("select the java classpath in libraries".into()));
        }
        let path = cx.root.join("src/main/java");
        if cx.libraries.is_empty() && path.is_dir() {
            cx.sources.push(path);
        }
    } else {
        for (i, item) in cx.root.read_dir().map_err(io)?.enumerate() {
            if i >= 4096 {
                return Err(Error("specify the .csproj or dll in libraries".into()));
            }
            let path = item.map_err(io)?.path();
            if path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("csproj"))
                && path.is_file()
            {
                if !cx.libraries.is_empty() {
                    return Err(Error("select the .csproj or dll in libraries".into()));
                }
                cx.libraries.push(path);
            }
        }
    }
    Ok(())
}

pub(super) fn classpath(root: &Path, extra: &[PathBuf]) -> Result<String> {
    env::join_paths(std::iter::once(root).chain(extra.iter().map(PathBuf::as_path)))
        .map_err(|e| Error(e.to_string()))?
        .into_string()
        .map_err(|_| Error("expected utf8 classpath".into()))
}

pub(super) fn java(b: &Build<'_>) -> Result<()> {
    let mut cmd = b.command()?;
    cmd.arg("-cp").arg(classpath(b.dir, &b.cx.libraries)?);
    cmd.arg("-sourcepath").arg(classpath(b.dir, &b.cx.sources)?);
    cmd.args(&b.cx.build_args)
        .arg("-d")
        .arg(b.dir)
        .arg(b.entry)
        .arg(b.entry.with_file_name("Hunin.java"));
    b.run(&mut cmd)?;
    Ok(())
}

pub(super) fn csharp(b: &Build<'_>, output: &Path) -> Result<()> {
    for name in ["Probe.cs", "Hunin.cs"] {
        fs::copy(b.entry.with_file_name(name), b.dir.join(name)).map_err(io)?;
    }
    let template = bounded_file(&b.entry.with_file_name("Probe.csproj"), 1024 * 1024)?;
    let mut project = String::from_utf8(template).map_err(|e| Error(e.to_string()))?;
    let mut items = String::from("<ItemGroup>");
    for path in &b.cx.libraries {
        let kind = match path.extension().and_then(|s| s.to_str()) {
            Some(ext) if ext.eq_ignore_ascii_case("csproj") => "ProjectReference",
            Some(ext) if ext.eq_ignore_ascii_case("dll") => "Reference",
            _ => return Err(Error("expected .csproj or dll in libraries".into())),
        };
        let name = path
            .to_str()
            .ok_or_else(|| Error("expected utf8 path".into()))?;
        // prevent both msbuild expression expansion and xml substitution.
        if name.contains(['$', '%', '@', ';', '*', '?']) {
            return Err(Error("unsupported msbuild reference path".into()));
        }
        let escaped = name
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('"', "&quot;");
        items.push_str(&format!("<{kind} Include=\"{escaped}\"/>"));
    }
    items.push_str("</ItemGroup>");
    let i = project
        .rfind("</Project>")
        .ok_or_else(|| Error("invalid Probe.csproj".into()))?;
    project.insert_str(i, &items);
    fs::write(b.dir.join("Probe.csproj"), project).map_err(io)?;
    // redirect intermediate files for all referenced projects, too.
    let source = b.dir.join("offline");
    fs::create_dir(&source).map_err(io)?;
    let mut cmd = b.command()?;
    cmd.env("DOTNET_CLI_TELEMETRY_OPTOUT", "1")
        .env("DOTNET_CLI_WORKLOAD_UPDATE_NOTIFY_DISABLE", "true")
        .env("DOTNET_ADD_GLOBAL_TOOLS_TO_PATH", "false")
        .args([
            "build",
            "Probe.csproj",
            "--disable-build-servers",
            "-p:Platform=AnyCPU",
            "-p:UseSharedCompilation=false",
            "-p:NuGetAudit=false",
            "-p:RestoreLockedMode=true",
        ])
        .args(&b.cx.build_args)
        .arg("--source")
        .arg(source)
        .arg("--artifacts-path")
        .arg(b.dir.join("artifacts"))
        .arg("--output")
        .arg(output.parent().unwrap());
    b.run(&mut cmd)?;
    Ok(())
}
