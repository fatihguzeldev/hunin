use std::{env, path::PathBuf};

pub fn executable() -> PathBuf {
    if let Some(selected) = env::var_os("HUNIN_PYTHON") {
        return selected.into();
    }
    let names = if cfg!(windows) {
        ["python.exe", "python3.exe"]
    } else {
        ["python3", "python"]
    };
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .flat_map(|dir| names.map(|name| dir.join(name)))
        .find(|path| path.is_file())
        .expect("set HUNIN_PYTHON or install python on PATH")
}
