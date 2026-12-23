//! Optional delegation for a hosted client. The host chooses the
//! policy path. A request or a saved project cannot grant itself permissions.
use super::*;
use hunin_project::{View, digest};
use std::{collections::BTreeSet, fs};

pub struct Scope {
    grants: Value,
    pub fingerprint: String,
}

// An authorized value keeps its unit and any prohibition on summing it.
// Never copy a producer's whole declaration, which may contain private notes.
fn safe_unit(unit: &Value) -> bool {
    unit.as_str().is_some_and(|s| {
        (1..=128).contains(&s.len())
            && s.trim() == s
            && s.chars()
                .all(|c| c.is_alphanumeric() || "_-./%+*^() ".contains(c))
    })
}

fn qualifiers(row: &Value, visible: &mut Value, name: &str, value: Option<&Value>) {
    if name.len() >= 4096 {
        return;
    }
    if (value.is_some()
        || hunin_analysis::field(&row["units"], name).is_some()
        || row["fields"].get(name).is_some())
        && let Some(unit) = hunin_analysis::unit(row, name).filter(|v| safe_unit(v))
        && visible.get("units").is_none_or(Value::is_object)
        && hunin_analysis::unit(visible, name).is_none()
    {
        visible["units"][name] = unit.clone();
    }
    if (row["fields"][name]["additive"] == false
        || (value.is_some_and(Value::is_number) && hunin_analysis::non_additive(row)))
        && visible.get("fields").is_none_or(Value::is_object)
        && visible["fields"].get(name).is_none_or(Value::is_object)
        && hunin_analysis::field(visible, &format!("fields.{name}.additive")).is_none()
    {
        visible["fields"][name]["additive"] = json!(false);
    }
    // A parent object grant also authorizes its leaves. Keep their qualifiers
    // under the same dotted identities that field discovery uses.
    if let Some(object) = value.and_then(Value::as_object) {
        for (key, child) in object {
            qualifiers(row, visible, &format!("{name}.{key}"), Some(child))
        }
    } else if let Some(array) = value.and_then(Value::as_array)
        && (row["units"].is_object() || row["fields"].is_object())
    {
        for (i, child) in array.iter().enumerate() {
            qualifiers(row, visible, &format!("{name}.{i}"), Some(child))
        }
    }
}

fn projected_query(fields: &Value, query: &Value) -> Result<()> {
    // Redaction can hide event identity, conflicts, counter resets, losses,
    // weights and clocks. Eligibility depends on the grant, never on whether
    // a particular hidden value was present.
    let op = query.get("op").and_then(Value::as_str).unwrap_or("rows");
    ensure!(
        matches!(op, "rows" | "fields" | "references" | "series" | "count")
            && query.get("population").is_none_or(|v| v == "rows")
            && ["interval", "track", "path", "anywhere", "leaf"]
                .iter()
                .all(|key| query.get(*key).is_none()),
        "this calculation requires complete source access. select a permitted whole source, inspect the visible rows or count reported rows"
    );
    let allowed = fields.as_array().context("invalid field grant")?;
    let accessible = |path: &str| {
        let includes = |name: &str| {
            allowed.iter().filter_map(Value::as_str).any(|field| {
                name == field
                    || name
                        .strip_prefix(field)
                        .is_some_and(|rest| rest.starts_with('.'))
            })
        };
        matches!(
            path,
            "_source" | "_recording" | "_row" | "_revision" | "_origin"
        ) || includes(path)
            || path.strip_prefix("units.").is_some_and(includes)
            || path
                .strip_prefix("fields.")
                .and_then(|s| s.strip_suffix(".additive"))
                .is_some_and(includes)
    };
    fn validate(condition: &Value, accessible: &impl Fn(&str) -> bool) -> Result<()> {
        for (name, value) in condition.as_object().into_iter().flatten() {
            if matches!(name.as_str(), "or" | "and") {
                for clause in value.as_array().into_iter().flatten() {
                    validate(clause, accessible)?;
                }
            } else {
                ensure!(accessible(name), "unsupported field {name}");
            }
        }
        Ok(())
    }
    validate(&query["where"], &accessible)?;
    for key in group_fields(query) {
        ensure!(accessible(key), "unsupported grouping field {key}");
    }
    Ok(())
}
fn group_fields(query: &Value) -> impl Iterator<Item = &str> {
    let key = &query["group_by"];
    key.as_str().into_iter().chain(
        key.as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str),
    )
}
impl Scope {
    pub fn load() -> Result<Option<Self>> {
        let Some(path) = std::env::var_os("HUNIN_SCOPE_FILE") else {
            return Ok(None);
        };
        let bytes = fs::read(path).context("access policy unavailable")?;
        let grants: Value = serde_json::from_slice(&bytes)?;
        ensure!(
            grants["project"].is_string()
                && (grants["items"].is_object() || grants["publish"].is_object()),
            "invalid access policy"
        );
        if let Some(grant) = grants.get("publish") {
            for field in ["id", "source", "generation"] {
                hunin_project::key(text(grant, field)?)?;
            }
            ensure!(
                grant
                    .as_object()
                    .context("invalid publisher policy")?
                    .iter()
                    .all(|(key, value)| match key.as_str() {
                        "id" | "source" | "generation" => true,
                        "close" | "completion" => value.is_boolean(),
                        _ => false,
                    }),
                "invalid publisher policy"
            );
        }
        Ok(Some(Self {
            grants,
            fingerprint: digest(&bytes),
        }))
    }

    pub fn permits(&self, op: &str) -> bool {
        if op == "contribute" {
            return self.grants["publish"].is_object();
        }
        self.grants["items"].is_object()
            && matches!(
                op,
                "status"
                    | "get"
                    | "query"
                    | "read"
                    | "relevance"
                    | "reevaluate"
                    | "compare_saved"
                    | "changes"
                    | "related"
            )
    }
    pub fn authorize(&self, op: &str, args: &Value) -> Result<()> {
        ensure!(self.permits(op), "operation unavailable");
        if op == "contribute" {
            // Omitted close means true for an unrestricted contribution.
            let grant = &self.grants["publish"];
            ensure!(
                ["id", "source", "generation"]
                    .iter()
                    .all(|key| args[*key] == grant[*key])
                    && (args["close"] == false || grant["close"] == true)
                    && (args.get("completion").is_none() || grant["completion"] == true)
                    && args.get("late_for").is_none()
                    && args.get("title").is_none(),
                "operation unavailable"
            );
        }
        Ok(())
    }

    pub fn describe_publisher(&self, entry: &mut Value) {
        entry["description"] = json!(
            "publish to the assigned external recording, source and generation. retry with the same request and arguments"
        );
        let schema = &mut entry["inputSchema"];
        let grant = &self.grants["publish"];
        let mut required = vec!["request", "id", "source", "generation", "rows"];
        let fields = schema["properties"]
            .as_object_mut()
            .expect("catalog fields");
        fields.remove("title");
        fields.remove("late_for");
        if grant["completion"] != true {
            fields.remove("completion");
        }
        if grant["close"] != true {
            required.push("close");
            fields.insert("close".into(), json!({"type":"boolean","enum":[false]}));
        }
        schema["required"] = json!(required);
    }

    pub fn check_project(&self, db: &Project) -> Result<()> {
        ensure!(
            self.grants["project"] == db.identity,
            "operation unavailable"
        );
        Ok(())
    }
    pub fn recheck(&self) -> Result<()> {
        ensure!(
            Self::load()?.is_some_and(|current| current.fingerprint == self.fingerprint),
            "access policy changed"
        );
        Ok(())
    }

    pub(crate) fn whole_item(&self, id: &str) -> bool {
        self.grants["items"][id] == true
    }
    /// A whole-item grant can identify its removal. It conveys no access to
    /// the former item's dependencies or other items affected by removal.
    pub fn removal_visible(&self, id: &str) -> bool {
        self.whole_item(id)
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

    pub fn rows(
        &self,
        v: &View,
        id: &str,
        only: Option<&str>,
        query: &Value,
    ) -> Result<Vec<Value>> {
        self.rows_for_view(v, id, only, None, Some(query))
    }
    pub fn rows_since(
        &self,
        v: &View,
        id: &str,
        only: Option<&str>,
        from: &str,
    ) -> Result<Vec<Value>> {
        self.rows_for_view(v, id, only, Some(from), None)
    }

    fn project_row(&self, id: &str, source: &str, fields: &Value, row: Value) -> Result<Value> {
        if fields == true {
            return Ok(row);
        }
        let mut visible = json!({"_source":source,"_recording":id,"_row":row["_row"],"_revision":row["_revision"]});
        if let Some(origin) = row.get("_origin") {
            visible["_origin"] = json!(digest(&serde_json::to_vec(&(&self.fingerprint, origin))?));
        }
        let names = fields.as_array().context("invalid field grant")?;
        for field in names {
            let name = field.as_str().context("invalid field grant")?;
            if let Some(value) = hunin_analysis::field(&row, name) {
                visible[name] = value.clone();
            }
        }
        for name in names.iter().filter_map(Value::as_str) {
            if !matches!(name, "units" | "fields") {
                qualifiers(&row, &mut visible, name, hunin_analysis::field(&row, name));
            }
        }
        Ok(visible)
    }
    pub fn find_observation(
        scope: Option<&Self>,
        v: &View,
        id: &str,
        row: Option<&str>,
        matches: impl Fn(&Value) -> bool,
    ) -> Result<Option<Value>> {
        if let Some(policy) = scope {
            policy.item(v, id)?;
            if !policy.whole_item(id) {
                let sources = policy.grants["items"][id]["sources"]
                    .as_object()
                    .context("item unavailable")?;
                for (source, fields) in sources {
                    let found = v.find_observation(id, Some(source), row, |raw| {
                        let value = policy.project_row(id, source, fields, raw)?;
                        Ok(matches(&value).then_some(value))
                    })?;
                    if found.is_some() {
                        return Ok(found);
                    }
                }
                return Ok(None);
            }
        }
        v.find_observation(id, None, row, |value| Ok(matches(&value).then_some(value)))
    }

    fn rows_for_view(
        &self,
        v: &View,
        id: &str,
        only: Option<&str>,
        from: Option<&str>,
        query: Option<&Value>,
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
            let raw = read(Some(source))?;
            if fields == true {
                rows.extend(raw);
                continue;
            }
            if !raw.is_empty()
                && let Some(query) = query
            {
                projected_query(fields, query)?;
            }
            for row in raw {
                if let Some(query) = query {
                    for path in group_fields(query) {
                        if let Some(unit) = hunin_analysis::unit(&row, path) {
                            ensure!(safe_unit(unit), "invalid unit for {path}");
                        }
                    }
                }
                rows.push(self.project_row(id, source, fields, row)?);
            }
        }
        Ok(rows)
    }
}
