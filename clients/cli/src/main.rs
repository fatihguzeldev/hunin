use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::env;
use std::ffi::OsStr;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[path = "../../gui/server.rs"]
mod gui;
#[path = "../../mcp/stdio.rs"]
mod mcp;

const USAGE: &str = r#"hunin [--project PATH] [--json] OPERATION ['{...}' | -] [--request ID] [--wait | --wait-ms N]
hunin help [OPERATION]
hunin completion [PREFIX]    list available operations, one per line
hunin [--project PATH] mcp    serve tools over stdin and stdout
hunin [--project PATH] gui    serve a private local workspace until interrupted

the default project is .hunin. create it explicitly with init. use - for JSON on stdin.
redirected output is JSON. progress and request identifiers go to stderr.
record, experiment, resume and control return after submission. --wait follows for up to 30
seconds. ending a wait leaves work running. use wait with the id to keep following.
keep the request id. after interruption, run hunin request '{"request":"ID"}' in the
same project. never substitute a new identity to recover a lost reply.
exit 0 means a read completed or an action was accepted. examine checks and coverage
independently. exit 1 means failure, 2 invalid command syntax, 3 timeout or uncertainty.

operations"#;

struct Options {
    project: PathBuf,
    op: String,
    input: Value,
    wait: Option<u64>,
    help: bool,
}

fn parse(args: Vec<String>) -> Result<Options> {
    let mut args = args.into_iter();
    let mut options = Options {
        project: ".hunin".into(),
        op: String::new(),
        input: json!({}),
        wait: None,
        help: false,
    };
    let mut input = None;
    let mut request = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => {}
            "--help" | "-h" => options.help = true,
            "help" if options.op.is_empty() => options.help = true,
            "--project" => options.project = args.next().context("expected a project path")?.into(),
            "--request" => request = Some(args.next().context("expected a request id")?),
            "--wait" => options.wait = Some(30_000),
            "--wait-ms" => {
                options.wait = Some(args.next().context("expected a timeout")?.parse()?);
            }
            _ if arg.starts_with('-') && arg != "-" => bail!("unknown option {arg}"),
            _ if options.op.is_empty() => options.op = arg,
            _ if input.is_none() => input = Some(arg),
            _ => bail!("expected a single JSON object"),
        }
    }
    if options.op.is_empty() {
        options.help = true;
    }
    if options.op == "completion" {
        ensure!(
            request.is_none() && options.wait.is_none(),
            "unexpected completion arguments"
        );
        options.input = json!(input.unwrap_or_default());
        return Ok(options);
    }
    if options.help || matches!(options.op.as_str(), "mcp" | "gui") {
        ensure!(
            request.is_none() && options.wait.is_none() && input.is_none(),
            "unexpected command arguments"
        );
        return Ok(options);
    }
    ensure!(
        options.wait.is_none()
            || matches!(
                options.op.as_str(),
                "record" | "experiment" | "resume" | "control"
            ),
        "--wait is for record, experiment, resume or control. use wait to follow a known id"
    );
    if let Some(text) = input {
        options.input = if text == "-" {
            serde_json::from_reader(io::stdin().lock())?
        } else {
            serde_json::from_str(&text)?
        };
    }
    ensure!(options.input.is_object(), "expected a JSON object");
    if let Some(key) = request {
        ensure!(
            options.input.get("request").is_none(),
            "supply request only once"
        );
        options.input["request"] = Value::String(key);
    }
    Ok(options)
}

fn operation(name: &str) -> Result<Value> {
    let Value::Array(operations) = hunin_app::client_catalog()? else {
        bail!("missing operation catalog");
    };
    operations
        .into_iter()
        .find(|op| op["name"] == name)
        .with_context(|| format!("unknown operation {name}. use hunin help"))
}

fn help(op: &str, machine: bool) -> Result<()> {
    let catalog = if op.is_empty() {
        hunin_app::client_catalog()?
    } else {
        operation(op)?
    };
    if machine {
        println!("{catalog}");
    } else if op.is_empty() {
        println!("{USAGE}");
        for item in catalog.as_array().context("missing catalog")? {
            println!(
                "  {:<18} {} [{}]",
                item["name"].as_str().unwrap_or_default(),
                item["description"].as_str().unwrap_or_default(),
                item["effect"].as_str().unwrap_or_default()
            );
        }
    } else {
        println!("{catalog:#}");
        println!("use hunin request with the original request id after an interrupted submission");
    }
    Ok(())
}

fn invoke(project: &Path, op: &str, input: Value) -> Result<Value> {
    hunin_app::run(project, op, input).with_context(|| format!("{op} in {}", project.display()))
}

fn run(options: Options, machine: bool) -> Result<u8> {
    let Options {
        project,
        op,
        input,
        wait,
        ..
    } = options;
    match op.as_str() {
        "completion" => {
            let catalog = hunin_app::client_catalog()?;
            let prefix = input.as_str().unwrap_or_default();
            let names: Vec<_> = catalog
                .as_array()
                .context("missing operation catalog")?
                .iter()
                .filter_map(|op| op["name"].as_str())
                .filter(|name| name.starts_with(prefix))
                .collect();
            if machine {
                println!("{}", json!(names));
            } else {
                for name in names {
                    println!("{name}");
                }
            }
            return Ok(0);
        }
        "mcp" => return mcp::serve(&project).map(|_| 0),
        "gui" => return gui::serve(&project).map(|_| 0),
        _ => {}
    }
    if let Some(key) = input.get("request") {
        writeln!(
            io::stderr(),
            "project {} · {op} · request {key}",
            project.display()
        )?;
    }
    let mut result = invoke(&project, &op, input)?;
    if let Some(timeout_ms) = wait {
        let id = result["id"]
            .as_str()
            .context("submission returned no id. check the request before retrying")?;
        eprintln!("following {id:?} for up to {timeout_ms} ms");
        result = invoke(
            &project,
            "wait",
            json!({"id": id, "project":result["project"], "timeout_ms":timeout_ms}),
        )?;
    }
    if machine {
        println!("{result}");
    } else if let Some(fields) = result.as_object() {
        for name in ["status", "id", "project", "revision", "summary"] {
            if let Some(value) = fields.get(name) {
                println!("{name:<15} {value}");
            }
        }
        for (name, value) in fields {
            if !matches!(
                name.as_str(),
                "status" | "id" | "project" | "revision" | "summary"
            ) {
                println!("{name:<15} {value}");
            }
        }
    } else {
        println!("{result:#}");
    }
    Ok(match result["status"].as_str() {
        Some("failed" | "error" | "rejected") => 1,
        Some("uncertain" | "timeout" | "interrupted" | "unconfirmed") => 3,
        Some("active" | "pending" | "accepted" | "running" | "paused")
            if op == "wait" || wait.is_some() =>
        {
            3
        }
        _ if result["timed_out"] == true => 3,
        _ => 0,
    })
}

fn main() -> ExitCode {
    if env::args_os().nth(1).as_deref() == Some(OsStr::new("__worker")) {
        return match hunin_app::worker() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e:#}");
                ExitCode::FAILURE
            }
        };
    }
    let args: Vec<_> = env::args().skip(1).collect();
    let json = args.iter().any(|a| a == "--json");
    let machine = json || !io::stdout().is_terminal();
    let (result, code) = match parse(args) {
        Ok(options) if options.help => (help(&options.op, json).map(|_| 0), 2),
        Ok(options) if options.op == "completion" => (run(options, json), 2),
        Ok(options) => (run(options, machine), 1),
        Err(e) => (Err(e), 2),
    };
    match result {
        Ok(exit) => ExitCode::from(exit),
        Err(e) => {
            if machine {
                eprintln!("{}", json!({"error":format!("{e:#}"),"exit":code}));
            } else {
                eprintln!("hunin · {e:#}");
            }
            ExitCode::from(code)
        }
    }
}
