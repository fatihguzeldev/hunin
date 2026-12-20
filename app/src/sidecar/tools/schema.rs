use super::{MEASURE_KINDS, Tool};
use serde_json::{Value, json};

pub(super) const MAX_CONTROLS: usize = 64;
pub(in crate::sidecar) const MAX_WAIT_MS: u64 = 2000;

fn choice(s: &str) -> Value {
    json!({"type":"string","enum":s.split_whitespace().collect::<Vec<_>>()})
}
fn field(k: &str) -> Value {
    match k {
        "request_id" => json!({"type":"string","pattern":"^[a-f0-9]{32}$"}),
        "wait_ms" => json!({"type":"integer","minimum":0,"maximum":MAX_WAIT_MS}),
        "need" => json!({"type":"string","enum":crate::needs::NEEDS}),
        "mode" => choice("summary browse"),
        "match" => choice("exact fuzzy text"),
        "scope" => choice("history investigations capabilities"),
        "catalog" => choice(
            "roots projects producers custom investigations runs requests receipts groups capabilities history",
        ),
        "selector" => {
            json!({
                "type": "object",
                "required": ["kind", "key"],
                "properties": {
                    "kind": {"type": "string", "enum": hunin_core::knowledge::retrieval::SELECTOR_KINDS},
                    "key": {"type": "string"}
                },
                "additionalProperties": false
            })
        }
        "verify_inputs" | "withdrawn" => json!({"type":"boolean"}),
        "selectors" | "numbers" | "links" | "replaces" | "observations" | "trials" => {
            json!({"type":"array"})
        }
        "baseline" | "changed" => json!({"type":["array","object"]}),
        "intent" => {
            json!({"type":"object","required":["kind"],"properties":{"kind":choice(MEASURE_KINDS)}})
        }
        "controls" => {
            json!({"type":"array","maxItems":MAX_CONTROLS,"uniqueItems":true,"items":{"type":"string"}})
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
    pub(super) fn field(&self, key: &str) -> Value {
        if key == self.discriminator() && !self.choices.is_empty() {
            choice(self.choices)
        } else {
            field(key)
        }
    }

    pub(super) fn schema(&self) -> Value {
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

pub(super) fn nested_field(name: &str, action: &str, key: &str) -> Value {
    match key {
        "producer" if action == "producer" => json!({"type":"string"}),
        "expected" if action == "producer" => json!({}),
        "http" if action == "producer" => json!({"type":"boolean"}),
        "mode" if action == "profile" => choice("hotspots stacks"),
        "limit" if action == "profile" => json!({"type":"integer","minimum":1,"maximum":100}),
        "method" if action == "selection" => json!({"type":"string"}),
        "records" if action == "method" => json!({"type":"object"}),
        "kind" if name == "hunin_measure" => json!({"const":action}),
        "records" if action == "deliver" => {
            json!({"type":"array","minItems":1,"maxItems":256,"items":{"type":"object","required":["id","schema","subject","payload"],"properties":{"id":{"type":"string"},"schema":{"type":"string"},"subject":{"type":"string"},"payload":{"type":"object"},"function":{"type":"string"},"operation":{"type":"string"},"location":{"type":"string"},"time":{"type":"object"}},"additionalProperties":false}})
        }
        "function_id" | "start" => json!({"type":"integer","minimum":0}),
        "request" if action == "http" => json!({"type":"integer","minimum":1}),
        "limit" if matches!(action, "functions" | "callers" | "hotspots") => {
            json!({"type":"integer","minimum":1,"maximum":30})
        }
        "cursor" if action == "measurements" => json!({"type":"object"}),
        "offset" | "line" | "column" | "generation" => json!({"type":"integer","minimum":0}),
        "length" if action == "value" => json!({"type":"integer","minimum":1,"maximum":45000}),
        "version" | "length" => json!({"type":"integer","minimum":1}),
        "revision" if action == "edit_context" => json!({"type":"string"}),
        "view" | "revision" | "since" => json!({"type":"string","pattern":"^(0|[1-9][0-9]*)$"}),
        "outcome" if action == "check" => choice("passed failed missing"),
        "outcome" => choice("complete incomplete failed"),
        "direction" => choice("forward reverse"),
        "origin" => choice("direct manifest from_run"),
        "schemas" if action == "gap" => json!({"type":"array","items":{"type":"string"}}),
        "cleanup_complete" | "verified" => json!({"type":"boolean"}),
        "facts" | "missing" | "entries" | "order" | "inputs" | "requires" | "refs" | "clocks"
        | "checks" => json!({"type":"array"}),
        "context" | "schemas" | "filter" | "time" | "spec" | "coverage" | "definition"
        | "artifact" | "schedule" | "quantities" | "scratch" | "from" | "to" | "corrects"
        | "denominator" | "numerator" | "oracle" | "sources" | "additions" => {
            json!({"type":"object"})
        }
        "subject" if action == "snapshot" => json!({"type":"object"}),
        "producer" | "previous" | "input" | "range" | "metadata" | "evidence" | "parser"
        | "limits" | "investigation" | "conditions" | "value" | "identity" | "request"
        | "output" | "variable" | "build" | "meaning" | "result" | "evaluation" => json!({}),
        _ => field(key),
    }
}
