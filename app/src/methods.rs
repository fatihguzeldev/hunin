//! A portable method describes intent. Scheduling it always resolves the local
//! plan again. No stored program, request id or prior preview is an authority.
use super::*;
use hunin_project::{Change, View, id};

const FORMAT: &str = "hunin.method/3";

// In a portable method an inline secret option loses its name as well as its
// value. Treat the mask as unresolved even when another argument was restored.
fn unresolved(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, field)| match key.as_str() {
            "argv" => field
                .as_array()
                .is_some_and(|args| args.iter().any(|arg| arg == "[redacted]")),
            "env" | "stdin" => field == "[redacted]",
            _ => unresolved(field),
        }),
        Value::Array(items) => items.iter().any(unresolved),
        _ => false,
    }
}

pub fn save(c: &Change, args: &Value) -> Result<Value> {
    let mut item = if let Some(key) = args.get("id") {
        let prior = c.get(key.as_str().context("expected method id")?)?;
        ensure!(
            prior["kind"] == "method" && prior["version"] == args["expected_version"],
            "method changed, review the current version"
        );
        prior
    } else {
        ensure!(args.get("expected_version").is_none(), "method id required");
        json!({"kind":"method","id":id(),"status":"saved","links":[]})
    };
    let (method, private) = match (args.get("method"), args.get("definition")) {
        (Some(method), None) => (method, false),
        (None, Some(def)) => {
            ensure!(
                def["format"] == FORMAT && def["calculation_version"] == 1,
                "unsupported method format"
            );
            (
                &def["method"],
                def["requires_binding"]
                    .as_bool()
                    .context("missing binding policy")?,
            )
        }
        _ => bail!("supply a method or a portable definition"),
    };
    // Pure validation must not inspect paths, resolve tools or run preparation.
    let expansion = hunin_experiments::schedule(method)?;
    let visible = jobs::public(method);
    item["definition"] = json!({"format":FORMAT,"method":visible,
        "calculation_version":expansion["version"],"requires_binding":private || visible != *method});
    if let Some(title) = args.get("title") {
        item["title"] = title.clone();
    }
    let saved = c.put(item)?;
    Ok(json!({"id":saved["id"],"version":saved["version"],"definition":saved["definition"]}))
}

pub fn resolve(v: &View, args: &Value) -> Result<(Value, Value)> {
    if let Some(key) = args.get("method_id") {
        let key = key.as_str().context("invalid method id")?;
        let version = text(args, "method_version")?;
        let item = v.at(version)?.get(key)?;
        ensure!(
            item["kind"] == "method" && item["version"] == version,
            "method revision unavailable"
        );
        let definition = &item["definition"];
        ensure!(
            definition["format"] == FORMAT && definition["calculation_version"] == 1,
            "unsupported method"
        );
        let method = args.get("method").unwrap_or(&definition["method"]);
        let visible = jobs::public(method);
        ensure!(
            definition["requires_binding"] == false || (visible != *method && !unresolved(method)),
            "resupply private inputs in the method"
        );
        ensure!(
            visible == definition["method"],
            "method differs from the pinned definition"
        );
        Ok((method.clone(), json!({"id":key,"version":version})))
    } else {
        ensure!(args.get("method_version").is_none(), "method id required");
        Ok((
            args.get("method")
                .context("method or pinned method id required")?
                .clone(),
            Value::Null,
        ))
    }
}

pub fn review(v: &View, args: &Value) -> Result<(Value, Value)> {
    let (method, reference) = resolve(v, args)?;
    let mut review = jobs::schedule(&method)?;
    if !reference.is_null() {
        review["method_reference"] = reference;
    }
    Ok((method, review))
}
