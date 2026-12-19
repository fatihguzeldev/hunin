use crate::Result;
use std::env;
pub(crate) fn setup() -> Result<()> {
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
