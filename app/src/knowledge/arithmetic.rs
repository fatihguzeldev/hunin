use hunin_core::project::{Error, Result};
use serde_json::{Value, json};

fn overflow() -> Error {
    Error::Invalid("unrepresentable calculation result".into())
}

fn integer(v: &Value) -> Option<i128> {
    v.as_i64()
        .map(i128::from)
        .or_else(|| v.as_u64().map(i128::from))
}

pub(super) fn decimal(v: &Value) -> Result<f64> {
    let n = v.as_f64().ok_or_else(overflow)?;
    if !n.is_finite() || integer(v).is_some_and(|i| n as i128 != i) {
        return Err(overflow());
    }
    Ok(n)
}

pub(super) fn divide(a: f64, b: f64) -> Result<Value> {
    if b == 0.0 {
        return Ok(Value::Null);
    }
    let r = a / b;
    if !r.is_finite() {
        return Err(overflow());
    }
    Ok(json!(r))
}

fn aggregate(method: &str, mut values: Vec<Value>, signed: bool) -> Result<Value> {
    if values.is_empty() {
        return Ok(Value::Null);
    }
    if method == "value" {
        return Ok(if values.len() == 1 {
            values.pop().unwrap()
        } else {
            Value::Null
        });
    }
    let decimal_input = values.iter().any(Value::is_f64);
    if method == "p95" {
        let index = (values.len() * 95).div_ceil(100) - 1;
        if decimal_input {
            // keep input order for numerically equal integers and floats.
            for v in &values {
                decimal(v)?;
            }
            values.sort_by(|x, y| x.as_f64().unwrap().total_cmp(&y.as_f64().unwrap()));
        } else {
            if values.iter().any(|v| integer(v).is_none()) {
                return Err(overflow());
            }
            values.select_nth_unstable_by_key(index, integer);
        }
        return Ok(values[index].take());
    }
    let count = values.len();
    let sum = if decimal_input {
        let mut n = 0.0;
        for v in &values {
            n += decimal(v)?;
            if !n.is_finite() {
                return Err(overflow());
            }
        }
        json!(n)
    } else {
        let mut n = 0i128;
        for v in &values {
            n += integer(v).ok_or_else(overflow)?;
            if (signed && i64::try_from(n).is_err()) || (!signed && u64::try_from(n).is_err()) {
                return Err(overflow());
            }
        }
        json!(n)
    };
    match method {
        "sum" => Ok(sum),
        "mean" => divide(decimal(&sum)?, count as f64),
        _ => Err(Error::Invalid("unsupported calculation".into())),
    }
}

/// sum as both integer and decimal until the input type is known. a late
/// decimal must preserve the original order and exact conversion checks.
#[derive(Default)]
pub(super) struct Reduction {
    pub len: usize,
    pub non_unsigned: bool,
    mixed: bool,
    inexact: bool,
    signed_overflow: bool,
    unsigned_overflow: bool,
    sum: i128,
    float: f64,
    first: Value,
    small: Vec<Value>,
    sorted: Option<crate::scratch::Scratch>,
}
impl Reduction {
    pub fn push(
        &mut self,
        project: &hunin_core::project::Project,
        method: &str,
        value: Value,
    ) -> Result<()> {
        self.len += 1;
        self.non_unsigned |= !value.is_u64();
        if method == "value" {
            if self.len == 1 {
                self.first = value;
            }
            return Ok(());
        }
        self.mixed |= value.is_f64();
        let n = decimal(&value);
        self.inexact |= n.is_err();
        self.float += n.unwrap_or_default();
        if let Some(i) = integer(&value) {
            self.sum = self.sum.checked_add(i).ok_or_else(overflow)?;
            self.signed_overflow |= i64::try_from(self.sum).is_err();
            self.unsigned_overflow |= u64::try_from(self.sum).is_err();
        } else if !value.is_f64() {
            self.inexact = true;
        }
        if method != "p95" {
            return Ok(());
        }
        if self.len <= 4096 {
            self.small.push(value);
            return Ok(());
        }
        if self.sorted.is_none() {
            let scratch = crate::scratch::Scratch::open(project)?;
            scratch.db.execute_batch("create table ranks(f blob,i blob,seq integer,v text,primary key(f,i,seq)) without rowid")?;
            for (seq, n) in self.small.drain(..).enumerate() {
                Self::insert(&scratch, seq, &n)?;
            }
            self.sorted = Some(scratch);
        }
        Self::insert(self.sorted.as_ref().unwrap(), self.len - 1, &value)
    }
    fn insert(s: &crate::scratch::Scratch, seq: usize, v: &Value) -> Result<()> {
        // order by total_cmp first and disambiguate integers beyond 2^53.
        // an exactly equal integer and decimal retain their input order.
        let n = v.as_f64().ok_or_else(overflow)?;
        let bits = n.to_bits();
        let key = if n.is_sign_negative() {
            !bits
        } else {
            bits ^ (1 << 63)
        };
        let exact = integer(v).unwrap_or(n as i128) ^ i128::MIN;
        s.db.prepare_cached("insert into ranks values(?,?,?,?)")?
            .execute(rusqlite::params![
                key.to_be_bytes(),
                exact.to_be_bytes(),
                seq,
                v.to_string()
            ])?;
        Ok(())
    }
    pub fn finish(self, method: &str, signed: bool) -> Result<Value> {
        if self.len == 0 {
            return Ok(Value::Null);
        }
        if method == "value" {
            return Ok(if self.len == 1 {
                self.first
            } else {
                Value::Null
            });
        }
        if self.mixed && self.inexact {
            return Err(overflow());
        }
        if method == "p95" {
            let Some(s) = self.sorted else {
                return aggregate(method, self.small, signed);
            };
            let offset = self.len.checked_mul(95).ok_or_else(overflow)?.div_ceil(100) - 1;
            let encoded: String = s.db.query_row(
                "select v from ranks order by f,i,seq limit 1 offset ?",
                [offset],
                |r| r.get(0),
            )?;
            return Ok(serde_json::from_str(&encoded)?);
        }
        let sum = if self.mixed {
            if !self.float.is_finite() {
                return Err(overflow());
            }
            json!(self.float)
        } else {
            if (signed && self.signed_overflow) || (!signed && self.unsigned_overflow) {
                return Err(overflow());
            }
            json!(self.sum)
        };
        match method {
            "sum" => Ok(sum),
            "mean" => divide(decimal(&sum)?, self.len as f64),
            _ => Err(Error::Invalid("unsupported calculation".into())),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn p95_uses_nearest_rank_and_keeps_the_selected_number_exact() {
        let p95 = |values| aggregate("p95", values, true);
        assert_eq!(p95(vec![]).unwrap(), Value::Null);
        for (size, expected) in [(19, 19), (20, 19), (21, 20)] {
            let values = (1..=size).rev().map(|n| json!(n)).collect();
            assert_eq!(p95(values).unwrap(), expected);
        }
        let mut extremes = vec![json!(i64::MIN); 18];
        extremes.extend([json!(u64::MAX), json!(u64::MAX - 1)]);
        assert_eq!(p95(extremes).unwrap(), u64::MAX - 1);
        assert!(p95(vec![json!(u64::MAX), json!(0.5)]).is_err());
        assert!(p95(vec![Value::Null]).is_err());
        assert!(p95(vec![json!(1), json!(1.0)]).unwrap().is_f64());
    }

    #[test]
    fn preserve_exact_values_and_refuse_lossy_arithmetic() {
        assert_eq!(
            aggregate("sum", vec![json!(u64::MAX)], false).unwrap(),
            u64::MAX
        );
        assert!(aggregate("sum", vec![json!(u64::MAX), json!(1)], false).is_err());
        assert!(aggregate("sum", vec![json!(i64::MIN), json!(-1)], true).is_err());
        assert!(aggregate("mean", vec![json!(u64::MAX)], false).is_err());
        assert!(aggregate("sum", vec![json!(f64::MAX), json!(f64::MAX)], false).is_err());
        assert!(divide(f64::MAX, 0.5).is_err());
        assert_eq!(divide(5., 0.).unwrap(), Value::Null);
        assert_eq!(divide(0., 5.).unwrap(), 0.);
    }

    #[test]
    fn disk_quantile_keeps_integer_precision_and_equal_input_order() {
        let tmp = tempfile::tempdir().unwrap();
        let p = hunin_core::project::Project::create(tmp.path(), "math").unwrap();
        for values in [
            (0..5000)
                .rev()
                .map(|n| json!(u64::MAX - n as u64))
                .collect::<Vec<_>>(),
            (0..5000)
                .map(|i| if i % 2 == 0 { json!(1) } else { json!(1.0) })
                .collect(),
        ] {
            for method in ["p95", "sum", "mean"] {
                let mut a = Reduction::default();
                for v in &values {
                    a.push(&p, method, v.clone()).unwrap();
                }
                let expect = aggregate(method, values.clone(), false);
                let actual = a.finish(method, false);
                assert_eq!(actual.is_err(), expect.is_err());
                if let Ok(n) = expect {
                    assert_eq!(actual.unwrap().to_string(), n.to_string());
                }
            }
        }
    }
}
