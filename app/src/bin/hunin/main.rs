#[path = "../common/mod.rs"]
mod common;
mod probe;

use std::{env, path::PathBuf};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const USAGE: &str = "hunin setup
hunin mcp [CONFIG.json]
hunin sdk LANGUAGE NEW_DIRECTORY
hunin run PROBE.json INPUT";

fn help() {
    let languages = hunin_runtimes::sdk::languages()
        .collect::<Vec<_>>()
        .join(", ");
    println!("{USAGE}\n\nsdk languages\n{languages}\n");
    print!("{}", include_str!("help.txt"));
}

fn setup() -> Result<()> {
    use std::io::{self, Write};

    eprintln!(
        "hunin can run local programs and profiling scripts, observe processes and change stored data with your account's permissions."
    );
    eprintln!(
        "your client's shell sandbox may not apply. hunin will not ask again for each tool call."
    );
    eprint!("prepare an MCP entry for a trusted client? [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        eprintln!("skipped. no settings changed.");
        return Ok(());
    }
    let command = env::current_exe()?;
    let command = command
        .to_str()
        .ok_or("MCP registration requires a UTF-8 path")?;
    eprintln!("add this entry to your client's MCP settings. no files have been changed.");
    println!(
        "{}",
        serde_json::json!({"mcpServers":{"hunin":{"command":command,"args":["mcp"]}}})
    );
    Ok(())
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
        [command] if command == "setup" => setup()?,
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
