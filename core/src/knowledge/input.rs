use super::invalid;
use crate::project::{self, Error, Result};
use serde::{
    Deserialize, Deserializer,
    de::{Error as _, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Value, json};
use std::fmt;

struct Unique(Value);
struct Json;
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        d.deserialize_any(Json)
    }
}
impl<'de> Visitor<'de> for Json {
    type Value = Unique;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value with unique keys")
    }
    fn visit_unit<E>(self) -> std::result::Result<Unique, E> {
        Ok(Unique(Value::Null))
    }
    fn visit_bool<E>(self, v: bool) -> std::result::Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_str<E>(self, v: &str) -> std::result::Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_u64<E>(self, v: u64) -> std::result::Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_i64<E>(self, v: i64) -> std::result::Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_f64<E>(self, v: f64) -> std::result::Result<Unique, E> {
        Ok(Unique(if v == 0.0 { 0.0 } else { v }.into()))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Unique, A::Error> {
        let mut a = vec![];
        while let Some(Unique(v)) = seq.next_element()? {
            a.push(v)
        }
        Ok(Unique(Value::Array(a)))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Unique, A::Error> {
        let mut m = serde_json::Map::new();
        while let Some(k) = map.next_key::<String>()? {
            if m.contains_key(&k) {
                return Err(A::Error::custom("duplicate field"));
            }
            m.insert(k, map.next_value::<Unique>()?.0);
        }
        Ok(Unique(Value::Object(m)))
    }
}

// check integer tokens before serde_json can round overflow into binary64.
// the deserializer is still responsible for syntax, escaping and utf-8.
pub fn parse(bytes: &[u8]) -> Result<Value> {
    if bytes.len() > project::MAX_VALUE_BYTES {
        return Err(Error::Limit("intent bytes".into()));
    }
    parse_envelope(bytes)
}

/// bound framing separately from the per-value and per-batch limits. a
/// complete 4 MiB delivery can carry additional routing and numeric tags.
pub const MAX_ENVELOPE_BYTES: usize = 6 * 1024 * 1024;
pub fn parse_envelope(bytes: &[u8]) -> Result<Value> {
    if bytes.len() > MAX_ENVELOPE_BYTES {
        return Err(Error::Limit("envelope bytes".into()));
    }
    let mut i = 0;
    let mut depth = 0_i32;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
            }
            b'{' | b'[' => {
                depth += 1;
                if depth > 32 {
                    return Err(Error::Limit("intent nesting".into()));
                }
            }
            b'}' | b']' => depth -= 1,
            b'-' | b'0'..=b'9' => {
                let start = i;
                while i < bytes.len()
                    && matches!(bytes[i], b'-' | b'+' | b'0'..=b'9' | b'e' | b'E' | b'.')
                {
                    i += 1
                }
                let token = std::str::from_utf8(&bytes[start..i]).map_err(|_| invalid("number"))?;
                if !token.contains(['e', 'E', '.'])
                    && token.parse::<u64>().is_err()
                    && token.parse::<i64>().is_err()
                {
                    return Err(invalid("integer"));
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    Ok(serde_json::from_slice::<Unique>(bytes)?.0)
}

pub(super) fn normalize(v: &mut Value, depth: u8) -> Result<()> {
    if depth >= 32 && (v.is_object() || v.is_array()) {
        return Err(Error::Limit("intent nesting".into()));
    }
    match v {
        Value::Object(m) => {
            for x in m.values_mut() {
                normalize(x, depth + 1)?
            }
        }
        Value::Array(a) => {
            for x in a {
                normalize(x, depth + 1)?
            }
        }
        Value::Number(n) if n.is_f64() && n.as_f64() == Some(0.0) => *v = json!(0.0),
        _ => {}
    }
    Ok(())
}
