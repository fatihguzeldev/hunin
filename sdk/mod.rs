use anyhow::{Result, bail};
use serde_json::{Value, json};
pub fn sdk(language: &str) -> Result<Value> {
    match language {
        "go" => Ok(
            json!({"language":"go","files":{"hunin.go":include_str!("go/hunin.go"),"cpu.go":include_str!("go/cpu.go"),"probe.go":include_str!("go/probe.go")},"build":["go","build","-o","probe","hunin.go","cpu.go","probe.go"],"plan":{"mode":"prepared","argv":["./probe"],"sources":["process","sdk","go.cpu"],"checks":{"stdout":"1777\n","sdk":{"checksum":1777}}}}),
        ),
        _ => bail!("unknown SDK"),
    }
}
