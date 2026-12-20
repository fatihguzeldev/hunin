//! resolve an explicitly selected checkout without running project code.
use super::{Config, Result, runtime, text};
use hunin_runtimes::{
    context::{Context, compiled, loader},
    sdk,
};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn missing(key: &str, choices: impl serde::Serialize, why: &str) -> Value {
    json!({"status":"incomplete","missing":[key],"reasons":[why],"data":{"choices":{(key):choices}}})
}

fn markers(lang: &str) -> &'static [&'static str] {
    match lang {
        "python" => &[
            "pyproject.toml",
            "setup.py",
            ".venv",
            "venv",
            "requirements.txt",
        ],
        "javascript" | "typescript" | "browser" => &["package.json", "deno.json", "deno.jsonc"],
        "ruby" => &["Gemfile"],
        "php" => &["composer.json"],
        "go" => &["go.mod", "go.work"],
        "rust" => &["Cargo.toml"],
        "java" => &["pom.xml", "build.gradle", "build.gradle.kts"],
        "c" | "cpp" => &["CMakeLists.txt", "Makefile"],
        _ => &[],
    }
}

fn targets(root: &Path, lang: &str) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut dirs = vec![PathBuf::new()];
    let mut budget = 4096;
    while let Some(dir) = dirs.pop() {
        let path = root.join(&dir);
        let mut match_dir = markers(lang).iter().any(|file| path.join(file).exists());
        for item in fs::read_dir(&path)? {
            if budget == 0 {
                return Err("too many entries for discovery, select a target explicitly (use . for the root)".into());
            }
            budget -= 1;
            let item = item?;
            let name = item.file_name();
            let label = name.to_string_lossy();
            if lang == "csharp" && label.ends_with(".csproj") {
                match_dir = true
            }
            if (dir.as_os_str().is_empty()
                || matches!(
                    dir.to_str(),
                    Some("services" | "packages" | "apps" | "crates" | "modules")
                ))
                && !label.starts_with('.')
                && !matches!(
                    label.as_ref(),
                    "node_modules"
                        | "vendor"
                        | "dist"
                        | "target"
                        | "build"
                        | "venv"
                        | "bin"
                        | "obj"
                )
                && item.file_type()?.is_dir()
            {
                dirs.push(dir.join(name));
            }
        }
        if match_dir {
            found.push(if dir.as_os_str().is_empty() {
                ".".into()
            } else {
                dir
            });
        }
    }
    found.sort();
    Ok(found)
}

pub(in crate::sidecar) fn environments(root: &Path, runtime: &str) -> Vec<PathBuf> {
    let names: &[&str] = if runtime == "pypy" {
        &["pypy3", "pypy", "python"]
    } else {
        &["python", "python3"]
    };
    [".venv", "venv"]
        .into_iter()
        .filter_map(|name| {
            let dir = root
                .join(name)
                .join(if cfg!(windows) { "Scripts" } else { "bin" });
            names
                .iter()
                .map(|n| dir.join(format!("{n}{}", env::consts::EXE_SUFFIX)))
                .find(|p| runtime::executable(p))
        })
        .collect()
}

pub(in crate::sidecar) fn preview(config: &Config, d: &Value) -> Result<Value> {
    let lang = text(d, "language")?;
    let browser = d.get("browser").map(|_| text(d, "browser")).transpose()?;
    if lang == "browser" && browser.is_none() {
        return Ok(missing(
            "browser",
            ["chromium", "firefox"],
            "select an SDK browser",
        ));
    }
    let rt = d.get("runtime").map(|_| text(d, "runtime")).transpose()?;
    let target = sdk::describe(lang, rt, browser)?;
    let language = target.language;
    let mut cx: Context = serde_json::from_value(d["context"].clone())?;
    if !cx.root.is_absolute() || !cx.root.is_dir() {
        return Ok(missing(
            "root",
            Vec::<String>::new(),
            "supply the absolute checkout directory",
        ));
    }
    if cx.target.is_none() {
        let choices = targets(&cx.root, language)?;
        if choices.len() > 1 || choices.first().is_some_and(|p| p != Path::new(".")) {
            return Ok(missing(
                "target",
                choices,
                "choose the component to measure, or . for the root",
            ));
        }
    }
    cx.resolve_paths()?;
    let name = match target.runtime {
        Some(name) => name,
        None if language == "python" => "python",
        None => {
            return Ok(missing(
                "runtime",
                target.runtimes,
                "choose the runtime used by the application",
            ));
        }
    };
    let rt: sdk::Runtime = serde_json::from_value(json!(name))?;
    let path = env::var_os("PATH").unwrap_or_default();
    if let Some(browser) = browser {
        runtime::browser(config, &path, browser)?;
    }
    if language == "browser"
        && (cx.config.is_some()
            || !cx.sources.is_empty()
            || !cx.modules.is_empty()
            || !cx.libraries.is_empty())
    {
        return Err("browser contexts use bootstrap for a local javascript bundle".into());
    }
    let builds = matches!(
        rt,
        sdk::Runtime::Executable | sdk::Runtime::Java | sdk::Runtime::Dotnet
    );
    if builds {
        if !cx.build.is_empty()
            && cx.compiler.is_some()
            && cx
                .compiler
                .as_ref()
                .is_some_and(|p| p.as_os_str() != std::ffi::OsStr::new(&cx.build[0]))
        {
            return Err("specify the build tool only once".into());
        }
        if cx.compiler.is_none() {
            let cmd = cx
                .build
                .first()
                .map(String::as_str)
                .unwrap_or_else(|| compiled::compiler(language));
            let tool = if Path::new(cmd).components().count() > 1 {
                cx.root.join(cmd)
            } else {
                runtime::find(&path, &[cmd]).ok_or_else(|| format!("compiler not found: {cmd}"))?
            };
            cx.compiler = Some(tool);
        }
        if !runtime::executable(cx.compiler.as_deref().unwrap()) {
            return Err("compiler is not executable".into());
        }
        if !cx.build.is_empty() {
            cx.build[0] = cx
                .compiler
                .as_ref()
                .unwrap()
                .to_str()
                .ok_or("invalid compiler path")?
                .to_owned();
        }
        compiled::discover(&mut cx, language)?;
    } else {
        if !cx.build.is_empty() || !cx.build_args.is_empty() || cx.compiler.is_some() {
            return Err("build settings require a compiled SDK".into());
        }
        if language != "browser" {
            loader::discover(&mut cx, name)?;
        }
    }
    if rt == sdk::Runtime::Executable {
        if cx.executable.is_some() {
            return Err("use compiler to select a native build tool".into());
        }
    } else {
        if cx.executable.is_none() && language == "python" && !config.runtimes.contains_key(name) {
            let choices = environments(&cx.root, name);
            if choices.len() > 1 {
                return Ok(missing(
                    "environment",
                    choices,
                    "choose a Python interpreter",
                ));
            }
            cx.executable = choices.into_iter().next();
        }
        if cx.executable.is_none() {
            cx.executable = Some(runtime::loader(config, &path, name, rt)?);
        }
        if !runtime::executable(cx.executable.as_deref().unwrap()) {
            return Err("context executable is unavailable".into());
        }
    }
    if cx.xdebug_extension.is_some() && rt != sdk::Runtime::Php {
        return Err("xdebug requires PHP".into());
    }
    cx.resolve_paths()?;
    cx.environment()?;
    Ok(super::super::complete(
        json!({"language":language,"runtime":name,"context":cx,"effects":{"runs":0,"build_on_run":builds,"dependency_install":false}}),
    ))
}
