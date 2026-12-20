use super::Result;
use hunin_app::sidecar::{self, Server};
use hunin_core::project::{Project, ProjectBinding};
use serde_json::{Value, json};
use std::{
    cell::OnceCell,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(crate) struct OperationError(pub Value);

impl std::fmt::Display for OperationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let e = &self.0["error"];
        write!(
            f,
            "{}: {}",
            e["code"].as_str().unwrap_or("error"),
            e["message"].as_str().unwrap_or("request failed")
        )
    }
}

impl std::error::Error for OperationError {}

pub(crate) fn execution_context(file: Option<&Path>, root: Option<PathBuf>) -> Result<Value> {
    let mut value = file
        .map(crate::input)
        .transpose()?
        .unwrap_or_else(|| json!({}));
    if !value.is_object() {
        return Err("expected a json object for --context".into());
    }
    let root = match (root, value.get("root")) {
        (Some(path), _) => path,
        (_, Some(path)) => PathBuf::from(path.as_str().ok_or("expected a path for root")?),
        _ => std::env::current_dir()?,
    };
    value["root"] = serde_json::to_value(std::path::absolute(root)?)?;
    Ok(value)
}

pub(crate) fn choice_label(reply: &Value, field: &str, value: &Value) -> String {
    let label = crate::reads::label(value);
    if field == "binding_revision"
        && let Some(bindings) = reply["data"]["bindings"].as_array()
        && let Some(item) = bindings.iter().find(|b| b[field] == *value)
    {
        return format!("{label} · {}", crate::reads::label(&item["producer"]));
    }
    label
}

pub(crate) struct Context {
    pub server: Server,
    project_id: Option<String>,
    selected: OnceCell<ProjectBinding>,
    request_id: Option<String>,
    pub json: bool,
    quiet: bool,
}
impl Context {
    pub fn new(
        project_id: Option<String>,
        config: Option<PathBuf>,
        request_id: Option<String>,
        json: bool,
        quiet: bool,
    ) -> Result<Self> {
        let path = match config {
            Some(p) => Some(p),
            None => sidecar::config()?,
        };
        Ok(Self {
            server: Server::new(path, std::env::current_exe()?)?,
            project_id,
            selected: OnceCell::new(),
            request_id,
            json,
            quiet,
        })
    }
    pub fn selection(&self) -> Result<&ProjectBinding> {
        if let Some(b) = self.selected.get() {
            return Ok(b);
        }
        let b=self.server.select(self.project_id.as_deref()).map_err(|e| if e.to_string()=="binding_required" {
            "choose a project with -p ID (hunin project list) or create one with hunin project create NAME".into()
        }else{e})?;
        Ok(self.selected.get_or_init(|| b))
    }
    pub fn binding(&self) -> Result<Value> {
        Ok(json!(self.selection()?))
    }
    pub fn project(&self) -> Result<Project> {
        self.server.reader(self.selection()?)
    }
    pub fn reference(&self, kind: &str, id: &str) -> Result<Value> {
        let p = self.project()?;
        let (id, view) = match id.rsplit_once('@') {
            Some((id, view)) => (id, view.parse::<u64>()?),
            None => (id, p.revision()?),
        };
        let id = match kind {
            "run" | "investigation" => p.resolve_id(kind, id)?,
            _ => id.to_owned(),
        };
        Ok(json!({"kind":kind,"id":id,"view":view}))
    }
    pub fn has_request_id(&self) -> bool {
        self.request_id.is_some()
    }
    pub fn key(&self) -> Result<String> {
        let id = match &self.request_id {
            Some(key) => key.clone(),
            None => Project::new_id()?,
        };
        if !hunin_core::control::is_sidecar_request_id(&id) {
            return Err("expected 32 lowercase hexadecimal digits for --request-id".into());
        }
        if !self.quiet {
            eprintln!("request {id}");
        }
        Ok(id)
    }
    pub fn choose(&self, field: &str, reply: &Value) -> Result<Option<String>> {
        if self.json || self.quiet || !io::stdin().is_terminal() || !io::stderr().is_terminal() {
            return Ok(None);
        }
        let Some(entries) = reply["data"]["choices"][field]
            .as_array()
            .filter(|v| !v.is_empty())
        else {
            return Ok(None);
        };
        for (i, entry) in entries.iter().enumerate() {
            eprintln!("  {}. {}", i + 1, choice_label(reply, field, entry));
        }
        eprint!(
            "select {} [1-{}] > ",
            field.replace('_', " "),
            entries.len()
        );
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        let value = line
            .trim()
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|index| entries.get(index))
            .and_then(Value::as_str)
            .ok_or("expected one of the listed numbers")?;
        Ok(Some(value.to_owned()))
    }
    pub fn call(&self, verb: &str, mut args: Value) -> Result<Value> {
        if !args.is_object() {
            return Err("expected an object".into());
        }
        if args.get("project").is_none()
            && verb != "guide"
            && args["action"] != "create_project"
            && !matches!(args["catalog"].as_str(), Some("projects" | "roots"))
        {
            args["project"] = self.binding()?;
        }
        if matches!(
            verb,
            "measure" | "save" | "control" | "configure" | "maintain"
        ) && args.get("request_id").is_none()
        {
            args["request_id"] = json!(self.key()?);
        }
        let reply = self.server.request(verb, args);
        if reply["status"] == "error" {
            return Err(OperationError(reply).into());
        }
        Ok(reply)
    }
}
