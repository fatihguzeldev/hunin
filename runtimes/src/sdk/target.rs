//! the editable entry and the file handed to a loader can differ after a build.
use super::{bundle, bundle_digest, example};
use crate::{Error, Result};

pub struct Target<'a> {
    pub language: &'a str,
    pub runtimes: &'static [&'static str],
    pub runtime: Option<&'static str>,
    pub build: &'static str,
    pub entry: &'static str,
    pub binding_entry: &'static str,
    pub files: &'static [(&'static str, &'static str)],
    pub bundle: String,
    pub example: &'static str,
}

impl Target<'_> {
    pub fn file_names(&self) -> Vec<&'static str> {
        self.files.iter().map(|f| f.0).collect()
    }
}

/// a guide may describe multiple loaders. staging requires one specific loader.
pub fn describe<'a>(
    language: &'a str,
    runtime: Option<&str>,
    browser: Option<&str>,
) -> Result<Target<'a>> {
    let language = match (browser, language) {
        (None, language) => language,
        (Some("chromium" | "firefox"), "javascript" | "browser") => "browser",
        _ => return Err(Error("unsupported browser SDK target".into())),
    };
    let files = bundle(language)?;
    let (entry, example) = example(language)?;
    let (runtimes, build, binding_entry): (&'static [&'static str], _, _) = match language {
        "javascript" | "typescript" => (
            &["node", "deno", "bun"],
            "export run(h) and return JSON or a promise. for TypeScript on Node use a build with type stripping. the driver sets the flag. Deno uses scoped file access without prompts or config. Node supports CPU profiling.",
            entry,
        ),
        "browser" => (
            &["node"],
            "edit only the inline run(h,input) function in probe.html. one-off input is null. use the browser collector with Chromium or Firefox and geckodriver. use PATH or explicit browser paths.",
            entry,
        ),
        "python" => (
            &["python", "pypy"],
            "define synchronous run(h) in probe.py. optional wall or calls collector.",
            entry,
        ),
        "php" => (
            &["php"],
            "define run(Hunin $h) in probe.php. use PHP 8.1 or newer. costs and monitor require configured Xdebug. monitor needs develop mode and one case-sensitive function.",
            entry,
        ),
        "ruby" => (
            &["ruby"],
            "define top-level run(h) in probe.rb. optional wall or events collector.",
            entry,
        ),
        "java" => (&["java"], "javac Hunin.java Probe.java", "Probe.class"),
        "csharp" => (
            &["dotnet"],
            "dotnet build Probe.csproj -p:Platform=AnyCPU",
            "bin/Debug/net10.0/Probe.dll",
        ),
        "go" | "rust" | "c" | "cpp" => {
            let build = match (language, cfg!(windows)) {
                ("go", true) => "go build -o probe.exe probe.go hunin.go",
                ("go", false) => "go build -o probe probe.go hunin.go",
                ("rust", true) => "rustc --edition=2024 probe.rs -o probe.exe",
                ("rust", false) => "rustc --edition=2024 probe.rs",
                ("c", true) => "cc probe.c -o probe.exe",
                ("c", false) => "cc probe.c -o probe",
                ("cpp", true) => "c++ probe.cpp -o probe.exe",
                ("cpp", false) => "c++ probe.cpp -o probe",
                _ => unreachable!(),
            };
            (
                &["executable"],
                build,
                if cfg!(windows) { "probe.exe" } else { "probe" },
            )
        }
        _ => return Err(Error("unsupported language".into())),
    };
    let runtime = match (runtime, runtimes) {
        (None, [only]) => Some(*only),
        (None, _) => None,
        (Some(name), _) => Some(
            runtimes
                .iter()
                .copied()
                .find(|item| *item == name)
                .ok_or_else(|| Error("incompatible language and runtime".into()))?,
        ),
    };
    Ok(Target {
        language,
        runtimes,
        runtime,
        build,
        entry,
        binding_entry,
        files,
        bundle: bundle_digest(language)?,
        example,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loaders_and_entry_points_match_the_installed_bundles() {
        for language in crate::sdk::languages() {
            let t = describe(language, None, None).unwrap();
            assert!(t.file_names().contains(&t.entry));
            assert_eq!(t.runtime.is_some(), t.runtimes.len() == 1);
            for name in t.runtimes {
                let selected = describe(language, Some(name), None).unwrap();
                assert_eq!(selected.runtime, Some(*name));
                serde_json::from_value::<crate::sdk::Runtime>(serde_json::json!(name)).unwrap();
                assert_eq!(selected.bundle, t.bundle);
                if *name == "executable" {
                    assert_eq!(
                        selected.binding_entry,
                        format!("probe{}", std::env::consts::EXE_SUFFIX)
                    );
                    assert!(selected.build.contains(selected.binding_entry));
                }
            }
        }
        let page = describe("javascript", None, Some("chromium")).unwrap();
        assert_eq!(page.language, "browser");
        assert_eq!(page.runtime, Some("node"));
        assert_eq!(page.entry, "probe.html");
        assert!(describe("python", Some("node"), None).is_err());
        assert!(describe("python", None, Some("firefox")).is_err());
    }
}
