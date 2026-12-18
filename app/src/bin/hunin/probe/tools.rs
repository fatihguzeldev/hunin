use super::{Plan, Server};
use crate::common;
use hunin_app::probe::Collector;
use hunin_core::{
    project::ProjectBinding,
    query::{CatalogCursor, Continuation},
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(
    tag = "name",
    content = "args",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(super) enum Tool {
    Prepare {},
    Measure {
        project: ProjectBinding,
        request_id: String,
        input: String,
        wait_for_profile: Option<bool>,
        collector: Option<Collector>,
        function: Option<String>,
    },
    Request {
        project: ProjectBinding,
        request_id: String,
    },
    Measurements {
        run: String,
        name: Option<String>,
        cursor: Option<Box<Continuation>>,
    },
    Sources {
        run: String,
        cursor: Option<CatalogCursor>,
    },
    Records {
        run: String,
        source: String,
        schema: Option<String>,
        cursor: Option<Box<Continuation>>,
    },
    Runs {
        cursor: Option<CatalogCursor>,
    },
}
impl common::Tools for Server {
    fn list(&self) -> Vec<Value> {
        let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
            json!({
                "name":name,
                "description":description,
                "inputSchema":{
                    "type":"object", "properties":properties,
                    "required":required, "additionalProperties":false
                }
            })
        };
        let key = json!({"project":{"type":"object"},"request_id":{"type":"string","pattern":"^[0-9a-f]{32}$"}});
        let mut start = key.clone();
        start["input"] = json!({"type":"string","minLength":1,"maxLength":256});
        if matches!(self.plan, Plan::Native(_)) {
            start["wait_for_profile"] = json!({"type":"boolean","default":true,"description":"false returns application status before import. recover the finished profile with request."});
        }
        if let Plan::Sdk(plan) = &self.plan {
            start["collector"] = json!({"type":"string","enum":plan.collectors(),"description":"Optional. Use prepare for scope and costs. Keep timing controls on metrics."});
            if plan.collectors().iter().any(|c| *c != Collector::Metrics) {
                start["function"] = json!({"type":"string","minLength":1,"maxLength":256,"description":"Exact observed name to check for presence. Required for monitor."});
            }
        }
        vec![
            tool(
                "prepare",
                "get the configured trusted probe, store binding and a fresh request_id. no execution.",
                json!({}),
                &[],
            ),
            tool(
                "measure",
                "run the configured probe. use prepare first. input labels the dataset. reuse the same arguments only to retry.",
                start,
                &["project", "request_id", "input"],
            ),
            tool(
                "request",
                "recover a prior measurement by its prepared identity.",
                key,
                &["project", "request_id"],
            ),
            tool(
                "measurements",
                "read a native launch result or SDK events. filter SDK events by name or pass next as cursor. use records for native samples.",
                json!({"run":{"type":"string"},"name":{"type":"string"},"cursor":{"type":"object"}}),
                &["run"],
            ),
            tool(
                "sources",
                "list resource, instrumentation and enabled profile sources for a run. pass continuation as cursor.",
                json!({"run":{"type":"string"},"cursor":{"type":"object"}}),
                &["run"],
            ),
            tool(
                "records",
                "read records by source and optional schema from sources. pass continuation as cursor.",
                json!({"run":{"type":"string"},"source":{"type":"string"},"schema":{"type":"string"},"cursor":{"type":"object"}}),
                &["run", "source"],
            ),
            tool(
                "runs",
                "find runs after a restart. pass continuation as cursor.",
                json!({"cursor":{"type":"object"}}),
                &[],
            ),
        ]
    }
    fn call(&self, name: &str, args: Value) -> Value {
        let request_id = args["request_id"].clone();
        let mut body = self
            .execute(name, args)
            .unwrap_or_else(|e| json!({"error":e.to_string(),"request_id":request_id}));
        let mut text = body.to_string();
        if text.len() > 256 * 1024 {
            body = json!({"error":"result exceeds 256 KiB","run":body["run"]});
            text = body.to_string();
        }
        let failed = body.get("error").is_some()
            || body["collection_complete"] == false
            || body["application_success"] == false
            || matches!(
                body["state"].as_str(),
                Some("failed" | "uncertain" | "cancelled")
            );
        let mut reply = json!({"isError":failed,"content":[{"type":"text","text":text}]});
        reply["structuredContent"] = body;
        reply
    }
}
