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

#[path = "../common/mod.rs"]
mod common;
impl common::Tools for Server {
    fn list(&self) -> Vec<Value> {
        tools::list(self.runtime)
    }
    fn call(&self, name: &str, args: Value) -> Value {
        tools::call(self, name, args)
    }
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let (runtime, project, root, executable, workload) = match args.as_slice() {
        [] => return common::serve(hunin_app::sidecar::Server::new(common::config()?)?),
        [flag] if flag.as_os_str() == "__hunin_owner" => return hunin_app::sidecar::owner(None),
        [path] => return common::serve(hunin_app::sidecar::Server::new(Some(path.clone()))?),
        [flag, path] if flag.as_os_str() == "__hunin_owner" => {
            return hunin_app::sidecar::owner(Some(path));
        }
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
                "usage: hunin-mcp [--cpython|--go|--java] DATA_ROOT EXECUTABLE WORKLOAD".into(),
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
    common::serve(server)
}
