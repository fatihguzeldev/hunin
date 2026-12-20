//! editable sdk bundles shared by the cli, mcp guide and staging workspace.
use crate::{Error, Result};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

type File = (&'static str, &'static str);

pub(super) const JAVASCRIPT: File = ("hunin.mjs", include_str!("../../sdk/javascript/hunin.mjs"));
const PROJECT: File = (
    "project.mjs",
    include_str!("../../sdk/javascript/project.mjs"),
);
pub(super) const PYTHON: File = ("hunin.py", include_str!("../../sdk/python/hunin.py"));
pub(super) const RUBY: File = ("hunin.rb", include_str!("../../sdk/ruby/hunin.rb"));
pub(super) const PHP: File = ("hunin.php", include_str!("../../sdk/php/hunin.php"));
const C_HEADER: File = ("hunin.h", include_str!("../../sdk/c/hunin.h"));
const JS_TYPES: File = (
    "hunin.d.mts",
    include_str!("../../sdk/javascript/hunin.d.mts"),
);

const BUNDLES: &[(&str, &[File])] = &[
    (
        "javascript",
        &[
            JAVASCRIPT,
            PROJECT,
            ("probe.mjs", include_str!("../../sdk/javascript/probe.mjs")),
        ],
    ),
    (
        "typescript",
        &[
            JAVASCRIPT,
            JS_TYPES,
            PROJECT,
            (
                "project.d.mts",
                include_str!("../../sdk/javascript/project.d.mts"),
            ),
            ("probe.mts", include_str!("../../sdk/javascript/probe.mts")),
        ],
    ),
    (
        "python",
        &[
            PYTHON,
            ("probe.py", include_str!("../../sdk/python/probe.py")),
        ],
    ),
    (
        "php",
        &[PHP, ("probe.php", include_str!("../../sdk/php/probe.php"))],
    ),
    (
        "ruby",
        &[RUBY, ("probe.rb", include_str!("../../sdk/ruby/probe.rb"))],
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
        &[C_HEADER, ("probe.c", include_str!("../../sdk/c/probe.c"))],
    ),
    (
        "cpp",
        &[C_HEADER, ("probe.cpp", include_str!("../../sdk/c/probe.c"))],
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
            JAVASCRIPT,
            JS_TYPES,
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

/// the editable entry and the code to replace within it. the browser embeds
/// the javascript probe in a page with the recorder and the runner.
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

pub(super) fn install(directory: &Path, (name, contents): File) -> Result<PathBuf> {
    let path = directory.join(name);
    fs::File::create_new(&path)
        .and_then(|mut f| f.write_all(contents.as_bytes()))
        .map_err(|e| Error(e.to_string()))?;
    Ok(path)
}

pub fn scaffold(language: &str, directory: &Path) -> Result<()> {
    let files = bundle(language)?;
    fs::create_dir(directory).map_err(|e| Error(e.to_string()))?;
    for &file in files {
        install(directory, file)?;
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
