//! Read declarations printed by the JDK's jfr metadata command. Native
//! annotations describe field definitions, never an event count or sample.
use crate::Rows;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

pub fn metadata(bytes: &[u8]) -> Result<Vec<Value>> {
    let mut rows = Rows::default();
    let mut annotations = Vec::new();
    let mut lines = std::str::from_utf8(bytes)?.lines().enumerate();
    while let Some((number, line)) = lines.next() {
        if line.is_empty() {
            continue;
        }
        if line.starts_with('@') {
            ensure!(annotations.len() < 1024, "too many JFR annotations");
            annotations.push(line);
            continue;
        }
        let header = line
            .strip_prefix("class ")
            .and_then(|s| s.strip_suffix(" {"))
            .with_context(|| format!("expected JFR declaration at line {}", number + 1))?;
        let (class, base) = match header.split_once(" extends ") {
            Some((class, base)) => (class, Some(base)),
            None => (header, None),
        };
        ensure!(
            !class.is_empty() && !class.contains(char::is_whitespace),
            "invalid JFR class"
        );
        let mut name = None;
        for annotation in &annotations {
            if let Some(value) = annotation.strip_prefix("@Name(") {
                ensure!(name.is_none(), "ambiguous JFR name");
                let input = value.strip_suffix(')').context("invalid JFR name")?;
                name = Some(serde_json::from_str::<String>(input)?);
            }
        }
        let event = base == Some("jdk.jfr.Event");
        let mut fields = Vec::new();
        let mut attributes = Vec::new();
        loop {
            let (_, line) = lines.next().context("incomplete JFR declaration")?;
            if line == "}" {
                ensure!(attributes.is_empty(), "missing JFR field");
                break;
            }
            if line.is_empty() {
                continue;
            }
            let line = line
                .strip_prefix("  ")
                .context("invalid JFR field indentation")?;
            if line.starts_with('@') {
                ensure!(attributes.len() < 1024, "too many JFR field annotations");
                attributes.push(line);
                continue;
            }
            let (ty, field) = line
                .strip_suffix(';')
                .and_then(|s| s.split_once(' '))
                .context("invalid JFR field")?;
            ensure!(
                !ty.is_empty() && !field.is_empty() && !field.contains(char::is_whitespace),
                "invalid JFR field name"
            );
            ensure!(fields.len() < 4096, "too many JFR fields");
            fields.push(json!({"name":field,"native_type":ty,"annotations":attributes}));
            attributes.clear();
        }
        rows.push(json!({
            "kind":"jfr.definition", "name":name.as_deref().unwrap_or(class),
            "native_class":class, "extends":base, "is_event":event,
            "annotations":annotations, "native_fields":fields, "line":number+1,
        }))?;
        annotations.clear();
    }
    ensure!(
        !rows.rows.is_empty() && annotations.is_empty(),
        "empty or truncated JFR metadata"
    );
    Ok(rows.rows)
}

#[test]
fn declarations_retain_native_annotations_and_reject_incomplete_input() {
    let raw = b"@Name(\"example.Wait\")\nclass Wait extends jdk.jfr.Event {\n  @Timespan(\"TICKS\")\n  long duration;\n}\n";
    let rows = metadata(raw).unwrap();
    assert_eq!(rows[0]["name"], "example.Wait");
    assert_eq!(rows[0]["is_event"], true);
    assert_eq!(
        rows[0]["native_fields"][0]["annotations"][0],
        "@Timespan(\"TICKS\")"
    );
    assert!(metadata(&raw[..raw.len() - 2]).is_err());
    assert!(metadata(b"class Type {\n}\n@Name(\"Incomplete\")").is_err());
    assert!(metadata(b"class Type {\n  long start time;\n}\n").is_err());
    assert!(metadata(b"@Name(\"a\")\n@Name(\"b\")\nclass Type {\n}\n").is_err());
}
