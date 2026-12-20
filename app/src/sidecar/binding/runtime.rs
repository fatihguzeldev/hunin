//! resolve only known SDK loaders. preserve the path used to enter a virtual environment.
use super::{Config, ProbePlan, Result, Value, text};
use crate::probe::Browser;
use hunin_runtimes::{browser::BrowserKind, sdk::Runtime};
use std::{
    env,
    ffi::OsStr,
    path::{Path, PathBuf},
};

pub(super) fn executable(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let Ok(info) = path.metadata() else {
        return false;
    };
    if !info.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        info.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    {
        // app execution aliases without a backing program cannot be pinned.
        info.len() > 0 && path.canonicalize().is_ok()
    }
}

pub(super) fn find(path: &OsStr, names: &[&str]) -> Option<PathBuf> {
    env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| {
            names.iter().map(move |name| {
                let path = dir.join(name);
                #[cfg(windows)]
                if !name.to_ascii_lowercase().ends_with(".exe") {
                    return dir.join(format!("{name}.exe"));
                }
                path
            })
        })
        .find(|file| executable(file))
}

#[cfg(target_os = "macos")]
fn browser_installation(name: &str) -> Option<PathBuf> {
    let paths: &[&str] = if name == "chromium" {
        &[
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ]
    } else {
        &["/Applications/Firefox.app/Contents/MacOS/firefox"]
    };
    paths.iter().map(PathBuf::from).find(|p| executable(p))
}

#[cfg(windows)]
fn browser_installation(name: &str) -> Option<PathBuf> {
    let file = if name == "chromium" {
        r"Google\Chrome\Application\chrome.exe"
    } else {
        r"Mozilla Firefox\firefox.exe"
    };
    ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(env::var_os)
        .map(|dir| PathBuf::from(dir).join(file))
        .find(|p| executable(p))
}

pub(super) fn browser(config: &Config, path: &OsStr, name: &str) -> Result<Browser> {
    let (kind, names): (BrowserKind, &[&str]) = match name {
        "chromium" => (
            BrowserKind::Chromium,
            &[
                "chromium",
                "chromium-browser",
                "google-chrome",
                "google-chrome-stable",
                "chrome",
            ],
        ),
        "firefox" => (BrowserKind::Firefox, &["firefox", "firefox-esr"]),
        _ => return Err("unsupported browser SDK target".into()),
    };
    if let Some(b) = config.browsers.get(name) {
        if b.kind != kind
            || !executable(&b.executable)
            || kind == BrowserKind::Firefox && !b.driver.as_deref().is_some_and(executable)
        {
            return Err(format!("check configured {name} executable and driver").into());
        }
        return Ok(b.clone());
    }
    let found = find(path, names);
    #[cfg(any(target_os = "macos", windows))]
    let found = found.or_else(|| browser_installation(name));
    let executable = found.ok_or_else(|| format!("install {name} or configure browsers.{name}"))?;
    let driver = if kind == BrowserKind::Firefox {
        Some(
            find(path, &["geckodriver"])
                .ok_or("install geckodriver on PATH or configure browsers.firefox")?,
        )
    } else {
        None
    };
    Ok(Browser {
        kind,
        executable,
        driver,
        #[cfg(target_os = "macos")]
        safari_scripts: vec![],
        #[cfg(target_os = "macos")]
        babel_root: None,
        #[cfg(target_os = "macos")]
        babel_node: None,
    })
}

pub(in crate::sidecar) fn probe(
    config: &Config,
    item: &Value,
    workload: PathBuf,
) -> Result<ProbePlan> {
    let path = env::var_os("PATH").unwrap_or_default();
    resolve(config, item, workload, &path)
}

pub(super) fn loader(
    config: &Config,
    path: &OsStr,
    name: &str,
    runtime: Runtime,
) -> Result<PathBuf> {
    let executable = if let Some(file) = config.runtimes.get(name) {
        if !executable(file) {
            return Err(format!("check configured runtimes.{name}").into());
        }
        file.clone()
    } else {
        let names: &[&str] = match runtime {
            Runtime::Python if cfg!(windows) => &["python", "python3"],
            Runtime::Python => &["python3", "python"],
            Runtime::Pypy => &["pypy3", "pypy"],
            _ => &[name],
        };
        find(path, names)
            .ok_or_else(|| format!("install {name} on PATH or configure runtimes.{name}"))?
    };
    Ok(executable)
}

impl crate::sidecar::Server {
    /// inspect paths using the same resolution policy as staged probes. do
    /// not run a tool, create project state or assume profiler permissions.
    pub fn host_tools(&self) -> Value {
        let path = env::var_os("PATH").unwrap_or_default();
        let mut tools = serde_json::json!({});
        let mut add = |name: &str, found: Result<PathBuf>| {
            tools[name] = match found {
                Ok(p) => serde_json::json!({"path":p}),
                Err(e) => serde_json::json!({"issue":e.to_string()}),
            }
        };
        for (name, runtime) in [
            ("node", Runtime::Node),
            ("bun", Runtime::Bun),
            ("deno", Runtime::Deno),
            ("python", Runtime::Python),
            ("pypy", Runtime::Pypy),
            ("ruby", Runtime::Ruby),
            ("php", Runtime::Php),
            ("java", Runtime::Java),
            ("dotnet", Runtime::Dotnet),
        ] {
            add(name, loader(&self.config, &path, name, runtime));
        }
        for name in ["chromium", "firefox"] {
            add(
                name,
                browser(&self.config, &path, name).map(|b| b.executable),
            );
        }
        for name in [
            "go",
            "javac",
            "rustc",
            #[cfg(windows)]
            "cl",
            #[cfg(unix)]
            "cc",
            #[cfg(target_os = "linux")]
            "perf",
            #[cfg(target_os = "macos")]
            "safaridriver",
        ] {
            add(
                name,
                find(&path, &[name]).ok_or_else(|| format!("install {name} on PATH").into()),
            );
        }
        tools
    }
}

fn resolve(config: &Config, item: &Value, workload: PathBuf, path: &OsStr) -> Result<ProbePlan> {
    let name = text(item, "runtime")?;
    let runtime: Runtime = serde_json::from_value(item["runtime"].clone())?;
    let context = item
        .get("context")
        .cloned()
        .map(serde_json::from_value::<Box<hunin_runtimes::context::Context>>)
        .transpose()?;
    let executable = if let Some(cx) = &context {
        if runtime == Runtime::Executable {
            cx.compiler.clone().ok_or("missing compiler")?
        } else {
            cx.executable.clone().ok_or("missing context runtime")?
        }
    } else if runtime == Runtime::Executable {
        if !executable(&workload) {
            return Err("expected an executable SDK build".into());
        }
        workload.clone()
    } else {
        loader(config, path, name, runtime)?
    };
    let browser = item["browser"]
        .as_str()
        .map(|name| browser(config, path, name))
        .transpose()?;
    Ok(ProbePlan {
        runtime,
        executable,
        workload,
        profile: browser.is_some(),
        browser,
        xdebug_extension: context.as_ref().and_then(|cx| cx.xdebug_extension.clone()),
        context,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn binary(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(format!("{name}{}", env::consts::EXE_SUFFIX));
        fs::write(&path, "fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        path
    }

    #[test]
    fn lookup_uses_only_absolute_path_entries_and_explicit_overrides_win() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut config: Config = serde_json::from_value(json!({"data_root":root})).unwrap();
        let workspace = json!({"runtime":"python"});
        let path = env::join_paths([Path::new(""), Path::new("."), root]).unwrap();
        let load = |c: &Config| resolve(c, &workspace, root.join("probe.py"), &path);
        assert!(load(&config).is_err());
        let exe = binary(root, "python3");
        assert_eq!(load(&config).unwrap().executable, exe);
        let custom = binary(root, "custom-python");
        config.runtimes.insert("python".into(), custom.clone());
        assert_eq!(load(&config).unwrap().executable, custom);
        fs::remove_file(custom).unwrap();
        assert!(load(&config).is_err());
        let built = binary(root, "probe");
        let plan = resolve(
            &config,
            &json!({"runtime":"executable"}),
            built.clone(),
            OsStr::new(""),
        )
        .unwrap();
        assert_eq!(plan.executable, built);
    }

    #[test]
    fn browser_probes_resolve_the_browser_and_its_driver_without_launching() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut config: Config = serde_json::from_value(json!({"data_root":root})).unwrap();
        let path = env::join_paths([root]).unwrap();
        let node = binary(root, "node");
        let chrome = binary(root, "chrome");
        let mut item = json!({"runtime":"node","browser":"chromium"});
        let plan = resolve(&config, &item, root.join("probe.html"), &path).unwrap();
        assert_eq!(plan.executable, node);
        assert_eq!(plan.browser.unwrap().executable, chrome);
        item["browser"] = json!("firefox");
        let firefox = binary(root, "firefox");
        assert!(resolve(&config, &item, root.join("probe.html"), &path).is_err());
        let driver = binary(root, "geckodriver");
        let mut browser = resolve(&config, &item, root.join("probe.html"), &path)
            .unwrap()
            .browser
            .unwrap();
        assert_eq!(browser.executable, firefox);
        assert_eq!(browser.driver, Some(driver));
        let custom = binary(root, "custom-firefox");
        browser.executable = custom.clone();
        config.browsers.insert("firefox".into(), browser);
        let plan = resolve(&config, &item, root.join("probe.html"), &path).unwrap();
        assert_eq!(plan.browser.unwrap().executable, custom);
    }
}
