//! Read the data shapes emitted by Python 3 cProfile.dump_stats. Do not
//! invoke Python, interpret code objects or load an arbitrary marshal graph.
use super::Rows;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Function<'a> {
    file: &'a str,
    line: u64,
    name: &'a str,
}
impl Function<'_> {
    fn location(self) -> Value {
        json!({"file":self.file,"line":self.line,"name":self.name})
    }
}

#[derive(Clone, Copy)]
enum Ref<'a> {
    Count(u64),
    Time(f64),
    Text(&'a str),
    Function(Function<'a>),
    Unavailable,
}
struct Stats<'a> {
    data: &'a [u8],
    refs: Vec<Ref<'a>>,
    text_budget: usize,
}

impl<'a> Stats<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let (value, rest) = self
            .data
            .split_at_checked(len)
            .context("short cProfile data")?;
        self.data = rest;
        Ok(value)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn unsigned(&mut self) -> Result<u32> {
        let n = i32::from_le_bytes(self.take(4)?.try_into()?);
        n.try_into().context("negative cProfile count or length")
    }
    fn tag(&mut self) -> Result<(u8, Option<usize>)> {
        let raw = self.byte()?;
        let index = if raw & 128 != 0 {
            ensure!(self.refs.len() < 1_000_000, "cProfile reference limit");
            let index = self.refs.len();
            self.refs.push(Ref::Unavailable);
            Some(index)
        } else {
            None
        };
        Ok((raw & 127, index))
    }
    fn remember(&mut self, index: Option<usize>, value: Ref<'a>) {
        if let Some(index) = index {
            self.refs[index] = value;
        }
    }
    fn reference(&mut self) -> Result<Ref<'a>> {
        let i = self.unsigned()? as usize;
        self.refs
            .get(i)
            .copied()
            .context("unknown cProfile reference")
    }
    fn dictionary(&mut self) -> Result<()> {
        ensure!(self.tag()?.0 == b'{', "expected cProfile dictionary");
        Ok(())
    }
    fn more(&mut self) -> Result<bool> {
        if self.data.first() == Some(&b'0') {
            self.byte()?;
            return Ok(false);
        }
        Ok(true)
    }
    fn tuple(&mut self, tag: u8, len: u32) -> Result<()> {
        let size = match tag {
            b')' => self.byte()? as u32,
            b'(' => self.unsigned()?,
            _ => bail!("expected cProfile tuple"),
        };
        ensure!(size == len, "wrong cProfile tuple size");
        Ok(())
    }
    fn count(&mut self) -> Result<u64> {
        let (tag, index) = self.tag()?;
        let value = match tag {
            b'i' => self.unsigned()? as u64,
            b'l' => {
                let len = self.unsigned()?;
                ensure!(len <= 5, "cProfile count overflow");
                let mut n = 0u128;
                for i in 0..len {
                    let digit = u16::from_le_bytes(self.take(2)?.try_into()?);
                    ensure!(
                        digit < 32768 && (i + 1 < len || digit > 0),
                        "invalid cProfile integer"
                    );
                    n |= (digit as u128) << (15 * i);
                }
                n.try_into().context("cProfile count overflow")?
            }
            b'r' if index.is_none() => match self.reference()? {
                Ref::Count(n) => n,
                _ => bail!("invalid cProfile count reference"),
            },
            _ => bail!("expected cProfile count"),
        };
        self.remember(index, Ref::Count(value));
        Ok(value)
    }
    fn time(&mut self) -> Result<f64> {
        let (tag, index) = self.tag()?;
        let value = match tag {
            b'g' => f64::from_le_bytes(self.take(8)?.try_into()?),
            b'r' if index.is_none() => match self.reference()? {
                Ref::Time(n) => n,
                _ => bail!("invalid cProfile time reference"),
            },
            _ => bail!("expected cProfile time"),
        };
        ensure!(value.is_finite(), "nonfinite cProfile time");
        self.remember(index, Ref::Time(value));
        Ok(value)
    }
    fn text(&mut self) -> Result<&'a str> {
        let (tag, index) = self.tag()?;
        let value = match tag {
            b'u' | b't' | b'a' | b'A' | b'z' | b'Z' => {
                let len = if matches!(tag, b'z' | b'Z') {
                    self.byte()? as usize
                } else {
                    self.unsigned()? as usize
                };
                ensure!(len <= 65536, "cProfile string limit");
                let bytes = self.take(len)?;
                ensure!(
                    matches!(tag, b'u' | b't') || bytes.is_ascii(),
                    "invalid cProfile ASCII"
                );
                std::str::from_utf8(bytes)?
            }
            b'r' if index.is_none() => match self.reference()? {
                Ref::Text(s) => s,
                _ => bail!("invalid cProfile name reference"),
            },
            _ => bail!("expected cProfile name"),
        };
        self.remember(index, Ref::Text(value));
        Ok(value)
    }
    fn function(&mut self) -> Result<Function<'a>> {
        let (tag, index) = self.tag()?;
        let function = if tag == b'r' && index.is_none() {
            let Ref::Function(f) = self.reference()? else {
                bail!("invalid cProfile function reference")
            };
            f
        } else {
            self.tuple(tag, 3)?;
            Function {
                file: self.text()?,
                line: self.count()?,
                name: self.text()?,
            }
        };
        self.text_budget = self
            .text_budget
            .checked_sub(function.file.len() + function.name.len())
            .context("expanded cProfile names exceed limit")?;
        self.remember(index, Ref::Function(function));
        Ok(function)
    }
    fn row(&mut self, function: Function<'a>, caller: Option<Function<'a>>) -> Result<Value> {
        let tag = self.tag()?.0;
        self.tuple(tag, if caller.is_some() { 4 } else { 5 })?;
        // cProfile writes (cc, nc) in the totals and (nc, cc) in callers.
        let (first, second) = (self.count()?, self.count()?);
        let (primitive, calls) = if caller.is_some() {
            (second, first)
        } else {
            (first, second)
        };
        ensure!(primitive <= calls, "primitive calls exceed total calls");
        let (direct, inclusive) = (self.time()?, self.time()?);
        let mut row = json!({"kind":"cprofile.function","name":function.name,"function":function.location(),
            "scope":"function aggregate","value":calls,"unit":"calls","primitive_calls":primitive,
            "self_seconds":direct,"inclusive_seconds":inclusive,
            "units":{"primitive_calls":"calls","self_seconds":"s","inclusive_seconds":"s"},
            "fields":{"inclusive_seconds":{"unit":"s","additive":false,"meaning":"includes callees and may overlap other entries"}},
            "resolution":"aggregate without worker, order or timestamps"});
        if direct < 0.0 || inclusive < 0.0 {
            row["timing_warning"] = json!("negative time reported by the profiler");
        }
        if let Some(caller) = caller {
            row["fields"]["primitive_calls"] = json!({"unit":"calls","additive":false,"meaning":"nonrecursive with respect to this caller edge"});
            row["kind"] = json!("cprofile.caller");
            row["scope"] = json!("caller aggregate");
            row["caller"] = caller.location();
            row["links"] = json!([{"type":"calls","authority":"cprofile.caller","from":caller.location(),"to":function.location(),"count":calls}]);
        }
        Ok(row)
    }
}

pub fn cprofile(bytes: &[u8]) -> Result<Vec<Value>> {
    let mut input = Stats {
        data: bytes,
        refs: Vec::new(),
        text_budget: 32 << 20,
    };
    input.dictionary()?;
    let mut functions = BTreeSet::new();
    let mut rows = Rows::default();
    while input.more()? {
        let function = input.function()?;
        ensure!(functions.insert(function), "duplicate cProfile function");
        rows.push(input.row(function, None)?)?;
        input.dictionary()?;
        let mut callers = BTreeSet::new();
        while input.more()? {
            let caller = input.function()?;
            ensure!(callers.insert(caller), "duplicate cProfile caller");
            rows.push(input.row(function, Some(caller))?)?;
        }
    }
    ensure!(
        input.data.is_empty() && !functions.is_empty(),
        "empty cProfile or trailing bytes"
    );
    Ok(rows.rows)
}
