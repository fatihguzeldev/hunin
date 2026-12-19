use super::numbers;
use hunin_app::sidecar::{MAX_BYTES, tool_error};
use serde_json::{Value, json};
fn oversized(v: &Value) -> Value {
    let mut small = tool_error(
        "limit",
        "reply exceeds 64 KiB. Narrow the selection or retrieve the receipt.",
    );
    if let Some(id) = v["receipt"]["request_id"].as_str() {
        let commit = match v["status"].as_str() {
            Some("error") => v["error"]["commit"].as_str().unwrap_or("unknown"),
            Some("uncertain" | "pending") => "unknown",
            _ => "confirmed",
        };
        small["error"]["commit"] = json!(commit);
        small["request_id"] = json!(id);
    }
    small
}

pub(super) fn render(mut v: Value) -> Value {
    let text = numbers::encode(&mut v).ok().map(|()| v.to_string());
    let (is_error, text) = match text {
        Some(text) if text.len() <= MAX_BYTES => (v["status"] == "error", text),
        _ => (true, oversized(&v).to_string()),
    };
    json!({"isError":is_error,"content":[{"type":"text","text":text}]})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn truncation_retains_lookup_identity_and_commit_certainty() {
        for (status, expected) in [
            ("committed", "confirmed"),
            ("pending", "unknown"),
            ("uncertain", "unknown"),
            ("error", "none"),
        ] {
            let mut reply = tool_error("invalid_argument", "test");
            reply["status"] = json!(status);
            reply["receipt"] = json!({"request_id":"K"});
            reply["data"] = json!("x".repeat(MAX_BYTES));
            let wire = render(reply);
            assert_eq!(wire["isError"], true);
            let text = wire["content"][0]["text"].as_str().unwrap();
            assert!(text.len() <= MAX_BYTES);
            let v: Value = serde_json::from_str(text).unwrap();
            assert_eq!(v["request_id"], "K");
            assert_eq!(v["error"]["code"], "limit");
            assert_eq!(v["error"]["commit"], expected);
        }
    }
}
