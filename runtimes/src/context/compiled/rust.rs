use super::{Build, Error, Result, io};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn cargo(b: &Build<'_>) -> Result<Command> {
    let mut cmd = b.command()?;
    cmd.env("RUSTUP_AUTO_INSTALL", "0")
        .env("CARGO_NET_OFFLINE", "true");
    Ok(cmd)
}

// compile via the original manifest so workspace overrides, profiles and
// dependency selection belong to the project, not a generated wrapper crate.
fn library(b: &Build<'_>, manifest: &Path) -> Result<(String, PathBuf)> {
    let manifest = manifest.canonicalize().map_err(io)?;
    let root = manifest
        .parent()
        .ok_or_else(|| Error("expected Cargo.toml".into()))?;
    let workspace = b.run(cargo(b)?.current_dir(root).args([
        "locate-project",
        "--workspace",
        "--message-format=plain",
    ]))?;
    let lock = Path::new(workspace.trim())
        .parent()
        .ok_or_else(|| Error("missing workspace".into()))?
        .join("Cargo.lock");
    let mut cmd = cargo(b)?;
    cmd.current_dir(root)
        .args(["build", "--lib", "--offline", "--message-format=json"])
        .args(&b.cx.build_args)
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--target-dir")
        .arg(b.dir.join("lib"))
        .env("CARGO_BUILD_BUILD_DIR", b.dir.join("lib"));
    if lock.exists() {
        cmd.arg("--locked");
    } else {
        // older cargo ignores resolver.lockfile-path and would edit the checkout.
        let version = b.run(cargo(b)?.current_dir(root).arg("--version"))?;
        let mut parts = version.split_whitespace().nth(1).unwrap_or("").split('.');
        if parts.next() != Some("1")
            || parts
                .next()
                .and_then(|v| v.parse::<u32>().ok())
                .is_none_or(|v| v < 97)
        {
            return Err(Error(
                "a project without Cargo.lock requires cargo 1.97 or newer".into(),
            ));
        }
        cmd.env("CARGO_RESOLVER_LOCKFILE_PATH", b.dir.join("Cargo.lock"));
    }
    for line in b.run(&mut cmd)?.lines() {
        let message: Value = serde_json::from_str(line).map_err(|e| Error(e.to_string()))?;
        if message["reason"] == "compiler-artifact"
            && let Some(path) = message["manifest_path"].as_str()
            && Path::new(path).canonicalize().map_err(io)? == manifest
            && let Some(name) = message["target"]["name"].as_str()
            && let Some(paths) = message["filenames"].as_array()
            && let Some(rlib) = paths
                .iter()
                .filter_map(Value::as_str)
                .find(|s| s.ends_with(".rlib"))
        {
            return Ok((name.to_string(), rlib.into()));
        }
    }
    Err(Error(
        "select a Cargo.toml with a rust library target".into(),
    ))
}

pub(super) fn compile(b: &Build<'_>, output: &Path) -> Result<()> {
    let mut cmd = cargo(b)?;
    let probe = b.dir.join("probe-crate");
    fs::create_dir(&probe).map_err(io)?;
    fs::write(
        probe.join("Cargo.toml"),
        r#"[workspace]
[package]
name = "probe"
version = "0.0.0"
edition = "2024"
[[bin]]
name = "probe"
path = "probe.rs"
"#,
    )
    .map_err(io)?;
    for name in ["probe.rs", "hunin.rs"] {
        fs::copy(b.entry.with_file_name(name), probe.join(name)).map_err(io)?;
    }
    cmd.current_dir(&probe)
        .args(["rustc", "--offline"])
        .arg("--target-dir")
        .arg(probe.join("target"))
        .arg("--");
    for lib in &b.cx.libraries {
        let path = if lib.is_dir() {
            lib.join("Cargo.toml")
        } else {
            lib.clone()
        };
        let (name, rlib) = library(b, &path)?;
        let deps = rlib
            .parent()
            .ok_or_else(|| Error("missing rust dependency location".into()))?
            .join("deps");
        cmd.arg("--extern")
            .arg(format!("{name}={}", rlib.display()))
            .arg("-L")
            .arg(format!("dependency={}", deps.display()));
    }
    b.run(&mut cmd)?;
    fs::copy(
        probe.join("target/debug").join(output.file_name().unwrap()),
        output,
    )
    .map_err(io)?;
    Ok(())
}
