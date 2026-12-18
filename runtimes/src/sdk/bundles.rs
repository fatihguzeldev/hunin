//! editable SDK bundles shared by the CLI, MCP guide and staging workspace.
use super::write;
use crate::{Error, Result};
use std::{fs, path::Path};

type File = (&'static str, &'static str);

const BUNDLES: &[(&str, &[File])] = &[
    (
        "javascript",
        &[
            ("hunin.mjs", include_str!("../../sdk/hunin.mjs")),
            ("probe.mjs", include_str!("../../sdk/probe.mjs")),
        ],
    ),
    (
        "typescript",
        &[
            ("hunin.mjs", include_str!("../../sdk/hunin.mjs")),
            ("hunin.d.mts", include_str!("../../sdk/hunin.d.mts")),
            ("probe.mts", include_str!("../../sdk/probe.mts")),
        ],
    ),
    (
        "python",
        &[
            ("hunin.py", include_str!("../../sdk/hunin.py")),
            ("probe.py", include_str!("../../sdk/probe.py")),
        ],
    ),
    (
        "php",
        &[
            ("hunin.php", include_str!("../../sdk/hunin.php")),
            ("probe.php", include_str!("../../sdk/probe.php")),
        ],
    ),
    (
        "ruby",
        &[
            ("hunin.rb", include_str!("../../sdk/hunin.rb")),
            ("probe.rb", include_str!("../../sdk/probe.rb")),
        ],
    ),
    (
        "go",
        &[
            ("hunin.go", include_str!("../../sdk/hunin.go")),
            ("probe.go", include_str!("../../sdk/probe.go")),
        ],
    ),
    (
        "rust",
        &[
            ("hunin.rs", include_str!("../../sdk/hunin.rs")),
            ("probe.rs", include_str!("../../sdk/probe.rs")),
        ],
    ),
    (
        "c",
        &[
            ("hunin.h", include_str!("../../sdk/hunin.h")),
            ("probe.c", include_str!("../../sdk/probe.c")),
        ],
    ),
    (
        "cpp",
        &[
            ("hunin.h", include_str!("../../sdk/hunin.h")),
            ("probe.cpp", include_str!("../../sdk/probe.c")),
        ],
    ),
    (
        "java",
        &[
            ("Hunin.java", include_str!("../../sdk/Hunin.java")),
            ("Probe.java", include_str!("../../sdk/Probe.java")),
        ],
    ),
    (
        "csharp",
        &[
            ("Hunin.cs", include_str!("../../sdk/Hunin.cs")),
            ("Probe.cs", include_str!("../../sdk/Probe.cs")),
            ("Probe.csproj", include_str!("../../sdk/Probe.csproj")),
        ],
    ),
    (
        "browser",
        &[
            (
                "probe.html",
                concat!(
                    "<!doctype html><meta charset=utf-8><script type=module>\n",
                    include_str!("../../sdk/hunin.mjs"),
                    include_str!("../../sdk/probe.mjs"),
                    include_str!("../../sdk/browser.mjs"),
                    "</script>\n"
                ),
            ),
            ("hunin.mjs", include_str!("../../sdk/hunin.mjs")),
            ("hunin.d.mts", include_str!("../../sdk/hunin.d.mts")),
        ],
    ),
];

pub fn languages() -> impl Iterator<Item = &'static str> {
    BUNDLES.iter().map(|(language, _)| *language)
}

pub fn bundle(language: &str) -> Result<&'static [File]> {
    BUNDLES
        .iter()
        .find(|(name, _)| *name == language)
        .map(|(_, files)| *files)
        .ok_or_else(|| Error("unsupported SDK language".into()))
}

/// The editable entry and the code to replace within it. The browser embeds
/// the JavaScript probe in a page with the recorder and the runner.
pub fn example(language: &str) -> Result<File> {
    let &(name, source) = bundle(language)?
        .iter()
        .find(|(name, _)| {
            name.split_once('.').is_some_and(|(stem, extension)| {
                stem.eq_ignore_ascii_case("probe") && extension != "csproj"
            })
        })
        .ok_or_else(|| Error("missing bundled example".into()))?;
    if language == "browser" {
        return Ok((name, include_str!("../../sdk/probe.mjs")));
    }
    Ok((name, source))
}

pub fn scaffold(language: &str, directory: &Path) -> Result<()> {
    let files = bundle(language)?;
    fs::create_dir(directory).map_err(|e| Error(e.to_string()))?;
    for (name, contents) in files {
        write(&directory.join(name), contents)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaffold_never_overwrites_existing_work() {
        let dir = tempfile::tempdir().unwrap();
        for language in languages() {
            let dst = dir.path().join(language);
            scaffold(language, &dst).unwrap();
            let (name, _) = example(language).unwrap();
            let file = dst.join(name);
            fs::write(&file, "user changes").unwrap();
            assert!(scaffold(language, &dst).is_err());
            assert_eq!(fs::read_to_string(file).unwrap(), "user changes");
        }
        let bad = dir.path().join("unknown");
        assert!(scaffold("unknown", &bad).is_err());
        assert!(!bad.exists());
    }
}
