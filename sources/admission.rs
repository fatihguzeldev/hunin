use super::{Output, Provider, gpu};
use serde_json::Value;
use std::path::Path;

fn executable_matches(id: &str, program: &str) -> bool {
    let name = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    let versioned = |prefix: &str| {
        name.strip_prefix(prefix).is_some_and(|suffix| {
            suffix
                .chars()
                .all(|ch| ch.is_ascii_digit() || matches!(ch, '.' | '-'))
        })
    };
    match id.split('.').next().unwrap_or(id) {
        "python" => versioned("python") || (id != "python.memory" && versioned("pypy")),
        "ruby" => versioned("ruby"),
        "php" => versioned("php"),
        "node" | "safari" => versioned("node") || name == "nodejs",
        "deno" => name == "deno",
        "bun" => name == "bun",
        "hotspot" => matches!(name, "java" | "javaw"),
        "coreclr" => name == "dotnet",
        "chromium" => matches!(
            name,
            "chrome"
                | "chromium"
                | "chromium-browser"
                | "google chrome"
                | "google chrome for testing"
                | "chrome-headless-shell"
        ),
        "firefox" => matches!(name, "firefox" | "firefox-bin"),
        _ => true,
    }
}

#[derive(Default)]
pub(crate) struct Admission {
    profile: Option<&'static str>,
}
impl Admission {
    pub fn check(
        &mut self,
        provider: &Provider,
        mode: &str,
        plan: &Value,
        binding: &Value,
        args: &[&str],
        cwd: &Path,
    ) -> Option<&'static str> {
        let id = provider.id;
        if !provider.modes.contains(&mode) {
            return Some("source requires prepared mode");
        }
        if plan.get("rolling").is_some()
            && !matches!(provider.output, Output::Process)
            && !matches!(id, "python.wall" | "python.memory" | "linux.perf")
        {
            return Some("source has no supported rolling clock or only exports at exit");
        }
        if !executable_matches(id, binding["program"]["path"].as_str().unwrap_or_default()) {
            return Some("resolved executable name does not match selected runtime");
        }
        #[cfg(target_os = "linux")]
        if id == "linux.cgroup" && !crate::platforms::cgroup::mounted() {
            return Some("visible cgroup v2 root unavailable");
        }
        if id == "windows.etw" && plan["etw_scope"] != "system" {
            return Some("requires etw_scope=system for machine-wide capture and ETL retention");
        }
        #[cfg(target_os = "macos")]
        if id == "macos.instruments" && !crate::platforms::instruments::executable().is_file() {
            return Some("missing Xcode xctrace executable");
        }
        if id == "macos.sample" && !Path::new("/usr/bin/sample").is_file() {
            return Some("missing /usr/bin/sample");
        }
        if let Some(reason) = gpu::unavailable(id) {
            return Some(reason);
        }
        if matches!(id, "php.calls" | "ruby.calls" | "python.calls")
            && plan["function"]
                .as_str()
                .is_none_or(|s| s.is_empty() || s.contains('\0'))
        {
            return Some("missing plan.function");
        }
        if (matches!(id, "php.calls" | "ruby.calls" | "python.calls")
            || matches!(id, "python.wall" | "python.memory"))
            && args
                .get(1)
                .is_none_or(|a| a.starts_with('-') || !cwd.join(a).is_file())
        {
            return Some("expected script path immediately after interpreter");
        }
        if id == "deno.cpu"
            && (args.get(1) != Some(&"run")
                || !args.contains(&"--allow-write")
                || !args.contains(&"--allow-sys=inspector"))
        {
            return Some(
                "use deno run with explicitly authorized --allow-write --allow-sys=inspector",
            );
        }
        if id == "deno.tasks" && (args.get(1) != Some(&"run") || !args.contains(&"--allow-write")) {
            return Some("use deno run with explicitly authorized --allow-write");
        }
        let conflicts: &[&str] = match id {
            "node.cpu" | "bun.cpu" => &["--cpu-prof"],
            "hotspot.jfr" => &["-XX:StartFlightRecording"],
            "chromium.trace" => &["--user-data-dir", "--trace-startup", "--remote-debugging"],
            "firefox.profile" => &[
                "-profile",
                "--profile",
                "-P",
                "-remote",
                "--remote-debugging",
            ],
            _ => &[],
        };
        if args
            .iter()
            .skip(1)
            .any(|arg| conflicts.iter().any(|prefix| arg.starts_with(prefix)))
        {
            return Some("conflicting profiler or profile arguments");
        }
        if !matches!(provider.output, Output::Process)
            && !matches!(
                id,
                "sdk"
                    | "node.tasks"
                    | "deno.tasks"
                    | "linux.perf"
                    | "macos.sample"
                    | "macos.instruments"
                    | "windows.etw"
            )
        {
            if let Some(prior) = self.profile
                && !matches!(
                    (id, prior),
                    ("node.cpu", "node.memory") | ("node.memory", "node.cpu")
                )
            {
                return Some("incompatible launch helpers");
            }
            self.profile = Some(id);
        }
        None
    }
}

#[test]
fn tracemalloc_requires_cpython() {
    assert!(executable_matches("python.memory", "/bin/python3.14"));
    assert!(!executable_matches("python.memory", "/bin/pypy3.12"));
    assert!(executable_matches("python.wall", "/bin/pypy3.12"));
}
