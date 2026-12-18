use super::{Result, Tool, actions, find, schema::nested_field, text};
use serde_json::{Value, json};

impl Tool {
    fn authority(&self) -> &str {
        match self.name {
            "hunin_publish" => {
                "producer permission for the run and source, separate check authority for verdicts"
            }
            "hunin_control" => "owner permission for this launch or coordination",
            "hunin_measure" => "execution permission for the reviewed binding, target and effects",
            "hunin_configure" => "host configuration permission for the selected root or project",
            "hunin_maintain" => "administrative permission for the reviewed binding and inventory",
            "hunin_save" => {
                "contribution permission and separate registration permission for methods"
            }
            "hunin_guide" => "bundled material, no project needed",
            _ => "read permission for the project and every cited object",
        }
    }
}

pub(in crate::sidecar) fn guide(args: &Value) -> Result<Value> {
    let name = text(args, "tool")?;
    let t = find(name)?;
    let mut schema = t.schema();
    let mut out = json!({"name":name,"description":t.purpose,"read_only":t.read,"effect":if t.read{"read"}else{"write"},"authority":t.authority(),"limits":{"reply_bytes":crate::sidecar::reply::MAX_BYTES}});
    if let Some(action) = args["action"].as_str() {
        let b = actions::branch(name, action)?;
        let mut example = json!({"project":{"project":"example","store_id":"…","location":"…"}});
        if !t.read && name != "hunin_publish" {
            example["request_id"] = json!("00000000000000000000000000000001")
        }
        if name != "hunin_measure" {
            example[t.discriminator()] = json!(action);
            schema["properties"][t.discriminator()] = json!({"const":action});
            if name == "hunin_open" {
                schema["required"] = json!(["action"]);
            }
        }
        let mut fields = json!({});
        for k in b
            .required
            .split_whitespace()
            .chain(b.optional.split_whitespace())
        {
            fields[k] = nested_field(name, action, k);
        }
        schema["properties"][b.key] = json!({"type":"object","additionalProperties":false,"properties":fields,"required":b.required.split_whitespace().collect::<Vec<_>>()});
        let details = (b.example)(action)?;
        if details != json!({}) || t.required.split_whitespace().any(|k| k == b.key) {
            example[b.key] = details;
        }
        if !b.required.is_empty()
            && !schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!(b.key))
            && !matches!(action, "note" | "question" | "delivery")
        {
            schema["required"]
                .as_array_mut()
                .unwrap()
                .push(json!(b.key));
        }
        match name {
            "hunin_publish" => {
                example["run"] = json!("R");
                if matches!(action, "source" | "ready" | "deliver" | "gap" | "close") {
                    example["source"] = json!("S");
                    schema["required"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!("source"));
                } else {
                    schema["properties"]
                        .as_object_mut()
                        .unwrap()
                        .remove("source");
                }
                out["limits"]["records_per_batch"] = json!(256);
                out["limits"]["bytes_per_batch"] = json!(4194304);
            }
            "hunin_open" => match action {
                "storage" | "export" | "ratio" | "series" => {}
                "stack" | "value" | "links" | "mapping" => {
                    example["ref"] =
                        json!({"kind":"record","run":"R","source":"S","id":"1","view":"7"})
                }
                "resume" | "refresh" => example["lookup"] = json!({"investigation":"I"}),
                "assess" => {
                    example["ref"] = json!({"kind":"entry","id":"E","view":"7"});
                    example["target"] = json!({"kind":"entry","id":"T","view":"7"});
                    example["use"] = json!("frequency");
                }
                _ => example["lookup"] = json!({"run":"R"}),
            },
            "hunin_save" => match action {
                "note" | "question" | "association" => {
                    example["on"] = json!({"kind":"run","id":"R","view":"7"});
                    if action == "association" {
                        example["selectors"] = json!([{"kind":"test","key":"export"}]);
                    }
                    if action == "question" {
                        example["investigation"] = json!("I")
                    }
                }
                "decision" => example["investigation"] = json!("I"),
                _ => {}
            },
            "hunin_control" => match action {
                "create_run" => {}
                "stop_admission" | "continue" => example["coordination"] = json!("G"),
                _ => {
                    example["run"] = json!("R");
                    example["launch"] = json!("00000000000000000000000000000002");
                }
            },
            "hunin_configure" if action == "create_project" => {
                example.as_object_mut().unwrap().remove("project");
            }
            "hunin_configure" => schema["required"]
                .as_array_mut()
                .unwrap()
                .push(json!("project")),
            _ => {}
        }
        out["example"] = json!({"name":name,"arguments":example});
        out["action"] = json!(action);
        out["output"] = json!(b.output);
    } else if let Some((arguments, output)) = read_example(name) {
        out["example"] = json!({"name":name,"arguments":arguments});
        out["output"] = json!(output);
    }
    out["inputSchema"] = schema;
    Ok(out)
}

// These reads have no action branch. Keep examples out of the static catalog.
fn read_example(name: &str) -> Option<(Value, &'static str)> {
    match name {
        "hunin_find" => Some((
            json!({"selector":{"kind":"test","key":"preview_then_save"}}),
            "open a matching ref directly. a partial search can miss recent entries. browse catalog history or follow a known citation.",
        )),
        "hunin_plan" => Some((
            json!({"runtime":"node","observations":[
                {"key":"cost","need":"profile","requirements":{"basis":"cpu_samples","group_by":"function"}},
                {"key":"calls","need":"exact_count","quantity":"encodes","population":"encoder entries","boundary":"preview through save"}
            ]}),
            "check joint eligibility before collecting observations together. review missing inputs, binding and effects before using next. check actual coverage after measurement.",
        )),
        "hunin_compare" => Some((
            json!({"quantity":"duration",
                "baseline":[{"kind":"entry","id":"A","view":"7"}],
                "changed":[{"kind":"entry","id":"B","view":"8"}]}),
            "use saved selection refs for the same quantity or run refs pinned to a common view. inspect checks and missing controls before attributing a difference.",
        )),
        _ => None,
    }
}
