use super::{Result, only, text};
use crate::{
    knowledge::{
        self,
        artifact::{Import, Retention},
    },
    measurements::{FromRun, Origin, Registry},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use hunin_core::{knowledge::Store, project::ProjectBinding};
use serde_json::{Value, json};

fn registry<'a>(s: &'a Store, b: &'a ProjectBinding, write: bool) -> Registry<'a> {
    Registry {
        store: s,
        project: b,
        register: write,
        artifacts: write,
    }
}

pub(super) fn preview(
    store: &Store,
    binding: &ProjectBinding,
    key: &str,
    from: &Value,
) -> Result<Value> {
    Ok(registry(store, binding, false).preview(&derive(key, from)?)?)
}

fn derive(key: &str, d: &Value) -> Result<FromRun> {
    Ok(FromRun {
        key: key.into(),
        run: d["run"].clone(),
        request: d.get("request").cloned(),
        sources: serde_json::from_value(d.get("sources").cloned().unwrap_or(json!({})))?,
        records: serde_json::from_value(d.get("records").cloned().unwrap_or(json!({})))?,
        additions: d.get("additions").cloned().unwrap_or(json!({})),
    })
}

fn register(r: &Registry<'_>, id: &str, b: &Value) -> Result<Value> {
    let prev = b
        .get("previous")
        .ok_or("expected previous, null on creation")?
        .clone();
    Ok(match text(b, "origin")? {
        "direct" => {
            only(b, "origin previous method")?;
            r.register(id, prev, Origin::Direct(b["method"].clone()))?
        }
        "manifest" if b.get("artifact").is_some() => {
            only(b, "origin previous artifact")?;
            r.register(id, prev, Origin::Artifact(b["artifact"].clone()))?
        }
        "manifest" => {
            only(b, "origin previous length sha256 bytes")?;
            let bytes = STANDARD.decode(text(b, "bytes")?)?;
            r.register(
                id,
                prev,
                Origin::Manifest {
                    length: b["length"].as_u64().ok_or("length")?,
                    sha256: text(b, "sha256")?,
                    bytes: Some(&bytes),
                },
            )?
        }
        "from_run" => {
            only(
                b,
                "origin previous key run request sources records additions",
            )?;
            r.register(id, prev, Origin::Run(&derive(text(b, "key")?, b)?))?
        }
        _ => return Err("unknown registration origin".into()),
    })
}

pub(super) fn save(s: &Store, a: &Value) -> Result<Value> {
    let binding = s.project().binding();
    let r = registry(s, &binding, true);
    let id = text(a, "request_id")?;
    let b = &a["body"];
    let receipt = match text(a, "kind")? {
        "method" => register(&r, id, b)?,
        "retire_method" => {
            only(b, "key previous")?;
            r.retire(id, text(b, "key")?, b["previous"].clone())?
        }
        "artifact" => {
            only(b, "format bytes range locator")?;
            let bytes = STANDARD.decode(text(b, "bytes")?)?;
            let mode = match (b.get("range"), b.get("locator")) {
                (Some(range), None) => Retention::Excerpt {
                    range: serde_json::from_value(range.clone())?,
                },
                (None, Some(_)) => Retention::External {
                    locator: text(b, "locator")?.into(),
                },
                (None, None) => Retention::Retained,
                _ => return Err("choose excerpt or external".into()),
            };
            let mut input = Import::new(&bytes, text(b, "format")?, mode);
            input.investigation = a["investigation"].as_str().map(String::from);
            input.selectors =
                serde_json::from_value(a.get("selectors").cloned().unwrap_or(json!([])))?;
            input.retain(s, &binding, id, || Ok(&bytes))?
        }
        "materialize" => {
            only(b, "artifact bytes")?;
            let bytes = STANDARD.decode(text(b, "bytes")?)?;
            knowledge::artifact::materialize(s, &binding, id, &b["artifact"], |_| Ok(&bytes))?
        }
        "batch" => knowledge::save(s, &binding, id, b.clone())?,
        "inquiry" => knowledge::save(s, &binding, id, json!({"new_investigation":b,"entries":[]}))?,
        kind => {
            let mut item = json!({"version":1,"kind":kind});
            for k in [
                "investigation",
                "selectors",
                "links",
                "attributes",
                "body",
                "replaces",
                "revision_reason",
                "withdrawn",
            ] {
                if let Some(x) = a.get(k) {
                    item[k] = x.clone()
                }
            }
            if a.get("text").is_some() {
                if !matches!(kind, "question" | "note") || !b.is_null() {
                    return Err("choose body or shorthand text".into());
                }
                item["body"] = json!({"text":text(a,"text")?});
                if kind == "question" {
                    item["body"]["state"] = json!("open")
                }
            }
            if let Some(on) = a.get("on") {
                if a.get("links").is_some() {
                    return Err("choose on or links".into());
                }
                item["links"] = json!([{"role":"on","ref":on}])
            }
            let mut batch = json!({});
            if let Some(new) = a.get("new_investigation") {
                if a.get("investigation").is_some() {
                    return Err("choose an existing or new investigation".into());
                }
                batch["new_investigation"] = new.clone();
                item["investigation"] = json!({"new":true});
            }
            batch["entries"] = json!([item]);
            knowledge::save(s, &binding, id, batch)?
        }
    };
    Ok(json!({"status":"committed","receipt":receipt}))
}
