use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const LIMIT: usize = 64 * 1024;

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct CustomSchemas(BTreeMap<String, CustomSchema>);

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct CustomSchema {
    pub declaration: Value,
    pub digest: String,
}

fn name_ok(name: &str) -> bool {
    name.len() <= 128
        && !name.trim().is_empty()
        && !name.starts_with('$')
        && !name.contains(char::is_control)
}

fn invalid(path: &str, reason: &str) -> Error {
    Error::Invalid(format!("{path} expected {reason}"))
}

fn normalize_object(fields: &mut Value, path: &str, depth: usize) -> Result<()> {
    let fields = fields
        .as_object_mut()
        .filter(|m| (1..=256).contains(&m.len()) && depth <= 8)
        .ok_or_else(|| invalid(path, "1..=256 fields at depth <= 8"))?;
    for (name, field) in fields {
        let path = format!("{path}.{name}");
        if !name_ok(name) {
            return Err(invalid(&path, "valid field name"));
        }
        normalize(field, &path, depth, true)?;
    }
    Ok(())
}

fn normalize(field: &mut Value, path: &str, depth: usize, optional: bool) -> Result<()> {
    if field.get("$type").is_some() {
        let descriptor = field.as_object_mut().unwrap();
        for (key, v) in descriptor.iter() {
            let valid = match key.as_str() {
                "$type" => true,
                "nullable" => v.is_boolean(),
                "optional" => optional && v.is_boolean(),
                "unit" | "meaning" => v.as_str().is_some_and(|s| {
                    !s.trim().is_empty() && s.len() <= if key == "unit" { 128 } else { 4096 }
                }),
                _ => false,
            };
            if !valid {
                return Err(invalid(path, &format!("valid descriptor option {key}")));
            }
        }
        descriptor.retain(|k, v| !matches!(k.as_str(), "optional" | "nullable") || v != false);
        normalize_type(&mut descriptor["$type"], path, depth)?;
        if descriptor.contains_key("unit")
            && !matches!(
                descriptor["$type"].as_str(),
                Some("signed" | "unsigned" | "float")
            )
        {
            return Err(invalid(path, "numeric type for unit"));
        }
        if descriptor.len() == 1 {
            *field = descriptor["$type"].take();
        }
        Ok(())
    } else {
        normalize_type(field, path, depth)
    }
}

fn normalize_type(field: &mut Value, path: &str, depth: usize) -> Result<()> {
    match field {
        Value::String(s) if s == "integer" => *s = "signed".into(),
        Value::String(s)
            if matches!(
                s.as_str(),
                "signed" | "unsigned" | "float" | "string" | "boolean"
            ) => {}
        Value::Array(a) if a.len() == 1 && depth < 8 => {
            normalize(&mut a[0], &format!("{path}[]"), depth + 1, false)?
        }
        Value::Object(_) => normalize_object(field, path, depth + 1)?,
        _ => return Err(invalid(path, "scalar, object or [type] at depth <= 8")),
    }
    Ok(())
}

// Bare object fields can themselves be named "nullable", "optional", "meaning" or "unit".
fn option<'a>(field: &'a Value, key: &str) -> Option<&'a Value> {
    field.get("$type")?;
    field.get(key)
}

fn kind(field: &Value) -> FieldType {
    let ty = field.get("$type").unwrap_or(field);
    let kind = match ty.as_str() {
        Some("string") => FieldType::String,
        Some("boolean") => FieldType::Boolean,
        Some("unsigned") => FieldType::Unsigned,
        Some("signed") => FieldType::Signed,
        Some("float") => FieldType::Float,
        _ if ty.is_array() => FieldType::Array,
        _ => FieldType::Object,
    };
    if option(field, "nullable").is_some() {
        FieldType::Nullable(Box::new(kind))
    } else {
        kind
    }
}

// Build the diagnostic path on failure only. Field names can contain dots
// and brackets, so a display string cannot serve as a machine-readable path.
struct Issue {
    path: Vec<Value>,
    expected: String,
}
impl Issue {
    fn at(mut self, key: Value) -> Self {
        self.path.push(key);
        self
    }
    fn location(&self, name: &str) -> String {
        let mut path = name.to_owned();
        for part in self.path.iter().rev() {
            if let Some(key) = part.as_str() {
                path.push('.');
                path.push_str(key);
            } else {
                path.push_str(&format!("[{part}]"));
            }
        }
        path
    }
    fn describe(&self, name: &str) -> Error {
        invalid(&self.location(name), &self.expected)
    }
}
fn expected(reason: &str) -> Issue {
    Issue {
        path: vec![],
        expected: reason.into(),
    }
}
fn validate_field(field: &Value, value: &Value) -> std::result::Result<(), Issue> {
    if option(field, "nullable").is_some() && value.is_null() {
        return Ok(());
    }
    let ty = field.get("$type").unwrap_or(field);
    match ty {
        Value::Object(fields) => {
            let map = value.as_object().ok_or_else(|| expected("object"))?;
            for (k, f) in fields {
                if let Some(v) = map.get(k) {
                    validate_field(f, v).map_err(|e| e.at(json!(k)))?;
                } else if option(f, "optional").is_none() {
                    return Err(expected("required field").at(json!(k)));
                }
            }
            if let Some(k) = map.keys().find(|k| !fields.contains_key(*k)) {
                return Err(expected("declared field").at(json!(k)));
            }
        }
        Value::Array(item) => {
            for (i, v) in value
                .as_array()
                .ok_or_else(|| expected("array"))?
                .iter()
                .enumerate()
            {
                validate_field(&item[0], v).map_err(|e| e.at(json!(i)))?;
            }
        }
        Value::String(s) => {
            let exact = if s == "float" && !value.is_f64() {
                let integer = value
                    .as_u64()
                    .map(i128::from)
                    .or_else(|| value.as_i64().map(i128::from));
                integer.is_some_and(|n| n as f64 as i128 == n)
            } else {
                true
            };
            if !exact || !kind(ty).accepts(value) {
                return Err(expected(s));
            }
        }
        _ => return Err(expected("declared type")),
    }
    Ok(())
}

impl CustomSchema {
    pub fn many(&self) -> bool {
        self.declaration.get("$many").is_some()
    }
    fn root(&self) -> &Value {
        self.declaration.get("$many").unwrap_or(&self.declaration)
    }
    pub fn validate(&self, name: &str, index: usize, payload: &Value) -> Result<()> {
        let path = format!("{name}[{index}]");
        if serde_json::to_vec(payload)?.len() > LIMIT {
            return Err(Error::Limit(format!("{path} exceeds 64 KiB")));
        }
        validate_field(self.root(), payload).map_err(|issue| issue.describe(&path))
    }
    pub(super) fn validate_row(
        &self,
        row: usize,
        name: &str,
        ordinal: usize,
        payload: &Value,
    ) -> Result<()> {
        if serde_json::to_vec(payload)?.len() > LIMIT {
            return Err(Error::Limit(format!("record {row} exceeds 64 KiB")));
        }
        validate_field(self.root(), payload).map_err(|mut issue| {
            let location = issue.location(&format!("{name}[{ordinal}]"));
            issue.path.reverse();
            Error::RecordField {
                location,
                row,
                path: issue.path,
                expected: issue.expected,
            }
        })
    }
    pub fn validate_field(&self, name: &str, value: &Value) -> Result<()> {
        validate_field(
            self.root()
                .get(name)
                .ok_or_else(|| invalid(name, "declared field"))?,
            value,
        )
        .map_err(|issue| issue.describe(name))
    }
    pub fn projection(&self, name: &str) -> RecordSchema {
        let fields = self
            .root()
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, f)| {
                (
                    name.clone(),
                    FieldSchema {
                        kind: kind(f),
                        required: option(f, "optional").is_none(),
                        unit: option(f, "unit").and_then(Value::as_str).map(str::to_owned),
                        meaning: option(f, "meaning")
                            .and_then(Value::as_str)
                            .unwrap_or(name)
                            .to_owned(),
                    },
                )
            })
            .collect();
        RecordSchema {
            name: name.into(),
            description: name.into(),
            version: 1,
            fields,
        }
    }
}

impl CustomSchemas {
    pub fn parse(value: &Value) -> Result<Self> {
        let entries = value
            .as_object()
            .filter(|m| (1..=64).contains(&m.len()))
            .ok_or_else(|| invalid("schemas", "1..=64 names"))?;
        if serde_json::to_vec(value)?.len() > LIMIT {
            return Err(Error::Limit("schemas exceed 64 KiB".into()));
        }
        let mut result = Self::default();
        for (name, decl) in entries {
            if !name_ok(name) || reserved(name) {
                return Err(invalid(name, "unreserved schema name"));
            }
            let mut declaration = decl.clone();
            if declaration
                .as_object()
                .is_some_and(|m| m.len() == 1 && m.contains_key("$many"))
            {
                normalize_object(&mut declaration["$many"], name, 1)?;
            } else {
                normalize_object(&mut declaration, name, 1)?;
            }
            let digest = format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&json!({(name):declaration}))?)
            );
            result.0.insert(
                name.clone(),
                CustomSchema {
                    declaration,
                    digest,
                },
            );
        }
        Ok(result)
    }
    pub fn iter(&self) -> impl Iterator<Item = (&String, &CustomSchema)> {
        self.0.iter()
    }
    pub fn get(&self, name: &str) -> Option<&CustomSchema> {
        self.0.get(name)
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn declarations(&self) -> Value {
        Value::Object(
            self.iter()
                .map(|(k, v)| (k.clone(), v.declaration.clone()))
                .collect(),
        )
    }
}

impl SourceDefinition {
    pub fn producer_metadata(&self) -> &Value {
        if self.metadata.get("hunin_custom_schemas").is_some() {
            &self.metadata["producer"]
        } else {
            &self.metadata
        }
    }

    pub fn with_custom_schemas(mut self, schemas: CustomSchemas) -> Result<Self> {
        if schemas.is_empty() {
            return Ok(self);
        }
        if self.schemas.len() + schemas.0.len() > 64 {
            return Err(Error::Limit("source exceeds 64 schemas".into()));
        }
        if self.metadata.get("hunin_custom_schemas").is_some()
            || self.schemas.iter().any(|s| schemas.get(&s.name).is_some())
        {
            return Err(Error::Invalid("duplicate custom schema binding".into()));
        }
        self.schemas
            .extend(schemas.iter().map(|(k, v)| v.projection(k)));
        self.metadata = json!({"producer":self.metadata,"hunin_custom_schemas":schemas});
        crate::project::encode_bounded(&self)?;
        Ok(self)
    }

    pub fn custom_schemas(&self) -> Result<CustomSchemas> {
        let Some(stored) = self.metadata.get("hunin_custom_schemas") else {
            return Ok(CustomSchemas::default());
        };
        let entries = stored
            .as_object()
            .ok_or_else(|| invalid("schemas", "object"))?;
        let schemas = CustomSchemas::parse(&Value::Object(
            entries
                .iter()
                .map(|(k, v)| (k.clone(), v["declaration"].clone()))
                .collect(),
        ))?;
        if serde_json::to_value(&schemas)? != *stored {
            return Err(invalid("schemas", "normalized declaration and digest"));
        }
        for (k, v) in schemas.iter() {
            let mut matched = self.schemas.iter().filter(|s| &s.name == k);
            if matched.next() != Some(&v.projection(k)) || matched.next().is_some() {
                return Err(invalid(k, "one matching projection"));
            }
        }
        Ok(schemas)
    }
}

fn reserved(name: &str) -> bool {
    matches!(
        name,
        "browser.browsing-context"
            | "browser.collection"
            | "browser.execution-context"
            | "browser.frame"
            | "browser.realm"
            | "browser.script"
            | "browser.script-chunk"
            | "browser.sourcemap-location"
            | "browser.target"
            | "eventpipe.event"
            | "eventpipe.frame"
            | "eventpipe.profile"
            | "eventpipe.stack"
            | "gecko.metadata"
            | "gecko.string"
            | "gecko.table-row"
            | "gecko.table-schema"
            | "jfr.frame"
            | "jfr.recording"
            | "jfr.sample"
            | "native.aggregate"
            | "native.capture"
            | "native.event"
            | "native.frame"
            | "native.image"
            | "native.inline"
            | "native.llvm_coverage.function"
            | "native.sample"
            | "node.http.request"
            | "php.monitor"
            | "platform.process_resources"
            | "pprof.function"
            | "pprof.location"
            | "pprof.mapping"
            | "pprof.profile"
            | "pprof.sample"
            | "prepared.report"
            | "python.cprofile"
            | "python.cprofile-edge"
            | "python.cprofile-function"
            | "ruby.event"
            | "ruby.trace"
            | "safari.call"
            | "safari.function"
            | "safari.instrumentation"
            | "safari.script"
            | "sdk.event"
            | "sourcemap.header"
            | "sourcemap.location"
            | "sourcemap.segment"
            | "sourcemap.source"
            | "v8.edge"
            | "v8.node"
            | "v8.position-tick"
            | "v8.profile"
            | "v8.sample"
            | "wall.stack"
            | "xdebug.call"
            | "xdebug.cost"
            | "xdebug.file"
            | "xdebug.function"
            | "xdebug.profile"
    )
}
