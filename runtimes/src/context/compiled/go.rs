use super::{Build, Error, Result, io};
use serde::Deserialize;
use std::{fs, path::Path, process::Command};

fn command(b: &Build<'_>) -> Result<Command> {
    let mut cmd = b.command()?;
    cmd.env("GOENV", "off")
        .env("GOWORK", "off")
        .env("GOTOOLCHAIN", "local")
        .env("GOPROXY", "off")
        .env("GONOPROXY", "none");
    Ok(cmd)
}

pub(super) fn compile(b: &Build<'_>, output: &Path) -> Result<()> {
    let mut cmd = command(b)?;
    cmd.arg("build");
    if let Some(selected) = b.cx.libraries.first() {
        let dir = if selected.is_dir() {
            selected
        } else {
            selected
                .parent()
                .ok_or_else(|| Error("missing go project directory".into()))?
        };
        let work = dir.join("go.work");
        // the go command may update sums even for an otherwise read-only build.
        if (selected == &work || selected.is_dir()) && work.is_file() {
            if dir.join("vendor").exists() {
                return Err(Error(
                    "provide an explicit build for a vendored go workspace".into(),
                ));
            }
            let local = b.dir.join("go.work");
            fs::copy(&work, &local).map_err(io)?;
            copy_sum(dir, b.dir, "go.work.sum")?;
            relocate(b, dir, &local)?;
            cmd.env("GOWORK", local);
        } else {
            let manifest = dir.join("go.mod");
            if selected != &manifest && !selected.is_dir() {
                return Err(Error("select go.mod or go.work".into()));
            }
            let local = b.dir.join("go.mod");
            fs::copy(manifest, &local).map_err(io)?;
            copy_sum(dir, b.dir, "go.sum")?;
            cmd.current_dir(dir).arg("-modfile").arg(local);
        }
    } else {
        cmd.env("GO111MODULE", "off");
    }
    cmd.args(&b.cx.build_args)
        .arg("-o")
        .arg(output)
        .arg(b.entry)
        .arg(b.entry.with_file_name("hunin.go"));
    b.run(&mut cmd)?;
    Ok(())
}

fn copy_sum(dir: &Path, scratch: &Path, name: &str) -> Result<()> {
    if dir.join(name).try_exists().map_err(io)? {
        fs::copy(dir.join(name), scratch.join(name)).map_err(io)?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Work {
    r#use: Option<Vec<Module>>,
    replace: Option<Vec<Replace>>,
}

#[derive(Deserialize)]
struct Module {
    #[serde(rename = "DiskPath")]
    path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Replace {
    old: Package,
    new: Package,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Package {
    path: String,
    version: Option<String>,
}

fn relocate(b: &Build<'_>, dir: &Path, local: &Path) -> Result<()> {
    let json = b.run(command(b)?.args(["work", "edit", "-json"]).arg(local))?;
    let work: Work = serde_json::from_str(&json).map_err(|e| Error(e.to_string()))?;
    let mut cmd = command(b)?;
    cmd.args(["work", "edit"]);
    for m in work.r#use.into_iter().flatten() {
        cmd.arg(format!("-dropuse={}", m.path))
            .arg(format!("-use={}", dir.join(m.path).display()));
    }
    for r in work.replace.into_iter().flatten() {
        if r.new.version.is_none() {
            let old = r.old.version.map(|v| format!("@{v}")).unwrap_or_default();
            cmd.arg(format!(
                "-replace={}{}={}",
                r.old.path,
                old,
                dir.join(r.new.path).display()
            ));
        }
    }
    b.run(cmd.arg(local))?;
    Ok(())
}
