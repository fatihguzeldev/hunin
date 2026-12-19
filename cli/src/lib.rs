//! terminal presentation and parsing. all durable effects go through the application.
mod context;
mod discover;
mod manage;
mod measure;
mod reads;
mod requests;
mod sdk;
mod setup;

use clap::{CommandFactory, Parser, Subcommand};
use context::Context;
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Parser)]
#[command(
    name = "hunin",
    version,
    about = "measure programs and investigate performance",
    disable_help_subcommand = true,
    after_help = "start here:\n  hunin project create renderer\n  hunin record --language rust -- ./renderer scene.obj\n  hunin history\n  hunin inspect <run>\n\nuse hunin <command> --help for details."
)]
struct Cli {
    /// project id (required when selection is ambiguous)
    #[arg(long, short = 'p', global = true)]
    project: Option<String>,
    /// local settings file, overriding HUNIN_CONFIG
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// supply a stable key for one write, 32 lowercase hex digits
    #[arg(long, global = true)]
    request_id: Option<String>,
    /// emit one machine-readable result on stdout
    #[arg(long, global = true)]
    json: bool,
    /// suppress progress on stderr
    #[arg(long, short = 'q', global = true)]
    quiet: bool,
    /// disable color
    #[arg(long, global = true)]
    no_color: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(flatten)]
    Requests(requests::Requests),
    /// scaffold a probe, read a guide or manage private sdk workspaces
    Sdk(sdk::Sdk),
    #[command(flatten)]
    Discover(discover::Discover),
    #[command(flatten)]
    Measure(measure::Measure),
    #[command(flatten)]
    Reads(reads::Reads),
    #[command(flatten)]
    Manage(manage::Manage),
    /// run a configured probe once with an input label
    Run { probe: PathBuf, input: String },
    /// prepare a local mcp registration after confirmation
    Setup,
    /// start the stdio server for an agent
    #[command(after_help=include_str!("help.txt"))]
    Mcp {
        /// optional settings file, or a dedicated runtime's root, executable and workload
        #[arg(value_name="CONFIG",num_args=0..=3)]
        paths: Vec<PathBuf>,
        #[arg(long, group = "runtime")]
        cpython: bool,
        #[arg(long, group = "runtime")]
        go: bool,
        #[arg(long, group = "runtime")]
        java: bool,
    },
    /// generate a shell completion script on stdout
    Completions {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// print the installed version
    Version,
}

struct Output {
    value: Value,
    text: String,
    code: u8,
}
impl Output {
    fn new(value: Value, text: impl Into<String>) -> Self {
        Self {
            value,
            text: text.into(),
            code: 0,
        }
    }
}
impl From<Value> for Output {
    fn from(value: Value) -> Self {
        let text = serde_json::to_string_pretty(&value).expect("json value");
        Self::new(value, text)
    }
}
fn input(file: &Path) -> Result<Value> {
    let reader: Box<dyn Read> = if file == Path::new("-") {
        Box::new(io::stdin().lock())
    } else {
        Box::new(std::fs::File::open(file)?)
    };
    let mut bytes = Vec::new();
    reader
        .take(hunin_core::knowledge::MAX_ENVELOPE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(hunin_core::knowledge::parse_envelope(&bytes)?)
}

type Serve = fn(&[PathBuf]) -> Result<()>;
fn dispatch(cli: Cli, serve: Serve) -> Result<Output> {
    let command = match cli.command {
        Command::Setup => {
            setup::setup()?;
            return Ok(Output::new(Value::Null, ""));
        }
        Command::Completions { shell } => {
            clap_complete::generate(shell, &mut Cli::command(), "hunin", &mut io::stdout());
            return Ok(Output::new(Value::Null, ""));
        }
        Command::Version => {
            return Ok(Output::new(
                json!({"version":env!("CARGO_PKG_VERSION")}),
                concat!("hunin ", env!("CARGO_PKG_VERSION")),
            ));
        }
        Command::Run { probe, input } => {
            let server = hunin_app::configured::Server::open(&std::fs::read(probe)?)?;
            let prepared = server.execute("prepare", json!({}))?;
            let key = cli
                .request_id
                .map(Value::String)
                .unwrap_or_else(|| prepared["request_id"].clone());
            let args = json!({"project":prepared["project"],"request_id":key,"input":input});
            if !cli.quiet {
                eprintln!("{args}");
            }
            let value = server.execute("measure", args)?;
            let mut output = Output::from(value);
            if output.value["state"] != "succeeded"
                || output.value["collection_complete"] == false
                || output.value["application_success"] == false
            {
                output.code = 1;
            }
            return Ok(output);
        }
        Command::Mcp {
            mut paths,
            cpython,
            go,
            java,
        } => {
            if cli.json || cli.project.is_some() || cli.request_id.is_some() {
                return Err("mcp uses stdio. select the project in its settings".into());
            }
            if let Some(flag) = [(cpython, "--cpython"), (go, "--go"), (java, "--java")]
                .into_iter()
                .find(|(enabled, _)| *enabled)
                .map(|(_, flag)| flag)
            {
                if paths.len() != 3 {
                    return Err("dedicated runtime requires DATA_ROOT EXECUTABLE WORKLOAD".into());
                }
                paths.insert(0, flag.into());
            }
            if let Some(config) = cli.config {
                if !paths.is_empty() {
                    return Err("supply one settings file".into());
                }
                paths.push(config);
            }
            serve(&paths)?;
            return Ok(Output::new(Value::Null, ""));
        }
        other => other,
    };
    let cx = Context::new(cli.project, cli.config, cli.request_id, cli.json, cli.quiet)?;
    match command {
        Command::Sdk(c) => c.run(&cx),
        Command::Discover(c) => c.run(&cx),
        Command::Requests(c) => c.run(&cx),
        Command::Manage(c) => c.run(&cx),
        Command::Reads(c) => c.run(&cx),
        Command::Measure(c) => c.run(&cx),
        _ => unreachable!(),
    }
}

pub fn main(serve: Serve) -> u8 {
    let mut command = Cli::command();
    let args: Vec<_> = std::env::args_os().collect();
    if args.len() == 1 || (args.len() == 2 && args[1] == "-h") {
        println!(
            "hunin · measure programs and investigate performance

  project create NAME         start a project outside your checkout
  plan                        preview measurements without running them
  record --language rust -- ./program
  attach PID --duration 10s   observe cpu and resident memory
  history                     browse retained runs
  inspect RUN --hotspots      rank observed weights
  compare A B --quantity capture_elapsed

  hunin --help                all commands and global options
  hunin <command> --help      arguments and examples
  hunin setup                 prepare an agent connection"
        );
        return 0;
    }
    let no_color = args
        .iter()
        .take_while(|s| *s != "--")
        .any(|s| s == "--no-color");
    if no_color {
        command = command.color(clap::ColorChoice::Never);
    }
    use clap::FromArgMatches;
    let cli = match command
        .try_get_matches_from(&args)
        .and_then(|mut m| Cli::from_arg_matches_mut(&mut m))
    {
        Ok(c) => c,
        Err(e)
            if e.use_stderr()
                && args
                    .iter()
                    .take_while(|s| *s != "--")
                    .any(|s| s == "--json") =>
        {
            println!(
                "{}",
                json!({"status":"error","error":{"message":e.to_string()}})
            );
            return 2;
        }
        Err(e) => e.exit(),
    };
    let json = cli.json;
    let (code, text) = match dispatch(cli, serve) {
        Ok(out) => (
            out.code,
            if json && !out.value.is_null() {
                out.value.to_string()
            } else {
                out.text
            },
        ),
        Err(err) if json => (
            1,
            json!({"status":"error","error":{"message":err.to_string()}}).to_string(),
        ),
        Err(err) => {
            eprintln!("hunin: {err}");
            return 1;
        }
    };
    if !text.is_empty() && writeln!(io::stdout().lock(), "{text}").is_err() {
        return 1;
    }
    code
}
#[test]
fn command_names_and_arguments_are_consistent() {
    Cli::command().debug_assert();
}
