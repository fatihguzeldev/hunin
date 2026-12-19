//! llvm can place an array before the fields that interpret its tuples.
//! remember the array's position and replay it after validating its header.
use crate::process::{Error, Result};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Seek},
};

const FIELD: u64 = 4 * 1024 * 1024;

pub(super) struct Reader<R> {
    input: BufReader<R>,
    position: u64,
}
pub(super) struct Object {
    pub header: Value,
    arrays: BTreeMap<String, u64>,
}

impl<R: Read + Seek> Reader<R> {
    pub fn new(input: R) -> Self {
        Self {
            input: BufReader::with_capacity(128 * 1024, input),
            position: 0,
        }
    }
    fn seek(&mut self, pos: u64) -> Result<()> {
        let delta = i64::try_from(pos.abs_diff(self.position))
            .map_err(|_| Error::invalid("coverage offset overflow"))?;
        self.input
            .seek_relative(if pos < self.position { -delta } else { delta })?;
        self.position = pos;
        Ok(())
    }
    fn peek(&mut self) -> Result<Option<u8>> {
        loop {
            let ch = self.input.fill_buf()?.first().copied();
            if !matches!(ch, Some(b' ' | b'\t' | b'\r' | b'\n')) {
                return Ok(ch);
            }
            self.input.consume(1);
            self.position += 1;
        }
    }
    fn expect(&mut self, ch: u8) -> Result<()> {
        if self.peek()? != Some(ch) {
            return Err(Error::invalid("invalid coverage json separator"));
        }
        self.input.consume(1);
        self.position += 1;
        Ok(())
    }
    pub fn end(&mut self) -> Result<()> {
        if self.peek()?.is_some() {
            return Err(Error::invalid("trailing coverage data"));
        }
        Ok(())
    }
    fn read<T: DeserializeOwned>(&mut self, limit: u64) -> Result<T> {
        let mut input = self.input.by_ref().take(limit);
        let mut values = serde_json::Deserializer::from_reader(&mut input).into_iter::<T>();
        let value = values
            .next()
            .ok_or_else(|| Error::invalid("missing coverage value"))?
            .map_err(|e| Error::invalid(format!("invalid or oversized coverage field: {e}")))?;
        let used = values.byte_offset() as u64;
        let consumed = limit - input.limit();
        self.position += consumed;
        // a number may have consumed one byte of lookahead.
        if consumed != used {
            self.seek(self.position - consumed + used)?;
        }
        Ok(value)
    }
    pub fn value(&mut self) -> Result<Value> {
        self.read(FIELD)
    }

    pub fn object(&mut self, lists: &[&str]) -> Result<Object> {
        self.expect(b'{')?;
        let mut header = Map::new();
        let mut arrays = BTreeMap::new();
        let mut remaining = FIELD;
        while self.peek()? != Some(b'}') {
            if !header.is_empty() || !arrays.is_empty() {
                self.expect(b',')?;
            }
            let key: String = self.read(remaining)?;
            self.expect(b':')?;
            if header.contains_key(&key) || arrays.contains_key(&key) {
                return Err(Error::invalid("duplicate coverage field"));
            }
            remaining = remaining
                .checked_sub(key.len() as u64 + 64)
                .ok_or_else(|| Error::invalid("coverage header too large"))?;
            if lists.contains(&key.as_str()) {
                if self.peek()? != Some(b'[') {
                    return Err(Error::invalid("expected coverage array"));
                }
                arrays.insert(key, self.position);
                self.read::<IgnoredAny>(u64::MAX)?;
            } else {
                let start = self.position;
                header.insert(key, self.read(remaining)?);
                remaining -= self.position - start;
            }
        }
        self.expect(b'}')?;
        Ok(Object {
            header: Value::Object(header),
            arrays,
        })
    }

    pub fn rows(
        &mut self,
        parent: &Object,
        key: &str,
        required: bool,
        mut row: impl FnMut(usize, &mut Self) -> Result<()>,
    ) -> Result<()> {
        let Some(offset) = parent.arrays.get(key) else {
            return if required {
                Err(Error::invalid(format!("missing coverage array {key}")))
            } else {
                Ok(())
            };
        };
        let end = self.position;
        self.seek(*offset)?;
        self.expect(b'[')?;
        let mut index = 0;
        while self.peek()? != Some(b']') {
            if index > 0 {
                self.expect(b',')?;
            }
            row(index, self)?;
            index += 1;
        }
        self.expect(b']')?;
        self.seek(end)
    }
}
