//! editable SDK bundles shared by the CLI, MCP guide and staging workspace.
use super::write;
use crate::{Error, Result};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

type File = (&'static str, &'static str);

const BUNDLES: &[(&str, &[File])] = &[
    (
        "javascript",
        &[
            ("hunin.mjs", include_str!("../../sdk/javascript/hunin.mjs")),
            ("probe.mjs", include_str!("../../sdk/javascript/probe.mjs")),
        ],
    ),
    (
        "typescript",
        &[
            ("hunin.mjs", include_str!("../../sdk/javascript/hunin.mjs")),
            (
                "hunin.d.mts",
                include_str!("../../sdk/javascript/hunin.d.mts"),
            ),
            ("probe.mts", include_str!("../../sdk/javascript/probe.mts")),
        ],
    ),
    (
        "python",
        &[
            ("hunin.py", include_str!("../../sdk/python/hunin.py")),
            ("probe.py", include_str!("../../sdk/python/probe.py")),
        ],
    ),
    (
        "php",
        &[
            ("hunin.php", include_str!("../../sdk/php/hunin.php")),
            ("probe.php", include_str!("../../sdk/php/probe.php")),
        ],
    ),
    (
        "ruby",
        &[
            ("hunin.rb", include_str!("../../sdk/ruby/hunin.rb")),
            ("probe.rb", include_str!("../../sdk/ruby/probe.rb")),
        ],
    ),
    (
        "go",
        &[
            ("hunin.go", include_str!("../../sdk/go/hunin.go")),
            ("probe.go", include_str!("../../sdk/go/probe.go")),
        ],
    ),
    (
        "rust",
        &[
            ("hunin.rs", include_str!("../../sdk/rust/hunin.rs")),
            ("probe.rs", include_str!("../../sdk/rust/probe.rs")),
        ],
    ),
    (
        "c",
        &[
            ("hunin.h", include_str!("../../sdk/c/hunin.h")),
            ("probe.c", include_str!("../../sdk/c/probe.c")),
        ],
    ),
    (
        "cpp",
        &[
            ("hunin.h", include_str!("../../sdk/c/hunin.h")),
            ("probe.cpp", include_str!("../../sdk/c/probe.c")),
        ],
    ),
    (
        "java",
        &[
            ("Hunin.java", include_str!("../../sdk/java/Hunin.java")),
            ("Probe.java", include_str!("../../sdk/java/Probe.java")),
        ],
    ),
    (
        "csharp",
        &[
            ("Hunin.cs", include_str!("../../sdk/csharp/Hunin.cs")),
            ("Probe.cs", include_str!("../../sdk/csharp/Probe.cs")),
            (
                "Probe.csproj",
                include_str!("../../sdk/csharp/Probe.csproj"),
            ),
        ],
    ),
    (
        "browser",
        &[
            (
                "probe.html",
                concat!(
                    "<!doctype html><meta charset=utf-8><script type=module>\n",
                    include_str!("../../sdk/javascript/hunin.mjs"),
                    include_str!("../../sdk/javascript/probe.mjs"),
                    include_str!("../../sdk/javascript/browser.mjs"),
                    "</script>\n"
                ),
            ),
            ("hunin.mjs", include_str!("../../sdk/javascript/hunin.mjs")),
            (
                "hunin.d.mts",
                include_str!("../../sdk/javascript/hunin.d.mts"),
            ),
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

pub fn bundle_digest(language: &str) -> Result<String> {
    let mut files = bundle(language)?.to_vec();
    files.sort_by_key(|(name, _)| *name);
    let mut sha = Sha256::new();
    for (name, contents) in files {
        for s in [name, contents] {
            sha.update((s.len() as u64).to_be_bytes());
            sha.update(s.as_bytes());
        }
    }
    Ok(format!("{:x}", sha.finalize()))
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
        return Ok((name, include_str!("../../sdk/javascript/probe.mjs")));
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
