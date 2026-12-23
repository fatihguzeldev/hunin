//! A configuration describes requested event settings. It does not establish
//! that a VM registered the event or emitted an observation.
use anyhow::{Context, Result, ensure};
use roxmltree::{Document, ParsingOptions};
use serde_json::{Value, json};

pub fn configuration(bytes: &[u8]) -> Result<Vec<Value>> {
    let doc = Document::parse_with_options(
        std::str::from_utf8(bytes)?,
        ParsingOptions {
            nodes_limit: 200_000,
            ..Default::default()
        },
    )?;
    let root = doc.root_element();
    ensure!(
        root.has_tag_name("configuration") && root.attribute("version") == Some("2.0"),
        "expected JFR configuration version 2.0"
    );
    let mut rows = vec![
        json!({"kind":"jfr.configuration","name":root.attribute("label"),
        "provider":root.attribute("provider"),"description":root.attribute("description"),"version":root.attribute("version")}),
    ];
    let mut seen = std::collections::BTreeSet::new();
    for event in root.children().filter(|n| n.has_tag_name("event")) {
        let name = event.attribute("name").context("unnamed JFR event")?;
        ensure!(
            !name.is_empty() && seen.insert(name),
            "empty or repeated JFR event"
        );
        let mut settings = serde_json::Map::new();
        for setting in event.children().filter(|v| v.has_tag_name("setting")) {
            let key = setting.attribute("name").context("unnamed JFR setting")?;
            let field = json!({"value":setting.text(),"control":setting.attribute("control")});
            ensure!(
                !key.is_empty() && settings.insert(key.into(), field).is_none(),
                "empty or repeated JFR setting"
            );
        }
        rows.push(json!({"kind":"jfr.event_setting","name":name,"settings":settings}));
    }
    ensure!(rows.len() > 1, "no event settings");
    Ok(rows)
}
#[test]
fn settings_preserve_unknown_fields_and_control_names() {
    let xml=br#"<configuration version="2.0"><event name="custom.Work"><setting name="rate" control="on">10 ms</setting></event></configuration>"#;
    assert_eq!(
        configuration(xml).unwrap()[1]["settings"]["rate"],
        json!({"control":"on","value":"10 ms"})
    );
    assert!(configuration(b"<configuration version='3.0'/>").is_err());
}
