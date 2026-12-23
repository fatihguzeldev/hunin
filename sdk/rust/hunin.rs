use std::{env, fs::OpenOptions, io::Write};

/// Supply a one-line list of JSON members from a trusted encoder.
pub fn observe(members: &str) -> std::io::Result<()> {
    let Some(path) = env::var_os("HUNIN_SDK") else {
        return Ok(());
    };
    if members.contains(['\r', '\n']) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let row = format!("{{\"pid\":{},{members}}}\n", std::process::id());
    OpenOptions::new()
        .append(true)
        .open(path)?
        .write_all(row.as_bytes())
}
