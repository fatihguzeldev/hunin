mod actions;
use super::{Result, text};
use serde_json::{Value, json};

struct Tool {
    name: &'static str,
    purpose: &'static str,
    keys: &'static str,
    choices: &'static str,
    required: &'static str,
    read: bool,
}
const TOOLS: &[Tool] = &[
    Tool {
        name: "hunin_find",
        purpose: "before adding repeated work, blocking a caller or retaining data, look up prior measurements if they could change your edit or test. search by symbol, location, operation or test. browse projects or methods by catalog. reading starts nothing.",
        keys: "selector scope catalog match use target filters mode cursor",
        choices: "",
        required: "",
        read: true,
    },
    Tool {
        name: "hunin_open",
        purpose: "open a citation by ref, resume an investigation or check a request by lookup.request_id. waiting never starts work.",
        keys: "action ref lookup cursor use target wait_ms details",
        choices: "detail resume refresh assess targets sources events records value links stack mapping select series ratio checks delivery storage export",
        required: "",
        read: true,
    },
    Tool {
        name: "hunin_plan",
        purpose: "describe what to observe, compare available methods or preview a run. verify_inputs requests a host check. no execution.",
        keys: "target runtime quantity population boundary need requirements observations proposal method case key from_run trials details verify_inputs",
        choices: "",
        required: "",
        read: true,
    },
    Tool {
        name: "hunin_measure",
        purpose: "run an approved workload, observe an instance or decode retained evidence. keep request_id to recover the same submission. a fresh key starts separate work.",
        keys: "request_id intent wait_ms",
        choices: "",
        required: "project intent",
        read: false,
    },
    Tool {
        name: "hunin_compare",
        purpose: "compare retained runs or selections on a common quantity. inspect checks and conditions without rerunning trials.",
        keys: "quantity baseline changed controls group_by",
        choices: "",
        required: "quantity baseline changed",
        read: true,
    },
    Tool {
        name: "hunin_save",
        purpose: "save a question, decision, correction, selection or reusable measurement with its evidence in the project.",
        keys: "kind request_id text on investigation new_investigation body selectors links replaces revision_reason withdrawn attributes",
        choices: "inquiry note question requirement claim decision association snapshot selection artifact materialize method retire_method batch",
        required: "project kind",
        read: false,
    },
    Tool {
        name: "hunin_guide",
        purpose: "get SDK examples by language and topic, or arguments and effects by tool and action. use action for a save kind or measurement intent. omit arguments for the directory. no project required.",
        keys: "language runtime browser topic tool action",
        choices: "",
        required: "",
        read: true,
    },
    Tool {
        name: "hunin_control",
        purpose: "release, sample, finish, cancel or recover specific work. detaching from an observed process leaves it running.",
        keys: "action request_id run launch coordination details",
        choices: "create_run release sample finish detach cancel stop_admission continue recover reconcile",
        required: "project action",
        read: false,
    },
    Tool {
        name: "hunin_publish",
        purpose: "publish an independent source, output check or annotation to a run. SDK probes deliver their own records automatically.",
        keys: "action run source details",
        choices: "target source ready deliver gap close check context relationship",
        required: "project run action details",
        read: false,
    },
    Tool {
        name: "hunin_configure",
        purpose: "create or edit a project, stage SDK files or manage approved local measurement bindings.",
        keys: "action request_id details",
        choices: "create_project edit_project stage_sdk release_sdk bind unbind",
        required: "action details",
        read: false,
    },
    Tool {
        name: "hunin_maintain",
        purpose: "maintain the project index or remove explicitly reviewed data. purge is irreversible.",
        keys: "action request_id details",
        choices: "advance_index rebuild_index discard_scratch retire_project purge_retired",
        required: "project action",
        read: false,
    },
];

fn choice(s: &str) -> Value {
    json!({"type":"string","enum":s.split_whitespace().collect::<Vec<_>>()})
}
fn field(k: &str) -> Value {
    match k {
        "request_id" => json!({"type":"string","pattern":"^[a-f0-9]{32}$"}),
        "wait_ms" => json!({"type":"integer","minimum":0,"maximum":2000}),
        "need" => json!({"type":"string","enum":crate::needs::NEEDS}),
        "mode" => choice("summary browse"),
        "match" => choice("exact fuzzy text"),
        "scope" => choice("history investigations capabilities"),
        "catalog" => choice(
            "roots projects investigations runs requests receipts groups capabilities history",
        ),
        "selector" => {
            json!({"type":"object","required":["kind","key"],"properties":{"kind":choice("operation test artifact location symbol subject metric capability schema"),"key":{"type":"string"}},"additionalProperties":false})
        }
        "verify_inputs" | "withdrawn" => json!({"type":"boolean"}),
        "selectors" | "numbers" | "links" | "replaces" | "observations" | "trials" => {
            json!({"type":"array"})
        }
        "baseline" | "changed" => json!({"type":["array","object"]}),
        "intent" => {
            json!({"type":"object","required":["kind"],"properties":{"kind":choice("one_off method observe import ordered")}})
        }
        "controls" => {
            json!({"type":"array","maxItems":64,"uniqueItems":true,"items":{"type":"string"}})
        }
        "group_by" => {
            json!({"type":"string","description":"case or one condition key for retained quantities"})
        }
        "use" => json!({}),
        "filters" | "project" | "ref" | "on" | "new_investigation" | "lookup" | "details"
        | "requirements" | "method" | "from_run" | "proposal" | "target" | "body"
        | "attributes" => json!({"type":"object"}),
        _ => json!({"type":"string"}),
    }
}
impl Tool {
    fn discriminator(&self) -> &str {
        if self.name == "hunin_save" {
            "kind"
        } else {
            "action"
        }
    }
    fn field(&self, key: &str) -> Value {
        if key == self.discriminator() && !self.choices.is_empty() {
            choice(self.choices)
        } else {
            field(key)
        }
    }

    fn keys(&self) -> impl Iterator<Item = &'static str> {
        self.keys.split_whitespace().chain(["project", "numbers"])
    }

    fn schema(&self) -> Value {
        let mut props = json!({});
        for key in self.keys() {
            props[key] = self.field(key);
        }
        json!({
            "type": "object",
            "properties": props,
            "required": self.required.split_whitespace().collect::<Vec<_>>(),
            "additionalProperties": false
        })
    }
}

pub fn names() -> impl Iterator<Item = &'static str> {
    TOOLS.iter().map(|tool| tool.name)
}

pub fn list() -> Vec<Value> {
    TOOLS.iter().map(|tool| json!({
        "name": tool.name,
        "description": tool.purpose,
        "inputSchema": tool.schema(),
        "annotations": {
            "readOnlyHint": tool.read,
            "destructiveHint": matches!(tool.name, "hunin_maintain" | "hunin_control" | "hunin_configure")
        }
    })).collect()
}

pub fn validate(name: &str, args: &Value) -> Result<bool> {
    let tool = TOOLS
        .iter()
        .find(|t| t.name == name)
        .ok_or("unknown tool")?;

    for k in tool.required.split_whitespace() {
        if args.get(k).is_none_or(Value::is_null) {
            return Err(bad(k, format!("missing {k}")));
        }
    }
    for (k, v) in args.as_object().ok_or("expected object")? {
        if !tool.keys().any(|key| key == k) {
            return Err(bad(k, format!("unexpected field {k}")));
        }
        let spec = tool.field(k);
        let invalid = match spec["type"].as_str() {
            Some("string") => v.as_str().is_none_or(|s| {
                s.trim().is_empty()
                    || s.contains(char::is_control)
                        && !matches!(k.as_str(), "text" | "population" | "boundary")
            }),
            Some("integer") => v.as_u64().is_none_or(|x| x > 2000),
            Some("array") => !v.is_array(),
            Some("object") => !v.is_object(),
            Some("boolean") => !v.is_boolean(),
            _ => false,
        };
        if let Some(choices) = spec["enum"].as_array()
            && !choices.contains(v)
        {
            return Err(bad(k, format!("expected one of {}", spec["enum"])));
        }
        if invalid {
            return Err(bad(k, format!("invalid {k}")));
        }
    }
    if let Some(id) = args["request_id"].as_str()
        && !hunin_core::control::is_sidecar_request_id(id)
    {
        return Err(bad(
            "request_id",
            "expected 32 lowercase hexadecimal characters".into(),
        ));
    }
    if let Some(action) = tool.action(args)? {
        let branch = actions::branch(name, action)?;
        if let Some(details) = args.get(branch.key) {
            let allowed = branch
                .required
                .split_whitespace()
                .chain(branch.optional.split_whitespace())
                .collect::<Vec<_>>();
            for key in details.as_object().ok_or("expected object")?.keys() {
                if !allowed.contains(&key.as_str()) {
                    return Err(crate::needs::Invalid {
                        field: vec![json!(branch.key), json!(key)],
                        message: format!("unexpected {} field {key}", branch.key),
                    }
                    .into());
                }
            }
            for key in branch.required.split_whitespace() {
                if details.get(key).is_none()
                    && (name != "hunin_measure" || args.get("request_id").is_some())
                {
                    return Err(crate::needs::Invalid {
                        field: vec![json!(branch.key), json!(key)],
                        message: format!("missing {key}"),
                    }
                    .into());
                }
            }
        } else if !branch.required.is_empty()
            && !(name == "hunin_save"
                && matches!(action, "note" | "question")
                && args.get("text").is_some())
            && !(name == "hunin_open"
                && action == "delivery"
                && args["lookup"].get("delivery").is_some())
        {
            return Err(bad(branch.key, format!("expected {}", branch.key)));
        }
        if name == "hunin_configure" && action != "create_project" && args.get("project").is_none()
        {
            return Err(bad("project", "missing project".into()));
        }
    }
    Ok(tool.read)
}

fn bad(field: &str, message: String) -> Box<dyn std::error::Error> {
    crate::needs::Invalid {
        field: vec![json!(field)],
        message,
    }
    .into()
}

impl Tool {
    fn action<'a>(&self, args: &'a Value) -> Result<Option<&'a str>> {
        if self.name == "hunin_measure" {
            return Ok(Some(text(&args["intent"], "kind")?));
        }
        if self.choices.is_empty() {
            return Ok(None);
        }
        Ok(args[self.discriminator()].as_str().or(Some("detail")))
    }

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

fn nested_field(name: &str, action: &str, key: &str) -> Value {
    match key {
        "method" if action == "selection" => json!({"type":"string"}),
        "records" if action == "method" => json!({"type":"object"}),
        "kind" if name == "hunin_measure" => json!({"const":action}),
        "records" if action == "deliver" => {
            json!({"type":"array","minItems":1,"maxItems":256,"items":{"type":"object","required":["id","schema","subject","payload"],"properties":{"id":{"type":"string"},"schema":{"type":"string"},"subject":{"type":"string"},"payload":{"type":"object"},"function":{"type":"string"},"operation":{"type":"string"},"location":{"type":"string"},"time":{"type":"object"}},"additionalProperties":false}})
        }
        "offset" | "line" | "column" | "generation" => json!({"type":"integer","minimum":0}),
        "length" if action == "value" => json!({"type":"integer","minimum":1,"maximum":45000}),
        "version" | "length" => json!({"type":"integer","minimum":1}),
        "view" | "revision" | "since" => json!({"type":"string","pattern":"^(0|[1-9][0-9]*)$"}),
        "outcome" if action == "check" => choice("passed failed missing"),
        "outcome" => choice("complete incomplete failed"),
        "direction" => choice("forward reverse"),
        "origin" => choice("direct manifest from_run"),
        "schemas" if action == "gap" => json!({"type":"array","items":{"type":"string"}}),
        "cleanup_complete" | "verified" => json!({"type":"boolean"}),
        "facts" | "missing" | "entries" | "order" | "inputs" | "requires" | "refs" | "clocks"
        | "checks" => json!({"type":"array"}),
        "schemas" | "filter" | "time" | "spec" | "coverage" | "definition" | "artifact"
        | "schedule" | "quantities" | "scratch" | "from" | "to" | "corrects" | "denominator"
        | "numerator" | "oracle" | "sources" | "additions" => json!({"type":"object"}),
        "subject" if action == "snapshot" => json!({"type":"object"}),
        "producer" | "previous" | "input" | "range" | "metadata" | "evidence" | "parser"
        | "limits" | "investigation" | "conditions" | "value" | "identity" | "request"
        | "output" | "variable" | "build" | "meaning" | "result" | "evaluation" => json!({}),
        _ => field(key),
    }
}

pub fn guide(args: &Value) -> Result<Value> {
    let name = text(args, "tool")?;
    let t = TOOLS
        .iter()
        .find(|t| t.name == name)
        .ok_or("unknown tool")?;
    let mut schema = t.schema();
    let mut out = json!({"name":name,"description":t.purpose,"read_only":t.read,"effect":if t.read{"read"}else{"write"},"authority":t.authority(),"limits":{"reply_bytes":65536}});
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
        if b.example != json!({}) || t.required.split_whitespace().any(|k| k == b.key) {
            example[b.key] = b.example;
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn listing() {
        let list = super::list();
        assert_eq!(list.len(), 11);
        assert!(serde_json::to_vec(&list).unwrap().len() <= 16384);
    }

    #[test]
    fn each_action_has_a_closed_usable_guide() {
        for tool in TOOLS {
            let choices = if tool.name == "hunin_measure" {
                "one_off method observe import ordered"
            } else {
                tool.choices
            };
            for action in choices.split_whitespace() {
                let guide = guide(&json!({"tool":tool.name,"action":action})).unwrap();
                let mut args = guide["example"]["arguments"].clone();
                validate(tool.name, &args).unwrap_or_else(|e| panic!("{} {action} {e}", tool.name));
                assert!(guide["output"].is_string());
                assert!(guide["authority"].is_string());
                let k = actions::branch(tool.name, action).unwrap().key;
                assert_eq!(
                    guide["inputSchema"]["properties"][k]["additionalProperties"],
                    false
                );
                args[k]["unexpected"] = json!(true);
                assert!(
                    validate(tool.name, &args).is_err(),
                    "{} {action}",
                    tool.name
                );
            }
        }
    }
}
