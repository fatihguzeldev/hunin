use crate::{Context, Output, Result};
use hunin_app::borrowed;
use serde_json::json;
use std::{env, fmt::Write};

#[derive(clap::Subcommand)]
pub(crate) enum Discover {
    /// list observable processes by pid, parent and name
    Ps {
        /// show just this process, including its executable path where available
        #[arg(long)]
        pid: Option<u32>,
    },
    /// inspect installed runtimes, browsers and host prerequisites without launching anything
    Doctor {
        /// fail if the selected tool is unavailable
        #[arg(long)]
        require: Vec<String>,
    },
}

impl Discover {
    pub(crate) fn run(self, cx: &Context) -> Result<Output> {
        match self {
            Self::Ps { pid } => {
                let (mut processes, unavailable) = if let Some(pid) = pid {
                    (vec![borrowed::inspect_process(pid)?], vec![])
                } else {
                    let snapshot = borrowed::discover_processes()?;
                    (snapshot.processes, snapshot.unavailable)
                };
                processes.sort_unstable_by_key(|p| p.pid);
                let mut text = String::from("     pid     ppid  name\n");
                for process in &processes {
                    let parent = process
                        .parent_pid
                        .map_or_else(|| "-".into(), |id| id.to_string());
                    writeln!(
                        text,
                        "{:>8} {parent:>8}  {}",
                        process.pid,
                        process.name.escape_debug()
                    )?;
                    if pid.is_some()
                        && let Some(path) = &process.executable
                    {
                        writeln!(text, "  {}", path.display())?;
                    }
                }
                if !unavailable.is_empty() {
                    writeln!(text, "{} unavailable during discovery", unavailable.len())?;
                }
                Ok(Output::new(
                    json!({"processes":processes,"unavailable":unavailable}),
                    text,
                ))
            }
            Self::Doctor { require } => {
                let tools = cx.server.host_tools();
                let platform = env::consts::OS;
                let arch = env::consts::ARCH;
                let native = match platform {
                    "linux" => "native recording needs perf and permission to collect events",
                    "macos" => {
                        "native recording needs an executable compatible with the launch helper"
                    }
                    "windows" => {
                        "native recording needs etw access and matching pdb files for symbols"
                    }
                    _ => unreachable!(),
                };
                let mut text = format!(
                    "{platform} {arch} · path checks only\n{native}\nphp profiling needs an explicit xdebug extension\n"
                );
                for (name, tool) in tools.as_object().ok_or("invalid tool list")? {
                    let status = tool["path"]
                        .as_str()
                        .or_else(|| tool["issue"].as_str())
                        .ok_or("unknown tool status")?;
                    writeln!(text, "{name:<14} {status}")?;
                }
                let mut missing = vec![];
                for name in require {
                    let tool = tools
                        .get(&name)
                        .ok_or_else(|| format!("unknown tool: {name}"))?;
                    if !tool["path"].is_string() {
                        missing.push(name);
                    }
                }
                let mut reply = Output::new(
                    json!({"platform":platform,"arch":arch,"prerequisite":native,"tools":tools,"missing_required":missing}),
                    text,
                );
                if !missing.is_empty() {
                    reply.code = 1;
                }
                Ok(reply)
            }
        }
    }
}
