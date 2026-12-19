//! gecko's tables can arrive in any order, including samples before stacks.
//! keep only the bounded process/thread headers in memory. one private index
//! holds every table, so the number of threads does not multiply cache sizes.
use crate::{
    Error, Result,
    profile::{Bounded, Index, MAX_FIELD},
};
use serde::de::{DeserializeSeed, Deserializer, Error as _, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    cell::Cell,
    fmt,
    io::{BufReader, Read},
    path::Path,
};

pub(crate) struct Tables<'a> {
    pub area: &'a Path,
    pub profile: Value,
    index: Index<Value>,
}

impl<'a> Tables<'a> {
    pub fn read(file: impl Read, area: &'a Path) -> Result<Self> {
        let index = Index::new(Some(area))?;
        let left = Cell::new(MAX_FIELD);
        let reader = Bounded(BufReader::with_capacity(128 * 1024, file), &left);
        let mut d = serde_json::Deserializer::from_reader(reader);
        let mut parser = Parser {
            index: &index,
            left: &left,
            next: 0,
        };
        let profile = Part(&mut parser, Mode::Process)
            .deserialize(&mut d)
            .map_err(|e| Error(e.to_string()))?;
        d.end().map_err(|e| Error(e.to_string()))?;
        Ok(Self {
            area,
            profile,
            index,
        })
    }
}

struct Parser<'a> {
    index: &'a Index<Value>,
    left: &'a Cell<usize>,
    next: u64,
}
#[derive(Clone, Copy)]
enum Mode {
    Process,
    Processes,
    Threads,
    Thread,
    Field,
    Metadata,
    Rows,
}
struct Part<'a, 'b>(&'a mut Parser<'b>, Mode);
impl<'de> DeserializeSeed<'de> for Part<'_, '_> {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> std::result::Result<Value, D::Error> {
        match self.1 {
            Mode::Rows | Mode::Processes | Mode::Threads => d.deserialize_seq(self),
            Mode::Process | Mode::Thread => d.deserialize_map(self),
            Mode::Field | Mode::Metadata => d.deserialize_any(self),
        }
    }
}
impl<'de> Visitor<'de> for Part<'_, '_> {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("gecko profile field")
    }
    fn visit_bool<E>(self, v: bool) -> std::result::Result<Value, E> {
        Ok(v.into())
    }
    fn visit_unit<E>(self) -> std::result::Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_u64<E>(self, v: u64) -> std::result::Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E>(self, v: i64) -> std::result::Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E>(self, v: f64) -> std::result::Result<Value, E> {
        Ok(v.into())
    }
    fn visit_str<E>(self, v: &str) -> std::result::Result<Value, E> {
        Ok(v.into())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Value, A::Error> {
        let mut result = serde_json::Map::new();
        while let Some(k) = map.next_key::<String>()? {
            if result.contains_key(&k) {
                return Err(A::Error::custom("duplicate gecko field"));
            }
            let mode = match (self.1, k.as_str()) {
                (Mode::Process, "threads") => Some(Mode::Threads),
                (Mode::Process, "processes") => Some(Mode::Processes),
                (Mode::Process, _) => Some(Mode::Metadata),
                (Mode::Thread, "stringTable") | (Mode::Field, "data") => Some(Mode::Rows),
                (Mode::Thread, _) => Some(Mode::Field),
                _ => None,
            };
            let value = if let Some(mode) = mode {
                map.next_value_seed(Part(self.0, mode))?
            } else {
                map.next_value()?
            };
            result.insert(k, value);
        }
        if matches!(self.1, Mode::Field)
            && result.contains_key("data")
            && !result.contains_key("schema")
        {
            return Err(A::Error::custom("gecko table without a schema"));
        }
        Ok(Value::Object(result))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Value, A::Error> {
        let mode = match self.1 {
            Mode::Rows | Mode::Field | Mode::Metadata => {
                let first = self.0.next;
                let header_left = self.0.left.get();
                loop {
                    self.0.left.set(hunin_core::records::MAX_RECORD_BYTES);
                    let Some(row) = seq.next_element::<Value>()? else {
                        break;
                    };
                    self.0
                        .index
                        .insert(self.0.next, row)
                        .map_err(A::Error::custom)?;
                    self.0.next += 1;
                }
                self.0.left.set(header_left);
                return Ok(json!([first, self.0.next - first]));
            }
            Mode::Processes => Mode::Process,
            Mode::Threads => Mode::Thread,
            _ => return Err(A::Error::custom("invalid process or thread")),
        };
        let mut entries = Vec::new();
        while let Some(item) = seq.next_element_seed(Part(self.0, mode))? {
            entries.push(item);
        }
        Ok(Value::Array(entries))
    }
}

#[derive(Clone, Copy)]
pub(super) enum Rows<'a> {
    Memory(&'a [Value]),
    Disk(&'a Index<Value>, u64, usize),
}
impl<'a> Rows<'a> {
    pub fn new(value: &'a Value, tables: Option<&'a Tables<'_>>) -> Result<Self> {
        let rows = value
            .as_array()
            .ok_or_else(|| Error("missing gecko data array".into()))?;
        let Some(tables) = tables else {
            return Ok(Self::Memory(rows));
        };
        // only the parser constructs these ranges. never use a producer offset.
        let first = value[0]
            .as_u64()
            .ok_or_else(|| Error("invalid table offset".into()))?;
        let count = value[1]
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .ok_or_else(|| Error("invalid table count".into()))?;
        Ok(Self::Disk(&tables.index, first, count))
    }
    pub fn len(self) -> usize {
        match self {
            Self::Memory(rows) => rows.len(),
            Self::Disk(_, _, len) => len,
        }
    }
    pub fn get(self, index: usize) -> Result<Cow<'a, Value>> {
        if index >= self.len() {
            return Err(Error("invalid gecko table access".into()));
        }
        match self {
            Self::Memory(rows) => Ok(Cow::Borrowed(&rows[index])),
            Self::Disk(table, first, _) => table
                .get(first + index as u64)?
                .map(Cow::Owned)
                .ok_or_else(|| Error("missing gecko row".into())),
        }
    }
}
