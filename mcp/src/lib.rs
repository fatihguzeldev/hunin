mod profiles;
mod tools;

use hunin_core::project::Project;
use hunin_runtimes::RuntimeKind;
use serde_json::Value;
use std::path::PathBuf;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
struct Server {
    project: Project,
    cache: hunin_runtimes::prepared::BuildCache,
    runtime: RuntimeKind,
    executable: PathBuf,
    workload: PathBuf,
}

mod numbers;
mod probe;
mod reply;
mod stdio;
impl stdio::Tools for Server {
    fn list(&self) -> Vec<Value> {
        tools::list(self.runtime)
    }
    fn call(&self, name: &str, args: Value) -> Value {
        tools::call(self, name, args)
    }
}

pub fn serve(args: &[PathBuf]) -> Result<()> {
    let (runtime, project, root, executable, workload) = match args {
        [] => return project_server(hunin_app::sidecar::config()?),
        [path] => return project_server(Some(path.clone())),
        [root, node, workload] => (RuntimeKind::Node, "node-mcp", root, node, workload),
        [flag, root, python, workload] if flag.as_os_str() == "--cpython" => {
            (RuntimeKind::CPython, "cpython-mcp", root, python, workload)
        }
        [flag, root, go, workload] if flag.as_os_str() == "--go" => {
            (RuntimeKind::Go, "go-mcp", root, go, workload)
        }
        [flag, root, java, workload] if flag.as_os_str() == "--java" => {
            (RuntimeKind::HotSpot, "java-mcp", root, java, workload)
        }
        _ => {
            return Err(
                "usage: hunin mcp [--cpython|--go|--java] DATA_ROOT EXECUTABLE WORKLOAD".into(),
            );
        }
    };
    if !executable.is_file() || !workload.is_file() {
        return Err("provide an existing executable and workload file".into());
    }
    let server = Server {
        cache: Default::default(),
        runtime,
        // resolving a python symlink would bypass its virtual environment.
        executable: if runtime == RuntimeKind::CPython {
            std::path::absolute(executable)?
        } else {
            executable.canonicalize()?
        },
        workload: workload.canonicalize()?,
        project: Project::create(root, project)?,
    };
    stdio::serve(server)
}

fn project_server(path: Option<PathBuf>) -> Result<()> {
    if let Some(path) = &path
        && let Some(server) = hunin_app::configured::Server::configured(path)?
    {
        return stdio::serve(server);
    }
    stdio::serve(hunin_app::sidecar::Server::new(
        path,
        std::env::current_exe()?,
    )?)
}

pub fn call(server: &hunin_app::sidecar::Server, name: &str, mut args: Value) -> Value {
    let result = numbers::decode(&mut args)
        .and_then(|()| {
            let op = name.strip_prefix("hunin_").ok_or("unknown tool")?;
            Ok(server.request(op, args))
        })
        .unwrap_or_else(hunin_app::sidecar::error);
    reply::render(result)
}

pub fn list() -> Vec<Value> {
    hunin_app::sidecar::operations().map(|tool| serde_json::json!({
        "name": tool.name,
        "description": tool.purpose,
        "inputSchema": tool.schema,
        "annotations": {
            "readOnlyHint": tool.read,
            "destructiveHint": matches!(tool.name, "hunin_maintain" | "hunin_control" | "hunin_configure")
        }
    })).collect()
}

#[test]
fn listing_fits_discovery_budget() {
    let tools = list();
    assert_eq!(tools.len(), 11);
    assert!(serde_json::to_vec(&tools).unwrap().len() <= 16384);
}
