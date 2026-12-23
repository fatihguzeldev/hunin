pub(crate) mod attach;
pub(crate) mod page;
mod script;
use super::{Output::File, PREPARED, Provider};
use crate::plan::file_binding;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::{path::Path, process::Command};
fn devtools_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| {
        s.len() == 32
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
    })
}
pub(super) fn providers() -> impl Iterator<Item = Provider> {
    [
        Provider {
            id: "chromium.page",
            output: super::Output::Observer("cpuprofile"),
            scope: "V8 samples of one page or nested frame default world, one dedicated worker, or a page and up to eight dedicated workers. Browser process costs remain shared.",
            setup: "Use browser_contexts for a selected page or provide the PID, browser_context port, target and loader from an authorized DevTools client and duration_ms from 100 through 30000. Use frame and frame_loader for a nested document in the page session, worker for a related target ID, or follow_workers for existing and new workers. Requires an existing IPv4 loopback listener. Worker selection enables page-local auto-attach. Debugging can perturb work and expose script URLs. Stops on document replacement. No tab discovery, evaluation, navigation, launch or termination.",
            modes: &["attach"],
            hold: false,
        },
        #[cfg(target_os="macos")]
        Provider {
            id:"safari.timeline", output:super::Output::Stream("safari.jsonl"),
            scope:"WebKit Performance Timeline in a fresh automation document. Process metrics distinguish the Node coordinator from the shared Safari application, excluding WebContent.",
            setup:"Uses a new visible Safari WebDriver session and isolated loopback page. Requires existing automation permission. Starts /usr/bin/safaridriver, validates its listener via /usr/sbin/lsof and /bin/ps, and deletes only the created session. Reads body.innerText and up to 4096 buffered timing entries. Earlier evictions unknown. Prepared mode can insert function entry events using an explicitly supplied trusted Acorn 8 parser. Does not sample JS CPU or terminate Safari.",
            modes: &["launch", "prepared"],
            hold: true,
        },
        Provider {
            id: "chromium.trace",
            output: File("trace.json", "chromium-trace"),
            scope: "browser startup trace including unrelated contexts",
            setup: "Chromium startup tracing of DevTools timeline, loading, User Timing, V8 CPU sampling, Viz and CC frame delivery events. Uses isolated user data. The native trace can retain sensitive URLs, headers and unrelated requests. Browser presentation reports do not confirm physical display. Wire totals remain unknown.",
            modes: PREPARED,
            hold: false,
        },
        Provider {
            id: "firefox.profile",
            output: File("firefox.json", "firefox-profiler"),
            scope: "Gecko main, DOM worker, compositor and renderer threads visible in the startup to shutdown export",
            setup: "MOZ_PROFILER_STARTUP at 4 ms with GeckoMain, DOM Worker, Compositor and Renderer thread filters, and shutdown export in a fresh profile. The native profile can retain sensitive URLs and unrelated requests. Shared rendering threads do not identify a page. Network counts can differ across processes. Gecko format support depends on version.",
            modes: PREPARED,
            hold: false,
        },
    ].into_iter()
}
fn safari_service() -> Option<std::path::PathBuf> {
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
                        "--trace-startup=devtools.timeline,loading,blink.user_timing,v8,viz,cc,",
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
                .env(
                    "MOZ_PROFILER_STARTUP_FILTERS",
                    "GeckoMain,DOM Worker,Compositor,Renderer",
                )
                .env("MOZ_PROFILER_STARTUP_INTERVAL", "4")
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

pub(crate) fn bind(
    plan: &Value,
    mode: &str,
    args: &[&str],
    cwd: &Path,
    seen: &BTreeSet<&str>,
    offers: &[Value],
    binding: &mut Value,
) -> Result<()> {
    if seen.contains("chromium.page") || plan.get("browser_context").is_some() {
        ensure!(
            mode == "attach"
                && seen.contains("chromium.page")
                && plan["duration_ms"]
                    .as_u64()
                    .is_some_and(|ms| (100..=30000).contains(&ms)),
            "browser_context requires chromium.page, attach mode and duration_ms between 100 and 30000"
        );
        let context = &plan["browser_context"];
        let id = |key: &str| devtools_id(&context[key]).is_some();
        ensure!(
            context["port"]
                .as_u64()
                .is_some_and(|p| (1..=65535).contains(&p))
                && id("target")
                && id("loader"),
            "browser_context needs a port, target and loader (32 uppercase hexadecimal characters each)"
        );
        let lifetime = context.get("lifetime");
        ensure!(
            lifetime.is_none_or(|v| *v == binding["target"]["lifetime"]),
            "selected Chromium process lifetime changed"
        );
        let scope = match context
            .as_object()
            .map(|object| object.len() - usize::from(lifetime.is_some()))
        {
            Some(3) => "page default world",
            Some(4) if id("worker") && context["worker"] != context["target"] => {
                "selected dedicated worker"
            }
            Some(4) if context["follow_workers"] == true => {
                "page default world and dedicated workers"
            }
            Some(4) if context["follow_workers"] == false => "page default world",
            Some(5)
                if id("frame") && id("frame_loader") && context["frame"] != context["target"] =>
            {
                "nested frame default world"
            }
            _ => bail!("select only a frame and frame_loader, a worker target, or follow_workers"),
        };
        let workers = context.get("worker").is_some() || context["follow_workers"] == true;
        binding["browser_context"] = json!({
            "selection":context, "address":"127.0.0.1", "browser":binding["target"],
            "scope":scope,
            "worker_effect":workers.then_some("Enable page-local automatic attachment to dedicated workers without waiting for a debugger. Sibling worker metadata can appear transiently. Only selected workers receive profiling commands. The page can include workers created by child frames. No worker-to-frame link is inferred."),
            "scripts":script::inputs(&binding["inputs"])?,
            "script_effect":"Retain up to 4 MiB of matching, explicitly bound JavaScript and map bytes including embedded sources. Never fetch a URL. Generated positions remain when no map is verified.",
            "effect":"At collection, verify same-user socket ownership and connect directly to the specified DevTools page. Read browser and engine versions. Enable Page, Runtime, Debugger and Profiler. Check frame and resource metadata without reading document bodies. Retain script names, URLs and CPU sample times for the selected contexts only. Debugging can pause or slow work. Other contexts may appear transiently in the protocol. Discard the profile on lost document identity. No launch, evaluation, navigation or browser termination.",
            "coverage":"From each profiler start until stop only. Up to 8 reported dedicated workers per recording. Late starts and short-lived workers may be missed. Other worlds, separate frame targets, shared document resources and unassigned samples are excluded. Frame replacement can interrupt document profiling. Shared 16 MiB protocol budget and 2 seconds for finalization."
        });
    }
    ensure!(
        [
            "browser_script",
            "browser_frame",
            "browser_worker",
            "browser_instrument"
        ]
        .iter()
        .all(|k| plan.get(*k).is_none())
            || plan.get("browser_page").is_some(),
        "additional browser inputs require browser_page"
    );
    if let Some(mark) = plan.get("browser_wait") {
        ensure!(
            mode == "prepared"
                && seen.contains("safari.timeline")
                && mark
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && s.len() <= 128),
            "browser_wait requires a named Performance mark up to 128 bytes in prepared Safari"
        );
        binding["browser_wait"] = json!({"mark":mark,"effect":"poll the new document for the named mark for up to 10 seconds after load"});
    }
    if let Some(value) = plan.get("browser_instrument") {
        let parser = Path::new(value.as_str().context("expected trusted Acorn path")?);
        ensure!(
            mode == "prepared"
                && seen.contains("safari.timeline")
                && plan.get("browser_script").is_some()
                && parser.is_absolute(),
            "browser_instrument requires a trusted absolute Acorn path, prepared Safari and browser_script"
        );
        binding["browser_instrument"] = file_binding(parser)?;
        ensure!(
            binding["browser_instrument"]["bytes"]
                .as_u64()
                .is_some_and(|n| n <= 4 << 20),
            "Acorn parser exceeds 4 MiB"
        );
    }
    if seen.contains("safari.timeline") {
        ensure!(
            matches!(mode, "prepared" | "launch")
                && args.len() == 2
                && args[1] == "{page}"
                && plan.get("browser_page").is_some()
                && plan.get("env").is_none()
                && plan.get("stdin").is_none()
                && seen
                    .iter()
                    .all(|s| matches!(*s, "process" | "sdk" | "safari.timeline"))
                && binding["peers"] == json!([])
                && plan["descendants"] != true,
            "Safari requires node and {{page}}, local browser_page and no unrelated inputs or process scopes"
        );
    }
    if plan.get("browser_page").is_some() {
        let required = |id: &str| {
            offers
                .iter()
                .any(|s| s["id"] == id && s["required"] == true && s["available"] == true)
        };
        ensure!(
            (required("sdk") || !seen.contains("sdk"))
                && (required("chromium.trace")
                    || required("firefox.profile")
                    || required("safari.timeline"))
                && args.last() == Some(&"{page}"),
            "browser_page requires one isolated browser profile and a final {{page}} argument"
        );
        binding["page_sdk"] = json!(required("sdk"));
        if required("safari.timeline") {
            let service = safari_service().context("Apple WebDriver service unavailable")?;
            let mut tools = vec![file_binding(&service)?];
            for path in [
                "/usr/bin/safaridriver",
                "/usr/sbin/lsof",
                "/bin/ps",
                "/Applications/Safari.app/Contents/MacOS/Safari",
            ] {
                tools.push(file_binding(Path::new(path))?);
            }
            binding["safari"] = json!({"tools":tools,"scope":"process includes the Node coordinator and the shared primary Safari application after session readiness, excluding WebContent. No attribution of shared totals to a page. New visible automation session only.",
                "process":required("process"),
                "instrumentation": if plan.get("browser_instrument").is_some() {"Executes the supplied Acorn module in Node. Instruments block-bodied functions in the selected scripts. Entry events include observer overhead. Source text and stack positions change."} else {"none"},
                "effects":"Starts safaridriver on a temporary port. Runs lsof and ps to validate the Apple service. Requests navigation to the bound page once. Reads body.innerText and page performance entries at load. Deletes only its new automation session."});
        }
        for key in [
            "browser_page",
            "browser_script",
            "browser_frame",
            "browser_worker",
        ] {
            if let Some(path) = plan.get(key) {
                let input =
                    file_binding(&cwd.join(path.as_str().context("missing browser input")?))?;
                ensure!(
                    input["bytes"].as_u64().unwrap() <= 4 << 20,
                    "browser input exceeds 4 MiB"
                );
                binding[key] = input;
            }
        }
        binding["prepared_page"] = json!(mode == "prepared");
        if mode == "prepared" {
            // Only explicitly supplied inputs are eligible. The remaining
            // binding entries include files inferred from command arguments.
            let declared = plan["inputs"].as_array().map_or(0, Vec::len);
            let maps = binding["inputs"]
                .as_array()
                .context("missing browser inputs")?
                .iter()
                .take(declared)
                .filter(|input| input["path"].as_str().is_some_and(|p| p.ends_with(".map")))
                .collect::<Vec<_>>();
            ensure!(maps.len() <= 64, "at most 64 declared browser maps");
            binding["browser_maps"] = json!(maps);
        }
        binding["page_effect"] = json!(if mode == "prepared" {
            "serve only bound assets at index.html, probe.js, frame.html and worker.js on a private loopback origin. Retain approved source bytes and inline or declared sibling maps with native profiles. External maps stay off the server. Synchronous SDK delivery can delay work. Without sdk, hunin.js provides a no-op observe function."
        } else {
            "navigate the fresh automation document to the unmodified bound files at a private loopback origin. No SDK or script instrumentation. Read text and buffered performance entries after load."
        });
    }
    Ok(())
}

// The helper identifies a single shared application while it holds the new
// automation session. Independently bind the OS lifetime before releasing it.
pub(crate) fn safari_target(dir: &Path) -> Result<crate::platforms::Instance> {
    let (bytes, truncated) = crate::stream::original(&dir.join("browser-pid"), 12)?;
    ensure!(!truncated, "invalid Safari PID");
    let pid = std::str::from_utf8(&bytes)?.parse::<u32>()?;
    ensure!(pid > 0 && pid <= i32::MAX as u32, "invalid Safari PID");
    let browser = crate::platforms::sample(pid)?.instance;
    ensure!(
        Path::new(&browser.image).canonicalize()?
            == Path::new("/Applications/Safari.app/Contents/MacOS/Safari").canonicalize()?,
        "Safari process image changed"
    );
    Ok(browser)
}
