use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Record, SourceDefinition};
use crate::project::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldType {
    Boolean,
    Signed,
    Unsigned,
    Float,
    String,
    Object,
    Array,
    Nullable(Box<FieldType>),
}

impl FieldType {
    pub fn accepts(&self, value: &Value) -> bool {
        match self {
            Self::Boolean => value.is_boolean(),
            Self::Signed => value.as_i64().is_some(),
            Self::Unsigned => value.as_u64().is_some(),
            Self::Float => value.as_f64().is_some_and(f64::is_finite),
            Self::String => value.is_string(),
            Self::Object => value.is_object(),
            Self::Array => value.is_array(),
            Self::Nullable(inner) => value.is_null() || inner.accepts(value),
        }
    }

    pub fn supports_equality(&self) -> bool {
        match self {
            Self::Object | Self::Array => false,
            Self::Nullable(inner) => inner.supports_equality(),
            _ => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldSchema {
    pub kind: FieldType,
    pub required: bool,
    pub unit: Option<String>,
    pub meaning: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordSchema {
    pub name: String,
    pub version: u32,
    pub fields: BTreeMap<String, FieldSchema>,
    pub description: String,
}

pub(super) fn validate_record<'a>(
    record: &Record,
    definition: &'a SourceDefinition,
) -> Result<&'a RecordSchema> {
    crate::project::validate_id(&record.id)?;
    crate::project::validate_id(&record.subject)?;
    for value in [&record.function, &record.location, &record.operation]
        .into_iter()
        .flatten()
    {
        if value.is_empty() || value.len() > 4096 || value.contains('\0') {
            return Err(Error::Invalid(
                "record dimension must contain 1..=4096 non-nul bytes".into(),
            ));
        }
    }
    let schema = definition
        .schemas
        .iter()
        .find(|schema| schema.name == record.schema && schema.version == record.schema_version)
        .ok_or_else(|| {
            Error::Invalid(format!(
                "unregistered schema {}:{}",
                record.schema, record.schema_version
            ))
        })?;
    schema.validate_payload(&record.payload)?;
    if let Some(time) = &record.time {
        if !definition.clocks.iter().any(|clock| clock.id == time.clock) {
            return Err(Error::Invalid("record clock is unregistered".into()));
        }
        if time.end.is_some_and(|end| end < time.start) {
            return Err(Error::Invalid(
                "record interval ends before it starts".into(),
            ));
        }
    }
    Ok(schema)
}

impl RecordSchema {
    pub(crate) fn validate_definition(&self) -> Result<()> {
        crate::project::validate_id(&self.name)?;
        if self.version == 0 || self.fields.is_empty() || self.fields.len() > 256 {
            return Err(Error::Invalid(
                "schema needs a version and 1..=256 typed fields".into(),
            ));
        }
        if self.description.is_empty() || self.description.len() > 4096 {
            return Err(Error::Invalid(
                "schema description must contain 1..=4096 bytes".into(),
            ));
        }
        for (name, field) in &self.fields {
            let mut kind = &field.kind;
            let mut depth = 0;
            while let FieldType::Nullable(inner) = kind {
                depth += 1;
                if depth > 64 {
                    return Err(Error::Invalid("field type nesting exceeds 64".into()));
                }
                kind = inner;
            }
            crate::project::validate_id(name)?;
            if field.meaning.is_empty() || field.meaning.len() > 4096 {
                return Err(Error::Invalid(
                    "field meaning must contain 1..=4096 bytes".into(),
                ));
            }
            if field
                .unit
                .as_ref()
                .is_some_and(|s| s.is_empty() || s.len() > 128)
            {
                return Err(Error::Invalid(
                    "field unit must contain 1..=128 bytes".into(),
                ));
            }
        }
        Ok(())
    }

    pub fn validate_payload(&self, value: &Value) -> Result<()> {
        let object = value
            .as_object()
            .ok_or_else(|| Error::Invalid("record payload must be an object".into()))?;
        for (name, field) in &self.fields {
            let Some(value) = object.get(name) else {
                if field.required {
                    return Err(Error::Invalid(format!("missing field {name}")));
                }
                continue;
            };
            let valid = field.kind.accepts(value);
            if !valid {
                return Err(Error::Invalid(format!(
                    "field {name} has an incompatible type"
                )));
            }
        }
        Ok(())
    }
}
