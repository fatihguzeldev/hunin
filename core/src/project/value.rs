//! stable, bounded json for persisted values and replay comparisons.
use serde::Serialize;
use serde_json::Value;

use super::{Error, Result};

pub const MAX_VALUE_BYTES: usize = 1024 * 1024;

pub(crate) fn encode_bounded(value: &impl Serialize) -> Result<String> {
    let first = bounded_json(value)?;
    let mut value: Value = serde_json::from_slice(&first)?;
    value.sort_all_objects();
    let bytes = bounded_json(&value)?;
    String::from_utf8(bytes)
        .map_err(|_| Error::Invalid("json serializer returned invalid utf8".into()))
}

fn bounded_json(value: &impl Serialize) -> Result<Vec<u8>> {
    struct Buffer {
        bytes: Vec<u8>,
        exceeded: bool,
        depth: usize,
        in_string: bool,
        escape: bool,
    }
    impl std::io::Write for Buffer {
        fn write(&mut self, input: &[u8]) -> std::io::Result<usize> {
            if input.len() > MAX_VALUE_BYTES.saturating_sub(self.bytes.len()) {
                self.exceeded = true;
                return Err(std::io::Error::other("structured value exceeds limit"));
            }
            for &byte in input {
                if self.in_string {
                    if self.escape {
                        self.escape = false;
                    } else if byte == b'\\' {
                        self.escape = true;
                    } else if byte == b'"' {
                        self.in_string = false;
                    }
                } else {
                    match byte {
                        b'"' => self.in_string = true,
                        b'[' | b'{' => {
                            self.depth += 1;
                            if self.depth > 120 {
                                self.exceeded = true;
                                return Err(std::io::Error::other(
                                    "structured value nesting exceeds limit",
                                ));
                            }
                        }
                        b']' | b'}' => self.depth = self.depth.saturating_sub(1),
                        _ => {}
                    }
                }
            }
            self.bytes.extend_from_slice(input);
            Ok(input.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut buffer = Buffer {
        bytes: Vec::new(),
        exceeded: false,
        depth: 0,
        in_string: false,
        escape: false,
    };
    if let Err(error) = serde_json::to_writer(&mut buffer, value) {
        return if buffer.exceeded {
            Err(Error::Limit(
                "structured value exceeds 1 mib or 120 nesting levels".into(),
            ))
        } else {
            Err(error.into())
        };
    }
    Ok(buffer.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_order_includes_objects_in_arrays_and_preserves_signed_zero() {
        #[derive(Serialize)]
        struct Item {
            z: f64,
            a: u64,
        }
        let items = [
            Item {
                z: -0.0,
                a: u64::MAX,
            },
            Item { z: 0.0, a: 1 },
        ];
        assert_eq!(
            encode_bounded(&items).unwrap(),
            r#"[{"a":18446744073709551615,"z":-0.0},{"a":1,"z":0.0}]"#
        );
    }

    #[test]
    fn byte_and_nesting_limits_count_encoded_structure_only() {
        let limit = "a".repeat(MAX_VALUE_BYTES - 2);
        assert_eq!(encode_bounded(&limit).unwrap().len(), MAX_VALUE_BYTES);
        assert!(matches!(
            encode_bounded(&format!("{limit}a")),
            Err(Error::Limit(_))
        ));

        let mut nested = json!(r#"\"[[[{{{"#);
        for _ in 0..120 {
            nested = Value::Array(vec![nested]);
        }
        assert_eq!(
            serde_json::from_str::<Value>(&encode_bounded(&nested).unwrap()).unwrap(),
            nested
        );
        assert!(matches!(encode_bounded(&[nested]), Err(Error::Limit(_))));
    }
}
