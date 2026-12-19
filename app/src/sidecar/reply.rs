use hunin_core::project::Error;
use serde_json::{Value, json};

pub const MAX_BYTES: usize = 64 * 1024;

pub(super) fn complete(data: Value) -> Value {
    json!({"status":"complete","data":data})
}
pub fn tool_error(code: &str, message: &str) -> Value {
    json!({"status":"error","error":{"code":code,"message":message,"commit":"none"}})
}

fn unavailable() -> Value {
    tool_error("unavailable", "unavailable in this host or project")
}

fn invalid(field: &[Value], message: &str) -> Value {
    let mut v = tool_error("invalid_argument", message);
    v["error"]["field"] = json!(field);
    v
}

pub(super) fn contended(mut e: &(dyn std::error::Error + 'static)) -> bool {
    loop {
        if let Some(sqlite) = e.downcast_ref::<rusqlite::Error>() {
            return matches!(
                sqlite.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
            );
        }
        let Some(source) = e.source() else {
            return false;
        };
        e = source;
    }
}

pub fn error(e: Box<dyn std::error::Error>) -> Value {
    if contended(&*e) {
        return tool_error("busy", "database is busy");
    }
    if let Some(err) = e.downcast_ref::<crate::needs::Invalid>() {
        return invalid(&err.field, &err.message);
    }
    let message = e.to_string();
    match e.downcast_ref::<Error>() {
        Some(Error::RecordField {
            row,
            path,
            expected,
            ..
        }) => {
            let mut field = vec![
                json!("details"),
                json!("records"),
                json!(row),
                json!("payload"),
            ];
            field.extend_from_slice(path);
            return invalid(&field, &format!("expected {expected}"));
        }
        Some(Error::ForeignProject | Error::NotFound(_)) => return unavailable(),
        Some(Error::Conflict(_)) => return tool_error("conflict", &message),
        Some(Error::Limit(_)) => return tool_error("limit", &message),
        Some(Error::Closed) => return tool_error("closed", &message),
        _ => (),
    }
    if message.contains("denied")
        || message.contains("foreign project")
        || message.contains("not found")
        || message.contains("unavailable")
    {
        return unavailable();
    }
    let code = [
        "binding_required",
        "stale_binding",
        "conflict",
        "busy",
        "limit",
        "closed",
        "unconfirmed",
    ]
    .into_iter()
    .find(|c| message.contains(c))
    .unwrap_or("invalid_argument");
    tool_error(code, &message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_names_cannot_reclassify_invalid_input() {
        for key in ["denied", "limit", "busy", "not found", "conflict"] {
            let err =
                super::super::tools::validate("hunin_find", &json!({(key):true})).unwrap_err();
            let reply = error(err);
            assert_eq!(reply["error"]["code"], "invalid_argument");
            assert_eq!(reply["error"]["field"], json!([key]));
        }
        assert_eq!(
            error(Error::Conflict("limit".into()).into())["error"]["code"],
            "conflict"
        );
        assert_eq!(error(Error::ForeignProject.into()), error("denied".into()));
    }
}
