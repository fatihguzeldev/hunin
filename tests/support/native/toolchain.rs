#[cfg(target_os = "macos")]
use hunin_platforms::native::Language;
use hunin_platforms::tools;
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub fn executable(name: &str) -> PathBuf {
    if Path::new(name).is_absolute() {
        return PathBuf::from(name);
    }
    let filename = if cfg!(windows) && Path::new(name).extension().is_none() {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|path| path.join(&filename))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("missing selected executable:{name}"))
}

pub fn checked(command: &mut Command, temporary: &Path) -> String {
    tools::require_success(
        tools::run(command, temporary, Duration::from_secs(30), 1024 * 1024).unwrap(),
    )
    .unwrap()
    .stdout
}

#[cfg(target_os = "macos")]
pub fn coverage_tools(language: Language, temporary: &Path) -> (PathBuf, PathBuf) {
    if language == Language::Rust {
        let compiler = executable("rustc");
        let root = checked(
            Command::new(&compiler).args(["--print", "sysroot"]),
            temporary,
        );
        let verbose = checked(
            Command::new(compiler).args(["--version", "--verbose"]),
            temporary,
        );
        let host = verbose
            .lines()
            .find_map(|line| line.strip_prefix("host: "))
            .unwrap();
        let path = Path::new(root.trim())
            .join("lib/rustlib")
            .join(host)
            .join("bin");
        (path.join("llvm-profdata"), path.join("llvm-cov"))
    } else {
        let profdata = checked(
            Command::new("xcrun").args(["--find", "llvm-profdata"]),
            temporary,
        );
        let cov = checked(
            Command::new("xcrun").args(["--find", "llvm-cov"]),
            temporary,
        );
        (PathBuf::from(profdata.trim()), PathBuf::from(cov.trim()))
    }
}
