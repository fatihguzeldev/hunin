pub(crate) mod page;
use super::{Output::File, PREPARED, Provider};
use anyhow::{Result, bail};
use std::{path::Path, process::Command};
pub(super) fn providers() -> impl Iterator<Item = Provider> {
    [
        #[cfg(target_os="macos")]
        Provider {
            id:"safari.timeline", output:super::Output::Stream("safari.jsonl"),
            scope:"WebKit Performance Timeline in one automation document through load. Process metrics identify the Node coordinator only.",
            setup:"Uses a new visible Safari WebDriver session and isolated loopback page. Requires existing automation permission. Starts /usr/bin/safaridriver, validates its listener via /usr/sbin/lsof and /bin/ps, and deletes only the created session. Reads body.innerText and up to 4096 buffered timing entries. Earlier evictions unknown. Does not sample JS CPU or terminate Safari.",
            modes: PREPARED,
            hold: true,
        },
        Provider {
            id: "chromium.trace",
            output: File("trace.json", "chromium-trace"),
            scope: "browser startup trace including unrelated contexts",
            setup: "Chromium startup tracing of DevTools timeline, loading, User Timing and V8 with CPU sampling. Isolated user data and JSON output.",
            modes: PREPARED,
            hold: false,
        },
        Provider {
            id: "firefox.profile",
            output: File("firefox.json", "firefox-profiler"),
            scope: "Gecko profiler startup through shutdown",
            setup: "MOZ_PROFILER_STARTUP and shutdown export in a fresh profile. Gecko format support depends on version.",
            modes: PREPARED,
            hold: false,
        },
    ].into_iter()
}
pub(crate) fn safari_service() -> Option<std::path::PathBuf> {
    let service = "WebDriver.framework/Versions/A/XPCServices/com.apple.WebDriver.HTTPService.xpc/Contents/MacOS/com.apple.WebDriver.HTTPService";
    [
        "/System/Library/PrivateFrameworks",
        "/System/Cryptexes/App/System/Library/StagedFrameworks/Safari",
    ]
    .iter()
    .find_map(|path| Path::new(path).join(service).canonicalize().ok())
}
pub(super) fn prepare(
    id: &str,
    cmd: &mut Command,
    dir: &Path,
    args: &mut Vec<String>,
) -> Result<()> {
    match id {
        "safari.timeline" => {
            let helper = dir.join("safari.cjs");
            std::fs::write(&helper, include_str!("safari.cjs"))?;
            args.insert(0, helper.display().to_string());
            cmd.env_remove("NODE_OPTIONS")
                .env_remove("NODE_USE_ENV_PROXY")
                .env("HUNIN_SAFARI_TIMELINE", dir.join("safari.jsonl"))
                .env(
                    "HUNIN_SAFARI_SERVICE",
                    safari_service().ok_or_else(|| anyhow::anyhow!("No Apple HTTP service"))?,
                );
        }
        "chromium.trace" => args
            .splice(
                0..0,
                [
                    concat!(
                        "--trace-startup=devtools.timeline,loading,blink.user_timing,v8,",
                        "disabled-by-default-v8.cpu_profiler,disabled-by-default-devtools.timeline"
                    )
                    .into(),
                    "--trace-startup-format=json".into(),
                    format!("--trace-startup-file={}", dir.join("trace.json").display()),
                    format!("--user-data-dir={}", dir.join("browser").display()),
                ],
            )
            .for_each(drop),
        "firefox.profile" => {
            std::fs::create_dir(dir.join("browser"))?;
            cmd.env("MOZ_PROFILER_STARTUP", "1")
                .env("MOZ_PROFILER_SHUTDOWN", dir.join("firefox.json"));
            args.splice(
                0..0,
                [
                    "-no-remote".into(),
                    "-profile".into(),
                    dir.join("browser").display().to_string(),
                ],
            );
        }
        _ => bail!("unregistered browser source"),
    }
    Ok(())
}
