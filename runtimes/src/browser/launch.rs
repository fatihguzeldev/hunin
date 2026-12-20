use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use hunin_core::execution::PreparedLaunch;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::BrowserKind;
use crate::{Error, Result, artifact::bounded_file};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrowserTargets {
    pub pid: u32,
    pub processes: Vec<Value>,
    pub targets: Vec<Value>,
    pub version: Value,
}

pub struct PreparedBrowser {
    pub kind: BrowserKind,
    pub launch: PreparedLaunch,
    pub profile_path: PathBuf,
    pub report_path: PathBuf,
    pub targets_path: PathBuf,
    #[cfg(target_os = "macos")]
    safari_scripts: Vec<Value>,
    pub sdk_output: bool,
}

fn stage_helper(kind: BrowserKind, area: &Path) -> std::io::Result<PathBuf> {
    let directory = area.join("browser");
    fs::create_dir(&directory)?;
    let files = [
        (
            "browser.cjs",
            include_str!("../../helpers/browser/browser.cjs"),
        ),
        match kind {
            BrowserKind::Chromium => (
                "chromium.cjs",
                include_str!("../../helpers/browser/chromium.cjs"),
            ),
            BrowserKind::Firefox => (
                "firefox.cjs",
                include_str!("../../helpers/browser/firefox.cjs"),
            ),
            #[cfg(target_os = "macos")]
            BrowserKind::Safari => (
                "safari.cjs",
                include_str!("../../helpers/browser/safari.cjs"),
            ),
        },
        ("rpc.cjs", include_str!("../../helpers/browser/rpc.cjs")),
        ("tools.cjs", include_str!("../../helpers/browser/tools.cjs")),
        (
            "webdriver.cjs",
            include_str!("../../helpers/browser/webdriver.cjs"),
        ),
    ];
    if let Err(error) = crate::artifact::stage_helpers(&directory, &files) {
        let _ = fs::remove_dir(&directory);
        return Err(error);
    }
    Ok(directory.join("browser.cjs"))
}

pub fn prepare(
    kind: BrowserKind,
    browser: &Path,
    node: &Path,
    driver: Option<&Path>,
    workload: &Path,
    area: &Path,
) -> Result<PreparedBrowser> {
    if ![browser, node, workload, area]
        .iter()
        .all(|p| p.is_absolute())
    {
        return Err(Error("browser preparation needs absolute paths".into()));
    }
    if !fs::symlink_metadata(area)
        .map_err(|e| Error(e.to_string()))?
        .file_type()
        .is_dir()
    {
        return Err(Error(
            "browser area must be an owned directory, not a symlink".into(),
        ));
    }
    let area = fs::canonicalize(area).map_err(|e| Error(e.to_string()))?;
    let workload = fs::canonicalize(workload).map_err(|e| Error(e.to_string()))?;
    let browser = fs::canonicalize(browser).map_err(|e| Error(e.to_string()))?;
    let node = fs::canonicalize(node).map_err(|e| Error(e.to_string()))?;
    if kind == BrowserKind::Firefox && driver.is_none() {
        return Err(Error(
            "firefox requires an explicit matching geckodriver".into(),
        ));
    }
    #[cfg(target_os = "macos")]
    if kind == BrowserKind::Safari && driver.is_none() {
        return Err(Error(
            "Safari requires the explicit bundled safaridriver".into(),
        ));
    }
    let helper = stage_helper(kind, &area).map_err(|e| Error(e.to_string()))?;
    let kind_name = match kind {
        BrowserKind::Chromium => "chromium",
        BrowserKind::Firefox => "firefox",
        #[cfg(target_os = "macos")]
        BrowserKind::Safari => "safari",
    };
    let driver = driver
        .map(fs::canonicalize)
        .transpose()
        .map_err(|e| Error(e.to_string()))?
        .unwrap_or_default();
    Ok(PreparedBrowser {
        kind,
        launch: PreparedLaunch {
            program: node,
            args: vec![
                helper.to_string_lossy().into_owned(),
                kind_name.into(),
                browser.to_string_lossy().into_owned(),
                driver.to_string_lossy().into_owned(),
                workload.to_string_lossy().into_owned(),
                area.to_string_lossy().into_owned(),
            ],
            directory: area.clone(),
            environment: BTreeMap::from([
                ("TMPDIR".into(), area.to_string_lossy().into_owned()),
                ("TMP".into(), area.to_string_lossy().into_owned()),
                ("TEMP".into(), area.to_string_lossy().into_owned()),
                ("HUNIN_FINALIZE_GATE".into(), "1".into()),
                ("HUNIN_CONTROL_PROTOCOL".into(), "nonce-start-lines".into()),
            ]),
            stdout_limit: 64 * 1024,
        },
        profile_path: area.join("browser-profile.json"),
        report_path: area.join("browser-report.json"),
        targets_path: area.join("browser-targets.json"),
        #[cfg(target_os = "macos")]
        safari_scripts: vec![],
        sdk_output: false,
    })
}

impl PreparedBrowser {
    /// stage a standalone classic bundle in private scratch. the driver loads
    /// it into the selected page after release, before starting the profiler.
    pub fn configure_project(&mut self, path: &Path) -> Result<()> {
        if !matches!(self.kind, BrowserKind::Chromium | BrowserKind::Firefox) {
            return Err(Error(
                "browser bootstrap requires chromium or firefox".into(),
            ));
        }
        if !path.is_absolute() {
            return Err(Error("browser bootstrap path must be absolute".into()));
        }
        let path = path.canonicalize().map_err(|e| Error(e.to_string()))?;
        // match the source identity budget of both browser collectors.
        let bytes = bounded_file(&path, 512 * 1024)?;
        let source = std::str::from_utf8(&bytes)
            .map_err(|_| Error("browser bootstrap must be utf8 javascript".into()))?;
        let area = self
            .profile_path
            .parent()
            .ok_or_else(|| Error("missing browser area".into()))?;
        crate::artifact::stage_helpers(area, &[("project.js", source)])
            .map_err(|e| Error(e.to_string()))?;
        self.launch.args.push(crate::source_maps::digest(&bytes));
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub fn instrument_safari_script(
        &mut self,
        source: &Path,
        compiler_node: &Path,
        babel_root: &Path,
        stop: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<()> {
        use std::{fs::OpenOptions, io::Write};

        if self.kind != BrowserKind::Safari || self.safari_scripts.len() >= 16 {
            return Err(Error(
                "Safari instrumentation requires a Safari collector and at most 16 scripts".into(),
            ));
        }
        let source = fs::canonicalize(source).map_err(|e| Error(e.to_string()))?;
        let index = self.safari_scripts.len();
        let area = &self.launch.directory;
        let output = area.join(format!("safari-script-{index}.js"));
        let binding = area.join(format!("safari-script-{index}.json"));
        super::safari::instrument_cancellable(
            compiler_node,
            babel_root,
            &source,
            &output,
            &binding,
            area,
            stop,
        )?;
        self.safari_scripts
            .push(serde_json::json!({"original":source,"instrumented":output,"binding":binding}));
        let config = area.join("safari-scripts.json");
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&config)
            .map_err(|e| Error(e.to_string()))?;
        file.write_all(
            &serde_json::to_vec(&self.safari_scripts).map_err(|e| Error(e.to_string()))?,
        )
        .map_err(|e| Error(e.to_string()))?;
        file.sync_all().map_err(|e| Error(e.to_string()))?;
        self.launch.environment.insert(
            "HUNIN_SAFARI_SCRIPTS".into(),
            config.to_string_lossy().into_owned(),
        );
        Ok(())
    }
    /// explicit target environment and declared filesystem inputs/outputs, not a sandbox.
    pub fn configure(
        &mut self,
        environment: &BTreeMap<String, String>,
        read_paths: &[PathBuf],
        write_paths: &[PathBuf],
    ) -> Result<()> {
        for (key, value) in environment {
            if key.is_empty() || key.contains(['=', '\0']) || value.contains('\0') {
                return Err(Error("invalid browser environment key/value".into()));
            }
            if key.to_ascii_uppercase().starts_with("HUNIN_")
                || self.launch.environment.keys().any(|owned| {
                    if cfg!(windows) {
                        owned.eq_ignore_ascii_case(key)
                    } else {
                        owned == key
                    }
                })
            {
                return Err(Error(format!(
                    "browser environment {key} is owned by its collector"
                )));
            }
        }
        let paths = read_paths.iter().chain(write_paths);
        for path in paths {
            if !path.is_absolute() {
                return Err(Error("browser filesystem paths must be absolute".into()));
            }
            fs::canonicalize(path).map_err(|e| Error(e.to_string()))?;
        }
        self.launch.environment.extend(environment.clone());
        Ok(())
    }
    /// an agent-prepared module may supply page input and consume page output.
    pub fn configure_driver(&mut self, path: &Path) -> Result<()> {
        if !path.is_absolute() {
            return Err(Error("browser driver path must be absolute".into()));
        }
        let path = fs::canonicalize(path).map_err(|e| Error(e.to_string()))?;
        let bytes = bounded_file(&path, 1024 * 1024)?;
        self.launch.environment.insert(
            "HUNIN_BROWSER_DRIVER".into(),
            path.to_string_lossy().into_owned(),
        );
        self.launch.environment.insert(
            "HUNIN_BROWSER_DRIVER_SHA256".into(),
            crate::source_maps::digest(&bytes),
        );
        Ok(())
    }
    pub fn targets(&self) -> Result<BrowserTargets> {
        serde_json::from_slice(&bounded_file(&self.targets_path, 1024 * 1024)?)
            .map_err(|e| Error(e.to_string()))
    }
}
