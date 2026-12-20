//! exactly one installed, in-process decoder. the host checks rights to the
//! parser and retained artifact before using this path.
mod decode;
mod stream;
use super::{Result, State, control, only, text};
use crate::{
    knowledge::artifact::artifact_bytes,
    measurements::{Decoder, validate_outputs},
};
use hunin_core::{
    control::{
        Controller, Investigation, NewRun, RequestOutcome, RunIntent, RunRequest, Submission,
    },
    knowledge::Store,
    records::CustomSchemas,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;

const FORMAT: &str = "hunin.records/1";

pub(super) fn parser() -> Value {
    json!({"name":"hunin.records","version":"1","format":FORMAT,"sha256":format!("{:x}",Sha256::digest(include_bytes!("import/decode.rs")))})
}

pub(super) fn decoder(schemas: &Value) -> Result<Decoder> {
    let custom = CustomSchemas::parse(schemas)?;
    Ok(Decoder {
        sha256: text(&parser(), "sha256")?.into(),
        format: FORMAT.into(),
        schemas: custom.iter().map(|(n, c)| c.projection(n)).collect(),
        decode: decode::decode,
    })
}

pub(super) fn validate(store: &Store, intent: &Value) -> Result<()> {
    only(
        intent,
        "kind parser artifact schemas quantities checks investigation lifetime",
    )?;
    if intent["kind"] != "import" || intent["parser"] != parser() {
        return Err("unknown import parser or digest".into());
    }
    let custom = CustomSchemas::parse(&intent["schemas"])?;
    let outputs = json!({"quantities":intent.get("quantities").cloned().unwrap_or(json!({})),"checks":intent.get("checks").cloned().unwrap_or(json!([]))});
    validate_outputs(&outputs, &custom)?;
    for spec in outputs["quantities"]
        .as_object()
        .unwrap()
        .values()
        .chain(outputs["checks"].as_array().unwrap())
    {
        if spec["source"] != "import" || spec.get("version").is_some() {
            return Err("expected a declared import record".into());
        }
    }
    let artifact = store.resolve(&intent["artifact"])?;
    if artifact["kind"] != "artifact"
        || artifact["body"]["format"] != FORMAT
        || !matches!(
            artifact["body"]["mode"].as_str(),
            Some("retained" | "excerpt")
        )
    {
        return Err("expected a retained hunin.records/1 artifact".into());
    }
    Ok(())
}

pub(super) fn run(store: &Store, state: &State, a: &Value) -> Result<RequestOutcome> {
    let mut intent = a["intent"].clone();
    validate(store, &intent)?;
    intent["schemas"] = CustomSchemas::parse(&intent["schemas"])?.declarations();
    let decoder = decoder(&intent["schemas"])?;
    let artifact = &intent["artifact"];
    let full = store.resolve(artifact)?["body"]["mode"] == "retained";
    let bytes = artifact_bytes(store, artifact)?;
    let project = store.project();
    let investigation = match intent.get("investigation") {
        Some(Value::String(id)) => Investigation::Existing(project.reference(id)),
        Some(v) => serde_json::from_value(v.clone())?,
        None => Investigation::New {
            name: "Record import".into(),
            metadata: json!({}),
        },
    };
    let identity = parser();
    let driver = json!({"kind":"import","name":identity["name"],"version":identity["version"],"sha256":identity["sha256"]});
    let arguments = json!({"import":1,"intent":intent,"driver":driver,"schemas":intent["schemas"],
        "preparation":{"subject":{"kind":"operation","key":"import"},"point":"preparation","facts":[],"missing":[]}});
    let controller = Controller::new(project.clone());
    let Submission::Accepted(accepted) = controller.submit(RunRequest {
        project: project.binding(),
        request_id: Some(text(a, "request_id")?.into()),
        intent: RunIntent::Capture {
            run: NewRun {
                investigation,
                label: Some(FORMAT.into()),
                conditions: json!({"driver":{"sha256":identity["sha256"]}}),
            },
            arguments,
        },
    })?
    else {
        unreachable!()
    };
    if !accepted.newly_accepted {
        return Ok(accepted.outcome);
    }
    let launch = controller.dispatch(&accepted.outcome.request)?;
    control::phase(project, state, &launch, "running", &[])?;
    Ok(decoder.import(
        project,
        &controller,
        &launch,
        (bytes, full),
        &None,
        Duration::from_secs(60),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::{
        Calculation,
        artifact::{Import, Retention},
    };
    use hunin_core::project::Project;

    #[test]
    fn retained_import_survives_a_lost_terminal_receipt() {
        use crate::sidecar::{Server, execution::Execution};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let config = root.join("host.json");
        std::fs::write(&config, json!({"data_root":root}).to_string()).unwrap();
        let server = Server::new(Some(config), Default::default()).unwrap();
        let p = Project::create(root, "p").unwrap();
        let b = p.binding();
        let store = Store::new(p.clone());
        let bytes = br#"[{"id":"1","schema":"frame","subject":"renderer","payload":{"n":1}}]"#;
        let saved = Import::new(bytes, FORMAT, Retention::Retained)
            .retain(&store, &b, &Project::new_id().unwrap(), || Ok(bytes))
            .unwrap();
        let key = Project::new_id().unwrap();
        let args = json!({"request_id":key,"project":b,"intent":{"kind":"import","parser":parser(),
            "artifact":{"kind":"entry","id":saved["entries"][0]["id"],"view":saved["revision"]},
            "schemas":{"frame":{"$many":{"n":"unsigned"}}}}});
        let mut state = State::writer(root, Some(&b)).unwrap();
        state.reserve("measure", &args).unwrap();
        std::fs::File::create(state.owner_path(&key).unwrap()).unwrap();
        state
            .record(
                &key,
                &json!({"status":"accepted","receipt":{"request_id":key}}),
            )
            .unwrap();
        // drop the worker's final answer after the project has committed.
        let result = Execution {
            config: &server.config,
            store: &store,
            state: Some(&state),
        }
        .run(&args)
        .unwrap();
        assert_eq!(result["phase"], "succeeded", "{result}");
        let view = p.revision().unwrap();
        let lookup = json!({"project":b,"lookup":{"request_id":key}});
        for found in [
            server.request("open", lookup.clone()),
            server.request("measure", args),
        ] {
            assert_eq!(found["phase"], "succeeded", "{found}");
            assert_eq!(found["receipt"], result["receipt"]);
            assert_eq!(found["limits"]["host_receipt"], "unconfirmed");
        }
        assert_eq!(p.revision().unwrap(), view);
        state
            .put("phase", &key, &json!({"run":"foreign","generation":1}))
            .unwrap();
        assert_eq!(server.request("open", lookup)["status"], "uncertain");
    }

    #[test]
    fn imports_are_pinned_and_atomic() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Project::create(tmp.path(), "p").unwrap();
        let store = Store::new(p.clone());
        for (bytes, success, total) in [
            (
                r#"[{"id":"1","schema":"frame","subject":"renderer","payload":{"n":1}}]"#,
                true,
                1,
            ),
            ("[]", true, 0),
            (
                r#"[{"id":"1","schema":"frame","subject":"a","payload":{"n":1}},{"id":"2","schema":"frame","subject":"a","payload":{"n":"oops"}}]"#,
                false,
                0,
            ),
            (
                r#"[{"id":"1","schema":"frame","subject":"a","payload":{"n":1,"n":2}}]"#,
                false,
                0,
            ),
        ] {
            let bytes = bytes.as_bytes();
            let receipt = Import::new(bytes, FORMAT, Retention::Retained)
                .retain(&store, &p.binding(), &Project::new_id().unwrap(), || {
                    Ok(bytes)
                })
                .unwrap();
            let reference =
                json!({"kind":"entry","id":receipt["entries"][0]["id"],"view":receipt["revision"]});
            let a = json!({"request_id":Project::new_id().unwrap(),"intent":{"kind":"import","parser":parser(),"artifact":reference,
                "schemas":{"frame":{"$many":{"n":"unsigned"}}},"quantities":{"frames":{"source":"import","schema":"frame","where":{},"population":"frames","boundary":"file","unit":"count","derive":"count"}}}});
            let mut state = State::writer(tmp.path(), Some(&p.binding())).unwrap();
            state.reserve("measure", &a).unwrap();
            let out = run(&store, &state, &a).unwrap();
            assert_eq!(run(&store, &state, &a).unwrap().run, out.run);
            let result = out.result.unwrap();
            assert_eq!(result["parser_success"], success, "{result}");
            assert!(result.get("application_success").is_none());
            if success {
                let value = Calculation::new(&p)
                    .select(&out.run, "frames", None, p.revision().unwrap())
                    .unwrap();
                assert_eq!(value["result"]["value"], total, "{value}");
            } else if let Some(source) = result["source"].as_str() {
                assert_eq!(
                    p.custom_coverage(&out.run, source, p.revision().unwrap())
                        .unwrap()["frame"]["retained"],
                    0
                );
            }
        }
    }
}
