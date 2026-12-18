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

pub(super) fn aggregate(method: &str, mut values: Vec<Value>, signed: bool) -> Result<Value> {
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
}
