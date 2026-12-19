use std::{env, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    match args.next().as_deref().and_then(|a| a.to_str()) {
        Some("mcp") => hunin_mcp::serve(&args.map(PathBuf::from).collect::<Vec<_>>()),
        Some("__hunin_owner") => {
            let config = args.next().map(PathBuf::from);
            if args.next().is_some() {
                return Err("unexpected worker arguments".into());
            }
            hunin_app::sidecar::owner(config.as_deref())
        }
        _ => std::process::exit(hunin_cli::main().into()),
    }
}
