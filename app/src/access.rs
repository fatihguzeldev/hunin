//! Optional read-only delegation for a hosted client. The host chooses the
//! policy path. A request or a saved project cannot grant itself permissions.
use super::*;
use hunin_project::{View, digest};
use std::{collections::BTreeSet, fs};

pub struct Scope {
    grants: Value,
    pub fingerprint: String,
}
impl Scope {
    pub fn load() -> Result<Option<Self>> {
        let Some(path) = std::env::var_os("HUNIN_SCOPE_FILE") else {
            return Ok(None);
        };
        let bytes = fs::read(path).context("access policy unavailable")?;
        let grants: Value = serde_json::from_slice(&bytes)?;
        ensure!(
            grants["project"].is_string() && grants["items"].is_object(),
            "invalid access policy"
        );
        Ok(Some(Self {
            grants,
            fingerprint: digest(&bytes),
        }))
    }

    pub fn permits(op: &str) -> bool {
        matches!(
            op,
            "status"
                | "get"
                | "query"
                | "read"
                | "relevance"
                | "compare_saved"
                | "changes"
                | "related"
        )
    }
    pub fn check(&self, db: &Project, op: &str) -> Result<()> {
        ensure!(
            self.grants["project"] == db.identity && Self::permits(op),
            "operation unavailable"
        );
        Ok(())
    }

    /// A whole-item grant can identify its removal. It conveys no access to
    /// the former item's dependencies or other items affected by removal.
    pub fn removal_visible(&self, id: &str) -> bool {
        self.grants["items"][id] == true
    }

    pub fn item(&self, v: &View, id: &str) -> Result<Value> {
        let grant = &self.grants["items"][id];
        ensure!(
            grant == true || grant["sources"].is_object(),
            "item unavailable"
        );
        let item = v.get(id).map_err(|_| anyhow::anyhow!("item unavailable"))?;
        if grant == true {
            // A whole saved answer depends transitively on each original input.
            let mut visited = BTreeSet::new();
            let mut pending = vec![item.clone()];
            while let Some(current) = pending.pop() {
                for link in current["links"].as_array().into_iter().flatten() {
                    let reference = link.as_str().context("item unavailable")?;
                    ensure!(self.grants["items"][reference] == true, "item unavailable");
                    // A citation can refer to a superseded revision whose
                    // dependencies have since changed. Authorize both views.
                    let version = current["versions"][reference].as_str();
                    for token in [Some(v.revision.as_str()), version].into_iter().flatten() {
                        if visited.insert((reference.to_owned(), token.to_owned())) {
                            let old = v
                                .at(token)
                                .and_then(|view| view.get(reference))
                                .map_err(|_| anyhow::anyhow!("item unavailable"))?;
                            if version == Some(token) {
                                ensure!(old["version"] == token, "item unavailable");
                            }
                            pending.push(old);
                        }
                    }
                }
            }
            Ok(item)
        } else {
            ensure!(
                item["kind"] == "recording" && item["plan"]["rolling"].is_null(),
                "item unavailable"
            );
            Ok(
                json!({"id":id,"kind":"recording","version":item["version"],"status":"restricted","summary":{"coverage":"unknown"}}),
            )
        }
    }

    pub fn rows(&self, v: &View, id: &str, only: Option<&str>) -> Result<Vec<Value>> {
        self.rows_for_view(v, id, only, None)
    }
    pub fn rows_since(
        &self,
        v: &View,
        id: &str,
        only: Option<&str>,
        from: &str,
    ) -> Result<Vec<Value>> {
        self.rows_for_view(v, id, only, Some(from))
    }
    fn rows_for_view(
        &self,
        v: &View,
        id: &str,
        only: Option<&str>,
        from: Option<&str>,
    ) -> Result<Vec<Value>> {
        self.item(v, id)?;
        let read = |source: Option<&str>| match from {
            Some(start) => v.rows_since(id, source, start),
            None => v.rows(id, source),
        };
        let grant = &self.grants["items"][id];
        if grant == true {
            return read(only);
        }
        let mut rows = vec![];
        for (source, fields) in grant["sources"].as_object().context("item unavailable")? {
            if only.is_some_and(|s| s != source) {
                continue;
            }
            for row in read(Some(source))? {
                if fields == true {
                    rows.push(row);
                } else {
                    let mut visible = json!({"_source":source,"_recording":id,"_row":row["_row"],"_revision":row["_revision"]});
                    if let Some(origin) = row.get("_origin") {
                        visible["_origin"] =
                            json!(digest(&serde_json::to_vec(&(&self.fingerprint, origin))?));
                    }
                    for field in fields.as_array().context("invalid field grant")? {
                        let name = field.as_str().context("invalid field grant")?;
                        if let Some(value) = hunin_analysis::field(&row, name) {
                            visible[name] = value.clone();
                            if let Some(unit) = row["units"].get(name) {
                                visible["units"][name] = unit.clone();
                            }
                        }
                    }
                    rows.push(visible)
                }
            }
        }
        Ok(rows)
    }
}
