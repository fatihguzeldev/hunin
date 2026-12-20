mod actions;
mod guide;
mod schema;
mod validate;

use super::{Result, text};
pub(super) use guide::guide;
pub(super) use schema::MAX_WAIT_MS;
use serde_json::Value;
pub(super) use validate::validate;

const MEASURE_KINDS: &str = "one_off custom method observe import profile producer ordered";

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
        purpose: "before adding repeated work, blocking a caller or retaining data, look up prior measurements if they could change your edit or test. search by symbol, location, operation or test. browse projects, producers, custom workspaces or methods by catalog. use filters.producer for settings, digest and a request id. reading starts nothing.",
        keys: "selector scope catalog match use target filters mode cursor",
        choices: "",
        required: "",
        read: true,
    },
    Tool {
        name: "hunin_open",
        purpose: "open a citation by ref, resume an investigation or check a request by lookup.request_id. waiting never starts work.",
        keys: "action ref lookup cursor use target wait_ms details",
        choices: "detail resume refresh assess targets sources events records value links stack mapping select series ratio checks delivery storage export measurements http functions callers hotspots evidence",
        required: "",
        read: true,
    },
    Tool {
        name: "hunin_plan",
        purpose: "describe what to observe, compare available methods or preview a run. verify_inputs requests a host check. no execution.",
        keys: "target runtime quantity population boundary need requirements observations proposal method case binding_revision key from_run trials details verify_inputs",
        choices: "",
        required: "",
        read: true,
    },
    Tool {
        name: "hunin_measure",
        purpose: "run a workload, observe an instance, import evidence or rank retained hotspots and stacks with profile. keep request_id to recover the same submission. a fresh key starts separate work.",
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
        keys: "action request_id run launch coordination details wait_ms",
        choices: "create_run release sample finish detach cancel stop_admission continue recover replay reconcile",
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
        purpose: "create or edit a project, stage SDK files, set a workspace context or manage local measurement bindings.",
        keys: "action request_id details",
        choices: "create_project edit_project stage_sdk edit_context release_sdk bind unbind",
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

fn find(name: &str) -> Result<&'static Tool> {
    TOOLS
        .iter()
        .find(|tool| tool.name == name)
        .ok_or_else(|| "unknown tool".into())
}

impl Tool {
    fn discriminator(&self) -> &str {
        if self.name == "hunin_save" {
            "kind"
        } else {
            "action"
        }
    }

    fn keys(&self) -> impl Iterator<Item = &'static str> {
        self.keys.split_whitespace().chain(["project", "numbers"])
    }

    fn action<'a>(&self, args: &'a Value) -> Result<Option<&'a str>> {
        if self.name == "hunin_measure" {
            return Ok(Some(text(&args["intent"], "kind")?));
        }
        if self.choices.is_empty() {
            return Ok(None);
        }
        if self.name == "hunin_open" && args.get("action").is_none() {
            return Ok(Some("detail"));
        }
        Ok(Some(text(args, self.discriminator())?))
    }
}

pub fn names() -> impl Iterator<Item = &'static str> {
    TOOLS.iter().map(|tool| tool.name)
}

/// public input contracts, shared with clients that advertise operations.
pub struct Operation {
    pub name: &'static str,
    pub purpose: &'static str,
    pub schema: Value,
    pub read: bool,
}
pub fn operations() -> impl Iterator<Item = Operation> {
    TOOLS.iter().map(|tool| Operation {
        name: tool.name,
        purpose: tool.purpose,
        schema: tool.schema(),
        read: tool.read,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn each_action_has_a_closed_usable_guide() {
        for tool in TOOLS {
            let choices = if tool.name == "hunin_measure" {
                MEASURE_KINDS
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
