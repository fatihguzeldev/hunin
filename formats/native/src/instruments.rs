//! Read one exported table per document, preserving the original schema and
//! the distinction between weighted samples and measured intervals.
use anyhow::{Context, Result, ensure};
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

type Element<'a> = Node<'a, 'a>;
struct Table<'a> {
    ids: BTreeMap<&'a str, Element<'a>>,
    remaining: usize,
}

impl<'a> Table<'a> {
    fn resolve(&mut self, n: Element<'a>) -> Result<Element<'a>> {
        let v = if let Some(reference) = n.attribute("ref") {
            let value = *self
                .ids
                .get(reference)
                .context("unknown Instruments reference")?;
            ensure!(
                value.tag_name() == n.tag_name()
                    && value.attribute("ref").is_none()
                    && !n.has_children(),
                "invalid Instruments reference"
            );
            value
        } else {
            n
        };
        self.remaining = self
            .remaining
            .checked_sub(
                128 + v.attributes().map(|a| a.value().len()).sum::<usize>()
                    + v.text().map_or(0, str::len),
            )
            .context("Instruments expansion limit")?;
        Ok(v)
    }
    fn child(&mut self, n: Element<'a>, tag: &str) -> Result<Option<Element<'a>>> {
        n.children()
            .find(|c| c.has_tag_name(tag))
            .map(|c| self.resolve(c))
            .transpose()
    }
    fn stack(&mut self, n: Element<'a>) -> Result<Value> {
        let mut frames = vec![];
        for f in n.children().filter(|v| v.has_tag_name("frame")) {
            let f = self.resolve(f)?;
            let binary = self.child(f, "binary")?;
            let mut frame = json!({"name":f.attribute("name").or_else(||f.attribute("addr")),"address":f.attribute("addr")});
            if let Some(b) = binary {
                frame["image"] = json!(b.attribute("name"));
                frame["build_id"] = json!(b.attribute("UUID"));
                frame["path"] = json!(b.attribute("path"));
                frame["load_address"] = json!(b.attribute("load-addr"));
                frame["arch"] = json!(b.attribute("arch"));
            }
            ensure!(frames.len() < 4096, "stack depth limit");
            frames.push(frame);
        }
        frames.reverse();
        Ok(Value::Array(frames))
    }
    fn cell(&mut self, n: Element<'a>, depth: usize) -> Result<Value> {
        ensure!(depth <= 12, "unexpected nested Instruments value");
        let n = self.resolve(n)?;
        let mut out =
            json!({"type":n.tag_name().name(),"text":n.text(),"formatted":n.attribute("fmt")});
        if let Some(id) = n.attribute("id") {
            out["id"] = json!(id);
        }
        for a in n.attributes().filter(|a| !matches!(a.name(), "id" | "fmt")) {
            out["attributes"][a.name()] = json!(a.value());
        }
        let mut children = Vec::new();
        for c in n.children().filter(Node::is_element) {
            children.push(self.cell(c, depth + 1)?);
        }
        if !children.is_empty() {
            out["children"] = Value::Array(children);
        }
        Ok(out)
    }
}
fn number(node: Element<'_>) -> Result<u64> {
    Ok(node
        .text()
        .context("missing numeric Instruments field")?
        .parse()?)
}

pub fn decode(bytes: &[u8]) -> Result<Vec<Value>> {
    let doc = Document::parse_with_options(
        std::str::from_utf8(bytes)?,
        ParsingOptions {
            nodes_limit: 1_000_000,
            ..Default::default()
        },
    )?;
    let root = doc.root_element();
    ensure!(
        root.has_tag_name("trace-query-result"),
        "expected Instruments XML export"
    );
    let mut rows = vec![];
    let mut table = Table {
        ids: BTreeMap::new(),
        remaining: 64 << 20,
    };
    for n in root.descendants().filter(Node::is_element) {
        if let Some(id) = n.attribute("id") {
            ensure!(
                !id.is_empty() && id.len() <= 64 && table.ids.insert(id, n).is_none(),
                "invalid Instruments dictionary id"
            );
        }
    }
    for node in root.children().filter(|c| c.has_tag_name("node")) {
        let schema = node
            .children()
            .find(|c| c.has_tag_name("schema"))
            .context("export one table at a time")?;
        let name = schema
            .attribute("name")
            .context("missing Instruments schema name")?;
        ensure!(name.len() <= 256 && !name.is_empty(), "invalid schema");
        let mut cols = vec![];
        let mut seen = BTreeSet::new();
        for col in schema.children().filter(|c| c.has_tag_name("col")) {
            let key = col
                .children()
                .find(|c| c.has_tag_name("mnemonic"))
                .and_then(|c| c.text())
                .context("missing column name")?;
            ensure!(
                !key.is_empty() && key.len() <= 256 && seen.insert(key) && cols.len() < 256,
                "invalid Instruments column"
            );
            cols.push(key);
        }
        ensure!(!cols.is_empty(), "empty schema");
        if name != "time-profile" && !node.children().any(|n| n.has_tag_name("row")) {
            rows.push(json!({"kind":"instruments.table","name":name,"schema":name,"columns":cols,"exported_rows":0}));
        }
        for (i, r) in node
            .children()
            .filter(|c| c.has_tag_name("row"))
            .enumerate()
        {
            let mut row = json!({"kind":"instruments.event","name":name,"schema":name,"clock":"instruments.run","record":i});
            let mut cells = r.children().filter(Node::is_element);
            for key in &cols {
                let n = table.resolve(cells.next().context("missing Instruments column")?)?;
                table.remaining = table
                    .remaining
                    .checked_sub(key.len())
                    .context("Instruments field limit")?;
                match n.tag_name().name() {
                    "sentinel" | "null" => {}
                    "sample-time" | "start-time" | "timestamp" | "event-time" => {
                        row["source_time_ns"] = json!(number(n)?)
                    }
                    "duration" => row["duration_ns"] = json!(number(n)?),
                    "weight" if name == "time-profile" => {
                        row["kind"] = json!("instruments.sample");
                        row["name"] = json!("sample_weight");
                        row["value"] = json!(number(n)?);
                        row["unit"] = json!("ns");
                        row["definition"] = json!("nominal sampling weight, not CPU duration");
                    }
                    "thread" => {
                        if let Some(t) = table.child(n, "tid")? {
                            row["worker"] = json!(number(t)?);
                        }
                    }
                    "pid" => row["pid"] = json!(number(n)?),
                    "process" => {
                        if let Some(p) = table.child(n, "pid")? {
                            row["pid"] = json!(number(p)?);
                        }
                    }
                    "tagged-backtrace" | "backtrace" => {
                        row["stack"] = table.stack(n)?;
                        row["native"][key] =
                            json!({"type":n.tag_name().name(),"id":n.attribute("id")});
                        continue;
                    }
                    _ => {}
                }
                row["native"][key] = table.cell(n, 0)?;
            }
            ensure!(cells.next().is_none(), "extra Instruments column");
            ensure!(
                name != "time-profile" || row["value"].is_u64() && row["source_time_ns"].is_u64(),
                "incomplete time sample"
            );
            ensure!(rows.len() < 500_000, "Instruments row limit");
            rows.push(row);
        }
    }
    ensure!(!rows.is_empty(), "no exported observations");
    Ok(rows)
}

#[test]
fn dictionary_preserves_recursion_and_weight() {
    let xml = r#"<trace-query-result><node><schema name="time-profile"><col><mnemonic>time</mnemonic></col><col><mnemonic>weight</mnemonic></col><col><mnemonic>stack</mnemonic></col></schema>
    <row><sample-time>23</sample-time><weight id="1">1000</weight><tagged-backtrace id="2"><frame name="leaf" id="3"/><frame ref="3"/><frame name="entry"/></tagged-backtrace></row>
    <row><sample-time>42</sample-time><weight ref="1"/><tagged-backtrace ref="2"/></row></node></trace-query-result>"#;
    let rows = decode(xml.as_bytes()).unwrap();
    assert_eq!(rows[1]["stack"][0]["name"], "entry");
    assert_eq!(rows[1]["stack"][2]["name"], "leaf");
    assert_eq!(rows[1]["value"], 1000);
    assert!(rows[0].get("duration_ns").is_none());
    for bad in [
        xml.replace("ref=\"3\"", "ref=\"6\""),
        xml.replace("ref=\"3\"", "ref=\"2\""),
        xml.replace("id=\"1\"", "id=\"2\""),
    ] {
        assert!(decode(bad.as_bytes()).is_err());
    }
}
