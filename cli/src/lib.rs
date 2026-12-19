use hunin_app::configured::Server;
use serde_json::json;
use std::env;
use std::{fs, path::Path};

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

fn run(path: &Path, input: &str) -> Result<()> {
    let server = Server::open(&fs::read(path)?)?;
    let prepared = server.execute("prepare", json!({}))?;
    let args = json!({
        "project": prepared["project"],
        "request_id": prepared["request_id"],
        "input": input
    });
    eprintln!("{args}");
    let result = server.execute("measure", args)?;
    println!("{result}");
    if result["state"] != "succeeded" {
        return Err("probe failed or collection incomplete".into());
    }
    Ok(())
}
pub fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [command] if command == "setup" => setup()?,
        [command, language, dir] if command == "sdk" => {
            hunin_runtimes::sdk::scaffold(language.to_str().ok_or(USAGE)?, dir.as_ref())?
        }
        [command, path, input] if command == "run" => {
            run(path.as_ref(), input.to_str().ok_or(USAGE)?)?
        }
        [] => help(),
        [flag] if flag == "--help" => help(),
        [flag] if flag == "--version" => println!("hunin {}", env!("CARGO_PKG_VERSION")),
        _ => return Err(USAGE.into()),
    }
    Ok(())
}
