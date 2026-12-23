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
                64 + v.attributes().map(|a| a.value().len()).sum::<usize>()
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
            let mut frame = json!({"name":f.attribute("name"),"address":f.attribute("addr")});
            if let Some(b) = binary {
                frame["image"] = json!(b.attribute("name"));
                frame["build_id"] = json!(b.attribute("UUID"));
                frame["path"] = json!(b.attribute("path"));
                frame["load_address"] = json!(b.attribute("load-addr"));
                frame["arch"] = json!(b.attribute("arch"));
            }
            if let Some(source) = self.child(f, "source")? {
                frame["line"] = json!(source.attribute("line").and_then(|n| n.parse::<u64>().ok()));
                if let Some(path) = self.child(source, "path")? {
                    frame["file"] = json!(path.text());
                }
            }
            ensure!(frames.len() < 4096, "stack depth limit");
            frames.push(frame);
        }
        frames.reverse();
        Ok(Value::Array(frames))
    }
    fn cell(&mut self, n: Element<'a>, depth: usize) -> Result<Value> {
        ensure!(depth <= 12, "unexpected nested Instruments value");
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
            let child = self.resolve(c)?;
            children.push(self.cell(child, depth + 1)?);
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

// Never assign a semantic event name by guessing the index of a PMU
// register. The template separately exports its own named derived measures.
fn thread_metric(row: &mut Value) -> Result<()> {
    let native = &row["native"];
    let name = native["metric-name"]
        .as_str()
        .context("missing CPU metric name")?;
    let (value, unit, quantity) = match name {
        "cycle" => {
            let Some(sum) = native["sum"].as_str() else {
                return Ok(());
            };
            (json!(sum.parse::<u64>()?), "cycles", "interval total")
        }
        "delivery" | "discarded" | "processing" | "useful" => {
            let Some(avg) = native["average"].as_str() else {
                return Ok(());
            };
            let n = avg.parse::<f64>()?;
            ensure!(n.is_finite(), "nonfinite CPU metric");
            (json!(n), "fraction", "interval average")
        }
        _ => return Ok(()),
    };
    row["name"] = json!(name);
    row["kind"] = json!("instruments.metric");
    row["scope"] = json!("thread");
    row["value"] = value;
    row["unit"] = json!(unit);
    row["quantity"] = json!(quantity);
    Ok(())
}

pub fn decode(bytes: &[u8]) -> Result<Vec<Value>> {
    let doc = Document::parse_with_options(
        std::str::from_utf8(bytes)?,
        ParsingOptions {
            nodes_limit: 2_500_000,
            ..Default::default()
        },
    )?;
    let root = doc.root_element();
    ensure!(
        root.has_tag_name("trace-query-result"),
        "expected Instruments XML export"
    );
    let mut rows = vec![];
    let mut output_bytes = 112usize << 20;
    let mut table = Table {
        ids: BTreeMap::new(),
        remaining: 256 << 20,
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
                let cell = cells.next().context("missing Instruments column")?;
                let n = table.resolve(cell)?;
                table.remaining = table
                    .remaining
                    .checked_sub(key.len())
                    .context("Instruments field limit")?;
                match n.tag_name().name() {
                    // Absent cells are distinct from explicit nulls. In
                    // Thread Activity the majority of columns are absent.
                    "sentinel" if name != "time-profile" => continue,
                    "sentinel" | "null" => {}
                    "sample-time" | "start-time" | "timestamp" | "event-time"
                        if row.get("start_ns").is_none() =>
                    {
                        row["start_ns"] = json!(number(n)?)
                    }
                    "duration" if *key == "duration" => row["duration_ns"] = json!(number(n)?),
                    "weight" if name == "time-profile" => {
                        row["kind"] = json!("instruments.sample");
                        row["name"] = json!("sample_weight");
                        row["value"] = json!(number(n)?);
                        row["unit"] = json!("ns");
                        row["definition"] = json!("nominal sampling weight, not CPU duration");
                    }
                    "pmc-events" if *key == "counters-array" => {
                        let counters = n
                            .text()
                            .context("missing counter values")?
                            .split_whitespace()
                            .map(str::parse::<u64>)
                            .take(257)
                            .collect::<Result<Vec<_>, _>>()?;
                        ensure!(
                            !counters.is_empty() && counters.len() <= 256,
                            "invalid counter vector"
                        );
                        row["counter_values"] = json!(counters);
                        row["scope"] = json!("core");
                        row["counter_mapping"] = json!("template-specific, unassigned slots");
                    }
                    "core" if *key == "core-index" => {
                        row["core_index"] = json!(number(n)?);
                        row["core_label"] = json!(n.attribute("fmt"));
                    }
                    "thread" if *key == "thread" => {
                        if let Some(process) = table.child(n, "process")?
                            && let Some(pid) = table.child(process, "pid")?
                        {
                            row["thread_pid"] = json!(number(pid)?);
                        }
                        if let Some(t) = table.child(n, "tid")? {
                            row["worker"] = json!(number(t)?);
                        }
                    }
                    "pid" if *key == "pid" => row["pid"] = json!(number(n)?),
                    "process" if *key == "process" => {
                        if let Some(p) = table.child(n, "pid")? {
                            row["pid"] = json!(number(p)?);
                        }
                    }
                    "tagged-backtrace" | "backtrace" => {
                        ensure!(
                            row.get("stack").is_none() && row.get("stack_ref").is_none(),
                            "ambiguous event backtrace"
                        );
                        if name != "time-profile" {
                            row["value"] = json!(1);
                            row["unit"] = json!("count");
                        }
                        if name != "time-profile"
                            && let Some(id) = n.attribute("id")
                        {
                            // A syscall trace can reference one deep stack millions
                            // of times. Keep its definition once in this export.
                            row["stack_ref"] = json!(id);
                            if cell.attribute("ref").is_none() {
                                row["stack"] = table.stack(n)?;
                            }
                        } else {
                            row["stack"] = table.stack(n)?;
                        }
                        row["native"][key] =
                            json!({"type":n.tag_name().name(),"id":n.attribute("id")});
                        continue;
                    }
                    _ => {}
                }
                if name == "time-profile" {
                    row["native"][key] = table.cell(n, 0)?;
                } else {
                    // System tables can have tens of thousands of references to
                    // one thread or process. Keep raw scalars and display labels
                    // compact. The XML retains the type and dictionary entry.
                    let text = n.text();
                    let label = n.attribute("fmt");
                    row["native"][key] = json!(text.or(label));
                    if label.is_some() && text.is_some() && label != text {
                        row["formatted"][key] = json!(label);
                    }
                    if n.children().any(|c| c.is_element()) {
                        if let Some(id) = n.attribute("id") {
                            row["dictionary"][key] = json!(id);
                        }
                        if cell.attribute("ref").is_none() {
                            row["definitions"][key] = table.cell(n, 0)?;
                        }
                    }
                }
            }
            ensure!(cells.next().is_none(), "extra Instruments column");
            match name {
                "MetricTableForThread" => thread_metric(&mut row)?,
                "CountingModeSamples" if row["native"]["weight"].is_string() => {
                    row["value"] = json!(row["native"]["weight"].as_str().unwrap().parse::<u64>()?);
                    row["unit"] = json!("ns");
                    row["definition"] = json!("nominal sampling weight for a CPU Counters remark");
                }
                "virtual-memory" => {
                    if let Some(size) = row["native"]["size"].as_str() {
                        row["size_bytes"] = json!(size.parse::<u64>()?);
                        row["units"]["size_bytes"] = json!("bytes");
                    }
                }
                _ => {}
            }
            ensure!(
                name != "time-profile" || row["value"].is_u64() && row["start_ns"].is_u64(),
                "incomplete time sample"
            );
            // A sample without frames still contributes its full unresolved weight.
            if matches!(name, "time-profile" | "CountingModeSamples")
                && row.get("stack").is_none()
                && row.get("stack_ref").is_none()
            {
                row["stack"] = json!([]);
            }
            if let (Some(start), Some(duration)) =
                (row["start_ns"].as_u64(), row["duration_ns"].as_u64())
            {
                row["end_ns"] = json!(
                    start
                        .checked_add(duration)
                        .context("Instruments interval overflow")?
                );
            }
            ensure!(rows.len() < 500_000, "Instruments row limit");
            output_bytes = output_bytes
                .checked_sub(serde_json::to_vec(&row)?.len() + 384)
                .context("expanded Instruments rows exceed 112 MiB")?;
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
    assert_eq!(rows[1]["start_ns"], 42);
    assert!(rows[0].get("duration_ns").is_none());
    for bad in [
        xml.replace("ref=\"3\"", "ref=\"6\""),
        xml.replace("ref=\"3\"", "ref=\"2\""),
        xml.replace("id=\"1\"", "id=\"2\""),
    ] {
        assert!(decode(bad.as_bytes()).is_err());
    }
}

#[test]
fn unresolved_addresses_are_not_symbols_and_duration_bounds_are_checked() {
    let xml = r#"<trace-query-result><node><schema name="thread-state"><col><mnemonic>start</mnemonic></col><col><mnemonic>duration</mnemonic></col><col><mnemonic>trace</mnemonic></col></schema>
    <row><start-time>17</start-time><duration>9</duration><backtrace><frame addr="0x8000"/></backtrace></row></node></trace-query-result>"#;
    let row = &decode(xml.as_bytes()).unwrap()[0];
    assert!(row["stack"][0]["name"].is_null());
    assert_eq!(row["stack"][0]["address"], "0x8000");
    assert_eq!(row["end_ns"], 26);
    assert!(decode(xml.replace(">17<", ">18446744073709551615<").as_bytes()).is_err());
}

/// Read the native inventory without extracting the bundle or running xctrace.
/// Table numbers are one-based positions within a single run, even if several
/// instances of the same schema carry different provider options.
pub fn contents(bytes: &[u8]) -> Result<Vec<Value>> {
    let doc = Document::parse_with_options(
        std::str::from_utf8(bytes)?,
        ParsingOptions {
            nodes_limit: 200_000,
            ..Default::default()
        },
    )?;
    let root = doc.root_element();
    ensure!(
        root.has_tag_name("trace-toc"),
        "expected Instruments table of contents"
    );
    let mut rows = vec![];
    for (i, run) in root
        .children()
        .filter(|n| n.has_tag_name("run"))
        .enumerate()
    {
        let mut details =
            json!({"kind":"instruments.run","run_index":i+1,"number":run.attribute("number")});
        for info in run.children().filter(|n| n.has_tag_name("info")) {
            for field in info.children().filter(Node::is_element) {
                let key = field.tag_name().name();
                if key != "target"
                    && let Some(text) = field.text()
                {
                    details["native"][key] = json!(text);
                }
            }
        }
        rows.push(details);
        let data = run
            .children()
            .find(|n| n.has_tag_name("data"))
            .context("missing trace data")?;
        for (index, table) in data
            .children()
            .filter(|n| n.has_tag_name("table"))
            .enumerate()
        {
            let mut row = json!({"kind":"instruments.provider","run_index":i+1,"table_index":index+1,
                               "name":table.attribute("schema")});
            for field in table.attributes() {
                row["native"][field.name()] = json!(field.value());
            }
            rows.push(row);
        }
    }
    ensure!(!rows.is_empty(), "no Instruments runs");
    Ok(rows)
}
#[test]
fn native_tables_keep_different_settings_for_duplicate_schemas() {
    let rows = contents(
        br#"<trace-toc><run number="3"><data>
    <table schema="pmc" counting-mode="a"/><table schema="pmc" counting-mode="b"/><table source="unknown"/>
    </data></run></trace-toc>"#,
    )
    .unwrap();
    assert_eq!(rows[1]["table_index"], 1);
    assert_eq!(rows[2]["native"]["counting-mode"], "b");
    assert!(rows[3]["name"].is_null());
    assert_eq!(rows[3]["native"]["source"], "unknown");
}
