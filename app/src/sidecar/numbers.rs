//! Keep record values exact across JSON clients with only binary64 numbers.
use super::Result;
use serde_json::{Value, json};

const MAX: u64 = (1 << 53) - 1;

fn unsafe_integer(v: &Value) -> bool {
    v.as_u64().is_some_and(|x| x > MAX) || v.as_i64().is_some_and(|x| x.unsigned_abs() > MAX)
}

fn walk(
    v: &mut Value,
    path: &mut Vec<Value>,
    numbers: &mut Vec<Value>,
    encode: bool,
    domain: bool,
) -> Result<()> {
    match v {
        Value::Object(map) => {
            for (k, x) in map {
                let opaque = domain
                    || matches!(
                        k.as_str(),
                        "payload"
                            | "attributes"
                            | "where"
                            | "filter"
                            | "expected"
                            | "metadata"
                            | "schemas"
                            | "output"
                            | "conditions"
                            | "identity"
                            | "value"
                    );
                if !opaque
                    && matches!(
                        k.as_str(),
                        "view"
                            | "cutoff"
                            | "revision"
                            | "observed_revision"
                            | "ticks_per_second"
                            | "uncertainty"
                            | "start"
                            | "end"
                    )
                {
                    if encode && (x.is_i64() || x.is_u64()) {
                        *x = json!(x.to_string());
                        continue;
                    }
                    if !encode
                        && let Some(s) = x.as_str()
                        && (s.as_bytes().first().is_some_and(u8::is_ascii_digit)
                            || s.starts_with('-'))
                    {
                        let n = if matches!(k.as_str(), "start" | "end") {
                            json!(s.parse::<i64>()?)
                        } else {
                            json!(s.parse::<u64>()?)
                        };
                        if n.to_string() != s {
                            return Err("non-canonical decimal".into());
                        }
                        *x = n;
                        continue;
                    }
                }
                path.push(json!(k));
                walk(x, path, numbers, encode, opaque)?;
                path.pop();
            }
        }
        Value::Array(a) => {
            for (i, x) in a.iter_mut().enumerate() {
                path.push(json!(i));
                walk(x, path, numbers, encode, domain)?;
                path.pop();
            }
        }
        _ if unsafe_integer(v)
            || (encode && v.is_f64() && v.as_f64().is_some_and(|n| n.fract() == 0.)) =>
        {
            if !encode {
                return Err("unsafe bare integer".into());
            }
            let kind = if v.is_f64() {
                "float"
            } else if v.is_u64() {
                "unsigned"
            } else {
                "signed"
            };
            let s = v.to_string();
            numbers.push(json!({"path":path,"value":s,"kind":kind}));
            *v = json!(s);
        }
        _ => {}
    }
    Ok(())
}

pub fn decode(v: &mut Value) -> Result<()> {
    let tags = v
        .as_object_mut()
        .ok_or("object arguments required")?
        .remove("numbers")
        .unwrap_or(json!([]));
    walk(v, &mut vec![], &mut vec![], false, false)?;
    for tag in tags.as_array().ok_or("invalid numbers")? {
        let mut slot = &mut *v;
        let path = tag["path"].as_array().ok_or("invalid number path")?;
        if path.is_empty() || tag.as_object().is_none_or(|o| o.len() != 3) {
            return Err("invalid number".into());
        }
        for k in path {
            slot = match k.as_str() {
                Some(s) => slot.get_mut(s),
                None => slot.get_mut(usize::try_from(k.as_u64().ok_or("invalid index")?)?),
            }
            .ok_or("number path unavailable")?;
        }
        let s = tag["value"].as_str().ok_or("number text")?;
        if slot.as_str() != Some(s) {
            return Err("invalid or duplicate number placeholder".into());
        }
        let n = match tag["kind"].as_str() {
            Some("signed") => json!(s.parse::<i64>()?),
            Some("unsigned") => json!(s.parse::<u64>()?),
            Some("float") => {
                let f = s.parse::<f64>()?;
                if !f.is_finite() || f.fract() != 0. {
                    return Err("expected finite integral decimal".into());
                }
                json!(f)
            }
            _ => return Err("unknown number kind".into()),
        };
        if (!n.is_f64() && !unsafe_integer(&n)) || n.to_string() != s {
            return Err("non-canonical number".into());
        }
        *slot = n;
    }
    Ok(())
}

pub fn encode(v: &mut Value) -> Result<()> {
    let mut tags = vec![];
    walk(v, &mut vec![], &mut tags, true, false)?;
    if !tags.is_empty() {
        v["numbers"] = json!(tags);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_number_roundtrip() {
        let mut v =
            json!({"view":17,"payload":{"start":"0001","view":2,"x":[u64::MAX,i64::MIN,2.0,null]}});
        let initial = v.clone();
        encode(&mut v).unwrap();
        assert_eq!(v["numbers"].as_array().unwrap().len(), 3);
        assert_eq!(v["payload"]["view"], 2);
        assert_eq!(v["view"], "17");
        let mut bad = v.clone();
        let dup = bad["numbers"][0].clone();
        bad["numbers"].as_array_mut().unwrap().push(dup);
        assert!(decode(&mut bad).is_err());
        decode(&mut v).unwrap();
        assert_eq!(v, initial);
        assert!(decode(&mut json!({"x":u64::MAX})).is_err());
    }
}
