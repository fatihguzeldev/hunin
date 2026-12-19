use std::{env, path::PathBuf, process::ExitCode};

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    // detached workers must not keep the invoking client's pipes open.
    #[cfg(windows)]
    hunin_platforms::process::isolate_stdio()?;
    let mut args = env::args_os().skip(1);
    if args.next().is_some_and(|arg| arg == "__hunin_owner") {
        let config = args.next().map(PathBuf::from);
        if args.next().is_some() {
            return Err("unexpected worker arguments".into());
        }
        hunin_app::sidecar::owner(config.as_deref())?;
        return Ok(ExitCode::SUCCESS);
    }
    Ok(ExitCode::from(hunin_cli::main(hunin_mcp::serve)))
}
