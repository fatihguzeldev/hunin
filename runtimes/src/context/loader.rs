//! resolve existing project inputs without importing code or updating dependencies.
use super::Context;
use crate::{Error, Result, artifact::stage_helpers, sdk::Runtime};
use hunin_core::execution::PreparedLaunch;
use std::path::Path;

pub fn discover(cx: &mut Context, runtime: &str) -> Result<()> {
    if !cx.modules.is_empty() && !matches!(runtime, "python" | "pypy") {
        return Err(Error("module origin checks require python or pypy".into()));
    }
    if !cx.libraries.is_empty()
        || !cx.build.is_empty()
        || !cx.build_args.is_empty()
        || cx.compiler.is_some()
    {
        return Err(Error(
            "use a compiled target for build and link settings".into(),
        ));
    }
    if cx.sources.iter().any(|p| !p.is_dir()) {
        return Err(Error("expected source directories".into()));
    }
    if cx.config.is_some() && !matches!(runtime, "deno" | "bun" | "ruby" | "php") {
        return Err(Error(
            "unsupported loader config, select a bootstrap or built entry".into(),
        ));
    }
    let track = match runtime {
        "python" | "pypy" => {
            if cx.sources.is_empty() {
                let src = cx.root.join("src");
                if src.is_dir() {
                    cx.sources.push(src);
                }
                cx.sources.push(cx.root.clone());
            }
            &[
                "pyproject.toml",
                "uv.lock",
                "poetry.lock",
                "requirements.txt",
            ][..]
        }
        "ruby" => {
            if cx.sources.is_empty() && cx.root.join("lib").is_dir() {
                cx.sources.push(cx.root.join("lib"));
            }
            if cx.config.is_none() && cx.root.join("Gemfile").is_file() {
                cx.config = Some(cx.root.join("Gemfile"));
            }
            if let Some(gemfile) = &cx.config {
                let lock = if gemfile.ends_with("gems.rb") {
                    gemfile.with_file_name("gems.locked")
                } else {
                    gemfile.with_added_extension("lock")
                };
                if lock.is_file() && !cx.inputs.contains(&lock) {
                    cx.inputs.push(lock);
                }
            }
            &[][..]
        }
        "php" => {
            let autoload = cx.root.join("vendor/autoload.php");
            if cx.bootstrap.is_none() && autoload.is_file() {
                cx.bootstrap = Some(autoload);
            }
            &["composer.json", "composer.lock"][..]
        }
        "node" => &[
            "package.json",
            "package-lock.json",
            "pnpm-lock.yaml",
            "yarn.lock",
            ".pnp.cjs",
        ][..],
        "bun" => {
            if cx.config.is_none() && cx.root.join("tsconfig.json").is_file() {
                cx.config = Some(cx.root.join("tsconfig.json"));
            }
            &["package.json", "bun.lock", "bun.lockb", "bunfig.toml"][..]
        }
        "deno" => {
            if cx.config.is_none() {
                let mut files = ["deno.json", "deno.jsonc"]
                    .map(|p| cx.root.join(p))
                    .into_iter()
                    .filter(|p| p.is_file());
                let config = files.next();
                if files.next().is_some() {
                    return Err(Error("select a deno config".into()));
                }
                cx.config = config;
            }
            &["package.json", "deno.lock"][..]
        }
        _ => return Err(Error("unknown interpreted loader".into())),
    };
    for file in track {
        let path = cx.root.join(file);
        if path.is_file() && !cx.inputs.contains(&path) {
            cx.inputs.push(path);
        }
    }
    Ok(())
}

fn text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| Error("expected utf8 loader path".into()))
}

fn stage(area: &Path, helper: (&str, &str), settings: serde_json::Value) -> Result<()> {
    stage_helpers(area, &[("project.json", &settings.to_string()), helper])
        .map_err(|e| Error(e.to_string()))
}

/// apply the same project settings after preparing either an sdk or a profiler.
pub fn configure(
    cx: &Context,
    runtime: Runtime,
    launch: &mut PreparedLaunch,
    area: &Path,
) -> Result<()> {
    let args = &mut launch.args;
    match runtime {
        Runtime::Python | Runtime::Pypy => {
            // the script argument can have arbitrary arguments of its own. put
            // the switch before it and leave the user's argv intact.
            let next = match args.first().map(String::as_str) {
                Some("-B") => 2,
                Some(_) => 1,
                None => return Err(Error("expected a python launch".into())),
            };
            if args.len() <= next {
                return Err(Error("missing python entry".into()));
            }
            let settings = serde_json::json!({
                "sources": cx.sources, "bootstrap": cx.bootstrap, "modules": cx.modules,
                "script": args.get(next + 3).is_some_and(|s| s == "--script")
            });
            stage(
                area,
                (
                    "hunin-project.py",
                    include_str!("../../helpers/python_context.py"),
                ),
                settings,
            )?;
            args.insert(next, "--project".into());
        }
        Runtime::Ruby => {
            if let Some(gemfile) = &cx.config {
                launch.environment.extend([
                    ("BUNDLE_GEMFILE".into(), text(gemfile)?),
                    ("BUNDLE_FROZEN".into(), "true".into()),
                    ("BUNDLE_AUTO_INSTALL".into(), "false".into()),
                ]);
            }
            let settings = serde_json::json!({
                "sources": cx.sources, "bootstrap": cx.bootstrap, "bundle": cx.config.is_some()
            });
            stage(
                area,
                (
                    "hunin-project.rb",
                    include_str!("../../helpers/ruby_context.rb"),
                ),
                settings,
            )?;
            args.push("--project".into());
        }
        Runtime::Php => {
            if let Some(ini) = &cx.config {
                if args.iter().any(|s| s == "-n") {
                    return Err(Error(
                        "the xdebug collector cannot use the selected php.ini".into(),
                    ));
                }
                args.splice(0..0, ["-c".into(), crate::php::php_path(ini)]);
            }
            if !cx.sources.is_empty() {
                let paths =
                    std::env::join_paths(cx.sources.iter().map(|p| crate::php::php_path(p)))
                        .map_err(|e| Error(e.to_string()))?;
                args.splice(
                    0..0,
                    [
                        "-d".into(),
                        format!("include_path={}", paths.to_string_lossy()),
                    ],
                );
            }
            if let Some(path) = &cx.bootstrap {
                args.push(crate::php::php_path(path));
            }
        }
        Runtime::Node | Runtime::Bun | Runtime::Deno => {
            if runtime == Runtime::Bun {
                args.splice(0..0, ["--no-install".into(), "--no-env-file".into()]);
                if let Some(config) = &cx.config {
                    args.insert(0, format!("--tsconfig-override={}", text(config)?));
                }
            }
            if runtime == Runtime::Deno {
                configure_deno(cx, args)?;
            }
            if let Some(path) = &cx.bootstrap {
                args.extend(["--bootstrap".to_owned(), text(path)?]);
            }
        }
        _ => return Err(Error("expected an interpreted runtime".into())),
    }
    Ok(())
}

fn configure_deno(cx: &Context, args: &mut Vec<String>) -> Result<()> {
    if args.first().is_none_or(|s| s != "run") {
        return Err(Error("expected a deno run launch".into()));
    }
    let mut flags = vec!["--cached-only".into(), "--node-modules-dir=manual".into()];
    if !args.iter().any(|v| v == "--no-prompt") {
        flags.push("--no-prompt".into());
    }
    if let Some(config) = &cx.config {
        flags.push(format!("--config={}", text(config)?));
        args.retain(|s| s != "--no-config");
    }
    let lock = cx.root.join("deno.lock");
    if cx.inputs.contains(&lock) {
        flags.extend([format!("--lock={}", text(&lock)?), "--frozen".into()]);
    } else {
        flags.push("--no-lock".into());
    }
    args.splice(1..1, flags);
    for arg in args {
        if arg.starts_with("--allow-read=") {
            for p in std::iter::once(&cx.root)
                .chain(&cx.sources)
                .chain(&cx.inputs)
                .chain(&cx.bootstrap)
            {
                let path = text(p)?;
                if path.contains(',') {
                    return Err(Error("deno grants cannot contain commas".into()));
                }
                arg.push(',');
                arg.push_str(&path);
            }
        }
        if arg.starts_with("--allow-env=") {
            arg.push_str(",HUNIN_PROJECT");
            for key in &cx.env {
                arg.push(',');
                arg.push_str(key);
            }
        }
    }
    Ok(())
}
