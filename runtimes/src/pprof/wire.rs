//! protobuf fields borrow their bytes from the decompressed profile.
//! nested messages are decoded as the extractor visits each record.
use crate::{Error, Result};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) enum Wire<'a> {
    Int(u64),
    Bytes(&'a [u8]),
    Fixed(&'a [u8]),
}
pub(super) type Message<'a> = BTreeMap<u32, Vec<Wire<'a>>>;

pub(super) fn varint(bytes: &[u8], cursor: &mut usize) -> Result<u64> {
    let mut value = 0u64;
    for shift in (0..70).step_by(7) {
        let byte = *bytes
            .get(*cursor)
            .ok_or_else(|| Error("truncated protobuf varint".into()))?;
        *cursor += 1;
        if shift == 63 && byte > 1 {
            return Err(Error("protobuf varint overflow".into()));
        }
        value |= u64::from(byte & 127) << shift;
        if byte & 128 == 0 {
            return Ok(value);
        }
    }
    Err(Error("protobuf varint overflow".into()))
}

pub(super) fn message(bytes: &[u8]) -> Result<Message<'_>> {
    let mut fields: Message = BTreeMap::new();
    let mut cursor = 0;
    while cursor < bytes.len() {
        let key = varint(bytes, &mut cursor)?;
        let tag = u32::try_from(key >> 3).map_err(|_| Error("protobuf tag overflow".into()))?;
        if tag == 0 || tag > 536870911 {
            return Err(Error("invalid protobuf tag".into()));
        }
        let wire = match key & 7 {
            0 => Wire::Int(varint(bytes, &mut cursor)?),
            1 | 2 | 5 => {
                let length = match key & 7 {
                    1 => 8,
                    5 => 4,
                    _ => usize::try_from(varint(bytes, &mut cursor)?)
                        .map_err(|_| Error("protobuf length overflow".into()))?,
                };
                let end = cursor
                    .checked_add(length)
                    .filter(|end| *end <= bytes.len())
                    .ok_or_else(|| Error("truncated protobuf field".into()))?;
                let payload = &bytes[cursor..end];
                cursor = end;
                if key & 7 == 2 {
                    Wire::Bytes(payload)
                } else {
                    Wire::Fixed(payload)
                }
            }
            _ => return Err(Error("unsupported protobuf wire type".into())),
        };
        fields.entry(tag).or_default().push(wire);
    }
    Ok(fields)
}

pub(super) fn number(fields: &Message, tag: u32) -> Result<u64> {
    match fields.get(&tag).and_then(|v| v.last()) {
        None => Ok(0),
        Some(Wire::Int(n)) => Ok(*n),
        _ => Err(Error(format!("pprof field {tag} has wrong wire type"))),
    }
}

pub(super) fn packed(fields: &Message, tag: u32) -> Result<Vec<u64>> {
    let mut output = vec![];
    for value in fields.get(&tag).into_iter().flatten() {
        match value {
            Wire::Int(n) => output.push(*n),
            Wire::Bytes(bytes) => {
                let mut pos = 0;
                while pos < bytes.len() {
                    output.push(varint(bytes, &mut pos)?);
                }
            }
            _ => return Err(Error("wrong repeated integer wire type".into())),
        }
    }
    Ok(output)
}
pub(super) fn children<'a>(
    fields: &Message<'a>,
    tag: u32,
) -> impl Iterator<Item = Result<Message<'a>>> {
    fields
        .get(&tag)
        .into_iter()
        .flatten()
        .map(|wire| match wire {
            Wire::Bytes(bytes) => message(bytes),
            _ => Err(Error("wrong nested message wire type".into())),
        })
}

pub(super) fn extensions(fields: &Message, known: &[u32]) -> Value {
    let mut unknown = serde_json::Map::new();
    for (tag, values) in fields {
        if !known.contains(tag) {
            unknown.insert(
                tag.to_string(),
                Value::Array(
                    values
                        .iter()
                        .map(|w| match w {
                            Wire::Int(n) => json!({"wire":0,"unsigned":n}),
                            Wire::Bytes(b) => json!({"wire":2,"bytes":b}),
                            Wire::Fixed(b) => json!({"wire":if b.len()==8 {1}else{5},"bytes":b}),
                        })
                        .collect(),
                ),
            );
        }
    }
    Value::Object(unknown)
}
