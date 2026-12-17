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
        purpose: "Find prior evidence, methods and investigations by selector, or browse accessible projects and history.",
        keys: "selector scope catalog match use target filters mode cursor",
        choices: "",
        required: "",
        read: true,
    },
    Tool {
        name: "hunin_open",
        purpose: "Inspect a citation, recover a request or resume work. Waiting never starts a run.",
        keys: "action ref lookup cursor use target wait_ms details",
        choices: "detail resume refresh assess targets sources events records value links stack mapping select series ratio checks delivery storage export",
        required: "",
        read: true,
    },
    Tool {
        name: "hunin_plan",
        purpose: "Choose a measurement, check a proposal or inspect prerequisites without execution.",
        keys: "target runtime quantity population boundary need requirements observations proposal method case key from_run trials details verify_inputs",
        choices: "",
        required: "",
        read: true,
    },
    Tool {
        name: "hunin_measure",
        purpose: "Execute an approved measurement, observe an instance or decode an artifact. Keep request_id to recover.",
        keys: "request_id intent wait_ms",
        choices: "",
        required: "project intent",
        read: false,
    },
    Tool {
        name: "hunin_compare",
        purpose: "Compare retained trials with a common quantity. Never rerun them.",
        keys: "quantity baseline changed controls group_by",
        choices: "",
        required: "quantity baseline changed",
        read: true,
    },
    Tool {
        name: "hunin_save",
        purpose: "Record a decision, selection or reusable measurement with its evidence.",
        keys: "kind request_id text on investigation new_investigation body selectors links replaces revision_reason withdrawn attributes",
        choices: "inquiry note question requirement claim decision association snapshot selection artifact materialize method retire_method batch",
        required: "project kind",
        read: false,
    },
    Tool {
        name: "hunin_guide",
        purpose: "Get a bundled probe by language or the input, effects and example for one tool action.",
        keys: "language runtime browser topic tool action",
        choices: "",
        required: "",
        read: true,
    },
    Tool {
        name: "hunin_control",
        purpose: "Coordinate or recover a specific owned measurement. Stopping observation leaves the target alive.",
        keys: "action request_id run launch coordination details",
        choices: "create_run release sample finish detach cancel stop_admission continue recover reconcile",
        required: "project action",
        read: false,
    },
    Tool {
        name: "hunin_publish",
        purpose: "Contribute an independent source, check or annotation. SDK probes deliver automatically.",
        keys: "action run source details",
        choices: "target source ready deliver gap close check context relationship",
        required: "project run action details",
        read: false,
    },
    Tool {
        name: "hunin_configure",
        purpose: "Manage project metadata, bundled helpers and explicitly authorized measurement bindings.",
        keys: "action request_id details",
        choices: "create_project edit_project stage_sdk release_sdk bind unbind",
        required: "action details",
        read: false,
    },
    Tool {
        name: "hunin_maintain",
        purpose: "Maintain indexes or remove explicitly reviewed project data. Purge is irreversible.",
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
        "controls" | "use" | "cursor" | "group_by" => json!({}),
        "filters" | "project" | "ref" | "on" | "new_investigation" | "lookup" | "details"
        | "requirements" | "intent" | "method" | "from_run" | "proposal" | "target" | "body"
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
    fn schema(&self) -> Value {
        let mut props = json!({});
        for key in self.keys.split_whitespace().chain(["project", "numbers"]) {
            props[key] = if key == self.discriminator() && !self.choices.is_empty() {
                choice(self.choices)
            } else {
                field(key)
            };
        }
        json!({"type":"object","properties":props,"required":self.required.split_whitespace().collect::<Vec<_>>(),"additionalProperties":false})
    }
}
pub fn list() -> Vec<Value> {
    TOOLS.iter().map(|t|json!({"name":t.name,"description":t.purpose,"inputSchema":t.schema(),
        "annotations":{"readOnlyHint":t.read,"destructiveHint":matches!(t.name,"hunin_maintain"|"hunin_control"|"hunin_configure")}})).collect()
}

pub fn validate(name: &str, args: &Value) -> Result<bool> {
    let tool = TOOLS
        .iter()
        .find(|t| t.name == name)
        .ok_or("unknown tool")?;
    let schema = tool.schema();
    for k in tool.required.split_whitespace() {
        if !args.get(k).is_some_and(|v| !v.is_null()) {
            return Err(format!("missing {k}").into());
        }
    }
    for (k, v) in args.as_object().ok_or("expected object")? {
        let spec = schema["properties"]
            .get(k)
            .ok_or_else(|| format!("unexpected field {k}"))?;
        let invalid = match spec["type"].as_str() {
            Some("string") => v.as_str().is_none_or(|s| {
                s.trim().is_empty() || s.chars().any(char::is_control) && k != "text"
            }),
            Some("integer") => v.as_u64().is_none_or(|x| x > 2000),
            Some("array") => !v.is_array(),
            Some("object") => !v.is_object(),
            Some("boolean") => !v.is_boolean(),
            _ => false,
        };
        if invalid || spec["enum"].as_array().is_some_and(|a| !a.contains(v)) {
            return Err(format!("invalid {k}").into());
        }
    }
    if let Some(id) = args["request_id"].as_str()
        && (id.len() != 32
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')))
    {
        return Err("invalid request_id".into());
    }
    Ok(tool.read)
}

pub fn guide(args: &Value) -> Result<Value> {
    let name = text(args, "tool")?;
    let tool = TOOLS
        .iter()
        .find(|t| t.name == name)
        .ok_or("unknown tool")?;
    let mut out = json!({"name":name,"description":tool.purpose,"inputSchema":tool.schema(),"read_only":tool.read,"effect":if tool.read{"read"}else{"write"}});
    if let Some(action) = args["action"].as_str() {
        let allowed = if name == "hunin_measure" {
            "one_off method observe import ordered"
        } else {
            tool.choices
        };
        if !allowed.split_whitespace().any(|a| a == action) {
            return Err("unsupported guide action".into());
        }
        let mut example = json!({"project":{"project":"example","store_id":"…","location":"…"}});
        if !tool.read && name != "hunin_publish" {
            example["request_id"] = json!("00000000000000000000000000000001")
        }
        if name == "hunin_measure" {
            example["intent"] = json!({"kind":action});
        } else {
            example[tool.discriminator()] = json!(action);
        }
        if name == "hunin_publish" {
            example["run"] = json!("R");
            if matches!(action, "source" | "ready" | "deliver" | "gap" | "close") {
                example["source"] = json!("S")
            }
            example["details"] = match action {
                "target" => json!({"id":"screen","identity":{"kind":"display"}}),
                "source" => {
                    json!({"role":"renderer","interpretation":"frame","schemas":{"frame":{"$many":{"bytes":"unsigned"}}}})
                }
                "ready" => json!({"coverage":{"population":"frames","boundary":"preview"}}),
                "deliver" => {
                    json!({"delivery":"D","records":[{"id":"1","schema":"frame","subject":"preview","payload":{"bytes":23}}]})
                }
                "gap" => json!({"id":"gap1","detail":"buffer full"}),
                "close" => {
                    json!({"outcome":"complete","schemas":{"frame":{"retained":1,"dropped":0,"complete":true}}})
                }
                "context" => json!({"id":"note","subject":"preview","value":"fixed input"}),
                "relationship" => {
                    json!({"id":"edge","kind":"parent","from":{"kind":"record","run":"R","source":"S","id":"1","view":"1"},"to":{"kind":"record","run":"R","source":"S","id":"2","view":"1"}})
                }
                _ => json!({"id":"check","scope":"preview","outcome":"missing"}),
            };
            out["limits"] = json!({"records_per_batch":256,"bytes_per_batch":4194304});
        }
        out["example"] = json!({"name":name,"arguments":example});
        out["action"] = json!(action);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn listing() {
        let list = super::list();
        assert_eq!(list.len(), 11);
        assert!(serde_json::to_vec(&list).unwrap().len() <= 16384);
    }
}
