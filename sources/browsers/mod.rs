pub(crate) mod page;
use super::{Output::File, PREPARED, Provider};
use anyhow::{Result, bail};
use std::{path::Path, process::Command};
pub(super) fn providers() -> [Provider; 2] {
    [
        Provider {
            id: "chromium.trace",
            output: File("trace.json", "chromium-trace"),
            scope: "browser startup trace including unrelated contexts",
            setup: "Chromium --trace-startup with JSON output and isolated user data. Retains trace events.",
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
    ]
}
pub(super) fn prepare(
    id: &str,
    cmd: &mut Command,
    dir: &Path,
    args: &mut Vec<String>,
) -> Result<()> {
    match id {
        "chromium.trace" => args
            .splice(
                0..0,
                [
                    "--trace-startup".into(),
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
