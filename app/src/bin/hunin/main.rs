#[path = "../common/mod.rs"]
mod common;
mod probe;

use std::{env, path::PathBuf};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const USAGE: &str = "hunin mcp [CONFIG.json]
hunin sdk LANGUAGE NEW_DIRECTORY
hunin run PROBE.json INPUT";

fn help() {
    let languages = hunin_runtimes::sdk::languages()
        .collect::<Vec<_>>()
        .join(", ");
    println!("{USAGE}\n\nsdk languages\n{languages}\n");
    print!("{}", include_str!("help.txt"));
}

fn serve(path: Option<PathBuf>) -> Result<()> {
    if let Some(path) = &path
        && let Some(server) = probe::Server::configured(path)?
    {
        return common::serve(server);
    }
    common::serve(hunin_app::sidecar::Server::new(path)?)
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [command, language, dir] if command == "sdk" => {
            hunin_runtimes::sdk::scaffold(language.to_str().ok_or(USAGE)?, dir.as_ref())?
        }
        [command] if command == "__hunin_owner" => hunin_app::sidecar::owner(None)?,
        [command, path] if command == "__hunin_owner" => {
            hunin_app::sidecar::owner(Some(path.as_ref()))?
        }
        [command] if command == "mcp" => serve(common::config()?)?,
        [command, path] if command == "mcp" => serve(Some(path.into()))?,
        [command, path, input] if command == "run" => {
            probe::run(path.as_ref(), input.to_str().ok_or(USAGE)?)?
        }
        [] => help(),
        [flag] if flag == "--help" => help(),
        [flag] if flag == "--version" => println!("hunin {}", env!("CARGO_PKG_VERSION")),
        _ => return Err(USAGE.into()),
    }
    Ok(())
}
